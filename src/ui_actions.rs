//! Вкладка «Действия»: нод-история того, что делал агент и его субагенты.
//!
//! Каждое событие — узел на вертикальной линии: инструмент, делегирование,
//! ответ, сжатие контекста, голос. Цвет тега зависит от типа события,
//! поэтому историю можно читать глазами, не вчитываясь в текст.

use egui::{Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, Vec2};

use crate::icons::{self, Icon};
use crate::theme;
use crate::ui::{truncate, ActionEvent, SoloApp, ACCENT, BORDER, BORDER_HI, FAINT, MUTED, PANEL_2, TEXT};

/// Ширина вертикальной линии истории.
const LINE_X: f32 = 9.0;
/// Отступ карточки от линии.
const CARD_GAP: f32 = 14.0;
/// Радиус узла на линии.
const NODE_R: f32 = 4.5;

impl SoloApp {
    /// Рисует историю действий агента.
    pub(crate) fn actions_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        if self.actions_log.is_empty() {
            empty_actions_placeholder(ui);
            return;
        }

        // Заголовок со сводкой: сколько чего было.
        let total = self.actions_log.len();
        let tools = self.actions_log.iter().filter(|e| e.kind == "tool").count();
        let delegates = self.actions_log.iter().filter(|e| e.kind == "delegate").count();
        let errors = self.actions_log.iter().filter(|e| !e.ok).count();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("История действий")
                    .size(13.5)
                    .strong()
                    .color(TEXT),
            );
            chip(ui, &format!("{total}"), ACCENT, "всего событий");
            if tools > 0 {
                chip(ui, &format!("{tools} инструментов"), theme::tag_color("tool"), "");
            }
            if delegates > 0 {
                chip(
                    ui,
                    &format!("{delegates} агентов"),
                    theme::tag_color("delegate"),
                    "",
                );
            }
            if errors > 0 {
                chip(ui, &format!("{errors} ошибок"), theme::tag_color("error"), "");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(theme::button_ghost("Очистить"))
                    .on_hover_text("Скрыть историю текущего чата")
                    .clicked()
                {
                    self.actions_log.clear();
                }
            });
        });
        ui.add_space(theme::GAP_SM);

        // Сама история: линия слева, карточки справа.
        egui::ScrollArea::vertical()
            .id_salt("actions_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let events = self.actions_log.clone();
                for (idx, event) in events.iter().enumerate() {
                    let last = idx + 1 == events.len();
                    draw_node(ui, event, last);
                }
                ui.add_space(8.0);
            });
    }

    /// Добавляет событие в историю действий (обрезая слишком длинную).
    pub fn push_action(&mut self, event: ActionEvent) {
        self.actions_log.push(event);
        // Держим историю компактной: старые события не нужны для UI.
        if self.actions_log.len() > 400 {
            let drop = self.actions_log.len() - 400;
            self.actions_log.drain(0..drop);
        }
    }

    /// Демонстрационные события — для скриншотов и проверки вида истории.
    ///
    /// Включается переменной `SOLO_DEMO_ACTIONS=1`: в обычной работе
    /// не вызывается и на реальные данные не влияет.
    pub fn seed_demo_actions(&mut self) {
        // Включаем только явным «1»/«true»: пустое значение или «0» — выключено.
        let enabled = std::env::var("SOLO_DEMO_ACTIONS")
            .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if !enabled {
            return;
        }
        let now = crate::storage::now_unix();
        let make = |kind: &'static str,
                    title: &str,
                    detail: &str,
                    output: &str,
                    ok: bool,
                    offset: i64,
                    dur: Option<f32>| {
            let mut event = ActionEvent::new(kind, title, detail);
            event.output = output.to_string();
            event.ok = ok;
            event.at = now - offset;
            event.duration = dur;
            event
        };
        self.actions_log = vec![
            make(
                "tool",
                "tree",
                "\"path\": \".\", \"depth\": 3",
                "Дерево workspace . (глубина 3):\nsrc/\n  main.rs\n  ui.rs\nCargo.toml",
                true,
                95,
                Some(0.04),
            ),
            make(
                "tool",
                "read_file",
                "\"path\": \"src/main.rs\"",
                "use eframe::egui; ...",
                true,
                88,
                Some(0.01),
            ),
            make(
                "delegate",
                "Субагент «Архитектор»",
                "шаги: план → работа → резюме",
                "Модуль стоит разделить на три части: парсер, UI и слой данных.",
                true,
                62,
                Some(11.4),
            ),
            make(
                "delegate",
                "Субагент «Ревьюер»",
                "шаги: план → работа → резюме",
                "Нашёл 2 крайних случая: пустой ввод и обрыв стрима.",
                true,
                34,
                Some(8.2),
            ),
            make(
                "context",
                "Контекст сжат",
                "14 сообщений → сводка на 812 символов",
                "Договорились о структуре модулей...",
                true,
                21,
                None,
            ),
            make(
                "answer",
                "Ответ · Обычный",
                "14.2 tok/s · думала 1.3с · писала 6.1с",
                "Готово: разбил модуль на три части и добавил тесты.",
                true,
                6,
                Some(6.1),
            ),
            make(
                "error",
                "search_files",
                "\"query\": \"TODO\"",
                "rg: доступ за пределы папки приложения запрещён",
                false,
                2,
                Some(0.01),
            ),
        ];
        self.main_tab = crate::ui::MainTab::Actions;
    }

    /// Демонстрационные сообщения в открытом чате — только для скриншотов.
    ///
    /// Включается `SOLO_DEMO_CHAT=1`. Нужно, чтобы проверять читаемость
    /// текста на реальных карточках, не тратя запросы к модели.
    pub fn seed_demo_chat(&mut self) {
        let enabled = std::env::var("SOLO_DEMO_CHAT")
            .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if !enabled {
            return;
        }
        let Some(chat) = self.chat_mut() else {
            return;
        };
        let now = crate::storage::now_unix();
        let mut user = crate::storage::ChatMessage::new(
            crate::storage::Role::User,
            "Объясни, как работает контекст-менеджер в этом проекте",
        );
        user.timestamp = now - 42;
        let mut answer = crate::storage::ChatMessage::new(
            crate::storage::Role::Assistant,
            "Контекст-менеджер следит за заполнением окна модели.\n\n\
             **Как это работает:**\n\n\
             - Считает токены после каждого сообщения\n\
             - При 75% подсвечивает жёлтым, при 90% — красным\n\
             - При 85% сворачивает старую часть диалога в сводку\n\n\
             Последние шесть сообщений остаются дословно, остальное \
             заменяется компактным блоком `[сжато]`.",
        );
        answer.timestamp = now - 30;
        answer.agent = Some("Обычный".to_string());
        answer.model = Some("qwen2.5-coder".to_string());
        answer.tok_per_sec = Some(14.2);
        answer.think_secs = Some(1.3);
        answer.answer_secs = Some(6.1);
        chat.title = "Контекст-менеджер".to_string();
        chat.messages = vec![user, answer];
    }
}

