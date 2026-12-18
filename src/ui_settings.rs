//! Окно настроек: модель, железо, профили агентов, очистка данных.

use egui::{Color32, CornerRadius, Margin, RichText, Stroke};

use crate::config::{AgentProfile, OutputMode};
use crate::config::Backend;
use crate::hardware;
use crate::icons::{self, Icon};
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
    Context,
    Voice,
    Data,
    About,
}

impl SettingsTab {
    fn label(&self) -> &'static str {
        match self {
            Self::Model => "Модель и железо",
            Self::Agents => "Агенты",
            Self::Context => "Контекст",
            Self::Voice => "Голос",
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
                    SettingsTab::Context,
                    SettingsTab::Voice,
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
                SettingsTab::Context => context_tab(app, ui),
                SettingsTab::Voice => voice_tab(app, ui),
                SettingsTab::Data => data_tab(app, ui),
                SettingsTab::About => about_tab(app, ui),
            }

            if let Some((message, ok)) = app.settings.status_message.clone() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(crate::wraptext::wrap(
                        &message,
                        72,
                        crate::wraptext::MIN_FRAGMENT,
                    ))
                        .size(11.5)
                        .color(if ok { ACCENT } else { RED }),
                );
            }
        });
    app.settings.open = open;
}

fn model_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    backend_section(app, ui);
    ui.add_space(10.0);
    tools_section(app, ui);
    ui.add_space(10.0);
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
                                if entry.complete { "" } else { "  (неполная)" }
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
        if ui.button("Обновить список").clicked() {
            app.refresh_models();
            app.settings.status_message =
                Some((format!("Найдено моделей: {}", app.models.len()), true));
        }
        if ui.button("Перезапустить сервер").clicked() {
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
            ui.label(
                RichText::new(format!(
                    "0 — авто · ядер: {}",
                    crate::config::cpu_threads_max()
                ))
                .size(10.0)
                .color(MUTED),
            );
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
        if ui.button("Дублировать").on_hover_text("Дублировать профиль").clicked() {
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
            && ui.button("Удалить").on_hover_text("Удалить профиль").clicked()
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
    section(ui, "Структура папок вокруг solo.exe");
    let checks = app.paths.check_structure();
    let broken = checks.iter().filter(|c| !c.is_ok()).count();

    egui::Grid::new("fs_grid")
        .num_columns(3)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            for check in &checks {
                let color = if check.is_ok() {
                    ACCENT
                } else if check.exists {
                    YELLOW
                } else {
                    RED
                };
                ui.label(
                    RichText::new(&check.label)
                        .size(10.5)
                        .monospace()
                        .color(TEXT),
                );
                ui.label(
                    RichText::new(check.status())
                        .size(10.0)
                        .color(color),
                );
                ui.label(
                    RichText::new(truncate(&check.path.display().to_string(), 52))
                        .size(9.5)
                        .color(MUTED),
                )
                .on_hover_text(check.path.display().to_string());
                ui.end_row();
            }
        });

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui
            .button(RichText::new("Пересоздать структуру").size(11.0))
            .on_hover_text("Создать отсутствующие папки и подсказки, не трогая данные")
            .clicked()
        {
            match app.paths.ensure() {
                Ok(()) => {
                    app.settings.status_message =
                        Some(("Структура папок восстановлена".to_string(), true));
                }
                Err(err) => {
                    app.settings.status_message =
                        Some((format!("Не удалось создать папки: {err}"), false));
                }
            }
        }
        if broken > 0 {
            ui.label(
                RichText::new(format!("{broken} проблем(ы)"))
                    .size(10.0)
                    .color(RED),
            );
        } else {
            ui.label(RichText::new("всё на месте").size(10.0).color(ACCENT));
        }
        if ui
            .button(RichText::new("Открыть папку").size(11.0))
            .on_hover_text("Показать корень приложения в проводнике")
            .clicked()
        {
            open_in_file_manager(&app.paths.root);
        }
    });
    ui.label(
        RichText::new(format!("Корень: {}", app.paths.root.display()))
            .size(9.5)
            .monospace()
            .color(MUTED),
    );

    ui.add_space(10.0);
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
        if ui.button("Очистить логи").clicked() {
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
            .button(RichText::new("Удалить все чаты").color(RED))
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
        RichText::new(format!("v{} · стабильный релиз", env!("CARGO_PKG_VERSION")))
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

/// Тумблер CPU/GPU и ручные лимиты памяти.
fn backend_section(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Движок: CPU или GPU");

    let hw = hardware::detect();
    let cpu_available = app.paths.llama_server_for(Backend::Cpu).is_some();
    let gpu_available = app.paths.llama_server_for(Backend::Gpu).is_some();

    let mut new_backend = app.config.backend;
    ui.horizontal(|ui| {
        for backend in Backend::all() {
            let available = match backend {
                Backend::Cpu => cpu_available,
                Backend::Gpu => gpu_available,
            };
            let active = app.config.backend == backend;
            let _icon = match backend {
                Backend::Cpu => Icon::Cpu,
                Backend::Gpu => Icon::Gpu,
            };
            let fill = if active { PANEL_3 } else { Color32::TRANSPARENT };
            let color = if !available {
                MUTED
            } else if active {
                TEXT
            } else {
                MUTED
            };
            let button = egui::Button::new(
                RichText::new(backend.label())
                    .size(13.0)
                    .strong()
                    .color(color),
            )
            .fill(fill)
            .stroke(Stroke::new(
                1.0_f32,
                if active { ACCENT } else { BORDER },
            ))
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(96.0, 30.0));
            let response = ui.add_enabled(available, button);
            if available && response.clicked() {
                new_backend = backend;
            }
            let tooltip = if available {
                format!("Использовать ./llama/{}/", backend.folder())
            } else {
                format!(
                    "Не найдено ./llama/{}/ — положите бинарники llama.cpp туда",
                    backend.folder()
                )
            };
            let _ = icons::draw;
            response.on_hover_text(tooltip);
            ui.add_space(4.0);
        }

        ui.add_space(8.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
        icons::draw(
            ui.painter(),
            match app.config.backend {
                Backend::Cpu => Icon::Cpu,
                Backend::Gpu => Icon::Gpu,
            },
            rect,
            ACCENT,
            1.5,
        );
        ui.label(
            RichText::new(format!(
                "{} · {}",
                app.config.backend.label(),
                hardware::summary()
            ))
            .size(10.5)
            .color(MUTED),
        );
    });

    if new_backend != app.config.backend {
        app.config.backend = new_backend;
        app.save_config_now();
        app.request_restart();
    }

    // Подсказка о раскладке папок.
    ui.label(
        RichText::new(format!(
            "llama/cpu: {}   ·   llama/gpu: {}",
            if cpu_available { "найден" } else { "нет" },
            if gpu_available { "найден" } else { "нет" }
        ))
        .size(10.0)
        .color(MUTED),
    );

    ui.add_space(8.0);
    section(ui, "Лимиты памяти");

    let mut dirty = false;

    // VRAM: слайдер ограничен реальным объёмом, если он известен.
    ui.horizontal(|ui| {
        ui.label(RichText::new("Лимит GPU").size(12.0));
        let max_mib = if hw.vram_bytes > 0 {
            hw.vram_mib() as u32
        } else {
            24576
        };
        let mut value = app.config.vram_limit_mib;
        let slider = egui::Slider::new(&mut value, 0..=max_mib.max(1024))
            .suffix(" МиБ")
            .custom_formatter(|n, _| {
                if n <= 0.0 {
                    "авто".to_string()
                } else {
                    format!("{:.0} МиБ", n)
                }
            });
        if ui.add(slider).changed() {
            app.config.vram_limit_mib = value;
            dirty = true;
        }
        if ui
            .button("авто")
            .on_hover_text("Определить по данным системы")
            .clicked()
        {
            app.config.vram_limit_mib = 0;
            dirty = true;
        }
    });
    ui.label(
        RichText::new(if hw.vram_bytes > 0 {
            format!(
                "Доступно видеопамяти: {} МиБ. Лимит ограничивает --fit llama.cpp.",
                hw.vram_mib()
            )
        } else {
            "Объём VRAM не определён — оставьте «авто», llama.cpp подберёт сам.".to_string()
        })
        .size(10.0)
        .color(MUTED),
    );

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Лимит RAM").size(12.0));
        let max_mib = if hw.ram_bytes > 0 {
            hw.ram_mib() as u32
        } else {
            65536
        };
        let mut value = app.config.ram_limit_mib;
        let slider = egui::Slider::new(&mut value, 0..=max_mib.max(2048))
            .suffix(" МиБ")
            .custom_formatter(|n, _| {
                if n <= 0.0 {
                    "авто".to_string()
                } else {
                    format!("{:.0} МиБ", n)
                }
            });
        if ui.add(slider).changed() {
            app.config.ram_limit_mib = value;
            dirty = true;
        }
        if ui
            .button("авто")
            .on_hover_text("Половина доступной памяти")
            .clicked()
        {
            app.config.ram_limit_mib = 0;
            dirty = true;
        }
    });
    ui.label(
        RichText::new(if hw.ram_bytes > 0 {
            format!(
                "Всего RAM: {} МиБ, свободно {} МиБ. Лимит задаёт бюджет под веса и KV-кэш.",
                hw.ram_mib(),
                hw.ram_available / 1024 / 1024
            )
        } else {
            "Объём RAM не определён — действует режим «авто».".to_string()
        })
        .size(10.0)
        .color(MUTED),
    );

    ui.add_space(4.0);
    if ui
        .checkbox(
            &mut app.config.use_mlock,
            RichText::new("Держать модель в RAM без свопа (--mlock) — экспериментально").size(11.5),
        )
        .on_hover_text("Внимание: на Windows llama.cpp часто не может залочить память и падает при загрузке модели. Включайте только если уверены.")
        .changed()
    {
        dirty = true;
    }

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui
            .button("Сбросить лимиты")
            .on_hover_text("Вернуть авто-режим для GPU и RAM")
            .clicked()
        {
            app.config.vram_limit_mib = 0;
            app.config.ram_limit_mib = 0;
            app.config.use_mlock = false;
            dirty = true;
        }
        if ui
            .button("Подставить рекомендованные")
            .on_hover_text("90% VRAM и половина свободной RAM")
            .clicked()
        {
            app.config.vram_limit_mib = hw.default_vram_limit_mib();
            app.config.ram_limit_mib = hw.default_ram_limit_mib();
            dirty = true;
        }
    });

    if dirty {
        app.save_config_now();
    }
}

