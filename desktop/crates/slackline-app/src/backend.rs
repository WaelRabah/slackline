//! How the window reaches the engine: over the daemon's socket, or directly when it
//! runs the offline demo.

use std::path::PathBuf;
use std::sync::Arc;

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
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected => f.write_str("not connected to the daemon"),
            Self::Rejected(error) => f.write_str(&error.message),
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
            Ok(Self::Demo {
                engine,
                _script: script,
            })
        } else {
            let path = match socket {
                Some(path) => path,
                None => slackline_config::Paths::discover()
                    .map_err(|error| BackendError::Rejected(RpcError::internal(error.to_string())))?
                    .socket_file(),
            };
            Client::connect(&path)
                .await
                .map_err(Into::into)
                .map(Self::Socket)
        }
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
