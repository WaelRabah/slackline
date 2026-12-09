//! The Latest feed: the messages that alerted, and the summaries that finished,
//! newest first, with what brought each one in.
//!
//! It belongs to this window only. A message leaves the feed when it is opened or
//! dismissed, and the list is kept between runs.

use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};

use slackline_core::Item;

#[cfg(test)]
use slackline_core::{AccountId, ItemKind, Key, Relevance, RichText};
use slackline_store::Position;

use crate::message::Message;
use crate::state::{App, Destination, LatestEntry, LatestTarget};
use crate::theme::size;
use crate::update::{open as open_conversation, open_thread};
use crate::view::Surfaced;

/// The most entries kept.
pub const LIMIT: usize = 200;

/// Where the feed is kept between runs, beside the log and the store.
pub const FILE: &str = "desktop-latest.json";

/// Adds an entry, newest first, without duplicates, and counts it as unseen unless
/// the feed is on screen.
pub fn note(app: &mut App, entry: LatestEntry) {
    if app.latest.iter().any(|kept| kept.key == entry.key) {
        return;
    }
    let at = entry.at;
    let index = app
        .latest
        .partition_point(|kept| kept.at >= at)
        .min(app.latest.len());
    app.latest.insert(index, entry);
    app.latest.truncate(LIMIT);
    if app.destination != Destination::Latest {
        app.latest_unseen = app.latest_unseen.saturating_add(1);
    }
    save(app);
}

/// Records a live message, when it alerts and its conversation is not muted. The
/// feed shows whether a sound played for it.
pub fn note_message(app: &mut App, item: &Item, sound: bool) {
    if !crate::alerts::should_alert(app, item)
        || app.space(&item.space).is_some_and(|space| space.muted)
    {
        return;
    }
    let label = format!(
        "{} · {}",
        app.space(&item.space)
            .map(|space| space.title.clone())
            .unwrap_or_else(|| item.space.id.clone()),
        app.person_name(item.author.as_ref().unwrap_or(&item.key)),
    );
    note(
        app,
        LatestEntry {
            key: format!("{}/{}", item.space.id, item.key.id),
            at: item.created,
            kind: "Message".to_string(),
            source: "Incoming message".to_string(),
            sound,
            label,
            text: item.body.preview(200),
            target: LatestTarget::Message {
                space: item.space.clone(),
                id: item.key.id.clone(),
                thread: item.thread.clone(),
            },
        },
    );
}

/// Records a finished summary for a conversation, or the catch-up.
pub fn note_summary(app: &mut App, position: Option<Position>, sound: bool) {
    let (label, target) = match position {
        Some(ref position) => {
            let title = app
                .space(&position.space)
                .map(|found| found.title.clone())
                .unwrap_or_else(|| position.space.id.clone());
            (title, LatestTarget::Summary(position.clone()))
        }
        None => (
            "Every unread conversation".to_string(),
            LatestTarget::CatchUp,
        ),
    };
    note(
        app,
        LatestEntry {
            key: format!(
                "summary/{label}/{}",
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ),
            at: chrono::Utc::now(),
            kind: "Summary".to_string(),
            source: if position.is_some() {
                "AI summary ready".to_string()
            } else {
                "AI catch-up ready".to_string()
            },
            sound,
            label,
            text: String::new(),
            target,
        },
    );
}

/// Takes the entry at `index` out of the feed.
pub fn take(app: &mut App, index: usize) -> Option<LatestEntry> {
    if app.destination != Destination::Latest {
        return None;
    }
    let entry = (index < app.latest.len()).then(|| app.latest.remove(index))?;
    save(app);
    Some(entry)
}

/// Empties the feed.
pub fn clear(app: &mut App) {
    if app.latest.is_empty() {
        return;
    }
    app.latest.clear();
    app.latest_unseen = 0;
    save(app);
}

/// Opens an entry: a message in its conversation, a summary where it was written.
pub fn open(app: &mut App, index: usize) -> iced::Task<Message> {
    let Some(entry) = take(app, index) else {
        return iced::Task::none();
    };
    match entry.target {
        LatestTarget::Message { space, id, thread } => {
            app.attend = Some(id);
            let opened = open_conversation(app, space, true);
            match thread {
                Some(root) => opened.chain(open_thread(app, root)),
                None => opened,
            }
        }
        LatestTarget::Summary(position) => {
            let opened = open_conversation(app, position.space, true);
            match position.thread {
                Some(root) => opened.chain(open_thread(app, root)),
                None => opened,
            }
        }
        LatestTarget::CatchUp => iced::Task::done(Message::Destination(Destination::CatchUp)),
    }
}

