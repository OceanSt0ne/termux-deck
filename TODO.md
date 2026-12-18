# TermuxDeck — Feature & Quality-of-Life Roadmap (TODO)

Actionable backlog for the gaps users consistently hit across Winlator (and forks
such as Bannerlator/Ludashi), ExaGear, DroidDeck and GameHub, translated into
work scoped to TermuxDeck's Rust core, launch pipeline, CLI, TUI and GUI. Each
item distinguishes what TermuxDeck already ships from what still needs to be
added or hardened.

## Scope note

**Digital storefronts and account integrations are strictly out of scope.** No
item below covers Steam, Epic Games Store, GOG, Ubisoft Connect, storefront
login/cloud sync, account authentication or game-library storefront features.
Those names appear only in this scope note and in the Out of scope section.

## How to use this list

- **Priority legend:** `[P0]` core reliability or compatibility blocker (crashes, data loss, failed launches, misleading failures); `[P1]` high-impact quality-of-life or compatibility improvement; `[P2]` nice-to-have or ecosystem polish.
- Items are **exit-criteria oriented**: a task is done when its exit criteria are met and covered by a test where practical (`cargo test`, CLI smoke test or frontend unit test).
- "Extend", "harden" and "polish" mean the foundation already exists — do not rebuild it. "Add" marks genuinely missing behaviour.
- Priorities and milestone ordering are proposals; re-rank as real usage data arrives. No benchmark or temperature numbers are claimed here.

## Already shipped foundations (do not re-propose)

- Per-game `games/<id>.toml` profiles with container, driver, DXVK, resolution, runner, args, `[tweaks]` and `[env]`; several games may share one container.
- Per-container launch defaults in `.tdeck-container.toml`, container clone and the bootstrapped prefix template cache.
- `[tweaks]` presets Battery/Balanced/Overdrive/Mobox Extreme/Unity Fix/Custom; `dxvk_frame_rate` → `DXVK_FRAME_RATE`, `dxvk_hud`, `dxvk_state_cache`, `wsi_present_mode`, `dxvk_async`, `vkd3d_config`, `gl_version_override`, `glsl_version_override`, `dpi`, `video_memory_mb`, Box64 knobs, `dll_overrides`, `esync`/`fsync`, `audio_backend`, `pulse_latency_ms`, `services_mode`.
- Container selectors `TDECK_D7VK`, `TDECK_VKD3D`, `TDECK_TRANSLATOR` (WOWBox64/FEXCore); DXVK DLL ownership tracked in `.tdeck-dxvk.toml`.
- Windows 10/11/7/XP selection with `system.reg` rewrite; Win64/Win32 containers; resolution validation and `wm size` auto-detection.
- `tdeck deps --repair`, `tdeck doctor` (including the Xwayland DRI3 warning), `tdeck clean [--dry-run]`, driver ICD smoke test, `auto_discover`.
- Remote Hub + WinHub `.wcp` catalog installs; wrapped `wineserver` cleanup, `KILL ALL WINE`, `tdeck container kill`; Xwayland DRI3 → Termux:X11 fallback and `TDECK_WINE_WAYLAND=native`.
- Drive maps (`D:`/`E:`), `winefile`/explorer File Manager tool, live telemetry in TUI/GUI and the in-memory logs ring buffer.

---

## Pillar 1 — Per-Game Profiles, Config Export/Import & Safe Tweaks

### Override model & UI parity

- [ ] **Per-game override precedence audit and "effective config" view** `[P0]` — Users on Winlator/GameHub/ExaGear tune a game, then cannot tell why a setting lost: container defaults, `[tweaks]`, `[env]` and hard invariants (temp vars, `LIBGL_DRI3_DISABLE`, preload) overlap. TermuxDeck already layers them, but provenance is invisible.
  - **Implementation:** add a core resolver returning each effective value with its source (`container`, `preset`, `tweaks`, `env`, `invariant`, `driver`, `dxvk`, `default`); expose `tdeck profile explain <id>` and the same table in TUI/GUI Details. Document the precedence chain once and link it from `tdeck help`.
  - **Exit criteria:** CLI and both frontends show identical resolved values and sources for a profile; `[env]`-wins-over-tweaks is covered by a test.

