# Mac-only test checklist

Everything the Linux cloud sessions built but couldn't verify. They have no audio
device, SoundCloud is blocked by their network policy, and the token (`recon/`) and
the app database only exist on the Mac. Tick items off here as they're checked, and
add a line whenever new work leaves something unverified.

Run from the repo root on the Mac unless noted. `recon/oauth_token.txt` (or
`SWIFTCLOUD_TOKEN`) is picked up by both `swiftcloud-cli` and `swiftcloud --token-file`.
Never paste the token into a terminal command or a log.

## Rust engine (`engine/`)

- [ ] **Real playback through the device.** `cd engine && cargo run --release -p swiftcloud-cli -- play <track-id>`:
      sound comes out, the system output's sample rate and format are left alone, CPU stays around 1%.
- [ ] **Expired stream link refresh.** Let a track sit paused past its signed link's
      lifetime (track length + ~2 min), then resume or seek. Playback continues (re-sign),
      no error. Never verified: SoundCloud kept accepting old links during the first test.
- [ ] **Bass Boost clipping vs. the limiter.** Bass Boost, 0 dB preamp, a loud track.
      Offline the limiter holds +6 dBFS input at -1.00 dBFS and passes quieter audio
      bit-identical. By ear: no pumping or distortion on real music, quiet tracks
      unchanged. `cargo run --release -p swiftcloud-cli -- fixture-limiter` re-runs the offline check.
- [ ] **Gapless next track (live).** Offline fixtures are bit-exact across the switch
      (AAC↔AAC at different rates, MP3→AAC, expired link before the switch). Live: two
      consecutive tracks, ideally 44.1 vs 48 kHz, should have no gap, click or level jump. Also try a
      switch after a long pause. MP3 streams whose first frame is a Xing/Info frame with a
      LAME tag are trimmed (encoder delay + 529 decoder delay, padding; offline: aligned to
      the source within 0.003 frames). Untagged MP3s still keep ~1,100 frames (~25 ms) of
      the encoder's near-silence: check whether SoundCloud's MP3 HLS/progressive streams
      carry the tag (`cargo run -p swiftcloud-cli -- play <id> --null --prefer mp3` prints
      `priming 1105 frames` when they do, 0 when they don't).
- [ ] **Preload margin on a real device.** The engine assumes device buffers under
      8,192 frames for a preload that lands at the last moment. Check a Bluetooth/AirPlay
      output too.
- [ ] **Device changes.** Unplug headphones / switch the output device mid-track: no crash
      or hang, and playback follows the device or reports an error.
- [ ] **Search folding vs. Foundation.** `engine/tools/fold-reference/run.sh`, then
      `cd engine && cargo test -p swiftcloud-core unicode::tests::swift_reference`. It compares
      `unicode::fold` with `String.folding` for every scalar plus base + mark pairs. Expect
      a few differences from Unicode versions (the tables are Unicode 16). Anything in
      Latin, Greek or Cyrillic is a real bug.
- [ ] **Suites side by side.** `CoreKitCLI textquery|shuffle|parts-unit` and
      `swiftcloud-cli textquery|shuffle|parts-unit` print the same checks. One intended difference:
      Swift's "no same-artist neighbours" fails about 1 run in 22 (the shuffle leaves a pair
      in the last three slots). swiftcloud-cli only fails on a pair before the tail.

## Network and sync (`engine/`, read-only, token from `recon/`)

Every command uses a fresh in-memory store and never writes to the account.

- [ ] **Likes sync.** `cargo run -p swiftcloud-cli -- sync-likes`: like count matches the app,
      the unavailable list matches the app's Unavailable page, and the second load reports
      `HeadUnchanged`.
- [ ] **Charts.** `swiftcloud-cli charts --all`: every trending and Buzzing genre returns ≥ 20
      tracks with artists.
- [ ] **Search.** `swiftcloud-cli search deep house`, then `--category users|playlists|all`:
      results, page 2 and suggestions.
- [ ] **Feed, home, library.** `swiftcloud-cli feed`, `swiftcloud-cli home`, `swiftcloud-cli library` (followings, server history).
- [ ] **Pages.** `swiftcloud-cli track-page <id>`, `swiftcloud-cli user <id>`: every profile tab loads.
- [ ] **Long playlists.** `swiftcloud-cli playlists` shows "+ N hidden parts"; `swiftcloud-cli playlist <500+ id>`
      gives the merged count.
- [ ] **Auth and client_id.** `swiftcloud-cli auth-check` (broker reachable), `swiftcloud-cli client-id` (scrape works).
- [ ] **Writes (only with your OK).** Like, repost, follow, playlist edits, comments and the
      browser sign-in are mock-tested only. Running them rotates the official token, so the
      Mac app needs a relaunch afterwards.

## Database (`engine/`)

- [x] **Real database summary.** `cargo run -p swiftcloud-cli -- db-summary` (works on a scratch
      copy, prints counts only). Like and unavailable counts match the sidebar; the
      "undecodable" column is 0 for tracks, users and playlists (anything else means Swift
      encodes a row differently from how its source was read).
      ✓ 2026-10-22 on a `.backup` copy: undecodable 0/0/0; 3,751 likes, 172 unavailable, 9 own + 31 liked playlists, 3,290 downloads ready, all as in the app.
- [x] **Swift reads Rust's writes.** Write to a copy through the Rust cache, then open it with
      `SWIFTCLOUD_DB=<copy> CoreKitCLI …` or the app: Liked Tracks and playlists match.
      ✓ 2026-10-23: a saving Rust run in place on a copy (likes synced 3,751 → 3,944, session, history, EQ) then `CoreKitCLI db-read <copy>`: every track/user/playlist row decodes, like order, history, `equalizer.state` and `player.session` read in Swift.

- [x] **Engine sync into a real database copy.** The sync, playlist edits and downloads now
      write through `CacheStore` (the `SyncStore` / `OfflineStore` seams; mock-tested on an
      in-memory SQLite and a Swift-built database). On the Mac: run a read-only check such as
      `swiftcloud-cli db-summary` on a copy after the desktop's sync (above): undecodable stays 0.
      ✓ 2026-10-23: same run; `swiftcloud-cli db-summary` undecodable 0/0/0, likes synced 0.0 h ago. Login rows unchanged (refresh endpoints pointed at a dead address).

## Slint desktop (`desktop/`)

- [x] **Mac build still works.** `cd desktop && cargo build --release`. The Linux-only
      window settings (`#[cfg(target_os = "linux")]` in `main.rs`) and the packaging
      changes must not affect macOS. Zero warnings.
      ✓ 2026-10-22, Apple silicon: builds; 4 dead-code warnings for Windows/Linux-only items (`MediaCommand` variants, `nowinfo::{APP_ID,ticks,art_uri}`) fixed with cfg_attr, now zero.
- [x] **Parity captures.** `desktop/tools/compare.sh likes-1200x800` and
      `likes-dark-900x700 --ship`: expect the same scores as before (94/94 parity at
      1200x800, 84/84 at 900x700). One known difference: the playing row is now
      highlighted (orange title + equalizer icon), like the SwiftUI list. Re-capture the
      reference with a track playing, or start the slice with nothing playing.
      ✓ 2026-10-22: parity 1200x800 94/94, identical region scores. Dark 900x700 ship 66/84 probes; with `--no-native-materials` the region means equal the old ones exactly (0.71/2.00/3.69/3.14/3.01/2.81); with materials they rise (sidebar 7.8) because the reference PNGs predate the materials. Re-capture the references or compare with materials off.
- [ ] **Window chrome.** Transparent title bar, toolbar, key/non-key look and dark mode
      still apply (`macos.rs` was only reformatted, but check it).
