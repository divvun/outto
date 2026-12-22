#![cfg(windows)]

//! An update that fails leaves the version it was to replace as it was,
//! whatever it had replaced by then.

use std::collections::BTreeMap;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use outto_core::callbacks::{InstallOptions, InstallerCallbacks, LogLevel, Prompt, PromptResponse};
use outto_core::config::{Config, VariableResolver};
use outto_core::error::{ErrorAction, InstallerError};
use outto_core::manifest::{InstallManifest, rollback_actions};
use outto_core::{NoOpCallbacks, config::types::*};
use outto_windows::actions::{dirs, environment, registry};
use outto_windows::elevation::{get_system_architecture, is_elevated};
use outto_windows::manifest::Action;
use outto_windows::{install, uninstall_package};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ARCHIVE;
use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ};

const ID: &str = "com.test.failed_update";
const KEY: &str = r"Software\OuttoTest_failed_update";
const EXTENSION: &str = ".outto_failed_update";
/// Opens with another program until the second version takes it over.
const OTHER_EXTENSION: &str = ".outto_failed_other";
const PROG_ID: &str = "Outto.FailedUpdate";
const FOLDER: &str = "Outto Failed Update";

/// What a package can change, by name.
type State = BTreeMap<String, String>;

struct Package {
    dir: PathBuf,
}

impl Package {
    fn new() -> Self {
        let dir = std::env::temp_dir().join("outto_test_failed_update");
        let package = Self { dir };
        package.clean();
        std::fs::create_dir_all(&package.dir).unwrap();
        package
    }

    fn clean(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(shortcut().parent().unwrap());
        let _ = registry::delete_tree("HKCU", KEY);
        for key in [EXTENSION, OTHER_EXTENSION, PROG_ID] {
            for root in ["HKCU", "HKLM"] {
                let _ = registry::delete_tree(root, &format!(r"Software\Classes\{key}"));
            }
        }
        for key in ["same_place", "own_folder"] {
            let _ = registry::delete_tree("HKCU", &format!(r"Software\OuttoTest_{key}"));
        }
        for name in [
            "OUTTO_TEST_FU_SET",
            "OUTTO_TEST_FU_LIST",
            "OUTTO_TEST_FU_LESS",
        ] {
            let _ = registry::delete_value("HKCU", "Environment", name);
        }
    }

    fn installed(&self) -> PathBuf {
        self.dir.join("installed")
    }

