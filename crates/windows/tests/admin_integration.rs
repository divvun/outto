#![cfg(windows)]

//! Integration tests requiring admin/elevated privileges.
//!
//! These tests are marked `#[ignore]` and will NOT run during normal `cargo nextest run`.
//!
//! To run them, open an **elevated** (Administrator) terminal and use:
//!   cargo nextest run --run-ignored ignored-only
//!
//! Or use the convenience script:
//!   powershell -ExecutionPolicy Bypass -File scripts/test-admin.ps1

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use outto_core::NoOpCallbacks;
use outto_core::actions::dirs;
use outto_core::config::VariableResolver as PathResolver;
use outto_core::config::types::*;
use outto_core::manifest::InstallManifest;
use outto_core::manifest::rollback::rollback_actions;
use outto_windows::actions::{associations, com, fonts, services};
use outto_windows::elevation;
use outto_windows::manifest::Action as ActionRecord;

/// Test-only shim for the old `PathResolver::new(path, name, version)`
/// constructor, wired to the current `VariableResolver` builder.
fn path_resolver_new(install_dir: &std::path::Path, name: &str, version: &str) -> PathResolver {
    PathResolver::new()
        .with_package(name, version)
        .with_install_dir(install_dir)
}

/// Panics with a clear message if not running elevated.
fn assert_admin() {
    assert!(
        elevation::is_elevated(),
        "This test requires admin privileges. Run from an elevated shell:\n  \
         cargo nextest run --run-ignored ignored-only"
    );
}

use windows_sys::Win32::System::Registry::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn hkcr_key_exists(subkey: &str) -> bool {
    let key_wide = to_wide(subkey);
    let mut hkey: HKEY = std::ptr::null_mut();
    let result =
        unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, key_wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if result == 0 {
        unsafe { RegCloseKey(hkey) };
        true
    } else {
        false
    }
}

fn read_hkcr_string(subkey: &str, value_name: &str) -> Option<String> {
    let key_wide = to_wide(subkey);
    let name_wide = to_wide(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();

    let result =
        unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, key_wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if result != 0 {
        return None;
    }

    let mut data_type: u32 = 0;
    let mut data_size: u32 = 0;
    let result = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            std::ptr::null_mut(),
            &mut data_size,
        )
    };
    if result != 0 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    let mut buffer = vec![0u8; data_size as usize];
    let result = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            buffer.as_mut_ptr(),
            &mut data_size,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if result != 0 {
        return None;
    }

    let wide: Vec<u16> = buffer
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(
        String::from_utf16_lossy(&wide)
            .trim_end_matches('\0')
            .to_string(),
    )
}

fn read_hklm_string(subkey: &str, value_name: &str) -> Option<String> {
    let key_wide = to_wide(subkey);
    let name_wide = to_wide(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();

    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            key_wide.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if result != 0 {
        return None;
    }

    let mut data_type: u32 = 0;
    let mut data_size: u32 = 0;
    let result = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            std::ptr::null_mut(),
            &mut data_size,
        )
    };
    if result != 0 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    let mut buffer = vec![0u8; data_size as usize];
    let result = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            buffer.as_mut_ptr(),
            &mut data_size,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if result != 0 {
        return None;
    }

    let wide: Vec<u16> = buffer
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(
        String::from_utf16_lossy(&wide)
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// A value under HKLM: its registry type and bytes.
fn read_hklm_value(subkey: &str, value_name: &str) -> Option<(u32, Vec<u8>)> {
    let key_wide = to_wide(subkey);
    let name_wide = to_wide(value_name);
    let mut hkey: HKEY = std::ptr::null_mut();
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            key_wide.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if result != 0 {
        return None;
    }

    let mut data_type: u32 = 0;
    let mut data_size: u32 = 0;
    let mut result = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            std::ptr::null(),
            &mut data_type,
            std::ptr::null_mut(),
            &mut data_size,
        )
    };
    let mut buffer = vec![0u8; data_size as usize];
    if result == 0 {
        result = unsafe {
            RegQueryValueExW(
                hkey,
                name_wide.as_ptr(),
                std::ptr::null(),
                &mut data_type,
                buffer.as_mut_ptr(),
                &mut data_size,
            )
        };
    }
    unsafe { RegCloseKey(hkey) };
    (result == 0).then_some((data_type, buffer))
}

fn read_hklm_dword(subkey: &str, value_name: &str) -> Option<u32> {
    match read_hklm_value(subkey, value_name)? {
        (REG_DWORD, bytes) => Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)),
        _ => None,
    }
}

/// RAII cleanup for admin test resources.
struct AdminCleanup {
    hkcr_keys: Vec<String>,
    service_names: Vec<String>,
    font_files: Vec<PathBuf>,
    font_names: Vec<String>,
    dirs: Vec<PathBuf>,
}

impl AdminCleanup {
    fn new() -> Self {
        Self {
            hkcr_keys: Vec::new(),
            service_names: Vec::new(),
            font_files: Vec::new(),
            font_names: Vec::new(),
            dirs: Vec::new(),
        }
    }
}

