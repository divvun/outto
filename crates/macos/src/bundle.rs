//! Putting a bundle in place and taking it away, whole.
//!
//! A bundle is a folder that other programs may read while outto works on it:
//! MacDivvun looks through `/Library/Services`, macOS itself through
//! `/Library/Keyboard Layouts`. So nothing is ever built or taken apart at the
//! bundle's own path. A new one is copied beside it and exchanged with it in
//! one step, and one that goes is renamed out of the way before it is deleted.
//!
//! What is beside it is in the same folder, so on the same volume, and moving
//! between the two paths copies nothing whatever the bundle's size.

use std::ffi::CString;
use std::fmt::Display;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use outto_core::error::{InstallerError, InstallerResult};

use crate::elevation::is_root;

/// Where a new bundle is put together before it takes the place of `dest`,
/// and where the one it replaced is then kept until the install has succeeded.
pub fn staging_path(dest: &Path) -> PathBuf {
    beside(dest, "outto-new")
}

/// Where the bundle at `dest` goes to be deleted, and where the one being
/// replaced goes on a volume that cannot exchange two folders.
fn old_path(dest: &Path) -> PathBuf {
    beside(dest, "outto-old")
}

/// `.<name>.<what>`: neither the start nor the end of the name is one that
/// programs looking for bundles go by.
fn beside(dest: &Path, what: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(dest.file_name().unwrap_or_default());
    name.push(".");
    name.push(what);
    dest.with_file_name(name)
}

/// Whether anything is at `path`, a link that leads nowhere included.
pub fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Whether `path` is itself a folder, not a link to one.
pub fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Copy the folder `source` to `dest`, where nothing is, with `ditto`: it
/// keeps links, extended attributes and code signatures, and on one APFS
/// volume clones the files, which takes neither time nor space.
pub fn copy(source: &Path, dest: &Path) -> InstallerResult<()> {
    let fail = |why: String| {
        InstallerError::Other(format!(
            "ditto {} -> {} {why}",
            source.display(),
            dest.display()
        ))
    };
    let status = Command::new("/usr/bin/ditto")
        .arg(source)
        .arg(dest)
        .status()
        .map_err(|e| fail(format!("failed to start: {e}")))?;
    if !status.success() {
        return Err(fail(format!("failed ({status})")));
    }
    // On a full disk ditto leaves files out and still exits with 0.
    let whole = std::fs::metadata(source).and_then(|m| check_copy(source, &m, dest));
    whole.map_err(|e| fail(format!("did not copy everything: {e}")))?;
    Ok(())
}

/// Fail unless `source`, whose metadata is `meta`, is at `copy` with
/// everything in it, each of the same kind and size.
fn check_copy(source: &Path, meta: &Metadata, copy: &Path) -> io::Result<()> {
    let named = |what: &dyn Display| io::Error::other(format!("{}: {what}", copy.display()));
    let copied = copy.symlink_metadata().map_err(|e| named(&e))?;
    if copied.file_type() != meta.file_type() || (meta.is_file() && copied.len() != meta.len()) {
        return Err(named(&"not the same as its source"));
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            check_copy(
                &entry.path(),
                &entry.metadata()?,
                &copy.join(entry.file_name()),
            )?;
        }
    }
    Ok(())
}

/// Put the bundle at `staged`, beside `dest`, in place at `dest`. Returns
/// where whatever was at `dest` is now, if anything was.
///
/// APFS and HFS+ exchange the two in one step, so whoever reads `dest` finds
/// the old bundle or the new one, never part of one and never nothing. On
/// another file system there is a moment between two renames when nothing is
/// there.
pub fn swap_in(staged: &Path, dest: &Path) -> io::Result<Option<PathBuf>> {
    if !exists(dest) {
        std::fs::rename(staged, dest)?;
        return Ok(None);
    }
    match exchange(staged, dest) {
        Ok(()) => Ok(Some(staged.to_path_buf())),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) => {
            swap_in_by_renaming(staged, dest).map(Some)
        }
        Err(e) => Err(e),
    }
}

fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both are NUL-terminated strings that outlive the call.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn swap_in_by_renaming(staged: &Path, dest: &Path) -> io::Result<PathBuf> {
    // `staged` is the old bundle, at its own path, when an install is undone.
    let aside = if staged == old_path(dest) {
        staging_path(dest)
    } else {
        old_path(dest)
    };
    remove_tree(&aside)?;
    std::fs::rename(dest, &aside)?;
    if let Err(e) = std::fs::rename(staged, dest) {
        std::fs::rename(&aside, dest)?;
        return Err(e);
    }
    Ok(aside)
}

/// Undo a bundle's installation: put back the one it replaced, which is at
/// `backup`, or leave nothing at `dest` if it replaced none.
pub fn restore(dest: &Path, backup: Option<&Path>) -> InstallerResult<()> {
    let Some(backup) = backup.filter(|b| exists(b)) else {
        return discard(dest);
    };
    swap_in(backup, dest)
        .and_then(|new| new.map_or(Ok(()), |new| remove_tree(&new)))
        .map_err(|e| InstallerError::DirOp {
            path: dest.to_path_buf(),
            source: e,
        })
}

/// Remove the bundle at `dest`, and what an install or uninstall that was
/// stopped halfway left beside it.
///
/// It is renamed first, so it goes at once for whoever reads it. If it can't
/// be renamed it stays as it is, whole; if it can't all be deleted afterwards,
/// this fails, and running it again deletes the rest.
pub fn discard(dest: &Path) -> InstallerResult<()> {
    let old = old_path(dest);
    remove_tree(&old)
        .and_then(|()| match std::fs::rename(dest, &old) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            renamed => renamed,
        })
        .and_then(|()| remove_tree(&old))
        .and_then(|()| remove_tree(&staging_path(dest)))
        .map_err(|e| InstallerError::DirOp {
            path: dest.to_path_buf(),
            source: e,
        })
}

