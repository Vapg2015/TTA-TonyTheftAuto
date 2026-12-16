//! Copy-back observation (`VICTORY_BACK_READS`) and per-64 KiB-page adaptive
//! selective copy-back (`VICTORY_SELECTIVE_BACK`, off by default).
//!
//! What shaders wrote is fetched from the card and merged into title
//! memory after every submission (`Shadow::card_merge_relay`,
//! `Shadow::relay_merge`), 41 to 102 MB a frame in 3D gameplay, whether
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
//! ## `VICTORY_SELECTIVE_BACK` (per-64 KiB-page adaptive selective copy-back)
//! The title places many distinct shader-written outputs and CPU-written
//! regions inside large shared heaps (e.g., 24–174 MiB). Tracking selective
//! copy-back at **64 KiB page granularity** (matching `CARD_COMPARE` pieces)
//! allows GPU-private pages inside shared heaps to skip PCIe fetch and CPU
//! merge in `relay_card_back` / `relay_card_inflight`, while pages touched by
//! CPU reads, CPU writes, or overlapping sub-buffers stay `AlwaysCopyBack`.
//!
//! Values: `1` enables skipping for card-resident buffers with
//! `len >= VICTORY_SELECTIVE_BACK_MIN_KB` (default 64 KiB) whose individual
//! 64 KiB pages complete `VICTORY_SELECTIVE_BACK_LOOKS` (default 32) clean
//! `own == true` observations (0 of N 4 KiB pages touched) across at least
//! `VICTORY_SELECTIVE_BACK_FRAMES` (default 16) distinct frames with a single
//! owning `Shadow` copy. `alt` alternates 20s on / 20s off for same-scene A/B
//! testing (re-trimming sentinels on every `off -> on` transition). Any
//! subsequent CPU write (`copy_stale` / `merge_under_writes`), layer read
//! (`touched`), overlapping copy creation/write, or working-set sentinel hit
//! immediately demotes that 64 KiB page permanently to `AlwaysCopyBack`.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};

use crate::watch::PAGE;

const KERNEL_PAGE: usize = 4096;
/// One stored page in this many is looked at (`VICTORY_BACK_READS=2|alt`).
const SAMPLE: u64 = 8;
/// A stored page not stored again within this many frames is closed.
const KEEP: u64 = 8;
/// Frames between two summary lines; the buffers' table follows every
/// eighth of them.
const EVERY: f64 = 256.0;
/// Maximum `GpuOnly` pages trimmed or probed per `line()` tick (~1 s) to keep
/// sentinel checks well under 0.5 ms/s even with thousands of GPU-only pages.
const SENTINEL_BATCH: usize = 512;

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
/// title `CopyBufferRegion`/`Fill`, unhooked read, or old-style store) touched
/// the page's title memory. Note: `UNDER` (`Shadow::merge_under_writes`) is
/// intentionally excluded because it scans hundreds of stale-timestamp pages
/// per frame with 0 changed bytes; actual CPU modifications found there demote
/// the page directly via [`demote_page`] (`DemoteReason::CpuWrite`).
const EXTERNAL_LAYER_MASK: u8 =
    (1 << REFRESH_OTHER) | (1 << TITLE_COPY) | (1 << STORE) | (1 << OTHER);

/// Copy-back policy for a tracked 64 KiB title memory page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BackPolicy {
    /// Collecting working-set and reader observations before deciding.
    Observing = 0,
    /// Confirmed GPU-private: PCIe fetch and CPU merge skipped while
    /// `VICTORY_SELECTIVE_BACK` is active.
    GpuOnly = 1,
    /// Confirmed externally read/written or shared across copies: copy-back
    /// stays enabled permanently until remapped.
    AlwaysCopyBack = 2,
}

/// Outcome of one ended store observation fed into [`SelectiveDecision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackObservation {
    /// Probed via an `own == true` view with 0 touched 4 KiB pages, no CPU
    /// write, and no external layer reader.
    CleanOwn { frame: u64 },
    /// Store could not be verified (non-view memory, concurrent remap, or
    /// self-reader touched the working set in the same interval).
    Unverified,
    /// External touch observed (CPU read, CPU write, other copy, or title copy).
    ExternalTouch,
}

/// Deterministic per-page state machine governing selective copy-back.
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

    /// Permanently demotes this tracker back to [`BackPolicy::AlwaysCopyBack`].
    /// Returns `true` if it was previously [`BackPolicy::GpuOnly`].
    pub fn demote(&mut self) -> bool {
        let was_gpu_only = self.policy == BackPolicy::GpuOnly;
        self.policy = BackPolicy::AlwaysCopyBack;
        was_gpu_only
    }
}

/// One trimmed 4 KiB-aligned sub-range inside a 64 KiB page kept to watch a
/// `GpuOnly` page for late title CPU reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SentinelStretch {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) shown: Vec<usize>,
}

/// Transition reported by [`SelectivePageMap::observe_page`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTransition {
    None,
    /// Page transitioned into [`BackPolicy::GpuOnly`].
    Promoted,
    /// A `GpuOnly` page was demoted because another `Shadow` copy wrote to it.
    DemotedOverlap,
    /// A `GpuOnly` page was demoted on an external touch observation.
    DemotedTouch,
}

struct PageEntry {
    owner_id: u64,
    decision: SelectiveDecision,
    sentinel: Option<SentinelStretch>,
    needs_trim: bool,
    started_stamp: u64,
    promoted_stamp: u64,
}

