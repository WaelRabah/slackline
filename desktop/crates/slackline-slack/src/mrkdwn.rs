//! Slack mrkdwn to the shared rich text.
//!
//! Slack's markup is not full Markdown: emphasis uses single characters, styles do not
//! nest, and links, mentions and dates arrive as `<...>` control tokens. Text inside
//! code stays literal, because commands must stay copyable.

use std::collections::HashMap;

use slackline_core::{AccountId, Block, Key, Mention, RichText, Span, Style, safe_link, truncate};

/// Names used to resolve mentions, plus workspace emoji aliases.
#[derive(Debug, Clone, Default)]
pub struct Names {
    /// Person id to display name.
    pub users: HashMap<String, String>,
    /// Conversation id to channel name.
    pub channels: HashMap<String, String>,
    /// Emoji alias name to its target, as returned by `emoji.list`.
    pub aliases: HashMap<String, String>,
}

pub fn parse(text: &str, names: &Names, account: &AccountId) -> RichText {
    RichText {
        blocks: parse_blocks(&clean(text), names, account),
    }
}

/// Collects lines into the block being written, and finishes blocks in order.
#[derive(Default)]
struct Collector {
    blocks: Vec<Block>,
    paragraph: Vec<String>,
    quote: Vec<String>,
    list: Option<(bool, Vec<RichText>)>,
}

impl Collector {
    fn start_list_item(&mut self, ordered: bool, body: String, names: &Names, account: &AccountId) {
        let item = RichText {
            blocks: vec![paragraph(&[body], names, account)],
        };
        match &mut self.list {
            Some((current, items)) if *current == ordered => items.push(item),
            // A list of the other kind starts a new block.
            _ => {
                if let Some((ordered, items)) = self.list.take() {
                    self.blocks.push(Block::List { ordered, items });
                }
                self.list = Some((ordered, vec![item]));
            }
        }
    }

    /// Ends every open block except the one named by `keep`.
    fn flush(&mut self, keep: Kept, names: &Names, account: &AccountId) {
        if !matches!(keep, Kept::Paragraph) && !self.paragraph.is_empty() {
            let lines = std::mem::take(&mut self.paragraph);
            self.blocks.push(paragraph(&lines, names, account));
        }
        if !matches!(keep, Kept::Quote) && !self.quote.is_empty() {
            let lines = std::mem::take(&mut self.quote);
            self.blocks
                .push(Block::Quote(vec![paragraph(&lines, names, account)]));
        }
        if !matches!(keep, Kept::List)
            && let Some((ordered, items)) = self.list.take()
        {
            self.blocks.push(Block::List { ordered, items });
        }
    }

    fn flush_all(&mut self, names: &Names, account: &AccountId) {
        self.flush(Kept::None, names, account);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    None,
    Paragraph,
    Quote,
    List,
}

/// One paragraph from lines, joined with line breaks.
fn paragraph(lines: &[String], names: &Names, account: &AccountId) -> Block {
    let mut spans = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            spans.push(Span::text("\n"));
        }
        spans.extend(inline(line, names, account));
    }
    Block::Paragraph(spans)
}

