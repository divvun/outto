//! Build and read `.box` archives that carry the staged source tree,
//! the `outto.toml` config, and an optional uninstaller.
//!
//! The Windows CLI embeds the output of [`pack_payload`] as a PE section;
//! the macOS chain does the same with a Mach-O section inside its `.app`
//! bundle. Both sides share this packer.
//!
//! The uninstaller is either a single file (Windows) or a directory tree
//! (macOS `.app`). Whatever it is called on disk, the packer stores it under a
//! fixed name at the archive root — [`UNINSTALL_EXE`] for a file,
//! [`UNINSTALL_APP`] for a directory — and [`find_extracted_uninstaller`] is
//! the one place that looks it up again, so the two sides can't drift apart.
//!
//! Symlinks are kept as symlinks in macOS bundles only, whose code signatures
//! cover them: a versioned framework is made of them. Elsewhere, and always on
//! Windows, what a link leads to is packed in its place. [`extract_payload`]
//! restores them. An installer extracts its payload with the outto it was made
//! by, so an older one never meets a link; it would refuse the archive, which
//! says in its header that it has some, rather than leave them out.

use std::io;
use std::path::{Component, Path, PathBuf};

use box_format::sync::{BoxReader, BoxWriter};
use box_format::{BoxPath, Compression, CompressionConfig, ExtractOptions, HashMap, Record};

/// Attributes to record for a packed file or directory.
///
/// Without this every entry was inserted with an empty attribute map, so no
/// `unix.mode` was stored and everything extracted as 0644 — silently stripping
/// the executable bit off anything the payload ships. That broke two things at
/// once on macOS: a payload binary invoked by a `[[run]]` hook (the hook fails,
/// usually invisibly, because it runs in the elevated child) and the extracted
/// uninstaller, which could never be launched.
///
/// Ownership is deliberately not recorded: the build agent's uid/gid mean
/// nothing on the target machine. box only stores a mode when it differs from
/// the default, so this adds bytes only for entries that actually need it.
fn attrs_for(path: &Path) -> HashMap<String, Vec<u8>> {
    match std::fs::metadata(path) {
        Ok(meta) => box_format::fs::metadata_to_attrs(&meta, true, false),
        Err(_) => HashMap::new(),
    }
}

/// Archive name of a single-file (Windows) uninstaller.
pub const UNINSTALL_EXE: &str = "uninstall.exe";
/// Archive name of a bundle (macOS) uninstaller.
pub const UNINSTALL_APP: &str = "uninstall.app";
/// Names older packers used for a single-file uninstaller: they kept the
/// source file name, so payloads built from `outto-uninstall.exe` carry it
/// under that name. Still accepted when extracting.
pub const LEGACY_UNINSTALL_EXE_NAMES: &[&str] = &["outto-uninstall.exe"];

/// The fixed archive name an uninstaller at `path` is stored under.
pub fn uninstaller_archive_name(path: &Path) -> &'static str {
    if path.is_dir() {
        UNINSTALL_APP
    } else {
        UNINSTALL_EXE
    }
}

/// Find the uninstaller in an extracted payload rooted at `extract_dir`:
/// [`UNINSTALL_EXE`], then any of [`LEGACY_UNINSTALL_EXE_NAMES`], then
/// [`UNINSTALL_APP`].
pub fn find_extracted_uninstaller(extract_dir: &Path) -> Option<PathBuf> {
    std::iter::once(UNINSTALL_EXE)
        .chain(LEGACY_UNINSTALL_EXE_NAMES.iter().copied())
        .map(|name| extract_dir.join(name))
        .find(|p| p.is_file())
        .or_else(|| {
            let app = extract_dir.join(UNINSTALL_APP);
            app.is_dir().then_some(app)
        })
}

