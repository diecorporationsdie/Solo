//! Вкладка «Задачи»: список задач, статусы и редактор.

use egui::{Color32, CornerRadius, Margin, RichText, Stroke};

use crate::config::OutputMode;
use crate::tasks::{self, RunState, ScheduleTrigger, TaskAction, TaskDefinition, TaskStore};
use crate::ui::{pretty_model, truncate, SoloApp, ACCENT, BORDER, MUTED, PANEL_2, PANEL_3, RED, TEXT, YELLOW};

/// Состояние редактора задачи.
pub struct TaskEditor {
    pub open: bool,
    pub draft: Option<TaskDefinition>,
    pub is_new: bool,
    pub error: Option<String>,
    pub confirm_delete: Option<String>,
    /// Индекс типа расписания: 0 — интервал, 1 — ежедневно, 2 — cron, 3 — вручную.
    pub schedule_kind: usize,
    pub interval_value: u64,
    pub interval_unit: usize,
    pub daily_hour: u8,
    pub daily_minute: u8,
    pub cron_expr: String,
    pub save_to_chat: bool,
    pub chat_title: String,
    pub save_to_file: bool,
    pub file_path: String,
    pub file_append: bool,
}

impl Default for TaskEditor {
    fn default() -> Self {
        Self {
            open: false,
            draft: None,
            is_new: true,
            error: None,
            confirm_delete: None,
            schedule_kind: 3,
            interval_value: 30,
            interval_unit: 1,
            daily_hour: 9,
            daily_minute: 0,
            cron_expr: "0 9 * * *".to_string(),
            save_to_chat: true,
            chat_title: String::new(),
            save_to_file: false,
            file_path: "data/out/{{date}}-result.md".to_string(),
            file_append: false,
        }
    }
}

impl TaskEditor {
    fn load(&mut self, task: &TaskDefinition, is_new: bool) {
        self.open = true;
        self.is_new = is_new;
        self.draft = Some(task.clone());
        self.error = None;
        self.schedule_kind = match &task.schedule {
            ScheduleTrigger::Interval { .. } => 0,
            ScheduleTrigger::DailyAt { .. } => 1,
            ScheduleTrigger::Cron { .. } => 2,
            ScheduleTrigger::Manual => 3,
        };
        if let ScheduleTrigger::Interval { seconds } = &task.schedule {
            if seconds % 3600 == 0 {
                self.interval_value = (seconds / 3600).max(1);
                self.interval_unit = 2;
            } else if seconds % 60 == 0 {
                self.interval_value = (seconds / 60).max(1);
                self.interval_unit = 1;
            } else {
                self.interval_value = *seconds;
                self.interval_unit = 0;
            }
        }
        if let ScheduleTrigger::DailyAt { hour, minute } = &task.schedule {
            self.daily_hour = *hour;
            self.daily_minute = *minute;
        }
        if let ScheduleTrigger::Cron { expr } = &task.schedule {
            self.cron_expr = expr.clone();
        }

        self.save_to_chat = task
            .actions
            .iter()
            .any(|a| matches!(a, TaskAction::SaveToChat { .. }));
        self.save_to_file = task
            .actions
            .iter()
            .any(|a| matches!(a, TaskAction::SaveToFile { .. }));
        for action in &task.actions {
            match action {
                TaskAction::SaveToChat { title, .. } => self.chat_title = title.clone(),
                TaskAction::SaveToFile { path, append } => {
                    self.file_path = path.clone();
                    self.file_append = *append;
                }
            }
        }
    }

    fn build_schedule(&self) -> ScheduleTrigger {
        match self.schedule_kind {
            0 => {
                let mult = match self.interval_unit {
                    0 => 1,
                    1 => 60,
                    2 => 3600,
                    _ => 86400,
                };
                ScheduleTrigger::Interval {
                    seconds: (self.interval_value.max(1) * mult).max(5),
                }
            }
            1 => ScheduleTrigger::DailyAt {
                hour: self.daily_hour.min(23),
                minute: self.daily_minute.min(59),
            },
            2 => ScheduleTrigger::Cron {
                expr: self.cron_expr.clone(),
            },
            _ => ScheduleTrigger::Manual,
        }
    }

