//! Управление контекстом диалога: подсчёт токенов, лимиты и автосжатие.
//!
//! Модуль не знает про GUI: он работает с вектором сообщений и возвращает
//! результат сжатия, а решение «показывать ли предупреждение» принимает UI.

use crate::client::estimate_tokens;
use crate::storage::ChatMessage;

/// Насколько заполнено контекстное окно.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    /// Меньше порога предупреждения.
    Ok,
    /// Приближаемся к лимиту (жёлтый).
    Warm,
    /// Почти упёрлись (красный).
    Danger,
}

impl Fill {
    /// Порог «жёлтого» и «красного» в процентах.
    pub const WARN_PERCENT: f32 = 75.0;
    pub const DANGER_PERCENT: f32 = 90.0;

    pub fn from_percent(percent: f32) -> Self {
        if percent >= Self::DANGER_PERCENT {
            Self::Danger
        } else if percent >= Self::WARN_PERCENT {
            Self::Warm
        } else {
            Self::Ok
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Ok => "в норме",
            Self::Warm => "близко к лимиту",
            Self::Danger => "переполнение",
        }
    }
}

/// Сводка по заполнению контекста.
#[derive(Debug, Clone, Copy)]
pub struct ContextStats {
    pub tokens: u32,
    pub limit: u32,
    pub percent: f32,
    pub fill: Fill,
}

impl ContextStats {
    pub fn measure(messages: &[ChatMessage], limit: u32) -> Self {
        let tokens: u32 = messages
            .iter()
            .map(|m| estimate_tokens(&m.content) + 4)
            .sum();
        let limit = limit.max(1);
        let percent = (tokens as f32 / limit as f32 * 100.0).min(999.0);
        Self {
            tokens,
            limit,
            percent,
            fill: Fill::from_percent(percent),
        }
    }
}

/// Настройки автосжатия.
#[derive(Debug, Clone, Copy)]
pub struct CompressPolicy {
    /// Порог в процентах, после которого сжимаем.
    pub threshold_percent: f32,
    /// Сколько последних сообщений оставить без изменений.
    #[allow(dead_code)]
    pub keep_last: usize,
}

impl Default for CompressPolicy {
    fn default() -> Self {
        Self {
            threshold_percent: 85.0,
            keep_last: 6,
        }
    }
}

/// Результат сжатия.
#[derive(Debug, Clone, Default)]
pub struct Compression {
    /// Что реально сжали (пусто — не потребовалось).
    #[allow(dead_code)]
    pub compressed: bool,
    /// Сколько сообщений заменено сводкой.
    pub replaced: usize,
    /// Текст сводки (для отображения и отладки).
    #[allow(dead_code)]
    pub summary: String,
}

/// Проверяет, пора ли сжимать контекст.
pub fn needs_compression(stats: &ContextStats, policy: &CompressPolicy) -> bool {
    stats.percent >= policy.threshold_percent && stats.tokens > 0
}

/// Готовит запрос к модели, который построит сводку старой части диалога.
///
/// Возвращает текст промпта; сам вызов модели делает вызывающая сторона,
/// потому что она знает про стриминг и клиента.
pub fn summary_prompt(messages: &[ChatMessage]) -> String {
    let mut transcript = String::new();
    for msg in messages {
        let role = match msg.role {
            crate::storage::Role::User => "Пользователь",
            crate::storage::Role::Assistant => "Ассистент",
            crate::storage::Role::System => "Система",
        };
        transcript.push_str(&format!("{role}: {}\n", truncate_chars(&msg.content, 1200)));
    }
    format!(
        "Сожми этот фрагмент диалога в компактную сводку на русском языке.\n\
         Сохрани: о чём договорились, какие факты и решения важны, что осталось сделать.\n\
         Отвечай только сводкой, без вступлений, максимум 12 строк.\n\n\
         --- Диалог ---\n{transcript}"
    )
}

