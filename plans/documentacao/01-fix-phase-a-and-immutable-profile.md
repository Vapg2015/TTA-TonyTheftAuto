# Feature: 01-fix-phase-a-and-immutable-profile

- **Status:** `Partially verified` (`[INCERTEZA]` live `sl.interposer.dll` ABI & hardware run scheduled in Task `04`)
- **Date:** 2026-12-16
- **Related Files:** `crates/victory-core/src/{lib.rs,policy.rs,config.rs,profile.rs}`, `crates/victory-gpu/src/{lib.rs,host.rs,queue.rs,external.rs,copystat.rs,draw.rs,save_share.rs,streamline.rs,streamline/{abi.rs,plan.rs,fsr.rs},host/{menu.rs,panel.rs}}`, `tests/phase6_profile_and_policy.rs`

## 1. Objective & Scope
- **Goal:** Resolve all 52 compilation errors (36 default + 16 `--all-features`) and lifecycle regressions from Phase A (`916b118`) in `victory-gpu`, enforce the zero-write immutable game directory invariant (`ensure_outside_game_dir`, `ensure_writable_user_dir`), and introduce `VictoryProfile` (`%LOCALAPPDATA%\victory\profile.toml`).
- **Out of Scope:** Live FidelityFX `ffxDispatch` hooking (Task `03`), signed Streamline SDK auto-downloader and Ray Reconstruction / Reflex / FG execution (Task `04`), transactional BLAKE3 `.zip` save export/import (Task `06`), and the Direct2D Desktop Launcher UI (Task `07`).

## 2. Architecture & Data Flow
- **CLI / Core / Loader (`victory-core`):**
  - Added `PolicyError::InsideGameDir`, `ensure_outside_game_dir`, and `ensure_writable_user_dir` in `policy.rs` (canonicalizing existing prefixes, normalizing `..`, and performing case-insensitive component matching on Windows).
  - Updated `Config::cache_subdir` and `Config::data_subdir` in `config.rs` to validate against `game_dir` as well as `.victory-root`, and exported `default_victory_root()`.
  - Implemented `VictoryProfile` (`schema_version = 1`) in `profile.rs` with `ProfilePaths`, `ConsoleModel`, `RayTracingConfig`, `NvidiaSuiteConfig`, `InputConfig`, atomic `.tmp` + rename persistence (`save_to`), strict validation (`validate`), and `to_env_pairs()`.
- **System HLE / Formats / Pipeline:** `N/A`
- **GPU Backend / Shader Recompiler (`victory-gpu`):**
  - Fixed C-ABI signatures and types in `streamline/{abi.rs,plan.rs,fsr.rs}` and `streamline.rs` (`ResourceTag::resource` as `*mut Resource`, `Preferences::show_console` and `ReflexOptions::use_markers_to_optimize` as `bool`, `DlssgOptions::on_error_callback`, `fsr::get_functions`, and `hudless_texture` / `texture()` / `framegen_wanted()` helpers).
  - Restored `queue::worker()` (previously emptied in `916b118`), moved `panel.draw` / `menu.draw` before `copy.close()` in `Host::present_now()`, and wired `HostList` `upscale_id` / `hudless_id` tracking into `Host::submit()`.
  - Fixed `copystat::{peek, process_memory}`, `draw::dropped_now`, `external::prepare_input`, and `host::panel::Panel` visibility under `--all-features`.
  - Sanitized `host/menu.rs` and `save_share.rs`: removed legacy `foxhound` / game-folder `Saves` write paths, enforced `ensure_writable_user_dir` on `VICTORY_STREAMLINE_LOG`, `victory-settings.txt`, `bindings.ini`, `VICTORY_WARMUP_MARK`, and `save_share::{share, data, export, stage}`, replaced `powershell.exe` shell interpolation in `Menu::restart` with direct `CreateProcessW` on the executable, and removed concurrent `std::env::set_var`/`remove_var` in `Menu::apply_live`.

## 3. Contracts (CLI / Env Switches / Internal APIs)
- **Public APIs:**
  - `victory_core::ensure_outside_game_dir(path: &Path, game_dir: &Path) -> Result<(), PolicyError>`
  - `victory_core::ensure_writable_user_dir(path: &Path, game_dir: Option<&Path>) -> Result<(), PolicyError>`
  - `victory_core::VictoryProfile::{load, load_from, save, save_to, validate, to_env_pairs}`
- **Parameters & Defaults:**
  - `VictoryProfile` defaults: `ConsoleModel::SeriesX`, `RayTracingConfig { enabled: true, gpu_only_bvh: true, shader_opt_mask: 127 }`, `UpscalerPreference::RayReconstructionAuto`, `DlssQualityMode::Quality`, `DlssPreset::PresetK`, `frame_gen_2x: true`, `ReflexMode::LowLatencyBoost`, `nis_sharpness: None` (`0.0..=1.0`), `deep_dvc: None` (`0.0..=1.0`), `mouse_sensitivity: 0.135` (`0.015..=1.5`).
  - `VICTORY_PROFILE`: overrides default `%LOCALAPPDATA%\victory\profile.toml` path (must stay outside `.victory-root` and `game_dir`).
- **Output / Diagnostics:** Non-overlapping `cache_dir` / `data_dir` check; tracing warnings when any writable path or log directory targets `.victory-root` or `VICTORY_GAME_DIR`.

## 4. Security, Lifetime & Edge Cases Applied
- **Security & Lifetime Controls:** `[SEC-GLOBAL-2]` immutable game directory enforcement (`ensure_outside_game_dir` + `ensure_writable_user_dir`), `[SEC-HLE-FS]` removal of `powershell.exe` shell interpolation in `Menu::restart`, `[SEC-GPU-SHADER]` `unsafe_op_in_unsafe_fn = "deny"` compliance with documented `// SAFETY:` comments, and removal of unsafe multi-threaded `std::env::set_var` in `Menu::apply_live`.
- **Edge Cases & Limits:** Handles non-existent destination paths via longest-existing-prefix canonicalization, `..` traversal, case-insensitive Windows paths, file-vs-directory `game_exe` targets, overlapping `cache_dir`/`data_dir`, and `#[serde(deny_unknown_fields)]` on TOML structs.

## 5. Verification & Tests
- **Test Files:** `tests/phase6_profile_and_policy.rs`, `crates/victory-core/src/{policy.rs,config.rs,profile.rs}`, `crates/victory-gpu/src/{save_share.rs,host/menu.rs}`
- **Executed Checks:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: `Verified`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: `Verified`
  - `cargo test --workspace --locked`: `Verified`
  - `cargo xtask policy`: `Verified`

## 6. Open Questions / `[INCERTEZA]`
- `[INCERTEZA]` Exact binary layout compatibility of `crates/victory-gpu/src/streamline/abi.rs` against live `sl.interposer.dll` (Streamline 2.14.16) will be empirically verified on RTX 4070 once `victory-core::sdk` and live `ffxDispatch` wiring land in Tasks `03` and `04`.
