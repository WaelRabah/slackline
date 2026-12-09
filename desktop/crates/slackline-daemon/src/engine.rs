//! The engine: one place that keeps the store current and answers clients.
//!
//! Every item passes through [`crate::live::store_item`], which decides how much it
//! concerns the viewer, saves it and tells clients. Clients never talk to a source
//! themselves; answers come from the store and are refreshed from the source only
//! when the store cannot serve them.
//!
//! - This file: the engine's state and an account's lifecycle.
//! - `live`: applying what a source pushes.
//! - `pages`: reading conversations and threads through the store.
//! - `dispatch`: answering client calls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slackline_core::{Account, AccountId, AccountState, Key, Viewer};
use slackline_protocol::{Connection, Event, RpcError};
use slackline_store::{Position, Store, StoreError};
use tokio::sync::{broadcast, mpsc, watch};

use crate::source::{Identity, LiveEvent, LiveState, Source, SourceError};
use crate::store_sync::{SharedStore, with_store};

/// How long a read position waits before it is sent to the source, so that reading
/// does not send a request for every message.
pub const READ_DEBOUNCE: Duration = Duration::from_secs(5);

/// How often each source is asked for read state and unread counts.
pub const ACTIVITY_POLL: Duration = Duration::from_secs(15);

/// The directory is listed again after this many activity polls.
pub(super) const DIRECTORY_EVERY: u32 = 60;

const EVENT_CAPACITY: usize = 256;

/// One signed-in account and everything that keeps it running.
pub struct Runtime {
    pub(super) source: Arc<dyn Source>,
    account: AccountId,
    me: Key,
    /// Live events from the source, waiting to be applied.
    live: mpsc::Sender<LiveEvent>,
    connection: watch::Sender<Connection>,
    /// Read positions waiting to be sent.
    marks: Mutex<HashMap<Position, tokio::task::JoinHandle<()>>>,
    /// Tasks that stop when the account is replaced.
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Runtime {
    pub fn account(&self) -> &AccountId {
        &self.account
    }

    /// The viewer's person key in this account.
    pub fn me(&self) -> &Key {
        &self.me
    }

    pub(super) fn viewer(&self) -> Viewer {
        Viewer {
            me: self.me.clone(),
        }
    }

    /// The read positions waiting to be sent.
    pub(super) fn marks_lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Position, tokio::task::JoinHandle<()>>> {
        self.marks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn track(&self, task: tokio::task::JoinHandle<()>) {
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(task);
    }

    /// Stops everything that keeps this account current.
    fn stop(&self) {
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
        {
            task.abort();
        }
        if let Ok(mut marks) = self.marks.lock() {
            for (_, task) in marks.drain() {
                task.abort();
            }
        }
    }
}

/// The engine. Cheap to share: every connection holds an `Arc<Engine>`.
pub struct Engine {
    store: SharedStore,
    accounts: tokio::sync::RwLock<HashMap<AccountId, Arc<Runtime>>>,
    events: broadcast::Sender<Event>,
    stopping: watch::Sender<bool>,
    version: &'static str,
    /// The shared `config.toml`, for the AI provider.
    pub(super) config_path: Option<std::path::PathBuf>,
    read_debounce: Duration,
    /// The scheduler's time. Tests hold it still, so the background schedule and
    /// the time a test names cannot both ask for a catch-up.
    clock: std::sync::Arc<dyn Fn() -> chrono::DateTime<chrono::Local> + Send + Sync>,
}

impl Engine {
    pub fn new(store: SharedStore) -> Self {
        Self::with_version(store, crate::VERSION)
    }

    pub fn with_version(store: SharedStore, version: &'static str) -> Self {
        Self {
            store,
            accounts: tokio::sync::RwLock::new(HashMap::new()),
            events: broadcast::channel(EVENT_CAPACITY).0,
            stopping: watch::channel(false).0,
            version,
            config_path: None,
            read_debounce: READ_DEBOUNCE,
            clock: std::sync::Arc::new(chrono::Local::now),
        }
    }

    /// How long a read position waits before it is sent. Tests shorten it.
    pub fn with_read_debounce(mut self, debounce: Duration) -> Self {
        self.read_debounce = debounce;
        self
    }

    pub(super) fn read_debounce(&self) -> Duration {
        self.read_debounce
    }

    /// Keeps the scheduler at one time, so that only [`Self::catch_up_if_due_at`]
    /// decides when the day's catch-up is written.
    pub fn with_clock(
        mut self,
        clock: impl Fn() -> chrono::DateTime<chrono::Local> + Send + Sync + 'static,
    ) -> Self {
        self.clock = std::sync::Arc::new(clock);
        self
    }

    /// The scheduler's time.
    pub(super) fn now(&self) -> chrono::DateTime<chrono::Local> {
        (self.clock)()
    }

    pub fn version(&self) -> &'static str {
        self.version
    }

    pub fn store(&self) -> &SharedStore {
        &self.store
    }

    /// A receiver for everything the engine tells its clients.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Receives when the engine begins stopping.
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.stopping.subscribe()
    }

