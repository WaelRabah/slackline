//! The daemon.
//!
//! - [`source`]: what any source of work items provides.
//! - [`SlackSource`]: Slack, through a signed-in web session.
//! - [`Engine`]: keeps the store current and answers clients.
//! - [`rpc`]: the socket clients connect to, and [`client::Client`] for using it.

#![forbid(unsafe_code)]

/// This build's version. The release pipeline sets `SLACKLINE_VERSION` when packaging;
/// a local build reports the workspace version.
pub const VERSION: &str = match option_env!("SLACKLINE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub mod client;
pub mod demo;
mod dispatch;
pub mod engine;
mod intel;
mod intel_tasks;
mod live;
mod pages;
pub mod rpc;
pub mod slack_source;
pub mod source;
pub mod store_sync;

pub use client::{Client, ClientError};
pub use demo::Demo;
pub use engine::{ACTIVITY_POLL, Engine, READ_DEBOUNCE};
pub use slack_source::SlackSource;
pub use source::{LiveEvent, Source, SourceError};
pub use store_sync::{SharedStore, share, with_store};
