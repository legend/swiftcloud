//! A stand-in for the desktop's settings portal (`org.freedesktop.portal.Settings`), so the
//! light / dark following can be tested without a desktop session:
//!
//!   dbus-run-session -- sh -c 'cargo run --example fake_portal -- /tmp/scheme & swiftcloud …'
//!   echo dark  > /tmp/scheme    # 1 = dark
//!   echo light > /tmp/scheme    # 2 = light
//!
//! It answers `ReadOne` / `Read` for `org.freedesktop.appearance color-scheme` from the file
//! and emits `SettingChanged` when the file's content changes. Linux only.

#[cfg(target_os = "linux")]
mod portal {
    use std::path::PathBuf;
    use std::time::Duration;

    use zbus::zvariant::{OwnedValue, Value};

    pub struct Settings {
        pub file: PathBuf,
    }

    impl Settings {
        fn scheme(&self) -> u32 {
            match std::fs::read_to_string(&self.file).unwrap_or_default().trim() {
                "dark" => 1,
                "light" => 2,
                _ => 0,
            }
        }
    }

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Settings {
        fn read_one(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
            if namespace == "org.freedesktop.appearance" && key == "color-scheme" {
                Ok(OwnedValue::try_from(Value::from(self.scheme()))
                    .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?)
            } else {
                Err(zbus::fdo::Error::Failed("not set".into()))
            }
        }

        #[zbus(signal)]
        async fn setting_changed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            namespace: &str,
            key: &str,
            value: Value<'_>,
        ) -> zbus::Result<()>;
    }

    pub fn run(file: PathBuf) -> zbus::Result<()> {
        let conn = zbus::blocking::connection::Builder::session()?
            .serve_at("/org/freedesktop/portal/desktop", Settings { file: file.clone() })?
            .name("org.freedesktop.portal.Desktop")?
            .build()?;
        let iface = conn.object_server().interface::<_, Settings>("/org/freedesktop/portal/desktop")?;
        let mut last = iface.get().scheme();
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let now = iface.get().scheme();
            if now != last {
                last = now;
                let emitter = iface.signal_emitter().clone();
                zbus::block_on(Settings::setting_changed(
                    &emitter,
                    "org.freedesktop.appearance",
                    "color-scheme",
                    Value::from(now),
                ))?;
            }
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    {
        let file = std::env::args().nth(1).map(std::path::PathBuf::from).expect("usage: fake_portal FILE");
        if let Err(e) = portal::run(file) {
            eprintln!("fake_portal: {e}");
            std::process::exit(1);
        }
    }
}
