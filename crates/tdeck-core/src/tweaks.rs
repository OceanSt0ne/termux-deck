//! Wine / Box64 / Mesa / DXVK tuning knobs.
//!
//! A Winlator-style GUI exposes dozens of environment variables. This module
//! keeps them in one typed struct, applies a few named presets on top and
//! turns the result back into the environment a game is launched with.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Mesa Turnip debug flags (`TU_DEBUG`).
pub const TU_DEBUG_FLAGS: &[&str] = &[
    "noconform",
    "sysmem",
    "gmem",
    "nolrz",
    "forcebin",
    "nobin",
    "flushall",
    "syncdraw",
];

/// DXVK HUD sections (`DXVK_HUD`).
pub const DXVK_HUD_ITEMS: &[&str] = &[
    "fps",
    "frametimes",
    "gpuload",
    "memory",
    "version",
    "api",
    "compiler",
];

/// Vulkan WSI present modes (`MESA_VK_WSI_PRESENT_MODE`).
pub const PRESENT_MODES: &[&str] = &["mailbox", "fifo", "immediate", "relaxed"];

/// VKD3D-Proton config options (`VKD3D_CONFIG`).
pub const VKD3D_OPTIONS: &[&str] = &["dxr", "force_static_cbv"];

/// Offered resolutions. Resolution is applied by the container/runner, not by
/// [`Tweaks::environment`].
pub const RESOLUTIONS: &[&str] = &["800x600", "1024x768", "1280x720", "1600x720", "1920x1080"];

/// Wine audio drivers.
pub const AUDIO_BACKENDS: &[&str] = &["pulse", "alsa", "disabled"];

/// Mouse warp modes (`WINE_MOUSE_WARP`).
pub const MOUSE_WARP_MODES: &[&str] = &["enable", "disable", "force"];

/// Offscreen rendering modes (`WINE_OFFSCREEN_MODE`).
pub const OFFSCREEN_MODES: &[&str] = &["fbo", "backbuffer"];

/// Windows versions offered by the container wizard.
pub const WINDOWS_VERSIONS: &[&str] = &["Windows 10", "Windows 11", "Windows 7", "Windows XP"];

/// OpenGL version overrides (`MESA_GL_VERSION_OVERRIDE`); empty = untouched.
pub const GL_VERSION_OVERRIDES: &[&str] = &["", "4.6", "4.5", "3.3"];

/// GLSL version overrides (`MESA_GLSL_VERSION_OVERRIDE`); empty = untouched.
pub const GLSL_VERSION_OVERRIDES: &[&str] = &["", "460", "450", "330"];

/// Named performance profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PerfPreset {
    Battery,
    #[default]
    Balanced,
    Overdrive,
    MoboxExtreme,
    UnityFix,
    Custom,
}

impl PerfPreset {
    /// Human readable label for the GUI.
    pub fn label(self) -> &'static str {
        match self {
            PerfPreset::Battery => "Battery",
            PerfPreset::Balanced => "Balanced",
            PerfPreset::Overdrive => "Overdrive",
            PerfPreset::MoboxExtreme => "Mobox Extreme",
            PerfPreset::UnityFix => "Unity Fix",
            PerfPreset::Custom => "Custom",
        }
    }

    /// Engine Room label. Renames Battery to "Stability" and Overdrive to
    /// "Performance" while keeping the preset itself unchanged.
    pub const fn engine_label(self) -> &'static str {
        match self {
            PerfPreset::Battery => "Stability",
            PerfPreset::Balanced => "Balanced",
            PerfPreset::Overdrive => "Performance",
            PerfPreset::MoboxExtreme => "Mobox Extreme",
            PerfPreset::UnityFix => "Unity Fix",
            PerfPreset::Custom => "Custom",
        }
    }
}

/// Presets shown in the Engine Room, in display order.
pub const ENGINE_PRESETS: [PerfPreset; 6] = [
    PerfPreset::Battery,
    PerfPreset::Balanced,
    PerfPreset::Overdrive,
    PerfPreset::MoboxExtreme,
    PerfPreset::UnityFix,
    PerfPreset::Custom,
];

