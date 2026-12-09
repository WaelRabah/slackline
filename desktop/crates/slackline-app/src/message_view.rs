//! How one message is laid out: author, time, text, attachments and reactions.

use iced::widget::{button, column, container, mouse_area, row, text};
use iced::{Alignment, Border, Color, Element, Length};

use slackline_core::{Attachment, AttachmentKind, Item};

use crate::message::Message;
use crate::rich;
use crate::state::App;
use crate::theme::{Palette, size};

/// How a message relates to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Show the author line: the first message of a group, or a thread's start.
    pub first: bool,
    pub selected: bool,
}

impl App {
    /// The time of a message in the local zone.
    pub fn clock(&self, item: &Item) -> String {
        item.created
            .with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string()
    }

    /// The label of the day a message belongs to.
    pub fn day(&self, item: &Item) -> String {
        let local = item.created.with_timezone(&chrono::Local).date_naive();
        let today = chrono::Local::now().date_naive();
        if local == today {
            "Today".to_string()
        } else if local == today.pred_opt().unwrap_or(today) {
            "Yesterday".to_string()
        } else {
            local.format("%A %-d %B").to_string()
        }
    }
}

/// A day's name between messages.
pub fn day_separator<'a>(label: &str, palette: &Palette) -> Element<'a, Message> {
    let border = palette.border;
    row![
        container(iced::widget::rule::horizontal(1).style(move |_theme| {
            iced::widget::rule::Style {
                color: border,
                ..iced::widget::rule::default(_theme)
            }
        }))
        .height(1),
        text(label.to_string())
            .size(size::SMALL)
            .color(palette.muted),
        container(iced::widget::rule::horizontal(1).style(move |_theme| {
            iced::widget::rule::Style {
                color: border,
                ..iced::widget::rule::default(_theme)
            }
        }))
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .padding(iced::Padding {
        top: 14.0,
        right: 0.0,
        bottom: 6.0,
        left: 0.0,
    })
    .into()
}

/// One message.
pub fn message<'a>(app: &'a App, item: &'a Item, placement: Placement) -> Element<'a, Message> {
    let palette = &app.palette;
    let mut parts = Vec::new();
    if placement.first {
        let author = item
            .author
            .as_ref()
            .map(|key| app.person_name(key))
            .unwrap_or_else(|| "unknown".to_string());
        let own = item.author.as_ref().is_some_and(|author| app.is_me(author));
        let name = text(author)
            .size(size::BODY)
            .font(app.fonts.strong)
            .color(if own { palette.accent } else { palette.text });
        parts.push(
            row![
                name,
                text(app.clock(item)).size(size::SMALL).color(palette.faint),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        );
    }
    for element in rich::render(&item.body, size::BODY, palette.text, app.fonts, palette) {
        parts.push(element);
    }
    if !item.attachments.is_empty() {
        let mut cards = column!().spacing(4);
        for attachment in &item.attachments {
            cards = cards.push(attachment_card(app, item, attachment));
        }
        parts.push(cards.into());
    }
    if item.reply_count > 0 && placement.first {
        parts.push(
            row![
                text("↳").size(size::SMALL).color(palette.accent),
                text(format!("{} replies", item.reply_count))
                    .size(size::SMALL)
                    .color(palette.accent),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into(),
        );
    }
    if !item.reactions.is_empty() {
        parts.push(reactions(app, item));
    }
    column(parts)
        .spacing(4)
        .width(Length::Fill)
        .padding(iced::Padding {
            top: if placement.first { 6.0 } else { 1.0 },
            right: 0.0,
            bottom: if placement.first { 6.0 } else { 1.0 },
            left: 0.0,
        })
        .into()
}

/// A file, image or link below the message.
fn attachment_card<'a>(
    app: &'a App,
    item: &'a Item,
    attachment: &'a Attachment,
) -> Element<'a, Message> {
    let palette = &app.palette;
    if attachment.kind == AttachmentKind::Image && attachment.preview_url.is_some() {
        let url = attachment.preview_url.clone().unwrap_or_default();
        return match app.images.get(&url) {
            Some(handle) => mouse_area(
                container(
                    iced::widget::image(handle.clone())
                        .height(180.0)
                        .content_fit(iced::ContentFit::Contain),
                )
                .padding(2)
                .style(container_style(palette.raised)),
            )
            .on_press(Message::ImageView(item.key.clone()))
            .into(),
            None => container(
                text("Loading preview…")
                    .size(size::SMALL)
                    .color(palette.muted),
            )
            .padding([24.0, 12.0])
            .style(container_style(palette.raised))
            .into(),
        };
    }
    let kind = match attachment.kind {
        AttachmentKind::Video => "video",
        AttachmentKind::Audio => "audio",
        AttachmentKind::Document => "file",
        AttachmentKind::Other => "attachment",
        _ => "",
    };
    let label = if kind.is_empty() {
        attachment.title.clone()
    } else {
        format!("{kind}: {}", attachment.title)
    };
    let linked = attachment.link.is_some();
    let card = container(text(label).size(size::SMALL).color(if linked {
        palette.accent
    } else {
        palette.text
    }))
    .padding([6.0, 10.0])
    .style(container_style(palette.raised));
    match attachment.link.clone() {
        Some(url) => mouse_area(card).on_press(Message::OpenLink(url)).into(),
        None => card.into(),
    }
}

/// The reactions on a message; one click adds or removes yours.
fn reactions<'a>(app: &'a App, item: &'a Item) -> Element<'a, Message> {
    let palette = app.palette;
    let mut chips = row!().spacing(4);
    for reaction in &item.reactions {
        let glyph = slackline_slack::mrkdwn::emoji_glyph(
            &reaction.name,
            &slackline_slack::Names::default(),
        );

        let mine = reaction.includes_me;
        let tone = if mine { palette.accent } else { palette.muted };
        let emoji_face = app.fonts.emoji;
        let tone_count = tone;
        let glyph: iced::Element<'a, Message> = if glyph.starts_with(':') {
            text(glyph).size(size::SMALL).color(tone).into()
        } else {
            text(glyph).size(size::SMALL + 2.0).font(emoji_face).into()
        };
        let label = row![
            glyph,
            text(reaction.count.to_string())
                .size(size::SMALL)
                .color(tone_count)
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        let fill = if mine {
            Palette::fade(palette.accent, 0.12)
        } else {
            palette.raised
        };
        let edge = if mine { palette.accent } else { palette.border };
        chips = chips.push(
            button(label)
                .padding([2.0, 8.0])
                .on_press(Message::React(
                    item.key.clone(),
                    reaction.name.clone(),
                    mine,
                ))
                .style(move |_, _| button::Style {
                    background: Some(iced::Background::Color(fill)),
                    text_color: tone,
                    border: Border {
                        radius: 10.0.into(),
                        width: 1.0,
                        color: edge,
                    },
                    ..Default::default()
                }),
        );
    }
    let faint = palette.faint;
    let add = button(text("+").size(size::SMALL).color(faint))
        .padding([2.0, 6.0])
        .on_press(Message::ReactionsOpen(item.key.clone()))
        .style(|_, _| button::Style {
            background: None,
            border: Border::default(),
            ..Default::default()
        });
    row![chips, add].spacing(4).into()
}

/// A card look: a flat surface with a soft corner.
pub fn container_style(background: Color) -> impl Fn(&iced::Theme) -> container::Style {
    move |_| container::Style {
        background: Some(iced::Background::Color(background)),
        border: Border {
            radius: 6.0.into(),
            ..Border::default()
        },
        ..container::Style::default()
    }
}
