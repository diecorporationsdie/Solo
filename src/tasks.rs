//! Автономные задачи: определения, расписания, расширяемые действия и планировщик.

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::client::{
    effective_system_prompt, render_template, ChatOutcome, ChatRequest, LlamaClient, RequestMessage,
};
use crate::config::{AppConfig, OutputMode};
use crate::llama_runner::{Runner, ServerParams};
use crate::storage::{self, Chat, ChatMessage, Paths, Role};

/// Расписание запуска задачи.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    /// Только вручную — значение по умолчанию.
    #[default]
    Manual,
    /// Каждые N секунд.
    Interval { seconds: u64 },
    /// Ежедневно в HH:MM (локальное время).
    DailyAt { hour: u8, minute: u8 },
    /// Стандартное cron-выражение (5 полей: мин час день месяц день_недели).
    Cron { expr: String },
}

impl ScheduleTrigger {
    pub fn describe(&self) -> String {
        match self {
            Self::Interval { seconds } => {
                let secs = *seconds.max(&1);
                if secs % 3600 == 0 {
                    format!("каждые {} ч", secs / 3600)
                } else if secs % 60 == 0 {
                    format!("каждые {} мин", secs / 60)
                } else {
                    format!("каждые {secs} с")
                }
            }
            Self::DailyAt { hour, minute } => format!("ежедневно в {hour:02}:{minute:02}"),
            Self::Cron { expr } => format!("cron: {expr}"),
            Self::Manual => "вручную".to_string(),
        }
    }

    /// Проверка корректности.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Cron { expr } => parse_cron(expr)
                .map(|_| ())
                .map_err(|e| anyhow!("Некорректное cron-выражение «{expr}»: {e}")),
            Self::Interval { seconds } => {
                if *seconds == 0 {
                    Err(anyhow!("Интервал должен быть больше нуля"))
                } else {
                    Ok(())
                }
            }
            Self::DailyAt { hour, minute } => {
                if *hour > 23 || *minute > 59 {
                    Err(anyhow!("Время должно быть в диапазоне 00:00–23:59"))
                } else {
                    Ok(())
                }
            }
            Self::Manual => Ok(()),
        }
    }

    /// Момент следующего запуска после `now`.
    pub fn next_after(&self, now: DateTime<Local>, last_run: Option<DateTime<Local>>) -> Option<DateTime<Local>> {
        match self {
            Self::Manual => None,
            Self::Interval { seconds } => {
                let secs = (*seconds).max(1) as i64;
                let base = last_run.unwrap_or(now);
                let mut next = base + chrono::Duration::seconds(secs);
                if next <= now {
                    next = now + chrono::Duration::seconds(1);
                }
                Some(next)
            }
            Self::DailyAt { hour, minute } => {
                let mut candidate = now
                    .date_naive()
                    .and_hms_opt(*hour as u32, *minute as u32, 0)
                    .and_then(|naive| Local.from_local_datetime(&naive).single())?;
                if candidate <= now {
                    let tomorrow = now.date_naive() + chrono::Duration::days(1);
                    candidate = tomorrow
                        .and_hms_opt(*hour as u32, *minute as u32, 0)
                        .and_then(|naive| Local.from_local_datetime(&naive).single())?;
                }
                Some(candidate)
            }
            Self::Cron { expr } => {
                let schedule = parse_cron(expr).ok()?;
                schedule.after(&now).next()
            }
        }
    }
}

/// Разбирает cron-выражение, понимая и 5, и 6 полей.
///
/// Крейт `cron` требует 6 полей (секунды первыми), а в обиходе пишут 5
/// (`*/5 * * * *`). Дописываем секунды, чтобы оба варианта работали.
pub fn parse_cron(expr: &str) -> Result<cron::Schedule> {
    let trimmed = expr.trim();
    let fields = trimmed.split_whitespace().count();
    let normalized = if fields == 5 {
        format!("0 {trimmed}")
    } else {
        trimmed.to_string()
    };
    cron::Schedule::from_str(&normalized)
        .map_err(|e| anyhow!("{e}. Нужно 5 полей (мин час день месяц день_нед) или 6 (сек + эти 5)"))
}