- [ ] **Native materials: it builds and draws.** Outside parity mode the window is now
      transparent and its sidebar, toolbar, page and player bar are NSVisualEffectViews
      behind the Slint scene (`src/materials.rs`), drawn through two vendored patches
      (Skia software surface + softbuffer's CoreGraphics backend keep the alpha). Only
      type-checked from Linux (`cargo clippy --target aarch64-apple-darwin` of the two
      macOS modules against the real `app.slint`; the full crate needs the macOS SDK).
      `cd desktop && cargo build --release && target/release/swiftcloud --dark`: no black
      or garbage background, text and icon edges clean (premultiplied alpha; dark fringes
      would mean the alpha type is wrong), rounded window corners and the window shadow
      intact, resize / full screen / sidebar-region edges stay aligned, Up Next, sheets and
      the toast still opaque, rows end at the player bar, the playlist hero's artwork
      fades out smoothly (no steps), the AirPlay glyph's gap looks as before. Watch the
      console for an AppKit "adding an unknown subview" warning (the views go into the
      window's frame view, below winit's content view) and note it if it shows.
- [ ] **Native materials vs. the SwiftUI app (wallpaper tint).** The point of the change:
      the Rust app must follow the wallpaper like the Swift app instead of staying bluish.
      System Settings → Appearance: Dark, "Allow wallpaper tinting in windows" on.
      Run the installed app and `target/release/swiftcloud --dark` side by side (same
      size, same page: Liked Tracks), then for **two different wallpapers** (e.g. a blue
      one and a neutral or warm one; move both windows over the same part of it):
      measure with Digital Color Meter (Display in sRGB) the sidebar, the toolbar right of
      the sidebar, the page background and the player bar, each with the window **active**
      and **inactive** (click the other app). Reference from the user's Mac (neutral
      wallpaper, before this change): Swift page 35,37,39 and toolbar ~44,47,49; Rust page
      40,44,48 and toolbar ~47,52,58. Expect Rust to match Swift within ~2 levels on both
      wallpapers. Then add `--no-native-materials`: the old fixed colours come back (the
      bluish ones), which is the comparison for "before". Also check light mode (`--light`;
      the SwiftUI app uses the same materials there) and the overlay fills on the
      materials (sidebar selection, search field, sidebar toggle, sort pop-up, slider
      track) against the Swift ones.
      Partial, 2026-10-22, dark, both windows inactive, mode colour per region from window captures: page and
      player bar Rust 38,42,45 vs Swift 37,41,44 (fixed colours: 39,44,48). Sidebar Rust 47,51,54 vs Swift
      37,43,47, but the Swift window was on a track page whose artwork tints its glass sidebar, so redo the
      sidebar/toolbar on the same page. No "unknown subview" warning in the console.
- [ ] **Which material per region.** Defaults: page `.windowBackground` and sidebar
      `.sidebar` (behind the window), toolbar `.titlebar` and player bar `.headerView`
      (within the window). The toolbar and player bar ones are best guesses (SwiftUI's
      `.bar` has no documented AppKit material). If a region is off, try others without
      rebuilding: `SWIFTCLOUD_MATERIALS=toolbar=headerView,bar=titlebar:within target/release/swiftcloud --dark`
      (regions page, sidebar, toolbar, bar; materials as in NSVisualEffectView.Material,
      camelCase; `:within` / `:behind` for the blending mode). Note the winners here and
      make them the defaults in `materials.rs`.
- [ ] **Parity mode unaffected.** `--parity` keeps the fixed measured colours and an opaque
      window: `desktop/tools/compare.sh likes-dark-1200x800` scores as before.
- [ ] **Live engine in the window.** `cargo run --release -- --engine --token-file ../recon/oauth_token.txt --fixture build/fixtures/<export>.json`
      (fixture from `tools/export-fixture.py`, so the ids are real). Double-click a row:
      Loading → Playing, the time advances, waveform seek lands, volume/mute, next/previous,
      shuffle/repeat. At the end of a track the next row highlights with no gap and no
      Loading flash (the window queues it with `Player::set_next`). Change shuffle or
      repeat in the last 30 s: the right track still follows.
- [ ] **Engine error toast.** Turn Wi-Fi off and press play: a "Couldn't play…" toast,
      no crash; turn it back on, play again → retries.
- [ ] **Keyboard shortcuts with Cmd.** Space, Cmd+←/→ (previous/next), Cmd+↑/↓ (volume),
      S, R, L. After typing in the sidebar search, Escape or a click outside the field
      gives the shortcuts back (verified under Xvfb on Linux; the winit event hook in
      `src/focus.rs` is cross-platform, but check it with a real Mac keyboard and IME).
- [ ] **Every other page vs. the SwiftUI app.** `cargo run --release -- --parity --open <page>`
      next to the app's `-NCOpen <page>`: home, feed, charts, search[:q], profile, playlists,
      albums, following, history, unavailable, downloads, local, equalizer, playlist:<i>,
      track:<id>, user:<id>, queue, signin, account, settings. No reference captures exist
      yet beyond Liked Tracks. Known Slint gaps: no blur/glass material on controls and
      floating panels (only the window surfaces are materials, outside parity), chip rows don't
      wrap. (Right-click menus, drag-reorder and full-screen Now Playing: see the next section.)
- [ ] **Toolbar back/forward.** Spacing next to the real traffic lights; the back icon has
      no SF Symbol mapping, so parity mode logs one "SF render missing" line.
- [ ] **The real database in the window.** `cd desktop && cargo run --release -- --db ~/Library/Application\ Support/NativeCloud/db.sqlite`
      (a read-only scratch copy; the app may keep running). Liked Tracks count and order,
      sidebar playlists (500+ ones merged, no "(k of n - UBC)" rows), Unavailable groups
      and dates, Downloads (finished + queue), History, Local Files and the account match
      the Mac app; artwork comes from the app's image cache. Linux-checked only on
      `swiftcloud-cli db-fake` databases.
- [ ] **Engine services on the real account (read-only).** Same, plus
      `--token-file ../recon/oauth_token.txt`: the launch sync ends at the app's like count
      ("Synced now"), Search and Charts fill (every trending genre), a row plays. It runs
      on a scratch copy, so nothing reaches the app's database; the official token is not
      used (no writes). Mock-tested only (`swiftcloud-cli mock-api` + `--api-base`).
- [ ] **Downloads from the window.** With the above, Liked Tracks' download button, then
      the Downloads page: progress and ETA move, pause / resume / cancel / retry and the
      bulk buttons work, finished files land in the scratch downloads folder in the Mac
      layout (`Files/<id>/audio.m4a`, `Liked Tracks/0001 …`) and play from disk with Wi-Fi
      off. Don't pass `--downloads` with the app's real folder against a scratch copy.
