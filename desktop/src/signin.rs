//! The browser sign-in's way back into the window.
//!
//! "Continue with SoundCloud" opens the broker's authorize URL in the browser. When the
//! user approves, the broker's page hands `swiftcloud://oauth/callback?state=…&code=…`
//! to the operating system (`server/nativecloud-auth/server.py`, the same page the Mac
//! app uses). The OS runs the registered handler (`swiftcloud %u`, see
//! `packaging/linux/swiftcloud.desktop`), which is a second process: it forwards the
//! URL to the running window over a Unix socket and exits (`forward`).
//!
//! The socket lives in the user's runtime directory (`$XDG_RUNTIME_DIR`, else the temp
//! dir) with mode 0600, so only this user's processes can reach it; the URL is only
//! acted on when its `state` matches the sign-in in progress (`OfficialSession`), and
//! the code is useless without the PKCE verifier that never leaves the window.
//! `SWIFTCLOUD_CALLBACK_SOCKET` overrides the path (parallel test windows).
//!
//! macOS has no second process: the bundled app (`packaging/macos/`) is sent the link as an
//! Apple event, which `url_scheme.rs` hands to the same handler. Where no URL scheme handler
//! is registered (a bare binary, a portable build), the sign-in sheet takes the pasted
//! `swiftcloud://…` link instead.
//!
//! The same socket makes the app a single instance (NativeCloudApp.init): a second launch
//! sends the line `activate` instead of a URL and exits, and the first window raises itself.
//! `--second-instance` skips that, like `-NCDebugSecondInstance`.
//!
//! Nothing here logs a URL: it carries a one-time code.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Where the running window listens (a Unix socket; Windows uses `tcp`'s port file).
#[cfg(unix)]
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("SWIFTCLOUD_CALLBACK_SOCKET").filter(|p| !p.is_empty()) {
        return p.into();
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|p| !p.is_empty()).map(PathBuf::from);
    match dir {
        Some(dir) => dir.join("swiftcloud-callback.sock"),
        None => {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            std::env::temp_dir().join(format!("swiftcloud-{user}-callback.sock"))
        }
    }
}

/// Is `url` the broker's hand-over to the app?
pub fn is_callback(url: &str) -> bool {
    url.starts_with(swiftcloud_core::auth::APP_CALLBACK)
}

/// What a second process says to the running window, one line per connection.
const ACTIVATE: &str = "activate";

/// What a line sent to the socket asks for.
#[derive(Debug, PartialEq, Eq)]
enum Message {
    /// A sign-in callback URL.
    Callback(String),
    /// Raise the window (a second launch).
    Activate,
    /// Anything else is refused.
    Unknown,
}

fn classify(line: &str) -> Message {
    let line = line.trim();
    if line == ACTIVATE {
        Message::Activate
    } else if is_callback(line) || crate::applinks::is_open_link(line) {
        Message::Callback(line.to_string())
    } else {
        Message::Unknown
    }
}

/// Open `url` in the user's browser (`SWIFTCLOUD_OPEN` names another command: tests).
pub fn open_browser(url: &str) -> Result<(), String> {
    let program = std::env::var("SWIFTCLOUD_OPEN").ok().filter(|p| !p.is_empty());
    if let Some(program) = program {
        return Command::new(&program)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{program}: {e}"));
    }
    #[cfg(windows)]
    {
        // `explorer <url>` would hand the link to the default browser, but a long link
        // (the authorize URL is ~300 chars) overruns the argument's path limit and
        // Explorer opens the default folder (Documents) instead. The shell itself takes
        // a link of any length, and knows the default browser.
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide: Vec<u16> = url.encode_utf16().chain([0]).collect();
        let opened = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL) };
        // A value of 32 or less is the shell's error (SE_ERR_*); a handle otherwise.
        if opened.0 as isize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW: {}", opened.0 as isize))
        }
    }
    #[cfg(not(windows))]
    {
        // `open` (macOS) / `xdg-open` (Linux) hand a link to the default browser; no
        // shell is involved, so the `&` in a query string can't be misread.
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        Command::new(program)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{program}: {e}"))
    }
}

/// System Settings > Privacy & Security > Files & Folders: where macOS lists the app with a
/// switch per browser once it has refused a browser's data ("data from other apps", which
/// never prompts; see `swiftcloud_core::browser`). The anchor form works from macOS 13 on, including
/// with the newer Settings app.
pub const FILES_AND_FOLDERS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

pub fn open_privacy_settings() -> Result<(), String> {
    open_browser(FILES_AND_FOLDERS_URL)
}

