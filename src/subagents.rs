//! Субагенты с микроконтекстом.
//!
//! Идея: у субагента нет полной истории диалога — перед каждым запуском ему
//! передаётся только краткое резюме предыдущей работы ([`MicroContext`]).
//! Работа идёт коротким пайплайном из трёх шагов («план» → «работа» → «резюме»),
//! после каждого шага резюме обновляется и сохраняется на диск. Это держит
//! контекст локальной модели маленьким и предсказуемым.
//!
//! Файлы:
//! * `data/subagents.toml` — список субагентов, `[[agents]]`;
//! * `data/microcontext.json` — резюме по каждому субагенту;
//! * `data/logs/tokens.log` — расход токенов по шагам (для п.3.2).

use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::client::{estimate_tokens, shorten, ChatRequest, LlamaClient, RequestMessage};
use crate::storage::{self, Paths};

/// Имя инструмента, которым главный агент делегирует задачу.
pub const DELEGATE_TOOL: &str = "delegate_to_agent";

/// Номинальный размер контекста для оценки заполнения, токенов.
///
/// Настоящий `ctx_size` знает только конфиг, а `delegate()` получает лишь пути.
/// Константа даёт стабильный процент в логе токенов и не зависит от того,
/// прочитан ли `config.toml` на момент записи.
const NOMINAL_CTX_TOKENS: u32 = 4096;

/// Лимит токенов на шаг «план»: план должен быть коротким.
const PLAN_MAX_TOKENS: u32 = 256;

/// Лимит токенов на шаг «резюме»: резюме — 2–5 предложений.
const SUMMARY_MAX_TOKENS: u32 = 256;

/// Сколько раундов вызовов инструментов разрешено субагенту за шаг «работа».
///
/// Маленькие модели любят повторять вызовы; два раунда дают им шанс исправить
/// промах, но не превращают работу в бесконечный цикл.
const MAX_TOOL_ROUNDS: usize = 2;

fn default_temperature() -> f32 {
    0.7
}

fn default_max_tokens() -> u32 {
    1024
}

fn default_enabled() -> bool {
    true
}

/// Субагент: роль, модель и лимиты генерации.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgent {
    pub id: String,
    pub name: String,
    /// Системный промпт / описание роли для модели.
    #[serde(default)]
    pub description: String,
    /// Имя `.gguf`; пусто — модель чата.
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Файл `subagents.toml`: секции `[[agents]]`.
#[derive(Debug, Serialize, Deserialize, Default)]
struct AgentsFile {
    #[serde(default)]
    agents: Vec<SubAgent>,
}

/// Хранилище субагентов на диске.
#[derive(Debug, Clone)]
pub struct SubAgentStore {
    pub agents: Vec<SubAgent>,
    pub path: PathBuf,
}

impl SubAgentStore {
    /// Читает `data/subagents.toml`. Битый файл не роняет приложение:
    /// печатаем ошибку и отдаём пустой список.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.data_dir().join("subagents.toml");
        let mut agents = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<AgentsFile>(&text) {
                Ok(file) => file.agents,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Субагенты проигнорированы.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        for agent in &mut agents {
            // id может отсутствовать в TOML, который правили руками.
            if agent.id.trim().is_empty() {
                agent.id = new_agent_id();
            }
            normalize_agent(agent);
        }
        Self { agents, path }
    }

    /// Атомарная запись: временный файл + переименование.
    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = AgentsFile {
            agents: self.agents.clone(),
        };
        let text = toml::to_string_pretty(&file).context("сериализация subagents.toml")?;
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Поиск по id или имени (имя — без учёта регистра).
    pub fn get(&self, id_or_name: &str) -> Option<&SubAgent> {
        let key = id_or_name.trim();
        let lowered = key.to_lowercase();
        self.agents
            .iter()
            .find(|agent| agent.id == key || agent.name.to_lowercase() == lowered)
    }

    pub fn get_mut(&mut self, id_or_name: &str) -> Option<&mut SubAgent> {
        let key = id_or_name.trim().to_string();
        let lowered = key.to_lowercase();
        self.agents
            .iter_mut()
            .find(|agent| agent.id == key || agent.name.to_lowercase() == lowered)
    }

    /// Вставка по id: существующая запись заменяется, новая добавляется.
    pub fn upsert(&mut self, mut agent: SubAgent) {
        if agent.id.trim().is_empty() {
            agent.id = new_agent_id();
        }
        normalize_agent(&mut agent);
        if let Some(existing) = self.agents.iter_mut().find(|item| item.id == agent.id) {
            *existing = agent;
        } else {
            self.agents.push(agent);
        }
    }

    /// Удаление по id или имени; `true`, если что-то удалили.
    pub fn remove(&mut self, id: &str) -> bool {
        let key = id.trim().to_string();
        let lowered = key.to_lowercase();
        let before = self.agents.len();
        if let Some(pos) = self
            .agents
            .iter()
            .position(|agent| agent.id == key || agent.name.to_lowercase() == lowered)
        {
            self.agents.remove(pos);
        }
        self.agents.len() != before
    }

    /// Новый субагент с готовыми значениями по умолчанию и сгенерированным id.
    pub fn new_agent(name: &str) -> SubAgent {
        SubAgent {
            id: new_agent_id(),
            name: name.trim().to_string(),
            description: String::new(),
            model: String::new(),
            temperature: default_temperature(),
            max_tokens: default_max_tokens(),
            enabled: default_enabled(),
        }
    }
}

/// Генерирует уникальный id субагента.
fn new_agent_id() -> String {
    format!("sub-{}", storage::new_id(storage::now_unix()))
}

/// Приводит поля субагента в допустимые границы.
fn normalize_agent(agent: &mut SubAgent) {
    agent.temperature = agent.temperature.clamp(0.0, 2.0);
    if agent.max_tokens == 0 {
        agent.max_tokens = default_max_tokens();
    }
}

/// Микроконтекст субагента: краткое резюме вместо полной истории.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicroContext {
    pub agent_id: String,
    /// 2–5 предложений о последнем действии.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub updated: i64,
    /// Сколько шагов пайплайна пройдено.
    #[serde(default)]
    pub steps: u32,
}

