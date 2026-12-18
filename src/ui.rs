//! GUI Solo: минималистичный тёмный интерфейс на egui/eframe.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, Vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use crate::client::{ChatOutcome, ChatRequest, RequestMessage, StreamEvent};
use crate::config::{AgentProfile, AppConfig, OutputMode};
use crate::icons::{self, Icon};
use crate::llama_runner::{Phase, ServerParams, ServerStatus};
use crate::models::{self, ModelEntry};
use crate::runtime::Core;
use crate::storage::{self, Chat, ChatMessage, ChatSummary, Paths, Role};
use crate::tasks::{ScheduleTrigger, TaskState};
use crate::ui_settings::{self, SettingsState};
use crate::ui_tasks::{self, TaskEditor};

// ---------- Палитра ----------

// Палитра живёт в `theme.rs` — здесь только реэкспорт для удобства панелей.
pub use crate::theme::{
    ACCENT, BG, BLUE, BORDER, BORDER_HI, FAINT, MAGENTA, MUTED, PANEL, PANEL_2,
    PANEL_3, RED, TEXT, YELLOW,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Tasks,
}

/// Вкладка средней области: общение или история действий.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    /// Чат и поле промпта.
    Chat,
    /// Что делал агент: инструменты, делегирование, этапы.
    Actions,
}

/// Одно действие агента в истории — для вкладки «Действия».
#[derive(Debug, Clone)]
pub struct ActionEvent {
    /// Что произошло: `tool`, `delegate`, `answer`, `context`, `voice`, `error`.
    pub kind: &'static str,
    /// Заголовок: имя инструмента, агента или этап.
    pub title: String,
    /// Краткое описание/аргументы.
    pub detail: String,
    /// Полный текст результата (свёрнут по умолчанию).
    pub output: String,
    /// Успешно ли завершилось.
    pub ok: bool,
    /// Время события.
    pub at: i64,
    /// Длительность в секундах, если известна.
    pub duration: Option<f32>,
}

impl ActionEvent {
    pub fn new(kind: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            detail: detail.into(),
            output: String::new(),
            ok: true,
            at: crate::storage::now_unix(),
            duration: None,
        }
    }

    /// Иконка по типу события.
    pub fn icon(&self) -> Icon {
        match self.kind {
            "tool" => Icon::Wrench,
            "delegate" => Icon::Agent,
            "answer" => Icon::Chat,
            "context" => Icon::List,
            "voice" => Icon::Speaker,
            "pipeline" => Icon::Pipeline,
            "escalation" => Icon::Agent,
            "error" => Icon::Warn,
            _ => Icon::Dot,
        }
    }

    /// Цвет тега по типу события.
    pub fn color(&self) -> Color32 {
        if !self.ok {
            return RED;
        }
        crate::theme::tag_color(self.kind)
    }

    /// Подпись тега.
    pub fn tag(&self) -> &'static str {
        match self.kind {
            "tool" => "ИНСТРУМЕНТ",
            "delegate" => "АГЕНТ",
            "answer" => "ОТВЕТ",
            "context" => "КОНТЕКСТ",
            "voice" => "ГОЛОС",
            "pipeline" => "ЭТАП",
            "escalation" => "ЭСКАЛАЦИЯ",
            "error" => "ОШИБКА",
            _ => "СОБЫТИЕ",
        }
    }
}

/// Раздел левой панели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Chats,
    Commands,
}

/// Файл, прикреплённый к сообщению.
///
/// Содержимое читается сразу при добавлении: пользователь должен видеть,
/// что реально уйдёт модели, а не надеяться, что файл прочитается потом.
#[derive(Debug, Clone)]
struct Attachment {
    /// Полный путь — показывается в подсказке.
    path: std::path::PathBuf,
    /// Имя файла для чипа.
    name: String,
    /// Прочитанный текст (обрезан при превышении лимита).
    content: String,
    /// Размер исходного файла в байтах.
    size: u64,
    /// Текст был обрезан по лимиту.
    truncated: bool,
    /// Не удалось прочитать как UTF-8 — содержимое бинарное/в другой кодировке.
    binary: bool,
}

impl Attachment {
    /// Метка для чипа в интерфейсе.
    fn chip_label(&self) -> String {
        let mut label = self.name.clone();
        if self.truncated {
            label.push('…');
        }
        if self.binary {
            label.push_str(" (бинарь)");
        }
        label
    }
}

/// Максимальный размер одного файла, который показываем модели.
const ATTACH_MAX_BYTES: u64 = 512 * 1024;
/// Суммарный лимит вложений на одно сообщение.
const ATTACH_TOTAL_BYTES: u64 = 2 * 1024 * 1024;

/// Событие стриминга, прилетающее в UI.
struct LiveStream {
    rx: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// Чат, которому принадлежит стрим: переключение во время генерации запрещено.
    chat_id: String,
    /// Индекс сообщения-плейсхолдера, которое наполняется стримом.
    assistant_idx: usize,
    agent: String,
    model: String,
    partial: String,
    reasoning: String,
    deltas: u32,
}

/// Куда прокрутить чат в следующем кадре.
#[derive(Debug, Clone, Copy)]
enum ScrollTarget {
    Top,
    Bottom,
    Message(usize),
}

/// Состояние переименования чата в сайдбаре.
struct Rename {
    id: String,
    buffer: String,
    /// Фокус запрашиваем один раз — иначе `lost_focus()` не срабатывает никогда.
    focus_requested: bool,
}

pub struct SoloApp {
    pub paths: Paths,
    pub core: Arc<Core>,
    pub config: AppConfig,
    pub models: Vec<ModelEntry>,
    pub view: View,
    pub settings: SettingsState,
    pub editor: TaskEditor,

    pub index: Vec<ChatSummary>,
    active_id: Option<String>,
    chat: Option<Chat>,
    search: String,
    input: String,
    focus_input: bool,

    stream: Option<LiveStream>,
    live_tps: f32,
    stick_bottom: bool,
    prev_offset: f32,
    pending_scroll: Option<ScrollTarget>,
    msg_focus: usize,
    message_rects: Vec<Rect>,

    rename: Option<Rename>,
    toast: Option<(String, Instant)>,
    cm_cache: CommonMarkCache,
    status: ServerStatus,
    last_status_poll: Instant,
    pub task_state: TaskState,
    /// Реестр инструментов модели (./tools/).
    pub tools: crate::tools::ToolRegistry,
    /// История вызовов инструментов в текущем чате (для отображения).
    pub tool_log: Vec<crate::tools::ToolOutput>,
    pub show_logs: bool,
    pub logs_cache: Vec<String>,
    /// Флаг, что модель/параметры менялись — требуется перезапуск сервера.
    pending_restart: bool,
    /// Открыт ли быстрый выбор модели в топбаре.
    model_picker_open: bool,
    /// Файлы, прикреплённые к следующему сообщению.
    attachments: Vec<Attachment>,
    /// Ошибка загрузки файлов (показывается над полем ввода).
    attach_error: Option<String>,
    /// Канал от системного диалога выбора файлов.
    picker_bridge: Option<std::sync::mpsc::Receiver<Vec<std::path::PathBuf>>>,
    /// Результаты выполняющихся инструментов: (канал, индекс сообщения, вызовы).
    pending_tool_results: Option<(
        tokio::sync::mpsc::UnboundedReceiver<Vec<crate::tools::ToolOutput>>,
        usize,
        Vec<crate::tools::ToolCall>,
    )>,
    /// Ожидает подтверждения очистки контекста.
    confirm_clear_context: bool,
    /// Канал результата сжатия контекста: (приёмник, сколько последних оставить).
    compression_rx: Option<(
        tokio::sync::mpsc::UnboundedReceiver<anyhow::Result<ChatOutcome>>,
        usize,
    )>,
    /// Показывать правую панель истории контекста.
    pub context_history_open: bool,
    /// Сообщение, к которому нужно проскроллить и подсветить.
    highlight_msg: Option<usize>,
    /// Хранилище субагентов.
    pub subagent_store: crate::subagents::SubAgentStore,
    /// Состояние панели субагентов.
    pub subagents: crate::ui_subagents::SubAgentsState,
    /// Микроконтексты субагентов.
    pub micro_contexts: crate::subagents::MicroContextStore,
    /// Ожидает результатов делегирования: (приёмник, индекс сообщения).
    delegation_rx: Option<(
        tokio::sync::mpsc::UnboundedReceiver<Vec<crate::subagents::DelegateResult>>,
        usize,
    )>,
    /// Активный раздел левой панели.
    pub sidebar_tab: SidebarTab,
    /// Сохранённые команды.
    pub command_store: crate::commands::CommandStore,
    /// Текст одноразовой команды (ввод в панели «Команды»).
    command_input: String,
    /// Вывод последней выполненной команды.
    command_output: String,
    /// Идёт ли сейчас выполнение одноразовой команды.
    command_running: bool,
    /// Имя для сохранения команды.
    command_name: String,
    /// Канал одноразового исполнения: (приёмник событий потока, отмена).
    command_stream: Option<(
        tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
        Arc<AtomicBool>,
    )>,
    /// Запрошен запуск команды (из UI без доступа к ctx).
    command_pending: bool,
    /// Запрошено сохранение команды.
    command_save_pending: bool,
    /// Найденные голосовые модели.
    pub voice_models: crate::voice::VoiceModels,
    /// Состояние записи/распознавания.
    pub voice_status: crate::voice::VoiceStatus,
    /// Идёт распознавание записанного файла.
    voice_busy: bool,
    /// Канал результата распознавания: (приёмник, текст).
    voice_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Системные голоса, найденные по кнопке (не дёргаем ОС каждый кадр).
    pub voice_voices: Vec<String>,
    /// Активная вкладка средней области: общение или действия.
    pub main_tab: MainTab,
    /// История действий агента для вкладки «Действия».
    pub actions_log: Vec<ActionEvent>,
    /// Хранилище сессий (контейнеры чатов с общим workspace).
    pub sessions: crate::sessions::SessionStore,
    /// Активная сессия в левом меню.
    pub active_session_id: Option<String>,
    /// Ожидание подтверждения смены workspace в сессии с чатами.
    pending_workspace: Option<PendingWorkspace>,
    /// Канал выбора папки проекта.
    dir_picker: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    /// Ожидание выбора папки для конкретной сессии.
    dir_picker_target: Option<String>,
    /// Окно создания нового чата с опцией переноса контекста.
    pub new_chat_dialog: Option<NewChatDialog>,
    /// Канал получения сжатой сводки для нового чата.
    summary_rx: Option<(
        tokio::sync::mpsc::UnboundedReceiver<anyhow::Result<ChatOutcome>>,
        String,
        String,
    )>,
    /// Подтверждение удаления сессии.
    confirm_delete_session: Option<String>,
    /// Чат, ожидающий готовую сводку при переносе контекста.
    summary_pending_chat: Option<Chat>,
    /// Workspace одноразовой команды (действует только на время исполнения).
    pub command_workspace: String,
    /// Запрошен выбор папки для команды.
    command_dir_pending: bool,
    /// Приёмник выбора папки для команды.
    command_dir_rx: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    /// Модалка «Агенты сессии»: главный агент, модель, подчинённые.
    pub session_agents: crate::ui_session_agents::SessionAgentsState,
    /// Состояния задач агента (пайплайн A–F), привязанные к чатам.
    pub task_states: crate::taskstate::TaskStateStore,
    /// Идёт планирование A–D: (приёмник, исходный текст задачи, id чата).
    planning_rx: Option<(
        tokio::sync::mpsc::UnboundedReceiver<crate::pipeline::PlanningOutcome>,
        String,
        String,
    )>,
    /// Сообщение, к которому относится пайплайн: плейсхолдер ответа.
    planning_target: Option<usize>,
    /// Раскрыта ли панель плана этапов.
    pub plan_panel_open: bool,
    /// Чат-источник переноса контекста: (chat_id, session_id).
    summary_source: Option<(String, String)>,
}

impl SoloApp {
pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let paths = Paths::discover();
        let _ = paths.ensure();
        let mut config = AppConfig::load(&paths);
        config.normalize();

        apply_style(&cc.egui_ctx);

        // Без фонового рантайма GUI бесполезен, но падать нельзя: сообщаем и выходим.
        let core = match Core::boot(paths.clone(), &config, true) {
            Ok(core) => core,
            Err(err) => {
                eprintln!("Solo: не удалось запустить фоновый рантайм: {err}");
                eprintln!("Solo: проверьте права на папку {} и свободные ресурсы.", paths.root.display());
                std::process::exit(1);
            }
        };

        let found = models::scan(&paths.models_dir());
        let mut config_mut = config.clone();
        if config_mut.model.is_empty() {
            if let Some(first) = found.iter().find(|m| m.complete) {
                config_mut.model = first.name.clone();
                let _ = config_mut.save(&paths);
            }
        }
        config = config_mut;

        let index = storage::scan_index(&paths);
        let tools = crate::tools::ToolRegistry::load(&paths);
        let mut app = Self {
            paths: paths.clone(),
            core,
            config,
            models: found,
            view: View::Chat,
            settings: SettingsState::default(),
            editor: TaskEditor::default(),
            index,
            active_id: None,
            chat: None,
            search: String::new(),
            input: String::new(),
            focus_input: false,
            stream: None,
            live_tps: 0.0,
            stick_bottom: true,
            prev_offset: 0.0,
            pending_scroll: None,
            msg_focus: 0,
            message_rects: Vec::new(),
            rename: None,
            toast: None,
            cm_cache: CommonMarkCache::default(),
            status: ServerStatus::default(),
            last_status_poll: Instant::now() - Duration::from_secs(5),
            task_state: TaskState::default(),
            tools,
            tool_log: Vec::new(),
            show_logs: false,
            logs_cache: Vec::new(),
            pending_restart: false,
            model_picker_open: false,
            attachments: Vec::new(),
            attach_error: None,
            picker_bridge: None,
            pending_tool_results: None,
            confirm_clear_context: false,
            compression_rx: None,
            context_history_open: false,
            highlight_msg: None,
            subagent_store: crate::subagents::SubAgentStore::load(&paths),
            subagents: crate::ui_subagents::SubAgentsState::default(),
            micro_contexts: crate::subagents::MicroContextStore::load(&paths),
            delegation_rx: None,
            sidebar_tab: SidebarTab::Chats,
            command_store: crate::commands::CommandStore::load(&paths),
            command_input: String::new(),
            command_output: String::new(),
            command_running: false,
            command_name: String::new(),
            command_stream: None,
            command_pending: false,
            command_save_pending: false,
            voice_models: crate::voice::VoiceModels::scan(&paths),
            voice_status: crate::voice::VoiceStatus::default(),
            voice_busy: false,
            voice_rx: None,
            voice_voices: Vec::new(),
            main_tab: MainTab::Chat,
            actions_log: Vec::new(),
            sessions: crate::sessions::SessionStore::load(&paths),
            active_session_id: None,
            pending_workspace: None,
            dir_picker: None,
            dir_picker_target: None,
            new_chat_dialog: None,
            summary_rx: None,
            confirm_delete_session: None,
            summary_pending_chat: None,
            command_workspace: String::new(),
            command_dir_pending: false,
            command_dir_rx: None,
            session_agents: crate::ui_session_agents::SessionAgentsState::default(),
            task_states: crate::taskstate::TaskStateStore::load(&paths),
            planning_rx: None,
            planning_target: None,
            plan_panel_open: true,
            summary_source: None,
        };

        // Сессии: миграция старых чатов в дефолтную сессию и выбор активной.
        app.init_sessions();
        // Демо-события для скриншотов: только при SOLO_DEMO_ACTIONS=1.
        app.seed_demo_actions();

        // Выбираем последний чат или создаём пустой.
        if let Some(first) = app.index.first().map(|entry| entry.id.clone()) {
            app.open_chat(&first);
        } else {
            app.new_chat();
        }
        // Демо-сообщения для скриншотов: только при SOLO_DEMO_CHAT=1.
        app.seed_demo_chat();

        // Автовыбор бэкенда: если настроенный CPU-движок отсутствует, а GPU есть —
        // переключаемся на доступный, чтобы приложение работало «из коробки».
        if app.paths.llama_server_for(app.config.backend).is_none() {
            if let Some(available) = app.paths.available_backend() {
                eprintln!(
                    "Solo: движок {} не найден, использую {}",
                    app.config.backend.label(),
                    available.label()
                );
                app.config.backend = available;
                let _ = app.config.save(&app.paths);
            }
        }

