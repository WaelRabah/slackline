//! Plain-text rendering for the terminal: compact lines, no decoration.

use std::collections::HashMap;

use chrono::Local;
use slackline_core::{Item, Relevance, Space, SpaceKind};

/// Names of people by id, for authors.
pub type Names = HashMap<String, String>;

/// One line per conversation: unread count, title, kind, and the id other commands take.
pub fn space_line(space: &Space) -> String {
    format!(
        "{:>4}  {:<32} {:<15} {}",
        space.unread.label(),
        truncate(space.title.trim(), 32),
        kind(space.kind),
        space.key.id
    )
}

pub fn kind(kind: SpaceKind) -> &'static str {
    match kind {
        SpaceKind::Channel => "channel",
        SpaceKind::PrivateChannel => "private channel",
        SpaceKind::DirectMessage => "direct message",
        SpaceKind::GroupDirectMessage => "group message",
        SpaceKind::Project => "project",
        SpaceKind::Board => "board",
        SpaceKind::Other => "conversation",
    }
}

/// A message as readable lines: time, author and text, then attachments and reactions.
pub fn item_lines(item: &Item, names: &Names) -> Vec<String> {
    let time = item.created.with_timezone(&Local).format("%H:%M");
    let author = match &item.author {
        Some(key) => names
            .get(&key.id)
            .cloned()
            .unwrap_or_else(|| abbreviate(&key.id)),
        None => "unknown".to_string(),
    };
    let marker = match (item.relevance, item.is_reply) {
        (Relevance::NeedsYou, _) => "!",
        (_, true) => "↳",
        (Relevance::Following, _) => "•",
        _ => " ",
    };
    let head = format!("{marker} {time} {author}");
    let indent = " ".repeat(2 + 5 + 1 + display_width(&author) + 2);
    let mut lines = Vec::new();
    for (index, line) in item.body.plain_text().lines().enumerate() {
        if index == 0 {
            lines.push(format!("{head}  {line}"));
        } else {
            lines.push(format!("{indent}{line}"));
        }
    }
    if item.body.is_empty() {
        lines.push(head);
    }
    for attachment in &item.attachments {
        lines.push(format!(
            "{indent}[{}: {}]",
            attachment_label(attachment.kind),
            attachment.title
        ));
    }
    if item.reply_count > 0 && !item.is_reply {
        lines.push(format!("{indent}↳ {} replies", item.reply_count));
    }
    let reactions: Vec<String> = item
        .reactions
        .iter()
        .map(|reaction| {
            format!(
                ":{}{} {}",
                reaction.name,
                if reaction.includes_me { "+" } else { "" },
                reaction.count
            )
        })
        .collect();
    if !reactions.is_empty() {
        lines.push(format!("{indent}{}", reactions.join("  ")));
    }
    lines
}

fn attachment_label(kind: slackline_core::AttachmentKind) -> &'static str {
    match kind {
        slackline_core::AttachmentKind::Image => "image",
        slackline_core::AttachmentKind::Video => "video",
        slackline_core::AttachmentKind::Audio => "audio",
        slackline_core::AttachmentKind::Document => "file",
        slackline_core::AttachmentKind::Link => "link",
        slackline_core::AttachmentKind::Other => "attachment",
    }
}

/// A short stand-in for a person whose name is not known.
fn abbreviate(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn truncate(text: &str, max: usize) -> String {
    slackline_core::truncate(text, max)
}

/// Approximate display width: most text is one column per character.
fn display_width(text: &str) -> usize {
    text.chars().count()
}
