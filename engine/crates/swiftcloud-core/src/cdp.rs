//! The locked browsers' cookies, read by the browsers themselves.
//!
//! Chrome 127+ (and Brave, Edge) encrypt their newest cookies with a key the browser only
//! ever releases to its own executable. Rather than imitating the browser — the process
//! tricks that make antiviruses nervous — the browser's own binary is started headless on
//! the profile it belongs to, and asked for the cookies over its own debug protocol (CDP).
//! Nothing is injected, nothing is decrypted outside the browser, nothing is copied out of
//! it: the values are old enough that a copied profile's fresh key no longer opens them, so
//! the read happens where the key lives.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::browser::{BrowserKind, Cookie, Locations};
use crate::error::{Error, Result};

/// The browser's SoundCloud cookies, and the answer to one trip made in the browser
/// itself. The browser's own binary is started headless on its own profile (see the module
/// comment), a page is opened on SoundCloud so the profile's cookie jar loads, and the
/// cookies are read over the debug protocol. Firefox needs none of this (its cookies are a
/// plain database read); this is for the Chromium stores that lock their newest values away.
pub(crate) fn cookies_and_authorize(
    kind: BrowserKind,
    loc: &Locations,
    authorize: Option<&str>,
) -> Result<(Vec<Cookie>, Option<String>)> {
    let exe = executable(kind).ok_or_else(|| {
        crate::diag!("cdp: {}'s executable isn't where it installs itself", kind.display_name());
        Error::Message(format!("{} isn't installed.", kind.display_name()))
    })?;
    let root = kind
        .roots(loc)
        .into_iter()
        .find(|r| r.is_dir())
        .ok_or_else(|| Error::Message(format!("No {} profile found.", kind.display_name())))?;

    // A browser often holds several profiles and only some of them are signed in to
    // SoundCloud (a signed-out one still carries the visitor's oauth_token or sc_session,
    // whose authorize page is a login), so every profile that holds a session gets its
    // own trip, in the browser's own order, until one comes back with a code. The peek
    // decides who gets a trip: a profile whose database says session, and a profile the
    // running browser hides behind its lock (no read sharing: Brave) — a stranger, the
    // login page deciding. A profile that reads and holds no session is left alone. The
    // trip runs on the real profile, the only place its app-bound cookies can be read at.
    // The browser closes for the read and comes back after.
    match plan_the_read(&root) {
        ReadPlan::NobodyHome => {
            crate::diag!("cdp: no {} profile holds a SoundCloud session", kind.display_name());
            Err(Error::Message(format!("{} has no SoundCloud session.", kind.display_name())))
        }
        ReadPlan::AtSource(profiles) => {
            // With an authorize address the trip chases its code (the walk that answers
            // itself) and reads the jar either way. The first session-bearing profile is
            // the read: the rest are signed-out ones whose pages are logins, so a profile
            // shelf costs one trip, not fifteen.
            let expected = authorize.and_then(expected_of);
            let _reopen = Reopen::before_the_read(kind, &exe);
            close_for_the_read(kind, &exe);
            for profile in profiles {
                crate::diag!("cdp: trying {}'s {} profile at the source", kind.display_name(), profile);
                match trip(&root, &exe, &profile, authorize.unwrap_or("https://soundcloud.com/"), expected.as_deref()) {
                    Ok(Some((cookies, Some(answer)))) => return Ok((cookies, Some(answer))),
                    // A jar without a code (a login page, a trip that idled): this is the
                    // profile's session — `/me` decides what it is worth.
                    Ok(Some((cookies, None))) => {
                        let told = cookies
                            .iter()
                            .filter(|c| {
                                c.name == "oauth_token" || c.name == "sc_session" || c.name == "_soundcloud_session"
                            })
                            .map(|c| format!("{} on {}/{} ({} chars)", c.name, c.domain, c.path, c.value.len()))
                            .collect::<Vec<_>>()
                            .join(", ");
                        crate::diag!(
                            "cdp: {}'s {} profile held {} cookies but came back without a code; its session cookies: {}",
                            kind.display_name(),
                            profile,
                            cookies.len(),
                            if told.is_empty() { "none".to_string() } else { told }
                        );
                        let carries = |name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
                        if carries("oauth_token") || carries("sc_session") {
                            return Ok((cookies, None));
                        }
                    }
                    Ok(None) => {}
                    Err(e) => crate::diag!("cdp: {}'s {} profile: {}", kind.display_name(), profile, e.describe()),
                }
            }
            Err(Error::Message(format!("{} has no SoundCloud session.", kind.display_name())))
        }
    }
}

/// The trip's `state`, from the authorize URL: the answer must carry it back.
fn expected_of(authorize: &str) -> Option<String> {
    url::Url::parse(authorize).ok().and_then(|u| {
        u.query().and_then(|q| {
            url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "state").map(|(_, v)| v.into_owned())
        })
    })
}

/// How a browser's cookies can be read for the trip. `AtSource`: the named profiles —
/// each proven to hold a session, or every one when the running browser hides them all
/// behind its lock — are tripped on the real profile after a close, the browser itself
/// undoing its app-bound encryption (Chrome 127+ on Windows). `NobodyHome`: the databases
/// read and none holds a session (or there are no profiles): nobody is signed in here.
enum ReadPlan {
    AtSource(Vec<String>),
    NobodyHome,
}

impl std::fmt::Debug for ReadPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadPlan::AtSource(v) => write!(f, "AtSource({})", v.join(", ")),
            ReadPlan::NobodyHome => write!(f, "NobodyHome"),
        }
    }
}

fn plan_the_read(root: &Path) -> ReadPlan {
    let all = real_profiles(root);
    // A profile whose database provably holds a session gets a trip; so does one the
    // running browser hides behind its lock — it is a stranger, and the trip's own page
    // (the login or the session it carries) decides. A proven profile must never shadow
    // a hidden one: the proof can be stale (a session the profile has since signed out
    // of), and the hidden one is where the running browser's live session lives.
    let mut trips: Vec<(u32, String)> = all
        .iter()
        .filter(|(_, _, db)| {
            let m = db_mentions_a_session(db);
            m == Mention::Yes || m == Mention::Unreadable
        })
        .map(|(order, name, _)| (*order, name.clone()))
        .collect();
    if !trips.is_empty() {
        trips.sort();
        return ReadPlan::AtSource(trips.into_iter().map(|(_, name)| name).collect());
    }
    // Every database read and none held a session: nobody is home.
    ReadPlan::NobodyHome
}

/// Starts the browser on `profile` and waits for its debug socket: the address comes from
/// the browser itself — it writes the port and the socket's path to `DevToolsActivePort`
/// once it is up, and says the same on its stderr ("DevTools listening on ws://…"). Both
/// are heard — whichever speaks first. A browser's first start on a profile spends a while
/// on its own housekeeping first (Chrome 157: over twenty seconds), so the wait is a
/// minute — and ends at once when the browser gives up on itself. `visible`: the windows
/// show (the gatekeeper lets a real window through where a headless one is held).
fn open_the_browser(root: &Path, exe: &Path, profile: &str, visible: bool) -> Result<(Child, String, u16)> {
    // A previous run — or a crashed browser — can leave its DevToolsActivePort behind,
    // and its port is long dead; the file is dropped so only the fresh one is ever read.
    let _ = std::fs::remove_file(root.join("DevToolsActivePort"));

    // The debug socket on a port of the browser's choosing. The profile's saved tabs would
    // each become a page ("Multiple targets are not supported in headless mode"), so the
    // browser starts without them.
    let mut browser = Command::new(exe);
    browser.arg(format!("--user-data-dir={}", root.display())).arg(format!("--profile-directory={profile}")).args([
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-startup-window",
    ]);
    if !visible {
        browser.args(["--headless=new", "--disable-gpu"]);
    }
    let mut child = browser
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Message(format!("the browser couldn't be started ({e})")))?;
    let said = Arc::new(Mutex::new(None::<String>));
    if let Some(pipe) = child.stderr.take() {
        let said = said.clone();
        // Detached on purpose: it ends when the browser's stderr does, and its answer
        // lives in `said`.
        let _ = std::thread::Builder::new().name("swiftcloud-browser-stderr".into()).spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                crate::diag!("browser: {line}");
                if let Some(word) = line.split_whitespace().find(|w| w.starts_with("ws://127.0.0.1:")) {
                    let mut said = said.lock().unwrap();
                    if said.is_none() {
                        *said = Some(word.to_string());
                    }
                }
            }
        });
    }
    let mut opened = None;
    for _ in 0..1200 {
        if let Some(ws) = said.lock().unwrap().clone() {
            opened = Some(ws);
            break;
        }
        if let Some((port, path)) = std::fs::read_to_string(root.join("DevToolsActivePort")).ok().and_then(|text| {
            let mut lines = text.lines();
            let port = lines.next()?.parse::<u16>().ok()?;
            let path = lines.next().unwrap_or("/devtools/browser").to_string();
            (port != 0).then_some((port, path))
        }) {
            opened = Some(format!("ws://127.0.0.1:{port}{path}"));
            break;
        }
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(ws) = opened else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Message("the browser didn't answer".into()));
    };
    let port = url::Url::parse(&ws)
        .ok()
        .and_then(|u| u.port())
        .filter(|p| *p != 0)
        .ok_or_else(|| Error::Message("the browser didn't answer".into()))?;
    Ok((child, ws, port))
}

