//! Platform-neutral framework shared by `outto-windows` and `outto-macos`.
//!
//! Owns: config parsing, the install-manifest data types, the rollback
//! framework (dispatching OS-specific variants through the `PlatformRollback`
//! trait), neutral action primitives (file copy, directory create, command
//! execution, signing, prerequisite framework), the `.box` archive packer,
//! and the `InstallerCallbacks` trait that hosts implement.
//!
//! The per-OS install/uninstall pipelines live in their respective crates
//! (`outto-windows`, `outto-macos`) and are selected by binaries via `cfg`.

pub mod actions;
pub mod archive;
pub mod callbacks;
pub mod config;
pub mod error;
pub mod exit;
pub mod handed_over;
pub mod logfile;
pub mod manifest;
pub mod progress;
#[cfg(windows)]
pub mod system_program;

/// The version of this outto build: CI's full build version
/// (`0.1.0-dev.20261020T143317Z+build.12`) when it set `OUTTO_BUILD_VERSION`,
/// else the crate version.
pub const VERSION: &str = env!("OUTTO_VERSION");

pub use callbacks::{
    ExistingInstall, InstallOptions, InstallerCallbacks, LogLevel, NoOpCallbacks, Prompt,
    PromptResponse,
};
pub use config::Config;
pub use config::{Architecture, ComponentEntry, OverwritePolicy, Privileges, UpgradePolicy};
pub use error::{ErrorAction, InstallerError, InstallerResult};
pub use exit::{ExitCode, Failure};
pub use manifest::rollback::{RollbackAction, rollback_actions};
pub use manifest::{CoreAction, InstallManifest};