    /// Two versions that differ in all they install. The second one fails
    /// once all of it is in place.
    fn install(
        &self,
        version: &str,
        callbacks: &dyn InstallerCallbacks,
    ) -> Result<(), InstallerError> {
        let first = version == "1.0.0";
        let pick = |v1, v2| if first { v1 } else { v2 };
        let source = self.dir.join(format!("source-{version}"));
        std::fs::create_dir_all(source.join("special")).unwrap();
        for file in ["plain.txt", "twice.txt", r"special\twice.txt"] {
            std::fs::write(source.join(file), format!("{version} {file}")).unwrap();
        }
        let mut com = "";
        if get_system_architecture() == "x64" {
            let mut server = std::fs::read(com_server()).unwrap();
            if !first {
                // Windows does not look at what follows the last section.
                server.push(0);
            }
            for name in ["same_place.dll", "own_folder.dll"] {
                std::fs::write(source.join(name), &server).unwrap();
            }
            com = r##"
[[files]]
source = "same_place.dll"
dest = "#{app}"
overwrite = "always"

[[files]]
source = "own_folder.dll"
dest = "#{app}/#{package.version}"
overwrite = "always"

[[com]]
file = "#{app}/same_place.dll"
action = "regserver"

[[com]]
file = "#{app}/#{package.version}/own_folder.dll"
action = "regserver"
"##;
        }
        let toml = format!(
            r##"
[package]
id = "{ID}"
name = "Failed Update"
version = "{version}"
privileges = "user"

[[files]]
source = "*.txt"
dest = "#{{app}}"
overwrite = "always"
overwrite_readonly = true
{attribs}

[[files]]
source = "special/twice.txt"
dest = "#{{app}}"
overwrite = "always"
overwrite_readonly = true

[[dirs]]
path = "#{{app}}/data"
permissions = [{{ identity = "*S-1-5-32-545", access = "{access}" }}]
attribs = {{ hidden = {hidden}, not_content_indexed = {hidden} }}

[[registry]]
root = "hkcu"
key = '{KEY}'
uninstall = "remove_key"
values = [
    {{ name = "", type = "string", data = "{version}" }},
    {{ name = "Expand", type = "expand_string", data = '%TEMP%\{version}' }},
    {{ name = "Number", type = "{number}", data = {major} }},
    {{ name = "Large", type = "qword", data = {major} }},
    {{ name = "Bytes", type = "binary", data = "0{major}FF" }},
    {{ name = "Many", type = "multi_string", data = "a\u0000{version}" }},
    {more}
]

[[shortcuts]]
name = "Failed Update"
target = "#{{sys}}/cmd.exe"
arguments = "/c echo {version}"
description = "Version {version}"
location = "start_menu"
subfolder = "{FOLDER}"

[[environment]]
name = "OUTTO_TEST_FU_SET"
value = "{version}"
action = "set"

[[environment]]
name = "OUTTO_TEST_FU_LIST"
value = '#{{app}}\bin'
action = "append"

[[environment]]
name = "OUTTO_TEST_FU_LESS"
value = "part {version}"
action = "remove"

[[associations]]
extension = "{EXTENSION}"
prog_id = "{PROG_ID}"
description = "Version {version}"
command = '"#{{app}}\{version}.exe" "%1"'
{icon}
{other_association}
{com}

[[run]]
phase = "after_install"
command = "cmd"
arguments = "/d /c exit {exit}"
wait = true
show = "hidden"
required = true
"##,
            attribs = pick("attribs = { readonly = true }", ""),
            access = pick("read", "modify"),
            hidden = !first,
            number = pick("dword", "qword"),
            major = pick("1", "2"),
            more = pick("", r#"{ name = "New", type = "string", data = "x" }"#),
            icon = pick("", r##"icon = "#{sys}/shell32.dll,0""##),
            other_association = pick(
                "",
                r#"
[[associations]]
extension = ".outto_failed_other"
prog_id = "Outto.FailedUpdate"
command = "other"
"#,
            ),
            exit = pick("0", "7"),
        );
        let uninstaller = self.dir.join("uninstall.exe");
        std::fs::write(&uninstaller, "MZ").unwrap();
        install(
            &Config::from_toml(&toml).unwrap(),
            &InstallOptions {
                source_dir: source,
                install_dir: Some(self.installed()),
                selected_components: None,
                uninstall_exe: Some(uninstaller),
                close_apps: true,
            },
            callbacks,
        )
    }

    /// Everything the package changes, as it is now.
    fn state(&self) -> State {
        let installed = self.installed();
        let mut state = State::new();
        for folder in folders(&installed) {
            state.insert(format!(r"{}\", folder.display()), "a folder".into());
        }
        for file in files(&installed) {
            // Windows marks whatever is written as not yet backed up.
            let attributes =
                std::fs::metadata(&file).unwrap().file_attributes() & !FILE_ATTRIBUTE_ARCHIVE;
            let contents = std::fs::read(&file).unwrap();
            state.insert(
                file.display().to_string(),
                format!("attributes {attributes:#x}, contents {}", hash(&contents)),
            );
        }
        let data = installed.join("data");
        if data.exists() {
            let attributes = std::fs::metadata(&data).unwrap().file_attributes();
            state.insert("data".into(), format!("{attributes:#x}"));
            for path in [data.clone(), data.join("mine.txt")] {
                state.insert(format!("{} permissions", path.display()), access(&path));
            }
        }
        if let Ok(shortcut) = std::fs::read(shortcut()) {
            state.insert("shortcut".into(), hash(&shortcut));
        }

        let classes = [
            EXTENSION.to_string(),
            OTHER_EXTENSION.to_string(),
            PROG_ID.to_string(),
            format!(r"{PROG_ID}\DefaultIcon"),
            format!(r"{PROG_ID}\shell\open\command"),
        ]
        .map(|key| ("HKCR", key, vec![""]));
        let servers = ["same_place", "own_folder"]
            .map(|name| ("HKCU", format!(r"Software\OuttoTest_{name}"), vec![""]));
        let others = [
            (
                "HKCU",
                KEY.to_string(),
                vec!["", "Expand", "Number", "Large", "Bytes", "Many", "New"],
            ),
            (
                "HKCU",
                "Environment".to_string(),
                vec![
                    "OUTTO_TEST_FU_SET",
                    "OUTTO_TEST_FU_LIST",
                    "OUTTO_TEST_FU_LESS",
                ],
            ),
        ];
        for (root, key, values) in classes.into_iter().chain(servers).chain(others) {
            let exists = registry::key_exists(root, &key).unwrap();
            state.insert(format!(r"{root}\{key}"), exists.to_string());
            for name in values {
                let value = registry::read_value(root, &key, name).unwrap();
                state.insert(format!(r"{root}\{key}\{name} value"), format!("{value:?}"));
            }
        }
        state
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        self.clean();
    }
}

fn shortcut() -> PathBuf {
    let resolver = outto_windows::paths::with_windows_env(VariableResolver::new());
    PathBuf::from(resolver.get_variable("startmenu").unwrap())
        .join(FOLDER)
        .join("Failed Update.lnk")
}

/// `examples/com_server.rs`, which `cargo test` builds too, but not when it is
/// given `--test`.
fn com_server() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.ancestors()
        .map(|dir| dir.join("examples").join("com_server.dll"))
        .find(|server| server.is_file())
        .expect("com_server.dll is missing: build it with cargo build --examples")
}

fn hash(contents: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    contents.hash(&mut hasher);
    format!("{} bytes, {:x}", contents.len(), hasher.finish())
}

/// The package's folders, but for outto's own.
fn folders(dir: &Path) -> Vec<PathBuf> {
    let mut folders = vec![dir.to_path_buf()];
    for path in entries(dir) {
        if path.is_dir() && !path.ends_with(".outto") {
            folders.extend(self::folders(&path));
        }
    }
    folders
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let files = folders(dir).into_iter().flat_map(|dir| entries(&dir));
    files.filter(|path| path.is_file()).collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten();
    entries.map(|entry| entry.unwrap().path()).collect()
}

/// Who may do what with `path`. Whether Windows has marked it as having
/// inherited (`AI`) says nothing of that.
fn access(path: &Path) -> String {
    let sddl = dirs::permissions(path).unwrap();
    sddl.replacen("D:AI", "D:", 1).replacen("D:PAI", "D:P", 1)
}

/// Looks at everything when the install has failed, before it is undone.
struct AtFailure<'a> {
    package: &'a Package,
    state: Mutex<Option<State>>,
    logs: Mutex<Vec<String>>,
}

impl InstallerCallbacks for AtFailure<'_> {
    fn on_progress(&self, _phase: &str, _current: u64, _total: u64) {}
    fn on_prompt(&self, _prompt: Prompt) -> PromptResponse {
        PromptResponse::Yes
    }
    fn on_log(&self, _level: LogLevel, message: &str) {
        if message.starts_with("Installation failed") {
            *self.state.lock().unwrap() = Some(self.package.state());
        }
        self.logs.lock().unwrap().push(message.to_string());
    }
    fn on_error(&self, _error: &InstallerError) -> ErrorAction {
        ErrorAction::Abort
    }
}

fn value(kind: u32, text: &str) -> registry::Value {
    registry::Value {
        kind,
        data: format!("{text}\0")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect(),
    }
}

#[test]
fn a_failed_update_leaves_everything_as_it_was() {
    let package = Package::new();
    // Through HKCR, anyone may write to the classes a user has, but only an
    // administrator may make new ones.
    let mut classes = vec![
        (EXTENSION.to_string(), "Mine"),
        (OTHER_EXTENSION.to_string(), ""),
        (PROG_ID.to_string(), "Mine"),
    ];
    if !is_elevated() {
        for key in [r"shell\open\command", "DefaultIcon"] {
            classes.push((format!(r"{PROG_ID}\{key}"), "Mine"));
        }
    }
    for (key, name) in classes {
        let key = format!(r"Software\Classes\{key}");
        let other = value(REG_SZ, "Other.Program");
        registry::restore_value("HKCU", &key, name, Some(&other)).unwrap();
    }

    package.install("1.0.0", &NoOpCallbacks).unwrap();
    // Lists that others have put something in too, with a type of their own.
    let bin = package.installed().join("bin");
    for (name, list) in [
        (
            "OUTTO_TEST_FU_LIST",
            format!("%TEMP%;{};last", bin.display()),
        ),
        ("OUTTO_TEST_FU_LESS", "%TEMP%;part 2.0.0;last".to_string()),
    ] {
        let list = value(REG_EXPAND_SZ, &list);
        registry::restore_value("HKCU", "Environment", name, Some(&list)).unwrap();
    }
    // Someone's own file, and permissions someone has given one of ours.
    let data = package.installed().join("data");
    std::fs::write(data.join("mine.txt"), "mine").unwrap();
    let plain = package.installed().join("plain.txt");
    dirs::restore_permissions(&plain, "D:P(A;;FA;;;WD)").unwrap();
    let permissions = access(&plain);

    let before = package.state();
    let callbacks = AtFailure {
        package: &package,
        state: Mutex::default(),
        logs: Mutex::default(),
    };
    let result = package.install("2.0.0", &callbacks);
    let logs = callbacks.logs.into_inner().unwrap().join("\n");
    // Anything else would say that not all could be undone.
    assert!(
        matches!(result, Err(InstallerError::CommandExec { .. })),
        "{result:?}\n{logs}"
    );

    // The update had changed everything but which keys and folders there are,
    // someone's file, what is in the folder of the version before, and what
    // both versions say of one extension.
    let at_failure = callbacks.state.into_inner().unwrap().unwrap();
    let unchanged: Vec<&String> = before
        .iter()
        .filter(|(name, was)| at_failure.get(*name) == Some(*was))
        .map(|(name, _)| name)
        .filter(|name| !name.starts_with("HK") || name.ends_with(" value"))
        .filter(|name| !name.ends_with('\\') && !name.contains(EXTENSION))
        .filter(|name| !name.ends_with(r"\mine.txt") && !name.ends_with(r"1.0.0\own_folder.dll"))
        .collect();
    assert!(unchanged.is_empty(), "{unchanged:?}\n{logs}");

    let after = package.state();
    let differs: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| (name, before.get(name), after.get(name)))
        .collect();
    assert!(differs.is_empty(), "{differs:#?}\n{logs}");
    assert_eq!(access(&plain), permissions);

