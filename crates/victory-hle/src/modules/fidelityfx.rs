//! AMD FidelityFX API (`amd_fidelityfx_loader_xbox.dll`) HLE bridge.
//!
//! Intercepts `ffxCreateContext`, `ffxDestroyContext`, `ffxDispatch`, and
//! `ffxQuery` imported by Series X|S titles:
//! - Controls internal render-scale queries (`ffxQuery`) for DLSS modes
//!   (e.g., `2560x1440` -> `1706x960` in DLSS Quality).
//! - Translates `ffxDispatch` upscale payloads (plus optional chained G-Buffer
//!   descriptors) into `victory_gpu::streamline::Upscale` with `KeptResource`
//!   retention.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use victory_gpu::object::Object;
use victory_gpu::streamline::plan::{Camera, Mode, ffx};
use victory_gpu::streamline::{
    COLOUR, DEPTH, EXPOSURE, GBuffer, MOTION, OUTPUT, REACTIVE, Taken, Upscale, forwarded, upscale,
    upscaler_destroyed,
};

use crate::{HleModule, hle_export};

pub const FFX_API_RETURN_OK: i32 = 0;
pub const FFX_API_RETURN_ERROR_PARAMETER: i32 = 3;
pub const FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: i32 = 5;

const MAX_PNEXT_CHAIN: usize = 64;

// Standard FidelityFX API (`ffx_api.h` / `ffx_upscale.h`) structure type IDs.
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE: u64 = 0x0001_0000;
pub const FFX_API_DISPATCH_DESC_TYPE_UPSCALE: u64 = 0x0001_0001;
pub const FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_UPSCALERATIO_FROM_QUALITY_MODE: u64 = 0x0001_0002;
pub const FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RENDER_RESOLUTION_FROM_QUALITY_MODE: u64 =
    0x0001_0003;
pub const FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_JITTER_OFFSET: u64 = 0x0001_0005;

/// Optional chained G-Buffer extension header for Ray Reconstruction (`sl.dlss_d`).
pub const FFX_API_DISPATCH_DESC_TYPE_UPSCALE_GBUFFER: u64 = 0x5649_0001;

