//! What kind of install is running, and how a downloaded update replaces it.
//!
//! Each kind swaps in a whole signed artifact and never edits a signed file in place:
//! - macOS: the new `.app` (unzipped with ditto, its signature checked: valid, same bundle id,
//!   same Team ID as the running one) is renamed over the old bundle. The bundle's code
//!   signature, and with it the Keychain and privacy grants keyed to its designated
//!   requirement, carry over because the identity is the same.
//! - Windows: the signed per-user installer runs silently (`/S /UPDATE`), waits for the app's
//!   exe to be free, installs over it and (`/RELAUNCH`) starts the new one.
//! - Linux: the AppImage, or the tarball's binary, is renamed over the old file (a running
//!   binary can be replaced by rename, not by writing into it).
//!
//! Installs that can't replace themselves (a package manager's, one macOS translocated, a
//! folder the user can't write) are `Manual`: the app tells the user and links the release.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::format;
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    /// macOS: the `.app` bundle the running binary is in.
    MacApp { bundle: PathBuf },
    /// Windows: the per-user NSIS install (`uninstall.exe` next to the exe).
    WindowsInstaller { dir: PathBuf },
    /// Linux: an AppImage (`$APPIMAGE`).
    AppImage { path: PathBuf },
    /// Linux: the tarball's `install.sh` layout under a prefix the user owns
    /// (`<prefix>/bin/swiftcloud`).
    Tarball { prefix: PathBuf },
    /// Can't replace itself; the sentence says why (shown with the link to the release).
    Manual { reason: String },
}

/// A downloaded update, unpacked and checked, waiting to be put in place (at quit, or now on
/// "Restart to Update").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ready {
    /// macOS: the new bundle.
    App(PathBuf),
    /// Windows: the installer.
    Installer(PathBuf),
    /// Linux: the new AppImage.
    AppImage(PathBuf),
    /// Linux: the unpacked tarball's folder (`install.sh`, `usr/`).
    Tarball(PathBuf),
}

fn err(what: impl Into<String>) -> Error {
    Error::Message(what.into())
}

