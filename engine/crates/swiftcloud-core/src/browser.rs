//! Sign-in by importing the SoundCloud session from a browser (CoreKit
//! `Auth/BrowserCookies.swift`, `SessionStore.importSession`): find the browser's cookie
//! database, read the `soundcloud.com` rows (and only those), decrypt Chromium's values,
//! take the `oauth_token` cookie and sign in with it.
//!
//! - **Where**: a browser's profile root holds one folder per profile; Firefox keeps
//!   `cookies.sqlite` in it, Chromium-family browsers `Cookies` or `Network/Cookies`. macOS
//!   roots are under `~/Library/Application Support` (Swift's `supportPath`s); Linux ones
//!   under `~/.config` (Chromium family) and `~/.mozilla/firefox` (also the snap and
//!   flatpak homes). Of all profiles the database with an `oauth_token` that was used last
//!   wins.
//! - **Safe**: the database is copied (with its WAL) to a temp folder and read there, so a
//!   running browser's lock doesn't matter and nothing is written to the profile. Only rows
//!   for `soundcloud.com` hosts are selected. Cookie values never reach logs, errors or
//!   `Debug`.
//! - **Decrypt**: Chromium stores values as `v10`/`v11` + AES-128-CBC (IV of 16 spaces);
//!   the key is PBKDF2-SHA1(secret, "saltysalt", n, 16). macOS: the secret is the
//!   "<Browser> Safe Storage" Keychain item (asked through `security`, which shows the
//!   standard "allow access" prompt) with 1003 rounds. Linux: `v10` uses the fixed secret
//!   "peanuts", `v11` the keyring's "<Browser> Safe Storage" (`secret-tool`), 1 round.
//!   Database schema 24 and later prefix the plaintext with SHA-256(host), which is
//!   dropped. **Windows** (Chrome, Edge, Brave, Vivaldi, Chromium) is another scheme:
//!   the key is a random AES-256 key that `Local State` (`os_crypt.encrypted_key`, base64,
//!   prefixed `DPAPI`) holds protected by the user's Windows login (`swiftcloud-dpapi`:
//!   `CryptUnprotectData`), and a `v10` value is `nonce(12) + AES-256-GCM ciphertext + tag(16)`.
//!   Chrome 127+ writes new cookies as `v20` (app-bound encryption: only the browser's own
//!   elevation service can unwrap that key), which is reported with its own message instead
//!   of a guess; a browser that is running keeps its cookie file locked on Windows, which is
//!   reported too.
//!
//! `SWIFTCLOUD_BROWSER_HOME` points the search at another home folder (tests, the fake profiles
//! `swiftcloud-cli browser-fake` writes); it is never used for anything else.

use std::fmt;
use std::path::{Path, PathBuf};

use ring::pbkdf2;
use rusqlite::{types::Value as Sql, Connection};

use crate::aes;
use crate::api::ApiClient;
use crate::auth::{CallbackError, OfficialSession};
use crate::cdp;
use crate::dto::User;
use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BrowserKind {
    Chrome,
    Brave,
    Edge,
    Arc,
    Vivaldi,
    Chromium,
    Firefox,
}

impl BrowserKind {
    /// Swift's `BrowserKind.allCases` order (Chromium, which the Mac app doesn't list, is
    /// a Linux browser).
    pub const ALL: [BrowserKind; 7] = [
        BrowserKind::Chrome,
        BrowserKind::Brave,
        BrowserKind::Edge,
        BrowserKind::Arc,
        BrowserKind::Vivaldi,
        BrowserKind::Chromium,
        BrowserKind::Firefox,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Brave => "brave",
            Self::Edge => "edge",
            Self::Arc => "arc",
            Self::Vivaldi => "vivaldi",
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Brave => "Brave",
            Self::Edge => "Microsoft Edge",
            Self::Arc => "Arc",
            Self::Vivaldi => "Vivaldi",
            Self::Chromium => "Chromium",
            Self::Firefox => "Firefox",
        }
    }

    pub fn is_firefox(self) -> bool {
        self == Self::Firefox
    }

    /// The Keychain item / keyring entry holding the cookie encryption secret.
    fn safe_storage(self) -> Option<&'static str> {
        match self {
            Self::Chrome => Some("Chrome Safe Storage"),
            Self::Brave => Some("Brave Safe Storage"),
            Self::Edge => Some("Microsoft Edge Safe Storage"),
            Self::Arc => Some("Arc Safe Storage"),
            Self::Vivaldi => Some("Vivaldi Safe Storage"),
            Self::Chromium => Some("Chromium Safe Storage"),
            Self::Firefox => None,
        }
    }

    /// The `application` attribute the Linux keyring files the secret under.
    fn keyring_application(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Brave => "brave",
            Self::Edge => "microsoft-edge",
            Self::Vivaldi => "vivaldi",
            Self::Arc | Self::Chromium | Self::Firefox => "chromium",
        }
    }

    /// Profile roots to look in, most usual first.
    pub(crate) fn roots(self, loc: &Locations) -> Vec<PathBuf> {
        let h = &loc.home;
        if let Some(appdata) = &loc.windows_appdata {
            // `%APPDATA%` is `...\AppData\Roaming`; Chromium-family browsers keep their
            // "User Data" in its sibling `Local`.
            let local = appdata.parent().map_or_else(|| appdata.join("Local"), |p| p.join("Local"));
            return match self {
                Self::Firefox => vec![appdata.join("Mozilla/Firefox/Profiles")],
                Self::Chrome => vec![local.join("Google/Chrome/User Data")],
                Self::Brave => vec![local.join("BraveSoftware/Brave-Browser/User Data")],
                Self::Edge => vec![local.join("Microsoft/Edge/User Data")],
                Self::Vivaldi => vec![local.join("Vivaldi/User Data")],
                Self::Chromium => vec![local.join("Chromium/User Data")],
                Self::Arc => vec![],
            };
        }
        if loc.macos {
            let s = h.join("Library/Application Support");
            return vec![match self {
                Self::Chrome => s.join("Google/Chrome"),
                Self::Brave => s.join("BraveSoftware/Brave-Browser"),
                Self::Edge => s.join("Microsoft Edge"),
                Self::Arc => s.join("Arc/User Data"),
                Self::Vivaldi => s.join("Vivaldi"),
                Self::Chromium => s.join("Chromium"),
                Self::Firefox => s.join("Firefox/Profiles"),
            }];
        }
        let c = h.join(".config");
        match self {
            Self::Chrome => vec![c.join("google-chrome"), h.join(".var/app/com.google.Chrome/config/google-chrome")],
            Self::Brave => vec![c.join("BraveSoftware/Brave-Browser")],
            Self::Edge => vec![c.join("microsoft-edge")],
            Self::Arc => vec![],
            Self::Vivaldi => vec![c.join("vivaldi")],
            Self::Chromium => vec![
                c.join("chromium"),
                h.join("snap/chromium/common/chromium"),
                h.join(".var/app/org.chromium.Chromium/config/chromium"),
            ],
            Self::Firefox => vec![
                h.join(".mozilla/firefox"),
                h.join("snap/firefox/common/.mozilla/firefox"),
                h.join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
                c.join("mozilla/firefox"),
            ],
        }
    }

    /// Installed = a profile folder exists.
    pub fn is_installed(self, loc: &Locations) -> bool {
        self.roots(loc).iter().any(|r| r.is_dir())
    }
}

