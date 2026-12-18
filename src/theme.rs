//! CyberPunk-тема Solo: мощь, простота, скорость.
//!
//! Один источник правды для цветов, отступов и стилей виджетов.
//! Палитра намеренно тёмная и контрастная: неоновые акценты используются
//! редко, чтобы интерфейс читался, а не светился.

use egui::{Color32, CornerRadius, FontId, Margin, Stroke, Vec2};

// ---- Базовая палитра ----------------------------------------------------

/// Глубокий фон окна — почти чёрный с холодным подтоном.
pub const BG: Color32 = Color32::from_rgb(0x05, 0x06, 0x09);
/// Фон панелей (сайдбар, топбар).
pub const PANEL: Color32 = Color32::from_rgb(0x0A, 0x0C, 0x11);
/// Фон карточек и сообщений.
pub const PANEL_2: Color32 = Color32::from_rgb(0x10, 0x13, 0x1A);
/// Поднятые элементы: активные вкладки, наведение.
pub const PANEL_3: Color32 = Color32::from_rgb(0x17, 0x1B, 0x24);
/// Совсем светлый слой для полей ввода.
#[allow(dead_code)]
pub const PANEL_4: Color32 = Color32::from_rgb(0x1D, 0x22, 0x2D);
/// Границы: тонкие, но заметные.
pub const BORDER: Color32 = Color32::from_rgb(0x24, 0x2A, 0x38);
/// Яркая граница для активных элементов.
pub const BORDER_HI: Color32 = Color32::from_rgb(0x35, 0x3E, 0x52);

// ---- Текст: главное для читаемости --------------------------------------

/// Основной текст. Почти белый — контраст с `PANEL_2` больше 12:1.
pub const TEXT: Color32 = Color32::from_rgb(0xE9, 0xED, 0xF5);
/// Вторичный текст: подписи, метаданные.
pub const MUTED: Color32 = Color32::from_rgb(0x94, 0x9F, 0xB5);
/// Третичный: совсем тихие подписи, но всё ещё читаемые.
pub const FAINT: Color32 = Color32::from_rgb(0x64, 0x6E, 0x82);

// ---- Неоновые акценты ---------------------------------------------------

/// Основной акцент: электрический циан — «скорость».
pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0xE0, 0xFF);
/// Второй акцент: маджента — «мощь», агенты и предупреждения.
pub const MAGENTA: Color32 = Color32::from_rgb(0xFF, 0x2E, 0x97);
/// Третий: янтарный — таймеры, сжатие, внимание.
pub const YELLOW: Color32 = Color32::from_rgb(0xFF, 0xB0, 0x20);
/// Успех: неоновый зелёный.
pub const GREEN: Color32 = Color32::from_rgb(0x2B, 0xE8, 0x7F);
/// Ошибка: горячий красный.
pub const RED: Color32 = Color32::from_rgb(0xFF, 0x4D, 0x6A);
/// Информация: фиолетово-синий.
pub const BLUE: Color32 = Color32::from_rgb(0x7A, 0x9C, 0xFF);

// ---- Геометрия ----------------------------------------------------------

/// Радиус скругления карточек.
pub const RADIUS: u8 = 10;
/// Радиус кнопок и полей.
pub const RADIUS_SM: u8 = 7;
/// Внутренние отступы карточки.
pub const CARD_MARGIN: i8 = 14;
/// Высота стандартной кнопки.
pub const BUTTON_H: f32 = 30.0;

/// Полупрозрачная версия цвета — для подложек и свечения.
pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Мягкое свечение акцента: используется под важными элементами.
#[allow(dead_code)]
pub fn glow(color: Color32) -> Color32 {
    with_alpha(color, 22)
}

/// Подложка чипа/тега.
pub fn chip_bg(color: Color32) -> Color32 {
    with_alpha(color, 26)
}

/// Граница чипа.
pub fn chip_border(color: Color32) -> Color32 {
    with_alpha(color, 110)
}

// ---- Единые стили виджетов ---------------------------------------------

/// Рамка карточки: мягкий фон, тонкая граница, ровные отступы.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL_2)
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(CARD_MARGIN, 12))
        .stroke(Stroke::new(1.0_f32, BORDER))
}

/// Карточка с акцентной границей — активная или важная.
#[allow(dead_code)]
pub fn card_accent(color: Color32) -> egui::Frame {
    card().stroke(Stroke::new(1.0_f32, with_alpha(color, 120)))
}

/// Панель (сайдбар, топбар): без скруглений, только разделитель.
pub fn panel() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(12, 10))
        .stroke(Stroke::new(1.0_f32, BORDER))
}