impl Install {
    /// The running build's install.
    pub fn detect() -> Install {
        let Ok(exe) = std::env::current_exe() else {
            return Install::Manual { reason: "SwiftCloud couldn't find its own program file.".into() };
        };
        let exe = exe.canonicalize().unwrap_or(exe);
        let appimage = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from);
        Self::detect_from(std::env::consts::OS, &plain(exe), appimage.as_deref())
    }

    /// `detect` for a given OS, executable and `$APPIMAGE` (tests).
    pub fn detect_from(os: &str, exe: &Path, appimage: Option<&Path>) -> Install {
        let manual = |reason: &str| Install::Manual { reason: reason.into() };
        match os {
            "macos" => {
                let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) else {
                    return manual("This copy of SwiftCloud isn't an app bundle.");
                };
                // A quarantined app opened where it was downloaded runs from a random read-only
                // copy (App Translocation) until it is moved.
                if bundle.components().any(|c| c.as_os_str() == "AppTranslocation") {
                    return manual("Move SwiftCloud to your Applications folder to update it automatically.");
                }
                match bundle.parent() {
                    Some(parent) if writable(parent) => Install::MacApp { bundle: bundle.to_path_buf() },
                    _ => manual("SwiftCloud can't write to the folder it's in, so it can't update itself."),
                }
            }
            "windows" => match exe.parent() {
                Some(dir) if dir.join("uninstall.exe").is_file() && writable(dir) => {
                    Install::WindowsInstaller { dir: dir.to_path_buf() }
                }
                _ => manual("This copy of SwiftCloud wasn't set up by its installer."),
            },
            "linux" => {
                if let Some(path) = appimage.filter(|p| p.is_file()) {
                    return match path.parent() {
                        Some(dir) if writable(dir) => Install::AppImage { path: path.to_path_buf() },
                        _ => manual("SwiftCloud can't write to the folder its AppImage is in."),
                    };
                }
                let prefix = exe.parent().filter(|d| d.ends_with("bin")).and_then(Path::parent);
                match prefix {
                    // The .deb (and anything else under /usr) belongs to the package manager.
                    Some(p) if p.starts_with("/usr") && !p.starts_with("/usr/local") => {
                        manual("SwiftCloud was installed by your package manager: update it there.")
                    }
                    Some(p) if p.join("share/applications/swiftcloud.desktop").is_file() => {
                        if writable(&p.join("bin")) {
                            Install::Tarball { prefix: p.to_path_buf() }
                        } else {
                            manual("SwiftCloud was installed for all users: install the update the same way.")
                        }
                    }
                    _ => manual("This copy of SwiftCloud wasn't installed with its installer."),
                }
            }
            _ => manual("SwiftCloud can't update itself on this system."),
        }
    }

    /// The kind of file (`super::format`) that updates this install; None for `Manual`.
    pub fn format(&self) -> Option<&'static str> {
        match self {
            Install::MacApp { .. } => Some(format::APP_ZIP),
            Install::WindowsInstaller { .. } => Some(format::NSIS),
            Install::AppImage { .. } => Some(format::APPIMAGE),
            Install::Tarball { .. } => Some(format::TAR_GZ),
            Install::Manual { .. } => None,
        }
    }

    /// Unpacks and checks `downloaded` in `work` (a scratch folder of the app's caches).
    pub fn prepare(&self, downloaded: &Path, work: &Path) -> Result<Ready> {
        match self {
            Install::MacApp { bundle } => {
                let out = fresh_dir(work, "app")?;
                run(Command::new("/usr/bin/ditto").arg("-x").arg("-k").arg(downloaded).arg(&out), "unzip the update")?;
                let app = only_child(&out, |p| p.extension().is_some_and(|e| e == "app"))
                    .ok_or_else(|| err("the update has no app in it"))?;
                check_mac_signature(&app, bundle)?;
                Ok(Ready::App(app))
            }
            Install::WindowsInstaller { .. } => Ok(Ready::Installer(downloaded.to_path_buf())),
            Install::AppImage { .. } => Ok(Ready::AppImage(downloaded.to_path_buf())),
            Install::Tarball { .. } => {
                let out = fresh_dir(work, "tarball")?;
                run(Command::new("tar").arg("-xzf").arg(downloaded).arg("-C").arg(&out), "unpack the update")?;
                let root =
                    only_child(&out, |p| p.join("install.sh").is_file() && p.join("usr/bin/swiftcloud").is_file())
                        .ok_or_else(|| err("the update isn't a SwiftCloud tarball"))?;
                Ok(Ready::Tarball(root))
            }
            Install::Manual { reason } => Err(err(reason.clone())),
        }
    }

    /// Puts `ready` in place of this install. `relaunch`: start the new version once this
    /// process (`pid`) has exited, which the caller does right after.
    pub fn apply(&self, ready: &Ready, relaunch: bool, pid: u32) -> Result<()> {
        match (self, ready) {
            (Install::MacApp { bundle }, Ready::App(app)) => {
                swap_dir(bundle, app)?;
                if relaunch {
                    after_exit(pid, "exec /usr/bin/open \"$1\"", bundle)?;
                }
                Ok(())
            }
            (Install::WindowsInstaller { dir }, Ready::Installer(setup)) => {
                let mut c = Command::new(setup);
                c.arg("/S").arg("/UPDATE");
                if relaunch {
                    c.arg("/RELAUNCH");
                }
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    // NSIS reads /D= only last and unquoted, spaces and all.
                    c.raw_arg(format!("/D={}", dir.display()));
                    // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: it outlives the app.
                    c.creation_flags(0x0000_0008 | 0x0000_0200);
                }
                #[cfg(not(windows))]
                let _ = dir;
                c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                c.spawn().map_err(|e| err(format!("couldn't start the installer: {e}")))?;
                Ok(())
            }
            (Install::AppImage { path }, Ready::AppImage(new)) => {
                replace_file(path, new)?;
                if relaunch {
                    after_exit(pid, "exec \"$1\" >/dev/null 2>&1", path)?;
                }
                Ok(())
            }
            (Install::Tarball { prefix }, Ready::Tarball(root)) => {
                let bin = prefix.join("bin/swiftcloud");
                replace_file(&bin, &root.join("usr/bin/swiftcloud"))?;
                // The rest (icons, the .desktop file, the scheme handler) as a fresh install
                // would; the binary it copies is the new one already in place.
                let status = Command::new("/bin/sh")
                    .arg(root.join("install.sh"))
                    .env("PREFIX", prefix)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                if !status.is_ok_and(|s| s.success()) {
                    crate::diag!("[update] install.sh didn't finish; the new binary is in place");
                }
                if relaunch {
                    after_exit(pid, "exec \"$1\" >/dev/null 2>&1", &bin)?;
                }
                Ok(())
            }
            _ => Err(err("the update doesn't fit this install")),
        }
    }
}