/// Engine Room labels matching [`ENGINE_PRESETS`], ready for `&[&str]`.
pub const ENGINE_PRESET_LABELS: [&str; 6] = [
    PerfPreset::Battery.engine_label(),
    PerfPreset::Balanced.engine_label(),
    PerfPreset::Overdrive.engine_label(),
    PerfPreset::MoboxExtreme.engine_label(),
    PerfPreset::UnityFix.engine_label(),
    PerfPreset::Custom.engine_label(),
];

/// Windows services kept running inside the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ServicesMode {
    #[default]
    Full,
    Essential,
}

impl ServicesMode {
    /// Stable string used in configs and UI.
    pub fn as_str(self) -> &'static str {
        match self {
            ServicesMode::Full => "full",
            ServicesMode::Essential => "essential",
        }
    }
}

/// Graphics stack tweaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphicsTweaks {
    /// Mesa Turnip debug flags.
    pub tu_debug: Vec<String>,
    /// `MESA_VK_WSI_PRESENT_MODE`.
    pub wsi_present_mode: String,
    /// `MESA_NO_ERROR=1`.
    pub mesa_no_error: bool,
    /// `MESA_GL_VERSION_OVERRIDE`, empty = untouched.
    pub gl_version_override: String,
    /// `MESA_GLSL_VERSION_OVERRIDE`, empty = untouched.
    pub glsl_version_override: String,
    /// `DXVK_HUD` sections.
    pub dxvk_hud: Vec<String>,
    /// `DXVK_ASYNC=1`.
    pub dxvk_async: bool,
    /// `DXVK_STATE_CACHE=1`.
    pub dxvk_state_cache: bool,
    /// `DXVK_FRAME_RATE`, 0 = unlimited.
    pub dxvk_frame_rate: u32,
    /// `VKD3D_CONFIG` options.
    pub vkd3d_config: Vec<String>,
    /// `WINE_DPI`, 96 = untouched.
    pub dpi: u32,
    /// `WINE_OFFSCREEN_MODE`.
    pub offscreen_mode: String,
    /// `WINE_VIDEO_MEMORY_MB`, 0 = untouched.
    pub video_memory_mb: u32,
    /// `WINE_MOUSE_WARP`.
    pub mouse_warp: String,
}

impl Default for GraphicsTweaks {
    fn default() -> Self {
        Self {
            tu_debug: Vec::new(),
            wsi_present_mode: "mailbox".to_string(),
            mesa_no_error: true,
            gl_version_override: String::new(),
            glsl_version_override: String::new(),
            dxvk_hud: Vec::new(),
            dxvk_async: false,
            dxvk_state_cache: false,
            dxvk_frame_rate: 0,
            vkd3d_config: Vec::new(),
            dpi: 96,
            offscreen_mode: "fbo".to_string(),
            video_memory_mb: 2048,
            mouse_warp: "enable".to_string(),
        }
    }
}

/// Box64 dynarec tweaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Box64Tweaks {
    /// `BOX64_DYNAREC_BIGBLOCK`, 0..=3.
    pub bigblock: u8,
    /// `BOX64_DYNAREC_STRONGMEM`, 0..=3.
    pub strongmem: u8,
    /// `BOX64_DYNAREC_SAFEFLAGS`, 0..=2.
    pub safeflags: u8,
    /// `BOX64_DYNAREC_FASTNAN`.
    pub fastnan: bool,
    /// `BOX64_DYNAREC_FASTROUND`.
    pub fastround: bool,
    /// `BOX64_DYNAREC_X87DOUBLE`.
    pub x87double: bool,
    /// `BOX64_DYNAREC_WAIT`.
    pub wait: bool,
    /// `BOX64_DYNAREC_CALLRET`.
    pub callret: bool,
    /// `BOX64_DYNAREC_ALIGNED_ATOMICS`.
    pub aligned_atomics: bool,
    /// `BOX64_DYNAREC_LOG`, 0..=3.
    pub log: u8,
    /// `BOX64_NOBANNER`.
    pub nobanner: bool,
    /// `BOX64_SHOWSEGV`.
    pub showsegv: bool,
}

impl Default for Box64Tweaks {
    fn default() -> Self {
        Self {
            bigblock: 2,
            strongmem: 1,
            safeflags: 1,
            fastnan: true,
            fastround: true,
            x87double: true,
            wait: false,
            callret: true,
            aligned_atomics: true,
            log: 0,
            nobanner: true,
            showsegv: false,
        }
    }
}

