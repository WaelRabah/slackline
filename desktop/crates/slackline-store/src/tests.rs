use chrono::{DateTime, Utc};
use slackline_core::{
    Account, AccountId, Activity, ActivityKind, Draft, Item, ItemKind, ItemState, Key, Person,
    PluginState, PluginStatus, Relevance, RichText, SourceId, Space, SpaceKind, Summary,
    SummaryKind, Unread,
};

use super::{Position, SpaceFilter, Store, StoreError, Upserted};

const TEAM: &str = "slack:T1";
const BASE: i64 = 1_700_000_000;

fn account() -> AccountId {
    AccountId::parse(TEAM).unwrap()
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(BASE + seconds, 0).unwrap()
}

fn key(id: &str) -> Key {
    Key::new(account(), id)
}

fn space(id: &str, last_activity: Option<DateTime<Utc>>) -> Space {
    Space {
        key: key(id),
        kind: SpaceKind::Channel,
        name: id.to_lowercase(),
        title: format!("#{id}"),
        muted: false,
        unread: Unread::NONE,
        last_activity,
        last_read: None,
        link: None,
        section: None,
    }
}

fn item(id: &str, space_id: &str, seconds: i64, thread: Option<&str>) -> Item {
    Item {
        key: key(id),
        space: key(space_id),
        thread: thread.map(str::to_string),
        is_reply: thread.is_some(),
        reply_count: 0,
        kind: ItemKind::Message,
        author: Some(key("U9")),
        body: RichText::plain(format!("message {id}")),
        attachments: Vec::new(),
        reactions: Vec::new(),
        created: at(seconds),
        edited: None,
        state: ItemState::Active,
        link: None,
        asks: Vec::new(),
        following: false,
        relevance: Relevance::Fyi,
        relevance_reasons: Vec::new(),
    }
}

fn person(id: &str, name: &str) -> Person {
    Person {
        key: key(id),
        display_name: name.into(),
        full_name: None,
        title: None,
        avatar: None,
        is_bot: false,
    }
}

fn ids(items: &[Item]) -> Vec<&str> {
    items.iter().map(|item| item.key.id.as_str()).collect()
}

/// Every space stored, muted or not, most recent first.
fn all_spaces(store: &Store) -> Vec<Space> {
    store
        .spaces(&SpaceFilter {
            include_muted: true,
            ..SpaceFilter::default()
        })
        .unwrap()
}

fn memory() -> Store {
    Store::open_memory().unwrap()
}

#[test]
fn a_file_store_is_private_and_reopens_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("home").join(super::DATABASE_FILE);
    {
        let store = Store::open(&path).unwrap();
        store.put_people(&[person("U1", "Alice")]).unwrap();
        assert_eq!(store.path(), Some(path.as_path()));
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.people(&account()).unwrap().len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }
    root.close().unwrap();
}

#[test]
fn a_store_from_a_newer_daemon_is_refused_and_left_untouched() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("store.db");
    drop(Store::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    assert!(matches!(Store::open(&path), Err(StoreError::TooNew(99))));
    let version: u32 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 99, "a refused store is not migrated");
    root.close().unwrap();
}

#[test]
fn accounts_round_trip_and_cascade() {
    let store = memory();
    let mut acme = Account {
        id: account(),
        label: "Acme".into(),
        detail: Some("acme.slack.com".into()),
        me: Some(key("U1")),
        state: slackline_core::AccountState::Live,
    };
    store.put_account(&acme, at(10)).unwrap();
    store.put_spaces(&[space("C1", None)], at(10)).unwrap();
    store
        .put_items(&[item("1", "C1", 5, None)], at(10))
        .unwrap();
    // A stale observation does not overwrite the stored account.
    acme.label = "Old".into();
    store.put_account(&acme, at(5)).unwrap();
    assert_eq!(store.accounts().unwrap()[0].label, "Acme");
    acme.label = "New".into();
    store.put_account(&acme, at(10)).unwrap();
    assert_eq!(store.accounts().unwrap()[0].label, "New");

    store.remove_account(&account()).unwrap();
    assert!(store.accounts().unwrap().is_empty());
    assert!(all_spaces(&store).is_empty());
    assert!(store.history(&key("C1"), None, 10).unwrap().is_empty());
    assert!(store.people(&account()).unwrap().is_empty());
}

