//! Состояние задачи агента: декомпозиция, план этапов, анализ выполнимости.
//!
//! Состояние персистентно и привязано к чату (основной агент) либо к субагенту
//! (`owner`). Оно не сжимается вместе с историей сообщений: при автосжатии
//! в контекст попадает компактная сводка [`TaskState::summary`], а полная
//! структура остаётся на диске в `data/task_states.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::storage::{now_unix, Paths};

/// Сколько символов занимает компактная сводка в контексте модели.
pub const SUMMARY_MAX_CHARS: usize = 1400;

/// Статус подзадачи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubtaskStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Blocked,
    Skipped,
}

impl SubtaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "ожидает",
            Self::Running => "в работе",
            Self::Done => "готово",
            Self::Failed => "ошибка",
            Self::Blocked => "блокер",
            Self::Skipped => "пропущено",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::Running => "◐",
            Self::Done => "●",
            Self::Failed => "✕",
            Self::Blocked => "!",
            Self::Skipped => "–",
        }
    }
}

/// Атомарная подзадача из этапа A.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Subtask {
    pub id: String,
    /// Что нужно сделать.
    pub goal: String,
    /// Ожидаемый результат.
    #[serde(default)]
    pub expected: String,
    /// Критерий готовности.
    #[serde(default)]
    pub done_criteria: String,
    /// Какие инструменты нужны для этой подзадачи.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default)]
    pub status: SubtaskStatus,
}

/// Снимок доступных инструментов на момент анализа (этап B).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolSnapshot {
    pub taken_at: i64,
    /// Кто снимал снимок: `main` или имя/id субагента.
    #[serde(default)]
    pub agent: String,
    /// Собственные инструменты агента.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Инструменты, доступные через подключённых субагентов.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<AgentTools>,
}

/// Инструменты конкретного субагента.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentTools {
    pub agent: String,
    pub tools: Vec<String>,
}

/// Чего не хватает для подзадачи (этап C).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MissingTool {
    #[serde(default)]
    pub subtask_id: String,
    pub subtask: String,
    pub tool: String,
}

/// Результат анализа выполнимости.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Feasibility {
    #[serde(default)]
    pub checked_at: i64,
    /// `true` — инструментов хватает.
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<MissingTool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Статус этапа плана.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl StageStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "ожидает",
            Self::Running => "идёт",
            Self::Done => "выполнен",
            Self::Failed => "сбой",
            Self::Skipped => "пропущен",
        }
    }
}

/// Этап плана (этап D).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Stage {
    pub id: String,
    pub title: String,
    /// Инструменты этапа.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Субагенты этапа.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Что приходит на вход.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input: String,
    /// Что должно получиться.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default)]
    pub status: StageStatus,
    /// Краткая сводка результата этапа.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub result: String,
}

/// Открытый вопрос или блокер.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Blocker {
    #[serde(default)]
    pub at: i64,
    /// Этап, на котором возникло.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_id: String,
    pub reason: String,
}

/// Общий статус задачи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Этапы A–C: декомпозиция, инвентаризация, анализ.
    #[default]
    Planning,
    /// План готов, ждём подтверждения пользователя.
    AwaitingApproval,
    /// Все инструменты на месте, можно исполнять.
    Ready,
    /// Этап E: исполнение.
    Running,
    /// Остановка: не хватает инструментов (этап C).
    Blocked,
    Done,
    Failed,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Planning => "планирование",
            Self::AwaitingApproval => "ждёт подтверждения",
            Self::Ready => "готово к исполнению",
            Self::Running => "исполняется",
            Self::Blocked => "остановлено: не хватает инструментов",
            Self::Done => "завершено",
            Self::Failed => "сбой",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Planning | Self::AwaitingApproval | Self::Ready | Self::Running
        )
    }
}

/// Состояние задачи агента.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskState {
    pub id: String,
    /// Исходная формулировка задачи.
    pub task: String,
    /// Чат, к которому привязано состояние (для субагента может быть пустым).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// `main` или id/имя субагента.
    #[serde(default = "default_owner")]
    pub owner: String,
    /// Сжатая форма пайплайна (для субагентов и сверхмалых моделей).
    #[serde(default)]
    pub simplified: bool,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<Subtask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory: Option<ToolSnapshot>,
    #[serde(default)]
    pub feasibility: Feasibility,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
    /// Текущий этап (id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_stage: Option<String>,
    /// Отклонения от плана и причины.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deviations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<Blocker>,
    /// Откуда перенесена задача (чат-источник).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transferred_from: Option<String>,
    /// Итоговая сводка этапа F.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub conclusion: String,
}

