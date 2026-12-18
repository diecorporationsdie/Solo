//! ONNX-рантаймы рядом с `solo.exe` — по аналогии с `llama/`.
//!
//! Рантаймы **не вшиваются в бинарник**: их кладут в папку `onxx/` рядом
//! с `solo.exe`, чтобы можно было копировать и обновлять отдельно.
//!
//! ```
//! onxx/
//! ├─ win-x64-cpu/     onnxruntime.dll, sherpa-onnx-c-api.dll, …
//! ├─ win-x64-cuda/    + onnxruntime_providers_cuda.dll
//! ├─ linux-x64-cpu/   libonnxruntime.so, libsherpa-onnx-c-api.so, …
//! └─ linux-x64-cuda/  + libonnxruntime_providers_cuda.so
//! ```
//!
//! Выбор автоматический: если в системе есть NVIDIA-драйвер и папка CUDA
//! заполнена — берём CUDA, иначе CPU. Пути ищутся и выше по дереву,
//! как у `llama/` (dev-запуск из `target/release`).

use std::path::{Path, PathBuf};

use crate::storage::Paths;

/// Папка с ONNX-рантаймами.
pub const ONNX_DIR: &str = "onxx";

/// Какой провайдер исполнения выбран.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Cpu,
    Cuda,
}

impl Provider {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Cuda => "CUDA (GPU)",
        }
    }

    fn folder(&self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
        }
    }
}

/// Найденный ONNX-рантайм.
#[derive(Debug, Clone)]
pub struct OnnxRuntime {
    /// Провайдер, который будет использован.
    pub provider: Provider,
    /// Папка с библиотеками.
    pub dir: PathBuf,
    /// Основная библиотека рантайма (проверка работоспособности).
    #[allow(dead_code)]
    pub library: PathBuf,
}

impl OnnxRuntime {
    /// Готова ли папка: есть основная библиотека и спутники.
    #[allow(dead_code)]
    pub fn is_ready(&self) -> bool {
        self.library.is_file()
    }

    /// Краткое описание для UI и логов.
    pub fn describe(&self) -> String {
        format!(
            "{} · {}",
            self.provider.label(),
            self.dir.display()
        )
    }
}

/// Имена библиотек для текущей ОС.
fn library_names() -> (&'static str, &'static str) {
    if cfg!(windows) {
        ("onnxruntime.dll", "sherpa-onnx-c-api.dll")
    } else if cfg!(target_os = "macos") {
        ("libonnxruntime.dylib", "libsherpa-onnx-c-api.dylib")
    } else {
        ("libonnxruntime.so", "libsherpa-onnx-c-api.so")
    }
}

/// Папка `onxx/` рядом с приложением (или выше — dev-запуск).
pub fn onnx_root(paths: &Paths) -> PathBuf {
    crate::storage::resolve_asset_dir(&paths.root, ONNX_DIR)
}

/// Имя платформенной подпапки: `win-x64`, `linux-x64`, `mac-arm64`…
pub fn platform_dir() -> String {
    let os = if cfg!(windows) {
        "win"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86"
    };
    format!("{os}-{arch}")
}

/// Папка рантайма для провайдера.
pub fn provider_dir(paths: &Paths, provider: Provider) -> PathBuf {
    onnx_root(paths).join(format!("{}-{}", platform_dir(), provider.folder()))
}

/// Есть ли NVIDIA-драйвер (тогда CUDA имеет смысл).
///
/// Проверяем самую дешёвую вещь: наличие `nvidia-smi` или ключевой DLL.
pub fn has_nvidia() -> bool {
    if cfg!(windows) {
        // nvcuda.dll есть только при установленном драйвере NVIDIA.
        std::path::Path::new(r"C:\Windows\System32\nvcuda.dll").is_file()
            || command_exists("nvidia-smi")
    } else if cfg!(target_os = "macos") {
        // CUDA на современных macOS не поддерживается.
        false
    } else {
        std::path::Path::new("/dev/nvidia0").exists() || command_exists("nvidia-smi")
    }
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(&exe).is_file())
}

/// Ищет рабочий ONNX-рантайм.
///
/// Порядок: желаемый провайдер (если папка заполнена), затем CPU,
/// затем CUDA как последний шанс. `None` — рантайма нет совсем.
pub fn detect(paths: &Paths) -> Option<OnnxRuntime> {
    let (main_lib, _) = library_names();
    let prefer_cuda = has_nvidia();

    let mut order = Vec::new();
    if prefer_cuda {
        order.push(Provider::Cuda);
    }
    order.push(Provider::Cpu);
    if !prefer_cuda {
        order.push(Provider::Cuda);
    }

    for provider in order {
        let dir = provider_dir(paths, provider);
        let library = dir.join(main_lib);
        if library.is_file() {
            return Some(OnnxRuntime {
                provider,
                dir,
                library,
            });
        }
    }
    None
}