/// Один узел истории: линия, точка, карточка с тегом.
fn draw_node(ui: &mut egui::Ui, event: &ActionEvent, last: bool) {
    let color = event.color();
    let start = ui.cursor().min;
    let indent = LINE_X * 2.0 + CARD_GAP;

    // Карточка занимает всю ширину, а сдвиг вправо задаётся её левым полем:
    // это единственный способ сохранить и отступ под линию, и высоту по контенту.
    let frame = theme::card()
        .fill(PANEL_2)
        .stroke(Stroke::new(
            1.0_f32,
            theme::with_alpha(color, if event.ok { 70 } else { 140 }),
        ))
        .inner_margin(Margin {
            left: indent.round() as i8,
            right: 12,
            top: 9,
            bottom: 9,
        });

    let response = frame
        .show(ui, |ui| {
            // Шапка: тег, иконка, заголовок, тайминги справа.
            ui.horizontal(|ui| {
                tag(ui, event);
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                icons::draw(ui.painter(), event.icon(), icon_rect, color, 1.5);
                ui.label(
                    RichText::new(truncate(&event.title, 56))
                        .size(12.5)
                        .strong()
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(crate::storage::time_label(event.at))
                            .size(9.5)
                            .color(FAINT),
                    );
                    if let Some(d) = event.duration {
                        ui.label(
                            RichText::new(format!("{d:.1}с"))
                                .size(9.5)
                                .monospace()
                                .color(FAINT),
                        );
                    }
                });
            });

            if !event.detail.trim().is_empty() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(truncate(&event.detail, 200))
                        .size(11.0)
                        .monospace()
                        .color(MUTED),
                );
            }

            // Результат — раскрывающийся, чтобы не засорять историю.
            if !event.output.trim().is_empty() {
                ui.add_space(4.0);
                let id = egui::Id::new(("action_output", event.at, &event.title));
                egui::CollapsingHeader::new(RichText::new("результат").size(10.0).color(FAINT))
                    .id_salt(id)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt(("action_out_scroll", event.at))
                            .max_height(180.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(truncate(&event.output, 4000))
                                        .size(10.5)
                                        .monospace()
                                        .color(MUTED),
                                );
                            });
                    });
            }
        })
        .response;

    // Линия и точка — поверх карточки, по её левому краю.
    let painter = ui.painter();
    let rail_x = start.x + LINE_X;
    let bottom = response.rect.bottom();
    painter.line_segment(
        [
            egui::pos2(rail_x, start.y),
            egui::pos2(
                rail_x,
                if last { start.y + NODE_R * 2.0 } else { bottom },
            ),
        ],
        Stroke::new(1.5_f32, BORDER_HI),
    );
    let center = egui::pos2(rail_x, start.y + NODE_R + 2.0);
    painter.circle_filled(center, NODE_R * 2.2, theme::with_alpha(color, 34));
    painter.circle_filled(center, NODE_R, color);

    ui.add_space(theme::GAP_SM);
}

