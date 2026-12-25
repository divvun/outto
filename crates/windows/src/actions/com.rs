use std::path::{Path, PathBuf};

use crate::manifest::Action;
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::{ComAction, ComEntry, ComHost, VariableResolver};
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;
use outto_core::system_program::windows_dir;

/// Before anything is registered: have a failed install register again what
/// `old`, the install being replaced, registered. Undoing the new
/// registration takes away the classes both have, wherever the old files are.
/// Goes first in `manifest`, to be undone once the old files are back.
pub fn keep_registrations(old: &InstallManifest<Action>, manifest: &mut InstallManifest<Action>) {
    let registered = old.actions.iter().filter_map(|action| match action {
        Action::ComRegistered { file, host, .. } => Some(Action::ComReplaced {
            file: file.clone(),
            host: host.clone(),
        }),
        _ => None,
    });
    // The last one is undone first.
    let mut registered: Vec<Action> = registered.collect();
    registered.reverse();
    manifest.actions.splice(0..0, registered);
}

/// Register `file`, which was registered before a failed install.
pub fn register_again(file: &Path, host: &ComHost) -> InstallerResult<()> {
    if !file.exists() {
        return Ok(());
    }
    run_regsvr32(&regsvr32(host)?, &[], file)
}

/// Register `entry` with the `regsvr32.exe` of its host. A failure fails the
/// install, which unregisters whatever earlier entries registered.
pub fn register_com(
    entry: &ComEntry,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let file = resolver.resolve_path(&entry.file)?;
    let action_str = match entry.action {
        ComAction::Regserver => "regserver",
        ComAction::Typelib => "typelib",
    };
    let regsvr32 = regsvr32(&entry.host)?;

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "COM: registering {action_str} {} with {}",
            file.display(),
            regsvr32.display()
        ),
    );

    run_regsvr32(&regsvr32, &[], &file)?;

    manifest.record(Action::ComRegistered {
        file,
        action: action_str.to_string(),
        host: entry.host.clone(),
    });

    Ok(())
}

pub fn unregister(file: &Path, action: &str, host: &ComHost) -> InstallerResult<()> {
    match action {
        "regserver" | "typelib" => run_regsvr32(&regsvr32(host)?, &["/u"], file),
        _ => Ok(()),
    }
}

/// The `regsvr32.exe` of `host`.
pub fn regsvr32(host: &ComHost) -> InstallerResult<PathBuf> {
    let dir = match host {
        ComHost::X86 if crate::elevation::get_system_architecture() != "x86" => "SysWOW64",
        ComHost::X86 | ComHost::Native => "System32",
    };
    Ok(windows_dir()?.join(dir).join("regsvr32.exe"))
}

fn run_regsvr32(regsvr32: &Path, args: &[&str], file: &Path) -> InstallerResult<()> {
    use outto_core::system_program;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let status = system_program::command(regsvr32)
        .and_then(|mut command| {
            command.arg("/s").args(args).arg(file);
            system_program::run_quietly(command.creation_flags(CREATE_NO_WINDOW))
        })
        .map_err(|e| InstallerError::ComRegistration {
            file: file.display().to_string(),
            message: format!("failed to run {}: {e}", regsvr32.display()),
        })?;

    if !status.success() {
        return Err(InstallerError::ComRegistration {
            file: file.display().to_string(),
            message: format!(
                "{} /s {}exited with code {}",
                regsvr32.display(),
                args.iter().map(|a| format!("{a} ")).collect::<String>(),
                status.code().unwrap_or(-1)
            ),
        });
    }

    Ok(())
}
