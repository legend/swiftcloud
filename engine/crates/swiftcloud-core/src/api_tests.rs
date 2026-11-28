//! ApiClient against the loopback mock: paging, client_id refresh, retries, rate
//! limits, bot protection, re-auth.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::mock_http::{MockServer, Reply};

const NEW_ID: &str = "NEWNEWNEWNEWNEWNEWNEWNEWNEWNEW12";

fn client(server: &MockServer) -> ApiClient {
    ApiClient::new(Some("tok".into())).with_base_url(server.base()).with_client_id("cid").with_retry_delay_scale(0.0)
}

/// The official api takes a `client_id` as its own anonymous credential and then
/// ignores the Bearer header — so the connected token's reads go out without one.
#[test]
fn the_official_api_is_asked_without_a_client_id() {
    let c = ApiClient::new(Some("tok".into())).with_base_url(OFFICIAL_API).with_client_id("cid");
    let url = c.url("me", &[]);
    assert!(!url.contains("client_id"), "{url}");
    assert!(url.contains("linked_partitioning=1"));
    // A next page (an absolute url) keeps its params and gains none either.
    let next = c.with_current_client_id(&format!("{}me/likes/tracks?limit=200", OFFICIAL_API));
    assert!(!next.contains("client_id"), "{next}");
    assert!(next.contains("limit=200"));
}

#[test]
fn sends_standard_params_and_auth() {
    let s = MockServer::start();
    s.json("GET", "me", json!({"id": 1, "username": "me"}));
    let j = client(&s).get("me", &[]).unwrap();
    assert_eq!(j["id"], 1);
    let r = &s.requests()[0];
    assert_eq!(r.header("authorization"), Some("Bearer tok"));
    assert_eq!(r.header("user-agent"), Some(USER_AGENT));
    for (k, v) in
        [("client_id", "cid"), ("app_version", APP_VERSION), ("app_locale", "en"), ("linked_partitioning", "1")]
    {
        assert_eq!(r.q(k), Some(v), "{k}");
    }
}

/// A GraphQL write sent as the browser: its `datadome` cookie and User-Agent (which the
/// cookie is bound to) and the site as origin, beside the session's Bearer; the app's
/// own User-Agent doesn't go along.
#[test]
fn graphql_as_the_browser_sends_its_pass() {
    let s = MockServer::start();
    s.json("POST", "graphql", json!({"data": {"upsertInteraction": {"targetUrn": "x"}}}));
    let c = client(&s).with_graphql_url(&s.url("graphql"));
    let pass = crate::browser::GatePass { cookie: "dd-value".into(), user_agent: "Mozilla/5.0 Firefox/160.0".into() };
    let data = c.graphql_as("UpsertInteraction", "mutation X { x }", json!({}), &pass).unwrap();
    assert_eq!(data["upsertInteraction"]["targetUrn"], "x");
    let r = &s.requests()[0];
    assert_eq!(r.header("cookie"), Some("datadome=dd-value"));
    assert_eq!(r.header("user-agent"), Some("Mozilla/5.0 Firefox/160.0"));
    assert_eq!(r.header("origin"), Some("https://soundcloud.com"));
    assert_eq!(r.header("authorization"), Some("Bearer tok"));
    assert!(!format!("{pass:?}").contains("dd-value"), "Debug hides the cookie");
}

#[test]
fn pages_follow_next_href_and_swap_in_the_current_client_id() {
    let s = MockServer::start();
    let p2 = format!("{}?cursor=2&client_id=OLD", s.url("me/track_likes/ids"));
    let p3 = format!("{}?cursor=3&client_id=OLD", s.url("me/track_likes/ids"));
    let (p2c, p3c) = (p2.clone(), p3.clone());
    s.on("GET", "me/track_likes/ids", move |r| match r.q("cursor") {
        None => Reply::json(json!({"collection": [1, 2], "next_href": p2c})),
        Some("2") => Reply::json(json!({"collection": ["3"], "next_href": p3c})),
        _ => Reply::json(json!({"collection": [], "next_href": null})),
    });
    let c = client(&s);
    assert_eq!(c.all_ids("me/track_likes/ids", 200).unwrap(), vec![1, 2, 3]);
    let reqs = s.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].q("limit"), Some("200"));
    // A next_href signed with a stale id is re-signed with the current one.
    assert!(reqs[1..].iter().all(|r| r.q("client_id") == Some("cid")));

    // pages(): every page's collection, capped by max_pages.
    let mut seen = Vec::new();
    c.pages("me/track_likes/ids", &[], Some(2), |items| {
        seen.push(items.len());
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, vec![2, 1]);
}

#[test]
fn a_cursor_that_does_not_move_stops_the_walk() {
    let s = MockServer::start();
    let c = client(&s);
    let same = c.url("loop", &[("limit", "200")]);
    s.json("GET", "loop", json!({"collection": [1], "next_href": same}));
    assert_eq!(c.all_ids("loop", 200).unwrap(), vec![1]);
    assert_eq!(s.count("GET", "loop"), 1);
}

