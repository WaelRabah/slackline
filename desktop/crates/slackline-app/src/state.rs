//! The window's state: what it shows, what is selected, and what it is still loading.
//!
//! The state holds no widgets. Everything here can be exercised without a window.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use slackline_core::{AccountId, AccountState, Item, Key, Person, Space, SpaceKind, Summary};
use slackline_protocol::FindResults;
use slackline_store::Position;

use crate::backend::Backend;
use crate::rich::Fonts;
use crate::theme::{Accent, Appearance, Palette};

/// Which pane takes the navigation keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    List,
    Messages,
    /// The composer has the keyboard, so letters are typed and not commands.
    Composer,
}

/// Which conversations the list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Only conversations with something unread.
    Unread,
}

/// One entry of the Latest feed: a message that alerted, or a summary that finished.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LatestEntry {
    /// Unique per entry, so the same message is not listed twice.
    pub key: String,
    pub at: chrono::DateTime<chrono::Utc>,
    /// `Message` or `Summary`.
    pub kind: String,
    /// What brought the entry in, for example `Incoming message`.
    pub source: String,
    /// Whether a sound played for it.
    pub sound: bool,
    pub label: String,
    pub text: String,
    pub target: LatestTarget,
}

/// What opening an entry of the Latest feed shows.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LatestTarget {
    Message {
        space: Key,
        id: String,
        /// The thread the message is a reply to.
        thread: Option<String>,
    },
    Summary(Position),
    CatchUp,
}

/// Where a speech-to-text recording stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dictation {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

/// What the message pane shows besides a conversation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Destination {
    #[default]
    Inbox,
    CatchUp,
    Assistant,
    Latest,
}

/// The catch-up view: the day's summary and each unread conversation's block.
#[derive(Debug, Clone, Default)]
pub struct CatchUpView {
    pub summary: Option<Summary>,
    pub running: bool,
    pub error: Option<String>,
    /// One block per unread conversation, with its text parsed for drawing.
    pub channels: Vec<ChannelBlock>,
    /// The catch-up's text, parsed for drawing.
    pub items: Vec<iced::widget::markdown::Item>,
}

#[derive(Debug, Clone)]
pub struct ChannelBlock {
    pub space: Key,
    /// `To reply`, `To do`, `Decisions and updates` or `FYI`.
    pub bucket: String,
    pub items: Vec<iced::widget::markdown::Item>,
}

/// The assistant view.
#[derive(Debug, Clone, Default)]
pub struct AssistantView {
    pub question: String,
    pub answer: Option<slackline_protocol::AssistantReply>,
    /// The answer as widgets borrow it.
    pub items: Vec<iced::widget::markdown::Item>,
    pub error: Option<String>,
    pub thinking: bool,
}

/// What covers the window on top of the panes.
#[derive(Debug, Clone, PartialEq)]
pub enum Overlay {
    None,
    Palette {
        query: String,
        results: FindResults,
        active: usize,
    },
    Settings,
    Image {
        urls: Vec<String>,
        index: usize,
    },
    Reactions {
        item: Key,
        query: String,
    },
}

/// A scene arranged before a startup screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Palette,
    Settings,
    Reactions,
    Image,
    Thread,
    Unread,
    Summary,
    CatchUp,
    Assistant,
    Latest,
}

/// How the window was started.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The daemon's socket; `None` uses the default beside the log and store.
    pub socket: Option<std::path::PathBuf>,
    pub demo: bool,
    /// Capture the window to this file once it has loaded, then exit.
    pub screenshot: Option<std::path::PathBuf>,
    /// Arrange this scene before capturing the screenshot.
    pub stage: Option<Stage>,
    /// Open this conversation, by id or title, instead of the first one.
    pub open: Option<String>,
    pub accent: Accent,
    pub appearance: Appearance,
}

/// The Settings sheet: appearance, sounds, and the AI provider.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsForm {
    pub accent: Accent,
    pub appearance: Appearance,
    pub sounds: bool,
    pub notifications: bool,
    pub ai: slackline_config::AiSettings,
}

