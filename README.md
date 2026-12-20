[English](README.md) | [Русский](README_ru.md)

# TermuxDeck

Native game launcher for **Termux** on Android aarch64, written in Rust. No
proot, no chroot, no root: one binary, one data directory, one isolated Wine
prefix per game.

```
┌─ TermuxDeck ────────────────────────────────┐
│  Games              │  Details              │
│  > The Witcher 3    │  Container: witcher   │
│    Hollow Knight    │  Driver:    turnip-25 │
│    Portal           │  DXVK:      2.5.3     │
│                     │  [Enter] launch       │
└─────────────────────────────────────────────┘
```

## What it is

TermuxDeck runs Windows games through Wine or Proton-GE, adding Box64 or
FEX-Emu when the Wine build needs x86 translation. Every game gets its own
graphics driver stack, its own Wine container
and its own environment. Nothing is installed into `$PREFIX/lib`: the Vulkan
loader, the ICD manifest and the DLL overrides are passed to the game process
only.

Two frontends share the same `tdeck-core` launch pipeline:

* a `ratatui` terminal UI for plain Termux sessions;
* an `imgui` cockpit for live Wayland or X11 sessions.

The binary picks the right one automatically, or you can force either with a
flag.

## Why TermuxDeck

* **Driver isolation.** A driver has a Vulkan ICD (`libvulkan_*.so` or AdrenoTools `vulkan.*.so`). TermuxDeck
  generates a private `icd.json` with an absolute `library_path` and exports
  `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` and `LD_LIBRARY_PATH` for that game
  only. Swapping Turnip, Mesa KGSL or software rendering never breaks another
  game and never touches the system prefix.
* **One container per game, or shared.** A container is a complete
  `WINEPREFIX`. Point several profiles at the same `container` name when they
  are compatible, or give every game its own prefix.
* **Correct session behaviour.** Outside a display server TermuxDeck focuses
  the selected Android X11 client's activity (`termux-x11-extra` or
  `termux-x11`), starts that client, waits for its socket and runs the game on
  a virtual Wine desktop. Inside Wayland or X11 it launches the game as a
  normal compositor-managed window instead.
* **Clean environment.** The child process starts from an explicit whitelist,
  not from the whole Termux environment. Per-game `[env]` values have the final
  say, apart from the forced session invariants.
* **Cockpit control.** Three primary work areas — Quick Test & Games, Containers
  and Drivers & Hub — plus the secondary Advanced Overrides and Logs windows
  share one fixed top bar with layout presets, live telemetry and `KILL ALL WINE`.
  The TUI remains for terminal-only sessions.
* **Per-game tuning.** A typed `[tweaks]` table covers Turnip/Mesa,
  DXVK/VKD3D, Box64 and Wine. Named presets write the same variables the cockpit
  edits; `[env]` still has the final word, apart from the forced temp, DRI3 and
  preload invariants.

## Architecture

| Crate | Role |
|---|---|
| `tdeck-core` | models, TOML store, tweaks, telemetry, system runner discovery, album resolution, ad-hoc `.exe` launches, the ICD smoke test, `container_runner` for standalone container launches, session detection, isolation, launch pipeline |
| `tdeck-tui` | `ratatui` + `crossterm` terminal frontend |
| `tdeck-gui` | cockpit frontend: `imgui-rs` over SDL2 + GLES; `theme`, `topbar` and three work areas plus the secondary Advanced Overrides and Logs windows in the `win_*` modules |
| `tdeck-cli` | the `tdeck` binary, subcommands, frontend auto-selection, and the `container` (including `container exe`), `driver` and `runners` commands over `container_runner` |

`crates/tdeck-cli` defaults to `default = ["sdl2"]`, so a plain
`cargo build --release` includes both the TUI and the cockpit. Build with
`--no-default-features` for a TUI-only binary; SDL2 is still required for the
default build.

The cockpit needs no new crates. Telemetry reads `/proc` and `/sys` directly,
needs no root, and degrades to empty fields when a kernel omits a file.

## Requirements

Android aarch64 inside Termux. Required:

```bash
pkg install rust git clang pkg-config vulkan-headers libandroid-shmem
```

Optional, depending on what you use:

```bash
pkg install sdl2 mesa                # native GUI (SDL2 + GLES), default build
pkg install wine                     # a system Wine runner
pkg install termux-x11-nightly       # standard X11 client for desktop launches
pkg install x11-repo                 # if a package needs the X11 repository
pkg install vulkan-tools             # tdeck driver test / Test Vulkan ICD
pkg install curl tar unzip zstd xz binutils   # discovery / Remote Hub helpers
```

`termux-x11` and `termux-x11-extra` are separate, external Android X11 clients
and may be installed side by side. The standard client comes from
`pkg install termux-x11-nightly`. The Extra client is distributed as a separate
APK plus companion package; follow its release notes for the matching companion
package. Both binaries live in `$PREFIX/bin` as
`termux-x11` and `termux-x11-extra`. `tdeck doctor` reports both, as
`x11 standard` and `x11 extra`, with `found: <path>` or `not found`.

