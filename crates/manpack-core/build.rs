// SPDX-License-Identifier: MPL-2.0
//! Tells the tests for which system they compile a plugin.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-env=MANPACK_TARGET={}", std::env::var("TARGET").unwrap_or_default());
}
