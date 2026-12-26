// SPDX-License-Identifier: MPL-2.0
//! Signs a release's list of files: `sign_update <key file> <list>` writes `<list>.sig` and prints the public key.
//! Makes the key file if there is none. Whoever has that file can send an update to every user: keep it off GitHub.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_proto::Identity;
use std::path::Path;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [key, list] = arguments.as_slice() else { panic!("usage: sign_update <key file> <list>") };
    let identity = if Path::new(key).exists() {
        Identity::from_secret(std::fs::read(key).unwrap().try_into().expect("a key of 32 bytes"))
    } else {
        let identity = Identity::generate();
        std::fs::write(key, identity.secret()).unwrap();
        identity
    };
    let signature = identity.sign_update(&std::fs::read(list).unwrap());
    std::fs::write(format!("{list}.sig"), signature).unwrap();
    println!("{:?}", identity.public_key());
}
