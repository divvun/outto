//! Locate and extract the installer's embedded `.box` payload.
//!
//! - **Windows**: the `.outto` PE section of the installer `.exe`.
//! - **macOS**: `Contents/Resources/payload.box` next to the installer's
//!   Mach-O binary. Stored as a plain file rather than a Mach-O segment so
//!   codesign can cover it via `--deep` without any Mach-O surgery.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::bridge::Config;

/// Everything lives in a temporary directory registered with
/// [`crate::cleanup`], so it survives for the whole GUI session and is removed
/// when the process exits.
pub struct ExtractedPayload {
    pub config: Config,
    pub source_dir: PathBuf,
    pub license_text: Option<String>,
    /// `None` when this process only asks for the password: the one root
    /// runs unpacks the payload itself, and `source_dir` has the license only.
    pub uninstall_exe: Option<PathBuf>,
}

/// Obtain a `.box` file on disk for the current process to read, or `None`
/// if there's no embedded payload (running as a standalone CLI, for example).
///
/// Windows: the `.outto` PE section, written to a `.box` in `scratch`.
/// macOS: `Contents/Resources/payload.box`, or the copy of it that root will
/// have to find unchanged ([`outto_macos::trust::pin`]).
#[cfg(windows)]
fn locate_box(scratch: &Path) -> io::Result<Option<PathBuf>> {
    let Some(payload) = crate::pe::own_section(".outto") else {
        return Ok(None);
    };
    let tmp = scratch.join("payload.box");
    fs::write(&tmp, payload)?;
    Ok(Some(tmp))
}

#[cfg(target_os = "macos")]
fn locate_box(scratch: &Path) -> io::Result<Option<PathBuf>> {
    let exe_path = std::env::current_exe()?;
    // Contents/MacOS/<exe> → Contents/Resources/payload.box
    let Some(contents) = exe_path.parent().and_then(|p| p.parent()) else {
        return Ok(None);
    };
    let candidate = contents.join("Resources/payload.box");
    if !candidate.exists() {
        return Ok(None);
    }
    if outto_macos::elevation::is_root() {
        return Ok(Some(candidate));
    }
    outto_macos::trust::pin(&exe_path, &candidate, scratch).map(Some)
}

/// A folder to unpack the payload in that no other program can change if
/// this process is elevated.
fn temp_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    return outto_macos::trust::temp_dir("outto-");
    #[cfg(windows)]
    return outto_windows::private_dir::create("setup-");
}

/// Whether installing always means running this installer again as root,
/// whatever is chosen in it.
fn root_installs(config: &Config) -> bool {
    #[cfg(target_os = "macos")]
    return config.privileges.auto_elevate
        && config.privileges.required == outto_macos::config::RequiredPrivileges::Admin
        && !outto_macos::elevation::is_root();
    #[cfg(windows)]
    {
        let _ = config;
        false
    }
}

/// Extract the embedded payload from the current executable, if any.
pub fn extract_embedded_payload() -> Result<Option<ExtractedPayload>, Box<dyn std::error::Error>> {
    use outto_core::archive::{extract_files, extract_payload, find_extracted_uninstaller};

    let temp_dir = temp_dir()?;
    crate::cleanup::register(temp_dir.clone());

    let Some(box_path) = locate_box(&temp_dir)? else {
        return Ok(None);
    };

    let extract_dir = temp_dir.join("contents");
    fs::create_dir_all(&extract_dir)?;
    let failed = |e: io::Error| format!("Failed to extract payload: {e}");

    extract_files(&box_path, &extract_dir, &[Path::new("outto.toml")]).map_err(failed)?;
    let config_path = extract_dir.join("outto.toml");
    if !config_path.exists() {
        return Err("Embedded payload does not contain outto.toml".into());
    }
    let config = Config::from_file(&config_path)
        .map_err(|e| format!("Failed to parse embedded config: {e}"))?;

    let source_dir = extract_dir.join("source");
    let uninstall_exe = if root_installs(&config) {
        if let Some(license) = &config.package.license_file {
            let license = Path::new("source").join(license);
            extract_files(&box_path, &extract_dir, &[&license]).map_err(failed)?;
        }
        None
    } else {
        extract_payload(&box_path, &extract_dir).map_err(failed)?;
        let uninstaller = find_extracted_uninstaller(&extract_dir)
            .ok_or("Embedded payload does not contain an uninstaller")?;
        Some(uninstaller)
    };

    let license_text = config
        .package
        .license_file
        .as_ref()
        .and_then(|license| fs::read_to_string(source_dir.join(license)).ok());

    Ok(Some(ExtractedPayload {
        config,
        source_dir,
        license_text,
        uninstall_exe,
    }))
}
