//! Выбор файлов через системный диалог — без внешних крейтов.
//!
//! На Windows используется стандартный `OpenFileDialog` / `FolderBrowserDialog`
//! через PowerShell, на Linux — `zenity`/`kdialog`, на macOS — `osascript`.
//! Если ничего нет, возвращается пустой список: пользователь всё равно может
//! перетащить файлы в окно (drag&drop работает всегда).

/// Открывает системный диалог выбора файлов и возвращает выбранные пути.
///
/// Функция блокирующая: вызывайте её из отдельного потока.
pub fn pick_files() -> Vec<std::path::PathBuf> {
    #[cfg(windows)]
    {
        pick_windows()
    }
    #[cfg(target_os = "linux")]
    {
        pick_linux()
    }
    #[cfg(target_os = "macos")]
    {
        pick_macos()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Открывает системный диалог выбора **папки** — для workspace проекта.
///
/// Функция блокирующая: вызывайте её из отдельного потока.
pub fn pick_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        pick_dir_windows()
    }
    #[cfg(target_os = "linux")]
    {
        pick_dir_linux()
    }
    #[cfg(target_os = "macos")]
    {
        pick_dir_macos()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Разбирает вывод утилиты: по одному пути на строку.
fn parse_lines(text: &str) -> Vec<std::path::PathBuf> {
    text.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .collect()
}

/// Разбирает вывод в один путь к существующей папке.
fn parse_dir(text: &str) -> Option<std::path::PathBuf> {
    text.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(std::path::PathBuf::from)
        .find(|path| path.is_dir())
}

#[cfg(windows)]
fn pick_windows() -> Vec<std::path::PathBuf> {
    // OpenFileDialog с Multiselect: один вызов, любое число файлов.
    let script = r#"
Add-Type -AssemblyName System.Windows.Forms | Out-Null
$d = New-Object System.Windows.Forms.OpenFileDialog
$d.Multiselect = $true
$d.Title = 'Прикрепить файлы для Solo'
$d.Filter = 'Все файлы (*.*)|*.*|Текст и код (*.txt;*.md;*.rs;*.json;*.toml;*.log)|*.txt;*.md;*.rs;*.json;*.toml;*.log'
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
    $d.FileNames | ForEach-Object { Write-Output $_ }
}
"#;

    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            script,
        ])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            parse_lines(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

#[cfg(windows)]
fn pick_dir_windows() -> Option<std::path::PathBuf> {
    // FolderBrowserDialog: современный вид через UseDescriptionForTitle.
    let script = r#"
Add-Type -AssemblyName System.Windows.Forms | Out-Null
$d = New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description = 'Выберите рабочую папку проекта (workspace)'
$d.ShowNewFolderButton = $true
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
    Write-Output $d.SelectedPath
}
"#;

    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            script,
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_dir(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "linux")]
fn pick_linux() -> Vec<std::path::PathBuf> {
    // zenity (GNOME) — приоритет, затем kdialog (KDE).
    if let Ok(out) = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--multiple",
            "--separator",
            "\n",
            "--title=Прикрепить файлы",
        ])
        .output()
    {
        if out.status.success() {
            return parse_lines(&String::from_utf8_lossy(&out.stdout));
        }
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getopenfilename", ".", "*"])
        .output()
    {
        if out.status.success() {
            return parse_lines(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

#[cfg(target_os = "linux")]
fn pick_dir_linux() -> Option<std::path::PathBuf> {
    if let Ok(out) = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--directory",
            "--title=Рабочая папка проекта (workspace)",
        ])
        .output()
    {
        if out.status.success() {
            if let Some(path) = parse_dir(&String::from_utf8_lossy(&out.stdout)) {
                return Some(path);
            }
        }
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getexistingdirectory", "."])
        .output()
    {
        if out.status.success() {
            return parse_dir(&String::from_utf8_lossy(&out.stdout));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn pick_macos() -> Vec<std::path::PathBuf> {
    let script = r#"
set out to ""
set theFiles to (choose file with prompt "Прикрепить файлы" with multiple selections allowed)
repeat with f in theFiles
    set out to out & POSIX path of f & linefeed
end repeat
return out
"#;
    let output = std::process::Command::new("osascript")
        .args(["-e", script])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            parse_lines(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

#[cfg(target_os = "macos")]
fn pick_dir_macos() -> Option<std::path::PathBuf> {
    let script = r#"
set theFolder to (choose folder with prompt "Рабочая папка проекта (workspace)")
return POSIX path of theFolder
"#;
    let output = std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_dir(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lines_keeps_only_files() {
        let dir = std::env::temp_dir();
        let file = dir.join("solo-dialog-test.txt");
        std::fs::write(&file, b"x").expect("файл");

        let text = format!("{}\n\n  {}  \n", file.display(), file.display());
        let parsed = parse_lines(&text);
        assert!(!parsed.is_empty());
        assert!(parsed.iter().all(|p| p.is_file()));

        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn parse_dir_returns_existing_directory() {
        let dir = std::env::temp_dir();
        let text = format!("  {}  \n", dir.display());
        // temp_dir существует и является каталогом.
        assert!(parse_dir(&text).is_some());
    }

    #[test]
    fn parse_dir_ignores_files_and_missing() {
        let dir = std::env::temp_dir();
        let file = dir.join("solo-dialog-notdir.txt");
        std::fs::write(&file, b"x").expect("файл");

        assert!(parse_dir(&file.to_string_lossy()).is_none());
        assert!(parse_dir("/this/path/does/not/exist/anywhere").is_none());
        assert!(parse_dir("").is_none());

        let _ = std::fs::remove_file(&file);
    }
}