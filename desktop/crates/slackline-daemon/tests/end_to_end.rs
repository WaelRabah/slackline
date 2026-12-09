//! The daemon end to end, with a source that stands in for Slack: no network, no
//! credentials, real store and real socket.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use slackline_core::{
    Account, AccountId, AccountState, Item, ItemKind, ItemPage, ItemState, Key, Mention, Person,
    Reaction, Relevance, RichText, Space, SpaceKind, Span, Unread,
};
use slackline_daemon::source::{
    Directory, Identity, LiveEvent, LiveState, SearchPage, Source, SourceError, SpaceActivity,
};
use slackline_daemon::{Client, Engine, rpc, share};
use slackline_protocol::{
    Ack, ClientCall, Event, History, People, Pong, SearchResults, SessionInfo, Spaces,
};
use slackline_store::{Position, Store};

const TEAM: &str = "slack:T1";
const BASE: i64 = 1_700_000_000;

fn account() -> AccountId {
    AccountId::parse(TEAM).unwrap()
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(BASE + seconds, 0).unwrap()
}

fn me() -> Key {
    Key::new(account(), "ME")
}

fn space(id: &str, kind: SpaceKind) -> Space {
    Space {
        key: Key::new(account(), id),
        kind,
        name: id.to_lowercase(),
        title: if kind.is_direct() {
            "Alice".to_string()
        } else {
            format!("#{id}")
        },
        muted: false,
        unread: Unread::NONE,
        last_activity: Some(at(0)),
        last_read: Some(at(0)),
        link: None,
        section: None,
    }
}

fn text(value: &str) -> RichText {
    RichText::plain(value)
}

fn mention() -> RichText {
    RichText {
        blocks: vec![slackline_core::Block::Paragraph(vec![Span {
            text: "@ME".into(),
            style: Default::default(),
            link: None,
            mention: Some(Mention::Person(me())),
        }])],
    }
}

fn message(id: &str, space_id: &str, seconds: i64, author: &str, body: RichText) -> Item {
    Item {
        key: Key::new(account(), id),
        space: Key::new(account(), space_id),
        thread: None,
        is_reply: false,
        reply_count: 0,
        kind: ItemKind::Message,
        author: Some(Key::new(account(), author)),
        body,
        attachments: Vec::new(),
        reactions: Vec::new(),
        created: at(seconds),
        edited: None,
        state: ItemState::Active,
        link: Some(format!("https://acme.slack.com/archives/{space_id}/p{id}")),
        asks: Vec::new(),
        following: false,
        relevance: Relevance::Fyi,
        relevance_reasons: Vec::new(),
    }
}

#[derive(Default)]
struct Inner {
    spaces: Vec<Space>,
    people: Vec<Person>,
    items: Vec<Item>,
    marks: Vec<(Position, String)>,
    sent: Vec<(Key, Option<String>, String)>,
    reactions: Vec<(Key, Vec<Reaction>)>,
}

/// A source with everything in memory. Tests push events into it with [`Fake::push`].
struct Fake {
    inner: Mutex<Inner>,
    inject: tokio::sync::mpsc::Sender<LiveEvent>,
    receiver: Mutex<Option<tokio::sync::mpsc::Receiver<LiveEvent>>>,
}

#[async_trait]
impl Source for Fake {
    fn account(&self) -> Option<AccountId> {
        Some(account())
    }

    async fn sign_in(&self) -> Result<Identity, SourceError> {
        Ok(Identity {
            account: Account {
                id: account(),
                label: "Acme".into(),
                detail: Some("acme.slack.com".into()),
                me: Some(me()),
                state: AccountState::Polling,
            },
        })
    }

    async fn directory(&self) -> Result<Directory, SourceError> {
        let inner = self.inner.lock().unwrap();
        Ok(Directory {
            spaces: inner.spaces.clone(),
            people: inner.people.clone(),
        })
    }

