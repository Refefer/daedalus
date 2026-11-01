//! How widgets look: theme tones, custom colours and alignment.
//!
//! Colours are theme tones by default, so a scene reads well in both themes. A `#rrggbb` colour
//! is kept as written, but the device draws it only when the owner allows custom colours
//! (Settings → Display); otherwise it shows the nearest tone ([`Color::resolve`]).

use serde::{Deserialize, Serialize};

/// A colour from the theme (each has a dark and a light variant).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Accent,
    Good,
    Warn,
    Danger,
    Info,
    Neutral,
}

impl Tone {
    pub const ALL: [Tone; 6] = [Self::Accent, Self::Good, Self::Warn, Self::Danger, Self::Info, Self::Neutral];

    pub fn name(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Good => "good",
            Self::Warn => "warn",
            Self::Danger => "danger",
            Self::Info => "info",
            Self::Neutral => "neutral",
        }
    }

    /// The dark theme's colour (`ui/theme.slint` in w7c-ui), for [`Tone::nearest`].
    fn dark_rgb(self) -> [u8; 3] {
        match self {
            Self::Accent => [0x5f, 0xc9, 0xbf],
            Self::Good => [0x7f, 0xd1, 0x8b],
            Self::Warn => [0xf2, 0xc1, 0x4e],
            Self::Danger => [0xff, 0x7a, 0x6e],
            Self::Info => [0x6a, 0xa8, 0xff],
            Self::Neutral => [0x8e, 0x98, 0xa8],
        }
    }

    /// The tone closest to `rgb`.
    pub fn nearest(rgb: [u8; 3]) -> Tone {
        let distance = |tone: Tone| {
            tone.dark_rgb().iter().zip(rgb).map(|(&a, b)| (i32::from(a) - i32::from(b)).pow(2)).sum::<i32>()
        };
        Self::ALL.into_iter().min_by_key(|&t| distance(t)).expect("tones")
    }
}

/// A colour a widget may use: a theme tone (`"good"`) or `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Color {
    Tone(Tone),
    Rgb([u8; 3]),
}

/// What to draw a [`Color`] with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    Tone(Tone),
    Rgb([u8; 3]),
}

impl Color {
    /// The colour to draw: custom colours become their nearest tone unless allowed.
    pub fn resolve(self, custom_colors: bool) -> Resolved {
        match self {
            Self::Tone(tone) => Resolved::Tone(tone),
            Self::Rgb(rgb) if custom_colors => Resolved::Rgb(rgb),
            Self::Rgb(rgb) => Resolved::Tone(Tone::nearest(rgb)),
        }
    }
}

impl TryFrom<String> for Color {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let lower = s.trim().to_ascii_lowercase();
        if let Some(tone) = Tone::ALL.into_iter().find(|t| t.name() == lower) {
            return Ok(Self::Tone(tone));
        }
        let hex = lower.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex {
            Some(h) => {
                let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).expect("checked hex");
                Ok(Self::Rgb([byte(0), byte(2), byte(4)]))
            }
            None => Err(format!(
                "{s:?} isn't a colour: use accent, good, warn, danger, info or neutral (or #rrggbb)"
            )),
        }
    }
}

impl From<Color> for String {
    fn from(value: Color) -> String {
        match value {
            Color::Tone(tone) => tone.name().to_owned(),
            Color::Rgb([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// Horizontal alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_tones_or_hex() {
        let parse = |s: &str| Color::try_from(s.to_owned());
        assert_eq!(parse("good"), Ok(Color::Tone(Tone::Good)));
        assert_eq!(parse("Danger"), Ok(Color::Tone(Tone::Danger)));
        assert_eq!(parse("#FF8000"), Ok(Color::Rgb([255, 128, 0])));
        assert!(parse("red").unwrap_err().contains("accent, good"));
        assert!(parse("#fff").is_err());
        assert_eq!(String::from(Color::Rgb([1, 2, 255])), "#0102ff");
    }

    #[test]
    fn custom_colours_fall_back_to_the_nearest_tone() {
        let red = Color::Rgb([0xff, 0x10, 0x10]);
        assert_eq!(red.resolve(true), Resolved::Rgb([0xff, 0x10, 0x10]));
        assert_eq!(red.resolve(false), Resolved::Tone(Tone::Danger));
        assert_eq!(Color::Rgb([0x20, 0x60, 0xff]).resolve(false), Resolved::Tone(Tone::Info));
        assert_eq!(Color::Rgb([0x80, 0x80, 0x80]).resolve(false), Resolved::Tone(Tone::Neutral));
    }
}
