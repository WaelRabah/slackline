//! Turns Slack's objects into the shared model.

use slackline_core::{
    AccountId, Attachment, AttachmentKind, Item, ItemKind, ItemState, Key, Person, Reaction,
    RichText, Space, SpaceKind,
};

use crate::mrkdwn::{self, Names};
use crate::parse_ts;
use crate::wire;

/// What translation needs to know about the signed-in workspace.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub account: AccountId,
    /// `https://workspace.slack.com`, used to build links to messages.
    pub team_url: Option<String>,
    pub names: Names,
}

impl Workspace {
    pub fn new(account: AccountId, team_url: Option<&str>) -> Self {
        Self {
            account,
            // Slack returns it with a trailing slash.
            team_url: team_url.map(|url| url.trim_end_matches('/').to_string()),
            names: Names::default(),
        }
    }

    fn key(&self, id: &str) -> Key {
        Key::new(self.account.clone(), id)
    }

    fn link(&self, channel: &str, ts: &str) -> Option<String> {
        let team_url = self.team_url.as_deref()?;
        Some(format!(
            "{team_url}/archives/{channel}/p{}",
            ts.replace('.', "")
        ))
    }
}

pub fn display_name(user: &wire::User) -> String {
    [
        &user.profile.display_name,
        &user.profile.real_name,
        &user.real_name,
        &user.name,
        &user.id,
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .cloned()
    .unwrap_or_else(|| "unknown".to_string())
}

pub fn person(account: &AccountId, user: &wire::User) -> Option<Person> {
    if user.id.is_empty() {
        return None;
    }
    Some(Person {
        key: Key::new(account.clone(), user.id.clone()),
        display_name: display_name(user),
        full_name: (!user.real_name.is_empty()).then(|| user.real_name.clone()),
        title: (!user.profile.title.is_empty()).then(|| user.profile.title.clone()),
        avatar: user.profile.image_192.clone(),
        is_bot: user.is_bot.unwrap_or(false),
    })
}

/// The author of a message: a person, a bot, or a named integration.
pub fn author(account: &AccountId, names: &Names, message: &wire::Message) -> Option<Person> {
    if !message.user.is_empty() {
        return Some(Person {
            key: Key::new(account.clone(), message.user.clone()),
            display_name: names
                .users
                .get(&message.user)
                .cloned()
                .unwrap_or_else(|| message.user.clone()),
            full_name: None,
            title: None,
            avatar: None,
            is_bot: false,
        });
    }
    let (id, name) = if !message.bot_id.is_empty() {
        (format!("bot:{}", message.bot_id), message.username.clone())
    } else if !message.username.is_empty() {
        (
            format!("bot:{}", message.username),
            message.username.clone(),
        )
    } else {
        return None;
    };
    Some(Person {
        key: Key::new(account.clone(), id),
        display_name: if name.is_empty() {
            "bot".to_string()
        } else {
            name
        },
        full_name: None,
        title: None,
        avatar: None,
        is_bot: true,
    })
}

pub fn space(workspace: &Workspace, conversation: &wire::Conversation) -> Option<Space> {
    if conversation.id.is_empty() {
        return None;
    }
    let kind = if conversation.is_im {
        SpaceKind::DirectMessage
    } else if conversation.is_mpim {
        SpaceKind::GroupDirectMessage
    } else if conversation.is_private {
        SpaceKind::PrivateChannel
    } else {
        SpaceKind::Channel
    };
    let (name, title) = match kind {
        SpaceKind::DirectMessage => {
            let title = workspace
                .names
                .users
                .get(&conversation.user)
                .cloned()
                .unwrap_or_else(|| "Direct message".to_string());
            (conversation.user.clone(), title)
        }
        SpaceKind::GroupDirectMessage => {
            let name = if conversation.name.is_empty() {
                "group".to_string()
            } else {
                conversation.name.clone()
            };
            (name, "Group message".to_string())
        }
        _ => (conversation.name.clone(), format!("#{}", conversation.name)),
    };
    Some(Space {
        key: workspace.key(&conversation.id),
        kind,
        name,
        title,
        muted: false,
        unread: slackline_core::Unread::NONE,
        last_activity: conversation.last_read.as_deref().and_then(parse_ts),
        last_read: conversation.last_read.as_deref().and_then(parse_ts),
        link: workspace
            .team_url
            .as_ref()
            .map(|url| format!("{url}/archives/{}", conversation.id)),
        section: None,
    })
}

/// The root of the thread a message replies to. `None` for a thread's first message.
pub fn thread_root(message: &wire::Message) -> Option<String> {
    (!message.thread_ts.is_empty() && message.thread_ts != message.ts)
        .then(|| message.thread_ts.clone())
}

pub fn item(
    workspace: &Workspace,
    me: &str,
    message: &wire::Message,
    channel: &str,
) -> Option<Item> {
    let channel = if message.channel.is_empty() {
        channel
    } else {
        message.channel.as_str()
    };
    let created = parse_ts(&message.ts)?;
    if channel.is_empty() {
        return None;
    }
    let text_block = mrkdwn::parse(&message.text, &workspace.names, &workspace.account);
    let mut blocks = text_block.blocks;
    for part in attached_text(message) {
        blocks.extend(mrkdwn::parse(&part, &workspace.names, &workspace.account).blocks);
    }
    let thread = thread_root(message);
    Some(Item {
        key: workspace.key(&message.ts),
        space: workspace.key(channel),
        is_reply: thread.is_some(),
        thread,
        reply_count: u32::try_from(message.reply_count.max(0)).unwrap_or(u32::MAX),
        kind: ItemKind::Message,
        author: author(&workspace.account, &workspace.names, message).map(|person| person.key),
        body: RichText { blocks },
        attachments: attachments(message),
        reactions: reactions(message, me),
        created,
        edited: message
            .edited
            .as_ref()
            .and_then(|edited| parse_ts(&edited.ts)),
        state: ItemState::Active,
        link: workspace.link(channel, &message.ts),
        asks: Vec::new(),
        following: false,
        relevance: slackline_core::Relevance::Fyi,
        relevance_reasons: Vec::new(),
    })
}

/// Whether a live message is content. Channel join and leave events are not.
pub fn is_content(message: &wire::Message) -> bool {
    matches!(
        message.subtype.as_str(),
        "" | "bot_message" | "file_share" | "me_message" | "thread_broadcast" | "reply_broadcast"
    )
}

/// Text a message carries beyond its own: attachment and Block Kit text, as the
/// terminal client reads it. Bots often put their content only there.
fn attached_text(message: &wire::Message) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut add = |value: &str| {
        let value = value.trim();
        if !value.is_empty() && !parts.iter().any(|part| part == value) {
            parts.push(value.to_string());
        }
    };
    for attachment in &message.attachments {
        add(&attachment.pretext);
        add(&attachment.title);
        add(&attachment.text);
        if attachment.text.is_empty() && attachment.title.is_empty() {
            add(&attachment.fallback);
        }
    }
    walk_blocks(&message.blocks, 0, &mut add);
    parts
}

