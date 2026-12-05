//! Hermetic installer flows: loopback release server and stub tools.

mod common;

use std::cmp::Ordering;
use std::path::Path;

use common::{recorder, script, Route, Server};
use omlx::{compare_versions, detect_omlx_version, OmlxError, OmlxInstaller};
use serde_json::json;

const IMAGE: &[u8] = b"fake disk image";
const IMAGE_SHA256: &str = "9e513563b30380336b9631c1b63bf08f52c84d4f6653281268ed49465231d58b";

/// Shaped like real `hdiutil attach -plist` output: only the last entity mounts.
const HDIUTIL: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "hdiutil $*" >> "$here/calls.log"
case "$1" in
attach)
    [ "$2 $3 $4" = "-nobrowse -readonly -plist" ] && [ -f "$5" ] || exit 64
    mkdir -p "$here/mnt/oMLX.app/Contents/MacOS"
    printf '#!/bin/sh\n' > "$here/mnt/oMLX.app/Contents/MacOS/omlx-cli"
    chmod 755 "$here/mnt/oMLX.app/Contents/MacOS/omlx-cli"
    cat <<EOF
<plist version="1.0"><dict><key>system-entities</key><array>
<dict><key>content-hint</key><string>GUID_partition_scheme</string><key>dev-entry</key><string>/dev/disk4</string></dict>
<dict><key>dev-entry</key><string>/dev/disk5s1</string><key>mount-point</key>
<string>$here/mnt</string><key>volume-kind</key><string>apfs</string></dict>
</array></dict></plist>
EOF
    ;;
detach) [ "$2" = "$here/mnt" ] || exit 64 ;;
*) exit 64 ;;
esac
"#;

const XATTR: &str = r#"#!/bin/sh
echo "xattr $*" >> "$(dirname "$0")/calls.log"
[ "$1 $2" = "-dr com.apple.quarantine" ] && [ -d "$3" ] || exit 64
"#;

const UV: &str = r#"#!/bin/sh
echo "uv $*" >> "$(dirname "$0")/calls.log"
case "$1 $2" in
"venv --python") [ "$3" = 3.12 ] || exit 64; mkdir -p "$4/bin" ;;
"pip install")
    [ "$3" = --python ] || exit 64
    printf '#!/bin/sh\n' > "$(dirname "$4")/omlx"; chmod 755 "$(dirname "$4")/omlx" ;;
*) exit 64 ;;
esac
"#;

fn installer(root: &Path, server: &Server) -> OmlxInstaller {
    for (name, body) in [("hdiutil", HDIUTIL), ("xattr", XATTR), ("uv", UV)] {
        script(&root.join(name), body);
    }
    let mut installer = OmlxInstaller::new(root.join("omlx"));
    installer.release_url = format!("{}/release", server.url);
    installer.hdiutil_cmd = root.join("hdiutil");
    installer.xattr_cmd = root.join("xattr");
    installer.uv_cmd = root.join("uv");
    installer.macos_version = "27.2".into();
    installer
}

fn release(server: &Server, name: &str, digest: &str) {
    server.json(
        "/release",
        json!({"tag_name": "v0.8.4", "assets": [{
            "name": name,
            "size": IMAGE.len(),
            "digest": format!("sha256:{digest}"),
            "browser_download_url": format!("{}/asset", server.url),
        }]}),
    );
    // GitHub answers asset downloads with a redirect.
    server.put("/asset", Route::Redirect("/blob".into()));
    server.put("/blob", Route::Body(IMAGE.to_vec()));
}

fn calls(root: &Path) -> String {
    std::fs::read_to_string(root.join("calls.log")).unwrap_or_default()
}

#[tokio::test]
async fn installs_from_the_disk_image_and_reports_progress() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    release(&server, "oMLX-0.8.4-macos26-27.dmg", IMAGE_SHA256);
    let (progress, events) = recorder();

    let found = installer(root.path(), &server)
        .install(progress)
        .await
        .unwrap();

    let app = root.path().join("omlx/oMLX.app");
    assert_eq!(found.path, app.join("Contents/MacOS/omlx-cli"));
    assert!(found.path.is_file());
    let calls = calls(root.path());
    assert!(calls.contains("hdiutil detach"), "{calls}");
    assert!(calls.contains(&format!("xattr -dr com.apple.quarantine {}", app.display())));
    assert!(!calls.contains("uv "), "{calls}");

    let events = events.lock().unwrap();
    let mut stages: Vec<&str> = events.iter().map(|e| e.stage.as_str()).collect();
    stages.dedup();
    assert_eq!(
        stages,
        [
            "resolving",
            "downloading",
            "mounting",
            "copying",
            "detaching",
            "clearing_quarantine",
            "done"
        ]
    );
    assert!(events
        .iter()
        .any(|e| e.bytes_done == Some(IMAGE.len() as u64)));
    assert!(events.last().unwrap().done && events.last().unwrap().error.is_none());
}