/// Файл `microcontext.json`.
#[derive(Debug, Serialize, Deserialize, Default)]
struct MicroContextFile {
    #[serde(default)]
    entries: Vec<MicroContext>,
}

/// Хранилище микроконтекстов субагентов.
#[derive(Debug, Clone)]
pub struct MicroContextStore {
    pub entries: Vec<MicroContext>,
    pub path: PathBuf,
}

impl MicroContextStore {
    /// Читает `data/microcontext.json`; битый JSON не роняет приложение.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.data_dir().join("microcontext.json");
        let entries = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<MicroContextFile>(&text) {
                Ok(file) => file.entries,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Микроконтекст сброшен.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self { entries, path }
    }

    /// Атомарная запись: временный файл + переименование.
    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = MicroContextFile {
            entries: self.entries.clone(),
        };
        let text = serde_json::to_string_pretty(&file)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn get(&self, agent_id: &str) -> Option<&MicroContext> {
        let key = agent_id.trim();
        self.entries.iter().find(|entry| entry.agent_id == key)
    }

    /// Вставка по `agent_id`: старая запись заменяется.
    pub fn upsert(&mut self, ctx: MicroContext) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.agent_id == ctx.agent_id)
        {
            *existing = ctx;
        } else {
            self.entries.push(ctx);
        }
    }
}

/// Запись о расходе токенов (для панели статистики).
#[derive(Debug, Clone)]
pub struct TokenUsage {
    pub agent: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub context_percent: f32,
    /// Момент записи, unix-время. Отметку в файле ставит `append_log`.
    #[allow(dead_code)]
    pub at: i64,
}

/// Пишет строку расхода токенов в `data/logs/tokens.log`.
///
/// Формат строки — `agent=... | prompt=... | completion=... | ctx=...%`,
/// отметку времени `[ГГГГ-ММ-ДД ЧЧ:ММ:СС]` добавляет [`storage::append_log`].
/// Ошибка записи в лог не должна ломать работу, поэтому она игнорируется.
pub fn log_usage(paths: &Paths, usage: &TokenUsage) {
    let line = format!(
        "agent={} | prompt={} | completion={} | ctx={:.1}%",
        usage.agent.trim(),
        usage.prompt_tokens,
        usage.completion_tokens,
        usage.context_percent
    );
    storage::append_log(&paths.logs_dir().join("tokens.log"), &line);
}

/// Последние `limit` непустых строк `tokens.log`; нет файла — пустой список.
#[allow(dead_code)]
pub fn read_usage_log(paths: &Paths, limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let path = paths.logs_dir().join("tokens.log");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(limit);
    lines[start..].iter().map(|line| line.to_string()).collect()
}

/// Делегирование задачи субагенту.
#[derive(Debug, Clone)]
pub struct DelegateRequest {
    pub agent: String,
    pub task: String,
}

/// Результат делегирования.
#[derive(Debug, Clone)]
pub struct DelegateResult {
    pub agent: String,
    pub ok: bool,
    pub content: String,
    /// Резюме для микроконтекста (результат шага 3).
    pub summary: String,
    /// Что делалось по шагам.
    #[allow(dead_code)]
    pub steps: Vec<String>,
    /// Субагент просит эскалацию: его модели/инструментов не хватило.
    ///
    /// `Some(причина)` — основной агент решает, что делать с подзадачей:
    /// сделать самому, передать другому субагенту или вернуть пользователю.
    pub escalation: Option<String>,
    /// Краткое состояние задачи субагента (для родителя и UI).
    pub task_state: Option<crate::taskstate::TaskState>,
}

impl DelegateResult {
    /// Был ли запрос эскалации.
    pub fn needs_escalation(&self) -> bool {
        self.escalation.is_some()
    }

    /// Строка для истории действий: шаги + эскалация.
    pub fn steps_label(&self) -> String {
        let mut label = if self.steps.is_empty() {
            "—".to_string()
        } else {
            self.steps.join(" → ")
        };
        if let Some(reason) = &self.escalation {
            label.push_str(&format!(" · эскалация: {reason}"));
        }
        label
    }
}

/// Результат одного шага пайплайна.
struct StepOutcome {
    text: String,
    prompt_tokens: u32,
    completion_tokens: u32,
}

/// Запускает субагента пайплайном «план → работа → резюме».
///
/// `client` уже настроен на нужный `base_url` и модель (поле [`SubAgent::model`]
/// здесь не используется — выбор модели остаётся за вызывающим кодом).
/// Стартовый контекст — только `microcontext.summary` и новая задача;
/// полная история диалога субагенту не передаётся.
#[allow(dead_code)]
pub async fn delegate(
    paths: &Paths,
    store: &MicroContextStore,
    agent: &SubAgent,
    task: &str,
    client: &LlamaClient,
) -> DelegateResult {
    delegate_full(paths, store, agent, task, client, None, DelegateBrief::default()).await
}

/// То же, но с workspace сессии: субагент работает в том же проекте.
///
/// `None` — субагент ограничен только homespace.
#[allow(dead_code)]
pub async fn delegate_in(
    paths: &Paths,
    store: &MicroContextStore,
    agent: &SubAgent,
    task: &str,
    client: &LlamaClient,
    workspace: Option<PathBuf>,
) -> DelegateResult {
    delegate_full(
        paths,
        store,
        agent,
        task,
        client,
        workspace,
        DelegateBrief::default(),
    )
    .await
}

/// Что основной агент передаёт субагенту вместе с задачей.
#[derive(Debug, Clone, Default)]
pub struct DelegateBrief {
    /// Часть состояния задачи: подзадача, критерий готовности, план.
    pub state: Option<crate::taskstate::TaskState>,
    /// Инструменты, доступные субагенту (из его workspace).
    pub availability: crate::pipeline::ToolAvailability,
    /// Чат/сессия родителя — для журнала файловых операций.
    #[allow(dead_code)]
    pub parent_chat: String,
    pub session_id: String,
    /// Реестр инструментов с workspace и актором субагента.
    ///
    /// Файловые инструменты субагента пишут в тот же workspace, что и у
    /// основного агента, но в журнале отмечены как `subagent:<имя>`.
    pub tools: Option<crate::tools::ToolRegistry>,
}

