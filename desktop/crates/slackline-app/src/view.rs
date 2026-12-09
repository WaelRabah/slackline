//! The window: a rail, the conversation list, the open conversation, and a thread.

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, stack, text, text_input,
};
use iced::{Alignment, Border, Color, Element, Length};

use slackline_core::AccountState;
use slackline_core::{Item, SpaceKind};
use slackline_store::Position;

use crate::message::Message;
use crate::message_view::{self, Placement, container_style};
use crate::state::{App, Destination, Filter, Focus, Overlay, Row};
use crate::theme::{Palette, layout, size};
use crate::update::{MESSAGE_SCROLLER, THREAD_SCROLLER};

/// The whole window.
pub fn view(app: &App) -> Element<'_, Message> {
    let palette = app.palette;
    let panes = row![]
        .spacing(0)
        .width(Length::Fill)
        .height(Length::Fill)
        .push(rail(app))
        .push(container(sidebar(app)).height(Length::Fill))
        .push(conversation(app))
        .push(thread(app));
    let base = container(panes)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(container_style(palette.background));
    if app.backend.is_none() {
        let message = app
            .load_failed
            .clone()
            .unwrap_or_else(|| "Connecting…".to_string());
        return stack![base, connecting(app, &message)].into();
    }
    match &app.overlay {
        Overlay::None => base.into(),
        overlay => stack![base, crate::overlays::overlay(app, overlay)].into(),
    }
}

/// Shown until the daemon answers.
fn connecting<'a>(app: &'a App, message: &str) -> Element<'a, Message> {
    let palette = app.palette;
    let backdrop = palette.background;
    let content = column![
        text("Slackline").size(24.0).color(palette.text),
        text(message.to_string())
            .size(size::BODY)
            .color(palette.muted),
        text("Start the daemon with: slackline-desktop daemon start")
            .size(size::SMALL)
            .color(palette.faint),
        button(text("Retry").color(palette.accent))
            .padding([6.0, 12.0])
            .style(quiet_button(&palette))
            .on_press(Message::Connect),
    ]
    .spacing(10)
    .align_x(Alignment::Center);
    container(
        container(content)
            .padding(24)
            .style(container_style(palette.raised)),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(move |_| container::Style {
        background: Some(iced::Background::Color(Palette::fade(backdrop, 0.92))),
        ..container::Style::default()
    })
    .into()
}

/// A button that is only text until it is hovered.
pub fn quiet_button(
    palette: &Palette,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + use<> {
    let hover = palette.hover;
    move |_, status| button::Style {
        background: matches!(status, button::Status::Hovered | button::Status::Pressed)
            .then_some(iced::Background::Color(hover)),
        border: Border::default(),
        ..Default::default()
    }
}

/// The narrow column of destinations.
fn rail<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let initial: String = app
        .workspace
        .chars()
        .next()
        .map(String::from)
        .unwrap_or_else(|| "S".to_string());
    let initial = container(text(initial).size(15.0).color(palette.rail))
        .width(32)
        .height(32)
        .center_x(32)
        .center_y(32)
        .style(move |_| container::Style {
            background: Some(iced::Background::Color(palette.accent)),
            border: Border {
                radius: 8.0.into(),
                ..Border::default()
            },
            ..container::Style::default()
        });
    let unread = app.unread_count();
    let mut entries = column![].spacing(2);
    for (label, count, filter, active) in [
        ("All", 0, Filter::All, app.filter == Filter::All),
        (
            "Unread",
            unread,
            Filter::Unread,
            app.filter == Filter::Unread,
        ),
    ] {
        entries = entries.push(rail_entry(
            app,
            label,
            count,
            active,
            Message::Filter(filter),
        ));
    }
    let new_in_feed = app.latest_unseen;
    entries = entries.push(rail_entry(
        app,
        "Latest",
        new_in_feed,
        app.destination == Destination::Latest,
        Message::Destination(Destination::Latest),
    ));
    for (label, destination) in [
        ("Catch up", Destination::CatchUp),
        ("Assistant", Destination::Assistant),
    ] {
        entries = entries.push(rail_entry(
            app,
            label,
            0,
            app.destination == destination,
            Message::Destination(destination),
        ));
    }
    container(
        column![
            initial,
            entries,
            iced::widget::space::vertical().height(Length::Fill),
            rail_entry(app, "Settings", 0, false, Message::SettingsOpen),
        ]
        .width(layout::RAIL)
        .padding(iced::Padding {
            top: 12.0,
            right: 0.0,
            bottom: 12.0,
            left: 0.0,
        })
        .spacing(12)
        .align_x(Alignment::Center),
    )
    .width(layout::RAIL)
    .style(container_style(palette.rail))
    .into()
}

