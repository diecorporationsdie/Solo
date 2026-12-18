//! Сессии — контейнеры чатов с общим workspace.
//!
//! Сессия задаёт рабочую папку проекта. Чаты внутри неё наследуют этот
//! workspace, поэтому менять путь приходится в одном месте.
//!
//! Хранение: `./data/sessions.toml`.

use serde::{Deserialize, Serialize};

use crate::storage::{now_unix, Paths};

/// Имя сессии, создаваемой автоматически при первом запуске после обновления.
pub const DEFAULT_SESSION_NAME: &str = "Общая";

/// Сессия: имя, workspace и список чатов.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub name: String,
    /// Рабочая папка проекта. Пусто — агент работает только в homespace.
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub updated: i64,
    /// Раскрыт ли узел в левом меню (состояние сохраняется).
    #[serde(default = "default_expanded")]
    pub expanded: bool,
    /// Профиль главного агента сессии. Пусто — активный из настроек.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_agent: String,
    /// Модель главного агента. Пусто — модель из настроек.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_model: String,
    /// Подчинённые агенты именно этой сессии: роли и модели.
    ///
    /// Пусто — используются глобальные субагенты из `data/subagents.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<crate::subagents::SubAgent>,
}

fn default_expanded() -> bool {
    true
}

impl Session {
    pub fn new(name: impl Into<String>, workspace: impl Into<String>) -> Self {
        let now = now_unix();
        let name = name.into();
        Self {
            id: format!("sess-{now:x}-{}", crate::storage::new_id(now)),
            name,
            workspace: workspace.into(),
            created: now,
            updated: now,
            expanded: true,
            main_agent: String::new(),
            main_model: String::new(),
            agents: Vec::new(),
        }
    }

    pub fn touch(&mut self) {
        self.updated = now_unix();
    }

    pub fn has_workspace(&self) -> bool {
        !self.workspace.trim().is_empty()
    }

    /// Есть ли собственный главный агент (иначе берём активный из настроек).
    pub fn has_main_agent(&self) -> bool {
        !self.main_agent.trim().is_empty()
    }

    /// Есть ли своя модель главного агента.
    #[allow(dead_code)]
    pub fn has_main_model(&self) -> bool {
        !self.main_model.trim().is_empty()
    }

    /// Агенты сессии, доступные для делегирования.
    ///
    /// Собственный список сессии приоритетнее: он и есть «подчинение».
    #[allow(dead_code)]
    pub fn active_agents(&self) -> Vec<crate::subagents::SubAgent> {
        self.agents.clone()
    }

    /// Краткое описание конфигурации агентов для UI и логов.
    pub fn agents_summary(&self) -> String {
        let main = if self.has_main_agent() {
            self.main_agent.clone()
        } else {
            "из настроек".to_string()
        };
        format!("{main} + {} агент(ов)", self.agents.len())
    }

    /// Корни для агента: homespace приложения + возможно заданный workspace.
    #[allow(dead_code)]
    pub fn roots(&self, paths: &Paths) -> crate::workspace::Roots {
        crate::workspace::Roots::from_config(paths.root.clone(), &self.workspace)
    }
}

/// Файл `sessions.toml`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionsFile {
    #[serde(default)]
    sessions: Vec<Session>,
}

/// Хранилище сессий.
#[derive(Debug, Clone, Default)]
pub struct SessionStore {
    pub sessions: Vec<Session>,
    pub path: std::path::PathBuf,
}

impl SessionStore {
    /// Загружает сессии; при отсутствии файла создаёт дефолтную.
    ///
    /// Миграция: все существующие чаты привязываются к дефолтной сессии
    /// с пустым workspace — поведение остаётся прежним.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.data_dir().join("sessions.toml");
        let mut sessions = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<SessionsFile>(&text) {
                Ok(file) => file.sessions,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Создана общая сессия.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };

        // Чиним пустые id, иначе привязка чатов поедет.
        let mut changed = false;
        for (idx, session) in sessions.iter_mut().enumerate() {
            if session.id.trim().is_empty() {
                session.id = format!("sess-fix-{idx}");
                changed = true;
            }
            if session.name.trim().is_empty() {
                session.name = format!("Сессия {}", idx + 1);
                changed = true;
            }
        }

        if sessions.is_empty() {
            sessions.push(Session::new(DEFAULT_SESSION_NAME, ""));
            changed = true;
        }

