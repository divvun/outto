//! Making sure that what root runs is what the user gave their password to.
//!
//! An installer opened from the Finder runs as the user, and so does every
//! other program of theirs, which can change whatever the user can: the
//! installer in Downloads, and what it unpacked in the user's temporary
//! folder. So root must not run or copy anything from there, unless it has
//! checked it where nobody else can change it any more.
//!
//! As it starts, an installer therefore notes the SHA-256 of its program and
//! of its payload ([`pin`]). What launchd then runs as root is macOS's own
//! `/bin/sh`, with [`BOOTSTRAP`] and the two sums in its arguments, out of
//! anyone's reach: it copies both files into a new folder of root's, checks
//! that they are what was noted, and runs that copy. The copy unpacks its own
//! payload, in that folder, and the user's files are not looked at again.
//!
//! The uninstaller of a package installed for everyone is in a folder only
//! root can change to begin with, so it runs from there, once that is found
//! to be so ([`only_root_can_change`]).

use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use outto_core::error::{InstallerError, InstallerResult};

use crate::elevation::is_root;

/// Where [`BOOTSTRAP`] makes its folder. Anyone may make one there, but not
/// remove or rename another's, and a restart empties it.
const SHARED_TMP: &str = "/private/tmp";

/// [`BOOTSTRAP`]'s exit status when a file is not the one noted.
pub(crate) const CHANGED: i32 = 99;
/// And when it could not make its folder or copy the files.
pub(crate) const NOT_COPIED: i32 = 98;

/// Arguments: the folder to make its own in, the program, its SHA-256, the
/// payload, its SHA-256, and then the program's own arguments.
///
/// `cat` rather than `cp`, so that the copies are root's from the start and
/// get nothing of the originals but their contents.
const BOOTSTRAP: &str = r#"
umask 077
dir=$(/usr/bin/mktemp -d "$1/no.divvun.outto.XXXXXXXX") || exit 98
trap '/bin/rm -rf "$dir"' EXIT
/bin/mkdir -p "$dir/Contents/MacOS" "$dir/Contents/Resources" "$dir/tmp" || exit 98
take() {
    /bin/cat "$1" > "$2" || exit 98
    sum=$(/usr/bin/openssl dgst -sha256 -r "$2") || exit 98
    [ "${sum%% *}" = "$3" ] || exit 99
}
take "$2" "$dir/Contents/MacOS/installer" "$3"
take "$4" "$dir/Contents/Resources/payload.box" "$5"
/bin/chmod 700 "$dir/Contents/MacOS/installer" || exit 98
shift 5
TMPDIR="$dir/tmp/"
export TMPDIR
"$dir/Contents/MacOS/installer" "$@"
exit $?
"#;

/// An installer's program and payload, as they were when it started.
#[derive(Debug)]
pub struct Pinned {
    program: PathBuf,
    program_sum: String,
    payload: PathBuf,
    payload_sum: String,
}

static PINNED: OnceLock<Pinned> = OnceLock::new();

/// Note what this installer's `program` and `payload` are, for root to run
/// nothing else, and give the path of the payload noted.
///
/// They are copied into `dir`, a temporary folder, first: a root job may not
/// read the user's Downloads. That the user can change the copies does not
/// matter, since root checks its own.
pub fn pin(program: &Path, payload: &Path, dir: &Path) -> io::Result<PathBuf> {
    let pinned = Pinned::new(program, payload, dir)?;
    Ok(PINNED.get_or_init(|| pinned).payload.clone())
}

impl Pinned {
    fn new(program: &Path, payload: &Path, dir: &Path) -> io::Result<Self> {
        let copy = |from: &Path, name: &str| {
            let to = dir.join(name);
            std::fs::copy(from, &to)?;
            sha256(&to).map(|sum| (to, sum))
        };
        let (program, program_sum) = copy(program, "installer")?;
        let (payload, payload_sum) = copy(payload, "payload.box")?;
        Ok(Self {
            program,
            program_sum,
            payload,
            payload_sum,
        })
    }

