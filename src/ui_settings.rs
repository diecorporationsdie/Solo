//! Окно настроек: модель, железо, профили агентов, очистка данных.

use egui::{Color32, CornerRadius, Margin, RichText, Stroke};

use crate::config::{AgentProfile, OutputMode};
use crate::models;
use crate::storage;
use crate::ui::{truncate, SoloApp, ACCENT, BORDER, MUTED, PANEL, PANEL_2, PANEL_3, RED, TEXT, YELLOW};

/// Состояние панели настроек.
pub struct SettingsState {
    pub open: bool,
    pub tab: SettingsTab,
    pub selected_agent: usize,
    /// Черновик профиля агента.
    pub agent_draft: Option<AgentProfile>,
    pub confirm_delete_all: bool,
    pub confirm_clear_empty: bool,
    pub status_message: Option<(String, bool)>,
    pub new_agent_name: String,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            open: false,
            tab: SettingsTab::Model,
            selected_agent: 0,
            agent_draft: None,
            confirm_delete_all: false,
            confirm_clear_empty: false,
            status_message: None,
            new_agent_name: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Model,
    Agents,
    Data,
    About,
}

impl SettingsTab {
    fn label(&self) -> &'static str {
        match self {
            Self::Model => "Модель и железо",
            Self::Agents => "Агенты",
            Self::Data => "Данные",
            Self::About => "О программе",
        }
    }
}

pub fn show(app: &mut SoloApp, ctx: &egui::Context) {
    if !app.settings.open {
        return;
    }
    let mut open = app.settings.open;
    egui::Window::new("Настройки")
        .open(&mut open)
        .default_size([620.0, 560.0])
        .min_size([520.0, 380.0])
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                for tab in [
                    SettingsTab::Model,
                    SettingsTab::Agents,
                    SettingsTab::Data,
                    SettingsTab::About,
                ] {
                    let active = app.settings.tab == tab;
                    let button = egui::Button::new(
                        RichText::new(tab.label())
                            .size(12.5)
                            .color(if active { TEXT } else { MUTED }),
                    )
                    .fill(if active { PANEL_3 } else { Color32::TRANSPARENT })
                    .stroke(Stroke::new(1.0_f32, if active { BORDER } else { Color32::TRANSPARENT }))
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(button).clicked() {
                        app.settings.tab = tab;
                    }
                }
            });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            match app.settings.tab {
                SettingsTab::Model => model_tab(app, ui),
                SettingsTab::Agents => agents_tab(app, ui),
                SettingsTab::Data => data_tab(app, ui),
                SettingsTab::About => about_tab(app, ui),
            }

            if let Some((message, ok)) = app.settings.status_message.clone() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(message)
                        .size(11.5)
                        .color(if ok { ACCENT } else { RED }),
                );
            }
        });
    app.settings.open = open;
}

