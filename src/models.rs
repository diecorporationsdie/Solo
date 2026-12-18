//! Сканирование папки `./models/` и поддержка многофайловых GGUF (шардов).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Один файл шарда: (индекс, путь, размер).
type ShardPart = (u32, PathBuf, u64);

/// Одна модель: один `.gguf` или полный набор шардов.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    /// Имя первого файла — используется как идентификатор модели в конфиге.
    pub name: String,
    /// Все файлы модели по порядку (первый передаётся в `-m`, остальные в `--shard`).
    pub shards: Vec<PathBuf>,
    /// Суммарный размер всех шардов.
    pub size: u64,
    /// Заявленное число шардов (1 для обычного файла).
    pub total: usize,
    /// Все шарды на месте.
    pub complete: bool,
    /// Проектор для мультимодальных моделей (`mmproj-*.gguf`), если найден рядом.
    pub mmproj: Option<PathBuf>,
}

impl ModelEntry {
    pub fn is_multi(&self) -> bool {
        self.total > 1
    }

    /// Размер модели в миллиардах параметров, если он есть в имени файла.
    ///
    /// Нужен, чтобы не скармливать крошечным моделям (0.5B–1.5B) схемы
    /// инструментов: они начинают отвечать JSON-вызовами вместо ответа.
    pub fn param_billions(&self) -> Option<f32> {
        parse_params(&self.name)
    }

    /// Достаточно ли модель крупная для вызова инструментов.
    ///
    /// Порог намеренно консервативный: инструменты требуют понимания схемы,
    /// и всё, что меньше 3B, обычно ломается в поток JSON.
    pub fn supports_tools(&self) -> bool {
        match self.param_billions() {
            Some(b) => b >= 3.0,
            // Размер неизвестен — не отнимаем возможность, решает пользователь.
            None => true,
        }
    }

    /// Есть ли отдельный mmproj (мультимодальность).
    pub fn has_mmproj(&self) -> bool {
        self.mmproj.is_some()
    }

    /// Отображаемое имя: для шардов — базовое имя без служебного суффикса.
    pub fn label(&self) -> String {
        match split_shard(&self.name) {
            Some((base, _, total)) => format!(
                "{base} [{}/{}]",
                (self.shards.len() as u32).min(total),
                total
            ),
            None => self.name.clone(),
        }
    }

}

/// Достаёт размер модели из имени: `qwen2.5-coder-0.5b-...` → 0.5.
///
/// Понимает варианты `0.5b`, `7B`, `32b`, а также `4x7b` (берём один эксперт).
fn parse_params(file_name: &str) -> Option<f32> {
    let lower = file_name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut best: Option<f32> = None;

    let mut idx = 0;
    while idx < bytes.len() {
        // Ищем позицию, где начинается число, за которым идёт 'b'.
        let start = idx;
        while idx < bytes.len() && (bytes[idx].is_ascii_digit() || bytes[idx] == b'.') {
            idx += 1;
        }
        if idx > start && idx < bytes.len() && bytes[idx] == b'b' {
            let after_ok = idx + 1 >= bytes.len()
                || !bytes[idx + 1].is_ascii_alphanumeric();
            if after_ok {
                if let Ok(value) = lower[start..idx].parse::<f32>() {
                    // Предпочитаем первое осмысленное значение (0.5b, 7b).
                    if best.is_none() {
                        best = Some(value);
                    }
                }
            }
        }
        idx += 1;
    }
    best
}

/// Похоже ли имя на проектор мультимодальной модели (`mmproj-*.gguf`).
fn is_mmproj(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().starts_with("mmproj")
}

/// Нормализует имя модели для сопоставления с проектором.
///
/// `gemma-4-12b-it-qat-q4_0.gguf` и `mmproj-gemma-4-12b-it-qat-q4_0.gguf`
/// должны сойтись, поэтому убираем префикс `mmproj-`, расширение и регистр.
fn norm_stem(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    let no_ext = lower
        .strip_suffix(".gguf")
        .or_else(|| lower.strip_suffix(".GGUF"))
        .unwrap_or(&lower);
    no_ext
        .strip_prefix("mmproj-")
        .or_else(|| no_ext.strip_prefix("mmproj_"))
        .unwrap_or(no_ext)
        .to_string()
}

