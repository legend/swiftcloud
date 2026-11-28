//! The api-v2 session's persistence and sign-in/out (CoreKit `SessionStore`, the part
//! that doesn't touch browsers): the soundcloud.com `oauth_token` lives in the store's
//! kv as `session.token`, in the Swift app's JSON layout, next to `session.lastAccount`
//! and `session.me.<id>`. Signing in validates the token against `GET /me` first and
//! keeps the previous session if SoundCloud refuses it. Signing out forgets the token
//! and the last account (the official-API token of the account stays, like Swift: it is
//! only deactivated by `OfficialSession::set_active_account(None)`).
//!
//! Tokens never reach logs, errors or `Debug` output.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::ApiClient;
use crate::browser::Cookie;
use crate::cache::CachedUser;
use crate::dto::User;
use crate::error::{Error, Result};
use crate::sync_store::{now_secs, SyncStore};
use std::sync::Arc;

pub const TOKEN_KEY: &str = "session.token";
pub const ME_KEY: &str = "session.me";
pub const LAST_ACCOUNT_KEY: &str = "session.lastAccount";

/// Seconds between the Unix epoch and Foundation's reference date.
const REFERENCE_DATE_OFFSET: f64 = 978_307_200.0;

pub fn me_key(id: i64) -> String {
    format!("{ME_KEY}.{id}")
}

/// Swift's `Token` (Codable). The browser cookies it may carry are kept for the Mac app.
#[derive(Clone, Serialize, Deserialize)]
struct StoredToken {
    #[serde(rename = "accessToken")]
    access: String,
    #[serde(rename = "refreshToken", default, skip_serializing_if = "Option::is_none")]
    refresh: Option<String>,
    #[serde(rename = "obtainedAt", default)]
    obtained_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cookies: Option<Value>,
}

/// What a pasted token or header may look like: `abc`, `OAuth abc`, `Bearer abc`,
/// whitespace around.
pub fn clean_token(raw: &str) -> Option<String> {
    let t = raw.trim();
    let t = match t.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("bearer ") => t[7..].trim(),
        _ => match t.get(..6) {
            Some(p) if p.eq_ignore_ascii_case("oauth ") => t[6..].trim(),
            _ => t,
        },
    };
    (!t.is_empty()).then(|| t.to_string())
}

fn stored(store: &dyn SyncStore) -> Option<StoredToken> {
    serde_json::from_str(&store.value(TOKEN_KEY)?).ok()
}

/// The stored session's access token (what the app signed in with last).
pub fn stored_token(store: &dyn SyncStore) -> Option<String> {
    stored(store).map(|t| t.access).filter(|t| !t.is_empty())
}

/// The refresh token stored with the session (a PKCE login carries one, a token imported
/// from a browser doesn't).
pub fn stored_refresh_token(store: &dyn SyncStore) -> Option<String> {
    stored(store).and_then(|t| t.refresh).filter(|t| !t.is_empty())
}

/// `SessionStore.refresh`'s persist: the renewed pair replaces the stored token (its
/// cookies stay) and the active account's entry in the switcher follows
/// (`syncActiveTokenIntoAccounts`), so a relaunch or a switch back uses the new token.
pub fn store_refreshed(store: &dyn SyncStore, access: &str, refresh: Option<&str>) {
    let cookies = stored(store).and_then(|t| t.cookies);
    let token = StoredToken {
        access: access.to_string(),
        refresh: refresh.map(str::to_string),
        obtained_at: now_secs() as f64 - REFERENCE_DATE_OFFSET,
        cookies,
    };
    store.set_value(TOKEN_KEY, &serde_json::to_string(&token).expect("json"));
    let active: Option<i64> = store.value(LAST_ACCOUNT_KEY).and_then(|v| v.trim().parse().ok());
    if let Some(id) = active {
        let mut list = accounts(store);
        if let Some(a) = list.iter_mut().find(|a| a.id == id) {
            a.token = Some(token);
            save_accounts(store, &list);
        }
    }
}

fn persist(store: &dyn SyncStore, access: &str, cookies: Option<&[Cookie]>) {
    // Only soundcloud.com's cookies are ever kept (Token.init filters them).
    let cookies = cookies.map(|c| c.iter().filter(|c| c.is_soundcloud()).map(Cookie::to_json).collect::<Vec<_>>());
    let token = StoredToken {
        access: access.to_string(),
        refresh: None,
        obtained_at: now_secs() as f64 - REFERENCE_DATE_OFFSET,
        cookies: cookies.map(Value::Array),
    };
    store.set_value(TOKEN_KEY, &serde_json::to_string(&token).expect("json"));
}

