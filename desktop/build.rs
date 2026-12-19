//! Embeds the app icon and version details into Jarvis.exe (Explorer, the taskbar, Settings > Apps).
fn main() {
    println!("cargo:rerun-if-changed=assets/jarvis.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/jarvis.ico");
        res.set("ProductName", "Jarvis");
        res.set("FileDescription", "Jarvis: tell your PC what to do");
        res.set("CompanyName", "Jarvis");
        res.set("LegalCopyright", "Jarvis contributors");
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon not embedded: {e}");
        }
    }
}
