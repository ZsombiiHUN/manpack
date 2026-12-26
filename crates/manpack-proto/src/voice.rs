// SPDX-License-Identifier: MPL-2.0
use crate::{ClientId, MAX_VOICE, WHISPERS};

const LAST: u8 = 1;
const PREVIOUS: u8 = 2;
/// The other bits hold the stream.
const STREAM_SHIFT: u32 = 2;
const HEAD: usize = 1;

/// One 10 ms Opus frame (RFC 6716) from a client, as a QUIC datagram (RFC 9221):
/// `flags:u8 [length:u16be previous] frame`. Both frames are `SFrame` ciphertexts (RFC 9605); their counters number them.
///
/// The flags also say which stream it is: 0 for the channel, or one of the talker's whispers.
///
/// Clients always add the previous frame. The server takes it out for listeners whose connection loses
/// nothing; for the others it makes up for a lost packet.
#[derive(Clone, Debug, PartialEq)]
pub struct VoicePacket {
    pub stream: u8,
    /// The last frame of a transmission.
    pub last: bool,
    pub frame: Vec<u8>,
    /// The frame before this one, unless this is the first of a transmission.
    pub previous: Option<Vec<u8>>,
}

fn frame_ok(frame: &[u8]) -> bool {
    !frame.is_empty() && frame.len() <= MAX_VOICE
}

impl VoicePacket {
    pub fn encode(&self) -> Vec<u8> {
        // Both frames must fit one datagram; the current one matters more
        let fits = |p: &&Vec<u8>| p.len() + self.frame.len() <= MAX_VOICE;
        let previous = self.previous.as_ref().filter(fits).and_then(|p| Some((u16::try_from(p.len()).ok()?, p)));
        let mut out = Vec::with_capacity(HEAD + 2 + MAX_VOICE);
        let flags = (u8::from(self.last) * LAST) | (u8::from(previous.is_some()) * PREVIOUS);
        out.push(flags | self.stream << STREAM_SHIFT);
        if let Some((length, previous)) = previous {
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(previous);
        }
        out.extend_from_slice(&self.frame);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (flags, previous, frame) = split(bytes)?;
        Some(Self {
            stream: flags >> STREAM_SHIFT,
            last: flags & LAST != 0,
            frame: frame.to_vec(),
            previous: previous.map(<[u8]>::to_vec),
        })
    }
}

/// Flags, previous frame, frame
type Parts<'a> = (u8, Option<&'a [u8]>, &'a [u8]);

/// None if malformed.
fn split(bytes: &[u8]) -> Option<Parts<'_>> {
    let (&flags, body) = bytes.split_first()?;
    let (previous, frame) = if flags & PREVIOUS != 0 {
        let (length, rest) = body.split_first_chunk()?;
        let (previous, frame) = rest.split_at_checked(u16::from_be_bytes(*length).into())?;
        (Some(previous), frame)
    } else {
        (None, body)
    };
    let fits = previous.map_or(0, <[u8]>::len) + frame.len() <= MAX_VOICE;
    let known = flags >> STREAM_SHIFT <= WHISPERS;
    (known && fits && frame_ok(frame) && previous.is_none_or(frame_ok)).then_some((flags, previous, frame))
}

/// A voice packet as the server passes it on: `from:u16be` + the packet.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayedVoice {
    pub from: ClientId,
    pub packet: VoicePacket,
}

/// A voice packet, ready to be passed on
pub struct Wrapped {
    pub stream: u8,
    pub full: Vec<u8>,
    /// Without the previous frame
    pub slim: Vec<u8>,
}

impl RelayedVoice {
    /// Adds the sender to an encoded packet. None if malformed.
    pub fn wrap(from: ClientId, packet: &[u8]) -> Option<Wrapped> {
        let (flags, _, frame) = split(packet)?;
        let full = [&from.to_be_bytes(), packet].concat();
        let slim = [&from.to_be_bytes(), &[flags & !PREVIOUS][..], frame].concat();
        Some(Wrapped { stream: flags >> STREAM_SHIFT, full, slim })
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (from, packet) = bytes.split_first_chunk()?;
        Some(Self { from: ClientId::from_be_bytes(*from), packet: VoicePacket::decode(packet)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let packet = VoicePacket { stream: 3, last: true, frame: vec![1, 2, 3], previous: Some(vec![4, 5]) };
        let Wrapped { stream, full, slim } = RelayedVoice::wrap(513, &packet.encode()).unwrap();
        assert_eq!(stream, 3);
        assert_eq!(RelayedVoice::decode(&full), Some(RelayedVoice { from: 513, packet: packet.clone() }));
        let without = VoicePacket { previous: None, ..packet };
        assert_eq!(RelayedVoice::decode(&slim), Some(RelayedVoice { from: 513, packet: without }));
    }

    #[test]
    fn two_large_frames_do_not_share_a_packet() {
        let packet = VoicePacket { stream: 0, last: false, frame: vec![1; 600], previous: Some(vec![2; 600]) };
        let decoded = VoicePacket::decode(&packet.encode()).unwrap();
        assert_eq!((decoded.frame.len(), decoded.previous), (600, None));
    }

    #[test]
    fn malformed_packets_are_refused() {
        for malformed in [&[][..], &[0], &[(WHISPERS + 1) << STREAM_SHIFT, 1], &[0xFF, 1]] {
            assert!(RelayedVoice::wrap(1, malformed).is_none());
        }
        assert!(RelayedVoice::wrap(1, &vec![0; HEAD + 1 + MAX_VOICE]).is_none());
        // Previous frame: missing length, longer than the packet, empty, nothing after it
        for body in [&[][..], &[1], &[0, 9, 1, 1], &[0, 0, 1], &[0, 2, 1, 1]] {
            assert!(RelayedVoice::wrap(1, &[&[PREVIOUS], body].concat()).is_none(), "{body:?}");
        }
    }
}