/// Заменяет старые сообщения одной сводкой, оставляя последние `keep_last`.
///
/// Сводка вставляется как system-сообщение с пометкой «сжато», чтобы UI
/// мог показать это визуально, а модель — не путать со словами пользователя.
pub fn apply_compression(
    messages: &mut Vec<ChatMessage>,
    summary: &str,
    keep_last: usize,
) -> Compression {
    if messages.len() <= keep_last {
        return Compression::default();
    }
    let cut = messages.len() - keep_last;
    let replaced = cut;

    let mut compact = ChatMessage::new(
        crate::storage::Role::System,
        format!("[сжато] Ранее в диалоге:\n{}", summary.trim()),
    );
    compact.agent = Some("compressor".to_string());

    messages.drain(..cut);
    messages.insert(0, compact);

    Compression {
        compressed: true,
        replaced,
        summary: summary.trim().to_string(),
    }
}

/// Обрезка по символам, а не по байтам (кириллица).
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{ChatMessage, Role};

    fn msg(role: Role, text: &str) -> ChatMessage {
        ChatMessage::new(role, text)
    }

    #[test]
    fn percent_and_fill_thresholds() {
        assert_eq!(Fill::from_percent(10.0), Fill::Ok);
        assert_eq!(Fill::from_percent(75.0), Fill::Warm);
        assert_eq!(Fill::from_percent(89.9), Fill::Warm);
        assert_eq!(Fill::from_percent(90.0), Fill::Danger);
    }

    #[test]
    fn stats_measure_grows_with_text() {
        let short = vec![msg(Role::User, "привет")];
        let long = vec![msg(Role::User, &"слово ".repeat(500))];
        let a = ContextStats::measure(&short, 4096);
        let b = ContextStats::measure(&long, 4096);
        assert!(b.tokens > a.tokens);
        assert!(b.percent > a.percent);
    }

    #[test]
    fn empty_dialog_is_zero_percent() {
        let stats = ContextStats::measure(&[], 4096);
        assert_eq!(stats.tokens, 0);
        assert_eq!(stats.percent, 0.0);
    }

    #[test]
    fn compression_not_needed_below_threshold() {
        let stats = ContextStats {
            tokens: 100,
            limit: 4096,
            percent: 10.0,
            fill: Fill::Ok,
        };
        assert!(!needs_compression(&stats, &CompressPolicy::default()));
    }

    #[test]
    fn compression_needed_above_threshold() {
        let stats = ContextStats {
            tokens: 4000,
            limit: 4096,
            percent: 97.0,
            fill: Fill::Danger,
        };
        assert!(needs_compression(&stats, &CompressPolicy::default()));
    }

    #[test]
    fn apply_keeps_last_and_inserts_summary() {
        let mut messages: Vec<ChatMessage> = (0..10)
            .map(|i| msg(Role::User, &format!("сообщение {i}")))
            .collect();
        let result = apply_compression(&mut messages, "краткая сводка", 4);

        assert!(result.compressed);
        assert_eq!(result.replaced, 6);
        // 1 сводка + 4 оставшихся
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0].role, Role::System);
        assert!(messages[0].content.contains("[сжато]"));
        assert!(messages[0].content.contains("краткая сводка"));
        assert_eq!(messages[4].content, "сообщение 9");
    }

    #[test]
    fn apply_noop_when_too_few_messages() {
        let mut messages = vec![msg(Role::User, "один"), msg(Role::Assistant, "два")];
        let result = apply_compression(&mut messages, "сводка", 6);
        assert!(!result.compressed);
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn summary_prompt_contains_transcript() {
        let messages = vec![
            msg(Role::User, "как собрать проект"),
            msg(Role::Assistant, "через cargo build"),
        ];
        let prompt = summary_prompt(&messages);
        assert!(prompt.contains("как собрать проект"));
        assert!(prompt.contains("через cargo build"));
        assert!(prompt.contains("сводку"));
    }

    #[test]
    fn truncate_is_char_safe() {
        let text = "привет мир";
        let cut = truncate_chars(text, 6);
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), 7);
        assert_eq!(truncate_chars("коротко", 100), "коротко");
    }
}