    fn build_actions(&self) -> Vec<TaskAction> {
        let mut actions = Vec::new();
        if self.save_to_chat {
            actions.push(TaskAction::SaveToChat {
                title: self.chat_title.trim().to_string(),
                chat_id: None,
            });
        }
        if self.save_to_file {
            actions.push(TaskAction::SaveToFile {
                path: self.file_path.trim().to_string(),
                append: self.file_append,
            });
        }
        actions
    }
}

pub fn show(app: &mut SoloApp, ctx: &egui::Context) {
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(crate::ui::BG)
                .inner_margin(Margin::symmetric(16, 12)),
        )
        .show(ctx, |ui| {
            header(app, ui);
            ui.add_space(8.0);
            list(app, ui);
        });

    editor_window(app, ctx);
}

fn header(app: &mut SoloApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Задачи").size(17.0).strong().color(TEXT));
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!("{}", app.task_state.tasks.len()))
                .size(11.0)
                .color(MUTED),
        );
        if let Some(running) = &app.task_state.running {
            ui.spinner();
            let name = app
                .task_state
                .tasks
                .iter()
                .find(|t| &t.id == running)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| running.clone());
            ui.label(
                RichText::new(format!("выполняется: {name}"))
                    .size(11.0)
                    .color(YELLOW),
            );
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let create = egui::Button::new(
                RichText::new("+  Создать задачу").size(12.5).color(TEXT),
            )
            .fill(PANEL_3)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(6));
            if ui.add(create).clicked() {
                let default_model = app.config.model.clone();
                let task = TaskDefinition::new(
                    format!("Задача {}", app.task_state.tasks.len() + 1),
                    "",
                    default_model,
                );
                app.editor.load(&task, true);
            }
            if crate::icons::toolbar_button(
                ui,
                crate::icons::Icon::Refresh,
                22.0,
                TEXT,
                "Перечитать tasks.toml",
            )
            .clicked()
            {
                if let Some(engine) = &app.core.tasks {
                    engine.reload();
                }
            }
        });
    });

    if let Some(err) = &app.task_state.last_error {
        ui.label(RichText::new(err).size(11.0).color(RED));
    }
}

