//! Консольный режим: агентские запросы, управление задачами, демон планировщика.

use std::io::{IsTerminal, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use tokio::sync::mpsc::unbounded_channel;

use crate::client::{
    effective_system_prompt, ChatRequest, LlamaClient, RequestMessage, StreamEvent,
};
use crate::config::{AppConfig, OutputMode};
use crate::llama_runner::{Runner, ServerParams};
use crate::models;
use crate::storage::{self, Chat, ChatMessage, Paths, Role};
use crate::tasks::{
    self, RunState, ScheduleTrigger, TaskAction, TaskDefinition, TaskEngine, TaskStore,
};

/// Флаги, общие для всех команд и работающие в любой позиции.
#[derive(Args, Debug, Clone, Default)]
pub struct GlobalFlags {
    /// Переопределить модель (имя .gguf или базовая часть многофайловой модели).
    #[arg(long, global = true, value_name = "NAME")]
    pub model: Option<String>,
    /// Профиль агента из настроек.
    #[arg(long, global = true, value_name = "PROFILE")]
    pub agent: Option<String>,
    /// Формат вывода: text, json, code.
    #[arg(long, global = true, value_name = "FORMAT")]
    pub format: Option<String>,
    /// Переопределить системный промпт.
    #[arg(long, global = true, value_name = "TEXT")]
    pub system: Option<String>,
    /// Не сохранять запрос в историю.
    #[arg(long, global = true)]
    pub no_history: bool,
    /// Чистый запуск: очистить логи и не писать историю.
    #[arg(long, global = true)]
    pub clean: bool,
    /// Движок: cpu или gpu (папки ./llama/cpu и ./llama/gpu).
    #[arg(long, global = true, value_name = "MODE")]
    pub backend: Option<String>,
    /// Потоки CPU (`-t`).
    #[arg(long, global = true, value_name = "N")]
    pub threads: Option<u32>,
    /// Лимит VRAM в МиБ (0 — авто).
    #[arg(long, global = true, value_name = "MIB")]
    pub vram: Option<u32>,
    /// Лимит RAM в МиБ (0 — авто).
    #[arg(long, global = true, value_name = "MIB")]
    pub ram: Option<u32>,
}

#[derive(Parser, Debug)]
#[command(
    name = "solo",
    version,
    about = "Solo — локальный ИИ-движок, CLI-агент и планировщик задач",
    long_about = None,
    arg_required_else_help = false
)]
pub struct Cli {
    #[command(flatten)]
    pub flags: GlobalFlags,

    #[command(subcommand)]
    pub command: Option<Command>,