/// Действие, выполняемое с результатом задачи.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskAction {
    /// Сохранить ответ как новый диалог или дописать в закреплённый за задачей чат.
    SaveToChat {
        /// Заголовок нового чата; пусто — из текста ответа.
        #[serde(default)]
        title: String,
        /// Привязать к существующему чату (id).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
    },
    /// Записать ответ в файл.
    SaveToFile {
        path: String,
        #[serde(default)]
        append: bool,
    },
}

impl TaskAction {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SaveToChat { .. } => "SaveToChat",
            Self::SaveToFile { .. } => "SaveToFile",
        }
    }
}

/// Статус последнего выполнения.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    #[default]
    Never,
    Running,
    Success,
    Failed,
}

impl RunState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Never => "не запускалась",
            Self::Running => "выполняется",
            Self::Success => "успех",
            Self::Failed => "ошибка",
        }
    }
}

/// Запись истории выполнения.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub started: i64,
    pub finished: i64,
    pub status: RunState,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub tokens: u32,
    #[serde(default)]
    pub tok_per_sec: f32,
}

/// Конфигурация задачи.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDefinition {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Модель задачи; пусто — модель чата.
    #[serde(default)]
    pub model: String,
    pub prompt: String,
    /// Профиль агента; пусто — активный профиль.
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub output_mode: OutputMode,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub schedule: ScheduleTrigger,
    #[serde(default)]
    pub actions: Vec<TaskAction>,
    #[serde(default)]
    pub last_run: Option<i64>,
    #[serde(default)]
    pub next_run: Option<i64>,
    #[serde(default)]
    pub last_state: RunState,
    #[serde(default)]
    pub last_message: String,
    #[serde(default)]
    pub history: Vec<RunRecord>,
}

fn default_true() -> bool {
    true
}

impl TaskDefinition {
    pub fn new(name: impl Into<String>, prompt: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            id: new_task_id(),
            name: name.into(),
            enabled: true,
            model: model.into(),
            prompt: prompt.into(),
            agent: String::new(),
            output_mode: OutputMode::Text,
            system_prompt: String::new(),
            schedule: ScheduleTrigger::Manual,
            actions: vec![TaskAction::SaveToChat {
                title: String::new(),
                chat_id: None,
            }],
            last_run: None,
            next_run: None,
            last_state: RunState::Never,
            last_message: String::new(),
            history: Vec::new(),
        }
    }

    pub fn refresh_next_run(&mut self, now: DateTime<Local>) {
        if !self.enabled {
            self.next_run = None;
            return;
        }
        let last = self
            .last_run
            .and_then(|ts| Local.timestamp_opt(ts, 0).single());
        self.next_run = self.schedule.next_after(now, last).map(|dt| dt.timestamp());
    }

    pub fn next_run_label(&self) -> String {
        match self.next_run {
            Some(ts) => storage::time_label(ts),
            None => "—".to_string(),
        }
    }

    pub fn last_run_label(&self) -> String {
        match self.last_run {
            Some(ts) => storage::time_label(ts),
            None => "—".to_string(),
        }
    }
}

fn new_task_id() -> String {
    format!(
        "task-{}",
        chrono::Local::now().format("%Y%m%d%H%M%S%3f")
    )
}

/// Файл `tasks.toml`.
#[derive(Debug, Serialize, Deserialize, Default)]
struct TasksFile {
    #[serde(default)]
    tasks: Vec<TaskDefinition>,
}

/// Хранилище задач с сохранением на диск.
#[derive(Debug)]
pub struct TaskStore {
    pub tasks: Vec<TaskDefinition>,
    pub path: PathBuf,
}

