//! NVIDIA Streamline ABI: the C structures and function signatures it exports.
//!
//! The SDK headers are at `NVIDIA-RTX/Streamline` (git-ignored). These are
//! the parts we use, copied from the headers and adapted to Rust.

#![allow(dead_code)]

use std::ffi::c_void;

// From sl_struct.h
pub type SlResult = u32;

pub const SDK_VERSION: u32 = 0x0002000E; // 2.14.16

pub const PREFERENCES: u32 = 0x00000001;
pub const ADAPTER_INFO: u32 = 0x00000002;
pub const FEATURE_REQUIREMENTS: u32 = 0x00000003;
pub const FEATURE_VERSION: u32 = 0x00000004;
pub const RESOURCE: u32 = 0x00000005;
pub const RESOURCE_TAG: u32 = 0x00000006;
pub const EXTENT: u32 = 0x00000007;
pub const VIEWPORT_HANDLE: u32 = 0x00000008;
pub const DLSS_OPTIONS: u32 = 0x00000009;
pub const DLSS_OPTIMAL_SETTINGS: u32 = 0x0000000A;
pub const DLSSG_OPTIONS: u32 = 0x0000000B;
pub const DLSSG_STATE: u32 = 0x0000000C;
pub const REFLEX_OPTIONS: u32 = 0x0000000D;
pub const PCL_OPTIONS: u32 = 0x0000000E;
pub const CONSTANTS: u32 = 0x0000000F;
pub const CAMERA: u32 = 0x00000010;
pub const DLSSD_OPTIONS: u32 = 0x00000011;
pub const NIS_OPTIONS: u32 = 0x00000012;
pub const DEEPDVC_OPTIONS: u32 = 0x00000013;
pub const NRD_OPTIONS: u32 = 0x00000014;

// Features
pub const FEATURE_DLSS: u32 = 0x00000001;
pub const FEATURE_DLSS_G: u32 = 0x00000002;
pub const FEATURE_REFLEX: u32 = 0x00000003;
pub const FEATURE_NRD: u32 = 0x00000004;
pub const FEATURE_PCL: u32 = 0x00000005;
// [INCERTEZA-3]: verify exact Streamline 2.14 feature/buffer IDs against signed SDK headers in Task 04.
pub const FEATURE_DLSS_RR: u32 = 0x00000006;
pub const FEATURE_NIS: u32 = 0x00000007;
pub const FEATURE_DEEPDVC: u32 = 0x00000008;

// From sl_constants.h
pub const DLSSG_ON: u32 = 1;
pub const DLSSG_OFF: u32 = 0;

pub const DLSSG_RETAIN_RESOURCES_WHEN_OFF: u32 = 0x00000001;

pub const REFLEX_LOW_LATENCY: u32 = 1;
pub const REFLEX_LOW_LATENCY_BOOST: u32 = 2;

pub const SIMULATION_START: u32 = 1;
pub const SIMULATION_END: u32 = 2;
pub const RENDER_SUBMIT_START: u32 = 3;
pub const RENDER_SUBMIT_END: u32 = 4;
pub const PRESENT_START: u32 = 5;
pub const PRESENT_END: u32 = 6;

pub const BUFFER_SCALING_INPUT_COLOR: u32 = 1;
pub const BUFFER_DEPTH: u32 = 2;
pub const BUFFER_MOTION_VECTORS: u32 = 3;
pub const BUFFER_EXPOSURE: u32 = 4;
pub const BUFFER_BIAS_CURRENT_COLOR_HINT: u32 = 5;
pub const BUFFER_SCALING_OUTPUT_COLOR: u32 = 6;
pub const BUFFER_HUDLESS_COLOR: u32 = 7;
pub const BUFFER_UI_COLOR_AND_ALPHA: u32 = 8;
// [INCERTEZA-3]: G-Buffer tags for DLSS Ray Reconstruction (sl.dlss_d) / NRD; verify against Streamline 2.14 headers in Task 04.
pub const BUFFER_DIFFUSE_ALBEDO: u32 = 29;
pub const BUFFER_SPECULAR_ALBEDO: u32 = 30;
pub const BUFFER_NORMAL_ROUGHNESS: u32 = 31;
pub const BUFFER_SPECULAR_HIT_DISTANCE: u32 = 37;