/// Delete whatever is at `path`: a file, a link but never what it leads to,
/// or a folder and everything in it, in which links are treated the same way.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    let removed = if is_folder(path) {
        match std::fs::remove_dir_all(path) {
            // Only the owner of a read-only folder has to make it writable to
            // empty it; root need not.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && !is_root() => {
                make_folders_writable(path)?;
                std::fs::remove_dir_all(path)
            }
            removed => removed,
        }
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn make_folders_writable(path: &Path) -> io::Result<()> {
    let mut permissions = path.symlink_metadata()?.permissions();
    permissions.set_mode(permissions.mode() | 0o700);
    std::fs::set_permissions(path, permissions)?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            make_folders_writable(&entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    fn bundle(path: &Path, content: &str) {
        std::fs::create_dir_all(path.join("Contents/Resources")).unwrap();
        std::fs::write(path.join("Contents/Info.plist"), content).unwrap();
        std::fs::write(path.join("Contents/Resources/x.drb"), content).unwrap();
    }

    fn content(path: &Path) -> String {
        let read = |p| std::fs::read_to_string(path.join(p)).unwrap();
        let (a, b) = (
            read("Contents/Info.plist"),
            read("Contents/Resources/x.drb"),
        );
        assert_eq!(a, b);
        a
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn neither_end_of_a_staging_name_is_a_bundles() {
        let dest = Path::new("/Library/Services/no.divvun.proofing.se.bundle");
        for path in [staging_path(dest), old_path(dest)] {
            assert_eq!(path.parent(), dest.parent());
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(!name.starts_with("no.divvun."), "{name}");
            assert!(!name.ends_with(".bundle"), "{name}");
        }
    }

    /// Both ways of swapping, and undoing each.
    #[test]
    fn a_swap_keeps_the_old_bundle_and_can_be_undone() {
        type Swap = fn(&Path, &Path) -> io::Result<Option<PathBuf>>;
        let by_renaming: Swap = |staged, dest| swap_in_by_renaming(staged, dest).map(Some);
        for swap in [swap_in as Swap, by_renaming] {
            let tmp = tempfile::tempdir().unwrap();
            let dest = tmp.path().join("x.bundle");
            let staged = staging_path(&dest);
            bundle(&dest, "old");
            bundle(&staged, "new");
            let inode = dest.metadata().unwrap().ino();

            let backup = swap(&staged, &dest).unwrap().unwrap();
            assert_eq!(content(&dest), "new");
            assert_eq!(content(&backup), "old");

            let new = swap(&backup, &dest).unwrap().unwrap();
            assert_eq!(content(&dest), "old");
            assert_eq!(content(&new), "new");
            assert_eq!(dest.metadata().unwrap().ino(), inode, "copied, not moved");

            restore(&dest, Some(&new)).unwrap();
            assert_eq!(content(&dest), "new");
            assert_eq!(names(tmp.path()), ["x.bundle"]);
        }
    }

    /// While bundles are swapped over and over, a reader always finds one.
    #[test]
    fn a_reader_never_finds_the_bundle_missing_during_a_swap() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("x.bundle");
        let staged = staging_path(&dest);
        bundle(&dest, "a");
        bundle(&staged, "b");
        let file = dest.join("Contents/Resources/x.drb");
        let done = AtomicBool::new(false);
        let (reads, missing) = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let (mut reads, mut missing) = (0, 0);
                while !done.load(Ordering::Relaxed) {
                    reads += 1;
                    if !file.exists() {
                        missing += 1;
                    }
                }
                (reads, missing)
            });
            for _ in 0..2000 {
                assert!(swap_in(&staged, &dest).unwrap().is_some());
            }
            done.store(true, Ordering::Relaxed);
            reader.join().unwrap()
        });
        assert!(reads > 0);
        assert_eq!(missing, 0, "of {reads}");
    }

    #[test]
    fn removing_a_bundle_leaves_what_its_links_lead_to() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "keep").unwrap();
        let dest = tmp.path().join("x.bundle");
        bundle(&dest, "x");
        symlink(&outside, dest.join("Contents/folder")).unwrap();
        symlink(outside.join("keep.txt"), dest.join("Contents/file")).unwrap();
        symlink("/nowhere", dest.join("Contents/dangling")).unwrap();
        discard(&dest).unwrap();
        assert_eq!(names(tmp.path()), ["outside"]);
        assert_eq!(names(&outside), ["keep.txt"]);

        // The bundle's own path may have become a link.
        symlink(&outside, &dest).unwrap();
        discard(&dest).unwrap();
        assert_eq!(names(tmp.path()), ["outside"]);
        assert_eq!(names(&outside), ["keep.txt"]);
    }

    #[test]
    fn removing_a_bundle_empties_read_only_folders_and_finishes_an_earlier_try() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("x.bundle");
        for path in [dest.clone(), staging_path(&dest), old_path(&dest)] {
            bundle(&path, "x");
            for dir in ["Contents/Resources", "Contents"] {
                std::fs::set_permissions(path.join(dir), std::fs::Permissions::from_mode(0o555))
                    .unwrap();
            }
        }
        discard(&dest).unwrap();
        assert!(names(tmp.path()).is_empty());
        discard(&dest).unwrap();
    }

    #[test]
    fn a_copy_with_something_missing_is_noticed() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, dest) = (tmp.path().join("x.bundle"), tmp.path().join("copy"));
        bundle(&source, "x");
        std::os::unix::fs::symlink("/nowhere", source.join("Contents/dangling")).unwrap();
        copy(&source, &dest).unwrap();
        let check = || check_copy(&source, &source.metadata().unwrap(), &dest);
        check().unwrap();

        let file = dest.join("Contents/Resources/x.drb");
        std::fs::write(&file, "").unwrap();
        assert!(check().is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(check().is_err());
        std::fs::remove_dir(dest.join("Contents/Resources")).unwrap();
        assert!(check().is_err());
    }
}
