//! Панель субагентов: список, создание, редактирование, удаление
//! и подключение к текущему чату.

use egui::{Color32, CornerRadius, Margin, RichText, Stroke};

use crate::icons::{self, Icon};
use crate::models;
use crate::subagents::{SubAgent, SubAgentStore};
use crate::ui::{truncate, SoloApp, ACCENT, BORDER, MUTED, PANEL_2, PANEL_3, RED, TEXT, YELLOW};

/// Редактор одного субагента.
pub struct SubAgentEditor {
    /// `None` — создание нового.
    pub original_id: Option<String>,
    pub name: String,
    pub description: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub enabled: bool,
}

impl SubAgentEditor {
    pub fn from_agent(agent: &SubAgent) -> Self {
        Self {
            original_id: Some(agent.id.clone()),
            name: agent.name.clone(),
            description: agent.description.clone(),
            model: agent.model.clone(),
            temperature: agent.temperature,
            max_tokens: agent.max_tokens,
            enabled: agent.enabled,
        }
    }

    pub fn new_blank() -> Self {
        let base = SubAgentStore::new_agent("Новый субагент");
        Self {
            original_id: None,
            name: base.name,
            description: String::new(),
            model: String::new(),
            temperature: 0.3,
            max_tokens: 512,
            enabled: true,
        }
    }

    /// Собирает субагента из полей редактора.
    pub fn build(&self) -> SubAgent {
        let mut agent = SubAgentStore::new_agent(self.name.trim());
        if let Some(id) = &self.original_id {
            agent.id = id.clone();
        }
        agent.description = self.description.trim().to_string();
        agent.model = self.model.trim().to_string();
        agent.temperature = self.temperature.clamp(0.0, 2.0);
        agent.max_tokens = self.max_tokens.max(16);
        agent.enabled = self.enabled;
        agent
    }
}

/// Состояние панели субагентов.
#[derive(Default)]
pub struct SubAgentsState {
    pub open: bool,
    pub editor: Option<SubAgentEditor>,
    pub error: Option<String>,
    /// Подтверждение удаления: id.
    pub confirm_delete: Option<String>,
    /// Последний результат делегирования (для показа).
    pub last_result: Option<String>,
}