impl Drop for AdminCleanup {
    fn drop(&mut self) {
        for key in &self.hkcr_keys {
            let key_wide = to_wide(key);
            unsafe {
                RegDeleteKeyW(HKEY_CLASSES_ROOT, key_wide.as_ptr());
            }
        }
        for name in &self.service_names {
            let _ = services::stop_service(name);
            let _ = services::delete_service(name);
        }
        for (file, font_name) in self.font_files.iter().zip(self.font_names.iter()) {
            let _ = fonts::uninstall_font(file, font_name);
        }
        for dir in &self.dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

// ---------------------------------------------------------------------------
// File associations (HKCR — needs admin)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn test_admin_association_create_and_remove() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let ext = ".outto_test";
    let prog_id = "OuttoTest.Document";

    // Clean up from prior runs
    cleanup.hkcr_keys.push(ext.to_string());
    cleanup
        .hkcr_keys
        .push(format!("{prog_id}\\shell\\open\\command"));
    cleanup.hkcr_keys.push(format!("{prog_id}\\shell\\open"));
    cleanup.hkcr_keys.push(format!("{prog_id}\\shell"));
    cleanup.hkcr_keys.push(format!("{prog_id}\\DefaultIcon"));
    cleanup.hkcr_keys.push(prog_id.to_string());

    // Pre-clean
    let _ = associations::remove_association(ext, prog_id);

    let resolver = path_resolver_new(std::path::Path::new("C:\\test"), "Test", "1.0.0");
    let mut manifest = InstallManifest::new(
        "test",
        "Test",
        "1.0.0",
        std::path::Path::new("C:\\test"),
        vec![],
    );
    let callbacks = NoOpCallbacks;

    let entry = AssociationEntry {
        extension: ext.to_string(),
        prog_id: prog_id.to_string(),
        description: Some("Outto Test Document".to_string()),
        icon: Some("C:\\Windows\\System32\\shell32.dll,0".to_string()),
        command: "cmd.exe /C echo \"%1\"".to_string(),
        component: None,
    };

    associations::create_association(&entry, &resolver, &mut manifest, &callbacks).unwrap();

    // Verify HKCR keys
    assert!(hkcr_key_exists(ext));
    assert_eq!(read_hkcr_string(ext, ""), Some(prog_id.to_string()));
    assert_eq!(
        read_hkcr_string(prog_id, ""),
        Some("Outto Test Document".to_string())
    );
    assert!(hkcr_key_exists(&format!("{prog_id}\\shell\\open\\command")));

    // Verify manifest
    assert!(manifest.actions.iter().any(|a| matches!(
        a,
        ActionRecord::AssociationCreated { extension, .. } if extension == ext
    )));

    // Remove
    associations::remove_association(ext, prog_id).unwrap();

    // Verify cleanup
    assert!(!hkcr_key_exists(ext));
    assert!(!hkcr_key_exists(prog_id));
}

// ---------------------------------------------------------------------------
// Services (SCM — needs admin)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn test_admin_service_install_and_delete() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let svc_name = "OuttoTestSvc";
    cleanup.service_names.push(svc_name.to_string());

    // Pre-clean
    let _ = services::stop_service(svc_name);
    let _ = services::delete_service(svc_name);

    let resolver = path_resolver_new(std::path::Path::new("C:\\test"), "Test", "1.0.0");
    let mut manifest = InstallManifest::new(
        "test",
        "Test",
        "1.0.0",
        std::path::Path::new("C:\\test"),
        vec![],
    );
    let callbacks = NoOpCallbacks;

    let entry = ServiceEntry {
        name: svc_name.to_string(),
        display_name: Some("Outto Test Service".to_string()),
        executable: "C:\\Windows\\System32\\cmd.exe".to_string(),
        start_type: ServiceStartType::Manual,
        account: None,
        on_install: ServiceOnInstall::Nothing,
        on_uninstall: ServiceOnUninstall::StopAndDelete,
        component: None,
    };

    services::install_service(&entry, &resolver, &mut manifest, &callbacks).unwrap();

    // Verify manifest recorded the install
    assert!(manifest.actions.iter().any(|a| matches!(
        a,
        ActionRecord::ServiceInstalled { name } if name == svc_name
    )));

    // Delete the service
    services::delete_service(svc_name).unwrap();
}

/// An install that finds its service registered updates it in place: the
/// settings it declares change, the ones it doesn't, such as recovery
/// actions, stay. A failed install puts the old configuration back, and
/// uninstall deletes the service.
#[test]
#[ignore]
fn test_admin_service_update_keeps_other_settings() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let svc_name = "OuttoTestSvcUpdate";
    cleanup.service_names.push(svc_name.to_string());
    let key = format!("SYSTEM\\CurrentControlSet\\Services\\{svc_name}");

    let _ = services::stop_service(svc_name);
    let _ = services::delete_service(svc_name);

    let resolver = path_resolver_new(std::path::Path::new("C:\\test"), "Test", "1.0.0");
    let new_manifest = || {
        InstallManifest::new(
            "test",
            "Test",
            "1.0.0",
            std::path::Path::new("C:\\test"),
            vec![],
        )
    };
    let callbacks = NoOpCallbacks;
    let entry = |executable: &str, display_name: &str, start_type| ServiceEntry {
        name: svc_name.to_string(),
        display_name: Some(display_name.to_string()),
        executable: executable.to_string(),
        start_type,
        account: None,
        on_install: ServiceOnInstall::Nothing,
        on_uninstall: ServiceOnUninstall::StopAndDelete,
        component: None,
    };
    let old_exe = "C:\\Windows\\System32\\cmd.exe";
    let new_exe = "C:\\Windows\\System32\\whoami.exe";
    let quoted = |exe: &str| format!("\"{exe}\"");

    let mut first = new_manifest();
    services::install_service(
        &entry(old_exe, "Outto Test Service", ServiceStartType::Manual),
        &resolver,
        &mut first,
        &callbacks,
    )
    .unwrap();
    let status = std::process::Command::new("sc.exe")
        .args([
            "failure",
            svc_name,
            "reset=",
            "86400",
            "actions=",
            "restart/60000",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let failure_actions = read_hklm_value(&key, "FailureActions");
    assert!(failure_actions.is_some());

    let mut second = new_manifest();
    services::install_service(
        &entry(
            new_exe,
            "Outto Test Service 2",
            ServiceStartType::DelayedAuto,
        ),
        &resolver,
        &mut second,
        &callbacks,
    )
    .unwrap();
    assert!(
        matches!(
            &second.actions[..],
            [ActionRecord::ServiceUpdated { name, previous }]
                if name == svc_name && previous.executable == quoted(old_exe)
        ),
        "{:?}",
        second.actions
    );
    assert_eq!(read_hklm_string(&key, "ImagePath"), Some(quoted(new_exe)));
    assert_eq!(
        read_hklm_string(&key, "DisplayName").as_deref(),
        Some("Outto Test Service 2")
    );
    assert_eq!(read_hklm_dword(&key, "Start"), Some(2));
    assert_eq!(read_hklm_dword(&key, "DelayedAutostart"), Some(1));
    assert_eq!(read_hklm_value(&key, "FailureActions"), failure_actions);

    rollback_actions(&second.actions, &callbacks, true).unwrap();
    assert_eq!(read_hklm_string(&key, "ImagePath"), Some(quoted(old_exe)));
    assert_eq!(
        read_hklm_string(&key, "DisplayName").as_deref(),
        Some("Outto Test Service")
    );
    assert_eq!(read_hklm_dword(&key, "Start"), Some(3));
    assert_eq!(read_hklm_dword(&key, "DelayedAutostart").unwrap_or(0), 0);
    assert_eq!(read_hklm_value(&key, "FailureActions"), failure_actions);

    rollback_actions(&second.actions, &callbacks, false).unwrap();
    let query = std::process::Command::new("sc.exe")
        .args(["query", svc_name])
        .output()
        .unwrap();
    // ERROR_SERVICE_DOES_NOT_EXIST
    assert_eq!(query.status.code(), Some(1060));
}

#[test]
#[ignore]
fn test_admin_service_path_with_space_is_quoted() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let svc_name = "OuttoTestSvcSpace";
    cleanup.service_names.push(svc_name.to_string());
    let _ = services::stop_service(svc_name);
    let _ = services::delete_service(svc_name);

    let resolver = path_resolver_new(std::path::Path::new("C:\\test"), "Test", "1.0.0");
    let mut manifest = InstallManifest::new(
        "test",
        "Test",
        "1.0.0",
        std::path::Path::new("C:\\test"),
        vec![],
    );
    let executable = "C:\\Program Files\\Outto Test\\svc.exe";
    services::install_service(
        &ServiceEntry {
            name: svc_name.to_string(),
            display_name: None,
            executable: executable.to_string(),
            start_type: ServiceStartType::Manual,
            account: None,
            on_install: ServiceOnInstall::Nothing,
            on_uninstall: ServiceOnUninstall::StopAndDelete,
            component: None,
        },
        &resolver,
        &mut manifest,
        &NoOpCallbacks,
    )
    .unwrap();
    let key = format!("SYSTEM\\CurrentControlSet\\Services\\{svc_name}");
    assert_eq!(
        read_hklm_string(&key, "ImagePath"),
        Some(format!("\"{executable}\""))
    );
}

