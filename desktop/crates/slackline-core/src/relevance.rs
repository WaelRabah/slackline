//! Decides how much an item concerns the viewer.
//!
//! Relevance comes from facts a source holds (who is mentioned, who is assigned, what
//! the viewer replied to). A source never infers it from what a message seems to say.

use serde::{Deserialize, Serialize};

use crate::model::{Ask, Item, Relevance, Space, SpaceKind};

/// The person using the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    pub me: crate::Key,
}

/// Why an item has its relevance. Shown to explain a classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelevanceReason {
    /// The viewer is mentioned in the text.
    Mention,
    /// `@here`, `@channel` or `@everyone` in a conversation that is not a direct message.
    Broadcast,
    DirectMessage,
    GroupDirectMessage,
    /// The viewer took part in this item or its thread.
    ThreadFollowed,
    ReviewRequested,
    ActionRequested,
}

impl RelevanceReason {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Mention => "mentions you",
            Self::Broadcast => "mentions the channel",
            Self::DirectMessage => "direct message",
            Self::GroupDirectMessage => "group message",
            Self::ThreadFollowed => "thread you follow",
            Self::ReviewRequested => "review requested",
            Self::ActionRequested => "assigned to you",
        }
    }
}

/// What a source knows about an item and the viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub author_is_me: bool,
    pub mentions_me: bool,
    pub broadcast: bool,
    pub review_requested: bool,
    pub action_requested: bool,
    pub following: bool,
}

impl Facts {
    /// Reads the facts from an item's body, `asks` and `following`.
    pub fn of(item: &Item, space: &Space, viewer: &Viewer) -> Self {
        let mentions = item.body.mentions();
        let mentions_me = mentions
            .iter()
            .any(|m| matches!(m, crate::text::Mention::Person(key) if key == &viewer.me));
        let broadcast = !space.kind.is_direct()
            && mentions.iter().any(|m| {
                matches!(
                    m,
                    crate::text::Mention::Here
                        | crate::text::Mention::Channel
                        | crate::text::Mention::Everyone
                )
            });
        Self {
            author_is_me: item.author.as_ref() == Some(&viewer.me),
            mentions_me,
            broadcast,
            review_requested: item.asks.contains(&Ask::Review),
            action_requested: item.asks.contains(&Ask::Action),
            following: item.following,
        }
    }
}

/// Returns the relevance of an item and every reason for it.
pub fn decide(kind: SpaceKind, facts: &Facts) -> (Relevance, Vec<RelevanceReason>) {
    use RelevanceReason as Reason;
    let mut reasons = Vec::new();
    if !facts.author_is_me {
        match kind {
            SpaceKind::DirectMessage => reasons.push(Reason::DirectMessage),
            SpaceKind::GroupDirectMessage => reasons.push(Reason::GroupDirectMessage),
            _ => {}
        }
        if facts.mentions_me {
            reasons.push(Reason::Mention);
        }
        if facts.broadcast {
            reasons.push(Reason::Broadcast);
        }
        if facts.review_requested {
            reasons.push(Reason::ReviewRequested);
        }
        if facts.action_requested {
            reasons.push(Reason::ActionRequested);
        }
    }
    if !reasons.is_empty() {
        return (Relevance::NeedsYou, reasons);
    }
    if facts.following {
        reasons.push(Reason::ThreadFollowed);
        return (Relevance::Following, reasons);
    }
    (Relevance::Fyi, reasons)
}

