//! Phase 2 submit-thread, CPU↔GPU traffic, and Intel i7-12700KF threading
//! integration tests in `/tests`:
//! - event-driven absent-block caching policy and commit-notification hook
//!   (`parse_absent_ms`, `absent_note_valid`, `title_memory_committed`,
//!   `XMemVirtualAlloc`);
//! - adaptive selective copy-back state machine (`SelectiveDecision`,
//!   `BackPolicy`, `BackObservation`);
//! - hybrid Alder Lake (8P/16T + 4E) CPU-set selection (`select_fast_cpu_sets`,
//!   `select_slow_cpu_sets`, `fast_core_count`, `slow_core_count`) and
//!   DirectStorage worker-pool sizing (`choose_worker_count`).

#![cfg(windows)]

use victory_gpu::framelog::{
    fast_core_count, select_fast_cpu_sets, select_slow_cpu_sets, slow_core_count, slow_cores_min,
};
use victory_gpu::{
    ABSENT_EVENT_ONLY, BackObservation, BackPolicy, PageTransition, SelectiveDecision,
    SelectivePageMap, absent_note_valid, parse_absent_ms, title_memory_committed,
};
use victory_hle::modules::dstorage::choose_worker_count;
use victory_hle::modules::xmem::XMemVirtualAlloc;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualFree(address: *mut std::ffi::c_void, size: usize, free_type: u32) -> i32;
}

#[test]
fn absent_event_cache_policy_and_xmem_commit_round_trip() {
    assert_eq!(parse_absent_ms(None), ABSENT_EVENT_ONLY);
    assert_eq!(parse_absent_ms(Some("event")), ABSENT_EVENT_ONLY);
    assert_eq!(parse_absent_ms(Some("0")), ABSENT_EVENT_ONLY);
    assert_eq!(parse_absent_ms(Some("500")), 500);
    assert_eq!(parse_absent_ms(Some("120000")), 60_000);

    // Event-only mode never expires by wall-clock time; TTL mode expires cleanly.
    assert!(absent_note_valid(100, 10_000_000, ABSENT_EVENT_ONLY));
    assert!(absent_note_valid(100, 599, 500));
    assert!(!absent_note_valid(100, 600, 500));
    assert!(!absent_note_valid(100, 100, 0));

    // Real XMemVirtualAlloc reserve -> commit -> free exercises `title_memory_committed`
    // without crashing or misclassifying private memory.
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const SIZE: usize = 2 * 64 * 1024;

    let reserved = XMemVirtualAlloc(std::ptr::null_mut(), SIZE, MEM_RESERVE, 0, PAGE_READWRITE);
    assert!(!reserved.is_null(), "XMemVirtualAlloc reserve must succeed");
    let committed = XMemVirtualAlloc(reserved, SIZE, MEM_COMMIT, 0, PAGE_READWRITE);
    assert_eq!(committed, reserved, "XMemVirtualAlloc commit must succeed");

    // SAFETY: `committed` points to `SIZE` bytes of writable committed memory.
    unsafe {
        committed.cast::<u8>().write(0xA5);
        assert_eq!(committed.cast::<u8>().read(), 0xA5);
    }

    // Explicit notification on the same range remains idempotent and safe.
    title_memory_committed(committed as usize, SIZE);
    // SAFETY: `reserved` was returned by `XMemVirtualAlloc(..., MEM_RESERVE, ...)`.
    assert_ne!(unsafe { VirtualFree(reserved, 0, MEM_RELEASE) }, 0);
}

#[test]
fn selective_copy_back_state_machine_promotes_and_demotes_safely() {
    let mut decision = SelectiveDecision::new(8, 4);
    assert_eq!(decision.policy(), BackPolicy::Observing);

    // Unverified stores (e.g. non-view memory) never promote the buffer.
    for _ in 0..20 {
        assert_eq!(
            decision.observe(BackObservation::Unverified),
            BackPolicy::Observing
        );
    }

    // Clean probes all on one frame satisfy look count but not distinct-frame count.
    for _ in 0..10 {
        assert_eq!(
            decision.observe(BackObservation::CleanOwn { frame: 1 }),
            BackPolicy::Observing
        );
    }
    assert_eq!(decision.clean_frames(), 1);

    // Completing 4 distinct clean frames promotes to `GpuOnly`.
    for frame in 2..=3 {
        assert_eq!(
            decision.observe(BackObservation::CleanOwn { frame }),
            BackPolicy::Observing
        );
    }
    assert_eq!(
        decision.observe(BackObservation::CleanOwn { frame: 4 }),
        BackPolicy::GpuOnly
    );

    // Demotion on CPU read/write/overlap is permanent.
    assert!(decision.demote());
    assert_eq!(decision.policy(), BackPolicy::AlwaysCopyBack);
    assert!(!decision.demote());
    assert_eq!(
        decision.observe(BackObservation::CleanOwn { frame: 100 }),
        BackPolicy::AlwaysCopyBack
    );

    // An external touch during observation pins to `AlwaysCopyBack` immediately.
    let mut observed = SelectiveDecision::new(4, 2);
    assert_eq!(
        observed.observe(BackObservation::CleanOwn { frame: 1 }),
        BackPolicy::Observing
    );
    assert_eq!(
        observed.observe(BackObservation::ExternalTouch),
        BackPolicy::AlwaysCopyBack
    );
}

