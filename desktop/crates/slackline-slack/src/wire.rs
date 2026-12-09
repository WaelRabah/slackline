//! Slack's JSON shapes. Every field is optional on purpose: Slack adds and renames
//! fields, and an unknown or missing one must not make a response unreadable.

use serde::Deserialize;

/// Reads Slack text, which arrives either as a string or as `{"type": "mrkdwn", "text": "…"}`.
pub(crate) fn text_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(text) => Ok(text),
        serde_json::Value::Object(fields) => Ok(fields
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()),
        value => Err(D::Error::custom(format!("expected text, found {value}"))),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuthTest {
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub team_id: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub user_id: String,
    /// `https://workspace.slack.com/`, used to build links.
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Conversation {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The other person in a direct message.
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub is_im: bool,
    #[serde(default)]
    pub is_mpim: bool,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub is_archived: bool,
    #[serde(default)]
    pub is_member: Option<bool>,
    #[serde(default)]
    pub last_read: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub real_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub image_192: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct User {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub real_name: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub is_bot: Option<bool>,
    #[serde(default)]
    pub profile: Profile,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct File {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub mimetype: String,
    #[serde(default)]
    pub filetype: String,
    #[serde(default)]
    pub permalink: String,
    /// Fetchable only with the session; clients ask the daemon for it.
    #[serde(default)]
    pub url_private: String,
    #[serde(default)]
    pub thumb_360: String,
    #[serde(default)]
    pub thumb_720: String,
    #[serde(default)]
    pub thumb_video: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Attachment {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pretext: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub fallback: String,
    #[serde(default)]
    pub image_url: String,
    #[serde(default)]
    pub thumb_url: String,
    #[serde(default)]
    pub from_url: String,
    #[serde(default)]
    pub original_url: String,
    #[serde(default)]
    pub service_name: String,
    #[serde(default)]
    pub video_html: String,
}

/// A Block Kit block. Only the text and image parts are read.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Block {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "text_value")]
    pub text: String,
    #[serde(default, deserialize_with = "text_value")]
    pub alt_text: String,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub elements: Vec<Block>,
    #[serde(default)]
    pub fields: Vec<Block>,
    #[serde(default)]
    pub accessory: Option<Box<Block>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Reaction {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub count: i64,
    #[serde(default)]
    pub users: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Edited {
    #[serde(default)]
    pub ts: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub bot_id: String,
    /// What bots show as their name.
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub thread_ts: String,
    #[serde(default)]
    pub reply_count: i64,
    #[serde(default)]
    pub reply_users_count: Option<i64>,
    #[serde(default)]
    pub latest_reply: String,
    #[serde(default)]
    pub subtype: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub last_read: String,
    #[serde(default)]
    pub edited: Option<Edited>,
    #[serde(default)]
    pub files: Vec<File>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub blocks: Vec<Block>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResponseMetadata {
    #[serde(default)]
    pub next_cursor: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct History {
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub response_metadata: ResponseMetadata,
}

/// A conversation snapshot from Slack's internal session interface.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub id: String,
    /// The timestamp of a message, not the time the user opened the UI.
    #[serde(default)]
    pub last_read: String,
    #[serde(default)]
    pub has_unreads: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ActivityPage {
    pub channels: Vec<Activity>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Section {
    #[serde(default)]
    pub channel_section_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub channel_ids_page: ChannelIdsPage,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChannelIdsPage {
    #[serde(default)]
    pub channel_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SocketUrl {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub primary_websocket_url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Emoji {
    #[serde(default)]
    pub name: String,
    /// `alias:other` when this name is an alias of another emoji.
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchMatch {
    #[serde(flatten)]
    pub message: Message,
    #[serde(default)]
    pub channel: Conversation,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchMessages {
    #[serde(default)]
    pub matches: Vec<SearchMatch>,
    #[serde(default)]
    pub paging: Paging,
    #[serde(default)]
    pub pagination: Pagination,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Paging {
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub pages: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pagination {
    #[serde(default)]
    pub total_count: i64,
    #[serde(default)]
    pub page_count: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchResult {
    #[serde(default)]
    pub messages: SearchMessages,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct EmojiList {
    #[serde(default)]
    pub emoji: std::collections::HashMap<String, Emoji>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_read_text_in_both_shapes_and_ignore_unknown_fields() {
        let message: Message = serde_json::from_str(
            r#"{"ts":"1.0","user":"U1","text":"hi","future":{"x":1},"blocks":[
                {"type":"section","text":{"type":"mrkdwn","text":"body"}},
                {"type":"context","elements":[{"type":"mrkdwn","text":"ctx"}]},
                {"type":"image","image_url":"https://f/x.png","alt_text":"a logo"},
                {"type":"actions","elements":[{"type":"button","text":{"type":"plain_text","text":"Go"}}]}
            ],"reactions":[{"name":"eyes","count":2,"users":["U1"]}],"reply_count":3}"#,
        )
        .unwrap();
        assert_eq!(message.blocks[0].text, "body");
        assert_eq!(message.blocks[1].elements[0].text, "ctx");
        assert_eq!(
            message.blocks[2].image_url.as_deref(),
            Some("https://f/x.png")
        );
        assert_eq!(message.blocks[2].alt_text, "a logo");
        let empty: Message = serde_json::from_str("{}").unwrap();
        assert!(empty.ts.is_empty() && empty.blocks.is_empty() && empty.reactions.is_empty());
    }
}