/// Fills in `item.relevance` and `item.relevance_reasons`.
pub fn classify(item: &mut Item, space: &Space, viewer: &Viewer) {
    let (relevance, reasons) = decide(space.kind, &Facts::of(item, space, viewer));
    item.relevance = relevance;
    item.relevance_reasons = reasons;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;
    use crate::ids::AccountId;
    use crate::model::{Item, ItemKind, Unread};
    use crate::text::{Block, Mention, RichText, Span};
    use chrono::Utc;

    fn key(id: &str) -> Key {
        Key::new(AccountId::parse("slack:T1").unwrap(), id)
    }

    fn space(kind: SpaceKind) -> Space {
        Space {
            key: key("C1"),
            kind,
            name: "c".into(),
            title: "#c".into(),
            muted: false,
            unread: Unread::NONE,
            last_activity: None,
            last_read: None,
            link: None,
            section: None,
        }
    }

    fn item(body: RichText, author: Key) -> Item {
        Item {
            key: key("1"),
            space: key("C1"),
            thread: None,
            is_reply: false,
            reply_count: 0,
            kind: ItemKind::Message,
            author: Some(author),
            body,
            attachments: Vec::new(),
            reactions: Vec::new(),
            created: Utc::now(),
            edited: None,
            state: Default::default(),
            link: None,
            asks: Vec::new(),
            following: false,
            relevance: Relevance::Fyi,
            relevance_reasons: Vec::new(),
        }
    }

    fn mentioning(mention: Option<Mention>) -> RichText {
        RichText {
            blocks: vec![Block::Paragraph(vec![Span {
                text: "@x".into(),
                style: Default::default(),
                link: None,
                mention,
            }])],
        }
    }

    fn classified(item: &mut Item, kind: SpaceKind) -> (Relevance, Vec<RelevanceReason>) {
        let viewer = Viewer { me: key("ME") };
        classify(item, &space(kind), &viewer);
        (item.relevance, item.relevance_reasons.clone())
    }

    #[test]
    fn plain_channel_message_is_fyi() {
        let (relevance, reasons) = classified(
            &mut item(RichText::plain("hello"), key("U9")),
            SpaceKind::Channel,
        );
        assert_eq!(relevance, Relevance::Fyi);
        assert!(reasons.is_empty());
    }

    #[test]
    fn own_messages_are_never_flagged() {
        let mut own_mention = item(mentioning(Some(Mention::Person(key("ME")))), key("ME"));
        own_mention.asks.push(Ask::Review);
        for kind in [
            SpaceKind::Channel,
            SpaceKind::DirectMessage,
            SpaceKind::Project,
        ] {
            assert_eq!(classified(&mut own_mention, kind).0, Relevance::Fyi);
        }
    }

    #[test]
    fn direct_messages_need_you() {
        let (relevance, reasons) = classified(
            &mut item(RichText::plain("hey"), key("U9")),
            SpaceKind::DirectMessage,
        );
        assert_eq!(relevance, Relevance::NeedsYou);
        assert_eq!(reasons, vec![RelevanceReason::DirectMessage]);
    }

    #[test]
    fn mentions_and_broadcasts() {
        let (relevance, reasons) = classified(
            &mut item(mentioning(Some(Mention::Person(key("ME")))), key("U9")),
            SpaceKind::Channel,
        );
        assert_eq!(relevance, Relevance::NeedsYou);
        assert_eq!(reasons, vec![RelevanceReason::Mention]);

        let broadcast = classified(
            &mut item(mentioning(Some(Mention::Channel)), key("U9")),
            SpaceKind::PrivateChannel,
        );
        assert_eq!(broadcast.1, vec![RelevanceReason::Broadcast]);

        let half = classified(
            &mut item(mentioning(Some(Mention::Here)), key("U9")),
            SpaceKind::Channel,
        );
        assert_eq!(half.1, vec![RelevanceReason::Broadcast]);
    }

    #[test]
    fn asks_override_following() {
        let mut review = item(RichText::plain("cliff"), key("U9"));
        review.asks.push(Ask::Review);
        review.following = true;
        let (relevance, reasons) = classified(&mut review, SpaceKind::Project);
        assert_eq!(relevance, Relevance::NeedsYou);
        assert_eq!(reasons, vec![RelevanceReason::ReviewRequested]);

        let mut action = item(RichText::plain("ship"), key("U9"));
        action.asks.push(Ask::Action);
        assert_eq!(
            classified(&mut action, SpaceKind::Board).1,
            vec![RelevanceReason::ActionRequested]
        );
    }

    #[test]
    fn followed_items_rank_between() {
        let mut followed = item(RichText::plain("update"), key("U9"));
        followed.following = true;
        let (relevance, reasons) = classified(&mut followed, SpaceKind::Channel);
        assert_eq!(relevance, Relevance::Following);
        assert_eq!(reasons, vec![RelevanceReason::ThreadFollowed]);
        assert!(
            Relevance::Fyi < Relevance::Following && Relevance::Following < Relevance::NeedsYou
        );
    }
}
