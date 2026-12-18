//! Файловые инструменты агента: создание, редактирование, удаление, папки.
//!
//! Жёсткие правила (см. блок 6 требований):
//! * работают **только** внутри workspace; без workspace — ошибка
//!   `workspace не задан, файловые операции недоступны`;
//! * путь резолвится общим модулем [`crate::workspace`] (тот же, что у `tree`),
//!   выход за workspace (`..`, абсолютные пути наружу, симлинки наружу) отклоняется;
//! * каждая операция пишется в `data/logs/files.log` (кто, чат, сессия, путь,
//!   операция, результат);
//! * доступны и основному агенту, и субагентам — в пределах их workspace.
//!
//! Модуль синхронный и не знает про UI: реестр инструментов вызывает его
//! из своего обработчика.

use std::path::{Path, PathBuf};

use crate::workspace::{Roots, FORBIDDEN_WORKSPACE, NO_WORKSPACE};

/// Максимальный размер содержимого, которое принимаем на запись.
pub const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
/// Сколько записей возвращает `list_dir`.
pub const LIST_MAX_ENTRIES: usize = 500;

/// Стратегия редактирования файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditStrategy {
    /// Заменить один блок текста (точное совпадение).
    Replace,
    /// Применить патч в формате «строки с -, + и контекстом» (упрощённый diff).
    Patch,
    /// Полностью перезаписать файл.
    Rewrite,
}

impl EditStrategy {
    /// Разбирает название стратегии из аргумента инструмента.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "replace" | "замена" | "заменить" | "block" | "блок" => Some(Self::Replace),
            "patch" | "патч" | "diff" | "дифф" => Some(Self::Patch),
            "rewrite" | "overwrite" | "перезапись" | "перезаписать" | "full" => {
                Some(Self::Rewrite)
            }
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Patch => "patch",
            Self::Rewrite => "rewrite",
        }
    }
}

/// Кто выполняет файловую операцию (для лога).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Actor {
    /// `main` или имя/id субагента.
    pub who: String,
    pub chat_id: String,
    pub session_id: String,
}

impl Actor {
    /// Основной агент чата.
    pub fn main(chat_id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            who: "main".to_string(),
            chat_id: chat_id.into(),
            session_id: session_id.into(),
        }
    }

    /// Субагент: работает в том же workspace, но в своём микроконтексте.
    pub fn subagent(name: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            who: format!("subagent:{}", name.into()),
            chat_id: String::new(),
            session_id: session_id.into(),
        }
    }

    /// Кто это для лога и сообщений модели.
    pub fn label(&self) -> String {
        if self.who.trim().is_empty() {
            "main".to_string()
        } else {
            self.who.clone()
        }
    }
}

/// Набор файловых операций с привязкой к корням и журналу.
#[derive(Debug, Clone, Default)]
pub struct FileTools {
    pub roots: Roots,
    /// Файл журнала операций.
    pub log_path: PathBuf,
    pub actor: Actor,
}

/// Результат операции: текст для модели и признак успеха.
pub type FileResult = Result<String, String>;

impl FileTools {
    pub fn new(roots: Roots, log_path: PathBuf, actor: Actor) -> Self {
        Self {
            roots,
            log_path,
            actor,
        }
    }

    /// Есть ли куда писать (workspace задан).
    #[allow(dead_code)]
    pub fn is_available(&self) -> bool {
        self.roots.has_workspace()
    }

    /// `create_file(path, content, overwrite)`.
    pub fn create_file(&self, path: &str, content: &str, overwrite: bool) -> FileResult {
        let display = self.display_name(path);
        let result = self.create_file_inner(path, content, overwrite);
        self.log("create_file", &display, &result);
        result
    }

