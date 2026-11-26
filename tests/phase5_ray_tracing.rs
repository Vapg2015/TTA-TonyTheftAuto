//! Phase 5 regression suite: end-to-end ray tracing on wave32 hosts (NVIDIA RTX 4070)
//! — dynamic ResourceHeap descriptor address lookup (`SLOT_VIEW_ADDRESSES`),
//! raw 40-bit title memory allocation tracking and bounded extent pre-mapping,
//! and wave-uniform control-flow lowering invariants.

#[cfg(windows)]
use victory_gpu::{
    DEFAULT_COMMIT_FLOOR_MIB, DEFAULT_MAX_COPIES, DEFAULT_PREMAP_MIB, allocation_extent,
    has_commit_headroom, plan_premap_cells, title_memory_alloc, title_memory_free,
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
    assert_eq!(DEFAULT_MAX_COPIES, 256);
    assert_eq!(DEFAULT_COMMIT_FLOOR_MIB, 1024);

    // Commit headroom guard preserves >= 1 GiB free OS commit (0 disables).
    assert!(has_commit_headroom(1024 * MIB, DEFAULT_COMMIT_FLOOR_MIB * MIB));
    assert!(!has_commit_headroom(321 * MIB, DEFAULT_COMMIT_FLOOR_MIB * MIB));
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
