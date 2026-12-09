//! The client side of the socket protocol: requests a client sends, results it gets
//! back, and events the daemon pushes to it.
//!
//! A request is JSON-RPC 2.0 shaped:
//!
//! ```json
//! {"id":1,"method":"spaces.list","source":"slack"}
//! {"id":2,"method":"history","space":{"account":"slack:T1","id":"C1"},"before":null}
//! ```
//!
//! Errors carry a code from [`RpcError`] and a message that never includes credentials.

use serde::{Deserialize, Serialize};
use slackline_core::{
    Account, AccountId, AccountState, Item, ItemPage, Key, Person, PluginStatus, Space, Summary,
};

/// Bump on a change older clients cannot understand.
pub const CLIENT_PROTOCOL: u32 = 1;

/// Identifies a request so its response can be matched to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(u64),
    Text(String),
}

/// A call from a client. The method name is the tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum ClientCall {
    /// Checks that the daemon answers.
    Ping,
    /// The protocol version, the signed-in accounts and their connection state.
    Session,
    /// Conversations, projects and boards. One source when `source` is given.
    SpacesList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// Items of a conversation, oldest first. `before` is an item id from a previous page.
    History {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// A thread's root and replies.
    Thread {
        space: Key,
        root: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    Send {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        text: String,
    },
    /// Saves what the user is still writing. Empty text removes the draft.
    DraftSave {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        text: String,
    },
    /// Reads a draft back; the text is empty when there is none.
    DraftGet {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    /// Downloads a file preview through the daemon, which owns the session.
    Fetch { url: String },
    /// Opens, or finds, the direct conversation with a person.
    OpenDirect { person: Key },
    /// Reports items read, up to and including `item`.
    MarkRead {
        space: Key,
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    React {
        space: Key,
        item: Key,
        emoji: String,
        remove: bool,
    },
    /// Fuzzy search over conversation titles and people's names.
    Find { query: String },
    /// Everyone in one account, for resolving authors.
    People { account: AccountId },
    /// Full-text search over messages.
    Search {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// The client is typing in a conversation.
    Typing { space: Key },
    /// Threads the user follows, across conversations.
    Threads,
    /// The summary already stored for a conversation or thread, if any.
    Summary {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    /// Asks the model for a new summary of a conversation or thread and stores it.
    Summarize {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    /// The most recent catch-up across unread conversations, if any.
    CatchUp,
    /// Asks the model for a new catch-up across unread conversations and stores it.
    CatchUpRun,
    /// Asks the model to sort each unread conversation by what it asks of the reader.
    UnreadsRun,
    /// Asks the assistant a question about the conversations.
    Assistant { question: String },
    /// Asks the daemon to stop. It answers first, then closes every connection.
    Shutdown,
}

/// A request as it travels on the socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: RequestId,
    #[serde(flatten)]
    pub call: ClientCall,
}

impl Request {
    pub fn new(id: impl Into<RequestId>, call: ClientCall) -> Self {
        Self {
            id: id.into(),
            call,
        }
    }
}

impl From<u64> for RequestId {
    fn from(value: u64) -> Self {
        Self::Number(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

/// Error codes. The negative ones are the JSON-RPC standard codes.

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RpcError {}

impl RpcError {
    pub const PARSE: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL: i32 = -32603;
    /// The source cannot be reached right now; retry later.
    pub const UNAVAILABLE: i32 = 1001;
    pub const NOT_SIGNED_IN: i32 = 1002;
    pub const RATE_LIMITED: i32 = 1003;
    pub const SOURCE_ERROR: i32 = 1004;

    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL, message)
    }

    /// Keeps judgement out of the wire: codes compare, messages only display.
    pub fn is(&self, code: i32) -> bool {
        self.code == code
    }
}

/// A response to one request. Exactly one of `result` and `error` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response<T> {
    pub id: RequestId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl<T> Response<T> {
    pub fn ok(id: impl Into<RequestId>, result: T) -> Self {
        Self {
            id: id.into(),
            result: Some(result),
            error: None,
        }
    }

    pub fn failed(id: impl Into<RequestId>, error: RpcError) -> Self {
        Self {
            id: id.into(),
            result: None,
            error: Some(error),
        }
    }
}

/// Answers [`ClientCall::Ping`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    pub protocol: u32,
}

/// Answers [`ClientCall::Session`]. Sent again whenever an account's state changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub protocol: u32,
    pub daemon_version: String,
    /// No source is contacted; sample data is served.
    pub demo: bool,
    pub accounts: Vec<Account>,
    pub plugins: Vec<PluginStatus>,
}

/// Answers [`ClientCall::SpacesList`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spaces {
    pub spaces: Vec<Space>,
}

/// Answers [`ClientCall::History`] and [`ClientCall::Thread`].
pub type History = ItemPage;

/// Answers [`ClientCall::People`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct People {
    pub people: Vec<Person>,
}

/// Answers [`ClientCall::Find`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindResults {
    pub spaces: Vec<Space>,
    pub people: Vec<Person>,
}

/// Answers [`ClientCall::Search`]. `spaces` covers every conversation an item is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResults {
    pub items: Vec<Item>,
    pub spaces: Vec<Space>,
    /// More matches exist than are returned.
    pub truncated: bool,
}