    /// Промпт для одиночного запроса (эквивалент `solo run "..."`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub prompt: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Одиночный запрос с потоковым выводом ответа.
    Run {
        /// Текст промпта. Можно передать данные через stdin.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        prompt: Vec<String>,
    },
    /// Управление запланированными задачами.
    Task {
        #[command(subcommand)]
        action: TaskCommand,
    },
    /// Запустить фоновый планировщик задач без GUI.
    Daemon,
    /// Показать найденные модели и бинарник llama-server.
    Models,
    /// Очистить логи ./data/logs/.
    Clean,
    /// Одноразовые команды: выполнить сразу, без сохранения истории.
    Cmd {
        #[command(subcommand)]
        action: CommandCmd,
    },
    /// Пайплайн A–F: показать задачи, план этапов и нехватку инструментов.
    Plan {
        /// Показать состояние задачи чата (id из `solo plan --list`).
        #[arg(long, value_name = "CHAT_ID")]
        chat: Option<String>,
        /// Разобрать задачу и показать план A–D без вызова модели.
        #[arg(long, value_name = "TASK")]
        task: Option<String>,
        /// Какие инструменты требует задача (через запятую) — проверка этапа C.
        #[arg(long, value_name = "TOOLS")]
        needs: Option<String>,
        /// Список состояний задач.
        #[arg(long)]
        list: bool,
        /// Workspace для анализа инструментов.
        #[arg(long, value_name = "PATH")]
        workspace: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum CommandCmd {
    /// Выполнить команду одноразово (история не сохраняется).
    Run {
        /// Имя сохранённой команды или текст промпта.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
        /// Аргументы, подставляемые в {{input}}.
        #[arg(long, value_name = "TEXT")]
        input: Option<String>,
    },
    /// Список сохранённых команд.
    List,
    /// Сохранить команду: имя + шаблон промпта.
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        prompt: String,
    },
    /// Удалить сохранённую команду.
    Rm {
        /// Имя или id.
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskCommand {
    /// Список задач с расписанием и моделями.
    List,
    /// Выполнить задачу прямо сейчас.
    Run {
        /// Имя или id задачи.
        name: String,
    },
    /// Создать задачу.
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        prompt: String,
        #[arg(long, default_value = "")]
        model: String,
        /// Расписание: "10m", "2h", "daily 09:30" или cron-выражение.
        #[arg(long, default_value = "manual")]
        schedule: String,
        /// Действие сохранения: путь к файлу результата.
        #[arg(long)]
        save: Option<String>,
        /// Дописывать в файл вместо перезаписи.
        #[arg(long)]
        append: bool,
    },
    /// Удалить задачу.
    Rm {
        /// Имя или id задачи.
        name: String,
    },
    /// Включить или выключить задачу.
    Toggle {
        /// Имя или id задачи.
        name: String,
    },
    /// Очистить историю запусков задачи.
    Reset {
        /// Имя или id задачи.
        name: String,
    },
}

/// Разбор расписания из CLI-строки.
pub fn parse_schedule(text: &str) -> Result<ScheduleTrigger> {
    let value = text.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("manual") || value == "вручную" {
        return Ok(ScheduleTrigger::Manual);
    }
    if let Some(rest) = value.strip_prefix("daily") {
        let rest = rest.trim();
        let (h, m) = rest
            .split_once(':')
            .ok_or_else(|| anyhow!("Формат: daily HH:MM"))?;
        let hour: u8 = h.trim().parse()?;
        let minute: u8 = m.trim().parse()?;
        if hour > 23 || minute > 59 {
            return Err(anyhow!("Время вне диапазона (00:00–23:59)"));
        }
        return Ok(ScheduleTrigger::DailyAt { hour, minute });
    }
    if let Some(secs) = parse_duration(value) {
        return Ok(ScheduleTrigger::Interval { seconds: secs });
    }
    // Иначе считаем cron-выражением.
    let trigger = ScheduleTrigger::Cron {
        expr: value.to_string(),
    };
    trigger.validate()?;
    Ok(trigger)
}

/// "30s", "10m", "2h", "1d".
fn parse_duration(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    // Режем по символам, а не по байтам: «ч» и «д» занимают по 2 байта.
    let mut chars = trimmed.chars();
    let unit = chars.next_back()?;
    let num = chars.as_str().trim();
    let mult = match unit.to_ascii_lowercase() {
        's' | 'с' => 1,
        'm' | 'м' => 60,
        'h' | 'ч' => 3600,
        'd' | 'д' => 86400,
        _ => return None,
    };
    let n: u64 = num.parse().ok()?;
    if n == 0 {
        return None;
    }
    Some(n * mult)
}

/// Запуск CLI-команды. Возвращает код выхода.
pub async fn run(cli: Cli) -> i32 {
    match dispatch(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Solo: {err}");
            1
        }
    }
}

async fn dispatch(cli: Cli) -> Result<i32> {
    let paths = Paths::discover();
    paths.ensure()?;
    // Мог остаться «осиротевший» llama-server после аварийного завершения прошлого запуска.
    crate::llama_runner::cleanup_orphan(&paths);
    let mut config = AppConfig::load(&paths);

    if cli.flags.clean {
        let removed = storage::clear_logs(&paths).unwrap_or(0);
        if matches!(cli.command, Some(Command::Clean)) {
            println!("Очищено файлов логов: {removed}");
            return Ok(0);
        }
    }

    apply_flag_overrides(&mut config, &cli.flags)?;

    let prompt_from_args = match &cli.command {
        Some(Command::Run { prompt }) => Some(prompt.join(" ")),
        Some(_) => None,
        None => Some(cli.prompt.join(" ")),
    };

    match cli.command {
        Some(Command::Run { .. }) => {
            // Промпт может прийти как аргумент или через stdin (pipe).
            let prompt = prompt_from_args.unwrap_or_default();
            single_shot(&paths, &config, &cli.flags, prompt).await
        }
        None if prompt_is_present(&prompt_from_args) => {
            let prompt = prompt_from_args.unwrap_or_default();
            single_shot(&paths, &config, &cli.flags, prompt).await
        }
        None => {
            // Флаги без промпта и текста: показать справку.
            let mut cmd = <Cli as clap::CommandFactory>::command();
            cmd.print_help()?;
            println!();
            Ok(0)
        }
        Some(Command::Models) => {
            print_models(&paths, &config);
            Ok(0)
        }
        Some(Command::Clean) => {
            let removed = storage::clear_logs(&paths).unwrap_or(0);
            println!("Очищено файлов логов: {removed}");
            Ok(0)
        }
        Some(Command::Cmd { action }) => command_mode(&paths, &config, action).await,
        Some(Command::Task { action }) => task_command(&paths, &config, action).await,
        Some(Command::Daemon) => daemon(&paths, config).await,
        Some(Command::Plan {
            chat,
            task,
            needs,
            list,
            workspace,
        }) => plan_command(&paths, &config, chat, task, needs, list, workspace),
    }
}

fn prompt_is_present(prompt: &Option<String>) -> bool {
    prompt
        .as_deref()
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false)
}

