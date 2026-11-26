//! Phase 4 GPU optimization integration tests:
//! 1. `WIDE` raw buffer load dead-component trimming (`victory-shader`),
//! 2. 64-thread-per-piece card hash/compare dispatch geometry (`victory-gpu`),
//! 3. Multi-segment `VICTORY_INDIRECT_GATHER` split policy & `> 65,535`
//!    indirect compute dispatch chunking (`victory-gpu`),
//! 4. Safe `E_NOTIMPL` + null-out behavior and call accounting for
//!    precompiled-PSO device slots `0x1c8` and `0x218` (`victory-gpu`).

#[test]
fn wide_raw_load_trim_prevents_dead_trailing_and_leading_oob_reads() {
    use victory_shader::emit::wide_raw_load_trim;

    // Run 277 water-shader pattern: 4-dword load where trailing dword 3 is dead
    // -> narrows to mask 7 (bytes 0..12 only, never touching byte 12..16).
    assert_eq!(wide_raw_load_trim(15, 0b0111), Some((0, 7)));
    assert_eq!(wide_raw_load_trim(15, 0b0011), Some((0, 3)));
    assert_eq!(wide_raw_load_trim(15, 0b0001), Some((0, 1)));

    // Dead leading dwords shift byte address by 4*lo and shrink mask.
    assert_eq!(wide_raw_load_trim(15, 0b1110), Some((1, 7)));
    assert_eq!(wide_raw_load_trim(15, 0b0110), Some((1, 3)));
    assert_eq!(wide_raw_load_trim(15, 0b1100), Some((2, 3)));
    assert_eq!(wide_raw_load_trim(15, 0b0100), Some((2, 1)));
    assert_eq!(wide_raw_load_trim(15, 0b1000), Some((3, 1)));

    // Holes trim dead outer edges without breaking live interior components.
    assert_eq!(wide_raw_load_trim(15, 0b0101), Some((0, 7)));
    assert_eq!(wide_raw_load_trim(15, 0b1010), Some((1, 7)));
    assert_eq!(wide_raw_load_trim(15, 0b1001), None);
    assert_eq!(wide_raw_load_trim(15, 0b1111), None);

    // Narrower initial masks (x2 and x3) and invalid/empty inputs.
    assert_eq!(wide_raw_load_trim(7, 0b0011), Some((0, 3)));
    assert_eq!(wide_raw_load_trim(7, 0b0110), Some((1, 3)));
    assert_eq!(wide_raw_load_trim(7, 0b0111), None);
    assert_eq!(wide_raw_load_trim(3, 0b0010), Some((1, 1)));
    assert_eq!(wide_raw_load_trim(3, 0b0011), None);
    assert_eq!(wide_raw_load_trim(1, 0b0001), None);
    assert_eq!(wide_raw_load_trim(15, 0), None);
    assert_eq!(wide_raw_load_trim(3, 0b1000), None);
}

#[cfg(windows)]
#[test]
fn card_hash_wide_dispatches_one_64_thread_group_per_piece_up_to_d3d12_limit() {
    use victory_gpu::card_hash_dispatch_groups;

    assert_eq!(card_hash_dispatch_groups(0, true), 0);
    assert_eq!(card_hash_dispatch_groups(0, false), 0);

    // Wide mode: 1 workgroup (64 lanes) per 64 KiB piece, saturating at 65,535.
    assert_eq!(card_hash_dispatch_groups(1, true), 1);
    assert_eq!(card_hash_dispatch_groups(2, true), 2);
    assert_eq!(card_hash_dispatch_groups(64, true), 64);
    assert_eq!(card_hash_dispatch_groups(65, true), 65);
    assert_eq!(card_hash_dispatch_groups(65_535, true), 65_535);
    assert_eq!(card_hash_dispatch_groups(65_536, true), 65_535);
    assert_eq!(card_hash_dispatch_groups(262_144, true), 65_535);

    // Legacy mode: 1 thread per 64 KiB piece -> ceil(pieces / 64) groups.
    assert_eq!(card_hash_dispatch_groups(1, false), 1);
    assert_eq!(card_hash_dispatch_groups(2, false), 1);
    assert_eq!(card_hash_dispatch_groups(64, false), 1);
    assert_eq!(card_hash_dispatch_groups(65, false), 2);
    assert_eq!(card_hash_dispatch_groups(512, false), 8);
}

