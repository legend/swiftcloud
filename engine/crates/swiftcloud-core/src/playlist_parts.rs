//! Playlists longer than SoundCloud's 500-track limit (CoreKit `Library/PlaylistParts.swift`
//! and the editing half of `PlaylistLibrary` in `Library/Libraries.swift`).
//!
//! The playlist itself keeps its title and holds tracks 1–500; the rest continue in "parts"
//! titled `<title> (k of n - SC)`, 500 tracks each (a 1,034-track "hits" is "hits" +
//! "hits (1 of 2 - SC)" + "hits (2 of 2 - SC)"). The classic app titled them `- UBC` and
//! marked them `[ubc:main=<id>]`: both are still read, and a part rewritten here takes the
//! new title and description. SwiftCloud hides the parts and shows
//! one playlist; soundcloud.com and the phone apps show them as they are. Parts made here
//! also name their main playlist in the description, so two playlists with the same title
//! never get mixed up; the title format alone is enough to merge anyone else's.
//!
//! Everything here is pure: the network layer reads the current state, asks for a plan
//! (`plan_write`, `plan_mutate`, `plan_rename`, …) and performs its operations in order.
//! The order matters: main first, then parts in order, then deletions, so a failure
//! part-way can leave a track in two places but never loses one.

use std::collections::{HashMap, HashSet};

/// Tracks per SoundCloud playlist.
pub const LIMIT: usize = 500;

/// A part's title, taken apart: `(base, k, n)` of `<base> (k of n - SC)` (or `- UBC`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartTitle {
    pub base: String,
    pub index: usize,
    pub count: usize,
}

/// Line terminators as ICU (and so `NSRegularExpression`) knows them: `.` stops at them
/// and `$` also matches just before a final one.
fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\u{0B}' | '\u{0C}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `^(.*) \((\d+) of (\d+) - (SC|UBC)\)$` with Swift's `Int` conversion of both numbers (so
/// only ASCII digits that fit an `Int`, and both at least 1).
pub fn parse(title: &str) -> Option<PartTitle> {
    let body = if title.ends_with(')') {
        title
    } else if let Some(b) = title.strip_suffix("\r\n") {
        b
    } else {
        title.strip_suffix(is_line_terminator).unwrap_or(title)
    };
    // The numbers hold no " (", so only the last " (" can start the suffix.
    let open = body.rfind(" (")?;
    let base = &body[..open];
    if base.contains(is_line_terminator) {
        return None;
    }
    let rest = &body[open + 2..];
    let (k, n) = rest.strip_suffix(" - SC)").or_else(|| rest.strip_suffix(" - UBC)"))?.split_once(" of ")?;
    let number = |s: &str| -> Option<usize> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<i64>().ok().filter(|&v| v >= 1).and_then(|v| usize::try_from(v).ok())
    };
    Some(PartTitle { base: base.to_string(), index: number(k)?, count: number(n)? })
}

pub fn is_part_title(title: &str) -> bool {
    parse(title).is_some()
}

pub fn title(base: &str, index: usize, count: usize) -> String {
    format!("{base} ({index} of {count} - SC)")
}

/// The description of a part made here: names its main playlist (`[sc:main=<id>]`).
pub fn description(base: &str, main_id: i64) -> String {
    format!(
        "Continues “{base}”: SoundCloud playlists hold {LIMIT} tracks, so SwiftCloud keeps the rest here. [sc:main={main_id}]"
    )
}

/// The main playlist id from a part's description: the first `\[(sc|ubc):main=(\d+)\]`
/// match, converted like Swift's `Int64(_:)` (a first match with non-ASCII digits or too
/// many of them gives `None`, without looking further).
pub fn main_id_from_description(text: Option<&str>) -> Option<i64> {
    let text = text?;
    // Where each marker's first well-formed match starts, and what it holds.
    let first = |open: &str| -> Option<(usize, Option<i64>)> {
        let mut from = 0;
        while let Some(at) = text[from..].find(open) {
            let digits_start = from + at + open.len();
            let rest = &text[digits_start..];
            let digits_len: usize =
                rest.chars().take_while(|&c| crate::unicode::is_decimal_digit(c)).map(char::len_utf8).sum();
            if digits_len > 0 && rest[digits_len..].starts_with(']') {
                let digits = &rest[..digits_len];
                return Some((from + at, if digits.is_ascii() { digits.parse().ok() } else { None }));
            }
            from = from + at + 1;
        }
        None
    };
    [first("[sc:main="), first("[ubc:main=")].into_iter().flatten().min_by_key(|&(at, _)| at)?.1
}

