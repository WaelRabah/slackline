//! Slack through a signed-in web session.
//!
//! The session is an `xoxc` token with the matching `d` cookie, as the terminal client
//! uses. No Slack app or OAuth installation is involved, and these session interfaces
//! are internal to Slack and may change.
//!
//! Safety rules, shared with the terminal client:
//!
//! - The token travels in the POST body and the cookie in one header, never in a URL.
//! - Redirects are refused, so credentials cannot be forwarded elsewhere.
//! - Responses are bounded, and `Retry-After` pauses every later request.
//! - Errors never carry a token, a cookie, a signed socket URL or a response body.

#![forbid(unsafe_code)]

mod client;
mod live;
pub mod mrkdwn;
mod timestamps;
pub mod translate;
pub mod wire;

pub use client::SlackClient;
pub use live::{LiveEvent, LiveKind, LiveStatus, run_live};
pub use mrkdwn::Names;
pub use timestamps::{now_ts, parse_ts};
pub use translate::{
    Workspace, author, display_name, is_content, item, person, space, thread_root,
};

/// The largest Slack response read.
pub const MAX_RESPONSE_BYTES: usize = 16 << 20;

/// The largest file downloaded for a preview.
pub const MAX_DOWNLOAD_BYTES: usize = 8 << 20;

/// Something went wrong talking to Slack. Every message is safe to show and to log.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SlackError {
    #[error("Slack request failed; check your connection (a message send may have reached Slack)")]
    Transport,
    #[error("Slack did not answer in time; a message send may have reached Slack")]
    Timeout,
    #[error("Slack {method} returned HTTP {status}")]
    Http { method: String, status: u16 },
    #[error("Slack response exceeded size limit")]
    TooLarge,
    #[error("Slack returned an invalid JSON response")]
    Decode,
    #[error("Slack {method}: {code}")]
    Api { method: String, code: String },
    #[error("Slack rate limited this request; retry in {retry_after:?}")]
    RateLimited { retry_after: std::time::Duration },
    #[error("Slack returned an unsupported live endpoint")]
    SocketUrl,
    #[error("Slack live connection failed")]
    Connect,
    #[error("Slack live handshake was not accepted")]
    Handshake,
    #[error("Slack live connection interrupted")]
    Interrupted,
    #[error("Slack requested a live reconnect")]
    Reconnect,
    #[error("message is empty")]
    EmptyMessage,
    #[error("files can only be fetched from Slack's own file hosts")]
    NotAFileHost,
}

impl SlackError {
    pub fn method(&self) -> &str {
        match self {
            Self::Http { method, .. } | Self::Api { method, .. } => method,
            _ => "",
        }
    }

    /// Whether the session is unusable until the user signs in again.
    pub fn is_invalid_session(&self) -> bool {
        matches!(
            self,
            Self::Api { code, .. }
                if matches!(
                    code.as_str(),
                    "invalid_auth" | "not_authed" | "token_revoked" | "token_expired" | "account_inactive"
                )
        )
    }

    /// Failures that leave nothing to do, such as marking a thread that no longer exists.
    pub fn is_benign(&self) -> bool {
        match self {
            Self::Api { method, code } => matches!(
                (method.as_str(), code.as_str()),
                ("subscriptions.thread.mark", "message_not_found")
                    | ("reactions.add", "already_reacted")
                    | ("reactions.remove", "no_reaction")
            ),
            _ => false,
        }
    }
}
