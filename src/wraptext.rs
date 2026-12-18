//! Перенос текста по словам для уведомлений, тостов и плашек.
//!
//! egui переносит строку по любому месту, поэтому в узкой плашке появлялись
//! строки из одной буквы или короткого обрывка («и», «а», «…»). Здесь перенос
//! делается заранее и по правилам: только по словам, а длинные токены (пути,
//! URL, идентификаторы) рубятся на фрагменты не короче `min_fragment`.

/// Длина фрагмента по умолчанию: короче этого строку не начинаем.
pub const MIN_FRAGMENT: usize = 6;

/// Сколько символов в строке уведомления по умолчанию.
#[allow(dead_code)]
pub const MAX_CHARS: usize = 68;

/// Ширина символа для перевода пикселей в символы (моноширинный шрифт 11–12 px).
pub const CHAR_WIDTH: f32 = 6.6;

/// Перенос по словам с защитой от коротких фрагментов.
pub fn wrap(text: &str, max_chars: usize, min_fragment: usize) -> String {
    let max_chars = max_chars.max(min_fragment.max(2) + 1);
    let min_fragment = min_fragment.max(1);
    let mut out: Vec<String> = Vec::new();

    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim_end();
        if trimmed.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        for line in wrap_paragraph(trimmed, max_chars, min_fragment) {
            out.push(line);
        }
    }
    out.join("\n")
}

/// Перенос для ограниченной ширины в пикселях.
pub fn wrap_for_width(text: &str, width_px: f32, min_fragment: usize) -> String {
    let chars = (width_px / CHAR_WIDTH).floor().max(8.0) as usize;
    wrap(text, chars.min(MAX_CHARS.max(chars.min(200))), min_fragment)
}

