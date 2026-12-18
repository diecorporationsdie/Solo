//! Портативное хранилище: пути относительно `solo.exe`, чаты, логи, конфиг.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Роли сообщений.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::User => "Вы",
            Self::Assistant => "Solo",
            Self::System => "Система",
        }
    }
}

/// Одно сообщение диалога.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub timestamp: i64,
    /// Профиль агента, которым был получен ответ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Скорость генерации, токенов в секунду.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tok_per_sec: Option<f32>,
    /// Сколько секунд модель «думала» до первого токена ответа.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think_secs: Option<f32>,
    /// Сколько секунд заняла сама генерация ответа.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_secs: Option<f32>,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            timestamp: now_unix(),
            agent: None,
            model: None,
            tok_per_sec: None,
            think_secs: None,
            answer_secs: None,
        }
    }
}

/// Диалог. Хранится в `./data/chats/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub agent: String,
    /// Пометка чата, закреплённого за задачей планировщика.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Сессия, которой принадлежит чат. Пусто — чат без сессии (старые файлы).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// Откуда взята стартовая сводка: имя чата-источника (для пометки в UI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_from: Option<String>,
}

impl Chat {
    pub fn new(title: impl Into<String>) -> Self {
        let now = now_unix();
        Self {
            id: new_id(now),
            title: title.into(),
            messages: Vec::new(),
            created: now,
            updated: now,
            agent: String::new(),
            task_id: None,
            session_id: String::new(),
            recovered_from: None,
        }
    }

    pub fn touch(&mut self) {
        self.updated = now_unix();
    }

    /// Заголовок из первого сообщения пользователя.
    pub fn derive_title(&self) -> String {
        if let Some(msg) = self.messages.iter().find(|m| m.role == Role::User) {
            let line = msg
                .content
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim();
            let mut title: String = line.chars().take(60).collect();
            if line.chars().count() > 60 {
                title.push('…');
            }
            if !title.is_empty() {
                return title;
            }
        }
        "Новый чат".to_string()
    }

    /// Полный текст диалога для буфера обмена.
    pub fn to_markdown(&self) -> String {
        let mut out = format!("# {}\n\n", self.title);
        for msg in &self.messages {
            out.push_str(&format!("**{}:**\n\n{}\n\n", msg.role.title(), msg.content));
        }
        out
    }

}

/// Лёгкая запись индекса для сайдбара — без загрузки всех сообщений в память.
#[derive(Debug, Clone)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub updated: i64,
    pub messages: usize,
    pub size: u64,
    pub task_id: Option<String>,
    /// Сессия чата (пусто у старых файлов до миграции).
    pub session_id: String,
    /// Имя чата-источника сжатого контекста.
    pub recovered_from: Option<String>,
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn new_id(seed: i64) -> String {
    // Компактный монотонный id без внешних зависимостей.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{seed:x}{nanos:08x}")
}

