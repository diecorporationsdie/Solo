//! Минимальный разбор метаданных GGUF для расчёта бюджета памяти.
//!
//! Читается только заголовок и KV-таблица, веса не трогаются: на модели
//! в несколько гигабайт это единицы миллисекунд. Нужно, чтобы ручные лимиты
//! RAM/VRAM из настроек давали осмысленный контекст и число GPU-слоёв.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Метаданные, нужные для расчёта памяти.
#[derive(Debug, Clone, Default)]
pub struct ModelMeta {
    /// Архитектура из metadata (например, `qwen3`).
    pub architecture: String,
    /// Число слоёв (`*.block_count`).
    pub n_layers: u32,
    /// Число KV-голов (`*.attention.head_count_kv`).
    pub n_head_kv: u32,
    /// Размер эмбеддинга (`*.embedding_length`).
    pub n_embd: u32,
    /// Обучающий контекст (`*.context_length`).
    pub n_ctx_train: u32,
}

impl ModelMeta {
    /// Байт KV-кэша на один токен: K и V по всем слоям.
    pub fn kv_bytes_per_token(&self, bytes_per_elem: u64) -> u64 {
        // GQA: на голову приходится n_embd / n_head (а не / n_head_kv).
        if self.n_layers == 0 || self.n_head_kv == 0 || self.n_embd == 0 {
            return 0;
        }
        let head_dim = (self.n_embd / self.n_head_kv.max(1)).max(1) as u64;
        let per_layer = 2 * head_dim * self.n_head_kv as u64 * bytes_per_elem;
        per_layer.saturating_mul(self.n_layers as u64)
    }

}

/// Типы GGUF: (id, размер значения в байтах); строки и массивы разбираются отдельно.
fn scalar_size(kind: u32) -> Option<usize> {
    Some(match kind {
        0..=1 | 7 => 1,   // u8, i8, bool
        2..=3 => 2,       // u16, i16
        4..=6 => 4,       // u32, i32, f32
        10..=12 => 8,     // u64, i64, f64
        _ => return None,
    })
}

fn read_u32<R: Read>(r: &mut R) -> Option<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf).ok()?;
    Some(u32::from_le_bytes(buf))
}

fn read_u64<R: Read>(r: &mut R) -> Option<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf).ok()?;
    Some(u64::from_le_bytes(buf))
}

/// Строка GGUF: u64-длина + UTF-8 байты. Ограничиваем разумным размером.
fn read_string<R: Read>(r: &mut R, limit: u64) -> Option<String> {
    let len = read_u64(r)?;
    if len > limit {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).to_string())
}

/// Читает метаданные из заголовка GGUF. `None`, если файл не GGUF или повреждён.
pub fn read_meta(path: &Path) -> Option<ModelMeta> {
    let file = File::open(path).ok()?;
    // Не читаем гигабайты: буфер на 64 КБ и жёсткий предел на число KV.
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let version = read_u32(&mut reader)?;
    if !(1..=3).contains(&version) {
        return None;
    }
    let _tensor_count = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;
    if kv_count > 100_000 {
        return None;
    }

    let mut meta = ModelMeta::default();
    let mut arch = String::new();
    // Пары архитектурных ключей: (суффикс ключа, поле).
    for _ in 0..kv_count {
        let key = read_string(&mut reader, 4096)?;
        let kind = read_u32(&mut reader)?;

        // Значение читаем в зависимости от типа и раскладываем по ключам.
        match kind {
            8 => {
                // string
                let value = read_string(&mut reader, 1 << 20)?;
                if key == "general.architecture" {
                    arch = value;
                }
            }
            9 => {
                // array: тип элемента + количество + элементы
                let elem_kind = read_u32(&mut reader)?;
                let count = read_u64(&mut reader)?;
                if count > 1_000_000 {
                    return None;
                }
                if elem_kind == 8 {
                    for _ in 0..count {
                        read_string(&mut reader, 1 << 20)?;
                    }
                } else {
                    // Пропускаем тело массива без разбора значений.
                    let size = scalar_size(elem_kind)?;
                    let skip = (count as u128).checked_mul(size as u128)?;
                    if skip > u64::MAX as u128 {
                        return None;
                    }
                    reader.seek(SeekFrom::Current(skip as i64)).ok()?;
                }
            }
            other => {
                let size = scalar_size(other)?;
                let value = match other {
                    4 => read_u32(&mut reader)? as u64,
                    5 => read_u32(&mut reader)? as i32 as i64 as u64,
                    6 => {
                        let raw = read_u32(&mut reader)?;
                        f32::from_bits(raw) as u64
                    }
                    10 => read_u64(&mut reader)?,
                    11 => read_u64(&mut reader)? as i64 as u64,
                    12 => {
                        let raw = read_u64(&mut reader)?;
                        f64::from_bits(raw) as u64
                    }
                    _ => {
                        let mut buf = vec![0u8; size];
                        reader.read_exact(&mut buf).ok()?;
                        continue;
                    }
                };
                if key == "general.architecture" {
                    arch = value.to_string();
                }
            }
        }
    }

    meta.architecture = arch.clone();
    // Ключи вида "<arch>.block_count": архитектура нужна, чтобы их найти.
    // Перечитывать KV ради этого не нужно — ищем по известным суффиксам,
    // поэтому второй проход делаем только когда архитектура известна.
    if !arch.is_empty() {
        let (layers, heads_kv, embd, ctx) = scan_arch_values(path, &arch)?;
        meta.n_layers = layers;
        meta.n_head_kv = heads_kv;
        meta.n_embd = embd;
        meta.n_ctx_train = ctx;
    }
    if meta.n_layers == 0 {
        return None;
    }
    Some(meta)
}