/// Инструменты модели: список ./tools/ и переключатель.
fn tools_section(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Инструменты модели (./tools/)");

    let mut changed = ui
        .checkbox(
            &mut app.config.tools_enabled,
            RichText::new("Разрешить модели вызывать инструменты").size(11.5),
        )
        .on_hover_text(
            "Поиск и чтение работают в обоих корнях; файловые инструменты \
             (create_file, edit_file, delete_file, mkdir, list_dir) пишут только в workspace",
        )
        .changed();

    // Файловые операции: видно, куда именно они пишут.
    let has_ws = app.current_roots().has_workspace();
    ui.label(
        RichText::new(if has_ws {
            format!(
                "Файловые инструменты: {}",
                app.current_roots()
                    .workspace
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
            )
        } else {
            "Файловые инструменты недоступны: workspace не задан".to_string()
        })
        .size(10.0)
        .color(if has_ws { ACCENT } else { YELLOW }),
    );
    ui.label(
        RichText::new(format!(
            "Журнал операций: {}",
            app.paths.logs_dir().join("files.log").display()
        ))
        .size(9.5)
        .color(MUTED),
    );

    ui.horizontal(|ui| {
        if ui.button("Обновить список").clicked() {
            app.tools.reload();
        }
        ui.label(
            RichText::new(format!(
                "{} инструмент(ов) · {}",
                app.tools.enabled_specs().len(),
                app.paths.tools_dir().display()
            ))
            .size(10.0)
            .color(MUTED),
        );
    });

    if app.tools.specs.is_empty() {
        ui.label(
            RichText::new("Спецификации не найдены — они создадутся при первом запуске.")
                .size(10.5)
                .color(MUTED),
        );
    } else {
        let specs: Vec<(String, String, bool)> = app
            .tools
            .specs
            .iter()
            .map(|s| (s.name.clone(), s.description.clone(), s.enabled))
            .collect();
        let mut toggled: Option<(String, bool)> = None;
        egui::ScrollArea::vertical()
            .id_salt("tools_list")
            .max_height(170.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (name, description, enabled) in &specs {
                    let mut value = *enabled;
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(&mut value, RichText::new(name).size(11.5).monospace())
                            .on_hover_text(description)
                            .changed()
                        {
                            toggled = Some((name.clone(), value));
                        }
                        ui.label(
                            RichText::new(crate::ui::truncate(description, 68))
                                .size(10.0)
                                .color(MUTED),
                        );
                    });
                }
            });
        if let Some((name, value)) = toggled {
            app.tools.set_enabled(&name, value);
            changed = true;
        }
    }

    if changed {
        app.save_config_now();
    }
}

