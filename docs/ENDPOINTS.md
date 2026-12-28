# SoundCloud API — Verified Surface (reverse-engineered 2026-10-19)

Everything below was extracted from the production web-app JS bundles (`recon/bundles/`) and
**verified live with HTTP calls** using the user's real account (`recon/*.json` hold raw responses).
Do NOT guess endpoints or shapes — use this document. Raw registry: `recon/bundles/`, method map in this file.

## Hosts & constants

| thing | value |
|---|---|
| api-v2 base | `https://api-v2.soundcloud.com/` |
| api-auth base | `https://api-auth.soundcloud.com/` |
| secure (auth UI + token) | `https://secure.soundcloud.com/` |
| web proxy | `https://soundcloud.com/` (`/-/code-exchange`, `/-/refresh-token`) |
| media resolve | `https://api-v2.soundcloud.com/media/<urn>/<uuid>/stream/hls` → signed `https://playback.media-streaming.soundcloud.cloud/.../playlist.m3u8` |
| waveform JSON | `https://wave.sndcdn.com/<key>.json` |
| artwork/avatar | `https://i1.sndcdn.com/artworks-...-large.jpg` (also `t500x500`, `t120x120`, `badge`, `-t500x500`) |
| visuals | `https://visuals-queue.soundcloud.com/visuals` (skip in v1) |
| current `client_id` | `QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k` (rotates; app must fetch from `soundcloud.com` HTML/JS if 401/403 on client_id) |
| `app_version` | `1792400581` (send as query param, cosmetic) |
| common params | `client_id`, `app_version`, `app_locale=en`, `linked_partitioning=1` (paging) |

## Auth (verified)

- **Session token**: `Authorization: Bearer <token>` header on all api-v2 calls (verified
  2026-11: the same token answers 401 under `Authorization: OAuth …`, 200 under Bearer).
- **Where the token lives in a browser** (verified 2026-11): the `oauth_token` cookie is now
  a site-only JWT (~1 day) that api-v2 accepts as a Bearer while it lasts; the long-lived
  classic `2-…` token is the `_soundcloud_session` cookie on `api-auth.soundcloud.com`,
  base64-wrapped — prefer it, fall back to the JWT, and let `/me` decide which is signed in
  (an anonymous session is `2-…` shaped too). Every browser profile is its own candidate
  (people keep one account per profile): the app probes each with a handler-free `/me` and
  picks by account — a renewal or switch only ever adopts the account it is for.
- **Login (native)**: PKCE at `GET https://secure.soundcloud.com/oauth/authorize?client_id=…&response_type=code&code_challenge=<S256>&code_challenge_method=S256&redirect_uri=…&scope=non-expiring`
  → exchange `POST https://secure.soundcloud.com/oauth/token` (`grant_type=authorization_code`,
  later `grant_type=refresh_token`) with `includeCredentials`. Response: `access_token, refresh_token, expires_in, scope`.
- **Keepalive / remint**: `GET https://api-auth.soundcloud.com/oauth/session?client_id=…` with the
  session cookies → `{"session":true}`. On API 401: try `refresh_token` grant; if unknown, re-login quietly.
- **Cookie import**: Chrome-family browsers (Chrome/Brave/Edge) expose cookies over CDP
  (`Storage.getCookies`); Firefox via `cookies.sqlite`; the ones that matter: `oauth_token`,
  `sc_session`, `_soundcloud_session` (api-auth), `connectId`. Verified working: the Brave CDP pull
  in this repo's `recon/sc_cookies.json`.
- Anonymous browsing (logged out) works for public endpoints with just `client_id`.

## Response conventions

- Every object has `kind` (`track|playlist|user|system-playlist|…`) and numeric `id`.
- Paged lists: `{"collection": [...], "next_href": "…full URL with cursor…"}` when
  `linked_partitioning=1`; `next_href` may be absent on last page. **Max page sizes observed:
  `me/track_likes/ids` → 200, hydrated likes → 100, tracks batch → 50 ids.**
- Timestamps ISO-8601 UTC. Durations in **ms**. URNs look like `soundcloud:tracks:1615092312`.
- `track.media.transcodings[]`: `{url, format: {protocol: "hls"|"progressive", mime_type}, quality: "sq"|"hq", preset}`.
  Resolve a transcoding by GET-ing its `url` (`+client_id`): returns `{"url": "<signed CDN url>"}`.
  Free accounts: mostly `hls` (aac 256k / opus / mp3 presets). AVPlayer plays the m3u8 natively.
