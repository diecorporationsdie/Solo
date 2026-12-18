//! Конфигурация Solo: модель, параметры железа и профили агентов.

use serde::{Deserialize, Serialize};

use crate::storage::Paths;

/// Формат вывода модели.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    /// Обычный текст / Markdown.
    #[default]
    Text,
    /// Только код — модель просят не добавлять пояснений.
    Code,
    /// Строгий JSON через `response_format`.
    Json,
}

impl OutputMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Text => "Текст / Markdown",
            Self::Code => "Только код",
            Self::Json => "Строгий JSON",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" | "markdown" | "md" | "текст" => Some(Self::Text),
            "code" | "код" => Some(Self::Code),
            "json" | "джейсон" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::Text, Self::Code, Self::Json]
    }
}

/// Какой движок llama.cpp запускать: CPU-сборку или GPU-сборку.
///
/// Бинарники лежат в `./llama/cpu/` и `./llama/gpu/`, переключаются тумблером
/// в настройках. Позволяет держать рядом версию с CUDA/ROCm/Metal и обычную.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// `./llama/cpu` — обычная сборка, только CPU.
    #[default]
    Cpu,
    /// `./llama/gpu` — сборка с CUDA / ROCm / Metal / Vulkan.
    Gpu,
}

impl Backend {
    pub fn folder(&self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
        }
    }

    pub fn all() -> [Self; 2] {
        [Self::Cpu, Self::Gpu]
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cpu" => Some(Self::Cpu),
            "gpu" | "cuda" | "rocm" | "metal" | "vulkan" => Some(Self::Gpu),
            _ => None,
        }
    }
}

/// Пресет агента: системный промпт + формат вывода + лимиты.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProfile {
    pub name: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub output_mode: OutputMode,
    #[serde(default)]
    pub stop: Vec<String>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub temperature: Option<f32>,
}

impl AgentProfile {
    pub fn new(name: impl Into<String>, system_prompt: impl Into<String>, mode: OutputMode) -> Self {
        Self {
            name: name.into(),
            system_prompt: system_prompt.into(),
            output_mode: mode,
            stop: Vec::new(),
            max_tokens: None,
            temperature: None,
        }
    }
}

fn default_agents() -> Vec<AgentProfile> {
    vec![
        AgentProfile::new("Обычный", "", OutputMode::Text),
        AgentProfile::new(
            "Краткий",
            "Отвечай строго кратко и по делу. Без вступлений и извинений.",
            OutputMode::Text,
        ),
        AgentProfile::new(
            "Кодер",
            "Ты — senior-инженер. Отвечай только кодом без пояснений. \
             Если нужен контекст — короткий комментарий внутри кода.",
            OutputMode::Code,
        ),
        AgentProfile::new(
            "JSON-агент",
            "Отвечай только валидным JSON-объектом. Никакого текста вокруг.",
            OutputMode::Json,
        ),
    ]
}

