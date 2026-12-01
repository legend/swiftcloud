//! Every write of the profile editor, request by request, against a mock.

use super::*;
use crate::mock_http::{MockServer, Recorded, Reply};

fn setup() -> (MockServer, ProfileEditor) {
    let s = MockServer::start();
    let me = Arc::new(std::sync::Mutex::new(
        json!({"id": 77, "username": "Me", "permalink": "me-77", "first_name": "Ada", "last_name": "L",
            "city": "Bern", "country_code": "CH", "description": "hi", "verified": true,
            "avatar_url": "https://i1.sndcdn.com/avatars-1-large.jpg",
            "visuals": {"visuals": [{"visual_url": "https://i1.sndcdn.com/visuals-1-original.jpg"}]},
            "primary_email": "never@kept.example", "likes_count": 4}),
    ));
    let now = me.clone();
    s.on("GET", "me", move |_| Reply::json(now.lock().unwrap().clone()));
    s.json(
        "GET",
        "users/soundcloud:users:77/web-profiles",
        json!([{"url": "https://x.com/me", "title": "X", "network": "twitter", "username": "me"}]),
    );
    s.on("GET", "resolve", |_| Reply::status_json(404, json!({})));
    // As SoundCloud does it: {} whatever becomes of it.
    s.on("PUT", "me", move |r| {
        let new = r.json();
        if new["city"] != "" {
            me.lock().unwrap().as_object_mut().unwrap().extend(new.as_object().unwrap().clone());
        }
        Reply::json(json!({}))
    });
    s.json("POST", "users/soundcloud:users:77/web-profiles", json!([]));
    let client =
        ApiClient::new(Some("tok".into())).with_base_url(s.base()).with_client_id("cid").with_retry_delay_scale(0.0);
    let mut editor = ProfileEditor::new(Arc::new(client));
    editor.check_every = Duration::from_millis(5);
    (s, editor)
}

fn lines(s: &MockServer) -> Vec<String> {
    s.writes().iter().map(Recorded::line).collect()
}

#[test]
fn it_loads_what_the_site_edits() {
    let (_s, e) = setup();
    let p = e.load().unwrap();
    assert_eq!((p.id, p.username.as_str(), p.permalink.as_str()), (77, "Me", "me-77"));
    assert_eq!((p.city.as_str(), p.country_code.as_str(), p.verified), ("Bern", "CH", true));
    assert!(p.avatar_url.is_some() && p.banner_url.is_some());
    assert_eq!(p.links, [Link { title: "X".into(), url: "https://x.com/me".into(), network: "twitter".into() }]);
    assert!(p.problems().is_empty());
}

#[test]
fn only_what_changed_is_written() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    e.save(&before, &before.clone()).unwrap();
    assert!(lines(&s).is_empty(), "nothing changed, nothing written");
    let after = Profile { city: " Basel ".into(), country_code: String::new(), ..before.clone() };
    e.save(&before, &after).unwrap();
    assert_eq!(lines(&s), ["PUT /me"], "the links are left alone");
    let w = &s.writes()[0];
    assert_eq!(
        w.json(),
        json!({"city": "Basel", "country_code": null, "first_name": "Ada", "last_name": "L",
            "description": "hi", "permalink": "me-77", "username": "Me"}),
        "the site's seven, and nothing else of the account"
    );
    assert_eq!(w.header("authorization"), Some("Bearer tok"));
    // The same address needs no asking whether it is free.
    assert_eq!(s.count("GET", "/resolve"), 0);
}

