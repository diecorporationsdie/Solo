//! HTTP-клиент к `llama-server`: стриминг SSE, подсчёт токенов, прерывание.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::config::OutputMode;

/// Сообщение запроса к /v1/chat/completions.
#[derive(Debug, Clone, Serialize)]
pub struct RequestMessage {
    pub role: String,
    pub content: String,
}

impl RequestMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Параметры одного запроса генерации.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<RequestMessage>,
    pub temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    pub stop: Vec<String>,
    pub output_mode: OutputMode,
    pub stream: bool,
    /// OpenAI-совместимые описания инструментов; `None` — не передавать.
    pub tools: Option<serde_json::Value>,
    /// Принудительно выбрать инструмент (`auto`, `none` или имя).
    pub tool_choice: Option<String>,
}

impl Default for ChatRequest {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            temperature: 0.7,
            top_p: 0.95,
            max_tokens: 1024,
            stop: Vec::new(),
            output_mode: OutputMode::Text,
            stream: true,
            tools: None,
            tool_choice: None,
        }
    }
}

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: &'a [RequestMessage],
    temperature: f32,
    top_p: f32,
    max_tokens: u32,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'a str>,
}

#[derive(Serialize)]
struct ResponseFormat {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Deserialize, Debug, Default)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize, Debug, Default)]
struct StreamChoice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    /// Фрагменты вызова инструментов (OpenAI-совместимый формат).
    #[serde(default)]
    tool_calls: Vec<ToolCallDelta>,
}

/// Инкрементальный фрагмент tool_call: имя и аргументы приходят по частям.
#[derive(Deserialize, Debug, Default, Clone)]
pub struct ToolCallDelta {
    #[serde(default)]
    index: u32,
    #[serde(default)]
    #[allow(dead_code)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDelta>,
}

#[derive(Deserialize, Debug, Default, Clone)]
pub struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize, Debug, Default, Clone, Copy)]
struct Usage {
    #[serde(default)]
    completion_tokens: u32,
}

#[derive(Deserialize)]
struct CompletionResponse {
    #[serde(default)]
    choices: Vec<CompletionChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct CompletionChoice {
    #[serde(default)]
    message: CompletionMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct CompletionMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<CompletionToolCall>,
}

/// Вызов инструмента в блочном ответе.
#[derive(Deserialize, Default, Clone)]
struct CompletionToolCall {
    #[serde(default)]
    #[allow(dead_code)]
    id: Option<String>,
    #[serde(default)]
    function: Option<CompletionFunction>,
}

#[derive(Deserialize, Default, Clone)]
struct CompletionFunction {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: String,
}

/// Результат генерации.
#[derive(Debug, Clone, Default)]
pub struct ChatOutcome {
    pub text: String,
    pub reasoning: String,
    pub completion_tokens: u32,
    pub tok_per_sec: f32,
    pub elapsed: Duration,
    pub finish_reason: Option<String>,
    /// Запрошенные моделью вызовы инструментов.
    pub tool_calls: Vec<crate::tools::ToolCall>,
    /// Секунды от отправки запроса до первого полученного фрагмента.
    pub first_token_secs: Option<f32>,
}

impl ChatOutcome {
    /// Сколько модель «думала» (до первого токена).
    pub fn think_secs(&self) -> Option<f32> {
        self.first_token_secs
    }

    /// Сколько заняла сама генерация (первый токен -> конец).
    pub fn answer_secs(&self) -> f32 {
        match self.first_token_secs {
            Some(first) => (self.elapsed.as_secs_f32() - first).max(0.0),
            None => self.elapsed.as_secs_f32(),
        }
    }
}

/// События стриминга для UI/CLI.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Первый пришедший фрагмент — сервер ответил.
    Started,
    /// Очередной фрагмент текста.
    Delta(String),
    /// Токены «размышлений» модели (если есть).
    Reasoning(String),
    /// Финальная статистика.
    Done(ChatOutcome),
    /// Генерация прервана пользователем.
    Cancelled,
    /// Ошибка генерации.
    Failed(String),
    /// Модель запросила вызов инструмента.
    #[allow(dead_code)]
    ToolCall(crate::tools::ToolCall),
}

/// Клиент llama-server.
#[derive(Clone)]
pub struct LlamaClient {
    http: reqwest::Client,
    base_url: String,
    model: String,
}

