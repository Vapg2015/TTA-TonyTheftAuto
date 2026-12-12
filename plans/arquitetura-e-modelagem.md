# Master Architecture, Security & Port Completion Blueprint

- **Date:** 2026-12-12
- **Status:** `Approved` (Blueprint — Pre-Implementation)
- **Target Hardware:** Intel Core i7-12700KF (`8P/16T + 4E = 20 threads`) | NVIDIA GeForce RTX 4070 12 GB (`Ada Lovelace`, `wave32`, SM 8.9) | 32 GB RAM | 1 TB NVMe SSD
- **Target Profile & Performance:** Xbox Series X profile at **>= 30 FPS native rendered (`<= 33.3 ms`)** with **Full `wave32` Ray Tracing + DLSS Quality / Ray Reconstruction**, scaling to **60 FPS displayed (`<= 16.6 ms`)** with **DLSS 3 Frame Generation 2x + NVIDIA Reflex Boost**
- **Immutable External Game Dump (`100% Read-Only`):** `<USER_GAME_DIR>\game_scarlett_master.exe` (configured locally in git-ignored `victory.toml` or `%LOCALAPPDATA%\victory\profile.toml`)

> [!IMPORTANT]
> **Zero-Write Game Directory Invariant:** No file inside `<USER_GAME_DIR>` is ever created, patched in-place, renamed, or deleted. All prepared PE/DLL images, shader/pipeline caches, NVIDIA Streamline/NGX SDK binaries, user profiles, keybindings, logs, and save archives reside strictly under `%LOCALAPPDATA%\victory\` (or user-configured external paths) validated at runtime by both `victory_core::ensure_outside_repo` and `victory_core::ensure_outside_game_dir`.

---

## 1. End-to-End Architecture & Frame Pipeline

```mermaid
flowchart LR
    Launcher["Native Win32 + Direct2D/DWM Launcher (apps/victory)"] -->|"Writes validated TOML"| Profile["%LOCALAPPDATA%/victory/profile.toml"]
    Launcher -->|"BLAKE3 transactional copy"| Saves["SaveManager (Z: data_dir)"]
    Launcher -->|"HTTPS + SHA-256 + WinVerifyTrust"| SDK["%LOCALAPPDATA%/victory/sdk (Streamline 2.14 + NGX)"]
    Launcher -->|"Detaches (0 MB runtime overhead)"| Runner["victory run --execute (Series X)"]

    Dump["Read-Only Game Dump (G:)"] -->|"victory-pe + victory-loader"| CachePE["Prepared DLLs in cache_dir"]
    CachePE -->|"Alder Lake TPAUSE/WaitOnAddress"| HLE["victory-hle (xmem, dstorage, fidelityfx, gameinput)"]
    HLE -->|"FfxDispatchInputs + G-Buffer Tags"| Thin["ThinSubmitLane (8 P-cores, queue/behind.rs)"]
    Thin -->|"ReBAR 512MB + 1280MB VRAM"| GPU["victory-gpu (D3D12 Host + 52/52 BVH + 64/64 RT)"]
    GPU -->|"Auto RR -> Transformer SR fallback"| SL["Streamline Ada Suite (sl.dlss_d, sl.dlss_g, sl.reflex, sl.nis, sl.deepdvc)"]
    SL -->|"60 FPS HDR10/SDR + F1/F3 Overlay"| Present["DXGI SwapChain Present"]