fn list(app: &mut SoloApp, ui: &mut egui::Ui) {
    let tasks = app.task_state.tasks.clone();
    if tasks.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("Пока нет задач")
                    .size(16.0)
                    .strong()
                    .color(MUTED),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Задача — это промпт по расписанию: отчёт, сводка, автосохранение в файл.",
                )
                .size(11.5)
                .color(MUTED),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("Например: ежедневно в 09:00 модель q4_k_m пишет сводку в data/out/.")
                    .size(11.0)
                    .color(MUTED),
            );
        });
        return;
    }

    let mut run_now: Option<String> = None;
    let mut edit: Option<TaskDefinition> = None;
    let mut remove: Option<String> = None;
    let mut toggle: Option<(String, bool)> = None;

    egui::ScrollArea::vertical()
        .id_salt("tasks_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for task in &tasks {
                let frame = egui::Frame::new()
                    .fill(PANEL_2)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 10))
                    .stroke(Stroke::new(1.0_f32, BORDER));
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let mut enabled = task.enabled;
                        if ui.checkbox(&mut enabled, "").changed() {
                            toggle = Some((task.id.clone(), enabled));
                        }
                        ui.label(
                            RichText::new(truncate(&task.name, 46))
                                .size(14.0)
                                .strong()
                                .color(TEXT),
                        );
                        ui.add_space(8.0);
                        status_badge(ui, task);

                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if crate::icons::toolbar_button(
                                    ui,
                                    crate::icons::Icon::Trash,
                                    22.0,
                                    RED,
                                    "Удалить задачу",
                                )
                                .clicked()
                                {
                                    remove = Some(task.id.clone());
                                }
                                if crate::icons::toolbar_button(
                                    ui,
                                    crate::icons::Icon::Edit,
                                    22.0,
                                    TEXT,
                                    "Редактировать",
                                )
                                .clicked()
                                {
                                    edit = Some(task.clone());
                                }
                                let running =
                                    app.task_state.running.as_deref() == Some(task.id.as_str());
                                if ui
                                    .add_enabled(
                                        !running,
                                        egui::Button::new(
                                            RichText::new("Сейчас")
                                                .size(12.0)
                                                .color(if running { MUTED } else { ACCENT }),
                                        ),
                                    )
                                    .on_hover_text("Запустить немедленно")
                                    .clicked()
                                {
                                    run_now = Some(task.id.clone());
                                }
                            },
                        );
                    });

                    ui.horizontal_wrapped(|ui| {
                        meta(ui, "модель", &{
                            if task.model.trim().is_empty() {
                                "модель чата".to_string()
                            } else {
                                pretty_model(&task.model)
                            }
                        });
                        meta(ui, "расписание", &task.schedule.describe());
                        meta(ui, "последний", &task.last_run_label());
                        meta(ui, "следующий", &task.next_run_label());
                    });

                    if !task.last_message.is_empty() {
                        ui.label(
                            RichText::new(truncate(&task.last_message, 160))
                                .size(11.0)
                                .color(MUTED),
                        );
                    }
                    if let Some(last) = task.history.first() {
                        ui.label(
                            RichText::new(format!(
                                "история: {} запусков · последний {} ток. · {:.1} ток/с",
                                task.history.len(),
                                last.tokens,
                                last.tok_per_sec
                            ))
                            .size(10.0)
                            .color(MUTED),
                        );
                    }
                });
                ui.add_space(6.0);
            }
        });

    if let Some((id, enabled)) = toggle {
        update_store(app, |store| {
            if let Some(task) = store.get_mut(&id) {
                task.enabled = enabled;
                task.refresh_next_run(chrono::Local::now());
            }
        });
    }
    if let Some(id) = run_now {
        if let Some(engine) = &app.core.tasks {
            engine.run_now(id);
            app.settings_pulse("Задача запущена", true);
        } else {
            app.settings_pulse("Планировщик недоступен", false);
        }
    }
    if let Some(task) = edit {
        app.editor.load(&task, false);
    }
    if let Some(id) = remove {
        app.editor.confirm_delete = Some(id);
    }

    // Подтверждение удаления без лишних диалогов: Shift+клик по корзине удаляет сразу,
    // поэтому здесь только мягкое подтверждение для обычного клика.
    if let Some(id) = app.editor.confirm_delete.clone() {
        egui::Window::new("Удалить задачу?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.label(RichText::new("Задача будет удалена без возможности отмены.").size(12.0));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Удалить").color(RED)).clicked() {
                        update_store(app, |store| {
                            store.remove(&id);
                        });
                        app.editor.confirm_delete = None;
                    }
                    if ui.button("Отмена").clicked() {
                        app.editor.confirm_delete = None;
                    }
                });
            });
    }
}

fn status_badge(ui: &mut egui::Ui, task: &TaskDefinition) {
    let (color, label) = if !task.enabled {
        (MUTED, "выкл".to_string())
    } else {
        match task.last_state {
            RunState::Never => (MUTED, "новая".to_string()),
            RunState::Running => (YELLOW, "выполняется".to_string()),
            RunState::Success => (ACCENT, "успех".to_string()),
            RunState::Failed => (RED, "ошибка".to_string()),
        }
    };
    let frame = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            28,
        ))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90)));
    frame.show(ui, |ui| {
        ui.label(RichText::new(label).size(10.5).color(color));
    });
}

