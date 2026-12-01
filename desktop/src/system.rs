//! Small things the desktop asks of the operating system: reveal a folder in the file
//! manager, ask for a folder. Each runs the platform's own tool as a child process
//! (`open -R` / `osascript`, `xdg-open` / `zenity` / `kdialog`, `explorer` / PowerShell),
//! so there is nothing to link and nothing Apple-only to compile elsewhere.
//!
//! Tests point `SWIFTCLOUD_OPEN` at a command for "reveal" (the same variable `signin::
//! open_browser` uses) and `SWIFTCLOUD_PICK_FOLDER` at one that prints a folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use swiftcloud_core::track_edit::AUDIO;

/// What the folder chooser answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Folder(PathBuf),
    Cancelled,
    /// No chooser on this machine (the window asks for the path itself).
    Unavailable,
}

/// Show `path` in the file manager (Finder and Explorer select it; elsewhere its folder
/// opens, since `xdg-open` on a file would play it). A path that isn't there (an unplugged
/// drive) opens the nearest folder that is.
pub fn show_in_folder(path: &Path) -> Result<(), String> {
    let target = std::iter::successors(Some(path), |p| p.parent()).find(|p| p.exists()).unwrap_or(path);
    let env = std::env::var("SWIFTCLOUD_OPEN").ok().filter(|p| !p.is_empty());
    let (program, args) = reveal_command(target, env);
    let mut command = Command::new(&program);
    #[cfg(windows)]
    if args.len() == 1 && args[0].starts_with("/select,") {
        // Explorer wants `/select,"C:\a b\c.mp3"` as one argument, quotes included; Rust's own
        // quoting would wrap the whole thing and Explorer would open the Documents folder.
        std::os::windows::process::CommandExt::raw_arg(&mut command, &args[0]);
    } else {
        command.args(&args);
    }
    #[cfg(not(windows))]
    command.args(&args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{program}: {e}"))
}

/// The program and arguments that reveal `target`: `env` (a test's stand-in) or the
/// platform's own (`open -R`, `explorer /select,`, `xdg-open` on the folder).
fn reveal_command(target: &Path, env: Option<String>) -> (String, Vec<String>) {
    match env {
        Some(p) => (p, vec![target.display().to_string()]),
        None if cfg!(target_os = "macos") => ("open".into(), vec!["-R".into(), target.display().to_string()]),
        None if cfg!(windows) => ("explorer".into(), vec![format!("/select,\"{}\"", target.display())]),
        None => {
            let folder = if target.is_file() { target.parent().unwrap_or(target) } else { target };
            ("xdg-open".into(), vec![folder.display().to_string()])
        }
    }
}

/// Put `text` on the system clipboard (`NSPasteboard.general.setString`). Tests (and a
/// machine without a clipboard) point `SWIFTCLOUD_CLIPBOARD_FILE` at a file that receives it.
pub fn copy_text(text: &str) -> Result<(), String> {
    if let Some(file) = std::env::var_os("SWIFTCLOUD_CLIPBOARD_FILE").filter(|f| !f.is_empty()) {
        return std::fs::write(&file, text).map_err(|e| format!("{}: {e}", Path::new(&file).display()));
    }
    // One clipboard for the whole run: on X11 the owner serves the text until another app
    // takes over, so it must outlive the call.
    static CLIPBOARD: std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>> = std::sync::OnceLock::new();
    let mut held = CLIPBOARD.get_or_init(Default::default).lock().map_err(|_| "clipboard busy".to_string())?;
    if held.is_none() {
        *held = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    let clipboard = held.as_mut().ok_or("no clipboard")?;
    clipboard.set_text(text).map_err(|e| e.to_string())
}

/// Ask for a folder. Blocks until the dialog closes: call it off the UI thread.
/// `prompt` is the dialog's message; `start` the folder it opens in.
pub fn pick_folder(prompt: &str, start: &Path) -> Picked {
    if let Some(cmd) = std::env::var("SWIFTCLOUD_PICK_FOLDER").ok().filter(|c| !c.is_empty()) {
        return parse_picked(Command::new(cmd).stdin(Stdio::null()).stderr(Stdio::null()).output());
    }
    choose(platform_choosers(prompt, start))
}

/// Ask for a picture file (`Picked::Folder` holds its path), like `pick_folder`.
pub fn pick_picture(prompt: &str, start: &Path) -> Picked {
    if let Some(cmd) = std::env::var("SWIFTCLOUD_PICK_PICTURE").ok().filter(|c| !c.is_empty()) {
        return parse_picked(Command::new(cmd).stdin(Stdio::null()).stderr(Stdio::null()).output());
    }
    choose(picture_choosers(prompt, start))
}

/// Ask for a sound file, like `pick_picture`.
pub fn pick_audio(prompt: &str, start: &Path) -> Picked {
    if let Some(cmd) = std::env::var("SWIFTCLOUD_PICK_AUDIO").ok().filter(|c| !c.is_empty()) {
        return parse_picked(Command::new(cmd).stdin(Stdio::null()).stderr(Stdio::null()).output());
    }
    choose(audio_choosers(prompt, start))
}

fn choose(choosers: Vec<Command>) -> Picked {
    for mut command in choosers {
        let answer = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
        if matches!(&answer, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            continue; // that tool isn't installed: try the next
        }
        let picked = parse_picked(answer);
        if picked != Picked::Unavailable {
            return picked;
        }
    }
    Picked::Unavailable
}

#[cfg(target_os = "macos")]
fn platform_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "POSIX path of (choose folder with prompt \"{}\" default location POSIX file \"{}\")",
        esc(prompt),
        esc(&start.display().to_string())
    );
    let mut c = Command::new("osascript");
    c.args(["-e", &script]);
    vec![c]
}

