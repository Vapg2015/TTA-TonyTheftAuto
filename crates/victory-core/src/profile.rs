//! Validated user profile (`%LOCALAPPDATA%\victory\profile.toml`), shared across
//! the desktop launcher, CLI runner, and in-game F1/F3 overlays.
//!
//! Enforces the immutable game dump invariant (`[SEC-GLOBAL-2]`): every writable
//! directory and file referenced by [`VictoryProfile`] (`cache_dir`, `data_dir`,
//! `sdk_dir`, `bindings_file`, and `profile.toml` itself) must reside outside both
//! the repository (`.victory-root`) and the title's `game_dir`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::default_victory_root;
use crate::policy::{ensure_outside_repo, ensure_writable_user_dir, path_starts_with, resolve};

pub const PROFILE_SCHEMA_VERSION: u32 = 1;

const fn default_schema_version() -> u32 {
    PROFILE_SCHEMA_VERSION
}

const fn default_true() -> bool {
    true
}

const fn default_shader_opt_mask() -> u32 {
    127
}

const fn default_mouse_sensitivity() -> f32 {
    0.135
}

fn fallback_victory_root() -> PathBuf {
    default_victory_root().unwrap_or_else(|_| std::env::temp_dir().join("victory"))
}

fn default_cache_dir() -> PathBuf {
    fallback_victory_root().join("cache")
}

fn default_data_dir() -> PathBuf {
    fallback_victory_root().join("data")
}

fn default_sdk_dir() -> PathBuf {
    fallback_victory_root().join("sdk")
}

fn default_bindings_file() -> PathBuf {
    fallback_victory_root().join("bindings.ini")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VictoryProfile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub paths: ProfilePaths,
    #[serde(default)]
    pub console: ConsoleModel,
    #[serde(default)]
    pub ray_tracing: RayTracingConfig,
    #[serde(default)]
    pub nvidia: NvidiaSuiteConfig,
    #[serde(default)]
    pub input: InputConfig,
}

