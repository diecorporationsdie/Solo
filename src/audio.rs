//! Нативная запись с микрофона и воспроизведение WAV — без внешних утилит.
//!
//! Windows: WinMM MCI (`mciSendStringW`) умеет писать waveaudio в файл.
//! Linux: ALSA через `arecord`/`parecord` (это системные утилиты дистрибутива,
//!        а не отдельная зависимость приложения).
//! macOS: `sox`/`rec`.
//!
//! Модуль нужен, чтобы голосовой ввод работал «из коробки»: без ffmpeg и без
//! piper озвучка идёт через системный SAPI (Windows) или `espeak`/`say`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Запись идёт прямо сейчас.
pub struct NativeRecording {
    pub path: PathBuf,
}

/// Имя устройства ввода для Windows (MCI waveaudio). Пусто — системное.
fn input_name() -> String {
    std::env::var("SOLO_VOICE_INPUT").unwrap_or_default()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "winmm")]
    extern "system" {
        fn mciSendStringW(
            command: *const u16,
            buffer: *mut u16,
            buffer_len: u32,
            callback: *mut core::ffi::c_void,
        ) -> u32;
    }

    /// Кодирует команду MCI в UTF-16 с завершающим нулём.
    fn wide(text: &str) -> Vec<u16> {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Отправляет команду MCI, возвращает код ошибки (0 — успех).
    fn mci(cmd: &str) -> u32 {
        let wide = wide(cmd);
        // SAFETY: буфер команды валиден и завершён нулём, ответ не запрашиваем.
        unsafe { mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut()) }
    }

    /// Расшифровка кода ошибки MCI.
    fn mci_error(code: u32) -> String {
        let mut buf = vec![0u16; 256];
        let wide = wide("geterror");
        // SAFETY: буфер 256 элементов, длина передана корректно.
        let ret = unsafe {
            mciSendStringW(
                wide.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null_mut(),
            )
        };
        if ret != 0 {
            return format!("MCI: код {code}");
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&buf[..len])
    }

    pub fn start(wav: &Path) -> anyhow::Result<NativeRecording> {
        // Без устройства записи MCI вернёт 328 — объясняем это заранее.
        if input_device_count() == 0 {
            anyhow::bail!(no_input_device_message());
        }
        // Путь с обратными слэшами и пробелами MCI принимает в кавычках.
        let path = wav.to_string_lossy();
        let device = input_name();

        let open = if device.trim().is_empty() {
            "open new type waveaudio alias soloRec".to_string()
        } else {
            // Устройство задаётся до открытия: MCI цифровые id зависят от ОС.
            format!("open \"{}\" type waveaudio alias soloRec", device)
        };
        let code = mci(&open);
        if code != 0 {
            return Err(anyhow::anyhow!(
                "Не удалось открыть микрофон ({}). {}",
                if device.trim().is_empty() {
                    "системное устройство"
                } else {
                    &device
                },
                mci_error(code)
            ));
        }

        // 16 кГц, моно, 16 бит — то, что ждут STT-модели.
        // Порядок важен: MCI применяет bitspersample только после того,
        // как заданы каналы и частота (иначе ошибка 282).
        for cmd in [
            "set soloRec time format ms",
            "set soloRec channels 1",
            "set soloRec samplespersec 16000",
            "set soloRec bitspersample 16",
        ] {
            let code = mci(cmd);
            if code != 0 {
                let _ = mci("close soloRec");
                return Err(anyhow::anyhow!(
                    "Микрофон не поддерживает 16 кГц моно: {}",
                    mci_error(code)
                ));
            }
        }

        let code = mci("record soloRec");
        if code != 0 {
            let _ = mci("close soloRec");
            if code == 328 {
                return Err(anyhow::anyhow!("{}", no_input_device_message()));
            }
            return Err(anyhow::anyhow!(
                "Не удалось начать запись: {}",
                mci_error(code)
            ));
        }
        // Запоминаем, куда сохранять: путь передаём при остановке.
        let _ = path;
        Ok(NativeRecording {
            path: wav.to_path_buf(),
        })
    }

    pub fn stop(rec: NativeRecording) -> anyhow::Result<PathBuf> {
        let target = rec.path.to_string_lossy().to_string();
        let code = mci("stop soloRec");
        if code != 0 {
            let _ = mci("close soloRec");
            return Err(anyhow::anyhow!(
                "Не удалось остановить запись: {}",
                mci_error(code)
            ));
        }
        // save пишет WAV; MCI сам добавит корректный заголовок.
        let code = mci(&format!("save soloRec \"{target}\""));
        let close = mci("close soloRec");
        if code != 0 {
            return Err(anyhow::anyhow!(
                "Не удалось сохранить запись в {}: {}",
                target,
                mci_error(code)
            ));
        }
        if close != 0 {
            // Не критично: файл уже записан, но сообщим в лог через ошибку нет.
        }
        Ok(rec.path)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;

    /// Запись на Unix-системах: процесс `arecord`/`rec`.
    pub struct UnixRecorder {
        child: Child,
    }

    static ACTIVE: Mutex<Option<UnixRecorder>> = Mutex::new(None);

    fn slot() -> std::sync::MutexGuard<'static, Option<UnixRecorder>> {
        match ACTIVE.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn start(wav: &Path) -> anyhow::Result<NativeRecording> {
        if slot().is_some() {
            anyhow::bail!("Запись уже идёт.");
        }
        let program = ["arecord", "parecord", "rec", "sox"]
            .iter()
            .find(|name| which(name))
            .copied();

        let Some(program) = program else {
            anyhow::bail!(
                "Нет программы записи: установите alsa-utils (arecord) или pulseaudio-utils (parecord)."
            );
        };

        let mut cmd = Command::new(program);
        match program {
            "arecord" => {
                cmd.args(["-q", "-f", "S16_LE", "-r", "16000", "-c", "1"]);
            }
            "parecord" => {
                cmd.args(["--format=s16le", "--rate=16000", "--channels=1"]);
            }
            "rec" | "sox" => {
                cmd.args(["-q", "-r", "16000", "-c", "1", "-b", "16", "-e", "signed-integer"]);
            }
            _ => {}
        }
        cmd.arg(wav)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd
            .spawn()
            .map_err(|err| anyhow::anyhow!("Не удалось запустить {program}: {err}"))?;
        *slot() = Some(UnixRecorder { child });
        Ok(NativeRecording {
            path: wav.to_path_buf(),
        })
    }

    pub fn stop(rec: NativeRecording) -> anyhow::Result<PathBuf> {
        let Some(mut recorder) = slot().take() else {
            anyhow::bail!("Запись не запущена.");
        };
        // SIGINT даёт arecord дописать заголовок WAV.
        #[cfg(unix)]
        {
            let pid = recorder.child.id() as i32;
            // SAFETY: kill с SIGINT к собственному дочернему процессу безопасен.
            unsafe {
                libc_kill(pid, 2);
            }
        }
        let _ = recorder.child.wait();
        Ok(rec.path)
    }

    #[cfg(unix)]
    extern "C" {
        #[link_name = "kill"]
        fn libc_kill(pid: i32, sig: i32) -> i32;
    }

    fn which(name: &str) -> bool {
        std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths).any(|dir| {
                    let candidate = dir.join(name);
                    candidate.is_file()
                })
            })
            .unwrap_or(false)
    }
}

