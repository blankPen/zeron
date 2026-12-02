//! Owner-only atomic file writes: the secrets and other files only the
//! owning user may read.
//!
//! A same-directory temp file + rename, so a reader never observes a
//! partial file, and the mode is 0600 from the moment the file exists.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::EngineError;

/// Write `bytes` to `path` owner-only (0600) via a same-directory temp file
/// + rename, so readers never observe a partial file.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temp: PathBuf = dir.join(format!(".{name}.tmp-{}-{}", std::process::id(), crate::new_id()));
    let result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result?;
    Ok(())
}
