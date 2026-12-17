//! Управление дочерним процессом `llama-server`: запуск, остановка, перезапуск,
//! наблюдение за состоянием и сбор логов.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::models;
use crate::storage::{self, Paths};

const LOG_CAPACITY: usize = 600;
const BOOT_TIMEOUT: Duration = Duration::from_secs(900);

/// Состояние сервера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Stopped,
    Starting,
    Ready,
    Stopping,
    Failed,
}

impl Phase {
    /// Текстовое состояние для CLI и логов.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Starting | Self::Stopping)
    }
}

/// Снимок состояния для UI/CLI.
#[derive(Debug, Clone)]
pub struct ServerStatus {
    pub phase: Phase,
    pub model: String,
    pub port: u16,
    pub error: Option<String>,
    pub tok_per_sec: f32,
    pub pid: Option<u32>,
}

impl Default for ServerStatus {
    fn default() -> Self {
        Self {
            phase: Phase::Stopped,
            model: String::new(),
            port: 0,
            error: None,
            tok_per_sec: 0.0,
            pid: None,
        }
    }
}

impl ServerStatus {
    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready && self.port != 0
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// Параметры запуска сервера (из конфига или CLI-флагов).
#[derive(Debug, Clone)]
pub struct ServerParams {
    pub threads: u32,
    pub gpu_layers: i32,
    pub ctx_size: u32,
    pub host: String,
    pub port: u16,
    pub extra_args: Vec<String>,
}

impl Default for ServerParams {
    fn default() -> Self {
        Self {
            threads: 0,
            gpu_layers: 0,
            ctx_size: 4096,
            host: "127.0.0.1".to_string(),
            port: 0,
            extra_args: Vec::new(),
        }
    }
}

enum Cmd {
    Ensure {
        model: String,
        params: ServerParams,
        restart: bool,
    },
    Stop,
    Tok(f32),
    Shutdown,
}

/// Дешёвый клонируемый хэндл: команды уходят актору, состояние читается из общей ячейки.
#[derive(Clone)]
pub struct Runner {
    tx: UnboundedSender<Cmd>,
    status: Arc<Mutex<ServerStatus>>,
    logs: Arc<Mutex<VecDeque<String>>>,
}

impl Runner {
    /// Создаёт актора. Вызывать внутри tokio-рантайма.
    pub fn spawn(paths: Paths) -> Self {
        kill_orphan(&paths);
        let (tx, rx) = unbounded_channel();
        let status = Arc::new(Mutex::new(ServerStatus::default()));
        let logs = Arc::new(Mutex::new(VecDeque::new()));
        let actor = Actor {
            paths,
            rx,
            status: Arc::clone(&status),
            logs: Arc::clone(&logs),
            child: None,
            active_model: String::new(),
            recent_errors: Arc::new(Mutex::new(VecDeque::new())),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap_or_default(),
        };
        tokio::spawn(actor.run());
        Self { tx, status, logs }
    }

    pub fn status(&self) -> ServerStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Запускает модель, если она ещё не запущена.
    pub fn ensure(&self, model: impl Into<String>, params: ServerParams) {
        let _ = self.tx.send(Cmd::Ensure {
            model: model.into(),
            params,
            restart: false,
        });
    }

    /// Гарантированный перезапуск с (возможно) новой моделью.
    pub fn restart(&self, model: impl Into<String>, params: ServerParams) {
        let _ = self.tx.send(Cmd::Ensure {
            model: model.into(),
            params,
            restart: true,
        });
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }

    pub fn report_tok_per_sec(&self, value: f32) {
        let _ = self.tx.send(Cmd::Tok(value));
    }

