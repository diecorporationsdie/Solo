//! Инструменты (tools), которые модель может вызывать вместо самостоятельного
//! «поиска по папкам»: спецификации в `./tools/*.toml` и безопасное выполнение.
//!
//! Политика безопасности: все встроенные инструменты только **читают** данные —
//! поиск по содержимому, чтение файлов, листинг, `git log/status/diff`.
//! Запись, удаление и сеть запрещены, выход за пределы папки приложения
//! блокируется проверкой канонизированного пути.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;

use crate::storage::Paths;

/// Сколько символов вывода максимум отдаём модели.
const MAX_OUTPUT_CHARS: usize = 8000;
/// Сколько байт каждого потока (stdout/stderr) буферизуем перед обрезкой.
const MAX_STREAM_BYTES: usize = 64 * 1024;
/// Лимит размера файла для `read_file`.
const MAX_READ_BYTES: u64 = 256 * 1024;
/// Максимальная глубина обхода для `find_files`.
const FIND_MAX_DEPTH: usize = 6;
/// Максимальное количество результатов `find_files`.
const FIND_MAX_RESULTS: usize = 200;
/// Максимальное количество записей в листинге `list_files`.
const LIST_MAX_ENTRIES: usize = 500;
/// Таймаут по умолчанию, если в спецификации не задан.
const DEFAULT_TIMEOUT_SECS: u64 = 20;
/// Сообщение о попытке выйти за пределы папки приложения.
const FORBIDDEN_PATH: &str = "доступ за пределы папки приложения запрещён";
/// Служебные папки, которые `find_files` не обходит.
const SKIP_DIRS: [&str; 4] = [".git", "target", "node_modules", ".venv"];
/// Что не показывать в `tree`: служебные и тяжёлые каталоги приложения.
const TREE_SKIP_DIRS: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    ".venv",
    "llama",
    "models",
    "models_voice",
    "data",
    "dist",
];

/// Параметр инструмента.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolParam {
    /// Имя параметра (подставляется в команду как `{name}`).
    pub name: String,
    /// Описание для модели.
    #[serde(default)]
    pub description: String,
    /// Обязателен ли параметр.
    #[serde(default)]
    pub required: bool,
    /// Значение по умолчанию, если модель не передала параметр.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
}

/// Как исполняется инструмент.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    /// Внешняя команда (например `git` или `rg`).
    #[default]
    Command,
    /// Встроенная реализация на Rust: только чтение файлов.
    Builtin,
}

/// Спецификация инструмента из `./tools/<name>.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Имя инструмента (уникальное, латиницей).
    pub name: String,
    /// Описание для модели: что делает и когда применять.
    pub description: String,
    /// Включает ли инструмент поиск/чтение. Выключенные не отдаются модели.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Способ исполнения: внешняя команда или встроенная реализация.
    #[serde(default)]
    pub kind: ToolKind,
    /// Команда целиком: `["rg", "--line-number", "{query}", "{path}"]`.
    /// Для встроенных (`kind = "builtin"`) может быть пустой.
    #[serde(default)]
    pub command: Vec<String>,
    /// Рабочая директория (по умолчанию — корень приложения).
    #[serde(default)]
    pub cwd: String,
    /// Таймаут выполнения, секунды.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Параметры инструмента.
    #[serde(default)]
    pub params: Vec<ToolParam>,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

/// Аргументы вызова инструмента, пришедшие от модели.
#[derive(Debug, Clone, Default)]
pub struct ToolCall {
    pub name: String,
    /// JSON-объект аргументов.
    pub arguments: serde_json::Value,
}

/// Результат выполнения инструмента.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub name: String,
    pub ok: bool,
    /// Текст для возврата модели.
    pub content: String,
}

/// Реестр инструментов.
#[derive(Debug, Clone, Default)]
pub struct ToolRegistry {
    pub specs: Vec<ToolSpec>,
    pub dir: PathBuf,
    /// Два корня: homespace приложения и workspace проекта.
    pub roots: crate::workspace::Roots,
    /// Файл журнала файловых операций (`data/logs/files.log`).
    pub files_log: PathBuf,
    /// Кто выполняет файловые операции: основной агент или субагент.
    pub actor: crate::filetools::Actor,
}

impl ToolRegistry {
    /// Загружает `./tools/`, создавая встроенные спецификации при первом запуске.
    pub fn load(paths: &Paths) -> Self {
        let dir = paths.tools_dir();
        let specs = scan_or_create_builtins(&dir);
        Self {
            specs,
            dir,
            roots: crate::workspace::Roots::homespace_only(paths.root.clone()),
            files_log: paths.logs_dir().join("files.log"),
            actor: crate::filetools::Actor::default(),
        }
    }

    /// Загружает реестр с заданным workspace проекта.
    #[allow(dead_code)]
    pub fn load_with_workspace(paths: &Paths, workspace: Option<PathBuf>) -> Self {
        let mut registry = Self::load(paths);
        registry.set_workspace(workspace);
        registry
    }

    /// Меняет workspace на время запроса. `None` — только homespace.
    pub fn set_workspace(&mut self, workspace: Option<PathBuf>) {
        self.roots = crate::workspace::Roots::new(self.roots.homespace.clone(), workspace);
    }

    /// Кто именно вызывает инструменты: пишется в журнал файловых операций.
    pub fn set_actor(&mut self, actor: crate::filetools::Actor) {
        self.actor = actor;
    }

    /// Файловые инструменты с текущими корнями и журналом.
    fn file_tools(&self) -> crate::filetools::FileTools {
        crate::filetools::FileTools::new(
            self.roots.clone(),
            self.files_log.clone(),
            self.actor.clone(),
        )
    }

    /// Есть ли заданный workspace проекта.
    #[allow(dead_code)]
    pub fn has_workspace(&self) -> bool {
        self.roots.has_workspace()
    }

    /// Перечитывает спецификации с диска.
    pub fn reload(&mut self) {
        if self.dir.as_os_str().is_empty() {
            return;
        }
        self.specs = scan_or_create_builtins(&self.dir);
    }

    /// Включённые инструменты — только их видит модель.
    pub fn enabled_specs(&self) -> Vec<&ToolSpec> {
        self.specs.iter().filter(|spec| spec.enabled).collect()
    }

    /// Спецификации в формате OpenAI `tools`.
    pub fn to_openai_tools(&self) -> serde_json::Value {
        let tools: Vec<Value> = self
            .enabled_specs()
            .iter()
            .map(|spec| {
                let mut properties = Map::new();
                let mut required: Vec<Value> = Vec::new();
                for param in &spec.params {
                    let mut description = param.description.clone();
                    if !param.default.trim().is_empty() {
                        if !description.is_empty() {
                            description.push(' ');
                        }
                        description.push_str(&format!("По умолчанию: {}.", param.default.trim()));
                    }
                    let mut schema = Map::new();
                    schema.insert("type".to_string(), Value::String("string".to_string()));
                    if !description.is_empty() {
                        schema.insert("description".to_string(), Value::String(description));
                    }
                    properties.insert(param.name.clone(), Value::Object(schema));
                    if param.required {
                        required.push(Value::String(param.name.clone()));
                    }
                }
                json!({
                    "type": "function",
                    "function": {
                        "name": spec.name,
                        "description": spec.description,
                        "parameters": {
                            "type": "object",
                            "properties": Value::Object(properties),
                            "required": Value::Array(required),
                        },
                    },
                })
            })
            .collect();
        Value::Array(tools)
    }

    /// Есть ли включённые инструменты.
    pub fn is_empty(&self) -> bool {
        self.enabled_specs().is_empty()
    }