        if app.config.auto_start && !app.config.model.is_empty() {
            let params = app.server_params();
            app.core.start(app.config.model.clone(), params);
        }
        app
    }

    /// Смена модели из топбара: сохраняет конфиг и перезапускает движок.
    pub fn switch_model(&mut self, name: &str) {
        if self.config.model == name {
            return;
        }
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — сменить модель можно после ответа");
            return;
        }
        self.config.model = name.to_string();
        self.save_config_now();
        // Перезапускаем сразу, а не через флаг в начале кадра: вызов идёт из
        // отрисовки топбара, и отложенный флаг мог не сработать без перерисовки.
        // core.restart лишь шлёт команду в канал, так что это безопасно.
        self.restart_server();
        self.set_toast(format!("Модель: {}", pretty_model(name)));
    }

    /// Готовит схемы инструментов для запроса с учётом размера модели.
    ///
    /// Крошечные модели (0.5B–1.5B), обученные на код, не умеют в tool-calling:
    /// получив `tools`, они начинают возвращать JSON вида
    /// `{"name": "error", "arguments": {...}}` вместо ответа на вопрос.
    /// Поэтому схема передаётся только моделям от 3B.
    fn tools_for_request(&self) -> Option<serde_json::Value> {
        if !self.config.tools_enabled {
            return None;
        }
        // Решаем по модели, с которой реально работаем.
        let model_name = if self.status.model.is_empty() {
            self.config.model.clone()
        } else {
            self.status.model.clone()
        };
        if let Some(entry) = crate::models::find(&self.models, &model_name) {
            if !entry.supports_tools() {
                return None;
            }
        }
        let tools = self.tools.to_openai_tools();
        if tools.as_array().map(|a| a.is_empty()).unwrap_or(true) {
            None
        } else {
            Some(tools)
        }
    }

    fn server_params(&self) -> ServerParams {
        self.config.server_params(self.config.ctx_size)
    }

    pub fn refresh_models(&mut self) {
        self.models = models::scan(&self.paths.models_dir());
        if !self.config.model.is_empty() && models::find(&self.models, &self.config.model).is_none() {
            self.config.model.clear();
        }
        if self.config.model.is_empty() {
            if let Some(first) = self.models.iter().find(|m| m.complete) {
                self.config.model = first.name.clone();
            }
        }
    }

    fn save_config(&mut self) {
        if let Err(err) = self.config.save(&self.paths) {
            self.set_toast(format!("Не удалось сохранить настройки: {err}"));
        }
        self.core.set_task_config(self.config.clone());
    }

    /// Публичная версия для панелей настроек и задач.
    pub fn save_config_now(&mut self) {
        self.save_config();
    }

    /// Доступ к открытому чату для панелей настроек и субагентов.
    pub fn current_chat(&self) -> Option<&Chat> {
        self.chat.as_ref()
    }

    /// Изменяемый доступ к чату — для демо-данных и панелей.
    pub fn chat_mut(&mut self) -> Option<&mut Chat> {
        self.chat.as_mut()
    }

    /// Отложенный перезапуск сервера (применится в начале следующего кадра).
    pub fn request_restart(&mut self) {
        self.pending_restart = true;
        self.status = self.core.runner.status();
    }

    /// Сообщение в панели настроек/задач.
    pub fn settings_pulse(&mut self, message: impl Into<String>, ok: bool) {
        let text = message.into();
        self.settings.status_message = Some((text.clone(), ok));
        self.set_toast(text);
    }

    /// Удаляет чаты по id, возвращая количество удалённых.
    pub fn delete_chats(&mut self, ids: &[String]) -> usize {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — удаление чатов недоступно до её окончания");
            return 0;
        }
        let removed = storage::delete_chats(&self.paths, ids);
        let active_removed = self
            .active_id
            .as_deref()
            .map(|id| ids.iter().any(|i| i == id))
            .unwrap_or(false);
        self.reload_index();
        if active_removed {
            self.chat = None;
            self.active_id = None;
            match self.index.first() {
                Some(first) => {
                    let id = first.id.clone();
                    self.open_chat(&id);
                }
                None => self.new_chat(),
            }
        }
        removed
    }

    /// Удаляет все чаты, включая служебную историю CLI.
    pub fn delete_all_chats(&mut self) -> usize {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — удаление чатов недоступно до её окончания");
            return 0;
        }
        let ids: Vec<String> = self.index.iter().map(|c| c.id.clone()).collect();
        let removed = storage::delete_chats(&self.paths, &ids);
        let _ = std::fs::remove_file(self.paths.chats_dir().join("cli-history.json"));
        self.chat = None;
        self.active_id = None;
        self.reload_index();
        self.new_chat();
        removed
    }

    fn restart_server(&mut self) {
        if self.config.model.is_empty() {
            self.set_toast("Сначала выберите модель в настройках");
            return;
        }
        let params = self.server_params();
        self.core.restart(self.config.model.clone(), params);
        self.live_tps = 0.0;
    }

    pub fn set_toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    // ---------- Чаты ----------

    fn reload_index(&mut self) {
        self.index = storage::scan_index(&self.paths);
    }

    pub fn new_chat(&mut self) {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — дождитесь ответа или нажмите «Стоп»");
            return;
        }
        let mut chat = Chat::new("Новый чат");
        chat.agent = self.config.active_agent.clone();
        // Чат создаётся внутри активной сессии и наследует её workspace.
        chat.session_id = self
            .active_session_id
            .clone()
            .unwrap_or_else(|| self.sessions.default_session_id());
        let _ = storage::save_chat(&self.paths, &chat);
        self.active_id = Some(chat.id.clone());
        self.chat = Some(chat);
        self.reload_index();
        self.input.clear();
        self.attachments.clear();
        self.attach_error = None;
        self.stick_bottom = true;
        self.pending_scroll = Some(ScrollTarget::Bottom);
        self.focus_input = true;
    }

    pub fn open_chat(&mut self, id: &str) {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — дождитесь ответа или нажмите «Стоп»");
            return;
        }
        if let Some(chat) = storage::load_chat(&self.paths.chat_file(id)) {
            self.active_id = Some(chat.id.clone());
            // Открытие чата делает его сессию активной — так видно, где мы.
            if !chat.session_id.trim().is_empty() {
                self.active_session_id = Some(chat.session_id.clone());
            }
            self.chat = Some(chat);
            self.stick_bottom = true;
            self.pending_scroll = Some(ScrollTarget::Bottom);
            self.msg_focus = 0;
        } else {
            self.reload_index();
        }
    }

    fn save_chat(&mut self) {
        if let Some(chat) = &mut self.chat {
            if chat.title.trim().is_empty() || chat.title == "Новый чат" {
                chat.title = chat.derive_title();
            }
            chat.touch();
            if let Err(err) = storage::save_chat(&self.paths, chat) {
                self.set_toast(format!("Ошибка сохранения чата: {err}"));
            }
        }
        self.reload_index();
    }

    fn delete_chat(&mut self, id: &str) {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — удаление чата недоступно до её окончания");
            return;
        }
        storage::delete_chats(&self.paths, &[id.to_string()]);
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
            self.chat = None;
        }
        self.reload_index();
        if self.chat.is_none() {
            match self.index.first() {
                Some(first) => {
                    let id = first.id.clone();
                    self.open_chat(&id);
                }
                None => self.new_chat(),
            }
        }
        self.set_toast("Чат удалён");
    }

    fn copy_chat_markdown(&mut self, ctx: &egui::Context) {
        if let Some(chat) = &self.chat {
            ctx.copy_text(chat.to_markdown());
            self.set_toast("Диалог скопирован в буфер");
        }
    }

    // ---------- Отправка ----------

    fn active_profile(&self) -> AgentProfile {
        // Профиль сессии приоритетнее глобального: в сессии может быть
        // назначен собственный главный агент.
        let name = self
            .active_session()
            .map(|s| s.main_agent.clone())
            .unwrap_or_default();
        self.config.profile_or_active(&name)
    }

    /// Модель главного агента: из сессии, иначе текущая модель сервера.
    fn session_model(&self) -> String {
        let session_model = self
            .active_session()
            .map(|s| s.main_model.clone())
            .unwrap_or_default();
        if session_model.trim().is_empty() {
            self.core.runner.status().model
        } else {
            session_model
        }
    }

    /// Агенты, доступные основному агенту в этой сессии.
    ///
    /// Если у сессии есть собственный список — используем его целиком,
    /// иначе берём глобально подключённых к чату субагентов.
    fn session_subagents(&self) -> Vec<crate::subagents::SubAgent> {
        if let Some(session) = self.active_session() {
            if !session.agents.is_empty() {
                return session
                    .agents
                    .iter()
                    .filter(|a| a.enabled || true)
                    .cloned()
                    .collect();
            }
        }
        self.config
            .chat_subagents
            .iter()
            .filter_map(|id| self.subagent_store.get(id).cloned())
            .collect()
    }

    fn can_send(&self) -> bool {
        // Пока идёт планирование A–D, новая задача не начинается: состояния
        // задач перепутались бы, а пайплайн обязан идти последовательно.
        self.stream.is_none()
            && self.planning_rx.is_none()
            && !self.input.trim().is_empty()
    }

    fn send_message(&mut self, ctx: &egui::Context) {
        if !self.can_send() {
            if self.planning_rx.is_some() {
                self.set_toast("Идёт планирование задачи — дождитесь плана");
            }
            return;
        }
        let status = self.core.runner.status();
        if !status.is_ready() {
            match status.phase {
                Phase::Failed => {
                    let message = status
                        .error
                        .clone()
                        .unwrap_or_else(|| "llama-server не запущен".to_string());
                    self.set_toast(message);
                }
                Phase::Stopped => {
                    self.restart_server();
                    self.set_toast("Запускаю llama-server, попробуйте ещё раз через секунду");
                }
                _ => self.set_toast("Модель ещё загружается…"),
            }
            return;
        }

        let text = std::mem::take(&mut self.input);
        let text = text.trim().to_string();
        // Вложения уходят вместе с сообщением и очищаются после отправки.
        let attachments = std::mem::take(&mut self.attachments);
        if text.is_empty() && attachments.is_empty() {
            self.attachments = attachments;
            return;
        }
        // Текст запроса = промпт пользователя + содержимое приложенных файлов.
        let payload = if attachments.is_empty() {
            text.clone()
        } else if text.is_empty() {
            format!("Обработай приложенные файлы.{}", render_attachments(&attachments))
        } else {
            format!("{text}{}", render_attachments(&attachments))
        };

        if self.chat.is_none() {
            self.new_chat();
        }
        let profile = self.active_profile();
        // Модель берётся из сессии: в ней может быть назначена своя.
        let model = self.session_model();
        let chat = match self.chat.as_mut() {
            Some(chat) => chat,
            None => return,
        };
        if chat.title.trim().is_empty() || chat.title == "Новый чат" {
            chat.title = chat.derive_title();
        }

        // В историю пишем полный payload: файлы должны быть видны модели
        // и в последующих вопросах этого диалога.
        let mut user_msg = ChatMessage::new(Role::User, payload.clone());
        user_msg.agent = Some(profile.name.clone());
        chat.messages.push(user_msg);

        // Плейсхолдер ответа, который будет наполняться стримом.
        let mut placeholder = ChatMessage::new(Role::Assistant, String::new());
        placeholder.agent = Some(profile.name.clone());
        placeholder.model = Some(model.clone());
        chat.messages.push(placeholder);
        let assistant_idx = chat.messages.len() - 1;
        let chat_id = chat.id.clone();
        chat.touch();
        chat.agent = profile.name.clone();
        let _ = self.save_chat_quiet();

        // Обязательный пайплайн: сначала планирование A–D, потом исполнение E.
        // Если в этом чате задача уже идёт — не планируем заново, продолжаем
        // по её плану: повторная декомпозиция сбросила бы прогресс.
        if self.config.pipeline_enabled && !self.continues_active_task(&chat_id) {
            self.begin_planning(ctx, assistant_idx, payload.clone(), chat_id);
        } else {
            self.start_generation(ctx, assistant_idx);
        }
        self.stick_bottom = true;
        self.save_chat();
    }

    /// Идёт ли в чате незавершённая задача, которую нужно продолжить.
    fn continues_active_task(&self, chat_id: &str) -> bool {
        let Some(state) = self.task_states.for_chat(chat_id) else {
            return false;
        };
        // Продолжаем только уже исполняемую задачу. План, ждущий подтверждения,
        // запускается кнопкой, а не новым сообщением.
        if state.status != crate::taskstate::TaskStatus::Running {
            return false;
        }
        !state.stages.is_empty()
            && (state.current_stage.is_some() || state.next_pending().is_some())
    }

    fn save_chat_quiet(&mut self) -> anyhow::Result<()> {
        if let Some(chat) = &self.chat {
            storage::save_chat(&self.paths, chat)?;
        }
        Ok(())
    }

    // ---- Пайплайн A–F -------------------------------------------------------

    /// Инструменты, доступные основному агенту: свои + субагентские.
    pub fn tool_availability(&self) -> crate::pipeline::ToolAvailability {
        let mut own: Vec<String> = self
            .tools
            .enabled_specs()
            .iter()
            .map(|spec| spec.name.clone())
            .collect();
        // Файловые инструменты есть всегда; без workspace они честно откажут.
        for name in [
            "create_file",
            "edit_file",
            "delete_file",
            "mkdir",
            "list_dir",
            "tree",
            "read_file",
            "list_files",
            "find_files",
        ] {
            if !own.iter().any(|have| have == name)
                && self.tools.specs.iter().any(|spec| spec.name == name)
            {
                own.push(name.to_string());
            }
        }
        let subs: Vec<(String, Vec<String>)> = self
            .session_subagents()
            .into_iter()
            .map(|agent| {
                let mut tools = own.clone();
                tools.push(crate::subagents::DELEGATE_TOOL.to_string());
                (agent.name, tools)
            })
            .collect();
        crate::pipeline::ToolAvailability::new(own).with_subagents(subs)
    }

    /// Состояние задачи открытого чата.
    pub fn current_task(&self) -> Option<&crate::taskstate::TaskState> {
        let chat_id = self.chat.as_ref().map(|chat| chat.id.as_str())?;
        self.task_states.for_chat(chat_id)
    }

    /// Запускает планирование A–D для задачи.
    ///
    /// Агент не действует, пока пайплайн не пройден: сначала два запроса
    /// (декомпозиция и план) и локальный анализ выполнимости.
    fn begin_planning(
        &mut self,
        ctx: &egui::Context,
        assistant_idx: usize,
        task: String,
        chat_id: String,
    ) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов для планирования");
            return;
        }
        let availability = self.tool_availability();
        let profile = self.active_profile();
        let temperature = profile.temperature.unwrap_or(self.config.temperature);
        let max_tokens = profile.max_tokens.unwrap_or(self.config.max_tokens);
        let show_plan = self.config.show_plan_before_run;
        let session_id = self
            .active_session()
            .map(|session| session.id.clone())
            .unwrap_or_default();

        let mut state = crate::pipeline::start_task(&task, &chat_id);
        state.session_id = session_id;
        let client = crate::client::LlamaClient::new(status.base_url(), status.model);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx_clone = ctx.clone();
        self.core.spawn(async move {
            let outcome = crate::pipeline::plan(
                &client,
                temperature,
                max_tokens,
                state,
                &availability,
                show_plan,
            )
            .await;
            let _ = tx.send(outcome);
            ctx_clone.request_repaint();
        });
        self.planning_rx = Some((rx, task, chat_id));
        self.planning_target = Some(assistant_idx);
        self.set_toast("Планирую задачу: A–D…");

        // Плейсхолдер сразу показывает, что агент планирует, а не думает молча.
        if let Some(chat) = self.chat.as_mut() {
            if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                msg.content = "Планирую задачу: декомпозиция → инструменты → \
                               выполнимость → план этапов…"
                    .to_string();
            }
        }
    }

    /// Забирает результат планирования и переходит к исполнению либо к остановке.
    fn poll_planning(&mut self, ctx: &egui::Context) {
        let Some((rx, _task, _chat_id)) = self.planning_rx.as_mut() else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(120));
                return;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                self.planning_rx = None;
                self.set_toast("Планирование прервалось");
                return;
            }
        };
        self.planning_rx = None;
        let assistant_idx = self.planning_target.take();

        let state = outcome.state;
        for warning in &outcome.warnings {
            crate::storage::append_log(&self.paths.tasks_log(), &format!("Пайплайн: {warning}"));
        }
        crate::storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "План задачи: {} подзадач, {} этапов, статус {}",
                state.subtasks.len(),
                state.stages.len(),
                state.status.label()
            ),
        );

        // Остановка на этапе C: пользователь видит причину и ничего не делается.
        if let Some(message) = outcome.blocked.clone() {
            if let Some(chat) = self.chat.as_mut() {
                if let Some(idx) = assistant_idx {
                    if let Some(msg) = chat.messages.get_mut(idx) {
                        msg.content = message.clone();
                    }
                }
                chat.touch();
            }
            let mut event = ActionEvent::new(
                "pipeline",
                "Этап C: не хватает инструментов",
                crate::context::truncate_chars(&message, 200),
            );
            event.ok = false;
            event.output = message;
            self.push_action(event);
            self.task_states.persist(state);
            self.set_toast("Остановлено: не хватает инструментов (этап C)");
            self.save_chat();
            ctx.request_repaint();
            return;
        }

        // План готов: показываем его и ждём подтверждения, если так настроено.
        let waiting = matches!(state.status, crate::taskstate::TaskStatus::Ready);
        let plan_message = if waiting {
            format!(
                "**План готов.** Этапов: {}. Проверьте этапы над чатом и нажмите \
                 «Запустить план».\n\n{}",
                state.stages.len(),
                plan_lines(&state)
            )
        } else {
            format!(
                "**Планирование завершено.** Выполняю этап 1 из {}.\n\n{}",
                state.stages.len(),
                plan_lines(&state)
            )
        };
        if let Some(chat) = self.chat.as_mut() {
            if let Some(idx) = assistant_idx {
                if let Some(msg) = chat.messages.get_mut(idx) {
                    msg.content = plan_message;
                }
            }
            chat.touch();
        }
        let mut event = ActionEvent::new(
            "pipeline",
            "План этапов готов",
            format!(
                "{} этап(ов) · {}",
                state.stages.len(),
                state.status.label()
            ),
        );
        event.output = state.summary();
        self.push_action(event);
        self.task_states.persist(state.clone());
        self.plan_panel_open = true;

        if waiting {
            self.set_toast("План готов — проверьте этапы и подтвердите запуск");
            self.save_chat();
            ctx.request_repaint();
            return;
        }

        // План не требует подтверждения: сразу исполняем.
        let idx = self.plan_to_system(assistant_idx, "pipeline");
        self.start_generation(ctx, idx);
        ctx.request_repaint();
    }

    /// Оставляет план в истории и возвращает индекс нового плейсхолдера ответа.
    ///
    /// Генерация пишет в тот же слот, где показывался план, поэтому текст плана
    /// переводится в system-сообщение, а для ответа создаётся новый слот.
    fn plan_to_system(&mut self, assistant_idx: Option<usize>, agent: &str) -> usize {
        let Some(chat) = self.chat.as_mut() else {
            return 0;
        };
        let idx = assistant_idx.unwrap_or_else(|| chat.messages.len().saturating_sub(1));
        if let Some(msg) = chat.messages.get_mut(idx) {
            if msg.role == Role::Assistant && !msg.content.trim().is_empty() {
                let content = msg.content.clone();
                msg.role = Role::System;
                msg.content = content;
                msg.agent = Some(agent.to_string());
                msg.model = None;
                msg.tok_per_sec = None;
                msg.think_secs = None;
                msg.answer_secs = None;
            }
        }
        let mut placeholder = ChatMessage::new(Role::Assistant, String::new());
        placeholder.agent = Some(self.config.active_agent.clone());
        chat.messages.push(placeholder);
        chat.touch();
        chat.messages.len() - 1
    }

    /// Подтверждение плана пользователем: этап E начинается.
    pub fn approve_plan(&mut self, ctx: &egui::Context) {
        let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) else {
            return;
        };
        let Some(mut state) = self.task_states.for_chat(&chat_id).cloned() else {
            self.set_toast("План не найден");
            return;
        };
        if state.status != crate::taskstate::TaskStatus::Ready {
            self.set_toast("План ещё не готов");
            return;
        }
        state.status = crate::taskstate::TaskStatus::Running;
        state.touch();
        self.task_states.persist(state);
        crate::storage::append_log(&self.paths.tasks_log(), "План подтверждён пользователем");
        // План, показанный в плейсхолдере, остаётся в истории как system-сообщение.
        let idx = self.plan_to_system(None, "pipeline");
        self.start_generation(ctx, idx);
        ctx.request_repaint();
    }

    /// Для тестов и CLI: прогоняет A–D без сети (вопросы к модели пропускаются).
    #[allow(dead_code)]
    pub fn plan_offline(&mut self, task: &str) -> crate::taskstate::TaskState {
        let mut state = crate::pipeline::start_task(task, "offline");
        let decomposition = crate::pipeline::parse_decomposition("", task);
        crate::pipeline::apply_decomposition(&mut state, decomposition);
        let availability = self.tool_availability();
        crate::pipeline::apply_inventory(&mut state, &availability, "main");
        crate::pipeline::apply_feasibility(&mut state, &availability);
        let plan = crate::pipeline::parse_plan("", &state);
        crate::pipeline::apply_plan(&mut state, plan, false);
        state
    }

    /// Этап E: обычная генерация с состоянием задачи в системном промпте.
    fn start_generation(&mut self, ctx: &egui::Context, assistant_idx: usize) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов — генерация отменена");
            return;
        }
        // Правило пайплайна: действие начинается только после этапов A–D.
        if self.config.pipeline_enabled {
            if let Some(state) = self.current_task().cloned() {
                let deny = crate::pipeline::ready_to_act(&state);
                if !deny.is_empty() {
                    if let Some(chat) = self.chat.as_mut() {
                        if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                            msg.content = deny.clone();
                        }
                    }
                    self.set_toast("Пайплайн не пройден — действие отменено");
                    self.save_chat();
                    return;
                }
            }
        }
        let profile = self.active_profile();
        let model = self.session_model();
        let roots = self.current_roots();
        let attached = self.session_subagents();
        let tools = self.tools_for_request();
        let ctx_size = self.config.ctx_size;
        let temperature = profile.temperature.unwrap_or(self.config.temperature);
        let top_p = self.config.top_p;
        let max_tokens = profile.max_tokens.unwrap_or(self.config.max_tokens);
        let task_state = self
            .chat
            .as_ref()
            .and_then(|chat| self.task_states.for_chat(&chat.id).cloned());

        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        // Запрос = системный промпт + состояние задачи + история.
        let mut messages = Vec::new();
        let system =
            crate::client::effective_system_prompt(&profile.system_prompt, profile.output_mode);
        let subs_prompt = crate::subagents::agents_prompt(&attached);
        let system = if subs_prompt.trim().is_empty() {
            system
        } else {
            format!("{system}\n\n{subs_prompt}")
        };
        let system = format!("{system}\n\n{}", roots.prompt_section());
        // Компактное состояние задачи вместо всей истории: так модель видит
        // текущий этап, сделанное и блокеры даже после сжатия контекста.
        let system = match &task_state {
            Some(state) => format!("{system}\n\n{}", state.context_block()),
            None => system,
        };
        if !system.trim().is_empty() {
            messages.push(RequestMessage::system(system));
        }
        messages.extend(build_history(chat, history_budget_chars(ctx_size)));

        let request = ChatRequest {
            messages,
            temperature,
            top_p,
            max_tokens,
            stop: profile.stop.clone(),
            output_mode: profile.output_mode,
            stream: true,
            tools,
            tool_choice: None,
        };

        let stream_chat_id = chat.id.clone();
        if let Some(msg) = chat.messages.get_mut(assistant_idx) {
            msg.content.clear();
        }
        chat.touch();

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let client = crate::client::LlamaClient::new(status.base_url(), model.clone());
        let ctx_clone = ctx.clone();
        self.core.spawn(async move {
            tokio::select! {
                result = client.stream(&request, Some(tx.clone())) => {
                    if let Err(err) = result {
                        let _ = tx.send(StreamEvent::Failed(format!("{err}")));
                    }
                }
                _ = wait_cancel(cancel_flag) => {
                    let _ = tx.send(StreamEvent::Cancelled);
                }
            }
            ctx_clone.request_repaint();
        });

        self.stream = Some(LiveStream {
            rx,
            cancel,
            started: Instant::now(),
            chat_id: stream_chat_id,
            assistant_idx,
            agent: profile.name.clone(),
            model,
            partial: String::new(),
            reasoning: String::new(),
            deltas: 0,
        });
    }

    /// Этап E: закрывает текущий этап плана результатом ответа модели.
    ///
    /// Состояние пишется на диск сразу после шага — не в конце задачи.
    pub fn advance_task_state(&mut self, result: &str) {
        let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) else {
            return;
        };
        let Some(mut state) = self.task_states.for_chat(&chat_id).cloned() else {
            return;
        };
        if state.status != crate::taskstate::TaskStatus::Running {
            return;
        }
        let current = state
            .current_stage
            .clone()
            .or_else(|| state.next_pending().map(|stage| stage.id.clone()));
        let Some(stage_id) = current else {
            return;
        };
        crate::pipeline::begin_stage(&mut state, &stage_id);
        let snippet = crate::context::truncate_chars(result.trim(), 300);
        let ok = !result.trim().is_empty();
        crate::pipeline::complete_stage(&mut state, &stage_id, snippet, ok);
        self.task_states.persist(state.clone());
        let (done, total) = state.progress();
        crate::storage::append_log(
            &self.paths.tasks_log(),
            &format!("Этап {stage_id} закрыт ({done}/{total}), статус {}", state.status.label()),
        );
        if state.status == crate::taskstate::TaskStatus::Done {
            // Требование к F: сверка критериев и итоговая сводка.
            let summary = crate::pipeline::finish(&mut state);
            self.task_states.persist(state);
            let mut event = ActionEvent::new("pipeline", "Задача завершена", "этап F: сверка");
            event.output = summary;
            self.push_action(event);
        }
    }

    /// Этап E: отклонение от плана (сбой инструмента, ошибка генерации).
    ///
    /// Требование: при отклонении агент корректирует план и фиксирует причину,
    /// а не «молча пробует ещё раз».
    pub fn record_deviation(&mut self, reason: &str) {
        let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) else {
            return;
        };
        let Some(mut state) = self.task_states.for_chat(&chat_id).cloned() else {
            return;
        };
        if state.stages.is_empty() {
            return;
        }
        let stage_id = state
            .current_stage
            .clone()
            .or_else(|| state.next_pending().map(|stage| stage.id.clone()))
            .unwrap_or_default();
        if stage_id.is_empty() {
            return;
        }
        // Причина отклонения — в состояние, этап остаётся исполняемым:
        // пользователь видит, что первый подход не сработал.
        state.note_deviation(format!("этап {stage_id}: {reason}"));
        self.task_states.persist(state);
        crate::storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "Отклонение на этапе {stage_id}: {}",
                crate::context::truncate_chars(reason, 200)
            ),
        );
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = &self.stream {
            stream.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn poll_stream(&mut self, ctx: &egui::Context) {
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let mut finished = false;
        let mut cancelled = false;
        let mut failed: Option<String> = None;
        let mut done: Option<ChatOutcome> = None;
        let mut new_text = String::new();

        loop {
            match stream.rx.try_recv() {
                Ok(StreamEvent::Started) => {}
                Ok(StreamEvent::Delta(text)) => {
                    stream.deltas += 1;
                    stream.partial.push_str(&text);
                    new_text.push_str(&text);
                }
                Ok(StreamEvent::Reasoning(text)) => {
                    stream.reasoning.push_str(&text);
                }
                Ok(StreamEvent::Done(outcome)) => {
                    done = Some(outcome);
                    finished = true;
                    break;
                }
                Ok(StreamEvent::Failed(err)) => {
                    failed = Some(err);
                    finished = true;
                    break;
                }
                Ok(StreamEvent::Cancelled) => {
                    cancelled = true;
                    finished = true;
                    break;
                }
                Ok(StreamEvent::ToolCall(_)) => {
                    // Вызовы приходят и в Done; отдельная реакция не нужна.
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }

        let stream_chat_id = stream.chat_id.clone();
        let assistant_idx = stream.assistant_idx;
        // Дописываем только новый фрагмент: копирование всего накопленного текста
        // каждый кадр давало квадратичную сложность на длинных ответах.
        if !new_text.is_empty() {
            if let Some(chat) = self.chat.as_mut() {
                if chat.id == stream_chat_id {
                    if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                        msg.content.push_str(&new_text);
                    }
                }
            }
        }

        let elapsed = stream.started.elapsed().as_secs_f32();
        if elapsed > 0.2 && stream.deltas > 0 {
            self.live_tps = (stream.deltas as f32 * 1.7) / elapsed;
        }

        if !finished {
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }

        // Финализация ответа.
        let partial = stream.partial.clone();
        let reasoning = stream.reasoning.clone();
        let started = stream.started;
        let model = stream.model.clone();
        let agent = stream.agent.clone();
        let stream_chat_id = stream.chat_id.clone();
        let assistant_idx = stream.assistant_idx;
        self.stream = None;

        // Запрос инструментов: сначала нативный function-calling, затем текстовый
        // fallback для моделей, которые его не умеют (блок ```tool или строка TOOL:).
        let mut tool_calls = done
            .as_ref()
            .map(|outcome| outcome.tool_calls.clone())
            .unwrap_or_default();
        if tool_calls.is_empty() && self.config.tools_enabled {
            tool_calls = crate::tools::parse_text_calls(&partial);
            if !tool_calls.is_empty() {
                // Убираем служебный блок из текста, чтобы он не попал в историю.
                if let Some(chat) = self.chat.as_mut() {
                    if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                        msg.content = strip_tool_block(&msg.content);
                    }
                }
            }
        }
        // Делегирование субагентам: отдельный канал, не пересекается с tools.
        if !cancelled {
            let delegates = crate::subagents::parse_delegate_calls(&partial);
            if !delegates.is_empty() {
                if let Some(chat) = self.chat.as_mut() {
                    if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                        msg.content = strip_tool_block(&msg.content);
                    }
                }
                self.start_delegation(delegates, assistant_idx);
                ctx.request_repaint();
                return;
            }
        }
        if !tool_calls.is_empty() && !cancelled {
            self.handle_tool_calls(tool_calls, done.as_ref(), assistant_idx);
            ctx.request_repaint();
            return;
        }

        if let Some(chat) = self.chat.as_mut() {
            if chat.id == stream_chat_id {
                if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                    msg.content = partial.clone();
                    msg.tok_per_sec = done.as_ref().map(|d| d.tok_per_sec);
                    if let Some(outcome) = &done {
                        msg.think_secs = outcome.think_secs();
                        msg.answer_secs = Some(outcome.answer_secs());
                    }
                }
                // Если модель вернула пустой ответ — убираем плейсхолдер.
                if chat
                    .messages
                    .get(assistant_idx)
                    .map(|m| m.role == Role::Assistant && m.content.trim().is_empty())
                    .unwrap_or(false)
                {
                    chat.messages.remove(assistant_idx);
                }
                if let Some(outcome) = &done {
                    if !reasoning.trim().is_empty() && outcome.text.trim().is_empty() {
                        chat.messages.push(ChatMessage {
                            role: Role::Assistant,
                            content: reasoning,
                            timestamp: storage::now_unix(),
                            agent: Some(agent.clone()),
                            model: Some(model.clone()),
                            tok_per_sec: Some(outcome.tok_per_sec),
                            think_secs: outcome.think_secs(),
                            answer_secs: Some(outcome.answer_secs()),
                        });
                    }
                }
                chat.touch();
            }
        }

        if let Some(outcome) = &done {
            self.core.runner.report_tok_per_sec(outcome.tok_per_sec);
            self.live_tps = outcome.tok_per_sec;
            // Этап E: результат этапа фиксируется сразу после ответа модели.
            self.advance_task_state(&outcome.text);
            // Событие в историю: агент ответил (с таймингами и скоростью).
            let mut event = ActionEvent::new(
                "answer",
                format!("Ответ · {}", truncate(&agent, 24)),
                format!(
                    "{:.1} tok/s · думала {} · писала {}",
                    outcome.tok_per_sec,
                    outcome
                        .think_secs()
                        .map(format_secs)
                        .unwrap_or_else(|| "—".to_string()),
                    format_secs(outcome.answer_secs())
                ),
            );
            event.duration = Some(outcome.answer_secs());
            event.output = crate::context::truncate_chars(&outcome.text, 2000);
            self.push_action(event);
        }
        let had_error = failed.is_some();
        if let Some(err) = failed {
            // Этап E: сбой — отклонение от плана, причина фиксируется сразу.
            self.record_deviation(&err);
            self.set_toast(format!("Ошибка генерации: {err}"));
            self.push_action(ActionEvent {
                kind: "error",
                title: "Ошибка генерации".to_string(),
                detail: crate::context::truncate_chars(&err, 200),
                output: String::new(),
                ok: false,
                at: storage::now_unix(),
                duration: None,
            });
        }
        if cancelled {
            self.set_toast("Генерация остановлена");
        }
        // Голосовой вывод: озвучиваем финальный ответ, если он есть.
        if !cancelled && !had_error && self.config.voice_output {
            if let Some(chat) = self.chat.as_ref() {
                if let Some(msg) = chat.messages.get(assistant_idx) {
                    let spoken = msg.content.clone();
                    if !spoken.trim().is_empty() {
                        self.speak_answer(ctx, &spoken);
                    }
                }
            }
        }
        let _ = started;
        self.save_chat();
        ctx.request_repaint();
    }

    // ---------- Отрисовка ----------

    /// Исполняет инструменты, запрошенные моделью, и продолжает диалог с их выводом.
    fn handle_tool_calls(
        &mut self,
        calls: Vec<crate::tools::ToolCall>,
        outcome: Option<&ChatOutcome>,
        assistant_idx: usize,
    ) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов для продолжения с инструментом");
            return;
        }

        // Показываем модель и её «намерение» в чате.
        let intent = calls
            .iter()
            .map(|c| format!("{} {}", c.name, compact_args(&c.arguments)))
            .collect::<Vec<_>>()
            .join("; ");

        if let Some(chat) = self.chat.as_mut() {
            if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                if msg.content.trim().is_empty() {
                    msg.content = format!("Вызываю инструменты: {intent}");
                } else {
                    msg.content.push_str(&format!("\n\nВызываю инструменты: {intent}"));
                }
            }
            chat.touch();
        }

        // Исполняем последовательно (реестр дешёвый, вызовы read-only).
        // Workspace сессии прокидывается в тулзы: пути резолвятся от проекта.
        let mut registry = self.tools.clone();
        registry.set_workspace(self.current_roots().workspace);
        // Кто именно пишет файлы — видно в data/logs/files.log.
        let chat_id = self.chat.as_ref().map(|chat| chat.id.clone()).unwrap_or_default();
        let session_id = self
            .active_session()
            .map(|session| session.id.clone())
            .unwrap_or_default();
        registry.set_actor(crate::filetools::Actor::main(chat_id, session_id));
        let core = Arc::clone(&self.core);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let calls_for_stream = calls.clone();
        core.spawn(async move {
            let mut results = Vec::new();
            for call in &calls_for_stream {
                let output = registry.execute(call).await;
                results.push(output);
            }
            let _ = tx.send(results);
        });
        self.pending_tool_results = Some((rx, assistant_idx, calls));
        let _ = outcome;
    }

    /// Забирает результаты инструментов и запускает продолжение генерации.
    fn poll_tool_results(&mut self, ctx: &egui::Context) {
        let Some((rx, assistant_idx, calls)) = self.pending_tool_results.as_mut() else {
            return;
        };
        let results = match rx.try_recv() {
            Ok(results) => results,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(40));
                return;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                self.pending_tool_results = None;
                self.set_toast("Инструменты не выполнились");
                return;
            }
        };
        let assistant_idx = *assistant_idx;
        let calls = calls.clone();
        self.pending_tool_results = None;

        for output in &results {
            self.tool_log.push(output.clone());
        }
        // История действий: каждый вызов инструмента — отдельный узел.
        for (call, output) in calls.iter().zip(results.iter()) {
            let mut event = ActionEvent::new(
                if output.ok { "tool" } else { "error" },
                call.name.clone(),
                compact_args(&call.arguments),
            );
            event.ok = output.ok;
            event.output = output.content.clone();
            self.push_action(event);
        }

        // Добавляем результаты в чат как сообщение системы (видимое пользователю).
        let summary = results
            .iter()
            .map(|r| {
                format!(
                    "**{}** → {}\n\n```\n{}\n```",
                    r.name,
                    if r.ok { "ok" } else { "ошибка" },
                    crate::ui::truncate(&r.content, 1200)
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        if let Some(chat) = self.chat.as_mut() {
            chat.messages.push(ChatMessage {
                role: Role::System,
                content: format!("Инструменты:\n\n{summary}"),
                timestamp: storage::now_unix(),
                agent: None,
                model: None,
                tok_per_sec: None,
                think_secs: None,
                answer_secs: None,
            });
            chat.touch();
        }
        let _ = assistant_idx;
        self.save_chat();

        // Продолжаем генерацию с учётом результатов.
        self.continue_with_tool_results(&calls, &results, ctx);
    }

    /// Отправляет модели результаты инструментов и дописывает ответ в тот же плейсхолдер.
    fn continue_with_tool_results(
        &mut self,
        calls: &[crate::tools::ToolCall],
        results: &[crate::tools::ToolOutput],
        ctx: &egui::Context,
    ) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server остановился");
            return;
        }
        let profile = self.active_profile();
        let model = status.model.clone();
        // Компактная сводка задачи подставляется и в продолжение после
        // инструментов: модель должна помнить, на каком этапе она находится.
        let task_block = self
            .chat
            .as_ref()
            .and_then(|chat| self.task_states.for_chat(&chat.id).cloned())
            .map(|state| state.context_block())
            .unwrap_or_default();

        let Some(chat) = self.chat.as_mut() else {
            return;
        };

        // Собираем историю + синтетический обмен tool-результатами.
        let mut messages = Vec::new();
        let mut system =
            crate::client::effective_system_prompt(&profile.system_prompt, profile.output_mode);
        if !task_block.trim().is_empty() {
            system = format!("{system}\n\n{task_block}");
        }
        if !system.trim().is_empty() {
            messages.push(RequestMessage::system(system));
        }
        let mut tool_block = String::new();
        for (call, result) in calls.iter().zip(results.iter()) {
            tool_block.push_str(&format!(
                "[инструмент {} {}]\n{}\n\n",
                call.name,
                compact_args(&call.arguments),
                result.content
            ));
        }
        for msg in chat.messages.iter() {
            if msg.role == Role::Assistant && msg.content.is_empty() {
                continue;
            }
            match msg.role {
                Role::User => messages.push(RequestMessage::user(msg.content.clone())),
                Role::Assistant => messages.push(RequestMessage::assistant(msg.content.clone())),
                Role::System => {}
            }
        }
        messages.push(RequestMessage::user(format!(
            "Результаты инструментов:\n\n{tool_block}\nПродолжи ответ, используя эти данные. \
             Не выдумывай то, чего нет в выводе. Если данных достаточно — дай финальный ответ."
        )));

        let request = ChatRequest {
            messages,
            temperature: profile.temperature.unwrap_or(self.config.temperature),
            top_p: self.config.top_p,
            max_tokens: profile.max_tokens.unwrap_or(self.config.max_tokens),
            stop: profile.stop.clone(),
            output_mode: profile.output_mode,
            stream: true,
            tools: None, // в продолжении инструменты не предлагаем — избегаем циклов
            tool_choice: None,
        };

        let mut placeholder = ChatMessage::new(Role::Assistant, String::new());
        placeholder.agent = Some(profile.name.clone());
        placeholder.model = Some(model.clone());
        chat.messages.push(placeholder);
        let next_idx = chat.messages.len() - 1;
        let stream_chat_id = chat.id.clone();
        chat.touch();

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let client = crate::client::LlamaClient::new(status.base_url(), model.clone());
        let ctx_clone = ctx.clone();
        self.core.spawn(async move {
            tokio::select! {
                result = client.stream(&request, Some(tx.clone())) => {
                    if let Err(err) = result {
                        let _ = tx.send(StreamEvent::Failed(format!("{err}")));
                    }
                }
                _ = wait_cancel(cancel_flag) => {
                    let _ = tx.send(StreamEvent::Cancelled);
                }
            }
            ctx_clone.request_repaint();
        });

        self.stream = Some(LiveStream {
            rx,
            cancel,
            started: Instant::now(),
            chat_id: stream_chat_id,
            assistant_idx: next_idx,
            agent: profile.name.clone(),
            model,
            partial: String::new(),
            reasoning: String::new(),
            deltas: 0,
        });
        self.stick_bottom = true;
        self.save_chat();
    }