#[cfg(windows)]
#[test]
fn indirect_gather_split_policy_guards_single_draws_windows_and_cut_cap() {
    use victory_gpu::{MAX_GATHER_CUTS, should_cut_for_gather};

    // Cuts on the 2nd+ scattered post-close miss when split & queue cuts are on.
    assert!(should_cut_for_gather(true, true, true, true, false, false, 1, 0));
    assert!(should_cut_for_gather(
        true,
        true,
        true,
        true,
        false,
        false,
        5,
        MAX_GATHER_CUTS - 1
    ));

    // Never cuts on the very first miss (avoids splitting for a single isolated draw).
    assert!(!should_cut_for_gather(true, true, true, true, false, false, 0, 0));
    // Never cuts when a sequential window already serves or can extend for the draw.
    assert!(!should_cut_for_gather(true, true, true, true, true, false, 2, 0));
    assert!(!should_cut_for_gather(true, true, true, true, false, true, 2, 0));
    // Never cuts past MAX_GATHER_CUTS or when switches/preconditions are off.
    assert!(!should_cut_for_gather(
        true,
        true,
        true,
        true,
        false,
        false,
        2,
        MAX_GATHER_CUTS
    ));
    assert!(!should_cut_for_gather(false, true, true, true, false, false, 2, 0));
    assert!(!should_cut_for_gather(true, false, true, true, false, false, 2, 0));
    assert!(!should_cut_for_gather(true, true, false, true, false, false, 2, 0));
    assert!(!should_cut_for_gather(true, true, true, false, false, false, 2, 0));
}

#[cfg(windows)]
#[test]
fn compute_dispatch_x_chunks_splits_against_d3d12_limit() {
    use victory_gpu::compute_dispatch_x_chunks;

    assert_eq!(compute_dispatch_x_chunks(0), (0, 0));
    assert_eq!(compute_dispatch_x_chunks(128), (128, 0));
    assert_eq!(compute_dispatch_x_chunks(65_535), (65_535, 0));
    assert_eq!(compute_dispatch_x_chunks(65_536), (65_535, 1));
    assert_eq!(compute_dispatch_x_chunks(77_500), (65_535, 11_965));
    assert_eq!(compute_dispatch_x_chunks(98_000), (65_535, 32_465));
}

#[test]
fn unknown_pipeline_slots_0x1c8_and_0x218_fail_safely_with_null_out_and_count() {
    use victory_gpu::object::{HRESULT, Iid, Object, S_OK};

    const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
    let version = 0x0002_0004u32;
    let mut device: *const Object = std::ptr::null();
    let hr = victory_gpu::device::create(
        std::ptr::null(),
        &version,
        &victory_gpu::device::IID,
        &mut device,
    );
    assert_eq!(hr, S_OK);
    assert!(!device.is_null());

    // SAFETY: `device` is a valid COM object whose first field is a vtable pointer.
    let vtable_fn = |offset: usize| -> extern "system" fn(
        *const Object,
        *const u8,
        *const Iid,
        *mut *const Object,
    ) -> HRESULT {
        unsafe {
            let table = *(device.cast::<*const *const ()>());
            let entry = *table.add(offset / std::mem::size_of::<usize>());
            std::mem::transmute(entry)
        }
    };

    let before = victory_gpu::unknown_pipeline_calls();

    // Sentinel non-null output pointer must be zeroed on E_NOTIMPL so callers
    // never observe uninitialized stack garbage.
    let mut out_1c8: *const Object = 0xDEAD_BEEFusize as *const Object;
    let hr_1c8 = vtable_fn(0x1c8)(device, std::ptr::null(), std::ptr::null(), &mut out_1c8);
    assert_eq!(hr_1c8, E_NOTIMPL);
    assert!(out_1c8.is_null());

    let mut out_218: *const Object = 0xCAFE_BABEusize as *const Object;
    let hr_218 = vtable_fn(0x218)(device, std::ptr::null(), std::ptr::null(), &mut out_218);
    assert_eq!(hr_218, E_NOTIMPL);
    assert!(out_218.is_null());

    let after = victory_gpu::unknown_pipeline_calls();
    assert_eq!(after.0, before.0 + 1);
    assert_eq!(after.1, before.1 + 1);
}