    /// Включает или выключает инструмент и сохраняет это в его `.toml`.
    ///
    /// Выключенные инструменты не попадают в запрос к модели, но остаются на диске.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> bool {
        let Some(spec) = self.specs.iter_mut().find(|spec| spec.name == name) else {
            return false;
        };
        spec.enabled = enabled;
        let path = self.dir.join(format!("{}.toml", spec.name));
        match toml::to_string_pretty(&*spec) {
            Ok(text) => {
                if let Err(err) = std::fs::write(&path, text) {
                    eprintln!(
                        "Solo: не удалось сохранить спецификацию {}: {err}",
                        path.display()
                    );
                    return false;
                }
                true
            }
            Err(err) => {
                eprintln!("Solo: не удалось сериализовать спецификацию {name}: {err}");
                false
            }
        }
    }

    /// Выполняет инструмент по имени с аргументами.
    pub async fn execute(&self, call: &ToolCall) -> ToolOutput {
        let Some(spec) = self.specs.iter().find(|spec| spec.name == call.name) else {
            return failure(
                &call.name,
                format!("инструмент `{}` не найден в ./tools", call.name),
            );
        };
        if !spec.enabled {
            return failure(&call.name, format!("инструмент `{}` отключён", call.name));
        }

        let args = argument_map(&call.arguments);
        for param in &spec.params {
            if param.required && param_value(spec, &args, &param.name).is_none() {
                return failure(
                    &call.name,
                    format!(
                        "не указан обязательный параметр `{}` ({})",
                        param.name, param.description
                    ),
                );
            }
        }

        match spec.kind {
            ToolKind::Builtin => self.execute_builtin(spec, &args),
            ToolKind::Command => self.execute_command(spec, &args).await,
        }
    }

    /// Корень песочницы; пустой `root` заменяем текущей директорией.
    fn registry_root(&self) -> PathBuf {
        let configured = self.roots.homespace.clone();
        if configured.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            configured
        }
    }

    /// Канонизированный корень резолва: workspace, если задан, иначе homespace.
    fn resolved_root(&self) -> PathBuf {
        if self.roots.has_workspace() {
            canonical_or_self(self.roots.resolve_root())
        } else {
            canonical_or_self(&self.registry_root())
        }
    }

    /// Приводит путь к существующему пути внутри активного корня.
    ///
    /// Если задан workspace — граница это он; иначе homespace приложения.
    fn resolve_in_root(&self, raw: &str) -> Result<PathBuf, String> {
        // Пустой homespace (dev/тесты) подменяем текущей директорией.
        if self.roots.homespace.as_os_str().is_empty() {
            let roots = crate::workspace::Roots::new(
                self.registry_root(),
                self.roots.workspace.clone(),
            );
            roots.resolve(raw)
        } else {
            self.roots.resolve(raw)
        }
    }

    /// Директория запуска команды: заданная в спецификации или корень приложения.
    fn resolve_cwd(&self, spec: &ToolSpec) -> Result<PathBuf, String> {
        if spec.cwd.trim().is_empty() {
            Ok(self.resolved_root())
        } else {
            self.resolve_in_root(&spec.cwd)
        }
    }

    /// Проверяет, что путь-аргумент команды не выводит за пределы корня.
    fn guard_path_arg(&self, args: &Map<String, Value>, key: &str) -> Result<(), String> {
        let Some(raw) = arg_str(args, key) else {
            return Ok(());
        };
        let root = self.resolved_root();
        let candidate = if Path::new(&raw).is_absolute() {
            PathBuf::from(&raw)
        } else {
            root.join(&raw)
        };
        match std::fs::canonicalize(&candidate) {
            // Несуществующий путь не считаем нарушением: инструмент сам
            // сообщит о проблеме понятнее, чем мы.
            Err(_) => Ok(()),
            Ok(resolved) => {
                if is_within_root(&root, &resolved) {
                    Ok(())
                } else {
                    Err(FORBIDDEN_PATH.to_string())
                }
            }
        }
    }

    /// Встроенные инструменты: только чтение, всё через `std::fs`.
    fn execute_builtin(&self, spec: &ToolSpec, args: &Map<String, Value>) -> ToolOutput {
        let result = match spec.name.as_str() {
            "read_file" => self.builtin_read_file(args),
            "list_files" => self.builtin_list_files(args),
            "find_files" => self.builtin_find_files(args),
            "tree" => self.builtin_tree(args),
            "create_file" => self.builtin_create_file(args),
            "edit_file" => self.builtin_edit_file(args),
            "delete_file" => self.builtin_delete_file(args),
            "mkdir" => self.builtin_mkdir(args),
            "list_dir" => self.builtin_list_dir(args),
            other => Err(format!(
                "встроенный инструмент `{other}` не поддерживается этой версией"
            )),
        };
        match result {
            Ok(content) => ToolOutput {
                name: spec.name.clone(),
                ok: true,
                content: truncate_output(&content),
            },
            Err(err) => failure(&spec.name, err),
        }
    }

    /// `create_file`: создание файла строго внутри workspace.
    fn builtin_create_file(&self, args: &Map<String, Value>) -> Result<String, String> {
        let path = arg_str(args, "path")
            .ok_or_else(|| "не указан обязательный параметр `path`".to_string())?;
        // Содержимое берём как есть: `trim` съел бы отступы и финальный перевод строки.
        let content = arg_raw(args, "content").unwrap_or_default();
        let overwrite = arg_bool(args, "overwrite").unwrap_or(false);
        self.file_tools().create_file(&path, &content, overwrite)
    }

    /// `edit_file`: замена блока, патч или полная перезапись.
    fn builtin_edit_file(&self, args: &Map<String, Value>) -> Result<String, String> {
        let path = arg_str(args, "path")
            .ok_or_else(|| "не указан обязательный параметр `path`".to_string())?;
        let raw_strategy = arg_str(args, "strategy").unwrap_or_else(|| "replace".to_string());
        let strategy = crate::filetools::EditStrategy::parse(&raw_strategy).ok_or_else(|| {
            format!(
                "неизвестная стратегия `{raw_strategy}`: используйте replace, patch или rewrite"
            )
        })?;
        let content = arg_raw(args, "content").unwrap_or_default();
        let old_text = arg_raw(args, "old_text").unwrap_or_default();
        let new_text = arg_raw(args, "new_text").unwrap_or_default();
        let patch = arg_raw(args, "patch").unwrap_or_default();
        let count = arg_str(args, "count")
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(1);
        self.file_tools().edit_file(
            &path, strategy, &content, &old_text, &new_text, &patch, count,
        )
    }

    /// `delete_file`: удаление файла или пустой папки внутри workspace.
    fn builtin_delete_file(&self, args: &Map<String, Value>) -> Result<String, String> {
        let path = arg_str(args, "path")
            .ok_or_else(|| "не указан обязательный параметр `path`".to_string())?;
        self.file_tools().delete_file(&path)
    }

    /// `mkdir`: создание папки (включая вложенные) внутри workspace.
    fn builtin_mkdir(&self, args: &Map<String, Value>) -> Result<String, String> {
        let path = arg_str(args, "path")
            .ok_or_else(|| "не указан обязательный параметр `path`".to_string())?;
        self.file_tools().mkdir(&path)
    }

    /// `list_dir`: содержимое папки workspace.
    fn builtin_list_dir(&self, args: &Map<String, Value>) -> Result<String, String> {
        let path = arg_str(args, "path").unwrap_or_else(|| ".".to_string());
        self.file_tools().list_dir(&path)
    }

    /// `read_file`: чтение текстового файла с лимитом размера.
    fn builtin_read_file(&self, args: &Map<String, Value>) -> Result<String, String> {
        let raw = arg_str(args, "path")
            .ok_or_else(|| "не указан обязательный параметр `path`".to_string())?;
        let path = self.resolve_in_root(&raw)?;
        let meta = std::fs::metadata(&path)
            .map_err(|err| format!("не удалось прочитать `{raw}`: {err}"))?;
        if meta.is_dir() {
            return Err(format!("`{raw}` — это папка; используйте list_files"));
        }
        let file = std::fs::File::open(&path)
            .map_err(|err| format!("не удалось открыть `{raw}`: {err}"))?;
        let mut reader = file.take(MAX_READ_BYTES + 1);
        let mut buffer = Vec::new();
        reader
            .read_to_end(&mut buffer)
            .map_err(|err| format!("не удалось прочитать `{raw}`: {err}"))?;
        if buffer.len() as u64 > MAX_READ_BYTES {
            return Err(format!(
                "файл `{raw}` больше {} КБ — лимит чтения; найдите нужный фрагмент через search_files",
                MAX_READ_BYTES / 1024
            ));
        }
        if buffer.contains(&0) {
            return Err(format!(
                "`{raw}` содержит двоичные данные — чтение отменено"
            ));
        }
        let mut text = String::from_utf8_lossy(&buffer).into_owned();
        if let Some(limit_raw) = arg_str(args, "limit") {
            let limit: usize = limit_raw.parse().map_err(|_| {
                format!("параметр `limit` должен быть целым числом, получено `{limit_raw}`")
            })?;
            let limit = limit.max(1);
            let total = text.lines().count();
            if total > limit {
                let head = text.lines().take(limit).collect::<Vec<_>>().join("\n");
                text = format!("{head}\n… (показаны первые {limit} строк из {total})");
            }
        }
        if text.is_empty() {
            return Ok("(файл пуст)".to_string());
        }
        Ok(text)
    }

    /// `list_files`: один уровень, папки и файлы с размерами.
    fn builtin_list_files(&self, args: &Map<String, Value>) -> Result<String, String> {
        let root = self.resolved_root();
        let dir = match arg_str(args, "path").as_deref() {
            Some(value) => self.resolve_in_root(value)?,
            None => root.clone(),
        };
        let meta = std::fs::metadata(&dir)
            .map_err(|err| format!("не удалось открыть `{}`: {err}", display_path(&root, &dir)))?;
        if !meta.is_dir() {
            return Err(format!(
                "`{}` — это файл, а не папка; используйте read_file",
                display_path(&root, &dir)
            ));
        }
        let entries = std::fs::read_dir(&dir).map_err(|err| {
            format!(
                "не удалось прочитать папку `{}`: {err}",
                display_path(&root, &dir)
            )
        })?;

        let mut dirs: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                files.push(format!("{} (ссылка)", entry.file_name().to_string_lossy()));
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if file_type.is_dir() {
                dirs.push(name);
            } else {
                let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                files.push(format!("{name} ({})", crate::models::human_size(size)));
            }
        }
        dirs.sort();
        files.sort();

        let mut out = format!("Папка: {}\n", display_path(&root, &dir));
        if dirs.is_empty() && files.is_empty() {
            out.push_str("Папка пуста.\n");
            return Ok(out);
        }
        let total = dirs.len() + files.len();
        let mut shown = 0usize;
        if !dirs.is_empty() {
            out.push_str(&format!("Папки ({}):\n", dirs.len()));
            for name in &dirs {
                if shown >= LIST_MAX_ENTRIES {
                    break;
                }
                out.push_str(&format!("  {name}/\n"));
                shown += 1;
            }
        }
        if !files.is_empty() {
            out.push_str(&format!("Файлы ({}):\n", files.len()));
            for line in &files {
                if shown >= LIST_MAX_ENTRIES {
                    break;
                }
                out.push_str(&format!("  {line}\n"));
                shown += 1;
            }
        }
        if total > shown {
            out.push_str(&format!("… (показано {shown} из {total})\n"));
        }
        Ok(out)
    }

    /// `tree`: структура проекта в виде дерева — база для планирования работ.
    ///
    /// Основной агент обязан вызывать этот инструмент до делегирования задач
    /// субагентам: по дереву видно, какие папки вообще есть и что дробить.
    fn builtin_tree(&self, args: &Map<String, Value>) -> Result<String, String> {
        let root = self.resolved_root();
        let base = match arg_str(args, "path").as_deref() {
            Some(value) if !value.trim().is_empty() => self.resolve_in_root(value)?,
            _ => root.clone(),
        };
        if !base.is_dir() {
            return Err(format!(
                "`{}` — не папка, дерево не построить",
                display_path(&root, &base)
            ));
        }
        let depth = arg_str(args, "depth")
            .and_then(|d| d.trim().parse::<usize>().ok())
            .unwrap_or(3)
            .clamp(1, 5);
        let limit = arg_str(args, "limit")
            .and_then(|d| d.trim().parse::<usize>().ok())
            .unwrap_or(400)
            .clamp(20, 1500);

            let mut out = String::new();
            let mut shown = 0usize;
            let mut truncated = false;
        // Итеративный обход: рекурсия на глубоких деревьях рискованна.
        let mut stack: Vec<(PathBuf, usize, String)> =
            vec![(base.clone(), 0, String::new())];

        while let Some((dir, level, prefix)) = stack.pop() {
            if level >= depth {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            // Папки всегда раньше файлов: дерево проекта полезнее, чем список
            // файлов в корне, и лимит не должен съедаться на первом уровне.
            items.sort_by_key(|p| {
                let is_file = p.is_file();
                (is_file, p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            });

            let mut children: Vec<(PathBuf, usize, String)> = Vec::new();
            for path in items {
                if shown >= limit {
                    truncated = true;
                    break;
                }
                let name = match path.file_name() {
                    Some(name) => name.to_string_lossy().to_string(),
                    None => continue,
                };
                // Служебные и тяжёлые папки не показываем: иначе дерево проекта
                // тонет в файлах llama/ и models/ и не доходит до исходников.
                if path.is_dir() && TREE_SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                let is_dir = path.is_dir();
                out.push_str(&format!(
                    "{prefix}{}{}\n",
                    name,
                    if is_dir { "/" } else { "" }
                ));
                shown += 1;
                if is_dir {
                    children.push((path, level + 1, format!("{prefix}  ")));
                }
            }
            // stack — LIFO, поэтому кладём в обратном порядке для читаемого вывода.
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }

        let mut header = format!(
            "Дерево {} {} (глубина {depth}):\n",
            if self.roots.has_workspace() {
                "workspace"
            } else {
                "homespace"
            },
            display_path(&root, &base)
        );
        if truncated {
            header.push_str(&format!("… (показано {shown} записей, лимит {limit})\n"));
        }
        header.push_str(&out);
        Ok(header)
    }

    /// `find_files`: обход дерева по маске имени.
    fn builtin_find_files(&self, args: &Map<String, Value>) -> Result<String, String> {
        let root = self.resolved_root();
        let mask = arg_str(args, "mask")
            .or_else(|| arg_str(args, "query"))
            .ok_or_else(|| "не указан обязательный параметр `mask`".to_string())?;
        let base = match arg_str(args, "path").as_deref() {
            Some(value) => self.resolve_in_root(value)?,
            None => root.clone(),
        };
        if !base.is_dir() {
            return Err(format!(
                "`{}` — не папка, поиск невозможен",
                display_path(&root, &base)
            ));
        }

        let mut results: Vec<PathBuf> = Vec::new();
        let mut stack: Vec<(PathBuf, usize)> = vec![(base.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if results.len() >= FIND_MAX_RESULTS {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut items: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            items.sort();
            for path in items {
                if results.len() >= FIND_MAX_RESULTS {
                    break;
                }
                // Не идём по ссылкам — так не зациклимся и не выйдем за корень.
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_symlink() {
                    continue;
                }
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                if meta.is_dir() {
                    if depth < FIND_MAX_DEPTH && !is_skipped_dir(&name) {
                        stack.push((path, depth + 1));
                    }
                } else if matches_mask(&mask, &name) {
                    results.push(path);
                }
            }
        }
        results.sort_by_key(|path| display_path(&root, path));

        let mut out = format!(
            "Поиск файлов по маске `{mask}` в `{}` (глубина до {FIND_MAX_DEPTH}):\n",
            display_path(&root, &base)
        );
        if results.is_empty() {
            out.push_str("Ничего не найдено.\n");
            return Ok(out);
        }
        for path in &results {
            out.push_str(&display_path(&root, path));
            out.push('\n');
        }
        if results.len() >= FIND_MAX_RESULTS {
            out.push_str(&format!(
                "… (показаны первые {FIND_MAX_RESULTS} результатов, уточните маску или папку)\n"
            ));
        }
        out.push_str(&format!("Всего файлов: {}\n", results.len()));
        Ok(out)
    }

    /// Внешняя команда: прямой запуск бинарника, таймаут, обрезка вывода.
    async fn execute_command(&self, spec: &ToolSpec, args: &Map<String, Value>) -> ToolOutput {
        if let Err(err) = self.guard_path_arg(args, "path") {
            return failure(&spec.name, err);
        }
        let argv = match build_command(spec, args) {
            Ok(argv) => argv,
            Err(err) => return failure(&spec.name, err),
        };
        let Some((program, rest)) = argv.split_first() else {
            return failure(&spec.name, "у инструмента пустая команда");
        };
        let cwd = match self.resolve_cwd(spec) {
            Ok(cwd) => cwd,
            Err(err) => return failure(&spec.name, err),
        };

        let mut command = tokio::process::Command::new(program);
        command
            .args(rest)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                return failure(
                    &spec.name,
                    format!(
                        "не удалось запустить `{program}`: {err}. \
                         Проверьте, что программа установлена и доступна в PATH."
                    ),
                )
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let secs = spec.timeout_secs.clamp(1, 600);

        // Будущее владеет процессом: по таймауту оно уничтожается вместе с
        // `child`, а `kill_on_drop` останавливает процесс.
        let work = async move {
            let (out, err, status) =
                tokio::join!(read_capped(stdout), read_capped(stderr), child.wait(),);
            (out, err, status)
        };

        let (stdout_text, stderr_text, status) =
            match timeout(Duration::from_secs(secs), work).await {
                Err(_) => {
                    return failure(
                        &spec.name,
                        format!("превышено время ожидания ({secs} с), процесс остановлен"),
                    )
                }
                Ok(result) => result,
            };

        let combined = combine_streams(&stdout_text, &stderr_text);
        match status {
            Ok(status) => match status.code() {
                Some(0) => {
                    let content = if combined.trim().is_empty() {
                        "(команда выполнена, вывода нет)".to_string()
                    } else {
                        combined
                    };
                    ToolOutput {
                        name: spec.name.clone(),
                        ok: true,
                        content: truncate_output(&content),
                    }
                }
                Some(code) => failure(
                    &spec.name,
                    truncate_output(&format!("команда завершилась с кодом {code}\n{combined}")),
                ),
                None => failure(
                    &spec.name,
                    truncate_output(&format!("команда прервана сигналом\n{combined}")),
                ),
            },
            Err(err) => failure(
                &spec.name,
                format!("не удалось дождаться завершения команды: {err}"),
            ),
        }
    }
}

/// Формирует неуспешный результат.
fn failure(name: &str, content: impl Into<String>) -> ToolOutput {
    ToolOutput {
        name: name.to_string(),
        ok: false,
        content: content.into(),
    }
}

/// Читает поток целиком (до лимита), не давая процессу заблокироваться.
async fn read_capped<R>(reader: Option<R>) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = reader else {
        return String::new();
    };
    let mut buffer = vec![0u8; 8192];
    let mut collected: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                // Остаток за лимитом отбрасываем, но продолжаем читать:
                // иначе процесс может зависнуть на заполненной трубе.
                if collected.len() < MAX_STREAM_BYTES {
                    let room = MAX_STREAM_BYTES - collected.len();
                    let take = room.min(read);
                    collected.extend_from_slice(&buffer[..take]);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&collected).into_owned()
}

/// Склеивает stdout и stderr в один текст для модели.
fn combine_streams(stdout: &str, stderr: &str) -> String {
    let mut text = String::new();
    if !stdout.trim().is_empty() {
        text.push_str(stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str("stderr:\n");
        text.push_str(stderr.trim_end());
    }
    text
}

/// Обрезает вывод до `MAX_OUTPUT_CHARS`, не ломая многобайтные символы.
fn truncate_output(text: &str) -> String {
    let mut out = String::with_capacity(MAX_OUTPUT_CHARS.min(text.len()) + 16);
    for (index, ch) in text.chars().enumerate() {
        if index >= MAX_OUTPUT_CHARS {
            out.push_str("\n… (обрезано)");
            return out;
        }
        out.push(ch);
    }
    out
}

/// Объект аргументов вызова; строковый JSON тоже принимаем.
fn argument_map(arguments: &Value) -> Map<String, Value> {
    match arguments {
        Value::Object(map) => map.clone(),
        Value::String(text) => serde_json::from_str::<Value>(text.trim())
            .ok()
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default(),
        _ => Map::new(),
    }
}

/// Строковое значение аргумента; пустые строки и `null` — отсутствие.
fn arg_str(args: &Map<String, Value>, key: &str) -> Option<String> {
    let value = args.get(key)?;
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(items) => items
            .iter()
            .filter_map(json_scalar)
            .collect::<Vec<_>>()
            .join(" "),
        Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
        Value::Null => return None,
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Скалярное значение JSON в строку.
fn json_scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// Булево значение аргумента: принимаем `true/false`, `1/0`, `да/нет`.
fn arg_bool(args: &Map<String, Value>, key: &str) -> Option<bool> {
    let value = args.get(key)?;
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number.as_i64().map(|number| number != 0),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" | "1" | "yes" | "да" | "on" => Some(true),
            "false" | "0" | "no" | "нет" | "off" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// «Сырое» строковое значение аргумента — без обрезки пробелов.
///
/// Нужно для содержимого файлов: `trim` съел бы значимые переводы строк.
fn arg_raw(args: &Map<String, Value>, key: &str) -> Option<String> {
    match args.get(key)? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Null => None,
        _ => arg_str(args, key),
    }
}

/// Значение параметра: аргумент модели, иначе значение по умолчанию из спецификации.
fn param_value(spec: &ToolSpec, args: &Map<String, Value>, name: &str) -> Option<String> {
    if let Some(value) = arg_str(args, name) {
        return Some(value);
    }
    spec.params
        .iter()
        .find(|param| param.name == name)
        .map(|param| param.default.trim().to_string())
        .filter(|default| !default.is_empty())
}

/// Имена плейсхолдеров `{name}` внутри одного токена команды.
fn placeholders_in(token: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = token;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            break;
        };
        let name = &after[..end];
        if !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            names.push(name.to_string());
        }
        rest = &after[end + 1..];
    }
    names
}

/// Подставляет аргументы в шаблон команды.
///
/// Незаполненный параметр удаляет свой токен целиком, а также предыдущий
/// токен, если тот является флагом (`-n`, `--color`).
///
/// Защита от инъекции флагов: значение, пришедшее от модели, не может стать
/// новым ключом команды (`rg --pre=...`, `git log --output=...`). Позиционный
/// токен шаблона, начинающийся с `-` после подстановки, отвергается.
fn build_command(spec: &ToolSpec, args: &Map<String, Value>) -> Result<Vec<String>, String> {
    let mut argv: Vec<String> = Vec::with_capacity(spec.command.len());
    for token in &spec.command {
        let names = placeholders_in(token);
        if names.is_empty() {
            argv.push(token.clone());
            continue;
        }
        let mut resolved = token.clone();
        let mut missing = false;
        for name in &names {
            match param_value(spec, args, name) {
                Some(value) => {
                    if value.contains('\0') {
                        return Err(format!(
                            "параметр `{name}` содержит недопустимый символ NUL"
                        ));
                    }
                    resolved = resolved.replace(&format!("{{{name}}}"), &value);
                }
                None => missing = true,
            }
        }
        if missing {
            if argv.last().is_some_and(|prev| prev.starts_with('-')) {
                argv.pop();
            }
            continue;
        }
        // Флагом может быть только литерал из шаблона, а не значение модели.
        if !token.starts_with('-') && resolved.starts_with('-') {
            return Err(format!(
                "значение `{resolved}` не может начинаться с «-»: похоже на попытку \
                 передать свой флаг. Переформулируйте параметр без ведущего дефиса."
            ));
        }
        argv.push(resolved);
    }
    Ok(argv)
}

/// Лежит ли путь внутри корня (с учётом регистра на Windows).
fn is_within_root(root: &Path, target: &Path) -> bool {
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

/// Нормализует путь для сравнения: на Windows — без `\\?\`, с `\` и в нижнем регистре.
fn normalize_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if !cfg!(windows) {
        return raw.into_owned();
    }
    let slashed = raw.replace('/', "\\");
    let trimmed = slashed.strip_prefix(r"\\?\").unwrap_or(slashed.as_str());
    trimmed.to_lowercase()
}

/// Канонизирует путь, а при ошибке возвращает его как есть.
fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Путь относительно корня — так его видит модель.
fn display_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        ".".to_string()
    } else {
        text
    }
}

