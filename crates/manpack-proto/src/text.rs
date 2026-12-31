// SPDX-License-Identifier: MPL-2.0
//! Names, and text from people one cannot trust.

use crate::MAX_NAME;
use unicode_normalization::UnicodeNormalization;

/// Compatibility forms and spaces as RFC 8266 maps them. The PRECIS registry itself ends at Unicode 6.3 and would refuse
/// most emoji, so [`is_hidden`] decides what is not allowed.
fn mapped(name: &str) -> String {
    let visible: String = name.nfkc().filter(|c| *c != EMOJI_STYLE).collect();
    visible.split(char::is_whitespace).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The proper form of a nickname (RFC 8266). None if it is empty, too long, or has invisible characters that would
/// make it look like somebody else's.
pub fn nickname(name: &str) -> Option<String> {
    if name.len() > 4 * MAX_NAME || name.contains(is_hidden) {
        return None;
    }
    let name = mapped(name);
    (!name.is_empty() && name.len() <= MAX_NAME).then_some(name)
}

/// Whether people would take one name for the other: capitals and the width of characters do not count.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || mapped(&a.to_lowercase()) == mapped(&b.to_lowercase())
}

/// Follows a symbol to say that it is an emoji
const EMOJI_STYLE: char = '\u{fe0f}';

/// Invisible characters, and those that turn the direction of the text around them
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0e}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// Makes any text harmless to show: without hidden characters, and at most `max` bytes long.
pub fn tidy(text: &mut String, max: usize) {
    if text.len() > max {
        text.truncate(text.floor_char_boundary(max));
    }
    if text.contains(is_hidden) {
        text.retain(|c| !is_hidden(c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(nickname("  Big   Ann ").as_deref(), Some("Big Ann"));
        assert_eq!(nickname("Zsömbi [1st] 🙂").as_deref(), Some("Zsömbi [1st] 🙂"));
        assert_eq!(nickname("I ❤\u{fe0f} radio").as_deref(), Some("I ❤ radio"));
        for bad in [
            "",
            "  ",
            "Ann\u{200b}",
            "\u{202e}nnA",
            "A\nnn",
            "\u{3164}",
            "Ann\u{fff0}",
            "Ann\u{1bca0}",
            "Ann\u{1d173}",
            &"x".repeat(MAX_NAME + 1),
        ] {
            assert_eq!(nickname(bad), None, "{bad:?}");
        }
        assert!(same_name("Ann", "ＡＮＮ") && !same_name("Ann", "Anna"));
    }

    #[test]
    fn tidying() {
        let tidied = |text: &str, max| {
            let mut text = text.to_owned();
            tidy(&mut text, max);
            text
        };
        assert_eq!(tidied("plain", 9), "plain");
        assert_eq!(tidied("\u{202e}a\n\u{200b}b", 90), "ab");
        assert_eq!(tidied("éé", 3), "é");
    }
}
