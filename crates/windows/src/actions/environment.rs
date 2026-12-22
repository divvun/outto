use crate::actions::registry;
use crate::manifest::Action;
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::{EnvAction, EnvScope, EnvironmentEntry, VariableResolver};
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;

/// Compute the new value for an environment variable given the current value and action.
/// Returns `None` only when removing a variable that doesn't exist (no-op).
pub fn compute_env_value(
    action: &EnvAction,
    current: Option<&str>,
    new_value: &str,
) -> Option<String> {
    match action {
        EnvAction::Set => Some(new_value.to_string()),
        EnvAction::Append => {
            let current = current.unwrap_or("");
            Some(if current.is_empty() {
                new_value.to_string()
            } else {
                format!("{current};{new_value}")
            })
        }
        EnvAction::Prepend => {
            let current = current.unwrap_or("");
            Some(if current.is_empty() {
                new_value.to_string()
            } else {
                format!("{new_value};{current}")
            })
        }
        EnvAction::Remove => current.map(|c| {
            c.split(';')
                .filter(|part| *part != new_value)
                .collect::<Vec<_>>()
                .join(";")
        }),
    }
}

pub fn apply_env_entry(
    entry: &EnvironmentEntry,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let value = resolver.resolve(&entry.value)?;
    let scope_str = match entry.scope {
        EnvScope::System => "system",
        EnvScope::User => "user",
    };
    let action_str = match entry.action {
        EnvAction::Set => "set",
        EnvAction::Append => "append",
        EnvAction::Prepend => "prepend",
        EnvAction::Remove => "remove",
    };

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Environment: {} {} = {} ({})",
            action_str, entry.name, value, scope_str
        ),
    );

    let (root, key) = env_registry_location(&entry.scope);
    let previous = registry::read_value(root, key, &entry.name)?;
    let previous_value = previous.as_ref().map(registry::Value::text);
    let Some(new_value) = compute_env_value(&entry.action, previous_value.as_deref(), &value)
    else {
        return Ok(());
    };
    write_env_var(&entry.name, &new_value, &entry.scope)?;
    broadcast_settings_change();

    manifest.record(Action::EnvironmentVariableSet {
        name: entry.name.clone(),
        scope: scope_str.to_string(),
        action: action_str.to_string(),
        value,
        previous_value,
        previous,
    });

    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// The key the variables of `scope` are in, as its root and its path.
fn env_registry_location(scope: &EnvScope) -> (&'static str, &'static str) {
    match scope {
        EnvScope::System => (
            "HKLM",
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
        ),
        EnvScope::User => ("HKCU", "Environment"),
    }
}

fn read_env_var(name: &str, scope: &EnvScope) -> InstallerResult<Option<String>> {
    let (root, key) = env_registry_location(scope);
    Ok(registry::read_value(root, key, name)?.map(|value| value.text()))
}

