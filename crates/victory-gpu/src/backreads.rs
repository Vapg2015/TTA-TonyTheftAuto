//! Copy-back observation (`VICTORY_BACK_READS`) and adaptive selective
//! copy-back (`VICTORY_SELECTIVE_BACK`, off by default).
//!
//! What shaders wrote is fetched from the card and merged into title
//! memory after every submission (`Shadow::card_merge_relay`,
//! `Shadow::relay_merge`), 41 to 59 MB a frame in the first room, whether
//! or not anything reads those bytes there afterwards. This module counts,
//! per frame and per host copy, what happens to each stored 64 KiB page of
//! title memory between one store and the next: which reader of ours took
//! it, whether the title wrote it, and (for view memory stored through a
//! view of our own) whether ANYTHING touched it through the title's
//! addresses.
//!
//! The touch is seen without changing a byte or a protection. After the
//! store the 4 KiB pages of the stored stretch are taken out of the
//! process's working set at every title address that shows them
//! (`VirtualUnlock` of pages that are not locked: the documented way, as
//! `crate::pipeline::library::trim` does for the pipeline file). The bytes
//! stay in physical memory (our own view of the section holds the same
//! pages valid). The next access through a title address, by the title, by
//! a reader of ours or by the kernel on someone's behalf, is a soft fault
//! that Windows resolves by itself and that puts the page back in the
//! working set, where `QueryWorkingSetEx` shows it. Nothing faults into a
//! handler, a kernel call that reads or writes the page succeeds as
//! before, a read-only guard stays read-only and still takes the title's
//! writes.
//!
//! ## `VICTORY_BACK_READS` (diagnostics telemetry)
//! Values: `1` counts only (stores, readers of ours, title writes; no
//! page leaves the working set); `2` also looks at one page in [`SAMPLE`];
//! `alt` is twenty seconds of `2` and twenty of `1` in turn.
//!
//! ## `VICTORY_SELECTIVE_BACK` (adaptive selective copy-back)
//! Values: `1` enables adaptive skipping of GPU->CPU copy-back for
//! card-resident non-overlapping buffers (`len >= VICTORY_SELECTIVE_BACK_MIN_KB`,
//! default 64 KiB) that complete `VICTORY_SELECTIVE_BACK_LOOKS` (default 32)
//! clean `own == true` observations across at least
//! `VICTORY_SELECTIVE_BACK_FRAMES` (default 16) distinct frames with zero
//! CPU reads, zero CPU writes, and zero external layer readers.
//! `alt` alternates twenty seconds on / twenty seconds off for A/B testing.
//! Any subsequent CPU write, layer read (`CopyBufferRegion` / `REFRESH_OTHER`),
//! overlapping buffer registration, or working-set read sentinel hit
//! immediately demotes the buffer back to `AlwaysCopyBack`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::watch::PAGE;

const KERNEL_PAGE: usize = 4096;
/// One stored page in this many is looked at (`VICTORY_BACK_READS=2|alt`).
const SAMPLE: u64 = 8;
/// A stored page not stored again within this many frames is closed.
const KEEP: u64 = 8;
/// Frames between two summary lines; the buffers' table follows every
/// eighth of them.
const EVERY: f64 = 256.0;
/// Maximum sentinel stretches kept per `GpuOnly` buffer for periodic
/// late-CPU-read detection.
const MAX_SENTINEL_PAGES: usize = 64;

/// Readers of ours, as bits of `Seen::layer`.
pub(crate) const MERGE: u8 = 0;
pub(crate) const REFRESH: u8 = 1;
pub(crate) const REFRESH_OTHER: u8 = 2;
pub(crate) const UNDER: u8 = 3;
pub(crate) const TITLE_COPY: u8 = 4;
const STORE: u8 = 5;
const OTHER: u8 = 6;
const WHO: usize = 7;

/// Bitmask of layer readers that prove an external consumer (another host copy,
/// title `CopyBufferRegion`/`Fill`, unhooked read, or old-style store) read the
/// buffer's title memory.
const EXTERNAL_LAYER_MASK: u8 =
    (1 << REFRESH_OTHER) | (1 << UNDER) | (1 << TITLE_COPY) | (1 << STORE) | (1 << OTHER);

/// Copy-back policy for a card-resident host copy (`Shadow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BackPolicy {
    /// Collecting working-set and reader observations before deciding.
    Observing = 0,
    /// Confirmed GPU-private: copy-back skipped while `VICTORY_SELECTIVE_BACK` is active.
    GpuOnly = 1,
    /// Confirmed externally read/written or ineligible: copy-back stays enabled permanently.
    AlwaysCopyBack = 2,
}

pub(crate) const POLICY_OBSERVING: u8 = BackPolicy::Observing as u8;
pub(crate) const POLICY_GPU_ONLY: u8 = BackPolicy::GpuOnly as u8;
pub(crate) const POLICY_ALWAYS_COPY_BACK: u8 = BackPolicy::AlwaysCopyBack as u8;

/// Outcome of one ended store observation fed into [`SelectiveDecision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackObservation {
    /// Probed via an `own == true` view with no CPU read, no CPU write, and no
    /// external layer reader.
    CleanOwn { frame: u64 },
    /// Store could not be verified (non-view memory or concurrent remap).
    Unverified,
    /// External touch observed (CPU read, CPU write, other copy, or title copy).
    ExternalTouch,
}

