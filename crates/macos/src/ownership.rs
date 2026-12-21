//! Who owns what an install that runs as root puts on the machine.
//!
//! Every user's programs, and root's, load what is in folders such as
//! `/Library/Services`, so nobody but an administrator may be able to change
//! it: there it is root's and wheel's, and writable by no one else. Two things
//! would leave it to the user who ran the installer. One opened from the
//! Finder unpacks its payload before it asks for administrator rights, and
//! `ditto` keeps owners; and a file written over another keeps that one's.
//!
//! A manifest that wants something else says so with the `owner` or
//! `permissions` of a `[[dirs]]` entry, or changes it in a `[[run]]` command.
//! What goes in someone's home folder is left as it is.

use std::io;
use std::os::unix::fs::{PermissionsExt, lchown};
use std::path::Path;

use outto_core::error::{InstallerError, InstallerResult};

use crate::elevation::is_root;

const ROOT: u32 = 0;
const WHEEL: u32 = 0;

/// Give `path`, itself only, to root if this runs as root and it is not in a
/// home folder.
pub fn secure(path: &Path) -> InstallerResult<()> {
    if !applies(path) {
        return Ok(());
    }
    own(path, ROOT, WHEEL).map_err(|e| failed(path, e))
}

/// [`secure`], for `path` and everything in it.
pub fn secure_tree(path: &Path) -> InstallerResult<()> {
    if !applies(path) {
        return Ok(());
    }
    own_tree(path, ROOT, WHEEL).map_err(|e| failed(path, e))
}

fn failed(path: &Path, source: io::Error) -> InstallerError {
    InstallerError::FileOp {
        path: path.to_path_buf(),
        source,
    }
}

fn applies(path: &Path) -> bool {
    is_root() && !in_a_home(path, std::env::var_os("HOME").as_ref().map(Path::new))
}

/// Whether `path` is in `home`, which an elevated install takes over from the
/// user who started it, or in anyone else's home folder.
fn in_a_home(path: &Path, home: Option<&Path>) -> bool {
    // A job without a home of its own may have `/`.
    let home = home.filter(|h| h.is_absolute() && h.parent().is_some());
    path.starts_with("/Users") || home.is_some_and(|home| path.starts_with(home))
}

fn own_tree(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    own(path, uid, gid)?;
    if path.symlink_metadata()?.is_dir() {
        for entry in std::fs::read_dir(path)? {
            own_tree(&entry?.path(), uid, gid)?;
        }
    }
    Ok(())
}

/// Give `path` to `uid` and `gid`, writable by `uid` alone. A link is given
/// away itself, never what it leads to.
fn own(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    lchown(path, Some(uid), Some(gid))?;
    let meta = path.symlink_metadata()?;
    let mode = meta.permissions().mode();
    if !meta.is_symlink() && mode & 0o022 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & !0o022))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;

    #[test]
    fn home_folders_are_told_from_system_folders() {
        let home = Some(Path::new("/Volumes/Homes/ola"));
        for path in [
            "/Users/kari/Library/Services/x.bundle",
            "/Volumes/Homes/ola/Applications/X.app",
        ] {
            assert!(in_a_home(Path::new(path), home), "{path}");
        }
        for path in [
            "/Library/Services/x.bundle",
            "/Applications/X.app",
            "/usr/local/pahkat/pahkat",
            "/Volumes/Homes/olaf/x",
        ] {
            assert!(!in_a_home(Path::new(path), home), "{path}");
        }
        for home in [None, Some(Path::new("/")), Some(Path::new(""))] {
            assert!(!in_a_home(Path::new("/Library/x"), home), "{home:?}");
        }
    }

    /// Without being root, everything but the new owner can be seen.
    #[test]
    fn others_lose_write_access_to_everything_but_what_links_lead_to() {
        let tmp = tempfile::tempdir().unwrap();
        let mode = |p: &Path| p.metadata().unwrap().mode() & 0o7777;
        let chmod = |p: &Path, mode| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, "").unwrap();
        chmod(&outside, 0o666);
        let bundle = tmp.path().join("x.bundle");
        let (folder, tool, data) = (
            bundle.join("Contents"),
            bundle.join("Contents/tool"),
            bundle.join("Contents/data"),
        );
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&tool, "").unwrap();
        std::fs::write(&data, "").unwrap();
        chmod(&tool, 0o775);
        chmod(&data, 0o644);
        chmod(&folder, 0o777);
        symlink(&outside, folder.join("link")).unwrap();
        symlink("/nowhere", folder.join("dangling")).unwrap();

        let meta = bundle.metadata().unwrap();
        own_tree(&bundle, meta.uid(), meta.gid()).unwrap();
        assert_eq!(
            [&folder, &tool, &data, &outside].map(|p| mode(p)),
            [0o755, 0o755, 0o644, 0o666]
        );

        chmod(&folder, 0o777);
        chmod(&tool, 0o777);
        own(&folder, meta.uid(), meta.gid()).unwrap();
        assert_eq!([&folder, &tool].map(|p| mode(p)), [0o755, 0o777]);
    }
}
