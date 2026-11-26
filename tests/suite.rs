//! Root integration test suite (`/tests`) for workspace-wide invariants and
//! new porting features.

use std::path::{Path, PathBuf};

/// Returns the root directory of the VIctory workspace.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests crate lives directly under workspace root")
        .to_path_buf()
}
