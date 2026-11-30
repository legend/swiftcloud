//! The updater's path through the app, headless: a signed feed on loopback, the download and
//! unpacking, the capsule, the menu item, and the swap at quit. The worker runs inline (the
//! thread hop is `invoke_from_event_loop`'s); the install is a tarball one under a scratch
//! prefix, which every Unix runs (the macOS bundle swap is the engine's test).

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use swiftcloud_core::update::install::{Install, Ready};
use swiftcloud_core::update::{self, format, Asset, Feed, Manifest, Version};

use crate::updater::{fetch, Outcome, Updater};
use crate::AppWindow;
use slint::ComponentHandle;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-updater-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Serves `routes` (path → body) on loopback for the rest of the test run.
fn serve(routes: Vec<(String, Vec<u8>)>) -> String {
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
            let body = routes.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone());
            let head = match &body {
                Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body.unwrap_or_default());
        }
    });
    base
}

/// A signed feed offering `version` with `file` as this platform's `format`.
fn feed(version: &str, file: &Path, format: &str) -> Feed {
    let name = file.file_name().unwrap().to_str().unwrap().to_string();
    let files = serve(vec![(format!("/{name}"), std::fs::read(file).unwrap())]);
    let (sha256, size) = update::file_digest(file).unwrap();
    let m = Manifest {
        product: update::PRODUCT.into(),
        version: version.into(),
        date: None,
        notes: None,
        page: Some("https://example.invalid/release".into()),
        assets: vec![Asset {
            platform: update::platform(),
            format: format.into(),
            url: format!("{files}/{name}"),
            sha256,
            size,
        }],
    };
    let (private, public) = update::generate_key().unwrap();
    let json = serde_json::to_vec(&m).unwrap();
    let sig = update::sign_manifest(&json, &private).unwrap();
    let base = serve(vec![("/latest.json".into(), json), ("/latest.json.sig".into(), sig.into_bytes())]);
    Feed { url: format!("{base}/latest.json"), keys: vec![public] }
}

type Toasts = Rc<RefCell<Vec<(String, bool)>>>;

fn window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    AppWindow::new().unwrap()
}

fn updater(ui: &AppWindow, feed: Option<Feed>, install: Install, work: PathBuf) -> (Updater, Toasts) {
    let toasts: Toasts = Rc::default();
    let sink = toasts.clone();
    let toast = Box::new(move |text: &str, error: bool| sink.borrow_mut().push((text.to_string(), error)));
    (Updater::with(ui, toast, feed, install, Version::parse("0.1.0").unwrap(), work, false), toasts)
}