#[test]
fn links_are_a_write_of_their_own() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    let mut after = before.clone();
    after.links.push(Link { title: "Shop".into(), url: "me.bandcamp.com".into(), ..Default::default() });
    after.links.push(Link { title: "Mail".into(), url: "me@example.com".into(), ..Default::default() });
    after.links.push(Link::default());
    e.save(&before, &after).unwrap();
    assert_eq!(lines(&s), ["POST /users/soundcloud:users:77/web-profiles"]);
    assert_eq!(
        s.writes()[0].json(),
        json!([
            {"url": "https://x.com/me", "title": "X", "network": "twitter"},
            {"url": "https://me.bandcamp.com", "title": "Shop", "network": "bandcamp"},
            {"url": "me@example.com", "title": "Mail", "network": "email"},
        ])
    );
    let mut none = before.clone();
    none.links.clear();
    e.save(&before, &none).unwrap();
    assert_eq!(s.writes()[1].json(), json!([]));
}

#[test]
fn a_taken_address_and_bad_fields_write_nothing() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    s.json("GET", "resolve", json!({"kind": "user", "id": 5}));
    let err = e.save(&before, &Profile { permalink: "taken".into(), ..before.clone() }).unwrap_err();
    assert!(err.to_string().contains("already in use"), "{err}");
    assert_eq!(s.requests().last().unwrap().q("url"), Some("https://soundcloud.com/taken"));
    for bad in [
        Profile { username: "  ".into(), ..before.clone() },
        Profile { username: "x".repeat(51), ..before.clone() },
        Profile { first_name: "é".repeat(36), ..before.clone() },
        Profile { city: "x".repeat(36), ..before.clone() },
        Profile { country_code: "ZZ".into(), ..before.clone() },
        Profile {
            links: vec![Link { title: "a".into(), url: "javascript://x.y".into(), ..Default::default() }],
            ..before.clone()
        },
        Profile { links: vec![Link { url: "https://a.b".into(), ..Default::default() }], ..before.clone() },
    ] {
        assert!(e.save(&before, &bad).is_err(), "{bad:?}");
    }
    assert!(lines(&s).is_empty());
    // Couldn't be found out: not written either.
    s.on("GET", "resolve", |_| Reply::status_json(403, json!({})));
    assert!(e.save(&before, &Profile { permalink: "other".into(), ..before.clone() }).is_err());
    assert!(lines(&s).is_empty());
}

#[test]
fn the_sites_rules_for_an_address() {
    for ok in ["abc", "a-b_c9", "me-77", "x".repeat(25).as_str()] {
        assert_eq!(permalink_problem(ok), None, "{ok}");
    }
    for bad in ["", "ab", "-abc", "abc_", "a--b", "a_-b", "Abc", "a b", "é-é", "a/b", "upload", "you", "settings"] {
        assert!(permalink_problem(bad).is_some(), "{bad}");
    }
    assert!(permalink_problem(&"x".repeat(26)).is_some());
}

#[test]
fn links_and_their_networks() {
    for (typed, url, network) in [
        ("instagram.com/a", "https://instagram.com/a", "instagram"),
        ("http://www.youtube.com/@a", "http://www.youtube.com/@a", "youtube"),
        ("a@b.co", "a@b.co", "email"),
        ("example.org", "https://example.org", "personal"),
        ("notinstagram.com", "https://notinstagram.com", "personal"),
    ] {
        assert_eq!(normal_link(typed).as_deref(), Some(url));
        assert_eq!(network_of(url), network, "{url}");
    }
    for bad in ["", "hello", "ftp://a.b", "javascript:alert(1)", "a b.com", "https://", "@b.co", "a@b"] {
        assert_eq!(normal_link(bad), None, "{bad}");
    }
}

#[test]
fn pictures_are_set_and_removed() {
    let (s, e) = setup();
    s.json("PUT", "me/profile/avatar", json!({"avatar_url": "https://i1.sndcdn.com/avatars-2-large.jpg"}));
    s.json("DELETE", "me/profile/avatar", json!({}));
    s.json("DELETE", "visuals", json!({}));
    assert!(e.set_avatar(b"picture").unwrap().unwrap().contains("avatars-2"));
    e.remove_avatar().unwrap();
    e.remove_banner().unwrap();
    assert_eq!(lines(&s), ["PUT /me/profile/avatar", "DELETE /me/profile/avatar", "DELETE /visuals"]);
    assert_eq!(s.writes()[0].json(), json!({"image_data": "cGljdHVyZQ=="}));
}

