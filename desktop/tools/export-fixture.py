#!/usr/bin/env python3 -I
"""Exports a Liked Tracks fixture for swiftcloud from the app's cache database.

    python3 -I desktop/tools/export-fixture.py [--db PATH] [--out build/fixtures] [--count 40]
                                              [--now-playing-title PREFIX]

Opens ~/Library/Application Support/SwiftCloud/db.sqlite (else the pre-rename NativeCloud one) strictly read-only (URI
mode=ro) and reads only the public catalogue tables: like_index, tracks, users,
playlists, offline_tracks (state only) and unavailable_tracks (count only). It never
touches the kv table (tokens live there).

Writes <out>/likes.json and downloads artwork thumbnails into <out>/art/ plus the
now-playing track's public waveform JSON, so rows show the same images as the
reference screenshots. <out> is under build/ (gitignored): the data is the user's.
"""
import argparse
import json
import os
import re
import sqlite3
import sys
import urllib.request

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
DEFAULT_DB = next(
    (p for p in (os.path.expanduser(f"~/Library/Application Support/{d}/db.sqlite") for d in ("SwiftCloud", "NativeCloud")) if os.path.exists(p)),
    os.path.expanduser("~/Library/Application Support/SwiftCloud/db.sqlite"),
)
PART_TITLE = re.compile(r"\(\d+ of \d+ - UBC\)\s*$")


def fetch(url, dest):
    if os.path.exists(dest) and os.path.getsize(dest) > 0:
        return True
    try:
        req = urllib.request.Request(url, headers={"User-Agent": "swiftcloud-fixture/1"})
        with urllib.request.urlopen(req, timeout=20) as r:
            data = r.read()
        with open(dest, "wb") as f:
            f.write(data)
        return True
    except Exception as e:  # network is optional: rows fall back to placeholders
        print(f"  skip {url}: {e}", file=sys.stderr)
        return False


def fix_extension(out_dir, rel):
    """SoundCloud serves JPEG bytes under some .png URLs: name the file by its content."""
    path = os.path.join(out_dir, rel)
    with open(path, "rb") as f:
        head = f.read(8)
    ext = ".png" if head.startswith(b"\x89PNG") else ".jpg" if head[:2] == b"\xff\xd8" else os.path.splitext(rel)[1]
    if not rel.endswith(ext):
        new = os.path.splitext(rel)[0] + ext
        os.replace(path, os.path.join(out_dir, new))
        return new
    return rel


def artwork_variant(url, size):
    # SoundCloud serves -large (100 px); t120x120 / t300x300 / t500x500 are the same image.
    return url.replace("-large.", f"-{size}.") if url else None


