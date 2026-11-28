//! Browser session import against fake profiles generated in a temp folder (never a real
//! browser's data): Firefox's plain `moz_cookies`, Chromium's encrypted `cookies` (the
//! Linux `v10` scheme, plus schema 24's host digest), profile choice, the errors' wording,
//! and the whole import through a mocked `GET /me`.

use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::mock_http::{shapes, MockServer, Reply};
use crate::test_stores::sync_store;

fn home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("swiftcloud-browser-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn linux(home: &Path) -> Locations {
    Locations { home: home.to_path_buf(), macos: false, windows_appdata: None }
}

fn firefox_profile(home: &Path, profile: &str, cookies: &[(&str, &str, &str, i64)]) {
    let dir = home.join(".mozilla/firefox").join(profile);
    std::fs::create_dir_all(&dir).unwrap();
    let c = Connection::open(dir.join("cookies.sqlite")).unwrap();
    c.execute("CREATE TABLE moz_cookies (name TEXT, value TEXT, host TEXT, path TEXT, lastAccessed INTEGER)", [])
        .unwrap();
    for (name, value, host, at) in cookies {
        c.execute("INSERT INTO moz_cookies VALUES (?,?,?,'/',?)", rusqlite::params![name, value, host, at]).unwrap();
    }
}

/// A Chromium profile in the Linux `~/.config/google-chrome/<profile>/Network/Cookies`.
fn chrome_profile(home: &Path, profile: &str, schema: i64, cookies: &[(&str, &str, &str, i64)]) {
    let dir = home.join(".config/google-chrome").join(profile).join("Network");
    std::fs::create_dir_all(&dir).unwrap();
    let c = Connection::open(dir.join("Cookies")).unwrap();
    c.execute("CREATE TABLE meta (key TEXT, value TEXT)", []).unwrap();
    c.execute("INSERT INTO meta VALUES ('version', ?)", [schema.to_string()]).unwrap();
    c.execute(
        "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT, last_access_utc INTEGER)",
        [],
    )
    .unwrap();
    let key = linux_v10_key();
    for (host, name, value, at) in cookies {
        let digest = (schema >= 24).then(|| crate::hash::sha256(host.as_bytes()));
        let blob = encrypt_cookie_value(&key, value, digest.as_ref());
        c.execute("INSERT INTO cookies VALUES (?,?,'',?,'/',?)", rusqlite::params![host, name, blob, at]).unwrap();
    }
}

fn keys(k: BrowserKind, prefix: &[u8], _db: &Path) -> Result<CookieKey> {
    assert!(!k.is_firefox());
    assert_eq!(prefix, b"v10");
    Ok(CookieKey::Cbc(linux_v10_key()))
}

fn refuse(_: BrowserKind, _: &[u8], _: &Path) -> Result<CookieKey> {
    Err(Error::Message("Keychain access was denied, so Google Chrome's cookies can't be read.".into()))
}

#[test]
fn chromium_keys_match_the_linux_default() {
    // PBKDF2-SHA1("peanuts", "saltysalt", 1, 16), from Python's hashlib.
    assert_eq!(
        linux_v10_key().iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "fd621fe5a2b402539dfa147ca9272778"
    );
    // And macOS's 1003 rounds, for the secret "saltysaltpass" (a made-up one).
    let key = derive_key(b"saltysaltpass", 1003);
    assert_eq!(key.iter().map(|b| format!("{b:02x}")).collect::<String>(), "c23d5f2edacf372fa6332300b7b9f257");
}