- [ ] **Account writes from the window (needs your OK: they hit the real account).**
      Use a scratch copy of the database and a *throwaway private playlist*; revert everything.
      Writes rotate the official token, so the Mac app needs a relaunch afterwards.
      1. Sidebar sheet / "Continue with SoundCloud": the browser opens the broker page; after
         approving, the window says "Connected to SoundCloud as <you>" (Linux registers
         `swiftcloud://` through the .desktop file; on the Mac see **URL scheme** below, or
         paste the `swiftcloud://…` link into the sheet's field).
      2. Like then unlike a track (row heart, player-bar heart, track page): the heart flips at
         once; Liked Tracks count follows; with Wi-Fi off the heart goes back and a toast says why;
         without the official connection the toast offers "Connect".
      3. Select 2-3 liked tracks, "Add N to Playlist" > New Playlist… (Private on): toast
         "Created “…”", the playlist appears in the sidebar and Playlists with the tracks.
      4. On it: Rename…, Make Public/Private, Add to Playlist… from a row menu, Remove from “…”,
         then Delete Playlist… ("This deletes it from your SoundCloud account.").
      5. A 500+ track playlist: add one track and check the Mac app / soundcloud.com still show
         the `(k of n - UBC)` parts consistently (edits go through `PlaylistLibrary`).
      5b. **Like a playlist or album** (a page that isn't yours: from Home, search or the feed;
         the header's Like button): the button flips to "Liked" at once and a toast says
         "Added “…” to your library"; Playlists / Albums > Liked chip lists it, and so does the
         Mac app after a relaunch (the desktop writes `playlists.liked.<id>` and caches the
         playlist). Unlike: "Removed from your library", the page stays open. With Wi-Fi off
         the button goes back with the error toast; without the official connection the toast
         offers "Connect". Use a throwaway playlist and revert it. (The cards' "Add to
         Library" menu entry calls the same `Navigator::toggle_playlist_like`.)
      5c. **Follow and repost** (a throwaway follow and a repost you revert; official API, so
         the Mac app needs a relaunch). Profile: the "Follow" button flips to "Following" at
         once and a toast says "Following <name>"; click again: "Unfollowed <name>". A user
         card's right-click menu offers Follow / Unfollow. Reposts: the track page's Repost
         button (toast “Reposted “…””, then "Removed repost"), a row's ⋯ / right-click menu
         ("Repost" / "Remove Repost" after Like), a feed card's repost icon (accent when
         reposted), Now Playing's repost button, a playlist card's menu and the playlist page's
         ⋯ menu. With Wi-Fi off the button goes back with the error toast; without the official
         connection the toast offers "Connect"; signed out it says "Sign in to follow artists." /
         "Sign in to repost.". Relaunch: the buttons are right at once (the desktop keeps the
         ids it last saw in the database's kv as `follows.ids.<id>`, `reposts.tracks.<id>`,
         `reposts.playlists.<id>`; the Mac app ignores those keys) and then refresh from
         `users/<id>/followings/ids` and `me/{track,playlist}_reposts/ids`. Compare with the
         Mac app after its relaunch: the same follows and reposts.
      6. Paste-token sign-in and Sign Out (token goes to the database's kv as `session.token`,
         the Swift layout; the Mac app opens the same database signed in).
      7. **Browser import and the account switcher** (scratch copy; sign out first, or use
         "Add Account…"). The sheet lists only the browsers installed (Chrome, Brave, Edge, Arc,
         Vivaldi, Firefox), "Continue with …" reads that browser's soundcloud.com cookies
         (copy of its cookie DB; nothing is written to the profile) and signs in with the
         `oauth_token`: toast "Signed in as …", the sheet closes, the library syncs.
         Chromium browsers: macOS asks once to let SwiftCloud use "<Browser> Safe Storage"
         (via `/usr/bin/security`; Deny gives "Keychain access was denied…"). macOS 27 refuses
         to list the browser's folder (`~/Library/Application Support/<Browser>`, EPERM) under
         `kTCCServiceSystemPolicyAppDataDetailed` ("data from other apps"), and tccd never
         prompts a third-party app for it (verified 2026-10-23 with probe bundles: ad hoc,
         Apple Development, with and without the usage key, SDK 27 and 14). It records a
         denial instead: macOS posts "Data Access Blocked … You can manage this at any time in
         Files & Folders settings" (first time only; needs `NSAppDataAccessNotify`, in the
         Info.plist), and the sheet says "macOS blocked SwiftCloud from reading <Browser>'s
         data (error 1)…" with "Open Files & Folders Settings…". There, under SwiftCloud,
         turn on the browser and retry. Full Disk Access also works (sandboxd checks it first)
         but the app is never listed there by itself (add it with +). When launched from a
         terminal or `cargo run`, the terminal app is the one macOS checks. The grant is kept
         across rebuilds only when bundle.sh signs with an Apple Development certificate (an
         ad-hoc grant is tied to the build's hash). Not verified: that the switch appears and
         works for the real app (no click was made). Verified offline only against fake
         profiles (`swiftcloud-cli browser-fake <dir>` + `SWIFTCLOUD_BROWSER_HOME=<dir>`; Linux `v10` scheme
         and Firefox) and the AES against FIPS-197/OpenSSL, so on the Mac check each of Chrome,
         Brave and Firefox with the Mac app's own result (same account). The macOS Keychain
         path and Linux `v11` (libsecret) keys are unverified. After an import, open the same
         database in the Mac app: signed in, and the switcher lists the account.
         Switcher (Account sheet): the accounts the Mac app remembered (`session.accounts`) are
         listed, most recent first; click one: "Switched to …", Liked Tracks/Playlists reload,
         Home and Feed forget the other account's rows; a refused token keeps the current
         account. Hover shows a minus: "Account removed" (the signed-in one signs out and
         opens the sign-in sheet). With one account the list shows it and "Add another account
         to switch between them." Check the Mac app switcher shows the same list afterwards.
- [ ] **Home, Feed and comments on the real account (read-only).** Scratch copy plus
      `--token-file ../recon/oauth_token.txt`, nothing is written. Mock-tested only
      (`swiftcloud-cli mock-api` + `--api-base`); the real shapes of `mixed-selections` and `stream`
      are what Swift decodes, so a mismatch would show as an empty shelf or feed.
      1. **Home** (`--open home`): after "Loading your mixes…" the shelves match the Mac app's
         Home (Made for you / More of what you like / artists…, no "Recently Played" shelf,
         "Trending on SoundCloud", "Your Playlists"); Jump Back In is the history. Leave and
         come back within 15 minutes: no new load (the log shows no `mixed-selections`).
         With Wi-Fi off from a fresh launch: "Couldn't load this" and Try Again works.
      2. **Feed** (`--open feed`): first page shows uploads, reposts, playlists/albums and
         likes with the same verbs as the Mac app ("posted a track", "reposted a track",
         "released an album", "liked a track"…) and the same "N hr. ago". Scroll to the end:
         the next page loads by itself (spinner under the last card), until the feed ends.
         With Wi-Fi off after the first page, scrolling shows "SoundCloud didn't respond." with
         Retry. The cards' waveforms are SoundCloud's own (the placeholder shows for a moment,
         and stays for a track whose waveform can't be fetched); the same on a track page and
         in the player bar. They are cached as `~/Library/Caches/NativeCloud/waveforms/<sha256>.json`
         (Swift's format: that folder is shared with the Mac app when the database is its own
         file; a scratch copy uses a temp folder). Compare a card's bars with the Mac app's.
      3. **Comments** (open a track with comments, e.g. from the feed): the count in the title,
         threads (replies indented under the comment at the same time), "at m:ss" links, like
         counts next to the hearts (GraphQL; if SoundCloud rejects it the counts are just
         missing), "Load More Comments" at the end. Click "at m:ss" on the playing track: it
         seeks; on another track it starts it and seeks after half a second. While the track
         plays the field says "Comment at m:ss…" and a new comment is pinned to that second.
      4. **Posting (needs your OK: it writes to the real account).** On a track of your own
         or a throwaway one: post a comment (toast "Comment posted", the comment appears first),
         Reply to it (bar "Replying to …", toast "Reply posted", it starts with "@handle" and
         shares the parent's time), then Delete both (hover the comment: Delete; toast "Comment
         deleted"). Without the official connection the post toasts with a "Connect" button.
         Delete goes through api-v2, which bot protection may refuse: a refusal shows the
         error toast, the comment stays. Posting rotates the official token (relaunch the Mac app).
         A failed post keeps what you typed (and the reply bar): turn Wi-Fi off, post, and the
         text is still in the field with the error toast; turn it on, send again. The field
         clears (and the reply bar goes) only after "Comment posted" / "Reply posted".
      4a. **Track page by id and Related Tracks.** Open a track the database doesn't hold (a
         link pasted into the search field, a chart row, a feed card, `--open track:<id>`): a
         loading state, then the page (the cache and the Mac app's database learn the track).
         A dead id says "Not found on SoundCloud." with Try Again. A track you already have
         shows at once and refreshes its counts in the background. "Related Tracks" are
         `tracks/<id>/related` (20, 12 listed, a spinner meanwhile); a row plays the whole list
         from there ("Related to <title>" in Up Next). Compare the list with the Mac app's page.
      4c. **Profiles from the network** (`--open user:<id>`, a card, a feed actor, "Go to Artist").
         A user the library doesn't hold loads (loading state, then the page; a dead id says
         "Not found on SoundCloud." with Try Again). Popular (top tracks) and "Fans Also Like"
         (12 artists) load with the user; a listener without popular tracks opens Tracks, else
         Playlists, else Likes (by the track and playlist counts), like the Mac app. Tracks,
         Albums, Playlists, Reposts and Likes page by `next_href`: scroll to the end, the next
         page loads by itself (spinner, or the error with Retry); an empty tab says "No …
         yet", a failed one says why. A profile with a banner uses the banner header (the
         banner at 2480 x 520 proportions, the round avatar and the black name box on it,
         stats and actions in the bar below, stacked when the window is narrow); compare with
         the Mac app at the same width. Click "followers" / "following" in the header:
         Followers / Following pages (130 pt cards, paged, the username as subtitle). Your
         Profile loads from the network too. Sidebar Following: the account's followings paged
         from the server ("N artists" counts follows); unfollow someone from their profile and
         come back: the card is gone at once.
      4b. **Playlists opened from a card** (Home shelves, search results, the feed, anything that
         only carries the first ~5 tracks): the page shows what it has, then "Loading N more
         tracks…" under the rows until the full playlist lands (api-v2 gives ids for the rest;
         they are hydrated 50 at a time, cached). A 500+ track playlist of someone else's comes
         back merged with its hidden `(k of n - UBC)` parts, like the Mac app's page. With
         Wi-Fi off: "Couldn't load N tracks. Retry". The "N tracks are unavailable (removed or
         private)" note only shows once the playlist is whole. A card's hover play button loads
         the full playlist first, then plays it from the top (PlaylistCard.playAll).
      5. **Refresh** (toolbar, trailing edge, `arrow.clockwise`; Home and Feed only, like the
         SwiftUI toolbar items): reloads at once even inside the 15-minute reuse window (the
         rows stay until the new ones land; greyed while the first page loads). The Mac app
         has no shortcut for it (Cmd-R is Repeat there), so there is none here either.
