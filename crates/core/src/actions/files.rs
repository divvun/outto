use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::callbacks::{InstallerCallbacks, LogLevel, Prompt, PromptResponse};
use crate::config::{FileEntry, OverwritePolicy, VariableResolver};
use crate::error::{InstallerError, InstallerResult};
use crate::manifest::orphans::path_key;
use crate::manifest::{CoreAction, InstallManifest, ReplacedAtRestart};

/// A platform hook for freeing a destination file that's currently locked by a
/// running process, so a copy can be retried. On Windows this is backed by the
/// Restart Manager (close the holding apps, then relaunch them later); other
/// platforms don't supply one.
pub trait FileUnlocker {
    /// Attempt to free `dest` (e.g. close the processes holding it, after
    /// confirming with the user via `callbacks`). Returns `Ok(true)` if the
    /// caller should retry the file operation, `Ok(false)` to replace the
    /// file at the next restart instead, or an error to fail the install.
    fn unlock(&self, dest: &Path, callbacks: &dyn InstallerCallbacks) -> InstallerResult<bool>;
}

/// Normalize path separators for the native OS. On Windows this rewrites `/` to `\`;
/// on other platforms it's a no-op.
fn normalize_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

pub fn install_files<A>(
    entry: &FileEntry,
    source_dir: &Path,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<A>,
    callbacks: &dyn InstallerCallbacks,
    unlocker: Option<&dyn FileUnlocker>,
) -> InstallerResult<()>
where
    A: From<CoreAction>,
{
    let dest_dir = resolver.resolve_path(&entry.dest)?;
    let source_pattern = source_dir
        .join(&entry.source)
        .to_string_lossy()
        .replace('\\', "/");

    let matches = glob::glob(&source_pattern)
        .map_err(|e| InstallerError::GlobPattern(format!("{}: {e}", entry.source)))?;

    let exclude_patterns: Vec<glob::Pattern> = entry
        .excludes
        .iter()
        .filter_map(|ex| glob::Pattern::new(ex).ok())
        .collect();

    let mut matched_any = false;
    for path_result in matches {
        let source_path = path_result
            .map_err(|e| InstallerError::GlobPattern(format!("glob iteration error: {e}")))?;

        if source_path.is_dir() {
            continue;
        }

        let filename = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if exclude_patterns.iter().any(|p| p.matches(filename)) {
            callbacks.on_log(
                LogLevel::Debug,
                &format!("Files: excluding {}", source_path.display()),
            );
            continue;
        }

        matched_any = true;

        let relative = compute_relative_path(&entry.source, &source_path, source_dir)?;

        let dest_path = if let Some(ref dest_name) = entry.dest_name {
            dest_dir.join(dest_name)
        } else {
            dest_dir.join(&relative)
        };

        if entry.only_if_dest_exists && !dest_path.exists() {
            callbacks.on_log(
                LogLevel::Debug,
                &format!(
                    "Files: skipping {} (dest does not exist)",
                    dest_path.display()
                ),
            );
            continue;
        }

        copy_file_with_policy(
            &source_path,
            &dest_path,
            entry,
            manifest,
            callbacks,
            unlocker,
        )?;
    }

    if !matched_any && !entry.skip_if_missing {
        callbacks.on_log(
            LogLevel::Warn,
            &format!("Files: no matches for pattern {}", entry.source),
        );
    }

    Ok(())
}

fn compute_relative_path(
    pattern: &str,
    matched_path: &Path,
    source_dir: &Path,
) -> InstallerResult<PathBuf> {
    let normalized = pattern.replace('\\', "/");
    let base = if let Some(pos) = normalized.find(['*', '?', '[']) {
        let prefix = &normalized[..pos];
        if let Some(last_sep) = prefix.rfind('/') {
            &normalized[..last_sep]
        } else {
            ""
        }
    } else {
        return Ok(PathBuf::from(matched_path.file_name().unwrap_or_default()));
    };

    let base_path = if base.is_empty() {
        source_dir.to_path_buf()
    } else {
        source_dir.join(base)
    };

    matched_path
        .strip_prefix(&base_path)
        .map(|p| p.to_path_buf())
        .or_else(|_| Ok(PathBuf::from(matched_path.file_name().unwrap_or_default())))
}