fn parse_blocks(text: &str, names: &Names, account: &AccountId) -> Vec<Block> {
    let mut out = Collector::default();
    let mut code: Vec<String> = Vec::new();
    let mut fenced = false;
    let mut language: Option<String> = None;
    for line in text.split('\n').map(str::to_string) {
        let trimmed = line.trim_start();
        if fenced {
            if trimmed.starts_with("```") {
                out.blocks.push(Block::Code {
                    text: code.join("\n"),
                    language: language.take(),
                });
                code.clear();
                fenced = false;
            } else {
                code.push(line.clone());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("```") {
            let rest = rest.trim();
            out.flush_all(names, account);
            if !rest.is_empty() && rest.ends_with("```") {
                out.blocks.push(Block::Code {
                    text: rest.trim_end_matches("```").trim_end().to_string(),
                    language: None,
                });
            } else if rest.is_empty()
                || (!rest.contains([' ', '\t', '`']) && !rest.starts_with(':'))
            {
                // The language tag on the opening fence names the block.
                fenced = true;
                language = (!rest.is_empty()).then(|| rest.to_string());
            } else {
                out.flush(Kept::Paragraph, names, account);
                out.paragraph.push(line);
            }
            continue;
        }
        let quote_line = trimmed
            .strip_prefix('>')
            .filter(|rest| rest.is_empty() || rest.starts_with(' '));
        let bullet = ["- ", "* ", "• "]
            .iter()
            .find_map(|marker| trimmed.strip_prefix(marker));
        let digits = trimmed.len()
            - trimmed
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        let numbered = if digits > 0 && trimmed[digits..].starts_with(['.', ')']) {
            Some(trimmed[digits + 1..].trim_start())
        } else {
            None
        };
        if let Some(rest) = quote_line {
            out.flush(Kept::Quote, names, account);
            out.quote.push(rest.trim_start().to_string());
        } else if let Some(item) = bullet.or(numbered) {
            out.flush(Kept::List, names, account);
            out.start_list_item(numbered.is_some(), item.to_string(), names, account);
        } else if trimmed.is_empty() {
            out.flush_all(names, account);
        } else {
            out.flush(Kept::Paragraph, names, account);
            out.paragraph.push(line);
        }
    }
    if fenced {
        out.blocks.push(Block::Code {
            text: code.join("\n"),
            language,
        });
    }
    out.flush_all(names, account);
    out.blocks
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

/// One line of inline markup. Controls and references never produce terminal escapes.
fn inline(text: &str, names: &Names, account: &AccountId) -> Vec<Span> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut plain = String::new();
    let mut index = 0;
    while index < chars.len() {
        let matched = match chars[index] {
            '`' => inline_code(&chars, index)
                .or_else(|| open_code(&chars, index))
                .map(|(code, next)| {
                    flush_plain(&mut plain, &mut spans);
                    spans.push(Span::styled(code, Style::CODE));
                    next
                }),
            '<' => control_token(&chars, index, names, account).map(|(spans_found, next)| {
                flush_plain(&mut plain, &mut spans);
                spans.extend(spans_found);
                next
            }),
            '*' | '_' | '~' => emphasis(&chars, index, names).map(|(inner, next)| {
                flush_plain(&mut plain, &mut spans);
                spans.extend(inner);
                next
            }),
            ':' => emoji_at(&chars, index, names).map(|(glyph, next)| {
                plain.push_str(&glyph);
                next
            }),
            'h' => bare_link(&chars, index).map(|(label, target, next)| {
                flush_plain(&mut plain, &mut spans);
                spans.push(Span {
                    text: label,
                    style: Style::default(),
                    link: Some(target),
                    mention: None,
                });
                next
            }),
            _ => None,
        };
        match matched {
            Some(next) => index = next,
            None => {
                plain.push(chars[index]);
                index += 1;
            }
        }
    }
    flush_plain(&mut plain, &mut spans);
    spans
}

fn flush_plain(plain: &mut String, spans: &mut Vec<Span>) {
    if !plain.is_empty() {
        spans.push(Span::text(std::mem::take(plain)));
    }
}

fn inline_code(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut end = start + 1;
    while end < chars.len() && chars[end] != '`' && chars[end] != '\n' {
        end += 1;
    }
    (end < chars.len() && chars[end] == '`' && end > start + 1).then(|| {
        let code: String = chars[start + 1..end].iter().collect();
        (code, end + 1)
    })
}

/// An unterminated code span keeps everything to the end of the line literal.
fn open_code(chars: &[char], start: usize) -> Option<(String, usize)> {
    let end = chars.iter().position(|&c| c == '\n').unwrap_or(chars.len());
    (end > start + 1).then(|| (chars[start..end].iter().collect(), end))
}

fn control_token(
    chars: &[char],
    start: usize,
    names: &Names,
    account: &AccountId,
) -> Option<(Vec<Span>, usize)> {
    let mut end = start + 1;
    while end < chars.len() && chars[end] != '>' && chars[end] != '\n' {
        end += 1;
    }
    if end >= chars.len() || chars[end] != '>' {
        return None;
    }
    let inner: String = chars[start + 1..end].iter().collect();
    let next = end + 1;
    let mention = |text: String, mention: Option<Mention>| {
        vec![Span {
            text,
            style: Style::BOLD,
            link: None,
            mention,
        }]
    };
    let (id, label) = inner.split_once('|').unwrap_or((&inner, ""));
    if let Some(id) = id.strip_prefix('@') {
        let name = if label.is_empty() {
            names
                .users
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.to_string())
        } else {
            label.to_string()
        };
        let text = clean(&format!("@{name}"));
        return Some((
            mention(
                text,
                Some(Mention::Person(Key::new(account.clone(), id.to_string()))),
            ),
            next,
        ));
    }
    if let Some(id) = id.strip_prefix('#') {
        let name = if label.is_empty() {
            names
                .channels
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.to_string())
        } else {
            label.to_string()
        };
        return Some((
            mention(
                clean(&format!("#{name}")),
                Some(Mention::Space(Key::new(account.clone(), id.to_string()))),
            ),
            next,
        ));
    }
    match inner.as_str() {
        "!here" => return Some((mention("@here".into(), Some(Mention::Here)), next)),
        "!channel" => return Some((mention("@channel".into(), Some(Mention::Channel)), next)),
        "!everyone" => return Some((mention("@everyone".into(), Some(Mention::Everyone)), next)),
        _ => {}
    }
    if inner.starts_with("!subteam^") {
        let label = inner.rsplit('|').next().unwrap_or("");
        if label.is_empty() || !inner.contains('|') {
            return Some((vec![Span::text(format!("<{inner}>"))], next));
        }
        return Some((
            vec![Span {
                text: clean(label),
                style: Style::BOLD,
                link: None,
                mention: Some(Mention::Group {
                    id: inner
                        .split('^')
                        .nth(1)
                        .unwrap_or("")
                        .split('|')
                        .next()
                        .unwrap_or("")
                        .to_string(),
                    name: clean(label),
                }),
            }],
            next,
        ));
    }
    if inner.starts_with("!date^") {
        return Some((vec![Span::text(date_token(&inner))], next));
    }
    if inner.starts_with("http://") || inner.starts_with("https://") || inner.starts_with("mailto:")
    {
        let (target, label) = inner.split_once('|').unwrap_or((&inner, ""));
        let fallback = truncate(target, 60);
        let shown = if label.trim().is_empty() {
            fallback
        } else {
            clean(label.trim())
        };
        return Some((
            vec![Span {
                text: shown,
                style: Style::default(),
                link: safe_link(target),
                mention: None,
            }],
            next,
        ));
    }
    // Anything else in angle brackets is shown literally.
    Some((vec![Span::text(format!("<{inner}>"))], next))
}

