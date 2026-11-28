//! Session sign-in/out against a mocked `GET /me`, on the in-memory store and the SQLite
//! cache alike; the user-facing error wording.

use serde_json::json;

use super::*;
use crate::mock_http::{shapes, MockServer, Reply};
use crate::test_stores::sync_store;

const ME: i64 = 4242;

/// `GET /me` accepts only the token "good" (api-v2 wants `Authorization: OAuth …`).
fn server() -> MockServer {
    let s = MockServer::start();
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer good") => Reply::json(shapes::user(ME, "Me")),
        _ => Reply::status_json(401, json!({})),
    });
    s
}

fn client(s: &MockServer, token: Option<&str>) -> ApiClient {
    ApiClient::new(token.map(str::to_string)).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0)
}

#[test]
fn clean_token_strips_the_header_prefix() {
    assert_eq!(clean_token("  abc\n").as_deref(), Some("abc"));
    assert_eq!(clean_token("OAuth abc").as_deref(), Some("abc"));
    assert_eq!(clean_token("oauth   abc ").as_deref(), Some("abc"));
    assert_eq!(clean_token("OAuthabc").as_deref(), Some("OAuthabc"));
    assert_eq!(clean_token("   "), None);
    // Trimmed first, like Swift: a bare "OAuth" is just a (bad) token.
    assert_eq!(clean_token("OAuth ").as_deref(), Some("OAuth"));
}

#[test]
fn sign_in_validates_stores_and_remembers() {
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    let me = sign_in(&c, &*store, "Bearer good").unwrap();
    assert_eq!(me.id, ME);
    // The token is the Swift layout, the identity is remembered for the next launch.
    assert_eq!(stored_token(&*store).as_deref(), Some("good"));
    let raw: serde_json::Value = serde_json::from_str(&store.value(TOKEN_KEY).unwrap()).unwrap();
    assert_eq!(raw["accessToken"], "good");
    assert!(raw["obtainedAt"].is_number());
    assert_eq!(store.value(LAST_ACCOUNT_KEY).as_deref(), Some("4242"));
    assert!(store.value(&me_key(ME)).unwrap().contains("\"username\""));
    // The client now reads with it.
    assert!(c.get("me", &[]).is_ok());
    assert_eq!(s.requests().iter().filter_map(|r| r.header("authorization")).collect::<Vec<_>>(), ["Bearer good"; 2]);
}

#[test]
fn a_rejected_token_leaves_the_previous_session_alone() {
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    sign_in(&c, &*store, "good").unwrap();
    let err = sign_in(&c, &*store, "bad").unwrap_err();
    assert_eq!(err.describe(), "SoundCloud rejected that token. Sign in on soundcloud.com and try again.");
    assert_eq!(stored_token(&*store).as_deref(), Some("good"));
    // And the client went back to the good one.
    assert!(c.get("me", &[]).is_ok());
    // From signed out: nothing is stored.
    let fresh = sync_store();
    let c2 = client(&s, None);
    assert!(sign_in(&c2, &*fresh, "bad").is_err());
    assert_eq!(stored_token(&*fresh), None);
    assert_eq!(fresh.value(LAST_ACCOUNT_KEY), None);
    assert!(matches!(sign_in(&c2, &*fresh, "  "), Err(Error::NotAuthenticated)));
}

/// A refused token is a failed sign-in, not the signed-in session expiring: the live
/// client's 401 handler (the refresher, whose give-up marks the session expired and sets
/// off the browser renewal) must never hear about it.
#[test]
fn a_refused_sign_in_never_reaches_the_session_refresher() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    sign_in(&c, &*store, "good").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    c.set_unauthorized_handler(Some(Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        false
    })));
    assert!(sign_in(&c, &*store, "bad").is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the refused probe reached the refresher");
    assert_eq!(stored_token(&*store).as_deref(), Some("good"));
}

#[test]
fn sign_out_forgets_the_session_but_not_the_identity_cache() {
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    sign_in(&c, &*store, "good").unwrap();
    sign_out(&c, &*store);
    assert_eq!(stored_token(&*store), None);
    assert_eq!(store.value(LAST_ACCOUNT_KEY), None);
    assert_eq!(store.value(ME_KEY), None);
    assert!(store.value(&me_key(ME)).is_some());
    s.clear_log();
    assert!(c.get("me", &[]).is_err());
    assert_eq!(s.requests()[0].header("authorization"), None);
}

/// `GET /me` knows two accounts by token.
fn two_accounts() -> MockServer {
    let s = MockServer::start();
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer good") => Reply::json(shapes::user(ME, "Me")),
        Some("Bearer other") => Reply::json(shapes::user(77, "Other")),
        _ => Reply::status_json(401, json!({})),
    });
    s
}

