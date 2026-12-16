# Feature: 02-cpu-thin-submit-heap-and-alderlake-wait

- **Status:** `Partially verified` (`[INCERTEZA]` live i7-12700KF + RTX 4070 `submit thread <= 22.0 ms` and `mwaitx` exception drop >95% require live `game_scarlett_master.exe` run)
- **Date:** 2026-12-16
- **Related Files:** `crates/victory-gpu/src/queue/behind.rs`, `crates/victory-gpu/src/queue.rs`, `crates/victory-gpu/src/list.rs`, `crates/victory-gpu/src/descriptor/host.rs`, `crates/victory-gpu/src/texture.rs`, `crates/victory-gpu/src/backreads.rs`, `crates/victory-gpu/src/shadow.rs`, `crates/victory-gpu/src/inplace.rs`, `crates/victory-loader/src/console_insn.rs`, `tests/phase7_thin_submit_and_wait.rs`

## 1. Objective & Scope
- **Goal:** Reduce CPU frame-submission and VEH exception overhead by introducing `ThinSubmitLane` (`VICTORY_THIN=1`), wiring NVIDIA bindless descriptor-heap sync/pool/copy-back switches (`VICTORY_SYNC_IN_PLACE=1`, `VICTORY_TEXTURE_POOL=1`, `VICTORY_WC_NO_BACK=1`, `VICTORY_SOFT_VIEWS=copies`), and accelerating `monitorx`/`mwaitx` fence waits with Intel Alder Lake `TPAUSE` + `WaitOnAddress`.
- **Out of Scope:** FidelityFX `ffxDispatch` / G-Buffer capture (Task `03`), NVIDIA Streamline Ada SDK integration (Task `04`), and live hardware profiling runs.

## 2. Architecture & Data Flow
- **CLI / Core / Loader (`victory-loader`):** `console_insn.rs` detects `CPUID.(7,0):ECX[5]` (`WAITPKG`) via `has_waitpkg()`, executes user-mode `tpause` (`tpause_cycles`) for short spin windows, and parks on `WaitOnAddress` (`alderlake_wait_u64`) for up to 1 ms when `MONITOR` holds a valid, aligned, readable `AtomicU64` address (`VICTORY_MWAITX_ACCEL=0` disables).
- **System HLE / Formats / Pipeline:** `N/A`
- **GPU Backend / Shader Recompiler (`victory-gpu`):**
  - `queue/behind.rs` implements `ThinSubmitLane` (FIFO work/fence queue with bounded `max_in_flight_frames` backpressure and background worker); `queue.rs` enables `behind()` when `VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`; `list.rs` defers `external` work until `close()` when `VICTORY_THIN=1`.
  - `descriptor/host.rs` adds `VICTORY_SYNC_IN_PLACE=1` (`sync_in_place()`) to skip empty `copied` allocation on zeroed descriptor ranges.
  - `texture.rs` adds `VICTORY_TEXTURE_POOL=1` (`texture_pool_enabled()`), enabling staging pool reuse unless `VICTORY_STAGING_POOL=0`.
  - `backreads.rs` + `shadow.rs` add `VICTORY_WC_NO_BACK=1` (`VICTORY_WC_NO_BACK_MIN_KB`, default `1024`) to skip large write-combined copy-back merges.
  - `inplace.rs` adds `VICTORY_SOFT_VIEWS=copies` (`soft_views_copies()`) to prefer copy-backed tracking over section view cuts.

## 3. Contracts (CLI / Env Switches / Internal APIs)
- **Interface / Command / Switch:**
  - `VICTORY_THIN=1` (`victory_gpu::{ThinSubmitLane, ThinLaneStats, thin_enabled}`)
  - `VICTORY_SYNC_IN_PLACE=1` (`victory_gpu::{sync_in_place, is_sync_in_place_value}`)
  - `VICTORY_TEXTURE_POOL=1` (`victory_gpu::{texture_pool_enabled, is_texture_pool_value}`)
  - `VICTORY_WC_NO_BACK=1`, `VICTORY_WC_NO_BACK_MIN_KB` (`victory_gpu::{wc_no_back_enabled, wc_no_back_min_bytes, should_skip_wc_copy_back}`)
  - `VICTORY_SOFT_VIEWS=copies` (`victory_gpu::{soft_views_copies, is_soft_views_copies}`)
  - `VICTORY_MWAITX_ACCEL=0` (`victory_loader::{alderlake_wait_u64, has_waitpkg, mwaitx_accel_enabled, tpause_cycles}`)
- **Parameters & Defaults:** All new `VICTORY_*` GPU switches are opt-in (`0`/unset by default); `VICTORY_MWAITX_ACCEL` is on by default (`0` reverts to `tpause_cycles`/`spin_loop`).
- **Output / Diagnostics:** `ThinSubmitLane::stats()` reports `enqueued`, `executed`, `fence_signals`, `fence_waits`, `backpressure_waits`, `in_flight_frames`, and `pending_items`.

## 4. Security, Lifetime & Edge Cases Applied
- **Security & Lifetime Controls:** `[SEC-CLI-LOADER]` `alderlake_wait_u64` verifies non-null, 8-byte alignment, and `VirtualQuery`-backed `readable(address, 8)` before dereferencing title memory; `[SEC-GPU-SHADER]` all `unsafe` blocks obey `unsafe_op_in_unsafe_fn = "deny"` with explicit `// SAFETY:` comments, and `ThinSubmitLane` preserves strict FIFO fence ordering; `[SEC-GLOBAL]` zero proprietary assets or hardcoded paths.
- **Edge Cases & Limits:** Unaligned/unreadable `monitorx` addresses fall back to `tpause_cycles` without touching memory; `ThinSubmitLane` clamps `max_in_flight_frames >= 1` and drains or stops cleanly on unmet fences at `shutdown()`.

## 5. Verification & Tests
- **Test Files:** `tests/phase7_thin_submit_and_wait.rs`, `crates/victory-gpu/src/queue/behind.rs` (unit tests)
- **Executed Checks:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: `Verified`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: `Verified`
  - `cargo test --workspace --locked`: `Verified`
  - `cargo xtask policy`: `Verified`

## 6. Open Questions / `[INCERTEZA]`
- `[INCERTEZA]` Live i7-12700KF + RTX 4070 measurements (`submit thread <= 22.0 ms`, `mwaitx` VEH trap reduction `>95%`) against `game_scarlett_master.exe` remain unverified until live certification run.
