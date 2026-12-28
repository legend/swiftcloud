//! Authorization, client side (CoreKit `Auth/OfficialAPI.swift`, the refresh part of
//! `Auth/SessionStore.swift`).
//!
//! Two credentials exist:
//!
//! * The soundcloud.com **session token** reads api-v2 (`ApiClient`). Imported or
//!   pasted ones carry no refresh token; PKCE logins do, and [`SessionRefresher`]
//!   renews them on a 401 through `secure.soundcloud.com/oauth/token`. A token alone
//!   (pasted, imported, or read from a browser's cookies) is enough for everything the
//!   app reads — the web session it came from never has to be touched again.
//! * The **official API** authorization (api.soundcloud.com) makes every write: api-v2
//!   refuses writes from non-browser clients (DataDome). [`OfficialSession`] signs in
//!   through the SwiftCloud auth broker (`server/nativecloud-auth/server.py`), which
//!   holds the shared app's client secret: this side makes the PKCE pair and keeps the
//!   verifier (an intercepted code is useless alone), opens
//!   `secure.soundcloud.com/authorize` with state `nc.<random>` so the VPS routes the
//!   callback here, then trades `{code, code_verifier}` at `POST <broker>/token` and
//!   later `{refresh_token}` at `POST <broker>/refresh`. Refresh tokens rotate on every
//!   use, so one refresh outside the app signs the app out of the official API. This is
//!   the one step that needs the browser: SoundCloud only hands out the code to a page
//!   the user's own session opened (and its DataDome only waves a real browser through),
//!   so the quiet sign-in has the browser make the trip itself.
//!
//! Tokens are stored per account in the store's kv as `official.token.<userID>`, in
//! the Swift app's JSON layout (so a shared database keeps working), and never appear
//! in logs, errors or `Debug` output.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::{read_json, ApiClient, Method, USER_AGENT};
use crate::dto::urn;
use crate::error::{Error, Result};
use crate::sync_store::{now_secs, SyncStore};

pub const OFFICIAL_API: &str = "https://api.soundcloud.com/";
pub const AUTHORIZE_URL: &str = "https://secure.soundcloud.com/authorize";
/// The api-v2 session's token endpoint (PKCE logins and their refresh grant).
pub const SESSION_TOKEN_URL: &str = "https://secure.soundcloud.com/oauth/token";
/// The broker on the VPS (same default as the Mac app; `SWIFTCLOUD_AUTH_BROKER` overrides).
pub const DEFAULT_BROKER: &str = "https://162.33.178.26:8721/nativecloud/";
/// Where the broker's callback page hands the code back to the app.
pub const APP_CALLBACK: &str = "swiftcloud://oauth/callback";

/// Seconds between the Unix epoch and Foundation's reference date (2001-01-01), which
/// Swift's `JSONEncoder` uses for `Date`.
const REFERENCE_DATE_OFFSET: f64 = 978_307_200.0;
/// A sign-in link stays valid this long (Swift: 900 s).
const PENDING_TTL: Duration = Duration::from_secs(900);
/// The headless sign-in asks SoundCloud's web pages for a code, and arrives as a browser.
pub(crate) const MINT_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// PKCE pair (S256).
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Self {
        Self::from_verifier(base64url(&random_bytes::<32>()))
    }

    pub fn from_verifier(verifier: String) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        Self { challenge: base64url(digest.as_ref()), verifier }
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Pkce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pkce { .. }")
    }
}

pub fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom;
    let mut b = [0u8; N];
    ring::rand::SystemRandom::new().fill(&mut b).expect("system randomness");
    b
}

/// The stored official token (Swift `OfficialSession.StoredToken`, same JSON keys).
#[derive(Clone, Serialize, Deserialize)]
struct StoredToken {
    access: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh: Option<String>,
    /// Foundation reference-date seconds (Swift `Date` default encoding).
    #[serde(rename = "expiresAt")]
    expires_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(rename = "userURN", default, skip_serializing_if = "Option::is_none")]
    user_urn: Option<String>,
}

impl StoredToken {
    fn expired(&self) -> bool {
        self.expires_at + REFERENCE_DATE_OFFSET <= now_secs() as f64
    }

    fn user_id(&self) -> Option<i64> {
        self.user_urn.as_deref().and_then(urn::numeric)
    }
}

pub fn storage_key(id: i64) -> String {
    format!("official.token.{id}")
}

