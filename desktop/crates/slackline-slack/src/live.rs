//! The live connection: one WebSocket per workspace, reconnected as needed.
//!
//! The signed socket URL and the session cookie never leave this module.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as SocketMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::wire::{Message, SocketUrl};
use crate::{MAX_RESPONSE_BYTES, SlackClient, SlackError};

const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const STEADY_AFTER: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// One event from the socket. Frames are parsed here so callers never read raw ones.
#[derive(Debug, Clone)]
pub struct LiveEvent {
    pub kind: LiveKind,
}

#[derive(Debug, Clone)]
pub enum LiveKind {
    /// The handshake was accepted and events are flowing.
    Connected,
    Message(Box<Message>),
    /// A changed message: an edit, or a thread root with a new reply count.
    Changed(Box<Message>),
    Deleted {
        channel: String,
        ts: String,
    },
    Reaction {
        added: bool,
        name: String,
        user: String,
        channel: String,
        ts: String,
        event_ts: String,
    },
    Typing {
        channel: String,
        thread: Option<String>,
        user: String,
    },
    /// Another Slack client marked this conversation or thread read.
    Marked {
        channel: String,
        ts: String,
        last_read: Option<String>,
        thread: Option<String>,
    },
    EmojiChanged,
}

/// Where the connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveStatus {
    Connecting,
    Live,
    Reconnecting { retry_in: Duration },
}

impl LiveEvent {
    /// Reads one frame.
    ///
    /// `Ok(None)` means the frame carries nothing to act on. An error means Slack asked
    /// for a new connection.
    pub fn parse(data: &[u8]) -> Result<Option<Self>, SlackError> {
        let value: serde_json::Value = match serde_json::from_slice(data) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        let Some(kind) = value["type"].as_str() else {
            return Ok(None);
        };
        let text = |name: &str| value[name].as_str().unwrap_or_default().to_string();
        let kind = match kind {
            "goodbye" | "error" => return Err(SlackError::Reconnect),
            "hello" | "pong" | "reconnect_url" => return Ok(None),
            "message" => {
                let Ok(outer) = serde_json::from_value::<Message>(value.clone()) else {
                    return Ok(None);
                };
                match outer.subtype.as_str() {
                    "message_changed" | "message_replied" => {
                        let Ok(mut changed) = serde_json::from_value::<Message>(
                            value.get("message").cloned().unwrap_or_default(),
                        ) else {
                            return Ok(None);
                        };
                        changed.channel = outer.channel;
                        LiveKind::Changed(Box::new(changed))
                    }
                    "message_deleted" => LiveKind::Deleted {
                        channel: outer.channel,
                        ts: text("deleted_ts"),
                    },
                    _ => LiveKind::Message(Box::new(outer)),
                }
            }
            "reaction_added" | "reaction_removed" => {
                if value["item"]["type"].as_str() != Some("message") {
                    return Ok(None);
                }
                LiveKind::Reaction {
                    added: kind == "reaction_added",
                    name: text("reaction"),
                    user: text("user"),
                    channel: value["item"]["channel"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    ts: value["item"]["ts"].as_str().unwrap_or_default().to_string(),
                    event_ts: text("event_ts"),
                }
            }
            "user_typing" => LiveKind::Typing {
                channel: text("channel"),
                thread: Some(text("thread_ts")).filter(|thread| !thread.is_empty()),
                user: text("user"),
            },
            "channel_marked" | "group_marked" | "im_marked" | "mpim_marked" | "thread_marked" => {
                LiveKind::Marked {
                    channel: text("channel"),
                    ts: text("ts"),
                    last_read: Some(text("last_read")).filter(|last| !last.is_empty()),
                    thread: Some(text("thread_ts")).filter(|thread| !thread.is_empty()),
                }
            }
            "emoji_changed" => LiveKind::EmojiChanged,
            _ => return Ok(None),
        };
        Ok(Some(Self { kind }))
    }
}

impl SlackClient {
    /// The socket endpoint for this session.
    pub(crate) async fn socket_url(&self) -> Result<String, SlackError> {
        let url: SocketUrl = match self.call("rtm.connect", &[]).await {
            Ok(url) => url,
            // Some workspaces decline rtm.connect; the session endpoint still works.
            Err(SlackError::Api { code, .. })
                if matches!(
                    code.as_str(),
                    "enterprise_is_restricted"
                        | "not_allowed_token_type"
                        | "unknown_method"
                        | "missing_scope"
                ) =>
            {
                self.call("client.getWebSocketURL", &[]).await?
            }
            Err(error) => return Err(error),
        };
        let raw = if url.url.is_empty() {
            url.primary_websocket_url
        } else {
            url.url
        };
        if !self.valid_socket_url(&raw) {
            return Err(SlackError::SocketUrl);
        }
        Ok(raw)
    }