/// Deterministic per-buffer state machine governing selective copy-back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectiveDecision {
    policy: BackPolicy,
    clean_looks: u32,
    clean_frames: u32,
    last_clean_frame: Option<u64>,
    promote_looks: u32,
    promote_frames: u32,
}

impl SelectiveDecision {
    /// Creates a new decision tracker requiring `promote_looks` clean verified
    /// probes across at least `promote_frames` distinct frames before promotion.
    pub fn new(promote_looks: u32, promote_frames: u32) -> Self {
        Self {
            policy: BackPolicy::Observing,
            clean_looks: 0,
            clean_frames: 0,
            last_clean_frame: None,
            promote_looks: promote_looks.max(1),
            promote_frames: promote_frames.max(1),
        }
    }

    /// Creates a tracker pinned permanently to [`BackPolicy::AlwaysCopyBack`].
    pub fn always_copy_back() -> Self {
        Self {
            policy: BackPolicy::AlwaysCopyBack,
            clean_looks: 0,
            clean_frames: 0,
            last_clean_frame: None,
            promote_looks: 1,
            promote_frames: 1,
        }
    }

    pub fn policy(&self) -> BackPolicy {
        self.policy
    }

    pub fn clean_looks(&self) -> u32 {
        self.clean_looks
    }

    pub fn clean_frames(&self) -> u32 {
        self.clean_frames
    }

    /// Feeds one observation and returns the updated policy.
    pub fn observe(&mut self, observation: BackObservation) -> BackPolicy {
        if self.policy == BackPolicy::AlwaysCopyBack {
            return BackPolicy::AlwaysCopyBack;
        }
        match observation {
            BackObservation::ExternalTouch => {
                self.policy = BackPolicy::AlwaysCopyBack;
            }
            BackObservation::Unverified => {}
            BackObservation::CleanOwn { frame } => {
                if self.policy == BackPolicy::Observing {
                    self.clean_looks = self.clean_looks.saturating_add(1);
                    if self.last_clean_frame != Some(frame) {
                        self.clean_frames = self.clean_frames.saturating_add(1);
                        self.last_clean_frame = Some(frame);
                    }
                    if self.clean_looks >= self.promote_looks
                        && self.clean_frames >= self.promote_frames
                    {
                        self.policy = BackPolicy::GpuOnly;
                    }
                }
            }
        }
        self.policy
    }

    /// Permanently demotes this buffer back to [`BackPolicy::AlwaysCopyBack`].
    /// Returns `true` if the buffer was previously [`BackPolicy::GpuOnly`].
    pub fn demote(&mut self) -> bool {
        let was_gpu_only = self.policy == BackPolicy::GpuOnly;
        self.policy = BackPolicy::AlwaysCopyBack;
        was_gpu_only
    }
}

/// 0 off, 1 counted only, 2 with looks, 3 in turn.
fn setting() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_BACK_READS").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        Ok("alt") => 3,
        _ => 0,
    })
}

/// `VICTORY_SELECTIVE_BACK`: 0 off, 1 on, 2 alternating 20s on/off.
fn selective_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_SELECTIVE_BACK").as_deref().map(str::trim) {
            Ok("1") => 1,
            Ok("alt") => 2,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(
                min_kb = selective_min_bytes() >> 10,
                looks = selective_promote_looks(),
                frames = selective_promote_frames(),
                "adaptive selective copy-back enabled (VICTORY_SELECTIVE_BACK={}; alt: 20s on/off)",
                if mode == 1 { "1" } else { "alt" }
            );
        }
        mode
    })
}

/// Minimum title buffer size (bytes) eligible for selective copy-back
/// (`VICTORY_SELECTIVE_BACK_MIN_KB`, default 64 KiB). Small counters/fences
/// below this floor always stay copied back.
pub(crate) fn selective_min_bytes() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_SELECTIVE_BACK_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(64 << 10, |kb| kb.clamp(4, 1 << 20) << 10)
    })
}

fn selective_promote_looks() -> u32 {
    static LOOKS: OnceLock<u32> = OnceLock::new();
    *LOOKS.get_or_init(|| {
        std::env::var("VICTORY_SELECTIVE_BACK_LOOKS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(32, |n| n.clamp(4, 1024))
    })
}

fn selective_promote_frames() -> u32 {
    static FRAMES: OnceLock<u32> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        std::env::var("VICTORY_SELECTIVE_BACK_FRAMES")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(16, |n| n.clamp(2, 256))
    })
}

/// Whether `VICTORY_SELECTIVE_BACK` is configured at all.
pub(crate) fn selective_enabled() -> bool {
    selective_mode() != 0
}

/// Whether `VICTORY_SELECTIVE_BACK` is actively skipping `GpuOnly` copy-backs
/// right now (always true for `=1`, toggles every 20s for `=alt`).
pub(crate) fn selective_active() -> bool {
    match selective_mode() {
        0 => false,
        1 => true,
        _ => {
            static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
            let on = (EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20) % 2 == 1;
            static LAST: AtomicU8 = AtomicU8::new(2);
            if LAST.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
                tracing::info!(
                    "selective copy-back of confirmed GPU-only buffers from now (VICTORY_SELECTIVE_BACK=alt): {}",
                    if on { "ON" } else { "off, copying everything back" }
                );
            }
            on
        }
    }
}