#[test]
fn firefox_cookies_of_soundcloud_only() {
    let h = home("ff");
    firefox_profile(
        &h,
        "abc.default-release",
        &[
            ("oauth_token", "2-12345-token", ".soundcloud.com", 10),
            ("sc_session", "sess", "api-auth.soundcloud.com", 11),
            ("other", "nope", ".example.com", 12),
            ("lookalike", "nope", "notsoundcloud.com", 13),
            ("empty", "", ".soundcloud.com", 14),
        ],
    );
    let cookies = soundcloud_cookies(BrowserKind::Firefox, &linux(&h), &refuse).unwrap();
    let mut names: Vec<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["oauth_token", "sc_session"], "no other host's rows, no empty values");
    assert!(!format!("{cookies:?}").contains("2-12345-token"), "Debug hides values");
    assert!(BrowserKind::Firefox.is_installed(&linux(&h)));
    assert!(!BrowserKind::Chrome.is_installed(&linux(&h)));
    assert_eq!(installed(&linux(&h)), [BrowserKind::Firefox]);
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn chromium_values_decrypt_with_and_without_the_host_digest() {
    for schema in [20, 24] {
        let h = home(&format!("chrome{schema}"));
        chrome_profile(
            &h,
            "Default",
            schema,
            &[(".soundcloud.com", "oauth_token", "2-777-secret", 5), ("example.com", "x", "y", 6)],
        );
        let cookies = soundcloud_cookies(BrowserKind::Chrome, &linux(&h), &keys).unwrap();
        assert_eq!(cookies.len(), 1, "schema {schema}");
        assert_eq!((cookies[0].name.as_str(), cookies[0].value.as_str()), ("oauth_token", "2-777-secret"));
        let _ = std::fs::remove_dir_all(h);
    }
}