/// One profile's whole quiet sign-in: the browser is started headless on this profile, a
/// page is opened on SoundCloud so the profile's cookie jar loads, the cookies are read,
/// and the page makes the authorize trip. `Some((cookies, answer))` when the profile had
/// a session worth reporting (an `answer` is the callback's URL); `None` when it had
/// nothing to say and the next profile should go.
fn trip(
    root: &Path,
    exe: &Path,
    profile: &str,
    authorize: &str,
    expected: Option<&str>,
) -> Result<Option<(Vec<Cookie>, Option<String>)>> {
    let (child, ws, port) = open_the_browser(root, exe, profile, false)?;
    // Declared before the session on purpose: it is dropped after it, when the browser is
    // gone and the file is no longer being written.
    let _port_file = PortFile(root.join("DevToolsActivePort"));
    let _session = Session { child, browser_ws: Some(ws.clone()) };

    // A page has to exist — and visit the site — before the profile's cookie jar loads:
    // a headless browser starts with no pages at all, and its browser-level ask then sees
    // an empty jar. So: open the page, wait for it, ask it.
    // The page this trip opened is this trip's: its id comes back, so it can be closed
    // at the end and the browser's next start knows nothing about it.
    let created = open_the_page(&ws, "https://soundcloud.com/")?;
    // The page and its jar both take their time: wait for the page to reach SoundCloud,
    // then ask it until its answer has the profile's cookies in it.
    // Ten seconds for the SoundCloud page; after that any page will do (a redirect can
    // leave it on another address), and a browser with none at all has failed.
    let page_socket = |on_site: bool| {
        get_json(port, "json/list").ok().and_then(|targets| {
            targets
                .as_array()?
                .iter()
                .find(|t| {
                    t["type"] == "page" && (!on_site || t["url"].as_str().is_some_and(|u| u.contains("soundcloud.com")))
                })
                .and_then(|t| t["webSocketDebuggerUrl"].as_str().map(str::to_string))
        })
    };
    let page = (0..40)
        .find_map(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(250));
            }
            page_socket(true)
        })
        .or_else(|| page_socket(false))
        .ok_or_else(|| Error::Message("the browser opened no page".into()))?;
    // The page answers its own socket; its network domain is switched on first (the ask
    // is a Network one). The jar takes its time twice over: the profile's saved cookies
    // are still loading from the database — one by one, so a read at the first of them
    // would miss the rest — and the page's own visit adds the anonymous ones as they
    // arrive. The ask repeats until the jar has held still for a moment, or every session
    // cookie a signed-in profile carries is in it.
    // `api-auth.soundcloud.com` is asked for too: the classic session token's cookie
    // lives there, and the ask only ever sees the cookies of the addresses it names.
    let question = json!({"id": 1, "method": "Network.getCookies", "params": {"urls": ["https://soundcloud.com/", "https://secure.soundcloud.com/", "https://api-auth.soundcloud.com/"]}});
    let carried = |cookies: &[Cookie], name: &str| cookies.iter().any(|c| c.name == name && !c.value.is_empty());
    let mut cookies = Vec::new();
    let mut still = 0usize;
    for attempt in 0..40 {
        if attempt == 0 {
            if let Ok((mut ws, _)) = tungstenite::connect(&page) {
                let _ = ws.send(tungstenite::Message::text(json!({"id": 9, "method": "Network.enable"}).to_string()));
                let _ = ws.read();
            }
        }
        let fresh = match ask(&page, question.clone()) {
            Ok(c) => c,
            Err(e) => {
                if attempt % 5 == 4 {
                    crate::diag!("cdp: the page ask waited: {e}");
                }
                Vec::new()
            }
        };
        if fresh.len() == cookies.len() && !fresh.is_empty() {
            still += 1;
        } else {
            still = 0;
        }
        cookies = fresh;
        let whole = carried(&cookies, "oauth_token") && carried(&cookies, "sc_session");
        if still >= 4 || whole {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if cookies.is_empty() {
        crate::diag!("cdp: the page held no SoundCloud cookies");
        return Ok(None);
    }
    // The jar is worth its trip when it carries a session of either kind: the visitor's
    // `oauth_token` (every visitor has one, and the signed-in one opens the authorize
    // page) or the classic web session `sc_session` (the signed-in one does).
    if !carried(&cookies, "oauth_token") && !carried(&cookies, "sc_session") {
        crate::diag!(
            "cdp: the page held {} cookies but no session ({})",
            cookies.len(),
            cookies.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ")
        );
        return Ok(None);
    }

    // The authorize trip, made by the browser: SoundCloud's gatekeeper (DataDome) reads
    // the visitor's whole shape, and an app's plain HTTP never matches a browser, whatever
    // cookies it carries. The browser — signed in, and known to the gatekeeper — goes
    // instead, and the page it lands on tells us how it went: a redirect carrying the code
    // is the whole sign-in (its query is exactly what the visible flow comes home with);
    // a login page means this profile's session is the anonymous one; anything else is a
    // page a person should look at, and the caller falls back.
    if let Err(e) = navigate(&page, authorize) {
        crate::diag!("cdp: the trip to the authorize page didn't start: {e}");
        return Ok(Some((cookies, None)));
    }
    let answer = wait_for_answer(port, &page, expected);
    if answer.is_none() {
        // Where the trip idled, without its query: the page's address is the story and
        // the query may hold a code.
        if let Ok(targets) = get_json(port, "json/list") {
            let stops = targets
                .as_array()
                .map(|ts| {
                    ts.iter()
                        .filter(|t| t["type"] == "page")
                        .filter_map(|t| t["url"].as_str())
                        .filter_map(|u| url::Url::parse(u).ok())
                        .map(|u| format!("{}{}", u.host_str().unwrap_or("?"), u.path()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            crate::diag!("cdp: the trip came back without a code; the pages sat on {:?}", stops);
        }
    }
    // The page this trip opened goes away before the browser does, so the session it
    // saves carries no trace of the trip.
    if let Some(ws) = &_session.browser_ws {
        if let Ok((mut socket, _)) = tungstenite::connect(ws) {
            let _ = socket.send(tungstenite::Message::text(
                json!({"id": 2, "method": "Target.closeTarget", "params": {"targetId": created}}).to_string(),
            ));
            let _ = socket.read();
        }
    }
    Ok(Some((cookies, answer)))
}

/// One page of the browser, opened at `url` on the browser's own socket (a headless
/// browser starts without any), answered with the page's target id.
fn open_the_page(ws: &str, url: &str) -> Result<String> {
    use tungstenite::Message;
    // The port file is written as the socket comes up; a just-appeared one can still
    // refuse for a moment, so the connect is given a few tries.
    let mut browser = None;
    for attempt in 0..10 {
        match tungstenite::connect(ws) {
            Ok((socket, _)) => {
                browser = Some(socket);
                break;
            }
            Err(_) if attempt < 9 => std::thread::sleep(Duration::from_millis(500)),
            Err(e) => return Err(cdp_err("the debug socket refused the connection")(e)),
        }
    }
    let mut browser = browser.expect("ten attempts leave a socket");
    browser
        .send(Message::text(json!({"id": 1, "method": "Target.createTarget", "params": {"url": url}}).to_string()))
        .map_err(cdp_err("the debug socket didn't take the page"))?;
    loop {
        match browser.read().map_err(cdp_err("the debug socket fell silent"))? {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(t.as_str()).map_err(|_| Error::Decoding("cdp reply".into()))?;
                if v["id"] == 1 {
                    if v["error"].as_str().is_some() {
                        return Err(Error::Message("the browser didn't answer".into()));
                    }
                    return Ok(v["result"]["targetId"].as_str().unwrap_or_default().to_string());
                }
            }
            Message::Close(_) => return Err(Error::Message("the debug socket closed".into())),
            _ => {}
        }
    }
}

/// One ask of a page, answered or not. The page is given ten seconds (see `evaluate`).
fn ask_on_page(ws_url: &str, method: &str, params: Value) -> Result<()> {
    use tungstenite::Message;
    let (mut ws, _) = tungstenite::connect(ws_url).map_err(cdp_err("the page socket refused the connection"))?;
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    }
    ws.send(Message::text(json!({"id": 1, "method": method, "params": params}).to_string()))
        .map_err(cdp_err("the page socket didn't take the ask"))?;
    loop {
        match ws.read().map_err(cdp_err("the page socket fell silent"))? {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(t.as_str()).map_err(|_| Error::Decoding("cdp reply".into()))?;
                if v["id"] == 1 {
                    if let Some(e) = v["error"].as_str() {
                        crate::diag!("cdp: the page refused {method}: {e}");
                        return Err(Error::Message("the browser wouldn't have it".into()));
                    }
                    return Ok(());
                }
            }
            Message::Close(_) => return Err(Error::Message("the page socket closed".into())),
            _ => {}
        }
    }
}

/// One page navigation on the page's own socket.
fn navigate(ws_url: &str, url: &str) -> Result<()> {
    ask_on_page(ws_url, "Page.navigate", json!({"url": url}))
}

/// The page the browser ends up on after the trip, when its query carries a code or an
/// error. The trip takes a few seconds — the gatekeeper looks, SoundCloud answers, the
/// redirect chain runs — so the pages are polled for a while before giving up on an
/// automatic answer. A login page is the anonymous session's tell (this profile isn't
/// signed in; the next profile should go), and a first-time approval is the page's own
/// Connect form waiting for a press; the press does not need a person (SoundCloud's page,
/// SoundCloud's form, the signed-in browser's own session), so the page is asked to submit
/// itself after it has had a moment to load, and again later in case something was still
/// settling.
fn wait_for_answer(port: u16, page: &str, expected: Option<&str>) -> Option<String> {
    let mut asked_about_the_login = false;
    for i in 0..150 {
        if let Ok(targets) = get_json(port, "json/list") {
            if let Some(answer) = callback_in(&targets, expected) {
                return Some(answer);
            }
        }
        if !asked_about_the_login && i == 20 {
            asked_about_the_login = true;
            if the_page_is_a_login(page) {
                crate::diag!("cdp: this profile's session isn't a signed-in one (a login page)");
                return None;
            }
        }
        if i == 17 || i == 50 || i == 100 {
            press_the_pages_own_button(page);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    None
}

/// Whether the page is asking for a password: the anonymous session's authorize answer.
fn the_page_is_a_login(ws_url: &str) -> bool {
    evaluate(ws_url, "!!document.querySelector('input[type=password]')").as_deref() == Some("true")
}

/// Press the page's own approval button — the one whose name says yes (SoundCloud's says
/// Allow) — the way a person would: a real click, so the page's own handlers run. A page
/// with no such button, or a form that needs a person's answers, stays where it is.
fn press_the_pages_own_button(ws_url: &str) -> bool {
    let script = "(function(){var b=Array.from(document.querySelectorAll('button'))                  .find(function(x){return /allow|connect|approve|accept/i.test(x.textContent||'')});                  if(b){b.click();return 'pressed'}return 'nothing'})()";
    evaluate(ws_url, script).as_deref() == Some("pressed")
}

/// One expression evaluated on the page, answered as text or truth. The page is given
/// ten seconds: a page mid-navigation (or held by a check) must not hold the read past
/// its answer.
fn evaluate(ws_url: &str, expression: &str) -> Option<String> {
    use tungstenite::Message;
    let (mut ws, _) = tungstenite::connect(ws_url).ok()?;
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    }
    let question = json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {"expression": expression, "returnByValue": true}
    });
    ws.send(Message::text(question.to_string())).ok()?;
    loop {
        match ws.read().ok()? {
            Message::Text(t) => {
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                if v["id"] == 1 {
                    let value = &v["result"]["result"]["value"];
                    return value.as_str().map(str::to_string).or_else(|| value.as_bool().map(|b| b.to_string()));
                }
            }
            _ => return None,
        }
    }
}

/// The browser's real profiles, in its own order (Default first, then Profile 1…), with
/// the path of whichever cookie database it keeps. The housekeeping profiles never count.
fn real_profiles(root: &Path) -> Vec<(u32, String, PathBuf)> {
    let mut found: Vec<(u32, String, PathBuf)> = Vec::new();
    for entry in root.read_dir().ok().into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if name == "System Profile" || name == "Guest Profile" {
            continue;
        }
        let Some(db) = [path.join("Network/Cookies"), path.join("Cookies")].into_iter().find(|d| d.is_file()) else {
            continue;
        };
        let order = if name == "Default" {
            0
        } else {
            name.strip_prefix("Profile ").and_then(|n| n.parse::<u32>().ok()).map(|n| n + 1).unwrap_or(u32::MAX)
        };
        found.push((order, name.to_string(), db));
    }
    found
}

