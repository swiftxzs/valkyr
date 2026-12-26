fn main() {
    println!("cargo:rerun-if-changed=assets/valkyr.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/valkyr.ico");
        res.set("ProductName", "Valkyr");
        res.set("CompanyName", "swiftxzs");
        res.set("InternalName", "valkyr");
        res.set("OriginalFilename", "valkyr.exe");
        res.set("FileDescription", "Valkyr — Native Windows Android Emulator Frontend");
        res.set("LegalCopyright", "Copyright (c) 2026 swiftxzs");
        if let Err(e) = res.compile() {
            if std::env::var("PROFILE").as_deref() == Ok("release") {
                panic!("winresource failed during release build (rc.exe required): {e}");
            }
            println!("cargo:warning=winresource icon embed skipped: {e}");
        }
    }
}
