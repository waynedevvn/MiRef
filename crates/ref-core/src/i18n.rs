//! Interface language catalog, runtime lookup, and OS locale resolution.
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Supported interface languages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Lang {
    /// English (source strings, built-in fallback).
    #[default]
    En = 0,
    /// Vietnamese (Tiếng Việt).
    Vi = 1,
    /// Japanese (日本語).
    Ja = 2,
    /// Simplified Chinese (简体中文).
    ZhCn = 3,
    /// Korean (한국어).
    Ko = 4,
    /// Spanish (Español).
    Es = 5,
    /// German (Deutsch).
    De = 6,
    /// French (Français).
    Fr = 7,
    /// Brazilian Portuguese (Português (Brasil)).
    PtBr = 8,
}

impl Lang {
    /// All non-English catalog languages, in settings display order.
    pub const ALL_NON_EN: [Lang; 8] = [
        Lang::Vi,
        Lang::Ja,
        Lang::ZhCn,
        Lang::Ko,
        Lang::Es,
        Lang::De,
        Lang::Fr,
        Lang::PtBr,
    ];

    /// Setting value and catalog filename stem (`crates/ref-core/locales/<code>.json`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Vi => "vi",
            Self::Ja => "ja",
            Self::ZhCn => "zh-CN",
            Self::Ko => "ko",
            Self::Es => "es",
            Self::De => "de",
            Self::Fr => "fr",
            Self::PtBr => "pt-BR",
        }
    }

    /// Parse an explicit `language` setting value (`"system"` returns `None`).
    pub fn from_setting(raw: &str) -> Option<Self> {
        match raw.trim() {
            "en" => Some(Self::En),
            "vi" => Some(Self::Vi),
            "ja" => Some(Self::Ja),
            "zh-CN" => Some(Self::ZhCn),
            "ko" => Some(Self::Ko),
            "es" => Some(Self::Es),
            "de" => Some(Self::De),
            "fr" => Some(Self::Fr),
            "pt-BR" => Some(Self::PtBr),
            _ => None,
        }
    }

    /// Match an OS BCP-47 / POSIX locale tag (e.g. `"vi-VN"`, `"zh_Hans_CN"`, `"pt-BR"`) to a supported language.
    pub fn from_locale(tag: &str) -> Option<Self> {
        let norm = tag.trim().replace('_', "-").to_ascii_lowercase();
        let primary = norm.split('-').next()?;
        match primary {
            "en" => Some(Self::En),
            "vi" => Some(Self::Vi),
            "ja" => Some(Self::Ja),
            "zh" => Some(Self::ZhCn),
            "ko" => Some(Self::Ko),
            "es" => Some(Self::Es),
            "de" => Some(Self::De),
            "fr" => Some(Self::Fr),
            "pt" => Some(Self::PtBr),
            _ => None,
        }
    }

    #[cfg(not(test))]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Vi,
            2 => Self::Ja,
            3 => Self::ZhCn,
            4 => Self::Ko,
            5 => Self::Es,
            6 => Self::De,
            7 => Self::Fr,
            8 => Self::PtBr,
            _ => Self::En,
        }
    }

    const fn catalog_index(self) -> Option<usize> {
        match self {
            Self::En => None,
            _ => Some(self as usize - 1),
        }
    }
}

/// Resolve the preferred language from an ordered OS locale list, falling back to English.
pub fn resolve_system_locales(locales: &[String]) -> Lang {
    locales.iter().find_map(|tag| Lang::from_locale(tag)).unwrap_or(Lang::En)
}

/// Resolve the active language from the `language` setting value and OS locale list.
pub fn resolve(setting: &str, system_locales: &[String]) -> Lang {
    let trimmed = setting.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        resolve_system_locales(system_locales)
    } else {
        Lang::from_setting(trimmed).or_else(|| Lang::from_locale(trimmed)).unwrap_or(Lang::En)
    }
}

#[cfg(not(test))]
mod active {
    use super::Lang;
    use std::sync::atomic::{AtomicU8, Ordering};

    static LANG: AtomicU8 = AtomicU8::new(Lang::En as u8);

    pub(super) fn get() -> Lang {
        Lang::from_u8(LANG.load(Ordering::Relaxed))
    }