impl LlamaClient {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(1800))
            .build()
            .unwrap_or_default();
        Self {
            http,
            base_url: base_url.into(),
            model: model.into(),
        }
    }

    fn wire<'a>(&'a self, req: &'a ChatRequest) -> WireRequest<'a> {
        let stop = if req.stop.is_empty() {
            None
        } else {
            Some(req.stop.as_slice())
        };
        let response_format = if req.output_mode == OutputMode::Json {
            Some(ResponseFormat {
                kind: "json_object",
            })
        } else {
            None
        };
        let stream_options = if req.stream {
            Some(StreamOptions {
                include_usage: true,
            })
        } else {
            None
        };
        WireRequest {
            model: &self.model,
            messages: &req.messages,
            temperature: req.temperature,
            top_p: req.top_p,
            max_tokens: req.max_tokens,
            stream: req.stream,
            stop,
            response_format,
            stream_options,
            tools: req.tools.as_ref(),
            tool_choice: req.tool_choice.as_deref(),
        }
    }

    /// Блочный (нестриминговый) запрос.
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatOutcome> {
        let started = Instant::now();
        let url = format!("{}/v1/chat/completions", self.base_url);
        let body = self.wire(req);
        let resp = self.http.post(&url).json(&body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("HTTP {status}: {}", shorten(&text, 500)));
        }
        let parsed: CompletionResponse = serde_json::from_str(&text)
            .map_err(|e| anyhow!("Не удалось разобрать ответ сервера: {e}"))?;
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Сервер вернул пустой ответ"))?;
        let elapsed = started.elapsed();
        let completion_tokens = parsed.usage.map(|u| u.completion_tokens).unwrap_or(0);
        let tok_per_sec = rate(completion_tokens, elapsed);
        Ok(ChatOutcome {
            text: choice.message.content,
            reasoning: String::new(),
            completion_tokens,
            tok_per_sec,
            elapsed,
            finish_reason: choice.finish_reason,
            first_token_secs: None,
            tool_calls: parse_completion_calls(&choice.message.tool_calls),
        })
    }

    /// Стриминговый запрос: текст уходит в канал, итог возвращается как `ChatOutcome`.
    pub async fn stream(
        &self,
        req: &ChatRequest,
        tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<ChatOutcome> {
        let started = Instant::now();
        let url = format!("{}/v1/chat/completions", self.base_url);
        let mut wire = ChatRequest {
            stream: true,
            ..req.clone()
        };
        wire.stream = true;
        let body = self.wire(&wire);
        let resp = self.http.post(&url).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("HTTP {status}: {}", shorten(&text, 500)));
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut outcome = ChatOutcome::default();
        let mut started_sent = false;
        let mut usage_tokens = 0u32;
        // Накопители аргументов tool_calls: index -> (имя, склеенные аргументы).
        let mut pending_calls: std::collections::BTreeMap<u32, (String, String)> =
            std::collections::BTreeMap::new();

        while let Some(chunk) = stream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(err) => {
                    let message = format!("Обрыв соединения: {err}");
                    if let Some(tx) = &tx {
                        let _ = tx.send(StreamEvent::Failed(message.clone()));
                    }
                    return Err(anyhow!(message));
                }
            };
            buffer.push_str(&String::from_utf8_lossy(&bytes));

            // Разбираем законченные строки, хвост оставляем до следующего чанка.
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim_end_matches('\r').to_string();
                buffer.drain(..=pos);
                if line.is_empty() {
                    continue;
                }
                let Some(payload) = line.strip_prefix("data:") else {
                    continue;
                };
                let payload = payload.trim();
                if payload == "[DONE]" {
                    continue;
                }
                let parsed: StreamChunk = match serde_json::from_str(payload) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(usage) = parsed.usage {
                    usage_tokens = usage.completion_tokens;
                }
                for choice in parsed.choices {
                    if !started_sent {
                        started_sent = true;
                        outcome.first_token_secs = Some(started.elapsed().as_secs_f32());
                        if let Some(tx) = &tx {
                            let _ = tx.send(StreamEvent::Started);
                        }
                    }
                    if let Some(reasoning) = choice.delta.reasoning_content {
                        if !reasoning.is_empty() {
                            outcome.reasoning.push_str(&reasoning);
                            if let Some(tx) = &tx {
                                let _ = tx.send(StreamEvent::Reasoning(reasoning));
                            }
                        }
                    }
                    if let Some(content) = choice.delta.content {
                        if !content.is_empty() {
                            outcome.text.push_str(&content);
                            if let Some(tx) = &tx {
                                let _ = tx.send(StreamEvent::Delta(content));
                            }
                        }
                    }
                    if let Some(reason) = choice.finish_reason {
                        outcome.finish_reason = Some(reason);
                    }
                    // Аргументы инструмента приходят фрагментами по index.
                    for call in choice.delta.tool_calls {
                        accumulate_tool_call(&mut pending_calls, &call);
                    }
                }
            }
        }

        outcome.tool_calls = finish_tool_calls(pending_calls);
        for call in &outcome.tool_calls {
            if let Some(tx) = &tx {
                let _ = tx.send(StreamEvent::ToolCall(call.clone()));
            }
        }
        outcome.elapsed = started.elapsed();
        outcome.completion_tokens = usage_tokens;
        if outcome.completion_tokens == 0 {
            outcome.completion_tokens = estimate_tokens(&outcome.text);
        }
        outcome.tok_per_sec = rate(outcome.completion_tokens, outcome.elapsed);
        if let Some(tx) = &tx {
            let _ = tx.send(StreamEvent::Done(outcome.clone()));
        }
        Ok(outcome)
    }

}

