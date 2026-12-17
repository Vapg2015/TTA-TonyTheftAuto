//! NVIDIA Ada Streamline suite state machine & feature configuration.
//!
//! Manages:
//! - `UpscalerState` (`Auto` with 120-frame hysteresis between `sl.dlss_d` Ray
//!   Reconstruction and `sl.dlss` Transformer K/J, plus `slFreeResources` VRAM
//!   weight eviction).
//! - Ada suite switches (`sl.dlss_d`, `sl.dlss`, `sl.dlss_g`, `sl.reflex`,
//!   `sl.pcl`, `sl.nis`, `sl.deepdvc`, `sl.nrd`).

use victory_core::{NvidiaSuiteConfig, ReflexMode, UpscalerPreference};

use crate::streamline::abi;

/// Hysteresis lock duration (in frames) after a scene/pass omits required
/// Ray Reconstruction G-Buffer targets before RR can re-engage.
pub const RR_HYSTERESIS_FRAMES: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpscalerState {
    Inactive,
    Probing,
    ActiveRayReconstruction,
    ActiveDlssTransformer {
        hysteresis_frames: u32,
        locked_to_sr: bool,
    },
}

impl UpscalerState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inactive => "Inactive",
            Self::Probing => "Probing",
            Self::ActiveRayReconstruction => "DLSS-RR (sl.dlss_d)",
            Self::ActiveDlssTransformer {
                locked_to_sr: true, ..
            } => "DLSS-SR Transformer (Locked)",
            Self::ActiveDlssTransformer { .. } => "DLSS-SR Transformer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpscalerDecision {
    pub active_feature: Option<u32>,
    pub evict_feature: Option<u32>,
    pub state: UpscalerState,
}

/// Pure state machine governing `sl.dlss_d` (RR) <-> `sl.dlss` (Transformer)
/// transitions, 120-frame hysteresis, and `slFreeResources` weight eviction.
#[derive(Clone, Debug)]
pub struct UpscalerController {
    pub state: UpscalerState,
    pub preference: UpscalerPreference,
    pub rr_available: bool,
    pub sr_available: bool,
    pub evicted_rr_count: u64,
    pub evicted_sr_count: u64,
}

impl UpscalerController {
    pub fn new(preference: UpscalerPreference, rr_available: bool, sr_available: bool) -> Self {
        let initial = if !rr_available && !sr_available {
            UpscalerState::Inactive
        } else {
            UpscalerState::Probing
        };
        Self {
            state: initial,
            preference,
            rr_available,
            sr_available,
            evicted_rr_count: 0,
            evicted_sr_count: 0,
        }
    }

    pub fn set_availability(&mut self, rr_available: bool, sr_available: bool) {
        self.rr_available = rr_available;
        self.sr_available = sr_available;
        if !rr_available && !sr_available {
            self.state = UpscalerState::Inactive;
        } else if matches!(self.state, UpscalerState::Inactive) {
            self.state = UpscalerState::Probing;
        }
    }

    pub fn step(&mut self, has_complete_gbuffer: bool) -> UpscalerDecision {
        if !self.rr_available && !self.sr_available {
            self.state = UpscalerState::Inactive;
            return UpscalerDecision {
                active_feature: None,
                evict_feature: None,
                state: self.state,
            };
        }

        match self.preference {
            UpscalerPreference::ForceDlssTransformer | UpscalerPreference::Dlaa => {
                self.step_force_sr()
            }
            UpscalerPreference::ForceRayReconstruction => self.step_force_rr(),
            UpscalerPreference::RayReconstructionAuto => self.step_auto(has_complete_gbuffer),
            UpscalerPreference::NativeOff => {
                self.state = UpscalerState::Inactive;
                UpscalerDecision {
                    active_feature: None,
                    evict_feature: None,
                    state: self.state,
                }
            }
        }
    }

    fn step_force_sr(&mut self) -> UpscalerDecision {
        if !self.sr_available {
            self.state = UpscalerState::Inactive;
            return UpscalerDecision {
                active_feature: None,
                evict_feature: None,
                state: self.state,
            };
        }
        let evict = if matches!(self.state, UpscalerState::ActiveRayReconstruction) {
            self.evicted_rr_count += 1;
            Some(abi::FEATURE_DLSS_RR)
        } else {
            None
        };
        self.state = UpscalerState::ActiveDlssTransformer {
            hysteresis_frames: 0,
            locked_to_sr: true,
        };
        UpscalerDecision {
            active_feature: Some(abi::FEATURE_DLSS),
            evict_feature: evict,
            state: self.state,
        }
    }