/// Why a sign-in callback didn't connect (the copy Swift shows as `lastError`).
#[derive(Debug, Clone)]
pub enum CallbackError {
    /// No sign-in is pending, or the one waiting is older than 15 minutes. (A state that
    /// doesn't match the waiting one is forgiven while it is live: the code can only be
    /// redeemed with that sign-in's own PKCE verifier.)
    Expired,
    /// The user declined on SoundCloud's page.
    Denied,
    /// SoundCloud reported another error code.
    Failed(String),
    NoCode,
    /// The headless sign-in couldn't get an answer: the browser session wasn't accepted,
    /// or the page is one only a real browser can pass (a DataDome check). The visible
    /// sign-in — which knows how to be a browser — takes over.
    NeedsBrowser,
    /// The broker exchange failed.
    Exchange(Error),
}

impl fmt::Display for CallbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired => f.write_str("That sign-in link expired. Try connecting again."),
            Self::Denied => f.write_str("SoundCloud access wasn't granted."),
            Self::Failed(code) => write!(f, "SoundCloud sign-in failed ({code})."),
            Self::NoCode => f.write_str("No sign-in code came back."),
            Self::NeedsBrowser => f.write_str("SoundCloud wants a browser for this one."),
            Self::Exchange(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CallbackError {}

#[derive(Clone)]
struct Pending {
    state: String,
    verifier: String,
    started: Instant,
}

#[derive(Default)]
struct State {
    token: Option<StoredToken>,
    account: Option<i64>,
    pending: Option<Pending>,
}

/// The official API authorization for the active account, and the client for
/// api.soundcloud.com. Thread-safe; share behind an `Arc`.
pub struct OfficialSession {
    agent: ureq::Agent,
    store: Arc<dyn SyncStore>,
    broker: String,
    api_base: String,
    authorize_url: String,
    state: Mutex<State>,
    /// Held while a refresh runs, so concurrent callers share one refresh (a second
    /// refresh would spend the rotated token).
    refreshing: Mutex<()>,
    /// false: an expired token isn't refreshed (`without_refresh`).
    may_refresh: bool,
}

impl fmt::Debug for OfficialSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OfficialSession").field("connected", &self.is_connected()).finish()
    }
}

impl OfficialSession {
    pub fn new(store: Arc<dyn SyncStore>) -> Self {
        let broker = std::env::var("SWIFTCLOUD_AUTH_BROKER").ok().filter(|s| !s.is_empty());
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .user_agent(USER_AGENT)
            .build();
        let s = Self {
            agent,
            store,
            broker: slash(broker.as_deref().unwrap_or(DEFAULT_BROKER)),
            api_base: OFFICIAL_API.to_string(),
            authorize_url: AUTHORIZE_URL.to_string(),
            state: Mutex::new(State::default()),
            refreshing: Mutex::new(()),
            may_refresh: true,
        };
        s.migrate_legacy_token();
        s
    }

    pub fn with_broker(mut self, url: &str) -> Self {
        self.broker = slash(url);
        self
    }

    pub fn with_api_base(mut self, url: &str) -> Self {
        self.api_base = slash(url);
        self
    }

    /// Where the official api lives (the mock's in tests).
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// The sign-in broker this session uses (the default, the environment's or a mock's).
    pub fn broker(&self) -> &str {
        &self.broker
    }

    /// Never refresh: an expired token reads as not connected. For runs on a copy of the
    /// database: refresh tokens rotate on use, so a refresh saved only in the copy would
    /// leave the real library holding a spent token, signed out of the official API.
    pub fn without_refresh(mut self) -> Self {
        self.may_refresh = false;
        self
    }

    pub fn with_authorize_url(mut self, url: &str) -> Self {
        self.authorize_url = url.to_string();
        self
    }

    /// v0.3 kept one app-global token; it moves under the account it belongs to.
    fn migrate_legacy_token(&self) {
        let Some(raw) = self.store.value("official.token") else { return };
        self.store.delete_value("official.token");
        if let Some(id) = serde_json::from_str::<StoredToken>(&raw).ok().and_then(|t| t.user_id()) {
            if self.store.value(&storage_key(id)).is_none() {
                self.store.set_value(&storage_key(id), &raw);
            }
        }
    }

