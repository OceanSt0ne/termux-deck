# TermuxDeck

Native game launcher for **Termux** (Android aarch64, no proot), written in Rust.

TermuxDeck runs Windows games through Wine / Proton-GE on top of Box64 or
FEX-Emu, with fully isolated graphics drivers (Mesa KGSL, Turnip, swrast),
unlimited Wine containers and per-game settings. It takes the library and
component management ideas from Lutris / Heroic and the driver / container
isolation model from Winlator.

```
┌─ TermuxDeck ────────────────────────────────┐
│  Games            │  Details                │
│  > The Witcher 3  │  Container: witcher     │
│    Hollow Knight  │  Driver:    turnip-25   │
│    Portal         │  DXVK:      2.5.3       │
│                   │  [Enter] launch         │
└─────────────────────────────────────────────┘
```

## Status

Under active construction. The workspace is laid out as:

| Crate | Role |
|---|---|
| `tdeck-core` | config models, session detection, driver isolation, runners |
| `tdeck-tui` | `ratatui` + `crossterm` terminal frontend |
| `tdeck-gui` | native `imgui-rs` frontend for Wayland / X11 sessions |
| `tdeck-cli` | the `tdeck` binary, environment-aware frontend selection |

## Install

Requirements:

```bash
pkg install rust git
```

Build:

```bash
cargo build --release
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

## Usage

```bash
tdeck                 # auto: TUI outside a graphical session, GUI inside one
tdeck --tui           # force terminal interface
tdeck --gui           # force the imgui window
tdeck run <game-id>   # launch a game directly, no interface
tdeck init            # create ~/.local/share/termux-deck/ layout
```

All data lives in `~/.local/share/termux-deck/`:

```
drivers/      isolated ICD drivers (mesa-kgsl/, turnip/, ...)
runners/      Wine, Proton-GE, Box64, FEX-Emu builds
dxvk/         DXVK and VKD3D-Proton releases
containers/   isolated WINEPREFIXes
games/        one TOML profile per game
```

## Why

* **No global pollution.** Drivers are copied into `drivers/<name>/lib`,
  a private `icd.json` is generated, and the game process receives
  `VK_ICD_FILENAMES` + `LD_LIBRARY_PATH`. `$PREFIX/lib` is never modified.
* **One container per game, or shared.** Point several profiles at the same
  `container` name when they are compatible.
* **Correct session behaviour.** Outside a display server TermuxDeck brings up
  `termux-x11`, focuses it with an Android intent, and runs the game on a
  virtual Wine desktop. Inside Wayland/X11 it launches the game as a normal
  compositor-managed window instead.

## License

MIT. See [LICENSE](LICENSE).