    std::fs::remove_file(data.join("mine.txt")).unwrap();
    uninstall_package(&package.installed(), ID, &NoOpCallbacks).unwrap();
    assert!(files(&package.installed()).is_empty());
    assert!(!shortcut().exists());
}

/// A `[[run]]` command, or anything else, can add to a list while an install
/// runs. Undoing the install does not take that away.
#[test]
fn undoing_a_change_to_a_list_keeps_what_others_added() {
    let name = "OUTTO_TEST_FU_SHARED";
    let set = |text| {
        registry::restore_value("HKCU", "Environment", name, Some(&value(REG_SZ, text))).unwrap();
    };
    let resolver = VariableResolver::new();
    for (action, at_failure, undone) in [
        (EnvAction::Append, "ours;a;ours;b", "ours;a;b"),
        (EnvAction::Prepend, "ours;ours;a;b", "ours;a;b"),
        (EnvAction::Remove, "a;b", "a;b;ours"),
        (EnvAction::Set, "ours;b", "ours;a"),
    ] {
        set("ours;a");
        let mut manifest =
            InstallManifest::<Action>::new("t", "T", "1", Path::new(r"C:\t"), vec![]);
        let entry = EnvironmentEntry {
            name: name.to_string(),
            value: "ours".to_string(),
            scope: EnvScope::User,
            action,
            component: None,
        };
        environment::apply_env_entry(&entry, &resolver, &mut manifest, &NoOpCallbacks).unwrap();
        set(at_failure);
        rollback_actions(&manifest.actions, &NoOpCallbacks, true).unwrap();
        let now = registry::read_value("HKCU", "Environment", name).unwrap();
        assert_eq!(now.unwrap().text(), undone, "{:?}", entry.action);
    }
    registry::delete_value("HKCU", "Environment", name).unwrap();
}

/// The file could not be written over, so the old one is still there, and a
/// program has it open: it is neither moved nor deleted.
#[test]
fn undoing_a_replacement_at_the_restart_leaves_the_file() {
    let dir = std::env::temp_dir().join("outto_test_fu_in_use");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join("a.dll");
    std::fs::write(&dest, "old").unwrap();
    let action = Action::FileCopied {
        dest: dest.clone(),
        backup: None,
        preserve_on_uninstall: false,
        uninst_remove_readonly: false,
        uninst_restart_delete: false,
        restart_replace: true,
    };
    rollback_actions(&[action], &NoOpCallbacks, true).unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "old");
    std::fs::remove_dir_all(&dir).unwrap();
}
