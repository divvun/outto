//! Files that whoever started an elevated installer made for it to write to:
//! its progress file and its log.
//!
//! They are where that user can change them, so the path may by now lead
//! anywhere, to a file of root's for one. An elevated process is told whose
//! they are (`--started-by`), and writes only to what is that user's.

use std::fs::File;
use std::io;
use std::path::Path;

/// Open the file at `path`, which the user with id `owner` made, to append to.
#[cfg(unix)]
pub fn open(path: &Path, owner: u32) -> io::Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = File::options()
        .append(true)
        // Not to wait for a reader should it be a pipe.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    // Of what was opened, whatever the path leads to by now.
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a file of user {owner}'s", path.display()),
        ));
    }
    Ok(file)
}

#[cfg(not(unix))]
pub fn open(_path: &Path, _owner: u32) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;

    #[test]
    fn writes_only_to_a_file_of_the_users() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("progress.jsonl");
        std::fs::write(&path, "one\n").unwrap();
        let me = path.metadata().unwrap().uid();
        open(&path, me).unwrap().write_all(b"two\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");

        assert!(open(&path, me + 1).is_err(), "someone else's");
        let link = tmp.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(open(&link, me).is_err(), "a link");
        assert!(open(tmp.path(), me).is_err(), "a folder");
        let missing = tmp.path().join("missing");
        assert!(open(&missing, me).is_err());
        assert!(!missing.exists(), "created");
    }
}