#[cfg(target_os = "macos")]
fn picture_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    file_choosers(prompt, start, &["public.png", "public.jpeg", "org.webmproject.webp"])
}

/// Extensions: the systems disagree on the types' names.
#[cfg(target_os = "macos")]
fn audio_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    file_choosers(prompt, start, &AUDIO)
}

#[cfg(target_os = "macos")]
fn file_choosers(prompt: &str, start: &Path, types: &[&str]) -> Vec<Command> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "POSIX path of (choose file with prompt \"{}\" of type {{\"{}\"}} default location POSIX file \"{}\")",
        esc(prompt),
        types.join("\", \""),
        esc(&start.display().to_string())
    );
    let mut c = Command::new("osascript");
    c.args(["-e", &script]);
    vec![c]
}

#[cfg(windows)]
fn picture_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    file_choosers(prompt, start, "Pictures", &["png", "jpg", "jpeg", "webp"])
}

#[cfg(windows)]
fn audio_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    file_choosers(prompt, start, "Audio", &AUDIO)
}

#[cfg(windows)]
fn file_choosers(prompt: &str, start: &Path, name: &str, types: &[&str]) -> Vec<Command> {
    use std::os::windows::process::CommandExt as _;
    let esc = |s: &str| s.replace('\'', "''");
    // The answer is written as UTF-8: a path in the console's code page would lose letters.
    let script = format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; \
         $d.Title = '{}'; $d.Filter = '{name}|{}'; $d.InitialDirectory = '{}'; \
         if ($d.ShowDialog() -eq 'OK') {{ $d.FileName }} else {{ exit 1 }}",
        esc(prompt),
        types.iter().map(|t| format!("*.{t}")).collect::<Vec<_>>().join(";"),
        esc(&start.display().to_string())
    );
    let mut c = Command::new("powershell");
    c.args(["-NoProfile", "-Command", &script]);
    // CREATE_NO_WINDOW.
    c.creation_flags(0x0800_0000);
    vec![c]
}

#[cfg(not(any(target_os = "macos", windows)))]
fn picture_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    file_choosers(prompt, start, "Pictures", &["png", "jpg", "jpeg", "webp"], "image/png image/jpeg image/webp")
}

#[cfg(not(any(target_os = "macos", windows)))]
fn audio_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    let types = AUDIO.map(|t| format!("*.{t}")).join(" ");
    file_choosers(prompt, start, "Audio", &AUDIO, &format!("Audio ({types})"))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn file_choosers(prompt: &str, start: &Path, name: &str, types: &[&str], kde: &str) -> Vec<Command> {
    let dir = format!("{}/", start.display().to_string().trim_end_matches('/'));
    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--title", prompt, "--filename", &dir]);
    let globs: Vec<String> = types.iter().map(|t| format!("*.{t} *.{}", t.to_uppercase())).collect();
    zenity.arg(format!("--file-filter={name} | {}", globs.join(" ")));
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--getopenfilename", &dir, kde, "--title", prompt]);
    vec![zenity, kdialog]
}