fn default_owner() -> String {
    "main".to_string()
}

impl TaskState {
    /// Новая задача в статусе планирования.
    pub fn new(task: impl Into<String>, chat_id: impl Into<String>) -> Self {
        let now = now_unix();
        Self {
            id: format!("task-{}", crate::storage::new_id(now)),
            task: task.into(),
            chat_id: chat_id.into(),
            session_id: String::new(),
            owner: default_owner(),
            simplified: false,
            created: now,
            updated: now,
            status: TaskStatus::Planning,
            subtasks: Vec::new(),
            inventory: None,
            feasibility: Feasibility::default(),
            stages: Vec::new(),
            current_stage: None,
            deviations: Vec::new(),
            blockers: Vec::new(),
            transferred_from: None,
            conclusion: String::new(),
        }
    }

    pub fn touch(&mut self) {
        self.updated = now_unix();
    }

    /// Ключ хранения: чат для основного агента, владелец для субагента.
    pub fn key(&self) -> String {
        if self.chat_id.trim().is_empty() {
            format!("owner:{}", self.owner)
        } else {
            format!("chat:{}", self.chat_id)
        }
    }

    /// Готово ли планирование (есть подзадачи и план).
    pub fn is_planned(&self) -> bool {
        !self.subtasks.is_empty() && !self.stages.is_empty()
    }

    /// Индекс этапа по id.
    pub fn stage_index(&self, id: &str) -> Option<usize> {
        self.stages.iter().position(|stage| stage.id == id)
    }

    /// Этап в работе (по `current_stage`).
    pub fn current(&self) -> Option<&Stage> {
        let id = self.current_stage.as_deref()?;
        self.stages.iter().find(|stage| stage.id == id)
    }

    /// Первый невыполненный этап.
    pub fn next_pending(&self) -> Option<&Stage> {
        self.stages
            .iter()
            .find(|stage| matches!(stage.status, StageStatus::Pending))
    }

    /// Сколько этапов выполнено.
    pub fn done_stages(&self) -> usize {
        self.stages
            .iter()
            .filter(|stage| matches!(stage.status, StageStatus::Done))
            .count()
    }

    /// Прогресс «сделано / всего».
    pub fn progress(&self) -> (usize, usize) {
        (self.done_stages(), self.stages.len())
    }

    /// Записать результат этапа и продвинуть задачу.
    pub fn complete_stage(&mut self, id: &str, result: impl Into<String>, ok: bool) {
        if let Some(stage) = self.stages.iter_mut().find(|stage| stage.id == id) {
            stage.status = if ok {
                StageStatus::Done
            } else {
                StageStatus::Failed
            };
            stage.result = crate::context::truncate_chars(result.into().trim(), 400);
        }
        if ok {
            self.current_stage = None;
            if self.next_pending().is_none() {
                self.status = TaskStatus::Done;
            }
        } else {
            self.status = TaskStatus::Running;
        }
        self.touch();
    }

    /// Добавить блокер (открытый вопрос).
    pub fn add_blocker(&mut self, reason: impl Into<String>) {
        let stage_id = self.current_stage.clone().unwrap_or_default();
        self.blockers.push(Blocker {
            at: now_unix(),
            stage_id,
            reason: reason.into(),
        });
        self.touch();
    }

    /// Зафиксировать отклонение от плана с причиной.
    pub fn note_deviation(&mut self, reason: impl Into<String>) {
        self.deviations
            .push(crate::context::truncate_chars(reason.into().trim(), 300));
        self.touch();
    }

    /// Компактная сводка для контекста модели (не вся история, а состояние).
    pub fn summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Задача: {}\n", one_line(&self.task, 240)));
        out.push_str(&format!(
            "Статус: {} ({} из {} этапов)\n",
            self.status.label(),
            self.done_stages(),
            self.stages.len()
        ));

        if let Some(stage) = self.current() {
            out.push_str(&format!("Текущий этап: {}\n", one_line(&stage.title, 120)));
        } else if let Some(next) = self.next_pending() {
            out.push_str(&format!("Следующий этап: {}\n", one_line(&next.title, 120)));
        }

        let done: Vec<&Stage> = self
            .stages
            .iter()
            .filter(|stage| matches!(stage.status, StageStatus::Done))
            .collect();
        if !done.is_empty() {
            out.push_str("Уже сделано:\n");
            for stage in done.iter().take(6) {
                let result = if stage.result.trim().is_empty() {
                    String::new()
                } else {
                    format!(" — {}", one_line(&stage.result, 120))
                };
                out.push_str(&format!("- {}{}\n", one_line(&stage.title, 90), result));
            }
        }