    /// Only `wss://` to Slack itself, without user information or a fragment. A local
    /// test fixture may use `ws://` on the same host as its plain HTTP base URL.
    fn valid_socket_url(&self, raw: &str) -> bool {
        let Some((scheme, rest)) = raw.split_once("://") else {
            return false;
        };
        if rest.contains('#') || rest.contains('@') {
            return false;
        }
        let authority = rest.split('/').next().unwrap_or_default();
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                (host, port)
            }
            _ => (authority, ""),
        };
        let host = host.to_ascii_lowercase();
        let slack = host == "slack.com" || host.ends_with(".slack.com");
        if scheme == "wss" && slack && matches!(port, "" | "443") {
            return true;
        }
        // The fixture's host and port, without the path.
        let fixture_base = self
            .base_url
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or_default();
        scheme == "ws" && self.base_url.starts_with("http://") && authority == fixture_base
    }

    /// Connects, verifies the handshake, and forwards events until the connection ends.
    ///
    /// `on_connected` runs once Slack has accepted the handshake.
    pub async fn listen(
        &self,
        events: &mpsc::Sender<LiveEvent>,
        mut on_connected: impl FnMut(),
    ) -> Result<(), SlackError> {
        let url = self.socket_url().await?;
        let mut request = url
            .into_client_request()
            .map_err(|_| SlackError::SocketUrl)?;
        let cookie = self.session().cookie_header();
        let headers = request.headers_mut();
        headers.insert(
            "Cookie",
            HeaderValue::from_str(cookie.as_str()).map_err(|_| SlackError::Connect)?,
        );
        headers.insert(
            "User-Agent",
            HeaderValue::from_static("slackline-daemon/0.1"),
        );
        let limits = WebSocketConfig::default()
            .max_frame_size(Some(MAX_RESPONSE_BYTES))
            .max_message_size(Some(MAX_RESPONSE_BYTES));
        let connected = tokio::time::timeout(
            DIAL_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(request, Some(limits), false),
        )
        .await;
        let Ok(Ok((mut socket, _response))) = connected else {
            return Err(SlackError::Connect);
        };
        let first = tokio::time::timeout(HELLO_TIMEOUT, socket.next()).await;
        let accepted = matches!(
            first,
            Ok(Some(Ok(SocketMessage::Text(text))))
                if serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|v| v["type"] == "hello")
        );
        if !accepted {
            return Err(SlackError::Handshake);
        }
        let _ = events
            .send(LiveEvent {
                kind: LiveKind::Connected,
            })
            .await;
        on_connected();
        let (mut sink, mut stream) = socket.split();
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    if sink.send(SocketMessage::Ping(Vec::new().into())).await.is_err() {
                        return Err(SlackError::Interrupted);
                    }
                }
                frame = stream.next() => match frame {
                    Some(Ok(SocketMessage::Text(text))) => {
                        Self::forward(events, text.as_bytes()).await?;
                    }
                    Some(Ok(SocketMessage::Binary(bytes))) => {
                        Self::forward(events, &bytes).await?;
                    }
                    Some(Ok(_)) => {}
                    _ => return Err(SlackError::Interrupted),
                },
            }
        }
    }

    async fn forward(events: &mpsc::Sender<LiveEvent>, data: &[u8]) -> Result<(), SlackError> {
        if let Some(event) = LiveEvent::parse(data)? {
            // A closed channel means the owner is shutting down.
            let _ = events.send(event).await;
        }
        Ok(())
    }
}