pub const ACCOUNTS_KEY: &str = "session.accounts";

/// An account remembered for switching (Swift `StoredAccount`: identity snapshot + the
/// session token when there is one).
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredAccount {
    pub id: i64,
    pub username: String,
    pub handle: String,
    #[serde(rename = "avatarURL", default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, with = "swift_token")]
    token: Option<StoredToken>,
    /// Foundation reference-date seconds.
    #[serde(rename = "addedAt", default)]
    added_at: f64,
}

/// The classic app decodes `session.accounts` as one `[StoredAccount]` whose `token` is a
/// required `Token`: a single `null` there fails the whole list, and its next save drops
/// every account it couldn't read. A connected-only account is therefore written as an
/// empty `Token` (Swift's switch to it fails `/me` and rolls back), and read back as none.
mod swift_token {
    use super::StoredToken;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(token: &Option<StoredToken>, s: S) -> Result<S::Ok, S::Error> {
        match token {
            Some(t) => t.serialize(s),
            None => StoredToken { access: String::new(), refresh: None, obtained_at: 0.0, cookies: None }.serialize(s),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<StoredToken>, D::Error> {
        Ok(Option::<StoredToken>::deserialize(d)?.filter(|t| !t.access.is_empty()))
    }
}

impl StoredAccount {
    /// Whether the account carries a site session: the switch re-validates those against
    /// the api. A connected-only account — the site keeping its api-v2 token, the library
    /// reading through the official connection — has none and switches by that
    /// connection instead (the app's own switch knows it).
    pub fn has_site_token(&self) -> bool {
        self.token.is_some()
    }
}

impl std::fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAccount").field("id", &self.id).field("username", &self.username).finish_non_exhaustive()
    }
}

/// The remembered accounts, most recently used first (`session.accounts`).
pub fn accounts(store: &dyn SyncStore) -> Vec<StoredAccount> {
    store.value(ACCOUNTS_KEY).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

fn save_accounts(store: &dyn SyncStore, list: &[StoredAccount]) {
    store.set_value(ACCOUNTS_KEY, &serde_json::to_string(list).unwrap_or_default());
}

/// Remember `me` as the active account (SessionStore.rememberCurrentAccount): the last
/// account, its identity and the switcher entry (first). The entry carries the session
/// token when there is one. An account with no soundcloud.com session of its own — its
/// library reads through the official connection — is remembered without one when that
/// connection holds its token, so the switcher carries it all the same; a run whose token
/// came from the environment (nothing stored, no connection) makes no entry, for there is
/// nothing to switch by.
pub fn remember(store: &dyn SyncStore, me: &User) {
    let cached = serde_json::to_string(&CachedUser::from_dto(me)).unwrap_or_default();
    store.set_value(LAST_ACCOUNT_KEY, &me.id.to_string());
    store.set_value(&me_key(me.id), &cached);
    let token = stored(store).filter(|t| !t.access.is_empty());
    // The official connection's own per-account token (`auth`'s storage key): the
    // connected-only account's switch goes through it.
    let connected = store.value(&crate::auth::storage_key(me.id)).is_some();
    if token.is_none() && !connected {
        return;
    }
    let mut list: Vec<StoredAccount> = accounts(store).into_iter().filter(|a| a.id != me.id).collect();
    let user = CachedUser::from_dto(me);
    list.insert(
        0,
        StoredAccount {
            id: me.id,
            username: me.username.clone(),
            handle: user.handle(),
            avatar_url: user.avatar_url.clone(),
            token,
            added_at: now_secs() as f64 - REFERENCE_DATE_OFFSET,
        },
    );
    save_accounts(store, &list);
}

/// Drop a remembered account (SessionStore.forgetAccount without its sign-out); whether it
/// was there.
pub fn forget_account(store: &dyn SyncStore, id: i64) -> bool {
    let mut list = accounts(store);
    let before = list.len();
    list.retain(|a| a.id != id);
    save_accounts(store, &list);
    list.len() < before
}

/// Install a remembered account's token and re-validate it against `GET /me`
/// (SessionStore.switchAccount). The probe is a handler-free client copy: a 401 must
/// not pull the refresh handler in, whose re-auth answers as *another* account (the
/// last one connected) and would make the switch land on it. The answer has to name
/// the requested account; anything else rolls nothing forward and says why.
pub fn switch_account(client: &ApiClient, store: Arc<dyn SyncStore>, id: i64) -> Result<User> {
    let account = accounts(&*store)
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| Error::Message("That account isn't remembered anymore.".into()))?;
    // A connected-only account has no session to re-validate; the app's own switch
    // carries it on its official connection instead.
    let Some(token) = account.token else {
        return Err(Error::Message(format!(
            "{}'s library reads through the app's SoundCloud connection — switch to it from the app's switcher.",
            account.username
        )));
    };
    let probed = client
        .probe_client(&token.access)
        .get("me", &[])
        .and_then(|j| User::from_json(&j).ok_or_else(|| Error::Decoding("me".into())));
    if let Ok(me) = probed.as_ref() {
        if me.id == account.id {
            install(&*store, client, &token);
            store.upsert_users(std::slice::from_ref(me));
            remember(&*store, me);
            return Ok(me.clone());
        }
    }
    // The remembered token is dead (the site's short-lived one expired) or answers as
    // someone else: the switch runs on what the app stores (isolated mode — the
    // browsers are never read behind the user's back), so it stops here and says how
    // to sign that account in again.
    Err(Error::Message(match probed {
        Err(e @ (Error::Transport(_) | Error::Http { status: 500.., .. })) => e.describe(),
        _ => format!(
            "{name}'s saved sign-in has expired. Sign in as {name} again (Continue with a browser, or paste the token), then switch.",
            name = account.username
        ),
    }))
}

