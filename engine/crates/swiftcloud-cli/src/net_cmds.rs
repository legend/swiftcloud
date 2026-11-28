//! Live, read-only checks of the catalog and library sync (CoreKitCLI's `smoke`,
//! `likes-sync`, `search`, `charts`, `unavailable` counterparts). Every run starts
//! from an empty in-memory store, so nothing touches the app's database, and nothing
//! here writes to the account: official-API writes rotate the app's refresh token
//! (AGENTS.md, Safety), so they stay out of the CLI.

use std::sync::Arc;
use std::time::Instant;

use swiftcloud_core::auth::OfficialSession;
use swiftcloud_core::catalog::{chart_genres, Catalog};
use swiftcloud_core::dto::{FeedKind, SelectionItem, TrackInfo};
use swiftcloud_core::library_edit::PlaylistLibrary;
use swiftcloud_core::sync::{
    fixed_account, me, FollowLibrary, HistorySync, LikesLibrary, RepostLibrary, UnavailableLibrary,
};
use swiftcloud_core::sync_store::{MemoryStore, SyncStore, TTL_SECS};

type R = Result<(), String>;

fn catalog() -> Arc<Catalog> {
    let store: Arc<dyn SyncStore> = Arc::new(MemoryStore::new());
    let official = Arc::new(OfficialSession::new(store.clone()));
    Arc::new(Catalog::new(crate::client(), store, official))
}

fn signed_in(c: &Catalog) -> Result<i64, String> {
    if !c.client().is_signed_in() {
        return Err("needs a session token (SWIFTCLOUD_TOKEN or recon/oauth_token.txt)".into());
    }
    let u = me(c).map_err(|e| e.to_string())?;
    println!("signed in as {} (id {})", u.username, u.id);
    Ok(u.id)
}

fn line(t: &TrackInfo) -> String {
    let s = t.track.duration_ms / 1000;
    format!("{:>12}  {} — {}  {}:{:02}", t.id(), t.artist_name(), t.track.title, s / 60, s % 60)
}

fn check(ok: bool, what: &str, failures: &mut usize) {
    println!("{} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        *failures += 1;
    }
}

/// Full likes sync: ids paging, fresh lookup in batches of 50, unavailable detection.
pub fn sync_likes() -> R {
    let c = catalog();
    let uid = signed_in(&c)?;
    let account = fixed_account(Some(uid));
    let un = Arc::new(UnavailableLibrary::new(c.clone(), account.clone()));
    let likes = LikesLibrary::new(c.clone(), account).with_unavailable(un.clone());
    let t = Instant::now();
    let how = likes.load();
    if let Some(e) = likes.last_error() {
        return Err(e);
    }
    println!(
        "{how:?}: {} liked ids, {} listed, in {:.1} s",
        likes.total_count(),
        likes.tracks().len(),
        t.elapsed().as_secs_f64()
    );
    for t in likes.tracks().iter().take(5) {
        println!("  {}", line(t));
    }
    let entries = un.entries();
    println!("{} unavailable (removed or blocked):", entries.len());
    for e in entries.iter().take(20) {
        println!("  {:>12}  {:?}  {}", e.record.track_id, e.record.reason, e.record.source);
    }
    // A second load right away must be the cheap head check.
    let again = LikesLibrary::new(c.clone(), fixed_account(Some(uid)));
    let how = again.load();
    println!("second load: {how:?}");
    Ok(())
}

pub fn search(query: &str, category: &str) -> R {
    let c = catalog();
    let cat = if category == "all" { "" } else { category };
    let r = c.search(query, cat, None, 30).map_err(|e| e.to_string())?;
    println!(
        "{} tracks, {} users, {} playlists (total {:?}, more: {})",
        r.tracks.len(),
        r.users.len(),
        r.playlists.len(),
        r.total,
        r.next_href.is_some()
    );
    for t in r.tracks.iter().take(10) {
        println!("  {}", line(t));
    }
    for u in r.users.iter().take(5) {
        println!("  user {:>10}  {} (@{})", u.id, u.username, u.handle());
    }
    for p in r.playlists.iter().take(5) {
        println!("  set  {:>10}  {} ({} tracks)", p.id, p.title, p.track_count);
    }
    if let Some(next) = r.next_href.as_deref() {
        let more = c.search(query, cat, Some(next), 30).map_err(|e| e.to_string())?;
        println!("page 2: {} tracks", more.tracks.len());
    }
    let s = c.search_suggestions(query).map_err(|e| e.to_string())?;
    println!("suggestions: {}", s.join(" | "));
    Ok(())
}

