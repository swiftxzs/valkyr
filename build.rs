fn main() {
    println!("cargo:rerun-if-changed=assets/valkyr.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/valkyr.ico");
        res.set("ProductName", "Valkyr");
        res.set("FileDescription", "Valkyr — Pure-Rust Windows Android Emulator");
        res.set("LegalCopyright", "Copyright (c) 2026 swiftxzs");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource icon embed skipped: {e}");
        }
    }
}
