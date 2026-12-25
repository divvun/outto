use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use outto_core::actions::run::run_uninstall_hooks;
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::RunPhase;
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::{InstallManifest, rollback::rollback_actions};

use crate::detect;
use crate::manifest::Action as WindowsAction;

/// Uninstall a package and all packages that depend on it (cascade).
pub fn uninstall(
    install_dir: &Path,
    package_id: &str,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    callbacks.on_log(LogLevel::Info, "Starting uninstallation");
    callbacks.on_progress("uninstall", 0, 1);

    let manifest =
        InstallManifest::<WindowsAction>::load(install_dir, package_id).map_err(|e| {
            InstallerError::Manifest(format!(
                "failed to load manifest for {package_id} from {}: {e}",
                install_dir.display()
            ))
        })?;

    check_guards(&manifest)?;

    let target_id = &manifest.package_id;

    let dependents = collect_cascade_order(target_id);
    if !dependents.is_empty() {
        callbacks.on_log(
            LogLevel::Info,
            &format!(
                "Cascade: {} dependent package(s) will be uninstalled first",
                dependents.len()
            ),
        );
    }

    for dep_info in &dependents {
        callbacks.on_log(
            LogLevel::Info,
            &format!("Cascade: uninstalling dependent {}", dep_info.package_id),
        );
        if let Err(e) = uninstall_single(&dep_info.install_dir, &dep_info.package_id, callbacks) {
            callbacks.on_log(
                LogLevel::Warn,
                &format!("Cascade: failed to uninstall {}: {e}", dep_info.package_id),
            );
        }
    }

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Uninstalling {} v{} ({} recorded actions)",
            manifest.package_name,
            manifest.package_version,
            manifest.actions.len()
        ),
    );

    remove_package(&manifest, callbacks)?;

    callbacks.on_log(LogLevel::Info, "Uninstallation complete");
    callbacks.on_progress("uninstall", 1, 1);

    Ok(())
}

fn uninstall_single(
    install_dir: &Path,
    package_id: &str,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let manifest =
        InstallManifest::<WindowsAction>::load(install_dir, package_id).map_err(|e| {
            InstallerError::Manifest(format!(
                "failed to load manifest for {package_id} from {}: {e}",
                install_dir.display()
            ))
        })?;

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Uninstalling {} v{} ({} recorded actions)",
            manifest.package_name,
            manifest.package_version,
            manifest.actions.len()
        ),
    );

    remove_package(&manifest, callbacks)
}

/// Fail with [`InstallerError::UninstallRefused`] while one of the package's
/// `[[uninstall.refuse_while]]` conditions holds. The uninstaller checks this
/// before it changes anything, itself included.
pub fn check_uninstall_allowed(install_dir: &Path, package_id: &str) -> InstallerResult<()> {
    match InstallManifest::<WindowsAction>::load(install_dir, package_id) {
        Ok(manifest) => check_guards(&manifest),
        // Without a receipt there is nothing to check, and uninstall itself
        // reports the missing manifest.
        Err(_) => Ok(()),
    }
}

fn check_guards(manifest: &InstallManifest<WindowsAction>) -> InstallerResult<()> {
    for guard in &manifest.refuse_uninstall_while {
        if crate::actions::registry::key_pattern_exists(&guard.registry_key)? {
            return Err(InstallerError::UninstallRefused(guard.message.clone()));
        }
    }
    Ok(())
}

/// `before_uninstall` hooks, then undo every recorded action, drop the ARP
/// entry, then `after_uninstall` hooks.
fn remove_package(
    manifest: &InstallManifest<WindowsAction>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let hooks = manifest.uninstall_hooks.as_deref();
    run_uninstall_hooks(hooks, &RunPhase::BeforeUninstall, callbacks)?;
    rollback_actions(&manifest.actions, callbacks, false)?;
    detect::remove_uninstall_registry(&manifest.package_id)?;
    run_uninstall_hooks(hooks, &RunPhase::AfterUninstall, callbacks)?;
    Ok(())
}

