//! The requests that use a model, and the once-a-day catch-up.

use std::sync::Arc;

use chrono::{DateTime, Duration, Local, Timelike, Utc};
use futures_util::future::BoxFuture;
use slackline_ai::assistant::{Assistant, ConversationList, Tools};
use slackline_ai::{Provider, Transcript};
use slackline_core::{Item, Key, Space, Summary, SummaryKind};
use slackline_store::Position;

use crate::engine::{Engine, Runtime};
use crate::intel::{NOT_CONFIGURED, SUMMARY_DAYS, name_of};

/// The hour of the local day after which the catch-up is written.
pub const CATCH_UP_HOUR: u32 = 11;

/// How long the catch-up waits to retry after the provider fails.
const CATCH_UP_BACKOFF_MINUTES: i64 = 15;

/// Settings keys: the day last attempted, the newest summary, and when to retry.
const DAY_KEY: &str = "catchup.day";
const SUMMARY_KEY: &str = "catchup.summary";
const RETRY_KEY: &str = "catchup.retry";

/// Whether the model may be used, with the reason when it may not.
enum Using {
    Ready(Provider),
    Off(String),
}

impl Engine {
    async fn using_ai(&self) -> Using {
        match self.provider() {
            Ok(Some(provider)) => Using::Ready(provider),
            Ok(None) => Using::Off(NOT_CONFIGURED.to_string()),
            Err(error) => Using::Off(format!("The AI settings are not usable: {error}")),
        }
    }