fn model_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Модель");
    let current_label = app
        .models
        .iter()
        .find(|m| m.name == app.config.model)
        .map(|m| m.label())
        .unwrap_or_else(|| {
            if app.config.model.is_empty() {
                "— не выбрана —".to_string()
            } else {
                app.config.model.clone()
            }
        });

    let mut changed_model = false;
    egui::ComboBox::from_id_salt("model_pick")
        .selected_text(RichText::new(truncate(&current_label, 52)).size(12.5))
        .width(ui.available_width() - 10.0)
        .show_ui(ui, |ui| {
            if app.models.is_empty() {
                ui.label(RichText::new("В ./models/ нет .gguf файлов").color(MUTED));
            }
            for entry in &app.models {
                let label = format!(
                    "{}  ·  {}{}",
                    entry.label(),
                    models::human_size(entry.size),
                    if entry.complete { "" } else { "  ⚠ неполная" }
                );
                if ui
                    .selectable_label(app.config.model == entry.name, label)
                    .clicked()
                {
                    app.config.model = entry.name.clone();
                    changed_model = true;
                }
            }
        });
    if changed_model {
        app.save_config_now();
        app.request_restart();
    }

    ui.horizontal(|ui| {
        if ui.button("⟳ Обновить список").clicked() {
            app.refresh_models();
            app.settings.status_message =
                Some((format!("Найдено моделей: {}", app.models.len()), true));
        }
        if ui.button("↻ Перезапустить сервер").clicked() {
            app.request_restart();
        }
        if let Some(entry) = app.models.iter().find(|m| m.name == app.config.model) {
            if entry.is_multi() {
                ui.label(
                    RichText::new(format!(
                        "шардов: {}/{}",
                        entry.shards.len(),
                        entry.total
                    ))
                    .size(11.0)
                    .color(if entry.complete { MUTED } else { RED }),
                );
            }
        }
    });

    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("Папка моделей: {}", app.paths.models_dir().display()))
            .size(10.5)
            .color(MUTED),
    );
    if let Some(entry) = app.models.iter().find(|m| m.name == app.config.model) {
        for shard in &entry.shards {
            ui.label(
                RichText::new(format!("  • {}", shard.display()))
                    .size(10.0)
                    .monospace()
                    .color(MUTED),
            );
        }
    }

    ui.add_space(10.0);
    section(ui, "Железо и параметры запуска");
    let mut dirty = false;

    egui::Grid::new("hw_grid")
        .num_columns(3)
        .spacing([10.0, 8.0])
        .show(ui, |ui| {
            ui.label(RichText::new("Потоки CPU (-t)").size(12.0));
            let mut threads = app.config.threads as i32;
            if ui
                .add(egui::DragValue::new(&mut threads).range(0..=256).speed(1))
                .changed()
            {
                app.config.threads = threads.max(0) as u32;
                dirty = true;
            }
            ui.label(RichText::new("0 — авто").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("Слои GPU (-ngl)").size(12.0));
            let mut ngl = app.config.gpu_layers;
            if ui
                .add(egui::DragValue::new(&mut ngl).range(-1..=999).speed(1))
                .changed()
            {
                app.config.gpu_layers = ngl;
                dirty = true;
            }
            ui.label(RichText::new("0 — CPU, 99 — весь GPU").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("Контекст (-c)").size(12.0));
            let mut ctx_size = app.config.ctx_size as i32;
            if ui
                .add(egui::DragValue::new(&mut ctx_size).range(256..=1048576).speed(128))
                .changed()
            {
                app.config.ctx_size = ctx_size.max(256) as u32;
                dirty = true;
            }
            ui.label(RichText::new("токенов").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("Температура").size(12.0));
            if ui
                .add(
                    egui::Slider::new(&mut app.config.temperature, 0.0..=2.0)
                        .fixed_decimals(2),
                )
                .changed()
            {
                dirty = true;
            }
            ui.label(RichText::new("0 — детерминированно").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("top_p").size(12.0));
            if ui
                .add(
                    egui::Slider::new(&mut app.config.top_p, 0.0..=1.0).fixed_decimals(2),
                )
                .changed()
            {
                dirty = true;
            }
            ui.label(RichText::new("сэмплирование").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("Макс. токенов").size(12.0));
            let mut max_tokens = app.config.max_tokens as i32;
            if ui
                .add(egui::DragValue::new(&mut max_tokens).range(16..=131072).speed(16))
                .changed()
            {
                app.config.max_tokens = max_tokens.max(16) as u32;
                dirty = true;
            }
            ui.label(RichText::new("лимит ответа").size(10.0).color(MUTED));
            ui.end_row();

            ui.label(RichText::new("Контекст задач").size(12.0));
            let mut task_ctx = app.config.task_ctx_size as i32;
            if ui
                .add(egui::DragValue::new(&mut task_ctx).range(256..=1048576).speed(128))
                .changed()
            {
                app.config.task_ctx_size = task_ctx.max(256) as u32;
                dirty = true;
            }
            ui.label(RichText::new("-c для задач").size(10.0).color(MUTED));
            ui.end_row();
        });

    ui.add_space(6.0);
    if ui
        .checkbox(
            &mut app.config.restore_chat_model,
            RichText::new("Возвращать модель чата после выполнения задачи").size(11.5),
        )
        .changed()
    {
        dirty = true;
    }
    if ui
        .checkbox(
            &mut app.config.auto_start,
            RichText::new("Поднимать llama-server при старте Solo").size(11.5),
        )
        .changed()
    {
        dirty = true;
    }

    if dirty {
        app.save_config_now();
    }

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui
            .button(RichText::new("Применить и перезапустить").size(12.0))
            .clicked()
        {
            app.save_config_now();
            app.request_restart();
        }
    });
}

