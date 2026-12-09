//! Rendering the shared rich text: styles, code, quotes, lists and links.

use iced::border::Radius;
use iced::font::{Font, Style as FontStyle, Weight};
use iced::widget::{column, container, rich_text, row, rule, text};
use iced::{Alignment, Border, Color, Element, Length, Padding};

use slackline_core::{Block, RichText, Span, Style};

use crate::message::Message;
use crate::theme::Palette;

/// The fonts: the system text face in three weights, and a monospace face.
#[derive(Debug, Clone, Copy)]
pub struct Fonts {
    pub body: Font,
    pub strong: Font,
    pub emphasis: Font,
    pub code: Font,
    /// The system's color emoji face.
    pub emoji: Font,
}

impl Fonts {
    pub const fn system() -> Self {
        const BODY: Font = Font::DEFAULT;
        Self {
            body: BODY,
            strong: Font {
                weight: Weight::Semibold,
                ..BODY
            },
            emphasis: Font {
                style: FontStyle::Italic,
                ..BODY
            },
            code: Font::MONOSPACE,
            emoji: Font {
                family: iced::font::Family::Name("Apple Color Emoji"),
                ..BODY
            },
        }
    }
}

/// Builds the widgets for a document.
pub fn render<'a>(
    document: &'a RichText,
    size: f32,
    color: Color,
    fonts: Fonts,
    palette: &Palette,
) -> Vec<Element<'a, Message>> {
    document
        .blocks
        .iter()
        .map(|block| render_block(block, size, color, fonts, palette))
        .collect()
}

fn render_block<'a>(
    block: &'a Block,
    size: f32,
    color: Color,
    fonts: Fonts,
    palette: &Palette,
) -> Element<'a, Message> {
    match block {
        Block::Paragraph(spans) => paragraph(spans, size, color, fonts, palette),
        Block::Code {
            text: code,
            language,
        } => {
            let body = text(code.as_str())
                .font(fonts.code)
                .size(size - 1.0)
                .color(color)
                .width(Length::Fill);
            let code = palette.code;
            let body: Element<'a, Message> = match language {
                Some(language) => column![
                    text(language.as_str())
                        .size(size - 3.5)
                        .color(palette.faint)
                        .font(fonts.code),
                    body
                ]
                .spacing(4)
                .into(),
                None => body.into(),
            };
            container(
                container(body)
                    .padding([8.0, 10.0])
                    .style(move |_| container::Style {
                        background: Some(iced::Background::Color(code)),
                        border: Border {
                            radius: Radius::from(6.0),
                            ..Border::default()
                        },
                        ..container::Style::default()
                    }),
            )
            .width(Length::Fill)
            .into()
        }
        Block::Quote(blocks) => {
            let quote_color = palette.muted;
            let quote_accent = palette.accent;
            let body: Element<'a, Message> = column(
                blocks
                    .iter()
                    .map(|block| render_block(block, size, quote_color, fonts, palette)),
            )
            .spacing(4)
            .into();
            row![
                rule::vertical(2).style(move |_| rule::Style {
                    color: quote_accent,
                    fill_mode: rule::FillMode::Percent(100.0),
                    radius: Radius::from(1.0),
                    snap: false,
                }),
                container(body).padding(iced::Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 10.0
                }),
            ]
            .spacing(0)
            .align_y(Alignment::Center)
            .into()
        }
        Block::List { ordered, items } => column(items.iter().enumerate().map(|(index, item)| {
            let marker = if *ordered {
                format!("{}.", index + 1)
            } else {
                "•".to_string()
            };
            let body: Element<'a, Message> = column(
                item.blocks
                    .iter()
                    .map(|block| render_block(block, size, color, fonts, palette)),
            )
            .spacing(4)
            .into();
            row![text(marker).size(size).color(palette.faint).width(18), body]
                .spacing(4)
                .align_y(Alignment::Start)
                .into()
        }))
        .spacing(2)
        .into(),
    }
}

