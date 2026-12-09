//! Slack as a source: the shared model translated from Slack's objects.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Duration as Days, Utc};
use slackline_core::{
    Account, AccountId, AccountState, Item, ItemPage, Key, Reaction, Space, Unread,
};
use slackline_secrets::Session;
use slackline_slack::{
    LiveKind, LiveStatus, Names, SlackClient, SlackError, parse_ts, run_live, translate,
};
use slackline_store::Position;
use tokio::sync::mpsc;

use crate::source::{
    Directory, Identity, LiveEvent, LiveState, SearchPage, Source, SourceError, SpaceActivity,
};

/// Searches cover this many days by default, as in the terminal client.
pub const SEARCH_DAYS: i64 = 14;

struct State {
    workspace: translate::Workspace,
    me: String,
}

/// One signed-in Slack workspace.
pub struct SlackSource {
    client: SlackClient,
    account: OnceLock<AccountId>,
    state: RwLock<State>,
}

impl SlackSource {
    pub fn new(session: Session) -> Self {
        Self::with_client(SlackClient::new(session))
    }

    /// With a client that talks to another API base. For test fixtures.
    pub fn with_client(client: SlackClient) -> Self {
        Self {
            client,
            account: OnceLock::new(),
            state: RwLock::new(State {
                workspace: translate::Workspace {
                    account: AccountId::parse("slack:none").expect("valid account id"),
                    team_url: None,
                    names: Names::default(),
                },
                me: String::new(),
            }),
        }
    }

    fn workspace(&self) -> translate::Workspace {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .workspace
            .clone()
    }

    fn me(&self) -> String {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .me
            .clone()
    }

    fn key(&self, id: &str) -> Option<Key> {
        Some(Key::new(self.account.get()?.clone(), id))
    }

    /// People's names and emoji aliases, used while translating text.
    async fn load_names(&self, users: &[slackline_slack::wire::User]) -> Result<(), SlackError> {
        let mut aliases = HashMap::new();
        if let Ok(list) = self.client.emojis().await {
            for (name, emoji) in list.emoji {
                aliases.insert(name, emoji.value);
            }
        }
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.workspace.names.users = users
            .iter()
            .filter(|user| !user.id.is_empty())
            .map(|user| (user.id.clone(), translate::display_name(user)))
            .collect();
        state.workspace.names.aliases = aliases;
        Ok(())
    }

    fn translate(&self, message: &slackline_slack::wire::Message, channel: &str) -> Option<Item> {
        translate::item(&self.workspace(), &self.me(), message, channel)
    }

    /// Slack reactions as the shared model counts them.
    fn reactions_of(&self, reactions: Vec<slackline_slack::wire::Reaction>) -> Vec<Reaction> {
        let me = self.me();
        reactions
            .into_iter()
            .filter(|reaction| reaction.count > 0)
            .map(|reaction| Reaction {
                name: reaction.name,
                count: u32::try_from(reaction.count).unwrap_or(u32::MAX),
                includes_me: reaction.users.contains(&me),
            })
            .collect()
    }

    fn ts(at: DateTime<Utc>) -> String {
        format!("{}.{:09}", at.timestamp(), at.timestamp_subsec_nanos())
    }

    fn from(error: SlackError) -> SourceError {
        match error {
            SlackError::Transport | SlackError::Timeout | SlackError::Connect => {
                SourceError::Transport
            }
            SlackError::RateLimited { retry_after } => SourceError::RateLimited(retry_after),
            error if error.is_invalid_session() => SourceError::InvalidSession,
            SlackError::Api { code, .. } => SourceError::Rejected(format!("Slack: {code}")),
            other => SourceError::Unavailable(other.to_string()),
        }
    }
}

#[async_trait]
impl Source for SlackSource {
    fn account(&self) -> Option<AccountId> {
        self.account.get().cloned()
    }

