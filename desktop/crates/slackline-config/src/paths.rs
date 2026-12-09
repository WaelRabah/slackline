//! Where Slackline keeps its files.
//!
//! The daemon shares these with the terminal client:
//!
//! | Path | Used by |
//! | --- | --- |
//! | `~/.config/slackline/config.toml` | both; settings, and the TUI's session |
//! | `~/.config/slackline/state-*.json` | the TUI only |
//! | `~/.config/slackline/plugins/*.toml` | the daemon |
//! | `~/.slackline/slackline.log` | both |
//! | `~/.slackline/slackline.db`, `slackline.sock` | the daemon |
//!
//! `XDG_CONFIG_HOME` moves the config directory on macOS too, as the terminal client
//! already does. An existing `slack_in_term` config is reused until a Slackline one
//! exists, so nobody has to sign in again.

use std::path::PathBuf;

use crate::ConfigError;

pub const HOME_DIR: &str = ".slackline";
pub const CONFIG_DIR: &str = "slackline";
pub const LEGACY_CONFIG_DIR: &str = "slack_in_term";
pub const CONFIG_FILE: &str = "config.toml";
pub const PLUGINS_DIR: &str = "plugins";

pub const LOG_FILE: &str = "slackline.log";
pub const DATABASE_FILE: &str = "slackline.db";
pub const SOCKET_FILE: &str = "slackline.sock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `~/.slackline`: the log, the database and the socket.
    pub home: PathBuf,
    /// `~/.config/slackline`: settings and plugin manifests.
    pub config_dir: PathBuf,
    /// `~/.config/slack_in_term`, when an older installation may exist.
    pub legacy_config_dir: Option<PathBuf>,
}

impl Paths {
    /// Locates the directories from the environment.
    pub fn discover() -> Result<Self, ConfigError> {
        let home = home_dir()?;
        let config_base = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => home.join(".config"),
        };
        Ok(Self::with_legacy(
            home.join(HOME_DIR),
            config_base.join(CONFIG_DIR),
            Some(config_base.join(LEGACY_CONFIG_DIR)),
        ))
    }

    /// A layout with no legacy directory to fall back to.
    pub fn new(home: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        Self::with_legacy(home, config_dir, None)
    }

    pub fn with_legacy(
        home: impl Into<PathBuf>,
        config_dir: impl Into<PathBuf>,
        legacy_config_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            home: home.into(),
            config_dir: config_dir.into(),
            legacy_config_dir,
        }
    }

    /// The active config file: `config.toml`, or the legacy one while only that exists.
    ///
    /// The rule matches the terminal client exactly, so both always agree on the file:
    /// the legacy one is used only while the Slackline path does not exist at all.
    pub fn config_file(&self) -> PathBuf {
        let current = self.config_dir.join(CONFIG_FILE);
        if current.exists() {
            return current;
        }
        if let Some(legacy) = &self.legacy_config_dir {
            let legacy = legacy.join(CONFIG_FILE);
            if legacy.exists() {
                return legacy;
            }
        }
        current
    }

    pub fn log_file(&self) -> PathBuf {
        self.home.join(LOG_FILE)
    }

    pub fn database_file(&self) -> PathBuf {
        self.home.join(DATABASE_FILE)
    }

    pub fn socket_file(&self) -> PathBuf {
        self.home.join(SOCKET_FILE)
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.config_dir.join(PLUGINS_DIR)
    }
}

fn home_dir() -> Result<PathBuf, ConfigError> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(ConfigError::NO_HOME)
}