/// Рисует модальное окно субагентов.
pub fn show(app: &mut SoloApp, ctx: &egui::Context) {
    if !app.subagents.open {
        return;
    }
    let mut open = app.subagents.open;
    egui::Window::new("Субагенты")
        .open(&mut open)
        .default_size([680.0, 560.0])
        .min_size([520.0, 380.0])
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Создано: {}", app.subagent_store.agents.len()))
                        .size(11.5)
                        .color(MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("+ Новый субагент").size(12.0).color(TEXT),
                            )
                            .fill(PANEL_3)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        app.subagents.editor = Some(SubAgentEditor::new_blank());
                    }
                });
            });
            ui.separator();

            if app.subagent_store.agents.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Субагентов пока нет")
                            .size(14.0)
                            .strong()
                            .color(MUTED),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Субагент — отдельная роль со своей моделью и системным промптом. \
                             Основной агент сможет делегировать ему задачи.",
                        )
                        .size(10.5)
                        .color(MUTED),
                    );
                });
                return;
            }

            let agents = app.subagent_store.agents.clone();
            let mut edit: Option<SubAgentEditor> = None;
            let mut delete: Option<String> = None;
            let mut toggle: Option<(String, bool)> = None;
            let mut attach: Option<String> = None;
            let mut detach: Option<String> = None;

            egui::ScrollArea::vertical()
                .id_salt("subagents_list")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for agent in &agents {
                        let attached = app
                            .config
                            .chat_subagents
                            .iter()
                            .any(|id| id == &agent.id);
                        egui::Frame::new()
                            .fill(PANEL_2)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .stroke(Stroke::new(
                                1.0_f32,
                                if attached { ACCENT } else { BORDER },
                            ))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let mut enabled = agent.enabled;
                                    if ui.checkbox(&mut enabled, "").changed() {
                                        toggle = Some((agent.id.clone(), enabled));
                                    }
                                    ui.label(
                                        RichText::new(truncate(&agent.name, 28))
                                            .size(13.0)
                                            .strong()
                                            .color(TEXT),
                                    );
                                    if attached {
                                        ui.label(
                                            RichText::new("в чате")
                                                .size(9.5)
                                                .color(ACCENT),
                                        );
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if icons::toolbar_button(
                                                ui,
                                                Icon::Trash,
                                                18.0,
                                                RED,
                                                "Удалить",
                                            )
                                            .clicked()
                                            {
                                                delete = Some(agent.id.clone());
                                            }
                                            if icons::toolbar_button(
                                                ui,
                                                Icon::Edit,
                                                18.0,
                                                TEXT,
                                                "Редактировать",
                                            )
                                            .clicked()
                                            {
                                                edit = Some(SubAgentEditor::from_agent(agent));
                                            }
                                            let (label, tip) = if attached {
                                                ("Отключить", "Убрать из текущего чата")
                                            } else {
                                                ("Подключить", "Добавить в текущий чат")
                                            };
                                            if ui
                                                .button(RichText::new(label).size(10.5))
                                                .on_hover_text(tip)
                                                .clicked()
                                            {
                                                if attached {
                                                    detach = Some(agent.id.clone());
                                                } else {
                                                    attach = Some(agent.id.clone());
                                                }
                                            }
                                        },
                                    );
                                });
                                let model = if agent.model.trim().is_empty() {
                                    "модель чата".to_string()
                                } else {
                                    models::ModelEntry {
                                        name: agent.model.clone(),
                                        shards: Vec::new(),
                                        size: 0,
                                        total: 1,
                                        complete: true,
                                        mmproj: None,
                                    }
                                    .label()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{} · t={:.2} · max {} ток.",
                                        model, agent.temperature, agent.max_tokens
                                    ))
                                    .size(9.5)
                                    .color(MUTED),
                                );
                                if !agent.description.trim().is_empty() {
                                    ui.label(
                                        RichText::new(truncate(&agent.description, 110))
                                            .size(9.5)
                                            .color(MUTED),
                                    );
                                }
                            });
                        ui.add_space(4.0);
                    }
                });

            if let Some((id, enabled)) = toggle {
                if let Some(agent) = app.subagent_store.get_mut(&id) {
                    agent.enabled = enabled;
                }
                persist(app);
            }
            if let Some(editor) = edit {
                app.subagents.editor = Some(editor);
            }
            if let Some(id) = delete {
                app.subagents.confirm_delete = Some(id);
            }
            if let Some(id) = attach {
                if !app.config.chat_subagents.contains(&id) {
                    app.config.chat_subagents.push(id);
                    app.save_config_now();
                    crate::storage::append_log(
                        &app.paths.tasks_log(),
                        "Субагент подключён к чату",
                    );
                }
            }
            if let Some(id) = detach {
                app.config.chat_subagents.retain(|x| x != &id);
                app.save_config_now();
            }

            if let Some(result) = &app.subagents.last_result {
                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new("Последнее делегирование").size(11.0).color(ACCENT));
                ui.label(
                    RichText::new(truncate(result, 600))
                        .size(10.0)
                        .monospace()
                        .color(MUTED),
                );
            }
        });
    app.subagents.open = open;

    editor_window(app, ctx);
    confirm_delete_window(app, ctx);
}