/// The browsers with a profile folder here (the sign-in sheet's rows).
pub fn installed(loc: &Locations) -> Vec<BrowserKind> {
    BrowserKind::ALL.into_iter().filter(|k| k.is_installed(loc)).collect()
}

/// Where browsers keep their data on this machine.
#[derive(Clone, Debug)]
pub struct Locations {
    pub home: PathBuf,
    /// macOS layout (`~/Library/Application Support`) rather than Linux's.
    pub macos: bool,
    /// Windows: `%APPDATA%` (Firefox's profiles live under it).
    pub windows_appdata: Option<PathBuf>,
}

impl Locations {
    /// This machine's: `$HOME` (`SWIFTCLOUD_BROWSER_HOME` overrides it for tests and fake profiles).
    pub fn system() -> Self {
        let home = std::env::var_os("SWIFTCLOUD_BROWSER_HOME")
            .filter(|p| !p.is_empty())
            .or_else(|| std::env::var_os("HOME"))
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let windows_appdata = std::env::var_os("SWIFTCLOUD_BROWSER_HOME")
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(p).join("AppData/Roaming"))
            .or_else(|| std::env::var_os("APPDATA").filter(|p| !p.is_empty()).map(PathBuf::from))
            .filter(|_| cfg!(windows));
        Self { home, macos: cfg!(target_os = "macos"), windows_appdata }
    }
}

/// One cookie (`Cookie`, Swift's Codable shape inside `Token.cookies`).
#[derive(Clone, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
}

impl Cookie {
    pub fn is_soundcloud(&self) -> bool {
        let d = self.domain.strip_prefix('.').unwrap_or(&self.domain);
        d == "soundcloud.com" || d.ends_with(".soundcloud.com")
    }

    /// Swift's JSON for a `Cookie`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"name": self.name, "value": self.value, "domain": self.domain, "path": self.path})
    }
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The value is a credential.
        f.debug_struct("Cookie").field("name", &self.name).field("domain", &self.domain).finish_non_exhaustive()
    }
}

/// A Chromium cookie encryption key. Never printed: no `Debug`.
#[derive(Clone, Copy)]
pub enum CookieKey {
    /// macOS and Linux: AES-128-CBC.
    Cbc([u8; 16]),
    /// Windows: AES-256-GCM.
    Gcm([u8; 32]),
}

/// The key for a Chromium cookie value with this `v10`/`v11` prefix, in this cookie database
/// (Windows finds the profile root's `Local State` from the database's path).
pub type KeyProvider<'a> = &'a dyn Fn(BrowserKind, &[u8], &Path) -> Result<CookieKey>;

fn derive_key(secret: &[u8], rounds: u32) -> [u8; 16] {
    let mut key = [0u8; 16];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA1,
        std::num::NonZeroU32::new(rounds.max(1)).expect("non-zero"),
        b"saltysalt",
        secret,
        &mut key,
    );
    key
}

/// The key the browser itself would use on this machine (see the module docs). macOS
/// shows its Keychain prompt here.
pub fn system_key(kind: BrowserKind, loc: &Locations, prefix: &[u8], db: &Path) -> Result<CookieKey> {
    let name = kind.display_name();
    if loc.windows_appdata.is_some() {
        return windows_system_key(kind, db);
    }
    let service = kind.safe_storage().ok_or_else(|| Error::Message("no keychain item".into()))?;
    if loc.macos {
        // Each read asks the Keychain, and an item allowed just once prompts again every
        // time: the derived key is kept for the rest of the run (in memory only), so the
        // comment-like pass and the sign-in sheet's reads ask once per browser.
        static KEYS: std::sync::Mutex<Vec<(&'static str, [u8; 16])>> = std::sync::Mutex::new(Vec::new());
        if let Some((_, key)) = KEYS.lock().unwrap().iter().find(|(s, _)| *s == service) {
            return Ok(CookieKey::Cbc(*key));
        }
        let out = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-w", "-s", service])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| Error::Message(format!("Couldn't read {name}'s cookie key from the Keychain ({e}).")))?;
        return match (out.status.success(), out.status.code()) {
            (true, _) => {
                let secret = String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string();
                let key = derive_key(secret.as_bytes(), 1003);
                KEYS.lock().unwrap().push((service, key));
                Ok(CookieKey::Cbc(key))
            }
            // 128: the user cancelled or the item's access list refused (security(1) exit codes).
            (false, Some(128 | 51 | 36)) => {
                Err(Error::Message(format!("Keychain access was denied, so {name}'s cookies can't be read.")))
            }
            (false, code) => Err(Error::Message(format!(
                "Couldn't read {name}'s cookie key from the Keychain ({}).",
                code.map_or("no status".to_string(), |c| c.to_string())
            ))),
        };
    }
    match prefix {
        b"v10" => Ok(CookieKey::Cbc(derive_key(b"peanuts", 1))),
        _ => {
            let out = std::process::Command::new("secret-tool")
                .args(["lookup", "application", kind.keyring_application()])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            match out {
                Ok(o) if o.status.success() && !o.stdout.is_empty() => Ok(CookieKey::Cbc(derive_key(&o.stdout, 1))),
                _ => Err(Error::Message(format!(
                    "Couldn't read {name}'s cookie key from the system keyring (is it unlocked?)."
                ))),
            }
        }
    }
}

/// The browser's `Local State` for a cookie database: the nearest ancestor folder with one
/// (the "User Data" folder, two levels above `Default/Network/Cookies`).
fn local_state_for(db: &Path) -> Option<PathBuf> {
    db.ancestors().skip(1).map(|d| d.join("Local State")).find(|p| p.is_file())
}

/// DPAPI's `CryptUnprotectData` (or a stand-in): the opened blob, or why not.
pub type Unprotect<'a> = &'a dyn Fn(&[u8]) -> std::result::Result<Vec<u8>, String>;

/// The AES-256 key of a Windows Chromium profile from `Local State`'s JSON: `os_crypt.encrypted_key`
/// is base64 of `"DPAPI"` + a DPAPI blob; `unprotect` opens the blob (Windows: `swiftcloud-dpapi`).
pub fn windows_cookie_key(local_state: &str, unprotect: Unprotect) -> Result<[u8; 32]> {
    use base64::Engine as _;
    let unreadable =
        || Error::Message("The browser's cookie key couldn't be read (its Local State is unusual).".into());
    let json: serde_json::Value = serde_json::from_str(local_state).map_err(|_| unreadable())?;
    let encoded = json["os_crypt"]["encrypted_key"].as_str().ok_or_else(unreadable)?;
    let wrapped = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).map_err(|_| unreadable())?;
    let blob = wrapped.strip_prefix(b"DPAPI").ok_or_else(unreadable)?;
    let key = unprotect(blob).map_err(Error::Message)?;
    <[u8; 32]>::try_from(key.as_slice()).map_err(|_| unreadable())
}