/// Служебная папка, которую не обходим в `find_files`.
fn is_skipped_dir(name: &str) -> bool {
    SKIP_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip))
}

/// Сопоставление имени файла с маской: `*`/`?` как glob, иначе подстрока.
fn matches_mask(mask: &str, name: &str) -> bool {
    let mask = mask.trim();
    if mask.is_empty() {
        return false;
    }
    if mask.contains('*') || mask.contains('?') {
        glob_match(mask, name)
    } else {
        name.to_lowercase().contains(&mask.to_lowercase())
    }
}

/// Простой glob-матчер без учёта регистра (`*`, `?`).
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            star_text = ti;
            pi += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Встроенные спецификации: только инструменты на чтение.
fn builtin_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "search_files".to_string(),
            description: "Рекурсивно ищет подстроку или регулярное выражение по содержимому \
                          файлов без учёта регистра (ripgrep). Возвращает строки вида \
                          `файл:номер:текст`. Используйте, чтобы найти код по имени функции, \
                          ключевому слову или сообщению об ошибке."
                .to_string(),
            enabled: true,
            kind: ToolKind::Command,
            command: vec![
                "rg".to_string(),
                "--line-number".to_string(),
                "--no-heading".to_string(),
                "--color".to_string(),
                "never".to_string(),
                "-i".to_string(),
                "{query}".to_string(),
                "{path}".to_string(),
            ],
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "query".to_string(),
                    description: "Что искать: подстрока или регулярное выражение. Если не уверены \
                                  в синтаксисе — передайте обычный текст."
                        .to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "path".to_string(),
                    description: "Папка поиска относительно корня приложения. По умолчанию — \
                                  весь корень."
                        .to_string(),
                    required: false,
                    default: String::new(),
                },
            ],
        },
        ToolSpec {
            name: "read_file".to_string(),
            description: "Читает текстовый файл из папки приложения. Для файлов больше 256 КБ \
                          чтение запрещено — используйте search_files, чтобы найти нужный \
                          фрагмент."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "path".to_string(),
                    description: "Путь к файлу относительно корня приложения.".to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "limit".to_string(),
                    description: "Сколько первых строк вернуть (необязательно).".to_string(),
                    required: false,
                    default: String::new(),
                },
            ],
        },
        ToolSpec {
            name: "list_files".to_string(),
            description: "Показывает файлы и папки внутри указанной папки: один уровень, без \
                          рекурсии, с размерами файлов. Используйте, чтобы понять структуру \
                          проекта перед чтением."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![ToolParam {
                name: "path".to_string(),
                description: "Папка относительно корня приложения. По умолчанию — корень."
                    .to_string(),
                required: false,
                default: String::new(),
            }],
        },
        ToolSpec {
            name: "tree".to_string(),
            description: "Показывает структуру папки деревом (папки и файлы, с отступами). \
                          ОБЯЗАТЕЛЬНО вызывайте этот инструмент перед делегированием задач \
                          субагентам: по дереву видно, из каких частей состоит проект, и можно \
                          планировать, что кому поручить."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "path".to_string(),
                    description: "Папка проекта относительно корня приложения. По умолчанию — \
                                  корень."
                        .to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "depth".to_string(),
                    description: "Глубина обхода, 1–5. По умолчанию 3.".to_string(),
                    required: false,
                    default: "3".to_string(),
                },
                ToolParam {
                    name: "limit".to_string(),
                    description: "Сколько записей показать, по умолчанию 400.".to_string(),
                    required: false,
                    default: "400".to_string(),
                },
            ],
        },
        ToolSpec {
            name: "find_files".to_string(),
            description: "Ищет файлы по маске имени (например `*.rs` или `main`) рекурсивно. \
                          Глубина до 6 уровней, не больше 200 результатов; служебные папки \
                          (.git, target, node_modules) пропускаются."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "mask".to_string(),
                    description: "Маска имени файла: `*.rs`, `main*`, `Cargo.toml` или просто \
                                  подстрока имени."
                        .to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "path".to_string(),
                    description: "Папка начала поиска относительно корня приложения. По \
                                  умолчанию — корень."
                        .to_string(),
                    required: false,
                    default: String::new(),
                },
            ],
        },
        ToolSpec {
            name: "git_log".to_string(),
            description: "Показывает последние коммиты git в корне приложения (по одному \
                          коммиту в строке)."
                .to_string(),
            enabled: true,
            kind: ToolKind::Command,
            command: vec![
                "git".to_string(),
                "--no-pager".to_string(),
                "log".to_string(),
                "--oneline".to_string(),
                "-n".to_string(),
                "{limit}".to_string(),
            ],
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![ToolParam {
                name: "limit".to_string(),
                description: "Сколько последних коммитов показать.".to_string(),
                required: false,
                default: "10".to_string(),
            }],
        },
        ToolSpec {
            name: "git_status".to_string(),
            description: "Краткий статус git: изменённые, добавленные и неотслеживаемые файлы."
                .to_string(),
            enabled: true,
            kind: ToolKind::Command,
            command: vec![
                "git".to_string(),
                "--no-pager".to_string(),
                "status".to_string(),
                "--short".to_string(),
            ],
            cwd: String::new(),
            timeout_secs: 20,
            params: Vec::new(),
        },
        ToolSpec {
            name: "git_diff".to_string(),
            description: "Статистика незакоммиченных изменений git (`diff --stat`).".to_string(),
            enabled: true,
            kind: ToolKind::Command,
            command: vec![
                "git".to_string(),
                "--no-pager".to_string(),
                "diff".to_string(),
                "--stat".to_string(),
            ],
            cwd: String::new(),
            timeout_secs: 20,
            params: Vec::new(),
        },
        ToolSpec {
            name: "create_file".to_string(),
            description: "Создаёт файл в workspace проекта. Работает только при заданном \
                          workspace: без него возвращает ошибку. Выход за пределы workspace \
                          запрещён. Существующий файл не перезаписывается без overwrite=true."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "path".to_string(),
                    description: "Путь к файлу относительно workspace, например `src/new.rs`."
                        .to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "content".to_string(),
                    description: "Содержимое файла целиком.".to_string(),
                    // Пустой файл — законный случай, поэтому не обязателен.
                    required: false,
                    default: String::new(),
                },
                ToolParam {
                    name: "overwrite".to_string(),
                    description: "true — перезаписать существующий файл. По умолчанию false."
                        .to_string(),
                    required: false,
                    default: "false".to_string(),
                },
            ],
        },
        ToolSpec {
            name: "edit_file".to_string(),
            description: "Редактирует файл в workspace. Стратегия задаётся параметром strategy: \
                          `replace` (заменить блок old_text на new_text), `patch` (упрощённый \
                          diff в параметре patch) или `rewrite` (полная перезапись содержимым \
                          content). Работает только при заданном workspace."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![
                ToolParam {
                    name: "path".to_string(),
                    description: "Путь к существующему файлу относительно workspace."
                        .to_string(),
                    required: true,
                    default: String::new(),
                },
                ToolParam {
                    name: "strategy".to_string(),
                    description: "replace, patch или rewrite.".to_string(),
                    required: false,
                    default: "replace".to_string(),
                },
                ToolParam {
                    name: "content".to_string(),
                    description: "Новое содержимое целиком (для rewrite).".to_string(),
                    required: false,
                    default: String::new(),
                },
                ToolParam {
                    name: "old_text".to_string(),
                    description: "Что заменить (для replace): точный фрагмент файла."
                        .to_string(),
                    required: false,
                    default: String::new(),
                },
                ToolParam {
                    name: "new_text".to_string(),
                    description: "На что заменить (для replace).".to_string(),
                    required: false,
                    default: String::new(),
                },
                ToolParam {
                    name: "patch".to_string(),
                    description: "Патч для стратегии patch: строки `-` удалить, `+` добавить, \
                                  остальные — контекст."
                        .to_string(),
                    required: false,
                    default: String::new(),
                },
                ToolParam {
                    name: "count".to_string(),
                    description: "Сколько вхождений заменить (по умолчанию 1).".to_string(),
                    required: false,
                    default: "1".to_string(),
                },
            ],
        },
        ToolSpec {
            name: "delete_file".to_string(),
            description: "Удаляет файл или пустую папку внутри workspace. Выход за пределы \
                          workspace запрещён; без workspace инструмент возвращает ошибку."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![ToolParam {
                name: "path".to_string(),
                description: "Путь к файлу или пустой папке относительно workspace.".to_string(),
                required: true,
                default: String::new(),
            }],
        },
        ToolSpec {
            name: "mkdir".to_string(),
            description: "Создаёт папку (включая вложенные) внутри workspace. Только при \
                          заданном workspace."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![ToolParam {
                name: "path".to_string(),
                description: "Путь папки относительно workspace.".to_string(),
                required: true,
                default: String::new(),
            }],
        },
        ToolSpec {
            name: "list_dir".to_string(),
            description: "Показывает файлы и папки workspace (один уровень). В отличие от \
                          list_files работает только через файловые инструменты workspace."
                .to_string(),
            enabled: true,
            kind: ToolKind::Builtin,
            command: Vec::new(),
            cwd: String::new(),
            timeout_secs: 20,
            params: vec![ToolParam {
                name: "path".to_string(),
                description: "Папка относительно workspace. По умолчанию — корень workspace."
                    .to_string(),
                required: false,
                default: String::new(),
            }],
        },
    ]
}

