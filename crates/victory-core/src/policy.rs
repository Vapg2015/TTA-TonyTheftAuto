//! Rule #1, enforced at runtime: game-derived data never lands in the repo.
//!
//! Everything VIctory produces from the user's files (converted assets,
//! prepared images, shader caches, crash dumps) is as much "from the game"
//! as the files themselves. Every tool that writes such output must call
//! [`ensure_outside_repo`] on the destination first. The static half of the
//! rule is `cargo xtask policy`, which checks what git tracks.

use std::path::{Component, Path, PathBuf};

/// Marker file at the root of the source tree.
pub const ROOT_MARKER: &str = ".victory-root";

/// The source tree this binary was compiled from.
fn compiled_workspace_root() -> PathBuf {
    // crates/victory-core -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the VIctory source tree \
         ({root}). Keep game files, caches and outputs outside the repository \
         (see docs/asset-policy.md)"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error(
        "refusing to write {path}: it is inside the immutable game directory ({game_dir}). \
         Keep caches, saves, profiles and SDK files outside the game dump"
    )]
    InsideGameDir { path: PathBuf, game_dir: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Returns `Ok` only if `path` is outside every VIctory source tree.
///
/// `path` does not have to exist yet. Two checks are made:
/// 1. it is not below the source tree this binary was built from;
/// 2. none of its ancestors contains the [`ROOT_MARKER`] file (catches
///    other clones/copies of the repository).
pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    if let Ok(root) = std::fs::canonicalize(compiled_workspace_root())
        && root.join(ROOT_MARKER).is_file()
        && resolved.starts_with(&root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }

    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Returns `Ok` only if `path` does not resolve to `game_dir` or any path beneath it.
///
/// If `game_dir` points at an existing file (such as `game_scarlett_master.exe`), its parent
/// directory is treated as the protected game root.
pub fn ensure_outside_game_dir(path: &Path, game_dir: &Path) -> Result<(), PolicyError> {
    let resolved_path = resolve(path)?;
    let resolved_game = resolve(game_dir)?;
    let effective_game_dir = if resolved_game.is_file() {
        resolved_game.parent().unwrap_or(&resolved_game)
    } else {
        resolved_game.as_path()
    };

    if path_starts_with(&resolved_path, effective_game_dir) {
        return Err(PolicyError::InsideGameDir {
            path: path.to_path_buf(),
            game_dir: effective_game_dir.to_path_buf(),
        });
    }
    Ok(())
}

/// Validates that a writable destination (`cache_dir`, `data_dir`, `sdk_dir`, `profile.toml`,
/// `bindings.ini`, save archives, or logs) lies outside both the repository and `game_dir`.
pub fn ensure_writable_user_dir(path: &Path, game_dir: Option<&Path>) -> Result<(), PolicyError> {
    ensure_outside_repo(path)?;
    if let Some(gd) = game_dir
        && !gd.as_os_str().is_empty()
    {
        ensure_outside_game_dir(path, gd)?;
    }
    Ok(())
}

/// Returns true if `resolved_child` is equal to or nested inside `resolved_base`,
/// using case-insensitive component comparison on Windows.
pub(crate) fn path_starts_with(resolved_child: &Path, resolved_base: &Path) -> bool {
    if !cfg!(windows) {
        return resolved_child.starts_with(resolved_base);
    }
    let child_key = canonical_compare_components(resolved_child);
    let base_key = canonical_compare_components(resolved_base);
    !base_key.is_empty()
        && child_key.len() >= base_key.len()
        && child_key[..base_key.len()] == base_key[..]
}

fn canonical_compare_components(path: &Path) -> Vec<String> {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Path::new(stripped)
        .components()
        .filter_map(|c| match c {
            Component::CurDir => None,
            other => Some(other.as_os_str().to_string_lossy().to_lowercase()),
        })
        .collect()
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the
/// rest, so that paths which do not exist yet can still be compared.
pub(crate) fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };

    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => {
                let mut out = canon;
                for component in rest.iter().rev() {
                    out.push(component);
                }
                return Ok(normalize(&out));
            }
            Err(source) => match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_os_string());
                    existing = parent;
                }
                _ => {
                    return Err(PolicyError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            },
        }
    }
}

/// Removes `.` and resolves `..` lexically (only used on the non-existing tail).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_inside_this_repo() {
        let inside = compiled_workspace_root().join("cache").join("textures");
        assert!(matches!(
            ensure_outside_repo(&inside),
            Err(PolicyError::InsideRepo { .. })
        ));
        let sneaky = std::env::temp_dir().join("..").join("x"); // sanity: no panic
        let _ = ensure_outside_repo(&sneaky);
    }

    #[test]
    fn rejects_dotdot_escapes_back_into_repo() {
        let root = compiled_workspace_root();
        let path = root
            .join("crates")
            .join("..")
            .join("not-yet-created")
            .join("out");
        assert!(ensure_outside_repo(&path).is_err());
    }

    #[test]
    fn rejects_other_clones_via_marker() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(ROOT_MARKER), "").unwrap();
        assert!(ensure_outside_repo(&tmp.path().join("cache")).is_err());
    }

    #[test]
    fn accepts_unrelated_directories() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_outside_repo(&tmp.path().join("does").join("not").join("exist")).unwrap();
    }

    #[test]
    fn rejects_paths_inside_game_dir_and_dotdot_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("GameDump");
        let user_dir = tmp.path().join("UserVictory");
        std::fs::create_dir_all(&game_dir).unwrap();

        assert!(matches!(
            ensure_outside_game_dir(&game_dir, &game_dir),
            Err(PolicyError::InsideGameDir { .. })
        ));
        assert!(matches!(
            ensure_outside_game_dir(&game_dir.join("Saves").join("slot1.zip"), &game_dir),
            Err(PolicyError::InsideGameDir { .. })
        ));
        let traversal = user_dir.join("..").join("GameDump").join("profile.toml");
        assert!(matches!(
            ensure_outside_game_dir(&traversal, &game_dir),
            Err(PolicyError::InsideGameDir { .. })
        ));
        if cfg!(windows) {
            let upper = tmp.path().join("GAMEDUMP").join("cache");
            assert!(matches!(
                ensure_outside_game_dir(&upper, &game_dir),
                Err(PolicyError::InsideGameDir { .. })
            ));
        }
        ensure_writable_user_dir(&user_dir.join("profile.toml"), Some(&game_dir)).unwrap();
    }
}
