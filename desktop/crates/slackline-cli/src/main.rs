//! `slackline-desktop`: runs the daemon and talks to it from the terminal.
//!
//! ```text
//! slackline-desktop auth login           sign in in a browser, or paste a web session
//! slackline-desktop daemon start         keep Slack current in the background
//! slackline-desktop ls                   list conversations
//! slackline-desktop read C0123456789     read one
//! slackline-desktop send C0123 hello     post a message
//! slackline-desktop watch                print events as they arrive
//! ```

#![forbid(unsafe_code)]

mod command;
mod format;

use clap::Parser;
#[cfg(target_os = "macos")]
use slackline_secrets::KeychainStore;
#[cfg(not(target_os = "macos"))]
use slackline_secrets::MemoryStore;
use slackline_secrets::{SecretStore, Session, SessionParts, resolve_session, session_entry_names};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use command::Command;

#[derive(Parser)]
#[command(
    name = "slackline-desktop",
    version = slackline_daemon::VERSION,
    about = "Slackline: one daemon for your Slack session, any number of clients"
)]
struct Cli {
    /// The daemon's socket. Defaults to ~/.slackline/slackline.sock
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime");
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("slackline-desktop: {}", failure.0);
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Failure> {
    match cli.command {
        Command::Daemon { action } => command::daemon(action, cli.socket.as_deref()).await,
        Command::Auth { action } => command::auth(action).await,
        other => command::with_client(cli.socket.as_deref(), other).await,
    }
}

/// Anything that stops a command. Shown without a stack trace.
#[derive(Debug)]
pub struct Failure(pub String);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Failure {
    pub fn new(message: impl std::fmt::Display) -> Self {
        Self(message.to_string())
    }
}

/// Every library error becomes one line of text for the user.
macro_rules! from_display {
    ($($kind:ty),* $(,)?) => {
        $(impl From<$kind> for Failure {
            fn from(error: $kind) -> Self {
                Self(error.to_string())
            }
        })*
    };
}

from_display!(
    std::io::Error,
    slackline_config::ConfigError,
    slackline_core::CoreError,
    slackline_daemon::ClientError,
    slackline_logging::LoggingError,
    slackline_secrets::SecretsError,
    slackline_secrets::StoreError,
    slackline_signin::SignInError,
    slackline_slack::SlackError,
    slackline_store::StoreError,
);

/// The files this user's Slackline keeps, shared with the terminal client.
pub fn paths() -> Result<slackline_config::Paths, Failure> {
    Ok(slackline_config::Paths::discover()?)
}

/// Where the daemon listens: the given path, or the one beside its log and store.
pub fn socket_path(socket: Option<&Path>) -> Result<PathBuf, Failure> {
    Ok(match socket {
        Some(path) => path.to_path_buf(),
        None => paths()?.socket_file(),
    })
}

/// Where this user's secrets are kept.
#[cfg(target_os = "macos")]
pub fn keychain() -> Box<dyn SecretStore> {
    Box::new(KeychainStore::slackline())
}

/// Not yet supported on this platform: only the environment and the shared file.
#[cfg(not(target_os = "macos"))]
pub fn keychain() -> Box<dyn SecretStore> {
    Box::new(MemoryStore::new())
}

/// The Slack session for this user: environment, then Keychain, then the shared
/// `config.toml`. `None` when none of them holds one.
pub fn session() -> Result<Option<Session>, Failure> {
    let (token, cookie) = session_entry_names();
    let store = keychain();
    let file = paths()
        .and_then(|paths| Ok(slackline_config::Config::load(&paths.config_file())?.session_parts()))
        .unwrap_or_default();
    let saved = |name: &str| {
        store
            .get(name)
            .ok()
            .flatten()
            .map(|secret| secret.expose().to_string())
    };
    Ok(resolve_session(SessionParts {
        env_token: std::env::var("SLACK_TOKEN").ok(),
        env_cookie: std::env::var("SLACK_COOKIE").ok(),
        keychain_token: saved(&token),
        keychain_cookie: saved(&cookie),
        file_token: file.file_token,
        file_cookie: file.file_cookie,
    })?)
}