/// Разворачивает встроенные спецификации в `./tools/` (если их там ещё нет).
///
/// Вызывается при старте, чтобы папка с инструментами существовала всегда —
/// даже если модель ещё ни разу не обращалась к ним.
pub fn ensure_builtin_specs(dir: &Path) -> std::io::Result<()> {
    write_builtin_specs(dir)
}

/// Создаёт встроенные `.toml`-файлы, если папка пуста, и читает спецификации.
fn scan_or_create_builtins(dir: &Path) -> Vec<ToolSpec> {
    let specs = read_specs(dir);
    // Досоздаём недостающие встроенные спецификации: у пользователей,
    // обновивших Solo, в ./tools/ лежат только старые файлы, и новые
    // инструменты (например tree) иначе никогда не появятся.
    let missing: Vec<ToolSpec> = builtin_specs()
        .into_iter()
        .filter(|spec| !specs.iter().any(|have| have.name == spec.name))
        .collect();
    if !missing.is_empty() {
        let _ = add_builtin_specs(dir, &missing);
        return read_specs(dir);
    }
    if specs.is_empty() && write_builtin_specs(dir).is_err() {
        return specs;
    }
    if specs.is_empty() {
        return read_specs(dir);
    }
    specs
}

/// Дописывает недостающие встроенные спецификации, не трогая существующие.
fn add_builtin_specs(dir: &Path, specs: &[ToolSpec]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for spec in specs {
        let path = dir.join(format!("{}.toml", spec.name));
        if path.exists() {
            continue;
        }
        if let Ok(body) = toml::to_string_pretty(spec) {
            std::fs::write(&path, body)?;
        }
    }
    Ok(())
}

