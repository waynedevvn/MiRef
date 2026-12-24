//! Interface language catalog, runtime lookup, and OS locale resolution.
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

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
    /// Traditional Chinese (繁體中文).
    ZhTw = 9,
}

impl Lang {
    /// All non-English catalog languages, in settings display order.
    pub const ALL_NON_EN: [Lang; 9] = [
        Lang::Vi,
        Lang::Ja,
        Lang::ZhCn,
        Lang::ZhTw,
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
            Self::ZhTw => "zh-TW",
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
            "zh-TW" => Some(Self::ZhTw),
            _ => None,
        }
    }

    /// Match an OS BCP-47 / POSIX locale tag (e.g. `"vi-VN"`, `"zh_Hans_CN"`, `"pt-BR"`) to a supported language.
    pub fn from_locale(tag: &str) -> Option<Self> {
        let norm = tag.trim().replace('_', "-").to_ascii_lowercase();
        let mut parts = norm.split('-');
        let primary = parts.next()?;
        match primary {
            "en" => Some(Self::En),
            "vi" => Some(Self::Vi),
            "ja" => Some(Self::Ja),
            "zh" => {
                // Traditional script or a Traditional-using region (before the generic `zh`).
                let rest: Vec<&str> = parts.collect();
                let trad = rest.contains(&"hant")
                    || (!rest.contains(&"hans") && rest.iter().any(|p| matches!(*p, "tw" | "hk" | "mo")));
                Some(if trad { Self::ZhTw } else { Self::ZhCn })
            }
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
            9 => Self::ZhTw,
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
const RAW_CATALOGS: [&str; 9] = [
    include_str!("../locales/vi.json"),
    include_str!("../locales/ja.json"),
    include_str!("../locales/zh-CN.json"),
    include_str!("../locales/ko.json"),
    include_str!("../locales/es.json"),
    include_str!("../locales/de.json"),
    include_str!("../locales/fr.json"),
    include_str!("../locales/pt-BR.json"),
    include_str!("../locales/zh-TW.json"),
];

#[cfg(all(target_arch = "wasm32", feature = "external-locales"))]
static RAW_CATALOGS: [OnceLock<String>; 9] = [const { OnceLock::new() }; 9];

/// Supply a locale catalog before starting the web core. Catalogs are parsed on first use.
#[cfg(all(target_arch = "wasm32", feature = "external-locales"))]
pub fn install_catalog(code: &str, json: String) {
    if let Some(idx) = Lang::from_setting(code).and_then(Lang::catalog_index) {
        let _ = RAW_CATALOGS[idx].set(json);
    }
}

static CATALOGS: [OnceLock<HashMap<String, String>>; 9] = [
    OnceLock::new(),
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

/// Maximum size of a drop-in language pack accepted by [`register_pack`] (2 MiB).
pub const MAX_PACK_BYTES: usize = 2 * 1024 * 1024;

type Pack = HashMap<String, String>;

/// Drop-in packs per [`Lang`] (indexed like [`Lang::catalog_index`]); they override the built-in catalog key by key.
static PACKS: RwLock<[Option<&'static Pack>; 9]> = RwLock::new([None; 9]);
static ANY_PACK: AtomicBool = AtomicBool::new(false);

fn pack_lookup(lang: Lang, key: &str) -> Option<&'static str> {
    if !ANY_PACK.load(Ordering::Relaxed) {
        return None;
    }
    let pack = (*PACKS.read().ok()?)[lang.catalog_index()?]?;
    pack.get(key).map(String::as_str).filter(|v| !v.is_empty())
}

/// Parse a pack: a JSON object of English source string → translation. Non-string and empty values are ignored.
fn parse_pack(json: &str) -> Option<Pack> {
    if json.len() > MAX_PACK_BYTES {
        return None;
    }
    let serde_json::Value::Object(obj) = serde_json::from_str(json).ok()? else { return None };
    Some(
        obj.into_iter()
            .filter_map(|(k, v)| match v {
                serde_json::Value::String(s) if !s.trim().is_empty() => Some((k, s)),
                _ => None,
            })
            .collect(),
    )
}

/// Register a drop-in language pack (`lang/<code>.json`) so it overrides the built-in catalog of the language
/// `code` names. Returns that language, or `None` when `code` is not a safe locale code
/// ([`valid_locale_code`]), the JSON is not an object or is over [`MAX_PACK_BYTES`], or the code names no
/// language MiRef ships (packs only refine shipped languages). Registering the same language again replaces
/// its earlier pack.
pub fn register_pack(code: &str, json: &str) -> Option<Lang> {
    if !valid_locale_code(code) {
        return None;
    }
    let lang = Lang::from_setting(code).or_else(|| Lang::from_locale(code))?;
    let idx = lang.catalog_index()?;
    let pack: &'static Pack = Box::leak(Box::new(parse_pack(json)?));
    PACKS.write().ok()?[idx] = Some(pack);
    ANY_PACK.store(true, Ordering::Relaxed);
    Some(lang)
}

/// Pretty JSON `{ "<English>": "<English>", … }` of every translatable string (sorted), for translators to copy
/// to `lang/<code>.json` and translate. Keys come from the shipped catalogs, which the test suite keeps equal
/// to the strings in the source.
pub fn english_template_json() -> String {
    let mut keys = std::collections::BTreeSet::new();
    for lang in Lang::ALL_NON_EN {
        if let Some(map) = catalog(lang) {
            keys.extend(map.keys().map(String::as_str));
        }
    }
    let template: std::collections::BTreeMap<&str, &str> = keys.into_iter().map(|k| (k, k)).collect();
    let mut out = serde_json::to_string_pretty(&template).unwrap_or_else(|_| "{}".to_owned());
    out.push('\n');
    out
}

/// Mark an English string literal stored in a `const` or `static` table as a translation source key.
pub const fn tr_key(key: &'static str) -> &'static str {
    key
}

/// Look up an English source string in the active language catalog, falling back to English.
pub fn tr(key: &'static str) -> Cow<'static, str> {
    if let Some(val) = pack_lookup(lang(), key) {
        return Cow::Borrowed(val);
    }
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
    if let Some(val) = pack_lookup(lang(), key) {
        return Cow::Borrowed(val);
    }
    if let Some(map) = catalog(lang())
        && let Some(val) = map.get(key)
        && !val.is_empty()
    {
        return Cow::Borrowed(val.as_str());
    }
    Cow::Borrowed(key)
}

/// Whether `text` is `key` in any shipped language: what another person's app says in theirs.
pub(crate) fn is_text(text: &str, key: &str) -> bool {
    text == key || Lang::ALL_NON_EN.iter().any(|&lang| catalog(lang).and_then(|map| map.get(key)).is_some_and(|val| val == text))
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

    #[test]
    fn locale_codes_reject_paths() {
        for ok in ["en", "vi", "zh-CN", "pt-BR", "sr-Latn-RS"] {
            assert!(valid_locale_code(ok), "{ok}");
        }
        for bad in ["", "e", "english", "../en", "en/x", "en-", "en-a", "en_US", "zh-CN.json"] {
            assert!(!valid_locale_code(bad), "{bad}");
        }
    }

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
            // Skip char literals (e.g. '"', '\'', '\x22', '\u{0022}') without eating lifetimes.
            if bytes[i] == b'\''
                && let Some(end) = skip_char_literal(&src, i)
            {
                i = end;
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
                            if bytes[p] == b'\''
                                && let Some(end) = skip_char_literal(src, p)
                            {
                                p = end;
                                continue;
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

    fn skip_char_literal(src: &str, start: usize) -> Option<usize> {
        let bytes = src.as_bytes();
        let len = bytes.len();
        if start + 1 >= len {
            return None;
        }
        if bytes[start + 1] == b'\\' {
            let k = start + 2;
            if k >= len {
                return None;
            }
            if bytes[k] == b'u' && k + 1 < len && bytes[k + 1] == b'{' {
                let end = src[k + 2..].find('}')?;
                let close = k + 2 + end + 1;
                return (close < len && bytes[close] == b'\'').then_some(close + 1);
            }
            if bytes[k] == b'x' && k + 3 < len && bytes[k + 3] == b'\'' {
                return Some(k + 4);
            }
            return (k + 1 < len && bytes[k + 1] == b'\'').then_some(k + 2);
        }
        let ch = src[start + 1..].chars().next()?;
        if ch == '\r' || ch == '\n' {
            return None;
        }
        let close = start + 1 + ch.len_utf8();
        (close < len && bytes[close] == b'\'').then_some(close + 1)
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
    fn scanner_skips_char_literal_quote_and_keeps_lifetimes() {
        let src = r#"
            fn f<'a>(c: char) -> &'a str {
                if matches!(c, '"' | '\'' | '\x22' | '\u{0022}' | 'é') {
                    return tr("After char quote");
                }
                tr("Second key")
            }
        "#;
        let mut keys = BTreeSet::new();
        scan_source_keys(src, &mut keys);
        assert!(keys.contains("After char quote"), "{keys:?}");
        assert!(keys.contains("Second key"), "{keys:?}");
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
        for tag in ["zh-Hant", "zh_TW", "zh-HK", "zh-MO", "zh-Hant-CN", "zh_Hant_TW"] {
            assert_eq!(Lang::from_locale(tag), Some(Lang::ZhTw), "{tag}");
        }
        for tag in ["zh", "zh-CN", "zh-Hans-HK", "zh_SG"] {
            assert_eq!(Lang::from_locale(tag), Some(Lang::ZhCn), "{tag}");
        }
        assert_eq!(resolve("zh-TW", &["vi-VN".into()]), Lang::ZhTw);
        assert_eq!(Lang::ZhTw.code(), "zh-TW");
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
    fn template_lists_every_source_key_and_packs_parse_safely() {
        let template: BTreeMap<String, String> = serde_json::from_str(&english_template_json()).unwrap();
        let source_keys = collect_all_source_keys();
        assert_eq!(template.keys().cloned().collect::<BTreeSet<_>>(), source_keys);
        assert!(template.iter().all(|(k, v)| k == v));

        let pack = parse_pack(r#"{"Apply": "Go", "Name": "", "Path": 3}"#).unwrap();
        assert_eq!(pack.len(), 1);
        assert!(parse_pack("[1]").is_none() && parse_pack("nope").is_none());
        assert!(parse_pack(&format!(r#"{{"a": "{}"}}"#, "x".repeat(MAX_PACK_BYTES))).is_none());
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

// ---- v2 entry points (stubs from `v2-contracts`; docs/plans/2026-12-02-v2.md §2.1). The owning Wave 2/3 task fills them in. ----

/// Whether `code` is a safe `lang/<code>.json` locale code: `^[a-zA-Z]{2,3}(-[a-zA-Z0-9]{2,8})*$`.
pub fn valid_locale_code(code: &str) -> bool {
    let mut parts = code.split('-');
    let lang = parts.next().unwrap_or("");
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

