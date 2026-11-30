use std::path::PathBuf;

use crate::icons::Want;

/// None: every app gets the shipped icon until #115 takes each one's from its program.
pub fn find(_icon: &str, _want: Want) -> Option<PathBuf> {
    None
}
