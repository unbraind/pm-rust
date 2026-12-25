//! Symbolic link fixtures that run on every supported platform.

use std::io;
use std::path::Path;

/// Creates a symbolic link. Returns `false` only when a local Windows user lacks the privilege.
pub(crate) fn symlink(target: impl AsRef<Path>, link: &Path, directory: bool) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let _ = directory;
        std::os::unix::fs::symlink(target, link).map(|()| true)
    }
    #[cfg(windows)]
    {
        // Windows resolves a relative target only with its own separator.
        let target = target.as_ref().to_string_lossy().replace('/', "\\");
        crate::windows_fs::symlink_created(if directory {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        })
    }
}