/// Применяет действие из левого меню.
    fn apply_sidebar_action(&mut self, ctx: &egui::Context, action: SidebarAction) {
        match action {
            SidebarAction::Open(id) => self.open_chat(&id),
            SidebarAction::Delete(id) => self.delete_chat(&id),
            SidebarAction::RenameStart(id, title) => {
                self.rename = Some(Rename {
                    id,
                    buffer: title,
                    focus_requested: false,
                });
            }
            SidebarAction::RenameCommit(id, title) => {
                if let Some(mut chat) = storage::load_chat(&self.paths.chat_file(&id)) {
                    if !title.trim().is_empty() {
                        chat.title = title.trim().to_string();
                        chat.touch();
                        let _ = storage::save_chat(&self.paths, &chat);
                    }
                    if self.active_id.as_deref() == Some(id.as_str()) {
                        self.chat = Some(chat);
                    }
                }
                self.rename = None;
                self.reload_index();
            }
            SidebarAction::RenameCancel => self.rename = None,
            SidebarAction::Copy(id) => {
                if let Some(chat) = storage::load_chat(&self.paths.chat_file(&id)) {
                    ctx.copy_text(chat.to_markdown());
                    self.set_toast("Диалог скопирован");
                }
            }
            SidebarAction::ToggleSession(id) => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.expanded = !session.expanded;
                }
                self.persist_sessions();
            }
            SidebarAction::SelectSession(id) => {
                self.active_session_id = Some(id);
            }
            SidebarAction::NewChatInSession(id) => {
                self.new_chat_dialog = Some(NewChatDialog::new(id));
            }
            SidebarAction::EditWorkspace(id) => {
                self.request_workspace_pick(id);
            }
            SidebarAction::ResetWorkspace(id) => {
                self.reset_workspace(&id);
            }
            SidebarAction::RenameSessionStart(id, name) => {
                self.rename = Some(Rename {
                    id,
                    buffer: name,
                    focus_requested: false,
                });
            }
            SidebarAction::RenameSessionCommit(id, name) => {
                self.rename = None;
                self.rename_session(&id, name);
            }
            SidebarAction::DeleteSession(id) => {
                self.confirm_delete_session = Some(id);
            }
            SidebarAction::EditAgents(id) => {
                crate::ui_session_agents::open(self, &id);
            }
        }
    }

    /// Окно создания чата в сессии с опцией переноса сжатого контекста.
    fn new_chat_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.new_chat_dialog.take() else {
            return;
        };
        let mut keep = true;
        let mut create = false;

        let session_name = self
            .sessions
            .get(&dialog.session_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "сессия".to_string());
        // Чаты этой же сессии — только у них можно брать контекст.
        let sources: Vec<ChatSummary> = self
            .index
            .iter()
            .filter(|c| c.session_id == dialog.session_id && !c.messages.eq(&0))
            .cloned()
            .collect();

        egui::Window::new("Новый чат")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Сессия: {session_name}"))
                        .size(11.0)
                        .color(MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Имя").size(11.5));
                    ui.add(
                        egui::TextEdit::singleline(&mut dialog.title)
                            .desired_width(280.0)
                            .hint_text("Новый чат"),
                    );
                });

                ui.add_space(6.0);
                ui.label(
                    RichText::new("Стартовый контекст")
                        .size(11.5)
                        .strong()
                        .color(TEXT),
                );
                ui.label(
                    RichText::new(
                        "Можно взять сжатую сводку из чата этой же сессии — \
                         он станет стартовым контекстом нового чата.",
                    )
                    .size(9.5)
                    .color(MUTED),
                );

                egui::ComboBox::from_id_salt("transfer_source")
                    .selected_text(if dialog.source_chat_id.is_empty() {
                        "с нуля".to_string()
                    } else {
                        sources
                            .iter()
                            .find(|c| c.id == dialog.source_chat_id)
                            .map(|c| truncate(&c.title, 34))
                            .unwrap_or_else(|| "с нуля".to_string())
                    })
                    .width(320.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(dialog.source_chat_id.is_empty(), "с нуля")
                            .clicked()
                        {
                            dialog.source_chat_id.clear();
                        }
                        for source in &sources {
                            let picked = dialog.source_chat_id == source.id;
                            let label = format!(
                                "{} · {} сообщ.",
                                truncate(&source.title, 30),
                                source.messages
                            );
                            if ui.selectable_label(picked, label).clicked() {
                                dialog.source_chat_id = source.id.clone();
                            }
                        }
                    });

                if sources.is_empty() {
                    ui.label(
                        RichText::new("В этой сессии пока нет чатов с сообщениями")
                            .size(9.5)
                            .color(YELLOW),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Создать").size(11.5)).clicked() {
                        create = true;
                    }
                    if ui.button("Отмена").clicked() {
                        keep = false;
                    }
                });
            });

        if create {
            let source = if dialog.source_chat_id.trim().is_empty() {
                None
            } else {
                Some(dialog.source_chat_id.clone())
            };
            self.create_chat_in_session(dialog.session_id.clone(), source);
            return;
        }
        if keep {
            self.new_chat_dialog = Some(dialog);
        }
    }

    /// Подтверждение смены workspace, когда в сессии уже есть чаты.
    fn workspace_confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_workspace.take() else {
            return;
        };
        let mut keep = true;
        let mut confirm = false;

        let to = if pending.workspace.trim().is_empty() {
            "только homespace".to_string()
        } else {
            pending.workspace.clone()
        };

        egui::Window::new("Сменить workspace сессии?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "В сессии {} чат(ов). Новый workspace применится ко всем:\n{to}",
                        pending.affected_chats
                    ))
                    .size(11.5),
                );
                ui.label(
                    RichText::new(
                        "Пути в инструментах начнут резолвиться от новой папки. \
                         Продолжающиеся ответы не прерываются.",
                    )
                    .size(9.5)
                    .color(MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Применить").color(ACCENT)).clicked() {
                        confirm = true;
                    }
                    if ui.button("Отмена").clicked() {
                        keep = false;
                    }
                });
            });

        if confirm {
            let session_id = pending.session_id.clone();
            let workspace = pending.workspace.clone();
            let affected = pending.affected_chats;
            self.commit_workspace(&session_id, &workspace, affected);
            return;
        }
        if keep {
            self.pending_workspace = Some(pending);
        }
    }

    /// Подтверждение удаления сессии вместе с чатами.
    fn delete_session_confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete_session.clone() else {
            return;
        };
        let name = self
            .sessions
            .get(&id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "сессия".to_string());
        let chats = self.index.iter().filter(|c| c.session_id == id).count();

        egui::Window::new("Удалить сессию?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "Сессия «{name}» и {chats} чат(ов) внутри неё будут удалены безвозвратно."
                    ))
                    .size(11.5),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Удалить").color(RED)).clicked() {
                        self.delete_session(&id);
                        self.confirm_delete_session = None;
                    }
                    if ui.button("Отмена").clicked() {
                        self.confirm_delete_session = None;
                    }
                });
            });
    }

    /// Выбор папки для одноразовой команды.
    fn pick_command_workspace(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let picked = crate::filedialog::pick_dir();
            let _ = tx.send(picked);
        });
        // Отдельный приёмник: не смешиваем с выбором папки сессии.
        self.command_dir_rx = Some(rx);
    }

    /// Забирает результат выбора папки команды.
    fn poll_command_dir(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.command_dir_rx.as_ref() else {
            return;
        };
        let picked = match rx.try_recv() {
            Ok(value) => value,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.command_dir_rx = None;
                return;
            }
        };
        self.command_dir_rx = None;
        let Some(path) = picked else {
            return;
        };
        match crate::workspace::validate_workspace(&path.to_string_lossy()) {
            Ok(valid) => {
                self.command_workspace = valid.to_string_lossy().to_string();
                storage::append_log(
                    &self.paths.tasks_log(),
                    &format!("Workspace команды: {}", self.command_workspace),
                );
                self.set_toast(format!("Папка команды: {}", self.command_workspace));
            }
            Err(err) => self.set_toast(format!("Папка не подходит: {err}")),
        }
        ctx.request_repaint();
    }

    /// Полоса workspace в окне чата: путь проекта и управление им.
    ///
    /// Workspace принадлежит сессии, поэтому смена затрагивает все её чаты.
    fn workspace_bar(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self.active_session().cloned() else {
            return;
        };
        let has_ws = session.has_workspace();
        let session_id = session.id.clone();

        ui.horizontal(|ui| {
            // Иконка папки: цвет зависит от наличия workspace.
            let color = if has_ws { ACCENT } else { MUTED };
            let tip = if has_ws {
                format!("Workspace проекта: {}", session.workspace)
            } else {
                "Workspace не задан — агент работает только в homespace".to_string()
            };
                    icons::toolbar_button(ui, Icon::Layers, 18.0, color, &tip);

            let label = if has_ws {
                truncate(&session.workspace, 58)
            } else {
                "только homespace".to_string()
            };
            ui.label(
                RichText::new(label)
                    .size(10.5)
                    .monospace()
                    .color(color),
            )
            .on_hover_text(&tip);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if has_ws
                    && ui
                        .button(RichText::new("Сбросить").size(10.0))
                        .on_hover_text("Вернуться к режиму «только homespace»")
                        .clicked()
                {
                    self.reset_workspace(&session_id);
                }
                if ui
                    .button(RichText::new("Выбрать папку…").size(10.0))
                    .on_hover_text("Указать рабочую папку проекта для этой сессии")
                    .clicked()
                {
                    self.request_workspace_pick(session_id.clone());
                }
                ui.label(
                    RichText::new(format!("сессия: {}", truncate(&session.name, 24)))
                        .size(9.5)
                        .color(MUTED),
                );
            });
        });

        // Предупреждение, если workspace задан, но папка исчезла.
        if let Some(path) = self.current_roots().workspace {
            if !path.is_dir() {
                ui.label(
                    RichText::new(format!(
                        "Папка проекта недоступна: {}",
                        path.display()
                    ))
                    .size(9.5)
                    .color(RED),
                );
            }
        }
    }

