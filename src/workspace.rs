//! Два корня агента: homespace и workspace.
//!
//! **homespace** — папка самого Solo: `tools/`, `models/`, `llama/`. Не меняется.
//! **workspace** — рабочая папка проекта, которую задаёт пользователь на уровне сессии.
//!
//! Модуль — единственная точка правды о том, как резолвится путь. Тулзы,
//! субагенты и UI обязаны спрашивать здесь, а не строить пути сами.

use std::path::{Path, PathBuf};

/// Текстовое сообщение об отказе выйти за пределы workspace.
pub const FORBIDDEN_WORKSPACE: &str =
    "доступ за пределы workspace запрещён: путь выходит за рабочую папку проекта";

/// Текстовое сообщение для файловых операций без заданного workspace.
pub const NO_WORKSPACE: &str = "workspace не задан, файловые операции недоступны";

/// Текстовое сообщение об отказе выйти за пределы homespace.
pub const FORBIDDEN_HOMESPACE: &str =
    "доступ за пределы папки приложения запрещён";

/// Два корня, в которых работает агент.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    /// Папка Solo: тулзы, модели, движок. Всегда есть.
    pub homespace: PathBuf,
    /// Рабочая папка проекта. `None` — агент работает только в homespace.
    pub workspace: Option<PathBuf>,
}

impl Roots {
    /// Корни с возможно пустым workspace.
    pub fn new(homespace: impl Into<PathBuf>, workspace: Option<PathBuf>) -> Self {
        Self {
            homespace: homespace.into(),
            // Пустой путь и относительный «.» трактуем как «workspace не задан».
            workspace: workspace.filter(|path| is_usable_path(path)),
        }
    }

    /// Только homespace — поведение по умолчанию.
    pub fn homespace_only(homespace: impl Into<PathBuf>) -> Self {
        Self {
            homespace: homespace.into(),
            workspace: None,
        }
    }

    /// Корни из строки workspace (пустая строка — не задан).
    pub fn from_config(homespace: impl Into<PathBuf>, workspace: &str) -> Self {
        let trimmed = workspace.trim();
        if trimmed.is_empty() {
            Self::homespace_only(homespace)
        } else {
            Self::new(homespace, Some(PathBuf::from(trimmed)))
        }
    }

    pub fn has_workspace(&self) -> bool {
        self.workspace.is_some()
    }

    /// Корень, относительно которого резолвятся пути тулзов.
    pub fn resolve_root(&self) -> &Path {
        match &self.workspace {
            Some(path) => path,
            None => &self.homespace,
        }
    }

    /// Канонизированный корень резолва.
    fn canonical_root(&self) -> PathBuf {
        canonical_or_self(self.resolve_root())
    }

    /// Резолвит путь относительно активного корня с защитой от выхода наружу.
    ///
    /// Если workspace задан — единственный допустимый корень это он.
    /// Если не задан — homespace (поведение как раньше).
    pub fn resolve(&self, raw: &str) -> Result<PathBuf, String> {
        let root = self.canonical_root();
        let forbidden = if self.has_workspace() {
            FORBIDDEN_WORKSPACE
        } else {
            FORBIDDEN_HOMESPACE
        };

        let trimmed = raw.trim();
        // Явный `..` в тексте ловим раньше файловой системы: сообщение понятнее.
        if contains_parent_escape(trimmed) {
            return Err(forbidden.to_string());
        }

        let candidate = if trimmed.is_empty() || trimmed == "." {
            root.clone()
        } else if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            root.join(trimmed)
        };

