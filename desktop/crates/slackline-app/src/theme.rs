//! Colors and sizes. One accent, calm surfaces, thin separators.

use iced::Color;

/// The accent colors, carried over from the terminal client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Accent {
    #[default]
    Mint,
    Ocean,
    Amber,
}

impl Accent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mint => "mint",
            Self::Ocean => "ocean",
            Self::Amber => "amber",
        }
    }

    /// `None` for a name that is not one of the three.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "mint" => Some(Self::Mint),
            "ocean" => Some(Self::Ocean),
            "amber" => Some(Self::Amber),
            _ => None,
        }
    }

    fn color(self, dark: bool) -> Color {
        match (self, dark) {
            (Self::Mint, true) => rgb(0x6F, 0xD8, 0xB2),
            (Self::Mint, false) => rgb(0x0F, 0x8A, 0x64),
            (Self::Ocean, true) => rgb(0x7A, 0xB8, 0xFF),
            (Self::Ocean, false) => rgb(0x1D, 0x63, 0xC8),
            (Self::Amber, true) => rgb(0xF0, 0xB8, 0x5C),
            (Self::Amber, false) => rgb(0xA5, 0x66, 0x0C),
        }
    }
}

/// Light or dark surfaces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Appearance {
    Dark,
    #[default]
    Light,
}

impl Appearance {
    /// Light or dark, as the system preference says. Anything else reads as light.
    pub fn system() -> Self {
        let style = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
        match style.as_deref() {
            Some("Dark") => Self::Dark,
            _ => Self::Light,
        }
    }
}

/// Every color the window uses.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub accent: Color,
    pub background: Color,
    pub rail: Color,
    pub sidebar: Color,
    pub pane: Color,
    pub raised: Color,
    pub hover: Color,
    pub selected: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub code: Color,
    pub danger: Color,
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

impl Palette {
    pub fn new(appearance: Appearance, accent: Accent) -> Self {
        let dark = matches!(appearance, Appearance::Dark);
        if dark {
            Self {
                accent: accent.color(true),
                background: rgb(0x14, 0x16, 0x1B),
                rail: rgb(0x0E, 0x10, 0x14),
                sidebar: rgb(0x18, 0x1B, 0x21),
                pane: rgb(0x14, 0x16, 0x1B),
                raised: rgb(0x1F, 0x23, 0x2B),
                hover: rgb(0x22, 0x27, 0x30),
                selected: rgb(0x28, 0x2D, 0x37),
                border: rgb(0x2A, 0x2F, 0x39),
                text: rgb(0xE4, 0xE7, 0xEC),
                muted: rgb(0x98, 0xA1, 0xB0),
                faint: rgb(0x63, 0x6C, 0x7B),
                code: rgb(0x1E, 0x22, 0x2A),
                danger: rgb(0xF2, 0x7A, 0x7A),
            }
        } else {
            Self {
                accent: accent.color(false),
                background: rgb(0xFF, 0xFF, 0xFF),
                rail: rgb(0xF3, 0xF4, 0xF6),
                sidebar: rgb(0xF7, 0xF8, 0xF9),
                pane: rgb(0xFF, 0xFF, 0xFF),
                raised: rgb(0xF2, 0xF3, 0xF5),
                hover: rgb(0xEE, 0xF0, 0xF2),
                selected: rgb(0xE6, 0xE9, 0xED),
                border: rgb(0xE3, 0xE6, 0xEA),
                text: rgb(0x1D, 0x21, 0x29),
                muted: rgb(0x6B, 0x73, 0x80),
                faint: rgb(0xA1, 0xA8, 0xB3),
                code: rgb(0xF2, 0xF3, 0xF5),
                danger: rgb(0xC4, 0x3C, 0x3C),
            }
        }
    }

    /// The same color with another opacity.
    pub fn fade(color: Color, alpha: f32) -> Color {
        Color { a: alpha, ..color }
    }
}

/// Type sizes in pixels.
pub mod size {
    pub const BODY: f32 = 14.0;
    pub const SMALL: f32 = 12.0;
    pub const TITLE: f32 = 16.0;
}

/// Layout dimensions in pixels.
pub mod layout {
    pub const RAIL: f32 = 64.0;
    pub const SIDEBAR: f32 = 280.0;
    pub const THREAD: f32 = 360.0;
}