fn apply_flag_overrides(config: &mut AppConfig, flags: &GlobalFlags) -> Result<()> {
    if let Some(backend) = &flags.backend {
        let parsed = crate::config::Backend::parse(backend).ok_or_else(|| {
            anyhow!("Неизвестный режим «{backend}». Допустимо: cpu, gpu")
        })?;
        config.backend = parsed;
    }
    if let Some(threads) = flags.threads {
        config.threads = threads.max(1);
    }
    if let Some(vram) = flags.vram {
        config.vram_limit_mib = vram;
    }
    if let Some(ram) = flags.ram {
        config.ram_limit_mib = ram;
    }
    if let Some(model) = &flags.model {
        let models = models::scan(&config_models_dir());
        if let Some(entry) = models::find(&models, model) {
            config.model = entry.name.clone();
        } else {
            config.model = model.clone();
        }
    }
    if let Some(agent) = &flags.agent {
        config.active_agent = agent.clone();
    }
    if let Some(system) = &flags.system {
        let mut profile = config.active_profile();
        profile.system_prompt = system.clone();
        // Временный профиль под именем "__cli" для этого запуска.
        config.agents.retain(|a| a.name != "__cli");
        config.agents.push(crate::config::AgentProfile {
            name: "__cli".into(),
            ..profile
        });
        config.active_agent = "__cli".into();
    }
    if let Some(format) = &flags.format {
        let mode = OutputMode::parse(format)
            .ok_or_else(|| anyhow!("Неизвестный формат «{format}». Допустимо: text, json, code"))?;
        let name = config.active_agent.clone();
        if let Some(agent) = config.agents.iter_mut().find(|a| a.name == name) {
            agent.output_mode = mode;
        }
    }
    Ok(())
}

fn config_models_dir() -> std::path::PathBuf {
    Paths::discover().models_dir()
}

fn print_models(paths: &Paths, config: &AppConfig) {
    // Структура папок: сразу видно, что на месте, а чего не хватает.
    println!("Корень: {}", paths.root.display());
    for check in paths.check_structure() {
        println!(
            "  {:<16} {:<18} {}",
            check.label,
            check.status(),
            check.path.display()
        );
    }
    // ONNX-рантайм для голоса: лежит рядом, как llama/.
    match crate::onnx::detect(paths) {
        Some(rt) => println!("ONNX-рантайм: {}", rt.describe()),
        None => println!("ONNX-рантайм: НЕ НАЙДЕН. {}", crate::onnx::install_hint()),
    }
    println!();

    // Показываем оба бэкенда: какой настроен и какие вообще доступны.
    for backend in crate::config::Backend::all() {
        let marker = if config.backend == backend { " ← активный" } else { "" };
        match paths.llama_server_for(backend) {
            Some(path) => println!(
                "llama-server [{}]: {}{marker}",
                backend.label(),
                path.display()
            ),
            None => println!(
                "llama-server [{}]: НЕ НАЙДЕН (ожидается {}){marker}",
                backend.label(),
                paths.llama_dir_resolved(backend).display()
            ),
        }
    }
    let found = models::scan(&paths.models_dir());
    if found.is_empty() {
        println!("Модели: нет (.gguf в {})", paths.models_dir().display());
        return;
    }
    println!("Модели ({}):", found.len());
    for entry in &found {
        let active = if entry.name == config.model { " ← активная" } else { "" };
        let shards = if entry.is_multi() {
            format!(", шардов: {}/{}", entry.shards.len(), entry.total)
        } else {
            String::new()
        };
        let warn = if entry.complete { "" } else { " [неполная!]" };
        println!(
            "  • {} — {}{}{}{}",
            entry.name,
            models::human_size(entry.size),
            shards,
            warn,
            active
        );
    }
}

fn server_params(config: &AppConfig) -> ServerParams {
    config.server_params(config.ctx_size)
}

/// Готовит сервер и возвращает активный статус.
async fn prepare_server(paths: &Paths, config: &AppConfig, runner: &Runner) -> Result<()> {
    if config.model.trim().is_empty() {
        let found = models::scan(&paths.models_dir());
        let first = found
            .iter()
            .find(|m| m.complete)
            .ok_or_else(|| anyhow!("В ./models/ нет полных моделей"))?;
        eprintln!("Solo: модель не задана, использую «{}»", first.name);
        // Запоминаем выбор, чтобы следующие запуски не искали заново.
        let mut remember = config.clone();
        remember.model = first.name.clone();
        if let Err(err) = remember.save(paths) {
            eprintln!("Solo: не удалось сохранить config.toml: {err}");
        }
        runner.ensure(first.name.clone(), server_params(config));
    } else {
        runner.ensure(config.model.clone(), server_params(config));
    }
    runner
        .wait_ready(Duration::from_secs(900))
        .await
        .map(|_| ())
        .map_err(|e| anyhow!("{e}"))
}

/// Собирает промпт из аргументов и stdin.
fn collect_prompt(raw: String) -> String {
    let mut stdin_text = String::new();
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        let mut buffer = String::new();
        if stdin.lock().read_to_string(&mut buffer).is_ok() {
            stdin_text = buffer.trim_end().to_string();
        }
    }
    match (raw.trim().is_empty(), stdin_text.is_empty()) {
        (false, true) => raw,
        (true, false) => stdin_text,
        (false, false) => format!("{raw}\n\n---\n{stdin_text}"),
        (true, true) => String::new(),
    }
}