/// Deterministic per-64 KiB-page selective copy-back coordinator.
///
/// Tracks each title 64 KiB page independently so GPU-private pages inside
/// large shared heaps (e.g., 174 MiB) can promote to [`BackPolicy::GpuOnly`]
/// even when sibling pages of the same heap are CPU-written or overlapped by
/// sub-buffers.
pub struct SelectivePageMap {
    promote_looks: u32,
    promote_frames: u32,
    entries: HashMap<usize, PageEntry>,
}

impl Default for SelectivePageMap {
    fn default() -> Self {
        Self::new(selective_promote_looks(), selective_promote_frames())
    }
}

impl SelectivePageMap {
    pub fn new(promote_looks: u32, promote_frames: u32) -> Self {
        Self {
            promote_looks: promote_looks.max(1),
            promote_frames: promote_frames.max(1),
            entries: HashMap::new(),
        }
    }

    /// Whether a newly arriving store to `page` from `owner_id` should be
    /// tracked and trimmed for selective observation.
    pub fn is_observing_or_new(&self, page: usize, owner_id: u64) -> bool {
        match self.entries.get(&page) {
            None => true,
            Some(e) => e.owner_id == owner_id && e.decision.policy() == BackPolicy::Observing,
        }
    }

    /// Current `(owner_id, BackPolicy)` of `page`, if tracked.
    pub fn page_state(&self, page: usize) -> Option<(u64, BackPolicy)> {
        self.entries
            .get(&page)
            .map(|e| (e.owner_id, e.decision.policy()))
    }

    /// Owning copy id if `page` is currently [`BackPolicy::GpuOnly`].
    pub fn gpu_only_owner(&self, page: usize) -> Option<u64> {
        self.entries
            .get(&page)
            .filter(|e| e.decision.policy() == BackPolicy::GpuOnly)
            .map(|e| e.owner_id)
    }

    /// Feeds an ended observation for `page` written by `owner_id`.
    pub fn observe_page(
        &mut self,
        page: usize,
        owner_id: u64,
        obs: BackObservation,
    ) -> PageTransition {
        self.observe_page_with_sentinel(page, owner_id, obs, None)
    }

    pub(crate) fn observe_page_with_sentinel(
        &mut self,
        page: usize,
        owner_id: u64,
        obs: BackObservation,
        sentinel: Option<SentinelStretch>,
    ) -> PageTransition {
        self.observe_page_with_sentinel_and_stamp(page, owner_id, obs, sentinel, 0)
    }

    pub(crate) fn observe_page_with_sentinel_and_stamp(
        &mut self,
        page: usize,
        owner_id: u64,
        obs: BackObservation,
        sentinel: Option<SentinelStretch>,
        stamp: u64,
    ) -> PageTransition {
        let promote_looks = self.promote_looks;
        let promote_frames = self.promote_frames;
        let entry = self.entries.entry(page).or_insert_with(|| PageEntry {
            owner_id,
            decision: SelectiveDecision::new(promote_looks, promote_frames),
            sentinel: None,
            needs_trim: false,
            started_stamp: stamp,
            promoted_stamp: 0,
        });
        // Two different host copies writing the same 64 KiB title page must
        // stay coherent through title memory: pin permanently to AlwaysCopyBack.
        if entry.owner_id != owner_id {
            let was_gpu_only = entry.decision.demote();
            entry.sentinel = None;
            entry.needs_trim = false;
            return if was_gpu_only {
                PageTransition::DemotedOverlap
            } else {
                PageTransition::None
            };
        }
        let prev = entry.decision.policy();
        let next = entry.decision.observe(obs);
        match next {
            BackPolicy::Observing | BackPolicy::GpuOnly => {
                if let Some(st) = sentinel {
                    match &mut entry.sentinel {
                        Some(cur) => {
                            cur.from = cur.from.min(st.from);
                            cur.to = cur.to.max(st.to);
                            cur.shown = st.shown;
                        }
                        None => entry.sentinel = Some(st),
                    }
                }
            }
            BackPolicy::AlwaysCopyBack => {
                entry.sentinel = None;
                entry.needs_trim = false;
            }
        }
        if prev != BackPolicy::GpuOnly && next == BackPolicy::GpuOnly {
            entry.needs_trim = true;
            entry.promoted_stamp = stamp;
            PageTransition::Promoted
        } else if prev == BackPolicy::GpuOnly && next == BackPolicy::AlwaysCopyBack {
            PageTransition::DemotedTouch
        } else {
            PageTransition::None
        }
    }

    /// Evaluates a `Shadow::copy_stale` refresh on `page` (`*at == 0 || write > *at`).
    /// Returns `(was_gpu_only, pinned_observing, reason)`.
    ///
    /// - For `Observing`: only pins when the owning copy sees a real write strictly
    ///   newer than `started_stamp` (ignoring stale partial-refresh timestamps from
    ///   before observation began and deferring other-copy reads to `REFRESH_OTHER`).
    /// - For `GpuOnly`: demotes (forcing a full upload) on any overlap, first-time
    ///   refresh (`at_stamp == 0`), or post-promotion write (`write_stamp` or
    ///   `real_write_stamp > promoted_stamp`).
    pub(crate) fn on_copy_stale_status(
        &mut self,
        page: usize,
        caller_id: u64,
        at_stamp: u64,
        write_stamp: u64,
        real_write_stamp: u64,
    ) -> (bool, bool, Option<DemoteReason>) {
        let Some(entry) = self.entries.get_mut(&page) else {
            return (false, false, None);
        };
        match entry.decision.policy() {
            BackPolicy::AlwaysCopyBack => (false, false, None),
            BackPolicy::GpuOnly => {
                let reason = if caller_id != entry.owner_id {
                    Some(DemoteReason::Overlap)
                } else if at_stamp == 0
                    || real_write_stamp > entry.promoted_stamp
                    || write_stamp > entry.promoted_stamp
                {
                    Some(DemoteReason::CpuWrite)
                } else {
                    None
                };
                if reason.is_some() {
                    let was_gpu_only = entry.decision.demote();
                    entry.sentinel = None;
                    entry.needs_trim = false;
                    (was_gpu_only, false, reason)
                } else {
                    (false, false, None)
                }
            }
            BackPolicy::Observing => {
                if caller_id == entry.owner_id && real_write_stamp > entry.started_stamp {
                    entry.decision.demote();
                    entry.sentinel = None;
                    entry.needs_trim = false;
                    (false, true, Some(DemoteReason::CpuWrite))
                } else {
                    (false, false, None)
                }
            }
        }
    }

