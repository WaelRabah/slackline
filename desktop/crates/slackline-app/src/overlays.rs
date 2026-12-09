//! What covers the panes: the command palette, Settings, the image viewer and the
//! emoji picker.

use iced::widget::{button, column, container, mouse_area, row, text, text_input};
use iced::{Alignment, Border, Color, Element, Length};

use crate::message::{Message, SettingsField};
use crate::state::{App, Overlay};
use crate::theme::{Accent, Appearance, Palette, size};

/// Shading behind a panel; clicking it closes the panel.
fn shade<'a>(app: &App, panel: Element<'a, Message>) -> Element<'a, Message> {
    let palette = app.palette;
    container(container(panel).style(move |_| container::Style {
        background: Some(iced::Background::Color(palette.pane)),
        border: Border {
            color: palette.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: iced::Shadow {
            color: Color {
                a: 0.35,
                ..Color::BLACK
            },
            offset: iced::Vector::new(0.0, 8.0),
            blur_radius: 28.0,
        },
        ..container::Style::default()
    }))
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(move |_| container::Style {
        background: Some(iced::Background::Color(Palette::fade(
            palette.background,
            0.72,
        ))),
        ..container::Style::default()
    })
    .into()
}

/// The panel for whatever is open.
pub fn overlay<'a>(app: &'a App, overlay: &'a Overlay) -> Element<'a, Message> {
    match overlay {
        Overlay::None => iced::widget::space::vertical().into(),
        Overlay::Palette { .. } => shade(app, palette_panel(app)),
        Overlay::Settings => shade(app, settings_panel(app)),
        Overlay::Image { urls, index } => image_viewer(app, urls, *index),
        Overlay::Reactions { item, query } => shade(app, reactions_panel(app, item.clone(), query)),
    }
}

/// A small heading inside a panel.
fn caption<'a>(label: &str, palette: &Palette) -> Element<'a, Message> {
    text(label.to_string())
        .size(size::SMALL)
        .color(palette.muted)
        .into()
}

/// A row that highlights when it is the active result.
fn result_row(
    app: &App,
    active: bool,
    on_press: Message,
    label: String,
    hint: String,
) -> Element<'_, Message> {
    let palette = app.palette;
    let fill = if active {
        palette.selected
    } else {
        palette.pane
    };
    container(
        mouse_area(
            row![
                text(label).size(size::BODY).color(palette.text),
                iced::widget::space::horizontal().width(Length::Fill),
                text(hint).size(size::SMALL).color(palette.faint),
            ]
            .padding([7.0, 10.0])
            .align_y(Alignment::Center),
        )
        .on_press(on_press),
    )
    .width(Length::Fill)
    .style(move |_| container::Style {
        background: Some(iced::Background::Color(fill)),
        border: Border {
            radius: 6.0.into(),
            ..Border::default()
        },
        ..container::Style::default()
    })
    .into()
}

/// Jump to a conversation or a person.
fn palette_panel<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let Overlay::Palette {
        query,
        results,
        active,
    } = &app.overlay
    else {
        return iced::widget::space::vertical().into();
    };
    let mut list = column![].spacing(2);
    for (at, space) in results.spaces.iter().enumerate() {
        list = list.push(result_row(
            app,
            *active == at,
            Message::PaletteChoose(at),
            space.title.clone(),
            space.unread.label(),
        ));
    }
    for (at, person) in results.people.iter().enumerate() {
        list = list.push(result_row(
            app,
            *active == results.spaces.len() + at,
            Message::PaletteChoose(results.spaces.len() + at),
            format!("@{}", person.display_name),
            String::new(),
        ));
    }
    let list = scroll_or_not(list);
    shade_input(
        app,
        column![
            text_input("Jump to a conversation or a person…", query)
                .id(iced::widget::Id::new("palette"))
                .on_input(Message::PaletteQuery)
                .size(size::BODY)
                .padding([10.0, 12.0])
                .style(move |_, _| text_input::Style {
                    background: iced::Background::Color(palette.pane),
                    border: Border {
                        color: palette.accent,
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    ..text_input::default(&iced::Theme::Dark, text_input::Status::Active)
                }),
            container(list).height(360.0).padding([8.0, 4.0]),
            caption("↑↓ to choose, Enter to open, Esc to close", &palette),
        ]
        .spacing(8)
        .padding(12),
        600.0,
    )
}

/// Keeps a list within a fixed height when it grows.
fn scroll_or_not<'a>(list: iced::widget::Column<'a, Message>) -> Element<'a, Message> {
    iced::widget::scrollable(list).height(Length::Fill).into()
}

