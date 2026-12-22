pub mod orphans;
pub mod rollback;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{RunPhase, ShowWindow};
use crate::error::{InstallerError, InstallerResult};

pub use rollback::{RollbackAction, rollback_actions};

/// Platform-neutral action variants that every platform backend must be able to
/// construct and record. Each platform defines its own top-level `Action` enum
/// that implements `From<CoreAction>` (so core action primitives can record into
/// it) and `RollbackAction` (so the platform owns the reverse semantics).
///
/// Kept minimal on purpose — more OS-specific records (registry, plists,
/// launchd, services, etc.) live in the platform crates' enums.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CoreAction {
    FileCopied {
        dest: PathBuf,
        backup: Option<PathBuf>,
        #[serde(default)]
        preserve_on_uninstall: bool,
        #[serde(default)]
        uninst_remove_readonly: bool,
        #[serde(default)]
        uninst_restart_delete: bool,
        /// The file was in use, so the install left it to the next restart.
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
}

/// Move the directory-creation records (`dir_path` returns their path) to the
/// front of `actions`, outermost first. Uninstall undoes actions in reverse, so
/// every directory is then reached after everything that was put in it, and
/// nested directories innermost first — which matters once records from an
/// earlier install have been merged in out of order.
pub fn order_directories_last_to_undo<A>(
    actions: &mut Vec<A>,
    dir_path: impl Fn(&A) -> Option<&Path>,
) {
    let (mut dirs, rest): (Vec<A>, Vec<A>) = std::mem::take(actions)
        .into_iter()
        .partition(|a| dir_path(a).is_some());
    dirs.sort_by_key(|a| dir_path(a).map_or(0, |p| p.components().count()));
    dirs.extend(rest);
    *actions = dirs;
}

/// Drop the creation records of the directories in `kept`, `[[dirs]]` entries
/// with `preserve_on_uninstall`, so that uninstall leaves them even when they
/// are empty. Only for the record of an install that has succeeded: a failed
/// one still undoes them.
pub fn keep_directories<A>(
    actions: &mut Vec<A>,
    kept: &[PathBuf],
    windows: bool,
    dir_path: impl Fn(&A) -> Option<&Path>,
) {
    let key = |p: &Path| orphans::path_key(p, None, windows);
    let kept: Vec<String> = kept.iter().map(|p| key(p)).collect();
    actions.retain(|a| dir_path(a).is_none_or(|p| !kept.contains(&key(p))));
}

/// A `before_uninstall` or `after_uninstall` command with every variable
/// already expanded, so the uninstaller needs neither the config nor a
/// resolver to run it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UninstallHook {
    pub phase: RunPhase,
    pub command: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub show: ShowWindow,
    #[serde(default)]
    pub run_as_original_user: bool,
    /// See `RunEntry::required`. Manifests written before the field existed
    /// read it as false, which is how their hooks ran.
    #[serde(default)]
    pub required: bool,
}

/// An `[[uninstall.refuse_while]]` condition with every variable already
/// expanded, for the uninstaller to check.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UninstallGuard {
    pub registry_key: String,
    pub message: String,
}

/// Generic install manifest parameterised over the platform's action enum.
///
/// The on-disk JSON stores `actions` as a flat array of whatever `A` serialises
/// to (typically `#[serde(tag = "type")]` tagged variants — the same wire format
/// the Windows backend has always used).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallManifest<A> {
    pub package_id: String,
    pub package_name: String,
    pub package_version: String,
    pub install_dir: PathBuf,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub actions: Vec<A>,

    /// The `before_uninstall` / `after_uninstall` `[[run]]` commands, resolved
    /// at install time, for the uninstaller to run. `None` in a manifest
    /// written before outto recorded them: the hooks are unknown.
    #[serde(default)]
    pub uninstall_hooks: Option<Vec<UninstallHook>>,

    /// The `[[uninstall.refuse_while]]` conditions, resolved at install time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refuse_uninstall_while: Vec<UninstallGuard>,

    /// Transient: set during install when an action signals that a reboot is
    /// needed (e.g. a `[[run]]` command exits 3010). Not part of the persisted
    /// receipt.
    #[serde(skip)]
    pub reboot_needed: bool,

    /// Transient: destinations that already existed and that a `[[files]]`
    /// overwrite policy left alone. An upgrade keeps owning those its
    /// previous install recorded. Not part of the persisted receipt.
    #[serde(skip)]
    pub kept_files: Vec<PathBuf>,

    /// Transient: the destinations this install has written, as
    /// [`orphans::path_key`]s of what is there now. Not part of the persisted
    /// receipt.
    #[serde(skip)]
    pub written_files: HashSet<String>,

    /// Transient: destinations that were in use, which the next restart
    /// replaces. Not part of the persisted receipt.
    #[serde(skip)]
    pub replaced_at_restart: Vec<ReplacedAtRestart>,
}

