use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use super::install::{swap_dir, Install};
// The rename and the install kinds the Windows updater doesn't meet are unix-tested.
#[cfg(unix)]
use super::install::{replace_file, Ready};
use super::*;

fn v(s: &str) -> Version {
    Version::parse(s).unwrap_or_else(|| panic!("{s}"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-update-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Serves `routes` (path → body) over loopback until the test ends.
fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let reply = match routes.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => {
                    let mut r =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                            .into_bytes();
                    r.extend_from_slice(body);
                    r
                }
                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            };
            let _ = stream.write_all(&reply);
        }
    });
    base
}

fn manifest(version: &str, assets: Vec<Asset>) -> Manifest {
    Manifest {
        product: PRODUCT.into(),
        version: version.into(),
        date: None,
        notes: Some("Fixes.".into()),
        page: Some("https://example.invalid/release".into()),
        assets,
    }
}

fn asset_for(body: &[u8], url: String, format: &str) -> Asset {
    let sha256 = hex(ring::digest::digest(&ring::digest::SHA256, body).as_ref());
    Asset { platform: platform(), format: format.into(), url, sha256, size: body.len() as u64 }
}

#[test]
fn versions_order_like_semver() {
    let order = [
        "0.1.0-alpha",
        "0.1.0-alpha.1",
        "0.1.0-alpha.beta",
        "0.1.0-beta.2",
        "0.1.0-beta.11",
        "0.1.0-rc.1",
        "0.1.0",
        "0.1.1",
        "0.2.0",
        "1.0.0",
        "10.0.0",
    ];
    for pair in order.windows(2) {
        assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
    }
    assert_eq!(v("v1.2.3"), v("1.2.3"), "a tag's v");
    assert_eq!(v("1.2.3+build.5"), v("1.2.3"), "build metadata doesn't count");
    assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
    for bad in ["", "1", "1.2", "1.2.3.4", "1.x.3", "1.2.3-", "1.2.3-a..b", "-1.2.3", "1.2.+3"] {
        assert_eq!(Version::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn a_signed_manifest_verifies_and_anything_else_is_refused() {
    let (private, public) = generate_key().unwrap();
    assert_eq!(public_key_of(&private).unwrap(), public);
    let json = serde_json::to_vec(&manifest("0.2.0", vec![])).unwrap();
    let sig = sign_manifest(&json, &private).unwrap();
    assert_eq!(verify_manifest(&json, &sig, &[&public]).unwrap().version, "0.2.0");

    // One changed byte.
    let mut tampered = json.clone();
    let at = tampered.windows(5).position(|w| w == b"0.2.0").unwrap();
    tampered[at] = b'9';
    assert!(verify_manifest(&tampered, &sig, &[&public]).is_err());
    // Someone else's key, garbage, an empty key list.
    let (_, other) = generate_key().unwrap();
    assert!(verify_manifest(&json, &sig, &[&other]).is_err());
    assert!(verify_manifest(&json, "not base64!", &[&public]).is_err());
    assert!(verify_manifest(&json, &sig, &[]).is_err());
    // A rotation: either key of the list will do.
    assert!(verify_manifest(&json, &sig, &[&other, &public]).is_ok());

    // Signed, but not ours, or not usable.
    let mut m = manifest("0.2.0", vec![]);
    m.product = "something-else".into();
    let json = serde_json::to_vec(&m).unwrap();
    assert!(verify_manifest(&json, &sign_manifest(&json, &private).unwrap(), &[&public]).is_err());
    let json = serde_json::to_vec(&manifest("soon", vec![])).unwrap();
    assert!(verify_manifest(&json, &sign_manifest(&json, &private).unwrap(), &[&public]).is_err());
    let mut a = asset_for(b"x", "http://h/x".into(), format::NSIS);
    a.sha256 = "abc".into();
    let json = serde_json::to_vec(&manifest("0.2.0", vec![a])).unwrap();
    assert!(verify_manifest(&json, &sign_manifest(&json, &private).unwrap(), &[&public]).is_err());
}

#[test]
fn an_older_build_reads_a_manifest_with_kinds_it_doesnt_know() {
    let json = br#"{"product":"swiftcloud","version":"0.3.0","future":"field","assets":[
        {"platform":"macos-aarch64","format":"pkg-2030","url":"u","sha256":"00000000000000000000000000000000000000000000000000000000000000ff","size":1},
        {"platform":"macos-aarch64","format":"app-zip","url":"u2","sha256":"00000000000000000000000000000000000000000000000000000000000000ff","size":2}]}"#;
    let (private, public) = generate_key().unwrap();
    let m = verify_manifest(json, &sign_manifest(json, &private).unwrap(), &[&public]).unwrap();
    assert_eq!(m.asset("macos-aarch64", format::APP_ZIP).map(|a| a.url.as_str()), Some("u2"));
}

#[test]
fn only_a_newer_version_is_offered() {
    let a = asset_for(b"setup", "http://h/setup.exe".into(), format::NSIS);
    let m = manifest("0.2.0", vec![a.clone()]);
    let here = platform();
    assert!(offer(m.clone(), &v("0.2.0"), &here, Some(format::NSIS)).is_none(), "the same version");
    assert!(offer(m.clone(), &v("0.3.0"), &here, Some(format::NSIS)).is_none(), "a downgrade");
    let o = offer(m.clone(), &v("0.2.0-rc.1"), &here, Some(format::NSIS)).unwrap();
    assert_eq!(o.asset, Some(a));
    // Newer, but nothing for this install: still offered (the release page).
    let o = offer(m.clone(), &v("0.1.0"), &here, Some(format::APPIMAGE)).unwrap();
    assert_eq!((o.version, o.asset), (v("0.2.0"), None));
    assert!(offer(m, &v("0.1.0"), "plan9-mips", Some(format::NSIS)).unwrap().asset.is_none());
}

#[test]
fn check_and_download_over_http() {
    let body = b"the installer".repeat(1000);
    let (private, public) = generate_key().unwrap();
    // The URL is only known once the server is up: serve a placeholder route list built
    // in two steps (server for the file first).
    let files = serve(vec![("/SwiftCloud-0.2.0-setup.exe", body.clone()), ("/short", body[..10].to_vec())]);
    let good = asset_for(&body, format!("{files}/SwiftCloud-0.2.0-setup.exe"), format::NSIS);
    let json = serde_json::to_vec(&manifest("0.2.0", vec![good.clone()])).unwrap();
    let sig = sign_manifest(&json, &private).unwrap();
    let feed_base = serve(vec![("/latest.json", json.clone()), ("/latest.json.sig", sig.into_bytes())]);
    let feed = Feed { url: format!("{feed_base}/latest.json"), keys: vec![public.clone()] };
    let agent = agent();

    let o = check(&agent, &feed, &v("0.1.0"), Some(format::NSIS)).unwrap().unwrap();
    assert_eq!(o.asset.as_ref(), Some(&good));
    assert!(check(&agent, &feed, &v("0.2.0"), Some(format::NSIS)).unwrap().is_none());
    // The wrong key: refused before anything is offered.
    let (_, other) = generate_key().unwrap();
    let wrong = Feed { url: feed.url.clone(), keys: vec![other] };
    assert!(check(&agent, &wrong, &v("0.1.0"), Some(format::NSIS)).is_err());
    // No signature next to the manifest.
    let unsigned = serve(vec![("/latest.json", json)]);
    assert!(
        check(&agent, &Feed { url: format!("{unsigned}/latest.json"), keys: vec![public] }, &v("0.1.0"), None).is_err()
    );

    let dir = scratch("download");
    let mut seen = 0;
    let file = download(&agent, &good, &dir, &mut |got, total| {
        assert_eq!(total, body.len() as u64);
        seen = got;
    })
    .unwrap();
    assert_eq!(seen, body.len() as u64);
    assert_eq!(std::fs::read(&file).unwrap(), body);
    assert_eq!(file.file_name().unwrap(), "SwiftCloud-0.2.0-setup.exe");
    // Again: the finished file is reused (the server isn't asked: point the URL nowhere).
    let mut offline = good.clone();
    offline.url = "http://127.0.0.1:9/SwiftCloud-0.2.0-setup.exe".into();
    assert_eq!(download(&agent, &offline, &dir, &mut |_, _| {}).unwrap(), file);

    // A file that doesn't match: an error, and nothing left behind.
    let mut wrong_hash = good.clone();
    wrong_hash.url = format!("{files}/SwiftCloud-0.2.0-setup.exe?again");
    wrong_hash.sha256 = "0".repeat(64);
    let dir2 = scratch("download-bad");
    assert!(download(&agent, &wrong_hash, &dir2, &mut |_, _| {}).is_err());
    let mut smaller = good.clone();
    smaller.size -= 1;
    assert!(download(&agent, &smaller, &dir2, &mut |_, _| {}).is_err(), "more bytes than announced");
    let mut short = good;
    short.url = format!("{files}/short");
    assert!(download(&agent, &short, &dir2, &mut |_, _| {}).is_err(), "fewer bytes than announced");
    assert_eq!(std::fs::read_dir(&dir2).unwrap().count(), 0, "no partial files stay");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

#[test]
fn file_names_come_from_the_url_and_stay_in_the_folder() {
    assert_eq!(file_name("https://h/a/SwiftCloud-1.0.0.zip?x=1#y"), "SwiftCloud-1.0.0.zip");
    assert_eq!(file_name("https://h/a/..%2f..%2fetc"), "_2f.._2fetc");
    assert_eq!(file_name("https://h/"), "update");
    assert_eq!(file_name("https://h/..."), "update");
}

#[test]
fn a_manifest_is_built_from_the_release_files() {
    let dir = scratch("manifest");
    let f = dir.join("SwiftCloud-0.2.0.zip");
    std::fs::write(&f, b"abc").unwrap();
    let m = manifest_for(
        "0.2.0",
        None,
        None,
        None,
        &[("macos-aarch64".into(), format::APP_ZIP.into(), f, "https://h/SwiftCloud-0.2.0.zip".into())],
    )
    .unwrap();
    assert_eq!(m.assets[0].sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(m.assets[0].size, 3);
    assert!(manifest_for("next", None, None, None, &[]).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn installs_are_told_apart() {
    let dir = scratch("detect");
    let manual = |i: Install| matches!(i, Install::Manual { .. });

    // macOS: a bundle in a folder the user can write.
    let app = dir.join("Applications/SwiftCloud.app");
    let exe = app.join("Contents/MacOS/swiftcloud");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    assert_eq!(Install::detect_from("macos", &exe, None), Install::MacApp { bundle: app.clone() });
    assert_eq!(Install::detect_from("macos", &exe, None).format(), Some(format::APP_ZIP));
    let translocated =
        Path::new("/private/var/folders/x/AppTranslocation/ABC/d/SwiftCloud.app/Contents/MacOS/swiftcloud");
    assert!(manual(Install::detect_from("macos", translocated, None)));
    assert!(manual(Install::detect_from("macos", &dir.join("target/release/swiftcloud"), None)), "no bundle");

    // Windows: the installer's folder has the uninstaller.
    let win = dir.join("Programs/SwiftCloud");
    std::fs::create_dir_all(&win).unwrap();
    assert!(manual(Install::detect_from("windows", &win.join("swiftcloud.exe"), None)));
    std::fs::write(win.join("uninstall.exe"), b"").unwrap();
    assert_eq!(
        Install::detect_from("windows", &win.join("swiftcloud.exe"), None),
        Install::WindowsInstaller { dir: win.clone() }
    );

    // Linux: an AppImage, a tarball install in ~/.local, the .deb's /usr.
    let image = dir.join("SwiftCloud.AppImage");
    std::fs::write(&image, b"").unwrap();
    assert_eq!(
        Install::detect_from("linux", Path::new("/tmp/.mount_x/usr/bin/swiftcloud"), Some(&image)),
        Install::AppImage { path: image.clone() }
    );
    let local = dir.join(".local");
    std::fs::create_dir_all(local.join("bin")).unwrap();
    std::fs::create_dir_all(local.join("share/applications")).unwrap();
    assert!(manual(Install::detect_from("linux", &local.join("bin/swiftcloud"), None)), "no .desktop file");
    std::fs::write(local.join("share/applications/swiftcloud.desktop"), b"").unwrap();
    assert_eq!(
        Install::detect_from("linux", &local.join("bin/swiftcloud"), None),
        Install::Tarball { prefix: local.clone() }
    );
    assert!(manual(Install::detect_from("linux", Path::new("/usr/bin/swiftcloud"), None)));
    assert!(manual(Install::detect_from("linux", &dir.join("target/release/swiftcloud"), None)));
    assert!(manual(Install::detect_from("haiku", &exe, None)));
    assert_eq!(Install::Manual { reason: String::new() }.format(), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_bundle_is_swapped_whole_and_a_failed_swap_keeps_the_old_one() {
    let dir = scratch("swap");
    let current = dir.join("Apps/SwiftCloud.app");
    std::fs::create_dir_all(current.join("Contents/MacOS")).unwrap();
    std::fs::write(current.join("Contents/MacOS/swiftcloud"), b"old").unwrap();
    std::fs::write(current.join("Contents/old-only"), b"").unwrap();
    let new = dir.join("work/app/SwiftCloud.app");
    std::fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
    std::fs::write(new.join("Contents/MacOS/swiftcloud"), b"new").unwrap();

    swap_dir(&current, &new).unwrap();
    assert_eq!(std::fs::read(current.join("Contents/MacOS/swiftcloud")).unwrap(), b"new");
    assert!(!current.join("Contents/old-only").exists(), "nothing of the old bundle is mixed in");
    let left: Vec<_> = std::fs::read_dir(dir.join("Apps")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, vec![std::ffi::OsString::from("SwiftCloud.app")], "no .incoming / .outgoing left");

    // The update vanished before the swap: the app stays as it was.
    assert!(swap_dir(&current, &dir.join("work/app/missing.app")).is_err());
    assert_eq!(std::fs::read(current.join("Contents/MacOS/swiftcloud")).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_running_binary_is_replaced_by_rename() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("replace");
    let current = dir.join("swiftcloud");
    std::fs::write(&current, b"old").unwrap();
    // An open handle stands for the running process: it keeps reading the old file.
    let held = std::fs::File::open(&current).unwrap();
    let new = dir.join("downloaded");
    std::fs::write(&new, b"new").unwrap();
    replace_file(&current, &new).unwrap();
    assert_eq!(std::fs::read(&current).unwrap(), b"new");
    assert_eq!(std::fs::metadata(&current).unwrap().permissions().mode() & 0o777, 0o755);
    let mut old = String::new();
    std::io::Read::read_to_string(&mut &held, &mut old).unwrap();
    assert_eq!(old, "old");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_tarball_update_installs_under_its_prefix() {
    let dir = scratch("tarball");
    // The release tarball's layout (scripts/package-linux.sh).
    let src = dir.join("src/swiftcloud-0.2.0-x86_64");
    std::fs::create_dir_all(src.join("usr/bin")).unwrap();
    std::fs::create_dir_all(src.join("usr/share/applications")).unwrap();
    std::fs::write(src.join("usr/bin/swiftcloud"), b"new").unwrap();
    std::fs::write(src.join("usr/share/applications/swiftcloud.desktop"), b"Exec=swiftcloud %U\n").unwrap();
    std::fs::write(
        src.join("install.sh"),
        "set -eu\nhere=$(cd \"$(dirname \"$0\")\" && pwd)\ncp -R \"$here/usr/.\" \"$PREFIX/\"\n",
    )
    .unwrap();
    let tarball = dir.join("swiftcloud-0.2.0-x86_64.tar.gz");
    let ok = std::process::Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(dir.join("src"))
        .arg("swiftcloud-0.2.0-x86_64")
        .status()
        .unwrap();
    assert!(ok.success());

    let prefix = dir.join("local");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::create_dir_all(prefix.join("share/applications")).unwrap();
    std::fs::write(prefix.join("bin/swiftcloud"), b"old").unwrap();
    std::fs::write(prefix.join("share/applications/swiftcloud.desktop"), b"old").unwrap();
    let install = Install::Tarball { prefix: prefix.clone() };
    let ready = install.prepare(&tarball, &dir.join("work")).unwrap();
    assert!(matches!(&ready, Ready::Tarball(root) if root.ends_with("swiftcloud-0.2.0-x86_64")));
    install.apply(&ready, false, std::process::id()).unwrap();
    assert_eq!(std::fs::read(prefix.join("bin/swiftcloud")).unwrap(), b"new");
    assert_eq!(std::fs::read(prefix.join("share/applications/swiftcloud.desktop")).unwrap(), b"Exec=swiftcloud %U\n");
    // A file of the wrong kind for this install is refused.
    assert!(install.apply(&Ready::Installer(tarball), false, 1).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// The macOS path end to end with real tools: ditto's zip, an ad-hoc signature, the checks
/// that refuse a bundle whose sealed files were changed or that is another app.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_update_is_unzipped_checked_and_swapped() {
    use std::process::Command;
    let dir = scratch("mac");
    let make_app = |at: &Path, id: &str, body: &str| {
        std::fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        std::fs::write(
            at.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>{id}</string>\
                 <key>CFBundleExecutable</key><string>swiftcloud</string></dict></plist>"
            ),
        )
        .unwrap();
        let exe = at.join("Contents/MacOS/swiftcloud");
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        std::fs::write(at.join("Contents/marker"), body).unwrap();
        // Resources are sealed by the signature; a stray file at Contents/ isn't allowed.
        std::fs::create_dir_all(at.join("Contents/Resources")).unwrap();
        std::fs::rename(at.join("Contents/marker"), at.join("Contents/Resources/marker")).unwrap();
        let s = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier", id])
            .arg(at)
            .output()
            .unwrap();
        assert!(s.status.success(), "{}", String::from_utf8_lossy(&s.stderr));
    };
    let zip = |app: &Path, to: &Path| {
        let s = Command::new("/usr/bin/ditto").args(["-c", "-k", "--keepParent"]).arg(app).arg(to).status().unwrap();
        assert!(s.success());
    };
    let current = dir.join("Applications/SwiftCloud.app");
    make_app(&current, "app.swiftcloud.SwiftCloud", "old");
    let release = dir.join("release/SwiftCloud.app");
    make_app(&release, "app.swiftcloud.SwiftCloud", "new");
    let good = dir.join("SwiftCloud-good.zip");
    zip(&release, &good);
    let install = Install::MacApp { bundle: current.clone() };
    let ready = install.prepare(&good, &dir.join("work")).unwrap();
    install.apply(&ready, false, std::process::id()).unwrap();
    assert_eq!(std::fs::read_to_string(current.join("Contents/Resources/marker")).unwrap(), "new");
    let verify =
        Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(&current).status().unwrap();
    assert!(verify.success(), "the installed bundle's signature is the release's, intact");

    // A sealed file changed after signing.
    std::fs::write(release.join("Contents/Resources/marker"), "tampered").unwrap();
    let tampered = dir.join("SwiftCloud-tampered.zip");
    zip(&release, &tampered);
    assert!(install.prepare(&tampered, &dir.join("work")).is_err());
    // Another app altogether.
    let other = dir.join("other/SwiftCloud.app");
    make_app(&other, "com.example.Other", "x");
    let other_zip = dir.join("Other.zip");
    zip(&other, &other_zip);
    assert!(install.prepare(&other_zip, &dir.join("work")).is_err());
    let _ = std::fs::remove_dir_all(dir);
}