#[test]
fn the_most_recently_used_profile_with_a_session_wins() {
    let h = home("profiles");
    chrome_profile(&h, "Default", 24, &[(".soundcloud.com", "oauth_token", "old-account", 100)]);
    chrome_profile(&h, "Profile 1", 24, &[(".soundcloud.com", "oauth_token", "new-account", 900)]);
    chrome_profile(&h, "Profile 2", 24, &[(".soundcloud.com", "sc_session", "no-token-here", 5000)]);
    let cookies = soundcloud_cookies(BrowserKind::Chrome, &linux(&h), &keys).unwrap();
    // A profile with an api token outranks one that only names the web session; the
    // newest among the same kind wins.
    assert_eq!(cookies.iter().find(|c| c.name == "oauth_token").unwrap().value, "new-account");
    let _ = std::fs::remove_dir_all(h);
    let h = home("profiles-web-only");
    chrome_profile(&h, "Default", 24, &[(".soundcloud.com", "sc_session", "web", 100)]);
    chrome_profile(&h, "Profile 1", 24, &[(".soundcloud.com", "sc_session", "newest-web", 900)]);
    let cookies = soundcloud_cookies(BrowserKind::Chrome, &linux(&h), &keys).unwrap();
    assert_eq!(cookies.iter().find(|c| c.name == "sc_session").unwrap().value, "newest-web");
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn errors_say_what_to_do() {
    let h = home("errors");
    let msg = |k| soundcloud_cookies(k, &linux(&h), &keys).unwrap_err().describe();
    assert_eq!(msg(BrowserKind::Brave), "Brave doesn't seem to be installed.");
    std::fs::create_dir_all(h.join(".config/google-chrome/Default")).unwrap();
    assert_eq!(msg(BrowserKind::Chrome), "No Google Chrome profile with cookies was found.");
    chrome_profile(&h, "Default", 24, &[("example.com", "a", "b", 1)]);
    assert_eq!(
        msg(BrowserKind::Chrome),
        "You don't seem to be signed in to SoundCloud in Google Chrome. Sign in there, then try again."
    );
    // The keychain refusing stops the search with its own words.
    chrome_profile(&h, "Profile 3", 24, &[(".soundcloud.com", "oauth_token", "t", 1)]);
    let e = soundcloud_cookies(BrowserKind::Chrome, &linux(&h), &refuse).unwrap_err();
    assert_eq!(e.describe(), "Keychain access was denied, so Google Chrome's cookies can't be read.");
    let _ = std::fs::remove_dir_all(h);
}

/// macOS refusing a browser's folder or cookie file (EPERM from a privacy protection, EACCES
/// from the file's mode: the same `PermissionDenied`) is reported as such, with the way out,
/// not as "you're not signed in" (an unreadable profile used to be skipped silently).
#[cfg(unix)]
#[test]
fn a_refused_profile_says_how_to_allow_it() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let h = home("privacy");
    let loc = Locations { home: h.clone(), macos: true, windows_appdata: None };
    let root = h.join("Library/Application Support/BraveSoftware/Brave-Browser");
    std::fs::create_dir_all(root.join("Default")).unwrap();
    let cookies = root.join("Default/Cookies");
    std::fs::write(&cookies, b"not read").unwrap();
    // A root user ignores modes: nothing to show then.
    mode(&root, 0o000);
    let root_user = std::fs::read_dir(&root).is_ok();
    if !root_user {
        let e = soundcloud_cookies(BrowserKind::Brave, &loc, &keys).unwrap_err();
        assert!(matches!(e, Error::PrivacyBlocked(_)), "{e:?}");
        let text = e.describe();
        assert!(text.contains("Brave's data (error 13)"), "{text}");
        assert!(text.contains("Files & Folders"), "names the pane that holds the switch: {text}");
        assert!(!text.contains("App Management"), "App Management is not the switch: {text}");
    }
    mode(&root, 0o755);
    // The folder lists but the cookie file may not be copied.
    mode(&cookies, 0o000);
    if std::fs::read(&cookies).is_err() {
        let e = soundcloud_cookies(BrowserKind::Brave, &loc, &keys).unwrap_err();
        assert!(matches!(e, Error::PrivacyBlocked(_)), "{e:?}");
    }
    mode(&cookies, 0o644);
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn the_browsers_database_is_only_copied_never_changed() {
    let h = home("readonly");
    firefox_profile(&h, "p.default", &[("oauth_token", "tok", ".soundcloud.com", 1)]);
    let db = h.join(".mozilla/firefox/p.default/cookies.sqlite");
    let before = std::fs::read(&db).unwrap();
    soundcloud_cookies(BrowserKind::Firefox, &linux(&h), &refuse).unwrap();
    assert_eq!(std::fs::read(&db).unwrap(), before);
    // Only this test's snapshot counts: the other browser tests run alongside and make their
    // own (same process, so the same name prefix) while this one looks.
    let leftovers = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("swiftcloud-cookies-{}-", std::process::id())))
        .filter(|e| std::fs::read(e.path().join("db.sqlite")).is_ok_and(|copy| copy == before))
        .count();
    assert_eq!(leftovers, 0, "snapshots are removed");
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn macos_roots_follow_swifts_support_paths() {
    let loc = Locations { home: PathBuf::from("/Users/me"), macos: true, windows_appdata: None };
    assert_eq!(BrowserKind::Chrome.roots(&loc), [PathBuf::from("/Users/me/Library/Application Support/Google/Chrome")]);
    assert_eq!(
        BrowserKind::Firefox.roots(&loc),
        [PathBuf::from("/Users/me/Library/Application Support/Firefox/Profiles")]
    );
    assert_eq!(BrowserKind::Arc.roots(&loc), [PathBuf::from("/Users/me/Library/Application Support/Arc/User Data")]);
    assert_eq!(BrowserKind::Edge.safe_storage(), Some("Microsoft Edge Safe Storage"));
    assert_eq!(BrowserKind::Firefox.safe_storage(), None);
    assert_eq!(BrowserKind::from_key("brave"), Some(BrowserKind::Brave));
}

fn windows(home: &Path) -> Locations {
    Locations { home: home.to_path_buf(), macos: false, windows_appdata: Some(home.join("AppData").join("Roaming")) }
}

#[test]
fn windows_roots_follow_the_local_and_roaming_app_data() {
    let loc = Locations {
        home: PathBuf::from(r"C:\Users\me"),
        macos: false,
        windows_appdata: Some(PathBuf::from("C:/Users/me/AppData/Roaming")),
    };
    let local = |rest: &str| PathBuf::from("C:/Users/me/AppData/Local").join(rest);
    assert_eq!(
        BrowserKind::Firefox.roots(&loc),
        [PathBuf::from("C:/Users/me/AppData/Roaming").join("Mozilla/Firefox/Profiles")]
    );
    assert_eq!(BrowserKind::Chrome.roots(&loc), [local("Google/Chrome/User Data")]);
    assert_eq!(BrowserKind::Edge.roots(&loc), [local("Microsoft/Edge/User Data")]);
    assert_eq!(BrowserKind::Brave.roots(&loc), [local("BraveSoftware/Brave-Browser/User Data")]);
    assert_eq!(BrowserKind::Vivaldi.roots(&loc), [local("Vivaldi/User Data")]);
    assert_eq!(BrowserKind::Chromium.roots(&loc), [local("Chromium/User Data")]);
    // Arc has no Windows build; and nothing here is a Linux path.
    assert!(BrowserKind::Arc.roots(&loc).is_empty());
}

