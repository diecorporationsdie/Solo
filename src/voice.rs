//! Голосовой ввод и синтез речи через внешние рантаймы.
//!
//! В проекте нет крейтов `ort`, `cpal` и `hound`, поэтому модуль не считает
//! ONNX сам: он управляет системными утилитами и внешними рантаймами.
//!
//! * запись — `ffmpeg` (Windows), `arecord`/`parecord` (Linux), `sox`/`rec` (macOS);
//! * распознавание (STT) — `tools/stt.py` через `python` либо `whisper-cli`;
//! * синтез (TTS) — `piper`, воспроизведение — штатный плеер ОС.
//!
//! Модели лежат портативно рядом с бинарником:
//! * `models_voice/voice_to_image/*.onnx` — STT (историческое имя папки);
//! * `models_voice/speach/*.onnx` — TTS.
//!
//! Отсутствие моделей, микрофона или утилит — это понятная ошибка в
//! `anyhow::Error`, а не паника: UI показывает её пользователю.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;

use crate::storage::{append_log, now_unix, resolve_asset_dir, Paths};

/// Папка с голосовыми моделями (ищется рядом с exe и выше по дереву).
const MODELS_DIR: &str = "models_voice";
/// Подпапка STT-моделей. Имя историческое, по факту здесь распознавание речи.
const STT_DIR: &str = "voice_to_image";
/// Подпапка TTS-моделей.
const TTS_DIR: &str = "speach";

/// Сколько символов максимум отдаём в один синтез.
const TTS_MAX_CHARS: usize = 2000;
/// Предел записи для record -d, секунды. Только Linux.
#[cfg(target_os = "linux")]
const RECORD_SECS: u32 = 60;
const STT_TIMEOUT: Duration = Duration::from_secs(120);
/// Таймаут синтеза речи.
const TTS_TIMEOUT: Duration = Duration::from_secs(300);
/// Таймаут воспроизведения WAV.
const PLAY_TIMEOUT: Duration = Duration::from_secs(300);
/// Сколько ждём корректного завершения рекордера после `stop_recording`.
const STOP_GRACE: Duration = Duration::from_millis(1500);

/// Сообщение об отсутствии средств записи (Windows/Linux/прочие).
const REC_UNAVAILABLE: &str = "Запись с микрофона недоступна: не найдено ffmpeg/arecord. \
     Установите ffmpeg или используйте текстовый ввод.";
/// То же для macOS.
#[allow(dead_code)]
const REC_UNAVAILABLE_MAC: &str = "Запись с микрофона недоступна: не найдено sox/rec. \
     Установите sox (brew install sox) или используйте текстовый ввод.";

/// Доступные голосовые модели (сканирование `models_voice/`).
#[derive(Debug, Clone, Default)]
pub struct VoiceModels {
    /// STT-модели: `models_voice/voice_to_image/*.onnx`.
    pub stt: Vec<PathBuf>,
    /// TTS-модели: `models_voice/speach/*.onnx`.
    pub tts: Vec<PathBuf>,
}

impl VoiceModels {
    /// Сканирует `models_voice/`. Отсутствие папок — не ошибка, а пустые списки.
    pub fn scan(paths: &Paths) -> Self {
        let base = resolve_asset_dir(&paths.root, MODELS_DIR);
        Self {
            stt: files_with_ext(&base.join(STT_DIR), "onnx"),
            tts: files_with_ext(&base.join(TTS_DIR), "onnx"),
        }
    }

    /// Есть ли хоть одна модель распознавания речи.
    pub fn has_stt(&self) -> bool {
        !self.stt.is_empty()
    }

    /// Есть ли хоть одна модель синтеза речи.
    pub fn has_tts(&self) -> bool {
        !self.tts.is_empty()
    }
}

/// Состояние голосовой подсистемы для UI.
#[derive(Debug, Clone, Default)]
pub struct VoiceStatus {
    /// Идёт ли запись с микрофона.
    pub recording: bool,
    /// Что происходит / текст ошибки для статусной строки.
    pub message: Option<String>,
    /// Сообщение является ошибкой (красный индикатор в UI).
    pub is_error: bool,
}

