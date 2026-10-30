//! Text for the screen. The device's fonts are pre-rendered at build time for a fixed set of
//! characters ([`EXTRA_GLYPHS`] on top of the renderer's ASCII default); anything else would draw
//! as a gap, so model output goes through [`sanitize`] first.
//!
//! The UI crate's build script embeds `EXTRA_GLYPHS`, so the font and this filter can't disagree.

use std::borrow::Cow;

/// Characters embedded beyond printable ASCII: Latin-1 and common typographic punctuation.
pub const EXTRA_GLYPHS: &str = concat!(
    "¡¢£¤¥¦§¨©ª«¬®¯°±²³´µ¶·¸¹º»¼½¾¿",
    "ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞß",
    "àáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ",
    "ŒœŠšŸŽžƒ",
    "‘’‚“”„–—…•€™−",
);

/// Whether `c` can be drawn (besides newlines, which only multi-line text keeps).
pub fn is_supported(c: char) -> bool {
    (' '..='~').contains(&c) || EXTRA_GLYPHS.contains(c)
}

/// Replacements for common characters outside the set.
fn substitute(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' => " ",
        '‐' | '‑' | '‒' => "-",
        '′' => "'",
        '″' => "\"",
        '→' | '⟶' => "->",
        '←' => "<-",
        '↔' => "<->",
        '≈' => "~",
        '≤' => "<=",
        '≥' => ">=",
        '≠' => "!=",
        '✓' | '✔' => "(ok)",
        _ => return None,
    })
}

/// Makes `text` drawable: substitutes look-alikes, drops what can't be shown (emoji, other
/// scripts, control characters), and collapses the whitespace that leaves behind. With
/// `multiline`, single newlines survive (as line breaks); otherwise they become spaces.
pub fn sanitize(text: &str, multiline: bool) -> Cow<'_, str> {
    let clean = text
        .chars()
        .all(|c| is_supported(c) || (multiline && c == '\n'))
        && !text.contains("  ");
    if clean && text.trim() == text {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    let mut pending_newline = false;
    for c in text.chars() {
        let piece: Option<Cow<'static, str>> = if c == '\n' && multiline {
            pending_newline = true;
            None
        } else if c.is_whitespace() || c.is_control() {
            pending_space = true;
            None
        } else if is_supported(c) {
            Some(Cow::Owned(c.to_string()))
        } else {
            match substitute(c) {
                Some(" ") => {
                    pending_space = true;
                    None
                }
                Some(s) => Some(Cow::Borrowed(s)),
                None => {
                    // Dropped: an emoji or a script we have no glyphs for. Keep word spacing.
                    pending_space = true;
                    None
                }
            }
        };
        if let Some(piece) = piece {
            if !out.is_empty() {
                if pending_newline {
                    out.push('\n');
                } else if pending_space {
                    out.push(' ');
                }
            }
            pending_space = false;
            pending_newline = false;
            out.push_str(&piece);
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_borrowed() {
        assert!(matches!(
            sanitize("It's 21 °C — sunny.", false),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            sanitize("“Café” costs €3…", false),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn drops_emoji_and_collapses_space() {
        assert_eq!(sanitize("Sunny ☀️ today 🎉!", false), "Sunny today !");
        assert_eq!(sanitize("  hi\tthere  ", false), "hi there");
        assert_eq!(sanitize("🎉", false), "");
    }

    #[test]
    fn substitutes_look_alikes() {
        assert_eq!(sanitize("a → b ≈ c", false), "a -> b ~ c");
        assert_eq!(sanitize("done ✓", false), "done (ok)");
        assert_eq!(sanitize("10\u{a0}km", false), "10 km");
    }

    #[test]
    fn newlines_only_in_multiline() {
        assert_eq!(sanitize("one\ntwo", false), "one two");
        assert_eq!(sanitize("one\n\ntwo\n", true), "one\ntwo");
    }

    #[test]
    fn extra_glyphs_are_not_ascii_duplicates() {
        assert!(EXTRA_GLYPHS.chars().all(|c| !c.is_ascii()));
    }
}