/// Пути портативного приложения.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// Корень приложения: директория `solo.exe`.
    ///
    /// Портативный контракт — `llama/`, `models/`, `data/` лежат рядом с бинарником.
    /// Исключение — dev-запуск прямо из `target/release`: тогда рядом с exe
    /// ассетов нет, и корнем становится ближайший каталог выше, где они есть,
    /// чтобы `data/` не терялась внутри `target/`.
    /// Переопределяется переменной окружения `SOLO_ROOT`.
    pub fn discover() -> Self {
        if let Some(root) = std::env::var_os("SOLO_ROOT") {
            let root = PathBuf::from(root);
            if root.is_dir() {
                return Self { root };
            }
        }

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let has_assets = exe_dir.join("llama").is_dir() || exe_dir.join("models").is_dir();
        if has_assets {
            return Self { root: exe_dir };
        }

        // Dev-случай: ищем корень проекта выше по дереву.
        let mut cursor = exe_dir.parent();
        for _ in 0..3 {
            let Some(dir) = cursor else { break };
            if dir.join("llama").is_dir() || dir.join("models").is_dir() {
                return Self {
                    root: dir.to_path_buf(),
                };
            }
            cursor = dir.parent();
        }

        Self { root: exe_dir }
    }

    /// Корень `llama/`, где лежат подпапки `cpu/` и `gpu/`.
    pub fn llama_root_dir(&self) -> PathBuf {
        resolve_asset_dir(&self.root, "llama")
    }

    /// Папка конкретного движка: `llama/cpu` или `llama/gpu`.
    pub fn llama_dir_for(&self, backend: crate::config::Backend) -> PathBuf {
        self.llama_root_dir().join(backend.folder())
    }

    /// Папка с бинарниками движка для активного бэкенда.
    ///
    /// Если подпапок `cpu/`/`gpu/` нет, а бинарники лежат прямо в `llama/`
    /// (старая раскладка), используется она — совместимость сохраняется.
    ///
    /// Важно: пустая подпапка (её создаёт `ensure()`) не перекрывает плоскую
    /// раскладку — решает наличие бинарника, а не факт существования каталога.
    pub fn llama_dir_resolved(&self, backend: crate::config::Backend) -> PathBuf {
        let sub = self.llama_dir_for(backend);
        if find_server_in(&sub).is_some() {
            return sub;
        }
        let root = self.llama_root_dir();
        if find_server_in(&root).is_some() {
            return root;
        }
        sub
    }

    /// Папка `tools/` с инструментами модели.
    pub fn tools_dir(&self) -> PathBuf {
        resolve_asset_dir(&self.root, "tools")
    }

    /// Папка `models/`: сначала рядом с exe, затем вверх по дереву (dev-сборка).
    pub fn models_dir(&self) -> PathBuf {
        resolve_asset_dir(&self.root, "models")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    pub fn chats_dir(&self) -> PathBuf {
        self.data_dir().join("chats")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir().join("logs")
    }

    pub fn config_file(&self) -> PathBuf {
        self.data_dir().join("config.toml")
    }

    pub fn tasks_file(&self) -> PathBuf {
        self.data_dir().join("tasks.toml")
    }

    pub fn server_log(&self) -> PathBuf {
        self.logs_dir().join("llama-server.log")
    }

    pub fn tasks_log(&self) -> PathBuf {
        self.logs_dir().join("tasks.log")
    }

    /// PID запущенного `llama-server` — нужен для уборки осиротевшего процесса.
    pub fn server_pid_file(&self) -> PathBuf {
        self.data_dir().join("llama-server.pid")
    }

    pub fn chat_file(&self, id: &str) -> PathBuf {
        self.chats_dir().join(format!("{id}.json"))
    }

    /// Создаёт всю структуру папок вокруг `solo.exe`.
    ///
    /// Портативный контракт: положил `solo.exe` в пустую папку — и после первого
    /// запуска вокруг него появляется рабочая структура. Ничего вне корня
    /// приложения не создаётся.
    pub fn ensure(&self) -> std::io::Result<()> {
        // 1. Данные приложения.
        std::fs::create_dir_all(self.chats_dir())?;
        std::fs::create_dir_all(self.logs_dir())?;
        std::fs::create_dir_all(self.voice_dir())?;
        std::fs::create_dir_all(self.out_dir())?;

        // 2. Модели и движок.
        std::fs::create_dir_all(self.models_dir())?;
        let voice_root = self.voice_models_root();
        std::fs::create_dir_all(voice_root.join("voice_to_image"))?;
        std::fs::create_dir_all(voice_root.join("speach"))?;
        let llama_root = self.llama_root_dir();
        std::fs::create_dir_all(llama_root.join("cpu"))?;
        std::fs::create_dir_all(llama_root.join("gpu"))?;

        // 3. Инструменты модели.
        let tools_dir = self.tools_dir();
        std::fs::create_dir_all(&tools_dir)?;
        let _ = crate::tools::ensure_builtin_specs(&tools_dir);

        // 4. Подсказки в папках, куда пользователь кладёт файлы.
        write_readme_hints(self);
        Ok(())
    }

    /// Голосовые записи.
    pub fn voice_dir(&self) -> PathBuf {
        self.data_dir().join("voice")
    }

    /// Результаты задач по умолчанию (`data/out/`).
    pub fn out_dir(&self) -> PathBuf {
        self.data_dir().join("out")
    }

    /// Корень `models_voice/` с подпапками STT и TTS.
    pub fn voice_models_root(&self) -> PathBuf {
        resolve_asset_dir(&self.root, "models_voice")
    }

    /// Проверяет, что структура на месте и папки доступны для записи.
    pub fn check_structure(&self) -> Vec<FolderCheck> {
        let items: [(&str, PathBuf); 9] = [
            ("data/", self.data_dir()),
            ("data/chats/", self.chats_dir()),
            ("data/logs/", self.logs_dir()),
            ("data/voice/", self.voice_dir()),
            ("data/out/", self.out_dir()),
            ("models/", self.models_dir()),
            ("models_voice/", self.voice_models_root()),
            ("llama/", self.llama_root_dir()),
            ("tools/", self.tools_dir()),
        ];
        items
            .into_iter()
            .map(|(label, path)| {
                let exists = path.is_dir();
                // Права проверяем реальной записью, а не метаданными.
                let writable = if exists {
                    let probe = path.join(".solo-write-test");
                    match std::fs::write(&probe, b"x") {
                        Ok(()) => {
                            let _ = std::fs::remove_file(&probe);
                            true
                        }
                        Err(_) => false,
                    }
                } else {
                    false
                };
                FolderCheck {
                    label: label.to_string(),
                    path,
                    exists,
                    writable,
                }
            })
            .collect()
    }

    /// Ищет `llama-server` для указанного бэкенда.
    pub fn llama_server_for(&self, backend: crate::config::Backend) -> Option<PathBuf> {
        let dir = self.llama_dir_resolved(backend);
        find_server_in(&dir)
    }

    /// Бэкенд, для которого реально найден бинарник (для авто-выбора при старте).
    pub fn available_backend(&self) -> Option<crate::config::Backend> {
        use crate::config::Backend;
        [Backend::Gpu, Backend::Cpu]
            .into_iter()
            .find(|backend| self.llama_server_for(*backend).is_some())
    }

    /// Ищет `llama-server` в корне `./llama/` (совместимость и диагностика).
    pub fn llama_server(&self) -> Option<PathBuf> {
        find_server_in(&self.llama_root_dir())
    }
}