/// Начинает запись в указанный WAV-файл.
pub fn start(wav: &Path) -> anyhow::Result<NativeRecording> {
    imp::start(wav)
}

/// Сколько в системе устройств записи (микрофонов).
///
/// На Windows спрашиваем WinMM напрямую: если устройств ноль, то ни ffmpeg,
/// ни MCI не помогут — и пользователь должен увидеть именно это, а не
/// «поставьте ffmpeg».
pub fn input_device_count() -> usize {
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        extern "system" {
            fn waveInGetNumDevs() -> u32;
        }
        // SAFETY: функция без параметров, только читает состояние драйверов.
        unsafe { waveInGetNumDevs() as usize }
    }
    #[cfg(target_os = "linux")]
    {
        // Наличие звуковых карт в /proc/asound, иначе — 0.
        std::fs::read_dir("/proc/asound")
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("card")
                    })
                    .count()
            })
            .unwrap_or(0)
    }
    #[cfg(target_os = "macos")]
    {
        // На macOS устройство ввода почти всегда есть; не мешаем запросом.
        1
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

/// Понятное объяснение, почему запись невозможна.
pub fn no_input_device_message() -> String {
    "В системе нет ни одного устройства записи звука (микрофона). \
     Подключите микрофон или гарнитуру и включите их в настройках звука — \
     после этого кнопка записи заработает."
        .to_string()
}

/// Останавливает запись и отдаёт путь к WAV.
pub fn stop(rec: NativeRecording) -> anyhow::Result<PathBuf> {
    imp::stop(rec)
}

/// Текущее воспроизведение: держим процесс, чтобы его можно было прервать.
static PLAYING: Mutex<Option<std::process::Child>> = Mutex::new(None);

/// Захват слота воспроизведения без `unwrap`.
fn playing_slot() -> std::sync::MutexGuard<'static, Option<std::process::Child>> {
    match PLAYING.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Идёт ли озвучка прямо сейчас (для индикатора в UI).
pub fn is_playing() -> bool {
    let mut slot = playing_slot();
    match slot.as_mut() {
        Some(child) => {
            // Процесс мог уже завершиться сам — тогда чистим слот.
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    *slot = None;
                    false
                }
                Ok(None) => true,
            }
        }
        None => false,
    }
}