    /// Permanently demotes `page` (if tracked) to [`BackPolicy::AlwaysCopyBack`].
    /// Returns `(was_gpu_only, was_observing)`.
    pub(crate) fn demote_page_status(&mut self, page: usize) -> (bool, bool) {
        let Some(entry) = self.entries.get_mut(&page) else {
            return (false, false);
        };
        let was_observing = entry.decision.policy() == BackPolicy::Observing;
        let was_gpu_only = entry.decision.demote();
        entry.sentinel = None;
        entry.needs_trim = false;
        (was_gpu_only, was_observing)
    }

    /// Permanently demotes `page` (if tracked) to [`BackPolicy::AlwaysCopyBack`].
    /// Returns `true` if `page` was previously [`BackPolicy::GpuOnly`].
    pub fn demote_page(&mut self, page: usize) -> bool {
        self.demote_page_status(page).0
    }

    /// Demotes all tracked pages in `[first_page, last_page]` whose owner differs
    /// from `exclude_owner`. Returns `(demoted_gpu_only, demoted_observing_count)`.
    pub(crate) fn demote_range_except_status(
        &mut self,
        first_page: usize,
        last_page: usize,
        exclude_owner: u64,
    ) -> (Vec<usize>, u64) {
        let mut demoted_gpu_only = Vec::new();
        let mut demoted_observing = 0u64;
        if self.entries.is_empty() || first_page > last_page {
            return (demoted_gpu_only, 0);
        }
        let span = last_page - first_page + 1;
        if span <= self.entries.len() {
            for page in first_page..=last_page {
                if let Some(entry) = self.entries.get_mut(&page)
                    && entry.owner_id != exclude_owner
                {
                    if entry.decision.policy() == BackPolicy::Observing {
                        demoted_observing += 1;
                    }
                    if entry.decision.demote() {
                        demoted_gpu_only.push(page);
                    }
                    entry.sentinel = None;
                    entry.needs_trim = false;
                }
            }
        } else {
            for (&page, entry) in &mut self.entries {
                if page >= first_page && page <= last_page && entry.owner_id != exclude_owner {
                    if entry.decision.policy() == BackPolicy::Observing {
                        demoted_observing += 1;
                    }
                    if entry.decision.demote() {
                        demoted_gpu_only.push(page);
                    }
                    entry.sentinel = None;
                    entry.needs_trim = false;
                }
            }
        }
        (demoted_gpu_only, demoted_observing)
    }

    /// Demotes all tracked pages in `[first_page, last_page]` whose owner differs
    /// from `exclude_owner`. Returns the pages that were [`BackPolicy::GpuOnly`].
    pub fn demote_range_except(
        &mut self,
        first_page: usize,
        last_page: usize,
        exclude_owner: u64,
    ) -> Vec<usize> {
        self.demote_range_except_status(first_page, last_page, exclude_owner).0
    }

    /// Removes all pages owned by `owner_id` (when that `Shadow` copy drops).
    /// Returns the pages that were [`BackPolicy::GpuOnly`].
    pub fn unregister_owner(&mut self, owner_id: u64) -> Vec<usize> {
        let mut removed_gpu_only = Vec::new();
        self.entries.retain(|&page, entry| {
            if entry.owner_id == owner_id {
                if entry.decision.policy() == BackPolicy::GpuOnly {
                    removed_gpu_only.push(page);
                }
                false
            } else {
                true
            }
        });
        removed_gpu_only
    }

    /// Removes all tracked pages in `[first_page, last_page]` (when physical
    /// memory is remapped/unmapped). Returns the pages that were [`BackPolicy::GpuOnly`].
    pub fn remove_range(&mut self, first_page: usize, last_page: usize) -> Vec<usize> {
        let mut removed_gpu_only = Vec::new();
        if self.entries.is_empty() || first_page > last_page {
            return removed_gpu_only;
        }
        let span = last_page - first_page + 1;
        if span <= self.entries.len() {
            for page in first_page..=last_page {
                if let Some(entry) = self.entries.remove(&page)
                    && entry.decision.policy() == BackPolicy::GpuOnly
                {
                    removed_gpu_only.push(page);
                }
            }
        } else {
            self.entries.retain(|&page, entry| {
                if page >= first_page && page <= last_page {
                    if entry.decision.policy() == BackPolicy::GpuOnly {
                        removed_gpu_only.push(page);
                    }
                    false
                } else {
                    true
                }
            });
        }
        removed_gpu_only
    }

    /// Returns `(gpu_only, observing, always_copy_back)` page counts.
    pub fn counts(&self) -> (u64, u64, u64) {
        let (mut gpu_only, mut observing, mut always) = (0u64, 0u64, 0u64);
        for entry in self.entries.values() {
            match entry.decision.policy() {
                BackPolicy::GpuOnly => gpu_only += 1,
                BackPolicy::Observing => observing += 1,
                BackPolicy::AlwaysCopyBack => always += 1,
            }
        }
        (gpu_only, observing, always)
    }