/// Окно редактирования/создания субагента.
fn editor_window(app: &mut SoloApp, ctx: &egui::Context) {
    let Some(mut editor) = app.subagents.editor.take() else {
        return;
    };
    let mut keep = true;
    let mut save = false;

    egui::Window::new(if editor.original_id.is_some() {
        "Субагент"
    } else {
        "Новый субагент"
    })
    .collapsible(false)
    .resizable(true)
    .default_size([560.0, 460.0])
    .show(ctx, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Имя").size(11.5));
            ui.add(
                egui::TextEdit::singleline(&mut editor.name)
                    .desired_width(280.0)
                    .hint_text("Например: Тестировщик"),
            );
            ui.checkbox(&mut editor.enabled, RichText::new("активен").size(10.5));
        });

        ui.add_space(4.0);
        ui.label(RichText::new("Системный промпт / описание").size(11.5));
        ui.add(
            egui::TextEdit::multiline(&mut editor.description)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .hint_text("Ты — инженер по тестам. Проверяй код и предлагай тест-кейсы…"),
        );

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Модель").size(11.5));
            let label = if editor.model.trim().is_empty() {
                "модель чата".to_string()
            } else {
                truncate(&editor.model, 32)
            };
            egui::ComboBox::from_id_salt("subagent_model")
                .selected_text(RichText::new(label).size(11.5))
                .width(260.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(editor.model.is_empty(), "модель чата").clicked() {
                        editor.model.clear();
                    }
                    for entry in &app.models {
                        if ui
                            .selectable_label(editor.model == entry.name, entry.label())
                            .clicked()
                        {
                            editor.model = entry.name.clone();
                        }
                    }
                });
        });

        ui.horizontal(|ui| {
            ui.label(RichText::new("Температура").size(11.5));
            ui.add(
                egui::Slider::new(&mut editor.temperature, 0.0..=2.0)
                    .fixed_decimals(2)
                    .clamping(egui::SliderClamping::Always),
            );
            ui.add_space(10.0);
            ui.label(RichText::new("Макс. токенов").size(11.5));
            let mut tokens = editor.max_tokens as i32;
            if ui
                .add(egui::DragValue::new(&mut tokens).range(16..=32768).speed(16))
                .changed()
            {
                editor.max_tokens = tokens.max(16) as u32;
            }
        });

        if editor.description.trim().is_empty() {
            ui.label(
                RichText::new("Пустое описание: субагент получит только задачу")
                    .size(9.5)
                    .color(YELLOW),
            );
        }

        if let Some(err) = &app.subagents.error {
            ui.label(RichText::new(err).size(10.5).color(RED));
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(RichText::new("Сохранить").size(11.5)).clicked() {
                save = true;
            }
            if ui.button("Отмена").clicked() {
                keep = false;
            }
        });
    });

    if save {
        if editor.name.trim().is_empty() {
            app.subagents.error = Some("Имя не может быть пустым".to_string());
            app.subagents.editor = Some(editor);
            return;
        }
        let agent = editor.build();
        app.subagent_store.upsert(agent);
        persist(app);
        app.subagents.error = None;
        app.subagents.editor = None;
        return;
    }
    if keep {
        app.subagents.editor = Some(editor);
    } else {
        app.subagents.error = None;
    }
}

/// Подтверждение удаления субагента.
fn confirm_delete_window(app: &mut SoloApp, ctx: &egui::Context) {
    let Some(id) = app.subagents.confirm_delete.clone() else {
        return;
    };
    let name = app
        .subagent_store
        .get(&id)
        .map(|a| a.name.clone())
        .unwrap_or_else(|| id.clone());
    egui::Window::new("Удалить субагента?")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!("«{name}» будет удалён без возможности отмены."))
                    .size(11.5),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Удалить").color(RED)).clicked() {
                    app.subagent_store.remove(&id);
                    app.config.chat_subagents.retain(|x| x != &id);
                    persist(app);
                    app.save_config_now();
                    app.subagents.confirm_delete = None;
                }
                if ui.button("Отмена").clicked() {
                    app.subagents.confirm_delete = None;
                }
            });
        });
}

/// Сохраняет хранилище субагентов и показывает ошибку при неудаче.
fn persist(app: &mut SoloApp) {
    if let Err(err) = app.subagent_store.save() {
        app.subagents.error = Some(format!("Не удалось сохранить субагентов: {err}"));
        eprintln!("Solo: {err}");
    }
}

/// Цвет бейджа подключённых субагентов для топбара.
#[allow(dead_code)]
pub fn badge_color(app: &SoloApp) -> Color32 {
    if app.config.chat_subagents.is_empty() {
        MUTED
    } else {
        ACCENT
    }
}