/// Записывает встроенные спецификации на диск (по одному файлу на инструмент).
fn write_builtin_specs(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for spec in builtin_specs() {
        let path = dir.join(format!("{}.toml", spec.name));
        if path.exists() {
            continue;
        }
        let body = match toml::to_string_pretty(&spec) {
            Ok(body) => body,
            Err(err) => {
                eprintln!(
                    "Solo: не удалось сериализовать встроенный инструмент `{}`: {err}",
                    spec.name
                );
                continue;
            }
        };
        let text = format!(
            "# Встроенный инструмент Solo: {}\n\
             # Файл перечитывается при загрузке реестра; инструмент только на чтение.\n\n\
             {body}",
            spec.name
        );
        if let Err(err) = std::fs::write(&path, text) {
            eprintln!(
                "Solo: не удалось записать инструмент `{}`: {err}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Читает все `*.toml` из папки, пропуская повреждённые файлы с предупреждением.
fn read_specs(dir: &Path) -> Vec<ToolSpec> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        })
        .collect();
    paths.sort();

    let mut specs: Vec<ToolSpec> = Vec::new();
    for path in paths {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!(
                    "Solo: инструмент `{}` пропущен, файл не читается: {err}",
                    path.display()
                );
                continue;
            }
        };
        let spec: ToolSpec = match toml::from_str(&text) {
            Ok(spec) => spec,
            Err(err) => {
                eprintln!(
                    "Solo: файл инструмента `{}` повреждён и пропущен: {err}",
                    path.display()
                );
                continue;
            }
        };
        if spec.name.trim().is_empty() {
            eprintln!(
                "Solo: файл инструмента `{}` пропущен: пустое имя",
                path.display()
            );
            continue;
        }
        if spec.kind == ToolKind::Command && spec.command.is_empty() {
            eprintln!("Solo: инструмент `{}` пропущен: пустая команда", spec.name);
            continue;
        }
        if specs.iter().any(|existing| existing.name == spec.name) {
            eprintln!(
                "Solo: дубликат инструмента `{}` из `{}` пропущен",
                spec.name,
                path.display()
            );
            continue;
        }
        specs.push(spec);
    }
    specs.sort_by(|left, right| left.name.cmp(&right.name));
    specs
}

/// Достаёт вызовы инструментов из текста ответа, если модель не умеет function-calling.
///
/// Поддерживаются два формата:
/// * блок кода с языком `tool`, внутри — JSON-объект или массив объектов;
/// * строка `TOOL: имя {"аргумент": "значение"}`.
pub fn parse_text_calls(text: &str) -> Vec<ToolCall> {
    let mut calls: Vec<ToolCall> = Vec::new();
    let mut block: Option<Vec<String>> = None;

    for line in text.lines() {
        if let Some(lines) = block.as_mut() {
            if line.trim().starts_with("```") {
                push_calls_from_json(&lines.join("\n"), &mut calls);
                block = None;
            } else {
                lines.push(line.to_string());
            }
            continue;
        }
        if let Some(language) = line.trim().strip_prefix("```") {
            if language.trim().eq_ignore_ascii_case("tool") {
                block = Some(Vec::new());
            }
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("TOOL:")
            .or_else(|| trimmed.strip_prefix("tool:"))
        {
            if let Some(call) = parse_tool_line(rest) {
                calls.push(call);
            }
        }
    }

    calls
}

/// Разбирает строку после префикса `TOOL:`.
fn parse_tool_line(rest: &str) -> Option<ToolCall> {
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let name_end = rest
        .find(|ch: char| ch.is_whitespace() || ch == '{' || ch == '`')
        .unwrap_or(rest.len());
    let name = rest[..name_end].trim().trim_matches('`').trim();
    if name.is_empty() {
        return None;
    }
    let tail = rest[name_end..].trim().trim_matches('`').trim();
    let arguments = if tail.is_empty() {
        Value::Object(Map::new())
    } else {
        match json_object_at(tail) {
            Some((object, _)) => serde_json::from_str::<Value>(object)
                .ok()
                .filter(|value| value.is_object())
                .unwrap_or_else(|| Value::Object(Map::new())),
            None => Value::Object(Map::new()),
        }
    };
    Some(ToolCall {
        name: name.to_string(),
        arguments,
    })
}

/// Добавляет вызовы из JSON: один объект, массив или несколько объектов подряд.
fn push_calls_from_json(text: &str, calls: &mut Vec<ToolCall>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        collect_calls(&value, calls);
        return;
    }
    let mut cursor = 0usize;
    while cursor < trimmed.len() {
        let Some((object, end)) = json_object_at(&trimmed[cursor..]) else {
            break;
        };
        if let Ok(value) = serde_json::from_str::<Value>(object) {
            collect_calls(&value, calls);
        }
        cursor += end;
    }
}

