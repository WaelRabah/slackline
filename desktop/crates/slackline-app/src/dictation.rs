//! Speech to text: a clip of the microphone, sent to the transcription model.
//!
//! Recording is done by `ffmpeg`, when it is installed, from the default input
//! device. It captures mono 16 kHz audio, which is what transcription models take.
//! The clip is kept in memory, bounded, and goes to the provider configured in
//! Settings and nowhere else.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slackline_store::Position;

use crate::message::Message;
use crate::state::{App, Dictation};

/// The longest recording, after which it stops on its own.
pub const LIMIT: Duration = Duration::from_secs(60);

/// The longest a message may be, as the dictated text is added to the draft.
const MESSAGE_LIMIT: usize = 4000;

/// A capture that is running. Stopping it gives the clip.
pub struct Recorder {
    child: Child,
    audio: Arc<Mutex<Vec<u8>>>,
    /// Set when the clip grew past its limit.
    overflow: Arc<AtomicBool>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Recorder")
    }
}

/// Whether `ffmpeg` is in the search path, and the message when it is not.
pub fn available() -> Result<(), &'static str> {
    match std::env::var_os("PATH").and_then(|path| in_path(&path).then_some(())) {
        Some(()) => Ok(()),
        None => Err("ffmpeg is not installed; install it with: brew install ffmpeg"),
    }
}

/// Whether a search path holds `ffmpeg`.
fn in_path(search: &std::ffi::OsStr) -> bool {
    std::env::split_paths(search).any(|directory| directory.join("ffmpeg").is_file())
}

impl Recorder {
    /// Starts capturing from the default input device.
    pub fn start() -> Result<Self, &'static str> {
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-f",
                "avfoundation",
                "-i",
                ":default",
                "-t",
                "60",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-f",
                "wav",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // The output can name devices and paths: it is not shown.
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "the microphone could not be reached; allow microphone access for Slackline in System Settings > Privacy & Security")?;
        let audio: Arc<Mutex<Vec<u8>>> = Arc::default();
        let overflow = Arc::new(AtomicBool::new(false));
        if let Some(mut output) = child.stdout.take() {
            let (audio, overflow) = (Arc::clone(&audio), Arc::clone(&overflow));
            // The capture is read as it comes, so a clip cannot grow without bound.
            let _ = std::thread::Builder::new().spawn(move || {
                let mut buffer = [0u8; 16_384];
                loop {
                    let Ok(read) = output.read(&mut buffer) else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    let mut clip = audio
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if clip.len() + read > slackline_ai::transcribe::MAX_AUDIO_BYTES {
                        overflow.store(true, Ordering::Release);
                        clip.clear();
                        return;
                    }
                    clip.extend_from_slice(&buffer[..read]);
                }
            });
        }
        Ok(Self {
            child,
            audio,
            overflow,
        })
    }

    /// Whether the capture is still running.
    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Stops the capture and gives the clip. The file is closed properly first, so
    /// its header says how long it is; a capture that will not stop is ended by force.
    pub fn stop(mut self) -> Result<Vec<u8>, &'static str> {
        let pid = self.child.id().to_string();
        let _ = Command::new("kill")
            .args(["-INT", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.overflow.load(Ordering::Acquire) {
            return Err("the recording is too large to transcribe; record a shorter clip");
        }
        let audio = self
            .audio
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if audio.is_empty() {
            return Err("the microphone captured no audio; check the input device");
        }
        Ok(audio)
    }
}

/// Adds dictated text to the draft it was dictated for. When the composer has
/// moved to another conversation meanwhile, the text stays with that draft.
pub fn add_to_draft(app: &mut App, position: &Position, text: &str) -> bool {
    let mut draft = app.drafts.get(position).cloned().unwrap_or_default();
    if !draft.is_empty() && !draft.ends_with(' ') {
        draft.push(' ');
    }
    draft.push_str(text);
    if draft.chars().count() > MESSAGE_LIMIT {
        return false;
    }
    app.drafts.insert(position.clone(), draft);
    app.draft_dirty = Some(Instant::now());
    true
}

