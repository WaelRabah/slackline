//! An offline workspace for the desktop window: sample conversations, threads,
//! reactions and a scripted stream of incoming messages.
//!
//! It needs no credentials and makes no network requests. Its data lives in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Duration as Span, Utc};
use slackline_core::{
    Account, AccountId, AccountState, Attachment, AttachmentKind, Item, ItemKind, ItemPage,
    ItemState, Key, Person, Reaction, Relevance, RichText, Space, SpaceKind, Unread,
};
use slackline_slack::mrkdwn;
use tokio::sync::mpsc;

use crate::source::{
    Directory, Identity, LiveEvent, LiveState, SearchPage, Source, SourceError, SpaceActivity,
};
use slackline_store::Position;

/// The account id of the demo workspace.
pub const TEAM: &str = "slack:demo";
const DEMO_IMAGE: &str = "demo:chart.png";

fn account() -> AccountId {
    AccountId::parse(TEAM).expect("a valid account id")
}

fn key(id: &str) -> Key {
    Key::new(account(), id)
}

#[derive(Default)]
struct Inner {
    spaces: Vec<Space>,
    people: Vec<Person>,
    items: Vec<Item>,
    next: u64,
    reactions: HashMap<String, Vec<Reaction>>,
}

/// The demo workspace. Cheap to share.
pub struct Demo {
    inner: Mutex<Inner>,
    script: Mutex<Option<mpsc::Receiver<LiveEvent>>>,
    inject: mpsc::Sender<LiveEvent>,
    shared: std::sync::Weak<Demo>,
}

impl Demo {
    /// Creates the workspace with its sample conversations.
    pub fn new() -> Arc<Self> {
        let (inject, receiver) = mpsc::channel(64);
        let demo = Arc::new_cyclic(|shared| Self {
            inner: Mutex::new(Inner::default()),
            script: Mutex::new(Some(receiver)),
            inject,
            shared: shared.clone(),
        });
        seed(&demo.inner);
        demo
    }

    /// Feeds one live event to the workspace, as Slack would push it.
    pub fn push(&self, event: LiveEvent) {
        let _ = self.inject.try_send(event);
    }