/// Состояние одной папки в структуре приложения.
#[derive(Debug, Clone)]
pub struct FolderCheck {
    pub label: String,
    pub path: PathBuf,
    pub exists: bool,
    pub writable: bool,
}

impl FolderCheck {
    /// Короткий статус для UI и CLI.
    pub fn status(&self) -> &'static str {
        match (self.exists, self.writable) {
            (true, true) => "ok",
            (true, false) => "нет прав на запись",
            (false, _) => "отсутствует",
        }
    }

    pub fn is_ok(&self) -> bool {
        self.exists && self.writable
    }
}

/// Пишет короткие подсказки в папки, куда пользователь кладёт файлы.
///
/// Существующие файлы не перезаписываются: пользователь мог дописать своё.
fn write_readme_hints(paths: &Paths) {
    let hints: [(PathBuf, &str); 5] = [
        (
            paths.models_dir(),
            "# Модели Solo\n\n\
             Положите сюда файлы `.gguf`:\n\n\
             - обычная модель: `qwen3.5-4b-q4_k_m.gguf`\n\
             - многофайловая: `model-00001-of-00002.gguf` + `model-00002-of-00002.gguf`\n\
             - мультимодальная: рядом `mmproj-<имя>.gguf`\n\n\
             Solo найдёт их автоматически.\n",
        ),
        (
            paths.llama_root_dir().join("cpu"),
            "# Движок CPU\n\n\
             Распакуйте сюда релиз llama.cpp для CPU:\n\
             `llama-server` и все `.dll` / `.so` / `.dylib`.\n\n\
             Скачать: https://github.com/ggml-org/llama.cpp/releases\n",
        ),
        (
            paths.llama_root_dir().join("gpu"),
            "# Движок GPU\n\n\
             Сюда — сборка llama.cpp с CUDA / ROCm / Metal / Vulkan.\n\n\
             Переключение режима: Solo → Настройки → Движок.\n",
        ),
        (
            paths.voice_models_root().join("voice_to_image"),
            "# Распознавание речи (STT)\n\n\
             Положите сюда `.onnx`-модель распознавания речи.\n\n\
             Для работы нужен рантайм: `tools/stt.py` + Python либо `whisper-cli`.\n",
        ),
        (
            paths.voice_models_root().join("speach"),
            "# Синтез речи (TTS)\n\n\
             Положите сюда `.onnx`-модель синтеза речи.\n\n\
             Для работы нужен `piper` в PATH или рядом с solo.\n",
        ),
    ];
    for (dir, text) in hints {
        let path = dir.join("README.txt");
        if path.exists() {
            continue;
        }
        let _ = std::fs::write(&path, text);
    }
}