        let resolved = std::fs::canonicalize(&candidate)
            .map_err(|err| format!("путь `{raw}` недоступен: {err}"))?;
        if is_within(&root, &resolved) {
            Ok(resolved)
        } else {
            Err(forbidden.to_string())
        }
    }

    /// Резолв пути для **создания или удаления** файла: путь может ещё не
    /// существовать, но после резолва обязан остаться внутри workspace.
    ///
    /// Стратегия: отделяем существующую часть пути от ещё не созданной,
    /// канонизируем существующую (это разворачивает симлинки и ловит выход
    /// наружу), проверяем границу и только потом дописываем хвост.
    pub fn resolve_for_write(&self, raw: &str) -> Result<PathBuf, String> {
        let workspace = self.workspace.clone().ok_or_else(|| NO_WORKSPACE.to_string())?;
        let root = canonical_or_self(&workspace);
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("пустой путь".to_string());
        }
        if contains_parent_escape(trimmed) {
            return Err(FORBIDDEN_WORKSPACE.to_string());
        }

        let candidate = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            root.join(trimmed)
        };

        // Отделяем существующую часть от хвоста, который ещё не создан.
        let mut cursor = candidate.clone();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !cursor.exists() {
            let Some(parent) = cursor.parent().map(|path| path.to_path_buf()) else {
                return Err(FORBIDDEN_WORKSPACE.to_string());
            };
            let Some(name) = cursor.file_name().map(|name| name.to_os_string()) else {
                return Err(FORBIDDEN_WORKSPACE.to_string());
            };
            tail.push(name);
            cursor = parent;
            // Защита от невероятной глубины: путь собирают руками.
            if tail.len() > 512 {
                return Err(format!("путь `{raw}` слишком глубокий"));
            }
        }

        let existing = std::fs::canonicalize(&cursor)
            .map_err(|err| format!("путь `{raw}` недоступен: {err}"))?;
        if !is_within(&root, &existing) {
            return Err(FORBIDDEN_WORKSPACE.to_string());
        }
        let mut resolved = existing;
        for name in tail.iter().rev() {
            resolved.push(name);
        }
        if !is_within(&root, &resolved) {
            return Err(FORBIDDEN_WORKSPACE.to_string());
        }
        Ok(resolved)
    }

    /// Резолв строго внутри homespace — для тулзов и моделей самого Solo.
    #[allow(dead_code)]
    pub fn resolve_homespace(&self, raw: &str) -> Result<PathBuf, String> {
        let root = canonical_or_self(&self.homespace);
        let trimmed = raw.trim();
        if contains_parent_escape(trimmed) {
            return Err(FORBIDDEN_HOMESPACE.to_string());
        }
        let candidate = if trimmed.is_empty() || trimmed == "." {
            root.clone()
        } else if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            root.join(trimmed)
        };
        let resolved = std::fs::canonicalize(&candidate)
            .map_err(|err| format!("путь `{raw}` недоступен: {err}"))?;
        if is_within(&root, &resolved) {
            Ok(resolved)
        } else {
            Err(FORBIDDEN_HOMESPACE.to_string())
        }
    }

    /// Путь так, как его видит модель: относительно активного корня.
    #[allow(dead_code)]
    pub fn display(&self, path: &Path) -> String {
        display_relative(self.resolve_root(), path)
    }

    /// Текст про два корня для системного промпта.
    ///
    /// Модель должна понимать, где лежат тулзы и модели, а где — код проекта.
    pub fn prompt_section(&self) -> String {
        match &self.workspace {
            Some(workspace) => format!(
                "У тебя два корня.\n\
                 - homespace ({}): здесь лежат инструменты и модели самого Solo.\n\
                 - workspace ({}): рабочая папка проекта пользователя.\n\
                 Пути в инструментах (tree, read_file, list_files, find_files, search_files, \
                 команды) резолвятся относительно workspace. \
                 Выходить за пределы workspace запрещено — такой вызов вернёт ошибку. \
                 Чтобы увидеть структуру проекта, вызови tree с путём `.`.",
                self.homespace.display(),
                workspace.display()
            ),
            None => format!(
                "У тебя один корень — homespace ({}): здесь лежат инструменты и модели, \
                 и относительно него резолвятся все пути в инструментах. \
                 Workspace проекта не задан, поэтому не пытайся читать файлы за его пределами.",
                self.homespace.display()
            ),
        }
    }
}

/// Проверяет папку-кандидат в workspace и возвращает канонизированный путь.
///
/// Требования: существует, является каталогом, доступна на чтение.
pub fn validate_workspace(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("путь к папке пуст".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.exists() {
        return Err(format!("папка не существует: {}", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("это файл, а не папка: {}", path.display()));
    }
    // Реальная проверка чтения: метаданные не гарантируют доступ.
    match std::fs::read_dir(&path) {
        Ok(mut entries) => {
            let _ = entries.next();
        }
        Err(err) => {
            return Err(format!(
                "нет доступа на чтение: {} ({err})",
                path.display()
            ))
        }
    }
    Ok(canonical_or_self(&path))
}

/// Есть ли в пути попытка выйти на уровень выше.
fn contains_parent_escape(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|part| part == "..")
}

/// То же для файловых инструментов: проверка `..` до обращения к диску.
pub fn contains_parent_escape_pub(raw: &str) -> bool {
    contains_parent_escape(raw)
}

/// Пустой путь или «.» — считаем незаданным workspace.
fn is_usable_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed != "."
}