/// What grouping and merging read from a playlist.
pub trait PlaylistLike {
    fn id(&self) -> i64;
    fn title(&self) -> &str;
    fn owner_id(&self) -> Option<i64>;
    fn description(&self) -> Option<&str>;
    /// Every track id in order.
    fn track_ids(&self) -> &[i64];
    fn track_count(&self) -> i64;
}

/// A plain playlist summary (enough for grouping, merging and the edit plans).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistInfo {
    pub id: i64,
    pub title: String,
    pub owner_id: Option<i64>,
    pub description: Option<String>,
    pub track_ids: Vec<i64>,
    pub track_count: i64,
}

impl PlaylistLike for PlaylistInfo {
    fn id(&self) -> i64 {
        self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn owner_id(&self) -> Option<i64> {
        self.owner_id
    }
    fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
    fn track_ids(&self) -> &[i64] {
        &self.track_ids
    }
    fn track_count(&self) -> i64 {
        self.track_count
    }
}

impl PlaylistInfo {
    /// One playlist made of this main playlist followed by its parts, in order.
    pub fn merged<P: PlaylistLike>(&self, parts: &[&P]) -> PlaylistInfo {
        PlaylistInfo {
            track_ids: merged_track_ids(self, parts),
            track_count: merged_track_count(self, parts),
            ..self.clone()
        }
    }
}

/// Parts of each main playlist among one owner's playlists, in order (by k). A part goes
/// to the playlist its description names, if that is among `playlists`; else to the
/// non-part playlist with its base title and the same owner.
pub fn group<P: PlaylistLike>(playlists: &[P]) -> HashMap<i64, Vec<&P>> {
    let mains: Vec<&P> = playlists.iter().filter(|p| !is_part_title(p.title())).collect();
    let mut out: HashMap<i64, Vec<&P>> = HashMap::new();
    for p in playlists {
        let Some(info) = parse(p.title()) else { continue };
        let owner = p.owner_id();
        let main_id = main_id_from_description(p.description())
            .and_then(|id| mains.iter().find(|m| m.id() == id).map(|m| m.id()))
            .or_else(|| mains.iter().find(|m| m.title() == info.base && m.owner_id() == owner).map(|m| m.id()));
        if let Some(main_id) = main_id {
            out.entry(main_id).or_default().push(p);
        }
    }
    for parts in out.values_mut() {
        parts.sort_by_key(|p| parse(p.title()).map_or(0, |t| t.index));
    }
    out
}

/// Ids of every grouped part (hidden from the library listing).
pub fn part_ids<P: PlaylistLike>(groups: &HashMap<i64, Vec<&P>>) -> HashSet<i64> {
    groups.values().flatten().map(|p| p.id()).collect()
}

pub fn merged_track_ids<M: PlaylistLike + ?Sized, P: PlaylistLike>(main: &M, parts: &[&P]) -> Vec<i64> {
    let mut ids = main.track_ids().to_vec();
    for p in parts {
        ids.extend_from_slice(p.track_ids());
    }
    ids
}

pub fn merged_track_count<M: PlaylistLike + ?Sized, P: PlaylistLike>(main: &M, parts: &[&P]) -> i64 {
    main.track_count() + parts.iter().map(|p| p.track_count()).sum::<i64>()
}

/// Whether opening this playlist should look for parts: only a full 500-track playlist
/// can have them, so others cost nothing extra.
pub fn may_have_parts(is_system: bool, title: &str, track_ids_len: usize, track_count: i64) -> bool {
    !is_system && !is_part_title(title) && (track_ids_len >= LIMIT || track_count > LIMIT as i64)
}

/// The main playlist's own share before merging: its first 500 ids and at most 500 tracks.
pub fn main_only(track_ids: &[i64], track_count: i64) -> (Vec<i64>, i64) {
    (track_ids[..track_ids.len().min(LIMIT)].to_vec(), track_count.min(LIMIT as i64))
}

/// Splits a full track list into the main playlist's 500 and each part's 500. An empty list
/// is one empty chunk (the main playlist always exists).
pub fn chunks(ids: &[i64]) -> Vec<Vec<i64>> {
    if ids.is_empty() {
        return vec![vec![]];
    }
    ids.chunks(LIMIT).map(<[i64]>::to_vec).collect()
}

/// SoundCloud's `sharing` value.
pub fn sharing(is_private: bool) -> &'static str {
    if is_private {
        "private"
    } else {
        "public"
    }
}

