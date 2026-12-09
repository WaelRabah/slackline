//! The private log file.
//!
//! The daemon and the terminal client both append to `~/.slackline/slackline.log`,
//! one line per event, in the same format:
//!
//! ```text
//! 2026-12-08T09:30:00+01:00 ERROR [slack] conversations.history: request_failed
//! ```
//!
//! Credentials are redacted before anything is written. Message text is never logged
//! by callers; this crate makes sure a stray credential cannot be either.

#![forbid(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Local, SecondsFormat};
use regex::Regex;
use std::sync::LazyLock;

/// A log is rotated once it passes this size.
pub const MAX_BYTES: u64 = 5 << 20;

/// The file name inside the Slackline home directory.
pub const FILE_NAME: &str = "slackline.log";

/// One line is cut here so a runaway message cannot fill the log on its own.
pub const MAX_LINE: usize = 64 << 10;

#[derive(Debug, thiserror::Error)]
#[error("cannot open log file: {0}")]
pub struct LoggingError(&'static str);

struct Logger {
    file: Option<File>,
    path: PathBuf,
    limit: u64,
    secrets: Vec<String>,
}

static LOGGER: Mutex<Option<Logger>> = Mutex::new(None);

/// The global logger. A panic in another thread must not stop logging.
fn current() -> std::sync::MutexGuard<'static, Option<Logger>> {
    LOGGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Redaction {
    pattern: Regex,
    replacement: &'static str,
}

static REDACTIONS: LazyLock<Vec<Redaction>> = LazyLock::new(|| {
    let build = |pattern: &str, replacement: &'static str| Redaction {
        pattern: Regex::new(pattern).expect("built-in redaction pattern"),
        replacement,
    };
    vec![
        build(r"xox[a-z]-[A-Za-z0-9-]+", "xox-REDACTED"),
        build(r#"(?i)bearer\s+[^\s"'&,]+"#, "Bearer REDACTED"),
        build(
            r#"(?i)(token|cookie|api[_-]?key|password|secret)(["']?\s*[:=]\s*["']?)[^\s"'&,}]+"#,
            "$1${2}REDACTED",
        ),
        build(
            r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
            "UUID-REDACTED",
        ),
    ]
});

/// Opens `dir/slackline.log` for appending and sends later [`info`], [`warn`] and
/// [`error`] calls there.
///
/// The directory is created with mode `0700` and the file is `0600`. A log already past
/// the size limit is kept as `slackline.log.1`.
pub fn open(dir: &Path) -> Result<PathBuf, LoggingError> {
    open_with_limit(dir, MAX_BYTES)
}

fn open_with_limit(dir: &Path, limit: u64) -> Result<PathBuf, LoggingError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|_| LoggingError("directory cannot be created"))?;
    let path = dir.join(FILE_NAME);
    if file_size(&path) > limit {
        let _ = std::fs::rename(&path, rotated(&path));
    }
    let file = append(&path)?;
    let logger = Logger {
        file: Some(file),
        path: path.clone(),
        limit,
        secrets: Vec::new(),
    };
    swap(logger);
    Ok(path)
}

/// Installs a logger, closing the previous one.
fn swap(logger: Logger) {
    *current() = Some(logger);
}

fn append(path: &Path) -> Result<File, LoggingError> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|_| LoggingError("file cannot be opened for appending"))
}

