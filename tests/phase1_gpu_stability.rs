//! Phase 1 GPU stability and VRAM management integration tests in `/tests`:
//! - retirement watermark gating across direct and copy queues (`can_bury`);
//! - VRAM idle eviction thresholds for a 12 GB RTX 4070 DXGI budget (`vram_idle_ms`);
//! - D3D12.X command-list lifetime safety across Aliasing barriers, UAV barriers,
//!   and `OMSetRenderTargets` when the title releases textures before submission;
//! - shader-visible descriptor heap safety across early texture release and null overwrite;
//! - title memory remap/write notifications (`watch` / `texback` invalidation hooks).

#![cfg(windows)]

use std::ffi::c_void;

use victory_gpu::object::{HRESULT, Iid, Object, S_OK, guid};
use victory_gpu::{
    can_bury, title_memory_reading, title_memory_remapped, title_memory_remapping,
    title_memory_written, vram_idle_ms,
};

type This = *const Object;
type ReleaseFn = extern "system" fn(This) -> u32;

const QUEUE_IID: Iid = guid(
    0x0ec870a6,
    0x5d7e,
    0x4c22,
    [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
);
const ALLOCATOR_IID: Iid = guid(
    0x6102dee4,
    0xaf59,
    0x4b09,
    [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
);
const LIST_IID: Iid = guid(
    0x5b160d0f,
    0xac1b,
    0x4185,
    [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
);
const HEAP_IID: Iid = guid(
    0x8efb471d,
    0x616c,
    0x4f49,
    [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
);
const RESOURCE_IID: Iid = guid(
    0x696442be,
    0xa72e,
    0x4059,
    [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
);

#[repr(C)]
#[derive(Clone, Copy)]
struct HeapProperties {
    kind: u32,
    cpu_pages: u32,
    pool: u32,
    creation_nodes: u32,
    visible_nodes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ResourceDesc {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    layout: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ExtendedDescriptorHeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
    placement_address: u64,
    placement_size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawBarrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

fn vtable_slot<F: Copy>(this: This, byte_offset: usize) -> F {
    assert!(!this.is_null(), "COM object pointer must not be null");
    // SAFETY: `this` points to a live `victory_gpu` COM object whose first field is a static
    // function pointer table; `byte_offset` is a verified slot offset in that table.
    unsafe {
        let table = *this.cast::<*const *const ()>();
        std::mem::transmute_copy::<*const (), F>(&*table.add(byte_offset / size_of::<*const ()>()))
    }
}

fn create_test_device() -> This {
    let version = victory_gpu::device::CHECKED_VERSION;
    let mut device = std::ptr::null();
    let hr = victory_gpu::device::create(
        std::ptr::null(),
        &version,
        &victory_gpu::device::IID,
        &mut device,
    );
    assert_eq!(hr, S_OK, "D3D12.X device creation must succeed");
    assert!(!device.is_null());
    device
}

fn texture_2d_desc(width: u64, height: u32, format: u32, flags: u32) -> ResourceDesc {
    ResourceDesc {
        dimension: 3, // TEXTURE2D
        alignment: 0,
        width,
        height,
        depth_or_array_size: 1,
        mip_levels: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags,
    }
}

#[test]
fn retirement_watermarks_gate_direct_and_copy_lanes_without_starvation() {
    // Direct queue only (copy queues idle / inactive).
    assert!(can_bury((0, 0, 0), (0, 0, 0)));
    assert!(can_bury((10, 0, 0), (10, 0, 0)));
    assert!(!can_bury((11, 0, 0), (10, 0, 0)));

    // Copy queues active: every lane with work submitted before retirement must complete.
    assert!(!can_bury((10, 4, 2), (10, 3, 2)), "up copy lane still in flight");
    assert!(!can_bury((10, 4, 2), (10, 4, 1)), "down copy lane still in flight");
    assert!(!can_bury((11, 4, 2), (10, 4, 2)), "direct queue still in flight");
    assert!(can_bury((10, 4, 2), (10, 4, 2)));

    // Later copy-queue traffic must not starve objects whose own watermarks completed.
    assert!(can_bury((10, 4, 2), (15, 9, 7)));
}

#[test]
fn vram_idle_threshold_scales_for_12gb_rtx_4070_budget() {
    // Typical DXGI local memory budget reported on an RTX 4070 12 GB (~10.2 GiB).
    let budget = 10_240u64 << 20;
    let mem = |percent: u64| Some([budget, budget * percent / 100, 0, 0]);

    assert_eq!(vram_idle_ms(None), 5_000);
    assert_eq!(vram_idle_ms(mem(50)), 5_000);
    assert_eq!(vram_idle_ms(mem(75)), 2_500);
    assert_eq!(vram_idle_ms(mem(85)), 1_000);
    assert_eq!(vram_idle_ms(mem(95)), 1_000);
}

#[test]
fn barriers_and_render_targets_survive_early_title_resource_release() {
    let device = create_test_device();
    let null = std::ptr::null();

    type CreateQueue = extern "system" fn(This, *const [u32; 4], *const Iid, *mut This) -> HRESULT;
    type CreateAllocator = extern "system" fn(This, u32, *const Iid, *mut This) -> HRESULT;
    type CreateList =
        extern "system" fn(This, u32, u32, This, This, *const Iid, *mut This) -> HRESULT;
    type CreateHeap = extern "system" fn(
        This,
        *const ExtendedDescriptorHeapDesc,
        *const Iid,
        *mut This,
    ) -> HRESULT;
    type CreateCommitted = extern "system" fn(
        This,
        *const HeapProperties,
        u32,
        *const ResourceDesc,
        u32,
        *const c_void,
        *const Iid,
        *mut This,
    ) -> HRESULT;
    type CreateRtv = extern "system" fn(This, This, *const [u32; 6], u64);
    type GetStart = extern "system" fn(This) -> u64;
    type SetTargets = extern "system" fn(This, u32, *const u64, i32, *const u64);
    type ResourceBarrier = extern "system" fn(This, u32, *const RawBarrier) -> u32;
    type CloseList = extern "system" fn(This) -> HRESULT;
    type ResetList = extern "system" fn(This, This, This) -> HRESULT;
    type ExecuteLists = extern "system" fn(This, u32, *const This);

    let (mut queue, mut allocator, mut list, mut rtv_heap) = (null, null, null, null);
    let queue_desc = [0u32; 4]; // DIRECT queue
    assert_eq!(
        vtable_slot::<CreateQueue>(device, 0x40)(device, &queue_desc, &QUEUE_IID, &mut queue),
        S_OK
    );
    assert_eq!(
        vtable_slot::<CreateAllocator>(device, 0x48)(device, 0, &ALLOCATOR_IID, &mut allocator),
        S_OK
    );
    assert_eq!(
        vtable_slot::<CreateList>(device, 0x60)(
            device, 0, 0, allocator, null, &LIST_IID, &mut list
        ),
        S_OK
    );

    let rtv_heap_desc = ExtendedDescriptorHeapDesc {
        kind: 2, // RTV
        count: 4,
        flags: 0,
        nodes: 1,
        placement_address: 0,
        placement_size: 0,
    };
    assert_eq!(
        vtable_slot::<CreateHeap>(device, 0x70)(device, &rtv_heap_desc, &HEAP_IID, &mut rtv_heap),
        S_OK
    );
    let rtv_handle = vtable_slot::<GetStart>(rtv_heap, 0x48)(rtv_heap);
    assert_ne!(rtv_handle, 0);

    let heap_props = HeapProperties {
        kind: 1, // DEFAULT
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    // ALLOW_RENDER_TARGET (1) | ALLOW_UNORDERED_ACCESS (4), RGBA8_UNORM (28)
    let desc = texture_2d_desc(16, 16, 28, 1 | 4);
    let (mut tex_a, mut tex_b) = (null, null);
    assert_eq!(
        vtable_slot::<CreateCommitted>(device, 0xd8)(
            device,
            &heap_props,
            0,
            &desc,
            0,
            null.cast(),
            &RESOURCE_IID,
            &mut tex_a
        ),
        S_OK
    );
    assert_eq!(
        vtable_slot::<CreateCommitted>(device, 0xd8)(
            device,
            &heap_props,
            0,
            &desc,
            0,
            null.cast(),
            &RESOURCE_IID,
            &mut tex_b
        ),
        S_OK
    );

    // Record RTV binding + Aliasing barrier + UAV barrier on the command list.
    vtable_slot::<CreateRtv>(device, 0xa0)(device, tex_a, std::ptr::null(), rtv_handle);
    vtable_slot::<SetTargets>(list, 0x190)(list, 1, &rtv_handle, 0, std::ptr::null());

    let barriers = [
        RawBarrier {
            kind: 1, // ALIASING on committed host textures (must be skipped cleanly)
            flags: 0,
            first: tex_a,
            second: tex_b as u64,
            last: 0,
        },
        RawBarrier {
            kind: 1, // Wildcard ALIASING (NULL, NULL)
            flags: 0,
            first: null,
            second: 0,
            last: 0,
        },
        RawBarrier {
            kind: 0, // TRANSITION on tex_b (COMMON -> UNORDERED_ACCESS)
            flags: 0,
            first: tex_b,
            second: 0xffff_ffff,
            last: 8,
        },
        RawBarrier {
            kind: 2, // UAV on tex_a
            flags: 0,
            first: tex_a,
            second: 0,
            last: 0,
        },
    ];
    vtable_slot::<ResourceBarrier>(list, 0xd0)(list, barriers.len() as u32, barriers.as_ptr());
    assert_eq!(vtable_slot::<CloseList>(list, 0x48)(list), S_OK);

    // Release both title textures BEFORE submission: the host list must keep both host textures
    // alive until execution finishes and the list is reset.
    assert_eq!(vtable_slot::<ReleaseFn>(tex_a, 0x10)(tex_a), 0);
    assert_eq!(vtable_slot::<ReleaseFn>(tex_b, 0x10)(tex_b), 0);

    vtable_slot::<ExecuteLists>(queue, 0x50)(queue, 1, &list);
    assert_eq!(vtable_slot::<ResetList>(list, 0x50)(list, allocator, null), S_OK);

    assert_eq!(vtable_slot::<ReleaseFn>(list, 0x10)(list), 0);
    assert_eq!(vtable_slot::<ReleaseFn>(allocator, 0x10)(allocator), 0);
    assert_eq!(vtable_slot::<ReleaseFn>(queue, 0x10)(queue), 0);
    assert_eq!(vtable_slot::<ReleaseFn>(rtv_heap, 0x10)(rtv_heap), 0);
}

#[test]
fn shader_visible_descriptor_heap_survives_early_texture_release_and_null_overwrite() {
    let device = create_test_device();
    let null = std::ptr::null();

    type CreateHeap = extern "system" fn(
        This,
        *const ExtendedDescriptorHeapDesc,
        *const Iid,
        *mut This,
    ) -> HRESULT;
    type CreateCommitted = extern "system" fn(
        This,
        *const HeapProperties,
        u32,
        *const ResourceDesc,
        u32,
        *const c_void,
        *const Iid,
        *mut This,
    ) -> HRESULT;
    type CreateSrv = extern "system" fn(This, This, *const [u32; 10], u64);
    type GetStart = extern "system" fn(This) -> u64;

    let heap_desc = ExtendedDescriptorHeapDesc {
        kind: 0, // CBV/SRV/UAV
        count: 8,
        flags: 1, // SHADER_VISIBLE
        nodes: 1,
        placement_address: 0,
        placement_size: 0,
    };
    let mut heap = null;
    assert_eq!(
        vtable_slot::<CreateHeap>(device, 0x70)(device, &heap_desc, &HEAP_IID, &mut heap),
        S_OK
    );
    let slot0 = vtable_slot::<GetStart>(heap, 0x48)(heap);
    assert_ne!(slot0, 0);

    let heap_props = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    let desc = texture_2d_desc(16, 16, 28, 0);
    let mut tex = null;
    assert_eq!(
        vtable_slot::<CreateCommitted>(device, 0xd8)(
            device,
            &heap_props,
            0,
            &desc,
            0,
            null.cast(),
            &RESOURCE_IID,
            &mut tex
        ),
        S_OK
    );

    // Create SRV pointing at the texture, release the title texture, then overwrite with null SRV.
    vtable_slot::<CreateSrv>(device, 0x90)(device, tex, std::ptr::null(), slot0);
    assert_eq!(vtable_slot::<ReleaseFn>(tex, 0x10)(tex), 0);
    vtable_slot::<CreateSrv>(device, 0x90)(device, null, std::ptr::null(), slot0);

    assert_eq!(vtable_slot::<ReleaseFn>(heap, 0x10)(heap), 0);
}

#[test]
fn title_memory_remapping_hooks_remain_safe_for_untracked_ranges() {
    let mut backing = vec![0u8; 64 * 1024];
    let addr = backing.as_mut_ptr() as usize;
    let len = backing.len();

    {
        let _read_guard = title_memory_reading();
        assert_eq!(backing[0], 0);
    }
    {
        let _remap_guard = title_memory_remapping();
        backing[0] = 0x5A;
    }
    title_memory_remapped(addr, len);
    title_memory_written(addr, len, true);
    assert_eq!(backing[0], 0x5A);
}
