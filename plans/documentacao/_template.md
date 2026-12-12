# Feature: <Feature Name>

- **Status:** `Draft` | `Implemented` | `Verified`
- **Date:** YYYY-MM-DD
- **Related Files:** `crates/victory-<crate>/src/...`, `tests/...`

## 1. Objective & Scope
- **Goal:** <1–2 sentences describing the porting, compatibility, rendering, or CPU/GPU/memory performance problem this feature solves.>
- **Out of Scope:** <What was intentionally excluded.>

## 2. Architecture & Data Flow
- **CLI / Core / Loader (`apps/victory`, `victory-core`, `victory-pe`, `victory-loader`):** <Commands, config switches, or loader changes — or `N/A`.>
- **System HLE / Formats / Pipeline (`victory-hle`, `victory-formats`, `victory-pipeline`, `victory-game`):** <Emulated APIs, virtual I/O, or cache/container decoders — or `N/A`.>
- **GPU Backend / Shader Recompiler (`victory-gpu`, `victory-shader`):** <D3D12 queues/heaps/guards, `VICTORY_*` tuning switches, or GFX10->DXIL passes — or `N/A`.>

## 3. Contracts (CLI / Env Switches / Internal APIs)
- **Interface / Command / Switch:** `<victory subcommand>`, `<pub fn signature>`, or `VICTORY_<SWITCH>=<value>`
- **Parameters & Defaults:** `<Valid ranges, opt-in/default behavior, fallback rules>`
- **Output / Diagnostics:** `<Expected return values, tracing targets, or frame metrics>`

## 4. Security, Lifetime & Edge Cases Applied
- **Security & Lifetime Controls:** <Asset policy compliance, `ensure_outside_repo`, `HostPolicy` confinement, checked parser bounds, `KeptResource`/`retire` fence safety — referencing `[SEC-*]`.>
- **Edge Cases & Limits:** <Unaligned ranges, multi-queue races, 12 GB VRAM budget limits, `wave32` lane masks, fallback on unsupported paths.>

## 5. Verification & Tests
- **Test Files:** `tests/<test_file>.rs` and crate unit tests
- **Executed Checks:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: `<Verified / Failed / Not verified>`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: `<Verified / Failed / Not verified>`
  - `cargo test --workspace --locked`: `<Verified / Failed / Not verified>`
  - `cargo xtask policy`: `<Verified / Failed / Not verified>`

## 6. Open Questions / `[INCERTEZA]`
- <List any `[INCERTEZA]` items requiring live empirical runs on target hardware (i7-12700KF + RTX 4070 12 GB) or `None`.>
