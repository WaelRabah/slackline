//! Everything that can change the window's state.

use slackline_core::{AccountId, Item, Key};
use slackline_core::{ItemPage, Space};
use slackline_protocol::{Event, Fetched, FindResults};
use slackline_store::Position;

use crate::{
    backend::Backend,
    state::{Filter, Focus},
    theme::{Accent, Appearance},
};

#[derive(Debug, Clone)]
pub enum Message {
    /// The window and key commands.
    Key(iced::keyboard::Event),
    Focus(Focus),
    CloseOverlay,
    Tick,
    ScreenshotSaved(Result<(), String>),

    /// Connecting to the engine.
    Connected(Box<Backend>),
    ConnectionFailed(String),
    Connect,
    SessionLoaded(Box<Result<Session, String>>),
    SpacesLoaded(Result<Vec<Space>, String>),
    PeopleLoaded(Vec<slackline_core::Person>),
    Event(Box<Event>),
    /// Something went wrong that only deserves a status line.
    Notice(String),

    /// The conversation list.
    Filter(Filter),
    ToggleSection(String),
    Open(Key),
    MoveSelection(i32),
    StepMessage(i32),

    /// Reading.
    HistoryLoaded(Position, Box<Result<ItemPage, String>>),
    OlderLoaded(Position, Box<Result<ItemPage, String>>),
    MarkResult(Result<(), String>),
    DirectOpened(Box<Result<Space, String>>),
    DraftStored(Result<(), String>),
    LoadOlder(Position),
    OpenThread(String),
    CloseThread,
    OpenLink(String),

    /// Writing.
    DraftEdited(String),
    DraftLoaded(Position, String),
    Send,
    Sent(Position, Box<Result<Item, String>>),

    /// Reacting and images.
    ReactionsOpen(Key),
    ReactionsQuery(String),
    React(Key, String, bool),
    Reacted(Key, Box<Result<Option<Item>, String>>),
    ImageFetched(String, Box<Result<Fetched, String>>),
    ImageView(Key),
    ImageViewMove(i32),

    /// The command palette.
    PaletteOpen,
    PaletteQuery(String),
    PaletteResults(Box<Result<FindResults, String>>),
    PaletteMove(i32),
    PaletteChoose(usize),

    /// Speech to text: start or finish a recording, and its text.
    Dictate,
    Dictated(Box<Result<String, String>>),
    /// The Latest feed.
    LatestOpen(usize),
    LatestDismiss(usize),
    LatestClear,
    /// Summaries and the assistant.
    Destination(crate::state::Destination),
    SummaryLoaded(Position, Option<slackline_core::Summary>),
    Summarize(Position),
    Summarized(Position, Box<Result<slackline_core::Summary, String>>),
    ToggleSummary,
    CatchUpLoaded(Option<slackline_core::Summary>),
    CatchUpRun,
    CatchUpDone(Box<Result<slackline_core::Summary, String>>),
    UnreadsLoaded(Box<Result<slackline_protocol::ChannelSummaries, String>>),
    AssistantTyped(String),
    AssistantAsk,
    AssistantAnswered(Box<Result<slackline_protocol::AssistantReply, String>>),
    /// Settings.
    SettingsOpen,
    SettingsAccent(Accent),
    SettingsAppearance(Appearance),
    SettingsSounds(bool),
    SettingsNotifications(bool),
    SettingsField(SettingsField, String),
    SettingsToggleAi(bool),
    SettingsSaved,
}

/// Which Settings text field changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsField {
    BaseUrl,
    ApiKey,
    ChatModel,
    TranscriptionModel,
}

/// What the window learned about the signed-in account.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub account: AccountId,
    pub me: Option<Key>,
    pub workspace: String,
    pub demo: bool,
    pub state: slackline_core::AccountState,
}