/// Шапка модального окна.
#[allow(dead_code)]
pub fn modal_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL_2)
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(16, 14))
        .stroke(Stroke::new(1.0_f32, BORDER_HI))
}

/// Расстояние между блоками по вертикали.
#[allow(dead_code)]
pub const GAP: f32 = 10.0;
/// Малое расстояние.
pub const GAP_SM: f32 = 6.0;

/// Единый стиль кнопки: тёмный фон, чёткая граница, читаемый текст.
pub fn button(text: impl Into<String>) -> egui::Button<'static> {
    let text: String = text.into();
    egui::Button::new(egui::RichText::new(text).size(12.5).color(TEXT))
        .fill(PANEL_3)
        .stroke(Stroke::new(1.0_f32, BORDER_HI))
        .corner_radius(CornerRadius::same(RADIUS_SM))
        .min_size(Vec2::new(0.0, BUTTON_H))
}

/// Главная кнопка: акцентная заливка, тёмный текст.
pub fn button_primary(text: impl Into<String>) -> egui::Button<'static> {
    let text: String = text.into();
    egui::Button::new(
        egui::RichText::new(text)
            .size(12.5)
            .strong()
            .color(BG),
    )
    .fill(ACCENT)
    .stroke(Stroke::new(1.0_f32, ACCENT))
    .corner_radius(CornerRadius::same(RADIUS_SM))
    .min_size(Vec2::new(0.0, BUTTON_H))
}

/// Второстепенная кнопка: прозрачная, проявляется на наведении.
pub fn button_ghost(text: impl Into<String>) -> egui::Button<'static> {
    let text: String = text.into();
    egui::Button::new(egui::RichText::new(text).size(12.0).color(MUTED))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(RADIUS_SM))
}

/// Опасное действие: красный текст и граница.
#[allow(dead_code)]
pub fn button_danger(text: impl Into<String>) -> egui::Button<'static> {
    let text: String = text.into();
    egui::Button::new(egui::RichText::new(text).size(12.0).color(RED))
        .fill(with_alpha(RED, 20))
        .stroke(Stroke::new(1.0_f32, with_alpha(RED, 120)))
        .corner_radius(CornerRadius::same(RADIUS_SM))
}

// ---- Типографика --------------------------------------------------------

pub fn font_body() -> FontId {
    // Крупнее стандартного: длинный текст должен читаться без напряжения.
    FontId::proportional(14.5)
}
pub fn font_mono() -> FontId {
    FontId::monospace(12.5)
}
#[allow(dead_code)]
pub fn font_small() -> FontId {
    FontId::proportional(11.0)
}
pub fn font_tiny() -> FontId {
    FontId::proportional(10.0)
}
pub fn font_heading() -> FontId {
    FontId::proportional(17.0)
}

/// Применяет тему к контексту egui. Вызывается один раз при старте.
pub fn install(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL_2;
    visuals.extreme_bg_color = Color32::from_rgb(0x03, 0x04, 0x06);
    visuals.faint_bg_color = PANEL_2;
    visuals.override_text_color = Some(TEXT);
    visuals.hyperlink_color = ACCENT;

    // Неинтерактивные элементы — минимализм, без лишних рамок.
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_SM);

    // Кнопки и селекты в покое.
    visuals.widgets.inactive.bg_fill = PANEL_3;
    visuals.widgets.inactive.weak_bg_fill = PANEL_3;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_HI);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_SM);

    // Наведение: подсветка цианом.
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x22, 0x28, 0x35);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x22, 0x28, 0x35);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, with_alpha(ACCENT, 160));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_SM);

    // Нажатие: ярче.
    visuals.widgets.active.bg_fill = Color32::from_rgb(0x2A, 0x32, 0x42);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0x2A, 0x32, 0x42);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_SM);

    visuals.selection.bg_fill = with_alpha(ACCENT, 58);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_HI);
    visuals.window_corner_radius = CornerRadius::same(RADIUS);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.striped = false;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = BUTTON_H;
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    style.text_styles.insert(egui::TextStyle::Small, font_tiny());
    style.text_styles.insert(egui::TextStyle::Body, font_body());
    style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(12.5));
    style.text_styles.insert(egui::TextStyle::Monospace, font_mono());
    style.text_styles.insert(egui::TextStyle::Heading, font_heading());
    ctx.set_style(style);
}

/// Цвет тега по типу действия.
pub fn tag_color(kind: &str) -> Color32 {
    match kind {
        "tool" => ACCENT,
        "delegate" => MAGENTA,
        "answer" => GREEN,
        "context" => YELLOW,
        "error" => RED,
        "voice" => BLUE,
        "pipeline" => GREEN,
        "escalation" => MAGENTA,
        _ => MUTED,
    }
}