/// Answers [`ClientCall::Fetch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fetched {
    pub url: String,
    pub mime: Option<String>,
    pub data: Vec<u8>,
}

/// Answers [`ClientCall::DraftGet`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub text: String,
}

/// Answers a request that only needed an acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub ok: bool,
}

impl Ack {
    pub const YES: Self = Self { ok: true };
}

/// Answer to [`ClientCall::Threads`].
/// Answers [`ClientCall::UnreadsRun`]: one block per unread conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummaries {
    pub channels: Vec<ChannelSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub space: Key,
    /// `To reply`, `To do`, `Decisions and updates` or `FYI`.
    pub bucket: String,
    /// Markdown.
    pub body: String,
}

/// Answers [`ClientCall::Assistant`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantReply {
    /// Markdown.
    pub body: String,
    /// The conversations that were read.
    pub conversations: Vec<Key>,
    /// The question ran out of reading before the model was satisfied.
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadsPage {
    pub items: Vec<Item>,
    /// An older page exists.
    pub next_cursor: Option<String>,
}

/// Where a connection to a source stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub account: AccountId,
    pub state: AccountState,
    /// For `polling` and `reconnecting`: when the next attempt is due, in milliseconds.
    pub retry_in_ms: Option<u64>,
}

/// An event the daemon pushes to every connected client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// A source's connection changed.
    Connection(Connection),
    /// A new item arrived.
    ItemCreated {
        item: Item,
    },
    /// An existing item changed, for example an edit or a new reaction.
    ItemUpdated {
        item: Item,
    },
    ItemDeleted {
        key: Key,
    },
    /// A conversation's unread count, title or order changed.
    SpaceUpdated {
        space: Space,
    },
    /// Many conversations changed; fetch the list again.
    SpacesReset,
    Typing {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        people: Vec<Key>,
    },
    /// People were added or changed.
    PeopleUpdated {
        people: Vec<Person>,
    },
    SummaryReady {
        space: Key,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        summary: Summary,
    },
    PluginsChanged {
        plugins: Vec<PluginStatus>,
    },
    /// Something the user should know, shown once in the status line.
    Notice {
        message: String,
    },
    /// A catch-up across unread conversations has been written; `None` when the
    /// attempt failed and the previous one, if any, stays.
    CatchUpReady {
        summary: Option<Summary>,
    },
    /// The daemon is stopping; clients reconnect on their own.
    Shutdown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use slackline_core::{ItemKind, Relevance, RichText, Unread};

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let text = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("cannot read back {text}: {error}"));
        assert_eq!(&back, value);
        back
    }

    fn space() -> Space {
        Space {
            key: Key::new(AccountId::parse("slack:T1").unwrap(), "C1"),
            kind: slackline_core::SpaceKind::Channel,
            name: "general".into(),
            title: "#general".into(),
            muted: false,
            unread: Unread {
                lower_bound: 1,
                has_more: true,
            },
            last_activity: None,
            last_read: None,
            link: Some("https://acme.slack.com/archives/C1".into()),
            section: Some("Teams".into()),
        }
    }

    #[test]
    fn requests_carry_the_method_name_and_flat_parameters() {
        let request = Request::new(
            7,
            ClientCall::History {
                space: space().key,
                before: None,
                limit: Some(30),
            },
        );
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(
            text,
            r#"{"id":7,"method":"history","space":{"account":"slack:T1","id":"C1"},"limit":30}"#
        );
        let back: Request = serde_json::from_str(&text).unwrap();
        assert_eq!(back, request);

        let ping = serde_json::to_string(&Request::new("a", ClientCall::Ping)).unwrap();
        assert_eq!(ping, r#"{"id":"a","method":"ping"}"#);
        let spaces =
            serde_json::to_string(&Request::new(1, ClientCall::SpacesList { source: None }))
                .unwrap();
        assert_eq!(spaces, r#"{"id":1,"method":"spaces_list"}"#);
    }

    #[test]
    fn every_call_round_trips() {
        let key = space().key;
        let calls = [
            ClientCall::Ping,
            ClientCall::Session,
            ClientCall::SpacesList {
                source: Some("gitlab".into()),
            },
            ClientCall::History {
                space: key.clone(),
                before: Some("1700000000.1".into()),
                limit: None,
            },
            ClientCall::Thread {
                space: key.clone(),
                root: "1700000000.1".into(),
                before: None,
                limit: None,
            },
            ClientCall::Send {
                space: key.clone(),
                thread: Some("1700000000.1".into()),
                text: "hello".into(),
            },
            ClientCall::DraftSave {
                space: key.clone(),
                thread: Some("1700000000.1".into()),
                text: "half written".into(),
            },
            ClientCall::DraftGet {
                space: key.clone(),
                thread: None,
            },
            ClientCall::Fetch {
                url: "https://files.slack.com/files-tmb/T1/shot_360.png".into(),
            },
            ClientCall::OpenDirect {
                person: key.clone(),
            },
            ClientCall::MarkRead {
                space: key.clone(),
                item: "1700000000.2".into(),
                thread: None,
            },
            ClientCall::React {
                space: key.clone(),
                item: key.clone(),
                emoji: "eyes".into(),
                remove: false,
            },
            ClientCall::Find {
                query: "ali".into(),
            },
            ClientCall::People {
                account: AccountId::parse("slack:T1").unwrap(),
            },
            ClientCall::Search {
                query: "release".into(),
                limit: Some(50),
            },
            ClientCall::Typing { space: key.clone() },
            ClientCall::Threads,
            ClientCall::Summary {
                space: key.clone(),
                thread: None,
            },
            ClientCall::Summarize {
                space: key.clone(),
                thread: Some("1700000000.1".into()),
            },
            ClientCall::CatchUp,
            ClientCall::CatchUpRun,
            ClientCall::UnreadsRun,
            ClientCall::Assistant {
                question: "what did we decide?".into(),
            },
            ClientCall::Shutdown,
        ];
        for call in calls {
            round_trip(&Request::new(1, call));
        }
    }

    #[test]
    fn unknown_methods_and_bad_parameters_are_errors() {
        let unknown = serde_json::from_str::<Request>(r#"{"id":1,"method":"teleport"}"#);
        assert!(unknown.is_err());
        let missing = serde_json::from_str::<Request>(r#"{"id":1,"method":"history"}"#);
        assert!(missing.is_err());
        let wrong_type =
            serde_json::from_str::<Request>(r#"{"id":1,"method":"history","space":"C1"}"#);
        assert!(wrong_type.is_err());
        let no_id = serde_json::from_str::<Request>(r#"{"method":"ping"}"#);
        assert!(no_id.is_err());
    }

    #[test]
    fn responses_hold_either_a_result_or_an_error() {
        let ok: Response<Pong> = Response::ok(3, Pong { protocol: 1 });
        let text = serde_json::to_string(&ok).unwrap();
        assert_eq!(text, r#"{"id":3,"result":{"protocol":1}}"#);
        round_trip(&ok);

        let failed: Response<Pong> =
            Response::failed("x", RpcError::invalid_params("limit is too large"));
        let text = serde_json::to_string(&failed).unwrap();
        assert_eq!(
            text,
            r#"{"id":"x","error":{"code":-32602,"message":"limit is too large"}}"#
        );
        round_trip(&failed);
        assert!(RpcError::internal("x").is(RpcError::INTERNAL));
    }

    #[test]
    fn events_are_tagged_by_name() {
        let item = Item {
            key: Key::new(AccountId::parse("slack:T1").unwrap(), "1"),
            space: space().key,
            thread: None,
            is_reply: false,
            reply_count: 0,
            kind: ItemKind::Message,
            author: None,
            body: RichText::plain("hi"),
            attachments: Vec::new(),
            reactions: Vec::new(),
            created: chrono::DateTime::UNIX_EPOCH,
            edited: None,
            state: Default::default(),
            link: None,
            asks: Vec::new(),
            following: false,
            relevance: Relevance::Fyi,
            relevance_reasons: Vec::new(),
        };
        let event = Event::ItemCreated { item: item.clone() };
        let text = serde_json::to_string(&event).unwrap();
        assert!(
            text.starts_with(r#"{"event":"item_created","item":{"key":"#),
            "{text}"
        );
        round_trip(&event);

        let connection = Event::Connection(Connection {
            account: AccountId::parse("slack:T1").unwrap(),
            state: AccountState::Reconnecting,
            retry_in_ms: Some(2000),
        });
        let text = serde_json::to_string(&connection).unwrap();
        assert_eq!(
            text,
            r#"{"event":"connection","account":"slack:T1","state":"reconnecting","retry_in_ms":2000}"#
        );
        round_trip(&connection);

        round_trip(&Event::SpacesReset);
        round_trip(&Event::CatchUpReady { summary: None });
        round_trip(&Event::Shutdown);
        round_trip(&Event::ItemDeleted { key: item.key });
        round_trip(&Event::SpaceUpdated { space: space() });
        round_trip(&Event::Notice {
            message: "Slack is rate limiting; retrying in 30s".into(),
        });
    }

    #[test]
    fn result_types_round_trip() {
        round_trip(&SessionInfo {
            protocol: CLIENT_PROTOCOL,
            daemon_version: "0.1.0".into(),
            demo: false,
            accounts: Vec::new(),
            plugins: Vec::new(),
        });
        round_trip(&Spaces {
            spaces: vec![space()],
        });
        round_trip(&FindResults {
            spaces: Vec::new(),
            people: Vec::new(),
        });
        round_trip(&SearchResults {
            items: Vec::new(),
            spaces: Vec::new(),
            truncated: true,
        });
        round_trip(&Ack::YES);
        round_trip(&ThreadsPage {
            items: Vec::new(),
            next_cursor: None,
        });
    }
}