/// Build the ordered list of packages that must be uninstalled before `target_id`.
/// Returns dependents in leaf-first order (topological sort).
pub fn collect_cascade_order(target_id: &str) -> Vec<detect::InstalledPackageInfo> {
    let all_packages = detect::enumerate_outto_packages();

    let mut reverse_deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut pkg_map: HashMap<String, detect::InstalledPackageInfo> = HashMap::new();

    for pkg in all_packages {
        for dep in &pkg.depends_on {
            reverse_deps
                .entry(dep.clone())
                .or_default()
                .push(pkg.package_id.clone());
        }
        pkg_map.insert(pkg.package_id.clone(), pkg);
    }

    let mut to_uninstall: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(target_id.to_string());

    while let Some(current) = queue.pop_front() {
        if let Some(dependents) = reverse_deps.get(&current) {
            for dep_id in dependents {
                if to_uninstall.insert(dep_id.clone()) {
                    queue.push_back(dep_id.clone());
                }
            }
        }
    }

    let mut ordered: Vec<detect::InstalledPackageInfo> = Vec::new();
    let mut remaining = to_uninstall.clone();

    while !remaining.is_empty() {
        let leaf = remaining
            .iter()
            .find(|id| {
                reverse_deps
                    .get(*id)
                    .is_none_or(|deps| deps.iter().all(|d| !remaining.contains(d)))
            })
            .cloned();

        match leaf {
            Some(id) => {
                remaining.remove(&id);
                if let Some(info) = pkg_map.remove(&id) {
                    ordered.push(info);
                }
            }
            None => {
                for id in remaining.drain() {
                    if let Some(info) = pkg_map.remove(&id) {
                        ordered.push(info);
                    }
                }
            }
        }
    }

    ordered
}

/// Remove an installation made by the Inno Setup installer this package
/// replaces, by running its `unins000.exe` silently.
///
/// Inno's uninstaller copies itself to `%TEMP%` and does the work from that
/// copy, which can outlive the process we spawned, so after it exits we poll
/// until both the Add/Remove Programs entry and `unins000.exe` are gone. If
/// the uninstaller no longer exists, the entry is stale and is deleted.
pub fn uninstall_legacy_inno(
    existing: &detect::LegacyInnoInstall,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    use std::os::windows::process::CommandExt;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    const TIMEOUT: Duration = Duration::from_secs(300);

    let entry = format!("{}\\{}", existing.root, existing.key);

    let Some(exe) = existing.uninstaller.as_ref().filter(|exe| exe.exists()) else {
        callbacks.on_log(
            LogLevel::Warn,
            &format!("Inno Setup uninstaller missing; removing stale entry {entry}"),
        );
        return crate::actions::registry::delete_key(existing.root, &existing.key);
    };

    callbacks.on_log(
        LogLevel::Info,
        &format!("Running Inno Setup uninstaller {}", exe.display()),
    );

    let mut uninstaller = outto_core::system_program::command(exe)?;
    uninstaller
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .creation_flags(CREATE_NO_WINDOW);
    let status = outto_core::system_program::run_quietly(&mut uninstaller).map_err(|e| {
        InstallerError::CommandExec {
            command: exe.display().to_string(),
            message: format!("failed to execute: {e}"),
        }
    })?;

    if !status.success() {
        return Err(InstallerError::CommandExec {
            command: exe.display().to_string(),
            message: format!(
                "Inno Setup uninstaller exited with code {}",
                status.code().unwrap_or(-1)
            ),
        });
    }

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let entry_present = detect::legacy_inno_entry_exists(existing);
        if !entry_present && !exe.exists() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(InstallerError::UpgradeConflict(format!(
                "Inno Setup uninstaller did not finish within {}s ({} still present)",
                TIMEOUT.as_secs(),
                if entry_present {
                    entry
                } else {
                    exe.display().to_string()
                }
            )));
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    callbacks.on_log(LogLevel::Info, "Inno Setup installation removed");
    Ok(())
}

/// Take over an installation made by the Inno Setup installer this package
/// replaces without running its uninstaller: remove its Add/Remove Programs
/// entry and its uninstaller (`unins000.exe` with its `.dat` and `.msg`),
/// and leave its other files to the install about to run.
pub fn adopt_legacy_inno(
    existing: &detect::LegacyInnoInstall,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Adopting the Inno Setup installation; removing {}\\{}",
            existing.root, existing.key
        ),
    );
    if let Some(exe) = &existing.uninstaller {
        for extension in ["exe", "dat", "msg"] {
            let file = exe.with_extension(extension);
            if file.exists() {
                callbacks.on_log(LogLevel::Info, &format!("Removing {}", file.display()));
                crate::discard::discard_file_logged(&file, callbacks).map_err(|e| {
                    InstallerError::FileOp {
                        path: file.clone(),
                        source: e,
                    }
                })?;
            }
        }
    }
    crate::actions::registry::delete_key(existing.root, &existing.key)
}
