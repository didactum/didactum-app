use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web_dist = manifest_dir.join("../web/dist");
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    if !web_dist.join("index.html").is_file() {
        if profile == "release" {
            panic!("Missing web/dist/index.html for release build. Run `node scripts/build-assets.mjs` first.");
        }
        let _ = fs::create_dir_all(&web_dist);
        let _ = fs::write(
            web_dist.join("index.html"),
            "<!doctype html><html><body>Didactum debug placeholder</body></html>",
        );
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=native/macos_kiosk.m");
        cc::Build::new()
            .file("native/macos_kiosk.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_kiosk");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");

        println!("cargo:rerun-if-changed=native/macos_video.m");
        cc::Build::new()
            .file("native/macos_video.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_video");
        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=ImageIO");
        println!("cargo:rustc-link-lib=framework=CoreImage");

        println!("cargo:rerun-if-changed=native/macos_services.m");
        cc::Build::new()
            .file("native/macos_services.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_services");

        println!("cargo:rerun-if-changed=native/macos_dock.m");
        cc::Build::new()
            .file("native/macos_dock.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_dock");

        println!("cargo:rerun-if-changed=native/macos_folder.m");
        cc::Build::new()
            .file("native/macos_folder.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_folder");

        println!("cargo:rerun-if-changed=native/macos_haptics.m");
        cc::Build::new()
            .file("native/macos_haptics.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_haptics");
        println!("cargo:rustc-link-lib=framework=IOKit");

        println!("cargo:rerun-if-changed=native/macos_video_export.m");
        cc::Build::new()
            .file("native/macos_video_export.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_video_export");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=AVFAudio");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");

        println!("cargo:rerun-if-changed=native/macos_control.m");
        cc::Build::new()
            .file("native/macos_control.m")
            .flag("-fobjc-arc")
            .flag("-Wall")
            .flag("-Wextra")
            .compile("didactum_macos_control");
        println!("cargo:rustc-link-lib=framework=WebKit");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }

    tauri_build::build()
}