/// The key the browser itself would use on this Windows account: DPAPI, as the signed-in user.
fn windows_system_key(kind: BrowserKind, db: &Path) -> Result<CookieKey> {
    let name = kind.display_name();
    let state = local_state_for(db).and_then(|p| std::fs::read_to_string(p).ok()).ok_or_else(|| {
        Error::Message(format!("Couldn't find {name}'s Local State file, which holds its cookie key."))
    })?;
    windows_cookie_key(&state, &swiftcloud_dpapi::unprotect).map(CookieKey::Gcm)
}

/// AES-256-GCM of a Windows cookie value: `nonce(12) + ciphertext + tag(16)` (after the `v10`).
fn gcm_decrypt(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    if data.len() < 12 + 16 {
        return None;
    }
    let (nonce, sealed) = data.split_at(12);
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let mut buf = sealed.to_vec();
    let plain = key.open_in_place(Nonce::try_assume_unique_for_key(nonce).ok()?, Aad::empty(), &mut buf).ok()?;
    Some(plain.to_vec())
}

/// Reads the SoundCloud cookies of `kind` (CoreKit `BrowserCookieReader.soundcloudCookies`):
/// the most recently used profile that holds a session.
pub fn soundcloud_cookies(kind: BrowserKind, loc: &Locations, keys: KeyProvider) -> Result<Vec<Cookie>> {
    profile_cookies(kind, loc, keys).map(|profiles| profiles.into_iter().next().unwrap_or_default())
}

/// Every profile of `kind` whose SoundCloud cookies hold a session candidate, the most
/// recently used first (never empty: no session anywhere is the error). A browser keeps
/// one SoundCloud account per profile, and people keep a profile per account — the
/// account switch and an added account look past the newest one.
pub fn profile_cookies(kind: BrowserKind, loc: &Locations, keys: KeyProvider) -> Result<Vec<Vec<Cookie>>> {
    let name = kind.display_name();
    let roots: Vec<PathBuf> = kind.roots(loc).into_iter().filter(|r| r.is_dir()).collect();
    if roots.is_empty() {
        return Err(Error::Message(format!("{name} doesn't seem to be installed.")));
    }
    let mut databases = Vec::new();
    for root in &roots {
        databases.extend(cookie_databases(kind, root, loc)?);
    }
    if databases.is_empty() {
        return Err(Error::Message(format!("No {name} profile with cookies was found.")));
    }
    let mut found: Vec<(i64, Vec<Cookie>)> = Vec::new();
    for db in databases {
        let read = if kind.is_firefox() {
            read_firefox(&db, loc.macos, kind)
        } else {
            read_chromium(&db, kind, keys, loc.macos)
        };
        // A profile that can't be read (locked beyond the copy, corrupt) is not the
        // end of the search; a key refusal is, because it would repeat for every profile.
        let (cookies, last_access) = match read {
            Ok(r) => r,
            Err(e @ (Error::Message(_) | Error::PrivacyBlocked(_))) => return Err(e),
            Err(_) => continue,
        };
        if !session_tokens(&cookies).is_empty() {
            found.push((last_access, cookies));
        }
    }
    if found.is_empty() {
        return Err(Error::Message(format!(
            "You don't seem to be signed in to SoundCloud in {name}. Sign in there, then try again."
        )));
    }
    // A profile whose jar holds an api token outranks one that only names a session
    // (SoundCloud's web session cookie doesn't open the api): the newest profile still
    // wins among the same kind.
    found.sort_by_key(|(at, cookies)| {
        let api_token = cookies.iter().any(|c| c.name == "oauth_token" || the_classic_token(&c.value).is_some());
        (std::cmp::Reverse(api_token), std::cmp::Reverse(*at))
    });
    Ok(found.into_iter().map(|(_, cookies)| cookies).collect())
}

/// macOS refused to open another app's data (`EPERM`, or `EACCES`): a privacy protection, or
/// plain file permissions. Either way the way out is the same, and no dialog precedes it.
///
/// On macOS 27 the browser's `Application Support` folder is "data from other apps"
/// (`kTCCServiceSystemPolicyAppDataDetailed`, one switch per owning app). sandboxd first
/// checks Full Disk Access, then asks tccd, which never prompts a third-party app for this
/// service ("does not allow prompting for unentitled binaries"; the prompt is for
/// Apple-entitled apps). It records a denial instead, so the app shows up under Privacy &
/// Security › Files & Folders with a switch for that browser, and with `NSAppDataAccessNotify`
/// in the Info.plist macOS posts its own "Data Access Blocked" notice (Manage opens that pane)
/// the first time. Full Disk Access works too (it is checked first) but is broader. The error
/// number tells a different cause apart (1 privacy, 13 file mode).
fn privacy_blocked(kind: BrowserKind, e: &std::io::Error) -> Error {
    let code = e.raw_os_error().map_or(String::new(), |c| format!(" (error {c})"));
    Error::PrivacyBlocked(format!(
        "macOS blocked SwiftCloud from reading {name}'s data{code}; it doesn't ask for this. In System \
         Settings › Privacy & Security › Files & Folders, turn on {name} under SwiftCloud, then try \
         again. Or paste your session token instead.",
        name = kind.display_name()
    ))
}

