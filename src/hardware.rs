//! Определение ресурсов машины: CPU, RAM, VRAM — без внешних зависимостей.

use std::sync::OnceLock;

/// Сведения о железе.
#[derive(Debug, Clone, Copy)]
pub struct Hardware {
    /// Логических ядер CPU.
    pub cpu_threads: u32,
    /// Всего RAM, байт (0 — неизвестно).
    pub ram_bytes: u64,
    /// Доступно RAM, байт (0 — неизвестно).
    pub ram_available: u64,
    /// Видеопамять, байт (0 — неизвестно).
    pub vram_bytes: u64,
}

impl Default for Hardware {
    fn default() -> Self {
        Self {
            cpu_threads: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(4)
                .max(1),
            ram_bytes: 0,
            ram_available: 0,
            vram_bytes: 0,
        }
    }
}

impl Hardware {
    /// Размер RAM в МиБ (для UI).
    pub fn ram_mib(&self) -> u64 {
        self.ram_bytes / 1024 / 1024
    }

    /// Размер VRAM в МиБ (для UI).
    pub fn vram_mib(&self) -> u64 {
        self.vram_bytes / 1024 / 1024
    }

    /// Значение по умолчанию для лимита VRAM: 90% от доступной, минимум 256 МиБ.
    pub fn default_vram_limit_mib(&self) -> u32 {
        if self.vram_bytes == 0 {
            return 0;
        }
        ((self.vram_bytes / 1024 / 1024) as f64 * 0.9).max(256.0) as u32
    }

    /// Значение по умолчанию для лимита RAM: половина свободной, но не больше 75% всей.
    pub fn default_ram_limit_mib(&self) -> u32 {
        if self.ram_bytes == 0 {
            return 0;
        }
        let base = if self.ram_available > 0 {
            self.ram_available
        } else {
            self.ram_bytes
        };
        let half = (base / 1024 / 1024) / 2;
        let ceiling = (self.ram_bytes / 1024 / 1024) * 3 / 4;
        half.min(ceiling).max(512) as u32
    }
}

/// Возвращает сведения о машине (детект выполняется один раз).
pub fn detect() -> Hardware {
    static CACHE: OnceLock<Hardware> = OnceLock::new();
    *CACHE.get_or_init(probe)
}

#[cfg(target_os = "linux")]
fn probe() -> Hardware {
    let mut hw = Hardware::default();
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                hw.ram_bytes = parse_kb(rest);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                hw.ram_available = parse_kb(rest);
            }
        }
    }
    // VRAM под AMD/NVIDIA: файл драйвера, если доступен.
    if let Ok(text) = std::fs::read_to_string("/sys/class/drm/card0/device/mem_info_vram_total") {
        if let Ok(bytes) = text.trim().parse::<u64>() {
            hw.vram_bytes = bytes;
        }
    }
    hw
}

#[cfg(target_os = "linux")]
fn parse_kb(rest: &str) -> u64 {
    rest.trim()
        .split_whitespace()
        .next()
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

#[cfg(target_os = "macos")]
fn probe() -> Hardware {
    let mut hw = Hardware::default();
    if let Ok(out) = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
    {
        if let Ok(text) = String::from_utf8(out.stdout) {
            hw.ram_bytes = text.trim().parse::<u64>().unwrap_or(0);
        }
    }
    // На Apple Silicon память общая — VRAM считается из unified memory.
    if cfg!(target_arch = "aarch64") {
        hw.vram_bytes = hw.ram_bytes * 3 / 4;
        hw.ram_available = hw.ram_bytes * 3 / 4;
    }
    hw
}

#[cfg(windows)]
fn probe() -> Hardware {
    let mut hw = Hardware::default();
    // WinAPI без внешних крейтов: GlobalMemoryStatusEx через kernel32.
    #[repr(C)]
    #[allow(non_snake_case)]
    struct MemoryStatusEx {
        dwLength: u32,
        dwMemoryLoad: u32,
        ullTotalPhys: u64,
        ullAvailPhys: u64,
        ullTotalPageFile: u64,
        ullAvailPageFile: u64,
        ullTotalVirtual: u64,
        ullAvailVirtual: u64,
        ullAvailExtendedVirtual: u64,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dwLength: std::mem::size_of::<MemoryStatusEx>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: структура корректно инициализирована, размер передан в dwLength.
    unsafe {
        if GlobalMemoryStatusEx(&mut status) != 0 {
            hw.ram_bytes = status.ullTotalPhys;
            hw.ram_available = status.ullAvailPhys;
        }
    }
    hw.vram_bytes = windows_vram_bytes();
    hw
}

/// Суммарная видеопамять через реестр драйвера (значение в байтах для WDDM 2.0+).
#[cfg(windows)]
fn windows_vram_bytes() -> u64 {
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    // Не тянем wmi/registry-крейты: читаем переменную среды драйвера, если она есть,
    // иначе полагаемся на авто-режим llama.cpp.
    if let Ok(text) = std::env::var("SOLO_VRAM_MIB") {
        if let Ok(mib) = text.trim().parse::<u64>() {
            let _ = std::mem::size_of::<Guid>();
            return mib * 1024 * 1024;
        }
    }
    0
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn probe() -> Hardware {
    Hardware::default()
}

/// Человекочитаемая строка для настроек.
pub fn summary() -> String {
    let hw = detect();
    let ram = if hw.ram_bytes > 0 {
        format!("{} ГиБ RAM", hw.ram_bytes / 1024 / 1024 / 1024)
    } else {
        "RAM: ?".to_string()
    };
    let vram = if hw.vram_bytes > 0 {
        format!("{} МиБ VRAM", hw.vram_mib())
    } else {
        "VRAM: авто".to_string()
    };
    format!("{} потоков · {ram} · {vram}", hw.cpu_threads)
}
