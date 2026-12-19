//! Embeds the freshly built Jarvis.exe (set JARVIS_EXE, default ../target/release/Jarvis.exe),
//! its version, and the installer's own icon and version details.
fn main() {
    // WebView2's loader logs through Event Tracing for Windows (advapi32).
    println!("cargo:rustc-link-lib=advapi32");
    let exe = std::env::var("JARVIS_EXE").unwrap_or_else(|_| "../target/release/Jarvis.exe".into());
    let exe = std::fs::canonicalize(&exe).unwrap_or_else(|_| panic!("build Jarvis.exe first: {exe} not found"));
    println!("cargo:rerun-if-changed={}", exe.display());
    println!("cargo:rerun-if-env-changed=JARVIS_EXE");
    println!("cargo:rustc-env=JARVIS_EXE_PATH={}", exe.display());
    let toml = std::fs::read_to_string("../Cargo.toml").expect("../Cargo.toml");
    let v = toml.lines().find_map(|l| l.strip_prefix("version = \"")).and_then(|l| l.strip_suffix('"')).expect("version").to_string();
    println!("cargo:rustc-env=JARVIS_VERSION={v}");
    println!("cargo:rerun-if-changed=../Cargo.toml");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../assets/jarvis.ico");
    res.set("ProductName", "Jarvis Setup");
    res.set("FileDescription", "Jarvis Setup");
    res.set("CompanyName", "Jarvis");
    res.set("ProductVersion", &v);
    if let Err(e) = res.compile() {
        println!("cargo:warning=icon not embedded: {e}");
    }
}
