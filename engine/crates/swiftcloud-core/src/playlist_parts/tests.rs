use std::collections::{BTreeMap, HashSet};

use super::*;

fn pl(id: i64, title: &str, owner: i64, desc: Option<&str>, ids: &[i64]) -> PlaylistInfo {
    PlaylistInfo {
        id,
        title: title.into(),
        owner_id: Some(owner),
        description: desc.map(str::to_string),
        track_ids: ids.to_vec(),
        track_count: ids.len() as i64,
    }
}

fn group_ids(g: &HashMap<i64, Vec<&PlaylistInfo>>, main: i64) -> Option<Vec<i64>> {
    g.get(&main).map(|v| v.iter().map(|p| p.id).collect())
}

/// CoreKitCLI `parts-unit`: title format, order, owners, same-titled playlists, and the
/// description marker. Same playlists, same expectations.
#[test]
fn swift_suite() {
    let main = pl(10, "hits", 1, None, &[1, 2]);
    let p2 = pl(12, "hits (2 of 2 - UBC)", 1, None, &[5]);
    let p1 = pl(11, "hits (1 of 2 - UBC)", 1, None, &[3, 4]);
    let other = pl(20, "hits", 2, None, &[]);
    let other_part = pl(21, "hits (1 of 1 - UBC)", 2, None, &[9]);
    let all = [p2, main.clone(), other, p1, other_part];
    let g = group(&all);
    assert_eq!(group_ids(&g, 10), Some(vec![11, 12]), "parts attach to their main in order");
    assert_eq!(group_ids(&g, 20), Some(vec![21]), "same title, other owner: separate group");
    assert_eq!(main.merged(&g[&10]).track_ids, [1, 2, 3, 4, 5], "merged order: main, part 1, part 2");

    let twin = pl(30, "hits", 1, None, &[]);
    let marked = pl(31, "hits (1 of 1 - UBC)", 1, Some("Continues “hits”. [ubc:main=30]"), &[]);
    let all2 = [main, twin, marked];
    let g2 = group(&all2);
    assert!(
        group_ids(&g2, 30) == Some(vec![31]) && !g2.contains_key(&10),
        "description marker picks the right one of two same-titled playlists"
    );
    assert!(
        parse("hits (3 of 12 - UBC)").map(|t| t.index) == Some(3)
            && parse("hits (3 of 12)").is_none()
            && parse("hits (1 of 2 - UBC) extra").is_none(),
        "title format is exact"
    );
}

