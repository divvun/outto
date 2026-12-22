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

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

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
    remove_abandoned(&base);
    // With an ACL of its own from the start, rather than the one it inherits.
    create_in(&base, prefix, create_secured)
}

/// Delete the folders in `base` of installers that were ended before they
/// could: unlike `%TEMP%`, nothing else ever tidies up there.
fn remove_abandoned(base: &Path) {
    for entry in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(owner);
        if pid.is_some_and(|pid| !is_running(pid)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The process that made the folder `name`, `<prefix><pid>-<n>`.
fn owner(name: &str) -> Option<u32> {
    let (rest, n) = name.rsplit_once('-')?;
    let (_, pid) = rest.rsplit_once('-')?;
    n.parse::<u32>().ok()?;
    pid.parse().ok()
}

fn is_running(pid: u32) -> bool {
    unsafe {
        let process = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if process.is_null() {
            // Anything else, access denied for one, means there is one.
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        // It stays open while anyone, such as whoever started it, holds it.
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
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
    fn only_folders_of_ended_installers_are_abandoned() {
        // Kept, or its id could be another's by the time it is looked for.
        let mut child = std::process::Command::new(
            outto_core::system_program::system_program("cmd.exe").unwrap(),
        )
        .args(["/d", "/c", "exit"])
        .spawn()
        .unwrap();
        child.wait().unwrap();
        let (ended, me) = (child.id(), std::process::id());
        let base = std::env::temp_dir().join(format!("outto_test_abandoned_{me}"));
        let names = [
            format!("setup-{ended}-0"),
            format!("sfx-{ended}-12"),
            format!("setup-{me}-0"),
            format!("no.divvun.outto-{ended}.log"),
            "other".to_string(),
        ];
        for name in &names {
            std::fs::create_dir_all(base.join(name).join("contents")).unwrap();
        }
        remove_abandoned(&base);
        assert_eq!(
            names.map(|name| base.join(name).exists()),
            [false, false, true, true, true]
        );
        std::fs::remove_dir_all(base).unwrap();
    }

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
