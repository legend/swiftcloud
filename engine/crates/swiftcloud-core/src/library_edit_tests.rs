//! PlaylistLibrary against a stateful fake: api-v2 reads (`/playlists/<id>`, the user's
//! listing) and official-API writes (`/api/playlists…`) share one in-memory model, so
//! every edit's exact request sequence can be asserted and its result re-read.

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::catalog::tests::{fixture, Fixture};
use crate::mock_http::{shapes, MockServer, Recorded, Reply};
use crate::playlist_parts as parts;
use crate::sync::fixed_account;

const ME: i64 = crate::auth::tests::ME;
const PL: &str = "/api/playlists/soundcloud:playlists:";

#[derive(Clone)]
struct FakePlaylist {
    title: String,
    sharing: String,
    description: Option<String>,
    ids: Vec<i64>,
    set_type: Option<String>,
}

type Model = Arc<Mutex<(BTreeMap<i64, FakePlaylist>, i64)>>;

fn playlist_json(id: i64, p: &FakePlaylist) -> Value {
    let mut j = shapes::playlist(id, &p.title, ME, &p.ids);
    j["sharing"] = json!(p.sharing);
    j["description"] = json!(p.description);
    if let Some(t) = &p.set_type {
        j["is_album"] = json!(t != "playlist");
    }
    j
}

fn ids_of(body: &Value) -> Option<Vec<i64>> {
    body["tracks"].as_array().map(|a| a.iter().filter_map(|t| t["urn"].as_str().and_then(urn::numeric)).collect())
}

fn id_in_path(r: &Recorded, prefix: &str) -> Option<i64> {
    r.path.strip_prefix(prefix)?.parse().ok()
}

fn install_fake(s: &MockServer) -> Model {
    let model: Model = Arc::new(Mutex::new((BTreeMap::new(), 1000)));
    s.on("GET", "tracks", |r| {
        let items: Vec<Value> =
            r.q("ids").unwrap_or("").split(',').filter_map(|x| x.parse().ok()).map(shapes::track).collect();
        Reply::json(Value::Array(items))
    });
    let m = model.clone();
    s.on_prefix("GET", "playlists/", move |r| {
        let st = m.lock().unwrap();
        match id_in_path(r, "/playlists/").and_then(|id| st.0.get(&id).map(|p| playlist_json(id, p))) {
            Some(j) => Reply::json(j),
            None => Reply::status_json(404, json!({})),
        }
    });
    let m = model.clone();
    s.on("GET", &format!("users/{ME}/playlists"), move |_| {
        let st = m.lock().unwrap();
        Reply::json(json!({"collection": st.0.iter().rev().map(|(id, p)| playlist_json(*id, p)).collect::<Vec<_>>()}))
    });
    s.json("GET", &format!("users/{ME}/playlist_likes"), json!({"collection": []}));
    let m = model.clone();
    s.on("POST", "api/playlists", move |r| {
        let b = r.json()["playlist"].clone();
        let mut st = m.lock().unwrap();
        st.1 += 1;
        let id = st.1;
        st.0.insert(
            id,
            FakePlaylist {
                title: b["title"].as_str().unwrap_or("").into(),
                sharing: b["sharing"].as_str().unwrap_or("public").into(),
                description: b["description"].as_str().map(str::to_string),
                ids: ids_of(&b).unwrap_or_default(),
                set_type: b["set_type"].as_str().map(str::to_string),
            },
        );
        // The official API names objects by urn.
        Reply::status_json(201, json!({"urn": urn::playlist(id), "title": b["title"]}))
    });
    let m = model.clone();
    s.on_prefix("PUT", PL, move |r| {
        let b = r.json()["playlist"].clone();
        let mut st = m.lock().unwrap();
        let Some(p) = id_in_path(r, PL).and_then(|id| st.0.get_mut(&id)) else {
            return Reply::status_json(404, json!({}));
        };
        if let Some(ids) = ids_of(&b) {
            p.ids = ids;
        }
        if let Some(t) = b["title"].as_str() {
            p.title = t.into();
        }
        if let Some(t) = b["sharing"].as_str() {
            p.sharing = t.into();
        }
        if let Some(t) = b["description"].as_str() {
            p.description = Some(t.into());
        }
        Reply::json(json!({}))
    });
    let m = model.clone();
    s.on_prefix("DELETE", PL, move |r| {
        let removed = id_in_path(r, PL).and_then(|id| m.lock().unwrap().0.remove(&id));
        if removed.is_some() {
            Reply::empty(200)
        } else {
            Reply::status_json(404, json!({}))
        }
    });
    model
}