/// `<!date^seconds^format|fallback>`, or without a fallback.
fn date_token(inner: &str) -> String {
    let mut parts = inner.split('^');
    parts.next();
    let seconds = parts.next().unwrap_or("");
    let fallback = inner
        .rsplit_once('|')
        .map(|(_, fallback)| fallback)
        .unwrap_or("")
        .to_string();
    if !fallback.is_empty() {
        return clean(&fallback);
    }
    seconds
        .parse::<i64>()
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%a %b %-d, %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| format!("<{inner}>"))
}

fn emphasis(chars: &[char], start: usize, names: &Names) -> Option<(Vec<Span>, usize)> {
    let marker = chars[start];
    let boundary = |c: char| " \t([{\"'-,!?;:".contains(c);
    if start > 0 && !boundary(chars[start - 1]) {
        return None;
    }
    let mut end = start + 1;
    while end < chars.len() && chars[end] != marker {
        end += 1;
    }
    if end >= chars.len() || end == start + 1 {
        return None;
    }
    let inner: String = chars[start + 1..end].iter().collect();
    if inner.starts_with([' ', '\t']) || inner.ends_with([' ', '\t']) || inner.contains('\n') {
        return None;
    }
    // Styles do not nest: the inner text is only emoji-converted.
    let style = match marker {
        '*' => Style::BOLD,
        '~' => Style {
            strike: true,
            ..Style::default()
        },
        _ => Style {
            italic: true,
            ..Style::default()
        },
    };
    let text = emojify(&inner, names);
    Some((vec![Span::styled(text, style)], end + 1))
}

fn bare_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    let rest: String = chars[start..].iter().collect();
    let prefix = ["https://", "http://"]
        .into_iter()
        .find(|p| rest.starts_with(p))?;
    let mut end = prefix.chars().count();
    let chars_vec: Vec<char> = rest.chars().collect();
    while end < chars_vec.len() && !matches!(chars_vec[end], ' ' | '\t' | '<' | '>') {
        end += 1;
    }
    // Only strip punctuation that commonly follows a pasted link; colons stay.
    while end > prefix.len() && ".,;!?)]}".contains(chars_vec[end - 1]) {
        end -= 1;
    }
    let target: String = chars_vec[..end].iter().collect();
    let safe = safe_link(&target)?;
    Some((target, safe, start + end))
}

