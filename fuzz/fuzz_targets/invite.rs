// SPDX-License-Identifier: MPL-2.0
//! Links that somebody pasted or clicked.
#![no_main]
use manpack_proto::Invite;

libfuzzer_sys::fuzz_target!(|text: &str| {
    if let Some(invite) = Invite::parse(text) {
        let link = invite.to_string();
        assert!(link.is_ascii());
        assert_eq!(Invite::parse(&link), Some(invite), "{link}");
    }
    let _ = manpack_core::parse_address(text);
});