- [ ] **URL scheme on the Mac (`swiftcloud://oauth/callback`).** `cd desktop && cargo build --release
      && packaging/macos/bundle.sh` makes `build/SwiftCloud.app` (Info.plist declares the
      scheme; the SwiftUI app declares it too, so quit it and `open` the Rust bundle once to make
      it the handler, `lsregister -f` if macOS keeps the other). Run it through that bundle,
      scratch copy + token, "Continue with SoundCloud": approve in the browser, and the window
      (not a second one) says "Connected to SoundCloud as …" with no pasting. Also with the app
      **not running**: click the broker page's link, the app launches and connects (the Apple
      event arrives at launch; if the sign-in `state` is unknown then, it says so and nothing is
      changed). A link with a wrong `state` shows the error toast. Checked on Linux only that
      `src/url_scheme.rs` (the `NSAppleEventManager` handler, `#[cfg(target_os = "macos")]`)
      type-checks and passes clippy for `aarch64-apple-darwin` as a standalone crate (objc2 +
      objc2-foundation); the full crate can't cross-check without the macOS SDK (ring's C code),
      the bundle script and the plist were only linted for syntax. `cargo build --release` on the
      Mac must be warning-free.
- [ ] **Swift reads the desktop's sync.** `SWIFTCLOUD_DB=<copy> SWIFTCLOUD_DB_INPLACE=1`
      on a copy, run the window with a token (writes into the copy), then open the copy
      with `CoreKitCLI` / the app: likes, unavailable and playlists are what the window
      wrote.
- [ ] **Media keys / Now Playing.** Not implemented in the Slint app on macOS yet (the
      seam is `media::open`, next to the Linux MPRIS hook). Check that it doesn't take
      the media keys from the installed SwiftCloud (`scripts/tools/nowplaying.sh`).

## Right-click menus, drag to reorder, full-screen Now Playing (`desktop/`)

Built and screenshot-checked under Xvfb with xdotool (mouse events, Escape, ⌘⇧F as
ctrl+shift+f); never run on a Mac, and the pointer devices differ there.

