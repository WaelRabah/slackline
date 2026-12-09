//! `config.toml`: the settings file shared with the terminal client.
//!
//! The file has the same shape as the terminal client's:
//!
//! ```toml
//! [slack]
//! token = ""      # kept for the terminal client; the daemon prefers the Keychain
//! cookie = ""
//!
//! [ai]
//! enabled = false
//! base_url = "https://api.compactif.ai/v1"
//!
//! [notifications]
//! enabled = true
//!
//! [sidebar]
//! recent_days = 14
//!
//! [ui]
//! theme = "mint"
//! ```
//!
//! Unknown keys are kept when preferences are saved.

use std::fs;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use slackline_secrets::{SecretString, SessionParts};

use crate::ConfigError;

/// A config file larger than this is not parsed.
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// Settings as stored in the file, before environment overrides.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Config {
    pub slack: SlackSection,
    pub ai: AiSettings,
    pub notifications: Notifications,
    pub sidebar: Sidebar,
    pub ui: Ui,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct SlackSection {
    token: Option<SecretString>,
    cookie: Option<SecretString>,
}

impl SlackSection {
    /// The parts stored in the file. The terminal client keeps its session here.
    pub fn session_parts(&self) -> SessionParts {
        SessionParts {
            file_token: self.token.as_ref().map(|t| t.expose().to_string()),
            file_cookie: self.cookie.as_ref().map(|c| c.expose().to_string()),
            ..SessionParts::default()
        }
    }

    pub fn has_token(&self) -> bool {
        self.token.as_ref().is_some_and(|t| !t.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct AiSettings {
    /// Off until the user turns it on; a populated key alone activates nothing.
    pub enabled: bool,
    pub base_url: String,
    pub api_key: SecretString,
    pub chat_model: String,
    pub embedding_model: String,
    /// Speech to text stays off while empty.
    pub transcription_model: String,
}

impl AiSettings {
    /// The provider suggestion written for a new config.
    pub const DEFAULT_BASE_URL: &'static str = "https://api.compactif.ai/v1";

    fn check_endpoint(&self) -> Result<(), ConfigError> {
        let malformed = || ConfigError::BAD_BASE_URL;
        let Some((scheme, rest)) = self.base_url.split_once("://") else {
            return Err(malformed());
        };
        if !matches!(scheme, "http" | "https") || rest.is_empty() {
            return Err(malformed());
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let Some(host) = host_name(authority) else {
            return Err(malformed());
        };
        if rest.contains(['?', '#']) {
            return Err(malformed());
        }
        if scheme == "https" {
            return Ok(());
        }
        let local = matches!(host, "localhost" | "127.0.0.1" | "::1");
        if local {
            Ok(())
        } else {
            Err(ConfigError::HTTP_NOT_ALLOWED)
        }
    }

    /// The checks that apply whenever inference is used.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.check_endpoint()?;
        if self.api_key.expose().contains(['\r', '\n']) {
            return Err(ConfigError::INVALID_API_KEY);
        }
        if self.chat_model.trim().is_empty() {
            return Err(ConfigError::NO_CHAT_MODEL);
        }
        Ok(())
    }

    fn valid_endpoint(&self) -> bool {
        self.check_endpoint().is_ok() && !self.api_key.expose().contains(['\r', '\n'])
    }

    pub fn ready(&self) -> bool {
        self.enabled && self.validate().is_ok()
    }

    /// Whether speech to text can run with these settings.
    pub fn transcription_ready(&self) -> bool {
        self.enabled && !self.transcription_model.trim().is_empty() && self.valid_endpoint()
    }
}

/// The host of an URL authority, without a port. `None` when it carries user information.
fn host_name(authority: &str) -> Option<&str> {
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let host = authority.strip_prefix('[').map_or_else(
        || {
            // A bare IPv6 address keeps its colons; otherwise a trailing port is removed.
            match authority.rsplit_once(':') {
                Some((host, port))
                    if !port.is_empty()
                        && port.bytes().all(|b| b.is_ascii_digit())
                        && !host.contains(':') =>
                {
                    host
                }
                _ => authority,
            }
        },
        |rest| {
            let end = rest.find(']').unwrap_or(rest.len());
            &rest[..end]
        },
    );
    (!host.is_empty()).then_some(host)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Notifications {
    /// `None` means the file does not decide; the saved preference applies.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Sidebar {
    /// Days of recent interaction to show; `0` shows every conversation.
    pub recent_days: Option<u32>,
}

pub const MAX_RECENT_DAYS: u32 = 3650;
pub const DEFAULT_RECENT_DAYS: u32 = 14;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Ui {
    pub theme: Option<String>,
    /// Terminal cell height divided by width; only the terminal client uses it.
    pub cell_aspect: Option<f64>,
}

/// The accent colors. Carried over from the terminal client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Mint,
    Ocean,
    Amber,
}

impl Theme {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mint => "mint",
            Self::Ocean => "ocean",
            Self::Amber => "amber",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "mint" => Some(Self::Mint),
            "ocean" => Some(Self::Ocean),
            "amber" => Some(Self::Amber),
            _ => None,
        }
    }
}

/// Settings the interface can change. Saved without disturbing anything else in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Preferences {
    pub ai: AiSettings,
    pub theme: Theme,
    pub sounds: bool,
    pub recent_days: u32,
}