pub const VALID_UNTIL_EVALUATE: u32 = 1;
pub const VALID_UNTIL_PRESENT: u32 = 2;

pub const ENGINE_CUSTOM: u32 = 0xFFFFFFFF;
pub const RENDER_API_D3D12: u32 = 2;

pub const LOG_DEFAULT: u32 = 0;
pub const LOG_VERBOSE: u32 = 1;
pub const LOG_ERROR: u32 = 2;
pub const LOG_WARN: u32 = 3;
pub const LOG_INFO: u32 = 4;
pub const LOG_DEBUG: u32 = 5;

pub const DISABLE_CL_STATE_TRACKING: u32 = 0x00000001;
pub const DISABLE_DEBUG_TEXT: u32 = 0x00000002;
pub const USE_MANUAL_HOOKING: u32 = 0x00000004;
pub const USE_DXGI_FACTORY_PROXY: u32 = 0x00000008;
pub const USE_FRAME_BASED_RESOURCE_TAGGING: u32 = 0x00000010;

pub const REQUIRES_HARDWARE_SCHEDULING: u32 = 0x00000001;
pub const REQUIRES_VSYNC_OFF: u32 = 0x00000002;

// From sl_struct.h
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BaseStructure {
    pub struct_type: u32,
    pub struct_version: u32,
}