    /// Point the session at an account (sign-in, switch, sign-out) and load its token.
    /// Returns true when the token has no identity yet (an authorization interrupted
    /// before `GET /me`): call [`Self::load_identity`] to heal it, as Swift does.
    pub fn set_active_account(&self, id: Option<i64>) -> bool {
        let mut st = self.state.lock().unwrap();
        // Same account and its own (or a not-yet-named) token in hand: nothing to load. A
        // token of another account (an added account's authorization that didn't switch)
        // gives way to this account's own.
        let foreign = st.token.as_ref().and_then(StoredToken::user_id).is_some_and(|owner| Some(owner) != id);
        if st.account == id && !foreign {
            return false;
        }
        *st = State { account: id, ..State::default() };
        st.token = id.and_then(|id| self.store.value(&storage_key(id))).and_then(|raw| serde_json::from_str(&raw).ok());
        st.token.as_ref().is_some_and(|t| t.user_urn.is_none())
    }

    /// Connected for the active account (writes act as the user who is signed in,
    /// never as a previously connected one).
    pub fn is_connected(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.token.as_ref().is_some_and(|t| t.user_id() == st.account)
    }

    pub fn connected_username(&self) -> Option<String> {
        self.is_connected()
            .then(|| self.state.lock().unwrap().token.as_ref().and_then(|t| t.username.clone()))
            .flatten()
    }

    pub fn connected_user_urn(&self) -> Option<String> {
        self.is_connected()
            .then(|| self.state.lock().unwrap().token.as_ref().and_then(|t| t.user_urn.clone()))
            .flatten()
    }

    /// Identity of the stored token even if it belongs to another account.
    pub fn stored_username(&self) -> Option<String> {
        self.state.lock().unwrap().token.as_ref().and_then(|t| t.username.clone())
    }

    /// The user id of the stored token, even before it is the active account's (a minted
    /// or browser-connected token is named by its `load_identity`).
    pub fn stored_user_id(&self) -> Option<i64> {
        self.state.lock().unwrap().token.as_ref().and_then(StoredToken::user_id)
    }

    /// The connection's own api token, alive (refreshed through the broker when it has
    /// expired): the same kind of token the paste field takes, so the library can read
    /// with it when the browser's jar holds no session of its own. The app that hasn't
    /// chosen an account yet (a fresh official sign-in whose library session never
    /// landed) is pointed at the connection's own remembered account — the only one a
    /// browser sign-in could have landed anyway. A connection whose refresh the broker
    /// refuses (signed out, spent) leaves the ladder to the visible sign-in.
    pub fn pastable_token(&self) -> Option<String> {
        {
            let st = self.state.lock().unwrap();
            let dormant = st.account.is_none() && st.token.is_none();
            drop(st);
            if dormant {
                let own = crate::session::accounts(&*self.store)
                    .into_iter()
                    .find(|a| self.store.value(&storage_key(a.id)).is_some())
                    .map(|a| a.id);
                if own.is_some() {
                    self.set_active_account(own);
                }
            }
        }
        let same = {
            let st = self.state.lock().unwrap();
            match (st.account, st.token.as_ref().and_then(StoredToken::user_id)) {
                (None, Some(_)) => true,
                (Some(a), id) => id == Some(a),
                (None, None) => false,
            }
        };
        same.then(|| self.access_token(false).ok()).flatten()
    }

    // MARK: Sign-in