impl TaskStore {
    pub fn load(paths: &Paths) -> Self {
        let path = paths.tasks_file();
        let mut tasks = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<TasksFile>(&text) {
                Ok(file) => file.tasks,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Задачи проигнорированы.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        let now = Local::now();
        // Проставляем расписание всем задачам, где оно не посчитано.
        for task in &mut tasks {
            if task.id.is_empty() {
                task.id = new_task_id();
            }
            let stale = match task.next_run {
                Some(ts) => {
                    let dt = Local.timestamp_opt(ts, 0).single();
                    match dt {
                        Some(dt) => {
                            // Просроченные расписания пересчитываем от текущего момента.
                            dt + chrono::Duration::seconds(1) < now
                        }
                        None => true,
                    }
                }
                None => true,
            };
            if stale || task.next_run.is_none() {
                task.refresh_next_run(now);
            }
        }
        Self { tasks, path }
    }

    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = TasksFile {
            tasks: self.tasks.clone(),
        };
        let text = toml::to_string_pretty(&file).context("сериализация tasks.toml")?;
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Поиск по id или имени (без учёта регистра).
    pub fn get(&self, key: &str) -> Option<&TaskDefinition> {
        let key = key.trim();
        self.tasks
            .iter()
            .find(|t| t.id == key || t.name.eq_ignore_ascii_case(key))
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut TaskDefinition> {
        let key = key.trim().to_string();
        self.tasks
            .iter_mut()
            .find(|t| t.id == key || t.name.eq_ignore_ascii_case(&key))
    }

    pub fn upsert(&mut self, task: TaskDefinition) {
        if let Some(existing) = self.tasks.iter_mut().find(|t| t.id == task.id) {
            *existing = task;
        } else {
            self.tasks.push(task);
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.tasks.len();
        if let Some(pos) = self
            .tasks
            .iter()
            .position(|t| t.id == key || t.name.eq_ignore_ascii_case(key))
        {
            self.tasks.remove(pos);
        }
        self.tasks.len() != before
    }

}

/// Данные выполнения, передаваемые обработчикам действий.
pub struct TaskContext<'a> {
    pub paths: &'a Paths,
    pub task: &'a TaskDefinition,
    /// Промпт после подстановки переменных.
    pub prompt: &'a str,
    /// Ответ модели.
    pub response: &'a str,
    pub model: &'a str,
    pub elapsed: Duration,
    pub tokens: u32,
}

/// Расширяемый обработчик действия задачи.
#[async_trait]
pub trait TaskActionHandler: Send + Sync {
    /// Имя действия (`SaveToChat`, `SaveToFile`, …).
    fn name(&self) -> &'static str;
    /// Человекочитаемое описание для UI.
    fn describe(&self, action: &TaskAction) -> String;
    /// Выполнить действие; вернуть короткое сообщение о результате.
    async fn execute(&self, action: &TaskAction, ctx: &TaskContext<'_>) -> Result<String>;
}

/// Реестр обработчиков действий.
#[derive(Default)]
pub struct ActionRegistry {
    handlers: Vec<Box<dyn TaskActionHandler>>,
}

impl ActionRegistry {
    pub fn new() -> Self {
        Self { handlers: Vec::new() }
    }

    /// Реестр со встроенными действиями.
    pub fn with_defaults() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(SaveToChatHandler));
        registry.register(Box::new(SaveToFileHandler));
        registry
    }

    /// Подключить новое действие (для расширений).
    pub fn register(&mut self, handler: Box<dyn TaskActionHandler>) {
        self.handlers.retain(|h| h.name() != handler.name());
        self.handlers.push(handler);
    }

    /// Человекочитаемое описание действия (для UI и CLI).
    pub fn describe(&self, action: &TaskAction) -> String {
        self.handlers
            .iter()
            .find(|h| h.name() == action.kind())
            .map(|h| h.describe(action))
            .unwrap_or_else(|| action.kind().to_string())
    }

    pub async fn execute(&self, action: &TaskAction, ctx: &TaskContext<'_>) -> Result<String> {
        let handler = self
            .handlers
            .iter()
            .find(|h| h.name() == action.kind())
            .ok_or_else(|| anyhow!("Неизвестное действие задачи: {}", action.kind()))?;
        handler.execute(action, ctx).await
    }
}

/// Сохранение ответа в чат.
pub struct SaveToChatHandler;

#[async_trait]
impl TaskActionHandler for SaveToChatHandler {
    fn name(&self) -> &'static str {
        "SaveToChat"
    }

