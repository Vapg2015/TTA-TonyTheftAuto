//! The DLSS plan: what mode, what render sizes, and the frame's camera.

#![allow(dead_code)]

use crate::streamline::abi::*;

/// The DLSS modes we support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dlaa,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Dlaa => "dlaa",
            Mode::Quality => "quality",
            Mode::Balanced => "balanced",
            Mode::Performance => "performance",
            Mode::UltraPerformance => "ultraperformance",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "dlaa" => Some(Mode::Dlaa),
            "quality" => Some(Mode::Quality),
            "balanced" => Some(Mode::Balanced),
            "performance" => Some(Mode::Performance),
            "ultraperformance" => Some(Mode::UltraPerformance),
            _ => None,
        }
    }
}

/// The modes in the order we try them (largest render first).
pub const MODES: [u32; 5] = [
    DLSS_MODE_DLAA,
    DLSS_MODE_QUALITY,
    DLSS_MODE_BALANCED,
    DLSS_MODE_PERFORMANCE,
    DLSS_MODE_ULTRA_PERFORMANCE,
];

/// The DLSS mode constants from the SDK.
pub mod abi_mode {
    pub const DLSS_MODE_DLAA: u32 = 0;
    pub const DLSS_MODE_QUALITY: u32 = 1;
    pub const DLSS_MODE_BALANCED: u32 = 2;
    pub const DLSS_MODE_PERFORMANCE: u32 = 3;
    pub const DLSS_MODE_ULTRA_PERFORMANCE: u32 = 4;
}

pub use abi_mode::*;

/// Picks the DLSS mode whose optimal render size holds the title's render.
/// The title may render smaller (e.g. 1280x720 on Series S) or larger.
pub fn pick_mode(render: [u32; 2], _output: [u32; 2], optimal_of_mode: impl Fn(u32) -> Option<[u32; 2]>) -> Option<u32> {
    // Try modes from largest render to smallest.
    for &mode in &MODES {
        if let Some(optimal) = optimal_of_mode(mode)
            && optimal[0] >= render[0]
            && optimal[1] >= render[1]
        {
            return Some(mode);
        }
    }
    None
}

/// The SL mode name (for logging).
pub fn sl_mode_name(mode: u32) -> &'static str {
    match mode {
        DLSS_MODE_DLAA => "DLAA",
        DLSS_MODE_QUALITY => "Quality",
        DLSS_MODE_BALANCED => "Balanced",
        DLSS_MODE_PERFORMANCE => "Performance",
        DLSS_MODE_ULTRA_PERFORMANCE => "UltraPerformance",
        _ => "Unknown",
    }
}

/// A pair of floats from an environment variable like "x,y" or "x y".
pub fn pair(s: Option<&str>) -> [f32; 2] {
    let mut out = [1.0, 1.0];
    if let Some(s) = s {
        let parts: Vec<&str> = s.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2 {
            if let Ok(x) = parts[0].parse() {
                out[0] = x;
            }
            if let Ok(y) = parts[1].parse() {
                out[1] = y;
            }
        }
    }
    out
}

/// The preset number from a name (default, e, f, j, k, l, m).
pub fn preset(name: &str) -> Option<u32> {
    match name {
        "default" => Some(0),
        "e" => Some(1),
        "f" => Some(2),
        "j" => Some(3),
        "k" => Some(4),
        "l" => Some(5),
        "m" => Some(6),
        _ => None,
    }
}

/// FidelityFX flags (from ffx_interface.h).
pub mod ffx {
    pub const FFX_AUTO_EXPOSURE: u32 = 0x00000001;
    pub const FFX_HIGH_DYNAMIC_RANGE: u32 = 0x00000002;
    pub const FFX_MOTION_VECTORS_JITTER: u32 = 0x00000004;
    pub const FFX_MOTION_VECTORS_DEPTH: u32 = 0x00000008;
    pub const FFX_MOTION_VECTORS_SCREEN: u32 = 0x00000010;
    pub const FFX_ENABLE_SHARPENING: u32 = 0x00000020;
    pub const FFX_AUTO_REACTIVE: u32 = 0x00000040;
    pub const FFX_RENDER_SIZE_OPTIMAL: u32 = 0x00000080;
}

/// The camera: the title's view/proj matrices and render/output sizes.
/// Filled by `victory_hle::modules::fidelityfx` from the title's FidelityFX context.
#[derive(Clone, Copy, Debug, Default)]
pub struct Camera {
    pub view: [f32; 16],
    pub proj: [f32; 16],
    pub proj_inv: [f32; 16],
    pub render: [u32; 2],
    pub output: [u32; 2],
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
    pub flags: u32,
}

impl Camera {
    /// The render size as [width, height].
    pub fn render(&self) -> [u32; 2] {
        self.render
    }

    /// The output size as [width, height].
    pub fn output(&self) -> [u32; 2] {
        self.output
    }

    /// The motion vector size (same as render).
    pub fn motion_size(&self) -> [u32; 2] {
        self.render
    }

    /// Whether depth is inverted (far=0, near=1).
    pub fn depth_inverted(&self) -> bool {
        self.near > self.far
    }

    /// Whether the title sends motion vectors in display space.
    pub fn display_motion_vectors(&self) -> bool {
        self.flags & ffx::FFX_MOTION_VECTORS_SCREEN != 0
    }

    /// The constants for this frame: jitter offset and motion vector scale.
    pub fn constants(&self, jitter: [f32; 2], mvec: [f32; 2]) -> Constants {
        let (jx, jy) = (jitter[0] / self.render[0] as f32, jitter[1] / self.render[1] as f32);
        Constants {
            base: BaseStructure::new(CONSTANTS, 1),
            jitter_offset: [jx, jy],
            mvec_scale: mvec,
            camera_near: self.near,
            camera_far: self.far,
            camera_fov: self.fov_y,
        }
    }

    /// The camera's near/far planes in the order DLSS expects (near first).
    pub fn planes_in_order(&self) -> [f32; 2] {
        if self.depth_inverted() {
            [self.far, self.near]
        } else {
            [self.near, self.far]
        }
    }
}

/// The input state DLSS needs for a texture in `_state`.
pub fn input_state(_state: u32) -> u32 {
    // D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    0x80 | 0x100
}

/// The output state DLSS needs for a texture in `_state`.
pub fn output_state(_state: u32) -> u32 {
    // D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    0x8000
}