    async fn activity(&self) -> Result<Vec<SpaceActivity>, SourceError> {
        Ok(self
            .inner
            .lock()
            .unwrap()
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
        let inner = self.inner.lock().unwrap();
        let cutoff = before
            .and_then(|id| inner.items.iter().find(|item| item.key.id == id))
            .map(|item| item.created);
        let mut older: Vec<Item> = inner
            .items
            .iter()
            .filter(|item| item.space == *space && !item.is_reply)
            .filter(|item| cutoff.is_none_or(|cutoff| item.created < cutoff))
            .cloned()
            .collect();
        older.sort_by_key(|item| item.created);
        let overflow = older.len() > limit as usize;
        let kept = older.split_off(older.len().saturating_sub(limit as usize));
        Ok(ItemPage {
            next_cursor: overflow.then(|| kept.first().unwrap().key.id.clone()),
            items: kept,
        })
    }

    async fn thread(
        &self,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError> {
        let inner = self.inner.lock().unwrap();
        let cutoff = before
            .and_then(|id| inner.items.iter().find(|item| item.key.id == id))
            .map(|item| item.created);
        let (first, mut replies): (Option<Item>, Vec<Item>) = {
            let mut first = None;
            let mut replies = Vec::new();
            for item in inner.items.iter().filter(|item| item.space == *space) {
                if item.key.id == root {
                    first = Some(item.clone());
                } else if item.thread.as_deref() == Some(root)
                    && cutoff.is_none_or(|cutoff| item.created < cutoff)
                {
                    replies.push(item.clone());
                }
            }
            (first, replies)
        };
        replies.sort_by_key(|item| item.created);
        let overflow = replies.len() > limit as usize;
        let kept = replies.split_off(replies.len().saturating_sub(limit as usize));
        let mut items = first.into_iter().collect::<Vec<_>>();
        items.extend(kept);
        Ok(ItemPage {
            next_cursor: overflow
                .then(|| items.last().map(|item| item.key.id.clone()))
                .flatten(),
            items,
        })
    }

    async fn send(
        &self,
        space: &Key,
        thread: Option<&str>,
        text: &str,
    ) -> Result<Item, SourceError> {
        let mut inner = self.inner.lock().unwrap();
        let id = format!("{}.000000", 9_000_000 + inner.sent.len() as i64);
        inner
            .sent
            .push((space.clone(), thread.map(str::to_string), text.to_string()));
        let mut sent = message(&id, &space.id, 9_000_000, "ME", RichText::plain(text));
        if let Some(thread) = thread {
            sent.thread = Some(thread.to_string());
            sent.is_reply = true;
        }
        inner.items.push(sent.clone());
        Ok(sent)
    }

    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceError> {
        Err(SourceError::Unavailable(format!("no file at {url}")))
    }

    async fn mark_read(&self, position: &Position, item: &str) -> Result<(), SourceError> {
        self.inner
            .lock()
            .unwrap()
            .marks
            .push((position.clone(), item.to_string()));
        Ok(())
    }

    async fn count_unread(
        &self,
        _space: &Space,
        _after: Option<DateTime<Utc>>,
    ) -> Result<Unread, SourceError> {
        Ok(Unread::NONE)
    }

    async fn search(&self, query: &str, _days: u32) -> Result<SearchPage, SourceError> {
        let inner = self.inner.lock().unwrap();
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
        Ok(space(&format!("D-{}", person.id), SpaceKind::DirectMessage))
    }

    async fn space(&self, key: &Key) -> Result<Option<Space>, SourceError> {
        Ok(self
            .inner
            .lock()
            .unwrap()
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
        let mut inner = self.inner.lock().unwrap();
        let mut reactions = inner
            .reactions
            .iter()
            .find(|(key, _)| key == item)
            .map(|(_, reactions)| reactions.clone())
            .unwrap_or_default();
        if remove {
            reactions.retain(|reaction| reaction.name != emoji);
        } else {
            reactions.push(Reaction {
                name: emoji.to_string(),
                count: 1,
                includes_me: true,
            });
        }
        inner.reactions.retain(|(key, _)| key != item);
        inner.reactions.push((item.clone(), reactions.clone()));
        Ok(reactions)
    }

    async fn run_live(
        &self,
        events: tokio::sync::mpsc::Sender<LiveEvent>,
        status: Arc<dyn Fn(LiveState) + Send + Sync>,
    ) {
        status(LiveState::Live);
        let receiver = self.receiver.lock().unwrap().take();
        if let Some(mut receiver) = receiver {
            while let Some(event) = receiver.recv().await {
                if events.send(event).await.is_err() {
                    break;
                }
            }
        }
    }
}

impl Fake {
    fn new() -> Arc<Self> {
        let (inject, receiver) = tokio::sync::mpsc::channel(64);
        Arc::new(Self {
            inner: Mutex::new(Inner {
                spaces: vec![
                    space("C1", SpaceKind::Channel),
                    space("C2", SpaceKind::PrivateChannel),
                    space("D1", SpaceKind::DirectMessage),
                ],
                people: vec![Person {
                    key: me(),
                    display_name: "Me".into(),
                    full_name: None,
                    title: None,
                    avatar: None,
                    is_bot: false,
                }],
                ..Inner::default()
            }),
            inject,
            receiver: Mutex::new(Some(receiver)),
        })
    }

    fn push(&self, event: LiveEvent) {
        self.inject.try_send(event).expect("room for a live event");
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
}

async fn engine(fake: Arc<Fake>) -> Arc<Engine> {
    let engine = Arc::new(
        Engine::with_version(share(Store::open_memory().unwrap()), "test")
            .with_read_debounce(Duration::from_millis(30)),
    );
    engine.add_source(fake).await.unwrap();
    // The directory is refreshed in the background; wait until it is in the store.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let spaces: serde_json::Value = engine
            .handle(ClientCall::SpacesList { source: None })
            .await
            .unwrap();
        let spaces: Spaces = serde_json::from_value(spaces).unwrap();
        if spaces.spaces.len() == 3 || tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    engine
}

/// Calls the engine and reads its typed answer.
async fn answer<T: serde::de::DeserializeOwned>(engine: &Arc<Engine>, call: ClientCall) -> T {
    serde_json::from_value(engine.handle(call).await.unwrap()).unwrap()
}

/// Reads events until one matches, skipping the ones this test does not care about.
async fn expect_event(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    matches: impl Fn(&Event) -> bool,
) -> Event {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("an event arrives");
        match event {
            Ok(event) if matches(&event) => return event,
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                panic!("the test fell behind")
            }
            Err(other) => panic!("{other}"),
        }
    }
}

#[tokio::test]
async fn a_signed_in_account_lists_its_conversations_and_people() {
    let fake = Fake::new();
    let engine = engine(fake).await;
    let session: SessionInfo = answer(&engine, ClientCall::Session).await;
    assert_eq!(session.daemon_version, "test");
    assert_eq!(session.accounts.len(), 1);
    assert_eq!(session.accounts[0].label, "Acme");
    let spaces: Spaces = answer(
        &engine,
        ClientCall::SpacesList {
            source: Some("slack".into()),
        },
    )
    .await;
    assert_eq!(
        spaces
            .spaces
            .iter()
            .map(|space| space.key.id.as_str())
            .collect::<Vec<_>>(),
        ["C1", "C2", "D1"]
    );
    let people: People = answer(&engine, ClientCall::People { account: account() }).await;
    assert_eq!(people.people[0].display_name, "Me");
    assert!(
        engine
            .handle(ClientCall::Find {
                query: "ali".into()
            })
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn history_pages_from_the_source_once_and_from_the_store_after() {
    let fake = Fake::new();
    for n in 1..=100 {
        fake.inner().items.push(message(
            &format!("{n}.000000"),
            "C1",
            n,
            "U9",
            text(&format!("message {n}")),
        ));
    }
    let engine = engine(Arc::clone(&fake)).await;
    let c1 = Key::new(account(), "C1");
    let mut seen = Vec::new();
    let mut before = None;
    for _ in 0..10 {
        let page: History = answer(
            &engine,
            ClientCall::History {
                space: c1.clone(),
                before: before.clone(),
                limit: Some(30),
            },
        )
        .await;
        assert!(!page.items.is_empty());
        seen.extend(page.items.iter().map(|item| item.key.id.clone()));
        match page.next_cursor {
            Some(cursor) => before = Some(cursor),
            None => break,
        }
    }
    assert_eq!(seen.len(), 100);
    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), 100);
    assert_eq!(
        seen[0], "71.000000",
        "pages run oldest first, the newest page first"
    );
    assert_eq!(seen[29], "100.000000");
    assert_eq!(
        seen[30], "41.000000",
        "the next page starts just older than the last one\n{seen:?}"
    );
    assert_eq!(seen[90], "1.000000", "{seen:?}");
    assert_eq!(seen[99], "10.000000", "{seen:?}");

    // Reading again comes from the store: every item is relevant-free and ordered.
    let page: History = answer(
        &engine,
        ClientCall::History {
            space: c1,
            before: None,
            limit: Some(5),
        },
    )
    .await;
    assert_eq!(
        page.items
            .iter()
            .map(|item| &item.key.id)
            .collect::<Vec<_>>(),
        [
            "96.000000",
            "97.000000",
            "98.000000",
            "99.000000",
            "100.000000"
        ]
    );
}

#[tokio::test]
async fn threads_hold_their_root_and_the_newest_replies() {
    let fake = Fake::new();
    let mut root = message("r.000001", "C1", 1, "U9", text("root"));
    root.reply_count = 60;
    fake.inner().items.push(root);
    for n in 2..=61 {
        let mut reply = message(
            &format!("r.{n:06}"),
            "C1",
            n,
            "U9",
            text(&format!("reply {n}")),
        );
        reply.thread = Some("r.000001".into());
        reply.is_reply = true;
        fake.inner().items.push(reply);
    }
    let engine = engine(fake).await;
    let c1 = Key::new(account(), "C1");
    let page: History = answer(
        &engine,
        ClientCall::Thread {
            space: c1.clone(),
            root: "r.000001".into(),
            before: None,
            limit: Some(20),
        },
    )
    .await;
    assert_eq!(page.items.len(), 21);
    assert_eq!(page.items[0].key.id, "r.000001");
    assert_eq!(page.items[20].key.id, "r.000061");
    assert_eq!(page.next_cursor.as_deref(), Some("r.000042"));
    let older: History = answer(
        &engine,
        ClientCall::Thread {
            space: c1,
            root: "r.000001".into(),
            before: page.next_cursor,
            limit: Some(20),
        },
    )
    .await;
    assert_eq!(older.items.len(), 21);
    assert_eq!(older.items[20].key.id, "r.000041");
}

#[tokio::test]
async fn sending_stores_the_message_and_tells_clients() {
    let fake = Fake::new();
    let engine = engine(Arc::clone(&fake)).await;
    let mut events = engine.subscribe();
    let c1 = Key::new(account(), "C1");
    let sent: Item = answer(
        &engine,
        ClientCall::Send {
            space: c1.clone(),
            thread: None,
            text: "hello there".into(),
        },
    )
    .await;
    assert_eq!(sent.author.as_ref().unwrap().id, "ME");
    assert_eq!(
        sent.relevance,
        Relevance::Fyi,
        "your own message never needs you"
    );
    let created = expect_event(&mut events, |event| {
        matches!(event, Event::ItemCreated { .. })
    })
    .await;
    assert!(
        matches!(created, Event::ItemCreated { ref item } if item.body.plain_text() == "hello there")
    );
    assert_eq!(fake.inner().sent[0].2, "hello there");
    // Empty and oversized messages are refused before reaching the source.
    let refused = engine
        .handle(ClientCall::Send {
            space: c1.clone(),
            thread: None,
            text: "  ".into(),
        })
        .await;
    assert!(
        refused
            .unwrap_err()
            .is(slackline_protocol::RpcError::INVALID_PARAMS)
    );
    assert_eq!(fake.inner().sent.len(), 1);
    let no_such = engine
        .handle(ClientCall::Send {
            space: Key::new(AccountId::parse("slack:T9").unwrap(), "C1"),
            thread: None,
            text: "x".into(),
        })
        .await;
    assert!(
        no_such
            .unwrap_err()
            .is(slackline_protocol::RpcError::NOT_SIGNED_IN)
    );
}

#[tokio::test]
async fn a_live_mention_needs_you_and_bumps_the_badge() {
    let fake = Fake::new();
    let engine = engine(Arc::clone(&fake)).await;
    let mut events = engine.subscribe();
    fake.push(LiveEvent::Item(Box::new(message(
        "5.0",
        "C1",
        5,
        "U9",
        mention(),
    ))));
    let event = expect_event(&mut events, |event| {
        matches!(event, Event::ItemCreated { .. })
    })
    .await;
    let Event::ItemCreated { item } = event else {
        unreachable!()
    };
    assert_eq!(item.relevance, Relevance::NeedsYou);
    assert_eq!(
        item.relevance_reasons,
        vec![slackline_core::RelevanceReason::Mention]
    );
    expect_event(&mut events, |event| {
        matches!(event, Event::SpaceUpdated { .. })
    })
    .await;
    let spaces: Spaces = answer(&engine, ClientCall::SpacesList { source: None }).await;
    let c1 = spaces
        .spaces
        .iter()
        .find(|space| space.key.id == "C1")
        .unwrap();
    assert_eq!(c1.unread.label(), "1");

    // A direct message needs you even without a mention.
    fake.push(LiveEvent::Item(Box::new(message(
        "6.0",
        "D1",
        6,
        "U9",
        text("hey"),
    ))));
    let event = expect_event(&mut events, |event| {
        matches!(event, Event::ItemCreated { .. })
    })
    .await;
    let Event::ItemCreated { item } = event else {
        unreachable!()
    };
    assert_eq!(item.relevance, Relevance::NeedsYou);

    // A replay is applied once.
    fake.push(LiveEvent::Item(Box::new(message(
        "5.0",
        "C1",
        5,
        "U9",
        mention(),
    ))));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let spaces: Spaces = answer(&engine, ClientCall::SpacesList { source: None }).await;
    let c1 = spaces
        .spaces
        .iter()
        .find(|space| space.key.id == "C1")
        .unwrap();
    assert_eq!(c1.unread.label(), "1", "a replayed message is not new");
}

#[tokio::test]
async fn read_positions_reach_the_source_once_reading_settles() {
    let fake = Fake::new();
    let engine = engine(Arc::clone(&fake)).await;
    fake.push(LiveEvent::Item(Box::new(message(
        "5.0",
        "C1",
        5,
        "U9",
        text("read me"),
    ))));
    let c1 = Key::new(account(), "C1");
    // Read once the message has arrived and is counted: a message that lands after a
    // read position legitimately shows as unread.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let spaces: Spaces = answer(&engine, ClientCall::SpacesList { source: None }).await;
        if spaces
            .spaces
            .iter()
            .any(|space| space.key.id == "C1" && space.unread.is_unread())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the live message is counted"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for item in ["1.0", "2.0", "5.0"] {
        let _: serde_json::Value = engine
            .handle(ClientCall::MarkRead {
                space: c1.clone(),
                item: item.into(),
                thread: None,
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let marks = fake.inner().marks.clone();
    assert_eq!(marks.len(), 1, "the debounce sends only the last position");
    assert_eq!(
        marks[0],
        (Position::conversation(c1.clone()), "5.0".to_string())
    );
    let spaces: Spaces = answer(&engine, ClientCall::SpacesList { source: None }).await;
    assert!(
        !spaces
            .spaces
            .iter()
            .find(|space| space.key.id == "C1")
            .unwrap()
            .unread
            .is_unread()
    );
    let marker = engine
        .read(|store| store.read_marker(&Position::conversation(c1)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(marker.last_item, "5.0");
    assert!(marker.synced);
}

#[tokio::test]
async fn a_deleted_message_stays_deleted() {
    let fake = Fake::new();
    let engine = engine(Arc::clone(&fake)).await;
    fake.push(LiveEvent::Item(Box::new(message(
        "5.0",
        "C1",
        5,
        "U9",
        text("gone soon"),
    ))));
    let key = Key::new(account(), "5.0");
    fake.push(LiveEvent::Deleted(key.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let lookup = key.clone();
    assert!(
        engine
            .read(move |store| store.item(&lookup))
            .await
            .unwrap()
            .is_none()
    );
    // A replayed copy observed after the deletion cannot bring it back.
    fake.push(LiveEvent::Item(Box::new(message(
        "5.0",
        "C1",
        5,
        "U9",
        text("gone soon"),
    ))));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        engine
            .read({
                let key = key.clone();
                move |store| store.item(&key)
            })
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn reactions_and_search_are_answered_from_the_source() {
    let fake = Fake::new();
    fake.inner()
        .items
        .push(message("1.0", "C1", 1, "U9", text("release plan")));
    let engine = engine(Arc::clone(&fake)).await;
    let c1 = Key::new(account(), "C1");
    let item_key = Key::new(account(), "1.0");
    // Messages reach clients through history, which stores them.
    let _: History = answer(
        &engine,
        ClientCall::History {
            space: c1.clone(),
            before: None,
            limit: Some(10),
        },
    )
    .await;
    let reacted: Item = answer(
        &engine,
        ClientCall::React {
            space: c1,
            item: item_key.clone(),
            emoji: ":eyes:".into(),
            remove: false,
        },
    )
    .await;
    assert_eq!(reacted.reactions[0].name, "eyes");
    assert!(reacted.reactions[0].includes_me);
    assert_eq!(fake.inner().reactions.len(), 1);

    let found: SearchResults = answer(
        &engine,
        ClientCall::Search {
            query: "release".into(),
            limit: None,
        },
    )
    .await;
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.spaces[0].key.id, "C1");
    let none: SearchResults = answer(
        &engine,
        ClientCall::Search {
            query: "zzz".into(),
            limit: None,
        },
    )
    .await;
    assert!(none.items.is_empty());
}

#[tokio::test]
async fn clients_reach_the_engine_over_the_socket() {
    let fake = Fake::new();
    let engine = engine(fake).await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("slackline.sock");
    let listener = rpc::bind(&socket).await.unwrap();
    let server = tokio::spawn(rpc::serve(listener, Arc::clone(&engine)));

    let client = Client::connect(&socket).await.unwrap();
    let pong: Pong = client.call(ClientCall::Ping).await.unwrap();
    assert_eq!(pong.protocol, slackline_protocol::CLIENT_PROTOCOL);
    let mut events = client.events();
    let spaces: Spaces = client
        .call(ClientCall::SpacesList { source: None })
        .await
        .unwrap();
    assert_eq!(spaces.spaces.len(), 3);
    let c1 = Key::new(account(), "C1");
    let sent: Item = client
        .call(ClientCall::Send {
            space: c1,
            thread: Some("1.0".into()),
            text: "in a thread".into(),
        })
        .await
        .unwrap();
    assert!(sent.is_reply);
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(event, Event::ItemCreated { .. }));

    // Another daemon cannot take the same socket while this one listens.
    assert!(rpc::bind(&socket).await.is_err());

    let refused = client
        .call::<Ack>(ClientCall::MarkRead {
            space: Key::new(AccountId::parse("slack:T9").unwrap(), "C1"),
            item: "1.0".into(),
            thread: None,
        })
        .await;
    assert!(
        matches!(refused, Err(slackline_daemon::ClientError::Rpc(error)) if error.code == slackline_protocol::RpcError::NOT_SIGNED_IN)
    );

    let ack: Ack = client.call(ClientCall::Shutdown).await.unwrap();
    assert!(ack.ok);
    let mut saw_shutdown = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
            if matches!(event, Event::Shutdown) {
                saw_shutdown = true;
                break;
            }
        }
    }
    assert!(saw_shutdown, "clients are told when the daemon stops");
    drop(client);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    // The socket file is left for the next daemon to replace.
    dir.close().unwrap();
}

/// A message written `minutes_ago` minutes ago, as the AI features require.
fn recent(id: &str, space: &str, minutes_ago: i64, author: &str, body: RichText) -> Item {
    let mut item = message(id, space, 0, author, body);
    item.created = chrono::Utc::now() - chrono::Duration::minutes(minutes_ago);
    item
}

/// A local time on a fixed day, for the schedule.
fn local_time(hour: u32, minute: u32) -> chrono::DateTime<chrono::Local> {
    time(2031, 6, 15, hour, minute)
}

fn time(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
) -> chrono::DateTime<chrono::Local> {
    use chrono::TimeZone;
    chrono::Local
        .from_local_datetime(
            &chrono::NaiveDate::from_ymd_opt(year, month, day)
                .unwrap()
                .and_hms_opt(hour, minute, 0)
                .unwrap(),
        )
        .unwrap()
}

/// A chat-completions fixture: answers each request with the next canned reply.
async fn provider_fixture(
    answers: Vec<serde_json::Value>,
) -> (String, Arc<std::sync::Mutex<Vec<serde_json::Value>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://127.0.0.1:{}/v1",
        listener.local_addr().unwrap().port()
    );
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        for answer in answers {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 16_384];
            let length = loop {
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                if read == 0 {
                    break 0;
                }
                bytes.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&bytes).to_string();
                if let Some(head) = text.split("\r\n\r\n").next()
                    && let Some(length) = head.to_lowercase().split("content-length: ").nth(1)
                    && let Ok(length) = length
                        .split("\r\n")
                        .next()
                        .unwrap_or("")
                        .trim()
                        .parse::<usize>()
                {
                    break length;
                }
            };
            let head_end = String::from_utf8_lossy(&bytes)
                .find("\r\n\r\n")
                .map_or(0, |at| at + 4);
            while bytes.len() < head_end + length {
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..read]);
            }
            let text = String::from_utf8_lossy(&bytes).to_string();
            if let Some((_, body)) = text.split_once("\r\n\r\n") {
                if let Ok(request) = serde_json::from_str::<serde_json::Value>(body) {
                    seen.lock().unwrap().push(request);
                }
            }
            let mut message = serde_json::Map::new();
            message.insert("role".into(), serde_json::json!("assistant"));
            if let Some(fields) = answer.as_object() {
                message.extend(
                    fields
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
            }
            let body =
                serde_json::json!({"choices": [{"message": message, "finish_reason": "stop"}]});
            let body = serde_json::to_string(&body).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
        }
    });
    (base, requests)
}

