//! Best-effort read-only telemetry for unrooted Android/Termux.
//!
//! Everything is scraped from `/proc` and `/sys` with [`std::fs`]. Missing
//! files, permission errors and malformed contents are ignored and simply
//! leave the corresponding field empty, so `collect()` never panics.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const CPU_ROOT: &str = "/sys/devices/system/cpu";
const MEMINFO: &str = "/proc/meminfo";
const UPTIME: &str = "/proc/uptime";
const KERNEL_HZ: u64 = 1_000_000;

/// One point-in-time snapshot of the device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    pub mem_total_kb: u64,
    pub mem_available_kb: u64,
    pub mem_used_kb: u64,
    pub cpu_freq_mhz: Vec<u32>,
    pub gpu_freq_mhz: Option<u32>,
    pub uptime_secs: u64,
    pub wine_processes: usize,
    pub box64_processes: usize,
    pub timestamp_unix: u64,
}

impl TelemetrySnapshot {
    /// Percentage of memory in use; `0` when the total is unknown.
    pub fn memory_used_percent(&self) -> u8 {
        if self.mem_total_kb == 0 {
            return 0;
        }
        let percent = (u128::from(self.mem_used_kb) * 100) / u128::from(self.mem_total_kb);
        percent.min(100) as u8
    }

    /// Mean of all sampled CPU frequencies in MHz; `0` when none were read.
    pub fn cpu_avg_mhz(&self) -> u32 {
        if self.cpu_freq_mhz.is_empty() {
            return 0;
        }
        let sum: u64 = self.cpu_freq_mhz.iter().map(|f| u64::from(*f)).sum();
        (sum / self.cpu_freq_mhz.len() as u64) as u32
    }
}

/// Collect a fresh snapshot. Failures degrade to defaults.
pub fn collect() -> TelemetrySnapshot {
    let (mem_total_kb, mem_available_kb) = read_text(MEMINFO)
        .as_deref()
        .and_then(parse_meminfo)
        .unwrap_or((0, 0));
    let uptime_secs = read_text(UPTIME)
        .as_deref()
        .and_then(parse_uptime)
        .unwrap_or(0);
    let (wine_processes, box64_processes) = process_counts();

    TelemetrySnapshot {
        mem_total_kb,
        mem_available_kb,
        mem_used_kb: mem_total_kb.saturating_sub(mem_available_kb),
        cpu_freq_mhz: cpu_frequencies(),
        gpu_freq_mhz: gpu_frequency(),
        uptime_secs,
        wine_processes,
        box64_processes,
        timestamp_unix: unix_now(),
    }
}

/// Parse `MemTotal` (required) and `MemAvailable` (optional) in kB.
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value = rest
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<u64>().ok());
        match key.trim() {
            "MemTotal" => total = value,
            "MemAvailable" => available = value,
            _ => {}
        }
    }
    total.map(|total| (total, available.unwrap_or(0)))
}

/// Parse the first float of `/proc/uptime` into whole seconds.
pub fn parse_uptime(text: &str) -> Option<u64> {
    let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some(seconds as u64)
}

/// Per-CPU current frequencies in MHz, ascending and deduplicated.
///
/// Reads `scaling_cur_freq` for every `cpuN`, falling back to
/// `cpu0/cpufreq/cpuinfo_max_freq` when the current frequencies are absent.
pub fn cpu_frequencies() -> Vec<u32> {
    let mut freqs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(CPU_ROOT) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if cpu_number(name).is_none() {
                continue;
            }
            let path = entry.path().join("cpufreq/scaling_cur_freq");
            if let Some(mhz) = read_khz_as_mhz(path.as_path()) {
                freqs.push(mhz);
            }
        }
    }
    if freqs.is_empty() {
        if let Some(mhz) = read_khz_as_mhz(Path::new(
            "/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq",
        )) {
            freqs.push(mhz);
        }
    }
    freqs.sort_unstable();
    freqs.dedup();
    freqs
}