fn rotated(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.1", path.display()))
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// Flushes and closes the log. Later calls are dropped until [`open`] is called again.
pub fn close() {
    if let Some(open) = current().as_mut() {
        open.file = None;
    }
}

/// Records a secret that must never reach the log, even inside another string.
///
/// Short values are ignored: replacing them would mangle unrelated text.
pub fn register_secret(secret: &str) {
    if secret.len() < 8 {
        return;
    }
    let mut current = current();
    let Some(logger) = current.as_mut() else {
        return;
    };
    if !logger.secrets.iter().any(|known| known == secret) {
        logger.secrets.push(secret.to_string());
    }
}

/// Removes credentials from text. Use it for anything shown next to a log line.
pub fn redact(text: &str) -> String {
    let mut text = REDACTIONS.iter().fold(text.to_string(), |text, rule| {
        rule.pattern
            .replace_all(&text, rule.replacement)
            .into_owned()
    });
    let current = current();
    if let Some(logger) = current.as_ref() {
        for secret in &logger.secrets {
            text = text.replace(secret, "REDACTED");
        }
    }
    text.replace('\r', "")
}

/// Records a normal event, such as startup or shutdown.
pub fn info(scope: &str, message: impl std::fmt::Display) {
    write_line("INFO", scope, &message.to_string());
}

/// Records something that is not a failure but should be noticed.
pub fn warn(scope: &str, message: impl std::fmt::Display) {
    write_line("WARN", scope, &message.to_string());
}

/// Records an error under a scope such as `slack`, `ai` or `app`.
pub fn error(scope: &str, message: impl std::fmt::Display) {
    write_line("ERROR", scope, &message.to_string());
}

/// Records a recovered panic together with its stack trace.
pub fn panic(scope: &str, value: impl std::fmt::Display, stack: &str) {
    write_line("PANIC", scope, &format!("{value}\n{stack}"));
}

fn write_line(level: &str, scope: &str, message: &str) {
    let mut line = redact(message);
    if line.len() > MAX_LINE {
        let mut end = MAX_LINE;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push_str("…[truncated]");
    }
    let now = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let entry = format!("{now} {level} [{scope}] {line}\n");
    let mut current = current();
    if let Some(logger) = current.as_mut() {
        logger.write(&entry);
    }
}

impl Logger {
    fn write(&mut self, entry: &str) {
        let Some(file) = &mut self.file else {
            return;
        };
        let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        if size > 0 && size + entry.len() as u64 > self.limit {
            self.rotate();
        }
        let Some(file) = &mut self.file else {
            return;
        };
        let _ = file.write_all(entry.as_bytes());
        let _ = file.flush();
    }

    fn rotate(&mut self) {
        self.file = None;
        if std::fs::metadata(&self.path).is_ok() {
            let _ = std::fs::rename(&self.path, rotated(&self.path));
        }
        self.file = append(&self.path).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One log file is global, so tests using it run one at a time.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn open_temp(limit: u64) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = open_with_limit(dir.path(), limit).unwrap();
        (dir, path)
    }

    #[test]
    fn lines_have_the_shared_format() {
        let _guard = lock();
        let (dir, path) = open_temp(MAX_BYTES);
        info("app", "started");
        warn("live", "reconnecting in 2s");
        error("slack", "conversations.history: request_failed");
        panic("app", "unexpected", "stack line 1");
        close();
        let text = std::fs::read_to_string(&path).unwrap();
        dir.close().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5, "{text}");
        let started = lines[0];
        let (stamp, rest) = started.split_once(" INFO [app] started").unwrap();
        chrono::DateTime::parse_from_rfc3339(stamp).unwrap();
        assert_eq!(rest, "");
        assert!(lines[1].ends_with(" WARN [live] reconnecting in 2s"));
        assert!(lines[2].ends_with(" ERROR [slack] conversations.history: request_failed"));
        assert!(lines[3].ends_with(" PANIC [app] unexpected"));
        assert_eq!(lines[4], "stack line 1");
    }

    #[test]
    fn credentials_are_redacted() {
        let _guard = lock();
        let (dir, path) = open_temp(MAX_BYTES);
        error(
            "slack",
            "token=xoxc-1234-abc cookie: xoxd-abc%2Fdef Authorization: Bearer abc123",
        );
        close();
        let text = std::fs::read_to_string(&path).unwrap();
        dir.close().unwrap();
        // Both rules apply in turn: the token is masked by the first, then the whole
        // `token=` value by the second, exactly as the terminal client does.
        assert!(text.contains("token=REDACTED"), "{text}");
        assert!(!text.contains("xoxc-1234"), "{text}");
        assert!(text.contains("Bearer REDACTED"), "{text}");
        assert!(text.contains("cookie: REDACTED"), "{text}");
    }

    #[test]
    fn registered_secrets_are_removed_even_inside_other_text() {
        let _guard = lock();
        let (dir, path) = open_temp(MAX_BYTES);
        register_secret("sk-live-0123456789");
        error(
            "ai",
            "provider rejected key sk-live-0123456789 for model gpt",
        );
        close();
        let text = std::fs::read_to_string(&path).unwrap();
        dir.close().unwrap();
        assert!(
            text.contains("provider rejected key REDACTED for model gpt"),
            "{text}"
        );
        assert!(!text.contains("sk-live"), "{text}");
    }

    #[test]
    fn redaction_rules_match_the_terminal_client() {
        assert_eq!(
            redact("xoxc-1-2 and xoxb-3"),
            "xox-REDACTED and xox-REDACTED"
        );
        assert_eq!(
            redact("Authorization: Bearer eHg.eyJ"),
            "Authorization: Bearer REDACTED"
        );
        assert_eq!(redact("api_key=abc"), "api_key=REDACTED");
        assert_eq!(redact(r#""token": "abc""#), r#""token": "REDACTED""#);
        assert_eq!(
            redact("id 123e4567-e89b-12d3-a456-426614174000 end"),
            "id UUID-REDACTED end"
        );
        assert_eq!(redact("a\r\nb"), "a\nb");
    }

    #[test]
    fn the_log_rotates_when_it_grows_past_the_limit() {
        let _guard = lock();
        let (dir, path) = open_temp(600);
        for _ in 0..32 {
            info("app", "0123456789".repeat(8));
        }
        close();
        let rotated_path = rotated(&path);
        let size = std::fs::metadata(&path).unwrap().len();
        let kept = std::fs::metadata(&rotated_path).unwrap().len();
        dir.close().unwrap();
        assert!(size <= 600, "current log is {size} bytes");
        assert!(kept <= 600, "rotated log is {kept} bytes");
    }

    #[test]
    fn oversized_messages_are_cut() {
        let _guard = lock();
        let (dir, path) = open_temp(MAX_BYTES);
        error("app", "x".repeat(MAX_LINE * 2));
        close();
        let text = std::fs::read_to_string(&path).unwrap();
        dir.close().unwrap();
        assert!(text.ends_with("…[truncated]\n"));
        assert!(text.len() < MAX_LINE + 200);
    }

    #[test]
    fn a_huge_log_is_rotated_on_open() {
        let _guard = lock();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE_NAME),
            vec![b'x'; MAX_BYTES as usize + 1],
        )
        .unwrap();
        let path = open(dir.path()).unwrap();
        assert!(rotated(&path).exists());
        assert_eq!(file_size(&path), 0);
        close();
        dir.close().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn log_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = lock();
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let path = home.join(FILE_NAME);
        open(&home).unwrap();
        info("app", "started");
        close();
        let status = |file: &Path| std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
        let (mode, dir_mode) = (status(&path), status(&home));
        root.close().unwrap();
        assert_eq!(mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }
}