fn copy_file_with_policy<A>(
    source: &Path,
    dest: &Path,
    entry: &FileEntry,
    manifest: &mut InstallManifest<A>,
    callbacks: &dyn InstallerCallbacks,
    unlocker: Option<&dyn FileUnlocker>,
) -> InstallerResult<()>
where
    A: From<CoreAction>,
{
    let should_copy = if dest.exists() {
        match &entry.overwrite {
            OverwritePolicy::Always | OverwritePolicy::IgnoreVersion => true,
            OverwritePolicy::Never => false,
            OverwritePolicy::IfNewer | OverwritePolicy::ReplaceSameVersion => {
                is_newer(source, dest)?
            }
            OverwritePolicy::Prompt => {
                let response = callbacks.on_prompt(Prompt::OverwriteFile {
                    path: dest.to_path_buf(),
                });
                matches!(response, PromptResponse::Yes)
            }
            OverwritePolicy::PromptIfOlder => {
                if is_newer(dest, source)? {
                    let response = callbacks.on_prompt(Prompt::OverwriteFile {
                        path: dest.to_path_buf(),
                    });
                    matches!(response, PromptResponse::Yes)
                } else {
                    true
                }
            }
        }
    } else {
        true
    };

    if !should_copy {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: skipping {} (overwrite policy)", dest.display()),
        );
        manifest.kept_files.push(normalize_path(dest));
        return Ok(());
    }

    if let Some(parent) = dest.parent() {
        super::dirs::create_dir_all_recorded(parent, manifest)?;
    }

    // What this install wrote there earlier is not what a failed one puts
    // back, and its backup would take the place of the one that is.
    let key = || path_key(dest, None, cfg!(windows));
    let backup = if dest.exists() && !manifest.written_files.contains(&key()) {
        let backup_path = make_backup_path(dest);
        fs::copy(dest, &backup_path).map_err(|e| InstallerError::FileOp {
            path: dest.to_path_buf(),
            source: e,
        })?;
        Some(backup_path)
    } else {
        None
    };

    // After the backup, which stays read-only.
    if dest.exists() && entry.overwrite_readonly {
        clear_readonly(dest);
    }

    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Files: copying {} -> {}",
            normalize_path(source).display(),
            normalize_path(dest).display()
        ),
    );

    // If the destination is locked by a running process, try to free it (close
    // the holders via the platform unlocker), then fall back to a
    // replace-on-restart if it's still locked. A deferred file isn't present
    // yet, so its post-copy steps (attributes/hash/touch) are skipped.
    let staged_before = |staged: &Path| {
        manifest
            .replaced_at_restart
            .iter()
            .any(|r| r.staged == staged)
    };
    let outcome = match copy_or_defer(source, dest, unlocker, &staged_before, callbacks) {
        Ok(outcome) => outcome,
        Err(e) => {
            // Nothing is recorded yet, so rollback would neither put the old
            // file back, which a copy that ran out of space has overwritten,
            // nor remove the backup.
            put_back(dest, backup.as_deref());
            return Err(e);
        }
    };
    if let CopyOutcome::DeferredToReboot { staged, earlier } = outcome {
        manifest.reboot_needed = true;
        manifest.replaced_at_restart.push(ReplacedAtRestart {
            staged,
            dest: normalize_path(dest),
            earlier,
        });
        if let Some(backup) = backup {
            let _ = fs::remove_file(backup);
        }
        manifest.record(CoreAction::FileCopied {
            dest: normalize_path(dest),
            backup: None,
            preserve_on_uninstall: entry.preserve_on_uninstall,
            uninst_remove_readonly: entry.uninst_remove_readonly,
            uninst_restart_delete: entry.uninst_restart_delete,
            restart_replace: true,
        });
        return Ok(());
    }

    // Before anything below can fail, so that rollback undoes the copy.
    manifest.written_files.insert(key());
    manifest.record(CoreAction::FileCopied {
        dest: normalize_path(dest),
        backup,
        preserve_on_uninstall: entry.preserve_on_uninstall,
        uninst_remove_readonly: entry.uninst_remove_readonly,
        uninst_restart_delete: entry.uninst_restart_delete,
        restart_replace: false,
    });

    #[cfg(windows)]
    if let Some(ref attribs) = entry.attribs {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: setting attributes on {}", dest.display()),
        );
        apply_attribs(dest, attribs);
    }

    if entry.touch {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: touching {}", dest.display()),
        );
        let _ = filetime_set_now(dest);
    }

    if let Some(ref expected_hash) = entry.hash {
        verify_hash(dest, expected_hash, callbacks)?;
    }

    #[cfg(windows)]
    if let Some(compress) = entry.set_ntfs_compression {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: setting NTFS compression on {}", dest.display()),
        );
        set_ntfs_compression(dest, compress);
    }

    if entry.delete_after_install {
        callbacks.on_log(
            LogLevel::Debug,
            &format!("Files: deleting temp source {}", source.display()),
        );
        let _ = fs::remove_file(source);
    }

    Ok(())
}

