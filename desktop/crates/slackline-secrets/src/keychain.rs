//! The macOS Keychain through the `keyring` crate.

use keyring::Entry;

use super::{SecretStore, SecretString, StoreError};

#[derive(Debug, Clone)]
pub struct KeychainStore {
    service: String,
}

impl KeychainStore {
    /// The service name every Slackline secret is stored under.
    pub const SERVICE: &'static str = "slackline";

    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    pub fn slackline() -> Self {
        Self::new(Self::SERVICE)
    }

    fn entry(&self, name: &str) -> Result<Entry, StoreError> {
        Entry::new(&self.service, name).map_err(|_| self.error(name, "cannot open"))
    }

    fn error(&self, name: &str, reason: &str) -> StoreError {
        StoreError {
            name: name.to_string(),
            reason: reason.to_string(),
        }
    }
}

impl SecretStore for KeychainStore {
    fn get(&self, name: &str) -> Result<Option<SecretString>, StoreError> {
        match self.entry(name)?.get_password() {
            Ok(value) => Ok(Some(SecretString::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(self.error(name, "cannot read")),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        self.entry(name)?
            .set_password(value)
            .map_err(|_| self.error(name, "cannot save"))
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(self.error(name, "cannot delete")),
        }
    }
}