// FidelityFX API upscale quality modes.
pub const FFX_UPSCALE_QUALITY_MODE_NATIVEAA: u32 = 0;
pub const FFX_UPSCALE_QUALITY_MODE_QUALITY: u32 = 1;
pub const FFX_UPSCALE_QUALITY_MODE_BALANCED: u32 = 2;
pub const FFX_UPSCALE_QUALITY_MODE_PERFORMANCE: u32 = 3;
pub const FFX_UPSCALE_QUALITY_MODE_ULTRA_PERFORMANCE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiHeader {
    pub r#type: u64,
    pub p_next: *const FfxApiHeader,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiHeaderMut {
    pub r#type: u64,
    pub p_next: *mut FfxApiHeaderMut,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FfxApiDimensions2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FfxApiFloatCoords2D {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiResource {
    pub resource: *const c_void,
    pub state: u32,
}

impl Default for FfxApiResource {
    fn default() -> Self {
        Self {
            resource: std::ptr::null(),
            state: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiCreateContextDescUpscale {
    pub header: FfxApiHeader,
    pub flags: u32,
    pub max_render_size: FfxApiDimensions2D,
    pub max_upscale_size: FfxApiDimensions2D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiDispatchDescUpscale {
    pub header: FfxApiHeader,
    pub command_list: *const c_void,
    pub color: FfxApiResource,
    pub depth: FfxApiResource,
    pub motion_vectors: FfxApiResource,
    pub exposure: FfxApiResource,
    pub reactive: FfxApiResource,
    pub transparency_and_composition: FfxApiResource,
    pub output: FfxApiResource,
    pub jitter_offset: FfxApiFloatCoords2D,
    pub motion_vector_scale: FfxApiFloatCoords2D,
    pub render_size: FfxApiDimensions2D,
    pub upscale_size: FfxApiDimensions2D,
    pub frame_time_delta: f32,
    pub pre_exposure: f32,
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov_angle_vertical: f32,
    pub view_space_to_meters_factor: f32,
    pub flags: u32,
    pub reset: bool,
}

/// Optional chained G-Buffer extension passed via `p_next` on `FfxApiDispatchDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiDispatchDescUpscaleGBuffer {
    pub header: FfxApiHeader,
    pub diffuse_albedo: FfxApiResource,
    pub specular_albedo: FfxApiResource,
    pub normal_roughness: FfxApiResource,
    pub specular_hit_distance: FfxApiResource,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiQueryDescUpscaleGetUpscaleRatioFromQualityMode {
    pub header: FfxApiHeaderMut,
    pub quality_mode: u32,
    pub p_out_upscale_ratio: *mut f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode {
    pub header: FfxApiHeaderMut,
    pub display_width: u32,
    pub display_height: u32,
    pub quality_mode: u32,
    pub p_out_render_width: *mut u32,
    pub p_out_render_height: *mut u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiQueryDescUpscaleGetJitterPhaseCount {
    pub header: FfxApiHeaderMut,
    pub render_width: u32,
    pub display_width: u32,
    pub p_out_phase_count: *mut i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FfxApiQueryDescUpscaleGetJitterOffset {
    pub header: FfxApiHeaderMut,
    pub index: i32,
    pub phase_count: i32,
    pub p_out_x: *mut f32,
    pub p_out_y: *mut f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct UpscaleContextState {
    flags: u32,
    max_render_size: FfxApiDimensions2D,
    max_upscale_size: FfxApiDimensions2D,
}

static NEXT_CONTEXT_ID: AtomicUsize = AtomicUsize::new(0xFF00_0001);
static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static CONTEXTS: LazyLock<Mutex<HashMap<usize, UpscaleContextState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Number of `ffxDispatch` calls intercepted since process start.
pub fn dispatch_count() -> u64 {
    DISPATCH_COUNT.load(Ordering::Relaxed)
}

/// Maps a FidelityFX quality mode to a DLSS `Mode`.
pub fn quality_mode_to_dlss_mode(quality_mode: u32) -> Mode {
    match quality_mode {
        FFX_UPSCALE_QUALITY_MODE_NATIVEAA => Mode::Dlaa,
        FFX_UPSCALE_QUALITY_MODE_QUALITY => Mode::Quality,
        FFX_UPSCALE_QUALITY_MODE_BALANCED => Mode::Balanced,
        FFX_UPSCALE_QUALITY_MODE_PERFORMANCE => Mode::Performance,
        FFX_UPSCALE_QUALITY_MODE_ULTRA_PERFORMANCE => Mode::UltraPerformance,
        _ => Mode::Quality,
    }
}

/// Returns the active DLSS mode override from `VICTORY_DLSS`, if configured.
pub fn active_dlss_mode_from_env() -> Option<Mode> {
    let raw = std::env::var("VICTORY_DLSS").ok()?;
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "0" || trimmed == "off" || trimmed == "false" {
        return None;
    }
    if trimmed == "1" || trimmed == "on" || trimmed == "true" {
        return Some(Mode::Quality);
    }
    Mode::from_name(&trimmed).or(Some(Mode::Quality))
}

/// Returns the upscale ratio for a DLSS mode.
pub fn upscale_ratio_for_dlss_mode(mode: Mode) -> f32 {
    match mode {
        Mode::Dlaa => 1.0,
        Mode::Quality => 1.5,
        Mode::Balanced => 1.724_137_9,
        Mode::Performance => 2.0,
        Mode::UltraPerformance => 3.0,
    }
}

/// Computes the even-aligned internal render resolution `[width, height]` for
/// `display_width x display_height` under the given DLSS `Mode`.
pub fn render_resolution_for_dlss_mode(
    display_width: u32,
    display_height: u32,
    mode: Mode,
) -> [u32; 2] {
    if display_width == 0 || display_height == 0 {
        return [0, 0];
    }
    let ratio = upscale_ratio_for_dlss_mode(mode);
    let rw = ((display_width as f32 / ratio).floor() as u32)
        .max(2)
        .min(display_width)
        & !1;
    let rh = ((display_height as f32 / ratio).floor() as u32)
        .max(2)
        .min(display_height)
        & !1;
    [rw.max(2), rh.max(2)]
}

fn halton(index: i32, base: i32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    let mut current = index.max(0);
    while current > 0 {
        f /= base as f32;
        r += f * (current % base) as f32;
        current /= base;
    }
    r
}

/// Translates a `FfxApiDispatchDescUpscale` (plus optional G-Buffer extension)
/// into `victory_gpu::streamline::Upscale`.
pub fn build_upscale_payload(
    context: usize,
    desc: &FfxApiDispatchDescUpscale,
    gbuffer_ext: Option<&FfxApiDispatchDescUpscaleGBuffer>,
) -> Upscale {
    let mut flags = desc.flags;
    if desc.camera_near > desc.camera_far {
        flags |= ffx::FFX_MOTION_VECTORS_DEPTH;
    }
    let camera = Camera {
        render: [desc.render_size.width, desc.render_size.height],
        output: [desc.upscale_size.width, desc.upscale_size.height],
        near: desc.camera_near,
        far: desc.camera_far,
        fov_y: desc.camera_fov_angle_vertical,
        flags,
        ..Default::default()
    };
    let gbuffer = match gbuffer_ext {
        Some(gb) => GBuffer {
            diffuse_albedo: (gb.diffuse_albedo.resource.cast::<Object>(), gb.diffuse_albedo.state),
            specular_albedo: (
                gb.specular_albedo.resource.cast::<Object>(),
                gb.specular_albedo.state,
            ),
            normal_roughness: (
                gb.normal_roughness.resource.cast::<Object>(),
                gb.normal_roughness.state,
            ),
            specular_hit_distance: (
                gb.specular_hit_distance.resource.cast::<Object>(),
                gb.specular_hit_distance.state,
            ),
        },
        None => GBuffer::default(),
    };
    let mut resources = [(std::ptr::null(), 0); 7];
    resources[COLOUR] = (desc.color.resource.cast::<Object>(), desc.color.state);
    resources[DEPTH] = (desc.depth.resource.cast::<Object>(), desc.depth.state);
    resources[MOTION] = (
        desc.motion_vectors.resource.cast::<Object>(),
        desc.motion_vectors.state,
    );
    resources[EXPOSURE] = (desc.exposure.resource.cast::<Object>(), desc.exposure.state);
    resources[REACTIVE] = (desc.reactive.resource.cast::<Object>(), desc.reactive.state);
    resources[5] = (
        desc.transparency_and_composition.resource.cast::<Object>(),
        desc.transparency_and_composition.state,
    );
    resources[OUTPUT] = (desc.output.resource.cast::<Object>(), desc.output.state);

    Upscale {
        context,
        list: desc.command_list.cast::<Object>(),
        resources,
        gbuffer,
        camera,
        pre_exposure: desc.pre_exposure,
        frame_ms: desc.frame_time_delta,
    }
}

/// `ffxReturnCode_t ffxCreateContext(ffxContext* context, ffxCreateContextDescHeader* desc, const ffxAllocationCallbacks* memCb)`
///
/// # Safety
/// `context` must be a valid writable pointer, and `desc` (plus any `p_next` chain) must be valid for reads.
#[allow(non_snake_case)]
pub unsafe extern "system" fn ffxCreateContext(
    context: *mut usize,
    desc: *const FfxApiHeader,
    _mem_cb: *const c_void,
) -> i32 {
    if context.is_null() || desc.is_null() {
        return FFX_API_RETURN_ERROR_PARAMETER;
    }
    let mut state = UpscaleContextState::default();
    let mut cur = desc;
    let mut steps = 0usize;
    while !cur.is_null() && steps < MAX_PNEXT_CHAIN {
        // SAFETY: caller provides valid linked `FfxApiHeader` descriptors within `MAX_PNEXT_CHAIN`.
        let header = unsafe { *cur };
        if header.r#type == FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE {
            // SAFETY: `header.type` identifies `FfxApiCreateContextDescUpscale`.
            let up_desc = unsafe { &*(cur.cast::<FfxApiCreateContextDescUpscale>()) };
            state.flags = up_desc.flags;
            state.max_render_size = up_desc.max_render_size;
            state.max_upscale_size = up_desc.max_upscale_size;
        }
        cur = header.p_next;
        steps += 1;
    }
    let handle = NEXT_CONTEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = CONTEXTS.lock() {
        map.insert(handle, state);
    }
    // SAFETY: `context` was verified non-null above.
    unsafe { *context = handle };
    tracing::debug!(
        handle,
        max_render = ?[state.max_render_size.width, state.max_render_size.height],
        max_output = ?[state.max_upscale_size.width, state.max_upscale_size.height],
        "FidelityFX: context created"
    );
    FFX_API_RETURN_OK
}

/// `ffxReturnCode_t ffxDestroyContext(ffxContext* context, const ffxAllocationCallbacks* memCb)`
///
/// # Safety
/// `context` must be a valid pointer to a context handle created by `ffxCreateContext` (or null).
#[allow(non_snake_case)]
pub unsafe extern "system" fn ffxDestroyContext(context: *mut usize, _mem_cb: *const c_void) -> i32 {
    if context.is_null() {
        return FFX_API_RETURN_ERROR_PARAMETER;
    }
    // SAFETY: `context` was verified non-null above.
    let handle = unsafe { *context };
    if handle == 0 {
        return FFX_API_RETURN_OK;
    }
    if let Ok(mut map) = CONTEXTS.lock() {
        map.remove(&handle);
    }
    upscaler_destroyed(handle);
    // SAFETY: `context` was verified non-null above.
    unsafe { *context = 0 };
    FFX_API_RETURN_OK
}

/// `ffxReturnCode_t ffxDispatch(ffxContext* context, const ffxDispatchDescHeader* desc)`
///
/// # Safety
/// `context` and `desc` (plus any `p_next` chain) must be valid pointers for reads.
#[allow(non_snake_case)]
pub unsafe extern "system" fn ffxDispatch(context: *mut usize, desc: *const FfxApiHeader) -> i32 {
    if context.is_null() || desc.is_null() {
        return FFX_API_RETURN_ERROR_PARAMETER;
    }
    // SAFETY: `context` was verified non-null above.
    let handle = unsafe { *context };
    let mut upscale_desc: Option<&FfxApiDispatchDescUpscale> = None;
    let mut gbuffer_desc: Option<&FfxApiDispatchDescUpscaleGBuffer> = None;

    let mut cur = desc;
    let mut steps = 0usize;
    while !cur.is_null() && steps < MAX_PNEXT_CHAIN {
        // SAFETY: caller provides valid linked `FfxApiHeader` descriptors within `MAX_PNEXT_CHAIN`.
        let header = unsafe { *cur };
        match header.r#type {
            FFX_API_DISPATCH_DESC_TYPE_UPSCALE => {
                // SAFETY: `header.type` identifies `FfxApiDispatchDescUpscale`.
                upscale_desc = Some(unsafe { &*(cur.cast::<FfxApiDispatchDescUpscale>()) });
            }
            FFX_API_DISPATCH_DESC_TYPE_UPSCALE_GBUFFER => {
                // SAFETY: `header.type` identifies `FfxApiDispatchDescUpscaleGBuffer`.
                gbuffer_desc = Some(unsafe { &*(cur.cast::<FfxApiDispatchDescUpscaleGBuffer>()) });
            }
            _ => {}
        }
        cur = header.p_next;
        steps += 1;
    }

    let Some(up_desc) = upscale_desc else {
        return FFX_API_RETURN_OK;
    };

    DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);
    let payload = build_upscale_payload(handle, up_desc, gbuffer_desc);
    match upscale(&payload) {
        Taken::Dlss => FFX_API_RETURN_OK,
        Taken::Noted | Taken::No(_) => {
            forwarded();
            FFX_API_RETURN_OK
        }
    }
}

/// `ffxReturnCode_t ffxQuery(ffxContext* context, ffxQueryDescHeader* desc)`
///
/// # Safety
/// `desc` (plus any `p_next` chain and output pointers) must be valid for reads and writes.
#[allow(non_snake_case)]
pub unsafe extern "system" fn ffxQuery(_context: *mut usize, desc: *mut FfxApiHeaderMut) -> i32 {
    if desc.is_null() {
        return FFX_API_RETURN_ERROR_PARAMETER;
    }
    let mut cur = desc;
    let mut steps = 0usize;
    let mut handled = false;
    while !cur.is_null() && steps < MAX_PNEXT_CHAIN {
        // SAFETY: caller provides valid linked `FfxApiHeaderMut` descriptors within `MAX_PNEXT_CHAIN`.
        let header = unsafe { *cur };
        match header.r#type {
            FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_UPSCALERATIO_FROM_QUALITY_MODE => {
                // SAFETY: `header.type` identifies `FfxApiQueryDescUpscaleGetUpscaleRatioFromQualityMode`.
                let q = unsafe {
                    &mut *(cur.cast::<FfxApiQueryDescUpscaleGetUpscaleRatioFromQualityMode>())
                };
                if q.p_out_upscale_ratio.is_null() {
                    return FFX_API_RETURN_ERROR_PARAMETER;
                }
                let mode = active_dlss_mode_from_env()
                    .unwrap_or_else(|| quality_mode_to_dlss_mode(q.quality_mode));
                // SAFETY: output pointer verified non-null above.
                unsafe { *q.p_out_upscale_ratio = upscale_ratio_for_dlss_mode(mode) };
                handled = true;
            }
            FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RENDER_RESOLUTION_FROM_QUALITY_MODE => {
                // SAFETY: `header.type` identifies `FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode`.
                let q = unsafe {
                    &mut *(cur.cast::<FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode>())
                };
                if q.p_out_render_width.is_null() || q.p_out_render_height.is_null() {
                    return FFX_API_RETURN_ERROR_PARAMETER;
                }
                let mode = active_dlss_mode_from_env()
                    .unwrap_or_else(|| quality_mode_to_dlss_mode(q.quality_mode));
                let [rw, rh] =
                    render_resolution_for_dlss_mode(q.display_width, q.display_height, mode);
                // SAFETY: output pointers verified non-null above.
                unsafe {
                    *q.p_out_render_width = rw;
                    *q.p_out_render_height = rh;
                }
                handled = true;
            }
            FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_JITTER_PHASE_COUNT => {
                // SAFETY: `header.type` identifies `FfxApiQueryDescUpscaleGetJitterPhaseCount`.
                let q = unsafe { &mut *(cur.cast::<FfxApiQueryDescUpscaleGetJitterPhaseCount>()) };
                if q.p_out_phase_count.is_null() || q.render_width == 0 {
                    return FFX_API_RETURN_ERROR_PARAMETER;
                }
                let ratio = q.display_width as f32 / q.render_width as f32;
                let phases = (8.0f32 * ratio * ratio).ceil().max(1.0) as i32;
                // SAFETY: output pointer verified non-null above.
                unsafe { *q.p_out_phase_count = phases };
                handled = true;
            }
            FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_JITTER_OFFSET => {
                // SAFETY: `header.type` identifies `FfxApiQueryDescUpscaleGetJitterOffset`.
                let q = unsafe { &mut *(cur.cast::<FfxApiQueryDescUpscaleGetJitterOffset>()) };
                if q.p_out_x.is_null() || q.p_out_y.is_null() || q.phase_count <= 0 {
                    return FFX_API_RETURN_ERROR_PARAMETER;
                }
                let idx = (q.index.rem_euclid(q.phase_count)) + 1;
                // SAFETY: output pointers verified non-null above.
                unsafe {
                    *q.p_out_x = halton(idx, 2) - 0.5;
                    *q.p_out_y = halton(idx, 3) - 0.5;
                }
                handled = true;
            }
            _ => {}
        }
        cur = header.p_next;
        steps += 1;
    }
    if handled {
        FFX_API_RETURN_OK
    } else {
        FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_mode_1440p_scales_to_1706x960() {
        let [w, h] = render_resolution_for_dlss_mode(2560, 1440, Mode::Quality);
        assert_eq!([w, h], [1706, 960]);
    }

    #[test]
    fn context_lifecycle_and_null_guards() {
        assert_eq!(
            unsafe { ffxCreateContext(std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) },
            FFX_API_RETURN_ERROR_PARAMETER
        );
        let desc = FfxApiCreateContextDescUpscale {
            header: FfxApiHeader {
                r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE,
                p_next: std::ptr::null(),
            },
            flags: 0,
            max_render_size: FfxApiDimensions2D {
                width: 1706,
                height: 960,
            },
            max_upscale_size: FfxApiDimensions2D {
                width: 2560,
                height: 1440,
            },
        };
        let mut ctx: usize = 0;
        assert_eq!(
            unsafe { ffxCreateContext(&mut ctx, &desc.header, std::ptr::null()) },
            FFX_API_RETURN_OK
        );
        assert_ne!(ctx, 0);
        assert_eq!(
            unsafe { ffxDestroyContext(&mut ctx, std::ptr::null()) },
            FFX_API_RETURN_OK
        );
        assert_eq!(ctx, 0);
    }

    #[test]
    fn query_render_resolution_and_jitter() {
        let mut rw = 0u32;
        let mut rh = 0u32;
        let mut q = FfxApiQueryDescUpscaleGetRenderResolutionFromQualityMode {
            header: FfxApiHeaderMut {
                r#type: FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_RENDER_RESOLUTION_FROM_QUALITY_MODE,
                p_next: std::ptr::null_mut(),
            },
            display_width: 2560,
            display_height: 1440,
            quality_mode: FFX_UPSCALE_QUALITY_MODE_QUALITY,
            p_out_render_width: &mut rw,
            p_out_render_height: &mut rh,
        };
        assert_eq!(
            unsafe { ffxQuery(std::ptr::null_mut(), &mut q.header) },
            FFX_API_RETURN_OK
        );
        assert_eq!([rw, rh], [1706, 960]);

        let mut jx = 0.0f32;
        let mut jy = 0.0f32;
        let mut jq = FfxApiQueryDescUpscaleGetJitterOffset {
            header: FfxApiHeaderMut {
                r#type: FFX_API_QUERY_DESC_TYPE_UPSCALE_GET_JITTER_OFFSET,
                p_next: std::ptr::null_mut(),
            },
            index: 1,
            phase_count: 18,
            p_out_x: &mut jx,
            p_out_y: &mut jy,
        };
        assert_eq!(
            unsafe { ffxQuery(std::ptr::null_mut(), &mut jq.header) },
            FFX_API_RETURN_OK
        );
        assert!((-0.5..=0.5).contains(&jx));
        assert!((-0.5..=0.5).contains(&jy));
    }
}
