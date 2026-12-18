//! Модалка «Агенты сессии»: главный агент, его модель и подчинённые агенты.
//!
//! Открывается шестерёнкой рядом с именем сессии. Всё, что здесь выбрано,
//! действует именно на эту сессию: главный агент берётся из профиля,
//! модель — из списка моделей, а подчинённые агенты получают роли и модели
//! и доступны основному агенту для делегирования.

use egui::{CornerRadius, Margin, RichText, Stroke};

use crate::icons::{self, Icon};
use crate::subagents::SubAgent;
use crate::ui::{truncate, SoloApp, ACCENT, BORDER, MUTED, PANEL_2, PANEL_3, RED, TEXT, YELLOW};

/// Состояние модалки агентов сессии.
#[derive(Debug, Default)]
pub struct SessionAgentsState {
    pub open: bool,
    /// Id сессии, для которой открыта модалка.
    pub session_id: String,
    /// Ошибка валидации/сохранения.
    pub error: Option<String>,
    /// Черновик настроек, живёт между кадрами до нажатия «Сохранить».
    pub draft: Option<Draft>,
}

/// Открывает модалку для конкретной сессии.
pub fn open(app: &mut SoloApp, session_id: &str) {
    app.session_agents.open = true;
    app.session_agents.session_id = session_id.to_string();
    app.session_agents.error = None;
    app.session_agents.draft = None;
}

/// Рисует модалку агентов активной сессии.
pub fn show(app: &mut SoloApp, ctx: &egui::Context) {
    if !app.session_agents.open {
        return;
    }
    let session_id = app.session_agents.session_id.clone();
    // Сессия могла быть удалена, пока модалка открыта.
    let Some(session) = app.sessions.get(&session_id).cloned() else {
        app.session_agents.open = false;
        return;
    };

    let mut open = true;
    let mut save = false;
    let mut close = false;

    // Черновик живёт между кадрами: иначе ввод терялся бы каждый кадр.
    // При открытии берём копию сессии, чтобы «Отмена» ничего не меняла.
    let mut draft = app.session_agents.draft.take().unwrap_or(Draft {
        main_agent: session.main_agent.clone(),
        main_model: session.main_model.clone(),
        agents: session.agents.clone(),
    });

    egui::Window::new("Агенты сессии")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([620.0, 620.0])
        .min_size([500.0, 360.0])
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!("Сессия: {}", truncate(&session.name, 48)))
                    .size(11.0)
                    .color(MUTED),
            );
            ui.label(
                RichText::new(
                    "Настройки действуют только на эту сессию. \
                     Чаты внутри неё используют выбранного агента и модель.",
                )
                .size(9.5)
                .color(MUTED),
            );
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt("session_agents_scroll")
                .max_height(420.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    main_agent_section(app, ui, &mut draft);
                    ui.add_space(10.0);
                    agents_section(app, ui, &mut draft);
                });

            if let Some(err) = &app.session_agents.error {
                ui.add_space(4.0);
                ui.label(RichText::new(err).size(10.5).color(RED));
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Сохранить").size(12.0).color(TEXT))
                            .fill(PANEL_3)
                            .stroke(Stroke::new(1.0_f32, ACCENT))
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    save = true;
                }
                if ui.button("Отмена").clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "итого: {} агент(ов)",
                            draft.agents.len()
                        ))
                        .size(9.5)
                        .color(MUTED),
                    );
                });
            });
        });

    if !open || close {
        app.session_agents.open = false;
        app.session_agents.draft = None;
        return;
    }
    if save {
        apply_draft(app, &session_id, draft);
        return;
    }
    // Правки ещё не подтверждены — возвращаем черновик в состояние.
    app.session_agents.draft = Some(draft);
}

/// Черновик настроек: то, что пользователь видит в модалке до сохранения.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub main_agent: String,
    pub main_model: String,
    pub agents: Vec<SubAgent>,
}

