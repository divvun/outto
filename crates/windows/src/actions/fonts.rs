use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::System::Registry::REG_SZ;

use crate::actions::registry;
use crate::manifest::Action;
use crate::previous_file::{self, PreviousFile};
use outto_core::callbacks::{InstallerCallbacks, LogLevel};
use outto_core::config::FontEntry;
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::manifest::InstallManifest;

/// The folder fonts are in, and the key that lists them.
struct Place {
    dir: PathBuf,
    root: &'static str,
    key: &'static str,
}

impl Place {
    fn machine() -> InstallerResult<Self> {
        Ok(Self {
            dir: outto_core::system_program::windows_dir()?.join("Fonts"),
            root: "HKLM",
            key: r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        })
    }
}

fn value_name(font_name: &str) -> String {
    format!("{font_name} (TrueType)")
}

pub fn install_font(
    entry: &FontEntry,
    source_dir: &Path,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    install_font_in(&Place::machine()?, entry, source_dir, manifest, callbacks)
}

fn install_font_in(
    place: &Place,
    entry: &FontEntry,
    source_dir: &Path,
    manifest: &mut InstallManifest<Action>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let source_path = source_dir.join(&entry.source);
    let font_name = source_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let file_name = source_path
        .file_name()
        .ok_or_else(|| InstallerError::Font {
            file: entry.source.clone(),
            message: "no filename".into(),
        })?;

    callbacks.on_log(LogLevel::Info, &format!("Fonts: installing {}", font_name));

    let dest_path = place.dir.join(file_name);
    let value_name = value_name(&font_name);

    // Before anything is written, so that a failed install puts back the font
    // it was to replace.
    manifest.record(Action::FontInstalled {
        file: dest_path.clone(),
        font_name: font_name.clone(),
        previous: PreviousFile::read(&dest_path)?,
        previous_value: registry::read_value(place.root, place.key, &value_name)?,
    });

    fs::copy(&source_path, &dest_path).map_err(|e| InstallerError::Font {
        file: entry.source.clone(),
        message: format!("failed to copy to fonts dir: {e}"),
    })?;

    register_font(&dest_path)?;
    let file_name = file_name.to_string_lossy();
    let data: Vec<u8> = to_wide(&file_name)
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let value = registry::Value { kind: REG_SZ, data };
    registry::restore_value(place.root, place.key, &value_name, Some(&value))
}

/// Undo [`install_font`] for a failed install: the font that was there, and
/// what the registry said of it, or neither.
pub fn restore_font(
    file: &Path,
    font_name: &str,
    previous: Option<&PreviousFile>,
    previous_value: Option<&registry::Value>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    restore_font_in(
        &Place::machine()?,
        file,
        font_name,
        previous,
        previous_value,
        callbacks,
    )
}

fn restore_font_in(
    place: &Place,
    file: &Path,
    font_name: &str,
    previous: Option<&PreviousFile>,
    previous_value: Option<&registry::Value>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    registry::restore_value(
        place.root,
        place.key,
        &value_name(font_name),
        previous_value,
    )?;
    unregister_font(file);
    previous_file::restore(file, previous, callbacks)?;
    if previous.is_some() {
        // Windows loads it when it starts, whatever this says.
        if let Err(e) = register_font(file) {
            callbacks.on_log(LogLevel::Warn, &format!("Fonts: {e}"));
        }
    } else {
        broadcast_font_change();
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn register_font(font_path: &Path) -> InstallerResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::AddFontResourceW;

    let path_wide: Vec<u16> = OsStr::new(font_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let result = unsafe { AddFontResourceW(path_wide.as_ptr()) };
    if result == 0 {
        return Err(InstallerError::Font {
            file: font_path.to_string_lossy().into(),
            message: "AddFontResourceW returned 0".into(),
        });
    }

    broadcast_font_change();
    Ok(())
}

fn broadcast_font_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_FONTCHANGE,
            0,
            0,
            SMTO_ABORTIFHUNG,
            5000,
            std::ptr::null_mut(),
        );
    }
}

fn unregister_font(font_path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::RemoveFontResourceW;

    let path_wide: Vec<u16> = font_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe { RemoveFontResourceW(path_wide.as_ptr()) };
}

pub fn uninstall_font(font_path: &Path, font_name: &str) -> InstallerResult<()> {
    let place = Place::machine()?;
    unregister_font(font_path);
    let _ = registry::delete_value(place.root, place.key, &value_name(font_name));
    let _ = fs::remove_file(font_path);
    broadcast_font_change();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use outto_core::callbacks::NoOpCallbacks;

    /// Neither font is one Windows can load, so the new one fails to install
    /// once it is in the place of the old one.
    #[test]
    fn a_font_that_fails_to_install_leaves_what_was_there() {
        let dir = std::env::temp_dir().join(format!("outto_test_fonts_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let source = dir.join("source");
        let key = r"Software\OuttoTest_fonts";
        let place = Place {
            dir: dir.join("fonts"),
            root: "HKCU",
            key,
        };
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&place.dir).unwrap();
        let _ = registry::delete_key("HKCU", key);
        let value = registry::Value {
            kind: REG_SZ,
            data: b"x\0.\0f\0\0\0".to_vec(),
        };
        registry::restore_value("HKCU", key, "Old (TrueType)", Some(&value)).unwrap();
        fs::write(place.dir.join("Old.ttf"), "the old font").unwrap();

        for (name, file, listed) in [
            ("Old", Some("the old font"), Some(value)),
            ("New", None, None),
        ] {
            fs::write(source.join(format!("{name}.ttf")), "the new font").unwrap();
            let entry = FontEntry {
                source: format!("{name}.ttf"),
                component: None,
            };
            let mut manifest = InstallManifest::new("t", "T", "1", &dir, vec![]);
            let error = install_font_in(&place, &entry, &source, &mut manifest, &NoOpCallbacks)
                .unwrap_err();
            assert!(error.to_string().contains("AddFontResourceW"), "{error}");
            let font = place.dir.join(format!("{name}.ttf"));
            assert_eq!(fs::read_to_string(&font).unwrap(), "the new font");

            let [
                Action::FontInstalled {
                    file: installed,
                    font_name,
                    previous,
                    previous_value,
                },
            ] = manifest.actions.as_slice()
            else {
                panic!("{:?}", manifest.actions);
            };
            assert_eq!(installed, &font);
            restore_font_in(
                &place,
                installed,
                font_name,
                previous.as_ref(),
                previous_value.as_ref(),
                &NoOpCallbacks,
            )
            .unwrap();
            assert_eq!(fs::read_to_string(&font).ok().as_deref(), file);
            assert_eq!(
                registry::read_value("HKCU", key, &format!("{name} (TrueType)")).unwrap(),
                listed
            );
        }

        registry::delete_key("HKCU", key).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