/// Рекурсивно собирает вызовы из JSON-значения.
fn collect_calls(value: &Value, calls: &mut Vec<ToolCall>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_calls(item, calls);
            }
        }
        Value::Object(_) => {
            if let Some(call) = call_from_value(value) {
                calls.push(call);
            }
        }
        _ => {}
    }
}

/// Превращает JSON-объект `{"name": "...", "arguments": {...}}` в вызов.
fn call_from_value(value: &Value) -> Option<ToolCall> {
    let object = value.as_object()?;
    let name = object
        .get("name")
        .or_else(|| object.get("tool"))?
        .as_str()?
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let arguments = match object
        .get("arguments")
        .or_else(|| object.get("parameters"))
        .or_else(|| object.get("args"))
    {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text.trim())
            .ok()
            .filter(|value| value.is_object())
            .unwrap_or_else(|| Value::Object(Map::new())),
        Some(Value::Null) | None => Value::Object(Map::new()),
        Some(other) => other.clone(),
    };
    Some(ToolCall { name, arguments })
}

/// Находит первый сбалансированный JSON-объект: `(срез, индекс за ним)`.
fn json_object_at(text: &str) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let start = text.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((&text[start..=index], index + 1));
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn registry(specs: Vec<ToolSpec>) -> ToolRegistry {
        ToolRegistry {
            specs,
            dir: PathBuf::new(),
            roots: crate::workspace::Roots::homespace_only(manifest_dir()),
            files_log: manifest_dir()
                .join("target")
                .join("solo-test-files.log"),
            actor: crate::filetools::Actor::main("test-chat", "test-session"),
        }
    }

    fn builtin_registry() -> ToolRegistry {
        registry(builtin_specs())
    }

    fn param(name: &str, required: bool, default: &str) -> ToolParam {
        ToolParam {
            name: name.to_string(),
            description: String::new(),
            required,
            default: default.to_string(),
        }
    }

    fn command_spec(name: &str, command: &[&str], params: Vec<ToolParam>) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: "тестовый инструмент".to_string(),
            enabled: true,
            kind: ToolKind::Command,
            command: command.iter().map(|token| token.to_string()).collect(),
            cwd: String::new(),
            timeout_secs: 20,
            params,
        }
    }

    fn empty_args() -> Map<String, Value> {
        Map::new()
    }

    #[test]
    fn builtin_specs_are_valid_and_roundtrip_through_toml() {
        let specs = builtin_specs();
        // 13 встроенных инструментов: 8 исходных + 5 файловых для workspace.
        assert_eq!(specs.len(), 13);
        for spec in specs {
            if spec.kind == ToolKind::Command {
                assert!(!spec.command.is_empty(), "{}: пустая команда", spec.name);
                // Никаких `cmd /c` и `sh -c` — только прямые бинарники.
                assert_ne!(spec.command[0], "cmd");
                assert_ne!(spec.command[0], "sh");
            }
            let text = toml::to_string_pretty(&spec).expect("спецификация сериализуется");
            let parsed: ToolSpec = toml::from_str(&text).expect("спецификация читается обратно");
            assert_eq!(parsed.name, spec.name);
            assert_eq!(parsed.kind, spec.kind);
            assert_eq!(parsed.command, spec.command);
            assert_eq!(parsed.params.len(), spec.params.len());
        }
    }

    #[test]
    fn command_template_substitutes_and_drops_missing_flags() {
        let spec = command_spec(
            "git_log",
            &["git", "--no-pager", "log", "--oneline", "-n", "{limit}"],
            vec![param("limit", false, "")],
        );

        // Параметр не передан: удаляется и `{limit}`, и флаг `-n`.
        let argv = build_command(&spec, &empty_args()).expect("команда собрана");
        assert_eq!(argv, vec!["git", "--no-pager", "log", "--oneline"]);

        let mut args = Map::new();
        args.insert("limit".to_string(), json!(5));
        let argv = build_command(&spec, &args).expect("команда собрана");
        assert_eq!(
            argv,
            vec!["git", "--no-pager", "log", "--oneline", "-n", "5"]
        );
    }

    #[test]
    fn command_template_uses_default_value() {
        let spec = builtin_specs()
            .into_iter()
            .find(|spec| spec.name == "git_log")
            .expect("git_log встроен");
        let argv = build_command(&spec, &empty_args()).expect("команда собрана");
        assert_eq!(
            argv,
            vec!["git", "--no-pager", "log", "--oneline", "-n", "10"]
        );
    }

    #[test]
    fn command_template_drops_optional_path_but_keeps_query() {
        let spec = command_spec(
            "search_files",
            &["rg", "-i", "{query}", "{path}"],
            vec![param("query", true, ""), param("path", false, "")],
        );
        let mut args = Map::new();
        args.insert("query".to_string(), json!("llama-server"));
        let argv = build_command(&spec, &args).expect("команда собрана");
        assert_eq!(argv, vec!["rg", "-i", "llama-server"]);
    }

    #[test]
    fn command_template_handles_inline_placeholder() {
        let spec = command_spec(
            "rg_limited",
            &["rg", "--max-count={limit}", "{query}"],
            vec![param("limit", true, ""), param("query", true, "")],
        );
        let mut args = Map::new();
        args.insert("limit".to_string(), json!(3));
        args.insert("query".to_string(), json!("fn main"));
        let argv = build_command(&spec, &args).expect("команда собрана");
        assert_eq!(argv, vec!["rg", "--max-count=3", "fn main"]);
    }

    #[test]
    fn command_template_rejects_nul_byte() {
        let spec = command_spec("echo", &["echo", "{query}"], vec![param("query", true, "")]);
        let mut args = Map::new();
        args.insert("query".to_string(), json!("a\0b"));
        assert!(build_command(&spec, &args).is_err());
    }

    #[test]
    fn command_template_rejects_leading_dash_value() {
        let spec = command_spec("rg", &["rg", "{query}"], vec![param("query", true, "")]);
        let mut args = Map::new();
        args.insert("query".to_string(), json!("--pre=calc.exe"));
        let err = build_command(&spec, &args).expect_err("флаг из значения запрещён");
        assert!(err.contains("флаг"), "неожиданный текст: {err}");

        // Литеральный флаг из шаблона по-прежнему работает.
        let spec = command_spec(
            "rg",
            &["rg", "-i", "{query}"],
            vec![param("query", true, "")],
        );
        let mut safe = Map::new();
        safe.insert("query".to_string(), json!("llama"));
        assert_eq!(
            build_command(&spec, &safe).expect("безопасная команда"),
            vec!["rg", "-i", "llama"]
        );
    }

    #[test]
    fn path_sanitizer_allows_root_and_rejects_escape() {
        let registry = registry(Vec::new());
        assert!(registry.resolve_in_root("src/main.rs").is_ok());
        assert!(registry.resolve_in_root(".").is_ok());

        let err = registry
            .resolve_in_root("../")
            .expect_err("выход за пределы корня запрещён");
        assert!(err.contains("пределы"), "неожиданный текст: {err}");

        // Абсолютный путь вне корня (существует на всех платформах).
        let outside = manifest_dir()
            .parent()
            .and_then(|dir| dir.parent())
            .map(|dir| dir.to_path_buf());
        if let Some(outside) = outside {
            let raw = outside.to_string_lossy().to_string();
            assert!(registry.resolve_in_root(&raw).is_err());
        }
    }

    #[test]
    fn is_within_root_checks_prefix_boundary() {
        let root = manifest_dir();
        let inside = root.join("src").join("tools.rs");
        assert!(is_within_root(&root, &inside));
        assert!(is_within_root(&root, &root));
        let sibling = PathBuf::from(format!("{}-sibling", root.display()));
        assert!(!is_within_root(&root, &sibling));
    }

    #[tokio::test]
    async fn read_file_builtin_reads_file_inside_root() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: json!({"path": "Cargo.toml"}),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        assert!(output.content.contains("[package]"));
        assert!(output.content.contains("name = \"solo\""));
    }

    #[tokio::test]
    async fn read_file_builtin_rejects_escape() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: json!({"path": "../"}),
            })
            .await;
        assert!(!output.ok);
        assert!(output.content.contains("пределы"), "{}", output.content);
    }

    #[tokio::test]
    async fn read_file_builtin_respects_line_limit() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: json!({"path": "Cargo.toml", "limit": 3}),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        assert!(
            output.content.contains("первые 3 строк"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn list_files_builtin_lists_src() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "list_files".to_string(),
                arguments: json!({"path": "src"}),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        assert!(output.content.contains("tools.rs"), "{}", output.content);
        assert!(output.content.contains("Папка: src"), "{}", output.content);
    }

    #[tokio::test]
    async fn find_files_builtin_finds_rust_sources() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "find_files".to_string(),
                arguments: json!({"mask": "*.rs", "path": "src"}),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        assert!(output.content.contains("main.rs"), "{}", output.content);
        assert!(output.content.contains("tools.rs"), "{}", output.content);
    }

    #[tokio::test]
    async fn find_files_builtin_rejects_escape() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "find_files".to_string(),
                arguments: json!({"mask": "*.rs", "path": "../"}),
            })
            .await;
        assert!(!output.ok);
        assert!(output.content.contains("пределы"), "{}", output.content);
    }

    #[tokio::test]
    async fn execute_reports_missing_required_argument() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: json!({}),
            })
            .await;
        assert!(!output.ok);
        assert!(
            output.content.contains("обязательный параметр"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn execute_reports_unknown_tool() {
        let registry = builtin_registry();
        let output = registry
            .execute(&ToolCall {
                name: "rm_rf".to_string(),
                arguments: json!({}),
            })
            .await;
        assert!(!output.ok);
        assert!(output.content.contains("не найден"), "{}", output.content);
    }

    #[tokio::test]
    async fn execute_reports_disabled_tool() {
        let mut specs = builtin_specs();
        for spec in &mut specs {
            if spec.name == "git_status" {
                spec.enabled = false;
            }
        }
        let registry = registry(specs);
        let output = registry
            .execute(&ToolCall {
                name: "git_status".to_string(),
                arguments: json!({}),
            })
            .await;
        assert!(!output.ok);
        assert!(output.content.contains("отключён"), "{}", output.content);
    }

    #[test]
    fn openai_tools_have_function_shape() {
        let mut specs = builtin_specs();
        for spec in &mut specs {
            if spec.name == "git_status" {
                spec.enabled = false;
            }
        }
        let registry = registry(specs);
        let tools = registry.to_openai_tools();
        let tools = tools.as_array().expect("массив инструментов");
        // tree включён по умолчанию, всего 12 отдаваемых модели (13 минус git_status).
        assert_eq!(tools.len(), 12);
        assert!(!registry.is_empty());

        let read_file = tools
            .iter()
            .find(|tool| tool["function"]["name"] == "read_file")
            .expect("read_file отдан модели");
        assert_eq!(read_file["type"], "function");
        assert_eq!(read_file["function"]["parameters"]["type"], "object");
        assert_eq!(
            read_file["function"]["parameters"]["properties"]["path"]["type"],
            "string"
        );
        let required = read_file["function"]["parameters"]["required"]
            .as_array()
            .expect("список обязательных параметров");
        assert!(required.iter().any(|item| item == "path"));
        assert!(!required.iter().any(|item| item == "limit"));

        assert!(tools
            .iter()
            .all(|tool| tool["function"]["name"] != "git_status"));
        assert!(registry.is_empty().eq(&false));
    }

    #[test]
    fn empty_registry_is_empty() {
        let registry = registry(Vec::new());
        assert!(registry.is_empty());
        assert_eq!(registry.to_openai_tools().as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn parse_text_calls_supports_fenced_block_and_tool_line() {
        let text = r#"
Нашёл нужное, вот вызов:

```tool
{"name": "search_files", "arguments": {"query": "llama-server"}}
```

И ещё один:

TOOL: read_file {"path": "src/main.rs"}
"#;
        let calls = parse_text_calls(text);
        assert_eq!(calls.len(), 2, "вызовы: {calls:?}");
        assert_eq!(calls[0].name, "search_files");
        assert_eq!(calls[0].arguments["query"], "llama-server");
        assert_eq!(calls[1].name, "read_file");
        assert_eq!(calls[1].arguments["path"], "src/main.rs");
    }

    #[test]
    fn parse_text_calls_supports_array_and_line_without_arguments() {
        let text =
            "```tool\n[{\"name\":\"a\",\"arguments\":{}},{\"name\":\"b\"}]\n```\nTOOL: list_files";
        let calls = parse_text_calls(text);
        let names: Vec<&str> = calls.iter().map(|call| call.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "list_files"]);
        assert!(calls[2]
            .arguments
            .as_object()
            .is_some_and(|arguments| arguments.is_empty()));
    }

    #[test]
    fn parse_text_calls_ignores_broken_json_and_plain_text() {
        assert!(parse_text_calls("просто ответ без вызовов").is_empty());
        assert!(parse_text_calls("```tool\n{это не json\n```").is_empty());
        assert!(parse_text_calls("TOOL:").is_empty());
        assert!(parse_text_calls("```json\n{\"name\":\"x\"}\n```").is_empty());
    }

    #[test]
    fn parse_text_calls_accepts_json_string_arguments() {
        let text = "TOOL: read_file {\"path\":\"Cargo.toml\"}";
        let calls = parse_text_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments["path"], "Cargo.toml");
    }

    #[test]
    fn glob_matching_is_case_insensitive() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "main.rs.bak"));
        assert!(glob_match("*main*", "main.rs"));
        assert!(glob_match("m?in.rs", "main.rs"));
        assert!(glob_match("*.RS", "main.rs"));
        assert!(matches_mask("*.rs", "MAIN.RS"));
        assert!(matches_mask("main", "main.rs"));
        assert!(!matches_mask("", "main.rs"));
    }

    #[test]
    fn truncate_output_keeps_multibyte_chars_intact() {
        let text = "привет".repeat(MAX_OUTPUT_CHARS);
        let truncated = truncate_output(&text);
        assert!(truncated.ends_with("… (обрезано)"));
        assert!(truncated.chars().count() > MAX_OUTPUT_CHARS);
        let short = "короткий текст";
        assert_eq!(truncate_output(short), short);
    }

    #[test]
    fn argument_map_accepts_json_string() {
        let map = argument_map(&json!("{\"path\": \"src\"}"));
        assert_eq!(arg_str(&map, "path"), Some("src".to_string()));
        assert_eq!(arg_str(&Map::new(), "path"), None);
        let map = argument_map(&json!({"limit": 5}));
        assert_eq!(arg_str(&map, "limit"), Some("5".to_string()));
    }

    /// Временная папка внутри `target/`, удаляется вручную.
    fn temp_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "solo-tools-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        );
        let dir = manifest_dir().join("target").join(unique);
        std::fs::create_dir_all(&dir).expect("временная папка создана");
        dir
    }

    #[test]
    fn load_creates_builtin_toml_files_on_first_run() {
        let dir = temp_dir("load");
        let specs = scan_or_create_builtins(&dir);
        assert_eq!(specs.len(), 13, "загружены все встроенные инструменты");
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .expect("папка читается")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".toml"))
            .collect();
        files.sort();
        assert_eq!(files.len(), 13);
        assert!(files.contains(&"read_file.toml".to_string()));

        // Второй вызов перечитывает уже готовые файлы, не перезаписывая их.
        let again = scan_or_create_builtins(&dir);
        assert_eq!(again.len(), 13);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_toml_is_skipped_without_panic() {
        let dir = temp_dir("broken");
        std::fs::write(dir.join("good.toml"), {
            let spec = command_spec("good", &["git", "version"], Vec::new());
            toml::to_string_pretty(&spec).expect("спецификация сериализуется")
        })
        .expect("файл записан");
        std::fs::write(dir.join("bad.toml"), "name = \"bad\"\ncommand = [1, 2\n")
            .expect("файл записан");
        let specs = read_specs(&dir);
        let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        assert_eq!(names, vec!["good"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn command_tool_reports_missing_binary() {
        let spec = command_spec(
            "definitely_missing",
            &["solo-definitely-missing-binary-xyz", "{query}"],
            vec![param("query", true, "")],
        );
        let registry = registry(vec![spec]);
        let mut args = Map::new();
        args.insert("query".to_string(), json!("x"));
        let output = registry
            .execute(&ToolCall {
                name: "definitely_missing".to_string(),
                arguments: Value::Object(args),
            })
            .await;
        assert!(!output.ok, "{}", output.content);
        assert!(
            output.content.contains("не удалось запустить"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn command_tool_reports_nonzero_exit_code() {
        // Заведомо неверный флаг: git печатает подсказку и выходит с ненулевым кодом.
        // Если git не установлен, тест не имеет смысла — пропускаем.
        if std::process::Command::new("git")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let spec = command_spec("git_bad_flag", &["git", "--solo-bad-flag-xyz"], Vec::new());
        let registry = registry(vec![spec]);
        let output = registry
            .execute(&ToolCall {
                name: "git_bad_flag".to_string(),
                arguments: json!({}),
            })
            .await;
        assert!(!output.ok, "{}", output.content);
        assert!(
            output.content.contains("код") || output.content.contains("прервана"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn command_tool_times_out_and_reports_kill() {
        // Команда, которая точно не завершится за 1 секунду. На Windows и Linux
        // проверяем доступность бинарника и без него тест пропускаем.
        let program = if cfg!(windows) { "ping" } else { "sleep" };
        let argv: Vec<&str> = if cfg!(windows) {
            vec![program, "-n", "30", "127.0.0.1"]
        } else {
            vec![program, "30"]
        };
        if std::process::Command::new(program)
            .arg(if cfg!(windows) { "-n" } else { "--version" })
            .arg(if cfg!(windows) { "1" } else { "0" })
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let mut spec = command_spec("slow", &argv, Vec::new());
        spec.timeout_secs = 1;
        let registry = registry(vec![spec]);
        let started = std::time::Instant::now();
        let output = registry
            .execute(&ToolCall {
                name: "slow".to_string(),
                arguments: json!({}),
            })
            .await;
        assert!(!output.ok, "{}", output.content);
        assert!(
            output.content.contains("время ожидания"),
            "{}",
            output.content
        );
        // Таймаут не должен ощутимо превышать заданную секунду.
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "таймаут не сработал вовремя"
        );
    }

    #[tokio::test]
    async fn tree_tool_shows_project_structure() {
        // Реестр с корнем проекта (manifest dir), а не target/debug.
        let reg = builtin_registry();
        let out = reg
            .execute(&ToolCall {
                name: "tree".into(),
                arguments: serde_json::json!({"path": ".", "depth": 2, "limit": 200}),
            })
            .await;
        assert!(out.ok, "tree должен работать: {}", out.content);
        assert!(out.content.contains("src"), "видим папку src");
        assert!(out.content.contains("Cargo.toml"), "видим файл проекта");
        assert!(out.content.contains("Дерево"), "есть заголовок");
    }
    /// Реестр с заданным workspace — как при работе в сессии проекта.
    fn registry_with_workspace(work: PathBuf) -> ToolRegistry {
        let mut registry = registry(builtin_specs());
        registry.set_workspace(Some(work));
        registry
    }

    #[tokio::test]
    async fn tree_resolves_relative_to_workspace() {
        let home = temp_dir("tree-home");
        let work = temp_dir("tree-work");
        std::fs::create_dir_all(work.join("app")).expect("app");
        std::fs::write(work.join("app").join("main.rs"), b"fn main() {}").expect("файл");
        std::fs::create_dir_all(home.join("app")).expect("home app");
        std::fs::write(home.join("app").join("other.rs"), b"x").expect("файл");

        let mut registry = registry_with_workspace(work.clone());
        // homespace тоже задаём, чтобы границы были честными.
        registry.roots.homespace = home.clone();

        let output = registry
            .execute(&ToolCall {
                name: "tree".to_string(),
                arguments: serde_json::json!({ "path": ".", "depth": 2 }),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        // Видим файл из workspace и не видим файл из homespace.
        assert!(output.content.contains("main.rs"), "{}", output.content);
        assert!(!output.content.contains("other.rs"), "{}", output.content);
        assert!(output.content.contains("workspace"), "{}", output.content);

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn tree_uses_homespace_without_workspace() {
        let home = temp_dir("tree-home2");
        std::fs::create_dir_all(home.join("src")).expect("src");
        std::fs::write(home.join("src").join("lib.rs"), b"x").expect("файл");

        let mut registry = registry(builtin_specs());
        registry.roots.homespace = home.clone();

        let output = registry
            .execute(&ToolCall {
                name: "tree".to_string(),
                arguments: serde_json::json!({ "path": ".", "depth": 2 }),
            })
            .await;
        assert!(output.ok, "{}", output.content);
        assert!(output.content.contains("lib.rs"), "{}", output.content);
        assert!(output.content.contains("homespace"), "{}", output.content);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn tree_rejects_escape_from_workspace() {
        let home = temp_dir("tree-home3");
        let work = temp_dir("tree-work3");
        std::fs::write(home.join("secret.rs"), b"x").expect("секрет");

        let mut registry = registry_with_workspace(work.clone());
        registry.roots.homespace = home.clone();

        let output = registry
            .execute(&ToolCall {
                name: "tree".to_string(),
                arguments: serde_json::json!({ "path": ".." }),
            })
            .await;
        assert!(!output.ok, "выход за workspace должен быть отклонён");
        assert!(
            output.content.contains("workspace"),
            "сообщение понятное: {}",
            output.content
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn read_file_respects_workspace_boundary() {
        let home = temp_dir("rf-home");
        let work = temp_dir("rf-work");
        std::fs::write(work.join("inside.txt"), b"inside").expect("внутри");
        std::fs::write(home.join("outside.txt"), b"outside").expect("снаружи");

        let mut registry = registry_with_workspace(work.clone());
        registry.roots.homespace = home.clone();

        let inside = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: serde_json::json!({ "path": "inside.txt" }),
            })
            .await;
        assert!(inside.ok, "{}", inside.content);
        assert!(inside.content.contains("inside"));

        // Тот же файл из homespace недоступен: workspace — граница.
        let outside = registry
            .execute(&ToolCall {
                name: "read_file".to_string(),
                arguments: serde_json::json!({
                    "path": home.join("outside.txt").to_string_lossy()
                }),
            })
            .await;
        assert!(!outside.ok, "чтение за пределы workspace запрещено");
        assert!(
            outside.content.contains("workspace"),
            "{}",
            outside.content
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Файловые инструменты через реестр: успех, стратегии, границы, журнал.
    #[tokio::test]
    async fn file_tools_write_only_inside_workspace() {
        let home = temp_dir("ft-home");
        let work = temp_dir("ft-work");
        let mut registry = registry_with_workspace(work.clone());
        registry.roots.homespace = home.clone();
        registry.files_log = home.join("files.log");

        // create_file: успешное создание.
        let created = registry
            .execute(&ToolCall {
                name: "create_file".to_string(),
                arguments: json!({"path": "src/hello.rs", "content": "fn main() {}\n"}),
            })
            .await;
        assert!(created.ok, "{}", created.content);
        assert_eq!(
            std::fs::read_to_string(work.join("src").join("hello.rs")).expect("файл"),
            "fn main() {}\n"
        );

        // Повтор без overwrite — отказ, с overwrite — успех.
        let again = registry
            .execute(&ToolCall {
                name: "create_file".to_string(),
                arguments: json!({"path": "src/hello.rs", "content": "x"}),
            })
            .await;
        assert!(!again.ok);
        assert!(again.content.contains("уже существует"), "{}", again.content);
        let over = registry
            .execute(&ToolCall {
                name: "create_file".to_string(),
                arguments: json!({"path": "src/hello.rs", "content": "y", "overwrite": true}),
            })
            .await;
        assert!(over.ok, "{}", over.content);

        // edit_file: замена блока.
        let edited = registry
            .execute(&ToolCall {
                name: "edit_file".to_string(),
                arguments: json!({
                    "path": "src/hello.rs",
                    "strategy": "replace",
                    "old_text": "y",
                    "new_text": "fn ready() {}\n"
                }),
            })
            .await;
        assert!(edited.ok, "{}", edited.content);

        // list_dir и mkdir.
        let made = registry
            .execute(&ToolCall {
                name: "mkdir".to_string(),
                arguments: json!({"path": "docs"}),
            })
            .await;
        assert!(made.ok, "{}", made.content);
        let listing = registry
            .execute(&ToolCall {
                name: "list_dir".to_string(),
                arguments: json!({"path": "."}),
            })
            .await;
        assert!(listing.ok, "{}", listing.content);
        assert!(listing.content.contains("docs/"), "{}", listing.content);

        // Выход за workspace: отказ с понятным текстом.
        let escaped = registry
            .execute(&ToolCall {
                name: "create_file".to_string(),
                arguments: json!({"path": "../outside.txt", "content": "x"}),
            })
            .await;
        assert!(!escaped.ok);
        assert!(escaped.content.contains("workspace"), "{}", escaped.content);

        // Все операции попали в журнал.
        let log = std::fs::read_to_string(home.join("files.log")).expect("журнал");
        assert!(log.contains("create_file"), "{log}");
        assert!(log.contains("edit_file:replace"), "{log}");
        assert!(log.contains("mkdir"), "{log}");
        assert!(log.contains("list_dir"), "{log}");
        assert!(log.contains("отказ"), "{log}");

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Без workspace файловые инструменты возвращают единый отказ.
    #[tokio::test]
    async fn file_tools_require_workspace() {
        let home = temp_dir("ft-nows");
        let mut registry = registry(builtin_specs());
        registry.roots = crate::workspace::Roots::homespace_only(home.clone());
        registry.files_log = home.join("files.log");

        for (name, arguments) in [
            ("create_file", json!({"path": "a.txt", "content": "x"})),
            ("mkdir", json!({"path": "dir"})),
            ("list_dir", json!({"path": "."})),
            ("delete_file", json!({"path": "a.txt"})),
            (
                "edit_file",
                json!({"path": "a.txt", "strategy": "rewrite", "content": "x"}),
            ),
        ] {
            let output = registry
                .execute(&ToolCall {
                    name: name.to_string(),
                    arguments,
                })
                .await;
            assert!(!output.ok, "{name}: {}", output.content);
            assert_eq!(
                output.content, crate::workspace::NO_WORKSPACE,
                "{name}: неожиданный текст"
            );
        }

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn edit_file_rejects_unknown_strategy() {
        let home = temp_dir("ft-strategy");
        let work = temp_dir("ft-strategy-work");
        std::fs::write(work.join("a.txt"), "текст").expect("файл");
        let mut registry = registry_with_workspace(work.clone());
        registry.roots.homespace = home.clone();
        registry.files_log = home.join("files.log");

        let output = registry
            .execute(&ToolCall {
                name: "edit_file".to_string(),
                arguments: json!({"path": "a.txt", "strategy": "магия"}),
            })
            .await;
        assert!(!output.ok);
        assert!(
            output.content.contains("неизвестная стратегия"),
            "{}",
            output.content
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
    }
}