fn cookie_databases(kind: BrowserKind, root: &Path, loc: &Locations) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if loc.macos && e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(privacy_blocked(kind, &e));
        }
        Err(e) => {
            return Err(Error::Message(format!("Couldn't read {}'s profiles ({}).", kind.display_name(), e.kind())))
        }
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let mut out = Vec::new();
    for dir in dirs {
        let candidates = if kind.is_firefox() {
            vec![dir.join("cookies.sqlite")]
        } else {
            vec![dir.join("Cookies"), dir.join("Network/Cookies")]
        };
        out.extend(candidates.into_iter().filter(|c| c.is_file()));
    }
    Ok(out)
}

/// A private copy of the database (and its WAL), removed when dropped.
struct Snapshot {
    dir: PathBuf,
    db: PathBuf,
}

impl Snapshot {
    fn of(db: &Path, macos: bool, kind: BrowserKind) -> Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("swiftcloud-cookies-{}-{n}", std::process::id()));
        let io = |e: std::io::Error| Error::Transport(e.kind().to_string());
        std::fs::create_dir_all(&dir).map_err(io)?;
        let copy = dir.join("db.sqlite");
        let snap = Self { dir, db: copy };
        std::fs::copy(db, &snap.db).map_err(|e| {
            // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION: Windows browsers keep the cookie
            // file open exclusively while they run.
            if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
                Error::Message("The browser is running and keeps its cookies locked. Close it, then try again.".into())
            } else if macos && e.kind() == std::io::ErrorKind::PermissionDenied {
                privacy_blocked(kind, &e)
            } else {
                io(e)
            }
        })?;
        for suffix in ["-wal", "-shm"] {
            let mut side = db.as_os_str().to_owned();
            side.push(suffix);
            let side = PathBuf::from(side);
            if side.is_file() {
                let mut dest = snap.db.as_os_str().to_owned();
                dest.push(suffix);
                let _ = std::fs::copy(side, dest);
            }
        }
        Ok(snap)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sql_err(e: rusqlite::Error) -> Error {
    // SQLite's message names columns and files, never row values.
    Error::Transport(e.to_string())
}

fn text(v: &Sql) -> Option<String> {
    match v {
        Sql::Text(s) => Some(s.clone()),
        Sql::Blob(b) => String::from_utf8(b.clone()).ok(),
        _ => None,
    }
}

fn int(v: &Sql) -> i64 {
    match v {
        Sql::Integer(i) => *i,
        Sql::Real(r) => *r as i64,
        Sql::Text(s) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn read_firefox(db: &Path, macos: bool, kind: BrowserKind) -> Result<(Vec<Cookie>, i64)> {
    let snap = Snapshot::of(db, macos, kind)?;
    let conn = Connection::open(&snap.db).map_err(sql_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT name, value, host, path, lastAccessed FROM moz_cookies \
             WHERE host = 'soundcloud.com' OR host LIKE '%.soundcloud.com'",
        )
        .map_err(sql_err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, Sql>(0)?,
                r.get::<_, Sql>(1)?,
                r.get::<_, Sql>(2)?,
                r.get::<_, Sql>(3)?,
                r.get::<_, Sql>(4)?,
            ))
        })
        .map_err(sql_err)?;
    let mut latest = 0;
    let mut cookies = Vec::new();
    for row in rows {
        let (name, value, host, path, accessed) = row.map_err(sql_err)?;
        let (Some(name), Some(value)) = (text(&name), text(&value)) else { continue };
        if value.is_empty() {
            continue;
        }
        latest = latest.max(int(&accessed));
        cookies.push(Cookie {
            name,
            value,
            domain: text(&host).unwrap_or_default(),
            path: text(&path).unwrap_or("/".into()),
        });
    }
    cookies.retain(Cookie::is_soundcloud);
    Ok((cookies, latest))
}

fn read_chromium(db: &Path, kind: BrowserKind, keys: KeyProvider, macos: bool) -> Result<(Vec<Cookie>, i64)> {
    let snap = Snapshot::of(db, macos, kind)?;
    let conn = Connection::open(&snap.db).map_err(sql_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, value, encrypted_value, path, last_access_utc FROM cookies \
             WHERE host_key = 'soundcloud.com' OR host_key LIKE '%.soundcloud.com'",
        )
        .map_err(sql_err)?;
    type Row = (Sql, Sql, Sql, Sql, Sql, Sql);
    let rows: Vec<Row> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .map_err(sql_err)?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql_err)?;
    if rows.is_empty() {
        return Ok((Vec::new(), 0));
    }
    // Schema 24 and later prefix the plaintext with SHA-256(host_key).
    let version: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| r.get::<_, Sql>(0))
        .map(|v| int(&v))
        .unwrap_or(0);
    let mut key: Option<CookieKey> = None;
    let mut app_bound = false;
    let (mut latest, mut cookies) = (0, Vec::new());
    for (host, name, value, encrypted, path, accessed) in rows {
        let (Some(host), Some(name)) = (text(&host), text(&name)) else { continue };
        let mut value = text(&value).unwrap_or_default();
        if value.is_empty() {
            if let Sql::Blob(blob) = &encrypted {
                // Chrome 127+ on Windows: app-bound encryption, not readable from here.
                app_bound |= blob.starts_with(b"v20");
                if blob.len() > 3 && (&blob[..3] == b"v10" || &blob[..3] == b"v11") {
                    // One key lookup per database (macOS asks once).
                    let k = match key {
                        Some(k) => k,
                        None => *key.insert(keys(kind, &blob[..3], db)?),
                    };
                    let decrypted = match k {
                        CookieKey::Cbc(k) => aes::cbc_decrypt(&k, &[0x20u8; 16], &blob[3..]),
                        CookieKey::Gcm(k) => gcm_decrypt(&k, &blob[3..]),
                    };
                    if let Some(mut plain) = decrypted {
                        if version >= 24 && plain.len() >= 32 {
                            plain.drain(..32);
                        }
                        value = String::from_utf8(plain).unwrap_or_default();
                    }
                }
            }
        }
        if value.is_empty() {
            continue;
        }
        latest = latest.max(int(&accessed));
        cookies.push(Cookie { name, value, domain: host, path: text(&path).unwrap_or("/".into()) });
    }
    cookies.retain(Cookie::is_soundcloud);
    let carried = |name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
    if app_bound && !carried("oauth_token") && !carried("sc_session") {
        return Err(Error::Message(format!(
            "{} keeps its newest cookies to itself, so they can only be read through {} itself (it closes for a \
             moment). Use Continue with it in the sign-in sheet, Continue with SoundCloud above, or paste the token below.",
            kind.display_name(),
            kind.display_name()
        )));
    }
    Ok((cookies, latest))
}