/// Выбирает проектор для модели: точное совпадение основы, иначе единственный в папке.
fn pick_mmproj(projections: &[PathBuf], model_name: &str) -> Option<PathBuf> {
    if projections.is_empty() {
        return None;
    }
    let target = norm_stem(model_name);
    projections
        .iter()
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .map(|n| norm_stem(n) == target)
                .unwrap_or(false)
        })
        .cloned()
}

/// Разбирает имя файла вида `Base-00001-of-00002.gguf`.
fn split_shard(file_name: &str) -> Option<(String, u32, u32)> {
    let stem = file_name
        .strip_suffix(".gguf")
        .or_else(|| file_name.strip_suffix(".GGUF"))?;
    let mut parts = stem.rsplitn(4, '-');
    let total = parts.next()?.parse::<u32>().ok()?;
    if parts.next()? != "of" {
        return None;
    }
    let index = parts.next()?.parse::<u32>().ok()?;
    let base = parts.next()?.to_string();
    if base.is_empty() || total == 0 || index == 0 || index > total {
        return None;
    }
    Some((base, index, total))
}

fn is_gguf(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("gguf"))
        .unwrap_or(false)
}

/// Сканирует `./models/`: обычные `.gguf` и группы шардов собираются в одну модель.
pub fn scan(models_dir: &Path) -> Vec<ModelEntry> {
    // (базовое имя, всего шардов) -> список (индекс, путь, размер)
    let mut groups: BTreeMap<(String, u32), Vec<ShardPart>> = BTreeMap::new();
    let mut singles: Vec<ModelEntry> = Vec::new();
    // Мультимодальные проекторы: имя файла mmproj-*.gguf
    let mut projections: Vec<PathBuf> = Vec::new();

    let entries = match std::fs::read_dir(models_dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_gguf(&path) {
            continue;
        }
        let file_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        // mmproj — не отдельная модель, а проектор к ней: запоминаем и пропускаем.
        if is_mmproj(&file_name) {
            projections.push(path);
            continue;
        }
        match split_shard(&file_name) {
            Some((base, index, total)) => {
                groups
                    .entry((base, total))
                    .or_default()
                    .push((index, path, size));
            }
            None => singles.push(ModelEntry {
                name: file_name,
                shards: vec![path],
                size,
                total: 1,
                complete: true,
                mmproj: None,
            }),
        }
    }

    let mut models = singles;
    for ((base, total), mut shards) in groups {
        shards.sort_by_key(|(index, _, _)| *index);
        let size = shards.iter().map(|(_, _, size)| *size).sum();
        let count = shards.len() as u32;
        let complete = count == total && shards.first().map(|(i, _, _)| *i == 1).unwrap_or(false);
        let first_name = shards
            .first()
            .and_then(|(_, p, _)| p.file_name())
            .and_then(|n| n.to_str())
            .map(|n| n.to_string())
            .unwrap_or_else(|| format!("{base}-00001-of-{total:05}.gguf"));
        models.push(ModelEntry {
            name: first_name,
            shards: shards.into_iter().map(|(_, p, _)| p).collect(),
            size,
            total: total as usize,
            complete,
            mmproj: None,
        });
    }

    // Привязываем проекторы: только по совпадению имени. Если после этого
    // остался ровно один неиспользованный проектор и ровно одна модель без
    // него — отдаём ей (частый случай «одна модель + один mmproj»).
    for model in &mut models {
        model.mmproj = pick_mmproj(&projections, &model.name);
    }
    if projections.len() == 1 {
        let used = models.iter().any(|m| m.mmproj.is_some());
        let without: Vec<usize> = models
            .iter()
            .enumerate()
            .filter(|(_, m)| m.mmproj.is_none())
            .map(|(idx, _)| idx)
            .collect();
        if !used && without.len() == 1 {
            models[without[0]].mmproj = Some(projections[0].clone());
        }
    }

    models.sort_by_key(|m| m.name.to_lowercase());
    models
}

/// Ищет модель по имени файла (строго), базовому имени шардов или подстроке.
pub fn find<'a>(models: &'a [ModelEntry], wanted: &str) -> Option<&'a ModelEntry> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return None;
    }
    if let Some(m) = models.iter().find(|m| m.name == wanted) {
        return Some(m);
    }
    if let Some(m) = models
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(wanted))
    {
        return Some(m);
    }
    // По базовому имени многофайловой модели.
    if let Some(m) = models.iter().find(|m| {
        split_shard(&m.name)
            .map(|(base, _, _)| base == wanted)
            .unwrap_or(false)
    }) {
        return Some(m);
    }
    // По подстроке — удобно в CLI.
    let lower = wanted.to_lowercase();
    let mut matches = models
        .iter()
        .filter(|m| m.name.to_lowercase().contains(&lower));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