    /// Ждёт готовности сервера либо ошибки.
    pub async fn wait_ready(&self, timeout: Duration) -> Result<ServerStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.status();
            match status.phase {
                Phase::Ready => return Ok(status),
                Phase::Failed => {
                    return Err(anyhow!(
                        "{}",
                        status
                            .error
                            .clone()
                            .unwrap_or_else(|| "llama-server не запустился".to_string())
                    ))
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "llama-server не ответил за {} с",
                    timeout.as_secs().max(1)
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Ждёт остановки сервера (для гарантированного перезапуска).
    pub async fn wait_stopped(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if matches!(self.status().phase, Phase::Stopped | Phase::Failed) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        false
    }
}

struct Actor {
    paths: Paths,
    rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>,
    status: Arc<Mutex<ServerStatus>>,
    logs: Arc<Mutex<VecDeque<String>>>,
    child: Option<Child>,
    active_model: String,
    recent_errors: Arc<Mutex<VecDeque<String>>>,
    client: reqwest::Client,
}

impl Actor {
    fn set_status(&self, f: impl FnOnce(&mut ServerStatus)) {
        if let Ok(mut guard) = self.status.lock() {
            f(&mut guard);
        }
    }

    fn error_tail(&self) -> String {
        let guard = self
            .recent_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.is_empty() {
            return guard
                .iter()
                .rev()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
        }
        self.logs
            .lock()
            .map(|l| l.iter().rev().take(2).rev().cloned().collect::<Vec<_>>().join(" | "))
            .unwrap_or_default()
    }

    async fn run(mut self) {
        loop {
            match tokio::time::timeout(Duration::from_millis(700), self.rx.recv()).await {
                Ok(Some(cmd)) => {
                    if !self.handle(cmd).await {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {}
            }
            self.reap_if_dead().await;
        }
        self.stop_child().await;
    }

    async fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Ensure {
                model,
                params,
                restart,
            } => {
                let running = self.child_running().await;
                let same_model = self.active_model == model;
                if !restart && same_model && running && !self.status_is(Phase::Failed) {
                    return true;
                }
                if restart && same_model && running {
                    // Уже работает нужная модель — перезапуск только по явному требованию
                    // (например, смена -t/-ngl/-c), поэтому перезапускаем.
                }
                if running {
                    self.stop_child().await;
                }
                if let Err(err) = self.start(&model, &params).await {
                    self.set_status(|s| {
                        s.phase = Phase::Failed;
                        s.error = Some(format!("{err}"));
                        s.port = 0;
                        s.pid = None;
                    });
                    storage::append_log(&self.paths.server_log(), &format!("ОШИБКА: {err}"));
                }
                true
            }
            Cmd::Stop => {
                self.stop_child().await;
                true
            }
            Cmd::Tok(value) => {
                self.set_status(|s| s.tok_per_sec = value);
                true
            }
            Cmd::Shutdown => {
                self.stop_child().await;
                false
            }
        }
    }

    fn status_is(&self, phase: Phase) -> bool {
        self.status.lock().map(|s| s.phase == phase).unwrap_or(false)
    }

    async fn child_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(_)) => {
                    self.child = None;
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            false
        }
    }

    async fn reap_if_dead(&mut self) {
        let was_active = matches!(
            self.status.lock().map(|s| s.phase).unwrap_or(Phase::Stopped),
            Phase::Ready | Phase::Starting
        );
        if !was_active {
            return;
        }
        let died = match self.child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => true,
        };
        if died {
            self.child = None;
            let tail = self.error_tail();
            self.set_status(|s| {
                s.phase = Phase::Failed;
                s.error = Some(if tail.is_empty() {
                    "llama-server завершился неожиданно. Логи: ./data/logs/llama-server.log"
                        .to_string()
                } else {
                    tail
                });
                s.pid = None;
                s.port = 0;
            });
        }
    }

