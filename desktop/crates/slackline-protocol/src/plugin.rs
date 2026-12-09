//! The protocol between the daemon and a plugin process.
//!
//! Each message is one JSON object on its own line. The daemon writes to the plugin's
//! stdin and reads its stdout; the plugin's stderr is folded into the daemon's log.
//!
//! A session looks like this:
//!
//! ```text
//! daemon → plugin   {"type":"initialize","protocol":1,"plugin":"gitlab"}
//! plugin → daemon   {"type":"initialized","protocol":1,"name":"GitLab","version":"0.1.0"}
//! daemon → plugin   {"type":"start","account":"gitlab:gitlab.com","settings":{},"cursor":null}
//! plugin → daemon   {"type":"spaces","spaces":[…]}
//! plugin → daemon   {"type":"items","items":[…]}
//! plugin → daemon   {"type":"secret_request","name":"token"}
//! daemon → plugin   {"type":"secret","name":"token","value":"…"}
//! plugin → daemon   {"type":"cursor","cursor":"…"}
//! plugin → daemon   {"type":"status","state":"idle"}
//! ```
//!
//! Upserts are idempotent: sending an item twice changes nothing the second time, and a
//! stale copy never replaces a newer one.

use serde::{Deserialize, Serialize};
use slackline_core::{AccountId, Activity, Capability, Item, Person, PluginState, Space};

use crate::client::RequestId;

/// Bump on a change older plugins cannot understand. A plugin on another version is
/// reported as an error and never started.
pub const PLUGIN_PROTOCOL: u32 = 1;

/// Settings as the plugin sees them: the manifest's `[settings]` table as JSON.
pub type Settings = serde_json::Map<String, serde_json::Value>;

/// A message from the daemon to a plugin. The daemon speaks first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonMessage {
    /// Always first. The plugin answers [`PluginMessage::Initialized`] or [`PluginMessage::Rejected`].
    Initialize {
        protocol: u32,
        /// The plugin's own source id, as named in its manifest.
        plugin: String,
    },
    /// Gives the plugin its account, settings and where to resume. Followed by a
    /// [`DaemonMessage::Sync`] on its own line whenever a sync should run.
    Start {
        account: AccountId,
        #[serde(default)]
        settings: Settings,
        cursor: Option<String>,
    },
    /// Pull changes now. The plugin answers with data, then [`PluginMessage::Cursor`]
    /// and [`PluginMessage::Done`].
    Sync,
    FetchSpace {
        request: RequestId,
        space: String,
        before: Option<String>,
    },
    FetchThread {
        request: RequestId,
        space: String,
        thread: String,
        before: Option<String>,
    },
    MarkRead {
        request: RequestId,
        space: String,
        item: String,
    },
    Send {
        request: RequestId,
        space: String,
        thread: Option<String>,
        text: String,
    },
    /// The answer to a `secret_request`. `None` when nothing is stored under the name.
    Secret { name: String, value: Option<String> },
    /// The daemon is stopping, or the plugin is being disabled. Exit afterwards.
    Shutdown,
}