/// Основная конфигурация, хранится в `./data/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Имя активной модели (имя файла .gguf из ./models/).
    #[serde(default)]
    pub model: String,
    /// Активный бэкенд: `./llama/cpu` или `./llama/gpu`.
    #[serde(default)]
    pub backend: Backend,
    /// Потоки CPU (`-t`). 0 — авто. По умолчанию 4: на слабых машинах это
    /// заметно быстрее «авто», которое на 2-ядерных CPU отдаёт 1–2 потока.
    #[serde(default = "default_threads")]
    pub threads: u32,
    /// Слои GPU (`-ngl`). -1 — авто: подобрать под лимит VRAM.
    #[serde(default = "default_gpu_layers")]
    pub gpu_layers: i32,
    /// Ручной лимит VRAM в МиБ. 0 — авто (по данным драйвера).
    #[serde(default)]
    pub vram_limit_mib: u32,
    /// Ручной лимит RAM под модель в МиБ. 0 — авто (половина свободной).
    #[serde(default)]
    pub ram_limit_mib: u32,
    /// Держать модель в RAM без свопа (`--mlock`).
    #[serde(default)]
    pub use_mlock: bool,
    /// Разрешить модели вызывать инструменты из ./tools/.
    #[serde(default = "default_true")]
    pub tools_enabled: bool,
    /// Обязательный пайплайн A–F перед действиями агента.
    #[serde(default = "default_true")]
    pub pipeline_enabled: bool,
    /// Показывать план этапов пользователю до начала исполнения.
    #[serde(default = "default_true")]
    pub show_plan_before_run: bool,
    /// Следить за заполнением контекста (индикатор в чате).
    #[serde(default = "default_true")]
    pub context_watch: bool,
    /// Автоматически сжимать старую часть диалога.
    #[serde(default)]
    pub context_autocompress: bool,
    /// Порог автосжатия, проценты.
    #[serde(default = "default_compress_threshold")]
    pub compress_threshold: f32,
    /// Сколько последних сообщений не сжимать.
    #[serde(default = "default_keep_last")]
    pub compress_keep_last: usize,
    /// Голосовой режим — показывает микрофон в чате.
    #[serde(default)]
    pub voice_enabled: bool,
    /// Озвучивать ответы агента.
    #[serde(default)]
    pub voice_output: bool,
    /// Выбранная STT-модель (имя файла). Пусто — первая найденная.
    #[serde(default)]
    pub voice_stt_model: String,
    /// Выбранная TTS-модель (имя файла). Пусто — первая найденная.
    #[serde(default)]
    pub voice_tts_model: String,
    /// Голос озвучки: пусто — системный по умолчанию.
    #[serde(default)]
    pub voice_tts_voice: String,
    /// Язык распознавания речи: `ru`, `en`, `auto`. Пусто — русский.
    #[serde(default)]
    pub voice_stt_language: String,
    /// Субагенты, подключённые к текущему чату (id).
    #[serde(default)]
    pub chat_subagents: Vec<String>,
    /// Размер контекста (`-c`).
    #[serde(default = "default_ctx")]
    pub ctx_size: u32,
    /// Температура сэмплинга.
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default = "default_top_p")]
    pub top_p: f32,
    /// Лимит токенов ответа по умолчанию.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Пресеты агентов.
    #[serde(default = "default_agents")]
    pub agents: Vec<AgentProfile>,
    /// Имя активного пресета.
    #[serde(default = "default_agent_name")]
    pub active_agent: String,
    /// Дополнительные аргументы llama-server.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Слушать только локально.
    #[serde(default = "default_host")]
    pub host: String,
    /// Порт `0` — подобрать свободный автоматически.
    #[serde(default)]
    pub port: u16,
    /// Поднимать llama-server сразу при старте.
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Возвращать модель чата после выполнения задачи с другой моделью.
    #[serde(default = "default_true")]
    pub restore_chat_model: bool,
    #[serde(default = "default_ctx")]
    pub task_ctx_size: u32,
}

fn default_ctx() -> u32 {
    4096
}
fn default_threads() -> u32 {
    4
}
fn default_gpu_layers() -> i32 {
    -1
}
fn default_temperature() -> f32 {
    0.7
}
fn default_top_p() -> f32 {
    0.95
}
fn default_max_tokens() -> u32 {
    1024
}
fn default_agent_name() -> String {
    "Обычный".to_string()
}
fn default_host() -> String {
    "127.0.0.1".to_string()
}
fn default_true() -> bool {
    true
}

fn default_compress_threshold() -> f32 {
    85.0
}

fn default_keep_last() -> usize {
    6
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            backend: Backend::Cpu,
            threads: default_threads(),
            gpu_layers: default_gpu_layers(),
            vram_limit_mib: 0,
            ram_limit_mib: 0,
            use_mlock: false,
            tools_enabled: true,
            pipeline_enabled: true,
            show_plan_before_run: true,
            context_watch: true,
            context_autocompress: false,
            compress_threshold: default_compress_threshold(),
            compress_keep_last: default_keep_last(),
            voice_enabled: false,
            voice_output: false,
            voice_stt_model: String::new(),
            voice_tts_model: String::new(),
            voice_tts_voice: String::new(),
            voice_stt_language: String::new(),
            chat_subagents: Vec::new(),
            ctx_size: default_ctx(),
            temperature: default_temperature(),
            top_p: default_top_p(),
            max_tokens: default_max_tokens(),
            agents: default_agents(),
            active_agent: default_agent_name(),
            extra_args: Vec::new(),
            host: default_host(),
            port: 0,
            auto_start: true,
            restore_chat_model: true,
            task_ctx_size: default_ctx(),
        }
    }
}