/// Current GPU clock in MHz, trying the common KGSL and DRM interfaces.
pub fn gpu_frequency() -> Option<u32> {
    const HZ_SOURCES: [&str; 3] = [
        "/sys/class/kgsl/kgsl-3d0/gpuclk",
        "/sys/class/kgsl/kgsl-3d0/devfreq/cur_freq",
        "/sys/class/kgsl/kgsl-3d0/devfreq/gpu_clock",
    ];
    for source in HZ_SOURCES {
        if let Some(mhz) = read_first_u64(source).and_then(hz_to_mhz) {
            return Some(mhz);
        }
    }
    read_text("/sys/class/drm/card0/device/pp_dpm_sclk")
        .as_deref()
        .and_then(parse_active_sclk)
}

/// Count running Wine-family and box64/FEX processes as `(wine, box64)`.
pub fn process_counts() -> (usize, usize) {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return (0, 0);
    };
    let mut wine = 0;
    let mut boxed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some(comm) = process_name(entry.path().as_path()) else {
            continue;
        };
        if is_wine(&comm) {
            wine += 1;
        } else if is_box64(&comm) {
            boxed += 1;
        }
    }
    (wine, boxed)
}

/// Process ids whose environment has `WINEPREFIX` equal to `prefix`.
///
/// Best effort: unreadable `/proc/<pid>/environ` entries are skipped.
pub fn prefix_process_ids(prefix: &Path) -> Vec<u32> {
    let mut ids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return ids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if let Ok(environ) = std::fs::read(entry.path().join("environ")) {
            if environ_has_prefix(&environ, prefix) {
                ids.push(pid);
            }
        }
    }
    ids
}

/// Number of live processes whose environment has `WINEPREFIX` equal to `prefix`.
pub fn prefix_process_count(prefix: &Path) -> usize {
    prefix_process_ids(prefix).len()
}

/// Does `/proc/<pid>/environ` contain `key=` with a non-empty value?
///
/// Best effort: a missing or unreadable process returns `false`. Used to tell
/// TermuxDeck's own helper processes apart from the Wine processes they wait on.
pub(crate) fn process_environ_has(pid: u32, key: &str) -> bool {
    let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    environ_has_nonempty(&environ, key)
}

/// Does a NUL-separated environ block contain `key=` with a non-empty value?
fn environ_has_nonempty(environ: &[u8], key: &str) -> bool {
    let needle = format!("{key}=");
    for entry in environ.split(|byte| *byte == 0) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        if let Some(value) = entry.strip_prefix(&needle) {
            if !value.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Names of Wine-family processes that `KILL ALL WINE` must stop.
const WINE_PROCESS_NAMES: &[&str] = &[
    "wine",
    "wine64",
    "wine-preloader",
    "wineserver",
    "winedevice.exe",
    "services.exe",
    "plugplay.exe",
    "svchost.exe",
    "explorer.exe",
];

/// Process ids of the Wine family, including the Box64 wrapper around Wine.
///
/// `box64` only matches when its target is Wine, so unrelated Box64 games are
/// left alone.
pub fn wine_process_ids() -> Vec<u32> {
    let mut ids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return ids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if cmdline_is_wine_process(&cmdline) {
            ids.push(pid);
        }
    }
    ids
}

/// Does a NUL-separated `/proc/<pid>/cmdline` name a Wine-family process?
fn cmdline_is_wine_process(cmdline: &[u8]) -> bool {
    let args: Vec<&[u8]> = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .collect();
    let Some(first) = args.first() else {
        return false;
    };
    let first = String::from_utf8_lossy(first);
    let basename = first.rsplit('/').next().unwrap_or(&first);
    if WINE_PROCESS_NAMES.contains(&basename) {
        return true;
    }
    if basename == "box64" {
        if let Some(target) = args.get(1) {
            let target = String::from_utf8_lossy(target);
            if target.contains("/wine") || target.contains("wineserver") {
                return true;
            }
        }
    }
    false
}

/// Does a NUL-separated environ block contain `WINEPREFIX=<prefix>`?
///
/// Trailing slashes are ignored and, when both paths can be canonicalized, the
/// canonical paths are compared as well.
pub fn environ_has_prefix(environ: &[u8], prefix: &Path) -> bool {
    let Some(prefix) = prefix.to_str() else {
        return false;
    };
    let wanted = normalize_path(prefix);
    let canonical = std::fs::canonicalize(prefix).ok();
    for entry in environ.split(|byte| *byte == 0) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some(value) = entry.strip_prefix("WINEPREFIX=") else {
            continue;
        };
        if normalize_path(value) == wanted {
            return true;
        }
        if let (Some(canonical), Ok(candidate)) =
            (canonical.as_deref(), std::fs::canonicalize(value))
        {
            if candidate.as_path() == canonical {
                return true;
            }
        }
    }
    false
}

