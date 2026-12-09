//! What the engine needs from any source of work items.
//!
//! Slack implements this directly in this crate; a plugin will implement it through
//! its process. Everything arriving through this trait is already in the shared model.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use slackline_core::{Account, AccountId, Item, ItemPage, Key, Person, Reaction, Space, Unread};
use slackline_store::Position;
use tokio::sync::mpsc;

/// Why a source could not do what was asked. The message never holds credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// The network or the service is unreachable right now.
    Transport,
    /// The user has to sign in again.
    InvalidSession,
    /// The service asked to wait.
    RateLimited(Duration),
    /// The service understood and refused; the string says why, without a body.
    Rejected(String),
    /// The source cannot serve this request at all.
    Unavailable(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport => f.write_str("the source cannot be reached; check your connection"),
            Self::InvalidSession => {
                f.write_str("the session is invalid or expired; run auth login again")
            }
            Self::RateLimited(wait) => write!(f, "the source asked to wait {wait:?}"),
            Self::Rejected(reason) => f.write_str(reason),
            Self::Unavailable(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SourceError {}

/// Who the user is in a source, once the session is verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub account: Account,
}

/// Conversations and people, as a source lists them.
#[derive(Debug, Clone, Default)]
pub struct Directory {
    pub spaces: Vec<Space>,
    pub people: Vec<Person>,
}

/// A conversation's read state as the source reports it.
#[derive(Debug, Clone)]
pub struct SpaceActivity {
    pub space: Key,
    last_read: Option<DateTime<Utc>>,
    pub has_unreads: bool,
}

impl SpaceActivity {
    pub fn new(space: Key, last_read: Option<DateTime<Utc>>, has_unreads: bool) -> Self {
        Self {
            space,
            last_read,
            has_unreads,
        }
    }

    pub fn last_read(&self) -> Option<DateTime<Utc>> {
        self.last_read
    }
}

/// Search results with the conversation each item is in.
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub hits: Vec<(Item, Space)>,
    /// More matches exist than are returned.
    pub truncated: bool,
}

/// A change pushed by a source while it is connected.
#[derive(Debug, Clone)]
pub enum LiveEvent {
    Connected,
    /// A new item, or a newer copy of one.
    Item(Box<Item>),
    Deleted(Key),
    Reactions {
        item: Key,
        reactions: Vec<Reaction>,
    },
    Typing {
        space: Key,
        thread: Option<String>,
        person: Key,
    },
    /// Another client of the user's marked a conversation or thread read.
    Marked {
        space: Key,
        thread: Option<String>,
        last_read: Option<DateTime<Utc>>,
    },
}

/// Where a source's live connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveState {
    Connecting,
    Live,
    Reconnecting { retry_in: Duration },
}

#[async_trait]
pub trait Source: Send + Sync {
    /// The account this source serves, once [`Source::sign_in`] has succeeded.
    fn account(&self) -> Option<AccountId>;

    /// Verifies the session and says who the user is.
    async fn sign_in(&self) -> Result<Identity, SourceError>;

    /// Lists conversations and people.
    async fn directory(&self) -> Result<Directory, SourceError>;

    /// The read state of every conversation the source knows about.
    async fn activity(&self) -> Result<Vec<SpaceActivity>, SourceError>;

    /// A page of top-level items, oldest first and ending before `before`.
    async fn history(
        &self,
        space: &Key,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError>;

    /// A thread's first item and up to `limit` newest replies before `before`.
    async fn thread(
        &self,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError>;

    /// Posts a message. Never retried by the engine: a failed send may have arrived.
    async fn send(
        &self,
        space: &Key,
        thread: Option<&str>,
        text: &str,
    ) -> Result<Item, SourceError>;

    /// Adds or removes the viewer's reaction and returns the item's reactions as the
    /// source now counts them.
    async fn react(
        &self,
        space: &Key,
        item: &Key,
        emoji: &str,
        remove: bool,
    ) -> Result<Vec<Reaction>, SourceError>;

    /// Downloads a file preview the source's own hosts serve, with its session.
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceError>;

    /// Reports everything up to `item` as read.
    async fn mark_read(&self, position: &Position, item: &str) -> Result<(), SourceError>;

    /// How many items by others are unread since `after`, when known.
    async fn count_unread(
        &self,
        space: &Space,
        after: Option<DateTime<Utc>>,
    ) -> Result<Unread, SourceError>;

    /// Searches text written in the last `days` days.
    async fn search(&self, query: &str, days: u32) -> Result<SearchPage, SourceError>;

    /// Opens, or finds, the direct conversation with a person.
    async fn open_direct(&self, person: &Key) -> Result<Space, SourceError>;

    /// One conversation by id, for one that is not in the directory.
    async fn space(&self, key: &Key) -> Result<Option<Space>, SourceError>;

    /// Keeps a live connection until `events` closes, reporting `status` on the way.
    async fn run_live(
        &self,
        events: mpsc::Sender<LiveEvent>,
        status: Arc<dyn Fn(LiveState) + Send + Sync>,
    );
}

/// A conversation's id, for logs.
pub fn space_label(key: &Key) -> String {
    key.short()
}