/// Ищет исполняемый файл `llama-server` в указанной папке.
pub fn find_server_in(dir: &Path) -> Option<PathBuf> {
    let names: [&str; 4] = if cfg!(windows) {
        [
            "llama-server.exe",
            "llama-server",
            "server.exe",
            "llama_server.exe",
        ]
    } else {
        [
            "llama-server",
            "llama-server.exe",
            "server",
            "llama_server",
        ]
    };
    for name in names {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    // На всякий случай — поиск по префиксу в самой папке.
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && is_executable_candidate(&path) {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.to_ascii_lowercase().starts_with("llama-server") {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Отсекает библиотеки и служебные файлы при поиске бинарника.
fn is_executable_candidate(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".dll") || lower.ends_with(".so") || lower.ends_with(".dylib") {
        return false;
    }
    if lower.ends_with(".txt") || lower.ends_with(".md") || lower.ends_with(".json") {
        return false;
    }
    true
}

/// Ищет папку с тяжёлыми ассетами.
///
/// Портативный контракт: `llama/` и `models/` лежат рядом с `solo.exe`.
/// Если рядом их нет (запуск из `target/release` при разработке), поднимаемся
/// вверх по дереву — иначе пришлось бы копировать гигабайты моделей.
pub fn resolve_asset_dir(root: &Path, name: &str) -> PathBuf {
    let direct = root.join(name);
    if direct.is_dir() {
        return direct;
    }
    let mut cursor = root.parent();
    // target\release -> target -> корень проекта.
    for _ in 0..3 {
        let Some(dir) = cursor else { break };
        let candidate = dir.join(name);
        if candidate.is_dir() {
            return candidate;
        }
        cursor = dir.parent();
    }
    // Ничего не нашли — возвращаем ожидаемый путь рядом с exe.
    direct
}

pub fn time_label(ts: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_opt(ts, 0) {
        chrono::LocalResult::Single(dt) => dt.format("%d.%m %H:%M").to_string(),
        _ => String::new(),
    }
}

pub fn load_chat(path: &Path) -> Option<Chat> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut chat: Chat = serde_json::from_str(&text).ok()?;
    if chat.id.is_empty() {
        chat.id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("chat")
            .to_string();
    }
    Some(chat)
}

pub fn save_chat(paths: &Paths, chat: &Chat) -> anyhow::Result<()> {
    paths.ensure()?;
    let path = paths.chat_file(&chat.id);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(chat)?;
    std::fs::write(&tmp, text)?;
    // Атомарная замена, чтобы не терять чат при падении.
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err.into())
        }
    }
}

/// Сохранение чата по произвольному пути (служебная история CLI).
pub fn save_chat_raw(path: &Path, chat: &Chat) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(chat)?;
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Быстрый индекс всех чатов: заголовок, дата, размер.
pub fn scan_index(paths: &Paths) -> Vec<ChatSummary> {
    let dir = paths.chats_dir();
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if let Some(chat) = load_chat(&path) {
            out.push(ChatSummary {
                id: chat.id.clone(),
                title: chat.title.clone(),
                updated: chat.updated.max(chat.created),
                messages: chat.messages.len(),
                size,
                task_id: chat.task_id.clone(),
                session_id: chat.session_id.clone(),
                recovered_from: chat.recovered_from.clone(),
            });
        }
    }
    out.sort_by_key(|entry| std::cmp::Reverse(entry.updated));
    out
}

pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                total += dir_size(&path);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

pub fn human_size(bytes: u64) -> String {
    crate::models::human_size(bytes)
}