fn write_env_var(name: &str, value: &str, scope: &EnvScope) -> InstallerResult<()> {
    use windows_sys::Win32::System::Registry::*;

    let (root, subkey) = env_registry_location(scope);
    let hkey_root = registry::root_from_str(root)?;
    let key_wide = to_wide(subkey);
    let name_wide = to_wide(name);
    let value_wide = to_wide(value);
    let data_bytes: Vec<u8> = value_wide.iter().flat_map(|w| w.to_le_bytes()).collect();

    let mut hkey: HKEY = std::ptr::null_mut();
    let result =
        unsafe { RegOpenKeyExW(hkey_root, key_wide.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if result != 0 {
        return Err(InstallerError::Environment {
            name: name.to_string(),
            message: format!("failed to open registry key: error {result}"),
        });
    }

    let reg_type = if name.eq_ignore_ascii_case("PATH") {
        REG_EXPAND_SZ
    } else {
        REG_SZ
    };

    let result = unsafe {
        RegSetValueExW(
            hkey,
            name_wide.as_ptr(),
            0,
            reg_type,
            data_bytes.as_ptr(),
            data_bytes.len() as u32,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if result != 0 {
        return Err(InstallerError::Environment {
            name: name.to_string(),
            message: format!("RegSetValueExW failed: error {result}"),
        });
    }

    Ok(())
}

fn broadcast_settings_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let env_wide = to_wide("Environment");

    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_wide.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            5000,
            std::ptr::null_mut(),
        );
    }
}

fn scope_from_str(scope: &str) -> EnvScope {
    match scope {
        "system" => EnvScope::System,
        _ => EnvScope::User,
    }
}

/// Undo a change for a failed install: the variable is again what it was,
/// `previous`, which can already have had `value` in it. If something else,
/// such as a `[[run]]` command, has added to it since, that stays.
pub fn restore_env_var(
    name: &str,
    scope: &str,
    action: &str,
    value: &str,
    previous: Option<&registry::Value>,
) -> InstallerResult<()> {
    let scope = scope_from_str(scope);
    let current = read_env_var(name, &scope)?;
    let action = match action {
        "append" => EnvAction::Append,
        "prepend" => EnvAction::Prepend,
        "remove" => EnvAction::Remove,
        _ => EnvAction::Set,
    };
    let before = previous.map(registry::Value::text);
    let ours = compute_env_value(&action, before.as_deref(), value);
    let undone = match (&action, &current) {
        _ if current == ours => None,
        (EnvAction::Set, _) | (_, None) => None,
        (EnvAction::Remove, Some(current)) => {
            compute_env_value(&EnvAction::Append, Some(current), value)
        }
        (EnvAction::Append | EnvAction::Prepend, Some(current)) => {
            let mut parts: Vec<&str> = current.split(';').collect();
            let added = match action {
                EnvAction::Prepend => parts.iter().position(|part| *part == value),
                _ => parts.iter().rposition(|part| *part == value),
            };
            if let Some(added) = added {
                parts.remove(added);
            }
            Some(parts.join(";"))
        }
    };
    match undone {
        Some(undone) => write_env_var(name, &undone, &scope)?,
        None => {
            let (root, key) = env_registry_location(&scope);
            registry::restore_value(root, key, name, previous)?;
        }
    }
    broadcast_settings_change();
    Ok(())
}

/// Undo a change on uninstall.
pub fn rollback_env_var(
    name: &str,
    scope: &str,
    action: &str,
    value: &str,
    previous_value: Option<&str>,
) -> InstallerResult<()> {
    let env_scope = scope_from_str(scope);

    match action {
        "append" | "prepend" => {
            let current = read_env_var(name, &env_scope)?;
            if let Some(current_str) = current {
                let new_val = current_str
                    .split(';')
                    .filter(|part| *part != value)
                    .collect::<Vec<_>>()
                    .join(";");
                if new_val.is_empty() {
                    delete_env_var(name, &env_scope)?;
                } else {
                    write_env_var(name, &new_val, &env_scope)?;
                }
            }
            broadcast_settings_change();
            Ok(())
        }
        "set" => match previous_value {
            Some(prev) => {
                write_env_var(name, prev, &env_scope)?;
                broadcast_settings_change();
                Ok(())
            }
            None => {
                delete_env_var(name, &env_scope)?;
                broadcast_settings_change();
                Ok(())
            }
        },
        "remove" => Ok(()),
        _ => Ok(()),
    }
}

fn delete_env_var(name: &str, scope: &EnvScope) -> InstallerResult<()> {
    use windows_sys::Win32::System::Registry::*;

    let (root, subkey) = env_registry_location(scope);
    let hkey_root = registry::root_from_str(root)?;
    let key_wide = to_wide(subkey);
    let name_wide = to_wide(name);

    let mut hkey: HKEY = std::ptr::null_mut();
    let result =
        unsafe { RegOpenKeyExW(hkey_root, key_wide.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if result == 0 {
        unsafe {
            RegDeleteValueW(hkey, name_wide.as_ptr());
            RegCloseKey(hkey);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_set_replaces_value() {
        let result = compute_env_value(&EnvAction::Set, Some("old"), "new");
        assert_eq!(result, Some("new".to_string()));
    }

    #[test]
    fn test_append_to_existing() {
        let result = compute_env_value(&EnvAction::Append, Some("A;B"), "C");
        assert_eq!(result, Some("A;B;C".to_string()));
    }

    #[test]
    fn test_prepend_to_existing() {
        let result = compute_env_value(&EnvAction::Prepend, Some("A;B"), "C");
        assert_eq!(result, Some("C;A;B".to_string()));
    }

    #[test]
    fn test_remove_existing_entry() {
        let result = compute_env_value(&EnvAction::Remove, Some("A;B;C"), "B");
        assert_eq!(result, Some("A;C".to_string()));
    }

    #[test]
    fn test_remove_from_none() {
        let result = compute_env_value(&EnvAction::Remove, None, "A");
        assert_eq!(result, None);
    }
}