fn emoji_at(chars: &[char], start: usize, names: &Names) -> Option<(String, usize)> {
    if chars[start] != ':' {
        return None;
    }
    let mut end = start + 1;
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '+' | '.' | '-'))
    {
        end += 1;
    }
    // A skin tone follows as a second shortcode: :wave::skin-tone-4:.
    let suffix: String = chars[end..(end + 14).min(chars.len())].iter().collect();
    if matches!(
        suffix.as_str(),
        "::skin-tone-2:"
            | "::skin-tone-3:"
            | "::skin-tone-4:"
            | "::skin-tone-5:"
            | "::skin-tone-6:"
    ) {
        // The suffix ends with its own closing colon.
        let name: String = chars[start + 1..end + 13].iter().collect();
        return Some((emoji_glyph(&name, names), end + 14));
    }
    if chars.get(end) != Some(&':') || end == start + 1 {
        return None;
    }
    let name: String = chars[start + 1..end].iter().collect();
    Some((emoji_glyph(&name, names), end + 1))
}

/// Replaces every `:shortcode:` that resolves. Code and links keep their contents.
pub fn emojify(text: &str, names: &Names) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        match emoji_at(&chars, index, names) {
            Some((glyph, next)) => {
                out.push_str(&glyph);
                index = next;
            }
            None => {
                out.push(chars[index]);
                index += 1;
            }
        }
    }
    out
}

/// The Unicode emoji for a Slack shortcode, with workspace aliases and skin tones.
/// Unresolvable names keep their `:name:` form.
pub fn emoji_glyph(name: &str, names: &Names) -> String {
    let original = format!(":{name}:");
    // Slack writes a skin tone as a second shortcode: :wave::skin-tone-4:.
    if let Some((base, tone)) = name.split_once("::skin-tone-") {
        let mut digits = tone.chars();
        if let (Some(tone @ '2'..='6'), None) = (digits.next(), digits.next()) {
            let glyph = emoji_base(base, names);
            let mut chars = glyph.chars();
            if let Some(first) = chars.next() {
                if !glyph.starts_with(':') {
                    let modifier =
                        char::from_u32(0x1F3FB + (tone as u32 - '2' as u32)).unwrap_or('\u{1F3FB}');
                    // The variation selector between the base and what follows is dropped.
                    let rest = chars.as_str().trim_start_matches('\u{FE0F}');
                    return format!("{first}{modifier}{rest}");
                }
            }
        }
        return original;
    }
    emoji_base(name, names)
}

/// The emoji for a name without a skin tone, following workspace aliases.
fn emoji_base(name: &str, names: &Names) -> String {
    let original = format!(":{name}:");
    let mut current = name.to_string();
    // Alias chains are followed a bounded number of times.
    for _ in 0..16 {
        match names.aliases.get(&current) {
            Some(value) => match value.strip_prefix("alias:") {
                Some(target) => current = target.to_string(),
                // A workspace image emoji overrides the standard name.
                None => return original,
            },
            None => {
                if let Some(emoji) = shortcode(&current) {
                    return presented(emoji);
                }
                // Slack writes :flag-us:; Unicode tables use :us:.
                return current
                    .strip_prefix("flag-")
                    .and_then(emojis::get_by_shortcode)
                    .map(|emoji| presented(emoji.as_str()))
                    .unwrap_or(original);
            }
        }
    }
    original
}

/// Slack names the emoji table does not list under any of its shortcodes.
const SLACK_ALIASES: &[(&str, &str)] = &[
    ("mind_blown", "exploding_head"),
    ("medal", "medal_sports"),
    ("clock", "clock3"),
];

/// An emoji followed by the selector that asks for its picture form.
///
/// Older symbols such as a hot beverage also exist as plain text, and a text font
/// would show that form. Emoji from the newer blocks have no text form.
fn presented(emoji: &str) -> String {
    let text_form = emoji.chars().all(|c| (c as u32) < 0x1_F000) && !emoji.contains('\u{FE0F}');
    if text_form {
        format!("{emoji}\u{FE0F}")
    } else {
        emoji.to_string()
    }
}

