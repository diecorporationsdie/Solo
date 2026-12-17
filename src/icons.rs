//! Векторные иконки, нарисованные Painter'ом.
//!
//! Встроенные шрифты egui (Hack, Ubuntu-Light, NotoEmoji) не содержат
//! символов вроде ⚙ ⧉ ⤴ ⟳ ✕ — они заменяются пустыми квадратиками.
//! Поэтому все иконки рисуются линиями и дугами: одинаково на Windows,
//! Linux и macOS, без внешних файлов шрифтов.

use std::f32::consts::PI;

use egui::{Color32, Painter, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};

/// Доступные иконки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // набор полный: часть иконок зарезервирована под панели
pub enum Icon {
    Plus,
    Gear,
    Refresh,
    Power,
    Log,
    Chat,
    Clock,
    Send,
    Stop,
    Copy,
    ToPrompt,
    Trash,
    Play,
    Edit,
    Close,
    ArrowUp,
    ArrowDown,
    ArrowTop,
    ArrowBottom,
    Check,
    Warn,
    Cpu,
    Gpu,
    Folder,
    Brain,
}

/// Отрисовывает иконку в прямоугольнике `rect`.
pub fn draw(painter: &Painter, icon: Icon, rect: Rect, color: Color32, stroke: f32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let half = s / 2.0;
    let line = Stroke::new(stroke, color);
    let p = |x: f32, y: f32| Pos2::new(c.x + x * half, c.y + y * half);

    match icon {
        Icon::Plus => {
            painter.line_segment([p(-0.7, 0.0), p(0.7, 0.0)], line);
            painter.line_segment([p(0.0, -0.7), p(0.0, 0.7)], line);
        }
        Icon::Gear => {
            // Восемь зубцов вокруг центральной окружности.
            painter.circle_stroke(c, s * 0.17, line);
            for i in 0..8 {
                let angle = i as f32 * PI / 4.0;
                let (sin, cos) = angle.sin_cos();
                painter.line_segment(
                    [
                        p(cos * 0.36, sin * 0.36),
                        p(cos * 0.72, sin * 0.72),
                    ],
                    line,
                );
            }
        }
        Icon::Refresh => {
            painter.circle_stroke(c, half * 0.62, line);
            // Стрелка на конце дуги.
            let tip = p(0.62, -0.30);
            painter.line_segment([tip, p(0.34, -0.52)], line);
            painter.line_segment([tip, p(0.70, 0.02)], line);
        }
        Icon::Power => {
            painter.circle_stroke(c, half * 0.62, line);
            painter.line_segment([p(0.0, -0.78), p(0.0, -0.16)], line);
        }
        Icon::Log => {
            painter.rect_stroke(
                Rect::from_center_size(c, egui::vec2(s * 0.74, s * 0.62)),
                2.0,
                line,
                egui::StrokeKind::Inside,
            );
            painter.line_segment([p(-0.26, -0.14), p(0.26, -0.14)], line);
            painter.line_segment([p(-0.26, 0.14), p(0.16, 0.14)], line);
        }
        Icon::Chat => {
            let bubble = Rect::from_center_size(
                Pos2::new(c.x, c.y - s * 0.05),
                egui::vec2(s * 0.82, s * 0.6),
            );
            painter.rect_stroke(bubble, 3.0, line, egui::StrokeKind::Inside);
            // Хвостик.
            painter.line_segment([p(-0.12, 0.25), p(-0.12, 0.44)], line);
            painter.line_segment([p(-0.12, 0.44), p(-0.34, 0.25)], line);
        }
        Icon::Clock => {
            painter.circle_stroke(c, half * 0.72, line);
            painter.line_segment([c, p(0.0, -0.42)], line);
            painter.line_segment([c, p(0.32, 0.06)], line);
        }
        Icon::Send => {
            // Треугольник «бумажный самолёт».
            painter.line_segment([p(-0.72, -0.46), p(0.74, 0.0)], line);
            painter.line_segment([p(0.74, 0.0), p(-0.72, 0.46)], line);
            painter.line_segment([p(-0.72, 0.46), p(-0.28, 0.0)], line);
            painter.line_segment([p(-0.28, 0.0), p(-0.72, -0.46)], line);
        }
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(c, Vec2::splat(s * 0.52)),
                1.0,
                color,
            );
        }
        Icon::Copy => {
            let front = Rect::from_center_size(
                Pos2::new(c.x + s * 0.08, c.y + s * 0.08),
                Vec2::splat(s * 0.5),
            );
            let back = Rect::from_center_size(
                Pos2::new(c.x - s * 0.1, c.y - s * 0.1),
                Vec2::splat(s * 0.5),
            );
            painter.rect_stroke(back, 2.0, line, egui::StrokeKind::Inside);
            painter.rect_stroke(front, 2.0, line, egui::StrokeKind::Inside);
        }
        Icon::ToPrompt => {
            // Стрелка вверх, входящая в «поле».
            painter.line_segment([p(0.0, 0.46), p(0.0, -0.5)], line);
            painter.line_segment([p(0.0, -0.5), p(-0.36, -0.14)], line);
            painter.line_segment([p(0.0, -0.5), p(0.36, -0.14)], line);
            painter.line_segment([p(-0.62, 0.72), p(0.62, 0.72)], line);
        }
        Icon::Trash => {
            painter.line_segment([p(-0.5, -0.5), p(0.5, -0.5)], line);
            painter.line_segment([p(-0.16, -0.5), p(-0.16, -0.72)], line);
            painter.line_segment([p(0.16, -0.5), p(0.16, -0.72)], line);
            painter.line_segment([p(-0.16, -0.72), p(0.16, -0.72)], line);
            painter.line_segment([p(-0.4, -0.5), p(-0.3, 0.7)], line);
            painter.line_segment([p(0.4, -0.5), p(0.3, 0.7)], line);
            painter.line_segment([p(-0.3, 0.7), p(0.3, 0.7)], line);
        }
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![p(-0.44, -0.62), p(0.66, 0.0), p(-0.44, 0.62)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Edit => {
            painter.line_segment([p(-0.6, 0.6), p(-0.34, 0.5)], line);
            painter.line_segment([p(-0.34, 0.5), p(0.56, -0.4)], line);
            painter.line_segment([p(0.56, -0.4), p(0.34, -0.62)], line);
            painter.line_segment([p(0.34, -0.62), p(-0.6, 0.6)], line);
        }
        Icon::Close => {
            painter.line_segment([p(-0.5, -0.5), p(0.5, 0.5)], line);
            painter.line_segment([p(0.5, -0.5), p(-0.5, 0.5)], line);
        }
        Icon::ArrowUp => {
            painter.line_segment([p(0.0, 0.55), p(0.0, -0.55)], line);
            painter.line_segment([p(0.0, -0.55), p(-0.38, -0.17)], line);
            painter.line_segment([p(0.0, -0.55), p(0.38, -0.17)], line);
        }
        Icon::ArrowDown => {
            painter.line_segment([p(0.0, -0.55), p(0.0, 0.55)], line);
            painter.line_segment([p(0.0, 0.55), p(-0.38, 0.17)], line);
            painter.line_segment([p(0.0, 0.55), p(0.38, 0.17)], line);
        }
        Icon::ArrowTop => {
            painter.line_segment([p(0.0, 0.6), p(0.0, -0.3)], line);
            painter.line_segment([p(0.0, -0.3), p(-0.38, 0.08)], line);
            painter.line_segment([p(0.0, -0.3), p(0.38, 0.08)], line);
            painter.line_segment([p(-0.55, -0.62), p(0.55, -0.62)], line);
        }
        Icon::ArrowBottom => {
            painter.line_segment([p(0.0, -0.6), p(0.0, 0.3)], line);
            painter.line_segment([p(0.0, 0.3), p(-0.38, -0.08)], line);
            painter.line_segment([p(0.0, 0.3), p(0.38, -0.08)], line);
            painter.line_segment([p(-0.55, 0.62), p(0.55, 0.62)], line);
        }
        Icon::Check => {
            painter.line_segment([p(-0.55, 0.02), p(-0.12, 0.46)], line);
            painter.line_segment([p(-0.12, 0.46), p(0.58, -0.46)], line);
        }
        Icon::Warn => {
            painter.add(egui::Shape::convex_polygon(
                vec![p(0.0, -0.66), p(0.68, 0.56), p(-0.68, 0.56)],
                Color32::TRANSPARENT,
                line,
            ));
            painter.line_segment([p(0.0, -0.16), p(0.0, 0.2)], line);
            painter.circle_filled(p(0.0, 0.4), stroke * 0.75, color);
        }
        Icon::Cpu => {
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(s * 0.6)),
                2.0,
                line,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(s * 0.26)),
                1.0,
                line,
                egui::StrokeKind::Inside,
            );
            // Ножки.
            for i in [-0.2_f32, 0.2] {
                painter.line_segment([p(i, -0.3), p(i, -0.62)], line);
                painter.line_segment([p(i, 0.3), p(i, 0.62)], line);
                painter.line_segment([p(-0.3, i), p(-0.62, i)], line);
                painter.line_segment([p(0.3, i), p(0.62, i)], line);
            }
        }
        Icon::Gpu => {
            // Плата с вентилятором.
            painter.rect_stroke(
                Rect::from_center_size(c, egui::vec2(s * 0.86, s * 0.56)),
                2.0,
                line,
                egui::StrokeKind::Inside,
            );
            painter.circle_stroke(Pos2::new(c.x - s * 0.14, c.y), s * 0.16, line);
            for i in 0..4 {
                let angle = i as f32 * PI / 2.0 + PI / 4.0;
                let (sin, cos) = angle.sin_cos();
                painter.line_segment(
                    [
                        Pos2::new(c.x - s * 0.14, c.y),
                        Pos2::new(
                            c.x - s * 0.14 + cos * s * 0.15,
                            c.y + sin * s * 0.15,
                        ),
                    ],
                    line,
                );
            }
            painter.line_segment([p(0.42, -0.28), p(0.42, 0.28)], line);
        }
        Icon::Folder => {
            let top = Rect::from_center_size(
                Pos2::new(c.x - s * 0.16, c.y - s * 0.24),
                egui::vec2(s * 0.4, s * 0.18),
            );
            painter.rect_stroke(top, 2.0, line, egui::StrokeKind::Inside);
            let body = Rect::from_center_size(
                Pos2::new(c.x, c.y + s * 0.08),
                egui::vec2(s * 0.82, s * 0.52),
            );
            painter.rect_stroke(body, 2.0, line, egui::StrokeKind::Inside);
        }
        Icon::Brain => {
            // Три «узла» и связи — символ инструментов/агента.
            painter.circle_stroke(c, half * 0.28, line);
            painter.circle_stroke(p(-0.55, -0.55), half * 0.2, line);
            painter.circle_stroke(p(0.55, 0.55), half * 0.2, line);
            painter.line_segment([p(-0.42, -0.42), p(-0.18, -0.18)], line);
            painter.line_segment([p(0.42, 0.42), p(0.18, 0.18)], line);
        }
    }
}

/// Кнопка-иконка с подложкой: удобно для панелей инструментов.
pub fn toolbar_button(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    tint: Color32,
    tooltip: &str,
) -> Response {
    toolbar_button_enabled(ui, icon, size, tint, tooltip, true)
}

/// То же, но с возможностью отключить.
pub fn toolbar_button_enabled(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    tint: Color32,
    tooltip: &str,
    enabled: bool,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let hovered = enabled && response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, 4.0, ui.visuals().widgets.hovered.bg_fill);
    }
    let color = if !enabled {
        tint.gamma_multiply(0.45)
    } else if hovered {
        Color32::WHITE
    } else {
        tint
    };
    draw(
        ui.painter(),
        icon,
        rect.shrink(size * 0.2),
        color,
        1.5,
    );
    if !tooltip.is_empty() {
        response.clone().on_hover_text(tooltip)
    } else {
        response
    }
}
