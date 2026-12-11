# TermuxDeck repository rules

## Graphify first

When `graphify-out/GRAPH_REPORT.md` exists, read it before any broad `find` or
`grep`: it lists god nodes, communities, and the file map. Use it to pick
targets, then read only the files a task needs. After any commit, run
`/graphify . --update` to refresh the graph. `graphify-out/` is local and
git-ignored — never commit it.

## Project map

- `crates/tdeck-core` — paths, config, containers, runners, drivers, hub,
  launch pipeline, bootstrap, system deps. All behaviour lives here.
- `crates/tdeck-tui` — `ratatui` terminal cockpit (`lib.rs` loop, `app.rs`
  state/key routing, `ui.rs`, `layout.rs`, `theme.rs`, `widgets.rs`).
- `crates/tdeck-gui` — `imgui` window frontend behind the optional `sdl2`
  feature.
- `crates/tdeck-cli` — the `tdeck` binary: clap commands, `doctor`, `deps`,
  `tui`, and frontend selection.

## Build and test

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release
```

Run the narrowest suite for a change first (`cargo test -p <crate>`), then the
workspace checks. Keep `#![forbid(unsafe_code)]` in frontend crates.

## Runtime layout

Installed drivers live under `~/.local/share/termux-deck/drivers`
(`tdeck import-driver`, `tdeck hub`). Loader shims and versioned soname aliases
live under `runtime/lib` inside the same data root; never install into
`$PREFIX/lib`.

## Contributions

Read `README.md` for user-facing behaviour and commands. Use scoped commits,
stage files explicitly, and do not edit generated mirrors by hand.
