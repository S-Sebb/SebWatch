//! Where SebWatch keeps its files on Windows. The folders in a user's profile are theirs alone
//! already, so keeping a file private needs nothing more.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// The user's roaming settings folder, `%APPDATA%`.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// The user's local folder, `%LOCALAPPDATA%`.
pub fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

pub fn private_dir(builder: &mut DirBuilder) -> &mut DirBuilder {
    builder
}

pub fn make_private(_dir: &Path) -> io::Result<()> {
    Ok(())
}

pub fn make_executable(_file: &File) -> io::Result<()> {
    Ok(())
}