/// Приводит путь к каноническому виду, если файловой системы он недоступен — как есть.
pub fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Лежит ли `target` внутри `root` (с учётом границы компонентов пути).
pub fn is_within(root: &Path, target: &Path) -> bool {
    let root = normalize_for_compare(root);
    let target = normalize_for_compare(target);
    if root.is_empty() {
        return false;
    }
    if target == root {
        return true;
    }
    let separator = std::path::MAIN_SEPARATOR;
    if root.ends_with(separator) {
        target.starts_with(&root)
    } else {
        target.starts_with(&format!("{root}{separator}"))
    }
}

/// Строка для сравнения путей.
///
/// На Windows canonикализация даёт префикс `\\?\` и регистр может отличаться,
/// поэтому префикс срезаем и приводим к нижнему регистру. Разделитель везде
/// оставляем системный — иначе сравнение с `MAIN_SEPARATOR` в `is_within` ломается.
fn normalize_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if !cfg!(windows) {
        return raw.trim_end_matches('/').to_string();
    }
    let slashed = raw.replace('/', "\\");
    let trimmed = slashed.strip_prefix(r"\\?\").unwrap_or(slashed.as_str());
    trimmed.trim_end_matches('\\').to_lowercase()
}

/// Путь относительно корня — в виде, привычном модели.
#[allow(dead_code)]
pub fn display_relative(root: &Path, path: &Path) -> String {
    let root_c = canonical_or_self(root);
    let path_c = canonical_or_self(path);
    let relative = path_c.strip_prefix(&root_c).unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        ".".to_string()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Временная папка в системном temp.
    fn temp_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "solo-ws-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::create_dir_all(&path);
        path
    }

    #[test]
    fn resolves_against_homespace_without_workspace() {
        let home = temp_dir("home");
        std::fs::create_dir_all(home.join("data")).expect("папка");
        std::fs::write(home.join("data").join("a.txt"), b"x").expect("файл");

        let roots = Roots::homespace_only(&home);
        assert!(!roots.has_workspace());
        assert_eq!(roots.resolve_root(), home.as_path());

        let resolved = roots.resolve("data/a.txt").expect("резолв");
        assert_eq!(resolved, canonical_or_self(&home.join("data").join("a.txt")));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn resolves_against_workspace_when_set() {
        let home = temp_dir("home2");
        let work = temp_dir("work2");
        std::fs::create_dir_all(home.join("src")).expect("home src");
        std::fs::create_dir_all(work.join("src")).expect("work src");
        std::fs::write(home.join("src").join("main.rs"), b"home").expect("файл home");
        std::fs::write(work.join("src").join("main.rs"), b"work").expect("файл work");

        let roots = Roots::new(&home, Some(work.clone()));
        assert!(roots.has_workspace());

        // Одинаковый относительный путь ведёт в workspace, а не в homespace.
        let resolved = roots.resolve("src/main.rs").expect("резолв");
        let expected = canonical_or_self(&work.join("src").join("main.rs"));
        assert_eq!(resolved, expected);

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn rejects_parent_escape_from_workspace() {
        let home = temp_dir("home3");
        let work = temp_dir("work3");
        std::fs::write(home.join("secret.txt"), b"secret").expect("секрет");

        let roots = Roots::new(&home, Some(work.clone()));
        let err = roots.resolve("../secret.txt").expect_err("должен отказать");
        assert!(err.contains("workspace"), "сообщение: {err}");

        // Абсолютный путь вне workspace тоже запрещён.
        let outside = canonical_or_self(&home.join("secret.txt"));
        let err = roots
            .resolve(&outside.to_string_lossy())
            .expect_err("абсолютный путь наружу запрещён");
        assert!(err.contains("workspace"), "сообщение: {err}");

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn parent_escape_from_homespace_is_rejected_too() {
        let home = temp_dir("home4");
        let roots = Roots::homespace_only(&home);
        let err = roots.resolve("../outside").expect_err("отказ");
        assert!(err.contains("homespace") || err.contains("папки приложения"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn homespace_resolution_ignores_workspace() {
        let home = temp_dir("home5");
        let work = temp_dir("work5");
        std::fs::create_dir_all(home.join("tools")).expect("tools");
        std::fs::write(home.join("tools").join("a.toml"), b"x").expect("файл");

        let roots = Roots::new(&home, Some(work.clone()));
        // Даже при заданном workspace homespace-резолв смотрит только в homespace.
        let resolved = roots.resolve_homespace("tools/a.toml").expect("резолв");
        assert_eq!(resolved, canonical_or_self(&home.join("tools").join("a.toml")));

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn validate_workspace_checks_existence_and_kind() {
        let dir = temp_dir("valid");
        let file = dir.join("file.txt");
        std::fs::write(&file, b"x").expect("файл");

        assert!(validate_workspace(&dir.to_string_lossy()).is_ok());
        assert!(validate_workspace("").is_err());
        let missing = validate_workspace(&dir.join("nope").to_string_lossy());
        assert!(missing.is_err());
        assert!(missing.unwrap_err().contains("не существует"));
        let not_dir = validate_workspace(&file.to_string_lossy());
        assert!(not_dir.is_err());
        assert!(not_dir.unwrap_err().contains("не папка"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_section_mentions_both_roots() {
        let home = temp_dir("home6");
        let work = temp_dir("work6");

        let with = Roots::new(&home, Some(work.clone())).prompt_section();
        assert!(with.contains("homespace"));
        assert!(with.contains("workspace"));
        assert!(with.contains("запрещено"));

        let without = Roots::homespace_only(&home).prompt_section();
        assert!(without.contains("один корень"));
        assert!(!without.contains("два корня"));

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn empty_workspace_string_means_none() {
        let home = temp_dir("home7");
        let roots = Roots::from_config(&home, "   ");
        assert!(!roots.has_workspace());
        let roots = Roots::from_config(&home, ".");
        assert!(!roots.has_workspace());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn display_is_relative_to_active_root() {
        let home = temp_dir("home8");
        let work = temp_dir("work8");
        std::fs::create_dir_all(work.join("src")).expect("src");

        let roots = Roots::new(&home, Some(work.clone()));
        let shown = roots.display(&work.join("src"));
        assert_eq!(shown, "src");

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn resolve_for_write_allows_new_file_inside_workspace() {
        let home = temp_dir("homew1");
        let work = temp_dir("workw1");
        std::fs::create_dir_all(work.join("src")).expect("src");

        let roots = Roots::new(&home, Some(work.clone()));
        let target = roots
            .resolve_for_write("src/new_file.rs")
            .expect("новый файл внутри workspace");
        assert!(is_within(&canonical_or_self(&work), &target));
        assert_eq!(
            target,
            canonical_or_self(&work).join("src").join("new_file.rs")
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn resolve_for_write_rejects_escapes() {
        let home = temp_dir("homew2");
        let work = temp_dir("workw2");
        std::fs::write(home.join("secret.txt"), b"x").expect("секрет");

        let roots = Roots::new(&home, Some(work.clone()));
        let err = roots
            .resolve_for_write("../secret.txt")
            .expect_err("выход вверх запрещён");
        assert!(err.contains("workspace"), "{err}");

        let outside = canonical_or_self(&home.join("secret.txt"));
        let err = roots
            .resolve_for_write(&outside.to_string_lossy())
            .expect_err("абсолютный путь наружу запрещён");
        assert!(err.contains("workspace"), "{err}");

        // Несуществующий путь с `..` тоже отсекается.
        assert!(roots.resolve_for_write("src/../../outside.txt").is_err());

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn resolve_for_write_requires_workspace() {
        let home = temp_dir("homew3");
        let roots = Roots::homespace_only(&home);
        let err = roots
            .resolve_for_write("file.txt")
            .expect_err("без workspace писать нельзя");
        assert_eq!(err, NO_WORKSPACE);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn resolve_for_write_rejects_symlink_escape_when_supported() {
        let home = temp_dir("homew4");
        let work = temp_dir("workw4");
        let outside = temp_dir("outsidew4");
        std::fs::write(outside.join("secret.txt"), b"x").expect("секрет");

        // Симлинк наружу: создаём только если платформа позволяет.
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, work.join("link")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&outside, work.join("link")).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;

        if linked {
            let roots = Roots::new(&home, Some(work.clone()));
            let err = roots
                .resolve_for_write("link/secret.txt")
                .expect_err("симлинк наружу запрещён");
            assert!(err.contains("workspace"), "{err}");
        }

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
