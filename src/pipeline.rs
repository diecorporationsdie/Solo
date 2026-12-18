//! Обязательный цикл работы агента: этапы A–F.
//!
//! * **A. Декомпозиция** — задача дробится на подзадачи с критериями готовности.
//! * **B. Инвентаризация** — снимок доступных инструментов (свои + субагентские).
//! * **C. Анализ выполнимости** — если инструментов не хватает, работа
//!   останавливается и пользователь получает точный список нехватки.
//! * **D. Планирование** — упорядоченный план этапов с инструментами.
//! * **E. Исполнение** — статусы этапов и результаты фиксируются по шагам.
//! * **F. Завершение** — сверка с критериями и итоговая сводка.
//!
//! Модуль не говорит с моделью напрямую: он собирает промпты, разбирает
//! ответы модели и ведёт [`TaskState`]. Вызовы модели делает вызывающая
//! сторона (GUI/CLI/субагент), поэтому пайплайн тестируется без сети.

use crate::taskstate::{
    Feasibility, MissingTool, Stage, StageStatus, Subtask, SubtaskStatus, TaskState, TaskStatus,
    ToolSnapshot,
};

/// Идентификатор этапа пайплайна — для UI и логов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    A,
    B,
    C,
    D,
    E,
    F,
}

impl Phase {
    pub fn letter(self) -> char {
        match self {
            Self::A => 'A',
            Self::B => 'B',
            Self::C => 'C',
            Self::D => 'D',
            Self::E => 'E',
            Self::F => 'F',
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::A => "декомпозиция",
            Self::B => "инвентаризация инструментов",
            Self::C => "анализ выполнимости",
            Self::D => "планирование этапов",
            Self::E => "исполнение",
            Self::F => "завершение",
        }
    }

    pub fn label(self) -> String {
        format!("{}. {}", self.letter(), self.title())
    }
}

/// Какой шаг делать дальше по состоянию задачи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextStep {
    /// Нужна декомпозиция (этап A).
    Decompose,
    /// Нужен снимок инструментов (этап B).
    Inventory,
    /// Нужен анализ выполнимости (этап C).
    Feasibility,
    /// Нужен план этапов (этап D).
    Plan,
    /// Показать план пользователю и ждать подтверждения.
    AwaitApproval,
    /// Исполнять этап с этим id (этап E).
    Execute(String),
    /// Собрать итог (этап F).
    Finish,
    /// Требуется вмешательство: не хватает инструментов или есть блокер.
    Blocked,
    /// Задача закрыта.
    Done,
}

impl NextStep {
    pub fn phase(&self) -> Phase {
        match self {
            Self::Decompose => Phase::A,
            Self::Inventory => Phase::B,
            Self::Feasibility => Phase::C,
            Self::Plan | Self::AwaitApproval => Phase::D,
            Self::Execute(_) => Phase::E,
            Self::Finish | Self::Done => Phase::F,
            Self::Blocked => Phase::C,
        }
    }
}

/// Состояние инструментов, доступных агенту.
#[derive(Debug, Clone, Default)]
pub struct ToolAvailability {
    /// Собственные инструменты агента.
    pub own: Vec<String>,
    /// Субагенты и их инструменты (если подключены).
    pub subagents: Vec<(String, Vec<String>)>,
}

impl ToolAvailability {
    pub fn new(own: Vec<String>) -> Self {
        Self {
            own,
            subagents: Vec::new(),
        }
    }

    pub fn with_subagents(mut self, subagents: Vec<(String, Vec<String>)>) -> Self {
        self.subagents = subagents;
        self
    }

    /// Полный список доступных имён (свои + субагентские).
    pub fn all(&self) -> Vec<String> {
        let mut out = self.own.clone();
        for (_, tools) in &self.subagents {
            for tool in tools {
                if !out.contains(tool) {
                    out.push(tool.clone());
                }
            }
        }
        out
    }

    /// Есть ли инструмент (без учёта регистра; `delegate_to_agent` доступен
    /// всегда, когда подключён хотя бы один субагент).
    pub fn has(&self, tool: &str) -> bool {
        let needle = tool.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        if needle == crate::subagents::DELEGATE_TOOL.to_lowercase() && !self.subagents.is_empty() {
            return true;
        }
        self.all()
            .iter()
            .any(|have| have.trim().to_lowercase() == needle)
    }

    /// Снимок для состояния задачи (этап B).
    pub fn snapshot(&self, agent: &str) -> ToolSnapshot {
        ToolSnapshot {
            taken_at: crate::storage::now_unix(),
            agent: agent.to_string(),
            tools: self.own.clone(),
            subagents: self
                .subagents
                .iter()
                .map(|(name, tools)| crate::taskstate::AgentTools {
                    agent: name.clone(),
                    tools: tools.clone(),
                })
                .collect(),
        }
    }
}