/// Рантайм для конкретного провайдера, если он готов.
pub fn runtime_for(paths: &Paths, provider: Provider) -> Option<OnnxRuntime> {
    let (main_lib, _) = library_names();
    let dir = provider_dir(paths, provider);
    let library = dir.join(main_lib);
    if library.is_file() {
        Some(OnnxRuntime {
            provider,
            dir,
            library,
        })
    } else {
        None
    }
}

/// Какие рантаймы вообще лежат на диске (для настройки и диагностики).
pub fn available(paths: &Paths) -> Vec<OnnxRuntime> {
    [Provider::Cpu, Provider::Cuda]
        .into_iter()
        .filter_map(|provider| runtime_for(paths, provider))
        .collect()
}

/// Текстовая подсказка, что положить в `onxx/`, если рантайма нет.
pub fn install_hint() -> String {
    let (main_lib, _) = library_names();
    format!(
        "ONNX-рантайм не найден. Положите библиотеки в {ONNX_DIR}/{}-cpu/ (файл {main_lib} \
         и его спутники) — как папку llama/. Для GPU: {ONNX_DIR}/{}-cuda/.",
        platform_dir(),
        platform_dir()
    )
}

/// Проверяет, что в папке есть все обязательные библиотеки шерпы.
pub fn is_complete(dir: &Path) -> bool {
    let (main_lib, sherpa_lib) = library_names();
    dir.join(main_lib).is_file() && dir.join(sherpa_lib).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> Paths {
        let unique = format!(
            "solo-onnx-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        Paths {
            root: std::env::temp_dir().join(unique),
        }
    }

    #[test]
    fn platform_dir_has_os_and_arch() {
        let dir = platform_dir();
        assert!(dir.contains('-'), "формат: {{os}}-{{arch}}, получено {dir}");
        if cfg!(windows) {
            assert!(dir.starts_with("win-"));
        } else if cfg!(target_os = "macos") {
            assert!(dir.starts_with("mac-"));
        } else {
            assert!(dir.starts_with("linux-"));
        }
    }

    #[test]
    fn detect_returns_none_without_runtime() {
        let paths = temp_paths("empty");
        let _ = std::fs::create_dir_all(&paths.root);
        assert!(detect(&paths).is_none());
        assert!(available(&paths).is_empty());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn detect_finds_cpu_runtime() {
        let paths = temp_paths("cpu");
        let dir = provider_dir(&paths, Provider::Cpu);
        std::fs::create_dir_all(&dir).expect("папка");
        let (main_lib, sherpa_lib) = library_names();
        std::fs::write(dir.join(main_lib), b"x").expect("onnx");
        std::fs::write(dir.join(sherpa_lib), b"x").expect("sherpa");

        let found = detect(&paths).expect("рантайм найден");
        assert_eq!(found.provider, Provider::Cpu);
        assert!(found.is_ready());
        assert!(is_complete(&dir));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn runtime_for_checks_specific_provider() {
        let paths = temp_paths("specific");
        let cpu = provider_dir(&paths, Provider::Cpu);
        std::fs::create_dir_all(&cpu).expect("папка");
        std::fs::write(cpu.join(library_names().0), b"x").expect("lib");

        assert!(runtime_for(&paths, Provider::Cpu).is_some());
        assert!(runtime_for(&paths, Provider::Cuda).is_none());
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn incomplete_dir_is_rejected() {
        let paths = temp_paths("partial");
        let dir = provider_dir(&paths, Provider::Cpu);
        std::fs::create_dir_all(&dir).expect("папка");
        // Нет sherpa-библиотеки — рантайм не готов.
        std::fs::write(dir.join(library_names().0), b"x").expect("lib");
        assert!(!is_complete(&dir));
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn install_hint_mentions_folder_and_library() {
        let hint = install_hint();
        assert!(hint.contains(ONNX_DIR));
        assert!(hint.contains(library_names().0));
        assert!(hint.contains("cuda"));
    }

    #[test]
    fn describe_contains_provider_and_path() {
        let paths = temp_paths("describe");
        let dir = provider_dir(&paths, Provider::Cpu);
        std::fs::create_dir_all(&dir).expect("папка");
        std::fs::write(dir.join(library_names().0), b"x").expect("lib");
        let rt = runtime_for(&paths, Provider::Cpu).expect("есть");
        let text = rt.describe();
        assert!(text.contains("CPU"), "{text}");
        let _ = std::fs::remove_dir_all(&paths.root);
    }
}
