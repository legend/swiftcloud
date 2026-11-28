//! The packaging files agree with each other and with the code: the same URL scheme, app
//! identity and icon everywhere. They are read from the source tree (`include_str!`), so the
//! check runs on every host, though only one platform installs each file.

use crate::nowinfo::APP_ID;

const NSIS: &str = include_str!("../packaging/windows/installer.nsi");
const REGISTER_PS1: &str = include_str!("../packaging/windows/register-url-scheme.ps1");
const PACKAGE_PS1: &str = include_str!("../../scripts/package-windows.ps1");
const PLIST: &str = include_str!("../packaging/macos/Info.plist");
const BUNDLE_SH: &str = include_str!("../packaging/macos/bundle.sh");
const DESKTOP: &str = include_str!("../packaging/linux/swiftcloud.desktop");
const PACKAGE_LINUX: &str = include_str!("../../scripts/package-linux.sh");
const WINDOWS_YML: &str = include_str!("../../.github/workflows/windows.yml");
const LINUX_YML: &str = include_str!("../../.github/workflows/linux.yml");
const CARGO: &str = include_str!("../Cargo.toml");

/// The value of `key` in a `.desktop` file.
fn desktop(key: &str) -> Option<&'static str> {
    DESKTOP.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

/// The `<string>` after `<key>name</key>` in the plist.
fn plist(key: &str) -> Option<&'static str> {
    let rest = PLIST.split(&format!("<key>{key}</key>")).nth(1)?;
    let rest = rest.split("<string>").nth(1)?;
    rest.split("</string>").next()
}

fn png_header(data: &[u8]) -> (u32, u32) {
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    (u32::from_be_bytes(data[16..20].try_into().unwrap()), u32::from_be_bytes(data[20..24].try_into().unwrap()))
}

