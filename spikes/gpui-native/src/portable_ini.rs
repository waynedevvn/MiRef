//! Portable `[General]` `key=value` settings file (`#173`) and the drop-in `lang/*.json` folder scan (`#181`).
//!
//! Values are written as JSON (`true`, `12`, `"text"`, `{…}`) so every [`Value`] round-trips; a hand-edited
//! unquoted value that is not JSON is read as text. Sections, `;`/`#` comments and blank lines are ignored.
// Entry points are called from main.rs glue (see the v2-desktop-cli-ini-log Summary).
#![allow(dead_code)]

use ref_core::settings::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Largest settings file read (larger files are refused as damaged).
const MAX_INI_BYTES: u64 = 1024 * 1024;

/// Largest drop-in locale catalog read.
const MAX_LANG_BYTES: u64 = 2 * 1024 * 1024;

/// Parse `.ini` text into setting values (unknown keys are kept; `Settings::from_json` drops them later).
pub(crate) fn parse(text: &str) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else { continue };
        let (key, raw) = (key.trim(), raw.trim());
        if key.is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::Text(raw.to_owned()));
        out.insert(key.to_owned(), value);
    }
    out
}

/// Render setting values as a `[General]` `.ini` document.
pub(crate) fn render(values: &BTreeMap<String, Value>) -> String {
    let mut out = String::from("; MiRef portable settings\n[General]\n");
    for (key, value) in values {
        // Keys never carry `=` or line breaks; skip anything that would not read back.
        if key.contains(['=', '\n', '\r']) || key.trim().is_empty() {
            continue;
        }
        if let Ok(json) = serde_json::to_string(value) {
            out.push_str(key);
            out.push('=');
            out.push_str(&json);
            out.push('\n');
        }
    }
    out
}

/// Settings read from a portable `.ini` file, or `None` when it is missing, too large or unreadable.
pub(crate) fn load(path: &Path) -> Option<BTreeMap<String, Value>> {
    if std::fs::metadata(path).ok()?.len() > MAX_INI_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some(parse(&text))
}

/// Write `values` to a portable `.ini` file (atomic replace).
pub(crate) fn save(path: &Path, values: &BTreeMap<String, Value>) -> std::io::Result<()> {
    crate::store::atomic_write_strict(path, render(values).as_bytes())
}

/// Ensure a `-s <path>` settings file exists: if it is missing (`NotFound`), create it atomically
/// with default (empty) contents so `-s new.ini` works in both GUI and `-c` batch mode.
pub(crate) fn ensure_settings_file(path: &Path) -> std::io::Result<()> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)?;
            }
            if is_ini(path) {
                save(path, &BTreeMap::new())
            } else {
                crate::store::atomic_write_strict(path, b"{}\n")
            }
        }
        Err(err) => Err(err),
    }
}

/// Whether `path` names a portable `.ini` (as opposed to a `settings.json`-style file).
pub(crate) fn is_ini(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ini"))
}

/// `settings.json` bytes for an `.ini` file (the form `Core` reads).
pub(crate) fn json_bytes(path: &Path) -> Option<Vec<u8>> {
    serde_json::to_vec(&load(path)?).ok()
}

/// Write `settings.json` bytes to an `.ini` file.
pub(crate) fn save_json(path: &Path, json: &[u8]) -> std::io::Result<()> {
    let values: BTreeMap<String, Value> = serde_json::from_slice(json)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    save(path, &values)
}

/// `MiRef.ini` next to the executable: its presence makes the install portable (settings live beside it).
pub(crate) fn portable_file() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join("MiRef.ini");
    path.is_file().then_some(path)
}

/// Valid drop-in catalogs `(code, json)` from each `dir` (`lang/<code>.json`), later folders winning.
/// Codes must pass [`ref_core::i18n::valid_locale_code`]; files over 2 MiB or not JSON objects are skipped.
pub(crate) fn lang_packs(dirs: &[PathBuf]) -> Vec<(String, String)> {
    scan_lang_packs(dirs).0
}

/// [`lang_packs`] plus the file names of `.json` files that were skipped as unusable.
fn scan_lang_packs(dirs: &[PathBuf]) -> (Vec<(String, String)>, Vec<String>) {
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    let mut bad = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                continue;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let code = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let usable = ref_core::i18n::valid_locale_code(code)
                && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_LANG_BYTES);
            let text = if usable { std::fs::read_to_string(&path).ok() } else { None };
            match text {
                Some(text) if matches!(serde_json::from_str::<serde_json::Value>(&text), Ok(serde_json::Value::Object(_))) => {
                    found.insert(code.to_owned(), text);
                }
                _ => bad.push(name),
            }
        }
    }
    (found.into_iter().collect(), bad)
}

