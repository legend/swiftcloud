//! Official-API sign-in through a mocked broker, token refresh and rotation, request
//! re-auth, per-account storage; the api-v2 session refresher.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::mock_http::{MockServer, Reply};
use crate::test_stores::sync_store;

pub(crate) const ME: i64 = 77;

/// Broker (`/nativecloud/…`) and official API (`/api/…`) on one mock.
pub(crate) fn mock_broker(s: &MockServer) {
    s.json(
        "GET",
        "nativecloud/config",
        json!({"client_id": "public-app-id", "redirect_uri": "https://vps.example/callback"}),
    );
    s.on("POST", "nativecloud/token", |r| {
        let b = r.json();
        let verifier_ok = b["code_verifier"].as_str().is_some_and(|v| v.len() >= 43);
        if b["code"] == "the-code-123" && verifier_ok {
            Reply::json(json!({"access_token": "A1", "refresh_token": "R1", "expires_in": 3600, "scope": "", "token_type": "bearer"}))
        } else {
            Reply::status_json(400, json!({"error": "invalid_grant"}))
        }
    });
    s.on("POST", "nativecloud/refresh", |r| match r.json()["refresh_token"].as_str() {
        Some("R1") => Reply::json(json!({"access_token": "A2", "refresh_token": "R2", "expires_in": 3600})),
        _ => Reply::status_json(400, json!({"error": "invalid_grant", "error_description": "used"})),
    });
    s.json("GET", "api/me", json!({"id": ME, "urn": format!("soundcloud:users:{ME}"), "username": "me"}));
}

pub(crate) fn session(s: &MockServer, store: Arc<dyn SyncStore>) -> OfficialSession {
    OfficialSession::new(store).with_broker(&s.url("nativecloud/")).with_api_base(&s.url("api/"))
}

/// Runs the whole browser flow against the mock; returns the connected session.
pub(crate) fn connect(s: &MockServer, store: Arc<dyn SyncStore>) -> OfficialSession {
    let o = session(s, store);
    o.set_active_account(Some(ME));
    let url = url::Url::parse(&o.authorize_url().unwrap()).unwrap();
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    o.handle_callback(&format!("{APP_CALLBACK}?state={state}&code=the-code-123")).unwrap();
    o
}

#[test]
fn pkce_matches_rfc7636() {
    let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
    assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let fresh = Pkce::new();
    assert_eq!(fresh.verifier.len(), 43);
    assert!(!format!("{fresh:?}").contains(&fresh.verifier));
}

#[test]
fn browser_flow_through_the_broker() {
    let s = MockServer::start();
    mock_broker(&s);
    let store = sync_store();
    let o = session(&s, store.clone());
    o.set_active_account(Some(ME));
    let url = url::Url::parse(&o.authorize_url().unwrap()).unwrap();
    assert_eq!(format!("{}://{}{}", url.scheme(), url.host_str().unwrap(), url.path()), AUTHORIZE_URL);
    let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "public-app-id");
    assert_eq!(q["redirect_uri"], "https://vps.example/callback");
    assert_eq!((q["response_type"].as_str(), q["code_challenge_method"].as_str()), ("code", "S256"));
    // The broker routes callbacks whose state starts with "nc." (server.py STATE_CHARS).
    let state = &q["state"];
    assert!(state.starts_with("nc.sc-") && (16..=128).contains(&(state.len() - 3)));
    assert!(state[3..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));

    // A callback with another state than the one waiting (a second Continue replaced it, an
    // old tab answered): the pending sign-in takes it at its word — the code can only be
    // redeemed with its own verifier — and a junk code is refused by the broker as a
    // STALE answer (never a 400 to toast) while the pending survives for the tab that
    // does match.
    assert!(matches!(o.handle_callback(&format!("{APP_CALLBACK}?state=nc.other&code=x")), Err(CallbackError::Expired)));
    o.handle_callback(&format!("{APP_CALLBACK}?state={state}&code=the-code-123")).unwrap();

    // The verifier we sent hashes to the challenge we opened the browser with.
    let token_req = s.requests().into_iter().find(|r| r.path == "/nativecloud/token").unwrap();
    let verifier = token_req.json()["code_verifier"].as_str().unwrap().to_string();
    assert_eq!(Pkce::from_verifier(verifier).challenge, q["code_challenge"]);
    assert_eq!(token_req.header("content-type"), Some("application/json"));

    assert!(o.is_connected());
    assert_eq!(o.connected_username().as_deref(), Some("me"));
    assert_eq!(o.connected_user_urn().as_deref(), Some("soundcloud:users:77"));
    // Stored per account, in the Swift app's JSON layout.
    let raw: Value = serde_json::from_str(&store.value("official.token.77").unwrap()).unwrap();
    assert_eq!((raw["access"].as_str(), raw["refresh"].as_str()), (Some("A1"), Some("R1")));
    assert!(raw["expiresAt"].as_f64().unwrap() > 0.0 && raw["userURN"] == "soundcloud:users:77");
    // The identity call used the new token.
    let me = s.requests().into_iter().find(|r| r.path == "/api/me").unwrap();
    assert_eq!(me.header("authorization"), Some("OAuth A1"));

    // A link is single use.
    assert!(matches!(o.handle_callback(&format!("{APP_CALLBACK}?state={state}&code=x")), Err(CallbackError::Expired)));
    assert!(!format!("{o:?}").contains("A1"));
}