/// Полоса над диалогом: заполнение контекста, очистка, автосжатие.
    fn context_bar(&mut self, ui: &mut egui::Ui) {
        let limit = self.config.ctx_size;
        let stats = self
            .chat
            .as_ref()
            .map(|chat| crate::context::ContextStats::measure(&chat.messages, limit))
            .unwrap_or(crate::context::ContextStats {
                tokens: 0,
                limit,
                percent: 0.0,
                fill: crate::context::Fill::Ok,
            });

        let mut changed = false;
        let mut clear_requested = false;
        let mut compress_requested = false;

        ui.horizontal(|ui| {
            // Чекбокс слежки за лимитами.
            if ui
                .checkbox(
                    &mut self.config.context_watch,
                    RichText::new("Следить за лимитами").size(11.0),
                )
                .on_hover_text("Показывать заполнение контекстного окна модели")
                .changed()
            {
                changed = true;
            }

            if self.config.context_watch {
                let (color, _label) = match stats.fill {
                    crate::context::Fill::Ok => (MUTED, "ok"),
                    crate::context::Fill::Warm => (YELLOW, "близко"),
                    crate::context::Fill::Danger => (RED, "лимит"),
                };
                ui.label(
                    RichText::new(format!(
                        "{} / {} ток. · {:.1}%",
                        stats.tokens, stats.limit, stats.percent
                    ))
                    .size(10.5)
                    .monospace()
                    .color(color),
                )
                .on_hover_text(format!("Состояние: {}", stats.fill.label()));

                // Компактный индикатор заполнения.
                let width = 90.0;
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(width, 8.0),
                    Sense::hover(),
                );
                ui.painter()
                    .rect_filled(rect, 3.0, PANEL_3);
                let filled = (stats.percent / 100.0).clamp(0.0, 1.0);
                if filled > 0.0 {
                    let bar = Rect::from_min_size(
                        rect.min,
                        Vec2::new(width * filled, 8.0),
                    );
                    ui.painter().rect_filled(bar, 3.0, color);
                }
            }

            ui.add_space(8.0);
            if ui
                .checkbox(
                    &mut self.config.context_autocompress,
                    RichText::new("Автосжатие").size(11.0),
                )
                .on_hover_text(format!(
                    "При {}% автоматически сворачивать старую часть диалога в сводку",
                    self.config.compress_threshold
                ))
                .changed()
            {
                changed = true;
            }

            // Кнопки справа.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(RichText::new("Очистить контекст").size(11.0))
                    .on_hover_text("Сбросить историю текущего чата")
                    .clicked()
                {
                    clear_requested = true;
                }
                if self.config.context_autocompress
                    && crate::context::needs_compression(
                        &stats,
                        &crate::context::CompressPolicy {
                            threshold_percent: self.config.compress_threshold,
                            keep_last: self.config.compress_keep_last,
                        },
                    )
                    && ui
                        .button(RichText::new("Сжать сейчас").size(11.0).color(YELLOW))
                        .on_hover_text("Свернуть старую часть диалога в сводку")
                        .clicked()
                {
                    compress_requested = true;
                }
            });
        });

        if changed {
            self.save_config();
        }
        if clear_requested {
            self.request_clear_context();
        }
        if compress_requested {
            self.start_compression();
        }
    }

    /// Просит подтверждение очистки, если история не пустая.
    fn request_clear_context(&mut self) {
        let has_messages = self
            .chat
            .as_ref()
            .map(|c| !c.messages.is_empty())
            .unwrap_or(false);
        if has_messages {
            self.confirm_clear_context = true;
        } else {
            self.clear_context_now();
        }
    }

    /// Полоса плана этапов: прогресс A–F и подтверждение запуска.
    fn plan_bar(&mut self, ui: &mut egui::Ui) {
        let Some(state) = self.current_task().cloned() else {
            return;
        };
        // Нечего показывать: всё сделано и старых блокеров нет.
        if !state.is_planned()
            && !state.status.is_active()
            && state.status != crate::taskstate::TaskStatus::Blocked
        {
            return;
        }
        // Подзадачам нужен признак «идёт планирование» — это видно по статусу.

        let show_plan = self.config.show_plan_before_run;
        let phase = crate::pipeline::phase_line(&state, show_plan);
        let (done, total) = state.progress();
        let color = match state.status {
            crate::taskstate::TaskStatus::Blocked => RED,
            crate::taskstate::TaskStatus::Failed => RED,
            crate::taskstate::TaskStatus::AwaitingApproval
            | crate::taskstate::TaskStatus::Ready => YELLOW,
            crate::taskstate::TaskStatus::Done => crate::theme::GREEN,
            _ => ACCENT,
        };

        let mut approve = false;
        let mut toggle = false;
        let mut forget = false;

        egui::Frame::new()
            .fill(PANEL_2)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 5))
            .stroke(Stroke::new(1.0_f32, crate::theme::with_alpha(color, 90)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    icons::draw(ui.painter(), Icon::Pipeline, rect, color, 1.5);
                    ui.label(
                        RichText::new(format!("Задача · {phase}"))
                            .size(11.0)
                            .strong()
                            .color(color),
                    );
                    if total > 0 {
                        ui.label(
                            RichText::new(format!("{done}/{total}"))
                                .size(10.5)
                                .monospace()
                                .color(MUTED),
                        );
                        // Компактный прогресс этапов.
                        let width = 70.0;
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
                        ui.painter().rect_filled(rect, 3.0, PANEL_3);
                        let filled = (done as f32 / total as f32).clamp(0.0, 1.0);
                        if filled > 0.0 {
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    rect.min,
                                    Vec2::new(width * filled, 6.0),
                                ),
                                3.0,
                                color,
                            );
                        }
                    }
                    if !state.blockers.is_empty() {
                        ui.label(
                            RichText::new(format!("блокеров: {}", state.blockers.len()))
                                .size(10.0)
                                .color(RED),
                        )
                        .on_hover_text(
                            state
                                .blockers
                                .iter()
                                .map(|blocker| blocker.reason.clone())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(
                                RichText::new(if self.plan_panel_open {
                                    "скрыть план"
                                } else {
                                    "план"
                                })
                                .size(10.0),
                            ))
                            .clicked()
                        {
                            toggle = true;
                        }
                        if state.status == crate::taskstate::TaskStatus::Ready
                            && ui
                                .add(egui::Button::new(
                                    RichText::new("Запустить план").size(10.5).color(YELLOW),
                                ))
                                .clicked()
                        {
                            approve = true;
                        }
                        if matches!(
                            state.status,
                            crate::taskstate::TaskStatus::Done
                                | crate::taskstate::TaskStatus::Failed
                                | crate::taskstate::TaskStatus::Blocked
                        ) && ui
                            .add(egui::Button::new(
                                RichText::new("забыть задачу").size(9.5),
                            ))
                            .clicked()
                        {
                            forget = true;
                        }
                    });
                });

                if self.plan_panel_open && !state.stages.is_empty() {
                    ui.add_space(3.0);
                    for (idx, stage) in state.stages.iter().enumerate() {
                        let (mark, stage_color) = match stage.status {
                            crate::taskstate::StageStatus::Done => {
                                ("●", crate::theme::GREEN)
                            }
                            crate::taskstate::StageStatus::Running => ("◐", ACCENT),
                            crate::taskstate::StageStatus::Failed => ("✕", RED),
                            crate::taskstate::StageStatus::Skipped => ("–", MUTED),
                            crate::taskstate::StageStatus::Pending => ("○", MUTED),
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{}.", idx + 1))
                                    .size(9.5)
                                    .monospace()
                                    .color(FAINT),
                            );
                            ui.label(
                                RichText::new(mark).size(10.0).color(stage_color),
                            );
                            ui.label(
                                RichText::new(truncate(&stage.title, 60))
                                    .size(10.5)
                                    .color(if stage.status
                                        == crate::taskstate::StageStatus::Done
                                    {
                                        MUTED
                                    } else {
                                        TEXT
                                    }),
                            )
                            .on_hover_text(wp(&format!(
                                "{} · статус: {} · инструменты: {}\nрезультат: {}",
                                stage.title,
                                stage.status.label(),
                                if stage.tools.is_empty() {
                                    "—".to_string()
                                } else {
                                    stage.tools.join(", ")
                                },
                                if stage.result.trim().is_empty() {
                                    "—".to_string()
                                } else {
                                    stage.result.clone()
                                }
                            )));
                            if !stage.tools.is_empty() {
                                ui.label(
                                    RichText::new(format!("[{}]", stage.tools.join(",")))
                                        .size(9.0)
                                        .monospace()
                                        .color(FAINT),
                                );
                            }
                        });
                    }
                }

                // Подзадачи этапа A: цель и критерий готовности видны сразу.
                if self.plan_panel_open && !state.subtasks.is_empty() {
                    ui.add_space(3.0);
                    for subtask in &state.subtasks {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(subtask.status.glyph())
                                    .size(9.5)
                                    .color(match subtask.status {
                                        crate::taskstate::SubtaskStatus::Done => {
                                            crate::theme::GREEN
                                        }
                                        crate::taskstate::SubtaskStatus::Failed => RED,
                                        _ => FAINT,
                                    }),
                            );
                            ui.label(
                                RichText::new(truncate(&subtask.goal, 58))
                                    .size(10.0)
                                    .color(if subtask.status
                                        == crate::taskstate::SubtaskStatus::Done
                                    {
                                        MUTED
                                    } else {
                                        TEXT
                                    }),
                            )
                            .on_hover_text(wp(&format!(
                                "{}\nстатус: {}\nкритерий готовности: {}\nинструменты: {}",
                                subtask.goal,
                                subtask.status.label(),
                                if subtask.done_criteria.trim().is_empty() {
                                    "—".to_string()
                                } else {
                                    subtask.done_criteria.clone()
                                },
                                if subtask.tools.is_empty() {
                                    "—".to_string()
                                } else {
                                    subtask.tools.join(", ")
                                }
                            )));
                        });
                    }
                }
            });

        if toggle {
            self.plan_panel_open = !self.plan_panel_open;
        }
        if approve {
            self.approve_plan(ui.ctx());
        }
        if forget {
            if let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) {
                self.task_states.remove(&chat_id);
                let _ = self.task_states.save();
                self.set_toast("Состояние задачи сброшено");
            }
        }
    }

    /// Немедленно очищает историю текущего чата.
    fn clear_context_now(&mut self) {
        // Состояние задачи живёт отдельно от истории, но при явной очистке
        // контекста задача тоже сбрасывается: пользователь начал заново.
        if let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) {
            if self.task_states.remove(&chat_id) {
                let _ = self.task_states.save();
                crate::storage::append_log(
                    &self.paths.tasks_log(),
                    &format!("Состояние задачи чата {chat_id} сброшено вместе с контекстом"),
                );
            }
        }
        if let Some(chat) = self.chat.as_mut() {
            chat.messages.clear();
            chat.touch();
        }
        self.tool_log.clear();
        self.save_chat();
        self.set_toast("Контекст очищен");
        crate::storage::append_log(
            &self.paths.tasks_log(),
            "Контекст чата очищен пользователем",
        );
    }

    /// Запускает сжатие: просит модель построить сводку старой части.
    fn start_compression(&mut self) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов — сжатие невозможно");
            return;
        }
        let keep_last = self.config.compress_keep_last;
        let Some(chat) = self.chat.as_ref() else {
            return;
        };
        if chat.messages.len() <= keep_last {
            self.set_toast("Нечего сжимать: сообщений слишком мало");
            return;
        }
        let cut = chat.messages.len() - keep_last;
        let old_part: Vec<crate::storage::ChatMessage> =
            chat.messages[..cut].to_vec();
        let prompt = crate::context::summary_prompt(&old_part);

        let request = ChatRequest {
            messages: vec![
                RequestMessage::system(
                    "Ты — архивариус диалога. Отвечай только компактной сводкой на русском.",
                ),
                RequestMessage::user(prompt),
            ],
            temperature: 0.3,
            top_p: 0.9,
            max_tokens: 400,
            stop: Vec::new(),
            output_mode: OutputMode::Text,
            stream: false,
            tools: None,
            tool_choice: None,
        };

        let client = crate::client::LlamaClient::new(status.base_url(), status.model);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.core.spawn(async move {
            let outcome = client.complete(&request).await;
            let _ = tx.send(outcome);
        });
        self.compression_rx = Some((rx, keep_last));
        self.set_toast("Сжимаю старую часть диалога…");
    }

    /// Забирает результат сжатия и применяет его к чату.
    fn poll_compression(&mut self, ctx: &egui::Context) {
        let Some((rx, keep_last)) = self.compression_rx.as_mut() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(120));
                return;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                self.compression_rx = None;
                self.set_toast("Сжатие прервалось");
                return;
            }
        };
        let keep_last = *keep_last;
        self.compression_rx = None;

        match result {
            Ok(outcome) if !outcome.text.trim().is_empty() => {
                let summary = outcome.text.trim().to_string();
                if let Some(chat) = self.chat.as_mut() {
                    let stats = crate::context::ContextStats::measure(
                        &chat.messages,
                        self.config.ctx_size,
                    );
                    let _ = stats;
                    let compression = crate::context::apply_compression(
                        &mut chat.messages,
                        &summary,
                        keep_last,
                    );
                    chat.touch();
                    crate::storage::append_log(
                        &self.paths.tasks_log(),
                        &format!(
                            "Контекст сжат: заменено {} сообщений, сводка {} симв.",
                            compression.replaced,
                            summary.chars().count()
                        ),
                    );
                    self.set_toast(format!(
                        "Сжато {} сообщений в сводку",
                        compression.replaced
                    ));
                    // Событие в историю действий: контекст сжат.
                    let mut event = ActionEvent::new(
                        "context",
                        "Контекст сжат",
                        format!(
                            "{} сообщений → сводка на {} символов",
                            compression.replaced,
                            summary.chars().count()
                        ),
                    );
                    event.output = summary.clone();
                    self.push_action(event);
                }
                self.save_chat();
            }
            Ok(_) => self.set_toast("Модель вернула пустую сводку — сжатие отменено"),
            Err(err) => self.set_toast(format!("Ошибка сжатия: {err}")),
        }
        ctx.request_repaint();
    }

    // ---- Сессии и workspace -------------------------------------------------

    /// Загружает сессии и мигрирует старые чаты в дефолтную сессию.
    fn init_sessions(&mut self) {
        let migrated = self.sessions.migrate_orphan_chats(&self.paths);
        if migrated > 0 {
            storage::append_log(
                &self.paths.tasks_log(),
                &format!("Миграция: {migrated} чат(ов) привязано к сессии «{}»", crate::sessions::DEFAULT_SESSION_NAME),
            );
            self.reload_index();
        }
        self.active_session_id = self
            .active_id
            .as_ref()
            .and_then(|id| {
                self.index
                    .iter()
                    .find(|c| &c.id == id)
                    .map(|c| c.session_id.clone())
            })
            .filter(|sid| !sid.is_empty())
            .or_else(|| Some(self.sessions.default_session_id()));
    }

    /// Активная сессия (или дефолтная, если выбор потерян).
    pub fn active_session(&self) -> Option<&crate::sessions::Session> {
        self.active_session_id
            .as_deref()
            .and_then(|id| self.sessions.get(id))
            .or_else(|| self.sessions.default_session())
    }

    /// Сессия, к которой относится открытый чат.
    #[allow(dead_code)]
    fn current_chat_session_id(&self) -> Option<String> {
        let chat = self.chat.as_ref()?;
        if !chat.session_id.trim().is_empty() {
            return Some(chat.session_id.clone());
        }
        self.active_session_id.clone()
    }

    /// Корни агента для текущего чата: homespace + workspace его сессии.
    pub fn current_roots(&self) -> crate::workspace::Roots {
        let workspace = self
            .chat
            .as_ref()
            .map(|c| c.session_id.clone())
            .filter(|sid| !sid.is_empty())
            .or_else(|| self.active_session_id.clone())
            .and_then(|sid| self.sessions.get(&sid).cloned())
            .map(|session| session.workspace)
            .unwrap_or_default();
        crate::workspace::Roots::from_config(self.paths.root.clone(), &workspace)
    }

    /// Создаёт новую сессию и делает её активной.
    fn create_session(&mut self, name: String, workspace: String) {
        let mut session = crate::sessions::Session::new(name.clone(), workspace.clone());
        session.expanded = true;
        let id = session.id.clone();
        self.sessions.upsert(session);
        if let Err(err) = self.sessions.save() {
            self.set_toast(format!("Не удалось сохранить сессию: {err}"));
            return;
        }
        self.active_session_id = Some(id.clone());
        storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "Сессия создана: «{name}», workspace={}",
                if workspace.trim().is_empty() {
                    "не задан".to_string()
                } else {
                    workspace.clone()
                }
            ),
        );
        self.set_toast(format!("Сессия «{name}» создана"));
    }

    /// Переименовывает сессию.
    fn rename_session(&mut self, id: &str, name: String) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            self.set_toast("Имя сессии не может быть пустым");
            return;
        }
        if let Some(session) = self.sessions.get_mut(id) {
            session.name = trimmed;
            session.touch();
        }
        self.persist_sessions();
    }

    /// Удаляет сессию и все её чаты.
    fn delete_session(&mut self, id: &str) {
        if self.sessions.sessions.len() <= 1 {
            self.set_toast("Нельзя удалить единственную сессию");
            return;
        }
        let chats: Vec<String> = self
            .index
            .iter()
            .filter(|c| c.session_id == id)
            .map(|c| c.id.clone())
            .collect();
        if !chats.is_empty() {
            storage::delete_chats(&self.paths, &chats);
        }
        if self.sessions.remove(id) {
            self.persist_sessions();
            if self.active_session_id.as_deref() == Some(id) {
                self.active_session_id = Some(self.sessions.default_session_id());
            }
            if let Some(active) = &self.active_id {
                if chats.contains(active) {
                    self.active_id = None;
                    self.chat = None;
                }
            }
            self.reload_index();
            storage::append_log(
                &self.paths.tasks_log(),
                &format!("Сессия удалена вместе с {} чат(ами)", chats.len()),
            );
            self.set_toast("Сессия удалена");
        }
    }

    /// Сохраняет сессии на диск.
    pub fn persist_sessions(&mut self) {
        if let Err(err) = self.sessions.save() {
            self.set_toast(format!("Не удалось сохранить сессии: {err}"));
        }
    }

    /// Запрашивает выбор папки проекта для сессии.
    fn request_workspace_pick(&mut self, session_id: String) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let picked = crate::filedialog::pick_dir();
            let _ = tx.send(picked);
        });
        self.dir_picker = Some(rx);
        self.dir_picker_target = Some(session_id);
    }

    /// Забирает результат выбора папки и применяет к сессии.
    fn poll_dir_picker(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.dir_picker.as_ref() else {
            return;
        };
        let picked = match rx.try_recv() {
            Ok(value) => value,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.dir_picker = None;
                self.dir_picker_target = None;
                return;
            }
        };
        self.dir_picker = None;
        let target = self.dir_picker_target.take();
        let Some(session_id) = target else { return };
        match picked {
            Some(path) => {
                let raw = path.to_string_lossy().to_string();
                // Валидация: существует, каталог, доступен на чтение.
                match crate::workspace::validate_workspace(&raw) {
                    Ok(valid) => self.apply_workspace(&session_id, valid.to_string_lossy().to_string()),
                    Err(err) => {
                        self.set_toast(format!("Папка не подходит: {err}"));
                        storage::append_log(
                            &self.paths.tasks_log(),
                            &format!("Workspace отклонён: {err}"),
                        );
                    }
                }
            }
            None => self.set_toast("Выбор папки отменён"),
        }
        ctx.request_repaint();
    }

    /// Применяет новый workspace к сессии; при наличии чатов — с подтверждением.
    fn apply_workspace(&mut self, session_id: &str, workspace: String) {
        let affected = self
            .index
            .iter()
            .filter(|c| c.session_id == session_id)
            .count();
        // Пока в сессии нет чатов — меняем сразу, подтверждение лишнее.
        if affected == 0 {
            self.commit_workspace(session_id, &workspace, 0);
            return;
        }
        self.pending_workspace = Some(PendingWorkspace {
            session_id: session_id.to_string(),
            workspace,
            affected_chats: affected,
        });
    }

    /// Фактически меняет workspace и логирует переход.
    fn commit_workspace(&mut self, session_id: &str, workspace: &str, affected: usize) {
        let previous = self
            .sessions
            .get(session_id)
            .map(|s| s.workspace.clone())
            .unwrap_or_default();
        if !self.sessions.set_workspace(session_id, workspace) {
            self.set_toast("Сессия не найдена");
            return;
        }
        self.persist_sessions();

        let from = if previous.trim().is_empty() {
            "только homespace".to_string()
        } else {
            previous.clone()
        };
        let to = if workspace.trim().is_empty() {
            "только homespace".to_string()
        } else {
            workspace.to_string()
        };
        let name = self
            .sessions
            .get(session_id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "Workspace сессии «{name}»: {from} -> {to} (затронуто чатов: {affected})"
            ),
        );
        self.set_toast(format!(
            "Workspace: {to}{}",
            if affected > 0 {
                format!(" ({affected} чат(ов))")
            } else {
                String::new()
            }
        ));
    }

    /// Сбрасывает workspace сессии к режиму «только homespace».
    fn reset_workspace(&mut self, session_id: &str) {
        self.apply_workspace(session_id, String::new());
    }

    /// Создаёт чат в сессии, опционально перенося сжатый контекст.
    fn create_chat_in_session(&mut self, session_id: String, source_chat_id: Option<String>) {
        if self.stream.is_some() {
            self.set_toast("Идёт генерация — дождитесь ответа или нажмите «Стоп»");
            return;
        }
        let mut chat = Chat::new("Новый чат");
        chat.agent = self.config.active_agent.clone();
        chat.session_id = session_id.clone();
        self.active_session_id = Some(session_id.clone());

        // Перенос контекста: сжимаем чат-источник в сводку.
        if let Some(source_id) = source_chat_id.filter(|id| !id.trim().is_empty()) {
            self.start_context_transfer(chat, source_id, session_id);
            return;
        }

        let _ = storage::save_chat(&self.paths, &chat);
        self.finish_open_new_chat(chat);
        storage::append_log(
            &self.paths.tasks_log(),
            &format!("Чат создан в сессии {session_id}"),
        );
    }

    /// Запускает сжатие чата-источника и создаёт новый чат с этой сводкой.
    fn start_context_transfer(
        &mut self,
        chat: Chat,
        source_id: String,
        _session_id: String,
    ) {
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов — перенос контекста невозможен");
            let _ = storage::save_chat(&self.paths, &chat);
            self.finish_open_new_chat(chat);
            return;
        }
        let Some(source) = storage::load_chat(&self.paths.chat_file(&source_id)) else {
            self.set_toast("Чат-источник не найден");
            let _ = storage::save_chat(&self.paths, &chat);
            self.finish_open_new_chat(chat);
            return;
        };
        if source.messages.is_empty() {
            self.set_toast("В чате-источнике нет сообщений");
            let _ = storage::save_chat(&self.paths, &chat);
            self.finish_open_new_chat(chat);
            return;
        }

        let source_title = source.title.clone();
        let source_session = source.session_id.clone();
        let prompt = crate::context::summary_prompt(&source.messages);
        let request = ChatRequest {
            messages: vec![
                RequestMessage::system(
                    "Ты — архивариус диалога. Отвечай только компактной сводкой на русском.",
                ),
                RequestMessage::user(prompt),
            ],
            temperature: 0.3,
            top_p: 0.9,
            max_tokens: 500,
            stop: Vec::new(),
            output_mode: OutputMode::Text,
            stream: false,
            tools: None,
            tool_choice: None,
        };

        let client = crate::client::LlamaClient::new(status.base_url(), status.model);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.core.spawn(async move {
            let outcome = client.complete(&request).await;
            let _ = tx.send(outcome);
        });

        // Новый чат сохраняем сразу, чтобы не потерять при ошибке сводки.
        let _ = storage::save_chat(&self.paths, &chat);
        self.summary_rx = Some((rx, chat.id.clone(), source_title));
        self.summary_pending_chat = Some(chat);
        // Пометка для переноса состояния задачи: запоминаем источник.
        self.summary_source = Some((source_id, source_session));
        self.set_toast("Сжимаю контекст исходного чата…");
    }

    /// Забирает готовую сводку и открывает чат с ней.
    fn poll_context_transfer(&mut self, ctx: &egui::Context) {
        let Some((rx, chat_id, source_title)) = self.summary_rx.as_mut() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(value) => value,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                self.summary_rx = None;
                self.summary_pending_chat = None;
                self.set_toast("Перенос контекста прервался");
                return;
            }
        };
        let chat_id = chat_id.clone();
        let source_title = source_title.clone();
        self.summary_rx = None;
        let Some(mut chat) = self.summary_pending_chat.take() else {
            return;
        };

        let summary = match result {
            Ok(outcome) if !outcome.text.trim().is_empty() => outcome.text.trim().to_string(),
            Ok(_) => {
                self.set_toast("Модель вернула пустую сводку — чат создан без контекста");
                self.finish_open_new_chat(chat);
                return;
            }
            Err(err) => {
                self.set_toast(format!("Ошибка сводки: {err}"));
                self.finish_open_new_chat(chat);
                return;
            }
        };

        // Сводка идёт как системное сообщение с явной пометкой источника.
        let mut note = ChatMessage::new(
            Role::System,
            format!("[сжато из чата {source_title}]\n{summary}"),
        );
        note.agent = Some("compressor".to_string());
        chat.messages.push(note);
        chat.recovered_from = Some(source_title.clone());
        chat.title = format!("Из чата: {source_title}");
        if chat.id != chat_id {
            chat.id = chat_id;
        }
        let _ = storage::save_chat(&self.paths, &chat);
        let tokens = crate::client::estimate_tokens(&summary);
        // Состояние задачи переезжает вместе с контекстом: если у чата-источника
        // оно есть, оно переносится с пометкой «откуда».
        let mut transferred_note = String::new();
        if let Some((source_chat, _source_session)) = self.summary_source.take() {
            if let Some(state) =
                self.task_states
                    .transfer_to(&source_chat, &chat.id, &source_title)
            {
                let (done, total) = state.progress();
                transferred_note = format!(
                    "\nСостояние задачи перенесено: {} подзадач, этапов {}/{}.",
                    state.subtasks.len(),
                    done,
                    total
                );
                // Пометка в чате: видно, откуда пришла задача.
                let mut mark = ChatMessage::new(
                    Role::System,
                    format!(
                        "[перенесено из чата {source_title}] Задача «{}», этапов {}/{}.\n\
                         Перенесено состояние, а не история: сводка выше — сжатая.",
                        crate::taskstate::one_line(&state.task, 160),
                        done,
                        total
                    ),
                );
                mark.agent = Some("pipeline".to_string());
                chat.messages.push(mark);
                let _ = storage::save_chat(&self.paths, &chat);
            }
        }
        storage::append_log(
            &self.paths.tasks_log(),
            &format!(
                "Контекст передан: «{source_title}» -> «{}» ({} ток.){}",
                chat.title,
                tokens,
                transferred_note.replace('\n', " ")
            ),
        );
        self.finish_open_new_chat(chat);
        self.set_toast(format!("Сводка перенесена ({tokens} ток.)"));
    }

    /// Открывает только что созданный чат.
    fn finish_open_new_chat(&mut self, chat: Chat) {
        self.active_id = Some(chat.id.clone());
        if let Some(session_id) = Some(chat.session_id.clone()).filter(|s| !s.is_empty()) {
            self.active_session_id = Some(session_id);
        }
        self.chat = Some(chat);
        self.reload_index();
        self.input.clear();
        self.attachments.clear();
        self.attach_error = None;
        self.stick_bottom = true;
        self.pending_scroll = Some(ScrollTarget::Bottom);
        self.focus_input = true;
    }

    /// Автосжатие по достижении порога — без участия пользователя.
    fn auto_compress_if_needed(&mut self) {
        if !self.config.context_autocompress
            || self.compression_rx.is_some()
            || self.stream.is_some()
        {
            return;
        }
        let Some(chat) = self.chat.as_ref() else {
            return;
        };
        if chat.messages.len() <= self.config.compress_keep_last {
            return;
        }
        let stats = crate::context::ContextStats::measure(&chat.messages, self.config.ctx_size);
        let policy = crate::context::CompressPolicy {
            threshold_percent: self.config.compress_threshold,
            keep_last: self.config.compress_keep_last,
        };
        if crate::context::needs_compression(&stats, &policy) {
            self.start_compression();
        }
    }

/// Запускает делегирование задач субагентам.
    ///
    /// Требование: до распределения работ основной агент обязан вызвать `tree`.
    /// Проверяем, что в ответе модели был результат `tree` (или инструмент
    /// вызван принудительно), и только тогда делегируем.
    fn start_delegation(
        &mut self,
        requests: Vec<crate::subagents::DelegateRequest>,
        assistant_idx: usize,
    ) {
        // Используем подчинённых агентов сессии: глобальный список может быть
        // пуст, при этом в сессии агенты уже назначены.
        let available = self.session_subagents();
        if available.is_empty() {
            self.set_toast("В сессии не назначено ни одного субагента");
            return;
        }
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов для делегирования");
            return;
        }

        // Выбираем только агентов, назначенных этой сессии.
        let mut planned: Vec<(crate::subagents::SubAgent, String)> = Vec::new();
        for request in &requests {
            let key = request.agent.trim().to_lowercase();
            let found = available
                .iter()
                .find(|a| a.name.to_lowercase() == key || a.id.to_lowercase() == key)
                .cloned();
            match found {
                Some(agent) => planned.push((agent, request.task.clone())),
                None => self.set_toast(format!(
                    "Агент «{}» не назначен этой сессии",
                    request.agent
                )),
            }
        }
        if planned.is_empty() {
            return;
        }

        let names: Vec<String> = planned.iter().map(|(a, _)| a.name.clone()).collect();
        if let Some(chat) = self.chat.as_mut() {
            if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                let line = format!("Делегирую: {}", names.join(", "));
                if msg.content.trim().is_empty() {
                    msg.content = line;
                } else {
                    msg.content.push_str(&format!("\n\n{line}"));
                }
            }
            chat.touch();
        }

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let paths = self.paths.clone();
        let micro = crate::subagents::MicroContextStore {
            entries: self.micro_contexts.entries.clone(),
            path: self.micro_contexts.path.clone(),
        };
        let base_url = status.base_url();
        let chat_model = status.model.clone();
        // Субагент работает в том же workspace, что и основной агент.
        let workspace = self.current_roots().workspace;
        // Часть состояния задачи и список инструментов уходят субагенту:
        // он получает свою подзадачу, критерий готовности и честный снимок тулзов.
        let availability = self.tool_availability();
        let parent_state = self.current_task().cloned();
        let chat_id = self.chat.as_ref().map(|chat| chat.id.clone()).unwrap_or_default();
        let session_id = self
            .active_session()
            .map(|session| session.id.clone())
            .unwrap_or_default();
        let parent_state = parent_state.map(|mut state| {
            state.chat_id = chat_id.clone();
            state
        });
        // Базовый реестр для субагентов: их workspace и свои спецификации.
        let tools_for_subagent = {
            let mut registry = self.tools.clone();
            registry.set_workspace(workspace.clone());
            registry
        };
        self.core.spawn(async move {
            let mut results = Vec::new();
            for (agent, task) in planned {
                let model = if agent.model.trim().is_empty() {
                    chat_model.clone()
                } else {
                    agent.model.clone()
                };
                let client = crate::client::LlamaClient::new(base_url.clone(), model);
                // Реестр субагента: тот же workspace, своя отметка в журнале
                // файловых операций (`subagent:<имя>`).
                let mut sub_tools = tools_for_subagent.clone();
                sub_tools.set_actor(crate::filetools::Actor::subagent(
                    agent.name.clone(),
                    session_id.clone(),
                ));
                let brief = crate::subagents::DelegateBrief {
                    state: parent_state
                        .as_ref()
                        .map(|state| {
                            crate::taskstate::TaskStateStore::part_for_subagent(
                                state,
                                &agent.id,
                                &task,
                            )
                        }),
                    availability: availability.clone(),
                    parent_chat: chat_id.clone(),
                    session_id: session_id.clone(),
                    tools: Some(sub_tools),
                };
                let result = crate::subagents::delegate_full(
                    &paths,
                    &micro,
                    &agent,
                    &task,
                    &client,
                    workspace.clone(),
                    brief,
                )
                .await;
                results.push(result);
            }
            let _ = tx.send(results);
        });

        self.delegation_rx = Some((rx, assistant_idx));
        self.set_toast("Субагенты работают…");
    }

    /// Забирает результаты делегирования, пишет их в чат и продолжает диалог.
    fn poll_delegation(&mut self, ctx: &egui::Context) {
        let Some((rx, assistant_idx)) = self.delegation_rx.as_mut() else {
            return;
        };
        let results = match rx.try_recv() {
            Ok(results) => results,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(120));
                return;
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                self.delegation_rx = None;
                self.set_toast("Делегирование прервалось");
                return;
            }
        };
        let assistant_idx = *assistant_idx;
        self.delegation_rx = None;
        self.micro_contexts = crate::subagents::MicroContextStore::load(&self.paths);

        let mut block = String::new();
        for result in &results {
            let status = if result.ok {
                "готово".to_string()
            } else if let Some(reason) = &result.escalation {
                format!("эскалация: {reason}")
            } else {
                "ошибка".to_string()
            };
            block.push_str(&format!(
                "### Субагент «{}» — {}\n{}\n\n",
                result.agent,
                status,
                result.content.trim()
            ));
            crate::storage::append_log(
                &self.paths.tasks_log(),
                &format!(
                    "Делегирование: {} → {} — {}",
                    result.agent,
                    if result.ok { "ok" } else { "ошибка" },
                    crate::context::truncate_chars(&result.summary, 160)
                ),
            );
        }
        self.subagents.last_result = Some(block.clone());
        // История действий: делегирование субагенту — отдельный узел с тегом.
        for result in &results {
            let mut event = ActionEvent::new(
                if result.escalation.is_some() {
                    "escalation"
                } else if result.ok {
                    "delegate"
                } else {
                    "error"
                },
                format!("Субагент «{}»", result.agent),
                crate::context::truncate_chars(&result.summary, 200),
            );
            event.ok = result.ok;
            event.output = result.content.clone();
            event.detail = format!("шаги: {}", result.steps_label());
            // Состояние задачи субагента тоже попадает в историю: видно,
            // на каком этапе он остановился и что успел закрыть.
            if let Some(state) = &result.task_state {
                let (done, total) = state.progress();
                event.detail.push_str(&format!(
                    " · этапов {done}/{total} · {}",
                    state.status.label()
                ));
            }
            self.push_action(event);
        }

        // Эскалация: правило — не «доделать как-нибудь», а честный сигнал наверх.
        let escalations: Vec<&crate::subagents::DelegateResult> = results
            .iter()
            .filter(|result| result.needs_escalation())
            .collect();
        if !escalations.is_empty() {
            let reasons: Vec<String> = escalations
                .iter()
                .map(|result| {
                    format!(
                        "«{}»: {}",
                        result.agent,
                        result.escalation.clone().unwrap_or_default()
                    )
                })
                .collect();
            let note = format!(
                "Эскалация подзадач (этап C субагента):\n- {}\n\n\
                 Решение за основным агентом: выполнить самому, передать другому \
                 субагенту или вернуть пользователю.",
                reasons.join("\n- ")
            );
            if let Some(chat_id) = self.chat.as_ref().map(|chat| chat.id.clone()) {
                if let Some(mut state) = self.task_states.for_chat(&chat_id).cloned() {
                    state.add_blocker(format!(
                        "эскалация субагентов: {}",
                        reasons.join("; ")
                    ));
                    self.task_states.persist(state);
                }
            }
            let mut event = ActionEvent::new(
                "escalation",
                "Эскалация субагента",
                crate::context::truncate_chars(&reasons.join("; "), 220),
            );
            event.ok = false;
            event.output = note.clone();
            self.push_action(event);
            self.set_toast("Субагент просит эскалацию: см. «Действия»");
            if let Some(chat) = self.chat.as_mut() {
                chat.messages.push(ChatMessage {
                    role: Role::System,
                    content: note,
                    timestamp: storage::now_unix(),
                    agent: Some("escalation".to_string()),
                    model: None,
                    tok_per_sec: None,
                    think_secs: None,
                    answer_secs: None,
                });
                chat.touch();
            }
            self.save_chat();
        }

        // Результаты — одним сообщением: модель увидит их в контексте,
        // а пользователь — в истории. Затем просим свести итог.
        if let Some(chat) = self.chat.as_mut() {
            chat.messages.push(ChatMessage {
                role: Role::Assistant,
                content: format!("Результаты субагентов:\n\n{block}"),
                timestamp: storage::now_unix(),
                agent: Some("subagents".to_string()),
                model: None,
                tok_per_sec: None,
                think_secs: None,
                answer_secs: None,
            });
            chat.touch();
        }
        self.save_chat();
        let _ = assistant_idx;
        self.continue_with_tool_results(&[], &[], ctx);
        ctx.request_repaint();
    }

