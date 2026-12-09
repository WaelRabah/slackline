#![forbid(unsafe_code)]

mod alerts;
mod backend;
mod dictation;
mod latest;
pub mod message;
mod message_view;
mod overlays;
mod rich;
mod state;
mod summary;
mod theme;
mod update;
mod view;

use std::path::PathBuf;
use std::time::Duration;

use iced::keyboard;
use iced::{Size, Subscription, Task, window};
use state::{App, Options, SettingsForm};
use theme::Accent;

fn main() -> iced::Result {
    let launch = launch(std::env::args().skip(1));
    let mut options = launch.options;
    let mut settings = match slackline_config::Paths::discover() {
        Ok(paths) => {
            if paths.home.exists() {
                let _ = slackline_logging::open(&paths.home);
            }
            SettingsForm::load(&paths.config_file())
        }
        Err(_) => SettingsForm::default(),
    };
    // The command line wins over the saved settings.
    if let Some(accent) = launch.accent {
        settings.accent = accent;
    }
    options.accent = settings.accent;
    match launch.appearance {
        Some(appearance) => {
            settings.appearance = appearance;
            options.appearance = appearance;
        }
        None => options.appearance = settings.appearance,
    }

    // The Latest feed belongs to this window and is kept between runs, unless this
    // run is a demonstration.
    let latest_path = match slackline_config::Paths::discover() {
        Ok(paths) if !options.demo && paths.home.exists() => Some(paths.home.join(latest::FILE)),
        _ => None,
    };
    let mut app = App::new(options.clone(), settings.clone());
    if let Some(path) = &latest_path {
        app.latest = latest::load(path);
        app.latest_unseen = app.latest.len();
    }
    app.latest_path = latest_path;
    let app = std::sync::Arc::new(std::sync::Mutex::new(Some(app)));

    iced::application(
        move || {
            let started = app
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("the window is created once");
            (started, Task::done(message::Message::Connect))
        },
        update::update,
        view::view,
    )
    .title(|app: &App| {
        if app.workspace.is_empty() {
            "Slackline".to_string()
        } else {
            format!("Slackline · {}", app.workspace)
        }
    })
    .theme(|app: &App| match app.appearance() {
        theme::Appearance::Dark => iced::Theme::Dark,
        theme::Appearance::Light => iced::Theme::Light,
    })
    .style(|app: &App, _| iced::theme::Style {
        background_color: app.palette.background,
        text_color: app.palette.text,
    })
    .window(window::Settings {
        size: Size::new(1200.0, 760.0),
        min_size: Some(Size::new(880.0, 540.0)),
        exit_on_close_request: true,
        ..window::Settings::default()
    })
    .subscription(subscription)
    .run()
}

/// Keyboard and time.
fn subscription(_app: &App) -> Subscription<message::Message> {
    Subscription::batch([
        keyboard::listen().map(message::Message::Key),
        iced::time::every(Duration::from_secs(1)).map(|_| message::Message::Tick),
    ])
}

/// Reads the command line. Unknown arguments are ignored rather than refused.
struct Launch {
    options: Options,
    appearance: Option<theme::Appearance>,
    accent: Option<Accent>,
}

fn launch(arguments: impl IntoIterator<Item = String>) -> Launch {
    let mut options = Options {
        appearance: theme::Appearance::system(),
        ..Options::default()
    };
    let mut appearance = None;
    let mut accent = None;
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--demo" => options.demo = true,
            "--open" => options.open = arguments.next(),
            "--dark" => appearance = Some(theme::Appearance::Dark),
            "--light" => appearance = Some(theme::Appearance::Light),
            "--socket" => options.socket = arguments.next().map(PathBuf::from),
            "--screenshot" => options.screenshot = arguments.next().map(PathBuf::from),
            "--accent" => accent = arguments.next().as_deref().and_then(Accent::parse),
            "--stage" => {
                options.stage = arguments.next().as_deref().and_then(|name| match name {
                    "palette" => Some(state::Stage::Palette),
                    "settings" => Some(state::Stage::Settings),
                    "reactions" => Some(state::Stage::Reactions),
                    "image" => Some(state::Stage::Image),
                    "thread" => Some(state::Stage::Thread),
                    "unread" => Some(state::Stage::Unread),
                    "summary" => Some(state::Stage::Summary),
                    "catchup" => Some(state::Stage::CatchUp),
                    "assistant" => Some(state::Stage::Assistant),
                    "latest" => Some(state::Stage::Latest),
                    _ => None,
                })
            }
            _ => {}
        }
    }
    Launch {
        options,
        appearance,
        accent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn launch_reads_its_options() {
        let launch = launch(args(&[
            "--demo",
            "--open",
            "CRELEASE",
            "--stage",
            "image",
            "--screenshot",
            "/tmp/shot.png",
            "--socket",
            "/tmp/s.sock",
            "--accent",
            "ocean",
            "--light",
        ]));
        assert!(launch.options.demo);
        assert_eq!(launch.options.open.as_deref(), Some("CRELEASE"));
        assert_eq!(launch.options.stage, Some(state::Stage::Image));
        assert_eq!(
            launch.options.screenshot.as_deref(),
            Some(std::path::Path::new("/tmp/shot.png"))
        );
        assert_eq!(launch.accent, Some(Accent::Ocean));
        assert_eq!(launch.appearance, Some(theme::Appearance::Light));
    }

    #[test]
    fn unknown_names_are_ignored() {
        let launch = launch(args(&["--stage", "nonsense", "--accent", "nope", "--demo"]));
        assert_eq!(launch.options.stage, None);
        assert_eq!(launch.accent, None);
        assert!(launch.options.demo);
    }
}