fn agents_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Профили агентов");

    if app.config.agents.is_empty() {
        ui.label(RichText::new("Нет профилей").color(MUTED));
        return;
    }
    app.settings.selected_agent = app
        .settings
        .selected_agent
        .min(app.config.agents.len().saturating_sub(1));

    ui.horizontal(|ui| {
        let names: Vec<String> = app.config.agents.iter().map(|a| a.name.clone()).collect();
        egui::ComboBox::from_id_salt("agent_select_settings")
            .selected_text(RichText::new(
                truncate(
                    names
                        .get(app.settings.selected_agent)
                        .map(|s| s.as_str())
                        .unwrap_or("—"),
                    28,
                ),
            ))
            .width(220.0)
            .show_ui(ui, |ui| {
                for (idx, name) in names.iter().enumerate() {
                    if ui
                        .selectable_label(app.settings.selected_agent == idx, name.clone())
                        .clicked()
                    {
                        app.settings.selected_agent = idx;
                        app.settings.agent_draft = None;
                    }
                }
            });
        if ui.button("+").on_hover_text("Новый профиль").clicked() {
            let name = if app.settings.new_agent_name.trim().is_empty() {
                format!("Профиль {}", app.config.agents.len() + 1)
            } else {
                app.settings.new_agent_name.trim().to_string()
            };
            let profile = AgentProfile::new(name, "", OutputMode::Text);
            app.config.agents.push(profile);
            app.settings.selected_agent = app.config.agents.len() - 1;
            app.settings.agent_draft = None;
            app.settings.new_agent_name.clear();
            app.save_config_now();
        }
        if ui.button("⧉").on_hover_text("Дублировать профиль").clicked() {
            if let Some(source) = app.config.agents.get(app.settings.selected_agent).cloned() {
                let mut copy = source;
                copy.name = format!("{} (копия)", copy.name);
                app.config.agents.push(copy);
                app.settings.selected_agent = app.config.agents.len() - 1;
                app.settings.agent_draft = None;
                app.save_config_now();
            }
        }
        if app.config.agents.len() > 1
            && ui.button("✕").on_hover_text("Удалить профиль").clicked()
        {
            let removed = app.config.agents.remove(app.settings.selected_agent);
            if app.config.active_agent == removed.name {
                app.config.active_agent = app
                    .config
                    .agents
                    .first()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
            }
            app.settings.selected_agent = app
                .settings
                .selected_agent
                .min(app.config.agents.len().saturating_sub(1));
            app.settings.agent_draft = None;
            app.save_config_now();
        }
    });

    ui.add_space(6.0);
    let idx = app.settings.selected_agent;
    let Some(mut draft) = app
        .settings
        .agent_draft
        .clone()
        .or_else(|| app.config.agents.get(idx).cloned())
    else {
        return;
    };

    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Имя").size(12.0));
        if ui
            .add(egui::TextEdit::singleline(&mut draft.name).desired_width(240.0))
            .changed()
        {
            changed = true;
        }
        if ui
            .selectable_label(app.config.active_agent == draft.name, "активный")
            .clicked()
        {
            app.config.active_agent = draft.name.clone();
            changed = true;
        }
    });

    ui.add_space(4.0);
    ui.label(RichText::new("Системный промпт").size(12.0));
    if ui
        .add(
            egui::TextEdit::multiline(&mut draft.system_prompt)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text("Например: Отвечай строго кратко. Только валидный код без пояснений."),
        )
        .changed()
    {
        changed = true;
    }

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Формат вывода").size(12.0));
        egui::ComboBox::from_id_salt("agent_mode")
            .selected_text(RichText::new(draft.output_mode.label()).size(12.0))
            .width(170.0)
            .show_ui(ui, |ui| {
                for mode in OutputMode::all() {
                    if ui
                        .selectable_label(draft.output_mode == mode, mode.label())
                        .clicked()
                    {
                        draft.output_mode = mode;
                        changed = true;
                    }
                }
            });
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("Стоп-слова").size(12.0));
        let mut stop_text = draft.stop.join(", ");
        if ui
            .add(
                egui::TextEdit::singleline(&mut stop_text)
                    .desired_width(300.0)
                    .hint_text("через запятую, напр.: </json>, ###"),
            )
            .changed()
        {
            draft.stop = stop_text
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("Лимит токенов").size(12.0));
        let mut limit = draft.max_tokens.unwrap_or(0) as i32;
        if ui
            .add(egui::DragValue::new(&mut limit).range(0..=131072).speed(8))
            .changed()
        {
            draft.max_tokens = if limit <= 0 { None } else { Some(limit as u32) };
            changed = true;
        }
        ui.label(RichText::new("0 — из настроек").size(10.0).color(MUTED));

        ui.add_space(12.0);
        ui.label(RichText::new("Температура").size(12.0));
        let mut temp = draft.temperature.unwrap_or(-1.0);
        if ui
            .add(egui::DragValue::new(&mut temp).range(-1.0..=2.0).speed(0.01))
            .changed()
        {
            draft.temperature = if temp < 0.0 { None } else { Some(temp) };
            changed = true;
        }
        ui.label(RichText::new("-1 — из настроек").size(10.0).color(MUTED));
    });

    if draft.output_mode == OutputMode::Json {
        ui.label(
            RichText::new("Будет отправлен response_format: {\"type\":\"json_object\"}")
                .size(10.0)
                .color(YELLOW),
        );
    }

    if changed {
        app.settings.agent_draft = Some(draft.clone());
    }

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button("Сохранить профиль").clicked() {
            if let Some(existing) = app.config.agents.get_mut(idx) {
                let was_active = app.config.active_agent == existing.name;
                *existing = draft.clone();
                if was_active {
                    app.config.active_agent = draft.name.clone();
                }
            } else {
                app.config.agents.push(draft.clone());
            }
            app.settings.agent_draft = None;
            app.save_config_now();
            app.settings.status_message = Some((format!("Профиль «{}» сохранён", draft.name), true));
        }
        if app.settings.agent_draft.is_some() && ui.button("Отменить изменения").clicked() {
            app.settings.agent_draft = None;
        }
    });
}