/// Базовое имя многофайловой модели без суффикса шарда.
pub fn shard_base(stem: &str) -> Option<String> {
    let lower = stem.to_ascii_lowercase();
    let pos = lower.rfind("-of-")?;
    let before = &stem[..pos];
    let dash = before.rfind('-')?;
    let index_part = &before[dash + 1..];
    if index_part.chars().all(|c| c.is_ascii_digit()) && !index_part.is_empty() {
        let base = &before[..dash];
        if base.is_empty() {
            None
        } else {
            Some(base.to_string())
        }
    } else {
        None
    }
}

/// Человекочитаемый размер.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} Б")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shard_names() {
        let (base, index, total) =
            split_shard("Qwen4-35B-A3B-UD-IQ3_XXS-00001-of-00002.gguf").unwrap();
        assert_eq!(base, "Qwen4-35B-A3B-UD-IQ3_XXS");
        assert_eq!(index, 1);
        assert_eq!(total, 2);
        assert!(split_shard("qwen3.5-4b-sompoa-heresy-v2-mtp-q4_k_m.gguf").is_none());
        assert!(split_shard("model-00002-of-00002.gguf").is_some());
    }
}

    #[test]
    fn pairs_mmproj_with_its_model() {
        let dir = std::env::temp_dir().join("solo_mmproj_test");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("gemma-4-12b-it-qat-q4_0.gguf"), b"x");
        let _ = std::fs::write(dir.join("mmproj-gemma-4-12b-it-qat-q4_0.gguf"), b"x");
        let _ = std::fs::write(dir.join("other.gguf"), b"x");

        let models = scan(&dir);
        // mmproj не должен появляться как отдельная модель.
        assert_eq!(models.len(), 2, "ожидались gemma и other");
        let gemma = models
            .iter()
            .find(|m| m.name.starts_with("gemma"))
            .expect("gemma найдена");
        assert!(gemma.has_mmproj(), "проектор привязан по имени");
        let other = models
            .iter()
            .find(|m| m.name == "other.gguf")
            .expect("other найдена");
        assert!(!other.has_mmproj(), "чужой модели проектор не достаётся");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_mmproj_binds_to_lone_model() {
        let dir = std::env::temp_dir().join("solo_mmproj_single");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("model.gguf"), b"x");
        let _ = std::fs::write(dir.join("mmproj-something-else.gguf"), b"x");

        let models = scan(&dir);
        assert_eq!(models.len(), 1);
        // Имена не совпали, но проектор один — привязываем к единственной модели.
        assert!(models[0].has_mmproj());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_param_size_from_name() {
        assert_eq!(parse_params("qwen2.5-coder-0.5b-instruct-q4_k_m.gguf"), Some(0.5));
        assert_eq!(parse_params("qwen3.5-4b-sompoa-q4_k_m.gguf"), Some(4.0));
        assert_eq!(parse_params("gemma-4-12b-it-qat-q4_0.gguf"), Some(12.0));
        assert_eq!(parse_params("DeepSeek-R1-32B-Q4.gguf"), Some(32.0));
        // Не должно ловить случайные «b» в словах.
        assert_eq!(parse_params("broken-model.gguf"), None);
    }

    #[test]
    fn small_models_do_not_support_tools() {
        let small = ModelEntry {
            name: "qwen2.5-coder-0.5b-instruct-q4_k_m.gguf".into(),
            shards: vec![], size: 0, total: 1, complete: true, mmproj: None,
        };
        assert!(!small.supports_tools(), "0.5B не должна получать tools");

        let big = ModelEntry {
            name: "qwen3.5-4b-sompoa-q4_k_m.gguf".into(),
            shards: vec![], size: 0, total: 1, complete: true, mmproj: None,
        };
        assert!(big.supports_tools(), "4B может");

        let unknown = ModelEntry {
            name: "unknown-model.gguf".into(),
            shards: vec![], size: 0, total: 1, complete: true, mmproj: None,
        };
        assert!(unknown.supports_tools(), "размер неизвестен — не запрещаем");
    }