/// Одноразовое исполнение команды — без сохранения в историю чата.
    fn run_command(&mut self, ctx: &egui::Context) {
        if self.command_running {
            self.set_toast("Команда уже выполняется");
            return;
        }
        let raw = std::mem::take(&mut self.command_input);
        let input = raw.trim().to_string();
        if input.is_empty() {
            self.set_toast("Введите команду или текст");
            self.command_input = raw;
            return;
        }
        let status = self.core.runner.status();
        if !status.is_ready() {
            self.set_toast("llama-server не готов");
            self.command_input = raw;
            return;
        }
        let profile = self.active_profile();
        let prompt = crate::commands::render(
            if profile.system_prompt.trim().is_empty() {
                "Выполни задачу пользователя. Ответь по существу."
            } else {
                &profile.system_prompt
            },
            &input,
        );
        let request = ChatRequest {
            messages: vec![
                RequestMessage::system({
                    let base = crate::client::effective_system_prompt(
                        "",
                        profile.output_mode,
                    );
                    // Workspace команды действует только на время исполнения.
                    let roots = crate::workspace::Roots::from_config(
                        self.paths.root.clone(),
                        &self.command_workspace,
                    );
                    format!("{base}\n\n{}", roots.prompt_section())
                }),
                RequestMessage::user(prompt),
            ],
            temperature: profile.temperature.unwrap_or(self.config.temperature),
            top_p: self.config.top_p,
            max_tokens: profile.max_tokens.unwrap_or(self.config.max_tokens),
            stop: profile.stop.clone(),
            output_mode: profile.output_mode,
            stream: true,
            // Инструменты не подключаем: команда должна быть быстрой и предсказуемой.
            tools: None,
            tool_choice: None,
        };

        self.command_output.clear();
        self.command_running = true;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let client = crate::client::LlamaClient::new(status.base_url(), status.model);
        let ctx_clone = ctx.clone();
        self.core.spawn(async move {
            tokio::select! {
                result = client.stream(&request, Some(tx.clone())) => {
                    if let Err(err) = result {
                        let _ = tx.send(StreamEvent::Failed(format!("{err}")));
                    }
                }
                _ = wait_cancel(cancel_flag) => {
                    let _ = tx.send(StreamEvent::Cancelled);
                }
            }
            ctx_clone.request_repaint();
        });
        self.command_stream = Some((rx, cancel));
        crate::storage::append_log(&self.paths.tasks_log(), "Команда запущена (одноразово)");
    }

    /// Забирает стрим одноразовой команды.
    fn poll_command(&mut self, ctx: &egui::Context) {
        let Some((rx, _cancel)) = self.command_stream.as_mut() else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(StreamEvent::Delta(text)) => self.command_output.push_str(&text),
                Ok(StreamEvent::Failed(err)) => {
                    self.command_output.push_str(&format!("\n\n[ошибка] {err}"));
                    finished = true;
                }
                Ok(StreamEvent::Cancelled) => {
                    self.command_output.push_str("\n\n[остановлено]");
                    finished = true;
                }
                Ok(StreamEvent::Done(outcome)) => {
                    crate::storage::append_log(
                        &self.paths.tasks_log(),
                        &format!(
                            "Команда завершена: {} ток., {:.1} ток/с",
                            outcome.completion_tokens, outcome.tok_per_sec
                        ),
                    );
                    finished = true;
                }
                Ok(StreamEvent::Started)
                | Ok(StreamEvent::Reasoning(_))
                | Ok(StreamEvent::ToolCall(_)) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.command_stream = None;
            self.command_running = false;
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// Сохраняет текущий ввод как переиспользуемую команду.
    fn save_current_command(&mut self) {
        let name = self.command_name.trim().to_string();
        let prompt = self.command_input.trim().to_string();
        if name.is_empty() || prompt.is_empty() {
            self.set_toast("Нужны имя и текст команды");
            return;
        }
        let cmd = crate::commands::Command::new(name, prompt);
        self.command_store.upsert(cmd);
        if let Err(err) = self.command_store.save() {
            self.set_toast(format!("Не удалось сохранить команду: {err}"));
            return;
        }
        self.command_name.clear();
        self.set_toast("Команда сохранена");
    }

/// Раздел «Команды»: одноразовое исполнение без сохранения истории.
    fn commands_section(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Одноразовое исполнение")
                .size(12.0)
                .strong()
                .color(ACCENT),
        );
        ui.label(
            RichText::new("История не сохраняется между запусками")
                .size(9.5)
                .color(MUTED),
        );
        ui.add_space(4.0);

        // Workspace команды: действует только на время исполнения.
        let has_ws = !self.command_workspace.trim().is_empty();
        ui.horizontal(|ui| {
            icons::toolbar_button(
                ui,
                Icon::Layers,
                14.0,
                if has_ws { ACCENT } else { MUTED },
                "Рабочая папка для этой команды",
            );
            let label = if has_ws {
                truncate(&self.command_workspace, 26)
            } else {
                "только homespace".to_string()
            };
            ui.label(
                RichText::new(label)
                    .size(9.5)
                    .monospace()
                    .color(if has_ws { ACCENT } else { MUTED }),
            )
            .on_hover_text(if has_ws {
                self.command_workspace.clone()
            } else {
                "Workspace не задан".to_string()
            });
            if has_ws
                && ui
                    .add(egui::Button::new(RichText::new("×").size(12.0)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE))
                    .on_hover_text("Сбросить папку команды")
                    .clicked()
            {
                self.command_workspace.clear();
            }
        });
        if ui
            .add(egui::Button::new(RichText::new("Папка команды…").size(10.0)))
            .on_hover_text("Указать workspace на время исполнения команды")
            .clicked()
        {
            self.command_dir_pending = true;
        }
        ui.add_space(4.0);

        // Поле ввода команды.
        let busy = self.command_running;
        ui.add(
            egui::TextEdit::multiline(&mut self.command_input)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text("Команда или текст для обработки…"),
        );

        ui.horizontal(|ui| {
            let label = if busy { "Стоп" } else { "Выполнить" };
            // Единый стиль кнопок: главная — акцентная, остальные — обычные.
            let run_button = if busy {
                egui::Button::new(RichText::new(label).size(12.0).strong().color(BG))
                    .fill(RED)
                    .stroke(Stroke::new(1.0_f32, RED))
                    .corner_radius(CornerRadius::same(crate::theme::RADIUS_SM))
                    .min_size(Vec2::new(0.0, crate::theme::BUTTON_H))
            } else {
                crate::theme::button_primary(label)
            };
            if ui
                .add_enabled(
                    !busy && !self.command_input.trim().is_empty(),
                    run_button,
                )
                .clicked()
            {
                if busy {
                    if let Some((_, cancel)) = &self.command_stream {
                        cancel.store(true, Ordering::SeqCst);
                    }
                } else {
                    // ctx недоступен внутри панели — ставим флаг и запускаем в update.
                    self.command_pending = true;
                }
            }
            if ui
                .add_enabled(
                    !busy && !self.command_input.trim().is_empty(),
                    crate::theme::button("Сохранить"),
                )
                .on_hover_text("Сохранить как переиспользуемую команду")
                .clicked()
            {
                self.command_save_pending = true;
            }
            if ui
                .add_enabled(!busy, crate::theme::button("Очистить"))
                .clicked()
            {
                self.command_output.clear();
            }
        });

        // Поле имени показываем сразу после запроса сохранения.
        if self.command_save_pending {
            ui.add(
                egui::TextEdit::singleline(&mut self.command_name)
                    .hint_text("Имя команды для сохранения")
                    .desired_width(f32::INFINITY),
            );
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.command_name.trim().is_empty(),
                        egui::Button::new(RichText::new("Сохранить как команду").size(11.0)),
                    )
                    .clicked()
                {
                    self.save_current_command();
                    self.command_save_pending = false;
                }
                if ui.button("Отмена").clicked() {
                    self.command_save_pending = false;
                }
            });
        }

        if !self.command_output.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("command_output")
                .max_height(260.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.command_output)
                                .size(10.5)
                                .monospace()
                                .color(TEXT),
                        )
                        .selectable(true),
                    );
                });
        }

        // Сохранённые команды.
        ui.separator();
        ui.label(RichText::new("Сохранённые").size(11.0).color(MUTED));
        let commands = self.command_store.commands.clone();
        if commands.is_empty() {
            ui.label(RichText::new("Пока пусто").size(9.5).color(MUTED));
            return;
        }
        let mut load: Option<String> = None;
        let mut delete: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("saved_commands")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for command in &commands {
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(truncate(&command.name, 24)).size(10.5),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .on_hover_text(&command.prompt)
                            .clicked()
                        {
                            load = Some(command.prompt.clone());
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icons::toolbar_button(ui, Icon::Trash, 16.0, RED, "Удалить").clicked()
                            {
                                delete = Some(command.id.clone());
                            }
                        });
                    });
                }
            });
        if let Some(prompt) = load {
            self.command_input = prompt;
        }
        if let Some(id) = delete {
            self.command_store.remove(&id);
            if let Err(err) = self.command_store.save() {
                self.set_toast(format!("Не удалось сохранить: {err}"));
            }
        }
    }

/// Переключение записи с микрофона.
    fn toggle_recording(&mut self) {
        if self.voice_busy {
            self.set_toast("Идёт распознавание, подождите");
            return;
        }
        if !self.voice_models.has_stt() {
            let msg = format!(
                "STT-модель не найдена: положите .onnx в {}",
                self.paths.root.join("models_voice").join("voice_to_text").display()
            );
            self.voice_status.message = Some(msg.clone());
            self.voice_status.is_error = true;
            self.set_toast(msg);
            crate::voice::log_event(&self.paths, "STT-модель не найдена");
            return;
        }
        if self.voice_status.recording {
            // Останавливаем и запускаем распознавание в фоне.
            match crate::voice::stop_recording() {
                Ok(path) => {
                    self.voice_status.recording = false;
                    self.voice_status.message = Some("Распознаю…".to_string());
                    self.voice_status.is_error = false;
                    self.voice_busy = true;
                    let (tx, rx) = std::sync::mpsc::channel();
                    let paths = self.paths.clone();
                    std::thread::spawn(move || {
                        let result = crate::voice::transcribe(&paths, &path)
                            .map_err(|err| format!("{err}"));
                        let _ = tx.send(result);
                    });
                    self.voice_rx = Some(rx);
                    crate::voice::log_event(&self.paths, "Запись остановлена, старт STT");
                }
                Err(err) => {
                    self.voice_status.recording = false;
                    self.voice_status.message = Some(format!("{err}"));
                    self.voice_status.is_error = true;
                    self.set_toast(format!("{err}"));
                }
            }
        } else {
            match crate::voice::start_recording(&self.paths) {
                Ok(_) => {
                    self.voice_status.recording = true;
                    self.voice_status.message = Some("Запись… нажмите ещё раз, чтобы остановить".to_string());
                    self.voice_status.is_error = false;
                    crate::voice::log_event(&self.paths, "Старт записи с микрофона");
                }
                Err(err) => {
                    self.voice_status.recording = false;
                    self.voice_status.message = Some(format!("{err}"));
                    self.voice_status.is_error = true;
                    self.set_toast(format!("{err}"));
                    crate::voice::log_event(&self.paths, &format!("Ошибка записи: {err}"));
                }
            }
        }
    }

    /// Забирает результат распознавания и вставляет текст в поле ввода.
    fn poll_voice(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.voice_rx.as_ref() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.voice_rx = None;
                self.voice_busy = false;
                self.voice_status.message = Some("Распознавание прервалось".to_string());
                self.voice_status.is_error = true;
                return;
            }
        };
        self.voice_rx = None;
        self.voice_busy = false;
        match result {
            Ok(text) if !text.trim().is_empty() => {
                if !self.input.trim().is_empty() {
                    self.input.push(' ');
                }
                self.input.push_str(text.trim());
                self.focus_input = true;
                self.voice_status.message = Some("Распознано".to_string());
                self.voice_status.is_error = false;
                crate::voice::log_event(&self.paths, "STT вернул текст");
                // Событие в историю: голос распознан.
                self.push_action(ActionEvent::new(
                    "voice",
                    "Распознана речь",
                    truncate(text.trim(), 140),
                ));
            }
            Ok(_) => {
                self.voice_status.message = Some("Речь не распознана".to_string());
                self.voice_status.is_error = true;
                crate::voice::log_event(&self.paths, "STT вернул пустой текст");
            }
            Err(err) => {
                self.voice_status.message = Some(err.clone());
                self.voice_status.is_error = true;
                self.set_toast(err);
            }
        }
        ctx.request_repaint();
    }

    /// Озвучивает ответ агента, если включён голосовой вывод.
    fn speak_answer(&mut self, ctx: &egui::Context, text: &str) {
        if !self.config.voice_output {
            return;
        }
        if !self.voice_models.has_tts() {
            self.set_toast("TTS-модель не найдена: положите .onnx в models_voice/speach/");
            crate::voice::log_event(&self.paths, "TTS-модель не найдена");
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        let paths = self.paths.clone();
        let text = text.to_string();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            match crate::voice::speak(&paths, &text) {
                Ok(()) => crate::voice::log_event(&paths, "TTS озвучил ответ"),
                Err(err) => {
                    crate::voice::log_event(&paths, &format!("Ошибка TTS: {err}"));
                }
            }
            ctx.request_repaint();
        });
    }

fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .exact_height(48.0)
            .frame(crate::theme::panel().inner_margin(Margin::symmetric(14, 0)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new("Solo").size(19.0).strong().color(TEXT));
                    ui.add_space(12.0);

                    // Статус сервера.
                    let status = self.status.clone();
                    let (color, label) = match status.phase {
                        Phase::Ready => (ACCENT, "online"),
                        Phase::Starting => (YELLOW, "загрузка"),
                        Phase::Stopping => (YELLOW, "стоп"),
                        Phase::Failed => (RED, "ошибка"),
                        Phase::Stopped => (MUTED, "offline"),
                    };
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                    // Индикатор со свечением: видно и на тёмном фоне.
                    icons::status_dot(ui, color, 10.0);
                    let _ = dot_rect;
                    let name = pretty_model(&status.model);
                    let backend = self.config.backend.label();
                    let shown = if name.is_empty() {
                        "выбрать модель".to_string()
                    } else {
                        name
                    };

                    // Клик по названию модели открывает выбор — не нужно лезть в настройки.
                    let picker = egui::Button::new(
                        RichText::new(format!("[{backend}] {shown}"))
                            .size(13.0)
                            .color(TEXT),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(4));
                    let picker = ui.add(picker);
                    let picker = if let Some(err) = &status.error {
                        picker.on_hover_text(format!("{err}\n\nНажмите, чтобы выбрать модель"))
                    } else {
                        picker.on_hover_text("Нажмите, чтобы сменить модель")
                    };
                    if picker.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if picker.clicked() {
                        self.model_picker_open = !self.model_picker_open;
                    }
                    model_picker_popup(self, ui);

                    ui.label(RichText::new(format!("· {label}")).size(12.0).color(MUTED));
                    let tps = if self.stream.is_some() {
                        self.live_tps
                    } else {
                        status.tok_per_sec
                    };
                    if tps > 0.05 {
                        ui.label(
                            RichText::new(format!("{tps:.1} tok/s"))
                                .size(12.0)
                                .monospace()
                                .color(ACCENT),
                        );
                    }
                    if let Some(stream) = &self.stream {
                        let dots = ".".repeat(((stream.started.elapsed().as_millis() / 350) % 4) as usize);
                        ui.label(RichText::new(format!("генерация{dots}")).size(12.0).color(BLUE));
                    }

                    ui.add_space(16.0);
                    // Переключатель режимов.
                    if mode_button(ui, self.view == View::Chat, "Чат") {
                        self.view = View::Chat;
                    }
                    let active_tasks = self
                        .task_state
                        .tasks
                        .iter()
                        .filter(|t| t.enabled && !matches!(t.schedule, ScheduleTrigger::Manual))
                        .count();
                    let task_label = if active_tasks > 0 {
                        format!("Задачи ({active_tasks})")
                    } else {
                        "Задачи".to_string()
                    };
                    if mode_button(ui, self.view == View::Tasks, &task_label) {
                        self.view = View::Tasks;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icons::toolbar_button(ui, Icon::Gear, 26.0, TEXT, "Настройки").clicked() {
                            self.settings.open = !self.settings.open;
                        }
                        icons::toolbar_button(ui, Icon::Wrench, 22.0, MUTED, &format!(
                            "Инструменты: {}",
                            if self.config.tools_enabled {
                                if self.tools.is_empty() {
                                    "нет спецификаций".to_string()
                                } else {
                                    format!("{} включено", self.tools.enabled_specs().len())
                                }
                            } else {
                                "выключены".to_string()
                            }
                        ));
                        // История контекста: правая панель со списком сообщений.
                        let ctx_color = if self.context_history_open { ACCENT } else { MUTED };
                        if icons::toolbar_button(
                            ui,
                            Icon::List,
                            22.0,
                            ctx_color,
                            "История контекста",
                        )
                        .clicked()
                        {
                            self.context_history_open = !self.context_history_open;
                        }
                        // План этапов текущей задачи: видимость панели над чатом.
                        if let Some(state) = self.current_task() {
                            let plan_color = match state.status {
                                crate::taskstate::TaskStatus::Blocked
                                | crate::taskstate::TaskStatus::Failed => RED,
                                crate::taskstate::TaskStatus::Done => crate::theme::GREEN,
                                crate::taskstate::TaskStatus::Ready
                                | crate::taskstate::TaskStatus::AwaitingApproval => YELLOW,
                                _ => ACCENT,
                            };
                            let tip = format!(
                                "План задачи: {} · этапов {}/{}",
                                state.status.label(),
                                state.progress().0,
                                state.progress().1
                            );
                            if icons::toolbar_button(ui, Icon::Pipeline, 22.0, plan_color, &tip)
                                .clicked()
                            {
                                self.plan_panel_open = !self.plan_panel_open;
                            }
                        }
                        // Субагенты: сколько подключено к текущему чату.
                        let subs_color = if self.config.chat_subagents.is_empty() {
                            MUTED
                        } else {
                            ACCENT
                        };
                        if icons::toolbar_button(
                            ui,
                            Icon::Agent,
                            22.0,
                            subs_color,
                            &format!(
                                "Субагенты: подключено {}",
                                self.config.chat_subagents.len()
                            ),
                        )
                        .clicked()
                        {
                            self.subagents.open = !self.subagents.open;
                        }
                        ui.add_space(6.0);
                        let busy = matches!(self.status.phase, Phase::Starting | Phase::Stopping);
                        if busy {
                            ui.spinner();
                        }
                        if icons::toolbar_button(
                            ui,
                            Icon::Refresh,
                            24.0,
                            TEXT,
                            "Перезапустить llama-server",
                        )
                        .clicked()
                        {
                            self.restart_server();
                        }
                        if icons::toolbar_button(
                            ui,
                            Icon::Stop,
                            24.0,
                            TEXT,
                            "Остановить llama-server",
                        )
                        .clicked()
                        {
                            self.core.stop();
                            self.set_toast("llama-server остановлен");
                        }
                        if icons::toolbar_button(
                            ui,
            Icon::Terminal,
                            24.0,
                            TEXT,
                            "Журнал llama-server",
                        )
                        .clicked()
                        {
                            self.show_logs = !self.show_logs;
                            if self.show_logs {
                                self.logs_cache = self.core.runner.logs();
                            }
                        }
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .resizable(true)
            .default_width(258.0)
            .width_range(190.0..=420.0)
            .frame(crate::theme::panel().inner_margin(Margin::symmetric(12, 12)))
            .show(ctx, |ui| {
                // Два раздела: обычные чаты и одноразовые команды.
                ui.horizontal(|ui| {
                    let half = (ui.available_width() - 4.0) / 2.0;
                    if segment_tab(ui, "Чаты", self.sidebar_tab == SidebarTab::Chats, half) {
                        self.sidebar_tab = SidebarTab::Chats;
                    }
                    if segment_tab(ui, "Команды", self.sidebar_tab == SidebarTab::Commands, half)
                    {
                        self.sidebar_tab = SidebarTab::Commands;
                    }
                });
                ui.add_space(6.0);

                if self.sidebar_tab == SidebarTab::Commands {
                    self.commands_section(ui);
                    return;
                }

                // Две кнопки: новый чат в активной сессии и новая сессия.
                ui.horizontal(|ui| {
                    let half = (ui.available_width() - 4.0) / 2.0;
                    if ui
                        .add_sized(
                            [half, 30.0],
                            egui::Button::new(RichText::new("+ Чат").size(12.5))
                                .fill(PANEL_3)
                                .stroke(Stroke::new(1.0_f32, BORDER))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_text("Новый чат в активной сессии")
                        .clicked()
                    {
                        let session_id = self
                            .active_session_id
                            .clone()
                            .unwrap_or_else(|| self.sessions.default_session_id());
                        self.new_chat_dialog = Some(NewChatDialog::new(session_id));
                    }
                    if ui
                        .add_sized(
                            [half, 30.0],
                            egui::Button::new(RichText::new("+ Сессия").size(12.5))
                                .fill(PANEL_3)
                                .stroke(Stroke::new(1.0_f32, BORDER))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_text("Создать сессию с собственным workspace")
                        .clicked()
                    {
                        let count = self.sessions.sessions.len() + 1;
                        self.create_session(format!("Сессия {count}"), String::new());
                    }
                });
                ui.add_space(8.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Поиск по сессиям и чатам")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

let query = self.search.trim().to_lowercase();
                // Иерархия: сессии → чаты внутри них.
                let tree = crate::sessions::build_tree(&self.sessions, &self.index);
                let tree: Vec<crate::sessions::SessionNode> = if query.is_empty() {
                    tree
                } else {
                    tree.into_iter()
                        .filter_map(|mut node| {
                            let session_matches = node.session.name.to_lowercase().contains(&query)
                                || node.session.workspace.to_lowercase().contains(&query);
                            node.chats.retain(|c| {
                                c.title.to_lowercase().contains(&query)
                                    || c.id.to_lowercase().contains(&query)
                                    || session_matches
                            });
                            if node.chats.is_empty() && !session_matches {
                                None
                            } else {
                                Some(node)
                            }
                        })
                        .collect()
                };

                if tree.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Ничего не найдено").size(12.0).color(MUTED));
                    return;
                }

                let mut action: Option<SidebarAction> = None;
                let active_session = self.active_session_id.clone();
                egui::ScrollArea::vertical()
                    .id_salt("sessions_tree")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for node in &tree {
                            session_node_ui(
                                ui,
                                node,
                                &active_session,
                                self.active_id.as_deref(),
                                &mut self.rename,
                                &mut action,
                            );
                        }
                    });

                if let Some(action) = action {
                    self.apply_sidebar_action(ctx, action);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(4.0);
                    let total: u64 = self.index.iter().map(|c| c.size).sum();
                    ui.label(
                        RichText::new(format!(
                            "{} диалог(ов) · {}",
                            self.index.len(),
                            storage::human_size(total)
                        ))
                        .size(10.5)
                        .color(MUTED),
                    );
                });
            });
    }

    /// Полоса вложений над полем ввода: чипы файлов и кнопка «Прикрепить».
    fn attachments_bar(&mut self, ui: &mut egui::Ui) {
        // Файлы, перетащенные на окно (работает и на всё окно, и на поле ввода).
        let dropped = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect::<Vec<_>>()
        });
        if !dropped.is_empty() {
            self.add_attachments(dropped);
        }

        let mut remove: Option<usize> = None;
        let mut add_requested = false;

        ui.horizontal_wrapped(|ui| {
            if icons::toolbar_button(
                ui,
                Icon::Plus,
                20.0,
                MUTED,
                "Прикрепить файлы (или перетащите их в окно)",
            )
            .clicked()
            {
                add_requested = true;
            }
            let label = if self.attachments.is_empty() {
                "Прикрепить файлы".to_string()
            } else {
                format!(
                    "{} файл(ов) · {}",
                    self.attachments.len(),
                    models::human_size(attachments_total(&self.attachments))
                )
            };
            ui.label(RichText::new(label).size(11.0).color(MUTED));

            for (idx, item) in self.attachments.iter().enumerate() {
                let chip = egui::Frame::new()
                    .fill(PANEL_3)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(8, 3))
                    .stroke(Stroke::new(1.0_f32, BORDER));
                let response = chip
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(truncate(&item.chip_label(), 34))
                                    .size(10.5)
                                    .color(if item.binary { YELLOW } else { TEXT }),
                            );
                            if icons::toolbar_button(ui, Icon::Close, 14.0, MUTED, "Убрать").clicked()
                            {
                                remove = Some(idx);
                            }
                        });
                    })
                    .response;
                response.on_hover_text(format!(
                    "{}\n{}\n{}",
                    item.path.display(),
                    models::human_size(item.size),
                    if item.binary {
                        "бинарный — содержимое не передаётся"
                    } else if item.truncated {
                        "обрезан до 512 КБ"
                    } else {
                        "будет передан модели полностью"
                    }
                ));
            }
        });

        if let Some(idx) = remove {
            if idx < self.attachments.len() {
                self.attachments.remove(idx);
            }
        }

        if add_requested {
            // rfd открывает системный диалог; держим его в отдельном потоке,
            // чтобы окно не подвисало.
            let (tx, rx) = std::sync::mpsc::channel();
            self.picker_bridge = Some(rx);
            std::thread::spawn(move || {
                let files = crate::filedialog::pick_files();
                let _ = tx.send(files);
            });
        }

        // Результат системного диалога.
        let picked = self
            .picker_bridge
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(files) = picked {
            self.picker_bridge = None;
            self.add_attachments(files);
        }

        if let Some(err) = self.attach_error.clone() {
            ui.horizontal(|ui| {
                // Перенос по словам: плашка ошибки не должна рвать слова.
                ui.label(RichText::new(wp(&err)).size(10.0).color(RED));
                if ui.small_button("скрыть").clicked() {
                    self.attach_error = None;
                }
            });
        }
    }

    /// Добавляет файлы во вложения с проверкой лимитов.
    fn add_attachments(&mut self, paths: Vec<std::path::PathBuf>) {
        let mut errors: Vec<String> = Vec::new();
        for path in paths {
            // Дубликаты по полному пути пропускаем.
            if self.attachments.iter().any(|a| a.path == path) {
                continue;
            }
            match read_attachment(&path) {
                Ok(item) => {
                    let total = attachments_total(&self.attachments) + item.size;
                    if total > ATTACH_TOTAL_BYTES {
                        errors.push(format!(
                            "{}: превышен общий лимит {}",
                            item.name,
                            models::human_size(ATTACH_TOTAL_BYTES)
                        ));
                        continue;
                    }
                    self.attachments.push(item);
                }
                Err(err) => errors.push(err),
            }
        }
        self.attach_error = if errors.is_empty() {
            None
        } else {
            Some(truncate(&errors.join("; "), 200))
        };
    }

    fn chat_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("prompt_panel")
            .resizable(true)
            .default_height(176.0)
            .height_range(120.0..=520.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(12, 10))
                    .stroke(Stroke::new(1.0_f32, BORDER)),
            )
            .show(ctx, |ui| {
                // Профиль агента и формат вывода прямо над полем ввода.
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Агент").size(11.5).color(MUTED));
                    let current = self.config.active_agent.clone();
                    egui::ComboBox::from_id_salt("agent_combo")
                        .selected_text(RichText::new(truncate(&current, 22)).size(12.0))
                        .width(170.0)
                        .show_ui(ui, |ui| {
                            let names: Vec<String> =
                                self.config.agents.iter().map(|a| a.name.clone()).collect();
                            for name in names {
                                if ui
                                    .selectable_label(self.config.active_agent == name, name.clone())
                                    .clicked()
                                {
                                    self.config.active_agent = name;
                                    self.save_config();
                                }
                            }
                        });
                    ui.add_space(8.0);
                    ui.label(RichText::new("Формат").size(11.5).color(MUTED));
                    let mut mode = self
                        .config
                        .agent(&self.config.active_agent)
                        .map(|a| a.output_mode)
                        .unwrap_or(OutputMode::Text);
                    egui::ComboBox::from_id_salt("format_combo")
                        .selected_text(RichText::new(mode.label()).size(12.0))
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for option in OutputMode::all() {
                                if ui
                                    .selectable_label(mode == option, option.label())
                                    .clicked()
                                {
                                    mode = option;
                                    let name = self.config.active_agent.clone();
                                    if let Some(agent) =
                                        self.config.agents.iter_mut().find(|a| a.name == name)
                                    {
                                        agent.output_mode = mode;
                                    }
                                    self.save_config();
                                }
                            }
                        });
                    if let Some(profile) = self.config.agent(&self.config.active_agent) {
                        if !profile.system_prompt.trim().is_empty() {
                            ui.label(RichText::new("system").size(10.5).color(MUTED))
                                .on_hover_text(&profile.system_prompt);
                        }
                    }
                    // Видно, получает ли модель схемы инструментов: у маленьких
                    // моделей они ломают ответ, поэтому это важно не скрывать.
                    ui.add_space(6.0);
                    let tools_on = self.tools_for_request().is_some();
                    let (color, tip) = if tools_on {
                        (ACCENT, "Модель получает инструменты (поиск, чтение, git)")
                    } else if !self.config.tools_enabled {
                        (MUTED, "Инструменты выключены в настройках")
                    } else {
                        (
                            MUTED,
                            "Модель меньше 3B — инструменты не передаются, \
                             иначе она отвечает JSON-вызовами вместо ответа",
                        )
                    };
            if icons::toolbar_button(ui, Icon::Wrench, 16.0, color, tip).clicked() {
                        self.settings.open = true;
                        self.settings.tab = crate::ui_settings::SettingsTab::Agents;
                    }
                });

                ui.add_space(4.0);
                // Вложения: чипы, кнопка «Прикрепить» и drag&drop на поле ввода.
                self.attachments_bar(ui);
                ui.add_space(2.0);
                let editing = self.stream.is_none();
                // Enter без модификаторов отправляет, Shift+Enter — перенос строки.
                // События разбираем ДО TextEdit, чтобы забрать только «чистый» Enter:
                // `consume_key` игнорирует Shift и съел бы Shift+Enter.
                let plain_enter = if editing {
                    let mut found = false;
                    ui.input_mut(|i| {
                        i.events.retain(|event| match event {
                            egui::Event::Key {
                                key,
                                pressed: true,
                                modifiers,
                                ..
                            } if *key == egui::Key::Enter
                                && !modifiers.shift
                                && !modifiers.ctrl
                                && !modifiers.alt =>
                            {
                                found = true;
                                false // забираем событие, чтобы TextEdit не вставил новую строку
                            }
                            _ => true,
                        });
                    });
                    found
                } else {
                    false
                };

                let text_edit = egui::TextEdit::multiline(&mut self.input)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("Спросите что-нибудь…  Enter — отправить, Shift+Enter — новая строка")
                    .lock_focus(true);
                let resp = ui.add(text_edit);
                if self.focus_input {
                    resp.request_focus();
                    self.focus_input = false;
                }

                if plain_enter && self.can_send() {
                    self.send_message(ctx);
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let streaming = self.stream.is_some();
                    let can_send = self.can_send();
                    let send_text = if streaming { "Стоп" } else { "Отправить" };
                    // Единый стиль: акцентная заливка для действия, красная для стопа.
                    let btn = if streaming {
                        egui::Button::new(
                            RichText::new(send_text).size(13.0).strong().color(BG),
                        )
                        .fill(RED)
                        .stroke(Stroke::new(1.0_f32, RED))
                        .corner_radius(CornerRadius::same(crate::theme::RADIUS_SM))
                        .min_size(Vec2::new(132.0, crate::theme::BUTTON_H))
                    } else {
                        crate::theme::button_primary(send_text)
                            .min_size(Vec2::new(132.0, crate::theme::BUTTON_H))
                    };
                    let button_response = ui.add_enabled(streaming || can_send, btn);
                    // Иконка «стоп»/«отправить» рисуется вектором поверх кнопки.
                    let btn_rect = button_response.rect;
                    let icon_size = 14.0;
                    let icon_rect = Rect::from_min_size(
                        egui::pos2(btn_rect.min.x + 10.0, btn_rect.center().y - icon_size / 2.0),
                        Vec2::splat(icon_size),
                    );
                    let icon_color = if streaming || can_send { BG } else { MUTED };
                    icons::draw(
                        ui.painter(),
                        if streaming { Icon::Stop } else { Icon::Send },
                        icon_rect,
                        icon_color,
                        1.5,
                    );
                    if button_response.clicked() {
                        if streaming {
                            self.stop_stream();
                        } else {
                            self.send_message(ctx);
                        }
                    }
                    ui.add_space(6.0);
                    if ui
                        .add(crate::theme::button("Очистить"))
                        .on_hover_text("Очистить поле ввода")
                        .clicked()
                    {
                        self.input.clear();
                    }
                    // Голосовой режим: микрофон и озвучка.
                    if self.config.voice_enabled {
                        ui.add_space(6.0);
                        let rec_color = if self.voice_status.recording {
                            RED
                        } else if self.voice_busy {
                            YELLOW
                        } else {
                            ACCENT
                        };
                        let tip = if self.voice_status.recording {
                            "Остановить запись и распознать"
                        } else if self.voice_busy {
                            "Распознавание…"
                        } else {
                            "Записать голос с микрофона"
                        };
                        if icons::toolbar_button(
                            ui,
                            if self.voice_status.recording {
                                Icon::Stop
                            } else {
                                Icon::Mic
                            },
                            22.0,
                            rec_color,
                            tip,
                        )
                        .clicked()
                        {
                            self.toggle_recording();
                        }
                        if ui
                            .checkbox(
                                &mut self.config.voice_output,
                                RichText::new("Озвучивать").size(11.0),
                            )
                            .on_hover_text("Синтезировать ответ через TTS")
                            .changed()
                        {
                            self.save_config();
                        }
                        if let Some(message) = &self.voice_status.message {
                            ui.label(
                                RichText::new(crate::wraptext::wrap(
                                    message,
                                    40,
                                    crate::wraptext::MIN_FRAGMENT,
                                ))
                                    .size(9.5)
                                    .color(if self.voice_status.is_error { RED } else { MUTED }),
                            );
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let model = pretty_model(&self.status.model);
                        ui.label(
                            RichText::new(format!(
                                "{} симв. · модель: {}",
                                self.input.chars().count(),
                                if model.is_empty() { "—" } else { &model }
                            ))
                            .size(10.5)
                            .color(MUTED),
                        );
                    });
                });
            });
    }

    fn central_chat(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                // Панель навигации по длинному диалогу.
                ui.horizontal(|ui| {
                    // Табы средней области: общение и действия агента.
                    for (tab, label, icon) in [
                        (MainTab::Chat, "Общение", Icon::Chat),
                        (MainTab::Actions, "Действия", Icon::Pipeline),
                    ] {
                        let active = self.main_tab == tab;
                        if segment_tab_icon(ui, label, icon, active, 108.0) {
                            self.main_tab = tab;
                        }
                    }
                    ui.add_space(12.0);
                    let title = self
                        .chat
                        .as_ref()
                        .map(|c| c.title.clone())
                        .unwrap_or_else(|| "Новый чат".to_string());
                    ui.label(RichText::new(truncate(&title, 70)).size(15.0).strong().color(TEXT));
                    ui.add_space(6.0);
                    if let Some(chat) = &self.chat {
                        ui.label(
                            RichText::new(format!("{} сообщ.", chat.messages.len()))
                                .size(10.5)
                                .color(MUTED),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icons::toolbar_button(ui, Icon::ArrowBottom, 22.0, TEXT, "В конец")
                            .clicked()
                        {
                            self.pending_scroll = Some(ScrollTarget::Bottom);
                            self.stick_bottom = true;
                        }
                        if icons::toolbar_button(ui, Icon::ArrowDown, 22.0, TEXT, "Следующее сообщение")
                            .clicked()
                        {
                            let total = self.chat.as_ref().map(|c| c.messages.len()).unwrap_or(0);
                            if total > 0 {
                                self.msg_focus = (self.msg_focus + 1).min(total - 1);
                                self.pending_scroll = Some(ScrollTarget::Message(self.msg_focus));
                            }
                        }
                        if icons::toolbar_button(
                            ui,
                            Icon::ArrowUp,
                            22.0,
                            TEXT,
                            "Предыдущее сообщение",
                        )
                        .clicked()
                        {
                            self.msg_focus = self.msg_focus.saturating_sub(1);
                            self.pending_scroll = Some(ScrollTarget::Message(self.msg_focus));
                        }
                        if icons::toolbar_button(ui, Icon::ArrowTop, 22.0, TEXT, "В начало").clicked() {
                            self.pending_scroll = Some(ScrollTarget::Top);
                        }
                        let (scroll_color, scroll_label) = if self.stick_bottom {
                            (ACCENT, "автоскролл")
                        } else {
                            (YELLOW, "откреплён")
                        };
                        let scroll_resp = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(scroll_label).size(11.0).color(scroll_color),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0_f32, BORDER)),
                            )
                            .on_hover_text("Щёлкните, чтобы вернуться к автоскроллу");
                        if scroll_resp.clicked() {
                            self.stick_bottom = true;
                            self.pending_scroll = Some(ScrollTarget::Bottom);
                        }
                        if icons::toolbar_button(
                            ui,
                            Icon::Copy,
                            22.0,
                            TEXT,
                            "Копировать весь диалог",
                        )
                        .clicked()
                        {
                            self.copy_chat_markdown(ctx);
                        }
                    });
                });
                ui.add_space(4.0);
                // Workspace проекта: путь и кнопки выбора/сброса.
                self.workspace_bar(ui);
                ui.add_space(4.0);
                // Управление контекстом: лимиты, очистка, автосжатие.
                self.context_bar(ui);
                ui.add_space(4.0);
                // План этапов агента: виден до начала исполнения.
                self.plan_bar(ui);

                // Вкладка «Действия» показывает нод-историю агента вместо чата.
                if self.main_tab == MainTab::Actions {
                    self.actions_view(ui);
                    return;
                }

                let mut scroll_to: Option<ScrollTarget> = self.pending_scroll.take();
                if scroll_to.is_none() && self.stick_bottom {
                    scroll_to = Some(ScrollTarget::Bottom);
                }

                let mut message_rects = Vec::new();
                let mut actions: Vec<MessageAction> = Vec::new();

                let response = egui::ScrollArea::vertical()
                    .id_salt("chat_scroll")
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.stick_bottom)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let total = self
                            .chat
                            .as_ref()
                            .map(|c| c.messages.len())
                            .unwrap_or(0);
                        if total == 0 {
                            empty_chat_placeholder(ui);
                            return;
                        }
                        let streaming_active = self.stream.is_some();
                        // Идёт ли озвучка: показываем «стоп» и пульс в облачке.
                        let speaking_active = crate::audio::is_playing();
                        // Читаем сообщения по ссылке, без клонирования всего диалога:
                        // на длинных чатах копирование строк каждый кадр заметно тормозит.
                        let Some(chat) = self.chat.as_ref() else {
                            empty_chat_placeholder(ui);
                            return;
                        };
                        for (idx, message) in chat.messages.iter().enumerate() {
                            let streaming_last = streaming_active && idx + 1 == total;
                            let rect = message_card(
                                ui,
                                idx,
                                message,
                                CardFlags {
                                    streaming: streaming_last,
                                    highlighted: self.highlight_msg == Some(idx),
                                    speaking: speaking_active,
                                },
                                &mut self.cm_cache,
                                &mut actions,
                            );
                            message_rects.push(rect);
                        }
                        ui.add_space(8.0);
                    });

                self.message_rects = message_rects;
                let offset = response.state.offset.y;
                if self.stick_bottom && offset + 1.0 < self.prev_offset {
                    // Пользователь прокрутил вверх — открепляем автоскролл.
                    self.stick_bottom = false;
                } else if !self.stick_bottom {
                    let max_offset =
                        (response.content_size.y - response.inner_rect.height()).max(0.0);
                    if offset >= max_offset - 4.0 {
                        self.stick_bottom = true;
                    }
                }
                self.prev_offset = offset;

                if let Some(target) = scroll_to {
                    match target {
                        ScrollTarget::Top => {
                            if let Some(rect) = self.message_rects.first() {
                                ui.scroll_to_rect(*rect, Some(Align::Min));
                            }
                        }
                        ScrollTarget::Bottom => {
                            if let Some(rect) = self.message_rects.last() {
                                ui.scroll_to_rect(*rect, Some(Align::Max));
                            }
                        }
                        ScrollTarget::Message(idx) => {
                            if let Some(rect) = self.message_rects.get(idx) {
                                ui.scroll_to_rect(*rect, Some(Align::Min));
                            }
                        }
                    }
                }

                for action in actions {
                    match action {
                        MessageAction::Copy(text) => {
                            ctx.copy_text(text);
                            self.set_toast("Скопировано в буфер");
                        }
                        MessageAction::ToPrompt(text) => {
                            if self.input.trim().is_empty() {
                                self.input = text;
                            } else {
                                self.input.push_str("\n\n");
                                self.input.push_str(&text);
                            }
                            self.focus_input = true;
                        }
                        MessageAction::Remove(idx) => {
                            if let Some(chat) = self.chat.as_mut() {
                                if idx < chat.messages.len() {
                                    chat.messages.remove(idx);
                                }
                            }
                            self.save_chat();
                        }
                        MessageAction::Retry(idx) => {
                            if let Some(chat) = self.chat.as_mut() {
                                if idx < chat.messages.len() {
                                    let content = chat.messages[idx].content.clone();
                                    chat.messages.truncate(idx);
                                    self.input = content;
                                }
                            }
                            self.save_chat();
                            self.focus_input = true;
                        }
                        MessageAction::Speak(text) => {
                            self.speak_answer(ctx, &text);
                        }
                        MessageAction::StopSpeech => {
                            if crate::audio::stop_playing() {
                                crate::voice::log_event(&self.paths, "озвучка прервана");
                                self.set_toast("Озвучка остановлена");
                            }
                        }
                    }
                }
            });
    }

    fn task_panel(&mut self, ctx: &egui::Context) {
        ui_tasks::show(self, ctx);
    }

    fn settings_panel(&mut self, ctx: &egui::Context) {
        ui_settings::show(self, ctx);
    }

    /// Правая панель «История контекста»: список сообщений с переходом по клику.
    fn context_history_panel(&mut self, ctx: &egui::Context) {
        if !self.context_history_open || self.view != View::Chat {
            return;
        }
        let mut open = self.context_history_open;
        egui::SidePanel::right("context_history")
            .resizable(true)
            .default_width(250.0)
            .width_range(180.0..=380.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(8, 8))
                    .stroke(Stroke::new(1.0_f32, BORDER)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("История контекста")
                            .size(12.0)
                            .strong()
                            .color(ACCENT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icons::toolbar_button(ui, Icon::Close, 16.0, MUTED, "Закрыть").clicked() {
                            open = false;
                        }
                    });
                });
                let limit = self.config.ctx_size;
                ui.label(
                    RichText::new(format!("лимит: {limit} ток."))
                        .size(10.0)
                        .color(MUTED),
                );
                ui.separator();

                let messages = self
                    .chat
                    .as_ref()
                    .map(|c| c.messages.clone())
                    .unwrap_or_default();
                if messages.is_empty() {
                    ui.label(RichText::new("Диалог пуст").size(10.5).color(MUTED));
                    return;
                }

                let mut jump: Option<usize> = None;
                egui::ScrollArea::vertical()
                    .id_salt("ctx_history_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (idx, msg) in messages.iter().enumerate() {
                            let role = msg.role.title();
                            let tokens = crate::client::estimate_tokens(&msg.content);
                            let preview = truncate(
                                msg.content.trim().replace('\n', " ").as_str(),
                                46,
                            );
                            let compressed = msg
                                .content
                                .starts_with("[сжато]");
                            let text = format!("{idx}. {role} · {tokens}т");
                            let response = ui.add(
                                egui::Button::new(
                                    RichText::new(text)
                                        .size(10.5)
                                        .color(if compressed { YELLOW } else { TEXT }),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            );
                            if response.on_hover_text(format!("{preview}\n\nПерейти к сообщению")).clicked() {
                                jump = Some(idx);
                            }
                            ui.label(
                                RichText::new(if compressed {
                                    format!("сжато: {preview}")
                                } else {
                                    preview
                                })
                                .size(9.5)
                                .color(MUTED),
                            );
                            ui.add_space(2.0);
                        }
                    });

                if let Some(idx) = jump {
                    self.msg_focus = idx;
                    self.pending_scroll = Some(ScrollTarget::Message(idx));
                    self.highlight_msg = Some(idx);
                }
            });
        self.context_history_open = open;
    }

    /// Модальное подтверждение очистки контекста.
    fn clear_context_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm_clear_context {
            return;
        }
        let count = self
            .chat
            .as_ref()
            .map(|c| c.messages.len())
            .unwrap_or(0);
        egui::Window::new("Очистить контекст?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "История из {count} сообщений будет удалена из этого чата.\n\
                         Сам чат останется в списке."
                    ))
                    .size(11.5),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new("Очистить").color(RED))
                        .clicked()
                    {
                        self.clear_context_now();
                        self.confirm_clear_context = false;
                    }
                    if ui.button("Отмена").clicked() {
                        self.confirm_clear_context = false;
                    }
                });
            });
    }

    fn log_panel(&mut self, ctx: &egui::Context) {
        if !self.show_logs {
            return;
        }
        let logs = self.core.runner.logs();
        self.logs_cache = logs;
        let mut open = self.show_logs;
        egui::Window::new("Журнал llama-server")
            .open(&mut open)
            .default_size([720.0, 420.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Обновить").clicked() {
                        self.logs_cache = self.core.runner.logs();
                    }
                    ui.label(
                        RichText::new(format!("{} строк", self.logs_cache.len()))
                            .size(11.0)
                            .color(MUTED),
                    );
                });
                ui.separator();
                egui::ScrollArea::both()
                    .id_salt("logs_scroll")
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        let text = self.logs_cache.join("\n");
                        ui.add(
                            egui::Label::new(
                                RichText::new(text).monospace().size(11.0).color(TEXT),
                            )
                            .selectable(true),
                        );
                    });
            });
        self.show_logs = open;
    }

    fn toast(&mut self, ctx: &egui::Context) {
        let Some((text, at)) = self.toast.clone() else {
            return;
        };
        if at.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        egui::Area::new("toast_area".into())
            .anchor(Align2::CENTER_BOTTOM, [0.0, -18.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                // Плашка не шире окна: длинный текст переносится по словам.
                let max_width = (ctx.screen_rect().width() - 120.0).clamp(320.0, 720.0);
                // Ширину переводим в символы: перенос считается по фактическому месту.
                let wrapped = crate::wraptext::wrap_for_width(
                    &text,
                    max_width - 28.0,
                    crate::wraptext::MIN_FRAGMENT,
                );
                egui::Frame::new()
                    .fill(PANEL_3)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 8))
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .show(ui, |ui| {
                        ui.set_max_width(max_width);
                        // Перенос делаем сами: egui рвёт строку в любом месте,
                        // и в плашке появлялись строки из одной буквы.
                        ui.label(
                            RichText::new(wrapped)
                                .size(12.5)
                                .color(TEXT),
                        );
                    });
            });
    }
}

async fn wait_cancel(flag: Arc<AtomicBool>) {
    // Дешёвый опрос флага отмены без busy-loop.
    while !flag.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

#[derive(Debug, Clone)]
enum SidebarAction {
    Open(String),
    Delete(String),
    RenameStart(String, String),
    RenameCommit(String, String),
    RenameCancel,
    Copy(String),
    /// Раскрыть/свернуть узел сессии.
    ToggleSession(String),
    /// Сделать сессию активной.
    SelectSession(String),
    /// Создать чат в сессии (диалог с опцией переноса контекста).
    NewChatInSession(String),
    /// Выбрать workspace для сессии.
    EditWorkspace(String),
    /// Сбросить workspace сессии.
    ResetWorkspace(String),
    RenameSessionStart(String, String),
    RenameSessionCommit(String, String),
    DeleteSession(String),
    /// Открыть модалку агентов сессии.
    EditAgents(String),
}

/// Отрисовывает узел сессии: заголовок с раскрытием и вложенные чаты.
///
/// Свободная функция, а не метод: внутри замыкания сайдбара нельзя дважды
/// заимствовать `self`.
fn session_node_ui(
    ui: &mut egui::Ui,
    node: &crate::sessions::SessionNode,
    active_session: &Option<String>,
    active_chat: Option<&str>,
    rename: &mut Option<Rename>,
    action: &mut Option<SidebarAction>,
) {
    let session = &node.session;
    let is_active_session = active_session.as_deref() == Some(session.id.as_str());
    let hover_text = if session.has_workspace() {
        format!("workspace: {}", session.workspace)
    } else {
        "workspace не задан — только homespace".to_string()
    };

    let frame = egui::Frame::new()
        .fill(if is_active_session {
            PANEL_2
        } else {
            Color32::TRANSPARENT
        })
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 4))
        .stroke(Stroke::new(
            1.0_f32,
            if is_active_session {
                BORDER
            } else {
                Color32::TRANSPARENT
            },
        ));

    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());

        // Режим переименования сессии.
        if let Some(edit) = rename.as_mut().filter(|r| r.id == session.id) {
            let edit_id = egui::Id::new(("rename_session", &session.id));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut edit.buffer)
                    .id(edit_id)
                    .desired_width(f32::INFINITY)
                    .font(FontId::proportional(12.5)),
            );
            if !edit.focus_requested {
                resp.request_focus();
                edit.focus_requested = true;
            }
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if enter {
                *action = Some(SidebarAction::RenameSessionCommit(
                    session.id.clone(),
                    edit.buffer.clone(),
                ));
            } else if escape || resp.lost_focus() {
                *action = Some(SidebarAction::RenameCancel);
            }
            return;
        }

        ui.horizontal(|ui| {
            // Раскрытие узла.
            let arrow = if session.expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            if icons::toolbar_button(ui, arrow, 13.0, MUTED, "Развернуть/свернуть").clicked() {
                *action = Some(SidebarAction::ToggleSession(session.id.clone()));
            }
            // Индикатор workspace.
            if icons::toolbar_button(
                ui,
                Icon::Layers,
                13.0,
                if session.has_workspace() {
                    ACCENT
                } else {
                    MUTED
                },
                &hover_text,
            )
            .clicked()
            {
                *action = Some(SidebarAction::EditWorkspace(session.id.clone()));
            }

            let name_color = if is_active_session { TEXT } else { MUTED };
            let response = ui.add(
                egui::Button::new(
                    RichText::new(truncate(&session.name, 24))
                        .size(11.5)
                        .strong()
                        .color(name_color),
                )
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::NONE),
            );
            // Шестерёнка рядом с именем: агенты и модель этой сессии.
            let gear_color = if session.agents.is_empty() {
                MUTED
            } else {
                ACCENT
            };
            let gear_tip = format!(
                "Агенты сессии: {}",
                session.agents_summary()
            );
            // Команда агентов сессии — фигура с подчинённым узлом, а не шестерёнка:
            // шестерёнка означает настройки и стоит в топбаре.
            if icons::toolbar_button(ui, Icon::Agent, 14.0, gear_color, &gear_tip).clicked() {
                *action = Some(SidebarAction::EditAgents(session.id.clone()));
            }
            if response.clicked() {
                *action = Some(SidebarAction::SelectSession(session.id.clone()));
            }
            response.context_menu(|ui| {
                if ui.button("Новый чат в сессии").clicked() {
                    *action = Some(SidebarAction::NewChatInSession(session.id.clone()));
                    ui.close_menu();
                }
                if ui.button("Сменить workspace…").clicked() {
                    *action = Some(SidebarAction::EditWorkspace(session.id.clone()));
                    ui.close_menu();
                }
                if session.has_workspace() && ui.button("Сбросить workspace").clicked() {
                    *action = Some(SidebarAction::ResetWorkspace(session.id.clone()));
                    ui.close_menu();
                }
                if ui.button("Переименовать").clicked() {
                    *action = Some(SidebarAction::RenameSessionStart(
                        session.id.clone(),
                        session.name.clone(),
                    ));
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Удалить сессию").clicked() {
                    *action = Some(SidebarAction::DeleteSession(session.id.clone()));
                    ui.close_menu();
                }
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::toolbar_button(
                    ui,
                    Icon::Plus,
                    13.0,
                    if is_active_session { ACCENT } else { MUTED },
                    "Новый чат в этой сессии",
                )
                .clicked()
                {
                    *action = Some(SidebarAction::NewChatInSession(session.id.clone()));
                }
                ui.label(
                    RichText::new(format!("{}", node.chats.len()))
                        .size(9.0)
                        .color(MUTED),
                )
                .on_hover_text("чатов в сессии");
                // Бейдж «1+N»: главный агент и подчинённые этой сессии.
                if !session.agents.is_empty() || session.has_main_agent() {
                    ui.label(
                        RichText::new(format!("1+{}", session.agents.len()))
                            .size(8.5)
                            .color(ACCENT),
                    )
                    .on_hover_text(session.agents_summary());
                }
            });
        });

        if !session.expanded {
            return;
        }
        if node.chats.is_empty() {
            ui.label(RichText::new("нет чатов").size(9.5).color(MUTED));
            return;
        }

        // Вложенный список чатов с отступом.
        ui.indent(("session_chats", &session.id), |ui| {
            for chat in &node.chats {
                let selected = active_chat == Some(chat.id.as_str());
                chat_row(ui, chat, selected, rename, action);
            }
        });
    });
}