/// Pack the config + staged source dir + uninstaller into a zstd-compressed
/// `.box` archive at `output_box`.
///
/// Archive layout:
/// - `outto.toml` at the root
/// - `uninstall.exe` at the root, OR `uninstall.app/**` subtree
/// - `source/**` — the entire staged source tree
///
/// `bundles` are the folders in `source_dir`, relative to it, that are
/// installed whole, so whose symlinks are packed as such.
///
/// An installer without an uninstaller registers nothing that can remove it,
/// so a missing `uninstall_path` is an error rather than a silent omission.
pub fn pack_payload(
    config_path: &Path,
    source_dir: &Path,
    output_box: &Path,
    uninstall_path: &Path,
    bundles: &[&Path],
) -> io::Result<()> {
    if !uninstall_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("uninstaller not found: {}", uninstall_path.display()),
        ));
    }

    let mut packer = Packer {
        writer: BoxWriter::create(output_box)?,
        compression: CompressionConfig::new(Compression::Zstd),
    };
    packer.file(config_path, "outto.toml")?;

    let name = uninstaller_archive_name(uninstall_path);
    if uninstall_path.is_dir() {
        packer.tree(uninstall_path, name, &[])?;
    } else {
        packer.file(uninstall_path, name)?;
    }

    let bundles: Vec<PathBuf> = bundles.iter().map(|b| plain(b)).collect();
    packer.tree(source_dir, "source", &bundles)?;

    packer.writer.finish()?;
    Ok(())
}

struct Packer {
    writer: BoxWriter,
    compression: CompressionConfig,
}

impl Packer {
    /// Insert every file and folder in `dir` under `prefix/`, following
    /// links except in `bundles`.
    fn tree(&mut self, dir: &Path, prefix: &str, bundles: &[PathBuf]) -> io::Result<()> {
        let mut entries = walkdir::WalkDir::new(dir).follow_links(true).into_iter();
        while let Some(entry) = entries.next() {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let rel = path.strip_prefix(dir).map_err(io::Error::other)?;
            if bundles.iter().any(|b| b == rel) {
                self.bundle(path, &archive_name(prefix, rel))?;
                if entry.file_type().is_dir() {
                    entries.skip_current_dir();
                }
            } else if rel.as_os_str().is_empty() {
                continue;
            } else if entry.file_type().is_dir() {
                self.folder(path, &archive_name(prefix, rel))?;
            } else if entry.file_type().is_file() {
                self.file(path, &archive_name(prefix, rel))?;
            }
        }
        Ok(())
    }

    /// Insert the bundle at `root` as `name`, links as links. Something that
    /// can't be packed as it is would break the bundle, so it is an error.
    fn bundle(&mut self, root: &Path, name: &str) -> io::Result<()> {
        for entry in walkdir::WalkDir::new(root) {
            let entry = entry.map_err(io::Error::other)?;
            let path = entry.path();
            let rel = path.strip_prefix(root).map_err(io::Error::other)?;
            let name = archive_name(name, rel);
            let kind = entry.file_type();
            if kind.is_dir() {
                self.folder(path, &name)?;
            } else if kind.is_file() {
                self.file(path, &name)?;
            } else if kind.is_symlink() {
                let target = std::fs::read_link(path)?;
                let target = target
                    .to_str()
                    .ok_or_else(|| refused(path, &target, "is not UTF-8"))?;
                check_link(rel, Path::new(target)).map_err(|why| refused(path, target, why))?;
                self.writer
                    .external_link(box_path(&name)?, target, HashMap::new())?;
            } else {
                return Err(refused(path, "", "is neither a file, a folder nor a link"));
            }
        }
        Ok(())
    }

    fn folder(&mut self, path: &Path, name: &str) -> io::Result<()> {
        self.writer.mkdir_all(box_path(name)?, attrs_for(path))
    }

    fn file(&mut self, path: &Path, name: &str) -> io::Result<()> {
        let box_path = box_path(name)?;
        if let Some(parent) = box_path.parent().map(|p| p.into_owned()) {
            self.writer.mkdir_all(parent, HashMap::new())?;
        }
        self.writer
            .insert_file(&self.compression, path, box_path, attrs_for(path))?;
        Ok(())
    }
}