    fn describe(&self, action: &TaskAction) -> String {
        match action {
            TaskAction::SaveToChat { title, chat_id } => {
                if let Some(id) = chat_id {
                    format!("дописать в чат {id}")
                } else if title.trim().is_empty() {
                    "сохранить в чат задачи".to_string()
                } else {
                    format!("сохранить в чат «{title}»")
                }
            }
            _ => "сохранить в чат".to_string(),
        }
    }

    async fn execute(&self, action: &TaskAction, ctx: &TaskContext<'_>) -> Result<String> {
        let TaskAction::SaveToChat { title, chat_id } = action else {
            return Err(anyhow!("SaveToChatHandler получил чужое действие"));
        };
        let paths = ctx.paths;
        paths.ensure()?;

        // Ищем чат, закреплённый за задачей.
        let mut chat = chat_id
            .as_ref()
            .and_then(|id| storage::load_chat(&paths.chat_file(id)))
            .or_else(|| {
                let index = storage::scan_index(paths);
                index
                    .into_iter()
                    .find(|entry| entry.task_id.as_deref() == Some(ctx.task.id.as_str()))
                    .and_then(|entry| storage::load_chat(&paths.chat_file(&entry.id)))
            });

        if chat.is_none() {
            let mut created = Chat::new(if title.trim().is_empty() {
                format!("Задача: {}", ctx.task.name)
            } else {
                title.clone()
            });
            created.task_id = Some(ctx.task.id.clone());
            created.agent = ctx.task.agent.clone();
            chat = Some(created);
        }
        let Some(mut chat) = chat else {
            return Err(anyhow!("не удалось открыть или создать чат задачи"));
        };

        chat.messages.push(ChatMessage {
            role: Role::User,
            content: ctx.prompt.to_string(),
            timestamp: storage::now_unix(),
            agent: Some(ctx.task.agent.clone()),
            model: Some(ctx.model.to_string()),
            tok_per_sec: None,
        });
        chat.messages.push(ChatMessage {
            role: Role::Assistant,
            content: ctx.response.to_string(),
            timestamp: storage::now_unix(),
            agent: Some(ctx.task.agent.clone()),
            model: Some(ctx.model.to_string()),
            tok_per_sec: Some(ctx.tokens as f32 / ctx.elapsed.as_secs_f32().max(0.001)),
        });
        chat.touch();
        if chat.title.trim().is_empty() || chat.title == "Новый чат" {
            chat.title = chat.derive_title();
        }
        storage::save_chat(paths, &chat)?;
        Ok(format!("чат «{}»", chat.title))
    }
}

/// Запись ответа в файл.
pub struct SaveToFileHandler;

#[async_trait]
impl TaskActionHandler for SaveToFileHandler {
    fn name(&self) -> &'static str {
        "SaveToFile"
    }

    fn describe(&self, action: &TaskAction) -> String {
        match action {
            TaskAction::SaveToFile { path, append } => format!(
                "{} в {}",
                if *append { "дописать" } else { "записать" },
                path
            ),
            _ => "записать в файл".to_string(),
        }
    }

    async fn execute(&self, action: &TaskAction, ctx: &TaskContext<'_>) -> Result<String> {
        let TaskAction::SaveToFile { path, append } = action else {
            return Err(anyhow!("SaveToFileHandler получил чужое действие"));
        };
        if path.trim().is_empty() {
            return Err(anyhow!("Не задан путь файла для SaveToFile"));
        }
        let rendered = render_template(path);
        let resolved = resolve_path(ctx.paths, &rendered);
        if let Some(dir) = resolved.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("не удалось создать {}", dir.display()))?;
        }
        let mut body = String::new();
        if *append {
            body.push_str(&format!(
                "\n## {} — {}\n\n",
                ctx.task.name,
                chrono::Local::now().format("%Y-%m-%d %H:%M")
            ));
        }
        body.push_str(ctx.response.trim_end());
        body.push('\n');

        if *append {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&resolved)
                .with_context(|| format!("не удалось открыть {}", resolved.display()))?;
            file.write_all(body.as_bytes())?;
        } else {
            std::fs::write(&resolved, body)?;
        }
        Ok(format!("файл {}", resolved.display()))
    }
}

