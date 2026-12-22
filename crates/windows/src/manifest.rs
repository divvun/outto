//! Windows action enum and rollback logic.
//!
//! `Action` is the Windows backend's top-level manifest record type — every
//! mutation the Windows installer makes gets recorded as a variant of this.
//! `impl From<CoreAction>` lets the neutral action primitives in `outto-core`
//! (file copy, directory create, command-exec) record into this enum via
//! `manifest.record(CoreAction::X)`. `impl RollbackAction` owns the reverse
//! semantics, dispatching registry/service/COM/etc. rollbacks into the
//! relevant sub-module.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::types::{ComHost, UninstallBehavior};
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::CoreAction;
use outto_core::manifest::rollback::{
    RollbackAction, rollback_directory_created, rollback_file_copied,
};

use crate::actions::{associations, com, dirs, environment, fonts, registry, services};
use crate::previous_file::{self, PreviousFile};

/// A `previous` field is what an install replaced, for a failed one to put
/// back. Nothing uses it once an install has succeeded, so it is not in the
/// receipt.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Action {
    FileCopied {
        dest: PathBuf,
        backup: Option<PathBuf>,
        #[serde(default)]
        preserve_on_uninstall: bool,
        #[serde(default)]
        uninst_remove_readonly: bool,
        #[serde(default)]
        uninst_restart_delete: bool,
        #[serde(default)]
        restart_replace: bool,
    },
    DirectoryCreated {
        path: PathBuf,
    },
    CommandExecuted {
        command: String,
        phase: String,
    },
    RegistryKeyCreated {
        root: String,
        key: String,
        on_uninstall: UninstallBehavior,
    },
    RegistryValueSet {
        root: String,
        key: String,
        value_name: String,
        #[serde(skip)]
        previous: Option<registry::Value>,
        on_uninstall: UninstallBehavior,
    },
    ShortcutCreated {
        path: PathBuf,
        #[serde(skip)]
        previous: Option<PreviousFile>,
    },
    EnvironmentVariableSet {
        name: String,
        scope: String,
        action: String,
        value: String,
        previous_value: Option<String>,
        #[serde(skip)]
        previous: Option<registry::Value>,
    },
    ServiceInstalled {
        name: String,
    },
    /// An install found the service registered and changed its
    /// configuration, which was `previous`.
    ServiceUpdated {
        name: String,
        previous: services::ServiceConfig,
    },
    /// An install stopped the service, which was running, to replace its
    /// files.
    ServiceStopped {
        name: String,
    },
    ServiceStarted {
        name: String,
    },
    AssociationCreated {
        extension: String,
        prog_id: String,
        #[serde(skip)]
        previous: Vec<associations::PreviousKey>,
    },
    ComRegistered {
        file: PathBuf,
        action: String,
        /// Manifests from before hosts existed registered with System32's.
        #[serde(default)]
        host: ComHost,
    },
    /// The install being replaced registered `file`. Only while installing.
    ComReplaced {
        file: PathBuf,
        host: ComHost,
    },
    FontInstalled {
        file: PathBuf,
        font_name: String,
        #[serde(skip)]
        previous: Option<PreviousFile>,
        #[serde(skip)]
        previous_value: Option<registry::Value>,
    },
    PermissionsSet {
        path: PathBuf,
        identity: String,
        access: String,
        /// As SDDL.
        #[serde(skip)]
        previous: Option<String>,
    },
    /// A directory was given attributes. Only while installing.
    AttributesSet {
        path: PathBuf,
        previous: u32,
    },
}

impl From<CoreAction> for Action {
    fn from(core: CoreAction) -> Self {
        match core {
            CoreAction::FileCopied {
                dest,
                backup,
                preserve_on_uninstall,
                uninst_remove_readonly,
                uninst_restart_delete,
                restart_replace,
            } => Action::FileCopied {
                dest,
                backup,
                preserve_on_uninstall,
                uninst_remove_readonly,
                uninst_restart_delete,
                restart_replace,
            },
            CoreAction::DirectoryCreated { path } => Action::DirectoryCreated { path },
            CoreAction::CommandExecuted { command, phase } => {
                Action::CommandExecuted { command, phase }
            }
        }
    }
}