fn put(model: &Model, id: i64, title: &str, ids: Vec<i64>, description: Option<String>) {
    model
        .lock()
        .unwrap()
        .0
        .insert(id, FakePlaylist { title: title.into(), sharing: "public".into(), description, ids, set_type: None });
}

fn setup() -> (Fixture, Model, PlaylistLibrary) {
    let f = fixture(true);
    let model = install_fake(&f.s);
    let lib = PlaylistLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    (f, model, lib)
}

/// The playlists' own addresses answer 404, as SoundCloud's do for private ones; only the
/// account's listing has them, as it was `lag` writes ago.
fn hide(f: &Fixture, model: &Model) -> Arc<Mutex<Vec<Value>>> {
    f.s.on_prefix("GET", "playlists/", |_| Reply::status_json(404, json!({})));
    let listed = Arc::new(Mutex::new(Vec::new()));
    relist(model, &listed);
    let l = listed.clone();
    f.s.on("GET", &format!("users/{ME}/playlists"), move |_| {
        Reply::json(json!({"collection": l.lock().unwrap().clone()}))
    });
    listed
}

/// The listing catches up.
fn relist(model: &Model, listed: &Mutex<Vec<Value>>) {
    *listed.lock().unwrap() = model.lock().unwrap().0.iter().map(|(id, p)| playlist_json(*id, p)).collect();
}

fn ids_in(model: &Model, id: i64) -> Vec<i64> {
    model.lock().unwrap().0[&id].ids.clone()
}

#[test]
fn a_private_playlist_is_read_and_edited_through_the_accounts_listing() {
    let (f, model, lib) = setup();
    put(&model, 1, "Mine", vec![1, 2], None);
    let listed = hide(&f, &model);
    lib.refresh();
    assert_eq!(lib.full(1, 0).unwrap().track_ids, vec![1, 2]);
    lib.add(&[3], 1).unwrap();
    assert_eq!(ids_in(&model, 1), vec![1, 2, 3]);
    assert_eq!(lib.playlist(1).unwrap().track_ids, vec![1, 2, 3], "shown at once, though the listing is late");
    relist(&model, &listed);
    lib.set_privacy(1, true).unwrap();
    assert_eq!(model.lock().unwrap().0[&1].sharing, "private");
    lib.rename(1, "Ours").unwrap();
    assert_eq!(lib.playlist(1).unwrap().title, "Ours");
    // Someone else's (or a deleted one) is still not found.
    assert!(matches!(lib.full(99, 0), Err(Error::Http { status: 404, .. })));
    assert!(lib.add(&[1], 99).is_err());
}

/// The listing answers with the past for a while: an edit built on it would undo the last.
#[test]
fn quick_edits_of_a_private_playlist_keep_each_other() {
    let (f, model, lib) = setup();
    put(&model, 1, "Mine", vec![1], None);
    hide(&f, &model);
    lib.refresh();
    lib.add(&[2], 1).unwrap();
    lib.add(&[3], 1).unwrap();
    lib.remove(&HashSet::from([1]), 1).unwrap();
    assert_eq!(ids_in(&model, 1), vec![2, 3]);
    assert_eq!(lib.playlist(1).unwrap().track_ids, vec![2, 3]);
    lib.set_privacy(1, true).unwrap();
    lib.add(&[4], 1).unwrap();
    assert_eq!(ids_in(&model, 1), vec![2, 3, 4]);
}

