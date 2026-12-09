//! The Slack web session: an `xoxc` token and the matching `d` cookie.
//!
//! These are the credentials of a signed-in Slack web session, not OAuth app tokens.
//! The rules for a valid pair match the Go client so one login works for both.

use std::fmt;

use zeroize::Zeroizing;

use super::SecretString;

/// A valid Slack session.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Session {
    token: SecretString,
    cookie: SecretString,
}

/// Why a session is unusable. The messages never include the rejected values.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretsError {
    #[error("Slack session token must start with xoxc-; run auth login")]
    InvalidToken,
    #[error("invalid Slack token format")]
    TokenWhitespace,
    #[error("Slack xoxc authentication requires the matching d cookie; run auth login")]
    MissingCookie,
    #[error("provide only the value of Slack's d cookie, not a full Cookie header")]
    InvalidCookie,
}

impl Session {
    /// Validates a token and cookie pair.
    pub fn new(token: &str, cookie: &str) -> Result<Self, SecretsError> {
        let token = token.trim();
        let cookie = cookie.trim();
        let cookie = cookie.strip_prefix("d=").unwrap_or(cookie);
        if !token.starts_with("xoxc-") || token.len() <= 5 {
            return Err(SecretsError::InvalidToken);
        }
        if token.chars().any(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
            return Err(SecretsError::TokenWhitespace);
        }
        // Preserve URL encoding verbatim: decoding and re-encoding can break the cookie.
        if cookie.is_empty() {
            return Err(SecretsError::MissingCookie);
        }
        if cookie
            .chars()
            .any(|c| c <= ' ' || c >= '\u{7f}' || matches!(c, ';' | '"' | '\\' | ','))
        {
            return Err(SecretsError::InvalidCookie);
        }
        Ok(Self {
            token: SecretString::new(token),
            cookie: SecretString::new(cookie),
        })
    }

    pub fn token(&self) -> &str {
        self.token.expose()
    }

    pub fn cookie(&self) -> &str {
        self.cookie.expose()
    }

    /// The `Cookie` header value for Slack requests.
    pub fn cookie_header(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("d={}", self.cookie.expose()))
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Slack session [redacted]")
    }
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Slack session [redacted]")
    }
}

/// Where the session parts may come from, in order of precedence.
///
/// Each part is resolved on its own, so an environment variable can override the
/// cookie while the token still comes from the Keychain.
#[derive(Debug, Clone, Default)]
pub struct SessionParts {
    /// `SLACK_TOKEN`; `Some("")` means explicitly empty.
    pub env_token: Option<String>,
    /// `SLACK_COOKIE`; `Some("")` means explicitly empty.
    pub env_cookie: Option<String>,
    pub keychain_token: Option<String>,
    pub keychain_cookie: Option<String>,
    /// `[slack]` in the shared `config.toml`.
    pub file_token: Option<String>,
    pub file_cookie: Option<String>,
}

/// Picks each part from the first source that has it, then validates the pair.
///
/// `Ok(None)` when no source holds any part: the user has not signed in.
pub fn resolve_session(parts: SessionParts) -> Result<Option<Session>, SecretsError> {
    let token = parts
        .env_token
        .or(parts.keychain_token)
        .or(parts.file_token);
    let cookie = parts
        .env_cookie
        .or(parts.keychain_cookie)
        .or(parts.file_cookie);
    match (token, cookie) {
        (None, None) => Ok(None),
        (token, cookie) => Session::new(
            token.as_deref().unwrap_or(""),
            cookie.as_deref().unwrap_or(""),
        )
        .map(Some),
    }
}

