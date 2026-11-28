//! Phase 5 regression suite: end-to-end ray tracing on wave32 hosts (NVIDIA RTX 4070)
//! — dynamic ResourceHeap descriptor address lookup (`SLOT_VIEW_ADDRESSES`),
//! raw 40-bit title memory allocation tracking and bounded extent pre-mapping,
//! and wave-uniform control-flow lowering invariants.

#[cfg(windows)]
use victory_gpu::{
    AUTO_QUARANTINE_CLEAN_FRAMES, CopySlotPool, DEFAULT_COMMIT_FLOOR_MIB, DEFAULT_MAX_COPIES,
    DEFAULT_PREMAP_MIB, DEFAULT_RAW_WRITEBACK, MAX_COPIES_LIMIT, allocation_extent,
    allow_raw_memory_writeback, allow_tracked_mapping, code_stores_raw_memory,
    has_commit_headroom, is_tracked_title, partition_quarantine_batches, plan_premap_cells,
    should_bulk_refresh, should_premap_root_views, should_scan_speculative_constants,
    title_memory_alloc, title_memory_free, title_memory_reserve, title_memory_unreserve,
};
use victory_shader::emit::{
    MEMORY_PAGES, SLOT_FAULTS, SLOT_MEMORY, SLOT_STRIDES, SLOT_VIEW_ADDRESSES,
};

#[test]
fn ray_tracing_root_srv_slots_are_distinct_and_non_overlapping() {
    let slots = [SLOT_STRIDES, SLOT_MEMORY, SLOT_FAULTS, SLOT_VIEW_ADDRESSES];
    for i in 0..slots.len() {
        for j in (i + 1)..slots.len() {
            assert_ne!(
                slots[i], slots[j],
                "internal root descriptor slots must never collide"
            );
        }
    }
    assert_eq!(SLOT_VIEW_ADDRESSES, 252);
    assert_eq!(MEMORY_PAGES, 1 << 21);
}

#[cfg(windows)]
#[test]
fn raw_memory_premap_covers_full_bvh_allocation_and_bounds_large_pools() {
    const MIB: u64 = 1 << 20;
    assert_eq!(DEFAULT_PREMAP_MIB, 8);
    assert_eq!(MAX_COPIES_LIMIT, 2047);
    assert_eq!(DEFAULT_MAX_COPIES, 896);
    assert_eq!(DEFAULT_COMMIT_FLOOR_MIB, 256);
    const { assert!(!DEFAULT_RAW_WRITEBACK) };

    // Commit headroom guard preserves >= 256 MiB free OS commit without starving
    // under Windows' ~550 MiB dynamic-pagefile cushion (0 disables).
    assert!(has_commit_headroom(552 * MIB, DEFAULT_COMMIT_FLOOR_MIB * MIB));
    assert!(has_commit_headroom(256 * MIB, DEFAULT_COMMIT_FLOOR_MIB * MIB));
    assert!(!has_commit_headroom(128 * MIB, DEFAULT_COMMIT_FLOOR_MIB * MIB));
    assert!(has_commit_headroom(0, 0));

    // 1) An 8 MiB BVH structure allocation fits within the 8 MiB default cap:
    // naming an address near the end still pre-maps the header cell at the start.
    // Stay strictly below the 128 GiB directory ceiling (0x20_0000_0000).
    let bvh_base = 0x1a_0000_0000u64;
    title_memory_free(bvh_base, 64 * MIB);
    title_memory_alloc(bvh_base, 8 * MIB);
    let span = allocation_extent(bvh_base + 6 * MIB);
    assert_eq!(span, Some((bvh_base, 8 * MIB)));

    let cells = plan_premap_cells(bvh_base + 6 * MIB + 0x100, span, DEFAULT_PREMAP_MIB * MIB);
    assert_eq!(
        cells,
        vec![bvh_base, bvh_base + 4 * MIB],
        "entire 8 MiB BVH allocation must be pre-mapped before first dispatch"
    );

    // 2) A 512 MiB pool must NOT exhaust COPIES: pre-mapping stays capped to 8 MiB
    // centered around the named address (1 cell behind + address cell).
    let pool_base = 0x1b_0000_0000u64;
    title_memory_free(pool_base, 512 * MIB);
    title_memory_alloc(pool_base, 512 * MIB);
    let pool_span = allocation_extent(pool_base + 128 * MIB);
    assert_eq!(pool_span, Some((pool_base, 512 * MIB)));

    let bounded = plan_premap_cells(
        pool_base + 128 * MIB + 0x40,
        pool_span,
        DEFAULT_PREMAP_MIB * MIB,
    );
    assert_eq!(bounded.len(), 2);
    assert_eq!(bounded, vec![pool_base + 124 * MIB, pool_base + 128 * MIB]);

    // 3) Freeing a middle slice splits the tracked allocation cleanly.
    title_memory_alloc(bvh_base + 8 * MIB, 4 * MIB);
    title_memory_free(bvh_base + 4 * MIB, 4 * MIB);
    assert_eq!(allocation_extent(bvh_base + MIB), Some((bvh_base, 4 * MIB)));
    assert_eq!(allocation_extent(bvh_base + 5 * MIB), None);
    assert_eq!(
        allocation_extent(bvh_base + 9 * MIB),
        Some((bvh_base + 8 * MIB, 4 * MIB))
    );

    // Clean up synthetic test entries from the process-wide allocation map.
    title_memory_free(bvh_base, 12 * MIB);
    title_memory_free(pool_base, 512 * MIB);
}

