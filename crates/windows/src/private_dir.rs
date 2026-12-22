//! Folders that hold what an elevated installer is about to run or copy.
//!
//! `%TEMP%` is the user's: any program of theirs can change what is in it, and
//! put another folder in the place of one there, between the moment the
//! installer writes a file and the one it uses it. So an elevated installer
//! unpacks into a folder of its own in `%ProgramData%\outto`, which only
//! Administrators and SYSTEM can write to ([`crate::package_log`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;

use crate::elevation::is_elevated;
use crate::package_log::{Scope, create_secured, secure_dir};

/// Create a new folder whose name starts with `prefix`, which no process that
/// is not elevated can change if this one is.
pub fn create(prefix: &str) -> io::Result<PathBuf> {
    if !is_elevated() {
        return create_in(&std::env::temp_dir(), prefix, |dir| {
            std::fs::create_dir(dir)
        });
    }
    let base = Scope::Machine
        .dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no ProgramData folder"))?;
    secure_dir(&base)?;
    // With an ACL of its own from the start, rather than the one it inherits.
    create_in(&base, prefix, create_secured)
}

fn create_in(
    base: &Path,
    prefix: &str,
    create: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{prefix}{}-{n}", std::process::id()));
        match create(&dir) {
            Ok(()) => return Ok(dir),
            // An earlier process with this id left it.
            Err(e) if e.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_folder_is_new() {
        let (a, b) = (create("test-").unwrap(), create("test-").unwrap());
        assert_ne!(a, b);
        for dir in [a, b] {
            std::fs::write(dir.join("file"), "x").unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