    fn mark_all_gpu_only_needs_trim(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.decision.policy() == BackPolicy::GpuOnly {
                entry.needs_trim = true;
            }
        }
    }

    fn active_pages(&self) -> impl Iterator<Item = usize> + '_ {
        self.entries
            .iter()
            .filter(|(_, e)| e.decision.policy() != BackPolicy::AlwaysCopyBack)
            .map(|(&p, _)| p)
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
                "per-64 KiB-page adaptive selective copy-back enabled (VICTORY_SELECTIVE_BACK={}; alt: 20s on/off)",
                if mode == 1 { "1" } else { "alt" }
            );
        }
        mode
    })
}

/// Minimum title buffer size (bytes) eligible for per-page selective copy-back
/// (`VICTORY_SELECTIVE_BACK_MIN_KB`, default 64 KiB). Small buffers below this
/// floor (e.g. counters/fences) always stay copied back.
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

/// Set when `VICTORY_SELECTIVE_BACK=alt` transitions from `off` to `ON`, so
/// `check_selective_sentinels` re-trims working sets touched during the `off`
/// window before probing them again.
static RETRIM_NEEDED: AtomicBool = AtomicBool::new(false);

/// Whether `VICTORY_SELECTIVE_BACK` is actively skipping `GpuOnly` 64 KiB
/// pages right now (always true for `=1`, toggles every 20s for `=alt`).
pub(crate) fn selective_active() -> bool {
    match selective_mode() {
        0 => false,
        1 => true,
        _ => {
            static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
            let on = (EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20) % 2 == 1;
            static LAST: AtomicU8 = AtomicU8::new(2);
            let prev = LAST.swap(u8::from(on), Ordering::Relaxed);
            if prev != u8::from(on) {
                if on {
                    RETRIM_NEEDED.store(true, Ordering::Release);
                }
                tracing::info!(
                    "selective copy-back of confirmed GPU-only 64 KiB pages from now (VICTORY_SELECTIVE_BACK=alt): {}",
                    if on { "ON" } else { "off, copying everything back" }
                );
            }
            on
        }
    }
}

/// Read-mostly map of `title_page -> owner_copy_id` for confirmed `GpuOnly`
/// 64 KiB pages. Read-locked once per `relay_card_back` batch when
/// [`selective_active`] is true; written only on rare page promotion/demotion.
static GPU_ONLY: OnceLock<RwLock<HashMap<usize, u64>>> = OnceLock::new();

fn gpu_only_map() -> &'static RwLock<HashMap<usize, u64>> {
    GPU_ONLY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Returns a read guard over the active `GpuOnly` 64 KiB page map
/// (`page -> owner_copy_id`), or `None` when selective skipping is inactive.
pub(crate) fn skip_guard() -> Option<RwLockReadGuard<'static, HashMap<usize, u64>>> {
    if !selective_active() {
        return None;
    }
    let guard = gpu_only_map().read().unwrap_or_else(|e| e.into_inner());
    if guard.is_empty() { None } else { Some(guard) }
}

/// Counters for `VICTORY_SELECTIVE_BACK` telemetry:
/// `[0] skipped_pieces, [1] skipped_bytes, [2] promoted, [3] demoted_read,
///  [4] demoted_write, [5] demoted_layer, [6] demoted_overlap`.
static SELECTIVE_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Diagnostic observation & pin breakdown (for `Observing -> AlwaysCopyBack`
/// and observation outcomes):
/// `[0] obs_clean, [1] obs_unv_layer, [2] obs_unv_nolook,
///  [3] pin_written, [4] pin_refother, [5] pin_copy, [6] pin_store,
///  [7] pin_other, [8] pin_cpu_read, [9] pin_stale_write, [10] pin_overlap,
///  [11] pin_under_write`.
static SELECTIVE_DIAG: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

pub(crate) fn note_skipped(bytes: u64) {
    SELECTIVE_STATS[0].fetch_add(1, Ordering::Relaxed);
    SELECTIVE_STATS[1].fetch_add(bytes, Ordering::Relaxed);
}

/// Default minimum span size (1024 KiB = 1 MiB) for `VICTORY_WC_NO_BACK=1`.
pub const DEFAULT_WC_NO_BACK_MIN_KB: u64 = 1024;

/// Pure decision helper for skipping large write-combined copy-backs.
pub fn should_skip_wc_copy_back(enabled: bool, min_bytes: u64, span_bytes: u64) -> bool {
    enabled && span_bytes >= min_bytes
}

/// Whether `VICTORY_WC_NO_BACK=1` is enabled.
pub fn wc_no_back_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_WC_NO_BACK").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                min_kb = wc_no_back_min_bytes() >> 10,
                "skipping large write-combined copy-backs (VICTORY_WC_NO_BACK=1)"
            );
        }
        on
    })
}

/// Minimum span size in bytes for `VICTORY_WC_NO_BACK=1` (`VICTORY_WC_NO_BACK_MIN_KB`).
pub fn wc_no_back_min_bytes() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_WC_NO_BACK_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_WC_NO_BACK_MIN_KB)
            << 10
    })
}

