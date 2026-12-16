//! Thin background submission lane (`VICTORY_THIN=1`).
//!
//! Overlaps CPU Frame N+1 command recording with GPU Frame N submission by
//! queuing list work, fence waits, and fence signals in strict FIFO order with
//! bounded frame backpressure.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Returns `true` when an environment variable value enables thin submission (`"1"`).
pub fn is_thin_env_value(val: Option<&OsStr>) -> bool {
    val.is_some_and(|v| v == "1")
}

/// Whether thin list recording and background submission is enabled (`VICTORY_THIN=1`).
pub fn thin_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = is_thin_env_value(std::env::var_os("VICTORY_THIN").as_deref());
        if on {
            tracing::info!("thin list submission lane enabled (VICTORY_THIN=1)");
        }
        on
    })
}

/// Snapshot of [`ThinSubmitLane`] throughput and backpressure counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThinLaneStats {
    pub enqueued: u64,
    pub executed: u64,
    pub fence_signals: u64,
    pub fence_waits: u64,
    pub backpressure_waits: u64,
    pub in_flight_frames: usize,
    pub pending_items: usize,
}

enum ThinItem {
    Work {
        frame_id: u64,
        work: Box<dyn FnOnce() + Send>,
    },
    FenceWait {
        fence_id: u64,
        value: u64,
    },
    FenceSignal {
        fence_id: u64,
        value: u64,
    },
    FrameEnd {
        frame_id: u64,
    },
}

struct LaneState {
    queue: VecDeque<(u64, ThinItem)>,
    fences: HashMap<u64, u64>,
    active_frames: BTreeMap<u64, usize>,
    next_seq: u64,
    enqueued: u64,
    executed: u64,
    fence_signals: u64,
    fence_waits: u64,
    backpressure_waits: u64,
    closed: bool,
}

impl LaneState {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            fences: HashMap::new(),
            active_frames: BTreeMap::new(),
            next_seq: 1,
            enqueued: 0,
            executed: 0,
            fence_signals: 0,
            fence_waits: 0,
            backpressure_waits: 0,
            closed: false,
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.enqueued = self.enqueued.saturating_add(1);
        seq
    }
}

/// Ordered, bounded-in-flight submission lane for overlapping CPU recording and
/// host D3D12 queue submission.
pub struct ThinSubmitLane {
    max_in_flight_frames: usize,
    state: Mutex<LaneState>,
    wake_worker: Condvar,
    wake_producer: Condvar,
    worker_running: AtomicBool,
}

impl ThinSubmitLane {
    /// Creates a lane allowing at most `max_in_flight_frames` distinct frames
    /// queued ahead of completion (clamped to at least 1).
    pub fn new(max_in_flight_frames: usize) -> Self {
        Self {
            max_in_flight_frames: max_in_flight_frames.max(1),
            state: Mutex::new(LaneState::new()),
            wake_worker: Condvar::new(),
            wake_producer: Condvar::new(),
            worker_running: AtomicBool::new(false),
        }
    }

    /// Enqueues a unit of work associated with `frame_id`.
    ///
    /// If `max_in_flight_frames` distinct frames are already pending and
    /// `frame_id` is a new frame, waits until an earlier frame drains.
    pub fn enqueue_work(&self, frame_id: u64, work: impl FnOnce() + Send + 'static) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.closed
            && !guard.active_frames.contains_key(&frame_id)
            && guard.active_frames.len() >= self.max_in_flight_frames
        {
            guard.backpressure_waits = guard.backpressure_waits.saturating_add(1);
            guard = self
                .wake_producer
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
        let seq = guard.alloc_seq();
        *guard.active_frames.entry(frame_id).or_insert(0) += 1;
        guard.queue.push_back((
            seq,
            ThinItem::Work {
                frame_id,
                work: Box::new(work),
            },
        ));
        self.wake_worker.notify_one();
        seq
    }

    /// Enqueues a fence wait barrier; subsequent items will not execute until
    /// `fence_id` reaches at least `value`.
    pub fn enqueue_fence_wait(&self, fence_id: u64, value: u64) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = guard.alloc_seq();
        guard
            .queue
            .push_back((seq, ThinItem::FenceWait { fence_id, value }));
        self.wake_worker.notify_one();
        seq
    }

