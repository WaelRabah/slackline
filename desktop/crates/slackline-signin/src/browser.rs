//! Launching a Chromium browser for sign-in: Chrome, Chromium, Brave or Edge.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::cdp::{Cdp, Endpoint};

/// The name a browser answers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Chrome,
    Chromium,
    Brave,
    Edge,
    /// A Chromium browser named on the command line.
    Other,
}

impl Browser {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Chromium => "Chromium",
            Self::Brave => "Brave",
            Self::Edge => "Edge",
            Self::Other => "browser",
        }
    }
}

/// Where a browser, when installed, keeps its executable. The user's own
/// applications come first, as they are the ones the user chose.
fn candidates(home: &Path) -> Vec<(Option<Browser>, PathBuf)> {
    let mut found: Vec<(Option<Browser>, PathBuf)> = Vec::new();
    for base in [Path::new("/Applications"), &home.join("Applications")] {
        for (name, browser) in [
            (
                "Google Chrome.app/Contents/MacOS/Google Chrome",
                Browser::Chrome,
            ),
            ("Chromium.app/Contents/MacOS/Chromium", Browser::Chromium),
            (
                "Brave Browser.app/Contents/MacOS/Brave Browser",
                Browser::Brave,
            ),
            (
                "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                Browser::Edge,
            ),
        ] {
            found.push((Some(browser), base.join(name)));
        }
    }
    for (name, browser) in [
        ("google-chrome", Browser::Chrome),
        ("google-chrome-stable", Browser::Chrome),
        ("chromium", Browser::Chromium),
        ("chromium-browser", Browser::Chromium),
        ("brave-browser", Browser::Brave),
        ("microsoft-edge", Browser::Edge),
    ] {
        // Found through `PATH`, which is checked below.
        found.push((Some(browser), PathBuf::from(name)));
    }
    found
}

/// The browser to open: the one named, else the first that is installed.
///
/// An executable named on the command line is used as it is, without asking which
/// browser it is.
pub fn find(
    explicit: Option<&Path>,
    home: &Path,
) -> Result<(PathBuf, Browser), crate::SignInError> {
    select(explicit, candidates(home).into_iter())
}

/// `find` over a given list of (browser, executable) placements.
fn select(
    explicit: Option<&Path>,
    placements: impl Iterator<Item = (Option<Browser>, PathBuf)>,
) -> Result<(PathBuf, Browser), crate::SignInError> {
    if let Some(explicit) = explicit {
        if let Some(found) = if explicit.components().count() > 1 {
            explicit.is_file().then(|| explicit.to_path_buf())
        } else {
            on_path(explicit)
        } {
            return Ok((found, Browser::Other));
        }
        return Err(crate::SignInError::BrowserPath);
    }
    for (browser, path) in placements {
        let found = if path.components().count() > 1 {
            path.is_file().then_some(path)
        } else {
            on_path(&path)
        };
        if let Some(found) = found {
            return Ok((found, browser.unwrap_or(Browser::Other)));
        }
    }
    Err(crate::SignInError::NoBrowser)
}

/// The full path of a command, in the first directory of a search path that has it.
fn in_path(command: &Path, search: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(search)
        .map(|directory| directory.join(command))
        .find(|full| full.is_file())
}

/// The full path of a command found in `PATH`.
fn on_path(command: &Path) -> Option<PathBuf> {
    in_path(command, &std::env::var_os("PATH")?)
}