    /// The command that checks and runs the installer with `args`, making its
    /// folder in `tmp`.
    pub(crate) fn command(&self, tmp: &str, args: &[String]) -> InstallerResult<Vec<String>> {
        let mut command: Vec<String> = ["/bin/sh", "-c", BOOTSTRAP, "outto", tmp]
            .map(str::to_string)
            .into();
        for (path, sum) in [
            (&self.program, &self.program_sum),
            (&self.payload, &self.payload_sum),
        ] {
            command.push(utf8(path)?);
            command.push(sum.clone());
        }
        command.extend_from_slice(args);
        Ok(command)
    }
}

/// With the same program the bootstrap checks it with.
fn sha256(path: &Path) -> io::Result<String> {
    let output = Command::new("/usr/bin/openssl")
        .args(["dgst", "-sha256", "-r"])
        .arg(path)
        .output()?;
    let sum: String = String::from_utf8_lossy(&output.stdout)
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    if !output.status.success() || sum.len() != 64 {
        return Err(io::Error::other(format!(
            "openssl gave no SHA-256 of {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(sum)
}

/// What to have launchd run as root for this program to run there with
/// `args`: the installer as [`pin`] noted it, or this program itself where
/// nobody but root can change it.
pub(crate) fn root_command(args: &[String]) -> InstallerResult<Vec<String>> {
    if let Some(pinned) = PINNED.get() {
        return pinned.command(SHARED_TMP, args);
    }
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| InstallerError::Other(format!("can't locate current exe: {e}")))?;
    if !only_root_can_change(&exe) {
        return Err(InstallerError::ElevationRequired(format!(
            "{} could be changed by other programs before it runs as root. Run it with sudo, or, \
             if it is a package's uninstaller, install the package again first",
            exe.display()
        )));
    }
    let mut command = vec![utf8(&exe)?];
    command.extend_from_slice(args);
    Ok(command)
}

/// Whether `path`, and every folder it is in, is root's and neither it nor
/// anything in between can be replaced by anyone else: they are not writable
/// by others, or, like `/private/tmp`, let others change only what is theirs.
pub fn only_root_can_change(path: &Path) -> bool {
    const STICKY: u32 = 0o1000;
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    path.ancestors().all(|p| {
        p.symlink_metadata().is_ok_and(|m| {
            m.uid() == 0 && (m.mode() & 0o022 == 0 || m.is_dir() && m.mode() & STICKY != 0)
        })
    })
}

/// A new temporary folder, which nobody but this process's user can read or
/// change. `$TMPDIR` may name a folder of someone else's when root runs, with
/// `sudo` for one, who could then put another in the place of the new one.
pub fn temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let tmp = std::env::temp_dir();
    let tmp = if !is_root() || only_root_can_change(&tmp) {
        tmp
    } else {
        SHARED_TMP.into()
    };
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(PermissionsExt::from_mode(0o700))
        .tempdir_in(tmp)?;
    Ok(dir.keep())
}

pub(crate) fn utf8(path: &Path) -> InstallerResult<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| InstallerError::Other(format!("non-UTF-8 path: {}", path.display())))
}