        let store = Self {
            sessions,
            path,
        };
        if changed {
            let _ = store.save();
        }
        store
    }

    /// Атомарная запись.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = SessionsFile {
            sessions: self.sessions.clone(),
        };
        let text = toml::to_string_pretty(&file)?;
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    pub fn upsert(&mut self, session: Session) {
        if let Some(existing) = self.sessions.iter_mut().find(|s| s.id == session.id) {
            *existing = session;
        } else {
            self.sessions.push(session);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|s| s.id != id);
        self.sessions.len() != before
    }

    /// Сессия по умолчанию: первая в списке (она же «Общая» после миграции).
    pub fn default_session(&self) -> Option<&Session> {
        self.sessions.first()
    }

    pub fn default_session_id(&self) -> String {
        self.sessions
            .first()
            .map(|s| s.id.clone())
            .unwrap_or_default()
    }

    /// Устанавливает workspace сессии. Пустая строка — сброс.
    pub fn set_workspace(&mut self, session_id: &str, workspace: &str) -> bool {
        match self.get_mut(session_id) {
            Some(session) => {
                session.workspace = workspace.trim().to_string();
                session.touch();
                true
            }
            None => false,
        }
    }

    /// Привязывает чаты без сессии к дефолтной — миграция старых файлов.
    ///
    /// Возвращает сколько чатов потребовалось migrate.
    pub fn migrate_orphan_chats(&self, paths: &Paths) -> usize {
        let fallback = self.default_session_id();
        if fallback.is_empty() {
            return 0;
        }
        let mut migrated = 0;
        for summary in crate::storage::scan_index(paths) {
            if !summary.session_id.trim().is_empty() {
                continue;
            }
            let path = paths.chat_file(&summary.id);
            let Some(mut chat) = crate::storage::load_chat(&path) else {
                continue;
            };
            chat.session_id = fallback.clone();
            if crate::storage::save_chat(paths, &chat).is_ok() {
                migrated += 1;
            }
        }
        migrated
    }

    /// Сессии, в которых есть хотя бы один чат.
    #[allow(dead_code)]
    pub fn session_has_chats(&self, paths: &Paths, session_id: &str) -> bool {
        crate::storage::scan_index(paths)
            .iter()
            .any(|c| c.session_id == session_id)
    }
}

/// Собирает иерархию «сессия → чаты» для левого меню.
///
/// Чаты без сессии попадают в первую сессию: после миграции их быть не должно,
/// но на диске могут оставаться файлы от старых версий.
pub fn build_tree(
    store: &SessionStore,
    index: &[crate::storage::ChatSummary],
) -> Vec<SessionNode> {
    let fallback = store.default_session_id();
    let mut nodes: Vec<SessionNode> = store
        .sessions
        .iter()
        .map(|session| SessionNode {
            session: session.clone(),
            chats: Vec::new(),
        })
        .collect();

    for chat in index {
        let target = if chat.session_id.trim().is_empty() {
            fallback.as_str()
        } else {
            chat.session_id.as_str()
        };
        let Some(node) = nodes.iter_mut().find(|n| n.session.id == target) else {
            // Сессия удалена, а чат остался — кладём в первую доступную.
            if let Some(first) = nodes.first_mut() {
                first.chats.push(chat.clone());
            }
            continue;
        };
        node.chats.push(chat.clone());
    }

    // Свежие сверху, и внутри сессии тоже.
    for node in nodes.iter_mut() {
        node.chats
            .sort_by_key(|c| std::cmp::Reverse(c.updated));
    }
    nodes.sort_by_key(|n| std::cmp::Reverse(n.session.updated));
    nodes
}

/// Узел иерархии: сессия и её чаты.
#[derive(Debug, Clone)]
pub struct SessionNode {
    pub session: Session,
    pub chats: Vec<crate::storage::ChatSummary>,
}

impl SessionNode {
    /// Сколько сообщений во всех чатах сессии.
    #[allow(dead_code)]
    pub fn total_messages(&self) -> usize {
        self.chats.iter().map(|c| c.messages).sum()
    }

