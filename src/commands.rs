//! Одноразовые команды: исполняются сразу, история между запусками не хранится.
//!
//! Сохранённые команды — это шаблоны промптов, их можно переиспользовать.
//! Хранятся в `./data/commands.toml`.

use serde::{Deserialize, Serialize};

use crate::storage::Paths;

/// Сохранённая команда (шаблон промпта).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    /// Стабильный идентификатор.
    pub id: String,
    /// Имя для списка и CLI.
    pub name: String,
    /// Текст промпта; поддерживает `{{date}}`, `{{time}}`, `{{input}}`.
    pub prompt: String,
    /// Профиль агента (пусто — активный).
    #[serde(default)]
    pub agent: String,
    /// Модель (пусто — модель чата).
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub created: i64,
}

impl Command {
    pub fn new(name: impl Into<String>, prompt: impl Into<String>) -> Self {
        let now = crate::storage::now_unix();
        let name = name.into();
        Self {
            id: format!("cmd-{:x}-{:x}", now as u64, name.len()),
            name,
            prompt: prompt.into(),
            agent: String::new(),
            model: String::new(),
            created: now,
        }
    }
}

/// Хранилище сохранённых команд.
#[derive(Debug, Default)]
pub struct CommandStore {
    pub commands: Vec<Command>,
    pub path: std::path::PathBuf,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct CommandsFile {
    #[serde(default)]
    commands: Vec<Command>,
}

impl CommandStore {
    /// Загружает `commands.toml`; отсутствие файла — не ошибка.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.data_dir().join("commands.toml");
        let mut commands = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<CommandsFile>(&text) {
                Ok(file) => file.commands,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Команды проигнорированы.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        // Чиним пустые идентификаторы, чтобы список оставался рабочим.
        let now = crate::storage::now_unix();
        for (idx, cmd) in commands.iter_mut().enumerate() {
            if cmd.id.trim().is_empty() {
                cmd.id = format!("cmd-{now:x}-{idx}");
            }
        }
        Self { commands, path }
    }

    /// Атомарная запись.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = CommandsFile {
            commands: self.commands.clone(),
        };
        let text = toml::to_string_pretty(&file)?;
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn get(&self, id_or_name: &str) -> Option<&Command> {
        let key = id_or_name.trim();
        self.commands
            .iter()
            .find(|c| c.id == key || c.name.eq_ignore_ascii_case(key))
    }

    pub fn upsert(&mut self, command: Command) {
        if let Some(existing) = self.commands.iter_mut().find(|c| c.id == command.id) {
            *existing = command;
        } else {
            self.commands.push(command);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.commands.len();
        self.commands.retain(|c| c.id != id);
        self.commands.len() != before
    }
}

/// Готовит финальный промпт команды: подставляет переменные и пользовательский ввод.
///
/// Поддерживаются `{{date}}`, `{{time}}`, `{{datetime}}`, `{{input}}`.
/// Если шаблон не содержит `{{input}}`, ввод добавляется отдельным блоком.
pub fn render(prompt: &str, input: &str) -> String {
    use chrono::Local;
    let now = Local::now();
    let rendered = prompt
        .replace("{{date}}", &now.format("%Y-%m-%d").to_string())
        .replace("{{time}}", &now.format("%H:%M").to_string())
        .replace("{{datetime}}", &now.format("%Y-%m-%d %H:%M").to_string())
        .replace("{{input}}", input.trim());

    let has_input_slot = prompt.contains("{{input}}");
    let input = input.trim();
    if input.is_empty() || has_input_slot || rendered.contains(input) {
        rendered.trim().to_string()
    } else {
        format!("{}\n\n{}", rendered.trim(), input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("solo_cmd_{tag}"));
        let _ = std::fs::create_dir_all(root.join("data"));
        Paths { root }
    }

    #[test]
    fn store_roundtrip() {
        let paths = temp_paths("roundtrip");
        let mut store = CommandStore::load(&paths);
        store.upsert(Command::new("Сводка", "Сделай сводку за {{date}}"));
        store.save().expect("сохранение");

        let loaded = CommandStore::load(&paths);
        assert_eq!(loaded.commands.len(), 1);
        assert_eq!(loaded.commands[0].name, "Сводка");
        assert!(loaded.get("Сводка").is_some());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn upsert_updates_existing() {
        let paths = temp_paths("upsert");
        let mut store = CommandStore::load(&paths);
        let mut cmd = Command::new("A", "первый");
        let id = cmd.id.clone();
        store.upsert(cmd.clone());
        cmd.prompt = "второй".into();
        store.upsert(cmd);
        assert_eq!(store.commands.len(), 1);
        assert_eq!(store.get(&id).map(|c| c.prompt.as_str()), Some("второй"));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn remove_works() {
        let paths = temp_paths("remove");
        let mut store = CommandStore::load(&paths);
        let cmd = Command::new("B", "текст");
        let id = cmd.id.clone();
        store.upsert(cmd);
        assert!(store.remove(&id));
        assert!(store.commands.is_empty());
        assert!(!store.remove(&id));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn broken_toml_does_not_panic() {
        let paths = temp_paths("broken");
        std::fs::write(paths.data_dir().join("commands.toml"), "это не toml [[[").ok();
        let store = CommandStore::load(&paths);
        assert!(store.commands.is_empty());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn render_substitutes_input_slot() {
        let out = render("Переведи: {{input}}", "привет");
        assert_eq!(out, "Переведи: привет");
    }

    #[test]
    fn render_appends_input_without_slot() {
        let out = render("Сделай сводку", "текст данных");
        assert!(out.starts_with("Сделай сводку"));
        assert!(out.contains("текст данных"));
    }

    #[test]
    fn render_without_input_keeps_prompt() {
        let out = render("Просто промпт {{date}}", "");
        assert!(out.starts_with("Просто промпт"));
        assert!(!out.contains("{{date}}"));
        assert!(!out.contains("{{input}}"));
    }
}