/// Разобранный ответ модели на этапе A.
#[derive(Debug, Clone, Default)]
pub struct Decomposition {
    pub subtasks: Vec<Subtask>,
}

/// Разобранный план этапа D.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub stages: Vec<Stage>,
}

/// Начинает задачу: создаёт состояние в статусе планирования.
pub fn start_task(task: &str, chat_id: &str) -> TaskState {
    let mut state = TaskState::new(task.trim(), chat_id);
    state.status = TaskStatus::Planning;
    state
}

/// Что делать дальше — единая точка принятия решения по состоянию.
pub fn next_step(state: &TaskState, show_plan_before_run: bool) -> NextStep {
    match state.status {
        // Завершённая задача, у которой ещё нет итога, требует этапа F.
        TaskStatus::Done => {
            return if state.conclusion.trim().is_empty() {
                NextStep::Finish
            } else {
                NextStep::Done
            }
        }
        TaskStatus::Blocked | TaskStatus::Failed => return NextStep::Blocked,
        _ => {}
    }
    if state.subtasks.is_empty() {
        return NextStep::Decompose;
    }
    if state.inventory.is_none() {
        return NextStep::Inventory;
    }
    if state.feasibility.checked_at == 0 {
        return NextStep::Feasibility;
    }
    if !state.feasibility.ok {
        return NextStep::Blocked;
    }
    if state.stages.is_empty() {
        return NextStep::Plan;
    }
    if show_plan_before_run && state.status == TaskStatus::Ready {
        return NextStep::AwaitApproval;
    }
    if let Some(stage) = state
        .stages
        .iter()
        .find(|stage| matches!(stage.status, StageStatus::Running))
    {
        return NextStep::Execute(stage.id.clone());
    }
    if let Some(stage) = state
        .stages
        .iter()
        .find(|stage| matches!(stage.status, StageStatus::Pending))
    {
        return NextStep::Execute(stage.id.clone());
    }
    NextStep::Finish
}

/// Этап A: промпт для декомпозиции.
pub fn decompose_prompt(state: &TaskState, simplified: bool) -> String {
    let limit = if simplified { 3 } else { 8 };
    format!(
        "Задача:\n{}\n\n\
         Разбей задачу на атомарные подзадачи (не больше {limit}). Для каждой укажи:\n\
         1) цель одной строкой;\n\
         2) ожидаемый результат;\n\
         3) критерий готовности (как проверить, что сделано);\n\
         4) нужные инструменты (имена из списка доступных, если они уже известны).\n\n\
         Ответ строго в виде строк, по одной на подзадачу:\n\
         ПОДЗАДАЧА: <цель> | <ожидаемый результат> | <критерий готовности> | \
         <инструменты через запятую>\n\n\
         Ничего кроме этих строк не выводи.",
        state.task.trim()
    )
}