Box64 or FEX-Emu are optional CPU translators. Box64 is required only for
x86/x86_64 Wine builds. Recommended order: system Termux Wine and Box64 first
(`pkg install x11-repo tur-repo && pkg install wine-stable box64`), then native
Hangover/box64-termux from the Hub
(`tdeck hub install hangover-termux && tdeck hub install box64-termux`), or put a
build under `runners/` (see [Runners](#runners)). `tdeck doctor` prints
`x11-repo` and `tur-repo` status plus those same `hint` and `no-pkg` lines when
Wine or Box64 is missing.

Tweaks and the cockpit need no new packages. Telemetry is best effort: it reads
`/proc` and `/sys` without root, and some kernels omit parts of it.

## Install

Default build with both frontends:

```bash
git clone https://github.com/OceanSt0ne/termux-deck
cd termux-deck
cargo build --release                # TUI + native GUI (SDL2 is the default)
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

TUI-only fallback, when SDL2 is unavailable:

```bash
cargo build --release --no-default-features
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

## Quick start

```bash
tdeck                               # first run bootstraps the data root and opens a frontend
tdeck init --sample                 # optional: write games/example.toml
tdeck import-driver turnip-25 ~/drivers/turnip   # add a custom driver
tdeck driver test system            # smoke-test host Vulkan through the virtual driver
tdeck container exe default /sdcard/Download/game.exe   # run an ad-hoc .exe
tdeck list                          # every profile and its components
tdeck doctor                        # session, tools, paths, /dev/shm
tdeck --tui                         # force the terminal UI
tdeck --gui                         # force the native window
tdeck run example                   # launch one game, no interface
```

`init` is idempotent: it creates the directory tree and a `default` Win64
container, and with `--sample` writes `games/example.toml` if it does not exist.
`list` and `doctor` exit with code `2` when a profile fails to parse, so they
are script-friendly.

## Zero-config bootstrap and auto-discovery

Every invocation creates the data root and its subdirectories on demand, plus a
`default` Win64 container recorded in `.tdeck-container.toml`. There is no
mandatory setup step; `tdeck` can open a frontend directly.

A virtual `system` driver is always first in the driver list. It runs without
`VK_ICD_FILENAMES` or `LD_LIBRARY_PATH` overrides, so it uses the host Vulkan
and Mesa. `example.toml` and new profiles use `driver = "system"` and work
before any custom driver is imported.

System Wine builds are registered as runners without symlinks. `auto_discover`
and `doctor` scan `<PREFIX>/opt/hangover-wine/bin/hangover-wine`,
`<PREFIX>/bin/hangover-wine`, `<PREFIX>/glibc/bin/wine` and `<PREFIX>/bin/wine`
(and `wine64` when `wine` is absent), then register the ready runners
`hangover-wine`, `glibc-wine` and `system-wine` — labelled `system hangover-wine`
and so on — with the sibling `wineserver` or `$PREFIX/bin/wineserver`. `resolve`
recognises those names, and `tdeck runners`, `tdeck doctor` and both frontends
list them before installed `runners/` entries. No manual symlink is needed.

Auto-discovery scans `/sdcard/Download`, `$HOME`, `$HOME/TermuxDeck`,
`$PREFIX/lib`, `$PREFIX/opt`, `$HOME/mesa*` and `$HOME/kgsl*`. It recognises
driver directories with `lib/libvulkan_*.so` or AdrenoTools `meta.json` + `vulkan.*.so`, runner directories with
`bin/wine` or `bin/wine64`, and DXVK DLL directories. Archives in `.tar.zst`,
`.tzst`, `.tar.xz`, `.txz`, `.tar.gz`, `.tgz`, `.zip` and `.deb` form are
extracted into `cache/` and then imported. Discovery is idempotent, local-only,
and skips hidden directories, `.git`, `target`, `node_modules` and its own data
root. Entry points: TUI `i`; cockpit Quick Test & Games **Import / Scan**.

## Remote Hub

The Remote Hub reads a catalogue from `hub.toml` in the data root; when the file
is absent it uses the built-in catalogue. The built-in catalogue ships only
native Bionic/Termux-compatible sources, in this order:

| Source | Kind | What it brings |
|---|---|---|
| `hangover-termux` (`alexvorxx/hangover-termux`) | runner | native Hangover Wine for Termux Bionic, no proot — recommended; asset `hangover` |
| `box64-termux` (`wirawira941/box64-termux`) | runner | prebuilt Box64 for Termux ARM64 — recommended; asset `termux_arm64` |
| `purple-turnip` (`MrPurple666/purple-turnip`) | driver | Purple Turnip Vulkan driver for Adreno; asset `turnip` |
| `termux-desktop-turnip` (`sabamdarif/termux-desktop`) | driver | Mesa Freedreno/Turnip for Termux ARM64; asset `mesa-freedreno` |
| `DXVK` (`doitsujin/dxvk`) | DXVK | Direct3D 9/10/11 to Vulkan |
| `dxvk-sarek` (`pythonlover02/DXVK-Sarek`) | DXVK | DXVK-Sarek for Vulkan 1.1/1.2; asset `sarek` |

The TUI and the cockpit show the same six builtin Hub sources from core:
`hangover-termux`, `box64-termux`, `purple-turnip`, `termux-desktop-turnip`,
`DXVK` and `dxvk-sarek`.

## WinHub catalogs

The built-in catalogue now includes Winlator catalogs and GPU driver repos,
expanding the total to 14 builtin sources. Winlator catalog entries are
converted from release tags into `contents.json`/`pack.json` entries; their
`type`, `verName`/`versionName`, `verCode`, `remoteUrl`/`url`, and `channel`
fields map to release versions.

- **Winlator catalogs:**
  - `winhub-banner` → `The412Banner/winlator-contents` `contents.json`
  - `winhub-stevenmxz` → `StevenMXZ/Winlator-Contents` `contents.json`
  - `winhub-arihany` → `Arihany/WinlatorWCPHub` `pack.json`
- **GPU driver repos:**
  - `k11mch1-drivers`
  - `winnative-drivers`
  - `banners-turnip`
  - `whitebelyash-drivers`
  - `stevenmxz-drivers`

`tdeck hub versions <id>` lists up to 15 release tags with suitable assets and
catalog entry metadata; `tdeck hub install <id> --version <verName>` installs a
specific catalog entry (e.g. `tdeck hub install winhub-banner --version dxvk-3.2.1`).

The TUI `[5] Remote Hub` category filter cycles with `c` through
`All`, `GPU Drivers`, `DXVK`, `D7VK`, `VKD3D`, `Box64`, `WOWBox64`, `FEXCore`,
`Wine`, `Proton`. The `/` key searches the catalog, `r` force-refreshes, and the
picker lists filtered entries.

`.wcp`, `.wcp.xz`, `.wcp.zst`, `.tzst` and `.tar.zst` archives are auto-detected
by magic bytes (zstd/xz/gzip/bzip2/raw tar/zip). The contained `profile.json` is
parsed and components are routed as follows:
  - DXVK/D7VK → `dxvk/<name>`
  - VKD3D → `vkd3d/<name>`
  - Box64/WOWBox64/FEXCore → `translators/<name>`
  - Wine/Proton → `runners/<name>` via the AdrenoTools bridge

No false `arm64` filename rejection is applied for `.wcp`/`.zip` files (Windows
PE DLLs / translators work on aarch64); Banners/WinNative Linux/Wayland variants
are filtered, and standard Android zips are preferred.

```toml
# ~/.local/share/termux-deck/hub.toml
[[sources]]
name = "winhub-banner"
kind = "runner"
repo = "The412Banner/winlator-contents"
```

```toml
# ~/.local/share/termux-deck/hub.toml
[[sources]]
name = "turnip-main"
kind = "driver"
repo = "MrPurple666/purple-turnip"
asset = "turnip"
description = "Purple Turnip Vulkan driver for Adreno"

[[sources]]
name = "dxvk-latest"
kind = "dxvk"
repo = "doitsujin/dxvk"

[[sources]]
name = "my-runner"
kind = "runner"
url = "https://example.com/wine-build.tar.zst"
```

A download accepts a catalogue name, an `owner/repo` pair, or a direct archive
URL. For GitHub, TermuxDeck queries releases through the API; the latest release
stays the default. `tdeck hub versions <id_or_repo>` prints up to 15 release
tags, the publication date when available, suitable asset names, and
`(source build)` when a release has no suitable binary, notably Box64.
`--version <tag>` pins a release and `--asset <name>` selects an exact asset.
Checksum and source-only files are rejected. Termux Desktop
requires an `arm64`/`aarch64` asset, Purple Turnip prefers ARM builds,
Hangover accepts the Termux `bionic` build with asset `hangover`, Box64 requires
`aarch64`/`arm64` with asset `termux_arm64`, DXVK-Sarek requires `sarek`, and
official DXVK uses the `.tar.gz` x64/x32 DLLs. Downloads go through `curl`;
`.adpkg`, `.deb`, `.wcp`,
`.wcp.xz`, `.tar.bz2` and plain `.tar` are recognised by extension or magic and
extracted. `.deb` packages are unpacked with `ar x` followed by their
`data.tar.*` payload. Progress does not parse curl's stderr: a monitor polls the
partial file size and the `Content-Length` header every 150 ms, so percentage,
transferred/total size and speed update smoothly. Installed folder names include the tag — the lowercased source name
plus tag — so versions sit side by side, for example
`runners/hangover-termux-11.23`, `drivers/purple-turnip-v26.1.0` and
`dxvk/dxvk-2.5.3`. Driver archives land under `drivers/<name>/lib/` with a
generated `icd.json`; runner archives land under `runners/<name>/`.

Box64 is special: when a release ships an `aarch64`/`arm64` binary it is
installed as `runners/box64-<tag>/bin/box64`; otherwise TermuxDeck downloads the
release `tarball_url` and builds it with
`cmake -B build -DTERMUX=1 -DARM_DYNAREC=ON -DCMAKE_BUILD_TYPE=RelWithDebInfo`
followed by `cmake --build build -j<nproc>`, then installs the same path. The
source build requires both `cmake` and `clang` and streams `[XX%]` progress as
`Compiling Box64 (CMake)`. A system `$PREFIX/bin/box64` is adopted at bootstrap
as `runners/box64-system/bin/box64`; when no Box64 is present the launch log
suggests `pkg install tur-repo && pkg install box64`. Custom entries use
`[[sources]]` with kind `driver`, `runner` or `dxvk`. The network is touched
only when you invoke a download.

Entry points: in the cockpit, the **Remote Hub** modal lists every built-in
repository with its description, its `Driver`/`Runner`/`DXVK` category and an
**Install** button, while still accepting a custom `owner/repo` or archive URL.
**Fetch Versions** loads the release list in the background, a
`Version / Release` selector shows each tag with its suitable assets, and
**Install Selected Version** installs the pinned tag; status and errors stream
to Logs → `LIVE LOG`. Large downloads show a live progress bar in
both the Remote Hub modal and Logs, with the item name, percentage,
transferred/total size and speed; after the transfer it reports `Extracting` and,
for a Box64 source build, `Compiling Box64 (CMake)`. The existing latest-release
install stays.
In the TUI, open tab `[4] Remote Hub` and press `v` or `Enter` on the highlighted
source to open the version picker; `Up`/`Down` (`j`/`k`) selects a tag, `Enter`
installs it and `Esc` closes the picker. `i` still installs the latest release,
and `/` opens the custom-source form; `m` still jumps there from the Library.

Release lists are cached per source for 10 minutes. Press `r` on `[4] Remote Hub`
(or inside the release picker) to force a GitHub refresh; normal opening and
installing reuse the cache. `tdeck hub versions` uses the same cache; only the
TUI `r` binding forces a GitHub refresh. Releases with no downloadable binary
assets are omitted, and pinning such an upstream tag returns an actionable "no
downloadable binary asset" error.

From a shell, `tdeck hub list` prints the catalogue,
`tdeck hub versions <id_or_repo>` prints releases, and
`tdeck hub install <id_or_repo> [--kind driver|runner|dxvk] [--version <tag>] [--asset <name>]`
downloads one source.

## Cockpit GUI

The `imgui` frontend is a Lazarus-style cockpit on a deep tactical desktop.
Three primary work areas are visible by default; each is a movable, collapsible
window, and two secondary windows start hidden.

| Area | Window title | Contents |
|---|---|---|
| **Quick Test & Games** | `Quick Test & Games` | games list, search, details, add/edit/delete, launch, perf preset, plus a `QUICK TEST` input for an arbitrary `.exe` (hint `/sdcard/Download/game.exe`), a `Run .exe` button and a `Benchmark HUD (DXVK_HUD=fps,gpuload,devinfo)` checkbox |
| **Containers** | `Hangar - Containers & Overrides` | searchable prefixes, status, `Launch Desktop`, `File Manager`, `WineCfg`, `Regedit`, `Cmd`, `Kill Prefix`, `Delete Container`, and the saved Driver/Runner/DXVK/X11/resolution defaults |
| **Drivers & Hub** | `Drivers & Hub` | driver search/list, `Test Vulkan ICD`, a bounded result panel, a compact HUB source list with `Open Remote Hub` and `Auto-Scan`, DXVK builds, container/runner for the selected game, Turnip/Mesa, DXVK/VKD3D and Display settings |

Secondary windows, hidden by default:

* **Advanced Overrides** (`Advanced Overrides`) — Box64/Wine tuning;
  `Box64 DynaRec (Advanced)` is a collapsed header by default.
* **Logs** (`Avionics Telemetry - Live Logs & System Monitor`) — filtered live
  log and system monitor.

The fixed top bar is a Lazarus Component Palette with `[1] Quick Test`,
`[2] Containers`, `[3] Drivers`, `[4] Advanced` and `[5] Logs`; it toggles every
window and also carries the session indicator and live telemetry chips.
`KILL ALL WINE` remains in the top bar. The three layout presets are
`Default Cockpit`, which shows areas 1-3, `Containers Focus`, which shows 2-3,
and `Full Tuning`, which shows all five. `F5` launches the selected game.

The Containers area is **Hangar - Containers & Overrides**: searchable container
cards show arch, game count, status (`RUNNING` with a process count, or
`stopped`), Windows version and the default driver, runner, DXVK, resolution,
X11 client and preset. **LAUNCH DEFAULTS** adds a `Runner` dropdown sourced from
`runners/` plus the system `PATH`, and an `X11 Client` combo with `Auto`,
`termux-x11-extra` and `termux-x11`, saved with the rest of the container
defaults. The `Runner` dropdown shows installed versions with
architecture/Box64 hints such as `hangover-termux-11.23 [aarch64]` (an imported
x86_64 runner shows `[x86_64 -> box64]`); the saved value remains the raw runner
name. Driver choices show full versioned names such as
`purple-turnip-v26.1.0`. A short status line under the action buttons reports the
last action.

Visible actions are **Launch Desktop**
(`explorer /desktop=TermuxDeck,<resolution>`), **File Manager**, **WineCfg**,
**Regedit**, **Cmd**, **Kill Prefix** (`wineserver -k` scoped by `WINEPREFIX`),
**+ New Container**, clone and a red **Delete Container** button. The first
**Delete Container** click arms it as `Confirm Delete '<name>'`; the second
click deletes the container, while **Cancel** or `Esc` aborts. Games that used
the container are moved to the `default` container and their profiles are
saved. These actions use the current unsaved UI values for driver, runner, DXVK,
resolution and X11 client, so you can try a combination without saving it. From
code, `tdeck_core::containers::delete_container(paths, name, force, games)`
deletes the directory; with `force == false` it detaches games to `default`
first, with `force == true` it leaves game profiles untouched. **File Manager**
runs `winefile` first and, if that command exits with a failure, retries the
same launch plan with `explorer.exe`. Launch stdout, stderr and errors stream
into Logs → `LIVE LOG`. Window glyphs are plain ASCII (`|`, `>`, `-`, `*`) so
they render in the SDL font.

Each container stores its launch defaults in `.tdeck-container.toml`: default
driver, runner, DXVK build, resolution, Box64 perf preset and X11 client
(`default_x11_backend`). They are used for direct launches with no game profile,
so a container can be launched without any `.exe`; CLI overrides apply to that
launch and do not rewrite the stored defaults. **Drivers & Hub** can change the
selected game's container and Wine runner.

Modal forms cover **Add Game**, **New Container**, **Auto-Scan/Import**,
**Remote Hub** and **Edit**. The Remote Hub modal lists every built-in
repository with its description, its `Driver`/`Runner`/`DXVK` category and an
**Install** button, plus **Fetch Versions**, a `Version / Release` selector
showing each tag with its suitable assets, and **Install Selected Version**; the
existing latest-release install stays. It keeps custom `owner/repo` and URL
input, and status or errors stream to Logs → `LIVE LOG`. The theme is a deep
tactical desktop (`#0B0E14`), `#121721` panels, cyan `#00E5FF` accent and amber
`#FFB300` warnings.

A real window needs a live Wayland or X11 session; `--gui` is refused in a
terminal session. The default build includes SDL2. For a TUI-only fallback,
build with `--no-default-features`.

## Tweaks and presets

Every profile may carry a `[tweaks]` table. It is backward compatible: the
field uses `#[serde(default)]`, and a default table is omitted when the profile
is written, so older files load unchanged.

* **Graphics:** `tu_debug`, `wsi_present_mode`, `mesa_no_error`,
  `gl_version_override`, `glsl_version_override`, `dxvk_hud`, `dxvk_async`,
  `dxvk_state_cache`, `dxvk_frame_rate`, `vkd3d_config`, `dpi`,
  `offscreen_mode`, `video_memory_mb`, `mouse_warp`.
* **Box64:** `bigblock`, `strongmem`, `safeflags`, `fastnan`, `fastround`,
  `x87double`, `wait`, `callret`, `aligned_atomics`, `log`, `nobanner`,
  `showsegv`.
* **Wine:** `esync`, `fsync`, `large_address_aware`, `staging_shared_memory`,
  `cpu_topology`, `audio_backend`, `pulse_latency_ms`.
* **Profile:** `dll_overrides`, `services_mode` (`full` or `essential`) and
  `perf_preset`.

Presets are **Battery**, **Balanced**, **Overdrive**, **Mobox Extreme**,
**Unity Fix** and **Custom**. The Advanced Overrides window labels Battery as
*Stability* and Overdrive as *Performance*. The generated environment includes
`TU_DEBUG`, `MESA_*`, `DXVK_*`, `VKD3D_CONFIG`, `WINE_DPI`,
`WINE_OFFSCREEN_MODE`, `WINE_VIDEO_MEMORY_MB`, `WINE_MOUSE_WARP`, `BOX64_*`,
`WINEESYNC`/`WINEFSYNC`/`WINE_LARGE_ADDRESS_AWARE`/`STAGING_SHARED_MEMORY`,
`WINE_CPU_TOPOLOGY`, `WINE_AUDIO_DRIVER`, `PULSE_LATENCY_MSEC` and
`WINEDLLOVERRIDES`. It is applied after the driver and DXVK variables and before
`[env]`, so `[env]` still wins.

Container services `essential` disables `plugplay`, `spooler` and `wuauserv`;
selecting Windows 10, 11, 7 or XP updates `system.reg`. `C:` is the prefix,
while `D:` → `/sdcard/Download` and `E:` → `/sdcard/Games` are auto-mapped for a
new container only when those targets exist; any drive can be remapped.
Containers can be cloned, and DLL overrides plus custom `[env]` entries are
editable from the Containers area. Per-container defaults are stored in each
container's `.tdeck-container.toml`, separately from a game's `[tweaks]`; a
direct container launch takes the driver, runner, DXVK, resolution, X11 client,
full tweak table and `[env]` map from that metadata, and CLI overrides do not
rewrite it. The TUI `t` tweaks editor edits every game tweak, DLL override and
`[env]` entry, or the selected container's stored defaults, with the same presets
and knobs as the cockpit.

## Game profiles

Each game is one TOML file: `games/<id>.toml`. The schema is flat, with
optional `[tweaks]` and `[env]` tables at the end. A complete example:

```toml
id = "witcher3"
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro"]

container = "witcher"
driver = "system"
dxvk = "2.5.3"
resolution = "1280x720"
runner = "wine"
x11_backend = "auto"
arch = "win64"
working_dir = "C:/Games/Witcher3/bin/x64"
description = "DX12 build with DXVK 2.5.3"

[tweaks]
perf_preset = "balanced"
services_mode = "full"

[tweaks.graphics]
tu_debug = ["noconform", "gmem"]
wsi_present_mode = "mailbox"
mesa_no_error = true
dxvk_hud = ["fps", "gpuload"]
dxvk_frame_rate = 60

[tweaks.box64]
bigblock = 2
strongmem = 1
safeflags = 1
fastnan = true
fastround = true

[tweaks.wine]
esync = true
fsync = true
large_address_aware = true
cpu_topology = "4:4,5,6,7"

[[tweaks.dll_overrides]]
dll = "d3d11"
mode = "n,b"

[env]
WINEDEBUG = "-all"
```

`title` and `executable` are required. Field reference:

| Key | Required | Default | Meaning |
|---|---|---|---|
| `id` | no | file name | profile id: letters, digits, `.`, `-`, `_` |
| `title` | yes | — | display name |
| `executable` | yes | — | absolute path, `C:/...`, or a path inside the container's `drive_c` |
| `args` | no | `[]` | extra game arguments |
| `container` | no | `default` | Wine container name |
| `driver` | yes | — | `system` or a directory under `drivers/` |
| `dxvk` | no | none | optional release under `dxvk/`; omitted leaves the prefix untouched |
| `resolution` | no | `1280x720` | `WIDTHxHEIGHT` for a container desktop's virtual Wine desktop |
| `runner` | no | `wine` | `wine`, `system`, or a directory under `runners/` |
| `x11_backend` | no | `auto` | `auto`, `termux-x11-extra` or `termux-x11`; client used for the Wayland fallback and terminal auto-start |
| `arch` | no | `win64` | `win64` or `win32` |
| `working_dir` | no | executable directory | process working directory |
| `description` | no | none | free-form note for the interface |
| `[env]` | no | empty | game-only variables; override everything else |
| `[tweaks]` | no | default | per-game tuning; see [Tweaks and presets](#tweaks-and-presets) |

`id` defaults to the file name, `container` to `default` and `arch` to `win64`.
`[env]` has final precedence over every other source of environment variables;
`[tweaks]` is optional and is omitted from the file when it equals the default.

## Command line

| Command | What it does |
|---|---|
| `tdeck` | open the TUI outside a display session, the cockpit inside Wayland/X11; desktop, tool and game launches from that TUI start Termux:X11 automatically |
| `tdeck --tui` | force the terminal interface |
| `tdeck tui` | launch the terminal cockpit directly (same as `--tui`) |
| `tdeck deps [--repair]` | print host runtime dependencies and optionally install missing X11/DRM/Vulkan packages |
| `tdeck --gui` | force the cockpit window; errors if no live Wayland/X11 session |
| `tdeck --root DIR` | use an explicit data root for this run |
| `tdeck run <game-id> [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | launch one profile and forward its output |
| `tdeck init [--sample]` | create the layout, `default` container and optional example |
| `tdeck clean [--dry-run]` | remove test clutter: every container directory except `default`, and every game profile whose container is not `default` or that matches test naming (`rt-*`, `rv*`, `wh-*`, `smoke-*`, `test-*`, `fresh-*`, `perf*`); preserves `default` container, real user games targeting `default` (e.g. `aio32.toml`/`aio64.toml`), and all downloaded drivers/DXVK/VKD3D/translators/runners/cache. `--dry-run` lists without deleting. TUI: System → "Clean test artifacts" |
| `tdeck import-driver <name> <dir> [--force]` | copy a driver, preserve its `lib/` and `lib64/` directories, and generate `icd.json` |
| `tdeck driver list` | print every driver, including the virtual `system` driver |
| `tdeck driver test <name>` | validate that driver's `icd.json`, resolve its `library_path`, then run `vulkaninfo --summary` with its Vulkan environment; exit `0` on success, `1` on failure |
| `tdeck list` | print every profile with container, driver, DXVK and resolution |
| `tdeck doctor` | print session, GUI backend, counts, both X11 clients, tool locations (including a Hub-installed `runners/box64*/bin/box64`), a `system runners` section with candidate names and paths, a `vulkaninfo` line, `x11-repo`/`tur-repo` status, an install `hint` and `no-pkg` line when Wine/Box64 are missing, a `shmem` line and `/dev/shm`, and a runtime deps section (libxcb, libx11, libxshmfence, libdrm, vulkaninfo, termux-x11) |
| `tdeck hub list` | print the built-in and `hub.toml` sources with id, kind and repository |
| `tdeck hub versions <id_or_repo>` | print up to 15 release tags, dates and suitable assets; source-build releases are marked `(source build)`; also lists WinHub catalog sources (entries listed as tags; `--version <verName>` pins a catalog entry) |
| `tdeck hub install <id_or_repo> [--kind driver\|runner\|dxvk] [--version <tag>] [--asset <name>]` | download and install one Remote Hub source; latest by default, or pin a release tag or exact asset; `--version <verName>` can pin a WinHub catalog entry |
| `tdeck container list` | print every container with architecture, default driver, runner, resolution and game count |
| `tdeck container desktop <name> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | open that container's Wine desktop directly, no game profile; when neither the launch nor the container specifies a resolution, it auto-detects the container's album resolution |
| `tdeck container exe <name> <exe> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | run an ad-hoc `.exe` in that container, without a game profile |
| `tdeck container tool <name> <winefile\|winecfg\|regedit\|cmd> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | run one Wine utility in that container |
| `tdeck container kill <name>` | scoped `wineserver -k` for that prefix only, using `.tdeck-last-runner` first, then the container default, then `wine` |
| `tdeck container create <name> [--arch win64\|win32] [--runner <name>] [--driver <name>]` | create a container and record its defaults |
| `tdeck runners` | print the `wine`/`proton` aliases, then the combined scan (`hangover-wine`, `glibc-wine`, `system-wine`, then installed `runners/<name>` entries) usable with `--runner`, plus a `box64 <path>` line when Box64 is found |
| `tdeck --version` / `tdeck --help` | version and full help |

`--root` is global and works with every subcommand. `--tui` and `--gui`
conflict on purpose. The data root can also be set with `TERMUX_DECK_HOME`.

## Cockpit TUI

`tdeck tui` (and `tdeck` in a terminal session) opens a dark, bordered
multi-pane cockpit built on `ratatui`. A `ClearDebouncer` clears the terminal
at startup (~300 ms) and 150 ms after the last `Event::Resize` so rapid
mangowm/Ghostty resize sequences `52x774 → 1742x51 → final` reset the 150 ms
timer; startup 300 ms deadline preserved, before redrawing at stabilized size.

* **Left** — a navigation tree for the six views with live counts and running
  dots, plus a summary card: active driver verdict, containers running, RAM use,
  and download/task progress.
* **Center** — a tabbed workspace: `[1] Launch & Games`, `[2] Containers`,
  `[3] Drivers`, `[4] Settings & Tweaks`, `[5] Remote Hub`, `[6] Logs`.
* **Right** — a context inspector: container details and quick actions, the
  selected driver's `vulkaninfo` verdict, or the highlighted Remote Hub release
  and its assets.
* **Bottom** — a Vim-style status bar with a colored `NORMAL` / `EDIT` /
  `BUSY` pill, the active target (`container · driver · dxvk`) and width-aware
  key hints. On narrow screens it reflows to two lines and abbreviates instead
  of clipping.

The layout is responsive: at `>=120` columns all three panes are visible; at
`105–119` columns the sidebar narrows and the inspector becomes a 38% pane under
the workspace; below `105` columns (portrait phones) the sidebar is hidden by
default, the workspace and inspector stack, and `z` opens the sidebar as a
drawer. `i` toggles the inspector between expanded and a compact 3-row strip.
The tab bar uses full labels from 125 columns, medium labels from 82 and
compact labels below that, and always keeps `[1]`–`[6]` reachable. The tab
strip spans the full terminal width; `[3] Drivers` owns local driver import and
ICD tests, while `[5] Remote Hub` is the GitHub Releases browser with cached
version pickers and download progress.

The TUI exposes every GUI setting inline: container create/clone/delete with
Windows version, services, drive maps and launch defaults; per-launch runner,
driver, DXVK, resolution and X11 backend; ad-hoc `.exe` with Benchmark HUD;
driver import/search/ICD test and the embedded Remote Hub browser with cached
releases, version picker and download progress; DXVK HUD, DXVK/VKD3D, Mesa,
display and Box64/Wine toggles; a `KEY=VALUE` environment editor for the game
and container defaults; log level filter, scroll and clear; and live
RAM/CPU/GPU/process telemetry. `K` stops all Wine, `d` runs the doctor, and
`?` opens the keybinding overlay.

## Frontends and keys

The TUI is always available. In a live Wayland or X11 session `tdeck` opens the
`imgui` cockpit when the SDL2 backend was compiled in, and falls back to the
terminal cockpit otherwise (with a build hint). With no live display it starts
`tdeck tui` directly. Desktop, tool and game launches from either frontend start
Termux:X11 automatically when no X server is running.

Under `mangowm`/Wayland (`WAYLAND_DISPLAY` set), GUI uses native Wayland
(`SDL_VIDEODRIVER=wayland`) with `LIBGL_ALWAYS_SOFTWARE=1` first, then
`MESA_LOADER_DRIVER_OVERRIDE=zink` and plain Wayland fallbacks; it never opens
an X11 connection, avoiding Xwayland `X connection to :1 broken` crashes. When
stdout is a terminal, bare `tdeck` launches the GUI in an isolated
`--gui-worker` subprocess and, if the worker crashes or exits non-zero, logs the
status and automatically runs `tdeck-tui` in the same terminal instead of
dropping back to the shell. `--gui` still errors instead of falling back;
`tdeck tui`/`--tui` always render directly on the current terminal PTY with no
GUI worker or Termux:X11 activity.

Terminal keys:

| Key | Action |
|---|---|
| `1`..`6` | switch view: Launch & Games, Containers, Drivers, Settings & Tweaks,
  Remote Hub, Logs |
| `Tab` / `Shift+Tab` / `0` | cycle focus: sidebar → workspace → inspector |
| `Up` / `k`, `Down` / `j` | move through the active list or settings |
| `Left` / `h`, `Right` / `l` | change a choice or number (`< value >`) |
| `Enter` / `Space` | launch, open, or toggle the focused item |
| `/` | search the current list (games, containers, drivers) |
| `t` | open the full tweaks editor |
| `z` | toggle the sidebar drawer (narrow layout) |
| `i` | toggle the inspector expanded/compact (Containers, Settings, Logs, or when the inspector is focused) |
| `K` | kill all Wine processes |
| `d` | run the doctor (outside a driver/container list) |
| `b` | toggle Benchmark HUD on the Launch view |
| `R` | run the ad-hoc `.exe`, or open its path form |
| `a` / `e` / `i` / `m` | add / edit / import / switch to `[5] Remote Hub` |
| `n` | new container (Launch and Containers) |
| `f` / `w` / `g` / `c` | File Manager / WineCfg / Regedit / Cmd (Containers) |
| `x` / `X`, `y` / `Y`, `c` / `C` | cycle DXVK / runner / container |
| `v` / `Enter` | test the selected driver ICD (Drivers) |
| `v` / `V` / `Enter` | open the Remote Hub version picker (Hub) |
| `i` | import a local driver (Drivers) / install the latest release (Hub) |
| `r` | refresh the driver list (Drivers) / force-refresh releases (Hub) |
| `H` / `/` | add or enter a custom Hub source (Hub) |
| `Delete` / `Backspace` | delete the selected game, container, or setting row |
| `PageUp` / `PageDown` | scroll logs |
| `F5` | launch the selected game |
| `?` / `F1` | keybinding overlay |
| `q` / `Esc` | quit; `Esc` first closes overlays and edit modes |

Inside a modal, `Esc` closes it, `Tab` / `Shift+Tab` / `Up` / `Down` move between
fields, `Enter` submits, and `Backspace` or typing edits the value; `←` / `→`
cycles a choice field. In the tweaks editor, `Up` / `Down` / `Tab` moves rows,
`PageUp` / `PageDown` scrolls, `Enter` saves and `Esc` cancels. Delete prompts
use `y` to confirm and `n` / `Esc` to cancel.

The status bar always shows the mode pill (`NORMAL`, `EDIT` while a field or
search is active, `BUSY` during tasks), the active target
(`container · driver · dxvk`), and as many key hints as fit; narrower terminals
drop whole hints instead of clipping them.

Cockpit actions:

| Input | Action |
|---|---|
| `[1]`..`[5]` top-bar buttons | toggle Quick Test & Games, Containers, Drivers & Hub, Advanced Overrides and Logs |
| layout combo | apply `Default Cockpit`, `Containers Focus` or `Full Tuning` |
| `F5` / Quick Test & Games **Launch** | launch the selected game |
| Quick Test & Games **Delete** | first click arms **Confirm Delete Game '<title>'**, then confirms; **Cancel** or `Esc` cancels |
| **QUICK TEST** + **Run .exe** | run an arbitrary `.exe` in the selected container |
| **Test Vulkan ICD** | validate the selected driver and run `vulkaninfo --summary` |
| **Launch Desktop** / **File Manager** / **WineCfg** / **Regedit** / **Cmd** / **Kill Prefix** | visible buttons in Containers; open the container desktop or tool, or stop that prefix |
| `KILL ALL WINE` | stop `wineserver` and stray Wine processes |
| modal **OK** / **Cancel** | submit or close the form; `Esc` also closes |
| window title bar / collapse arrow | move or collapse that window |

Both frontends can create and delete containers and save or delete game
profiles. The cockpit does not persist its layout to `imgui.ini`.

## Sessions and display modes

TermuxDeck probes for a live display socket in `$XDG_RUNTIME_DIR`, then in
`$PREFIX/tmp` (Termux has no `/dev/shm` and no login session):

* **Wayland** — a live `wayland-*` socket. TermuxDeck adopts a live X11 display
  when one is available; otherwise it starts `Xwayland` and falls back to the
  selected termux-x11 client. The game runs as a normal window with both
  `WAYLAND_DISPLAY` and `DISPLAY` forwarded. `DISPLAY` is required because Wine
  speaks X11.
* **X11** — a live X11 socket. The game runs as a normal window on that display.
  Detection checks `DISPLAY`, and when it is unset it scans
  `$XDG_RUNTIME_DIR/.X11-unix/X<N>` and adopts the first live socket (for
  example `:0`) automatically.
* **Terminal** — no live display at startup; the TUI only. Desktop, tool and
  game launches start the selected Termux:X11 client automatically when no live
  X11 server is available, on the session display or `:0`, focus its Android
  activity, wait for `$PREFIX/tmp/.X11-unix/X<N>` and set `DISPLAY`. With no
  client installed the launch fails with installation guidance, and `--gui` is
  refused because it needs a live Wayland/X11 session.

### Xwayland DRI3 fallback

When the selected display is Xwayland without DRI3 support, or under a Wayland
session (`mangowm`), `tdeck` now **forces Termux:X11 on `:0`** instead of
starting on a free display such as `:1`. It auto-starts `termux-x11-extra :0`
(preferred) or `termux-x11 :0` if `$PREFIX/tmp/.X11-unix/X0` is not listening,
adopts/focuses an existing Termux:X11 `:0`, and only uses the next free display
if `:0` itself is an Xwayland/no-DRI3 server.

Log messages include `tdeck: DISPLAY :2 is Xwayland/no DRI3 — forcing
Termux:X11 on :0` / `tdeck: DISPLAY :2 is under a Wayland session — forcing
Termux:X11 on :0`. The Android activity is foregrounded with
`am start --user 0 -n com.termux.x11/.MainActivity`. `DISPLAY` is set to `:0`.

Forced environment variables: `LD_PRELOAD` starts with
`$PREFIX/lib/libandroid-shmem.so`, `LIBGL_DRI3_DISABLE=1` stays forced. Set
`TDECK_NO_WAYLAND_FALLBACK=1` as a debug opt-out to disable this automatic
fallback. The `tdeck doctor` command will report `display DRI3: missing (Xwayland)
— launches will fall back to Termux:X11` when the active display is Xwayland
without DRI3.

Opt-in native Wayland presentation: `TDECK_WINE_WAYLAND=native` (or
`TDECK_WAYLAND_MODE=native`) keeps `WAYLAND_DISPLAY`, unsets `DISPLAY`, and
runs directly on Wayland when the runner ships `winewayland.drv` (`lib/wine/aarch64-unix/` or `x86_64-unix/`); if the runner lacks it, falls back with a warning and continues with the normal routing.

Live-verified: from mangowm/Xwayland `:2` → Termux:X11 `:0`, `tdeck run aio32`
logged `DISPLAY :0 ... forcing Termux:X11 on :0`, started
`termux-x11-extra :0 -ac`, `session env: DISPLAY=:0`, AIO printed
`host: D3D11` + `first frame: presented OK`, no `No DRI3 support detected` /
swap-chain errors.

A terminal launch needs no manual server setup:

```bash
tdeck container desktop <name>
```

`X11Backend::Auto` prefers `termux-x11-extra`, then `termux-x11`. A live X11
server is adopted as-is; only a server TermuxDeck started is stopped after the
launch.

Live `:N` across all socket candidates is reused without spawning a duplicate:
stale `$PREFIX/tmp/.XN-lock` / `.X11-unix/XN` dead files are removed before start,
and shared owned `:0` stays alive while other clients or tdeck processes are using
it. Live-verified: no more `exit status: 1` on second `termux-x11-extra :0 -ac`.

A container desktop starts `explorer /desktop=TermuxDeck,<resolution>` without
the redundant `explorer.exe` — the desktop shell itself provides the taskbar and
file manager, giving a single clean virtual desktop (no overlapping legacy
`winefile` windows). Before starting it, TermuxDeck stops any previous Wine
session for that container (`wineserver -k` then `-w`, with a bounded
prefix-process cleanup fallback) and waits up to 15 seconds for other live
`tdeck container desktop <name>` processes to exit so double launches never
stack windows. It populates `drive_c/users/<user>/Desktop/` and
`drive_c/users/Public/Desktop/` (plus existing user desktop folders) with CRLF
`.bat` launchers for every configured game (mapped to `C:\...` or `Z:\...`) and
the utilities `Winecfg.bat`, `Taskmgr.bat`, `CMD.bat` and `FileManager.bat`, so
the desktop icons launch games and tools. The
container desktop resolution is auto-detected with `wm size` when neither the
launch nor the container specifies one: it prefers `Override size`, then
`Physical size`, normalizes to `max(w,h)xmin(w,h)` and falls back to `1600x720`.
An ad-hoc `.exe` is checked before any X11 startup, so a missing file fails in
tens of milliseconds with `launch error: executable not found: <path>`.
Container tools (File Manager, WineCfg, Regedit and Command Prompt) always open
as normal windows, never inside a virtual desktop. A fresh prefix runs
`wineboot -u` once before the real launch. The `wineboot` step is bounded by a
60-second timeout, so a prefix that never finishes provisioning cannot hang the
launcher. A stale `$PREFIX/tmp/.X11-unix/X<N>` socket is removed before a
Termux:X11 client is started. After the main process exits
TermuxDeck waits up to 60 seconds for `wineserver -w`, then runs `wineserver -k`.
Kill operations read the container's `.tdeck-last-runner` first, then its
`default_runner`, then `wine`, and run that runner's own `wineserver -k`
(Box64-wrapped when needed); a game launch records its runner too.

GUI and TUI background work is guarded by `tdeck_core::TaskLock`: a worker holds
a guard for its whole lifetime and a `Drop` guard clears the busy flag even if
the worker panics or the frontend disconnects, so `a background task is already
running` cannot stick. After `Kill Prefix` or `KILL ALL WINE`, the `wineserver -w`
wait exits as soon as no prefix process remains instead of blocking for the 60 s
cap. X11 teardown is logged as `stopping the X11 session` and always runs after
a desktop or tool session.

Client detection checks `$PREFIX/bin/termux-x11-extra` and
`$PREFIX/bin/termux-x11`. `X11Backend` is `Auto` by default and prefers
`termux-x11-extra` when both binaries exist; `termux-x11-extra` and
`termux-x11` force one, and the choice is used by terminal auto-start and the
Wayland X11 fallback. Game profiles may store `x11_backend`, containers store
`default_x11_backend` in
`.tdeck-container.toml`, and every launch accepts
`--x11-backend <auto|termux-x11-extra|termux-x11>` on `tdeck run`,
`tdeck container desktop` and `tdeck container tool`. The cockpit's `X11 Client`
combo is saved with the container defaults.

You can override detection for troubleshooting:

```bash
TERMUX_DECK_SESSION=wayland tdeck
TERMUX_DECK_SESSION=x11 tdeck --gui
TERMUX_DECK_SESSION=terminal tdeck --tui

tdeck run witcher3 --x11-backend termux-x11-extra
tdeck container desktop witcher --x11-backend termux-x11
```

**⚠️ BOX64_DYNAREC_WAIT**: only emit `1` when the tweak is enabled; omitting it entirely when disabled prevents crashes/hangs in 32-bit Wine titles and DXVK under Hangover/Box64 (verified live with AIO Graphics Test, D3D11 via DXVK-Sarek). Do **not** set `wait=0` explicitly — an explicit `0` value is what breaks titles.

## Drivers

A driver is a directory under `drivers/<name>/` with a `lib/` folder that owns
a Vulkan ICD library: Mesa's `libvulkan_*.so` or an AdrenoTools package with
`meta.json` and `vulkan.*.so` (for example `vulkan.adreno.so` or
`vulkan.purple.so`), plus any companion `.so` files and usually EGL/GLES
libraries. Import one with:

```bash
tdeck import-driver turnip-25 ~/Downloads/turnip
```

The source may be the driver root (containing `lib/`) or the library directory
itself. A source `lib64/` directory is preserved next to `lib/`. TermuxDeck
copies the whole tree to `drivers/turnip-25/lib`, including
`meta.json` and every helper `.so`, detects the Vulkan library (Turnip /
Freedreno first, then Adreno / Purple) and writes an absolute-path
`drivers/turnip-25/icd.json`:

```json
{
  "file_format_version": "1.0.0",
  "ICD": {
    "api_version": "1.3.0",
    "library_path": "/home/you/.local/share/termux-deck/drivers/turnip-25/lib/libvulkan_freedreno.so"
  }
}
```

At launch the game receives `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` and a
private `LD_LIBRARY_PATH`. `$PREFIX/lib` is never written. The virtual `system`
driver bypasses this path and uses the host Vulkan stack.

**Vulkan ICD smoke test.** `tdeck driver test <name>` validates `icd.json` as
JSON, resolves its `library_path` to an existing file, then runs
`vulkaninfo --summary` with that driver's `VK_ICD_FILENAMES`, `VK_DRIVER_FILES`
and `LD_LIBRARY_PATH`; the timeout is 20 seconds. The report shows the
ICD/library/vulkaninfo booleans, exit code, message and output. The virtual
`system` driver tests host Vulkan with no private ICD. The same check is
`tdeck driver test <name>` from the CLI, **Test Vulkan ICD** in the Drivers & Hub
area, and `v` (or `Enter`) on `[3] Drivers` in the TUI. If `vulkaninfo` is
absent it reports that with the hint `pkg install vulkan-tools`; the command
exits `0` on success and `1` on failure.

Launch plans and the ICD smoke test put the driver root, `lib`, `lib64`, the ICD
library's parent and every driver subdirectory containing a `.so` ahead of
`$PREFIX/lib` in `LD_LIBRARY_PATH`, so bundled dependencies such as `libdrm.so.2`
resolve before the system prefix.

When a Bionic driver needs a versioned soname that Termux ships unversioned,
TermuxDeck creates a driver-local link in the driver's `lib/` directory, for
example `libdrm.so.2` or `libxcb-dri3.so.0` → the matching `$PREFIX/lib` library.
glibc/Linux-container drivers are skipped, because they need a glibc runtime that
Bionic `vulkaninfo` cannot load.

### AdrenoTools `.adpkg` drivers

An `.adpkg` package (`meta.json` + `vulkan.<name>.so`) is a vendor driver, not a
plain Khronos ICD: its Vulkan entrypoints are local symbols and
`/system/lib64/libnativewindow.so` pulls `libbinder_ndk.so`, which a Termux
process cannot resolve. TermuxDeck therefore builds a small ICD wrapper with the
host compiler the first time such a driver is prepared:

* `runtime/lib/libtdeck_adpkg_icd.so` exports `vk_icdGetInstanceProcAddr`, reads
  the driver's ELF symbol table to find the real entrypoint, and also exports
  the six `AHardwareBuffer_*` functions as the `libnativewindow.so` alias;
* the ICD wrapper now also supports stripped Android Vulkan HAL drivers exporting
  only `HMI` (`hw_module_t` → `open("vk0")` → `hwvulkan_device_t` GetInstanceProcAddr/CreateInstance)
  in addition to ELF symtab entrypoints, and adds `/vendor/lib64` when present;
* `drivers/<name>/adpkg-icd.json` and `icd.json` point at the wrapper;
* launches and `tdeck driver test` set `TDECK_ADPKG_PATH`, prepend
  `runtime/lib` to `LD_LIBRARY_PATH`, and keep `$PREFIX/lib` last.

This makes `purple-turnip` and K11MCH1 `.adpkg` zips pass
`vulkaninfo --summary` and load under `hangover-wine` without root or proot.
Kimchi/K11MCH1, WinNative, Banners-Turnip, whitebelyash and StevenMXZ AdrenoTools zips
all pass `tdeck driver test`.
`clang`/`cc` must be installed; the wrapper is cached and rebuilt only when its
embedded source changes.

### Native Mesa and Termux libraries

Termux ships `libxcb-dri3.so` with an unversioned SONAME while Bionic Mesa builds
ask for `libxcb-dri3.so.0`. `tdeck deps --repair` installs the missing X11/DRM
packages and `runtime/lib` receives the versioned aliases (`libxcb-dri3.so.0`,
`libdrm.so.2`, `libxshmfence.so.1`, …), so a Bionic Mesa driver loads with no
writes to `$PREFIX/lib`.

`termux-desktop` Mesa/Freedreno zips are glibc builds on some releases. They are
detected and skipped deliberately: `tdeck driver test` then validates the host
`mesa-vulkan-icd-freedreno` ICD and says so in the verdict, instead of reporting
a misleading success for a library Bionic cannot load.

## Runners

`tdeck runners` first prints the `wine` and `proton` aliases from `PATH`, then
the combined scan: `hangover-wine`, `glibc-wine` and `system-wine`, then every
installed `runners/` directory. `tdeck doctor` prints them in a `system runners`
section with candidate names and paths. The `runner` field selects the Wine
invocation:

* `hangover-wine`, `glibc-wine`, `system-wine` — ready system runners found
  without symlinks by `auto_discover` and `doctor` in
  `<PREFIX>/opt/hangover-wine/bin/hangover-wine`, `<PREFIX>/bin/hangover-wine`,
  `<PREFIX>/glibc/bin/wine` and `<PREFIX>/bin/wine` (and `wine64` when `wine` is
  absent). Each uses the sibling `wineserver` or `$PREFIX/bin/wineserver`;
  `resolve` recognises the names.
* `wine` or `system` — the `wine` and `wineserver` found on `PATH`. If system
  Wine is absent, TermuxDeck selects the first valid installed directory under
  `runners/` deterministically, not a hard-coded name. With no installed runner
  it returns a clear error that points at Remote Hub, for example
  `tdeck hub install hangover-termux`.
* `proton` or `system-proton` — the `proton` launcher on `PATH`; TermuxDeck uses
  its `files/bin` or `dist/bin` Wine.
* any other name — a directory under `runners/<name>/`. TermuxDeck looks for
  `bin/wine`, `bin/wine64`, `files/bin/wine`, `files/bin/wine64`, `wine` or
  `wine64`, plus the matching `wineserver`.

Downloaded Winlator Wine/Proton runners can be x86-64 ELF (run under Box64) or
glibc-linked; `runners::elf_interpreter` auto-wraps glibc binaries with
`$PREFIX/glibc/lib/ld-linux-aarch64.so.1 --inhibit-cache --library-path ...`.
Note a fresh x86-64 Wine prefix's first `wineboot -u` under Box64 can take 1–2
minutes.

Direct container launches resolve the runner in this order: the CLI `--runner`
flag, then the container's `.tdeck-container.toml` `default_runner`, then `wine`.
`--driver`, `--dxvk`, `--resolution` and `--x11-backend` likewise override the
container defaults, and `--dxvk none` disables a stored DXVK build. Without an
override the defaults are driver `system`, runner `wine`, DXVK off, an
auto-detected album resolution (fallback `1600x720`) and X11 client `auto`.

Installed directories keep the release tag, so multiple versions of the same
runner, driver or DXVK build sit side by side: `runners/hangover-termux-11.23`,
`drivers/purple-turnip-v26.1.0` and `dxvk/dxvk-2.5.3`. Select the version you
want by that directory name. Box64 stays `runners/box64-<tag>/bin/box64`.
Imported runner trees keep the complete extracted layout (`bin/`,
`lib/wine/aarch64-windows/`, `lib/wine/i386-windows/`, `share/wine/` and any
bundled FEX files); launch exports `WINEDLLPATH` and prepends the runner's
`lib`/`lib64` directories to `LD_LIBRARY_PATH` without dropping driver paths.

TermuxDeck reads the ELF `e_machine` of `wine` and `wineserver`: `0x3E` is
x86_64, `0x03` is x86 and `0xB7` is aarch64. If either binary is x86 or
x86_64, Box64 is required. TermuxDeck searches the sorted
`runners/box64*/bin/box64` entries first, then `$PREFIX/bin/box64`. If none
exists, launch stops before spawning with:

`x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first`.
`tdeck doctor` reports a Hub-installed `runners/box64*/bin/box64` instead of
`not found`, and `tdeck runners` prints it as a `box64 <path>` line, so no false
`pkg install box64` hint appears. The launch log adds the system package hint
`pkg install tur-repo && pkg install box64`; an installed
`$PREFIX/bin/box64` is registered automatically as
`runners/box64-system/bin/box64`.

When Box64 is required, both Wine and `wineserver` run through it:
`box64 wine ...` and `box64 wineserver -k`. Native aarch64 Wine, for example
Hangover, runs directly with no Box64 wrapper even when Box64 is installed.

Downloaded Winlator Wine/Proton runners can live in `bin/`, `files/bin/` or
`dist/bin/` layouts. The `resolve_named` function finds `bin/wine`, `bin/wine64`,
`files/bin/wine*`, `dist/bin/wine*` and matching `wineserver`s.

x86/x86_64 ELF runners are auto-wrapped by Box64; glibc-linked ELF runners are
auto-wrapped with `$PREFIX/glibc/lib/ld-linux-aarch64.so.1 --inhibit-cache
--library-path ...`; aarch64/arm64ec runners run directly.

Before launch, `ensure_syswow64_builtins` links a runner's `lib/wine/i386-windows`
builtins into the prefix `syswow64` when missing (preserving DXVK/injected DLLs),
which is what makes 32-bit apps work under x86_64 Wine/Proton runners.

Fresh prefix bootstrap: launching a profile whose executable lives inside the
un-bootstrapped prefix (`C:/windows/system32/cmd.exe`) now runs `wineboot -u`
first (timeout 300 s; slow Box64 first boot is normal), then re-checks the
executable. `wineboot` command construction preserves Box64/glibc-loader/wrapper
chains and `hangover-wine`-style launchers. Cleanup (`wineserver -k/-w`) uses
the same wrapped/glibc-loader command.

Winlator `Proton`/`GE-Proton`/`Wine` runners are invoked directly via their
`bin/wine` (`files/bin/wine`/`dist/bin/wine`), with `WINEDLLPATH`/`LD_LIBRARY_PATH`
/`BOX64_LD_LIBRARY_PATH` pointing at the runner tree.

Live-tested builds (concise): hangover-termux 9.22, system hangover-wine 11.16,
Banner Wine 10/9.20 x86_64, StevenMXZ Wine 9.20 x86_64 + arm64ec, Banner
Proton 11.0-3 x86_64/arm64ec, GE-Proton 11.0-14 x86_64/arm64ec, StevenMXZ
Proton 9 x86_64. All boot and pass `wine cmd /c ver` (`Windows 10.0.19043/19045`);
x86_64 Wine/Proton reach AIO D3D11 (`host: D3D11` + `first frame: presented OK`).
Arm64ec Wine/Proton pass `cmd /c ver`, but their GUI/X11 startup in the runner
currently fails (`wineserver crashed` / `CreateWindow FAILED`) — note this as an
upstream arm64ec Wine/FEX runtime limitation, while launcher/translator wiring is
fixed.

When Box64 is required, both Wine and `wineserver` run through it:
`box64 wine ...` and `box64 wineserver -k`. Native aarch64 Wine, for example
Hangover, runs directly with no Box64 wrapper even when Box64 is installed.

The container directory stores `.tdeck-last-runner`. `KILL ALL WINE`, `Kill
Prefix` and `tdeck container kill <name>` read it first, then the container's
`default_runner`, then `wine`, and shut Wine down through that runner's own
`wineserver` — wrapped in `box64` when the runner is x86_64 — then SIGKILL
whatever Wine processes remain in the prefix or on the host. They never need a
system `wineserver` from `PATH`, so the old
`No such file or directory (os error 2)` failure is gone. A game launch records
its runner too. A command-line prefix sweep also catches Wine children whose
`WINEPREFIX` is not readable.

## DXVK and VKD3D

Put a release under `dxvk/<name>/` with `x64/` (or `x86_64/`) and optionally
`x32/` (or `x86/`, `win32/`) folders containing the DLLs. Select it per game
with `dxvk = "<name>"`. Before launching, TermuxDeck syncs those DLLs into the
container's `system32` and `syswow64`, records exactly which files it owns in
`.tdeck-dxvk.toml` at the prefix root, and adds
`WINEDLLOVERRIDES=d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n,b`. Switching
builds replaces only TermuxDeck-owned DLLs; unselecting DXVK leaves the prefix
alone. VKD3D builds use the same layout.

## Environment

The child environment is built from a whitelist (`PATH`, `HOME`, `LANG`,
locale, `TERM`, `TMPDIR`/`TEMP`/`TMP`, `USER`, `LOGNAME`, `SHELL`,
`XDG_RUNTIME_DIR`, `PULSE_SERVER`, `ANDROID_ROOT`, `ANDROID_DATA`) plus:

1. `WINEPREFIX`, `WINEARCH`, display variables for the detected session;
2. the driver's `VK_ICD_FILENAMES` / `VK_DRIVER_FILES` / `LD_LIBRARY_PATH`,
   plus the runner tree's `WINEDLLPATH` and prepended library directories;
3. `WINEDLLOVERRIDES` when DXVK is selected;
4. the variables generated by the profile's `[tweaks]` table;
5. the profile's `[env]` block, which overrides everything above;
6. hard invariants forced after `[env]`: `TMPDIR`, `TEMP`, `TMP` and
   `XDG_RUNTIME_DIR` set to `<PREFIX>/tmp`, `LIBGL_DRI3_DISABLE=1`, and
   `LD_PRELOAD` starting with `<PREFIX>/lib/libandroid-shmem.so`. The shim path is
   set even when the file is absent; inherited and game preload entries follow,
   de-duplicated.

`[env]` still wins for every other variable, but cannot override these temp vars
or `LIBGL_DRI3_DISABLE`; it can add preload entries after the shim.

Container `default_env` selector keys:
- `TDECK_VKD3D` — injects `d3d12.dll` into the prefix before launch
- `TDECK_D7VK` — injects `ddraw.dll` into the prefix before launch
- `TDECK_TRANSLATOR` — can be `wowbox64`, `fexcore`, a component name, or `none`;
  injects translator DLLs (and FEXCore `.so` into `.tdeck-translator`) into the prefix
  before launch; `fexcore` prefers the installed FEXCore component containing
  `aarch64-unix/*.so` and adds `<container>/.tdeck-translator` to `LD_LIBRARY_PATH`

Additionally, `runtime/lib` now also provides versioned aliases
`libfreetype.so.6`, `libX11.so.6`, `libXext.so.6`, `libandroid-sysvshm.so`
(in addition to XCB/DRM etc.) and is prepended to `LD_LIBRARY_PATH` for every launch.
`WINEDLLOVERRIDES` (`d3d12=n,b`, `d3d12core=n,b`, `ddraw=n,b`)
is applied per the standard DXVK override scheme.

TUI Settings → Container rows **VKD3D** and **Translator** control these values.

The runtime follows the scheme mobox and xow64-wine use: Wine and Box64 get a
self-contained environment instead of the host's. `BOX64_PATH` points at the
Wine `bin` directory, and `BOX64_LD_LIBRARY_PATH` lists the runner's
`lib/wine/x86_64-unix` and `lib/wine/i386-unix` ahead of its `lib`/`lib64`;
without those unix directories an x86_64 Wine build fails under Box64 with
`could not load ntdll.so`. `BOX64_MMAP32=1` is set and the remaining `BOX64_*`
defaults stay quiet. Every launch forces `TMPDIR`, `TEMP`, `TMP` and
`XDG_RUNTIME_DIR` to `$PREFIX/tmp`, sets `LIBGL_DRI3_DISABLE=1`, and starts
`LD_PRELOAD` with `$PREFIX/lib/libandroid-shmem.so` — always, even if the file is
absent. `DISPLAY` is set for the detected X11/Wayland session (unset in a
terminal session). The driver
supplies its Vulkan and GL paths, and the Zink set
(`MESA_LOADER_DRIVER_OVERRIDE`, `GALLIUM_DRIVER`, `ZINK_DESCRIPTORS`,
`TU_DEBUG`, `MESA_VK_WSI_PRESENT_MODE`) applies only to Turnip/KGSL drivers,
never to the virtual `system` driver.

```bash
# Box64 + Wine
BOX64_PATH="<wine-bin>"
BOX64_LD_LIBRARY_PATH="<runner>/lib/wine/x86_64-unix:<runner>/lib/wine/i386-unix:<runner>/lib:<runner>/lib64"
BOX64_MMAP32=1
# other BOX64_* defaults keep box64 quiet

# session (forced after [env])
TMPDIR="$PREFIX/tmp"
TEMP="$PREFIX/tmp"
TMP="$PREFIX/tmp"
XDG_RUNTIME_DIR="$PREFIX/tmp"
DISPLAY=:0
LIBGL_DRI3_DISABLE=1
LD_PRELOAD="$PREFIX/lib/libandroid-shmem.so:<inherited and game entries>"

# driver (Turnip/KGSL)
VK_ICD_FILENAMES="<driver>/icd.json"
VK_DRIVER_FILES="<driver>/icd.json"
LD_LIBRARY_PATH="<driver>/lib:<runner>/lib:<runner>/lib64"
LIBGL_DRIVERS_PATH="<driver>/lib"
MESA_LOADER_DRIVER_OVERRIDE=zink
GALLIUM_DRIVER=zink
ZINK_DESCRIPTORS=lazy
TU_DEBUG=noconform
MESA_VK_WSI_PRESENT_MODE=mailbox
```

A fresh prefix also runs `wineboot` with
`WINEDLLOVERRIDES=winegstreamer=disabled,mscoree=disabled`.

**Prefix template cache.** After a fresh successful `wineboot -u`, `tdeck`
snapshots a bootstrapped prefix template under
`<root>/cache/prefix-templates/<key>/` (registry files + regular files under
`drive_c/windows`, skipping symlinks/`.tdeck-*`); new unbootstrapped prefixes
restore from the cache (hardlink when supported, copy fallback; existing
injected/DXVK DLLs preserved) and skip `wineboot`. `wineboot` env now disables
`mscoree` + `mshtml` via `WINEDLLOVERRIDES` (`mscoree=d;mshtml=d`). Hardlink
safety: injected/copied DLL replacements use unlink-before-copy
(`copy_file_replacing`).

Integration test isolation. Tests in `crates/tdeck-core/tests/` isolate tempdirs
under `$PREFIX/tmp` with prefix `tdeck-test-`.

Variable names must be ASCII letters, digits, `_` or `.`.

## Data layout

Everything lives under one root: `~/.local/share/termux-deck` by default,
overridable with `--root DIR` or `TERMUX_DECK_HOME`.

```text
~/.local/share/termux-deck/
├── drivers/<name>/lib/*.so + icd.json
├── runtime/lib/               # private ICD wrapper + versioned soname aliases
├── runners/<name>/            # Wine, Proton-GE, Box64, FEX-Emu
├── dxvk/<name>/x64/ + x32/    # DXVK / VKD3D DLLs
├── vkd3d/<name>/              # VKD3D DLLs
├── translators/<name>/         # Box64, WOWBox64, FEX-Emu components
├── containers/<name>/         # a full WINEPREFIX
├── games/<id>.toml            # one profile per game
├── cache/                     # downloads and extracted archives
├── hub.toml                   # Remote Hub catalogue
└── logs/
```

Every container is a full `WINEPREFIX` with `dosdevices/c: -> ../drive_c` and
`dosdevices/z: -> /`. The `z:` mapping is what lets Wine start with a working
directory under `/data/data/...` instead of logging
`could not open working directory L"unix\data\..."`. Older prefixes are repaired
on the next launch or plan.

Loader shims and the AdrenoTools ICD wrapper live in `runtime/lib`; nothing is
ever installed into `$PREFIX/lib`.

## Troubleshooting

* **Wayland/Xwayland (`mangowm`) `No DRI3 support detected` / `D3D11CreateDevice:
  Failed to create swap chain`** — GUI now uses native Wayland
  (`SDL_VIDEODRIVER=wayland`) with `LIBGL_ALWAYS_SOFTWARE=1` first, then
  `MESA_LOADER_DRIVER_OVERRIDE=zink` fallback; no X11 connection is opened,
  avoiding Xwayland `X connection to :1 broken` crashes. When stdout is a
  terminal, bare `tdeck` launches the GUI in an isolated `--gui-worker`
  subprocess and, if the worker crashes or exits non-zero (e.g., signal 11,
  GL/Wayland init failure), logs the status and automatically runs
  `tdeck-tui` in the same terminal instead of dropping back to the shell. `--gui`
  still errors instead of falling back; `tdeck tui`/`--tui` always render
  directly on the current terminal PTY with no GUI worker or Termux:X11 activity.
  Check `tdeck doctor` for the `display DRI3: missing` line; disable fallback
  with `TDECK_NO_WAYLAND_FALLBACK=1`; opt into native Wayland with
  `TDECK_WINE_WAYLAND=native` if the runner has `winewayland.drv`.
* **TUI smearing in Ghostty/Wayland after startup/resize** — fixed by debounced
  `terminal.clear()`: 300 ms after startup and 150 ms after the last
  `Event::Resize`, before redrawing.
* **Old test containers/games cluttering the deck root** — run `tdeck clean --dry-run`
  then `tdeck clean` to remove test containers/games while preserving `default`
  container and real user games targeting `default`.
* **`native GUI not compiled in`** — rebuild with the defaults
  (`cargo build --release`). If you built with `--no-default-features`, that is
  expected; use `--tui` or rebuild with SDL2.
* **`--gui` refused in a terminal session** — by design; the cockpit needs a
  live Wayland or X11 socket. Use `--tui` or start a display session.
* **`driver '<name>' not found`** — import it with `tdeck import-driver`, or set
  `driver = "system"` to use the host Vulkan stack. `tdeck list` reports the
  components of every profile.
* **`vulkaninfo` not found or the driver test fails** — install
  `pkg install vulkan-tools`, then run `tdeck driver test system` to check host
  Vulkan with no private ICD. A failed check lists the ICD, library and
  `vulkaninfo` booleans, the exit code, message and output, so the missing piece
  is visible. `tdeck driver list` shows every driver.
* **`libxcb-dri3.so.0` not found when testing a Turnip driver** — Termux ships
  the unversioned library. Run `tdeck deps --repair`; it installs the X11/DRM
  packages and creates the versioned aliases in `runtime/lib`.
* **`libbinder_ndk.so` / `libnativewindow.so` verneed error from an `.adpkg`** —
  re-import the driver or run `tdeck driver test <name>`. TermuxDeck rebuilds the
  AdrenoTools wrapper on demand; install `clang` if it is missing.
* **A `termux-desktop` Mesa zip reports a glibc fallback** — that release is a
  glibc build. Install `mesa-vulkan-icd-freedreno` and `vulkan-tools`; the test
  verdict names the native Turnip driver it validated instead.
* **Remote Hub download fails** — install `curl`, `tar`, `unzip`, `zstd`, `xz`
  and `binutils`; the Box64 source-build fallback also needs `cmake` and a
  compiler. Check the network and the entries in `hub.toml`.
* **Discovery finds nothing** — check the scan roots, place an unpacked driver
  containing `lib/libvulkan_*.so` or AdrenoTools `meta.json` + `vulkan.*.so`,
  or use **Import / Scan** in the cockpit Quick Test & Games. In the TUI press `i`.
* **`wine` not found** — install Wine (`pkg install wine`) or place a build in
  `runners/<name>/`. With `runner = "wine"` or `"system"` and no system Wine,
  TermuxDeck uses the first valid installed `runners/` directory and, if none
  exists, stops with an error and a Remote Hub hint such as
  `tdeck hub install hangover-termux`. `tdeck doctor` lists what it can see.
* **System Wine is not listed** — `tdeck doctor` scans the prefix and prints a
  `system runners` section with candidate names and paths for `hangover-wine`,
  `glibc-wine` and `system-wine`. The same names appear in `tdeck runners` and
  both frontends; no symlink is needed. Install Wine or place a build in
  `runners/<name>/` if none is found.
* **`Syntax error: word unexpected (expecting ")")` from an `amd64`/`amd64-wow64`
  Wine build** — Box64 is missing. Install `box64` from Remote Hub, or make sure
  `runners/box64*/bin/box64` or `$PREFIX/bin/box64` exists. The launch error is
  `x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first`.
* **termux-x11 or termux-x11-extra does not start** — the standard client comes
  from `pkg install termux-x11-nightly`; the Extra client needs its own APK and
  companion package. Make sure `$PREFIX/tmp` is writable, check `tdeck doctor`
  for `x11 extra` and `x11 standard`, and make sure the selected client exists
  in `$PREFIX/bin`. `Auto` uses whichever client is installed; a forced
  `--x11-backend` that names a missing client fails before spawn, so choose
  another backend or install that client.
* **Launch picks an unexpected runner** — with `runner = "wine"` or `"system"`
  and no system Wine, the first valid installed directory under `runners/` wins.
  Set `runner` explicitly or pass `--runner` to pin one.
* **Black window or a crash inside Wine** — try another driver, a smaller
  `resolution`, or set `WINEDEBUG=+d3d` in `[env]`. Force the session with
  `TERMUX_DECK_SESSION` to isolate detection problems.
* **Repeated `_r_debug not found in ld.so` lines** — Bionic linker noise; the
  launcher filters those lines before they reach the TUI or cockpit log.
* **Tweaks look ignored** — the profile's `[env]` block overrides generated
  tweak variables. Remove the conflicting key or change `[env]`.
* **Changing services does nothing to a running game** — `services_mode` only
  affects new launches.
* **D: or E: is missing** — Android drives are auto-mapped when a container is
  created and only if `/sdcard/Download` or `/sdcard/Games` exists; add the map
  in the Containers area otherwise.
* **Direct container launch does nothing** — **Launch Desktop** and the tool
  buttons need a working Wine runner; from the terminal they start Termux:X11
  automatically, and `tdeck doctor` shows what is detected.
* **`tdeck container desktop` or `tool` does nothing** — both are driven by
  `container_runner`; from a terminal session they start the selected
  Termux:X11 client automatically, adopt a live X11 server as-is, and fail with
  installation guidance when no client is installed. The desktop runs
  `explorer /desktop=TermuxDeck,<resolution>` (without trailing `explorer.exe`);
  tools open as normal windows, then TermuxDeck waits for `wineserver -w` up to
  60 seconds and sends `wineserver -k`. A `Not connected` canvas usually means the
  X11 client and server disagree about `$PREFIX/tmp` or the Android activity is
  not running.
* **Ad-hoc `.exe` says `executable not found`** — the path did not resolve. Pass
  an absolute host path such as `/sdcard/Download/game.exe`, a `C:/...` path
  inside the container's `drive_c`, or a path relative to the current directory.
  The check runs before X11 startup, so it fails in tens of milliseconds with
  `launch error: executable not found: <path>`.
* **A `--runner` name is not found** — names must resolve; `tdeck runners` shows
  them. A missing named runner fails before launch. For `wine` or `system`,
  TermuxDeck falls back to the first installed `runners/` directory, then to a
  clear error with a Hub hint.
* **`tdeck container kill <name>` misses another prefix** — expected: it only
  affects that container's `WINEPREFIX`.
* **A fresh container has no games or custom registry** — new containers start
  with no game profiles and no registry customization.
* **`Kill Prefix` leaves another prefix running** — expected: it runs
  `wineserver -k` only for that container's `WINEPREFIX`.
* **Container defaults are not what you picked** — with no default driver the
  container uses `system`, no default DXVK means off, the default resolution is
  auto-detected from `wm size` (fallback `1600x720`), the default X11 client is
  `auto` and the default preset is `Balanced`.
* **Unexpected desktop resolution** — when neither the launch nor the container
  specifies one, TermuxDeck reads `wm size`, prefers `Override size`, then
  `Physical size`, normalizes to `max(w,h)xmin(w,h)` and falls back to
  `1600x720`. Set `--resolution WxH` or the container default to pin it.
* **Telemetry shows `n/a` or zero** — `/proc` and `/sys` reads are best effort,
  and some kernels omit those files.
* **Profile errors** — `tdeck list` and `tdeck doctor` print the file and the
  parse error; they exit with code `2` when any profile is invalid.
* **Wine cannot find the FreeType font library** or `winex11.drv` load failures → run `tdeck deps --repair` (runtime/lib aliases now include `libfreetype.so.6`, `libX11.so.6`, `libXext.so.6`, `libandroid-sysvshm.so`).
* **Fresh prefix `game executable not found` for `C:/windows/system32/cmd.exe`** → now supported (prefix bootstraps first); first `wineboot -u` on Box64/x86_64/Proton runners can take 1–5 minutes (timeout is 300 s).
* **32-bit app failing `could not load kernel32.dll (c0000135)` under x86_64 Wine/Proton** → `syswow64` builtins are now linked automatically; on a very old prefix re-run launch.
* **arm64ec Wine/Proton: `cmd /c ver` works but GUI apps may hit `CreateWindow FAILED` / `wineserver crashed`** — upstream arm64ec Wine/FEX/WOWBox64 runtime limitation; x86_64 runners or native Hangover are the workaround.
* **TDECK_TRANSLATOR=wowbox64|fexcore** is the translator selector (already documented in prior commit — extend with `.so` preference note).
* **Wine/Proton `.wcp` runner `could not load kernel32.dll` or hangs on first launch** — let the fresh prefix finish `wineboot -u` (slow under Box64) and avoid sharing a prefix bootstrapped by a different Wine build; for 32-bit titles/DXVK ensure `BOX64_DYNAREC_WAIT` is not `0` and `services_mode = "full"`.

## Roadmap

Backlog covers Winlator/ExaGear/DroidDeck/GameHub parity features: profiles & config sharing, graphics/frame pacing/legacy compatibility, dependency automation, diagnostics & ergonomics — excluding storefront/account logins. See [TODO.md](TODO.md).

## License

MIT. See [LICENSE](LICENSE).