    async fn sign_in(&self) -> Result<Identity, SourceError> {
        let who = self.client.auth_test().await.map_err(Self::from)?;
        let account = AccountId::new(
            &slackline_core::SourceId::from_static("slack"),
            &who.team_id,
        )
        .map_err(|_| SourceError::InvalidSession)?;
        let _ = self.account.set(account.clone());
        {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.workspace = translate::Workspace::new(account.clone(), who.url.as_deref());
            state.me = who.user_id.clone();
        }
        Ok(Identity {
            account: Account {
                id: account,
                label: if who.team.is_empty() {
                    "Slack".to_string()
                } else {
                    who.team.clone()
                },
                detail: who
                    .url
                    .as_deref()
                    .and_then(|url| url.strip_prefix("https://"))
                    .map(|host| host.trim_end_matches('/').to_string()),
                me: Some(Key::new(
                    self.account
                        .get()
                        .cloned()
                        .ok_or(SourceError::InvalidSession)?,
                    who.user_id,
                )),
                state: AccountState::Polling,
            },
        })
    }

    async fn directory(&self) -> Result<Directory, SourceError> {
        let (conversations, users) =
            match tokio::try_join!(self.client.conversations(), self.client.users()) {
                Ok(pair) => pair,
                Err(error) => return Err(Self::from(error)),
            };
        let sections = self
            .client
            .sections()
            .await
            .unwrap_or_default()
            .into_iter()
            .flat_map(|section| {
                section
                    .channel_ids_page
                    .channel_ids
                    .into_iter()
                    .map(move |id| (id, section.name.clone()))
            })
            .collect::<HashMap<String, String>>();
        self.load_names(&users).await.map_err(Self::from)?;
        let workspace = self.workspace();
        let spaces = conversations
            .iter()
            .filter_map(|conversation| {
                let mut space = translate::space(&workspace, conversation)?;
                space.section = sections
                    .get(&space.key.id)
                    .cloned()
                    .filter(|name| !name.is_empty());
                Some(space)
            })
            .collect();
        let people = users
            .iter()
            .filter_map(|user| translate::person(&workspace.account, user))
            .collect();
        Ok(Directory { spaces, people })
    }

    async fn activity(&self) -> Result<Vec<SpaceActivity>, SourceError> {
        let page = self.client.activity().await.map_err(Self::from)?;
        let Some(account) = self.account() else {
            return Err(SourceError::Unavailable("not signed in".into()));
        };
        Ok(page
            .channels
            .into_iter()
            .filter(|entry| !entry.id.is_empty())
            .map(|entry| {
                SpaceActivity::new(
                    Key::new(account.clone(), entry.id),
                    parse_ts(&entry.last_read),
                    entry.has_unreads,
                )
            })
            .collect())
    }