/// Writes the feed to disk if it can; a failure is only logged, since nothing is lost
/// but the list between runs.
fn save(app: &App) {
    let Some(path) = &app.latest_path else {
        return;
    };
    if let Err(error) = std::fs::write(path, serde_json::to_vec(&app.latest).unwrap_or_default()) {
        slackline_logging::warn("latest", format!("could not save the feed: {error}"));
    }
}

/// Reads the feed back: newest first, without duplicates, bounded.
pub fn load(path: &std::path::Path) -> Vec<LatestEntry> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(mut entries) = serde_json::from_slice::<Vec<LatestEntry>>(&bytes) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| entry.key.is_empty() || seen.insert(entry.key.clone()));
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at));
    entries.truncate(LIMIT);
    entries
}

/// The feed: newest first, with the source of each entry.
pub fn pane<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let mut body = column![].spacing(2).width(Length::Fill);
    if app.latest.is_empty() {
        body = body.push(
            text("Nothing yet. New messages that need you and finished summaries appear here.")
                .size(size::BODY)
                .color(palette.muted),
        );
    }
    for (index, entry) in app.latest.iter().enumerate() {
        let at = entry
            .at
            .with_timezone(&chrono::Local)
            .format("%d %b, %H:%M")
            .to_string();
        let icon = match entry.kind.as_str() {
            "Summary" => "✦",
            _ => "✉",
        };
        let mut lines = column![
            text(format!("{icon}  {}", entry.label))
                .size(size::BODY)
                .font(app.fonts.strong)
        ]
        .spacing(2);
        if !entry.text.is_empty() {
            lines = lines.push(
                text(entry.text.as_str())
                    .size(size::SMALL)
                    .color(palette.muted),
            );
        }
        let sound = if entry.sound {
            " · a sound played"
        } else {
            ""
        };
        lines = lines.push(
            text(format!("{} · from: {}{}", at, entry.source, sound))
                .size(size::SMALL)
                .color(palette.faint),
        );
        // The card's face sets the text colour, as its content is a column.
        let text_color = palette.text;
        let face = crate::view::quiet_button(&palette);
        let open = Message::LatestOpen(index);
        let dismiss = Message::LatestDismiss(index);
        let card = container(
            row![
                button(lines.width(Length::Fill))
                    .width(Length::Fill)
                    .padding([6.0, 10.0])
                    .style(move |_, status| button::Style {
                        text_color,
                        ..face(&iced::Theme::Light, status)
                    })
                    .on_press(open.clone()),
                button(text("Open").size(size::SMALL).color(palette.accent))
                    .padding([2.0, 6.0])
                    .style(crate::view::quiet_button(&palette))
                    .on_press(open.clone()),
                button(text("Dismiss").size(size::SMALL).color(palette.muted))
                    .padding([2.0, 6.0])
                    .style(crate::view::quiet_button(&palette))
                    .on_press(dismiss),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill);
        body = body.push(card);
    }
    let unseen = app.latest_unseen;
    let badge = if unseen > 0 {
        format!(" · {unseen} new")
    } else {
        String::new()
    };
    let header = row![
        text(format!("Latest · {}", app.latest.len()))
            .size(size::TITLE)
            .font(app.fonts.strong),
        text(badge).size(size::SMALL).color(palette.accent),
        iced::widget::space::horizontal().width(Length::Fill),
        button(text("Clear").size(size::SMALL).color(palette.muted))
            .style(crate::view::quiet_button(&palette))
            .on_press(Message::LatestClear),
    ]
    .padding(Padding {
        top: 14.0,
        right: 20.0,
        bottom: 10.0,
        left: 20.0,
    })
    .spacing(8)
    .align_y(Alignment::Center);
    let scroll = scrollable(container(body).padding(Padding {
        top: 0.0,
        right: 20.0,
        bottom: 20.0,
        left: 20.0,
    }))
    .height(Length::Fill);
    column![header, scroll]
        .width(Length::Fill)
        .height(Length::Fill)
        .surface(palette.pane)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut app = App::new(crate::state::Options::default(), Default::default());
        app.latest_path = None;
        app
    }

    fn entry(key: &str, minute: u32) -> LatestEntry {
        LatestEntry {
            key: key.to_string(),
            at: chrono::Utc::now() - chrono::Duration::minutes(minute as i64),
            kind: "Message".to_string(),
            source: "Incoming message".to_string(),
            sound: false,
            label: "#general · Alice Chen".to_string(),
            text: "hello".to_string(),
            target: LatestTarget::CatchUp,
        }
    }

    #[test]
    fn entries_keep_their_order_and_a_duplicate_is_dropped() {
        let mut app = app();
        note(&mut app, entry("a", 10));
        note(&mut app, entry("b", 2));
        note(&mut app, entry("a", 0));
        let keys: Vec<&str> = app.latest.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, vec!["b", "a"]);
        assert_eq!(app.latest_unseen, 2);
    }

    #[test]
    fn the_feed_stays_bounded_and_emptying_it_resets_the_count() {
        let mut app = app();
        for n in 0..(LIMIT + 20) {
            note(&mut app, entry(&format!("e{n}"), 0));
        }
        assert_eq!(app.latest.len(), LIMIT);
        clear(&mut app);
        assert!(app.latest.is_empty());
        assert_eq!(app.latest_unseen, 0);
    }

    #[test]
    fn an_entry_leaves_when_it_is_taken() {
        let mut app = app();
        note(&mut app, entry("a", 10));
        // The open happens only from the feed; other destinations keep it.
        assert!(take(&mut app, 0).is_none());
        app.destination = Destination::Latest;
        assert_eq!(
            take(&mut app, 0).map(|entry| entry.key).as_deref(),
            Some("a")
        );
        assert!(app.latest.is_empty());
    }

    fn message(space: &str, relevance: Relevance, author: &str) -> Item {
        let account = AccountId::parse("slack:T1").unwrap();
        Item {
            key: Key::new(account.clone(), "1"),
            space: Key::new(account.clone(), space),
            thread: None,
            is_reply: false,
            reply_count: 0,
            kind: ItemKind::Message,
            author: Some(Key::new(account.clone(), author)),
            body: RichText::plain("hello"),
            attachments: Vec::new(),
            reactions: Vec::new(),
            created: chrono::Utc::now(),
            edited: None,
            state: Default::default(),
            link: None,
            asks: Vec::new(),
            following: false,
            relevance,
            relevance_reasons: Vec::new(),
        }
    }

    #[test]
    fn messages_that_alert_reach_the_feed_and_the_others_do_not() {
        let mut app = app();
        let account = AccountId::parse("slack:T1").unwrap();
        app.selection = Some(Key::new(account.clone(), "C1"));
        note_message(&mut app, &message("C2", Relevance::NeedsYou, "U9"), true);
        note_message(&mut app, &message("C1", Relevance::NeedsYou, "U9"), true);
        note_message(&mut app, &message("C2", Relevance::Fyi, "U9"), true);
        assert_eq!(app.latest.len(), 1);
        assert!(app.latest[0].sound);
        assert_eq!(app.latest[0].key, "C2/1");
        assert!(matches!(
            app.latest[0].target,
            LatestTarget::Message { ref space, .. } if space.id == "C2"
        ));
    }

    #[test]
    fn a_finished_summary_is_recorded_once_per_call() {
        let mut app = app();
        let account = AccountId::parse("slack:T1").unwrap();
        app.spaces = Vec::new();
        note_summary(
            &mut app,
            Some(Position::conversation(Key::new(account, "C9"))),
            false,
        );
        note_summary(&mut app, None, true);
        assert_eq!(app.latest.len(), 2);
        assert_eq!(app.latest[1].label, "C9");
        assert_eq!(
            app.latest[1].target,
            LatestTarget::Summary(Position::conversation(Key::new(
                AccountId::parse("slack:T1").unwrap(),
                "C9"
            )))
        );
        assert_eq!(app.latest[0].source, "AI catch-up ready");
    }

    #[test]
    fn the_feed_survives_a_restart_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let entry = entry("a", 10);
        std::fs::write(
            &path,
            serde_json::to_vec(&vec![entry.clone(), entry]).unwrap(),
        )
        .unwrap();
        let back = load(&path);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].key, "a");
        assert!(load(&dir.path().join("missing")).is_empty());
    }
}