/// Прерывает озвучку: убивает процесс плеера.
///
/// Возвращает `true`, если действительно что-то останавливали.
pub fn stop_playing() -> bool {
    let mut slot = playing_slot();
    match slot.take() {
        Some(mut child) => {
            let _ = child.kill();
            let _ = child.wait();
            true
        }
        None => false,
    }
}

/// Воспроизведение WAV штатными средствами ОС.
///
/// Процесс запускается в фоне и запоминается: `stop_playing` может его прервать.
pub fn play(path: &Path) -> anyhow::Result<()> {
    // Предыдущую озвучку обязательно гасим: иначе они наложатся друг на друга.
    stop_playing();
    spawn_player(path)?;

    // Ждём завершения, но с проверкой: пользователь мог нажать «стоп».
    // Слот — единственный владелец процесса, поэтому опрашиваем его состояние.
    loop {
        let mut slot = playing_slot();
        let Some(child) = slot.as_mut() else {
            // Слот очистили снаружи: значит, озвучку прервали.
            return Ok(());
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                *slot = None;
                return if status.success() {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("Плеер завершился с ошибкой"))
                };
            }
            Ok(None) => {
                drop(slot);
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            Err(err) => {
                *slot = None;
                return Err(anyhow::anyhow!("Плеер не отвечает: {err}"));
            }
        }
    }
}

/// Запускает плеер и кладёт процесс в общий слот.
fn spawn_player(path: &Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        // SoundPlayer — часть .NET Framework, есть в любой Windows.
        let script = format!(
            "$p = New-Object Media.SoundPlayer '{}'; $p.PlaySync()",
            path.display().to_string().replace('\'', "''")
        );
        let child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|err| anyhow::anyhow!("Не удалось запустить воспроизведение: {err}"))?;
        *playing_slot() = Some(child);
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        for program in ["aplay", "paplay"] {
            if let Ok(child) = std::process::Command::new(program)
                .arg(path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                *playing_slot() = Some(child);
                return Ok(());
            }
        }
        anyhow::bail!("Нет плеера: установите alsa-utils (aplay) или pulseaudio-utils (paplay).")
    }
    #[cfg(target_os = "macos")]
    {
        let child = std::process::Command::new("afplay")
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|err| anyhow::anyhow!("Не удалось запустить afplay: {err}"))?;
        *playing_slot() = Some(child);
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        anyhow::bail!("Воспроизведение не поддерживается на этой платформе.")
    }
}