/// Главный агент и его модель.
fn main_agent_section(app: &mut SoloApp, ui: &mut egui::Ui, draft: &mut Draft) {
    ui.label(
        RichText::new("Главный агент")
            .size(12.5)
            .strong()
            .color(ACCENT),
    );
    ui.label(
        RichText::new("Отвечает в чатах этой сессии и распределяет задачи подчинённым.")
            .size(9.5)
            .color(MUTED),
    );
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("Профиль").size(11.0));
        let current = if draft.main_agent.trim().is_empty() {
            "из настроек".to_string()
        } else {
            draft.main_agent.clone()
        };
        egui::ComboBox::from_id_salt("session_main_agent")
            .selected_text(RichText::new(current).size(11.5))
            .width(220.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(draft.main_agent.is_empty(), "из настроек")
                    .clicked()
                {
                    draft.main_agent.clear();
                }
                for profile in &app.config.agents {
                    if ui
                        .selectable_label(
                            draft.main_agent == profile.name,
                            format!("{} · {}", profile.name, profile.output_mode.label()),
                        )
                        .clicked()
                    {
                        draft.main_agent = profile.name.clone();
                    }
                }
            });
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("Модель").size(11.0));
        let current = if draft.main_model.trim().is_empty() {
            "текущая модель сервера".to_string()
        } else {
            crate::ui::pretty_model(&draft.main_model)
        };
        egui::ComboBox::from_id_salt("session_main_model")
            .selected_text(RichText::new(truncate(&current, 40)).size(11.5))
            .width(300.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(draft.main_model.is_empty(), "текущая модель сервера")
                    .clicked()
                {
                    draft.main_model.clear();
                }
                for entry in &app.models {
                    let picked = draft.main_model == entry.name;
                    if ui.selectable_label(picked, entry.label()).clicked() {
                        draft.main_model = entry.name.clone();
                    }
                }
            });
    });
    if app.models.is_empty() {
        ui.label(
            RichText::new("В ./models/ нет моделей — используйте текущую")
                .size(9.5)
                .color(YELLOW),
        );
    }
}

/// Список подчинённых агентов с ролями и моделями.
fn agents_section(app: &mut SoloApp, ui: &mut egui::Ui, draft: &mut Draft) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Подчинённые агенты")
                .size(12.5)
                .strong()
                .color(ACCENT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("+ Добавить агента").size(11.0))
                        .fill(PANEL_3)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(5)),
                )
                .clicked()
            {
                draft.agents.push(new_agent(draft.agents.len()));
            }
            // Быстрое добавление из глобального реестра.
            if !app.subagent_store.agents.is_empty() {
                ui.menu_button(RichText::new("Из реестра").size(10.5), |ui| {
                    let existing: Vec<String> =
                        draft.agents.iter().map(|a| a.id.clone()).collect();
                    for agent in &app.subagent_store.agents {
                        if existing.contains(&agent.id) {
                            continue;
                        }
                        if ui
                            .button(truncate(&agent.name, 30))
                            .on_hover_text(&agent.description)
                            .clicked()
                        {
                            draft.agents.push(agent.clone());
                            ui.close_menu();
                        }
                    }
                });
            }
        });
    });
    ui.label(
        RichText::new(
            "Каждому — своя роль и модель. Основной агент делегирует им задачи \
             через delegate_to_agent.",
        )
        .size(9.5)
        .color(MUTED),
    );
    ui.add_space(4.0);

    if draft.agents.is_empty() {
        ui.label(
            RichText::new("Пока пусто: основной агент будет работать один")
                .size(10.0)
                .color(MUTED),
        );
        return;
    }

    let mut remove: Option<usize> = None;
    let mut duplicate: Option<usize> = None;

    for (idx, agent) in draft.agents.iter_mut().enumerate() {
        egui::Frame::new()
            .fill(PANEL_2)
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(9, 7))
            .stroke(Stroke::new(1.0_f32, BORDER))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let mut enabled = agent.enabled;
                    if ui
                        .checkbox(&mut enabled, "")
                        .on_hover_text("Участвует в делегировании")
                        .changed()
                    {
                        agent.enabled = enabled;
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut agent.name)
                            .desired_width(150.0)
                            .hint_text("Имя агента")
                            .font(egui::FontId::proportional(12.0)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icons::toolbar_button(ui, Icon::Trash, 16.0, RED, "Удалить").clicked() {
                            remove = Some(idx);
                        }
                        if icons::toolbar_button(ui, Icon::Copy, 16.0, TEXT, "Дублировать")
                            .clicked()
                        {
                            duplicate = Some(idx);
                        }
                    });
                });

                // Роль = системный промпт агента.
                ui.label(RichText::new("Роль").size(10.0).color(MUTED));
                ui.add(
                    egui::TextEdit::multiline(&mut agent.description)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("Ты — инженер по тестам. Проверяй код и предлагай тест-кейсы…")
                        .font(egui::FontId::proportional(11.0)),
                );

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Модель").size(10.0).color(MUTED));
                    let label = if agent.model.trim().is_empty() {
                        "как у главного".to_string()
                    } else {
                        crate::ui::pretty_model(&agent.model)
                    };
                    egui::ComboBox::from_id_salt(("agent_model", idx))
                        .selected_text(RichText::new(truncate(&label, 30)).size(11.0))
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(agent.model.is_empty(), "как у главного")
                                .clicked()
                            {
                                agent.model.clear();
                            }
                            for entry in &app.models {
                                if ui
                                    .selectable_label(agent.model == entry.name, entry.label())
                                    .clicked()
                                {
                                    agent.model = entry.name.clone();
                                }
                            }
                        });
                });

                ui.horizontal(|ui| {
                    ui.label(RichText::new("t").size(10.0).color(MUTED));
                    ui.add(
                        egui::Slider::new(&mut agent.temperature, 0.0..=2.0)
                            .fixed_decimals(2)
                            .clamping(egui::SliderClamping::Always),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new("ток.").size(10.0).color(MUTED));
                    let mut tokens = agent.max_tokens as i32;
                    if ui
                        .add(egui::DragValue::new(&mut tokens).range(16..=32768).speed(16))
                        .changed()
                    {
                        agent.max_tokens = tokens.max(16) as u32;
                    }
                });
            });
        ui.add_space(4.0);
    }

    if let Some(idx) = duplicate {
        if let Some(original) = draft.agents.get(idx).cloned() {
            let mut copy = original;
            copy.id = format!("{}-{}", copy.id, draft.agents.len());
            copy.name = format!("{} (копия)", copy.name);
            draft.agents.push(copy);
        }
    }
    if let Some(idx) = remove {
        if idx < draft.agents.len() {
            draft.agents.remove(idx);
        }
    }
}

