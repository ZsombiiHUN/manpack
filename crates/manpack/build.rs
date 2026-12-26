// SPDX-License-Identifier: MPL-2.0
fn main() {
    println!("cargo::rerun-if-changed=assets");
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico").set("ProductName", "Manpack").set("FileDescription", "Manpack voice");
        resource.compile().expect("version information compiles");
    }
}