/// `prefix/rel`, or `prefix` for the root of a tree.
fn archive_name(prefix: &str, rel: &Path) -> String {
    if rel.as_os_str().is_empty() {
        return prefix.to_string();
    }
    format!("{prefix}/{}", rel.to_string_lossy().replace('\\', "/"))
}

fn box_path(name: &str) -> io::Result<BoxPath<'static>> {
    BoxPath::new(name)
        .map(BoxPath::into_owned)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn refused(path: &Path, target: impl AsRef<Path>, why: &str) -> io::Error {
    let target = target.as_ref();
    let leads = if target.as_os_str().is_empty() {
        String::new()
    } else {
        format!(" -> {}", target.display())
    };
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}{leads} {why}", path.display()),
    )
}

/// Whether the symlink at `link`, relative to the folder it has to stay in,
/// may lead to `target`; if not, why.
///
/// `..` may only come first. The folders a link is in are folders, so there
/// it goes up exactly one each time; after a name, which may be another link,
/// it could go up from anywhere. Since every other link in the folder keeps to
/// this too, none leads out of it, whatever they go through.
fn check_link(link: &Path, target: &Path) -> Result<(), &'static str> {
    let folders = link.components().count().saturating_sub(1);
    let mut up = 0;
    let mut named = false;
    for component in target.components() {
        match component {
            Component::Normal(_) => named = true,
            Component::CurDir => {}
            Component::ParentDir if !named => up += 1,
            Component::ParentDir => return Err("has .. after a name"),
            Component::RootDir | Component::Prefix(_) => return Err("is an absolute link"),
        }
    }
    if up > folders {
        return Err("leads out of its bundle");
    }
    Ok(())
}

/// Extract the payload at `box_path` into `dest`, a new folder.
///
/// Nothing in the archive is trusted to keep to `dest`. The links are made
/// last, when there is nothing left to write through them, and one that
/// [`check_link`] refuses fails the extraction, as does a file that is not
/// what was packed.
pub fn extract_payload(box_path: &Path, dest: &Path) -> io::Result<()> {
    extract(box_path, dest, |_| true)
}

/// Extract only `files`, paths in the archive, those of them it has.
pub fn extract_files(box_path: &Path, dest: &Path, files: &[&Path]) -> io::Result<()> {
    let files: Vec<PathBuf> = files.iter().map(|f| plain(f)).collect();
    extract(box_path, dest, |path| files.iter().any(|f| f == path))
}

/// `path` without `.` components, which archive paths don't have.
fn plain(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| *c != Component::CurDir)
        .collect()
}

fn extract(box_path: &Path, dest: &Path, wanted: impl Fn(&Path) -> bool) -> io::Result<()> {
    let reader = BoxReader::open(box_path).map_err(io::Error::other)?;
    let options = ExtractOptions {
        allow_external_symlinks: cfg!(unix),
        ..ExtractOptions::default()
    };
    let mut folders = Vec::new();
    let mut links = Vec::new();
    for item in reader.metadata().iter() {
        let path = item.path.to_path_buf();
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(refused(&path, "", "is not a path in the payload"));
        }
        if !wanted(&path) {
            continue;
        }
        match item.record {
            Record::Directory(_) => {
                let folder = dest.join(&path);
                std::fs::create_dir_all(&folder)?;
                folders.push((folder, folder_mode(&reader, item.record)));
            }
            Record::File(_) | Record::ChunkedFile(_) => {
                let stats = reader
                    .extract_recursive_with_options(&item.path, dest, options.clone())
                    .map_err(io::Error::other)?;
                if stats.checksum_failures > 0 {
                    return Err(refused(&path, "", "is damaged"));
                }
            }
            Record::ExternalLink(link) => links.push((path, PathBuf::from(link.target.as_ref()))),
            Record::Link(_) => return Err(refused(&path, "", "is a link outto does not make")),
        }
    }
    restore_links_and_modes(dest, &links, &folders)
}