- [ ] **Right-click vs. ctrl-click.** On a track row (Liked Tracks and a playlist), a
      playlist card (Playlists page, a shelf on Home), a sidebar playlist, an Up Next row
      and the Now Playing "⋯": a two-finger tap / right button and ctrl+click each open
      the menu at the pointer (winit reports ctrl+click as the right button on macOS; if
      it arrives as a left click, nothing opens: the cure is to treat a left press with
      `e.modifiers.meta` (Control on the Mac in Slint) as a right press in the
      `pointer-event` handlers of `track-row.slint`, `parts.slint`, `sidebar.slint`,
      `overlays.slint`). The menu stays
      inside the window near the right and bottom edges, closes on a click elsewhere and
      on Escape (Escape on an open menu must not also close Now Playing, Up Next or a
      sheet). Entries as the Mac app's `TrackMenu` / `PlaylistMenu`; the row "⋯" menu is
      unchanged. Not in the Slint menus: Start Station, Repost for tracks, Open on
      SoundCloud (the Mac app has them), and Rename / Delete for playlists (the Mac
      `PlaylistMenu` does not have them either: they stay in the playlist page's "⋯").
- [ ] **Trackpad drag to reorder.** Your own playlist, Recently Added sort, no filter: press
      on a row's body (not its checkbox, artwork, heart or ⋯) and drag with a trackpad
      click-drag and with a tap-and-drag ("Dragging: three finger drag" in Accessibility
      too): after 4 pt the row dims, a copy follows the pointer, an accent line shows the
      gap; near the top or bottom edge the page scrolls (faster at the edge); release writes
      the new order once (check the playlist on soundcloud.com / in the Mac app, and
      that a 500+ playlist keeps its `(k of n - UBC)` parts: edits go through
      `PlaylistLibrary.reorder`). With Wi-Fi off, drop: the old order comes back and a toast
      says why. Sorting or filtering the playlist, or a playlist that isn't yours, shows no
      drag. Two-finger scrolling over the list still scrolls (mouse-drag panning of pages is
      off on purpose, wheel and trackpad scroll unaffected).
- [ ] **Drag in Up Next.** Same in the queue panel (and inside Now Playing): the playing
      track stays, only upcoming rows move; "Remove from Queue" / "Play Now" in the
      right-click menu.
- [ ] **Now Playing in macOS full screen.** Play a track with real artwork, press the
      player bar's expand button (or ⌘⇧F): the cover's colours fill the window under the dark
      scrim, the controls sit below the 40 pt top inset (traffic lights in a normal window,
      nothing in full screen); green button → full screen, then at 900x700 (window) and a
      27" screen: the cover and the 720 pt column stay centred, Up Next sits beside the cover
      above 980 pt, below that the top bar's list button floats the panel. Escape and the
      chevron close it. It is always dark (Swift forces dark there): check it with the
      system in Light mode. Play/pause, previous/next, shuffle/repeat, volume, the waveform
      seek, like and the artist link all work; the toolbar and sidebar don't show through.
      Native materials: the opaque overlay must hide the window material completely.
      Artwork is the one the rows use (the Mac app upgrades 100 px URLs to 500 px for it).
      Not ported: the timed comment avatars on the waveform.

## Remembered state between launches (`desktop/`, `engine/.../cache/session.rs`)

The desktop writes the Mac app's own `kv` rows (`player.session`, `equalizer.state`) when it
runs on the database file itself (`SWIFTCLOUD_DB_INPLACE=1`); a scratch copy, the fixture,
`--parity`, `--state` and `--second-instance` never save. Always do these on a **copy** of
the app database, with the Mac app quit (normally, never `pkill`).

- [ ] **Swift queue restores in Rust.** Play a playlist in the Mac app, shuffle on, repeat
      all, switch the EQ to Warm with an edited band and a custom preset, pause mid-track,
      quit it. `cp` the database (and `-wal`), then
      `SWIFTCLOUD_DB=<copy> cargo run --release -- --db <copy>`: the bar shows the same track
      paused at the same time (+- the second of rounding), Up Next lists the same tracks
      in the same order, the queue title is the playlist's, shuffle and repeat buttons show
      their modes, the Equalizer page shows the same preset, edit, custom presets and preamp.
      Play starts at the saved position.
- [ ] **Rust state restores in Swift.** `SWIFTCLOUD_DB_INPLACE=1 SWIFTCLOUD_DB=<copy>` run:
      play from Liked Tracks, shuffle, seek, pick Bass Boost, drag a band, save a preset,
      quit with the window's close button. Open the copy in the Mac app (swap it in for the
      app's database while the app is quit, keep a backup and restore it afterwards): the same track at the same position, shuffled
      queue, EQ preset and custom preset in the Equalizer page. Band UUIDs and field names
      are Swift's `Codable` shape, so a decode failure would show as Base / flat EQ or an
      empty queue.
- [ ] **Local files in the queue.** Queue some Local Files, quit the desktop and reopen:
      they come back (ids resolve from `local_tracks`). On an in-place copy, open it in the
      Mac app afterwards: the queue restores with the local files too (the desktop writes
      Swift's `local` track list into `player.session`, `file://` URLs included). Use a file
      whose path has a space, an accent and a `#` or `&` to check the URL escaping against
      Foundation (`URL(fileURLWithPath:)`); the offline round-trip test only checks the
      format we derived from the Swift source.
- [ ] **Quit paths save.** Cmd-Q, the red close button and `kill -TERM` during playback:
      relaunch restores within ~15 s of the position (a periodic save while playing, plus
      pause, track change, shuffle/repeat and exit). If Cmd-Q skips the exit save, note it
      here (winit may end the process without returning from the event loop).
- [ ] **A second instance leaves the app's state alone.** Run the desktop next to the Mac
      app with `--second-instance` on the same in-place copy: nothing in `kv` changes
      (`db-summary` before/after; `player.session` row length is identical) and the media
      keys stay with the Mac app.
- [ ] **Volume.** Rust keeps volume in `kv` (`player.volume`); the Mac app keeps its own in
      UserDefaults, so the two don't share it. Check the desktop restores its own.
- [ ] **Toasts.** "Downloading N tracks", "Link copied", "Added N tracks to the queue" show
      the accent check mark; "Couldn't play…", "Search failed", sync/download failures show the
      red exclamation mark. Compare with the Mac app's toast (Components.swift ToastOverlay).
- [ ] **Taken-down downloads are never removed silently.** With a token and an in-place copy:
      on a downloaded track that is on the Unavailable page choose Remove Download (track
      menu): "Delete the only copy of this track?" with Delete Download / Keep. Keep leaves
      the file; Settings > Storage > Remove All Downloads… keeps these and says "Kept N
      downloads of tracks SoundCloud took down".

## Standalone desktop: startup, settings, playback follow-ups (`desktop/`)

Added by the parity audit; the cloud sessions ran all of it against `swiftcloud-cli mock-api` and a
fake database with `HOME` / `XDG_DATA_HOME` pointed at a scratch folder.

- [ ] **No flags opens the app's own database.** Quit the Mac app first (two writers on one
      WAL is fine for SQLite but the player state would fight). `target/release/swiftcloud`
      with nothing else: it logs `[db] …/Library/Application Support/NativeCloud/db.sqlite (in
      place …)`, shows the signed-in library, and plays/queues as before. Play something, quit
      the desktop (⌘Q), relaunch with no flags: the queue, position, equalizer and volume
      come back. Open the Mac app afterwards: it restores the same queue.
- [ ] **A second instance leaves it alone.** `swiftcloud --second-instance` next to the Mac
      app (or another desktop): works on a scratch copy of that database (`[db] … a scratch
      copy`), saves nothing, doesn't take the media keys. `--parity`, `--ship`, `--fixture`,
      `--state` and `--signed-out` still show the fixture (`compare.sh` unchanged).
- [ ] **Downloads work without `--downloads`.** Sign in, download a track from the track menu:
      it lands in `~/Library/Application Support/NativeCloud/Offline` (Swift's default) or in
      the folder the Mac app's Settings chose (read once from the app's defaults,
      `defaults read app.nativecloud.NativeCloud offline.root`).

- [ ] **Settings from the footer and ⌘,.** Click the account card: Account center; right-click
      it: Your Profile, Account…, Add Account…, Open on SoundCloud, Settings…, Sign Out. ⌘,
      opens Settings. Storage tab: Change… opens the macOS folder chooser (`osascript`), the move
      shows its progress bar and ends with the new path (Use Default appears, and goes after
      moving back); Show in Finder selects the folder; Clear Image Cache / Clear Stream Cache
      empty `~/Library/Caches/NativeCloud` (sizes next to them refresh); Show Library Folder in
      Finder opens `~/Library/Application Support/NativeCloud`. Unplug the drive that holds
      the downloads: "This folder isn't available right now…" shows. Compare the sheet with the Mac
      app's Settings (SettingsView.swift) row by row.
- [ ] **Autoplay.** Play a one-track queue (Up Next > Clear), seek to the end: "Finding
      similar tracks…" shows in Up Next, then related tracks join the queue and play (a track already
      queued is not added again). Autoplay off (Up Next, Settings and the full-screen player
      share the switch; it survives a relaunch and the Mac app's `player.autoplay` default is read
      once on a first run): the player stops at the end. A local file never asks.
- [ ] **History.** Play a track: it is first on History and Home's Jump Back In at once, and
      in the Mac app's History after a relaunch (same `history` table). Play on the Mac app, open
      History here: the server's plays appear (at most one merge per 30 s). Clear… asks "Clear
      listening history?", Clear History empties it (and the table).
- [ ] **Clipboard and browser.** Copy Link on a track, playlist, user and the account card puts the
      soundcloud.com URL on the pasteboard ("Link copied"); Open on SoundCloud opens it in the
      default browser; Unavailable > Copy Track ID and a comment's right-click Copy Text paste the id /
      text. A comment's heart offers "Open on SoundCloud".
- [ ] **Liked Tracks filter and sort.** Type in the filter (every word, any order, accents folded):
      rows, "Select all N", Play, Shuffle and Download follow the filter. Each Sort order matches
      the Mac app's (Title / Artist ignore case, accents and compare numbers as numbers). The
      chosen order is still there after a relaunch. On a first run it starts from the Mac app's
      own choice (`defaults read app.nativecloud.NativeCloud likes.sort`, read once); afterwards the
      two apps keep their own (`pref.likes.sort` in `kv` here).
- [ ] **Skipping.** Queue three tracks SoundCloud can't stream (take them down in the mock or
      use DRM ones with no profile installed): "Skipped “…”: …" twice, then "Couldn't play “…”: …" and it
      stops; a playable track after that resets the count.
