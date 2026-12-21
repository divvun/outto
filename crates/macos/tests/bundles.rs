//! Bundles, `[[files]]` with `bundle = true`, installed, updated and
//! uninstalled for real, in a temporary folder that is also `$HOME`, so that
//! the records go there too.

#![cfg(target_os = "macos")]

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use outto_core::callbacks::{InstallOptions, NoOpCallbacks};
use outto_core::error::{InstallerError, InstallerResult};
use outto_macos::{Config, install, uninstall_package};
use serde_json::Value;

const ID: &str = "no.divvun.proofing.xx";
const BUNDLE: &str = "no.divvun.proofing.xx.bundle";
/// A command that fails after everything is in place.
const FAIL: &str =
    "[[run]]\nphase = \"after_install\"\ncommand = \"/usr/bin/false\"\nrequired = true\n";

static HOME: Mutex<()> = Mutex::new(());

/// A temporary folder that `$HOME` names while this lives.
struct Mac {
    root: PathBuf,
    old_home: Option<std::ffi::OsString>,
    _tmp: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for Mac {
    fn drop(&mut self) {
        match self.old_home.take() {
            // SAFETY: every test here holds the lock while it lives.
            Some(home) => unsafe { std::env::set_var("HOME", home) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

impl Mac {
    /// Another package's bundle is already in the folder the tests install to.
    fn new() -> Self {
        let lock = HOME.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let old_home = std::env::var_os("HOME");
        // SAFETY: as above.
        unsafe { std::env::set_var("HOME", &root) };
        let mac = Self {
            root,
            old_home,
            _tmp: tmp,
            _lock: lock,
        };
        std::fs::create_dir_all(mac.services().join("no.divvun.proofing.yy.bundle")).unwrap();
        mac
    }

    fn services(&self) -> PathBuf {
        self.root.join("Services")
    }

    fn bundle(&self) -> PathBuf {
        self.services().join(BUNDLE)
    }

    fn records(&self) -> PathBuf {
        self.root.join("Library/no.divvun.install/packages")
    }

    fn manifest(&self) -> PathBuf {
        self.records().join(ID).join("manifest.json")
    }

    /// The installer's payload: a bundle in which every file says `version`,
    /// and an uninstaller that does.
    fn payload(&self, version: &str) -> PathBuf {
        let payload = self.root.join(format!("payload-{version}"));
        if payload.exists() {
            return payload;
        }
        let contents = payload.join(BUNDLE).join("Contents");
        std::fs::create_dir_all(contents.join("Resources")).unwrap();
        for file in ["Info.plist", "Resources/xx.drb", "tool"] {
            std::fs::write(contents.join(file), version).unwrap();
        }
        std::fs::set_permissions(
            contents.join("tool"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("Resources/xx.drb", contents.join("current")).unwrap();
        std::fs::create_dir_all(payload.join("uninstall.app")).unwrap();
        std::fs::write(payload.join("uninstall.app/version"), version).unwrap();
        payload
    }

    /// Install `version` as the proofing installers do: the bundle is also
    /// the install directory. `settings` goes on its `[[files]]` entry and
    /// `rest` after it.
    fn install(&self, version: &str, settings: &str, rest: &str) -> InstallerResult<()> {
        self.install_files(
            version,
            &format!(
                "[[files]]\nsource = \"{BUNDLE}\"\ndest = \"{}\"\nbundle = true\n{settings}\n{rest}",
                self.services().display()
            ),
        )
    }

    fn install_files(&self, version: &str, files: &str) -> InstallerResult<()> {
        let payload = self.payload(version);
        let config = Config::from_toml(&format!(
            "[package]\nid = \"{ID}\"\nname = \"XX\"\nversion = \"{version}\"\n\n{files}"
        ))?;
        let options = InstallOptions {
            uninstall_exe: Some(payload.join("uninstall.app")),
            source_dir: payload,
            install_dir: Some(self.bundle()),
            selected_components: None,
            close_apps: true,
        };
        install(&config, &options, &NoOpCallbacks)
    }

    fn uninstall(&self) -> InstallerResult<()> {
        uninstall_package(&self.bundle(), ID, &NoOpCallbacks)
    }

    /// Everything of `version` is in place and nothing of any other is: the
    /// bundle, the record and the uninstaller.
    #[track_caller]
    fn assert_installed(&self, version: &str) {
        self.assert_bundle(version);
        let record = self.records().join(ID);
        assert_eq!(names(&self.records()), [ID]);
        assert_eq!(
            names(&record),
            ["manifest.json", "receipt.json", "uninstall.app"]
        );
        assert_eq!(read(&record.join("uninstall.app/version")), version);
        assert_eq!(json(&record.join("receipt.json"))["version"], version);
        let manifest = json(&self.manifest());
        assert_eq!(manifest["package_version"], version);
        for action in manifest["actions"].as_array().unwrap() {
            assert!(
                action.get("backup").is_none_or(Value::is_null),
                "{manifest}"
            );
        }
    }

    #[track_caller]
    fn assert_bundle(&self, version: &str) {
        assert_eq!(
            names(&self.services()),
            [BUNDLE, "no.divvun.proofing.yy.bundle"]
        );
        let contents = self.bundle().join("Contents");
        assert_eq!(
            names(&contents),
            ["Info.plist", "Resources", "current", "tool"]
        );
        for file in ["Info.plist", "Resources/xx.drb", "tool"] {
            assert_eq!(read(&contents.join(file)), version, "{file}");
        }
        assert_eq!(
            contents.join("current").read_link().unwrap(),
            Path::new("Resources/xx.drb")
        );
        let mode = contents.join("tool").metadata().unwrap().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    /// Nothing of the package is left, nor of outto, and the other package's
    /// bundle is.
    #[track_caller]
    fn assert_nothing_left(&self) {
        assert_eq!(names(&self.services()), ["no.divvun.proofing.yy.bundle"]);
        assert!(!self.root.join("Library/no.divvun.install").exists());
    }

    /// Make the record what outto wrote before it told bundles from files.
    /// The bundle was then a file like any other, and the install directory,
    /// which was made first, is on record too.
    fn age_record(&self) {
        let mut manifest = json(&self.manifest());
        let actions = manifest["actions"].as_array_mut().unwrap();
        for action in actions.iter_mut() {
            action.as_object_mut().unwrap().remove("bundle");
        }
        actions.insert(
            0,
            serde_json::json!({ "type": "DirectoryCreated", "path": self.bundle() }),
        );
        std::fs::write(self.manifest(), manifest.to_string()).unwrap();
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn installing_updating_and_uninstalling() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    mac.assert_installed("1.0.0");
    mac.uninstall().unwrap();
    mac.assert_nothing_left();

    mac.install("1.0.0", "", "").unwrap();
    mac.install("2.0.0", "", "").unwrap();
    mac.assert_installed("2.0.0");
    mac.install("2.0.0", "", "").unwrap();
    mac.assert_installed("2.0.0");
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
}

#[test]
fn a_failed_first_install_leaves_nothing() {
    let mac = Mac::new();
    assert!(mac.install("1.0.0", "", FAIL).is_err());
    mac.assert_nothing_left();
}

/// A step after the bundle fails: the same old bundle is back, not a copy.
#[test]
fn a_failed_update_puts_the_old_bundle_back() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    let inode = mac.bundle().metadata().unwrap().ino();
    let error = mac.install("2.0.0", "", FAIL).unwrap_err();
    assert!(
        !matches!(error, InstallerError::RollbackFailed { .. }),
        "{error}"
    );
    mac.assert_installed("1.0.0");
    assert_eq!(mac.bundle().metadata().unwrap().ino(), inode);
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
}

/// A volume of its own for the bundle, too small for another copy of it, so
/// that the update runs out of space. `ditto` says nothing of it.
#[test]
fn an_update_on_a_full_disk_leaves_the_old_bundle() {
    for format in ["APFS", "HFS+"] {
        let mac = Mac::new();
        let volume = mac.root.join("volume");
        std::fs::create_dir(&volume).unwrap();
        let Some(_volume) = Volume::attach(&mac.root, &volume, format) else {
            eprintln!("no {format} disk image; skipping");
            continue;
        };
        std::fs::remove_dir_all(mac.services()).unwrap();
        std::fs::create_dir_all(volume.join("Services/no.divvun.proofing.yy.bundle")).unwrap();
        symlink(volume.join("Services"), mac.services()).unwrap();
        for (version, size) in [("1.0.0", 1 << 20), ("2.0.0", 60 << 20)] {
            // Not all the same, so that nothing can store it in less space.
            let big: Vec<u8> = (0..size / 4u32).flat_map(|i| i.to_le_bytes()).collect();
            let contents = mac.payload(version).join(BUNDLE).join("Contents");
            std::fs::write(contents.join("Resources/big"), big).unwrap();
        }
        mac.install("1.0.0", "", "").unwrap();
        mac.assert_installed("1.0.0");
        let error = mac.install("2.0.0", "", "").unwrap_err();
        mac.assert_installed("1.0.0");
        assert!(error.to_string().contains("ditto"), "{error}");
        // Not for want of support for exchanging folders on the volume.
        assert!(mac.install("1.0.0", "", FAIL).is_err());
        mac.assert_installed("1.0.0");
        mac.uninstall().unwrap();
        mac.assert_nothing_left();
    }
}

/// A 40 MB disk image attached at a folder until this goes.
struct Volume(PathBuf);

impl Volume {
    fn attach(dir: &Path, at: &Path, format: &str) -> Option<Self> {
        let image = dir.join("volume.dmg");
        let hdiutil = |args: &[&std::ffi::OsStr]| {
            std::process::Command::new("hdiutil")
                .args(args)
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let created = hdiutil(&[
            "create".as_ref(),
            "-size".as_ref(),
            "40m".as_ref(),
            "-fs".as_ref(),
            format.as_ref(),
            "-volname".as_ref(),
            "outto-test".as_ref(),
            image.as_ref(),
        ]);
        (created
            && hdiutil(&[
                "attach".as_ref(),
                image.as_ref(),
                "-nobrowse".as_ref(),
                "-mountpoint".as_ref(),
                at.as_ref(),
            ]))
        .then(|| Self(at.to_path_buf()))
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&self.0)
            .stdout(std::process::Stdio::null())
            .status();
    }
}

/// The new bundle can't be read whole.
#[test]
fn an_update_that_cannot_be_copied_leaves_the_old_bundle() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    let unreadable = mac
        .payload("2.0.0")
        .join(BUNDLE)
        .join("Contents/Resources/xx.drb");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0)).unwrap();
    if std::fs::read(&unreadable).is_ok() {
        return; // root reads everything
    }
    assert!(mac.install("2.0.0", "", "").is_err());
    mac.assert_installed("1.0.0");
}

/// Everything is installed but its record can't be saved, so nothing could
/// uninstall it.
#[test]
fn an_update_whose_record_cannot_be_saved_is_undone() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    let writable = |mode| {
        std::fs::set_permissions(mac.records(), std::fs::Permissions::from_mode(mode)).unwrap()
    };
    writable(0o555);
    let result = mac.install("2.0.0", "", "");
    let still_writable = std::fs::create_dir(mac.records().join("x")).is_ok();
    writable(0o755);
    if still_writable {
        return; // root writes everywhere
    }
    assert!(result.is_err());
    mac.assert_installed("1.0.0");

    // Its uninstaller is part of it.
    std::fs::remove_dir_all(mac.payload("2.0.0").join("uninstall.app")).unwrap();
    assert!(mac.install("2.0.0", "", "").is_err());
    mac.assert_installed("1.0.0");
}

/// Whoever reads the bundle's path during installs and updates finds nothing
/// or a whole bundle, and once there is one, always one.
#[test]
fn a_reader_only_ever_finds_a_whole_bundle() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mac = Mac::new();
    for version in ["1.0.0", "2.0.0"] {
        let resources = mac.payload(version).join(BUNDLE).join("Contents/Resources");
        for i in 0..200 {
            std::fs::write(resources.join(format!("{i}")), vec![0u8; 4096]).unwrap();
        }
    }
    let bundle = mac.bundle();
    let done = AtomicBool::new(false);
    let seen = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let (mut whole, mut problems) = (0, Vec::new());
            while !done.load(Ordering::Relaxed) {
                let last = bundle.join("Contents/Resources/199").exists();
                match (bundle.exists(), last) {
                    (_, true) => whole += 1,
                    (true, false) if !bundle.join("Contents/Resources/199").exists() => {
                        problems.push("part of a bundle")
                    }
                    (false, false) if whole > 0 => problems.push("no bundle"),
                    _ => {}
                }
            }
            (whole, problems)
        });
        let results: Vec<_> = (0..10)
            .map(|i| mac.install(["1.0.0", "2.0.0"][i % 2], "", ""))
            .collect();
        done.store(true, Ordering::Relaxed);
        results.into_iter().for_each(|r| r.unwrap());
        reader.join().unwrap()
    });
    assert!(seen.0 > 0);
    assert!(seen.1.is_empty(), "{:?}", seen.1);
}