/// `solo plan`: состояние задач, план этапов и анализ выполнимости из консоли.
///
/// Модель не вызывается: команда показывает, что агент уже спланировал, либо
/// строит план по локальным правилам (`--task`) — это и есть проверка A–D.
fn plan_command(
    paths: &Paths,
    config: &AppConfig,
    chat: Option<String>,
    task: Option<String>,
    needs: Option<String>,
    list: bool,
    workspace: Option<String>,
) -> Result<i32> {
    let mut store = crate::taskstate::TaskStateStore::load(paths);

    // Workspace: аргумент перекрывает настройки, иначе — глобальные корни.
    let workspace = workspace.unwrap_or_default();
    let roots = if workspace.trim().is_empty() {
        crate::workspace::Roots::homespace_only(paths.root.clone())
    } else {
        crate::workspace::Roots::from_config(paths.root.clone(), &workspace)
    };

    // Декомпозиция и план без модели: этапы A, B, C, D по локальным правилам.
    if let Some(task) = task {
        let mut state = crate::pipeline::start_task(&task, "cli");
        let decomposition = crate::pipeline::parse_decomposition("", &state.task);
        let mut decomposition = decomposition;
        // Явный список нужных инструментов: так этап C проверяется на реальной
        // нехватке, не дожидаясь, пока модель угадает имена.
        let required: Vec<String> = needs
            .unwrap_or_default()
            .split([',', ';'])
            .map(|tool| tool.trim().to_string())
            .filter(|tool| !tool.is_empty())
            .collect();
        if !required.is_empty() {
            if let Some(first) = decomposition.subtasks.first_mut() {
                first.tools = required;
            }
        }
        crate::pipeline::apply_decomposition(&mut state, decomposition);
        let availability = tools_availability(paths, &roots);
        crate::pipeline::apply_inventory(&mut state, &availability, "main");
        let blocked = crate::pipeline::apply_feasibility(&mut state, &availability);
        if let Some(message) = &blocked {
            println!("{message}");
            store.persist(state);
            // Код возврата 3 — остановка на этапе C: легко проверить в скриптах.
            return Ok(3);
        }
        let plan = crate::pipeline::parse_plan("", &state);
        crate::pipeline::apply_plan(&mut state, plan, config.show_plan_before_run);
        print_task_state(&state);
        store.persist(state);
        return Ok(0);
    }

    // Показать состояние конкретного чата.
    if let Some(chat) = chat {
        match store.for_chat(&chat) {
            Some(state) => print_task_state(state),
            None => {
                println!("Для чата {chat} состояния задачи нет.");
                return Ok(1);
            }
        }
        return Ok(0);
    }

    // Список: по умолчанию, если ничего не указано.
    let _ = list;
    if store.entries.is_empty() {
        println!("Состояний задач нет.");
        println!("Постройте план без модели: solo plan --task \"Собрать проект и прогнать тесты\"");
        return Ok(0);
    }
    println!("{:<26} {:<10} {:<6} ЗАДАЧА", "ЧАТ/ВЛАДЕЛЕЦ", "СТАТУС", "ЭТАПЫ");
    for state in &store.entries {
        let owner = if state.chat_id.trim().is_empty() {
            format!("owner:{}", state.owner)
        } else {
            state.chat_id.clone()
        };
        let (done, total) = state.progress();
        println!(
            "{:<26} {:<10} {:<6} {}",
            truncate(&owner, 25),
            state.status.label(),
            format!("{done}/{total}"),
            truncate(&crate::taskstate::one_line(&state.task, 60), 59)
        );
    }
    Ok(0)
}

/// Инструменты, которые реально доступны агенту в этих корнях.
fn tools_availability(
    paths: &Paths,
    roots: &crate::workspace::Roots,
) -> crate::pipeline::ToolAvailability {
    let mut registry = crate::tools::ToolRegistry::load(paths);
    registry.set_workspace(roots.workspace.clone());
    crate::pipeline::ToolAvailability::new(
        registry
            .enabled_specs()
            .iter()
            .map(|spec| spec.name.clone())
            .collect(),
    )
}

