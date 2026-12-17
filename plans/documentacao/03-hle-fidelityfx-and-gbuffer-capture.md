# Feature: 03-hle-fidelityfx-and-gbuffer-capture

- **Status:** `Partially verified`
- **Date:** 2026-12-16
- **Related Files:** `crates/victory-hle/src/modules/{fidelityfx.rs, mod.rs}`, `crates/victory-gpu/src/{lib.rs, external.rs, streamline.rs, streamline/abi.rs}`, `tests/{Cargo.toml, phase8_nvidia_streamline_and_ffx.rs}`

## 1. Objective & Scope
- **Goal:** Intercept `amd_fidelityfx_loader_xbox.dll` (`ffxCreateContext`, `ffxDestroyContext`, `ffxDispatch`, `ffxQuery`) in `victory-hle` to control Series X internal render scaling for DLSS modes (`1706x960 -> 2560x1440` in Quality) and forward upscale + G-Buffer (`DiffuseAlbedo`, `SpecularAlbedo`, `NormalRoughness`, `SpecularHitDistance`) resources into `victory-gpu::streamline` with `KeptResource` retention.
- **Out of Scope:** Loading `sl.interposer.dll` / `sl.dlss_d.dll` and wiring the live Streamline Ada state machine (covered in Task `04-nvidia-streamline-ada-full-suite`).

## 2. Architecture & Data Flow
- **CLI / Core / Loader (`apps/victory`, `victory-core`, `victory-pe`, `victory-loader`):** Read-only `victory inspect --imports` confirmed `game_scarlett_master.exe` imports exactly 4 functions from `amd_fidelityfx_loader_xbox.dll`: `ffxCreateContext`, `ffxDestroyContext`, `ffxDispatch`, `ffxQuery`.
- **System HLE / Formats / Pipeline (`victory-hle`, `victory-formats`, `victory-pipeline`, `victory-game`):** `victory_hle::modules::fidelityfx` registers the 4 exports for `amd_fidelityfx_loader_xbox.dll`, scales `ffxQuery` render resolution / upscale ratio queries for active DLSS modes, and translates `FfxApiDispatchDescUpscale` + optional chained `FfxApiDispatchDescUpscaleGBuffer` into `victory_gpu::streamline::Upscale`.
- **GPU Backend / Shader Recompiler (`victory-gpu`, `victory-shader`):** `streamline::Upscale` now carries `GBuffer`; `external::host_texture` and `streamline::note` register `HostTexture`s via `HostList::keep_texture` (`KeptResource`); `streamline::abi` defines G-Buffer `BUFFER_*` tags and `FEATURE_DLSS_RR`.

## 3. Contracts (CLI / Env Switches / Internal APIs)
- **Interface / Command / Switch:** `amd_fidelityfx_loader_xbox.dll::{ffxCreateContext, ffxDestroyContext, ffxDispatch, ffxQuery}`, `VICTORY_DLSS=<mode>`, `victory_gpu::streamline::{Upscale, GBuffer, gbuffer_captured_frames}`.
- **Parameters & Defaults:** `Mode::Quality` scales `2560x1440` to `[1706, 960]` (even-aligned `1.5x` per axis); `VICTORY_DLSS=1|on|quality|balanced|performance|ultraperformance|dlaa` overrides `ffxQuery` render scale.
- **Output / Diagnostics:** `FFX_API_RETURN_OK` (`0`) on valid calls, `FFX_API_RETURN_ERROR_PARAMETER` (`3`) on null pointers; `gbuffer_captured_frames()` counts frames with complete 4-target RR G-Buffer capture.

## 4. Security, Lifetime & Edge Cases Applied
- **Security & Lifetime Controls:** All `unsafe extern "system"` exports carry `# Safety` docs and satisfy `unsafe_op_in_unsafe_fn = "deny"` (`[SEC-GPU-SHADER]`). `external::host_texture`, `streamline::note`, and HUD-less capture call `HostList::keep_texture` / `HostList::keep` so early `Release()` calls cannot drop underlying D3D12 heaps/resources while command lists are in flight.
- **Edge Cases & Limits:** `p_next` descriptor chains are bounded to `MAX_PNEXT_CHAIN = 64` nodes to prevent infinite loops on cyclic or malformed chains; `ffxDispatch` safely falls back (`forwarded()`) when Streamline is inactive.

## 5. Verification & Tests
- **Test Files:** `crates/victory-hle/src/modules/fidelityfx.rs` (unit tests), `tests/phase8_nvidia_streamline_and_ffx.rs` (integration tests)
- **Executed Checks:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: `Verified`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: `Verified`
  - `cargo test --workspace --locked`: `Verified`
  - `cargo xtask policy`: `Verified` (`229 files ok`)

## 6. Open Questions / `[INCERTEZA]`
- `[INCERTEZA-1]` Exact G-Buffer RT slot indices (`NormalRoughness`, `Diffuse/Specular Albedo`, `HitDistance`) emitted by `game_scarlett_master.exe` require live `VICTORY_SHOT` inspection.
- `[INCERTEZA-3]` Exact Streamline 2.14 `sl_consts.h` `BUFFER_*` enum values (`BUFFER_DIFFUSE_ALBEDO`, `BUFFER_SPECULAR_ALBEDO`, `BUFFER_NORMAL_ROUGHNESS`, `BUFFER_SPECULAR_HIT_DISTANCE`) and `FEATURE_DLSS_RR` require verification against the signed Streamline SDK in Task `04`.