/// A browser's cookie database through a copy: the running browser holds the original
/// under SQLite's exclusive lock, but a copy of the file is ours to read. The sidecars
/// come along so the copy is a whole database. The original's own path when the file
/// can't be copied at all (it reads once the browser is closed).
fn a_readable_copy(db: &Path) -> std::path::PathBuf {
    // Unique per call: two reads at once (two browsers' rows) must not share a folder.
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let copy = std::env::temp_dir().join(format!("swiftcloud-cdp-cookies-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&copy);
    if std::fs::create_dir_all(&copy).is_ok() {
        let mut copied = false;
        for name in ["Cookies", "Cookies-wal", "Cookies-shm"] {
            let from = db.with_file_name(name);
            if !from.is_file() {
                continue;
            }
            if std::fs::copy(&from, copy.join(name)).is_ok() {
                copied = copied || name == "Cookies";
            }
        }
        if copied {
            return copy.join("Cookies");
        }
    }
    let _ = std::fs::remove_dir_all(&copy);
    db.to_path_buf()
}

/// Whether a profile's cookie database mentions a SoundCloud session — of any of the
/// shapes the site keeps (`oauth_token`, `sc_session`, the login `_soundcloud_session`).
/// `Unreadable`: the browser holds the file without read sharing (its newest cookies are
/// exactly the ones worth reading), so neither the original nor a copy can be opened —
/// the trip decides.
#[derive(PartialEq)]
enum Mention {
    Yes,
    No,
    Unreadable,
}

fn db_mentions_a_session(db: &Path) -> Mention {
    use rusqlite::OpenFlags;
    let mentions = |conn: rusqlite::Connection| {
        conn.query_row(
            "SELECT count(*) FROM cookies WHERE name IN ('oauth_token', 'sc_session', '_soundcloud_session') \
             AND (host_key = 'soundcloud.com' OR host_key LIKE '%.soundcloud.com')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    };
    match rusqlite::Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => {
            if mentions(conn) {
                Mention::Yes
            } else {
                Mention::No
            }
        }
        // The browser is running (its exclusive lock on the file): read a copy — and
        // leave no cookies in the temp folder once the answer is in. A browser that
        // shares nothing leaves the answer unknown.
        Err(_) => {
            let copy = a_readable_copy(db);
            let copied = copy != db;
            let answer = rusqlite::Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY).map(mentions);
            if copied {
                let _ = std::fs::remove_dir_all(copy.parent().unwrap_or(&copy));
            }
            match answer {
                Ok(true) => Mention::Yes,
                Ok(false) => Mention::No,
                Err(_) => Mention::Unreadable,
            }
        }
    }
}

/// The first page whose URL carries this trip's `code` or `error`: the query's `state`
/// must be the one this trip left with — a browser restores its previous tabs, and one of
/// them can be an earlier trip's answer, which belongs to nobody now. The authorize URL
/// itself mentions code as a response type, so the query is parsed properly and only the
/// parameters count.
fn callback_in(targets: &Value, expected: Option<&str>) -> Option<String> {
    targets.as_array()?.iter().find_map(|t| {
        let url = (t["type"] == "page").then(|| t["url"].as_str()).flatten()?;
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(url::Url::parse(url).ok()?.query()?.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let carries = pairs.iter().any(|(k, _)| k == "code" || k == "error");
        let ours = expected.is_none_or(|state| pairs.iter().any(|(k, v)| k == "state" && v == state));
        (carries && ours).then(|| url.to_string())
    })
}

/// A running browser keeps its profile (and its cookie database) to itself. The read
/// closes the browser for its moment: politely first (its own close button's message to
/// every window), then firmly if it doesn't take the hint.
fn close_for_the_read(kind: BrowserKind, exe: &Path) {
    crate::diag!("cdp: {} is running; closing it to read its cookies", kind.display_name());
    let name = process_name(kind, exe);
    close(&name, false);
    if !gone(&name, 20) {
        crate::diag!("cdp: {} didn't take the hint; closing it firmly", kind.display_name());
        close(&name, true);
        gone(&name, 20);
    }
}

/// The process the browser runs as: the Linux launchers (`/usr/bin/google-chrome`,
/// `brave-browser`, `microsoft-edge`) are wrapper scripts that exec the real process
/// (`chrome`, `brave`, `msedge`), which is what pkill/pgrep match. The macOS and Windows
/// executables are the process themselves.
fn process_name(kind: BrowserKind, exe: &Path) -> String {
    if cfg!(target_os = "linux") {
        match kind {
            BrowserKind::Chrome => "chrome",
            BrowserKind::Brave => "brave",
            BrowserKind::Edge => "msedge",
            _ => exe.file_stem().and_then(|n| n.to_str()).unwrap_or_default(),
        }
        .to_string()
    } else {
        exe.file_stem().and_then(|n| n.to_str()).unwrap_or_default().to_string()
    }
}

/// The browser went away for the read; it comes back after (it was running, it is the
/// user's, and nothing here keeps it). Dropped at the end of the pass — however it went.
struct Reopen<'a> {
    exe: &'a Path,
    what: String,
    due: bool,
}

impl<'a> Reopen<'a> {
    fn before_the_read(kind: BrowserKind, exe: &'a Path) -> Self {
        let due = running(&process_name(kind, exe));
        if due {
            crate::diag!("cdp: {} comes back after the read", kind.display_name());
        }
        Self { exe, what: kind.display_name().to_string(), due }
    }
}

impl Drop for Reopen<'_> {
    fn drop(&mut self) {
        if !self.due {
            return;
        }
        // macOS: through Launch Services, the way the Dock opens it — the browser then
        // belongs to the user's session, not to this app, and restores its windows. The
        // bundle is three levels above `Contents/MacOS/<exe>`.
        let bundle = self.exe.ancestors().nth(3).filter(|b| b.extension().is_some_and(|e| e == "app"));
        if let (true, Some(bundle)) = (cfg!(target_os = "macos"), bundle) {
            if let Err(e) =
                Command::new("/usr/bin/open").arg(bundle).stdout(Stdio::null()).stderr(Stdio::null()).status()
            {
                crate::diag!("cdp: {} didn't come back on its own: {e}", self.what);
            }
            return;
        }
        match quiet(Command::new(self.exe)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            // Reaped when it exits, so a browser closed before the app leaves no zombie.
            Ok(mut child) => {
                let _ = std::thread::Builder::new().name("swiftcloud-browser-reap".into()).spawn(move || child.wait());
            }
            Err(e) => crate::diag!("cdp: {} didn't come back on its own: {e}", self.what),
        }
    }
}

/// A child without a console window (Windows): the read runs while the user watches, and
/// a stray `taskkill` answer must not pop a terminal over the app.
fn quiet(c: Command) -> Command {
    #[cfg(windows)]
    {
        let mut c = c;
        use std::os::windows::process::CommandExt as _;
        c.creation_flags(0x0800_0000);
        c
    }
    #[cfg(not(windows))]
    c
}

/// Ask a process to end (Windows' `taskkill`, elsewhere `pkill`); `firmly` ends it
/// without asking.
fn close(name: &str, firmly: bool) {
    let _ = if cfg!(windows) {
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        if firmly {
            args.push("/F".into());
        }
        args.push("/IM".into());
        args.push(format!("{name}.exe").into());
        quiet(Command::new("taskkill")).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status()
    } else {
        quiet(Command::new("pkill"))
            .args([if firmly { "-KILL" } else { "-TERM" }, "-x", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    };
}

/// Whether the process answered the close within `tries` quarters of a second.
fn gone(name: &str, tries: usize) -> bool {
    for _ in 0..tries {
        if !running(name) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// Whether a process of this name is running right now. `tasklist` answers 0 whether or
/// not the filter matched: read the list itself; `pgrep` answers with its status.
fn running(name: &str) -> bool {
    if cfg!(windows) {
        quiet(Command::new("tasklist"))
            .args(["/FI", &format!("IMAGENAME eq {name}.exe"), "/FO", "CSV", "/NH"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| {
                o.status.success() && String::from_utf8_lossy(&o.stdout).contains(&format!("\"{name}.exe\""))
            })
    } else {
        quiet(Command::new("pgrep"))
            .args(["-x", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// The browser's `DevToolsActivePort` (the port its debug socket took, written once at
/// start), removed when dropped. The read runs on the person's own profile: nothing of it
/// is left behind there.
struct PortFile(PathBuf);

impl Drop for PortFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The started browser: dropped, it is asked to close itself first — its own clean
/// shutdown flushes everything it holds (the profile it was started on is the user's) —
/// and stopped firmly only if it ignores the request.
struct Session {
    child: Child,
    browser_ws: Option<String>,
}

impl Session {
    /// `Browser.close` on the debug socket: the browser's own quit path.
    fn close_itself(&self) {
        let Some(ws) = &self.browser_ws else { return };
        let Ok((mut socket, _)) = tungstenite::connect(ws) else { return };
        use tungstenite::Message;
        let _ = socket.send(Message::text(json!({"id": 1, "method": "Browser.close"}).to_string()));
        let _ = socket.read();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close_itself();
        for _ in 0..30 {
            if self.child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ask one question on the debug socket and take its answer's cookies.
fn ask(ws_url: &str, question: Value) -> Result<Vec<Cookie>> {
    use tungstenite::Message;
    let (mut ws, _) = tungstenite::connect(ws_url).map_err(cdp_err("the debug socket refused the connection"))?;
    ws.send(Message::text(question.to_string())).map_err(cdp_err("the debug socket didn't take the question"))?;
    loop {
        match ws.read().map_err(cdp_err("the debug socket fell silent"))? {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(t.as_str()).map_err(|_| Error::Decoding("cdp reply".into()))?;
                if v["id"] != 1 {
                    continue;
                }
                if let Some(e) = v["error"].as_str() {
                    return Err(Error::Message(format!("the browser said: {e}")));
                }
                return Ok(take_cookies(&v["result"]["cookies"]));
            }
            Message::Close(_) => return Err(Error::Message("the debug socket closed".into())),
            _ => {}
        }
    }
}

/// CDP's cookie objects, kept where they belong to SoundCloud.
fn take_cookies(list: &Value) -> Vec<Cookie> {
    list.as_array()
        .map(|cs| {
            cs.iter()
                .filter_map(|c| {
                    let domain = c["domain"].as_str()?.trim_start_matches('.').to_string();
                    if !(domain == "soundcloud.com" || domain.ends_with(".soundcloud.com")) {
                        return None;
                    }
                    Some(Cookie {
                        name: c["name"].as_str()?.to_string(),
                        value: c["value"].as_str()?.to_string(),
                        domain,
                        path: c["path"].as_str().unwrap_or("/").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A small GET on the browser's debug http endpoint.
fn get_json(port: u16, path: &str) -> Result<Value> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    let text = agent
        .get(&format!("http://127.0.0.1:{port}/{path}"))
        .call()
        .map_err(|e| Error::Message(format!("the browser's debug page didn't answer ({e})")))?
        .into_string()
        .map_err(|_| Error::Decoding("cdp http".into()))?;
    serde_json::from_str(&text).map_err(|_| Error::Decoding("cdp http".into()))
}

/// The browser's own executable, wherever it installs itself.
fn executable(kind: BrowserKind) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let (dir, exe) = match kind {
            BrowserKind::Chrome => ("Google/Chrome/Application", "chrome.exe"),
            BrowserKind::Brave => ("BraveSoftware/Brave-Browser/Application", "brave.exe"),
            BrowserKind::Edge => ("Microsoft/Edge/Application", "msedge.exe"),
            BrowserKind::Vivaldi => ("Vivaldi/Application", "vivaldi.exe"),
            BrowserKind::Chromium => ("Chromium/Application", "chrome.exe"),
            _ => return None,
        };
        let bases = [
            std::env::var_os("LocalAppData").map(PathBuf::from),
            std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
        ];
        for base in bases.into_iter().flatten() {
            candidates.push(base.join(dir).join(exe));
        }
    } else if cfg!(target_os = "macos") {
        let (app, exe) = match kind {
            BrowserKind::Chrome => ("Google Chrome.app", "Google Chrome"),
            BrowserKind::Brave => ("Brave Browser.app", "Brave Browser"),
            BrowserKind::Edge => ("Microsoft Edge.app", "Microsoft Edge"),
            _ => return None,
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for base in std::iter::once(PathBuf::from("/Applications")).chain(home.map(|h| h.join("Applications"))) {
            candidates.push(base.join(app).join("Contents/MacOS").join(exe));
        }
    } else {
        let names: &[&str] = match kind {
            BrowserKind::Chrome => &[
                "/usr/bin/google-chrome",
                "/usr/bin/google-chrome-stable",
                "/opt/google/chrome/chrome",
                "/snap/bin/chromium",
            ],
            BrowserKind::Brave => &["/usr/bin/brave-browser", "/opt/brave.com/brave/brave-browser"],
            BrowserKind::Edge => &["/usr/bin/microsoft-edge", "/usr/bin/microsoft-edge-stable"],
            _ => &[],
        };
        candidates.extend(names.iter().map(PathBuf::from));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn cdp_err(what: &'static str) -> impl Fn(tungstenite::Error) -> Error {
    move |e| Error::Message(format!("{what} ({e})"))
}

/// Reads the page's own client_id through the browser, when the app's scrape can't — bot
/// protection serving its challenge to the app's requests instead of the page (see
/// `api::ApiClient::set_client_id_scraper`). A window opens on a throwaway profile and
/// shows SoundCloud: the person passes the site's check there if it asks one, and the
/// page's `__sc_env.client_id` is read once the real page is up. The window closes itself
/// when the id is read or the wait runs out, and the throwaway profile goes with it; the
/// person's own browser and profiles are never touched.
pub fn scrape_client_id_visibly(kind: BrowserKind, loc: &Locations) -> Option<String> {
    let _ = loc;
    let Some(exe) = executable(kind) else {
        crate::diag!("client-id: {} isn't installed; no window to read through", kind.display_name());
        return None;
    };
    let root = std::env::temp_dir().join(format!("swiftcloud-client-id-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::create_dir_all(&root);
    let _ = std::fs::remove_file(root.join("DevToolsActivePort"));
    crate::diag!("client-id: {} opens the site in its own window; the page's id is read there", kind.display_name());
    let mut child = Command::new(&exe)
        .arg(format!("--user-data-dir={}", root.display()))
        .args(["--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--no-startup-window"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| crate::diag!("client-id: the browser couldn't be started ({e})"))
        .ok()?;
    // The socket's address, heard from the browser itself — its stderr and its port file,
    // whichever speaks first (the same two ears the sign-in trip has).
    let said = Arc::new(Mutex::new(None::<String>));
    if let Some(pipe) = child.stderr.take() {
        let said = said.clone();
        let _ = std::thread::Builder::new().name("swiftcloud-client-id-stderr".into()).spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                if let Some(word) = line.split_whitespace().find(|w| w.starts_with("ws://127.0.0.1:")) {
                    let mut said = said.lock().unwrap();
                    if said.is_none() {
                        *said = Some(word.to_string());
                    }
                }
            }
        });
    }
    let mut opened = None;
    for _ in 0..1200 {
        if let Some(ws) = said.lock().unwrap().clone() {
            opened = Some(ws);
            break;
        }
        if let Some(url) = std::fs::read_to_string(root.join("DevToolsActivePort")).ok().and_then(|t| {
            let mut l = t.lines();
            let port = l.next()?.parse::<u16>().ok()?;
            Some(format!("ws://127.0.0.1:{port}{}", l.next().unwrap_or("/devtools/browser")))
        }) {
            opened = Some(url);
            break;
        }
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(ws) = opened else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&root);
        crate::diag!("client-id: the browser didn't come up");
        return None;
    };
    let _session = Session { child, browser_ws: Some(ws.clone()) };
    if let Err(e) = open_the_page(&ws, "https://soundcloud.com/") {
        crate::diag!("client-id: the site's page didn't open: {}", e.describe());
        drop(_session);
        let _ = std::fs::remove_dir_all(&root);
        return None;
    }
    let port = url::Url::parse(&ws).ok().and_then(|u| u.port()).unwrap_or(0);
    // The page loads at once when the gatekeeper lets it through; when it asks its check,
    // the wait is the person's. Two minutes either way.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2_000));
        let Some(page) = get_json(port, "json/list").ok().and_then(|targets| {
            targets
                .as_array()?
                .iter()
                .find(|t| t["type"] == "page" && t["url"].as_str().is_some_and(|u| u.contains("soundcloud.com")))
                .and_then(|t| t["webSocketDebuggerUrl"].as_str().map(str::to_string))
        }) else {
            continue;
        };
        let Some(id) = ask_the_page_for_client_id(&page) else { continue };
        crate::diag!("client-id: the page's id is read ({} chars)", id.len());
        drop(_session);
        let _ = std::fs::remove_dir_all(&root);
        return Some(id);
    }
    crate::diag!("client-id: the page never said its id");
    drop(_session);
    let _ = std::fs::remove_dir_all(&root);
    None
}

/// One ask of the page: the id written in its own HTML, else the one in the site's
/// bundles it loaded (the same places the app's plain scrape reads — the CDN lets the
/// page fetch its own assets back). A page still loading answers nothing (None), and the
/// ask comes round again.
fn ask_the_page_for_client_id(page_ws: &str) -> Option<String> {
    use tungstenite::Message;
    let (mut ws, _) = tungstenite::connect(page_ws).ok()?;
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    }
    let question = json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {
            "returnByValue": true,
            "awaitPromise": true,
            "expression": "(function(){var grab=function(t){var m=String(t).match(/client_id[\"']?\\s*[:=]\\s*[\"']([0-9a-zA-Z]{32})/);return m?m[1]:null};var found=grab(document.documentElement.outerHTML);if(found)return found;var urls=performance.getEntriesByType('resource').map(function(e){return e.name}).filter(function(u){return /a-v2\\.sndcdn\\.com\\/assets\\/[^?#]*\\.js/.test(u)}).slice(0,25);var chain=Promise.resolve(null);urls.forEach(function(u){chain=chain.then(function(f){if(f)return f;return fetch(u).then(function(r){return r.text()}).then(grab).catch(function(){return null})})});return chain.then(function(f){return f||('nothing:'+urls.length+' bundles:'+location.href.slice(0,50))})})()"
        }
    });
    ws.send(Message::text(question.to_string())).ok()?;
    loop {
        let Message::Text(t) = ws.read().ok()? else { continue };
        let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
        if v["id"] == 1 {
            let value = v["result"]["result"]["value"].as_str()?;
            crate::diag!("client-id: the page said: {}", &value[..value.len().min(120)]);
            return (value.len() == 32).then(|| value.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cookie database the running browser keeps to itself: Windows holds it open with
    /// no sharing; Unix, which has no share modes, gets the same refusal from a mode-000
    /// file. `release` gives it back (the folder can then be removed).
    struct Locked {
        path: PathBuf,
        #[cfg(windows)]
        _file: std::fs::File,
    }

    fn lock_away(db: &Path) -> Locked {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(db).unwrap();
            Locked { path: db.to_path_buf(), _file: file }
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(db, std::fs::Permissions::from_mode(0o000)).unwrap();
            Locked { path: db.to_path_buf() }
        }
    }

    impl Locked {
        fn release(self) {
            #[cfg(not(windows))]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            #[cfg(windows)]
            let _ = &self.path;
        }
    }

    /// A stand-in debug socket: it takes the question and answers with two SoundCloud
    /// cookies and one stranger, the way the browser would.
    #[test]
    fn the_debug_protocol_answers_with_the_cookies() {
        use std::net::TcpListener;
        let srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = srv.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use tungstenite::{accept, Message};
            let (s, _) = srv.accept().unwrap();
            let mut ws = accept(s).unwrap();
            let Message::Text(t) = ws.read().unwrap() else { panic!("text") };
            assert_eq!(serde_json::from_str::<Value>(t.as_str()).unwrap()["method"], "Storage.getCookies");
            ws.send(Message::text(
                json!({"id": 1, "result": {"cookies": [
                    {"name": "oauth_token", "value": "web-token", "domain": ".soundcloud.com", "path": "/"},
                    {"name": "sc_analytics", "value": "x", "domain": ".soundcloud.com", "path": "/"},
                    {"name": "other", "value": "y", "domain": "example.com", "path": "/"},
                ]}})
                .to_string(),
            ))
            .unwrap();
        });
        let cookies =
            ask(&format!("ws://127.0.0.1:{port}/devtools/browser/x"), json!({"id": 1, "method": "Storage.getCookies"}))
                .unwrap();
        assert_eq!(cookies.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["oauth_token", "sc_analytics"]);
        assert_eq!(cookies[0].value, "web-token");
        assert_eq!(cookies[0].domain, "soundcloud.com");
        server.join().unwrap();
    }

    /// Only profiles that mention a SoundCloud session get a trip, in the browser's own
    /// order, and the browser's own housekeeping profiles never do.
    #[test]
    fn only_profiles_with_a_session_get_a_trip() {
        let root = std::env::temp_dir().join(format!("swiftcloud-cdp-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (name, session) in [("Default", true), ("Profile 3", true), ("Profile 10", false), ("System Profile", true)]
        {
            let network = root.join(name).join("Network");
            std::fs::create_dir_all(&network).unwrap();
            let c = rusqlite::Connection::open(network.join("Cookies")).unwrap();
            c.execute("CREATE TABLE cookies (name TEXT, value TEXT, host_key TEXT)", []).unwrap();
            if session {
                c.execute("INSERT INTO cookies VALUES ('oauth_token','x','soundcloud.com')", []).unwrap();
            }
        }
        match plan_the_read(&root) {
            ReadPlan::AtSource(found) => {
                assert_eq!(found.first().map(String::as_str), Some("Default"));
                assert_eq!(found.last().map(String::as_str), Some("Profile 3"));
                assert_eq!(found.len(), 2);
            }
            other => panic!("expected trips at the source, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A browser whose databases read but none of which holds a session has nobody home:
    /// it is left alone.
    #[test]
    fn a_signed_out_browser_is_left_alone() {
        let root = std::env::temp_dir().join(format!("swiftcloud-cdp-signed-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let network = root.join("Default").join("Network");
        std::fs::create_dir_all(&network).unwrap();
        let c = rusqlite::Connection::open(network.join("Cookies")).unwrap();
        c.execute("CREATE TABLE cookies (name TEXT, value TEXT, host_key TEXT)", []).unwrap();
        c.execute("INSERT INTO cookies VALUES ('other','x','example.com')", []).unwrap();
        assert!(matches!(plan_the_read(&root), ReadPlan::NobodyHome));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A profile the running browser hides behind its lock is a stranger: it gets its
    /// trip, the page deciding. A readable profile beside it that holds no session is
    /// left alone.
    #[test]
    fn a_hidden_profile_is_a_stranger_beside_a_signed_out_one() {
        let root = std::env::temp_dir().join(format!("swiftcloud-cdp-mixed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in ["Default", "Profile 1"] {
            let network = root.join(name).join("Network");
            std::fs::create_dir_all(&network).unwrap();
            rusqlite::Connection::open(network.join("Cookies"))
                .unwrap()
                .execute("CREATE TABLE cookies (name TEXT, value TEXT, host_key TEXT)", [])
                .unwrap();
        }
        let held = lock_away(&root.join("Default").join("Network").join("Cookies"));
        match plan_the_read(&root) {
            ReadPlan::AtSource(found) => assert_eq!(
                found,
                ["Default".to_string()],
                "the locked Default is tripped; the signed-out Profile 1 is left alone"
            ),
            other => panic!("expected trips at the source, got {other:?}"),
        }
        held.release();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A profile whose database says session (one it may have signed out of long ago)
    /// never shadows the locked one beside it: the locked profile is where the running
    /// browser's live session lives, and only its own trip can tell.
    #[test]
    fn a_proven_profile_does_not_shadow_a_hidden_one() {
        let root = std::env::temp_dir().join(format!("swiftcloud-cdp-shadow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (name, session) in [("Default", false), ("Profile 1", true)] {
            let network = root.join(name).join("Network");
            std::fs::create_dir_all(&network).unwrap();
            let c = rusqlite::Connection::open(network.join("Cookies")).unwrap();
            c.execute("CREATE TABLE cookies (name TEXT, value TEXT, host_key TEXT)", []).unwrap();
            if session {
                c.execute("INSERT INTO cookies VALUES ('oauth_token','x','soundcloud.com')", []).unwrap();
            }
        }
        let held = lock_away(&root.join("Default").join("Network").join("Cookies"));
        match plan_the_read(&root) {
            ReadPlan::AtSource(found) => assert_eq!(
                found,
                ["Default".to_string(), "Profile 1".to_string()],
                "the locked Default is tripped beside the proven Profile 1"
            ),
            other => panic!("expected trips at the source, got {other:?}"),
        }
        held.release();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A browser that hides its cookie databases (the running browser's no-read-sharing
    /// lock: nothing can be opened) is tripped at the source after a close — every
    /// profile a candidate, the trips themselves deciding.
    #[test]
    fn a_browser_that_hides_its_cookies_still_gets_its_trip() {
        let root = std::env::temp_dir().join(format!("swiftcloud-cdp-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let network = root.join("Default").join("Network");
        std::fs::create_dir_all(&network).unwrap();
        let db = network.join("Cookies");
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute("CREATE TABLE cookies (name TEXT, value TEXT, host_key TEXT)", [])
            .unwrap();
        let held = lock_away(&db);
        assert!(matches!(plan_the_read(&root), ReadPlan::AtSource(_)));
        held.release();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The trip's answer is the page whose query carries the code — not any page that
    /// mentions code as a response type.
    #[test]
    fn the_page_the_trip_lands_on_is_the_callback() {
        let pages = json!([
            {"type": "page", "url": "https://secure.soundcloud.com/authorize?client_id=x&response_type=code&state=s"},
            {"type": "page", "url": "https://162.33.178.26:8721/callback?state=s&code=the-code"},
            {"type": "browser", "url": "https://soundcloud.com/"}
        ]);
        assert_eq!(
            callback_in(&pages, Some("s")).as_deref(),
            Some("https://162.33.178.26:8721/callback?state=s&code=the-code")
        );
        // A restored tab holding an earlier trip's answer is not this trip's answer.
        let stale = json!([{"type": "page", "url": "https://162.33.178.26:8721/callback?state=old&code=stale"}]);
        assert!(callback_in(&stale, Some("s")).is_none());
        let waiting = json!([{"type": "page", "url": "https://secure.soundcloud.com/authorize?response_type=code"}]);
        assert!(callback_in(&waiting, None).is_none());
    }
}

#[cfg(test)]
mod live {
    //! Manual probes (`cargo test -p swiftcloud-core live:: -- --ignored --nocapture`):
    //! they talk to this machine's real browsers and print cookie names and domains only.

    use super::*;
    use crate::browser::Locations;

    /// One browser's whole quiet trip, printed step by step, against the real profiles:
    /// the copy, the page, the answer. `SWIFTCLOUD_TRIP_BROWSER=chrome|brave|edge` picks
    /// the browser (Brave unless said).
    #[test]
    #[ignore]
    fn the_whole_trip_of_one_browser() {
        let kind = match std::env::var("SWIFTCLOUD_TRIP_BROWSER").as_deref() {
            Ok("chrome") => BrowserKind::Chrome,
            Ok("edge") => BrowserKind::Edge,
            _ => BrowserKind::Brave,
        };
        let loc = Locations::system();
        let o = crate::auth::OfficialSession::new(crate::test_stores::sync_store());
        let url = o.authorize_url().expect("the authorize url");
        println!("authorize: ok, {} chars", url.len());
        match cookies_and_authorize(kind, &loc, Some(&url)) {
            Ok((cookies, answer)) => {
                println!("trip: ok — {} cookies, answer: {}", cookies.len(), answer.as_deref().unwrap_or("none"));
                for c in &cookies {
                    println!("  {} on {}", c.name, c.domain);
                }
                // Who each session candidate says it is: its shape and, by `/me`, the
                // account — the value itself is never printed.
                for token in crate::browser::session_tokens(&cookies) {
                    let me = crate::api::ApiClient::new(Some(token.clone())).probe_client(&token).get("me", &[]);
                    let who = me
                        .ok()
                        .and_then(|j| serde_json::from_value::<serde_json::Value>(j).ok())
                        .map(|j| format!("id {} ({})", j["id"], j["username"].as_str().unwrap_or("?")));
                    let classic = crate::browser::the_classic_token(&token).is_some();
                    println!(
                        "  candidate: {} chars, classic={classic}, me={}",
                        token.len(),
                        who.unwrap_or_else(|| "refused".into())
                    );
                }
                // The web session as the web app itself sends it: the cookie rides along
                // on api-v2 (the site's own reads), never as a bearer.
                let jar = cookies
                    .iter()
                    .filter(|c| c.domain.contains("soundcloud") || c.domain.contains("sc-"))
                    .map(|c| format!("{}={}", c.name, c.value))
                    .collect::<Vec<_>>()
                    .join("; ");
                for cookie_name in ["sc_session", "_soundcloud_session"] {
                    let Some(c) = cookies.iter().find(|c| c.name == cookie_name) else { continue };
                    let single = format!("{}={}", c.name, c.value);
                    let call = |cookie: &str| {
                        ureq::get("https://api-v2.soundcloud.com/me")
                            .set("Cookie", cookie)
                            .set("Origin", "https://soundcloud.com")
                            .set("Referer", "https://soundcloud.com/")
                            .set(
                                "User-Agent",
                                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Safari/537.36",
                            )
                            .call()
                            .map_err(|e| e.to_string())
                    };
                    match call(&single).or_else(|_| call(&jar)) {
                        Ok(r) => match crate::api::read_json(Ok(r)) {
                            Ok(j) => println!(
                                "  cookie-auth {cookie_name}: id {} ({})",
                                j["id"],
                                j["username"].as_str().unwrap_or("?")
                            ),
                            Err(e) => println!("  cookie-auth {cookie_name}: 200 but {e}"),
                        },
                        Err(e) => println!("  cookie-auth {cookie_name}: {e}"),
                    }
                }
            }
            Err(e) => println!("trip: FAILED — {}", e.describe()),
        }
    }

    /// The app's own try at the site's silent mint: on the real profile, a page goes to
    /// `api-auth.soundcloud.com/oauth/authorize` with the site's client id and
    /// `response_type=token` — if the session cookie is accepted there, the answer's
    /// address carries an api-v2 token, which `/me` then names. Prints shapes and
    /// lengths only; the token itself never does.
    #[test]
    #[ignore]
    fn can_the_app_mint_the_web_token() {
        let kind = BrowserKind::Brave;
        let loc = Locations::system();
        let exe = executable(kind).expect("brave");
        let root = kind.roots(&loc).into_iter().find(|r| r.is_dir()).expect("brave profile");
        close_for_the_read(kind, &exe);
        println!("using the real profile; the browser closed for it");
        let _ = std::fs::remove_file(root.join("DevToolsActivePort"));
        let mut child = Command::new(&exe)
            .arg(format!("--user-data-dir={}", root.display()))
            .arg("--profile-directory=Default")
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--no-startup-window",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let said = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        if let Some(pipe) = child.stderr.take() {
            let said = said.clone();
            let _ = std::thread::Builder::new().name("swiftcloud-mint-stderr".into()).spawn(move || {
                use std::io::BufRead as _;
                for line in std::io::BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                    if let Some(word) = line.split_whitespace().find(|w| w.starts_with("ws://127.0.0.1:")) {
                        let mut said = said.lock().unwrap();
                        if said.is_none() {
                            *said = Some(word.to_string());
                        }
                    }
                }
            });
        }
        let _session = Session { child, browser_ws: None };
        let mut opened = None;
        for _ in 0..1200 {
            if let Some(ws) = said.lock().unwrap().clone() {
                opened = Some(ws);
                break;
            }
            if let Some(url) = std::fs::read_to_string(root.join("DevToolsActivePort")).ok().and_then(|t| {
                let mut l = t.lines();
                let port = l.next()?.parse::<u16>().ok()?;
                Some(format!("ws://127.0.0.1:{port}{}", l.next().unwrap_or("/devtools/browser")))
            }) {
                opened = Some(url);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let ws_url = opened.expect("no socket");
        let port = url::Url::parse(&ws_url).ok().and_then(|u| u.port()).expect("the socket's port");
        use tungstenite::Message;
        let (mut bws, _) = tungstenite::connect(ws_url).unwrap();
        bws.send(Message::text(
            json!({"id": 1, "method": "Target.createTarget", "params": {"url": "about:blank"}}).to_string(),
        ))
        .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let targets: Value = get_json(port, "json/list").expect("json/list");
        let page_ws = targets
            .as_array()
            .and_then(|t| t.iter().find(|t| t["type"] == "page"))
            .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            .expect("a page")
            .to_string();
        let (mut page, _) = tungstenite::connect(page_ws).unwrap();
        // A read timeout: a silent page must not hold the probe past its deadline.
        if let tungstenite::stream::MaybeTlsStream::Plain(s) = page.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        }
        page.send(Message::text(json!({"id": 1, "method": "Network.enable"}).to_string())).unwrap();
        // The site's own client id, and the same address it silently visits.
        let mint = "https://api-auth.soundcloud.com/oauth/authorize?client_id=QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k&response_type=token&redirect_uri=https%3A%2F%2Fsoundcloud.com%2F&scope=non-expiring";
        page.send(Message::text(json!({"id": 1, "method": "Page.navigate", "params": {"url": mint}}).to_string()))
            .unwrap();
        println!("mint: navigating");
        let started = std::time::Instant::now();
        let deadline = started + Duration::from_secs(75);
        let mut printed = std::collections::HashSet::new();
        let mut asked = std::collections::HashSet::new();
        while std::time::Instant::now() < deadline {
            // Every 15 seconds the page is asked where it landed and whether its token
            // reads `/me` — the SPA may take its time deciding.
            let now = started.elapsed().as_secs();
            if now % 15 == 6 && asked.insert(now) {
                let landing = "(() => { const parse = (s) => { if (!s) return []; const body = s.startsWith('#') ? s.slice(1) : s; return [...new URLSearchParams(body)].map(([k, v]) => [k, v.length]); }; return JSON.stringify({at: location.href.slice(0, 100), hash: parse(location.hash), search: parse(location.search), title: document.title}); })()";
                for (id, expression) in [
                    (7usize, landing),
                    (8usize, "(() => { const t = new URLSearchParams(location.hash.slice(1)).get('access_token'); if (!t) return 'no token in the address'; return fetch('https://api-v2.soundcloud.com/me?client_id=QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k',{headers:{Authorization:'Bearer '+t}}).then(r=>r.json()).then(j=>'id '+j.id+' ('+j.username+')').catch(e=>'ERR '+e); })()"),
                ] {
                    page.send(Message::text(
                        json!({"id": id, "method": "Runtime.evaluate", "params": {"expression": expression, "awaitPromise": true, "returnByValue": true}}).to_string(),
                    ))
                    .unwrap();
                }
            }
            let Ok(Message::Text(t)) = page.read() else { continue };
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
            if v["method"] == "Network.requestWillBeSentExtraInfo" {
                let names = v["params"]["associatedCookies"]
                    .as_array()
                    .map(|cs| {
                        cs.iter()
                            .filter(|c| c["blockedReasons"].as_array().map(|b| b.is_empty()).unwrap_or(true))
                            .filter_map(|c| c["cookie"]["name"].as_str())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if !names.is_empty() {
                    println!("  …with cookies: {}", names.join(", "));
                }
            }
            if v["method"] == "Network.requestWillBeSent" {
                let url = v["params"]["request"]["url"].as_str().unwrap_or("");
                if url.contains("api-auth") || url.contains("signin") || url.contains("token") {
                    println!(
                        "  -> {}",
                        url[url.find("//").map(|i| i + 2).unwrap_or(0)..].chars().take(200).collect::<String>()
                    );
                }
            }
            for (id, label) in [(7usize, "landing:"), (8usize, "the token reads /me:")] {
                if v["id"] == id && !printed.contains(&id) {
                    printed.insert(id);
                    println!("  {label} {}", v["result"]["result"]["value"].as_str().unwrap_or("(no answer)"));
                }
            }
        }
    }

    /// The site's mint, watched where it happens: the site's own page is opened in the
    /// browser on the real profile, and its JavaScript is recorded — every api call it
    /// makes and the Authorization it puts on them. If the site signs itself in and
    /// keeps a token, the recorder sees it. Live only:
    /// `cargo test -p swiftcloud-core the_browser_mints_the_web_token_visibly -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn the_browser_mints_the_web_token_visibly() {
        let kind = BrowserKind::Brave;
        let loc = Locations::system();
        let exe = executable(kind).expect("brave");
        let root = kind.roots(&loc).into_iter().find(|r| r.is_dir()).expect("brave profile");
        close_for_the_read(kind, &exe);
        println!("the browser closed; starting it visible on the real profile");
        let _ = std::fs::remove_file(root.join("DevToolsActivePort"));
        let mut child = Command::new(&exe)
            .arg(format!("--user-data-dir={}", root.display()))
            .arg("--profile-directory=Default")
            .args(["--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--no-startup-window"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let said = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        if let Some(pipe) = child.stderr.take() {
            let said = said.clone();
            let _ = std::thread::Builder::new().name("swiftcloud-mint-stderr".into()).spawn(move || {
                use std::io::BufRead as _;
                for line in std::io::BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                    if let Some(word) = line.split_whitespace().find(|w| w.starts_with("ws://127.0.0.1:")) {
                        let mut said = said.lock().unwrap();
                        if said.is_none() {
                            *said = Some(word.to_string());
                        }
                    }
                }
            });
        }
        let _session = Session { child, browser_ws: None };
        let mut opened = None;
        for _ in 0..1200 {
            if let Some(ws) = said.lock().unwrap().clone() {
                opened = Some(ws);
                break;
            }
            if let Some(url) = std::fs::read_to_string(root.join("DevToolsActivePort")).ok().and_then(|t| {
                let mut l = t.lines();
                let port = l.next()?.parse::<u16>().ok()?;
                Some(format!("ws://127.0.0.1:{port}{}", l.next().unwrap_or("/devtools/browser")))
            }) {
                opened = Some(url);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let ws_url = opened.expect("no socket");
        let port = url::Url::parse(&ws_url).ok().and_then(|u| u.port()).expect("the socket's port");
        use tungstenite::Message;
        let (mut bws, _) = tungstenite::connect(&ws_url).unwrap();
        // The page is made before it visits the site, so the recorder is in place before
        // the site's own first calls.
        bws.send(Message::text(
            json!({"id": 1, "method": "Target.createTarget", "params": {"url": "about:blank"}}).to_string(),
        ))
        .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let page_ws = get_json(port, "json/list")
            .ok()
            .and_then(|t| {
                t.as_array()?
                    .iter()
                    .find(|t| t["type"] == "page")
                    .and_then(|t| t["webSocketDebuggerUrl"].as_str().map(str::to_string))
            })
            .expect("no page");
        let (mut page, _) = tungstenite::connect(page_ws).unwrap();
        // A read timeout: a silent page must not hold the probe past its deadline.
        if let tungstenite::stream::MaybeTlsStream::Plain(s) = page.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        }
        page.send(Message::text(json!({"id": 1, "method": "Network.enable"}).to_string())).unwrap();
        // The recorder: the site's own fetch and XHR are watched, and every api call's
        // Authorization is kept. The value stays in the page; only shapes leave it.
        let recorder = "(() => { window.__sc_tokens = new Set(); const grab = (h) => { if (typeof h === 'string' && (h.startsWith('Bearer ') || h.startsWith('OAuth '))) window.__sc_tokens.add(h); }; const orig = window.fetch; if (orig) window.fetch = function (input, init) { try { const url = typeof input === 'string' ? input : (input && input.url) || ''; if (url.includes('api-v2') || url.includes('api.soundcloud')) { const h = (init && init.headers) || (input && input.headers); if (h) { if (h.forEach) h.forEach((v, k) => { if (String(k).toLowerCase() === 'authorization') grab(String(v)); }); else if (h.get) grab(h.get('Authorization')); else for (const k in h) if (String(k).toLowerCase() === 'authorization') grab(h[k]); } } } catch (e) {} return orig.apply(this, arguments); }; const oOpen = XMLHttpRequest.prototype.open; XMLHttpRequest.prototype.open = function (m, u) { try { this.__sc_url = String(u); } catch (e) {} return oOpen.apply(this, arguments); }; const oSet = XMLHttpRequest.prototype.setRequestHeader; XMLHttpRequest.prototype.setRequestHeader = function (k, v) { try { if (String(k).toLowerCase() === 'authorization' && (this.__sc_url || '').includes('api-v2')) grab(String(v)); } catch (e) {} return oSet.apply(this, arguments); }; })()";
        page.send(Message::text(
            json!({"id": 2, "method": "Page.addScriptToEvaluateOnNewDocument", "params": {"source": recorder}})
                .to_string(),
        ))
        .unwrap();
        page.send(Message::text(
            json!({"id": 3, "method": "Page.navigate", "params": {"url": "https://soundcloud.com/"}}).to_string(),
        ))
        .unwrap();
        println!("the site is open; its own calls are watched");
        let started = std::time::Instant::now();
        let mut printed = 0u64;
        let mut seen = std::collections::HashSet::new();
        // The answers worth reading: the site's session mint and its /me.
        let mut wanted: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut pending: Option<String> = None;
        while std::time::Instant::now() < started + Duration::from_secs(90) {
            let Ok(Message::Text(text)) = page.read() else { continue };
            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
            // The site's own calls: where they go (never their headers' values), and
            // which of them carry an Authorization at all.
            if v["method"] == "Network.requestWillBeSent" {
                let url = v["params"]["request"].get("url").and_then(Value::as_str).unwrap_or("");
                if !url.contains("soundcloud") || url.contains("a-v2.sndcdn") {
                    continue;
                }
                let at: String = url.split("//").nth(1).unwrap_or(url).chars().take(90).collect();
                let path = at.split('?').next().unwrap_or(&at).to_string();
                if seen.insert(path.clone()) {
                    let auth = v["params"]["request"]["headers"]
                        .as_object()
                        .and_then(|h| h.iter().find(|(k, _)| k.to_lowercase() == "authorization"))
                        .and_then(|(_, val)| val.as_str())
                        .map(|val| {
                            let (scheme, rest) = val.split_once(' ').unwrap_or((val, ""));
                            format!(" with Authorization: {scheme} {} chars", rest.len())
                        })
                        .unwrap_or_default();
                    println!("  the site calls {path}{auth}");
                }
                let id = v["params"]["requestId"].as_str().unwrap_or("").to_string();
                if url.contains("soundcloud.com/") && !url.contains("api-") && wanted.len() < 40 {
                    wanted.insert(id, path);
                }
                continue;
            }
            if v["method"] == "Network.loadingFinished" {
                let id = v["params"]["requestId"].as_str().unwrap_or("");
                if let Some(path) = wanted.remove(id) {
                    page.send(Message::text(
                        json!({"id": 21, "method": "Network.getResponseBody", "params": {"requestId": id}}).to_string(),
                    ))
                    .unwrap();
                    // The next id-21 answer is this body's; the path is remembered beside it.
                    pending = Some(path);
                    continue;
                }
            }
            if v["id"] == 21 {
                let body = v["result"]["body"].as_str().unwrap_or("");
                let b64 = v["result"]["base64Encoded"].as_bool().unwrap_or(false);
                let body = if b64 { String::new() } else { body.to_string() };
                let path = pending.take().unwrap_or_else(|| "(the body's path)".into());
                let shape = if body.is_empty() {
                    format!("{} chars, base64={b64}", body.len())
                } else {
                    match serde_json::from_str::<Value>(&body) {
                        Ok(j) => format!(
                            "json: {}",
                            j.as_object()
                                .map(|o| o
                                    .iter()
                                    .map(|(k, v)| format!(
                                        "{k}={}",
                                        match v {
                                            Value::String(s) => format!("str({})", s.len()),
                                            Value::Number(n) => n.to_string(),
                                            Value::Bool(b) => b.to_string(),
                                            Value::Null => "null".into(),
                                            other =>
                                                format!("{}…", other.to_string().chars().take(24).collect::<String>()),
                                        }
                                    ))
                                    .collect::<Vec<_>>()
                                    .join(", "))
                                .unwrap_or_default()
                        ),
                        Err(_) => format!(
                            "text({}): {}",
                            body.len(),
                            body.chars().take(40).collect::<String>().replace(|c: char| !c.is_ascii_graphic(), " ")
                        ),
                    }
                };
                println!("  the answer to {path}: {shape}");
                continue;
            }
            // Every ten seconds: what the site has been handed so far.
            let now = started.elapsed().as_secs();
            if now % 10 == 5 && printed != now {
                printed = now;
                page.send(Message::text(json!({"id": 9, "method": "Runtime.evaluate", "params": {"expression": "JSON.stringify([...(window.__sc_tokens||[])].map(t => t.slice(0, 10) + '…' + t.length))", "returnByValue": true}}).to_string())).unwrap();
            }
            if v["id"] == 9 && v["result"]["result"]["value"].is_string() {
                let told = v["result"]["result"]["value"].as_str().unwrap_or("[]").to_string();
                if told != "[]" {
                    println!("({now}s) the site was handed {told}");
                    // The first token asks /me, on the page; only the account is told.
                    let ask = "(() => { const t = [...window.__sc_tokens][0].split(' ').pop(); return fetch('https://api-v2.soundcloud.com/me?client_id=QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k',{headers:{Authorization:'Bearer '+t}}).then(r=>r.json()).then(j=>'id '+j.id+' ('+j.username+')').catch(e=>'ERR '+e); })()";
                    page.send(Message::text(json!({"id": 10, "method": "Runtime.evaluate", "params": {"expression": ask, "awaitPromise": true, "returnByValue": true}}).to_string())).unwrap();
                }
            }
            if v["id"] == 10 {
                println!(
                    "the site's token reads /me: {}",
                    v["result"]["result"]["value"].as_str().unwrap_or("(no answer)")
                );
                return;
            }
        }
        println!("the site never showed a token");
    }

    /// The official api, asked with the app's own connected token for everything the
    /// library sync reads — `me`, the likes, the playlists, the feed — to learn what its
    /// answers look like and whether the sync's parser can read them. The database is
    /// opened as a copy; the token is never printed. Live only:
    /// `cargo test -p swiftcloud-core what_does_the_official_api_answer -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn what_does_the_official_api_answer() {
        let opened = crate::cache::AppDatabase::open(None, false).expect("the app database");
        let official = crate::auth::OfficialSession::new(opened.shared_store());
        let Some(token) = official.pastable_token() else {
            println!("the app has no live official token");
            return;
        };
        println!("official token: live ({} chars)", token.len());
        // The raw call, apart from the client: what the api itself answers a plain
        // Bearer request — and with the app's usual params added.
        let plain = ureq::get("https://api.soundcloud.com/me")
            .set("Authorization", &format!("Bearer {token}"))
            .set("Accept", "application/json")
            .call();
        match plain {
            Ok(r) => println!("plain /me: {} ({} bytes)", r.status(), r.into_string().map(|s| s.len()).unwrap_or(0)),
            Err(e) => println!("plain /me: {e}"),
        }
        for (name, extra) in [
            ("client_id", "?client_id=QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k"),
            ("app_version", "?app_version=1792400581"),
            ("app_locale", "?app_locale=en"),
            ("linked_partitioning", "?linked_partitioning=1"),
            ("limit", "?limit=3"),
        ] {
            let answer = ureq::get(&format!("https://api.soundcloud.com/me{extra}"))
                .set("Authorization", &format!("Bearer {token}"))
                .set("Accept", "application/json")
                .call();
            match answer {
                Ok(r) => {
                    println!("with {name}: {} ({} bytes)", r.status(), r.into_string().map(|s| s.len()).unwrap_or(0))
                }
                Err(e) => println!("with {name}: {e}"),
            }
        }
        let client = crate::api::ApiClient::new(Some(token.clone())).with_base_url(crate::api::OFFICIAL_API);
        let shape = |j: &Value| match j {
            Value::Object(o) => o
                .iter()
                .map(|(k, v)| match v {
                    Value::Array(a) => format!(
                        "{k}: [{} items; first {}]",
                        a.len(),
                        a.first()
                            .map(|f| serde_json::to_string(f).unwrap_or_default().chars().take(100).collect::<String>())
                            .unwrap_or_else(|| "-".into())
                    ),
                    Value::String(s) => format!("{k}: str({})", s.len()),
                    other => format!("{k}: {}", other.to_string().chars().take(60).collect::<String>()),
                })
                .collect::<Vec<_>>()
                .join(", "),
            Value::Array(a) => format!(
                "[{} items; first {}]",
                a.len(),
                a.first()
                    .map(|f| serde_json::to_string(f).unwrap_or_default().chars().take(100).collect::<String>())
                    .unwrap_or_else(|| "-".into())
            ),
            other => other.to_string().chars().take(60).collect(),
        };
        let ask = |name: &str, got: Result<Value>| match got {
            Ok(j) => {
                let page = crate::api::RawPage::from_json(j.clone());
                println!(
                    "{name}: {} | page: {} items, next {}",
                    shape(&j),
                    page.collection.len(),
                    page.next_href.as_deref().map_or("none", |h| &h[..h.len().min(40)])
                );
            }
            Err(e) => println!("{name}: FAILED {e}"),
        };
        ask("me", client.get("me", &[]));
        ask("me/likes/tracks", client.get("me/likes/tracks", &[("limit", "3")]));
        ask("me/playlists", client.get("me/playlists", &[("limit", "3")]));
        ask("me/activities", client.get("me/activities", &[("limit", "3")]));
        // What the sync's own parsers make of these shapes, and the keys an item carries.
        let try_parse = |name: &str, j: Value| {
            let keys = j.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            println!("{name}: keys: {keys}");
        };
        if let Ok(j) = client.get("me", &[]) {
            println!("me as User: {:?}", crate::dto::User::from_json(&j).map(|u| (u.id, u.username.clone())));
        }
        if let Ok(j) = client.get("me/likes/tracks", &[("limit", "3")]) {
            let page = crate::api::RawPage::from_json(j.clone());
            if let Some(first) = page.collection.first() {
                try_parse("like item", first.clone());
                println!(
                    "like item's track.id: {:?} / own id: {:?}",
                    first["track"]["id"].as_i64(),
                    first["id"].as_i64()
                );
                println!(
                    "like item as TrackInfo: {:?}",
                    crate::dto::TrackInfo::from_json(first).map(|t| (t.id(), t.track.title.clone()))
                );
            }
        }
        if let Ok(j) = client.get("me/playlists", &[("limit", "3")]) {
            let page = crate::api::RawPage::from_json(j.clone());
            if let Some(first) = page.collection.first() {
                try_parse("playlist item", first.clone());
                println!("playlist item's tracks: {} items", first["tracks"].as_array().map_or(0, |a| a.len()));
                println!(
                    "playlist as Playlist: {:?}",
                    crate::dto::Playlist::from_json(first).map(|p| (p.id, p.title.clone(), p.tracks.len()))
                );
            }
        }
        // The rest of the sync's paths, as the official api keeps them.
        let uid = 990173761i64;
        ask("users/{uid}/playlists", client.get(&format!("users/{uid}/playlists"), &[("limit", "3")]));
        match client.get(&format!("users/{uid}/playlist_likes"), &[("limit", "3")]) {
            Ok(j) => {
                let page = crate::api::RawPage::from_json(j);
                println!(
                    "users/{{uid}}/playlist_likes: {} items; first as Playlist {:?}",
                    page.collection.len(),
                    page.collection
                        .first()
                        .and_then(|i| crate::dto::Playlist::from_json(&i["playlist"]).map(|p| (p.id, p.title.clone())))
                );
            }
            Err(e) => println!("users/{{uid}}/playlist_likes: FAILED {e}"),
        }
        match client.get("me/playlist_likes", &[("limit", "3")]) {
            Ok(j) => println!("me/playlist_likes: ok ({} chars)", j.to_string().len()),
            Err(e) => println!("me/playlist_likes: FAILED {e}"),
        }
        ask("users/{uid}/followings/ids", client.get(&format!("users/{uid}/followings/ids"), &[("limit", "5")]));
        if let Ok(j) = client.get("tracks", &[("ids", "2017627369,247022526")]) {
            let page = crate::api::RawPage::from_json(j);
            println!(
                "tracks?ids=: {} items; first as TrackInfo {:?}",
                page.collection.len(),
                page.collection
                    .first()
                    .and_then(|t| crate::dto::TrackInfo::from_json(t).map(|t| (t.id(), t.track.title.clone())))
            );
        }
        if let Ok(j) = client.get("tracks/2017627369", &[]) {
            println!(
                "tracks/{{id}} as TrackInfo: {:?}",
                crate::dto::TrackInfo::from_json(&j).map(|t| (t.id(), t.track.title.clone()))
            );
        }
    }

    #[test]
    #[ignore]
    fn what_does_the_copied_profile_report() {
        let kind = BrowserKind::Brave;
        let loc = Locations::system();
        let exe = executable(kind).expect("brave");
        let root = kind.roots(&loc).into_iter().find(|r| r.is_dir()).expect("brave profile");
        let real = std::env::var("SWIFTCLOUD_PROBE_REAL").is_ok();
        let dir = if real { root.clone() } else { std::env::temp_dir().join("swiftcloud-cdp-live") };
        if real {
            println!("using the real profile; closing the browser first");
            close_for_the_read(kind, &exe);
        } else {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let _ = std::fs::copy(root.join("Local State"), dir.join("Local State"));
            let mut copied = 0;
            for profile in std::fs::read_dir(&root).unwrap() {
                let profile = profile.unwrap().path();
                for from in [profile.join("Network/Cookies"), profile.join("Cookies")] {
                    if from.is_file() {
                        std::fs::create_dir_all(dir.join(profile.file_name().unwrap()).join("Network")).unwrap();
                        let to = dir.join(profile.file_name().unwrap()).join("Network/Cookies");
                        if std::fs::copy(&from, &to).is_err() {
                            close_for_the_read(kind, &exe);
                            std::fs::copy(&from, &to).unwrap();
                        }
                        copied += 1;
                    }
                }
            }
            println!("profiles copied: {copied}");
        }
        let child = Command::new(&exe)
            .arg(format!("--user-data-dir={}", dir.display()))
            .args(if real {
                vec![
                    "--headless=new",
                    "--remote-debugging-port=0",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-gpu",
                    "--no-startup-window",
                ]
            } else {
                vec![
                    "--headless=new",
                    "--remote-debugging-port=0",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-gpu",
                    "about:blank",
                ]
            })
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut _session = Session { child, browser_ws: None };
        let mut opened = None;
        for _ in 0..200 {
            if let Some((port, path)) = std::fs::read_to_string(dir.join("DevToolsActivePort")).ok().and_then(|t| {
                let mut l = t.lines();
                let port = l.next()?.parse::<u16>().ok()?;
                Some((port, l.next().unwrap_or("/devtools/browser").to_string()))
            }) {
                opened = Some((port, path));
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let (port, path) = opened.expect("no socket");
        _session.browser_ws = Some(format!("ws://127.0.0.1:{port}{path}"));
        println!("socket: {port} {path}");
        // A page target sees the profile's jar: navigate it to SoundCloud and ask there.
        // A page has to exist (and visit the site) before the profile's cookie jar loads.
        {
            use tungstenite::Message;
            let (mut bws, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}{path}")).unwrap();
            let url = std::env::var("SWIFTCLOUD_PROBE_URL").unwrap_or_else(|_| "https://soundcloud.com/".into());
            bws.send(Message::text(
                json!({"id": 1, "method": "Target.createTarget", "params": {"url": url}}).to_string(),
            ))
            .unwrap();
            loop {
                let Message::Text(t) = bws.read().unwrap() else { continue };
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if v["id"] == 1 {
                    println!("createTarget: {}", v);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(6));
        let targets: Value = get_json(port, "json/list").expect("json/list");
        println!("targets: {}", targets.as_array().map(Vec::len).unwrap_or(0));
        let page_ws = targets
            .as_array()
            .and_then(|t| t.iter().find(|t| t["type"] == "page"))
            .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            .expect("a page")
            .to_string();
        println!("page: {page_ws}");
        use tungstenite::Message;
        let (mut ws, _) = tungstenite::connect(page_ws).unwrap();
        ws.send(Message::text(json!({"id": 1, "method": "Network.enable"}).to_string())).unwrap();
        ws.send(Message::text(
            json!({"id": 2, "method": "Page.navigate", "params": {"url": "https://soundcloud.com/"}}).to_string(),
        ))
        .unwrap();
        std::thread::sleep(Duration::from_secs(6));
        ws.send(Message::text(json!({"id": 3, "method": "Network.getCookies", "params": {"urls": ["https://soundcloud.com/", "https://secure.soundcloud.com/"]}}).to_string())).unwrap();
        let (mut aws, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}{path}")).unwrap();
        aws.send(Message::text(json!({"id": 4, "method": "Storage.getCookies"}).to_string())).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let Message::Text(t) = ws.read().unwrap() else { continue };
            if std::time::Instant::now() > deadline {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
            if v["id"] != 3 {
                continue;
            }
            if v["error"].as_str().is_some() {
                println!("page cookies: error {}", v["error"]);
                break;
            }
            let list = v["result"]["cookies"].as_array().cloned().unwrap_or_default();
            println!("page cookies: {}", list.len());
            for c in list.iter().take(40) {
                println!(
                    "  {} {} {} ({} bytes)",
                    c["domain"].as_str().unwrap_or("?"),
                    c["name"].as_str().unwrap_or("?"),
                    c["path"].as_str().unwrap_or("/"),
                    c["value"].as_str().map(str::len).unwrap_or(0)
                );
            }
            break;
        }
        loop {
            let Message::Text(t) = aws.read().unwrap() else { continue };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["id"] != 4 {
                continue;
            }
            let list = v["result"]["cookies"].as_array().cloned().unwrap_or_default();
            println!("browser-level cookies: {}", list.len());
            let session =
                list.iter().find(|c| c["name"] == "sc_session").and_then(|c| c["value"].as_str()).map(str::to_string);
            drop(aws);
            if let Some(session) = session {
                println!("sc_session present ({} bytes); asking the real authorize page...", session.len());
                let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).redirects(0).build();
                let config: Value = serde_json::from_str(
                    &agent.get("https://162.33.178.26:8721/nativecloud/config").call().unwrap().into_string().unwrap(),
                )
                .unwrap();
                println!(
                    "broker config: client_id {} redirect {}",
                    config["client_id"].as_str().unwrap_or("?"),
                    config["redirect_uri"].as_str().unwrap_or("?")
                );
                let url = format!(
                    "{}?client_id={}&redirect_uri={}&response_type=code&state=probe123",
                    "https://secure.soundcloud.com/authorize",
                    urlencode(config["client_id"].as_str().unwrap_or("")),
                    urlencode(config["redirect_uri"].as_str().unwrap_or(""))
                );
                let answer = agent.get(&url).set("Cookie", &format!("sc_session={session}")).set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36").call();
                match answer {
                    Ok(r) => {
                        println!(
                            "authorize: {} location: {:?}",
                            r.status(),
                            r.header("location").map(|l| l.split('?').next().unwrap_or(l).to_string())
                        );
                        if let Some(loc) = r.header("location") {
                            println!(
                                "location query keys: {:?}",
                                url::Url::parse(loc)
                                    .map(|u| u.query_pairs().map(|(k, _)| k.into_owned()).collect::<Vec<_>>())
                                    .unwrap_or_default()
                            );
                        }
                        let body = r.into_string().unwrap_or_default();
                        println!(
                            "body {} bytes; form={} password={} datadome={}",
                            body.len(),
                            body.contains("<form"),
                            body.contains("password"),
                            body.to_lowercase().contains("datadome")
                        );
                        let text = body.to_lowercase();
                        for w in ["allow", "authorize", "continue", "sign in", "connect"] {
                            println!("  contains {w}: {}", text.contains(w));
                        }
                        if let Some(at) = body.find("<form") {
                            println!("form: {}", &body[at..at.min(body.len()).min(at + 200)]);
                        }
                        if let Some((action, fields)) = crate::auth::consent_form(&body) {
                            println!("consent form action: {action} fields: {fields:?}");
                            let base = url::Url::parse("https://secure.soundcloud.com/").unwrap();
                            let target = base.join(&action).unwrap();
                            let mut form = url::form_urlencoded::Serializer::new(String::new());
                            for (k, v) in &fields {
                                form.append_pair(k, v);
                            }
                            let body = form.finish().to_string();
                            let posted = agent.post(target.as_str()).set("Cookie", &format!("sc_session={session}")).set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36").set("Content-Type", "application/x-www-form-urlencoded").send_bytes(body.as_bytes());
                            match posted {
                                Ok(pr) => {
                                    println!(
                                        "posted: {} location: {:?}",
                                        pr.status(),
                                        pr.header("location").map(|l| l.split('?').next().unwrap_or(l).to_string())
                                    );
                                    if let Some(loc) = pr.header("location") {
                                        println!(
                                            "posted query keys: {:?}",
                                            url::Url::parse(loc)
                                                .map(|u| u
                                                    .query_pairs()
                                                    .map(|(k, _)| k.into_owned())
                                                    .collect::<Vec<_>>())
                                                .unwrap_or_default()
                                        );
                                    }
                                }
                                Err(e) => println!("posted: {e}"),
                            }
                        }
                    }
                    Err(e) => println!("authorize: {e}"),
                }
                let me = agent
                    .get("https://api-v2.soundcloud.com/me")
                    .set("Cookie", &format!("sc_session={session}"))
                    .set("User-Agent", "SwiftCloud/0.2")
                    .call();
                println!("api-v2 me with sc_session: {:?}", me.map(|r| r.status()));
            } else {
                println!("no sc_session in the jar");
            }
            break;
        }
    }

    /// What the authorize page actually shows this machine's signed-in profile: its
    /// title and its controls, nothing else (never the page's URL or its query).
    #[test]
    #[ignore]
    fn what_does_the_authorize_page_show() {
        let kind = BrowserKind::Brave;
        let loc = Locations::system();
        let exe = executable(kind).expect("brave");
        let root = kind.roots(&loc).into_iter().find(|r| r.is_dir()).expect("brave profile");
        close_for_the_read(kind, &exe);
        let _ = std::fs::remove_file(root.join("DevToolsActivePort"));
        let child = Command::new(&exe)
            .arg(format!("--user-data-dir={}", root.display()))
            .arg("--profile-directory=Default")
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--no-startup-window",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut session = Session { child, browser_ws: None };
        let mut opened = None;
        for _ in 0..400 {
            if let Some((port, path)) = std::fs::read_to_string(root.join("DevToolsActivePort")).ok().and_then(|t| {
                let mut l = t.lines();
                let port = l.next()?.parse::<u16>().ok()?;
                Some((port, l.next().unwrap_or("/devtools/browser").to_string()))
            }) {
                opened = Some((port, path));
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let (port, path) = opened.expect("no socket");
        session.browser_ws = Some(format!("ws://127.0.0.1:{port}{path}"));
        let _ = ask(
            &format!("ws://127.0.0.1:{port}{path}"),
            json!({"id": 1, "method": "Target.createTarget", "params": {"url": "https://soundcloud.com/"}}),
        );
        std::thread::sleep(Duration::from_secs(6));
        let page = loop {
            if let Ok(targets) = get_json(port, "json/list") {
                if let Some(p) = targets.as_array().and_then(|ts| {
                    ts.iter()
                        .find(|t| {
                            t["type"] == "page" && t["url"].as_str().is_some_and(|u| u.contains("soundcloud.com"))
                        })
                        .and_then(|t| t["webSocketDebuggerUrl"].as_str().map(str::to_string))
                }) {
                    break p;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        };
        let cfg: Value = serde_json::from_str(
            &ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(10))
                .build()
                .get("https://162.33.178.26:8721/nativecloud/config")
                .call()
                .unwrap()
                .into_string()
                .unwrap(),
        )
        .unwrap();
        let url = format!(
            "https://secure.soundcloud.com/authorize?client_id={}&redirect_uri={}&response_type=code&state=probe789",
            urlencode(cfg["client_id"].as_str().unwrap_or("")),
            urlencode(cfg["redirect_uri"].as_str().unwrap_or(""))
        );
        let _ = navigate(&page, &url);
        std::thread::sleep(Duration::from_secs(10));
        let script = "(document.title||'no title')+' || '+Array.from(document.querySelectorAll('input,button')).map(function(e){return (e.tagName)+((e.type&&e.type!='')?(':'+e.type):'')+':'+((e.textContent||e.value||'').trim().slice(0,24))}).slice(0,12).join(' ~ ')+' || forms:'+document.forms.length+' pw:'+!!document.querySelector('input[type=password]')+' email:'+!!document.querySelector('input[type=email]')";
        println!("the page: {:?}", evaluate(&page, script));
        let press = "(function(){var b=Array.from(document.querySelectorAll('button')).find(function(x){return /allow|connect|approve|accept/i.test(x.textContent||'')});if(b){b.click();return 'pressed '+b.textContent.trim()}return 'nothing'})()";
        println!("the press: {:?}", evaluate(&page, press));
        std::thread::sleep(Duration::from_secs(8));
        if let Ok(targets) = get_json(port, "json/list") {
            let stops = targets
                .as_array()
                .map(|ts| {
                    ts.iter()
                        .filter(|t| t["type"] == "page")
                        .filter_map(|t| t["url"].as_str())
                        .map(|u| {
                            let parsed = url::Url::parse(u).ok();
                            let code = parsed
                                .as_ref()
                                .and_then(|p| p.query())
                                .map(|q| url::form_urlencoded::parse(q.as_bytes()).any(|(k, _)| k == "code"))
                                .unwrap_or(false);
                            format!(
                                "{}{} code={}",
                                parsed.as_ref().and_then(|p| p.host_str()).unwrap_or("?"),
                                parsed.as_ref().map(|p| p.path()).unwrap_or(""),
                                code
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            println!("after the press, the pages: {:?}", stops);
        }
        drop(session);
    }

    fn urlencode(s: &str) -> String {
        url::form_urlencoded::Serializer::new(String::new()).append_pair("x", s).finish()["x=".len()..].to_string()
    }

    /// The bot-protection read, seen once for real: a window opens on a throwaway
    /// profile, SoundCloud loads, and the page's client_id comes home. Live only:
    /// `cargo test -p swiftcloud-core a_window_reads_the_pages_client_id -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_window_reads_the_pages_client_id() {
        let loc = Locations::system();
        let kind = BrowserKind::Brave;
        let id = scrape_client_id_visibly(kind, &loc).expect("the window's read");
        println!("the page said its id is {id} ({} chars)", id.len());
        assert_eq!(id.len(), 32);
    }
}