    /// The authorize URL to open in the browser: the broker's public client_id and
    /// redirect URI, our PKCE challenge and an `nc.` state.
    pub fn authorize_url(&self) -> Result<String> {
        let config = read_json(self.agent.get(&format!("{}config", self.broker)).call())
            .map_err(|_| Error::Transport("SwiftCloud's sign-in server isn't reachable right now".into()))?;
        let (Some(client_id), Some(redirect)) = (config["client_id"].as_str(), config["redirect_uri"].as_str()) else {
            return Err(Error::Decoding("auth broker config".into()));
        };
        let pkce = Pkce::new();
        // "nc." routes the callback to the broker (nginx, beside scbot's own states); "sc-"
        // tells the broker to hand it back through swiftcloud:// (the classic app's states
        // don't have it and keep nativecloud://).
        let state = format!("nc.sc-{}", base64url(&random_bytes::<24>()));
        let mut url = url::Url::parse(&self.authorize_url).map_err(|e| Error::Decoding(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state);
        self.state.lock().unwrap().pending = Some(Pending { state, verifier: pkce.verifier, started: Instant::now() });
        Ok(url.into())
    }

    /// Handle `swiftcloud://oauth/callback?state=…&code=…` from the broker page:
    /// exchange the code at the broker, store the token, load its identity.
    pub fn handle_callback(&self, callback: &str) -> std::result::Result<(), CallbackError> {
        let url = url::Url::parse(callback).map_err(|_| CallbackError::NoCode)?;
        let q = |n: &str| url.query_pairs().find(|(k, _)| k == n).map(|(_, v)| v.into_owned());
        let state = q("state");
        let (pending, matched) = {
            let mut st = self.state.lock().unwrap();
            match st.pending.as_ref() {
                Some(p) if Some(&p.state) == state.as_ref() && p.started.elapsed() < PENDING_TTL => {
                    (st.pending.take().expect("pending"), true)
                }
                // The state didn't match the one waiting (a second Continue replaced it, an
                // old tab answered late, the broker lost it). The code is only redeemable
                // with this pending's verifier — the challenge never left the app — so a
                // callback that doesn't name it can still only complete this sign-in: take
                // it at its word and try. The pending stays until the exchange succeeds, so
                // the tab that does match can still finish.
                Some(p) if p.started.elapsed() < PENDING_TTL => {
                    crate::diag!("sign-in: a callback came back with another state than the one waiting");
                    (p.clone(), false)
                }
                Some(_) | None => return Err(CallbackError::Expired),
            }
        };
        if let Some(error) = q("error") {
            return Err(if error == "access_denied" { CallbackError::Denied } else { CallbackError::Failed(error) });
        }
        let code = q("code").ok_or(CallbackError::NoCode)?;
        let j = self.broker_post("token", &json!({"code": code, "code_verifier": pending.verifier})).map_err(|e| {
            // The blind try over a mismatched state lost (the code belonged to another
            // verifier — the broker answers invalid_grant). That tab was stale: say so
            // instead of an exchange failure, so the window doesn't toast a 400 for a
            // flow that already finished or is about to land right.
            if !matched {
                crate::diag!("sign-in: the mismatched callback wouldn't exchange ({e}) — it was stale");
                CallbackError::Expired
            } else {
                CallbackError::Exchange(e)
            }
        })?;
        self.adopt_grant(&j).map_err(CallbackError::Exchange)?;
        self.state.lock().unwrap().pending = None;
        Ok(())
    }

    /// Mint the official session from a signed-in browser's cookies, without opening
    /// anything: ask SoundCloud's authorize page for a code with the cookies attached. An
    /// already-approved app is answered with the redirect at once, whose query is exactly
    /// the callback the browser flow ends with — [`Self::handle_callback`] finishes it. A
    /// first-time approval shows the consent page instead, which is submitted the way the
    /// browser would. Anything that needs a real browser (a DataDome check, a page this
    /// doesn't recognize) is [`CallbackError::NeedsBrowser`]: the visible sign-in takes
    /// over. The cookies travel to SoundCloud only, over https, and are never logged.
    pub fn mint(&self, cookies: &str) -> std::result::Result<(), CallbackError> {
        let authorize = self.authorize_url().map_err(CallbackError::Exchange)?;
        // The answer is the interesting part: nothing is followed automatically, every hop
        // is looked at, because the code arrives on the first one. The hop budget is small:
        // this walk is the jar's best-effort head start — bot protection in a questioning
        // mood holds a hop for as long as it likes, and the visible browser read (which
        // the user is waiting for) must not stand behind it.
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).redirects(0).build();
        let mut url = authorize;
        for _ in 0..4 {
            let ask = |u: &url::Url| {
                agent.get(u.as_str()).set("Cookie", cookies).set("User-Agent", MINT_UA).call().map_err(|e| {
                    crate::diag!("sign-in: the headless ask to {} failed: {e}", host_of(u));
                    CallbackError::NeedsBrowser
                })
            };
            let resp = ask(&url::Url::parse(&url).map_err(|_| CallbackError::NeedsBrowser)?)?;
            match resp.status() {
                300..=399 => {
                    let Some(loc) = resp.header("location").map(str::to_string) else {
                        return Err(CallbackError::NeedsBrowser);
                    };
                    let base = url::Url::parse(&url).map_err(|_| CallbackError::NeedsBrowser)?;
                    let loc = base.join(&loc).map_err(|_| CallbackError::NeedsBrowser)?;
                    if loc.query_pairs().any(|(k, _)| k == "code" || k == "error") {
                        return self.handle_callback(loc.as_str());
                    }
                    if !loc.host_str().is_some_and(|h| h.ends_with("soundcloud.com")) {
                        crate::diag!("sign-in: the headless ask was redirected off SoundCloud");
                        return Err(CallbackError::NeedsBrowser);
                    }
                    url = loc.into();
                }
                200 => {
                    let page = resp.into_string().map_err(|_| CallbackError::NeedsBrowser)?;
                    let Some((action, fields)) = consent_form(&page) else {
                        // A logged-out browser still carries an oauth_token cookie (an
                        // anonymous one, a third the length of a signed-in session's), so
                        // its presence says nothing. The page is the check: an answer with
                        // a password field means no active SoundCloud session here.
                        if page.contains("type=\"password\"") {
                            crate::diag!("sign-in: no active SoundCloud session in this browser (the authorize page asks for a password)");
                        } else {
                            // The page's shape, not its contents: what stood between us and
                            // a form, without logging anything the page carried.
                            crate::diag!(
                                "sign-in: the authorize page has nothing to submit headlessly ({} bytes, form={}, datadome={}, login={})",
                                page.len(),
                                page.contains("<form"),
                                page.to_ascii_lowercase().contains("datadome"),
                                page.to_ascii_lowercase().contains("sign in")
                            );
                        }
                        return Err(CallbackError::NeedsBrowser);
                    };
                    let base = url::Url::parse(&url).map_err(|_| CallbackError::NeedsBrowser)?;
                    let target = base.join(&action).map_err(|_| CallbackError::NeedsBrowser)?;
                    let mut body = url::form_urlencoded::Serializer::new(String::new());
                    for (k, v) in &fields {
                        body.append_pair(k, v);
                    }
                    let body = body.finish();
                    let host = host_of(&target).to_string();
                    let resp = agent
                        .post(target.as_str())
                        .set("Cookie", cookies)
                        .set("User-Agent", MINT_UA)
                        .set("Content-Type", "application/x-www-form-urlencoded")
                        .send_bytes(body.as_bytes())
                        .map_err(|e| {
                            crate::diag!("sign-in: the headless consent submit to {host} failed: {e}");
                            CallbackError::NeedsBrowser
                        })?;
                    // The approved form answers with the redirect carrying the code; the
                    // page again means something it didn't like — let the browser try.
                    let Some(loc) = ((300..=399).contains(&resp.status()))
                        .then(|| resp.header("location").map(str::to_string))
                        .flatten()
                    else {
                        crate::diag!("sign-in: the headless consent submit wasn't answered with a redirect");
                        return Err(CallbackError::NeedsBrowser);
                    };
                    let loc = base.join(&loc).map_err(|_| CallbackError::NeedsBrowser)?;
                    return self.handle_callback(loc.as_str());
                }
                status => {
                    crate::diag!("sign-in: the authorize page answered {status} headlessly");
                    return Err(CallbackError::NeedsBrowser);
                }
            }
        }
        crate::diag!("sign-in: the headless ask kept redirecting within SoundCloud");
        Err(CallbackError::NeedsBrowser)
    }