    fn step_force_rr(&mut self) -> UpscalerDecision {
        if !self.rr_available {
            return self.step_force_sr();
        }
        let evict = if matches!(self.state, UpscalerState::ActiveDlssTransformer { .. }) {
            self.evicted_sr_count += 1;
            Some(abi::FEATURE_DLSS)
        } else {
            None
        };
        self.state = UpscalerState::ActiveRayReconstruction;
        UpscalerDecision {
            active_feature: Some(abi::FEATURE_DLSS_RR),
            evict_feature: evict,
            state: self.state,
        }
    }

    fn step_auto(&mut self, has_complete_gbuffer: bool) -> UpscalerDecision {
        match self.state {
            UpscalerState::Inactive | UpscalerState::Probing => {
                if self.rr_available && has_complete_gbuffer {
                    self.state = UpscalerState::ActiveRayReconstruction;
                    UpscalerDecision {
                        active_feature: Some(abi::FEATURE_DLSS_RR),
                        evict_feature: None,
                        state: self.state,
                    }
                } else if self.sr_available {
                    self.state = UpscalerState::ActiveDlssTransformer {
                        hysteresis_frames: if self.rr_available {
                            RR_HYSTERESIS_FRAMES
                        } else {
                            0
                        },
                        locked_to_sr: false,
                    };
                    UpscalerDecision {
                        active_feature: Some(abi::FEATURE_DLSS),
                        evict_feature: None,
                        state: self.state,
                    }
                } else {
                    self.state = UpscalerState::Probing;
                    UpscalerDecision {
                        active_feature: None,
                        evict_feature: None,
                        state: self.state,
                    }
                }
            }
            UpscalerState::ActiveRayReconstruction => {
                if self.rr_available && has_complete_gbuffer {
                    UpscalerDecision {
                        active_feature: Some(abi::FEATURE_DLSS_RR),
                        evict_feature: None,
                        state: self.state,
                    }
                } else if self.sr_available {
                    self.evicted_rr_count += 1;
                    self.state = UpscalerState::ActiveDlssTransformer {
                        hysteresis_frames: RR_HYSTERESIS_FRAMES,
                        locked_to_sr: false,
                    };
                    UpscalerDecision {
                        active_feature: Some(abi::FEATURE_DLSS),
                        evict_feature: Some(abi::FEATURE_DLSS_RR),
                        state: self.state,
                    }
                } else {
                    self.state = UpscalerState::Probing;
                    UpscalerDecision {
                        active_feature: None,
                        evict_feature: None,
                        state: self.state,
                    }
                }
            }
            UpscalerState::ActiveDlssTransformer {
                hysteresis_frames,
                locked_to_sr,
            } => {
                if !locked_to_sr && self.rr_available && has_complete_gbuffer {
                    if hysteresis_frames == 0 {
                        self.evicted_sr_count += 1;
                        self.state = UpscalerState::ActiveRayReconstruction;
                        return UpscalerDecision {
                            active_feature: Some(abi::FEATURE_DLSS_RR),
                            evict_feature: Some(abi::FEATURE_DLSS),
                            state: self.state,
                        };
                    }
                    self.state = UpscalerState::ActiveDlssTransformer {
                        hysteresis_frames: hysteresis_frames - 1,
                        locked_to_sr: false,
                    };
                } else if !has_complete_gbuffer && self.rr_available && !locked_to_sr {
                    // Reset hysteresis whenever G-Buffer is absent again.
                    self.state = UpscalerState::ActiveDlssTransformer {
                        hysteresis_frames: RR_HYSTERESIS_FRAMES,
                        locked_to_sr: false,
                    };
                }
                UpscalerDecision {
                    active_feature: self.sr_available.then_some(abi::FEATURE_DLSS),
                    evict_feature: None,
                    state: self.state,
                }
            }
        }
    }
}

/// Optional Ada suite toggles resolved from environment / `VictoryProfile`.
#[derive(Clone, Debug)]
pub struct AdaSuiteAsked {
    pub preference: UpscalerPreference,
    pub ray_reconstruction: bool,
    pub reflex_mode: ReflexMode,
    pub nis: bool,
    pub nis_sharpness: f32,
    pub deepdvc: bool,
    pub deepdvc_intensity: f32,
    pub deepdvc_saturation: f32,
    pub nrd: bool,
}

impl Default for AdaSuiteAsked {
    fn default() -> Self {
        let cfg = NvidiaSuiteConfig::default();
        Self::from_profile(&cfg)
    }
}