/// What an install that was killed left beside the bundle goes.
#[test]
fn leftovers_of_a_stopped_install_are_removed() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    let leave = || {
        for name in ["outto-new", "outto-old"] {
            let left = mac.services().join(format!(".{BUNDLE}.{name}/Contents"));
            std::fs::create_dir_all(left).unwrap();
        }
    };
    leave();
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
    std::fs::create_dir_all(mac.services().join(format!(".{BUNDLE}.outto-new/Contents"))).unwrap();
    mac.install("1.0.0", "", "").unwrap();
    mac.assert_installed("1.0.0");
}

/// outto used to record a bundle as if it were a file, and could then not
/// uninstall it. Installing over one, and uninstalling one, both work now.
#[test]
fn installs_by_the_outto_that_could_not_uninstall_bundles() {
    let mac = Mac::new();
    mac.install("1.0.0", "", "").unwrap();
    mac.age_record();
    mac.uninstall().unwrap();
    mac.assert_nothing_left();

    mac.install("1.0.0", "", "").unwrap();
    mac.age_record();
    assert!(mac.install("2.0.0", "", FAIL).is_err());
    mac.assert_installed("1.0.0");
    mac.install("2.0.0", "", "").unwrap();
    mac.assert_installed("2.0.0");
    mac.uninstall().unwrap();
    mac.assert_nothing_left();

    // An update that no longer has the bundle removes it.
    mac.install("1.0.0", "", "").unwrap();
    mac.age_record();
    let renamed = "dest_name = \"no.divvun.proofing.zz.bundle\"";
    mac.install("2.0.0", renamed, "").unwrap();
    assert_eq!(
        names(&mac.services()),
        [
            "no.divvun.proofing.yy.bundle",
            "no.divvun.proofing.zz.bundle"
        ]
    );
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
}