/// Печать состояния задачи: подзадачи, инструменты, анализ, план.
fn print_task_state(state: &crate::taskstate::TaskState) {
    println!("Задача: {}", state.task.trim());
    println!(
        "Статус: {} · этапов {}/{} · подзадач {}",
        state.status.label(),
        state.progress().0,
        state.progress().1,
        state.subtasks.len()
    );
    if !state.subtasks.is_empty() {
        println!("\nA. Декомпозиция:");
        for subtask in &state.subtasks {
            let tools = if subtask.tools.is_empty() {
                String::new()
            } else {
                format!(" [{}]", subtask.tools.join(", "))
            };
            println!(
                "  {} {}{} — готово, когда: {}",
                subtask.status.glyph(),
                subtask.goal,
                tools,
                if subtask.done_criteria.trim().is_empty() {
                    "—"
                } else {
                    &subtask.done_criteria
                }
            );
        }
    }
    if let Some(inventory) = &state.inventory {
        println!("\nB. Инструменты ({}):", inventory.tools.len());
        println!("  {}", inventory.tools.join(", "));
        for sub in &inventory.subagents {
            println!("  через субагента {}: {}", sub.agent, sub.tools.join(", "));
        }
    }
    println!(
        "\nC. Выполнимость: {}",
        if state.feasibility.checked_at == 0 {
            "не проверялась".to_string()
        } else if state.feasibility.ok {
            "все инструменты на месте".to_string()
        } else {
            format!("не хватает: {}", state
                .feasibility
                .missing
                .iter()
                .map(|entry| format!("{} (для «{}»)", entry.tool, entry.subtask))
                .collect::<Vec<_>>()
                .join(", "))
        }
    );
    if state.stages.is_empty() {
        println!("\nD. План: не построен (работа на этапе C остановлена)");
    } else {
        println!("\nD. План этапов:");
        for (idx, stage) in state.stages.iter().enumerate() {
            println!(
                "  {}. [{}] {} · {}",
                idx + 1,
                stage.status.label(),
                stage.title,
                if stage.tools.is_empty() {
                    "без инструментов".to_string()
                } else {
                    stage.tools.join(", ")
                }
            );
        }
    }
    if !state.blockers.is_empty() {
        println!("\nБлокеры:");
        for blocker in &state.blockers {
            println!("  - {}", blocker.reason);
        }
    }
}

/// Одноразовые команды из консоли: `solo cmd run|list|add|rm`.
///
/// История не сохраняется в чаты — это принципиальное отличие от `solo run`.
async fn command_mode(paths: &Paths, config: &AppConfig, action: CommandCmd) -> Result<i32> {
    let mut store = crate::commands::CommandStore::load(paths);
    match action {
        CommandCmd::List => {
            if store.commands.is_empty() {
                println!("Сохранённых команд нет.");
                println!("Создайте: solo cmd add --name \"Сводка\" --prompt \"Сделай сводку за {{date}}\"");
                return Ok(0);
            }
            println!("{:<24} {:<40} ID", "ИМЯ", "ПРОМПТ");
            for cmd in &store.commands {
                println!(
                    "{:<24} {:<40} {}",
                    truncate(&cmd.name, 23),
                    truncate(&cmd.prompt.replace('\n', " "), 39),
                    cmd.id
                );
            }
            Ok(0)
        }
        CommandCmd::Add { name, prompt } => {
            let cmd = crate::commands::Command::new(name.clone(), prompt);
            store.upsert(cmd.clone());
            store.save()?;
            println!("Команда «{name}» сохранена (id {}).", cmd.id);
            println!("Запуск: solo cmd run \"{name}\"");
            Ok(0)
        }
        CommandCmd::Rm { name } => {
            let Some(cmd) = store.get(&name).cloned() else {
                return Err(anyhow!("Команда «{name}» не найдена"));
            };
            store.remove(&cmd.id);
            store.save()?;
            println!("Команда «{}» удалена", cmd.name);
            Ok(0)
        }
        CommandCmd::Run { text, input } => {
            let joined = text.join(" ");
            // Первый аргумент может быть именем сохранённой команды.
            let (prompt_template, agent) = match store.get(&joined) {
                Some(cmd) => (cmd.prompt.clone(), cmd.agent.clone()),
                None => (joined.clone(), String::new()),
            };
            if prompt_template.trim().is_empty() {
                return Err(anyhow!(
                    "Пустая команда. Пример: solo cmd run \"Объясни код\" или solo cmd run \"Сводка\""
                ));
            }
            let user_input = input.unwrap_or_default();
            let prompt = crate::commands::render(&prompt_template, &user_input);
            eprintln!("Solo: одноразовая команда (история не сохраняется)");
            let mut flags = GlobalFlags::default();
            if !agent.trim().is_empty() {
                flags.agent = Some(agent);
            }
            single_shot(paths, config, &flags, prompt).await
        }
    }
}