fn normalize_path(path: &str) -> &str {
    path.trim_end_matches('/')
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn read_text(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn read_first_u64(path: impl AsRef<Path>) -> Option<u64> {
    let text = read_text(path)?;
    text.split_whitespace().next()?.parse::<u64>().ok()
}

fn read_khz_as_mhz(path: &Path) -> Option<u32> {
    let khz = read_first_u64(path)?;
    let mhz = khz / 1000;
    u32::try_from(mhz).ok().filter(|mhz| *mhz > 0)
}

fn hz_to_mhz(raw: u64) -> Option<u32> {
    if raw == 0 {
        return None;
    }
    // Values already in the MHz range (a few hundred to a few thousand) are
    // kept as-is; anything larger is treated as Hz.
    let mhz = if raw >= KERNEL_HZ {
        raw / KERNEL_HZ
    } else {
        raw
    };
    u32::try_from(mhz).ok().filter(|mhz| *mhz > 0)
}

fn parse_active_sclk(text: &str) -> Option<u32> {
    for line in text.lines() {
        if !line.contains('*') {
            continue;
        }
        for token in line.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if let Some(number) = lower.strip_suffix("mhz") {
                if let Ok(mhz) = number.parse::<u32>() {
                    if mhz > 0 {
                        return Some(mhz);
                    }
                }
            }
        }
    }
    None
}

fn cpu_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("cpu")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn process_name(dir: &Path) -> Option<String> {
    if let Some(comm) = read_text(dir.join("comm")) {
        let comm = comm.trim();
        if !comm.is_empty() {
            return Some(comm.to_string());
        }
    }
    let bytes = std::fs::read(dir.join("cmdline")).ok()?;
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    let first = &bytes[..end];
    if first.is_empty() {
        return None;
    }
    let path = String::from_utf8_lossy(first);
    Some(path.rsplit('/').next().unwrap_or(&path).to_string())
}

fn is_wine(comm: &str) -> bool {
    comm.starts_with("wine") || comm.eq_ignore_ascii_case("wineserver")
}

fn is_box64(comm: &str) -> bool {
    comm.starts_with("box64") || matches!(comm, "FEXInterpreter" | "FEX" | "fex")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_parses_total_and_available() {
        let text = "MemTotal:       8000000 kB\nMemFree: 1234 kB\nMemAvailable:   6000000 kB\n";
        assert_eq!(parse_meminfo(text), Some((8_000_000, 6_000_000)));
    }

    #[test]
    fn meminfo_without_available_defaults_to_zero() {
        let text = "MemTotal: 4096 kB\n";
        assert_eq!(parse_meminfo(text), Some((4096, 0)));
    }

    #[test]
    fn meminfo_without_total_is_rejected() {
        assert_eq!(parse_meminfo("MemAvailable: 1 kB\n"), None);
        assert_eq!(parse_meminfo(""), None);
    }

    #[test]
    fn uptime_uses_the_first_token() {
        assert_eq!(parse_uptime("12345.67 9876.54\n"), Some(12345));
        assert_eq!(parse_uptime("42"), Some(42));
        assert_eq!(parse_uptime("bogus 1"), None);
        assert_eq!(parse_uptime(""), None);
    }

    #[test]
    fn memory_percent_edge_cases() {
        assert_eq!(TelemetrySnapshot::default().memory_used_percent(), 0);
        let snap = TelemetrySnapshot {
            mem_total_kb: 1000,
            mem_available_kb: 250,
            mem_used_kb: 750,
            ..TelemetrySnapshot::default()
        };
        assert_eq!(snap.memory_used_percent(), 75);
        let over = TelemetrySnapshot {
            mem_total_kb: 1000,
            mem_used_kb: 4000,
            ..TelemetrySnapshot::default()
        };
        assert_eq!(over.memory_used_percent(), 100);
    }

    #[test]
    fn cpu_average_edge_cases() {
        assert_eq!(TelemetrySnapshot::default().cpu_avg_mhz(), 0);
        let snap = TelemetrySnapshot {
            cpu_freq_mhz: vec![100, 200, 300],
            ..TelemetrySnapshot::default()
        };
        assert_eq!(snap.cpu_avg_mhz(), 200);
    }

    #[test]
    fn gpu_units_are_normalized() {
        assert_eq!(hz_to_mhz(800_000_000), Some(800));
        assert_eq!(hz_to_mhz(800), Some(800));
        assert_eq!(hz_to_mhz(0), None);
    }

    #[test]
    fn sclk_uses_the_active_line() {
        let text = "0: 200Mhz\n1: 500Mhz *\n2: 800Mhz\n";
        assert_eq!(parse_active_sclk(text), Some(500));
        assert_eq!(parse_active_sclk("0: 200Mhz\n"), None);
    }

    #[test]
    fn environ_matches_wineprefix() {
        let environ = b"WINEPREFIX=/tmp/x\0PATH=/bin\0";
        assert!(environ_has_prefix(environ, Path::new("/tmp/x")));
        assert!(environ_has_prefix(environ, Path::new("/tmp/x/")));
        assert!(!environ_has_prefix(environ, Path::new("/tmp/xy")));
        assert!(!environ_has_prefix(b"", Path::new("/tmp/x")));
    }

    #[test]
    fn environ_prefix_with_spaces() {
        let environ = b"WINEPREFIX=/tmp/my prefix\0HOME=/root\0";
        assert!(environ_has_prefix(environ, Path::new("/tmp/my prefix")));
        assert!(environ_has_prefix(environ, Path::new("/tmp/my prefix/")));
        assert!(!environ_has_prefix(environ, Path::new("/tmp/my")));
    }

    #[test]
    fn environ_key_requires_a_nonempty_value() {
        let environ = b"TERMUXDECK_WINESERVER_WAIT=1\0EMPTY=\0";
        assert!(environ_has_nonempty(environ, "TERMUXDECK_WINESERVER_WAIT"));
        assert!(!environ_has_nonempty(environ, "EMPTY"));
        assert!(!environ_has_nonempty(environ, "MISSING"));
        assert!(!environ_has_nonempty(b"", "TERMUXDECK_WINESERVER_WAIT"));
    }

    #[test]
    fn collect_does_not_panic_and_is_consistent() {
        let snap = collect();
        assert!(snap.mem_total_kb >= snap.mem_used_kb);
        assert!(snap.memory_used_percent() <= 100);
        assert!(snap.timestamp_unix > 0);
    }

    #[test]
    fn wine_cmdline_matches_names_and_box64_targets() {
        for cmdline in [
            b"wine\0".as_slice(),
            b"/opt/wine/bin/wine64\0game.exe\0".as_slice(),
            b"/usr/bin/wine-preloader\0".as_slice(),
            b"/usr/bin/wineserver\0-k\0".as_slice(),
            b"services.exe\0".as_slice(),
            b"/usr/bin/box64\0/data/wine/bin/wine\0".as_slice(),
            b"/usr/bin/box64\0/opt/wineserver\0".as_slice(),
        ] {
            assert!(cmdline_is_wine_process(cmdline));
        }
        for cmdline in [
            b"/usr/bin/box64\0/usr/bin/some-other-app\0".as_slice(),
            b"/usr/bin/box64\0".as_slice(),
            b"python\0".as_slice(),
            b"".as_slice(),
        ] {
            assert!(!cmdline_is_wine_process(cmdline));
        }
    }
}
