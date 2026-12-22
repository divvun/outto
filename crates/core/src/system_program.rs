//! Where Windows keeps its own programs, for an elevated installer to start
//! them from: by its name alone, `icacls` would be one next to the installer,
//! in the user's Downloads, before it is Windows' own.

use std::io;
use std::path::PathBuf;

use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

/// The path of `name` in System32.
pub fn system_program(name: &str) -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..len])).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_own_programs_are_there() {
        for name in [
            "cmd.exe",
            "icacls.exe",
            "ping.exe",
            r"WindowsPowerShell\v1.0\powershell.exe",
        ] {
            let path = system_program(name).unwrap();
            assert!(path.is_absolute() && path.is_file(), "{}", path.display());
        }
    }
}