/// Counters for `VICTORY_SELECTIVE_BACK` telemetry:
/// `[0] skipped_steps, [1] skipped_bytes, [2] promoted, [3] demoted_read,
///  [4] demoted_write, [5] demoted_layer, [6] demoted_overlap`.
static SELECTIVE_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn note_skipped(bytes: u64) {
    SELECTIVE_STATS[0].fetch_add(1, Ordering::Relaxed);
    SELECTIVE_STATS[1].fetch_add(bytes, Ordering::Relaxed);
}

/// Whether anything is counted or observed at all.
pub(crate) fn on() -> bool {
    setting() != 0 || selective_mode() != 0
}

/// Whether stored pages are looked at for `VICTORY_BACK_READS` telemetry.
fn looking() -> bool {
    match setting() {
        2 => true,
        3 => {
            static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
            let on = (EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20) % 2 == 1;
            static LAST: AtomicU8 = AtomicU8::new(2);
            if LAST.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
                tracing::info!(
                    "pages that came back are looked at for a touch from now (VICTORY_BACK_READS=alt): {}",
                    if on { "ON" } else { "off, counted only" }
                );
            }
            on
        }
        _ => false,
    }
}

/// Whether `page` is one of the pages looked at in `frame`: one in
/// [`SAMPLE`] by its number, another set every 512 frames.
fn sampled(page: usize, frame: u64) -> bool {
    ((page as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) % SAMPLE == (frame / 512) % SAMPLE
}

/// Sums, of one host copy or of all.
#[derive(Default, Clone, Copy)]
struct Tally {
    stores: u64,
    bytes: u64,
    own: u64,
    own_bytes: u64,
    pages: u64,
    again: u64,
    ended: u64,
    who: [u64; WHO],
    clean: u64,
    written: u64,
    trimmed: u64,
    looked: u64,
    untouched: u64,
    untouched_bytes: u64,
    wrote: u64,
    ours: u64,
    other: u64,
    other_bytes: u64,
    small: [u64; 2],
    late: u64,
    remapped: u64,
    busy: u64,
}

/// A stored page, from its store to the next one.
struct Seen {
    id: u64,
    copy: (u64, u64),
    page: usize,
    frame: u64,
    bytes: u64,
    from: usize,
    to: usize,
    shown: Vec<usize>,
    open: bool,
    own: bool,
    trimmed: bool,
    clean: bool,
    stamp: u64,
    layer: u8,
}

/// One trimmed stretch kept to watch a `GpuOnly` buffer for late CPU reads.
#[derive(Clone)]
struct SentinelStretch {
    page: usize,
    from: usize,
    to: usize,
    shown: Vec<usize>,
}

/// Per-buffer selective copy-back state.
struct SelectiveEntry {
    start: u64,
    len: u64,
    policy: Arc<AtomicU8>,
    decision: SelectiveDecision,
    sentinels: Vec<SentinelStretch>,
    sentinel_pages: HashSet<usize>,
    /// Set when newly promoted to `GpuOnly`; trimmed once on the next `line()`
    /// outside the state mutex before working-set sentinel checks begin.
    needs_trim: bool,
}

/// What an ended store was found to be.
struct Judged {
    written: bool,
    /// 4 KiB pages touched, asked about.
    looked: Option<(u32, u32)>,
    busy: bool,
}

#[derive(Default)]
struct State {
    seen: HashMap<usize, Seen>,
    names: HashMap<usize, usize>,
    buffers: HashMap<(u64, u64), Tally>,
    selective: HashMap<u64, SelectiveEntry>,
    /// Title 64 KiB page number -> `GpuOnly` copy ids covering that page, for
    /// instant demotion on external layer reads (`touched()`).
    gpu_only_pages: HashMap<usize, Vec<u64>>,
    since: Tally,
    all: Tally,
    frames: f64,
    lines: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A bit per title page number (its low 18 bits): set while the page may
/// be a seen one or belong to a `GpuOnly` buffer. Checked lock-free first.
const BITS: usize = 1 << 18;
static TRACKED: [AtomicU64; BITS / 64] = [const { AtomicU64::new(0) }; BITS / 64];

fn bit(page: usize) -> (usize, u64) {
    let b = page & (BITS - 1);
    (b / 64, 1u64 << (b % 64))
}

fn mark(page: usize) {
    let (word, b) = bit(page);
    TRACKED[word].fetch_or(b, Ordering::Relaxed);
}

fn marked(page: usize) -> bool {
    let (word, b) = bit(page);
    TRACKED[word].load(Ordering::Relaxed) & b != 0
}

thread_local! {
    static AS: Cell<(u8, u64)> = const { Cell::new((OTHER, 0)) };
}

pub(crate) struct Scope((u8, u64));

impl Drop for Scope {
    fn drop(&mut self) {
        AS.with(|a| a.set(self.0));
    }
}

pub(crate) fn reading_as(who: u8, copy: u64) -> Option<Scope> {
    if !on() {
        return None;
    }
    Some(Scope(AS.with(|a| a.replace((who, copy)))))
}

/// Registers a newly created card-resident title buffer with the selective
/// copy-back tracker. Buffers smaller than [`selective_min_bytes`] or
/// overlapping another registered buffer are pinned to `AlwaysCopyBack`.
pub(crate) fn register_selective(
    id: u64,
    start: u64,
    len: u64,
    policy: Arc<AtomicU8>,
    overlapping: bool,
) {
    if !selective_enabled() {
        return;
    }
    let eligible = !overlapping && len >= selective_min_bytes();
    let decision = if eligible {
        policy.store(POLICY_OBSERVING, Ordering::Release);
        SelectiveDecision::new(selective_promote_looks(), selective_promote_frames())
    } else {
        policy.store(POLICY_ALWAYS_COPY_BACK, Ordering::Release);
        SelectiveDecision::always_copy_back()
    };
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    s.selective.insert(
        id,
        SelectiveEntry {
            start,
            len,
            policy,
            decision,
            sentinels: Vec::new(),
            sentinel_pages: HashSet::new(),
            needs_trim: false,
        },
    );
}

/// Removes a dropped `Shadow` from the selective copy-back tracker.
pub(crate) fn unregister_selective(id: u64) {
    if !selective_enabled() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    if let Some(entry) = s.selective.remove(&id) {
        remove_gpu_only_pages(s, id, entry.start, entry.len);
    }
}

/// Reason a `GpuOnly` buffer was demoted back to `AlwaysCopyBack`.
#[derive(Clone, Copy)]
pub(crate) enum DemoteReason {
    CpuRead,
    CpuWrite,
    LayerRead,
    Overlap,
}

/// Permanently demotes buffer `id` to `AlwaysCopyBack`.
pub(crate) fn demote_selective(id: u64, reason: DemoteReason) {
    if !selective_enabled() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    demote_entry(s, id, reason);
}

fn demote_entry(s: &mut State, id: u64, reason: DemoteReason) {
    let Some(entry) = s.selective.get_mut(&id) else {
        return;
    };
    let (start, len) = (entry.start, entry.len);
    let was_gpu_only = entry.decision.demote();
    entry.policy.store(POLICY_ALWAYS_COPY_BACK, Ordering::Release);
    entry.sentinels.clear();
    entry.sentinel_pages.clear();
    entry.needs_trim = false;
    if was_gpu_only {
        remove_gpu_only_pages(s, id, start, len);
        let idx = match reason {
            DemoteReason::CpuRead => 3,
            DemoteReason::CpuWrite => 4,
            DemoteReason::LayerRead => 5,
            DemoteReason::Overlap => 6,
        };
        SELECTIVE_STATS[idx].fetch_add(1, Ordering::Relaxed);
    }
}

fn add_gpu_only_pages(s: &mut State, id: u64, start: u64, len: u64) {
    if len == 0 {
        return;
    }
    let first = start as usize / PAGE;
    let last = (start.saturating_add(len) as usize).saturating_sub(1) / PAGE;
    // Cap indexing for pathological multi-gigabyte ranges to avoid huge maps;
    // sentinel_pages still guard every observed page.
    if last.saturating_sub(first) > 1 << 15 {
        return;
    }
    for page in first..=last {
        let list = s.gpu_only_pages.entry(page).or_default();
        if !list.contains(&id) {
            list.push(id);
        }
        mark(page);
    }
}

fn remove_gpu_only_pages(s: &mut State, id: u64, start: u64, len: u64) {
    if len == 0 || s.gpu_only_pages.is_empty() {
        return;
    }
    let first = start as usize / PAGE;
    let last = (start.saturating_add(len) as usize).saturating_sub(1) / PAGE;
    if last.saturating_sub(first) > 1 << 15 {
        s.gpu_only_pages.retain(|_, ids| {
            ids.retain(|&x| x != id);
            !ids.is_empty()
        });
        return;
    }
    for page in first..=last {
        if let Some(ids) = s.gpu_only_pages.get_mut(&page) {
            ids.retain(|&x| x != id);
            if ids.is_empty() {
                s.gpu_only_pages.remove(&page);
            }
        }
    }
}

fn each(s: &mut State, copy: (u64, u64), f: impl Fn(&mut Tally)) {
    f(&mut s.since);
    f(&mut s.all);
    f(s.buffers.entry(copy).or_default());
}

fn valid_stretch(shown: &[usize], from: usize, to: usize) -> Option<(u32, u32)> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let pages = ((to - from) / KERNEL_PAGE).min(16);
    if pages == 0 {
        return Some((0, 0));
    }
    let mut touched = [false; 16];
    for &base in shown {
        // SAFETY: plain data.
        let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 16] = unsafe { std::mem::zeroed() };
        for (i, entry) in info[..pages].iter_mut().enumerate() {
            entry.VirtualAddress = (base + from + i * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `pages` entries of the size given; our own process. The
        // call reads page table state and touches no page.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (pages * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        if !asked {
            return None;
        }
        for (i, entry) in info[..pages].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            if unsafe { entry.VirtualAttributes.Flags } & 1 != 0 {
                touched[i] = true;
            }
        }
    }
    Some((touched[..pages].iter().filter(|&&t| t).count() as u32, pages as u32))
}

