//! Running store operations from async code without blocking the runtime.

use std::sync::{Arc, Mutex};

use slackline_store::{Store, StoreError};

/// The store behind one lock. SQLite work is short, so a plain mutex is enough.
pub type SharedStore = Arc<Mutex<Store>>;

/// Shares a store.
pub fn share(store: Store) -> SharedStore {
    Arc::new(Mutex::new(store))
}

/// Runs `work` on the blocking thread pool with the store locked.
///
/// The lock is held only while `work` runs: nothing may be awaited inside it, and
/// the closure cannot capture the store it is given.
pub async fn with_store<T, F>(store: &SharedStore, work: F) -> Result<T, StoreError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
{
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        work(&guard)
    })
    .await
    .unwrap_or_else(|failure| std::panic::resume_unwind(failure.into_panic()))
}