- [ ] **Offline.** Turn Wi-Fi off: within ~10 s the account card shows "Offline. Downloads still
      play" and running downloads pause; Wi-Fi on: the line goes and downloads resume. Home's
      load error reads "You're offline." meanwhile.
- [ ] **Session expiry.** With the Mac app's login (it has a refresh token), invalidate only the
      *access* token (never the refresh token: it rotates, and a spent one signs the Mac app
      out): the next request renews the session silently and the footer stays "@handle". With
      a token imported from a browser (no refresh token) a 401 shows the toast "Your SoundCloud
      session expired…", "Session expired" in red in the footer, the orange Reconnect… banner in
      Account and "Reconnect to SoundCloud" in the sign-in sheet; signing in clears all of it.
      Do not exercise the refresh against the real service from a test run.

## Local Files, codecs, stream cache, Unavailable, failed downloads (desktop on the Mac)

Built and tested against `swiftcloud-cli mock-api` and ffmpeg-made files; the Mac app's own database
and files are what these must agree with.

- [ ] **Local Files: same folders in both apps.** Add a music folder in the Rust app (Add Folder
      or ⌘O); the Mac app's Local Files shows the same folder and tracks after a relaunch, and
      the other way round. Rows are the Mac's `local_tracks` and `local.folders` in `kv`, ids
      the first 16 hex digits of SHA-256 of the path (a trailing slash must not make a second
      folder). Rescan drops a deleted file and picks up a new one; dragging a folder from
      Finder onto the page imports it (dashed outline while it hovers) without a toast, the
      chooser import says "Imported N local tracks".
- [ ] **Show in Finder** on a local row's menu selects the file (`open -R`).
- [ ] **FLAC, WAV, AIFF, ALAC, Ogg Vorbis and Opus files.** One of each (also 24-bit and a
      mono one): they list with title, artist, album and duration, play, seek (click the
      waveform: lands where you clicked, no click or repeat at the seek), and the Equalizer
      changes them (Bass Boost audibly). Opus: compare a seek into the middle with VLC's, there
      should be no pop. A 5.1 FLAC/WAV/ALAC/AAC file plays as a stereo mix-down (centre and
      surrounds at -3 dB, LFE dropped, about 7.7 dB quieter than the stereo masters: it is
      scaled so it can't clip); a 5.1 Opus file says "6-channel Opus (mono and stereo only)".
      An HE-AAC `.m4a` (Apple: `afconvert -d aach`) plays at full bandwidth and its listed
      duration matches the played one (gapless via the iTunes tag).
- [ ] **Stream cache.** Play two short tracks from the network, then `ls -la
      ~/Library/Caches/NativeCloud/streams`: `<id>.m4a` for each within seconds, the Mac app
      plays the Rust app's copies and vice versa (same layout: ftyp, moov, mdat). Replay one
      with Wi-Fi off: starts at once. Settings > Storage shows the size and Clear Stream Cache
      empties the folder. A track over 20 minutes is not kept. Over 600 MB the least recently
      played copies go (touch a file's time to test). A track SoundCloud takes down (the mock's
      takedown, or the real one) keeps playing from its copy and, after the next likes sync,
      shows in Downloads with "Kept from your listening cache after SoundCloud took it down".
- [ ] **Unavailable page.** "Remove from Likes…" asks, then the track leaves the page and the
      account's likes; a playlist notice's "Dismiss" stays gone after "Check Now". "Remove All…"
      asks with the Mac wording, unlikes (4 at a time), clears playlist notices and keeps the
      downloaded ones; "Unliked N unavailable tracks" / "Cleared". Writes: only with your OK
      (they change the real account; the official login rotates, so relaunch the Mac app).
      "Check Now" shows "Checking…" and ends with the same list the Mac app's page has.
- [ ] **Downloads: failed section.** Make a download fail (offline, then Download): "Clear All"
      on the failed section removes those rows and nothing else; Cancel All still cancels the
      running ones.

## Now Playing, media keys, Dock menu, AirPlay, app bundle (desktop on the Mac)

Written from the Swift code (`PlayerEngine.swift` Now Playing, `NativeCloudApp.swift` Dock
menu, `PlayerBar.swift` `RoutePicker`) and type-checked for `aarch64-apple-darwin` as a scratch
crate with the objc2 bindings (`cargo clippy --all-targets -- -D warnings`: `macos_media.rs`,
`dockmenu.rs`, `airplay.rs`, `nowinfo.rs`, `media.rs`); nothing was run. The metadata mapping,
push rules, Dock menu content and bundle files are unit-tested on Linux (`nowinfo.rs`,
`packaging_tests.rs`). Run a normal instance (not `--second-instance`: that one must register
nothing), `cargo run --release` from `desktop/`, or the bundle below.

- [ ] **Now Playing.** Play a track: Control Center / the menu bar's Now Playing item shows
      title, artist, the cover, the genre as album, and an elapsed bar that moves on its own
      and matches the window after a seek, a pause and a track change. Pause: the bar stops.
      The cover is the right song's after a quick skip (never the previous one's).
- [ ] **Media keys.** Play/Pause, Next and Previous keys work with the window in the
      background; the AirPods/Control Center scrub bar seeks; "Like" in Control Center (if it
      shows) toggles the heart on the bar. A track from Local Files ignores Like.
- [ ] **Keys at launch (the AGENTS.md gotcha).** Quit, relaunch with a restored paused track,
      press Play without touching the window: SwiftCloud starts it, Music does not launch.
      `scripts/tools/nowplaying.sh` (with a `-NCDebugMute`-style quiet run) shows the app
      registered. The idle claim reports "playing" for 1 s and then "paused".
- [ ] **`--second-instance` registers nothing.** With the real app playing, start
      `swiftcloud --second-instance`: the keys still go to the real one, no Dock menu change.
      Same for `--parity`. `--no-mpris` turns the session off (the flag keeps its Linux name).
- [ ] **Dock menu.** Right-click the Dock icon: "title · artist" (greyed), Play/Pause, Next,
      Previous, and Like/Unlike (not for local files, not with no track) with the SF Symbols,
      as in the Swift app. The items act; the Like label follows the heart. The method is
      added to winit's application delegate class at runtime (`dockmenu.rs`): if the menu
      never appears, AppKit read the delegate's selectors at launch and the fix is a delegate
      of our own that forwards to winit's (log line `[dock] ... already has a Dock menu` means
      something else answered first).
- [ ] **AirPlay button.** The bar's glyph is unchanged to the eye; clicking it opens the
      system route popover under it (AVRoutePickerView is laid over it, invisible: alpha 0).
      If the click does nothing, a zero-alpha view isn't hit-tested here: raise the alpha in
      `airplay.rs` to 0.01. It follows the glyph when the window is resized or the bar
      collapses, and sits at the right height (AppKit's y axis is flipped against Slint's).
- [ ] **AirPlay audio route.** Pick an AirPlay speaker or another output in the popover while
      playing. Expected to need engine work: cpal opens one CoreAudio stream on the default
      output device at launch and does not follow a change, and what the picker does for an
      app without an AVPlayer is itself unverified. If the sound stays put, the engine must
      reopen its output on a route change (`kAudioHardwarePropertyDefaultOutputDevice`
      listener, rebuild stream and resampler, resume at the position), see `airplay.rs`.