#[test]
fn a_private_playlist_can_be_created_before_the_listing_has_it() {
    let (f, model, lib) = setup();
    hide(&f, &model);
    let p = lib.create("New", true, &[5, 6]).unwrap();
    assert_eq!((p.title.as_str(), p.track_ids.clone()), ("New", vec![5, 6]));
    lib.add(&[7], p.id).unwrap();
    assert_eq!(ids_in(&model, p.id), vec![5, 6, 7]);
    // Long ones too, parts and all.
    let long = lib.create("Long", true, &(1..=700).collect::<Vec<_>>()).unwrap();
    assert_eq!(long.track_ids.len(), 700);
    lib.add(&[701], long.id).unwrap();
    assert_eq!(lib.playlist(long.id).unwrap().track_ids.len(), 701);
}

/// A private playlist the listing has only some of is never written back.
#[test]
fn a_partial_listing_of_a_private_playlist_refuses_to_save() {
    let (f, model, lib) = setup();
    put(&model, 1, "Mine", vec![1, 2, 3], None);
    let listed = hide(&f, &model);
    listed.lock().unwrap()[0]["tracks"].as_array_mut().unwrap().pop();
    assert!(lib.add(&[4], 1).is_err());
    assert_eq!(ids_in(&model, 1), vec![1, 2, 3]);
    assert!(f.s.writes().is_empty());
}

/// A 800-track "Big": main 1 (500) + part 2 "(1 of 1 - UBC)" (300), marked.
fn big(model: &Model) -> Vec<i64> {
    let all: Vec<i64> = (1..=800).collect();
    put(model, 1, "Big", all[..500].to_vec(), None);
    put(model, 2, "Big (1 of 1 - UBC)", all[500..].to_vec(), Some(parts::description("Big", 1)));
    all
}

fn writes(s: &MockServer) -> Vec<String> {
    s.writes().iter().map(Recorded::line).collect()
}

fn body(r: &Recorded) -> Value {
    r.json()["playlist"].clone()
}

/// The rules are `playlist_parts`'s (tested there against CoreKitCLI `parts-unit`);
/// here: the dto-facing wrappers read them the same way.
#[test]
fn parts_rules_reach_the_dto_playlists() {
    let p = |id: i64, title: &str, ids: &[i64]| Playlist::from_json(&shapes::playlist(id, title, ME, ids)).unwrap();
    assert!(is_part(&p(1, "hits (2 of 3 - UBC)", &[])) && !is_part(&p(2, "hits (2 of 3)", &[])));
    let merged = merge_parts(&p(3, "hits", &[1, 2]), &[p(4, "hits (1 of 1 - UBC)", &[3])]);
    assert_eq!((merged.track_ids, merged.track_count), (vec![1, 2, 3], 3));
    assert_eq!(merged.tracks.len(), 3, "hydrated tracks follow the ids");
    let d = parts::description("hits", 42);
    assert!(d.starts_with("Continues \u{201c}hits\u{201d}: SoundCloud playlists hold 500 tracks"));
    assert_eq!(parts::main_id_from_description(Some(&d)), Some(42));
}

#[test]
fn grouping_prefers_the_marker_over_the_title() {
    let mk = |id: i64, title: &str, desc: Option<String>| {
        let mut j = shapes::playlist(id, title, ME, &[id]);
        j["description"] = json!(desc);
        Playlist::from_json(&j).unwrap()
    };
    let list = vec![
        mk(1, "Same", None),
        mk(2, "Same", None),
        mk(3, "Same (1 of 1 - UBC)", Some(parts::description("Same", 2))),
        mk(4, "Other (2 of 2 - UBC)", None),
        mk(5, "Other", None),
        mk(6, "Other (1 of 2 - UBC)", None),
        mk(7, "Orphan (1 of 1 - UBC)", None),
    ];
    let g = group_parts(&list);
    assert_eq!(g[&2].iter().map(|p| p.id).collect::<Vec<_>>(), vec![3]);
    assert_eq!(g[&5].iter().map(|p| p.id).collect::<Vec<_>>(), vec![6, 4], "ordered by k");
    assert!(!g.contains_key(&1) && g.len() == 2);
}