/// Складывает инкрементальный фрагмент tool_call в накопитель.
fn accumulate_tool_call(
    pending: &mut std::collections::BTreeMap<u32, (String, String)>,
    call: &ToolCallDelta,
) {
    let entry = pending.entry(call.index).or_default();
    if let Some(function) = &call.function {
        if let Some(name) = &function.name {
            if !name.is_empty() {
                entry.0 = name.clone();
            }
        }
        if let Some(args) = &function.arguments {
            entry.1.push_str(args);
        }
    }
}

/// Превращает накопители в готовые вызовы, разбирая JSON-аргументы.
fn finish_tool_calls(
    pending: std::collections::BTreeMap<u32, (String, String)>,
) -> Vec<crate::tools::ToolCall> {
    pending
        .into_values()
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, args)| {
            let arguments = if args.trim().is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str::<serde_json::Value>(&args)
                    .unwrap_or_else(|_| serde_json::json!({}))
            };
            crate::tools::ToolCall { name, arguments }
        })
        .collect()
}

/// Разбирает tool_calls из блочного ответа.
fn parse_completion_calls(calls: &[CompletionToolCall]) -> Vec<crate::tools::ToolCall> {
    calls
        .iter()
        .filter_map(|call| {
            let function = call.function.as_ref()?;
            if function.name.is_empty() {
                return None;
            }
            let arguments = if function.arguments.trim().is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str::<serde_json::Value>(&function.arguments)
                    .unwrap_or_else(|_| serde_json::json!({}))
            };
            Some(crate::tools::ToolCall {
                name: function.name.clone(),
                arguments,
            })
        })
        .collect()
}

fn rate(tokens: u32, elapsed: Duration) -> f32 {
    let secs = elapsed.as_secs_f32();
    if secs <= 0.0 || tokens == 0 {
        0.0
    } else {
        tokens as f32 / secs
    }
}

/// Грубая оценка токенов, когда сервер не вернул usage.
pub fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let chars = text.chars().count() as f32;
    (chars / 3.6).ceil() as u32
}

pub fn shorten(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// Собирает системный промпт с учётом формата вывода.
pub fn effective_system_prompt(system: &str, mode: OutputMode) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !system.trim().is_empty() {
        parts.push(system.trim().to_string());
    }
    // Общее правило для всех форматов: слабые модели склонны повторять вопрос
    // или отвечать служебным JSON вместо ответа. Явный запрет заметно помогает.
    if mode != OutputMode::Json {
        parts.push(
            "Отвечай на вопрос пользователя. Не повторяй его сообщение и не пересказывай \
             инструкции. Не выводи JSON с полями name/arguments — это не ответ."
                .to_string(),
        );
    }
    match mode {
        OutputMode::Code => {
            parts.push(
                "Выведи только код в одном блоке ```. Без пояснений, без примеров использования."
                    .to_string(),
            );
        }
        OutputMode::Json => {
            parts.push(
                "Выведи только валидный JSON-объект без markdown-разметки и текста вокруг."
                    .to_string(),
            );
        }
        OutputMode::Text => {}
    }
    parts.join("\n\n")
}

/// Подстановка переменных вида {{date}}, {{time}}, {{datetime}} в промпт задачи.
pub fn render_template(template: &str) -> String {
    use chrono::Local;
    let now = Local::now();
    template
        .replace("{{date}}", &now.format("%Y-%m-%d").to_string())
        .replace("{{time}}", &now.format("%H:%M").to_string())
        .replace("{{datetime}}", &now.format("%Y-%m-%d %H:%M").to_string())
        .replace("{{weekday}}", &now.format("%A").to_string())
        .replace("{{year}}", &now.format("%Y").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_date_template() {
        let out = render_template("Дата: {{date}}");
        assert!(!out.contains("{{date}}"));
        assert_eq!(out.len(), "Дата: ".len() + 10);
    }

    #[test]
    fn estimates_tokens() {
        assert_eq!(estimate_tokens(""), 0);
        assert!(estimate_tokens("hello world, this is a test") > 0);
    }
}
