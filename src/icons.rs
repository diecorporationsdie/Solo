//! Иконки Solo: векторные примитивы вместо SVG-путей.
//!
//! Раньше иконки описывались SVG-путями, и сложные команды (`A`, вложенные `z`)
//! разбирались с ошибками — шестерёнка превращалась в звезду, а щит в кляксу.
//! Здесь каждая иконка собирается из простых примитивов: отрезков, кругов и
//! замкнутых полигонов. Это предсказуемо, точно масштабируется и читается
//! даже в 16 px.
//!
//! Никаких шрифтов и внешних файлов: одинаково на Windows, Linux и macOS.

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
    Hourglass,
    Bolt,
    Cubes,
    Terminal,
    Shield,
    Wave,
    Eye,
    Dot,
    /// Сессия: стопка слоёв (несколько чатов с одним workspace).
    Layers,
    /// Субагент: фигура с подчинённым узлом рядом.
    Agent,
    /// Инструменты модели: гаечный ключ.
    Wrench,
    /// История контекста: список строк.
    List,
    /// Пайплайн этапов: ступени.
    Pipeline,
    /// Файл workspace.
    File,
    /// Микрофон — запись голоса.
    Mic,
    /// Динамик — озвучка ответа.
    Speaker,
    /// Раскрытый узел дерева.
    ChevronDown,
    /// Свёрнутый узел дерева.
    ChevronRight,
}