impl Config {
    /// Reads `config.toml`. A missing file is an empty configuration.
    ///
    /// Errors never quote the file: a parse error can point at a line holding a token.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default().with_environment());
            }
            Err(_) => return Err(ConfigError::CANNOT_READ),
        };
        if data.len() > MAX_FILE_BYTES {
            return Err(ConfigError::FILE_TOO_LARGE);
        }
        let text = String::from_utf8(data).map_err(|_| ConfigError::INVALID_TOML)?;
        let table: toml::Table = toml::from_str(&text).map_err(|_| ConfigError::INVALID_TOML)?;
        let config = Self::from_table(table)?.with_environment();
        config.validate()?;
        Ok(config)
    }

    fn from_table(table: toml::Table) -> Result<Self, ConfigError> {
        Self::deserialize(table).map_err(|_| ConfigError::INVALID_TYPES)
    }

    /// `SLACK_TOKEN` and `SLACK_COOKIE` override the file, even when set to an empty value.
    fn with_environment(mut self) -> Self {
        if let Ok(token) = std::env::var("SLACK_TOKEN") {
            self.slack.token = Some(SecretString::new(token));
        }
        if let Ok(cookie) = std::env::var("SLACK_COOKIE") {
            self.slack.cookie = Some(SecretString::new(cookie));
        }
        self
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self
            .sidebar
            .recent_days
            .is_some_and(|days| days > MAX_RECENT_DAYS)
        {
            return Err(ConfigError::RECENT_DAYS_RANGE);
        }
        Ok(())
    }

    pub fn session_parts(&self) -> SessionParts {
        self.slack.session_parts()
    }

    /// Sounds are on unless the file or the saved preference says otherwise.
    pub fn sounds_default(&self) -> bool {
        self.notifications.enabled.unwrap_or(true)
    }

    pub fn theme(&self) -> Theme {
        self.ui
            .theme
            .as_deref()
            .and_then(Theme::parse)
            .unwrap_or_default()
    }

    pub fn recent_days(&self) -> u32 {
        self.sidebar.recent_days.unwrap_or(DEFAULT_RECENT_DAYS)
    }
}

