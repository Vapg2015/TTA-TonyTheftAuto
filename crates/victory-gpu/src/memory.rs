//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`victory_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! The copies are the ones every other access uses ([`crate::shadow`]: a
//! title buffer's copy, or the 4 MiB window of memory outside buffers), so
//! a root view and a raw address reach the same host bytes. This module
//! keeps what a shader needs to find them:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one buffer for all lists, entries only ever go from empty to
//!   filled;
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the copies exist from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs; the
//!   addresses a dispatch is given as root views are made ready before it.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before a dispatch the host makes ready everything it can see
//! the dispatch name: the whole copy around each root view, around each
//! pair of root constants that is a title address and around each root
//! constant that is one in 256-byte units (the builder passes structures
//! all three ways), and the 4 MiB after each (a structure may cross a
//! window's end).
//! shortcut: what a stage reaches only through pointers it reads out of
//! memory (InitHeaders' table of structure addresses, LoadInstances'
//! instance records) is not made ready unless something else named it;
//! the fault count in the log says whether that happens. The whole answer
//! is the extent of the title's allocation around an address, which the
//! memory module of the layer knows and this one does not ask yet.
//!
//! shortcut: a copy that is numbered is kept for the rest of the run, and
//! there are at most [`MAX_COPIES_LIMIT`] of them. Every dispatch of a writing
//! or builder shader brings all numbered copies up to date; by default
//! (`VICTORY_BVH_RAW_WRITEBACK=0`), BVH builder writes remain GPU-only on the
//! host copies so ray-traversal shaders read them directly without CPU diffing
//! or relay copy-back across loose 4 MiB windows.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer).
/// `HostHeap::DYNAMIC` reserves 262,144 dynamic slots; 2,048 slots (<0.8%)
/// lets open-world streaming absorb new BVH/geometry cells without hitting a
/// hard cap.
pub const MAX_COPIES_LIMIT: u32 = 2047;
/// Default soft cap on numbered raw-memory copies (`VICTORY_MEMORY_MAX_COPIES`,
/// clamped to `1..=MAX_COPIES_LIMIT`): Round 6 hit the 960 cap on open-world
/// movement (`unmapped_title=173`); 1536 leaves generous streaming headroom
/// while [`DEFAULT_COMMIT_FLOOR_MIB`] still bounds OS commit usage.
pub const DEFAULT_MAX_COPIES: u32 = 1536;
/// Minimum Windows system commit headroom (in MiB) kept free before `memory.rs`
/// allocates brand-new raw-memory copies (`VICTORY_MEMORY_COMMIT_FLOOR_MB`; `0`
/// disables). Already-resident `Shadow` buffers (`shadow::existing`) bypass this
/// check because numbering them allocates 0 bytes of new OS commit.
pub const DEFAULT_COMMIT_FLOOR_MIB: u64 = 256;
/// Consecutive frames with zero missing committed title pages required before
/// fault-aware auto-quarantine graduates opted-in CPU copy-back
/// (`VICTORY_BVH_RAW_WRITEBACK=1`, `VICTORY_BVH_AUTO_QUARANTINE=0` disables).
pub const AUTO_QUARANTINE_CLEAN_FRAMES: u32 = 2;
/// Whether raw-memory BVH builder writes are copied back to CPU title memory by
/// default (`VICTORY_BVH_RAW_WRITEBACK=1` opts in). Default `false` keeps
/// dynamically built BVH structures GPU-only on host `Shadow` copies (consumed
/// GPU-to-GPU by `image_bvh*` ray-traversal shaders), avoiding both ~1.16 GB/f
/// CPU diffing across loose 4 MiB windows and delayed-relay writeback races
/// against reused/zeroed CPU title heap objects.
pub const DEFAULT_RAW_WRITEBACK: bool = false;
/// Maximum new raw-memory copies allocated from GPU fault readbacks in a
/// single frame: converges ~265 indirect-pointer pages within 2-3 frames so
/// the BVH builder does not spend prolonged frames with missing pages.
const MAX_FAULT_COPIES_PER_FRAME: usize = 128;
/// A window of memory outside buffers (`shadow.rs`).
const CELL: u64 = 4 << 20;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// Default maximum bytes pre-mapped around a single authoritative 40-bit title
/// address outside D3D12 buffers (`VICTORY_MEMORY_PREMAP_MB`, in MiB; `0`
/// reverts to the legacy 2-cell `[cell, cell + 4 MiB]` window).
pub const DEFAULT_PREMAP_MIB: u64 = 8;

/// Committed title memory allocations reported by the memory module
/// (`XMemVirtualAlloc` / physical-page views), stored as merged
/// non-overlapping `[start, end)` intervals so raw 40-bit pre-mapping never
/// calls kernel `VirtualQuery` on hot paths.
static ALLOCATIONS: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

/// Reserved title address ranges reported by `XMemVirtualAlloc(MEM_RESERVE)`.
/// Kept separate from [`ALLOCATIONS`] so `plan_premap_cells` only pre-maps
/// committed regions, while [`is_tracked_title`] still recognizes pages that
/// the title later commits inside a reservation via `kernel32!VirtualAlloc`.
static RESERVATIONS: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