/// Один примитив иконки в системе координат 24×24.
#[derive(Clone, Copy)]
enum Prim {
    /// Отрезок.
    Line(f32, f32, f32, f32),
    /// Контур круга.
    Circle(f32, f32, f32),
    /// Залитый круг.
    Dot(f32, f32, f32),
    /// Замкнутый залитый многоугольник (пары координат).
    Poly(&'static [(f32, f32)]),
    /// Замкнутый контур-многоугольник (обводка, без заливки).
    Outline(&'static [(f32, f32)]),
    /// Ломаная линия (обводка, не замыкается).
    Chain(&'static [(f32, f32)]),
    /// Прямоугольник: x, y, ширина, высота.
    Box(f32, f32, f32, f32),
}

use Prim::{Box as Box4, Chain, Circle, Dot, Line, Outline, Poly};

/// Описание иконки: примитивы и толщина обводки по умолчанию.
fn prims(icon: Icon) -> &'static [Prim] {
    match icon {
        Icon::Plus => &[Line(12.0, 4.0, 12.0, 20.0), Line(4.0, 12.0, 20.0, 12.0)],

        Icon::Gear => &[
            // Восемь зубцов + два круга: узнаваемо, без самопересечений.
            Circle(12.0, 12.0, 6.5),
            Circle(12.0, 12.0, 2.8),
            Line(12.0, 1.5, 12.0, 5.5),
            Line(12.0, 18.5, 12.0, 22.5),
            Line(1.5, 12.0, 5.5, 12.0),
            Line(18.5, 12.0, 22.5, 12.0),
            Line(4.6, 4.6, 7.3, 7.3),
            Line(16.7, 16.7, 19.4, 19.4),
            Line(4.6, 19.4, 7.3, 16.7),
            Line(16.7, 7.3, 19.4, 4.6),
        ],

        Icon::Refresh => &[
            // Дуга почти полного круга рисуется как ломаная по точкам.
            Chain(&[
                (19.5, 12.0),
                (18.9, 15.0),
                (17.2, 17.5),
                (14.6, 19.2),
                (11.6, 19.9),
                (8.6, 19.6),
                (6.0, 18.3),
                (4.0, 16.1),
                (2.9, 13.3),
                (2.9, 10.3),
                (4.0, 7.5),
                (6.0, 5.3),
                (8.6, 4.0),
                (11.6, 3.7),
                (14.6, 4.4),
            ]),
            // Стрелка на конце дуги.
            Chain(&[(12.5, 1.6), (15.2, 4.5), (12.2, 6.6)]),
        ],

        Icon::Power => &[
            Chain(&[
                (7.6, 6.0),
                (5.4, 8.2),
                (4.2, 11.2),
                (4.4, 14.4),
                (5.9, 17.2),
                (8.4, 19.2),
                (11.4, 20.0),
                (14.5, 19.6),
                (17.2, 18.1),
                (19.1, 15.7),
                (20.0, 12.7),
                (19.7, 9.6),
                (18.3, 6.9),
                (16.0, 5.0),
            ]),
            Line(12.0, 1.5, 12.0, 11.0),
        ],

        Icon::Log => &[
            Box4(3.5, 3.5, 17.0, 17.0),
            Line(7.5, 8.5, 16.5, 8.5),
            Line(7.5, 12.0, 16.5, 12.0),
            Line(7.5, 15.5, 13.5, 15.5),
        ],

        Icon::Chat => &[
            // Пузырь: контур с хвостиком внизу слева.
            Outline(&[
                (4.0, 4.5),
                (20.0, 4.5),
                (20.0, 15.5),
                (10.0, 15.5),
                (6.0, 19.5),
                (6.0, 15.5),
                (4.0, 15.5),
            ]),
            Line(8.0, 8.5, 16.0, 8.5),
            Line(8.0, 12.0, 13.0, 12.0),
        ],

        Icon::Clock => &[
            Circle(12.0, 12.0, 9.0),
            Line(12.0, 6.5, 12.0, 12.3),
            Line(12.0, 12.3, 16.0, 14.5),
        ],

        Icon::Send => &[
            // Самолёт: два «крыла» и фюзеляж — узнаётся с первого взгляда.
            Poly(&[(21.5, 2.5), (2.5, 10.0), (9.5, 12.5)]),
            Poly(&[(21.5, 2.5), (9.5, 12.5), (12.5, 21.5)]),
            Line(2.5, 10.0, 9.5, 12.5),
        ],

        Icon::Stop => &[Poly(&[
            (6.5, 6.5),
            (17.5, 6.5),
            (17.5, 17.5),
            (6.5, 17.5),
        ])],

        Icon::Copy => &[
            Box4(9.0, 9.0, 11.5, 11.5),
            Chain(&[
                (5.5, 15.0),
                (4.0, 15.0),
                (4.0, 4.0),
                (15.0, 4.0),
                (15.0, 5.5),
            ]),
        ],

        Icon::ToPrompt => &[
            Line(12.0, 20.0, 12.0, 4.5),
            Chain(&[(5.5, 11.0), (12.0, 4.5), (18.5, 11.0)]),
        ],

        Icon::Trash => &[
            Line(3.0, 6.0, 21.0, 6.0),
            Chain(&[(8.0, 6.0), (8.0, 3.0), (16.0, 3.0), (16.0, 6.0)]),
            Chain(&[(5.5, 6.0), (6.5, 21.0), (17.5, 21.0), (18.5, 6.0)]),
            Line(10.0, 10.0, 10.5, 17.5),
            Line(14.0, 10.0, 13.5, 17.5),
        ],

        Icon::Play => &[Poly(&[(7.0, 3.5), (20.5, 12.0), (7.0, 20.5)])],

        Icon::Edit => &[
            Line(4.0, 20.0, 20.0, 20.0),
            // Карандаш: четырёхугольник с косым срезом.
            Outline(&[
                (14.5, 4.0),
                (19.0, 8.0),
                (9.0, 19.5),
                (3.5, 19.5),
                (3.5, 14.0),
            ]),
        ],

        Icon::Close => &[Line(18.0, 6.0, 6.0, 18.0), Line(6.0, 6.0, 18.0, 18.0)],

        Icon::ArrowUp => &[
            Line(12.0, 19.5, 12.0, 4.5),
            Chain(&[(5.5, 11.0), (12.0, 4.5), (18.5, 11.0)]),
        ],

        Icon::ArrowDown => &[
            Line(12.0, 4.5, 12.0, 19.5),
            Chain(&[(5.5, 13.0), (12.0, 19.5), (18.5, 13.0)]),
        ],

        Icon::ArrowTop => &[
            Line(12.0, 20.0, 12.0, 6.0),
            Chain(&[(5.5, 12.5), (12.0, 6.0), (18.5, 12.5)]),
            Line(5.0, 3.0, 19.0, 3.0),
        ],

        Icon::ArrowBottom => &[
            Line(12.0, 4.0, 12.0, 18.0),
            Chain(&[(5.5, 11.5), (12.0, 18.0), (18.5, 11.5)]),
            Line(5.0, 21.0, 19.0, 21.0),
        ],

        Icon::Check => &[Chain(&[(20.0, 6.5), (9.0, 17.5), (4.0, 12.5)])],

        Icon::Warn => &[
            // Треугольник рисуем контуром: залитый сливался с фоном.
            Outline(&[(12.0, 3.0), (22.0, 21.0), (2.0, 21.0)]),
            Line(12.0, 9.0, 12.0, 14.5),
            Dot(12.0, 17.5, 1.0),
        ],

        Icon::Cpu => &[
            Box4(7.0, 7.0, 10.0, 10.0),
            Line(4.0, 10.0, 7.0, 10.0),
            Line(4.0, 14.0, 7.0, 14.0),
            Line(17.0, 10.0, 20.0, 10.0),
            Line(17.0, 14.0, 20.0, 14.0),
            Line(10.0, 4.0, 10.0, 7.0),
            Line(14.0, 4.0, 14.0, 7.0),
            Line(10.0, 17.0, 10.0, 20.0),
            Line(14.0, 17.0, 14.0, 20.0),
        ],

        Icon::Gpu => &[
            Box4(2.0, 6.0, 20.0, 9.0),
            Box4(6.0, 9.5, 5.0, 4.0),
            Line(15.0, 9.5, 15.0, 12.5),
            Line(18.5, 9.5, 18.5, 12.5),
            Line(6.0, 15.0, 6.0, 19.0),
            Line(13.0, 15.0, 13.0, 19.0),
        ],

        Icon::Folder => &[Outline(&[
            (3.0, 6.5),
            (9.5, 6.5),
            (11.5, 8.5),
            (21.0, 8.5),
            (21.0, 19.0),
            (3.0, 19.0),
        ])],

        Icon::Brain => &[
            Line(12.0, 4.0, 12.0, 20.0),
            // Два полушария как замкнутые контуры: так они не «рассыпаются».
            Outline(&[
                (12.0, 4.5),
                (9.0, 4.5),
                (6.5, 6.5),
                (6.0, 9.5),
                (7.5, 11.5),
                (6.8, 14.0),
                (8.0, 16.5),
                (10.5, 17.0),
                (12.0, 16.0),
            ]),
            Outline(&[
                (12.0, 4.5),
                (15.0, 4.5),
                (17.5, 6.5),
                (18.0, 9.5),
                (16.5, 11.5),
                (17.2, 14.0),
                (16.0, 16.5),
                (13.5, 17.0),
                (12.0, 16.0),
            ]),
            Line(12.0, 16.5, 12.0, 20.0),
        ],

        Icon::Hourglass => &[
            // Две «чаши»: верхний и нижний треугольники, соединённые в центре.
            Line(5.0, 2.5, 19.0, 2.5),
            Line(5.0, 21.5, 19.0, 21.5),
            Chain(&[(6.5, 4.0), (12.0, 12.0), (6.5, 20.0)]),
            Chain(&[(17.5, 4.0), (12.0, 12.0), (17.5, 20.0)]),
        ],

        Icon::Bolt => &[Poly(&[
            (13.5, 2.0),
            (4.5, 13.5),
            (10.5, 13.5),
            (9.5, 22.0),
            (19.5, 10.5),
            (13.5, 10.5),
        ])],

        Icon::Cubes => &[
            Outline(&[
                (12.0, 2.5),
                (21.0, 7.5),
                (21.0, 16.5),
                (12.0, 21.5),
                (3.0, 16.5),
                (3.0, 7.5),
            ]),
            Line(12.0, 21.5, 12.0, 12.0),
            Line(3.0, 7.5, 12.0, 12.0),
            Line(21.0, 7.5, 12.0, 12.0),
        ],

        Icon::Terminal => &[
            Chain(&[(4.0, 17.0), (10.0, 11.0), (4.0, 5.0)]),
            Line(12.0, 19.0, 20.0, 19.0),
        ],

        Icon::Shield => &[Outline(&[
            // Классический щит: сверху широко, снизу сходится к острию.
            (12.0, 2.0),
            (20.5, 5.0),
            (20.5, 11.0),
            (18.0, 16.0),
            (12.0, 22.0),
            (6.0, 16.0),
            (3.5, 11.0),
            (3.5, 5.0),
        ])],

        Icon::Wave => &[
            Line(4.0, 10.0, 4.0, 14.0),
            Line(9.0, 6.0, 9.0, 18.0),
            Line(15.0, 8.0, 15.0, 16.0),
            Line(20.0, 11.0, 20.0, 13.0),
        ],

        Icon::Eye => &[
            // Глаз: два симметричных изгиба + зрачок.
            Chain(&[
                (2.5, 12.0),
                (6.0, 7.5),
                (12.0, 5.5),
                (18.0, 7.5),
                (21.5, 12.0),
            ]),
            Chain(&[
                (2.5, 12.0),
                (6.0, 16.5),
                (12.0, 18.5),
                (18.0, 16.5),
                (21.5, 12.0),
            ]),
            Circle(12.0, 12.0, 3.2),
        ],

        Icon::Dot => &[Dot(12.0, 12.0, 7.0)],

        Icon::Layers => &[
            // Три наложенных ромба: «слои» сессии.
            Chain(&[(12.0, 3.0), (21.0, 8.0), (12.0, 13.0), (3.0, 8.0), (12.0, 3.0)]),
            Chain(&[(3.0, 12.0), (12.0, 17.0), (21.0, 12.0)]),
            Chain(&[(3.0, 16.0), (12.0, 21.0), (21.0, 16.0)]),
        ],

        Icon::Agent => &[
            // Голова и плечи основного агента.
            Circle(9.5, 8.0, 3.4),
            Chain(&[
                (3.5, 20.0),
                (4.5, 15.8),
                (9.5, 13.6),
                (14.5, 15.8),
                (15.5, 20.0),
            ]),
            // Подчинённый узел справа: маленький агент.
            Circle(18.5, 12.5, 2.2),
            Chain(&[(15.5, 19.0), (16.2, 16.4), (18.5, 15.6), (20.8, 16.4), (21.5, 19.0)]),
        ],

        Icon::Wrench => &[
            // Рукоятка и рожок ключа: узнаётся без подписей.
            Line(5.0, 19.5, 14.5, 10.0),
            Chain(&[
                (13.0, 8.5),
                (15.5, 3.5),
                (19.0, 4.0),
                (20.0, 7.5),
                (15.0, 10.0),
            ]),
            Circle(5.0, 19.5, 1.6),
        ],

        Icon::List => &[
            Dot(5.0, 6.5, 1.4),
            Dot(5.0, 12.0, 1.4),
            Dot(5.0, 17.5, 1.4),
            Line(9.0, 6.5, 20.0, 6.5),
            Line(9.0, 12.0, 20.0, 12.0),
            Line(9.0, 17.5, 20.0, 17.5),
        ],

        Icon::Pipeline => &[
            // Три ступени: этапы идут снизу вверх.
            Chain(&[(3.0, 20.0), (3.0, 15.0), (10.0, 15.0)]),
            Chain(&[(10.0, 15.0), (10.0, 9.5), (17.0, 9.5)]),
            Chain(&[(17.0, 9.5), (17.0, 4.0), (21.0, 4.0)]),
            Dot(3.0, 20.0, 1.2),
        ],

        Icon::File => &[
            // Лист с загнутым углом.
            Outline(&[
                (5.0, 3.0),
                (14.0, 3.0),
                (19.0, 8.0),
                (19.0, 21.0),
                (5.0, 21.0),
            ]),
            Chain(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]),
            Line(8.0, 12.5, 16.0, 12.5),
            Line(8.0, 16.0, 16.0, 16.0),
        ],

        Icon::Mic => &[
            // Капсула микрофона и подставка.
            Outline(&[
                (9.5, 8.0),
                (9.5, 5.0),
                (12.0, 2.5),
                (14.5, 5.0),
                (14.5, 11.5),
                (12.0, 14.0),
                (9.5, 11.5),
            ]),
            Chain(&[(5.5, 10.5), (6.2, 14.0), (9.0, 17.0), (15.0, 17.0), (17.8, 14.0), (18.5, 10.5)]),
            Line(12.0, 17.0, 12.0, 21.5),
            Line(8.5, 21.5, 15.5, 21.5),
        ],

        Icon::Speaker => &[
            // Корпус динамика и две дуги звука.
            Poly(&[(4.0, 9.0), (8.0, 9.0), (12.0, 5.0), (12.0, 19.0), (8.0, 15.0), (4.0, 15.0)]),
            Chain(&[(15.5, 8.5), (17.5, 12.0), (15.5, 15.5)]),
            Chain(&[(18.5, 5.5), (21.5, 12.0), (18.5, 18.5)]),
        ],

        Icon::ChevronDown => &[Chain(&[(6.0, 9.5), (12.0, 15.5), (18.0, 9.5)])],

        Icon::ChevronRight => &[Chain(&[(9.5, 6.0), (15.5, 12.0), (9.5, 18.0)])],
    }
}

/// Отрисовывает иконку в прямоугольнике `rect`.
///
/// `stroke` — толщина линии в пикселях для контурных элементов.
pub fn draw(painter: &Painter, icon: Icon, rect: Rect, color: Color32, stroke: f32) {
    let s = rect.width().min(rect.height());
    let scale = s / 24.0;
    let origin = Pos2::new(rect.center().x - s / 2.0, rect.center().y - s / 2.0);
    let at = |x: f32, y: f32| Pos2::new(origin.x + x * scale, origin.y + y * scale);
    let line = Stroke::new(stroke, color);

    for prim in prims(icon) {
        match prim {
            Line(x1, y1, x2, y2) => {
                painter.line_segment([at(*x1, *y1), at(*x2, *y2)], line);
            }
            Circle(cx, cy, r) => {
                painter.circle_stroke(at(*cx, *cy), r * scale, line);
            }
            Dot(cx, cy, r) => {
                painter.circle_filled(at(*cx, *cy), r * scale, color);
            }
            Prim::Box(x, y, w, h) => {
                let min = at(*x, *y);
                let max = at(x + w, y + h);
                painter.rect_stroke(
                    Rect::from_min_max(min, max),
                    1.5 * scale,
                    line,
                    egui::StrokeKind::Middle,
                );
            }
            Poly(points) => {
                if points.len() >= 3 {
                    let screen: Vec<Pos2> =
                        points.iter().map(|(x, y)| at(*x, *y)).collect();
                    painter.add(filled_polygon(screen, color));
                }
            }
            Outline(points) => {
                if points.len() >= 2 {
                    let mut screen: Vec<Pos2> =
                        points.iter().map(|(x, y)| at(*x, *y)).collect();
                    // Замыкаем контур, чтобы фигура читалась цельной.
                    screen.push(screen[0]);
                    painter.add(egui::Shape::line(screen, line));
                }
            }
            Chain(points) => {
                if points.len() >= 2 {
                    let screen: Vec<Pos2> =
                        points.iter().map(|(x, y)| at(*x, *y)).collect();
                    painter.add(egui::Shape::line(screen, line));
                }
            }
        }
    }
}

/// Заливка произвольного многоугольника (в том числе вогнутого).
///
/// `Shape::convex_polygon` даёт артефакты на вогнутых контурах (молния, капля),
/// а `PathShape` с `fill` заливает корректно.
fn filled_polygon(points: Vec<Pos2>, color: Color32) -> egui::Shape {
    egui::Shape::Path(egui::epaint::PathShape {
        points,
        closed: true,
        fill: color,
        stroke: egui::epaint::PathStroke::NONE,
    })
}

// ---- Кнопки -------------------------------------------------------------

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
        ui.painter().rect_filled(
            rect,
            crate::theme::RADIUS_SM as f32,
            crate::theme::with_alpha(tint, 26),
        );
    }
    let color = if !enabled {
        tint.gamma_multiply(0.4)
    } else if hovered {
        Color32::WHITE
    } else {
        tint
    };
    draw(ui.painter(), icon, rect.shrink(size * 0.2), color, 1.7);
    if !tooltip.is_empty() {
        response.clone().on_hover_text(tooltip)
    } else {
        response
    }
}

