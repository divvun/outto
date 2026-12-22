//! What every elevated program of outto's does before anything else.
//!
//! It was started from a folder the user can write to, with an environment the
//! user can change, `HKCU\Environment`, without either asking for elevation.
//! Neither may decide what code it, or a program it starts, loads.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use outto_core::system_program::{system_program, windows_dir};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumValueW,
    RegOpenKeyExW,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesCommon,
    FOLDERID_ProgramFilesCommonX86, FOLDERID_ProgramFilesX86, FOLDERID_Public,
};

use crate::paths::known_folder;

/// The environment of every program on the machine, which only an
/// administrator can change.
const MACHINE_ENVIRONMENT: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// What a program may still learn from the user's environment: who and where
/// the user is, and what kind of process it is in. Not in the list, for
/// example, is `COR_PROFILER`, a DLL that PowerShell would load.
const FROM_THE_USER: &[&str] = &[
    "APPDATA",
    "CLIENTNAME",
    "COMPUTERNAME",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOMESHARE",
    "LOCALAPPDATA",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_ARCHITEW6432",
    "PROCESSOR_IDENTIFIER",
    "PROCESSOR_LEVEL",
    "PROCESSOR_REVISION",
    "SESSIONNAME",
    "TEMP",
    "TMP",
    "USERDNSDOMAIN",
    "USERDOMAIN",
    "USERDOMAIN_ROAMINGPROFILE",
    "USERNAME",
    "USERPROFILE",
];

/// Load DLLs from System32 only from here on, and, if this process is
/// elevated, take the rest of the environment from Windows instead of the
/// user. The DLLs loaded before `main` are up to `/DEPENDENTLOADFLAG`, which
/// the programs' build scripts set.
///
/// # Safety
///
/// Nothing else may be reading or changing the environment: call this first
/// in `main`, before there is another thread.
pub unsafe fn harden() {
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if !crate::elevation::is_elevated() {
        return;
    }
    let Some(folders) = windows_folders() else {
        return;
    };
    for (name, _) in std::env::vars_os() {
        if !is_from_the_user(&name) {
            unsafe { std::env::remove_var(&name) };
        }
    }
    for (name, value) in &folders {
        unsafe { std::env::set_var(name, value) };
    }
    // After the folders, which these are written with, as `%SystemRoot%`.
    for (name, value) in machine_environment() {
        if !is_from_the_user(&name) && !folders.keys().any(|f| name.eq_ignore_ascii_case(f)) {
            unsafe { std::env::set_var(name, value) };
        }
    }
}

fn is_from_the_user(name: &OsStr) -> bool {
    // `=C:` and the like are the current folder on each drive.
    name.is_empty()
        || name.as_encoded_bytes().starts_with(b"=")
        || FROM_THE_USER.iter().any(|v| name.eq_ignore_ascii_case(v))
}

/// The variables that name Windows' own folders, as Windows itself has them.
fn windows_folders() -> Option<BTreeMap<&'static str, PathBuf>> {
    let windows = windows_dir().ok()?;
    let drive = windows.components().next()?.as_os_str().into();
    let mut folders = BTreeMap::from([
        ("ComSpec", system_program("cmd.exe").ok()?),
        ("SystemDrive", drive),
        ("SystemRoot", windows.clone()),
        ("windir", windows),
    ]);
    // Of this process: outto is an x64 program, on Arm64 Windows as well.
    for (names, id) in [
        (
            &["ProgramData", "ALLUSERSPROFILE"][..],
            FOLDERID_ProgramData,
        ),
        (&["PUBLIC"], FOLDERID_Public),
        (&["ProgramFiles", "ProgramW6432"], FOLDERID_ProgramFiles),
        (&["ProgramFiles(x86)"], FOLDERID_ProgramFilesX86),
        (
            &["CommonProgramFiles", "CommonProgramW6432"],
            FOLDERID_ProgramFilesCommon,
        ),
        (&["CommonProgramFiles(x86)"], FOLDERID_ProgramFilesCommonX86),
    ] {
        let folder = PathBuf::from(known_folder(&id)?);
        folders.extend(names.iter().map(|name| (*name, folder.clone())));
    }
    Some(folders)
}