/// Полный запуск субагента: сжатый пайплайн A–F + микроконтекст + эскалация.
///
/// Отличия от основного агента (по требованиям блока 1 и 3):
/// * пайплайн сжатый — без показа плана пользователю, план живёт в состоянии
///   субагента;
/// * после каждого шага сохраняется и резюме микроконтекста, и состояние задачи;
/// * если инструментов не хватает (этап C) субагент не работает, а возвращает
///   наверх явный сигнал эскалации.
#[allow(clippy::too_many_arguments)]
pub async fn delegate_full(
    paths: &Paths,
    store: &MicroContextStore,
    agent: &SubAgent,
    task: &str,
    client: &LlamaClient,
    workspace: Option<PathBuf>,
    brief: DelegateBrief,
) -> DelegateResult {
    let task = task.trim();
    if task.is_empty() {
        return DelegateResult {
            agent: agent.name.clone(),
            ok: false,
            content: "Не задана задача для субагента".to_string(),
            summary: "Задача не задана".to_string(),
            steps: Vec::new(),
            escalation: None,
            task_state: None,
        };
    }

    // Сигнатура даёт `&MicroContextStore`, поэтому работаем с копией:
    // обновления сразу же пишутся на диск, оригинал не требуется менять.
    let mut contexts = MicroContextStore {
        entries: store.entries.clone(),
        path: store.path.clone(),
    };
    let previous = contexts
        .get(&agent.id)
        .map(|ctx| ctx.summary.clone())
        .unwrap_or_default();
    let mut steps_done = contexts.get(&agent.id).map(|ctx| ctx.steps).unwrap_or(0);
    let mut labels: Vec<String> = Vec::new();
    // Workspace сессии передаётся субагенту: он видит те же два корня.
    let roots = crate::workspace::Roots::new(paths.root.clone(), workspace);
    let mut system = format!("{}\n\n{}", system_prompt(agent), roots.prompt_section());

    // Состояние задачи субагента: своя часть задачи родителя или новая задача.
    let mut state = brief.state.clone().unwrap_or_else(|| {
        let mut fresh = crate::taskstate::TaskState::new(task, "");
        fresh.owner = agent.id.clone();
        fresh.simplified = true;
        fresh
    });
    state.owner = agent.id.clone();
    state.simplified = true;
    state.session_id = brief.session_id.clone();
    system.push_str("\n\n");
    system.push_str(&crate::pipeline::subagent_brief(&state));

    // A. Декомпозиция (сжатая форма пайплайна).
    if state.subtasks.is_empty() {
        let prompt = crate::pipeline::decompose_prompt(&state, true);
        match run_step(client, agent, &system, &prompt, plan_max_tokens(agent)).await {
            Ok(step) => {
                record_usage(paths, agent, &step);
                labels.push("A. декомпозиция".to_string());
                let decomposition =
                    crate::pipeline::parse_decomposition(&step.text, &state.task);
                crate::pipeline::apply_decomposition(&mut state, decomposition);
                steps_done += 1;
                persist_subagent_state(paths, &mut state);
                sync_context(&mut contexts, &agent.id, "декомпозиция", steps_done);
            }
            Err(err) => {
                let summary = format!("Этап A не выполнен: {err}");
                sync_context(&mut contexts, &agent.id, &summary, steps_done);
                return DelegateResult {
                    agent: agent.name.clone(),
                    ok: false,
                    content: format!("Ошибка на этапе A (декомпозиция): {err}"),
                    summary,
                    steps: labels,
                    escalation: None,
                    task_state: Some(state),
                };
            }
        }
    }

    // B. Инвентаризация инструментов.
    crate::pipeline::apply_inventory(&mut state, &brief.availability, &agent.name);
    labels.push("B. инструменты".to_string());
    persist_subagent_state(paths, &mut state);

    // C. Анализ выполнимости: не хватает — честная эскалация вместо обхода.
    if let Some(message) = crate::pipeline::apply_feasibility(&mut state, &brief.availability) {
        let summary = format!("Этап C: остановка — {}", snippet(&message, 500));
        sync_context(&mut contexts, &agent.id, &summary, steps_done);
        persist_subagent_state(paths, &mut state);
        return DelegateResult {
            agent: agent.name.clone(),
            ok: false,
            content: message.clone(),
            summary,
            steps: labels,
            escalation: Some(crate::taskstate::one_line(&message, 300)),
            task_state: Some(state),
        };
    }

    // Шаг 1 — план: краткое резюме предыдущей работы + новая задача.
    let plan_request = plan_prompt(&previous, task);
    let plan = match run_step(
        client,
        agent,
        &system,
        &plan_request,
        plan_max_tokens(agent),
    )
    .await
    {
        Ok(step) => {
            record_usage(paths, agent, &step);
            labels.push("план".to_string());
            steps_done += 1;
            let summary = format!("План: {}", snippet(&step.text, 400));
            save_context(&mut contexts, &agent.id, summary, steps_done);
            // D. План этапов субагента — хранится в состоянии, не показывается.
            let plan = crate::pipeline::parse_plan(&step.text, &state);
            crate::pipeline::apply_plan(&mut state, plan, false);
            persist_subagent_state(paths, &mut state);
            step.text
        }
        Err(err) => {
            let summary = format!("Шаг «план» не выполнен: {err}");
            save_context(&mut contexts, &agent.id, summary.clone(), steps_done);
            return DelegateResult {
                agent: agent.name.clone(),
                ok: false,
                content: format!("Ошибка на шаге «план»: {err}"),
                summary,
                steps: labels,
                escalation: None,
                task_state: Some(state),
            };
        }
    };

    // Шаг 2 — работа по плану. План и задача, но без прошлой истории.
    let work_request = work_prompt(&plan, task);
    // Инструменты субагенту передаются, если он получил реестр: файловые
    // операции идут в workspace сессии с отметкой `subagent:<имя>` в журнале.
    let content = match work_with_tools(
        client,
        agent,
        &system,
        &work_request,
        brief.tools.as_ref(),
    )
    .await
    {
        Ok(step) => {
            record_usage(paths, agent, &step);
            labels.push("работа".to_string());
            steps_done += 1;
            let summary = format!("Сделано: {}", snippet(&step.text, 600));
            save_context(&mut contexts, &agent.id, summary, steps_done);
            // E. Результат этапа фиксируется сразу после шага.
            if let Some(stage_id) = state
                .next_pending()
                .map(|stage| stage.id.clone())
                .or_else(|| state.stages.first().map(|stage| stage.id.clone()))
            {
                crate::pipeline::begin_stage(&mut state, &stage_id);
                crate::pipeline::complete_stage(
                    &mut state,
                    &stage_id,
                    snippet(&step.text, 300),
                    true,
                );
            }
            persist_subagent_state(paths, &mut state);
            step.text
        }
        Err(err) => {
            let summary = format!("Шаг «работа» не выполнен: {err}");
            save_context(&mut contexts, &agent.id, summary.clone(), steps_done);
            if let Some(stage_id) = state
                .current_stage
                .clone()
                .or_else(|| state.stages.first().map(|stage| stage.id.clone()))
            {
                crate::pipeline::deviate(&mut state, &stage_id, format!("{err}"), None);
            }
            persist_subagent_state(paths, &mut state);
            return DelegateResult {
                agent: agent.name.clone(),
                ok: false,
                content: format!("Ошибка на шаге «работа»: {err}"),
                summary,
                steps: labels,
                escalation: None,
                task_state: Some(state),
            };
        }
    };

    // Шаг 3 — резюме: сжимаем сделанное в 2–5 предложений.
    let summary_request = summary_prompt(task, &content);
    let summary = match run_step(
        client,
        agent,
        &system,
        &summary_request,
        summary_max_tokens(agent),
    )
    .await
    {
        Ok(step) => {
            record_usage(paths, agent, &step);
            labels.push("резюме".to_string());
            steps_done += 1;
            let summary = snippet(&step.text, 800);
            save_context(&mut contexts, &agent.id, summary.clone(), steps_done);
            // F. Итог субагента: сверка этапов и короткая сводка в состоянии.
            crate::pipeline::finish(&mut state);
            persist_subagent_state(paths, &mut state);
            summary
        }
        Err(_) => {
            // Работа сделана — терять её из-за шага резюме нельзя,
            // поэтому берём короткий фрагмент самого результата.
            let summary = snippet(&content, 600);
            save_context(&mut contexts, &agent.id, summary.clone(), steps_done);
            crate::pipeline::finish(&mut state);
            persist_subagent_state(paths, &mut state);
            summary
        }
    };

    // Субагент может честно сказать, что не справился: это сигнал наверх.
    let escalation = crate::pipeline::parse_escalation(&content)
        .or_else(|| crate::pipeline::parse_escalation(&summary));
    if let Some(reason) = &escalation {
        state.add_blocker(format!("эскалация: {reason}"));
        persist_subagent_state(paths, &mut state);
        labels.push("эскалация".to_string());
    }

    DelegateResult {
        agent: agent.name.clone(),
        // Эскалация — не успех: родитель обязан решить, что делать дальше.
        ok: escalation.is_none(),
        content,
        summary,
        steps: labels,
        escalation,
        task_state: Some(state),
    }
}

