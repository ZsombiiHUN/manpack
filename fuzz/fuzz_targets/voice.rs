// SPDX-License-Identifier: MPL-2.0
//! Voice packets as the server gets them, and what it makes of them.
#![no_main]
use manpack_proto::*;

libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    let packet = VoicePacket::decode(bytes);
    let wrapped = RelayedVoice::wrap(7, bytes);
    assert_eq!(packet.is_some(), wrapped.is_some());
    let (Some(packet), Some(Wrapped { stream, full, slim })) = (packet, wrapped) else { return };
    assert_eq!(packet.encode(), bytes);
    assert!(stream <= WHISPERS && slim.len() <= full.len());
    assert_eq!(RelayedVoice::decode(&full), Some(RelayedVoice { from: 7, packet: packet.clone() }));
    let slim = RelayedVoice::decode(&slim).unwrap();
    assert_eq!(slim, RelayedVoice { from: 7, packet: VoicePacket { previous: None, ..packet } });
    // Nobody has a secret for it
    assert!(Listener::new(stream).open(slim.packet.last, &slim.packet.frame).is_none());
});
