//! Applying what a source pushes, and keeping conversations current in the background.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use chrono::Utc;
use slackline_core::{Activity, ActivityKind, Item, Key, Space, Unread, classify};
use slackline_protocol::Event;
use slackline_store::{Position, Store, StoreError};

use crate::engine::{ACTIVITY_POLL, DIRECTORY_EVERY, Engine, Runtime};
use crate::source::{LiveEvent, SourceError};
use crate::store_sync::with_store;

/// Live events already applied are dropped, since a reconnect can replay them.
const SEEN_LIMIT: usize = 8192;

/// The setting that marks a thread the viewer follows.
pub(super) fn followed_key(space: &Key, root: &str) -> String {
    format!("follow/{}/{}", space.short(), root)
}

pub(super) fn is_followed(store: &Store, space: &Key, root: &str) -> bool {
    store
        .get(&followed_key(space, root))
        .is_ok_and(|value| value.is_some())
}

/// What makes an item "the same one already applied".
fn fingerprint(item: &Item) -> String {
    format!(
        "{}/{:?}/{}/{}/{}",
        item.key.short(),
        item.edited
            .map(|at| at.timestamp_nanos_opt().unwrap_or_default()),
        item.reply_count,
        item.reactions.len(),
        item.attachments.len()
    )
}

fn remember(seen: &mut HashMap<String, ()>, order: &mut VecDeque<String>, key: String) -> bool {
    if seen.contains_key(&key) {
        return false;
    }
    seen.insert(key.clone(), ());
    order.push_back(key);
    while order.len() > SEEN_LIMIT {
        if let Some(old) = order.pop_front() {
            seen.remove(&old);
        }
    }
    true
}

impl Engine {
    /// Applies live events from one account, for as long as the source sends them.
    pub(super) async fn live_loop(
        &self,
        runtime: &Runtime,
        mut incoming: tokio::sync::mpsc::Receiver<LiveEvent>,
    ) {
        let mut seen = HashMap::new();
        let mut order = VecDeque::new();
        while let Some(event) = incoming.recv().await {
            let result = match event {
                LiveEvent::Connected => {
                    // Anything may have happened while the connection was down.
                    self.refresh_directory(runtime).await;
                    self.refresh_activity(runtime).await;
                    Ok(())
                }
                LiveEvent::Item(item) => {
                    let item = *item;
                    if !remember(&mut seen, &mut order, fingerprint(&item)) {
                        continue;
                    }
                    self.store_item(runtime, item).await.map(|_| ())
                }
                LiveEvent::Deleted(key) => self.delete_item(&key).await,
                LiveEvent::Reactions { item, reactions } => {
                    self.set_reactions(&item, reactions).await
                }
                LiveEvent::Typing {
                    space,
                    thread,
                    person,
                } => {
                    self.push(Event::Typing {
                        space,
                        thread,
                        people: vec![person],
                    });
                    Ok(())
                }
                LiveEvent::Marked {
                    space,
                    thread,
                    last_read,
                } => self.remote_mark(&space, thread, last_read).await,
            };
            if let Err(error) = result {
                slackline_logging::error("live", format!("cannot store a live update: {error}"));
            }
        }
    }

