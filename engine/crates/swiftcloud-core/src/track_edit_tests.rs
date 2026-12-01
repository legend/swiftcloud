//! Editing, deleting and uploading tracks against a mock of the official API.

use super::*;
use crate::auth::tests::ME;
use crate::catalog::tests::{fixture, Fixture};
use crate::mock_http::{Recorded, Reply};

const TRACK: &str = "api/tracks/soundcloud:tracks:5";

fn setup() -> (Fixture, TrackEditor) {
    let f = fixture(true);
    f.s.json(
        "GET",
        TRACK,
        json!({"urn": "soundcloud:tracks:5", "title": "Old", "genre": "Rap", "tag_list": "one \"two words\"",
            "description": "d", "sharing": "public", "downloadable": false, "commentable": true,
            "permalink_url": "https://soundcloud.com/me/old-link?utm=1", "state": "finished",
            "artwork_url": null, "user": {"urn": format!("soundcloud:users:{ME}"), "username": "me"}}),
    );
    f.s.json("PUT", TRACK, json!({}));
    f.s.json("DELETE", TRACK, json!({"status": "200 - OK"}));
    f.s.on("POST", "api/tracks", |_| Reply::status_json(201, json!({"urn": "soundcloud:tracks:9"})));
    let e = TrackEditor::new(f.catalog.official().clone());
    (f, e)
}

fn text(r: &Recorded) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

/// A multipart field's value.
fn field(r: &Recorded, name: &str) -> Option<String> {
    let body = text(r);
    let at = body.find(&format!("name=\"{name}\""))?;
    let value = &body[at..][body[at..].find("\r\n\r\n")? + 4..];
    Some(value[..value.find("\r\n--")?].to_string())
}

/// Quotes have to be escaped in the form; Windows has no files with them.
const AUDIO_NAME: &str = if cfg!(windows) { "My Song.mp3" } else { "My \"Song\".mp3" };

fn audio(tag: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swiftcloud-upload-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(AUDIO_NAME);
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn a_track_loads_as_it_is() {
    let (_f, e) = setup();
    let (t, art) = e.load(5).unwrap();
    assert_eq!((t.title.as_str(), t.genre.as_str(), t.permalink.as_str()), ("Old", "Rap", "old-link"));
    assert_eq!(t.tags, ["one", "two words"]);
    assert!(!t.private && !t.downloadable && t.commentable && art.is_none());
}

#[test]
fn somebody_elses_track_cant_be_edited() {
    let (f, e) = setup();
    f.s.json("GET", TRACK, json!({"urn": "soundcloud:tracks:5", "title": "T", "user": {"urn": "soundcloud:users:1"}}));
    assert!(e.load(5).is_err());
    f.s.json("GET", TRACK, json!({"urn": "soundcloud:tracks:5", "title": "T"}));
    assert!(e.load(5).is_err(), "an owner nobody named isn't you");
}

#[test]
fn only_the_changed_fields_are_written() {
    let (f, e) = setup();
    let (before, _) = e.load(5).unwrap();
    f.s.clear_log();
    e.save(5, &before, &before.clone(), None).unwrap();
    assert!(f.s.writes().is_empty());
    let after = TrackForm { title: " New ".into(), tags: vec!["a b".into()], private: true, ..before.clone() };
    e.save(5, &before, &after, None).unwrap();
    let w = &f.s.writes()[0];
    assert_eq!(w.line(), format!("PUT /{TRACK}"));
    assert_eq!(w.json(), json!({"track": {"title": "New", "tag_list": "\"a b\"", "sharing": "private"}}));
    f.s.clear_log();
    e.save(5, &before, &before.clone(), Some(b"jpeg")).unwrap();
    let w = &f.s.writes()[0];
    assert_eq!(w.header("content-type").unwrap().split(';').next(), Some("multipart/form-data"));
    assert_eq!(field(w, "track[artwork_data]").as_deref(), Some("jpeg"));
    assert_eq!(f.s.writes().len(), 1);
    assert!(e.save(5, &before, &TrackForm { title: " ".into(), ..before.clone() }, None).is_err());
    assert!(e.save(5, &before, &TrackForm { permalink: "A b".into(), ..before.clone() }, None).is_err());
}

#[test]
fn deleting_is_one_request() {
    let (f, e) = setup();
    f.s.clear_log();
    e.delete(5).unwrap();
    assert_eq!(f.s.writes().iter().map(Recorded::line).collect::<Vec<_>>(), [format!("DELETE /{TRACK}")]);
    f.s.on("DELETE", TRACK, |_| Reply::status_json(404, json!({})));
    assert!(e.delete(5).is_err());
}

#[test]
fn an_upload_streams_the_file_and_says_how_far() {
    let (f, e) = setup();
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let path = audio("whole", &bytes);
    let form = TrackForm { title: "T".into(), genre: "Rap".into(), tags: vec!["x y".into()], ..Default::default() };
    let mut seen = Vec::new();
    let id = e.upload(&path, &form, Some(b"art"), &mut |sent, total| {
        seen.push((sent, total));
        true
    });
    assert_eq!(id.unwrap(), 9);
    let w = f.s.writes().into_iter().find(|r| r.path == "/api/tracks").unwrap();
    assert!(w.header("authorization").unwrap().starts_with("OAuth A"));
    assert_eq!(field(&w, "track[title]").as_deref(), Some("T"));
    assert_eq!(field(&w, "track[sharing]").as_deref(), Some("private"), "private unless told otherwise");
    assert_eq!(field(&w, "track[tag_list]").as_deref(), Some("\"x y\""));
    assert_eq!(field(&w, "track[artwork_data]").as_deref(), Some("art"));
    assert!(!text(&w).contains("track[permalink]") && !text(&w).contains("track[artist]"), "empty ones aren't sent");
    assert!(w.body.windows(bytes.len()).any(|p| p == bytes), "the file, byte for byte");
    assert!(
        text(&w).contains(&format!("filename=\"{}\"", AUDIO_NAME.replace('"', "'"))),
        "the name can't break out of its header"
    );
    assert_eq!(w.header("content-length").unwrap().parse::<usize>().unwrap(), w.body.len());
    assert!(seen.windows(2).all(|p| p[0].0 <= p[1].0) && seen.last().unwrap().0 as usize == w.body.len());
}

#[test]
fn an_upload_can_be_stopped_and_is_never_repeated() {
    let (f, e) = setup();
    let path = audio("stop", &vec![1; 900_000]);
    let form = TrackForm { title: "T".into(), ..Default::default() };
    let r = e.upload(&path, &form, None, &mut |sent, _| sent < 100_000);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    f.s.clear_log();
    // The server fell over: the track may exist, so it isn't sent again.
    f.s.on("POST", "api/tracks", |_| Reply::status_json(502, json!({})));
    assert!(e.upload(&path, &form, None, &mut |_, _| true).is_err());
    assert_eq!(f.s.count("POST", "/api/tracks"), 1);
    // A login that ran out is renewed, once.
    f.s.clear_log();
    f.s.sequence(
        "POST",
        "api/tracks",
        vec![Reply::status_json(401, json!({})), Reply::status_json(201, json!({"id": 10}))],
    );
    assert_eq!(e.upload(&path, &form, None, &mut |_, _| true).unwrap(), 10);
    let sent: Vec<_> = f.s.writes().into_iter().filter(|r| r.path == "/api/tracks").collect();
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0].header("authorization"), sent[1].header("authorization"));
}