        let pending: Vec<&Stage> = self
            .stages
            .iter()
            .filter(|stage| matches!(stage.status, StageStatus::Pending))
            .collect();
        if !pending.is_empty() {
            out.push_str("Дальше по плану:\n");
            for stage in pending.iter().take(6) {
                let tools = if stage.tools.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", stage.tools.join(", "))
                };
                out.push_str(&format!("- {}{}\n", one_line(&stage.title, 90), tools));
            }
        }

        if !self.blockers.is_empty() {
            out.push_str("Блокеры:\n");
            for blocker in self.blockers.iter().take(4) {
                out.push_str(&format!("- {}\n", one_line(&blocker.reason, 160)));
            }
        }

        if self.status == TaskStatus::Blocked && !self.feasibility.ok {
            let missing: Vec<String> = self
                .feasibility
                .missing
                .iter()
                .map(|entry| format!("{} (подзадача «{}»)", entry.tool, one_line(&entry.subtask, 60)))
                .collect();
            if !missing.is_empty() {
                out.push_str(&format!("Не хватает инструментов: {}\n", missing.join("; ")));
            }
        }

        crate::context::truncate_chars(out.trim_end(), SUMMARY_MAX_CHARS)
    }

    /// Блок для системного промпта: компактное состояние + правило.
    pub fn context_block(&self) -> String {
        format!(
            "СОСТОЯНИЕ ЗАДАЧИ (обновляется по шагам, не пересказывай его целиком \
             пользователю, используй как рабочую память):\n{}",
            self.summary()
        )
    }

    /// Итог этапа F: сверка с критериями готовности.
    pub fn finish_summary(&self) -> String {
        let mut out = String::new();
        out.push_str("Завершение задачи (этап F)\n");
        let (done, total) = self.progress();
        out.push_str(&format!("Этапов выполнено: {done} из {total}\n\n"));
        if !self.subtasks.is_empty() {
            out.push_str("Критерии готовности:\n");
            for subtask in &self.subtasks {
                let mark = if matches!(subtask.status, SubtaskStatus::Done) {
                    "x"
                } else {
                    " "
                };
                out.push_str(&format!(
                    "- [{mark}] {}: {}\n",
                    one_line(&subtask.goal, 100),
                    one_line(&subtask.done_criteria, 120)
                ));
            }
        }
        let failed: Vec<&Stage> = self
            .stages
            .iter()
            .filter(|stage| {
                matches!(stage.status, StageStatus::Failed | StageStatus::Skipped)
            })
            .collect();
        if failed.is_empty() {
            out.push_str("\nНе сделано: нет — план выполнен.\n");
        } else {
            out.push_str("\nНе сделано:\n");
            for stage in failed {
                out.push_str(&format!(
                    "- {}: {}\n",
                    one_line(&stage.title, 90),
                    if stage.result.trim().is_empty() {
                        "причина не указана"
                    } else {
                        stage.result.as_str()
                    }
                ));
            }
        }
        if !self.deviations.is_empty() {
            out.push_str("\nОтклонения от плана:\n");
            for deviation in self.deviations.iter().take(6) {
                out.push_str(&format!("- {deviation}\n"));
            }
        }
        crate::context::truncate_chars(&out, SUMMARY_MAX_CHARS)
    }
}

/// Хранилище состояний задач: `data/task_states.json`.
#[derive(Debug, Clone, Default)]
pub struct TaskStateStore {
    pub entries: Vec<TaskState>,
    pub path: PathBuf,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct TaskStateFile {
    #[serde(default)]
    tasks: Vec<TaskState>,
}

impl TaskStateStore {
    /// Читает файл; битый JSON не роняет приложение.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.data_dir().join("task_states.json");
        let mut entries = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<TaskStateFile>(&text) {
                Ok(file) => file.tasks,
                Err(err) => {
                    eprintln!(
                        "Solo: не удалось разобрать {}: {err}. Состояния задач сброшены.",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        // Чиним пустые ключи: иначе запись невозможно найти.
        for (idx, entry) in entries.iter_mut().enumerate() {
            if entry.id.trim().is_empty() {
                entry.id = format!("task-fix-{idx}");
            }
            if entry.owner.trim().is_empty() {
                entry.owner = default_owner();
            }
        }
        Self { entries, path }
    }

    /// Атомарная запись: временный файл + переименование.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = TaskStateFile {
            tasks: self.entries.clone(),
        };
        let text = serde_json::to_string_pretty(&file)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Состояние задачи по чату.
    pub fn for_chat(&self, chat_id: &str) -> Option<&TaskState> {
        let key = format!("chat:{chat_id}");
        self.entries.iter().find(|entry| entry.key() == key)
    }

    /// Состояние субагента без привязки к чату.
    ///
    /// Нужно вызывающей стороне, когда в руках только имя/id субагента:
    /// UI делегирования и `solo plan` смотрят состояние по владельцу.
    #[allow(dead_code)]
    pub fn for_owner(&self, owner: &str) -> Option<&TaskState> {
        let key = format!("owner:{owner}");
        self.entries.iter().find(|entry| entry.key() == key)
    }

    /// Вставка: одна запись на ключ (чат или владелец).
    pub fn upsert(&mut self, state: TaskState) {
        let key = state.key();
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.key() == key) {
            let transferred = existing.transferred_from.clone();
            let created = existing.created;
            *existing = state;
            existing.created = if created > 0 { created } else { existing.created };
            if existing.transferred_from.is_none() {
                existing.transferred_from = transferred;
            }
        } else {
            self.entries.push(state);
        }
    }

