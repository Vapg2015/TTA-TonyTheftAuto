# Security Hardening Plan (Rust Edition 2024 / Windows x86-64 / Direct3D 12)

> **Agent Instruction:** Read only the section(s) matching the layer you are modifying (`[SEC-GLOBAL]`, `[SEC-CLI-LOADER]`, `[SEC-HLE-FS]`, `[SEC-GPU-SHADER]`). Never bypass these rules.

---

## [SEC-GLOBAL] Asset Policy, Config Isolation & Dependency Integrity
- **Zero Proprietary Assets (`docs/asset-policy.md`):** Never commit, hardcode, or embed game binaries, shader blobs, textures, audio dumps, screenshots, or long hex/base64 runs (>512 chars) into source files, fixtures, or diagnostic logs. Always verify with `cargo xtask policy`.
- **Workspace & Path Isolation:** Keep `victory.toml` gitignored and `victory.example.toml` sanitized. Enforce `victory_core::ensure_outside_repo` on `game_dir`, `cache_dir`, and `data_dir` so runtime data never writes inside `.victory-root`.
- **PII & Diagnostic Hygiene:** Redact local Windows usernames, absolute user profile paths, and environment secrets from committed diagnostic logs (`diagnostics/`) and error reports, keeping diagnostic files under the 512 KiB repository policy limit.
- **Dependencies:** Keep crate versions pinned in workspace `Cargo.toml` and `Cargo.lock` (`--locked` in CI). Do not add unmaintained, network-fetching, or unsafe crates when standard workspace dependencies suffice.

---

## [SEC-CLI-LOADER] CLI, Config & PE32+ Loader (`apps/victory`, `victory-core`, `victory-pe`, `victory-loader`)
- **Input & Config Validation:** Validate all CLI arguments via `clap` derive types and deserialize `victory.toml` / `VICTORY_*` environment switches with explicit bounds and safe fallback defaults.
- **Safe Binary Parsing:** Use checked arithmetic (`checked_add`, `checked_mul`) and slice `.get(...)` bounds checks across all PE32+, COFF, TLS, relocation, and `.lib` parsers (`victory-pe`). Never cast untrusted file offsets to raw pointers without verifying buffer length and alignment.
- **Scoped VEH & Memory Patching:** Restrict Vectored Exception Handlers (`console_insn.rs` and page-guard handlers) strictly to verified module code ranges and tracked title memory views; never swallow unrelated `STATUS_ACCESS_VIOLATION` faults from host or system threads.

---

## [SEC-HLE-FS] Xbox System HLE & Virtual Filesystem (`victory-hle`)
- **Host DLL Confinement (`HostPolicy`):** Resolve passthrough Windows imports strictly from `System32` / trusted Windows API sets using explicit flags (preventing DLL hijacking from the working directory or `game_dir`).
- **Virtual Drive Traversal Prevention:** Normalize and confine virtual console paths (`G:\` read-only game package, `T:\` temporary scratch, `Z:\` persistent title storage) so relative segments (`..`), alternate data streams, or symlink/junction escapes cannot read or write outside their configured host directories; enforce read-only access on `G:\`.
- **No Shell Interpolation:** Never invoke `cmd.exe` or `powershell.exe` with external strings from runtime code.

---

## [SEC-GPU-SHADER] D3D12 Memory Lifetimes & Shader Recompiler (`victory-gpu`, `victory-shader`, `victory-formats`)
- **FFI & `unsafe` Hygiene:** Respect workspace `unsafe_op_in_unsafe_fn = "deny"` and document `// SAFETY:` invariants on every `unsafe` Win32/D3D12 COM call, raw pointer slice, and page-mapping operation.
- **Multi-Queue COM & Heap Lifetime Safety:** Retain resources referenced by in-flight command lists, descriptor heaps, render targets, and swapchain presents via `KeptResource` / `Arc`, and defer underlying `ID3D12Resource` / `ID3D12Heap` drops through `host::retire()` across direct and `queue2` copy fence watermarks to prevent use-after-free and GPU device loss.
- **Bounded Shader & Container Decoding:** Validate magic bytes, header sizes, compression ratios, and loop bounds when decoding `SGD5`, DXBC/XDAT, GFX10 ISA binaries, BCPack textures, and XMA2/Opus audio streams so malformed data returns a clean `Result::Err` rather than panicking or exhausting host RAM/VRAM.