pub(crate) fn should_skip_wc_copy_back_span(span_bytes: u64) -> bool {
    should_skip_wc_copy_back(wc_no_back_enabled(), wc_no_back_min_bytes(), span_bytes)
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
    carded: bool,
    trimmed: bool,
    clean: bool,
    stamp: u64,
    layer: u8,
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
    pages: SelectivePageMap,
    sentinel_cursor: usize,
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
/// be a seen one or a `GpuOnly` page. Checked lock-free first.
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

/// Reason a `GpuOnly` 64 KiB page was demoted back to `AlwaysCopyBack`.
#[derive(Clone, Copy)]
pub(crate) enum DemoteReason {
    CpuRead,
    CpuWrite,
    UnderWrite,
    LayerRead,
    Overlap,
}

fn bump_demote(reason: DemoteReason, count: u64) {
    if count == 0 {
        return;
    }
    let idx = match reason {
        DemoteReason::CpuRead => 3,
        DemoteReason::CpuWrite | DemoteReason::UnderWrite => 4,
        DemoteReason::LayerRead => 5,
        DemoteReason::Overlap => 6,
    };
    SELECTIVE_STATS[idx].fetch_add(count, Ordering::Relaxed);
}

fn pin_diag_index(reason: DemoteReason) -> usize {
    match reason {
        DemoteReason::CpuRead => 8,
        DemoteReason::CpuWrite => 9,
        DemoteReason::UnderWrite => 11,
        DemoteReason::LayerRead => 7,
        DemoteReason::Overlap => 10,
    }
}

fn remove_gpu_only_batch(pages: &[usize]) {
    if pages.is_empty() {
        return;
    }
    let mut map = gpu_only_map().write().unwrap_or_else(|e| e.into_inner());
    for page in pages {
        map.remove(page);
    }
}

/// Called from `Shadow::copy_stale` whenever a page is about to be refreshed
/// (`*at == 0 || write > *at`). Returns `true` if `page` was `GpuOnly` and
/// demoted (so the caller forces a full upload instead of `copy_changed`).
pub(crate) fn on_copy_stale(
    page: usize,
    caller_id: u64,
    at_stamp: u64,
    write_stamp: u64,
    real_write_stamp: u64,
) -> bool {
    if !selective_enabled() || !marked(page) {
        return false;
    }
    let (was_gpu_only, pinned_obs, reason) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return false;
        };
        let status = s
            .pages
            .on_copy_stale_status(page, caller_id, at_stamp, write_stamp, real_write_stamp);
        if status.0 {
            gpu_only_map()
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&page);
        }
        status
    };
    if let Some(reason) = reason {
        if was_gpu_only {
            bump_demote(reason, 1);
        } else if pinned_obs {
            SELECTIVE_DIAG[pin_diag_index(reason)].fetch_add(1, Ordering::Relaxed);
        }
    }
    was_gpu_only
}

/// Permanently demotes 64 KiB title `page` to `AlwaysCopyBack`.
/// Returns `true` if `page` was previously `GpuOnly` (indicating that the
/// caller's CPU staging buffer for `page` may lag VRAM and needs a full copy).
pub(crate) fn demote_page(page: usize, reason: DemoteReason) -> bool {
    if !selective_enabled() {
        return false;
    }
    let (was_gpu_only, was_observing) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return false;
        };
        let status = s.pages.demote_page_status(page);
        if status.0 {
            gpu_only_map().write().unwrap_or_else(|e| e.into_inner()).remove(&page);
        }
        status
    };
    if was_gpu_only {
        bump_demote(reason, 1);
    } else if was_observing {
        SELECTIVE_DIAG[pin_diag_index(reason)].fetch_add(1, Ordering::Relaxed);
    }
    was_gpu_only
}

/// Demotes any tracked 64 KiB pages overlapping `[start, start + len)` that are
/// owned by a `Shadow` other than `exclude_owner`.
pub(crate) fn demote_pages_in_range(
    start: u64,
    len: u64,
    exclude_owner: u64,
    reason: DemoteReason,
) {
    if !selective_enabled() || len == 0 {
        return;
    }
    let first = start as usize / PAGE;
    let last = (start.saturating_add(len) as usize).saturating_sub(1) / PAGE;
    let (demoted, pinned_obs) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let (list, obs) = s.pages.demote_range_except_status(first, last, exclude_owner);
        remove_gpu_only_batch(&list);
        (list.len() as u64, obs)
    };
    bump_demote(reason, demoted);
    if pinned_obs > 0 {
        SELECTIVE_DIAG[pin_diag_index(reason)].fetch_add(pinned_obs, Ordering::Relaxed);
    }
}

