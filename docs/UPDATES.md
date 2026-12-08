# Updates

How SwiftCloud updates itself on macOS, Windows and Linux, why that never breaks a code
signature, and how to ship a release. The code: `engine/crates/swiftcloud-core/src/update/`
(feed, signatures, download, install), `desktop/src/updater.rs` (when it looks, the capsule,
the swap at quit), `.github/workflows/release.yml` (the pipeline).

## Code signing and updates

A code signature (Apple's Developer ID, Microsoft's Authenticode) is a seal over the exact
bytes of a file. Edit one byte after signing and the seal breaks. So the rule is simple: **the
updater never edits a signed file; it replaces the whole thing with another file that was
signed by the release pipeline.**

1. The pipeline builds version N, **signs it** (and on macOS notarizes and staples it), and only
   then computes each file's SHA-256 for the manifest.
2. The installed app downloads that exact file and checks the SHA-256. Same bytes, same seal.
3. It replaces itself whole: the new `.app` bundle renamed over the old one (macOS), the signed
   installer run silently (Windows), the AppImage or binary renamed over the old one (Linux).

There is no patching or delta update and nothing is re-signed on the user's machine, so every
installed version carries exactly the signature the pipeline made.

On macOS the identity also has to *stay the same* across versions: the Keychain's "Allow" for
a browser's Safe Storage and the Files & Folders switch are tied to the app's designated
requirement (its bundle id plus Team ID). Sign every release with the same Developer ID
certificate and those grants carry over. The updater refuses a bundle with another bundle id,
or another Team ID than the running app has.

## Trust: the update key

The OS signatures say who made a file. Separately, the updater checks that **you** published the
update:

- `latest.json` (the manifest: version, notes, one file per platform with its SHA-256 and size)
  is signed with the **update key**, an Ed25519 key. The signature is `latest.json.sig`.
- The public half is compiled into the app (`update::TRUSTED_KEYS`). A manifest not signed by a
  trusted key is ignored, and so is any file whose checksum doesn't match.
- The app only moves forward: an older or equal version is never offered, so a replayed old
  manifest can't downgrade anyone.

The private half was generated on the release Mac with `swiftcloud-cli update-keygen` and lives
at `~/.swiftcloud-release/update-signing.key` (owner-only, outside the repository). **Back it
up somewhere safe** (a password manager). Without it, installed apps won't accept any further
update. To rotate: add the new public key to `TRUSTED_KEYS`, ship one release signed with the
old key, then sign with the new one.

The update key is independent of Apple's and Microsoft's certificates. It works now, before you
have those, and it doesn't change when you get them.

## What the user sees

- A release build (`SWIFTCLOUD_RELEASE=1` at compile time, which only the release workflow
  sets) looks for updates 8 s after launch and every hour. File › Check for Updates… looks
  right away. Development builds never look (they say so when asked), so a checkout's own
  bundle is never replaced.
- A newer version is downloaded and checked in the background. Then a capsule says
  "SwiftCloud N is ready to install." with **Restart**. Whether or not the user clicks it, the
  update goes in when the app quits, so the next launch runs the new version.
- An install that can't replace itself gets "SwiftCloud N is available." with **Download**
  (the release page) instead: the `.deb`, an AppImage or prefix the user can't write, or a
  macOS app still running from Downloads (App Translocation: moving it to Applications fixes
  that).

| Platform | Install | Update file | How it goes in |
|---|---|---|---|
| macOS | `SwiftCloud.app` anywhere writable | `SwiftCloud-N-macos.zip` (universal, `app-zip`) | unzipped with ditto, `codesign --verify --deep --strict`, same bundle id and Team ID, renamed over the old bundle |
| Windows | per-user NSIS (`%LOCALAPPDATA%\Programs\SwiftCloud`) | `SwiftCloud-N-setup.exe` (`nsis`) | `setup.exe /S /UPDATE [/RELAUNCH] /D=<dir>`: waits for the app to exit, installs over it |
| Windows (ARM64) | per-user NSIS (`%LOCALAPPDATA%\Programs\SwiftCloud`) | `SwiftCloud-N-setup-arm64.exe` (`nsis`) | the same silent run, cross-compiled on the x64 runner (`package-windows.ps1 -Arch arm64`) |
| Linux | AppImage | `SwiftCloud-N-x86_64.AppImage` (`appimage`) | renamed over `$APPIMAGE` |
| Linux | tarball's `install.sh` in `~/.local` | `swiftcloud-N-x86_64.tar.gz` (`tar-gz`) | new binary renamed into `<prefix>/bin`, then `install.sh` for the rest |
| Linux (ARM64) | tarball's `install.sh` in `~/.local` | `swiftcloud-N-aarch64.tar.gz` (`tar-gz`) | the same, cross-compiled (`TARGET=aarch64-unknown-linux-gnu`); no AppImage (the tool would run emulated) |
| Linux | `.deb` | none | the package manager's job: Download |

