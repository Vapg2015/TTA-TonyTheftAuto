//! Shared plumbing for every VIctory crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.

pub mod config;
pub mod logging;
pub mod policy;
pub mod profile;
pub mod sdk;

pub use config::Config;
pub use policy::{
    PolicyError, ensure_outside_game_dir, ensure_outside_repo, ensure_writable_user_dir,
};
pub use profile::{
    ConsoleModel, DlssPreset, DlssQualityMode, InputConfig, NvidiaSuiteConfig,
    PROFILE_SCHEMA_VERSION, ProfilePaths, RayTracingConfig, ReflexMode, UpscalerPreference,
    VictoryProfile,
};
