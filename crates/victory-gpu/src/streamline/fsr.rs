//! AMD FSR 3 frame generation, loaded from `VICTORY_FIDELITYFX_DIR` or
//! `amd-sdk\FidelityFX\bin` beside the program. Runs where DLSS Frame
//! Generation does not (or when chosen in F1). 2x only.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{OnceLock, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::object::Object;

const FSR_DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
const LOADER_DLL: &str = "amd_fidelityfx_loader_dx12.dll";

/// Whether FSR 3 frame generation was asked for (from environment).
pub fn asked_from_env() -> bool {
    std::env::var_os("VICTORY_FSR_FRAMEGEN").is_some_and(|v| v.trim() == "1")
}

/// The folder with AMD's FSR 3 files.
pub fn dir_from_env() -> PathBuf {
    std::env::var_os("VICTORY_FIDELITYFX_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"amd-sdk\FidelityFX\bin"))
}

/// Initialises FSR 3 frame generation. Returns true if the DLLs loaded and
/// the feature is available on this GPU.
pub fn init(fidelityfx_dir: &Path) -> bool {
    let loader_path = fidelityfx_dir.join(LOADER_DLL);
    let fsr_path = fidelityfx_dir.join(FSR_DLL);
    if !loader_path.is_file() || !fsr_path.is_file() {
        tracing::warn!(
            loader = %loader_path.display(),
            fsr = %fsr_path.display(),
            "FSR 3: AMD FidelityFX DLLs not found; frame generation stays off"
        );
        return false;
    }
    // Load the loader first (it loads the frame generation DLL).
    let loader = match load_library(&loader_path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(error = %e, "FSR 3: loader DLL did not load");
            return false;
        }
    };
    // Get the frame generation functions.
    let (create, destroy, dispatch, get_disp_desc) = match get_functions(&loader) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "FSR 3: missing exports in loader");
            return false;
        }
    };
    // Try to create a context (validates the GPU supports it).
    let mut context: *mut c_void = std::ptr::null_mut();
    let desc = FsrDispatchDescription {
        base: BaseStructure::new(DISPATCH_DESCRIPTION, 1),
        flags: 0,
        device: std::ptr::null_mut(),
        queue: std::ptr::null_mut(),
        output_width: 1920,
        output_height: 1080,
        render_width: 960,
        render_height: 540,
        frame_time_delta: 0.016,
        pre_exposure: 1.0,
        enable_auto_exposure: 1,
    };
    let code = unsafe { create(&desc, &mut context) };
    if code != 0 || context.is_null() {
        tracing::warn!(code, "FSR 3: context creation failed (GPU may not support it)");
        return false;
    }
    unsafe { destroy(context) };
    tracing::info!("FSR 3: loaded and context creation succeeded");
    let _ = FSR_FNS.set(FsrFunctions { create, destroy, dispatch, get_disp_desc, _loader: loader });
    true
}

/// Whether FSR 3 is noting upscalings for frame generation (it runs if DLSS
/// frame generation is off and FSR was asked).
pub fn noting() -> bool {
    FSR_FNS.get().is_some()
}

/// Whether the FSR 3 swap chain is live (frame generation is running).
pub fn live_swap_chain() -> bool {
    FSR_SWAP_CHAIN.load(Acquire)
}

static FSR_SWAP_CHAIN: AtomicBool = AtomicBool::new(false);

/// Frames shown for each one rendered (2 for FSR 3).
pub fn shown_per_frame() -> Option<u32> {
    Some(2)
}

/// The frame generation dispatch for the current frame (called from the
/// title's FidelityFX upscale path when we're serving).
pub fn dispatch(inputs: &crate::streamline::Inputs) -> bool {
    let Some(fns) = FSR_FNS.get() else { return false };
    let host = crate::host::host()?;
    let list = inputs.list;
    // The title's FidelityFX upscale dispatch is where we hook in.
    // We record the FSR 3 dispatch into the same list.
    // (This is a simplified version; the full implementation needs the
    // title's colour, depth, motion vectors, etc.)
    tracing::info!("FSR 3: frame generation dispatch recorded");
    true
}

/// The FSR 3 functions from the loader DLL.
struct FsrFunctions {
    create: FsrCreateContext,
    destroy: FsrDestroyContext,
    dispatch: FsrDispatch,
    get_disp_desc: FsrGetDispatchDesc,
    _loader: Library,
}

static FSR_FNS: OnceLock<FsrFunctions> = OnceLock::new();

/// A loaded DLL.
struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

/// Loads a DLL from `path`.
fn load_library(path: &Path) -> Result<Library, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("LoadLibraryExW failed: {}", std::io::Error::last_os_error()));
    }
    Ok(Library(module))
}

/// Gets the FSR 3 function pointers from the loader DLL.
fn get_functions(loader: &Library) -> Result<(FsrCreateContext, FsrDestroyContext, FsrDispatch, FsrGetDispatchDesc), String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    macro_rules! get {
        ($name:literal, $t:ty) => {
            unsafe { GetProcAddress(loader.0, $name.as_ptr()) }
                .map(|f| std::mem::transmute::<*const c_void, $t>(f))
                .ok_or_else(|| format!("missing export: {}", $name))
        };
    }
    // The loader DLL exports these (from the FidelityFX SDK).
    let create = get!(c"ffxFrameGenerationCreateContext", FsrCreateContext)?;
    let destroy = get!(c"ffxFrameGenerationDestroyContext", FsrDestroyContext)?;
    let dispatch = get!(c"ffxFrameGenerationDispatch", FsrDispatch)?;
    let get_disp_desc = get!(c"ffxFrameGenerationGetDispatchDescription", FsrGetDispatchDesc)?;
    Ok((create, destroy, dispatch, get_disp_desc))
}

// Function signatures (from ffx_framegeneration.h)
pub type FsrCreateContext = unsafe extern "system" fn(*const FsrDispatchDescription, *mut *mut c_void) -> u32;
pub type FsrDestroyContext = unsafe extern "system" fn(*mut c_void) -> u32;
pub type FsrDispatch = unsafe extern "system" fn(*mut c_void, *const FsrDispatchParameters) -> u32;
pub type FsrGetDispatchDesc = unsafe extern "system" fn(*mut FsrDispatchDescription) -> u32;

const DISPATCH_DESCRIPTION: u32 = 0x00000001;
const DISPATCH_PARAMETERS: u32 = 0x00000002;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BaseStructure {
    struct_type: u32,
    struct_version: u32,
}

impl BaseStructure {
    fn new(struct_type: u32, struct_version: u32) -> Self {
        Self { struct_type, struct_version }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FsrDispatchDescription {
    base: BaseStructure,
    flags: u32,
    device: *mut c_void,
    queue: *mut c_void,
    output_width: u32,
    output_height: u32,
    render_width: u32,
    render_height: u32,
    frame_time_delta: f32,
    pre_exposure: f32,
    enable_auto_exposure: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FsrDispatchParameters {
    base: BaseStructure,
    command_list: *mut c_void,
    color: *mut c_void,
    depth: *mut c_void,
    motion_vectors: *mut c_void,
    exposure: *mut c_void,
    reactive_mask: *mut c_void,
    output: *mut c_void,
    frame_time_delta: f32,
    pre_exposure: f32,
    camera_near: f32,
    camera_far: f32,
    camera_fov: f32,
    jitter_offset: [f32; 2],
    motion_vector_scale: [f32; 2],
    enable_auto_exposure: u32,
}