    fn create_file_inner(&self, path: &str, content: &str, overwrite: bool) -> FileResult {
        let target = self.resolve_write(path)?;
        if content.len() > MAX_WRITE_BYTES {
            return Err(format!(
                "содержимое больше {} КБ — запись отменена",
                MAX_WRITE_BYTES / 1024
            ));
        }
        if target.exists() {
            if target.is_dir() {
                return Err(format!(
                    "`{}` — это папка; используйте mkdir или list_dir",
                    self.display(&target)
                ));
            }
            if !overwrite {
                return Err(format!(
                    "файл `{}` уже существует; передайте overwrite=true или используйте edit_file",
                    self.display(&target)
                ));
            }
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("не удалось создать папку: {err}"))?;
        }
        std::fs::write(&target, content)
            .map_err(|err| format!("не удалось записать `{}`: {err}", self.display(&target)))?;
        Ok(format!(
            "Создан файл `{}` ({} байт).",
            self.display(&target),
            content.len()
        ))
    }

    /// `edit_file(path, strategy, ...)`.
    #[allow(clippy::too_many_arguments)]
    pub fn edit_file(
        &self,
        path: &str,
        strategy: EditStrategy,
        content: &str,
        old_text: &str,
        new_text: &str,
        patch: &str,
        count: usize,
    ) -> FileResult {
        let display = self.display_name(path);
        let result = self.edit_file_inner(path, strategy, content, old_text, new_text, patch, count);
        self.log(
            &format!("edit_file:{}", strategy.label()),
            &display,
            &result,
        );
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn edit_file_inner(
        &self,
        path: &str,
        strategy: EditStrategy,
        content: &str,
        old_text: &str,
        new_text: &str,
        patch: &str,
        count: usize,
    ) -> FileResult {
        let target = self.resolve_existing(path)?;
        let original = std::fs::read_to_string(&target)
            .map_err(|err| format!("не удалось прочитать `{}`: {err}", self.display(&target)))?;

        let updated = match strategy {
            EditStrategy::Rewrite => {
                if content.is_empty() {
                    return Err(
                        "стратегия rewrite требует параметр `content` с новым содержимым"
                            .to_string(),
                    );
                }
                content.to_string()
            }
            EditStrategy::Replace => {
                if old_text.is_empty() {
                    return Err("стратегия replace требует параметр `old_text`".to_string());
                }
                let occurrences = original.matches(old_text).count();
                if occurrences == 0 {
                    return Err(format!(
                        "блок для замены не найден в `{}`; прочитайте файл и повторите",
                        self.display(&target)
                    ));
                }
                if count <= 1 {
                    original.replacen(old_text, new_text, 1)
                } else if count >= occurrences {
                    original.replace(old_text, new_text)
                } else {
                    original.replacen(old_text, new_text, count)
                }
            }
            EditStrategy::Patch => {
                if patch.trim().is_empty() {
                    return Err("стратегия patch требует параметр `patch`".to_string());
                }
                apply_patch(&original, patch)?
            }
        };

        if updated.len() > MAX_WRITE_BYTES {
            return Err(format!(
                "результат больше {} КБ — запись отменена",
                MAX_WRITE_BYTES / 1024
            ));
        }
        std::fs::write(&target, &updated)
            .map_err(|err| format!("не удалось записать `{}`: {err}", self.display(&target)))?;
        let old_lines = original.lines().count();
        let new_lines = updated.lines().count();
        Ok(format!(
            "Файл `{}` изменён стратегией {}: строк {} → {}.",
            self.display(&target),
            strategy.label(),
            old_lines,
            new_lines
        ))
    }

    /// `delete_file(path)`.
    pub fn delete_file(&self, path: &str) -> FileResult {
        let display = self.display_name(path);
        let result = self.delete_file_inner(path);
        self.log("delete_file", &display, &result);
        result
    }

    fn delete_file_inner(&self, path: &str) -> FileResult {
        let target = self.resolve_existing(path)?;
        let meta = std::fs::metadata(&target)
            .map_err(|err| format!("не удалось прочитать `{}`: {err}", self.display(&target)))?;
        if meta.is_dir() {
            std::fs::remove_dir(&target).map_err(|err| {
                format!(
                    "не удалось удалить папку `{}` (она не пуста?): {err}",
                    self.display(&target)
                )
            })?;
            return Ok(format!(
                "Папка `{}` удалена.",
                self.display(&target)
            ));
        }
        std::fs::remove_file(&target)
            .map_err(|err| format!("не удалось удалить `{}`: {err}", self.display(&target)))?;
        Ok(format!("Файл `{}` удалён.", self.display(&target)))
    }

    /// `mkdir(path)`.
    pub fn mkdir(&self, path: &str) -> FileResult {
        let display = self.display_name(path);
        let result = self.mkdir_inner(path);
        self.log("mkdir", &display, &result);
        result
    }

    fn mkdir_inner(&self, path: &str) -> FileResult {
        let target = self.resolve_write(path)?;
        std::fs::create_dir_all(&target)
            .map_err(|err| format!("не удалось создать папку: {err}"))?;
        Ok(format!("Папка `{}` готова.", self.display(&target)))
    }

    /// `list_dir(path)`.
    pub fn list_dir(&self, path: &str) -> FileResult {
        let display = self.display_name(path);
        let result = self.list_dir_inner(path);
        self.log("list_dir", &display, &result);
        result
    }

    fn list_dir_inner(&self, path: &str) -> FileResult {
        let target = if path.trim().is_empty() || path.trim() == "." {
            let workspace = self
                .roots
                .workspace
                .clone()
                .ok_or_else(|| NO_WORKSPACE.to_string())?;
            crate::workspace::canonical_or_self(&workspace)
        } else {
            self.resolve_existing(path)?
        };
        let meta = std::fs::metadata(&target)
            .map_err(|err| format!("не удалось открыть `{}`: {err}", self.display(&target)))?;
        if !meta.is_dir() {
            return Err(format!(
                "`{}` — это файл, а не папка; используйте read_file",
                self.display(&target)
            ));
        }
        let entries = std::fs::read_dir(&target)
            .map_err(|err| format!("не удалось прочитать папку: {err}"))?;
        let mut dirs: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => dirs.push(name),
                Ok(kind) if kind.is_symlink() => files.push(format!("{name} (ссылка)")),
                Ok(_) => {
                    let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                    files.push(format!("{name} ({})", crate::models::human_size(size)));
                }
                Err(_) => continue,
            }
        }
        dirs.sort();
        files.sort();

        let mut out = format!("Папка: {}\n", self.display(&target));
        if dirs.is_empty() && files.is_empty() {
            out.push_str("Папка пуста.\n");
            return Ok(out);
        }
        if !dirs.is_empty() {
            out.push_str(&format!("Папки ({}):\n", dirs.len()));
            for name in dirs.iter().take(LIST_MAX_ENTRIES) {
                out.push_str(&format!("  {name}/\n"));
            }
        }
        if !files.is_empty() {
            out.push_str(&format!("Файлы ({}):\n", files.len()));
            for line in files.iter().take(LIST_MAX_ENTRIES) {
                out.push_str(&format!("  {line}\n"));
            }
        }
        let total = dirs.len() + files.len();
        if total > LIST_MAX_ENTRIES {
            out.push_str(&format!("… (показано {LIST_MAX_ENTRIES} из {total})\n"));
        }
        Ok(out)
    }

    /// Резолв пути для создания: файла может ещё не быть.
    fn resolve_write(&self, raw: &str) -> Result<PathBuf, String> {
        if !self.roots.has_workspace() {
            return Err(NO_WORKSPACE.to_string());
        }
        self.roots.resolve_for_write(raw)
    }

    /// Резолв существующего пути; границей остаётся workspace.
    fn resolve_existing(&self, raw: &str) -> Result<PathBuf, String> {
        if !self.roots.has_workspace() {
            return Err(NO_WORKSPACE.to_string());
        }
        if crate::workspace::contains_parent_escape_pub(raw) {
            return Err(FORBIDDEN_WORKSPACE.to_string());
        }
        self.roots.resolve(raw)
    }

    /// Путь так, как его видит модель (относительно workspace).
    fn display(&self, path: &Path) -> String {
        match self.roots.workspace.as_deref() {
            Some(workspace) => crate::workspace::display_relative(workspace, path),
            None => path.display().to_string(),
        }
    }

    /// Имя пути до резолва — для лога даже при отказе.
    fn display_name(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            ".".to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Пишет операцию в журнал; ошибка журнала не ломает операцию.
    fn log(&self, op: &str, path: &str, result: &FileResult) {
        let actor = self.actor.label();
        let chat = if self.actor.chat_id.trim().is_empty() {
            "—"
        } else {
            self.actor.chat_id.trim()
        };
        let session = if self.actor.session_id.trim().is_empty() {
            "—"
        } else {
            self.actor.session_id.trim()
        };
        let workspace = self
            .roots
            .workspace
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "—".to_string());
        let tail = match result {
            Ok(text) => format!("ok: {}", crate::context::truncate_chars(text, 200)),
            Err(err) => format!("отказ: {}", crate::context::truncate_chars(err, 200)),
        };
        let line = format!(
            "файлы: кто={actor} чат={chat} сессия={session} workspace={workspace} \
             операция={op} путь={path} → {tail}"
        );
        crate::storage::append_log(&self.log_path, &line);
    }
}