/// Wine runtime tweaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WineTweaks {
    /// `WINEESYNC`.
    pub esync: bool,
    /// `WINEFSYNC`.
    pub fsync: bool,
    /// `WINE_LARGE_ADDRESS_AWARE`.
    pub large_address_aware: bool,
    /// `STAGING_SHARED_MEMORY`.
    pub staging_shared_memory: bool,
    /// `WINE_CPU_TOPOLOGY`, empty = untouched, e.g. `"4:4,5,6,7"`.
    pub cpu_topology: String,
    /// `WINE_AUDIO_DRIVER`.
    pub audio_backend: String,
    /// `PULSE_LATENCY_MSEC`, 60 = untouched.
    pub pulse_latency_ms: u32,
}

impl Default for WineTweaks {
    fn default() -> Self {
        Self {
            esync: true,
            fsync: true,
            large_address_aware: true,
            staging_shared_memory: false,
            cpu_topology: String::new(),
            audio_backend: "pulse".to_string(),
            pulse_latency_ms: 60,
        }
    }
}

/// A single `WINEDLLOVERRIDES` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DllOverride {
    /// DLL name without the `.dll` extension.
    pub dll: String,
    /// Override mode, e.g. `"n,b"`, `"d"` or `"b"`.
    pub mode: String,
}

impl DllOverride {
    /// Render as the `dll=mode` pair Wine expects.
    pub fn to_winedll(&self) -> String {
        format!("{}={}", self.dll, self.mode)
    }

    /// DLL names may use ascii alphanumerics, `_`, `-` and `.`; the mode is a
    /// non-empty list of `n`, `b`, `d` and `,` characters.
    pub fn is_valid(&self) -> bool {
        let dll_ok = !self.dll.is_empty()
            && self
                .dll
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        let mode_ok = !self.mode.is_empty()
            && self
                .mode
                .chars()
                .all(|c| matches!(c, 'n' | 'b' | 'd' | ','))
            && self.mode.chars().any(|c| matches!(c, 'n' | 'b' | 'd'));
        dll_ok && mode_ok
    }
}

/// All tuning knobs of a game config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tweaks {
    /// Last applied preset.
    pub perf_preset: PerfPreset,
    /// Graphics stack.
    pub graphics: GraphicsTweaks,
    /// Box64 dynarec.
    pub box64: Box64Tweaks,
    /// Wine runtime.
    pub wine: WineTweaks,
    /// `WINEDLLOVERRIDES` entries.
    pub dll_overrides: Vec<DllOverride>,
    /// Windows services to keep running.
    pub services_mode: ServicesMode,
}

impl Default for Tweaks {
    fn default() -> Self {
        Self::preset(PerfPreset::Balanced)
    }
}

impl Tweaks {
    /// Build a config with the given preset applied to stock defaults.
    pub fn preset(preset: PerfPreset) -> Self {
        let mut tweaks = Self {
            perf_preset: preset,
            graphics: GraphicsTweaks::default(),
            box64: Box64Tweaks::default(),
            wine: WineTweaks::default(),
            dll_overrides: Vec::new(),
            services_mode: ServicesMode::Full,
        };
        tweaks.apply_preset(preset);
        tweaks
    }

