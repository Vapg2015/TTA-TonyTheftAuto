//! Integration tests for Task `01-fix-phase-a-and-immutable-profile`:
//! - `[SEC-GLOBAL-2]` immutable game directory enforcement (`ensure_outside_game_dir`,
//!   `ensure_writable_user_dir`, `Config` subdirectories);
//! - `VictoryProfile` TOML persistence, schema/bounds validation, and `VICTORY_*` env translation;
//! - Phase A `victory-gpu` Streamline / overlay foundation public surface.

use std::sync::atomic::Ordering;

use victory_core::{
    Config, ConsoleModel, DlssPreset, DlssQualityMode, PROFILE_SCHEMA_VERSION, PolicyError,
    ReflexMode, UpscalerPreference, VictoryProfile, ensure_outside_game_dir,
    ensure_writable_user_dir,
};
use victory_tests::workspace_root;

#[test]
fn ensure_outside_game_dir_blocks_direct_nested_traversal_and_case_variants() {
    let tmp = tempfile::tempdir().expect("create temp root");
    let game_dir = tmp.path().join("ScarlettDump");
    let user_dir = tmp.path().join("VictoryUser");
    std::fs::create_dir_all(&game_dir).expect("create synthetic game_dir");
    let fake_exe = game_dir.join("placeholder.exe");
    std::fs::write(&fake_exe, b"synthetic").expect("write synthetic marker");

    for forbidden in [
        game_dir.clone(),
        game_dir.join("Saves").join("save1.zip"),
        game_dir.join("profile.toml"),
        game_dir.join("bindings.ini"),
        user_dir.join("..").join("ScarlettDump").join("cache"),
    ] {
        let err = ensure_outside_game_dir(&forbidden, &game_dir).unwrap_err();
        assert!(
            matches!(err, PolicyError::InsideGameDir { .. }),
            "expected InsideGameDir for {}, got {err:?}",
            forbidden.display()
        );
    }

    // Passing an existing file inside game_dir protects its parent directory as well.
    let err = ensure_outside_game_dir(&game_dir.join("Saves"), &fake_exe).unwrap_err();
    assert!(matches!(err, PolicyError::InsideGameDir { .. }));

    if cfg!(windows) {
        let upper_case = tmp.path().join("SCARLETTDUMP").join("sdk");
        let err = ensure_outside_game_dir(&upper_case, &game_dir).unwrap_err();
        assert!(matches!(err, PolicyError::InsideGameDir { .. }));
    }

    // Repo paths are always rejected by ensure_writable_user_dir.
    let repo_target = workspace_root().join("victory-settings.txt");
    let err = ensure_writable_user_dir(&repo_target, Some(&game_dir)).unwrap_err();
    assert!(matches!(err, PolicyError::InsideRepo { .. }));

    // Valid external user path succeeds.
    ensure_writable_user_dir(&user_dir.join("profile.toml"), Some(&game_dir))
        .expect("external user directory must be permitted");
}

#[test]
fn victory_profile_defaults_round_trip_and_env_translation() {
    let tmp = tempfile::tempdir().expect("create temp root");
    let game_dir = tmp.path().join("ReadOnlyGame");
    let user_dir = tmp.path().join("LocalAppDataVictory");
    std::fs::create_dir_all(&game_dir).expect("create game_dir");

    let mut profile = VictoryProfile::with_base_dir(&user_dir);
    assert_eq!(profile.schema_version, PROFILE_SCHEMA_VERSION);
    assert_eq!(profile.console, ConsoleModel::SeriesX);
    assert_eq!(profile.nvidia.upscaler, UpscalerPreference::RayReconstructionAuto);
    assert_eq!(profile.nvidia.dlss_mode, DlssQualityMode::Quality);
    assert_eq!(profile.nvidia.dlss_preset, DlssPreset::PresetK);
    assert!(profile.nvidia.frame_gen_2x);
    assert_eq!(profile.nvidia.reflex_mode, ReflexMode::LowLatencyBoost);
    assert!(profile.ray_tracing.enabled);
    assert!(profile.ray_tracing.gpu_only_bvh);
    assert_eq!(profile.ray_tracing.shader_opt_mask, 127);

    profile.paths.game_exe = game_dir.join("game_scarlett_master.exe");
    profile.nvidia.nis_sharpness = Some(0.35);
    profile.nvidia.deep_dvc = Some(0.20);
    profile.input.mnk_enabled = true;

    let profile_path = user_dir.join("profile.toml");
    profile.save_to(&profile_path).expect("save valid profile");

    // Game directory must remain completely untouched (0 files created).
    assert_eq!(
        std::fs::read_dir(&game_dir).expect("read game_dir").count(),
        0,
        "saving profile must write zero files into game_dir"
    );

    let loaded = VictoryProfile::load_from(&profile_path).expect("load saved profile");
    assert_eq!(loaded, profile);

    let envs = loaded.to_env_pairs();
    let get_env = |key: &str| {
        envs.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get_env("VICTORY_GAME_DIR"), Some(game_dir.to_string_lossy().as_ref()));
    assert_eq!(get_env("VICTORY_MENU_CONSOLE"), Some("series-x"));
    assert_eq!(get_env("VICTORY_DLSS"), Some("1"));
    assert_eq!(get_env("VICTORY_DLSS_RR"), Some("auto"));
    assert_eq!(get_env("VICTORY_DLSS_MODE"), Some("quality"));
    assert_eq!(get_env("VICTORY_DLSS_PRESET"), Some("k"));
    assert_eq!(get_env("VICTORY_FRAMEGEN"), Some("1"));
    assert_eq!(get_env("VICTORY_FRAMEGEN_X"), Some("2"));
    assert_eq!(get_env("VICTORY_REFLEX"), Some("boost"));
    assert_eq!(get_env("VICTORY_NIS_SHARPNESS"), Some("0.350"));
    assert_eq!(get_env("VICTORY_DEEP_DVC"), Some("0.200"));
    assert_eq!(get_env("VICTORY_WINDOW_UPLOAD"), Some("1"));
    assert_eq!(get_env("VICTORY_SHADER_OPT"), Some("127"));
    assert_eq!(get_env("VICTORY_RAW_WRITEBACK"), Some("0"));
    assert_eq!(get_env("VICTORY_MNK"), Some("1"));
}

