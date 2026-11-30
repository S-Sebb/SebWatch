use std::path::PathBuf;

/// None: Windows' helper is #124's.
pub fn bundled() -> Option<PathBuf> {
    None
}

pub fn version() -> Option<String> {
    None
}

pub fn install() -> Result<bool, String> {
    Err("Helper missing".into())
}