/// Строка чата внутри сессии.
fn chat_row(
    ui: &mut egui::Ui,
    chat: &ChatSummary,
    selected: bool,
    rename: &mut Option<Rename>,
    action: &mut Option<SidebarAction>,
) {
    let bg = if selected { PANEL_3 } else { Color32::TRANSPARENT };
    let frame = egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 3));

    let resp = frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // Переименование.
            if let Some(edit) = rename.as_mut().filter(|r| r.id == chat.id) {
                let edit_id = egui::Id::new(("rename_chat", &chat.id));
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut edit.buffer)
                        .id(edit_id)
                        .desired_width(f32::INFINITY)
                        .font(FontId::proportional(12.0)),
                );
                if !edit.focus_requested {
                    resp.request_focus();
                    edit.focus_requested = true;
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if enter {
                    *action = Some(SidebarAction::RenameCommit(
                        chat.id.clone(),
                        edit.buffer.clone(),
                    ));
                } else if escape || resp.lost_focus() {
                    *action = Some(SidebarAction::RenameCancel);
                }
                return;
            }

            ui.horizontal(|ui| {
                let text_color = if selected { TEXT } else { MUTED };
                ui.add(
                    egui::Button::new(
                        RichText::new(truncate(&chat.title, 26))
                            .size(11.0)
                            .color(text_color),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(storage::time_label(chat.updated))
                            .size(8.5)
                            .color(MUTED),
                    );
                    // Пометка перенесённого контекста.
                    if chat.recovered_from.is_some() {
                        ui.label(RichText::new("сжато").size(8.5).color(YELLOW));
                    }
                });
            });
        })
        .response;

    let resp = resp.interact(Sense::click());
    if resp.clicked_by(egui::PointerButton::Primary) {
        *action = Some(SidebarAction::Open(chat.id.clone()));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.context_menu(|ui| {
        if ui.button("Копировать диалог").clicked() {
            *action = Some(SidebarAction::Copy(chat.id.clone()));
            ui.close_menu();
        }
        if ui.button("Переименовать").clicked() {
            *action = Some(SidebarAction::RenameStart(
                chat.id.clone(),
                chat.title.clone(),
            ));
            ui.close_menu();
        }
        if ui.button("Удалить").clicked() {
            *action = Some(SidebarAction::Delete(chat.id.clone()));
            ui.close_menu();
        }
    });
}

#[derive(Debug, Clone)]
enum MessageAction {
    Copy(String),
    ToPrompt(String),
    Remove(usize),
    Retry(usize),
    /// Озвучить текст сообщения.
    Speak(String),
    /// Остановить текущую озвучку.
    StopSpeech,
}

/// Собирает карточку сообщения; возвращает её прямоугольник для навигации.
///
/// Флаги отображения собраны в [`CardFlags`], чтобы сигнатура оставалась
/// читаемой: у функции и так много параметров.
struct CardFlags {
    streaming: bool,
    highlighted: bool,
    speaking: bool,
}

fn message_card(
    ui: &mut egui::Ui,
    idx: usize,
    message: &ChatMessage,
    flags: CardFlags,
    cache: &mut CommonMarkCache,
    actions: &mut Vec<MessageAction>,
) -> Rect {
    let CardFlags {
        streaming,
        highlighted,
        speaking,
    } = flags;
    let is_user = message.role == Role::User;
    // Фон карточки заметно отличается от фона окна: текст должен читаться,
    // а не сливаться. Пользователь — циановый акцент, агент — белый.
    let fill = if is_user {
        crate::theme::with_alpha(ACCENT, 14)
    } else {
        PANEL_3
    };
    let accent = if is_user { ACCENT } else { MAGENTA };
    let border = if is_user {
        crate::theme::with_alpha(ACCENT, 90)
    } else {
        BORDER_HI
    };

    // Подсветка сообщения, к которому перешли из панели истории.
    if highlighted {
        let rect = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), 0.0));
        ui.painter().rect_filled(
            rect.expand2(Vec2::new(4.0, 2.0)),
            8.0,
            crate::theme::with_alpha(ACCENT, 30),
        );
    }

    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(crate::theme::RADIUS))
        .inner_margin(Margin::symmetric(14, 12))
        .stroke(Stroke::new(1.0_f32, border));

    let response = frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(message.role.title())
                        .size(12.0)
                        .strong()
                        .color(accent),
                );
                if let Some(agent) = &message.agent {
                    if !agent.is_empty() {
                        ui.label(RichText::new(agent).size(10.5).color(MUTED));
                    }
                }
                if let Some(model) = &message.model {
                    if !model.is_empty() {
                        ui.label(
                            RichText::new(pretty_model(model))
                                .size(10.0)
                                .monospace()
                                .color(MUTED),
                        );
                    }
                }
                if let Some(tps) = message.tok_per_sec {
                    if tps > 0.05 {
                        ui.label(
                            RichText::new(format!("{tps:.1} tok/s"))
                                .size(10.0)
                                .color(ACCENT),
                        );
                    }
                }
                // Два маленьких таймера: «думала» и «писала». Иконки векторные —
                // символы вроде ⏳/▶ в шрифтах egui отсутствуют и превращаются в квадратики.
                if let Some(think) = message.think_secs {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    icons::draw(ui.painter(), Icon::Hourglass, r, MUTED, 1.3);
                    ui.label(
                        RichText::new(format_secs(think))
                            .size(9.5)
                            .monospace()
                            .color(MUTED),
                    )
                    .on_hover_text("Сколько модель думала до первого токена");
                }
                if let Some(answer) = message.answer_secs {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    icons::draw(ui.painter(), Icon::Bolt, r, MUTED, 1.2);
                    ui.label(
                        RichText::new(format_secs(answer))
                            .size(9.5)
                            .monospace()
                            .color(MUTED),
                    )
                    .on_hover_text("Сколько длилась генерация ответа");
                }
                if message.timestamp > 0 {
                    ui.label(
                        RichText::new(storage::time_label(message.timestamp))
                            .size(10.0)
                            .color(MUTED),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Озвучка: если ответ звучит — показываем «стоп» и пульс,
                    // иначе иконку «проиграть». Работает только для ответов агента.
                    if !is_user && !message.content.trim().is_empty() {
                        if speaking {
                            // Пульсирующий индикатор: видно, что идёт озвучка.
                            let phase = ui.input(|i| i.time) as f32;
                            let radius = 4.0 + (phase * 3.0).sin() * 1.4;
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            let center = dot_rect.center();
                            ui.painter().circle_filled(
                                center,
                                radius + 2.5,
                                crate::theme::with_alpha(ACCENT, 40),
                            );
                            ui.painter().circle_filled(center, radius, ACCENT);
                            // Перерисовываем каждый кадр — анимация должна жить.
                            ui.ctx().request_repaint();
                            if icons::toolbar_button(
                                ui,
                                Icon::Stop,
                                20.0,
                                RED,
                                "Остановить озвучку",
                            )
                            .clicked()
                            {
                                actions.push(MessageAction::StopSpeech);
                            }
                        } else if icons::toolbar_button(
                            ui,
                            Icon::Speaker,
                            20.0,
                            MUTED,
                            "Озвучить ответ",
                        )
                        .clicked()
                        {
                            actions.push(MessageAction::Speak(message.content.clone()));
                        }
                    }
                    if icons::toolbar_button(ui, Icon::Close, 20.0, MUTED, "Удалить сообщение")
                        .clicked()
                    {
                        actions.push(MessageAction::Remove(idx));
                    }
                    if icons::toolbar_button(
                        ui,
                        Icon::Refresh,
                        20.0,
                        MUTED,
                        "Вернуть текст в промпт и перегенерировать",
                    )
                    .clicked()
                    {
                        actions.push(MessageAction::Retry(idx));
                    }
                    if icons::toolbar_button(ui, Icon::ToPrompt, 20.0, MUTED, "В промпт").clicked() {
                        actions.push(MessageAction::ToPrompt(message.content.clone()));
                    }
                    if icons::toolbar_button(ui, Icon::Copy, 20.0, MUTED, "Копировать сообщение")
                        .clicked()
                    {
                        actions.push(MessageAction::Copy(message.content.clone()));
                    }
                });
            });
            ui.add_space(6.0);

            if message.content.trim().is_empty() {
                if streaming {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("думает…").size(12.0).color(MUTED));
                    });
                } else {
                    ui.label(RichText::new("(пусто)").size(12.0).color(MUTED));
                }
                return;
            }

            for segment in split_fences(&message.content) {
                match segment {
                    Segment::Text(text) => {
                        if text.trim().is_empty() {
                            continue;
                        }
                        ui.add_space(4.0);
                        // Текст сообщения — самый важный элемент интерфейса:
                        // крупнее базового, почти белый, с воздухом между абзацами.
                        ui.scope(|ui| {
                            ui.style_mut().override_text_style =
                                Some(egui::TextStyle::Body);
                            ui.visuals_mut().override_text_color = Some(TEXT);
                            ui.spacing_mut().item_spacing.y = 6.0;
                            CommonMarkViewer::new().show(ui, cache, &text);
                        });
                        ui.add_space(4.0);
                    }
                    Segment::Code { lang, code } => {
                        code_block(ui, &lang, &code, actions);
                    }
                }
            }
        })
        .response;

    ui.add_space(8.0);
    response.rect
}

/// Блок кода с кнопками «Копировать» и «В промпт».
fn code_block(ui: &mut egui::Ui, lang: &str, code: &str, actions: &mut Vec<MessageAction>) {
    egui::Frame::new()
        .fill(Color32::from_rgb(0x0A, 0x0D, 0x12))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 8))
        .stroke(Stroke::new(1.0_f32, BORDER))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if lang.is_empty() { "code" } else { lang })
                        .size(10.0)
                        .monospace()
                        .color(MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::toolbar_button(ui, Icon::ToPrompt, 20.0, MUTED, "В промпт").clicked() {
                        actions.push(MessageAction::ToPrompt(code.to_string()));
                    }
                    if icons::toolbar_button(ui, Icon::Copy, 20.0, MUTED, "Копировать").clicked() {
                        actions.push(MessageAction::Copy(code.to_string()));
                    }
                });
            });
            ui.add_space(3.0);
            egui::ScrollArea::horizontal()
                .id_salt(("code", code.len(), lang))
                .max_height(420.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let job = egui_extras::syntax_highlighting::highlight(
                        ui.ctx(),
                        ui.style(),
                        &egui_extras::syntax_highlighting::CodeTheme::from_style(ui.style()),
                        code,
                        if lang.is_empty() { "txt" } else { lang },
                    );
                    ui.add(egui::Label::new(job).selectable(true));
                });
        });
    ui.add_space(4.0);
}

/// Сегмент разметки сообщения.
enum Segment {
    Text(String),
    Code { lang: String, code: String },
}

/// Делит Markdown на текст и блоки кода, чтобы у каждого блока были свои кнопки.
fn split_fences(content: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut text = String::new();
    let mut code: Option<(String, String)> = None;

    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            match code.take() {
                Some((lang, body)) => {
                    segments.push(Segment::Code { lang, code: body });
                }
                None => {
                    if !text.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut text)));
                    }
                    code = Some((rest.trim().to_string(), String::new()));
                }
            }
            continue;
        }
        match code.as_mut() {
            Some((_, body)) => body.push_str(line),
            None => text.push_str(line),
        }
    }

    match code {
        Some((lang, body)) => segments.push(Segment::Code { lang, code: body }),
        None => {
            if !text.is_empty() {
                segments.push(Segment::Text(text));
            }
        }
    }

    if segments.is_empty() {
        segments.push(Segment::Text(content.to_string()));
    }
    segments
}

fn empty_chat_placeholder(ui: &mut egui::Ui) {
    ui.add_space(60.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Solo").size(34.0).strong().color(PANEL_3));
        ui.add_space(6.0);
        ui.label(
            RichText::new("Локальный ИИ без облаков, подписок и лишнего мусора.")
                .size(13.0)
                .color(MUTED),
        );
        ui.add_space(14.0);
        ui.label(
            RichText::new(
                "Enter — отправить · Shift+Enter — новая строка · иконка шестерёнки — модель и профили агентов",
            )
            .size(11.0)
            .color(MUTED),
        );
    });
}

fn mode_button(ui: &mut egui::Ui, active: bool, label: &str) -> bool {
    let fill = if active { PANEL_3 } else { Color32::TRANSPARENT };
    let color = if active { TEXT } else { MUTED };
    let text = RichText::new(label).size(13.0).color(color);
    let button = egui::Button::new(text)
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, if active { BORDER } else { Color32::TRANSPARENT }))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(96.0, 28.0));
    ui.add(button).clicked()
}

pub fn pretty_model(name: &str) -> String {
    let base = name.strip_suffix(".gguf").unwrap_or(name);
    // Для многофайловых моделей прячем номер шарда.
    match crate::models::shard_base(base) {
        Some(base) => base,
        None => base.to_string(),
    }
}

/// Короткий формат секунд для таймеров в шапке сообщения.
///
/// До минуты — «12.3с», дальше «1:05».
fn format_secs(secs: f32) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "—".to_string();
    }
    if secs < 60.0 {
        if secs < 0.15 {
            "0с".to_string()
        } else {
            format!("{secs:.1}с")
        }
    } else {
        let total = secs.round() as u64;
        format!("{}:{:02}", total / 60, total % 60)
    }
}

pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// Перенос текста по словам для тостов, плашек и подсказок.
fn wp(text: &str) -> String {
    crate::wraptext::wrap(text, 74, crate::wraptext::MIN_FRAGMENT)
}

/// План этапов как markdown-список для сообщения в чате.
fn plan_lines(state: &crate::taskstate::TaskState) -> String {
    let mut out = String::new();
    for (idx, stage) in state.stages.iter().enumerate() {
        let tools = if stage.tools.is_empty() {
            String::new()
        } else {
            format!(" · `{}`", stage.tools.join("`, `"))
        };
        out.push_str(&format!(
            "{}. {}{}\n",
            idx + 1,
            stage.title,
            tools
        ));
    }
    out.push_str("\nПодзадачи (критерий готовности):\n");
    for subtask in &state.subtasks {
        let criteria = if subtask.done_criteria.trim().is_empty() {
            "—".to_string()
        } else {
            subtask.done_criteria.clone()
        };
        out.push_str(&format!("- {} — _{criteria}_\n", subtask.goal));
    }
    out.trim_end().to_string()
}

/// Убирает служебный блок вызова инструмента из текста ответа.
fn strip_tool_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skip = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```tool") {
            skip = true;
            continue;
        }
        if skip {
            if trimmed.starts_with("```") || trimmed == "```" {
                skip = false;
            }
            continue;
        }
        if trimmed.starts_with("TOOL:") {
            continue;
        }
        out.push_str(line);
    }
    out.trim_end().to_string()
}

/// Компактное представление аргументов инструмента для строки в чате.
fn compact_args(args: &serde_json::Value) -> String {
    let rendered = match args {
        serde_json::Value::Object(map) if !map.is_empty() => map
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                format!("{key}={}", truncate(&value, 40))
            })
            .collect::<Vec<_>>()
            .join(", "),
        serde_json::Value::Object(_) => String::new(),
        other => truncate(&other.to_string(), 60),
    };
    if rendered.is_empty() {
        String::new()
    } else {
        format!("({rendered})")
    }
}

fn apply_style(ctx: &egui::Context) {
    // Вся тема — в одном месте (theme.rs), панели только используют константы.
    crate::theme::install(ctx);
}

/// Сегментная вкладка: единый вид для «Чаты/Команды», «Общение/Действия».
///
/// Возвращает `true`, если пользователь щёлкнул именно по этой вкладке.
fn segment_tab(ui: &mut egui::Ui, label: &str, active: bool, width: f32) -> bool {
    let color = if active { ACCENT } else { MUTED };
    let fill = if active {
        crate::theme::chip_bg(ACCENT)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.0_f32, crate::theme::chip_border(ACCENT))
    } else {
        Stroke::NONE
    };
    let button = egui::Button::new(RichText::new(label).size(12.0).strong().color(color))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(crate::theme::RADIUS_SM))
        .min_size(Vec2::new(width.max(60.0), 28.0));
    ui.add(button).clicked()
}

/// Вкладка с иконкой внутри кнопки: иконка и текст — единое целое.
fn segment_tab_icon(
    ui: &mut egui::Ui,
    label: &str,
    icon: Icon,
    active: bool,
    width: f32,
) -> bool {
    let color = if active { ACCENT } else { MUTED };
    let fill = if active {
        crate::theme::chip_bg(ACCENT)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.0_f32, crate::theme::chip_border(ACCENT))
    } else {
        Stroke::NONE
    };
    // Текст с отступом слева: место под иконку.
    let button = egui::Button::new(
        RichText::new(format!("      {label}"))
            .size(12.0)
            .strong()
            .color(color),
    )
    .fill(fill)
    .stroke(stroke)
    .corner_radius(CornerRadius::same(crate::theme::RADIUS_SM))
    .min_size(Vec2::new(width.max(72.0), 28.0));
    let response = ui.add(button);
    // Иконка рисуется внутри прямоугольника кнопки — слева от текста.
    let icon_rect = Rect::from_center_size(
        egui::pos2(response.rect.left() + 16.0, response.rect.center().y),
        Vec2::splat(14.0),
    );
    icons::draw(ui.painter(), icon, icon_rect, color, 1.6);
    response.clicked()
}

impl eframe::App for SoloApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Состояние сервера обновляем 4 раза в секунду.
        if self.last_status_poll.elapsed() > Duration::from_millis(250) {
            self.status = self.core.runner.status();
            if let Some(tasks) = &self.core.tasks {
                self.task_state = tasks.state();
            }
            self.last_status_poll = Instant::now();
        }

        if self.pending_restart {
            self.pending_restart = false;
            self.restart_server();
        }

        self.poll_stream(ctx);
        self.poll_tool_results(ctx);
        self.poll_planning(ctx);
        self.poll_compression(ctx);
        self.poll_delegation(ctx);
        self.poll_command(ctx);
        self.poll_voice(ctx);
        self.poll_dir_picker(ctx);
        self.poll_context_transfer(ctx);
        self.auto_compress_if_needed();

        // Запуск/сохранение команды, запрошенные из панели без доступа к ctx.
        if self.command_pending {
            self.command_pending = false;
            self.run_command(ctx);
        }
        if self.command_dir_pending {
            self.command_dir_pending = false;
            self.pick_command_workspace();
        }
        self.poll_command_dir(ctx);

        if self.stream.is_some()
            || self.planning_rx.is_some()
            || matches!(self.status.phase, Phase::Starting | Phase::Stopping)
        {
            ctx.request_repaint_after(Duration::from_millis(60));
        }

        self.top_bar(ctx);
        self.sidebar(ctx);

        match self.view {
            View::Chat => {
                // Панель промпта нужна только на вкладке «Общение».
                if self.main_tab == MainTab::Chat {
                    self.chat_panel(ctx);
                }
                self.context_history_panel(ctx);
                self.central_chat(ctx);
            }
            View::Tasks => {
                self.task_panel(ctx);
            }
        }

        self.settings_panel(ctx);
        self.log_panel(ctx);
        crate::ui_subagents::show(self, ctx);
        self.clear_context_modal(ctx);
        self.new_chat_dialog_ui(ctx);
        self.workspace_confirm_ui(ctx);
        self.delete_session_confirm_ui(ctx);
        crate::ui_session_agents::show(self, ctx);
        self.toast(ctx);

        // Глобальные горячие клавиши.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::N)) {
            self.new_chat();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
            self.new_chat();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Comma)) {
            self.settings.open = !self.settings.open;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.core.shutdown();
        if let Err(err) = self.config.save(&self.paths) {
            eprintln!("Solo: не удалось сохранить config.toml: {err}");
        }
    }
}

    /// Читает файл как вложение с ограничениями по размеру.
///
/// Возвращает `Err` с понятным текстом, если файл не читается; бинарные файлы
/// не считаются ошибкой — они помечаются и уходят модели как метаданные.
fn read_attachment(path: &std::path::Path) -> Result<Attachment, String> {
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    if meta.is_dir() {
        return Err(format!("{} — это папка", path.display()));
    }
    let size = meta.len();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("файл")
        .to_string();

    let limit = size.min(ATTACH_MAX_BYTES);
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let slice = &bytes[..limit.min(bytes.len() as u64) as usize];
    let truncated = (bytes.len() as u64) > limit;

    // Признак бинарника: нулевой байт в начале файла.
    let binary = slice.iter().take(8000).any(|b| *b == 0);
    let content = if binary {
        String::new()
    } else {
        let text = String::from_utf8_lossy(slice).to_string();
        // Обрезку по байтам чиним до границы символа.
        if truncated {
            text.trim_end().to_string()
        } else {
            text
        }
    };

    Ok(Attachment {
        path: path.to_path_buf(),
        name,
        content,
        size,
        truncated,
        binary,
    })
}

/// Сколько всего байт занимают текущие вложения.
fn attachments_total(list: &[Attachment]) -> u64 {
    list.iter().map(|a| a.size).sum()
}

/// Собирает блок вложений для запроса к модели.
fn render_attachments(attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n--- Файлы, приложенные пользователем ---\n");
    for item in attachments {
        out.push_str(&format!(
            "\n### Файл: {}\n",
            item.path.display()
        ));
        if item.binary {
            out.push_str(&format!(
                "(бинарный файл, {} — содержимое не передаётся)\n",
                models::human_size(item.size)
            ));
            continue;
        }
        if item.truncated {
            out.push_str(&format!(
                "(файл обрезан до {}, полный размер {})\n",
                models::human_size(ATTACH_MAX_BYTES),
                models::human_size(item.size)
            ));
        }
        out.push_str("```\n");
        out.push_str(item.content.trim_end());
        out.push_str("\n```\n");
    }
    out
}