#[test]
fn denied_and_failed_callbacks() {
    let s = MockServer::start();
    mock_broker(&s);
    let o = session(&s, sync_store());
    let state_of =
        |u: String| url::Url::parse(&u).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    let st = state_of(o.authorize_url().unwrap());
    assert!(matches!(
        o.handle_callback(&format!("{APP_CALLBACK}?state={st}&error=access_denied")),
        Err(CallbackError::Denied)
    ));
    let st = state_of(o.authorize_url().unwrap());
    let e = o.handle_callback(&format!("{APP_CALLBACK}?state={st}&code=bad-code-999")).unwrap_err();
    assert!(matches!(e, CallbackError::Exchange(Error::Http { status: 400, ref body }) if body == "invalid_grant"));
    assert!(!o.is_connected());
}

/// A second Continue replaces the state the first tab is carrying; when that tab answers
/// anyway, its code still fits the waiting sign-in's verifier and connects.
#[test]
fn a_tab_answering_a_replaced_sign_in_still_connects() {
    let s = MockServer::start();
    mock_broker(&s);
    let o = session(&s, sync_store());
    o.set_active_account(Some(ME));
    let state_of =
        |u: String| url::Url::parse(&u).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    let first = state_of(o.authorize_url().unwrap());
    let second = state_of(o.authorize_url().unwrap());
    assert_ne!(first, second);
    o.handle_callback(&format!("{APP_CALLBACK}?state={first}&code=the-code-123")).unwrap();
    assert!(o.is_connected());
    // The waiting sign-in is spent: the second tab's answer (if it comes) is nothing now.
    assert!(matches!(
        o.handle_callback(&format!("{APP_CALLBACK}?state={second}&code=the-code-123")),
        Err(CallbackError::Expired)
    ));
}