#[test]
fn accounts_are_remembered_switched_and_forgotten_like_swift() {
    let s = two_accounts();
    let store = sync_store();
    let c = client(&s, None);
    assert!(accounts(&*store).is_empty());
    sign_in(&c, &*store, "good").unwrap();
    sign_in(&c, &*store, "other").unwrap();
    // Most recent first, Swift's JSON: token nested, handle and addedAt present.
    let list = accounts(&*store);
    assert_eq!(list.iter().map(|a| a.id).collect::<Vec<_>>(), [77, ME]);
    let raw: serde_json::Value = serde_json::from_str(&store.value(ACCOUNTS_KEY).unwrap()).unwrap();
    assert_eq!(raw[0]["token"]["accessToken"], "other");
    assert!(raw[0]["addedAt"].is_number() && raw[0]["handle"].is_string() && raw[0]["username"].is_string());
    assert!(!format!("{list:?}").contains("other\""), "Debug never shows tokens");

    let me = switch_account(&c, store.clone(), ME).unwrap();
    assert_eq!(me.id, ME);
    assert_eq!(stored_token(&*store).as_deref(), Some("good"));
    assert_eq!(store.value(LAST_ACCOUNT_KEY).as_deref(), Some("4242"));
    assert_eq!(accounts(&*store).iter().map(|a| a.id).collect::<Vec<_>>(), [ME, 77], "the used one moves up");

    // An unknown account, and one whose token the server now refuses: the session stays.
    assert_eq!(switch_account(&c, store.clone(), 5).unwrap_err().describe(), "That account isn't remembered anymore.");
    let mut raw: serde_json::Value = serde_json::from_str(&store.value(ACCOUNTS_KEY).unwrap()).unwrap();
    raw[1]["token"]["accessToken"] = json!("revoked");
    store.set_value(ACCOUNTS_KEY, &raw.to_string());
    assert!(switch_account(&c, store.clone(), 77).is_err());
    assert_eq!(stored_token(&*store).as_deref(), Some("good"));
    assert!(c.get("me", &[]).is_ok(), "the client went back to the working token");

    assert!(forget_account(&*store, 77));
    assert!(!forget_account(&*store, 77));
    assert_eq!(accounts(&*store).iter().map(|a| a.id).collect::<Vec<_>>(), [ME]);
}