/// The Explorer-style file dialog stands in for a folder chooser: `FolderBrowserDialog` is
/// the old tree view, and `powershell` draws a console unless it is told not to.
#[cfg(windows)]
fn platform_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    use std::os::windows::process::CommandExt as _;
    let esc = |s: &str| s.replace('\'', "''");
    // A file dialog picks folders when the name box holds a placeholder: choosing a
    // directory answers either the directory itself or the placeholder inside it.
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; \
         $d.Title = '{}'; $d.FileName = 'Choose this folder'; $d.ValidateNames = $false; \
         $d.CheckFileExists = $false; $d.CheckPathExists = $true; $d.InitialDirectory = '{}'; \
         if ($d.ShowDialog() -eq 'OK') {{ $p = $d.FileName; if ([IO.Directory]::Exists($p)) {{ $p }} \
         else {{ [IO.Path]::GetDirectoryName($p) }} }} else {{ exit 1 }}",
        esc(prompt),
        esc(&start.display().to_string())
    );
    let mut c = Command::new("powershell");
    c.args(["-NoProfile", "-Command", &script]);
    // CREATE_NO_WINDOW.
    c.creation_flags(0x0800_0000);
    vec![c]
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_choosers(prompt: &str, start: &Path) -> Vec<Command> {
    let dir = format!("{}/", start.display().to_string().trim_end_matches('/'));
    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--directory", "--title", prompt, "--filename", &dir]);
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--getexistingdirectory", &dir, "--title", prompt]);
    vec![zenity, kdialog]
}

/// A chooser's answer: its output is the folder (one line, a trailing slash allowed);
/// exit code 1 is the cancel button; anything else means the tool didn't work.
fn parse_picked(answer: std::io::Result<Output>) -> Picked {
    let Ok(out) = answer else { return Picked::Unavailable };
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().next().unwrap_or("").trim();
        let path = if line.len() > 1 { line.trim_end_matches(['/', '\\']) } else { line };
        return if path.is_empty() { Picked::Cancelled } else { Picked::Folder(PathBuf::from(path)) };
    }
    match out.status.code() {
        Some(1) => Picked::Cancelled,
        _ => Picked::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn output(code: i32, stdout: &str) -> std::io::Result<Output> {
        use std::os::unix::process::ExitStatusExt;
        Ok(Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: vec![],
        })
    }

    #[test]
    fn copy_text_reaches_the_clipboard_file_a_test_points_at() {
        let file = std::env::temp_dir().join(format!("swiftcloud-clip-{}.txt", std::process::id()));
        std::env::set_var("SWIFTCLOUD_CLIPBOARD_FILE", &file);
        copy_text("https://soundcloud.com/a/b").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "https://soundcloud.com/a/b");
        copy_text("42").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "42", "each copy replaces the last");
        std::env::remove_var("SWIFTCLOUD_CLIPBOARD_FILE");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn revealing_a_file_opens_its_folder_unless_the_platform_can_select_it() {
        let dir = std::env::temp_dir().join(format!("swiftcloud-reveal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.mp3");
        std::fs::write(&file, b"x").unwrap();
        let (program, args) = reveal_command(&file, None);
        if cfg!(target_os = "macos") {
            assert_eq!((program.as_str(), args), ("open", vec!["-R".to_string(), file.display().to_string()]));
        } else if cfg!(windows) {
            assert_eq!(program, "explorer");
            assert_eq!(args, vec![format!("/select,\"{}\"", file.display())]);
        } else {
            assert_eq!((program.as_str(), args), ("xdg-open", vec![dir.display().to_string()]));
        }
        // A folder is opened as it is, and a test's command gets the path untouched.
        assert_eq!(reveal_command(&dir, Some("true".into())), ("true".to_string(), vec![dir.display().to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_choosers_answer_is_a_folder_a_cancel_or_nothing() {
        assert_eq!(parse_picked(output(0, "/Volumes/Music/\n")), Picked::Folder("/Volumes/Music".into()));
        assert_eq!(parse_picked(output(0, "/\n")), Picked::Folder("/".into()));
        assert_eq!(parse_picked(output(0, "\n")), Picked::Cancelled);
        assert_eq!(parse_picked(output(1, "")), Picked::Cancelled, "the cancel button");
        assert_eq!(parse_picked(output(127, "")), Picked::Unavailable);
        let missing = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(parse_picked(missing), Picked::Unavailable);
    }
}