/// The classic `2-…` token inside a web-session cookie's base64–expiry–signature
/// envelope. `None` when the value isn't one (a JWT, say) and should stand as itself.
pub fn the_classic_token(value: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = value.split("--").next()?;
    base64::engine::general_purpose::STANDARD
        .decode(payload.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|wrapped| wrapped.split("--").next().map(str::to_string))
        .filter(|t| t.starts_with("2-"))
}

/// The api-v2 token candidates of a profile's cookies, best first: `sc_session` (the web
/// session's current cookie) and `_soundcloud_session` (its older name, still set on
/// api-auth.soundcloud.com) carry the classic long-lived `2-…` token inside their
/// base64–expiry–hmac envelope, and the `oauth_token` cookie is a site JWT — a session
/// too, just a shorter-lived one. Each is only a candidate: `/me` decides whether it is
/// signed in (an anonymous token looks like a session too, and any one of them can be
/// dead while another still works).
pub fn session_tokens(cookies: &[Cookie]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut offer = |value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            let token = the_classic_token(&v).unwrap_or(v);
            if !out.contains(&token) {
                out.push(token);
            }
        }
    };
    for name in ["sc_session", "_soundcloud_session"] {
        offer(cookies.iter().find(|c| c.name == name).map(|c| c.value.trim_matches('"').to_string()));
    }
    offer(cookies.iter().find(|c| c.name == "oauth_token").map(|c| c.value.clone()));
    out
}

/// A signed-in SoundCloud session found in one browser profile: whose it is (`/me`
/// answered as `me` for `token`) and the profile's cookies, kept with the session like
/// Swift does.
#[derive(Clone)]
pub struct BrowserSession {
    pub kind: BrowserKind,
    pub token: String,
    pub cookies: Vec<Cookie>,
    pub me: User,
}

impl fmt::Debug for BrowserSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserSession").field("kind", &self.kind).field("account", &self.me.id).finish_non_exhaustive()
    }
}

/// Who a profile's cookies are signed in as: each token candidate asks `GET /me` on a
/// handler-free probe — never the live client, whose 401 handler would take a dead
/// candidate for the app's own session expiring (and swap tokens under a running sync).
pub fn identify(client: &ApiClient, kind: BrowserKind, cookies: Vec<Cookie>) -> Result<BrowserSession> {
    let mut why = None;
    for token in session_tokens(&cookies) {
        let me = client
            .probe_client(&token)
            .get("me", &[])
            .and_then(|j| User::from_json(&j).ok_or_else(|| Error::Decoding("me".into())));
        match me {
            Ok(me) => return Ok(BrowserSession { kind, token, cookies, me }),
            Err(e) => why = Some(e),
        }
    }
    Err(match why {
        Some(Error::Http { status: 401, .. }) | None => Error::Message(format!(
            "{} has SoundCloud cookies, but none of them is a signed-in session — it signed out, or the session \
             expired. Sign in to soundcloud.com in {}, then try again.",
            kind.display_name(),
            kind.display_name()
        )),
        Some(other) => other,
    })
}

/// Every signed-in SoundCloud session in `kinds`' profiles, one per account: in `kinds`'
/// order, each browser's most recently used profile first, the first one of an account
/// wins. Plain reads only — nothing opens, nothing is minted, nothing installed; the
/// caller picks the account it needs. Err: no session at all, and the first reason why.
pub fn signed_in_sessions(
    client: &ApiClient,
    kinds: &[BrowserKind],
    loc: &Locations,
    keys: KeyProvider,
) -> Result<Vec<BrowserSession>> {
    let mut out: Vec<BrowserSession> = Vec::new();
    let mut why: Option<Error> = None;
    for &kind in kinds {
        let profiles = match profile_cookies(kind, loc, keys) {
            Ok(p) => p,
            Err(e) => {
                why.get_or_insert(e);
                continue;
            }
        };
        for cookies in profiles {
            match identify(client, kind, cookies) {
                Ok(s) if out.iter().any(|o| o.me.id == s.me.id) => {}
                Ok(s) => out.push(s),
                Err(e) => {
                    why.get_or_insert(e);
                }
            }
        }
    }
    if out.is_empty() {
        return Err(why.unwrap_or_else(|| Error::Message("No SoundCloud session found in your browsers.".into())));
    }
    Ok(out)
}

/// [`signed_in_sessions`] over this machine's browsers, Firefox first (its read is the
/// plainest); `only`: just that one.
pub fn signed_in_sessions_on_system(client: &ApiClient, only: Option<BrowserKind>) -> Result<Vec<BrowserSession>> {
    let loc = Locations::system();
    let keys = |k: BrowserKind, prefix: &[u8], db: &Path| system_key(k, &loc, prefix, db);
    let kinds = match only {
        Some(kind) => vec![kind],
        None => {
            let mut kinds = installed(&loc);
            kinds.sort_by_key(|k| !k.is_firefox());
            kinds
        }
    };
    signed_in_sessions(client, &kinds, &loc, &keys)
}

/// A browser's way past SoundCloud's gatekeeper (DataDome) for the requests it refuses
/// from an app (GraphQL mutations: liking a comment): the browser's `datadome` cookie,
/// and the User-Agent of that browser, which the cookie is bound to. Read from the
/// browsers plainly, like the session; never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct GatePass {
    pub cookie: String,
    pub user_agent: String,
}

impl fmt::Debug for GatePass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatePass").field("user_agent", &self.user_agent).finish_non_exhaustive()
    }
}

