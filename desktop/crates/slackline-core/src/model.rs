//! Accounts, spaces, people, items and activity.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{AccountId, Key, SourceId};
use crate::relevance::RelevanceReason;
use crate::text::RichText;

/// All timestamps are UTC and serialize as RFC 3339.
pub type Timestamp = DateTime<Utc>;

/// One signed-in instance of a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    /// What the user calls it: the workspace or company name.
    pub label: String,
    /// A secondary hint such as `acme.slack.com`.
    pub detail: Option<String>,
    /// The signed-in person.
    pub me: Option<Key>,
    pub state: AccountState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    Connecting,
    /// Live events are arriving.
    Live,
    /// No live connection; polling keeps the data current.
    #[default]
    Polling,
    Reconnecting,
    Error,
}

/// A container of items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub key: Key,
    pub kind: SpaceKind,
    /// Short name, such as `release-planning` or `alice-chen`.
    pub name: String,
    /// What the interface shows, such as `#release-planning` or `Alice Chen, Bob`.
    pub title: String,
    pub muted: bool,
    pub unread: Unread,
    pub last_activity: Option<Timestamp>,
    /// The last item the source reports as read, before any local pending mark.
    pub last_read: Option<Timestamp>,
    pub link: Option<String>,
    /// A sidebar grouping name provided by the source, when it has one.
    pub section: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceKind {
    Channel,
    PrivateChannel,
    DirectMessage,
    GroupDirectMessage,
    Project,
    Board,
    #[default]
    Other,
}

impl SpaceKind {
    /// Direct and group direct messages always address the user.
    pub fn is_direct(&self) -> bool {
        matches!(self, Self::DirectMessage | Self::GroupDirectMessage)
    }

    /// Conversations list their items by time; Projects (GitLab) and Boards (Monday.com)
    /// list open work by state.
    pub fn is_conversation(&self) -> bool {
        matches!(
            self,
            Self::Channel
                | Self::PrivateChannel
                | Self::DirectMessage
                | Self::GroupDirectMessage
                | Self::Other
        )
    }
}

/// How much is unread. Sources often know only a lower bound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub lower_bound: u32,
    /// The true count may be higher.
    pub has_more: bool,
}

impl Unread {
    pub const NONE: Self = Self {
        lower_bound: 0,
        has_more: false,
    };

    pub fn at_least(count: u32) -> Self {
        Self {
            lower_bound: count,
            has_more: false,
        }
    }

    pub fn is_unread(&self) -> bool {
        self.lower_bound > 0 || self.has_more
    }

    /// `3`, `3+` or an empty string.
    pub fn label(&self) -> String {
        if self.lower_bound == 0 && !self.has_more {
            String::new()
        } else {
            format!(
                "{}{}",
                self.lower_bound,
                if self.has_more { "+" } else { "" }
            )
        }
    }
}

/// Someone who writes items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub key: Key,
    pub display_name: String,
    pub full_name: Option<String>,
    pub title: Option<String>,
    pub avatar: Option<String>,
    pub is_bot: bool,
}

impl Person {
    pub fn name(&self) -> &str {
        self.display_name.as_str()
    }
}

/// The unit of content: a message, a thread reply, a merge request, a board item.
///
/// `key.id` is the source's own identifier. For Slack it is the message `ts`, which
/// also serves as the pagination cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub key: Key,
    pub space: Key,
    /// The first item of the thread this item belongs to, when it is in one.
    pub thread: Option<String>,
    /// Whether this item is a reply inside the thread named by `thread`.
    pub is_reply: bool,
    /// Reply count shown on a thread's first item.
    pub reply_count: u32,
    pub kind: ItemKind,
    pub author: Option<Key>,
    pub body: RichText,
    pub attachments: Vec<Attachment>,
    pub reactions: Vec<Reaction>,
    pub created: Timestamp,
    pub edited: Option<Timestamp>,
    pub state: ItemState,
    pub link: Option<String>,
    /// What the item asks of the viewer, known from source facts such as an
    /// assignment, never from reading the text.
    pub asks: Vec<Ask>,
    /// Whether the viewer already took part in this item or its thread.
    pub following: bool,
    pub relevance: Relevance,
    #[serde(default)]
    pub relevance_reasons: Vec<RelevanceReason>,
}

impl Item {
    pub fn is_root(&self) -> bool {
        !self.is_reply
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    #[default]
    Message,
    MergeRequest,
    Issue,
    Comment,
    /// A Monday.com item.
    BoardItem,
    Activity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    #[default]
    Active,
    Open,
    InProgress,
    Merged,
    Closed,
    Done,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// Review or approve, for example a merge request where the viewer is a reviewer.
    Review,
    /// Act on it, for example an assigned issue or board item.
    Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub name: String,
    pub count: u32,
    pub includes_me: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub kind: AttachmentKind,
    pub title: String,
    /// Where the client opens it: a Slack file link or an external URL.
    pub link: Option<String>,
    /// An image the client may show inline.
    pub preview_url: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Video,
    Audio,
    Document,
    Link,
    Other,
}

/// How much an item concerns the viewer. Decided by [`classify`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relevance {
    #[default]
    Fyi,
    Following,
    NeedsYou,
}

