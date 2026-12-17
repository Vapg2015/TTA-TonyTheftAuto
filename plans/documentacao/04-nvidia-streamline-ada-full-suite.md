# Feature: 04-nvidia-streamline-ada-full-suite

- **Status:** `Partially verified`
- **Date:** 2026-12-16
- **Related Files:** `crates/victory-core/src/{lib.rs,sdk.rs}`, `crates/victory-gpu/src/{host.rs,streamline.rs,streamline/abi.rs,streamline/suite.rs}`, `tests/phase8_nvidia_streamline_and_ffx.rs`

## 1. Objective & Scope
- **Goal:** Provide verified NVIDIA Streamline / NGX SDK caching (`WinVerifyTrust` + SHA-256 + HTTPS WinHTTP fetcher into `%LOCALAPPDATA%\victory\sdk`) and wire the complete NVIDIA Ada Suite (`sl.dlss_d` Ray Reconstruction with 120-frame hysteresis fallback & `slFreeResources` weight eviction to `sl.dlss` Transformer K/J, `sl.dlss_g` 2x, `sl.reflex` + `sl.pcl`, `sl.nis`, `sl.deepdvc`, `sl.nrd`, and HDR10/scRGB swapchain color spaces).
- **Out of Scope:** Desktop Launcher GUI `victory get-dlss` command (Task `07-modern-direct2d-desktop-launcher`) and live 30+ minute RTX 4070 hardware certification (Task `08-live-60fps-certification-and-defaults`).

## 2. Architecture & Data Flow
- **CLI / Core / Loader (`apps/victory`, `victory-core`, `victory-pe`, `victory-loader`):** `victory_core::sdk` validates SDK directories outside the repo and `game_dir`, computes streaming FIPS 180-4 SHA-256 digests, enforces Windows Authenticode via `WinVerifyTrust`, and downloads SDK binaries over TLS (`WinHTTP` `WINHTTP_FLAG_SECURE`) using atomic `.part` staging.
- **System HLE / Formats / Pipeline (`victory-hle`, `victory-formats`, `victory-pipeline`, `victory-game`):** `N/A` (consumed via Task 03 `victory_hle::modules::fidelityfx` -> `victory_gpu::streamline`).
- **GPU Backend / Shader Recompiler (`victory-gpu`, `victory-shader`):** `streamline::suite::UpscalerController` manages `ActiveRayReconstruction` (`FEATURE_DLSS_RR`) <-> `ActiveDlssTransformer` (`FEATURE_DLSS`) transitions with a 120-frame hysteresis lock and `slFreeResources` VRAM weight eviction; `streamline::abi` defines `DlssDOptions`, `NisOptions`, `DeepDvcOptions`, and `NrdOptions`; `host::Presenter::new` routes through `streamline::swap_chain_factory` and configures HDR10 (`G2084_P2020`) / scRGB (`G10_P709`) via `IDXGISwapChain3::SetColorSpace1`.

## 3. Contracts (CLI / Env Switches / Internal APIs)
- **Interface / Command / Switch:** `victory_core::sdk::{default_sdk_dir, verify_sdk_dir, fetch_https_verified, verify_sha256, verify_authenticode}`, `VICTORY_DLSS_RR=auto|1|force|0`, `VICTORY_REFLEX=off|on|boost`, `VICTORY_NIS=1`, `VICTORY_DEEPDVC=1`, `VICTORY_NRD=1`, `victory_gpu::streamline::{UpscalerController, ada_suite_status, color_space_for_raw_format}`.
- **Parameters & Defaults:** `RayReconstructionAuto` defaults to `sl.dlss_d` when 4 G-Buffer targets are present, locking to `sl.dlss` for `RR_HYSTERESIS_FRAMES = 120` when absent; `MAX_SDK_FILE_BYTES = 256 MiB`.
- **Output / Diagnostics:** `AdaSuiteStatus` reports active upscaler state, feature readiness (`rr_ready`, `sr_ready`, `fg_ready`, `reflex_boost`, `nis_ready`, `deepdvc_ready`, `nrd_ready`), and VRAM weight eviction counts.

## 4. Security, Lifetime & Edge Cases Applied
- **Security & Lifetime Controls:** `[SEC-GLOBAL]` / `[SEC-CLI-LOADER]` enforced via `ensure_outside_repo`, `ensure_outside_game_dir`, HTTPS-only URLs, filename traversal rejection, SHA-256 verification, and `WinVerifyTrust` Authenticode checks before atomic rename. `[SEC-GPU-SHADER]` satisfied with `unsafe_op_in_unsafe_fn = "deny"` and `// SAFETY:` invariants on all WinHTTP, `WinVerifyTrust`, DXGI, and Streamline FFI calls.
- **Edge Cases & Limits:** Missing or unsigned SDK binaries fall back cleanly without crashing; unsupported HDR output color spaces fall back to SDR; `slFreeResources` only fires on state transitions.

## 5. Verification & Tests
- **Test Files:** `crates/victory-core/src/sdk.rs`, `crates/victory-gpu/src/streamline/suite.rs`, `tests/phase8_nvidia_streamline_and_ffx.rs`
- **Executed Checks:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: `Verified`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: `Verified`
  - `cargo test --workspace --locked`: `Verified` (`9/9` in `phase8_nvidia_streamline_and_ffx.rs`, `20/20` in `victory-core`)
  - `cargo xtask policy`: `Verified` (`232 files ok`)

## 6. Open Questions / `[INCERTEZA]`
- `[INCERTEZA-3]` Exact Streamline 2.14.16 DLL SHA-256 digests and live RTX 4070 `sl.dlss_d` / `sl.dlss_g` / `sl.reflex` / `sl.nis` / `sl.deepdvc` / `sl.nrd` runtime telemetry remain to be verified against signed NVIDIA Streamline binaries on target hardware (Task `08`).