/// Undo a copy to `dest` that failed: move the old file back from `backup`,
/// or delete whatever part of the new one was written if there was none. A
/// file in use can't be moved over, but then the copy never touched it.
fn put_back(dest: &Path, backup: Option<&Path>) {
    let Some(backup) = backup else {
        let _ = fs::remove_file(dest);
        return;
    };
    let len = |p: &Path| fs::metadata(p).map(|m| m.len()).ok();
    if fs::rename(backup, dest).is_err() && len(backup) == len(dest) {
        let _ = fs::remove_file(backup);
    }
}

enum CopyOutcome {
    /// The file was copied into place.
    Done,
    /// The file is locked and stays as it is until the next restart, when
    /// `staged` replaces it. `earlier` is the copy an earlier install had
    /// there. Only produced on Windows (the only platform with locked-file
    /// semantics).
    #[cfg_attr(not(windows), allow(dead_code))]
    DeferredToReboot {
        staged: PathBuf,
        earlier: Option<PathBuf>,
    },
}

/// Copy `source` over `dest`. If the copy fails because `dest` is held open by
/// a running process (Windows only), ask `unlocker` to free it and retry; if
/// it's still locked, stage a replace-on-restart and report
/// [`CopyOutcome::DeferredToReboot`]. An unlocker that may not free it fails
/// the copy instead. `staged_before` says whether this install staged a copy
/// at a path already.
fn copy_or_defer(
    source: &Path,
    dest: &Path,
    unlocker: Option<&dyn FileUnlocker>,
    staged_before: &dyn Fn(&Path) -> bool,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<CopyOutcome> {
    let err = match fs::copy(source, dest) {
        Ok(_) => return Ok(CopyOutcome::Done),
        Err(e) => e,
    };

    #[cfg(windows)]
    if is_sharing_error(&err) {
        if let Some(unlocker) = unlocker {
            if unlocker.unlock(dest, callbacks)? && fs::copy(source, dest).is_ok() {
                return Ok(CopyOutcome::Done);
            }
        }
        let staged = staged_path(dest);
        let earlier = if staged.exists() && !staged_before(&staged) {
            let backup = make_backup_path(&staged);
            fs::rename(&staged, &backup).map_err(|e| InstallerError::FileOp {
                path: staged.clone(),
                source: e,
            })?;
            Some(backup)
        } else {
            None
        };
        if let Err(e) = schedule_replace_on_reboot(source, &staged, dest) {
            if let Some(earlier) = earlier {
                let _ = fs::rename(earlier, &staged);
            }
            return Err(e);
        }
        callbacks.on_log(
            LogLevel::Warn,
            &format!(
                "Files: {} is in use; it will be replaced after the next restart",
                normalize_path(dest).display()
            ),
        );
        return Ok(CopyOutcome::DeferredToReboot { staged, earlier });
    }

    let _ = (unlocker, staged_before, callbacks);
    Err(InstallerError::FileOp {
        path: dest.to_path_buf(),
        source: err,
    })
}

/// Windows sharing/lock violations that mean "the file is in use", as opposed
/// to a genuine permissions or path error. `ERROR_ACCESS_DENIED` is left out
/// deliberately — it's too ambiguous to treat as "locked".
#[cfg(windows)]
fn is_sharing_error(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
    matches!(e.raw_os_error(), Some(32) | Some(33))
}

/// Stage `source` at `staged`, next to `dest` (same volume, so it survives
/// the reboot), and queue an atomic replace for the next restart via
/// `MoveFileEx`.
#[cfg(windows)]
fn schedule_replace_on_reboot(source: &Path, staged: &Path, dest: &Path) -> InstallerResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
    };

    fs::copy(source, staged).map_err(|e| InstallerError::FileOp {
        path: staged.to_path_buf(),
        source: e,
    })?;

    let wide = |p: &Path| -> Vec<u16> {
        OsStr::new(p)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let from = wide(staged);
    let to = wide(dest);
    let ok = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        let _ = fs::remove_file(staged);
        return Err(InstallerError::Other(format!(
            "could not schedule replace-on-restart for {}: {err}",
            dest.display()
        )));
    }
    Ok(())
}