fn walk_blocks(blocks: &[wire::Block], depth: usize, add: &mut impl FnMut(&str)) {
    if depth > 6 {
        return;
    }
    for block in blocks {
        add(&block.text);
        if let Some(accessory) = &block.accessory {
            walk_blocks(std::slice::from_ref(accessory), depth + 1, add);
        }
        walk_blocks(&block.elements, depth + 1, add);
        walk_blocks(&block.fields, depth + 1, add);
    }
}

fn attachments(message: &wire::Message) -> Vec<Attachment> {
    let mut out = Vec::new();
    for file in &message.files {
        let kind = if file.mimetype.starts_with("image/")
            || is_one_of(
                &file.filetype,
                &["png", "jpg", "jpeg", "gif", "webp", "heic"],
            ) {
            AttachmentKind::Image
        } else if file.mimetype.starts_with("video/")
            || is_one_of(&file.filetype, &["mp4", "mov", "webm", "mkv", "m4v"])
        {
            AttachmentKind::Video
        } else if file.mimetype.starts_with("audio/")
            || is_one_of(&file.filetype, &["mp3", "m4a", "wav", "ogg", "flac"])
        {
            AttachmentKind::Audio
        } else {
            AttachmentKind::Document
        };
        // Only still images can be previewed; a video's own address is never handed out.
        let preview_url = [
            file.thumb_360.as_str(),
            file.thumb_720.as_str(),
            file.thumb_video.as_str(),
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .or(
            (kind == AttachmentKind::Image && !file.url_private.is_empty())
                .then_some(file.url_private.as_str()),
        )
        .map(str::to_string);
        let title = [&file.title, &file.name]
            .into_iter()
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| "file".to_string());
        out.push(Attachment {
            kind,
            title,
            link: (!file.permalink.is_empty()).then(|| file.permalink.clone()),
            preview_url,
            mime: (!file.mimetype.is_empty()).then(|| file.mimetype.clone()),
            size: file.size,
        });
    }
    for attachment in &message.attachments {
        let link = [&attachment.original_url, &attachment.from_url]
            .into_iter()
            .find(|value| !value.is_empty())
            .and_then(|value| slackline_core::safe_link(value));
        let image = [&attachment.image_url, &attachment.thumb_url]
            .into_iter()
            .find(|value| !value.is_empty() && slack_hosted(value));
        let title = [&attachment.title, &attachment.service_name]
            .into_iter()
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| link.clone().unwrap_or_else(|| "attachment".to_string()));
        out.push(Attachment {
            kind: if image.is_some() {
                AttachmentKind::Image
            } else {
                AttachmentKind::Link
            },
            title,
            link,
            // External images are linked, never fetched.
            preview_url: image.map(|url| url.to_string()),
            mime: None,
            size: None,
        });
    }
    for block in image_blocks(&message.blocks, 0) {
        out.push(Attachment {
            kind: AttachmentKind::Image,
            title: if block.alt_text.is_empty() {
                "image".to_string()
            } else {
                block.alt_text.clone()
            },
            link: None,
            preview_url: block.image_url.clone().filter(|url| slack_hosted(url)),
            mime: None,
            size: None,
        });
    }
    out
}