/// Очистка логов `./data/logs/`.
pub fn clear_logs(paths: &Paths) -> anyhow::Result<usize> {
    let dir = paths.logs_dir();
    std::fs::create_dir_all(&dir)?;
    let mut removed = 0;
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if path.is_file() {
            std::fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Удаляет указанные чаты, возвращая количество удалённых.
pub fn delete_chats(paths: &Paths, ids: &[String]) -> usize {
    let mut removed = 0;
    for id in ids {
        let path = paths.chat_file(id);
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Пишет строку в логфайл с отметкой времени, не падая при ошибке.
pub fn append_log(path: &Path, line: &str) {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use chrono::Local;
        let stamp = Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(file, "[{stamp}] {line}");
    }
}

#[cfg(test)]
mod fs_tests {
    use super::*;

    /// Уникальная временная папка для проверки структуры.
    fn temp_root(tag: &str) -> PathBuf {
        let unique = format!(
            "solo-fs-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _ = std::fs::create_dir_all(&root);
        root
    }

    #[test]
    fn ensure_creates_full_structure_around_exe() {
        let root = temp_root("full");
        let paths = Paths { root: root.clone() };

        paths.ensure().expect("структура создаётся");

        // Всё, что обязано появиться рядом с exe.
        for dir in [
            paths.data_dir(),
            paths.chats_dir(),
            paths.logs_dir(),
            paths.voice_dir(),
            paths.out_dir(),
            paths.models_dir(),
            paths.voice_models_root().join("voice_to_image"),
            paths.voice_models_root().join("speach"),
            paths.llama_root_dir().join("cpu"),
            paths.llama_root_dir().join("gpu"),
            paths.tools_dir(),
        ] {
            assert!(dir.is_dir(), "папка не создана: {}", dir.display());
        }

        // Подсказки в папках для пользователя.
        assert!(paths.models_dir().join("README.txt").is_file());
        assert!(paths.llama_root_dir().join("cpu").join("README.txt").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_is_idempotent_and_keeps_user_files() {
        let root = temp_root("idem");
        let paths = Paths { root: root.clone() };
        paths.ensure().expect("первый вызов");

        // Пользователь дописал своё в подсказку и положил модель.
        let note = paths.models_dir().join("README.txt");
        std::fs::write(&note, "мой текст").expect("запись");
        let model = paths.models_dir().join("my-model.gguf");
        std::fs::write(&model, b"x").expect("модель");

        paths.ensure().expect("повторный вызов");

        let kept = std::fs::read_to_string(&note).expect("файл цел");
        assert_eq!(kept, "мой текст", "подсказка не перезаписана");
        assert!(model.is_file(), "модель не удалена");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn check_structure_reports_missing_and_ok() {
        let root = temp_root("check");
        let paths = Paths { root: root.clone() };

        // До ensure структуры нет.
        let before = paths.check_structure();
        assert!(!before.is_empty());
        assert!(before.iter().any(|c| c.status() == "отсутствует"));

        paths.ensure().expect("структура");
        let after = paths.check_structure();
        assert!(
            after.iter().all(|c| c.is_ok()),
            "после ensure все папки доступны: {:?}",
            after
                .iter()
                .filter(|c| !c.is_ok())
                .map(|c| (c.label.clone(), c.status()))
                .collect::<Vec<_>>()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn structure_never_escapes_root() {
        let root = temp_root("escape");
        let paths = Paths { root: root.clone() };
        paths.ensure().expect("структура");

        // Все каталоги структуры обязаны лежать внутри корня.
        for check in paths.check_structure() {
            let canonical_root = std::fs::canonicalize(&root).unwrap_or(root.clone());
            let canonical = std::fs::canonicalize(&check.path).unwrap_or(check.path.clone());
            assert!(
                canonical.starts_with(&canonical_root),
                "{} находится вне корня",
                check.path.display()
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_check_status_strings() {
        let ok = FolderCheck {
            label: "a".into(),
            path: PathBuf::from("a"),
            exists: true,
            writable: true,
        };
        assert_eq!(ok.status(), "ok");
        assert!(ok.is_ok());

        let readonly = FolderCheck {
            exists: true,
            writable: false,
            ..ok.clone()
        };
        assert_eq!(readonly.status(), "нет прав на запись");
        assert!(!readonly.is_ok());

        let missing = FolderCheck {
            exists: false,
            writable: false,
            ..ok
        };
        assert_eq!(missing.status(), "отсутствует");
    }
}
