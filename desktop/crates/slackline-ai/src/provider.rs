//! The AI provider: an OpenAI-compatible chat-completions endpoint.
//!
//! Safety rules, shared with the terminal client:
//!
//! - The provider must be reached over HTTPS, except on localhost.
//! - Redirects are refused, so the API key is never forwarded elsewhere.
//! - Requests and responses are bounded in size and in time.
//! - Errors never include the key, the address, or a response body.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::AiError;

/// The longest wait for an answer.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// The most function-calling rounds of one request.
pub(crate) const MAX_ROUNDS: usize = 8;

/// The largest provider response read.
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// A chat-completions provider.
pub struct Provider {
    pub(crate) http: reqwest::Client,
    pub(crate) base_url: String,
    pub(crate) api_key: String,
    pub model: String,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// What the model is asked, in order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatRequest {
    pub messages: Vec<Turn>,
    /// JSON schema describing functions the model may call.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
}

impl ChatRequest {
    pub fn new(system: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            messages: vec![Turn::system(system), Turn::user(user)],
            tools: Vec::new(),
        }
    }

    pub fn with_messages(messages: Vec<Turn>) -> Self {
        Self {
            messages,
            tools: Vec::new(),
        }
    }

    pub fn with_tools(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }
}

/// One message in a conversation with the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Turn {
    #[serde(rename = "system")]
    System {
        content: String,
    },
    User {
        content: String,
    },
    /// How the assistant's turn is written back.
    #[serde(rename = "assistant")]
    Assistant {
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<ToolCall>>,
    },
    /// The result of a function the model asked for.
    #[serde(rename = "tool")]
    ToolResult {
        tool_call_id: String,
        content: String,
    },
}

impl Turn {
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    pub fn tool_result(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::ToolResult {
            tool_call_id: id.into(),
            content: content.into(),
        }
    }
}

/// A function the model may ask for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    pub r#type: &'static str,
    pub function: Function,
}

impl Tool {
    pub fn function(
        name: &str,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            r#type: "function",
            function: Function {
                name: name.to_string(),
                description: description.into(),
                parameters,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Function {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// A function the model asked this side to run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: CalledFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalledFunction {
    pub name: String,
    /// JSON text, as the model wrote it.
    pub arguments: String,
}

/// What came back from the model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Answer {
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// How the model stopped.
    pub finish_reason: Option<String>,
}

impl Provider {
    /// Uses the settings as they are; call [`Provider::check_settings`] first.
    pub fn new(base_url: &str, api_key: &str, model: &str) -> Self {
        let http = reqwest::Client::builder()
            // Never forward the API key to a redirect destination.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .expect("a reqwest client with no TLS provider to configure");
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
        }
    }

    /// The settings when they are switched on and usable, else `None`.
    ///
    /// A populated key alone activates nothing: `enabled` must be set too.
    pub fn from_settings(settings: &slackline_config::AiSettings) -> Result<Option<Self>, AiError> {
        if !settings.enabled {
            return Ok(None);
        }
        settings
            .validate()
            .map_err(|error| AiError::Settings(error.to_string()))?;
        Ok(Some(Self::new(
            &settings.base_url,
            settings.api_key.expose(),
            settings.chat_model.trim(),
        )))
    }

    /// Asks for one answer. Each time the model asks for functions, `run` carries them
    /// out and its results are given back, until the model answers or gives up calling.
    pub async fn complete<F, Fut>(
        &self,
        request: &ChatRequest,
        mut run: F,
    ) -> Result<Answer, AiError>
    where
        F: FnMut(Vec<ToolCall>) -> Fut,
        Fut: std::future::Future<Output = Vec<Turn>>,
    {
        let mut messages = request.messages.clone();
        // A model that keeps calling functions is cut off rather than indulged.
        for _ in 0..MAX_ROUNDS {
            let answer = self.once(&messages, &request.tools).await?;
            if answer.tool_calls.is_empty() {
                return Ok(answer);
            }
            messages.push(Turn::Assistant {
                content: answer.content.clone(),
                tool_calls: Some(answer.tool_calls.clone()),
            });
            messages.extend(run(answer.tool_calls).await);
        }
        Err(AiError::TooManyCalls)
    }

    /// One round trip.
    pub(crate) async fn once(&self, messages: &[Turn], tools: &[Tool]) -> Result<Answer, AiError> {
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
        });
        if !tools.is_empty() {
            body["tools"] = serde_json::to_value(tools).map_err(|_| AiError::Request)?;
            body["tool_choice"] = serde_json::Value::String("auto".into());
        }
        let request = self
            .http
            .post(format!("{}/chat/completions", self.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .bearer_auth(&self.api_key);
        let response = request
            .body(serde_json::to_vec(&body).map_err(|_| AiError::Request)?)
            .send()
            .await;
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
            // The body is not read into the error: it may echo the request.
            return Err(AiError::Status(status));
        }
        let bytes = read_bounded(response, MAX_RESPONSE_BYTES).await?;
        let completion: Completion =
            serde_json::from_slice(&bytes).map_err(|_| AiError::BadAnswer)?;
        let choice = completion.choices.first().ok_or(AiError::NoAnswer)?;
        if let Some(refusal) = choice
            .message
            .refusal
            .as_ref()
            .filter(|r| !r.trim().is_empty())
        {
            return Err(AiError::Refused(refusal.chars().take(200).collect()));
        }
        Ok(Answer {
            content: choice.message.content.clone(),
            tool_calls: choice.message.tool_calls.clone().unwrap_or_default(),
            finish_reason: choice.finish_reason.clone(),
        })
    }
}