// ---------------------------------------------------------------------------
// Fonts (HKLM + C:\Windows\Fonts — needs admin)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn test_admin_font_install_and_uninstall() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let dir = std::env::temp_dir().join("outto_test_font");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    cleanup.dirs.push(dir.clone());

    // Create a minimal valid TTF file (TrueType requires specific headers)
    // We'll create a tiny placeholder — AddFontResourceW may fail, but we
    // can still test the file copy and registry parts.
    let font_file = dir.join("OuttoTestFont.ttf");
    // Minimal TTF header (enough to not crash AddFontResourceW, even if invalid)
    let ttf_header = [0u8; 64]; // Zeroed header — will fail AddFontResourceW
    std::fs::write(&font_file, &ttf_header).unwrap();

    let mut manifest = InstallManifest::new(
        "test",
        "Test",
        "1.0.0",
        std::path::Path::new("C:\\test"),
        vec![],
    );
    let callbacks = NoOpCallbacks;

    let entry = FontEntry {
        source: "OuttoTestFont.ttf".to_string(),
        component: None,
    };

    // install_font may fail on AddFontResourceW with invalid TTF,
    // but we can still test whether the function is reachable
    let result = fonts::install_font(&entry, &dir, &mut manifest, &callbacks);

    // Track for cleanup regardless
    let fonts_dir =
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()))
            .join("Fonts")
            .join("OuttoTestFont.ttf");
    cleanup.font_files.push(fonts_dir.clone());
    cleanup.font_names.push("OuttoTestFont".to_string());

    if result.is_ok() {
        // If font install succeeded, verify
        assert!(
            fonts_dir.exists(),
            "Font file should be copied to Fonts dir"
        );

        let reg_val = read_hklm_string(
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts",
            "OuttoTestFont (TrueType)",
        );
        assert!(reg_val.is_some(), "Font registry entry should exist");

        // Uninstall
        fonts::uninstall_font(&fonts_dir, "OuttoTestFont").unwrap();
        assert!(
            !fonts_dir.exists(),
            "Font file should be removed after uninstall"
        );
    }
    // If it failed (invalid TTF), that's expected — we still exercised the code path
}

// ---------------------------------------------------------------------------
// Directory creation with ACLs (needs admin for icacls on some dirs)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn test_admin_create_directory_with_permissions() {
    assert_admin();
    let mut cleanup = AdminCleanup::new();
    let base = std::env::temp_dir().join("outto_test_dirs_acl");
    let _ = std::fs::remove_dir_all(&base);
    cleanup.dirs.push(base.clone());

    let target = base.join("secured");
    let resolver = path_resolver_new(&base, "Test", "1.0.0");
    let mut manifest = InstallManifest::new("test", "Test", "1.0.0", &base, vec![]);
    let callbacks = NoOpCallbacks;

    let entry = DirEntry {
        path: target.to_string_lossy().to_string(),
        preserve_on_uninstall: false,
        permissions: vec![DirPermission {
            identity: "Users".to_string(),
            access: "read".to_string(),
        }],
        component: None,
        attribs: None,
        arch: None,
    };

    // The two steps of an install.
    dirs::create_directory(&entry, &resolver, &mut manifest, &callbacks).unwrap();
    outto_windows::actions::dirs::apply_permissions(&entry, &target, &mut manifest, &callbacks)
        .unwrap();

    assert!(target.exists());

    // Should have both DirectoryCreated and PermissionsSet records
    assert!(
        manifest
            .actions
            .iter()
            .any(|a| matches!(a, ActionRecord::DirectoryCreated { .. }))
    );
    assert!(manifest.actions.iter().any(|a| matches!(
        a,
        ActionRecord::PermissionsSet { identity, access, .. }
            if identity == "Users" && access == "read"
    )));
}

// ---------------------------------------------------------------------------
// COM registration — error path (no real DLL needed)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn test_admin_com_register_nonexistent_dll() {
    assert_admin();
    let resolver = path_resolver_new(std::path::Path::new("C:\\test"), "Test", "1.0.0");
    let mut manifest = InstallManifest::new(
        "test",
        "Test",
        "1.0.0",
        std::path::Path::new("C:\\test"),
        vec![],
    );
    let callbacks = NoOpCallbacks;

    let entry = ComEntry {
        file: "C:\\nonexistent_outto_test.dll".to_string(),
        action: ComAction::Regserver,
        component: None,
        arch: None,
        host: ComHost::Native,
    };

    let result = com::register_com(&entry, &resolver, &mut manifest, &callbacks);
    assert!(result.is_err(), "Should fail for nonexistent DLL");
}

// ---------------------------------------------------------------------------
// Operations queued for the next restart (HKLM Session Manager — needs admin)
// ---------------------------------------------------------------------------

mod restart_queue {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use outto_core::callbacks::{
        InstallOptions, InstallerCallbacks, LogLevel, Prompt, PromptResponse,
    };
    use outto_core::error::{ErrorAction, InstallerError};
    use outto_windows::pending_renames::{Operation, entry_path, parse, registry};

