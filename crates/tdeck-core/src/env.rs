//! Construction of a clean, isolated environment for the game process.
//!
//! Wine needs a handful of host variables (`HOME`, `PATH`, `TMPDIR`, the
//! display) and nothing else. We start from an explicit whitelist instead of
//! inheriting the whole Termux environment, then layer driver, DXVK and
//! per-game variables on top.

use std::collections::BTreeMap;
use std::path::Path;

use crate::models::WineArch;
use crate::session::SessionMode;

/// Host variables copied into the child environment when present.
const PASSTHROUGH: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "USER",
    "LOGNAME",
    "SHELL",
    "XDG_RUNTIME_DIR",
    "PULSE_SERVER",
    "ANDROID_ROOT",
    "ANDROID_DATA",
];

/// Overrides for Wine's built-in D3D DLLs when DXVK is selected.
pub const DXVK_DLL_OVERRIDES: &str = "d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n,b";

#[derive(Debug)]
pub struct EnvironmentSpec<'a> {
    pub prefix: &'a Path,
    pub container: &'a Path,
    pub arch: WineArch,
    pub mode: SessionMode,
    pub display: Option<&'a str>,
    pub wayland_display: Option<&'a str>,
    pub driver_env: &'a BTreeMap<String, String>,
    pub dxvk: bool,
    pub game_env: &'a BTreeMap<String, String>,
}

/// Build the environment from the live process environment.
pub fn build(spec: &EnvironmentSpec<'_>) -> BTreeMap<String, String> {
    build_with(spec, &|key| std::env::var(key).ok())
}

