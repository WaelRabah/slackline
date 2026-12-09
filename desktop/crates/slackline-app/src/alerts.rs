//! Alerts for messages that need the user, in another conversation than the open one.
//!
//! The rules are deliberately quiet:
//!
//! - Only items that need the user alert at all.
//! - One sound at a time, and never more than one per few seconds.
//! - At most one desktop banner per conversation per minute.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use slackline_core::{Item, Key};

use crate::state::App;

/// The shortest time between two sounds.
const SOUND_GAP: Duration = Duration::from_secs(4);

/// The longest a conversation stays quiet after a banner.
const BANNER_GAP: Duration = Duration::from_secs(60);

/// Slack's own notification sound, when the Slack app is installed. Nothing is copied
/// from Slack: the file is played where it is.
const SLACK_SOUND: &str = "/Applications/Slack.app/Contents/Resources/knock_brush.mp3";

static LAST_SOUND: Mutex<Option<Instant>> = Mutex::new(None);

/// Per-conversation banner times.
fn banners() -> &'static Mutex<HashMap<Key, Instant>> {
    static BANNERS: OnceLock<Mutex<HashMap<Key, Instant>>> = OnceLock::new();
    BANNERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether an item should alert right now.
pub fn should_alert(app: &App, item: &Item) -> bool {
    let in_open_conversation = app.selection.as_ref() == Some(&item.space);
    !(in_open_conversation
        || item.relevance != slackline_core::Relevance::NeedsYou
        || item.author.as_ref().is_some_and(|author| app.is_me(author)))
}

/// Plays the notification sound, unless one just played.
pub fn play_sound() {
    let mut last = LAST_SOUND
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.is_some_and(|at| at.elapsed() < SOUND_GAP) {
        return;
    }
    *last = Some(Instant::now());
    let source = std::path::Path::new(SLACK_SOUND);
    let played = if source.exists() {
        Command::new("afplay")
            .arg(source)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    } else {
        Command::new("afplay")
            .arg("/System/Library/Sounds/Glass.aiff")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    if let Ok(mut child) = played {
        // The sound plays on its own; the handle must not be waited on.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Shows a desktop banner, at most one per conversation per minute.
pub fn banner(app: &App, item: &Item) {
    let mut banners = banners()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if banners
        .get(&item.space)
        .is_some_and(|at: &Instant| at.elapsed() < BANNER_GAP)
    {
        return;
    }
    banners.insert(item.space.clone(), Instant::now());
    drop(banners);
    let title = app
        .space(&item.space)
        .map(|space| {
            format!(
                "{} · {}",
                space.title,
                app.person_name(item.author.as_ref().unwrap_or(&item.key))
            )
        })
        .unwrap_or_else(|| "Slackline".to_string());
    let body = item.body.preview(140);
    // The script is built from fixed text with quoted arguments, never interpolated.
    let shown = Command::new("osascript")
        .args([
            "-e",
            "on run argv\n display notification (item 2 of argv) with title (item 1 of argv)\nend run",
            title.as_str(),
            body.as_str(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = shown {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Alerts for a live item that needs the user.
/// Returns whether a sound played.
pub fn incoming(app: &App, item: &Item) -> bool {
    if !should_alert(app, item) {
        return false;
    }
    let sounded = app.sounds;
    if sounded {
        play_sound();
    }
    if app.notifications {
        banner(app, item);
    }
    sounded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Options, SettingsForm};
    use slackline_core::{ItemKind, Relevance, RichText};

    pub(super) fn item(space: &str, relevance: Relevance, author: &str) -> Item {
        let account = slackline_core::AccountId::parse("slack:T1").unwrap();
        Item {
            key: slackline_core::Key::new(account.clone(), "1"),
            space: slackline_core::Key::new(account.clone(), space),
            thread: None,
            is_reply: false,
            reply_count: 0,
            kind: ItemKind::Message,
            author: Some(slackline_core::Key::new(account.clone(), author)),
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
    fn only_new_needs_you_items_elsewhere_alert() {
        let mut app = App::new(Options::default(), SettingsForm::default());
        app.selection = Some(slackline_core::Key::new(
            slackline_core::AccountId::parse("slack:T1").unwrap(),
            "C1",
        ));
        app.me = Some(slackline_core::Key::new(
            slackline_core::AccountId::parse("slack:T1").unwrap(),
            "ME",
        ));
        assert!(should_alert(&app, &item("C2", Relevance::NeedsYou, "U9")));
        assert!(
            !should_alert(&app, &item("C1", Relevance::NeedsYou, "U9")),
            "the open conversation stays quiet"
        );
        assert!(
            !should_alert(&app, &item("C2", Relevance::Fyi, "U9")),
            "plain channel chatter is silent"
        );
        assert!(
            !should_alert(&app, &item("C2", Relevance::NeedsYou, "ME")),
            "your own messages never alert"
        );
    }
}