impl Default for SettingsForm {
    fn default() -> Self {
        Self {
            accent: Accent::Mint,
            appearance: Appearance::system(),
            sounds: true,
            notifications: true,
            ai: slackline_config::AiSettings {
                base_url: slackline_config::AiSettings::DEFAULT_BASE_URL.to_string(),
                ..slackline_config::AiSettings::default()
            },
        }
    }
}

impl SettingsForm {
    /// Saves what the sheet can change, keeping the session and unknown keys in the
    /// shared `config.toml`.
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        let theme = match self.accent {
            Accent::Mint => slackline_config::Theme::Mint,
            Accent::Ocean => slackline_config::Theme::Ocean,
            Accent::Amber => slackline_config::Theme::Amber,
        };
        let preferences = slackline_config::Preferences {
            ai: self.ai.clone(),
            theme,
            sounds: self.sounds,
            recent_days: slackline_config::DEFAULT_RECENT_DAYS,
        };
        preferences
            .validate()
            .and_then(|()| slackline_config::save_preferences(path, &preferences))
            .map_err(|error| error.to_string())
    }

    /// The sheet as the shared `config.toml` describes it. A missing file gives the
    /// defaults; an unreadable one does too, rather than stopping the window.
    pub fn load(path: &std::path::Path) -> Self {
        let Ok(config) = slackline_config::Config::load(path) else {
            return Self::default();
        };
        Self {
            accent: Accent::parse(config.theme().as_str()).unwrap_or_default(),
            appearance: Appearance::system(),
            sounds: config.sounds_default(),
            notifications: true,
            ai: config.ai.clone(),
        }
    }
}

/// One conversation or thread as the window holds it.
#[derive(Debug, Default, Clone)]
pub struct Conversation {
    pub items: Vec<Item>,
    /// An older page may still exist on the source.
    pub cursor: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub summary: Option<Summary>,
    /// The summary as widgets borrow it: parsed when the text arrives.
    pub summary_items: Vec<iced::widget::markdown::Item>,
    /// The opening lines of the summary, for the folded card.
    pub summary_opening: String,
    pub summarizing: bool,
    /// The newest item already reported as read.
    pub marked: Option<String>,
    /// Whether the stored summary was asked for.
    pub summary_loaded: bool,
}

impl Conversation {
    /// Adds or replaces an item, keeping the list ordered oldest first.
    pub fn upsert(&mut self, item: Item) {
        match self.items.iter().position(|found| found.key == item.key) {
            Some(at) => self.items[at] = item,
            None => {
                let at = self
                    .items
                    .partition_point(|found| found.created <= item.created);
                self.items.insert(at, item);
            }
        }
    }
}

/// A row of the conversation list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Header(String),
    Space(Space),
}