/// Маленький чип-счётчик.
fn chip(ui: &mut egui::Ui, text: &str, color: Color32, tooltip: &str) {
    egui::Frame::new()
        .fill(theme::chip_bg(color))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            let label = ui.label(RichText::new(text).size(10.0).color(color));
            if !tooltip.is_empty() {
                label.on_hover_text(tooltip);
            }
        });
}

/// Тег типа события: цветная плашка с подписью.
fn tag(ui: &mut egui::Ui, event: &ActionEvent) {
    let color = event.color();
    egui::Frame::new()
        .fill(theme::chip_bg(color))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .stroke(Stroke::new(1.0_f32, theme::chip_border(color)))
        .show(ui, |ui| {
            ui.label(
                RichText::new(event.tag())
                    .size(8.5)
                    .strong()
                    .color(color),
            );
        });
}

/// Заглушка, когда событий ещё нет.
fn empty_actions_placeholder(ui: &mut egui::Ui) {
    let height = ui.available_height();
    ui.allocate_ui(Vec2::new(ui.available_width(), height * 0.7), |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(height * 0.18);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
            icons::draw(ui.painter(), Icon::Pipeline, rect, FAINT, 1.6);
            ui.add_space(10.0);
            ui.label(
                RichText::new("Здесь появится история действий")
                    .size(14.0)
                    .strong()
                    .color(MUTED),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Вызовы инструментов, делегирование субагентам, \
                     сжатие контекста — всё с тегами и цветом.",
                )
                .size(11.5)
                .color(FAINT),
            );
        });
    });
}

/// Полоса-разделитель с подписью — для группировки событий по времени.
#[allow(dead_code)]
pub fn section_divider(ui: &mut egui::Ui, label: &str) {
    ui.add_space(4.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 16.0), Sense::hover());
    let painter = ui.painter();
    let mid = rect.center().y;
    painter.line_segment(
        [rect.left_top(), egui::pos2(rect.left() + 40.0, mid)],
        Stroke::new(1.0_f32, BORDER),
    );
    painter.line_segment(
        [egui::pos2(rect.right() - 40.0, mid), rect.right_bottom()],
        Stroke::new(1.0_f32, BORDER),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(9.5),
        FAINT,
    );
}

/// Прямоугольник узла (для тестов и отладки раскладки).
#[allow(dead_code)]
pub fn node_rect(origin: egui::Pos2, height: f32) -> Rect {
    Rect::from_min_size(origin, Vec2::new(LINE_X * 2.0, height))
}