/// Запущенная запись: процесс рекордера и файл, в который он пишет.
struct Recording {
    child: Child,
    /// stdin нужен `ffmpeg`: символ `q` завершает его штатно, с корректным WAV.
    stdin: Option<std::process::ChildStdin>,
    path: PathBuf,
    /// Можно ли остановить запись мягко (через stdin), а не убийством.
    graceful: bool,
}

/// Общее состояние записи. `Option`, потому что запись либо идёт, либо нет.
static RECORDING: Mutex<Option<Recording>> = Mutex::new(None);

/// Захват глобального состояния записи без `unwrap`: отравленный мьютекс
/// всё равно отдаёт данные — паниковать из-за этого незачем.
fn recording_slot() -> MutexGuard<'static, Option<Recording>> {
    match RECORDING.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Готовая команда записи для конкретной ОС.
struct RecorderCmd {
    program: PathBuf,
    args: Vec<OsString>,
    /// Пометка для лога: чем и с каким устройством пишем.
    note: String,
    graceful: bool,
}

/// Запись с микрофона в WAV-файл. Возвращает путь к файлу.
///
/// Процесс рекордера живёт в фоне; `stop_recording` завершает его и отдаёт путь.
pub fn start_recording(paths: &Paths) -> anyhow::Result<PathBuf> {
    let mut slot = recording_slot();
    if slot.is_some() {
        anyhow::bail!("Запись уже идёт: сначала остановите текущую.");
    }

    let dir = voice_dir(paths);
    ensure_dir(&dir)?;
    let wav = dir.join(format!("rec-{}.wav", now_unix()));
    let recorder = pick_recorder(&wav)?;

    // stderr рекордера — в файл рядом: иначе непонятно, почему запись пустая.
    let stderr_path = dir.join("recorder.log");
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut child = Command::new(&recorder.program)
        .args(&recorder.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .map_err(|err| {
            anyhow::anyhow!(
                "Не удалось запустить {}: {err}",
                recorder.program.display()
            )
        })?;

    // «Нет микрофона» выясняется за доли секунды: не отдаём UI битый WAV.
    std::thread::sleep(Duration::from_millis(200));
    if let Ok(Some(status)) = child.try_wait() {
        let reason = recorder_failure(&stderr_path);
        let _ = std::fs::remove_file(&wav);
        anyhow::bail!(
            "Рекордер завершился сразу, запись не начата ({status}). {reason}"
        );
    }

    // stdin забираем в состояние: `ffmpeg` завершается по `q` корректно.
    let stdin = child.stdin.take();
    *slot = Some(Recording {
        child,
        stdin,
        path: wav.clone(),
        graceful: recorder.graceful,
    });
    drop(slot);

    log_event(
        paths,
        &format!("запись: {} ({})", wav.display(), recorder.note),
    );
    Ok(wav)
}

/// Останавливает запись и возвращает путь к WAV-файлу.
pub fn stop_recording() -> anyhow::Result<PathBuf> {
    let mut slot = recording_slot();
    let Some(mut rec) = slot.take() else {
        anyhow::bail!("Запись с микрофона не запущена.");
    };
    drop(slot);

    if rec.graceful {
        // ffmpeg: сначала просим закончить по-хорошему, чтобы WAV был валидным.
        if let Some(mut stdin) = rec.stdin.take() {
            let _ = stdin.write_all(b"q");
            let _ = stdin.flush();
        }
        let deadline = std::time::Instant::now() + STOP_GRACE;
        loop {
            match rec.child.try_wait() {
                Ok(Some(_)) => return finish_recording(rec.path),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => break,
            }
        }
    }

    let _ = rec.child.kill();
    let _ = rec.child.wait();
    finish_recording(rec.path)
}

/// Проверяет, что рекордер действительно записал непустой WAV.
fn finish_recording(path: PathBuf) -> anyhow::Result<PathBuf> {
    let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    // 44 байта — минимальный WAV-заголовок, меньше быть не может.
    if size <= 44 {
        let _ = std::fs::remove_file(&path);
        anyhow::bail!(
            "Запись пуста: микрофон не найден или нет доступа к нему. \
             Проверьте устройство ввода в системе."
        );
    }
    Ok(path)
}

/// Последняя строка `recorder.log` — обычно там причина отказа устройства.
fn recorder_failure(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let line = last_line(&text);
    if line == "причина не сообщена" {
        "Причина не сообщена, подробности: {}".to_string() + &log.display().to_string()
    } else {
        format!("Причина: {line}")
    }
}

/// Распознавание речи: WAV -> текст. Внешняя утилита + ONNX-модель.
pub fn transcribe(paths: &Paths, wav: &Path) -> anyhow::Result<String> {
    let models = VoiceModels::scan(paths);
    let Some(model) = models.stt.first() else {
        anyhow::bail!(
            "STT-модель не найдена в {MODELS_DIR}/{STT_DIR}/: положите файл *.onnx \
             или используйте текстовый ввод."
        );
    };
    if !wav.is_file() {
        anyhow::bail!("Аудиофайл для распознавания не найден: {}", wav.display());
    }
    let model_name = model
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("модель");

    // Вариант 1: внешний runner `tools/stt.py` — он сам делает ONNX-инференс.
    let script = paths.tools_dir().join("stt.py");
    if script.is_file() {
        if let Some(python) = find_in_path("python").or_else(|| find_in_path("python3")) {
            log_event(
                paths,
                &format!("STT: {model_name} через tools/stt.py ({})", python.display()),
            );
            let args = vec![os_arg(&script), arg("--model"), os_arg(model), arg("--audio"), os_arg(wav)];
            let out = run_output(&python, args, STT_TIMEOUT)?;
            ensure_ok("tools/stt.py завершился с ошибкой", &out)?;
            let text = clean_stt_output(&String::from_utf8_lossy(&out.stdout));
            if !text.is_empty() {
                return Ok(text);
            }
            anyhow::bail!("Распознавание не дало текста: речь не найдена или микрофон молчит.");
        }
    }

    // Вариант 2: whisper.cpp. Ему нужен ggml-бинарь (*.bin), а не ONNX.
    if let (Some(cli), Some(ggml)) = (find_whisper_cli(paths), find_ggml_model(paths)) {
        log_event(
            paths,
            &format!(
                "STT: {model_name} через whisper.cpp ({})",
                ggml.display()
            ),
        );
        let args = vec![
            arg("-m"),
            os_arg(&ggml),
            arg("-f"),
            os_arg(wav),
            arg("-nt"),
            arg("-l"),
            arg("auto"),
        ];
        let out = run_output(&cli, args, STT_TIMEOUT)?;
        ensure_ok("whisper-cli завершился с ошибкой", &out)?;
        let text = clean_stt_output(&String::from_utf8_lossy(&out.stdout));
        if !text.is_empty() {
            return Ok(text);
        }
        anyhow::bail!("whisper.cpp не распознал речь: пустой результат.");
    }

    anyhow::bail!(
        "STT-модель найдена ({model_name}), но нет рантайма для ONNX. \
         Установите whisper.cpp (whisper-cli) и положите ggml-модель *.bin рядом \
         либо добавьте внешний runner tools/stt.py."
    )
}

/// Синтез речи: текст -> WAV, затем воспроизведение.
pub fn speak(paths: &Paths, text: &str) -> anyhow::Result<()> {
    let models = VoiceModels::scan(paths);
    let Some(model) = models.tts.first() else {
        anyhow::bail!("TTS-модель не найдена в {MODELS_DIR}/{TTS_DIR}/: положите файл *.onnx.");
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Нечего озвучивать: пустой текст.");
    }

    let (spoken, truncated) = truncate_for_tts(trimmed, TTS_MAX_CHARS);
    if truncated {
        log_event(
            paths,
            &format!("TTS: текст обрезан до {TTS_MAX_CHARS} символов"),
        );
    }

    let Some(piper) = find_piper(paths) else {
        anyhow::bail!(
            "Нет piper для ONNX-TTS: положите piper рядом с solo.exe, в tools/ или в PATH."
        );
    };

    let dir = voice_dir(paths);
    ensure_dir(&dir)?;
    let wav = dir.join(format!("tts-{}.wav", now_unix()));
    log_event(
        paths,
        &format!(
            "TTS: синтез {}, {} символов",
            model.display(),
            spoken.chars().count()
        ),
    );

    let args = vec![
        arg("--model"),
        os_arg(model),
        arg("--output_file"),
        os_arg(&wav),
    ];
    let out = run_with_stdin(&piper, args, format!("{spoken}\n"), TTS_TIMEOUT)?;
    ensure_ok("piper не смог синтезировать речь", &out)?;
    if !wav.is_file() {
        anyhow::bail!("piper отработал, но файл {} не создан.", wav.display());
    }

    match play_wav(&wav) {
        Ok(()) => {
            log_event(paths, "TTS: воспроизведение завершено");
            let _ = std::fs::remove_file(&wav);
            Ok(())
        }
        Err(err) => {
            log_event(paths, &format!("TTS: воспроизведение не удалось: {err}"));
            Err(err.context(format!("WAV сохранён: {}", wav.display())))
        }
    }
}

/// Пишет событие в `data/logs/voice.log`, никогда не падая.
pub fn log_event(paths: &Paths, msg: &str) {
    append_log(&paths.logs_dir().join("voice.log"), msg);
}

/// Папка для временных WAV: `data/voice/`.
fn voice_dir(paths: &Paths) -> PathBuf {
    paths.data_dir().join("voice")
}

/// Создаёт папку с человекочитаемой ошибкой.
fn ensure_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)
        .map_err(|err| anyhow::anyhow!("Не удалось создать {}: {err}", dir.display()))
}