/// One chart, or with `all` every chart the Charts page offers (each must load ≥20
/// tracks with artists, like CoreKitCLI charts).
pub fn charts(kind: &str, genre: &str, all: bool) -> R {
    let c = catalog();
    if !all {
        let t = c.charts(kind, genre, 50).map_err(|e| e.to_string())?;
        println!("{kind} · {genre}: {} tracks", t.len());
        for t in t.iter().take(10) {
            println!("  {}", line(t));
        }
        return Ok(());
    }
    let mut failures = 0;
    for kind in ["trending", "buzzing"] {
        for g in chart_genres(kind) {
            match c.charts(kind, g.id, 50) {
                Ok(t) => check(
                    t.len() >= 20 && t.iter().all(|t| t.user.is_some()),
                    &format!("{kind} · {}: {} tracks", g.name, t.len()),
                    &mut failures,
                ),
                Err(e) => check(false, &format!("{kind} · {}: {e}", g.name), &mut failures),
            }
        }
    }
    if failures > 0 {
        return Err(format!("{failures} charts failed"));
    }
    Ok(())
}

pub fn feed() -> R {
    let c = catalog();
    signed_in(&c)?;
    let page = c.stream(None).map_err(|e| e.to_string())?;
    println!("{} entries (more: {})", page.items.len(), page.next.is_some());
    for e in page.items.iter().take(15) {
        let what = e
            .track
            .as_ref()
            .map(|t| t.track.title.clone())
            .or_else(|| e.playlist.as_ref().map(|p| format!("[set] {}", p.title)))
            .unwrap_or_default();
        let by = e.actor.as_ref().map(|a| a.username.as_str()).unwrap_or("?");
        let tag = if e.kind == FeedKind::Track || e.kind == FeedKind::Playlist { "post" } else { "repost/like" };
        println!("  {tag:<11} {by}: {what}");
    }
    if let Some(next) = page.next.as_deref() {
        println!("page 2: {} entries", c.stream(Some(next)).map_err(|e| e.to_string())?.items.len());
    }
    Ok(())
}

pub fn track_page(id: i64) -> R {
    let c = catalog();
    let t = c.track(id, false).map_err(|e| e.to_string())?;
    println!("{}", line(&t));
    println!(
        "  plays {:?} likes {:?} reposts {:?} comments {:?} genre {:?} tags {:?}",
        t.play_count, t.likes_count, t.reposts_count, t.comment_count, t.genre, t.tags
    );
    let related = c.related(id, 30).map_err(|e| e.to_string())?;
    println!("{} related", related.len());
    for r in related.iter().take(5) {
        println!("  {}", line(r));
    }
    let comments = c.comments(id, None).map_err(|e| e.to_string())?;
    let threads = swiftcloud_core::dto::CommentThread::group(comments.items.clone());
    println!("{} comments in {} threads (more: {})", comments.items.len(), threads.len(), comments.next.is_some());
    Ok(())
}

pub fn user(id: i64) -> R {
    let c = catalog();
    let u = c.user(id, 0).map_err(|e| e.to_string())?;
    println!(
        "{} (@{}) followers {:?} tracks {:?} playlists {:?} verified {}",
        u.username,
        u.handle(),
        u.followers_count,
        u.track_count,
        u.playlist_count,
        u.verified
    );
    let e =
        |r: Result<usize, swiftcloud_core::Error>| r.map(|n| n.to_string()).unwrap_or_else(|e| format!("error: {e}"));
    println!("  tracks:     {}", e(c.user_tracks(id, None).map(|p| p.items.len())));
    println!("  top tracks: {}", e(c.user_top_tracks(id).map(|t| t.len())));
    println!("  playlists:  {}", e(c.user_playlists(id, false, None).map(|p| p.items.len())));
    println!("  albums:     {}", e(c.user_playlists(id, true, None).map(|p| p.items.len())));
    println!("  likes:      {}", e(c.user_likes(id, None).map(|p| p.items.len())));
    println!("  reposts:    {}", e(c.user_reposts(id, None).map(|p| p.items.len())));
    println!("  followers:  {}", e(c.followers(id, None).map(|p| p.items.len())));
    println!("  followings: {}", e(c.followings(id, None).map(|p| p.items.len())));
    println!("  related:    {}", e(c.related_artists(id).map(|u| u.len())));
    Ok(())
}