/// A file that was in use, so that the next restart replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplacedAtRestart {
    /// The new file, which the restart moves to `dest`.
    pub staged: PathBuf,
    pub dest: PathBuf,
    /// The copy an earlier install had at `staged`, waiting for the same
    /// restart, for a failed install to put back.
    pub earlier: Option<PathBuf>,
}

impl<A> InstallManifest<A> {
    pub fn new(
        package_id: &str,
        package_name: &str,
        package_version: &str,
        install_dir: &Path,
        depends_on: Vec<String>,
    ) -> Self {
        Self {
            package_id: package_id.to_string(),
            package_name: package_name.to_string(),
            package_version: package_version.to_string(),
            install_dir: install_dir.to_path_buf(),
            depends_on,
            actions: Vec::new(),
            uninstall_hooks: Some(Vec::new()),
            refuse_uninstall_while: Vec::new(),
            reboot_needed: false,
            kept_files: Vec::new(),
            written_files: HashSet::new(),
            replaced_at_restart: Vec::new(),
        }
    }

    /// Record an action. Accepts anything convertible into `A`, so core's
    /// action modules can `manifest.record(CoreAction::FileCopied { ... })`
    /// and each platform's `From<CoreAction>` impl handles the conversion.
    pub fn record<R: Into<A>>(&mut self, action: R) {
        self.actions.push(action.into());
    }

    /// Default receipt location: `<install_dir>/.outto/<package_id>/`.
    /// Platforms that keep their receipt out-of-tree override this by calling
    /// `package_dir_with_base` instead.
    pub fn package_dir(install_dir: &Path, package_id: &str) -> PathBuf {
        install_dir.join(".outto").join(package_id)
    }

    /// Receipt location under a custom base directory — used by the macOS
    /// backend to store receipts at `~/Library/no.divvun.install/packages/<pkg-id>/`
    /// instead of inside the installed app bundle.
    pub fn package_dir_with_base(base: &Path, package_id: &str) -> PathBuf {
        base.join(package_id)
    }

    pub fn manifest_path(install_dir: &Path, package_id: &str) -> PathBuf {
        Self::package_dir(install_dir, package_id).join("manifest.json")
    }

    pub fn manifest_path_with_base(base: &Path, package_id: &str) -> PathBuf {
        Self::package_dir_with_base(base, package_id).join("manifest.json")
    }
}

impl<A: Serialize> InstallManifest<A> {
    pub fn save(&self) -> InstallerResult<()> {
        let dir = Self::package_dir(&self.install_dir, &self.package_id);
        fs::create_dir_all(&dir).map_err(|e| InstallerError::DirOp {
            path: dir.clone(),
            source: e,
        })?;

        let path = Self::manifest_path(&self.install_dir, &self.package_id);
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json).map_err(|e| InstallerError::FileOp { path, source: e })?;

        Ok(())
    }

    /// Save the manifest to a custom base directory (used by macOS for
    /// `~/Library/no.divvun.install/packages/<pkg-id>/`).
    pub fn save_to(&self, base: &Path) -> InstallerResult<()> {
        let dir = Self::package_dir_with_base(base, &self.package_id);
        fs::create_dir_all(&dir).map_err(|e| InstallerError::DirOp {
            path: dir.clone(),
            source: e,
        })?;

        let path = Self::manifest_path_with_base(base, &self.package_id);
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json).map_err(|e| InstallerError::FileOp { path, source: e })?;

        Ok(())
    }
}

impl<A: DeserializeOwned> InstallManifest<A> {
    pub fn load(install_dir: &Path, package_id: &str) -> InstallerResult<Self> {
        let path = Self::manifest_path(install_dir, package_id);
        Self::load_from_path(&path)
    }

    pub fn load_from_base(base: &Path, package_id: &str) -> InstallerResult<Self> {
        let path = Self::manifest_path_with_base(base, package_id);
        Self::load_from_path(&path)
    }

