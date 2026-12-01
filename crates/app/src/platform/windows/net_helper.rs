use std::path::PathBuf;

use sebwatch_core::windows::net;

/// Always `None` on Windows: the per-machine MSI installs the `SebWatchHelper` service
/// unconditionally and the portable zip has no helper, so there is no in-app Enable button.
pub fn bundled() -> Option<PathBuf> {
    None
}

/// The version of the Windows ETW helper answering on its named pipe, if running.
pub fn version() -> Option<String> {
    net::read(net::PIPE).ok().map(|c| c.version)
}

pub fn install() -> Result<bool, String> {
    Err("Helper missing".into())
}