async fn single_shot(
    paths: &Paths,
    config: &AppConfig,
    flags: &GlobalFlags,
    prompt: String,
) -> Result<i32> {
    let prompt = collect_prompt(prompt);
    if prompt.trim().is_empty() {
        return Err(anyhow!(
            "Пустой промпт. Пример: solo run \"Объясни этот код\" или cat file | solo run \"...\""
        ));
    }

    let runner = Runner::spawn(paths.clone());

    let result = async {
        prepare_server(paths, config, &runner).await?;
        let status = runner.status();

        let profile = config.active_profile();
        let system = effective_system_prompt(&profile.system_prompt, profile.output_mode);
        let mut messages = Vec::new();
        if !system.trim().is_empty() {
            messages.push(RequestMessage::system(system));
        }
        let history = load_cli_history(paths, config, flags);
        for (role, content) in &history {
            match role.as_str() {
                "user" => messages.push(RequestMessage::user(content.clone())),
                "assistant" => messages.push(RequestMessage::assistant(content.clone())),
                _ => {}
            }
        }
        messages.push(RequestMessage::user(prompt.clone()));

        let request = ChatRequest {
            messages,
            temperature: profile.temperature.unwrap_or(config.temperature),
            top_p: config.top_p,
            max_tokens: profile.max_tokens.unwrap_or(config.max_tokens),
            stop: profile.stop.clone(),
            output_mode: profile.output_mode,
            stream: true,
            ..Default::default()
        };

        let client = LlamaClient::new(status.base_url(), status.model.clone());
        let (tx, mut rx) = unbounded_channel();
        let request_clone = request.clone();
        let stream_task = tokio::spawn(async move { client.stream(&request_clone, Some(tx)).await });

        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        while let Some(event) = rx.recv().await {
            match event {
                StreamEvent::Delta(text) => {
                    // В stdout идёт только чистый ответ — чтобы `| jq .` и pipe не ломались.
                    let _ = write!(out, "{text}");
                    let _ = out.flush();
                }
                StreamEvent::Reasoning(text) => {
                    // «Размышления» модели — только в stderr, для отладки.
                    if std::env::var_os("SOLO_SHOW_REASONING").is_some() {
                        let _ = write!(std::io::stderr(), "{text}");
                    }
                }
                StreamEvent::Failed(err) => {
                    let _ = writeln!(out);
                    eprintln!("Solo: {err}");
                }
                StreamEvent::Started | StreamEvent::Done(_) => {}
                StreamEvent::Cancelled => {}
                StreamEvent::ToolCall(_) => {}
            }
        }
        let _ = writeln!(out);
        let _ = out.flush();

        let outcome = stream_task
            .await
            .map_err(|e| anyhow!("Задача генерации прервана: {e}"))??;

        if !flags.no_history && !flags.clean {
            save_cli_history(paths, config, &prompt, &outcome.text);
        }

        eprintln!(
            "Solo: {} ток., {:.1} ток/с, {:.1} с",
            outcome.completion_tokens,
            outcome.tok_per_sec,
            outcome.elapsed.as_secs_f32()
        );
        runner.report_tok_per_sec(outcome.tok_per_sec);
        Ok::<i32, anyhow::Error>(0)
    }
    .await;

    runner.shutdown();
    // Дадим актору завершить дочерний процесс.
    runner.wait_stopped(Duration::from_secs(6)).await;
    result
}

fn load_cli_history(
    paths: &Paths,
    config: &AppConfig,
    flags: &GlobalFlags,
) -> Vec<(String, String)> {
    if flags.no_history || flags.clean {
        return Vec::new();
    }
    let chat_path = paths.chats_dir().join("cli-history.json");
    let Some(chat) = storage::load_chat(&chat_path) else {
        return Vec::new();
    };
    if chat.agent != config.active_agent {
        return Vec::new();
    }
    // Не тянем больше последних 12 сообщений — CLI должен быть быстрым.
    chat.messages
        .iter()
        .rev()
        .take(12)
        .rev()
        .map(|m| (m.role.as_str().to_string(), m.content.clone()))
        .collect()
}

fn save_cli_history(paths: &Paths, config: &AppConfig, prompt: &str, answer: &str) {
    let chat_path = paths.chats_dir().join("cli-history.json");
    let mut chat = storage::load_chat(&chat_path).unwrap_or_else(|| {
        let mut c = Chat::new("CLI");
        c.id = "cli-history".into();
        c
    });
    if chat.agent != config.active_agent {
        chat.messages.clear();
        chat.agent = config.active_agent.clone();
    }
    chat.messages.push(ChatMessage::new(Role::User, prompt));
    chat.messages.push(ChatMessage::new(Role::Assistant, answer));
    if chat.messages.len() > 40 {
        let drain = chat.messages.len() - 40;
        chat.messages.drain(..drain);
    }
    chat.touch();
    let _ = storage::save_chat_raw(&chat_path, &chat);
}