- [ ] **Per-game component parity across CLI, TUI and GUI** `[P1]` — Different clients expose different subsets of settings; users bounce between Winlator forks for per-game driver, DXVK, VKD3D, translator, Box64/FEX and resolution knobs. TermuxDeck stores these per game but Add/Edit surfaces are uneven.
  - **Implementation:** audit the Add/Edit Game forms (TUI + GUI) and CLI `run` overrides against the profile schema; add missing fields (VKD3D, D7VK via `[env]`/selector, translator, Box64/FEX sub-knobs, `working_dir`, arbitrary `args`, `arch`, X11 backend, `resolution` modes) with explicit "inherit from container" defaults. Keep the lightweight shared-container model — no multi-GB prefix clone.
  - **Exit criteria:** every per-game field in the schema can be set and round-tripped from CLI, TUI and GUI; a compatibility test fails if a new field is missing from one frontend.

- [ ] **Multi-game shared-container guardrails** `[P2]` — Sharing one container is a TermuxDeck advantage over Winlator's forced container cloning, but prefix-level mutations (DXVK sync, VKD3D/D7VK/translator injection, redistributables) affect every game on that prefix.
  - **Implementation:** extend `.tdeck-container.toml` / DXVK ownership metadata to record prefix-level changes; warn before a launch or edit that would mutate a shared prefix; add a "shared with N games" view and a one-click clone-container prompt (reusing existing clone).
  - **Exit criteria:** mutating operations list affected game profiles and require confirmation (or explicit `--force`); clone prompt works from all frontends.

### Portable configs, presets & templates

- [ ] **Portable config bundle export/import (no `drive_c`)** `[P1]` — Community sharing in Winlator/GameHub is screenshots or whole containers; TermuxDeck profiles are small TOML but there is no one-click share/import.
  - **Implementation:** add a versioned `.tdeck-bundle` (tar or zip; JSON/TOML manifest) containing game profiles, referenced container metadata, drive maps, tweaks/env and component name/version hints, explicitly excluding `drive_c`, registry and DLL binaries. Add `tdeck config export <ids...>` / `tdeck config import <file>` with conflict resolution (`skip`/`rename`/`overwrite`), portable path rewriting for containers/executables, and dry-run listing. Wire into TUI and GUI.
  - **Exit criteria:** export → import on a clean data root creates equivalent profiles with predictable conflict handling; bundle contains no prefix payload; a redaction check rejects or rewrites absolute host paths outside the data root.

- [ ] **Built-in engine & era preset templates** `[P1]` — Winlator/ExaGear users know the magic incantations (Unity `-force-gfx-direct`, Unreal audio latency `90ms`, DX7/DX8 `CNC DDraw` / D7VK / `MESA_EXTENSION_MAX_YEAR=2003`, old Win32 overrides); newcomers do not.
  - **Implementation:** add selectable, documented templates under `presets/` (shipped defaults plus user copies) that fill `args`, `[tweaks]`, `[env]` and component hints without overriding explicit user values. Include Unity, Unreal, DX7/DX8 legacy (CNC DDraw, D7VK, Mesa year cap, WineD3D) and low-end/low-temperature variants. Apply from CLI (`tdeck preset apply`), TUI and GUI with a preview of the resulting diff.
  - **Exit criteria:** applying a template produces a previewable diff, writes only changed keys and can be reverted; each template has a test asserting its exact generated config.

- [ ] **User-defined named presets beyond the fixed enum** `[P2]` — `perf_preset` is a fixed list; users cannot save their own "Stable DX11 Adreno" or "Old Unity iGPU" sets or share them.
  - **Implementation:** store named presets as `presets/<id>.toml` with schema validation; allow fixed names plus custom names while keeping Battery/Balanced/Overdrive/Mobox Extreme/Unity Fix/Custom intact; add create-from-current, rename, delete and export/import (reusing the bundle format). Show inherited vs local values in the tweaks editor.
  - **Exit criteria:** custom preset round-trips through storage, CLI, TUI, GUI and bundle export/import; deleting a preset leaves profiles on a safe fallback (Balanced) without corrupting saved overrides.

- [ ] **Config validation, diff and schema migration** `[P2]` — Hand-edited TOMLs break silently or get rejected with raw parse errors; future schema changes need a migration path.
  - **Implementation:** add `schema_version` to profile/container/preset files (defaulting on older files), preserve unknown keys on save, validate path syntax, DLL override format, env key rules and numeric ranges, and show field-level errors with file/line. Add `tdeck config diff <a> <b>` and migration-on-load tests.
  - **Exit criteria:** malformed profiles report actionable errors; unknown keys survive round-trips; migrations are idempotent and covered by tests.