/// Put a token where the session reads it: the store's `session.token` and the client.
fn install(store: &dyn SyncStore, client: &ApiClient, token: &StoredToken) {
    store.set_value(TOKEN_KEY, &serde_json::to_string(token).expect("json"));
    client.set_token(Some(token.access.clone()));
}

/// Make an already validated `token` (`/me` answered as `me`) the session: kept in the
/// store with the browser's cookies (like Swift), `me` remembered as the active account,
/// then the client switched to it.
pub fn install_session(client: &ApiClient, store: &dyn SyncStore, token: &str, cookies: Option<&[Cookie]>, me: &User) {
    persist(store, token, cookies);
    store.upsert_users(std::slice::from_ref(me));
    remember(store, me);
    client.set_token(Some(token.to_string()));
}

/// Sign in with a pasted `oauth_token`: read `GET /me` with it, then keep it (plus the
/// identity) in the store and on `client`. On any failure nothing changes. A 401 gets
/// Swift's wording.
pub fn sign_in(client: &ApiClient, store: &dyn SyncStore, raw: &str) -> Result<User> {
    sign_in_with_cookies(client, store, raw, None)
}

/// `sign_in` that also keeps the browser's soundcloud.com cookies in the token (what an
/// imported session carries in Swift). The check is a handler-free probe: the live
/// client's 401 handler would take a refused token for the current session expiring.
pub fn sign_in_with_cookies(
    client: &ApiClient,
    store: &dyn SyncStore,
    raw: &str,
    cookies: Option<&[Cookie]>,
) -> Result<User> {
    let token = clean_token(raw).ok_or(Error::NotAuthenticated)?;
    let me = client
        .probe_client(&token)
        .get("me", &[])
        .and_then(|j| User::from_json(&j).ok_or_else(|| Error::Decoding("me".into())))
        .map_err(|e| match e {
            Error::Http { status: 401, .. } => {
                Error::Message("SoundCloud rejected that token. Sign in on soundcloud.com and try again.".into())
            }
            other => other,
        })?;
    install_session(client, store, &token, cookies, &me);
    Ok(me)
}

/// Forget the session (SessionStore.signOut): token, `session.me` and the last
/// account, so a relaunch doesn't sign back in. The remembered per-account identities
/// stay for the account list.
pub fn sign_out(client: &ApiClient, store: &dyn SyncStore) {
    store.delete_value(TOKEN_KEY);
    store.delete_value(ME_KEY);
    store.delete_value(LAST_ACCOUNT_KEY);
    client.set_token(None);
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