async fn task_command(paths: &Paths, config: &AppConfig, action: TaskCommand) -> Result<i32> {
    match action {
        TaskCommand::List => {
            let store = TaskStore::load(paths);
            if store.tasks.is_empty() {
                println!("Задач нет. Создайте: solo task add --name \"Утренний отчёт\" --prompt \"...\"");
                return Ok(0);
            }
            println!(
                "{:<28} {:<10} {:<20} {:<26} {:<12} СЛЕДУЮЩИЙ",
                "ЗАДАЧА", "СТАТУС", "РАСПИСАНИЕ", "МОДЕЛЬ", "ПОСЛЕДНИЙ"
            );
            let mut tasks = store.tasks.clone();
            let now = chrono::Local::now();
            for task in &mut tasks {
                if task.next_run.is_none() {
                    task.refresh_next_run(now);
                }
                println!(
                    "{:<28} {:<10} {:<20} {:<26} {:<12} {}",
                    truncate(&task.name, 27),
                    if task.enabled { "вкл" } else { "выкл" },
                    truncate(&task.schedule.describe(), 19),
                    truncate(if task.model.is_empty() { "модель чата" } else { &task.model }, 25),
                    task.last_run.map(storage::time_label).unwrap_or_else(|| "—".into()),
                    task.next_run_label()
                );
                if !task.last_message.is_empty() {
                    println!("    ↳ {}: {}", task.last_state.label(), truncate(&task.last_message, 90));
                }
            }
            Ok(0)
        }
        TaskCommand::Add {
            name,
            prompt,
            model,
            schedule,
            save,
            append,
        } => {
            let trigger = parse_schedule(&schedule)?;
            let mut task = TaskDefinition::new(name.clone(), prompt, model);
            task.schedule = trigger;
            if let Some(path) = save {
                task.actions = vec![TaskAction::SaveToFile { path, append }];
            }
            tasks::prepare(paths, &task)?;
            task.refresh_next_run(chrono::Local::now());
            tasks::upsert_task_file(paths, task.clone())?;
            println!(
                "Задача «{}» создана. Расписание: {}. Следующий запуск: {}",
                task.name,
                task.schedule.describe(),
                task.next_run_label()
            );
            Ok(0)
        }
        TaskCommand::Rm { name } => {
            let mut store = TaskStore::load(paths);
            let Some(task) = store.get(&name).cloned() else {
                return Err(anyhow!("Задача «{name}» не найдена"));
            };
            store.remove(&task.id);
            store.save()?;
            println!("Задача «{}» удалена", task.name);
            Ok(0)
        }
        TaskCommand::Toggle { name } => {
            let mut store = TaskStore::load(paths);
            let now = chrono::Local::now();
            let Some(task) = store.get_mut(&name) else {
                return Err(anyhow!("Задача «{name}» не найдена"));
            };
            task.enabled = !task.enabled;
            let enabled = task.enabled;
            let task_name = task.name.clone();
            task.refresh_next_run(now);
            let next = task.next_run_label();
            store.save()?;
            println!(
                "Задача «{task_name}» {} (следующий запуск: {next})",
                if enabled { "включена" } else { "выключена" }
            );
            Ok(0)
        }
        TaskCommand::Reset { name } => {
            let mut store = TaskStore::load(paths);
            let Some(task) = store.get_mut(&name) else {
                return Err(anyhow!("Задача «{name}» не найдена"));
            };
            task.history.clear();
            task.last_run = None;
            task.last_state = RunState::Never;
            task.last_message.clear();
            task.refresh_next_run(chrono::Local::now());
            let task_name = task.name.clone();
            store.save()?;
            println!("История задачи «{task_name}» очищена");
            Ok(0)
        }
        TaskCommand::Run { name } => {
            let store = TaskStore::load(paths);
            let Some(task) = store.get(&name).cloned() else {
                return Err(anyhow!("Задача «{name}» не найдена"));
            };
            tasks::prepare(paths, &task)?;
            let runner = Runner::spawn(paths.clone());
            eprintln!("Solo: выполняю задачу «{}»…", task.name);
            let result = tasks::run_task_once(paths, config, &runner, &task).await;
            runner.shutdown();
            let _ = runner.wait_stopped(Duration::from_secs(6)).await;
            match result {
                Ok(summary) => {
                    println!("✓ {}: {}", task.name, summary);
                    Ok(0)
                }
                Err(err) => {
                    eprintln!("✗ {}: {err}", task.name);
                    Ok(1)
                }
            }
        }
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

async fn daemon(paths: &Paths, config: AppConfig) -> Result<i32> {
    println!("Solo daemon: планировщик запущен. Ctrl+C — остановка.");
    let runner = Runner::spawn(paths.clone());
    if !config.model.trim().is_empty() && config.auto_start {
        runner.ensure(config.model.clone(), server_params(&config));
    }
    let chat_model = Arc::new(Mutex::new(config.model.clone()));
    let engine = TaskEngine::spawn(
        paths.clone(),
        runner.clone(),
        config.clone(),
        Arc::clone(&chat_model),
    );
    let store = TaskStore::load(paths);
    if store.tasks.is_empty() {
        println!("Задач нет — добавьте через GUI или `solo task add`.");
    } else {
        for task in &store.tasks {
            println!(
                "  • {} [{}] — {}",
                task.name,
                if task.enabled { "вкл" } else { "выкл" },
                task.schedule.describe()
            );
        }
    }

    let mut last_revision = 0u64;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\nSolo daemon: остановка…");
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(800)) => {
                let state = engine.state();
                if state.revision != last_revision {
                    last_revision = state.revision;
                    if let Some(id) = &state.running {
                        let name = state
                            .tasks
                            .iter()
                            .find(|t| &t.id == id)
                            .map(|t| t.name.clone())
                            .unwrap_or_else(|| id.clone());
                        println!("→ выполняется: {name}");
                    } else if let Some(err) = &state.last_error {
                        eprintln!("✗ {err}");
                    } else {
                        for task in &state.tasks {
                            if task.last_state == RunState::Success {
                                println!("✓ {}: {}", task.name, truncate(&task.last_message, 80));
                            }
                        }
                    }
                }
            }
        }
    }
    engine.shutdown();
    runner.shutdown();
    let _ = runner.wait_stopped(Duration::from_secs(6)).await;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_units_including_cyrillic() {
        assert_eq!(parse_duration("30s"), Some(30));
        assert_eq!(parse_duration("10m"), Some(600));
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("1d"), Some(86400));
        // Кириллические единицы занимают по два байта — регрессия на срез по байтам.
        assert_eq!(parse_duration("2ч"), Some(7200));
        assert_eq!(parse_duration("1д"), Some(86400));
        assert_eq!(parse_duration("5м"), Some(300));
        assert_eq!(parse_duration("словами"), None);
        assert_eq!(parse_duration("0m"), None);
    }

    #[test]
    fn parses_schedule_variants() {
        assert_eq!(parse_schedule("manual").unwrap(), ScheduleTrigger::Manual);
        assert_eq!(
            parse_schedule("daily 09:30").unwrap(),
            ScheduleTrigger::DailyAt {
                hour: 9,
                minute: 30
            }
        );
        assert_eq!(
            parse_schedule("15m").unwrap(),
            ScheduleTrigger::Interval { seconds: 900 }
        );
        // 5-польный cron тоже должен приниматься.
        assert!(matches!(
            parse_schedule("*/5 * * * *").unwrap(),
            ScheduleTrigger::Cron { .. }
        ));
        assert!(parse_schedule("полный бред").is_err());
        assert!(parse_schedule("daily 99:99").is_err());
    }

    #[test]
    fn truncates_cyrillic_without_panic() {
        assert_eq!(truncate("привет", 10), "привет");
        let cut = truncate("привет мир", 6);
        assert!(cut.ends_with('…'));
        // Главное — не паникуем на границе символа.
        assert!(cut.chars().count() <= 6);
    }

    /// `solo plan --task` проходит A–D без модели и сохраняет состояние.
    #[test]
    fn plan_command_builds_plan_without_model() {
        let root = std::env::temp_dir().join(format!(
            "solo_plan_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };
        let config = AppConfig::default();

        let code = plan_command(
            &paths,
            &config,
            None,
            Some("Собрать проект и прогнать тесты".to_string()),
            None,
            false,
            None,
        )
        .expect("план строится");
        assert_eq!(code, 0);

        // Состояние сохранилось и читается обратно.
        let store = crate::taskstate::TaskStateStore::load(&paths);
        let state = store.for_chat("cli").expect("состояние cli");
        assert!(!state.subtasks.is_empty(), "этап A отработал");
        assert!(!state.stages.is_empty(), "этап D отработал");
        assert!(state.feasibility.ok);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Остановка на этапе C: состояния без плана и явный блокер.
    #[test]
    fn stage_c_stops_work_when_tool_is_missing() {
        let mut state = crate::pipeline::start_task("снять скриншот", "cli");
        state.subtasks = vec![crate::taskstate::Subtask {
            id: "s1".to_string(),
            goal: "снять скриншот".to_string(),
            expected: "png".to_string(),
            done_criteria: "файл есть".to_string(),
            tools: vec!["screenshot".to_string()],
            status: crate::taskstate::SubtaskStatus::Pending,
        }];
        let availability = crate::pipeline::ToolAvailability::new(vec!["tree".to_string()]);
        crate::pipeline::apply_inventory(&mut state, &availability, "main");
        let blocked = crate::pipeline::apply_feasibility(&mut state, &availability);
        assert!(blocked.is_some());
        assert_eq!(state.status, crate::taskstate::TaskStatus::Blocked);
        assert!(state.stages.is_empty());
        assert!(!state.blockers.is_empty());
    }

    /// `solo plan --task ... --needs screenshot` — остановка с кодом 3.
    #[test]
    fn plan_command_reports_missing_tools_with_code_three() {
        let root = std::env::temp_dir().join(format!(
            "solo_plan_needs_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };
        let config = AppConfig::default();

        let code = plan_command(
            &paths,
            &config,
            None,
            Some("Снять скриншот экрана".to_string()),
            Some("screenshot".to_string()),
            false,
            None,
        )
        .expect("команда выполнилась");
        assert_eq!(code, 3, "остановка на этапе C даёт код 3");

        let store = crate::taskstate::TaskStateStore::load(&paths);
        let state = store.for_chat("cli").expect("состояние сохранено");
        assert_eq!(state.status, crate::taskstate::TaskStatus::Blocked);
        assert!(state.stages.is_empty(), "план не строится при нехватке");
        assert!(state
            .feasibility
            .missing
            .iter()
            .any(|entry| entry.tool == "screenshot"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