### Snapshots, rollback & experiment safety

- [ ] **Versioned prefix snapshots and one-key rollback before experiments** `[P0]` — Bottoms fall out when trying an unstable Turnip build, DXVK version, D7VK/VKD3D injection or redistributable. Winlator/ExaGear users reinstall the whole container; TermuxDeck has container clone and the prefix template cache, but no user-controlled snapshot/rollback of an existing prefix.
  - **Implementation:** add `tdeck snapshot create|list|restore|delete <container>` storing `user.reg`, `system.reg`, `system32`/`syswow64` DLL sets, `.tdeck-dxvk.toml`, `.tdeck-*` markers and optionally selected user files, with a manifest of checksums, timestamp, trigger reason and component versions. Prefer CoW/hardlinks when supported; hardlinks may be denied on Termux `/data/data`, so implement a compressed-archive/copy fallback and record which strategy was used. Auto-snapshot before driver swap, DXVK/VKD3D/D7VK sync and redistributable install (opt-out flag); keep bounded retention; verify checksums on restore and fail cleanly on corruption; report snapshot size. Expose create/restore in TUI/GUI with confirmation.
  - **Exit criteria:** restoring after a simulated DLL/registry break returns the prefix to the pre-change state; snapshots work when hardlinks fail; retention prunes oldest entries; corrupted restore leaves the live prefix untouched; tests cover link and copy fallbacks.

- [ ] **Pre-change experiment mode ("try then keep/revert")** `[P1]` — Testing a new driver or DXVK per game currently means remembering what to undo, and shared-container games make this riskier.
  - **Implementation:** add a core launch option `--experiment` (or UI toggle) that takes a snapshot, applies temporary overrides for one session and offers keep/revert on exit; record the experiment outcome (exit code, analyzer verdict) in the snapshot metadata.
  - **Exit criteria:** launching with an experiment never leaves unsaved overrides; keep persists the change and revert restores the snapshot.

---

## Pillar 2 — Graphics, WSI, Frame Pacing & Non-Adreno / Legacy Compatibility

### Display & resolution enforcement

- [ ] **Pre-launch resolution, fullscreen and aspect-ratio enforcement** `[P1]` — Winlator/DroidDeck users complain about games ignoring the chosen resolution, wrong orientation, stretched 4:3 or windowed launches despite fullscreen expectations. TermuxDeck validates min/max resolution and auto-detects `wm size`, but does not enforce display mode or restore it.
  - **Implementation:** extend the launch plan with a display policy per game (`windowed`/`virtual desktop fullscreen`/`Android fullscreen`), orientation lock, aspect mode (`keep`/`stretch`/`integer`) and explicit `wm size`/`wm density` override when requested, preferring virtual Wine desktop where possible. Record original display state and always restore it on normal exit, kill or crash recovery. Surface policy fields in profile forms and `tdeck run` flags.
  - **Exit criteria:** launch → exit restores original `wm size`/density in a test harness; windowed/fullscreen flags reach the launch plan; invalid combinations are rejected before spawn.

- [ ] **Display backend and WSI guidance polish** `[P2]` — Xwayland DRI3 fallback and native Wayland opt-in exist, but users still hit `CreateWindow FAILED` (arm64ec upstream limit) and swapchain errors without knowing which display path was chosen.
  - **Implementation:** extend `doctor` and the Logs window with the chosen display backend, fallback reason, `winewayland.drv` presence and WSI present-mode in effect; add a per-game backend hint (`auto`/X11/`native`) with clear warnings for arm64ec runners; keep `wsi_present_mode` mapping to `MESA_VK_WSI_PRESENT_MODE` validated against the driver set (never applied to the virtual `system` driver).
  - **Exit criteria:** every launch logs its resolved display path and reason; doctor reports it; tests cover present-mode mapping and native-Wayland fallback decisions.

### Frame pacing, HUD & shader caches