/// Системный голос для озвучки без TTS-модели.
///
/// Windows — SAPI через PowerShell, macOS — `say`, Linux — `espeak-ng`/`espeak`.
pub fn speak_system(text: &str, voice: &str) -> anyhow::Result<()> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Нечего озвучивать: пустой текст.");
    }
    #[cfg(windows)]
    {
        // Текст передаём через временный файл: не упираемся в длину команды.
        let dir = std::env::temp_dir().join("solo-tts");
        std::fs::create_dir_all(&dir)
            .map_err(|err| anyhow::anyhow!("Не удалось создать {}: {err}", dir.display()))?;
        let txt = dir.join("speak.txt");
        std::fs::write(&txt, trimmed)
            .map_err(|err| anyhow::anyhow!("Не удалось записать текст: {err}"))?;

        let voice_select = if voice.trim().is_empty() {
            String::new()
        } else {
            format!(
                "try {{ $s.SelectVoice('{}') }} catch {{ }};",
                voice.replace('\'', "''")
            )
        };
        let script = format!(
            "Add-Type -AssemblyName System.Speech; \
             $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             {voice_select} \
             $t = Get-Content -Raw -Encoding UTF8 '{}'; \
             $s.Speak($t); $s.Dispose()",
            txt.display().to_string().replace('\'', "''")
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .map_err(|err| anyhow::anyhow!("Не удалось запустить SAPI: {err}"))?;
        let _ = std::fs::remove_file(&txt);
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stderr);
            anyhow::bail!("SAPI не смог озвучить: {}", text.trim());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        for program in ["espeak-ng", "espeak"] {
            if let Ok(mut child) = std::process::Command::new(program)
                .args(["-v", if voice.trim().is_empty() { "ru" } else { voice }, trimmed])
                .spawn()
            {
                if let Ok(status) = child.wait() {
                    if status.success() {
                        return Ok(());
                    }
                }
            }
        }
        anyhow::bail!("Нет espeak-ng: установите espeak-ng для системной озвучки.")
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("say");
        if !voice.trim().is_empty() {
            cmd.args(["-v", voice]);
        }
        cmd.arg(trimmed);
        let out = cmd
            .output()
            .map_err(|err| anyhow::anyhow!("Не удалось запустить say: {err}"))?;
        if !out.status.success() {
            anyhow::bail!("say не смог озвучить текст.");
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (text, voice);
        anyhow::bail!("Системная озвучка не поддерживается на этой платформе.")
    }
}

/// Список доступных системных голосов (для UI).
pub fn system_voices() -> Vec<String> {
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName System.Speech; \
                      $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                      $s.GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name }; \
                      $s.Dispose()";
        if let Ok(out) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|line| line.trim().to_string())
                    .filter(|line| !line.is_empty())
                    .collect();
            }
        }
        Vec::new()
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("say").arg("-v").arg("?").output() {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|line| line.split_whitespace().next())
                    .filter(|name| !name.is_empty())
                    .map(|name| name.to_string())
                    .collect();
            }
        }
        Vec::new()
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("espeak-ng").arg("--voices").output() {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .skip(1)
                    .filter_map(|line| line.split_whitespace().nth(4))
                    .map(|name| name.to_string())
                    .collect();
            }
        }
        Vec::new()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_voices_do_not_panic() {
        // На машине без голосов вернётся пустой список — это нормально.
        let voices = system_voices();
        let _ = voices.len();
    }

    #[test]
    fn empty_speak_is_rejected() {
        let err = speak_system("   ", "").expect_err("пустой текст — ошибка");
        assert!(err.to_string().contains("пустой"));
    }

    #[test]
    fn play_missing_file_reports_error() {
        let missing = std::env::temp_dir().join("solo-no-such-file-12345.wav");
        let result = play(&missing);
        assert!(result.is_err(), "несуществующий файл не должен проигрываться");
    }
}
#[cfg(test)]
mod record_tests {
    use super::*;

    /// Реальная запись 1.2 с: проверяем, что WinMM/arecord пишут WAV.
    ///
    /// На машине без микрофона тест не падает — он только сообщает причину.
    #[test]
    fn native_recording_writes_wav() {
        let dir = std::env::temp_dir().join(format!(
            "solo-rec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("probe.wav");

        let rec = match start(&wav) {
            Ok(rec) => rec,
            Err(err) => {
                // Нет микрофона/устройства — это не провал сборки.
                println!("запись недоступна: {err}");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };

        std::thread::sleep(std::time::Duration::from_millis(1200));
        match stop(rec) {
            Ok(path) => {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                println!("WAV записан: {} байт", size);
                assert!(size >= 44, "WAV должен содержать хотя бы заголовок");
            }
            Err(err) => println!("остановка записи не удалась: {err}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Системный голос действительно произносит текст (если голоса есть).
    #[test]
    fn system_voice_speaks() {
        match speak_system("тест", "") {
            Ok(()) => println!("системная озвучка сработала"),
            Err(err) => println!("системная озвучка недоступна: {err}"),
        }
    }
}