/// Абсолютный путь; относительный — от корня приложения.
pub fn resolve_path(paths: &Paths, path: &str) -> PathBuf {
    let p = std::path::Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        paths.root.join(p)
    }
}

/// Проверка задачи перед сохранением/запуском.
pub fn prepare(paths: &Paths, task: &TaskDefinition) -> Result<()> {
    if task.name.trim().is_empty() {
        return Err(anyhow!("У задачи должно быть имя"));
    }
    if task.prompt.trim().is_empty() {
        return Err(anyhow!("У задачи «{}» пустой промпт", task.name));
    }
    task.schedule.validate()?;
    if !task.model.trim().is_empty() {
        validate_model(paths, &task.model)
            .map_err(|err| anyhow!("задача «{}»: {err}", task.name))?;
    }
    Ok(())
}

/// Проверяет, что модель есть в `./models/` (в т.ч. многофайловая).
pub fn validate_model(paths: &Paths, model: &str) -> Result<()> {
    let found = crate::models::scan(&paths.models_dir());
    if found.is_empty() {
        return Err(anyhow!("в ./models/ нет .gguf моделей"));
    }
    match crate::models::find(&found, model) {
        Some(entry) if entry.complete => Ok(()),
        Some(entry) => Err(anyhow!(
            "модель «{}» неполная: {} из {} шардов",
            entry.name,
            entry.shards.len(),
            entry.total
        )),
        None => Err(anyhow!("модель «{model}» не найдена в ./models/")),
    }
}

/// Параметры сервера для запуска задачи.
fn task_server_params(config: &AppConfig, ctx_size: u32) -> ServerParams {
    ServerParams {
        threads: config.threads,
        gpu_layers: config.gpu_layers,
        ctx_size,
        host: config.host.clone(),
        port: config.port,
        extra_args: config.extra_args.clone(),
    }
}

/// Подготовка модели под задачу: горячее переключение при необходимости.
async fn ensure_model(
    runner: &Runner,
    config: &AppConfig,
    target_model: &str,
    ctx_size: u32,
) -> Result<()> {
    let status = runner.status();
    if status.is_ready() && status.model == target_model {
        return Ok(());
    }
    if status.phase.is_busy() {
        // Дождаться завершения текущей операции.
        let _ = runner.wait_stopped(Duration::from_secs(30)).await;
    }
    let live = runner.status();
    let params = if live.port != 0 {
        ServerParams {
            port: live.port,
            ..task_server_params(config, ctx_size)
        }
    } else {
        task_server_params(config, ctx_size)
    };
    runner.restart(target_model.to_string(), params);
    runner
        .wait_ready(Duration::from_secs(900))
        .await
        .map(|_| ())
        .map_err(|e| anyhow!("не удалось загрузить модель «{target_model}»: {e}"))
}