/// Сохраняет состояние задачи субагента в `data/task_states.json`.
///
/// Ошибка записи не прерывает работу: состояние — вспомогательное.
fn persist_subagent_state(paths: &Paths, state: &mut crate::taskstate::TaskState) {
    state.touch();
    let mut store = crate::taskstate::TaskStateStore::load(paths);
    store.persist(state.clone());
}

/// Короткая запись шага субагента в микроконтекст.
fn sync_context(store: &mut MicroContextStore, agent_id: &str, note: &str, steps: u32) {
    save_context(store, agent_id, note.to_string(), steps);
}

/// Системный промпт субагента; пустое описание заменяется дефолтной ролью.
fn system_prompt(agent: &SubAgent) -> String {
    let description = agent.description.trim();
    if description.is_empty() {
        format!(
            "Ты — субагент «{}». Выполняй задачу точно и по делу, без лишних вступлений.",
            agent.name.trim()
        )
    } else {
        description.to_string()
    }
}

/// Лимит токенов на шаг «план».
fn plan_max_tokens(agent: &SubAgent) -> u32 {
    agent.max_tokens.clamp(32, PLAN_MAX_TOKENS)
}

/// Лимит токенов на шаг «резюме».
fn summary_max_tokens(agent: &SubAgent) -> u32 {
    agent.max_tokens.clamp(32, SUMMARY_MAX_TOKENS)
}

/// Промпт шага «план».
fn plan_prompt(previous: &str, task: &str) -> String {
    let mut out = String::new();
    let previous = previous.trim();
    if !previous.is_empty() {
        out.push_str("Контекст предыдущей работы (краткое резюме):\n");
        out.push_str(previous);
        out.push_str("\n\n");
    }
    out.push_str("Задача:\n");
    out.push_str(task);
    out.push_str("\n\nСоставь краткий план из 2–3 пунктов. Только пункты, без пояснений.");
    out
}

/// Промпт шага «работа».
fn work_prompt(plan: &str, task: &str) -> String {
    format!(
        "План:\n{plan}\n\nЗадача:\n{task}\n\nВыполни задачу по плану и верни готовый результат."
    )
}

/// Промпт шага «резюме».
fn summary_prompt(task: &str, content: &str) -> String {
    format!(
        "Задача:\n{task}\n\nЧто сделано:\n{}\n\nСожми сделанное в 2–5 предложений. \
         Только резюме, без списков и вступлений.",
        shorten(content, 4000)
    )
}

