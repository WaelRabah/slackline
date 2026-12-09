//! Configuration shared by the daemon and its clients.
//!
//! - [`Paths`]: where the files live, shared with the terminal client.
//! - [`Config`]: the settings in `config.toml`.
//! - [`Preferences`]: the settings the interface can change, saved without touching
//!   anything else in the file.
//! - [`PluginManifest`]: how a plugin process is declared.

#![forbid(unsafe_code)]

mod manifest;
mod paths;
mod settings;

pub use manifest::{ManifestError, PluginManifest, load_manifests, parse_manifest};
pub use paths::{Paths, SOCKET_FILE};
pub use settings::{
    AiSettings, Config, DEFAULT_RECENT_DAYS, MAX_RECENT_DAYS, Notifications, Preferences, Sidebar,
    SlackSection, Theme, Ui, save_preferences,
};

/// Something is wrong with a settings file. The message never quotes the file, because
/// a line holding a token can be exactly what is malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(&'static str);

impl ConfigError {
    pub const NO_HOME: Self = Self("cannot determine config directory");
    pub const CANNOT_READ: Self = Self("cannot read config file");
    pub const INVALID_TOML: Self = Self("invalid config TOML; check the file locally");
    pub const INVALID_TYPES: Self =
        Self("config has a value of the wrong type; check the file locally");
    pub const FILE_TOO_LARGE: Self = Self("config file is too large");
    pub const RECENT_DAYS_RANGE: Self = Self("sidebar.recent_days must be between 0 and 3650");
    pub const BAD_BASE_URL: Self =
        Self("provider base URL must be an absolute URL without credentials, query, or fragment");
    pub const HTTP_NOT_ALLOWED: Self =
        Self("provider requires HTTPS; HTTP is allowed only on localhost");
    pub const INVALID_API_KEY: Self = Self("invalid provider API key");
    pub const NO_CHAT_MODEL: Self = Self("configure a chat model in Settings");
    pub const CANNOT_CREATE_DIR: Self = Self("cannot create config directory");
    pub const CANNOT_WRITE: Self = Self("cannot write config file");
    pub const CANNOT_READ_EXISTING: Self = Self("cannot read existing config");

    pub(crate) const CANNOT_ENCODE: Self = Self("cannot encode config");
    pub(crate) const SECTION_NOT_A_TABLE: Self = Self("config preference must be a TOML table");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn paths_match_the_terminal_client_layout() {
        let paths = Paths::with_legacy(
            "/Users/me/.slackline",
            "/Users/me/.config/slackline",
            Some("/Users/me/.config/slack_in_term".into()),
        );
        assert_eq!(
            paths.config_file(),
            Path::new("/Users/me/.config/slackline/config.toml")
        );
        assert_eq!(
            paths.log_file(),
            Path::new("/Users/me/.slackline/slackline.log")
        );
        assert_eq!(
            paths.database_file(),
            Path::new("/Users/me/.slackline/slackline.db")
        );
        assert_eq!(
            paths.socket_file(),
            Path::new("/Users/me/.slackline/slackline.sock")
        );
        assert_eq!(
            paths.plugins_dir(),
            Path::new("/Users/me/.config/slackline/plugins")
        );
    }

    #[test]
    fn the_layout_is_found_from_the_environment() {
        let paths = Paths::discover().unwrap();
        assert!(paths.home.ends_with(".slackline"));
        assert!(paths.config_dir.ends_with("slackline"));
        assert!(paths.home.is_absolute() && paths.config_dir.is_absolute());
    }

    #[test]
    fn a_legacy_config_is_used_until_a_slackline_one_exists() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("slack_in_term");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "[sidebar]\n").unwrap();
        let paths = Paths::with_legacy(
            root.path().join(".slackline"),
            root.path().join("slackline-config"),
            Some(legacy.clone()),
        );
        let current = paths.config_dir.join("config.toml");
        assert_eq!(paths.config_file(), legacy.join("config.toml"));

        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(&current, "").unwrap();
        assert_eq!(paths.config_file(), current);

        // A directory with the config's name is not a config file.
        std::fs::remove_file(&current).unwrap();
        std::fs::create_dir_all(&current).unwrap();
        assert_eq!(paths.config_file(), current);
        root.close().unwrap();
    }
}