#[cfg(windows)]
#[test]
fn raw_memory_premap_clamps_directory_upper_bound_and_supports_legacy_mode() {
    const MIB: u64 = 1 << 20;
    const PAGE: u64 = 1 << 16;
    let max_addr = u64::from(MEMORY_PAGES - 1) * PAGE;

    // Address past the 128 GiB directory limit produces zero cells.
    assert!(plan_premap_cells(max_addr, Some((max_addr, 8 * MIB)), 16 * MIB).is_empty());

    // Legacy mode (max_bytes = 0) yields only the address's cell and the following 4 MiB cell.
    let addr = 0x12_0080_2000u64;
    assert_eq!(
        plan_premap_cells(addr, Some((0x12_0000_0000, 64 * MIB)), 0),
        vec![0x12_0080_0000, 0x12_00c0_0000]
    );
}

#[cfg(windows)]
#[test]
fn raw_memory_store_classification_excludes_read_only_ray_traversal_shaders() {
    fn encode(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
    const S_ENDPGM: u32 = 0xBF81_0000;
    // Traversal shader: reads BVH nodes via global_load_dword, stores shadow/lighting
    // output to a normal Mubuf UAV (`buffer_store_dword`) -> MUST NOT mark SLOT_MEMORY written.
    let traversal = encode(&[
        0xDC00_0000 | (0x00c << 18) | (2 << 14),
        0x007F_0000,
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16,
        S_ENDPGM,
    ]);
    assert!(!code_stores_raw_memory(&traversal));

    // BVH builder shader: writes nodes via global_store_dword -> MUST mark SLOT_MEMORY written.
    let builder_store = encode(&[
        0xDC00_0000 | (0x01c << 18) | (2 << 14),
        0x007F_0000,
        S_ENDPGM,
    ]);
    assert!(code_stores_raw_memory(&builder_store));

    // BVH builder atomic: global_atomic_add -> MUST mark SLOT_MEMORY written.
    let builder_atomic = encode(&[
        0xDC00_0000 | (0x032 << 18) | (2 << 14),
        0x007F_0000,
        S_ENDPGM,
    ]);
    assert!(code_stores_raw_memory(&builder_atomic));
}

#[cfg(windows)]
#[test]
fn traversal_skips_bulk_refresh_and_auto_quarantine_gates_full_mode_until_converged() {
    // While the BVH builder is active, read-only traversal lists do not bulk-refresh
    // all BVH copies and do not scan root constants speculatively; builder/writer
    // lists and legacy override still bulk-refresh.
    assert!(!should_bulk_refresh(false, false, true, false));
    assert!(should_bulk_refresh(true, false, true, false));
    assert!(should_bulk_refresh(false, true, true, false));
    assert!(should_bulk_refresh(false, false, false, false));
    assert!(should_bulk_refresh(false, false, true, true));
    assert!(should_scan_speculative_constants(true));
    assert!(!should_scan_speculative_constants(false));
    assert!(should_premap_root_views(true));
    assert!(!should_premap_root_views(false));

    // Default GPU-only BVH mode (`raw_writeback_opt_in = false`) keeps BVH
    // builder writes strictly on host GPU Shadow copies (0 loose-window CPU
    // compare, zero delayed-relay writeback races).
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

    // Opt-in writeback (`VICTORY_BVH_RAW_WRITEBACK=1`) waits for
    // AUTO_QUARANTINE_CLEAN_FRAMES zero-fault frames with healthy OS commit
    // AND spare copy-table capacity (`!at_capacity`) before enabling CPU copy-back.
    assert!(!allow_raw_memory_writeback(
        true,
        0,
        false,
        false,
        true,
        true,
    ));
    assert!(!allow_raw_memory_writeback(
        true,
        AUTO_QUARANTINE_CLEAN_FRAMES - 1,
        false,
        false,
        true,
        true,
    ));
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
    assert!(allow_raw_memory_writeback(
        true,
        0,
        true,
        true,
        false,
        true,
    ));
}

#[cfg(windows)]
#[test]
fn xmem_virtual_reservations_are_tracked_without_polluting_premap_extents() {
    const MIB: u64 = 1 << 20;
    let base = 0x19_0000_0000u64;
    title_memory_free(base, 32 * MIB);
    title_memory_unreserve(base, 32 * MIB);

    assert!(!is_tracked_title(base + 4 * MIB));
    title_memory_reserve(base, 32 * MIB);
    // Reserved-only range is recognized as title memory once a page is committed,
    // without causing `allocation_extent` to pre-map uncommitted 4 MiB cells or
    // allowing speculative root constants to burn copy slots inside it.
    assert!(is_tracked_title(base + 4 * MIB));
    assert_eq!(allocation_extent(base + 4 * MIB), None);
    assert!(!allow_tracked_mapping(
        true,
        allocation_extent(base + 4 * MIB).is_some(),
        is_tracked_title(base + 4 * MIB),
    ));
    assert!(allow_tracked_mapping(
        false,
        allocation_extent(base + 4 * MIB).is_some(),
        is_tracked_title(base + 4 * MIB),
    ));

    title_memory_unreserve(base, 32 * MIB);
    assert!(!is_tracked_title(base + 4 * MIB));
}

#[cfg(windows)]
#[test]
fn quarantine_batch_partition_and_copy_slot_recycling_protect_card_and_ram() {
    // Mixed submissions containing both normal card-backed GPU writes and
    // quarantined BVH builder writes must split into isolated batches so
    // `CHECK LIST` never compares stale `card.before` hashes against builder writes.
    assert_eq!(
        partition_quarantine_batches(&[(false, true), (true, false), (false, true)]),
        vec![0..1, 1..2, 2..3]
    );
    // Unmixed submissions stay in a single batch with zero splitting overhead.
    let normal_only = partition_quarantine_batches(&[(false, true), (false, false), (false, true)]);
    assert_eq!(normal_only.len(), 1);
    assert_eq!(normal_only[0], 0..3);
    let quarantined_only = partition_quarantine_batches(&[(true, false), (true, false)]);
    assert_eq!(quarantined_only.len(), 1);
    assert_eq!(quarantined_only[0], 0..2);

    // Unmapped cutscene windows retired behind GPU watermarks must NOT be
    // recycled while in-flight work can still index their descriptor slot, and
    // MUST recycle cleanly once all three queues (direct, copy-up, copy-down)
    // have passed the retirement watermark.
    let mut pool = CopySlotPool::new();
    assert_eq!(pool.allocate(2), Some(0));
    assert_eq!(pool.allocate(2), Some(1));
    assert_eq!(pool.allocate(2), None);
    let rev_before = pool.revision();
    pool.retire(0, (10, 4, 7));
    assert_eq!(pool.active(), 1);
    assert_eq!(pool.pending_retired(), 1);
    assert!(pool.revision() > rev_before);
    // Copy-down queue not caught up yet: slot 0 stays quarantined from reuse.
    assert_eq!(pool.drain_buried((10, 4, 6)), 0);
    assert_eq!(pool.allocate(2), Some(2));
    assert_eq!(pool.active(), 2);
    // Once all queues pass (10, 4, 7), slot 0 re-enters the free pool and is reused.
    assert_eq!(pool.drain_buried((10, 4, 7)), 1);
    pool.retire(1, (11, 4, 7));
    assert_eq!(pool.allocate(2), Some(0));
    assert_eq!(pool.active(), 2);
}