/// Применяет упрощённый патч: строки `-` удаляются, `+` добавляются,
/// остальные — контекст для поиска места.
///
/// Формат намеренно близок к unified diff, но без требований к номерам строк:
/// модель часто ошибается в диапазонах, а контекст надёжнее. Заголовки `@@`
/// игнорируются.
pub fn apply_patch(original: &str, patch: &str) -> Result<String, String> {
    let mut lines: Vec<String> = original.lines().map(|line| line.to_string()).collect();
    let had_trailing_newline = original.ends_with('\n');

    let mut hunks: Vec<Vec<&str>> = vec![Vec::new()];
    for line in patch.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim_start().starts_with("@@") {
            if hunks.last().map(|hunk| hunk.is_empty()).unwrap_or(true) {
                continue;
            }
            hunks.push(Vec::new());
            continue;
        }
        if trimmed.strip_prefix("---").is_some() || trimmed.starts_with("+++") {
            continue;
        }
        if trimmed.is_empty() {
            // Пустая строка в патче — тоже контекст.
            hunks.last_mut().expect("ханк есть").push("");
            continue;
        }
        let first = trimmed.chars().next().unwrap_or(' ');
        if first == ' ' || first == '-' || first == '+' {
            hunks.last_mut().expect("ханк есть").push(trimmed);
        } else if trimmed.starts_with('\\') {
            continue;
        } else {
            // Без префикса считаем контекстом: так патч остаётся применимым,
            // даже если модель забыла пометить строки.
            hunks.last_mut().expect("ханк есть").push(trimmed);
        }
    }

    let mut applied = 0usize;
    for hunk in hunks {
        if hunk.is_empty() {
            continue;
        }
        let pattern: Vec<&str> = hunk
            .iter()
            .filter(|line| {
                let first = line.chars().next().unwrap_or(' ');
                first == ' ' || first == '-'
            })
            .map(|line| line[1..].to_string())
            .map(|line| Box::leak(line.into_boxed_str()) as &str)
            .collect();
        let replacement: Vec<String> = hunk
            .iter()
            .filter(|line| {
                let first = line.chars().next().unwrap_or(' ');
                first == ' ' || first == '+'
            })
            .map(|line| line[1..].to_string())
            .collect();
        if pattern.is_empty() {
            // Только вставка: добавляем в конец файла.
            lines.extend(replacement);
            applied += 1;
            continue;
        }
        let found = lines
            .windows(pattern.len())
            .position(|window| {
                window
                    .iter()
                    .map(|line| line.trim_end())
                    .zip(pattern.iter().map(|line| line.trim_end()))
                    .all(|(left, right)| left == right)
            });
        let Some(start) = found else {
            let head = pattern.first().copied().unwrap_or("");
            return Err(format!(
                "патч не применяется: не найдено место по контексту «{}»",
                crate::context::truncate_chars(head, 90)
            ));
        };
        lines.splice(start..start + pattern.len(), replacement);
        applied += 1;
    }

    if applied == 0 {
        return Err("патч пуст: нет ни одного изменения".to_string());
    }
    let mut out = lines.join("\n");
    if had_trailing_newline {
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "solo-filetools-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("временная папка");
        path
    }

    fn tools(home: &Path, work: Option<&Path>, tag: &str) -> FileTools {
        let roots = match work {
            Some(work) => Roots::new(home, Some(work.to_path_buf())),
            None => Roots::homespace_only(home),
        };
        FileTools::new(
            roots,
            home.join(format!("files-{tag}.log")),
            Actor::main("chat-1", "sess-1"),
        )
    }

    #[test]
    fn create_file_writes_inside_workspace_and_logs() {
        let home = temp_dir("create-home");
        let work = temp_dir("create-work");
        let tool = tools(&home, Some(&work), "create");

        let out = tool
            .create_file("src/new.rs", "fn main() {}\n", false)
            .expect("файл создан");
        assert!(out.contains("Создан файл"));
        let written = std::fs::read_to_string(work.join("src").join("new.rs")).expect("читается");
        assert_eq!(written, "fn main() {}\n");

        // Повтор без overwrite отклоняется.
        let err = tool
            .create_file("src/new.rs", "другое", false)
            .expect_err("не перезаписываем молча");
        assert!(err.contains("уже существует"), "{err}");

        let out = tool
            .create_file("src/new.rs", "fn other() {}\n", true)
            .expect("перезапись разрешена");
        assert!(out.contains("Создан файл"));

        let log = std::fs::read_to_string(home.join("files-create.log")).expect("лог есть");
        assert!(log.contains("операция=create_file"));
        assert!(log.contains("кто=main"));
        assert!(log.contains("чат=chat-1"));
        assert!(log.contains("сессия=sess-1"));
        assert!(log.contains("путь=src/new.rs"));

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn edit_file_supports_three_strategies() {
        let home = temp_dir("edit-home");
        let work = temp_dir("edit-work");
        let tool = tools(&home, Some(&work), "edit");
        std::fs::write(work.join("a.txt"), "первая\nвторая\nтретья\n").expect("файл");

        let out = tool
            .edit_file(
                "a.txt",
                EditStrategy::Replace,
                "",
                "вторая",
                "ВТОРАЯ",
                "",
                1,
            )
            .expect("замена");
        assert!(out.contains("replace"), "{out}");
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).expect("читается"),
            "первая\nВТОРАЯ\nтретья\n"
        );

        let patch = "@@\n первая\n-ВТОРАЯ\n+вторая\n третья\n";
        let out = tool
            .edit_file("a.txt", EditStrategy::Patch, "", "", "", patch, 1)
            .expect("патч применён");
        assert!(out.contains("patch"), "{out}");
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).expect("читается"),
            "первая\nвторая\nтретья\n"
        );

        let out = tool
            .edit_file(
                "a.txt",
                EditStrategy::Rewrite,
                "полностью\nновый\n",
                "",
                "",
                "",
                1,
            )
            .expect("перезапись");
        assert!(out.contains("rewrite"), "{out}");
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).expect("читается"),
            "полностью\nновый\n"
        );

        // Несуществующий файл редактировать нельзя.
        assert!(tool
            .edit_file("nope.txt", EditStrategy::Rewrite, "x", "", "", "", 1)
            .is_err());

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn replace_reports_missing_block() {
        let home = temp_dir("miss-home");
        let work = temp_dir("miss-work");
        let tool = tools(&home, Some(&work), "miss");
        std::fs::write(work.join("a.txt"), "текст").expect("файл");
        let err = tool
            .edit_file("a.txt", EditStrategy::Replace, "", "нет такого", "x", "", 1)
            .expect_err("блок обязателен");
        assert!(err.contains("не найден"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn delete_mkdir_list_work_inside_workspace() {
        let home = temp_dir("dirs-home");
        let work = temp_dir("dirs-work");
        let tool = tools(&home, Some(&work), "dirs");

        tool.mkdir("a/b").expect("папки созданы");
        assert!(work.join("a").join("b").is_dir());

        tool.create_file("a/b/c.txt", "x", false).expect("файл");
        let listing = tool.list_dir("a/b").expect("листинг");
        assert!(listing.contains("c.txt"), "{listing}");
        assert!(listing.contains("Папка: a/b"), "{listing}");

        tool.delete_file("a/b/c.txt").expect("файл удалён");
        assert!(!work.join("a").join("b").join("c.txt").exists());
        // Пустая папка удаляется, непустая — нет.
        tool.delete_file("a/b").expect("пустая папка удалена");
        tool.delete_file("a").expect("a опустела и тоже удаляется");
        assert!(!work.join("a").exists());
        // Корень workspace удалить нельзя: путь наружу, а не файл.
        tool.mkdir("full").expect("папка");
        tool.create_file("full/x.txt", "x", false).expect("файл");
        assert!(tool.delete_file("full").is_err(), "непустая папка");

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn escapes_are_rejected_and_logged() {
        let home = temp_dir("escape-home");
        let work = temp_dir("escape-work");
        std::fs::write(home.join("secret.txt"), b"secret").expect("секрет");
        let tool = tools(&home, Some(&work), "escape");

        let err = tool
            .create_file("../secret.txt", "взлом", true)
            .expect_err("выход запрещён");
        assert!(err.contains("workspace"), "{err}");
        let outside = home.join("secret.txt");
        let err = tool
            .create_file(&outside.to_string_lossy(), "взлом", true)
            .expect_err("абсолютный путь запрещён");
        assert!(err.contains("workspace"), "{err}");
        assert_eq!(
            std::fs::read_to_string(home.join("secret.txt")).expect("секрет цел"),
            "secret"
        );

        let log = std::fs::read_to_string(home.join("files-escape.log")).expect("лог есть");
        assert!(log.contains("отказ"), "{log}");
        assert!(
            log.contains("за пределы workspace") || log.contains("workspace запрещён"),
            "{log}"
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn without_workspace_all_operations_are_unavailable() {
        let home = temp_dir("nows-home");
        let tool = tools(&home, None, "nows");
        assert!(!tool.is_available());
        for error in [
            tool.create_file("a.txt", "x", false).expect_err("нет workspace"),
            tool.mkdir("dir").expect_err("нет workspace"),
            tool.list_dir(".").expect_err("нет workspace"),
            tool.delete_file("a.txt").expect_err("нет workspace"),
            tool.edit_file("a.txt", EditStrategy::Rewrite, "x", "", "", "", 1)
                .expect_err("нет workspace"),
        ] {
            assert_eq!(error, NO_WORKSPACE, "{error}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn subagent_actor_is_logged() {
        let home = temp_dir("sub-home");
        let work = temp_dir("sub-work");
        let roots = Roots::new(&home, Some(work.clone()));
        let tool = FileTools::new(
            roots,
            home.join("files-sub.log"),
            Actor::subagent("Кодер", "sess-9"),
        );
        tool.create_file("sub.txt", "x", false).expect("файл");
        let log = std::fs::read_to_string(home.join("files-sub.log")).expect("лог");
        assert!(log.contains("кто=subagent:Кодер"), "{log}");
        assert!(log.contains("сессия=sess-9"), "{log}");
        assert_eq!(tool.actor.chat_id, "", "у субагента нет своего чата");
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn patch_reports_unmatched_context() {
        let original = "alpha\nbeta\n";
        let err = apply_patch(original, "@@\n-гамма\n+дельта\n").expect_err("не найдено");
        assert!(err.contains("не применяется"), "{err}");
    }

    #[test]
    fn edit_strategy_parsing() {
        assert_eq!(EditStrategy::parse("replace"), Some(EditStrategy::Replace));
        assert_eq!(EditStrategy::parse("ПАТЧ"), Some(EditStrategy::Patch));
        assert_eq!(
            EditStrategy::parse("rewrite"),
            Some(EditStrategy::Rewrite)
        );
        assert_eq!(EditStrategy::parse("неизвестно"), None);
    }
}
