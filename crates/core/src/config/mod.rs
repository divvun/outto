pub mod paths;
pub mod types;
pub mod validate;

use serde::Deserialize;

use crate::error::{InstallerError, InstallerResult};
pub use paths::VariableResolver;
pub use types::*;
pub use validate::{split_registry_key, validate_config};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub package: PackageConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default)]
    pub reboot: RebootConfig,
    #[serde(default)]
    pub uninstall: UninstallConfig,
    #[serde(default)]
    pub upgrade: UpgradeConfig,
    #[serde(default)]
    pub components: Vec<ComponentEntry>,
    #[serde(default)]
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub dirs: Vec<DirEntry>,
    #[serde(default)]
    pub registry: Vec<RegistryEntry>,
    #[serde(default)]
    pub shortcuts: Vec<ShortcutEntry>,
    #[serde(default)]
    pub environment: Vec<EnvironmentEntry>,
    #[serde(default)]
    pub services: Vec<ServiceEntry>,
    #[serde(default)]
    pub associations: Vec<AssociationEntry>,
    #[serde(default)]
    pub prerequisites: Vec<PrerequisiteEntry>,
    #[serde(default)]
    pub run: Vec<RunEntry>,
    #[serde(default)]
    pub fonts: Vec<FontEntry>,
    #[serde(default)]
    pub com: Vec<ComEntry>,
    #[serde(default)]
    pub install_cleanup: InstallCleanup,
    #[serde(default)]
    pub retire: Vec<RetireEntry>,
}

impl Config {
    pub fn from_toml(toml_str: &str) -> InstallerResult<Self> {
        let config: Config = toml::from_str(toml_str)?;
        validate_config(&config)?;
        Ok(config)
    }

    pub fn from_file(path: &std::path::Path) -> InstallerResult<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| InstallerError::FileOp {
            path: path.to_path_buf(),
            source: e,
        })?;
        Self::from_toml(&content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minimal_config() {
        let toml = r#"
[package]
id = "com.test.minimal"
name = "Minimal"
version = "0.1.0"
"#;
        let config = Config::from_toml(toml).unwrap();
        assert_eq!(config.files.len(), 0);
        assert_eq!(config.registry.len(), 0);
        assert!(!config.logging.enabled);
    }

    #[test]
    fn test_parse_invalid_toml() {
        let result = Config::from_toml("not valid toml [[[");
        assert!(result.is_err());
    }

    /// As an outto from before the section or the key meets a newer manifest.
    #[test]
    fn unknown_sections_and_keys_are_errors() {
        let package = "[package]\nid = \"com.test\"\nname = \"T\"\nversion = \"0.1.0\"\n";
        for (what, toml) in [
            ("retired", format!("{package}[[retired]]\nname = \"x\"\n")),
            ("colour", format!("{package}colour = \"red\"\n")),
            (
                "bundle",
                format!("{package}[[files]]\nsource = \"a\"\ndest = \"b\"\nbundle = true\n"),
            ),
            (
                "mesage",
                format!(
                    "{package}[[uninstall.refuse_while]]\nregistry_key = \"HKLM\\\\X\"\nmesage = \"m\"\n"
                ),
            ),
        ] {
            let error = Config::from_toml(&toml).unwrap_err().to_string();
            assert!(
                error.contains(&format!("unknown field `{what}`")),
                "{error}"
            );
        }
    }

    /// A key nobody reads would make an installer that is wrong without a
    /// word: every section says no to those it doesn't know.
    #[test]
    fn every_section_refuses_unknown_keys() {
        let sources = [include_str!("mod.rs"), include_str!("types.rs")].concat();
        let mut sections = 0;
        for (i, _) in sources.match_indices("\npub struct ") {
            let attributes = sources[..i].rsplit("\n\n").next().unwrap();
            if attributes.contains("Deserialize") {
                sections += 1;
                let name = sources[i + 12..].split([' ', '<']).next().unwrap();
                assert!(attributes.contains("deny_unknown_fields"), "{name}");
            }
        }
        assert!(sections > 10, "{sections}");
    }
}
