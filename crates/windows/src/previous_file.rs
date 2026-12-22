//! A file an install writes over that is not one of its `[[files]]`, such as
//! a shortcut or a font, kept to put back if the install fails.
//!
//! It is kept in memory. A backup next to a shortcut would show in the Start
//! menu, and one in the Fonts folder would look like a font.

use std::path::Path;

use outto_core::callbacks::InstallerCallbacks;
use outto_core::error::{InstallerError, InstallerResult};

/// The contents of a file, as they were.
#[derive(Clone, PartialEq, Eq)]
pub struct PreviousFile(Vec<u8>);

impl PreviousFile {
    /// What is at `path`; `None` if there is no file.
    pub fn read(path: &Path) -> InstallerResult<Option<Self>> {
        match std::fs::read(path) {
            Ok(contents) => Ok(Some(Self(contents))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failed(path, e)),
        }
    }
}

/// Make the file at `path` what [`PreviousFile::read`] said it was, or remove
/// it if there was none. One in use is moved out of the way.
pub fn restore(
    path: &Path,
    previous: Option<&PreviousFile>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    if let Some(PreviousFile(contents)) = previous {
        // Over what is there, so that the file keeps its permissions.
        if std::fs::write(path, contents).is_ok() {
            return Ok(());
        }
    }
    crate::discard::discard_file_logged(path, callbacks).map_err(|e| failed(path, e))?;
    match previous {
        Some(PreviousFile(contents)) => std::fs::write(path, contents).map_err(|e| failed(path, e)),
        None => Ok(()),
    }
}

fn failed(path: &Path, source: std::io::Error) -> InstallerError {
    InstallerError::FileOp {
        path: path.to_path_buf(),
        source,
    }
}

impl std::fmt::Debug for PreviousFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}
