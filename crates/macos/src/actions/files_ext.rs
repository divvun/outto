//! `[[files]]` entries with `bundle = true`: a folder installed whole.
//!
//! `.app` bundles carry resource forks, extended attributes, symlinks and code
//! signatures that `std::fs::copy` would lose, so [`crate::bundle`] copies
//! them with `ditto`, and swaps the copy in for what was there.

use std::path::{Path, PathBuf};

use outto_core::callbacks::{InstallerCallbacks, LogLevel, Prompt, PromptResponse};
use outto_core::config::VariableResolver;
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;

use crate::bundle;
use crate::config::{FileEntry, OverwritePolicy};
use crate::manifest::Action;
use crate::ownership;

/// The path `entry`'s bundle is installed at.
pub fn bundle_dest(entry: &FileEntry, resolver: &VariableResolver) -> InstallerResult<PathBuf> {
    let name = entry
        .dest_name
        .as_deref()
        .map(std::ffi::OsStr::new)
        .or_else(|| Path::new(&entry.source).file_name())
        .ok_or_else(|| InstallerError::Other("Files: can't derive bundle name".into()))?;
    Ok(resolver.resolve_path(&entry.dest)?.join(name))
}

/// Install the bundle `entry` names, keeping the one it replaces beside it
/// until the install has succeeded.
pub fn install_bundle(
    entry: &FileEntry,
    source_dir: &Path,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let source = source_dir.join(&entry.source);
    if !source.exists() {
        if entry.skip_if_missing {
            return Ok(());
        }
        return Err(InstallerError::Other(format!(
            "Files: bundle source {} not found",
            source.display()
        )));
    }

    let dest = bundle_dest(entry, resolver)?;
    let there = bundle::exists(&dest);
    if entry.only_if_dest_exists && !there {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: skipping {} (dest does not exist)", dest.display()),
        );
        return Ok(());
    }
    if there && !may_replace(&entry.overwrite, &dest, callbacks) {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: skipping {} (overwrite policy)", dest.display()),
        );
        manifest.kept_files.push(dest);
        return Ok(());
    }

    if let Some(parent) = dest.parent() {
        outto_core::actions::dirs::create_dir_all_recorded(parent, manifest)?;
    }

    callbacks.on_log(
        LogLevel::Info,
        &format!("Files: ditto {} -> {}", source.display(), dest.display()),
    );
    let failed = |source| InstallerError::DirOp {
        path: dest.clone(),
        source,
    };
    let staged = bundle::staging_path(&dest);
    // An install that was stopped may have left one.
    bundle::remove_tree(&staged).map_err(failed)?;
    let backup = bundle::copy(&source, &staged)
        .and_then(|()| ownership::secure_tree(&staged))
        .and_then(|()| bundle::swap_in(&staged, &dest).map_err(failed))
        .inspect_err(|_| {
            let _ = bundle::remove_tree(&staged);
        })?;

    manifest.record(Action::FileCopied {
        dest,
        backup,
        preserve_on_uninstall: entry.preserve_on_uninstall,
        uninst_remove_readonly: false,
        uninst_restart_delete: false,
        restart_replace: false,
        bundle: Some(true),
    });

    if entry.delete_after_install {
        let _ = bundle::remove_tree(&source);
    }
    Ok(())
}

/// Whether `policy` lets a bundle replace what is at `dest`. A folder's
/// modification time says nothing about what is in it, so the policies that
/// compare times replace it, as they do a symlink.
fn may_replace(policy: &OverwritePolicy, dest: &Path, callbacks: &dyn InstallerCallbacks) -> bool {
    match policy {
        OverwritePolicy::Never => false,
        OverwritePolicy::Prompt | OverwritePolicy::PromptIfOlder => matches!(
            callbacks.on_prompt(Prompt::OverwriteFile {
                path: dest.to_path_buf(),
            }),
            PromptResponse::Yes
        ),
        OverwritePolicy::Always
        | OverwritePolicy::IgnoreVersion
        | OverwritePolicy::IfNewer
        | OverwritePolicy::ReplaceSameVersion => true,
    }
}
