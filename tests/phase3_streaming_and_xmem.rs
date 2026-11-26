//! Phase 3 streaming stutter elimination & xmem alias batching integration tests in `/tests`:
//! - batched `CopyPageMappingsBatchX` execution (`map_alias_batch_coalesced`) across
//!   fragmented 64 KiB placeholders (`MEM_COALESCE_PLACEHOLDERS`), non-contiguous physical
//!   slices, partial unmapping of coalesced multi-page views, `Repeat` blank-page mappings,
//!   and no-op skipping;
//! - cumulative per-frame texture upload budget smoothing (`texture_stage_budget`) that
//!   caps 3D gameplay spikes while preserving loading-screen throughput.

#![cfg(windows)]

use victory_gpu::resource::AliasOp;
use victory_gpu::texture_stage_budget;
use victory_hle::modules::xmem::{
    XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc,
    map_alias_batch_coalesced,
};

const PAGE: usize = 64 * 1024;
const MEM_RESERVE: u32 = 0x2000;
const PAGES_64K: u32 = 0x2040_0000;
const PAGE_READWRITE: u32 = 0x04;

#[test]
fn batched_page_mapping_coalesces_safely_without_cross_page_corruption() {
    let mut pages = [0usize; 6];
    let mut count = pages.len();
    assert_eq!(
        XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()),
        1
    );
    assert_eq!(count, 6);

    let reserve = |n: usize| {
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            n * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!p.is_null(), "64 KiB placeholder reservation must succeed");
        p
    };
    let pool = reserve(6);
    let tiled = reserve(6);
    assert_eq!(XMemMapPhysicalPages(pool, 6, pages.as_ptr()), pool);

    // Stamp each physical page with a unique signature at start and end of the 64 KiB page.
    for (idx, _) in pages.iter().enumerate() {
        let sig = (0x40 + idx) as u8;
        // SAFETY: `pool` has 6 committed read-write pages.
        unsafe {
            pool.wrapping_byte_add(idx * PAGE).cast::<u8>().write(sig);
            pool.wrapping_byte_add(idx * PAGE + PAGE - 1)
                .cast::<u8>()
                .write(!sig);
        }
    }

    // Prime `tiled` with 6 separate 64 KiB views (the worst-case fragmented placeholder state),
    // then unmap them and remap a mix of contiguous ([0,1,2]), non-contiguous ([5]), and
    // repeated ([3,3]) pages in a single coalesced batch.
    let prime_ops: Vec<AliasOp> = (0..6)
        .map(|i| AliasOp::Map {
            to: tiled.wrapping_byte_add(i * PAGE) as u64,
            from: pool.wrapping_byte_add(i * PAGE) as u64,
            pages: 1,
        })
        .collect();
    assert!(map_alias_batch_coalesced(&prime_ops, false));

    let mixed_ops = [
        AliasOp::Unmap {
            to: tiled as u64,
            pages: 6,
        },
        AliasOp::Map {
            to: tiled as u64,
            from: pool as u64,
            pages: 3,
        },
        AliasOp::Map {
            to: tiled.wrapping_byte_add(3 * PAGE) as u64,
            from: pool.wrapping_byte_add(5 * PAGE) as u64,
            pages: 1,
        },
        AliasOp::Repeat {
            to: tiled.wrapping_byte_add(4 * PAGE) as u64,
            from: pool.wrapping_byte_add(3 * PAGE) as u64,
            pages: 2,
        },
    ];
    assert!(map_alias_batch_coalesced(&mixed_ops, true));

    let expected_page = [0usize, 1, 2, 5, 3, 3];
    for (slot, &phys_idx) in expected_page.iter().enumerate() {
        let sig = (0x40 + phys_idx) as u8;
        // SAFETY: every slot in `tiled` is mapped read-write.
        unsafe {
            assert_eq!(
                tiled.wrapping_byte_add(slot * PAGE).cast::<u8>().read(),
                sig,
                "slot {slot} head byte must match physical page {phys_idx}"
            );
            assert_eq!(
                tiled
                    .wrapping_byte_add(slot * PAGE + PAGE - 1)
                    .cast::<u8>()
                    .read(),
                !sig,
                "slot {slot} tail byte must match physical page {phys_idx}"
            );
        }
    }

    // Overwrite only the middle page (slot 1) of the coalesced 3-page view with page 4;
    // slots 0 and 2 must keep their exact bytes intact.
    assert!(map_alias_batch_coalesced(
        &[AliasOp::Map {
            to: tiled.wrapping_byte_add(PAGE) as u64,
            from: pool.wrapping_byte_add(4 * PAGE) as u64,
            pages: 1,
        }],
        true,
    ));
    let after_split = [0usize, 4, 2, 5, 3, 3];
    for (slot, &phys_idx) in after_split.iter().enumerate() {
        let sig = (0x40 + phys_idx) as u8;
        // SAFETY: every slot in `tiled` remains mapped read-write.
        unsafe {
            assert_eq!(tiled.wrapping_byte_add(slot * PAGE).cast::<u8>().read(), sig);
            assert_eq!(
                tiled
                    .wrapping_byte_add(slot * PAGE + PAGE - 1)
                    .cast::<u8>()
                    .read(),
                !sig
            );
        }
    }

    assert!(map_alias_batch_coalesced(
        &[AliasOp::Unmap {
            to: tiled as u64,
            pages: 6,
        }],
        true,
    ));
    assert_eq!(XMemMapPhysicalPages(pool, 6, std::ptr::null()), pool);
    assert_eq!(XMemFreePhysicalPages(6, pages.as_ptr()), 1);
}

#[test]
fn texture_budget_smoothing_separates_loading_screens_from_3d_gameplay() {
    // Loading screen (< 256 draws): allow full 250 ms budget and 3x catchup (750 ms / 384 MiB).
    assert_eq!(
        texture_stage_budget(250, 128, 3_000, true, Some(24), 40),
        (750, 384 << 20)
    );
    // Room-entry / scene-transition backlog (>= 1024 due with catchup) is never starved
    // even in 3D gameplay so walls and characters texture quickly.
    assert_eq!(
        texture_stage_budget(250, 128, 3_000, true, Some(24), 4_200),
        (750, 384 << 20)
    );
    // Steady-state incremental gameplay streaming (< 1024 due, >= 256 draws) is smoothed to 24 ms.
    assert_eq!(
        texture_stage_budget(250, 128, 400, true, Some(24), 4_200),
        (24, 128 << 20)
    );
    // Gameplay without smoothing keeps exact upstream behavior.
    assert_eq!(
        texture_stage_budget(250, 128, 400, true, None, 4_200),
        (250, 128 << 20)
    );
}
