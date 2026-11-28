//! Self-update: a signed manifest names the newest release and, for each platform and kind of
//! install, the one file that installs it; the app downloads that file, checks it, and swaps
//! it in whole (`install`).
//!
//! Trust has two independent layers:
//! - **Ours**: the manifest (`latest.json`) is signed with the release key (Ed25519; the public
//!   half is compiled into the app, `latest.json.sig` holds the signature), and every file it
//!   names is pinned by its SHA-256 and size. A file is used only when both check out, so
//!   neither the host nor the network can hand the app something else.
//! - **The OS's**: Developer ID on macOS, Authenticode on Windows. The release pipeline signs
//!   (and on macOS notarizes) each artifact *before* it is hashed into the manifest, and the
//!   updater never opens a signed file to change it: it replaces the whole `.app` bundle with
//!   the new signed one, or runs the whole signed installer. The new version's signature is
//!   therefore exactly the one the pipeline made; nothing is patched, so nothing has to be
//!   re-signed on the user's machine.
//!
//! Versions only move forward: an offer must be newer than the running build, so a replayed
//! old manifest (still validly signed) can't downgrade anyone.

pub mod install;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// The manifest's `product`: a manifest for something else is refused even if signed.
pub const PRODUCT: &str = "swiftcloud";

/// The release feed: GitHub's "latest release" link of the repository's own releases
/// (`.github/workflows/release.yml` publishes there). The repository has to be public for
/// it to answer. `latest` skips drafts and pre-releases. Every shipped build asks this URL
/// forever: the repository keeps this name, or GitHub's redirect from its old one.
pub const FEED_URL: &str = "https://github.com/legend/swiftcloud/releases/latest/download/latest.json";

/// The public keys a manifest may be signed with (base64 Ed25519). To rotate: add the new
/// key, ship a release signed with the old one, then sign with the new one and drop the old
/// key a release later. Losing every private key here strands the installs that trust only
/// these: keep the key backed up.
/// The private half of the first key is the release secret `SWIFTCLOUD_UPDATE_KEY`.
pub const TRUSTED_KEYS: &[&str] = &["vm7hhLd05MUlnuLv6Y6Swua4Ccz6+4vqFfUrvRplj0U="];

/// The installer kinds a manifest asset can be (`Asset::format`). Strings, not an enum, so an
/// older build still reads a manifest that lists kinds it doesn't know (it skips them).
pub mod format {
    /// macOS: the signed, notarized `SwiftCloud.app`, zipped with `ditto -c -k --keepParent`
    /// (ditto keeps the bundle's symlinks and extended attributes, which the signature covers).
    pub const APP_ZIP: &str = "app-zip";
    /// Windows: the signed per-user NSIS installer, run silently (`/S /UPDATE`).
    pub const NSIS: &str = "nsis";
    /// Linux: the AppImage, replacing the file the user runs.
    pub const APPIMAGE: &str = "appimage";
    /// Linux: the `install.sh` tarball, for installs under a prefix the user owns.
    pub const TAR_GZ: &str = "tar-gz";
}

const MAX_MANIFEST: u64 = 1 << 20;
const MAX_SIGNATURE: u64 = 4 << 10;

/// `major.minor.patch[-pre]` (SemVer precedence; `+build` is ignored).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl Version {
    /// A leading `v` (a tag) is allowed. None for anything else that isn't a version.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut parts = core
            .split('.')
            .map(|p| (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse::<u64>().ok()).flatten());
        let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(p) if p.is_empty() || p.split('.').any(str::is_empty) => return None,
            Some(p) => p.split('.').map(String::from).collect(),
            None => Vec::new(),
        };
        Some(Self { major, minor, patch, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // A pre-release comes before its release.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if o != Ordering::Equal {
                            return o;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

/// `latest.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub product: String,
    pub version: String,
    /// The release date (`YYYY-MM-DD`), for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// What changed, plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// The release's web page: where an install that can't update itself sends the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    /// `<os>-<arch>` as Rust names them (`platform()`): `macos-aarch64`, `windows-x86_64`, …
    pub platform: String,
    /// One of `format::*`.
    pub format: String,
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
    pub size: u64,
}

impl Manifest {
    pub fn asset(&self, platform: &str, format: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.platform == platform && a.format == format)
    }
}