#[test]
fn stale_client_id_is_rescraped_once_on_401() {
    let s = MockServer::start();
    s.on("GET", "web/", |_| Reply::text(200, &format!("<script>window.__sc_env={{client_id:\"{NEW_ID}\"}}</script>")));
    // The api accepts only the good id — the check a scraped one must pass.
    s.on("GET", "tracks", |r| {
        if r.q("client_id") == Some(NEW_ID) {
            Reply::json(json!({}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    s.on("GET", "tracks/1", |r| {
        if r.q("client_id") == Some(NEW_ID) {
            Reply::json(json!({"id": 1, "title": "One"}))
        } else {
            Reply::status_json(401, json!({"error": "invalid client_id"}))
        }
    });
    let c = ApiClient::new(None).with_base_url(s.base()).with_web_base(&s.url("web/")).with_retry_delay_scale(0.0);
    assert_eq!(c.client_id(), FALLBACK_CLIENT_ID);
    assert_eq!(c.track(1).unwrap().title, "One");
    assert_eq!(c.client_id(), NEW_ID);
    assert_eq!(s.count("GET", "web/"), 1);
    // Scraped at most once per client: a later 401 is returned, not re-scraped.
    s.on("GET", "tracks/2", |_| Reply::status_json(401, json!({})));
    assert!(matches!(c.track(2), Err(Error::Http { status: 401, .. })));
    assert_eq!(s.count("GET", "web/"), 1);
}

/// A scraped id that the api refuses is not adopted: the page the id was read from may
/// be bot protection's own, holding a lookalike — the working id stays.
#[test]
fn a_scraped_id_is_adopted_only_when_the_api_accepts_it() {
    let s = MockServer::start();
    s.on("GET", "web/", |_| Reply::text(200, "<script>x={{client_id:\"0123456789abcdef0123456789abcdef\"}}</script>"));
    s.on("GET", "tracks", |r| {
        if r.q("client_id") == Some(FALLBACK_CLIENT_ID) {
            Reply::json(json!({}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    s.on("GET", "me/track_likes/ids", |_| Reply::status_json(401, json!({})));
    let c = ApiClient::new(None).with_base_url(s.base()).with_web_base(&s.url("web/")).with_retry_delay_scale(0.0);
    assert!(c.get("me/track_likes/ids", &[]).is_err(), "the 401 that asks for a re-scrape");
    assert_eq!(c.client_id(), FALLBACK_CLIENT_ID, "the lookalike never took over");
}

/// When the page scrape comes back empty — bot protection serving its challenge to the
/// app's request — the installed browser reader is asked instead (the desktop opens a
/// window the person passes the check in), and the id it brings home is adopted when the
/// api accepts it.
#[test]
fn the_installed_browser_reads_the_id_when_the_page_serves_a_challenge() {
    const BROWSER_ID: &str = "BROWSERBROWSERBROWSERBROWSER12";
    let s = MockServer::start();
    // The page is bot protection's own: no id anywhere in it.
    s.on("GET", "web/", |_| Reply::text(403, "<html>please finish the check</html>"));
    // The verify ask (`tracks?ids=1`) and the real read (`tracks/1`) only take the id the
    // browser read.
    s.on("GET", "tracks", |r| {
        if r.q("client_id") == Some(BROWSER_ID) {
            Reply::json(json!([]))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    s.on("GET", "tracks/1", |r| {
        if r.q("client_id") == Some(BROWSER_ID) {
            Reply::json(json!({"id": 1, "title": "One"}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    let c = ApiClient::new(None).with_base_url(s.base()).with_web_base(&s.url("web/")).with_retry_delay_scale(0.0);
    let reads = Arc::new(AtomicUsize::new(0));
    {
        let reads = reads.clone();
        c.set_client_id_scraper(Some(Arc::new(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(BROWSER_ID.to_string())
        })));
    }
    assert_eq!(c.track(1).unwrap().title, "One");
    assert_eq!(c.client_id(), BROWSER_ID);
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the window opened once");
}

/// A reader that comes back empty — the person closed the window, no browser installed —
/// leaves the working id alone and the request fails with its own answer.
#[test]
fn a_browser_reader_that_says_nothing_changes_nothing() {
    let s = MockServer::start();
    s.on("GET", "web/", |_| Reply::text(403, "<html>check</html>"));
    s.on("GET", "tracks", |r| {
        if r.q("client_id") == Some(FALLBACK_CLIENT_ID) {
            Reply::json(json!([]))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    s.on("GET", "tracks/1", |r| {
        if r.q("client_id") == Some(FALLBACK_CLIENT_ID) {
            Reply::json(json!({"id": 1, "title": "One"}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    let c = ApiClient::new(None).with_base_url(s.base()).with_web_base(&s.url("web/")).with_retry_delay_scale(0.0);
    c.set_client_id_scraper(Some(Arc::new(|| None)));
    assert_eq!(c.track(1).unwrap().title, "One", "the working id carries the read");
    assert_eq!(c.client_id(), FALLBACK_CLIENT_ID);
}

#[test]
fn unauthorized_handler_refreshes_and_retries_once() {
    let s = MockServer::start();
    s.on("GET", "me", |r| {
        if r.header("authorization") == Some("Bearer fresh") {
            Reply::json(json!({"id": 1}))
        } else {
            Reply::status_json(401, json!({}))
        }
    });
    let c = Arc::new(client(&s));
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let (c2, calls) = (Arc::downgrade(&c), calls.clone());
        c.set_unauthorized_handler(Some(Arc::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            c2.upgrade().map(|c| c.set_token(Some("fresh".into()))).is_some()
        })));
    }
    assert_eq!(c.get("me", &[]).unwrap()["id"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // A handler that can't restore the session: the 401 comes back, handler ran once.
    c.set_token(Some("dead".into()));
    c.set_unauthorized_handler(Some(Arc::new(|| false)));
    assert!(matches!(c.get("me", &[]), Err(Error::Http { status: 401, .. })));
    assert_eq!(s.count("GET", "me"), 2 + 1);
}

#[test]
fn retries_5xx_twice_then_fails() {
    let s = MockServer::start();
    s.sequence("GET", "flaky", vec![Reply::status_json(502, json!({})), Reply::json(json!({"ok": true}))]);
    let c = client(&s);
    assert_eq!(c.get("flaky", &[]).unwrap()["ok"], true);
    s.on("GET", "down", |_| Reply::status_json(503, json!({})));
    assert!(matches!(c.get("down", &[]), Err(Error::Http { status: 503, .. })));
    assert_eq!(s.count("GET", "down"), 3);
    // 4xx other than 401/403/429: no retry.
    s.on("GET", "gone", |_| Reply::status_json(404, json!({})));
    assert!(matches!(c.get("gone", &[]), Err(Error::Http { status: 404, .. })));
    assert_eq!(s.count("GET", "gone"), 1);
}

#[test]
fn rate_limits_are_waited_out_with_their_own_budget() {
    let s = MockServer::start();
    s.sequence(
        "GET",
        "busy",
        vec![
            Reply::status_json(429, json!({})).with_header("Retry-After", "1"),
            Reply::status_json(429, json!({})),
            Reply::json(json!({"ok": 1})),
        ],
    );
    let c = client(&s);
    assert_eq!(c.get("busy", &[]).unwrap()["ok"], 1);
    s.on("GET", "jammed", |_| Reply::status_json(429, json!({})).with_header("Retry-After", "3"));
    assert!(matches!(c.get("jammed", &[]), Err(Error::RateLimited { retry_after: Some(r) }) if r == 3.0));
    assert_eq!(s.count("GET", "jammed"), 5);
}

#[test]
fn bot_protection_is_never_retried() {
    let s = MockServer::start();
    s.on("GET", "dd", |_| Reply::status_json(403, json!({"url": "https://geo.captcha-delivery.com/x"})));
    s.on("GET", "dd2", |_| Reply::status_json(403, json!({})).with_header("x-datadome", "protected"));
    let c = client(&s);
    assert!(matches!(c.get("dd", &[]), Err(Error::BlockedByBotProtection)));
    assert!(matches!(c.get("dd2", &[]), Err(Error::BlockedByBotProtection)));
    assert_eq!(s.count("GET", "dd") + s.count("GET", "dd2"), 2);
}

#[test]
fn transport_errors_are_retried() {
    // Nothing listens on this port: connection refused on every attempt.
    let c = ApiClient::new(None).with_base_url("http://127.0.0.1:9/").with_client_id("x").with_retry_delay_scale(0.0);
    assert!(matches!(c.get("me", &[]), Err(Error::Transport(_))));
}

#[test]
fn writes_send_json_bodies_and_accept_empty_answers() {
    let s = MockServer::start();
    s.on("PUT", "users/1/track_likes/5", |_| Reply::empty(200));
    let c = client(&s);
    assert_eq!(c.put("users/1/track_likes/5", Some(&json!({"a": 1}))).unwrap(), Value::Null);
    let r = &s.requests()[0];
    assert_eq!((r.method.as_str(), r.json()), ("PUT", json!({"a": 1})));
    assert_eq!(r.header("content-type"), Some("application/json"));
}

#[test]
fn form_posts_skip_client_id_and_session_token() {
    let s = MockServer::start();
    s.json("POST", "oauth/token", json!({"access_token": "a"}));
    let c = client(&s);
    let j = c.post_form(&s.url("oauth/token"), &[("grant_type", "refresh_token"), ("refresh_token", "r t")]).unwrap();
    assert_eq!(j["access_token"], "a");
    let r = &s.requests()[0];
    assert!(r.q("client_id").is_none());
    assert!(r.header("authorization").is_none());
    assert_eq!(String::from_utf8_lossy(&r.body), "grant_type=refresh_token&refresh_token=r+t");
}

#[test]
fn debug_never_prints_the_token() {
    let c = ApiClient::new(Some("secret-token".into()));
    assert!(!format!("{c:?}").contains("secret"));
}
