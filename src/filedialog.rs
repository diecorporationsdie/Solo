//! Выбор файлов через системный диалог — без внешних крейтов.
//!
//! На Windows используется стандартный `OpenFileDialog` через PowerShell,
//! на Linux — `zenity`/`kdialog`, на macOS — `osascript`. Если ничего нет,
//! возвращается пустой список: пользователь всё равно может перетащить файлы
//! в окно (drag&drop работает всегда).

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

/// Разбирает вывод утилиты: по одному пути на строку.
fn parse_lines(text: &str) -> Vec<std::path::PathBuf> {
    text.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .collect()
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

#[cfg(target_os = "linux")]
fn pick_linux() -> Vec<std::path::PathBuf> {
    // zenity (GNOME) — приоритет, затем kdialog (KDE).
    if let Ok(out) = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--multiple",
            "--separator=\n",
            "--title=Прикрепить файлы для Solo",
        ])
        .output()
    {
        if out.status.success() {
            let files = parse_lines(&String::from_utf8_lossy(&out.stdout));
            if !files.is_empty() {
                return files;
            }
        }
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            ".",
            "*",
            "--multiple",
            "--separate-output",
            "--title",
            "Прикрепить файлы для Solo",
        ])
        .output()
    {
        if out.status.success() {
            return parse_lines(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

#[cfg(target_os = "macos")]
fn pick_macos() -> Vec<std::path::PathBuf> {
    // AppleScript с multiple selections; пути разделяем переводом строки.
    let script = r#"set theFiles to choose file with prompt "Прикрепить файлы для Solo" with multiple selections allowed
set out to ""
repeat with f in theFiles
    set out to out & (POSIX path of f) & linefeed
end repeat
return out"#;

    if let Ok(out) = std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
    {
        if out.status.success() {
            return parse_lines(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paths_and_skips_junk() {
        let dir = std::env::temp_dir();
        let file = dir.join("solo_filedialog_test.txt");
        let _ = std::fs::write(&file, b"x");
        let text = format!("{}\n\n  {}  \n/no/such/file/xyz\n", file.display(), file.display());
        let files = parse_lines(&text);
        // Дубликаты допустимы, отсутствующие файлы — нет.
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|p| p.exists()));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn empty_output_gives_nothing() {
        assert!(parse_lines("").is_empty());
        assert!(parse_lines("   \n \n").is_empty());
    }
}