/// Before editing: api-v2 hydrates only the first few embedded tracks, so ids come from the
/// raw array, and a list shorter than `track_count` must not be written back.
pub fn check_complete(ids_len: usize, track_count: Option<i64>) -> Result<(), String> {
    let expected = track_count.unwrap_or(ids_len as i64);
    if ids_len as i64 == expected {
        Ok(())
    } else {
        Err(format!("playlist has {expected} tracks but only {ids_len} ids came back; not saving"))
    }
}

/// Attributes of one playlist write (`PUT playlists/<urn>` / `POST playlists` with
/// `{"playlist": {…}}`); `None` fields are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistEdit {
    pub title: Option<String>,
    pub description: Option<String>,
    pub sharing: Option<String>,
    /// "album", "ep", "single", "compilation"; "playlist" for none of them.
    pub set_type: Option<String>,
    /// Track ids in order (sent as `[{"urn": "soundcloud:tracks:<id>"}]`).
    pub tracks: Option<Vec<i64>>,
}

impl PlaylistEdit {
    pub fn is_empty(&self) -> bool {
        self == &PlaylistEdit::default()
    }
}

/// One network operation of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaylistOp {
    /// Update an existing playlist (the main one or a part).
    Update { id: i64, edit: PlaylistEdit },
    /// Create part `index` (1-based k of n); title, description, sharing and tracks are set.
    Create { index: usize, edit: PlaylistEdit },
    /// Delete a playlist. Swift ignores failures deleting parts during `delete`
    /// (`best_effort`), but not when a reflow drops a part.
    Delete { id: i64, best_effort: bool },
}

/// A part after the plan has run: one that existed, or the one `Create { index }` made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartSlot {
    Existing(i64),
    Created(usize),
}

/// A part as read before editing (authoritative ids from `check_complete`d reads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingPart {
    pub id: i64,
    pub title: String,
    pub track_ids: Vec<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WritePlan {
    pub ops: Vec<PlaylistOp>,
    /// The parts in order once the plan has run (re-read these afterwards).
    pub parts_after: Vec<PartSlot>,
}

/// `writeGroup`: lays `ids` out over the main playlist and its parts. The main keeps the
/// first 500; parts are updated, created or deleted to hold the rest and renumbered
/// "(k of n - SC)". Only what changed is written; a retitled part (a classic `- UBC` one
/// included) also gets this app's description.
pub fn plan_write(
    main_id: i64,
    title: &str,
    sharing: &str,
    main_ids: &[i64],
    existing: &[ExistingPart],
    ids: &[i64],
) -> WritePlan {
    let chunks = chunks(ids);
    let mut plan = WritePlan::default();
    if chunks[0] != main_ids {
        plan.ops.push(PlaylistOp::Update {
            id: main_id,
            edit: PlaylistEdit { tracks: Some(chunks[0].clone()), ..Default::default() },
        });
    }
    let n = chunks.len() - 1;
    for (i, chunk) in chunks.iter().enumerate().skip(1) {
        let part_title = self::title(title, i, n);
        match existing.get(i - 1) {
            Some(e) => {
                let retitled = e.title != part_title;
                let edit = PlaylistEdit {
                    tracks: (e.track_ids != *chunk).then(|| chunk.clone()),
                    title: retitled.then_some(part_title),
                    description: retitled.then(|| description(title, main_id)),
                    ..Default::default()
                };
                if !edit.is_empty() {
                    plan.ops.push(PlaylistOp::Update { id: e.id, edit });
                }
                plan.parts_after.push(PartSlot::Existing(e.id));
            }
            None => {
                plan.ops.push(PlaylistOp::Create {
                    index: i,
                    edit: PlaylistEdit {
                        title: Some(part_title),
                        sharing: Some(sharing.to_string()),
                        description: Some(description(title, main_id)),
                        tracks: Some(chunk.clone()),
                        set_type: None,
                    },
                });
                plan.parts_after.push(PartSlot::Created(i));
            }
        }
    }
    for e in existing.iter().skip(n) {
        plan.ops.push(PlaylistOp::Delete { id: e.id, best_effort: false });
    }
    plan
}