    /// Enqueues a fence signal in FIFO order behind all preceding items.
    pub fn enqueue_fence_signal(&self, fence_id: u64, value: u64) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = guard.alloc_seq();
        guard
            .queue
            .push_back((seq, ThinItem::FenceSignal { fence_id, value }));
        self.wake_worker.notify_one();
        seq
    }

    /// Marks the end of `frame_id`, releasing its in-flight slot once drained.
    pub fn mark_frame_end(&self, frame_id: u64) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = guard.alloc_seq();
        guard.queue.push_back((seq, ThinItem::FrameEnd { frame_id }));
        self.wake_worker.notify_one();
        seq
    }

    /// Signals a fence directly (e.g., from an external GPU or copy-queue completion)
    /// and wakes the submission worker.
    pub fn signal_external_fence(&self, fence_id: u64, value: u64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.fences.entry(fence_id).or_insert(0);
        if value > *entry {
            *entry = value;
        }
        self.wake_worker.notify_all();
    }

    /// Returns the highest signalled value observed for `fence_id`.
    pub fn fence_value(&self, fence_id: u64) -> u64 {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.fences.get(&fence_id).copied().unwrap_or(0)
    }

    /// Processes at most one ready item from the head of the queue.
    ///
    /// Returns `false` if the queue is empty or blocked on an unmet `FenceWait`.
    pub fn step_once(&self) -> bool {
        let item = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match guard.queue.front() {
                None => return false,
                Some((_, ThinItem::FenceWait { fence_id, value })) => {
                    let current = guard.fences.get(fence_id).copied().unwrap_or(0);
                    if current < *value {
                        return false;
                    }
                    let (_, popped) = guard.queue.pop_front().expect("front existed");
                    guard.fence_waits = guard.fence_waits.saturating_add(1);
                    popped
                }
                Some(_) => {
                    let (_, popped) = guard.queue.pop_front().expect("front existed");
                    popped
                }
            }
        };

        match item {
            ThinItem::Work { frame_id, work } => {
                work();
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.executed = guard.executed.saturating_add(1);
                if let Some(count) = guard.active_frames.get_mut(&frame_id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        guard.active_frames.remove(&frame_id);
                        self.wake_producer.notify_all();
                    }
                }
            }
            ThinItem::FenceWait { .. } => {}
            ThinItem::FenceSignal { fence_id, value } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let entry = guard.fences.entry(fence_id).or_insert(0);
                if value > *entry {
                    *entry = value;
                }
                guard.fence_signals = guard.fence_signals.saturating_add(1);
                self.wake_worker.notify_all();
            }
            ThinItem::FrameEnd { frame_id } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.active_frames.remove(&frame_id);
                self.wake_producer.notify_all();
            }
        }
        true
    }

    /// Drains all ready items until the queue is empty or blocked on an unmet fence.
    pub fn drain_ready(&self) -> usize {
        let mut count = 0usize;
        while self.step_once() {
            count += 1;
        }
        count
    }

    /// Spawns a dedicated background worker thread for this lane.
    pub fn spawn_worker(self: &Arc<Self>) -> std::io::Result<std::thread::JoinHandle<()>> {
        let lane = Arc::clone(self);
        lane.worker_running.store(true, Ordering::Release);
        std::thread::Builder::new()
            .name("victory-thin-submit".to_owned())
            .spawn(move || {
                loop {
                    if lane.drain_ready() > 0 {
                        continue;
                    }
                    let mut guard = lane.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.closed && lane.can_exit_locked(&guard) {
                        break;
                    }
                    guard = lane
                        .wake_worker
                        .wait(guard)
                        .unwrap_or_else(|e| e.into_inner());
                    if guard.closed && lane.can_exit_locked(&guard) {
                        break;
                    }
                }
                lane.worker_running.store(false, Ordering::Release);
            })
    }

    fn can_exit_locked(&self, guard: &LaneState) -> bool {
        match guard.queue.front() {
            None => true,
            Some((_, ThinItem::FenceWait { fence_id, value })) => {
                guard.fences.get(fence_id).copied().unwrap_or(0) < *value
            }
            Some(_) => false,
        }
    }

    /// Signals shutdown and wakes any waiting producer or worker threads.
    pub fn shutdown(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        self.wake_worker.notify_all();
        self.wake_producer.notify_all();
    }

    /// Returns a consistent snapshot of lane statistics.
    pub fn stats(&self) -> ThinLaneStats {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ThinLaneStats {
            enqueued: guard.enqueued,
            executed: guard.executed,
            fence_signals: guard.fence_signals,
            fence_waits: guard.fence_waits,
            backpressure_waits: guard.backpressure_waits,
            in_flight_frames: guard.active_frames.len(),
            pending_items: guard.queue.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{ThinSubmitLane, is_thin_env_value};

    #[test]
    fn thin_env_only_matches_one() {
        assert!(is_thin_env_value(Some(OsStr::new("1"))));
        assert!(!is_thin_env_value(Some(OsStr::new("0"))));
        assert!(!is_thin_env_value(Some(OsStr::new("true"))));
        assert!(!is_thin_env_value(None));
    }

    #[test]
    fn lane_preserves_fifo_order_across_fence_waits() {
        let lane = ThinSubmitLane::new(2);
        let log = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));

        let l1 = Arc::clone(&log);
        lane.enqueue_work(1, move || l1.lock().unwrap().push(1));
        lane.enqueue_fence_wait(7, 1);
        let l2 = Arc::clone(&log);
        lane.enqueue_work(1, move || l2.lock().unwrap().push(2));
        lane.enqueue_fence_signal(7, 2);

        assert_eq!(lane.drain_ready(), 1);
        assert_eq!(*log.lock().unwrap(), vec![1]);
        assert_eq!(lane.fence_value(7), 0);

        lane.signal_external_fence(7, 1);
        assert_eq!(lane.drain_ready(), 3);
        assert_eq!(*log.lock().unwrap(), vec![1, 2]);
        assert_eq!(lane.fence_value(7), 2);
    }

    #[test]
    fn worker_drains_concurrent_frames_with_backpressure() {
        let lane = Arc::new(ThinSubmitLane::new(1));
        let worker = lane.spawn_worker().expect("spawn worker");
        let ran = Arc::new(AtomicU64::new(0));

        for frame in 1..=4 {
            let counter = Arc::clone(&ran);
            lane.enqueue_work(frame, move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            lane.mark_frame_end(frame);
        }

        lane.shutdown();
        worker.join().expect("worker join");

        assert_eq!(ran.load(Ordering::SeqCst), 4);
        let stats = lane.stats();
        assert_eq!(stats.executed, 4);
        assert_eq!(stats.pending_items, 0);
        assert_eq!(stats.in_flight_frames, 0);
    }
}