/// The variables of [`MACHINE_ENVIRONMENT`], `%...%` in them expanded with
/// this process's.
fn machine_environment() -> Vec<(OsString, OsString)> {
    let key_name = wide(OsStr::new(MACHINE_ENVIRONMENT));
    let mut key: HKEY = std::ptr::null_mut();
    let opened =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, key_name.as_ptr(), 0, KEY_READ, &mut key) };
    if opened != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut variables = Vec::new();
    for index in 0.. {
        // The most a value's name and an environment variable can have.
        let (mut name, mut data) = (vec![0u16; 16384], vec![0u16; 32768]);
        let (mut name_len, mut data_len) = (name.len() as u32, 2 * data.len() as u32);
        let mut kind = 0;
        let result = unsafe {
            RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut data_len,
            )
        };
        if result != ERROR_SUCCESS {
            break;
        }
        name.truncate(name_len as usize);
        data.truncate(data_len as usize / 2);
        data.truncate(data.iter().position(|c| *c == 0).unwrap_or(data.len()));
        let value = match kind {
            REG_SZ => OsString::from_wide(&data),
            REG_EXPAND_SZ => expand(&OsString::from_wide(&data)),
            _ => continue,
        };
        variables.push((OsString::from_wide(&name), value));
    }
    unsafe { RegCloseKey(key) };
    variables
}

fn expand(value: &OsStr) -> OsString {
    let value = wide(value);
    let mut buf = vec![0u16; 32768];
    let len = unsafe {
        ExpandEnvironmentStringsW(value.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) as usize
    };
    // With the terminating null.
    if len == 0 || len > buf.len() {
        return OsString::from_wide(&value[..value.len() - 1]);
    }
    OsString::from_wide(&buf[..len - 1])
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_are_those_of_an_unchanged_environment() {
        let folders = windows_folders().unwrap();
        for name in [
            "SystemRoot",
            "windir",
            "SystemDrive",
            "ComSpec",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ] {
            let in_environment = std::env::var_os(name).unwrap();
            let folder = folders[name].as_os_str();
            assert!(
                folder.eq_ignore_ascii_case(&in_environment),
                "{name}: {folder:?}, not {in_environment:?}"
            );
        }
    }

    #[test]
    fn the_machines_path_has_windows_programs() {
        let variables = machine_environment();
        let get = |name: &str| {
            let found = variables.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
            found.unwrap_or_else(|| panic!("no {name}")).1.clone()
        };
        let system32 = system_program("").unwrap();
        let path = get("Path");
        assert!(
            std::env::split_paths(&path).any(|dir| {
                dir.as_os_str()
                    .to_string_lossy()
                    .trim_end_matches('\\')
                    .eq_ignore_ascii_case(system32.to_string_lossy().trim_end_matches('\\'))
            }),
            "{path:?}"
        );
        assert!(!path.to_string_lossy().contains('%'), "{path:?}");
        assert!(!get("PSModulePath").is_empty());
    }

    #[test]
    fn only_what_names_the_user_is_taken_from_the_user() {
        for name in [
            "USERPROFILE",
            "LocalAppData",
            "=C:",
            "PROCESSOR_ARCHITECTURE",
        ] {
            assert!(is_from_the_user(OsStr::new(name)), "{name}");
        }
        for name in [
            "Path",
            "PSModulePath",
            "COR_PROFILER",
            "COR_ENABLE_PROFILING",
            "SystemRoot",
            "ComSpec",
            "__COMPAT_LAYER",
        ] {
            assert!(!is_from_the_user(OsStr::new(name)), "{name}");
        }
    }
}