fn said(text: &str) -> serde_json::Value {
    serde_json::json!({"content": text})
}

/// An engine whose AI provider is the fixture, through a settings file.
async fn engine_with_ai(fake: Arc<Fake>, base: &str) -> (Arc<Engine>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[ai]\nenabled = true\nbase_url = \"{base}\"\napi_key = \"sk-fixture-secret-123\"\nchat_model = \"chat\"\n"
        ),
    )
    .unwrap();
    let engine = Arc::new(
        Engine::with_version(share(Store::open_memory().unwrap()), "test")
            .with_config_path(config.into())
            // The background schedule stays before the hour, so the tests that
            // name a time are the only ones to write a catch-up, whatever the
            // clock of the machine says.
            .with_clock(|| time(2031, 6, 15, 0, 0)),
    );
    engine
        .add_source(Arc::clone(&fake) as Arc<dyn slackline_daemon::Source>)
        .await
        .unwrap();
    // Conversations and names reach the store when the first directory listing does.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while engine
        .read(|store| Ok(store.spaces_of(&account())?.len()))
        .await
        .unwrap_or(0)
        < 3
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the directory was not stored"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (engine, dir)
}

#[tokio::test]
async fn a_summary_is_written_stored_and_announced() {
    let fake = Fake::new();
    for n in 1..=5 {
        fake.inner().items.push(recent(
            &format!("{n}.000000"),
            "C1",
            60 - n as i64,
            "U9",
            text(&format!("update number {n}")),
        ));
    }
    let (base, requests) = provider_fixture(vec![said("## What's happening\nFive updates.")]).await;
    let (engine, _dir) = engine_with_ai(Arc::clone(&fake), &base).await;
    let mut events = engine.subscribe();
    let c1 = Key::new(account(), "C1");
    let none: Option<slackline_core::Summary> = answer(
        &engine,
        ClientCall::Summary {
            space: c1.clone(),
            thread: None,
        },
    )
    .await;
    assert!(none.is_none());

    let summary: slackline_core::Summary = answer(
        &engine,
        ClientCall::Summarize {
            space: c1.clone(),
            thread: None,
        },
    )
    .await;
    assert_eq!(summary.body, "## What's happening\nFive updates.");
    assert!(!summary.partial);
    assert!(summary.through.is_some());
    let event = expect_event(&mut events, |event| {
        matches!(event, Event::SummaryReady { .. })
    })
    .await;
    assert!(
        matches!(event, Event::SummaryReady { summary: announced, .. } if announced == summary)
    );

    let stored: Option<slackline_core::Summary> = answer(
        &engine,
        ClientCall::Summary {
            space: c1,
            thread: None,
        },
    )
    .await;
    assert_eq!(stored.as_ref(), Some(&summary));

    // The transcript sent to the model names the conversation and cites each update.
    let sent = requests.lock().unwrap()[0].clone();
    let prompt = sent["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("Transcript of #C1"), "{prompt}");
    assert!(prompt.contains("U9: update number 3"), "{prompt}");
    assert!(
        !prompt.contains("Me: "),
        "the viewer's own messages are left out"
    );
}

#[tokio::test]
async fn summaries_explain_when_ai_is_off() {
    let fake = Fake::new();
    fake.inner()
        .items
        .push(message("1.000000", "C1", 1, "U9", text("hello")));
    let engine = Arc::new(Engine::with_version(
        share(Store::open_memory().unwrap()),
        "test",
    ));
    engine
        .add_source(Arc::clone(&fake) as Arc<dyn slackline_daemon::Source>)
        .await
        .unwrap();
    let error = engine
        .handle(ClientCall::Summarize {
            space: Key::new(account(), "C1"),
            thread: None,
        })
        .await
        .unwrap_err();
    assert!(
        error.message.contains("AI is switched off"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn the_catch_up_reads_unread_conversations_once_a_day() {
    let fake = Fake::new();
    fake.inner().items.push(recent(
        "1.000000",
        "C1",
        30,
        "U9",
        text("did the deploy finish?"),
    ));
    fake.inner().items.push(recent(
        "2.000000",
        "D1",
        20,
        "U9",
        text("please review my change"),
    ));
    let mut spaces = fake.inner().spaces.clone();
    for space in &mut spaces {
        if space.key.id == "C1" || space.key.id == "D1" {
            space.unread = slackline_core::Unread::at_least(1);
            space.last_read = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        }
    }
    fake.inner().spaces = spaces;
    let (base, requests) = provider_fixture(vec![
        said("## What you missed\n- #C1: a deploy"),
        said("second"),
    ])
    .await;
    let (engine, _dir) = engine_with_ai(Arc::clone(&fake), &base).await;
    let none: Option<slackline_core::Summary> = answer(&engine, ClientCall::CatchUp).await;
    assert!(none.is_none());

    // Before the hour, nothing is written by the schedule.
    let morning = local_time(9, 0);
    engine.catch_up_if_due_at(morning).await;
    let still_none: Option<slackline_core::Summary> = answer(&engine, ClientCall::CatchUp).await;
    assert!(still_none.is_none());

    let afternoon = local_time(11, 30);
    engine.catch_up_if_due_at(afternoon).await;
    let stored: Option<slackline_core::Summary> = answer(&engine, ClientCall::CatchUp).await;
    assert_eq!(
        stored.as_ref().map(|summary| summary.body.as_str()),
        Some("## What you missed\n- #C1: a deploy")
    );

    // The same day asks the provider once, however often the schedule runs.
    let evening = local_time(18, 0);
    engine.catch_up_if_due_at(evening).await;
    assert_eq!(requests.lock().unwrap().len(), 1);
    let prompt = requests.lock().unwrap()[0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(prompt.contains("== Conversation: #C1 =="), "{prompt}");
    assert!(prompt.contains("== Conversation: Alice"), "{prompt}");
}

#[tokio::test]
async fn the_assistant_reads_conversations_through_tools() {
    let fake = Fake::new();
    fake.inner().items.push(recent(
        "1.000000",
        "C1",
        10,
        "U9",
        text("the release is on friday"),
    ));
    let list = serde_json::json!({"content": null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "get_messages", "arguments": r#"{"conversation":"C1"}"#}}]});
    let (base, requests) = provider_fixture(vec![list, said("The release is on Friday.")]).await;
    let (engine, _dir) = engine_with_ai(Arc::clone(&fake), &base).await;
    let reply: slackline_protocol::AssistantReply = answer(
        &engine,
        ClientCall::Assistant {
            question: "when is the release?".into(),
        },
    )
    .await;
    assert_eq!(reply.body, "The release is on Friday.");
    assert_eq!(reply.conversations, vec![Key::new(account(), "C1")]);
    assert!(!reply.partial);
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        // The second request carries the tool's result back to the model.
        let returned = requests[1]["messages"][3]["content"].as_str().unwrap();
        assert!(
            returned.contains("U9: the release is on friday"),
            "{returned}"
        );
    }
    let too_long: Result<serde_json::Value, _> = engine
        .handle(ClientCall::Assistant {
            question: "x".repeat(1_001),
        })
        .await;
    assert!(too_long.is_err());
}