    /// Forget the active account's official token.
    pub fn disconnect(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(id) = st.token.as_ref().and_then(StoredToken::user_id).or(st.account) {
            self.store.delete_value(&storage_key(id));
        }
        st.token = None;
        st.pending = None;
    }

    /// A new authorization (the callback's exchange). Whose it is isn't known until the
    /// official `/me` answers, and until then it stays out of the active account's slot:
    /// adding an account authorizes *another* one, and the active account's own
    /// connection would be overwritten by it (then deleted when the identity moved it).
    fn adopt_grant(&self, j: &Value) -> Result<()> {
        let access = j["access_token"].as_str().ok_or_else(|| Error::Decoding("no access_token".into()))?;
        let expires_in = j["expires_in"].as_f64().unwrap_or(3600.0);
        self.state.lock().unwrap().token = Some(StoredToken {
            access: access.to_string(),
            refresh: j["refresh_token"].as_str().map(str::to_string),
            expires_at: now_secs() as f64 + expires_in - 60.0 - REFERENCE_DATE_OFFSET,
            username: None,
            user_urn: None,
        });
        self.load_identity();
        Ok(())
    }

    /// A refresh of the token in hand: same account, so its identity carries over.
    fn store_grant(&self, j: &Value) -> Result<()> {
        let access = j["access_token"].as_str().ok_or_else(|| Error::Decoding("no access_token".into()))?;
        let expires_in = j["expires_in"].as_f64().unwrap_or(3600.0);
        let mut st = self.state.lock().unwrap();
        let old = st.token.take();
        st.token = Some(StoredToken {
            access: access.to_string(),
            refresh: j["refresh_token"]
                .as_str()
                .map(str::to_string)
                .or_else(|| old.as_ref().and_then(|t| t.refresh.clone())),
            expires_at: now_secs() as f64 + expires_in - 60.0 - REFERENCE_DATE_OFFSET,
            username: old.as_ref().and_then(|t| t.username.clone()),
            user_urn: old.as_ref().and_then(|t| t.user_urn.clone()),
        });
        self.save(&st);
        Ok(())
    }

