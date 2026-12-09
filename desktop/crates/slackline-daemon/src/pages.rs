//! Reading conversations and threads: from the store first, from the source only
//! when the store holds nothing older.

use std::sync::Arc;

use chrono::Utc;
use slackline_core::{Item, ItemPage, Key, Space, classify};
use slackline_protocol::RpcError;
use slackline_store::StoreError;

use crate::engine::{Engine, Runtime};
use crate::live::is_followed;
use crate::source::SourceError;

/// How many times one request may ask its source for an older page before giving up.
const FETCH_ATTEMPTS: usize = 5;

impl Engine {
    /// The conversation for a key, fetched from the source when the store lacks it.
    async fn ensure_space(&self, runtime: &Arc<Runtime>, space: &Key) -> Result<Space, RpcError> {
        if let Some(known) = self
            .read({
                let key = space.clone();
                move |store| store.space(&key)
            })
            .await
            .map_err(store_rpc)?
        {
            return Ok(known);
        }
        match runtime.source.space(space).await {
            Ok(Some(fetched)) => {
                let copy = fetched.clone();
                self.read(move |store| store.put_spaces(&[copy], Utc::now()))
                    .await
                    .map_err(store_rpc)?;
                Ok(fetched)
            }
            Ok(None) => Err(RpcError::invalid_params("that conversation does not exist")),
            Err(error) => Err(source_rpc(error)),
        }
    }

    /// Stores items fetched from a source, after deciding how they concern the viewer.
    pub(super) async fn store_fetched(
        &self,
        runtime: &Arc<Runtime>,
        space: &Space,
        mut items: Vec<Item>,
    ) -> Result<(), StoreError> {
        let observed = Utc::now();
        let viewer = runtime.viewer();
        let space = space.clone();
        self.read(move |store| {
            for item in &mut items {
                let root = item.thread.clone().unwrap_or_else(|| item.key.id.clone());
                item.following = is_followed(store, &item.space, &root);
                classify(item, &space, &viewer);
            }
            store.put_items(&items, observed)?;
            Ok(())
        })
        .await
    }

    async fn is_exhausted(&self, key: &str) -> bool {
        self.read({
            let key = key.to_string();
            move |store| Ok(store.get(&key)?.is_some())
        })
        .await
        .unwrap_or(false)
    }

    async fn mark_exhausted(&self, key: &str) {
        let stored = self
            .read({
                let key = key.to_string();
                move |store| store.set(&key, "1")
            })
            .await;
        if let Err(error) = stored {
            slackline_logging::error(
                "store",
                format!("cannot record the end of a conversation: {error}"),
            );
        }
    }

    /// Top-level items of a conversation, oldest first.
    pub async fn history(
        &self,
        runtime: &Arc<Runtime>,
        space: &Key,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, RpcError> {
        let space = self.ensure_space(runtime, space).await?;
        let end_of_history = format!("history/{}", space.key.short());
        for _ in 0..FETCH_ATTEMPTS {
            let stored = self
                .read({
                    let key = space.key.clone();
                    let before = before.map(str::to_string);
                    move |store| store.history(&key, before.as_deref(), limit as usize)
                })
                .await
                .map_err(store_rpc)?;
            if stored.len() >= limit as usize {
                let oldest = stored[0].key.id.clone();
                let oldest_stored = oldest.clone();
                let more_stored = self
                    .read({
                        let key = space.key.clone();
                        move |store| Ok(!store.history(&key, Some(&oldest_stored), 1)?.is_empty())
                    })
                    .await
                    .map_err(store_rpc)?;
                // A cursor is offered whenever an older page might exist.
                let next_cursor = if more_stored || !self.is_exhausted(&end_of_history).await {
                    Some(oldest)
                } else {
                    None
                };
                return Ok(ItemPage {
                    items: stored,
                    next_cursor,
                });
            }
            if self.is_exhausted(&end_of_history).await {
                return Ok(ItemPage {
                    items: stored,
                    next_cursor: None,
                });
            }
            let fetch_from = before
                .map(str::to_string)
                .or_else(|| stored.first().map(|item| item.key.id.clone()));
            let page = runtime
                .source
                .history(&space.key, fetch_from.as_deref(), limit)
                .await
                .map_err(source_rpc)?;
            self.store_fetched(runtime, &space, page.items)
                .await
                .map_err(store_rpc)?;
            if page.next_cursor.is_none() {
                self.mark_exhausted(&end_of_history).await;
            }
        }
        Err(RpcError::new(
            RpcError::UNAVAILABLE,
            "the conversation's history could not be loaded",
        ))
    }

    /// A thread's first item and its replies, oldest first.
    pub async fn thread(
        &self,
        runtime: &Arc<Runtime>,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<ItemPage, RpcError> {
        let space = self.ensure_space(runtime, space).await?;
        let end_of_thread = format!("thread/{}/{}", space.key.short(), root);
        for _ in 0..FETCH_ATTEMPTS {
            let stored = self
                .read({
                    let key = space.key.clone();
                    let root = root.to_string();
                    let before = before.map(str::to_string);
                    move |store| store.thread(&key, &root, before.as_deref(), limit as usize)
                })
                .await
                .map_err(store_rpc)?;
            let replies = stored.iter().filter(|item| item.key.id != root).count();
            let oldest_reply = stored
                .iter()
                .find(|item| item.key.id != root)
                .map(|item| item.key.id.clone());
            if replies >= limit as usize {
                // One more page is offered unless the source has run out of replies.
                let next_cursor = if self.is_exhausted(&end_of_thread).await {
                    None
                } else {
                    oldest_reply
                };
                return Ok(ItemPage {
                    items: stored,
                    next_cursor,
                });
            }
            if self.is_exhausted(&end_of_thread).await {
                return Ok(ItemPage {
                    items: stored,
                    next_cursor: None,
                });
            }
            let fetch_from = before.map(str::to_string).or(oldest_reply);
            let page = runtime
                .source
                .thread(&space.key, root, fetch_from.as_deref(), limit)
                .await
                .map_err(source_rpc)?;
            let had_more = page.next_cursor.is_some();
            self.store_fetched(runtime, &space, page.items)
                .await
                .map_err(store_rpc)?;
            if !had_more {
                self.mark_exhausted(&end_of_thread).await;
            }
        }
        Err(RpcError::new(
            RpcError::UNAVAILABLE,
            "the thread could not be loaded",
        ))
    }
}

/// Maps a source failure to the code a client acts on.
pub fn source_rpc(error: SourceError) -> RpcError {
    match error {
        SourceError::Transport => RpcError::new(RpcError::UNAVAILABLE, error.to_string()),
        SourceError::InvalidSession => RpcError::new(RpcError::NOT_SIGNED_IN, error.to_string()),
        SourceError::RateLimited(wait) => {
            let seconds = wait.as_secs();
            RpcError::new(RpcError::RATE_LIMITED, format!("{error} ({seconds}s)"))
        }
        other => RpcError::new(RpcError::SOURCE_ERROR, other.to_string()),
    }
}

/// Maps a store failure. The store is this daemon's own, so its failures are internal.
pub fn store_rpc(error: StoreError) -> RpcError {
    slackline_logging::error("store", &error);
    RpcError::internal("the local store could not complete the request")
}