/// Индикатор статуса: точка с мягким ореолом.
pub fn status_dot(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size * 0.5, crate::theme::with_alpha(color, 40));
    painter.circle_filled(rect.center(), size * 0.28, color);
}

/// Список всех иконок — для тестов и галереи.
#[allow(dead_code)]
pub const ALL_ICONS: &[Icon] = &[
    Icon::Plus,
    Icon::Gear,
    Icon::Refresh,
    Icon::Power,
    Icon::Log,
    Icon::Chat,
    Icon::Clock,
    Icon::Send,
    Icon::Stop,
    Icon::Copy,
    Icon::ToPrompt,
    Icon::Trash,
    Icon::Play,
    Icon::Edit,
    Icon::Close,
    Icon::ArrowUp,
    Icon::ArrowDown,
    Icon::ArrowTop,
    Icon::ArrowBottom,
    Icon::Check,
    Icon::Warn,
    Icon::Cpu,
    Icon::Gpu,
    Icon::Folder,
    Icon::Brain,
    Icon::Hourglass,
    Icon::Bolt,
    Icon::Cubes,
    Icon::Terminal,
    Icon::Shield,
    Icon::Wave,
    Icon::Eye,
    Icon::Dot,
    Icon::Layers,
    Icon::Agent,
    Icon::Wrench,
    Icon::List,
    Icon::Pipeline,
    Icon::File,
    Icon::Mic,
    Icon::Speaker,
    Icon::ChevronDown,
    Icon::ChevronRight,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Все иконки обязаны иметь хотя бы один примитив.
    #[test]
    fn every_icon_has_primitives() {
        for icon in ALL_ICONS {
            assert!(!prims(*icon).is_empty(), "у {icon:?} нет примитивов");
        }
    }

    /// Координаты примитивов должны лежать в поле 24×24 — иначе иконка
    /// вылезает за границы кнопки и выглядит обрезанной.
    #[test]
    fn all_coordinates_within_canvas() {
        for icon in ALL_ICONS {
            for prim in prims(*icon) {
                let points: Vec<(f32, f32)> = match prim {
                    Line(a, b, c, d) => vec![(*a, *b), (*c, *d)],
                    Circle(x, y, r) => vec![(x - r, y - r), (x + r, y + r)],
                    Dot(x, y, r) => vec![(x - r, y - r), (x + r, y + r)],
                    Prim::Box(x, y, w, h) => vec![(*x, *y), (x + w, y + h)],
                    Poly(p) | Outline(p) | Chain(p) => p.to_vec(),
                };
                for (x, y) in points {
                    assert!(
                        (-1.0..=25.0).contains(&x) && (-1.0..=25.0).contains(&y),
                        "{icon:?}: точка ({x}, {y}) вне поля 24×24"
                    );
                }
            }
        }
    }

    /// У каждой иконки есть заливка или обводка — пустых нет.
    #[test]
    fn no_icon_is_empty() {
        for icon in ALL_ICONS {
            let total = prims(*icon).len();
            assert!(total > 0, "{icon:?} пуста");
        }
    }

    /// Замыкание контура не должно ломать заливку: полигоны имеют ≥3 точек.
    #[test]
    fn polygons_have_enough_points() {
        for icon in ALL_ICONS {
            for prim in prims(*icon) {
                if let Poly(points) = prim {
                    assert!(
                        points.len() >= 3,
                        "{icon:?}: полигон из {} точек",
                        points.len()
                    );
                }
            }
        }
    }

    /// Ключевые иконки интерфейса присутствуют и не вырождены.
    #[test]
    fn key_icons_are_well_formed() {
        // Шестерёнка: два круга (внешний и внутренний) + зубцы.
        assert!(prims(Icon::Gear).len() >= 10, "шестерёнка слишком простая");
        // Молния: замкнутый полигон.
        assert!(matches!(prims(Icon::Bolt)[0], Poly(_)));
        // Стоп и игра — заливка.
        assert!(matches!(prims(Icon::Stop)[0], Poly(_)));
        assert!(matches!(prims(Icon::Play)[0], Poly(_)));
        // Новые иконки: у каждой есть геометрия и она в поле 24×24.
        for icon in [
            Icon::Layers,
            Icon::Agent,
            Icon::Wrench,
            Icon::List,
            Icon::Pipeline,
            Icon::File,
            Icon::Mic,
            Icon::Speaker,
            Icon::ChevronDown,
            Icon::ChevronRight,
        ] {
            assert!(!prims(icon).is_empty(), "{icon:?} пуста");
        }
        // Смысловые пары различаются геометрией, а не только цветом.
        assert_ne!(prims(Icon::Wrench).len(), prims(Icon::Gear).len());
        assert_ne!(prims(Icon::Mic).len(), prims(Icon::Speaker).len());
        // Шевроны направлены в разные стороны: сравниваем первую точку.
        match (prims(Icon::ChevronDown)[0], prims(Icon::ChevronRight)[0]) {
            (Chain(down), Chain(right)) => {
                assert!(!down.is_empty() && !right.is_empty());
                assert_ne!(down[0], right[0]);
            }
            _ => panic!("шевроны должны быть ломаными"),
        }
    }
}