/// A panel of a given width.
fn shade_input<'a>(
    _app: &App,
    content: iced::widget::Column<'a, Message>,
    width: f32,
) -> Element<'a, Message> {
    container(content.width(width)).into()
}

/// Emoji, filtered as the user types.
fn reactions_panel<'a>(
    app: &'a App,
    item: slackline_core::Key,
    query: &str,
) -> Element<'a, Message> {
    let palette = app.palette;
    let needle = query.trim().trim_matches(':').to_lowercase();
    let mut grid = column![].spacing(4);
    let mut current = row!().spacing(4);
    let mut shown = 0;
    for name in COMMON_EMOJI {
        let shown_glyph =
            slackline_slack::mrkdwn::emoji_glyph(name, &slackline_slack::Names::default());
        if !needle.is_empty() && !name.contains(&needle) {
            continue;
        }
        current = current.push(
            button(text(shown_glyph).size(20.0).font(app.fonts.emoji))
                .width(38.0)
                .height(38.0)
                .style(quiet(palette))
                .on_press(Message::React(item.clone(), name.to_string(), false)),
        );
        shown += 1;
        if shown % 8 == 0 {
            grid = grid.push(std::mem::replace(&mut current, row!()));
        }
    }
    if shown % 8 != 0 {
        grid = grid.push(current);
    }
    let mut panel = column![].spacing(10);
    if let Some(item_state) = find_item(app, &item) {
        panel = panel.push(caption(
            &format!("React to {}", item_state.body.preview(60)),
            &palette,
        ));
    }
    panel = panel
        .push(
            text_input("Search emoji…", query)
                .on_input(Message::ReactionsQuery)
                .size(size::BODY)
                .padding([8.0, 10.0]),
        )
        .push(container(grid).height(240.0));
    shade_input(app, panel.padding(12), 376.0)
}

/// The item an overlay is about, if the window holds it.
fn find_item<'a>(app: &'a App, key: &slackline_core::Key) -> Option<&'a slackline_core::Item> {
    app.conversations
        .values()
        .flat_map(|view| view.items.iter())
        .find(|item| item.key == *key)
}

fn quiet(palette: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: matches!(status, button::Status::Hovered | button::Status::Pressed)
            .then_some(iced::Background::Color(palette.hover)),
        border: Border {
            radius: 8.0.into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

/// Settings: appearance, alerts and the AI provider.
fn settings_panel<'a>(app: &'a App) -> Element<'a, Message> {
    let palette = app.palette;
    let settings = &app.settings;
    let swatch = |accent: Accent, label: &str| -> Element<'a, Message> {
        let color = Palette::new(Appearance::Dark, accent).accent;
        button(
            row![
                container(iced::widget::space::vertical().width(14.0).height(14.0)).style(
                    move |_| container::Style {
                        background: Some(iced::Background::Color(color)),
                        border: Border {
                            radius: 7.0.into(),
                            ..Border::default()
                        },
                        ..container::Style::default()
                    }
                ),
                text(label.to_string()).size(size::BODY).color(palette.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([6.0, 8.0])
        .style(quiet(palette))
        .on_press(Message::SettingsAccent(accent))
        .into()
    };
    let toggles = |on: bool, label: &str, message: Message| -> Element<'a, Message> {
        button(
            row![
                text(label.to_string()).size(size::BODY).color(palette.text),
                iced::widget::space::horizontal().width(Length::Shrink),
                text(if on { "On" } else { "Off" })
                    .size(size::SMALL)
                    .color(if on { palette.accent } else { palette.muted }),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([6.0, 8.0])
        .style(quiet(palette))
        .on_press(message)
        .into()
    };
    let field = |label: &str,
                 value: &str,
                 hint: &str,
                 message: fn(String) -> Message|
     -> Element<'a, Message> {
        column![
            caption(label, &palette),
            text_input(hint, value)
                .on_input(message)
                .size(size::BODY)
                .padding([8.0, 10.0])
        ]
        .spacing(4)
        .into()
    };
    let appearance = |appearance: Appearance, label: &str| -> Element<'a, Message> {
        let picked = settings.appearance == appearance;
        button(
            text(format!("{label}{}", if picked { " ✓" } else { "" }))
                .size(size::BODY)
                .color(palette.text),
        )
        .padding([6.0, 10.0])
        .style(quiet(palette))
        .on_press(Message::SettingsAppearance(appearance))
        .into()
    };
    let ai: Element<'a, Message> = if settings.ai.enabled {
        column![
            field(
                "Provider address",
                &settings.ai.base_url,
                "https://your-provider.example/v1",
                |value| { Message::SettingsField(SettingsField::BaseUrl, value) }
            ),
            field("API key", &masked_key(app), "sk-…", |value| {
                Message::SettingsField(SettingsField::ApiKey, value)
            }),
            field(
                "Chat model",
                &settings.ai.chat_model,
                "the model that answers",
                |value| { Message::SettingsField(SettingsField::ChatModel, value) }
            ),
            field(
                "Transcription model (optional)",
                &settings.ai.transcription_model,
                "Speech to text stays off while empty",
                |value| Message::SettingsField(SettingsField::TranscriptionModel, value),
            ),
        ]
        .spacing(10)
        .into()
    } else {
        caption("Off. Turn it on to configure a provider.", &palette)
    };
    let content = column![
        text("Settings")
            .size(size::TITLE)
            .color(palette.text)
            .font(app.fonts.strong),
        caption("Accent", &palette),
        row![
            swatch(Accent::Mint, "Mint"),
            swatch(Accent::Ocean, "Ocean"),
            swatch(Accent::Amber, "Amber")
        ]
        .spacing(6),
        caption("Appearance", &palette),
        row![
            appearance(Appearance::Light, "Light"),
            appearance(Appearance::Dark, "Dark")
        ]
        .spacing(6),
        caption("Alerts", &palette),
        toggles(
            settings.sounds,
            "Play a sound for messages that need you",
            Message::SettingsSounds(!settings.sounds)
        ),
        toggles(
            settings.notifications,
            "Show desktop banners",
            Message::SettingsNotifications(!settings.notifications)
        ),
        caption("AI", &palette),
        toggles(
            settings.ai.enabled,
            "Conversation summaries and the assistant",
            Message::SettingsToggleAi(!settings.ai.enabled)
        ),
        ai,
        row![
            button(text("Save").color(palette.accent))
                .padding([8.0, 14.0])
                .style(quiet(palette))
                .on_press(Message::SettingsSaved),
            button(text("Close").color(palette.muted))
                .padding([8.0, 14.0])
                .style(quiet(palette))
                .on_press(Message::CloseOverlay),
        ]
        .spacing(8)
    ]
    .spacing(12)
    .padding(16);
    shade_input(app, content, 460.0)
}

