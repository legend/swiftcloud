# NativeCloud — Design (macOS 26, SwiftUI + Liquid Glass)

Native first, SoundCloud second: system typography, semantic colors (light + dark), the standard
sidebar/toolbar/inspector, and SoundCloud orange `#FF5500` reserved for *playing / liked / primary*.
The waveform is the signature element.

## Layout
- `NavigationSplitView`: sidebar (Discover · Library · On This Mac · your playlists, which accept
  dropped tracks) with search at the top (suggestions, paste a soundcloud.com link to open it).
- Detail: `NavigationStack` per sidebar section; pushed routes: track, user, playlist, followers.
- Full-width player bar (72pt) as a bottom safe-area inset: artwork + title/artist + ♥ · transport ·
  waveform scrubber · queue / Now Playing / AirPlay / volume. Collapses below 980/640pt widths.
- Queue: `.inspector` (Up Next, drag to reorder, autoplay toggle).
- Now Playing: full-window overlay, blurred-artwork backdrop, big waveform with timed comments.
- Feedback: toasts (`ToastCenter`), never modal alerts.

## Components (NativeCloud/Design)
- `TrackList` — native `List`: multi-select, ↑/↓, Return/double-click plays, right-click and "⋯"
  share `TrackMenu`, drag reorder for own playlists, drag-out to sidebar playlists.
- `HeroHeader` (detail pages), `PageHeader` (library pages; wraps actions below the title when narrow).
- `PlaylistCard`, `UserCard`, `TrackCard`, `Shelf` (horizontal), `CardGrid` (adaptive).
- `Artwork` — downsampled, size-bucketed, upgrades SoundCloud's 100px `-large` URLs to 120/300/500.
- `WaveformScrubber` — one Canvas pass: played / hover / buffered / rest; drag to seek; comment avatars.

## State & performance rules
- Everything is `@Observable`. High-frequency playback position lives in `PlaybackClock`; only
  scrubbers and time labels read it. Assign observable properties only when the value changes.
- Lists render from the SQLite cache first, then refresh in the background.
