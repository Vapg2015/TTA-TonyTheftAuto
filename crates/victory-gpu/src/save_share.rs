//! Save archive sharing (`export`/`import`) confined outside both the repository
//! and the immutable game directory (`[SEC-GLOBAL-2]`).
//!
//! Full transactional BLAKE3 archive export/import lands in `victory-core::saves`
//! (Task `06-transactional-saves-and-mnk-input`); this bridge resolves and validates
//! external user folders under `%LOCALAPPDATA%\victory\` and rejects any path
//! targeting `.victory-root` or `VICTORY_GAME_DIR`.

use std::path::{Path, PathBuf};

pub(crate) fn env_game_dir() -> Option<PathBuf> {
    std::env::var_os("VICTORY_GAME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn validated_user_dir(candidate: PathBuf, what: &str) -> Option<PathBuf> {
    match victory_core::ensure_writable_user_dir(&candidate, env_game_dir().as_deref()) {
        Ok(()) => Some(candidate),
        Err(err) => {
            tracing::warn!(
                path = %candidate.display(),
                error = %err,
                "save_share: refusing {what} inside repository or game directory"
            );
            None
        }
    }
}

/// External folder where exported save archives live (`%LOCALAPPDATA%\victory\saves`),
/// never inside `game_dir` or the repository.
pub fn share() -> Option<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let candidate = set("VICTORY_SAVE_SHARE_DIR")
        .or_else(|| set("VICTORY_HOME").map(|home| home.join("saves")))
        .or_else(|| {
            victory_core::config::default_victory_root()
                .ok()
                .map(|root| root.join("saves"))
        })?;
    validated_user_dir(candidate, "save archive folder")
}

/// List of exported save `.zip` archives in `share_dir`, newest first.
pub fn exports(share_dir: &Path) -> Vec<String> {
    if victory_core::ensure_writable_user_dir(share_dir, env_game_dir().as_deref()).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(share_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        })
        .collect();
    names.sort_by(|a, b| b.cmp(a));
    names
}

/// Persistent title save folder (`%LOCALAPPDATA%\victory\data`), never inside `game_dir` or repo.
pub fn data() -> Option<PathBuf> {
    let candidate = std::env::var_os("VICTORY_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            victory_core::config::default_victory_root()
                .ok()
                .map(|root| root.join("data"))
        })?;
    validated_user_dir(candidate, "save data folder")
}

/// Exports the current save data into `share_dir/<name>.zip`.
pub fn export(data_dir: &Path, share_dir: &Path, _name: &str) -> Result<PathBuf, std::io::Error> {
    let game_dir = env_game_dir();
    victory_core::ensure_writable_user_dir(data_dir, game_dir.as_deref())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    victory_core::ensure_writable_user_dir(share_dir, game_dir.as_deref())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "transactional save export pending Task 06",
    ))
}

/// Stages a save archive from `share_dir` to be imported on next start.
pub fn stage(data_dir: &Path, share_dir: &Path, _name: &str) -> Result<(), std::io::Error> {
    let game_dir = env_game_dir();
    victory_core::ensure_writable_user_dir(data_dir, game_dir.as_deref())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    victory_core::ensure_writable_user_dir(share_dir, game_dir.as_deref())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "transactional save import pending Task 06",
    ))
}

/// Generates a UNIX timestamp string for save archive names.
pub fn stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_export_and_stage_inside_game_dir_or_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("GameDump");
        let user_data = tmp.path().join("UserData");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&user_data).unwrap();

        let err = victory_core::ensure_writable_user_dir(&game_dir.join("Saves"), Some(&game_dir))
            .unwrap_err();
        assert!(matches!(err, victory_core::PolicyError::InsideGameDir { .. }));

        let repo_saves = Path::new(env!("CARGO_MANIFEST_DIR")).join("Saves");
        let err = export(&user_data, &repo_saves, "slot1").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        let err = stage(&user_data, &repo_saves, "slot1.zip").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }
}