#[test]
fn creating_a_1034_track_playlist_makes_two_parts() {
    let (f, model, lib) = setup();
    let ids: Vec<i64> = (1..=1034).chain([5, 6]).collect(); // duplicates are dropped
    let p = lib.create("hits", true, &ids).unwrap();
    let w = f.s.writes();
    assert_eq!(writes(&f.s), vec!["POST /api/playlists"; 3]);
    let (main, p1, p2) = (body(&w[0]), body(&w[1]), body(&w[2]));
    assert_eq!((main["title"].as_str(), main["sharing"].as_str()), (Some("hits"), Some("private")));
    assert_eq!(ids_of(&main).unwrap(), (1..=500).collect::<Vec<_>>());
    assert_eq!(main["tracks"][0], json!({"urn": "soundcloud:tracks:1"}));
    assert_eq!(p1["title"], "hits (1 of 2 - SC)");
    assert_eq!(p2["title"], "hits (2 of 2 - SC)");
    assert_eq!(p1["sharing"], "private", "parts share the main's privacy");
    assert_eq!(ids_of(&p2).unwrap(), (1001..=1034).collect::<Vec<_>>());
    let main_id = model.lock().unwrap().0.iter().find(|(_, p)| p.title == "hits").map(|(id, _)| *id).unwrap();
    assert_eq!(parts::main_id_from_description(Some(p1["description"].as_str().unwrap())), Some(main_id));
    // One merged playlist, parts hidden.
    assert_eq!(p.id, main_id);
    assert_eq!(p.track_ids, (1..=1034).collect::<Vec<_>>());
    assert_eq!(lib.playlists().len(), 1);
    assert_eq!(lib.part_ids(main_id).len(), 2);
}

#[test]
fn adding_past_500_updates_the_part_and_creates_the_next_one() {
    let (f, model, lib) = setup();
    let all = big(&model);
    lib.refresh();
    let listed = lib.playlists();
    assert_eq!(listed.len(), 1, "the part is hidden");
    assert_eq!(listed[0].track_ids, all, "and merged into its main");
    assert_eq!(listed[0].track_count, 800);
    f.s.clear_log();

    let new: Vec<i64> = (801..=1050).collect();
    lib.add(&new, 1).unwrap();
    // Main untouched (still the first 500); part 1 filled to 500 and renumbered;
    // part 2 created with the rest.
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}2"), "POST /api/playlists".into()]);
    let w = f.s.writes();
    let p1 = body(&w[0]);
    assert_eq!(p1["title"], "Big (1 of 2 - SC)");
    assert_eq!(
        parts::main_id_from_description(Some(p1["description"].as_str().unwrap())),
        Some(1),
        "retitled: new description"
    );
    assert_eq!(ids_of(&p1).unwrap(), (501..=1000).collect::<Vec<_>>());
    let p2 = body(&w[1]);
    assert_eq!(p2["title"], "Big (2 of 2 - SC)");
    assert_eq!(p2["sharing"], "public");
    assert_eq!(parts::main_id_from_description(Some(p2["description"].as_str().unwrap())), Some(1));
    assert_eq!(ids_of(&p2).unwrap(), (1001..=1050).collect::<Vec<_>>());
    // Reads before the write: both lists, authoritative (representation=full).
    let reads: Vec<_> =
        f.s.requests()
            .into_iter()
            .filter(|r| r.method == "GET" && (r.path == "/playlists/1" || r.path == "/playlists/2"))
            .collect();
    assert!(reads.iter().all(|r| r.q("representation") == Some("full")));
    let merged = lib.playlist(1).unwrap();
    assert_eq!(merged.track_ids, (1..=1050).collect::<Vec<_>>());
    assert_eq!(lib.part_ids(1).len(), 2);

    // Already present ids change nothing: no writes.
    f.s.clear_log();
    lib.add(&[3, 900], 1).unwrap();
    assert!(f.s.writes().is_empty());
}

