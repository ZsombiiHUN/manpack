fn main() {
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set("ProductName", "Manpack").set("FileDescription", "Manpack voice");
        resource.compile().expect("version information compiles");
    }
}