/// Вкладка «Контекст»: слежка за лимитами, порог автосжатия, журнал токенов.
fn context_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Слежка за контекстом");
    let mut changed = false;

    section(ui, "Пайплайн агента (A–F)");
    if ui
        .checkbox(
            &mut app.config.pipeline_enabled,
            RichText::new("Обязательный цикл: декомпозиция → инструменты → план → исполнение")
                .size(11.5),
        )
        .on_hover_text(
            "Агент не действует, пока не пройдёт этапы A–D. Если инструментов не хватает, \
             работа останавливается на этапе C и он сообщает, чего именно не хватает",
        )
        .changed()
    {
        changed = true;
    }
    if ui
        .checkbox(
            &mut app.config.show_plan_before_run,
            RichText::new("Показывать план перед исполнением").size(11.5),
        )
        .on_hover_text("План этапов появляется над чатом и ждёт подтверждения кнопкой")
        .changed()
    {
        changed = true;
    }
    if let Some(state) = app.current_task().cloned() {
        ui.label(
            RichText::new(format!(
                "Текущая задача: {} · этапов {}/{} · {}",
                crate::taskstate::one_line(&state.task, 60),
                state.progress().0,
                state.progress().1,
                state.status.label()
            ))
            .size(10.5)
            .color(MUTED),
        )
        .on_hover_text(state.summary());
    } else {
        ui.label(
            RichText::new("Состояния задачи для этого чата пока нет")
                .size(10.5)
                .color(MUTED),
        );
    }
    ui.label(
        RichText::new(format!(
            "Состояние хранится в {} и переживает автосжатие контекста.",
            app.paths.data_dir().join("task_states.json").display()
        ))
        .size(9.5)
        .color(MUTED),
    );
    ui.add_space(8.0);

    if ui
        .checkbox(
            &mut app.config.context_watch,
            RichText::new("Следить за лимитами контекста").size(11.5),
        )
        .on_hover_text("Показывать заполнение контекстного окна активной модели")
        .changed()
    {
        changed = true;
    }

    let stats = app
        .current_chat()
        .as_ref()
        .map(|chat| crate::context::ContextStats::measure(&chat.messages, app.config.ctx_size))
        .unwrap_or(crate::context::ContextStats {
            tokens: 0,
            limit: app.config.ctx_size,
            percent: 0.0,
            fill: crate::context::Fill::Ok,
        });
    ui.label(
        RichText::new(format!(
            "Сейчас: {} / {} ток. ({:.1}%) — {}",
            stats.tokens,
            stats.limit,
            stats.percent,
            stats.fill.label()
        ))
        .size(10.5)
        .color(match stats.fill {
            crate::context::Fill::Ok => MUTED,
            crate::context::Fill::Warm => YELLOW,
            crate::context::Fill::Danger => RED,
        }),
    );

    ui.add_space(8.0);
    section(ui, "Автосжатие");
    if ui
        .checkbox(
            &mut app.config.context_autocompress,
            RichText::new("Сжимать старую часть диалога автоматически").size(11.5),
        )
        .on_hover_text("Заменяет старые сообщения краткой сводкой, сохраняя последние N")
        .changed()
    {
        changed = true;
    }

    ui.horizontal(|ui| {
        ui.label(RichText::new("Порог сжатия").size(11.5));
        let mut threshold = app.config.compress_threshold;
        if ui
            .add(
                egui::Slider::new(&mut threshold, 30.0..=99.0)
                    .suffix(" %")
                    .fixed_decimals(0)
                    .clamping(egui::SliderClamping::Always),
            )
            .changed()
        {
            app.config.compress_threshold = threshold;
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("Оставлять последних").size(11.5));
        let mut keep = app.config.compress_keep_last as i32;
        if ui
            .add(egui::DragValue::new(&mut keep).range(2..=50).speed(1))
            .changed()
        {
            app.config.compress_keep_last = keep.max(2) as usize;
            changed = true;
        }
        ui.label(RichText::new("сообщений").size(10.0).color(MUTED));
    });

    ui.add_space(8.0);
    section(ui, "Журнал токенов");
    let usage = crate::subagents::read_usage_log(&app.paths, 12);
    if usage.is_empty() {
        ui.label(
            RichText::new("Пока нет записей — они появятся после вызовов субагентов")
                .size(10.0)
                .color(MUTED),
        );
    } else {
        egui::ScrollArea::vertical()
            .id_salt("token_usage")
            .max_height(160.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for line in &usage {
                    ui.label(
                        RichText::new(line)
                            .size(9.5)
                            .monospace()
                            .color(MUTED),
                    );
                }
            });
    }
    ui.label(
        RichText::new(format!(
            "Файл: {}",
            app.paths.logs_dir().join("tokens.log").display()
        ))
        .size(9.5)
        .color(MUTED),
    );

    if changed {
        app.save_config_now();
    }
}