/// All of it but that the folder is root's, which takes root to see.
#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::symlink;
    use std::process::Child;

    use super::*;

    /// A pinned stand-in for an installer. It appends what it is run with to
    /// `trace`, waits until `go` is there, appends its payload, says so in the
    /// progress file if it gets one, and exits with its first argument.
    pub(crate) struct Installer {
        pub(crate) root: tempfile::TempDir,
        pub(crate) pinned: Pinned,
    }

    impl Installer {
        pub(crate) fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let at = |name| root.path().join(name);
            for dir in ["app", "staged", "tmp"] {
                std::fs::create_dir(at(dir)).unwrap();
            }
            let program = format!(
                "#!/bin/sh\n\
                 dir=$(dirname \"$0\")/../..\n\
                 {{ echo \"args: $*\"; echo \"mode: $(/usr/bin/stat -f %Lp \"$dir\")\"\n\
                 [ \"$TMPDIR\" -ef \"$dir/tmp\" ] && echo 'own TMPDIR'; }} >> '{root}/trace'\n\
                 while [ ! -e '{root}/go' ]; do sleep 0.05; done\n\
                 cat \"$dir/Contents/Resources/payload.box\" >> '{root}/trace'\n\
                 [ \"$2\" = --progress-file ] && cat '{root}/events' >> \"$3\"\n\
                 exit \"$1\"\n",
                root = root.path().display()
            );
            std::fs::write(at("app/installer"), program).unwrap();
            let events = [
                r#"{"type":"log","level":"info","message":"hello"}"#,
                r#"{"type":"finished","ok":true}"#,
            ];
            std::fs::write(at("events"), events.join("\n") + "\n").unwrap();
            std::fs::write(at("app/payload.box"), "the payload\n").unwrap();
            let pinned =
                Pinned::new(&at("app/installer"), &at("app/payload.box"), &at("staged")).unwrap();
            Self { root, pinned }
        }

        pub(crate) fn at(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        fn start(&self) -> Child {
            let args = ["7", "two words", "$(id)"].map(str::to_string);
            let tmp = self.at("tmp");
            let command = self.pinned.command(tmp.to_str().unwrap(), &args).unwrap();
            Command::new(&command[0])
                .args(&command[1..])
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        }

        fn trace(&self) -> String {
            std::fs::read_to_string(self.at("trace")).unwrap_or_default()
        }

        #[track_caller]
        fn assert_refused(&self, why: i32) {
            std::fs::write(self.at("go"), "").unwrap();
            assert_eq!(self.start().wait().unwrap().code(), Some(why));
            assert_eq!(self.trace(), "", "it ran");
            assert_eq!(std::fs::read_dir(self.at("tmp")).unwrap().count(), 0);
        }
    }

    /// Whatever happens to the user's copies while it runs, it goes on with
    /// its own, in a folder of its own that is gone afterwards.
    #[test]
    fn runs_the_copy_it_checked_and_nothing_of_the_users() {
        let installer = Installer::new();
        let mut child = installer.start();
        while installer.trace().lines().count() < 3 {
            assert!(child.try_wait().unwrap().is_none(), "{}", installer.trace());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for path in ["app", "staged"] {
            for file in ["installer", "payload.box"] {
                std::fs::write(installer.at(path).join(file), "changed\n").unwrap();
            }
        }
        std::fs::write(installer.at("go"), "").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7));
        assert_eq!(
            installer.trace(),
            "args: 7 two words $(id)\nmode: 700\nown TMPDIR\nthe payload\n"
        );
        assert_eq!(std::fs::read_dir(installer.at("tmp")).unwrap().count(), 0);
    }

    #[test]
    fn refuses_a_program_or_payload_changed_since_it_started() {
        for file in ["installer", "payload.box"] {
            let installer = Installer::new();
            let staged = installer.at("staged").join(file);
            let mut content = std::fs::read(&staged).unwrap();
            content.push(b'\n');
            std::fs::write(&staged, content).unwrap();
            installer.assert_refused(CHANGED);

            let installer = Installer::new();
            let staged = installer.at("staged").join(file);
            std::fs::remove_file(&staged).unwrap();
            symlink("/etc/hosts", &staged).unwrap();
            installer.assert_refused(CHANGED);

            let installer = Installer::new();
            std::fs::remove_file(installer.at("staged").join(file)).unwrap();
            installer.assert_refused(NOT_COPIED);
        }
    }

    #[test]
    fn only_roots_own_files_in_roots_own_folders_are_trusted() {
        for path in ["/usr/bin/true", "/bin/sh", "/private/tmp", "/tmp"] {
            assert!(only_root_can_change(Path::new(path)), "{path}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let mine = tmp.path().join("mine");
        std::fs::write(&mine, "").unwrap();
        std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o555)).unwrap();
        let link = tmp.path().join("link");
        symlink("/usr/bin/true", &link).unwrap();
        if !is_root() {
            assert!(!only_root_can_change(&mine));
        }
        assert!(only_root_can_change(&link), "what it leads to is what runs");
        assert!(!only_root_can_change(&tmp.path().join("missing")));
        // This test program is the user's, and nothing is pinned.
        if !is_root() {
            let error = root_command(&[]).unwrap_err().to_string();
            assert!(error.contains("sudo"), "{error}");
        }
    }

    #[test]
    fn temporary_folders_are_private() {
        let dir = temp_dir("outto-test-").unwrap();
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        std::fs::remove_dir(dir).unwrap();
    }
}