    /// Asks for a summary of a conversation or thread and stores it.
    pub async fn summarize(
        &self,
        runtime: &Runtime,
        position: &Position,
    ) -> Result<Summary, String> {
        let provider = match self.using_ai().await {
            Using::Ready(provider) => provider,
            Using::Off(reason) => return Err(reason),
        };
        let space = self
            .read({
                let key = position.space.clone();
                move |store| store.space(&key)
            })
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "that conversation is not known".to_string())?;
        let (transcript, kind) = match &position.thread {
            Some(root) => (
                self.collect_thread(runtime, &space, root).await,
                SummaryKind::Thread,
            ),
            None => (
                self.collect_conversation(runtime, &space, SUMMARY_DAYS)
                    .await,
                SummaryKind::Conversation,
            ),
        };
        if transcript.is_empty() {
            return Err(format!(
                "There are no messages from others in the last {SUMMARY_DAYS} days to summarize."
            ));
        }
        let summary = slackline_ai::summaries::conversation(&provider, &transcript)
            .await
            .map_err(|error| error.to_string())?;
        let summary = Summary { kind, ..summary };
        self.read({
            let position = position.clone();
            let summary = summary.clone();
            move |store| store.save_summary(&position, &summary)
        })
        .await
        .map_err(|error| error.to_string())?;
        Ok(summary)
    }

    /// A thread's first message and replies.
    pub(crate) async fn collect_thread(
        &self,
        runtime: &Runtime,
        space: &Space,
        root: &str,
    ) -> Transcript {
        let mut items: Vec<Item> = Vec::new();
        let mut before: Option<String> = None;
        for _ in 0..3 {
            match runtime
                .source
                .thread(&space.key, root, before.as_deref(), 200)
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
        let names = self.names(runtime.account()).await;
        Transcript::build(
            format!("the thread in {}", space.title),
            items.iter().cloned(),
            &|key| name_of(&names, key),
            slackline_ai::Budget::CONVERSATION,
        )
    }

    /// The summary already stored for a view.
    pub async fn stored_summary(&self, position: &Position) -> Option<Summary> {
        let kind = if position.thread.is_some() {
            SummaryKind::Thread
        } else {
            SummaryKind::Conversation
        };
        self.read({
            let position = position.clone();
            move |store| store.summary(&position, kind)
        })
        .await
        .ok()
        .flatten()
    }

    /// The newest catch-up that has been written.
    pub async fn stored_catch_up(&self) -> Option<Summary> {
        let found = self
            .read(|store| store.get(SUMMARY_KEY))
            .await
            .ok()
            .flatten()?;
        serde_json::from_str(&found).ok()
    }

    /// Asks for a catch-up across the unread conversations of every account.
    async fn write_catch_up(&self, provider: &Provider) -> Result<Summary, String> {
        let runtimes = self.runtimes().await;
        let mut transcripts: Vec<Transcript> = Vec::new();
        for runtime in &runtimes {
            transcripts.extend(
                self.collect_unreads(runtime)
                    .await
                    .into_iter()
                    .map(|(_, transcript)| transcript),
            );
        }
        if transcripts.is_empty() {
            return Err("There are no unread messages to catch up on.".to_string());
        }
        slackline_ai::summaries::catch_up(provider, &transcripts, Local::now())
            .await
            .map_err(|error| error.to_string())
    }

    /// Writes and stores a catch-up now, then tells every client.
    pub async fn run_catch_up(&self) -> Result<Summary, String> {
        let provider = match self.using_ai().await {
            Using::Ready(provider) => provider,
            Using::Off(reason) => return Err(reason),
        };
        let summary = self.write_catch_up(&provider).await?;
        self.read({
            let summary = summary.clone();
            move |store| {
                store.set(
                    SUMMARY_KEY,
                    &serde_json::to_string(&summary).unwrap_or_default(),
                )
            }
        })
        .await
        .map_err(|error| error.to_string())?;
        self.push(slackline_protocol::Event::CatchUpReady {
            summary: Some(summary.clone()),
        });
        Ok(summary)
    }

    /// Writes the day's catch-up once, after [`CATCH_UP_HOUR`]; a failure waits before
    /// trying again.
    pub async fn catch_up_if_due(&self) {
        let now = Local::now();
        self.catch_up_if_due_at(now).await;
    }

    /// [`Engine::catch_up_if_due`] at a given time, for anything that schedules it.
    pub async fn catch_up_if_due_at(&self, now: DateTime<Local>) {
        if now.hour() < CATCH_UP_HOUR {
            return;
        }
        let today = now.date_naive().to_string();
        let last_day = self.read(|store| store.get(DAY_KEY)).await.ok().flatten();
        if last_day.as_deref() == Some(today.as_str()) {
            return;
        }
        if let Some(retry) = self.read(|store| store.get(RETRY_KEY)).await.ok().flatten()
            && retry
                .parse::<DateTime<Utc>>()
                .is_ok_and(|retry| retry > Utc::now())
        {
            return;
        }
        // The attempt counts for today even when it fails, so a broken provider is
        // not asked again and again.
        let marked = self
            .read({
                let today = today.clone();
                move |store| store.set(DAY_KEY, &today)
            })
            .await;
        if marked.is_err() {
            return;
        }
        if let Err(error) = self.run_catch_up().await {
            slackline_logging::warn("ai", format!("the daily catch-up failed: {error}"));
            let retry = (Utc::now() + Duration::minutes(CATCH_UP_BACKOFF_MINUTES)).to_rfc3339();
            let _ = self.read(move |store| store.set(RETRY_KEY, &retry)).await;
        }
    }

    /// Asks the model to sort every conversation with unread messages by what it asks
    /// of the reader.
    pub async fn unread_summaries(&self) -> Result<slackline_protocol::ChannelSummaries, String> {
        let provider = match self.using_ai().await {
            Using::Ready(provider) => provider,
            Using::Off(reason) => return Err(reason),
        };
        let mut pairs = Vec::new();
        for runtime in self.runtimes().await {
            pairs.extend(self.collect_unreads(&runtime).await);
        }
        if pairs.is_empty() {
            return Ok(slackline_protocol::ChannelSummaries {
                channels: Vec::new(),
            });
        }
        let transcripts: Vec<Transcript> = pairs
            .iter()
            .map(|(_, transcript)| transcript.clone())
            .collect();
        let keys: std::collections::HashMap<String, Key> = pairs
            .into_iter()
            .map(|(key, transcript)| (transcript.title, key))
            .collect();
        let blocks = slackline_ai::summaries::unreads(&provider, &transcripts)
            .await
            .map_err(|error| error.to_string())?;
        let channels = blocks
            .into_iter()
            .filter_map(|block| {
                keys.get(&block.title)
                    .map(|key| slackline_protocol::ChannelSummary {
                        space: key.clone(),
                        bucket: block.bucket.label().to_string(),
                        body: block.body,
                    })
            })
            .collect();
        Ok(slackline_protocol::ChannelSummaries { channels })
    }
}