/// Windows' canonical paths are verbatim (`\\\\?\\C:\\…`). The installer would record that as the
/// place it installed to, for the uninstaller and the next update to find.
fn plain(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else { return path };
    match (s.strip_prefix(r"\\?\UNC\"), s.strip_prefix(r"\\?\")) {
        (Some(share), _) => PathBuf::from(format!(r"\\{share}")),
        (None, Some(rest)) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// Can files be created in `dir` (the real test: permissions, read-only volumes, ACLs)?
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".swiftcloud-update-probe-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn fresh_dir(work: &Path, name: &str) -> Result<PathBuf> {
    let dir = work.join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    Ok(dir)
}

fn only_child(dir: &Path, pick: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut found = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| pick(p));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

fn run(c: &mut Command, what: &str) -> Result<String> {
    let out = c.stdin(Stdio::null()).output().map_err(|e| err(format!("couldn't {what}: {e}")))?;
    let text = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    if out.status.success() {
        Ok(text)
    } else {
        Err(err(format!("couldn't {what}: {}", text.trim())))
    }
}

/// `Identifier=` and `TeamIdentifier=` of a signed bundle (None: not signed).
fn mac_identity(app: &Path) -> Option<(String, Option<String>)> {
    let text =
        run(Command::new("/usr/bin/codesign").arg("-dv").arg("--verbose=2").arg(app), "read a signature").ok()?;
    let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_string());
    let id = field("Identifier=")?;
    let team = field("TeamIdentifier=").filter(|t| t != "not set");
    Some((id, team))
}

/// The new bundle's signature is intact (every file it seals is unchanged) and from the same
/// developer as the running app's: same bundle id, same Team ID when the running one has one.
fn check_mac_signature(new: &Path, current: &Path) -> Result<()> {
    run(
        Command::new("/usr/bin/codesign").arg("--verify").arg("--deep").arg("--strict").arg(new),
        "verify the update's signature",
    )
    .map_err(|_| err("the update's code signature isn't valid"))?;
    let Some((cur_id, cur_team)) = mac_identity(current) else { return Ok(()) };
    let (new_id, new_team) = mac_identity(new).ok_or_else(|| err("the update isn't signed"))?;
    if new_id != cur_id {
        return Err(err(format!("the update is a different app ({new_id})")));
    }
    if cur_team.is_some() && new_team != cur_team {
        return Err(err("the update is signed by a different developer"));
    }
    Ok(())
}

/// Replaces the directory `current` with `new`: next to it first (same volume, so the swap is
/// two renames), then the old one out of the way and removed. A failed swap puts it back.
pub(crate) fn swap_dir(current: &Path, new: &Path) -> Result<()> {
    let parent = current.parent().ok_or_else(|| err("the app has no folder"))?;
    let name = current.file_name().ok_or_else(|| err("the app has no name"))?.to_string_lossy().into_owned();
    if !new.is_dir() {
        return Err(err("the unpacked update is gone"));
    }
    let incoming = parent.join(format!(".{name}.incoming"));
    let outgoing = parent.join(format!(".{name}.outgoing"));
    for leftover in [&incoming, &outgoing] {
        if leftover.exists() {
            std::fs::remove_dir_all(leftover).map_err(|e| err(format!("{}: {e}", leftover.display())))?;
        }
    }
    if std::fs::rename(new, &incoming).is_err() {
        // Another volume: copy, keeping symlinks, permissions and extended attributes.
        let copy = if cfg!(target_os = "macos") {
            Command::new("/usr/bin/ditto").arg(new).arg(&incoming).status()
        } else {
            Command::new("cp").arg("-a").arg(new).arg(&incoming).status()
        };
        if !copy.is_ok_and(|s| s.success()) {
            let _ = std::fs::remove_dir_all(&incoming);
            return Err(err(format!("couldn't copy the update to {}", parent.display())));
        }
    }
    std::fs::rename(current, &outgoing).map_err(|e| err(format!("couldn't move the old app aside: {e}")))?;
    if let Err(e) = std::fs::rename(&incoming, current) {
        let _ = std::fs::rename(&outgoing, current);
        return Err(err(format!("couldn't put the update in place: {e}")));
    }
    if let Err(e) = std::fs::remove_dir_all(&outgoing) {
        crate::diag!("[update] the old app stays at {}: {e}", outgoing.display());
    }
    Ok(())
}

/// Replaces the file `current` with a copy of `new`, executable. A rename: the running
/// binary keeps its old inode until it exits.
pub(crate) fn replace_file(current: &Path, new: &Path) -> Result<()> {
    let parent = current.parent().ok_or_else(|| err("the program has no folder"))?;
    let name = current.file_name().ok_or_else(|| err("the program has no name"))?.to_string_lossy().into_owned();
    let incoming = parent.join(format!(".{name}.incoming"));
    std::fs::copy(new, &incoming).map_err(|e| err(format!("couldn't copy the update: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&incoming, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&incoming, current).map_err(|e| {
        let _ = std::fs::remove_file(&incoming);
        err(format!("couldn't put the update in place: {e}"))
    })
}

/// Runs `script` (`$1` = `path`) once process `pid` is gone: the relaunch, which must wait
/// for the old process to let go of the single-instance port.
fn after_exit(pid: u32, script: &str, path: &Path) -> Result<()> {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; {script}"))
        .arg("sh")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| err(format!("couldn't schedule the relaunch: {e}")))
}

#[cfg(test)]
#[test]
fn a_verbatim_path_is_made_plain() {
    let p = |s: &str| plain(PathBuf::from(s)).to_string_lossy().into_owned();
    assert_eq!(p(r"\\?\C:\Users\A B\SwiftCloud\swiftcloud.exe"), r"C:\Users\A B\SwiftCloud\swiftcloud.exe");
    assert_eq!(p(r"\\?\UNC\server\share\x.exe"), r"\\server\share\x.exe");
    for same in [r"C:\x.exe", "/usr/bin/x", r"\\?\Volume{1}\x.exe"] {
        assert_eq!(p(same), same);
    }
}