fn valid(seen: &Seen) -> Option<(u32, u32)> {
    valid_stretch(&seen.shown, seen.from, seen.to)
}

fn trim(shown: &[usize], from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let Some(_still) = crate::watch::title_memory_reading_now() else {
        return false;
    };
    for &base in shown {
        // SAFETY: only the working set changes. Unlocking pages that are
        // not locked fails, as expected, and takes them out of it; an
        // address with nothing mapped fails and does nothing. Each range
        // lies inside one 64 KiB page, so inside one view.
        unsafe { VirtualUnlock((base + from) as *const _, to - from) };
    }
    true
}

fn judge(seen: &Seen) -> Judged {
    let written = seen.own
        && seen.clean
        && (!crate::watch::clean(seen.page) || crate::watch::stamp(seen.page) > seen.stamp);
    let looked = if seen.trimmed {
        match crate::watch::title_memory_reading_now() {
            Some(_still) => valid(seen),
            None => None,
        }
    } else {
        None
    };
    Judged { written, looked, busy: seen.trimmed && looked.is_none() }
}

fn classify_observation(seen: &Seen, judged: &Judged) -> BackObservation {
    let external_layer = seen.layer & EXTERNAL_LAYER_MASK != 0;
    if judged.written || external_layer {
        return BackObservation::ExternalTouch;
    }
    if !seen.own {
        return BackObservation::Unverified;
    }
    match judged.looked {
        Some((0, _)) => BackObservation::CleanOwn { frame: seen.frame },
        Some((_, _)) if seen.layer != 0 => {
            // Touched while only self-MERGE or self-REFRESH ran, and no CPU write.
            BackObservation::CleanOwn { frame: seen.frame }
        }
        Some((_, _)) => {
            // Working-set bit set with no layer reader and no write -> title CPU read.
            BackObservation::ExternalTouch
        }
        None => BackObservation::Unverified,
    }
}