/// Fake DPAPI: the "protection" is a byte flip, so the tests can tell a blob from its key.
fn fake_unprotect(blob: &[u8]) -> std::result::Result<Vec<u8>, String> {
    Ok(blob.iter().map(|b| b ^ 0xA5).collect())
}

fn fake_key() -> [u8; 32] {
    std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3))
}

fn fake_protected(key: &[u8; 32]) -> Vec<u8> {
    key.iter().map(|b| b ^ 0xA5).collect()
}

/// A Windows Chromium profile: `User Data/Local State` plus `User Data/<profile>/Network/Cookies`
/// whose values are `v10` AES-256-GCM (or, when `app_bound`, `v20`).
fn windows_chrome_profile(
    home: &Path,
    profile: &str,
    schema: i64,
    app_bound: bool,
    cookies: &[(&str, &str, &str, i64)],
) {
    let user_data = home.join("AppData/Local/Google/Chrome/User Data");
    let dir = user_data.join(profile).join("Network");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(user_data.join("Local State"), windows_local_state(&fake_protected(&fake_key()))).unwrap();
    let c = Connection::open(dir.join("Cookies")).unwrap();
    c.execute("CREATE TABLE meta (key TEXT, value TEXT)", []).unwrap();
    c.execute("INSERT INTO meta VALUES ('version', ?)", [schema.to_string()]).unwrap();
    c.execute(
        "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT, last_access_utc INTEGER)",
        [],
    )
    .unwrap();
    for (n, (host, name, value, at)) in cookies.iter().enumerate() {
        let digest = (schema >= 24).then(|| crate::hash::sha256(host.as_bytes()));
        let mut blob = encrypt_cookie_value_gcm(&fake_key(), &[n as u8 + 1; 12], value, digest.as_ref());
        if app_bound {
            blob[..3].copy_from_slice(b"v20");
        }
        c.execute("INSERT INTO cookies VALUES (?,?,'',?,'/',?)", rusqlite::params![host, name, blob, at]).unwrap();
    }
}

/// The provider a Windows build uses, with DPAPI faked: Local State is found from the database.
fn windows_keys(kind: BrowserKind, prefix: &[u8], db: &Path) -> Result<CookieKey> {
    assert!(!kind.is_firefox());
    assert_eq!(prefix, b"v10");
    let state = std::fs::read_to_string(local_state_for(db).expect("Local State above the database")).unwrap();
    windows_cookie_key(&state, &fake_unprotect).map(CookieKey::Gcm)
}

#[test]
fn windows_values_decrypt_with_the_dpapi_key_and_aes_gcm() {
    for schema in [20, 24] {
        let h = home(&format!("win{schema}"));
        windows_chrome_profile(
            &h,
            "Default",
            schema,
            false,
            &[(".soundcloud.com", "oauth_token", "2-777-secret", 5), ("example.com", "x", "y", 6)],
        );
        assert!(BrowserKind::Chrome.is_installed(&windows(&h)));
        let cookies = soundcloud_cookies(BrowserKind::Chrome, &windows(&h), &windows_keys).unwrap();
        assert_eq!(cookies.len(), 1, "schema {schema}");
        assert_eq!((cookies[0].name.as_str(), cookies[0].value.as_str()), ("oauth_token", "2-777-secret"));
        let _ = std::fs::remove_dir_all(h);
    }
}