    /// Tells every client and stops every background task.
    pub fn begin_shutdown(&self) {
        self.stopping.send_replace(true);
        let _ = self.events.send(Event::Shutdown);
    }

    /// Tells clients something. A receiver that fell behind misses the event, which
    /// is safe because a client can always read the store again.
    pub fn push(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// The runtime of a signed-in account.
    pub async fn runtime(&self, account: &AccountId) -> Option<Arc<Runtime>> {
        self.accounts.read().await.get(account).cloned()
    }

    /// Every signed-in account's runtime.
    pub async fn runtimes(&self) -> Vec<Arc<Runtime>> {
        self.accounts.read().await.values().cloned().collect()
    }

    /// The runtime that owns the account of `key`.
    pub async fn runtime_for(&self, key: &Key) -> Result<Arc<Runtime>, RpcError> {
        self.runtime(&key.account).await.ok_or_else(|| {
            RpcError::new(
                RpcError::NOT_SIGNED_IN,
                "the workspace of that conversation is not signed in",
            )
        })
    }

    /// Runs work on the store without blocking the runtime.
    pub async fn read<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
    {
        with_store(&self.store, work).await
    }

    /// Adds a signed-in account and starts keeping it current.
    ///
    /// Signing in to the same account again replaces it.
    pub async fn add_source(
        self: &Arc<Self>,
        source: Arc<dyn Source>,
    ) -> Result<Account, SourceError> {
        let Identity { account } = source.sign_in().await?;
        let me = account.me.clone().ok_or_else(|| {
            SourceError::Unavailable("the source did not say who the user is".into())
        })?;
        let stored = account.clone();
        self.read(move |store| store.put_account(&stored, chrono::Utc::now()))
            .await
            .map_err(|_| SourceError::Unavailable("the local store cannot be written".into()))?;
        let (live, incoming) = mpsc::channel(512);
        let connection = watch::Sender::new(Connection {
            account: account.id.clone(),
            state: AccountState::Connecting,
            retry_in_ms: None,
        });
        let runtime = Arc::new(Runtime {
            source,
            account: account.id.clone(),
            me,
            live,
            connection,
            marks: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
        });
        let previous = self
            .accounts
            .write()
            .await
            .insert(account.id.clone(), Arc::clone(&runtime));
        if let Some(previous) = previous {
            previous.stop();
        }
        let engine = Arc::clone(self);
        let keeper = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { engine.keep_current(runtime, incoming).await }
        });
        runtime.track(keeper);
        self.resend_pending_marks(&runtime).await;
        Ok(account)
    }

    /// Removes a signed-in account, stops its tasks and forgets everything stored
    /// under it.
    pub async fn remove_account(&self, account: &AccountId) -> Result<(), StoreError> {
        if let Some(runtime) = self.accounts.write().await.remove(account) {
            runtime.stop();
        }
        let forgotten = account.clone();
        self.read(move |store| store.remove_account(&forgotten))
            .await?;
        self.push(Event::SpacesReset);
        Ok(())
    }

    /// Runs what keeps one account current, until the engine stops or the source ends.
    async fn keep_current(
        self: Arc<Self>,
        runtime: Arc<Runtime>,
        incoming: mpsc::Receiver<LiveEvent>,
    ) {
        let status: Arc<dyn Fn(LiveState) + Send + Sync> = {
            let engine = Arc::clone(&self);
            let runtime = Arc::clone(&runtime);
            Arc::new(move |state| engine.connection_changed(&runtime, state))
        };
        let live = {
            let source = Arc::clone(&runtime.source);
            let runtime = Arc::clone(&runtime);
            let status = Arc::clone(&status);
            tokio::spawn(async move {
                source.run_live(runtime.live.clone(), status).await;
            })
        };
        runtime.track(live);
        let activity = {
            let engine = Arc::clone(&self);
            let runtime = Arc::clone(&runtime);
            tokio::spawn(async move { engine.activity_loop(runtime).await })
        };
        runtime.track(activity);
        self.live_loop(&runtime, incoming).await;
    }

    /// Records a connection change and tells clients.
    fn connection_changed(&self, runtime: &Runtime, state: LiveState) {
        let (state, retry_in_ms) = match state {
            LiveState::Connecting => (AccountState::Connecting, None),
            LiveState::Live => (AccountState::Live, None),
            LiveState::Reconnecting { retry_in } => (
                AccountState::Reconnecting,
                retry_in.as_millis().try_into().ok(),
            ),
        };
        let connection = Connection {
            account: runtime.account.clone(),
            state,
            retry_in_ms,
        };
        let _ = runtime.connection.send(connection.clone());
        self.push(Event::Connection(connection));
        let account = runtime.account.clone();
        tokio::spawn({
            let store = Arc::clone(&self.store);
            async move {
                let _ = with_store(&store, move |store| {
                    store.set_account_state(&account, state)
                })
                .await;
            }
        });
    }
}