#[test]
fn removing_from_the_front_reflows_every_part() {
    let (f, model, lib) = setup();
    big(&model);
    lib.refresh();
    lib.add(&(801..=1050).collect::<Vec<_>>(), 1).unwrap();
    let p3 = *lib.part_ids(1).last().unwrap();
    f.s.clear_log();

    lib.remove(&HashSet::from([1]), 1).unwrap();
    // Main first, then parts in order: a failure part-way can duplicate, never lose.
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}1"), format!("PUT {PL}2"), format!("PUT {PL}{p3}")]);
    let w = f.s.writes();
    assert_eq!(ids_of(&body(&w[0])).unwrap(), (2..=501).collect::<Vec<_>>());
    assert!(body(&w[1]).get("title").is_none(), "unchanged titles aren't rewritten");
    assert_eq!(ids_of(&body(&w[2])).unwrap(), (1002..=1050).collect::<Vec<_>>());
    assert_eq!(lib.playlist(1).unwrap().track_ids, (2..=1050).collect::<Vec<_>>());
}

#[test]
fn shrinking_below_500_deletes_the_parts() {
    let (f, model, lib) = setup();
    let all = big(&model);
    lib.refresh();
    f.s.clear_log();
    let drop: HashSet<i64> = all[100..500].iter().copied().collect();
    lib.remove(&drop, 1).unwrap();
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}1"), format!("DELETE {PL}2")]);
    let main = ids_of(&body(&f.s.writes()[0])).unwrap();
    assert_eq!(main.len(), 400);
    assert_eq!(&main[100..], &all[500..]);
    assert!(lib.part_ids(1).is_empty());
    assert_eq!(lib.playlist(1).unwrap().track_ids.len(), 400);
    // The listing still shows the deleted part for a while: it stays hidden.
    put(&model, 2, "Big (1 of 1 - UBC)", vec![9999], Some(parts::description("Big", 1)));
    lib.refresh();
    assert_eq!(lib.playlist(1).unwrap().track_ids.len(), 400);
    assert!(lib.part_ids(1).is_empty());
}

#[test]
fn rename_privacy_and_delete_cover_the_parts() {
    let (f, model, lib) = setup();
    big(&model);
    lib.refresh();
    f.s.clear_log();
    lib.rename(1, "Huge").unwrap();
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}1"), format!("PUT {PL}2")]);
    let w = f.s.writes();
    assert_eq!(body(&w[0]), json!({"title": "Huge"}));
    assert_eq!(body(&w[1])["title"], "Huge (1 of 1 - SC)");
    assert_eq!(parts::main_id_from_description(Some(body(&w[1])["description"].as_str().unwrap())), Some(1));
    assert_eq!(lib.playlist(1).unwrap().title, "Huge");

    f.s.clear_log();
    lib.set_privacy(1, true).unwrap();
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}1"), format!("PUT {PL}2")]);
    assert!(f.s.writes().iter().all(|r| body(r) == json!({"sharing": "private"})));

    f.s.clear_log();
    lib.delete(1).unwrap();
    assert_eq!(writes(&f.s), vec![format!("DELETE {PL}1"), format!("DELETE {PL}2")]);
    assert!(lib.playlists().is_empty());
    assert!(model.lock().unwrap().0.is_empty());
}

#[test]
fn reorder_only_accepts_a_permutation() {
    let (f, model, lib) = setup();
    put(&model, 1, "Small", vec![1, 2, 3], None);
    lib.refresh();
    f.s.clear_log();
    lib.reorder(1, &[3, 2]).unwrap();
    lib.reorder(1, &[3, 2, 9]).unwrap();
    assert!(f.s.writes().is_empty());
    lib.reorder(1, &[3, 1, 2]).unwrap();
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}1")]);
    assert_eq!(ids_of(&body(&f.s.writes()[0])).unwrap(), vec![3, 1, 2]);
}