/// This build's `<os>-<arch>`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn bad(what: impl Into<String>) -> Error {
    Error::Message(what.into())
}

/// The manifest, if `signature` (base64 Ed25519 over the exact bytes of `json`) is from one of
/// `keys` (base64 public keys) and it is SwiftCloud's.
pub fn verify_manifest(json: &[u8], signature: &str, keys: &[&str]) -> Result<Manifest> {
    let sig = B64.decode(signature.trim()).map_err(|_| bad("the update's signature isn't readable"))?;
    let trusted = keys
        .iter()
        .filter_map(|k| B64.decode(k.trim()).ok())
        .any(|key| key.len() == 32 && UnparsedPublicKey::new(&ED25519, &key).verify(json, &sig).is_ok());
    if !trusted {
        return Err(bad("the update isn't signed by SwiftCloud's release key"));
    }
    let m: Manifest = serde_json::from_slice(json).map_err(|e| Error::Decoding(format!("update manifest: {e}")))?;
    if m.product != PRODUCT {
        return Err(bad(format!("the update manifest is for {:?}", m.product)));
    }
    Version::parse(&m.version).ok_or_else(|| bad(format!("the update's version {:?} isn't one", m.version)))?;
    for a in &m.assets {
        if a.sha256.len() != 64 || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("an update file has no usable checksum"));
        }
    }
    Ok(m)
}

/// A new signing key: (PKCS#8 private key, public key), both base64. The private half is the
/// release pipeline's secret; the public half goes into the app (`desktop/src/updater.rs`).
pub fn generate_key() -> Result<(String, String)> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| bad("couldn't generate a key"))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| bad("couldn't read the new key"))?;
    Ok((B64.encode(pkcs8.as_ref()), B64.encode(pair.public_key().as_ref())))
}

/// The base64 public key of a base64 PKCS#8 private key.
pub fn public_key_of(private_b64: &str) -> Result<String> {
    Ok(B64.encode(key_pair(private_b64)?.public_key().as_ref()))
}

/// The detached signature of `json` (what `latest.json.sig` holds).
pub fn sign_manifest(json: &[u8], private_b64: &str) -> Result<String> {
    Ok(B64.encode(key_pair(private_b64)?.sign(json).as_ref()))
}

fn key_pair(private_b64: &str) -> Result<Ed25519KeyPair> {
    let der = B64.decode(private_b64.trim()).map_err(|_| bad("the signing key isn't base64"))?;
    Ed25519KeyPair::from_pkcs8(&der).map_err(|_| bad("the signing key isn't an Ed25519 PKCS#8 key"))
}

/// Lowercase hex SHA-256 and length of a file (streamed: installers are tens of MB).
pub fn file_digest(path: &Path) -> Result<(String, u64)> {
    let mut f = std::fs::File::open(path).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1 << 16];
    let mut len = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| bad(format!("{}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        len += n as u64;
    }
    Ok((hex(ctx.finish().as_ref()), len))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where updates come from: the manifest's URL (its signature is at `<url>.sig`) and the
/// public keys it may be signed with (more than one while a key is being rotated).
#[derive(Clone, Debug)]
pub struct Feed {
    pub url: String,
    pub keys: Vec<String>,
}

/// A newer release, and the file that installs it here (None: nothing for this platform and
/// kind of install, so the user is pointed at `manifest.page`).
#[derive(Clone, Debug)]
pub struct Offer {
    pub manifest: Manifest,
    pub version: Version,
    pub asset: Option<Asset>,
}

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent(&format!("SwiftCloud-Updater/{}", env!("CARGO_PKG_VERSION")))
        .build()
}

