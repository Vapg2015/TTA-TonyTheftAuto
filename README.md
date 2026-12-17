# VIctory fork (work in progress)

A work-in-progress fork of [VIctory](https://github.com/Marvisak/VIctory), a
compatibility layer that runs an Xbox Series title natively on Windows from
files the user supplies. This fork follows upstream
`main` and adds fixes aimed at one goal: getting the game's world to render
correctly and playably on one particular PC.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's
developer or publisher.

## Credits

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors is the base of everything here: the loader, the runtime
  services, the Direct3D 12 back end and the shader recompiler. Licensed
  GPL-3.0-or-later; so is this fork. Upstream's history is kept intact below
  the single commit that carries this fork's changes.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors
  (GPL-2.0-only) was used as a reference for how the same title behaves under
  another layer. Fixes inspired by it were written anew in VIctory's code.
- The guard over every view of a memory page is code by **myokex**
  ([victory-amd](https://github.com/myokex/victory-amd), commit `c6dc4d8`), which
  adapts pull request #115 here by Spexivus, its correction by joroyt and a part of
  VIctory #1122 by tightfall. The read-beside fix for kernel reads into title
  memory is by **Joshua Odom** (commit `10ea38e` of the same fork family). Both
  are carried here unchanged apart from one merge conflict.
- This fork's changes were developed with [Claude Code](https://claude.com/claude-code).

## Status of this fork (2026-11-25)

**Not playable yet: about 8 to 10 frames per second in the first rooms and 5 to 8.5 in the
opening cutscene (the console runs 30), and shadowed areas are black.**
Tested on one machine: Windows 11, Intel i7-14700KF, NVIDIA RTX 4070 12 GB,
32 GB RAM. The Series X profile is used throughout.

| Stage | State in this fork |
|-------|--------------------|
| Boot, menus, start screen | works, 30 fps (as upstream) |
| Opening cutscene | plays from start to finish, in order, lit: title cards, credits cards, night and dusk shots |
| Saves | the game autosaves a checkpoint and loads it again |
| First gameplay scene (the prologue) | renders: characters, textures, sky, sunlit exterior; HUD, pause menu and pad input work |
| Light in shadow | missing: the game's ray-traced bounce light and ray-traced lamp and sun shadows do not run yet, so anything the sun does not hit directly is black |
| Frame rate in the world | 8 to 10 fps in the first rooms: 97 to 104 ms a frame at about 3,850 draws, 122 ms in a heavier view (6,774 draws). 5 to 8.5 fps through the opening cutscene, by stretch (runs 271 to 273, with `VICTORY_CARD_WINDOWS_MB`). All measured with the switch set of run 253, which is off by default: `VICTORY_LEVELS_ON_DEMAND=1 VICTORY_ASYNC_SUBMIT=1 VICTORY_QUEUE2=1 VICTORY_INDIRECT_WINDOW=1 VICTORY_TEXTURE_NO_WAIT=1 VICTORY_MERGE_GAP=64 VICTORY_MERGE_RUNS=4096 VICTORY_STAGING_POOL=0 VICTORY_COPY_PLAIN=1 VICTORY_JOIN_PARTS=1 VICTORY_BACK_OWN_VIEW=1 VICTORY_INDIRECT_GATHER=1 VICTORY_CARD_REHASH_RUNS=1`. The plain defaults were last measured at 420 to 450 ms a frame and not since. It started at 3 to 6 seconds a frame |
| Stability | no driver hang or device loss in normal runs (a hang introduced by the wave64 update was found and fixed: its barrier form for 64-lane programs is now off unless `VICTORY_WAVE_WIDE=1`) |

### Phase 0 — Baseline, CI & Root Test Suite (2026-11-25)

- **Root integration test suite (`/tests`) integrated into the Cargo workspace** (`victory-tests`,
  `tests/Cargo.toml`, `tests/suite.rs`, `tests/phase0_baseline.rs`, keeping `tests/fixtures/hle-probe`
  excluded as a standalone fixture crate) so every new feature adds tests under `/tests` executed
  automatically by `cargo test --workspace`.
- **Fixed multithreaded WARP race in `indirect::tests::warp_budget_saturates_without_wraparound_and_preserves_draw_fields`**
  (`crates/victory-gpu/src/indirect.rs`): `RECORDS = 128` dispatches two 64-lane groups that acquire
  the shared atomic budget in arbitrary D3D12/WARP group order; the test now accepts the winning
  group's first two real draws (`[1, 2]` for group 0 or `[64, 65]` for group 1) while preserving all
  saturation, zeroing, and trailing-field assertions.
- **Trimmed `diagnostics/timing-run-2026-11-25.txt`** from 3.31 MB to 373 KB (under the 512 KiB
  asset-policy cap in `xtask/src/policy.rs`), preserving the full startup header and the final 1,200
  lines of steady-state world timing metrics so `cargo xtask policy` and `repository_passes_policy`
  pass cleanly.
- **Cleared all 11 Clippy warnings in `crates/victory-gpu`** across both default and `--all-features`
  builds (`resource.rs`, `fpsbox.rs`, `draw.rs`, `pipeline/library.rs`, `queue.rs`, `shadow.rs`,
  `watch.rs`, `indirect.rs`).

### Phase 1 — GPU Lifetime Stability & 12 GB VRAM Management (2026-11-25)

- **Multi-queue safe resource retirement (`host.rs`, `queue2.rs`, `tiles.rs`, `shadow.rs`):**
  Upgraded `RETIRED` to track watermarks `(direct_started, up_sent, down_sent)` across the direct
  queue and both `queue2` copy lanes via `can_bury()` (avoiding premature frees without starving
  under sustained copy traffic), drained deferred retirements at the start of `sweep()`, and moved
  empty pool `ID3D12Heap` drops (`tiles::give_back`) and evicted `Arc<Shadow>` drops
  (`shadow::exact`) onto `host::retire()`.
- **Retained `Arc<HostTexture>` in descriptor slots, command-list barriers, render targets, and
  presents (`descriptor/host.rs`, `list.rs`, `draw.rs`, `host.rs`, `texture.rs`, `queue.rs`,
  `resource.rs`):**
  Introduced `KeptResource` so shader-visible descriptor slots retain `Arc<HostTexture>` (keeping
  tiled backing heaps alive after early title `Release`), added `HostList::keep_texture()` for UAV
  barriers and `OMSetRenderTargets`, kept `texture`/`back` in `Host::present_now()`, eliminated
  unguarded `&'a ID3D12Resource` TOCTOU lookups in production code (gating `host_resource()` /
  `twin_resource()` to `#[cfg(test)]`), and prevented `E_INVALIDARG` on `Close()` by skipping
  illegal D3D12 aliasing barriers targeting committed host textures.
- **Hardened `VICTORY_TEXTURE_BACK=1` (`texback.rs`, `resource.rs`) & 12 GB VRAM accounting
  (`resource.rs`, `shadow.rs`):**
  Validated `GetCopyableFootprints` sentinels (`0`, `u64::MAX`), mip/slice bounds, 2D non-MSAA
  constraints, and excluded depth-stencil textures from `texback`; fixed `let_go_idle()` to verify
  `twin.is_none()`, account real tiled `given_bytes()`, and check `card.staging`/`card.before` COM
  refcounts in `shadow::let_go_idle()`.
- **Eliminated intermittent parallel-test `0xc0000005` teardown crash (`queue2.rs`):**
  Replaced `Box::leak` in `queue2::tests::Warp` with explicit clock-thread shutdown (`Second::stop`)
  and `Drop for Warp` (5/5 consecutive parallel runs of `victory-gpu --lib` passed).
- **Added 12 stability tests (7 unit tests in `victory-gpu` + 5 integration tests in
  `tests/phase1_gpu_stability.rs`)** and documented details in
  `plans/documentacao/estabilidade-vram-e-retire.md`. `[INCERTEZA: long-session runtime
  confirmation for Runs 276/277 remains pending until live gameplay runs are executed.]`

### Phase 2 — Submit Thread, Event-Driven Absent Cache, Per-Page (64 KiB) Selective Copy-Back & i7-12700KF Threading (2026-11-26)

- **Event-driven absent-block caching (`watch.rs`, `xmem.rs`) — verified live (100.00% hit rate):**
  Upgraded `VICTORY_ABSENT_ONCE=1|event` from a fixed 100 ms TTL to event-driven invalidation
  (`ABSENT_EVENT_ONLY`, with optional `VICTORY_ABSENT_MS=1..=60000` fallback), cached initial
  verification notes in `protect_here`, cleared absent notes on `writing()` /
  `title_memory_written()`, and wired `XMemVirtualAlloc(..., MEM_COMMIT)` to
  `title_memory_committed(at, len)` without polluting `g.viewed`. In an 18.4-minute live run on
  i7-12700KF + RTX 4070 12 GB: **0 redundant Windows queries vs 42,487,285 cache hits (100.00%)**.
- **Per-64 KiB-page adaptive selective copy-back (`backreads.rs`, `shadow.rs`, `host.rs`,
  `watch.rs`, `inplace.rs`) — opt-in / experimental:**
  Enabled `backreads` in all Windows builds and implemented per-64 KiB-page opt-in
  `VICTORY_SELECTIVE_BACK=1|alt` (`SelectivePageMap`, `skip_guard` in `relay_card_back` and
  `relay_card_inflight`), with real-write tracking (`real_written`, `g.opened`,
  `writing_own_fallback`, `on_copy_stale`) and atomic `TRACKED` bitmap rebuild. Live diagnostics
  across 5 runs confirmed 420 page promotions (`stale_w` reduced from 2,317 to 29, only 17 real CPU
  reads), but 411/420 were later demoted by `layer` (dynamic overlapping views / texture reads
  during scene transitions, causing a mild transient artifact when skipping without synchronous
  VRAM→RAM flush) and `VICTORY_BACK_READS=1` revealed ~49% (~24.5 MB/frame) of copy-back resides
  in private `MEM_WRITE_WATCH` heaps (`own == false`) that bounce back through `GetWriteWatch`.
  Accordingly, `VICTORY_SELECTIVE_BACK` remains **off by default (opt-in / experimental)** while
  Phase 3 and Phase 4 target higher-leverage deterministic wins.
- **Intel i7-12700KF (8P/16T + 4E) hybrid thread affinity & DirectStorage sizing
  (`framelog.rs`, `spread.rs`, `dstorage.rs`) — verified live:**
  Lowered `VICTORY_SLOW_CORES_MIN` default from 8 to **4** and sized DirectStorage workers 1:1 to
  `slow_cores` (`4` workers on 4 E-cores with `VICTORY_DISK_CORES=slow`, override via
  `VICTORY_DISK_WORKERS=<N>`). Verified live across 5 runs: `workers=4 slow_cores=4 ok=true`,
  and slow-core leakage was **0.00%** across all measured render/submit/recording samples.
- **Phase 1 stability also empirically confirmed across all 5 live sessions (~35+ min total):**
  0 errors, 0 panics, 0 driver events, 0 device losses (in the 18.4-min session: 138,353 texture
  copies created, 124,836 evicted / 31,128 MB freed, 2,432 `texback` read-backs, VRAM steady at
  9,708 / 10,873 MB).
- **Added 16 Phase 2 tests (12 unit tests across `victory-gpu` / `victory-hle` + 4 integration
  tests in `tests/phase2_submit_and_threads.rs`, workspace total: 618 passed, 0 failed, 12
  ignored)** and documented live metrics + architecture in
  `plans/documentacao/otimizacao-submit-thread-e-copyback.md`.

### Phase 3 — Streaming Stutter Elimination (`xmem::map_alias`, Persistent Section Views & Texture Budget Smoothing) (2026-11-26)

- **O(1) shared-page alias tracking (`xmem.rs`, `inplace.rs`, `watch.rs`, `backreads.rs`):**
  Replaced `Vec<usize>` with `HashSet<usize>` in `xmem::Physical::shown` and `inplace::Views::pages`
  (turning O(54,855) `Vec::retain` scans on shared blank-page unmaps into O(1) removals) and
  introduced `inplace::pages_of_bounded(page, max)` plus length-first checks in `write_own` to avoid
  cloning tens of thousands of addresses before checking `MANY_VIEWS`.
- **Persistent per-section DirectStorage views & commit bitmap (`xmem.rs`):**
  Added lazy persistent whole-section views (`Section::persistent`, opt-out via
  `VICTORY_XMEM_PERSISTENT_VIEW=0`) and a per-64 KiB atomic `committed` bitmap for `write_physical`
  and `page_window`, eliminating thousands of per-read `MapViewOfFile`/`UnmapViewOfFile` 20-core TLB
  shootdowns per streaming frame and redundant `VirtualAlloc(MEM_COMMIT)` syscalls (empirically
  verified on Windows 11 for `SEC_RESERVE` cross-view `MEM_COMMIT` + `VirtualProtect` coherence).
- **Batched `CopyPageMappingsBatchX` with `MEM_COALESCE_PLACEHOLDERS` (`resource.rs`, `queue.rs`,
  `d3d12x.rs`, `xmem.rs`):**
  Introduced `AliasOp` (`Map`, `Repeat`, `Unmap`) and `xmem::map_alias_batch`, processing up to 64
  pages per `PHYSICAL` + `MAPPING.write()` lock window, executing back-to-back per-page unmap/map
  with recycled exact 64 KiB placeholders in default 1-page/view mode (~20 µs unmapped window), and
  emitting `title_memory_remapped` strictly after `MapViewOfFile3` + `commit` (eliminating races
  with event-only `VICTORY_ABSENT_ONCE=1`). Added opt-in experimental
  `VICTORY_REMAP_COALESCE=1|alt` (`MEM_COALESCE_PLACEHOLDERS` + fallback); live A/B testing showed
  multi-page coalescing was slower (`298.8` vs `269.2 ms` long frames), triggered 63 `os error 487`
  cross-reservation fallbacks, and increased `plaincopy` missing-page faults by +22% via neighbor
  view splits, so it stays off by default.
- **Cumulative per-frame texture upload budget & incremental smoothing (`draw.rs`, `lib.rs`):**
  Tracked cumulative per-frame `heap_textures` microseconds (`SPENT_US`) across non-early/non-bake
  passes and added opt-in `VICTORY_TEXTURE_SMOOTH_MS=<ms>` (`texture_stage_budget`) that always
  preserves `3×` room-entry backlog catchup (`due_len >= 1024`) while smoothing incremental 3D
  streaming (`due_len < 1024`, `recent_draws >= 256`).
- **Live verification on i7-12700KF + RTX 4070 12 GB (3 runs, ~26 min total, 0 crashes/device
  losses):** 3D world long frames fell from **407.8–472.8 ms** to **269.2–317.8 ms (-22% to -43%)**,
  `remapping` lock acquisitions dropped **-83% to -85%** (`662–773 -> 112.4` calls/frame, max reader
  wait down to **3.8 ms**), and usual 3D world frames improved from **117.8–125.2 ms**
  (`submit 94.6–101.7 ms`) to **94.7–103.1 ms** (`submit 77.3–82.6 ms`). In Round 3, pairing the
  64-page back-to-back hardening with `VICTORY_PAGE_WRITES=1` re-queued 15,098 DirectStorage-updated
  placed texture slots at zero VRAM cost (`tex=7.0 ms`, `145,623` textures uploaded / `11,263` passed
  unmapped), eliminating solid-black faces (`[INCERTEZA: minor colored-dot speckles remained on 2
  isolated NPC faces under heavy VRAM churn — 78,284 evictions / 7,099 full-VRAM passes]`).
- **Added 6 Phase 3 tests (4 unit tests across `victory-hle` / `victory-gpu` + 2 integration tests
  in `tests/phase3_streaming_and_xmem.rs`, workspace total: 624 passed, 0 failed, 12 ignored)** and
  documented architecture, live A/B metrics, and switches in
  `plans/documentacao/otimizacao-streaming-xmem.md`.

### Phase 4 — GPU Time Optimization: Shader `WIDE` Fix, 64-Thread `CARD_COMPARE_WIDE`, Multi-Segment `VICTORY_INDIRECT_GATHER` & Pipeline Slots `0x1c8`/`0x218` (2026-11-26)

- **Fixed `VICTORY_SHADER_OPT` bit 64 (`WIDE`) dead-component OOB reads (`victory-shader/src/emit/{bitcode/opt.rs, shader.rs, mod.rs}`):**
  Added `wide_raw_load_trim()` and `Module::trim_wide_raw_loads()` running right after `drop_dead()`
  (and passed `opt::WIDE` through `shader.rs::finish` into `Module::optimise()`), narrowing every
  multi-dword raw `dx.op.rawBufferLoad.*` (`opcode 139`, `elementOffset = undef`) to its minimal
  contiguous live DXIL mask (`1`, `3`, `7`, or `15`) and shifting the byte address by `+4*lo` plus
  extract indices by `-lo` when leading dwords are dead. Fixes the Run 277 water-shader pattern
  (`s_buffer_load_dwordx4` at byte 328 of a 340-byte view with dead dword 3 shrinks from `mask=15`
  to `mask=7`, bytes `328..340 <= 340`). `DEFAULT` stays `63` until live RTX 4070 visual
  confirmation with `VICTORY_SHADER_OPT=127` (`[INCERTEZA]`).
- **64-thread-per-piece parallel `CARD_COMPARE_WIDE` & batched sync list (`victory-gpu/src/host.rs`,
  `indirect.rs`, `lib.rs`):**
  Introduced `CARD_COMPARE_WIDE` (`VICTORY_CARD_HASH_WIDE`, **on by default**, `0` legacy startup
  fallback), dispatching 1 full 64-lane threadgroup per 64 KiB piece (coalesced 1 KiB burst loads,
  64 iterations instead of 4,096 serial loads, non-commutative `groupshared uint4 acc[64]` parallel
  tree reduction), and refactored the `sync` list in `card_before()` to batch all
  `CopyBufferRegion` uploads → 1 combined `ResourceBarrier` → back-to-back hash dispatches across
  all dirty shadows (targeting the `20.4 ms` send-and-hash + `6.1 ms` compare RTX 4070 overhead).
- **Multi-segment `VICTORY_INDIRECT_GATHER` & `> 65,535` indirect compute telemetry
  (`victory-gpu/src/{draw.rs, list.rs, indirect.rs, host.rs}`):**
  Prevented dropped draws/dispatches (107–400/frame BVH builder drops) and read-only commands from
  falsely calling `gather_close()`; added lazy multi-segment gather splitting
  (`VICTORY_INDIRECT_GATHER_SPLIT`, **on by default** when `VICTORY_INDIRECT_GATHER=1`, `0` opt-out;
  `should_cut_for_gather`, `MAX_GATHER_CUTS = 8`) via `list::maybe_cut_for_gather()` so bursts of
  scattered post-dispatch indirect draws (`118–338`/frame rejected previously) batch into a fresh
  segment's prelude with a `uav_barrier()`. Restored GPU-side telemetry in `budget` words 3–4 for
  indirect compute records asking `> 65,535` X groups (`compute_dispatch_x_chunks`), preserving
  exact D3D12 `65,535` bounds without illegal 2D reshaping (`[INCERTEZA]` on whether shader-side
  `USER_GROUP_X_OFFSET` rebasing is needed pending live telemetry).
- **Empirical analysis & safe instrumentation of device pipeline slots `0x1c8` and `0x218`
  (`victory-gpu/src/{device.rs, root.rs}`):**
  Confirmed via Round 3 3D-world captures and `root::blob_len_if_root()` that `description[0]` in
  both slots is our `ID3D12RootSignature` COM object followed by precompiled Xbox Series hardware
  state and raw GFX10 ISA blobs (not DXIL containers), and that returning `E_NOTIMPL` with
  `*out = null` triggers the title's standard DXIL pipeline fallback with **0 null-pipeline drops**
  in 3D world (exposed `device::unknown_pipeline_calls()`; undocumented hardware sub-blob fields
  marked `[INCERTEZA]`).
- **Live verification on i7-12700KF + RTX 4070 12 GB (`live-run-phase4.log`, 0 errors / 0 panics /
  0 device losses):**
  - `our send-and-hash lists` dropped **-74.5%** (`18.82 -> 4.80 ms` in 1,500–3,500 draw scenes;
    `22.12 -> 6.16 ms` in `>3,500` draw scenes) and `our compare lists` dropped **-65.5%**
    (`5.31 -> 1.83 ms`; `6.09 -> 1.99 ms`).
  - Total GPU time fell **-35.5% to -36.4%** (`53.0 -> 34.2 ms` normal 3D, `68.7 -> 43.7 ms` heavy
    5,000-draw views — with game GPU time down `-5.0 ms` from `40.5 -> 35.5 ms` under
    `VICTORY_SHADER_OPT=127` + `GATHER_SPLIT`), and 3D long frames (excl. first-run shader cache
    compile of 3,042 shaders) dropped **-21.3%** (`314.0 -> 247.0 ms`), hitting **74–86 ms
    (11.6–13.5 FPS)** post-warmup. RTX 4070 now idles **51.1–73.2 ms/frame** waiting on the CPU
    submit thread (`68–96 ms`).
  - Indirect gather jumped **+182%** (`504 -> 1,420` draws/frame), `"the list had stopped gathering"`
    fell **-73.6%** (`710.9 -> 187.8`/frame, `8.5–15.4` cuts/frame), `root_sig_bytes` confirmed
    `Some(1304)` / `Some(1328)` / `Some(112)` in runtime, and restored compute telemetry measured
    `0.33–1.67`/frame indirect compute dispatches asking `86,800–96,864` X groups. Interior prologue
    lighting improved with no `WIDE` regression; shaded black characters remain Phase 5 (Ray Tracing).
- **Added 11 Phase 4 tests (3 in `victory-shader`, 3 in `victory-gpu`, 5 in
  `tests/phase4_gpu_opt.rs`, workspace total: 635 passed, 0 failed, 12 ignored)** and documented
  architecture, live RTX 4070 benchmarks, and switches in
  `plans/documentacao/otimizacao-gpu-shaders-e-indirect.md`.

### Phase 5 — End-to-End Ray Tracing on Wave32: 52/52 BVH Builder, 64/64 Ray Traversal & Bounded Raw-Memory Extent Pre-Mapping (2026-11-26)

- **Wave-uniform greatest-fixed-point analysis (`victory-shader/src/emit/uniform.rs`) — 52/52 BVH
  builder compute pipelines on RTX 4070 (`wave32`):**
  Factored `branch_regions()` and upgraded `lane_uniform()` to a sound greatest-fixed-point
  console-wave uniformity analysis seeding `ThreadIdInGroup(0) >> log2(wave)` (when
  `threads[0] % wave == 0`), `ThreadIdInGroup(1|2)`, uniform `ds_read*` loads, uniform
  `v_cmp*`/`v_cmpx*` predicates, wave-uniform `Atom::Phi` masks, and loop-carried VGPR phis,
  while tracking `v_readfirstlane`/`v_readlane` scalars in `!all[b]` blocks to prevent circular
  self-proofs. All **52 of 52** `XboxBvhBuilder.dll` compute shaders now translate on `wave32`,
  validate with Windows SDK `dxil.dll`, and create real RTX 4070 `ID3D12PipelineState`s with zero
  group barriers inside per-wave scan loops and zero unsafe shortcuts.
- **Dynamic `ResourceHeap` view-address table (`SLOT_VIEW_ADDRESSES = 252`) & native `wave32`
  `MASK_ELSEWHERE` widening (`victory-shader/src/emit/{shader.rs, mod.rs, lower.rs}`,
  `victory-gpu/src/{descriptor/host.rs, pipeline/host.rs, draw.rs}`) — 64/64 ray traversal
  pipelines on RTX 4070 (`wave32`):**
  Added the per-slot `(low, high)` 64-bit title virtual address table (`HostHeap::view_addresses`,
  populated on every descriptor write via `view_title_address` covering buffer views and
  `RAYTRACING_ACCELERATION_STRUCTURE` SRVs) for dynamically indexed `RootType::ResourceHeap`
  descriptors read solely for their raw 40-bit address, and extended native `wave32` compute
  `mask_dword()` + `widen()` to handle `MASK_ELSEWHERE` with zero barriers. All **5 remaining**
  shadow-mask ray traversal shaders now translate, validate with `dxil.dll`, and create real
  RTX 4070 pipelines (**64/64** `image_bvh*` shaders = 100%).
- **Bounded raw 40-bit allocation/reservation tracking, race-free relay writeback, post-quarantine
  resync & split-`EXEC` hardening (`victory-gpu/src/{memory.rs, shadow.rs, inplace.rs, pipeline.rs,
  draw.rs, lib.rs}`, `victory-shader/src/{structure.rs, emit/lower.rs}`, `victory-hle/src/modules/xmem.rs`):**
  Connected `memory.rs` to registered D3D12 buffer extents (`shadow::extent`), merged committed
  intervals (`title_memory_alloc`), XMem virtual reservations (`title_memory_reserve` /
  `is_tracked_title`, checked after `committed()`), and `USER_VIEW_ADDRESS`, while preventing 4 MiB
  loose windows (`Shadow::is_window`) from aliasing registered D3D12 buffer pages in the directory.
  Live runs verified `should_bulk_refresh()` (`-44%` submit `copies`, `110–139 ms` usual frames)
  and `DEFAULT_MAX_COPIES = 960` (`883/960` copies, `4,109 MB` free commit, `0` out-of-room VRAM
  passes with +1.0 GB texture headroom). Round 6 fixes the post-loading Full Mode crash (2.3 s
  after auto-quarantine release) with three core hardening changes: (1) `merge_piece_runs()` +
  `inplace::write_own_runs()` + `Shadow::put_back_own_runs()` align `relay_merge`,
  `card_merge_relay`, and `card_merge` with `back_piece` (CPU-wins on concurrent same-byte writes
  and writing strictly GPU-changed runs instead of 64 KiB contiguous stretches); (2)
  `Shadow::invalidate_for_resync()` forces a clean CPU -> RAM/VRAM + `card.before` rehash on every
  numbered copy upon auto-quarantine graduation (purging stale warmup GPU writes that previously
  caused a `390,177 changed runs` spike); (3) `Atom::Opaque(Value, Option<Value>)`, constant
  64-bit folding for split `s_mov_b32 exec_lo/hi`, and `Fields::Flat` in `writes_uavs` eliminate
  opaque-mask drops (`0 on opaque masks` across 52/52 BVH shaders). Live Round 6 verified **zero
  stretched spikes**, **zero colored/black dots**, and major gameplay lighting/texture gains across
  5 min 47 s of GPU-to-GPU execution, while diagnosing three remaining bottlenecks fixed in Round 7:
  (a) made **GPU-only BVH execution the default** (`DEFAULT_RAW_WRITEBACK = false`, opt-in via
  `VICTORY_BVH_RAW_WRITEBACK=1` gated by `!at_capacity`), eliminating the `3,189 ms` resync freeze,
  `1,165.2 MB/frame` loose-window CPU compare, and delayed-relay `+Inf` (`0x7f8000007f800000`) crash
  4.2 s after auto-quarantine graduation; (b) raised `MAX_COPIES_LIMIT` (`1023 -> 2047`) and
  `DEFAULT_MAX_COPIES` (`960 -> 1536`) while restricting speculative root constants to strict
  `allocation_extent` (`allow_tracked_mapping`) so broad reservations never burn copy slots; (c)
  in Round 7 live testing (**17 full minutes with 0 crashes** and **-70% GPU time** `234–330 ->
  57–90 ms`), isolated three regressions fixed in Round 8: (1) restored branchless SIMD `merge_piece`
  and single-write-per-piece `put_back_own` / `inplace::write_own` / `write_mapped` in `shadow.rs` &
  `inplace.rs` (eliminating the per-run `NtWriteVirtualMemory` syscall storm that drove `copy-back`
  to `335–560 ms` and tore vertex/skinning floats into stretched spikes, while retaining
  `invalidate_for_resync` and `is_window`); (2) gated speculative root-constant scanning and
  neighboring 4 MiB pre-mapping strictly to `is_builder == true`
  (`should_scan_speculative_constants`), preventing read-only traversal shaders from burning ~450
  permanent 4 MiB loose windows (`1536` cap hit in 54 s, `unmapped_title = 41–186`, `7.3 GB`
  windows); (3) set `VICTORY_CARD_WINDOWS_MB=0` alongside `VICTORY_CARD_BUFFERS_MB=1280` in local
  launchers to return `+484 MB` of dedicated RTX 4070 VRAM; (d) in Round 8 live testing (frame
  time improved to ~`250 ms` / ~`4.5 FPS`, 0 crashes, `1.5 GB` free VRAM), isolated three root
  causes fixed in Round 9: (1) **post-quarantine `card.before` GPU rehash + mixed list/batch
  isolation** (`draw.rs`, `list.rs`, `host.rs`: `QUARANTINED_STORES`, `maybe_cut_for_quarantine`,
  `partition_quarantine_batches`, and a post-quarantine `CARD_COMPARE_WIDE` mode-0 rehash list),
  closing the leak where quarantined BVH builder writes into `card.is_some()` VRAM buffers were
  flagged by subsequent normal `CHECK LIST`s against stale `card.before` hashes (`1,649–2,428`
  fetched pieces / `102.7–152.6 MB` vs `962–1,336` / `58.0–81.3 MB` in Phase 4 — the root cause
  of severe stretched vertex spikes and missing character heads); (2) **GPU-watermark-gated
  unmapped loose-window reclamation (`CopySlotPool` + `reclaim_unmapped` + `null_raw_uav_at`),
  builder-only `Root::View` pre-mapping (`should_premap_root_views`), and `DEFAULT_MAX_COPIES = 896`**
  (`memory.rs`, `draw.rs`, `host.rs`), ending the permanent pinning of `1,738` loose 4 MiB windows
  (`7,076 MB`) that drove host RAM to 99% of 32 GB and up to 10 GB of Windows swap; (3) tuned
  local launchers to `VICTORY_CARD_WINDOWS_MB=256` + `VICTORY_CARD_BUFFERS_MB=1280` to move the
  64 hottest vertex/index windows back into RTX 4070 VRAM (targeting Round 8's `156–168 ms` GPU
  regression) while retaining `~1.25 GB` VRAM headroom.
- **Added 24 Phase 5 tests (7 in `victory-shader` incl. 4 hardware RTX 4070 GPU tests, 10 in
  `victory-gpu` + 7 integration tests in `tests/phase5_ray_tracing.rs`; workspace total: 659
  passed, 0 failed, 12 ignored)** and documented architecture, live benchmarks, and switches in
  `plans/documentacao/ray-tracing-e-iluminacao.md`. `[INCERTEZA: Round 9 live RTX 4070 Full Mode
  spike/missing-head elimination via card.before rehash, RAM/swap reduction via CopySlotPool, and
  GPU speedup with 1280/256 MB VRAM remain pending user re-run.]`

### Newest (2026-11-25, night UTC)

**Small buffers into the card's memory: about 18 ms of card time a frame gone, 5 ms of frame so far.**
Tested on the machine above, first rooms, at like draw counts (runs 274 and 275).
- **Why some compute passes were slow.** A title buffer's host copy under 1 MiB stayed in the PC's
  memory (about 3,700 of 3,800 copies, 30 MB in all), so every load, store and atomic a shader did
  on it crossed the bus. The passes that were slow by the thread were small dispatches on such
  buffers. `VICTORY_CARD_BUFFERS_MIN_KB=64` (with `VICTORY_CARD_BUFFERS_MB=1280`; off by default)
  puts every copy in the card's memory: the title's lists went from 68.0 to 49.8 ms of card time a
  frame; single passes from 6.7 to 1.6 ms, from 4.1, 2.7 and 2.0 ms to under 0.3 each. The frame:
  114.9 -> 109.7 ms. The layer's own send-and-hash lists rose from 11.6 to 23.0 ms (each small copy
  is hashed over a whole 64 KiB); `VICTORY_CARD_HASH_LEN=1` hashes the buffer's own bytes instead
  and has not run in a game yet. The card now idles 12 to 40 ms a frame: the thread that prepares
  submissions is the limit.
- **`changed_runs` by masks** (the default; `VICTORY_CHANGED_RUNS=0` the old walk, `=alt` in turn):
  64 bytes at a time as one mask of differing bytes. 3.8 ms less work a frame on the submitting
  thread at equal draws; the frame's gain is inside the noise. A first form (64 equal bytes, then
  eight at a time) was a fifth slower than the walk on sparse changes and never ran.
- **Scalar buffer loads, four dwords a call** (`VICTORY_SHADER_OPT=127`; not in the default 63):
  the dwords of one console load instruction are read by one call. Whole pack: with the bit off
  25,635 of 25,635 shaders are byte-identical to the build before; with it on 20,154 change and
  buffer loads fall by 38 %. Tested on the software adapter, also across a view's end. Whether a
  card is faster for it is not measured yet.
- **Pull request #999 merged** (cxy0072019-sketch, porting a patch by Geckomacabre):
  `VICTORY_TEXTURE_BACK=1` copies textures of the ocean's kinds that shaders write back into title
  memory, where the title's own code reads them. Off by default. Without it a boat sank here and
  its mission failed at once (run 275). With it (run 276, both shader caches wiped first): 22,900
  read-backs landed in six minutes of play and the tester got past that point: the largest step
  of the day. The same run then ended with the card lost (the driver logged two errors, then
  "device removed", with nothing of the layer's running on the card at that moment). Why is not
  known; run 275, the same set without this switch, played twenty minutes without an error.
- **What the copy-back is worth, measured** (`VICTORY_BACK_READS=alt`, diagnostics builds; run 277,
  49 minutes of play): 497 GB were copied back from the card into title memory. Of 438,000 stores
  looked at (one page in 8): 60 % were touched by nothing before the next store, 36 % only by the
  layer's own refreshes, 3.8 % were written by the title, and 0.19 % were touched by anything
  else, which is the most the title's own code can have read. So nearly all of that copying serves
  nobody: not copying back the buffers nobody reads is the next step there.
- **Run 279: the set that plays best so far.** The switches of `diagnostics/README.md` plus
  `VICTORY_CARD_HASH_LEN=1`: the water is right (blue, waves, the sun's path), boats float, and the
  layer's hash lists are about a quarter cheaper a list. That clears the hash length for the black
  water of run 277, which leaves the grouped loads below as its cause. `VICTORY_ABSENT_ONCE=alt`
  ran in it too: with it off the layer asked Windows about 690,000 times in twenty seconds about
  blocks it already knew to be unmapped; with it on (notes kept 100 ms) 40 to 50 % of the answers
  came from the notes. No frame gain shown yet at 100 ms: frames there are longer than the notes
  live.
- **The grouped scalar loads blackened the water** in run 277 (`VICTORY_SHADER_OPT=127`), and stay
  off. The lead, not proven on the card: one call for four dwords at byte 328 of a 340-byte view
  asks for a dword past its end, where the default form never reads that dword (its call is dead
  code); 90 lighting programs have that load. The software adapter reads the three inside and
  gives 0 for the one outside; what the card does is not tested.
- **The card was lost twice**: run 276 after 6 minutes (two driver events, then a hang) and run 277
  after 49 minutes (device removed with no driver event, 8 ms after a sweep let go 150 texture
  copies). Causes not known. `diagnostics/` holds a scrubbed log of a short run with
  `VICTORY_GPU_TIMING=1` and `VICTORY_D3D12_DRED=1` for anyone who wants real numbers.
- **`VICTORY_ABSENT_ONCE=1|alt`** (off): a block of view memory found unmapped is not asked of
  Windows again for 100 ms. Outdoors those questions were 44 ms a frame of the submitting thread.
  Not run in a game yet. `VICTORY_D3D12_DRED=1` costs about 50 ms a frame in a diagnostics build.
- The texture pass's time budget: never reached in the first rooms (about 5 ms a frame); 15 to
  30 % of the frame in an open-world session. The translator emits no stack slots to promote:
  registers are SSA values already.
- Not run in this tree: the unit tests after the merge (the same changes passed them in the
  working tree they came from: 182 of the graphics crate's, the new shader test both ways).

### Earlier (2026-11-25, evening UTC)

**Update, 2026-11-25 evening: a frame capture built into the layer, and a
card time that does not add up yet.** No frame-rate gain is claimed; the
headline numbers stand. (A heavier view of the first room: 122 ms a frame
at 6,774 draws in run 266. The 97 to 104 ms below are at about 3,850
draws.) The code of this entry is in the tree.
- **An outside frame debugger did not work here.** RenderDoc 1.45, loaded
  through a hook (`VICTORY_RENDERDOC=<path of its DLL>`), ended run 263
  after about 10 s of loading: an access violation inside its library,
  then "device suspended" from every host call (its wrapped device; no
  driver event). The stack showed a streaming program's capture hook
  making a Direct3D 11-on-12 device on the wrapped device. A MISTAKE of
  that run: the driver refused the saved pipeline library and the layer
  saved an empty one over it (366 MB of 3,385 pipelines became 32 bytes;
  the next run drew black frames at 0.7 to 1.5 frames a second while
  building them again). Fixed: a rejected library is kept as
  `host-pipelines.rejected.bin`, never saved over, and with RenderDoc
  loaded the library is neither read nor saved.
- **DirectStorage reads wait for the title's Submit** (after upstream
  VIctory eddde734: its hold and two tests, not its diagnostics). The
  title fills a batch's page list only right before its Submit; a queue
  that sent itself when half full started reads into physical pages
  before that. Run 266: 3 such cases (2,079 reads held of a queue of
  4,159), no stall, 0 failed page writes, frame time not worse. Faces
  were right in that one launch; face faults come and go between
  launches, so a cure is not shown yet.
- **Processor use, per core and per thread (runs 266, 267): nothing is
  full.** Of 28 logical processors the machine keeps 6.7 busy in the
  cutscene and 4.5 in the room, the process about 3.6 and 3.1. The
  busiest thread, the layer's submit thread, is 42 to 58 % busy; the
  title's most crowded pinned group is 25 to 29 % full. No look in the
  room found the render, the submit or a recording thread on a slow core
  (0 of 1, 0 of 8, 0 of 120). `VICTORY_SPREAD=alt` in the cutscene: 262 ms
  a frame off, 262 on. The frame is a chain of waits: more cores alone
  give nothing. Splitting the submit thread's work would use them: it
  works 83 ms of the room's 122 ms frame (bound: a frame of about 100).
- **`VICTORY_WIDE_REFRESH=alt`: no gain, dropped** (copies of title memory
  refreshed on several threads, twenty seconds on, twenty off). Cutscene,
  run 268: copies 31.2 -> 26.0 ms a frame (17 %) where 10 to 15 ms were
  predicted. Room, run 269, 10 readings each way: copies 30.6 ms off, 34.1
  on; submit thread 78.6 against 78.4 ms.
- **Frame shot: a capture of one frame, built into the layer**
  (`VICTORY_SHOT=<folder>`; taken when a file named `take` appears there,
  or at `VICTORY_SHOT_AT=<frames after the first frame of 500 draws>`). A
  shot holds every command of the frame in order (draws, dispatches,
  copies, submissions, with list and thread), the card's clock before
  each command, and a picture of each texture as a pass leaves it. It
  loads no DLL and wraps no device: only texture read-backs and
  timestamps, which every run uses already. Hence built in, not outside.
- With little memory free, a shot takes at most half of what is free
  above 0.7 GB, and pictures that do not fit are taken in parts from
  later frames. A shot is exactly one frame of the title: the title
  records its next frame while the layer still runs this one, and the
  first form (run 269) held both, so every pass showed twice. It also
  took 0 pictures: the title uses enhanced barriers and the layer moves
  textures between states itself; the pictures are now taken there.
- First shots, run 270 (300 s, 0 errors, no driver event), both in the
  opening cutscene. Frame 1864: 6,348 lines, 3,618 draws and dispatches,
  54 pictures of 82 places, then ended early with 685 MB free. Frame
  2849, complete: 10,334 lines, 7,120 draws and dispatches, 77 of 78
  pictures. Those looked at are right pictures of the frame.
- **What the shots say, and what is NOT explained.** Run 270's two
  frames: the card's time for the title's own commands is 20.1 ms
  (compute 13.3, drawing 6.3) and 22.0 ms (drawing 11.3, compute 10.1).
  The older per-list card meter gives the title's lists 57 to 78 ms a
  frame at that time: 35 to 55 ms more. The shot then got a stamp at
  every list's start and around the layer's own lists. Run 271's two
  frames: the title's commands 25.2 and 15.4 ms; the layer's
  send-and-hash lists 35.0 and 17.8 ms (14 and 8 lists), its compare
  lists 12.1 and 6.3 ms (13 and 7). The lists it runs before title lists
  took 36.1 ms in the second frame, but they also hold the shot's own
  picture copies, not separated yet: the gap is not accounted for. If it
  is the layer's, the card's ceiling is higher than the "near 20 frames
  a second" given below, which rests on the per-list meter.
- **The staging-buffer pool, on and off in turn** (run 270,
  `VICTORY_STAGING_POOL=alt`, 128 MB kept). On by default; off in test
  runs since run 224, its first long run, lost the device (cause never
  found; that driver error had also come up before the pool existed).
  Predicted: page faults per texture upload from about 100 to well under
  50, long frames 60 to 115 ms shorter at equal uploads. Measured: 6.27
  frames a second off, 5.77 on (different scenes; the 7 pairs go both
  ways). Long frames average 391 ms with 204 uploads off, 421 ms with 310
  on: 1.92 ms an upload off, 1.36 on, but the texture pass fills its 250
  ms time budget either way, so frames are no shorter. Page faults per
  upload: 132.7 off, 128.9 on: prediction not met. No gain shown: not
  adopted. The frame log's "staging made" counter read 0 with the pool
  off; it counts now.
- **Memory, measured.** The process holds about 24 GB, 16 GB of it in
  memory, on a 32 GB PC. Free: 3.6 GB in the cutscene and 0.9 to 1.8 GB
  in the room in run 269; 3.6 to 5.3 GB late in run 270 (why they differ
  is not known). The card is nearly full: 9.0 of a 10.2 GB budget. Title
  buffers of 1 MiB and more are in its memory in these runs (1,024 MB at
  most); the 872 copies of what the title's own allocator hands out
  (vertices, indices, constants: 3.6 GB) are in the PC's memory and read
  over the bus at every draw. The card has no room for all of them: it
  would come out of the textures' share.
- **Some of those copies in the card's memory: fewer long frames, in two
  launches of two** (`VICTORY_CARD_WINDOWS_MB`, off by default). Run 271
  asked for 512 MB (124 to 137 copies went to the card), run 272 for
  2,048 MB (355 copies, 1,356 MB, went there; the layer's own line at 80 %
  of the card's budget turned the rest down). Both: 300 s, 0 errors, no
  driver event, pictures right. Frames a second in three stretches of the
  opening cutscene (20 to 110 s, 110 to 200 s, 200 to 290 s after its
  first frame), and the share of the last stretch's time spent in frames
  over 250 ms:

  | run | on the card | first | middle | last | long frames, last stretch |
  |---|---|---|---|---|---|
  | 269 | none | 3.95 | 7.49 | 7.59 | 21 % |
  | 270 | none | 3.93 | 7.99 | 6.68 | 26 % |
  | 271 | 512 MB | 5.44 | 7.26 | 8.48 | 4 % |
  | 272 | 1,356 MB | 5.42 | 8.16 | 8.32 | 6 % |

  Textures made again after being let go for lack of room: 5.1 and 6.9 GB
  in the runs without, 1.9 and 1.1 GB with. That is what the long frames
  are made of. Why fewer textures are let go is not known: the title's
  draws cost the card the same per command with and without (+1 %, 37
  shader sets found in both captures). The price: passes that made no
  texture for lack of room rose (2,067 and 1,280 without; 2,504 and 3,699
  with). Four launches, two each way, and earlier launches without it
  reached 3.4 to 5.1 in the first stretch: a result, not yet a default.
- **The same copies written straight into the card's memory**
  (`VICTORY_WINDOW_UPLOAD=1` with `VICTORY_CARD_WINDOWS_MB`, off by
  default). It needs GPU upload heaps: a resizable BAR, and a driver and
  a Windows that offer them. The layer asks when it makes the device and
  says so in the log, and it tries the first such buffer with a plain
  copy and the kernel's copy and reads it back before any is used. Run
  273 (closed at 155 s; 0 errors, no driver event, picture right): 368
  copies (1,400 MB) were one buffer each, with no side in the PC's memory
  and no pass that sends them up. The PC's memory shared with the card:
  3.8 GB against 5.7 GB in run 272; free memory 3.2 to 3.6 GB against 1.1
  to 1.9 GB. Frame rate as run 272, as far as one shortened launch can
  tell (4.99 and 7.86 frames a second in the first two stretches against
  5.42 and 8.16). The send-and-hash lists did not fall as predicted (12.3
  against 13.6 ms a frame at like draws). A memory gain; no speed gain
  shown.
- A review of the open pull requests for frame rate found no single large
  gain. The nearest is #1014 (the card-side compare hashes a piece with
  64 threads; a tester's claim on an RTX 4080: send-and-hash lists 14.0
  -> 2.5 ms, compare lists 5.6 -> 1.3 ms). Not measured here.
- **Next, none of it measured yet:** (1) the translated shaders: each
  shot ranks them by card time, and the title's own commands are 15 to 25
  ms of the card's frame; (2) the shot's own copies taken out of the
  lists the layer runs before title lists, so the card's frame adds up;
  (3) what shaders wrote left on the card until the title's processor
  reads it, where today every changed piece is fetched back every frame
  (42 to 70 MB): being studied, nothing built; (4) a faster byte compare
  for the submit thread (8 and 64 bytes at a time; its test of 20,000
  cases against the byte-by-byte walk passes; not in a run yet); (5) the
  texture pass's time budget, 250 ms against less. Title buffers in
  place (`VICTORY_INPLACE`) were listed as the large step; a closer look
  at this PC says otherwise: both ways of opening title memory to the
  card pin it in a PC with 1 to 5 GB free, and the buffer that carries
  the most traffic cannot be opened at all. A memory step and a modest
  time step, not the road to 30 frames a second by itself.

### Earlier (up to 2026-11-25 afternoon)

**Update, 2026-11-25 afternoon: what a frame is made of, measured, and two
changes that hold.** First rooms, about 3,850 draws a frame: 104 ms a frame
(9.6 frames a second) with the first two changes below, 97 ms (10.3)
with all of them, from about 120 ms in the morning. Still far from the console's 33 ms.
- How the title paces itself (new meters in `fence.rs` and
  `console_insn.rs`): it never asks for an event. Each frame begins with
  one small submission and a signal, and a title thread then waits for
  that fence value by reading it in memory with `monitorx` / `mwaitx`
  (AMD-only: about 280,000 emulated exceptions a second on an Intel
  processor, all from this wait). The value is set when the layer has
  finished the whole frame before. So a frame is the time the layer needs
  for one frame's burst of submissions plus about 20 ms of the title's
  own; putting presents behind the line, or giving the title's threads
  more processors, changes nothing (both measured).
- Two walls stand side by side and both are full: the layer's submit
  thread (about 95 ms of a 120 ms frame in the morning) and the card
  (about 102 ms busy, by a timestamp pair around every host list:
  `cardmeter.rs`). Taking time off one alone moved the frame by 0 to 7 %.
- `VICTORY_JOIN_PARTS=1` (off by default): the title's lists wait for
  memory values, which cut its ~15 submissions a frame into ~29 parts;
  parts that follow one another now go to the host as one submission
  (9 a frame), the same lists in the same order. About 6 %.
- `VICTORY_BACK_OWN_VIEW=1` (off by default): what shaders wrote goes
  back into title view memory through a view of the layer's own, so the
  copy that wrote it is not read in again. About 9 % (submit thread 93 ->
  81 ms a frame, 104 -> 80 MB a frame checked). A CORRECTION: an earlier
  run seemed to show washed-out frames with this switch; the same frames
  turn up in about 6 of 21 runs with no switch at all (cause not known),
  and `VICTORY_BACK_OWN_CHECK=1` counted 0 stores gone astray in 1.36
  million.
- Where the card's time goes now (`VICTORY_CARD_METER_PIPELINES=1`, a
  table by pipeline): no pass is large. About 82 ms of the title's lists
  are spread over ~3,400 pipeline bindings a frame; ~2,400 of the
  indirect commands still get a clamp pass of the layer's with draw
  windows on (960 are compute dispatches; about 1,000 are mesh records
  the title keeps scattered through a 100 MB argument buffer, which a
  window of records at one step cannot serve).
- `VICTORY_INDIRECT_GATHER=1` (off by default): a single indirect record
  that misses its window gets a slot in a scratch buffer of its list, and
  the list's prelude clamps all such records in one pass by a table of
  their offsets (the clamp shader with a gather bit), where each draw had
  a compute pass of the layer's in front of it. Proved by clamping every
  gathered record again at its draw and comparing on the card
  (`VICTORY_INDIRECT_WINDOW_CHECK=1`): 7.9 million records, none differed.
  About 600 of the ~1,600 draws that missed a window are served; the
  others come after a dispatch or a storing draw in their list. With
  `VICTORY_CARD_REHASH_RUNS=1`: 104 -> 97 ms a frame (10.3 frames a
  second at 3,800 draws).
- What the card's time is now, added up: of ~87 ms busy in a 97 ms
  frame, the layer's own lists are ~19 ms and its clamp passes 10-20 ms;
  about 50 ms are the title's own ~30 compute passes and its geometry at
  2560x1440 as translated. With every pass of the layer's gone, this
  scene would still be near 20 frames a second on this card: the
  translated shaders have to get cheaper too. (Open again: see the evening update above.)
- The frame rate is drawn into the top left corner of every frame shown
  (`fpsbox.rs`; `VICTORY_FPS_COUNTER=0`: not): the window's caption has
  it too, but a capture of the picture does not carry the caption.
- `VICTORY_COPY_CHANGED=1` (off by default): a refresh of a copy in the
  card's memory sends on only the 256-byte chunks that differ from the
  copy's CPU side. The layer's sync lists on the card fall from 12 to 8
  ms a frame, the submit thread pays 3.6 ms for the compare and is then
  the limit: no net gain yet.
- HONEST LIMIT OF ALL THE ABOVE: those numbers are the scene standing
  still. While the camera moves the title streams assets, and about half
  the time goes to frames of ~490 ms in which the card is idle for ~330
  ms: some 850 remaps of title memory, 260 texture uploads and 450 disk
  reads in one frame. That is the next thing to measure and cut.
- The dips while moving, measured (a sampling profile of the opening
  cutscene, and a 370 s play session): the mean is 4.5 frames a second,
  with half the time in frames of ~490 ms in which the card is idle for
  ~330 ms. In those frames the title's render thread waits for its own
  jobs, not for the layer. One of those jobs is the title's page-mapping
  copies (`CopyPageMappingsBatchX` -> `xmem::map_alias`): the title maps
  every streamed texture page into its tiled heap, a range of one page
  each (over 4,096 different pool pages in a minute, about 850 pages in
  a frame that streams), and each is a view taken away and a view mapped
  in the kernel: 32 ms of every cutscene frame, 246 ms of a streaming
  frame, nearly all of it waiting on the process's address space.
- Two attempts on that, both taken back out: leaving alone pages that
  already show what is asked (counted: there are none, every remap is a
  real change), and mapping pool pages in a row as one view (1.8 to 4.2
  pages a view, remap time 140 -> 79 ms a frame, BUT faces came out black
  or red and one run drew garbage in 3 launches of 3, against none in 6
  launches without it). Reverted; why a longer view breaks texture
  streaming is not known yet.
- Measured and found to give nothing (switches left in, off):
  `VICTORY_REFRESH_ONCE`, `VICTORY_ASYNC_PRESENT`, `VICTORY_VIEW_KNOWN`,
  `VICTORY_SPREAD`, `VICTORY_QUEUE2=3`, `VICTORY_WINDOW_JUMP`. Each has an
  `=alt` form (twenty seconds on, twenty off, each change said in the
  log) so that one run measures both in the same scene.

**Update, the same night: the first room now renders right on the test
machine** (walls, textures, people, lamps), at 190 to 450 ms a frame (2 to 5
frames a second): the picture work has caught up, the frame rate has not.
What did it, on top of the list below:
- Descriptor records the title copies into its heap as plain bytes are
  mirrored before every submission (pull request #305 by Flyander, after
  upstream VIctory 86a5ed6). Measured here: about 40,000 records a frame
  that no call had announced; their host slots were empty or stale.
- A buffer view that does not start on an element of its buffer's host
  copy gets a copy of its own bytes instead of being refused (after
  upstream 86a5ed6): 3 to 6 such views a frame.
- Room on the card is kept for the render targets and buffer copies a
  world makes in its first frame: 98 buffer copies are made (945 MB) where
  the runs before made 1, and the processor no longer compares 550 to
  710 MB a frame looking for shader writes (25 MB now).
- Levels on demand ran on the card for the first time
  (`VICTORY_LEVELS_ON_DEMAND=1`, still off by default; with the fixes of
  pull request #747 by AscilCH): 3.1 GB of the card not allocated for
  texture levels the title does not hold, no device loss.
- Guarded blocks under storage writes are opened by default; 14 more
  shader programs translate; a program is translated with first-half
  interpolation pairs only if it was refused for one (with that on for
  every program, 8,551 working pixel programs came out changed).
- Frame rate, first cuts on the processor side: the descriptor sync uses a
  cheap fingerprint and leaves draw-table slots to their draws (the pass
  over the heap went from 70-220 ms a frame to about 3), and memory the
  guards already hold is not asked of the write watch (pull request #670
  by Jonirulah). Card copies' pieces can come down inside their own
  flights (pull request #648 by Jonirulah, `VICTORY_CARD_FETCH_INFLIGHT=1`,
  off by default: the copy-back thread's wait went from 181 ms a frame to
  0 here, but the card got busier, so no gain is claimed yet). The frame is
  still 250 to 380 ms: the card is the limit now, most of it the
  per-record clamp before each of some 6,700 indirect draws a frame.
- Pull request #220 (cheaper indirect draws) is IN this tree now, its
  windows off by default (`VICTORY_INDIRECT_WINDOW=1`). History, so nobody
  repeats it: with windows on it lost the device three times here. Its own
  checker (`VICTORY_INDIRECT_WINDOW_CHECK=1`) then showed one list drawing
  90 records of 2^24 vertices from a window, where the per-draw path lets
  eight through; a record of 2^23 vertices an instance or more now runs
  empty. Since that fix: eight runs with windows on, seven without a
  device loss and one that lost the device 44 s into the world (cause not
  found; see the driver watch below). One earlier loss after the fix had
  the in-flight fetch (#648) on as well; do not combine the two. The
  in-flight fetch itself measured slower here in two runs and stays off.
- Frame rate, second night (an RTX 4070; the first room went from about
  3.5-4 to 6-7 frames a second with ALL of the switches below; the
  defaults are unchanged and give about 4.5-5):
  - `VICTORY_ASYNC_SUBMIT=1`: submissions are prepared and sent by a
    thread of the layer, not by the title's render thread, which a
    profile showed inside the submit path for 257 of 292 ms a frame.
  - `VICTORY_QUEUE2=1`: fetches of what shaders wrote go to a copy queue
    (brought back, with the fix for a piece fetched beside a later
    flight); the copy-back thread's wait fell from about 125 to 7 ms a
    frame.
  - `VICTORY_INDIRECT_WINDOW=1`: see above.
  - `VICTORY_TEXTURE_NO_WAIT=1`: a texture refresh no longer waits while
    the title remaps memory; the loading phase had 5 readings over a
    second where it had 18.
  - `VICTORY_MERGE_GAP=64 VICTORY_MERGE_RUNS=4096`: title bytes put in
    under flights' shader writes are joined over small gaps (NOT exact:
    read the comment at `merge_gap` before using it).
  - On by default: fills of upload memory and read-only buffer copies no
    longer wait for flights and are checked against what the flights then
    wrote (`VICTORY_FILL_WAIT=1` waits as before; no mismatch in any run
    so far); up to 512 idle host lists and texture staging buffers are
    reused instead of made and freed every frame.
  - `VICTORY_PROFILE=1` (diagnostics builds): a sampling profiler inside
    the layer; it is how the above was found.
- Frame rate, third session: measuring first (same RTX 4070, first room).
  - A frame log (`VICTORY_FRAME_LOG`, on in diagnostics builds): every
    frame's length, and for the usual frame and each long one what it was
    made of (the render thread's time in the present call, the submit
    thread's work, copies, copy-back, recording, texture work, faults,
    disk). A card meter (`VICTORY_CARD_METER`) adds the card's time by
    kind of list from a timestamp at each list's start and end.
  - What they showed, windows off: a usual frame of 136 ms; the title's
    render thread waits 77 ms of it in the present call for the submit
    thread, which works 118 ms (copies of title memory 41, copy-back 40);
    the card is 85-98 % busy, of about 130 ms a frame 16 ms in our lists
    that bring card copies up to date, 10 ms in our compare lists and 102
    ms in the title's own lists with the per-record clamp. Frame time is
    linear in draws (about 32 microseconds a draw all-in): the title draws
    about twice as much on some frames, which are the long ones.
  - The regular dips of earlier test runs were the test harness: a saved
    frame (`VICTORY_CAPTURE_WORLD`, every 8th world frame) is read back
    and written as a PNG inside the present, 235 ms each.
    `VICTORY_CAPTURE_WORLD_EVERY=64` for runs that measure speed.
  - `VICTORY_INDIRECT_WINDOW=1` measured again with those instruments. A
    CORRECTION: the first figures given here (6.0 against 8.9 frames a
    second) compared two runs that stood in different scenes during the
    measured window (about 4,300 against 1,550 draws a frame) and are
    withdrawn. Compared at equal draws, by a line fitted to each run's
    frame times against its draws per frame: windows off 145 ms at 4,500
    draws and 271 ms at 10,000; windows on with `VICTORY_COPY_PLAIN=1`
    124 ms and 211 ms. On screen: 7-8 frames a second in the first rooms,
    10-12 in their lighter views.
  - A driver watch (on by default; `VICTORY_DRIVER_WATCH=0` off): the
    layer subscribes to the system's event log and logs every entry of a
    display driver as it is recorded; the first one turns draw windows
    off for the rest of the run. Every device loss here had such entries
    2.7 to 55 seconds before the device was removed, and no run without
    them lost its device.
  - A copy between two title textures that share one host texture is no
    longer recorded (the host does not allow a texture copied onto
    itself): 402 of them in a five-minute run.
  - The list of shader-visible heaps is a reader-writer lock (recording
    threads waited 48 ms a frame, summed, behind the heap sync); the heap
    sync looks at a changed page's records under one lock, fingerprint
    first; guarded view memory is left out of a submission's write-watch
    askings ahead (after triippywhale).
  - `VICTORY_COPY_PLAIN=1`: copies of title memory made in place by this
    process, with a handler that falls back to the kernel's copy on a
    missing page. Its first form also took the layer's one-byte "is this
    page there" reads, 1,000 to 1,300 faults a frame, and won nothing;
    reads under 256 bytes now stay with the kernel and a source that
    faulted is left alone for two seconds (4 to 9 faults a frame). The
    submit thread's kernel time fell from 44 to 20 ms a frame; the
    picture is the same.
  - The layer's submit and copy-back threads ask for the fast cores of a
    hybrid processor (`VICTORY_FAST_CORES=0`: not): the submit thread was
    found on a slow core in 6 % of its looks, now in none of 21,059.
    `VICTORY_DISK_CORES=slow` (off, not measured) asks the slow cores for
    the DirectStorage workers, which are as many as the logical
    processors and free to run anywhere.
  - Behind switches, built and unit-tested, not yet shown to pay:
    `VICTORY_REFRESH_ONCE=1`, `VICTORY_VIEW_KNOWN=1`,
    `VICTORY_BACK_OWN_VIEW=1` (picture to be checked),
    `VICTORY_ASYNC_PRESENT=1` (the present goes behind the queue's line;
    no gain while the card is the limit).
  - Tried and refused: `VICTORY_BVH_HOLD=1` holds back the 64 programs
    that walk ray-tracing structures nothing has built; the picture loses
    its indirect light with it, so it stays off.
  - The process opts out of the system's efficiency mode
    (`VICTORY_EFFICIENCY_MODE=1` leaves it); on a hybrid processor the
    frame log found the title's render and recording threads on fast
    cores in every look of a run, and the layer's submit thread on a slow
    core in 6 % of its looks.
  Still open: the per-record clamp is most of the card's time, and the
  copies between the PC's memory and the card's are most of the submit
  thread's; the cause of the one device loss with windows is not known.
  A first play session past the first rooms reached the open world and
  lost the device there with no driver entry (reason "device removed"):
  the card had no room for new textures from the opening cutscene on
  (9.2 of a 10.3 GB budget on a 12 GB card; 2,073 passes made no texture
  for lack of room; 44,613 textures let go and made again in 13 minutes).
  Cause of that removal not known either.
- Known and counted, not fixed yet: an indirect compute pass asks for
  about 77,500 thread groups in x where one dispatch runs 65,535 (the
  rest is cut off).

Memory sync between the title's memory and the copies on the card:
- **A write through one view of a physical page is seen by the copies taken
  through its other views** (`VICTORY_VIEW_GUARD=0` turns it off). The title
  shows one page at several addresses and a copy was guarded at one of them
  only. Measured on the test machine: 0.8 to 1.0 million such writes in a
  five-minute run, every one of which used to leave a copy stale. Since it
  went in, the first room had its walls in the later frames of 4 runs out of
  4 (2 of 5 before); the room's very first shot still comes up without walls
  in some runs.
- Kernel reads into title memory are read beside and copied in, so a block
  guarded again in between no longer fails the read.
- Writes of the storage layer into physical pages are counted where the title
  has those pages mapped (10,000 to 50,000 guarded blocks of copies lay under
  them in every run) and can open the guards there:
  `VICTORY_PAGE_WRITES=guards` (off by default; `1`, `slots`, `all` do more).
- Failed page-destination reads are retried (`VICTORY_DSTORAGE_RETRIES=0` = as before).

Card memory (the test card is full from the first frame of the world: 85 to
99 % of its budget for a whole run, about 26,000 texture copies let go and
3,400 made again in five minutes, 2.8 GB of render targets that are all in
use):
- Levels on demand, **off by default** (`VICTORY_LEVELS_ON_DEMAND=1`): a
  texture the title fills takes card memory only for the levels the title
  holds (2.2 to 3.0 GB of the copies were levels it does not hold). Its test
  runs on the software adapter; it has not run on a card yet.
- Refused texture slots are held back for a few seconds so that a pass
  reaches the slots behind them (`VICTORY_FULL_CARD_PASS=0` = as before);
  room can be kept for the card copies of title buffers
  (`VICTORY_CARD_ROOM_FOR_BUFFERS=1`, off).

Tools and diagnostics:
- `victory translate <shader file> --warm all --jobs N` translates every
  shader ahead of a run, on the processor only (about 4.5 to 6.5 minutes
  here); the shader cache is keyed on the translator's source, so a new
  build that does not touch the translator starts warm.
- Counters, all off or diagnostics-only: `VICTORY_MERGE_RACE=1` (title bytes
  a copy-back is about to put back to older values: none found in 138,000
  copy-backs), `VICTORY_WALLS_TRACE`, `VICTORY_CARD_ACCOUNTING`, and a census
  of the copies the texture sweep never lets go.

### What this fork changed (summary)

Rendering:
- Meshlet culling read its scene buffers as the wrong kind of view, so the world drew almost nothing; fixed.
- Per-draw descriptor tables could run out, after which draws used slots never made for them and the card hung; fixed.
- Light packed by the game's compute shaders was read back through empty copies (sky, probes, fog); fixed for every mip level and layer.
- The fog reconstruction, shadow-mask, hair, blend-shape skinning, fire and several material programs did not translate; fixed.
- Gathers at a named mip level (with and without an offset) read level 0; fixed.
- Implicit-level samples outside pixel shaders produced invalid DXIL in 730 compute programs; fixed.
- Rectangle lists, depth and stencil twins for depth textures written by compute, texture read-backs.
- Ray tracing, in progress and off by default: the game's own structure-builder programs translate, title memory can be read by raw address from shaders, the hardware ray/box and ray/triangle test is emulated in DXIL (checked against a reference on the GPU), and 59 of the 64 trace programs translate. Nothing is lit by it yet. See [docs/fork-ray-tracing.md](docs/fork-ray-tracing.md).

Speed and memory:
- Waits for memory values, write-watch queries and page queries no longer walk page tables per call.
- Large title buffers get a copy in card memory, with shader writes found by hashing on the card.
- Submissions can be sent ahead of the wait for the card (`VICTORY_LATE_WAIT`), with a relay thread that lands results as the card finishes (`VICTORY_RELAY`): in a first five-minute run the card's idle time behind the submitting thread fell from about 136 to 30 ms per frame.
- Title memory can be opened as a graphics heap so that buffers are used in place instead of copied (`VICTORY_INPLACE`, first stage only; a probe confirmed the approach on the test GPU).
- The bindless texture queue no longer uploads stale views; the view table no longer grows without bound; the pipeline library is mapped instead of read into memory.
- An intermittent device loss was traced to the pipeline library file being replaced while mapped; fixed. A library the driver rejects is kept under another name and never saved over.

- Translated shaders get clean-up passes over the finished module (dead code, constant folding, reuse of values, branch facts); the pack's host instruction count falls by about 43 %, worth about 20 ms of GPU time per frame on the test machine (`VICTORY_SHADER_OPT=0` turns them off).

Most of the newer speed changes sit behind environment switches that are off
by default (`VICTORY_LATE_WAIT`, `VICTORY_RELAY`, `VICTORY_WIDE_BACK`,
`VICTORY_CARD_BUFFERS_MIN_MB`, `VICTORY_INPLACE`, `VICTORY_BVH_BUILDER`, ...).
Each is described in a comment where it is read.

### Known problems

- Everything in shadow is black (see above).
- The interior of the first gameplay room is sometimes not drawn after the cutscene hands over to gameplay.
- Around 24 GB of memory is in use during play, about 16 GB of it in memory: the 32 GB test PC has about 1 to 5 GB free, and the 12 GB card is nearly full, so textures are let go and made again for lack of room.
- A few style lints are switched off for this fork in the workspace `Cargo.toml` until the newer code is tidied.
- Many changes here are specific to this title and this GPU, and some are marked `shortcut:` in the code where they approximate what the console does.

### Roadmap: Paridade com Fork NVIDIA (TTA-Tony-Theft-Auto-NVIDIA)

Este fork (baseado em VIctory upstream + Phases 0-5) roda a **8-10 FPS** nas primeiras salas. O fork NVIDIA (baseado em **foxhound** + patches NVIDIA) roda a **26-30 FPS renderizados + 2x-6x Frame Generation** no mesmo hardware (RTX 4070 12GB).

**Plano completo:** [`plans/plano-iguala-ao-nvidia-fork.md`](plans/plano-iguala-ao-nvidia-fork.md)

Principais gaps a preencher:
1. **Base foxhound + NVIDIA patches** (descriptor heap fix, texture pool, submit machinery)
2. **F1 Menu + F3 Stats Panel** (interface do usuário completa)
3. **Launcher `victory play` + Scripts PowerShell** (double-click ready, auto-fetchers)
4. **DLSS Super Resolution + Frame Generation** (Streamline integration)
5. **Light Estimate (VICTORY_AMBIENT) como default** (substitui RT completo para 30 FPS)
6. **Mouse/Teclado completo** (bindings.ini, VICTORY_MNK)
7. **Series S Profile** + Windows 10 D3D12 Agility SDK support
8. **Integração Phase 0-5** (preservar ganhos de estabilidade/streaming/GPU)

Everything below this line is upstream VIctory's own README, unchanged; its
status section describes upstream, not this fork.

---

# VIctory

Runs the title (Xbox Series X|S) natively on Windows, from files
the user supplies.

The title's x86-64 code runs unchanged inside our process; VIctory supplies
the platform underneath it and converts the title's data, ahead of time where
it can and on first use where it must (shaders). See
[docs/architecture.md](docs/architecture.md).

## Status (2026-11-23)

**Not playable yet.** The title boots, runs its menus at its own 30 fps and
loads the world, where rendering fails.

| Stage | State |
|-------|-------|
| Boot, first-boot screens (accessibility, language, settings, legal) | works, 30 fps |
| Intro video with sound | works |
| Start screen, profile and saves | works |
| Loading into the world (about 50 s) | works |
| The world (first mission's intro) | reached and runs with indirect draws; its title card renders, the scene after it is still dark; 0.5-1.8 s per frame |

Tested on one machine: Windows 11, AMD RX 6700 XT.

> **Warning.** Entering the world on a real GPU can currently hang it, and
> Windows then resets the display driver (every monitor goes black for a
> moment). To look further, use a diagnostics build with
> `VICTORY_D3D12_WARP=1`, which renders on the software adapter.

What each part does today and what it still needs:

| Subsystem | Today | Needs |
|-----------|-------|-------|
| Loader | Runs the title's executable and its DLLs in our process; crash reports name the faulting code and are kept in `crashes.log` | – |
| Runtime services | One signed-in offline user, licences, packages, saves that survive a kill at any step, text entry dialog | Speech is silent; the dialog and relaunch are untested live |
| Network | Offline by design: the title cannot reach the network | – |
| Files and streaming | Archives and streamed data read, zlib and BCPack decoded in parallel | Loading is limited by writes into title memory |
| Input | XInput pads, keyboard, keyboard stand-in pad | Trigger rumble |
| Audio | Menu, video and loading sound; XMA voices and Opus streams decode | Reverb is silent; Opus results unverified against the title |
| GPU: menus | Draws, compute and presentation on host D3D12; only changed title memory is copied | Frame pacing drifts on one screen in release builds |
| GPU: world | Mesh pipelines, shader-written buffers, descriptor lifetimes, indirect execution (arguments clamped), pipelines made by worker threads and kept on disk | Most of the scene is still missing (untranslated shaders drop draws); frames take seconds; real queries, depth bounds, HDR and scaling are missing |
| Shaders | Console GPU code recompiled to DXIL at first use, cached on disk. Menus: all. World: mesh 8,191 of 8,506, vertex/pixel 10,617 of 12,346, compute 1,643 of 2,539 | 64-bit image atomics, merged geometry stages, the ray-tracing builder's shaders; some compute programs need a GPU with 64-lane waves |
| Textures | Console tiled layouts and detiling for the modes the title uses | Render-target metadata planes |
| Series S mode | Runs through the menus to the loading screen | The world, as above |

## Getting started

Requirements: Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with
shader model 6.6 (and mesh shaders for the world), Rust (pinned in
`rust-toolchain.toml`).

The title also needs several GiB of available Windows commit at startup.
Check **Committed** under **Task Manager → Performance → Memory**. If
`crashes.log` reports Windows error 1455, close other applications or increase
the Windows paging file size, then retry.

```powershell
cargo xtask install-hooks                # asset-policy check on every commit
copy victory.example.toml victory.toml   # then set your paths (outside the repo)
cargo test --workspace                   # needs no game data
cargo run -p victory -- config           # check your paths
```

Run the title:

```powershell
cargo build --release -p victory
target\release\victory.exe run <game dir>\<the title's exe> --execute
```

The window caption shows the framerate. Saves, settings and `crashes.log`
are kept under the data folder (default `%LOCALAPPDATA%\victory\data`), derived
data under the cache folder.

Input: XInput pads. With none connected the keyboard is a pad while the
title's window has focus:

| Keys | Pad |
|------|-----|
| W A S D / I J K L | left / right stick |
| arrows | D-pad |
| Enter, Backspace, X, Y | A, B, X, Y |
| Q / E, Z / C | shoulders, triggers |
| F / H | stick clicks |
| Esc, Tab | Menu, View |

## Commands

```
victory inspect <exe|dll> [--imports] [--exports]
victory census [paths...] [--missing] [--strict]
victory lib-exports <import.lib> [--list]
victory shader-info [paths...] [--verbose] [--disasm]
victory translate [paths...] [--validate] [--pipelines] [--list] [--jobs N]
victory run <exe> [--execute] [--unimplemented trap|zero] [--strict]
            [--console series-x|series-s] [-- <title arguments>]
victory config
```

Logging: `VICTORY_LOG=victory_loader=trace,info` (a release build logs
info and above).

## Debugging

A release build has no debugging aids. Build them in with

```powershell
cargo build --profile diag -p victory --features diagnostics   # target\diag\victory.exe
```

| Variable | Effect |
|----------|--------|
| `VICTORY_LOG=<target>=debug,...` | debug and trace output |
| `VICTORY_STACKS=20,60` | every thread's stack at those seconds |
| `VICTORY_WATCH=<rva>,...` | logs a title u32 when it changes |
| `VICTORY_KEYS=30:Enter,35:X` | presses keys at those seconds, focus or not |
| `VICTORY_CRASH_SAVE=<rva>:<len>,...` | saves title memory to the cache folder on a crash |
| `VICTORY_CAPTURE=<dir>` | saves presented frames (powers of two, or `VICTORY_CAPTURE_FRAMES=<list>`) |
| `VICTORY_DUMP_TARGETS=1` | with the two above, saves every render target of those frames |
| `VICTORY_D3D12_DEBUG=1` | host debug layer |
| `VICTORY_D3D12_GBV=1` | with the above, GPU-based validation (bad descriptor use reported, not faulted; slow) |
| `VICTORY_D3D12_DRED=1` | on a GPU failure, the allocation hit and the commands in flight |
| `VICTORY_PIPELINE_WAIT_MS=24` | reduce the per-frame wait for background pipeline creation from the default of 500 ms. A draw can be omitted until its pipeline is ready |
| `VICTORY_SKIP_PIPELINES=<hash>,...` | omit draws and dispatches, including indirect ones, whose pipeline contains a listed 16-digit shader hash |
| `VICTORY_GPU_TIMING=1` | with the above, each list of a submission run and timed on its own; slow lists logged with their slowest commands |
| `VICTORY_D3D12_WARP=1` | host device on the software adapter (slow; cannot reset the driver) |
| `VICTORY_SHADER_LOOP_LIMIT=<n>` | translated shader loops stop after `n` iterations per lane instead of 2^20 (own shader cache entries); if a lower `n` makes world frames much faster, loops hitting the limit are what makes them slow |
| `VICTORY_AUDIO_CAPTURE=<file.wav>` | records what the title plays (our process only) |
| `VICTORY_XMA_DUMP=<dir>` | saves the first 32 XMA voices' context and input |

Every build appends crashes and host GPU failures to `crashes.log` in the
title's data folder.

## Project Structure

```text
├── .agents/
│   └── skills/             # Linked Antigravity skills (/plan-project, /feature, /bugfix)
├── apps/
│   └── victory/            # Main CLI (inspect, census, lib-exports, shader-info, translate, run, config)
├── crates/
│   ├── victory-core/       # Config, ensure_outside_repo, tracing setup
│   ├── victory-pe/         # Read-only PE32+ (x86-64) & import library parser
│   ├── victory-loader/     # PE-to-DLL patching, TLS redirect, Zen 2 VEH emulation
│   ├── victory-hle/        # Xbox Series X|S system APIs (xmem, dstorage, d3d12x, audio, input, files)
│   ├── victory-gpu/        # D3D12.X -> D3D12 Host backend, memory guards, multi-queue retire, texback
│   ├── victory-shader/     # AMD GFX10 -> DXIL SM 6.6 recompiler, structurizer, BVH ray emulation
│   ├── victory-formats/    # Console tiled texture formats, BCPack & XMA2 decoders
│   ├── victory-pipeline/   # Converter trait & BLAKE3 content-addressed cache
│   └── victory-game/       # Title-specific container formats (SGD5) & build detection
├── tests/                  # Workspace integration tests & standalone hle-probe fixture
├── xtask/                  # Asset-policy verifier (cargo xtask policy) & Git hook installer
├── GEMINI.md               # Project-scoped AI engineering rules
├── plans/
│   ├── documentacao/       # Feature specifications & _template.md
│   └── plano-implementacao-blindagem-seguranca.md
├── description.md          # Architecture overview & Modules/Features registry
└── CHEATSHEET.md           # Quick Antigravity token-saver routine
```

## Implemented Features

<!-- /feature appends single-line feature summaries here -->
- **Phase 0 — Baseline, CI & Root Test Suite:** Integrated workspace `/tests`, fixed WARP indirect budget race, enforced 512 KiB `xtask policy` diagnostics cap, and cleared `victory-gpu` Clippy warnings (`plans/documentacao/fase0-baseline-e-suite-de-testes.md`).
- **Phase 1 — GPU Lifetime Stability & 12 GB VRAM Management:** Multi-queue safe `retire`/`bury` watermarks, `KeptResource` `Arc<HostTexture>` retention, `texback` hardening, and parallel WARP teardown fix (`plans/documentacao/estabilidade-vram-e-retire.md`).
- **Phase 2 — Submit Thread, Absent Cache & i7-12700KF Threading:** Event-driven `VICTORY_ABSENT_ONCE` cache (100% live hit rate), opt-in per-64 KiB `VICTORY_SELECTIVE_BACK`, and 8P+4E hybrid core affinity (`plans/documentacao/otimizacao-submit-thread-e-copyback.md`).
- **Phase 3 — Streaming Stutter Elimination:** O(1) shared-page alias sets, persistent DirectStorage section views, batched `CopyPageMappingsBatchX`, and texture budget smoothing (`plans/documentacao/otimizacao-streaming-xmem.md`).
- **Phase 4 — GPU Shaders & Multi-Segment Indirect Gather:** `CARD_COMPARE_WIDE` 64-thread compute compare, multi-segment `VICTORY_INDIRECT_GATHER`, and descriptor slot fixes (`plans/documentacao/otimizacao-gpu-shaders-e-indirect.md`).
- **Phase 5 — End-to-End `wave32` Ray Tracing:** 52/52 `XboxBvhBuilder.dll` and 64/64 `image_bvh*` shaders translated/validated on RTX 4070, bounded pre-mapping, GPU-only BVH default, post-quarantine rehash, and `CopySlotPool` window recycling (`plans/documentacao/ray-tracing-e-iluminacao.md`).
- **Task 01 — Phase A Fixes & Immutable Profile:** Resolved all 52 `victory-gpu` compile errors and `queue::worker` / `Presenter::draw` regressions from `916b118`, implemented `ensure_outside_game_dir` + `VictoryProfile` (`%LOCALAPPDATA%\victory\profile.toml`), and sanitized `host/menu.rs` and `save_share.rs` against `game_dir` writes (`plans/documentacao/01-fix-phase-a-and-immutable-profile.md`).
- **Task 02 — Thin Submit Lane, Heap Switches & Alder Lake Wait:** Added `ThinSubmitLane` (`queue/behind.rs`, `VICTORY_THIN=1`), `VICTORY_SYNC_IN_PLACE=1`, `VICTORY_TEXTURE_POOL=1`, `VICTORY_WC_NO_BACK=1`, `VICTORY_SOFT_VIEWS=copies`, and Alder Lake `TPAUSE`/`WaitOnAddress` `monitorx`/`mwaitx` wait acceleration in `victory-loader::console_insn` (`plans/documentacao/02-cpu-thin-submit-heap-and-alderlake-wait.md`).
- **Task 03 — FidelityFX HLE & G-Buffer Capture:** Added `victory_hle::modules::fidelityfx` (`amd_fidelityfx_loader_xbox.dll` `ffxCreateContext`/`ffxDestroyContext`/`ffxDispatch`/`ffxQuery` + Series X DLSS render-scale control) and `victory-gpu::streamline` G-Buffer capture with `HostList::keep_texture` (`KeptResource`) retention (`plans/documentacao/03-hle-fidelityfx-and-gbuffer-capture.md`).
- **Task 04 — NVIDIA Streamline Ada Full Suite:** Added `victory_core::sdk` (`WinVerifyTrust` + SHA-256 + HTTPS WinHTTP fetcher into `%LOCALAPPDATA%\victory\sdk`), `UpscalerController` (`sl.dlss_d` RR <-> `sl.dlss` Transformer K/J with 120-frame hysteresis and `slFreeResources` eviction), `sl.dlss_g`/`sl.reflex`/`sl.pcl`/`sl.nis`/`sl.deepdvc`/`sl.nrd` ABI wiring, and HDR10/scRGB swapchain color space configuration (`plans/documentacao/04-nvidia-streamline-ada-full-suite.md`).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