fn data_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Очистка и порядок");

    let chats_size = storage::dir_size(&app.paths.chats_dir());
    let logs_size = storage::dir_size(&app.paths.logs_dir());
    let data_size = storage::dir_size(&app.paths.data_dir());
    let chats_count = app.index.len();
    let empty_count = app
        .index
        .iter()
        .filter(|c| c.messages == 0)
        .count();

    egui::Grid::new("data_grid")
        .num_columns(2)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            ui.label(RichText::new("Диалоги").size(12.0).color(MUTED));
            ui.label(
                RichText::new(format!(
                    "{chats_count} шт. · {}",
                    storage::human_size(chats_size)
                ))
                .size(12.0),
            );
            ui.end_row();
            ui.label(RichText::new("Логи").size(12.0).color(MUTED));
            ui.label(
                RichText::new(storage::human_size(logs_size))
                    .size(12.0),
            );
            ui.end_row();
            ui.label(RichText::new("Всего в ./data/").size(12.0).color(MUTED));
            ui.label(
                RichText::new(storage::human_size(data_size))
                    .size(12.0)
                    .color(ACCENT),
            );
            ui.end_row();
            ui.label(RichText::new("Пустые диалоги").size(12.0).color(MUTED));
            ui.label(RichText::new(format!("{empty_count} шт.")).size(12.0));
            ui.end_row();
        });

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if ui.button("🧹 Очистить логи").clicked() {
            match storage::clear_logs(&app.paths) {
                Ok(count) => {
                    app.settings.status_message =
                        Some((format!("Удалено файлов логов: {count}"), true));
                }
                Err(err) => {
                    app.settings.status_message =
                        Some((format!("Не удалось очистить логи: {err}"), false));
                }
            }
        }
        if !app.settings.confirm_clear_empty {
            if ui
                .add_enabled(empty_count > 0, egui::Button::new("Очистить пустые чаты"))
                .clicked()
            {
                app.settings.confirm_clear_empty = true;
            }
        } else {
            if ui
                .button(RichText::new("Точно удалить пустые?").color(YELLOW))
                .clicked()
            {
                let ids: Vec<String> = app
                    .index
                    .iter()
                    .filter(|c| c.messages == 0)
                    .map(|c| c.id.clone())
                    .collect();
                let count = app.delete_chats(&ids);
                app.settings.status_message =
                    Some((format!("Удалено пустых чатов: {count}"), true));
                app.settings.confirm_clear_empty = false;
            }
            if ui.button("Отмена").clicked() {
                app.settings.confirm_clear_empty = false;
            }
        }
    });

    ui.add_space(6.0);
    if !app.settings.confirm_delete_all {
        if ui
            .button(RichText::new("🗑 Удалить все чаты").color(RED))
            .clicked()
        {
            app.settings.confirm_delete_all = true;
        }
    } else {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Удалить все {chats_count} диалогов ({})?",
                    storage::human_size(chats_size)
                ))
                .size(12.0)
                .color(RED),
            );
            if ui.button(RichText::new("Да, удалить").color(RED)).clicked() {
                let count = app.delete_all_chats();
                app.settings.status_message = Some((format!("Удалено чатов: {count}"), true));
                app.settings.confirm_delete_all = false;
            }
            if ui.button("Отмена").clicked() {
                app.settings.confirm_delete_all = false;
            }
        });
    }

    ui.add_space(10.0);
    ui.label(
        RichText::new(format!("Данные Solo: {}", app.paths.data_dir().display()))
            .size(10.5)
            .color(MUTED),
    );
    ui.label(
        RichText::new("Портативный режим: всё хранится рядом с solo.exe, система не затрагивается.")
            .size(10.5)
            .color(MUTED),
    );
}

