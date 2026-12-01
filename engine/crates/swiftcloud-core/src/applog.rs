//! The app's log file: what `diag!` says, kept where a person can find it (Help › Show Log
//! File) when something went wrong weeks into using the app — an app started from the Dock,
//! the Start menu or a launcher has no terminal to read stderr in.
//!
//! One file per run, `swiftcloud.log`; the previous run's is kept as `swiftcloud.previous.log`
//! (the run that went wrong is often the one before the restart). A run's file stops growing
//! at [`MAX_BYTES`], so a loop that logs can't fill the disk. Lines carry the UTC time of day.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Where a run stops writing (it says so on its last line).
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
const FILE: &str = "swiftcloud.log";
const PREVIOUS: &str = "swiftcloud.previous.log";

struct Sink {
    file: std::fs::File,
    path: PathBuf,
    written: u64,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// Start this run's log in `dir` (made when missing), the last run's kept beside it. Until
/// this is called — tests, the CLI, check runs — `diag!` goes to stderr only.
pub fn to_file(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE);
    if path.exists() {
        let _ = std::fs::rename(&path, dir.join(PREVIOUS));
    }
    let file = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&path)?;
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sink { file, path: path.clone(), written: 0 });
    Ok(path)
}

/// This run's log file, if one is open.
pub fn path() -> Option<PathBuf> {
    SINK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.path.clone())
}

/// One line into the file (the `diag!` macro's other half). Errors are ignored like stderr's.
pub fn line(text: &str) {
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sink) = guard.as_mut() else { return };
    if sink.written >= MAX_BYTES {
        return;
    }
    let stamped = format!("{} {text}\n", time_of_day());
    sink.written += stamped.len() as u64;
    let _ = sink.file.write_all(stamped.as_bytes());
    if sink.written >= MAX_BYTES {
        let _ = sink.file.write_all(b"(the log stops here: this run wrote its limit)\n");
    }
}

/// `HH:MM:SS` in UTC.
fn time_of_day() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let day = secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, day % 3600 / 60, day % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run's lines land in the file and the run before is kept beside it.
    #[test]
    fn a_run_writes_its_file_and_keeps_the_last_one() {
        let dir = std::env::temp_dir().join(format!("swiftcloud-applog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "the run before\n").unwrap();
        let path = to_file(&dir).unwrap();
        line("hello from this run");
        let now = std::fs::read_to_string(&path).unwrap();
        // Other tests' lines may land here meanwhile.
        assert!(now.lines().any(|l| l.ends_with(" hello from this run")), "{now}");
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS)).unwrap(), "the run before\n");
        assert_eq!(super::path().as_deref(), Some(path.as_path()));
        // Stop writing there: other tests' diag! lines don't belong in it.
        *SINK.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