impl Preferences {
    /// The current preferences as read from a config.
    pub fn from_config(config: &Config) -> Self {
        Self {
            ai: config.ai.clone(),
            theme: config.theme(),
            sounds: config.sounds_default(),
            recent_days: config.recent_days(),
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.recent_days > MAX_RECENT_DAYS {
            return Err(ConfigError::RECENT_DAYS_RANGE);
        }
        if self.ai.enabled {
            self.ai.validate()?;
        }
        Ok(())
    }
}

/// Saves only the settings the interface can change.
///
/// The session, unknown keys and keys written by the terminal client survive. Comments
/// and formatting are normalized, as they are in the terminal client.
pub fn save_preferences(path: &Path, preferences: &Preferences) -> Result<(), ConfigError> {
    preferences.validate()?;
    let mut table = match fs::read_to_string(path) {
        Ok(data) if data.len() > MAX_FILE_BYTES => return Err(ConfigError::FILE_TOO_LARGE),
        Ok(text) => toml::from_str(&text).map_err(|_| ConfigError::CANNOT_READ_EXISTING)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(_) => return Err(ConfigError::CANNOT_READ_EXISTING),
    };
    let ai = &preferences.ai;
    let values = [
        ("ai", "enabled", toml::Value::Boolean(ai.enabled)),
        ("ai", "base_url", toml::Value::String(ai.base_url.clone())),
        (
            "ai",
            "api_key",
            toml::Value::String(ai.api_key.expose().to_string()),
        ),
        (
            "ai",
            "chat_model",
            toml::Value::String(ai.chat_model.clone()),
        ),
        (
            "ai",
            "embedding_model",
            toml::Value::String(ai.embedding_model.clone()),
        ),
        (
            "ai",
            "transcription_model",
            toml::Value::String(ai.transcription_model.clone()),
        ),
        (
            "ui",
            "theme",
            toml::Value::String(preferences.theme.as_str().to_string()),
        ),
        (
            "notifications",
            "enabled",
            toml::Value::Boolean(preferences.sounds),
        ),
        (
            "sidebar",
            "recent_days",
            toml::Value::Integer(i64::from(preferences.recent_days)),
        ),
    ];
    for (section, key, value) in values {
        set_in_section(&mut table, section, key, value)?;
    }
    write_table(path, &table)
}

fn set_in_section(
    table: &mut toml::Table,
    section: &str,
    key: &str,
    value: toml::Value,
) -> Result<(), ConfigError> {
    let entry = table
        .entry(section.to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(inner) = entry.as_table_mut() else {
        return Err(ConfigError::SECTION_NOT_A_TABLE);
    };
    inner.insert(key.to_string(), value);
    Ok(())
}

/// Writes the file atomically with owner-only permissions, beside the target.
pub(crate) fn write_table(path: &Path, table: &toml::Table) -> Result<(), ConfigError> {
    let data = toml::to_string(&table).map_err(|_| ConfigError::CANNOT_ENCODE)?;
    write_private(path, data.as_bytes())
}

/// Replaces `path` with `data` in one step. Readers never see a half-written file.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<(), ConfigError> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .map_err(|_| ConfigError::CANNOT_CREATE_DIR)?;
    let temporary = directory.join(format!(".slackline-{}.tmp", std::process::id()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|_| ConfigError::CANNOT_WRITE)?;
        file.write_all(data)
            .and_then(|()| file.sync_all())
            .map_err(|_| ConfigError::CANNOT_WRITE)?;
        drop(file);
        fs::rename(&temporary, path).map_err(|_| ConfigError::CANNOT_WRITE)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(base_url: &str, model: &str) -> AiSettings {
        AiSettings {
            enabled: true,
            base_url: base_url.into(),
            chat_model: model.into(),
            ..AiSettings::default()
        }
    }

    #[test]
    fn endpoints_follow_the_terminal_client_rules() {
        for good in [
            "https://api.example.test/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:8080",
            "https://example.test",
        ] {
            assert!(settings(good, "m").validate().is_ok(), "{good}");
        }
        let cases = [
            ("api.example.test/v1", ConfigError::BAD_BASE_URL),
            ("ftp://example.test", ConfigError::BAD_BASE_URL),
            ("https://", ConfigError::BAD_BASE_URL),
            (
                "https://user:pass@example.test/v1",
                ConfigError::BAD_BASE_URL,
            ),
            ("https://example.test/v1?key=1", ConfigError::BAD_BASE_URL),
            ("https://example.test/v1#frag", ConfigError::BAD_BASE_URL),
            ("http://example.test/v1", ConfigError::HTTP_NOT_ALLOWED),
            ("http://[2001:db8::1]/v1", ConfigError::HTTP_NOT_ALLOWED),
        ];
        for (url, expected) in cases {
            assert_eq!(
                settings(url, "m").validate().unwrap_err(),
                expected,
                "{url}"
            );
        }
        assert_eq!(
            settings("https://example.test", "  ")
                .validate()
                .unwrap_err(),
            ConfigError::NO_CHAT_MODEL
        );
        assert!(settings("https://example.test", "m").ready());
        let disabled = AiSettings {
            enabled: false,
            ..settings("https://example.test", "m")
        };
        assert!(!disabled.ready());
    }

    #[test]
    fn transcription_needs_its_own_model() {
        let base = settings("https://example.test", "m");
        assert!(!base.transcription_ready());
        let with_model = AiSettings {
            transcription_model: "whisper-1".into(),
            ..base.clone()
        };
        assert!(with_model.transcription_ready());
        let insecure = AiSettings {
            base_url: "http://remote.example.test/v1".into(),
            ..with_model.clone()
        };
        assert!(!insecure.transcription_ready());
    }

    #[test]
    fn a_missing_file_is_an_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let config = Config::load(&path).unwrap();
        assert_eq!(config, Config::default());
        assert!(!config.slack.has_token());
        assert!(config.sounds_default());
        assert_eq!(config.theme(), Theme::Mint);
        assert_eq!(config.recent_days(), DEFAULT_RECENT_DAYS);
        dir.close().unwrap();
    }

    #[test]
    fn the_example_file_loads_and_secrets_stay_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let token = "xoxc-1234567890-ABCDEFGHIJ";
        fs::write(
            &path,
            format!(
                "[slack]\ntoken = \"{token}\"\ncookie = \"xoxd-secret\"\n\
                 [ai]\nenabled = false\nbase_url = \"https://api.compactif.ai/v1\"\n\
                 api_key = \"sk-test-123456789\"\nchat_model = \"gpt\"\n\
                 [notifications]\nenabled = false\n[sidebar]\nrecent_days = 0\n\
                 [ui]\ntheme = \"ocean\"\ncell_aspect = 2.2\n[future]\nkey = \"kept\"\n"
            ),
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        dir.close().unwrap();
        assert!(config.slack.has_token());
        assert!(!config.sounds_default());
        assert_eq!(config.theme(), Theme::Ocean);
        assert_eq!(config.recent_days(), 0);
        let printed = format!("{config:?}");
        assert!(!printed.contains(token), "{printed}");
        assert!(!printed.contains("xoxd-secret"), "{printed}");
        assert!(!printed.contains("sk-test"), "{printed}");
        assert!(printed.contains("SecretString(REDACTED)"));
    }

    #[test]
    fn bad_files_fail_without_quoting_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let token = "xoxc-1234567890-ABCDEFGHIJ";
        fs::write(&path, format!("[slack]\ntoken = \"{token}\n")).unwrap();
        let error = Config::load(&path).unwrap_err();
        assert_eq!(error, ConfigError::INVALID_TOML);
        assert!(!error.to_string().contains(token));

        fs::write(&path, format!("[sidebar]\nrecent_days = \"{token}\"\n")).unwrap();
        let error = Config::load(&path).unwrap_err();
        assert_eq!(error, ConfigError::INVALID_TYPES);
        assert!(!format!("{error} {error:?}").contains(token));

        fs::write(&path, "[sidebar]\nrecent_days = 5000\n").unwrap();
        assert_eq!(
            Config::load(&path).unwrap_err(),
            ConfigError::RECENT_DAYS_RANGE
        );

        fs::write(&path, vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        assert_eq!(
            Config::load(&path).unwrap_err(),
            ConfigError::FILE_TOO_LARGE
        );
        dir.close().unwrap();
    }

    #[test]
    fn the_session_is_read_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[slack]\ntoken = \"xoxc-file-token\"\n").unwrap();
        let parts = Config::load(&path).unwrap().session_parts();
        // Only the file is visible here; no environment variable is set while tests run.
        assert_eq!(parts.file_token.as_deref(), Some("xoxc-file-token"));
        assert_eq!(parts.env_token, None);
        dir.close().unwrap();
    }

    #[test]
    fn root_scalars_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "VERSION = 3\n[sidebar]\nrecent_days = 3\n").unwrap();
        let preferences = Preferences::from_config(&Config::load(&path).unwrap());
        save_preferences(&path, &preferences).unwrap();
        let saved = Config::load(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        dir.close().unwrap();
        assert!(text.contains("VERSION = 3"), "{text}");
        assert_eq!(saved.recent_days(), 3);
    }

    #[test]
    fn preferences_keep_the_session_and_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[slack]\ntoken = \"xoxc-kept\"\ncookie = \"kept\"\n[future]\nkey = true\n\
             [ai]\nembedding_model = \"embed\"",
        )
        .unwrap();
        let preferences = Preferences {
            ai: settings("https://api.example.test/v1", "chat"),
            theme: Theme::Amber,
            sounds: false,
            recent_days: 7,
        };
        save_preferences(&path, &preferences).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        let config = Config::load(&path).unwrap();
        dir.close().unwrap();
        assert!(saved.contains("xoxc-kept"), "{saved}");
        assert!(saved.contains("key = true"), "{saved}");
        assert!(saved.contains("embedding_model = \"\""), "{saved}");
        assert_eq!(config.theme(), Theme::Amber);
        assert_eq!(config.recent_days(), 7);
        assert!(!config.sounds_default());
        assert_eq!(Preferences::from_config(&config), preferences);
    }

    #[test]
    fn invalid_preferences_are_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[sidebar]\nrecent_days = 3\n").unwrap();
        let mut preferences = Preferences::from_config(&Config::load(&path).unwrap());
        preferences.recent_days = MAX_RECENT_DAYS + 1;
        assert_eq!(
            save_preferences(&path, &preferences).unwrap_err(),
            ConfigError::RECENT_DAYS_RANGE
        );
        preferences.recent_days = 3;
        preferences.ai = settings("http://remote.example.test", "");
        assert!(save_preferences(&path, &preferences).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[sidebar]\nrecent_days = 3\n"
        );

        fs::write(&path, "[ui]\ntheme = \"ocean\"\n[ai]\nenabled = true\n").unwrap();
        let mut broken = toml::Table::new();
        broken.insert("ai".into(), toml::Value::String("not a table".into()));
        assert_eq!(
            set_in_section(&mut broken, "ai", "enabled", toml::Value::Boolean(true)).unwrap_err(),
            ConfigError::SECTION_NOT_A_TABLE
        );
        dir.close().unwrap();
    }

    #[test]
    fn saved_files_are_owner_only_and_replace_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        save_preferences(&path, &Preferences::from_config(&Config::default())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }
        assert_eq!(
            fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temporary file is left behind"
        );
        dir.close().unwrap();
    }

    #[test]
    fn host_names_drop_ports_but_not_colons_inside_addresses() {
        assert_eq!(host_name("example.test"), Some("example.test"));
        assert_eq!(host_name("localhost:8080"), Some("localhost"));
        assert_eq!(host_name("[::1]:8080"), Some("::1"));
        assert_eq!(host_name("[2001:db8::1]"), Some("2001:db8::1"));
        assert_eq!(host_name("::1"), Some("::1"));
        assert_eq!(host_name("user@example.test"), None);
        assert_eq!(host_name(""), None);
    }
}
