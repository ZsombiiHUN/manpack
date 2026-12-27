// SPDX-License-Identifier: MPL-2.0
//! Writes into the Windows program what it is, for its properties and for a code signature.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set("ProductName", "Manpack")
        .set("FileDescription", env!("CARGO_PKG_DESCRIPTION"))
        .compile()
        .expect("version information compiles");
}
