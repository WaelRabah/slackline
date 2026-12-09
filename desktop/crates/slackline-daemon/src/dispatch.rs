//! Answering one call from a client.

use std::sync::Arc;

use chrono::Utc;
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use serde::Serialize;
use slackline_core::{Space, Unread};
use slackline_protocol::{
    Ack, CLIENT_PROTOCOL, ClientCall, Draft, Event, Fetched, FindResults, People, Pong, RpcError,
    SearchResults, SessionInfo, Spaces, ThreadsPage,
};
use slackline_store::{Position, SpaceFilter};

use crate::engine::Engine;
use crate::live::followed_key;
use crate::pages::{source_rpc, store_rpc};
use crate::source::SourceError;

/// Slack refuses longer messages.
const MAX_MESSAGE_CHARS: usize = 40_000;

/// The largest page a client may ask for.
const MAX_PAGE: u32 = 200;

const FIND_RESULTS: usize = 20;

fn page_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(50).clamp(1, MAX_PAGE)
}

fn ok<T: Serialize>(value: T) -> Result<serde_json::Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::internal("the answer could not be encoded"))
}

impl Engine {
    /// Answers one call. Every error is a code a client can act on and a message that
    /// holds no credentials.
    pub async fn handle(self: &Arc<Self>, call: ClientCall) -> Result<serde_json::Value, RpcError> {
        match call {
            ClientCall::Ping => ok(Pong {
                protocol: CLIENT_PROTOCOL,
            }),

            ClientCall::Session => {
                let (accounts, plugins) = self
                    .read(|store| Ok((store.accounts()?, store.plugins()?)))
                    .await
                    .map_err(store_rpc)?;
                ok(SessionInfo {
                    protocol: CLIENT_PROTOCOL,
                    daemon_version: self.version().to_string(),
                    demo: false,
                    accounts,
                    plugins,
                })
            }

            ClientCall::SpacesList { source } => {
                let source = source
                    .as_deref()
                    .and_then(|name| slackline_core::SourceId::parse(name).ok());
                let spaces = self
                    .read(move |store| {
                        let spaces = store.spaces(&SpaceFilter {
                            include_muted: true,
                            ..SpaceFilter::default()
                        })?;
                        Ok(match source {
                            Some(source) => spaces
                                .into_iter()
                                .filter(|space| space.key.account.source() == Some(source.clone()))
                                .collect(),
                            None => spaces,
                        })
                    })
                    .await
                    .map_err(store_rpc)?;
                ok(Spaces { spaces })
            }

            ClientCall::History {
                space,
                before,
                limit,
            } => {
                let runtime = self.runtime_for(&space).await?;
                let page = self
                    .history(&runtime, &space, before.as_deref(), page_limit(limit))
                    .await?;
                ok(page)
            }

            ClientCall::Thread {
                space,
                root,
                before,
                limit,
            } => {
                if root.trim().is_empty() {
                    return Err(RpcError::invalid_params(
                        "a thread's first message is required",
                    ));
                }
                let runtime = self.runtime_for(&space).await?;
                let page = self
                    .thread(
                        &runtime,
                        &space,
                        &root,
                        before.as_deref(),
                        page_limit(limit),
                    )
                    .await?;
                ok(page)
            }

            ClientCall::Send {
                space,
                thread,
                text,
            } => {
                let text = text.trim();
                if text.is_empty() {
                    return Err(RpcError::invalid_params("the message is empty"));
                }
                if text.chars().count() > MAX_MESSAGE_CHARS {
                    return Err(RpcError::invalid_params(
                        "the message is longer than Slack accepts",
                    ));
                }
                let runtime = self.runtime_for(&space).await?;
                // A failed send is reported as such and never retried: it may have arrived.
                let sent = runtime
                    .source
                    .send(&space, thread.as_deref(), text)
                    .await
                    .map_err(source_rpc)?;
                let key = sent.key.clone();
                self.store_item(&runtime, sent).await.map_err(store_rpc)?;
                let stored = self
                    .read(move |store| store.item(&key))
                    .await
                    .map_err(store_rpc)?;
                ok(stored)
            }

            ClientCall::DraftSave {
                space,
                thread,
                text,
            } => {
                let text = text.chars().take(MAX_MESSAGE_CHARS).collect::<String>();
                let draft = slackline_core::Draft {
                    space,
                    thread,
                    text,
                    updated_at: Utc::now(),
                };
                self.read(move |store| store.save_draft(&draft))
                    .await
                    .map_err(store_rpc)?;
                ok(Ack::YES)
            }

            ClientCall::DraftGet { space, thread } => {
                let position = Position::new(space, thread);
                let draft = self
                    .read(move |store| store.draft(&position))
                    .await
                    .map_err(store_rpc)?;
                ok(Draft {
                    text: draft.map(|draft| draft.text).unwrap_or_default(),
                })
            }

            ClientCall::Fetch { url } => {
                let runtime = self.runtimes().await.into_iter().next().ok_or_else(|| {
                    RpcError::new(RpcError::NOT_SIGNED_IN, "no workspace is signed in")
                })?;
                // The source decides which hosts it will fetch from with its session.
                let data = runtime.source.fetch(&url).await.map_err(source_rpc)?;
                let mime = slackline_core::sniff_image(&data).map(str::to_string);
                ok(Fetched { url, mime, data })
            }

            ClientCall::OpenDirect { person } => {
                let runtime = self.runtime_for(&person).await?;
                let space = runtime
                    .source
                    .open_direct(&person)
                    .await
                    .map_err(source_rpc)?;
                let copy = space.clone();
                self.read(move |store| store.put_spaces(&[copy], Utc::now()))
                    .await
                    .map_err(store_rpc)?;
                self.push(Event::SpaceUpdated {
                    space: space.clone(),
                });
                ok(space)
            }

            ClientCall::MarkRead {
                space,
                item,
                thread,
            } => {
                if item.trim().is_empty() {
                    return Err(RpcError::invalid_params("a message is required"));
                }
                let runtime = self.runtime_for(&space).await?;
                let position = Position::new(space.clone(), thread.clone());
                let updated = self
                    .read({
                        let position = position.clone();
                        let space = space.clone();
                        let mark = item.clone();
                        move |store| {
                            store.mark_read(&position, &mark, Utc::now())?;
                            // Reading one thread leaves the conversation's badge alone.
                            let updated = match (&position.thread, store.space(&space)?) {
                                (None, Some(mut space)) => {
                                    space.unread = Unread::NONE;
                                    store.replace_space(&space)?;
                                    Some(space)
                                }
                                (Some(root), Some(_)) => {
                                    // Replies in a thread the viewer opened are worth following.
                                    store.set(&followed_key(&space, root), "1")?;
                                    None
                                }
                                _ => None,
                            };
                            Ok(updated)
                        }
                    })
                    .await
                    .map_err(store_rpc)?;
                if let Some(space) = updated {
                    self.push(Event::SpaceUpdated { space });
                }
                self.schedule_mark(&runtime, position, item).await;
                ok(Ack::YES)
            }

            ClientCall::React {
                space,
                item,
                emoji,
                remove,
            } => {
                let emoji = emoji.trim_matches(':').to_string();
                if emoji.is_empty()
                    || emoji.len() > 64
                    || !emoji
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
                {
                    return Err(RpcError::invalid_params(
                        "an emoji name such as eyes or thumbsup is required",
                    ));
                }
                let runtime = self.runtime_for(&space).await?;
                // Check before reacting, so the source is never asked about a message
                // this daemon cannot show.
                let known = self
                    .read({
                        let item = item.clone();
                        move |store| store.item(&item).map(|found| found.is_some())
                    })
                    .await
                    .map_err(store_rpc)?;
                if !known {
                    return Err(RpcError::invalid_params(
                        "that message is not loaded; open its conversation first",
                    ));
                }
                let reactions = runtime
                    .source
                    .react(&space, &item, &emoji, remove)
                    .await
                    .map_err(source_rpc)?;
                self.set_reactions(&item, reactions)
                    .await
                    .map_err(store_rpc)?;
                let stored = self
                    .read(move |store| store.item(&item))
                    .await
                    .map_err(store_rpc)?;
                ok(stored)
            }

            ClientCall::People { account } => {
                let people = self
                    .read(move |store| store.people(&account))
                    .await
                    .map_err(store_rpc)?;
                ok(People { people })
            }

            ClientCall::Find { query } => ok(self.find(&query).await?),

            ClientCall::Search { query, .. } => {
                let query = query.trim();
                if query.is_empty() {
                    return Err(RpcError::invalid_params("a search term is required"));
                }
                ok(self.search(query).await?)
            }

            // The daemon does not forward typing to Slack, so the answer is only an
            // acknowledgement.
            ClientCall::Typing { .. } => ok(Ack::YES),

            // Followed threads arrive with the threads feed in a later phase.
            ClientCall::Threads => ok(ThreadsPage {
                items: Vec::new(),
                next_cursor: None,
            }),

            ClientCall::Summary { space, thread } => {
                let position = Position::new(space, thread);
                ok(self.stored_summary(&position).await)
            }
            ClientCall::Summarize { space, thread } => {
                let position = Position::new(space.clone(), thread);
                let runtime = self.runtime_for(&space).await?;
                let summary = self
                    .summarize(&runtime, &position)
                    .await
                    .map_err(|reason| RpcError::new(RpcError::SOURCE_ERROR, reason))?;
                self.push(Event::SummaryReady {
                    space,
                    thread: position.thread.clone(),
                    summary: summary.clone(),
                });
                ok(Some(summary))
            }
            ClientCall::CatchUp => ok(self.stored_catch_up().await),
            ClientCall::CatchUpRun => {
                let summary = self
                    .run_catch_up()
                    .await
                    .map_err(|reason| RpcError::new(RpcError::SOURCE_ERROR, reason))?;
                ok(Some(summary))
            }
            ClientCall::UnreadsRun => {
                let summaries = self
                    .unread_summaries()
                    .await
                    .map_err(|reason| RpcError::new(RpcError::SOURCE_ERROR, reason))?;
                ok(summaries)
            }
            ClientCall::Assistant { question } => {
                let reply = self
                    .ask(&question)
                    .await
                    .map_err(|reason| RpcError::new(RpcError::SOURCE_ERROR, reason))?;
                ok(reply)
            }
            ClientCall::Shutdown => {
                self.begin_shutdown();
                ok(Ack::YES)
            }
        }
    }