    fn save(&self, st: &State) {
        let key = st.token.as_ref().and_then(StoredToken::user_id).or(st.account).map(storage_key);
        match (&st.token, key) {
            (Some(t), Some(key)) => self.store.set_value(&key, &serde_json::to_string(t).expect("json")),
            // No identity and no account yet: keep it in memory until `load_identity`.
            (Some(_), None) => {}
            (None, Some(key)) => self.store.delete_value(&key),
            (None, None) => {}
        }
    }

    /// `GET /me` on the official API names the token's account (a few tries: right
    /// after connecting this is the token's first call). The token then moves to that
    /// account's slot.
    pub fn load_identity(&self) {
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(600));
            }
            let Ok(me) = self.request(Method::Get, "me", None) else { continue };
            let mut st = self.state.lock().unwrap();
            let old_key = st.token.as_ref().and_then(StoredToken::user_id).or(st.account).map(storage_key);
            if let Some(t) = st.token.as_mut() {
                t.username = me["username"].as_str().map(str::to_string);
                t.user_urn = me["urn"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| crate::api::int_coerced(&me["id"]).map(urn::user));
            }
            let new_key = st.token.as_ref().and_then(StoredToken::user_id).map(storage_key);
            // Only the slot holding this very token moves: a just-authorized one isn't in
            // any slot yet, and the active account's slot then holds that account's own.
            if let (Some(old), Some(t)) = (old_key.filter(|k| Some(k) != new_key.as_ref()), st.token.as_ref()) {
                let holds_it = self
                    .store
                    .value(&old)
                    .and_then(|raw| serde_json::from_str::<StoredToken>(&raw).ok())
                    .is_some_and(|stored| stored.access == t.access);
                if holds_it {
                    self.store.delete_value(&old);
                }
            }
            self.save(&st);
            return;
        }
    }

    // MARK: Tokens

    /// A non-expired access token for the active account, refreshed through the broker
    /// when needed. A token without identity yet (just authorized) passes: the next
    /// call is `load_identity`, which claims it.
    /// The session's access token, refreshing it first when it has expired. Crate API:
    /// the in-process premium probe mints its client from it.
    pub(crate) fn access_token(&self, force_refresh: bool) -> Result<String> {
        let seen = {
            let st = self.state.lock().unwrap();
            let t = st.token.as_ref().ok_or(Error::OfficialNotConnected)?;
            // A token naming another account never acts as this one's; the app with no
            // account of its own yet (nothing signed in) takes the connection's own.
            if t.user_id().is_some_and(|id| st.account.is_some_and(|a| a != id)) {
                return Err(Error::OfficialNotConnected);
            }
            if !force_refresh && !t.expired() {
                return Ok(t.access.clone());
            }
            if !self.may_refresh {
                return Err(Error::OfficialNotConnected);
            }
            t.access.clone()
        };
        let _one_at_a_time = self.refreshing.lock().unwrap();
        // Someone else refreshed while we waited: use theirs.
        let refresh = {
            let st = self.state.lock().unwrap();
            let t = st.token.as_ref().ok_or(Error::OfficialNotConnected)?;
            if t.access != seen && !t.expired() {
                return Ok(t.access.clone());
            }
            t.refresh.clone()
        };
        let Some(refresh) = refresh else {
            self.revoke();
            return Err(Error::OfficialNotConnected);
        };
        match self.broker_post("refresh", &json!({"refresh_token": refresh})) {
            Ok(j) => {
                self.store_grant(&j)?;
                Ok(self.state.lock().unwrap().token.as_ref().map(|t| t.access.clone()).unwrap_or_default())
            }
            Err(Error::Http { status: 400 | 401, .. }) => {
                // Refresh token used or revoked: connect again.
                self.revoke();
                Err(Error::OfficialNotConnected)
            }
            Err(e) => Err(e),
        }
    }

    /// The connected account's id (`is_connected`).
    pub fn connected_account(&self) -> Option<i64> {
        self.is_connected().then(|| self.stored_user_id()).flatten()
    }

    /// The connected account and its access token, refreshed as any write would (never on a
    /// copy: `without_refresh`). None when nobody is connected or the token can't be renewed.
    pub fn connected_token(&self) -> Option<(i64, String)> {
        self.connected_account()?;
        let access = self.access_token(false).ok()?;
        // The account may have been switched meanwhile: the token goes with its own.
        let st = self.state.lock().unwrap();
        let t = st.token.as_ref().filter(|t| t.access == access && t.user_id() == st.account)?;
        Some((t.user_id()?, access))
    }

    /// The same once SoundCloud refused `refused` before its time (its session was ended
    /// elsewhere): a renewed one, unless someone renewed it meanwhile.
    pub fn renewed_token(&self, refused: &str) -> Option<(i64, String)> {
        let now = self.connected_token()?;
        if now.1 != refused {
            return Some(now);
        }
        self.access_token(true).ok()?;
        self.connected_token()
    }

    fn revoke(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(id) = st.token.as_ref().and_then(StoredToken::user_id).or(st.account) {
            self.store.delete_value(&storage_key(id));
        }
        st.token = None;
    }

    fn broker_post(&self, endpoint: &str, body: &Value) -> Result<Value> {
        let resp = self
            .agent
            .post(&format!("{}{endpoint}", self.broker))
            .set("Content-Type", "application/json")
            .send_bytes(&serde_json::to_vec(body).expect("json"));
        match read_json(resp) {
            // The broker passes SoundCloud's error code through; keep only that.
            Err(Error::Http { status, body }) => {
                let code = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|j| j["error"].as_str().map(str::to_string))
                    .unwrap_or_default();
                Err(Error::Http { status, body: code })
            }
            other => other,
        }
    }

    // MARK: Requests

    /// Call api.soundcloud.com (`path` like `likes/tracks/soundcloud:tracks:1`).
    /// Retries once with a refreshed token on 401; a second 401 drops the token.
    pub fn request(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{}", self.api_base, path.trim_start_matches('/'));
        let body = body.map(|b| serde_json::to_vec(b).expect("json"));
        for attempt in 0..2 {
            let access = self.access_token(attempt > 0)?;
            let req = self
                .agent
                .request(method.as_str(), &url)
                .set("Authorization", &format!("OAuth {access}"))
                .set("Accept", "application/json; charset=utf-8");
            let resp = match &body {
                Some(b) => req.set("Content-Type", "application/json; charset=utf-8").send_bytes(b),
                None => req.call(),
            };
            match read_json(resp) {
                Err(Error::Http { status: 401, .. }) if attempt == 0 => continue,
                Err(Error::Http { status: 401, .. }) => {
                    self.state.lock().unwrap().token = None;
                    return Err(Error::OfficialNotConnected);
                }
                // Writes answer with bodies that aren't always JSON; success is success.
                Err(Error::Decoding(_)) => return Ok(Value::Null),
                other => return other,
            }
        }
        Err(Error::OfficialNotConnected)
    }
}