fn interval_insert(table: &Mutex<BTreeMap<u64, u64>>, start: u64, len: u64) {
    if start == 0 || len == 0 {
        return;
    }
    let mut new_start = start;
    let mut new_end = start.saturating_add(len);
    let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((&k, &v)) = map.range(..=start).next_back()
        && v >= start
    {
        new_start = k;
        new_end = new_end.max(v);
        map.remove(&k);
    }
    let absorbed: Vec<(u64, u64)> = map
        .range(new_start..=new_end)
        .map(|(&k, &v)| (k, v))
        .collect();
    for (k, v) in absorbed {
        new_end = new_end.max(v);
        map.remove(&k);
    }
    map.insert(new_start, new_end);
}

fn interval_remove(table: &Mutex<BTreeMap<u64, u64>>, start: u64, len: u64) {
    if len == 0 {
        return;
    }
    let end = start.saturating_add(len);
    let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
    let mut hit: Vec<(u64, u64)> = Vec::new();
    if let Some((&k, &v)) = map.range(..start).next_back()
        && v > start
    {
        hit.push((k, v));
    }
    hit.extend(map.range(start..end).map(|(&k, &v)| (k, v)));
    for (k, v) in hit {
        map.remove(&k);
        if k < start {
            map.insert(k, start);
        }
        if v > end {
            map.insert(end, v);
        }
    }
}

fn interval_extent(table: &Mutex<BTreeMap<u64, u64>>, address: u64) -> Option<(u64, u64)> {
    let map = table.lock().unwrap_or_else(|e| e.into_inner());
    map.range(..=address)
        .next_back()
        .filter(|&(_, &end)| end > address)
        .map(|(&start, &end)| (start, end - start))
}

/// Records committed title memory `[start, start + len)` for raw-address
/// extent pre-mapping (merging adjacent or overlapping intervals).
pub fn title_memory_alloc(start: u64, len: u64) {
    interval_insert(&ALLOCATIONS, start, len);
}

/// Removes unmapped or freed title memory `[start, start + len)` from the
/// raw-address allocation table, splitting any containing interval cleanly.
pub fn title_memory_free(start: u64, len: u64) {
    interval_remove(&ALLOCATIONS, start, len);
}

/// Records a reserved title address range `[start, start + len)` from
/// `XMemVirtualAlloc(MEM_RESERVE)` so pages later committed inside it via
/// `kernel32!VirtualAlloc` are recognized as valid title memory once committed.
pub fn title_memory_reserve(start: u64, len: u64) {
    interval_insert(&RESERVATIONS, start, len);
}

/// Removes a released reservation range `[start, start + len)`.
pub fn title_memory_unreserve(start: u64, len: u64) {
    interval_remove(&RESERVATIONS, start, len);
}

/// Returns the containing `(start, len)` span for `address` from either
/// registered D3D12 title buffers or committed title memory allocations.
pub fn allocation_extent(address: u64) -> Option<(u64, u64)> {
    if let Some(span) = crate::shadow::extent(address) {
        return Some(span);
    }
    interval_extent(&ALLOCATIONS, address)
}

/// Returns whether `address` falls inside any tracked title D3D12 buffer,
/// committed XMem allocation, or XMem virtual reservation.
pub fn is_tracked_title(address: u64) -> bool {
    allocation_extent(address).is_some() || interval_extent(&RESERVATIONS, address).is_some()
}

fn premap_max_bytes() -> u64 {
    static MAX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let mib = std::env::var("VICTORY_MEMORY_PREMAP_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_PREMAP_MIB);
        mib.saturating_mul(1 << 20)
    })
}

fn max_copies() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let n = std::env::var("VICTORY_MEMORY_MAX_COPIES")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(DEFAULT_MAX_COPIES)
            .clamp(1, MAX_COPIES_LIMIT);
        n as usize
    })
}

fn commit_floor_bytes() -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FLOOR.get_or_init(|| {
        let mib = std::env::var("VICTORY_MEMORY_COMMIT_FLOOR_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_COMMIT_FLOOR_MIB);
        mib.saturating_mul(1 << 20)
    })
}

/// Pure check for whether `free_commit_bytes` leaves at least `floor_bytes`
/// of OS commit headroom (`floor_bytes == 0` disables the guard).
pub fn has_commit_headroom(free_commit_bytes: u64, floor_bytes: u64) -> bool {
    floor_bytes == 0 || free_commit_bytes >= floor_bytes
}

/// Pure policy deciding whether `memory::ready()` should bulk-refresh every
/// numbered copy on this command list.
///
/// While the BVH builder is active, builder/writing lists refresh all copies
/// once per list before building; read-only ray-traversal lists later in the
/// frame refresh only newly added or explicitly named copies, eliminating
/// ~8-10x/frame redundant `GetWriteWatch` scans (~8-14 GB/frame unchanged).
/// `VICTORY_MEMORY_REFRESH_ALL=1` forces bulk refresh on every list.
pub fn should_bulk_refresh(
    is_builder: bool,
    writes: bool,
    builder_active: bool,
    refresh_all_override: bool,
) -> bool {
    refresh_all_override || is_builder || writes || !builder_active
}