/// A browser that is running with its own temporary profile, and its debugger.
pub struct Launched {
    child: Child,
    /// Deleted when the browser is closed.
    profile: tempfile::TempDir,
    /// Tells the watcher that the owner will close the browser itself.
    watched: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// How long the debugger may take to start listening.
const START_TIMEOUT: Duration = Duration::from_secs(20);

impl Launched {
    /// Starts the browser with a profile of its own, so the sign-in never touches
    /// the profile the user browses with, and waits for its debugger.
    pub fn start(executable: &Path, headless: bool) -> Result<Self, crate::SignInError> {
        let profile = tempfile::Builder::new()
            .prefix("slackline-signin-")
            .tempdir()
            .map_err(|_| crate::SignInError::Launch)?;
        let user_data = profile.path().join("profile");
        let mut flags = vec![
            format!("--user-data-dir={}", user_data.display()),
            // The port is chosen by the system and written to the profile.
            "--remote-debugging-port=0".to_string(),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "--disable-background-networking".to_string(),
            "--disable-sync".to_string(),
        ];
        if headless {
            flags.push("--headless=new".to_string());
        }
        flags.push("about:blank".to_string());
        let mut child = Command::new(executable)
            .args(&flags)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| crate::SignInError::Launch)?;
        let watched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // If this process goes first, the browser must not stay open on a profile
        // that holds a Slack session.
        {
            let watched = std::sync::Arc::clone(&watched);
            let owner = std::process::id();
            let pid = child.id();
            let _ = std::thread::Builder::new()
                .name("signin-watch".to_string())
                .spawn(move || watch(owner, pid, watched));
        }
        let deadline = Instant::now() + START_TIMEOUT;
        let _endpoint = loop {
            if let Ok(Some(_)) = child.try_wait() {
                watched.store(true, std::sync::atomic::Ordering::Release);
                return Err(crate::SignInError::Launch);
            }
            if let Some(endpoint) = Cdp::endpoint(&user_data) {
                break endpoint;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                watched.store(true, std::sync::atomic::Ordering::Release);
                return Err(crate::SignInError::Launch);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        Ok(Self {
            child,
            profile,
            watched,
        })
    }

    /// Connects to the debugger.
    pub fn connect(&self) -> Result<Cdp, crate::cdp::Unanswered> {
        Cdp::connect(&self.endpoint().ok_or(crate::cdp::Unanswered)?)
    }

    /// The debugger's endpoint.
    pub fn endpoint(&self) -> Option<Endpoint> {
        Cdp::endpoint(&self.profile.path().join("profile"))
    }

    /// Closes the browser and deletes its profile.
    pub fn close(&mut self) {
        self.watched
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        self.close();
    }
}

/// Ends the browser if the process that started it is gone, unless the owner
/// closed the browser itself.
#[cfg(unix)]
fn watch(owner: u32, pid: u32, done: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    let owner = Pid::from_raw(i32::try_from(owner).unwrap_or(i32::MAX));
    let browser = Pid::from_raw(i32::try_from(pid).unwrap_or(i32::MAX));
    loop {
        if done.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
        if kill(owner, None).is_err() {
            let _ = kill(browser, Signal::SIGKILL);
            return;
        }
    }
}

#[cfg(not(unix))]
fn watch(owner: u32, pid: u32, done: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let _ = (owner, pid, done);
}

impl std::fmt::Debug for Launched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Launched")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_browser_is_used_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("a-browser");
        std::fs::write(&fake, "").unwrap();
        let (found, browser) = find(Some(&fake), dir.path()).unwrap();
        assert_eq!(found, fake);
        assert_eq!(browser, Browser::Other);
        assert_eq!(
            find(Some(&dir.path().join("missing")), dir.path()),
            Err(crate::SignInError::BrowserPath)
        );
    }

    #[test]
    fn the_first_installed_browser_is_chosen() {
        let home = tempfile::tempdir().unwrap();
        let app = home
            .path()
            .join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
        std::fs::create_dir_all(app.parent().unwrap()).unwrap();
        std::fs::write(&app, "").unwrap();
        let (found, browser) = select(None, candidates(home.path()).into_iter()).unwrap();
        if found == app {
            assert_eq!(browser, Browser::Chrome);
        }
        assert_eq!(
            select(
                None,
                [(Some(Browser::Edge), home.path().join("nowhere"))].into_iter()
            ),
            Err(crate::SignInError::NoBrowser)
        );
    }

    #[test]
    fn a_bare_name_is_found_in_the_search_path() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let fake = second.path().join("a-browser");
        std::fs::write(&fake, "").unwrap();
        let search = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert_eq!(in_path(Path::new("a-browser"), &search), Some(fake));
        assert_eq!(in_path(Path::new("no-browser"), &search), None);
    }

    #[test]
    fn the_browser_names_are_for_people() {
        assert_eq!(Browser::Brave.label(), "Brave");
        assert_eq!(Browser::Other.label(), "browser");
    }
}