fn slash(s: &str) -> String {
    if s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}/")
    }
}

/// Receives `(access, refresh)` after a session refresh.
pub type RefreshedCallback = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

/// Renews the api-v2 session token on a 401 when the session came from a PKCE login
/// (SessionStore.refresh): refresh-token grant at `secure.soundcloud.com/oauth/token`
/// with the current client_id, then `ApiClient::set_token`. Imported browser tokens
/// carry no refresh token: the handler answers false and the account shows
/// "Reconnect". Concurrent 401s share one refresh (`handleUnauthorized`): the later
/// callers wait for the running attempt and get its answer, so a refresh token is
/// never spent twice.
pub struct SessionRefresher {
    client: Arc<ApiClient>,
    token_url: String,
    refresh: Mutex<Option<String>>,
    /// Called with `(access, refresh)` after a successful refresh, so the caller can
    /// persist them (the store layout for session tokens belongs to the account code).
    on_refreshed: Option<RefreshedCallback>,
    /// Called when the session cannot be renewed: it is over until the next sign-in.
    on_expired: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The attempt in flight, and how the last one ended.
    running: Mutex<Attempt>,
    done: std::sync::Condvar,
}

#[derive(Default)]
struct Attempt {
    in_flight: bool,
    last_ok: bool,
}

impl SessionRefresher {
    /// `SWIFTCLOUD_SESSION_TOKEN_URL` replaces the token endpoint (like `SWIFTCLOUD_AUTH_BROKER` for the
    /// official API): a test run in place on a copy points it at nothing so it can't rotate
    /// the library's refresh token.
    pub fn new(client: Arc<ApiClient>, refresh_token: Option<String>) -> Self {
        let token_url = std::env::var("SWIFTCLOUD_SESSION_TOKEN_URL").ok().filter(|s| !s.is_empty());
        Self {
            client,
            token_url: token_url.unwrap_or_else(|| SESSION_TOKEN_URL.into()),
            refresh: Mutex::new(refresh_token),
            on_refreshed: None,
            on_expired: None,
            running: Mutex::default(),
            done: std::sync::Condvar::new(),
        }
    }

