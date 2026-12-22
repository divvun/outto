//! Windows-specific environment/shell-folder variables for the `VariableResolver`.
//!
//! Adds `#{pf}`, `#{pf32}`, `#{win}`, `#{sys}`, `#{userappdata}`, `#{localappdata}`,
//! `#{commonappdata}`, `#{tmp}`, the current user's `#{startmenu}`,
//! `#{desktop}` and `#{startup}`, and all users' `#{commonstartmenu}`,
//! `#{commondesktop}` and `#{commonstartup}`.

use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_CommonStartup, FOLDERID_Desktop, FOLDERID_LocalAppData,
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_RoamingAppData, FOLDERID_Startup, KF_FLAG_DONT_VERIFY,
    SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use outto_core::config::VariableResolver;
use outto_core::system_program::windows_dir;

/// The shell folders shortcuts go in, as Windows reports them, so that a
/// redirected or moved folder (a desktop in OneDrive) is where it really is.
/// The current user's are those of the account the installer runs as: for
/// an install elevated with another administrator's credentials, that
/// administrator's, as with Inno Setup's `{user...}` folders.
pub(crate) const SHELL_FOLDERS: [(&str, GUID); 6] = [
    ("startmenu", FOLDERID_Programs),
    ("desktop", FOLDERID_Desktop),
    ("startup", FOLDERID_Startup),
    ("commonstartmenu", FOLDERID_CommonPrograms),
    ("commondesktop", FOLDERID_PublicDesktop),
    ("commonstartup", FOLDERID_CommonStartup),
];

/// The other folders, asked of Windows too: `%ProgramFiles%` and the rest are
/// in the environment, which the user can change without being asked anything,
/// and what an elevated installer copies and runs there must not depend on it.
const FOLDERS: [(&str, GUID); 5] = [
    ("pf", FOLDERID_ProgramFiles),
    ("pf32", FOLDERID_ProgramFilesX86),
    ("userappdata", FOLDERID_RoamingAppData),
    ("localappdata", FOLDERID_LocalAppData),
    ("commonappdata", FOLDERID_ProgramData),
];

/// Populate Windows shell-folder variables onto the given resolver.
///
/// Call this after `VariableResolver::new()` to get all the Windows-specific
/// variables that the existing `outto.toml` schema uses.
pub fn with_windows_env(mut resolver: VariableResolver) -> VariableResolver {
    if let Ok(windows) = windows_dir() {
        resolver.set_variable("win", windows.to_string_lossy());
        resolver.set_variable("sys", windows.join("System32").to_string_lossy());
    }
    // The user's own, and theirs to choose.
    if let Ok(temp) = std::env::var("TEMP") {
        resolver.set_variable("tmp", temp);
    }

    for (name, id) in SHELL_FOLDERS.iter().chain(&FOLDERS) {
        if let Some(path) = known_folder(id) {
            resolver.set_variable(*name, path);
        }
    }

    resolver
}

/// `SHGetKnownFolderPath` for the process token's user, without requiring
/// the folder to exist (the shortcut action creates it).
pub(crate) fn known_folder(id: &GUID) -> Option<String> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;

    let mut path: windows_sys::core::PWSTR = std::ptr::null_mut();
    unsafe {
        let hr = SHGetKnownFolderPath(
            id,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            &mut path,
        );
        let result = (hr >= 0 && !path.is_null()).then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
        });
        // The buffer is the caller's to free whether or not the call succeeded.
        CoTaskMemFree(path as *const std::ffi::c_void);
        result.filter(|p| !p.is_empty())
    }
}