/// Новый агент с пустыми полями и уникальным id.
fn new_agent(index: usize) -> SubAgent {
    let mut agent = crate::subagents::SubAgentStore::new_agent(format!("Агент {}", index + 1).as_str());
    agent.description = String::new();
    agent.temperature = 0.3;
    agent.max_tokens = 700;
    agent.enabled = true;
    agent
}

/// Применяет черновик к сессии и сохраняет.
fn apply_draft(app: &mut SoloApp, session_id: &str, draft: Draft) {
    use std::collections::HashSet;

    // Имена должны быть уникальны и непусты: по ним идёт делегирование.
    let mut seen: HashSet<String> = HashSet::new();
    let mut cleaned: Vec<SubAgent> = Vec::new();
    for (idx, mut agent) in draft.agents.into_iter().enumerate() {
        let name = agent.name.trim().to_string();
        if name.is_empty() {
            app.session_agents.error =
                Some(format!("У агента #{} пустое имя", idx + 1));
            return;
        }
        if !seen.insert(name.to_lowercase()) {
            app.session_agents.error = Some(format!("Имя «{name}» повторяется"));
            return;
        }
        agent.name = name;
        if agent.id.trim().is_empty() {
            agent.id = format!("sess-agent-{idx}-{session_id}");
        }
        cleaned.push(agent);
    }

    let count = cleaned.len();
    let main = draft.main_agent.clone();
    let model = draft.main_model.clone();
    if let Some(session) = app.sessions.get_mut(session_id) {
        session.main_agent = main.clone();
        session.main_model = model.clone();
        session.agents = cleaned;
        session.touch();
    }
    app.persist_sessions();

    // Модель сессии применяем к серверу, чтобы чат реально её использовал.
    if !model.trim().is_empty() && model != app.core.runner.status().model {
        app.switch_model(&model);
    }

    crate::storage::append_log(
        &app.paths.tasks_log(),
        &format!(
            "Агенты сессии обновлены: главный={}, модель={}, подчинённых={count}",
            if main.trim().is_empty() { "из настроек" } else { &main },
            if model.trim().is_empty() { "текущая" } else { &model },
        ),
    );

    app.session_agents.open = false;
    app.session_agents.error = None;
    app.session_agents.draft = None;
    app.set_toast(format!("Агенты сессии сохранены: {count} подчинённых"));
}
