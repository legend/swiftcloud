//! The release side of self-update (`swiftcloud_core::update`): the signing key, the signed
//! manifest of a release, and a live check of what the feed offers.

use std::path::{Path, PathBuf};

use swiftcloud_core::update::{self, Feed, Version};

/// A new release key: the private half into `path` (owner-only; never printed), the public
/// half printed for `update::TRUSTED_KEYS`.
pub fn keygen(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Err(format!("{} exists: a new key would orphan every install that trusts the old one", path.display()));
    }
    let (private, public) = update::generate_key().map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    write_private(path, &private)?;
    println!("private key: {} (keep it secret, back it up; CI reads it as SWIFTCLOUD_UPDATE_KEY)", path.display());
    println!("public key:  {public}");
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, key: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(key.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn write_private(path: &Path, key: &str) -> Result<(), String> {
    std::fs::write(path, key).map_err(|e| format!("{}: {e}", path.display()))
}

/// The signing key: SWIFTCLOUD_UPDATE_KEY (its contents, as CI has it), else the file.
fn signing_key(file: Option<&str>) -> Result<String, String> {
    if let Ok(k) = std::env::var("SWIFTCLOUD_UPDATE_KEY") {
        if !k.trim().is_empty() {
            return Ok(k.trim().to_string());
        }
    }
    let file = file.ok_or("no signing key: set SWIFTCLOUD_UPDATE_KEY or pass --key FILE")?;
    std::fs::read_to_string(file).map(|s| s.trim().to_string()).map_err(|e| format!("{file}: {e}"))
}

pub struct ManifestArgs {
    pub version: String,
    pub base_url: String,
    pub out: PathBuf,
    pub key_file: Option<String>,
    pub notes: Option<PathBuf>,
    pub page: Option<String>,
    pub date: Option<String>,
    /// `platform:format:path`.
    pub assets: Vec<String>,
}

/// `latest.json` + `latest.json.sig` for the release's files, which are served from
/// `base_url` under their own names.
pub fn manifest(a: ManifestArgs) -> Result<(), String> {
    let key = signing_key(a.key_file.as_deref())?;
    let public = update::public_key_of(&key).map_err(|e| e.to_string())?;
    if !update::TRUSTED_KEYS.contains(&public.as_str()) {
        return Err("this key isn't one the app trusts (update::TRUSTED_KEYS): installs would refuse the update".into());
    }
    let mut files = Vec::new();
    for spec in &a.assets {
        let mut parts = spec.splitn(3, ':');
        let (Some(platform), Some(format), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("--asset {spec}: expected platform:format:path"));
        };
        let path = PathBuf::from(path);
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(format!("--asset {spec}: no file name"))?;
        let url = format!("{}/{name}", a.base_url.trim_end_matches('/'));
        files.push((platform.to_string(), format.to_string(), path, url));
    }
    if files.is_empty() {
        return Err("no --asset given".into());
    }
    let notes =
        a.notes.map(|p| std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))).transpose()?;
    let m = update::manifest_for(&a.version, a.date, notes.map(|n| n.trim().to_string()), a.page, &files)
        .map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    let sig = update::sign_manifest(&json, &key).map_err(|e| e.to_string())?;
    // What the app will do with it.
    update::verify_manifest(&json, &sig, update::TRUSTED_KEYS).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    std::fs::write(a.out.join("latest.json"), &json).map_err(|e| e.to_string())?;
    std::fs::write(a.out.join("latest.json.sig"), sig).map_err(|e| e.to_string())?;
    println!("{} {}: {} file(s)", m.product, m.version, m.assets.len());
    for asset in &m.assets {
        println!("  {} {} {} bytes  {}", asset.platform, asset.format, asset.size, asset.url);
    }
    println!("wrote {}/latest.json and latest.json.sig", a.out.display());
    Ok(())
}

/// What the feed offers a build at `current` (read-only; downloads nothing).
pub fn check(feed: Option<String>, current: Option<String>, format: Option<String>) -> Result<(), String> {
    let feed = Feed {
        url: feed.unwrap_or_else(|| update::FEED_URL.to_string()),
        keys: update::TRUSTED_KEYS.iter().map(|k| k.to_string()).collect(),
    };
    let current = current.as_deref().unwrap_or("0.0.0");
    let current = Version::parse(current).ok_or(format!("{current:?} isn't a version"))?;
    match update::check(&update::agent(), &feed, &current, format.as_deref()).map_err(|e| e.to_string())? {
        None => println!("{} has nothing newer than {current}", feed.url),
        Some(o) => {
            println!("{} offers {} (signature good)", feed.url, o.version);
            for a in &o.manifest.assets {
                println!("  {} {} {} bytes", a.platform, a.format, a.size);
            }
            match (&o.asset, format) {
                (Some(a), _) => println!("for {} / {}: {}", update::platform(), a.format, a.url),
                (None, Some(f)) => {
                    println!("nothing for {} / {f}: the page is {:?}", update::platform(), o.manifest.page)
                }
                (None, None) => {}
            }
        }
    }
    Ok(())
}