    /// Plays the scripted stream until the returned task is dropped or cancelled.
    pub fn play(&self) -> tokio::task::JoinHandle<()> {
        let demo = self
            .shared
            .upgrade()
            .expect("the demo is alive while it is shared");
        tokio::spawn(async move {
            loop {
                for entry in script() {
                    tokio::time::sleep(Duration::from_secs(20)).await;
                    if let Some(typing) = entry.typing {
                        demo.push(typing);
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                    demo.push(LiveEvent::Item(Box::new(entry.item)));
                }
            }
        })
    }
}

struct ScriptEntry {
    typing: Option<LiveEvent>,
    item: Item,
}

fn script() -> Vec<ScriptEntry> {
    let mut make = Maker::default();
    vec![
        ScriptEntry {
            typing: Some(typing("CGENERAL", "UALICE")),
            item: make
                .message(
                    "CGENERAL",
                    0,
                    "UALICE",
                    "Standup notes are up: https://notes.example.test/standup",
                    &[],
                )
                .with_reaction("+1", 2),
        },
        ScriptEntry {
            typing: None,
            item: make.message(
                "CALERTS",
                0,
                "B:deploy",
                "Deploy finished: api@2026.12.09-3 in 2m 41s",
                &[link(
                    "api@2026.12.09-3",
                    "https://deploy.example.test/runs/33012",
                )],
            ),
        },
        ScriptEntry {
            typing: Some(typing("DBOB", "UBOB")),
            item: make.message(
                "DBOB",
                0,
                "UBOB",
                "Thanks for the review! Merging now :rocket:",
                &[],
            ),
        },
        ScriptEntry {
            typing: Some(typing("CRELEASE", "UPRIYA")),
            item: make.message(
                "CRELEASE",
                0,
                "UPRIYA",
                "<@UME> the rollback drill still needs an owner. Could you take it?",
                &[],
            ),
        },
    ]
}

fn typing(space: &str, person: &str) -> LiveEvent {
    LiveEvent::Typing {
        space: key(space),
        thread: None,
        person: key(person),
    }
}

/// Builds demo items with rising timestamps below `since`.
#[derive(Default)]
struct Maker {
    used: u64,
}

impl Maker {
    fn message(
        &mut self,
        space: &str,
        seconds_ago: i64,
        author: &str,
        text: &str,
        attachments: &[Attachment],
    ) -> Item {
        let created =
            Utc::now() - Span::seconds(seconds_ago) + Span::milliseconds(self.used as i64);
        self.used += 1;
        let body = mrkdwn::parse(text, &names(), &account());
        item(space, &created, author, body, attachments)
    }
}

fn link(title: &str, url: &str) -> Attachment {
    Attachment {
        kind: AttachmentKind::Link,
        title: title.to_string(),
        link: slackline_core::safe_link(url),
        preview_url: None,
        mime: None,
        size: None,
    }
}

fn item(
    space: &str,
    created: &DateTime<Utc>,
    author: &str,
    body: RichText,
    attachments: &[Attachment],
) -> Item {
    let id = format!(
        "{}.{:06}",
        created.timestamp(),
        created.timestamp_subsec_micros()
    );
    Item {
        key: key(&id),
        space: key(space),
        thread: None,
        is_reply: false,
        reply_count: 0,
        kind: ItemKind::Message,
        author: Some(key(author)),
        body,
        attachments: attachments.to_vec(),
        reactions: Vec::new(),
        created: *created,
        edited: None,
        state: ItemState::Active,
        link: Some(format!(
            "https://acme.slack.com/archives/{space}/p{}",
            id.replace('.', "")
        )),
        asks: Vec::new(),
        following: false,
        relevance: Relevance::Fyi,
        relevance_reasons: Vec::new(),
    }
}

trait WithReaction: Sized {
    fn with_reaction(self, name: &str, count: u32) -> Self;
}

impl WithReaction for Item {
    fn with_reaction(mut self, name: &str, count: u32) -> Self {
        self.reactions.push(Reaction {
            name: name.to_string(),
            count,
            includes_me: false,
        });
        self
    }
}

fn names() -> mrkdwn::Names {
    mrkdwn::Names {
        users: HashMap::from([("UME".to_string(), "you".to_string())]),
        channels: HashMap::new(),
        aliases: HashMap::new(),
    }
}

fn person(id: &str, name: &str, title: Option<&str>, bot: bool) -> Person {
    Person {
        key: key(id),
        display_name: name.to_string(),
        full_name: Some(name.to_string()),
        title: title.map(str::to_string),
        avatar: None,
        is_bot: bot,
    }
}

fn conversation(
    id: &str,
    kind: SpaceKind,
    title: &str,
    section: Option<&str>,
    unread: u32,
) -> Space {
    Space {
        key: key(id),
        kind,
        name: id.to_lowercase(),
        title: title.to_string(),
        muted: false,
        unread: Unread::at_least(unread),
        last_activity: None,
        last_read: None,
        link: Some(format!("https://acme.slack.com/archives/{id}")),
        section: section.map(str::to_string),
    }
}

/// The demo image, as the daemon would fetch it for a client.
pub fn image(url: &str) -> Option<Vec<u8>> {
    (url == DEMO_IMAGE).then(|| include_bytes!("../../../assets/demo/chart.png").to_vec())
}

fn seed(inner: &Mutex<Inner>) {
    let mut inner = inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    inner.people = vec![
        person("UME", "You", Some("Platform"), false),
        person("UALICE", "Alice Chen", Some("Engineering lead"), false),
        person("UBOB", "Bob Martinez", Some("Backend"), false),
        person("UPRIYA", "Priya Nair", Some("Product"), false),
        person("UTOMAS", "Tomas Lind", Some("Infrastructure"), false),
        person("B:deploy", "Deploy Bot", None, true),
    ];
    inner.spaces = vec![
        conversation(
            "CGENERAL",
            SpaceKind::Channel,
            "#general",
            Some("Watercooler"),
            0,
        ),
        conversation(
            "CENGINEERING",
            SpaceKind::Channel,
            "#engineering",
            Some("Engineering"),
            1,
        ),
        conversation(
            "CRELEASE",
            SpaceKind::Channel,
            "#release-planning",
            Some("Engineering"),
            0,
        ),
        conversation(
            "CALERTS",
            SpaceKind::Channel,
            "#alerts",
            Some("Operations"),
            2,
        ),
        conversation("DALICE", SpaceKind::DirectMessage, "Alice Chen", None, 2),
        conversation("DBOB", SpaceKind::DirectMessage, "Bob Martinez", None, 0),
        conversation(
            "GTEAM",
            SpaceKind::GroupDirectMessage,
            "Alice, Bob, Priya",
            None,
            1,
        ),
    ];
    let mut make = Maker::default();
    let chart = Attachment {
        kind: AttachmentKind::Image,
        title: "error-budget.png".to_string(),
        link: Some("https://files.slack.com/files-pri/demo/error-budget.png".to_string()),
        preview_url: Some(DEMO_IMAGE.to_string()),
        mime: Some("image/png".to_string()),
        size: Some(1_559),
    };
    let mut items = vec![
        make.message("CGENERAL", 26 * 3600, "UBOB", "Coffee run in ten minutes. Anyone want anything? :coffee:", &[]),
        make.message("CGENERAL", 25 * 3600 + 120, "UPRIYA", "Flat white please :pray:", &[]).with_reaction("coffee", 3),
        make.message("CGENERAL", 4 * 3600, "UALICE", "Morning all. The office is freezing today, bring a jumper.", &[]).with_reaction("cold_face", 4),
        make.message("CGENERAL", 45 * 60, "UBOB", "Standup in five minutes, the usual room.", &[]),
        make.message("CENGINEERING", 30 * 3600, "UTOMAS", "Heads up: I'm upgrading the build image to Xcode 27 tonight. Expect one red build around nine.", &[]),
        make.message("CENGINEERING", 29 * 3600, "UPRIYA", "Thanks for the warning!", &[]),
        make.message("CENGINEERING", 6 * 3600, "UALICE", "The flaky `auth_refresh` test failed again on main: https://ci.example.test/build/4821", &[link("Build 4821", "https://ci.example.test/build/4821")]).with_reaction("eyes", 2),
        make.message("CENGINEERING", 5 * 3600 + 600, "UTOMAS", "I can take it. I think it's the clock: the test compares against `Utc::now()` directly.", &[]),
        make.message("CENGINEERING", 5 * 3600, "UALICE", "Here is the fix I have in mind:\n```rust\nfn is_valid(token: &Token, now: DateTime<Utc>) -> bool {\n    token.expires_at > now\n}\n```\nEverything else stays as it is.", &[]),
        make.message("CENGINEERING", 2 * 3600, "UALICE", "Can you review !412 when you have a minute <@UME>? It is a small change.", &[]),
        make.message("CALERTS", 7 * 3600, "B:deploy", "Deploy finished: web@2026.12.08-1 in 3m 12s", &[link("web@2026.12.08-1", "https://deploy.example.test/runs/32998")]),
        make.message("CALERTS", 3 * 3600, "B:deploy", "Check failed: API p95 latency above 800 ms for ten minutes.", &[link("Incident 77", "https://status.example.test/incidents/77")]).with_reaction("eyes", 1),
        make.message("CRELEASE", 9 * 3600, "UPRIYA", "Release train for next week:\n- Dec 10: feature freeze\n- Dec 12: release candidate\n- Dec 16: general availability", &[]).with_reaction("calendar", 5),
        make.message("CRELEASE", 8 * 3600, "UALICE", "Draft release notes are ready for comments.", &[link("Release notes (draft)", "https://docs.example.test/release-notes")]),
        make.message("CRELEASE", 4 * 3600, "UME", "I will update the rollout plan tomorrow morning.", &[]),
        make.message("CRELEASE", 2 * 3600, "UBOB", "Here is the error budget for this sprint:", &[chart]),
        make.message("DALICE", 50 * 60, "UALICE", "Hey! Do you have fifteen minutes this afternoon?", &[]),
        make.message("DALICE", 49 * 60, "UALICE", "It is about the launch checklist.", &[]),
        make.message("DBOB", 5 * 3600, "UBOB", "I sent you the merge request link. Shout if anything is unclear.", &[]),
        make.message("GTEAM", 3 * 3600, "UALICE", "Lunch at the new place at 12:30?", &[]),
        make.message("GTEAM", 3 * 3600 - 240, "UBOB", "Count me in :raised_hands:", &[]),
        make.message("GTEAM", 3 * 3600 - 300, "UPRIYA", "<!here> the table is booked under my name.", &[]),
    ];
    // A thread on the review request: two replies, one of them reacted to.
    let root_index = items
        .iter()
        .position(|item| item.body.plain_text().contains("!412"))
        .expect("the review request exists");
    let (root_key, root_created, root_space) = {
        let root = &items[root_index];
        (root.key.id.clone(), root.created, root.space.clone())
    };
    items[root_index].reply_count = 2;
    let mut reply = item(
        "CENGINEERING",
        &(root_created + Span::minutes(12)),
        "UBOB",
        RichText::plain("Reviewed it, left two small comments."),
        &[],
    );
    reply.key = key("demo-reply-1");
    reply.space = root_space.clone();
    reply.thread = Some(root_key.clone());
    reply.is_reply = true;
    let mut later = item(
        "CENGINEERING",
        &(root_created + Span::minutes(20)),
        "UALICE",
        RichText::plain("Thanks both."),
        &[],
    );
    later.key = key("demo-reply-2");
    later.space = root_space.clone();
    later.thread = Some(root_key.clone());
    later.is_reply = true;
    later.reactions = vec![Reaction {
        name: "tada".to_string(),
        count: 1,
        includes_me: true,
    }];
    items.push(reply);
    items.push(later);
    for space in &mut inner.spaces {
        space.last_activity = items
            .iter()
            .filter(|item| item.space == space.key)
            .map(|item| item.created)
            .max();
    }
    inner.items = items;
}

#[async_trait]
impl Source for Demo {
    fn account(&self) -> Option<AccountId> {
        Some(account())
    }