#[test]
fn an_incomplete_id_list_refuses_to_save() {
    let (f, _model, lib) = setup();
    let mut j = shapes::playlist(1, "Lossy", ME, &[1, 2, 3]);
    j["track_count"] = json!(4);
    f.s.json("GET", "playlists/1", j);
    let e = lib.add(&[9], 1).unwrap_err();
    assert!(e.to_string().contains("not saving"));
    assert!(f.s.writes().is_empty());
}

#[test]
fn a_failed_write_surfaces_and_stops() {
    let (f, model, lib) = setup();
    big(&model);
    lib.refresh();
    f.s.on("PUT", "api/playlists/soundcloud:playlists:2", |_| Reply::status_json(422, json!({})));
    f.s.clear_log();
    assert!(matches!(lib.add(&[9001], 1), Err(Error::Http { status: 422, .. })));
    // Main is full, so the first write is part 1; nothing after the failure.
    assert_eq!(writes(&f.s), vec![format!("PUT {PL}2")]);
}

#[test]
fn playlist_likes_are_optimistic_and_roll_back() {
    let (f, _model, lib) = setup();
    let other = Playlist::from_json(&shapes::playlist(50, "Theirs", 5, &[1])).unwrap();
    f.s.on("POST", "api/likes/playlists/soundcloud:playlists:50", |_| Reply::status_json(201, json!({})));
    lib.toggle_like(&other).unwrap();
    assert!(lib.is_liked(&other));
    f.s.on("DELETE", "api/likes/playlists/soundcloud:playlists:50", |_| Reply::status_json(500, json!({})));
    assert!(lib.toggle_like(&other).is_err());
    assert!(lib.is_liked(&other), "rolled back");
    // System playlists like by their urn.
    let mut sys = other.clone();
    sys.urn = "soundcloud:system-playlists:x".into();
    sys.id = 51;
    f.s.on("POST", "api/likes/playlists/soundcloud:system-playlists:x", |_| Reply::status_json(201, json!({})));
    lib.toggle_like(&sys).unwrap();
}

#[test]
fn a_playlist_like_is_kept_for_the_liked_pages() {
    let (f, _model, lib) = setup();
    let other = Playlist::from_json(&shapes::playlist(50, "Theirs", 5, &[1, 2, 3])).unwrap();
    f.s.on("POST", "api/likes/playlists/soundcloud:playlists:50", |_| Reply::status_json(201, json!({})));
    f.s.on("DELETE", "api/likes/playlists/soundcloud:playlists:50", |_| Reply::status_json(200, json!({})));
    lib.toggle_like(&other).unwrap();
    // The liked ids and the playlist itself are in the store: a window that reads it again
    // (the desktop's Playlists > Liked, Albums) sees the like with no network read.
    f.s.on("GET", &format!("users/{ME}/playlists"), |_| Reply::status_json(503, json!({})));
    f.s.on("GET", &format!("users/{ME}/playlist_likes"), |_| Reply::status_json(503, json!({})));
    let reread = PlaylistLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    reread.load();
    assert!(reread.is_liked(&other));
    assert_eq!(reread.liked().iter().map(|p| (p.id, p.title.as_str())).collect::<Vec<_>>(), [(50, "Theirs")]);
    assert_eq!(reread.liked()[0].track_ids, [1, 2, 3]);
    // Unliking takes it out of the store too.
    lib.toggle_like(&other).unwrap();
    let after = PlaylistLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    after.load();
    assert!(after.liked().is_empty());
}