#[cfg(unix)]
mod sock {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    /// Start listening; `on_url` gets each callback URL and `on_activate` each second launch
    /// (from the listener's thread).
    pub fn listen(
        on_url: impl Fn(String) + Send + 'static,
        on_activate: impl Fn() + Send + 'static,
    ) -> Result<(), String> {
        let path = socket_path();
        // A socket somebody answers on belongs to another window: leave it alone.
        if UnixStream::connect(&path).is_ok() {
            return Err("another window already listens for sign-in callbacks".into());
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("swiftcloud-callback".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    let mut line = String::new();
                    // One short line per connection; anything longer is not ours.
                    let mut reader = BufReader::new(std::io::Read::take(&conn, 8192));
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let mut conn = &conn;
                    match classify(&line) {
                        Message::Callback(url) => {
                            on_url(url);
                            let _ = conn.write_all(b"ok\n");
                        }
                        Message::Activate => {
                            on_activate();
                            let _ = conn.write_all(b"ok\n");
                        }
                        Message::Unknown => {
                            let _ = conn.write_all(b"not a sign-in callback\n");
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Hand `url` to the running window.
    pub fn forward(url: &str) -> Result<(), String> {
        if !is_callback(url) && !crate::applinks::is_open_link(url) {
            return Err("not a swiftcloud://oauth/callback or swiftcloud://open link".into());
        }
        send(url)
    }

    /// Ask the running window to come to the front (Ok: there is one).
    pub fn activate() -> Result<(), String> {
        send(ACTIVATE)
    }

    fn send(line: &str) -> Result<(), String> {
        let path = socket_path();
        let mut conn = UnixStream::connect(&path).map_err(|_| "SwiftCloud isn't running".to_string())?;
        conn.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
        let mut answer = String::new();
        BufReader::new(conn).read_line(&mut answer).map_err(|e| e.to_string())?;
        if answer.trim() == "ok" {
            Ok(())
        } else {
            Err(answer.trim().to_string())
        }
    }

    /// Remove our socket file (the window is closing).
    pub fn cleanup() {
        let _ = std::fs::remove_file(socket_path());
    }
}

/// Where there are no Unix sockets (Windows) the same hand-over runs over loopback TCP: the
/// window listens on `127.0.0.1` at a free port and writes `<port> <key>` to a file in the
/// user's local app data (`%LOCALAPPDATA%`, readable by this user only); the second process
/// reads it and sends `<key> <url>`. Another user's process can reach the port but not the
/// key. Compiled on every system so the tests run everywhere, used where `sock` isn't.
#[cfg(any(not(unix), test))]
mod tcp {
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    use std::time::Duration;

    use super::*;

    /// Where the running window says how to reach it (`SWIFTCLOUD_CALLBACK_SOCKET` names another file).
    fn port_file() -> PathBuf {
        if let Some(p) = std::env::var_os("SWIFTCLOUD_CALLBACK_SOCKET").filter(|p| !p.is_empty()) {
            return p.into();
        }
        crate::storage::caches_root().join("callback.port")
    }

    fn read_port_file() -> Option<(u16, String)> {
        let text = std::fs::read_to_string(port_file()).ok()?;
        let (port, key) = text.trim().split_once(' ')?;
        Some((port.parse().ok()?, key.to_string()))
    }

    fn connect(port: u16) -> std::io::Result<TcpStream> {
        let conn = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_secs(2))?;
        conn.set_read_timeout(Some(Duration::from_secs(5)))?;
        conn.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(conn)
    }

    /// As `sock::listen`: `on_url` gets each callback URL and `on_activate` each second launch.
    pub fn listen(
        on_url: impl Fn(String) + Send + 'static,
        on_activate: impl Fn() + Send + 'static,
    ) -> Result<(), String> {
        // A window somebody answers on belongs to another window: leave it alone.
        if read_port_file().is_some_and(|(port, _)| connect(port).is_ok()) {
            return Err("another window already listens for sign-in callbacks".into());
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        // The key is the PKCE generator's randomness: unguessable, never shown.
        let key = swiftcloud_core::auth::Pkce::new().verifier;
        let file = port_file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&file, format!("{port} {key}")).map_err(|e| format!("{}: {e}", file.display()))?;
        std::thread::Builder::new()
            .name("swiftcloud-callback".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut line = String::new();
                    // One short line per connection; anything longer is not ours.
                    let mut reader = BufReader::new(std::io::Read::take(&conn, 8192));
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let mut conn = &conn;
                    let (sent_key, rest) = line.trim().split_once(' ').unwrap_or(("", ""));
                    if sent_key != key {
                        let _ = conn.write_all(b"not allowed\n");
                        continue;
                    }
                    match classify(rest) {
                        Message::Callback(url) => {
                            on_url(url);
                            let _ = conn.write_all(b"ok\n");
                        }
                        Message::Activate => {
                            on_activate();
                            let _ = conn.write_all(b"ok\n");
                        }
                        Message::Unknown => {
                            let _ = conn.write_all(b"not a sign-in callback\n");
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn forward(url: &str) -> Result<(), String> {
        if !is_callback(url) && !crate::applinks::is_open_link(url) {
            return Err("not a swiftcloud://oauth/callback or swiftcloud://open link".into());
        }
        send(url)
    }

    /// Ask the running window to come to the front (Ok: there is one).
    pub fn activate() -> Result<(), String> {
        send(ACTIVATE)
    }

    fn send(line: &str) -> Result<(), String> {
        let (port, key) = read_port_file().ok_or_else(|| "SwiftCloud isn't running".to_string())?;
        let mut conn = connect(port).map_err(|_| "SwiftCloud isn't running".to_string())?;
        conn.write_all(format!("{key} {line}\n").as_bytes()).map_err(|e| e.to_string())?;
        let mut answer = String::new();
        BufReader::new(conn).read_line(&mut answer).map_err(|e| e.to_string())?;
        if answer.trim() == "ok" {
            Ok(())
        } else {
            Err(answer.trim().to_string())
        }
    }

    pub fn cleanup() {
        let _ = std::fs::remove_file(port_file());
    }
}

#[cfg(unix)]
pub use sock::{activate, cleanup, forward, listen};
#[cfg(not(unix))]
pub use tcp::{activate, cleanup, forward, listen};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_brokers_hand_over_is_a_callback() {
        assert!(is_callback("swiftcloud://oauth/callback?state=nc.x&code=y"));
        assert!(!is_callback("https://example.com/"));
        assert!(!is_callback("swiftcloud://other"));
    }

    /// The loopback fallback (Windows' way) end to end, on whatever system the tests run.
    #[test]
    fn a_link_reaches_the_listener_over_loopback_tcp_with_the_right_key_only() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("swiftcloud-signin-tcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cb.port");
        // (The other test sets the same variable for its own socket: serialise.)
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("SWIFTCLOUD_CALLBACK_SOCKET", &file);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let (atx, arx) = std::sync::mpsc::channel();
        let atx = std::sync::Mutex::new(atx);
        tcp::listen(move |url| tx.lock().unwrap().send(url).unwrap(), move || atx.lock().unwrap().send(()).unwrap())
            .unwrap();
        assert!(tcp::listen(|_| {}, || {}).is_err(), "a second window leaves the first one's port alone");
        let link = "swiftcloud://oauth/callback?state=nc.abc&code=c0de";
        tcp::forward(link).unwrap();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), link);
        assert!(tcp::forward("https://example.com/").is_err());
        // A second launch raises the window over the same channel.
        tcp::activate().unwrap();
        arx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        // Without the key nothing gets through, and a wrong kind of line is refused.
        let text = std::fs::read_to_string(&file).unwrap();
        let (port, key) = text.trim().split_once(' ').unwrap();
        for line in [format!("wrong-key {link}\n"), format!("{key} https://evil.example/\n"), "nonsense\n".into()] {
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
            c.write_all(line.as_bytes()).unwrap();
            let mut reply = String::new();
            c.read_to_string(&mut reply).unwrap();
            assert!(reply.starts_with("not "), "{reply}");
        }
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err());
        tcp::cleanup();
        assert!(tcp::forward(link).is_err(), "no file, not running");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Both tests point `SWIFTCLOUD_CALLBACK_SOCKET` somewhere of their own.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn lines_are_told_apart() {
        assert_eq!(classify("activate\n"), Message::Activate);
        assert_eq!(classify("  activate  "), Message::Activate);
        let url = "swiftcloud://oauth/callback?state=s&code=c";
        assert_eq!(classify(url), Message::Callback(url.into()));
        assert_eq!(classify("https://evil.example/"), Message::Unknown);
        assert_eq!(classify("ACTIVATE now"), Message::Unknown);
        assert_eq!(classify(""), Message::Unknown);
    }

    #[cfg(unix)]
    #[test]
    fn a_forwarded_link_reaches_the_listener() {
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("swiftcloud-signin-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("SWIFTCLOUD_CALLBACK_SOCKET", dir.join("cb.sock"));
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let (atx, arx) = std::sync::mpsc::channel();
        let atx = std::sync::Mutex::new(atx);
        listen(move |url| tx.lock().unwrap().send(url).unwrap(), move || atx.lock().unwrap().send(()).unwrap())
            .unwrap();
        let link = "swiftcloud://oauth/callback?state=nc.abc&code=c0de";
        forward(link).unwrap();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), link);
        // Anything else is refused, on either side.
        assert!(forward("https://example.com/").is_err());
        {
            use std::io::Read;
            let mut c = std::os::unix::net::UnixStream::connect(socket_path()).unwrap();
            c.write_all(b"https://evil.example/\n").unwrap();
            let mut reply = String::new();
            c.read_to_string(&mut reply).unwrap();
            assert!(reply.starts_with("not a sign-in callback"));
        }
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err());
        // A second launch asks for the window; it is not a sign-in.
        activate().unwrap();
        assert!(arx.recv_timeout(std::time::Duration::from_secs(5)).is_ok());
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        // The socket is private to this user.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(socket_path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        cleanup();
        let _ = std::fs::remove_dir_all(dir);
    }
}