#[test]
fn windows_profiles_are_chosen_like_the_others() {
    let h = home("winprofiles");
    windows_chrome_profile(&h, "Default", 24, false, &[(".soundcloud.com", "oauth_token", "old", 100)]);
    windows_chrome_profile(&h, "Profile 1", 24, false, &[(".soundcloud.com", "oauth_token", "new", 900)]);
    let cookies = soundcloud_cookies(BrowserKind::Chrome, &windows(&h), &windows_keys).unwrap();
    assert_eq!(cookies.iter().find(|c| c.name == "oauth_token").unwrap().value, "new");
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn app_bound_values_get_their_own_message() {
    let h = home("winv20");
    windows_chrome_profile(&h, "Default", 24, true, &[(".soundcloud.com", "oauth_token", "2-1-t", 5)]);
    let e = soundcloud_cookies(BrowserKind::Chrome, &windows(&h), &windows_keys).unwrap_err();
    assert!(e.describe().starts_with("Google Chrome keeps its newest cookies to itself"), "{}", e.describe());
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn a_wrong_key_or_a_flipped_bit_decrypts_to_nothing() {
    let blob = encrypt_cookie_value_gcm(&fake_key(), &[9; 12], "token", None);
    assert_eq!(gcm_decrypt(&fake_key(), &blob[3..]).as_deref(), Some(&b"token"[..]));
    let mut other = fake_key();
    other[0] ^= 1;
    assert!(gcm_decrypt(&other, &blob[3..]).is_none(), "wrong key");
    let mut tampered = blob.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(gcm_decrypt(&fake_key(), &tampered[3..]).is_none(), "bad tag");
    assert!(gcm_decrypt(&fake_key(), &blob[3..20]).is_none(), "too short for nonce and tag");
}

#[test]
fn local_state_parsing() {
    let state = windows_local_state(&fake_protected(&fake_key()));
    assert_eq!(windows_cookie_key(&state, &fake_unprotect).unwrap(), fake_key());
    // Not JSON, no key, a key without the DPAPI marker, DPAPI refusing, a key of the wrong size.
    let bad = |s: &str| windows_cookie_key(s, &fake_unprotect).unwrap_err().describe();
    assert!(bad("not json").contains("Local State"));
    assert!(bad("{}").contains("Local State"));
    assert!(bad(r#"{"os_crypt":{"encrypted_key":"AAAA"}}"#).contains("Local State"));
    let refused = windows_cookie_key(&state, &|_| Err("denied".into())).unwrap_err();
    assert_eq!(refused.describe(), "denied");
    let short = windows_cookie_key(&windows_local_state(b"abc"), &|b| Ok(b.to_vec())).unwrap_err();
    assert!(short.describe().contains("Local State"));
}

/// The session token comes from wherever the site keeps it now: the wrapped
/// `_soundcloud_session` (base64 of `token--expiry--hmac`, only the token part is the
/// token), the `sc_session` cookie the web app names its session by today, and the
/// `oauth_token` cookie's value as the fallback. `/me` arbitrates the candidates; this
/// only picks them.
#[test]
fn the_session_token_is_unwrapped_from_the_cookie_the_site_uses_now() {
    use base64::Engine as _;
    let wrapped =
        base64::engine::general_purpose::STANDARD.encode("2-290059-990173761-ombao--1794092554312--hmac-bytes");
    let cookie = |name: &str, value: &str| crate::browser::Cookie {
        name: name.into(),
        value: value.into(),
        domain: "api-auth.soundcloud.com".into(),
        path: "/".into(),
    };
    assert_eq!(
        crate::browser::session_tokens(&[cookie("_soundcloud_session", &wrapped), cookie("oauth_token", "eyJraWQiO")]),
        ["2-290059-990173761-ombao", "eyJraWQiO"],
        "the classic token first, the site's JWT as the fallback"
    );
    // The web session's own cookie: an unwrapped classic token stands on its own, and a
    // value that is only the web app's session (the api refuses it) is offered as-is for
    // /me to judge.
    assert_eq!(
        crate::browser::session_tokens(&[cookie("sc_session", "2-290059-990173761-ombao")]),
        ["2-290059-990173761-ombao"]
    );
    assert_eq!(crate::browser::session_tokens(&[cookie("sc_session", "web-only-session")]), ["web-only-session"]);
    // Chromium quotes some cookie values on read; the quotes are not part of the token.
    assert_eq!(crate::browser::session_tokens(&[cookie("sc_session", "\"2-290059\"")]), ["2-290059"]);
    // Without either session cookie, the oauth_token cookie stands in whatever shape it holds.
    assert_eq!(crate::browser::session_tokens(&[cookie("oauth_token", "eyJraWQiO")]), ["eyJraWQiO"]);
    assert!(crate::browser::session_tokens(&[]).is_empty());
}

/// `GET /me` accepts only the imported token; the session and the cookies land in the
/// store in Swift's layout, and the account joins the switcher.
#[test]
fn importing_a_session_signs_in_and_remembers_the_account() {
    let h = home("import");
    firefox_profile(
        &h,
        "p.default",
        &[("oauth_token", "2-1-good", ".soundcloud.com", 9), ("connectId", "cid", ".soundcloud.com", 8)],
    );
    let s = MockServer::start();
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer 2-1-good") => Reply::json(shapes::user(4242, "Me")),
        _ => Reply::status_json(401, json!({})),
    });
    let client = ApiClient::new(None).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0);
    let store = sync_store();
    let found = signed_in_sessions(&client, &[BrowserKind::Firefox], &linux(&h), &refuse).unwrap();
    let s0 = &found[0];
    crate::session::install_session(&client, &*store, &s0.token, Some(&s0.cookies), &s0.me);
    assert_eq!(s0.me.id, 4242);
    assert_eq!(crate::session::stored_token(&*store).as_deref(), Some("2-1-good"));
    let raw: serde_json::Value = serde_json::from_str(&store.value(crate::session::TOKEN_KEY).unwrap()).unwrap();
    let names: Vec<&str> = raw["cookies"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(raw["cookies"][0]["domain"].as_str().unwrap().ends_with("soundcloud.com"));
    let accounts = crate::session::accounts(&*store);
    assert_eq!((accounts.len(), accounts[0].id), (1, 4242));

    // A browser that was never signed in to SoundCloud.
    std::fs::remove_dir_all(h.join(".mozilla")).unwrap();
    firefox_profile(&h, "p.default", &[]);
    let empty = signed_in_sessions(&client, &[BrowserKind::Firefox], &linux(&h), &refuse);
    assert!(empty.unwrap_err().describe().starts_with("You don't seem to be signed in to SoundCloud in Firefox"));
    let _ = std::fs::remove_dir_all(h);
}

/// One Firefox, two profiles, two accounts (how people keep a second account): both are
/// found, the most recently used first — the account switch needs the older one too. A
/// profile whose classic token died still answers through its site JWT, and a profile
/// signed in as an account already found adds nothing.
#[test]
fn every_profile_lends_its_own_account() {
    use base64::Engine as _;
    let classic = |t: &str| base64::engine::general_purpose::STANDARD.encode(format!("{t}--1794092554312")) + "--sig";
    let h = home("accounts");
    firefox_profile(&h, "a.default-release", &[("oauth_token", "jwt-b", ".soundcloud.com", 50)]);
    firefox_profile(
        &h,
        "b.Profile 3",
        &[
            ("_soundcloud_session", &classic("2-lake-live"), "api-auth.soundcloud.com", 20),
            ("oauth_token", "jwt-lake-dead", ".soundcloud.com", 21),
        ],
    );
    firefox_profile(
        &h,
        "c.Profile 4",
        &[
            ("_soundcloud_session", &classic("2-c-dead"), "api-auth.soundcloud.com", 10),
            ("oauth_token", "jwt-c", ".soundcloud.com", 11),
        ],
    );
    firefox_profile(&h, "d.Profile 5", &[("oauth_token", "jwt-b-again", ".soundcloud.com", 5)]);
    let s = MockServer::start();
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer jwt-b" | "Bearer jwt-b-again") => Reply::json(shapes::user(990, "b")),
        Some("Bearer 2-lake-live") => Reply::json(shapes::user(29, "lake")),
        Some("Bearer jwt-c") => Reply::json(shapes::user(7, "c")),
        _ => Reply::status_json(401, json!({})),
    });
    let client = ApiClient::new(None).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0);
    let found = signed_in_sessions(&client, &[BrowserKind::Firefox], &linux(&h), &refuse).unwrap();
    assert_eq!(
        found.iter().map(|s| s.me.id).collect::<Vec<_>>(),
        [990, 29, 7],
        "newest profile first, one per account"
    );
    assert_eq!(found[1].token, "2-lake-live", "the classic token, not the dead JWT beside it");
    assert_eq!(found[2].token, "jwt-c", "the JWT when the classic token is dead");
    assert!(!client.is_signed_in(), "finding sessions installs nothing");
    let _ = std::fs::remove_dir_all(h);
}