#[test]
fn people_are_listed_by_name_and_lookup() {
    let store = memory();
    store
        .put_people(&[
            person("U2", "Bob"),
            person("U1", "Alice"),
            person("U3", "Alice"),
        ])
        .unwrap();
    let people = store.people(&account()).unwrap();
    assert_eq!(
        people.iter().map(|p| p.key.id.as_str()).collect::<Vec<_>>(),
        vec!["U1", "U3", "U2"]
    );
    assert!(store.person(&key("U2")).unwrap().is_some());
    assert!(store.person(&key("U9")).unwrap().is_none());
}

#[test]
fn spaces_keep_the_newest_copy_and_order_by_activity() {
    let store = memory();
    let stats = store
        .put_spaces(
            &[
                space("C1", Some(at(30))),
                space("C2", Some(at(50))),
                space("C3", None),
            ],
            at(60),
        )
        .unwrap();
    assert_eq!(
        stats,
        Upserted {
            inserted: 3,
            updated: 0,
            skipped: 0
        }
    );
    assert_eq!(
        all_spaces(&store)
            .iter()
            .map(|s| s.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["C2", "C1", "C3"]
    );

    let mut muted = space("C1", Some(at(70)));
    muted.muted = true;
    muted.unread = Unread::at_least(2);
    let stats = store.put_spaces(&[muted.clone()], at(65)).unwrap();
    assert_eq!(stats.updated, 1);
    // An older observation than the one just stored changes nothing.
    let stale = store
        .put_spaces(&[space("C1", Some(at(1)))], at(40))
        .unwrap();
    assert_eq!(stale.skipped, 1);
    let stored = store.space(&key("C1")).unwrap().unwrap();
    assert!(stored.muted);
    assert_eq!(stored.unread.lower_bound, 2);

    let listed = store.spaces(&SpaceFilter::default()).unwrap();
    assert_eq!(listed.len(), 2, "muted spaces are hidden by default");
    let unread = store
        .spaces(&SpaceFilter {
            unread_only: true,
            include_muted: true,
            ..SpaceFilter::default()
        })
        .unwrap();
    assert_eq!(unread.len(), 1);

    // A local change is written at once, without waiting for the source.
    muted.unread = Unread::NONE;
    store.replace_space(&muted).unwrap();
    assert!(!store.space(&key("C1")).unwrap().unwrap().unread.is_unread());
}

#[test]
fn items_are_upserted_idempotently_and_stale_copies_are_skipped() {
    let store = memory();
    let stats = store
        .put_items(&[item("1", "C1", 10, None)], at(20))
        .unwrap();
    assert_eq!(stats.inserted, 1);
    let again = store
        .put_items(&[item("1", "C1", 10, None)], at(20))
        .unwrap();
    assert_eq!(
        again,
        Upserted {
            inserted: 0,
            updated: 1,
            skipped: 0
        }
    );

    let mut edited = item("1", "C1", 10, None);
    edited.body = RichText::plain("edited");
    assert_eq!(
        store.put_items(&[edited.clone()], at(15)).unwrap().skipped,
        1
    );
    assert_eq!(
        store.item(&key("1")).unwrap().unwrap().body.plain_text(),
        "message 1"
    );
    assert_eq!(store.put_items(&[edited], at(25)).unwrap().updated, 1);
    assert_eq!(
        store.item(&key("1")).unwrap().unwrap().body.plain_text(),
        "edited"
    );
}

#[test]
fn a_deleted_item_stays_deleted() {
    let store = memory();
    store
        .put_items(
            &[item("1", "C1", 10, None), item("2", "C1", 11, None)],
            at(20),
        )
        .unwrap();
    assert_eq!(store.delete_items(&[key("1")], at(30)).unwrap(), 1);
    assert!(store.item(&key("1")).unwrap().is_none());
    assert_eq!(store.delete_items(&[key("1")], at(30)).unwrap(), 0);

    // A history page fetched before the deletion arrives late.
    let late = store
        .put_items(&[item("1", "C1", 10, None)], at(20))
        .unwrap();
    assert_eq!(late.skipped, 1);
    assert!(store.item(&key("1")).unwrap().is_none());

    // Not even a copy observed after the deletion restores it: Slack does not send a
    // deleted message again, so such a copy is always a replay.
    let replay = store
        .put_items(&[item("1", "C1", 10, None)], at(40))
        .unwrap();
    assert_eq!(replay.skipped, 1);
    assert!(store.item(&key("1")).unwrap().is_none());
    // A new message in the same conversation is unaffected.
    assert_eq!(
        store
            .put_items(&[item("9", "C1", 45, None)], at(45))
            .unwrap()
            .inserted,
        1
    );
}

#[test]
fn replies_must_name_their_thread_root() {
    let store = memory();
    let stats = store
        .put_items(
            &[
                item("1", "C1", 10, None),
                item("2", "C1", 11, Some("1")),
                item("3", "C1", 12, None),
            ],
            at(20),
        )
        .unwrap();
    assert_eq!(stats.inserted, 3);
    let mut inconsistent = item("4", "C1", 13, None);
    inconsistent.is_reply = true;
    let stats = store.put_items(&[inconsistent], at(20)).unwrap();
    assert_eq!(stats.skipped, 1);
    assert!(store.item(&key("4")).unwrap().is_none());
}

#[test]
fn history_pages_oldest_first_with_a_precise_cursor() {
    let store = memory();
    let items: Vec<Item> = (1..=5)
        .map(|n| item(&n.to_string(), "C1", n * 10, None))
        .collect();
    store.put_items(&items, at(100)).unwrap();
    store
        .put_items(
            &[
                item("t1", "C1", 15, Some("1")),
                item("t2", "C1", 25, Some("2")),
            ],
            at(100),
        )
        .unwrap();

    let first = store.history(&key("C1"), None, 2).unwrap();
    assert_eq!(ids(&first), ["4", "5"]);
    let second = store.history(&key("C1"), Some("4"), 2).unwrap();
    assert_eq!(ids(&second), ["2", "3"]);
    let third = store.history(&key("C1"), Some("2"), 2).unwrap();
    assert_eq!(ids(&third), ["1"]);
    assert!(store.history(&key("C1"), Some("1"), 2).unwrap().is_empty());
    assert!(
        store
            .history(&key("C1"), Some("missing"), 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.history(&key("C2"), None, 10).unwrap().len(), 0);
}

#[test]
fn items_sharing_a_time_are_not_skipped_by_the_cursor() {
    let store = memory();
    let items: Vec<Item> = ["b", "a", "c"]
        .iter()
        .map(|id| item(id, "C1", 10, None))
        .collect();
    store.put_items(&items, at(20)).unwrap();
    // Newest first means the highest id comes first, so the first page holds b and c.
    assert_eq!(
        ids(&store.history(&key("C1"), None, 2).unwrap()),
        ["b", "c"]
    );
    // Every item shares the cursor's time, so the id alone decides what is older.
    assert!(store.history(&key("C1"), Some("a"), 5).unwrap().is_empty());
    assert_eq!(
        ids(&store.history(&key("C1"), Some("b"), 5).unwrap()),
        ["a"]
    );
    assert_eq!(
        ids(&store.history(&key("C1"), Some("c"), 5).unwrap()),
        ["a", "b"]
    );
}

#[test]
fn threads_start_with_their_root_and_page_the_replies() {
    let store = memory();
    let mut root = item("1", "C1", 10, None);
    root.reply_count = 3;
    let replies: Vec<Item> = (1..=3)
        .map(|n| item(&format!("r{n}"), "C1", 10 + n, Some("1")))
        .collect();
    store.put_items(&[root], at(20)).unwrap();
    store.put_items(&replies, at(20)).unwrap();
    store
        .put_items(&[item("r9", "C1", 11, Some("other"))], at(20))
        .unwrap();

    // The page holds the first item plus the newest two replies; older ones page in.
    let page = store.thread(&key("C1"), "1", None, 2).unwrap();
    assert_eq!(ids(&page), ["1", "r2", "r3"]);
    let older = store.thread(&key("C1"), "1", Some("r2"), 2).unwrap();
    assert_eq!(ids(&older), ["1", "r1"]);
    assert_eq!(
        ids(&store.thread(&key("C1"), "1", Some("r1"), 2).unwrap()),
        ["1"]
    );
    assert_eq!(
        store.thread(&key("C1"), "missing", None, 10).unwrap().len(),
        0
    );
}

#[test]
fn counts_respect_relevance_and_exclude_one_author() {
    let store = memory();
    let mut mine = item("mine", "C1", 10, None);
    mine.author = Some(key("ME"));
    let mut needs = item("needs", "C1", 20, None);
    needs.relevance = Relevance::NeedsYou;
    needs.author = Some(key("U9"));
    let mut following = item("follows", "C1", 30, None);
    following.relevance = Relevance::Following;
    let mut reply = item("r1", "C1", 40, Some("needs"));
    reply.relevance = Relevance::NeedsYou;
    store
        .put_items(&[mine, needs, following, reply], at(50))
        .unwrap();
    let space = key("C1");
    let me = key("ME");
    assert_eq!(
        store
            .count_since(&space, None, Relevance::Fyi, None)
            .unwrap(),
        3
    );
    assert_eq!(
        store
            .count_since(&space, None, Relevance::NeedsYou, None)
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_since(&space, Some(at(15)), Relevance::Fyi, Some(&me))
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .count_since(&space, None, Relevance::Fyi, Some(&key("U9")))
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_replies_since(&space, "needs", None, Some(&me))
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_replies_since(&space, "needs", Some(at(50)), None)
            .unwrap(),
        0
    );
}

#[test]
fn read_markers_track_last_item_and_sync() {
    let store = memory();
    let conversation = Position::conversation(key("C1"));
    assert!(store.read_marker(&conversation).unwrap().is_none());
    store.mark_read(&conversation, "5", at(100)).unwrap();
    let marker = store.read_marker(&conversation).unwrap().unwrap();
    assert_eq!(marker.last_item, "5");
    assert!(!marker.synced);
    // Reading backwards never moves the marker.
    store.mark_read(&conversation, "4", at(90)).unwrap();
    assert_eq!(
        store.read_marker(&conversation).unwrap().unwrap().last_item,
        "5"
    );
    store.mark_synced(&conversation).unwrap();
    assert!(store.read_marker(&conversation).unwrap().unwrap().synced);
    let thread = Position::thread(key("C1"), "3");
    store.mark_read(&thread, "7", at(120)).unwrap();
    let pending = store.unsynced_markers(&account()).unwrap();
    assert_eq!(
        pending.len(),
        1,
        "the acknowledged conversation is not pending"
    );
    assert_eq!(pending[0].0, thread);
    assert_eq!(pending[0].1.last_item, "7");

    let thread = Position::thread(key("C1"), "3");
    store.mark_read(&thread, "7", at(120)).unwrap();
    assert_eq!(store.read_marker(&thread).unwrap().unwrap().last_item, "7");
    assert_eq!(
        store.read_marker(&conversation).unwrap().unwrap().last_item,
        "5"
    );
}

#[test]
fn drafts_are_kept_per_conversation_and_thread() {
    let store = memory();
    let conversation = Position::conversation(key("C1"));
    let thread = Position::thread(key("C1"), "1");
    let draft = |position: &Position, text: &str| Draft {
        space: position.space.clone(),
        thread: position.thread.clone(),
        text: text.into(),
        updated_at: at(10),
    };
    store.save_draft(&draft(&conversation, "hello")).unwrap();
    store.save_draft(&draft(&thread, "reply")).unwrap();
    assert_eq!(store.draft(&conversation).unwrap().unwrap().text, "hello");
    assert_eq!(store.draft(&thread).unwrap().unwrap().text, "reply");
    assert_eq!(store.drafts().unwrap().len(), 2);

    // A cleared draft is removed rather than stored empty.
    store.save_draft(&draft(&conversation, "   ")).unwrap();
    assert!(store.draft(&conversation).unwrap().is_none());
    store.delete_draft(&thread).unwrap();
    assert!(store.drafts().unwrap().is_empty());
}

#[test]
fn summaries_are_kept_per_position_and_kind() {
    let store = memory();
    let position = Position::conversation(key("C1"));
    let summary = |body: &str| Summary {
        kind: SummaryKind::Conversation,
        generated_at: at(10),
        body: body.into(),
        partial: false,
        through: Some(at(5)),
        model: Some("chat".into()),
    };
    assert!(
        store
            .summary(&position, SummaryKind::Conversation)
            .unwrap()
            .is_none()
    );
    store.save_summary(&position, &summary("first")).unwrap();
    store.save_summary(&position, &summary("second")).unwrap();
    assert_eq!(
        store
            .summary(&position, SummaryKind::Conversation)
            .unwrap()
            .unwrap()
            .body,
        "second"
    );
    assert!(
        store
            .summary(&position, SummaryKind::Unreads)
            .unwrap()
            .is_none()
    );
    store
        .delete_summary(&position, SummaryKind::Conversation)
        .unwrap();
    assert!(
        store
            .summary(&position, SummaryKind::Conversation)
            .unwrap()
            .is_none()
    );
}

#[test]
fn activity_is_stored_once_and_listed_newest_first() {
    let store = memory();
    let entry = |id: &str, seconds: i64| Activity {
        id: id.into(),
        account: account(),
        kind: ActivityKind::Posted,
        at: at(seconds),
        item: Some(key(id)),
        space: Some(key("C1")),
        actor: Some(key("U9")),
        relevance: Relevance::Fyi,
        link: None,
    };
    assert_eq!(
        store
            .add_activity(&[entry("a", 10), entry("b", 20)])
            .unwrap(),
        2
    );
    assert_eq!(store.add_activity(&[entry("a", 99)]).unwrap(), 0);
    let listed = store.activity(None, None, 10).unwrap();
    assert_eq!(
        listed.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        vec!["b", "a"]
    );
    assert_eq!(store.activity(None, Some(at(15)), 10).unwrap().len(), 1);
    assert_eq!(store.activity(Some(&account()), None, 10).unwrap().len(), 2);
    assert_eq!(
        store
            .activity(Some(&AccountId::parse("slack:T2").unwrap()), None, 10)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(store.prune_activity(at(15)).unwrap(), 1);
    assert_eq!(store.activity(None, None, 10).unwrap().len(), 1);
}

#[test]
fn plugins_remember_their_state_enabled_flag_and_cursor() {
    let store = memory();
    let gitlab = SourceId::parse("gitlab").unwrap();
    let status = PluginStatus {
        id: gitlab.clone(),
        state: PluginState::Syncing,
        detail: None,
        version: Some("0.1.0".into()),
        last_sync: None,
    };
    assert!(!store.plugin_enabled(&gitlab).unwrap());
    store.put_plugin(&status).unwrap();
    store.set_plugin_enabled(&gitlab, true).unwrap();
    let mut idle = status.clone();
    idle.state = PluginState::Idle;
    store.put_plugin(&idle).unwrap();
    let plugins = store.plugins().unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].state, PluginState::Idle);
    assert!(store.plugin_enabled(&gitlab).unwrap());

    assert!(store.cursor(&gitlab).unwrap().is_none());
    store.set_cursor(&gitlab, "page-7").unwrap();
    assert_eq!(store.cursor(&gitlab).unwrap().as_deref(), Some("page-7"));
    store.set_plugin_enabled(&gitlab, false).unwrap();
    assert!(!store.plugin_enabled(&gitlab).unwrap());
    assert_eq!(
        store.cursor(&SourceId::parse("monday").unwrap()).unwrap(),
        None
    );
}

#[test]
fn small_values_round_trip() {
    let store = memory();
    assert_eq!(store.get("folded").unwrap(), None);
    store.set("folded", "images").unwrap();
    assert_eq!(store.get("folded").unwrap().as_deref(), Some("images"));
    store.set("folded", "alerts").unwrap();
    assert_eq!(store.get("folded").unwrap().as_deref(), Some("alerts"));
    store.delete("folded").unwrap();
    assert_eq!(store.get("folded").unwrap(), None);
    store.delete("nothing").unwrap();
}