impl AdaSuiteAsked {
    pub fn from_profile(cfg: &NvidiaSuiteConfig) -> Self {
        Self {
            preference: cfg.upscaler,
            ray_reconstruction: !matches!(cfg.upscaler, UpscalerPreference::ForceDlssTransformer),
            reflex_mode: cfg.reflex_mode,
            nis: false,
            nis_sharpness: 0.35,
            deepdvc: false,
            deepdvc_intensity: 0.5,
            deepdvc_saturation: 0.2,
            nrd: false,
        }
    }

    pub fn from_env() -> Self {
        let mut out = Self::default();
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        if let Ok(val) = std::env::var("VICTORY_DLSS_RR") {
            match val.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "sr" => {
                    out.preference = UpscalerPreference::ForceDlssTransformer;
                    out.ray_reconstruction = false;
                }
                "force" | "rr" => {
                    out.preference = UpscalerPreference::ForceRayReconstruction;
                    out.ray_reconstruction = true;
                }
                "1" | "auto" => {
                    out.preference = UpscalerPreference::RayReconstructionAuto;
                    out.ray_reconstruction = true;
                }
                _ => {}
            }
        }
        if let Ok(val) = std::env::var("VICTORY_REFLEX") {
            match val.trim().to_ascii_lowercase().as_str() {
                "0" | "off" => out.reflex_mode = ReflexMode::Off,
                "1" | "on" | "low-latency" => out.reflex_mode = ReflexMode::LowLatency,
                "boost" | "2" => out.reflex_mode = ReflexMode::LowLatencyBoost,
                _ => {}
            }
        }
        if on("VICTORY_NIS") {
            out.nis = true;
        }
        if on("VICTORY_DEEPDVC") {
            out.deepdvc = true;
        }
        if on("VICTORY_NRD") {
            out.nrd = true;
        }
        out
    }
}

/// Runtime status snapshot for telemetry (F3 panel / tests).
#[derive(Clone, Debug, Default)]
pub struct AdaSuiteStatus {
    pub upscaler_state: &'static str,
    pub rr_ready: bool,
    pub sr_ready: bool,
    pub fg_ready: bool,
    pub reflex_boost: bool,
    pub nis_ready: bool,
    pub deepdvc_ready: bool,
    pub nrd_ready: bool,
    pub evicted_rr_count: u64,
    pub evicted_sr_count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_state_machine_hysteresis_and_eviction() {
        let mut ctrl = UpscalerController::new(UpscalerPreference::RayReconstructionAuto, true, true);
        assert_eq!(ctrl.state, UpscalerState::Probing);

        // G-Buffer present -> engages Ray Reconstruction.
        let d = ctrl.step(true);
        assert_eq!(d.active_feature, Some(abi::FEATURE_DLSS_RR));
        assert_eq!(d.evict_feature, None);
        assert_eq!(ctrl.state, UpscalerState::ActiveRayReconstruction);

        // G-Buffer drops -> switches to DLSS-SR Transformer, evicts RR, locks 120-frame hysteresis.
        let d = ctrl.step(false);
        assert_eq!(d.active_feature, Some(abi::FEATURE_DLSS));
        assert_eq!(d.evict_feature, Some(abi::FEATURE_DLSS_RR));
        assert_eq!(ctrl.evicted_rr_count, 1);

        // Even with G-Buffer back, hysteresis holds SR for RR_HYSTERESIS_FRAMES frames.
        for _ in 0..RR_HYSTERESIS_FRAMES {
            let step = ctrl.step(true);
            assert_eq!(step.active_feature, Some(abi::FEATURE_DLSS));
            assert_eq!(step.evict_feature, None);
        }

        // After hysteresis expires, RR re-engages and evicts SR weights.
        let back_to_rr = ctrl.step(true);
        assert_eq!(back_to_rr.active_feature, Some(abi::FEATURE_DLSS_RR));
        assert_eq!(back_to_rr.evict_feature, Some(abi::FEATURE_DLSS));
        assert_eq!(ctrl.evicted_sr_count, 1);
    }

    #[test]
    fn force_transformer_locks_and_evicts_rr() {
        let mut ctrl = UpscalerController::new(UpscalerPreference::RayReconstructionAuto, true, true);
        let _ = ctrl.step(true);
        ctrl.preference = UpscalerPreference::ForceDlssTransformer;
        let d = ctrl.step(true);
        assert_eq!(d.active_feature, Some(abi::FEATURE_DLSS));
        assert_eq!(d.evict_feature, Some(abi::FEATURE_DLSS_RR));
        assert_eq!(
            ctrl.state,
            UpscalerState::ActiveDlssTransformer {
                hysteresis_frames: 0,
                locked_to_sr: true
            }
        );
    }
}
