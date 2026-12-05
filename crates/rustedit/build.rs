//! Puts the icon into rustedit.exe, so Explorer shows it. The file comes from
//! `assets/make_icon.py`.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/rustedit.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/rustedit.ico");
        res.set("ProductName", "RustEdit");
        res.set("FileDescription", "RustEdit");
        // A build script reports failure by panicking; cargo then shows the message and stops.
        if let Err(e) = res.compile() {
            panic!("embedding the icon in rustedit.exe: {e}");
        }
    }
}