#[test]
fn parse_matches_the_regex() {
    let p = |s: &str| parse(s).map(|t| (t.base, t.index, t.count));
    assert_eq!(p("hits (3 of 12 - UBC)"), Some(("hits".into(), 3, 12)));
    assert_eq!(p("mix (live) (1 of 2 - UBC)"), Some(("mix (live)".into(), 1, 2)));
    assert_eq!(p("a (1 of 2 - UBC) (2 of 2 - UBC)"), Some(("a (1 of 2 - UBC)".into(), 2, 2)), "greedy base");
    assert_eq!(p(" (1 of 1 - UBC)"), Some(("".into(), 1, 1)), "empty base");
    assert_eq!(p("x (007 of 9 - UBC)"), Some(("x".into(), 7, 9)));
    assert_eq!(p("x (5 of 2 - UBC)"), Some(("x".into(), 5, 2)), "k > n isn't checked");
    assert_eq!(p("Ünïcødé 🎵 (1 of 2 - UBC)"), Some(("Ünïcødé 🎵".into(), 1, 2)));
    // `$` also matches before one final line terminator; `.` never crosses one.
    assert_eq!(p("x (1 of 2 - UBC)\n"), Some(("x".into(), 1, 2)));
    assert_eq!(p("x (1 of 2 - UBC)\r\n"), Some(("x".into(), 1, 2)));
    assert_eq!(p("x (1 of 2 - UBC)\u{2028}"), Some(("x".into(), 1, 2)));
    assert_eq!(p("x (1 of 2 - UBC)\n\n"), None);
    assert_eq!(p("a\nb (1 of 2 - UBC)"), None);
    for bad in [
        "(1 of 2 - UBC)",
        "x(1 of 2 - UBC)",
        "x (0 of 2 - UBC)",
        "x (1 of 0 - UBC)",
        "x ( 1 of 2 - UBC)",
        "x (1  of 2 - UBC)",
        "x (1 of 2 - ubc)",
        "x (1 of 2 -UBC)",
        "x (one of 2 - UBC)",
        "x (٣ of 4 - UBC)",
        "x (99999999999999999999 of 1 - UBC)",
        "x (1 of 2 - UBC) ",
        "x (-1 of 2 - UBC)",
        "x (+1 of 2 - UBC)",
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
    assert!(is_part_title("hits (1 of 1 - UBC)") && !is_part_title("hits"));
}

#[test]
fn title_and_description_round_trip() {
    assert_eq!(title("hits", 2, 3), "hits (2 of 3 - SC)");
    let t = parse(&title("my (old) mix", 4, 7)).unwrap();
    assert_eq!((t.base.as_str(), t.index, t.count), ("my (old) mix", 4, 7));
    let d = description("hits", 1234);
    assert_eq!(
        d,
        "Continues “hits”: SoundCloud playlists hold 500 tracks, so SwiftCloud keeps the rest here. [sc:main=1234]"
    );
    assert_eq!(main_id_from_description(Some(&d)), Some(1234));
}

#[test]
fn description_marker_is_the_first_regex_match() {
    let m = |s: &str| main_id_from_description(Some(s));
    assert_eq!(main_id_from_description(None), None);
    assert_eq!(m("no marker"), None);
    assert_eq!(m("[ubc:main=5] [ubc:main=6]"), Some(5));
    assert_eq!(m("[ubc:main=] [ubc:main=6]"), Some(6), "an empty number isn't a match");
    assert_eq!(m("[ubc:main=[ubc:main=7]"), Some(7));
    assert_eq!(m("[ubc:main=8x] [ubc:main=9]"), Some(9));
    // A first match Swift can't convert ends the search with nil.
    assert_eq!(m("[ubc:main=٣] [ubc:main=9]"), None);
    assert_eq!(m("[ubc:main=99999999999999999999] [ubc:main=9]"), None);
    assert_eq!(m("[UBC:main=1]"), None);
    // This app's marker and the classic app's: whichever comes first.
    assert_eq!(m("[sc:main=3]"), Some(3));
    assert_eq!(m("[ubc:main=4] [sc:main=3]"), Some(4));
    assert_eq!(m("[sc:main=3] [ubc:main=4]"), Some(3));
    assert_eq!(m("[sc:main=x] [ubc:main=4]"), Some(4));
    assert_eq!(m("[SC:main=1]"), None);
}

#[test]
fn parts_are_written_sc_and_read_either_way() {
    let p = |s: &str| parse(s).map(|t| (t.base, t.index, t.count));
    assert_eq!(p("hits (1 of 1 - SC)"), Some(("hits".into(), 1, 1)));
    assert_eq!(p("hits (1 of 1 - UBC)"), Some(("hits".into(), 1, 1)), "the classic app's");
    assert_eq!(p("hits (1 of 1 - sc)"), None);
    assert_eq!(p("hits (1 of 1 - SwiftCloud)"), None);
    // A classic part rewritten here takes the new title and description.
    let main: Vec<i64> = (0..500).collect();
    let ids: Vec<i64> = (0..501).collect();
    let classic = [ExistingPart { id: 2, title: "hits (1 of 1 - UBC)".into(), track_ids: vec![500] }];
    let plan = plan_write(1, "hits", "public", &main, &classic, &ids);
    match &plan.ops[..] {
        [PlaylistOp::Update { id: 2, edit }] => {
            assert_eq!(edit.title.as_deref(), Some("hits (1 of 1 - SC)"));
            assert_eq!(edit.description.as_deref(), Some(description("hits", 1).as_str()));
            assert!(edit.tracks.is_none());
        }
        ops => panic!("{ops:?}"),
    }
}

#[test]
fn group_edge_cases() {
    // An orphan part (no main by that title) belongs nowhere.
    let all = [pl(1, "a (1 of 1 - UBC)", 1, None, &[])];
    assert!(group(&all).is_empty());
    // A marker naming a playlist that isn't listed falls back to the title.
    let all = [pl(1, "a", 1, None, &[]), pl(2, "a (1 of 1 - UBC)", 1, Some("[ubc:main=999]"), &[])];
    assert_eq!(group_ids(&group(&all), 1), Some(vec![2]));
    // A marker can't point at another part.
    let all = [
        pl(1, "a", 1, None, &[]),
        pl(2, "a (1 of 2 - UBC)", 1, None, &[]),
        pl(3, "a (2 of 2 - UBC)", 1, Some("[ubc:main=2]"), &[]),
    ];
    assert_eq!(group_ids(&group(&all), 1), Some(vec![2, 3]));
    // With two same-titled mains and no marker, the first listed wins.
    let all = [pl(1, "a", 1, None, &[]), pl(2, "a", 1, None, &[]), pl(3, "a (1 of 1 - UBC)", 1, None, &[])];
    assert_eq!(group_ids(&group(&all), 1), Some(vec![3]));
    // Owners compare as optionals: none matches none.
    let mut main = pl(1, "a", 1, None, &[]);
    let mut part = pl(2, "a (1 of 1 - UBC)", 1, None, &[]);
    main.owner_id = None;
    part.owner_id = None;
    let all = [main, part];
    let g = group(&all);
    assert_eq!(group_ids(&g, 1), Some(vec![2]));
    assert_eq!(part_ids(&g), HashSet::from([2]));
}

#[test]
fn chunks_and_merging_helpers() {
    assert_eq!(chunks(&[]), vec![Vec::<i64>::new()]);
    let ids: Vec<i64> = (0..1034).collect();
    let c = chunks(&ids);
    assert_eq!(c.iter().map(Vec::len).collect::<Vec<_>>(), [500, 500, 34]);
    assert_eq!(chunks(&ids[..500]).len(), 1);
    assert!(may_have_parts(false, "hits", 500, 500));
    assert!(may_have_parts(false, "hits", 5, 501));
    assert!(!may_have_parts(false, "hits", 499, 500));
    assert!(!may_have_parts(true, "hits", 500, 900));
    assert!(!may_have_parts(false, "hits (1 of 2 - UBC)", 500, 500));
    assert_eq!(main_only(&ids, 1034), (ids[..500].to_vec(), 500));
    assert_eq!(main_only(&ids[..3], 3), (vec![0, 1, 2], 3));
    assert_eq!(sharing(true), "private");
    assert_eq!(sharing(false), "public");
    assert!(check_complete(3, Some(3)).is_ok() && check_complete(3, None).is_ok());
    assert_eq!(check_complete(5, Some(9)).unwrap_err(), "playlist has 9 tracks but only 5 ids came back; not saving");
}

#[test]
fn list_edits() {
    let mut ids = vec![1, 2, 3];
    add_tracks(&mut ids, &[3, 4, 4, 5]);
    assert_eq!(ids, [1, 2, 3, 4, 5]);
    remove_tracks(&mut ids, &HashSet::from([2, 4]));
    assert_eq!(ids, [1, 3, 5]);
    reorder_tracks(&mut ids, &[5, 1, 3]);
    assert_eq!(ids, [5, 1, 3]);
    reorder_tracks(&mut ids, &[5, 1]);
    reorder_tracks(&mut ids, &[5, 1, 9]);
    assert_eq!(ids, [5, 1, 3], "not a permutation: unchanged");
    let c = plan_create(&[3, 1, 3, 2, 1]);
    assert_eq!((c.main_tracks.as_slice(), c.all.as_slice(), c.needs_parts()), (&[3, 1, 2][..], &[3, 1, 2][..], false));
    let big: Vec<i64> = (0..501).collect();
    assert!(plan_create(&big).needs_parts());
    assert!(plan_create(&[]).main_tracks.is_empty());
}

#[test]
fn unchanged_lists_write_nothing() {
    let existing = [ExistingPart { id: 2, title: title("a", 1, 1), track_ids: vec![500] }];
    let main: Vec<i64> = (0..500).collect();
    assert_eq!(plan_mutate(1, "a", "public", &main, &existing, |_| {}), None);
    assert_eq!(plan_mutate(1, "a", "public", &main, &existing, |ids| add_tracks(ids, &[0])), None);
    // A wrongly numbered part is renamed (and re-described) even if its tracks are right.
    let stale = [ExistingPart { id: 2, title: title("a", 1, 3), track_ids: vec![500] }];
    let ids: Vec<i64> = (0..501).collect();
    let plan = plan_write(1, "a", "public", &main, &stale, &ids);
    assert_eq!(
        plan.ops,
        [PlaylistOp::Update {
            id: 2,
            edit: PlaylistEdit {
                title: Some(title("a", 1, 1)),
                description: Some(description("a", 1)),
                ..Default::default()
            }
        }]
    );
}

#[test]
fn rename_privacy_delete_plans() {
    let ops = plan_rename(1, "new", &[7, 8]);
    assert_eq!(ops.len(), 3);
    assert_eq!(
        ops[0],
        PlaylistOp::Update { id: 1, edit: PlaylistEdit { title: Some("new".into()), ..Default::default() } }
    );
    assert_eq!(
        ops[2],
        PlaylistOp::Update {
            id: 8,
            edit: PlaylistEdit {
                title: Some("new (2 of 2 - SC)".into()),
                description: Some(description("new", 1)),
                ..Default::default()
            }
        }
    );
    let ops = plan_privacy(1, true, &[7]);
    assert!(ops
        .iter()
        .all(|o| matches!(o, PlaylistOp::Update { edit, .. } if edit.sharing.as_deref() == Some("private"))));
    assert_eq!(ops.len(), 2);
    assert_eq!(
        plan_delete(1, &[7, 8]),
        [
            PlaylistOp::Delete { id: 1, best_effort: false },
            PlaylistOp::Delete { id: 7, best_effort: true },
            PlaylistOp::Delete { id: 8, best_effort: true }
        ]
    );
}

/// An in-memory account standing in for SoundCloud, so the live `playlist-parts` suite's
/// steps (create 1,034 → remove one → add 20 → shrink to 900 → rename → delete) run against
/// the plans with the live suite's expectations.
#[derive(Default)]
struct Account {
    lists: BTreeMap<i64, (PlaylistInfo, String)>,
    next: i64,
    /// Every main write and part write, for checking what was sent.
    writes: Vec<PlaylistOp>,
}

impl Account {
    fn create(&mut self, edit: &PlaylistEdit) -> i64 {
        self.next += 1;
        let id = 1000 + self.next;
        let ids = edit.tracks.clone().unwrap_or_default();
        let info = PlaylistInfo {
            id,
            title: edit.title.clone().unwrap_or_default(),
            owner_id: Some(1),
            description: edit.description.clone(),
            track_count: ids.len() as i64,
            track_ids: ids,
        };
        self.lists.insert(id, (info, edit.sharing.clone().unwrap_or_else(|| "public".into())));
        id
    }

    fn apply(&mut self, plan: &WritePlan) -> Vec<i64> {
        let mut created = HashMap::new();
        for op in &plan.ops {
            self.writes.push(op.clone());
            match op {
                PlaylistOp::Update { id, edit } => {
                    let (p, sharing) = self.lists.get_mut(id).expect("update of a missing playlist");
                    if let Some(t) = &edit.title {
                        p.title = t.clone();
                    }
                    if let Some(d) = &edit.description {
                        p.description = Some(d.clone());
                    }
                    if let Some(s) = &edit.sharing {
                        *sharing = s.clone();
                    }
                    if let Some(ids) = &edit.tracks {
                        p.track_ids = ids.clone();
                        p.track_count = ids.len() as i64;
                    }
                }
                PlaylistOp::Create { index, edit } => {
                    created.insert(*index, self.create(edit));
                }
                PlaylistOp::Delete { id, .. } => {
                    self.lists.remove(id);
                }
            }
        }
        plan.parts_after
            .iter()
            .map(|s| match s {
                PartSlot::Existing(id) => *id,
                PartSlot::Created(i) => created[i],
            })
            .collect()
    }

    fn listing(&self) -> Vec<PlaylistInfo> {
        self.lists.values().map(|(p, _)| p.clone()).collect()
    }

    fn ids(&self, id: i64) -> Vec<i64> {
        self.lists[&id].0.track_ids.clone()
    }

    fn existing(&self, parts: &[i64]) -> Vec<ExistingPart> {
        parts
            .iter()
            .map(|id| {
                let p = &self.lists[id].0;
                ExistingPart { id: *id, title: p.title.clone(), track_ids: p.track_ids.clone() }
            })
            .collect()
    }

    /// `PlaylistLibrary.mutate` against this account.
    fn mutate(&mut self, main: i64, parts: &mut Vec<i64>, edit: impl FnOnce(&mut Vec<i64>)) {
        let (m, sharing) = self.lists[&main].clone();
        let existing = self.existing(parts);
        if let Some(plan) = plan_mutate(main, &m.title, &sharing, &m.track_ids, &existing, edit) {
            *parts = self.apply(&plan);
        }
    }
}

#[test]
fn live_suite_flow_against_an_in_memory_account() {
    let mut acct = Account::default();
    let pool: Vec<i64> = (1..=1100).collect();
    let name = "UBC test 1";
    let ids: Vec<i64> = pool[..1034].to_vec();

    // create
    let c = plan_create(&ids);
    let main = acct.create(&PlaylistEdit {
        title: Some(name.into()),
        sharing: Some(sharing(true).into()),
        tracks: Some(c.main_tracks.clone()),
        ..Default::default()
    });
    assert!(c.needs_parts());
    let plan = plan_write(main, name, sharing(true), &c.main_tracks, &[], &c.all);
    assert!(!plan.ops.iter().any(|o| matches!(o, PlaylistOp::Update { id, .. } if *id == main)), "main untouched");
    let mut parts = acct.apply(&plan);

    let listing = acct.listing();
    let g = group(&listing);
    let grouped: Vec<&str> = g[&main].iter().map(|p| p.title.as_str()).collect();
    assert_eq!(acct.ids(main), ids[..500], "main holds tracks 1-500");
    assert_eq!(acct.lists[&main].1, "private");
    assert_eq!(
        grouped,
        [format!("{name} (1 of 2 - SC)"), format!("{name} (2 of 2 - SC)")],
        "parts named “(k of n - SC)”"
    );
    assert_eq!(g[&main].iter().map(|p| p.id).collect::<Vec<_>>(), parts);
    assert!(
        acct.ids(parts[0]) == ids[500..1000]
            && acct.ids(parts[1]) == ids[1000..]
            && acct.lists[&parts[1]].1 == "private",
        "parts hold 501-1000 and 1001-1034 in order, private"
    );
    assert_eq!(main_id_from_description(acct.lists[&parts[0]].0.description.as_deref()), Some(main));

    // library view: one 1,034-track playlist, parts hidden, merged order
    let hidden = part_ids(&g);
    let visible: Vec<&PlaylistInfo> = listing.iter().filter(|p| !hidden.contains(&p.id)).collect();
    assert_eq!(visible.len(), 1);
    let merged = visible[0].merged(&g[&main]);
    assert_eq!(
        (merged.track_count, merged.track_ids.clone()),
        (1034, ids.clone()),
        "merged view plays all 1,034 in order"
    );

    // removing from the main reflows: 500 + 500 + 33
    acct.mutate(main, &mut parts, |l| l.retain(|&id| id != ids[10]));
    let mut all: Vec<i64> = ids.iter().copied().filter(|&id| id != ids[10]).collect();
    let (m, a, b) = (acct.ids(main), acct.ids(parts[0]), acct.ids(parts[1]));
    assert_eq!([m.clone(), a.clone(), b.clone()].concat(), all);
    assert_eq!((m.len(), a.len(), b.len()), (500, 500, 33));

    // adding 20 appends to the last part (53)
    let extra = pool[1034..1054].to_vec();
    acct.writes.clear();
    acct.mutate(main, &mut parts, |l| add_tracks(l, &extra));
    all.extend(&extra);
    let b = acct.ids(parts[1]);
    assert!(b.len() == 53 && b[33..] == extra[..], "adding 20 appends to the last part (53)");
    assert_eq!(acct.writes.len(), 1, "only the last part is written: {:?}", acct.writes);

    // shrinking to 900 drops the empty part and renumbers
    let keep = all[..900].to_vec();
    let drop: HashSet<i64> = all[900..].iter().copied().collect();
    let before = parts.clone();
    acct.mutate(main, &mut parts, |l| remove_tracks(l, &drop));
    let listing = acct.listing();
    let now = group(&listing);
    let titles: Vec<&str> = now[&main].iter().map(|p| p.title.as_str()).collect();
    assert!(
        titles == [format!("{name} (1 of 1 - SC)")] && [acct.ids(main), acct.ids(parts[0])].concat() == keep,
        "shrinking to 900 drops the empty part and renumbers: {titles:?}"
    );
    assert_eq!(parts, [before[0]]);
    assert!(!acct.lists.contains_key(&before[1]));

    // renaming renames the parts
    let renamed = format!("{name} renamed");
    let ops = plan_rename(main, &renamed, &parts);
    acct.apply(&WritePlan { ops, parts_after: vec![] });
    let listing = acct.listing();
    let g = group(&listing);
    let titles: Vec<&str> = g[&main].iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, [format!("{renamed} (1 of 1 - SC)")], "renaming renames the parts");
    assert_eq!(acct.lists[&main].0.title, renamed);

    // deleting removes the playlist and every part
    acct.apply(&WritePlan { ops: plan_delete(main, &parts), parts_after: vec![] });
    assert!(acct.lists.is_empty(), "deleting removes the playlist and every part");
}

