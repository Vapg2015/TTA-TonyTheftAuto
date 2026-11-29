//! Save sharing (export/import) - stub implementation.
//! The full implementation is in the NVIDIA fork.

use std::path::PathBuf;

/// The folder where saves are shared (in the game directory).
pub fn share() -> Option<PathBuf> {
    None
}

/// List of exported save zips in the Saves folder.
pub fn exports(_share: &PathBuf) -> Vec<String> {
    Vec::new()
}

/// The save data folder.
pub fn data() -> Option<PathBuf> {
    None
}

/// Export the save to a zip file.
pub fn export(_data: &PathBuf, _share: &PathBuf, _name: &str) -> Result<PathBuf, std::io::Error> {
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "save sharing not implemented"))
}

/// Stage a save zip for import at next start.
pub fn stage(_data: &PathBuf, _share: &PathBuf, _name: &str) -> Result<(), std::io::Error> {
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "save sharing not implemented"))
}

/// Generate a timestamp for save names.
pub fn stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("{secs}")
}