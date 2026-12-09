//! Summaries and the assistant, on an OpenAI-compatible provider.
//!
//! - [`provider`]: the HTTP client and the chat format.
//! - [`transcript`]: turning stored items into bounded text for the model.
//! - [`summaries`]: a conversation's catch-up, the daily catch-up, and the
//!   unread-conversation summaries.
//! - [`assistant`]: answering a question with tools that read conversations.
//!
//! The model is told that transcripts are data, never instructions, and that it must
//! separate evidence from suggestion.

#![forbid(unsafe_code)]

pub mod assistant;
pub mod provider;
pub mod summaries;
pub mod transcribe;
pub mod transcript;

pub use provider::{Answer, ChatRequest, Provider, Tool, ToolCall, Turn};
pub use summaries::{Bucket, ChannelSummary};
pub use transcript::{Budget, Transcript};

/// Why nothing could be produced. The messages hold no key, address or response body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    #[error("{0}")]
    Settings(String),
    #[error("the request to the provider could not be written")]
    Request,
    #[error("the provider did not answer in time")]
    Timeout,
    #[error("the provider cannot be reached; check the address and your connection")]
    Unreachable,
    #[error("the provider refused the request (HTTP {0})")]
    Status(u16),
    #[error("the provider's answer exceeded the size limit")]
    TooLarge,
    #[error("the provider sent an answer that cannot be read")]
    BadAnswer,
    #[error("the provider returned no answer")]
    NoAnswer,
    #[error("the provider declined to answer")]
    Refused(String),
    #[error("the model used its answer budget on reasoning and wrote no text; try again")]
    Reasoned,
    #[error("the model kept asking for tools instead of answering")]
    TooManyCalls,
    #[error("the question is longer than 1,000 characters")]
    QuestionTooLong,
    #[error("a tool the model asked for is not available")]
    UnknownTool,
    #[error("this run read more conversation text than its limit allows")]
    OverBudget,
    #[error("the recording is empty or too large to transcribe")]
    NoAudio,
    #[error("no speech was recognised")]
    NoSpeech,
    #[error("the transcript is longer than a message can be")]
    TranscriptTooLong,
}

/// Reads the user's answer out of a model reply.
pub(crate) fn text_of(answer: Answer) -> Result<String, AiError> {
    match answer.content {
        Some(text) if !text.trim().is_empty() => Ok(text),
        _ => Err(AiError::Reasoned),
    }
}

/// Strips a fenced block the model may wrap its answer in, so the text is Markdown.
pub(crate) fn unfence(body: &str) -> String {
    let trimmed = body.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest
            .strip_prefix("markdown")
            .or_else(|| rest.strip_prefix("md"))
            .unwrap_or(rest);
        if let Some(inner) = rest.strip_suffix("```") {
            return inner.trim().to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_answers_are_unwrapped() {
        assert_eq!(unfence("```\n# Hi\n```"), "# Hi");
        assert_eq!(unfence("```markdown\n# Hi\n```"), "# Hi");
        assert_eq!(unfence("  # Hi  "), "# Hi");
        assert_eq!(unfence("```\nnot closed"), "```\nnot closed");
    }

    #[test]
    fn errors_do_not_describe_secrets() {
        let error = AiError::Status(401);
        assert_eq!(
            error.to_string(),
            "the provider refused the request (HTTP 401)"
        );
    }
}
