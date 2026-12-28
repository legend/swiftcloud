<p align="center"><img src="docs/banner.webp" alt="SwiftCloud" width="100%"></p>

<p align="center">
  <strong>SoundCloud, as a real desktop app.</strong><br>
  <strong><a href="https://listen.sc">listen.sc</a></strong> ·
  <strong><a href="https://github.com/legend/swiftcloud/releases/latest">Download</a></strong> ·
  <a href="#install">Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#build-from-source">Build from source</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-native-3FB950" alt="platforms">
  <img src="https://img.shields.io/badge/Rust%20%2B%20Slint-no%20web%20view-DEA584" alt="no web view">
  <img src="https://img.shields.io/badge/%3C100%20MB%20RAM-no%20idle%20CPU-3178C6" alt="footprint">
</p>

SwiftCloud is a native SoundCloud client for macOS, Windows and Linux. It isn't a website
wrapped in a window: it's written in Rust, draws its own Mac-style interface with
[Slint](https://slint.dev), and talks to SoundCloud directly.

Your library is kept on your computer, so pages open instantly instead of loading. And it's
light enough to forget about: under 100 MB of memory, and no CPU at all while it sits in the
background.

## Features

Everything you'd expect from SoundCloud, plus the things its own apps never got around to.

**Playlists without the 500-track limit.** SoundCloud stops playlists at 500 tracks.
SwiftCloud lets them keep growing, and keeps them in sync with your account.

**Offline downloads.** Save a playlist, an album or all your likes in one click, Go+ tracks
included. They're ordinary audio files in plain folders (*Liked Tracks*, *Playlists*), and
they play with no connection.

**Find out when tracks vanish.** SoundCloud removes tracks without warning; on the website
they just stop playing and you never learn which one it was. SwiftCloud notices when a track
in your library is taken down or blocked, and records what it was and when. If you'd
downloaded it, it keeps playing.

**Links that open in the app.** Swap `soundcloud.com` for [`listen.sc`](https://listen.sc) in
any link and it opens in SwiftCloud, or on SoundCloud for anyone without it, with the title,
artist and cover showing in chats like Discord. Copy Link can do it for you: turn it on in
Settings › Playback › Links.

**Instant shuffle.** Shuffle your likes or any playlist and it starts right away, with no
waiting for the list to load.

**A real equalizer.** Pick a preset or draw your own curve. A built-in limiter keeps loud
tracks from clipping. The same page has tuning (432 Hz or any pitch), speed and crossfade.

**Last.fm scrobbling.** SoundCloud titles are messy, so SwiftCloud works out the real artist and
song before it scrobbles them. Scrobbles made offline are sent later.

**Discord.** Show what you're playing on your profile, or add scbot to your server and use `/sc`
to share it in the chat.

**Upload and edit.** Upload tracks, edit your own, and change your profile without leaving the
app.

**Several accounts.** Stay signed in to more than one account and switch between them in a
click.

**Bulk adding.** Select as many tracks as you like and add them to a playlist in one go.

**Your own music, too.** FLAC, WAV, AIFF, ALAC, AAC, MP3, Vorbis and Opus files sit in the same
library as your SoundCloud tracks.

**And the basics, done properly.** Home, Feed, Charts, Search, profiles and comments; stations
and autoplay; gapless playback; media keys and the system's Now Playing; light and dark mode
in your system's accent colour, or themes and backgrounds of your own.

## Install

Get it from [listen.sc](https://listen.sc/#get), or grab the file for your system from the
[latest release](https://github.com/legend/swiftcloud/releases/latest). Mac builds run on both Apple
Silicon and Intel. Windows and Linux come for 64-bit Intel/AMD chips and for ARM64 chips
(Snapdragon laptops, ARM servers): the ARM64 files have arm64 or aarch64 in their name. Fonts
and icons are built in, so there's nothing else to install.

### macOS

1. Download `SwiftCloud-<version>-macos.dmg`, open it, and drag **SwiftCloud** into your
   **Applications** folder.
2. Open it. The app isn't signed with an Apple developer certificate, so macOS stops it the
   first time: go to **System Settings → Privacy & Security** and click **Open Anyway**. You
   only have to do this once.

> Keep the app in Applications. If it stays in Downloads, macOS runs it from a temporary
> location and updates can't be installed.

### Windows

1. Download `SwiftCloud-<version>-setup.exe` (most PCs) or
   `SwiftCloud-<version>-setup-arm64.exe` (Snapdragon laptops) and run it. It installs for
   your user only, so no admin password is needed.
2. Open SwiftCloud from the Start menu.

The installer isn't signed, so you may see a blue **"Windows protected your PC"** screen: click
**More info**, then **Run anyway**. For a silent install, run the setup with `/S`.

### Linux

Pick whichever suits your system:

| Format | How to install |
|---|---|
| **.deb** (Debian, Ubuntu) | Install `swiftcloud_<version>_amd64.deb` like any other package. |
| **AppImage** | Make `SwiftCloud-<version>-x86_64.AppImage` executable and run it. It updates itself in place. |
| **Tarball** | Unpack `swiftcloud-<version>-x86_64.tar.gz` and run `install.sh`. It installs into your home folder (no root) and sets up browser sign-in. |

On an ARM64 machine the same two shapes come with arm64 or aarch64 in the file name; the
AppImage is 64-bit Intel/AMD for now.

## Updates

SwiftCloud updates itself. It checks for new versions in the background and, when one is
ready, offers to restart and install it. Each update is verified before it's applied, and the
whole app is swapped at once rather than patched file by file, so a failed download can't leave
it half-updated.

## Log file

Each launch writes `swiftcloud.log` (the previous one is kept next to it) and names its path in
the first line. Help › Show Log File opens it. Folder names are case-sensitive on Linux:

- **macOS:** `~/Library/Caches/SwiftCloud/Logs`
- **Windows:** `%LOCALAPPDATA%\SwiftCloud\Logs`
- **Linux:** `$XDG_CACHE_HOME/SwiftCloud/Logs`, usually `~/.cache/SwiftCloud/Logs`

## Build from source

This section is for people working on the code. Start with [AGENTS.md](AGENTS.md), then
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

```sh
# Day-to-day builds (about 15 s per change)
cd desktop && cargo build --profile fast

# A release build, bundled as build/SwiftCloud.app
cd desktop && cargo build --release && packaging/macos/bundle.sh

# Tests, in both workspaces
cd engine && cargo test --release
cd desktop && cargo test --release
```

On your own Mac, `SWIFTCLOUD_APPLE_GLYPHS=1 packaging/macos/bundle.sh` builds with SF Pro and
SF Symbols. Apple's licence doesn't allow sharing those, so never distribute that build.

**Linux:** run `scripts/package-linux.sh`. You'll need `build-essential pkg-config
libasound2-dev libfontconfig1-dev libfreetype-dev libxkbcommon-dev libwayland-dev`.
**Windows:** run `scripts/package-windows.ps1`.

**Releasing:** publish through the release workflow by pushing a `v<version>` tag, not by
hand. Installed copies only accept updates signed by that workflow, and the first build anyone
installs must already include the updater. Details are in [docs/UPDATES.md](docs/UPDATES.md).

---

<p align="center">
  Built by <a href="https://github.com/legend">legend</a>
</p>