    /// Conversations and people whose names fuzzy-match a query, best first.
    async fn find(&self, query: &str) -> Result<FindResults, RpcError> {
        let pattern = query.trim();
        let (spaces, people) = self
            .read(|store| {
                let spaces = store.spaces(&SpaceFilter {
                    include_muted: true,
                    ..SpaceFilter::default()
                })?;
                let mut people = Vec::new();
                for account in store.accounts()? {
                    people.extend(store.people(&account.id)?);
                }
                Ok((spaces, people))
            })
            .await
            .map_err(store_rpc)?;
        if pattern.is_empty() {
            return Ok(FindResults {
                spaces: spaces.into_iter().take(FIND_RESULTS).collect(),
                people: Vec::new(),
            });
        }
        let matcher = SkimMatcherV2::default();
        let ranked = |choices: Vec<(String, String)>| -> Vec<String> {
            let mut scored: Vec<(i64, String)> = choices
                .into_iter()
                .filter_map(|(id, text)| {
                    let score = matcher.fuzzy_match(&text, pattern)?;
                    Some((score, id))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            scored
                .into_iter()
                .take(FIND_RESULTS)
                .map(|(_, id)| id)
                .collect()
        };
        let space_ids = ranked(
            spaces
                .iter()
                .map(|space| {
                    (
                        space.key.to_string(),
                        format!("{} {}", space.title, space.name),
                    )
                })
                .collect(),
        );
        let people_ids = ranked(
            people
                .iter()
                .map(|person| (person.key.to_string(), person.display_name.clone()))
                .collect(),
        );
        Ok(FindResults {
            spaces: spaces
                .into_iter()
                .filter(|space| space_ids.contains(&space.key.to_string()))
                .collect(),
            people: people
                .into_iter()
                .filter(|person| people_ids.contains(&person.key.to_string()))
                .collect(),
        })
    }

    /// Searches every signed-in account and stores what it finds.
    async fn search(&self, query: &str) -> Result<SearchResults, RpcError> {
        let runtimes = self.runtimes().await;
        if runtimes.is_empty() {
            return Err(RpcError::new(
                RpcError::NOT_SIGNED_IN,
                "no workspace is signed in",
            ));
        }
        let mut items = Vec::new();
        let mut spaces = Vec::new();
        let mut truncated = false;
        let mut failure = None;
        for runtime in runtimes {
            match runtime.source.search(query, 14).await {
                Ok(page) => {
                    truncated |= page.truncated;
                    for (item, space) in page.hits {
                        self.store_fetched(&runtime, &space, vec![item.clone()])
                            .await
                            .map_err(store_rpc)?;
                        items.push(item);
                        if !spaces.iter().any(|known: &Space| known.key == space.key) {
                            spaces.push(space);
                        }
                    }
                }
                Err(SourceError::InvalidSession) => {
                    return Err(source_rpc(SourceError::InvalidSession));
                }
                Err(error) => failure = Some(source_rpc(error)),
            }
        }
        if items.is_empty()
            && let Some(failure) = failure
        {
            return Err(failure);
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.created));
        Ok(SearchResults {
            items,
            spaces,
            truncated,
        })
    }
}