fn about_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    ui.label(RichText::new("Solo").size(22.0).strong().color(TEXT));
    ui.label(
        RichText::new(env!("CARGO_PKG_VERSION"))
            .size(12.0)
            .monospace()
            .color(MUTED),
    );
    ui.add_space(6.0);
    ui.label(
        RichText::new(
            "Сверхлёгкий локальный ИИ-движок, CLI-агент и автономный планировщик задач. \
             Без облаков, подписок и Electron.",
        )
        .size(12.0)
        .color(TEXT),
    );
    ui.add_space(10.0);
    ui.label(RichText::new("Портативная структура").size(12.0).color(ACCENT));
    ui.label(
        RichText::new(format!("Корень: {}", app.paths.root.display()))
            .size(11.0)
            .monospace()
            .color(MUTED),
    );
    ui.label(
        RichText::new("• ./llama/ — бинарники llama.cpp")
            .size(11.0)
            .color(MUTED),
    );
    ui.label(
        RichText::new("• ./models/ — .gguf модели (в т.ч. многофайловые)")
            .size(11.0)
            .color(MUTED),
    );
    ui.label(
        RichText::new("• ./data/ — чаты, задачи, логи, config.toml")
            .size(11.0)
            .color(MUTED),
    );

    ui.add_space(10.0);
    let server = app
        .paths
        .llama_server()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "не найден".to_string());
    ui.label(
        RichText::new(format!("llama-server: {server}"))
            .size(11.0)
            .monospace()
            .color(if app.paths.llama_server().is_some() { MUTED } else { RED }),
    );

    ui.add_space(10.0);
    ui.label(
        RichText::new("Горячие клавиши: Ctrl+N — новый чат · Ctrl+, — настройки · Enter — отправить · Shift+Enter — перенос")
            .size(10.5)
            .color(MUTED),
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Автор: Роман Агафонов").size(11.0).color(MUTED));
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(13.5).strong().color(ACCENT));
    ui.add_space(2.0);
    let _ = (PANEL, PANEL_2, Margin::ZERO);
}