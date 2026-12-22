// outto-sfx is the Windows PE self-extractor stub. On non-Windows hosts the
// crate builds to a placeholder binary so `cargo build --workspace` still
// succeeds — the macOS equivalent (a Mach-O extractor bundled inside an .app)
// will live in a separate crate when that pipeline is implemented.

#[cfg(not(windows))]
fn main() {
    eprintln!("outto-sfx: not implemented on this platform (Windows-only PE self-extractor)");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs;
    use std::path::Path;

    const SECTION_NAME: &str = ".outto";
    const DLL_PROCESS_ATTACH: u32 = 1;

    /// TLS callback: runs before main() to hide and free the auto-allocated console,
    /// preventing any visible flash when the exe is double-clicked.
    #[used]
    #[unsafe(link_section = ".CRT$XLB")]
    static TLS_CALLBACK: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_tls;

    unsafe extern "system" fn on_tls(_: *mut c_void, reason: u32, _: *mut c_void) {
        if reason == DLL_PROCESS_ATTACH {
            unsafe {
                let mut pids = [0u32; 2];
                let count = windows_sys::Win32::System::Console::GetConsoleProcessList(
                    pids.as_mut_ptr(),
                    2,
                );
                if count <= 1 {
                    let hwnd = windows_sys::Win32::System::Console::GetConsoleWindow();
                    if !hwnd.is_null() {
                        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                            hwnd,
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
                        );
                    }
                }
                windows_sys::Win32::System::Console::FreeConsole();
            }
        }
    }

    pub fn main() {
        // SAFETY: there is no other thread yet.
        unsafe { outto_windows::startup::harden() };
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }

        if let Err(e) = run() {
            fatal_error(&format!("{e}"));
        }
    }

    fn run() -> Result<(), Box<dyn std::error::Error>> {
        let compressed =
            outto_windows::pe::own_section(SECTION_NAME).ok_or("No embedded installer found")?;

        eprintln!("Decompressing installer...");
        // This program is elevated, so what it runs must not be in %TEMP%,
        // where any program of the user's could change it first.
        let temp_dir = outto_windows::private_dir::create("sfx-")?;
        let temp_path = temp_dir.join("installer.exe");
        {
            let mut decoder = zstd::Decoder::new(compressed)?;
            let mut out_file = fs::File::create(&temp_path)?;
            std::io::copy(&mut decoder, &mut out_file)?;
        }

        let args: Vec<String> = std::env::args().skip(1).collect();

        eprintln!("Launching installer...");
        let exit_code = launch_and_wait(&temp_path, &args);
        eprintln!("Installer exited with code {exit_code}");

        if fs::remove_dir_all(&temp_dir).is_err() {
            // The file before the folder, which has to be empty by then.
            for path in [&temp_path, &temp_dir] {
                use std::os::windows::ffi::OsStrExt;
                let wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                        wide.as_ptr(),
                        std::ptr::null(),
                        windows_sys::Win32::Storage::FileSystem::MOVEFILE_DELAY_UNTIL_REBOOT,
                    );
                }
            }
        }

        std::process::exit(exit_code);
    }

    fn launch_and_wait(exe: &Path, args: &[String]) -> i32 {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        fn to_wide(s: &str) -> Vec<u16> {
            OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }

        let mut cmdline = format!("\"{}\"", exe.display());
        for arg in args {
            cmdline.push(' ');
            if arg.contains(' ') || arg.contains('"') {
                cmdline.push('"');
                cmdline.push_str(arg);
                cmdline.push('"');
            } else {
                cmdline.push_str(arg);
            }
        }

        let mut cmdline_wide = to_wide(&cmdline);

        let mut si =
            unsafe { std::mem::zeroed::<windows_sys::Win32::System::Threading::STARTUPINFOW>() };
        si.cb = std::mem::size_of::<windows_sys::Win32::System::Threading::STARTUPINFOW>() as u32;

        let mut pi = unsafe {
            std::mem::zeroed::<windows_sys::Win32::System::Threading::PROCESS_INFORMATION>()
        };

        let ok = unsafe {
            windows_sys::Win32::System::Threading::CreateProcessW(
                std::ptr::null(),
                cmdline_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                0,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };

        if ok == 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to launch installer: {err}");
            return 1;
        }

        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(pi.hProcess, u32::MAX);

            let mut exit_code: u32 = 1;
            windows_sys::Win32::System::Threading::GetExitCodeProcess(pi.hProcess, &mut exit_code);

            windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
            windows_sys::Win32::Foundation::CloseHandle(pi.hThread);

            exit_code as i32
        }
    }

    /// Whether the installer was asked to show no message boxes, with the
    /// switches the installer itself takes. Run as SYSTEM in session 0, as
    /// a service's updater runs it, a message box is never seen and the
    /// process waits on it for good.
    fn quiet() -> bool {
        std::env::args().skip(1).any(|arg| {
            let upper = arg.to_uppercase();
            upper == "/VERYSILENT"
                || upper == "/SUPPRESSMSGBOXES"
                || arg == "--very-silent"
                || arg == "--suppress-msgboxes"
        })
    }

    fn fatal_error(msg: &str) -> ! {
        eprintln!("Error: {msg}");
        if quiet() {
            std::process::exit(1);
        }

        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        let text: Vec<u16> = OsStr::new(msg)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let title: Vec<u16> = OsStr::new("Outto Installer")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                    | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }

        std::process::exit(1);
    }
}

#[cfg(windows)]
fn main() {
    imp::main()
}