/// Полное выполнение задачи: генерация + действия.
pub async fn execute_task(
    paths: &Paths,
    config: &AppConfig,
    runner: &Runner,
    task: &TaskDefinition,
    chat_model: &Mutex<String>,
    registry: &ActionRegistry,
) -> Result<(String, ChatOutcome)> {
    let started = Instant::now();
    let prompt = render_template(&task.prompt);

    let fallback_model = chat_model
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| config.model.clone());
    let target_model = if task.model.trim().is_empty() {
        if fallback_model.trim().is_empty() {
            let found = crate::models::scan(&paths.models_dir());
            let first = found
                .iter()
                .find(|m| m.complete)
                .ok_or_else(|| anyhow!("В ./models/ нет полных моделей"))?;
            first.name.clone()
        } else {
            fallback_model.clone()
        }
    } else {
        task.model.clone()
    };

    ensure_model(runner, config, &target_model, config.task_ctx_size).await?;
    let status = runner.status();

    let profile = config.profile_or_active(&task.agent);
    let mut system = effective_system_prompt(&profile.system_prompt, task.output_mode);
    if !task.system_prompt.trim().is_empty() {
        system = effective_system_prompt(&task.system_prompt, task.output_mode);
    }

    let mut messages = Vec::new();
    if !system.trim().is_empty() {
        messages.push(RequestMessage::system(system));
    }
    messages.push(RequestMessage::user(prompt.clone()));

    let request = ChatRequest {
        messages,
        temperature: profile.temperature.unwrap_or(config.temperature),
        top_p: config.top_p,
        max_tokens: profile.max_tokens.unwrap_or(config.max_tokens),
        stop: profile.stop.clone(),
        output_mode: task.output_mode,
        stream: false,
    };
    let client = LlamaClient::new(status.base_url(), target_model.clone());
    let outcome = client
        .complete(&request)
        .await
        .map_err(|e| anyhow!("генерация не удалась: {e}"))?;
    if outcome.text.trim().is_empty() {
        return Err(anyhow!("модель вернула пустой ответ"));
    }
    runner.report_tok_per_sec(outcome.tok_per_sec);

    let ctx = TaskContext {
        paths,
        task,
        prompt: &prompt,
        response: &outcome.text,
        model: &target_model,
        elapsed: outcome.elapsed,
        tokens: outcome.completion_tokens,
    };

    let mut results = Vec::new();
    for action in &task.actions {
        let message = registry
            .execute(action, &ctx)
            .await
            .with_context(|| format!("действие {} не выполнено", action.kind()))?;
        results.push(message);
    }

    // Возврат модели чата.
    if config.restore_chat_model {
        let chat = chat_model
            .lock()
            .map(|m| m.clone())
            .unwrap_or_else(|_| config.model.clone());
        if !chat.trim().is_empty() && chat != target_model {
            let _ = ensure_model(runner, config, &chat, config.ctx_size).await;
        }
    }

    let elapsed = started.elapsed();
    let summary = if results.is_empty() {
        format!(
            "готово за {:.1} с, {} ток., {:.1} ток/с",
            elapsed.as_secs_f32(),
            outcome.completion_tokens,
            outcome.tok_per_sec
        )
    } else {
        format!(
            "{} — {} ток., {:.1} ток/с",
            results.join("; "),
            outcome.completion_tokens,
            outcome.tok_per_sec
        )
    };
    Ok((summary, outcome))
}

/// Ручной запуск задачи из CLI с записью истории.
pub async fn run_task_once(
    paths: &Paths,
    config: &AppConfig,
    runner: &Runner,
    task: &TaskDefinition,
) -> Result<String> {
    let registry = ActionRegistry::with_defaults();
    let chat_model = Mutex::new(config.model.clone());
    let started = storage::now_unix();
    let result = execute_task(paths, config, runner, task, &chat_model, &registry).await;

    let mut store = TaskStore::load(paths);
    if let Some(stored) = store.get_mut(&task.id) {
        let finished = storage::now_unix();
        match &result {
            Ok((message, outcome)) => {
                stored.last_state = RunState::Success;
                stored.last_message = message.clone();
                stored.last_run = Some(finished);
                stored.history.insert(
                    0,
                    RunRecord {
                        started,
                        finished,
                        status: RunState::Success,
                        message: message.clone(),
                        tokens: outcome.completion_tokens,
                        tok_per_sec: outcome.tok_per_sec,
                    },
                );
            }
            Err(err) => {
                stored.last_state = RunState::Failed;
                stored.last_message = format!("{err}");
                stored.last_run = Some(finished);
                stored.history.insert(
                    0,
                    RunRecord {
                        started,
                        finished,
                        status: RunState::Failed,
                        message: format!("{err}"),
                        tokens: 0,
                        tok_per_sec: 0.0,
                    },
                );
            }
        }
        stored.history.truncate(20);
        stored.refresh_next_run(Local::now());
    }
    store.save()?;

    match &result {
        Ok((message, _)) => storage::append_log(
            &paths.tasks_log(),
            &format!("Задача «{}» (CLI): успех — {message}", task.name),
        ),
        Err(err) => storage::append_log(
            &paths.tasks_log(),
            &format!("Задача «{}» (CLI): ошибка — {err}", task.name),
        ),
    }
    result.map(|(message, _)| message)
}