/// A sibling path for staging the pending replacement: `<dir>/.<name>.outto-pending`.
#[cfg(windows)]
pub fn staged_path(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let staged_name = format!(".{name}.outto-pending");
    match dest.parent() {
        Some(parent) => parent.join(staged_name),
        None => PathBuf::from(staged_name),
    }
}

fn is_newer(source: &Path, dest: &Path) -> InstallerResult<bool> {
    let source_modified = fs::metadata(source)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let dest_modified = fs::metadata(dest)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    Ok(source_modified > dest_modified)
}

fn make_backup_path(path: &Path) -> PathBuf {
    let mut backup = path.to_path_buf();
    let ext = backup
        .extension()
        .map(|e| format!("{}.bak", e.to_string_lossy()))
        .unwrap_or_else(|| "bak".into());
    backup.set_extension(ext);
    backup
}

fn clear_readonly(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut perms = metadata.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(windows)]
pub fn apply_attribs(path: &Path, attribs: &crate::config::types::FileAttribs) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut flags: u32 = 0;
    if attribs.readonly {
        flags |= 0x01;
    }
    if attribs.hidden {
        flags |= 0x02;
    }
    if attribs.system {
        flags |= 0x04;
    }
    if attribs.not_content_indexed {
        flags |= 0x2000;
    }
    if flags == 0 {
        flags = 0x80;
    }

    unsafe {
        windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(wide.as_ptr(), flags);
    }
}

fn filetime_set_now(path: &Path) -> std::io::Result<()> {
    let now = SystemTime::now();
    let file = fs::File::options().write(true).open(path)?;
    file.set_modified(now)?;
    Ok(())
}