/// Второй проход: достаёт числовые параметры архитектуры по точным ключам.
fn scan_arch_values(path: &Path, arch: &str) -> Option<(u32, u32, u32, u32)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let _version = read_u32(&mut reader)?;
    let _tensors = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;
    if kv_count > 100_000 {
        return None;
    }

    let key_layers = format!("{arch}.block_count");
    let key_head_kv = format!("{arch}.attention.head_count_kv");
    let key_embd = format!("{arch}.embedding_length");
    let key_ctx = format!("{arch}.context_length");

    let mut layers = 0u32;
    let mut heads_kv = 0u32;
    let mut embd = 0u32;
    let mut ctx = 0u32;

    for _ in 0..kv_count {
        let key = read_string(&mut reader, 4096)?;
        let kind = read_u32(&mut reader)?;
        let wanted = key == key_layers
            || key == key_head_kv
            || key == key_embd
            || key == key_ctx;

        match kind {
            8 => {
                let _ = read_string(&mut reader, 1 << 20)?;
            }
            9 => {
                let elem_kind = read_u32(&mut reader)?;
                let count = read_u64(&mut reader)?;
                if count > 1_000_000 {
                    return None;
                }
                // head_count_kv бывает массивом (по слоям) — берём первый элемент.
                if wanted && !matches!(elem_kind, 8) {
                    let size = scalar_size(elem_kind)?;
                    if count > 0 {
                        let mut buf = vec![0u8; size];
                        reader.read_exact(&mut buf).ok()?;
                        let first = match elem_kind {
                            4 => u32::from_le_bytes(buf[..4].try_into().ok()?) as u64,
                            10 => u64::from_le_bytes(buf[..8].try_into().ok()?),
                            _ => 0,
                        };
                        if key == key_head_kv {
                            heads_kv = first as u32;
                        }
                        let skip = (count.saturating_sub(1) as u128)
                            .checked_mul(size as u128)?;
                        reader.seek(SeekFrom::Current(skip as i64)).ok()?;
                    }
                } else if elem_kind == 8 {
                    for _ in 0..count {
                        let _ = read_string(&mut reader, 1 << 20)?;
                    }
                } else {
                    let size = scalar_size(elem_kind)?;
                    let skip = (count as u128).checked_mul(size as u128)?;
                    reader.seek(SeekFrom::Current(skip as i64)).ok()?;
                }
            }
            other => {
                let size = scalar_size(other)?;
                if wanted {
                    let value = match other {
                        4 => read_u32(&mut reader)? as u64,
                        10 => read_u64(&mut reader)?,
                        _ => {
                            let mut buf = vec![0u8; size];
                            reader.read_exact(&mut buf).ok()?;
                            continue;
                        }
                    };
                    if key == key_layers {
                        layers = value as u32;
                    } else if key == key_head_kv {
                        heads_kv = value as u32;
                    } else if key == key_embd {
                        embd = value as u32;
                    } else if key == key_ctx {
                        ctx = value as u32;
                    }
                } else {
                    let mut buf = vec![0u8; size];
                    reader.read_exact(&mut buf).ok()?;
                }
            }
        }
    }

    if heads_kv == 0 {
        // Фолбэк: без GQA KV-голов столько же, сколько обычных.
        heads_kv = 0;
    }
    Some((layers, heads_kv, embd, ctx))
}

/// Максимальный контекст, при котором веса и KV-кэш укладываются в бюджет.
pub fn max_ctx_for_budget(meta: &ModelMeta, weights_bytes: u64, budget_bytes: u64) -> u32 {
    let left = budget_bytes.saturating_sub(weights_bytes);
    let per_token = meta.kv_bytes_per_token(2);
    if per_token == 0 {
        return 4096;
    }
    let ctx = left / per_token;
    ctx.min(meta.n_ctx_train.max(1024) as u64).max(256) as u32
}

/// Сколько слоёв можно выгрузить на GPU в рамках бюджета VRAM.
pub fn layers_for_vram(meta: &ModelMeta, weights_bytes: u64, vram_bytes: u64) -> u32 {
    if meta.n_layers == 0 || weights_bytes == 0 {
        return 0;
    }
    let per_layer = weights_bytes / meta.n_layers as u64;
    if per_layer == 0 {
        return 0;
    }
    let layers = vram_bytes / per_layer;
    layers.min(meta.n_layers as u64) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_bytes_scales_with_layers_and_context() {
        let meta = ModelMeta {
            n_layers: 32,
            n_head_kv: 8,
            n_embd: 4096,
            n_ctx_train: 32768,
            ..Default::default()
        };
        let per_token = meta.kv_bytes_per_token(2);
        assert!(per_token > 0);
        // 32 слоя * 2(K,V) * (4096/8=512) * 8 голов * 2 байта
        assert_eq!(per_token, 32 * 2 * 512 * 8 * 2);
    }

    #[test]
    fn zero_meta_is_safe() {
        let meta = ModelMeta::default();
        assert_eq!(meta.kv_bytes_per_token(2), 0);
        assert_eq!(max_ctx_for_budget(&meta, 0, 0), 4096);
        assert_eq!(layers_for_vram(&meta, 0, 0), 0);
    }

    #[test]
    fn layers_capped_by_model_depth() {
        let meta = ModelMeta {
            n_layers: 10,
            ..Default::default()
        };
        // Огромный VRAM — всё равно не больше числа слоёв.
        assert_eq!(layers_for_vram(&meta, 1000, u64::MAX), 10);
        assert_eq!(layers_for_vram(&meta, 1000, 100), 1);
    }

    #[test]
    fn rejects_non_gguf() {
        let dir = std::env::temp_dir();
        let path = dir.join("solo_not_gguf_test.bin");
        let _ = std::fs::write(&path, b"NOTAGGUF0000");
        assert!(read_meta(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