    async fn sign_in(&self) -> Result<Identity, SourceError> {
        Ok(Identity {
            account: Account {
                id: account(),
                label: "Acme (demo)".to_string(),
                detail: Some("offline sample workspace".to_string()),
                me: Some(key("UME")),
                state: AccountState::Live,
            },
        })
    }

    async fn directory(&self) -> Result<Directory, SourceError> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(Directory {
            spaces: inner.spaces.clone(),
            people: inner.people.clone(),
        })
    }

    async fn activity(&self) -> Result<Vec<SpaceActivity>, SourceError> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(inner
            .spaces
            .iter()
            .map(|space| {
                SpaceActivity::new(space.key.clone(), space.last_read, space.unread.is_unread())
            })
            .collect())
    }

    async fn history(
        &self,
        space: &Key,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError> {
        Ok(page(self, space, None, before, limit))
    }

    async fn thread(
        &self,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError> {
        Ok(page(self, space, Some(root), before, limit))
    }

    async fn send(
        &self,
        space: &Key,
        thread: Option<&str>,
        text: &str,
    ) -> Result<Item, SourceError> {
        let now = Utc::now();
        let mut sent = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            core::send(&mut inner, space, thread, text, now)
        };
        slackline_core::classify(
            &mut sent,
            &Space::placeholder(space.clone()),
            &slackline_core::Viewer { me: key("UME") },
        );
        Ok(sent)
    }

    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceError> {
        image(url).ok_or_else(|| SourceError::Unavailable("the demo has no such file".into()))
    }

    async fn mark_read(&self, _position: &Position, _item: &str) -> Result<(), SourceError> {
        Ok(())
    }

    async fn count_unread(
        &self,
        space: &Space,
        _after: Option<DateTime<Utc>>,
    ) -> Result<Unread, SourceError> {
        Ok(space.unread)
    }

    async fn search(&self, query: &str, _days: u32) -> Result<SearchPage, SourceError> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let needle = query.to_lowercase();
        Ok(SearchPage {
            hits: inner
                .items
                .iter()
                .filter(|item| item.body.plain_text().to_lowercase().contains(&needle))
                .filter_map(|item| {
                    let space = inner
                        .spaces
                        .iter()
                        .find(|space| space.key == item.space)?
                        .clone();
                    Some((item.clone(), space))
                })
                .collect(),
            truncated: false,
        })
    }

    async fn open_direct(&self, person: &Key) -> Result<Space, SourceError> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(inner
            .spaces
            .iter()
            .find(|space| space.name == format!("d-{}", person.id.to_lowercase()))
            .cloned()
            .unwrap_or_else(|| {
                conversation(
                    &format!("D{}", person.id),
                    SpaceKind::DirectMessage,
                    "New message",
                    None,
                    0,
                )
            }))
    }

    async fn space(&self, key: &Key) -> Result<Option<Space>, SourceError> {
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .spaces
            .iter()
            .find(|space| space.key == *key)
            .cloned())
    }

    async fn react(
        &self,
        _space: &Key,
        item: &Key,
        emoji: &str,
        remove: bool,
    ) -> Result<Vec<Reaction>, SourceError> {
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .react(item, emoji, remove))
    }

    async fn run_live(
        &self,
        events: mpsc::Sender<LiveEvent>,
        status: Arc<dyn Fn(LiveState) + Send + Sync>,
    ) {
        status(LiveState::Live);
        let receiver = self
            .script
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(mut receiver) = receiver {
            while let Some(event) = receiver.recv().await {
                if let LiveEvent::Item(item) = &event {
                    // What arrives live is also history from now on.
                    self.inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .items
                        .push((**item).clone());
                }
                if events.send(event).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// One page of items, newest last, as Slack pages them.
fn page(
    demo: &Demo,
    space: &Key,
    thread: Option<&str>,
    before: Option<&str>,
    limit: u32,
) -> ItemPage {
    let inner = demo
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = before
        .and_then(|id| inner.items.iter().find(|item| item.key.id == id))
        .map(|item| item.created);
    let root = thread.map(key);
    let root_item = root
        .as_ref()
        .and_then(|root| inner.items.iter().find(|item| item.key == *root).cloned());
    let mut matching: Vec<Item> = inner
        .items
        .iter()
        .filter(|item| item.space == *space)
        .filter(|item| match thread {
            Some(root) => item.key.id != root && item.thread.as_deref() == Some(root),
            None => !item.is_reply,
        })
        .filter(|item| before.is_none_or(|before| item.created < before))
        .cloned()
        .collect();
    matching.sort_by_key(|item| item.created);
    let overflow = matching.len() > limit as usize;
    let mut kept = matching.split_off(matching.len().saturating_sub(limit as usize));
    if let Some(root) = root_item {
        kept.insert(0, root);
    }
    let next_cursor = overflow
        .then(|| matching.last().map(|item| item.key.id.clone()))
        .flatten();
    ItemPage {
        items: kept,
        next_cursor,
    }
}

mod core {
    use super::*;

    /// Builds a sent message and records it in the workspace.
    pub fn send(
        inner: &mut Inner,
        space: &Key,
        thread: Option<&str>,
        text: &str,
        now: DateTime<Utc>,
    ) -> Item {
        inner.next += 1;
        let created = now + Span::milliseconds(inner.next as i64);
        let body = mrkdwn::parse(text, &names(), &account());
        let mut sent = item(&space.id, &created, "UME", body, &[]);
        sent.key = key(&format!("{}.{}", created.timestamp(), 900_000 + inner.next));
        if let Some(thread) = thread {
            sent.thread = Some(thread.to_string());
            sent.is_reply = true;
        }
        inner.items.push(sent.clone());
        sent
    }
}

impl Inner {
    /// Adds or removes the viewer's reaction as Slack counts it.
    fn react(&mut self, item: &Key, emoji: &str, remove: bool) -> Vec<Reaction> {
        let mut reactions = self.reactions.remove(&item.id).unwrap_or_default();
        if remove {
            if let Some(at) = reactions
                .iter()
                .position(|reaction| reaction.name == emoji && reaction.includes_me)
            {
                let reaction = &mut reactions[at];
                reaction.count = reaction.count.saturating_sub(1);
                reaction.includes_me = false;
                if reaction.count == 0 {
                    reactions.remove(at);
                }
            }
        } else if let Some(reaction) = reactions
            .iter_mut()
            .find(|reaction| reaction.name == emoji && !reaction.includes_me)
        {
            reaction.count += 1;
            reaction.includes_me = true;
        } else {
            reactions.push(Reaction {
                name: emoji.to_string(),
                count: 1,
                includes_me: true,
            });
        }
        self.reactions.insert(item.id.clone(), reactions.clone());
        if let Some(stored) = self.items.iter_mut().find(|stored| stored.key == *item) {
            stored.reactions = reactions.clone();
        }
        reactions
    }
}