/// One destination in the rail: a label, and a count under it when there is one.
fn rail_entry<'a>(
    app: &'a App,
    label: &str,
    count: usize,
    active: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let palette = app.palette;
    let tone = if active {
        palette.accent
    } else {
        palette.muted
    };
    let shown = text(label.to_string()).size(size::SMALL).color(tone);
    let content: Element<'a, Message> = if count > 0 {
        column![
            shown,
            text(count.to_string())
                .size(size::SMALL)
                .color(palette.accent)
        ]
        .spacing(2)
        .align_x(Alignment::Center)
        .into()
    } else {
        shown.into()
    };
    let picked = app.focus == Focus::List && active;
    button(
        container(content)
            .center_x(Length::Fill)
            .padding(iced::Padding {
                top: 6.0,
                right: 0.0,
                bottom: 6.0,
                left: 0.0,
            }),
    )
    .width(layout::RAIL - 8.0)
    .style(move |_, _| button::Style {
        background: picked.then_some(iced::Background::Color(palette.raised)),
        border: Border {
            radius: 6.0.into(),
            ..Border::default()
        },
        ..Default::default()
    })
    .on_press(on_press)
    .into()
}

/// The conversation list.
fn sidebar<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let state = match app.connection {
        AccountState::Live => "live".to_string(),
        AccountState::Connecting => "connecting".to_string(),
        AccountState::Polling => "polling".to_string(),
        AccountState::Reconnecting => "reconnecting".to_string(),
        AccountState::Error => "offline".to_string(),
    };
    let header = row![
        text(app.workspace.clone())
            .size(size::TITLE)
            .color(palette.text)
            .font(app.fonts.strong),
        iced::widget::space::horizontal().width(Length::Fill),
        text(state).size(size::SMALL).color(palette.faint),
    ]
    .padding(iced::Padding {
        top: 14.0,
        right: 16.0,
        bottom: 10.0,
        left: 16.0,
    })
    .align_y(Alignment::Center);
    let mut list = column![]
        .padding(iced::Padding {
            top: 0.0,
            right: 8.0,
            bottom: 8.0,
            left: 8.0,
        })
        .spacing(1);
    for row_kind in app.rows() {
        list = list.push(match row_kind {
            Row::Header(name) => section_header(app, &name),
            Row::Space(space) => space_row(app, &space),
        });
    }
    let list = scrollable(list)
        .height(Length::Fill)
        .style(move |_, _| scrollable::Style {
            container: container::Style {
                background: Some(iced::Background::Color(palette.sidebar)),
                ..container::Style::default()
            },
            ..scrollable::default(
                &iced::Theme::Dark,
                scrollable::Status::Active {
                    is_horizontal_scrollbar_disabled: false,
                    is_vertical_scrollbar_disabled: false,
                },
            )
        });
    column![header, list]
        .width(layout::SIDEBAR)
        .height(Length::Fill)
        .surface(palette.sidebar)
}

/// A section's name; clicking folds it.
fn section_header<'a>(app: &'a App, name: &str) -> Element<'a, Message> {
    let palette = app.palette;
    let folded = app.collapsed.contains(name);
    let label = format!("{} {name}", if folded { "▸" } else { "▾" });
    let muted = palette.muted;
    button(text(label).size(size::SMALL).color(muted))
        .width(Length::Fill)
        .padding([6.0, 8.0])
        .style(quiet_button(&palette))
        .on_press(Message::ToggleSection(name.to_string()))
        .into()
}