/// Pure policy deciding whether raw-memory GPU writes should be copied back to
/// title CPU memory on this frame.
///
/// By default (`raw_writeback_opt_in == false`, `VICTORY_BVH_RAW_WRITEBACK=0`),
/// BVH structures built by raw-memory shaders remain GPU-only on their host
/// `Shadow` copies (consumed GPU-to-GPU by `image_bvh*` ray-traversal shaders),
/// avoiding both ~1.16 GB/frame CPU diffing across loose 4 MiB windows and
/// delayed-relay writeback races against reused/zeroed CPU title heap objects.
///
/// When explicitly opted in (`VICTORY_BVH_RAW_WRITEBACK=1`), `auto_quarantine`
/// requires [`AUTO_QUARANTINE_CLEAN_FRAMES`] consecutive zero-fault frames,
/// healthy OS commit headroom (`!commit_low`), and spare copy-table capacity
/// (`!at_capacity`) before enabling CPU copy-back.
pub fn allow_raw_memory_writeback(
    requested_writes: bool,
    clean_frames: u32,
    commit_low: bool,
    at_capacity: bool,
    auto_quarantine: bool,
    raw_writeback_opt_in: bool,
) -> bool {
    requested_writes
        && raw_writeback_opt_in
        && (!auto_quarantine
            || (!commit_low && !at_capacity && clean_frames >= AUTO_QUARANTINE_CLEAN_FRAMES))
}

/// Pure policy deciding whether a committed page may be mapped into `memory.rs`
/// under a tracked scope:
/// - `speculative_constant == true`: requires strictly a registered D3D12
///   buffer or committed XMem allocation (`has_allocation_extent`), preventing
///   false-positive root constants inside giant virtual reservations from
///   consuming copy slots.
/// - `speculative_constant == false` (GPU fault readbacks): accepts any tracked
///   title allocation or virtual reservation (`is_tracked`).
pub fn allow_tracked_mapping(
    speculative_constant: bool,
    has_allocation_extent: bool,
    is_tracked: bool,
) -> bool {
    if speculative_constant {
        has_allocation_extent
    } else {
        is_tracked
    }
}

/// Pure policy deciding whether `memory::ready()` should scan root constants
/// speculatively (`(lo, hi)` pairs and `c << 8`) and pre-map neighboring 4 MiB
/// cells.
///
/// Only the BVH builder (`XboxBvhBuilder.dll`, `is_builder == true`) passes
/// raw BVH structure addresses in root constants; read-only ray-traversal
/// shaders (`image_bvh*`, `is_builder == false`) receive BVH pointers through
/// `USER_VIEW_ADDRESS` / `SLOT_VIEW_ADDRESSES`, while their root constants hold
/// camera/lighting parameters that otherwise match random committed CPU heaps
/// and burn ~350–400 permanent 4 MiB loose windows (~1.5 GB RAM + copy-cap
/// exhaustion within 54 s).
pub fn should_scan_speculative_constants(is_builder: bool) -> bool {
    is_builder
}

fn refresh_all_override() -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALL.get_or_init(|| {
        std::env::var_os("VICTORY_MEMORY_REFRESH_ALL").is_some_and(|v| v == "1")
    })
}

fn auto_quarantine_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_BVH_AUTO_QUARANTINE").is_none_or(|v| v != "0")
    })
}

fn raw_writeback_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if DEFAULT_RAW_WRITEBACK {
            std::env::var_os("VICTORY_BVH_RAW_WRITEBACK").is_none_or(|v| v != "0")
        } else {
            std::env::var_os("VICTORY_BVH_RAW_WRITEBACK").is_some_and(|v| v == "1")
        }
    })
}

/// Lock-free mirror of whether opted-in raw-memory CPU writeback has converged
/// with zero missing committed title pages, healthy commit headroom, and spare
/// copy-table capacity for [`AUTO_QUARANTINE_CLEAN_FRAMES`] frames.
static WRITEBACK_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether BVH builder CPU copy-back is currently held back on the GPU:
/// always `true` in default GPU-only BVH mode (`VICTORY_BVH_RAW_WRITEBACK=0`),
/// and `true` under opted-in writeback while fault-aware auto-quarantine is
/// still converging or at capacity.
pub(crate) fn auto_quarantined() -> bool {
    !raw_writeback_enabled()
        || (auto_quarantine_enabled()
            && !WRITEBACK_READY.load(std::sync::atomic::Ordering::Relaxed))
}

fn system_commit_left_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
    };
    // SAFETY: plain out-struct with `cb` initialized to its size.
    let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: valid pointer and byte size for `K32GetPerformanceInfo`.
    if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 {
        return None;
    }
    let free_pages = info.CommitLimit.saturating_sub(info.CommitTotal) as u64;
    Some(free_pages.saturating_mul(info.PageSize as u64))
}

/// Plans the 4 MiB cell base addresses to pre-map around `address` given an
/// optional containing allocation `(start, len)` and a per-address byte cap
/// `max_bytes` (`0` = legacy `[cell, cell + 4 MiB]` fallback).
///
/// When the containing allocation fits within `max_bytes`, every 4 MiB cell of
/// the allocation is pre-mapped (covering both backward header/table offsets
/// and forward node arrays in one shot). When the allocation is a larger pool
/// (for example a 1 GiB sub-allocated heap), a bounded `max_bytes` window
/// centered around `address` (1 cell behind + forward cells) is returned so
/// large pools never exhaust the [`MAX_COPIES_LIMIT`] directory limit.
pub fn plan_premap_cells(address: u64, alloc_span: Option<(u64, u64)>, max_bytes: u64) -> Vec<u64> {
    let max_addr = u64::from(MEMORY_PAGES - 1) * PAGE;
    if address >= max_addr {
        return Vec::new();
    }
    let addr_cell = address & !(CELL - 1);
    let legacy = || {
        let mut out = vec![addr_cell];
        let next = addr_cell.saturating_add(CELL);
        if next < max_addr {
            out.push(next);
        }
        out
    };
    if max_bytes == 0 {
        return legacy();
    }
    let Some((start, len)) = alloc_span else {
        return legacy();
    };
    if len == 0 {
        return legacy();
    }
    let end = start.saturating_add(len);
    if address < start || address >= end {
        return legacy();
    }
    let first_cell = start & !(CELL - 1);
    let last_cell = (end - 1) & !(CELL - 1);
    let max_cells = (max_bytes / CELL).max(2);
    let total_cells = ((last_cell - first_cell) / CELL) + 1;
    let (win_start, count) = if total_cells <= max_cells {
        (first_cell, total_cells)
    } else {
        let mut ws = addr_cell.saturating_sub(CELL).max(first_cell);
        let span = (max_cells - 1) * CELL;
        if ws.saturating_add(span) > last_cell {
            ws = last_cell.saturating_sub(span).max(first_cell);
        }
        let n = (((last_cell - ws) / CELL) + 1).min(max_cells);
        (ws, n)
    };
    (0..count)
        .map(|i| win_start + i * CELL)
        .filter(|&c| c < max_addr)
        .collect()
}

