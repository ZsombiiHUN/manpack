// SPDX-License-Identifier: MPL-2.0
//! Messages as they come from the network. What can be read must survive being written and read again, and once it is
//! tidy, tidying it changes nothing.
#![no_main]
use manpack_proto::*;

libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    if let Ok(message) = postcard::from_bytes::<ClientMessage>(bytes) {
        let again = postcard::from_bytes(&postcard::to_stdvec(&message).unwrap()).unwrap();
        assert_eq!(message, again);
        match message {
            ClientMessage::Hello(hello) => {
                assert!(verify_hello(&hello, &[1; 32]).is_none(), "a forged login");
                named(&hello.name);
            }
            ClientMessage::CreateChannel { name, .. } => named(&name),
            _ => {}
        }
    }
    if let Ok(mut message) = postcard::from_bytes::<ServerMessage>(bytes) {
        message.tidy();
        let bytes = postcard::to_stdvec(&message).unwrap();
        assert!(bytes.len() <= MAX_SERVER_MESSAGE);
        let mut again: ServerMessage = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(message, again);
        again.tidy();
        assert_eq!(message, again, "tidied twice");
    }
});

fn named(name: &str) {
    if let Some(name) = nickname(name) {
        assert!(name.len() <= MAX_NAME);
        assert_eq!(nickname(&name).as_ref(), Some(&name), "a name that changes again");
        assert!(same_name(&name, &name));
    }
}