/// Разбирает ответ модели на этапе A.
///
/// Терпим к разметке: принимаем `ПОДЗАДАЧА:`, `- ` и нумерованный список,
/// разделители — `|`. Если модель не дала ни одной строки, подзадача одна и
/// равна исходной задаче: агент не остаётся без плана.
pub fn parse_decomposition(text: &str, fallback_task: &str) -> Decomposition {
    let mut subtasks: Vec<Subtask> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let payload = if let Some(pos) = lower.find("подзадача:") {
            trimmed[pos + "подзадача:".len()..].trim()
        } else if trimmed.starts_with('-') || trimmed.starts_with('*') {
            trimmed[1..].trim()
        } else {
            // Нумерованный список «1) …» или «1. …».
            let digits: String = trimmed
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            if digits.is_empty() {
                continue;
            }
            let rest = trimmed[digits.len()..].trim_start();
            match rest.strip_prefix(')').or_else(|| rest.strip_prefix('.')) {
                Some(after) => after.trim(),
                None => continue,
            }
        };
        if payload.is_empty() {
            continue;
        }
        let parts: Vec<&str> = payload.split('|').map(|part| part.trim()).collect();
        let goal = parts.first().copied().unwrap_or("").trim();
        if goal.is_empty() {
            continue;
        }
        let expected = parts.get(1).copied().unwrap_or("").to_string();
        let done_criteria = parts.get(2).copied().unwrap_or("").to_string();
        let tools = parts
            .get(3)
            .map(|raw| {
                raw.split([',', ';'])
                    .map(|tool| tool.trim().to_string())
                    .filter(|tool| !tool.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let id = format!("s{}", subtasks.len() + 1);
        subtasks.push(Subtask {
            id,
            goal: crate::context::truncate_chars(goal, 300),
            expected: crate::context::truncate_chars(&expected, 300),
            done_criteria: crate::context::truncate_chars(&done_criteria, 300),
            tools,
            status: SubtaskStatus::Pending,
        });
    }
    if subtasks.is_empty() {
        subtasks.push(Subtask {
            id: "s1".to_string(),
            goal: crate::context::truncate_chars(fallback_task.trim(), 300),
            expected: "результат по задаче".to_string(),
            done_criteria: "ответ модели содержит результат задачи".to_string(),
            tools: Vec::new(),
            status: SubtaskStatus::Pending,
        });
    }
    Decomposition { subtasks }
}

/// Этап A: сохранить декомпозицию в состоянии.
pub fn apply_decomposition(state: &mut TaskState, decomposition: Decomposition) {
    state.subtasks = decomposition.subtasks;
    state.status = TaskStatus::Planning;
    state.touch();
}

/// Этап B: снимок инструментов.
pub fn apply_inventory(state: &mut TaskState, availability: &ToolAvailability, agent: &str) {
    state.inventory = Some(availability.snapshot(agent));
    state.touch();
}

/// Этап C: анализ выполнимости.
///
/// Подзадача без явно указанных инструментов считается выполнимой: модель не
/// обязана угадывать имена, а решение «не хватает» должно быть доказанным.
pub fn analyze_feasibility(state: &TaskState, availability: &ToolAvailability) -> Feasibility {
    let mut missing: Vec<MissingTool> = Vec::new();
    for subtask in &state.subtasks {
        for tool in &subtask.tools {
            if !availability.has(tool) && !missing.iter().any(|item| item.tool == *tool) {
                missing.push(MissingTool {
                    subtask_id: subtask.id.clone(),
                    subtask: crate::taskstate::one_line(&subtask.goal, 120),
                    tool: tool.trim().to_string(),
                });
            }
        }
    }
    let ok = missing.is_empty();
    Feasibility {
        checked_at: crate::storage::now_unix(),
        ok,
        missing,
        note: if ok {
            "инструментов достаточно".to_string()
        } else {
            "не хватает инструментов — работа остановлена".to_string()
        },
    }
}

/// Этап C: применить анализ. При нехватке задача переводится в `Blocked`.
///
/// Возвращает сообщение пользователю; при `ok` оно пустое.
pub fn apply_feasibility(
    state: &mut TaskState,
    availability: &ToolAvailability,
) -> Option<String> {
    let feasibility = analyze_feasibility(state, availability);
    let ok = feasibility.ok;
    state.feasibility = feasibility;
    if ok {
        state.status = TaskStatus::Planning;
        state.touch();
        None
    } else {
        state.status = TaskStatus::Blocked;
        let message = blocked_message(state, availability);
        state.add_blocker(message.clone());
        state.touch();
        Some(message)
    }
}

/// Текст сообщения об остановке на этапе C (что не хватает и для чего).
pub fn blocked_message(state: &TaskState, availability: &ToolAvailability) -> String {
    let mut out = String::new();
    out.push_str("Остановка на этапе C: не хватает инструментов.\n");
    for entry in &state.feasibility.missing {
        out.push_str(&format!(
            "- подзадача «{}»: нужен `{}`\n",
            entry.subtask, entry.tool
        ));
    }
    let have = availability.all();
    out.push_str(if have.is_empty() {
        "Сейчас доступных инструментов нет."
    } else {
        "Уже есть"
    });
    if !have.is_empty() {
        out.push_str(&format!(": {}.", have.join(", ")));
    } else {
        out.push('.');
    }
    out.push_str(
        "\nРабота не начата: обход отсутствующих инструментов запрещён. \
         Добавьте нужные инструменты или измените задачу.",
    );
    out
}

/// Этап D: промпт для плана этапов.
pub fn plan_prompt(state: &TaskState, availability: &ToolAvailability, simplified: bool) -> String {
    let tools = availability.all();
    let tools_line = if tools.is_empty() {
        "нет инструментов".to_string()
    } else {
        tools.join(", ")
    };
    let mut subtasks = String::new();
    for subtask in &state.subtasks {
        subtasks.push_str(&format!(
            "- {} (готово, когда: {})\n",
            crate::taskstate::one_line(&subtask.goal, 160),
            crate::taskstate::one_line(&subtask.done_criteria, 120)
        ));
    }
    let limit = if simplified { 3 } else { 6 };
    format!(
        "Задача:\n{}\n\nПодзадачи:\n{subtasks}\nДоступные инструменты: {tools_line}\n\n\
         Составь упорядоченный план этапов (не больше {limit}). Для каждого этапа укажи:\n\
         1) что делаем одной строкой;\n\
         2) инструменты (только из списка выше);\n\
         3) что передаётся на следующий этап.\n\n\
         Формат — по одной строке на этап:\n\
         ЭТАП: <название> | <инструменты через запятую> | <результат этапа>\n\n\
         Ничего кроме этих строк не выводи.",
        state.task.trim()
    )
}

/// Разбирает ответ модели на этапе D.
pub fn parse_plan(text: &str, fallback: &TaskState) -> Plan {
    let mut stages: Vec<Stage> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let payload = if let Some(pos) = lower.find("этап:") {
            trimmed[pos + "этап:".len()..].trim()
        } else if trimmed.starts_with('-') || trimmed.starts_with('*') {
            trimmed[1..].trim()
        } else {
            continue;
        };
        if payload.is_empty() {
            continue;
        }
        let parts: Vec<&str> = payload.split('|').map(|part| part.trim()).collect();
        let title = parts.first().copied().unwrap_or("").trim();
        if title.is_empty() {
            continue;
        }
        let tools = parts
            .get(1)
            .map(|raw| {
                raw.split([',', ';'])
                    .map(|tool| tool.trim().to_string())
                    .filter(|tool| !tool.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let output = parts.get(2).copied().unwrap_or("").trim().to_string();
        let input = stages
            .last()
            .map(|stage: &Stage| stage.output.clone())
            .unwrap_or_default();
        stages.push(Stage {
            id: format!("st{}", stages.len() + 1),
            title: crate::context::truncate_chars(title, 200),
            tools,
            agents: Vec::new(),
            input,
            output: crate::context::truncate_chars(&output, 300),
            status: StageStatus::Pending,
            result: String::new(),
        });
    }
    if stages.is_empty() {
        // План всегда хотя бы из одного этапа: иначе исполнение невозможно.
        for subtask in &fallback.subtasks {
            let input = stages
                .last()
                .map(|stage: &Stage| stage.output.clone())
                .unwrap_or_default();
            stages.push(Stage {
                id: format!("st{}", stages.len() + 1),
                title: crate::taskstate::one_line(&subtask.goal, 160),
                tools: subtask.tools.clone(),
                agents: Vec::new(),
                input,
                output: crate::taskstate::one_line(&subtask.expected, 200),
                status: StageStatus::Pending,
                result: String::new(),
            });
        }
    }
    if stages.is_empty() {
        stages.push(Stage {
            id: "st1".to_string(),
            title: crate::taskstate::one_line(&fallback.task, 160),
            tools: Vec::new(),
            agents: Vec::new(),
            input: String::new(),
            output: "результат задачи".to_string(),
            status: StageStatus::Pending,
            result: String::new(),
        });
    }
    Plan { stages }
}

/// Этап D: сохранить план.
pub fn apply_plan(state: &mut TaskState, plan: Plan, show_plan_before_run: bool) {
    state.stages = plan.stages;
    state.current_stage = None;
    state.status = if show_plan_before_run {
        TaskStatus::Ready
    } else {
        TaskStatus::Running
    };
    state.touch();
}

/// Этап E: начать этап.
pub fn begin_stage(state: &mut TaskState, stage_id: &str) -> bool {
    let Some(index) = state.stage_index(stage_id) else {
        return false;
    };
    let mut blocked = false;
    for (pos, stage) in state.stages.iter_mut().enumerate() {
        if pos != index {
            if matches!(stage.status, StageStatus::Running) {
                stage.status = StageStatus::Pending;
            }
            continue;
        }
        if matches!(stage.status, StageStatus::Done | StageStatus::Skipped) {
            blocked = true;
            continue;
        }
        stage.status = StageStatus::Running;
    }
    if blocked {
        return false;
    }
    state.current_stage = Some(stage_id.to_string());
    state.status = TaskStatus::Running;
    state.touch();
    true
}

/// Этап E: зафиксировать результат этапа.
pub fn complete_stage(state: &mut TaskState, stage_id: &str, result: impl Into<String>, ok: bool) {
    state.complete_stage(stage_id, result, ok);
}

/// Этап E: отклонение от плана — причина и корректировка.
///
/// Вместо «молча сделали по-другому»: этап помечается сбоем, причина уходит
/// в отклонения, план при необходимости дополняется новыми этапами.
pub fn deviate(
    state: &mut TaskState,
    stage_id: &str,
    reason: impl Into<String>,
    replacement: Option<Plan>,
) {
    let reason = reason.into();
    if let Some(stage) = state.stages.iter_mut().find(|stage| stage.id == stage_id) {
        stage.status = StageStatus::Failed;
        stage.result = crate::context::truncate_chars(reason.trim(), 300);
    }
    state.note_deviation(format!("этап {stage_id}: {reason}"));
    if let Some(plan) = replacement {
        // Дописываем новые этапы в конец, сохраняя уже сделанное.
        let existing = state.stages.len();
        for (idx, mut stage) in plan.stages.into_iter().enumerate() {
            stage.id = format!("st{}", existing + idx + 1);
            state.stages.push(stage);
        }
    }
    state.status = TaskStatus::Running;
    state.current_stage = None;
    state.touch();
}

/// Этап F: итоговая сводка.
pub fn finish(state: &mut TaskState) -> String {
    // Сверка подзадач с критериями: подзадачи закрываются по мере того,
    // сколько этапов плана выполнено (план строится по подзадачам по порядку).
    let (done, _total) = state.progress();
    for (idx, subtask) in state.subtasks.iter_mut().enumerate() {
        // Подзадачи закрываются по порядку: план строится по ним же.
        if matches!(subtask.status, SubtaskStatus::Pending) && idx < done {
            subtask.status = SubtaskStatus::Done;
        }
    }
    let summary = state.finish_summary();
    state.conclusion = summary.clone();
    state.status = if state
        .stages
        .iter()
        .any(|stage| matches!(stage.status, StageStatus::Failed))
    {
        TaskStatus::Failed
    } else {
        TaskStatus::Done
    };
    state.current_stage = None;
    state.touch();
    summary
}

/// Готов ли агент действовать: проверка перед любым действием.
///
/// Возвращает текст отказа, если пайплайн не пройден. Пустая строка — можно.
pub fn ready_to_act(state: &TaskState) -> String {
    if state.subtasks.is_empty() {
        return "Пайплайн не пройден: нет декомпозиции (этап A).".to_string();
    }
    if state.inventory.is_none() {
        return "Пайплайн не пройден: нет инвентаризации инструментов (этап B).".to_string();
    }
    if state.feasibility.checked_at == 0 {
        return "Пайплайн не пройден: нет анализа выполнимости (этап C).".to_string();
    }
    if !state.feasibility.ok {
        return "Этап C остановил работу: не хватает инструментов.".to_string();
    }
    if state.stages.is_empty() {
        return "Пайплайн не пройден: нет плана этапов (этап D).".to_string();
    }
    String::new()
}

/// Короткая строка для UI: где агент в пайплайне.
pub fn phase_line(state: &TaskState, show_plan_before_run: bool) -> String {
    let step = next_step(state, show_plan_before_run);
    match step {
        NextStep::Execute(id) => {
            let (done, total) = state.progress();
            let title = state
                .stages
                .iter()
                .find(|stage| stage.id == id)
                .map(|stage| stage.title.clone())
                .unwrap_or_default();
            format!("E. исполнение {}/{} · {}", done + 1, total, title)
        }
        NextStep::AwaitApproval => "D. план готов — ждёт подтверждения".to_string(),
        NextStep::Blocked => "C. остановлено: не хватает инструментов".to_string(),
        NextStep::Done => "F. задача завершена".to_string(),
        other => other.phase().label(),
    }
}

/// Состояние задачи для субагента: своя часть + правило эскалации.
pub fn subagent_brief(state: &TaskState) -> String {
    format!(
        "{}\n\nЕсли инструментов не хватает — не пытайся обойти ограничение: верни \
         строку «ЭСКАЛАЦИЯ:» с объяснением, чего не хватает и что уже пробовал.",
        state.context_block()
    )
}

/// Разбор запроса эскалации из ответа субагента.
pub fn parse_escalation(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if let Some(pos) = lower.find("эскалация:") {
            let reason = trimmed[pos + "эскалация:".len()..].trim();
            if reason.is_empty() {
                return Some("субагент запросил эскалацию без причины".to_string());
            }
            return Some(crate::context::truncate_chars(reason, 300));
        }
    }
    None
}

/// Результат автоматического планирования A–D.
#[derive(Debug, Clone, Default)]
pub struct PlanningOutcome {
    pub state: TaskState,
    /// Текст остановки на этапе C (пусто — инструментов хватает).
    pub blocked: Option<String>,
    /// Ошибки модели на этапах A/D (план всё равно собран из подзадач).
    pub warnings: Vec<String>,
}

/// Прогоняет этапы A–D: два запроса к модели и два локальных шага.
///
/// Ошибка модели на этапе A или D не останавливает пайплайн: декомпозиция и
/// план собираются по локальным правилам, а причина попадает в `warnings`.
/// Остановка возможна только на этапе C — если инструментов не хватает.
pub async fn plan(
    client: &crate::client::LlamaClient,
    temperature: f32,
    max_tokens: u32,
    mut state: TaskState,
    availability: &ToolAvailability,
    show_plan_before_run: bool,
) -> PlanningOutcome {
    let mut warnings: Vec<String> = Vec::new();
    let simplified = state.simplified;

    // A. Декомпозиция. Если подзадачи уже есть (задача пришла от родителя
    // или продолжается), заново её не дробим: сохраняем критерии готовности.
    if state.subtasks.is_empty() {
        let prompt = decompose_prompt(&state, simplified);
        let decomposition = match ask_model(client, temperature, max_tokens.min(300), &prompt).await
        {
            Ok(text) => parse_decomposition(&text, &state.task),
            Err(err) => {
                warnings.push(format!("этап A: модель недоступна ({err})"));
                parse_decomposition("", &state.task)
            }
        };
        apply_decomposition(&mut state, decomposition);
    }

    // B. Инвентаризация.
    apply_inventory(&mut state, availability, "main");

    // C. Анализ выполнимости.
    if let Some(message) = apply_feasibility(&mut state, availability) {
        return PlanningOutcome {
            state,
            blocked: Some(message),
            warnings,
        };
    }

    // D. План этапов.
    let prompt = plan_prompt(&state, availability, simplified);
    let plan = match ask_model(client, temperature, max_tokens.min(400), &prompt).await {
        Ok(text) => parse_plan(&text, &state),
        Err(err) => {
            warnings.push(format!("этап D: модель недоступна ({err})"));
            parse_plan("", &state)
        }
    };
    apply_plan(&mut state, plan, show_plan_before_run);
    PlanningOutcome {
        state,
        blocked: None,
        warnings,
    }
}

/// Один блочный запрос к модели с системным промптом планировщика.
async fn ask_model(
    client: &crate::client::LlamaClient,
    temperature: f32,
    max_tokens: u32,
    prompt: &str,
) -> anyhow::Result<String> {
    let request = crate::client::ChatRequest {
        messages: vec![
            crate::client::RequestMessage::system(
                "Ты — планировщик. Отвечай строго в запрошенном формате, без пояснений.",
            ),
            crate::client::RequestMessage::user(prompt.to_string()),
        ],
        temperature,
        top_p: 0.9,
        max_tokens,
        stop: Vec::new(),
        output_mode: crate::config::OutputMode::Text,
        stream: false,
        tools: None,
        tool_choice: None,
    };
    let outcome = client.complete(&request).await?;
    let text = outcome.text.trim().to_string();
    if text.is_empty() {
        anyhow::bail!("модель вернула пустой ответ");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn availability() -> ToolAvailability {
        ToolAvailability::new(vec![
            "tree".to_string(),
            "read_file".to_string(),
            "create_file".to_string(),
        ])
    }

    fn planned_state() -> TaskState {
        let mut state = start_task("Создать модуль и прогнать тесты", "chat-1");
        let decomposition = parse_decomposition(
            "ПОДЗАДАЧА: осмотреть проект | дерево | tree отработал | tree\n\
             ПОДЗАДАЧА: создать файл | новый модуль | файл существует | create_file",
            &state.task,
        );
        apply_decomposition(&mut state, decomposition);
        apply_inventory(&mut state, &availability(), "main");
        assert!(apply_feasibility(&mut state, &availability()).is_none());
        let plan = parse_plan(
            "ЭТАП: осмотр | tree | дерево проекта\nЭТАП: создание | create_file | модуль",
            &state,
        );
        apply_plan(&mut state, plan, false);
        state
    }

    #[test]
    fn full_pipeline_a_to_f() {
        let mut state = start_task("Создать модуль и прогнать тесты", "chat-1");

        // A. Декомпозиция.
        assert_eq!(next_step(&state, false), NextStep::Decompose);
        let decomposition = parse_decomposition(
            "ПОДЗАДАЧА: осмотреть проект | дерево | tree отработал | tree\n\
             ПОДЗАДАЧА: создать файл | модуль | файл на месте | create_file",
            &state.task,
        );
        assert_eq!(decomposition.subtasks.len(), 2);
        assert_eq!(decomposition.subtasks[0].goal, "осмотреть проект");
        assert_eq!(
            decomposition.subtasks[0].tools,
            vec!["tree".to_string()]
        );
        apply_decomposition(&mut state, decomposition);

        // B. Инвентаризация.
        assert_eq!(next_step(&state, false), NextStep::Inventory);
        apply_inventory(&mut state, &availability(), "main");
        let snapshot = state.inventory.as_ref().expect("снимок есть");
        assert_eq!(snapshot.agent, "main");
        assert!(snapshot.tools.contains(&"tree".to_string()));

        // C. Анализ выполнимости.
        assert_eq!(next_step(&state, false), NextStep::Feasibility);
        assert!(apply_feasibility(&mut state, &availability()).is_none());
        assert!(state.feasibility.ok);

        // D. Планирование.
        assert_eq!(next_step(&state, false), NextStep::Plan);
        let plan = parse_plan(
            "ЭТАП: осмотр | tree | дерево проекта\nЭТАП: создание | create_file | модуль",
            &state,
        );
        assert_eq!(plan.stages.len(), 2);
        apply_plan(&mut state, plan, false);
        assert_eq!(state.status, TaskStatus::Running);

        // E. Исполнение по этапам.
        assert_eq!(
            next_step(&state, false),
            NextStep::Execute("st1".to_string())
        );
        assert!(begin_stage(&mut state, "st1"));
        assert_eq!(state.current_stage.as_deref(), Some("st1"));
        complete_stage(&mut state, "st1", "дерево собрано", true);
        assert_eq!(state.progress(), (1, 2));
        assert_eq!(
            next_step(&state, false),
            NextStep::Execute("st2".to_string())
        );
        assert!(begin_stage(&mut state, "st2"));
        complete_stage(&mut state, "st2", "модуль создан", true);

        // F. Завершение.
        assert_eq!(next_step(&state, false), NextStep::Finish);
        let summary = finish(&mut state);
        assert!(summary.contains("этап F"));
        assert!(summary.contains("Этапов выполнено: 2 из 2"));
        assert_eq!(state.status, TaskStatus::Done);
        assert!(state.conclusion.contains("2 из 2"));
        assert_eq!(next_step(&state, false), NextStep::Done);
    }

    #[test]
    fn stage_c_blocks_when_tools_are_missing() {
        let mut state = start_task("Отправить письмо и снять скриншот", "chat-2");
        let decomposition = parse_decomposition(
            "ПОДЗАДАЧА: написать письмо | черновик | текст готов | read_file\n\
             ПОДЗАДАЧА: снять экран | png | файл есть | screenshot",
            &state.task,
        );
        apply_decomposition(&mut state, decomposition);
        apply_inventory(&mut state, &availability(), "main");

        let message = apply_feasibility(&mut state, &availability())
            .expect("должна быть остановка");
        assert_eq!(state.status, TaskStatus::Blocked);
        assert!(!state.feasibility.ok);
        assert_eq!(state.feasibility.missing.len(), 1);
        assert_eq!(state.feasibility.missing[0].tool, "screenshot");
        assert!(state.feasibility.missing[0].subtask.contains("снять экран"));
        assert!(message.contains("не хватает инструментов"));
        assert!(message.contains("screenshot"));
        assert!(message.contains("Уже есть"));
        assert!(message.contains("create_file"));

        // Никакого плана и исполнения: агент обязан остановиться.
        assert!(state.stages.is_empty());
        assert_eq!(next_step(&state, false), NextStep::Blocked);
        assert!(!ready_to_act(&state).is_empty());
        assert!(!state.blockers.is_empty());

        let summary = state.summary();
        assert!(summary.contains("Не хватает инструментов"));
        assert!(summary.contains("screenshot"));
    }

    #[test]
    fn delegate_tool_counts_as_available_with_subagents() {
        let mut state = start_task("Поручить ревью субагенту", "chat-3");
        let decomposition = parse_decomposition(
            "ПОДЗАДАЧА: ревью кода | замечания | список найден | delegate_to_agent",
            &state.task,
        );
        apply_decomposition(&mut state, decomposition);
        let with_sub = availability().with_subagents(vec![(
            "Ревьюер".to_string(),
            vec!["read_file".to_string()],
        )]);
        apply_inventory(&mut state, &with_sub, "main");
        assert!(apply_feasibility(&mut state, &with_sub).is_none());

        // Без субагентов тот же инструмент недоступен.
        let mut bare = state.clone();
        bare.inventory = None;
        apply_inventory(&mut bare, &availability(), "main");
        assert!(apply_feasibility(&mut bare, &availability()).is_some());
    }

    #[test]
    fn plan_is_shown_before_run_when_setting_enabled() {
        let mut state = planned_state();
        state.status = TaskStatus::Ready;
        assert_eq!(
            next_step(&state, true),
            NextStep::AwaitApproval,
            "при включённой настройке ждём подтверждения"
        );
        assert_eq!(next_step(&state, false).phase(), Phase::E);
        assert!(phase_line(&state, true).contains("ждёт подтверждения"));
    }

    #[test]
    fn deviation_keeps_reason_and_can_extend_plan() {
        let mut state = planned_state();
        assert!(begin_stage(&mut state, "st1"));
        let replacement = parse_plan("ЭТАП: повтор осмотра | list_files | дерево", &state);
        deviate(
            &mut state,
            "st1",
            "tree упал: не найден git",
            Some(replacement),
        );

        assert!(state.deviations[0].contains("tree упал"));
        assert_eq!(state.stages[0].status, StageStatus::Failed);
        assert_eq!(state.stages.len(), 3, "план скорректирован");
        assert!(state.current_stage.is_none());
    }

    #[test]
    fn finish_reports_failed_stages_and_criteria() {
        let mut state = planned_state();
        begin_stage(&mut state, "st1");
        complete_stage(&mut state, "st1", "ок", true);
        begin_stage(&mut state, "st2");
        complete_stage(&mut state, "st2", "нет прав на запись", false);
        let summary = finish(&mut state);
        assert!(summary.contains("Не сделано"), "{summary}");
        assert!(summary.contains("нет прав на запись"));
        assert!(summary.contains("[x]"), "отметка готовых критериев");
        assert_eq!(state.status, TaskStatus::Failed);
    }

    #[test]
    fn decomposition_falls_back_to_single_subtask() {
        let decomposition = parse_decomposition("не понял задачу", "Сделай что-нибудь");
        assert_eq!(decomposition.subtasks.len(), 1);
        assert_eq!(decomposition.subtasks[0].goal, "Сделай что-нибудь");
        assert_eq!(decomposition.subtasks[0].status, SubtaskStatus::Pending);
    }

    #[test]
    fn plan_falls_back_to_subtasks() {
        let mut state = start_task("Задача", "chat-4");
        state.subtasks = parse_decomposition(
            "ПОДЗАДАЧА: шаг один | результат | критерий | tree",
            &state.task,
        )
        .subtasks;
        let plan = parse_plan("мусор вместо плана", &state);
        assert_eq!(plan.stages.len(), 1);
        assert_eq!(plan.stages[0].title, "шаг один");
        assert_eq!(plan.stages[0].tools, vec!["tree".to_string()]);
    }

    #[test]
    fn escalation_is_parsed_from_subagent_answer() {
        let text = "Попробовал tree, получил отказ.\nЭСКАЛАЦИЯ: нет доступа к сети для сборки";
        let reason = parse_escalation(text).expect("эскалация найдена");
        assert!(reason.contains("нет доступа к сети"));
        assert!(parse_escalation("обычный ответ без эскалации").is_none());

        let mut state = start_task("Проверить сборку", "chat-5");
        state.owner = "sub-1".to_string();
        let brief = subagent_brief(&state);
        assert!(brief.contains("СОСТОЯНИЕ ЗАДАЧИ"));
        assert!(brief.contains("ЭСКАЛАЦИЯ"));
    }

    #[test]
    fn simplified_pipeline_limits_step_count() {
        let state = start_task("маленькая задача", "chat-6");
        let prompt = decompose_prompt(&state, true);
        assert!(prompt.contains("не больше 3"));
        let prompt_full = decompose_prompt(&state, false);
        assert!(prompt_full.contains("не больше 8"));
    }

    /// Модель недоступна: пайплайн A–D всё равно завершается локальными правилами.
    ///
    /// Это важно для слабых машин: без сервера агент не падает, а получает
    /// минимальный план и предупреждения — решение принимает пользователь.
    #[tokio::test]
    async fn planning_survives_unavailable_model() {
        // Порт 1 заведомо закрыт: соединение отклоняется сразу.
        let client = crate::client::LlamaClient::new("http://127.0.0.1:1", "test");
        let state = start_task("Проверить сборку проекта", "chat-7");
        let outcome = plan(
            &client,
            0.7,
            256,
            state,
            &availability(),
            false,
        )
        .await;

        assert!(outcome.blocked.is_none(), "инструментов достаточно");
        assert_eq!(outcome.warnings.len(), 2, "оба этапа отметились: {:?}", outcome.warnings);
        assert!(outcome.warnings[0].contains("этап A"));
        assert!(outcome.warnings[1].contains("этап D"));
        // План собран из подзадачи — не пустой.
        assert_eq!(outcome.state.subtasks.len(), 1);
        assert_eq!(outcome.state.stages.len(), 1);
        assert_eq!(outcome.state.status, TaskStatus::Running);
        assert!(ready_to_act(&outcome.state).is_empty());
    }

    /// Остановка на этапе C не зависит от доступности модели: сеть не нужна.
    #[tokio::test]
    async fn planning_blocks_before_asking_the_plan() {
        let client = crate::client::LlamaClient::new("http://127.0.0.1:1", "test");
        let mut state = start_task("Снять скриншот", "chat-8");
        state.subtasks = vec![Subtask {
            id: "s1".to_string(),
            goal: "снять скриншот".to_string(),
            expected: "png".to_string(),
            done_criteria: "файл есть".to_string(),
            tools: vec!["screenshot".to_string()],
            status: SubtaskStatus::Pending,
        }];
        let outcome = plan(&client, 0.7, 256, state, &availability(), true).await;
        let message = outcome.blocked.expect("должна быть остановка");
        assert!(message.contains("screenshot"));
        assert_eq!(outcome.state.status, TaskStatus::Blocked);
        assert!(outcome.state.stages.is_empty());
    }
}
