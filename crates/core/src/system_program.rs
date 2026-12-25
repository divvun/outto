//! Starting other programs from an elevated installer.
//!
//! By its name alone, a program is looked for next to the installer first, in
//! the user's Downloads, then in the current folder, which is often the same,
//! and at last on `%PATH%`, which the user can change too. Any program of the
//! user's could put an `icacls.exe` there and have it run elevated. So what
//! outto starts, it starts from Windows' own folders, as Windows gives them,
//! or by a full path, and in a folder where nobody else can put a DLL.

use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, ExitStatus, Stdio};

use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

/// Where Windows is, `C:\Windows`, whatever `%SystemRoot%` says.
pub fn windows_dir() -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&buf[..len]).into())
}

/// The path of `name` in System32.
pub fn system_program(name: &str) -> io::Result<PathBuf> {
    Ok(windows_dir()?.join("System32").join(name))
}

/// Folders of Windows' own programs that are on every machine's `%PATH%`.
const PROGRAM_DIRS: [&str; 4] = [
    "System32",
    r"System32\WindowsPowerShell\v1.0",
    r"System32\Wbem",
    "",
];

/// The program a manifest's `command` names: itself if it is a full path,
/// else the one Windows has under that name.
pub fn resolve(command: &str) -> io::Result<PathBuf> {
    let path = Path::new(command);
    if is_full(path) {
        return Ok(path.to_path_buf());
    }
    let not_found = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{command} is not a program of Windows' own: give its full path"),
        )
    };
    let mut components = path.components();
    let (Some(Component::Normal(name)), None) = (components.next(), components.next()) else {
        return Err(not_found());
    };
    let mut name = PathBuf::from(name);
    if name.extension().is_none() {
        name.set_extension("exe");
    }
    let windows = windows_dir()?;
    PROGRAM_DIRS
        .iter()
        .map(|dir| windows.join(dir).join(&name))
        .find(|path| path.is_file())
        .ok_or_else(not_found)
}

/// Whether `path` is a full one: `C:\...` or on a share, not `C:x` or `\x`,
/// which are relative to a current folder or drive.
fn is_full(path: &Path) -> bool {
    path.has_root()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if !matches!(prefix.kind(), Prefix::DeviceNS(_))
        )
}

/// Run `command` to its end with no input and nothing to show. Without that a
/// program gets this one's own handles, and those that Task Scheduler gives an
/// installer cannot be passed on: Windows then starts nothing, with error 50.
pub fn run_quietly(command: &mut Command) -> io::Result<ExitStatus> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

/// A command that runs `program`, a full path, in System32 unless it is given
/// another folder: in this process's, often Downloads, it could find DLLs.
pub fn command(program: impl AsRef<Path>) -> io::Result<Command> {
    let mut command = Command::new(program.as_ref());
    command.current_dir(system_program("")?);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_own_programs_are_found_by_name() {
        for (name, at) in [
            ("cmd", r"System32\cmd.exe"),
            ("ICACLS.EXE", r"System32\icacls.exe"),
            ("ping.exe", r"System32\ping.exe"),
            (
                "powershell.exe",
                r"System32\WindowsPowerShell\v1.0\powershell.exe",
            ),
        ] {
            let path = resolve(name).unwrap();
            let expected = windows_dir().unwrap().join(at);
            assert!(path.is_file(), "{}", path.display());
            assert!(
                path.as_os_str().eq_ignore_ascii_case(&expected),
                "{}",
                path.display()
            );
        }
    }

    /// A program in the current folder, on `%PATH%` or next to this one is
    /// not Windows' own, and a relative path leads nowhere in particular.
    #[test]
    fn nothing_else_is_found_by_name() {
        let exe = std::env::current_exe().unwrap();
        let own_name = exe.file_name().unwrap().to_str().unwrap();
        for command in [
            own_name,
            "cargo.exe",
            r"bin\tool.exe",
            r".\tool.exe",
            r"\tool.exe",
            "C:tool.exe",
            r"..\cmd.exe",
            "",
        ] {
            assert!(resolve(command).is_err(), "{command}");
        }
        assert_eq!(resolve(exe.to_str().unwrap()).unwrap(), exe);
        let share = r"\\server\share\tool.exe";
        assert_eq!(resolve(share).unwrap(), Path::new(share));
    }

    #[test]
    fn programs_run_in_system32() {
        let output = command(system_program("cmd.exe").unwrap())
            .unwrap()
            .args(["/d", "/c", "cd"])
            .output()
            .unwrap();
        let folder = String::from_utf8_lossy(&output.stdout);
        let expected = system_program("").unwrap();
        assert!(
            Path::new(folder.trim())
                .as_os_str()
                .eq_ignore_ascii_case(expected.to_str().unwrap().trim_end_matches('\\')),
            "{folder}"
        );
    }
}