#[cfg(unix)]
fn folder_mode(reader: &BoxReader, folder: &Record<'_>) -> u32 {
    reader.get_mode(folder)
}

/// Windows has no modes, and box-format does not read them there.
#[cfg(not(unix))]
fn folder_mode(_reader: &BoxReader, _folder: &Record<'_>) -> u32 {
    0
}

/// Make `links`, each a path under `dest` and its target, and then give
/// `folders` their modes, which could keep something from being put in them.
#[cfg(unix)]
fn restore_links_and_modes(
    dest: &Path,
    links: &[(PathBuf, PathBuf)],
    folders: &[(PathBuf, u32)],
) -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for (path, target) in links {
        // A link has to stay in the payload's top folder it is in.
        let mut inside = path.components();
        inside.next();
        check_link(inside.as_path(), target).map_err(|why| refused(path, target, why))?;
        symlink(target, dest.join(path))?;
    }
    for (folder, mode) in folders.iter().rev() {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(*mode))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restore_links_and_modes(
    _dest: &Path,
    links: &[(PathBuf, PathBuf)],
    _folders: &[(PathBuf, u32)],
) -> io::Result<()> {
    match links.first() {
        None => Ok(()),
        Some((path, target)) => Err(refused(path, target, "is a link")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn stage(root: &Path) -> (PathBuf, PathBuf) {
        let config = root.join("outto.toml");
        fs::write(&config, "[package]\n").unwrap();
        let source = root.join("src");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("a.txt"), "a").unwrap();
        (config, source)
    }

    fn pack_and_extract(root: &Path, uninstaller: &Path) -> PathBuf {
        let (config, source) = stage(root);
        let out = root.join("payload.box");
        pack_payload(&config, &source, &out, uninstaller, &[]).unwrap();
        let extract = root.join("extract");
        fs::create_dir_all(&extract).unwrap();
        extract_payload(&out, &extract).unwrap();
        extract
    }

    #[test]
    fn exe_uninstaller_is_stored_under_fixed_name() {
        let tmp = tempfile::tempdir().unwrap();
        let uninst = tmp.path().join("outto-uninstall.exe");
        fs::write(&uninst, "MZ").unwrap();

        let extract = pack_and_extract(tmp.path(), &uninst);

        assert!(extract.join(UNINSTALL_EXE).is_file());
        assert!(!extract.join("outto-uninstall.exe").exists());
        assert_eq!(
            find_extracted_uninstaller(&extract),
            Some(extract.join(UNINSTALL_EXE))
        );
    }

    #[test]
    fn app_uninstaller_is_stored_under_fixed_name() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("Something.app");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::write(app.join("Contents/MacOS/Uninstall"), "bin").unwrap();

        let extract = pack_and_extract(tmp.path(), &app);

        assert!(
            extract
                .join("uninstall.app/Contents/MacOS/Uninstall")
                .is_file()
        );
        assert_eq!(
            find_extracted_uninstaller(&extract),
            Some(extract.join(UNINSTALL_APP))
        );
    }

    #[test]
    fn missing_uninstaller_fails_to_pack() {
        let tmp = tempfile::tempdir().unwrap();
        let (config, source) = stage(tmp.path());
        let err = pack_payload(
            &config,
            &source,
            &tmp.path().join("payload.box"),
            &tmp.path().join("outto-uninstall.exe"),
            &[],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn some_files_can_be_extracted_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let (config, source) = stage(tmp.path());
        fs::write(source.join("b.txt"), "b").unwrap();
        let uninstaller = tmp.path().join("outto-uninstall.exe");
        fs::write(&uninstaller, "MZ").unwrap();
        let archive = tmp.path().join("payload.box");
        pack_payload(&config, &source, &archive, &uninstaller, &[]).unwrap();
        let dest = tmp.path().join("extract");
        fs::create_dir(&dest).unwrap();
        let files = ["outto.toml", "source/./a.txt", "source/missing"].map(Path::new);
        extract_files(&archive, &dest, &files).unwrap();
        assert_eq!(fs::read(dest.join("source/a.txt")).unwrap(), b"a");
        assert!(dest.join("outto.toml").exists());
        assert!(!dest.join("source/b.txt").exists());
        assert!(!dest.join(UNINSTALL_EXE).exists());
    }

    #[test]
    fn legacy_payload_name_is_still_found() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("outto-uninstall.exe"), "MZ").unwrap();
        assert_eq!(
            find_extracted_uninstaller(tmp.path()),
            Some(tmp.path().join("outto-uninstall.exe"))
        );
    }

    #[test]
    fn fixed_name_wins_over_legacy_name() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("outto-uninstall.exe"), "MZ").unwrap();
        fs::write(tmp.path().join(UNINSTALL_EXE), "MZ").unwrap();
        assert_eq!(
            find_extracted_uninstaller(tmp.path()),
            Some(tmp.path().join(UNINSTALL_EXE))
        );
    }

    #[test]
    fn no_uninstaller_in_payload() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("source")).unwrap();
        assert_eq!(find_extracted_uninstaller(tmp.path()), None);
    }

    #[cfg(unix)]
    mod links {
        use std::os::unix::fs::{PermissionsExt, symlink};

        use super::*;

        /// `source/<name>.app`, with a versioned framework, which links make.
        fn stage_app(root: &Path, name: &str) -> PathBuf {
            let app = root.join("src").join(name);
            let framework = app.join("Contents/Frameworks/F.framework");
            fs::create_dir_all(framework.join("Versions/A/Resources")).unwrap();
            fs::write(framework.join("Versions/A/F"), "code").unwrap();
            fs::write(framework.join("Versions/A/Resources/Info.plist"), "x").unwrap();
            symlink("A", framework.join("Versions/Current")).unwrap();
            symlink("Versions/Current/F", framework.join("F")).unwrap();
            symlink("Versions/Current/Resources", framework.join("Resources")).unwrap();
            app
        }

        fn pack(root: &Path, bundles: &[&Path]) -> io::Result<PathBuf> {
            let (config, source) = stage(root);
            let uninstaller = root.join("outto-uninstall.exe");
            fs::write(&uninstaller, "MZ").unwrap();
            let out = root.join("payload.box");
            pack_payload(&config, &source, &out, &uninstaller, bundles)?;
            Ok(out)
        }

        fn extract(root: &Path, archive: &Path) -> io::Result<PathBuf> {
            let dest = root.join("extract");
            fs::create_dir(&dest).unwrap();
            extract_payload(archive, &dest).map(|()| dest)
        }

        #[test]
        fn a_bundles_links_are_restored_and_others_are_followed() {
            let tmp = tempfile::tempdir().unwrap();
            stage_app(tmp.path(), "X.app");
            stage_app(tmp.path(), "loose");
            for bundle in ["X.app", "./X.app/"] {
                let _ = fs::remove_file(tmp.path().join("payload.box"));
                let archive = pack(tmp.path(), &[Path::new(bundle)]).unwrap();
                let dest = extract(tmp.path(), &archive).unwrap();
                let framework = |app: &str| {
                    dest.join("source")
                        .join(app)
                        .join("Contents/Frameworks/F.framework")
                };
                for (link, target) in [
                    ("Versions/Current", "A"),
                    ("F", "Versions/Current/F"),
                    ("Resources", "Versions/Current/Resources"),
                ] {
                    let path = framework("X.app").join(link);
                    assert_eq!(path.read_link().unwrap(), Path::new(target));
                    assert!(!framework("loose").join(link).is_symlink());
                }
                for app in ["X.app", "loose"] {
                    assert_eq!(fs::read(framework(app).join("F")).unwrap(), b"code");
                }
                fs::remove_dir_all(dest).unwrap();
            }
        }

        /// What Windows packs, and macOS packages without bundles, is what it
        /// was before links were kept: any outto can extract it.
        #[test]
        fn an_archive_without_bundles_has_no_links() {
            let tmp = tempfile::tempdir().unwrap();
            stage_app(tmp.path(), "X.app");
            let archive = pack(tmp.path(), &[]).unwrap();
            let reader = BoxReader::open(&archive).unwrap();
            assert!(!reader.allow_external_symlinks());
            reader.extract_all(tmp.path().join("old")).unwrap();
            let f = "old/source/X.app/Contents/Frameworks/F.framework/F";
            assert!(!tmp.path().join(f).is_symlink());
            assert_eq!(fs::read(tmp.path().join(f)).unwrap(), b"code");
        }

        /// How outto extracted before: it stops rather than leave links out.
        #[test]
        fn an_older_outto_refuses_an_archive_with_links() {
            let tmp = tempfile::tempdir().unwrap();
            stage_app(tmp.path(), "X.app");
            let archive = pack(tmp.path(), &[Path::new("X.app")]).unwrap();
            let reader = BoxReader::open(&archive).unwrap();
            assert!(reader.extract_all(tmp.path().join("old")).is_err());
        }

        #[test]
        fn links_that_leave_the_bundle_are_not_packed() {
            for (target, why) in [
                ("/usr/lib/x.dylib", "absolute"),
                ("../../other", "out of its bundle"),
                ("Contents/../../../other", ".. after a name"),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let app = stage_app(tmp.path(), "X.app");
                symlink(target, app.join("Contents/link")).unwrap();
                let error = pack(tmp.path(), &[Path::new("X.app")]).unwrap_err();
                let error = error.to_string();
                assert!(error.contains(why) && error.contains(target), "{error}");
            }
            let tmp = tempfile::tempdir().unwrap();
            let app = stage_app(tmp.path(), "X.app");
            symlink("../Contents", app.join("Contents/to-the-root")).unwrap();
            symlink("not-there", app.join("Contents/dangling")).unwrap();
            pack(tmp.path(), &[Path::new("X.app")]).unwrap();
        }

        /// Archives nobody packs with outto: whatever is in them, nothing is
        /// written, and no link leads, outside the folder.
        #[test]
        fn a_hostile_archive_cannot_write_outside_its_folder() {
            let link = |w: &mut BoxWriter, name: &str, target: &str| {
                w.external_link(box_path(name)?, target, HashMap::new())
                    .map(|_| ())
            };
            fn file(w: &mut BoxWriter, name: &str) -> io::Result<()> {
                let compression = CompressionConfig::new(Compression::Stored);
                w.insert(&compression, box_path(name)?, &b"evil"[..], HashMap::new())
                    .map(|_| ())
            }
            type Write = Box<dyn Fn(&mut BoxWriter, &Path) -> io::Result<()>>;
            let mut cases: Vec<(&str, Write)> = Vec::new();
            cases.push((
                "an absolute link",
                Box::new(move |w, outside| {
                    w.mkdir_all(box_path("source")?, HashMap::new())?;
                    link(w, "source/a", outside.to_str().unwrap())
                }),
            ));
            cases.push((
                "a link up",
                Box::new(move |w, _| {
                    w.mkdir_all(box_path("source/a")?, HashMap::new())?;
                    link(w, "source/a/b", "../../../outside")
                }),
            ));
            // On a volume that ignores case, `dir` is the link, and the file
            // in it would go where that leads.
            cases.push((
                "a file through a link",
                Box::new(move |w, outside| {
                    w.mkdir_all(box_path("source")?, HashMap::new())?;
                    link(w, "source/DIR", outside.to_str().unwrap())?;
                    w.mkdir_all(box_path("source/dir")?, HashMap::new())?;
                    file(w, "source/dir/evil")
                }),
            ));
            // Each looks harmless by itself: `up` leads to `source`, and the
            // other's `..` seems to stay below it.
            cases.push((
                "two links",
                Box::new(move |w, _| {
                    w.mkdir_all(box_path("source/a/b")?, HashMap::new())?;
                    link(w, "source/a/b/up", "../..")?;
                    link(w, "source/c", "a/b/up/../../outside")
                }),
            ));
            for (what, write) in cases {
                let tmp = tempfile::tempdir().unwrap();
                let outside = tmp.path().join("outside");
                fs::create_dir(&outside).unwrap();
                let archive = tmp.path().join("payload.box");
                let mut writer = BoxWriter::create(&archive).unwrap();
                write(&mut writer, &outside).unwrap();
                writer.finish().unwrap();
                assert!(extract(tmp.path(), &archive).is_err(), "{what}");
                assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "{what}");
            }
        }

        /// A read-only folder still gets its files, and its mode.
        #[test]
        fn folder_modes_are_restored() {
            let tmp = tempfile::tempdir().unwrap();
            let app = stage_app(tmp.path(), "X.app");
            let mode =
                |p: &Path, mode| fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
            mode(&app.join("Contents/Frameworks"), 0o555);
            let archive = pack(tmp.path(), &[Path::new("X.app")]).unwrap();
            let dest = extract(tmp.path(), &archive).unwrap();
            let folder = dest.join("source/X.app/Contents/Frameworks");
            assert_eq!(
                folder.metadata().unwrap().permissions().mode() & 0o777,
                0o555
            );
            mode(&folder, 0o755);
            mode(&app.join("Contents/Frameworks"), 0o755);
        }

        /// The seal of a signed app covers its frameworks' links.
        #[cfg(target_os = "macos")]
        #[test]
        fn a_signed_app_with_a_versioned_framework_stays_signed() {
            let codesign = |args: &[&str], path: &Path| {
                let output = std::process::Command::new("codesign")
                    .args(args)
                    .arg(path)
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                (output.status.success(), stderr)
            };
            let plist = |name: &str, kind: &str| {
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundleIdentifier</key><string>no.divvun.outto.test.{name}</string>
<key>CFBundlePackageType</key><string>{kind}</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>"#
                )
            };
            let tmp = tempfile::tempdir().unwrap();
            let app = stage_app(tmp.path(), "X.app");
            let framework = app.join("Contents/Frameworks/F.framework");
            fs::copy("/usr/bin/true", framework.join("Versions/A/F")).unwrap();
            fs::write(
                framework.join("Versions/A/Resources/Info.plist"),
                plist("F", "FMWK"),
            )
            .unwrap();
            fs::create_dir(app.join("Contents/MacOS")).unwrap();
            fs::copy("/usr/bin/true", app.join("Contents/MacOS/X")).unwrap();
            fs::write(app.join("Contents/Info.plist"), plist("X", "APPL")).unwrap();
            for path in [&framework, &app] {
                let (signed, error) = codesign(&["--force", "--sign", "-"], path);
                assert!(signed, "{error}");
            }
            let verify = ["--verify", "--deep", "--strict"];
            let (valid, error) = codesign(&verify, &app);
            assert!(valid, "{error}");

            for (bundles, stays_signed) in [(&[Path::new("X.app")][..], true), (&[], false)] {
                let archive = pack(tmp.path(), bundles).unwrap();
                let dest = extract(tmp.path(), &archive).unwrap();
                let (valid, error) = codesign(&verify, &dest.join("source/X.app"));
                assert_eq!(valid, stays_signed, "{error}");
                fs::remove_dir_all(dest).unwrap();
                fs::remove_file(archive).unwrap();
            }
        }
    }
}
