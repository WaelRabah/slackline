//! Summary cards and Markdown answers: a conversation's summary, the catch-up and
//! the assistant's reply.
//!
//! Text comes from a model, so it is only ever rendered as Markdown with links that
//! open in the browser; it is never interpreted as anything else.

use crate::view::Surfaced;
use iced::font::Font;
use iced::widget::markdown::Highlight;
use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Element, Length, Padding};

use slackline_core::Summary;
use slackline_store::Position;

use crate::message::Message;
use crate::message_view::container_style;
use crate::state::{App, Destination};
use crate::theme::{Palette, size};
use crate::update::summary_opening;

/// The time a summary was written, in the local zone.
fn written(summary: &Summary) -> String {
    summary
        .generated_at
        .with_timezone(&chrono::Local)
        .format("%a %-d %b, %H:%M")
        .to_string()
}

/// Parses Markdown once, when its text arrives. Widgets may only borrow data that
/// lives in the window's state, so the parsed form is kept there.
pub fn parse(body: &str) -> Vec<iced::widget::markdown::Item> {
    iced::widget::markdown::parse(body).collect()
}

/// Stores a summary with the text widgets draw later: its parsed text and its opening.
pub fn store_summary(view: &mut crate::state::Conversation, summary: Summary) {
    view.summary_opening = summary_opening(&summary.body);
    view.summary_items = parse(&summary.body);
    view.summary = Some(summary);
}

/// Parsed Markdown as widgets. Links open in the browser.
pub fn markdown<'a>(
    app: &'a App,
    items: &'a [iced::widget::markdown::Item],
) -> Element<'a, Message> {
    let palette = app.palette;
    // Headings in an answer should not shout: a little larger than its text, no more.
    let settings = iced::widget::markdown::Settings {
        h1_size: (size::TITLE + 1.0).into(),
        h2_size: size::TITLE.into(),
        h3_size: (size::BODY + 1.0).into(),
        ..iced::widget::markdown::Settings::with_text_size(
            size::BODY,
            iced::widget::markdown::Style {
                font: Font::DEFAULT,
                inline_code_highlight: Highlight {
                    background: Background::Color(palette.code),
                    border: Border::default(),
                },
                inline_code_padding: Padding::new(2.0),
                inline_code_color: palette.text,
                inline_code_font: Font::MONOSPACE,
                code_block_font: Font::MONOSPACE,
                link_color: palette.accent,
            },
        )
    };
    iced::widget::markdown(items, settings).map(|link| Message::OpenLink(link.to_string()))
}