pub(crate) async fn read_bounded(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, AiError> {
    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| AiError::Unreachable)?;
        if body.len() + chunk.len() > limit {
            return Err(AiError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Debug, Deserialize)]
struct Completion {
    #[serde(default)]
    choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Message {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
    #[serde(default)]
    refusal: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::testing::serve;
    use super::*;
    use slackline_config::AiSettings;
    use slackline_secrets::SecretString;

    fn answer(text: &str) -> String {
        serde_json::json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]}).to_string()
    }

    fn provider(address: &str) -> Provider {
        Provider::new(address, "sk-test-secret-123", "chat-model")
    }

    #[tokio::test]
    async fn an_answer_is_read_and_the_key_travels_only_in_its_header() {
        let (address, requests) = serve(vec![(200, Vec::new(), answer("Hello"))]).await;
        let reply = provider(&address)
            .complete(&ChatRequest::new("be brief", "hi"), |_| async {
                Vec::new()
            })
            .await
            .unwrap();
        assert_eq!(reply.content.as_deref(), Some("Hello"));
        let request = requests.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /v1/chat/completions HTTP/1.1"),
            "{request}"
        );
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-test-secret-123")
        );
        assert!(request.contains(r#""model":"chat-model""#));
        let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        assert!(
            !body.contains("sk-test-secret"),
            "the key is not in the body"
        );
    }

    #[tokio::test]
    async fn a_function_call_is_run_and_its_result_returns_to_the_model() {
        let call = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_1", "type": "function", "function": {"name": "get_messages", "arguments": "{\"days\":3}"}}
        ]}, "finish_reason": "tool_calls"}]}).to_string();
        let (address, requests) = serve(vec![
            (200, Vec::new(), call),
            (200, Vec::new(), answer("Done")),
        ])
        .await;
        let tools = vec![Tool::function(
            "get_messages",
            "reads",
            serde_json::json!({}),
        )];
        let request = ChatRequest::new("be brief", "hi").with_tools(tools);
        let reply = provider(&address)
            .complete(&request, |calls| async move {
                assert_eq!(calls[0].function.name, "get_messages");
                vec![Turn::tool_result("call_1", "three messages")]
            })
            .await
            .unwrap();
        assert_eq!(reply.content.as_deref(), Some("Done"));
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let second = requests[1].split("\r\n\r\n").nth(1).unwrap();
        // Field order is the writer's choice; each part must be there.
        for part in [
            r#""role":"tool""#,
            r#""tool_call_id":"call_1""#,
            r#""content":"three messages""#,
        ] {
            assert!(second.contains(part), "{second} lacks {part}");
        }
    }

    #[tokio::test]
    async fn refusals_redirects_and_oversized_answers_are_reported_without_their_bodies() {
        let (address, _) = serve(vec![
            (401, Vec::new(), "the key sk-test-secret-123 is wrong".to_string()),
            (302, vec![("Location", "https://elsewhere.test/".to_string())], String::new()),
            (500, Vec::new(), "down".to_string()),
            (200, Vec::new(), "x".repeat(MAX_RESPONSE_BYTES + 1)),
            (200, Vec::new(), "not json".to_string()),
            (200, Vec::new(), serde_json::json!({"choices": []}).to_string()),
            (200, Vec::new(), serde_json::json!({"choices": [{"message": {"refusal": "no"}, "finish_reason": null}]}).to_string()),
            (200, Vec::new(), serde_json::json!({"choices": [{"message": {"content": "   "}, "finish_reason": null}]}).to_string()),
        ])
        .await;
        let provider = provider(&address);
        let request = ChatRequest::new("be brief", "hi");
        let mut found = Vec::new();
        for round in 0..8 {
            let answer = provider.complete(&request, |_| async { Vec::new() }).await;
            // A blank answer passes the provider and is caught where its text is read.
            let error = if round == 7 {
                crate::text_of(answer.unwrap()).unwrap_err()
            } else {
                answer.unwrap_err()
            };
            assert!(!error.to_string().contains("sk-test-secret"), "{error}");
            assert!(!error.to_string().contains("elsewhere"), "{error}");
            found.push(error);
        }
        // An empty answer surfaces through the plain-text reader.
        assert!(matches!(found[0], AiError::Status(401)));
        assert!(
            matches!(found[1], AiError::Status(302)),
            "a redirect is not followed"
        );
        assert!(matches!(found[2], AiError::Status(500)));
        assert!(matches!(found[3], AiError::TooLarge));
        assert!(matches!(found[4], AiError::BadAnswer));
        assert!(matches!(found[5], AiError::NoAnswer));
        assert!(matches!(found[6], AiError::Refused(_)));
    }

    #[test]
    fn settings_decide_whether_a_provider_exists() {
        let mut settings = AiSettings {
            base_url: "https://api.example.test/v1".to_string(),
            chat_model: "chat".to_string(),
            api_key: SecretString::new("sk-test-secret-123"),
            ..AiSettings::default()
        };
        // A populated key alone activates nothing.
        assert!(Provider::from_settings(&settings).unwrap().is_none());
        settings.enabled = true;
        let provider = Provider::from_settings(&settings)
            .unwrap()
            .expect("enabled and valid");
        assert_eq!(provider.model, "chat");
        assert!(!format!("{provider:?}").contains("sk-test-secret"));
        settings.base_url = "http://remote.example.test/v1".to_string();
        assert!(matches!(
            Provider::from_settings(&settings),
            Err(AiError::Settings(_))
        ));
    }
}

/// A provider that answers from a list, for the tests of this crate.
#[cfg(test)]
pub(crate) mod testing {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A canned answer: status, headers, body.
    pub type Canned = (u16, Vec<(&'static str, String)>, String);

    /// Answers each connection with the next entry, and records the requests.
    pub async fn serve(
        responses: Vec<Canned>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!(
            "http://127.0.0.1:{}/v1",
            listener.local_addr().unwrap().port()
        );
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&requests);
        tokio::spawn(async move {
            for (status, headers, body) in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                // Read the headers, then the body length they announce.
                let content_length = loop {
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        break 0;
                    }
                    bytes.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    if let Some(head) = text.split("\r\n\r\n").next()
                        && let Some(length) = head.to_lowercase().split("content-length: ").nth(1)
                    {
                        if let Ok(length) = length.trim().parse::<usize>() {
                            break length;
                        }
                    }
                };
                while bytes.len() < content_length + 4 {
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..read]);
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&bytes).to_string());
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
            }
        });
        (address, requests)
    }
}