    /// Сохранить состояние (ошибка записи не прерывает работу агента).
    pub fn persist(&mut self, state: TaskState) {
        self.upsert(state);
        if let Err(err) = self.save() {
            eprintln!(
                "Solo: не удалось сохранить {}: {err}",
                self.path.display()
            );
        }
    }

    pub fn remove(&mut self, chat_id: &str) -> bool {
        let key = format!("chat:{chat_id}");
        let before = self.entries.len();
        self.entries.retain(|entry| entry.key() != key);
        self.entries.len() != before
    }

    /// Перенос состояния между чатами одной сессии.
    ///
    /// Возвращает копию с сохранённой пометкой источника; если в чате-источнике
    /// состояния нет — `None` (переносить нечего).
    pub fn transfer_to(
        &mut self,
        source_chat: &str,
        target_chat: &str,
        source_title: &str,
    ) -> Option<TaskState> {
        let mut copy = self.for_chat(source_chat)?.clone();
        copy.id = format!("task-{}", crate::storage::new_id(now_unix()));
        copy.chat_id = target_chat.to_string();
        copy.transferred_from = Some(format!("чат «{source_title}», задача {}", copy.task.trim()));
        copy.updated = now_unix();
        // Прогресс переносим, но исполнение начнём с текущего этапа.
        if copy.status == TaskStatus::Done {
            copy.status = TaskStatus::Ready;
        }
        self.persist(copy.clone());
        Some(copy)
    }