#[tokio::test]
async fn a_tampered_download_is_never_mounted_and_has_no_fallback() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    release(&server, "oMLX-0.8.4-macos26-27.dmg", &"0".repeat(64));
    let (progress, events) = recorder();

    let result = installer(root.path(), &server).install(progress).await;

    assert!(matches!(result, Err(OmlxError::Integrity(_))), "{result:?}");
    assert_eq!(calls(root.path()), "");
    assert!(!root.path().join("omlx/oMLX.app").exists());
    assert!(events.lock().unwrap().last().unwrap().error.is_some());
}

#[tokio::test]
async fn falls_back_to_uv_when_no_disk_image_fits() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    release(
        &server,
        "omlx-0.8.4-cp312-cp312-macosx_15_0_universal2.whl",
        IMAGE_SHA256,
    );
    let (progress, _events) = recorder();

    let found = installer(root.path(), &server)
        .install(progress)
        .await
        .unwrap();

    assert_eq!(found.source, "didactum-venv");
    let calls = calls(root.path());
    assert!(
        calls.contains(&format!(
            "omlx @ {}/asset#sha256={IMAGE_SHA256}",
            server.url
        )),
        "{calls}"
    );
}

#[test]
fn detect_omlx_version_reads_plist_and_venv_metadata_without_spawning() {
    let root = tempfile::tempdir().unwrap();

    // 1. App bundle Info.plist fast path (stub binary exits 99 if ever executed).
    let app_bin = root.path().join("oMLX.app/Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(app_bin.parent().unwrap()).unwrap();
    script(&app_bin, "#!/bin/sh\nexit 99\n");
    std::fs::write(
        root.path().join("oMLX.app/Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>oMLX</string>
  <key>CFBundleShortVersionString</key><string>0.8.4</string>
</dict></plist>"#,
    )
    .unwrap();
    assert_eq!(detect_omlx_version(&app_bin).as_deref(), Some("0.8.4"));

    // 2. Venv dist-info METADATA fast path (stub binary exits 99 if ever executed).
    let venv_bin = root.path().join("venv/bin/omlx");
    std::fs::create_dir_all(venv_bin.parent().unwrap()).unwrap();
    script(&venv_bin, "#!/bin/sh\nexit 99\n");
    let dist_info = root
        .path()
        .join("venv/lib/python3.12/site-packages/omlx-0.8.5.dist-info");
    std::fs::create_dir_all(&dist_info).unwrap();
    std::fs::write(dist_info.join("METADATA"), "Name: omlx\nVersion: 0.8.5\n").unwrap();
    assert_eq!(detect_omlx_version(&venv_bin).as_deref(), Some("0.8.5"));

    // 3. Venv _version.py fast path fallback when METADATA is absent.
    std::fs::remove_dir_all(&dist_info).unwrap();
    let pkg = root.path().join("venv/lib/python3.12/site-packages/omlx");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("_version.py"), "__version__ = \"0.8.6\"\n").unwrap();
    assert_eq!(detect_omlx_version(&venv_bin).as_deref(), Some("0.8.6"));
}

#[tokio::test]
async fn check_update_filters_drafts_and_prereleases_and_compares_semver() {
    assert_eq!(compare_versions("0.8.5", "0.8.1"), Ordering::Greater);
    assert_eq!(compare_versions("v0.10.0", "0.8.9"), Ordering::Greater);
    assert_eq!(compare_versions("v0.8.4", "0.8.4"), Ordering::Equal);
    assert_eq!(compare_versions("0.7.9", "0.8.0"), Ordering::Less);

    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    server.json(
        "/releases",
        json!([
            {"tag_name": "v0.9.0", "draft": true, "prerelease": false, "html_url": "https://example.invalid/draft"},
            {"tag_name": "v0.8.9", "draft": false, "prerelease": true, "html_url": "https://example.invalid/pre"},
            {"tag_name": "v0.8.8-rc1", "draft": false, "prerelease": false, "html_url": "https://example.invalid/rc"},
            {"tag_name": "v0.8.7-dev", "draft": false, "prerelease": false, "html_url": "https://example.invalid/dev"},
            {"tag_name": "v0.8.6b0", "draft": false, "prerelease": false, "html_url": "https://example.invalid/b0"},
            {"tag_name": "v0.8.2", "draft": false, "prerelease": false, "html_url": "https://example.invalid/v0.8.2", "body": "Older"},
            {"tag_name": "v0.8.5", "draft": false, "prerelease": false, "html_url": "https://example.invalid/v0.8.5", "body": "Adds Qwen4 support"}
        ]),
    );

    let mut inst = OmlxInstaller::new(root.path().join("omlx"));
    inst.releases_list_url = format!("{}/releases", server.url);

    let info = inst.check_update(Some("0.8.4"), true).await.unwrap();
    assert_eq!(info.installed_version.as_deref(), Some("0.8.4"));
    assert_eq!(info.latest_version.as_deref(), Some("0.8.5"));
    assert!(info.update_available);
    assert_eq!(
        info.release_url.as_deref(),
        Some("https://example.invalid/v0.8.5")
    );
    assert_eq!(info.release_notes.as_deref(), Some("Adds Qwen4 support"));
    assert!(info.managed_by_didactum);

    let current = inst.check_update(Some("v0.8.5"), false).await.unwrap();
    assert!(!current.update_available);
    assert!(!current.managed_by_didactum);
}