/// Starts, or finishes, a recording from the composer.
pub fn toggle(app: &mut App) -> iced::Task<Message> {
    match app.dictation {
        Dictation::Transcribing => iced::Task::none(),
        Dictation::Recording => finish(app),
        Dictation::Idle => start(app),
    }
}

fn start(app: &mut App) -> iced::Task<Message> {
    let Some(position) = app.composer_position() else {
        return iced::Task::none();
    };
    if app.options.demo {
        app.say("Speech to text is off in the demo; set it up in the signed-in app");
        return iced::Task::none();
    }
    if !app.settings.ai.transcription_ready() {
        app.say("Set a transcription model in Settings to use speech to text");
        return iced::Task::none();
    }
    if let Err(message) = available() {
        app.say(message);
        return iced::Task::none();
    }
    match Recorder::start() {
        Ok(recorder) => {
            app.dictation_target = Some(position);
            app.recorder = Some(recorder);
            app.dictation_started = Some(Instant::now());
            app.dictation = Dictation::Recording;
            iced::Task::none()
        }
        Err(message) => {
            app.say(message);
            iced::Task::none()
        }
    }
}

/// Ends the recording and has it transcribed.
pub fn finish(app: &mut App) -> iced::Task<Message> {
    let Some(recorder) = app.recorder.take() else {
        app.dictation = Dictation::Idle;
        return iced::Task::none();
    };
    app.dictation = Dictation::Transcribing;
    let settings = app.settings.ai.clone();
    iced::Task::future(async move {
        let audio = recorder.stop();
        let text = match audio {
            Ok(audio) => match slackline_ai::Provider::from_settings(&settings) {
                Ok(Some(provider)) => provider
                    .transcribe(settings.transcription_model.trim(), &audio)
                    .await
                    .map_err(|error| error.to_string()),
                Ok(None) => Err("enable AI features in Settings first".to_string()),
                Err(error) => Err(error.to_string()),
            },
            Err(message) => Err(message.to_string()),
        };
        Message::Dictated(Box::new(text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position() -> Position {
        Position::conversation(slackline_core::Key::new(
            slackline_core::AccountId::parse("slack:T1").unwrap(),
            "C1",
        ))
    }

    #[test]
    fn dictated_text_joins_the_draft_it_was_meant_for() {
        let mut app = App::new(Default::default(), Default::default());
        let at = position();
        assert!(add_to_draft(&mut app, &at, "hello"));
        assert!(add_to_draft(&mut app, &at, "there"));
        assert_eq!(app.drafts[&at], "hello there");
        app.drafts.insert(at.clone(), "Draft:".to_string());
        assert!(add_to_draft(&mut app, &at, "more"));
        assert_eq!(app.drafts[&at], "Draft: more");
        // What would not fit in a message is not added at all.
        app.drafts.insert(at.clone(), "x".repeat(MESSAGE_LIMIT - 2));
        assert!(!add_to_draft(&mut app, &at, "three"));
        assert_eq!(app.drafts[&at].chars().count(), MESSAGE_LIMIT - 2);
    }

    #[test]
    fn ffmpeg_is_looked_up_in_the_search_path() {
        let with = tempfile::tempdir().unwrap();
        std::fs::write(with.path().join("ffmpeg"), "").unwrap();
        let without = tempfile::tempdir().unwrap();
        let found = std::env::join_paths([without.path(), with.path()]).unwrap();
        assert!(in_path(&found));
        assert!(!in_path(without.path().as_os_str()));
        assert_eq!(
            available().err(),
            std::env::var_os("PATH")
                .filter(|path| !in_path(path))
                .map(|_| "ffmpeg is not installed; install it with: brew install ffmpeg")
        );
    }
}