    /// Apply a named preset in place. `Custom` only records the choice.
    pub fn apply_preset(&mut self, preset: PerfPreset) {
        self.perf_preset = preset;
        let b = &mut self.box64;
        let g = &mut self.graphics;
        match preset {
            PerfPreset::Custom => {}
            PerfPreset::Battery => {
                b.bigblock = 1;
                b.strongmem = 1;
                b.safeflags = 1;
                b.fastnan = true;
                b.fastround = true;
                b.x87double = false;
                b.wait = false;
                b.callret = false;
                b.aligned_atomics = false;
                g.dxvk_frame_rate = 30;
                g.wsi_present_mode = "fifo".to_string();
            }
            PerfPreset::Balanced => {
                b.bigblock = 2;
                b.strongmem = 1;
                b.safeflags = 1;
                b.fastnan = true;
                b.fastround = true;
                b.x87double = true;
                b.wait = false;
                b.callret = true;
                b.aligned_atomics = true;
                g.dxvk_frame_rate = 60;
                g.wsi_present_mode = "mailbox".to_string();
            }
            PerfPreset::Overdrive => {
                b.bigblock = 3;
                b.strongmem = 0;
                b.safeflags = 0;
                b.fastnan = true;
                b.fastround = true;
                b.x87double = false;
                b.wait = false;
                b.callret = true;
                b.aligned_atomics = true;
                g.dxvk_frame_rate = 0;
                g.wsi_present_mode = "immediate".to_string();
            }
            PerfPreset::MoboxExtreme => {
                b.bigblock = 3;
                b.strongmem = 0;
                b.safeflags = 0;
                b.fastnan = true;
                b.fastround = true;
                b.x87double = false;
                b.wait = false;
                b.callret = true;
                b.aligned_atomics = true;
                g.dxvk_frame_rate = 0;
                g.dxvk_async = true;
                g.dxvk_state_cache = true;
                g.mesa_no_error = true;
                g.wsi_present_mode = "immediate".to_string();
            }
            PerfPreset::UnityFix => {
                b.bigblock = 2;
                b.strongmem = 2;
                b.safeflags = 2;
                b.fastnan = false;
                b.fastround = false;
                b.x87double = true;
                b.wait = true;
                b.callret = false;
                b.aligned_atomics = true;
                g.dxvk_frame_rate = 0;
                g.wsi_present_mode = "fifo".to_string();
            }
        }
    }