    /// Последняя активность: максимум по чатам и самой сессии.
    #[allow(dead_code)]
    pub fn last_activity(&self) -> i64 {
        self.chats
            .iter()
            .map(|c| c.updated)
            .max()
            .unwrap_or(self.session.updated)
            .max(self.session.updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{scan_index, Chat, Paths};

    fn temp_paths(tag: &str) -> Paths {
        let unique = format!(
            "solo-sess-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let paths = Paths { root };
        let _ = paths.ensure();
        paths
    }

    #[test]
    fn first_load_creates_default_session() {
        let paths = temp_paths("default");
        let store = SessionStore::load(&paths);
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.sessions[0].name, DEFAULT_SESSION_NAME);
        assert!(!store.sessions[0].has_workspace());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn sessions_persist_roundtrip() {
        let paths = temp_paths("persist");
        let mut store = SessionStore::load(&paths);
        let session = Session::new("Проект X", "/tmp/project");
        let id = session.id.clone();
        store.upsert(session);
        store.save().expect("сохранение");

        let reloaded = SessionStore::load(&paths);
        let found = reloaded.get(&id).expect("сессия найдена");
        assert_eq!(found.name, "Проект X");
        assert_eq!(found.workspace, "/tmp/project");
        assert!(found.has_workspace());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn set_workspace_updates_and_resets() {
        let paths = temp_paths("setws");
        let mut store = SessionStore::load(&paths);
        let id = store.default_session_id();

        assert!(store.set_workspace(&id, "/work/a"));
        assert!(store.get(&id).expect("есть").has_workspace());

        // Пустая строка — сброс к «только homespace».
        assert!(store.set_workspace(&id, "  "));
        assert!(!store.get(&id).expect("есть").has_workspace());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn chats_inherit_session_workspace() {
        let paths = temp_paths("inherit");
        let mut store = SessionStore::load(&paths);
        let session = Session::new("С проектом", paths.root.to_string_lossy());
        let session_id = session.id.clone();
        store.upsert(session);

        let mut chat = Chat::new("В сессии");
        chat.session_id = session_id.clone();
        crate::storage::save_chat(&paths, &chat).expect("чат");

        // Чат получает корни сессии автоматически — общего поля у чата нет.
        let session = store.get(&session_id).expect("сессия");
        let roots = session.roots(&paths);
        assert!(roots.has_workspace());
        assert_eq!(
            roots.workspace.as_deref(),
            Some(paths.root.as_path()),
            "workspace чата = workspace сессии"
        );
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn orphan_chats_migrate_to_default_session() {
        let paths = temp_paths("migrate");
        // Чат, созданный «старой версией»: без session_id.
        let chat = Chat::new("Старый чат");
        assert!(chat.session_id.is_empty());
        crate::storage::save_chat(&paths, &chat).expect("чат");

        let store = SessionStore::load(&paths);
        let migrated = store.migrate_orphan_chats(&paths);
        assert_eq!(migrated, 1, "старый чат привязан к дефолтной сессии");

        let index = scan_index(&paths);
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].session_id, store.default_session_id());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn migration_is_idempotent() {
        let paths = temp_paths("idem");
        let chat = Chat::new("Старый");
        crate::storage::save_chat(&paths, &chat).expect("чат");

        let store = SessionStore::load(&paths);
        assert_eq!(store.migrate_orphan_chats(&paths), 1);
        assert_eq!(store.migrate_orphan_chats(&paths), 0, "второй раз нечего мигрировать");
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn tree_groups_chats_by_session() {
        let paths = temp_paths("tree");
        let mut store = SessionStore::load(&paths);
        let base = store.default_session_id();
        let second = Session::new("Вторая", "");
        let second_id = second.id.clone();
        store.upsert(second);

        for (title, session) in [
            ("A", base.clone()),
            ("B", base.clone()),
            ("C", second_id.clone()),
        ] {
            let mut chat = Chat::new(title);
            chat.session_id = session;
            crate::storage::save_chat(&paths, &chat).expect("чат");
        }

        let index = scan_index(&paths);
        let tree = build_tree(&store, &index);
        assert_eq!(tree.len(), 2);

        let base_node = tree
            .iter()
            .find(|n| n.session.id == base)
            .expect("дефолтная сессия");
        assert_eq!(base_node.chats.len(), 2);

        let second_node = tree
            .iter()
            .find(|n| n.session.id == second_id)
            .expect("вторая сессия");
        assert_eq!(second_node.chats.len(), 1);
        assert_eq!(second_node.chats[0].title, "C");

        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn tree_puts_orphans_into_default_session() {
        let paths = temp_paths("tree-orphan");
        let store = SessionStore::load(&paths);
        let chat = Chat::new("Сирота");
        crate::storage::save_chat(&paths, &chat).expect("чат");

        let index = scan_index(&paths);
        let tree = build_tree(&store, &index);
        assert_eq!(tree.len(), 1);
        assert_eq!(
            tree[0].chats.len(),
            1,
            "чат без сессии виден в дефолтной"
        );
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn remove_session_keeps_other_sessions() {
        let paths = temp_paths("remove");
        let mut store = SessionStore::load(&paths);
        let extra = Session::new("Временная", "");
        let id = extra.id.clone();
        store.upsert(extra);
        assert_eq!(store.sessions.len(), 2);
        assert!(store.remove(&id));
        assert_eq!(store.sessions.len(), 1);
        assert!(!store.remove(&id));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn expanded_state_persists() {
        let paths = temp_paths("expanded");
        let mut store = SessionStore::load(&paths);
        let id = store.default_session_id();
        if let Some(session) = store.get_mut(&id) {
            session.expanded = false;
        }
        store.save().expect("сохранение");

        let reloaded = SessionStore::load(&paths);
        assert!(!reloaded.get(&id).expect("есть").expanded);
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn broken_toml_falls_back_to_default() {
        let paths = temp_paths("broken");
        std::fs::write(paths.data_dir().join("sessions.toml"), "не toml [[[").ok();
        let store = SessionStore::load(&paths);
        assert_eq!(store.sessions.len(), 1, "создана дефолтная сессия");
        let _ = std::fs::remove_dir_all(&paths.root);
    }
}