fn meta(ui: &mut egui::Ui, key: &str, value: &str) {
    ui.label(RichText::new(format!("{key}:")).size(10.5).color(MUTED));
    ui.label(
        RichText::new(truncate(value, 44))
            .size(10.5)
            .monospace()
            .color(TEXT),
    );
    ui.add_space(10.0);
}

fn update_store(app: &mut SoloApp, f: impl FnOnce(&mut TaskStore)) {
    let Some(engine) = &app.core.tasks else {
        return;
    };
    let store = engine.store();
    if let Ok(mut store) = store.lock() {
        f(&mut store);
        if let Err(err) = store.save() {
            eprintln!("Solo: не удалось сохранить tasks.toml: {err}");
        }
    }
    engine.reload();
    app.task_state = engine.state();
}

fn editor_window(app: &mut SoloApp, ctx: &egui::Context) {
    if !app.editor.open {
        return;
    }
    let Some(mut draft) = app.editor.draft.clone() else {
        app.editor.open = false;
        return;
    };

    let mut open = app.editor.open;
    let mut close = false;
    let mut save = false;

    egui::Window::new(if app.editor.is_new {
        "Новая задача"
    } else {
        "Задача"
    })
    .open(&mut open)
    .default_size([640.0, 620.0])
    .min_size([520.0, 420.0])
    .resizable(true)
    .collapsible(false)
    .show(ctx, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("task_editor_scroll")
            .auto_shrink([false, false])
            .max_height(ui.available_height())
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Название").size(12.0));
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.name)
                            .desired_width(320.0)
                            .hint_text("Например: Утренняя сводка"),
                    );
                    ui.checkbox(&mut draft.enabled, RichText::new("включена").size(11.5));
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Модель").size(12.0));
                    let label = if draft.model.trim().is_empty() {
                        "модель чата".to_string()
                    } else {
                        pretty_model(&draft.model)
                    };
                    egui::ComboBox::from_id_salt("task_model")
                        .selected_text(RichText::new(truncate(&label, 40)).size(12.0))
                        .width(320.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(draft.model.is_empty(), "модель чата")
                                .clicked()
                            {
                                draft.model.clear();
                            }
                            for entry in &app.models {
                                let text = format!("{} · {}", entry.label(), crate::models::human_size(entry.size));
                                if ui
                                    .selectable_label(draft.model == entry.name, text)
                                    .clicked()
                                {
                                    draft.model = entry.name.clone();
                                }
                            }
                        });
                    if app.models.is_empty() {
                        ui.label(RichText::new("нет .gguf").size(10.0).color(RED));
                    }
                });

                ui.add_space(6.0);
                ui.label(RichText::new("Промпт").size(12.0));
                ui.add(
                    egui::TextEdit::multiline(&mut draft.prompt)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY)
                        .hint_text("Поддерживаются {{date}}, {{time}}, {{datetime}}, {{weekday}}, {{year}}"),
                );
                ui.label(
                    RichText::new("Переменные: {{date}}, {{time}}, {{datetime}}, {{weekday}}, {{year}}")
                        .size(10.0)
                        .color(MUTED),
                );

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Агент").size(12.0));
                    let agent_label = if draft.agent.trim().is_empty() {
                        format!("активный ({})", app.config.active_agent)
                    } else {
                        draft.agent.clone()
                    };
                    egui::ComboBox::from_id_salt("task_agent")
                        .selected_text(RichText::new(truncate(&agent_label, 30)).size(12.0))
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(draft.agent.is_empty(), "активный профиль")
                                .clicked()
                            {
                                draft.agent.clear();
                            }
                            let names: Vec<String> =
                                app.config.agents.iter().map(|a| a.name.clone()).collect();
                            for name in names {
                                if ui
                                    .selectable_label(draft.agent == name, name.clone())
                                    .clicked()
                                {
                                    draft.agent = name;
                                }
                            }
                        });

                    ui.add_space(10.0);
                    ui.label(RichText::new("Формат").size(12.0));
                    egui::ComboBox::from_id_salt("task_mode")
                        .selected_text(RichText::new(draft.output_mode.label()).size(12.0))
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for mode in OutputMode::all() {
                                if ui
                                    .selectable_label(draft.output_mode == mode, mode.label())
                                    .clicked()
                                {
                                    draft.output_mode = mode;
                                }
                            }
                        });
                });

                ui.add_space(6.0);
                ui.label(RichText::new("Системный промпт задачи (перекрывает профиль)").size(12.0));
                ui.add(
                    egui::TextEdit::multiline(&mut draft.system_prompt)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text("необязательно"),
                );

                ui.add_space(10.0);
                ui.label(RichText::new("Расписание").size(13.0).strong().color(ACCENT));
                egui::ComboBox::from_id_salt("task_schedule")
                    .selected_text(RichText::new(schedule_label(app.editor.schedule_kind)).size(12.0))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for (idx, label) in [
                            (0usize, "Каждые N (интервал)"),
                            (1, "Ежедневно в HH:MM"),
                            (2, "Cron-выражение"),
                            (3, "Только вручную"),
                        ] {
                            if ui
                                .selectable_label(app.editor.schedule_kind == idx, label)
                                .clicked()
                            {
                                app.editor.schedule_kind = idx;
                            }
                        }
                    });

                match app.editor.schedule_kind {
                    0 => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Каждые").size(12.0));
                            ui.add(
                                egui::DragValue::new(&mut app.editor.interval_value)
                                    .range(1..=100000)
                                    .speed(1),
                            );
                            egui::ComboBox::from_id_salt("interval_unit")
                                .selected_text(
                                    RichText::new(
                                        ["секунд", "минут", "часов", "дней"]
                                            [app.editor.interval_unit.min(3)],
                                    )
                                    .size(12.0),
                                )
                                .width(110.0)
                                .show_ui(ui, |ui| {
                                    for (idx, label) in
                                        [(0usize, "секунд"), (1, "минут"), (2, "часов"), (3, "дней")]
                                    {
                                        if ui
                                            .selectable_label(
                                                app.editor.interval_unit == idx,
                                                label,
                                            )
                                            .clicked()
                                        {
                                            app.editor.interval_unit = idx;
                                        }
                                    }
                                });
                        });
                    }
                    1 => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Время").size(12.0));
                            ui.add(
                                egui::DragValue::new(&mut app.editor.daily_hour)
                                    .range(0..=23)
                                    .speed(1),
                            );
                            ui.label(RichText::new(":").size(12.0));
                            ui.add(
                                egui::DragValue::new(&mut app.editor.daily_minute)
                                    .range(0..=59)
                                    .speed(1),
                            );
                        });
                    }
                    2 => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Cron").size(12.0));
                            ui.add(
                                egui::TextEdit::singleline(&mut app.editor.cron_expr)
                                    .desired_width(220.0)
                                    .hint_text("0 9 * * *"),
                            );
                            ui.label(
                                RichText::new("мин час день месяц день_нед")
                                    .size(10.0)
                                    .color(MUTED),
                            );
                        });
                    }
                    _ => {
                        ui.label(
                            RichText::new("Задача запускается только вручную — кнопкой «Сейчас» или через CLI.")
                                .size(10.5)
                                .color(MUTED),
                        );
                    }
                }

                ui.add_space(10.0);
                ui.label(RichText::new("Действия с результатом").size(13.0).strong().color(ACCENT));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut app.editor.save_to_chat, RichText::new("SaveToChat").size(12.0));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.editor.chat_title)
                            .desired_width(260.0)
                            .hint_text("заголовок чата (пусто — из имени задачи)"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut app.editor.save_to_file, RichText::new("SaveToFile").size(12.0));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.editor.file_path)
                            .desired_width(320.0)
                            .hint_text("data/out/{{date}}.md"),
                    );
                    ui.checkbox(&mut app.editor.file_append, RichText::new("дописывать").size(11.5));
                });
                ui.label(
                    RichText::new("Относительный путь считается от папки solo.exe.")
                        .size(10.0)
                        .color(MUTED),
                );
                // Подсказка о том, что реально произойдёт с результатом.
                let registry = tasks::ActionRegistry::with_defaults();
                let planned: Vec<String> = app
                    .editor
                    .build_actions()
                    .iter()
                    .map(|action| registry.describe(action))
                    .collect();
                if !planned.is_empty() {
                    ui.label(
                        RichText::new(format!("Результат: {}", planned.join(" + ")))
                            .size(10.5)
                            .color(ACCENT),
                    );
                }

                if let Some(err) = &app.editor.error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).size(11.5).color(RED));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let save_btn = egui::Button::new(RichText::new("Сохранить задачу").size(12.5))
                        .fill(PANEL_3)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(6));
                    if ui.add(save_btn).clicked() {
                        save = true;
                    }
                    if ui.button("Отмена").clicked() {
                        close = true;
                    }
                });
            });
    });

    // Переносим накопленные правки из редактора в черновик.
    if let Some(current) = app.editor.draft.as_mut() {
        current.name = draft.name.clone();
        current.enabled = draft.enabled;
        current.model = draft.model.clone();
        current.prompt = draft.prompt.clone();
        current.agent = draft.agent.clone();
        current.output_mode = draft.output_mode;
        current.system_prompt = draft.system_prompt.clone();
    }

    if save {
        app.editor.draft = Some(draft.clone());
        save_task(app, &draft);
        close = false;
    }
    if close {
        app.editor.open = false;
        app.editor.draft = None;
        app.editor.error = None;
    } else {
        app.editor.open = open;
    }
}

