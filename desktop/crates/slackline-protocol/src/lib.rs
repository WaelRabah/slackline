//! Wire types for the daemon's two connections: to clients over the local socket, and
//! to plugin processes over their stdin and stdout.
//!
//! Both use the same framing: one JSON value per line, UTF-8, no embedded newlines.
//! [`write_frame`] and [`split_frames`] implement it.

#![forbid(unsafe_code)]

pub mod client;
pub mod plugin;

pub use client::{
    Ack, AssistantReply, CLIENT_PROTOCOL, ChannelSummaries, ChannelSummary, ClientCall, Connection,
    Draft, Event, Fetched, FindResults, History, People, Pong, Request, RequestId, Response,
    RpcError, SearchResults, SessionInfo, Spaces, ThreadsPage,
};
pub use plugin::{DaemonMessage, PLUGIN_PROTOCOL, PluginLevel, PluginMessage, Settings};

use std::io;

use serde::Serialize;

/// The largest message allowed on either connection. Slack responses are capped lower.
pub const MAX_FRAME_BYTES: usize = 16 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// A line longer than [`MAX_FRAME_BYTES`]. The connection should be closed.
    #[error("message exceeds {0} bytes")]
    FrameTooLarge(usize),
    #[error("cannot encode message")]
    Encode,
    #[error("cannot write message")]
    Write,
}

/// Writes one message followed by a newline and flushes.
pub fn write_frame<W: io::Write>(
    writer: &mut W,
    message: &impl Serialize,
) -> Result<(), ProtocolError> {
    // The serializer escapes control characters, so the value cannot contain a newline.
    let mut text = serde_json::to_vec(message).map_err(|_| ProtocolError::Encode)?;
    text.push(b'\n');
    if text.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge(text.len()));
    }
    writer
        .write_all(&text)
        .and_then(|()| writer.flush())
        .map_err(|_| ProtocolError::Write)
}

/// Removes the complete messages from `buffer` and returns them.
///
/// Keep the bytes read from the connection in `buffer` and call this after each read.
/// An incomplete message stays in the buffer until the rest arrives.
pub fn split_frames(buffer: &mut Vec<u8>) -> Result<Vec<String>, ProtocolError> {
    let mut frames = Vec::new();
    while let Some(end) = buffer.iter().position(|&b| b == b'\n') {
        if end + 1 > MAX_FRAME_BYTES {
            buffer.clear();
            return Err(ProtocolError::FrameTooLarge(end + 1));
        }
        let line: Vec<u8> = buffer.drain(..=end).collect();
        let line = &line[..line.len() - 1];
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match std::str::from_utf8(line) {
            Ok(text) => frames.push(text.to_string()),
            Err(_) => {
                buffer.clear();
                return Err(ProtocolError::Encode);
            }
        }
    }
    if buffer.len() > MAX_FRAME_BYTES {
        buffer.clear();
        return Err(ProtocolError::FrameTooLarge(buffer.len()));
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_split_on_newlines_and_keep_partial_data() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(b"{\"id\":1}\n{\"id\":2");
        assert_eq!(
            split_frames(&mut buffer).unwrap(),
            vec!["{\"id\":1}".to_string()]
        );
        assert_eq!(buffer, b"{\"id\":2");
        buffer.extend_from_slice(b"}\n\n  \n{\"id\":3}\n");
        let frames = split_frames(&mut buffer).unwrap();
        assert_eq!(
            frames,
            vec!["{\"id\":2}".to_string(), "{\"id\":3}".to_string()]
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn write_frame_adds_one_newline_and_flushes() {
        let mut out = Vec::new();
        write_frame(&mut out, &serde_json::json!({"text": "a\nb\tc"})).unwrap();
        assert_eq!(out, b"{\"text\":\"a\\nb\\tc\"}\n");
        let mut frames = out.clone();
        assert_eq!(split_frames(&mut frames).unwrap().len(), 1);
    }

    #[test]
    fn oversized_and_invalid_frames_are_rejected_and_the_buffer_is_cleared() {
        let mut buffer = vec![b'x'; MAX_FRAME_BYTES + 2];
        buffer.push(b'\n');
        let error = split_frames(&mut buffer).unwrap_err();
        assert!(matches!(error, ProtocolError::FrameTooLarge(_)));
        assert!(buffer.is_empty());

        buffer.extend_from_slice(b"\xff\xfe\n");
        assert!(matches!(
            split_frames(&mut buffer),
            Err(ProtocolError::Encode)
        ));
        assert!(buffer.is_empty());

        let mut out = Vec::new();
        let huge = "y".repeat(MAX_FRAME_BYTES + 1);
        let json = serde_json::json!({"blob": huge});
        assert!(matches!(
            write_frame(&mut out, &json),
            Err(ProtocolError::FrameTooLarge(_))
        ));
    }
}
