//! Speech to text: one recorded clip sent to the provider's transcriptions
//! endpoint.
//!
//! The clip is sent as a file to a transcription model, which is set apart from the
//! chat model as it is a different kind. The rules of the chat requests hold here
//! too: no redirects, so the key is never sent to another host, and bounded
//! answers.

use serde::Deserialize;

use crate::{AiError, Provider};

/// The largest clip accepted: about ten minutes of 16 kHz mono PCM in a WAV file.
pub const MAX_AUDIO_BYTES: usize = 20 << 20;

/// The longest transcript, to match what a message may hold.
pub const MAX_TRANSCRIPT_CHARS: usize = 4_000;

/// What the transcriptions endpoint answers.
#[derive(Debug, Deserialize)]
struct Transcript {
    #[serde(default)]
    text: String,
}

impl Provider {
    /// Transcribes a WAV clip with `model`.
    pub async fn transcribe(&self, model: &str, audio: &[u8]) -> Result<String, AiError> {
        if audio.is_empty() || audio.len() > MAX_AUDIO_BYTES {
            return Err(AiError::NoAudio);
        }
        // A boundary that cannot occur in the request built below.
        let boundary = "slackline-audio-7f3a9c1e5b";
        let mut body: Vec<u8> = Vec::with_capacity(audio.len() + 512);
        for (name, value) in [("model", model), ("response_format", "json")] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(audio);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let request = self
            .http
            .post(format!("{}/audio/transcriptions", self.base_url))
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .bearer_auth(&self.api_key);
        let response = request.body(body).send().await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                return Err(if error.is_timeout() {
                    AiError::Timeout
                } else {
                    AiError::Unreachable
                });
            }
        };
        let status = response.status().as_u16();
        if status != 200 {
            return Err(AiError::Status(status));
        }
        let bytes =
            super::provider::read_bounded(response, super::provider::MAX_RESPONSE_BYTES).await?;
        let transcript: Transcript =
            serde_json::from_slice(&bytes).map_err(|_| AiError::BadAnswer)?;
        let text = transcript.text.trim();
        if text.is_empty() {
            return Err(AiError::NoSpeech);
        }
        if text.chars().count() > MAX_TRANSCRIPT_CHARS {
            return Err(AiError::TranscriptTooLong);
        }
        Ok(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_clip_is_sent_as_a_file_and_its_text_returned() {
        let (base, requests) = crate::provider::testing::serve(vec![(
            200,
            Vec::new(),
            r#"{"text":"  hello there "}"#.to_string(),
        )])
        .await;
        let provider = Provider::new(&base, "sk-fixture-secret-123", "chat");
        let text = provider
            .transcribe("whisper-1", b"RIFF....WAVE")
            .await
            .unwrap();
        assert_eq!(text, "hello there");
        let sent = requests.lock().unwrap()[0].replace("\r\n", "\n");
        assert!(
            sent.starts_with("POST /v1/audio/transcriptions HTTP/1.1"),
            "{sent}"
        );
        // Header names are not case-sensitive.
        assert!(
            sent.to_lowercase()
                .contains("authorization: bearer sk-fixture-secret-123")
        );
        assert!(
            sent.contains("Content-Disposition: form-data; name=\"model\"\n\nwhisper-1"),
            "{sent}"
        );
        assert!(sent.contains("filename=\"speech.wav\""));
        assert!(sent.contains("Content-Type: audio/wav"));
        assert!(
            sent.ends_with("RIFF....WAVE\n--slackline-audio-7f3a9c1e5b--\n"),
            "{sent}"
        );
    }

    #[tokio::test]
    async fn what_is_wrong_with_a_clip_or_its_answer_is_said_without_details() {
        let (base, _) =
            crate::provider::testing::serve(vec![(200, Vec::new(), "{}".to_string())]).await;
        let provider = Provider::new(&base, "", "chat");
        assert_eq!(
            provider.transcribe("whisper-1", b"").await.unwrap_err(),
            AiError::NoAudio
        );
        assert_eq!(
            provider
                .transcribe("whisper-1", &vec![0; MAX_AUDIO_BYTES + 1])
                .await
                .unwrap_err(),
            AiError::NoAudio
        );
        assert_eq!(
            provider.transcribe("whisper-1", b"RIFF").await.unwrap_err(),
            AiError::NoSpeech
        );
    }

    #[tokio::test]
    async fn a_refusal_or_a_redirect_is_reported_by_its_status() {
        let (base, _) = crate::provider::testing::serve(vec![
            (302, Vec::new(), String::new()),
            (500, Vec::new(), "secret detail".to_string()),
        ])
        .await;
        let provider = Provider::new(&base, "key", "chat");
        assert_eq!(
            provider.transcribe("whisper-1", b"RIFF").await.unwrap_err(),
            AiError::Status(302)
        );
    }

    #[tokio::test]
    async fn a_transcript_longer_than_a_message_is_refused() {
        let long = format!(r#"{{"text":"{}"}}"#, "a".repeat(MAX_TRANSCRIPT_CHARS + 1));
        let (base, _) = crate::provider::testing::serve(vec![(200, Vec::new(), long)]).await;
        let provider = Provider::new(&base, "key", "chat");
        assert_eq!(
            provider.transcribe("whisper-1", b"RIFF").await.unwrap_err(),
            AiError::TranscriptTooLong
        );
    }
}