/// The summary of the open conversation, shown above its messages.
pub fn card(app: &App) -> Option<Element<'_, Message>> {
    if app.destination != Destination::Inbox {
        return None;
    }
    let position = Position::conversation(app.selection.as_ref()?.clone());
    let view = app.conversations.get(&position)?;
    if view.summary.is_none() && !view.summarizing {
        return None;
    }
    let palette = app.palette;
    let mut parts = column![].spacing(6);
    match (&view.summary, view.summarizing) {
        (_, true) => {
            parts = parts.push(
                row![
                    text("Summary").size(size::SMALL).font(app.fonts.strong),
                    text("Gathering the last 14 days…")
                        .size(size::SMALL)
                        .color(palette.muted)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
        }
        (Some(summary), false) => {
            let coverage = if summary.partial {
                "14 days, partly covered"
            } else {
                "the last 14 days"
            };
            parts = parts.push(
                row![
                    text("Summary").size(size::SMALL).font(app.fonts.strong),
                    text(format!("{} · {}", coverage, written(summary)))
                        .size(size::SMALL)
                        .color(palette.muted),
                    iced::widget::space::horizontal().width(Length::Fill),
                    button(
                        text(if app.summary_expanded {
                            "Collapse"
                        } else {
                            "Expand"
                        })
                        .size(size::SMALL)
                        .color(palette.accent)
                    )
                    .padding([2.0, 6.0])
                    .style(crate::view::quiet_button(&palette))
                    .on_press(Message::ToggleSummary),
                    button(text("Refresh").size(size::SMALL).color(palette.accent))
                        .padding([2.0, 6.0])
                        .style(crate::view::quiet_button(&palette))
                        .on_press(Message::Summarize(Position::conversation(
                            app.selection.as_ref()?.clone(),
                        ))),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            // The folded text is kept in state: an element may only borrow what
            // outlives it.
            if app.summary_expanded {
                parts = parts.push(
                    iced::widget::container(markdown(app, &view.summary_items)).padding([4.0, 0.0]),
                );
            } else {
                parts = parts.push(
                    text(view.summary_opening.as_str())
                        .size(size::SMALL)
                        .color(palette.text),
                );
            }
        }
        (None, false) => {}
    }
    Some(
        container(parts)
            .padding(iced::Padding {
                top: 8.0,
                right: 12.0,
                bottom: 8.0,
                left: 12.0,
            })
            .style(container_style(palette.raised))
            .into(),
    )
}

/// Asks for a summary of what is open.
pub fn summarize_selected(app: &App) -> iced::Task<Message> {
    let Some(position) = app.view_position() else {
        return iced::Task::none();
    };
    iced::Task::done(Message::Summarize(position))
}

/// The catch-up: the day across unread conversations, then each conversation.
pub fn catch_up_pane<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let view = &app.catch_up;
    let mut body = column![].spacing(10).width(Length::Fill);
    match (&view.summary, view.running) {
        (None, true) => body = body.push(note("Gathering what you missed…", palette)),
        (None, false) => body = body.push(note(
            "No catch-up has been written yet. It is written once a day after 11:00, or when you ask for it.",
            palette,
        )),
        (Some(summary), running) => {
            let coverage = if summary.partial { ", partly covered" } else { "" };
            body = body.push(
                row![
                    text(format!("Written {}{coverage}", written(summary)))
                        .size(size::SMALL)
                        .color(palette.muted),
                    iced::widget::space::horizontal().width(Length::Fill),
                    text(if running { "Writing a new one…" } else { "" }).size(size::SMALL).color(palette.muted),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            body = body.push(markdown(app, &view.items));
        }
    }
    if let Some(error) = &view.error {
        body = body.push(text(error.clone()).size(size::SMALL).color(palette.danger));
    }
    if !view.channels.is_empty() {
        body = body.push(
            text("Unread conversations")
                .size(size::TITLE)
                .font(app.fonts.strong),
        );
        let mut ordered: Vec<&crate::state::ChannelBlock> = view.channels.iter().collect();
        ordered.sort_by_key(|channel| rank(&channel.bucket));
        let mut last = String::new();
        for channel in ordered {
            if channel.bucket != last {
                last = channel.bucket.clone();
                body = body.push(
                    text(channel.bucket.clone())
                        .size(size::SMALL)
                        .color(palette.accent),
                );
            }
            let title = app
                .space(&channel.space)
                .map(|space| space.title.clone())
                .unwrap_or_else(|| channel.space.id.clone());
            body = body.push(
                button(
                    column![
                        text(title).size(size::BODY).font(app.fonts.strong),
                        markdown(app, &channel.items)
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                )
                .width(Length::Fill)
                .padding([6.0, 8.0])
                .style(crate::view::quiet_button(&palette))
                .on_press(Message::Open(channel.space.clone())),
            );
        }
    }
    let header = row![
        text("Catch up").size(size::TITLE).font(app.fonts.strong),
        iced::widget::space::horizontal().width(Length::Fill),
        button(text("Write now").size(size::SMALL).color(if view.running {
            palette.muted
        } else {
            palette.accent
        }))
        .style(crate::view::quiet_button(&palette))
        .on_press(Message::CatchUpRun),
    ]
    .padding(iced::Padding {
        top: 14.0,
        right: 20.0,
        bottom: 10.0,
        left: 20.0,
    })
    .spacing(8)
    .align_y(Alignment::Center);
    let scroll = scrollable(container(body).padding(iced::Padding {
        top: 0.0,
        right: 20.0,
        bottom: 20.0,
        left: 20.0,
    }))
    .height(Length::Fill);
    column![header, scroll]
        .width(Length::Fill)
        .height(Length::Fill)
        .surface(palette.pane)
}

/// The order the unread groups are shown in: what asks the most of the reader first.
fn rank(bucket: &str) -> u8 {
    match bucket {
        "To reply" => 0,
        "To do" => 1,
        "Decisions and updates" => 2,
        _ => 3,
    }
}

/// The assistant: a question, and the answer with the conversations it read.
pub fn assistant_pane<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let view = &app.assistant;
    let mut body = column![].spacing(10).width(Length::Fill);
    if view.thinking {
        body = body.push(note("Reading the conversations…", palette));
    }
    if let Some(error) = &view.error {
        body = body.push(text(error.clone()).size(size::BODY).color(palette.danger));
    }
    if let Some(answer) = &view.answer {
        body = body.push(markdown(app, &view.items));
        let read: Vec<String> = answer
            .conversations
            .iter()
            .map(|key| {
                app.space(key)
                    .map(|space| space.title.clone())
                    .unwrap_or_else(|| key.id.clone())
            })
            .collect();
        let coverage = if answer.partial {
            "This answer only read part of what it wanted."
        } else {
            "Read in full."
        };
        body = body.push(
            text(format!("{coverage} Conversations read: {}.", joined(&read)))
                .size(size::SMALL)
                .color(palette.muted),
        );
    }
    if view.answer.is_none() && !view.thinking && view.error.is_none() {
        body = body.push(note(
            "Ask about your conversations, for example: what was decided about the release?",
            palette,
        ));
    }
    let header = container(text("Assistant").size(size::TITLE).font(app.fonts.strong)).padding(
        iced::Padding {
            top: 14.0,
            right: 20.0,
            bottom: 10.0,
            left: 20.0,
        },
    );
    let scroll = scrollable(container(body).padding(iced::Padding {
        top: 0.0,
        right: 20.0,
        bottom: 12.0,
        left: 20.0,
    }))
    .height(Length::Fill);
    let question = container(
        row![
            text_input("Ask about your conversations…", &view.question)
                .on_input(Message::AssistantTyped)
                .on_submit(Message::AssistantAsk)
                .size(size::BODY)
                .padding([8.0, 10.0]),
            button(text("Ask").color(palette.accent))
                .style(crate::view::quiet_button(&palette))
                .on_press(Message::AssistantAsk),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding(iced::Padding {
        top: 8.0,
        right: 20.0,
        bottom: 14.0,
        left: 20.0,
    });
    column![header, scroll, question]
        .width(Length::Fill)
        .height(Length::Fill)
        .surface(palette.pane)
}

fn note(message: &str, palette: Palette) -> Element<'static, Message> {
    text(message.to_string())
        .size(size::BODY)
        .color(palette.muted)
        .into()
}

/// Reads "a, b and c" from the titles.
fn joined(read: &[String]) -> String {
    match read {
        [] => "none".to_string(),
        [one] => one.clone(),
        [all @ .., last] => format!("{} and {last}", all.join(", ")),
    }
}