/// Файлы с нужным расширением в папке (без рекурсии), по алфавиту.
fn files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let matches = path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(ext));
        if matches {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Строковый аргумент процесса как `OsString`: флаги и пути должны лежать
/// в одном векторе, а пути не обязаны быть валидным UTF-8.
fn arg(value: &str) -> OsString {
    OsString::from(value)
}

/// Путь как `OsString` — аргументы процессов не обязаны быть UTF-8.
fn os_arg(path: &Path) -> OsString {
    path.as_os_str().to_os_string()
}

/// Имена файлов-кандидатов утилиты с учётом расширений ОС.
fn tool_candidates(name: &str) -> Vec<String> {
    let mut out = vec![name.to_string()];
    // На Windows утилиты почти всегда лежат с расширением.
    if cfg!(windows) && !name.contains('.') {
        out.push(format!("{name}.exe"));
        out.push(format!("{name}.bat"));
        out.push(format!("{name}.cmd"));
    }
    out
}

/// Ищет утилиту в `PATH`. `None` — «не найдено», без паники.
fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.trim().is_empty() {
        return None;
    }
    let candidates = tool_candidates(name);
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate in &candidates {
            let path = dir.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Ищет утилиту в конкретных папках (портативная раскладка: рядом с exe, `tools/`).
fn find_in_dirs(name: &str, dirs: &[&Path]) -> Option<PathBuf> {
    let candidates = tool_candidates(name);
    for dir in dirs {
        for candidate in &candidates {
            let path = dir.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Ищет `piper` (ONNX-TTS) в `PATH`, `tools/`, рядом с моделями и с exe.
fn find_piper(paths: &Paths) -> Option<PathBuf> {
    let base = resolve_asset_dir(&paths.root, MODELS_DIR);
    let tools_dir = paths.tools_dir();
    if let Some(found) = find_in_path("piper") {
        return Some(found);
    }
    find_in_dirs(
        "piper",
        &[
            tools_dir.as_path(),
            paths.root.as_path(),
            base.join(TTS_DIR).as_path(),
        ],
    )
}

/// Ищет `whisper-cli` / `whisper` из whisper.cpp.
fn find_whisper_cli(paths: &Paths) -> Option<PathBuf> {
    let tools_dir = paths.tools_dir();
    for name in ["whisper-cli", "whisper"] {
        if let Some(found) = find_in_path(name) {
            return Some(found);
        }
        if let Some(found) = find_in_dirs(name, &[tools_dir.as_path(), paths.root.as_path()]) {
            return Some(found);
        }
    }
    None
}

/// Ищет ggml-модель whisper.cpp (`*.bin`) в папке STT.
fn find_ggml_model(paths: &Paths) -> Option<PathBuf> {
    let base = resolve_asset_dir(&paths.root, MODELS_DIR);
    files_with_ext(&base.join(STT_DIR), "bin").into_iter().next()
}

/// Собирает команду записи под текущую ОС.
fn pick_recorder(wav: &Path) -> anyhow::Result<RecorderCmd> {
    #[cfg(windows)]
    {
        pick_windows(wav)
    }
    #[cfg(target_os = "linux")]
    {
        pick_linux(wav)
    }
    #[cfg(target_os = "macos")]
    {
        pick_macos(wav)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = wav;
        anyhow::bail!("{REC_UNAVAILABLE}")
    }
}

#[cfg(windows)]
fn pick_windows(wav: &Path) -> anyhow::Result<RecorderCmd> {
    // Вне крейтов cpal остаётся ffmpeg с DirectShow-устройством.
    let Some(ffmpeg) = find_in_path("ffmpeg") else {
        anyhow::bail!("{REC_UNAVAILABLE}");
    };
    // Имя устройства DirectShow можно переопределить, если «default» не подошло.
    let device = std::env::var("SOLO_VOICE_INPUT").unwrap_or_else(|_| "default".to_string());
    let args = vec![
        arg("-y"),
        arg("-hide_banner"),
        arg("-loglevel"),
        arg("error"),
        arg("-f"),
        arg("dshow"),
        arg("-i"),
        arg(&format!("audio={device}")),
        arg("-ar"),
        arg("16000"),
        arg("-ac"),
        arg("1"),
        arg("-c:a"),
        arg("pcm_s16le"),
        os_arg(wav),
    ];
    Ok(RecorderCmd {
        program: ffmpeg,
        args,
        note: format!("ffmpeg dshow audio={device}"),
        graceful: true,
    })
}

#[cfg(target_os = "linux")]
fn pick_linux(wav: &Path) -> anyhow::Result<RecorderCmd> {
    if let Some(arecord) = find_in_path("arecord") {
        let args = vec![
            arg("-q"),
            arg("-f"),
            arg("S16_LE"),
            arg("-r"),
            arg("16000"),
            arg("-c"),
            arg("1"),
            arg("-d"),
            arg(&RECORD_SECS.to_string()),
            os_arg(wav),
        ];
        return Ok(RecorderCmd {
            program: arecord,
            args,
            note: format!("arecord {RECORD_SECS} с"),
            graceful: false,
        });
    }
    if let Some(parecord) = find_in_path("parecord") {
        let args = vec![
            arg("--format=s16le"),
            arg("--rate=16000"),
            arg("--channels=1"),
            arg("--file"),
            os_arg(wav),
        ];
        return Ok(RecorderCmd {
            program: parecord,
            args,
            note: "parecord".to_string(),
            graceful: false,
        });
    }
    anyhow::bail!("{REC_UNAVAILABLE}")
}

#[cfg(target_os = "macos")]
fn pick_macos(wav: &Path) -> anyhow::Result<RecorderCmd> {
    if let Some(rec) = find_in_path("rec") {
        let args = vec![
            arg("-q"),
            arg("-r"),
            arg("16000"),
            arg("-c"),
            arg("1"),
            arg("-b"),
            arg("16"),
            os_arg(wav),
        ];
        return Ok(RecorderCmd {
            program: rec,
            args,
            note: "rec (sox)".to_string(),
            graceful: false,
        });
    }
    if let Some(sox) = find_in_path("sox") {
        let args = vec![
            arg("-d"),
            arg("-r"),
            arg("16000"),
            arg("-c"),
            arg("1"),
            arg("-b"),
            arg("16"),
            os_arg(wav),
        ];
        return Ok(RecorderCmd {
            program: sox,
            args,
            note: "sox -d".to_string(),
            graceful: false,
        });
    }
    anyhow::bail!("{REC_UNAVAILABLE_MAC}")
}

/// Воспроизводит WAV штатным плеером ОС.
fn play_wav(wav: &Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        play_windows(wav)
    }
    #[cfg(target_os = "linux")]
    {
        play_linux(wav)
    }
    #[cfg(target_os = "macos")]
    {
        play_macos(wav)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = wav;
        anyhow::bail!("Воспроизведение WAV на этой платформе не поддерживается.")
    }
}

#[cfg(windows)]
fn play_windows(wav: &Path) -> anyhow::Result<()> {
    let Some(player) = find_in_path("powershell") else {
        anyhow::bail!("Не найден powershell для воспроизведения WAV.");
    };
    // В одинарных кавычках PowerShell экранируются удвоением.
    let escaped = wav.display().to_string().replace('\'', "''");
    let script = format!("(New-Object Media.SoundPlayer '{escaped}').PlaySync()");
    let args = vec![
        arg("-NoProfile"),
        arg("-NonInteractive"),
        arg("-Command"),
        arg(&script),
    ];
    let out = run_output(&player, args, PLAY_TIMEOUT)?;
    ensure_ok("Не удалось воспроизвести ответ", &out)
}

#[cfg(target_os = "linux")]
fn play_linux(wav: &Path) -> anyhow::Result<()> {
    if let Some(aplay) = find_in_path("aplay") {
        let args = vec![arg("-q"), os_arg(wav)];
        let out = run_output(&aplay, args, PLAY_TIMEOUT)?;
        return ensure_ok("aplay не смог воспроизвести WAV", &out);
    }
    if let Some(paplay) = find_in_path("paplay") {
        let out = run_output(&paplay, vec![os_arg(wav)], PLAY_TIMEOUT)?;
        return ensure_ok("paplay не смог воспроизвести WAV", &out);
    }
    if let Some(ffplay) = find_in_path("ffplay") {
        let args = vec![
            arg("-nodisp"),
            arg("-autoexit"),
            arg("-loglevel"),
            arg("quiet"),
            os_arg(wav),
        ];
        let out = run_output(&ffplay, args, PLAY_TIMEOUT)?;
        return ensure_ok("ffplay не смог воспроизвести WAV", &out);
    }
    anyhow::bail!(
        "Не найдено средство воспроизведения WAV: установите aplay (alsa-utils), \
         paplay или ffplay."
    )
}

#[cfg(target_os = "macos")]
fn play_macos(wav: &Path) -> anyhow::Result<()> {
    let Some(player) = find_in_path("afplay") else {
        anyhow::bail!("Не найден afplay для воспроизведения WAV.");
    };
    let out = run_output(&player, vec![os_arg(wav)], PLAY_TIMEOUT)?;
    ensure_ok("afplay не смог воспроизвести WAV", &out)
}

/// Запускает утилиту и ждёт её вывода, но не дольше `timeout`.
///
/// `Command::output()` блокирующий, поэтому он живёт в отдельном потоке, а
/// основной поток ограничен `recv_timeout` — UI не зависает навсегда.
fn run_output(
    program: &Path,
    args: Vec<OsString>,
    timeout: Duration,
) -> anyhow::Result<std::process::Output> {
    let (tx, rx) = mpsc::channel();
    let program_owned = program.to_path_buf();
    std::thread::spawn(move || {
        let result = Command::new(&program_owned)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        let _ = tx.send(result);
    });
    await_output(rx, program, timeout)
}

/// Как `run_output`, но текст подаётся утилите на stdin (`piper`).
fn run_with_stdin(
    program: &Path,
    args: Vec<OsString>,
    input: String,
    timeout: Duration,
) -> anyhow::Result<std::process::Output> {
    let (tx, rx) = mpsc::channel();
    let program_owned = program.to_path_buf();
    std::thread::spawn(move || {
        let mut child = match Command::new(&program_owned)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                let _ = tx.send(Err(err));
                return;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(err) = stdin.write_all(input.as_bytes()) {
                let _ = tx.send(Err(err));
                let _ = child.kill();
                return;
            }
        }
        let result = child.wait_with_output();
        let _ = tx.send(result);
    });
    await_output(rx, program, timeout)
}

/// Ждёт результат из потока-обёртки с таймаутом.
fn await_output(
    rx: mpsc::Receiver<std::io::Result<std::process::Output>>,
    program: &Path,
    timeout: Duration,
) -> anyhow::Result<std::process::Output> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(err)) => anyhow::bail!("Не удалось запустить {}: {err}", program.display()),
        Err(_) => anyhow::bail!(
            "{} не ответил за {} с: утилита остановлена по таймауту.",
            program.display(),
            timeout.as_secs()
        ),
    }
}

