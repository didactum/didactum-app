fn main() {
    println!("cargo:rerun-if-changed=native/macos_media.m");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        cc::Build::new()
            .file("native/macos_media.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_media");

        for framework in [
            "Foundation",
            "PDFKit",
            "ImageIO",
            "Vision",
            "CoreGraphics",
            "AppKit",
            "Speech",
            "AVFoundation",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