    /// Environment variables implied by these tweaks. Unset / default values
    /// are omitted so the launcher only overrides what was asked for.
    pub fn environment(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        let g = &self.graphics;
        let b = &self.box64;
        let w = &self.wine;

        if !g.tu_debug.is_empty() {
            env.insert("TU_DEBUG".to_string(), g.tu_debug.join(","));
        }
        if !g.wsi_present_mode.is_empty() {
            env.insert(
                "MESA_VK_WSI_PRESENT_MODE".to_string(),
                g.wsi_present_mode.clone(),
            );
        }
        if g.mesa_no_error {
            env.insert("MESA_NO_ERROR".to_string(), "1".to_string());
        }
        if !g.gl_version_override.is_empty() {
            env.insert(
                "MESA_GL_VERSION_OVERRIDE".to_string(),
                g.gl_version_override.clone(),
            );
        }
        if !g.glsl_version_override.is_empty() {
            env.insert(
                "MESA_GLSL_VERSION_OVERRIDE".to_string(),
                g.glsl_version_override.clone(),
            );
        }
        if !g.dxvk_hud.is_empty() {
            env.insert("DXVK_HUD".to_string(), g.dxvk_hud.join(","));
        }
        if g.dxvk_async {
            env.insert("DXVK_ASYNC".to_string(), "1".to_string());
        }
        if g.dxvk_state_cache {
            env.insert("DXVK_STATE_CACHE".to_string(), "1".to_string());
        }
        if g.dxvk_frame_rate > 0 {
            env.insert("DXVK_FRAME_RATE".to_string(), g.dxvk_frame_rate.to_string());
        }
        if !g.vkd3d_config.is_empty() {
            env.insert("VKD3D_CONFIG".to_string(), g.vkd3d_config.join(","));
        }
        if g.dpi != 96 {
            env.insert("WINE_DPI".to_string(), g.dpi.to_string());
        }
        if !g.offscreen_mode.is_empty() {
            env.insert("WINE_OFFSCREEN_MODE".to_string(), g.offscreen_mode.clone());
        }
        if g.video_memory_mb > 0 {
            env.insert(
                "WINE_VIDEO_MEMORY_MB".to_string(),
                g.video_memory_mb.to_string(),
            );
        }
        if !g.mouse_warp.is_empty() {
            env.insert("WINE_MOUSE_WARP".to_string(), g.mouse_warp.clone());
        }

        env.insert("BOX64_DYNAREC_BIGBLOCK".to_string(), b.bigblock.to_string());
        env.insert(
            "BOX64_DYNAREC_STRONGMEM".to_string(),
            b.strongmem.to_string(),
        );
        env.insert(
            "BOX64_DYNAREC_SAFEFLAGS".to_string(),
            b.safeflags.to_string(),
        );
        env.insert("BOX64_DYNAREC_FASTNAN".to_string(), bit(b.fastnan));
        env.insert("BOX64_DYNAREC_FASTROUND".to_string(), bit(b.fastround));
        env.insert("BOX64_DYNAREC_X87DOUBLE".to_string(), bit(b.x87double));
        // Only emit when enabled; explicit "0" breaks 32-bit Wine titles and DXVK under
        // Hangover/Box64 (verified live with AIO Graphics Test, D3D11 via DXVK-Sarek).
        if b.wait {
            env.insert("BOX64_DYNAREC_WAIT".to_string(), "1".to_string());
        }
        env.insert("BOX64_DYNAREC_CALLRET".to_string(), bit(b.callret));
        env.insert(
            "BOX64_DYNAREC_ALIGNED_ATOMICS".to_string(),
            bit(b.aligned_atomics),
        );
        env.insert("BOX64_DYNAREC_LOG".to_string(), b.log.to_string());
        env.insert("BOX64_NOBANNER".to_string(), bit(b.nobanner));
        env.insert("BOX64_SHOWSEGV".to_string(), bit(b.showsegv));

        env.insert("WINEESYNC".to_string(), bit(w.esync));
        env.insert("WINEFSYNC".to_string(), bit(w.fsync));
        env.insert(
            "WINE_LARGE_ADDRESS_AWARE".to_string(),
            bit(w.large_address_aware),
        );
        env.insert(
            "STAGING_SHARED_MEMORY".to_string(),
            bit(w.staging_shared_memory),
        );
        if !w.cpu_topology.is_empty() {
            env.insert("WINE_CPU_TOPOLOGY".to_string(), w.cpu_topology.clone());
        }
        if !w.audio_backend.is_empty() && w.audio_backend != "pulse" {
            env.insert("WINE_AUDIO_DRIVER".to_string(), w.audio_backend.clone());
        }
        if w.pulse_latency_ms != 60 {
            env.insert(
                "PULSE_LATENCY_MSEC".to_string(),
                w.pulse_latency_ms.to_string(),
            );
        }

        let mut overrides: Vec<String> = self
            .dll_overrides
            .iter()
            .filter(|entry| entry.is_valid())
            .map(DllOverride::to_winedll)
            .collect();
        if self.services_mode == ServicesMode::Essential {
            overrides.push("plugplay=d".to_string());
            overrides.push("spooler=d".to_string());
            overrides.push("wuauserv=d".to_string());
        }
        if !overrides.is_empty() {
            env.insert("WINEDLLOVERRIDES".to_string(), overrides.join(";"));
        }

        env
    }

