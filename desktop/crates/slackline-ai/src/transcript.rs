//! Bounded text for the model, built from stored items.
//!
//! Each item becomes one line with its author, time and link, so an answer can cite
//! where a statement came from. A transcript that had to be cut keeps its newest
//! items and says so.

use chrono::{DateTime, Utc};
use slackline_core::{AttachmentKind, Item, Key};

/// How much text a transcript may hold, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget(pub usize);

impl Budget {
    /// One conversation.
    pub const CONVERSATION: Self = Self(100 * 1024);
    /// Every unread conversation together.
    pub const CATCH_UP: Self = Self(150 * 1024);
    /// One unread conversation inside a catch-up.
    pub const CHANNEL: Self = Self(40 * 1024);
    /// One tool result for the assistant.
    pub const TOOL_RESULT: Self = Self(60 * 1024);
}

/// Names for the authors of items.
pub type Names<'a> = dyn Fn(&Key) -> String + 'a;

/// Text for the model: lines in order, and where they end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    pub title: String,
    pub(crate) lines: Vec<String>,
    pub bytes: usize,
    /// Older items were left out to fit.
    pub partial: bool,
    /// The newest item included.
    pub newest: Option<DateTime<Utc>>,
    pub items: usize,
}

impl Transcript {
    /// Builds a transcript from items older than or at `until`.
    pub fn build(
        title: impl Into<String>,
        items: impl Iterator<Item = Item>,
        names: &Names<'_>,
        budget: Budget,
    ) -> Self {
        let mut transcript = Self {
            title: title.into(),
            ..Self::default()
        };
        // Items are formatted oldest first, then the newest are kept if there are
        // too many.
        let mut lines: Vec<(DateTime<Utc>, String)> = Vec::new();
        for item in items {
            let Some(line) = format_item(&item, names) else {
                continue;
            };
            lines.push((item.created, line));
        }
        let total: usize = lines.iter().map(|(_, line)| line.len() + 1).sum();
        let kept: Vec<(DateTime<Utc>, String)> = if total > budget.0 {
            transcript.partial = true;
            let mut kept = Vec::new();
            let mut bytes = 0;
            for (at, line) in lines.into_iter().rev() {
                if bytes + line.len() + 1 > budget.0 {
                    break;
                }
                bytes += line.len() + 1;
                kept.push((at, line));
            }
            kept.reverse();
            kept
        } else {
            lines
        };
        transcript.bytes = kept.iter().map(|(_, line)| line.len() + 1).sum();
        transcript.newest = kept.last().map(|(at, _)| *at);
        transcript.items = kept.len();
        transcript.lines = kept.into_iter().map(|(_, line)| line).collect();
        transcript
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The text for the model.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("Transcript of ");
        out.push_str(&self.title);
        out.push_str(". Each line starts with its UTC time, then the author.\n");
        if self.partial {
            out.push_str("(Older messages were left out to fit.)\n");
        }
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

/// One item as a line. `None` for an item with nothing to quote.
pub fn format_item(item: &Item, names: &Names<'_>) -> Option<String> {
    let author = item
        .author
        .as_ref()
        .map(names)
        .unwrap_or_else(|| "unknown".to_string());
    let mut text = item.body.plain_text();
    if text.trim().is_empty() {
        text = item
            .attachments
            .first()
            .map(|a| a.title.clone())
            .unwrap_or_default();
    }
    if text.trim().is_empty() && item.attachments.is_empty() {
        return None;
    }
    let mut line = String::new();
    if item.is_reply {
        line.push_str("    (reply in thread) ");
    }
    line.push('[');
    line.push_str(&item.created.format("%Y-%m-%d %H:%M").to_string());
    line.push_str("] ");
    line.push_str(&author);
    line.push_str(": ");
    line.push_str(text.trim());
    for attachment in &item.attachments {
        let kind = match attachment.kind {
            AttachmentKind::Image => "image",
            AttachmentKind::Video => "video",
            AttachmentKind::Audio => "audio",
            AttachmentKind::Document => "file",
            AttachmentKind::Link => "link",
            AttachmentKind::Other => "attachment",
        };
        if let Some(url) = &attachment.link {
            line.push_str(&format!(" [{kind}: {} {}]", attachment.title, url));
        }
    }
    if let Some(link) = &item.link {
        line.push_str(&format!(" ({link})"));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use slackline_core::{ItemKind, ItemState, Relevance, RichText};

    fn account() -> slackline_core::AccountId {
        slackline_core::AccountId::parse("slack:T1").unwrap()
    }

    fn item(id: &str, seconds: i64, author: &str, text: &str, reply: bool) -> Item {
        Item {
            key: Key::new(account(), id),
            space: Key::new(account(), "C1"),
            thread: reply.then(|| "1".to_string()),
            is_reply: reply,
            reply_count: 0,
            kind: ItemKind::Message,
            author: Some(Key::new(account(), author)),
            body: RichText::plain(text),
            attachments: Vec::new(),
            reactions: Vec::new(),
            created: DateTime::<Utc>::from_timestamp(1_700_000_000 + seconds, 0).unwrap(),
            edited: None,
            state: ItemState::Active,
            link: Some(format!("https://acme.slack.com/archives/C1/p{id}")),
            asks: Vec::new(),
            following: false,
            relevance: Relevance::Fyi,
            relevance_reasons: Vec::new(),
        }
    }

    fn names(key: &Key) -> String {
        match key.id.as_str() {
            "U1" => "Alice".to_string(),
            _ => "Bob".to_string(),
        }
    }

    #[test]
    fn items_become_citable_lines() {
        let items = [
            item("1", 0, "U1", "hello there", false),
            item("2", 60, "U2", "hi back", true),
        ];
        let transcript = Transcript::build(
            "#general",
            items.iter().cloned(),
            &names,
            Budget::CONVERSATION,
        );
        assert!(!transcript.partial);
        assert_eq!(transcript.items, 2);
        let text = transcript.render();
        assert!(text.starts_with("Transcript of #general."));
        assert!(
            text.contains(
                "[2023-11-14 22:13] Alice: hello there (https://acme.slack.com/archives/C1/p1)"
            ),
            "{text}"
        );
        assert!(
            text.contains("    (reply in thread) [2023-11-14 22:14] Bob: hi back"),
            "{text}"
        );
        assert_eq!(
            transcript.newest,
            Some(DateTime::<Utc>::from_timestamp(1_700_000_060, 0).unwrap())
        );
    }

    #[test]
    fn a_transcript_over_budget_keeps_the_newest_items_and_says_so() {
        let items: Vec<Item> = (0..100)
            .map(|n| item(&n.to_string(), n, "U1", &"x".repeat(50), false))
            .collect();
        let transcript = Transcript::build("#general", items.iter().cloned(), &names, Budget(1500));
        assert!(transcript.partial);
        assert!(transcript.bytes <= 1500, "{}", transcript.bytes);
        assert_eq!(transcript.items, transcript.lines.len());
        // The newest lines kept are the newest items.
        assert!(transcript.lines.last().unwrap().contains("] Alice: xxxx"));
        assert!(
            transcript
                .render()
                .contains("(Older messages were left out to fit.)")
        );
    }

    #[test]
    fn items_without_text_are_skipped() {
        let items = [item("1", 0, "U1", "   ", false)];
        let transcript = Transcript::build(
            "#general",
            items.iter().cloned(),
            &names,
            Budget::CONVERSATION,
        );
        assert!(transcript.is_empty());
        assert!(format_item(&items[0], &names).is_none());
    }
}