fn tally(s: &mut State, seen: &Seen, judged: &Judged, how: u8) {
    let (layer, bytes, guarded) = (seen.layer, seen.bytes, seen.own && seen.clean);
    let (written, looked, busy) = (judged.written, judged.looked, judged.busy);
    if setting() != 0 {
        each(s, seen.copy, |t| {
            t.ended += 1;
            for (who, count) in t.who.iter_mut().enumerate() {
                if layer & (1 << who) != 0 {
                    *count += 1;
                }
            }
            if guarded {
                t.clean += 1;
            }
            if written {
                t.written += 1;
            }
            match how {
                1 => t.late += 1,
                2 => t.remapped += 1,
                _ => {}
            }
            if busy {
                t.busy += 1;
            }
            if let Some((touched, asked)) = looked {
                t.looked += 1;
                t.small[0] += u64::from(touched);
                t.small[1] += u64::from(asked);
                if touched == 0 {
                    t.untouched += 1;
                    t.untouched_bytes += bytes;
                } else if written {
                    t.wrote += 1;
                } else if layer != 0 {
                    t.ours += 1;
                } else {
                    t.other += 1;
                    t.other_bytes += bytes;
                }
            }
        });
    }
    if selective_enabled() && how != 2 {
        let obs = classify_observation(seen, judged);
        let promoted = if let Some(entry) = s.selective.get_mut(&seen.id) {
            let prev = entry.decision.policy();
            let next = entry.decision.observe(obs);
            entry.policy.store(next as u8, Ordering::Release);
            if next == BackPolicy::Observing || next == BackPolicy::GpuOnly {
                if seen.own
                    && entry.sentinels.len() < MAX_SENTINEL_PAGES
                    && entry.sentinel_pages.insert(seen.page)
                {
                    entry.sentinels.push(SentinelStretch {
                        page: seen.page,
                        from: seen.from,
                        to: seen.to,
                        shown: seen.shown.clone(),
                    });
                }
            } else {
                entry.sentinels.clear();
                entry.sentinel_pages.clear();
            }
            if prev != BackPolicy::GpuOnly && next == BackPolicy::GpuOnly {
                entry.needs_trim = true;
                Some((seen.id, entry.start, entry.len))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((id, start, len)) = promoted {
            SELECTIVE_STATS[2].fetch_add(1, Ordering::Relaxed);
            add_gpu_only_pages(s, id, start, len);
        }
    }
}

pub(crate) fn before(at: usize) {
    if !on() {
        return;
    }
    let page = at / PAGE;
    if !marked(page) {
        return;
    }
    let (key, mut seen) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let Some(&key) = s.names.get(&page) else {
            return;
        };
        if !s.seen.get(&key).is_some_and(|seen| seen.open) {
            return;
        }
        let Some(seen) = s.seen.remove(&key) else {
            return;
        };
        (key, seen)
    };
    let judged = judge(&seen);
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    tally(s, &seen, &judged, 0);
    seen.open = false;
    s.seen.entry(key).or_insert(seen);
}

pub(crate) fn stored(id: u64, copy: (u64, u64), at: usize, n: usize, own: bool) {
    if !on() || n == 0 {
        return;
    }
    let diag = setting() != 0;
    let observing_selective = if selective_enabled() {
        state()
            .as_ref()
            .and_then(|s| s.selective.get(&id))
            .is_some_and(|e| e.decision.policy() == BackPolicy::Observing)
    } else {
        false
    };
    if !diag && !observing_selective {
        return;
    }
    let page = at / PAGE;
    let base = page * PAGE;
    let from = (at - base) & !(KERNEL_PAGE - 1);
    let to = (at - base + n).min(PAGE).next_multiple_of(KERNEL_PAGE);
    let frame = crate::frame::current();
    let mut shown = crate::inplace::pages_of(base);
    let many = shown.len() > crate::watch::MANY_VIEWS;
    if shown.is_empty() || many {
        shown = vec![base];
    }
    let (clean, stamp) =
        if own { (crate::watch::clean(page), crate::watch::stamp(page)) } else { (false, 0) };
    let want_trim = observing_selective || (looking() && sampled(page, frame));
    let trimmed = own && !many && want_trim && trim(&shown, from, to);
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    let key = s.names.get(&page).copied().unwrap_or(page);
    let old = s.seen.remove(&key);
    let (again, first) = match &old {
        Some(old) => (old.frame + 1 >= frame, old.frame != frame),
        None => (false, true),
    };
    if let Some(old) = old {
        if old.open {
            tally(s, &old, &Judged { written: false, looked: None, busy: old.trimmed }, 0);
        }
        for a in &old.shown {
            s.names.remove(&(a / PAGE));
        }
    }
    if diag {
        each(s, copy, |t| {
            t.stores += 1;
            t.bytes += n as u64;
            if own {
                t.own += 1;
                t.own_bytes += n as u64;
            }
            if first {
                t.pages += 1;
            }
            if again {
                t.again += 1;
            }
            if trimmed {
                t.trimmed += 1;
            }
        });
    }
    for a in &shown {
        s.names.insert(a / PAGE, page);
        mark(a / PAGE);
    }
    s.seen.insert(
        page,
        Seen {
            id,
            copy,
            page,
            frame,
            bytes: n as u64,
            from,
            to,
            shown,
            open: true,
            own,
            trimmed,
            clean,
            stamp,
            layer: 0,
        },
    );
}

pub(crate) fn touched(at: usize, len: usize, store: bool) {
    if !on() || len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let (first, last) = (at / PAGE, (end - 1) / PAGE);
    if last - first > 1 << 16 || !(first..=last).any(marked) {
        return;
    }
    let (who, copy) = AS.with(|a| a.get());
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let mut demote_ids: Vec<u64> = Vec::new();
    for page in first..=last {
        if let Some(ids) = s.gpu_only_pages.get(&page) {
            for &id in ids {
                let self_access = !store && (who == MERGE || (who == REFRESH && copy == id));
                if !self_access && !demote_ids.contains(&id) {
                    demote_ids.push(id);
                }
            }
        }
        let Some(&key) = s.names.get(&page) else {
            continue;
        };
        let Some(seen) = s.seen.get_mut(&key) else {
            continue;
        };
        if !seen.open {
            continue;
        }
        let base = page * PAGE;
        let (a, b) = (at.max(base) - base, end.min(base + PAGE) - base);
        if a >= seen.to || b <= seen.from {
            continue;
        }
        let who = if store {
            STORE
        } else if who == REFRESH && copy != seen.id {
            REFRESH_OTHER
        } else {
            who
        };
        seen.layer |= 1 << who;
    }
    for id in demote_ids {
        demote_entry(s, id, DemoteReason::LayerRead);
    }
}

pub(crate) fn remapped(at: usize, len: usize) {
    if !on() || len == 0 {
        return;
    }
    let (first, last) = (at / PAGE, (at.saturating_add(len) - 1) / PAGE);
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    if !s.gpu_only_pages.is_empty() {
        let mut to_trim: Vec<u64> = Vec::new();
        for page in first..=last {
            if let Some(ids) = s.gpu_only_pages.get(&page) {
                for &id in ids {
                    if !to_trim.contains(&id) {
                        to_trim.push(id);
                    }
                }
            }
        }
        for id in to_trim {
            if let Some(entry) = s.selective.get_mut(&id) {
                entry.sentinels.retain(|st| !(first..=last).contains(&st.page));
                entry.sentinel_pages.retain(|p| !(first..=last).contains(p));
            }
        }
    }
    if s.names.is_empty() {
        return;
    }
    let keys: Vec<usize> = if last - first < s.names.len() {
        (first..=last).filter_map(|page| s.names.get(&page).copied()).collect()
    } else {
        s.names
            .iter()
            .filter(|(page, _)| (first..=last).contains(*page))
            .map(|(_, key)| *key)
            .collect()
    };
    for key in keys {
        let Some(seen) = s.seen.remove(&key) else {
            continue;
        };
        if seen.open {
            tally(s, &seen, &Judged { written: false, looked: None, busy: false }, 2);
        }
        for a in &seen.shown {
            s.names.remove(&(a / PAGE));
        }
    }
}

fn words(t: &Tally, per: f64) -> String {
    let n = |v: u64| v as f64 / per;
    let mb = |v: u64| v as f64 / per / (1 << 20) as f64;
    let stores = format!(
        "{:.1} stretches {:.2} MB stored in {:.1} pages ({:.1} stretches {:.2} MB through views of our own; the rest the \
         old way, counted and never looked at); {:.1} were of a page stored a frame before or in the same frame",
        n(t.stores),
        mb(t.bytes),
        n(t.pages),
        n(t.own),
        mb(t.own_bytes),
        n(t.again),
    );
    let readers = format!(
        "{:.1} stores followed to their end, taken meanwhile by: a refresh of the copy that stored {:.1}, a refresh of \
         another copy {:.1}, another merge {:.1}, the look for title bytes under flights {:.1}, a title copy or a fill \
         {:.1}, a store the old way {:.1}, another reader of ours {:.1}; the guard was clean after {:.1} stores and the \
         title wrote {:.1} of those",
        n(t.ended),
        n(t.who[REFRESH as usize]),
        n(t.who[REFRESH_OTHER as usize]),
        n(t.who[MERGE as usize]),
        n(t.who[UNDER as usize]),
        n(t.who[TITLE_COPY as usize]),
        n(t.who[STORE as usize]),
        n(t.who[OTHER as usize]),
        n(t.clean),
        n(t.written),
    );
    let looks = format!(
        "looked at {:.1} of {:.1} taken out of the working set (one page in {SAMPLE}): untouched {:.1} ({:.2} MB), \
         written by the title {:.1}, touched with readers of ours and no write {:.1}, touched by something else (the \
         title's reads at most) {:.1} ({:.2} MB); of their 4 KiB pages {:.1} of {:.1} were touched; ended with no store \
         of the page again in {KEEP} frames {:.1}, by a remapping {:.1}, with no look because a mapping was changing {:.1}",
        n(t.looked),
        n(t.trimmed),
        n(t.untouched),
        mb(t.untouched_bytes),
        n(t.wrote),
        n(t.ours),
        n(t.other),
        mb(t.other_bytes),
        n(t.small[0]),
        n(t.small[1]),
        n(t.late),
        n(t.remapped),
        n(t.busy),
    );
    format!("{stores}; {readers}; {looks}")
}

fn table(s: &State) {
    let mut rows: Vec<(&(u64, u64), &Tally)> = s.buffers.iter().collect();
    rows.sort_by_key(|(_, t)| std::cmp::Reverse(t.bytes));
    tracing::info!(
        "what came back from the card and who touched it, since the start (VICTORY_BACK_READS), totals not per frame: {} \
         buffers; all of them: {}",
        rows.len(),
        words(&s.all, 1.0)
    );
    for ((start, len), t) in rows.into_iter().take(10) {
        tracing::info!("  came back to {start:#x}+{len:#x}: {}", words(t, 1.0));
    }
}

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

extern "C" fn at_exit() {
    if setting() != 0
        && let Ok(guard) = STATE.try_lock()
        && let Some(s) = guard.as_ref()
    {
        table(s);
    }
}

/// Checks working-set sentinels on `GpuOnly` buffers outside the `STATE` lock:
/// trims newly promoted buffers once and demotes any buffer whose pages were
/// read back into the title working set.
fn check_selective_sentinels() {
    if !selective_enabled() {
        return;
    }
    let (to_trim, to_check): (Vec<(u64, Vec<SentinelStretch>)>, Vec<(u64, Vec<SentinelStretch>)>) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let mut trim_list = Vec::new();
        let mut check_list = Vec::new();
        for (&id, entry) in &mut s.selective {
            if entry.decision.policy() != BackPolicy::GpuOnly || entry.sentinels.is_empty() {
                continue;
            }
            if entry.needs_trim {
                trim_list.push((id, entry.sentinels.clone()));
            } else {
                check_list.push((id, entry.sentinels.clone()));
            }
        }
        (trim_list, check_list)
    };
    let mut trimmed_ids = Vec::new();
    for (id, stretches) in to_trim {
        if stretches.iter().all(|st| trim(&st.shown, st.from, st.to)) {
            trimmed_ids.push(id);
        }
    }
    let mut demote_ids = Vec::new();
    if !to_check.is_empty()
        && let Some(_still) = crate::watch::title_memory_reading_now()
    {
        for (id, stretches) in to_check {
            let touched = stretches.iter().any(|st| {
                valid_stretch(&st.shown, st.from, st.to).is_some_and(|(hit, _)| hit > 0)
            });
            if touched {
                demote_ids.push(id);
            }
        }
    }
    if trimmed_ids.is_empty() && demote_ids.is_empty() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    for id in trimmed_ids {
        if let Some(entry) = s.selective.get_mut(&id) {
            entry.needs_trim = false;
        }
    }
    for id in demote_ids {
        demote_entry(s, id, DemoteReason::CpuRead);
    }
}

pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    if setting() != 0 {
        static AT_EXIT: std::sync::Once = std::sync::Once::new();
        // SAFETY: registers a function with the host CRT's exit table.
        AT_EXIT.call_once(|| unsafe {
            atexit(at_exit);
        });
    }
    let frame = crate::frame::current();
    let old: Vec<Seen> = {
        let mut guard = state();
        let s = guard.get_or_insert_with(State::default);
        let keys: Vec<usize> = s
            .seen
            .iter()
            .filter(|(_, seen)| seen.frame + KEEP < frame)
            .map(|(key, _)| *key)
            .collect();
        keys.into_iter().filter_map(|key| s.seen.remove(&key)).collect()
    };
    let judged: Vec<Option<Judged>> = old.iter().map(|seen| seen.open.then(|| judge(seen))).collect();
    check_selective_sentinels();
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    for (seen, judged) in old.iter().zip(&judged) {
        if let Some(judged) = judged {
            tally(s, seen, judged, 1);
        }
    }
    let seen = &s.seen;
    s.names.retain(|_, key| seen.contains_key(key));
    for word in &TRACKED {
        word.store(0, Ordering::Relaxed);
    }
    for page in s.names.keys().chain(s.gpu_only_pages.keys()) {
        mark(*page);
    }
    s.frames += frames;
    if s.frames < EVERY {
        return;
    }
    let (since, over) = (std::mem::take(&mut s.since), std::mem::replace(&mut s.frames, 0.0));
    if setting() != 0 {
        tracing::info!(
            "what came back from the card and who touched it, per frame over {over:.0} frames (VICTORY_BACK_READS={}): {}",
            std::env::var("VICTORY_BACK_READS").unwrap_or_default(),
            words(&since, over)
        );
        s.lines += 1;
        if s.lines.is_multiple_of(8) {
            table(s);
        }
    }
    if selective_enabled() {
        let (mut observing, mut gpu_only, mut always) = (0u64, 0u64, 0u64);
        for entry in s.selective.values() {
            match entry.decision.policy() {
                BackPolicy::Observing => observing += 1,
                BackPolicy::GpuOnly => gpu_only += 1,
                BackPolicy::AlwaysCopyBack => always += 1,
            }
        }
        let steps = SELECTIVE_STATS[0].swap(0, Ordering::Relaxed) as f64 / over;
        let mb = SELECTIVE_STATS[1].swap(0, Ordering::Relaxed) as f64 / over / (1 << 20) as f64;
        tracing::info!(
            "selective copy-back (VICTORY_SELECTIVE_BACK): buffers gpu_only={gpu_only} observing={observing} always={always}; \
             skipped per frame {steps:.1} shader-write ranges ({mb:.1} MB declared); totals: promoted={}, \
             demoted(read={}, write={}, layer={}, overlap={})",
            SELECTIVE_STATS[2].load(Ordering::Relaxed),
            SELECTIVE_STATS[3].load(Ordering::Relaxed),
            SELECTIVE_STATS[4].load(Ordering::Relaxed),
            SELECTIVE_STATS[5].load(Ordering::Relaxed),
            SELECTIVE_STATS[6].load(Ordering::Relaxed),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selective_decision_promotes_only_after_clean_own_looks_and_frames() {
        let mut d = SelectiveDecision::new(4, 3);
        assert_eq!(d.policy(), BackPolicy::Observing);

        // Multiple stores in the same frame count looks, not frames.
        assert_eq!(d.observe(BackObservation::CleanOwn { frame: 10 }), BackPolicy::Observing);
        assert_eq!(d.observe(BackObservation::CleanOwn { frame: 10 }), BackPolicy::Observing);
        assert_eq!((d.clean_looks(), d.clean_frames()), (2, 1));

        // Unverified stores never advance promotion.
        assert_eq!(d.observe(BackObservation::Unverified), BackPolicy::Observing);
        assert_eq!((d.clean_looks(), d.clean_frames()), (2, 1));

        // Second distinct frame reaches 3 looks, 2 frames -> still observing.
        assert_eq!(d.observe(BackObservation::CleanOwn { frame: 11 }), BackPolicy::Observing);
        assert_eq!((d.clean_looks(), d.clean_frames()), (3, 2));

        // Third distinct frame hits both thresholds (4 looks, 3 frames) -> promoted.
        assert_eq!(d.observe(BackObservation::CleanOwn { frame: 12 }), BackPolicy::GpuOnly);
        assert_eq!(d.policy(), BackPolicy::GpuOnly);
    }

    #[test]
    fn selective_decision_pins_permanently_on_external_touch_or_demotion() {
        let mut d = SelectiveDecision::new(2, 2);
        assert_eq!(d.observe(BackObservation::CleanOwn { frame: 1 }), BackPolicy::Observing);
        assert_eq!(d.observe(BackObservation::ExternalTouch), BackPolicy::AlwaysCopyBack);
        // Further clean observations can never re-promote a pinned buffer.
        for frame in 2..10 {
            assert_eq!(d.observe(BackObservation::CleanOwn { frame }), BackPolicy::AlwaysCopyBack);
        }
        assert!(!d.demote(), "was not GpuOnly");

        // Promote a second tracker and verify demote() returns true once.
        let mut promoted = SelectiveDecision::new(2, 2);
        promoted.observe(BackObservation::CleanOwn { frame: 1 });
        assert_eq!(promoted.observe(BackObservation::CleanOwn { frame: 2 }), BackPolicy::GpuOnly);
        assert!(promoted.demote());
        assert_eq!(promoted.policy(), BackPolicy::AlwaysCopyBack);
        assert!(!promoted.demote());
    }
}