#[test]
fn links_out_of_the_bundle_are_not_followed() {
    let mac = Mac::new();
    let outside = mac.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep").unwrap();
    let link = || symlink(&outside, mac.bundle().join("Contents/outside")).unwrap();

    mac.install("1.0.0", "", "").unwrap();
    link();
    mac.install("2.0.0", "", "").unwrap();
    mac.assert_installed("2.0.0");
    link();
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
    assert_eq!(names(&outside), ["keep.txt"]);

    // The bundle moved elsewhere, with a link in its place.
    mac.install("1.0.0", "", "").unwrap();
    let moved = mac.root.join("moved");
    std::fs::rename(mac.bundle(), &moved).unwrap();
    symlink(&moved, mac.bundle()).unwrap();
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
    assert_eq!(read(&moved.join("Contents/tool")), "1.0.0");
}

#[test]
fn preserve_on_uninstall_keeps_the_bundle() {
    let mac = Mac::new();
    mac.install("1.0.0", "preserve_on_uninstall = true", "")
        .unwrap();
    mac.uninstall().unwrap();
    mac.assert_bundle("1.0.0");
    assert!(!mac.root.join("Library/no.divvun.install").exists());

    // A failed install is undone all the same.
    std::fs::remove_dir_all(mac.bundle()).unwrap();
    assert!(
        mac.install("1.0.0", "preserve_on_uninstall = true", FAIL)
            .is_err()
    );
    mac.assert_nothing_left();
}