fn get(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>> {
    let resp = agent.get(url).call().map_err(|e| match e {
        ureq::Error::Status(code, _) => Error::Http { status: code, body: String::new() },
        other => Error::Transport(other.to_string()),
    })?;
    let mut body = Vec::new();
    resp.into_reader().take(limit + 1).read_to_end(&mut body).map_err(|e| Error::Transport(e.to_string()))?;
    if body.len() as u64 > limit {
        return Err(bad("the update manifest is too large"));
    }
    Ok(body)
}

/// Asks the feed whether something newer than `current` is out. `format`: the kind of file
/// this install can use (`install::Install::format`); None asks only whether there is one.
pub fn check(agent: &ureq::Agent, feed: &Feed, current: &Version, format: Option<&str>) -> Result<Option<Offer>> {
    let json = get(agent, &feed.url, MAX_MANIFEST)?;
    let sig = get(agent, &format!("{}.sig", feed.url), MAX_SIGNATURE)?;
    let keys: Vec<&str> = feed.keys.iter().map(String::as_str).collect();
    let manifest = verify_manifest(&json, &String::from_utf8_lossy(&sig), &keys)?;
    Ok(offer(manifest, current, &platform(), format))
}

/// The offer `manifest` makes to a build at `current` on `platform`.
pub fn offer(manifest: Manifest, current: &Version, platform: &str, format: Option<&str>) -> Option<Offer> {
    let version = Version::parse(&manifest.version)?;
    if version <= *current {
        return None;
    }
    let asset = format.and_then(|f| manifest.asset(platform, f)).cloned();
    Some(Offer { manifest, version, asset })
}

/// Downloads `asset` into `dir` and checks it against the manifest. A file already there with
/// the right checksum (a download a previous run finished) is used as it is. `progress` gets
/// (bytes so far, total).
pub fn download(agent: &ureq::Agent, asset: &Asset, dir: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).map_err(|e| bad(format!("{}: {e}", dir.display())))?;
    let dest = dir.join(file_name(&asset.url));
    if dest.is_file() && file_digest(&dest).is_ok_and(|(h, n)| h.eq_ignore_ascii_case(&asset.sha256) && n == asset.size)
    {
        progress(asset.size, asset.size);
        return Ok(dest);
    }
    let partial = dest.with_extension("partial");
    let result = fetch_to(agent, asset, &partial, progress);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, &dest).map_err(|e| bad(format!("{}: {e}", dest.display())))?;
    Ok(dest)
}

fn fetch_to(agent: &ureq::Agent, asset: &Asset, to: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let resp = agent.get(&asset.url).call().map_err(|e| match e {
        ureq::Error::Status(code, _) => Error::Http { status: code, body: String::new() },
        other => Error::Transport(other.to_string()),
    })?;
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(to).map_err(|e| bad(format!("{}: {e}", to.display())))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| Error::Transport(e.to_string()))?;
        if n == 0 {
            break;
        }
        got += n as u64;
        if got > asset.size {
            return Err(bad("the update download is larger than announced"));
        }
        ctx.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| bad(format!("{}: {e}", to.display())))?;
        progress(got, asset.size);
    }
    out.sync_all().map_err(|e| bad(format!("{}: {e}", to.display())))?;
    if got != asset.size {
        return Err(Error::Transport(format!("the update download stopped at {got} of {} bytes", asset.size)));
    }
    if !hex(ctx.finish().as_ref()).eq_ignore_ascii_case(&asset.sha256) {
        return Err(bad("the update download doesn't match its checksum"));
    }
    Ok(())
}

/// The URL's last path segment, kept to a safe file name.
fn file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    let clean: String =
        last.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    let clean = clean.trim_start_matches('.').to_string();
    if clean.is_empty() {
        "update".into()
    } else {
        clean
    }
}

/// Builds a manifest for the files of one release (the release pipeline; `swiftcloud-cli
/// update-manifest`). `files`: (platform, format, local path, URL it will be served at).
pub fn manifest_for(
    version: &str,
    date: Option<String>,
    notes: Option<String>,
    page: Option<String>,
    files: &[(String, String, PathBuf, String)],
) -> Result<Manifest> {
    Version::parse(version).ok_or_else(|| bad(format!("{version:?} isn't a version")))?;
    let mut assets = Vec::new();
    for (platform, format, path, url) in files {
        let (sha256, size) = file_digest(path)?;
        assets.push(Asset { platform: platform.clone(), format: format.clone(), url: url.clone(), sha256, size });
    }
    Ok(Manifest { product: PRODUCT.into(), version: version.into(), date, notes, page, assets })
}
