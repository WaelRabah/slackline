//! Rich text shared by every source.
//!
//! Sources translate their own markup (Slack mrkdwn, GitLab or Monday markdown) into
//! this tree once; clients and the transcript builder never parse source markup.

use serde::{Deserialize, Serialize};

/// A document made of blocks. An empty document has no blocks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichText {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
}

/// One block of a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    Paragraph(Vec<Span>),
    Code {
        text: String,
        language: Option<String>,
    },
    Quote(Vec<Block>),
    List {
        ordered: bool,
        items: Vec<RichText>,
    },
}

/// A run of text with one style. Links only ever use schemes from [`safe_link`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub text: String,
    #[serde(default, skip_serializing_if = "Style::is_plain")]
    pub style: Style,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<Mention>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Style {
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub strike: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub code: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Style {
    pub const BOLD: Self = Self {
        bold: true,
        italic: false,
        strike: false,
        code: false,
    };
    pub const CODE: Self = Self {
        bold: false,
        italic: false,
        strike: false,
        code: true,
    };

    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

/// A reference to a person, a space, a group, or a broadcast such as `@channel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mention {
    Person(super::Key),
    Space(super::Key),
    Group { id: String, name: String },
    Here,
    Channel,
    Everyone,
}

impl Span {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: Style::default(),
            link: None,
            mention: None,
        }
    }

    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Self {
            style,
            ..Self::text(text)
        }
    }
}

impl Block {
    pub fn paragraph(spans: Vec<Span>) -> Self {
        Self::Paragraph(spans)
    }

    pub fn plain_text_is_empty(&self) -> bool {
        self.plain_text().trim().is_empty()
    }

    pub fn plain_text(&self) -> String {
        match self {
            Self::Paragraph(spans) => spans.iter().map(|span| span.text.as_str()).collect(),
            Self::Code { text, .. } => text.clone(),
            Self::Quote(blocks) => blocks
                .iter()
                .map(Block::plain_text)
                .collect::<Vec<_>>()
                .join("\n"),
            Self::List { items, .. } => items
                .iter()
                .map(RichText::plain_text)
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

impl RichText {
    /// A single unstyled paragraph; empty input yields an empty document.
    pub fn plain(text: impl Into<String>) -> Self {
        let text = text.into();
        if text.is_empty() {
            Self::default()
        } else {
            Self {
                blocks: vec![Block::Paragraph(vec![Span::text(text)])],
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.iter().all(Block::plain_text_is_empty)
    }

    /// The readable text of the document, one line per top-level block.
    pub fn plain_text(&self) -> String {
        self.blocks
            .iter()
            .map(Block::plain_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A single-line preview, cut to `max` characters. Message text, so never log it.
    pub fn preview(&self, max: usize) -> String {
        let flat: String = self
            .plain_text()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        truncate(&flat, max)
    }

    pub fn mentions(&self) -> Vec<Mention> {
        let mut found = Vec::new();
        self.collect_mentions(&mut found);
        found
    }

    fn collect_mentions(&self, found: &mut Vec<Mention>) {
        for block in &self.blocks {
            match block {
                Block::Paragraph(spans) => {
                    found.extend(spans.iter().filter_map(|s| s.mention.clone()))
                }
                Block::Code { .. } => {}
                Block::Quote(blocks) => {
                    for inner in blocks {
                        if let Block::Paragraph(spans) = inner {
                            found.extend(spans.iter().filter_map(|s| s.mention.clone()));
                        }
                    }
                }
                Block::List { items, .. } => {
                    for item in items {
                        item.collect_mentions(found);
                    }
                }
            }
        }
    }
}

/// Whether `text` contains a mention of `person`.
pub fn mention_in_text(text: &RichText, person: &super::Key) -> bool {
    text.mentions()
        .iter()
        .any(|m| matches!(m, Mention::Person(key) if key == person))
}

/// Keeps only link targets a client may follow: `http`, `https` and `mailto`.
///
/// Workspace text can inject anything, so unknown schemes, whitespace and control
/// characters are refused.
pub fn safe_link(url: &str) -> Option<String> {
    let (scheme, _) = url.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    let allowed = matches!(scheme.as_str(), "http" | "https" | "mailto");
    let clean = !url.is_empty()
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && !url.contains('\\');
    (allowed && clean).then(|| url.to_string())
}

/// Cuts `text` to at most `max` characters, marking the cut with an ellipsis.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_joins_blocks() {
        let doc = RichText {
            blocks: vec![
                Block::Paragraph(vec![
                    Span::styled("bold", Style::BOLD),
                    Span::text(" and "),
                    Span::styled("code", Style::CODE),
                ]),
                Block::Code {
                    text: "ls -l".into(),
                    language: None,
                },
            ],
        };
        assert_eq!(doc.plain_text(), "bold and code\nls -l");
        assert!(!doc.is_empty());
        assert!(RichText::plain("").is_empty());
        assert_eq!(RichText::plain("hi").preview(40), "hi");
    }

    #[test]
    fn plain_style_is_omitted_from_json() {
        let json = serde_json::to_string(&Span::text("hi")).unwrap();
        assert_eq!(json, r#"{"text":"hi"}"#);
        let styled = serde_json::to_string(&Span::styled("hi", Style::BOLD)).unwrap();
        assert_eq!(styled, r#"{"text":"hi","style":{"bold":true}}"#);
    }

    #[test]
    fn missing_optional_fields_deserialize() {
        let block: Block = serde_json::from_str(r#"{"paragraph":[{"text":"a"}]}"#).unwrap();
        assert_eq!(block, Block::paragraph(vec![Span::text("a")]));
        let doc: RichText = serde_json::from_str("{}").unwrap();
        assert!(doc.is_empty());
    }

    #[test]
    fn previews_collapse_whitespace_and_truncate() {
        let doc = RichText::plain("one\n\ttwo   three");
        assert_eq!(doc.preview(40), "one two three");
        assert_eq!(doc.preview(8), "one two…");
    }

    #[test]
    fn mentions_are_found_in_nested_blocks() {
        let person =
            super::super::Key::new(super::super::AccountId::parse("slack:T1").unwrap(), "U1");
        let doc = RichText {
            blocks: vec![Block::List {
                ordered: false,
                items: vec![RichText {
                    blocks: vec![Block::quote_mention(person.clone())],
                }],
            }],
        };
        assert!(mention_in_text(&doc, &person));
        assert!(!mention_in_text(&RichText::plain("U1"), &person));
    }

    #[test]
    fn only_web_and_mail_links_are_safe() {
        assert_eq!(
            safe_link("https://example.test/a?b=1").as_deref(),
            Some("https://example.test/a?b=1")
        );
        assert_eq!(
            safe_link("HTTPS://example.test").as_deref(),
            Some("HTTPS://example.test")
        );
        assert_eq!(
            safe_link("mailto:a@b.test").as_deref(),
            Some("mailto:a@b.test")
        );
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "slack://channel",
            "https://a b",
            "https://a\nb",
            "https://a\\b",
            "example.test",
        ] {
            assert!(safe_link(bad).is_none(), "{bad:?} should be refused");
        }
    }

    impl Block {
        fn quote_mention(person: super::super::Key) -> Self {
            Self::Quote(vec![Self::Paragraph(vec![Span {
                text: "@me".into(),
                style: Style::default(),
                link: None,
                mention: Some(Mention::Person(person)),
            }])])
        }
    }
}