    /// Decides an item's relevance, stores it, updates its conversation and tells
    /// clients. Returns whether the item was new.
    pub async fn store_item(&self, runtime: &Runtime, mut item: Item) -> Result<bool, StoreError> {
        let known = self
            .read({
                let key = item.space.clone();
                move |store| store.space(&key)
            })
            .await?;
        let space = match known {
            Some(space) => space,
            None => match runtime.source.space(&item.space).await {
                Ok(Some(space)) => {
                    let copy = space.clone();
                    self.read(move |store| store.put_spaces(&[copy], Utc::now()))
                        .await?;
                    space
                }
                _ => Space::placeholder(item.space.clone()),
            },
        };
        let own = item.author.as_ref() == Some(runtime.me());
        let observed = Utc::now();
        let viewer = runtime.viewer();
        let (stats, space, item) = self
            .read(move |store| {
                let root = item.thread.clone().unwrap_or_else(|| item.key.id.clone());
                item.following = is_followed(store, &item.space, &root);
                classify(&mut item, &space, &viewer);
                let stats = store.put_items(&[item.clone()], observed)?;
                if own {
                    // The viewer's own messages make the thread one they follow.
                    store.set(&followed_key(&item.space, &root), "1")?;
                }
                let mut space = space;
                if space.last_activity.is_none_or(|at| at < item.created) {
                    space.last_activity = Some(item.created);
                }
                if !own {
                    let count = space.unread.lower_bound.saturating_add(1);
                    space.unread = Unread {
                        lower_bound: count,
                        has_more: space.unread.has_more,
                    };
                }
                store.replace_space(&space)?;
                if stats.inserted > 0 {
                    store.add_activity(&[Activity {
                        id: item.key.id.clone(),
                        account: item.key.account.clone(),
                        kind: if item.is_reply {
                            ActivityKind::Replied
                        } else {
                            ActivityKind::Posted
                        },
                        at: item.created,
                        item: Some(item.key.clone()),
                        space: Some(item.space.clone()),
                        actor: item.author.clone(),
                        relevance: item.relevance,
                        link: item.link.clone(),
                    }])?;
                }
                Ok((stats, space, item))
            })
            .await?;
        if stats.inserted > 0 {
            self.push(Event::ItemCreated { item });
        } else if stats.updated > 0 {
            self.push(Event::ItemUpdated { item });
        }
        self.push(Event::SpaceUpdated { space });
        Ok(stats.inserted > 0)
    }

    async fn delete_item(&self, key: &Key) -> Result<(), StoreError> {
        let removed = key.clone();
        self.read(move |store| store.delete_items(&[removed], Utc::now()))
            .await?;
        self.push(Event::ItemDeleted { key: key.clone() });
        Ok(())
    }

    pub(super) async fn set_reactions(
        &self,
        key: &Key,
        reactions: Vec<slackline_core::Reaction>,
    ) -> Result<(), StoreError> {
        let key = key.clone();
        let updated = self
            .read(move |store| {
                let Some(mut item) = store.item(&key)? else {
                    return Ok(None);
                };
                item.reactions = reactions;
                store.put_items(&[item.clone()], Utc::now())?;
                Ok(Some(item))
            })
            .await?;
        if let Some(item) = updated {
            self.push(Event::ItemUpdated { item });
        }
        Ok(())
    }

    /// Another client of the viewer's marked a conversation read.
    async fn remote_mark(
        &self,
        space: &Key,
        _thread: Option<String>,
        last_read: Option<chrono::DateTime<Utc>>,
    ) -> Result<(), StoreError> {
        let key = space.clone();
        let updated = self
            .read(move |store| {
                let Some(mut space) = store.space(&key)? else {
                    return Ok(None);
                };
                if space
                    .last_read
                    .is_none_or(|at| last_read.is_some_and(|read| read > at))
                {
                    space.last_read = last_read;
                }
                space.unread = Unread::NONE;
                store.replace_space(&space)?;
                Ok(Some(space))
            })
            .await?;
        if let Some(space) = updated {
            self.push(Event::SpaceUpdated { space });
        }
        Ok(())
    }

