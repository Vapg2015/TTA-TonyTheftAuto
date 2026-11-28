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
//! shortcut: copies whose backing title memory has been completely unmapped
//! (such as streamed-out cutscene pools) are reclaimed and their copy slots
//! recycled once every in-flight GPU submission that could reference the old
//! descriptor has completed (`CopySlotPool` + `crate::host::can_bury`). There
//! are at most [`MAX_COPIES_LIMIT`] active copies at once. Every dispatch of a
//! writing or builder shader brings all numbered copies up to date; by default
//! (`VICTORY_BVH_RAW_WRITEBACK=0`), BVH builder writes remain GPU-only on the
//! host copies so ray-traversal shaders read them directly without CPU diffing
//! or relay copy-back across loose 4 MiB windows.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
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
/// Default soft cap on active numbered raw-memory copies
/// (`VICTORY_MEMORY_MAX_COPIES`, clamped to `1..=MAX_COPIES_LIMIT`):
/// 896 active copies caps worst-case loose 4 MiB window pinning to ~3.5 GiB
/// (preventing 99% RAM + swap saturation on 32 GiB hosts), while unmapped
/// loose-window reclamation (`CopySlotPool`) recycles streamed-out cutscene
/// slots so gameplay streaming retains ample headroom.
pub const DEFAULT_MAX_COPIES: u32 = 896;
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

/// Set whenever title memory is freed/unmapped so `memory.rs` prompts an
/// unmapped loose-window reclamation pass on the next frame without acquiring
/// `MEMORY`'s lock inside HLE memory hooks.
static UNMAPPED_HINT: AtomicBool = AtomicBool::new(false);

