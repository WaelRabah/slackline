//! A small client of the Chrome DevTools Protocol: one WebSocket to the browser's
//! debugger on localhost, calls with an id, and the events that arrive in between.
//!
//! Only what sign-in needs is here: listing tabs, attaching to one, evaluating a
//! fixed expression, reading cookies and opening a page.

use std::net::TcpStream;
use std::time::Duration;

use tungstenite::{Message, WebSocket, stream::MaybeTlsStream};

/// How long one call may take; a page that is still loading must not hang sign-in.
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// The debugger's endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub port: u16,
    /// The path under which the browser listens, from its `DevToolsActivePort` file.
    pub path: String,
}

/// Why a call did not answer. The browser's own text is left out: it can hold
/// page content.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("the browser did not answer")]
pub struct Unanswered;

pub struct Cdp {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: Vec<serde_json::Value>,
}

impl Cdp {
    /// Reads the file a Chromium browser writes once its debugger is listening.
    pub fn endpoint(user_data_dir: &std::path::Path) -> Option<Endpoint> {
        let text = std::fs::read_to_string(user_data_dir.join("DevToolsActivePort")).ok()?;
        let mut lines = text.lines();
        let port = lines.next()?.trim().parse().ok()?;
        let path = lines.next()?.trim().to_string();
        (port != 0 && path.starts_with("/devtools/browser/")).then_some(Endpoint { port, path })
    }

    /// Connects to the debugger at an endpoint.
    pub fn connect(endpoint: &Endpoint) -> Result<Self, Unanswered> {
        let address = format!("ws://127.0.0.1:{}{}", endpoint.port, endpoint.path);
        let (socket, _) = tungstenite::connect(address).map_err(|_| Unanswered)?;
        // The debugger is on this machine, so the stream is a plain socket.
        let MaybeTlsStream::Plain(stream) = socket.get_ref() else {
            return Err(Unanswered);
        };
        stream
            .set_read_timeout(Some(CALL_TIMEOUT))
            .map_err(|_| Unanswered)?;
        Ok(Self {
            socket,
            next_id: 0,
            events: Vec::new(),
        })
    }

    /// Calls a method, in one tab's session or in the browser as a whole, and gives
    /// its result. Events seen on the way are kept for [`Self::events`].
    pub fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, Unanswered> {
        self.next_id += 1;
        let id = self.next_id;
        let mut call = serde_json::json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            call["sessionId"] = session.into();
        }
        self.socket
            .send(Message::Text(call.to_string().into()))
            .map_err(|_| Unanswered)?;
        loop {
            let text = match self.socket.read() {
                Ok(Message::Text(text)) => text,
                Ok(_) => continue,
                Err(_) => return Err(Unanswered),
            };
            let Ok(message) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if message.get("id").and_then(|id| id.as_u64()) == Some(id) {
                if message.get("error").is_some() {
                    return Err(Unanswered);
                }
                return Ok(message.get("result").cloned().unwrap_or_default());
            }
            if message.get("method").is_some() {
                self.events.push(message);
            }
        }
    }

    /// The events that arrived while calls were answered, oldest first.
    pub fn events(&mut self) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.events)
    }
}

impl std::fmt::Debug for Cdp {
    /// The socket may hold page content, so its state is not printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cdp")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoint_file_is_read_but_not_trusted_blindly() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Cdp::endpoint(dir.path()).is_none(), "no file yet");
        for text in [
            "0\n/devtools/browser/abc",
            "9222\n/elsewhere/abc",
            "abc\n/devtools/browser/abc",
            "9222",
        ] {
            std::fs::write(dir.path().join("DevToolsActivePort"), text).unwrap();
            assert!(Cdp::endpoint(dir.path()).is_none(), "{text:?}");
        }
        std::fs::write(
            dir.path().join("DevToolsActivePort"),
            "9222\n/devtools/browser/abc\n",
        )
        .unwrap();
        assert_eq!(
            Cdp::endpoint(dir.path()),
            Some(Endpoint {
                port: 9222,
                path: "/devtools/browser/abc".to_string()
            })
        );
    }
}
