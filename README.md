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

TermuxDeck runs Windows games through Wine or Proton-GE on top of Box64 or
FEX-Emu. Every game gets its own graphics driver stack, its own Wine
container and its own environment. Nothing is installed into `$PREFIX/lib`:
the Vulkan loader, the ICD manifest and the DLL overrides are passed to the
game process only.

Two frontends share the same `tdeck-core` launch pipeline:

* a `ratatui` terminal UI for plain Termux sessions;
* a native `imgui` window for live Wayland or X11 sessions.

The binary picks the right one automatically, or you can force either with a
flag.

## Why TermuxDeck

* **Driver isolation.** A driver is a directory with `libvulkan_*.so`. TermuxDeck
  generates a private `icd.json` with an absolute `library_path` and exports
  `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` and `LD_LIBRARY_PATH` for that game
  only. Swapping Turnip, Mesa KGSL or software rendering never breaks another
  game and never touches the system prefix.
* **One container per game, or shared.** A container is a complete
  `WINEPREFIX`. Point several profiles at the same `container` name when they
  are compatible, or give every game its own prefix.
* **Correct session behaviour.** Outside a display server TermuxDeck starts
  `termux-x11`, waits for its socket, focuses the Android activity and runs the
  game on a virtual Wine desktop. Inside Wayland or X11 it launches the game as
  a normal compositor-managed window instead.
* **Clean environment.** The child process starts from an explicit whitelist
  (`PATH`, `HOME`, display variables, audio), not from the whole Termux
  environment. Per-game `[env]` values have the final say.

## Architecture

| Crate | Role |
|---|---|
| `tdeck-core` | models, TOML store, session detection, driver / container / DXVK isolation, launch pipeline |
| `tdeck-tui` | `ratatui` + `crossterm` terminal frontend |
| `tdeck-gui` | `imgui-rs` frontend; the SDL2 + GLES backend is feature-gated |
| `tdeck-cli` | the `tdeck` binary, subcommands and frontend auto-selection |

The SDL2 backend is optional. A plain `cargo build --release` produces a
working TUI-only binary with no SDL2 dependency; `--features sdl2` adds the
native window.

## Requirements

Android aarch64 inside Termux. Required:

```bash
pkg install rust git clang pkg-config vulkan-headers libandroid-shmem
```

Optional, depending on what you use:

```bash
pkg install sdl2 mesa                # native GUI (SDL2 + GLES)
pkg install wine                     # a system Wine runner
pkg install termux-x11-nightly       # headless mode (termux-x11)
pkg install x11-repo                 # if a package needs the X11 repository
```

Box64 or FEX-Emu are optional CPU translators. Install them yourself and put
the build under `runners/` (see the Runners section).

## Install

Build the TUI-only binary:

```bash
git clone https://github.com/OceanSt0ne/termux-deck
cd termux-deck
cargo build --release
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

Build with the native imgui window (requires `sdl2`):

```bash
cargo build --release --features sdl2
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

The release profile uses thin LTO, one codegen unit and strips symbols.

## Quick start

```bash
tdeck init --sample                 # create the data layout + example profile
tdeck import-driver turnip-25 ~/drivers/turnip   # copy a driver, write icd.json
tdeck list                          # show every profile and its components
tdeck doctor                        # session, tools, paths, /dev/shm
tdeck                               # auto frontend
tdeck --tui                         # force the terminal UI
tdeck --gui                         # force the native window (needs sdl2 build)
tdeck run example                   # launch one game, no interface
```

`init` is idempotent: it creates the directory tree and a `default` Win64
container, and with `--sample` writes `games/example.toml` if it does not exist.
`list` and `doctor` exit with code `2` when a profile fails to parse, so they
are script-friendly.

## Game profiles

Each game is one TOML file: `games/<id>.toml`. The schema is flat, with an
optional `[env]` table at the end. A complete example:

```toml
id = "witcher3"                       # optional; defaults to the file name
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro"]

container = "witcher"                 # directory under containers/
driver = "turnip-25"                  # directory under drivers/
dxvk = "2.5.3"                        # optional; directory under dxvk/
resolution = "1280x720"               # used for the headless virtual desktop
runner = "wine"                       # "wine" / "system", or a runners/ entry
arch = "win64"                        # "win64" or "win32"
working_dir = "C:/Games/Witcher3/bin/x64"
description = "DX12 build with DXVK 2.5.3"

[env]
BOX64_DYNAREC_BIGBLOCK = "1"
MESA_VK_WSI_PRESENT_MODE = "mailbox"
WINEDEBUG = "-all"
```

Field reference:

| Key | Required | Default | Meaning |
|---|---|---|---|
| `id` | no | file name | profile id; letters, digits, `.`, `-`, `_` |
| `title` | yes | — | display name |
| `executable` | yes | — | absolute path, `C:/...`, or path relative to the container's `drive_c` |
| `args` | no | `[]` | extra arguments passed to the game |
| `container` | no | `default` | Wine container name |
| `driver` | yes | — | driver directory under `drivers/` |
| `dxvk` | no | none | DXVK release under `dxvk/`; `none` leaves the prefix untouched |
| `resolution` | no | `1280x720` | `WIDTHxHEIGHT`; 320–7680 × 240–4320 |
| `runner` | no | `wine` | `wine`, `system`, or a directory under `runners/` |
| `arch` | no | `win64` | `win64` or `win32` |
| `working_dir` | no | executable dir | process working directory |
| `description` | no | none | free-form note shown in the UI |
| `[env]` | no | empty | variables applied to the game process only |

## Command line

| Command | What it does |
|---|---|
| `tdeck` | open the TUI outside a display session, the native window inside Wayland/X11 |
| `tdeck --tui` | force the terminal interface |
| `tdeck --gui` | force the native window; errors if no live Wayland/X11 session |
| `tdeck --root DIR` | use an explicit data root for this run |
| `tdeck run <game-id>` | launch one profile and forward its output |
| `tdeck init [--sample]` | create the layout, `default` container and optional example |
| `tdeck import-driver <name> <dir> [--force]` | copy a driver and generate `icd.json` |
| `tdeck list` | print every profile with container, driver, DXVK and resolution |
| `tdeck doctor` | print session, GUI backend, counts, tool locations and `/dev/shm` |
| `tdeck --version` / `tdeck --help` | version and full help |

`--root` is global and works with every subcommand. `--tui` and `--gui`
conflict on purpose. The data root can also be set with `TERMUX_DECK_HOME`.

## Frontends and keys

The TUI is always available. In a live Wayland or X11 session `tdeck` opens
the native imgui window when the SDL2 backend was compiled in, and falls back
to the TUI otherwise (with a build hint). In a plain headless Termux session it
always opens the TUI.

Terminal keys:

| Key | Action |
|---|---|
| `Up` / `k` | previous game |
| `Down` / `j` | next game |
| `Tab` / `Shift+Tab` | switch Library / Logs |
| `Enter` | launch the selected game |
| `d` / `D` | next / previous driver |
| `c` / `C` | next / previous container |
| `q` / `Esc` | quit |

Native window:

| Input | Action |
|---|---|
| click a game | select it |
| `F5` or **Launch** | launch the selected game |
| Driver combo | switch the isolated driver |
| Container combo | switch the Wine container |
| DXVK combo | switch the DLL set, or `none` |
| log panel | live Wine output |

The window uses the full client area, has no title bar, and does not persist
layout to `imgui.ini`.

## Sessions and headless mode

TermuxDeck probes for a live display socket in `$XDG_RUNTIME_DIR`, then in
`$PREFIX/tmp` (Termux has no `/dev/shm` and no login session):

* **Wayland** — a live `wayland-*` socket. The game runs as a normal window;
  `WAYLAND_DISPLAY` and `DISPLAY` are forwarded.
* **X11** — a live X11 socket. The game runs as a normal window on that
  display.
* **Headless** — no display. TermuxDeck runs `termux-x11 :0 -ac`, waits up to
  15 seconds for the socket, starts the Android activity
  `com.termux.x11/com.termux.x11.MainActivity`, and launches
  `wine explorer /desktop=TermuxDeck,<resolution> <exe> <args>`. When the game
  exits it runs `wineserver -k` and stops only the X server it started.

You can override detection for troubleshooting:

```bash
TERMUX_DECK_SESSION=wayland tdeck
TERMUX_DECK_SESSION=x11 tdeck --gui
TERMUX_DECK_SESSION=headless tdeck --tui
```

## Drivers

A driver is a directory under `drivers/<name>/` with a `lib/` folder that owns
`libvulkan_*.so` (and usually EGL/GLES libraries). Import one with:

```bash
tdeck import-driver turnip-25 ~/Downloads/turnip
```

The source may be the driver root (containing `lib/`) or the library directory
itself. TermuxDeck copies it to `drivers/turnip-25/lib`, detects the Vulkan
library (preferring Turnip / Freedreno) and writes an absolute-path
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
private `LD_LIBRARY_PATH`. `$PREFIX/lib` is never written.

## Runners

The `runner` field selects the Wine invocation:

* `wine` or `system` — the `wine` and `wineserver` found on `PATH`.
* any other name — a directory under `runners/<name>/`. TermuxDeck looks for
  `bin/wine`, `bin/wine64`, `files/bin/wine`, `files/bin/wine64`, `wine` or
  `wine64`, plus the matching `wineserver`.

A Box64 or FEX-Emu binary inside the runner directory is used as a wrapper, so
`runner = "proton-ge-9-20"` becomes `box64 wine ...` when that build needs it.

## DXVK and VKD3D

Put a release under `dxvk/<name>/` with `x64/` (or `x86_64/`) and optionally
`x32/` (or `x86/`, `win32/`) folders containing the DLLs. Select it per game
with `dxvk = "<name>"`. Before launching, TermuxDeck syncs those DLLs into the
container's `system32` and `syswow64`, records exactly which files it owns in
`.tdeck-dxvk.toml` at the prefix root, and adds
`WINEDLLOVERRIDES=d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n,b`. Switching
builds replaces only TermuxDeck-owned DLLs; unselecting DXVK leaves the prefix
alone.

## Environment

The child environment is built from a whitelist (`PATH`, `HOME`, `LANG`,
locale, `TERM`, `TMPDIR`/`TEMP`/`TMP`, `USER`, `LOGNAME`, `SHELL`,
`XDG_RUNTIME_DIR`, `PULSE_SERVER`, `ANDROID_ROOT`, `ANDROID_DATA`) plus:

1. `WINEPREFIX`, `WINEARCH`, display variables for the detected session;
2. the driver's `VK_ICD_FILENAMES` / `VK_DRIVER_FILES` / `LD_LIBRARY_PATH`;
3. `WINEDLLOVERRIDES` when DXVK is selected;
4. the profile's `[env]` block, which overrides everything above.

Variable names must be ASCII letters, digits, `_` or `.`.

## Data layout

Everything lives under one root: `~/.local/share/termux-deck` by default,
overridable with `--root DIR` or `TERMUX_DECK_HOME`.

```text
~/.local/share/termux-deck/
├── drivers/<name>/lib/*.so + icd.json
├── runners/<name>/            # Wine, Proton-GE, Box64, FEX-Emu
├── dxvk/<name>/x64/ + x32/    # DXVK / VKD3D-Proton DLLs
├── containers/<name>/         # a full WINEPREFIX
├── games/<id>.toml            # one profile per game
└── logs/
```

## Troubleshooting

* **`wine` not found** — install Wine (`pkg install wine`) or place a build in
  `runners/<name>/` and set `runner` to that name. `tdeck doctor` lists what it
  can see.
* **`native GUI not compiled in`** — install SDL2 and rebuild with
  `cargo build --release --features sdl2`.
* **`driver '<name>' not found`** — import it with `tdeck import-driver`, or
  fix the `driver` field. `tdeck list` reports the components of every profile.
* **termux-x11 does not start** — install `termux-x11-nightly`, make sure
  `$PREFIX/tmp` is writable, and check `tdeck doctor` for the runtime directory.
* **Black window or a crash inside Wine** — try another driver, a smaller
  `resolution`, or set `WINEDEBUG=+d3d` in `[env]`. Force the session with
  `TERMUX_DECK_SESSION` to isolate detection problems.
* **Profile errors** — `tdeck list` and `tdeck doctor` print the file and the
  parse error; they exit with code `2` when any profile is invalid.

## License

MIT. See [LICENSE](LICENSE).
