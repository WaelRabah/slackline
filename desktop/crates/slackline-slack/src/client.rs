//! HTTP calls against Slack's web API.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE, USER_AGENT};
use reqwest::redirect::Policy;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use slackline_secrets::Session;

use crate::wire::*;
use crate::{MAX_RESPONSE_BYTES, SlackError};

const USER_AGENT_VALUE: &str = "slackline-daemon/0.1";
const TIMEOUT: Duration = Duration::from_secs(30);
const COOLDOWN_CAP: Duration = Duration::from_secs(24 * 60 * 60);

/// A client for one signed-in workspace. Cheap to clone.
#[derive(Clone)]
pub struct SlackClient {
    session: Session,
    http: reqwest::Client,
    pub(crate) base_url: String,
    /// When requests may resume after a `Retry-After`.
    cooldown: std::sync::Arc<Mutex<Instant>>,
}

impl std::fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackClient").finish_non_exhaustive()
    }
}

impl SlackClient {
    pub fn new(session: Session) -> Self {
        Self::with_base_url(session, "https://slack.com/api/")
    }

    /// Talks to another API base. For local test fixtures only.
    pub fn with_base_url(session: Session, base_url: &str) -> Self {
        let http = reqwest::Client::builder()
            // Never forward the cookie or token to a redirect destination.
            .redirect(Policy::none())
            .timeout(TIMEOUT)
            .build()
            .expect("a reqwest client with no TLS provider to configure");
        Self {
            session,
            http,
            base_url: base_url.to_string(),
            cooldown: std::sync::Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The base URL, without credentials. Tests and logs use it.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn cooldown_left(&self) -> Duration {
        self.cooldown
            .lock()
            .map(|until| until.saturating_duration_since(Instant::now()))
            .unwrap_or_default()
    }

    /// Calls one API method. The token is in the body; the cookie is one header.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<T, SlackError> {
        let wait = self.cooldown_left();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let mut form = String::from("token=");
        form.push_str(&form_encode(self.session.token()));
        for (name, value) in params {
            form.push('&');
            form.push_str(&form_encode(name));
            form.push('=');
            form.push_str(&form_encode(value));
        }
        let request = self
            .http
            .post(format!("{}{method}", self.base_url))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, USER_AGENT_VALUE)
            .header(COOKIE, self.session.cookie_header().as_str())
            .body(form);
        let response = tokio::time::timeout(TIMEOUT, request.send()).await;
        let response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => return Err(SlackError::Transport),
            Err(_) => return Err(SlackError::Timeout),
        };
        if response.status().as_u16() == 429 {
            let seconds = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|seconds| (1..=86_400).contains(seconds))
                .unwrap_or(60);
            let retry_after = Duration::from_secs(seconds).min(COOLDOWN_CAP);
            if let Ok(mut until) = self.cooldown.lock() {
                *until = Instant::now() + retry_after;
            }
            return Err(SlackError::RateLimited { retry_after });
        }
        let status = response.status().as_u16();
        if status != 200 {
            return Err(SlackError::Http {
                method: method.to_string(),
                status,
            });
        }
        let value = read_json(response).await?;
        let envelope: Envelope = serde_json::from_value(value).map_err(|_| SlackError::Decode)?;
        if !envelope.ok {
            let mut code = envelope
                .error
                .unwrap_or_else(|| "request_failed".to_string());
            let clean = !code.is_empty()
                && code.len() <= 80
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                && code.as_bytes()[0].is_ascii_lowercase();
            if !clean || code.contains(self.session.token()) || code.contains(self.session.cookie())
            {
                code = "request_failed".to_string();
            }
            return Err(SlackError::Api {
                method: method.to_string(),
                code,
            });
        }
        serde_json::from_value(envelope.body).map_err(|_| SlackError::Decode)
    }

    /// Follows a cursor until it ends, collecting `list` from every page.
    /// Downloads a file or preview from Slack's own file hosts, with the session.
    ///
    /// Anything on another host is refused, so the cookie never travels elsewhere.
    pub async fn fetch(&self, url: &str) -> Result<(Vec<u8>, Option<String>), SlackError> {
        if !is_file_host(url) {
            return Err(SlackError::NotAFileHost);
        }
        let request = self
            .http
            .get(url)
            .header(USER_AGENT, USER_AGENT_VALUE)
            .header(COOKIE, self.session.cookie_header().as_str());
        let response = tokio::time::timeout(TIMEOUT, request.send()).await;
        let response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => return Err(SlackError::Transport),
            Err(_) => return Err(SlackError::Timeout),
        };
        let status = response.status().as_u16();
        if status != 200 {
            return Err(SlackError::Http {
                method: "file".to_string(),
                status,
            });
        }
        let mime = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            });
        let mut stream = response.bytes_stream();
        let mut body = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| SlackError::Transport)?;
            if body.len() + chunk.len() > crate::MAX_DOWNLOAD_BYTES {
                return Err(SlackError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((body, mime.filter(|mime| !mime.is_empty())))
    }

    async fn paged(
        &self,
        method: &str,
        list: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<serde_json::Value>, SlackError> {
        let mut items = Vec::new();
        let mut cursor = String::new();
        let mut seen: Vec<String> = Vec::new();
        loop {
            let mut page_params: Vec<(&str, &str)> = params.to_vec();
            page_params.push(("cursor", cursor.as_str()));
            let mut page: serde_json::Map<String, serde_json::Value> =
                self.call(method, &page_params).await?;
            items.extend(
                page.remove(list)
                    .and_then(|value| value.as_array().cloned())
                    .unwrap_or_default(),
            );
            cursor = page["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string();
            if cursor.is_empty() {
                return Ok(items);
            }
            if seen.contains(&cursor) {
                return Err(SlackError::Api {
                    method: method.to_string(),
                    code: "repeated_cursor".to_string(),
                });
            }
            seen.push(cursor.clone());
        }
    }

    pub async fn auth_test(&self) -> Result<AuthTest, SlackError> {
        self.call("auth.test", &[]).await
    }

    pub async fn conversations(&self) -> Result<Vec<Conversation>, SlackError> {
        let items = self
            .paged(
                "users.conversations",
                "channels",
                &[
                    ("types", "public_channel,private_channel,im,mpim"),
                    ("exclude_archived", "true"),
                    ("limit", "200"),
                ],
            )
            .await?;
        serde_json::from_value(serde_json::Value::Array(items)).map_err(|_| SlackError::Decode)
    }

    pub async fn users(&self) -> Result<Vec<User>, SlackError> {
        let items = self
            .paged("users.list", "members", &[("limit", "200")])
            .await?;
        serde_json::from_value(serde_json::Value::Array(items)).map_err(|_| SlackError::Decode)
    }

    /// One page of a conversation's messages, newest first.
    pub async fn history_page(
        &self,
        channel: &str,
        latest: Option<&str>,
        oldest: Option<&str>,
        inclusive: bool,
        cursor: &str,
    ) -> Result<History, SlackError> {
        let mut params = vec![("channel", channel), ("limit", "200"), ("cursor", cursor)];
        if let Some(latest) = latest {
            params.push(("latest", latest));
        }
        if let Some(oldest) = oldest {
            params.push(("oldest", oldest));
        }
        if inclusive {
            params.push(("inclusive", "true"));
        }
        self.call("conversations.history", &params).await
    }

    /// One page of a thread: its first item and replies, newest first. Only replies
    /// older than `latest` are included when it is given.
    pub async fn replies_page(
        &self,
        channel: &str,
        thread: &str,
        latest: Option<&str>,
        cursor: &str,
    ) -> Result<History, SlackError> {
        let mut params = vec![
            ("channel", channel),
            ("ts", thread),
            ("limit", "200"),
            ("cursor", cursor),
        ];
        if let Some(latest) = latest {
            params.push(("latest", latest));
        }
        self.call("conversations.replies", &params).await
    }

    /// Posts a message or a thread reply. Never retried: an ambiguous failure may
    /// already have reached Slack, and a retry could post twice.
    pub async fn send(
        &self,
        channel: &str,
        thread: Option<&str>,
        text: &str,
    ) -> Result<Message, SlackError> {
        if text.trim().is_empty() {
            return Err(SlackError::EmptyMessage);
        }
        let mut params = vec![
            ("channel", channel),
            ("text", text),
            ("unfurl_links", "false"),
            ("unfurl_media", "false"),
        ];
        if let Some(thread) = thread {
            params.push(("thread_ts", thread));
        }
        let mut result: Message = self.call("chat.postMessage", &params).await?;
        if result.ts.is_empty() {
            return Err(SlackError::Decode);
        }
        result.channel = channel.to_string();
        if result.text.is_empty() {
            result.text = text.to_string();
        }
        if let Some(thread) = thread {
            result.thread_ts = thread.to_string();
        }
        Ok(result)
    }

    /// Marks a conversation read through `ts`.
    pub async fn mark(&self, channel: &str, ts: &str) -> Result<(), SlackError> {
        let _: serde_json::Value = self
            .call("conversations.mark", &[("channel", channel), ("ts", ts)])
            .await?;
        Ok(())
    }

    /// Marks one thread read through `ts`.
    pub async fn mark_thread(
        &self,
        channel: &str,
        thread: &str,
        ts: &str,
    ) -> Result<(), SlackError> {
        let _: serde_json::Value = self
            .call(
                "subscriptions.thread.mark",
                &[("channel", channel), ("thread_ts", thread), ("ts", ts)],
            )
            .await?;
        Ok(())
    }

    /// Counts channel-level messages by others in `(after, through]`.
    ///
    /// The scan is bounded; `exact` is false when the backlog may be larger.
    pub async fn count_unread(
        &self,
        channel: &str,
        after: Option<&str>,
        through: Option<&str>,
        except_user: &str,
    ) -> Result<(u32, bool), SlackError> {
        let mut count: u32 = 0;
        let mut cursor = String::new();
        let mut seen_cursors: Vec<String> = Vec::new();
        let mut seen_messages: std::collections::HashSet<String> = std::collections::HashSet::new();
        // Bound the scan: a large backlog is reported as a lower bound.
        for _ in 0..5 {
            let page = self
                .history_page(channel, through, after, true, &cursor)
                .await?;
            let after_at = after.and_then(crate::parse_ts);
            let through_at = through.and_then(crate::parse_ts);
            for message in &page.messages {
                let Some(at) = crate::parse_ts(&message.ts) else {
                    continue;
                };
                let after_ok = after_at.is_none_or(|after| at > after);
                let through_ok = through_at.is_none_or(|through| at <= through);
                if !after_ok
                    || !through_ok
                    || message.user == except_user
                    || !seen_messages.insert(message.ts.clone())
                {
                    continue;
                }
                count = count.saturating_add(1);
            }
            cursor = page.response_metadata.next_cursor.trim().to_string();
            if cursor.is_empty() {
                return Ok((count, !page.has_more));
            }
            // Slack repeated a page or looped its cursor: stop with a lower bound.
            if seen_cursors.contains(&cursor) {
                return Ok((count, false));
            }
            seen_cursors.push(cursor.clone());
        }
        Ok((count, false))
    }

    pub async fn activity(&self) -> Result<ActivityPage, SlackError> {
        #[derive(Deserialize)]
        struct Counts {
            #[serde(default)]
            channels: Vec<Activity>,
            #[serde(default)]
            groups: Vec<Activity>,
            #[serde(default)]
            ims: Vec<Activity>,
            #[serde(default)]
            mpims: Vec<Activity>,
        }
        let counts: Counts = self.call("client.counts", &[]).await?;
        let mut channels = counts.channels;
        channels.extend(counts.groups);
        channels.extend(counts.ims);
        channels.extend(counts.mpims);
        Ok(ActivityPage { channels })
    }

    /// Sidebar sections, an internal endpoint. Restricted workspaces do not have it.
    pub async fn sections(&self) -> Result<Vec<Section>, SlackError> {
        let items = self
            .paged("users.channelSections.list", "channel_sections", &[])
            .await?;
        serde_json::from_value(serde_json::Value::Array(items)).map_err(|_| SlackError::Decode)
    }

    pub async fn emojis(&self) -> Result<EmojiList, SlackError> {
        self.call("emoji.list", &[]).await
    }

    pub async fn conversation_info(&self, channel: &str) -> Result<Conversation, SlackError> {
        self.call("conversations.info", &[("channel", channel)])
            .await
    }

    /// Opens, or finds, the direct message with a person.
    pub async fn open_direct(&self, user: &str) -> Result<Conversation, SlackError> {
        let mut result: serde_json::Value =
            self.call("conversations.open", &[("users", user)]).await?;
        // The conversation sits under `channel`; return it unwrapped.
        let channel = result
            .get_mut("channel")
            .map(std::mem::take)
            .unwrap_or(result);
        serde_json::from_value(channel).map_err(|_| SlackError::Decode)
    }

    pub async fn reactions(&self, channel: &str, ts: &str) -> Result<Vec<Reaction>, SlackError> {
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            reactions: Vec<Reaction>,
        }
        let list: List = self
            .call(
                "reactions.list",
                &[("channel", channel), ("timestamp", ts), ("full", "true")],
            )
            .await?;
        Ok(list.reactions)
    }

    pub async fn react(
        &self,
        channel: &str,
        ts: &str,
        name: &str,
        remove: bool,
    ) -> Result<(), SlackError> {
        let method = if remove {
            "reactions.remove"
        } else {
            "reactions.add"
        };
        let _: serde_json::Value = self
            .call(
                method,
                &[("channel", channel), ("timestamp", ts), ("name", name)],
            )
            .await?;
        Ok(())
    }

    /// Searches messages written on or after `since` (a `YYYY-MM-DD` date).
    pub async fn search(&self, query: &str, after_date: &str) -> Result<SearchResult, SlackError> {
        let query = format!("{query} after:{after_date}");
        self.call(
            "search.messages",
            &[
                ("query", query.as_str()),
                ("sort", "timestamp"),
                ("sort_dir", "desc"),
                ("count", "100"),
            ],
        )
        .await
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(flatten)]
    body: serde_json::Value,
}

async fn read_json(response: reqwest::Response) -> Result<serde_json::Value, SlackError> {
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| SlackError::Transport)?;
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(SlackError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| SlackError::Decode)
}

