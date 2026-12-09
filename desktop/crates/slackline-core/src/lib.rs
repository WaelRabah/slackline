//! The unified work model.
//!
//! Every source (Slack, GitLab, Monday.com, future plugins) maps its data onto these
//! types, so one view can mix them. Nothing here talks to a network or a disk.

#![forbid(unsafe_code)]

pub mod ids;
pub mod model;
pub mod plugin;
pub mod relevance;
pub mod sniff;
pub mod text;

pub use ids::{AccountId, Key, SourceId};
pub use model::*;
pub use plugin::{Capability, PluginState, PluginStatus};
pub use relevance::{RelevanceReason, Viewer, classify, decide};
pub use sniff::sniff_image;
pub use text::{Block, Mention, RichText, Span, Style, safe_link, truncate};

/// Errors from malformed identifiers or values.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("invalid source id: {0:?}")]
    InvalidSourceId(String),
    #[error("invalid account id: {0:?}")]
    InvalidAccountId(String),
}
