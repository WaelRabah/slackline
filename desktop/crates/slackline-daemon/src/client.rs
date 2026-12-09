//! A client of the daemon's socket, shared by the command line tool and the desktop app.
//!
//! Calls are answered on their own futures, so one slow request never blocks another,
//! and events arrive on every receiver from [`Client::events`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::de::DeserializeOwned;
use serde_json::Value;
use slackline_protocol::{
    ClientCall, Event, Request, Response, RpcError, split_frames, write_frame,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

const EVENT_CAPACITY: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("cannot reach the daemon: {0}")]
    Connect(String),
    #[error("the daemon closed the connection")]
    Closed,
    #[error("the daemon sent an answer that cannot be read")]
    Protocol,
    #[error(transparent)]
    Rpc(#[from] RpcError),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Response<Value>>>>>;

/// One connection to the daemon. Clone it to make calls from several places.
#[derive(Clone)]
pub struct Client {
    outgoing: mpsc::Sender<String>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    events: broadcast::Sender<Event>,
    closed: watch::Receiver<bool>,
}

impl Client {
    /// Connects to the daemon listening on `path`.
    pub async fn connect(path: &Path) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path).await.map_err(|error| {
            ClientError::Connect(if error.kind() == std::io::ErrorKind::NotFound {
                "no daemon is running".to_string()
            } else {
                format!(
                    "{} (is another user's daemon using this socket?)",
                    error.kind()
                )
            })
        })?;
        let (reader, mut writer) = stream.into_split();
        let (outgoing, mut outgoing_rx) = mpsc::channel::<String>(64);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let (closed, closed_rx) = watch::channel(false);

        tokio::spawn(async move {
            while let Some(line) = outgoing_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let reader_pending = Arc::clone(&pending);
        let reader_events = events.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            let mut buffer = Vec::new();
            while let Ok(read) = reader.read_buf(&mut buffer).await {
                let frames = if read == 0 {
                    break;
                } else {
                    match split_frames(&mut buffer) {
                        Ok(frames) => frames,
                        Err(_) => break,
                    }
                };
                for frame in frames {
                    let Ok(value) = serde_json::from_str::<Value>(&frame) else {
                        continue;
                    };
                    if value.get("event").is_some() {
                        if let Ok(event) = serde_json::from_value::<Event>(value) {
                            let _ = reader_events.send(event);
                        }
                        continue;
                    }
                    let Ok(response) = serde_json::from_value::<Response<Value>>(value) else {
                        continue;
                    };
                    let slackline_protocol::RequestId::Number(id) = response.id else {
                        continue;
                    };
                    if let Some(waiting) = reader_pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&id)
                    {
                        let _ = waiting.send(response);
                    }
                }
            }
            // Unanswered calls fail rather than hang.
            reader_pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
            let _ = closed.send(true);
        });

        Ok(Self {
            outgoing,
            pending,
            next_id: Arc::new(AtomicU64::new(1)),
            events,
            closed: closed_rx,
        })
    }

    /// A receiver for the events the daemon pushes.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Whether the daemon has closed the connection.
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Waits until the daemon closes the connection.
    pub async fn wait_closed(&self) {
        let mut closed = self.closed.clone();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    /// Sends one call and waits for its answer.
    pub async fn call<T: DeserializeOwned>(&self, call: ClientCall) -> Result<T, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, answer);
        let mut line = Vec::new();
        write_frame(&mut line, &Request::new(id, call)).map_err(|_| ClientError::Protocol)?;
        let line = String::from_utf8(line).map_err(|_| ClientError::Protocol)?;
        if self.outgoing.send(line).await.is_err() {
            return Err(ClientError::Closed);
        }
        let response = answered.await.map_err(|_| ClientError::Closed)?;
        if let Some(error) = response.error {
            return Err(ClientError::Rpc(error));
        }
        let result = response.result.ok_or(ClientError::Protocol)?;
        serde_json::from_value(result).map_err(|_| ClientError::Protocol)
    }
}