#[test]
fn every_platform_registers_the_same_url_scheme() {
    assert!(PLIST.contains("<string>swiftcloud</string>"));
    assert_eq!(desktop("MimeType"), Some("x-scheme-handler/swiftcloud;"));
    assert!(NSIS.contains(r#"!define SCHEME "swiftcloud""#));
    assert!(REGISTER_PS1.contains(r"HKCU:\Software\Classes\swiftcloud"));
    // The installer's open command is the script's: the exe and the link.
    assert!(NSIS.contains(r#"'"$INSTDIR\swiftcloud.exe" "%1"'"#));
    assert!(REGISTER_PS1.contains(r#"`"$Exe`" `"%1`""#));
}

#[test]
fn the_windows_installer_matches_the_code() {
    assert!(
        NSIS.contains(&format!(r#"!define APP_ID "{APP_ID}""#)),
        "smtc.rs and the installer agree on the AppUserModelID"
    );
    for part in [
        "RequestExecutionLevel user",
        "$SMPROGRAMS\\${NAME}.lnk",
        "UninstallString",
        r"Software\Classes\${SCHEME}\shell\open\command",
        "Software\\Classes\\AppUserModelId\\${APP_ID}",
    ] {
        assert!(NSIS.contains(part), "{part}");
    }
    // Everything it installs is removed again, and nothing of the user's data is named.
    for file in
        ["swiftcloud.exe", "swiftcloud.ico", "register-url-scheme.ps1", "LICENSE-SF-Pro.txt", "LICENSE-Lucide.txt"]
    {
        assert!(NSIS.contains(&format!("Delete \"$INSTDIR\\{file}\"")), "{file} is uninstalled");
    }
    assert!(NSIS.contains("sf-symbols"), "the SF Symbol renders are installed and removed");
    assert!(!NSIS.contains("RMDir /r"), "the uninstaller removes only its own files");
    assert!(NSIS.contains("DeleteRegKey HKCU \"Software\\Classes\\${SCHEME}\""));
    // The build script passes what the installer requires.
    assert!(PACKAGE_PS1.contains("/DVERSION="));
    assert!(PACKAGE_PS1.contains("installer.nsi"));
    assert!(WINDOWS_YML.contains("scripts/package-windows.ps1"));
    assert!(WINDOWS_YML.contains("SwiftCloud-*-setup.exe"));
}

#[test]
fn the_mac_bundle_is_complete() {
    for (key, value) in [
        ("CFBundleExecutable", "swiftcloud"),
        ("CFBundleIdentifier", "app.swiftcloud.SwiftCloud"),
        ("CFBundleIconFile", "SwiftCloud"),
        ("CFBundlePackageType", "APPL"),
        ("LSApplicationCategoryType", "public.app-category.music"),
        ("NSPrincipalClass", "NSApplication"),
        ("CFBundleShortVersionString", "@VERSION@"),
        ("CFBundleVersion", "@VERSION@"),
    ] {
        assert_eq!(plist(key), Some(value), "{key}");
    }
    assert!(PLIST.contains("<key>NSHighResolutionCapable</key>\n\t<true/>"));
    // The script puts every file the plist names where it says, and fills in the version.
    assert!(BUNDLE_SH.contains("Contents/Resources/SwiftCloud.icns"));
    assert!(BUNDLE_SH.contains("Contents/MacOS/swiftcloud"));
    assert!(BUNDLE_SH.contains("s/@VERSION@/$version/g"));
    // No Apple events are sent to other apps, so no usage description is declared.
    assert!(!PLIST.contains("<key>NSAppleEventsUsageDescription</key>"));
    // A refused browser folder (macOS 27 "data from other apps") gets macOS's own notice
    // instead of a silent refusal, and the bundle is signed with a certificate when there is
    // one, so the Files & Folders switch survives rebuilds.
    assert!(PLIST.contains("<key>NSAppDataAccessNotify</key>\n\t<true/>"));
    assert!(plist("NSSystemPolicyAppDataDetailedUsageDescription").is_some_and(|s| !s.is_empty()));
    assert!(BUNDLE_SH.contains(r#""Apple Development: "#));
    assert!(BUNDLE_SH.contains(r#"--sign "${identity:--}""#), "falls back to ad hoc");
}

#[test]
fn linux_files_match() {
    assert_eq!(desktop("Exec"), Some("swiftcloud %U"));
    assert_eq!(desktop("Icon"), Some("swiftcloud"));
    assert_eq!(desktop("StartupWMClass"), Some("swiftcloud"), "main.rs sets this WM_CLASS / app_id");
    assert!(PACKAGE_LINUX.contains("install -m755 \"$PKG/install.sh\""));
    assert!(LINUX_YML.contains("desktop-file-validate"));
    assert!(LINUX_YML.contains("build/linux/*.tar.gz"));
}

#[test]
fn the_icon_files_are_what_they_claim() {
    let icns = include_bytes!("../packaging/macos/SwiftCloud.icns");
    assert_eq!(&icns[..4], b"icns");
    assert_eq!(u32::from_be_bytes(icns[4..8].try_into().unwrap()) as usize, icns.len());
    // The first entry is the 16 px PNG; the sizes run up to 1024.
    assert_eq!(&icns[8..12], b"icp4");
    assert_eq!(png_header(&icns[16..]), (16, 16));
    let ico = include_bytes!("../packaging/windows/swiftcloud.ico");
    assert_eq!(&ico[..6], &[0, 0, 1, 0, 7, 0], "an icon resource with 7 images");
    let last = &ico[6 + 16 * 6..6 + 16 * 7];
    let (size, offset) =
        (u32::from_le_bytes(last[8..12].try_into().unwrap()), u32::from_le_bytes(last[12..16].try_into().unwrap()));
    assert_eq!(last[0], 0, "0 means 256");
    assert_eq!(png_header(&ico[offset as usize..(offset + size) as usize]), (256, 256));
    let png = include_bytes!("../packaging/linux/swiftcloud.png");
    assert_eq!(png_header(png), (256, 256));
}

#[test]
fn the_platform_crates_are_target_specific() {
    // The Linux build must not compile (or even resolve features for) the Mac and Windows code.
    for dep in ["objc2-media-player", "objc2-av-kit"] {
        let at = CARGO.find(dep).expect(dep);
        let section = CARGO[..at].rfind("\n[").map(|i| &CARGO[i + 1..]).unwrap();
        assert!(section.starts_with("[target.'cfg(target_os = \"macos\")'.dependencies]"), "{dep}");
    }
    let at = CARGO.find("windows = {").unwrap();
    assert!(CARGO[..at]
        .rfind("\n[")
        .map(|i| &CARGO[i + 1..])
        .unwrap()
        .starts_with("[target.'cfg(windows)'.dependencies]"));
}

const RELEASE_YML: &str = include_str!("../../.github/workflows/release.yml");
const RELEASE_MACOS: &str = include_str!("../../scripts/release-macos.sh");

#[test]
fn releases_are_built_for_the_updater() {
    use swiftcloud_core::update::format;
    // Only the release pipeline's builds look for updates (src/updater.rs).
    assert!(RELEASE_YML.contains("SWIFTCLOUD_RELEASE: \"1\""));
    assert!(RELEASE_MACOS.contains("SWIFTCLOUD_RELEASE=1"));
    // Every kind of install that updates itself gets its file in the manifest, under the
    // platform names the engine uses.
    for (platform, kind) in [
        ("macos-aarch64", format::APP_ZIP),
        ("macos-x86_64", format::APP_ZIP),
        ("windows-x86_64", format::NSIS),
        ("linux-x86_64", format::APPIMAGE),
        ("linux-x86_64", format::TAR_GZ),
    ] {
        assert!(RELEASE_YML.contains(&format!("--asset {platform}:{kind}:")), "{platform} {kind}");
    }
    assert!(RELEASE_YML.contains("SWIFTCLOUD_UPDATE_KEY: ${{ secrets.SWIFTCLOUD_UPDATE_KEY }}"));
    // The bundle is zipped the way the updater unzips it, after it is signed and stapled.
    assert!(RELEASE_MACOS.contains("--options runtime --timestamp"));
    let (stapled, zipped) =
        (RELEASE_MACOS.find("stapler staple").unwrap(), RELEASE_MACOS.rfind("ditto -c -k --keepParent").unwrap());
    assert!(stapled < zipped);
    assert!(RELEASE_MACOS.contains("SWIFTCLOUD_APPLE_GLYPHS"), "refuses the Apple-only glyph builds");
}

#[test]
fn the_installer_updates_silently_and_signs_what_it_writes() {
    // install.rs runs `setup.exe /S /UPDATE [/RELAUNCH] /D=…`.
    for part in [
        r#"${GetOptions} $R0 "/UPDATE""#,
        r#"${GetOptions} $R0 "/RELAUNCH""#,
        "wait_for_exit:",
        "Function .onInstSuccess",
    ] {
        assert!(NSIS.contains(part), "{part}");
    }
    assert!(NSIS.contains("!uninstfinalize '${SIGN_CMD} \"%1\"'"), "the uninstaller is signed too");
    assert!(PACKAGE_PS1.contains("SWIFTCLOUD_SIGN_CMD") && PACKAGE_PS1.contains("/DSIGN_CMD="));
    assert!(RELEASE_YML.contains("SWIFTCLOUD_SIGN_CMD: ${{ secrets.WINDOWS_SIGN_CMD }}"));
}