#[test]
fn i7_12700kf_hybrid_core_selection_and_dstorage_worker_sizing() {
    // Simulated Intel i7-12700KF topology: 16 P-core logical threads (class 1) + 4 E-cores (class 0).
    let mut alder_lake = Vec::new();
    for lp in 0..16u8 {
        alder_lake.push((256 + u32::from(lp), lp, 1u8));
    }
    for lp in 16..20u8 {
        alder_lake.push((256 + u32::from(lp), lp, 0u8));
    }

    let fast = select_fast_cpu_sets(&alder_lake);
    let slow = select_slow_cpu_sets(&alder_lake, 4);
    assert_eq!(fast.len(), 16);
    assert_eq!(slow.len(), 4);
    // Old hardcoded threshold of 8 rejected i7-12700KF's 4 E-cores; 4 accepts them.
    assert!(select_slow_cpu_sets(&alder_lake, 8).is_empty());

    // DirectStorage pool scales 1:1 to E-cores when VICTORY_DISK_CORES=slow is active,
    // avoiding 20 decompression threads competing for 4 E-cores.
    assert_eq!(choose_worker_count(20, slow.len(), 4, true, None), 4);
    assert_eq!(choose_worker_count(20, slow.len(), 4, false, None), 20);
    assert_eq!(choose_worker_count(20, slow.len(), 4, true, Some("6")), 6);

    // Real host CPU query must succeed with at least one fast logical core and sane min_slow.
    assert!(fast_core_count() >= 1);
    assert!(slow_cores_min() >= 1);
    let _ = slow_core_count();
}

#[test]
fn selective_page_map_promotes_gpu_private_pages_inside_shared_174mib_heap() {
    // Mirrors the real title layout observed in live diagnostics: a large shared
    // heap (174 MiB = 2,784 x 64 KiB pages) holding GPU-private shader outputs,
    // CPU-written regions, and smaller overlapping sub-buffers simultaneously.
    let mut pages = SelectivePageMap::new(4, 2);
    const HEAP_OWNER: u64 = 1;
    const SUB_BUFFER_OWNER: u64 = 2;
    let base_page = 0x2d56_0000usize / (64 * 1024);
    let gpu_page_a = base_page + 10;
    let gpu_page_b = base_page + 11;
    let cpu_page = base_page + 12;
    let overlap_page = base_page + 13;

    for frame in 1..=2u64 {
        for _ in 0..2 {
            for p in [gpu_page_a, gpu_page_b, overlap_page] {
                pages.observe_page(p, HEAP_OWNER, BackObservation::CleanOwn { frame });
            }
        }
    }
    assert_eq!(pages.gpu_only_owner(gpu_page_a), Some(HEAP_OWNER));
    assert_eq!(pages.gpu_only_owner(gpu_page_b), Some(HEAP_OWNER));
    assert_eq!(pages.gpu_only_owner(overlap_page), Some(HEAP_OWNER));

    // CPU write to `cpu_page` stays isolated; sibling GPU-only pages stay promoted.
    assert_eq!(
        pages.observe_page(cpu_page, HEAP_OWNER, BackObservation::ExternalTouch),
        PageTransition::None
    );
    assert_eq!(pages.page_state(cpu_page), Some((HEAP_OWNER, BackPolicy::AlwaysCopyBack)));
    assert_eq!(pages.gpu_only_owner(gpu_page_a), Some(HEAP_OWNER));

    // Materializing an overlapping sub-buffer on `overlap_page` demotes ONLY `overlap_page`.
    assert_eq!(
        pages.demote_range_except(overlap_page, overlap_page, SUB_BUFFER_OWNER),
        vec![overlap_page]
    );
    assert_eq!(pages.gpu_only_owner(overlap_page), None);
    assert_eq!(pages.gpu_only_owner(gpu_page_a), Some(HEAP_OWNER));
    assert_eq!(pages.gpu_only_owner(gpu_page_b), Some(HEAP_OWNER));

    // A second host copy writing directly to `gpu_page_b` triggers immediate overlap demotion.
    assert_eq!(
        pages.observe_page(gpu_page_b, SUB_BUFFER_OWNER, BackObservation::CleanOwn { frame: 5 }),
        PageTransition::DemotedOverlap
    );
    assert_eq!(pages.gpu_only_owner(gpu_page_b), None);
    assert_eq!(pages.gpu_only_owner(gpu_page_a), Some(HEAP_OWNER));

    // Late CPU write or remap on `gpu_page_a` demotes / clears cleanly.
    assert!(pages.demote_page(gpu_page_a));
    assert_eq!(pages.gpu_only_owner(gpu_page_a), None);
    assert!(!pages.demote_page(gpu_page_a));
    pages.remove_range(gpu_page_a, gpu_page_a);
    assert!(pages.is_observing_or_new(gpu_page_a, HEAP_OWNER));
}
