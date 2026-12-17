//! GUI Solo: минималистичный тёмный интерфейс на egui/eframe.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, Vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use crate::client::{ChatOutcome, ChatRequest, RequestMessage, StreamEvent};
use crate::config::{AgentProfile, AppConfig, OutputMode};
use crate::llama_runner::{Phase, ServerParams, ServerStatus};
use crate::models::{self, ModelEntry};
use crate::runtime::Core;
use crate::storage::{self, Chat, ChatMessage, ChatSummary, Paths, Role};
use crate::tasks::{ScheduleTrigger, TaskState};
use crate::ui_settings::{self, SettingsState};
use crate::ui_tasks::{self, TaskEditor};

// ---------- Палитра ----------

pub const BG: Color32 = Color32::from_rgb(0x0E, 0x11, 0x16);
pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x19, 0x20);
pub const PANEL_2: Color32 = Color32::from_rgb(0x1A, 0x20, 0x29);
pub const PANEL_3: Color32 = Color32::from_rgb(0x21, 0x28, 0x33);
pub const BORDER: Color32 = Color32::from_rgb(0x24, 0x2C, 0x38);
pub const TEXT: Color32 = Color32::from_rgb(0xD8, 0xDE, 0xE9);
pub const MUTED: Color32 = Color32::from_rgb(0x7C, 0x88, 0x99);
pub const ACCENT: Color32 = Color32::from_rgb(0x4C, 0xC3, 0x8A);
pub const BLUE: Color32 = Color32::from_rgb(0x4C, 0x8D, 0xFF);
pub const YELLOW: Color32 = Color32::from_rgb(0xE5, 0xB5, 0x67);
pub const RED: Color32 = Color32::from_rgb(0xE0, 0x6C, 0x75);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Tasks,
}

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
    pub show_logs: bool,
    pub logs_cache: Vec<String>,
    /// Флаг, что модель/параметры менялись — требуется перезапуск сервера.
    pending_restart: bool,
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
            show_logs: false,
            logs_cache: Vec::new(),
            pending_restart: false,
        };

        // Выбираем последний чат или создаём пустой.
        if let Some(first) = app.index.first().map(|entry| entry.id.clone()) {
            app.open_chat(&first);
        } else {
            app.new_chat();
        }

        if app.config.auto_start && !app.config.model.is_empty() {
            let params = app.server_params();
            app.core.start(app.config.model.clone(), params);
        }
        app
    }

    fn server_params(&self) -> ServerParams {
        ServerParams {
            threads: self.config.threads,
            gpu_layers: self.config.gpu_layers,
            ctx_size: self.config.ctx_size,
            host: self.config.host.clone(),
            port: self.config.port,
            extra_args: self.config.extra_args.clone(),
        }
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

    fn set_toast(&mut self, text: impl Into<String>) {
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
        let _ = storage::save_chat(&self.paths, &chat);
        self.active_id = Some(chat.id.clone());
        self.chat = Some(chat);
        self.reload_index();
        self.input.clear();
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
        self.config.active_profile()
    }

    fn can_send(&self) -> bool {
        self.stream.is_none() && !self.input.trim().is_empty()
    }

    fn send_message(&mut self, ctx: &egui::Context) {
        if !self.can_send() {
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
        if text.is_empty() {
            return;
        }

        if self.chat.is_none() {
            self.new_chat();
        }
        let profile = self.active_profile();
        let model = status.model.clone();
        let chat = match self.chat.as_mut() {
            Some(chat) => chat,
            None => return,
        };
        if chat.title.trim().is_empty() || chat.title == "Новый чат" {
            chat.title = chat.derive_title();
        }

        let mut user_msg = ChatMessage::new(Role::User, text.clone());
        user_msg.agent = Some(profile.name.clone());
        chat.messages.push(user_msg);

        // Плейсхолдер ответа, который будет наполняться стримом.
        let mut placeholder = ChatMessage::new(Role::Assistant, String::new());
        placeholder.agent = Some(profile.name.clone());
        placeholder.model = Some(model.clone());
        chat.messages.push(placeholder);
        let assistant_idx = chat.messages.len() - 1;
        let stream_chat_id = chat.id.clone();
        chat.touch();
        chat.agent = profile.name.clone();
        // Запрос = системный промпт + вся история без плейсхолдера.
        let mut messages = Vec::new();
        let system = crate::client::effective_system_prompt(
            &profile.system_prompt,
            profile.output_mode,
        );
        if !system.trim().is_empty() {
            messages.push(RequestMessage::system(system));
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

        let request = ChatRequest {
            messages,
            temperature: profile.temperature.unwrap_or(self.config.temperature),
            top_p: self.config.top_p,
            max_tokens: profile.max_tokens.unwrap_or(self.config.max_tokens),
            stop: profile.stop.clone(),
            output_mode: profile.output_mode,
            stream: true,
        };

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let client = crate::client::LlamaClient::new(status.base_url(), model.clone());
        let ctx = ctx.clone();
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
            ctx.request_repaint();
        });

        let _ = self.save_chat_quiet();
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
        self.stick_bottom = true;
        self.save_chat();
    }

    fn save_chat_quiet(&mut self) -> anyhow::Result<()> {
        if let Some(chat) = &self.chat {
            storage::save_chat(&self.paths, chat)?;
        }
        Ok(())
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
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }

        let stream_chat_id = stream.chat_id.clone();
        let assistant_idx = stream.assistant_idx;
        if !new_text.is_empty() {
            if let Some(chat) = self.chat.as_mut() {
                // Пишем строго в тот чат и то сообщение, для которых запущен стрим.
                if chat.id == stream_chat_id {
                    if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                        msg.content = stream.partial.clone();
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

        if let Some(chat) = self.chat.as_mut() {
            if chat.id == stream_chat_id {
                if let Some(msg) = chat.messages.get_mut(assistant_idx) {
                    msg.content = partial.clone();
                    msg.tok_per_sec = done.as_ref().map(|d| d.tok_per_sec);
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
                        });
                    }
                }
                chat.touch();
            }
        }

        if let Some(outcome) = &done {
            self.core.runner.report_tok_per_sec(outcome.tok_per_sec);
            self.live_tps = outcome.tok_per_sec;
        }
        if let Some(err) = failed {
            self.set_toast(format!("Ошибка генерации: {err}"));
        }
        if cancelled {
            self.set_toast("Генерация остановлена");
        }
        let _ = started;
        self.save_chat();
        ctx.request_repaint();
    }

    // ---------- Отрисовка ----------

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .exact_height(48.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(12, 0))
                    .stroke(Stroke::new(1.0_f32, BORDER)),
            )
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
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.0, color);
                    let name = pretty_model(&status.model);
                    let label_text = if name.is_empty() {
                        format!("llama-server · {label}")
                    } else {
                        format!("{name} · {label}")
                    };
                    let resp = ui.label(RichText::new(label_text).size(13.0).color(MUTED));
                    if let Some(err) = &status.error {
                        resp.on_hover_text(err.as_str());
                    }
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
                    if mode_button(ui, self.view == View::Chat, "💬 Чат") {
                        self.view = View::Chat;
                    }
                    let active_tasks = self
                        .task_state
                        .tasks
                        .iter()
                        .filter(|t| t.enabled && !matches!(t.schedule, ScheduleTrigger::Manual))
                        .count();
                    let task_label = if active_tasks > 0 {
                        format!("⏱ Задачи ({active_tasks})")
                    } else {
                        "⏱ Задачи".to_string()
                    };
                    if mode_button(ui, self.view == View::Tasks, &task_label) {
                        self.view = View::Tasks;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("⚙").size(16.0))
                            .on_hover_text("Настройки")
                            .clicked()
                        {
                            self.settings.open = !self.settings.open;
                        }
                        ui.add_space(6.0);
                        let busy = matches!(self.status.phase, Phase::Starting | Phase::Stopping);
                        if busy {
                            ui.spinner();
                        }
                        if ui
                            .button(RichText::new("⟳").size(15.0))
                            .on_hover_text("Перезапустить llama-server")
                            .clicked()
                        {
                            self.restart_server();
                        }
                        if ui
                            .button(RichText::new("■").size(13.0))
                            .on_hover_text("Остановить llama-server")
                            .clicked()
                        {
                            self.core.stop();
                            self.set_toast("llama-server остановлен");
                        }
                        if ui
                            .button(RichText::new("📄").size(14.0))
                            .on_hover_text("Журнал llama-server")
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
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(10, 10))
                    .stroke(Stroke::new(1.0_f32, BORDER)),
            )
            .show(ctx, |ui| {
                if ui
                    .add_sized(
                        [ui.available_width(), 32.0],
                        egui::Button::new(RichText::new("+  Новый чат").size(14.0))
                            .fill(PANEL_3)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    self.new_chat();
                }
                ui.add_space(8.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Поиск по диалогам")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                let query = self.search.trim().to_lowercase();
                let entries: Vec<ChatSummary> = self
                    .index
                    .iter()
                    .filter(|c| {
                        query.is_empty()
                            || c.title.to_lowercase().contains(&query)
                            || c.id.to_lowercase().contains(&query)
                    })
                    .cloned()
                    .collect();

                if entries.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Ничего не найдено").size(12.0).color(MUTED));
                    return;
                }

                let mut action: Option<SidebarAction> = None;
                egui::ScrollArea::vertical()
                    .id_salt("chats_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for entry in &entries {
                            let selected = self.active_id.as_deref() == Some(entry.id.as_str());
                            let bg = if selected { PANEL_3 } else { Color32::TRANSPARENT };
                            let frame = egui::Frame::new()
                                .fill(bg)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 6));

                            let resp = frame
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if let Some(rename) =
                                        self.rename.as_mut().filter(|r| r.id == entry.id)
                                    {
                                        let resp = ui.add(
                                            egui::TextEdit::singleline(&mut rename.buffer)
                                                .desired_width(f32::INFINITY)
                                                .font(FontId::proportional(13.0)),
                                        );
                                        resp.request_focus();
                                        if resp.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        {
                                            action = Some(SidebarAction::RenameCommit(
                                                entry.id.clone(),
                                                rename.buffer.clone(),
                                            ));
                                        }
                                        ui.label(
                                            RichText::new("Enter — сохранить, Esc — отмена")
                                                .size(10.0)
                                                .color(MUTED),
                                        );
                                    } else {
                                        let title = if entry.title.trim().is_empty() {
                                            "Без названия"
                                        } else {
                                            entry.title.as_str()
                                        };
                                        ui.label(
                                            RichText::new(truncate(title, 40))
                                                .size(13.0)
                                                .color(TEXT),
                                        );
                                        let _ = selected;
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(storage::time_label(entry.updated))
                                                    .size(10.5)
                                                    .color(MUTED),
                                            );
                                            if entry.task_id.is_some() {
                                                ui.label(
                                                    RichText::new("⏱").size(10.0).color(YELLOW),
                                                );
                                            }
                                        });
                                    }
                                })
                                .response;

                            let resp = resp.interact(Sense::click());
                            if resp.clicked_by(egui::PointerButton::Primary) {
                                if ui.input(|i| i.modifiers.shift) {
                                    action = Some(SidebarAction::Delete(entry.id.clone()));
                                } else {
                                    action = Some(SidebarAction::Open(entry.id.clone()));
                                }
                            }
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            resp.context_menu(|ui| {
                                if ui.button("Копировать диалог").clicked() {
                                    action = Some(SidebarAction::Copy(entry.id.clone()));
                                    ui.close_menu();
                                }
                                if ui.button("Переименовать").clicked() {
                                    action = Some(SidebarAction::RenameStart(
                                        entry.id.clone(),
                                        entry.title.clone(),
                                    ));
                                    ui.close_menu();
                                }
                                if ui.button("Удалить").clicked() {
                                    action = Some(SidebarAction::Delete(entry.id.clone()));
                                    ui.close_menu();
                                }
                            });

                            if let Some(rename) = self.rename.as_ref().filter(|r| r.id == entry.id) {
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    let _ = rename;
                                    action = Some(SidebarAction::RenameCancel);
                                }
                            }
                            ui.add_space(2.0);
                        }
                    });

                if let Some(action) = action {
                    match action {
                        SidebarAction::Open(id) => self.open_chat(&id),
                        SidebarAction::Delete(id) => self.delete_chat(&id),
                        SidebarAction::RenameStart(id, title) => {
                            self.rename = Some(Rename { id, buffer: title });
                        }
                        SidebarAction::RenameCommit(id, title) => {
                            if let Some(chat) = storage::load_chat(&self.paths.chat_file(&id)) {
                                let mut chat = chat;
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
                    }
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
                            ui.label(RichText::new("· system").size(10.5).color(MUTED))
                                .on_hover_text(&profile.system_prompt);
                        }
                    }
                });

                ui.add_space(4.0);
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
                    let send_text = if streaming { "■  Стоп" } else { "Отправить  ➤" };
                    let fill = if streaming {
                        Color32::from_rgb(0x4A, 0x2A, 0x2E)
                    } else if can_send {
                        Color32::from_rgb(0x1C, 0x3A, 0x2C)
                    } else {
                        PANEL_3
                    };
                    let btn = egui::Button::new(RichText::new(send_text).size(13.0).color(TEXT))
                        .fill(fill)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(132.0, 30.0));
                    if ui.add_enabled(streaming || can_send, btn).clicked() {
                        if streaming {
                            self.stop_stream();
                        } else {
                            self.send_message(ctx);
                        }
                    }
                    ui.add_space(6.0);
                    if ui
                        .button(RichText::new("Очистить").size(12.0))
                        .on_hover_text("Очистить поле ввода")
                        .clicked()
                    {
                        self.input.clear();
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
                        if ui
                            .button(RichText::new("⤓").size(12.0))
                            .on_hover_text("В конец")
                            .clicked()
                        {
                            self.pending_scroll = Some(ScrollTarget::Bottom);
                            self.stick_bottom = true;
                        }
                        if ui
                            .button(RichText::new("▼").size(12.0))
                            .on_hover_text("Следующее сообщение")
                            .clicked()
                        {
                            let total = self.chat.as_ref().map(|c| c.messages.len()).unwrap_or(0);
                            if total > 0 {
                                self.msg_focus = (self.msg_focus + 1).min(total - 1);
                                self.pending_scroll = Some(ScrollTarget::Message(self.msg_focus));
                            }
                        }
                        if ui
                            .button(RichText::new("▲").size(12.0))
                            .on_hover_text("Предыдущее сообщение")
                            .clicked()
                        {
                            self.msg_focus = self.msg_focus.saturating_sub(1);
                            self.pending_scroll = Some(ScrollTarget::Message(self.msg_focus));
                        }
                        if ui
                            .button(RichText::new("⤒").size(12.0))
                            .on_hover_text("В начало")
                            .clicked()
                        {
                            self.pending_scroll = Some(ScrollTarget::Top);
                        }
                        if ui
                            .button(if self.stick_bottom {
                                RichText::new("⇣ автоскролл").size(11.0).color(ACCENT)
                            } else {
                                RichText::new("⇣ скролл откреплён").size(11.0).color(YELLOW)
                            })
                            .on_hover_text("Щёлкните, чтобы вернуться к автоскроллу")
                            .clicked()
                        {
                            self.stick_bottom = true;
                            self.pending_scroll = Some(ScrollTarget::Bottom);
                        }
                        if ui
                            .button(RichText::new("⧉").size(12.0))
                            .on_hover_text("Копировать весь диалог")
                            .clicked()
                        {
                            self.copy_chat_markdown(ctx);
                        }
                    });
                });
                ui.add_space(4.0);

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
                                streaming_last,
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
                egui::Frame::new()
                    .fill(PANEL_3)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 8))
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .show(ui, |ui| {
                        ui.label(RichText::new(text).size(12.5).color(TEXT));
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
}

#[derive(Debug, Clone)]
enum MessageAction {
    Copy(String),
    ToPrompt(String),
    Remove(usize),
    Retry(usize),
}

/// Собирает карточку сообщения; возвращает её прямоугольник для навигации.
fn message_card(
    ui: &mut egui::Ui,
    idx: usize,
    message: &ChatMessage,
    streaming: bool,
    cache: &mut CommonMarkCache,
    actions: &mut Vec<MessageAction>,
) -> Rect {
    let is_user = message.role == Role::User;
    let fill = if is_user {
        Color32::from_rgb(0x18, 0x22, 0x2E)
    } else {
        PANEL_2
    };
    let accent = if is_user { BLUE } else { ACCENT };

    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .stroke(Stroke::new(1.0_f32, BORDER));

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
                if message.timestamp > 0 {
                    ui.label(
                        RichText::new(storage::time_label(message.timestamp))
                            .size(10.0)
                            .color(MUTED),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("✕")
                        .on_hover_text("Удалить сообщение")
                        .clicked()
                    {
                        actions.push(MessageAction::Remove(idx));
                    }
                    if ui
                        .small_button("↺")
                        .on_hover_text("Вернуть текст в промпт и перегенерировать")
                        .clicked()
                    {
                        actions.push(MessageAction::Retry(idx));
                    }
                    if ui
                        .small_button("⤴")
                        .on_hover_text("В промпт")
                        .clicked()
                    {
                        actions.push(MessageAction::ToPrompt(message.content.clone()));
                    }
                    if ui
                        .small_button("⧉")
                        .on_hover_text("Копировать сообщение")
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
                        ui.add_space(2.0);
                        CommonMarkViewer::new().show(ui, cache, &text);
                        ui.add_space(2.0);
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
                    if ui.small_button("⤴").on_hover_text("В промпт").clicked() {
                        actions.push(MessageAction::ToPrompt(code.to_string()));
                    }
                    if ui.small_button("⧉").on_hover_text("Копировать").clicked() {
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
                "Enter — отправить · Shift+Enter — новая строка · ⚙ — модель и профили агентов",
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

pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn apply_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL_2;
    visuals.extreme_bg_color = Color32::from_rgb(0x0A, 0x0D, 0x12);
    visuals.faint_bg_color = PANEL_2;
    visuals.override_text_color = Some(TEXT);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
    visuals.widgets.inactive.bg_fill = PANEL_3;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x2A, 0x33, 0x40);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);
    visuals.widgets.active.bg_fill = Color32::from_rgb(0x33, 0x3E, 0x4D);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(5);
    visuals.selection.bg_fill = Color32::from_rgb(0x25, 0x45, 0x63);
    visuals.selection.stroke = Stroke::new(1.0_f32, BLUE);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.striped = true;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(8.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    style.text_styles.insert(
        egui::TextStyle::Small,
        FontId::proportional(11.0),
    );
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(13.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(12.5));
    style.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::proportional(18.0),
    );
    ctx.set_style(style);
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

        if self.stream.is_some() || matches!(self.status.phase, Phase::Starting | Phase::Stopping) {
            ctx.request_repaint_after(Duration::from_millis(60));
        }

        self.top_bar(ctx);
        self.sidebar(ctx);

        match self.view {
            View::Chat => {
                self.chat_panel(ctx);
                self.central_chat(ctx);
            }
            View::Tasks => {
                self.task_panel(ctx);
            }
        }

        self.settings_panel(ctx);
        self.log_panel(ctx);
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