    async fn stop_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            self.set_status(|s| s.phase = Phase::Stopping);
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(8), child.wait()).await;
            let _ = child.kill().await;
        }
        let _ = std::fs::remove_file(self.paths.server_pid_file());
        self.active_model.clear();
        self.set_status(|s| {
            s.phase = Phase::Stopped;
            s.model.clear();
            s.port = 0;
            s.pid = None;
            s.error = None;
        });
    }

    async fn start(&mut self, model_name: &str, params: &ServerParams) -> Result<()> {
        let exe = self.paths.llama_server().ok_or_else(|| {
            anyhow!(
                "Не найден llama-server в {}. Положите бинарник llama.cpp в папку ./llama/",
                self.paths.llama_dir().display()
            )
        })?;

        let models = models::scan(&self.paths.models_dir());
        if models.is_empty() {
            return Err(anyhow!(
                "В {} нет ни одной .gguf модели",
                self.paths.models_dir().display()
            ));
        }
        let entry = models::find(&models, model_name).ok_or_else(|| {
            anyhow!(
                "Модель «{model_name}» не найдена в {}. Доступно: {}",
                self.paths.models_dir().display(),
                models
                    .iter()
                    .map(|m| m.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        if !entry.complete {
            return Err(anyhow!(
                "Модель «{}» загружена не полностью: найдено {} из {} шардов",
                entry.name,
                entry.shards.len(),
                entry.total
            ));
        }

        let port = if params.port != 0 {
            params.port
        } else {
            pick_free_port(&params.host)
                .ok_or_else(|| anyhow!("Не удалось подобрать свободный порт"))?
        };

        let mut cmd = Command::new(&exe);
        cmd.current_dir(self.paths.llama_dir());
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Основной файл + дополнительные шарды многофайловой модели.
        cmd.arg("-m").arg(entry.shards[0].as_os_str());
        if entry.shards.len() > 1 {
            let rest: Vec<String> = entry.shards[1..]
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            cmd.arg("--shard").arg(rest.join(","));
        }

        cmd.arg("--host").arg(&params.host);
        cmd.arg("--port").arg(port.to_string());
        cmd.arg("-c").arg(params.ctx_size.to_string());
        if params.threads > 0 {
            cmd.arg("-t").arg(params.threads.to_string());
        }
        if params.gpu_layers >= 0 {
            cmd.arg("-ngl").arg(params.gpu_layers.to_string());
        }
        cmd.arg("--parallel").arg("1");
        cmd.arg("--no-webui");
        cmd.arg("--jinja");
        for extra in &params.extra_args {
            cmd.arg(extra);
        }

        #[cfg(unix)]
        {
            let lib_dir = self.paths.llama_dir();
            let mut libs = lib_dir.to_string_lossy().to_string();
            if let Ok(existing) = std::env::var("LD_LIBRARY_PATH") {
                if !existing.is_empty() {
                    libs = format!("{libs}:{existing}");
                }
            }
            cmd.env("LD_LIBRARY_PATH", libs);
        }

        storage::append_log(
            &self.paths.server_log(),
            &format!(
                "Запуск: {} -m {:?} --port {port} -c {} (шардов: {})",
                exe.display(),
                entry.shards[0],
                params.ctx_size,
                entry.shards.len()
            ),
        );

        let mut child = cmd.spawn()?;
        let pid = child.id();
        // Запоминаем pid: если Solo упадёт, следующий запуск уберёт сироту.
        if let Some(pid) = pid {
            let _ = std::fs::write(self.paths.server_pid_file(), pid.to_string());
        }

        if let Some(stdout) = child.stdout.take() {
            spawn_reader(
                stdout,
                Arc::clone(&self.logs),
                Arc::clone(&self.recent_errors),
                self.paths.server_log(),
            );
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_reader(
                stderr,
                Arc::clone(&self.logs),
                Arc::clone(&self.recent_errors),
                self.paths.server_log(),
            );
        }

        self.child = Some(child);
        self.active_model = entry.name.clone();
        self.recent_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.set_status(|s| {
            s.phase = Phase::Starting;
            s.model = entry.name.clone();
            s.port = port;
            s.error = None;
            s.pid = pid;
            s.tok_per_sec = 0.0;
        });

        let deadline = Instant::now() + BOOT_TIMEOUT;
        loop {
            // Останавливаем загрузку, если снаружи пришла команда Stop.
            let mut stop_requested = false;
            while let Ok(cmd) = self.rx.try_recv() {
                match cmd {
                    Cmd::Stop | Cmd::Shutdown => stop_requested = true,
                    Cmd::Ensure { .. } => {}
                    Cmd::Tok(value) => self.set_status(|s| s.tok_per_sec = value),
                }
            }
            if stop_requested {
                self.stop_child().await;
                return Ok(());
            }

            let alive = match self.child.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(None)),
                None => false,
            };
            if !alive {
                self.child = None;
                let tail = self.error_tail();
                return Err(anyhow!(if tail.is_empty() {
                    "llama-server завершился при загрузке модели. Смотрите ./data/logs/llama-server.log"
                        .to_string()
                } else {
                    format!("llama-server завершился: {tail}")
                }));
            }

            if self.health(port).await {
                self.set_status(|s| s.phase = Phase::Ready);
                storage::append_log(
                    &self.paths.server_log(),
                    &format!("Сервер готов на порту {port}: {}", entry.name),
                );
                return Ok(());
            }

            if Instant::now() > deadline {
                self.stop_child().await;
                return Err(anyhow!("Таймаут загрузки модели (900 с)"));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn health(&self, port: u16) -> bool {
        let url = format!("http://127.0.0.1:{port}/health");
        match self.client.get(&url).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    #[allow(dead_code)]
    fn _push_log_used(&self) {}
}

fn spawn_reader<R>(
    stream: R,
    logs: Arc<Mutex<VecDeque<String>>>,
    errors: Arc<Mutex<VecDeque<String>>>,
    log_path: std::path::PathBuf,
)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            let is_error = lower.contains("error")
                || lower.contains("failed")
                || lower.contains("cannot")
                || lower.contains("exiting")
                || lower.contains("abort");
            if is_error {
                if let Ok(mut guard) = errors.lock() {
                    guard.push_back(line.clone());
                    while guard.len() > 40 {
                        guard.pop_front();
                    }
                }
            }
            if let Ok(mut guard) = logs.lock() {
                guard.push_back(line.clone());
                while guard.len() > LOG_CAPACITY {
                    guard.pop_front();
                }
            }
            storage::append_log(&log_path, &line);
        }
    });
}

fn pick_free_port(host: &str) -> Option<u16> {
    for _ in 0..16 {
        if let Ok(listener) = std::net::TcpListener::bind((host, 0)) {
            if let Ok(addr) = listener.local_addr() {
                let port = addr.port();
                drop(listener);
                if port != 0 {
                    return Some(port);
                }
            }
        }
    }
    None
}

/// Убирает `llama-server`, оставшийся от предыдущего аварийного запуска.
///
/// Без этого после падения GUI процесс продолжал бы держать модель в памяти.
fn kill_orphan(paths: &Paths) {
    let pid_file = paths.server_pid_file();
    let Ok(text) = std::fs::read_to_string(&pid_file) else {
        return;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        let _ = std::fs::remove_file(&pid_file);
        return;
    };

    #[cfg(windows)]
    {
        // taskkill по PID: завершит только наш llama-server, имя процесса не трогаем.
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = std::fs::remove_file(&pid_file);
    storage::append_log(
        &paths.server_log(),
        &format!("Убран осиротевший llama-server (pid {pid})"),
    );
}

/// Публичная уборка сироты: вызывается при старте CLI-команд и GUI.
pub fn cleanup_orphan(paths: &Paths) {
    kill_orphan(paths);
}