/// One conversation in the list.
fn space_row<'a>(app: &'a App, space: &slackline_core::Space) -> Element<'a, Message> {
    let palette = app.palette;
    let selected = app.selection.as_ref() == Some(&space.key);
    let unread = space.unread.is_unread();
    let title_color = if space.muted {
        palette.faint
    } else if unread {
        palette.accent
    } else {
        palette.text
    };
    let font = if unread {
        app.fonts.strong
    } else {
        app.fonts.body
    };
    let badge = space.unread.label();
    let key = space.key.clone();
    let row = mouse_area(
        row![
            text(space.title.clone())
                .size(size::BODY)
                .color(title_color)
                .font(font),
            iced::widget::space::horizontal().width(Length::Fill),
            text(badge).size(size::SMALL).color(palette.accent),
        ]
        .padding([7.0, 10.0])
        .align_y(Alignment::Center),
    )
    .on_press(Message::Open(key));
    container(row)
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(iced::Background::Color(if selected {
                palette.selected
            } else {
                palette.sidebar
            })),
            border: Border {
                radius: 6.0.into(),
                ..Border::default()
            },
            ..container::Style::default()
        })
        .into()
}

/// The open conversation: its title, its messages and the composer.
fn conversation<'a>(app: &'a App) -> Element<'a, Message> {
    match app.destination {
        Destination::Inbox => {}
        Destination::Latest => return crate::latest::pane(app),
        Destination::CatchUp => return crate::summary::catch_up_pane(app),
        Destination::Assistant => return crate::summary::assistant_pane(app),
    }
    let palette = app.palette;
    if let Some(error) = &app.error {
        return signed_out(app, error);
    }
    let Some(space) = app.selection.as_ref().and_then(|key| app.space(key)) else {
        return empty_conversation(app);
    };
    let kind = match space.kind {
        SpaceKind::Channel => "channel",
        SpaceKind::PrivateChannel => "private channel",
        SpaceKind::DirectMessage => "direct message",
        SpaceKind::GroupDirectMessage => "group message",
        SpaceKind::Project => "project",
        _ => "conversation",
    };
    let header = row![
        text(space.title.clone())
            .size(size::TITLE)
            .color(palette.text)
            .font(app.fonts.strong),
        text(kind.to_string())
            .size(size::SMALL)
            .color(palette.faint),
        iced::widget::space::horizontal().width(Length::Fill),
        text("⌘K to jump").size(size::SMALL).color(palette.faint),
    ]
    .padding(iced::Padding {
        top: 14.0,
        right: 20.0,
        bottom: 10.0,
        left: 20.0,
    })
    .spacing(8)
    .align_y(Alignment::Center);
    let mut body = column![]
        .padding(iced::Padding {
            top: 0.0,
            right: 20.0,
            bottom: 12.0,
            left: 20.0,
        })
        .spacing(0);
    if let Some(summary) = crate::summary::card(app) {
        body = body.push(summary);
    }
    let view = app
        .position()
        .and_then(|position| app.conversations.get(&position));
    let Some(view) = view else {
        return column![
            header,
            container(text("Loading…").color(palette.muted))
                .center_x(Length::Fill)
                .center_y(Length::Fill)
        ]
        .into();
    };
    if let Some(error) = &view.error {
        body = body.push(text(error.clone()).size(size::SMALL).color(palette.danger));
    }
    if view.cursor.is_some() {
        let position = Position::conversation(space.key.clone());
        body = body.push(
            button(
                text("Load older messages")
                    .size(size::SMALL)
                    .color(palette.muted),
            )
            .padding([4.0, 8.0])
            .style(quiet_button(&palette))
            .on_press(Message::LoadOlder(position)),
        );
    }
    let mut previous_day: Option<String> = None;
    let mut previous: Option<&Item> = None;
    for (at, item) in view.items.iter().enumerate() {
        let day = app.day(item);
        if previous_day.as_deref() != Some(day.as_str()) {
            body = body.push(message_view::day_separator(&day, &palette));
            previous_day = Some(day);
        }
        let first = previous.is_none_or(|before| {
            before.author != item.author
                || item
                    .created
                    .signed_duration_since(before.created)
                    .num_minutes()
                    > 5
        });
        let selected = app.selected_message == Some(at)
            && app.focus == Focus::Messages
            && app.thread.is_none();
        let wrapped = mouse_area(message_view::message(
            app,
            item,
            Placement { first, selected },
        ))
        .on_press(Message::Focus(Focus::Messages));
        let hover = app
            .attend
            .as_deref()
            .filter(|id| *id == item.key.id.as_str())
            .map_or(palette.hover, |_| Palette::fade(palette.accent, 0.1));
        body = body.push(
            container(wrapped)
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(iced::Background::Color(if selected {
                        hover
                    } else {
                        Color::TRANSPARENT
                    })),
                    border: Border {
                        radius: 6.0.into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                }),
        );
        previous = Some(item);
    }
    let scroller = scrollable(body.spacing(2))
        .id(iced::widget::Id::new(MESSAGE_SCROLLER))
        .height(Length::Fill)
        .style(move |_, _| scrollable::Style {
            container: container::Style {
                background: Some(iced::Background::Color(palette.pane)),
                ..container::Style::default()
            },
            ..scrollable::default(
                &iced::Theme::Dark,
                scrollable::Status::Active {
                    is_horizontal_scrollbar_disabled: false,
                    is_vertical_scrollbar_disabled: false,
                },
            )
        });
    column![header, scroller, composer(app)]
        .width(Length::Fill)
        .height(Length::Fill)
        .surface(palette.pane)
}