/// A remembered token that SoundCloud answers as somebody else (the refresh handler's
/// account): the switch must refuse it, not adopt the other identity.
#[test]
fn a_switch_whose_token_answers_as_another_account_stays_put() {
    let s = MockServer::start();
    s.on("GET", "me", |r| match r.header("authorization") {
        Some("Bearer good") => Reply::json(shapes::user(ME, "Me")),
        Some("Bearer other") => Reply::json(shapes::user(77, "Other")),
        _ => Reply::status_json(401, json!({})),
    });
    // The recovery reads the machine's browsers: pin it to an empty fake home (the
    // refusal is the point, not what any real browser holds today).
    let fake = std::env::temp_dir().join(format!("switch-no-browsers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fake);
    std::env::set_var("SWIFTCLOUD_BROWSER_HOME", &fake);
    let store = sync_store();
    let c = client(&s, None);
    sign_in(&c, &*store, "good").unwrap();
    sign_in(&c, &*store, "other").unwrap();
    // The 77 row's token now belongs to Me (SoundCloud re-signed it): the probe reads
    // "Other"'s row as Me. The switch refuses instead of making Me active twice.
    let mut raw: serde_json::Value = serde_json::from_str(&store.value(ACCOUNTS_KEY).unwrap()).unwrap();
    raw[1]["token"]["accessToken"] = json!("other");
    store.set_value(ACCOUNTS_KEY, &raw.to_string());
    let err = switch_account(&c, store.clone(), ME).unwrap_err();
    assert!(err.describe().contains("Me") && err.describe().contains("browser"), "{}", err.describe());
    std::env::remove_var("SWIFTCLOUD_BROWSER_HOME");
    let _ = std::fs::remove_dir_all(&fake);
    // Nothing moved: the session is still 77's token, the last account is still 77.
    assert_eq!(stored_token(&*store).as_deref(), Some("other"));
    assert_eq!(store.value(LAST_ACCOUNT_KEY).as_deref(), Some("77"));
    assert_eq!(c.get("me", &[]).unwrap()["id"].as_i64(), Some(77), "the client kept the working token");
}

#[test]
fn a_token_that_is_not_stored_makes_no_switcher_entry() {
    let store = sync_store();
    // The desktop run on an environment token: identity is remembered, no account row.
    remember(&*store, &crate::dto::User::from_json(&shapes::user(ME, "Me")).unwrap());
    assert!(accounts(&*store).is_empty());
    assert_eq!(store.value(LAST_ACCOUNT_KEY).as_deref(), Some("4242"));
}

#[test]
fn errors_speak_like_the_mac_app() {
    let http = |status| Error::Http { status, body: String::new() };
    let cases: Vec<(Error, &str)> = vec![
        (
            Error::OfficialNotConnected,
            "Connect your SoundCloud account to like, repost, follow, comment and edit playlists.",
        ),
        (http(401), "Your session expired. Sign in again."),
        (http(403), "SoundCloud refused that request (403)."),
        (http(404), "Not found on SoundCloud."),
        (http(429), "SoundCloud is rate limiting requests. Try again in a minute."),
        (http(503), "SoundCloud is having trouble (503)."),
        (http(418), "Request failed (HTTP 418)."),
        (Error::NotAuthenticated, "Sign in to do that."),
        (Error::Transport("You're offline.".into()), "You're offline."),
    ];
    for (e, text) in cases {
        assert_eq!(e.describe(), text);
    }
}

#[test]
fn a_refreshed_token_replaces_the_stored_one_and_the_active_account_follows() {
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    let me = sign_in(&c, &*store, "good").unwrap();
    assert_eq!(stored_refresh_token(&*store), None, "a pasted token has no refresh token");
    store_refreshed(&*store, "newer", Some("r2"));
    assert_eq!(stored_token(&*store).as_deref(), Some("newer"));
    assert_eq!(stored_refresh_token(&*store).as_deref(), Some("r2"));
    // The switcher's copy of the active account is the new token too.
    let raw: serde_json::Value = serde_json::from_str(&store.value(ACCOUNTS_KEY).unwrap()).unwrap();
    assert_eq!(raw[0]["id"], me.id);
    assert_eq!(raw[0]["token"]["accessToken"], "newer");
    assert_eq!(raw[0]["token"]["refreshToken"], "r2");
}

/// The site keeping its api-v2 token — the library reading through the official
/// connection — doesn't keep the account out of the switcher: the connection's token
/// remembers it without a session one, and the api-v2 switch says the connection carries
/// it.
#[test]
fn an_account_without_a_site_token_is_remembered_for_the_switcher() {
    let s = server();
    let store = sync_store();
    let c = client(&s, None);
    store.set_value(
        &crate::auth::storage_key(77),
        r#"{"access":"lake","expiresAt":4000000000.0,"userURN":"soundcloud:users:77"}"#,
    );
    let me = crate::dto::User::from_json(&shapes::user(77, "Lake")).unwrap();
    remember(&*store, &me);
    let list = accounts(&*store);
    assert_eq!(list.len(), 1, "remembered through its connection's token");
    assert!(!list[0].has_site_token());
    let err = switch_account(&c, store.clone(), 77).unwrap_err();
    assert!(err.describe().contains("connection"), "{}", err.describe());
    assert_eq!(stored_token(&*store), None, "nothing installed for a connected-only account");
    // The classic app decodes the list with a required `token` object: never a null.
    let raw: serde_json::Value = serde_json::from_str(&store.value(ACCOUNTS_KEY).unwrap()).unwrap();
    assert!(raw[0]["token"].is_object(), "the Mac app's decoder needs a Token here: {}", raw[0]["token"]);
    assert_eq!(raw[0]["token"]["accessToken"], "");
}

/// A `null` token (what a build before the fix wrote) still reads as a connected-only
/// account rather than dropping the list.
#[test]
fn a_null_token_reads_as_connected_only() {
    let store = sync_store();
    store.set_value(ACCOUNTS_KEY, r#"[{"id":7,"username":"B","handle":"b","token":null,"addedAt":0.0}]"#);
    let list = accounts(&*store);
    assert_eq!(list.len(), 1);
    assert!(!list[0].has_site_token());
}

/// Accounts an older version remembered (a session token always present) read as they
/// were.
#[test]
fn an_older_versions_remembered_account_still_carries_its_token() {
    let store = sync_store();
    store.set_value(
        ACCOUNTS_KEY,
        r#"[{"id":7,"username":"B","handle":"b","token":{"accessToken":"t","expiresAt":4000000000.0},"addedAt":0.0}]"#,
    );
    let list = accounts(&*store);
    assert_eq!(list.len(), 1);
    assert!(list[0].has_site_token());
}

mod on_cache {
    crate::test_stores::cache_backed!(
        a_refreshed_token_replaces_the_stored_one_and_the_active_account_follows,
        sign_in_validates_stores_and_remembers,
        a_rejected_token_leaves_the_previous_session_alone,
        sign_out_forgets_the_session_but_not_the_identity_cache,
        accounts_are_remembered_switched_and_forgotten_like_swift,
        a_token_that_is_not_stored_makes_no_switcher_entry,
    );
}
