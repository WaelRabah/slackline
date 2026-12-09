//! Slack sign-in through a browser: the user signs in to Slack in a window with a
//! temporary profile, and the session is read through the browser's debugger.
//!
//! Nothing is read from the browser the user browses with: its profiles, cookie
//! stores and passwords stay untouched. The browser that opens has a profile of
//! its own, which is deleted afterwards.
//!
//! The session is taken only from a page that is on Slack's own `https` origin,
//! on a workspace client page, whose public token says `xoxc-`. The cookie that
//! belongs to it, `d`, is readable through the debugger alone, as pages cannot
//! read it themselves.

mod browser;
pub mod cdp;
mod session;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use browser::{Browser, Launched};
pub use session::Snapshot;

use slackline_secrets::Session;

/// How long the user has to sign in, unless told otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60 * 10);

/// How often the open pages are looked at.
const POLL: Duration = Duration::from_millis(500);

/// What the sign-in opens and waits for.
#[derive(Debug, Clone)]
pub struct Options {
    /// The browser's executable. The first installed one is used otherwise.
    pub browser: Option<PathBuf>,
    /// A workspace name or `https://name.slack.com`; empty for Slack's sign-in page.
    pub workspace: String,
    pub timeout: Duration,
    /// Open no window. For machines without a screen, such as the test runner's.
    pub headless: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            browser: None,
            workspace: String::new(),
            timeout: DEFAULT_TIMEOUT,
            headless: false,
        }
    }
}

/// The browser sign-in would open: the one named, else the first installed one.
pub fn find_browser(explicit: Option<&Path>) -> Result<PathBuf, SignInError> {
    browser::find(explicit, &home()).map(|(path, _)| path)
}

/// A session that was captured, with the workspace it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub session: Session,
    /// The workspace's id, as `T…`.
    pub team: String,
}

/// Why sign-in did not finish. The messages are fixed: they never hold page
/// content, addresses or session values.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignInError {
    #[error("workspace must be a Slack workspace name or https://name.slack.com")]
    Workspace,
    #[error("cannot find the selected browser executable; use --browser with its executable path")]
    BrowserPath,
    #[error(
        "browser login needs Chrome, Chromium, Brave, or Edge; install one, use --browser, or use auth login --manual"
    )]
    NoBrowser,
    #[error("login timeout must be positive")]
    Timeout,
    #[error("could not open the browser; try auth login --manual")]
    Launch,
    #[error("could not open Slack sign-in; try auth login --manual")]
    Navigate,
    #[error("login browser has no open tabs")]
    NoTabs,
    #[error("browser closed before a Slack session was captured; retry or use auth login --manual")]
    Closed,
    #[error(
        "browser login timed out; finish signing in and open the workspace in Slack's web client, or use auth login --manual"
    )]
    TimedOut,
}

/// The page sign-in opens: a workspace's own sign-in page, or Slack's.
pub fn sign_in_url(workspace: &str) -> Result<String, SignInError> {
    let workspace = workspace.trim().to_lowercase();
    if workspace.is_empty() {
        return Ok("https://slack.com/signin".to_string());
    }
    let workspace = if workspace.starts_with("https://") || workspace.ends_with(".slack.com") {
        let address = workspace
            .strip_prefix("https://")
            .map(|rest| format!("https://{rest}"))
            .unwrap_or_else(|| format!("https://{workspace}"))
            .strip_prefix("https://")
            .unwrap_or_default()
            .to_string();
        // Only the host may be given: nothing before it, after it, or in it.
        let (host, rest) = address.split_once('/').unwrap_or((&address, ""));
        if host.contains('@')
            || host.contains(':')
            || !host.ends_with(".slack.com")
            || !(rest.is_empty() || rest == "/")
        {
            return Err(SignInError::Workspace);
        }
        host.strip_suffix(".slack.com")
            .unwrap_or_default()
            .to_string()
    } else {
        workspace
    };
    if is_slug(&workspace) {
        Ok(format!("https://{workspace}.slack.com/"))
    } else {
        Err(SignInError::Workspace)
    }
}