/// Один запрос к модели с подсчётом токенов промпта.
async fn run_step(
    client: &LlamaClient,
    agent: &SubAgent,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> Result<StepOutcome> {
    let mut messages = Vec::new();
    if !system.trim().is_empty() {
        messages.push(RequestMessage::system(system.trim()));
    }
    messages.push(RequestMessage::user(user.to_string()));
    let request = ChatRequest {
        messages,
        temperature: agent.temperature,
        max_tokens,
        stream: false,
        ..Default::default()
    };
    let outcome = client
        .complete(&request)
        .await
        .map_err(|err| anyhow!("{err}"))?;
    let text = outcome.text.trim().to_string();
    if text.is_empty() {
        return Err(anyhow!("модель вернула пустой ответ"));
    }
    Ok(StepOutcome {
        prompt_tokens: estimate_tokens(&format!("{system}\n{user}")),
        completion_tokens: outcome.completion_tokens,
        text,
    })
}

/// Шаг «работа» с инструментами: субагент может вызывать свои тулзы.
///
/// Цикл ограничен [`MAX_TOOL_ROUNDS`]: локальная модель легко зацикливается
/// на повторных вызовах, а нам нужен результат, а не бесконечный цикл.
/// Файловые операции идут через реестр из [`DelegateBrief`] — в том же
/// workspace, что у основного агента, с отметкой в журнале `subagent:<имя>`.
async fn work_with_tools(
    client: &LlamaClient,
    agent: &SubAgent,
    system: &str,
    user: &str,
    tools: Option<&crate::tools::ToolRegistry>,
) -> Result<StepOutcome> {
    let Some(registry) = tools else {
        return run_step(client, agent, system, user, agent.max_tokens).await;
    };
    if registry.enabled_specs().is_empty() {
        return run_step(client, agent, system, user, agent.max_tokens).await;
    }

    let mut messages: Vec<RequestMessage> = Vec::new();
    if !system.trim().is_empty() {
        messages.push(RequestMessage::system(system.trim()));
    }
    messages.push(RequestMessage::user(user.to_string()));

    let mut prompt_tokens = estimate_tokens(&format!("{system}\n{user}"));
    let mut completion_tokens = 0u32;
    let mut last_text = String::new();

    for round in 0..=MAX_TOOL_ROUNDS {
        let request = ChatRequest {
            messages: messages.clone(),
            temperature: agent.temperature,
            max_tokens: agent.max_tokens,
            stream: false,
            tools: Some(registry.to_openai_tools()),
            tool_choice: None,
            ..Default::default()
        };
        let outcome = client
            .complete(&request)
            .await
            .map_err(|err| anyhow!("{err}"))?;
        completion_tokens += outcome.completion_tokens;
        let calls = outcome.tool_calls.clone();
        let text = outcome.text.trim().to_string();
        if !text.is_empty() {
            last_text = text.clone();
        }
        if calls.is_empty() || round == MAX_TOOL_ROUNDS {
            break;
        }
        // Результаты инструментов возвращаем модели как наблюдение.
        let mut observation = String::new();
        for call in &calls {
            let output = registry.execute(call).await;
            observation.push_str(&format!(
                "[инструмент {} {}] {}\n{}\n\n",
                call.name,
                serde_json::to_string(&call.arguments).unwrap_or_default(),
                if output.ok { "ok" } else { "ошибка" },
                output.content
            ));
        }
        if !text.is_empty() {
            messages.push(RequestMessage::assistant(text));
        }
        messages.push(RequestMessage::user(format!(
            "Результаты инструментов:\n\n{observation}\nПродолжи работу. Заверши ответом \
             результата, без лишних вызовов."
        )));
        prompt_tokens += estimate_tokens(&observation);
    }

    if last_text.is_empty() {
        return Err(anyhow!("модель вернула пустой ответ"));
    }
    Ok(StepOutcome {
        text: last_text,
        prompt_tokens,
        completion_tokens,
    })
}

/// Обновляет и сохраняет микроконтекст субагента.
///
/// Ошибка записи не прерывает пайплайн: работа важнее лога.
fn save_context(store: &mut MicroContextStore, agent_id: &str, summary: String, steps: u32) {
    store.upsert(MicroContext {
        agent_id: agent_id.to_string(),
        summary,
        updated: storage::now_unix(),
        steps,
    });
    if let Err(err) = store.save() {
        eprintln!(
            "Solo: не удалось сохранить {}: {err}",
            store.path.display()
        );
    }
}

/// Пишет расход токенов шага в лог.
fn record_usage(paths: &Paths, agent: &SubAgent, step: &StepOutcome) {
    log_usage(
        paths,
        &TokenUsage {
            agent: agent.name.clone(),
            prompt_tokens: step.prompt_tokens,
            completion_tokens: step.completion_tokens,
            context_percent: context_percent(step.prompt_tokens),
            at: storage::now_unix(),
        },
    );
}

/// Заполнение контекста в процентах от номинального размера.
fn context_percent(prompt_tokens: u32) -> f32 {
    let percent = prompt_tokens as f32 / NOMINAL_CTX_TOKENS as f32 * 100.0;
    percent.clamp(0.0, 100.0)
}

/// Схлопывает пробелы и переводы строк в один пробел.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Короткий фрагмент текста для микроконтекста.
fn snippet(text: &str, max: usize) -> String {
    let flat = one_line(text);
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max).collect();
    format!("{cut}…")
}

/// Достаёт вызовы `delegate_to_agent` из текста ответа модели.
///
/// Поддерживаются:
/// * блок кода с языком `tool`, внутри — JSON-объект или массив;
/// * строка `TOOL: delegate_to_agent {"agent": "...", "task": "..."}`;
/// * просто JSON-объект с `"name": "delegate_to_agent"` в тексте.
///
/// Некорректный JSON пропускается, повторы схлопываются.
pub fn parse_delegate_calls(text: &str) -> Vec<DelegateRequest> {
    let mut found: Vec<DelegateRequest> = Vec::new();
    let mut block: Option<Vec<String>> = None;

    for line in text.lines() {
        if let Some(lines) = block.as_mut() {
            if line.trim_start().starts_with("```") {
                collect_from_json(&lines.join("\n"), &mut found);
                block = None;
            } else {
                lines.push(line.to_string());
            }
            continue;
        }
        if let Some(language) = line.trim_start().strip_prefix("```") {
            if language.trim().eq_ignore_ascii_case("tool") {
                block = Some(Vec::new());
            }
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("TOOL:")
            .or_else(|| trimmed.strip_prefix("tool:"))
        {
            collect_from_tool_line(rest, &mut found);
        }
    }
    // Незакрытый блок тоже разбираем: модели иногда «забывают» закрывающие ```.
    if let Some(lines) = block {
        collect_from_json(&lines.join("\n"), &mut found);
    }

    // Общий проход по тексту: JSON-объекты упоминаются вперемешку с прозой.
    collect_from_json(text, &mut found);
    found
}

/// Разбирает строку после префикса `TOOL:`.
fn collect_from_tool_line(rest: &str, out: &mut Vec<DelegateRequest>) {
    let rest = rest.trim();
    if rest.is_empty() {
        return;
    }
    let name_end = rest
        .find(|ch: char| ch.is_whitespace() || ch == '{' || ch == '`')
        .unwrap_or(rest.len());
    let name = rest[..name_end].trim().trim_matches('`').trim();
    if !name.eq_ignore_ascii_case(DELEGATE_TOOL) {
        return;
    }
    let tail = rest[name_end..].trim().trim_matches('`').trim();
    let Some((object, _)) = json_object_at(tail) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(object) else {
        return;
    };
    if let Some(request) = request_from_arguments(&value) {
        push_unique(out, request);
    }
}

/// Собирает вызовы из JSON: одиночный объект, массив или объекты подряд.
fn collect_from_json(text: &str, out: &mut Vec<DelegateRequest>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        collect_value(&value, out);
        return;
    }
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some((object, end)) = json_object_at(&text[cursor..]) else {
            break;
        };
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(object) {
            collect_value(&value, out);
        }
        cursor += end;
    }
}