/// Создать/обновить задачу в `tasks.toml`.
pub fn upsert_task_file(paths: &Paths, task: TaskDefinition) -> Result<()> {
    let mut store = TaskStore::load(paths);
    store.upsert(task);
    store.save()
}

/// Публичное состояние движка для UI.
#[derive(Debug, Default, Clone)]
pub struct TaskState {
    pub tasks: Vec<TaskDefinition>,
    pub running: Option<String>,
    pub last_error: Option<String>,
    pub revision: u64,
}

enum EngineCmd {
    RunNow(String),
    Reload,
    Shutdown,
}

/// Фоновый планировщик задач.
#[derive(Clone)]
pub struct TaskEngine {
    tx: UnboundedSender<EngineCmd>,
    state: Arc<Mutex<TaskState>>,
    store: Arc<Mutex<TaskStore>>,
    stop: Arc<AtomicBool>,
    config: Arc<Mutex<AppConfig>>,
}

impl TaskEngine {
    /// Запускает планировщик. Вызывать внутри tokio-рантайма.
    pub fn spawn(
        paths: Paths,
        runner: Runner,
        config: AppConfig,
        chat_model: Arc<Mutex<String>>,
    ) -> Self {
        let store = Arc::new(Mutex::new(TaskStore::load(&paths)));
        let state = Arc::new(Mutex::new(TaskState::default()));
        let (tx, rx) = unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let config = Arc::new(Mutex::new(config));

        {
            let tasks = store
                .lock()
                .map(|s| s.tasks.clone())
                .unwrap_or_default();
            if let Ok(mut st) = state.lock() {
                st.tasks = tasks;
                st.revision += 1;
            }
        }

        let worker = Worker {
            paths: paths.clone(),
            runner,
            store: Arc::clone(&store),
            state: Arc::clone(&state),
            config: Arc::clone(&config),
            chat_model,
            registry: ActionRegistry::with_defaults(),
            stop: Arc::clone(&stop),
            rx,
        };
        tokio::spawn(worker.run());
        Self {
            tx,
            state,
            store,
            stop,
            config,
        }
    }

    pub fn state(&self) -> TaskState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn store(&self) -> Arc<Mutex<TaskStore>> {
        Arc::clone(&self.store)
    }

    /// Обновляет конфигурацию для новых запусков.
    pub fn set_config(&self, config: AppConfig) {
        if let Ok(mut guard) = self.config.lock() {
            *guard = config;
        }
    }

    pub fn run_now(&self, key: impl Into<String>) {
        let _ = self.tx.send(EngineCmd::RunNow(key.into()));
    }

    pub fn reload(&self) {
        let _ = self.tx.send(EngineCmd::Reload);
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(EngineCmd::Shutdown);
    }

}

struct Worker {
    paths: Paths,
    runner: Runner,
    store: Arc<Mutex<TaskStore>>,
    state: Arc<Mutex<TaskState>>,
    config: Arc<Mutex<AppConfig>>,
    chat_model: Arc<Mutex<String>>,
    registry: ActionRegistry,
    stop: Arc<AtomicBool>,
    rx: tokio::sync::mpsc::UnboundedReceiver<EngineCmd>,
}