/// How long a read pass is reused before the browsers are read again (the cookie
/// rotates as the user browses; a refused one is dropped at once, see [`forget_gate_pass`]).
const GATE_PASS_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

static GATE_PASS: std::sync::Mutex<Option<(std::time::Instant, GatePass)>> = std::sync::Mutex::new(None);

/// This machine's browser pass: Firefox first (a plain read, and its User-Agent is
/// exactly derivable from the profile), then the Chromium family. None: no browser has
/// visited SoundCloud (or its version can't be told).
pub fn gate_pass() -> Option<GatePass> {
    if let Some((at, pass)) = GATE_PASS.lock().unwrap().as_ref() {
        if at.elapsed() < GATE_PASS_TTL {
            return Some(pass.clone());
        }
    }
    let loc = Locations::system();
    let keys = |k: BrowserKind, prefix: &[u8], db: &Path| system_key(k, &loc, prefix, db);
    let mut kinds = installed(&loc);
    kinds.sort_by_key(|k| !k.is_firefox());
    let pass = kinds.into_iter().find_map(|kind| gate_pass_of(kind, &loc, &keys))?;
    *GATE_PASS.lock().unwrap() = Some((std::time::Instant::now(), pass.clone()));
    Some(pass)
}

/// The gatekeeper refused the pass (the browser has a newer cookie, or it was flagged):
/// the next [`gate_pass`] reads the browsers again.
pub fn forget_gate_pass() {
    *GATE_PASS.lock().unwrap() = None;
}

/// `kind`'s pass: the `datadome` cookie of its most recently used profile, with the
/// User-Agent of the installed version.
pub fn gate_pass_of(kind: BrowserKind, loc: &Locations, keys: KeyProvider) -> Option<GatePass> {
    let mut best: Option<(i64, String, PathBuf)> = None;
    for root in kind.roots(loc).into_iter().filter(|r| r.is_dir()) {
        for db in cookie_databases(kind, &root, loc).unwrap_or_default() {
            let read = if kind.is_firefox() {
                read_firefox(&db, loc.macos, kind)
            } else {
                read_chromium(&db, kind, keys, loc.macos)
            };
            let Ok((cookies, at)) = read else { continue };
            let Some(cookie) = cookies.into_iter().find(|c| c.name == "datadome") else { continue };
            if best.as_ref().is_none_or(|(best_at, ..)| at > *best_at) {
                best = Some((at, cookie.value, db));
            }
        }
    }
    let (_, cookie, db) = best?;
    let major = browser_major_version(kind, &db)?;
    Some(GatePass { cookie, user_agent: user_agent(kind, major, loc) })
}

/// The installed version's major number, from the profile it is read from: Firefox
/// writes `LastVersion=160.0_…` into each profile's `compatibility.ini`, the Chromium
/// family `Last Version` (`131.0.6778.85`) into the user-data folder above the profiles.
fn browser_major_version(kind: BrowserKind, db: &Path) -> Option<u32> {
    let leading = |s: &str| s.trim().split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
    if kind.is_firefox() {
        let ini = std::fs::read_to_string(db.parent()?.join("compatibility.ini")).ok()?;
        ini.lines().find_map(|l| l.strip_prefix("LastVersion=")).and_then(leading)
    } else {
        db.ancestors()
            .skip(1)
            .take(3)
            .find_map(|dir| std::fs::read_to_string(dir.join("Last Version")).ok())
            .as_deref()
            .and_then(leading)
    }
}

/// What `kind` at version `major` sends as its User-Agent on this platform (the frozen
/// strings browsers send now: the OS part no longer changes with the OS version).
fn user_agent(kind: BrowserKind, major: u32, loc: &Locations) -> String {
    let windows = loc.windows_appdata.is_some();
    if kind.is_firefox() {
        let os = if loc.macos {
            "Macintosh; Intel Mac OS X 10.15"
        } else if windows {
            "Windows NT 10.0; Win64; x64"
        } else {
            "X11; Linux x86_64"
        };
        return format!("Mozilla/5.0 ({os}; rv:{major}.0) Gecko/20100101 Firefox/{major}.0");
    }
    let os = if loc.macos {
        "Macintosh; Intel Mac OS X 10_15_7"
    } else if windows {
        "Windows NT 10.0; Win64; x64"
    } else {
        "X11; Linux x86_64"
    };
    let edge = if kind == BrowserKind::Edge { format!(" Edg/{major}.0.0.0") } else { String::new() };
    format!("Mozilla/5.0 ({os}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36{edge}")
}

/// A browser's site session for one account: its short-lived `oauth_token` JWT (the
/// cookie the site itself sends as `Authorization: OAuth …`), with the browser's
/// User-Agent. Some api-v2 writes — putting a play into the account's history — are
/// answered 204 for the app's own long-lived token and then silently dropped: only the
/// site JWT's plays are recorded.
#[derive(Clone, PartialEq, Eq)]
pub struct SiteSession {
    pub jwt: String,
    pub user_agent: String,
}

impl fmt::Debug for SiteSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiteSession").field("user_agent", &self.user_agent).finish_non_exhaustive()
    }
}

/// How long a found site session is reused (the JWT lives about a day; the browsers are
/// read again after this, or when a push is refused).
const SITE_SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

static SITE_SESSION: std::sync::Mutex<Option<(std::time::Instant, i64, SiteSession)>> = std::sync::Mutex::new(None);