/// `overwrite = "never"` keeps what is there, a bundle as well as a file, and
/// the package goes on owning what it installed.
#[test]
fn overwrite_never_keeps_what_is_there() {
    let mac = Mac::new();
    let kept = mac.root.join("kept");
    let files = format!(
        "[[files]]\nsource = \"{BUNDLE}/Contents/tool\"\ndest = \"{}\"\noverwrite = \"never\"\n",
        kept.display()
    );
    let never = "overwrite = \"never\"";
    mac.install("1.0.0", never, &files).unwrap();
    mac.install("2.0.0", never, &files).unwrap();
    mac.assert_bundle("1.0.0");
    assert_eq!(read(&kept.join("tool")), "1.0.0");
    mac.install("2.0.0", never, &files).unwrap();
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
    assert!(!kept.exists());

    // Not the package's own, so uninstall leaves it.
    std::fs::create_dir(mac.bundle()).unwrap();
    std::fs::write(mac.bundle().join("mine"), "").unwrap();
    mac.install("1.0.0", never, "").unwrap();
    mac.uninstall().unwrap();
    assert_eq!(names(&mac.bundle()), ["mine"]);
}

#[test]
fn only_if_dest_exists_and_delete_after_install() {
    let mac = Mac::new();
    mac.install("1.0.0", "only_if_dest_exists = true", "")
        .unwrap();
    assert!(!mac.bundle().exists());
    mac.uninstall().unwrap();
    mac.install("1.0.0", "delete_after_install = true", "")
        .unwrap();
    mac.assert_installed("1.0.0");
    assert!(!mac.payload("1.0.0").join(BUNDLE).exists());
}