#[derive(Clone, Copy)]
enum MapSource {
    Root,
    Constant,
    Fault,
}

#[derive(Clone, Copy)]
enum TrackedScope {
    /// Authoritative dispatch root view / `USER_VIEW_ADDRESS`: any committed page.
    AnyCommitted,
    /// GPU fault readback: registered D3D12 buffer, committed XMem allocation,
    /// or XMem virtual reservation (`is_tracked_title`).
    TitleOrReserved,
    /// Speculative root constant: strictly a registered D3D12 buffer or
    /// committed XMem allocation (`allocation_extent`), not a giant reservation.
    StrictAllocation,
}

#[derive(Default)]
struct MapStats {
    from_root: u32,
    from_const: u32,
    from_fault: u32,
    rejected_uncommitted: u64,
    rejected_non_title: u64,
    first_rejected_non_title: Option<u64>,
    rejected_commit: u64,
}

struct Memory {
    /// Buffer, its mapping, its GPU address.
    directory: (ID3D12Resource, *mut u32, u64),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`.
    copies: Vec<Arc<Shadow>>,
    /// Per host view heap (by address): the first slot of its run, and how
    /// many copies have their view there.
    heaps: HashMap<usize, (u32, u32)>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
    /// True once commit headroom fell below `commit_floor_bytes()` this frame.
    commit_low: bool,
    /// Consecutive frames observed with zero missing committed title pages and
    /// healthy commit headroom (gates fault-aware auto-quarantine in Full Mode).
    clean_frames: u32,
    /// True once auto-quarantine has graduated to opted-in CPU writeback.
    writeback_live: bool,
    /// True once 0-fault convergence has been logged in default GPU-only mode.
    converged_logged: bool,
    /// True right after auto-quarantine graduates so the next writeback-enabled
    /// list forces a clean CPU -> copy + VRAM refresh of every numbered copy
    /// before declaring `gpu_writes`, purging any stale quarantined writes.
    resync_pending: bool,
    /// Copy attribution and guard counters for live diagnostics.
    stats: MapStats,
}

// SAFETY: the mappings are of buffers the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let make = |dwords: u64, what: &str| {
            let (buffer, data) = host.shared_buffer(dwords * 4)?;
            crate::host::name(&buffer, || format!("title memory by address: {what}"));
            // SAFETY: a fresh mapping of at least that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, data.cast::<u32>(), gpu))
        };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: make(u64::from(MEMORY_PAGES) * 2, "directory")?,
            faults: make(u64::from(MEMORY_FAULTS), "faults")?,
            copies: Vec::new(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            commit_low: false,
            clean_frames: 0,
            writeback_live: false,
            converged_logged: false,
            resync_pending: false,
            stats: MapStats::default(),
        })
    }

    /// Gives the page of `address` its copy, if it has none and the memory
    /// is the title's. Returns `true` if a brand-new copy slot was added.
    fn map(&mut self, address: u64, scope: TrackedScope, source: MapSource) -> bool {
        let page = address / PAGE;
        // The last entry stays empty: addresses past the directory read it.
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return false;
        }
        // SAFETY: inside the directory's mapping.
        let entry = unsafe { self.directory.1.add(page as usize * 2) };
        // SAFETY: as above.
        if unsafe { entry.read() } != 0 {
            return false;
        }
        let start = page * PAGE;
        // A shader's pointer, or a constant taken for an address, may be
        // anything: only memory the title has.
        if self.refused.contains(&page) {
            return false;
        }
        // Reject uncommitted pages first so null-derived / unmapped addresses
        // are accounted separately from committed non-title host memory.
        if !crate::texture::committed(start as *const u8, PAGE as usize) {
            self.refused.insert(page);
            self.stats.rejected_uncommitted += 1;
            return false;
        }
        // Speculative root constants require a strict registered buffer or
        // committed XMem allocation; genuine GPU faults also accept committed
        // pages inside XMem virtual reservations.
        let allowed = match scope {
            TrackedScope::AnyCommitted => true,
            TrackedScope::StrictAllocation => {
                allow_tracked_mapping(true, allocation_extent(start).is_some(), false)
            }
            TrackedScope::TitleOrReserved => {
                allow_tracked_mapping(false, false, is_tracked_title(start))
            }
        };
        if !allowed {
            self.refused.insert(page);
            self.stats.rejected_non_title += 1;
            self.stats.first_rejected_non_title.get_or_insert(start);
            return false;
        }
        // Check copy cap first, then prefer an already-allocated `Shadow`
        // (0 bytes of new OS commit, bypassing the commit-headroom brake).
        // Only check Windows commit headroom BEFORE calling `shadow::find`
        // when a brand-new host buffer or 4 MiB loose window would be created.
        let limit = max_copies();
        if self.copies.len() >= limit {
            WRITEBACK_READY.store(false, std::sync::atomic::Ordering::Relaxed);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    limit,
                    from_root = self.stats.from_root,
                    from_const = self.stats.from_const,
                    from_fault = self.stats.from_fault,
                    rejected_non_title = self.stats.rejected_non_title,
                    "title memory by address: copy limit reached (VICTORY_MEMORY_MAX_COPIES); further raw pages read zeros"
                );
            });
            return false;
        }
        // The copy a root view at that address would get; a buffer that
        // ends inside the page is passed over for what holds all of it.
        let whole = |s: &Arc<Shadow>| s.offset_in(start).is_some_and(|_| s.left(start) >= PAGE);
        let shadow = if let Some(s) = crate::shadow::existing(start, 1)
            .filter(whole)
            .or_else(|| crate::shadow::existing(start, PAGE).filter(whole))
        {
            s
        } else {
            let floor = commit_floor_bytes();
            if floor > 0
                && (self.commit_low
                    || system_commit_left_bytes()
                        .is_some_and(|left| !has_commit_headroom(left, floor)))
            {
                self.commit_low = true;
                self.clean_frames = 0;
                WRITEBACK_READY.store(false, std::sync::atomic::Ordering::Relaxed);
                self.stats.rejected_commit += 1;
                static ONCE_COMMIT: std::sync::Once = std::sync::Once::new();
                ONCE_COMMIT.call_once(|| {
                    tracing::warn!(
                        copies = self.copies.len(),
                        floor_mib = floor >> 20,
                        from_root = self.stats.from_root,
                        from_const = self.stats.from_const,
                        from_fault = self.stats.from_fault,
                        rejected_non_title = self.stats.rejected_non_title,
                        "title memory by address: pausing new raw-memory copies to preserve Windows commit headroom (VICTORY_MEMORY_COMMIT_FLOOR_MB)"
                    );
                });
                return false;
            }
            let Some(s) = crate::shadow::find(start, 1)
                .filter(whole)
                .or_else(|| crate::shadow::find(start, PAGE).filter(whole))
            else {
                return false;
            };
            s
        };
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return false;
        }
        let mut added = false;
        let n = match self.copies.iter().position(|c| Arc::ptr_eq(c, &shadow)) {
            Some(n) => n,
            None if self.copies.len() < limit => {
                self.copies.push(shadow.clone());
                added = true;
                match source {
                    MapSource::Root => self.stats.from_root += 1,
                    MapSource::Constant => self.stats.from_const += 1,
                    MapSource::Fault => self.stats.from_fault += 1,
                }
                let n = self.copies.len() - 1;
                // Every page the copy holds whole, not only the one asked
                // for: a structure is more than 64 KiB.
                // shortcut: a page of a title buffer inside this one that
                // has a copy of its own is given this copy too.
                let (first, len) = shadow.span();
                let is_window = shadow.is_window();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    // Do not stamp a 4 MiB loose window over pages belonging to a
                    // registered D3D12 title buffer, which owns its own `Shadow`
                    // copy and must not be aliased to a separate loose window.
                    if !is_window || at == start || crate::shadow::extent(at).is_none() {
                        // SAFETY: inside the directory's mapping.
                        let other = unsafe { self.directory.1.add((at / PAGE) as usize * 2) };
                        // SAFETY: as above; the offset first, as below.
                        unsafe {
                            if other.read() == 0 {
                                other.add(1).write_volatile((at - first) as u32);
                                other.write_volatile(n as u32 + 1);
                            }
                        }
                    }
                    at += PAGE;
                }
                n
            }
            None => return false,
        };
        let offset = shadow.offset_in(start).unwrap_or(0);
        // The offset first: a shader that sees the number sees it too.
        // SAFETY: inside the directory's mapping.
        unsafe {
            entry.add(1).write_volatile(offset as u32);
            entry.write_volatile(n as u32 + 1);
        }
        added
    }

    /// Looks up the already-mapped copy index (`0..copies.len()`) for `address`.
    fn copy_of(&self, address: u64) -> Option<usize> {
        let page = address / PAGE;
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return None;
        }
        // SAFETY: inside the directory's mapping.
        let copy = unsafe { self.directory.1.add(page as usize * 2).read() };
        copy.checked_sub(1).map(|n| n as usize)
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self, had_prev_frame: bool) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing,
            // a number missed now is written again next frame.
            let at = unsafe { self.faults.1.add(i) };
            // SAFETY: as above.
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(page);
                // SAFETY: as above.
                unsafe { at.write_volatile(0) };
            }
        }
        let limit = max_copies();
        let mut added = 0usize;
        let mut unmapped_title = 0usize;
        for &page in &pages {
            let start = u64::from(page) * PAGE;
            if added < MAX_FAULT_COPIES_PER_FRAME
                && !self.commit_low
                && self.copies.len() < limit
            {
                if self.map(start, TrackedScope::TitleOrReserved, MapSource::Fault) {
                    added += 1;
                    unmapped_title += 1;
                } else if self.copy_of(start).is_none()
                    && crate::texture::committed(start as *const u8, PAGE as usize)
                    && is_tracked_title(start)
                {
                    unmapped_title += 1;
                }
            } else if self.copy_of(start).is_none()
                && crate::texture::committed(start as *const u8, PAGE as usize)
                && is_tracked_title(start)
            {
                unmapped_title += 1;
            }
        }
        let at_capacity = self.copies.len() >= limit;
        if had_prev_frame {
            if unmapped_title > 0 || self.commit_low || at_capacity {
                if self.writeback_live && auto_quarantine_enabled() {
                    tracing::warn!(
                        unmapped_title,
                        copies = self.copies.len(),
                        limit,
                        commit_low = self.commit_low,
                        at_capacity,
                        "title memory by address: re-engaging fault-aware auto-quarantine until missing title pages map"
                    );
                    self.writeback_live = false;
                }
                self.clean_frames = 0;
            } else {
                self.clean_frames = self.clean_frames.saturating_add(1);
                if !raw_writeback_enabled() {
                    if !self.converged_logged && self.clean_frames >= AUTO_QUARANTINE_CLEAN_FRAMES {
                        self.converged_logged = true;
                        tracing::info!(
                            copies = self.copies.len(),
                            limit,
                            clean_frames = self.clean_frames,
                            from_root = self.stats.from_root,
                            from_const = self.stats.from_const,
                            from_fault = self.stats.from_fault,
                            rejected_non_title = self.stats.rejected_non_title,
                            "title memory by address: converged with 0 missing title pages (GPU-only BVH mode; set VICTORY_BVH_RAW_WRITEBACK=1 to opt into CPU writeback)"
                        );
                    }
                } else if !self.writeback_live
                    && self.clean_frames >= AUTO_QUARANTINE_CLEAN_FRAMES
                    && auto_quarantine_enabled()
                {
                    self.writeback_live = true;
                    // Purge any quarantined warmup GPU writes from every numbered
                    // copy (PC RAM + VRAM) before the first writeback-enabled
                    // submission diffs or copies them back to live title memory.
                    for shadow in &self.copies {
                        shadow.invalidate_for_resync();
                    }
                    self.resync_pending = true;
                    tracing::info!(
                        copies = self.copies.len(),
                        limit,
                        clean_frames = self.clean_frames,
                        "title memory by address: converged with 0 missing title pages; auto-quarantine released for opted-in CPU writeback (resyncing copies from clean title memory)"
                    );
                }
            }
            WRITEBACK_READY.store(
                raw_writeback_enabled()
                    && !self.commit_low
                    && !at_capacity
                    && self.clean_frames >= AUTO_QUARANTINE_CLEAN_FRAMES,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        if !pages.is_empty() {
            // Each is an access that read 0 or was dropped.
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50 {
                tracing::warn!(
                    pages = pages.len(),
                    added,
                    unmapped_title,
                    copies = self.copies.len(),
                    from_root = self.stats.from_root,
                    from_const = self.stats.from_const,
                    from_fault = self.stats.from_fault,
                    rejected_uncommitted = self.stats.rejected_uncommitted,
                    rejected_non_title = self.stats.rejected_non_title,
                    first_non_title = format_args!("{:#x}", self.stats.first_rejected_non_title.unwrap_or(0)),
                    rejected_commit = self.stats.rejected_commit,
                    first = format_args!("{:#x}", u64::from(pages[0]) * PAGE),
                    "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); the copies are made now"
                );
            }
        }
    }

    /// Authoritative dispatch address (`Root::View` or `USER_VIEW_ADDRESS`):
    /// a registered D3D12 title buffer maps its whole `Shadow` in one copy;
    /// loose title memory pre-maps its bounded extent (`plan_premap_cells`)
    /// only when `premap_neighbors` is `true` (BVH builder dispatches), while
    /// ray-traversal dispatches map only the single containing cell so CBVs do
    /// not pin speculative neighboring 4 MiB windows.
    fn name(&mut self, address: u64, premap_neighbors: bool) {
        if crate::shadow::extent(address).is_some() {
            let _ = self.map(address, TrackedScope::AnyCommitted, MapSource::Root);
            return;
        }
        let _ = self.map(address, TrackedScope::AnyCommitted, MapSource::Root);
        if !premap_neighbors || self.copies.len() >= max_copies() || self.commit_low {
            return;
        }
        let addr_cell = address & !(CELL - 1);
        let cells = plan_premap_cells(address, allocation_extent(address), premap_max_bytes());
        for cell in cells {
            if self.copies.len() >= max_copies() || self.commit_low {
                break;
            }
            if cell != addr_cell {
                let _ = self.map(cell, TrackedScope::AnyCommitted, MapSource::Root);
            }
        }
    }

    /// Speculative address extracted from root constants: only mapped if it
    /// falls inside a registered D3D12 buffer or committed XMem allocation
    /// (excluding broad virtual reservations so false-positive constants never
    /// burn copy slots; genuine shader reads inside reservations are mapped on
    /// demand by [`Self::take_faults`]).
    fn name_speculative(&mut self, address: u64) {
        let _ = self.map(address, TrackedScope::StrictAllocation, MapSource::Constant);
    }
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name gets its copies (`addresses`: its root views;
/// `constants`: its root constants, see the module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted (and, with opted-in `VICTORY_BVH_RAW_WRITEBACK=1` + `writes`,
/// copied back after). None if the host cannot hold it; the draw is then
/// dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
    is_builder: bool,
) -> Option<Ready> {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        let had_prev_frame = m.frame != u64::MAX;
        m.frame = frame;
        m.refused.clear();
        m.commit_low = false;
        m.take_faults(had_prev_frame);
    }
    let numbered = m.copies.len();
    let resync_now = m.resync_pending && (writes || is_builder) && raw_writeback_enabled();
    if resync_now {
        m.resync_pending = false;
    }
    let bulk_refresh = resync_now
        || should_bulk_refresh(
            is_builder,
            writes,
            crate::pipeline::builder_active(),
            refresh_all_override(),
        );
    let scan_constants = should_scan_speculative_constants(is_builder);
    let mut touched = Vec::new();
    for &address in addresses {
        m.name(address, scan_constants);
        if !bulk_refresh && let Some(n) = m.copy_of(address) {
            touched.push(n);
        }
    }
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units. Only the BVH builder passes raw structure
    // addresses in root constants; skipping traversal root constants prevents
    // camera/lighting floats from pinning hundreds of permanent 4 MiB windows.
    if scan_constants {
        for (i, &c) in constants.iter().enumerate() {
            if let Some(&high) = constants.get(i + 1)
                && (1..=0xFF).contains(&high)
                && c >= 0x1_0000
            {
                let addr = u64::from(c) | u64::from(high) << 32;
                m.name_speculative(addr);
                if !bulk_refresh && let Some(n) = m.copy_of(addr) {
                    touched.push(n);
                }
            }
            if c >= 0x0100_0000 {
                let addr = u64::from(c) << 8;
                m.name_speculative(addr);
                if !bulk_refresh && let Some(n) = m.copy_of(addr) {
                    touched.push(n);
                }
            }
        }
    }
    let effective_writes = allow_raw_memory_writeback(
        writes,
        m.clean_frames,
        m.commit_low,
        m.copies.len() >= max_copies(),
        auto_quarantine_enabled(),
        raw_writeback_enabled(),
    );
    let key = std::ptr::from_ref(heap) as usize;
    let (base, made) = match m.heaps.get(&key) {
        Some(&run) => run,
        None => {
            // Held for the heap's life: not given back with a list's slots.
            let base = heap.dynamic(MAX_COPIES_LIMIT + 1)?;
            heap.null_raw_uav_at(base);
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
    }
    m.heaps.insert(key, (base, m.copies.len() as u32));
    // Once per list, and for copies numbered since: the builder alone
    // dispatches hundreds of times a frame. Read-only traversal lists skip
    // bulk-refreshing all 384-640 BVH copies already refreshed by the builder
    // lists, refreshing only newly added and explicitly named copies.
    const READ: usize = usize::MAX - 0x6d;
    const WRITE: usize = usize::MAX - 0x6e;
    let first_read = list.first_use(READ);
    let first_write = effective_writes && list.first_use(WRITE);
    if bulk_refresh {
        for (n, shadow) in m.copies.iter().enumerate() {
            let (start, len) = shadow.span();
            if resync_now || first_read || n >= numbered {
                shadow.refresh(list, start, len);
            }
            if effective_writes && (first_write || n >= numbered) {
                shadow.gpu_writes(list, start, len);
            }
        }
    } else {
        for shadow in &m.copies[numbered..] {
            let (start, len) = shadow.span();
            shadow.refresh(list, start, len);
        }
        touched.sort_unstable();
        touched.dedup();
        for n in touched {
            if n < numbered {
                let (start, len) = m.copies[n].span();
                m.copies[n].refresh(list, start, len);
            }
        }
    }
    if first_read {
        list.keep(&m.directory.0);
        list.keep(&m.faults.0);
    }
    Some(Ready {
        directory: m.directory.2,
        faults: m.faults.2,
        base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn plan_premap_maps_full_allocation_when_within_cap() {
        let start = 0x10_0000_0000u64;
        let len = 12 * MIB;
        let cells = plan_premap_cells(start + 9 * MIB + 0x1234, Some((start, len)), 16 * MIB);
        assert_eq!(cells, vec![start, start + 4 * MIB, start + 8 * MIB]);
    }

    #[test]
    fn plan_premap_centers_window_inside_large_pool() {
        let start = 0x18_0000_0000u64;
        let len = 1024 * MIB;
        // Pointer 32 MiB inside a 1 GiB pool: 1 cell behind + cell + 2 cells forward = 16 MiB.
        let cells = plan_premap_cells(start + 32 * MIB + 0x80, Some((start, len)), 16 * MIB);
        assert_eq!(
            cells,
            vec![
                start + 28 * MIB,
                start + 32 * MIB,
                start + 36 * MIB,
                start + 40 * MIB,
            ]
        );
        // Near pool start: clamped to pool start.
        let at_start = plan_premap_cells(start + 0x40, Some((start, len)), 16 * MIB);
        assert_eq!(
            at_start,
            vec![start, start + 4 * MIB, start + 8 * MIB, start + 12 * MIB]
        );
        // Near pool end: clamped to pool tail.
        let at_end = plan_premap_cells(start + len - 0x40, Some((start, len)), 16 * MIB);
        assert_eq!(
            at_end,
            vec![
                start + 1008 * MIB,
                start + 1012 * MIB,
                start + 1016 * MIB,
                start + 1020 * MIB,
            ]
        );
    }

    #[test]
    fn plan_premap_falls_back_to_legacy_two_cells_when_unknown_or_disabled() {
        let addr = 0x1_0040_1234u64;
        assert_eq!(
            plan_premap_cells(addr, None, 16 * MIB),
            vec![0x1_0040_0000, 0x1_0080_0000]
        );
        assert_eq!(
            plan_premap_cells(addr, Some((0x1_0000_0000, 32 * MIB)), 0),
            vec![0x1_0040_0000, 0x1_0080_0000]
        );
    }

    #[test]
    fn allocation_table_merges_adjacent_and_splits_freed_ranges() {
        // High synthetic test range that never collides with real process allocations.
        let base = 0x7e_0000_0000u64;
        title_memory_free(base, 32 * MIB);
        title_memory_alloc(base, 4 * MIB);
        title_memory_alloc(base + 4 * MIB, 8 * MIB);
        assert_eq!(allocation_extent(base + 6 * MIB), Some((base, 12 * MIB)));
        // Free the middle 4 MiB chunk: splits into [0..4M) and [8M..12M).
        title_memory_free(base + 4 * MIB, 4 * MIB);
        assert_eq!(allocation_extent(base + MIB), Some((base, 4 * MIB)));
        assert_eq!(allocation_extent(base + 5 * MIB), None);
        assert_eq!(
            allocation_extent(base + 9 * MIB),
            Some((base + 8 * MIB, 4 * MIB))
        );
        title_memory_free(base, 12 * MIB);
        assert_eq!(allocation_extent(base), None);

        // Reservations track reserved ranges for `is_tracked_title` without
        // polluting `allocation_extent` (so uncommitted pools are not pre-mapped).
        let res_base = 0x7c_0000_0000u64;
        title_memory_unreserve(res_base, 16 * MIB);
        assert!(!is_tracked_title(res_base + MIB));
        title_memory_reserve(res_base, 16 * MIB);
        assert_eq!(allocation_extent(res_base + MIB), None);
        assert!(is_tracked_title(res_base + MIB));
        title_memory_unreserve(res_base, 16 * MIB);
        assert!(!is_tracked_title(res_base + MIB));
    }

    #[test]
    fn commit_headroom_guard_respects_floor_and_zero_disable() {
        let floor = DEFAULT_COMMIT_FLOOR_MIB * MIB;
        assert_eq!(DEFAULT_PREMAP_MIB, 8);
        assert_eq!(MAX_COPIES_LIMIT, 2047);
        assert_eq!(DEFAULT_MAX_COPIES, 1536);
        assert_eq!(DEFAULT_COMMIT_FLOOR_MIB, 256);
        const { assert!(!DEFAULT_RAW_WRITEBACK) };
        assert!(has_commit_headroom(floor, floor));
        assert!(has_commit_headroom(552 * MIB, floor));
        assert!(!has_commit_headroom(floor - 1, floor));
        assert!(!has_commit_headroom(128 * MIB, floor));
        assert!(has_commit_headroom(0, 0));
        // Lookup of an unmapped address must never allocate or panic.
        assert!(crate::shadow::existing(0x7d_0000_0000, PAGE).is_none());
    }

    #[test]
    fn bulk_refresh_and_auto_quarantine_policies_gate_traversal_and_faulted_frames() {
        // Read-only traversal skips bulk refresh while BVH builder is active,
        // unless legacy override is requested.
        assert!(!should_bulk_refresh(false, false, true, false));
        assert!(should_bulk_refresh(false, false, true, true));
        // Builder, writers, and builder-off sessions still bulk refresh.
        assert!(should_bulk_refresh(true, false, true, false));
        assert!(should_bulk_refresh(false, true, true, false));
        assert!(should_bulk_refresh(false, false, false, false));

        // Default GPU-only BVH mode (`raw_writeback_opt_in = false`) never
        // copies raw-memory BVH writes back to CPU title memory.
        assert!(!allow_raw_memory_writeback(
            true,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            false,
            false,
            true,
            false,
        ));
        assert!(!allow_raw_memory_writeback(
            true,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            false,
            false,
            false,
            false,
        ));

        // Opt-in writeback (`VICTORY_BVH_RAW_WRITEBACK=1`) waits for clean
        // frames, healthy commit headroom, AND spare copy-table capacity.
        assert!(!allow_raw_memory_writeback(true, 0, false, false, true, true));
        assert!(!allow_raw_memory_writeback(true, 1, false, false, true, true));
        assert!(allow_raw_memory_writeback(
            true,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            false,
            false,
            true,
            true,
        ));
        assert!(!allow_raw_memory_writeback(
            true,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            true,
            false,
            true,
            true,
        ));
        assert!(!allow_raw_memory_writeback(
            true,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            false,
            true,
            true,
            true,
        ));
        assert!(!allow_raw_memory_writeback(
            false,
            AUTO_QUARANTINE_CLEAN_FRAMES,
            false,
            false,
            true,
            true,
        ));
        assert!(allow_raw_memory_writeback(true, 0, true, true, false, true));

        // Speculative root constants require strict allocation extents (rejecting
        // broad reservations), while GPU fault readbacks accept reservations too.
        assert!(!allow_tracked_mapping(true, false, true));
        assert!(allow_tracked_mapping(true, true, true));
        assert!(allow_tracked_mapping(false, false, true));
        assert!(!allow_tracked_mapping(false, false, false));

        // Only BVH builder dispatches scan root constants speculatively and
        // pre-map neighboring 4 MiB loose cells.
        assert!(should_scan_speculative_constants(true));
        assert!(!should_scan_speculative_constants(false));
    }
}