/// `mutate`: applies `edit` to the whole list (main + parts, in order) and plans writing it
/// back. `None` when the edit changes nothing (Swift then writes nothing).
pub fn plan_mutate(
    main_id: i64,
    title: &str,
    sharing: &str,
    main_ids: &[i64],
    existing: &[ExistingPart],
    edit: impl FnOnce(&mut Vec<i64>),
) -> Option<WritePlan> {
    let mut current = main_ids.to_vec();
    for e in existing {
        current.extend_from_slice(&e.track_ids);
    }
    let mut ids = current.clone();
    edit(&mut ids);
    (ids != current).then(|| plan_write(main_id, title, sharing, main_ids, existing, &ids))
}

/// `add(trackIDs:)`: appends the ids not already in the list (each once).
pub fn add_tracks(ids: &mut Vec<i64>, new: &[i64]) {
    for &id in new {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
}

/// `remove(trackIDs:)`: drops every occurrence of each id.
pub fn remove_tracks(ids: &mut Vec<i64>, remove: &HashSet<i64>) {
    ids.retain(|id| !remove.contains(id));
}

/// `reorder`: takes `order` only if it is a permutation of the list (same set, same length).
pub fn reorder_tracks(ids: &mut Vec<i64>, order: &[i64]) {
    let same_set = ids.iter().collect::<HashSet<_>>() == order.iter().collect::<HashSet<_>>();
    if same_set && ids.len() == order.len() {
        *ids = order.to_vec();
    }
}

/// `create`: the ids deduplicated (first occurrence wins) and the main playlist's share.
/// Create the main playlist with `main_tracks`; if `needs_parts`, follow with
/// `plan_write(new_id, title, sharing, &main_tracks, &[], &all)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatePlan {
    pub main_tracks: Vec<i64>,
    pub all: Vec<i64>,
}

impl CreatePlan {
    pub fn needs_parts(&self) -> bool {
        self.all.len() > LIMIT
    }
}

pub fn plan_create(track_ids: &[i64]) -> CreatePlan {
    let mut seen = HashSet::new();
    let all: Vec<i64> = track_ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let main_tracks = chunks(&all).swap_remove(0);
    CreatePlan { main_tracks, all }
}

/// `rename`: the main playlist's title, then each part renumbered under the new base with
/// a fresh description.
pub fn plan_rename(main_id: i64, new_title: &str, part_ids: &[i64]) -> Vec<PlaylistOp> {
    let mut ops = vec![PlaylistOp::Update {
        id: main_id,
        edit: PlaylistEdit { title: Some(new_title.to_string()), ..Default::default() },
    }];
    for (i, &id) in part_ids.iter().enumerate() {
        ops.push(PlaylistOp::Update {
            id,
            edit: PlaylistEdit {
                title: Some(title(new_title, i + 1, part_ids.len())),
                description: Some(description(new_title, main_id)),
                ..Default::default()
            },
        });
    }
    ops
}

/// `setPrivacy`: the main playlist, then every part.
pub fn plan_privacy(main_id: i64, is_private: bool, part_ids: &[i64]) -> Vec<PlaylistOp> {
    std::iter::once(main_id)
        .chain(part_ids.iter().copied())
        .map(|id| PlaylistOp::Update {
            id,
            edit: PlaylistEdit { sharing: Some(sharing(is_private).to_string()), ..Default::default() },
        })
        .collect()
}

/// `delete`: the main playlist (must succeed), then each part (failures ignored).
pub fn plan_delete(main_id: i64, part_ids: &[i64]) -> Vec<PlaylistOp> {
    std::iter::once(PlaylistOp::Delete { id: main_id, best_effort: false })
        .chain(part_ids.iter().map(|&id| PlaylistOp::Delete { id, best_effort: true }))
        .collect()
}

#[cfg(test)]
mod tests;
