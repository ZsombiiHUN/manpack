// SPDX-License-Identifier: MPL-2.0
//! Invite links (RFC 3986): everything needed to join a server, in one line that can be sent to somebody.
//!
//! `manpack://voice.example.com:24800?password=...&fingerprint=...`

use crate::MAX_PASSWORD;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::fmt;

const SCHEME: &str = "manpack";
/// The longest host name has 253 characters
const MAX_ADDRESS: usize = 300;
/// Chat programs would take the other characters that a link may contain for formatting
const PASSWORD: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-');
const ADDRESS: &AsciiSet = &PASSWORD.remove(b'.').remove(b':').remove(b'[').remove(b']');

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// As somebody would type it
    pub address: String,
    /// Empty if the server has none
    pub password: String,
    /// Tells the right server from an impostor on the very first visit
    pub fingerprint: String,
}

impl Invite {
    /// Reads a link that somebody pasted. None if it is anything else, or only part of a link.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_matches(['<', '>', '`']);
        let (scheme, rest) = text.split_once("://")?;
        if !scheme.eq_ignore_ascii_case(SCHEME) {
            return None;
        }
        let (address, query) = rest.split_once('?')?;
        let address = decode(address.trim_end_matches('/'))?;
        let plain = |c: char| c.is_alphanumeric() || ".-_:[]%".contains(c);
        if address.is_empty() || address.len() > MAX_ADDRESS || !address.chars().all(plain) {
            return None;
        }
        let (mut password, mut fingerprint) = (String::new(), None);
        for (key, value) in query.split('&').filter_map(|part| part.split_once('=')) {
            match key {
                "password" => password = decode(value)?,
                "fingerprint" => fingerprint = Some(value.to_ascii_lowercase()),
                _ => {}
            }
        }
        let fingerprint = fingerprint.filter(|f| f.len() == 64 && f.bytes().all(|b| b.is_ascii_hexdigit()))?;
        (password.len() <= MAX_PASSWORD).then_some(Self { address, password, fingerprint })
    }
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}://{}?", utf8_percent_encode(&self.address, ADDRESS))?;
        if !self.password.is_empty() {
            write!(f, "password={}&", utf8_percent_encode(&self.password, PASSWORD))?;
        }
        // Last, so that a link which lost its end is not taken for a whole one
        write!(f, "fingerprint={}", self.fingerprint)
    }
}

fn decode(text: &str) -> Option<String> {
    percent_decode_str(text).decode_utf8().ok().map(Into::into)
}

/// A fingerprint in groups of four, for people to compare
pub fn spaced(fingerprint: &str) -> String {
    let mut text = String::with_capacity(fingerprint.len() * 5 / 4);
    for (at, c) in fingerprint.chars().enumerate() {
        if at > 0 && at % 4 == 0 {
            text.push(' ');
        }
        text.push(c);
    }
    text
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
mod tests {
    use super::*;

    fn invite(address: &str, password: &str) -> Invite {
        Invite { address: address.into(), password: password.into(), fingerprint: "4f".repeat(32) }
    }

    #[test]
    fn links_survive_the_trip() {
        for (address, password) in [
            ("203.0.113.7:24800", "silver-ranger-river-3904"),
            ("voice.example.com", ""),
            ("[2001:db8::7]:24801", "a&b=c?d#e/f %20 *_~`<>\"\\ árvíz 🎧"),
            ("münchen.example", "+"),
        ] {
            let invite = invite(address, password);
            let link = invite.to_string();
            assert!(link.is_ascii() && !link.contains([' ', '*', '_', '~', '`', '<', '>', '"']), "{link}");
            assert_eq!(Invite::parse(&link), Some(invite.clone()), "{link}");
            assert_eq!(Invite::parse(&format!(" <{link}>\n")), Some(invite), "{link}");
        }
        assert_eq!(
            invite("203.0.113.7:24800", "a b").to_string(),
            format!("manpack://203.0.113.7:24800?password=a%20b&fingerprint={}", "4f".repeat(32))
        );
    }

    #[test]
    fn anything_else_is_not_an_invite() {
        let link = invite("203.0.113.7:24800", "pw").to_string();
        for end in 0..link.len() {
            assert_eq!(Invite::parse(&link[..end]), None, "cut at {end}");
        }
        let fingerprint = "4f".repeat(32);
        for text in [
            "203.0.113.7:24800".to_owned(),
            format!("https://203.0.113.7?fingerprint={fingerprint}"),
            format!("manpack://?fingerprint={fingerprint}"),
            format!("manpack://good.example@bad.example?fingerprint={fingerprint}"),
            format!("manpack://a%20b?fingerprint={fingerprint}"),
            format!("manpack://a%E2%80%AEb?fingerprint={fingerprint}"),
            format!("manpack://a%FF?fingerprint={fingerprint}"),
            format!("manpack://{}?fingerprint={fingerprint}", "a".repeat(301)),
            format!("manpack://a?password={}&fingerprint={fingerprint}", "x".repeat(129)),
            format!("manpack://a?fingerprint={}", "zz".repeat(32)),
        ] {
            assert_eq!(Invite::parse(&text), None, "{text}");
        }
        // Later versions may add to it
        assert!(Invite::parse(&format!("MANPACK://a/?new=1&fingerprint={fingerprint}")).is_some());
    }

    #[test]
    fn fingerprints_are_grouped() {
        assert_eq!(spaced("41503b373a"), "4150 3b37 3a");
    }
}