/// The store is somebody else's host: it gets the permit's fields and the file, never the login.
#[test]
fn a_banner_goes_to_the_store_and_then_to_the_profile() {
    let (s, e) = setup();
    let store = MockServer::start();
    let url = store.url("bucket/");
    s.json(
        "GET",
        "presign/visuals",
        json!({"url": url, "fields": {"key": "k/1.jpg", "policy": "p", "acl": "private"}}),
    );
    store.on("POST", "bucket/", |_| Reply::text(201, "<PostResponse/>"));
    s.json("POST", "visuals", json!({"image_url": "x"}));
    e.set_banner(b"\xff\xd8banner").unwrap();
    let up = &store.writes()[0];
    assert_eq!(up.header("authorization"), None);
    assert!(up.query.is_empty() && !String::from_utf8_lossy(&up.body).contains("tok"));
    let body = String::from_utf8_lossy(&up.body).into_owned();
    let at = |part: &str| body.find(&format!("name=\"{part}\"")).unwrap_or_else(|| panic!("no {part}"));
    assert!(at("key") < at("file") && at("policy") < at("file"), "the file is last");
    assert!(body.contains("Content-Type: image/jpeg"));
    assert_eq!(s.writes()[0].line(), "POST /visuals");
    assert_eq!(s.writes()[0].json(), json!({"image_url": format!("{url}k/1.jpg")}));
    assert_eq!(
        s.requests().iter().find(|r| r.path == "/presign/visuals").unwrap().q("contentType"),
        Some("image/jpeg")
    );
    // A store that refuses leaves the profile as it is.
    store.on("POST", "bucket/", |_| Reply::text(403, "<Error/>"));
    assert!(e.set_banner(b"x").is_err());
    assert!(e.set_banner(&vec![0; BANNER_BYTES + 1]).is_err());
    assert_eq!(s.writes().len(), 1);
    // Never in the clear, never to a permit that makes no sense.
    for permit in [json!({"url": "http://store.example/", "fields": {"key": "k"}}), json!({"url": url}), json!({})] {
        s.json("GET", "presign/visuals", permit);
        assert!(e.set_banner(b"x").is_err());
    }
    assert_eq!(s.writes().len(), 1);
}

/// Bot protection answered: one try, and that's that.
#[test]
fn a_gated_write_is_not_tried_again() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    s.on("PUT", "me", |_| Reply::status_json(403, json!({"url": "https://geo.captcha-delivery.com/x"})));
    let err = e.save(&before, &Profile { city: "B".into(), ..before.clone() }).unwrap_err();
    assert!(matches!(err, Error::BlockedByBotProtection), "{err:?}");
    assert_eq!(s.count("PUT", "/me"), 1);
}

#[test]
fn signed_out_nothing_is_asked() {
    let s = MockServer::start();
    let e = ProfileEditor::new(Arc::new(ApiClient::new(None).with_base_url(s.base())));
    assert!(matches!(e.load(), Err(Error::NotAuthenticated)));
    assert!(e.set_avatar(b"x").is_err() && e.remove_banner().is_err() && e.set_banner(b"x").is_err());
    assert!(s.requests().is_empty());
}

#[test]
fn every_country_has_a_code_and_a_name() {
    let mut seen = std::collections::HashSet::new();
    for (code, name) in crate::countries::COUNTRIES {
        assert!(code.len() == 2 && !name.is_empty() && seen.insert(code), "{code}");
    }
    assert_eq!(crate::countries::name_of("CH"), Some("Switzerland"));
}