/// Looks a name up among every name an emoji goes by, not only its first one.
///
/// Slack's names often differ from the standard one: `coffee` for the hot beverage,
/// `tada` for the party popper. The emoji table lists those as further shortcodes.
/// A few it misses are in [`SLACK_ALIASES`].
fn shortcode(name: &str) -> Option<&'static str> {
    static NAMES: std::sync::LazyLock<HashMap<String, &'static str>> =
        std::sync::LazyLock::new(|| {
            let mut names: HashMap<String, &'static str> = HashMap::new();
            // An emoji's own shortcode wins: a later emoji listing the same further
            // shortcode must not take the name over.
            for emoji in emojis::iter() {
                if let Some(primary) = emoji.shortcode() {
                    names.insert(primary.to_string(), emoji.as_str());
                }
            }
            for emoji in emojis::iter() {
                for code in emoji.shortcodes() {
                    names.entry(code.to_string()).or_insert(emoji.as_str());
                }
            }
            names
        });
    let name = SLACK_ALIASES
        .iter()
        .find(|(slack, _)| *slack == name)
        .map_or(name, |(_, standard)| *standard);
    NAMES.get(name).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountId {
        AccountId::parse("slack:T1").unwrap()
    }

    fn names() -> Names {
        Names {
            users: HashMap::from([("U1".to_string(), "Alice".to_string())]),
            channels: HashMap::from([("C9".to_string(), "general".to_string())]),
            aliases: HashMap::from([("party-parrot".to_string(), "alias:parrot".to_string())]),
        }
    }

    fn spans_of(text: &str) -> Vec<Span> {
        match parse(text, &names(), &account()).blocks.as_slice() {
            [Block::Paragraph(spans)] => spans.clone(),
            other => panic!("expected one paragraph, found {other:?}"),
        }
    }

    fn plain(text: &str) -> String {
        parse(text, &names(), &account()).plain_text()
    }

    #[test]
    fn emphasis_uses_slack_rules() {
        let spans = spans_of("*bold* _italic_ ~gone~");
        assert_eq!(spans[0].text, "bold");
        assert!(spans[0].style.bold);
        assert_eq!(spans[2].text, "italic");
        assert!(spans[2].style.italic);
        assert_eq!(spans[4].text, "gone");
        assert!(spans[4].style.strike);
        // A marker after a letter, or only one marker: literal text.
        assert_eq!(
            plain("x*3*4 snake_case a_b (2*3*4)"),
            "x*3*4 snake_case a_b (2*3*4)"
        );
        // A line starting with "* " is a bullet, as in Slack.
        let blocks = parse("* item", &names(), &account()).blocks;
        assert!(matches!(&blocks[0], Block::List { .. }));
        assert_eq!(spans_of("**")[0].text, "**");
    }

    #[test]
    fn code_keeps_its_literal_contents() {
        let spans = spans_of("run `rm -rf *tmp* <@U1>` then `:smile:");
        assert_eq!(spans[1].text, "rm -rf *tmp* <@U1>");
        assert!(spans[1].style.code);
        assert!(spans[1].mention.is_none());
        // An unterminated code span stays literal to the end of the line.
        assert_eq!(spans[2].text, " then ");
        assert_eq!(spans[3].text, "`:smile:");
        assert!(spans[3].style.code);
        assert_eq!(plain("a `b` c"), "a b c");
    }

    #[test]
    fn mentions_links_and_broadcasts_are_control_tokens() {
        let spans = spans_of(
            "<@U1> <@U2|Bob> <#C9> <#C8|random> <!here> <https://x.test/a|label> <https://y.test/b> <!unsupported> a<b",
        );
        assert!(matches!(&spans[0].mention, Some(Mention::Person(key)) if key.id == "U1"));
        assert_eq!(spans[0].text, "@Alice");
        assert_eq!(spans[2].text, "@Bob");
        assert_eq!(spans[4].text, "#general");
        assert!(matches!(&spans[4].mention, Some(Mention::Space(_))));
        assert_eq!(spans[6].text, "#random");
        assert!(matches!(spans[8].mention, Some(Mention::Here)));
        assert_eq!(spans[10].text, "label");
        assert_eq!(spans[10].link.as_deref(), Some("https://x.test/a"));
        assert_eq!(spans[12].text, "https://y.test/b");
        assert_eq!(spans[14].text, "<!unsupported>");
        // An unterminated token is literal text.
        assert_eq!(plain("a<b"), "a<b");
        assert_eq!(plain("<!subteam^S1|@team>"), "@team");
    }

    #[test]
    fn links_are_limited_to_web_schemes() {
        let spans = spans_of("<javascript:alert(1)|click> <mailto:a@b.test>");
        // Unknown schemes are shown literally, without a link.
        assert_eq!(spans[0].text, "<javascript:alert(1)|click>");
        assert_eq!(spans[0].link, None);
        assert_eq!(spans[2].link.as_deref(), Some("mailto:a@b.test"));
        let spans = spans_of("see https://example.test/a?b=1).");
        assert_eq!(spans[1].link.as_deref(), Some("https://example.test/a?b=1"));
        assert_eq!(spans[1].text, "https://example.test/a?b=1");
        assert_eq!(
            plain("visit http://x.test/page."),
            "visit http://x.test/page."
        );
    }

    #[test]
    fn blocks_group_code_quotes_and_lists() {
        let blocks = parse(
            "first\n```rust\nfn main() {}\n```\n> quoted\n> more\n- one\n- *two*\n1. first\n2) second\n```inline```\nlast",
            &names(),
            &account(),
        )
        .blocks;
        assert_eq!(blocks.len(), 7, "{blocks:?}");
        assert_eq!(blocks[0].plain_text(), "first");
        assert!(
            matches!(&blocks[1], Block::Code { text, language } if text == "fn main() {}" && language.as_deref() == Some("rust"))
        );
        assert!(
            matches!(&blocks[2], Block::Quote(inner) if inner[0].plain_text() == "quoted\nmore")
        );
        assert!(
            matches!(&blocks[3], Block::List { ordered: false, items } if items.len() == 2 && items[1].blocks[0].plain_text() == "two")
        );
        assert!(matches!(&blocks[4], Block::List { ordered: true, items } if items.len() == 2));
        assert!(matches!(&blocks[5], Block::Code { text, .. } if text == "inline"));
        assert_eq!(blocks[6].plain_text(), "last");
        // A fence that never closes still holds its code.
        let blocks = parse("```\ncode", &names(), &account()).blocks;
        assert!(matches!(&blocks[0], Block::Code { text, .. } if text == "code"));
        let blocks = parse("``` not a fence", &names(), &account()).blocks;
        assert_eq!(blocks[0].plain_text(), "``` not a fence");
    }

    #[test]
    fn control_characters_never_reach_the_text() {
        assert_eq!(plain("a\u{1b}[31mred\u{1b}[0m\rb"), "a[31mred[0mb");
    }

    #[test]
    fn emoji_resolve_with_aliases_skin_tones_and_flags() {
        assert_eq!(
            plain("hi :smile: :party-parrot: :flag-us: :unknown_one:"),
            "hi 😄 🦜 🇺🇸 :unknown_one:"
        );
        assert_eq!(plain(":wave::skin-tone-4:"), "👋🏽");
        // A tone outside 2 to 6 is not a tone: the emoji resolves, the rest stays literal.
        assert_eq!(plain(":smile::skin-tone-9:"), "😄:skin-tone-9:");
        let custom = Names {
            aliases: HashMap::from([("smile".to_string(), "https://cdn/x.png".to_string())]),
            ..names()
        };
        assert_eq!(emojify(":smile:", &custom), ":smile:");
        assert_eq!(emojify("no emoji here", &names()), "no emoji here");
    }

    #[test]
    fn slack_names_find_their_emoji() {
        let empty = Names::default();
        // Slack's names for emoji whose standard names differ.
        for (slack, glyph) in [
            ("coffee", "☕"),
            ("tada", "🎉"),
            ("pray", "🙏"),
            ("sob", "😭"),
            ("clap", "👏"),
            ("raised_hands", "🙌"),
            ("bulb", "💡"),
            ("100", "💯"),
            ("boom", "💥"),
            ("sunglasses", "😎"),
            ("+1", "👍"),
            ("-1", "👎"),
            ("thinking", "🤔"),
            ("mind_blown", "🤯"),
            ("scream", "😱"),
            ("handshake", "🤝"),
            ("x", "❌"),
            ("white_check_mark", "✅"),
            ("rocket", "🚀"),
            ("medal", "🏅"),
        ] {
            let found = emoji_base(slack, &empty).replace('\u{FE0F}', "");
            assert_eq!(found, glyph, "Slack {slack}");
        }
        // Symbols with a text form ask for the picture form explicitly.
        assert!(plain("a :coffee: b").contains("\u{2615}\u{FE0F}"));
        assert!(plain(":clock:").contains('\u{1F552}'));
    }

    #[test]
    fn dates_show_their_fallback_or_the_local_time() {
        assert_eq!(
            plain("<!date^1700000000^{date_short_pretty} at {time}|Tomorrow at 09:00>"),
            "Tomorrow at 09:00"
        );
        let shown = plain("<!date^1700000000^{date}>");
        assert!(!shown.contains("<!date"), "{shown}");
        assert!(shown.contains(':'), "{shown}");
    }
}
