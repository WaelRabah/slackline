//! The summary shown above a conversation's messages.
//!
//! Summaries need the AI provider from Settings; until one is configured the card
//! explains that, and nothing is sent anywhere.

use iced::Task;

use crate::message::Message;
use crate::state::App;

/// The summary card for the open view, when there is something to show.
pub fn card(_app: &App) -> Option<iced::Element<'_, Message>> {
    None
}

/// Starts or refreshes a summary of what is open.
pub fn summarize_selected(app: &mut App) -> Task<Message> {
    app.say("Summaries are not available in this build yet");
    Task::none()
}