```

---

## 2. Domain Contracts, Memory Lifetimes & Security Blueprint

### 2.1. Hardware Frame-Time, VRAM & Host RAM Budgets

| Resource | Hard Cap / Target | Budget Allocation & Engineering Mechanism |
| :--- | :--- | :--- |
| **CPU Frame Budget (8 P-cores / 16T)** | **<= 22.0 ms** (down from `68-96 ms`) | `ThinSubmitLane` (`VICTORY_THIN=1`) overlaps CPU Frame `N+1` with GPU Frame `N`; Alder Lake user-mode `UMWAIT`/`TPAUSE` + `WaitOnAddress` replaces `280,000` VEH `monitorx`/`mwaitx` kernel exceptions/s; in-place NVIDIA descriptor heap sync (`VICTORY_SYNC_IN_PLACE=1`, `VICTORY_WC_NO_BACK=1`, `VICTORY_SOFT_VIEWS=copies`). |
| **CPU I/O Budget (4 E-cores / 4T)** | **0.00% P-core leakage** | `VICTORY_SLOW_CORES_MIN=4`, `VICTORY_DISK_CORES=slow`, `VICTORY_DISK_WORKERS=4` + persistent `SEC_RESERVE` section views & 64-page batched `xmem::map_alias_batch`. |
| **GPU Native Frame Budget (RTX 4070)** | **<= 28.5 ms** (`>= 30 FPS` before FG) | DLSS Quality (`66.7%` axis scale = `44.4%` shaded/traced pixels) via `victory_hle::modules::fidelityfx` + `1,280 MB` GDDR6X buffers + `512 MB` ReBAR GPU-Upload windows + `VICTORY_SHADER_OPT=127` (`WIDE` 128-bit loads) + hoisted 64 KiB page-directory pointers in `image_bvh*` DXIL loops + Tensor Core `sl.dlss_d` unified denoising/upscaling (`~2.2 ms`). |
| **GPU Displayed Frame Budget (FG 2x)** | **<= 16.6 ms** (`60 FPS` displayed) | Ada 4th-Gen Optical Flow Accelerator `sl.dlss_g` (`2x`, `~2.5 ms`) + `sl.reflex` Low Latency Boost (`slReflexSleep` synchronized with title fence pacing). |
| **RTX 4070 12 GB VRAM Budget** | **<= 10,240 MB** (`~11.1 GB` DXGI ceiling) | `<= 7,200 MB` tiled/placed texture pool (`VICTORY_TEXTURE_ROOM_PERCENT=80`) + `1,280 MB` `card_buffers` (`MIN_KB=64`) + `512 MB` ReBAR `card_windows` + `~1,150 MB` Streamline/NGX active weights & FG buffers (inactive `sl.dlss` or `sl.dlss_d` weights evicted via `slFreeResources`). |
| **Host 32 GB RAM + NVMe Commit** | **<= 28.0 GB** working set | `CopySlotPool` cap at `896` loose 4 MiB windows (`reclaim_unmapped`), `VICTORY_ALLOCATOR_TRIM=1`, `VICTORY_WC_NO_BACK=1`, and `24-32 GB` NVMe pagefile readiness check in Launcher. |

### 2.2. Core Domain Contracts (`victory-core`, `victory-hle`, `victory-gpu`)

```rust
// crates/victory-core/src/profile.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VictoryProfile {
    pub schema_version: u32, // 1
    pub paths: ProfilePaths,
    pub console: ConsoleModel, // SeriesX (default) | SeriesS
    pub ray_tracing: RayTracingConfig,
    pub nvidia: NvidiaSuiteConfig,
    pub input: InputConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilePaths {
    pub game_exe: PathBuf,  // Read-only: <USER_GAME_DIR>\game_scarlett_master.exe
    pub cache_dir: PathBuf, // %LOCALAPPDATA%\victory\cache
    pub data_dir: PathBuf,  // %LOCALAPPDATA%\victory\data (virtual Z:\ saves)
    pub sdk_dir: PathBuf,   // %LOCALAPPDATA%\victory\sdk (Streamline + NGX + Agility)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpscalerPreference {
    /// Primary: DLSS 3.5 Ray Reconstruction (sl.dlss_d).
    /// Fallback: DLSS-SR Transformer (Preset K/J) when G-Buffer tags are absent.
    RayReconstructionAuto,
    ForceRayReconstruction,
    ForceDlssTransformer,
    Dlaa,
    NativeOff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NvidiaSuiteConfig {
    pub upscaler: UpscalerPreference, // default: RayReconstructionAuto
    pub dlss_mode: DlssQualityMode,   // default: Quality (66.7% internal scale)
    pub dlss_preset: DlssPreset,      // default: PresetK (Transformer)
    pub frame_gen_2x: bool,           // default: true (Ada OFA sl.dlss_g 2x)
    pub reflex_mode: ReflexMode,      // default: LowLatencyBoost (+ PCL markers)
    pub nis_sharpness: Option<f32>,   // 0.0..=1.0 (sl.nis)
    pub deep_dvc: Option<f32>,        // 0.0..=1.0 (sl.deepdvc)
    pub nrd_fallback: bool,           // default: true (sl.nrd when RR inactive)
    pub hdr_scrgb: bool,              // default: true on HDR displays
    pub rebar_upload_heaps: bool,     // default: true when D3D12 GPUUploadHeapSupported
}
```

- **Streamline `UpscalerState` Machine (`crates/victory-gpu/src/streamline.rs`):**
  1. `Uninitialized`: Loads signed `sl.interposer.dll` from `sdk_dir` with `USE_MANUAL_HOOKING | USE_DXGI_FACTORY_PROXY`; upgrades only the direct `ID3D12CommandQueue` and swapchain `IDXGIFactory`.
  2. `ProbingGBuffer`: On `victory_hle::modules::fidelityfx::ffx_dispatch`, inspects bound inputs (`Color`, `Depth`, `MotionVectors`, `Exposure`, `ReactiveMask`) plus G-Buffer descriptors (`DiffuseAlbedo`, `SpecularAlbedo`, `NormalRoughness`, `SpecularHitDistance`).
  3. `ActiveRayReconstruction` (`FEATURE_DLSS_RR` / `sl.dlss_d`): Engaged when G-Buffer invariants hold; evicts `FEATURE_DLSS` weights via `slFreeResources` to save `~250 MB` VRAM.
  4. `ActiveDlssTransformer` (`FEATURE_DLSS` / Preset `K`/`J`): Engaged with a `120`-frame hysteresis lock whenever a scene/pass omits required RR G-Buffer targets (e.g., Bink video, special water/UI passes), evicting `FEATURE_DLSS_RR` weights when locked to `ForceDlssTransformer`.
- **Transactional Save Contract (`crates/victory-core/src/saves.rs`):**
  - `migrate_save_dir(src: &Path, dst: &Path, game_dir: &Path, keep_backup: bool) -> Result<SaveReport>`
  - `export_save_archive(data_dir: &Path, archive_out: &Path, game_dir: &Path) -> Result<PathBuf>`
  - `import_save_archive(archive_in: &Path, data_dir: &Path, game_dir: &Path) -> Result<SaveReport>`
  - All mutations stage into `<dst>/.staging-<timestamp>`, verify every file's BLAKE3 digest before atomic directory commit, automatically create a rollback archive before overwrite/import, and update `profile.toml`.

### 2.3. COM, Unified-Memory & Multi-Queue Lifetime Invariants

1. **Streamline Resource Retention:** Every `HostTexture` passed to `slSetTag` (color, depth, MVs, HUD-less snapshot, UI alpha, and RR G-Buffer targets) is registered via `HostList::keep_texture(Arc<HostTexture>)` (`KeptResource`) so early title `Release()` calls cannot drop underlying `ID3D12Heap`/`ID3D12Resource` allocations while Streamline or Frame Generation command lists are in flight.
2. **3-Queue Retirement Watermark:** `host::retire()` and `can_bury()` track `(direct_started, up_sent, down_sent)`. Because `USE_MANUAL_HOOKING` proxies only the direct queue and swapchain, `queue2` upload/download copy lanes preserve raw D3D12 fence monotony without interposer interference.
3. **Quarantine & BVH Coherence:** Dynamic `XboxBvhBuilder` compute passes run in GPU-only mode (`DEFAULT_RAW_WRITEBACK = false`) with post-quarantine `CARD_COMPARE_WIDE` mode-0 `card.before` rehash (`maybe_cut_for_quarantine`, `partition_quarantine_batches`) so `card.is_some()` buffers never trigger stale CPU copy-back spikes or vertex corruption.

### 2.4. Security & Asset Policy Matrix (`[SEC-*]`)

| Control ID | Boundary | Enforcement Rule |
| :--- | :--- | :--- |
| **`[SEC-GLOBAL-1]`** | Asset Policy (`docs/asset-policy.md`) | Zero game binaries, shader blobs, textures, screenshots, SDK DLLs, PII paths, or >512-char encoded runs in Git; enforced by `cargo xtask policy` and `.githooks/pre-commit`. |
| **`[SEC-GLOBAL-2]`** | Immutable Game Dump (`ensure_outside_game_dir`) | New check in `victory_core::policy` canonicalizes `game_dir` and rejects any write (`cache_dir`, `data_dir`, `sdk_dir`, `profile.toml`, `bindings.ini`, save exports, logs) targeting `game_dir` or `.victory-root`. Legacy `foxhound` strings referencing `Saves/` next to `game_scarlett_master.exe` in `host/menu.rs` and `save_share.rs` are removed. |
| **`[SEC-CLI-LOADER]`** | SDK Supply Chain & VEH Confinement | `victory get-dlss` / Launcher downloader validates HTTPS TLS, exact **SHA-256** checksums, and **Authenticode signatures via `WinVerifyTrust`** before loading Streamline/NGX/Agility DLLs with explicit path flags. Alder Lake `TPAUSE` patching and VEH handlers remain strictly bounded to verified title `.text` ranges. |
| **`[SEC-HLE-FS]`** | `HostPolicy` & Virtual Drives | Passthrough imports resolve strictly from `System32`; `G:\` (`game_dir`) enforces `GENERIC_READ` only (rejecting `GENERIC_WRITE` / `CREATE_ALWAYS` / `DELETE` and `..` traversal); `T:\` maps to `cache_dir/scratch`; `Z:\` maps to `data_dir`. |
| **`[SEC-GPU-SHADER]`** | FFI & `unsafe` Hygiene | Workspace `unsafe_op_in_unsafe_fn = "deny"` across all Streamline C-ABI calls (`streamline/abi.rs`), Direct2D/DWM Launcher COM calls, and D3D12 buffer mappings, with explicit `// SAFETY:` invariants and checked bounds on `SGD5`/GFX10/FidelityFX descriptors. |

> [!WARNING]
> **Explicit `[INCERTEZA]` Register (Requires Live Empirical Verification on Target PC):**
> 1. `[INCERTEZA-1]` Exact `ffxDispatch` / FidelityFX symbol layout and G-Buffer RT slot indices (`NormalRoughness`, `Albedo`, `HitDistance`) in `game_scarlett_master.exe` must be confirmed via read-only `victory inspect --imports` and built-in `VICTORY_SHOT` descriptor inspection during Task `03`.
> 2. `[INCERTEZA-2]` Whether software-emulated `image_bvh64_intersect_ray` across all 64 RT traversal shaders fits inside `<= 28.5 ms` GPU at **DLSS Quality (`66.7%`)** on RTX 4070, or requires half-rate GI ray dispatch / **DLSS Balanced (`58.0%`)** in dense outdoor views, will be measured live in Task `05` and Task `08`.

---

## 3. Workspace Architecture & Sequential `/feature` Roadmap

### 3.1. Crate & Module Responsibility Map

| Workspace Path | Planned Additions & Modifications |
| :--- | :--- |
| `crates/victory-core/` | `policy.rs` (`ensure_outside_game_dir`, `ensure_writable_user_dir`); new `profile.rs` (`VictoryProfile` TOML load/save + env translation); new `saves.rs` (BLAKE3 transactional save migration, archive export/import, rollback); new `sdk.rs` (HTTPS manifest, SHA-256 + `WinVerifyTrust` verification, HAGS/ReBAR/Pagefile system probes). |
| `crates/victory-loader/` | `console_insn.rs` (Intel 12th-Gen Alder Lake `UMWAIT`/`TPAUSE` + `WaitOnAddress` fast-path for `monitorx`/`mwaitx` fence waits, eliminating 280k VEH traps/s). |
| `crates/victory-hle/` | New `modules/fidelityfx.rs` (`ffxDispatch` HLE bridge & Series X internal render-scale hook); `modules/gameinput.rs` (full Mouse & Keyboard `VICTORY_MNK=1` + external `bindings.ini`); `modules/xgamesave.rs` & `modules/files.rs` (hot-reloadable `Z:\` `data_dir` & strict read-only `G:\` assertion). |
| `crates/victory-gpu/` | Repair 36 compile errors in `streamline.rs`, `streamline/{abi.rs, plan.rs, fsr.rs}`, `host.rs`, `external.rs`; expand `streamline/` for `sl.dlss_d` (Ray Reconstruction + G-Buffer probe + VRAM weight eviction), `sl.dlss` (Transformer J/K), `sl.dlss_g` (2x FG + HUD-less tag), `sl.reflex`/`sl.pcl`, `sl.nis`, `sl.deepdvc`, `sl.nrd`, and HDR10/scRGB swapchain; implement full `queue/behind.rs` (`ThinSubmitLane`); port NVIDIA bindless `descriptor/host.rs` slot pool & in-place sync, `VICTORY_TEXTURE_POOL`, `VICTORY_WC_NO_BACK`, `VICTORY_SOFT_VIEWS`, and ReBAR `VICTORY_WINDOW_UPLOAD`; sync `host/menu.rs` (F1) & `host/panel.rs` (F3) with `VictoryProfile`. |
| `crates/victory-shader/` | `bvh.rs`, `emit/lower.rs`, `emit/bitcode/opt.rs`: hoist loop-invariant 64 KiB page-directory lookups in `Lower::memory` for `image_bvh*` loops, fuse Ada SM 8.9 slab-test `min`/`max` DXIL sequences, and promote `VICTORY_SHADER_OPT=127` (`WIDE` 128-bit buffer loads) after live water/RT visual check. |
| `apps/victory/` | New `launcher/` module (`Win32` + `Direct2D 1.1` + `DirectWrite` + `Win11 DWM Dark Mica` + `IFileOpenDialog` zero-dependency modern GUI, <15 MB RAM, detaching completely on launch); `play.rs` & `sdk_cmd.rs` (`victory launcher`, `victory play`, `victory get-dlss`, `victory saves`). Default invocation with no args opens the GUI Launcher. |
| `tests/` | New integration test suites `phase6_profile_and_policy.rs`, `phase7_thin_submit_and_wait.rs`, `phase8_nvidia_streamline_and_ffx.rs`, `phase9_saves_and_launcher.rs` executed via `cargo test --workspace --locked`. |

### 3.2. Sequential `/feature` Execution Backlog

Each task below corresponds to one atomic `/feature` cycle (`Plan -> Security -> Code -> Clippy/Tests/Policy -> Docs -> Local Commit`):

1. **`01-fix-phase-a-and-immutable-profile`**
   - **Scope:** Resolve all 36 compilation errors in `victory-gpu` (`streamline*`, `host.rs`, `list.rs`, `external.rs`); implement `ensure_outside_game_dir` and `VictoryProfile` (`%LOCALAPPDATA%\victory\profile.toml`) in `victory-core`; sanitize `host/menu.rs` and `save_share.rs` to forbid any `game_dir` or repo writes.
   - **Verification:** `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --locked`, and `cargo xtask policy` pass with 0 errors/warnings; unit tests verify rejection of any write inside `game_dir` or `.victory-root`.

2. **`02-cpu-thin-submit-heap-and-alderlake-wait`**
   - **Scope:** Implement `crates/victory-gpu/src/queue/behind.rs` (`ThinSubmitLane`, `VICTORY_THIN=1`), NVIDIA bindless descriptor-heap slot pool & in-place sync (`descriptor/host.rs`), `VICTORY_TEXTURE_POOL=1`, `VICTORY_WC_NO_BACK=1`, `VICTORY_SOFT_VIEWS=copies`, and Intel Alder Lake `TPAUSE`/`WaitOnAddress` `monitorx`/`mwaitx` acceleration in `victory-loader::console_insn`.
   - **Verification:** Multi-queue WARP/RTX 4070 fence & descriptor unit/integration tests pass; live CPU `submit thread` drops from `68-96 ms` to **`<= 22.0 ms`** and emulated `mwaitx` exception storm drops by **>95%**.

3. **`03-hle-fidelityfx-and-gbuffer-capture`**
   - **Scope:** Run read-only PE import/export inspection on `game_scarlett_master.exe` (writing nothing to `game_dir`); implement `victory_hle::modules::fidelityfx` (`ffxDispatch` interception & Series X internal render-scale control for DLSS modes) plus G-Buffer (`NormalRoughness`, `Diffuse/Specular Albedo`, `HitDistance`) & HUD-less color capture in `victory-gpu` with `KeptResource` retention.
   - **Verification:** Integration tests with synthetic `ffxDispatch` payloads + live Series X run confirming internal resolution scaling (`1706x960 -> 2560x1440` in Quality) and valid resource tags with 0 COM leaks.

4. **`04-nvidia-streamline-ada-full-suite`**
   - **Scope:** Implement `victory-core::sdk` (`WinVerifyTrust` + SHA-256 auto-fetcher into `%LOCALAPPDATA%\victory\sdk`) and wire the complete NVIDIA Ada suite in `crates/victory-gpu/src/streamline/`: **DLSS 3.5 Ray Reconstruction (`sl.dlss_d`)** with `Auto` hysteresis fallback + `slFreeResources` VRAM weight eviction to **DLSS-SR Transformer (`sl.dlss` Preset K/J) & DLAA**, **DLSS 3 Frame Generation 2x (`sl.dlss_g`)**, **NVIDIA Reflex Low Latency + Boost + PCL (`sl.reflex`, `sl.pcl`)**, **NIS (`sl.nis`)**, **DeepDVC (`sl.deepdvc`)**, **NRD (`sl.nrd`)**, and **HDR10/scRGB swapchain**.
   - **Verification:** ABI layout assertions, signature-rejection security tests, fallback state-machine unit tests, and live RTX 4070 verification of active DLSS-RR/SR + Reflex + FG 2x in F3 telemetry panel.

5. **`05-raytracing-wave32-bvh-and-rebar-30fps`**
   - **Scope:** Enable **D3D12 GPU Upload Heaps (`VICTORY_WINDOW_UPLOAD=1`, `512 MB` ReBAR)** alongside `1,280 MB` `card_buffers` within the `10.2 GB` VRAM cap; hoist invariant 64 KiB page-directory lookups in `victory-shader` `Lower::memory` for `image_bvh*` loops, optimize DXIL `bvh64` slab/triangle math for Ada SM 8.9, validate `VICTORY_SHADER_OPT=127` (`WIDE`), and confirm Phase 5 Round 9 quarantine rehash live.
   - **Verification:** All 311 bit-exact hardware BVH tests + 52/52 builder + 64/64 traversal `dxil.dll` validations pass; live Series X prologue & interior scenes render full indirect bounce light & soft RT shadows at **`>= 30 FPS` native (`<= 33.3 ms`, FG off)** with 0 stretched vertices and 0 black shadow areas.

6. **`06-transactional-saves-and-mnk-input`**
   - **Scope:** Implement `victory-core::saves` (transactional BLAKE3 save folder relocation/migration, backup retention, `.zip` export/import strictly outside `game_dir`/repo) wired to `victory-hle::{xgamesave, files}` (`Z:\`), plus complete Mouse & Keyboard input (`VICTORY_MNK=1`, `%LOCALAPPDATA%\victory\bindings.ini`).
   - **Verification:** Fault-injection save migration tests (power-loss/mismatch rollback, `InsideGameDir` & `InsideRepo` rejection) and MNK input binding unit tests pass.

7. **`07-modern-direct2d-desktop-launcher`**
   - **Scope:** Implement `apps/victory/src/launcher/` using native `windows` 0.62 (`Win32` + `Direct2D 1.1` + `DirectWrite` + Windows 11 `DWM` Dark Mica rounded window, 0 new third-party crates): executable/dump selector with read-only shield indicator, System & Hardware Readiness cards (RTX 4070 12 GB, HAGS, ReBAR, NVMe Pagefile, 1-click signed NVIDIA SDK installer), Series X + Ray Tracing + full NVIDIA suite settings cards, MNK keybinding editor, Save folder relocation/migration/backup manager, Shader Preload runner, and zero-RAM-overhead detach into `victory play` (synchronized 1:1 with in-game F1 Menu & F3 Stats Panel).
   - **Verification:** UI state/controller tests + cold-start memory/latency check (`< 15 MB` RAM, `0 MB` retained after game launch) + `cargo clippy` and `cargo xtask policy` green.

8. **`08-live-60fps-certification-and-defaults`**
   - **Scope:** Execute 30+ minute end-to-end certification session on `i7-12700KF + RTX 4070 12 GB + 32 GB RAM + 1 TB NVMe` against `game_scarlett_master.exe`; verify directory hash/timestamp immutability of `game_dir`, lock optimal Series X + Full RT + DLSS-RR Quality + FG 2x + Reflex Boost defaults in `VictoryProfile`, and finalize documentation (`README.md`, `description.md`, `plans/documentacao/`).
   - **Verification:** **>= 30 FPS native rendered** (FG off) and **60 FPS displayed** (DLSS FG 2x on) with Full Ray Tracing, **VRAM < 10.2 GB**, **RAM < 28 GB**, **0 `DXGI_ERROR_DEVICE_REMOVED`**, and **0 bytes modified** in `<USER_GAME_DIR>`.