#[test]
fn a_401_refreshes_through_the_broker_and_rotates_the_refresh_token() {
    let s = MockServer::start();
    mock_broker(&s);
    s.on("POST", "api/likes/tracks/soundcloud:tracks:5", |r| {
        if r.header("authorization") == Some("OAuth A2") {
            Reply::status_json(201, json!({}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    let store = sync_store();
    let o = connect(&s, store.clone());
    o.request(Method::Post, "likes/tracks/soundcloud:tracks:5", None).unwrap();
    let refresh: Vec<_> = s.requests().into_iter().filter(|r| r.path == "/nativecloud/refresh").collect();
    assert_eq!(refresh.len(), 1);
    assert_eq!(refresh[0].json(), json!({"refresh_token": "R1"}));
    let raw: Value = serde_json::from_str(&store.value("official.token.77").unwrap()).unwrap();
    assert_eq!((raw["access"].as_str(), raw["refresh"].as_str()), (Some("A2"), Some("R2")));

    // R2 is unknown to the mock broker (as if used elsewhere): the next forced refresh
    // fails, the token is dropped and writes report "not connected".
    s.on("POST", "api/reposts/tracks/soundcloud:tracks:5", |_| Reply::status_json(401, json!({})));
    assert!(matches!(
        o.request(Method::Post, "reposts/tracks/soundcloud:tracks:5", None),
        Err(Error::OfficialNotConnected)
    ));
    assert!(!o.is_connected());
    assert!(store.value("official.token.77").is_none());
}

#[test]
fn expired_tokens_refresh_before_the_request() {
    let s = MockServer::start();
    mock_broker(&s);
    s.json("GET", "api/me/likes", json!([]));
    let store = sync_store();
    // Swift layout, expired a day ago.
    let past = now_secs() as f64 - REFERENCE_DATE_OFFSET - 86_400.0;
    store.set_value(
        "official.token.77",
        &json!({"access": "OLD", "refresh": "R1", "expiresAt": past, "userURN": "soundcloud:users:77"}).to_string(),
    );
    let o = session(&s, store.clone());
    o.set_active_account(Some(ME));
    assert!(o.is_connected());
    o.request(Method::Get, "me/likes", None).unwrap();
    let get = s.requests().into_iter().find(|r| r.path == "/api/me/likes").unwrap();
    assert_eq!(get.header("authorization"), Some("OAuth A2"));
}

/// A run on a copy of the database: the expired token is never spent at the broker, and
/// the stored token is left exactly as it was.
#[test]
fn without_refresh_an_expired_token_is_not_connected_and_untouched() {
    let s = MockServer::start();
    mock_broker(&s);
    s.json("GET", "api/me/likes", json!([]));
    let store = sync_store();
    let past = now_secs() as f64 - REFERENCE_DATE_OFFSET - 86_400.0;
    let stored =
        json!({"access": "OLD", "refresh": "R1", "expiresAt": past, "userURN": "soundcloud:users:77"}).to_string();
    store.set_value("official.token.77", &stored);
    let o = session(&s, store.clone()).without_refresh();
    o.set_active_account(Some(ME));
    assert!(o.request(Method::Get, "me/likes", None).is_err());
    o.load_identity();
    assert!(s.requests().iter().all(|r| !r.path.contains("refresh")), "the broker was never asked");
    assert_eq!(store.value("official.token.77").as_deref(), Some(stored.as_str()));
}

#[test]
fn concurrent_refreshes_share_one_broker_call() {
    let s = MockServer::start();
    mock_broker(&s);
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    s.on("POST", "nativecloud/refresh", move |_| {
        h.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        Reply::json(json!({"access_token": "A2", "refresh_token": "R2", "expires_in": 3600}))
    });
    s.json("GET", "api/x", json!({}));
    let store = sync_store();
    let past = now_secs() as f64 - REFERENCE_DATE_OFFSET - 10.0;
    store.set_value(
        "official.token.77",
        &json!({"access": "OLD", "refresh": "R1", "expiresAt": past, "userURN": "soundcloud:users:77"}).to_string(),
    );
    let o = session(&s, store);
    o.set_active_account(Some(ME));
    std::thread::scope(|sc| {
        for _ in 0..4 {
            sc.spawn(|| o.request(Method::Get, "x", None).unwrap());
        }
    });
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn tokens_belong_to_their_account() {
    let s = MockServer::start();
    mock_broker(&s);
    let store = sync_store();
    let o = connect(&s, store.clone());
    assert!(o.is_connected());
    // Switch to an account that never authorized: no token, no network.
    o.set_active_account(Some(88));
    assert!(!o.is_connected());
    s.clear_log();
    assert!(matches!(o.request(Method::Get, "me", None), Err(Error::OfficialNotConnected)));
    assert!(s.requests().is_empty());
    o.set_active_account(Some(ME));
    assert!(o.is_connected());
    o.disconnect();
    assert!(!o.is_connected() && store.value("official.token.77").is_none());
}

/// Adding an account authorizes *another* one while the active account is connected:
/// the new grant lands in its own account's slot, and the active account's connection
/// survives it (it used to be overwritten, then deleted when the identity moved).
#[test]
fn authorizing_another_account_keeps_the_active_ones_connection() {
    let s = MockServer::start();
    mock_broker(&s);
    let store = sync_store();
    let theirs = json!({"access": "B1", "refresh": "RB", "expiresAt": 9.0e9, "username": "other", "userURN": "soundcloud:users:88"});
    store.set_value("official.token.88", &theirs.to_string());
    let o = session(&s, store.clone());
    o.set_active_account(Some(88));
    assert!(o.is_connected());
    let url = url::Url::parse(&o.authorize_url().unwrap()).unwrap();
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    o.handle_callback(&format!("{APP_CALLBACK}?state={state}&code=the-code-123")).unwrap();
    assert_eq!(o.stored_user_id(), Some(ME), "the grant names the account it authorized");
    let kept: Value = serde_json::from_str(&store.value("official.token.88").unwrap()).unwrap();
    assert_eq!(kept["access"], "B1", "the active account's own connection is untouched");
    let added: Value = serde_json::from_str(&store.value("official.token.77").unwrap()).unwrap();
    assert_eq!(added["access"], "A1");
    // Staying on 88 (nothing switched): its own token is back in hand.
    o.set_active_account(Some(88));
    assert!(o.is_connected());
    assert_eq!(o.connected_username().as_deref(), Some("other"));
}

#[test]
fn legacy_global_token_moves_under_its_account() {
    let store = sync_store();
    let t = json!({"access": "L", "expiresAt": 9.0e9, "userURN": "soundcloud:users:5"}).to_string();
    store.set_value("official.token", &t);
    let o = OfficialSession::new(store.clone());
    assert!(store.value("official.token").is_none());
    assert_eq!(store.value("official.token.5").as_deref(), Some(t.as_str()));
    o.set_active_account(Some(5));
    assert!(o.is_connected());
}

#[test]
fn session_refresher_renews_the_api_v2_token() {
    let s = MockServer::start();
    s.on("GET", "me", |r| {
        if r.header("authorization") == Some("Bearer new") {
            Reply::json(json!({"id": 1}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    s.json("POST", "oauth/token", json!({"access_token": "new", "refresh_token": "r2"}));
    let client = Arc::new(
        ApiClient::new(Some("old".into())).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0),
    );
    let saved = Arc::new(Mutex::new(None));
    let sv = saved.clone();
    let r = Arc::new(
        SessionRefresher::new(client.clone(), Some("r1".into()))
            .with_token_url(&s.url("oauth/token"))
            .on_refreshed(move |a, rt| *sv.lock().unwrap() = Some((a.to_string(), rt.map(str::to_string)))),
    );
    r.install();
    assert_eq!(client.get("me", &[]).unwrap()["id"], 1);
    let form = s.requests().into_iter().find(|r| r.path == "/oauth/token").unwrap();
    assert_eq!(String::from_utf8_lossy(&form.body), "client_id=cid&grant_type=refresh_token&refresh_token=r1");
    assert_eq!(saved.lock().unwrap().clone(), Some(("new".into(), Some("r2".into()))));
    // Without a refresh token (imported browser session) it declines.
    assert!(!SessionRefresher::new(client, None).refresh());
}

#[test]
fn concurrent_401s_share_one_session_refresh() {
    let s = MockServer::start();
    s.on("GET", "me", |r| {
        if r.header("authorization") == Some("Bearer new") {
            Reply::json(json!({"id": 1}))
        } else {
            std::thread::sleep(std::time::Duration::from_millis(30));
            Reply::status_json(401, json!({}))
        }
    });
    s.on("POST", "oauth/token", |_| {
        std::thread::sleep(std::time::Duration::from_millis(150));
        Reply::json(json!({"access_token": "new", "refresh_token": "r2"}))
    });
    let client = Arc::new(
        ApiClient::new(Some("old".into())).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0),
    );
    let expired = Arc::new(AtomicUsize::new(0));
    let ex = expired.clone();
    let r = Arc::new(
        SessionRefresher::new(client.clone(), Some("r1".into())).with_token_url(&s.url("oauth/token")).on_expired(
            move || {
                ex.fetch_add(1, Ordering::SeqCst);
            },
        ),
    );
    r.install();
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let c = client.clone();
            std::thread::spawn(move || c.get("me", &[]).map(|j| j["id"].clone()))
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap().unwrap(), 1);
    }
    // One refresh for six requests, and a refresh token is spent only once.
    assert_eq!(s.count("POST", "/oauth/token"), 1);
    assert_eq!(expired.load(Ordering::SeqCst), 0);
}

#[test]
fn a_refused_refresh_expires_the_session_once_per_attempt() {
    let s = MockServer::start();
    s.on("GET", "me", |_| Reply::status_json(401, json!({})));
    s.on("POST", "oauth/token", |_| Reply::status_json(400, json!({"error": "invalid_grant"})));
    let client = Arc::new(ApiClient::new(Some("old".into())).with_base_url(s.base()).with_client_id("cid"));
    let expired = Arc::new(AtomicUsize::new(0));
    let ex = expired.clone();
    let r = Arc::new(
        SessionRefresher::new(client.clone(), Some("r1".into())).with_token_url(&s.url("oauth/token")).on_expired(
            move || {
                ex.fetch_add(1, Ordering::SeqCst);
            },
        ),
    );
    r.install();
    assert!(matches!(client.get("me", &[]), Err(Error::Http { status: 401, .. })));
    assert_eq!(expired.load(Ordering::SeqCst), 1);
    // A session without a refresh token (imported from a browser) is over at the first 401.
    let r = SessionRefresher::new(client, None).on_expired({
        let ex = expired.clone();
        move || {
            ex.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert!(!r.refresh());
    assert_eq!(expired.load(Ordering::SeqCst), 2);
}

/// Tokens in the SQLite cache's kv table (official.token.<id>).
mod on_cache {
    crate::test_stores::cache_backed!(
        browser_flow_through_the_broker,
        denied_and_failed_callbacks,
        a_401_refreshes_through_the_broker_and_rotates_the_refresh_token,
        expired_tokens_refresh_before_the_request,
        concurrent_refreshes_share_one_broker_call,
        tokens_belong_to_their_account,
        legacy_global_token_moves_under_its_account,
        session_refresher_renews_the_api_v2_token,
    );
}

#[test]
fn a_signed_in_browser_mints_the_connection_headlessly() {
    let s = MockServer::start();
    mock_broker(&s);
    // The authorize page: a session it accepts is answered with the callback at once.
    s.on_prefix("GET", "/authorize", |r| {
        assert_eq!(r.header("user-agent"), Some(super::MINT_UA));
        let state = r
            .path
            .split('?')
            .nth(1)
            .map(|q| url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "state").map(|(_, v)| v.into_owned()).unwrap_or_default())
            .unwrap_or_default();
        let accepted = r.header("cookie").is_some_and(|c| c.contains("oauth_token=web-token"));
        if accepted {
            Reply::status_json(302, json!({})).with_header("Location", &format!("https://vps.example/callback?state={state}&code=the-code-123"))
        } else {
            Reply::text(200, "<html><form action=\"/login\" method=\"post\"><input type=\"text\" name=\"email\"><input type=\"password\" name=\"password\"></form></html>")
        }
    });
    let o = session(&s, sync_store()).with_authorize_url(&s.url("authorize"));
    o.set_active_account(Some(ME));
    o.mint("oauth_token=web-token; other=1").unwrap();
    assert!(o.is_connected());
    assert_eq!(o.connected_username().as_deref(), Some("me"));
    // The exchange used the mint's own verifier (the mock demands the length).
    let token = s.requests().into_iter().find(|r| r.path == "/nativecloud/token").unwrap();
    assert_eq!(token.header("cookie"), None);
}

#[test]
fn a_first_time_consent_page_is_submitted_headlessly() {
    let s = MockServer::start();
    mock_broker(&s);
    s.on_prefix("GET", "/authorize", |_r| {
        Reply::text(200,
            "<html><body><form action=\"/consent?x=1&amp;y=2\" method=\"post\">\
             <input type=\"hidden\" name=\"csrf_token\" value=\"c&amp;1\"><input type=\"hidden\" name=\"approve\" value=\"yes\">\
             <input type=\"submit\" value=\"Allow\"></form></body></html>",
        )
        .with_header("Set-Cookie", "csrf=1")
    });
    s.on_prefix("POST", "/consent", |r| {
        assert!(r.header("cookie").unwrap().contains("oauth_token=web-token"));
        let body = String::from_utf8(r.body.clone()).unwrap();
        assert!(body.contains("csrf_token=c%261") && body.contains("approve=yes"));
        assert_eq!(r.header("content-type"), Some("application/x-www-form-urlencoded"));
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
    let o = session(&s, sync_store()).with_authorize_url(&s.url("authorize"));
    o.set_active_account(Some(ME));
    o.mint("oauth_token=web-token").unwrap();
    assert!(o.is_connected());
}

#[test]
fn whatever_needs_a_real_browser_says_so() {
    let s = MockServer::start();
    mock_broker(&s);
    s.on_prefix("GET", "/authorize", |r| {
        match r.header("cookie") {
            // A DataDome-style challenge.
            Some(c) if c.contains("stale") => Reply::status_json(403, json!({})),
            // A login page (the session isn't valid here): the browser's job.
            Some(_) => Reply::text(200, "<form action=\"/login\"><input type=\"password\" name=\"p\"></form>"),
            None => Reply::status_json(302, json!({})).with_header("Location", "https://www.soundcloud.com/login"),
        }
    });
    let o = session(&s, sync_store()).with_authorize_url(&s.url("authorize"));
    assert!(matches!(o.mint("oauth_token=stale"), Err(CallbackError::NeedsBrowser)));
    assert!(matches!(o.mint("oauth_token=expired"), Err(CallbackError::NeedsBrowser)));
    // A SoundCloud redirect without a code is followed (login pages bounce), and a page
    // with no form gives up quietly.
    assert!(matches!(o.mint(""), Err(CallbackError::NeedsBrowser)));
    assert!(!o.is_connected());
}

#[test]
fn the_consent_form_is_found_and_its_fields_unescaped() {
    let (action, fields) =
        consent_form("<form action=\"/consent?a=1&amp;b=2\" method=\"post\"><input type=\"hidden\" name=\"t\" value=\"v&amp;w\"><input type=\"submit\"></form>")
            .unwrap();
    assert_eq!(action, "/consent?a=1&b=2");
    assert_eq!(fields, vec![("t".into(), "v&w".into())]);
    assert!(consent_form("<form><input type=\"password\"></form>").is_none());
    assert!(consent_form("<html>no form</html>").is_none());
}
