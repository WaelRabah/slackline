//! An in-process store for tests and the offline demo. Nothing leaves memory.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{SecretStore, SecretString, StoreError};

#[derive(Default)]
pub struct MemoryStore {
    entries: Mutex<HashMap<String, SecretString>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut entries: impl Iterator<Item = (String, String)>) -> Self {
        let store = Self::new();
        for (name, value) in entries.by_ref() {
            store
                .entries
                .lock()
                .unwrap()
                .insert(name, SecretString::new(value));
        }
        store
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, name: &str) -> Result<Option<SecretString>, StoreError> {
        Ok(self
            .entries
            .lock()
            .expect("secret store lock")
            .get(name)
            .cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        self.entries
            .lock()
            .expect("secret store lock")
            .insert(name.to_string(), SecretString::new(value));
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.entries.lock().expect("secret store lock").remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trips_and_deletes() {
        let store = MemoryStore::new();
        assert!(store.get("a").unwrap().is_none());
        store.set("a", "1").unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().expose(), "1");
        store.delete("a").unwrap();
        assert!(store.get("a").unwrap().is_none());
        store.delete("missing").unwrap();
    }
}