#[test]
fn victory_profile_rejects_malformed_inputs_and_forbidden_paths() {
    let tmp = tempfile::tempdir().expect("create temp root");
    let game_dir = tmp.path().join("ReadOnlyGame");
    let user_dir = tmp.path().join("LocalAppDataVictory");
    std::fs::create_dir_all(&game_dir).expect("create game_dir");

    let base = VictoryProfile::with_base_dir(&user_dir);

    // 1. Unsupported schema version.
    let mut bad_schema = base.clone();
    bad_schema.schema_version = 99;
    assert!(bad_schema.validate(None).is_err());

    // 2. Overlapping cache_dir and data_dir.
    let mut overlapping = base.clone();
    overlapping.paths.data_dir = overlapping.paths.cache_dir.join("nested-saves");
    assert!(overlapping.validate(None).is_err());

    // 3. Out-of-bounds scalar parameters.
    let mut bad_nis = base.clone();
    bad_nis.nvidia.nis_sharpness = Some(1.5);
    assert!(bad_nis.validate(None).is_err());

    let mut bad_sens = base.clone();
    bad_sens.input.mouse_sensitivity = 0.0;
    assert!(bad_sens.validate(None).is_err());

    // 4. Unknown TOML key rejected by deny_unknown_fields.
    assert!(VictoryProfile::from_toml_str("schema_version = 1\nunexpected_key = true\n").is_err());

    // 5. Attempting to write profile.toml or sdk_dir/bindings_file inside game_dir or repo.
    let mut with_game = base;
    with_game.paths.game_exe = game_dir.join("game_scarlett_master.exe");

    let game_profile = game_dir.join("profile.toml");
    assert!(with_game.save_to(&game_profile).is_err());
    assert!(!game_profile.exists());

    let repo_profile = workspace_root().join("profile.toml");
    assert!(with_game.save_to(&repo_profile).is_err());
    assert!(!repo_profile.exists());

    let mut game_bindings = with_game.clone();
    game_bindings.input.bindings_file = game_dir.join("bindings.ini");
    assert!(game_bindings.save_to(&user_dir.join("profile.toml")).is_err());

    // 6. Config::cache_subdir / data_subdir also reject game_dir writes.
    let cfg = Config {
        game_dir: Some(game_dir.clone()),
        cache_dir: game_dir.join("cache"),
        data_dir: game_dir.join("data"),
        test_titles: Vec::new(),
        source: None,
    };
    assert!(cfg.cache_subdir("dxil").is_err());
    assert!(cfg.data_subdir("saves").is_err());
}

#[cfg(windows)]
#[test]
fn phase_a_gpu_foundation_exports_and_ada_card_detection() {
    use victory_gpu::{
        MNK_BINDINGS_CHANGED, SETTINGS_MENU_OPEN, streamline_dlss_framegen_card,
        streamline_shown_per_frame,
    };

    assert!(streamline_dlss_framegen_card("NVIDIA GeForce RTX 4070"));
    assert!(streamline_dlss_framegen_card("NVIDIA GeForce RTX 4070 SUPER"));
    assert!(streamline_dlss_framegen_card("NVIDIA GeForce RTX 5080"));
    assert!(streamline_dlss_framegen_card("NVIDIA RTX 2000 Ada Generation"));
    assert!(!streamline_dlss_framegen_card("NVIDIA GeForce RTX 3080"));
    assert!(!streamline_dlss_framegen_card("NVIDIA Quadro RTX 4000"));

    assert!(!SETTINGS_MENU_OPEN.load(Ordering::Relaxed));
    let _ = MNK_BINDINGS_CHANGED.load(Ordering::Relaxed);
    assert!(streamline_shown_per_frame() >= 1);
}