pub struct App {
    pub backend: Option<Backend>,
    pub options: Options,
    pub palette: Palette,
    pub fonts: Fonts,
    pub account: Option<AccountId>,
    /// The signed-in person.
    pub me: Option<Key>,
    pub workspace: String,
    pub connection: AccountState,
    pub spaces: Vec<Space>,
    /// By `account/id`.
    pub people: HashMap<String, Person>,
    pub filter: Filter,
    pub collapsed: HashSet<String>,
    pub selection: Option<Key>,
    /// The user chose this conversation; only then is it marked read.
    pub opened_deliberately: bool,
    pub conversations: HashMap<Position, Conversation>,
    /// The thread shown beside the conversation, by its first message.
    pub thread: Option<String>,
    /// Composer texts by position.
    pub drafts: HashMap<Position, String>,
    /// Text of messages being sent, put back if the send fails.
    pub sent_draft: HashMap<Position, String>,
    pub focus: Focus,
    pub selected_message: Option<usize>,
    pub images: HashMap<String, iced::widget::image::Handle>,
    /// Previews asked for and not yet received.
    pub image_pending: HashSet<String>,
    pub overlay: Overlay,
    pub notice: Option<(String, Instant)>,
    pub error: Option<String>,
    /// Whether the open view follows its newest item.
    pub follow_bottom: bool,
    pub sounds: bool,
    pub notifications: bool,
    pub typing: HashMap<Key, Vec<(Key, Instant)>>,
    pub draft_dirty: Option<Instant>,
    pub load_failed: Option<String>,
    pub settings: SettingsForm,
    pub destination: Destination,
    pub catch_up: CatchUpView,
    pub assistant: AssistantView,
    /// Whether a conversation's summary card shows its whole text.
    pub summary_expanded: bool,
    /// The messages that alerted and the summaries that finished, newest first.
    pub latest: Vec<LatestEntry>,
    /// Entries that arrived while the feed was not on screen.
    pub latest_unseen: usize,
    /// Where the feed is kept between runs; `None` keeps it in memory only.
    pub latest_path: Option<std::path::PathBuf>,
    /// The message an entry of the feed opened, highlighted where it is drawn.
    pub attend: Option<String>,
    /// The microphone capture for speech to text.
    pub dictation: Dictation,
    pub dictation_started: Option<Instant>,
    /// The draft a recording is made for.
    pub dictation_target: Option<Position>,
    pub recorder: Option<crate::dictation::Recorder>,
    /// The startup screenshot was taken.
    pub shot_taken: bool,
}

impl App {
    pub fn new(options: Options, settings: SettingsForm) -> Self {
        Self {
            palette: Palette::new(options.appearance, options.accent),
            options,
            backend: None,
            fonts: Fonts::system(),
            account: None,
            me: None,
            workspace: String::new(),
            connection: AccountState::Connecting,
            spaces: Vec::new(),
            people: HashMap::new(),
            filter: Filter::All,
            collapsed: HashSet::new(),
            selection: None,
            opened_deliberately: false,
            conversations: HashMap::new(),
            thread: None,
            drafts: HashMap::new(),
            sent_draft: HashMap::new(),
            focus: Focus::List,
            selected_message: None,
            images: HashMap::new(),
            image_pending: HashSet::new(),
            overlay: Overlay::None,
            notice: None,
            error: None,
            follow_bottom: true,
            sounds: settings.sounds,
            notifications: settings.notifications,
            typing: HashMap::new(),
            draft_dirty: None,
            load_failed: None,
            settings,
            destination: Destination::Inbox,
            catch_up: CatchUpView::default(),
            assistant: AssistantView::default(),
            summary_expanded: false,
            latest: Vec::new(),
            latest_unseen: 0,
            latest_path: None,
            attend: None,
            dictation: Dictation::Idle,
            dictation_started: None,
            dictation_target: None,
            recorder: None,
            shot_taken: false,
        }
    }

    pub fn accent(&self) -> Accent {
        self.options.accent
    }

    pub fn appearance(&self) -> Appearance {
        self.options.appearance
    }

    /// Rebuilds the palette after a settings change.
    pub fn restyle(&mut self, accent: Accent, appearance: Appearance) {
        self.options.accent = accent;
        self.options.appearance = appearance;
        self.palette = Palette::new(appearance, accent);
    }

    pub fn space(&self, key: &Key) -> Option<&Space> {
        self.spaces.iter().find(|space| space.key == *key)
    }

    /// A person's name, falling back to a short id.
    pub fn person_name(&self, key: &Key) -> String {
        self.people
            .get(&format!("{}/{}", key.account, key.id))
            .map(|person| person.display_name.clone())
            .unwrap_or_else(|| key.id.chars().take(10).collect())
    }

    /// Whether `key` is the signed-in person.
    pub fn is_me(&self, key: &Key) -> bool {
        self.me.as_ref() == Some(key)
    }

    /// The conversation or thread the keys act on.
    pub fn view(&self) -> Option<&Conversation> {
        let space = self.selection.as_ref()?;
        let position = match &self.thread {
            Some(root) => Position {
                space: space.clone(),
                thread: Some(root.clone()),
            },
            None => Position::conversation(space.clone()),
        };
        self.conversations.get(&position)
    }