    pub(super) fn set(lang: Lang) {
        LANG.store(lang as u8, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod active {
    use super::Lang;
    use std::cell::Cell;

    thread_local! {
        static LANG: Cell<Lang> = const { Cell::new(Lang::En) };
    }

    pub(super) fn get() -> Lang {
        LANG.with(Cell::get)
    }

    pub(super) fn set(lang: Lang) {
        LANG.with(|cell| cell.set(lang));
    }
}

/// Return the currently active interface language.
pub fn lang() -> Lang {
    active::get()
}

/// Set the currently active interface language.
pub fn set_lang(lang: Lang) {
    active::set(lang);
}

#[cfg(not(all(target_arch = "wasm32", feature = "external-locales")))]
const RAW_CATALOGS: [&str; 8] = [
    include_str!("../locales/vi.json"),
    include_str!("../locales/ja.json"),
    include_str!("../locales/zh-CN.json"),
    include_str!("../locales/ko.json"),
    include_str!("../locales/es.json"),
    include_str!("../locales/de.json"),
    include_str!("../locales/fr.json"),
    include_str!("../locales/pt-BR.json"),
];

#[cfg(all(target_arch = "wasm32", feature = "external-locales"))]
static RAW_CATALOGS: [OnceLock<String>; 8] = [const { OnceLock::new() }; 8];

/// Supply a locale catalog before starting the web core. Catalogs are parsed on first use.
#[cfg(all(target_arch = "wasm32", feature = "external-locales"))]
pub fn install_catalog(code: &str, json: String) {
    if let Some(idx) = Lang::from_setting(code).and_then(Lang::catalog_index) {
        let _ = RAW_CATALOGS[idx].set(json);
    }
}

static CATALOGS: [OnceLock<HashMap<String, String>>; 8] = [
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
];

fn catalog(lang: Lang) -> Option<&'static HashMap<String, String>> {
    let idx = lang.catalog_index()?;
    #[cfg(not(all(target_arch = "wasm32", feature = "external-locales")))]
    let raw = RAW_CATALOGS[idx];
    #[cfg(all(target_arch = "wasm32", feature = "external-locales"))]
    let raw = RAW_CATALOGS[idx].get()?.as_str();
    Some(CATALOGS[idx].get_or_init(|| {
        serde_json::from_str(raw).expect("shipped locale catalog must be valid JSON")
    }))
}

/// Mark an English string literal stored in a `const` or `static` table as a translation source key.
pub const fn tr_key(key: &'static str) -> &'static str {
    key
}

/// Look up an English source string in the active language catalog, falling back to English.
pub fn tr(key: &'static str) -> Cow<'static, str> {
    if let Some(map) = catalog(lang())
        && let Some(val) = map.get(key)
        && !val.is_empty()
    {
        return Cow::Borrowed(val.as_str());
    }
    Cow::Borrowed(key)
}

/// Look up a runtime string (such as a persisted canonical label) in the active language catalog.
pub fn tr_str(key: &str) -> Cow<'_, str> {
    if let Some(map) = catalog(lang())
        && let Some(val) = map.get(key)
        && !val.is_empty()
    {
        return Cow::Borrowed(val.as_str());
    }
    Cow::Borrowed(key)
}

/// Translate `key` and substitute `{name}` placeholders in a single pass.
pub fn trf(key: &'static str, args: &[(&str, &str)]) -> String {
    let template = tr(key);
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(rel_end) = template[i + 1..].find('}')
        {
            let name = &template[i + 1..i + 1 + rel_end];
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && let Some((_, val)) = args.iter().find(|(k, _)| *k == name)
            {
                out.push_str(val);
                i += rel_end + 2;
                continue;
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'{'
                && let Some(rel) = s[i + 1..].find('}')
            {
                let name = &s[i + 1..i + 1 + rel];
                if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    out.insert(name.to_owned());
                    i += rel + 2;
                    continue;
                }
            }
            i += 1;
        }
        out
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// Minimal Rust lexer that extracts string-literal first arguments to `tr(...)`, `trf(...)`, `tr_key(...)`,
    /// ignoring comments and `#[cfg(test)]` test modules.
    fn scan_source_keys(src: &str, out: &mut BTreeSet<String>) {
        // Strip everything from the first `#[cfg(test)]` at module level if it's followed by `mod tests`.
        let src = strip_test_modules(src);
        let bytes = src.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            // Skip line comments
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' { i += 1; }
                continue;
            }
            // Skip block comments (nested)
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                let mut depth = 1usize;
                while i + 1 < len && depth > 0 {
                    if bytes[i] == b'/' && bytes[i + 1] == b'*' { depth += 1; i += 2; }
                    else if bytes[i] == b'*' && bytes[i + 1] == b'/' { depth -= 1; i += 2; }
                    else { i += 1; }
                }
                continue;
            }
            // Skip string literals that are not arguments we're parsing directly
            if bytes[i] == b'"' {
                i = skip_string(bytes, i);
                continue;
            }
            if bytes[i] == b'r' && i + 1 < len && (bytes[i + 1] == b'#' || bytes[i + 1] == b'"') {
                if let Some(end) = skip_raw_string(bytes, i) {
                    i = end;
                    continue;
                }
            }
            // Identifier check
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &src[start..i];
                if matches!(ident, "tr" | "trf" | "tr_key") {
                    // Reject method calls like `.tr(...)` or struct fields
                    let prev_non_ws = src[..start].trim_end().as_bytes().last().copied();
                    if prev_non_ws == Some(b'.') {
                        continue;
                    }
                    let mut j = i;
                    while j < len && bytes[j].is_ascii_whitespace() { j += 1; }
                    if j < len && bytes[j] == b'(' {
                        j += 1;
                        while j < len && bytes[j].is_ascii_whitespace() { j += 1; }
                        if j < len && bytes[j] == b'"' {
                            if let Some((parsed, next_pos)) = parse_rust_string(&src, j) {
                                out.insert(parsed);
                                i = next_pos;
                                continue;
                            }
                        } else if j + 1 < len && bytes[j] == b'r' && (bytes[j + 1] == b'#' || bytes[j + 1] == b'"') {
                            if let Some((parsed, next_pos)) = parse_rust_raw_string(&src, j) {
                                out.insert(parsed);
                                i = next_pos;
                                continue;
                            }
                        }
                    }
                }
                continue;
            }
            i += 1;
        }
    }

    fn strip_test_modules(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let bytes = src.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            if src[i..].starts_with("#[cfg(test)]") {
                let mut j = i + "#[cfg(test)]".len();
                // Skip whitespace, doc comments, attributes, visibility, `mod`
                let mut brace_pos = None;
                let mut k = j;
                while k < len {
                    if bytes[k] == b'{' {
                        brace_pos = Some(k);
                        break;
                    }
                    if bytes[k] == b';' {
                        break;
                    }
                    k += 1;
                }
                if let Some(bpos) = brace_pos {
                    let header = &src[j..bpos];
                    if header.contains("mod ") {
                        // Skip balanced braces
                        let mut depth = 1usize;
                        let mut p = bpos + 1;
                        while p < len && depth > 0 {
                            if bytes[p] == b'"' { p = skip_string(bytes, p); continue; }
                            if bytes[p] == b'r' && p + 1 < len && (bytes[p + 1] == b'#' || bytes[p + 1] == b'"')
                                && let Some(end) = skip_raw_string(bytes, p)
                            {
                                p = end;
                                continue;
                            }
                            if bytes[p] == b'\'' {
                                if p + 2 < len && bytes[p + 1] == b'\\' && p + 3 < len && bytes[p + 3] == b'\'' {
                                    p += 4;
                                    continue;
                                }
                                if p + 2 < len && bytes[p + 2] == b'\'' {
                                    p += 3;
                                    continue;
                                }
                            }
                            if p + 1 < len && bytes[p] == b'/' && bytes[p + 1] == b'/' {
                                while p < len && bytes[p] != b'\n' { p += 1; }
                                continue;
                            }
                            if p + 1 < len && bytes[p] == b'/' && bytes[p + 1] == b'*' {
                                p += 2;
                                let mut cdepth = 1usize;
                                while p + 1 < len && cdepth > 0 {
                                    if bytes[p] == b'/' && bytes[p + 1] == b'*' { cdepth += 1; p += 2; }
                                    else if bytes[p] == b'*' && bytes[p + 1] == b'/' { cdepth -= 1; p += 2; }
                                    else { p += 1; }
                                }
                                continue;
                            }
                            if bytes[p] == b'{' { depth += 1; }
                            else if bytes[p] == b'}' { depth -= 1; }
                            p += 1;
                        }
                        i = p;
                        continue;
                    }
                }
                j = i + 1;
                out.push(src[i..].chars().next().unwrap());
                i = j;
                continue;
            }
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn skip_string(bytes: &[u8], start: usize) -> usize {
        let mut i = start + 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' { i += 2; continue; }
            if bytes[i] == b'"' { return i + 1; }
            i += 1;
        }
        bytes.len()
    }

    fn skip_raw_string(bytes: &[u8], start: usize) -> Option<usize> {
        let mut i = start + 1;
        let mut hashes = 0usize;
        while i < bytes.len() && bytes[i] == b'#' { hashes += 1; i += 1; }
        if i >= bytes.len() || bytes[i] != b'"' { return None; }
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let mut h = 0;
                while i + 1 + h < bytes.len() && h < hashes && bytes[i + 1 + h] == b'#' { h += 1; }
                if h == hashes { return Some(i + 1 + hashes); }
            }
            i += 1;
        }
        Some(bytes.len())
    }

    fn parse_rust_raw_string(src: &str, start: usize) -> Option<(String, usize)> {
        let bytes = src.as_bytes();
        let mut i = start + 1;
        let mut hashes = 0usize;
        while i < bytes.len() && bytes[i] == b'#' { hashes += 1; i += 1; }
        if i >= bytes.len() || bytes[i] != b'"' { return None; }
        i += 1;
        let body_start = i;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let mut h = 0;
                while i + 1 + h < bytes.len() && h < hashes && bytes[i + 1 + h] == b'#' { h += 1; }
                if h == hashes {
                    return Some((src[body_start..i].to_owned(), i + 1 + hashes));
                }
            }
            i += 1;
        }
        None
    }

    fn parse_rust_string(src: &str, start: usize) -> Option<(String, usize)> {
        let bytes = src.as_bytes();
        let mut i = start + 1;
        let mut out = String::new();
        while i < bytes.len() {
            match bytes[i] {
                b'"' => return Some((out, i + 1)),
                b'\\' => {
                    i += 1;
                    if i >= bytes.len() { return None; }
                    match bytes[i] {
                        b'n' => { out.push('\n'); i += 1; }
                        b'r' => { out.push('\r'); i += 1; }
                        b't' => { out.push('\t'); i += 1; }
                        b'\\' => { out.push('\\'); i += 1; }
                        b'"' => { out.push('"'); i += 1; }
                        b'\'' => { out.push('\''); i += 1; }
                        b'0' => { out.push('\0'); i += 1; }
                        b'\n' | b'\r' => {
                            while i < bytes.len() && matches!(bytes[i], b'\n' | b'\r' | b' ' | b'\t') {
                                i += 1;
                            }
                        }
                        b'u' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                            let end = src[i + 2..].find('}')?;
                            let hex = &src[i + 2..i + 2 + end];
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            out.push(char::from_u32(code)?);
                            i = i + 2 + end + 1;
                        }
                        _ => return None,
                    }
                }
                _ => {
                    let ch = src[i..].chars().next()?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        None
    }

    #[test]
    fn fallback_and_placeholder_substitution() {
        set_lang(Lang::Vi);
        assert_eq!(tr("__unknown_i18n_key_sentinel__"), "__unknown_i18n_key_sentinel__");

        set_lang(Lang::En);
        assert_eq!(
            trf("Hello {name}, {count} items ({missing})", &[("name", "{count}"), ("count", "3")]),
            "Hello {count}, 3 items ({missing})"
        );
        assert_eq!(resolve("system", &["vi-VN".into(), "en-US".into()]), Lang::Vi);
        assert_eq!(resolve("system", &["zh_Hans_CN".into()]), Lang::ZhCn);
        assert_eq!(resolve("system", &["pt-BR".into()]), Lang::PtBr);
        assert_eq!(resolve("system", &["xx-YY".into()]), Lang::En);
        assert_eq!(resolve("ja", &["vi-VN".into()]), Lang::Ja);
    }

    fn collect_all_source_keys() -> BTreeSet<String> {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root_dir = crate_dir.parent().and_then(Path::parent).expect("workspace root");
        let mut files = Vec::new();
        collect_rs_files(&crate_dir.join("src"), &mut files);
        let shell_src = root_dir.join("spikes/gpui-native/src");
        if shell_src.is_dir() {
            collect_rs_files(&shell_src, &mut files);
        }
        let mut source_keys = BTreeSet::new();
        for file in &files {
            let content = std::fs::read_to_string(file).expect("read source file");
            scan_source_keys(&content, &mut source_keys);
        }
        source_keys
    }

    #[test]
    fn catalogs_match_source_keys_and_placeholders() {
        let source_keys = collect_all_source_keys();

        let mut errors = Vec::new();
        for lang in Lang::ALL_NON_EN {
            let code = lang.code();
            let raw = RAW_CATALOGS[lang.catalog_index().unwrap()];
            let map: BTreeMap<String, String> = serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("invalid JSON in locales/{code}.json: {e}"));
            for (key, val) in &map {
                if !source_keys.contains(key) {
                    errors.push(format!("[{code}] stale key not in source: {key:?}"));
                }
                if val.trim().is_empty() {
                    errors.push(format!("[{code}] empty translation for key: {key:?}"));
                }
                let expected = extract_placeholders(key);
                let actual = extract_placeholders(val);
                if expected != actual {
                    errors.push(format!(
                        "[{code}] placeholder mismatch for {key:?}: expected {expected:?}, got {actual:?} in {val:?}"
                    ));
                }
            }
            for key in &source_keys {
                if !map.contains_key(key) {
                    errors.push(format!("[{code}] missing translation for key: {key:?}"));
                }
            }
        }
        assert!(errors.is_empty(), "catalog consistency failures:\n{}", errors.join("\n"));
    }
}