#[test]
fn the_quiet_sign_in_mints_from_the_browsers_session() {
    // A Firefox profile in this machine's layout (env override, never a real browser's
    // data), a broker, and an authorize page that answers a session with the callback:
    // the whole one-button sign-in, quietly.
    let s = MockServer::start();
    crate::auth::tests::mock_broker(&s);
    s.on_prefix("GET", "/authorize", |r| {
        let state = r
            .path
            .split('?')
            .nth(1)
            .map(|q| {
                url::form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k == "state")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        Reply::status_json(302, json!({}))
            .with_header("Location", &format!("https://vps.example/callback?state={state}&code=the-code-123"))
    });
    let h = home("mint");
    // The profile goes where this platform's `Locations::system()` looks: `SWIFTCLOUD_BROWSER_HOME`
    // is `$HOME` on macOS and Linux, `%APPDATA%`'s parent's Roaming on Windows (browser.rs).
    let dir = if cfg!(windows) {
        h.join("AppData/Roaming/Mozilla/Firefox/Profiles/abc.default")
    } else if cfg!(target_os = "macos") {
        h.join("Library/Application Support/Firefox/Profiles/abc.default")
    } else {
        h.join(".mozilla/firefox/abc.default")
    };
    std::fs::create_dir_all(&dir).unwrap();
    let c = Connection::open(dir.join("cookies.sqlite")).unwrap();
    c.execute("CREATE TABLE moz_cookies (name TEXT, value TEXT, host TEXT, path TEXT, lastAccessed INTEGER)", [])
        .unwrap();
    c.execute("INSERT INTO moz_cookies VALUES ('oauth_token','web-token','.soundcloud.com','/',1)", []).unwrap();

    std::env::set_var("SWIFTCLOUD_BROWSER_HOME", &h);
    let o = crate::auth::OfficialSession::new(sync_store())
        .with_broker(&s.url("nativecloud/"))
        .with_api_base(&s.url("api/"))
        .with_authorize_url(&s.url("authorize"));
    let out = mint_from_system(&o);
    std::env::remove_var("SWIFTCLOUD_BROWSER_HOME");
    let cookies = out.unwrap();
    assert_eq!(cookies.iter().find(|c| c.name == "oauth_token").map(|c| c.value.as_str()), Some("web-token"));
    // The minted token names its owner; the app makes it the active account.
    o.set_active_account(o.stored_user_id());
    assert!(o.is_connected());
    assert_eq!(o.connected_username().as_deref(), Some("me"));
    let _ = std::fs::remove_dir_all(h);
}

/// The real thing, once in a while (`cargo test -- --ignored`): this machine's browsers,
/// SoundCloud's own authorize page and the real broker. A browser signed into SoundCloud
/// quietly connects the app; nothing opens, and the session lands in a scratch store.
#[test]
#[ignore]
fn the_real_quiet_sign_in_connects_this_machine() {
    let s = crate::auth::OfficialSession::new(sync_store());
    let cookies = mint_from_system(&s).expect("no browser could lend a session");
    // The minted token names its owner; the app makes it the active account (services.rs).
    s.set_active_account(s.stored_user_id());
    assert!(s.is_connected(), "the mint didn't connect");
    assert!(s.stored_username().is_some_and(|n| !n.is_empty()));
    let token = cookies.iter().find(|c| c.name == "oauth_token").map(|c| c.value.clone()).unwrap_or_default();
    let client = crate::api::ApiClient::new(Some(token.clone()));
    let me = crate::session::sign_in_with_cookies(&client, &*sync_store(), &token, Some(&cookies))
        .expect("the session didn't take");
    assert!(!me.username.is_empty());
    println!("quietly connected as {}", me.username);
}