/// What is shown when no workspace is signed in: the reason, and the way forward.
fn signed_out<'a>(app: &'a App, error: &str) -> Element<'a, Message> {
    let palette = app.palette;
    container(
        column![
            text("Not signed in").size(size::TITLE).color(palette.text),
            text(error.to_string())
                .size(size::BODY)
                .color(palette.danger),
            text("Run this in a terminal. It opens a browser to sign in to:")
                .size(size::BODY)
                .color(palette.muted),
            container(
                text("slackline-desktop auth login")
                    .size(size::BODY)
                    .font(app.fonts.code)
            )
            .style(container_style(palette.raised))
            .padding([8.0, 12.0]),
            text("To paste a session instead of using a browser: auth login --manual")
                .size(size::SMALL)
                .color(palette.muted),
            text("The window needs the daemon, which starts with Slackline.")
                .size(size::SMALL)
                .color(palette.muted),
        ]
        .spacing(8)
        .max_width(460.0),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(container_style(palette.pane))
    .into()
}

/// What is shown before any conversation is chosen.
fn empty_conversation<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    container(
        column![
            text("Choose a conversation")
                .size(size::TITLE)
                .color(palette.text),
            text("Press ⌘K to search, or pick one from the list.")
                .size(size::BODY)
                .color(palette.muted)
        ]
        .spacing(6),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(container_style(palette.pane))
    .into()
}

/// The thread beside the conversation.
fn thread<'a>(app: &'a App) -> Element<'a, Message> {
    let Some(root) = app.thread.as_ref() else {
        return iced::widget::space::vertical().width(0).into();
    };
    let palette = app.palette;
    let Some(position) = app
        .selection
        .as_ref()
        .map(|space| Position::thread(space.clone(), root.clone()))
    else {
        return iced::widget::space::vertical().width(0).into();
    };
    let header = column![
        row![
            text("Thread")
                .size(size::BODY)
                .color(palette.text)
                .font(app.fonts.strong),
            iced::widget::space::horizontal().width(Length::Fill),
            button(text("Close").size(size::SMALL).color(palette.muted))
                .style(quiet_button(&palette))
                .on_press(Message::CloseThread),
        ]
        .align_y(Alignment::Center),
        iced::widget::rule::horizontal(1),
    ]
    .padding(iced::Padding {
        top: 14.0,
        right: 16.0,
        bottom: 10.0,
        left: 16.0,
    })
    .spacing(8);
    let mut body = column![]
        .padding(iced::Padding {
            top: 0.0,
            right: 16.0,
            bottom: 12.0,
            left: 16.0,
        })
        .spacing(2);
    if let Some(view) = app.conversations.get(&position) {
        let mut previous: Option<&Item> = None;
        for (at, item) in view.items.iter().enumerate() {
            let first = previous.is_none_or(|before| before.author != item.author);
            let selected = app.selected_message == Some(at) && app.focus == Focus::Messages;
            let hover = palette.hover;
            body = body.push(
                container(message_view::message(
                    app,
                    item,
                    Placement { first, selected },
                ))
                .style(move |_| container::Style {
                    background: Some(iced::Background::Color(if selected {
                        hover
                    } else {
                        Color::TRANSPARENT
                    })),
                    border: Border {
                        radius: 6.0.into(),
                        ..Border::default()
                    },
                    ..container::Style::default()
                }),
            );
            previous = Some(item);
        }
    }
    let scroller = scrollable(body)
        .id(iced::widget::Id::new(THREAD_SCROLLER))
        .height(Length::Fill)
        .style(move |_, _| scrollable::Style {
            container: container::Style {
                background: Some(iced::Background::Color(palette.sidebar)),
                ..container::Style::default()
            },
            ..scrollable::default(
                &iced::Theme::Dark,
                scrollable::Status::Active {
                    is_horizontal_scrollbar_disabled: false,
                    is_vertical_scrollbar_disabled: false,
                },
            )
        });
    container(
        column![header, scroller]
            .width(layout::THREAD)
            .height(Length::Fill)
            .bordered(palette.sidebar, palette.border),
    )
    .into()
}

