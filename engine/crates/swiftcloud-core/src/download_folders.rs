//! The downloads folder on disk (CoreKit `Offline/DownloadFolders.swift`):
//!
//! ```text
//! <root>/Files/<trackID>/audio.m4a                     one copy per track
//! <root>/Liked Tracks/0001 Artist - Title.m4a          → link to the file in Files
//! <root>/Playlists/<name>/0001 Artist - Title.m4a      → link to the file in Files
//! ```
//!
//! A track that's liked and in three playlists is stored once; the browsable folders hold
//! links to it. The layout and the names are the Mac app's, so either app can use a folder
//! the other filled. Audio under `Files` is never deleted here: only folders made of the
//! links this module builds are.
//!
//! Two kinds of link ([`LinkKind`]):
//!
//! - **Symlinks** (macOS, Linux): relative, so moving the whole root keeps them valid. A
//!   symlink is recognisably a link, so "a folder of nothing but symlinks" is ours.
//! - **Hard links** (Windows, where symlinks need a privilege): a second name for the same
//!   file, same volume, no rights needed, and still one copy of the audio on disk. A hard
//!   link is an ordinary file, so each folder built from them gets a hidden [`MARKER`] file
//!   listing the names, and only listed files count as ours; a folder where the user put
//!   anything else is theirs. Removing a hard link only removes a name: the data goes when
//!   the last name does, which is why the folders are rebuilt after a download is removed
//!   and why a move removes the old folders. Where the volume takes no hard links (FAT,
//!   exFAT, some network shares) the browsable folders are not built (logged once): the
//!   audio is never copied into them.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const FILES: &str = "Files";
pub const LIKES: &str = "Liked Tracks";
pub const PLAYLISTS: &str = "Playlists";

/// Hidden file in a folder of hard links: the names of the links this module made there.
pub const MARKER: &str = ".swiftcloud-links";

/// Audio file names a track folder can hold, in lookup order (`audio.bin` only in
/// the Mac app's `localFileURL`; the startup check ignores it like Swift does).
pub const AUDIO_NAMES: [&str; 3] = ["audio.m4a", "audio.mp3", "audio.ogg"];

/// How the browsable folders point at the audio under `Files`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Symlink,
    HardLink,
}

impl LinkKind {
    /// What this platform uses.
    pub const NATIVE: LinkKind = if cfg!(windows) { LinkKind::HardLink } else { LinkKind::Symlink };
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub track_id: i64,
    pub artist: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct Folder {
    /// Path relative to the root, e.g. "Liked Tracks" or "Playlists/hits".
    pub path: String,
    pub entries: Vec<Entry>,
}

/// Moves downloads from the original layout (`<root>/<id>/…`) into `<root>/Files`.
pub fn migrate_legacy_layout(root: &Path) {
    let files = root.join(FILES);
    let _ = std::fs::create_dir_all(&files);
    let Ok(items) = std::fs::read_dir(root) else { return };
    for item in items.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
            let dst = files.join(&name);
            if !dst.exists() {
                let _ = std::fs::rename(item.path(), dst);
            }
        }
    }
}