fn image_blocks(blocks: &[wire::Block], depth: usize) -> Vec<&wire::Block> {
    if depth > 6 {
        return Vec::new();
    }
    let mut found: Vec<&wire::Block> = blocks
        .iter()
        .filter(|block| block.image_url.is_some())
        .collect();
    for block in blocks {
        if let Some(accessory) = &block.accessory {
            found.extend(image_blocks(std::slice::from_ref(accessory), depth + 1));
        }
        found.extend(image_blocks(&block.elements, depth + 1));
    }
    found
}

fn is_one_of(value: &str, options: &[&str]) -> bool {
    options.contains(&value)
}

/// Addresses the session may fetch from: Slack's own file hosts.
fn slack_hosted(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    [
        "slack.com",
        "slack-edge.com",
        "slack-files.com",
        "slack-us.com",
        "slack-imgs.com",
    ]
    .iter()
    .any(|root| host == *root || host.ends_with(&format!(".{root}")))
}

fn reactions(message: &wire::Message, me: &str) -> Vec<Reaction> {
    message
        .reactions
        .iter()
        .filter(|reaction| reaction.count > 0)
        .map(|reaction| Reaction {
            name: reaction.name.clone(),
            count: u32::try_from(reaction.count).unwrap_or(u32::MAX),
            includes_me: reaction.users.iter().any(|user| user == me),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> Workspace {
        let mut workspace = Workspace::new(
            AccountId::parse("slack:T1").unwrap(),
            Some("https://acme.slack.com/"),
        );
        workspace.names.users.insert("U1".into(), "Alice".into());
        workspace
            .names
            .channels
            .insert("C1".into(), "general".into());
        workspace
    }

    #[test]
    fn people_fall_back_through_every_name() {
        let user = |id: &str, name: &str, real: &str, display: &str| wire::User {
            id: id.into(),
            name: name.into(),
            real_name: real.into(),
            profile: wire::Profile {
                display_name: display.into(),
                ..wire::Profile::default()
            },
            ..wire::User::default()
        };
        assert_eq!(
            display_name(&user("U1", "alice", "Alice Liddell", "Ali")),
            "Ali"
        );
        assert_eq!(
            display_name(&user("U1", "alice", "Alice Liddell", "")),
            "Alice Liddell"
        );
        assert_eq!(display_name(&user("U1", "alice", "", "")), "alice");
        assert_eq!(display_name(&user("U1", "", "", "")), "U1");
        assert_eq!(display_name(&wire::User::default()), "unknown");
        let found = person(
            &AccountId::parse("slack:T1").unwrap(),
            &user("U1", "alice", "Alice Liddell", ""),
        );
        assert_eq!(found.as_ref().unwrap().key.id, "U1");
        assert!(
            person(
                &AccountId::parse("slack:T1").unwrap(),
                &wire::User::default()
            )
            .is_none()
        );
    }

    #[test]
    fn bots_and_named_integrations_are_authors_too() {
        let account = AccountId::parse("slack:T1").unwrap();
        let names = Names::default();
        let message = wire::Message {
            bot_id: "B1".into(),
            username: "Deploy Bot".into(),
            ..wire::Message::default()
        };
        let bot = author(&account, &names, &message).unwrap();
        assert_eq!(bot.display_name, "Deploy Bot");
        assert!(bot.is_bot);
        let webhook = wire::Message {
            username: "GitHub".into(),
            ..wire::Message::default()
        };
        assert_eq!(
            author(&account, &names, &webhook).unwrap().display_name,
            "GitHub"
        );
        assert!(author(&account, &names, &wire::Message::default()).is_none());
    }

    #[test]
    fn conversations_become_spaces_with_readable_titles() {
        let workspace = workspace();
        let channel = space(
            &workspace,
            &wire::Conversation {
                id: "C1".into(),
                name: "general".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(channel.title, "#general");
        assert_eq!(channel.kind, SpaceKind::Channel);
        assert_eq!(space(&workspace, &wire::Conversation::default()), None);
        let direct = space(
            &workspace,
            &wire::Conversation {
                id: "D1".into(),
                is_im: true,
                user: "U1".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(direct.kind, SpaceKind::DirectMessage);
        assert_eq!(direct.title, "Alice");
        assert_eq!(direct.key.id, "D1");
        let locked = space(
            &workspace,
            &wire::Conversation {
                id: "G1".into(),
                is_mpim: true,
                is_private: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(locked.kind.is_direct());
        assert_eq!(locked.title, "Group message");
    }

    #[test]
    fn messages_carry_thread_structure_attachments_and_links() {
        let workspace = workspace();
        let message = wire::Message {
            ts: "1700000000.123456".into(),
            user: "U9".into(),
            text: "*done* <@U1>".into(),
            thread_ts: "1700000000.000001".into(),
            reply_count: 4,
            files: vec![wire::File {
                name: "shot.png".into(),
                mimetype: "image/png".into(),
                permalink: "https://files.slack.com/files-pri/T1-F1/shot.png".into(),
                thumb_360: "https://files.slack.com/files-tmb/T1-F1/shot_360.png".into(),
                ..Default::default()
            }],
            reactions: vec![wire::Reaction {
                name: "eyes".into(),
                count: 2,
                users: vec!["U1".into()],
            }],
            ..Default::default()
        };
        let translated = super::item(&workspace, "U1", &message, "C1").unwrap();
        assert!(translated.is_reply);
        assert_eq!(translated.thread.as_deref(), Some("1700000000.000001"));
        assert_eq!(translated.reply_count, 4);
        assert_eq!(translated.created.timestamp_subsec_nanos(), 123_456_000);
        assert_eq!(translated.author.as_ref().unwrap().id, "U9");
        assert!(translated.body.blocks[0].plain_text().contains("@Alice"));
        assert_eq!(translated.attachments.len(), 1);
        assert_eq!(translated.attachments[0].kind, AttachmentKind::Image);
        assert_eq!(translated.attachments[0].title, "shot.png");
        assert!(
            translated.attachments[0]
                .preview_url
                .as_deref()
                .unwrap()
                .starts_with("https://files.slack.com/")
        );
        assert!(translated.reactions[0].includes_me);
        assert_eq!(
            translated.link.as_deref(),
            Some("https://acme.slack.com/archives/C1/p1700000000123456")
        );
        assert!(super::item(&workspace, "U1", &wire::Message::default(), "C1").is_none());
        assert_eq!(
            thread_root(&wire::Message {
                ts: "1.0".into(),
                thread_ts: "1.0".into(),
                ..Default::default()
            }),
            None
        );
    }

    #[test]
    fn bot_text_in_attachments_and_blocks_is_part_of_the_body() {
        let workspace = workspace();
        let message: wire::Message = serde_json::from_str(
            r#"{"ts":"2.0","bot_id":"B1","username":"CI","attachments":[{"fallback":"Deploy failed","text":"Deploy failed on 3 hosts","title":"Deploy"}],"blocks":[{"type":"section","text":{"type":"mrkdwn","text":"View <https://ci.test/1|run>"}}]}"#,
        ).unwrap();
        let translated = super::item(&workspace, "U1", &message, "C1").unwrap();
        let text = translated.body.plain_text();
        assert!(text.contains("Deploy"), "{text}");
        assert!(text.contains("Deploy failed on 3 hosts"), "{text}");
        assert!(text.contains("View run"), "{text}");
        assert_eq!(
            text.matches("Deploy failed").count(),
            1,
            "duplicate text is dropped once"
        );
        assert!(!translated.body.blocks.is_empty());
        assert!(is_content(&message));
        assert!(!is_content(&wire::Message {
            subtype: "channel_join".into(),
            ..Default::default()
        }));
    }

    #[test]
    fn link_cards_are_links_and_external_images_are_not_previews() {
        let workspace = workspace();
        let message: wire::Message = serde_json::from_str(
            r#"{"ts":"3.0","user":"U1","attachments":[{"title":"Example","original_url":"https://example.test/a","image_url":"https://img.example.test/x.png"},{"from_url":"https://example.test/b"}]}"#,
        )
        .unwrap();
        let translated = super::item(&workspace, "U1", &message, "C1").unwrap();
        assert_eq!(translated.attachments.len(), 2);
        assert_eq!(translated.attachments[0].kind, AttachmentKind::Link);
        assert_eq!(translated.attachments[0].preview_url, None);
        assert_eq!(
            translated.attachments[0].link.as_deref(),
            Some("https://example.test/a")
        );
        assert_eq!(translated.attachments[1].title, "https://example.test/b");
        let blocks: wire::Message = serde_json::from_str(
            r#"{"ts":"4.0","user":"U1","blocks":[{"type":"image","image_url":"https://files.slack.com/files-pri/x.png","alt_text":"chart"}]}"#,
        )
        .unwrap();
        let translated = super::item(&workspace, "U1", &blocks, "C1").unwrap();
        assert_eq!(translated.attachments[0].title, "chart");
        assert!(slack_hosted("https://files.slack.com/a"));
        assert!(!slack_hosted("https://evil.test/slack.com/a"));
    }
}