#[test]
fn other_peoples_parted_playlists_merge_by_title() {
    let (f, _model, lib) = setup();
    let owner = 5;
    let main_ids: Vec<i64> = (1..=500).collect();
    let main = Playlist::from_json(&shapes::playlist(60, "Their Big", owner, &main_ids)).unwrap();
    f.s.json(
        "GET",
        &format!("users/{owner}/playlists_without_albums"),
        json!({"collection": [shapes::playlist(61, "Their Big (1 of 1 - UBC)", owner, &[501, 502])]}),
    );
    f.s.json("GET", "playlists/61", shapes::playlist(61, "Their Big (1 of 1 - UBC)", owner, &[501, 502]));
    let merged = lib.merged(&main);
    assert_eq!(merged.track_ids.len(), 502);
    assert_eq!(merged.track_count, 502);
}

#[test]
fn listing_restores_from_the_store() {
    let (f, model, lib) = setup();
    big(&model);
    lib.refresh();
    // A new library over the same store paints from cache before the network answers.
    let again = PlaylistLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    f.s.on("GET", &format!("users/{ME}/playlists"), |_| Reply::status_json(503, json!({})));
    again.load();
    assert_eq!(again.playlists().len(), 1);
    assert_eq!(again.part_ids(1), vec![2]);
    assert!(again.last_error().is_none(), "cached playlists hide the refresh error");
}

/// Playlist edits with the SQLite cache behind the catalog.
mod on_cache {
    crate::test_stores::cache_backed!(
        a_private_playlist_is_read_and_edited_through_the_accounts_listing,
        quick_edits_of_a_private_playlist_keep_each_other,
        a_private_playlist_can_be_created_before_the_listing_has_it,
        a_partial_listing_of_a_private_playlist_refuses_to_save,
        grouping_prefers_the_marker_over_the_title,
        creating_a_1034_track_playlist_makes_two_parts,
        adding_past_500_updates_the_part_and_creates_the_next_one,
        removing_from_the_front_reflows_every_part,
        shrinking_below_500_deletes_the_parts,
        rename_privacy_and_delete_cover_the_parts,
        reorder_only_accepts_a_permutation,
        an_incomplete_id_list_refuses_to_save,
        a_failed_write_surfaces_and_stops,
        playlist_likes_are_optimistic_and_roll_back,
        a_playlist_like_is_kept_for_the_liked_pages,
        other_peoples_parted_playlists_merge_by_title,
        listing_restores_from_the_store,
    );
}

#[test]
fn albums_are_made_and_edited_through_set_type() {
    let f = fixture(true);
    let m = install_fake(&f.s);
    let lib = PlaylistLibrary::new(f.catalog.clone(), fixed_account(Some(ME)));
    let p = lib.create_as("Record", true, &[1, 2], Some("album")).unwrap();
    let body = f.s.writes().iter().find(|r| r.method == "POST").unwrap().json();
    assert_eq!(body["playlist"]["set_type"], "album");
    assert_eq!((body["playlist"]["sharing"].as_str(), p.is_album), (Some("private"), true));
    // An ordinary playlist says nothing of it.
    f.s.clear_log();
    lib.create("List", false, &[]).unwrap();
    assert!(f.s.writes()[0].json()["playlist"].get("set_type").is_none());

    // Only what is given is sent, and nothing when there is nothing.
    f.s.clear_log();
    let edit = PlaylistEdit { description: Some("About".into()), set_type: Some("ep".into()), ..Default::default() };
    lib.edit(p.id, &edit).unwrap();
    let puts: Vec<_> = f.s.writes();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].json(), json!({"playlist": {"description": "About", "set_type": "ep"}}));
    f.s.clear_log();
    lib.edit(p.id, &PlaylistEdit::default()).unwrap();
    assert!(f.s.writes().is_empty());
    let edit = PlaylistEdit { title: Some("Other".into()), sharing: Some("public".into()), ..Default::default() };
    lib.edit(p.id, &edit).unwrap();
    let st = m.lock().unwrap();
    assert_eq!((st.0[&p.id].title.as_str(), st.0[&p.id].sharing.as_str()), ("Other", "public"));
}