/// The browser session signed in as `account`, for the writes that need the site's own
/// JWT (putting a play into the account's history). Each profile's `oauth_token` JWT is
/// asked who it is (`GET /me`, a plain probe); the matching one answers. None: no
/// browser here is signed in as that account (or its version can't be told).
pub fn site_session_of(client: &ApiClient, account: i64) -> Option<SiteSession> {
    if let Some((at, for_, session)) = SITE_SESSION.lock().unwrap().as_ref() {
        if *for_ == account && at.elapsed() < SITE_SESSION_TTL {
            return Some(session.clone());
        }
    }
    let loc = Locations::system();
    let keys = |k: BrowserKind, prefix: &[u8], db: &Path| system_key(k, &loc, prefix, db);
    let mut kinds = installed(&loc);
    kinds.sort_by_key(|k| !k.is_firefox());
    let mut found: Option<SiteSession> = None;
    for kind in kinds {
        for root in kind.roots(&loc).into_iter().filter(|r| r.is_dir()) {
            for db in cookie_databases(kind, &root, &loc).unwrap_or_default() {
                let read = if kind.is_firefox() {
                    read_firefox(&db, loc.macos, kind)
                } else {
                    read_chromium(&db, kind, &keys, loc.macos)
                };
                let Ok((cookies, _)) = read else { continue };
                let Some(jwt) = cookies.iter().find(|c| c.name == "oauth_token" && c.value.starts_with("eyJ")) else {
                    continue;
                };
                let mine = client
                    .probe_client(&jwt.value)
                    .get("me", &[])
                    .ok()
                    .and_then(|j| User::from_json(&j))
                    .is_some_and(|me| me.id == account);
                if mine {
                    if let Some(major) = browser_major_version(kind, &db) {
                        found = Some(SiteSession { jwt: jwt.value.clone(), user_agent: user_agent(kind, major, &loc) });
                        break;
                    }
                }
            }
        }
    }
    if let Some(session) = &found {
        *SITE_SESSION.lock().unwrap() = Some((std::time::Instant::now(), account, session.clone()));
    }
    found
}

/// The cookies as a `Cookie` header for the headless sign-in.
pub fn cookie_header(cookies: &[Cookie]) -> String {
    cookies.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; ")
}

/// The one quiet sign-in: every browser on this machine is asked for its SoundCloud
/// session, and the first session found mints the official connection with it
/// ([`OfficialSession::mint`]). Plain database reads go first — Firefox's is the simplest,
/// then the Chromium stores — and the stores that lock their newest cookies away are read
/// by their own binary ([`cdp::cookies`]). The winning session's cookies come back, so the
/// caller can put the same session in the app as well. [`CallbackError::NeedsBrowser`]
/// means nothing could do it quietly and the visible sign-in should open; any other error
/// is the broker's or the network's and is worth showing as it is.
pub fn mint_from_system(o: &OfficialSession) -> std::result::Result<Vec<Cookie>, CallbackError> {
    let loc = Locations::system();
    let keys = |k: BrowserKind, prefix: &[u8], db: &Path| system_key(k, &loc, prefix, db);
    let mut worst: Option<CallbackError> = None;
    let mut kinds = installed(&loc);
    kinds.sort_by_key(|k| !k.is_firefox());
    for kind in kinds {
        let cookies = match soundcloud_cookies(kind, &loc, &keys) {
            Ok(c) => c,
            Err(e) => {
                crate::diag!("sign-in: {}'s plain read: {}", kind.display_name(), e.describe());
                continue;
            }
        };
        // The cookie's presence alone isn't a session (logged out, it holds an anonymous
        // value); the mint below decides — a password page means nobody is signed in.
        let carried = |name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
        if !carried("oauth_token") && !carried("sc_session") {
            crate::diag!("sign-in: {} has no SoundCloud session in its plain read", kind.display_name());
            continue;
        }
        crate::diag!("sign-in: trying {}'s session headlessly", kind.display_name());
        match o.mint(&cookie_header(&cookies)) {
            Ok(()) => return Ok(cookies),
            Err(CallbackError::NeedsBrowser) => {}
            Err(e) => {
                worst.get_or_insert(e);
            }
        }
    }
    // A session the plain read couldn't take (the browser locks its newest cookies away):
    // its own binary reads them for us. A failed exchange already said the broker is the
    // problem — more cookies won't help.
    if !matches!(worst, Some(CallbackError::Exchange(_))) {
        let kinds: Vec<BrowserKind> =
            BrowserKind::ALL.iter().copied().filter(|k| !k.is_firefox() && k.is_installed(&loc)).collect();
        match cdp_pass(o, &kinds) {
            Ok(cookies) => return Ok(cookies),
            Err(CallbackError::NeedsBrowser) => {}
            Err(e) => {
                worst.get_or_insert(e);
            }
        }
    }
    Err(worst.unwrap_or(CallbackError::NeedsBrowser))
}

/// The CDP pass over `kinds`: each browser's own binary reads the cookies its process
/// locks away and makes the authorize trip — the page answers with the callback's code
/// and the official connection is minted from it. [`CallbackError::NeedsBrowser`] means
/// no browser could (nothing is signed in there); any other error is the broker's or the
/// network's.
fn cdp_pass(o: &OfficialSession, kinds: &[BrowserKind]) -> std::result::Result<Vec<Cookie>, CallbackError> {
    let loc = Locations::system();
    let mut worst: Option<CallbackError> = None;
    {
        for &kind in kinds {
            if kind.is_firefox() || !kind.is_installed(&loc) {
                continue;
            }
            // The authorize URL first: it plants the state the answer must carry. The
            // browser makes the trip itself — SoundCloud's gatekeeper lets browsers
            // through and nothing else — and a page that comes back with a code in its
            // query is the callback, the same one the visible flow ends with.
            let Some(authorize) = o.authorize_url().ok() else {
                crate::diag!("sign-in: the broker didn't answer in time for {}'s trip", kind.display_name());
                continue;
            };
            let (cookies, answer) = match cdp::cookies_and_authorize(kind, &loc, Some(&authorize)) {
                Ok((c, a)) => (c, a),
                Err(e) => {
                    crate::diag!("sign-in: {}'s own read: {}", kind.display_name(), e.describe());
                    continue;
                }
            };
            let carried = |name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
            if !carried("oauth_token") && !carried("sc_session") {
                continue;
            }
            crate::diag!("sign-in: asking {} itself for its session", kind.display_name());
            if let Some(callback) = answer {
                match o.handle_callback(&callback) {
                    Ok(()) => return Ok(cookies),
                    Err(e) => {
                        worst.get_or_insert(e);
                    }
                }
                continue;
            }
            // No automatic answer — the browser is showing a page meant for a person. The
            // plain-HTTP mint still gets its chance, for the walks that answer it; and
            // whatever happened to it, the jar comes home: the session is read from the
            // cookies (`/me` deciding), and the official part can be connected by the
            // next trip that does get its code.
            match o.mint(&cookie_header(&cookies)) {
                Ok(()) => return Ok(cookies),
                Err(CallbackError::NeedsBrowser) => return Ok(cookies),
                Err(e) => {
                    worst.get_or_insert(e);
                }
            }
        }
    }
    Err(worst.unwrap_or(CallbackError::NeedsBrowser))
}