/// What the assistant may read: the conversations and their messages. It is all
/// reading; there is nothing here that writes to a source.
pub struct EngineTools {
    engine: Arc<Engine>,
    runtime: Arc<Runtime>,
    account: slackline_core::AccountId,
}

impl EngineTools {
    pub fn new(
        engine: Arc<Engine>,
        runtime: Arc<Runtime>,
        account: slackline_core::AccountId,
    ) -> Self {
        Self {
            engine,
            runtime,
            account,
        }
    }
}

impl Tools for EngineTools {
    fn conversations(&self) -> String {
        let mut list = ConversationList::new();
        // A short, synchronous read of the local store.
        let read = {
            let store = self
                .engine
                .store()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            store
                .spaces(&slackline_store::SpaceFilter {
                    account: Some(self.account.clone()),
                    include_muted: true,
                    ..slackline_store::SpaceFilter::default()
                })
                .map(|spaces| {
                    spaces
                        .into_iter()
                        .map(|space| (space.key.id, space.title, space.unread.lower_bound))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        for (id, title, unread) in read {
            list.push(&id, &title, unread);
        }
        list.finish()
    }

    fn messages<'a>(
        &'a self,
        conversation: &'a str,
        thread: Option<&'a str>,
        days: u32,
    ) -> BoxFuture<'a, Result<String, String>> {
        let engine = Arc::clone(&self.engine);
        let runtime = Arc::clone(&self.runtime);
        let account = self.account.clone();
        let conversation = conversation.to_string();
        let thread = thread.map(str::to_string);
        Box::pin(async move {
            let key = Key::new(account, &conversation);
            let space = engine
                .read({
                    let key = key.clone();
                    move |store| store.space(&key)
                })
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("no conversation has the id {conversation}"))?;
            let transcript = match thread {
                Some(root) => engine.collect_thread(&runtime, &space, &root).await,
                None => {
                    engine
                        .collect_conversation(&runtime, &space, i64::from(days))
                        .await
                }
            };
            if transcript.is_empty() {
                return Err("there are no messages in that conversation for those days".to_string());
            }
            Ok(transcript.render())
        })
    }
}

impl Engine {
    /// Answers a question with the assistant, which reads the first signed-in account.
    pub async fn ask(
        self: &Arc<Self>,
        question: &str,
    ) -> Result<slackline_protocol::AssistantReply, String> {
        let provider = match self.using_ai().await {
            Using::Ready(provider) => provider,
            Using::Off(reason) => return Err(reason),
        };
        let runtime = self
            .runtimes()
            .await
            .into_iter()
            .next()
            .ok_or_else(|| "no workspace is signed in".to_string())?;
        let account = runtime.account().clone();
        let tools = EngineTools::new(Arc::clone(self), runtime.clone(), account.clone());
        let reply = Assistant {
            provider: &provider,
            tools: &tools,
        }
        .ask(question)
        .await
        .map_err(|error| error.to_string())?;
        Ok(slackline_protocol::AssistantReply {
            body: reply.body,
            conversations: reply
                .conversations
                .iter()
                .map(|id| Key::new(account.clone(), id.clone()))
                .collect(),
            partial: reply.partial,
        })
    }
}