/// Разбивает один абзац на строки.
fn wrap_paragraph(text: &str, max_chars: usize, min_fragment: usize) -> Vec<String> {
    let mut lines: Vec<Vec<String>> = vec![Vec::new()];
    for word in text.split_whitespace() {
        if word.chars().count() > max_chars {
            // Длинный токен: выносим на свою строку и режем по кускам.
            if !lines.last().map(|l| l.is_empty()).unwrap_or(true) {
                lines.push(Vec::new());
            }
            for chunk in split_long_word(word, max_chars, min_fragment) {
                if !lines.last().map(|l| l.is_empty()).unwrap_or(true) {
                    lines.push(Vec::new());
                }
                lines.last_mut().expect("строка есть").push(chunk);
            }
            continue;
        }
        let current: usize = lines
            .last()
            .map(|line| line.iter().map(|w| w.chars().count()).sum::<usize>() + line.len())
            .unwrap_or(0);
        let needed = word.chars().count() + usize::from(current > 0);
        if current + needed > max_chars && !lines.last().map(|l| l.is_empty()).unwrap_or(true) {
            lines.push(Vec::new());
        }
        lines.last_mut().expect("строка есть").push(word.to_string());
    }

    separate_short_orphans(&mut lines, max_chars, min_fragment);

    let mut out: Vec<String> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        out.push(line.join(" "));
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Не оставляем короткое слово одиноким в начале строки.
///
/// Если строка начинается словом короче `min_fragment`, переносим его на
/// предыдущую строку; не влезло — спускаем на эту строку ещё одно слово, чтобы
/// коротышка не была первой.
fn separate_short_orphans(
    lines: &mut Vec<Vec<String>>,
    max_chars: usize,
    min_fragment: usize,
) {
    let mut index = 1usize;
    while index < lines.len() {
        let short = lines[index]
            .first()
            .map(|word| word.chars().count() < min_fragment)
            .unwrap_or(false);
        if !short {
            index += 1;
            continue;
        }
        let previous_len: usize = lines[index - 1]
            .iter()
            .map(|w| w.chars().count())
            .sum::<usize>()
            + lines[index - 1].len();
        let orphan_len = lines[index][0].chars().count();
        if previous_len + 1 + orphan_len <= max_chars && index > 0 {
            let word = lines[index].remove(0);
            lines[index - 1].push(word);
            if lines[index].is_empty() {
                lines.remove(index);
            }
            continue;
        }
        // Не влезло: переносим вниз последнее слово предыдущей строки,
        // чтобы новая строка начиналась не с короткого обрывка.
        if lines[index - 1].len() > 1 {
            let moved = lines[index - 1].pop().unwrap_or_default();
            lines[index].insert(0, moved);
            let width: usize = lines[index]
                .iter()
                .map(|w| w.chars().count())
                .sum::<usize>()
                + lines[index].len();
            if width > max_chars {
                // Двигали зря — возвращаем как было.
                let back = lines[index].remove(0);
                lines[index - 1].push(back);
            }
        }
        index += 1;
    }
}

/// Режет длинное слово на куски, не оставляя хвост короче `min_fragment`.
fn split_long_word(word: &str, max_chars: usize, min_fragment: usize) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut chunks: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let remaining = chars.len() - start;
        if remaining <= max_chars {
            chunks.push(chars[start..].iter().collect());
            break;
        }
        let mut take = max_chars;
        if remaining - take < min_fragment {
            // Хвост был бы короче минимума — отдаём ему больше места.
            take = remaining - min_fragment;
        }
        let take = take.max(1);
        chunks.push(chars[start..start + take].iter().collect());
        start += take;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible_len(line: &str) -> usize {
        line.chars().count()
    }

    #[test]
    fn wraps_by_words_without_breaking_them() {
        let text = "Уведомление о том, что модель закончила генерацию ответа";
        let wrapped = wrap(text, 24, MIN_FRAGMENT);
        for line in wrapped.lines() {
            assert!(
                visible_len(line) <= 24,
                "строка длиннее лимита: `{line}`"
            );
            // Ни один фрагмент не разорван внутри слова.
            for word in line.split_whitespace() {
                assert!(
                    text.split_whitespace().any(|origin| origin == word),
                    "слово разорвано: `{word}`"
                );
            }
        }
    }

    #[test]
    fn short_orphan_never_starts_a_line() {
        // «и» не должно оказаться первым словом строки.
        let text = "Длинное сообщение уведомления и ещё немного текста";
        let wrapped = wrap(text, 22, MIN_FRAGMENT);
        for line in wrapped.lines().skip(1) {
            let first = line.split_whitespace().next().unwrap_or("");
            assert!(
                first.chars().count() >= MIN_FRAGMENT,
                "короткий обрывок начал строку: `{line}`"
            );
        }
    }

    #[test]
    fn long_tokens_split_into_long_enough_chunks() {
        let path = "C:/Users/user/Desktop/Solo/data/logs/task_states.json";
        let wrapped = wrap(path, 20, MIN_FRAGMENT);
        let lines: Vec<&str> = wrapped.lines().collect();
        assert!(lines.len() > 1, "длинный путь должен быть разбит");
        for (idx, line) in lines.iter().enumerate() {
            assert!(visible_len(line) <= 20, "`{line}`");
            if idx + 1 != lines.len() {
                assert!(
                    visible_len(line) >= MIN_FRAGMENT,
                    "кусок длинного слова короче минимума: `{line}`"
                );
            }
        }
    }

    #[test]
    fn keeps_explicit_line_breaks() {
        let wrapped = wrap("первая строка\nвторая строка", 40, MIN_FRAGMENT);
        assert_eq!(wrapped, "первая строка\nвторая строка");
    }

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(wrap("Готово", 40, MIN_FRAGMENT), "Готово");
        assert_eq!(wrap("", 40, MIN_FRAGMENT), "");
    }

    #[test]
    fn wrap_for_width_limits_by_pixels() {
        // 132 px ≈ 20 символов: строка не должна быть шире.
        let wrapped = wrap_for_width("Уведомление о готовности ответа модели", 132.0, 4);
        for line in wrapped.lines() {
            assert!(visible_len(line) <= 20, "`{line}`");
        }
    }
}