- [ ] **Unified per-profile frame limiter and pacing controls** `[P1]` — DroidDeck is praised for lower temperatures via capping; Winlator/GameHub users juggle FPS caps and present modes. TermuxDeck has `dxvk_frame_rate` → `DXVK_FRAME_RATE` and `wsi_present_mode`, but only for the DXVK path and with no unified UI story.
  - **Implementation:** present one "Frame limit" control in TUI/GUI that writes `dxvk_frame_rate` and, where the selected VKD3D build supports it, a VKD3D frame-rate variable (verify support before claiming it); add optional generic pacing/limiting for D3D8/OpenGL launches where feasible; expose pacing modes (`low-latency`/`balanced`/`power-save`) explaining battery/thermal tradeoffs. Ensure `[env]` still overrides.
  - **Exit criteria:** generated env for each pacing preset is asserted in tests; CLI/TUI/GUI write the same fields; unsupported combinations warn instead of silently doing nothing.

- [ ] **Compact telemetry overlay and customizable HUD** `[P1]` — `dxvk_hud` text is functional but covers the corner and lacks 1% low, frametime and SoC temperature; DroidDeck/Winlator overlay expectations are higher. TermuxDeck already streams live telemetry to TUI/GUI.
  - **Implementation:** add an optional in-session overlay (X11/Wayland window or companion layer within TermuxDeck's capabilities) showing FPS, 1% low, frametime, GPU load/memory, RAM and SoC temperature where `/sys` exposes it, falling back to configurable `DXVK_HUD` items when unavailable. Store HUD presets (compact/benchmark/minimal), position, scale and opacity per game; add a session hotkey to toggle it.
  - **Exit criteria:** overlay toggles live without relaunch; HUD config round-trips per profile; missing telemetry sources display `n/a` like the existing monitor rather than panicking.

- [ ] **Shader cache management and backup** `[P1]` — Shader caches bloat storage, get invalidated by driver updates and are painful to migrate between devices. `dxvk_state_cache` exists only as an on/off tweak.
  - **Implementation:** add `tdeck cache shaders list|clean|backup|restore` that locates DXVK/VKD3D/Mesa state caches per container/game, reports sizes, supports per-game size limits and named archives, and offers a "driver update" migration path (backup before changing driver; note caches may still be driver-version incompatible). Expose in TUI/GUI and the storage auditor.
  - **Exit criteria:** cache discovery/cleanup handles missing directories cleanly; backup/restore round-trips and never deletes live caches without confirmation; tests use temp roots.

### Sync, files & non-Adreno compatibility

- [ ] **Single-choice sync primitive selector with capability probe** `[P1]` — esync/fsync are separate booleans and NTSYNC is absent; Winlator forks are adding NTSYNC selectors and users hit hangs from mismatched settings.
  - **Implementation:** add a core capability probe (kernel version, `/dev/ntsync` presence, runner build config) and a single `sync_mode` selector (`auto`/`esync`/`fsync`/`ntsync`/`wineserver`) per container and per game with a migration mapping legacy booleans to the closest mode. Explain engine differences in UI help; reject or warn on unsupported choices before launch.
  - **Exit criteria:** old profiles load with correct derived values; saved profiles write migrated or legacy fields consistently; probe results appear in `doctor`; tests cover each mapping.

- [ ] **Built-in file browser without Android SAF detours** `[P1]` — SAF pickers in Winlator-style frontends are slow, hide paths and block batch operations; TermuxDeck already has drive maps and winefile but no native file manager.
  - **Implementation:** add an in-app file browser in TUI and GUI starting at `/sdcard/Download`, with multi-select, batch copy/move/delete, mkdir, rename, recent locations, path breadcrumb, size/type columns and archive preview/import for `.wcp`, `.adpkg`, `.zip` and game folders. Reuse existing auto-discovery/import and extraction code; integrate "Run in container", "Add as game" and drive-map shortcuts. Document Termux storage permission limits honestly.
  - **Exit criteria:** browser works without Android SAF intents; batch operations report per-item errors; archive import reuses the existing extractor and is tested with fixtures.

- [ ] **Non-Adreno / legacy GPU and software-rendering presets** `[P0]` — Most guides assume Adreno + Turnip. Mali, PowerVR, Xclipse and old Adreno users get broken launches and no guidance; Winlator forks bundle vendor switches, while TermuxDeck's driver kinds (Turnip, Mesa KGSL, Mesa swrast, Zink, system) need a user-facing compatibility layer.
  - **Implementation:** detect SoC/GPU family from Android properties and `vulkaninfo` output; provide presets for Turnip (Adreno), Mesa KGSL, swrast/llvmpipe software fallback and Zink, plus GL overrides (`gl_version_override`, `glsl_version_override`, Mesa env) and clear warnings when Turnip is chosen on a non-Adreno device. Extend the driver ICD test to capture Vulkan version, device name and key extensions; offer "recommended driver" hints without auto-changing user profiles.
  - **Exit criteria:** `doctor`/driver inspector reports GPU vendor and matching preset advice; each preset generates tested env; a non-Adreno fixture never receives Adreno-only variables.

- [ ] **Driver compatibility smoke-test expansion** `[P2]` — The existing `tdeck driver test` validates ICD JSON and runs `vulkaninfo`, but does not surface feature gaps that predict DXVK failures.
  - **Implementation:** parse `vulkaninfo` summary into structured fields (API version, driver, extensions such as `VK_KHR_swapchain`, `VK_EXT_external_memory_dma_buf`, `VK_KHR_present_wait`), show pass/warn per feature, and record last test time in driver metadata. Keep the command exit-code contract intact.
  - **Exit criteria:** JSON and human output agree; a mock `vulkaninfo` fixture exercises pass, warn and missing-tool cases.

---

## Pillar 3 — Dependency Automation & Legacy Windows / ExaGear Era Support

### Offline redistributables & dependencies

- [ ] **Offline-capable per-prefix redistributable installer** `[P0]` — Winlator/GameHub users expect one-click VC++ 2005–2022, DirectX Jun2010, PhysX, OpenAL, XAudio2, LAV Filters, Wine Mono/Gecko and .NET; manual winetricks under Box64 often breaks. Note `tdeck deps --repair` only fixes **host** Termux packages, and fresh `wineboot` currently disables `mscoree`/`mshtml` via `WINEDLLOVERRIDES`.
  - **Implementation:** add a core redistributable manager with a manifest of supported packages (name, architecture, installer, checksum, silent flags, compatible runners). Allow download into `cache/redist/` or import of user-supplied archives/installers for offline installs, verify checksums and architecture, run installers through the container's resolved runner with timeouts and logs, and never bundle proprietary Microsoft binaries in the repository. Expose `tdeck prefix deps <container> list|install|remove` plus TUI/GUI controls; host deps stay under `tdeck deps`.
  - **Exit criteria:** installing a fixture package writes a per-prefix record and succeeds offline from cache; bad checksum/arch aborts before touching the prefix; existing `wineboot` override behaviour is unchanged unless the user installs Mono/.NET.

- [ ] **Per-prefix redistributable manifest, conflict detection and uninstall** `[P1]` — Repeated installs duplicate DLLs and clash with DXVK/VKD3D/D7VK ownership; users cannot see what is installed.
  - **Implementation:** store `.tdeck-redist.toml` per prefix listing packages, files (with hashes), source archive and timestamp; detect overlaps with `.tdeck-dxvk.toml` and translator/D7VK injection; support uninstall and repair from cache; integrate with snapshots before every install.
  - **Exit criteria:** list/remove/repair round-trips on a temp prefix; conflicts with DXVK-owned DLLs are reported before overwrite; uninstall restores snapshot-owned files.

- [ ] **Transactional install and rollback integration** `[P1]` — A failed redistributable or .NET install can leave a prefix half-modified.
  - **Implementation:** wrap each install in snapshot → run → verify exit code and key files → commit or auto-rollback; support `--dry-run`; stream installer output to the log buffer with a concise summary.
  - **Exit criteria:** forced installer failure leaves the prefix equivalent to the pre-install snapshot; dry-run lists planned actions.

### Legacy Windows, audio & ExaGear-era presets

- [ ] **Legacy Win9x/2000/XP presets and wrappers** `[P1]` — ExaGear handled many 32-bit and older titles with specific DDraw/registry tweaks; TermuxDeck supports Windows 10/11/7/XP `system.reg` rewrites, but not 95/98/ME/2000 presets or wrapper guidance.
  - **Implementation:** extend Windows version handling with 2000/98/ME where the runner supports registry settings, clearly flagging unsupported/experimental states; add preset bundles for CNC DDraw, D7VK, WineD3D and dgVoodoo2 import/override paths, plus `WINEDLLOVERRIDES` presets. Document that 16-bit DOS/Windows binaries need external emulation (not NTVDM).
  - **Exit criteria:** registry rewrite tests cover each new version or emit a documented unsupported error; legacy presets generate expected env and overrides; docs explain their limits.

- [ ] **Audio backend and latency presets for crackle/pop fixes** `[P1]` — `pulse_latency_ms` and `audio_backend` exist, but Winlator/ExaGear users still chase crackling with 90 ms ALSA/Pulse latency, missing backends or wrong sink routing.
  - **Implementation:** add one-click audio presets (low-latency, high-latency 90 ms PulseAudio, ALSA/PipeWire variants) mapped to the existing `audio_backend`/`pulse_latency_ms` variables; detect available sinks and per-backend variables; add a short diagnostic section in `doctor` and the crash analyzer for audio init failures. Validate values before save.
  - **Exit criteria:** each preset emits the tested env keys and respects `[env]`; invalid latency values are rejected; doctor lists detected audio session facts.

- [ ] **Low-end / ARM32 probing and resource-aware defaults** `[P2]` — ExaGear-era devices and 32-bit users hit silent failures when a component is aarch64-only or RAM is tight; low-memory defaults are not suggested.
  - **Implementation:** probe ABI, RAM, CPU features (ASIMD, LSE, BTI, PAC) and page size in a core probe; warn when a runner/driver requires features the device lacks; offer a low-memory preset (lower resolution, conservative DXVK/Box64 settings) and surface recommendations in `doctor`/first launch.
  - **Exit criteria:** probe handles missing `/proc`/`/sys` gracefully and is unit-tested with fixture strings; unsupported component combinations warn before launch.

- [ ] **Translator tuning presets and FEX/Box64 probing** `[P1]` — `TDECK_TRANSLATOR` supports WOWBox64/FEXCore and Box64 tweaks are typed, but users lack safe presets and feature checks (e.g. 4K vs 16K page kernels).
  - **Implementation:** add tested translator presets (Box64 safe/balanced/DynaRec-fast, FEXCore conservative/fast) layered on existing Box64 knobs, probe CPU/kernel page size for translator compatibility, and surface which translator a launch plan will inject. Keep the existing no-explicit-`BOX64_DYNAREC_WAIT=0` invariant enforced.
  - **Exit criteria:** preset tests assert exact Box64 env and that the wait invariant is never emitted as `0`; launch plan reports translator choice.

### Executable inspection & recommendations

- [ ] **Smart `.exe` inspector and preset recommender** `[P1]` — Users do not know whether a game is 32-bit/64-bit, DX8 or DX11, Unity or Unreal, or an installer. Winlator/GameHub hide this; TermuxDeck has ad-hoc exe launch but no inspection.
  - **Implementation:** add a dependency-free PE parser in `tdeck-core`: machine type (`x86`, `x86_64`, `ARM64`, `ARM64EC`), subsystem, imports (D3D8/9/10/11/12, OpenGL/GL, Vulkan, .NET `mscoree`, audio DLLs), version/resource info, Unity/Unreal/.NET signatures and installer/bundler detection. Add `tdeck inspect <exe> [--json]` and show findings in TUI/GUI with suggestions (driver/DXVK/D7VK/VKD3D/Box64/translator preset) and a "Create profile" action prefilled from results. Handle corrupt/non-PE files with clear errors.
  - **Exit criteria:** fixture PEs for x86, x86_64, ARM64/ARM64EC, Unity, Unreal, installer and corrupt input produce expected reports; CLI JSON is stable and tested; recommendations never auto-save without user action.

- [ ] **Runner/component architecture and feature validation** `[P2]` — `tdeck runners` and `doctor` detect runners and Box64 need, but not feature-level mismatches (missing `winewayland.drv`, glibc vs bionic, 32-bit builtins, arm64ec GUI limitations).
  - **Implementation:** extend runner scan metadata with ELF arch/interpreter, presence of `winewayland.drv`, WoW64 builtins and known-limitation flags; show in `doctor`/`runners --json`; warn when an arm64ec runner is selected for GUI games given the documented upstream `CreateWindow FAILED` issue.
  - **Exit criteria:** metadata extraction is unit-tested on fixture paths and graceful when optional directories are missing.

---

## Pillar 4 — Diagnostics, Crash Recovery & Ergonomics

### Crash analysis & recovery

- [ ] **Persistent per-launch logs and post-crash root-cause analyzer** `[P0]` — All competitors show raw logs; users cannot tell "missing `vcruntime140.dll`" from a GPU crash. TermuxDeck keeps an in-memory ring buffer; crashes lose context when the frontend closes.
  - **Implementation:** persist each launch log to `logs/<game>/<run-id>.log` with exit code, plan summary and timestamps; add rotation, per-run search and export (never uploading). Parse common signatures on non-zero exit and provide fixes: missing `vcruntime140.dll` → redist installer; `No DRI3 support` → display fallback; `vkCreateSwapchainKHR` failure → driver/WSI/resolution; `c0000135` → 32-bit syswow64/redist; `CreateWindow FAILED` with arm64ec → switch runner; Box64 DynaRec crash → Stability preset/translator preset; missing Box64/runner; disk full. Add `tdeck analyze [--last|--log <file>] [--json]`, a last-crash card in TUI/GUI and an "Apply suggested fix" action that previews changes.
  - **Exit criteria:** fixture log snippets map to expected diagnoses with tests; logs never leave the device; analyzer reports no crash when exit code is zero; rotation caps directory size.

- [ ] **Orphan process and zombie audio/X11 reaper** `[P0]` — Crashed sessions leave `wineserver`, `wine`, `box64`, `fex`, `pulseaudio` and stale X11 locks/sockets, which blocks the next launch or leaks memory. TermuxDeck already has scoped `wineserver -k`, `KILL ALL WINE`, `kill_container` and stale socket removal.
  - **Implementation:** add a core reaper that identifies TermuxDeck-owned processes by prefix/runner path boundaries (never unrelated Termux apps or other containers), cleans dead X11 socket/lock files and stray audio helpers started by our launches; run a startup scan, on-exit cleanup and optional periodic sweep; add `tdeck reap [--dry-run] [--container <name>]` and TUI/GUI status counts. Record launcher-owned child PIDs in the journal.
  - **Exit criteria:** tests with spoofed cmdlines prove path-boundary safety; `--dry-run` only reports; no live container process is killed by scoped reap; stale sockets from crashed sessions are removed.

- [ ] **Crash-safe launch journal, session restore and last-known-good** `[P1]` — A crash during a launch can leave `wm size` overridden, locks held or a display session half-running, and after a bad tweak users cannot return to the last working launch.
  - **Implementation:** write a small journal (`runtime/launch-state.json` or per container) with child pids, display backend, original display metrics, snapshot ids, last-known-good config and open task locks; on next startup detect unclean exits, offer restore/cleanup and release stale locks safely (reusing `TaskLock` and X11 teardown). Add "launch safe mode" (Stability preset + conservative driver fallback + snapshot) and "revert to last known good" in TUI/GUI/CLI.
  - **Exit criteria:** killing the launcher mid-launch leaves a journal that the next start cleans up; normal exit removes it; reverting restores stored profile/overrides and links snapshots; tests cover both paths.

### Storage, health & health checks

- [ ] **Storage and bloat auditor** `[P1]` — Containers, shader caches, drivers, DXVK/VKD3D builds, runners and download archives accumulate with no visibility; `tdeck clean` only removes test containers/games.
  - **Implementation:** add `tdeck storage [--json]` reporting totals and per-item sizes for containers, prefixes, shader caches, drivers, runners, DXVK/VKD3D/translators, snapshots and `cache/` downloads; list largest files and orphaned/unreferenced components (drivers/runners/DXVK builds not used by any profile/container); add one-key cleanup of old logs, unused archives, orphaned prefixes and duplicate downloads with dry-run and confirmation. Expose summary and safe cleanup in TUI/GUI; keep existing `tdeck clean` semantics intact.
  - **Exit criteria:** auditor uses bounded traversal, skips symlinks safely, handles permission errors gracefully; cleanup dry-run matches real delete set; unit tests with temp trees.

- [ ] **Doctor health checks for storage, orphans and system capabilities** `[P1]` — Existing `doctor` covers sessions, X11 clients, tools, shmem, DRI3 and hints, but not free space, zombie processes, snapshots or device capability probes.
  - **Implementation:** extend `doctor` (add `--json`) with free-disk-space warnings, orphan process/socket summary, snapshot/snapshot-cache size, component architecture mismatches, `/dev/ntsync` and page-size probe, missing redistributables, and GPU vendor summary; keep exit code 2 for profile parse errors and document other exit codes.
  - **Exit criteria:** doctor output remains readable and script-friendly; `--json` schema is tested; missing `/proc`/`/sys` entries degrade to `n/a`.

- [ ] **Diagnostics bundle export (local, user-initiated)** `[P1]` — Bug reports need logs, doctor output and versions; users paste huge raw blocks or nothing.
  - **Implementation:** add `tdeck diag bundle [out.zip]` collecting doctor output, version/commit, selected profile TOMLs, launch logs, component metadata and analyzer results into an archive with optional path redaction; never auto-upload and keep telemetry off by default. Wire a button in TUI/GUI Logs.
  - **Exit criteria:** bundle excludes `drive_c`, registry, executables and credentials; redaction test covers home/root paths; CLI and GUI produce identical file sets.

### Controls, ergonomics & ecosystem

- [ ] **Controller, hotkey and input-profile import/export** `[P2]` — Winlator users rely on reusable `.icp` control profiles, touch overlays and session hotkeys; TermuxDeck has none. Android-level touch overlays are outside a Termux binary's reach, so scope this honestly to what Termux/Termux:X11 sessions and Wine can consume.
  - **Implementation:** add a core input-profile model (keyboard mappings, gamepad/XInput/DInput bindings, hotkey assignments) stored per game, with import/export of `.icp`-compatible data where the format maps losslessly (otherwise convert with a report). Detect connected controllers via `/dev/input`/evdev where readable and document limits. Add session hotkeys (kill game, toggle HUD, cycle resolution, capture log, screenshot if an external capture tool is present) delivered through the frontend or X11/Wayland session, configurable in TUI/GUI. Do not claim Android overlay injection support.
  - **Exit criteria:** profiles round-trip per game and export/import with validation; hotkeys trigger only in active TermuxDeck sessions; docs list evdev/permission and overlay limits.

- [ ] **Frontend keymap parity and discoverability** `[P2]` — TUI and GUI expose different actions with different discoverability; newcomers rely on README tables.
  - **Implementation:** derive key hints from one core action registry so TUI keybinding overlay, status bar and GUI tooltips stay in sync; add a command palette/action search; ensure every P0/P1 action has CLI, TUI and GUI entry points.
  - **Exit criteria:** tests assert action registry coverage; help overlay lists every bound action with no duplicates.

- [ ] **Preset/source compatibility notes in UI** `[P2]` — Users mix drivers, runners and DXVK builds from unrelated forks and get unexplained failures.
  - **Implementation:** attach short compatibility notes/tags (Bionic only, glibc wrapper, x86 under Box64, arm64ec caveat, Adreno-only Turnip, Vulkan 1.1 DXVK-Sarek) to installed drivers/runners/DXVK metadata from Hub and auto-discovery; show warnings before launch on mismatches.
  - **Exit criteria:** metadata is optional and backward compatible; inspector shows notes; launch warnings never block a user override.

---

## Suggested implementation sequence

Priorities are proposals; sequence by user impact and dependency order.

1. **Short term — P0 reliability & compatibility**
   - Persistent logs + post-crash analyzer, orphan reaper, crash-safe journal.
   - Base snapshot/rollback + auto-snapshot before risky prefix mutations.
   - Offline redistributable installer foundation with per-prefix manifest.
   - Non-Adreno/legacy GPU presets and override provenance view.
2. **Mid term — P1 quality of life**
   - Portable config bundles, template presets, profile explain/diff, UI parity, shared-container guardrails.
   - Resolution/fullscreen enforcement, unified frame limiter, telemetry overlay, shader cache tools, sync-mode selector.
   - Native file browser, storage auditor, diagnostics bundle, doctor health checks, audio/legacy presets, PE inspector and recommender.
3. **Long term — P2 ecosystem polish**
   - User-defined presets, schema versioning, experiment mode, WSI/display guidance polish, driver test expansion, ARM32/low-end probing, runner metadata validation, keymap parity and compatibility notes, controller/hotkey profiles.

## Out of scope

- **Digital storefronts and accounts:** Steam, Epic Games Store, GOG, Ubisoft Connect or any storefront login, cloud sync, account auth or game-library integration. None of these belong in TermuxDeck's roadmap.
- **Root, proot or chroot:** TermuxDeck stays native Termux without privileged runtimes.
- **Writing into `$PREFIX/lib`:** all driver/runtime shims remain in the data root under `runtime/lib`.
- **Bundling proprietary Microsoft redistributables in the repository:** installers are downloaded or user-supplied into a local cache.
- **Automatic telemetry or log uploads:** diagnostics stay local and user-initiated.