/// Removes unmapped or freed title memory `[start, start + len)` from the
/// raw-address allocation table, splitting any containing interval cleanly.
pub fn title_memory_free(start: u64, len: u64) {
    interval_remove(&ALLOCATIONS, start, len);
    if len > 0 {
        UNMAPPED_HINT.store(true, Ordering::Relaxed);
    }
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

/// Pure policy deciding whether `draw.rs::memory_ready()` should pre-map
/// `Root::View` CBV/SRV/UAV addresses into `memory.rs`.
///
/// The BVH builder (`is_builder == true`) passes raw BVH structure addresses
/// via `Root::View`; read-only ray-traversal shaders (`image_bvh*`,
/// `is_builder == false`) receive BVH addresses through `USER_VIEW_ADDRESS`
/// and `SLOT_VIEW_ADDRESSES`, whereas their `Root::View` bindings are normal
/// camera/lighting CBVs that otherwise pin hundreds of unrelated 4 MiB loose
/// windows (~2 GiB RAM) into `memory.rs`.
pub fn should_premap_root_views(is_builder: bool) -> bool {
    is_builder
}

/// GPU-watermark-gated slot pool for `memory.rs` raw-memory copy indices
/// (`0..MAX_COPIES_LIMIT`).
///
/// Reclaimed slots wait in `retired` until every direct-queue submission and
/// copy-queue job active when their directory entries were zeroed has finished
/// (`crate::host::can_bury`), guaranteeing no in-flight shader can ever observe
/// a newly bound buffer in a recycled descriptor slot.
#[derive(Debug, Default)]
pub struct CopySlotPool {
    len: usize,
    active: usize,
    slot_gen: Vec<u64>,
    revision: u64,
    free: Vec<usize>,
    retired: Vec<(usize, (u64, u64, u64))>,
}

impl CopySlotPool {
    /// Creates an empty slot pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of currently occupied copy slots.
    pub fn active(&self) -> usize {
        self.active
    }

    /// High-water backing length (`slots.len()`).
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no slots have ever been allocated.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Monotonic revision incremented on every slot population or retirement.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Generation counter for `slot` (0 if out of range).
    pub fn slot_gen(&self, slot: usize) -> u64 {
        self.slot_gen.get(slot).copied().unwrap_or(0)
    }

    /// Number of retired slots still waiting for GPU watermarks to pass.
    pub fn pending_retired(&self) -> usize {
        self.retired.len()
    }

    /// Moves every retired slot whose GPU watermarks `mark` have completed
    /// under `done` into the reusable free list. Returns how many slots became
    /// reusable.
    pub fn drain_buried(&mut self, done: (u64, u64, u64)) -> usize {
        if self.retired.is_empty() {
            return 0;
        }
        let before = self.free.len();
        let mut keep = Vec::with_capacity(self.retired.len());
        for (slot, mark) in self.retired.drain(..) {
            if crate::host::can_bury(mark, done) {
                self.free.push(slot);
            } else {
                keep.push((slot, mark));
            }
        }
        self.retired = keep;
        self.free.len() - before
    }

    /// Allocates a copy slot while keeping `active <= limit` and backing slot
    /// indices strictly below [`MAX_COPIES_LIMIT`], preferring a recycled free
    /// slot over growing the high-water table. Returns `None` if
    /// `active >= limit` or all `MAX_COPIES_LIMIT` slots are occupied/retired
    /// in flight.
    pub fn allocate(&mut self, limit: usize) -> Option<usize> {
        let cap = limit.min(MAX_COPIES_LIMIT as usize);
        if self.active >= cap {
            return None;
        }
        if let Some(slot) = self.free.pop() {
            self.active += 1;
            self.slot_gen[slot] = self.slot_gen[slot].wrapping_add(1);
            self.revision = self.revision.wrapping_add(1);
            return Some(slot);
        }
        if self.len < MAX_COPIES_LIMIT as usize {
            let slot = self.len;
            self.len += 1;
            self.active += 1;
            self.slot_gen.push(1);
            self.revision = self.revision.wrapping_add(1);
            return Some(slot);
        }
        None
    }

    /// Marks `slot` empty and queues it behind GPU watermarks `mark` before it
    /// may be reused by [`Self::allocate`].
    pub fn retire(&mut self, slot: usize, mark: (u64, u64, u64)) {
        if slot >= self.len {
            return;
        }
        self.active = self.active.saturating_sub(1);
        self.slot_gen[slot] = self.slot_gen[slot].wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        self.retired.push((slot, mark));
    }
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
    reclaimed: u64,
    reused: u64,
}

struct HeapSlots {
    base: u32,
    revision: u64,
    synced_gen: Vec<u64>,
}

struct Memory {
    /// Buffer, its mapping, its GPU address.
    directory: (ID3D12Resource, *mut u32, u64),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]` (`None` once reclaimed and retired).
    copies: Vec<Option<Arc<Shadow>>>,
    /// GPU-watermark-gated slot occupancy and recycling pool matching `copies`.
    pool: CopySlotPool,
    /// Per host view heap (by address): its dynamic descriptor run and
    /// per-slot generation mirror for incremental UAV/null syncing.
    heaps: HashMap<usize, HeapSlots>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Last frame on which unmapped-window reclamation scanned `copies`.
    last_reclaim_frame: u64,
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

/// The copy numbers (`Shadow::id`) of every active copy numbered for
/// raw-address access: the ones a structure-builder dispatch can write on the
/// card. Diagnostics only (`crate::host::NUMBERED_FETCHED`).
pub(crate) fn numbered_ids() -> std::collections::HashSet<u64> {
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or_else(Default::default, |m| {
        m.copies.iter().flatten().map(|s| s.id()).collect()
    })
}

/// Every active numbered raw-memory copy backed by VRAM (`Shadow::carded`):
/// used by `Host::card_before` to re-hash `card.before` behind quarantined
/// `SLOT_MEMORY` writer lists so raw GPU-only BVH writes never leak through
/// stale card hashes into subsequent normal `CHECK LIST` copy-backs.
pub(crate) fn carded_copies() -> Vec<Arc<Shadow>> {
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or_else(Vec::new, |m| {
        m.copies
            .iter()
            .flatten()
            .filter(|s| s.carded())
            .cloned()
            .collect()
    })
}

/// Periodic sweep entry point (`host.rs::sweep`): promotes buried retired slots
/// and reclaims any loose 4 MiB windows (or released title buffers) whose
/// backing title memory has been completely unmapped, allowing
/// `shadow::let_go_idle` to free their host buffers back to Windows.
pub(crate) fn reclaim_unmapped() {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = guard.as_mut() else {
        return;
    };
    let _ = m.reclaim_unmapped();
}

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
            pool: CopySlotPool::new(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            last_reclaim_frame: 0,
            refused: Default::default(),
            commit_low: false,
            clean_frames: 0,
            writeback_live: false,
            converged_logged: false,
            resync_pending: false,
            stats: MapStats::default(),
        })
    }

    /// Reclaims any numbered loose 4 MiB window (or released title buffer)
    /// whose entire title-memory span is now unmapped (`mapped_bytes == 0`),
    /// zeroes its directory entries, retires its `Arc<Shadow>`, and queues its
    /// copy slot behind current GPU watermarks for safe reuse.
    fn reclaim_unmapped(&mut self) -> usize {
        self.pool.drain_buried(crate::host::completed_retire_mark());
        let mark = crate::host::current_retire_mark();
        let mut reclaimed_now = 0usize;
        for n in 0..self.copies.len() {
            let Some(shadow) = self.copies[n].as_ref() else {
                continue;
            };
            let (first, len) = shadow.span();
            let candidate = shadow.is_window()
                || crate::shadow::existing(first, 1)
                    .is_none_or(|cur| !Arc::ptr_eq(&cur, shadow));
            if !candidate {
                continue;
            }
            if crate::texture::mapped_bytes(first as *const u8, len as usize) != 0 {
                continue;
            }
            // Clear the directory copy number to 0 FIRST so any concurrent GPU
            // shader lookup routes to slot 0 (null UAV) immediately.
            let id = n as u32 + 1;
            let mut at = first.next_multiple_of(PAGE);
            while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                // SAFETY: inside the directory's mapping.
                let entry = unsafe { self.directory.1.add((at / PAGE) as usize * 2) };
                // SAFETY: as above; write copy_id = 0 first, then offset = 0.
                unsafe {
                    if entry.read() == id {
                        entry.write_volatile(0);
                        entry.add(1).write_volatile(0);
                    }
                }
                at += PAGE;
            }
            if let Some(old) = self.copies[n].take() {
                crate::host::retire(old);
            }
            self.pool.retire(n, mark);
            self.stats.reclaimed += 1;
            reclaimed_now += 1;
        }
        if reclaimed_now > 0 {
            static LOGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let k = LOGS.fetch_add(1, Ordering::Relaxed) + 1;
            if k <= 20 || k.is_power_of_two() {
                tracing::info!(
                    reclaimed_now,
                    reclaimed_total = self.stats.reclaimed,
                    reused_total = self.stats.reused,
                    active = self.pool.active(),
                    pending_retired = self.pool.pending_retired(),
                    "title memory by address: reclaimed unmapped raw-memory copies and queued their slots for reuse"
                );
            }
        }
        reclaimed_now
    }

    /// Gives the page of `address` its copy, if it has none and the memory
    /// is the title's. Returns `Some(slot)` if a brand-new copy slot was
    /// populated for `shadow`.
    fn map(&mut self, address: u64, scope: TrackedScope, source: MapSource) -> Option<usize> {
        let page = address / PAGE;
        // The last entry stays empty: addresses past the directory read it.
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return None;
        }
        // SAFETY: inside the directory's mapping.
        let entry = unsafe { self.directory.1.add(page as usize * 2) };
        // SAFETY: as above.
        if unsafe { entry.read() } != 0 {
            return None;
        }
        let start = page * PAGE;
        // A shader's pointer, or a constant taken for an address, may be
        // anything: only memory the title has.
        if self.refused.contains(&page) {
            return None;
        }
        // Reject uncommitted pages first so null-derived / unmapped addresses
        // are accounted separately from committed non-title host memory.
        if !crate::texture::committed(start as *const u8, PAGE as usize) {
            self.refused.insert(page);
            self.stats.rejected_uncommitted += 1;
            return None;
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
            return None;
        }
        // Check copy cap first (draining buried slots and reclaiming unmapped
        // windows on demand before hitting the limit), then prefer an already-
        // allocated `Shadow` (0 bytes of new OS commit, bypassing the commit-
        // headroom brake).
        let limit = max_copies();
        if self.pool.active() >= limit {
            self.pool.drain_buried(crate::host::completed_retire_mark());
            if self.pool.active() >= limit {
                self.reclaim_unmapped();
                self.pool.drain_buried(crate::host::completed_retire_mark());
            }
        }
        if self.pool.active() >= limit {
            WRITEBACK_READY.store(false, Ordering::Relaxed);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    limit,
                    active = self.pool.active(),
                    pending_retired = self.pool.pending_retired(),
                    reclaimed = self.stats.reclaimed,
                    reused = self.stats.reused,
                    from_root = self.stats.from_root,
                    from_const = self.stats.from_const,
                    from_fault = self.stats.from_fault,
                    rejected_non_title = self.stats.rejected_non_title,
                    "title memory by address: copy limit reached (VICTORY_MEMORY_MAX_COPIES); further raw pages read zeros"
                );
            });
            return None;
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
                WRITEBACK_READY.store(false, Ordering::Relaxed);
                self.stats.rejected_commit += 1;
                static ONCE_COMMIT: std::sync::Once = std::sync::Once::new();
                ONCE_COMMIT.call_once(|| {
                    tracing::warn!(
                        copies = self.pool.active(),
                        floor_mib = floor >> 20,
                        from_root = self.stats.from_root,
                        from_const = self.stats.from_const,
                        from_fault = self.stats.from_fault,
                        rejected_non_title = self.stats.rejected_non_title,
                        "title memory by address: pausing new raw-memory copies to preserve Windows commit headroom (VICTORY_MEMORY_COMMIT_FLOOR_MB)"
                    );
                });
                return None;
            }
            crate::shadow::find(start, 1)
                .filter(whole)
                .or_else(|| crate::shadow::find(start, PAGE).filter(whole))?
        };
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        let mut added_slot = None;
        let existing_slot = self
            .copies
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &shadow)));
        let n = match existing_slot {
            Some(n) => n,
            None => {
                let n = self.pool.allocate(limit)?;
                if n == self.copies.len() {
                    self.copies.push(Some(shadow.clone()));
                } else {
                    self.copies[n] = Some(shadow.clone());
                    self.stats.reused += 1;
                }
                added_slot = Some(n);
                match source {
                    MapSource::Root => self.stats.from_root += 1,
                    MapSource::Constant => self.stats.from_const += 1,
                    MapSource::Fault => self.stats.from_fault += 1,
                }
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
        };
        let offset = shadow.offset_in(start).unwrap_or(0);
        // The offset first: a shader that sees the number sees it too.
        // SAFETY: inside the directory's mapping.
        unsafe {
            entry.add(1).write_volatile(offset as u32);
            entry.write_volatile(n as u32 + 1);
        }
        added_slot
    }

    /// Looks up the already-mapped active copy index (`0..copies.len()`) for `address`.
    fn copy_of(&self, address: u64) -> Option<usize> {
        let page = address / PAGE;
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return None;
        }
        // SAFETY: inside the directory's mapping.
        let copy = unsafe { self.directory.1.add(page as usize * 2).read() };
        let n = copy.checked_sub(1)? as usize;
        self.copies.get(n).is_some_and(Option::is_some).then_some(n)
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self, had_prev_frame: bool, added_slots: &mut Vec<usize>) {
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
                && self.pool.active() < limit
            {
                if let Some(slot) = self.map(start, TrackedScope::TitleOrReserved, MapSource::Fault) {
                    added_slots.push(slot);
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
        let active = self.pool.active();
        let at_capacity = active >= limit;
        if had_prev_frame {
            if unmapped_title > 0 || self.commit_low || at_capacity {
                if self.writeback_live && auto_quarantine_enabled() {
                    tracing::warn!(
                        unmapped_title,
                        copies = active,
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
                            copies = active,
                            limit,
                            clean_frames = self.clean_frames,
                            from_root = self.stats.from_root,
                            from_const = self.stats.from_const,
                            from_fault = self.stats.from_fault,
                            reclaimed = self.stats.reclaimed,
                            reused = self.stats.reused,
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
                    for shadow in self.copies.iter().flatten() {
                        shadow.invalidate_for_resync();
                    }
                    self.resync_pending = true;
                    tracing::info!(
                        copies = active,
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
                Ordering::Relaxed,
            );
        }
        if !pages.is_empty() {
            // Each is an access that read 0 or was dropped.
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 50 {
                tracing::warn!(
                    pages = pages.len(),
                    added,
                    unmapped_title,
                    copies = active,
                    reclaimed = self.stats.reclaimed,
                    reused = self.stats.reused,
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
    fn name(&mut self, address: u64, premap_neighbors: bool, added_slots: &mut Vec<usize>) {
        if crate::shadow::extent(address).is_some() {
            if let Some(slot) = self.map(address, TrackedScope::AnyCommitted, MapSource::Root) {
                added_slots.push(slot);
            }
            return;
        }
        if let Some(slot) = self.map(address, TrackedScope::AnyCommitted, MapSource::Root) {
            added_slots.push(slot);
        }
        if !premap_neighbors || self.pool.active() >= max_copies() || self.commit_low {
            return;
        }
        let addr_cell = address & !(CELL - 1);
        let cells = plan_premap_cells(address, allocation_extent(address), premap_max_bytes());
        for cell in cells {
            if self.pool.active() >= max_copies() || self.commit_low {
                break;
            }
            if cell != addr_cell
                && let Some(slot) = self.map(cell, TrackedScope::AnyCommitted, MapSource::Root)
            {
                added_slots.push(slot);
            }
        }
    }

    /// Speculative address extracted from root constants: only mapped if it
    /// falls inside a registered D3D12 buffer or committed XMem allocation
    /// (excluding broad virtual reservations so false-positive constants never
    /// burn copy slots; genuine shader reads inside reservations are mapped on
    /// demand by [`Self::take_faults`]).
    fn name_speculative(&mut self, address: u64, added_slots: &mut Vec<usize>) {
        if let Some(slot) = self.map(address, TrackedScope::StrictAllocation, MapSource::Constant) {
            added_slots.push(slot);
        }
    }
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name gets its copies (`addresses`: its root views /
/// `USER_VIEW_ADDRESS` entries; `constants`: its root constants, see the
/// module), every numbered copy has its view in `heap`'s run and is brought
/// up to date when `list` is submitted (and, with opted-in
/// `VICTORY_BVH_RAW_WRITEBACK=1` + `writes`, copied back after). When
/// `raw_stores` is true and writeback is held back on the GPU
/// (`!effective_writes`), marks `list` for post-dispatch `card.before`
/// re-hashing so quarantined raw writes to VRAM buffers never leak into later
/// normal `CHECK LIST` copy-backs. None if the host cannot hold it; the draw
/// is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
    raw_stores: bool,
    is_builder: bool,
) -> Option<Ready> {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    let mut added_slots = Vec::new();
    if m.frame != frame {
        let had_prev_frame = m.frame != u64::MAX;
        m.frame = frame;
        m.refused.clear();
        m.commit_low = false;
        m.pool.drain_buried(crate::host::completed_retire_mark());
        if UNMAPPED_HINT.swap(false, Ordering::Relaxed)
            || frame >= m.last_reclaim_frame.saturating_add(30)
            || m.pool.active() * 8 >= max_copies() * 7
        {
            m.reclaim_unmapped();
            m.last_reclaim_frame = frame;
        }
        m.take_faults(had_prev_frame, &mut added_slots);
    }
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
        m.name(address, scan_constants, &mut added_slots);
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
                m.name_speculative(addr, &mut added_slots);
                if !bulk_refresh && let Some(n) = m.copy_of(addr) {
                    touched.push(n);
                }
            }
            if c >= 0x0100_0000 {
                let addr = u64::from(c) << 8;
                m.name_speculative(addr, &mut added_slots);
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
        m.pool.active() >= max_copies(),
        auto_quarantine_enabled(),
        raw_writeback_enabled(),
    );
    let key = std::ptr::from_ref(heap) as usize;
    let binding = match m.heaps.entry(key) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
        std::collections::hash_map::Entry::Vacant(e) => {
            // Held for the heap's life: not given back with a list's slots.
            let base = heap.dynamic(MAX_COPIES_LIMIT + 1)?;
            heap.null_raw_uav_at(base);
            e.insert(HeapSlots {
                base,
                revision: u64::MAX,
                synced_gen: Vec::new(),
            })
        }
    };
    let base = binding.base;
    let rev = m.pool.revision();
    if binding.revision != rev {
        if binding.synced_gen.len() < m.copies.len() {
            binding.synced_gen.resize(m.copies.len(), 0);
        }
        for (n, synced) in binding.synced_gen.iter_mut().enumerate().take(m.copies.len()) {
            let slot_gen = m.pool.slot_gen(n);
            if *synced != slot_gen {
                match &m.copies[n] {
                    Some(shadow) => {
                        let (_, len) = shadow.span();
                        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
                    }
                    None => {
                        heap.null_raw_uav_at(base + 1 + n as u32);
                    }
                }
                *synced = slot_gen;
            }
        }
        binding.revision = rev;
    }
    // Once per list, and for copies numbered since: the builder alone
    // dispatches hundreds of times a frame. Read-only traversal lists skip
    // bulk-refreshing all BVH copies already refreshed by the builder lists,
    // refreshing only newly added and explicitly named copies.
    const READ: usize = usize::MAX - 0x6d;
    const WRITE: usize = usize::MAX - 0x6e;
    let first_read = list.first_use(READ);
    let first_write = effective_writes && list.first_use(WRITE);
    if raw_stores && !effective_writes {
        list.note_quarantined_raw_write();
    }
    if bulk_refresh {
        for (n, slot) in m.copies.iter().enumerate() {
            let Some(shadow) = slot.as_ref() else {
                continue;
            };
            let newly_added = added_slots.contains(&n);
            let (start, len) = shadow.span();
            if resync_now || first_read || newly_added {
                shadow.refresh(list, start, len);
            }
            if effective_writes && (first_write || newly_added) {
                shadow.gpu_writes(list, start, len);
            }
        }
    } else {
        touched.extend(added_slots);
        touched.sort_unstable();
        touched.dedup();
        for n in touched {
            if let Some(Some(shadow)) = m.copies.get(n) {
                let (start, len) = shadow.span();
                shadow.refresh(list, start, len);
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
        assert_eq!(DEFAULT_MAX_COPIES, 896);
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

        // Only BVH builder dispatches scan root constants speculatively,
        // pre-map `Root::View` addresses, and pre-map neighboring 4 MiB cells.
        assert!(should_scan_speculative_constants(true));
        assert!(!should_scan_speculative_constants(false));
        assert!(should_premap_root_views(true));
        assert!(!should_premap_root_views(false));
    }

    #[test]
    fn copy_slot_pool_retires_behind_gpu_watermarks_and_reuses_slots() {
        let mut pool = CopySlotPool::new();
        assert!(pool.is_empty());
        assert_eq!(pool.allocate(2), Some(0));
        assert_eq!(pool.allocate(2), Some(1));
        // Soft cap reached: refuses a third active copy.
        assert_eq!(pool.allocate(2), None);
        assert_eq!(pool.active(), 2);
        let gen0_before = pool.slot_gen(0);

        // Retire slot 0 at GPU watermark (direct=5, up=2, down=3): active drops
        // to 1 immediately, slot 0's generation bumps so heaps null its UAV,
        // and slot 0 is held out of reuse until all three queues pass mark.
        pool.retire(0, (5, 2, 3));
        assert_eq!(pool.active(), 1);
        assert_eq!(pool.pending_retired(), 1);
        assert!(pool.slot_gen(0) > gen0_before);
        // Not buried yet (down queue behind): cannot reuse slot 0, so allocates
        // fresh backing slot 2 while still honoring active <= 2.
        assert_eq!(pool.drain_buried((5, 2, 2)), 0);
        assert_eq!(pool.allocate(2), Some(2));
        assert_eq!(pool.active(), 2);
        assert_eq!(pool.allocate(2), None);

        // Once GPU queues complete (5, 2, 3), slot 0 becomes reusable after
        // another slot frees active capacity.
        assert_eq!(pool.drain_buried((5, 2, 3)), 1);
        assert_eq!(pool.pending_retired(), 0);
        pool.retire(1, (6, 2, 3));
        assert_eq!(pool.allocate(2), Some(0));
        assert_eq!(pool.active(), 2);
        assert_eq!(pool.len(), 3);
    }
}