    /// Moves the highlighted message by `steps`, staying inside the loaded items.
    pub fn step_message(&mut self, steps: i32) {
        let Some(view) = self
            .position()
            .and_then(|position| self.conversations.get(&position))
        else {
            return;
        };
        let len = view.items.len();
        if len == 0 {
            self.selected_message = None;
            return;
        }
        let current = self.selected_message.unwrap_or(len - 1);
        self.selected_message = Some((current as i32 + steps).clamp(0, len as i32 - 1) as usize);
    }

    /// The rows the list would show for a given set of conversations.
    pub fn rows_from(&self, spaces: &[Space]) -> Vec<Row> {
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<Space>> = HashMap::new();
        for space in spaces.iter().filter(|space| match self.filter {
            Filter::All => true,
            Filter::Unread => space.unread.is_unread(),
        }) {
            let section = space
                .section
                .clone()
                .unwrap_or_else(|| default_section(space.kind).to_string());
            if !order.contains(&section) {
                order.push(section.clone());
            }
            groups.entry(section).or_default().push(space.clone());
        }
        let mut rows = Vec::new();
        for section in order {
            rows.push(Row::Header(section.clone()));
            if self.collapsed.contains(&section) {
                continue;
            }
            rows.extend(
                groups
                    .remove(&section)
                    .into_iter()
                    .flatten()
                    .map(Row::Space),
            );
        }
        rows
    }

    /// How many conversations are unread.
    pub fn unread_count(&self) -> usize {
        self.spaces
            .iter()
            .filter(|space| space.unread.is_unread())
            .count()
    }

    /// The rows of the conversation list: section names and conversations.
    pub fn rows(&self) -> Vec<Row> {
        self.rows_from(&self.spaces)
    }

    /// Moves the selection through the list by `steps` conversations.
    pub fn step_selection(&mut self, steps: i32) {
        let spaces: Vec<Key> = self
            .rows()
            .into_iter()
            .filter_map(|row| match row {
                Row::Space(space) => Some(space.key),
                Row::Header(_) => None,
            })
            .collect();
        if spaces.is_empty() {
            return;
        }
        let current = self
            .selection
            .as_ref()
            .and_then(|selected| spaces.iter().position(|key| key == selected));
        let last = spaces.len() as i32 - 1;
        self.selection = Some(
            spaces[match current {
                Some(at) => (at as i32 + steps).clamp(0, last),
                None => match steps {
                    0 => 0,
                    _ if steps > 0 => steps - 1,
                    _ => 0,
                },
            } as usize]
                .clone(),
        );
    }

    /// The position of the open conversation.
    pub fn position(&self) -> Option<Position> {
        self.selection
            .as_ref()
            .map(|space| Position::conversation(space.clone()))
    }

    /// The position of the open view: the thread, or the conversation.
    pub fn view_position(&self) -> Option<Position> {
        let space = self.selection.as_ref()?;
        Some(match &self.thread {
            Some(root) => Position {
                space: space.clone(),
                thread: Some(root.clone()),
            },
            None => Position::conversation(space.clone()),
        })
    }

    /// Where the composer writes: the open thread, or the conversation.
    pub fn composer_position(&self) -> Option<Position> {
        self.view_position()
    }

    /// Collapses or expands a section.
    pub fn toggle_section(&mut self, section: &str) {
        if !self.collapsed.insert(section.to_string()) {
            self.collapsed.remove(section);
        }
    }

    /// Shows a line in the status bar for a few seconds.
    pub fn say(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now()));
    }
}

/// The group a conversation is listed under when the source names none.
fn default_section(kind: SpaceKind) -> &'static str {
    match kind {
        SpaceKind::Channel => "Channels",
        SpaceKind::PrivateChannel => "Private channels",
        SpaceKind::DirectMessage => "Direct messages",
        SpaceKind::GroupDirectMessage => "Group messages",
        SpaceKind::Project => "Projects",
        SpaceKind::Board | SpaceKind::Other => "Other",
    }
}