    pub fn with_token_url(mut self, url: &str) -> Self {
        self.token_url = url.into();
        self
    }

    pub fn on_refreshed(mut self, f: impl Fn(&str, Option<&str>) + Send + Sync + 'static) -> Self {
        self.on_refreshed = Some(Arc::new(f));
        self
    }

    /// `SessionStore.state = .expired`: the refresh was refused or there is no refresh token.
    pub fn on_expired(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_expired = Some(Arc::new(f));
        self
    }

    /// A new session (sign-in, account switch): its refresh token, if it has one.
    pub fn set_refresh_token(&self, token: Option<String>) {
        *self.refresh.lock().unwrap() = token;
    }

    /// One refresh attempt, shared by everyone who asks while it runs; true when the
    /// client holds a new token.
    pub fn refresh(&self) -> bool {
        let mut run = self.running.lock().unwrap();
        if run.in_flight {
            while run.in_flight {
                run = self.done.wait(run).unwrap();
            }
            return run.last_ok;
        }
        run.in_flight = true;
        drop(run);
        let ok = self.attempt();
        let mut run = self.running.lock().unwrap();
        run.in_flight = false;
        run.last_ok = ok;
        self.done.notify_all();
        drop(run);
        if !ok {
            if let Some(f) = &self.on_expired {
                f();
            }
        }
        ok
    }

    fn attempt(&self) -> bool {
        let mut rt = self.refresh.lock().unwrap();
        let Some(current) = rt.clone() else { return false };
        let cid = self.client.client_id();
        let form = [("grant_type", "refresh_token"), ("client_id", cid.as_str()), ("refresh_token", current.as_str())];
        let Ok(j) = self.client.post_form(&self.token_url, &form) else { return false };
        let Some(access) = j["access_token"].as_str() else { return false };
        let next = j["refresh_token"].as_str().map(str::to_string).unwrap_or(current);
        self.client.set_token(Some(access.to_string()));
        if let Some(f) = &self.on_refreshed {
            f(access, Some(&next));
        }
        *rt = Some(next);
        true
    }

    /// Install as the client's unauthorized handler.
    pub fn install(self: &Arc<Self>) {
        let me = self.clone();
        self.client.set_unauthorized_handler(Some(Arc::new(move || me.refresh())));
    }
}

impl fmt::Debug for SessionRefresher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRefresher").field("has_refresh_token", &self.refresh.lock().unwrap().is_some()).finish()
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
pub(crate) mod tests;

/// The host of `url`, for diagnostics (never a token or a cookie).
fn host_of(url: &url::Url) -> &str {
    url.host_str().unwrap_or("?")
}

/// The consent page's form: its action and its hidden fields, ready to be submitted. None
/// when the page isn't one a headless submit can answer: a login page (it asks for a
/// password — that's the browser's job) or a DataDome check (no form at all).
pub(crate) fn consent_form(page: &str) -> Option<(String, Vec<(String, String)>)> {
    if page.contains("type=\"password\"") || page.contains("type='password'") {
        return None;
    }
    let at = page.find("<form")?;
    let end = page[at..].find("</form").map_or(page.len(), |e| at + e);
    let form = &page[at..end];
    let action = attr_value(form, "action")?;
    let mut fields = Vec::new();
    for input in form.split("<input").skip(1) {
        let tag = &input[..input.find('>').unwrap_or(input.len())];
        let is_hidden = ["type=hidden", "type=\"hidden\"", "type='hidden'"].iter().any(|t| tag.contains(t));
        if !is_hidden {
            continue;
        }
        let name = attr_value(tag, "name")?;
        fields.push((name, attr_value(tag, "value").unwrap_or_default()));
    }
    Some((action, fields))
}

/// The value of `name="v"` (or `'v'`) in an HTML tag, unescaped.
fn attr_value(tag: &str, name: &str) -> Option<String> {
    ['"', '\''].iter().find_map(|q| {
        let pat = format!("{name}={q}");
        let at = tag.find(&pat)?;
        let rest = &tag[at + pat.len()..];
        let end = rest.find(*q)?;
        Some(html_unescape(&rest[..end]))
    })
}

/// The handful of entities HTML writes into form attributes.
fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}