/// Removes all selective page entries owned by a dropped card-resident `Shadow`.
pub(crate) fn unregister_copy(id: u64) {
    if !selective_enabled() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let removed = s.pages.unregister_owner(id);
    remove_gpu_only_batch(&removed);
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
        && (!crate::watch::clean(seen.page) || crate::watch::last_real_write(seen.page) > seen.stamp);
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

fn classify_observation(seen: &Seen, judged: &Judged) -> (BackObservation, Option<usize>) {
    let external_layer = seen.layer & EXTERNAL_LAYER_MASK;
    if judged.written {
        return (BackObservation::ExternalTouch, Some(3));
    }
    if external_layer != 0 {
        let idx = if external_layer & (1 << REFRESH_OTHER) != 0 {
            4
        } else if external_layer & (1 << TITLE_COPY) != 0 {
            5
        } else if external_layer & (1 << STORE) != 0 {
            6
        } else {
            7
        };
        return (BackObservation::ExternalTouch, Some(idx));
    }
    if !seen.own {
        return (BackObservation::Unverified, Some(2));
    }
    match judged.looked {
        Some((0, _)) => (BackObservation::CleanOwn { frame: seen.frame }, Some(0)),
        Some((_, _)) if seen.layer != 0 => {
            // Self-MERGE, self-REFRESH, or zero-change UNDER touched the working
            // set; stay neutral without promoting or pinning.
            (BackObservation::Unverified, Some(1))
        }
        Some((_, _)) => {
            // Working-set bit set with no layer reader and no write -> title CPU read.
            (BackObservation::ExternalTouch, Some(8))
        }
        None => (BackObservation::Unverified, Some(2)),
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
    if selective_enabled() && how != 2 && seen.carded && seen.own && seen.copy.1 >= selective_min_bytes() {
        let (obs, diag_idx) = classify_observation(seen, judged);
        let was_observing = s.pages.page_state(seen.page).is_none_or(|(_, p)| p == BackPolicy::Observing);
        let owner_conflict = s
            .pages
            .page_state(seen.page)
            .is_some_and(|(owner, p)| owner != seen.id && p == BackPolicy::Observing);
        if let Some(idx) = diag_idx
            && (idx <= 2 || (was_observing && !owner_conflict))
        {
            SELECTIVE_DIAG[idx].fetch_add(1, Ordering::Relaxed);
        }
        if owner_conflict {
            SELECTIVE_DIAG[10].fetch_add(1, Ordering::Relaxed);
        }
        let sentinel = seen.own.then(|| SentinelStretch {
            from: seen.from,
            to: seen.to,
            shown: seen.shown.clone(),
        });
        match s
            .pages
            .observe_page_with_sentinel_and_stamp(seen.page, seen.id, obs, sentinel, seen.stamp)
        {
            PageTransition::Promoted => {
                SELECTIVE_STATS[2].fetch_add(1, Ordering::Relaxed);
                gpu_only_map()
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(seen.page, seen.id);
                mark(seen.page);
            }
            PageTransition::DemotedOverlap => {
                gpu_only_map()
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&seen.page);
                bump_demote(DemoteReason::Overlap, 1);
            }
            PageTransition::DemotedTouch => {
                gpu_only_map()
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&seen.page);
                bump_demote(DemoteReason::CpuRead, 1);
            }
            PageTransition::None => {}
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

pub(crate) fn stored(id: u64, copy: (u64, u64), at: usize, n: usize, own: bool, carded: bool) {
    if !on() || n == 0 {
        return;
    }
    let page = at / PAGE;
    let diag = setting() != 0;
    let observing_selective = if selective_enabled() && carded && own && copy.1 >= selective_min_bytes() {
        let guard = state();
        guard
            .as_ref()
            .is_none_or(|s| s.pages.is_observing_or_new(page, id))
    } else {
        false
    };
    if !diag && !observing_selective {
        return;
    }
    let base = page * PAGE;
    let from = (at - base) & !(KERNEL_PAGE - 1);
    let to = (at - base + n).min(PAGE).next_multiple_of(KERNEL_PAGE);
    let frame = crate::frame::current();
    let (many, shown) = match crate::inplace::pages_of_bounded(base, crate::watch::MANY_VIEWS) {
        Some(shown) if !shown.is_empty() => (false, shown),
        Some(_) => (false, vec![base]),
        None => (true, vec![base]),
    };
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
            carded,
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
    let mut demoted_gpu_only: Vec<usize> = Vec::new();
    {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        for page in first..=last {
            if let Some(owner_id) = s.pages.gpu_only_owner(page) {
                let self_access =
                    !store && (who == MERGE || ((who == REFRESH || who == UNDER) && copy == owner_id));
                if !self_access && s.pages.demote_page(page) {
                    demoted_gpu_only.push(page);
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
        remove_gpu_only_batch(&demoted_gpu_only);
    }
    bump_demote(DemoteReason::LayerRead, demoted_gpu_only.len() as u64);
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
    let removed = s.pages.remove_range(first, last);
    remove_gpu_only_batch(&removed);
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

/// Checks working-set sentinels on `GpuOnly` 64 KiB pages outside the `STATE`
/// lock: trims newly promoted (or post-`alt`-flip) pages once and demotes any
/// page whose 4 KiB sub-pages re-entered the title working set.
fn check_selective_sentinels() {
    // Only probe while selective skipping is actually active; during the `off`
    // half of `VICTORY_SELECTIVE_BACK=alt`, `card_merge_relay` reads title
    // memory and populates the working set legitimately.
    if !selective_active() {
        return;
    }
    let (to_trim, to_check): (Vec<(usize, SentinelStretch)>, Vec<(usize, SentinelStretch)>) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        if RETRIM_NEEDED.swap(false, Ordering::AcqRel) {
            s.pages.mark_all_gpu_only_needs_trim();
        }
        let mut trim_list = Vec::new();
        let mut ready_pages: Vec<usize> = Vec::new();
        for (&page, entry) in &s.pages.entries {
            if entry.decision.policy() != BackPolicy::GpuOnly {
                continue;
            }
            let Some(st) = &entry.sentinel else {
                continue;
            };
            if entry.needs_trim {
                if trim_list.len() < SENTINEL_BATCH {
                    trim_list.push((page, st.clone()));
                }
            } else {
                ready_pages.push(page);
            }
        }
        let mut check_list = Vec::new();
        if !ready_pages.is_empty() {
            ready_pages.sort_unstable();
            let start = s.sentinel_cursor % ready_pages.len();
            let take = ready_pages.len().min(SENTINEL_BATCH);
            for offset in 0..take {
                let page = ready_pages[(start + offset) % ready_pages.len()];
                if let Some(st) = s.pages.entries.get(&page).and_then(|e| e.sentinel.clone()) {
                    check_list.push((page, st));
                }
            }
            s.sentinel_cursor = (start + take) % ready_pages.len();
        }
        (trim_list, check_list)
    };
    let mut trimmed_pages = Vec::new();
    for (page, st) in to_trim {
        if trim(&st.shown, st.from, st.to) {
            trimmed_pages.push(page);
        }
    }
    let mut demote_pages = Vec::new();
    if !to_check.is_empty()
        && let Some(_still) = crate::watch::title_memory_reading_now()
    {
        for (page, st) in to_check {
            if valid_stretch(&st.shown, st.from, st.to).is_some_and(|(hit, _)| hit > 0) {
                demote_pages.push(page);
            }
        }
    }
    if trimmed_pages.is_empty() && demote_pages.is_empty() {
        return;
    }
    let mut demoted_count = 0u64;
    {
        let mut guard = state();
        let Some(s) = guard.as_mut() else {
            return;
        };
        for page in trimmed_pages {
            if let Some(entry) = s.pages.entries.get_mut(&page) {
                entry.needs_trim = false;
            }
        }
        let mut removed = Vec::new();
        for page in demote_pages {
            if s.pages.demote_page(page) {
                removed.push(page);
                demoted_count += 1;
            }
        }
        remove_gpu_only_batch(&removed);
    }
    bump_demote(DemoteReason::CpuRead, demoted_count);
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
    let mut rebuilt = vec![0u64; BITS / 64];
    for page in s.names.keys().copied().chain(s.pages.active_pages()) {
        let (word, b) = bit(page);
        rebuilt[word] |= b;
    }
    for (dst, val) in TRACKED.iter().zip(rebuilt) {
        dst.store(val, Ordering::Relaxed);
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
        let (gpu_only, observing, always) = s.pages.counts();
        let pieces = SELECTIVE_STATS[0].swap(0, Ordering::Relaxed) as f64 / over;
        let mb = SELECTIVE_STATS[1].swap(0, Ordering::Relaxed) as f64 / over / (1 << 20) as f64;
        tracing::info!(
            "selective copy-back (VICTORY_SELECTIVE_BACK, 64 KiB pages): pages gpu_only={gpu_only} observing={observing} always={always}; \
             skipped per frame {pieces:.1} pieces ({mb:.1} MB); totals: promoted={}, \
             demoted(read={}, write={}, layer={}, overlap={}); \
             obs(clean={}, unv_layer={}, unv_nolook={}); \
             pinned(written={}, ref_other={}, title_copy={}, store={}, other={}, cpu_read={}, stale_w={}, under_w={}, overlap={})",
            SELECTIVE_STATS[2].load(Ordering::Relaxed),
            SELECTIVE_STATS[3].load(Ordering::Relaxed),
            SELECTIVE_STATS[4].load(Ordering::Relaxed),
            SELECTIVE_STATS[5].load(Ordering::Relaxed),
            SELECTIVE_STATS[6].load(Ordering::Relaxed),
            SELECTIVE_DIAG[0].load(Ordering::Relaxed),
            SELECTIVE_DIAG[1].load(Ordering::Relaxed),
            SELECTIVE_DIAG[2].load(Ordering::Relaxed),
            SELECTIVE_DIAG[3].load(Ordering::Relaxed),
            SELECTIVE_DIAG[4].load(Ordering::Relaxed),
            SELECTIVE_DIAG[5].load(Ordering::Relaxed),
            SELECTIVE_DIAG[6].load(Ordering::Relaxed),
            SELECTIVE_DIAG[7].load(Ordering::Relaxed),
            SELECTIVE_DIAG[8].load(Ordering::Relaxed),
            SELECTIVE_DIAG[9].load(Ordering::Relaxed),
            SELECTIVE_DIAG[11].load(Ordering::Relaxed),
            SELECTIVE_DIAG[10].load(Ordering::Relaxed),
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
        for frame in 2..10 {
            assert_eq!(d.observe(BackObservation::CleanOwn { frame }), BackPolicy::AlwaysCopyBack);
        }
        assert!(!d.demote(), "was not GpuOnly");

        let mut promoted = SelectiveDecision::new(2, 2);
        promoted.observe(BackObservation::CleanOwn { frame: 1 });
        assert_eq!(promoted.observe(BackObservation::CleanOwn { frame: 2 }), BackPolicy::GpuOnly);
        assert!(promoted.demote());
        assert_eq!(promoted.policy(), BackPolicy::AlwaysCopyBack);
        assert!(!promoted.demote());
    }

    #[test]
    fn selective_page_map_isolates_pages_inside_shared_heap_and_handles_overlap_and_remap() {
        let mut map = SelectivePageMap::new(3, 2);
        const HEAP_ID: u64 = 10;
        const SUB_ID: u64 = 20;

        // Three 64 KiB pages inside the same 174 MiB heap (owner = HEAP_ID):
        // pages 100 and 101 stay GPU-only; page 102 sees a CPU write.
        for page in [100, 101, 102] {
            assert_eq!(
                map.observe_page(page, HEAP_ID, BackObservation::CleanOwn { frame: 1 }),
                PageTransition::None
            );
            assert_eq!(
                map.observe_page(page, HEAP_ID, BackObservation::CleanOwn { frame: 1 }),
                PageTransition::None
            );
        }
        assert_eq!(
            map.observe_page(100, HEAP_ID, BackObservation::CleanOwn { frame: 2 }),
            PageTransition::Promoted
        );
        assert_eq!(
            map.observe_page(101, HEAP_ID, BackObservation::CleanOwn { frame: 2 }),
            PageTransition::Promoted
        );
        assert_eq!(
            map.observe_page(102, HEAP_ID, BackObservation::ExternalTouch),
            PageTransition::None
        );
        assert_eq!(map.counts(), (2, 0, 1));
        assert_eq!(map.gpu_only_owner(100), Some(HEAP_ID));
        assert_eq!(map.gpu_only_owner(101), Some(HEAP_ID));
        assert_eq!(map.gpu_only_owner(102), None);

        // Creating an overlapping sub-buffer covering only page 101 demotes ONLY 101;
        // sibling page 100 inside the same heap stays GpuOnly!
        assert_eq!(map.demote_range_except(101, 101, SUB_ID), vec![101]);
        assert_eq!(map.gpu_only_owner(100), Some(HEAP_ID));
        assert_eq!(map.gpu_only_owner(101), None);
        assert_eq!(map.page_state(101), Some((HEAP_ID, BackPolicy::AlwaysCopyBack)));

        // Remapping page 100 removes it cleanly so new physical memory starts fresh.
        assert_eq!(map.remove_range(100, 100), vec![100]);
        assert_eq!(map.page_state(100), None);
        assert!(map.is_observing_or_new(100, HEAP_ID));

        // Dropping HEAP_ID cleans up all remaining entries owned by it.
        assert_eq!(map.unregister_owner(HEAP_ID), Vec::<usize>::new());
        assert_eq!(map.counts(), (0, 0, 0));
    }

    #[test]
    fn classify_observation_keeps_zero_change_under_neutral_and_pins_external_touches() {
        let base_seen = |layer: u8| Seen {
            id: 7,
            copy: (0x1000_0000, 16 << 20),
            page: 42,
            frame: 9,
            bytes: 4096,
            from: 0,
            to: 4096,
            shown: vec![42 * PAGE],
            open: true,
            own: true,
            carded: true,
            trimmed: true,
            clean: true,
            stamp: 1,
            layer,
        };
        // Untouched working set -> CleanOwn.
        let clean = Judged { written: false, looked: Some((0, 1)), busy: false };
        assert_eq!(classify_observation(&base_seen(0), &clean).0, BackObservation::CleanOwn { frame: 9 });

        // Self-UNDER scan (e.g. merge_under_writes with 0 changed runs) touched working set -> Unverified, NOT pinned.
        let hit = Judged { written: false, looked: Some((1, 1)), busy: false };
        assert_eq!(classify_observation(&base_seen(1 << UNDER), &hit).0, BackObservation::Unverified);

        // Untracked working-set hit (title CPU read) -> ExternalTouch.
        assert_eq!(classify_observation(&base_seen(0), &hit).0, BackObservation::ExternalTouch);

        // External readers (`REFRESH_OTHER`, `TITLE_COPY`, `STORE`) and CPU writes -> ExternalTouch.
        assert_eq!(classify_observation(&base_seen(1 << REFRESH_OTHER), &clean).0, BackObservation::ExternalTouch);
        assert_eq!(classify_observation(&base_seen(1 << TITLE_COPY), &clean).0, BackObservation::ExternalTouch);
        let written = Judged { written: true, looked: Some((0, 1)), busy: false };
        assert_eq!(classify_observation(&base_seen(0), &written).0, BackObservation::ExternalTouch);
    }

    #[test]
    fn on_copy_stale_ignores_pre_observing_writes_and_demotes_post_writes() {
        let mut map = SelectivePageMap::new(2, 2);
        const OWNER: u64 = 10;
        const OTHER_COPY: u64 = 20;

        // Page 50 enters Observing at stamp 100.
        assert_eq!(
            map.observe_page_with_sentinel_and_stamp(
                50,
                OWNER,
                BackObservation::CleanOwn { frame: 1 },
                None,
                100,
            ),
            PageTransition::None
        );
        // Stale pre-observing real write (stamp 50 <= 100) from a partial refresh must NOT pin.
        let (was_gpu, pinned, reason) = map.on_copy_stale_status(50, OWNER, 10, 100, 50);
        assert!(!was_gpu && !pinned && reason.is_none());
        assert_eq!(map.page_state(50), Some((OWNER, BackPolicy::Observing)));

        // Another shadow checking stale write must NOT pin as stale_w (deferred to REFRESH_OTHER).
        let (was_gpu, pinned, reason) = map.on_copy_stale_status(50, OTHER_COPY, 10, 120, 120);
        assert!(!was_gpu && !pinned && reason.is_none());
        assert_eq!(map.page_state(50), Some((OWNER, BackPolicy::Observing)));

        // Page 50 promotes at stamp 200.
        assert_eq!(
            map.observe_page_with_sentinel_and_stamp(
                50,
                OWNER,
                BackObservation::CleanOwn { frame: 2 },
                None,
                200,
            ),
            PageTransition::Promoted
        );
        // Pre-promotion lag on owner does not demote GpuOnly.
        let (was_gpu, pinned, reason) = map.on_copy_stale_status(50, OWNER, 100, 200, 50);
        assert!(!was_gpu && !pinned && reason.is_none());
        assert_eq!(map.page_state(50), Some((OWNER, BackPolicy::GpuOnly)));

        // Post-promotion real write demotes GpuOnly and requests force_full.
        let (was_gpu, pinned, reason) = map.on_copy_stale_status(50, OWNER, 200, 250, 250);
        assert!(was_gpu && !pinned && matches!(reason, Some(DemoteReason::CpuWrite)));
        assert_eq!(map.page_state(50), Some((OWNER, BackPolicy::AlwaysCopyBack)));

        // Page 51 observing at stamp 100 IS pinned when owner sees real write > 100.
        map.observe_page_with_sentinel_and_stamp(
            51,
            OWNER,
            BackObservation::CleanOwn { frame: 1 },
            None,
            100,
        );
        let (was_gpu, pinned, reason) = map.on_copy_stale_status(51, OWNER, 100, 150, 150);
        assert!(!was_gpu && pinned && matches!(reason, Some(DemoteReason::CpuWrite)));
        assert_eq!(map.page_state(51), Some((OWNER, BackPolicy::AlwaysCopyBack)));
    }
}