/// Рекурсивно собирает вызовы из JSON-значения.
fn collect_value(value: &serde_json::Value, out: &mut Vec<DelegateRequest>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_value(item, out);
            }
        }
        serde_json::Value::Object(_) => {
            if let Some(request) = request_from_value(value) {
                push_unique(out, request);
            }
        }
        _ => {}
    }
}

/// Превращает JSON-объект `{"name": "delegate_to_agent", "arguments": {...}}` в запрос.
fn request_from_value(value: &serde_json::Value) -> Option<DelegateRequest> {
    let object = value.as_object()?;
    let name = object.get("name").or_else(|| object.get("tool"))?;
    let name = name.as_str()?.trim();
    if !name.eq_ignore_ascii_case(DELEGATE_TOOL) {
        return None;
    }
    let arguments = object
        .get("arguments")
        .or_else(|| object.get("parameters"))
        .or_else(|| object.get("args"))?;
    match arguments {
        serde_json::Value::Object(map) => request_from_map(map),
        // Аргументы иногда приходят JSON-строкой.
        serde_json::Value::String(text) => serde_json::from_str::<serde_json::Value>(text.trim())
            .ok()
            .and_then(|value| value.as_object().and_then(request_from_map)),
        _ => None,
    }
}

/// Разбирает сами аргументы `{"agent": "...", "task": "..."}`.
fn request_from_arguments(value: &serde_json::Value) -> Option<DelegateRequest> {
    value.as_object().and_then(request_from_map)
}

fn request_from_map(map: &serde_json::Map<String, serde_json::Value>) -> Option<DelegateRequest> {
    let agent = map.get("agent")?.as_str()?.trim().to_string();
    let task = map.get("task")?.as_str()?.trim().to_string();
    if agent.is_empty() || task.is_empty() {
        return None;
    }
    Some(DelegateRequest { agent, task })
}

/// Добавляет вызов, если такого ещё нет (фенсед-блок и общий проход дублируются).
fn push_unique(out: &mut Vec<DelegateRequest>, request: DelegateRequest) {
    let duplicate = out
        .iter()
        .any(|existing| existing.agent == request.agent && existing.task == request.task);
    if !duplicate {
        out.push(request);
    }
}

/// Находит первый сбалансированный JSON-объект: `(срез, индекс за ним)`.
fn json_object_at(text: &str) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let start = text.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((&text[start..=index], index + 1));
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}

