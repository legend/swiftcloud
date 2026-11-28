use std::fmt::Write as _;
use std::path::Path;

fn main() {
    // Element debug info (ids, types) is what the headless UI tests look controls up by
    // (src/row_hover_tests.rs); it adds only metadata.
    slint_build::compile_with_config("ui/app.slint", slint_build::CompilerConfiguration::new().with_debug_info(true))
        .expect("Slint build failed");

    // Embed the Lucide SVGs (ISC) and the icon map: the shipped build must not depend on
    // the repo layout. SF Symbol PNGs are never embedded (Apple-only licence).
    // Paths are joined to the manifest folder, not canonicalized: on Windows `canonicalize` gives
    // `\\?\C:\…` verbatim paths, which `include_bytes!` is better off without.
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let manifest = Path::new(&manifest);
    let lucide = manifest.join("../design/icons/lucide");
    let lucide = lucide.as_path();
    let mut names: Vec<String> = std::fs::read_dir(lucide)
        .expect("design/icons/lucide")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".svg"))
        .collect();
    names.sort();
    let mut out = String::from("pub static LUCIDE: &[(&str, &[u8])] = &[\n");
    for n in &names {
        let abs = lucide.join(n);
        writeln!(out, "    ({:?}, include_bytes!({:?})),", n.trim_end_matches(".svg"), abs).unwrap();
    }
    out.push_str("];\n");
    let icons_json = manifest.join("../design/icons.json");
    writeln!(out, "pub static ICONS_JSON: &str = include_str!({:?});", icons_json).unwrap();
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("embedded_icons.rs");
    std::fs::write(dest, out).unwrap();
    println!("cargo:rerun-if-changed=../design/icons");
    println!("cargo:rerun-if-changed=../design/icons.json");
    println!("cargo:rerun-if-changed=ui");

    // The window's icon is set at run time, but the taskbar's jump list (right-click) and
    // Explorer read the exe itself: without an icon and a FileDescription they show a blank
    // icon and "swiftcloud.exe". The version comes from Cargo.toml.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("packaging/windows/swiftcloud.ico")
            .set("FileDescription", "SwiftCloud")
            .set("ProductName", "SwiftCloud")
            .set("InternalName", "swiftcloud")
            .set("OriginalFilename", "swiftcloud.exe");
        res.compile().expect("Windows resources (needs the Windows SDK's rc.exe)");
        println!("cargo:rerun-if-changed=packaging/windows/swiftcloud.ico");
    }
}