impl Worker {
    async fn run(mut self) {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            tokio::select! {
                _ = ticker.tick() => {
                    self.tick().await;
                }
                cmd = self.rx.recv() => {
                    match cmd {
                        Some(EngineCmd::RunNow(key)) => {
                            if let Some(task) = self.pick(&key) {
                                self.execute(task).await;
                            }
                        }
                        Some(EngineCmd::Reload) => {
                            self.reload_store();
                        }
                        Some(EngineCmd::Shutdown) | None => break,
                    }
                }
            }
        }
    }

    fn reload_store(&mut self) {
        let fresh = TaskStore::load(&self.paths);
        if let Ok(mut store) = self.store.lock() {
            *store = fresh;
        }
        self.sync();
    }

    fn sync(&self) {
        if let Ok(store) = self.store.lock() {
            if let Ok(mut st) = self.state.lock() {
                st.tasks = store.tasks.clone();
                st.revision += 1;
            }
        }
    }

    fn pick(&self, key: &str) -> Option<TaskDefinition> {
        self.store
            .lock()
            .ok()
            .and_then(|store| store.get(key).cloned())
    }

    async fn tick(&mut self) {
        if self.state.lock().map(|s| s.running.is_some()).unwrap_or(false) {
            return;
        }
        let now = Local::now().timestamp();
        let due = {
            let Ok(store) = self.store.lock() else { return };
            store
                .tasks
                .iter()
                .filter(|t| t.enabled && !matches!(&t.schedule, ScheduleTrigger::Manual))
                .filter(|t| t.next_run.map(|ts| ts <= now).unwrap_or(false))
                .min_by_key(|t| t.next_run.unwrap_or(i64::MAX))
                .cloned()
        };
        if let Some(task) = due {
            self.execute(task).await;
        }
    }

    async fn execute(&mut self, mut task: TaskDefinition) {
        {
            let mut st = match self.state.lock() {
                Ok(st) => st,
                Err(_) => return,
            };
            st.running = Some(task.id.clone());
            st.revision += 1;
        }
        {
            if let Ok(mut store) = self.store.lock() {
                if let Some(stored) = store.get_mut(&task.id) {
                    stored.last_state = RunState::Running;
                }
            }
            self.sync();
        }

        let started = storage::now_unix();
        let config = self.config.lock().map(|c| c.clone()).unwrap_or_default();
        let result = execute_task(
            &self.paths,
            &config,
            &self.runner,
            &task,
            &self.chat_model,
            &self.registry,
        )
        .await;
        let finished = storage::now_unix();

        let (status, message, tokens, rate) = match &result {
            Ok((message, outcome)) => (
                RunState::Success,
                message.clone(),
                outcome.completion_tokens,
                outcome.tok_per_sec,
            ),
            Err(err) => (RunState::Failed, format!("{err}"), 0, 0.0),
        };

        task.last_state = status;
        task.last_message = message.clone();
        task.last_run = Some(finished);
        task.history.insert(
            0,
            RunRecord {
                started,
                finished,
                status,
                message: message.clone(),
                tokens,
                tok_per_sec: rate,
            },
        );
        task.history.truncate(20);
        task.refresh_next_run(Local::now());

        if let Ok(mut store) = self.store.lock() {
            store.upsert(task.clone());
            if let Err(err) = store.save() {
                eprintln!("Solo: не удалось сохранить tasks.toml: {err}");
            }
        }
        {
            if let Ok(mut st) = self.state.lock() {
                st.running = None;
                st.last_error = if status == RunState::Failed {
                    Some(format!("{}: {message}", task.name))
                } else {
                    None
                };
                st.revision += 1;
            }
        }
        self.sync();

        storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "Задача «{}»: {} — {message}",
                task.name,
                status.label()
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cron_and_interval() {
        let trigger = ScheduleTrigger::Cron {
            expr: "0 */2 * * * *".into(),
        };
        assert!(trigger.validate().is_ok());
        let now = Local::now();
        assert!(trigger.next_after(now, None).is_some());

        let interval = ScheduleTrigger::Interval { seconds: 60 };
        let next = interval.next_after(now, Some(now)).unwrap();
        assert!(next > now);
    }

    #[test]
    fn daily_next_is_tomorrow_when_passed() {
        use chrono::Timelike;
        let trigger = ScheduleTrigger::DailyAt { hour: 0, minute: 0 };
        let now = Local::now();
        if now.hour() == 0 && now.minute() == 0 {
            return;
        }
        let next = trigger.next_after(now, None).unwrap();
        assert!(next > now);
        assert!(next <= now + chrono::Duration::days(1) + chrono::Duration::minutes(1));
    }

    #[test]
    fn manual_schedule_never_fires() {
        let trigger = ScheduleTrigger::Manual;
        assert!(trigger.next_after(Local::now(), None).is_none());
        assert!(trigger.validate().is_ok());
    }
}