def compact_count(n):
    """Theme.count: 999, 12.3K, 1.2M (compact name, 0…1 fraction digits)."""
    if n is None or n < 0:
        return ""
    for div, suffix in ((1_000_000_000, "B"), (1_000_000, "M"), (1_000, "K")):
        if n >= div:
            v = n / div
            s = f"{v:.1f}".rstrip("0").rstrip(".")
            # 999.95K rounds up to the next unit like Foundation does
            if s == "1000" and suffix != "B":
                continue
            return s + suffix
    return str(n)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--db", default=DEFAULT_DB)
    ap.add_argument("--out", default=os.path.join(ROOT, "build", "fixtures"))
    ap.add_argument("--count", type=int, default=40)
    ap.add_argument("--now-playing-title", default="Automotivo Da Sequencia",
                    help="title prefix of the track shown in the player bar (the reference "
                         "screenshots show this one); falls back to the first like")
    args = ap.parse_args()

    os.makedirs(os.path.join(args.out, "art"), exist_ok=True)
    db = sqlite3.connect(f"file:{args.db}?mode=ro", uri=True)
    db.execute("PRAGMA query_only = ON")

    def track_row(r):
        tid, title, dur, art, wave, js = r
        j = json.loads(js) if js else {}
        user = j.get("user") or {}
        return {
            "id": tid,
            "title": title or j.get("title", ""),
            "artist": user.get("username", ""),
            "verified": bool(user.get("verified")),
            "plays": j.get("playCount"),
            "plays_text": compact_count(j.get("playCount")),
            "duration_ms": dur or j.get("durationMS", 0),
            "artwork_url": art,
            "waveform_url": wave,
        }

    rows = db.execute(
        """SELECT t.id, t.title, t.duration_ms, t.artwork_url, t.waveform_url, t.json
           FROM like_index l JOIN tracks t ON t.id = l.track_id
           WHERE l.deleted = 0 ORDER BY l.position LIMIT ?""", (args.count,)).fetchall()
    tracks = [track_row(r) for r in rows]
    total = db.execute(
        "SELECT count(*) FROM like_index l JOIN tracks t ON t.id = l.track_id WHERE l.deleted = 0").fetchone()[0]
    ready = {r[0] for r in db.execute("SELECT track_id FROM offline_tracks WHERE state = 'ready'")}
    unavailable = db.execute("SELECT count(DISTINCT track_id) FROM unavailable_tracks").fetchone()[0]

    print(f"{len(tracks)} of {total} likes")
    for t in tracks:
        t["downloaded"] = t["id"] in ready
        url = artwork_variant(t.pop("artwork_url"), "t120x120")
        t["artwork"] = None
        if url:
            ext = os.path.splitext(url)[1] or ".jpg"
            name = f"art/{t['id']}{ext}"
            if fetch(url, os.path.join(args.out, name)):
                t["artwork"] = fix_extension(args.out, name)

    # Now playing: the reference captures' track if cached, else the first like.
    np_row = db.execute(
        """SELECT id, title, duration_ms, artwork_url, waveform_url, json FROM tracks
           WHERE title LIKE ? LIMIT 1""", (args.now_playing_title + "%",)).fetchone()
    now = track_row(np_row) if np_row else dict(tracks[0])
    now["downloaded"] = now["id"] in ready
    url = artwork_variant(now.pop("artwork_url", None), "t120x120") if np_row else None
    if np_row:
        now["artwork"] = None
        if url:
            name = f"art/{now['id']}{os.path.splitext(url)[1] or '.jpg'}"
            if fetch(url, os.path.join(args.out, name)):
                now["artwork"] = fix_extension(args.out, name)
    now["waveform"] = []
    if now.get("waveform_url"):
        wpath = os.path.join(args.out, f"wave-{now['id']}.json")
        if fetch(now["waveform_url"], wpath):
            raw = json.load(open(wpath)).get("samples", [])
            peak = max(raw) if raw else 1
            # Same normalisation as CoreKit's WaveformStore: divide by the maximum.
            now["waveform"] = [round(v / peak, 4) for v in raw]
    now["liked"] = True

    # Account (sidebar profile row + footer): the owner of the most of your playlists'
    # is not knowable without the session, so take the owner of the newest playlist
    # that carries a "(k of n - UBC)" part (only this app creates those) or the most
    # common owner otherwise.
    owner = None
    for (title, oid) in db.execute("SELECT title, owner_id FROM playlists ORDER BY fetched_at DESC"):
        if title and PART_TITLE.search(title):
            owner = oid
            break
    account = None
    playlists = []
    if owner:
        u = db.execute("SELECT username, avatar_url, json FROM users WHERE id = ?", (owner,)).fetchone()
        if u:
            uj = json.loads(u[2]) if u[2] else {}
            handle = (uj.get("permalinkURL") or "").rstrip("/").split("/")[-1] or u[0]
            account = {"username": u[0], "handle": handle, "avatar": None}
            av = (u[1] or "").replace("-large.", "-t120x120.")
            if av and fetch(av, os.path.join(args.out, "art", f"avatar-{owner}.jpg")):
                account["avatar"] = f"art/avatar-{owner}.jpg"
        for (pid, title, js) in db.execute(
                "SELECT id, title, json FROM playlists WHERE owner_id = ?", (owner,)):
            pj = json.loads(js) if js else {}
            if PART_TITLE.search(title or "") or pj.get("isAlbum"):
                continue
            art = None
            purl = pj.get("artworkURL") or next(
                (t.get("artworkURL") for t in (pj.get("tracks") or []) if t.get("artworkURL")), None)
            if not purl and pj.get("trackIDs"):
                # api-v2 hydrates only the first tracks: fall back to the cached track row.
                row = db.execute("SELECT artwork_url FROM tracks WHERE id = ?", (pj["trackIDs"][0],)).fetchone()
                purl = row[0] if row else None
            purl = artwork_variant(purl, "t120x120")
            if purl and fetch(purl, os.path.join(args.out, "art", f"pl-{pid}.jpg")):
                art = fix_extension(args.out, f"art/pl-{pid}.jpg")
            playlists.append({"title": title, "created": pj.get("createdAt", ""), "artwork": art})
        playlists.sort(key=lambda p: str(p["created"]), reverse=True)
        for p in playlists:
            p.pop("created", None)

    out = {
        "about": "Generated by desktop/tools/export-fixture.py from the app cache (read-only). User data: keep under build/.",
        "account": account,
        "likes_total": total,
        "likes_synced": "Synced 1 hr. ago",
        "unavailable_count": unavailable,
        "downloads_active": 0,
        "playlists": playlists[:12],
        "tracks": tracks,
        "now_playing": now,
        "shuffle": True,
        "repeat": "off",
        "muted": True,
        "volume": 0.0,
    }
    with open(os.path.join(args.out, "likes.json"), "w") as f:
        json.dump(out, f, indent=1, ensure_ascii=False)
    print(os.path.join(args.out, "likes.json"))


if __name__ == "__main__":
    main()