/// What `[[dirs]]` says of a folder in the bundle holds for each new one, and
/// does not make the bundle's folder before the bundle is there.
#[test]
fn dirs_in_a_bundle_apply_to_the_new_one() {
    let mac = Mac::new();
    let resources = mac.bundle().join("Contents/Resources");
    let dirs = format!(
        "[[dirs]]\npath = \"{}\"\npermissions = \"700\"\n",
        resources.display()
    );
    let absent = format!(
        "[[run]]\nphase = \"before_install\"\ncommand = \"/bin/sh\"\narguments = '-c \"test ! -e {}\"'\nrequired = true\n",
        mac.bundle().display()
    );
    mac.install("1.0.0", "", &format!("{dirs}\n{absent}"))
        .unwrap();
    for version in ["1.0.0", "2.0.0"] {
        mac.install(version, "", &dirs).unwrap();
        mac.assert_installed(version);
        let mode = resources.metadata().unwrap().mode();
        assert_eq!(mode & 0o777, 0o700, "{version}");
    }
    mac.uninstall().unwrap();
    mac.assert_nothing_left();
}

/// An empty folder goes with the package unless its entry says to keep it, and
/// with a failed install even then.
#[test]
fn preserve_on_uninstall_keeps_a_folder() {
    let mac = Mac::new();
    let (kept, gone) = (mac.root.join("kept"), mac.root.join("gone"));
    let dirs = format!(
        "[[dirs]]\npath = \"{}\"\npreserve_on_uninstall = true\n\n[[dirs]]\npath = \"{}\"\n",
        kept.display(),
        gone.display()
    );
    assert!(
        mac.install("1.0.0", "", &format!("{dirs}\n{FAIL}"))
            .is_err()
    );
    assert!(!kept.exists() && !gone.exists());
    mac.install("1.0.0", "", &dirs).unwrap();
    mac.install("2.0.0", "", &dirs).unwrap();
    mac.uninstall().unwrap();
    assert!(kept.exists() && !gone.exists());
}

/// A package that installed a folder's files one by one and then the folder
/// as a bundle, and the other way round, removes none of its own new files.
#[test]
fn a_folder_of_files_can_become_a_bundle_and_back() {
    let mac = Mac::new();
    let files = format!(
        "[[files]]\nsource = \"{BUNDLE}/Contents/*\"\ndest = \"#{{app}}/Contents\"\noverwrite = \"always\"\n\n\
         [[files]]\nsource = \"{BUNDLE}/Contents/Resources/*\"\ndest = \"#{{app}}/Contents/Resources\"\noverwrite = \"always\"\n"
    );
    mac.install_files("1.0.0", &files).unwrap();
    mac.install("2.0.0", "", "").unwrap();
    mac.assert_installed("2.0.0");
    mac.install_files("3.0.0", &files).unwrap();
    for file in ["Info.plist", "Resources/xx.drb", "tool"] {
        assert_eq!(read(&mac.bundle().join("Contents").join(file)), "3.0.0");
    }
}
