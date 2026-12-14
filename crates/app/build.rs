//! Embeds the WinDrop application icon and version metadata into the Windows PE
//! files (`windrop.exe`, `windrop-ui.exe`, and the developer binaries).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/windrop.ico");

    // Only embed resources when the *target* is Windows (build.rs itself runs on the host).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_windows_resources();
}

#[cfg(windows)]
fn embed_windows_resources() {
    let mut res = winresource::WindowsResource::new();
    let icon_path = std::path::Path::new("../../assets/windrop.ico");
    if icon_path.is_file() {
        res.set_icon("../../assets/windrop.ico");
    } else {
        println!(
            "cargo:warning=assets/windrop.ico not found; embedding version metadata without icon"
        );
    }
    res.set("ProductName", "WinDrop")
        .set("FileDescription", "WinDrop \u{2014} AirDrop-compatible file transfer for Windows")
        .set("LegalCopyright", "GPL-2.0-or-later");
    if let Err(e) = res.compile() {
        // A missing resource compiler must not silently produce an icon-less release binary.
        panic!("failed to embed Windows resources: {e}");
    }
}

#[cfg(not(windows))]
fn embed_windows_resources() {}