/// Where the user writes.
fn composer<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let position = app.composer_position();
    let draft = position
        .as_ref()
        .and_then(|position| app.drafts.get(position))
        .cloned()
        .unwrap_or_default();
    let placeholder = match (
        &app.thread,
        app.selection.as_ref().and_then(|key| app.space(key)),
    ) {
        (Some(_), _) => "Reply in thread…".to_string(),
        (None, Some(space)) => format!("Message {}", space.title),
        (None, None) => "Message".to_string(),
    };
    let typing: Vec<String> = app
        .selection
        .as_ref()
        .and_then(|space| app.typing.get(space))
        .map(|typers| {
            typers
                .iter()
                .map(|(person, _)| app.person_name(person))
                .collect()
        })
        .unwrap_or_default();
    let mut parts = column!().spacing(4);
    if let Some((notice, _)) = &app.notice {
        parts = parts.push(text(notice.clone()).size(size::SMALL).color(palette.accent));
    }
    if !typing.is_empty() {
        let names = if typing.len() == 1 {
            format!("{} is typing…", typing[0])
        } else {
            format!("{} are typing…", typing.join(", "))
        };
        parts = parts.push(text(names).size(size::SMALL).color(palette.muted));
    }
    let focused = app.focus == Focus::Composer;
    let edge = if focused {
        palette.accent
    } else {
        palette.border
    };
    let input = text_input(&placeholder, &draft)
        .on_input(Message::DraftEdited)
        .on_submit(Message::Send)
        .size(size::BODY)
        .padding([8.0, 10.0]);
    let field: Element<'a, Message> =
        container(mouse_area(input).on_press(Message::Focus(Focus::Composer)))
            .style(move |_| container::Style {
                border: Border {
                    color: edge,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                background: Some(iced::Background::Color(palette.raised)),
                ..container::Style::default()
            })
            .into();
    let field = match position {
        Some(_) => row![microphone(app), field]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
        None => field,
    };
    parts = parts.push(field);
    container(parts)
        .padding(iced::Padding {
            top: 8.0,
            right: 20.0,
            bottom: 14.0,
            left: 20.0,
        })
        .width(Length::Fill)
        .into()
}

/// The composer's microphone: one press starts a recording, the next ends it.
fn microphone<'a>(app: &'a App) -> Element<'a, Message> {
    use crate::state::Dictation;
    let palette = app.palette;
    let (label, color) = match app.dictation {
        Dictation::Idle => ("Record".to_string(), palette.muted),
        Dictation::Transcribing => ("Writing it down…".to_string(), palette.muted),
        Dictation::Recording => {
            let seconds = app
                .dictation_started
                .map(|started| started.elapsed().as_secs())
                .unwrap_or_default();
            (
                format!("Listening 0:{seconds:02}. Press to finish"),
                palette.danger,
            )
        }
    };
    button(text(label).size(size::SMALL).color(color))
        .padding([8.0, 10.0])
        .style(crate::view::quiet_button(&palette))
        .on_press(Message::Dictate)
        .into()
}

/// Columns and rows take a background without an extra container at the call site.
pub(crate) trait Surfaced<'a> {
    fn surface(self, color: Color) -> Element<'a, Message>;
    fn bordered(self, color: Color, border: Color) -> Element<'a, Message>;
}

impl<'a> Surfaced<'a> for iced::widget::Column<'a, Message> {
    fn surface(self, color: Color) -> Element<'a, Message> {
        container(self).style(container_style(color)).into()
    }

    fn bordered(self, color: Color, border: Color) -> Element<'a, Message> {
        container(self)
            .style(move |_| container::Style {
                background: Some(iced::Background::Color(color)),
                border: Border {
                    color: border,
                    width: 1.0,
                    ..Border::default()
                },
                ..container::Style::default()
            })
            .into()
    }
}