fn verify_hash(
    path: &Path,
    expected: &str,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    use std::io::Read;

    let mut file = fs::File::open(path).map_err(|e| InstallerError::FileOp {
        path: path.to_path_buf(),
        source: e,
    })?;

    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(|e| InstallerError::FileOp {
            path: path.to_path_buf(),
            source: e,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    let actual = hasher.finalize().to_hex();
    let actual_str = actual.as_str();

    if !actual_str.eq_ignore_ascii_case(expected) {
        return Err(InstallerError::Other(format!(
            "Files: hash mismatch for {}: expected {}, got {}",
            path.display(),
            expected,
            actual_str
        )));
    }

    callbacks.on_log(
        LogLevel::Debug,
        &format!("Files: hash verified for {}", path.display()),
    );

    Ok(())
}

#[cfg(windows)]
fn set_ntfs_compression(path: &Path, compress: bool) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        windows_sys::Win32::Storage::FileSystem::CreateFileW(
            wide.as_ptr(),
            windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_WRITE,
            0,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };

    if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return;
    }

    let compression_format: u16 = if compress { 1 } else { 0 };

    let mut bytes_returned: u32 = 0;
    unsafe {
        windows_sys::Win32::System::IO::DeviceIoControl(
            handle,
            0x0009C040,
            &compression_format as *const u16 as *const std::ffi::c_void,
            2,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        );
        windows_sys::Win32::Foundation::CloseHandle(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_is_newer() {
        let dir = std::env::temp_dir().join("outto_test_is_newer");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let old = dir.join("old.txt");
        let new = dir.join("new.txt");

        fs::write(&old, "old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&new, "new").unwrap();

        assert!(is_newer(&new, &old).unwrap());
        assert!(!is_newer(&old, &new).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    fn entry(toml: &str) -> FileEntry {
        toml::from_str(toml).unwrap()
    }

    /// Install `entry` from `source` over what is in `dir`, and give the
    /// result with what the rollback of a failed install would then undo.
    fn install(entry: &FileEntry, source: &Path, dir: &Path) -> InstallerResult<()> {
        let mut resolver = VariableResolver::new().with_windows_paths(cfg!(windows));
        resolver.set_variable("app", dir.to_string_lossy());
        let mut manifest = InstallManifest::<CoreAction>::new("t.t", "T", "1.0.0", dir, vec![]);
        let callbacks = crate::callbacks::NoOpCallbacks;
        let result = install_files(entry, source, &resolver, &mut manifest, &callbacks, None);
        if result.is_err() {
            crate::manifest::rollback_actions(&manifest.actions, &callbacks, true).unwrap();
        }
        result
    }

    fn files_in(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| {
                (
                    e.file_name().into_string().unwrap(),
                    fs::read_to_string(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    /// The hash is checked once the file is in place, over the old one.
    #[test]
    fn a_file_with_the_wrong_hash_is_rolled_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, dir) = (tmp.path().join("source"), tmp.path().join("app"));
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(source.join("a.txt"), "new").unwrap();
        let entry = entry(
            r##"source = "a.txt"
                dest = "#{app}"
                overwrite = "always"
                hash = "00""##,
        );
        assert!(install(&entry, &source, &dir).is_err());
        assert!(files_in(&dir).is_empty(), "{:?}", files_in(&dir));

        fs::write(dir.join("a.txt"), "old").unwrap();
        assert!(install(&entry, &source, &dir).is_err());
        assert_eq!(files_in(&dir), [("a.txt".into(), "old".into())]);
    }

    /// As a pattern and an entry for one of the files it matches do.
    #[test]
    fn a_file_written_twice_is_rolled_back_to_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, dir) = (tmp.path().join("source"), tmp.path().join("app"));
        fs::create_dir_all(source.join("special")).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(source.join("a.txt"), "new").unwrap();
        fs::write(source.join("special").join("a.txt"), "special").unwrap();
        fs::write(dir.join("a.txt"), "old").unwrap();

        let mut resolver = VariableResolver::new().with_windows_paths(cfg!(windows));
        resolver.set_variable("app", dir.to_string_lossy());
        let mut manifest = InstallManifest::<CoreAction>::new("t.t", "T", "1.0.0", &dir, vec![]);
        let callbacks = crate::callbacks::NoOpCallbacks;
        for from in ["*.txt", "special/a.txt"] {
            let entry = entry(&format!(
                r##"source = "{from}"
                    dest = "#{{app}}"
                    overwrite = "always""##,
            ));
            install_files(&entry, &source, &resolver, &mut manifest, &callbacks, None).unwrap();
        }
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "special");
        crate::manifest::rollback_actions(&manifest.actions, &callbacks, true).unwrap();
        assert_eq!(files_in(&dir), [("a.txt".into(), "old".into())]);
    }

    #[test]
    fn a_read_only_file_is_read_only_again_after_a_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, dir) = (tmp.path().join("source"), tmp.path().join("app"));
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(source.join("a.txt"), "new").unwrap();
        let old = dir.join("a.txt");
        fs::write(&old, "old").unwrap();
        let read_only = |yes| {
            let mut permissions = fs::metadata(&old).unwrap().permissions();
            permissions.set_readonly(yes);
            fs::set_permissions(&old, permissions).unwrap();
        };
        read_only(true);
        let entry = entry(
            r##"source = "a.txt"
                dest = "#{app}"
                overwrite = "always"
                overwrite_readonly = true
                hash = "00""##,
        );
        assert!(install(&entry, &source, &dir).is_err());
        assert_eq!(files_in(&dir), [("a.txt".into(), "old".into())]);
        assert!(fs::metadata(&old).unwrap().permissions().readonly());
        read_only(false);
    }

    /// A copy that stops halfway, as on a full disk, has already emptied the
    /// old file.
    #[test]
    fn a_copy_that_failed_puts_the_old_file_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (dest, backup) = (tmp.path().join("a.txt"), tmp.path().join("a.txt.bak"));
        fs::write(&dest, "ne").unwrap();
        fs::write(&backup, "old").unwrap();
        put_back(&dest, Some(&backup));
        assert_eq!(files_in(tmp.path()), [("a.txt".into(), "old".into())]);

        put_back(&dest, None);
        assert!(files_in(tmp.path()).is_empty());
    }

    #[test]
    fn test_make_backup_path() {
        assert_eq!(
            make_backup_path(Path::new("file.txt")),
            PathBuf::from("file.txt.bak")
        );
        assert_eq!(
            make_backup_path(Path::new("file")),
            PathBuf::from("file.bak")
        );
    }
}