Each install is offered the file for its own chip: the updater looks up its `windows-x86_64`,
`windows-aarch64`, `linux-x86_64`, `linux-aarch64` or `macos-*` entry (`update::platform()`),
and a chip with no entry is pointed at the release page. The `.deb`s ship on the release page
but are download-only: the package manager owns them.

Testing against another feed: `SWIFTCLOUD_UPDATE_FEED=<url>` (`off` disables).
`swiftcloud-cli update-check [--feed URL] [--current V] [--format F]` shows what a feed offers.

## Where releases live

Releases are this repository's own GitHub releases: `update::FEED_URL` is
`github.com/legend/swiftcloud/releases/latest/download/latest.json`. That only answers once the
repository is **public** (a private repository's release files need a login). Every shipped
build asks that URL for as long as it runs, so the repository keeps its name. A rename is
survivable only through GitHub's redirect from the old name, so don't reuse the old name
afterwards.

## One-time setup

GitHub secrets of the repository (Settings › Secrets and variables › Actions):

| Secret | What | Needed for |
|---|---|---|
| `SWIFTCLOUD_UPDATE_KEY` | contents of `~/.swiftcloud-release/update-signing.key` | every release |
| `MACOS_CERTIFICATE`, `MACOS_CERTIFICATE_PASSWORD` | your Developer ID Application certificate exported as `.p12`, base64 | macOS signing |
| `MACOS_SIGN_IDENTITY` | `Developer ID Application: Your Name (TEAMID)` | macOS signing |
| `NOTARY_KEY` (base64 `.p8`), `NOTARY_KEY_ID`, `NOTARY_ISSUER` | an App Store Connect API key (Users and Access › Integrations) | notarization |
| `WINDOWS_SIGN_CMD` | a signtool command line without the file name (below) | Windows signing |
| `SWIFTCLOUD_LASTFM_KEY`, `SWIFTCLOUD_LASTFM_SECRET` | the app's Last.fm API account (last.fm/api/account/create), built into every platform's build | Last.fm scrobbling |

Without the platform secrets the release still builds, unsigned. Updates still work: the
update key protects them. But users will see Gatekeeper and SmartScreen warnings on the first
download. Going from unsigned to signed later is a normal update: the updater accepts a Team
ID when the running app had none, and from then on requires that same one.

**macOS:** join the Apple Developer Program, create a *Developer ID Application* certificate in
Xcode (Settings › Accounts › Manage Certificates), export it as `.p12`, then
`base64 -i cert.p12 | pbcopy` for the secret. Locally, `xcrun notarytool store-credentials`
plus `NOTARY_PROFILE=<name> MACOS_SIGN_IDENTITY=... scripts/release-macos.sh` does the same.

**Windows:** since 2023, OV/EV certificate keys must live in hardware (a token or a cloud
HSM), so the signing command depends on the provider. `WINDOWS_SIGN_CMD` is that command
without the file, for example:

- Azure Artifact Signing (Trusted Signing): `signtool sign /v /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256 /dlib <path>\Azure.CodeSigning.Dlib.dll /dmdf <path>\metadata.json`
  (add a workflow step that installs the dlib and logs in to Azure first)
- a certificate in the machine's store: `signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a`

`scripts/package-windows.ps1` signs `swiftcloud.exe` before packing it, then the installer
and the uninstaller it writes (NSIS `!finalize` / `!uninstfinalize`).

## Shipping a release

1. Bump `version` in `desktop/Cargo.toml` (and `engine/Cargo.toml`'s workspace version, to keep
   them equal). Optionally write `docs/release-notes/v<version>.md`.
2. Commit, then `git tag v<version> && git push origin v<version>`.
3. `release.yml` checks that the tag matches the version, builds and signs Linux, Windows and
   macOS, writes and signs the manifest (`swiftcloud-cli update-manifest`, which refuses a key
   the app doesn't trust), and publishes everything as one release of this repository.
   Installed apps pick it up within the hour, or at their next launch.

A broken release is fixed by shipping a newer one. Deleting a release makes `latest` point
back to the previous one, which no app is offered because it isn't newer.

Day 1: whatever build users first install must already contain the updater, so ship the first
public build through `release.yml` too.