impl AppConfig {
    /// Загружает конфиг, создавая файл с дефолтами при первом запуске.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Self>(&text) {
                Ok(mut cfg) => {
                    cfg.normalize();
                    cfg
                }
                Err(err) => {
                    eprintln!("Solo: не удалось разобрать {}: {err}. Взяты настройки по умолчанию.", path.display());
                    let cfg = Self::default();
                    let _ = cfg.save(paths);
                    cfg
                }
            },
            Err(_) => {
                let cfg = Self::default();
                let _ = cfg.save(paths);
                cfg
            }
        }
    }

    pub fn save(&self, paths: &Paths) -> anyhow::Result<()> {
        let path = paths.config_file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self)?;
        std::fs::write(&path, text)?;
        Ok(())
    }

    /// Приводит значения в допустимые границы и гарантирует наличие агентов.
    pub fn normalize(&mut self) {
        if self.agents.is_empty() {
            self.agents = default_agents();
        }
        if !self.agents.iter().any(|a| a.name == self.active_agent) {
            self.active_agent = self.agents[0].name.clone();
        }
        if self.ctx_size < 256 {
            self.ctx_size = 256;
        }
        if self.task_ctx_size < 256 {
            self.task_ctx_size = self.ctx_size;
        }
        self.temperature = self.temperature.clamp(0.0, 2.0);
        self.top_p = self.top_p.clamp(0.0, 1.0);
        self.gpu_layers = self.gpu_layers.clamp(-1, 999);
        // 0 — осознанный выбор «авто» (llama.cpp подберёт сам), не перетираем.
        // Верхнюю границу не зажимаем числом ядер: пользователь вправе выставить
        // любое значение вручную (например, меньше ядер, чтобы не грузить машину).
        self.threads = self.threads.min(256);
        if self.max_tokens == 0 {
            self.max_tokens = default_max_tokens();
        }
        if self.host.trim().is_empty() {
            self.host = default_host();
        }
        // Порог сжатия держим в разумных пределах: ниже 30% сжимать бессмысленно,
        // выше 99% — уже поздно.
        self.compress_threshold = self.compress_threshold.clamp(30.0, 99.0);
        self.compress_keep_last = self.compress_keep_last.clamp(2, 50);
    }

    pub fn agent(&self, name: &str) -> Option<&AgentProfile> {
        self.agents.iter().find(|a| a.name == name)
    }

    pub fn active_profile(&self) -> AgentProfile {
        self.agent(&self.active_agent)
            .or_else(|| self.agents.first())
            .cloned()
            .unwrap_or_else(|| AgentProfile::new("Обычный", "", OutputMode::Text))
    }

    /// Разрешает профиль по имени, c фолбэком на активный.
    pub fn profile_or_active(&self, name: &str) -> AgentProfile {
        if name.trim().is_empty() {
            self.active_profile()
        } else {
            self.agent(name).cloned().unwrap_or_else(|| self.active_profile())
        }
    }

    /// GPU-режим требует `-ngl`, иначе все слои останутся на CPU.
    pub fn effective_gpu_layers(&self) -> i32 {
        match self.backend {
            Backend::Cpu => 0,
            // -1 = авто: llama.cpp сам подберёт число слоёв под устройство.
            Backend::Gpu => self.gpu_layers,
        }
    }

    /// Параметры запуска llama-server для этого конфига.
    ///
    /// Единственная точка сборки: GUI, CLI и задачи используют её, чтобы
    /// бэкенд и лимиты памяти не расходились между режимами.
    pub fn server_params(&self, ctx_size: u32) -> crate::llama_runner::ServerParams {
        crate::llama_runner::ServerParams {
            backend: self.backend,
            threads: self.threads,
            gpu_layers: self.effective_gpu_layers(),
            ctx_size,
            host: self.host.clone(),
            port: self.port,
            vram_limit_mib: self.vram_limit_mib,
            ram_limit_mib: self.ram_limit_mib,
            use_mlock: self.use_mlock,
            extra_args: self.extra_args.clone(),
        }
    }
}

/// Разумный верхний предел потоков — число логических ядер CPU.
pub fn cpu_threads_max() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(4)
        .max(1)
}