    /// True when this is exactly the default (Balanced) config.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

fn bit(value: bool) -> String {
    if value {
        "1".to_string()
    } else {
        "0".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box64(t: &Tweaks) -> (u8, u8, u8, bool, bool, bool, bool, bool, bool) {
        let b = &t.box64;
        (
            b.bigblock,
            b.strongmem,
            b.safeflags,
            b.fastnan,
            b.fastround,
            b.x87double,
            b.wait,
            b.callret,
            b.aligned_atomics,
        )
    }

    #[test]
    fn defaults_are_balanced() {
        let t = Tweaks::default();
        assert_eq!(t.perf_preset, PerfPreset::Balanced);
        assert_eq!(t, Tweaks::preset(PerfPreset::Balanced));
        assert_eq!(box64(&t), (2, 1, 1, true, true, true, false, true, true));
        assert_eq!(t.graphics.wsi_present_mode, "mailbox");
        assert_eq!(t.graphics.dxvk_frame_rate, 60);
        assert!(t.graphics.mesa_no_error);
        assert_eq!(t.graphics.dpi, 96);
        assert_eq!(t.graphics.offscreen_mode, "fbo");
        assert_eq!(t.graphics.video_memory_mb, 2048);
        assert_eq!(t.graphics.mouse_warp, "enable");
        assert!(t.wine.esync && t.wine.fsync && t.wine.large_address_aware);
        assert!(!t.wine.staging_shared_memory);
        assert_eq!(t.wine.audio_backend, "pulse");
        assert_eq!(t.wine.pulse_latency_ms, 60);
        assert_eq!(t.services_mode, ServicesMode::Full);
        assert!(t.dll_overrides.is_empty());
        assert_eq!(t.box64.log, 0);
    }

    #[test]
    fn presets_set_expected_flags() {
        let battery = Tweaks::preset(PerfPreset::Battery);
        assert_eq!(
            box64(&battery),
            (1, 1, 1, true, true, false, false, false, false)
        );
        assert_eq!(battery.graphics.dxvk_frame_rate, 30);
        assert_eq!(battery.graphics.wsi_present_mode, "fifo");

        let balanced = Tweaks::preset(PerfPreset::Balanced);
        assert_eq!(
            box64(&balanced),
            (2, 1, 1, true, true, true, false, true, true)
        );
        assert_eq!(balanced.graphics.dxvk_frame_rate, 60);
        assert_eq!(balanced.graphics.wsi_present_mode, "mailbox");

        let overdrive = Tweaks::preset(PerfPreset::Overdrive);
        assert_eq!(
            box64(&overdrive),
            (3, 0, 0, true, true, false, false, true, true)
        );
        assert_eq!(overdrive.graphics.dxvk_frame_rate, 0);
        assert_eq!(overdrive.graphics.wsi_present_mode, "immediate");
        assert!(!overdrive.graphics.dxvk_async);

        let mobox = Tweaks::preset(PerfPreset::MoboxExtreme);
        assert_eq!(box64(&mobox), box64(&overdrive));
        assert_eq!(mobox.graphics.wsi_present_mode, "immediate");
        assert!(mobox.graphics.dxvk_async);
        assert!(mobox.graphics.dxvk_state_cache);
        assert!(mobox.graphics.mesa_no_error);

        let unity = Tweaks::preset(PerfPreset::UnityFix);
        assert_eq!(
            box64(&unity),
            (2, 2, 2, false, false, true, true, false, true)
        );
        assert_eq!(unity.graphics.dxvk_frame_rate, 0);
        assert_eq!(unity.graphics.wsi_present_mode, "fifo");

        for (preset, expected) in [
            (PerfPreset::Battery, PerfPreset::Battery),
            (PerfPreset::Balanced, PerfPreset::Balanced),
            (PerfPreset::Overdrive, PerfPreset::Overdrive),
            (PerfPreset::MoboxExtreme, PerfPreset::MoboxExtreme),
            (PerfPreset::UnityFix, PerfPreset::UnityFix),
            (PerfPreset::Custom, PerfPreset::Custom),
        ] {
            assert_eq!(preset.label(), expected.label());
        }
        assert_eq!(PerfPreset::MoboxExtreme.label(), "Mobox Extreme");
    }

    #[test]
    fn engine_presets_order_and_labels() {
        assert_eq!(
            ENGINE_PRESETS,
            [
                PerfPreset::Battery,
                PerfPreset::Balanced,
                PerfPreset::Overdrive,
                PerfPreset::MoboxExtreme,
                PerfPreset::UnityFix,
                PerfPreset::Custom,
            ]
        );
        assert_eq!(
            ENGINE_PRESET_LABELS,
            [
                "Stability",
                "Balanced",
                "Performance",
                "Mobox Extreme",
                "Unity Fix",
                "Custom",
            ]
        );
        for (preset, label) in ENGINE_PRESETS.iter().zip(ENGINE_PRESET_LABELS) {
            assert_eq!(preset.engine_label(), label);
        }
        let labels: &[&str] = &ENGINE_PRESET_LABELS;
        assert_eq!(labels.len(), ENGINE_PRESETS.len());
        assert_eq!(PerfPreset::Battery.engine_label(), "Stability");
        assert_eq!(PerfPreset::Overdrive.engine_label(), "Performance");
        assert_eq!(
            PerfPreset::Balanced.engine_label(),
            PerfPreset::Balanced.label()
        );
    }

    #[test]
    fn engine_presets_keep_profile_flags() {
        let stability = Tweaks::preset(PerfPreset::Battery);
        assert_eq!(stability.perf_preset, PerfPreset::Battery);
        assert_eq!(stability.box64.bigblock, 1);
        assert_eq!(stability.graphics.dxvk_frame_rate, 30);
        assert_eq!(stability.graphics.wsi_present_mode, "fifo");

        let performance = Tweaks::preset(PerfPreset::Overdrive);
        assert_eq!(performance.perf_preset, PerfPreset::Overdrive);
        assert_eq!(performance.box64.bigblock, 3);
        assert_eq!(performance.graphics.dxvk_frame_rate, 0);
        assert_eq!(performance.graphics.wsi_present_mode, "immediate");
    }

    #[test]
    fn custom_preset_keeps_values() {
        let mut t = Tweaks::preset(PerfPreset::Overdrive);
        t.box64.bigblock = 1;
        t.graphics.dxvk_frame_rate = 42;
        t.apply_preset(PerfPreset::Custom);
        assert_eq!(t.perf_preset, PerfPreset::Custom);
        assert_eq!(t.box64.bigblock, 1);
        assert_eq!(t.graphics.dxvk_frame_rate, 42);
        assert_eq!(t.graphics.wsi_present_mode, "immediate");
    }

    #[test]
    fn environment_emits_lists_and_overrides() {
        let mut t = Tweaks::default();
        t.graphics.tu_debug = vec!["noconform".to_string(), "syncdraw".to_string()];
        t.graphics.dxvk_hud = vec!["fps".to_string(), "gpuload".to_string()];
        t.graphics.vkd3d_config = vec!["dxr".to_string()];
        t.graphics.gl_version_override = "4.6".to_string();
        t.graphics.dpi = 120;
        t.wine.cpu_topology = "4:4,5,6,7".to_string();
        t.wine.audio_backend = "alsa".to_string();
        t.wine.pulse_latency_ms = 40;
        t.dll_overrides.push(DllOverride {
            dll: "d3d11".to_string(),
            mode: "n,b".to_string(),
        });

        let env = t.environment();
        assert_eq!(
            env.get("TU_DEBUG").map(String::as_str),
            Some("noconform,syncdraw")
        );
        assert_eq!(env.get("DXVK_HUD").map(String::as_str), Some("fps,gpuload"));
        assert_eq!(env.get("VKD3D_CONFIG").map(String::as_str), Some("dxr"));
        assert_eq!(
            env.get("WINEDLLOVERRIDES").map(String::as_str),
            Some("d3d11=n,b")
        );
        assert_eq!(
            env.get("MESA_GL_VERSION_OVERRIDE").map(String::as_str),
            Some("4.6")
        );
        assert_eq!(env.get("WINE_DPI").map(String::as_str), Some("120"));
        assert_eq!(
            env.get("WINE_CPU_TOPOLOGY").map(String::as_str),
            Some("4:4,5,6,7")
        );
        assert_eq!(
            env.get("WINE_AUDIO_DRIVER").map(String::as_str),
            Some("alsa")
        );
        assert_eq!(
            env.get("PULSE_LATENCY_MSEC").map(String::as_str),
            Some("40")
        );
        assert_eq!(
            env.get("MESA_VK_WSI_PRESENT_MODE").map(String::as_str),
            Some("mailbox")
        );
        assert_eq!(env.get("DXVK_FRAME_RATE").map(String::as_str), Some("60"));
        assert_eq!(
            env.get("BOX64_DYNAREC_BIGBLOCK").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            env.get("BOX64_DYNAREC_FASTNAN").map(String::as_str),
            Some("1")
        );
        // When wait is disabled, BOX64_DYNAREC_WAIT must not be emitted (explicit "0"
        // crashes/hangs 32-bit Wine titles and DXVK under Hangover/Box64).
        if t.box64.wait {
            assert_eq!(
                env.get("BOX64_DYNAREC_WAIT").map(String::as_str),
                Some("1")
            );
        } else {
            assert!(
                !env.contains_key("BOX64_DYNAREC_WAIT"),
                "BOX64_DYNAREC_WAIT should be omitted when wait is disabled"
            );
        }
        assert_eq!(env.get("WINEESYNC").map(String::as_str), Some("1"));
        assert_eq!(
            env.get("STAGING_SHARED_MEMORY").map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn environment_omits_defaults_and_invalid_overrides() {
        let mut t = Tweaks::default();
        t.dll_overrides.push(DllOverride {
            dll: "bad name".to_string(),
            mode: "n".to_string(),
        });
        t.dll_overrides.push(DllOverride {
            dll: "d3d9".to_string(),
            mode: "x".to_string(),
        });
        let env = t.environment();
        assert!(!env.contains_key("TU_DEBUG"));
        assert!(!env.contains_key("DXVK_HUD"));
        assert!(!env.contains_key("WINEDLLOVERRIDES"));
        assert!(!env.contains_key("WINE_DPI"));
        assert!(!env.contains_key("WINE_AUDIO_DRIVER"));
        assert!(!env.contains_key("PULSE_LATENCY_MSEC"));
        // Empty = untouched, so even the defaults stay out where possible.
        assert_eq!(t.graphics.gl_version_override, "");
        assert_eq!(t.graphics.glsl_version_override, "");
    }

    #[test]
    fn essential_services_disable_overrides() {
        let mut t = Tweaks {
            services_mode: ServicesMode::Essential,
            ..Tweaks::default()
        };
        t.dll_overrides.push(DllOverride {
            dll: "d3d11".to_string(),
            mode: "b".to_string(),
        });
        let env = t.environment();
        assert_eq!(
            env.get("WINEDLLOVERRIDES").map(String::as_str),
            Some("d3d11=b;plugplay=d;spooler=d;wuauserv=d")
        );
        assert_eq!(ServicesMode::Essential.as_str(), "essential");
        assert_eq!(ServicesMode::Full.as_str(), "full");
    }

    #[test]
    fn dll_override_validation() {
        let ok = DllOverride {
            dll: "d3d11".to_string(),
            mode: "n,b".to_string(),
        };
        assert!(ok.is_valid());
        assert_eq!(ok.to_winedll(), "d3d11=n,b");
        assert!(DllOverride {
            dll: "x.dll".to_string(),
            mode: "d".to_string(),
        }
        .is_valid());
        assert!(!DllOverride {
            dll: String::new(),
            mode: "n".to_string(),
        }
        .is_valid());
        assert!(!DllOverride {
            dll: "d3d11".to_string(),
            mode: String::new(),
        }
        .is_valid());
        assert!(!DllOverride {
            dll: "d3d11".to_string(),
            mode: "z".to_string(),
        }
        .is_valid());
        assert!(!DllOverride {
            dll: "d3d 11".to_string(),
            mode: "n".to_string(),
        }
        .is_valid());
    }

    #[test]
    fn is_empty_tracks_default() {
        assert!(Tweaks::default().is_empty());
        let mut t = Tweaks::default();
        t.graphics.dxvk_hud.push("fps".to_string());
        assert!(!t.is_empty());
        assert!(!Tweaks::preset(PerfPreset::Battery).is_empty());
        assert!(Tweaks::preset(PerfPreset::Balanced).is_empty());
    }

    #[test]
    fn toml_round_trip() {
        let mut t = Tweaks::preset(PerfPreset::MoboxExtreme);
        t.graphics.tu_debug = vec!["gmem".to_string(), "flushall".to_string()];
        t.graphics.dxvk_hud = vec!["fps".to_string()];
        t.graphics.glsl_version_override = "460".to_string();
        t.wine.cpu_topology = "4:4,5,6,7".to_string();
        t.wine.audio_backend = "disabled".to_string();
        t.dll_overrides.push(DllOverride {
            dll: "ntdll".to_string(),
            mode: "b".to_string(),
        });
        t.services_mode = ServicesMode::Essential;

        let text = toml::to_string(&t).unwrap();
        let back: Tweaks = toml::from_str(&text).unwrap();
        assert_eq!(t, back);

        let defaults = Tweaks::default();
        let text = toml::to_string(&defaults).unwrap();
        let back: Tweaks = toml::from_str(&text).unwrap();
        assert_eq!(defaults, back);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let t: Tweaks = toml::from_str("perf_preset = \"overdrive\"").unwrap();
        assert_eq!(t.perf_preset, PerfPreset::Overdrive);
        assert_eq!(t.graphics.wsi_present_mode, "mailbox");
        assert_eq!(t.box64.bigblock, 2);
        assert_eq!(t.services_mode, ServicesMode::Full);
    }
}