- `track.waveform_url` → JSON `{width:1800, height:140, samples:[1800 ints]}` (monophonic peaks;
  normalize by max at render time).

## Verified endpoints (all tested against the live API)

### Me / library
- `GET /me?client_id=` — full profile. Fields incl. `id, username, avatar_url, permalink_url, country_code, consumer_subscription, likes_count, playlist_count, track_count, followings_count, followers_count`.
- `GET /me/track_likes/ids?limit=200` → `{collection:[trackIds…]}` + `next_href` (cursor `offset=<ISOts>,urn`). **~0.2 s/page.**
- `GET /users/<id>/track_likes?limit=100` → hydrated `{created_at, kind, track}` + `next_href`. **~0.7 s/100.**
- `GET /users/<id>/likes?limit=` — all likes (tracks+playlists mixed).
- `GET /me/playlist_likes/ids`, `GET /users/<id>/playlist_likes?limit=`
- `GET /me/play-history/tracks?limit=`, **`POST /me/play-history {"track_urn": "<track urn>"}`** (verified 2026-11 from a
  page capture; the body is just the urn — no context, no timestamp — and it answers 204; works with the session as Bearer).
- `GET /me/track_reposts/ids`, `PUT|DELETE /me/track_reposts/<id>` (repost/unrepost), `POST /me/track_reposts/<id>/caption`.
- `GET /users/<id>/playlists?limit=` — user's playlists (hydrated, `tracks` embedded, count via `track_count`).
- `GET /playlists/<id>` — playlist detail (tracks hydrated).
- `GET /me/library/all` — unified library feed (likes/reposts/playlists entries with `type`).
- `GET /me/play-history/tracks?limit=`, `POST /me/play-history` (body `{urn, context, timestamp}`), `GET /me/play-history/contexts`.
- `GET /me/followings/ids`, `PUT|DELETE /me/followings/<id>`, `GET /users/<id>/followings|followers?limit=`.
- `GET /me/shortcuts/track-likes|own-tracks|followings` — sidebar shortcuts.

### Tracks / playlists / users
- `GET /tracks/<id>` ; **batch**: `GET /tracks?ids=1,2,3` (≤50) ; `GET /tracks/<urn>` (urn form works).
- `GET /users/<id>` ; `GET /users/<id>/tracks|albums|toptracks|spotlight|comments?limit=`.
- `GET /playlists/<id>`, `POST /playlists` (create), `PUT|DELETE /playlists/<id>`.
- `GET /tracks/<id>/related?limit=` → related sounds (audio radio). Also `tracks/<id>/albums|playlists`.
- `GET /tracks/<id>/comments?threaded=0&limit=`, `POST /tracks/<id>/comments {body,timestamp}`.
- `GET /visuals?urn=<soundcloud:tracks:ID>` — hero visuals (optional).

### Editing the profile and tracks (from the site's own bundles and the official OpenAPI, 2026-11)

Verified live on 2026-11-30 (and undone): track upload, edit, artwork and delete; the bio.
Avatar, header, links and the other fields are tested against a mock only.

- `PUT /me` answers 200 `{}` whatever it does. With `"city": ""` the whole request was dropped
  every time (null clears it). Setting a city went through twice and was dropped a dozen times
  with the very same request, also after 12 minutes of quiet. At least one of those hadn't been
  dropped: it showed up 5 to 80 minutes later, so reads can be old by far more than a save waits
  for. A save counts as done once `/me` shows it, and until then only as not shown yet. (City and
  country together showed at once, the one time it was tried.)

- api-v2, session Bearer: `GET /me`; `PUT /me` (unwrapped JSON, exactly `username, permalink,
  first_name, last_name, city, country_code, description`); `PUT /me/profile/avatar`
  `{"image_data": base64}` and `DELETE`; `GET`/`POST /users/soundcloud:users:ID/web-profiles`
  (the POST takes the whole array of `{url, title, network}`). Header image:
  `GET /presign/visuals?contentType=image/jpeg` → `{url, fields}`, a multipart POST there (no
  login), then `POST /visuals {"image_url": url + key}`; `DELETE /visuals`.