fn paragraph<'a>(
    spans: &'a [Span],
    size: f32,
    color: Color,
    fonts: Fonts,
    palette: &Palette,
) -> Element<'a, Message> {
    let accent = palette.accent;
    let highlight = palette.code;
    let mut mapped: Vec<iced::widget::text::Span<'static, String>> = Vec::new();
    for span in spans.iter().filter(|span| !span.text.is_empty()) {
        // Emoji are set apart so they take the emoji face: the text face has plain
        // symbols for some of them and would otherwise win.
        for (text, is_emoji) in split_emoji(&span.text) {
            let mut out = iced::widget::text::Span::new(text).size(size).color(color);
            if is_emoji {
                mapped.push(out.font(fonts.emoji));
                continue;
            }
            if let Some(font) = font_for(span.style, fonts) {
                out = out.font(font);
            }
            if span.style.strike {
                out = out.strikethrough(true);
            }
            if span.style.code {
                out = out
                    .font(fonts.code)
                    .size(size - 1.0)
                    .background(highlight)
                    .border(Border {
                        radius: Radius::from(3.0),
                        ..Border::default()
                    })
                    .padding(Padding::new(2.0));
            }
            if let Some(link) = &span.link {
                out = out.link(link.clone()).underline(true).color(accent);
            } else if span.mention.is_some() {
                out = out.color(accent).font(fonts.strong);
            }
            mapped.push(out);
        }
    }
    rich_text(mapped)
        .on_link_click(|link: String| Message::OpenLink(link))
        .into()
}

fn font_for(style: Style, fonts: Fonts) -> Option<Font> {
    match (style.bold, style.italic) {
        (true, _) => Some(fonts.strong),
        (false, true) => Some(fonts.emphasis),
        (false, false) => None,
    }
}

/// Whether a character is drawn by the emoji face.
pub fn is_emoji(character: char) -> bool {
    let code = character as u32;
    (0x1_F000..=0x1_FAFF).contains(&code)
        || (0x2600..=0x27BF).contains(&code)
        || (0x2B00..=0x2BFF).contains(&code)
        || (0x2190..=0x21FF).contains(&code)
        || matches!(
            code,
            0x203C
                | 0x2049
                | 0x2122
                | 0x2139
                | 0x2328
                | 0x23CF
                | 0x24C2
                | 0x3030
                | 0x303D
                | 0x3297
                | 0x3299
        )
        || (0x231A..=0x231B).contains(&code)
        || (0x23E9..=0x23FA).contains(&code)
        || (0x1F1E6..=0x1F1FF).contains(&code)
}

/// Splits text into runs of emoji and of other characters.
///
/// The variation selector, the joiner and skin tones belong to the run before them.
pub fn split_emoji(text: &str) -> Vec<(String, bool)> {
    let mut runs: Vec<(String, bool)> = Vec::new();
    for character in text.chars() {
        let code = character as u32;
        let attaches =
            matches!(code, 0xFE0F | 0xFE0E | 0x200D) || (0x1F3FB..=0x1F3FF).contains(&code);
        let emoji = if attaches {
            runs.last().map(|run| run.1).unwrap_or(false)
        } else {
            is_emoji(character)
        };
        match runs.last_mut() {
            Some(run) if run.1 == emoji => run.0.push(character),
            _ => runs.push((character.to_string(), emoji)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_runs_are_separated_from_text() {
        assert_eq!(
            split_emoji("a ☕\u{FE0F} b 👍🏽 🇺🇸!"),
            vec![
                ("a ".to_string(), false),
                ("☕\u{FE0F}".to_string(), true),
                (" b ".to_string(), false),
                ("👍🏽".to_string(), true),
                (" ".to_string(), false),
                ("🇺🇸".to_string(), true),
                ("!".to_string(), false),
            ]
        );
        assert!(split_emoji("").is_empty());
        assert!(!is_emoji('x'));
        assert!(is_emoji('☀'));
    }
}
