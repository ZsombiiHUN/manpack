// SPDX-License-Identifier: MPL-2.0
//! `SFrame` (RFC 9605) with the cipher suite `AES_256_GCM_SHA512_128`.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::hkdf::{HKDF_SHA512, KeyType, Salt};

const SUITE: u16 = 0x0005;
/// Size of the hash, and of the keys that are derived from others
pub(crate) const HASH: usize = 64;
const TAG: usize = 16;
/// Config byte, key ID and counter at their longest
const MAX_HEADER: usize = 1 + 8 + 8;
/// The most that sealing adds to a frame
pub(crate) const OVERHEAD: usize = MAX_HEADER + TAG;

struct Length(usize);

impl KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive<const N: usize>(base_key: &[u8], label: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    Salt::new(HKDF_SHA512, &[])
        .extract(base_key)
        .expand(&[label], Length(N))
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF can make this many bytes");
    out
}

/// The key that follows when a sender moves forward (section 5.1).
pub(crate) fn ratchet(base_key: &[u8; HASH]) -> [u8; HASH] {
    derive(base_key, b"SFrame 1.0 Ratchet")
}

/// Lengths of the parts of a header, and what it says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Header {
    pub key_id: u64,
    pub counter: u64,
    length: usize,
}

fn encode_number(value: u64, out: &mut Vec<u8>) -> u8 {
    let bytes = value.to_be_bytes();
    let [.., low] = bytes;
    if value < 8 {
        return low;
    }
    let zeros = bytes.iter().take_while(|b| **b == 0).count();
    out.extend(bytes.iter().skip(zeros));
    // Bytes that follow, less one
    (zeros..7).fold(0b1000, |config, _| config + 1)
}

/// `bits` is an X or Y flag with its three bits. None if it is cut off or longer than needed.
fn decode_number(bits: u8, bytes: &mut &[u8]) -> Option<u64> {
    let low = bits & 0b111;
    if bits & 0b1000 == 0 {
        return Some(low.into());
    }
    let (number, rest) = bytes.split_at_checked(usize::from(low) + 1)?;
    *bytes = rest;
    let value = number.iter().fold(0, |value, byte| value << 8 | u64::from(*byte));
    let shortest = value >= 8 && number.first() != Some(&0);
    shortest.then_some(value)
}

impl Header {
    fn encode(key_id: u64, counter: u64) -> Vec<u8> {
        let mut numbers = Vec::with_capacity(MAX_HEADER);
        let key = encode_number(key_id, &mut numbers);
        let counter = encode_number(counter, &mut numbers);
        numbers.insert(0, key << 4 | counter);
        numbers
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (config, mut rest) = bytes.split_first()?;
        let key_id = decode_number(config >> 4, &mut rest)?;
        let counter = decode_number(config & 0b1111, &mut rest)?;
        Some(Self { key_id, counter, length: bytes.len() - rest.len() })
    }
}

/// What one base key seals and opens with.
pub(crate) struct Key {
    id: u64,
    key: LessSafeKey,
    salt: [u8; 12],
}

impl Key {
    pub fn new(id: u64, base_key: &[u8]) -> Self {
        let label = |text: &[u8]| [text, &id.to_be_bytes(), &SUITE.to_be_bytes()].concat();
        let key: [u8; 32] = derive(base_key, &label(b"SFrame 1.0 Secret key "));
        Self {
            id,
            key: LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("the key's length")),
            salt: derive(base_key, &label(b"SFrame 1.0 Secret salt ")),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    fn nonce(&self, counter: u64) -> Nonce {
        let mut nonce = self.salt;
        nonce.iter_mut().skip(4).zip(counter.to_be_bytes()).for_each(|(n, c)| *n ^= c);
        Nonce::assume_unique_for_key(nonce)
    }

    /// The caller must never use a counter twice.
    pub fn seal(&self, counter: u64, metadata: &[u8], frame: &[u8]) -> Vec<u8> {
        let head = Header::encode(self.id, counter);
        let aad = Aad::from([&head, metadata].concat());
        let mut body = frame.to_vec();
        let tag = self
            .key
            .seal_in_place_separate_tag(self.nonce(counter), aad, &mut body)
            .expect("a frame is never too long for AES-GCM");
        [&head, &body, tag.as_ref()].concat()
    }

    /// `header` must come from `sealed`.
    pub fn open(&self, header: Header, metadata: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let (head, body) = sealed.split_at_checked(header.length)?;
        let mut frame = body.to_vec();
        let aad = Aad::from([head, metadata].concat());
        let length = self.key.open_in_place(self.nonce(header.counter), aad, &mut frame).ok()?.len();
        frame.truncate(length);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    /// RFC 9605, appendix C.3
    #[test]
    fn the_standards_own_example() {
        let key = Key::new(0x123, &unhex("000102030405060708090a0b0c0d0e0f"));
        let (metadata, plain) = (b"IETF SFrame WG", b"draft-ietf-sframe-enc");
        let sealed = key.seal(0x4567, metadata, plain);
        assert_eq!(
            sealed,
            unhex("990123456794f509d36e9beacb0e261d99c7d1e972f1fed787d4049f17ca21353c1cc24d56ceabced279")
        );
        let header = Header::decode(&sealed).unwrap();
        assert_eq!((header.key_id, header.counter), (0x123, 0x4567));
        assert_eq!(key.open(header, metadata, &sealed).unwrap(), plain);
    }

    #[test]
    fn headers_have_one_form_only() {
        let numbers = [0, 1, 7, 8, 255, 256, 65_535, 1 << 24, u64::from(u32::MAX), 1 << 56, u64::MAX];
        for key_id in numbers {
            for counter in numbers {
                let bytes = Header::encode(key_id, counter);
                assert_eq!(Header::decode(&bytes), Some(Header { key_id, counter, length: bytes.len() }));
                assert!((0..bytes.len()).all(|n| Header::decode(&bytes[..n]).is_none()));
            }
        }
        // Longer than needed
        for bytes in [&[0x80, 7][..], &[0x08, 0], &[0x90, 0, 9], &[0x09, 0, 200]] {
            assert_eq!(Header::decode(bytes), None, "{bytes:?}");
        }
    }
}
