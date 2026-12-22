use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::Path;

use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
    SetFileAttributesW,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::manifest::Action;
use crate::package_log::SecurityDescriptor;
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::DirEntry;
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;
use outto_core::system_program::{self, system_program};

/// Give the directory the attributes `entry` declares, if any. One that was
/// there already gets its own back if the install fails.
pub fn apply_attributes(
    entry: &DirEntry,
    path: &Path,
    manifest: &mut InstallManifest<Action>,
) -> InstallerResult<()> {
    let Some(attribs) = &entry.attribs else {
        return Ok(());
    };
    let metadata = std::fs::metadata(path).map_err(|e| InstallerError::DirOp {
        path: path.to_path_buf(),
        source: e,
    })?;
    manifest.record(Action::AttributesSet {
        path: path.to_path_buf(),
        previous: metadata.file_attributes(),
    });
    outto_core::actions::files::apply_attribs(path, attribs);
    Ok(())
}

pub fn restore_attributes(path: &Path, attributes: u32) -> InstallerResult<()> {
    // The others say what it is, and cannot be set.
    let settable = attributes
        & (FILE_ATTRIBUTE_READONLY
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_SYSTEM
            | FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
    let settable = if settable == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        settable
    };
    if unsafe { SetFileAttributesW(to_wide(path).as_ptr(), settable) } == 0 {
        return Err(InstallerError::DirOp {
            path: path.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

/// Apply Windows ACLs (`icacls`) declared in a `DirEntry`'s `permissions` list.
///
/// Directory creation itself happens in `outto_core::actions::dirs::create_directory`.
/// This is the Windows-only follow-up that grants ACL entries and records them.
pub fn apply_permissions(
    entry: &DirEntry,
    path: &Path,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    for perm in &entry.permissions {
        apply_permission(path, &perm.identity, &perm.access, manifest, callbacks)?;
    }
    Ok(())
}

fn apply_permission(
    path: &Path,
    identity: &str,
    access: &str,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Dirs: setting permissions {}:{} on {}",
            identity,
            access,
            path.display()
        ),
    );

    let access_flag = match access {
        "full" => "(OI)(CI)F",
        "modify" => "(OI)(CI)M",
        "read" => "(OI)(CI)R",
        "write" => "(OI)(CI)W",
        "read_execute" => "(OI)(CI)RX",
        _ => {
            return Err(InstallerError::Other(format!(
                "unknown access level: {access}"
            )));
        }
    };

    // Before they change, so that a failed install puts them back.
    let previous = permissions(path)
        .inspect_err(|e| {
            callbacks.on_log(
                LogLevel::Warn,
                &format!(
                    "Dirs: cannot read the permissions of {}: {e}",
                    path.display()
                ),
            );
        })
        .ok();
    manifest.record(Action::PermissionsSet {
        path: path.to_path_buf(),
        identity: identity.to_string(),
        access: access.to_string(),
        previous,
    });

    let output = system_program("icacls.exe")
        .and_then(system_program::command)
        .and_then(|mut icacls| {
            icacls
                .arg(path.as_os_str())
                .arg("/grant")
                .arg(format!("{identity}:{access_flag}"))
                .creation_flags(CREATE_NO_WINDOW)
                .output()
        })
        .map_err(|e| InstallerError::DirOp {
            path: path.to_path_buf(),
            source: e,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        callbacks.on_log(LogLevel::Warn, &format!("Dirs: icacls warning: {stderr}"));
    }

    Ok(())
}

/// Who may do what with `path`, as SDDL.
pub fn permissions(path: &Path) -> std::io::Result<String> {
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let result = unsafe {
        GetNamedSecurityInfoW(
            to_wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32));
    }
    SecurityDescriptor(descriptor).dacl_sddl()
}

/// Give `path` the permissions [`permissions`] said it had. What it, and
/// what is in it, inherits comes from the folders it is in now.
pub fn restore_permissions(path: &Path, sddl: &str) -> InstallerResult<()> {
    let restore = || {
        let descriptor = SecurityDescriptor::from_sddl(sddl)?;
        let (_, dacl) = descriptor.owner_and_dacl()?;
        let inheritance = if descriptor.dacl_is_protected()? {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        match unsafe {
            SetNamedSecurityInfoW(
                to_wide(path).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inheritance,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        } {
            0 => Ok(()),
            error => Err(std::io::Error::from_raw_os_error(error as i32)),
        }
    };
    restore().map_err(|source| InstallerError::DirOp {
        path: path.to_path_buf(),
        source,
    })
}

fn to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