impl Relevance {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Following => "Following",
            Self::Fyi => "FYI",
        }
    }
}

/// A generated summary of a conversation, thread or the unread items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub kind: SummaryKind,
    pub generated_at: Timestamp,
    /// Markdown.
    pub body: String,
    /// The input had to be cut to fit the provider's limits.
    pub partial: bool,
    /// The newest item the summary covers.
    pub through: Option<Timestamp>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryKind {
    Conversation,
    Thread,
    CatchUp,
    Unreads,
}

/// A change worth surfacing in a feed, across sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// Unique per account.
    pub id: String,
    pub account: AccountId,
    pub kind: ActivityKind,
    pub at: Timestamp,
    pub item: Option<Key>,
    pub space: Option<Key>,
    pub actor: Option<Key>,
    pub relevance: Relevance,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Posted,
    Replied,
    Mentioned,
    Edited,
    /// This is a removal: the item no longer exists.
    Deleted,
    Assigned,
    ReviewRequested,
    StateChanged,
    Commented,
    Reacted,
    Other,
}

/// A message the user is still writing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub space: Key,
    /// `None` for the conversation composer.
    pub thread: Option<String>,
    pub text: String,
    pub updated_at: Timestamp,
}

/// A page of items, newest last, with a cursor for the page before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemPage {
    pub items: Vec<Item>,
    /// An older page exists; pass this as `before`.
    pub next_cursor: Option<String>,
}

impl ItemPage {
    pub fn cursor(&self) -> Option<&str> {
        self.next_cursor.as_deref()
    }
}

impl Space {
    /// A stand-in for a conversation the engine has no details for yet.
    pub fn placeholder(key: Key) -> Self {
        Self {
            kind: SpaceKind::Other,
            name: key.id.clone(),
            title: key.id.clone(),
            key,
            muted: false,
            unread: Unread::NONE,
            last_activity: None,
            last_read: None,
            link: None,
            section: None,
        }
    }
}

pub fn source_of(account: &AccountId) -> Option<SourceId> {
    account.source()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountId {
        AccountId::parse("slack:T1").unwrap()
    }

    #[test]
    fn unread_labels_match_the_terminal_client() {
        assert_eq!(Unread::NONE.label(), "");
        assert_eq!(Unread::at_least(3).label(), "3");
        assert!(!Unread::at_least(1).has_more);
        let bound = Unread {
            lower_bound: 1,
            has_more: true,
        };
        assert_eq!(bound.label(), "1+");
        assert!(bound.is_unread());
        let only_more = Unread {
            lower_bound: 0,
            has_more: true,
        };
        assert!(only_more.is_unread());
    }

    #[test]
    fn source_of_account_is_its_prefix() {
        assert_eq!(source_of(&account()).unwrap().as_str(), "slack");
    }

    #[test]
    fn items_round_trip_through_json() {
        let mut item = Item {
            key: Key::new(account(), "1700000000.000100"),
            space: Key::new(account(), "C1"),
            thread: None,
            is_reply: false,
            reply_count: 0,
            kind: ItemKind::MergeRequest,
            author: Some(Key::new(account(), "U1")),
            body: RichText::plain("Merge this"),
            attachments: Vec::new(),
            reactions: Vec::new(),
            created: Timestamp::from_timestamp(1_700_000_000, 100_000).unwrap(),
            edited: None,
            state: ItemState::InProgress,
            link: Some("https://gitlab.com/team/api/-/merge_requests/1".into()),
            asks: vec![Ask::Review],
            following: true,
            relevance: Relevance::NeedsYou,
            relevance_reasons: vec![RelevanceReason::ReviewRequested],
        };
        let json = serde_json::to_string(&item).unwrap();
        let back: Item = serde_json::from_str(&json).unwrap();
        assert_eq!(back, item);
        item.relevance_reasons.clear();
        let trimmed = json.replace(r#","relevance_reasons":["review_requested"]"#, "");
        let back: Item = serde_json::from_str(&trimmed).unwrap();
        assert_eq!(back.relevance, Relevance::NeedsYou);
        assert!(back.relevance_reasons.is_empty());
    }

    #[test]
    fn timestamps_serialize_as_rfc3339() {
        let at = Timestamp::from_timestamp(1_700_000_000, 0).unwrap();
        assert_eq!(
            serde_json::to_string(&at).unwrap(),
            r#""2023-11-14T22:13:20Z""#
        );
    }

    #[test]
    fn item_page_exposes_its_cursor() {
        let page = ItemPage::default();
        assert_eq!(page.cursor(), None);
        let older = ItemPage {
            items: Vec::new(),
            next_cursor: Some("1".into()),
        };
        assert_eq!(older.cursor(), Some("1"));
    }
}