    async fn history(
        &self,
        space: &Key,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError> {
        let page = self
            .client
            .history_page(&space.id, before, None, false, "")
            .await
            .map_err(Self::from)?;
        let workspace = self.workspace();
        let me = self.me();
        // Slack lists the newest first. Keep the newest `limit`, oldest first.
        let mut all: Vec<Item> = page
            .messages
            .iter()
            .rev()
            .filter(|message| translate::is_content(message))
            .filter_map(|message| translate::item(&workspace, &me, message, &space.id))
            .collect();
        let overflow = all.len() > limit as usize;
        all.sort_by_key(|item| item.created);
        let items = all.split_off(all.len().saturating_sub(limit as usize));
        let more = overflow || page.has_more;
        let next_cursor = more
            .then(|| items.first().map(|item| item.key.id.clone()))
            .flatten();
        Ok(ItemPage { items, next_cursor })
    }

    async fn thread(
        &self,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, SourceError> {
        let page = self
            .client
            .replies_page(&space.id, root, before, "")
            .await
            .map_err(Self::from)?;
        let workspace = self.workspace();
        let me = self.me();
        // Slack lists the newest first. Everything is read in order, then the newest
        // `limit` replies are kept; the thread's first item is always included.
        let all: Vec<Item> = page
            .messages
            .iter()
            .rev()
            .filter(|message| translate::is_content(message))
            .filter_map(|message| translate::item(&workspace, &me, message, &space.id))
            .collect();
        let root_item = all.iter().find(|item| item.key.id == root).cloned();
        let mut replies: Vec<Item> = all.into_iter().filter(|item| item.key.id != root).collect();
        let overflow = replies.len() > limit as usize;
        if overflow {
            replies.drain(..replies.len() - limit as usize);
        }
        let more = overflow || page.has_more;
        let next_cursor = more
            .then(|| {
                replies
                    .first()
                    .or(root_item.as_ref())
                    .map(|item| item.key.id.clone())
            })
            .flatten();
        let mut items = Vec::new();
        items.extend(root_item);
        items.extend(replies);
        Ok(ItemPage { items, next_cursor })
    }

    async fn send(
        &self,
        space: &Key,
        thread: Option<&str>,
        text: &str,
    ) -> Result<Item, SourceError> {
        let message = self
            .client
            .send(&space.id, thread, text)
            .await
            .map_err(Self::from)?;
        self.translate(&message, &space.id).ok_or_else(|| {
            SourceError::Unavailable(
                "Slack accepted the message but returned no usable copy".into(),
            )
        })
    }

    async fn react(
        &self,
        space: &Key,
        item: &Key,
        emoji: &str,
        remove: bool,
    ) -> Result<Vec<Reaction>, SourceError> {
        let name = emoji.trim_matches(':');
        if name.is_empty() {
            return Err(SourceError::Unavailable("an emoji name is required".into()));
        }
        match self.client.react(&space.id, &item.id, name, remove).await {
            Ok(()) => {}
            // Already reacted, or nothing to remove: the state is what was asked for.
            Err(error) if error.is_benign() => {}
            Err(error) => return Err(Self::from(error)),
        }
        let reactions = self
            .client
            .reactions(&space.id, &item.id)
            .await
            .map_err(Self::from)?;
        Ok(self.reactions_of(reactions))
    }

    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceError> {
        let (bytes, _mime) = self.client.fetch(url).await.map_err(Self::from)?;
        Ok(bytes)
    }

    async fn mark_read(&self, position: &Position, item: &str) -> Result<(), SourceError> {
        let result = match &position.thread {
            None => self.client.mark(&position.space.id, item).await,
            Some(thread) => {
                self.client
                    .mark_thread(&position.space.id, thread, item)
                    .await
            }
        };
        match result {
            Ok(()) => Ok(()),
            // The thread or message is gone; there is nothing left to mark.
            Err(error) if error.is_benign() => Ok(()),
            Err(error) => Err(Self::from(error)),
        }
    }

    async fn count_unread(
        &self,
        space: &Space,
        after: Option<DateTime<Utc>>,
    ) -> Result<Unread, SourceError> {
        let after = after.map(Self::ts);
        let (count, exact) = self
            .client
            .count_unread(&space.key.id, after.as_deref(), None, &self.me())
            .await
            .map_err(Self::from)?;
        Ok(Unread {
            lower_bound: count,
            has_more: !exact,
        })
    }

    async fn search(&self, query: &str, days: u32) -> Result<SearchPage, SourceError> {
        let since = Utc::now() - Days::days(i64::from(days.max(1)));
        let after_date = (since - Days::days(1)).format("%Y-%m-%d").to_string();
        let response = self
            .client
            .search(query, &after_date)
            .await
            .map_err(Self::from)?;
        let workspace = self.workspace();
        let me = self.me();
        let hits = response
            .messages
            .matches
            .into_iter()
            .filter(|hit| !hit.channel.id.is_empty())
            .filter(|hit| parse_ts(&hit.message.ts).is_some_and(|at| at >= since))
            .filter_map(|hit| {
                let item = translate::item(&workspace, &me, &hit.message, &hit.channel.id)?;
                let space = translate::space(&workspace, &hit.channel)?;
                Some((item, space))
            })
            .collect::<Vec<_>>();
        let total = response
            .messages
            .pagination
            .total_count
            .max(response.messages.paging.total);
        Ok(SearchPage {
            hits,
            truncated: total > 100,
        })
    }

    async fn open_direct(&self, person: &Key) -> Result<Space, SourceError> {
        let conversation = self
            .client
            .open_direct(&person.id)
            .await
            .map_err(Self::from)?;
        let workspace = self.workspace();
        translate::space(&workspace, &conversation)
            .ok_or_else(|| SourceError::Unavailable("Slack returned no conversation".into()))
    }

    async fn space(&self, key: &Key) -> Result<Option<Space>, SourceError> {
        let value: serde_json::Value = self
            .client
            .call("conversations.info", &[("channel", key.id.as_str())])
            .await
            .map_err(Self::from)?;
        let conversation: slackline_slack::wire::Conversation =
            serde_json::from_value(value.get("channel").cloned().unwrap_or_default())
                .map_err(|_| Self::from(SlackError::Decode))?;
        Ok(translate::space(&self.workspace(), &conversation))
    }

    async fn run_live(
        &self,
        events: mpsc::Sender<LiveEvent>,
        status: Arc<dyn Fn(LiveState) + Send + Sync>,
    ) {
        let (wire, mut incoming) = mpsc::channel(256);
        let client = self.client.clone();
        let relay = Arc::clone(&status);
        let status_bridge = Arc::new(move |state: LiveStatus| {
            relay(match state {
                LiveStatus::Connecting => LiveState::Connecting,
                LiveStatus::Live => LiveState::Live,
                LiveStatus::Reconnecting { retry_in } => LiveState::Reconnecting { retry_in },
            });
        });
        let connection = tokio::spawn(run_live(client, wire, status_bridge));
        while let Some(event) = incoming.recv().await {
            match event.kind {
                LiveKind::Connected => {
                    let _ = events.send(LiveEvent::Connected).await;
                }
                LiveKind::Message(message) | LiveKind::Changed(message) => {
                    if !translate::is_content(&message) {
                        continue;
                    }
                    if let Some(item) = self.translate(&message, "") {
                        let _ = events.send(LiveEvent::Item(Box::new(item))).await;
                    }
                }
                LiveKind::Deleted { channel, ts } => {
                    if !channel.is_empty()
                        && let Some(key) = self.key(&ts)
                    {
                        let _ = events.send(LiveEvent::Deleted(key)).await;
                    }
                }
                LiveKind::Reaction { channel, ts, .. } => {
                    // Reaction events carry a delta; the counts are read again so they
                    // stay authoritative.
                    if !channel.is_empty()
                        && let Ok(reactions) = self.client.reactions(&channel, &ts).await
                    {
                        let reactions = self.reactions_of(reactions);
                        if let Some(item) = self.key(&ts) {
                            let _ = events.send(LiveEvent::Reactions { item, reactions }).await;
                        }
                    }
                }
                LiveKind::Typing {
                    channel,
                    thread,
                    user,
                } => {
                    if let (Some(space), Some(person)) = (self.key(&channel), self.key(&user)) {
                        let _ = events
                            .send(LiveEvent::Typing {
                                space,
                                thread,
                                person,
                            })
                            .await;
                    }
                }
                LiveKind::Marked {
                    channel,
                    ts,
                    last_read,
                    thread,
                } => {
                    let last_read = last_read.or(Some(ts)).and_then(|ts| parse_ts(&ts));
                    if let Some(space) = self.key(&channel) {
                        let _ = events
                            .send(LiveEvent::Marked {
                                space,
                                thread,
                                last_read,
                            })
                            .await;
                    }
                }
                LiveKind::EmojiChanged => {
                    let _ = self.client.emojis().await.map(|list| {
                        let mut state = self
                            .state
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.workspace.names.aliases = list
                            .emoji
                            .into_iter()
                            .map(|(name, emoji)| (name, emoji.value))
                            .collect();
                    });
                }
            }
        }
        connection.abort();
    }
}
