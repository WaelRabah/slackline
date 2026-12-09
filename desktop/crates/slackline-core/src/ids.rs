//! Identifiers that are safe to pass between processes and store as text.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::CoreError;

/// A data source: `slack`, `gitlab`, `monday`, or a plugin's own id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceId(String);

impl SourceId {
    pub const SLACK: &str = "slack";
    pub const GITLAB: &str = "gitlab";
    pub const MONDAY: &str = "monday";
    /// Longest source id accepted by [`SourceId::parse`].
    pub const MAX_LEN: usize = 32;

    /// Builds a source id without validation. Use only for the well-known constants.
    pub fn from_static(id: &'static str) -> Self {
        Self(id.to_string())
    }

    /// Accepts `a-z`, `0-9`, `-` and `_`, starting with a letter, up to 32 characters.
    pub fn parse(id: &str) -> Result<Self, CoreError> {
        let valid = !id.is_empty()
            && id.len() <= Self::MAX_LEN
            && id.as_bytes()[0].is_ascii_lowercase()
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if valid {
            Ok(Self(id.to_string()))
        } else {
            Err(CoreError::InvalidSourceId(id.chars().take(40).collect()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SourceId {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// One signed-in instance of a source, such as a Slack workspace.
///
/// Serializes as `source:remote`, for example `slack:T024BE91L`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(String);

impl AccountId {
    pub fn new(source: &SourceId, remote: &str) -> Result<Self, CoreError> {
        Self::build(source.as_str(), remote)
    }

    pub fn parse(id: &str) -> Result<Self, CoreError> {
        match id.split_once(':') {
            Some((source, remote)) => {
                SourceId::parse(source)?;
                Self::build(source, remote)
            }
            None => Err(CoreError::InvalidAccountId(id.chars().take(48).collect())),
        }
    }

    fn build(source: &str, remote: &str) -> Result<Self, CoreError> {
        // Remote ids travel in text, paths and logs: no whitespace, separators or controls.
        let valid = !remote.is_empty()
            && remote.len() <= 128
            && remote
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b':' && b != b'/' && b != b'\\');
        if valid {
            Ok(Self(format!("{source}:{remote}")))
        } else {
            Err(CoreError::InvalidAccountId(format!("{source}:…")))
        }
    }

    pub fn source(&self) -> Option<SourceId> {
        let (source, _) = self.0.split_once(':')?;
        SourceId::parse(source).ok()
    }

    pub fn remote(&self) -> &str {
        self.0.split_once(':').map_or("", |(_, remote)| remote)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for AccountId {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// The id of one space, item or person, qualified by its account.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key {
    pub account: AccountId,
    pub id: String,
}

impl Key {
    /// Creates a key from parts already known to be well formed.
    pub fn new(account: AccountId, id: impl Into<String>) -> Self {
        Self {
            account,
            id: id.into(),
        }
    }

    /// A short form for logs: account and item are identifiers, never message content.
    pub fn short(&self) -> String {
        format!("{}/{}", self.account, self.id)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.account, self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_ids_are_lowercase_slugs() {
        assert_eq!(SourceId::parse("gitlab").unwrap().as_str(), "gitlab");
        assert!(SourceId::parse("Gitlab").is_err());
        assert!(SourceId::parse("").is_err());
        assert!(SourceId::parse("1abc").is_err());
        assert!(SourceId::parse("has space").is_err());
        assert!(SourceId::parse(&"a".repeat(33)).is_err());
    }

    #[test]
    fn account_ids_carry_their_source() {
        let id = AccountId::parse("slack:T123ABC").unwrap();
        assert_eq!(id.source().unwrap().as_str(), "slack");
        assert_eq!(id.remote(), "T123ABC");
        assert_eq!(id.to_string(), "slack:T123ABC");
        assert!(AccountId::parse("gitlab.com:x").is_err());
        for bad in [
            "slack",
            "slack:",
            "slack:a b",
            "slack:a/b",
            "slack:a:b",
            "Slack:a",
        ] {
            assert!(AccountId::parse(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn account_ids_round_trip_through_json() {
        let id = AccountId::new(&SourceId::parse("monday").unwrap(), "123456").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"monday:123456\"");
        assert_eq!(serde_json::from_str::<AccountId>(&json).unwrap(), id);
    }

    #[test]
    fn keys_order_by_account_then_id() {
        let slack = AccountId::parse("slack:T1").unwrap();
        let a = Key::new(slack.clone(), "1");
        let b = Key::new(slack.clone(), "2");
        let c = Key::new(AccountId::parse("slack:T2").unwrap(), "0");
        assert!(a < b && b < c);
        assert_eq!(a.short(), "slack:T1/1");
    }
}