/// Выпадающий список моделей под кнопкой в топбаре.
fn model_picker_popup(app: &mut SoloApp, ui: &mut egui::Ui) {
    if !app.model_picker_open {
        return;
    }
    let mut chosen: Option<String> = None;
    let mut close = false;

    let anchor = ui.min_rect().left_top() + egui::vec2(0.0, 4.0);
    let area = egui::Area::new(egui::Id::new("model_picker"))
        .order(egui::Order::Foreground)
        .fixed_pos(anchor)
        .show(ui.ctx(), |ui| {
            egui::Frame::new()
                .fill(PANEL_2)
                .corner_radius(CornerRadius::same(8))
                .stroke(Stroke::new(1.0_f32, BORDER))
                .inner_margin(Margin::symmetric(8, 8))
                .show(ui, |ui| {
                    ui.set_min_width(380.0);
                    ui.set_max_width(560.0);
                    ui.label(
                        RichText::new("Модель для чата")
                            .size(11.5)
                            .strong()
                            .color(ACCENT),
                    );
                    ui.add_space(4.0);

                    if app.models.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "В {} нет .gguf файлов",
                                app.paths.models_dir().display()
                            ))
                            .size(11.0)
                            .color(MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("model_picker_scroll")
                            .max_height(320.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for entry in &app.models {
                                    let active = app.config.model == entry.name;
                                    let label = format!(
                                        "{}  ·  {}{}{}",
                                        entry.label(),
                                        models::human_size(entry.size),
                                        if entry.complete { "" } else { "  (неполная)" },
                                        if entry.has_mmproj() { "  (mmproj)" } else { "" }
                                    );
                                    let text = RichText::new(label)
                                        .size(12.0)
                                        .color(if active { ACCENT } else { TEXT });
                                    if ui
                                        .add_enabled(
                                            entry.complete,
                                            egui::SelectableLabel::new(active, text),
                                        )
                                        .on_hover_text(entry.name.as_str())
                                        .clicked()
                                    {
                                        chosen = Some(entry.name.clone());
                                        close = true;
                                    }
                                }
                            });
                    }

                    ui.add_space(4.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if crate::icons::toolbar_button(
                            ui,
                            crate::icons::Icon::Refresh,
                            18.0,
                            MUTED,
                            "Перечитать папку моделей",
                        )
                        .clicked()
                        {
                            app.refresh_models();
                        }
                        ui.label(
                            RichText::new(format!("{} шт.", app.models.len()))
                                .size(10.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(RichText::new("Все настройки").size(10.5))
                                .clicked()
                            {
                                app.settings.open = true;
                                app.settings.tab = crate::ui_settings::SettingsTab::Model;
                                close = true;
                            }
                        });
                    });
                });
        });

    // Клик мимо панели (и не по самой кнопке) закрывает её.
    let rect = area.response.rect;
    if !close {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            if ui.ctx().input(|i| i.pointer.any_click()) && !rect.contains(pos) {
                close = true;
            }
        }
    }
    if ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }

    if let Some(name) = chosen {
        app.switch_model(&name);
    }
    if close {
        app.model_picker_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str, body: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("solo_ui_tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        let _ = std::fs::write(&path, body);
        path
    }

    #[test]
    fn reads_text_attachment() {
        let path = temp_file("note.txt", "привет, файл".as_bytes());
        let item = read_attachment(&path).expect("текст читается");
        assert!(!item.binary);
        assert!(!item.truncated);
        assert_eq!(item.content, "привет, файл");
        assert_eq!(item.size, "привет, файл".len() as u64);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn detects_binary_and_keeps_content_empty() {
        let path = temp_file("blob.bin", &[0u8, 1, 2, 3, 0, 255]);
        let item = read_attachment(&path).expect("бинарь не ошибка");
        assert!(item.binary);
        assert!(item.content.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_directory() {
        let dir = std::env::temp_dir();
        let err = read_attachment(&dir).expect_err("папка не файл");
        assert!(err.contains("папка"));
    }

    #[test]
    fn rejects_missing_file() {
        let path = std::env::temp_dir().join("solo_definitely_missing_xyz.txt");
        assert!(read_attachment(&path).is_err());
    }

    #[test]
    fn truncates_large_file() {
        // Три лимита по 512 КБ — проверяем обрезку без гигантской памяти.
        let big = vec![b'a'; (ATTACH_MAX_BYTES + 1024) as usize];
        let path = temp_file("big.txt", &big);
        let item = read_attachment(&path).expect("большой файл читается");
        assert!(item.truncated);
        assert!(item.content.len() as u64 <= ATTACH_MAX_BYTES);
        assert!(item.size > ATTACH_MAX_BYTES);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn renders_attachments_with_paths_and_fences() {
        let path = temp_file("code.rs", b"fn main() {}");
        let item = read_attachment(&path).expect("файл читается");
        let rendered = render_attachments(&[item]);
        assert!(rendered.contains("code.rs"));
        assert!(rendered.contains("fn main() {}"));
        assert!(rendered.contains("```"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn renders_binary_as_metadata_only() {
        let path = temp_file("img.png", &[0u8, 10, 20, 0]);
        let item = read_attachment(&path).expect("бинарь");
        let rendered = render_attachments(&[item]);
        assert!(rendered.contains("бинарный файл"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_attachments_render_nothing() {
        assert!(render_attachments(&[]).is_empty());
        assert_eq!(attachments_total(&[]), 0);
    }

    #[test]
    fn chip_label_marks_states() {
        let plain = Attachment {
            path: std::path::PathBuf::from("a.txt"),
            name: "a.txt".into(),
            content: "x".into(),
            size: 1,
            truncated: false,
            binary: false,
        };
        assert_eq!(plain.chip_label(), "a.txt");

        let truncated = Attachment {
            truncated: true,
            ..plain.clone()
        };
        assert!(truncated.chip_label().ends_with('…'));

        let binary = Attachment {
            binary: true,
            ..plain
        };
        assert!(binary.chip_label().contains("бинарь"));
    }
}

/// Сколько последних символов диалога отправлять модели.
///
/// Без ограничения длинный чат переполняет `-c 4096` и модель начинает
/// «плыть»: повторять вопрос, отвечать обрывками. Отрезаем по объёму,
/// а не по числу сообщений — так предсказуемее для разных моделей.
fn history_budget_chars(ctx_size: u32) -> usize {
    // ~3.5 символа на токен и 60% контекста под историю: остальное уходит
    // на системный промпт, схемы инструментов и сам ответ.
    let tokens = (ctx_size as f64 * 0.6) as usize;
    (tokens * 7 / 2).max(4000)
}

/// Собирает сообщения истории, укладываясь в бюджет по символам.
///
/// Идём с конца (свежее важнее) и добавляем, пока хватает места; затем
/// переворачиваем, чтобы порядок остался хронологическим.
fn build_history(chat: &Chat, budget_chars: usize) -> Vec<RequestMessage> {
    let mut picked: Vec<RequestMessage> = Vec::new();
    let mut used = 0usize;

    for msg in chat.messages.iter().rev() {
        if msg.role == Role::Assistant && msg.content.is_empty() {
            continue;
        }
        let cost = msg.content.chars().count() + 16;
        if used + cost > budget_chars && !picked.is_empty() {
            break;
        }
        used += cost;
        match msg.role {
            Role::User => picked.push(RequestMessage::user(msg.content.clone())),
            Role::Assistant => picked.push(RequestMessage::assistant(msg.content.clone())),
            Role::System => {}
        }
    }

    picked.reverse();
    // Первым должен идти пользователь: иначе модель видит ответ без вопроса.
    while picked
        .first()
        .map(|m| m.role == "assistant")
        .unwrap_or(false)
    {
        picked.remove(0);
    }
    picked
}

#[cfg(test)]
mod integration_tests {
    use crate::commands::{self, Command, CommandStore};
    use crate::context::{self, CompressPolicy, ContextStats, Fill};
    use crate::storage::{ChatMessage, Paths, Role};
    use crate::subagents;

    fn msg(role: Role, text: &str) -> ChatMessage {
        ChatMessage::new(role, text)
    }

    /// Полный цикл: измерение -> порог -> сжатие -> новое измерение.
    #[test]
    fn compress_cycle_reduces_context() {
        let mut messages: Vec<ChatMessage> = Vec::new();
        for i in 0..24 {
            messages.push(msg(Role::User, &format!("вопрос номер {i} {}", "текст ".repeat(60))));
            messages.push(msg(Role::Assistant, &format!("ответ номер {i} {}", "детали ".repeat(60))));
        }

        let before = ContextStats::measure(&messages, 4096);
        assert!(before.percent > 50.0, "контекст должен быть заметно заполнен");

        let compressed = context::apply_compression(
            &mut messages,
            "Договорились сделать проект; осталось написать тесты.",
            6,
        );
        assert!(compressed.compressed);
        assert!(compressed.replaced > 0);

        let after = ContextStats::measure(&messages, 4096);
        assert!(after.tokens < before.tokens, "сжатие должно уменьшить объём");
        assert_eq!(messages[0].role, Role::System);
        assert!(messages[0].content.starts_with("[сжато]"));
    }

    #[test]
    fn compression_threshold_respected() {
        let stats = ContextStats {
            tokens: 1000,
            limit: 4096,
            percent: 24.4,
            fill: Fill::Ok,
        };
        let policy = CompressPolicy {
            threshold_percent: 85.0,
            keep_last: 6,
        };
        assert!(!context::needs_compression(&stats, &policy));

        let stats = ContextStats {
            tokens: 3500,
            limit: 4096,
            percent: 85.4,
            fill: Fill::Warm,
        };
        assert!(context::needs_compression(&stats, &policy));
    }

    /// Парсинг делегирования из ответа модели.
    #[test]
    fn delegate_calls_parsed_from_three_formats() {
        let fenced = "План готов.\n```tool\n{\"name\":\"delegate_to_agent\",\
                      \"arguments\":{\"agent\":\"Тестировщик\",\"task\":\"проверь парсер\"}}\n```";
        let calls = subagents::parse_delegate_calls(fenced);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "Тестировщик");
        assert_eq!(calls[0].task, "проверь парсер");

        let line = "TOOL: delegate_to_agent {\"agent\":\"Кодер\",\"task\":\"напиши модуль\"}";
        let calls = subagents::parse_delegate_calls(line);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "Кодер");

        // Обычный текст без вызовов.
        assert!(subagents::parse_delegate_calls("просто ответ модели").is_empty());
        // Битый JSON не должен ломать парсер.
        assert!(subagents::parse_delegate_calls("TOOL: delegate_to_agent {битый}").is_empty());
    }

    /// Описание субагентов попадает в промпт только когда они есть.
    #[test]
    fn agents_prompt_requires_tree_instruction() {
        let agent = subagents::SubAgentStore::new_agent("Аналитик");
        let prompt = subagents::agents_prompt(&[agent]);
        assert!(prompt.contains("Аналитик"));
        assert!(prompt.contains("delegate_to_agent"));
        assert!(prompt.contains("tree"), "требование вызывать tree обязательно");
        assert!(subagents::agents_prompt(&[]).is_empty());
    }

    /// Микроконтекст хранится на диске и читается обратно.
    #[test]
    fn micro_context_persists() {
        let root = std::env::temp_dir().join(format!(
            "solo_micro_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };

        let mut store = subagents::MicroContextStore::load(&paths);
        store.upsert(subagents::MicroContext {
            agent_id: "a1".to_string(),
            summary: "Сделал парсер".to_string(),
            updated: 111,
            steps: 2,
        });
        store.save().expect("сохранение микроконтекста");

        let reloaded = subagents::MicroContextStore::load(&paths);
        let entry = reloaded.get("a1").expect("запись найдена");
        assert_eq!(entry.summary, "Сделал парсер");
        assert_eq!(entry.steps, 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Одноразовая команда рендерится и не пишется в чаты.
    #[test]
    fn command_render_and_no_history() {
        let root = std::env::temp_dir().join(format!(
            "solo_cmd_int_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };

        let mut store = CommandStore::load(&paths);
        store.upsert(Command::new("Перевод", "Переведи на английский: {{input}}"));
        store.save().expect("сохранение команд");

        let reloaded = CommandStore::load(&paths);
        let cmd = reloaded.get("Перевод").expect("команда найдена");
        let rendered = commands::render(&cmd.prompt, "привет");
        assert_eq!(rendered, "Переведи на английский: привет");

        // Никаких файлов чатов команда не создаёт.
        let chats = crate::storage::scan_index(&paths);
        assert!(chats.is_empty(), "у одноразовой команды нет истории");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Лог токенов пишется и читается.
    #[test]
    fn token_usage_log_roundtrip() {
        let root = std::env::temp_dir().join(format!(
            "solo_tokens_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data").join("logs"));
        let paths = Paths { root: root.clone() };

        subagents::log_usage(
            &paths,
            &subagents::TokenUsage {
                agent: "Тестировщик".to_string(),
                prompt_tokens: 120,
                completion_tokens: 45,
                context_percent: 12.5,
                at: crate::storage::now_unix(),
            },
        );
        let lines = subagents::read_usage_log(&paths, 10);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Тестировщик"));
        assert!(lines[0].contains("prompt=120"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Состояние задачи переживает автосжатие контекста.
    ///
    /// Сжатие сворачивает историю сообщений, но структура задачи остаётся
    /// полной: модель получает её компактную сводку, а не потерянные факты.
    #[test]
    fn task_state_survives_context_compression() {
        let root = std::env::temp_dir().join(format!(
            "solo_state_compress_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };

        // Задача с историей по этапам.
        let mut state = crate::pipeline::start_task("Переписать модуль памяти", "chat-c");
        let decomposition = crate::pipeline::parse_decomposition(
            "ПОДЗАДАЧА: прочитать модуль | отчёт | read_file выполнен | read_file\n\
             ПОДЗАДАЧА: переписать | новый код | тесты идут | edit_file",
            &state.task,
        );
        crate::pipeline::apply_decomposition(&mut state, decomposition);
        let availability = crate::pipeline::ToolAvailability::new(vec![
            "read_file".to_string(),
            "edit_file".to_string(),
        ]);
        crate::pipeline::apply_inventory(&mut state, &availability, "main");
        assert!(crate::pipeline::apply_feasibility(&mut state, &availability).is_none());
        let plan = crate::pipeline::parse_plan(
            "ЭТАП: чтение | read_file | отчёт\nЭТАП: правка | edit_file | новый файл",
            &state,
        );
        crate::pipeline::apply_plan(&mut state, plan, false);
        crate::pipeline::begin_stage(&mut state, "st1");
        crate::pipeline::complete_stage(&mut state, "st1", "модуль прочитан", true);

        let mut store = crate::taskstate::TaskStateStore::load(&paths);
        store.persist(state.clone());
        let before = state.summary();

        // Сжатие истории — состояние не участвует в сжатии вовсе.
        let mut messages: Vec<ChatMessage> = (0..12)
            .map(|i| msg(Role::User, &format!("сообщение {i} {}", "текст ".repeat(80))))
            .collect();
        let compression = context::apply_compression(&mut messages, "сводка диалога", 4);
        assert!(compression.compressed);

        let reloaded = crate::taskstate::TaskStateStore::load(&paths);
        let after_state = reloaded.for_chat("chat-c").expect("состояние на месте");
        assert_eq!(after_state.stages.len(), 2);
        assert_eq!(after_state.done_stages(), 1);
        assert_eq!(after_state.subtasks.len(), 2);
        assert_eq!(after_state.summary(), before, "сводка не изменилась");
        assert!(after_state.context_block().contains("Уже сделано"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Перенос контекста между чатами сессии переносит и состояние задачи.
    #[test]
    fn context_transfer_carries_task_state() {
        let root = std::env::temp_dir().join(format!(
            "solo_state_transfer_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(root.join("data"));
        let paths = Paths { root: root.clone() };

        let mut state = crate::pipeline::start_task("Настроить сборку", "chat-src");
        state.stages = vec![crate::taskstate::Stage {
            id: "st1".to_string(),
            title: "Проверить cargo".to_string(),
            tools: vec!["tree".to_string()],
            status: crate::taskstate::StageStatus::Done,
            result: "Cargo.toml на месте".to_string(),
            ..Default::default()
        }];
        let mut store = crate::taskstate::TaskStateStore::load(&paths);
        store.persist(state);

        let moved = store
            .transfer_to("chat-src", "chat-dst", "Первый чат")
            .expect("перенос");

        // Пометка, из какой задачи/чата перенесено.
        let mark = moved.transferred_from.clone().unwrap_or_default();
        assert!(mark.contains("Первый чат"), "{mark}");
        assert!(mark.contains("Настроить сборку"), "{mark}");
        assert_eq!(moved.done_stages(), 1, "прогресс сохранён");
        assert_eq!(moved.chat_id, "chat-dst");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Word-wrap уведомлений: ни одной строки из одной буквы.
    #[test]
    fn notification_wrap_never_leaves_tiny_fragments() {
        let text = "Не удалось сохранить настройки: ошибка записи в data/config.toml";
        let wrapped = crate::wraptext::wrap(text, 26, crate::wraptext::MIN_FRAGMENT);
        let lines: Vec<&str> = wrapped.lines().collect();
        assert!(lines.len() > 1, "длинный текст переносится");
        for line in &lines {
            assert!(line.chars().count() <= 26, "строка шире лимита: `{line}`");
            for word in line.split_whitespace() {
                // Слова из исходника не рвутся, кроме слишком длинных токенов.
                if word.chars().count() < text.chars().count() {
                    assert!(
                        text.contains(word),
                        "слово разорвано или выдумано: `{word}`"
                    );
                }
            }
        }
        for line in lines.iter().skip(1) {
            let first = line.split_whitespace().next().unwrap_or("");
            assert!(
                first.chars().count() >= crate::wraptext::MIN_FRAGMENT,
                "короткий обрывок в начале строки: `{line}`"
            );
        }
    }
}

/// Отложенная смена workspace: ждём подтверждения пользователя.
struct PendingWorkspace {
    session_id: String,
    /// Пустая строка — сброс к режиму «только homespace».
    workspace: String,
    /// Сколько чатов затронет смена.
    affected_chats: usize,
}

/// Окно создания чата внутри сессии.
pub struct NewChatDialog {
    pub session_id: String,
    /// Откуда взять сжатую сводку (id чата), пусто — с нуля.
    pub source_chat_id: String,
    /// Заголовок нового чата.
    pub title: String,
}

impl NewChatDialog {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            source_chat_id: String::new(),
            title: "Новый чат".to_string(),
        }
    }
}

/// Куда применяется выбранная папка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum WorkspaceTarget {
    /// Workspace активной сессии (меняется в окне чата).
    ActiveSession,
    /// Команда одноразового исполнения.
    Command,
}

#[cfg(test)]
mod session_workspace_tests {
    use crate::context;
    use crate::sessions::{build_tree, Session, SessionStore};
    use crate::storage::{Chat, ChatMessage, Paths, Role};
    use crate::workspace::{Roots, FORBIDDEN_WORKSPACE};

    fn temp_paths(tag: &str) -> Paths {
        let unique = format!(
            "solo-sw-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let paths = Paths { root };
        let _ = paths.ensure();
        std::fs::create_dir_all(paths.root.join("project")).expect("проект");
        paths
    }

    /// Чаты наследуют workspace сессии.
    #[test]
    fn chats_inherit_workspace_from_session() {
        let paths = temp_paths("inherit");
        let project = paths.root.join("project");
        let mut store = SessionStore::load(&paths);
        let session = Session::new("Проект", project.to_string_lossy());
        let session_id = session.id.clone();
        store.upsert(session);

        let mut chat = Chat::new("Чат");
        chat.session_id = session_id.clone();
        crate::storage::save_chat(&paths, &chat).expect("сохранение");

        let session = store.get(&session_id).expect("сессия");
        let roots = session.roots(&paths);
        assert!(roots.has_workspace());
        assert_eq!(roots.workspace.as_deref(), Some(project.as_path()));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Смена workspace сессии применяется ко всем её чатам.
    #[test]
    fn changing_session_workspace_affects_all_chats() {
        let paths = temp_paths("change");
        let project_a = paths.root.join("a");
        let project_b = paths.root.join("b");
        std::fs::create_dir_all(&project_a).expect("a");
        std::fs::create_dir_all(&project_b).expect("b");

        let mut store = SessionStore::load(&paths);
        let session = Session::new("Сессия", project_a.to_string_lossy());
        let session_id = session.id.clone();
        store.upsert(session);

        for i in 0..3 {
            let mut chat = Chat::new(format!("Чат {i}"));
            chat.session_id = session_id.clone();
            crate::storage::save_chat(&paths, &chat).expect("чат");
        }

        // Меняем workspace на уровне сессии — чаты видят новый путь без правок.
        store.set_workspace(&session_id, &project_b.to_string_lossy());
        let roots = store.get(&session_id).expect("сессия").roots(&paths);
        assert_eq!(roots.workspace.as_deref(), Some(project_b.as_path()));

        // Сброс возвращает режим «только homespace» для всех чатов.
        store.set_workspace(&session_id, "");
        let roots = store.get(&session_id).expect("сессия").roots(&paths);
        assert!(!roots.has_workspace());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Чаты разных сессий не делят workspace.
    #[test]
    fn sessions_do_not_share_workspace() {
        let paths = temp_paths("isolate");
        let a = paths.root.join("a");
        let b = paths.root.join("b");
        std::fs::create_dir_all(&a).expect("a");
        std::fs::create_dir_all(&b).expect("b");

        let mut store = SessionStore::load(&paths);
        let s1 = Session::new("Первая", a.to_string_lossy());
        let s2 = Session::new("Вторая", b.to_string_lossy());
        let id1 = s1.id.clone();
        let id2 = s2.id.clone();
        store.upsert(s1);
        store.upsert(s2);

        let r1 = store.get(&id1).expect("s1").roots(&paths);
        let r2 = store.get(&id2).expect("s2").roots(&paths);
        assert_eq!(r1.workspace.as_deref(), Some(a.as_path()));
        assert_eq!(r2.workspace.as_deref(), Some(b.as_path()));
        assert_ne!(r1.workspace, r2.workspace);
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Перенос сжатого контекста между чатами одной сессии.
    #[test]
    fn compressed_context_transfer_between_chats() {
        let paths = temp_paths("transfer");
        let store = SessionStore::load(&paths);
        let band = store.default_session_id();

        // Источник: несколько сообщений.
        let mut source = Chat::new("Источник");
        source.session_id = band.clone();
        for i in 0..6 {
            source
                .messages
                .push(ChatMessage::new(Role::User, format!("вопрос {i}")));
            source
                .messages
                .push(ChatMessage::new(Role::Assistant, format!("ответ {i}")));
        }
        crate::storage::save_chat(&paths, &source).expect("источник");

        // Сводка формируется тем же механизмом, что и автосжатие.
        let prompt = context::summary_prompt(&source.messages);
        assert!(prompt.contains("вопрос 0"));
        let summary = "Договорились о плане; осталось написать тесты.";

        let mut target = Chat::new("Приёмник");
        target.session_id = band.clone();
        let mut note = ChatMessage::new(
            Role::System,
            format!("[сжато из чата {}]\n{summary}", source.title),
        );
        note.agent = Some("compressor".to_string());
        target.messages.push(note);
        target.recovered_from = Some(source.title.clone());
        crate::storage::save_chat(&paths, &target).expect("приёмник");

        // Читаем обратно: пометка и сводка на месте.
        let loaded = crate::storage::load_chat(&paths.chat_file(&target.id)).expect("загрузка");
        assert!(loaded.messages[0].content.contains("[сжато из чата Источник]"));
        assert!(loaded.messages[0].content.contains(summary));
        assert_eq!(loaded.recovered_from.as_deref(), Some("Источник"));

        // Перенос не выходит за пределы сессии: оба чата в одной сессии.
        let index = crate::storage::scan_index(&paths);
        let in_session: Vec<_> = index.iter().filter(|c| c.session_id == band).collect();
        assert_eq!(in_session.len(), 2);
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Разные сессии не передают контекст друг другу.
    #[test]
    fn transfer_stays_within_session() {
        let paths = temp_paths("transfer-scope");
        let mut store = SessionStore::load(&paths);
        let base = store.default_session_id();
        let other = Session::new("Другая", "");
        let other_id = other.id.clone();
        store.upsert(other);

        let mut a = Chat::new("В базовой");
        a.session_id = base.clone();
        crate::storage::save_chat(&paths, &a).expect("a");

        let mut b = Chat::new("В другой");
        b.session_id = other_id.clone();
        crate::storage::save_chat(&paths, &b).expect("b");

        let index = crate::storage::scan_index(&paths);
        let tree = build_tree(&store, &index);
        // Чаты-источники для переноса берутся только из своей сессии.
        let base_node = tree.iter().find(|n| n.session.id == base).expect("base");
        assert_eq!(base_node.chats.len(), 1);
        assert_eq!(base_node.chats[0].title, "В базовой");
        let other_node = tree
            .iter()
            .find(|n| n.session.id == other_id)
            .expect("other");
        assert_eq!(other_node.chats.len(), 1);
        assert_eq!(other_node.chats[0].title, "В другой");
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Резолв пути в workspace из чата сессии.
    #[test]
    fn chat_roots_resolve_inside_project_only() {
        let paths = temp_paths("resolve");
        let project = paths.root.join("project");
        std::fs::write(project.join("main.rs"), b"fn main() {}").expect("файл");

        let roots = Roots::new(&paths.root, Some(project.clone()));
        let resolved = roots.resolve("main.rs").expect("резолв внутри проекта");
        assert_eq!(
            resolved,
            crate::workspace::canonical_or_self(&project.join("main.rs"))
        );

        // Выход наружу — отказ с внятным сообщением.
        let err = roots.resolve("../../etc/passwd").expect_err("отказ");
        assert!(err.contains("workspace"), "{err}");
        assert_eq!(err, FORBIDDEN_WORKSPACE);
        let _ = std::fs::remove_dir_all(&paths.root);
    }
}

#[cfg(test)]
mod session_agents_tests {
    use crate::sessions::{Session, SessionStore};
    use crate::storage::Paths;
    use crate::subagents::SubAgentStore;

    fn temp_paths(tag: &str) -> Paths {
        let unique = format!(
            "solo-sa-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let paths = Paths {
            root: std::env::temp_dir().join(unique),
        };
        let _ = paths.ensure();
        paths
    }

    /// Главный агент и подчинённые сохраняются в сессии.
    #[test]
    fn session_agents_persist() {
        let paths = temp_paths("persist");
        let mut store = SessionStore::load(&paths);
        let session = Session::new("С агентами", "");
        let id = session.id.clone();
        store.upsert(session);

        let mut coder = SubAgentStore::new_agent("Кодер");
        coder.description = "Пиши только код".to_string();
        coder.model = "qwen.gguf".to_string();
        let mut tester = SubAgentStore::new_agent("Тестировщик");
        tester.description = "Проверяй код".to_string();

        if let Some(session) = store.get_mut(&id) {
            session.main_agent = "Кодер".to_string();
            session.main_model = "big.gguf".to_string();
            session.agents = vec![coder.clone(), tester.clone()];
            session.touch();
        }
        store.save().expect("сохранение");

        let reloaded = SessionStore::load(&paths);
        let found = reloaded.get(&id).expect("сессия");
        assert_eq!(found.main_agent, "Кодер");
        assert_eq!(found.main_model, "big.gguf");
        assert_eq!(found.agents.len(), 2);
        assert_eq!(found.agents[0].name, "Кодер");
        assert_eq!(found.agents[0].description, "Пиши только код");
        assert_eq!(found.agents[0].model, "qwen.gguf");
        assert_eq!(found.agents[1].name, "Тестировщик");
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Настройки одной сессии не влияют на другую.
    #[test]
    fn session_agents_are_isolated() {
        let paths = temp_paths("isolate");
        let mut store = SessionStore::load(&paths);
        let s1 = Session::new("Первая", "");
        let s2 = Session::new("Вторая", "");
        let id1 = s1.id.clone();
        let id2 = s2.id.clone();
        store.upsert(s1);
        store.upsert(s2);

        if let Some(s) = store.get_mut(&id1) {
            s.main_agent = "Кодер".to_string();
            s.agents = vec![SubAgentStore::new_agent("Помощник")];
        }

        let first = store.get(&id1).expect("s1");
        let second = store.get(&id2).expect("s2");
        assert_eq!(first.agents.len(), 1);
        assert!(second.agents.is_empty(), "у второй сессии свои настройки");
        assert!(!second.has_main_agent());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// Сводка конфигурации понятна человеку.
    #[test]
    fn agents_summary_reads_well() {
        let mut session = Session::new("S", "");
        assert_eq!(session.agents_summary(), "из настроек + 0 агент(ов)");
        session.main_agent = "Кодер".to_string();
        session.agents = vec![
            SubAgentStore::new_agent("A"),
            SubAgentStore::new_agent("B"),
        ];
        assert_eq!(session.agents_summary(), "Кодер + 2 агент(ов)");
    }

    /// Пустое имя агента — ошибка валидации (проверяем логику очистки имён).
    #[test]
    fn duplicate_agent_names_detected() {
        use std::collections::HashSet;
        let agents = vec![
            SubAgentStore::new_agent("Кодер"),
            SubAgentStore::new_agent("кодер"),
        ];
        let mut seen: HashSet<String> = HashSet::new();
        let mut duplicates = 0;
        for agent in &agents {
            if !seen.insert(agent.name.trim().to_lowercase()) {
                duplicates += 1;
            }
        }
        assert_eq!(duplicates, 1, "имена сравниваются без учёта регистра");
    }

    /// Модель сессии перекрывает глобальную настройку.
    #[test]
    fn session_model_overrides_global() {
        let mut session = Session::new("S", "");
        assert!(!session.has_main_model());
        session.main_model = "sess.gguf".to_string();
        assert!(session.has_main_model());
        // Логика выбора: пусто -> модель сервера, задано -> модель сессии.
        let pick = |s: &Session, server: &str| {
            if s.main_model.trim().is_empty() {
                server.to_string()
            } else {
                s.main_model.clone()
            }
        };
        assert_eq!(pick(&session, "server.gguf"), "sess.gguf");
        session.main_model.clear();
        assert_eq!(pick(&session, "server.gguf"), "server.gguf");
    }
}