    /// Sends a read position to its source once nothing newer arrives for a while.
    pub async fn schedule_mark(&self, runtime: &Runtime, position: Position, item: String) {
        let source = Arc::clone(&runtime.source);
        let store = Arc::clone(self.store());
        let sending = position.clone();
        let wait = self.read_debounce();
        let task = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            match source.mark_read(&sending, &item).await {
                Ok(()) => {
                    let position = sending.clone();
                    let _ = with_store(&store, move |store| store.mark_synced(&position)).await;
                }
                Err(error) => {
                    // The position stays pending and is sent again when the daemon starts.
                    slackline_logging::error("read", format!("cannot mark read: {error}"));
                }
            }
        });
        let mut marks = runtime.marks_lock();
        if let Some(previous) = marks.insert(position, task) {
            previous.abort();
        }
    }

    /// Sends read positions that were recorded but never acknowledged.
    pub(super) async fn resend_pending_marks(&self, runtime: &Runtime) {
        let pending = match self
            .read({
                let account = runtime.account().clone();
                move |store| store.unsynced_markers(&account)
            })
            .await
        {
            Ok(pending) => pending,
            Err(error) => {
                slackline_logging::error(
                    "read",
                    format!("cannot list pending read positions: {error}"),
                );
                return;
            }
        };
        for (position, marker) in pending {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            self.schedule_mark(runtime, position, marker.last_item)
                .await;
        }
    }

    /// Lists conversations and people again.
    pub async fn refresh_directory(&self, runtime: &Runtime) {
        let directory = match runtime.source.directory().await {
            Ok(directory) => directory,
            Err(error) => {
                slackline_logging::warn("source", format!("cannot list conversations: {error}"));
                return;
            }
        };
        let observed = Utc::now();
        let result = self
            .read(move |store| {
                store.put_people(&directory.people)?;
                store.put_spaces(&directory.spaces, observed)?;
                Ok(())
            })
            .await;
        match result {
            Ok(()) => self.push(Event::SpacesReset),
            Err(error) => {
                slackline_logging::error("store", format!("cannot save the directory: {error}"))
            }
        }
    }

    /// Asks for read state and unread counts, forever, a little behind real time.
    pub(super) async fn activity_loop(self: Arc<Self>, runtime: Arc<Runtime>) {
        let mut stopping = self.stopping();
        let mut cycle = 0u32;
        loop {
            if cycle % DIRECTORY_EVERY == 0 {
                self.refresh_directory(&runtime).await;
            }
            self.refresh_activity(&runtime).await;
            self.catch_up_if_due().await;
            cycle = cycle.wrapping_add(1);
            tokio::select! {
                _ = tokio::time::sleep(ACTIVITY_POLL) => {}
                _ = stopping.changed() => return,
            }
        }
    }

    async fn refresh_activity(&self, runtime: &Runtime) {
        let entries = match runtime.source.activity().await {
            Ok(entries) => entries,
            Err(error) => {
                slackline_logging::warn("source", format!("cannot read activity: {error}"));
                return;
            }
        };
        for entry in entries {
            let key = entry.space.clone();
            let Some(mut space) = self
                .read({
                    let key = key.clone();
                    move |store| store.space(&key)
                })
                .await
                .ok()
                .flatten()
            else {
                continue;
            };
            let mut changed = false;
            let last_read = entry.last_read();
            if last_read.is_some_and(|read| space.last_read.is_none_or(|at| read > at)) {
                space.last_read = last_read;
                changed = true;
            }
            if entry.has_unreads {
                // A count is only fetched when the badge is not already showing.
                if !space.unread.is_unread() {
                    match runtime.source.count_unread(&space, space.last_read).await {
                        Ok(unread) => {
                            space.unread = unread;
                            changed = true;
                        }
                        Err(SourceError::RateLimited(wait)) => {
                            tokio::time::sleep(wait).await;
                            return;
                        }
                        Err(error) => slackline_logging::warn(
                            "source",
                            format!("cannot count unread: {error}"),
                        ),
                    }
                }
            } else if space.unread.is_unread() {
                space.unread = Unread::NONE;
                changed = true;
            }
            if !changed {
                continue;
            }
            let copy = space.clone();
            if (self.read(move |store| store.replace_space(&copy)).await).is_err() {
                continue;
            }
            self.push(Event::SpaceUpdated { space });
        }
    }
}
