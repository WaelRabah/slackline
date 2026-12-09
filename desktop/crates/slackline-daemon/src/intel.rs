//! Reading conversations for a model: who is who, and what a conversation holds.
//!
//! The provider comes from the shared `config.toml` and is read each time, so a
//! change in Settings applies at once. Nothing is sent anywhere while AI is off.

use std::collections::HashMap;

use chrono::{Duration, Utc};
use slackline_ai::transcript::Budget;
use slackline_ai::{Provider, Transcript};
use slackline_config::Config;
use slackline_core::{AccountId, Item, Key, Space};

use crate::engine::{Engine, Runtime};

/// How far back a conversation summary reads.
pub const SUMMARY_DAYS: i64 = 14;

/// At most this many threads a conversation summary reads.
pub const SUMMARY_THREADS: usize = 40;

/// History pages are read at most this many times for one summary.
pub const HISTORY_PAGES: usize = 12;

/// At most this many unread conversations feed the catch-up.
pub const CATCH_UP_CONVERSATIONS: usize = 20;

/// What the user is told when AI is switched off.
pub const NOT_CONFIGURED: &str =
    "AI is switched off. Turn it on in Settings to use summaries and the assistant.";

/// A name lookup for transcript lines.
pub type Names = HashMap<String, String>;

/// The key under which a person is named.
pub fn person_key(key: &Key) -> String {
    format!("{}/{}", key.account, key.id)
}

/// The name to print for an author.
pub fn name_of(names: &Names, key: &Key) -> String {
    names
        .get(&person_key(key))
        .cloned()
        .unwrap_or_else(|| key.id.clone())
}

impl Engine {
    /// Where the shared settings file is, when there is one.
    pub fn with_config_path(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.config_path = path;
        self
    }

    /// The provider as the settings describe it: `None` while AI is switched off.
    pub fn provider(&self) -> Result<Option<Provider>, String> {
        let Some(path) = &self.config_path else {
            return Ok(None);
        };
        let config = Config::load(path).map_err(|error| error.to_string())?;
        Provider::from_settings(&config.ai).map_err(|error| error.to_string())
    }

    /// Everyone's name in an account.
    pub(crate) async fn names(&self, account: &AccountId) -> Names {
        let found = self
            .read({
                let account = account.clone();
                move |store| store.people(&account)
            })
            .await;
        found
            .unwrap_or_default()
            .into_iter()
            .map(|person| (person_key(&person.key), person.display_name))
            .collect()
    }

    /// A conversation's messages and threads since a date, from the source.
    ///
    /// Reading is bounded by pages, threads and text. A conversation too long for
    /// its budget is summarized from its newest messages, and the result says so.
    pub(crate) async fn collect_conversation(
        &self,
        runtime: &Runtime,
        space: &Space,
        since_days: i64,
    ) -> Transcript {
        let since = Utc::now() - Duration::days(since_days);
        let mut items: Vec<Item> = Vec::new();
        let mut before: Option<String> = None;
        for _ in 0..HISTORY_PAGES {
            let page = match runtime
                .source
                .history(&space.key, before.as_deref(), 200)
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    slackline_logging::warn(
                        "ai",
                        format!("cannot read history for a summary: {error}"),
                    );
                    break;
                }
            };
            let fresh = page
                .items
                .iter()
                .any(|item| !items.iter().any(|known| known.key == item.key));
            let oldest = page.items.first().map(|item| item.created);
            items.extend(page.items);
            let Some(next) = page.next_cursor else {
                break;
            };
            // Enough once a whole page lies before the window, or repeats.
            if !fresh || oldest.is_some_and(|oldest| oldest < since) {
                break;
            }
            before = Some(next);
        }
        let roots: Vec<String> = items
            .iter()
            .filter(|item| item.reply_count > 0 && item.created >= since)
            .map(|item| item.key.id.clone())
            .take(SUMMARY_THREADS)
            .collect();
        for root in roots {
            let mut before: Option<String> = None;
            for _ in 0..3 {
                match runtime
                    .source
                    .thread(&space.key, &root, before.as_deref(), 200)
                    .await
                {
                    Ok(page) => {
                        items.extend(page.items);
                        match page.next_cursor {
                            Some(next) => before = Some(next),
                            None => break,
                        }
                    }
                    Err(error) => {
                        slackline_logging::warn(
                            "ai",
                            format!("cannot read a thread for a summary: {error}"),
                        );
                        break;
                    }
                }
            }
        }
        items.sort_by_key(|item| item.created);
        items.dedup_by(|a, b| a.key == b.key);
        let names = self.names(runtime.account()).await;
        let viewer = runtime.me().clone();
        Transcript::build(
            space.title.clone(),
            items
                .iter()
                .filter(|item| item.created >= since && item.author.as_ref() != Some(&viewer))
                .cloned(),
            &|key| name_of(&names, key),
            Budget::CONVERSATION,
        )
    }

    /// The unread messages of the conversations that have any, each with its key.
    pub(crate) async fn collect_unreads(&self, runtime: &Runtime) -> Vec<(Key, Transcript)> {
        let spaces: Vec<Space> = self
            .read(|store| {
                store.spaces(&slackline_store::SpaceFilter {
                    include_muted: true,
                    ..slackline_store::SpaceFilter::default()
                })
            })
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|space| space.unread.is_unread() && space.key.account == *runtime.account())
            .collect();
        let names = self.names(runtime.account()).await;
        let viewer = runtime.me().clone();
        let mut transcripts = Vec::new();
        let mut left = Budget::CATCH_UP.0;
        for space in spaces.into_iter().take(CATCH_UP_CONVERSATIONS) {
            let since = space
                .last_read
                .unwrap_or_else(|| Utc::now() - Duration::days(SUMMARY_DAYS));
            let mut items = Vec::new();
            let mut before: Option<String> = None;
            for _ in 0..4 {
                let Ok(page) = runtime
                    .source
                    .history(&space.key, before.as_deref(), 200)
                    .await
                else {
                    break;
                };
                let oldest = page.items.first().map(|item| item.created);
                items.extend(page.items);
                let Some(next) = page.next_cursor else {
                    break;
                };
                // Enough once a page lies at or before the read marker.
                if oldest.is_some_and(|oldest| oldest <= since) {
                    break;
                }
                before = Some(next);
            }
            items.retain(|item| item.created > since && item.author.as_ref() != Some(&viewer));
            let key = space.key.clone();
            let per = Budget(left.min(Budget::CHANNEL.0));
            let transcript = Transcript::build(
                space.title.clone(),
                items.iter().cloned(),
                &|key| name_of(&names, key),
                per,
            );
            left = left.saturating_sub(transcript.bytes);
            if !transcript.is_empty() {
                transcripts.push((key, transcript));
            }
        }
        transcripts
    }
}