/// Описание субагентов для системного промпта главного агента.
///
/// Выключенные субагенты в промпт не попадают; пустой список — пустая строка.
pub fn agents_prompt(agents: &[SubAgent]) -> String {
    let available: Vec<&SubAgent> = agents.iter().filter(|agent| agent.enabled).collect();
    if available.is_empty() {
        return String::new();
    }
    let mut out = String::from("Доступные субагенты:\n");
    for agent in available {
        let name = agent.name.trim();
        let description = one_line(&agent.description);
        if description.is_empty() {
            out.push_str(&format!("- {name}\n"));
        } else {
            out.push_str(&format!("- {name}: {description}\n"));
        }
    }
    out.push_str(
        "Чтобы делегировать задачу, вызови инструмент delegate_to_agent(agent, task). \
         Перед распределением работ между субагентами ОБЯЗАТЕЛЬНО вызови \
         tree(project_path), чтобы увидеть структуру проекта.",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Временная папка внутри `target/`.
    fn temp_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "solo-subagents-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        );
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(unique);
        std::fs::create_dir_all(&dir).expect("временная папка создана");
        dir
    }

    fn paths_in(dir: &std::path::Path) -> Paths {
        Paths {
            root: dir.to_path_buf(),
        }
    }

    #[test]
    fn subagent_store_roundtrip_toml() {
        let dir = temp_dir("roundtrip");
        let paths = paths_in(&dir);

        let mut store = SubAgentStore::load(&paths);
        assert!(store.agents.is_empty());
        assert!(store.path.ends_with("subagents.toml"));

        let mut coder = SubAgentStore::new_agent("Кодер");
        coder.description = "Пиши только код".to_string();
        coder.model = "qwen.gguf".to_string();
        coder.temperature = 0.2;
        coder.max_tokens = 512;
        let reviewer = SubAgentStore::new_agent("Рецензент");
        store.upsert(coder.clone());
        store.upsert(reviewer.clone());
        store.save().expect("subagents.toml записан");

        let reloaded = SubAgentStore::load(&paths);
        assert_eq!(reloaded.agents.len(), 2);
        let got = reloaded
            .get("кодер")
            .expect("найден по имени без учёта регистра");
        assert_eq!(got.id, coder.id);
        assert_eq!(got.description, "Пиши только код");
        assert_eq!(got.model, "qwen.gguf");
        assert!((got.temperature - 0.2).abs() < f32::EPSILON);
        assert_eq!(got.max_tokens, 512);
        assert!(got.enabled);
        assert!(reloaded.get(&reviewer.id).is_some());
        assert!(reloaded.get("такого нет").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_subagents_toml_loads_empty() {
        let dir = temp_dir("broken");
        let paths = paths_in(&dir);
        std::fs::create_dir_all(paths.data_dir()).expect("data создана");
        std::fs::write(
            paths.data_dir().join("subagents.toml"),
            "[[agents]]\nname = \"Сломанный\"\ntemperature = ",
        )
        .expect("битый файл записан");

        let store = SubAgentStore::load(&paths);
        assert!(store.agents.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subagent_upsert_get_mut_and_remove() {
        let dir = temp_dir("crud");
        let paths = paths_in(&dir);
        let mut store = SubAgentStore::load(&paths);

        let mut agent = SubAgentStore::new_agent("Планировщик");
        agent.id = "sub-test".to_string();
        agent.description = "Разбивает работу на шаги".to_string();
        store.upsert(agent.clone());
        assert_eq!(store.agents.len(), 1);

        if let Some(found) = store.get_mut("планировщик") {
            found.enabled = false;
        }
        assert_eq!(store.get("sub-test").map(|item| item.enabled), Some(false));

        // Повторный upsert заменяет запись, а не добавляет вторую.
        store.upsert(agent.clone());
        assert_eq!(store.agents.len(), 1);
        assert!(store.get("sub-test").expect("запись есть").enabled);

        assert!(store.remove("sub-test"));
        assert!(store.agents.is_empty());
        assert!(!store.remove("sub-test"));

        let other = SubAgentStore::new_agent("Ревьюер");
        assert_ne!(agent.id, other.id, "id генерируются уникальными");
        assert_eq!(other.max_tokens, default_max_tokens());
        assert!(other.enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn microcontext_store_roundtrip_and_upsert() {
        let dir = temp_dir("microcontext");
        let paths = paths_in(&dir);

        let mut store = MicroContextStore::load(&paths);
        assert!(store.entries.is_empty());
        assert!(store.path.ends_with("microcontext.json"));

        store.upsert(MicroContext {
            agent_id: "sub-1".to_string(),
            summary: "Разобрал проект".to_string(),
            updated: 10,
            steps: 1,
        });
        store.save().expect("microcontext.json записан");

        let mut reloaded = MicroContextStore::load(&paths);
        let got = reloaded.get("sub-1").expect("запись найдена");
        assert_eq!(got.summary, "Разобрал проект");
        assert_eq!(got.steps, 1);
        assert_eq!(got.updated, 10);

        reloaded.upsert(MicroContext {
            agent_id: "sub-1".to_string(),
            summary: "Сделал второй шаг".to_string(),
            updated: 20,
            steps: 2,
        });
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.get("sub-1").map(|ctx| ctx.steps), Some(2));
        assert_eq!(
            reloaded.get("sub-1").map(|ctx| ctx.summary.as_str()),
            Some("Сделал второй шаг")
        );
        assert!(reloaded.get("sub-2").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_delegate_calls_reads_fenced_block() {
        let text = "Сначала посмотрю структуру.\n```tool\n\
                    {\"name\":\"delegate_to_agent\",\"arguments\":{\"agent\":\"Кодер\",\"task\":\"починить сборку\"}}\n\
                    ```\nГотово.";
        let calls = parse_delegate_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "Кодер");
        assert_eq!(calls[0].task, "починить сборку");
    }

    #[test]
    fn parse_delegate_calls_reads_tool_line() {
        let text = "TOOL: delegate_to_agent {\"agent\": \"Рецензент\", \"task\": \"проверить PR\"}";
        let calls = parse_delegate_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "Рецензент");
        assert_eq!(calls[0].task, "проверить PR");
    }

    #[test]
    fn parse_delegate_calls_reads_bare_json_and_arrays() {
        let text = "Лучше делегировать: {\"name\": \"delegate_to_agent\", \
                    \"arguments\": {\"agent\": \"Тест\", \"task\": \"проверить\"}} — вот так.";
        let calls = parse_delegate_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "Тест");

        let array = "```tool\n[{\"name\":\"delegate_to_agent\",\"arguments\":{\"agent\":\"A\",\"task\":\"1\"}},\
                      {\"name\":\"delegate_to_agent\",\"arguments\":{\"agent\":\"B\",\"task\":\"2\"}}]\n```";
        let calls = parse_delegate_calls(array);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].task, "1");
        assert_eq!(calls[1].agent, "B");
    }

    #[test]
    fn parse_delegate_calls_skips_garbage() {
        assert!(parse_delegate_calls("").is_empty());
        assert!(parse_delegate_calls("просто текст без вызовов").is_empty());
        assert!(parse_delegate_calls("TOOL:").is_empty());
        assert!(parse_delegate_calls("TOOL: delegate_to_agent {\"agent\": }").is_empty());
        assert!(parse_delegate_calls(
            "TOOL: read_file {\"path\":\"src/main.rs\"}"
        )
        .is_empty());
        assert!(parse_delegate_calls("{\"name\":\"delegate_to_agent\"}").is_empty());
        assert!(parse_delegate_calls(
            "{\"name\":\"delegate_to_agent\",\"arguments\":{\"agent\":\"\",\"task\":\"x\"}}"
        )
        .is_empty());
        // Дубли одного и того же вызова схлопываются.
        let twice = "TOOL: delegate_to_agent {\"agent\":\"A\",\"task\":\"t\"}\n\
                     {\"name\":\"delegate_to_agent\",\"arguments\":{\"agent\":\"A\",\"task\":\"t\"}}";
        assert_eq!(parse_delegate_calls(twice).len(), 1);
    }

    #[test]
    fn agents_prompt_empty_and_filled() {
        assert_eq!(agents_prompt(&[]), "");

        let mut coder = SubAgentStore::new_agent("Кодер");
        coder.description = "Пишет код".to_string();
        let mut disabled = SubAgentStore::new_agent("Выключенный");
        disabled.enabled = false;

        let prompt = agents_prompt(&[coder, disabled]);
        assert!(prompt.contains("Кодер"));
        assert!(prompt.contains("Пишет код"));
        assert!(!prompt.contains("Выключенный"));
        assert!(prompt.contains(DELEGATE_TOOL));
        assert!(prompt.contains("tree(project_path)"));

        let mut off = SubAgentStore::new_agent("Только выключенный");
        off.enabled = false;
        assert_eq!(agents_prompt(&[off]), "");
    }

    #[test]
    fn log_usage_writes_lines_and_reads_tail() {
        let dir = temp_dir("tokens");
        let paths = paths_in(&dir);

        assert!(read_usage_log(&paths, 10).is_empty());

        log_usage(
            &paths,
            &TokenUsage {
                agent: "Кодер".to_string(),
                prompt_tokens: 123,
                completion_tokens: 45,
                context_percent: 12.3,
                at: 1_700_000_000,
            },
        );
        log_usage(
            &paths,
            &TokenUsage {
                agent: "Рецензент".to_string(),
                prompt_tokens: 200,
                completion_tokens: 10,
                context_percent: 4.9,
                at: 1_700_000_100,
            },
        );

        let log_path = paths.logs_dir().join("tokens.log");
        assert!(log_path.is_file(), "tokens.log создан");
        let raw = std::fs::read_to_string(&log_path).expect("лог читается");
        assert!(raw.contains("agent=Кодер"));
        assert!(raw.contains("prompt=123"));
        assert!(raw.contains("completion=45"));
        assert!(raw.contains("ctx=12.3%"));

        let lines = read_usage_log(&paths, 10);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("agent=Кодер"));
        assert!(lines[1].contains("agent=Рецензент"));

        let tail = read_usage_log(&paths, 1);
        assert_eq!(tail.len(), 1);
        assert!(tail[0].contains("agent=Рецензент"));

        assert!(read_usage_log(&paths, 0).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snippet_and_context_percent_are_sane() {
        assert_eq!(snippet("a\n\n b\tc", 100), "a b c");
        assert_eq!(snippet("абвгд", 3), "абв…");
        assert!((context_percent(4096) - 100.0).abs() < f32::EPSILON);
        assert!((context_percent(0)).abs() < f32::EPSILON);
        assert!((context_percent(u32::MAX) - 100.0).abs() < f32::EPSILON);
    }

    /// Недостаток инструментов: субагент не идёт «в обход», а эскалирует.
    ///
    /// Модель здесь не вызывается вовсе: этап C отсекает работу раньше, поэтому
    /// тест честно проверяет правило, а не заглушку.
    #[tokio::test]
    async fn subagent_escalates_when_tools_are_missing() {
        let dir = temp_dir("escalate");
        let paths = paths_in(&dir);
        let agent = SubAgentStore::new_agent("Малыш");
        // Клиент не используется: до сети дело не доходит.
        let client = LlamaClient::new("http://127.0.0.1:1", "test-model");
        let contexts = MicroContextStore::load(&paths);

        // Родитель передал подзадачу, для которой нужен недоступный инструмент.
        let mut part = crate::taskstate::TaskState::new("снять скриншот экрана", "");
        part.owner = agent.id.clone();
        part.subtasks = vec![crate::taskstate::Subtask {
            id: "s1".to_string(),
            goal: "снять скриншот".to_string(),
            expected: "png".to_string(),
            done_criteria: "файл существует".to_string(),
            tools: vec!["screenshot".to_string()],
            status: crate::taskstate::SubtaskStatus::Pending,
        }];
        let brief = DelegateBrief {
            state: Some(part),
            availability: crate::pipeline::ToolAvailability::new(vec![
                "tree".to_string(),
                "read_file".to_string(),
            ]),
            parent_chat: "chat-1".to_string(),
            session_id: "sess-1".to_string(),
            tools: None,
        };

        let result = delegate_full(
            &paths,
            &contexts,
            &agent,
            "снять скриншот экрана",
            &client,
            None,
            brief,
        )
        .await;

        assert!(!result.ok, "эскалация — не успех");
        assert!(result.needs_escalation());
        let reason = result.escalation.clone().unwrap_or_default();
        assert!(reason.contains("screenshot"), "{reason}");
        assert!(result.content.contains("не хватает инструментов"));
        assert!(result.steps.contains(&"B. инструменты".to_string()));
        assert!(
            !result.steps.contains(&"работа".to_string()),
            "до работы дело доходить не должно: {:?}",
            result.steps
        );

        // Состояние субагента сохранено и помечено блокером.
        let state = result.task_state.expect("состояние возвращено");
        assert_eq!(state.status, crate::taskstate::TaskStatus::Blocked);
        assert!(!state.blockers.is_empty());
        let stored = crate::taskstate::TaskStateStore::load(&paths);
        assert!(
            stored.for_owner(&agent.id).is_some(),
            "состояние субагента лежит в хранилище"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Пустая задача не запускает ни модель, ни пайплайн.
    #[tokio::test]
    async fn empty_task_is_reported_without_model_call() {
        let dir = temp_dir("empty-task");
        let paths = paths_in(&dir);
        let agent = SubAgentStore::new_agent("Тест");
        let client = LlamaClient::new("http://127.0.0.1:1", "m");
        let result = delegate_full(
            &paths,
            &MicroContextStore::load(&paths),
            &agent,
            "   ",
            &client,
            None,
            DelegateBrief::default(),
        )
        .await;
        assert!(!result.ok);
        assert!(result.escalation.is_none());
        assert!(result.task_state.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

    #[test]
    fn delegate_in_carries_workspace_into_prompt() {
        // Проверяем именно текст про корни, который увидит субагент.
        let home = std::env::temp_dir().join(format!(
            "solo-sub-ws-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let work = home.join("project");
        let _ = std::fs::create_dir_all(&work);

        let roots = crate::workspace::Roots::new(&home, Some(work.clone()));
        let section = roots.prompt_section();
        assert!(section.contains("workspace"), "{section}");
        assert!(section.contains(&work.display().to_string()), "{section}");

        // Без workspace — только homespace, без упоминания рабочей папки.
        let solo = crate::workspace::Roots::homespace_only(&home);
        let section = solo.prompt_section();
        assert!(!section.contains("два корня"), "{section}");

        let _ = std::fs::remove_dir_all(&home);
    }