pub fn home() -> R {
    let c = catalog();
    let h = c.home();
    println!("{} selections, {} trending", h.selections.len(), h.trending.len());
    for s in &h.selections {
        let sets = s.items.iter().filter(|i| matches!(i, SelectionItem::Playlist(_))).count();
        println!("  {} ({} sets, {} users)", s.title, sets, s.items.len() - sets);
    }
    if h.selections.is_empty() && h.trending.is_empty() {
        return Err("home came back empty".into());
    }
    Ok(())
}

/// Own playlists (long ones merged with their hidden parts) and liked ones.
pub fn playlists() -> R {
    let c = catalog();
    let uid = signed_in(&c)?;
    let lib = PlaylistLibrary::new(c.clone(), fixed_account(Some(uid)));
    lib.refresh();
    if let Some(e) = lib.last_error() {
        return Err(e);
    }
    let own = lib.playlists();
    println!("{} own, {} liked", own.len(), lib.liked().len());
    for p in &own {
        let parts = lib.part_ids(p.id).len();
        let note = if parts > 0 { format!(" + {parts} hidden parts") } else { String::new() };
        println!("  {:>10}  {} ({} tracks{note})", p.id, p.title, p.track_count);
    }
    Ok(())
}

/// One playlist by id or urn, fully hydrated (and merged if it has parts).
pub fn playlist(arg: &str) -> R {
    let c = catalog();
    let p = if arg.starts_with("soundcloud:") {
        c.playlist_by_urn(arg)
    } else {
        c.playlist(arg.parse().map_err(|_| "expected a playlist id or urn".to_string())?, TTL_SECS)
    }
    .map_err(|e| e.to_string())?;
    let lib = PlaylistLibrary::new(c.clone(), fixed_account(None));
    let merged = lib.merged(&p);
    println!(
        "{}: {} ids, {} hydrated (track_count {}); merged {} ids",
        p.title,
        p.track_ids.len(),
        p.tracks.len(),
        p.track_count,
        merged.track_ids.len()
    );
    if p.track_ids.len() as i64 != p.track_count {
        println!("  note: SoundCloud returned fewer ids than track_count");
    }
    Ok(())
}

pub fn library() -> R {
    let c = catalog();
    let uid = signed_in(&c)?;
    let account = fixed_account(Some(uid));
    let r = RepostLibrary::new(c.clone(), account.clone());
    r.load();
    let f = FollowLibrary::new(c.clone(), account);
    f.load();
    println!("following {}", f.following_ids().len());
    let h = HistorySync::new(c.clone()).sync_from_server().map_err(|e| e.to_string())?;
    println!("{} plays in server history", h.len());
    for (t, _) in h.iter().take(5) {
        println!("  {}", line(t));
    }
    Ok(())
}

/// The auth broker answers (health + public config). No token is involved.
pub fn auth_check() -> R {
    let store: Arc<dyn SyncStore> = Arc::new(MemoryStore::new());
    let s = OfficialSession::new(store);
    let url = s.authorize_url().map_err(|e| e.to_string())?;
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("?");
    println!("broker config ok; authorize URL built for {host} (PKCE S256, nc. state)");
    Ok(())
}

/// Scrape a current client_id from soundcloud.com (it is public; printed).
pub fn client_id() -> R {
    let agent = crate::client().agent().clone();
    match swiftcloud_core::api::scrape_client_id(&agent) {
        Some(id) => {
            println!("scraped client_id {id} (fallback {})", swiftcloud_core::api::FALLBACK_CLIENT_ID);
            Ok(())
        }
        None => Err("no client_id found in soundcloud.com's bundles".into()),
    }
}