- Official API, connection token: `POST /tracks` (multipart `track[title]`,
  `track[asset_data]`…), `PUT /tracks/URN` (JSON `{"track": {…}}`, or multipart for
  `track[artwork_data]`), `DELETE /tracks/URN`.
- A bot-protection answer is shown with a button to soundcloud.com; it is never retried.

### GraphQL (`POST https://graph.soundcloud.com/graphql`, header `Apollographql-Client-Name: v2`, session as Bearer) — verified 2026-11
- **Comment likes** — read: `userInteractions(parentUrn: <track urn>, interactionTypeUrn: "sc:interactiontype:reaction", targetUrns: [<comment urns>]) { interactionCounts { count interactionTypeValueUrn } targetUrn userInteraction }`.
  Write: `upsertInteraction(input: {parentUrn, interactionTypeUrn, interactionTypeValueUrn: "sc:interactiontypevalue:like", targetUrn})` / `removeInteraction(input: …)`.
  **DataDome blocks the writes from an app** (403, captcha page) — they pass with a browser's `datadome` cookie
  plus that browser's exact User-Agent and `Origin/Referer: https://soundcloud.com` (`browser::gate_pass`).
  api-v2 `POST tracks/<id>/comments` stays blocked even then (captcha); comments/replies post through the official API.
- **Followings who liked a track** ("X, Y and 27.5K others like this track") — soundcloud.com's own query
  (`TrackLikersClient`, lifted from its bundle, verified live 2026-11): `query RelatedTrackLikers($allTracksInput: AllTracksInput!)
  { allTracks(allTracksInput: $allTracksInput) { relatedLikers { users { urn username avatarUrl permalinkUrl } } } }`
  with `allTracksInput: {trackKeys: [{urn: <track urn>}]}` — one call, the site's order, ~4 users, works with the plain
  session (`Catalog::related_likers`). **The earlier claim that no such endpoint exists was wrong** — it is a GraphQL field,
  not an api-v2 one, which is why the REST probes missed it.
- `trackLikers(trackUrn: ID!, first, after)` (GraphQL) and api-v2 `tracks/<id>/likers` are the same *whole* likers list:
  newest first, 200/page max, cursor-only. A deleted liker is a null entry plus an error in the same answer.

### Discovery / search
- `GET /search?q=` (all), `GET /search/<category>?q=&limit=&offset=` where category ∈ `tracks|users|playlists|albums|artists`.
- `GET /search/queries?q=` (suggestions), `GET /search/suggest/tags`.
- `GET /charts?kind=trending&genre=soundcloud%3Agenres%3Aall-music&limit=` (+ `/charts/selections`).
- `GET /featured_tracks/top/All%20genres?limit=` — front page picks.
- `GET /mixed-selections`, `GET /system-playlists/<urn>` (editorial sets), `GET /announcements`, `GET /stream?limit=` (feed: `track-repost`/`track-like`/`playlist-like`/`user-follow` items), `GET /stream/notifications`.
- `GET /resolve?url=<permalink>` — any URL → object.
- `GET /users/<id>/relatedartists`.

## scbot connection (ours: SwiftCloud ↔ scbot, not SoundCloud's)
scbot is the project's Discord bot; its `/sc` shows a person's latest play. The bot asks, the app
answers (`now_playing.rs`, `desktop/src/scbot.rs`; Settings › Playback, `pref.scbot.share`).
- WebSocket `wss://<host of the auth broker>/swiftcloud/rpc`, subprotocol `swiftcloud-rpc.1`,
  `Authorization: OAuth <official access token>` on the opening request (never the api-v2 session
  token, never in the URL, redirects not followed). The host is the broker's, so
  `SWIFTCLOUD_AUTH_BROKER` moves it too; https, or loopback.
- Refused before it opens: 403 not linked to scbot (asked again every 2 min while playing; every
  15 s for 10 min after Add to Discord, playing or not) · 401 bad token (renewed and tried once
  more; not offered again) · 404 not there (10 min) · 429/503 (backoff 30 s doubling to 10 min).