/// The Keychain entry names for the Slack session.
pub fn session_entry_names() -> (String, String) {
    ("slack.token".to_string(), "slack.cookie".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "xoxc-123456789012-abcdefghij";
    const COOKIE: &str = "xoxd-abc%2Fdef-ghi";

    #[test]
    fn valid_pairs_are_accepted() {
        let session = Session::new(TOKEN, COOKIE).unwrap();
        assert_eq!(session.token(), TOKEN);
        assert_eq!(session.cookie(), COOKIE);
        assert_eq!(session.cookie_header().as_str(), format!("d={COOKIE}"));
        let prefixed = Session::new(&format!("  {TOKEN}\n"), &format!("d={COOKIE}")).unwrap();
        assert_eq!(prefixed.cookie(), COOKIE);
    }

    #[test]
    fn invalid_pairs_name_the_problem_without_the_value() {
        let cases: [(&str, &str, SecretsError); 7] = [
            ("xoxb-123", COOKIE, SecretsError::InvalidToken),
            ("xoxc-", COOKIE, SecretsError::InvalidToken),
            (TOKEN, "", SecretsError::MissingCookie),
            (TOKEN, "d=", SecretsError::MissingCookie),
            (TOKEN, "a;b", SecretsError::InvalidCookie),
            (TOKEN, "d=x; other=y", SecretsError::InvalidCookie),
            ("xoxc-12 34", COOKIE, SecretsError::TokenWhitespace),
        ];
        for (token, cookie, expected) in cases {
            let error = Session::new(token, cookie).unwrap_err();
            assert_eq!(error, expected, "for token {token:?}");
            assert!(!error.to_string().contains(TOKEN));
        }
        assert_eq!(
            format!("{:?}", Session::new(TOKEN, COOKIE).unwrap()),
            "Slack session [redacted]"
        );
    }

    #[test]
    fn each_part_comes_from_the_first_source_that_has_it() {
        let resolved = |parts: SessionParts| {
            resolve_session(parts)
                .unwrap()
                .map(|s| (s.token().to_string(), s.cookie().to_string()))
        };
        let token = |value: &str| Some(format!("xoxc-{value}"));
        let file = SessionParts {
            file_token: token("file"),
            file_cookie: Some("file-cookie".into()),
            ..SessionParts::default()
        };
        assert_eq!(
            resolved(file.clone()).unwrap(),
            ("xoxc-file".to_string(), "file-cookie".to_string())
        );

        let keychain = SessionParts {
            keychain_token: token("keychain"),
            keychain_cookie: Some("keychain-cookie".into()),
            ..file.clone()
        };
        assert_eq!(
            resolved(keychain.clone()).unwrap(),
            ("xoxc-keychain".to_string(), "keychain-cookie".to_string())
        );

        let env = SessionParts {
            env_token: token("env"),
            env_cookie: Some("env-cookie".into()),
            ..keychain.clone()
        };
        assert_eq!(
            resolved(env).unwrap(),
            ("xoxc-env".to_string(), "env-cookie".to_string())
        );

        // Each part is resolved on its own: the environment token, the Keychain cookie.
        let mixed = SessionParts {
            env_token: token("env"),
            ..keychain
        };
        assert_eq!(
            resolved(mixed).unwrap(),
            ("xoxc-env".to_string(), "keychain-cookie".to_string())
        );

        // An explicitly empty variable overrides the source below it.
        let empty = SessionParts {
            env_cookie: Some(String::new()),
            ..file
        };
        assert_eq!(
            resolve_session(empty).unwrap_err(),
            SecretsError::MissingCookie
        );
    }

    #[test]
    fn no_sources_means_signed_out_and_bad_pairs_fail() {
        assert!(resolve_session(SessionParts::default()).unwrap().is_none());
        let token_only = SessionParts {
            file_token: Some(TOKEN.into()),
            ..SessionParts::default()
        };
        assert_eq!(
            resolve_session(token_only).unwrap_err(),
            SecretsError::MissingCookie
        );
        let good = SessionParts {
            file_token: Some(TOKEN.into()),
            file_cookie: Some(COOKIE.into()),
            ..SessionParts::default()
        };
        assert!(resolve_session(good).unwrap().is_some());
    }
}