/// Testable builder with an injectable host environment lookup.
pub fn build_with(
    spec: &EnvironmentSpec<'_>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();

    for key in PASSTHROUGH {
        if let Some(value) = lookup(key).filter(|v| !v.is_empty()) {
            env.insert((*key).to_string(), value);
        }
    }

    let prefix_bin = spec.prefix.join("bin");
    let path = env
        .get("PATH")
        .cloned()
        .unwrap_or_else(|| format!("{}:/usr/bin", prefix_bin.display()));
    let prefix_bin_str = prefix_bin.to_string_lossy().to_string();
    let path = if path.split(':').any(|p| p == prefix_bin_str) {
        path
    } else {
        format!("{prefix_bin_str}:{path}")
    };
    env.insert("PATH".into(), path);

    let tmp = spec.prefix.join("tmp");
    for key in ["TMPDIR", "TEMP", "TMP"] {
        env.entry(key.to_string())
            .or_insert_with(|| tmp.to_string_lossy().to_string());
    }

    env.insert("PREFIX".into(), spec.prefix.to_string_lossy().to_string());
    env.insert(
        "WINEPREFIX".into(),
        spec.container.to_string_lossy().to_string(),
    );
    env.insert("WINEARCH".into(), spec.arch.as_str().to_string());
    env.entry("WINEDEBUG".into()).or_insert_with(|| "-all".into());

    match spec.mode {
        SessionMode::HeadlessTermux => {
            env.insert(
                "DISPLAY".into(),
                spec.display.unwrap_or(":0").to_string(),
            );
            env.remove("WAYLAND_DISPLAY");
        }
        SessionMode::X11 => {
            env.insert(
                "DISPLAY".into(),
                spec.display.unwrap_or(":0").to_string(),
            );
        }
        SessionMode::Wayland => {
            if let Some(display) = spec.display {
                env.insert("DISPLAY".into(), display.to_string());
            }
            if let Some(wayland) = spec.wayland_display {
                env.insert("WAYLAND_DISPLAY".into(), wayland.to_string());
            }
        }
    }

    // Isolated driver: ICD manifest + private library path.
    for (key, value) in spec.driver_env {
        env.insert(key.clone(), value.clone());
    }

    if spec.dxvk {
        env.entry("WINEDLLOVERRIDES".into())
            .or_insert_with(|| DXVK_DLL_OVERRIDES.into());
    }

    // A game may override anything above, including the driver, on purpose.
    for (key, value) in spec.game_env {
        env.insert(key.clone(), value.clone());
    }

    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::DeckPaths;

    fn driver_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("VK_ICD_FILENAMES".to_string(), "/deck/icd.json".to_string()),
            (
                "LD_LIBRARY_PATH".to_string(),
                "/deck/lib:/prefix/lib".to_string(),
            ),
        ])
    }

    fn env_lookup(values: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = values
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn does_not_inherit_arbitrary_host_variables() {
        let prefix = Path::new("/prefix");
        let container = Path::new("/deck/containers/game");
        let driver = driver_env();
        let game_env = BTreeMap::new();
        let spec = EnvironmentSpec {
            prefix,
            container,
            arch: WineArch::Win64,
            mode: SessionMode::Wayland,
            display: Some(":1"),
            wayland_display: Some("wayland-0"),
            driver_env: &driver,
            dxvk: true,
            game_env: &game_env,
        };
        let env = build_with(
            &spec,
            &env_lookup(&[("PATH", "/bin"), ("TDECK_SECRET", "leak")]),
        );
        assert!(!env.contains_key("TDECK_SECRET"));
        assert_eq!(env["PATH"], "/prefix/bin:/bin");
        assert_eq!(env["WINEPREFIX"], "/deck/containers/game");
        assert_eq!(env["WINEARCH"], "win64");
        assert_eq!(env["VK_ICD_FILENAMES"], "/deck/icd.json");
        assert_eq!(env["DISPLAY"], ":1");
        assert_eq!(env["WAYLAND_DISPLAY"], "wayland-0");
        assert_eq!(env["WINEDLLOVERRIDES"], DXVK_DLL_OVERRIDES);
        assert_eq!(env["TMPDIR"], "/prefix/tmp");
    }

    #[test]
    fn headless_forces_display_and_drops_wayland() {
        let prefix = Path::new("/prefix");
        let driver = driver_env();
        let game_env = BTreeMap::new();
        let spec = EnvironmentSpec {
            prefix,
            container: Path::new("/c"),
            arch: WineArch::Win32,
            mode: SessionMode::HeadlessTermux,
            display: None,
            wayland_display: Some("wayland-9"),
            driver_env: &driver,
            dxvk: false,
            game_env: &game_env,
        };
        let env = build_with(&spec, &env_lookup(&[]));
        assert_eq!(env["DISPLAY"], ":0");
        assert!(!env.contains_key("WAYLAND_DISPLAY"));
        assert!(!env.contains_key("WINEDLLOVERRIDES"));
        assert_eq!(env["WINEARCH"], "win32");
    }

    #[test]
    fn game_environment_has_the_last_word() {
        let prefix = Path::new("/p");
        let driver = driver_env();
        let game_env = BTreeMap::from([
            ("BOX64_DYNAREC_BIGBLOCK".to_string(), "1".to_string()),
            ("WINEDEBUG".to_string(), "+d3d".to_string()),
            ("VK_ICD_FILENAMES".to_string(), "/custom/icd.json".to_string()),
        ]);
        let spec = EnvironmentSpec {
            prefix,
            container: Path::new("/c"),
            arch: WineArch::Win64,
            mode: SessionMode::X11,
            display: Some(":3"),
            wayland_display: None,
            driver_env: &driver,
            dxvk: false,
            game_env: &game_env,
        };
        let env = build_with(&spec, &env_lookup(&[("WINEDEBUG", "-all")]));
        assert_eq!(env["BOX64_DYNAREC_BIGBLOCK"], "1");
        assert_eq!(env["WINEDEBUG"], "+d3d");
        assert_eq!(env["VK_ICD_FILENAMES"], "/custom/icd.json");
    }

    #[test]
    fn trash_path_is_not_inherited() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path());
        paths.ensure_layout().unwrap();
        let game_env = BTreeMap::new();
        let driver = driver_env();
        let spec = EnvironmentSpec {
            prefix: tmp.path(),
            container: &paths.containers_dir(),
            arch: WineArch::Win64,
            mode: SessionMode::X11,
            display: Some(":1"),
            wayland_display: None,
            driver_env: &driver,
            dxvk: false,
            game_env: &game_env,
        };
        let env = build_with(&spec, &env_lookup(&[("HOME", "/home/user")]));
        assert_eq!(env["HOME"], "/home/user");
        let tmpdir = env.get("TMPDIR").expect("TMPDIR set");
        assert!(tmpdir.contains("tmp"));
    }
}
