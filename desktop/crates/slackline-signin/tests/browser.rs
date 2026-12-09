//! Sign-in with a real browser, when one is installed: the session is read through
//! the debugger from pages that never leave the machine. Every request a page
//! makes is answered here, so nothing reaches Slack.
//!
//! `SLACKLINE_TEST_BROWSER` names the browser's executable; otherwise the first
//! installed one is used, and the tests are skipped when there is none.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use slackline_signin::{Options, SignIn, SignInError, cdp::Cdp, find_browser};

const LOGIN_PAGE: &str = "<html><title>Sign-in fixture</title></html>";
const WORKSPACE_PAGE: &str = "<html><title>Workspace fixture</title><script>localStorage.setItem('localConfig_v2',JSON.stringify({teams:{TOTHER:{token:'xoxc-wrong-workspace'},TTEST:{token:'xoxc-browser-fixture'}}}));</script></html>";

/// Base64 of a short ASCII text, as the debugger takes its bodies.
fn base64(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let bytes = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn header(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

/// Answers every request the pages make as the sign-in flow would, and opens the
/// first page once its requests are certain to be answered.
struct Fixture {
    sessions: HashSet<String>,
    start: String,
    opened: bool,
}

impl Fixture {
    fn new(start: &str) -> Self {
        Self {
            sessions: HashSet::new(),
            start: start.to_string(),
            opened: false,
        }
    }

    fn answer(&mut self, cdp: &mut Cdp) {
        let targets = cdp
            .call(None, "Target.getTargets", json!({}))
            .unwrap_or_default();
        let pages = targets["targetInfos"]
            .as_array()
            .map(|infos| {
                infos
                    .iter()
                    .filter(|info| info["type"] == "page")
                    .filter_map(|info| info["targetId"].as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for target in pages {
            if self.sessions.contains(&target) {
                continue;
            }
            let Ok(answer) = cdp.call(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
            ) else {
                continue;
            };
            let Some(session) = answer["sessionId"].as_str() else {
                continue;
            };
            let session = session.to_string();
            cdp.call(
                Some(&session),
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
            )
            .expect("requests are intercepted");
            if !self.opened {
                // The tab is blank so far, so its first request follows this moment.
                // The answer waits for that very request, which is held until it is
                // answered below, so it is not waited for.
                let _ = cdp.call(
                    Some(&session),
                    "Page.navigate",
                    json!({ "url": self.start }),
                );
                self.opened = true;
            }
            self.sessions.insert(session);
        }
        let paused: Vec<(String, Value, String)> = cdp
            .events()
            .iter()
            .filter(|event| event["method"] == "Fetch.requestPaused")
            .filter_map(|event| {
                Some((
                    event["sessionId"].as_str()?.to_string(),
                    event["params"]["requestId"].clone(),
                    event["params"]["request"]["url"].as_str()?.to_string(),
                ))
            })
            .collect();
        for (session, request, url) in paused {
            // The sign-in redirects to the workspace, whose page sets the session
            // cookie and keeps the workspace's token.
            let (status, mut headers, body) = if url.contains("/redirect") {
                (
                    302,
                    vec![header(
                        "Location",
                        "https://app.slack.com/client/TTEST/CTEST",
                    )],
                    "",
                )
            } else if url.contains("/client/") {
                (
                    200,
                    vec![
                        header(
                            "Set-Cookie",
                            "d=xoxd-browser-fixture%2Fencoded%3D; Domain=.slack.com; Path=/; Secure; HttpOnly; SameSite=Lax",
                        ),
                        header("Content-Type", "text/html; charset=utf-8"),
                    ],
                    WORKSPACE_PAGE,
                )
            } else {
                (
                    200,
                    vec![header("Content-Type", "text/html; charset=utf-8")],
                    LOGIN_PAGE,
                )
            };
            if status == 302 {
                headers.retain(|value| value["name"] == "Location");
            }
            let _ = cdp.call(
                Some(&session),
                "Fetch.fulfillRequest",
                json!({
                    "requestId": request,
                    "responseCode": status,
                    "responseHeaders": headers,
                    "body": base64(body),
                }),
            );
        }
    }
}

/// A headless sign-in, or `None` where no browser can be started.
fn open() -> Option<(SignIn, Duration)> {
    let executable = match std::env::var_os("SLACKLINE_TEST_BROWSER") {
        Some(named) => PathBuf::from(named),
        None => match find_browser(None) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("skipping: no browser to test with ({error})");
                return None;
            }
        },
    };
    let options = Options {
        browser: Some(executable),
        headless: true,
        timeout: Duration::from_secs(40),
        ..Options::default()
    };
    match SignIn::open(&options) {
        Ok(sign_in) => Some((sign_in, Duration::from_secs(25))),
        Err(error) => {
            eprintln!("skipping: the browser did not start ({error})");
            None
        }
    }
}

#[test]
fn the_session_is_captured_once_the_sign_in_reaches_the_workspace() {
    let Some((mut sign_in, limit)) = open() else {
        return;
    };
    sign_in.open_page("about:blank").expect("a tab opens");
    let mut fixture = Fixture::new("https://identity.example.test/redirect");
    let captured = sign_in
        .wait(limit, |cdp| fixture.answer(cdp))
        .expect("the session is captured");
    assert_eq!(captured.team, "TTEST");
    // The token is the one of the page's workspace, not of another one kept beside it.
    assert_eq!(captured.session.token(), "xoxc-browser-fixture");
    // The cookie stays as it was set: it is not decoded and encoded again.
    assert_eq!(
        captured.session.cookie(),
        "xoxd-browser-fixture%2Fencoded%3D"
    );
}

#[test]
fn a_page_that_only_looks_like_slack_is_never_a_session() {
    let Some((mut sign_in, _limit)) = open() else {
        return;
    };
    sign_in.open_page("about:blank").expect("a tab opens");
    let mut fixture = Fixture::new("https://slack.com.attacker.test/client/TTEST/CTEST");
    let error = sign_in
        .wait(Duration::from_secs(4), |cdp| fixture.answer(cdp))
        .expect_err("a look-alike page holds no session");
    assert_eq!(error, SignInError::TimedOut);
}