impl Default for VictoryProfile {
    fn default() -> Self {
        Self::with_base_dir(&fallback_victory_root())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilePaths {
    #[serde(default)]
    pub game_exe: PathBuf,
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_sdk_dir")]
    pub sdk_dir: PathBuf,
}

impl Default for ProfilePaths {
    fn default() -> Self {
        let base = fallback_victory_root();
        Self {
            game_exe: PathBuf::new(),
            cache_dir: base.join("cache"),
            data_dir: base.join("data"),
            sdk_dir: base.join("sdk"),
        }
    }
}

impl ProfilePaths {
    /// Derives the immutable game dump directory from `game_exe` when configured.
    pub fn game_dir(&self) -> Option<&Path> {
        if self.game_exe.as_os_str().is_empty() {
            return None;
        }
        if self.game_exe.is_dir() {
            return Some(&self.game_exe);
        }
        let has_exe_ext = self
            .game_exe
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if has_exe_ext || self.game_exe.is_file() {
            self.game_exe
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .or(Some(&self.game_exe))
        } else {
            Some(&self.game_exe)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleModel {
    #[default]
    #[serde(alias = "series-x", alias = "series_x")]
    SeriesX,
    #[serde(alias = "series-s", alias = "series_s")]
    SeriesS,
}

impl ConsoleModel {
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::SeriesX => "series-x",
            Self::SeriesS => "series-s",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RayTracingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub gpu_only_bvh: bool,
    #[serde(default = "default_shader_opt_mask")]
    pub shader_opt_mask: u32,
}

impl Default for RayTracingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            gpu_only_bvh: true,
            shader_opt_mask: default_shader_opt_mask(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpscalerPreference {
    #[default]
    #[serde(alias = "auto", alias = "ray_reconstruction_auto")]
    RayReconstructionAuto,
    #[serde(alias = "force_ray_reconstruction")]
    ForceRayReconstruction,
    #[serde(alias = "force_dlss_transformer")]
    ForceDlssTransformer,
    #[serde(alias = "dlaa")]
    Dlaa,
    #[serde(alias = "off", alias = "native_off")]
    NativeOff,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DlssQualityMode {
    #[serde(alias = "dlaa")]
    Dlaa,
    #[default]
    #[serde(alias = "quality")]
    Quality,
    #[serde(alias = "balanced")]
    Balanced,
    #[serde(alias = "performance")]
    Performance,
    #[serde(alias = "ultraperformance", alias = "ultra_performance")]
    UltraPerformance,
}

impl DlssQualityMode {
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Dlaa => "dlaa",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::UltraPerformance => "ultraperformance",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DlssPreset {
    #[serde(alias = "default")]
    Default,
    #[serde(alias = "e")]
    PresetE,
    #[serde(alias = "f")]
    PresetF,
    #[serde(alias = "j")]
    PresetJ,
    #[default]
    #[serde(alias = "k")]
    PresetK,
    #[serde(alias = "l")]
    PresetL,
    #[serde(alias = "m")]
    PresetM,
}

impl DlssPreset {
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::PresetE => "e",
            Self::PresetF => "f",
            Self::PresetJ => "j",
            Self::PresetK => "k",
            Self::PresetL => "l",
            Self::PresetM => "m",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReflexMode {
    #[serde(alias = "off")]
    Off,
    #[serde(alias = "low_latency", alias = "on")]
    LowLatency,
    #[default]
    #[serde(alias = "low_latency_boost", alias = "boost")]
    LowLatencyBoost,
}

impl ReflexMode {
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::LowLatency => "1",
            Self::LowLatencyBoost => "boost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NvidiaSuiteConfig {
    #[serde(default)]
    pub upscaler: UpscalerPreference,
    #[serde(default)]
    pub dlss_mode: DlssQualityMode,
    #[serde(default)]
    pub dlss_preset: DlssPreset,
    #[serde(default = "default_true")]
    pub frame_gen_2x: bool,
    #[serde(default)]
    pub reflex_mode: ReflexMode,
    #[serde(default)]
    pub nis_sharpness: Option<f32>,
    #[serde(default)]
    pub deep_dvc: Option<f32>,
    #[serde(default = "default_true")]
    pub nrd_fallback: bool,
    #[serde(default = "default_true")]
    pub hdr_scrgb: bool,
    #[serde(default = "default_true")]
    pub rebar_upload_heaps: bool,
}

impl Default for NvidiaSuiteConfig {
    fn default() -> Self {
        Self {
            upscaler: UpscalerPreference::RayReconstructionAuto,
            dlss_mode: DlssQualityMode::Quality,
            dlss_preset: DlssPreset::PresetK,
            frame_gen_2x: true,
            reflex_mode: ReflexMode::LowLatencyBoost,
            nis_sharpness: None,
            deep_dvc: None,
            nrd_fallback: true,
            hdr_scrgb: true,
            rebar_upload_heaps: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputConfig {
    #[serde(default)]
    pub mnk_enabled: bool,
    #[serde(default = "default_bindings_file")]
    pub bindings_file: PathBuf,
    #[serde(default = "default_mouse_sensitivity")]
    pub mouse_sensitivity: f32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mnk_enabled: false,
            bindings_file: default_bindings_file(),
            mouse_sensitivity: default_mouse_sensitivity(),
        }
    }
}

impl VictoryProfile {
    /// Creates a profile whose writable paths are rooted under `base_dir`.
    pub fn with_base_dir(base_dir: &Path) -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            paths: ProfilePaths {
                game_exe: PathBuf::new(),
                cache_dir: base_dir.join("cache"),
                data_dir: base_dir.join("data"),
                sdk_dir: base_dir.join("sdk"),
            },
            console: ConsoleModel::SeriesX,
            ray_tracing: RayTracingConfig::default(),
            nvidia: NvidiaSuiteConfig::default(),
            input: InputConfig {
                mnk_enabled: false,
                bindings_file: base_dir.join("bindings.ini"),
                mouse_sensitivity: default_mouse_sensitivity(),
            },
        }
    }

    /// Default location of `profile.toml`: `VICTORY_PROFILE` if set, otherwise
    /// `%LOCALAPPDATA%\victory\profile.toml`.
    pub fn default_path() -> Result<PathBuf> {
        let path = match std::env::var_os("VICTORY_PROFILE").filter(|v| !v.is_empty()) {
            Some(explicit) => PathBuf::from(explicit),
            None => default_victory_root()?.join("profile.toml"),
        };
        ensure_outside_repo(&path)?;
        Ok(path)
    }

    /// Validates schema version, scalar bounds, and strict path confinement
    /// (`ensure_outside_repo` + `ensure_outside_game_dir`).
    pub fn validate(&self, target_profile_path: Option<&Path>) -> Result<()> {
        if self.schema_version != PROFILE_SCHEMA_VERSION {
            bail!(
                "unsupported VictoryProfile schema_version {} (expected {})",
                self.schema_version,
                PROFILE_SCHEMA_VERSION
            );
        }

        if !self.paths.game_exe.as_os_str().is_empty() {
            ensure_outside_repo(&self.paths.game_exe)?;
        }

        let game_dir = self.paths.game_dir();
        for (label, path) in [
            ("cache_dir", self.paths.cache_dir.as_path()),
            ("data_dir", self.paths.data_dir.as_path()),
            ("sdk_dir", self.paths.sdk_dir.as_path()),
            ("input.bindings_file", self.input.bindings_file.as_path()),
        ] {
            if path.as_os_str().is_empty() {
                bail!("profile path `{label}` must not be empty");
            }
            ensure_writable_user_dir(path, game_dir)
                .with_context(|| format!("validating profile `{label}`"))?;
        }

        if let Some(profile_path) = target_profile_path {
            ensure_writable_user_dir(profile_path, game_dir)
                .context("validating profile.toml destination")?;
        }

        let resolved_cache = resolve(&self.paths.cache_dir)?;
        let resolved_data = resolve(&self.paths.data_dir)?;
        if path_starts_with(&resolved_data, &resolved_cache)
            || path_starts_with(&resolved_cache, &resolved_data)
        {
            bail!(
                "data_dir ({}) and cache_dir ({}) must not overlap",
                self.paths.data_dir.display(),
                self.paths.cache_dir.display()
            );
        }

        if let Some(sharpness) = self.nvidia.nis_sharpness
            && (!sharpness.is_finite() || !(0.0..=1.0).contains(&sharpness))
        {
            bail!("nvidia.nis_sharpness ({sharpness}) must be within 0.0..=1.0");
        }
        if let Some(dvc) = self.nvidia.deep_dvc
            && (!dvc.is_finite() || !(0.0..=1.0).contains(&dvc))
        {
            bail!("nvidia.deep_dvc ({dvc}) must be within 0.0..=1.0");
        }
        if !self.input.mouse_sensitivity.is_finite()
            || !(0.015..=1.5).contains(&self.input.mouse_sensitivity)
        {
            bail!(
                "input.mouse_sensitivity ({}) must be within 0.015..=1.5",
                self.input.mouse_sensitivity
            );
        }
        Ok(())
    }

    pub fn from_toml_str(text: &str) -> Result<Self> {
        let profile: Self = toml::from_str(text).context("parsing VictoryProfile TOML")?;
        profile.validate(None)?;
        Ok(profile)
    }

    pub fn to_toml_string(&self) -> Result<String> {
        self.validate(None)?;
        toml::to_string_pretty(self).context("serializing VictoryProfile TOML")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        ensure_outside_repo(path)?;
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading profile {}", path.display()))?;
        let profile: Self = toml::from_str(&text)
            .with_context(|| format!("parsing profile {}", path.display()))?;
        profile.validate(Some(path))?;
        Ok(profile)
    }

    /// Loads `%LOCALAPPDATA%\victory\profile.toml` if present, or returns a validated default.
    pub fn load() -> Result<Self> {
        let path = Self::default_path()?;
        if path.is_file() {
            Self::load_from(&path)
        } else {
            let base = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(fallback_victory_root);
            let profile = Self::with_base_dir(&base);
            profile.validate(Some(&path))?;
            Ok(profile)
        }
    }

    /// Validates all paths against `.victory-root` and `game_dir`, then atomically writes `path`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        self.validate(Some(path))?;
        let text = toml::to_string_pretty(self).context("serializing VictoryProfile TOML")?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_writable_user_dir(parent, self.paths.game_dir())?;
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profile.toml");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
        ensure_writable_user_dir(&tmp_path, self.paths.game_dir())?;
        std::fs::write(&tmp_path, text.as_bytes())
            .with_context(|| format!("writing staging profile {}", tmp_path.display()))?;
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err).with_context(|| format!("committing profile {}", path.display()));
        }
        Ok(())
    }

    /// Saves to [`Self::default_path`].
    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::default_path()?;
        self.save_to(&path)?;
        Ok(path)
    }

    /// Translates the profile into deterministic `VICTORY_*` runtime environment variables.
    pub fn to_env_pairs(&self) -> Vec<(String, String)> {
        let mut envs = Vec::with_capacity(20);
        if let Some(game_dir) = self.paths.game_dir() {
            envs.push((
                "VICTORY_GAME_DIR".to_owned(),
                game_dir.to_string_lossy().into_owned(),
            ));
        }
        envs.push((
            "VICTORY_CACHE_DIR".to_owned(),
            self.paths.cache_dir.to_string_lossy().into_owned(),
        ));
        envs.push((
            "VICTORY_DATA_DIR".to_owned(),
            self.paths.data_dir.to_string_lossy().into_owned(),
        ));
        envs.push((
            "VICTORY_STREAMLINE_DIR".to_owned(),
            self.paths.sdk_dir.to_string_lossy().into_owned(),
        ));
        envs.push((
            "VICTORY_MENU_CONSOLE".to_owned(),
            self.console.as_env_str().to_owned(),
        ));

        envs.push((
            "VICTORY_SHADER_OPT".to_owned(),
            self.ray_tracing.shader_opt_mask.to_string(),
        ));
        envs.push((
            "VICTORY_RAW_WRITEBACK".to_owned(),
            if self.ray_tracing.gpu_only_bvh { "0" } else { "1" }.to_owned(),
        ));

        let (dlss_on, rr_mode, dlss_mode) = match self.nvidia.upscaler {
            UpscalerPreference::RayReconstructionAuto => {
                ("1", "auto", self.nvidia.dlss_mode.as_env_str())
            }
            UpscalerPreference::ForceRayReconstruction => {
                ("1", "force", self.nvidia.dlss_mode.as_env_str())
            }
            UpscalerPreference::ForceDlssTransformer => {
                ("1", "0", self.nvidia.dlss_mode.as_env_str())
            }
            UpscalerPreference::Dlaa => ("1", "0", DlssQualityMode::Dlaa.as_env_str()),
            UpscalerPreference::NativeOff => ("0", "0", self.nvidia.dlss_mode.as_env_str()),
        };
        envs.push(("VICTORY_DLSS".to_owned(), dlss_on.to_owned()));
        envs.push(("VICTORY_DLSS_RR".to_owned(), rr_mode.to_owned()));
        envs.push(("VICTORY_DLSS_MODE".to_owned(), dlss_mode.to_owned()));
        envs.push((
            "VICTORY_DLSS_PRESET".to_owned(),
            self.nvidia.dlss_preset.as_env_str().to_owned(),
        ));
        envs.push((
            "VICTORY_FRAMEGEN".to_owned(),
            if self.nvidia.frame_gen_2x { "1" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_FRAMEGEN_X".to_owned(),
            if self.nvidia.frame_gen_2x { "2" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_REFLEX".to_owned(),
            self.nvidia.reflex_mode.as_env_str().to_owned(),
        ));
        if let Some(sharpness) = self.nvidia.nis_sharpness {
            envs.push(("VICTORY_NIS_SHARPNESS".to_owned(), format!("{sharpness:.3}")));
        }
        if let Some(dvc) = self.nvidia.deep_dvc {
            envs.push(("VICTORY_DEEP_DVC".to_owned(), format!("{dvc:.3}")));
        }
        envs.push((
            "VICTORY_NRD_FALLBACK".to_owned(),
            if self.nvidia.nrd_fallback { "1" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_HDR".to_owned(),
            if self.nvidia.hdr_scrgb { "1" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_WINDOW_UPLOAD".to_owned(),
            if self.nvidia.rebar_upload_heaps { "1" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_MNK".to_owned(),
            if self.input.mnk_enabled { "1" } else { "0" }.to_owned(),
        ));
        envs.push((
            "VICTORY_MNK_BINDINGS".to_owned(),
            self.input.bindings_file.to_string_lossy().into_owned(),
        ));
        envs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_valid_profile_and_translates_envs() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("GameDump");
        std::fs::create_dir_all(&game_dir).unwrap();
        let user_root = tmp.path().join("UserVictory");
        let profile_path = user_root.join("profile.toml");

        let mut profile = VictoryProfile::with_base_dir(&user_root);
        profile.paths.game_exe = game_dir.join("game_scarlett_master.exe");
        profile.nvidia.nis_sharpness = Some(0.25);
        profile.save_to(&profile_path).unwrap();

        let loaded = VictoryProfile::load_from(&profile_path).unwrap();
        assert_eq!(loaded, profile);

        let envs = loaded.to_env_pairs();
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_MENU_CONSOLE" && v == "series-x"));
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_DLSS" && v == "1"));
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_DLSS_RR" && v == "auto"));
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_DLSS_MODE" && v == "quality"));
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_DLSS_PRESET" && v == "k"));
        assert!(envs.iter().any(|(k, v)| k == "VICTORY_FRAMEGEN" && v == "1"));
    }

    #[test]
    fn refuses_saving_or_pointing_writable_paths_inside_game_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("GameDump");
        std::fs::create_dir_all(&game_dir).unwrap();
        let user_root = tmp.path().join("UserVictory");

        let mut profile = VictoryProfile::with_base_dir(&user_root);
        profile.paths.game_exe = game_dir.join("game_scarlett_master.exe");

        // Trying to save profile.toml inside game_dir must fail before writing a single byte.
        let forbidden_profile = game_dir.join("profile.toml");
        assert!(profile.save_to(&forbidden_profile).is_err());
        assert!(!forbidden_profile.exists());

        // Trying to place data_dir (Saves) inside game_dir must fail validation.
        profile.paths.data_dir = game_dir.join("Saves");
        assert!(profile.save_to(&user_root.join("profile.toml")).is_err());
    }
}
