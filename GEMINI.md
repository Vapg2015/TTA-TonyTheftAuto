# Project Rules (Rust Edition 2024 / Windows x86-64 / Direct3D 12 / GFX10->DXIL)

## 1. Stack & Architecture Conventions
- **CLI & Core (`apps/victory`, `crates/victory-core`, `crates/victory-pipeline`, `crates/victory-formats`, `crates/victory-game`):** Rust Edition 2024 (pinned toolchain `1.98.1-x86_64-pc-windows-msvc`, Cargo workspace `resolver = "3"`). Use `clap` derive for CLI interfaces, `anyhow`/`thiserror` for structured error propagation, `tracing` for diagnostics, and BLAKE3 content-addressed caching outside the repository (`victory_core::ensure_outside_repo`).
- **PE Loader & System HLE (`crates/victory-pe`, `crates/victory-loader`, `crates/victory-hle`):** Read-only PE32+ parsing, in-process DLL patching/mapping, TLS slot 0 redirection, VEH emulation for Zen 2 instructions (`console_insn.rs`), and Xbox Series X|S system API emulation (`xmem`, `dstorage`, `d3d12x`, `xgameruntime`, `gameinput`, `audio`, `files`) confined by `HostPolicy` (`System32` allowlist and virtual drives `G:\`, `T:\`, `Z:\`).
- **GPU Backend & Shader Recompiler (`crates/victory-gpu`, `crates/victory-shader`):** D3D12.X to host D3D12 translation, unified-memory coherence (`MEM_WRITE_WATCH`, `PAGE_READONLY` guards, multi-queue safe `retire`/`bury`, `KeptResource` `Arc`/COM retention), and AMD RDNA2 (GFX10) to DXIL Shader Model 6.6 recompilation (`wave64`->`wave32` adaptation, bindless descriptor tracking, BVH ray intersection emulation). Every `unsafe` block must satisfy `unsafe_op_in_unsafe_fn = "deny"` and preserve memory/COM lifetime invariants.
- **Strict Asset Policy (`docs/asset-policy.md`, `xtask`):** NEVER store, embed, or commit game executables, shaders, textures, frame captures, memory dumps, or proprietary data inside the repository (512 KiB file cap, 512-char contiguous encoded-run cap, and allowlisted text extensions enforced by `cargo xtask policy`).

## 2. Anti-Hallucination & Clarification
- NEVER guess or invent Win32/D3D12 COM signatures, GFX10 opcodes, DXIL intrinsics, `VICTORY_*` environment switches, or hardware performance metrics. Verify against actual files/docs when unsure, and tag any uncertain or empirically unverified runtime detail with `[INCERTEZA]`.
- If requirements or user preferences are ambiguous, ask the question in the output and wait for confirmation before implementing.

## 3. Testing & Verification
- For every new or edited feature, create/update unit tests in the modified crate and integration tests inside `tests/`, and run all workspace checks before finishing:
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo test --workspace --locked`
  - `cargo xtask policy`

## 4. Security & Documentation
- Apply strict security and isolation practices (`victory_core::ensure_outside_repo`, `HostPolicy` DLL/path confinement, checked bounds on binary/container parsers, safe `unsafe`/FFI boundaries, zero proprietary asset or PII path leakage). Read only the relevant `[SEC-*]` sections in `plans/plano-implementacao-blindagem-seguranca.md` when touching CLI/config, binary parsers, HLE/filesystem, or FFI/GPU memory boundaries.
- For **new features** (skip for minor bugfixes): copy `plans/documentacao/_template.md` to `plans/documentacao/<feature-slug>.md`, fill it concisely, and update root `README.md` and `description.md`.

## 5. Automated Git Commit
- Only after all Clippy checks, tests, and `cargo xtask policy` pass and the final diff is verified, stage the modified/created files and execute `git commit` locally using a clear Conventional Commit message in English (`feat:`, `fix:`, `chore:`, `docs:`, `refactor:`, `test:`).
- Do NOT execute `git push`, `git reset`, or force-push unless explicitly requested.
