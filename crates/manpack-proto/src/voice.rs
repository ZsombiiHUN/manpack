use crate::{ClientId, MAX_VOICE};

const LAST: u8 = 1;
const PREVIOUS: u8 = 2;
const HEAD: usize = 5;

/// One 10 ms Opus frame from a client: `sequence:u32le flags:u8 [length:u16le previous] opus`.
///
/// Clients always add the previous frame. The server takes it out for listeners whose connection loses
/// nothing; for the others it makes up for a lost packet.
#[derive(Clone, Debug, PartialEq)]
pub struct VoicePacket {
    /// Counts 10 ms frames; also runs on between transmissions.
    pub sequence: u32,
    /// The last frame of a transmission.
    pub last: bool,
    pub opus: Vec<u8>,
    /// The frame before this one, unless this is the first of a transmission.
    pub previous: Option<Vec<u8>>,
}

fn frame_ok(opus: &[u8]) -> bool {
    !opus.is_empty() && opus.len() <= MAX_VOICE
}

impl VoicePacket {
    pub fn encode(&self) -> Vec<u8> {
        // Both frames must fit one datagram; the current one matters more
        let previous = self.previous.as_ref().filter(|p| p.len() + self.opus.len() <= MAX_VOICE);
        let mut out = Vec::with_capacity(HEAD + 2 + MAX_VOICE);
        out.extend_from_slice(&self.sequence.to_le_bytes());
        out.push((self.last as u8 * LAST) | (previous.is_some() as u8 * PREVIOUS));
        if let Some(previous) = previous {
            out.extend_from_slice(&(previous.len() as u16).to_le_bytes());
            out.extend_from_slice(previous);
        }
        out.extend_from_slice(&self.opus);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (head, previous, opus) = split(bytes)?;
        Some(Self {
            sequence: u32::from_le_bytes(head[..4].try_into().ok()?),
            last: head[4] & LAST != 0,
            opus: opus.to_vec(),
            previous: previous.map(<[u8]>::to_vec),
        })
    }
}

/// Header, previous frame, frame. None if malformed.
type Parts<'a> = (&'a [u8], Option<&'a [u8]>, &'a [u8]);

fn split(bytes: &[u8]) -> Option<Parts<'_>> {
    let (head, body) = bytes.split_at_checked(HEAD)?;
    let (previous, opus) = if head[4] & PREVIOUS != 0 {
        let (length, rest) = body.split_at_checked(2)?;
        let (previous, opus) = rest.split_at_checked(u16::from_le_bytes([length[0], length[1]]).into())?;
        (Some(previous), opus)
    } else {
        (None, body)
    };
    let fits = previous.map_or(0, <[u8]>::len) + opus.len() <= MAX_VOICE;
    (fits && frame_ok(opus) && previous.is_none_or(frame_ok)).then_some((head, previous, opus))
}

/// A voice packet as the server passes it on: `from:u16le` + the packet.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayedVoice {
    pub from: ClientId,
    pub packet: VoicePacket,
}

impl RelayedVoice {
    /// Adds the sender to an encoded packet: as it is, and without the previous frame. None if malformed.
    pub fn wrap(from: ClientId, packet: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let (head, _, opus) = split(packet)?;
        let full = [&from.to_le_bytes(), packet].concat();
        let slim = [&from.to_le_bytes(), &head[..4], &[head[4] & !PREVIOUS], opus].concat();
        Some((full, slim))
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (from, packet) = bytes.split_at_checked(2)?;
        Some(Self { from: ClientId::from_le_bytes(from.try_into().ok()?), packet: VoicePacket::decode(packet)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let packet = VoicePacket { sequence: 0xDEAD_BEEF, last: true, opus: vec![1, 2, 3], previous: Some(vec![4, 5]) };
        let (full, slim) = RelayedVoice::wrap(513, &packet.encode()).unwrap();
        assert_eq!(RelayedVoice::decode(&full), Some(RelayedVoice { from: 513, packet: packet.clone() }));
        let without = VoicePacket { previous: None, ..packet };
        assert_eq!(RelayedVoice::decode(&slim), Some(RelayedVoice { from: 513, packet: without }));
    }

    #[test]
    fn two_large_frames_do_not_share_a_packet() {
        let packet = VoicePacket { sequence: 1, last: false, opus: vec![1; 600], previous: Some(vec![2; 600]) };
        let decoded = VoicePacket::decode(&packet.encode()).unwrap();
        assert_eq!((decoded.opus.len(), decoded.previous), (600, None));
    }

    #[test]
    fn malformed_packets_are_refused() {
        for n in 0..=HEAD {
            assert_eq!(RelayedVoice::wrap(1, &vec![0; n]), None);
        }
        assert_eq!(RelayedVoice::wrap(1, &vec![0; HEAD + 1 + MAX_VOICE]), None);
        // Previous frame: missing length, longer than the packet, empty, nothing after it
        for body in [&[][..], &[1], &[9, 0, 1, 1], &[0, 0, 1], &[2, 0, 1, 1]] {
            assert_eq!(RelayedVoice::wrap(1, &[&[0, 0, 0, 0, PREVIOUS], body].concat()), None, "{body:?}");
        }
    }
}
