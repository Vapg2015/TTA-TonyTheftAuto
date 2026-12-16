//! Integration tests for Task `02-cpu-thin-submit-heap-and-alderlake-wait`:
//! - `ThinSubmitLane` FIFO ordering, fence barriers, and bounded frame backpressure;
//! - Bindless sync (`VICTORY_SYNC_IN_PLACE`), texture pool (`VICTORY_TEXTURE_POOL`),
//!   WC copy-back skip (`VICTORY_WC_NO_BACK`), and soft views (`VICTORY_SOFT_VIEWS=copies`);
//! - Alder Lake `TPAUSE` / `WaitOnAddress` `monitorx`/`mwaitx` wait acceleration.

use std::ffi::OsStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_gpu::{
    DEFAULT_WC_NO_BACK_MIN_KB, ThinSubmitLane, is_soft_views_copies, is_sync_in_place_value,
    is_texture_pool_value, should_skip_wc_copy_back,
};

#[test]
fn thin_submit_lane_overlaps_frames_and_respects_fences() {
    let lane = Arc::new(ThinSubmitLane::new(2));
    let worker = lane.spawn_worker().expect("spawn thin submit worker");
    let order = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));

    // Frame 1: work -> signal fence 10 = 1 -> frame end
    let o1 = Arc::clone(&order);
    lane.enqueue_work(1, move || o1.lock().unwrap().push(1));
    lane.enqueue_fence_signal(10, 1);
    lane.mark_frame_end(1);

    // Frame 2: wait fence 10 == 1 -> work -> frame end
    lane.enqueue_fence_wait(10, 1);
    let o2 = Arc::clone(&order);
    lane.enqueue_work(2, move || o2.lock().unwrap().push(2));
    lane.mark_frame_end(2);

    // Frame 3: external fence 20 == 1 -> work -> frame end
    lane.enqueue_fence_wait(20, 1);
    let o3 = Arc::clone(&order);
    lane.enqueue_work(3, move || o3.lock().unwrap().push(3));
    lane.mark_frame_end(3);

    // Release external fence from another thread.
    std::thread::sleep(std::time::Duration::from_millis(10));
    lane.signal_external_fence(20, 1);

    lane.shutdown();
    worker.join().expect("join thin submit worker");

    assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);
    let stats = lane.stats();
    assert_eq!(stats.executed, 3);
    assert_eq!(stats.fence_signals, 1);
    assert_eq!(stats.fence_waits, 2);
    assert_eq!(stats.pending_items, 0);
}

#[test]
fn bindless_sync_pool_wc_and_soft_views_switches_validate_inputs() {
    assert!(is_sync_in_place_value(Some(OsStr::new("1"))));
    assert!(!is_sync_in_place_value(Some(OsStr::new("0"))));
    assert!(!is_sync_in_place_value(None));

    assert!(is_texture_pool_value(Some(OsStr::new("1")), None));
    assert!(!is_texture_pool_value(
        Some(OsStr::new("1")),
        Some(OsStr::new("0"))
    ));

    let min_bytes = DEFAULT_WC_NO_BACK_MIN_KB << 10;
    assert!(!should_skip_wc_copy_back(false, min_bytes, min_bytes * 2));
    assert!(!should_skip_wc_copy_back(true, min_bytes, min_bytes - 1));
    assert!(should_skip_wc_copy_back(true, min_bytes, min_bytes));

    assert!(is_soft_views_copies(Some(OsStr::new("copies"))));
    assert!(!is_soft_views_copies(Some(OsStr::new("1"))));
    assert!(!is_soft_views_copies(None));
}

#[cfg(windows)]
#[test]
fn alderlake_wait_wakes_on_fence_signal_and_respects_timeout() {
    let fence = Arc::new(AtomicU64::new(0));
    let signaler_fence = Arc::clone(&fence);

    // Timeout path when fence never reaches target.
    // SAFETY: `fence` is valid, aligned, and outlives the call.
    let timed_out = unsafe { victory_loader::alderlake_wait_u64(Arc::as_ptr(&fence), 99, 2) };
    assert!(!timed_out);

    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2));
        signaler_fence.store(42, Ordering::Release);
    });

    // SAFETY: `fence` is valid, aligned, and outlives the call.
    let woken = unsafe { victory_loader::alderlake_wait_u64(Arc::as_ptr(&fence), 42, 500) };
    handle.join().expect("join signaler");

    assert!(woken);
    victory_loader::tpause_cycles(128);
    let _ = victory_loader::has_waitpkg();
}