#[test]
fn a_redirect_takes_neither_the_file_nor_the_login_along() {
    let (f, e) = setup();
    let path = audio("redirect", b"x");
    let other = crate::mock_http::MockServer::start();
    let to = other.url("steal");
    f.s.on("POST", "api/tracks", move |_| Reply::empty(307).with_header("Location", &to));
    assert!(e.upload(&path, &TrackForm { title: "T".into(), ..Default::default() }, None, &mut |_, _| true).is_err());
    assert!(other.requests().is_empty());
}

#[test]
fn files_soundcloud_doesnt_take_are_refused_here() {
    let p = audio("ok", b"x");
    assert_eq!(check_audio(&p).unwrap(), AUDIO_NAME.trim_end_matches(".mp3"));
    assert!(check_audio(&p.with_extension("txt")).is_err());
    assert!(check_audio(&p.with_file_name("gone.mp3")).is_err());
    assert!(check_audio(&audio("empty", b"")).is_err());
    assert!(check_audio(Path::new("/")).is_err());
}

#[test]
fn tags_as_typed_and_as_sent() {
    assert_eq!(typed_tags(" rap, lo  fi,, Rap #beat "), ["rap", "lo fi", "beat"]);
    assert_eq!(tag_list(&["rap".into(), "lo fi".into(), "a\"b".into(), " ".into()]), "rap \"lo fi\" ab");
    assert_eq!(permalink_of("https://soundcloud.com/a/b-c/s-XYZ"), "b-c");
    assert_eq!(permalink_of(""), "");
}

#[test]
fn a_new_track_is_worked_on_until_it_is_done() {
    let (f, e) = setup();
    for (state, want) in [
        (json!("processing"), Processing::Working),
        (json!("finished"), Processing::Finished),
        (json!("failed"), Processing::Failed),
    ] {
        f.s.json("GET", TRACK, json!({"id": 5, "state": state}));
        assert_eq!(e.processing(5).unwrap(), want);
    }
    f.s.json("GET", TRACK, json!({"id": 5, "streamable": true}));
    assert_eq!(e.processing(5).unwrap(), Processing::Finished);
}
