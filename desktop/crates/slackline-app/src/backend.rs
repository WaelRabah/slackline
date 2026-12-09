//! How the window reaches the engine: over the daemon's socket, or directly when it
//! runs the offline demo.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use slackline_daemon::{Client, Demo, Engine, share};
use slackline_protocol::{ClientCall, Event, RpcError};
use slackline_store::Store;
use tokio::sync::broadcast;

/// Why a call failed, in the terms the window can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// There is no connection to the engine right now.
    Disconnected,
    /// The engine refused or could not complete the call.
    Rejected(RpcError),
    /// No daemon is running and one could not be started.
    Start(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected => f.write_str("not connected to the daemon"),
            Self::Rejected(error) => f.write_str(&error.message),
            Self::Start(reason) => f.write_str(reason),
        }
    }
}

impl From<slackline_daemon::ClientError> for BackendError {
    fn from(error: slackline_daemon::ClientError) -> Self {
        match error {
            slackline_daemon::ClientError::Rpc(rejected) => Self::Rejected(rejected),
            other => {
                slackline_logging::warn("app", format!("lost the daemon connection: {other}"));
                Self::Disconnected
            }
        }
    }
}

#[derive(Clone)]
pub enum Backend {
    Socket(Client),
    Demo {
        engine: Arc<Engine>,
        /// The task that feeds the demo its incoming messages.
        _script: std::sync::Arc<tokio::task::JoinHandle<()>>,
    },
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Socket(_) => "Backend::Socket",
            Self::Demo { .. } => "Backend::Demo",
        })
    }
}

impl Backend {
    /// Connects to the daemon listening on `socket`, or starts the demo workspace.
    ///
    /// When no daemon is listening, the one shipped beside this window is started,
    /// and the connection is retried while it comes up.
    pub async fn connect(socket: Option<PathBuf>, demo: bool) -> Result<Self, BackendError> {
        if demo {
            let engine = Arc::new(Engine::new(share(Store::open_memory().map_err(
                |error| BackendError::Rejected(RpcError::internal(error.to_string())),
            )?)));
            let workspace = Demo::new();
            engine
                .add_source(workspace.clone())
                .await
                .map_err(|error| BackendError::Rejected(RpcError::internal(error.to_string())))?;
            let script = std::sync::Arc::new(workspace.play());
            return Ok(Self::Demo {
                engine,
                _script: script,
            });
        }
        let path = match socket {
            Some(path) => path,
            None => slackline_config::Paths::discover()
                .map_err(|error| BackendError::Rejected(RpcError::internal(error.to_string())))?
                .socket_file(),
        };
        let first = Client::connect(&path).await;
        let connected = match first {
            Ok(client) => Some(client),
            Err(error) => {
                let reason = error.to_string();
                if start_bundled_daemon(&path) {
                    connect_again(&path, Duration::from_secs(10)).await
                } else {
                    slackline_logging::warn("app", format!("cannot reach the daemon: {reason}"));
                    None
                }
            }
        };
        connected.map(Self::Socket).ok_or_else(|| {
            BackendError::Start(format!("no daemon is listening on {}", path.display()))
        })
    }

    /// Whether this window is serving the offline demo.
    pub fn is_demo(&self) -> bool {
        matches!(self, Self::Demo { .. })
    }

    /// Makes one call and reads its typed answer.
    pub async fn call<T: serde::de::DeserializeOwned>(
        &self,
        call: ClientCall,
    ) -> Result<T, BackendError> {
        let value = self.raw(call).await?;
        serde_json::from_value(value).map_err(|error| {
            BackendError::Rejected(RpcError::internal(format!("unreadable answer: {error}")))
        })
    }

    pub(crate) async fn raw(&self, call: ClientCall) -> Result<serde_json::Value, BackendError> {
        match self {
            Self::Socket(client) => client.call(call).await.map_err(Into::into),
            Self::Demo { engine, .. } => engine.handle(call).await.map_err(BackendError::Rejected),
        }
    }

    /// A receiver for everything the engine pushes.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        match self {
            Self::Socket(client) => client.events(),
            Self::Demo { engine, .. } => engine.subscribe(),
        }
    }
}

/// Starts the command line tool shipped beside this window, if there is one.
///
/// It runs as its own process group with no terminal, so closing this window
/// leaves it keeping Slack current.
fn start_bundled_daemon(socket: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let tool = exe.with_file_name("slackline-desktop");
    if !tool.is_file() {
        return false;
    }
    let mut command = std::process::Command::new(&tool);
    command.args(["daemon", "run"]).arg("--socket").arg(socket);
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    // Its own process group: it outlives this window.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    match command.spawn() {
        Ok(_) => {
            slackline_logging::info("app", "started the bundled daemon");
            true
        }
        Err(error) => {
            slackline_logging::warn("app", format!("cannot start the bundled daemon: {error}"));
            false
        }
    }
}

/// Tries the socket until a daemon answers or `wait` has passed.
async fn connect_again(path: &Path, wait: Duration) -> Option<Client> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Ok(client) = Client::connect(path).await {
            return Some(client);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_bundled_tool_nothing_is_started() {
        // The test binary has no command line tool beside it.
        let socket = std::env::temp_dir().join("slackline-missing.sock");
        assert!(!start_bundled_daemon(&socket));
    }
}