/// A workspace name: lowercase letters, digits and single-use hyphens, starting
/// and ending with a letter or digit.
fn is_slug(workspace: &str) -> bool {
    let bytes = workspace.as_bytes();
    (1..=79).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// Where the user's home is.
fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// A browser that is open for sign-in, with its debugger.
pub struct SignIn {
    running: Launched,
    cdp: cdp::Cdp,
}

impl SignIn {
    /// Starts the browser and connects to its debugger.
    pub fn open(options: &Options) -> Result<Self, SignInError> {
        if options.timeout.is_zero() {
            return Err(SignInError::Timeout);
        }
        let (executable, _) = browser::find(options.browser.as_deref(), &home())?;
        let running = Launched::start(&executable, options.headless)?;
        let cdp = running.connect().map_err(|_| SignInError::Launch)?;
        Ok(Self { running, cdp })
    }

    /// Opens a page in a new tab. It starts loading at once: sign-in and SSO pages
    /// may take as long as they like.
    pub fn open_page(&mut self, url: &str) -> Result<(), SignInError> {
        self.cdp
            .call(
                None,
                "Target.createTarget",
                serde_json::json!({ "url": url }),
            )
            .map(|_| ())
            .map_err(|_| SignInError::Navigate)
    }

    /// Waits for a Slack session to be signed in to, up to `timeout`.
    ///
    /// `after_each_look` sees the connection after every look at the open pages.
    pub fn wait(
        &mut self,
        timeout: Duration,
        mut after_each_look: impl FnMut(&mut cdp::Cdp),
    ) -> Result<Captured, SignInError> {
        let deadline = Instant::now() + timeout;
        let mut attached: std::collections::HashMap<String, String> = Default::default();
        loop {
            let pages: Vec<(String, String)> =
                match self
                    .cdp
                    .call(None, "Target.getTargets", serde_json::json!({}))
                {
                    Ok(targets) => targets["targetInfos"]
                        .as_array()
                        .map(|infos| {
                            infos
                                .iter()
                                .filter(|info| info["type"] == "page")
                                .filter_map(|info| {
                                    Some((
                                        info["targetId"].as_str()?.to_string(),
                                        info["url"].as_str()?.to_string(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    Err(_) => return Err(SignInError::Closed),
                };
            if pages.is_empty() {
                return Err(SignInError::NoTabs);
            }
            let present: std::collections::HashSet<&str> =
                pages.iter().map(|(id, _)| id.as_str()).collect();
            attached.retain(|id, _| present.contains(id.as_str()));
            for (target, url) in &pages {
                // A page that is not on a workspace client has nothing to read.
                if session::workspace_id(url).is_empty() {
                    continue;
                }
                let session_id = match attached.get(target) {
                    Some(session) => session.clone(),
                    None => {
                        let answer = self.cdp.call(
                            None,
                            "Target.attachToTarget",
                            serde_json::json!({ "targetId": target, "flatten": true }),
                        );
                        let Some(session) = answer
                            .ok()
                            .and_then(|answer| answer["sessionId"].as_str().map(str::to_string))
                        else {
                            continue;
                        };
                        attached.insert(target.clone(), session.clone());
                        session
                    }
                };
                let Ok(evaluation) = self.cdp.call(
                    Some(&session_id),
                    "Runtime.evaluate",
                    serde_json::json!({ "expression": session::SNAPSHOT, "returnByValue": true }),
                ) else {
                    continue;
                };
                let Some(snapshot) = session::Snapshot::parse(&evaluation["result"]["value"])
                else {
                    continue;
                };
                let Ok(cookies) = self.cdp.call(
                    Some(&session_id),
                    "Network.getCookies",
                    serde_json::json!({ "urls": ["https://slack.com/api/"] }),
                ) else {
                    continue;
                };
                if let Some(captured) = session::credentials(&snapshot, &cookies["cookies"]) {
                    return Ok(captured);
                }
            }
            if Instant::now() >= deadline {
                return Err(SignInError::TimedOut);
            }
            after_each_look(&mut self.cdp);
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for SignIn {
    /// The browser and its profile go when sign-in does.
    fn drop(&mut self) {
        self.running.close();
    }
}

/// Opens the sign-in page and waits, up to the options' timeout, for a Slack
/// session to be signed in to. The browser closes before returning.
pub fn capture(options: &Options) -> Result<Captured, SignInError> {
    let start_url = sign_in_url(&options.workspace)?;
    let timeout = options.timeout;
    let mut sign_in = SignIn::open(options)?;
    sign_in.open_page(&start_url)?;
    let captured = sign_in.wait(timeout, |_| {});
    sign_in.running.close();
    captured
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_page_follows_the_workspace() {
        assert_eq!(sign_in_url(""), Ok("https://slack.com/signin".to_string()));
        assert_eq!(
            sign_in_url(" Acme "),
            Ok("https://acme.slack.com/".to_string())
        );
        assert_eq!(
            sign_in_url("https://acme.slack.com"),
            Ok("https://acme.slack.com/".to_string())
        );
        assert_eq!(
            sign_in_url("acme.slack.com"),
            Ok("https://acme.slack.com/".to_string())
        );
        for wrong in [
            "https://acme.slack.com/other",
            "https://acme.slack.com?x=1",
            "https://user@acme.slack.com",
            "https://acme.slack.com:8443",
            "https://acme.example.com",
            "a_cup",
            "-acme",
            "acme-",
            "acme!",
            "https://acme.slack.com.evil.test",
            "https://slack.com",
        ] {
            assert_eq!(sign_in_url(wrong), Err(SignInError::Workspace), "{wrong}");
        }
        assert!(is_slug(&format!("a{}", "1".repeat(78))));
        assert!(!is_slug(&format!("a{}", "1".repeat(79))));
        assert!(is_slug("9"));
    }

    #[test]
    fn a_zero_timeout_is_refused_before_anything_opens() {
        let options = Options {
            timeout: Duration::ZERO,
            ..Options::default()
        };
        assert_eq!(capture(&options).unwrap_err(), SignInError::Timeout);
        assert!(sign_in_url("no way").is_err());
    }
}