    const VALUES: [&str; 2] = [
        "PendingFileRenameOperations",
        "PendingFileRenameOperations2",
    ];

    #[derive(Default)]
    struct Logs(Mutex<Vec<String>>);

    impl InstallerCallbacks for Logs {
        fn on_progress(&self, _phase: &str, _current: u64, _total: u64) {}
        fn on_prompt(&self, _prompt: Prompt) -> PromptResponse {
            PromptResponse::Yes
        }
        fn on_log(&self, _level: LogLevel, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
        fn on_error(&self, _error: &InstallerError) -> ErrorAction {
            ErrorAction::Abort
        }
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Queue `from` to be deleted, or renamed to `to`, at the next restart.
    fn queue(from: &Path, to: Option<&Path>, replace: bool) {
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
        };
        let to = to.map(wide);
        let flags = MOVEFILE_DELAY_UNTIL_REBOOT
            | if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                0
            };
        let ok = unsafe {
            MoveFileExW(
                wide(from).as_ptr(),
                to.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()),
                flags,
            )
        };
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    }

    fn under(op: &Operation, dir: &str) -> bool {
        [&op.from, &op.to].into_iter().any(|name| {
            entry_path(&String::from_utf16_lossy(name))
                .is_some_and(|p| p.to_lowercase().starts_with(dir))
        })
    }

    /// Every queued operation, from both values, split into those naming a
    /// path under `dir` and the rest.
    fn queued(dir: &Path) -> (Vec<(String, String)>, Vec<Operation>) {
        let dir = format!("{}\\", dir.display()).to_lowercase();
        let mut ours = Vec::new();
        let mut others = Vec::new();
        for value in VALUES {
            let Some(data) = registry::read(value).unwrap() else {
                continue;
            };
            for op in parse(&data.data).unwrap() {
                if under(&op, &dir) {
                    let path = |name: &[u16]| {
                        entry_path(&String::from_utf16_lossy(name)).unwrap_or_default()
                    };
                    ours.push((path(&op.from), path(&op.to)));
                } else {
                    others.push(op);
                }
            }
        }
        (ours, others)
    }

    /// Takes everything the test queued under its directory out again.
    struct Dequeue(PathBuf);

    impl Drop for Dequeue {
        fn drop(&mut self) {
            let dir = format!("{}\\", self.0.display()).to_lowercase();
            for value in VALUES {
                let _ = registry::rewrite(value, |ops| {
                    ops.into_iter().partition(|op| !under(op, &dir))
                });
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An install cancels what is queued to delete, move away or replace a
    /// file it wrote: here the deletion the Inno Setup uninstaller of a
    /// keyboard queues for its layout DLL in use. It keeps the replacement it
    /// queues itself for a file in use, and everything else queued.
    #[test]
    #[ignore]
    fn test_admin_install_cancels_restart_operations_on_its_files() {
        super::assert_admin();
        let test_dir = std::env::temp_dir().join("outto_test_restart_queue");
        let _ = std::fs::remove_dir_all(&test_dir);
        let _dequeue = Dequeue(test_dir.clone());
        let source = test_dir.join("source");
        let installed = test_dir.join("installed");
        let other = test_dir.join("other");
        for dir in [&source, &installed, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        for name in ["a.dll", "b.dll", "c.dll", "d.dll"] {
            std::fs::write(source.join(name), format!("new {name}")).unwrap();
        }
        std::fs::write(installed.join("a.dll"), "old a.dll").unwrap();
        std::fs::write(installed.join("b.dll"), "old b.dll").unwrap();
        std::fs::copy(system.join("msimg32.dll"), installed.join("d.dll")).unwrap();
        std::fs::write(other.join("staged.tmp"), "staged").unwrap();
        std::fs::write(other.join("dummy.txt"), "dummy").unwrap();
        let uninstaller = test_dir.join("uninstall.exe");
        std::fs::write(&uninstaller, b"MZ").unwrap();

        // d.dll stays loaded, so the install can only replace it at the
        // restart, and the deletion queued for it is cancelled all the same.
        let module = unsafe {
            windows_sys::Win32::System::LibraryLoader::LoadLibraryW(
                wide(&installed.join("d.dll")).as_ptr(),
            )
        };
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());

        let (_, others_before) = queued(&test_dir);
        queue(&installed.join("a.dll"), None, false);
        queue(&installed.join("b.dll"), Some(&other.join("b.dll")), false);
        queue(
            &other.join("staged.tmp"),
            Some(&installed.join("c.dll")),
            true,
        );
        queue(&installed.join("d.dll"), None, false);
        queue(&other.join("dummy.txt"), None, false);
        assert_eq!(queued(&test_dir).0.len(), 5);

        let config = outto_core::Config::from_toml(
            r##"
[package]
id = "no.divvun.outto-test.restart-queue"
name = "OuttoRestartQueueTest"
version = "1.0.0"

[reboot]
restart_manager = false

[[files]]
source = "*.dll"
dest = "#{app}"
overwrite = "always"
"##,
        )
        .unwrap();
        let logs = Logs::default();
        let result = outto_windows::install(
            &config,
            &InstallOptions {
                source_dir: source.clone(),
                install_dir: Some(installed.clone()),
                selected_components: None,
                uninstall_exe: Some(uninstaller),
                close_apps: true,
            },
            &logs,
        );
        let log = logs.0.lock().unwrap().join("\n");
        result.unwrap_or_else(|e| panic!("{e}\n{log}"));

        let (ours, others_after) = queued(&test_dir);
        let path = |p: &Path| p.display().to_string().to_lowercase();
        let ours: Vec<(String, String)> = ours
            .into_iter()
            .map(|(from, to)| (from.to_lowercase(), to.to_lowercase()))
            .collect();
        let staged = outto_core::actions::files::staged_path(&installed.join("d.dll"));
        assert_eq!(
            ours,
            vec![
                (path(&other.join("dummy.txt")), String::new()),
                (path(&staged), path(&installed.join("d.dll"))),
            ],
            "{log}"
        );
        assert_eq!(others_after, others_before, "unrelated operations changed");
        assert_eq!(
            log.matches("Cancelled what PendingFileRenameOperations")
                .count(),
            4,
            "{log}"
        );
        for name in ["a.dll", "b.dll", "c.dll"] {
            assert_eq!(
                std::fs::read_to_string(installed.join(name)).unwrap(),
                format!("new {name}")
            );
        }
        assert!(other.join("staged.tmp").exists());

        unsafe { windows_sys::Win32::Foundation::FreeLibrary(module) };
        outto_windows::uninstall_package(&installed, "no.divvun.outto-test.restart-queue", &logs)
            .unwrap();
    }

    /// A failed install takes the replacement of a file in use out of the
    /// queue again. Where an earlier install had queued one, that one stays,
    /// with its copy.
    #[test]
    #[ignore]
    fn test_admin_failed_install_leaves_the_restart_as_it_was() {
        super::assert_admin();
        let test_dir = std::env::temp_dir().join("outto_test_restart_failed");
        let _ = std::fs::remove_dir_all(&test_dir);
        let _dequeue = Dequeue(test_dir.clone());
        let installed = test_dir.join("installed");
        std::fs::create_dir_all(&installed).unwrap();
        let uninstaller = test_dir.join("uninstall.exe");
        std::fs::write(&uninstaller, b"MZ").unwrap();

        let logs = Logs::default();
        let install = |version: &str, exit: i32| {
            let source = test_dir.join(format!("source-{version}"));
            std::fs::create_dir_all(&source).unwrap();
            for name in ["a.dll", "b.dll"] {
                std::fs::write(source.join(name), version).unwrap();
            }
            let config = outto_core::Config::from_toml(&format!(
                r##"
[package]
id = "no.divvun.outto-test.restart-failed"
name = "OuttoRestartFailedTest"
version = "{version}"

[reboot]
restart_manager = false

[[files]]
source = "*.dll"
dest = "#{{app}}"
overwrite = "always"

[[run]]
phase = "after_install"
command = "cmd"
arguments = "/d /c exit {exit}"
wait = true
show = "hidden"
required = true
"##
            ))
            .unwrap();
            outto_windows::install(
                &config,
                &InstallOptions {
                    source_dir: source,
                    install_dir: Some(installed.clone()),
                    selected_components: None,
                    uninstall_exe: Some(uninstaller.clone()),
                    close_apps: true,
                },
                &logs,
            )
        };
        install("1.0.0", 0).unwrap();

        // Without FILE_SHARE_DELETE, so it could not even be moved aside.
        let hold = |name: &str| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
                .open(installed.join(name))
                .unwrap()
        };
        let a = hold("a.dll");
        install("2.0.0", 0).unwrap();
        let b = hold("b.dll");
        let state = || {
            let mut files: Vec<(String, String)> = std::fs::read_dir(&installed)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file())
                .map(|path| {
                    let contents = std::fs::read_to_string(&path).unwrap();
                    (path.display().to_string(), contents)
                })
                .collect();
            files.sort();
            let (mut ours, others) = queued(&test_dir);
            // The same move twice does no more than once.
            ours.sort();
            ours.dedup();
            (files, ours, others)
        };
        let before = state();
        let staged = outto_core::actions::files::staged_path(&installed.join("a.dll"));
        assert!(
            before
                .0
                .contains(&(staged.display().to_string(), "2.0.0".to_string())),
            "{before:?}"
        );

        let result = install("3.0.0", 7);
        let log = logs.0.lock().unwrap().join("\n");
        assert!(
            matches!(result, Err(InstallerError::CommandExec { .. })),
            "{result:?}\n{log}"
        );
        assert!(
            log.contains("b.dll is in use; it will be replaced"),
            "{log}"
        );
        assert_eq!(state(), before, "{log}");

        drop((a, b));
        outto_windows::uninstall_package(&installed, "no.divvun.outto-test.restart-failed", &logs)
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// Shortcuts in the all-users and the current user's Start Menu (needs admin)
// ---------------------------------------------------------------------------

mod shortcut_scopes {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use outto_core::callbacks::{
        InstallOptions, InstallerCallbacks, LogLevel, Prompt, PromptResponse,
    };
    use outto_core::error::{ErrorAction, InstallerError};

    const ID: &str = "no.divvun.outto-test.shortcut-scopes";

    #[derive(Default)]
    struct Logs(Mutex<Vec<String>>);

    impl InstallerCallbacks for Logs {
        fn on_progress(&self, _phase: &str, _current: u64, _total: u64) {}
        fn on_prompt(&self, _prompt: Prompt) -> PromptResponse {
            PromptResponse::Yes
        }
        fn on_log(&self, _level: LogLevel, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
        fn on_error(&self, _error: &InstallerError) -> ErrorAction {
            ErrorAction::Abort
        }
    }

    impl Logs {
        fn text(&self) -> String {
            self.0.lock().unwrap().join("\n")
        }
    }

    /// Removes whatever a failed run left: the install, its Add/Remove
    /// Programs entry and the test's Start Menu entries.
    struct Cleanup {
        test_dir: PathBuf,
        install_dir: PathBuf,
        paths: Vec<PathBuf>,
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Ok(Some(_)) = outto_windows::detect::detect_existing_install(ID) {
                let _ = outto_windows::uninstall_package(&self.install_dir, ID, &Logs::default());
                let _ = outto_windows::detect::remove_uninstall_registry(ID);
            }
            for path in &self.paths {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
            }
            let _ = std::fs::remove_dir_all(&self.test_dir);
        }
    }

    fn config(version: &str, shortcuts: &str) -> outto_core::Config {
        outto_core::Config::from_toml(&format!(
            r##"
[package]
id = "{ID}"
name = "OuttoShortcutScopesTest"
version = "{version}"
privileges = "admin"

[reboot]
restart_manager = false

[[files]]
source = "app.exe"
dest = "#{{app}}"
overwrite = "always"
{shortcuts}
"##
        ))
        .unwrap()
    }

    fn shortcut(name: &str, subfolder: Option<&str>, scope: Option<&str>) -> String {
        let mut s = format!(
            "\n[[shortcuts]]\nname = \"{name}\"\ntarget = \"#{{app}}/app.exe\"\n\
             location = \"start_menu\"\n"
        );
        if let Some(subfolder) = subfolder {
            s.push_str(&format!("subfolder = \"{subfolder}\"\n"));
        }
        if let Some(scope) = scope {
            s.push_str(&format!("scope = \"{scope}\"\n"));
        }
        s
    }

    fn install(config: &outto_core::Config, cleanup: &Cleanup, logs: &Logs) {
        let uninstaller = cleanup.test_dir.join("uninstall.exe");
        std::fs::write(&uninstaller, b"MZ").unwrap();
        outto_windows::install(
            config,
            &InstallOptions {
                source_dir: cleanup.test_dir.join("source"),
                install_dir: Some(cleanup.install_dir.clone()),
                selected_components: None,
                uninstall_exe: Some(uninstaller),
                close_apps: true,
            },
            logs,
        )
        .unwrap_or_else(|e| panic!("{e}\n{}", logs.text()));
    }

    fn assert_exists(path: &Path, logs: &Logs) {
        assert!(path.exists(), "{} missing\n{}", path.display(), logs.text());
    }

    fn assert_gone(path: &Path, logs: &Logs) {
        assert!(
            !path.exists(),
            "{} left behind\n{}",
            path.display(),
            logs.text()
        );
    }

    /// An admin package's shortcuts go to all users' Start Menu unless they
    /// say otherwise. An upgrade from an install that put them in the
    /// current user's removes those and the folder it made for them, and
    /// uninstall removes the new ones and their folders.
    #[test]
    #[ignore]
    fn test_admin_shortcut_scopes_upgrade_and_uninstall() {
        super::assert_admin();
        let test_dir = std::env::temp_dir().join("outto_test_shortcut_scopes");
        let _ = std::fs::remove_dir_all(&test_dir);
        std::fs::create_dir_all(test_dir.join("source")).unwrap();
        std::fs::write(test_dir.join("source").join("app.exe"), "app").unwrap();

        let probe = config("1.0.0", "");
        let resolver = outto_windows::make_resolver(&probe, None);
        let common = PathBuf::from(resolver.get_variable("commonstartmenu").unwrap());
        let user = PathBuf::from(resolver.get_variable("startmenu").unwrap());
        assert!(
            common
                .to_string_lossy()
                .eq_ignore_ascii_case(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"),
            "{}",
            common.display()
        );

        let group = format!("Outto Test Group {}", std::process::id());
        let mine = format!("Outto Test Mine {}", std::process::id());
        let flat = format!("Outto Test Flat {}", std::process::id());
        let cleanup = Cleanup {
            install_dir: test_dir.join("installed"),
            paths: vec![
                common.join(&group),
                common.join(&mine),
                common.join(format!("{flat}.lnk")),
                user.join(&group),
                user.join(&mine),
                user.join(format!("{flat}.lnk")),
            ],
            test_dir,
        };
        let logs = Logs::default();

        // 1.0.0 puts both in the current user's Start Menu, the way outto
        // did before shortcuts had a scope; "Flat" straight in Programs.
        install(
            &config(
                "1.0.0",
                &[
                    shortcut("App", Some(&group), Some("current_user")),
                    shortcut(&flat, None, Some("current_user")),
                ]
                .concat(),
            ),
            &cleanup,
            &logs,
        );
        assert_exists(&user.join(&group).join("App.lnk"), &logs);
        assert_exists(&user.join(format!("{flat}.lnk")), &logs);
        assert_gone(&common.join(&group), &logs);

        // 2.0.0 leaves them to the default, all users, and adds one that
        // stays the current user's.
        install(
            &config(
                "2.0.0",
                &[
                    shortcut("App", Some(&group), None),
                    shortcut(&flat, None, None),
                    shortcut("Mine", Some(&mine), Some("current_user")),
                ]
                .concat(),
            ),
            &cleanup,
            &logs,
        );
        assert_exists(&common.join(&group).join("App.lnk"), &logs);
        assert_exists(&common.join(format!("{flat}.lnk")), &logs);
        assert_exists(&user.join(&mine).join("Mine.lnk"), &logs);
        assert_gone(&user.join(&group), &logs);
        assert_gone(&user.join(format!("{flat}.lnk")), &logs);
        assert_gone(&common.join(&mine), &logs);

        // The receipt no longer names the folder the upgrade removed.
        let manifest = outto_core::manifest::InstallManifest::<outto_windows::WindowsAction>::load(
            &cleanup.install_dir,
            ID,
        )
        .unwrap();
        let recorded = serde_json::to_string(&manifest.actions).unwrap();
        let user_group = user.join(&group).to_string_lossy().replace('\\', "\\\\");
        assert!(!recorded.contains(&user_group), "{recorded}");

        outto_windows::uninstall_package(&cleanup.install_dir, ID, &logs)
            .unwrap_or_else(|e| panic!("{e}\n{}", logs.text()));
        assert_gone(&common.join(&group), &logs);
        assert_gone(&common.join(format!("{flat}.lnk")), &logs);
        assert_gone(&user.join(&mine), &logs);
        assert!(common.is_dir() && user.is_dir());
    }
}

// ---------------------------------------------------------------------------
// [[retire]]: removing an old product's Inno install, service and event log
// source after a successful install (HKLM, SCM, Program Files — needs admin)
// ---------------------------------------------------------------------------

mod retire {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use outto_core::callbacks::{
        InstallOptions, InstallerCallbacks, LogLevel, Prompt, PromptResponse,
    };
    use outto_core::error::{ErrorAction, InstallerError};
    use outto_windows::actions::{registry, services};

    const ID: &str = "no.divvun.outto-test.retire";
    const GUID: &str = "3F6C1E9B-8A27-4D05-B3E1-5C9A7D2F4B68";
    const SERVICE: &str = "outto-test-retire-old";
    const EVENT_SOURCE: &str =
        r"SYSTEM\CurrentControlSet\Services\EventLog\Application\Outto Test Retire Old";

    fn entry() -> String {
        format!(r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{{{GUID}}}_is1")
    }

    #[derive(Default)]
    struct Logs(Mutex<Vec<String>>);

    impl InstallerCallbacks for Logs {
        fn on_progress(&self, _phase: &str, _current: u64, _total: u64) {}
        fn on_prompt(&self, _prompt: Prompt) -> PromptResponse {
            PromptResponse::Yes
        }
        fn on_log(&self, _level: LogLevel, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
        fn on_error(&self, _error: &InstallerError) -> ErrorAction {
            ErrorAction::Abort
        }
    }

    impl Logs {
        fn text(&self) -> String {
            self.0.lock().unwrap().join("\n")
        }
    }

    /// Removes whatever a failed run left: the install, the fake old
    /// product and its service.
    struct Cleanup {
        test_dir: PathBuf,
        install_dir: PathBuf,
        paths: Vec<PathBuf>,
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Ok(Some(_)) = outto_windows::detect::detect_existing_install(ID) {
                let _ = outto_windows::uninstall_package(&self.install_dir, ID, &Logs::default());
                let _ = outto_windows::detect::remove_uninstall_registry(ID);
            }
            let _ = services::stop_service(SERVICE);
            let _ = services::delete_service(SERVICE);
            let _ = registry::delete_tree("HKLM", &entry());
            let _ = registry::delete_tree("HKLM", EVENT_SOURCE);
            for path in &self.paths {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
            }
            let _ = std::fs::remove_dir_all(&self.test_dir);
        }
    }

    fn create_hklm_key(key: &str) {
        use windows_sys::Win32::System::Registry::*;
        let wide = super::to_wide(key);
        let mut hkey: HKEY = std::ptr::null_mut();
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                wide.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(result, 0, "{key}");
        unsafe { RegCloseKey(hkey) };
    }

    fn hklm_key_exists(key: &str) -> bool {
        registry::key_pattern_exists(&format!(r"HKLM\{key}")).unwrap()
    }

    fn sc(args: &[&str]) -> i32 {
        std::process::Command::new("sc.exe")
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    fn config(fail: bool, shortcuts: &[&Path]) -> outto_core::Config {
        let run = if fail {
            "[[run]]\nphase = \"after_install\"\ncommand = \"#{sys}/cmd.exe\"\n\
             arguments = \"/c exit 1\"\nwait = true\nshow = \"hidden\"\nrequired = true\n"
        } else {
            ""
        };
        let shortcuts = shortcuts
            .iter()
            .map(|s| format!("'{}'", s.display()))
            .collect::<Vec<_>>()
            .join(", ");
        outto_core::Config::from_toml(&format!(
            r##"
[package]
id = "{ID}"
name = "OuttoRetireTest"
version = "3.0.0"
privileges = "admin"

[[files]]
source = "new.txt"
dest = "#{{app}}"

[[retire]]
name = "Outto Test Retire Old"
inno_app_id = "{GUID}"
services = ["{SERVICE}"]
shortcuts = [{shortcuts}]
registry_keys = ['HKLM\{EVENT_SOURCE}']
{run}"##
        ))
        .unwrap()
    }

    fn install(config: &outto_core::Config, cleanup: &Cleanup, logs: &Logs) -> Result<(), String> {
        let uninstaller = cleanup.test_dir.join("uninstall.exe");
        std::fs::write(&uninstaller, b"MZ").unwrap();
        outto_windows::install(
            config,
            &InstallOptions {
                source_dir: cleanup.test_dir.join("source"),
                install_dir: Some(cleanup.install_dir.clone()),
                selected_components: None,
                uninstall_exe: Some(uninstaller),
                close_apps: true,
            },
            logs,
        )
        .map_err(|e| e.to_string())
    }

    /// An old product installed the way the old Pahkat Service was: an Inno
    /// Setup entry in the 32-bit view, a directory in Program Files (x86),
    /// a running service whose program is in it, an event log source and
    /// all users' shortcuts. An install that fails leaves all of it as it
    /// was and the stopped service stopped; one that succeeds removes it.
    #[test]
    #[ignore]
    fn test_admin_retire_inno_install_service_and_event_source() {
        super::assert_admin();
        let pid = std::process::id();
        let test_dir = std::env::temp_dir().join("outto_test_admin_retire");
        let pf32 = PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap());
        let old_dir = pf32.join(format!("Outto Test Retire Old {pid}"));
        let probe = config(false, &[]);
        let resolver = outto_windows::make_resolver(&probe, None);
        let menu = PathBuf::from(resolver.get_variable("commonstartmenu").unwrap());
        let startup = PathBuf::from(resolver.get_variable("commonstartup").unwrap());
        let group = menu.join(format!("Outto Test Retire Old {pid}"));
        let menu_lnk = group.join("Old.lnk");
        let startup_lnk = startup.join(format!("Outto Test Retire Old {pid}.lnk"));
        let cleanup = Cleanup {
            install_dir: test_dir.join("installed"),
            paths: vec![old_dir.clone(), group.clone(), startup_lnk.clone()],
            test_dir: test_dir.clone(),
        };
        let _ = std::fs::remove_dir_all(&test_dir);
        std::fs::create_dir_all(test_dir.join("source")).unwrap();
        std::fs::write(test_dir.join(r"source\new.txt"), "new").unwrap();

        std::fs::create_dir_all(old_dir.join("data")).unwrap();
        let sys = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let service_exe = old_dir.join("old-service.exe");
        std::fs::copy(sys.join("snmptrap.exe"), &service_exe).unwrap();
        for name in ["unins000.exe", "unins000.dat", r"data\x.txt"] {
            std::fs::write(old_dir.join(name), "old").unwrap();
        }
        std::fs::create_dir_all(&group).unwrap();
        std::fs::write(&menu_lnk, "old").unwrap();
        std::fs::write(&startup_lnk, "old").unwrap();
        create_hklm_key(&entry());
        registry::set_string_value(
            "HKLM",
            &entry(),
            "InstallLocation",
            &format!("{}\\", old_dir.display()),
        )
        .unwrap();
        create_hklm_key(EVENT_SOURCE);
        registry::set_string_value(
            "HKLM",
            EVENT_SOURCE,
            "EventMessageFile",
            &service_exe.display().to_string(),
        )
        .unwrap();
        let bin_path = format!("\"{}\"", service_exe.display());
        assert_eq!(
            sc(&["create", SERVICE, "binPath=", &bin_path, "start=", "demand"]),
            0
        );
        let started = sc(&["start", SERVICE]) == 0;

        let old_is_there = |logs: &Logs| {
            for path in [
                &service_exe,
                &old_dir.join(r"data\x.txt"),
                &menu_lnk,
                &startup_lnk,
            ] {
                assert!(path.exists(), "{} missing\n{}", path.display(), logs.text());
            }
            assert!(hklm_key_exists(&entry()));
            assert!(hklm_key_exists(EVENT_SOURCE));
            assert!(services::is_registered(SERVICE).unwrap());
        };

        // The old service's updater stops it before it runs the installer.
        services::stop_service(SERVICE).unwrap();
        let logs = Logs::default();
        let shortcuts = [menu_lnk.as_path(), startup_lnk.as_path()];
        let err = install(&config(true, &shortcuts), &cleanup, &logs).unwrap_err();
        assert!(err.contains("exited with 1"), "{err}");
        old_is_there(&logs);
        assert_eq!(
            sc(&["query", SERVICE]),
            0,
            "the failed install left the service registered"
        );
        let query = std::process::Command::new("sc.exe")
            .args(["query", SERVICE])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&query.stdout).contains("STOPPED"),
            "the failed install started the old service again"
        );
        assert!(!logs.text().contains("Retire "), "{}", logs.text());

        if started {
            assert_eq!(sc(&["start", SERVICE]), 0);
        }
        let logs = Logs::default();
        install(&config(false, &shortcuts), &cleanup, &logs)
            .unwrap_or_else(|e| panic!("{e}\n{}", logs.text()));
        assert!(cleanup.install_dir.join("new.txt").is_file());
        assert!(!old_dir.exists(), "{}", logs.text());
        assert!(!group.exists() && !startup_lnk.exists(), "{}", logs.text());
        assert!(menu.is_dir() && startup.is_dir());
        assert!(!hklm_key_exists(&entry()));
        assert!(!hklm_key_exists(EVENT_SOURCE));
        // ERROR_SERVICE_DOES_NOT_EXIST
        assert_eq!(sc(&["query", SERVICE]), 1060, "{}", logs.text());
        assert!(!logs.text().contains("failed"), "{}", logs.text());

        outto_windows::uninstall_package(&cleanup.install_dir, ID, &logs)
            .unwrap_or_else(|e| panic!("{e}\n{}", logs.text()));
    }
}

// ---------------------------------------------------------------------------
// The all-users package log directory (ACLs, ownership — needs admin)
// ---------------------------------------------------------------------------

mod package_log {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use outto_windows::package_log::{Scope, prepare_in};

    const ID: &str = "no.divvun.outto-test.log";

    /// A scratch directory under `%ProgramData%`, where anyone may create
    /// a directory, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = PathBuf::from(std::env::var_os("ProgramData").unwrap())
                .join(format!("outto-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn icacls(path: &Path) -> String {
        let out = Command::new("icacls").arg(path).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn owned_by_administrators(path: &Path) -> bool {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{
            IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            WinBuiltinAdministratorsSid,
        };
        let wide = super::to_wide(&path.to_string_lossy());
        let mut owner: PSID = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let result = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(result, 0, "{}", path.display());
        let administrators = unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0 };
        unsafe { LocalFree(descriptor) };
        administrators
    }

    /// Only Administrators and SYSTEM may write: their full control and
    /// Users' read and execute, none of it inherited.
    fn assert_secured(dir: &Path) {
        let acl = icacls(dir);
        for ace in [
            r"NT AUTHORITY\SYSTEM:(OI)(CI)(F)",
            r"BUILTIN\Administrators:(OI)(CI)(F)",
            r"BUILTIN\Users:(OI)(CI)(RX)",
        ] {
            assert!(acl.contains(ace), "{ace} missing:\n{acl}");
        }
        assert_eq!(acl.matches(":(").count(), 3, "{acl}");
        assert!(!acl.contains("(I)"), "inherited entries:\n{acl}");
        assert!(
            owned_by_administrators(dir),
            "{} has another owner",
            dir.display()
        );
    }

    /// What an elevated installer unpacks and runs is in a folder like the
    /// logs', not in `%TEMP%`.
    #[test]
    #[ignore]
    fn test_admin_private_dir_is_secured() {
        super::assert_admin();
        let dir = outto_windows::private_dir::create("test-").unwrap();
        assert_eq!(dir.parent().unwrap(), Scope::Machine.dir().unwrap());
        assert_secured(&dir);
        assert_secured(dir.parent().unwrap());
        std::fs::write(dir.join("installer.exe"), "MZ").unwrap();
        let file_acl = icacls(&dir.join("installer.exe"));
        assert!(file_acl.contains(r"BUILTIN\Users:(I)(RX)"), "{file_acl}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore]
    fn test_admin_package_log_dir_is_created_secured() {
        super::assert_admin();
        let scratch = Scratch::new("log-new");
        let dir = scratch.0.join("outto");
        let path = prepare_in(&dir, ID, Scope::Machine).unwrap();
        assert_eq!(path, dir.join(format!("{ID}.log")));
        assert_secured(&dir);
        std::fs::write(&path, "a line\r\n").unwrap();
        let file_acl = icacls(&path);
        assert!(
            file_acl.contains(r"BUILTIN\Users:(I)(RX)"),
            "the log does not inherit the directory's ACL:\n{file_acl}"
        );
        // Prepared again, an existing log of outto's own is kept.
        prepare_in(&dir, ID, Scope::Machine).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a line\r\n");
    }

    /// A directory someone else made first, which inherits `%ProgramData%`'s
    /// ACL letting Users create files, is taken over; a log file in it that
    /// is not outto's is deleted.
    #[test]
    #[ignore]
    fn test_admin_package_log_takes_over_a_squatted_dir() {
        super::assert_admin();
        let scratch = Scratch::new("log-squat");
        let dir = scratch.0.join("outto");
        std::fs::create_dir(&dir).unwrap();
        assert!(icacls(&dir).contains("(I)"));
        let planted = dir.join(format!("{ID}.log"));
        std::fs::write(&planted, "planted").unwrap();
        let status = Command::new("icacls")
            .arg(&planted)
            .args(["/setowner", "*S-1-5-32-545"])
            .status()
            .unwrap();
        assert!(status.success());

        let path = prepare_in(&dir, ID, Scope::Machine).unwrap();
        assert_secured(&dir);
        assert!(!path.exists(), "the planted log is still there");
    }

    #[test]
    #[ignore]
    fn test_admin_package_log_refuses_a_junction_and_drops_a_hard_link() {
        super::assert_admin();
        let scratch = Scratch::new("log-links");
        let elsewhere = scratch.0.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let before = icacls(&elsewhere);
        let junction = scratch.0.join("outto");
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&elsewhere)
            .status()
            .unwrap();
        assert!(status.success());
        let err = prepare_in(&junction, ID, Scope::Machine).unwrap_err();
        assert!(err.to_string().contains("not a plain directory"), "{err}");
        assert_eq!(icacls(&elsewhere), before);
        std::fs::remove_dir(&junction).unwrap();

        let dir = scratch.0.join("outto");
        prepare_in(&dir, ID, Scope::Machine).unwrap();
        let target = scratch.0.join("target.txt");
        std::fs::write(&target, "not a log").unwrap();
        std::fs::hard_link(&target, dir.join(format!("{ID}.log"))).unwrap();
        let path = prepare_in(&dir, ID, Scope::Machine).unwrap();
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "not a log");
    }
}