/// The key is never shown back in full.
fn masked_key(app: &App) -> String {
    let key = app.settings.ai.api_key.expose();
    if key.is_empty() {
        String::new()
    } else {
        let kept: String = key
            .chars()
            .skip(key.chars().count().saturating_sub(4))
            .collect();
        format!("••••••{kept}")
    }
}

/// One image at a time, with the rest of the item's previews one arrow away.
fn image_viewer<'a>(app: &'a App, urls: &'a [String], index: usize) -> Element<'a, Message> {
    let palette = app.palette;
    let url: &str = urls.get(index).map(String::as_str).unwrap_or_default();
    let image: Element<'a, Message> = match app.images.get(url) {
        Some(handle) => iced::widget::image(handle.clone())
            .content_fit(iced::ContentFit::Contain)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        None => text("Loading…").color(palette.muted).into(),
    };
    let arrows = |label: &str, steps: i32| -> Element<'a, Message> {
        button(text(label.to_string()).size(22.0).color(palette.text))
            .padding([6.0, 14.0])
            .style(quiet(palette))
            .on_press(Message::ImageViewMove(steps))
            .into()
    };
    container(
        row![
            if index > 0 {
                arrows("‹", -1)
            } else {
                iced::widget::space::horizontal().width(52.0).into()
            },
            container(image)
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill),
            if index + 1 < urls.len() {
                arrows("›", 1)
            } else {
                iced::widget::space::horizontal().width(52.0).into()
            },
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |_| container::Style {
        background: Some(iced::Background::Color(Palette::fade(
            palette.background,
            0.96,
        ))),
        ..container::Style::default()
    })
    .into()
}

/// The emoji offered first.
pub const COMMON_EMOJI: [&str; 48] = [
    "thumbsup",
    "thumbsdown",
    "smile",
    "laughing",
    "joy",
    "sob",
    "heart",
    "eyes",
    "thinking",
    "mind_blown",
    "scream",
    "sweat_smile",
    "sunglasses",
    "tada",
    "fire",
    "rocket",
    "clap",
    "pray",
    "raised_hands",
    "wave",
    "muscle",
    "ok_hand",
    "handshake",
    "bulb",
    "star",
    "sparkles",
    "100",
    "boom",
    "zzz",
    "coffee",
    "pizza",
    "beer",
    "trophy",
    "medal",
    "gift",
    "balloon",
    "calendar",
    "clock",
    "hourglass",
    "bug",
    "wrench",
    "hammer",
    "computer",
    "white_check_mark",
    "x",
    "warning",
    "arrow_up",
    "arrow_down",
];
