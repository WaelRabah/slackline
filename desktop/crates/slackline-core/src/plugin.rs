//! Plugin-related types shared by the daemon, its clients and its plugins.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::SourceId;

/// What a plugin can do beyond providing items.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// It can report changes as [`Activity`](crate::model::Activity).
    #[default]
    Activity,
    /// The daemon can report items as read through it.
    Read,
    /// The user can reply through it.
    Send,
}

impl Capability {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Read => "mark as read",
            Self::Send => "send",
        }
    }
}

/// Where a plugin process is, as shown in Settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    /// Enabled by the user but not yet started, for example after a crash.
    #[default]
    Disabled,
    Starting,
    Idle,
    Syncing,
    Stopped,
    /// The plugin cannot run; `detail` says why.
    Error,
}

/// What the daemon knows about a plugin right now. Contains no secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatus {
    pub id: SourceId,
    pub state: PluginState,
    /// A short, redacted explanation for an error or a stop.
    pub detail: Option<String>,
    pub version: Option<String>,
    pub last_sync: Option<DateTime<Utc>>,
}

/// Prints compactly for logs: ids and state only, never settings.
impl std::fmt::Display for PluginStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is {:?}", self.id, self.state)?;
        if let Some(detail) = &self.detail {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}