impl RollbackAction for Action {
    fn rollback(
        &self,
        restore_backups: bool,
        callbacks: &dyn InstallerCallbacks,
    ) -> InstallerResult<()> {
        match self {
            Action::FileCopied {
                dest,
                backup,
                preserve_on_uninstall,
                uninst_remove_readonly,
                uninst_restart_delete,
                restart_replace,
            } => {
                if !restore_backups && *preserve_on_uninstall {
                    return Ok(());
                }
                // What the next restart does is not undone here, see
                // `pending_renames::undo_replacements`.
                if restore_backups && *restart_replace {
                    return Ok(());
                }
                if restore_backups && let Some(backup) = backup {
                    // Over the new file, so that it keeps the permissions the
                    // old one had, unless it is in use.
                    if std::fs::copy(backup, dest).is_ok() {
                        let _ = std::fs::remove_file(backup);
                        return Ok(());
                    }
                }

                if !restore_backups && *uninst_remove_readonly {
                    if let Ok(metadata) = std::fs::metadata(dest) {
                        let mut perms = metadata.permissions();
                        if perms.readonly() {
                            perms.set_readonly(false);
                            let _ = std::fs::set_permissions(dest, perms);
                        }
                    }
                }

                if !restore_backups && *uninst_restart_delete {
                    let _ = schedule_delete_on_reboot(dest);
                    if let Some(backup_path) = backup {
                        if backup_path.exists() {
                            let _ = std::fs::remove_file(backup_path);
                        }
                    }
                    return Ok(());
                }

                // A file in use is moved aside, so a backup can take its
                // place now and a reinstall before the restart is not undone.
                crate::discard::discard_file_logged(dest, callbacks).map_err(|e| {
                    InstallerError::FileOp {
                        path: dest.clone(),
                        source: e,
                    }
                })?;

                if let Some(backup_path) = backup {
                    if restore_backups {
                        if backup_path.exists() {
                            std::fs::rename(backup_path, dest).map_err(|e| {
                                InstallerError::FileOp {
                                    path: dest.clone(),
                                    source: e,
                                }
                            })?;
                        }
                    } else if backup_path.exists() {
                        let _ = std::fs::remove_file(backup_path);
                    }
                }
                Ok(())
            }
            Action::DirectoryCreated { path } => rollback_directory_created(path),
            Action::CommandExecuted { .. } => Ok(()),
            Action::PermissionsSet { path, previous, .. } => match previous {
                Some(previous) if restore_backups => dirs::restore_permissions(path, previous),
                _ => Ok(()),
            },
            Action::AttributesSet { path, previous } => {
                if restore_backups {
                    dirs::restore_attributes(path, *previous)
                } else {
                    Ok(())
                }
            }
            Action::ShortcutCreated { path, previous } => {
                if restore_backups {
                    return previous_file::restore(path, previous.as_ref(), callbacks);
                }
                if path.exists() {
                    std::fs::remove_file(path).map_err(|e| InstallerError::FileOp {
                        path: path.clone(),
                        source: e,
                    })?;
                }
                Ok(())
            }
            Action::RegistryKeyCreated {
                root,
                key,
                on_uninstall,
            } => {
                if !restore_backups && *on_uninstall == UninstallBehavior::Nothing {
                    return Ok(());
                }
                // `remove_key` (and a failed install) take the key away; with
                // `remove_values` its values are already gone by now (they are
                // recorded after the key), and the key goes only if nothing
                // else was put in it.
                if !restore_backups && *on_uninstall == UninstallBehavior::RemoveValues {
                    registry::delete_key_if_empty(root, key).map(|_| ())
                } else {
                    registry::delete_key(root, key)
                }
            }
            Action::RegistryValueSet {
                root,
                key,
                value_name,
                previous,
                on_uninstall,
            } => {
                if restore_backups {
                    registry::restore_value(root, key, value_name, previous.as_ref())
                } else if *on_uninstall == UninstallBehavior::Nothing {
                    Ok(())
                } else {
                    registry::delete_value(root, key, value_name)
                }
            }
            Action::EnvironmentVariableSet {
                name,
                scope,
                action,
                value,
                previous_value,
                previous,
            } => {
                if restore_backups {
                    environment::restore_env_var(name, scope, action, value, previous.as_ref())
                } else {
                    environment::rollback_env_var(
                        name,
                        scope,
                        action,
                        value,
                        previous_value.as_deref(),
                    )
                }
            }
            Action::ServiceInstalled { name } => {
                let _ = services::stop_service(name);
                services::delete_service(name)?;
                Ok(())
            }
            // Once the install has succeeded the package owns the service it
            // updated, so uninstall deletes it.
            Action::ServiceUpdated { name, previous } => {
                if restore_backups {
                    services::restore_config(name, previous)
                } else {
                    let _ = services::stop_service(name);
                    services::delete_service(name)
                }
            }
            // Reached after the old files are back, so the old service runs.
            Action::ServiceStopped { name } => {
                if restore_backups {
                    services::start_service(name)
                } else {
                    Ok(())
                }
            }
            Action::ServiceStarted { name } => {
                let _ = services::stop_service(name);
                Ok(())
            }
            Action::AssociationCreated {
                extension,
                prog_id,
                previous,
            } => {
                if restore_backups {
                    associations::restore_association(previous)
                } else {
                    associations::remove_association(extension, prog_id)
                }
            }
            Action::ComRegistered { file, action, host } => com::unregister(file, action, host),
            Action::ComReplaced { file, host } => {
                if restore_backups {
                    com::register_again(file, host)
                } else {
                    Ok(())
                }
            }
            Action::FontInstalled {
                file,
                font_name,
                previous,
                previous_value,
            } => {
                if restore_backups {
                    fonts::restore_font(
                        file,
                        font_name,
                        previous.as_ref(),
                        previous_value.as_ref(),
                        callbacks,
                    )
                } else {
                    fonts::uninstall_font(file, font_name)
                }
            }
        }
    }
}

// Unused-import guard — keep LogLevel in the import set so future log-heavy
// rollback impls don't need to re-add it.
#[allow(dead_code)]
const _LOG_LEVEL_KEEP: Option<LogLevel> = None;
#[allow(dead_code)]
fn _rollback_file_copied_keep() {
    let _ = rollback_file_copied;
}

fn schedule_delete_on_reboot(path: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let result = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            wide.as_ptr(),
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };

    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
