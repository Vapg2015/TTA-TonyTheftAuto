//! Phase 0 baseline verification tests for the root `/tests` suite:
//! - asset-policy compliance on the trimmed diagnostic timing log;
//! - runtime asset-policy enforcement (`ensure_outside_repo`);
//! - target console profile configuration (`SeriesX` / `SeriesS`).

use victory_core::ensure_outside_repo;
use victory_hle::console::Console;
use victory_tests::workspace_root;

/// Matches `MAX_FILE_SIZE` in `xtask/src/policy.rs`.
const MAX_POLICY_FILE_SIZE: usize = 512 * 1024;

#[test]
fn timing_log_stays_under_asset_policy_limit_and_keeps_key_metrics() {
    let path = workspace_root().join("diagnostics/timing-run-2026-11-25.txt");
    let bytes = std::fs::read(&path).expect("timing-run-2026-11-25.txt must exist");
    assert!(
        bytes.len() <= MAX_POLICY_FILE_SIZE,
        "diagnostics/timing-run-2026-11-25.txt is {} bytes, exceeding the {MAX_POLICY_FILE_SIZE}-byte asset-policy limit",
        bytes.len()
    );
    assert!(
        !bytes.contains(&0),
        "diagnostic timing log must remain plain text with no NUL bytes"
    );

    let text = String::from_utf8(bytes).expect("diagnostic timing log must be valid UTF-8");
    for required in [
        "the card's time by command (timing run)",
        "framelog: usual frame",
        "copies per frame:",
        "host copies in the card's memory:",
        "host wave lanes min=32 max=32",
    ] {
        assert!(
            text.contains(required),
            "trimmed timing log must preserve diagnostic marker: {required}"
        );
    }
}

#[test]
fn asset_policy_rejects_repo_subfolders_and_accepts_external_temp_dir() {
    let root = workspace_root();
    for inside in [
        root.join("plans"),
        root.join("tests"),
        root.join("diagnostics"),
        root.join("cache"),
    ] {
        assert!(
            ensure_outside_repo(&inside).is_err(),
            "path inside repository must be rejected: {}",
            inside.display()
        );
    }

    let outside = tempfile::tempdir().expect("create external temp directory");
    ensure_outside_repo(&outside.path().join("game-cache"))
        .expect("path outside repository must be accepted");
}

#[test]
fn console_profile_exposes_series_x_defaults_and_switching() {
    let prev = victory_hle::console::current();
    victory_hle::console::set(Console::SeriesX);
    assert_eq!(victory_hle::console::current(), Console::SeriesX);
    assert_eq!(Console::SeriesX.name(), "Xbox Series X");

    victory_hle::console::set(Console::SeriesS);
    assert_eq!(victory_hle::console::current(), Console::SeriesS);
    assert_eq!(Console::SeriesS.name(), "Xbox Series S");

    victory_hle::console::set(prev);
}
