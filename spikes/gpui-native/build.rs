//! Generate an embedded SVG lookup table from `assets/icons/*.svg`, and on Windows targets embed
//! the app icon and VERSIONINFO (`MiRef.exe`, FileVersion = `MIREF_VERSION`) the updater checks.
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icons_dir = manifest_dir.join("assets/icons");
    println!("cargo:rerun-if-changed={}", icons_dir.display());

    let mut names: Vec<String> = fs::read_dir(&icons_dir)
        .expect("read assets/icons directory")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()?.to_str()? == "svg" {
                println!("cargo:rerun-if-changed={}", path.display());
                Some(path.file_name()?.to_str()?.to_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();

    let mut code = String::from(
        "/// Embedded SVG bytes for an icon in `assets/icons/`.\n\
         pub fn get(path: &str) -> Option<&'static [u8]> {\n\
         \x20   let key = path.strip_prefix(\"icons/\").unwrap_or(path);\n\
         \x20   Some(match key {\n",
    );
    for name in &names {
        let abs = icons_dir.join(name);
        code.push_str(&format!(
            "        {name:?} => include_bytes!({:?}),\n",
            abs.to_string_lossy()
        ));
    }
    code.push_str("        _ => return None,\n    })\n}\n\n");
    code.push_str("/// All embedded icon filenames.\npub const ALL: &[&str] = &[\n");
    for name in &names {
        code.push_str(&format!("    {name:?},\n"));
    }
    code.push_str("];\n");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("icons.rs"), code).expect("write generated icons.rs");
    embed_windows_resources(&manifest_dir);
}

// TARGET, not cfg(windows): the build script runs on the macOS host when cross-compiling.
fn embed_windows_resources(manifest_dir: &std::path::Path) {
    if !env::var("TARGET").unwrap_or_default().contains("windows") {
        return;
    }
    println!("cargo:rerun-if-env-changed=MIREF_VERSION");
    println!("cargo:rerun-if-env-changed=MIREF_BUILD");
    let template = manifest_dir.join("../../packaging/windows/miref.rc.in");
    let icon = manifest_dir.join("../../packaging/windows/icon.ico");
    println!("cargo:rerun-if-changed={}", template.display());
    println!("cargo:rerun-if-changed={}", icon.display());
    let version = env::var("MIREF_VERSION").unwrap_or_else(|_| "0.2.0".into());
    let short = version.split('-').next().unwrap_or(&version).to_owned();
    let mut parts = [0u16; 4];
    for (slot, piece) in short.split('.').take(3).enumerate() {
        parts[slot] = piece.parse().unwrap_or(0);
    }
    let build: u16 = env::var("MIREF_BUILD").ok().and_then(|b| b.parse().ok()).unwrap_or(0);
    parts[3] = build;
    let csv = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let icon_path = icon.canonicalize().unwrap_or(icon).display().to_string().replace('\\', "/");
    let rc = fs::read_to_string(&template)
        .expect("read Windows resource template")
        .replace("@ICON@", &icon_path)
        .replace("@VERSION_CSV@", &csv)
        .replace("@VERSION_SHORT@", &short)
        .replace("@VERSION@", &version);
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("miref.rc");
    fs::write(&out, rc).expect("write Windows resource file");
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().expect("embed Windows resources");
}