#[test]
fn what_was_already_so_keeps_nothing_from_being_saved() {
    let old = Profile {
        username: "x".repeat(60),
        permalink: "me".into(),
        links: vec![Link { url: "ftp://odd".into(), ..Default::default() }],
        ..Default::default()
    };
    let new = Profile { city: "Lyon".into(), ..old.clone() };
    assert!(!new.problems().is_empty());
    assert!(new.new_problems(&old).is_empty());
    let new = Profile { permalink: "mo".into(), ..old.clone() };
    assert_eq!(new.new_problems(&old).len(), 1);
}

#[test]
fn no_city_is_null_and_a_save_that_does_not_show_is_said() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    let after = Profile { city: " ".into(), ..before.clone() };
    e.save(&before, &after).unwrap();
    assert_eq!(s.writes()[0].json()["city"], Value::Null);
    assert_eq!(e.load().unwrap().city, "");
    // An answer that says yes, and a profile that stays as it was.
    s.json("PUT", "me", json!({}));
    let now = e.load().unwrap();
    let err = e.save(&now, &Profile { description: "x".into(), ..now.clone() }).unwrap_err();
    assert!(err.to_string().contains("doesn't show them"), "{err}");
    assert_eq!(s.count("PUT", "/me"), 2, "never sent again by itself");
}

#[test]
fn an_edit_is_put_onto_the_profile_as_it_is_now() {
    let link = |u: &str| Link { url: u.into(), title: "t".into(), ..Default::default() };
    let p = |city: &str, bio: &str, at: &str| Profile {
        id: 1,
        city: city.into(),
        description: bio.into(),
        modified: at.into(),
        links: vec![link("a")],
        ..Default::default()
    };
    let before = p("Bern", "old", "2026-01-01T00:00:00Z");
    let after = Profile { city: "Basel".into(), ..before.clone() };
    // Somebody changed the bio since: it stays, and the city is this edit's.
    let m = merged(&before, &after, p("Bern", "new", "2026-02-01T00:00:00Z"));
    assert_eq!((m.after.city.as_str(), m.after.description.as_str()), ("Basel", "new"));
    assert_eq!((m.before.description.as_str(), m.conflicts.len()), ("new", 0));
    // The same field.
    let m = merged(&before, &after, p("Lyon", "old", "2026-02-01T00:00:00Z"));
    assert_eq!((m.after.city.as_str(), m.conflicts), ("Basel", vec!["city"]));
    // To the same: the save is there already.
    let m = merged(&before, &after, p("Basel", "old", "2026-02-01T00:00:00Z"));
    assert!(m.conflicts.is_empty() && m.before.city == "Basel");
    // An old copy, or the same: what the form had is the newer.
    for at in ["2025-12-01T00:00:00Z", "2026-01-01T00:00:00Z", ""] {
        let m = merged(&before, &after, p("Older", "older", at));
        assert_eq!((m.after.city.as_str(), m.after.description.as_str()), ("Basel", "old"), "{at}");
        assert!(m.conflicts.is_empty());
    }
    // Links: kept when they weren't touched, asked about when both did.
    let mut now = before.clone();
    now.links = vec![link("a"), link("b")];
    let m = merged(&before, &after, now.clone());
    assert_eq!((m.after.links.len(), m.conflicts.len()), (2, 0));
    let mine = Profile { links: vec![link("c")], ..before.clone() };
    let m = merged(&before, &mine, now);
    assert_eq!((m.after.links.clone(), m.conflicts), (vec![link("c")], vec!["links"]));
}

#[test]
fn a_merge_reads_the_profile_and_writes_nothing() {
    let (s, e) = setup();
    let before = e.load().unwrap();
    let after = Profile { description: "x".into(), ..before.clone() };
    let m = e.merge(&before, &after).unwrap();
    assert!(m.conflicts.is_empty() && s.writes().is_empty());
    e.save(&m.before, &m.after).unwrap();
    assert_eq!(e.load().unwrap().description, "x");
    assert!(e.merge(&Profile { id: 5, ..before }, &after).is_err(), "another account's");
}