fn schedule_label(kind: usize) -> &'static str {
    match kind {
        0 => "Каждые N (интервал)",
        1 => "Ежедневно в HH:MM",
        2 => "Cron-выражение",
        _ => "Только вручную",
    }
}

fn save_task(app: &mut SoloApp, draft: &TaskDefinition) {
    let mut task = draft.clone();
    task.schedule = app.editor.build_schedule();
    task.actions = app.editor.build_actions();

    if let Err(err) = task.schedule.validate() {
        app.editor.error = Some(format!("{err}"));
        return;
    }
    if task.name.trim().is_empty() {
        app.editor.error = Some("Укажите название задачи".to_string());
        return;
    }
    if task.prompt.trim().is_empty() {
        app.editor.error = Some("Промпт не может быть пустым".to_string());
        return;
    }
    if task.actions.is_empty() {
        app.editor.error = Some("Выберите хотя бы одно действие (SaveToChat / SaveToFile)".to_string());
        return;
    }
    if !task.model.trim().is_empty() && tasks::validate_model(&app.paths, &task.model).is_err() {
        app.editor.error = Some(format!("Модель «{}» не найдена в ./models/", task.model));
        return;
    }

    task.refresh_next_run(chrono::Local::now());
    let Some(engine) = &app.core.tasks else {
        app.editor.error = Some("Планировщик не запущен".to_string());
        return;
    };
    let store = engine.store();
    if let Ok(mut store) = store.lock() {
        store.upsert(task.clone());
        if let Err(err) = store.save() {
            app.editor.error = Some(format!("Не удалось сохранить tasks.toml: {err}"));
            return;
        }
    }
    engine.reload();
    app.task_state = engine.state();
    app.editor.open = false;
    app.editor.draft = None;
    app.editor.error = None;
    app.settings_pulse(
        format!("Задача «{}» сохранена", task.name),
        true,
    );
}

/// Заглушка, чтобы не терять предупреждения о неиспользуемом импорте палитры.
#[allow(dead_code)]
fn _palette_hint() {
    let _ = PANEL_2;
}