impl BaseStructure {
    pub fn new(struct_type: u32, struct_version: u32) -> Self {
        Self { struct_type, struct_version }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Preferences {
    pub base: BaseStructure,
    pub show_console: bool,
    pub log_level: u32,
    pub paths_to_plugins: *const *const u16,
    pub num_paths_to_plugins: u32,
    pub path_to_logs_and_data: *const u16,
    pub allocate_callback: *const c_void,
    pub release_callback: *const c_void,
    pub log_message_callback: Option<unsafe extern "C" fn(u32, *const i8)>,
    pub flags: u32,
    pub features_to_load: *const u32,
    pub num_features_to_load: u32,
    pub application_id: u32,
    pub engine: u32,
    pub engine_version: *const i8,
    pub project_id: *const i8,
    pub render_api: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AdapterInfo {
    pub base: BaseStructure,
    pub device_luid: *const c_void,
    pub device_luid_size: u32,
    pub vk_physical_device: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FeatureRequirements {
    pub base: BaseStructure,
    pub os_version_detected: u32,
    pub os_version_required: u32,
    pub driver_version_detected: u32,
    pub driver_version_required: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FeatureVersion {
    pub base: BaseStructure,
    pub version_sl: Version,
    pub version_ngx: Version,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub build: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}.{}", self.major, self.minor, self.patch, self.build)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Resource {
    pub base: BaseStructure,
    pub native: *mut c_void,
    pub state: u32,
    pub native_array_size: u32,
}

impl Resource {
    pub fn texture(native: *mut c_void, state: u32) -> Self {
        Self { base: BaseStructure::new(RESOURCE, 1), native, state, native_array_size: 1 }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ResourceTag {
    pub base: BaseStructure,
    pub resource: *mut Resource,
    pub tag_type: u32,
    pub valid: u32,
    pub extent: Extent,
}

impl ResourceTag {
    pub fn new(resource: *mut Resource, tag_type: u32, valid: u32, extent: Extent) -> Self {
        Self { base: BaseStructure::new(RESOURCE_TAG, 1), resource, tag_type, valid, extent }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent {
    pub base: BaseStructure,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

impl Extent {
    pub fn sized(size: [u32; 2]) -> Self {
        Self { base: BaseStructure::new(EXTENT, 1), width: size[0], height: size[1], depth: 1 }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> Self {
        Self { base: BaseStructure::new(EXTENT, 1), ..Default::default() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ViewportHandle {
    pub base: BaseStructure,
    pub viewport_id: u32,
}

impl ViewportHandle {
    pub fn new(viewport_id: u32) -> Self {
        Self { base: BaseStructure::new(VIEWPORT_HANDLE, 1), viewport_id }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DlssOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub preset: u32,
    pub pre_exposure: f32,
    pub color_buffers_hdr: u32,
    pub use_auto_exposure: u32,
}

impl DlssOptions {
    pub fn new(mode: u32, output: [u32; 2], preset: u32) -> Self {
        Self {
            base: BaseStructure::new(DLSS_OPTIONS, 1),
            mode,
            output_width: output[0],
            output_height: output[1],
            preset,
            pre_exposure: 1.0,
            color_buffers_hdr: 0,
            use_auto_exposure: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DlssOptimalSettings {
    pub base: BaseStructure,
    pub optimal_render_width: u32,
    pub optimal_render_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DlssgOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub num_frames_to_generate: u32,
    pub flags: u32,
    pub num_back_buffers: u32,
    pub color_width: u32,
    pub color_height: u32,
    pub on_error_callback: Option<unsafe extern "C" fn(*const i32)>,
}

impl DlssgOptions {
    pub fn new(mode: u32) -> Self {
        Self { base: BaseStructure::new(DLSSG_OPTIONS, 1), mode, ..Default::default() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DlssgState {
    pub base: BaseStructure,
    pub num_frames_to_generate_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ReflexOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub frame_limit_us: u32,
    pub use_markers_to_optimize: bool,
    pub virtual_key: u32,
    pub id_thread: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PclOptions {
    pub base: BaseStructure,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Constants {
    pub base: BaseStructure,
    pub jitter_offset: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Camera {
    pub base: BaseStructure,
    pub view: [f32; 16],
    pub proj: [f32; 16],
    pub proj_inv: [f32; 16],
    pub render_width: u32,
    pub render_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameToken {
    pub base: BaseStructure,
    pub frame_index: u32,
}

// Function pointer types
pub type SlInit = unsafe extern "system" fn(*const Preferences, u32) -> SlResult;
pub type SlIsFeatureSupported = unsafe extern "system" fn(u32, *const AdapterInfo) -> SlResult;
pub type SlEvaluateFeature = unsafe extern "system" fn(u32, *mut FrameToken, *const *const BaseStructure, u32, *mut c_void) -> SlResult;
pub type SlFreeResources = unsafe extern "system" fn(u32, *const ViewportHandle) -> SlResult;
pub type SlSetTagForFrame = unsafe extern "system" fn(*mut FrameToken, *const ViewportHandle, *const ResourceTag, u32, *mut c_void) -> SlResult;
pub type SlGetFeatureRequirements = unsafe extern "system" fn(u32, *mut FeatureRequirements) -> SlResult;
pub type SlGetFeatureVersion = unsafe extern "system" fn(u32, *mut FeatureVersion) -> SlResult;
pub type SlUpgradeInterface = unsafe extern "system" fn(*mut *mut c_void) -> SlResult;
pub type SlSetConstants = unsafe extern "system" fn(*const Constants, *mut FrameToken, *const ViewportHandle) -> SlResult;
pub type SlGetNativeInterface = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> SlResult;
pub type SlGetFeatureFunction = unsafe extern "system" fn(u32, *const i8, *mut *mut c_void) -> SlResult;
pub type SlGetNewFrameToken = unsafe extern "system" fn(*mut *mut FrameToken, *const u32) -> SlResult;
pub type SlSetD3DDevice = unsafe extern "system" fn(*mut c_void) -> SlResult;
pub type SlShutdown = unsafe extern "system" fn() -> SlResult;

pub type SlDlssGetOptimalSettings = unsafe extern "system" fn(*const DlssOptions, *mut DlssOptimalSettings) -> SlResult;
pub type SlDlssSetOptions = unsafe extern "system" fn(*const ViewportHandle, *const DlssOptions) -> SlResult;
pub type SlDlssDSetOptions = unsafe extern "system" fn(*const ViewportHandle, *const DlssDOptions) -> SlResult;
pub type SlDlssgSetOptions = unsafe extern "system" fn(*const ViewportHandle, *const DlssgOptions) -> SlResult;
pub type SlDlssgGetState = unsafe extern "system" fn(*const ViewportHandle, *mut DlssgState, *mut c_void) -> SlResult;
pub type SlReflexSetOptions = unsafe extern "system" fn(*const ReflexOptions) -> SlResult;
pub type SlReflexSleep = unsafe extern "system" fn(u32) -> SlResult;
pub type SlPclSetMarker = unsafe extern "system" fn(u32, *mut FrameToken) -> SlResult;
pub type SlNisSetOptions = unsafe extern "system" fn(*const ViewportHandle, *const NisOptions) -> SlResult;
pub type SlDeepDvcSetOptions = unsafe extern "system" fn(*const ViewportHandle, *const DeepDvcOptions) -> SlResult;
pub type SlNrdSetConstants = unsafe extern "system" fn(*const ViewportHandle, *const NrdOptions) -> SlResult;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DlssDOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub preset: u32,
    pub normal_roughness_mode: u32,
    pub pre_exposure: f32,
    pub color_buffers_hdr: u32,
    pub use_auto_exposure: u32,
    pub sharpness: f32,
}

impl DlssDOptions {
    pub fn new(mode: u32, output: [u32; 2], preset: u32) -> Self {
        Self {
            base: BaseStructure::new(DLSSD_OPTIONS, 1),
            mode,
            output_width: output[0],
            output_height: output[1],
            preset,
            normal_roughness_mode: 1,
            pre_exposure: 1.0,
            color_buffers_hdr: 0,
            use_auto_exposure: 0,
            sharpness: 0.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NisOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub hdr_mode: u32,
    pub sharpness: f32,
}

impl NisOptions {
    pub fn new(mode: u32, hdr_mode: u32, sharpness: f32) -> Self {
        Self {
            base: BaseStructure::new(NIS_OPTIONS, 1),
            mode,
            hdr_mode,
            sharpness,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DeepDvcOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub intensity: f32,
    pub saturation_boost: f32,
}

impl DeepDvcOptions {
    pub fn new(mode: u32, intensity: f32, saturation_boost: f32) -> Self {
        Self {
            base: BaseStructure::new(DEEPDVC_OPTIONS, 1),
            mode,
            intensity,
            saturation_boost,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NrdOptions {
    pub base: BaseStructure,
    pub method_mask: u32,
    pub enable: u32,
}

impl NrdOptions {
    pub fn new(method_mask: u32, enable: bool) -> Self {
        Self {
            base: BaseStructure::new(NRD_OPTIONS, 1),
            method_mask,
            enable: boolean(enable),
        }
    }
}

pub fn result_name(code: SlResult) -> &'static str {
    match code {
        0 => "OK",
        0x80000001 => "NOT_INITIALIZED",
        0x80000002 => "INVALID_POINTER",
        0x80000003 => "INVALID_PARAMETER",
        0x80000004 => "UNSUPPORTED",
        0x80000005 => "ALREADY_EXISTS",
        0x80000006 => "NOT_FOUND",
        0x80000007 => "OUT_OF_MEMORY",
        0x80000008 => "DEVICE_LOST",
        0x80000009 => "NOT_AVAILABLE",
        0x8000000A => "NOT_SUPPORTED",
        0x8000000B => "INVALID_STATE",
        0x8000000C => "TIMEOUT",
        0x8000000D => "INSUFFICIENT_PRIVILEGES",
        0x8000000E => "API_ERROR",
        0x8000000F => "UNKNOWN",
        0x80000010 => "VERSION_MISMATCH",
        0x80000011 => "INCOMPATIBLE_API",
        0x80000012 => "UNSUPPORTED_FEATURE",
        0x80000013 => "REQUIRED_FEATURE_MISSING",
        0x80000014 => "INVALID_RESOURCE",
        0x80000015 => "RESOURCE_BUSY",
        0x80000016 => "RESOURCE_NOT_MAPPED",
        0x80000017 => "SHADER_COMPILATION_FAILED",
        0x80000018 => "PIPELINE_CREATION_FAILED",
        0x80000019 => "DESCRIPTOR_HEAP_FULL",
        0x8000001A => "QUERY_NOT_AVAILABLE",
        0x8000001B => "FEATURE_NOT_ENABLED",
        0x8000001C => "ADAPTER_NOT_FOUND",
        0x8000001D => "DISPLAY_NOT_FOUND",
        0x8000001E => "SWAPCHAIN_ERROR",
        0x8000001F => "COMMAND_QUEUE_ERROR",
        0x80000020 => "COMMAND_LIST_ERROR",
        0x80000021 => "FENCE_ERROR",
        0x80000022 => "HEAP_ERROR",
        0x80000023 => "RESOURCE_CREATION_FAILED",
        0x80000024 => "RESOURCE_BINDING_FAILED",
        0x80000025 => "DESCRIPTOR_CREATION_FAILED",
        0x80000026 => "QUERY_CREATION_FAILED",
        0x80000027 => "FENCE_CREATION_FAILED",
        0x80000028 => "HEAP_CREATION_FAILED",
        0x80000029 => "INVALID_ARGUMENT",
        0x8000002A => "BUFFER_TOO_SMALL",
        0x8000002B => "FEATURE_ALREADY_LOADED",
        0x8000002C => "FEATURE_NOT_LOADED",
        0x8000002D => "INVALID_HANDLE",
        0x8000002E => "OUT_OF_DATE",
        0x8000002F => "DEVICE_REMOVED",
        0x80000030 => "DRIVER_INTERNAL_ERROR",
        0x80000031 => "INVALID_CALL",
        0x80000032 => "PIPELINE_STATE_ERROR",
        0x80000033 => "SHADER_ERROR",
        0x80000034 => "DESCRIPTOR_ERROR",
        0x80000035 => "QUERY_ERROR",
        0x80000036 => "FENCE_ERROR_WAIT",
        0x80000037 => "HEAP_ERROR_ALLOC",
        0x80000038 => "RESOURCE_ERROR_MAP",
        0x80000039 => "RESOURCE_ERROR_UNMAP",
        0x8000003A => "COMMAND_ALLOCATOR_ERROR",
        0x8000003B => "COMMAND_LIST_ERROR_RESET",
        0x8000003C => "COMMAND_LIST_ERROR_CLOSE",
        0x8000003D => "COMMAND_LIST_ERROR_EXECUTE",
        0x8000003E => "COMMAND_QUEUE_ERROR_SUBMIT",
        0x8000003F => "COMMAND_QUEUE_ERROR_WAIT",
        0x80000040 => "COMMAND_QUEUE_ERROR_SIGNAL",
        0x80000041 => "SWAPCHAIN_ERROR_PRESENT",
        0x80000042 => "SWAPCHAIN_ERROR_RESIZE",
        0x80000043 => "SWAPCHAIN_ERROR_GET_BUFFER",
        0x80000044 => "SWAPCHAIN_ERROR_SET_FULLSCREEN",
        0x80000045 => "ADAPTER_ERROR_ENUM",
        0x80000046 => "ADAPTER_ERROR_DESC",
        0x80000047 => "FACTORY_ERROR_CREATE",
        0x80000048 => "FACTORY_ERROR_ENUM",
        0x80000049 => "OUTPUT_ERROR_GET_DESC",
        0x8000004A => "OUTPUT_ERROR_FIND_MODE",
        0x8000004B => "MODE_ERROR_NOT_SUPPORTED",
        0x8000004C => "FEATURE_ERROR_INIT",
        0x8000004D => "FEATURE_ERROR_SHUTDOWN",
        0x8000004E => "FEATURE_ERROR_EVALUATE",
        0x8000004F => "FEATURE_ERROR_TAG",
        0x80000050 => "FEATURE_ERROR_CONSTANTS",
        0x80000051 => "FEATURE_ERROR_OPTIONS",
        0x80000052 => "FEATURE_ERROR_STATE",
        0x80000053 => "FEATURE_ERROR_REQUIREMENTS",
        0x80000054 => "FEATURE_ERROR_VERSION",
        0x80000055 => "FEATURE_ERROR_UPGRADE",
        0x80000056 => "FEATURE_ERROR_NATIVE",
        0x80000057 => "FEATURE_ERROR_FUNCTION",
        0x80000058 => "FEATURE_ERROR_FRAME_TOKEN",
        0x80000059 => "FEATURE_ERROR_D3D_DEVICE",
        0x8000005A => "FEATURE_ERROR_LOG",
        0x8000005B => "FEATURE_ERROR_ALLOCATE",
        0x8000005C => "FEATURE_ERROR_RELEASE",
        0x8000005D => "FEATURE_ERROR_PREFERENCES",
        0x8000005E => "FEATURE_ERROR_ADAPTER_INFO",
        0x8000005F => "FEATURE_ERROR_RESOURCE",
        0x80000060 => "FEATURE_ERROR_RESOURCE_TAG",
        0x80000061 => "FEATURE_ERROR_EXTENT",
        0x80000062 => "FEATURE_ERROR_VIEWPORT",
        0x80000063 => "FEATURE_ERROR_CAMERA",
        0x80000064 => "FEATURE_ERROR_CONSTANTS_STRUCT",
        _ => "UNKNOWN_ERROR",
    }
}

pub fn boolean(b: bool) -> u32 {
    b as u32
}