/// Owns reconnection for one workspace. Runs until `events` is closed.
///
/// Waits grow from one second to thirty and reset once a connection has held for
/// thirty seconds. A `Retry-After` is always honored.
pub async fn run_live(
    client: SlackClient,
    events: mpsc::Sender<LiveEvent>,
    status: Arc<dyn Fn(LiveStatus) + Send + Sync>,
) {
    let mut delay = Duration::from_secs(1);
    loop {
        if events.is_closed() {
            return;
        }
        status(LiveStatus::Connecting);
        let mut connected_at: Option<Instant> = None;
        let error = {
            let status = Arc::clone(&status);
            client
                .listen(&events, || {
                    connected_at = Some(Instant::now());
                    status(LiveStatus::Live);
                })
                .await
                .unwrap_err()
        };
        if events.is_closed() {
            return;
        }
        slackline_logging::error("live", &error);
        let mut wait = delay;
        if let SlackError::RateLimited { retry_after } = error {
            wait = wait.max(retry_after);
        }
        let steady = connected_at.is_some_and(|at| at.elapsed() >= STEADY_AFTER);
        delay = if steady {
            Duration::from_secs(1)
        } else {
            (delay * 2).min(MAX_BACKOFF)
        };
        status(LiveStatus::Reconnecting { retry_in: wait });
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: &str) -> Vec<u8> {
        format!(r#"{{"type":"{kind}"}}"#).into_bytes()
    }

    #[test]
    fn messages_reactions_typing_and_marks_are_read() {
        let event = LiveEvent::parse(
            br#"{"type":"message","channel":"C1","ts":"1.5","user":"U1","text":"hi"}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Message(message) if message.text == "hi" && message.channel == "C1")
        );
        let event = LiveEvent::parse(
            br#"{"type":"message","subtype":"message_deleted","channel":"C1","deleted_ts":"1.5"}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Deleted { channel, ts } if channel == "C1" && ts == "1.5")
        );
        let event = LiveEvent::parse(
            br#"{"type":"message","subtype":"message_replied","channel":"C1","message":{"ts":"1.5","reply_count":2}}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Changed(message) if message.reply_count == 2 && message.channel == "C1")
        );
        let event = LiveEvent::parse(
            br#"{"type":"reaction_added","user":"U1","reaction":"eyes","event_ts":"2.0","item":{"type":"message","channel":"C1","ts":"1.5"}}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Reaction { added: true, ref name, .. } if name == "eyes")
        );
        assert!(
            LiveEvent::parse(
                br#"{"type":"reaction_added","item":{"type":"file","channel":"C1","ts":"1.5"}}"#
            )
            .unwrap()
            .is_none()
        );
        let event = LiveEvent::parse(br#"{"type":"user_typing","channel":"C1","user":"U9"}"#)
            .unwrap()
            .unwrap();
        assert!(matches!(event.kind, LiveKind::Typing { ref thread, .. } if thread.is_none()));
        let event = LiveEvent::parse(
            br#"{"type":"mpim_marked","channel":"G1","ts":"9.0","last_read":"8.0"}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Marked { ref channel, ref ts, .. } if channel == "G1" && ts == "9.0")
        );
        let event = LiveEvent::parse(
            br#"{"type":"thread_marked","channel":"C1","ts":"3.0","thread_ts":"1.0"}"#,
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(event.kind, LiveKind::Marked { thread: Some(thread), .. } if thread == "1.0")
        );
    }

    #[test]
    fn frames_without_action_are_skipped_and_goodbyes_reconnect() {
        for kind in [
            "hello",
            "pong",
            "reconnect_url",
            "dnd_updated_user",
            "pref_change",
        ] {
            assert!(LiveEvent::parse(&frame(kind)).unwrap().is_none(), "{kind}");
        }
        assert!(matches!(
            LiveEvent::parse(&frame("goodbye")),
            Err(SlackError::Reconnect)
        ));
        assert!(matches!(
            LiveEvent::parse(&frame("error")),
            Err(SlackError::Reconnect)
        ));
        assert!(LiveEvent::parse(b"not json").unwrap().is_none());
        assert!(LiveEvent::parse(b"[]").unwrap().is_none());
        assert!(
            LiveEvent::parse(br#"{"type":"message","subtype":"message_changed","channel":"C1"}"#)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            LiveEvent::parse(&frame("emoji_changed"))
                .unwrap()
                .unwrap()
                .kind,
            LiveKind::EmojiChanged
        ));
    }

    #[test]
    fn socket_urls_are_restricted() {
        let session = slackline_secrets::Session::new("xoxc-test-token", "cookie").unwrap();
        let slack = SlackClient::new(session.clone());
        for good in [
            "wss://slack.com/ws",
            "wss://wss-primary.slack.com/x?ticket=1",
            "wss://slack.com:443/ws",
        ] {
            assert!(slack.valid_socket_url(good), "{good}");
        }
        for bad in [
            "ws://slack.com/ws",
            "wss://evil.test/ws",
            "wss://slack.com.evil.test/ws",
            "wss://user@slack.com/ws",
            "wss://slack.com/ws#frag",
            "wss://slack.com:8443/ws",
            "wss://notslack.com/ws",
            "http://slack.com/ws",
        ] {
            assert!(!slack.valid_socket_url(bad), "{bad}");
        }
        let fixture = SlackClient::with_base_url(session, "http://127.0.0.1:8080/api/");
        assert!(fixture.valid_socket_url("ws://127.0.0.1:8080/ws"));
        assert!(!fixture.valid_socket_url("ws://127.0.0.1:9090/ws"));
        assert!(!fixture.valid_socket_url("ws://localhost:8080/ws"));
    }

    #[tokio::test]
    async fn a_socket_session_is_handshaken_and_forwarded() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // One local listener plays both Slack's API and its socket server: the URL
        // rule requires a fixture's socket to share the API's host and port.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&served);
        let server = tokio::spawn(async move {
            let served = count;
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0u8; 4096];
                // Peek: the WebSocket handshake still needs to read the request itself.
                let read = stream.peek(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                if request.starts_with("GET /ws") {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    socket
                        .send(SocketMessage::Text(r#"{"type":"hello"}"#.into()))
                        .await
                        .unwrap();
                    socket
                        .send(SocketMessage::Text(
                            r#"{"type":"user_typing","channel":"C1","user":"U9"}"#.into(),
                        ))
                        .await
                        .unwrap();
                    socket
                        .send(SocketMessage::Text(r#"{"type":"goodbye"}"#.into()))
                        .await
                        .unwrap();
                    let _ = socket.close(None).await;
                    continue;
                }
                assert!(
                    request.contains("rtm.connect") && request.contains("token=xoxc-test-token"),
                    "the token travels in the body"
                );
                assert!(request.to_lowercase().contains("cookie: d=cookie"));
                let body = format!(r#"{{"ok":true,"url":"ws://127.0.0.1:{port}/ws"}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                served.fetch_add(1, Ordering::SeqCst);
            }
        });
        let client = SlackClient::with_base_url(
            slackline_secrets::Session::new("xoxc-test-token", "cookie").unwrap(),
            &format!("http://127.0.0.1:{port}/api/"),
        );
        let (events, mut received) = mpsc::channel(16);
        let error = client
            .listen(&events, || {})
            .await
            .expect_err("Slack asked for a reconnect");
        assert!(matches!(error, SlackError::Reconnect), "{error:?}");
        assert!(matches!(
            received.recv().await.unwrap().kind,
            LiveKind::Connected
        ));
        assert!(matches!(
            received.recv().await.unwrap().kind,
            LiveKind::Typing { ref channel, .. } if channel == "C1"
        ));
        // The fixture serves until the client is done, then stops.
        server.abort();
        assert_eq!(served.load(Ordering::SeqCst), 1);
    }
}