/// The playable file inside a track's folder.
pub fn audio_file(dir: &Path) -> Option<PathBuf> {
    AUDIO_NAMES.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

/// Rebuilds the browsable folders with this platform's kind of link. Each folder is built
/// beside the old one and then swapped in, so a half-built folder is never left behind.
pub fn rebuild(root: &Path, folders: &[Folder]) {
    rebuild_with(root, folders, LinkKind::NATIVE, &|file, link| std::fs::hard_link(file, link));
}

/// [`rebuild`] with the kind of link chosen and the hard-link call replaceable (tests).
fn rebuild_with(root: &Path, folders: &[Folder], kind: LinkKind, hard_link: &dyn Fn(&Path, &Path) -> io::Result<()>) {
    let files = root.join(FILES);
    let playlists = root.join(PLAYLISTS);
    if kind == LinkKind::HardLink && !hard_links_work(root, &files, folders, hard_link) {
        return;
    }
    let mut keep: HashSet<String> = HashSet::new();
    for folder in folders {
        let dir = root.join(&folder.path);
        let depth = folder.path.split('/').filter(|s| !s.is_empty()).count();
        let up = "../".repeat(depth);
        let (Some(parent), Some(leaf)) = (dir.parent(), dir.file_name()) else { continue };
        let tmp = parent.join(format!(".{}.building", leaf.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        let mut used: HashSet<String> = HashSet::new();
        let mut made: Vec<String> = Vec::new();
        for (i, e) in folder.entries.iter().enumerate() {
            let Some(file) = audio_file(&files.join(e.track_id.to_string())) else { continue };
            let mut name = format!("{:04} {}", i + 1, sanitize(&format!("{} - {}", e.artist, e.title)));
            if used.contains(&name.to_lowercase()) {
                name.push_str(&format!(" [{}]", e.track_id));
            }
            used.insert(name.to_lowercase());
            let ext = file.extension().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            let link_name = format!("{name}.{ext}");
            let link = tmp.join(&link_name);
            let made_it = match kind {
                LinkKind::Symlink => {
                    let file_name = file.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                    symlink(&format!("{up}{FILES}/{}/{file_name}", e.track_id), &link).is_ok()
                }
                LinkKind::HardLink => hard_link(&file, &link).is_ok(),
            };
            if made_it {
                made.push(link_name);
            }
        }
        if kind == LinkKind::HardLink && !made.is_empty() {
            let _ = std::fs::write(tmp.join(MARKER), made.join("\n"));
        }
        // Swap: the old folder steps aside first, so the name is missing only between
        // two renames (not for a whole delete).
        let old = parent.join(format!(".{}.old", leaf.to_string_lossy()));
        remove_any(&old);
        let _ = std::fs::rename(&dir, &old);
        if !made.is_empty() {
            let _ = std::fs::create_dir_all(parent);
            let _ = std::fs::rename(&tmp, &dir);
            keep.insert(folder.path.clone());
        } else {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        remove_any(&old);
    }
    // Playlists that are gone (or have nothing downloaded) lose their folder. Only
    // folders made of our links are removed here; audio lives under Files and is never
    // touched (a hard link's name goes, the file stays under Files).
    if let Ok(items) = std::fs::read_dir(&playlists) {
        for item in items.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if !keep.contains(&format!("{PLAYLISTS}/{name}")) {
                drop_links(&item.path());
            }
        }
    }
    if !keep.contains(LIKES) {
        drop_links(&root.join(LIKES));
    }
}

/// Whether the volume takes hard links, found by making one to the first audio file the
/// folders need (named plainly, so a bad title can't be the reason it fails). When it
/// doesn't, says so once and returns false: the folders are then left alone, and nothing
/// is copied instead. True when there is nothing to link.
fn hard_links_work(
    root: &Path,
    files: &Path,
    folders: &[Folder],
    hard_link: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> bool {
    let Some(file) =
        folders.iter().flat_map(|f| &f.entries).find_map(|e| audio_file(&files.join(e.track_id.to_string())))
    else {
        return true;
    };
    let probe = root.join(".swiftcloud-link-probe");
    remove_any(&probe);
    let result = hard_link(&file, &probe);
    remove_any(&probe);
    match result {
        Ok(()) => true,
        Err(e) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "[folders] hard links aren't available under {}: {e}. Liked Tracks and Playlists folders are \
                     not built (the audio stays under Files; nothing is copied)",
                    root.display()
                );
            }
            false
        }
    }
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &str, _link: &Path) -> io::Result<()> {
    // Windows symlinks need a privilege: the folders use hard links there (`LinkKind`).
    Err(io::Error::new(io::ErrorKind::Unsupported, "symlinks"))
}

fn remove_any(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// The names a folder's [`MARKER`] lists (none without one).
fn listed(dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(dir.join(MARKER)).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default()
}

/// A folder holding nothing but links this module made (symlinks, or the hard links its
/// marker lists), or missing: safe to delete.
pub fn link_folder(dir: &Path) -> bool {
    let Ok(items) = std::fs::read_dir(dir) else { return true };
    let ours = listed(dir);
    items.flatten().all(|e| match e.file_type() {
        Ok(t) if t.is_symlink() => true,
        Ok(t) if t.is_file() => {
            let name = e.file_name().to_string_lossy().into_owned();
            name == MARKER || ours.contains(&name)
        }
        _ => false,
    })
}

/// Removes `dir` when it is made of our links only; otherwise just the hard links it lists
/// (they hold the audio on disk, so they must not outlive a download), leaving what the
/// user put there.
fn drop_links(dir: &Path) {
    if link_folder(dir) {
        remove_any(dir);
    } else {
        release_hard_links(dir);
    }
}

/// Removes the hard links the markers in `dir` and below list, the markers, and the folders
/// that end up empty. Files the markers don't list stay.
fn release_hard_links(dir: &Path) {
    let Ok(items) = std::fs::read_dir(dir) else { return };
    let ours = listed(dir);
    for e in items.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        match e.file_type() {
            Ok(t) if t.is_dir() => release_hard_links(&e.path()),
            Ok(t) if t.is_file() && (name == MARKER || ours.contains(&name)) => {
                let _ = std::fs::remove_file(e.path());
            }
            _ => {}
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// A file name from "Artist - Title": no path separators, no surrounding dots or
/// spaces, at most 120 characters. On Windows also without the characters its file names
/// can't hold (replaced by look-alikes, like ':').
pub fn sanitize(s: &str) -> String {
    sanitize_for(s, cfg!(windows))
}

fn sanitize_for(s: &str, windows: bool) -> String {
    let mut out = s.replace('/', "\u{2215}").replace(':', "\u{A789}");
    if windows {
        out = out
            .chars()
            .map(|c| match c {
                '\\' => '\u{29F5}',
                '*' => '\u{2217}',
                '?' => '\u{FF1F}',
                '"' => '\u{2033}',
                '<' => '\u{2039}',
                '>' => '\u{203A}',
                '|' => '\u{2223}',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
    }
    let trim = |s: &str| s.trim_matches(|c: char| c.is_whitespace() || c == '.').to_string();
    let mut out: String = trim(&out).chars().take(120).collect();
    if windows {
        // Cutting at 120 can leave a trailing space or dot, which Windows drops or refuses;
        // and the device names (CON, NUL, COM1…) can't be file or folder names at all.
        out = trim(&out);
        let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.ends_with(|c: char| ('1'..='9').contains(&c)));
        if device {
            out.push('_');
        }
    }
    if out.is_empty() {
        "Untitled".into()
    } else {
        out
    }
}

/// Moves every downloaded file to a new root. Same volume: renames (instant).
/// Another volume: copies everything first, and deletes the originals only once
/// every copy is in place, so a failure part-way never loses a download.
pub fn relocate(old: &Path, new: &Path, progress: &dyn Fn(f64)) -> io::Result<()> {
    let old_files = old.join(FILES);
    let new_files = new.join(FILES);
    std::fs::create_dir_all(&new_files)?;
    let mut items: Vec<String> = match std::fs::read_dir(&old_files) {
        Ok(rd) => rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
        Err(_) => Vec::new(),
    };
    items.sort();
    let total = items.len().max(1) as f64;
    let mut cross_device = false;
    for (i, name) in items.iter().enumerate() {
        let dst = new_files.join(name);
        if dst.exists() {
            remove_any(&dst);
        }
        match std::fs::rename(old_files.join(name), &dst) {
            Ok(()) => progress((i + 1) as f64 / total),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices && i == 0 => {
                cross_device = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    if cross_device {
        let mut copied: Vec<PathBuf> = Vec::new();
        for (i, name) in items.iter().enumerate() {
            let dst = new_files.join(name);
            if dst.exists() {
                remove_any(&dst);
            }
            if let Err(e) = copy_tree(&old_files.join(name), &dst) {
                for c in &copied {
                    remove_any(c);
                }
                remove_any(&dst);
                return Err(e);
            }
            copied.push(dst);
            progress(0.95 * (i + 1) as f64 / total);
        }
        for name in &items {
            remove_any(&old_files.join(name));
        }
        progress(1.0);
    }
    // The old browsable folders are links only; the new ones are rebuilt after. Hard links
    // are names of the very files that just moved (or were copied and deleted): they must
    // go too, or the old place keeps a second copy of every download.
    let _ = std::fs::remove_dir(&old_files);
    for name in [LIKES, PLAYLISTS] {
        drop_link_tree(&old.join(name));
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)?.flatten() {
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

/// Removes a tree of our links (folders, symlinks, listed hard links); with anything of the
/// user's in it, only the hard links it lists.
fn drop_link_tree(dir: &Path) {
    if all_link_tree(dir) {
        remove_any(dir);
    } else {
        release_hard_links(dir);
    }
}

/// Directories and our links only (no other regular file anywhere below).
fn all_link_tree(dir: &Path) -> bool {
    let Ok(items) = std::fs::read_dir(dir) else { return true };
    let ours = listed(dir);
    items.flatten().all(|e| match e.file_type() {
        Ok(t) if t.is_symlink() => true,
        Ok(t) if t.is_dir() => all_link_tree(&e.path()),
        Ok(t) if t.is_file() => {
            let name = e.file_name().to_string_lossy().into_owned();
            name == MARKER || ours.contains(&name)
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("swiftcloud-folders-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn download(root: &Path, id: i64, ext: &str) {
        let dir = root.join(FILES).join(id.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("audio.{ext}")), format!("track {id}")).unwrap();
    }

    fn entry(id: i64, title: &str) -> Entry {
        Entry { track_id: id, artist: "Art".into(), title: title.into() }
    }

    fn hard(file: &Path, link: &Path) -> io::Result<()> {
        std::fs::hard_link(file, link)
    }

    /// Links to the file (the file's own name counts).
    #[cfg(unix)]
    fn names_of(p: &Path) -> u64 {
        std::os::unix::fs::MetadataExt::nlink(&std::fs::metadata(p).unwrap())
    }

    /// Every regular file under `dir`, with its length.
    fn files_under(dir: &Path) -> Vec<(PathBuf, u64)> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                out.extend(files_under(&path));
            } else {
                out.push((path.clone(), std::fs::metadata(&path).map_or(0, |m| m.len())));
            }
        }
        out
    }

    #[test]
    fn sanitizes_like_the_mac_app() {
        assert_eq!(sanitize(" a/b: c. "), "a\u{2215}b\u{A789} c");
        assert_eq!(sanitize("..."), "Untitled");
        assert_eq!(sanitize(&"x".repeat(200)).chars().count(), 120);
    }

    #[test]
    fn windows_names_avoid_what_windows_refuses() {
        // The Mac rules stay; the rest of Windows' forbidden characters get look-alikes.
        assert_eq!(sanitize_for("a*b?c\"d<e>f|g\\h", false), "a*b?c\"d<e>f|g\\h");
        let w = sanitize_for("a*b?c\"d<e>f|g\\h/i:j\tk", true);
        assert!(!w.contains(['*', '?', '"', '<', '>', '|', '\\', '/', ':', '\t']), "{w}");
        assert_eq!(w.chars().count(), 21);
        // Reserved device names get a suffix (a playlist called "con" or "COM1").
        assert_eq!(sanitize_for("CON", true), "CON_");
        assert_eq!(sanitize_for("com1", true), "com1_");
        assert_eq!(sanitize_for("lpt9.txt", true), "lpt9.txt_");
        assert_eq!(sanitize_for("CONSOLE", true), "CONSOLE");
        assert_eq!(sanitize_for("COM0", true), "COM0");
        assert_eq!(sanitize_for("CON", false), "CON");
        // Cutting at 120 characters must not leave a trailing space.
        assert_eq!(sanitize_for(&format!("{} y", "x".repeat(119)), true), "x".repeat(119));
        assert_eq!(sanitize_for(" * ", true), "∗");
    }

    #[cfg(unix)]
    #[test]
    fn rebuilds_symlink_folders_and_keeps_audio() {
        let root = scratch("rebuild");
        download(&root, 1, "m4a");
        download(&root, 2, "mp3");
        let e = entry;
        let folders = vec![
            Folder { path: LIKES.into(), entries: vec![e(2, "Two"), e(1, "One"), e(3, "Not downloaded")] },
            Folder { path: format!("{PLAYLISTS}/mix"), entries: vec![e(1, "Same"), e(2, "same")] },
            Folder { path: format!("{PLAYLISTS}/empty"), entries: vec![e(3, "x")] },
        ];
        rebuild_with(&root, &folders, LinkKind::Symlink, &hard);
        let likes = root.join(LIKES);
        assert_eq!(std::fs::read_to_string(likes.join("0001 Art - Two.mp3")).unwrap(), "track 2");
        assert_eq!(std::fs::read_to_string(likes.join("0002 Art - One.m4a")).unwrap(), "track 1");
        let target = std::fs::read_link(likes.join("0001 Art - Two.mp3")).unwrap();
        assert_eq!(target, Path::new("../Files/2/audio.mp3"));
        assert!(!likes.join(MARKER).exists(), "symlink folders stay as the Mac app makes them");
        let mix = root.join(PLAYLISTS).join("mix");
        assert!(mix.join("0001 Art - Same.m4a").exists());
        assert!(mix.join("0002 Art - same.mp3").exists());
        assert!(!root.join(PLAYLISTS).join("empty").exists());
        // Gone from the sources: symlink folders go, audio stays.
        rebuild_with(&root, &[], LinkKind::Symlink, &hard);
        assert!(!likes.exists() && !mix.exists());
        assert!(root.join(FILES).join("1").join("audio.m4a").exists());
        // A folder with a real file in it is the user's: never removed.
        std::fs::create_dir_all(root.join(PLAYLISTS).join("mine")).unwrap();
        std::fs::write(root.join(PLAYLISTS).join("mine").join("notes.txt"), "keep").unwrap();
        rebuild_with(&root, &[], LinkKind::Symlink, &hard);
        assert!(root.join(PLAYLISTS).join("mine").join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hard_link_folders_share_the_audio_and_never_copy_it() {
        let root = scratch("hard");
        download(&root, 1, "m4a");
        download(&root, 2, "mp3");
        let folders = vec![
            Folder { path: LIKES.into(), entries: vec![entry(2, "Two"), entry(1, "One"), entry(3, "Not downloaded")] },
            Folder { path: format!("{PLAYLISTS}/mix"), entries: vec![entry(1, "Same"), entry(2, "same")] },
            Folder { path: format!("{PLAYLISTS}/empty"), entries: vec![entry(3, "x")] },
        ];
        rebuild_with(&root, &folders, LinkKind::HardLink, &hard);
        let likes = root.join(LIKES);
        let mix = root.join(PLAYLISTS).join("mix");
        assert_eq!(std::fs::read_to_string(likes.join("0001 Art - Two.mp3")).unwrap(), "track 2");
        assert_eq!(std::fs::read_to_string(likes.join("0002 Art - One.m4a")).unwrap(), "track 1");
        assert!(mix.join("0001 Art - Same.m4a").exists() && mix.join("0002 Art - same.mp3").exists());
        assert!(!root.join(PLAYLISTS).join("empty").exists());
        // The marker lists exactly the links.
        assert_eq!(listed(&likes), ["0001 Art - Two.mp3", "0002 Art - One.m4a"].map(String::from).into());
        // Same files, not copies: track 1 has its own name, Liked Tracks' and the playlist's.
        #[cfg(unix)]
        {
            assert_eq!(names_of(&root.join(FILES).join("1").join("audio.m4a")), 3);
            assert_eq!(names_of(&root.join(FILES).join("2").join("audio.mp3")), 3);
        }
        // Rebuilding again changes nothing about that (no stale or doubled links).
        rebuild_with(&root, &folders, LinkKind::HardLink, &hard);
        #[cfg(unix)]
        assert_eq!(names_of(&root.join(FILES).join("1").join("audio.m4a")), 3);
        assert!(link_folder(&likes) && link_folder(&mix));
        // Gone from the sources: the folders go, the audio stays, and only its own name is left.
        rebuild_with(&root, &[], LinkKind::HardLink, &hard);
        assert!(!likes.exists() && !mix.exists());
        assert_eq!(std::fs::read_to_string(root.join(FILES).join("1").join("audio.m4a")).unwrap(), "track 1");
        #[cfg(unix)]
        assert_eq!(names_of(&root.join(FILES).join("1").join("audio.m4a")), 1);
        assert_eq!(files_under(&root).len(), 2, "{:?}", files_under(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hard_link_folders_never_take_the_users_files() {
        let root = scratch("hard-user");
        download(&root, 1, "m4a");
        let folders = vec![Folder { path: format!("{PLAYLISTS}/mix"), entries: vec![entry(1, "One")] }];
        rebuild_with(&root, &folders, LinkKind::HardLink, &hard);
        let mix = root.join(PLAYLISTS).join("mix");
        std::fs::write(mix.join("notes.txt"), "keep").unwrap();
        assert!(!link_folder(&mix), "a folder with the user's file in it isn't ours");
        // The playlist went away: its links go (they would keep the audio alive), the note stays.
        rebuild_with(&root, &[], LinkKind::HardLink, &hard);
        assert_eq!(std::fs::read_to_string(mix.join("notes.txt")).unwrap(), "keep");
        assert!(!mix.join("0001 Art - One.m4a").exists() && !mix.join(MARKER).exists());
        #[cfg(unix)]
        assert_eq!(names_of(&root.join(FILES).join("1").join("audio.m4a")), 1);
        // A folder the user made with files that look like ours but no marker is theirs.
        let own = root.join(PLAYLISTS).join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("0001 Art - One.m4a"), "mine").unwrap();
        rebuild_with(&root, &[], LinkKind::HardLink, &hard);
        assert_eq!(std::fs::read_to_string(own.join("0001 Art - One.m4a")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn without_hard_links_nothing_is_built_and_nothing_copied() {
        let root = scratch("nolinks");
        download(&root, 1, "m4a");
        let folders = vec![Folder { path: LIKES.into(), entries: vec![entry(1, "One")] }];
        let unsupported = |_: &Path, _: &Path| -> io::Result<()> { Err(io::Error::from(io::ErrorKind::Unsupported)) };
        rebuild_with(&root, &folders, LinkKind::HardLink, &unsupported);
        assert!(!root.join(LIKES).exists(), "no folder, no copy of the audio");
        assert_eq!(files_under(&root).len(), 1, "{:?}", files_under(&root));
        assert!(!root.join(".swiftcloud-link-probe").exists());
        // Folders built earlier are left alone while it fails.
        rebuild_with(&root, &folders, LinkKind::HardLink, &hard);
        assert!(root.join(LIKES).join("0001 Art - One.m4a").exists());
        rebuild_with(&root, &folders, LinkKind::HardLink, &unsupported);
        assert!(root.join(LIKES).join("0001 Art - One.m4a").exists());
        // Nothing to link is not a failure.
        rebuild_with(&root, &[], LinkKind::HardLink, &hard);
        assert!(!root.join(LIKES).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_name_the_volume_refuses_skips_that_track_only() {
        let root = scratch("badname");
        download(&root, 1, "m4a");
        download(&root, 2, "m4a");
        let folders = vec![Folder { path: LIKES.into(), entries: vec![entry(1, "refused"), entry(2, "good")] }];
        let picky = |file: &Path, link: &Path| -> io::Result<()> {
            if link.file_name().is_some_and(|n| n.to_string_lossy().contains("refused")) {
                Err(io::Error::from(io::ErrorKind::InvalidInput))
            } else {
                std::fs::hard_link(file, link)
            }
        };
        rebuild_with(&root, &folders, LinkKind::HardLink, &picky);
        let likes = root.join(LIKES);
        assert!(!likes.join("0001 Art - refused.m4a").exists());
        assert!(likes.join("0002 Art - good.m4a").exists());
        assert_eq!(listed(&likes), ["0002 Art - good.m4a".to_string()].into());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relocates_and_migrates() {
        let old = scratch("old");
        let new = scratch("new").join("Downloads");
        // Legacy layout: <root>/<id>/audio.m4a.
        std::fs::create_dir_all(old.join("42")).unwrap();
        std::fs::write(old.join("42").join("audio.m4a"), b"x").unwrap();
        migrate_legacy_layout(&old);
        assert!(old.join(FILES).join("42").join("audio.m4a").exists());
        let steps = std::sync::Mutex::new(Vec::new());
        relocate(&old, &new, &|p| steps.lock().unwrap().push(p)).unwrap();
        assert!(new.join(FILES).join("42").join("audio.m4a").exists());
        assert!(!old.join(FILES).exists());
        assert_eq!(*steps.lock().unwrap(), vec![1.0]);
        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(new.parent().unwrap());
    }

    #[test]
    fn a_move_leaves_no_hard_links_behind() {
        let old = scratch("move-old");
        let new = scratch("move-new").join("Downloads");
        download(&old, 7, "m4a");
        let folders = vec![
            Folder { path: LIKES.into(), entries: vec![entry(7, "Seven")] },
            Folder { path: format!("{PLAYLISTS}/mix"), entries: vec![entry(7, "Seven")] },
        ];
        rebuild_with(&old, &folders, LinkKind::HardLink, &hard);
        std::fs::write(old.join(PLAYLISTS).join("mix").join("notes.txt"), "keep").unwrap();
        relocate(&old, &new, &|_| {}).unwrap();
        // One copy of the audio, in the new place.
        assert_eq!(std::fs::read_to_string(new.join(FILES).join("7").join("audio.m4a")).unwrap(), "track 7");
        #[cfg(unix)]
        assert_eq!(names_of(&new.join(FILES).join("7").join("audio.m4a")), 1, "no second name left in the old root");
        // The old browsable folders are gone, except the user's note.
        assert!(!old.join(LIKES).exists());
        let left: Vec<_> =
            files_under(&old).into_iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(left, vec!["notes.txt".to_string()]);
        // Rebuilt at the new root, the folders link to the new copy.
        rebuild_with(&new, &folders, LinkKind::HardLink, &hard);
        #[cfg(unix)]
        assert_eq!(names_of(&new.join(FILES).join("7").join("audio.m4a")), 3);
        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(new.parent().unwrap());
    }
}
