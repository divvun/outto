use crate::actions::registry;
use crate::manifest::Action;
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::{AssociationEntry, VariableResolver};
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;

/// A key that an association writes the default value of, as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousKey {
    key: String,
    existed: bool,
    default: Option<registry::Value>,
}

/// The keys of an association, with every key after the ones in it.
fn keys(extension: &str, prog_id: &str) -> [String; 6] {
    [
        extension.to_string(),
        format!("{prog_id}\\shell\\open\\command"),
        format!("{prog_id}\\shell\\open"),
        format!("{prog_id}\\shell"),
        format!("{prog_id}\\DefaultIcon"),
        prog_id.to_string(),
    ]
}

pub fn create_association(
    entry: &AssociationEntry,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let command = resolver.resolve(&entry.command)?;
    let icon = entry
        .icon
        .as_deref()
        .map(|i| resolver.resolve(i))
        .transpose()?;

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Associations: creating {} -> {} ({})",
            entry.extension, entry.prog_id, command
        ),
    );

    // Before anything is written, so that a failed install puts back the
    // association it was to replace.
    let previous = keys(&entry.extension, &entry.prog_id)
        .into_iter()
        .map(|key| {
            Ok(PreviousKey {
                existed: registry::key_exists("HKCR", &key)?,
                default: registry::read_value("HKCR", &key, "")?,
                key,
            })
        })
        .collect::<InstallerResult<_>>()?;
    manifest.record(Action::AssociationCreated {
        extension: entry.extension.clone(),
        prog_id: entry.prog_id.clone(),
        previous,
    });

    register_association_windows(
        &entry.extension,
        &entry.prog_id,
        entry.description.as_deref(),
        icon.as_deref(),
        &command,
    )?;
    notify_shell_change();

    Ok(())
}

/// Undo [`create_association`] for a failed install: every key gets back its
/// default value, and the ones it created go.
pub fn restore_association(previous: &[PreviousKey]) -> InstallerResult<()> {
    let mut result = Ok(());
    for key in previous {
        let restored = if key.existed {
            registry::restore_value("HKCR", &key.key, "", key.default.as_ref())
        } else {
            registry::delete_key("HKCR", &key.key)
        };
        result = result.and(restored);
    }
    notify_shell_change();
    result
}

fn to_wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn register_association_windows(
    extension: &str,
    prog_id: &str,
    description: Option<&str>,
    icon: Option<&str>,
    command: &str,
) -> InstallerResult<()> {
    set_hkcr_value(extension, "", prog_id)?;

    if let Some(desc) = description {
        set_hkcr_value(prog_id, "", desc)?;
    }

    if let Some(ico) = icon {
        set_hkcr_value(&format!("{prog_id}\\DefaultIcon"), "", ico)?;
    }

    set_hkcr_value(&format!("{prog_id}\\shell\\open\\command"), "", command)?;

    Ok(())
}

fn set_hkcr_value(key: &str, value_name: &str, data: &str) -> InstallerResult<()> {
    use windows_sys::Win32::System::Registry::*;

    let key_wide = to_wide(key);
    let name_wide = to_wide(value_name);
    let data_wide = to_wide(data);
    let data_bytes: Vec<u8> = data_wide.iter().flat_map(|w| w.to_le_bytes()).collect();

    let mut hkey: HKEY = std::ptr::null_mut();
    let mut disposition: u32 = 0;

    let result = unsafe {
        RegCreateKeyExW(
            HKEY_CLASSES_ROOT,
            key_wide.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut hkey,
            &mut disposition,
        )
    };

    if result != 0 {
        return Err(InstallerError::Association {
            extension: key.to_string(),
            message: format!("RegCreateKeyExW failed: {result}"),
        });
    }

    let result = unsafe {
        RegSetValueExW(
            hkey,
            name_wide.as_ptr(),
            0,
            REG_SZ,
            data_bytes.as_ptr(),
            data_bytes.len() as u32,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if result != 0 {
        return Err(InstallerError::Association {
            extension: key.to_string(),
            message: format!("RegSetValueExW failed: {result}"),
        });
    }

    Ok(())
}

fn notify_shell_change() {
    use windows_sys::Win32::UI::Shell::*;
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

pub fn remove_association(extension: &str, prog_id: &str) -> InstallerResult<()> {
    use windows_sys::Win32::System::Registry::*;

    for subkey in keys(extension, prog_id) {
        let key_wide = to_wide(&subkey);
        unsafe {
            RegDeleteKeyW(HKEY_CLASSES_ROOT, key_wide.as_ptr());
        }
    }

    notify_shell_change();
    Ok(())
}
