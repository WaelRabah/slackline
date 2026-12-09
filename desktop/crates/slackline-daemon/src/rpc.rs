//! The socket clients connect to: one JSON message per line, requests answered in
//! order of completion, events pushed to everyone.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use slackline_protocol::{Request, Response, RpcError, split_frames, write_frame};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};

use crate::engine::Engine;

const OUTGOING_CAPACITY: usize = 256;

/// Binds the client socket. Fails when another daemon is already listening.
pub async fn bind(path: &Path) -> io::Result<UnixListener> {
    if UnixStream::connect(path).await.is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "another daemon is already listening on this socket",
        ));
    }
    // What is left is a socket from a daemon that is no longer running.
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

/// Accepts connections until the engine stops.
pub async fn serve(listener: UnixListener, engine: Arc<Engine>) {
    let mut stopping = engine.stopping();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let engine = Arc::clone(&engine);
                    tokio::spawn(async move {
                        if let Err(error) = connection(stream, engine).await {
                            slackline_logging::warn("rpc", format!("a client connection ended: {error}"));
                        }
                    });
                }
                Err(error) => slackline_logging::error("rpc", format!("cannot accept a client: {error}")),
            },
            _ = stopping.changed() => break,
        }
    }
}

/// Serves one client until it disconnects or the engine stops.
async fn connection(stream: UnixStream, engine: Arc<Engine>) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let (outgoing, mut outgoing_rx) = mpsc::channel::<String>(OUTGOING_CAPACITY);
    let mut reader = BufReader::new(reader);

    let writer_task = tokio::spawn(async move {
        while let Some(line) = outgoing_rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });

    // Events are forwarded to this client until the socket closes.
    let event_task = tokio::spawn({
        let outgoing = outgoing.clone();
        let mut events = engine.subscribe();
        async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        let mut line = Vec::new();
                        if write_frame(&mut line, &event).is_err()
                            || outgoing
                                .send(String::from_utf8_lossy(&line).to_string())
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                    // Too slow: it missed events, and can read the store again.
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    let served = read_requests(&mut reader, &outgoing, &engine).await;
    event_task.abort();
    writer_task.abort();
    served
}

/// A request whose source hangs is answered with an error after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn unreadable_request() -> String {
    r#"{"id":null,"error":{"code":-32700,"message":"cannot read the request"}}"#.to_string()
}

/// Reads requests until the client disconnects. Each is answered on its own task, so
/// a slow source never holds up the requests queued behind it.
async fn read_requests(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    outgoing: &mpsc::Sender<String>,
    engine: &Arc<Engine>,
) -> io::Result<()> {
    let mut buffer = Vec::new();
    loop {
        if reader.read_buf(&mut buffer).await? == 0 {
            return Ok(());
        }
        let frames = match split_frames(&mut buffer) {
            Ok(frames) => frames,
            Err(error) => {
                let _ = outgoing.send(unreadable_request()).await;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    error.to_string(),
                ));
            }
        };
        for frame in frames {
            let request: Request = match serde_json::from_str(&frame) {
                Ok(request) => request,
                Err(_) => {
                    if outgoing.send(unreadable_request()).await.is_err() {
                        return Ok(());
                    }
                    continue;
                }
            };
            let answer_to = request.id.clone();
            let engine = Arc::clone(engine);
            let outgoing = outgoing.clone();
            tokio::spawn(async move {
                let answer = match tokio::time::timeout(
                    REQUEST_TIMEOUT,
                    engine.handle(request.call),
                )
                .await
                {
                    Ok(Ok(result)) => Response::<Value> {
                        id: answer_to,
                        result: Some(result),
                        error: None,
                    },
                    Ok(Err(error)) => Response::<Value> {
                        id: answer_to,
                        result: None,
                        error: Some(error),
                    },
                    Err(_) => Response::<Value> {
                        id: answer_to,
                        result: None,
                        error: Some(RpcError::new(
                            RpcError::UNAVAILABLE,
                            "the source did not answer in time",
                        )),
                    },
                };
                let mut line = Vec::new();
                if write_frame(&mut line, &answer).is_ok() {
                    let _ = outgoing
                        .send(String::from_utf8_lossy(&line).into_owned())
                        .await;
                }
            });
        }
    }
}