/// The last run put 0.2.0 in place, yet this is still 0.1.0: the person is told, not sent
/// through the same thing at every quit.
#[test]
fn an_update_that_didnt_take_offers_the_download() {
    let dir = scratch("failed");
    let work = dir.join("Updates");
    std::fs::write(dir.join("Updates.pending"), "0.2.0\n").unwrap();
    let ui = window();
    let ready = || Ready::Installer(dir.join("setup.exe"));
    let install = Install::WindowsInstaller { dir: dir.join("app") };
    let (u, _) = updater(&ui, None, install.clone(), work.clone());
    u.finished(Outcome::Ready(Version::parse("0.2.0").unwrap(), ready()));
    assert_eq!(ui.get_update_text(), "SwiftCloud 0.2.0 couldn't install itself.");
    assert_eq!(ui.global::<crate::Pages>().get_update_action(), "Download");
    u.at_quit();
    assert!(!dir.join("Updates.pending").exists(), "not tried again");
    // A newer one gets its chance, and one that took leaves nothing behind.
    std::fs::write(dir.join("Updates.pending"), "0.2.0").unwrap();
    let (u, _) = updater(&ui, None, install.clone(), work.clone());
    u.finished(Outcome::Ready(Version::parse("0.3.0").unwrap(), ready()));
    assert_eq!((ui.get_update_button(), u.failed_version()), ("Restart".into(), Version::parse("0.2.0")));
    std::fs::write(dir.join("Updates.pending"), "0.1.0").unwrap();
    let (u, _) = updater(&ui, None, install, work);
    assert_eq!(u.failed_version(), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_new_release_is_fetched_announced_and_installed_at_quit() {
    let dir = scratch("tarball");
    let src = dir.join("src/swiftcloud-0.2.0");
    std::fs::create_dir_all(src.join("usr/bin")).unwrap();
    std::fs::write(src.join("usr/bin/swiftcloud"), b"new").unwrap();
    std::fs::write(src.join("install.sh"), "cp -R \"$(dirname \"$0\")/usr/.\" \"$PREFIX/\"\n").unwrap();
    let tarball = dir.join("swiftcloud-0.2.0.tar.gz");
    let ok = std::process::Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(dir.join("src"))
        .arg("swiftcloud-0.2.0")
        .status()
        .unwrap();
    assert!(ok.success());
    let prefix = dir.join("local");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::write(prefix.join("bin/swiftcloud"), b"old").unwrap();

    let ui = window();
    let feed = feed("0.2.0", &tarball, format::TAR_GZ);
    let install = Install::Tarball { prefix: prefix.clone() };
    let work = dir.join("work");
    let (u, toasts) = updater(&ui, Some(feed.clone()), install.clone(), work.clone());

    u.finished(fetch(&feed, &install, &Version::parse("0.1.0").unwrap(), &work));
    assert_eq!(ui.get_update_text(), "SwiftCloud 0.2.0 is ready to install.");
    assert_eq!(ui.get_update_button(), "Restart");
    assert_eq!(std::fs::read(prefix.join("bin/swiftcloud")).unwrap(), b"old", "nothing changes while running");

    // Dismissed: gone for now; the menu item brings it back without looking again.
    ui.invoke_update_dismissed();
    assert_eq!(ui.get_update_text(), "");
    u.check_now();
    assert_eq!(ui.get_update_text(), "SwiftCloud 0.2.0 is ready to install.");
    assert!(toasts.borrow().is_empty());

    // Quitting installs it, once.
    u.at_quit();
    assert_eq!(std::fs::read(prefix.join("bin/swiftcloud")).unwrap(), b"new");
    u.at_quit();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_install_that_cant_update_itself_offers_the_download() {
    let dir = scratch("manual");
    let file = dir.join("SwiftCloud-0.2.0.zip");
    std::fs::write(&file, b"zip").unwrap();
    let ui = window();
    let feed = feed("0.2.0", &file, format::APP_ZIP);
    let install = Install::Manual { reason: "Installed by the package manager.".into() };
    let (u, _) = updater(&ui, Some(feed.clone()), install.clone(), dir.join("work"));
    u.finished(fetch(&feed, &install, &Version::parse("0.1.0").unwrap(), &dir.join("work")));
    assert_eq!(ui.get_update_text(), "SwiftCloud 0.2.0 is available.");
    assert_eq!(ui.get_update_button(), "Download");
    assert!(!dir.join("work").exists(), "nothing was downloaded");
    // Nothing to put in place at quit.
    u.at_quit();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_bad_signature_or_an_old_release_changes_nothing() {
    let dir = scratch("refused");
    let file = dir.join("SwiftCloud-0.2.0.tar.gz");
    std::fs::write(&file, b"tar").unwrap();
    let ui = window();
    let mut forged = feed("0.2.0", &file, format::TAR_GZ);
    forged.keys = vec![update::generate_key().unwrap().1];
    let install = Install::Tarball { prefix: dir.join("prefix") };
    let (u, _) = updater(&ui, Some(forged.clone()), install.clone(), dir.join("work"));
    u.finished(fetch(&forged, &install, &Version::parse("0.1.0").unwrap(), &dir.join("work")));
    assert_eq!(ui.get_update_text(), "", "a manifest signed by someone else is ignored");
    let same = feed("0.1.0", &file, format::TAR_GZ);
    u.finished(fetch(&same, &install, &Version::parse("0.1.0").unwrap(), &dir.join("work")));
    assert_eq!(ui.get_update_text(), "");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_development_build_says_so_when_asked() {
    let ui = window();
    let (u, toasts) = updater(&ui, None, Install::Manual { reason: String::new() }, scratch("dev"));
    u.check_now();
    let toasts = toasts.borrow();
    assert_eq!(toasts.len(), 1);
    assert!(toasts[0].0.contains("development build"), "{toasts:?}");
}
