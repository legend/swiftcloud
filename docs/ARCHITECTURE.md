# SwiftCloud — Architecture

A native SoundCloud client: a Rust engine (`engine/`) and a Slint UI (`desktop/`). How to build,
test and stay safe is in [`AGENTS.md`](../AGENTS.md); API shapes in [`ENDPOINTS.md`](ENDPOINTS.md).

## Principles
1. **Requests-based**: everything comes from SoundCloud's HTTP APIs; no web view.
2. **Cache-first**: the library is synced into SQLite and every page renders from it, refreshing
   in the background. The database uses the classic SwiftUI app's schema, so both apps share it.
3. **Logic in the engine**: `desktop/` presents; the engine knows nothing about the UI.

## Engine (`engine/crates/swiftcloud-core`)
- **Network**: `api.rs` (api-v2 with the soundcloud.com session; client_id, retries, rate limits,
  DataDome detection), `auth.rs` (official api.soundcloud.com via the OAuth broker; refresh
  tokens rotate; `without_refresh` for copies), `session.rs` (accounts), `browser.rs` (session
  import from Firefox / Chromium browsers, macOS Keychain and Windows DPAPI keys).
- **Cache** (`cache/`): `AppDatabase` (in place, or a scratch copy), the tables, the classic app's
  row formats (`swift.rs`), folder locations and the one-time NativeCloud → SwiftCloud move
  (`library.rs`).
- **Library**: `sync.rs` (likes, playlists, unavailable), `library_edit.rs` + `playlist_parts.rs`
  (writes; playlists past 500 tracks continue in hidden `(k of n - SC)` parts), `catalog.rs`
  (search, charts, feed, home, profiles, comments), `unavailable.rs`, `textquery.rs`, `shuffle.rs`,
  `playback_queue.rs`.
- **Audio**: `stream.rs` (resolution, signed links; a downloaded or local track never asks
  SoundCloud), `hls.rs`/`mp4.rs`/`mp3.rs`/`remux.rs` (segments), `source.rs`/`decoded.rs`
  (symphonia; `aac_ext.rs` for HE-AAC and surround AAC; `downmix.rs`), `eq.rs` (bit-identical to the
  classic app's EQ), `limiter.rs`, `player.rs` (engine thread, cpal output, gapless preload).
- **Offline**: `offline*.rs` (download manager in the classic app's file layout
  `Files/<id>/audio.*`), `download_folders.rs` (browsable `Liked Tracks/` and `Playlists/` links:
  symlinks, hard links on Windows), `local_tracks.rs`/`local.rs`, `stream_cache.rs`,
  `waveform.rs` (SoundCloud's, else computed from the audio).
- **Scrobbling**: `scrobble_meta.rs` (artist and title out of a SoundCloud upload: reuploader
  channels, `[LEAK]`, `(prod. …)`, `(slowed + reverb)`), `musicbrainz.rs` (ws/2 recording
  lookups, cached), `lastfm.rs` (track.scrobble / updateNowPlaying, the play tracker, a queue).
- **Updates**: `update/` (the signed manifest, downloads pinned by SHA-256, and per platform how
  a new version replaces the install: `install.rs`). See [`UPDATES.md`](UPDATES.md).

## Desktop (`desktop/`)
- `main.rs`: flags, the data source (`source.rs`: default library, scratch copy, fixture),
  window and platform setup, the Apple look (SF Pro + SF Symbols), the folder move.
- `services.rs`: the engine services behind the window (sync, catalog, downloads, sign-in);
  `controller.rs` + `playback.rs`: the transport (queue, skips, autoplay, stations);
  `engine.rs`: engine or simulation, and the engine's start.
- `pages/`: one model per page family; `nav.rs` routing; `virtual_rows.rs` for long lists.
- Platform: `macos.rs` (window, toolbar), `materials.rs` (NSVisualEffectViews behind the scene),
  `macos_media.rs`/`smtc.rs`/`mpris.rs` (media keys and Now Playing), `accent.rs` (system accent),
  `airplay.rs`, `dockmenu.rs`, `url_scheme.rs`.
- `lastfm.rs` (Settings › Playback › Last.fm, the player's states to the engine's scrobbler),
  `applinks.rs` (`swiftcloud://open?url=…` links, and Copy Link's listen.sc links: that
  server, in its own repository, also gives chat apps the track's title and artwork).
- `updater.rs`: when a release build looks for updates, the ready/available capsule, and the
  swap when the app quits.
- `ui/`: Slint. `design/generated/theme.slint` (from `design/tokens.json`) holds the design
  values; `look.slint` the window-state colours. The look is the Mac app's: SF Pro
  (embedded, `desktop/assets/fonts`) and the SF Symbol renders (`build/sf-symbols`); a
  missing render falls to its Lucide stand-in.

## Data on disk (macOS)
- `~/Library/Application Support/SwiftCloud/db.sqlite` and `…/Offline/Files/<id>/` (downloads),
  `~/Library/Caches/SwiftCloud/` (artwork, waveforms, stream cache). The pre-rename `NativeCloud`
  folders are symlinks to these, for the classic app.
- Windows: `%APPDATA%\SwiftCloud`, `%LOCALAPPDATA%\SwiftCloud`. Linux: `$XDG_DATA_HOME/SwiftCloud`,
  `$XDG_CACHE_HOME/SwiftCloud`.
- Log: `Logs/swiftcloud.log` in the caches folder (its path is the first startup line).