/// Превращает неуспешный код возврата в понятную ошибку с хвостом stderr.
fn ensure_ok(what: &str, out: &std::process::Output) -> anyhow::Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    anyhow::bail!("{what}: {}", last_line(&stderr))
}

/// Последняя непустая строка вывода — обычно там и есть причина сбоя.
fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "причина не сообщена".to_string())
}

/// Чистит вывод STT: убирает служебные строки whisper и склеивает текст.
fn clean_stt_output(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with("whisper_"))
        .filter(|line| !line.starts_with("main:"))
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// Обрезает слишком длинный текст для TTS. Возвращает (текст, была ли обрезка).
fn truncate_for_tts(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    let cut: String = text.chars().take(max_chars).collect();
    (format!("{cut}…"), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Уникальный временный корень: тесты идут параллельно.
    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "solo_voice_{tag}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("временный каталог");
        dir
    }

    fn empty_voice_root(tag: &str) -> (PathBuf, Paths) {
        let root = temp_root(tag);
        std::fs::create_dir_all(root.join("models_voice")).expect("models_voice");
        let paths = Paths { root: root.clone() };
        (root, paths)
    }

    #[test]
    fn scan_empty_dir_has_no_models() {
        let (root, paths) = empty_voice_root("scan_empty");
        let models = VoiceModels::scan(&paths);
        assert!(models.stt.is_empty());
        assert!(models.tts.is_empty());
        assert!(!models.has_stt());
        assert!(!models.has_tts());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_finds_onnx_and_ignores_other_files() {
        let (root, paths) = empty_voice_root("scan_onnx");
        let stt = root.join("models_voice").join("voice_to_image");
        let tts = root.join("models_voice").join("speach");
        std::fs::create_dir_all(&stt).expect("stt dir");
        std::fs::create_dir_all(&tts).expect("tts dir");
        std::fs::create_dir_all(stt.join("nested")).expect("nested dir");
        std::fs::write(stt.join("model.onnx"), b"onnx").expect("stt model");
        std::fs::write(stt.join("readme.txt"), b"text").expect("txt");
        std::fs::write(stt.join("nested").join("deep.onnx"), b"onnx").expect("nested");
        std::fs::write(tts.join("voice.onnx"), b"onnx").expect("tts model");

        let models = VoiceModels::scan(&paths);
        assert!(models.has_stt());
        assert!(models.has_tts());
        // .txt и вложенная папка не считаются моделями.
        assert_eq!(models.stt.len(), 1);
        assert!(models.stt[0].ends_with("model.onnx"));
        assert_eq!(models.tts.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn transcribe_without_models_reports_stt() {
        let (root, paths) = empty_voice_root("transcribe_missing");
        let wav = root.join("rec-1.wav");
        std::fs::write(&wav, b"RIFF").expect("dummy wav");
        let err = transcribe(&paths, &wav).expect_err("без моделей должна быть ошибка");
        let text = err.to_string().to_lowercase();
        assert!(
            text.contains("stt") || text.contains("модел"),
            "неожиданный текст ошибки: {text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn speak_without_tts_models_reports_tts() {
        let (root, paths) = empty_voice_root("speak_missing");
        let err = speak(&paths, "привет").expect_err("без TTS должна быть ошибка");
        let text = err.to_string().to_lowercase();
        assert!(
            text.contains("tts") || text.contains("модел"),
            "неожиданный текст ошибки: {text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn log_event_writes_voice_log() {
        let (root, paths) = empty_voice_root("log_event");
        log_event(&paths, "голосовой тест записи");
        let log = paths.logs_dir().join("voice.log");
        let text = std::fs::read_to_string(&log).expect("voice.log");
        assert!(text.contains("голосовой тест записи"), "лог: {text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_in_path_returns_none_for_absent_tool() {
        assert!(find_in_path("solo_voice_definitely_absent_tool_9f3a").is_none());
        assert!(find_in_path("").is_none());
    }

    #[test]
    fn long_text_is_truncated_for_tts() {
        let short = "короткая фраза";
        let (kept, cut) = truncate_for_tts(short, TTS_MAX_CHARS);
        assert_eq!(kept, short);
        assert!(!cut);

        let long = "а".repeat(TTS_MAX_CHARS + 500);
        let (trimmed, cut) = truncate_for_tts(&long, TTS_MAX_CHARS);
        assert!(cut);
        assert_eq!(trimmed.chars().count(), TTS_MAX_CHARS + 1);
        assert!(trimmed.ends_with('…'));
    }

    #[test]
    fn stt_output_cleaning_drops_whisper_noise() {
        let raw = "whisper_init_from_file: loading model\nmain: processing\n  привет мир  \n\n";
        assert_eq!(clean_stt_output(raw), "привет мир");
    }
}