/// Only Slack's private file hosts: never the public emoji CDN, never a third party.
fn is_file_host(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme != "https" || rest.contains(['@', '#']) {
        return false;
    }
    let Some(host) = rest.split(['/', '?']).next() else {
        return false;
    };
    let host = host
        .rsplit_once(':')
        .map_or(host, |(host, _)| host)
        .to_ascii_lowercase();
    // The public CDN (slack-edge.com) serves custom emoji to everyone and is
    // deliberately not on this list.
    host == "files.slack.com" || host.ends_with(".slack-files.com")
}

fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use std::sync::Arc;

    const NO_HEADERS: &[(&str, &str)] = &[];

    /// A canned HTTP answer: status, headers and body.
    type Canned = Option<(u16, &'static [(&'static str, &'static str)], String)>;

    /// Answers each connection with the next entry of `responses`, and records what
    /// was requested. A `None` response closes the connection without answering.
    async fn serve(responses: Vec<Canned>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!(
            "http://127.0.0.1:{}/api/",
            listener.local_addr().unwrap().port()
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        tokio::spawn(async move {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    bytes.extend_from_slice(&buffer[..read]);
                    let request = String::from_utf8_lossy(&bytes).to_string();
                    if read == 0 || request.contains("\r\n\r\n") {
                        break;
                    }
                }
                recorded
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&bytes).to_string());
                let Some((status, headers, body)) = response else {
                    continue;
                };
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

    fn client(address: &str) -> SlackClient {
        SlackClient::with_base_url(
            slackline_secrets::Session::new("xoxc-test-token", "d-cookie").unwrap(),
            address,
        )
    }

    #[tokio::test]
    async fn the_token_travels_in_the_body_and_the_cookie_in_one_header() {
        let (address, requests) = serve(vec![Some((
            200,
            NO_HEADERS,
            r#"{"ok":true,"team_id":"T1","team":"Acme"}"#.to_string(),
        ))])
        .await;
        let who = client(&address).auth_test().await.unwrap();
        assert_eq!(who.team_id, "T1");
        let request = requests.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("POST /api/auth.test HTTP/1.1"),
            "{request}"
        );
        assert!(
            request.contains("cookie: d=d-cookie"),
            "the cookie is one header"
        );
        assert!(
            request.ends_with("token=xoxc-test-token"),
            "the token is in the body"
        );
        assert!(
            !request.contains("xoxc-test-token\r\n"),
            "the token is not in a header or a URL"
        );
    }

    #[tokio::test]
    async fn errors_are_bounded_coded_and_never_quote_the_response() {
        struct Case {
            status: u16,
            headers: &'static [(&'static str, &'static str)],
            body: &'static str,
            check: fn(SlackError) -> bool,
        }
        let huge = "x".repeat(MAX_RESPONSE_BYTES + 1);
        let cases = vec![
            Case {
                status: 200,
                headers: &[],
                body: r#"{"ok":false,"error":"invalid_auth"}"#,
                check: |e| e.is_invalid_session(),
            },
            Case {
                status: 200,
                headers: &[],
                body: r#"{"ok":false,"error":"user_not_found"}"#,
                check: |e| matches!(e, SlackError::Api { ref code, .. } if code == "user_not_found"),
            },
            // An error code echoing the token is replaced by a fixed one.
            Case {
                status: 200,
                headers: &[],
                body: r#"{"ok":false,"error":"xoxc-test-token leaked"}"#,
                check: |e| matches!(e, SlackError::Api { ref code, .. } if code == "request_failed"),
            },
            Case {
                status: 302,
                headers: &[("Location", "https://evil.test/")],
                body: "",
                check: |e| matches!(e, SlackError::Http { status: 302, .. }),
            },
            Case {
                status: 500,
                headers: &[],
                body: "<html>down</html>",
                check: |e| matches!(e, SlackError::Http { status: 500, .. }),
            },
            Case {
                status: 200,
                headers: &[],
                body: "not json",
                check: |e| matches!(e, SlackError::Decode),
            },
        ];
        let responses = cases
            .iter()
            .map(|case| Some((case.status, case.headers, case.body.to_string())))
            .chain([Some((200, NO_HEADERS, huge)), None])
            .collect();
        let (address, _) = serve(responses).await;
        let client = client(&address);
        for case in &cases {
            let error = client.auth_test().await.unwrap_err();
            assert!(
                (case.check)(error.clone()),
                "for {} (status {}): {error}",
                case.body,
                case.status
            );
            assert!(!error.to_string().contains("xoxc-test-token"));
            assert!(
                !error.to_string().contains("<html>"),
                "response bodies stay out of errors"
            );
        }
        assert!(matches!(
            client.auth_test().await.unwrap_err(),
            SlackError::TooLarge
        ));
        assert!(matches!(
            client.auth_test().await.unwrap_err(),
            SlackError::Transport
        ));
    }

    /// Waits a real second: virtual time does not drive the HTTP client's own timers.
    #[tokio::test]
    async fn a_rate_limit_pauses_every_later_request() {
        let (address, requests) = serve(vec![
            Some((
                429,
                &[("Retry-After", "1")],
                r#"{"ok":false,"error":"ratelimited"}"#.to_string(),
            )),
            Some((200, NO_HEADERS, r#"{"ok":true,"team_id":"T1"}"#.to_string())),
        ])
        .await;
        let client = client(&address);
        let started = Instant::now();
        let error = client.auth_test().await.unwrap_err();
        assert!(
            matches!(error, SlackError::RateLimited { retry_after } if retry_after == Duration::from_secs(1))
        );
        let left = client.cooldown_left();
        assert!(
            (Duration::from_millis(900)..=Duration::from_secs(1)).contains(&left),
            "{left:?}"
        );
        client.auth_test().await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert!(
            started.elapsed() >= Duration::from_millis(990),
            "the second request waited for Retry-After: {:?}",
            started.elapsed()
        );
        assert!(client.cooldown_left().is_zero());
    }

    #[test]
    fn only_slack_file_hosts_receive_the_cookie() {
        for good in [
            "https://files.slack.com/files-pri/T1-F1/shot.png",
            "https://files.slack.com/files-tmb/T1-F1/shot_360.png",
            "https://uploads.slack-files.com/a.png",
        ] {
            assert!(is_file_host(good), "{good}");
        }
        for bad in [
            "http://files.slack.com/a.png",
            "https://emoji.slack-edge.com/a.png",
            "https://slack-edge.com/a.png",
            "https://slack.com/archives/C1/p1",
            "https://evil.test/a.png",
            "https://files.slack.com.evil.test/a.png",
            "https://user@files.slack.com/a.png",
            "https://img.example.test/x.png",
            "files.slack.com/a.png",
        ] {
            assert!(!is_file_host(bad), "{bad}");
        }
    }

    #[test]
    fn form_values_are_encoded_like_a_browser_would() {
        assert_eq!(form_encode("a b&c=d+e"), "a+b%26c%3Dd%2Be");
        assert_eq!(form_encode("héllo"), "h%C3%A9llo");
        assert_eq!(form_encode("xoxc-123_.*-"), "xoxc-123_.*-");
    }
}