#[test]
fn growing_from_one_playlist_creates_parts_with_marker_and_sharing() {
    let mut acct = Account::default();
    let main =
        acct.create(&PlaylistEdit { title: Some("a".into()), tracks: Some((0..499).collect()), ..Default::default() });
    let mut parts = vec![];
    acct.mutate(main, &mut parts, |l| add_tracks(l, &(499..1200).collect::<Vec<_>>()));
    assert_eq!(parts.len(), 2);
    let p = &acct.lists[&parts[1]];
    assert_eq!((p.0.title.as_str(), p.1.as_str()), ("a (2 of 2 - SC)", "public"));
    assert_eq!(p.0.description, Some(description("a", main)));
    // Shrinking below 500 removes every part.
    acct.mutate(main, &mut parts, |l| l.truncate(10));
    assert!(parts.is_empty() && acct.lists.len() == 1 && acct.ids(main).len() == 10);
    // Reorder across the boundary rewrites both sides.
    acct.mutate(main, &mut parts, |l| add_tracks(l, &(2000..2600).collect::<Vec<_>>()));
    let all = [acct.ids(main), acct.ids(parts[0])].concat();
    let mut reversed = all.clone();
    reversed.reverse();
    acct.mutate(main, &mut parts, |l| reorder_tracks(l, &reversed));
    assert_eq!([acct.ids(main), acct.ids(parts[0])].concat(), reversed);
}