- [ ] **App bundle.** `cd desktop && cargo build --release && packaging/macos/bundle.sh`, then
      `open ../build/SwiftCloud.app`: it has the icon (Finder, Dock), is a "Music" app
      in Get Info, is signed with the keychain's Apple Development certificate, else ad hoc
      (`codesign -dv` shows which; `CODESIGN_IDENTITY` overrides, `-` forces ad hoc), and `swiftcloud://` links open it (see the
      sign-in item above). Layout checked from Linux with a stand-in binary: `Contents/
      Info.plist` (versions filled from Cargo.toml, parses as a plist), `PkgInfo`,
      `MacOS/swiftcloud`, `Resources/SwiftCloud.icns` (11 PNG entries, 16 px to 1024 px;
      `packaging/make-icons.py --check`; Finder renders it?). No `NSAppleEventsUsageDescription`
      on purpose: the app sends no Apple events to other apps (`osascript -e 'choose folder'`
      and `open -R` don't); if macOS asks "SwiftCloud wants to control ..." anyway, add it.

## Windows checks (the desktop app on Windows; nothing here has run on Windows yet)

- [ ] **System accent colour (Windows).** Settings → Personalization → Colors: change the accent
      colour while the app runs. Within 2 s the focused sidebar's selection pill and icons, menu
      highlights, the Settings switch and dialog default buttons follow it (`src/accent.rs`, UISettings).
      Only type-checked for x86_64-pc-windows-msvc from the Mac.

`.github/workflows/windows.yml` builds, lints and tests both crates on `windows-latest` (MSVC).
From the Linux container: the engine (library, tests and CLI) was type-checked and linted for
`x86_64-pc-windows-gnu` (`cargo check` and `cargo clippy --all-targets -- -D warnings`, mingw
installed), and the desktop crate the same way with Slint's software renderer swapped in for
the check, since Skia has no prebuilt binaries for the gnu target. Nothing was run.
The media-key session (`smtc.rs`, with `media.rs` and `nowinfo.rs`) was additionally
type-checked and linted as a scratch crate for that target against the `windows` crate (0.62),
and the DPAPI crate (`engine/crates/swiftcloud-dpapi`) and the engine's cookie import were linted for
it; the NSIS installer script was compiled with `makensis` on Linux.

- [ ] **CI is green** on the first push (the job installs no ffmpeg: the tests that make their
      audio with it skip, the Linux jobs run them). Whatever fails there is a real Windows bug.
- [ ] **Launch.** `swiftcloud.exe` opens with no console window (release build), the database
      is `%APPDATA%\NativeCloud\db.sqlite`, artwork and streams under `%LOCALAPPDATA%\NativeCloud`
      (`storage::caches_root`), downloads in `Offline` next to the database.
- [ ] **Audio.** `swiftcloud.exe --null-audio` plays silently; without it the WASAPI default
      device plays; unplugging the device doesn't crash.
- [ ] **Sign-in hand-over.** Run `desktop\packaging\windows\register-url-scheme.ps1 -Exe …`,
      press "Continue with SoundCloud": the browser's `swiftcloud://` link starts a second
      `swiftcloud.exe` that forwards it over loopback TCP (`%LOCALAPPDATA%\NativeCloud\
      callback.port` holds the port and a key) and the window signs in. A second window says
      "another window already listens". Pasting the link into the sheet works as before.
- [ ] **Explorer and dialogs.** "Show in Folder" on a local row selects the file in Explorer
      (`explorer /select,"…"`, also for paths with spaces); Settings > Change… and Add Folder
      open PowerShell's folder dialog; "Show Library Folder" opens the folder.
- [ ] **Local Files paths.** A folder on `D:\` and a UNC share (`\\nas\music`) import; the
      rows play; dropping a folder from Explorer imports it. Seeking in FLAC/Opus works.
- [ ] **Browser import (Chrome, Edge, Brave, Vivaldi, Chromium, Firefox).** The sign-in sheet
      lists the installed ones. Chromium family: `Local State`'s `os_crypt.encrypted_key`
      (base64, "DPAPI" prefix) is opened with `CryptUnprotectData` (`swiftcloud-dpapi`) and `v10`
      values are AES-256-GCM (nonce 12, tag 16). Parsing and decryption are unit-tested with
      generated fixtures (`browser_tests.rs`; DPAPI faked, no real profile read); the DPAPI call
      itself was only type-checked for the gnu target. On Windows: with the browser closed,
      importing signs in; with it running, the message says to close it (Windows keeps the
      cookie file locked, `ERROR_SHARING_VIOLATION`); Chrome 127+ may store the SoundCloud
      cookie as `v20` (app-bound encryption), which is reported as "locks its newer cookies to
      the browser itself" and cannot be read by other apps: then use Firefox or the pasted
      token. Check which of Chrome/Edge/Brave still produce `v10` for soundcloud.com.
- [ ] **Media keys and the volume flyout (SMTC, `smtc.rs`).** Play a track: the flyout/lock
      screen shows title, artist, cover; the hardware Play/Pause/Next/Previous keys act; the
      scrub bar seeks and follows the window after seeks and pauses. No media-key hijack from
      `--second-instance`. The session comes from a `MediaPlayer` that never plays (its command
      manager is off), so no window handle is needed; if `[smtc] not available` is logged,
      note the HRESULT. The name/icon shown come from the AppUserModelID
      `app.swiftcloud.SwiftCloud` (the installer registers
      `HKCU\Software\Classes\AppUserModelId\...`); when running the bare exe the flyout may
      show the exe name instead: check both. Local Files covers use `file:///C:/...` URIs.
- [ ] **Installer.** The CI artifact `swiftcloud-windows-installer` (`SwiftCloud-<v>-setup.exe`,
      NSIS, `desktop/packaging/windows/installer.nsi`; compiles on Linux with `makensis`, which
      is how the script was checked) installs without administrator rights into
      `%LOCALAPPDATA%\Programs\SwiftCloud`, adds the Start menu entry "SwiftCloud" with the
      icon, registers `swiftcloud://` (HKCU, same keys as `register-url-scheme.ps1`: the browser
      sign-in returns to the app without running the script), lists in Settings > Apps, and
      "Uninstall" removes the entry, the scheme, the AppUserModelID key and the files but leaves
      `%APPDATA%\NativeCloud` and the downloads. Upgrading over an installed copy works while
      the app is closed; while it runs the copy fails with a message (file in use). SmartScreen
      will warn: the installer is unsigned.
- [ ] **Browsable download folders (hard links).** Like a few tracks, download them, add one
      to a playlist and download that: `Offline\Liked Tracks` and `Offline\Playlists\<name>`
      appear with `0001 Artist - Title.m4a` files (a hidden `.swiftcloud-links` in each lists them),
      and `fsutil hardlink list Offline\Files\<id>\audio.m4a` shows the names it has
      there: no second copy (Properties > size on disk of the whole folder stays the size of
      `Files`). Remove a download: its entries disappear from the folders within seconds and
      the disk space comes back. A title with `? * " < > | \` still gets its file (look-alike
      characters). Settings > Storage > move the downloads to another folder on the same
      drive: the old `Liked Tracks`/`Playlists` are gone, the new ones are there; to another
      drive: the same, and only one copy of the audio exists afterwards. On a FAT/exFAT drive
      the folders are simply not made (one `[folders]` line on stderr) and nothing is copied.
- [ ] **Known gaps** (features that don't exist yet): native window materials are Mac only,
      the exe has no embedded icon resource (the taskbar uses the window's), no code signing.

## Long lists, search, shortcuts, sidebar, selection, presets (`desktop/`)

Cloud sessions ran these on Linux (Xvfb) against `swiftcloud-cli mock-api` and a fake database.

- [ ] **Long lists stay light.** Release build, the real library (thousands of likes): Activity
      Monitor's memory after launch and after scrolling Liked Tracks end to end stays within
      ~100 MB of a small library (cloud: 77 MB at launch and 141 MB after scrolling 5,050 likes,
      against 361 MB at launch before; the 64 MB is the decoded-cover cache). Scrolling is
      smooth with the trackpad and with a fast flick. Rows, hover, the ⋯ and right-click menus,
      ticking rows, drag to reorder in an own playlist (with edge auto-scroll) and covers
      appearing as they scroll into view all look and behave as before. Compare
      `desktop/tools/compare.sh` (likes, playlist, home, history, light and dark): 0 differing
      pixels.

- [ ] **Search, against the real service.** Paste a track, a user and a playlist link into the
      sidebar field (also `on.soundcloud.com/…` short links): "Opening link…", then the page
      opens, Back lands on an empty Search with the link in Recent Searches. A made-up link
      toasts SoundCloud's error and shows "That link didn't resolve to anything.". Type two
      letters: suggestions appear under the field after a short pause (↑/↓ highlight, Return
      or a click searches it, Esc closes). Each of Tracks / People / Playlists / Albums loads
      30 and more as you scroll (compare the counts with the Mac app's Search; Playlists must
      not list albums, Albums only albums). Recent Searches survive a relaunch, Clear empties
      them, and the Mac app's `search.recent` is a separate list.

- [ ] **Menu bar and shortcuts (macOS native menus, Windows).** The app now declares a Slint
      `MenuBar` (File, View, Playback, Go, as the Mac app's AppCommands). On macOS it must be the
      system menu bar next to Slint's default app menu: every item with the right key
      equivalent (⌘N, ⌘O, ⌘, , ⌘⇧F, ⌥⌘U, ⌘→ ⌘← ⌘⇧→ ⌘⇧←, ⌘S, ⌘R, ⌘L, ⌘J, ⌥⌘E, ⌘↑ ⌘↓ ⌥⌘↓, ⌘[ ⌘],
      ⌘1–7, ⌘F), titles that follow state (Play/Pause, Turn Shuffle On/Off, Repeat: Off/All/One,
      Mute/Unmute, Show/Hide Now Playing / Queue), checkmarks on Autoplay Similar Tracks and
      Equalizer. Check the Autoplay checkmark flips once per click and agrees with Settings.
      ⌘O is "Add Music Folder…" (the folder chooser once the import is wired); ⌘F selects
      Search and puts the cursor in the sidebar field. The shortcuts must also work while the
      sidebar field or the filter is focused (like the Mac app; ⌘←/→ then skip tracks rather
      than move the cursor). Linux draws the bar inside the window (Slint's style, not the
      app's own look); `--no-menu-bar` / `--menu-bar` override it.
      While a track plays, open each menu and keep the pointer on it for 5 s: it stays open
      (the native bar used to be rebuilt on every playback tick, 80 ms, which closed it);
      View > Hide Sidebar (⌃⌘S) and the toolbar toggle collapse the sidebar with a slide and
      bring it back; the account card's sheet slides down from the top and back up.
      Only a human click can confirm these on the Mac (headless tests cover the logic).

- [ ] **Single instance.** With the desktop app running (no flags), launch `swiftcloud` again (or
      click the Dock icon / open the bundle): no second window appears, the first comes to the
      front (also from minimised), the second process prints "SwiftCloud is already running."
      and exits. `--second-instance`, `--db`, `--fixture` and `--parity` runs still open next to
      it. Quit the first: a new launch starts normally (a stale socket is replaced).

- [ ] **Light / dark follows the system.** Launch with no appearance flag, then flip System
      Settings > Appearance (Light / Dark / Auto) while the app runs: the whole window follows
      at once, including the traffic lights and the materials (the window no longer forces
      Aqua / Dark Aqua unless `--light` / `--dark` is given). `--parity`, `--ship`, `--fixture`
      and `--state` runs stay light so `compare.sh` is unchanged. On Linux the portal's
      `color-scheme` is followed (tested with `desktop/examples/fake_portal.rs` under
      `dbus-run-session`); Windows' app-mode setting is Slint's own.

- [ ] **Sidebar: Playlists section, drops, Charts memory, start page.** Click the "Playlists" title:
      the playlist rows hide and the chevron points right; relaunch and it is still collapsed
      (shared with the Mac app's `sidebar.showPlaylists` on a first run). Drag a track row from
      Liked Tracks or any list onto a sidebar playlist: a title card follows the pointer, the
      playlist gets an orange wash, releasing adds it ("Added to “…”", through PlaylistLibrary,
      same as Add to Playlist…); releasing elsewhere does nothing; dragging in an own playlist
      still reorders. Charts: pick Buzzing and a genre, quit, relaunch: Charts opens on them
      (and the Mac app's `charts.kind` / `charts.genre` seed a first run). The app starts on
      Home (fixture and parity runs still on Liked Tracks).

- [ ] **Selecting rows.** On Liked Tracks, a playlist, History, Charts and Search > Tracks: click
      selects a row (orange wash), ⌘-click toggles, Shift-click extends, ↑/↓ move the selection
      (Shift extends, the page scrolls to keep it in view), Return plays from the first selected
      row, double-click still plays. Right-click on two or more selected rows: Play, Play Next,
      Add to Queue, then Like All, Add to Playlist…, Download (Remove Download when all are
      downloaded); a right-click outside the selection selects that row alone and opens the
      usual single-track menu. Compare with the Mac app's TrackMenu for several tracks.
      Re-sorting or filtering clears the selection. The checkboxes (picks) are separate.
- [ ] **Equalizer presets.** Equalizer page: edit the curve, Save as Preset... asks for a name
      (Return saves, empty name does nothing) and selects the new chip (person glyph). Edit it:
      "Update <name>" appears next to Save as Preset... and overwrites the preset. Right-click a
      saved chip: Rename... (name sheet pre-filled), Update with Current Sound, Delete (red);
      built-in chips have no menu. Deleting the selected preset selects Base. Quit and relaunch:
      presets and the selection come back. Cross-check with the Swift app on the same Mac:
      `defaults read app.nativecloud.NativeCloud equalizer.state` keeps the same JSON shape and
      each app loads presets the other saved.

## Not Mac, but not checkable from the cloud yet

- [ ] **System accent colour (Linux).** GNOME 47+ / KDE: change the accent colour; the same places
      follow it through the portal's `org.freedesktop.appearance accent-color` (ReadOne, falling
      back to Read). The parser is checked against both reply shapes; no live portal was tried.

- [x] **CI workflow.** `.github/workflows/linux.yml` is green on GitHub (first full run on `7c7f2e8`).
- [ ] **Linux media keys (MPRIS) on a real desktop.** Verified in a container with a
      private session bus and `playerctl` (play/pause, next/previous, seek, set position,
      volume, shuffle, loop, metadata, Seeked/PropertiesChanged). Still to check on GNOME/KDE:
      the hardware media keys reach it, the shell's media widget shows title/artist/artwork
      and its position bar follows. `--no-mpris` turns it off; parity runs skip it.
- [ ] **Linux tarball and the swiftcloud:// handler.** `scripts/package-linux.sh` also makes
      `swiftcloud-<v>-<arch>.tar.gz` with an `install.sh` (to `~/.local`, or `PREFIX`;
      `--uninstall`). Installed and uninstalled in a container with a stub binary, and
      `desktop-file-validate` passes on the `.desktop` file (also in CI). On a desktop: after
      `install.sh`, `xdg-open 'swiftcloud://oauth/callback?x=1'` starts the app (or hands the
      link to the running one), and the app shows its icon in the launcher. The `.deb` should
      register the handler through the desktop-file-utils trigger: check `xdg-mime query
      default x-scheme-handler/swiftcloud` after installing it.
- [ ] **Linux audio on real hardware.** The `.deb` was only launched in a container with
      null audio. Needs a Linux machine with a sound card (ALSA/PipeWire).