/// Вкладка «Голос»: включение режима, список найденных ONNX-моделей.
fn voice_tab(app: &mut SoloApp, ui: &mut egui::Ui) {
    section(ui, "Голосовой режим");
    let mut changed = false;

    if ui
        .checkbox(
            &mut app.config.voice_enabled,
            RichText::new("Показывать микрофон в окне чата").size(11.5),
        )
        .on_hover_text("Запись с микрофона и распознавание речи в текст")
        .changed()
    {
        changed = true;
    }
    if ui
        .checkbox(
            &mut app.config.voice_output,
            RichText::new("Озвучивать ответы агента").size(11.5),
        )
        .on_hover_text("Синтез речи через TTS-модель или системный голос")
        .changed()
    {
        changed = true;
    }

    ui.add_space(8.0);
    section(ui, "ONNX-рантайм (папка onxx/)");
    // Рантаймы лежат рядом с exe, как llama/: их можно копировать и обновлять.
    let available = crate::onnx::available(&app.paths);
    if available.is_empty() {
        ui.label(
            RichText::new(crate::onnx::install_hint())
                .size(9.5)
                .color(YELLOW),
        );
    } else {
        for runtime in &available {
            let complete = crate::onnx::is_complete(&runtime.dir);
            ui.label(
                RichText::new(format!(
                    "{} · {}{}",
                    runtime.provider.label(),
                    runtime.dir.display(),
                    if complete { "" } else { "  (неполный набор файлов)" }
                ))
                .size(9.5)
                .monospace()
                .color(if complete { ACCENT } else { YELLOW }),
            );
        }
        let detected = crate::onnx::detect(&app.paths);
        match detected {
            Some(rt) => {
                ui.label(
                    RichText::new(format!(
                        "Будет использован: {}{}",
                        rt.provider.label(),
                        if rt.provider == crate::onnx::Provider::Cuda {
                            " (найдена NVIDIA)"
                        } else {
                            ""
                        }
                    ))
                    .size(10.0)
                    .color(ACCENT),
                );
            }
            None => {
                ui.label(
                    RichText::new("Ни один набор не полон — см. подсказку ниже")
                        .size(9.5)
                        .color(YELLOW),
                );
            }
        }
    }

    ui.add_space(8.0);
    section(ui, "Модели (models_voice/)");
    ui.horizontal(|ui| {
        if ui.button("Обновить список").clicked() {
            app.voice_models = crate::voice::VoiceModels::scan(&app.paths);
        }
    });

    // STT: выбор конкретной модели из папки.
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("STT").size(11.0));
        let current = if app.config.voice_stt_model.trim().is_empty() {
            "первая найденная".to_string()
        } else {
            truncate(&app.config.voice_stt_model, 34)
        };
        egui::ComboBox::from_id_salt("voice_stt_model")
            .selected_text(RichText::new(current).size(11.0))
            .width(300.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        app.config.voice_stt_model.is_empty(),
                        "первая найденная",
                    )
                    .clicked()
                {
                    app.config.voice_stt_model.clear();
                    changed = true;
                }
                for path in &app.voice_models.stt {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ui
                        .selectable_label(app.config.voice_stt_model == name, &name)
                        .clicked()
                    {
                        app.config.voice_stt_model = name;
                        changed = true;
                    }
                }
            });
    });
    if app.voice_models.stt.is_empty() {
        ui.label(
            RichText::new(format!(
                "  пусто: положите *.onnx в {}",
                app.paths
                    .voice_models_root()
                    .join("voice_to_text")
                    .display()
            ))
            .size(9.5)
            .color(MUTED),
        );
    }

    // TTS: выбор конкретной модели.
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("TTS").size(11.0));
        let current = if app.config.voice_tts_model.trim().is_empty() {
            "первая найденная".to_string()
        } else {
            truncate(&app.config.voice_tts_model, 34)
        };
        egui::ComboBox::from_id_salt("voice_tts_model")
            .selected_text(RichText::new(current).size(11.0))
            .width(300.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        app.config.voice_tts_model.is_empty(),
                        "первая найденная",
                    )
                    .clicked()
                {
                    app.config.voice_tts_model.clear();
                    changed = true;
                }
                for path in &app.voice_models.tts {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ui
                        .selectable_label(app.config.voice_tts_model == name, &name)
                        .clicked()
                    {
                        app.config.voice_tts_model = name;
                        changed = true;
                    }
                }
            });
    });
    if app.voice_models.tts.is_empty() {
        ui.label(
            RichText::new(format!(
                "  пусто: положите *.onnx в {}",
                app.paths.voice_models_root().join("speach").display()
            ))
            .size(9.5)
            .color(MUTED),
        );
    }

    // Голос озвучки: системный или из списка.
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Язык распознавания").size(11.0));
        let current = if app.config.voice_stt_language.trim().is_empty() {
            "ru (русский)".to_string()
        } else {
            app.config.voice_stt_language.clone()
        };
        egui::ComboBox::from_id_salt("voice_stt_language")
            .selected_text(RichText::new(current).size(11.0))
            .width(220.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        app.config.voice_stt_language.is_empty(),
                        "ru (русский)",
                    )
                    .clicked()
                {
                    app.config.voice_stt_language.clear();
                    changed = true;
                }
                for (code, label) in [
                    ("ru", "ru — русский"),
                    ("en", "en — английский"),
                    ("de", "de — немецкий"),
                    ("fr", "fr — французский"),
                    ("auto", "auto — автоопределение"),
                ] {
                    if ui
                        .selectable_label(app.config.voice_stt_language == code, label)
                        .clicked()
                    {
                        app.config.voice_stt_language = code.to_string();
                        changed = true;
                    }
                }
            });
        ui.label(
            RichText::new("whisper точнее, когда язык задан явно")
                .size(9.0)
                .color(MUTED),
        );
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Голос").size(11.0));
        let current = if app.config.voice_tts_voice.trim().is_empty() {
            "системный по умолчанию".to_string()
        } else {
            app.config.voice_tts_voice.clone()
        };
        egui::ComboBox::from_id_salt("voice_tts_voice")
            .selected_text(RichText::new(current).size(11.0))
            .width(300.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        app.config.voice_tts_voice.is_empty(),
                        "системный по умолчанию",
                    )
                    .clicked()
                {
                    app.config.voice_tts_voice.clear();
                    changed = true;
                }
                for voice in &app.voice_voices {
                    if ui
                        .selectable_label(app.config.voice_tts_voice == *voice, voice)
                        .clicked()
                    {
                        app.config.voice_tts_voice = voice.clone();
                        changed = true;
                    }
                }
            });
        if ui
            .button(RichText::new("Найти голоса").size(9.5))
            .on_hover_text("Спросить систему, какие голоса установлены")
            .clicked()
        {
            app.voice_voices = crate::audio::system_voices();
        }
    });

    // Как именно работает голос на этой машине.
    ui.add_space(6.0);
    let engine = crate::voice::engine_summary(&app.paths);
    ui.label(
        RichText::new(engine)
            .size(9.5)
            .color(MUTED),
    );

    if let Some(message) = &app.voice_status.message {
        ui.add_space(4.0);
        ui.label(
            RichText::new(message)
                .size(10.0)
                .color(if app.voice_status.is_error { RED } else { MUTED }),
        );
    }

    if changed {
        app.save_config_now();
    }
}


/// Открывает папку в системном файловом менеджере.
fn open_in_file_manager(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg(path.as_os_str())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path.as_os_str()).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(path.as_os_str())
            .spawn();
    }
}