    fn load_from_path(path: &Path) -> InstallerResult<Self> {
        let content = fs::read_to_string(path).map_err(|e| InstallerError::FileOp {
            path: path.to_path_buf(),
            source: e,
        })?;
        let manifest: Self = serde_json::from_str(&content)?;
        Ok(manifest)
    }
}

/// Delete what `package_id` keeps in `<install_dir>/.outto/`, its receipt and
/// its uninstaller, and then `.outto` itself if nothing is left in it. Several
/// packages can be installed into one directory, and each has its own there.
pub fn remove_package_dir(install_dir: &Path, package_id: &str) -> std::io::Result<()> {
    let mut parts = Path::new(package_id).components();
    let (Some(std::path::Component::Normal(_)), None) = (parts.next(), parts.next()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{package_id:?} is no package id"),
        ));
    };
    let outto_dir = install_dir.join(".outto");
    match fs::remove_dir_all(outto_dir.join(package_id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    match fs::remove_dir(&outto_dir) {
        Err(e)
            if !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Err(e)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_are_undone_last_innermost_first() {
        let dir = |p: &str| CoreAction::DirectoryCreated { path: p.into() };
        let file = |p: &str| CoreAction::FileCopied {
            dest: p.into(),
            backup: None,
            preserve_on_uninstall: false,
            uninst_remove_readonly: false,
            uninst_restart_delete: false,
            restart_replace: false,
        };
        let mut actions = vec![
            dir("/a/app/deps/deep"),
            dir("/a/app/deps"),
            dir("/a/app"),
            file("/a/app/x"),
            dir("/a/shared"),
            file("/a/shared/y"),
        ];
        order_directories_last_to_undo(&mut actions, |a| match a {
            CoreAction::DirectoryCreated { path } => Some(path.as_path()),
            _ => None,
        });
        let undo: Vec<String> = actions
            .iter()
            .rev()
            .map(|a| match a {
                CoreAction::DirectoryCreated { path } => format!("dir {}", path.display()),
                CoreAction::FileCopied { dest, .. } => format!("file {}", dest.display()),
                CoreAction::CommandExecuted { .. } => unreachable!(),
            })
            .collect();
        assert_eq!(
            undo,
            [
                "file /a/shared/y",
                "file /a/app/x",
                "dir /a/app/deps/deep",
                "dir /a/app/deps",
                "dir /a/shared",
                "dir /a/app",
            ]
        );
    }

    #[test]
    fn test_manifest_roundtrip_core_actions() {
        let dir = std::env::temp_dir().join("outto_test_manifest_core");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut manifest =
            InstallManifest::<CoreAction>::new("com.test", "Test", "1.0.0", &dir, vec![]);
        manifest.record(CoreAction::DirectoryCreated {
            path: dir.join("subdir"),
        });
        manifest.record(CoreAction::FileCopied {
            dest: dir.join("file.txt"),
            backup: None,
            preserve_on_uninstall: false,
            uninst_remove_readonly: false,
            uninst_restart_delete: false,
            restart_replace: false,
        });

        manifest.save().unwrap();

        let loaded = InstallManifest::<CoreAction>::load(&dir, "com.test").unwrap();
        assert_eq!(loaded.package_id, "com.test");
        assert_eq!(loaded.actions.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_package_leaves_the_others_in_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path();
        for id in ["com.test.a", "com.test.b"] {
            InstallManifest::<CoreAction>::new(id, "Test", "1.0.0", app, vec![])
                .save()
                .unwrap();
            fs::write(app.join(".outto").join(id).join("uninstall.exe"), "x").unwrap();
        }
        let uninstaller = |id: &str| app.join(".outto").join(id).join("uninstall.exe").exists();

        for no_id in ["", ".", "..", "com.test.a/..", "/"] {
            assert!(remove_package_dir(app, no_id).is_err(), "{no_id:?}");
        }
        assert!(uninstaller("com.test.a") && uninstaller("com.test.b"));

        remove_package_dir(app, "com.test.a").unwrap();
        assert!(!app.join(".outto/com.test.a").exists());
        assert!(uninstaller("com.test.b"));
        InstallManifest::<CoreAction>::load(app, "com.test.b").unwrap();

        remove_package_dir(app, "com.test.b").unwrap();
        assert!(!app.join(".outto").exists());
        remove_package_dir(app, "com.test.b").unwrap();
    }
}