- Bot: `{"v":1,"id":n,"method":"now-playing"}`. App: `{"v":1,"id":n,"result":{"trackId":int,
  "positionMs":int,"durationMs":int,"state":"playing"|"paused"|"stopped"}}` (stopped: `trackId` 0).
  No title or artist: the bot looks the track up itself, and shows no private one. It waits 1.5 s.
  What it can't look up (a local file, a track SoundCloud took down) is said as `"metadata":
  {"title","artist","artworkUrl":string|null,"positionMs","durationMs","state"}` beside an outer
  `stopped`, which is all an older bot reads.
  Nothing else is ever sent but the bot's ping every 60 s and its pong.
- Opening Settings looks the link up once (at most every 10 s), playing or not, and Settings ›
  Playback says how it stands.
- Opened by playing, kept 10 min through a pause and 1 min through a stop. The bot closes with 4003
  when the link ends, 4008 for the oldest of more than four, 1012 when it restarts or after 12 h
  (the app comes back within 30 s, spread out).
- Never for private tracks, or runs that aren't the person's own window on their own
  library (copies, the fixture, `--parity`, null audio, `--api-base`).
- 1.1 instead posted every 30 s to `/swiftcloud/now-playing`. The bot still takes those; an account
  that isn't linked gets 429 with `Retry-After: 300`.

## Last.fm and MusicBrainz (not SoundCloud's)
- Last.fm (`lastfm.rs`): `https://ws.audioscrobbler.com/2.0/`, desktop auth (`auth.getToken`,
  the person approves `last.fm/api/auth/?api_key=…&token=…` in the browser, `auth.getSession`
  polled every 3 s for 10 min). `track.updateNowPlaying` and `track.scrobble` (POST, batches of 50,
  `mbid` only when MusicBrainz was sure). Signed: md5 of the sorted `name value` pairs (not
  `format`) plus the secret. A play counts at half its length or 4 min (over 30 s only). Errors
  8/11/16/29 are sent again later; 4/9/10/26 sign out. The session key lives in the kv table
  (`lastfm.session`), the queue under `lastfm.queue` (at most 2000).
- MusicBrainz (`musicbrainz.rs`): `GET https://musicbrainz.org/ws/2/recording/?query=recording:"…"
  AND artist:"…"&fmt=json&limit=10`, User-Agent `SwiftCloud/<ver> ( https://github.com/legend/swiftcloud )`,
  at most one request per 1.1 s, one retry on 503. A match needs score ≥ 90 and the same title and
  credited artist; answers are cached in kv `lastfm.musicbrainz` (misses asked again after 30 days).

## Share links (listen.sc)
`https://listen.sc/<soundcloud path>` stands for `https://soundcloud.com/<soundcloud path>`
(Copy Link, with Settings › Playback › Links on). The small Node server in `listen/` (`listen/deploy/`)
answers with a page that hands the browser `swiftcloud://open?url=<https soundcloud.com address>`
(the app opens only https addresses on SoundCloud's hosts, as if pasted into Search) and goes on
to soundcloud.com for anyone without the app, plus preview tags for chat apps from SoundCloud's
public oEmbed (`GET https://soundcloud.com/oembed?format=json&url=…`: title "… by <uploader>",
`author_name`, `thumbnail_url`), and its own `/oembed?url=<listen.sc page>` for Discord's
uploader line. Nothing is stored; answers are kept in memory for 6 h. `/` is the homepage
(`listen/home/`, files under `/_/`); `/_/download/{mac,windows,windows-arm,linux,deb}` goes to the
latest GitHub release's file (`GET https://api.github.com/repos/legend/swiftcloud/releases/latest`,
kept 10 min). 1.5.0 handed out
`https://legend.github.io/swiftcloud/open/#<path>` (`site/open/`), which pasted into Search
still opens.

## Player queue semantics (from web app)
The web client keeps its own queue; "next up" is client-side. Queue source sets are just
collections (likes list, playlist tracks, search results, related). Our app owns the queue natively.

## Rate limits & throttling notes
- No explicit 429 observed; ids paging is ~0.2 s/200. **Strategy: hydrate ≤50 ids per `/tracks?ids=` call,
  run pages concurrently (max 3), persist everything — never refetch what's cached.**
- `client_id` rotation: if you start getting 401 with `client_id` errors, scrape a fresh one from
  `https://soundcloud.com/` HTML (`__sc_env` / bundle js).