    /// Копия состояния для передачи субагенту: своя подзадача + критерий + тулзы.
    pub fn part_for_subagent(state: &TaskState, agent: &str, task: &str) -> TaskState {
        let mut part = TaskState::new(task, "");
        part.owner = agent.to_string();
        part.session_id = state.session_id.clone();
        part.simplified = true;
        part.status = TaskStatus::Running;
        // Свою подзадачу ищем по совпадению текста, иначе отдаём всю декомпозицию.
        let needle = task.to_lowercase();
        let matching: Vec<Subtask> = state
            .subtasks
            .iter()
            .filter(|subtask| {
                let haystack = format!("{} {}", subtask.goal, subtask.expected).to_lowercase();
                needle.contains(&subtask.goal.to_lowercase())
                    || haystack.contains(&needle.chars().take(40).collect::<String>())
            })
            .cloned()
            .collect();
        part.subtasks = if matching.is_empty() {
            state.subtasks.clone()
        } else {
            matching
        };
        part.inventory = state.inventory.clone();
        part.feasibility = state.feasibility.clone();
        part.transferred_from = Some(format!("задача {}", state.task.trim()));
        part
    }
}

/// Схлопывает пробелы и переводы строк.
pub fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::context::truncate_chars(&flat, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Paths;

    fn temp_paths(tag: &str) -> Paths {
        let unique = format!(
            "solo-taskstate-{tag}-{}-{}",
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

    fn sample_state(chat: &str) -> TaskState {
        let mut state = TaskState::new("Собрать проект и прогнать тесты", chat);
        state.subtasks = vec![
            Subtask {
                id: "s1".into(),
                goal: "прочитать структуру".into(),
                expected: "дерево".into(),
                done_criteria: "tree выполнен".into(),
                tools: vec!["tree".into()],
                status: SubtaskStatus::Pending,
            },
            Subtask {
                id: "s2".into(),
                goal: "прогнать тесты".into(),
                expected: "зелёный прогон".into(),
                done_criteria: "cargo test ок".into(),
                tools: vec!["terminal".into()],
                status: SubtaskStatus::Pending,
            },
        ];
        state.stages = vec![
            Stage {
                id: "st1".into(),
                title: "Осмотреть проект".into(),
                tools: vec!["tree".into()],
                ..Default::default()
            },
            Stage {
                id: "st2".into(),
                title: "Прогнать тесты".into(),
                tools: vec!["terminal".into()],
                ..Default::default()
            },
        ];
        state.status = TaskStatus::Running;
        state
    }

    #[test]
    fn store_roundtrip_and_incremental_update() {
        let paths = temp_paths("roundtrip");
        let mut store = TaskStateStore::load(&paths);
        assert!(store.entries.is_empty());

        let mut state = sample_state("chat-1");
        store.persist(state.clone());
        store.save().expect("состояние записано");

        let mut reloaded = TaskStateStore::load(&paths);
        let loaded = reloaded.for_chat("chat-1").expect("найдено по чату");
        assert_eq!(loaded.subtasks.len(), 2);
        assert_eq!(loaded.stages.len(), 2);

        // Инкрементальное обновление: результат этапа дописывается сразу.
        state.complete_stage("st1", "дерево собрано", true);
        reloaded.persist(state);
        let after = TaskStateStore::load(&paths);
        let loaded = after.for_chat("chat-1").expect("найдено");
        assert_eq!(loaded.done_stages(), 1);
        assert_eq!(loaded.stages[0].status, StageStatus::Done);
        assert!(loaded.stages[0].result.contains("дерево"));
        assert_eq!(loaded.progress(), (1, 2));

        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn summary_is_compact_and_informative() {
        let mut state = sample_state("chat-2");
        state.complete_stage("st1", "вижу src/ и Cargo.toml", true);
        state.current_stage = Some("st2".into());
        state.add_blocker("нет доступа к сети");
        state.note_deviation("terminal недоступен, взял list_files");

        let summary = state.summary();
        assert!(summary.chars().count() <= SUMMARY_MAX_CHARS);
        assert!(summary.contains("Задача:"));
        assert!(summary.contains("Текущий этап: Прогнать тесты"));
        assert!(summary.contains("Уже сделано"));
        assert!(summary.contains("Блокеры"));
        assert!(summary.contains("нет доступа к сети"));
        assert!(summary.contains("Дальше по плану") || summary.contains("Прогнать тесты"));
    }

    #[test]
    fn context_block_wraps_summary() {
        let state = sample_state("chat-3");
        let block = state.context_block();
        assert!(block.starts_with("СОСТОЯНИЕ ЗАДАЧИ"));
        assert!(block.contains("Собрать проект"));
    }

    #[test]
    fn transfer_between_chats_keeps_structure_and_marks_source() {
        let paths = temp_paths("transfer");
        let mut store = TaskStateStore::load(&paths);
        let mut source = sample_state("chat-src");
        source.complete_stage("st1", "дерево", true);
        store.persist(source);

        let moved = store
            .transfer_to("chat-src", "chat-dst", "Первый чат")
            .expect("состояние перенесено");
        assert_eq!(moved.chat_id, "chat-dst");
        assert_eq!(moved.subtasks.len(), 2);
        assert_eq!(moved.done_stages(), 1);
        let mark = moved.transferred_from.clone().unwrap_or_default();
        assert!(mark.contains("Первый чат"), "пометка источника: {mark}");

        let reloaded = TaskStateStore::load(&paths);
        assert!(reloaded.for_chat("chat-dst").is_some());
        // Источник не тронут.
        assert!(reloaded.for_chat("chat-src").is_some());

        // Перенос из чата без состояния — ничего не делаем.
        let mut store = reloaded;
        assert!(store.transfer_to("нет-такого", "chat-x", "x").is_none());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn subagent_part_is_simplified_and_keeps_criteria() {
        let state = sample_state("chat-4");
        let part = TaskStateStore::part_for_subagent(&state, "sub-1", "прочитать структуру проекта");
        assert_eq!(part.owner, "sub-1");
        assert!(part.simplified);
        assert!(part.chat_id.is_empty());
        assert!(!part.subtasks.is_empty());
        assert!(part.transferred_from.is_some());
    }

    #[test]
    fn broken_file_loads_empty() {
        let paths = temp_paths("broken");
        std::fs::write(paths.data_dir().join("task_states.json"), "{это не json").ok();
        let store = TaskStateStore::load(&paths);
        assert!(store.entries.is_empty());
        let _ = std::fs::remove_dir_all(&paths.root);
    }
}
