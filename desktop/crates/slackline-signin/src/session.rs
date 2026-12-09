//! What counts as a signed-in Slack page, and the session taken from it.

use serde_json::Value;
use slackline_secrets::Session;

use crate::Captured;

/// Read in the page, on Slack's own origin only.
///
/// One workspace is answered, never a token of another one from an account with
/// several. The origin is checked in the page as well as here, as a tab may
/// travel between being found and being read.
pub const SNAPSHOT: &str = r#"(() => {
    if (location.protocol !== 'https:' || !(location.hostname === 'slack.com' || location.hostname.endsWith('.slack.com'))) return null;
    const match = location.pathname.match(/^\/client\/(T[A-Z0-9]+)(?:\/|$)/);
    if (!match) return null;
    try {
        const config = JSON.parse(localStorage.getItem('localConfig_v2') || '{}');
        const token = config.teams?.[match[1]]?.token;
        if (typeof token !== 'string' || !token.startsWith('xoxc-')) return null;
        return {url: location.origin + location.pathname, team: match[1], token};
    } catch (_) { return null; }
})()"#;

/// What a Slack page says about its session. Its token is a credential: it is
/// not printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub url: String,
    pub team: String,
    token: String,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("url", &self.url)
            .field("team", &self.team)
            .field("token", &"[redacted]")
            .finish()
    }
}

/// The workspace of a workspace client page's address, or empty.
///
/// Only `https`, on `slack.com` or beneath it, with port 443 or none, and a path
/// that opens a workspace client: `/client/T…`.
pub fn workspace_id(address: &str) -> String {
    let (authority, path) = address
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
        .map(|(authority, path)| (authority, format!("/{path}")))
        .unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return String::new();
    }
    let host = match authority.rsplit_once(':') {
        Some((host, "443")) => Some(host),
        Some(_) => None,
        None => Some(authority),
    };
    let Some(host) = host else {
        return String::new();
    };
    let host = host.to_ascii_lowercase();
    if host != "slack.com" && !host.ends_with(".slack.com") {
        return String::new();
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let team = path
        .strip_prefix("/client/")
        .map(|rest| rest.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    let id = team.strip_prefix('T').unwrap_or_default();
    let id_ok = (1..=16).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
    if id_ok {
        team.to_string()
    } else {
        String::new()
    }
}

impl Snapshot {
    /// Reads one from the page's answer.
    pub fn parse(value: &Value) -> Option<Self> {
        let url = value["url"].as_str()?.to_string();
        let team = value["team"].as_str()?.to_string();
        let token = value["token"].as_str()?.to_string();
        (token.starts_with("xoxc-") && team.starts_with('T')).then_some(Self { url, team, token })
    }
}

/// The session of a page and its cookies, when both belong to one workspace.
///
/// The cookie must be Slack's `d`, set for all of `slack.com`, and marked secure.
pub fn credentials(snapshot: &Snapshot, cookies: &Value) -> Option<Captured> {
    // The page must be the workspace it says it is, on Slack's own origin.
    if workspace_id(&snapshot.url) != snapshot.team || snapshot.team.is_empty() {
        return None;
    }
    let cookies = cookies.as_array()?;
    for cookie in cookies {
        let value = cookie["value"].as_str()?;
        let domain = cookie["domain"].as_str()?;
        let name_ok = cookie["name"] == "d";
        let domain_ok = matches!(domain, ".slack.com" | "slack.com");
        let secure = cookie["secure"].as_bool() == Some(true);
        if name_ok && domain_ok && secure {
            return Some(Captured {
                session: Session::new(&snapshot.token, value).ok()?,
                team: snapshot.team.clone(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, team: &str, token: &str) -> Snapshot {
        Snapshot::parse(&serde_json::json!({ "url": url, "team": team, "token": token })).unwrap()
    }

    #[test]
    fn only_a_workspace_client_page_on_slack_counts() {
        assert_eq!(
            workspace_id("https://app.slack.com/client/T123/C456"),
            "T123"
        );
        assert_eq!(workspace_id("https://slack.com/client/T1"), "T1");
        for other in [
            "http://app.slack.com/client/T123",
            "https://app.slack.com/client/t123",
            "https://app.slack.com:8443/client/T123",
            "https://slack.com.evil.test/client/T123",
            "https://user@app.slack.com/client/T123",
            "https://app.slack.com/signin",
            "ftp://app.slack.com/client/T123",
        ] {
            assert_eq!(workspace_id(other), "", "{other}");
        }
    }

    #[test]
    fn the_page_must_be_its_workspace() {
        let cookie = serde_json::json!([{ "name": "d", "domain": ".slack.com", "value": "xoxd-1", "secure": true }]);
        let good = page("https://app.slack.com/client/T123", "T123", "xoxc-1");
        assert!(credentials(&good, &cookie).is_some());
        // A token of another workspace than the page shows is refused.
        let elsewhere = page("https://app.slack.com/client/T999", "T123", "xoxc-1");
        assert!(credentials(&elsewhere, &cookie).is_none());
        // A cookie for another site, or one sent in the clear, is refused.
        for bad in [
            serde_json::json!([{ "name": "d", "domain": "evil.test", "value": "xoxd-1", "secure": true }]),
            serde_json::json!([{ "name": "d", "domain": ".slack.com", "value": "xoxd-1", "secure": false }]),
            serde_json::json!([{ "name": "other", "domain": ".slack.com", "value": "xoxd-1", "secure": true }]),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            assert!(credentials(&good, &bad).is_none());
        }
        assert!(Snapshot::parse(&serde_json::json!({ "url": "https://app.slack.com/client/T123", "team": "T123", "token": "xoxs-1" })).is_none());
        assert!(Snapshot::parse(&Value::Null).is_none());
    }

    #[test]
    fn the_page_and_its_cookie_are_shown_nowhere() {
        let good = page(
            "https://app.slack.com/client/T123",
            "T123",
            "xoxc-very-secret",
        );
        assert!(
            !format!("{good:?}").contains("very-secret"),
            "the token is not printed"
        );
        let captured = credentials(
            &good,
            &serde_json::json!([{ "name": "d", "domain": ".slack.com", "value": "xoxd-cookie", "secure": true }]),
        )
        .unwrap();
        assert_eq!(captured.team, "T123");
        assert_eq!(captured.session.token(), "xoxc-very-secret");
        assert_eq!(captured.session.cookie(), "xoxd-cookie");
    }
}
