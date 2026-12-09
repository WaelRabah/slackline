//! Credential storage.
//!
//! Secrets live in the macOS Keychain and are held in memory only inside
//! [`SecretString`], which never prints its value.

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod keychain;
mod memory;
mod session;

#[cfg(target_os = "macos")]
pub use keychain::KeychainStore;
pub use memory::MemoryStore;
pub use session::{SecretsError, Session, SessionParts, resolve_session, session_entry_names};

use std::fmt;

/// A secret string that redacts itself in `Debug`, formatting and logs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretString(zeroize::Zeroizing<String>);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(zeroize::Zeroizing::new(value.into()))
    }

    /// The value, for use at the single place it is needed.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString(REDACTED)")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("REDACTED")
    }
}

/// Secrets can be read from a config file. They deliberately cannot be serialized:
/// nothing may write one back out by accident.
impl<'de> serde::Deserialize<'de> for SecretString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(SecretString::new)
    }
}

/// A named place a secret can be read from and written to.
pub trait SecretStore: Send + Sync {
    /// `Ok(None)` when nothing is stored under `name`.
    fn get(&self, name: &str) -> Result<Option<SecretString>, StoreError>;
    fn set(&self, name: &str, value: &str) -> Result<(), StoreError>;
    /// Deleting a name that is not stored is not an error.
    fn delete(&self, name: &str) -> Result<(), StoreError>;
}

/// Storage failures carry no credential material: only the entry's name and a fixed reason.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("cannot access secret store entry {name}: {reason}")]
pub struct StoreError {
    pub name: String,
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_strings_never_print_their_value() {
        let secret = SecretString::new("xoxc-very-secret-value");
        assert_eq!(format!("{secret:?}"), "SecretString(REDACTED)");
        assert_eq!(format!("{secret}"), "REDACTED");
        assert_eq!(
            format!("{secret:?} {secret}"),
            "SecretString(REDACTED) REDACTED"
        );
        assert_eq!(secret.expose(), "xoxc-very-secret-value");
        assert_eq!(secret.len(), 22);
        assert!(!secret.is_empty());
        assert!(SecretString::default().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the real Keychain; run by hand with: cargo test -p slackline-secrets -- --ignored"]
    fn keychain_round_trip_manually() {
        let store = KeychainStore::slackline();
        let name = "test.manual-check";
        store.set(name, "probe-value").unwrap();
        assert_eq!(store.get(name).unwrap().unwrap().expose(), "probe-value");
        store.delete(name).unwrap();
        assert!(store.get(name).unwrap().is_none());
    }
}