/// Register every drop-in `lang/*.json` from `dirs` with the i18n layer at start-up. Bad files (unsafe
/// code, oversized, not a JSON object, or a language MiRef does not ship) never fail: they are
/// summed up in one notice message returned for the caller to show.
pub(crate) fn register_lang_packs(dirs: &[PathBuf]) -> Option<String> {
    let (packs, mut bad) = scan_lang_packs(dirs);
    for (code, json) in packs {
        if ref_core::i18n::register_pack(&code, &json).is_none() {
            bad.push(format!("{code}.json"));
        }
    }
    if bad.is_empty() {
        return None;
    }
    bad.sort();
    bad.dedup();
    Some(format!("Could not load language file(s): {}", bad.join(", ")))
}

/// The `lang/` folders checked at startup: beside the executable, then in the config root.
pub(crate) fn lang_dirs(config_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.join("lang"))) {
        dirs.push(dir);
    }
    dirs.push(config_root.join("lang"));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_round_trips_every_value_kind_and_reads_hand_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("MiRef.ini");
        let mut values = BTreeMap::new();
        values.insert("periodicSave".to_owned(), Value::Bool(true));
        values.insert("undoHistorySize".to_owned(), Value::Int(400));
        values.insert("tempFolder".to_owned(), Value::Text("C:\\Temp \"x\"\n=y".into()));
        values.insert("shortcuts".to_owned(), Value::Shortcuts(BTreeMap::from([("undo".into(), vec!["cmd-z".into()])])));
        save(&path, &values).unwrap();
        assert_eq!(load(&path).unwrap(), values);

        let edited = parse("[General]\n; comment\nlanguage = de\n recentFilesCount=7\nbroken line\n=x\n");
        assert_eq!(edited.get("language"), Some(&Value::Text("de".into())));
        assert_eq!(edited.get("recentFilesCount"), Some(&Value::Int(7)));
        assert_eq!(edited.len(), 2);
        assert!(load(&dir.path().join("missing.ini")).is_none());
        // The JSON bridge feeds `Settings::from_json` unchanged.
        let json = json_bytes(&path).unwrap();
        let settings = ref_core::settings::Settings::from_json(std::str::from_utf8(&json).unwrap());
        assert_eq!(settings.get("undoHistorySize"), Some(&Value::Int(400)));

        // `-s <missing>` creates a default file without clobbering existing settings.
        let created_ini = dir.path().join("nested/new-portable.ini");
        ensure_settings_file(&created_ini).unwrap();
        assert!(created_ini.is_file());
        assert_eq!(load(&created_ini).unwrap(), BTreeMap::new());
        let created_json = dir.path().join("nested/new-settings.json");
        ensure_settings_file(&created_json).unwrap();
        assert_eq!(std::fs::read_to_string(&created_json).unwrap().trim(), "{}");
        // Calling again leaves existing files untouched.
        ensure_settings_file(&path).unwrap();
        assert_eq!(load(&path).unwrap(), values);
    }

    #[test]
    fn register_lang_packs_loads_good_files_and_reports_bad_ones_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("vi.json"), r#"{"Undo":"Hoàn tác"}"#).unwrap();
        std::fs::write(dir.path().join("fr.json"), "not json").unwrap();
        std::fs::write(dir.path().join("xx.json"), r#"{"Undo":"u"}"#).unwrap();
        let notice = register_lang_packs(&[dir.path().into()]).expect("one notice");
        assert!(notice.contains("fr.json") && notice.contains("xx.json") && !notice.contains("vi.json"), "{notice}");
        assert!(register_lang_packs(&[dir.path().join("missing")]).is_none());
    }

    #[test]
    fn lang_packs_keep_safe_codes_and_json_objects_only() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("zh-TW.json"), r#"{"Open":"開啟"}"#).unwrap();
        std::fs::write(a.path().join("fr.json"), r#"{"Open":"Ouvrir"}"#).unwrap();
        std::fs::write(b.path().join("fr.json"), r#"{"Open":"Ouvrir!"}"#).unwrap();
        std::fs::write(a.path().join("..evil.json"), "{}").unwrap();
        std::fs::write(a.path().join("x_y.json"), "{}").unwrap();
        std::fs::write(a.path().join("de.json"), "[1]").unwrap();
        std::fs::write(a.path().join("es.txt"), "{}").unwrap();
        let packs = lang_packs(&[a.path().into(), b.path().into(), a.path().join("missing")]);
        let codes: Vec<&str> = packs.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, ["fr", "zh-TW"]);
        assert_eq!(packs[0].1, r#"{"Open":"Ouvrir!"}"#, "later folder wins");
    }
}