/// A message from a plugin to the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginMessage {
    Initialized {
        protocol: u32,
        name: String,
        version: String,
        #[serde(default)]
        capabilities: Vec<Capability>,
    },
    /// The plugin cannot work with this daemon.
    Rejected {
        reason: String,
    },
    Spaces {
        spaces: Vec<Space>,
    },
    People {
        people: Vec<Person>,
    },
    Items {
        items: Vec<Item>,
    },
    Activity {
        activity: Vec<Activity>,
    },
    /// Removes items that no longer exist.
    Deleted {
        keys: Vec<slackline_core::Key>,
    },
    /// Where to resume after a restart. Sent after a successful sync.
    Cursor {
        cursor: String,
    },
    Status {
        state: PluginState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A diagnostic line for the daemon's log. Secrets are redacted there too.
    Log {
        level: PluginLevel,
        message: String,
    },
    /// Asks for one secret named in the manifest. The daemon answers with
    /// [`DaemonMessage::Secret`]; the value never appears in a message from the plugin.
    SecretRequest {
        name: String,
    },
    /// The request finished, if it was answering one; otherwise the sync finished.
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<RequestId>,
    },
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<RequestId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_in_ms: Option<u64>,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginLevel {
    #[default]
    Info,
    Warn,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let text = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("cannot read back {text}: {error}"));
        assert_eq!(&back, value);
        back
    }

    #[test]
    fn daemon_messages_have_the_documented_shape() {
        let init = DaemonMessage::Initialize {
            protocol: 1,
            plugin: "gitlab".into(),
        };
        assert_eq!(
            serde_json::to_string(&init).unwrap(),
            r#"{"type":"initialize","protocol":1,"plugin":"gitlab"}"#
        );
        round_trip(&init);

        let start = DaemonMessage::Start {
            account: AccountId::parse("gitlab:gitlab.com").unwrap(),
            settings: serde_json::Map::new(),
            cursor: None,
        };
        assert_eq!(
            serde_json::to_string(&start).unwrap(),
            r#"{"type":"start","account":"gitlab:gitlab.com","settings":{},"cursor":null}"#
        );
        round_trip(&start);

        round_trip(&DaemonMessage::Sync);
        round_trip(&DaemonMessage::Shutdown);
        round_trip(&DaemonMessage::FetchSpace {
            request: RequestId::Number(1),
            space: "team/api".into(),
            before: None,
        });
        round_trip(&DaemonMessage::FetchThread {
            request: RequestId::Number(2),
            space: "team/api".into(),
            thread: "412".into(),
            before: Some("400".into()),
        });
        round_trip(&DaemonMessage::MarkRead {
            request: RequestId::Number(3),
            space: "team/api".into(),
            item: "412".into(),
        });
        round_trip(&DaemonMessage::Send {
            request: RequestId::Number(4),
            space: "team/api".into(),
            thread: Some("412".into()),
            text: "Ship it".into(),
        });
        round_trip(&DaemonMessage::Secret {
            name: "token".into(),
            value: Some("value".into()),
        });
        round_trip(&DaemonMessage::Secret {
            name: "token".into(),
            value: None,
        });
    }

    #[test]
    fn plugin_messages_round_trip() {
        round_trip(&PluginMessage::Initialized {
            protocol: 1,
            name: "GitLab".into(),
            version: "0.1.0".into(),
            capabilities: vec![Capability::Read],
        });
        round_trip(&PluginMessage::Rejected {
            reason: "unsupported protocol".into(),
        });
        round_trip(&PluginMessage::Spaces { spaces: Vec::new() });
        round_trip(&PluginMessage::People { people: Vec::new() });
        round_trip(&PluginMessage::Items { items: Vec::new() });
        round_trip(&PluginMessage::Activity {
            activity: Vec::new(),
        });
        round_trip(&PluginMessage::Deleted { keys: Vec::new() });
        round_trip(&PluginMessage::Cursor {
            cursor: "page-2".into(),
        });
        round_trip(&PluginMessage::Status {
            state: PluginState::Syncing,
            detail: None,
        });
        round_trip(&PluginMessage::Log {
            level: PluginLevel::Warn,
            message: "glab is slow today".into(),
        });
        round_trip(&PluginMessage::SecretRequest {
            name: "token".into(),
        });
        round_trip(&PluginMessage::Done { request: None });
        round_trip(&PluginMessage::Done {
            request: Some(RequestId::Number(9)),
        });
        round_trip(&PluginMessage::Failed {
            request: None,
            retry_in_ms: Some(30_000),
            message: "glab is not installed".into(),
        });
    }

    #[test]
    fn optional_fields_may_be_absent_from_older_plugins() {
        let status: PluginMessage =
            serde_json::from_str(r#"{"type":"status","state":"idle"}"#).unwrap();
        assert_eq!(
            status,
            PluginMessage::Status {
                state: PluginState::Idle,
                detail: None
            }
        );
        let initialized: PluginMessage =
            serde_json::from_str(r#"{"type":"initialized","protocol":1,"name":"x","version":"y"}"#)
                .unwrap();
        assert!(matches!(
            initialized,
            PluginMessage::Initialized {
                capabilities,
                ..
            } if capabilities.is_empty()
        ));
        let done: PluginMessage = serde_json::from_str(r#"{"type":"done"}"#).unwrap();
        assert_eq!(done, PluginMessage::Done { request: None });
    }

    #[test]
    fn a_secret_value_never_appears_in_a_plugin_message_type() {
        // `Secret` is the only variant holding a value, and it travels daemon → plugin.
        let json = serde_json::to_value(DaemonMessage::Secret {
            name: "token".into(),
            value: Some("glpat-secret".into()),
        })
        .unwrap();
        assert_eq!(json["value"], "glpat-secret");
        let texts = [
            serde_json::to_string(&PluginMessage::SecretRequest {
                name: "token".into(),
            })
            .unwrap(),
            serde_json::to_string(&PluginMessage::Status {
                state: PluginState::Error,
                detail: Some("no token".into()),
            })
            .unwrap(),
        ];
        assert!(texts.iter().all(|text| !text.contains("glpat-secret")));
    }
}