/// One browser's quiet sign-in: its plain read, else its own binary reads the cookies the
/// process locks and makes the trip ([`cdp_pass`]). What "Continue with <browser>" runs
/// when the plain read can't (the browser is running, or keeps its newest cookies
/// encrypted).
pub fn mint_from_one(o: &OfficialSession, kind: BrowserKind) -> std::result::Result<Vec<Cookie>, CallbackError> {
    let loc = Locations::system();
    let keys = |k: BrowserKind, prefix: &[u8], db: &Path| system_key(k, &loc, prefix, db);
    match soundcloud_cookies(kind, &loc, &keys) {
        Ok(cookies) => {
            crate::diag!("sign-in: the file jar held {} cookies", cookies.len());
            let carried = |name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
            if (carried("oauth_token") || carried("sc_session")) && o.mint(&cookie_header(&cookies)).is_ok() {
                return Ok(cookies);
            }
        }
        Err(e) => crate::diag!("sign-in: the file jar: {}", e.describe()),
    }
    if kind.is_firefox() || !kind.is_installed(&loc) {
        return Err(CallbackError::NeedsBrowser);
    }
    crate::diag!("sign-in: the file jar said nothing; {} itself reads next", kind.display_name());
    cdp_pass(o, &[kind])
}

/// The page's client_id, read through a browser window the person can see — the reader of
/// last resort the desktop installs (see [`ApiClient::set_client_id_scraper`]) for when
/// bot protection serves its challenge to the app's own scrape. The first installed
/// Chromium opens SoundCloud in a window on a throwaway profile; the person passes the
/// site's check there if it asks one, and the id comes home. None when no browser is
/// installed or the read didn't land.
pub fn scrape_client_id_via_browser() -> Option<String> {
    let loc = Locations::system();
    let order =
        [BrowserKind::Brave, BrowserKind::Chrome, BrowserKind::Edge, BrowserKind::Vivaldi, BrowserKind::Chromium];
    order.iter().copied().find(|k| k.is_installed(&loc)).and_then(|kind| cdp::scrape_client_id_visibly(kind, &loc))
}

/// A Chromium cookie value as the browser stores it (`v10` + AES-128-CBC), for the fake
/// profiles of tests and `swiftcloud-cli browser-fake`. `host_digest`: schema 24's SHA-256 prefix.
pub fn encrypt_cookie_value(key: &[u8; 16], value: &str, host_digest: Option<&[u8; 32]>) -> Vec<u8> {
    let mut plain = host_digest.map(|d| d.to_vec()).unwrap_or_default();
    plain.extend_from_slice(value.as_bytes());
    let mut out = b"v10".to_vec();
    out.extend(aes::cbc_encrypt(key, &[0x20u8; 16], &plain));
    out
}

/// A Windows Chromium cookie value (`v10` + nonce + AES-256-GCM ciphertext + tag), for the
/// same fake profiles. `host_digest`: schema 24's SHA-256 prefix.
pub fn encrypt_cookie_value_gcm(
    key: &[u8; 32],
    nonce: &[u8; 12],
    value: &str,
    host_digest: Option<&[u8; 32]>,
) -> Vec<u8> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let mut buf = host_digest.map(|d| d.to_vec()).unwrap_or_default();
    buf.extend_from_slice(value.as_bytes());
    let sealer = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"));
    sealer.seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::empty(), &mut buf).expect("seal");
    let mut out = b"v10".to_vec();
    out.extend_from_slice(nonce);
    out.extend(buf);
    out
}

/// A `Local State` file as Chromium writes it on Windows: `os_crypt.encrypted_key` is base64
/// of `"DPAPI"` + `protected` (the DPAPI blob; fake fixtures pass any bytes).
pub fn windows_local_state(protected: &[u8]) -> String {
    use base64::Engine as _;
    let mut wrapped = b"DPAPI".to_vec();
    wrapped.extend_from_slice(protected);
    serde_json::json!({"os_crypt": {"encrypted_key": base64::engine::general_purpose::STANDARD.encode(wrapped)}})
        .to_string()
}

/// The Linux `v10` key (the fixed secret "peanuts"), for the same fake profiles.
pub fn linux_v10_key() -> [u8; 16] {
    derive_key(b"peanuts", 1)
}

/// Writes made-up Firefox and Chrome profiles (Linux layout) under `home` whose SoundCloud
/// session is `token`: the stand-ins for a real browser in `swiftcloud-cli browser-fake`, so the
/// import can be tried with `SWIFTCLOUD_BROWSER_HOME=<home>` and no real profile is ever read.
pub fn write_fake_profiles(home: &Path, token: &str) -> std::result::Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    let io = |e: std::io::Error| e.to_string();
    let ff = home.join(".mozilla/firefox/fake.default-release");
    std::fs::create_dir_all(&ff).map_err(io)?;
    let _ = std::fs::remove_file(ff.join("cookies.sqlite"));
    let c = Connection::open(ff.join("cookies.sqlite")).map_err(e)?;
    c.execute("CREATE TABLE moz_cookies (name TEXT, value TEXT, host TEXT, path TEXT, lastAccessed INTEGER)", [])
        .map_err(e)?;
    for (name, value) in [("oauth_token", token), ("sc_session", "fake-session")] {
        c.execute("INSERT INTO moz_cookies VALUES (?,?,'.soundcloud.com','/',1)", rusqlite::params![name, value])
            .map_err(e)?;
    }
    let cr = home.join(".config/google-chrome/Default/Network");
    std::fs::create_dir_all(&cr).map_err(io)?;
    let _ = std::fs::remove_file(cr.join("Cookies"));
    let c = Connection::open(cr.join("Cookies")).map_err(e)?;
    c.execute("CREATE TABLE meta (key TEXT, value TEXT)", []).map_err(e)?;
    c.execute("INSERT INTO meta VALUES ('version', '24')", []).map_err(e)?;
    c.execute(
        "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT, last_access_utc INTEGER)",
        [],
    )
    .map_err(e)?;
    let digest = crate::hash::sha256(b".soundcloud.com");
    let blob = encrypt_cookie_value(&linux_v10_key(), token, Some(&digest));
    c.execute("INSERT INTO cookies VALUES ('.soundcloud.com','oauth_token','',?,'/',2)", rusqlite::params![blob])
        .map_err(e)?;
    Ok(())
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
