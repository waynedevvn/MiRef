//! Signed server notices (`notice.json`) and notification decisions.
//!
//! The document is fetched by the shell on the update cadence and accepted or rejected as a whole:
//! a bad signature, schema, header or any single invalid notice keeps the previous cache. Everything
//! here is pure and wasm-clean; the shell owns threads, files and system notifications.
use crate::settings::UpdateStatus;
use crate::{Core, Effect};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Compile-time baked notice feed URL (`MIREF_NOTICE_URL`); there is no runtime override.
pub const NOTICE_URL: Option<&str> = option_env!("MIREF_NOTICE_URL");
/// Largest accepted notice document in bytes.
pub const MAX_NOTICE_BYTES: usize = 32 * 1024;
/// Most notices one signed document may carry.
pub const MAX_NOTICES: usize = 3;
/// Longest accepted notice title in characters.
const MAX_TITLE_CHARS: usize = 80;
/// Longest accepted notice body in characters.
const MAX_BODY_CHARS: usize = 400;
/// Most locales one title or body may carry.
const MAX_LOCALES: usize = 16;
/// Longest accepted notice link in bytes.
const MAX_LINK_BYTES: usize = 512;
/// Longest accepted notice id in bytes.
const MAX_ID_BYTES: usize = 64;
/// Character cap for the first body line used as an OS notification body.
const MAX_NOTE_BODY_CHARS: usize = 180;

/// Visual weight of a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Informational news.
    Info,
    /// Service warning; also posts one OS notification.
    Warning,
}

/// One validated notice with localized texts and device filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    id: String,
    level: Level,
    title: BTreeMap<String, String>,
    body: BTreeMap<String, String>,
    link: Option<String>,
    platforms: Option<Vec<String>>,
    min: Option<semver::Version>,
    max: Option<semver::Version>,
    starts: Option<u64>,
    expires: Option<u64>,
}

impl Notice {
    /// Stable notice id used for dismissal and once-per-notice OS notifications.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Visual weight.
    pub fn level(&self) -> Level {
        self.level
    }

    /// Optional `https://` "Learn more" link.
    pub fn link(&self) -> Option<&str> {
        self.link.as_deref()
    }

    /// Localized title: exact language code, then English.
    pub fn title(&self, lang: &str) -> &str {
        self.title.get(lang).or_else(|| self.title.get("en")).map_or("", String::as_str)
    }

    /// Localized body: exact language code, then English.
    pub fn body(&self, lang: &str) -> &str {
        self.body.get(lang).or_else(|| self.body.get("en")).map_or("", String::as_str)
    }

    /// Whether this notice targets `platform` and the running `version`.
    ///
    /// An absent platform list matches every device; an unknown platform name matches none. `None`
    /// version (a build without `MIREF_VERSION`) only matches notices without version bounds.
    pub fn applies(&self, platform: &str, version: Option<&semver::Version>) -> bool {
        if let Some(list) = &self.platforms
            && !list.iter().any(|name| name == platform)
        {
            return false;
        }
        let Some(version) = version else {
            return self.min.is_none() && self.max.is_none();
        };
        self.min.as_ref().is_none_or(|min| version >= min) && self.max.as_ref().is_none_or(|max| version <= max)
    }

    /// Whether `now_ms` (device milliseconds) is inside the notice window, start inclusive, end exclusive.
    pub fn active_at(&self, now_ms: u64) -> bool {
        let starts = self.starts.unwrap_or(0).saturating_mul(1000);
        now_ms >= starts && self.expires.is_none_or(|end| now_ms < end.saturating_mul(1000))
    }
}

fn texts(raw: Option<&Value>, body: bool) -> Result<BTreeMap<String, String>> {
    let map = raw.context("missing text")?.as_object().context("text must be a locale map")?;
    ensure!((1..=MAX_LOCALES).contains(&map.len()), "text needs 1..={MAX_LOCALES} locales");
    ensure!(map.contains_key("en"), "text needs English");
    let mut out = BTreeMap::new();
    for (locale, value) in map {
        let text = value.as_str().context("text must be a string")?;
        let limit = if body { MAX_BODY_CHARS } else { MAX_TITLE_CHARS };
        ensure!(!text.trim().is_empty(), "text is empty");
        ensure!(text.chars().count() <= limit, "text is longer than {limit} characters");
        ensure!(
            text.chars().all(|c| !c.is_control() || (body && c == '\n')),
            "text has a control character"
        );
        // Shown trimmed (plan 2.4): a leading newline must not render a blank title or an empty
        // notification body. The signature has already been checked over the untrimmed document.
        out.insert(locale.clone(), text.trim().to_owned());
    }
    Ok(out)
}

fn parse_notice(raw: &Value) -> Result<Notice> {
    let object = raw.as_object().context("notice must be an object")?;
    let id = object.get("id").and_then(Value::as_str).context("notice needs an id")?;
    ensure!((1..=MAX_ID_BYTES).contains(&id.len()), "notice id is 1..={MAX_ID_BYTES} bytes");
    ensure!(
        id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)),
        "notice id must be [a-z0-9._-]"
    );
    let level = match object.get("level").and_then(Value::as_str) {
        Some("info") => Level::Info,
        Some("warning") => Level::Warning,
        _ => bail!("notice level must be info or warning"),
    };
    let link = object
        .get("link")
        .map(|value| {
            let link = value.as_str().context("notice link must be a string")?;
            ensure!(link.starts_with("https://"), "notice link must start with https://");
            ensure!(link.len() <= MAX_LINK_BYTES, "notice link is longer than {MAX_LINK_BYTES} bytes");
            ensure!(
                !link.chars().any(|c| c.is_whitespace() || c.is_control()),
                "notice link has whitespace or a control character"
            );
            // Validate the authority now: a link that only fails at click time would render a
            // "Learn more" button that can never open anything.
            ensure!(crate::media::validate_http_url(link).is_ok(), "notice link is not a valid URL");
            Ok(link.to_owned())
        })
        .transpose()?;
    let platforms = object
        .get("platforms")
        .map(|value| {
            value
                .as_array()
                .context("notice platforms must be an array")?
                .iter()
                .map(|name| name.as_str().map(str::to_owned).context("platform names must be strings"))
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    let version = |key| {
        object
            .get(key)
            .map(|value| semver::Version::parse(value.as_str().context("version bounds must be strings")?).context("version bound is not semver"))
            .transpose()
    };
    let time = |key| {
        object
            .get(key)
            .map(|value| value.as_u64().context("notice times must be non-negative integers"))
            .transpose()
    };
    Ok(Notice {
        id: id.to_owned(),
        level,
        title: texts(object.get("title"), false)?,
        body: texts(object.get("body"), true)?,
        link,
        platforms,
        min: version("min_version")?,
        max: version("max_version")?,
        starts: time("starts_at")?,
        expires: time("expires_at")?,
    })
}

/// Verify `bytes` against the compile-time pinned release key.
pub fn verify(bytes: &[u8]) -> Result<Vec<Notice>> {
    ensure!(crate::update::RELEASE_PUBLIC_KEY != [0; 32], "notice verification key is not provisioned");
    verify_with_key(bytes, &crate::update::RELEASE_PUBLIC_KEY)
}

/// Verify and validate a whole notice document against `key`.
///
/// Order matters: size, JSON object, signature, then header and notice rules. Any failure rejects
/// the document so the caller keeps its previous cache.
pub fn verify_with_key(bytes: &[u8], key: &[u8; 32]) -> Result<Vec<Notice>> {
    ensure!(*key != [0; 32], "notice verification key is not provisioned");
    ensure!(bytes.len() <= MAX_NOTICE_BYTES, "notice document is larger than {MAX_NOTICE_BYTES} bytes");
    let root: Value = serde_json::from_slice(bytes).context("notice document is not JSON")?;
    let object = root.as_object().context("notice document must be an object")?;
    let encoded = object.get("signature").and_then(Value::as_str).context("notice document has no signature")?;
    let signature = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
        .context("notice signature is not base64")?;
    let signature = ed25519_dalek::Signature::from_slice(&signature).context("notice signature is not 64 bytes")?;
    ed25519_dalek::VerifyingKey::from_bytes(key)
        .context("notice public key is invalid")?
        .verify_strict(&crate::update::canonical_bytes(&root)?, &signature)
        .context("notice signature does not match")?;
    ensure!(object.get("schema").and_then(Value::as_u64) == Some(1), "unsupported notice schema");
    ensure!(
        object.get("product").and_then(Value::as_str) == Some("MiRef"),
        "notice document is for another product"
    );
    ensure!(
        object.get("public_key_id").and_then(Value::as_str) == Some(crate::update::PUBLIC_KEY_ID),
        "notice document names another signing key"
    );
    // Every document carries its publication time (plan 2.4); the publish tool requires it too.
    ensure!(
        object.get("published_at").and_then(Value::as_u64).is_some(),
        "notice document needs published_at"
    );
    let items = object.get("notices").and_then(Value::as_array).context("notice document needs a notices array")?;
    ensure!(items.len() <= MAX_NOTICES, "notice document has more than {MAX_NOTICES} notices");
    let mut ids = BTreeSet::new();
    items
        .iter()
        .map(|item| {
            let notice = parse_notice(item)?;
            ensure!(ids.insert(notice.id.clone()), "notice ids must be unique");
            Ok(notice)
        })
        .collect()
}

/// Running app version from `MIREF_VERSION`, or `None` for a build that did not bake one.
pub fn current_version() -> Option<semver::Version> {
    option_env!("MIREF_VERSION").and_then(|version| semver::Version::parse(version).ok())
}

/// Keep only notices that target this device and version.
pub fn for_device(list: Vec<Notice>, platform: &str, version: Option<&semver::Version>) -> Vec<Notice> {
    list.into_iter().filter(|notice| notice.applies(platform, version)).collect()
}

/// Durable once-per-notice state (`notify-state.json` in the shell).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NotifyState {
    /// Version whose update notification was delivered.
    #[serde(default)]
    pub update: Option<String>,
    /// Notice ids whose OS notification was delivered.
    #[serde(default)]
    pub notified: Vec<String>,
    /// Notice ids the user dismissed.
    #[serde(default)]
    pub dismissed: Vec<String>,
}

impl NotifyState {
    /// Parse stored state; missing or damaged JSON is empty state.
    pub fn from_json(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    /// Serialize for `notify-state.json`.
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Whether the update note for `version` was already delivered.
    pub fn update_notified(&self, version: &str) -> bool {
        self.update.as_deref() == Some(version)
    }

    /// Remember the version whose update note was delivered.
    pub fn mark_update(&mut self, version: &str) {
        self.update = Some(version.to_owned());
    }

    /// Whether the OS notification for notice `id` was already delivered.
    pub fn notice_notified(&self, id: &str) -> bool {
        self.notified.iter().any(|known| known == id)
    }

    /// Remember that the OS notification for notice `id` was delivered.
    pub fn mark_notice(&mut self, id: &str) {
        if !self.notice_notified(id) {
            self.notified.push(id.to_owned());
        }
    }

    /// Whether the user dismissed notice `id`.
    pub fn is_dismissed(&self, id: &str) -> bool {
        self.dismissed.iter().any(|known| known == id)
    }

    /// Remember that the user dismissed notice `id`.
    pub fn dismiss(&mut self, id: &str) {
        if !self.is_dismissed(id) {
            self.dismissed.push(id.to_owned());
        }
    }
}

/// Notices to show and notify: the cache without dismissals, or nothing when news is off.
pub fn visible(cache: &[Notice], state: &NotifyState, news_enabled: bool) -> Vec<Notice> {
    if !news_enabled {
        return Vec::new();
    }
    cache.iter().filter(|notice| !state.is_dismissed(notice.id())).cloned().collect()
}

/// The one banner to show: active notices, warnings first, then feed order.
pub fn select_banner(list: &[Notice], now_ms: u64) -> Option<&Notice> {
    list.iter()
        .find(|notice| notice.active_at(now_ms) && notice.level() == Level::Warning)
        .or_else(|| list.iter().find(|notice| notice.active_at(now_ms)))
}

/// Redraw when the selected banner appears or expires while the window idles.
pub fn banner_tick(core: &mut Core) -> Vec<Effect> {
    let shown = select_banner(&core.media.notices, core.device.now_ms()).map(|notice| notice.id().to_owned());
    if shown == core.media.notice_shown {
        return Vec::new();
    }
    core.media.notice_shown = shown;
    vec![Effect::View]
}

/// One system notification to post (key: `update:<version>` or `notice:<id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsNote {
    /// Stable key used for once-per-key bookkeeping and click routing.
    pub key: String,
    /// Notification title in the UI language.
    pub title: String,
    /// Short notification body.
    pub body: String,
}

/// System notification for a pending update, at most one per version.
///
/// `Available` and `Ready` for the same version share the key, so a downloaded update never
/// notifies twice. Disabled, focused-window and already-notified cases return `None`.
pub fn update_note(status: &UpdateStatus, state: &NotifyState, enabled: bool, focused: bool) -> Option<OsNote> {
    if !enabled || focused {
        return None;
    }
    let (version, notes, ready) = match status {
        UpdateStatus::Available { version, notes, .. } => (version, notes, false),
        UpdateStatus::Ready { version, notes } => (version, notes, true),
        _ => return None,
    };
    if state.update_notified(version) {
        return None;
    }
    let title = if ready {
        crate::i18n::trf("MiRef {version} is ready to install", &[("version", version)])
    } else {
        crate::i18n::trf("MiRef {version} is available", &[("version", version)])
    };
    Some(OsNote { key: format!("update:{version}"), title, body: crate::update::summary_line(notes) })
}

/// System notifications for active warnings not yet notified, at most one per notice.
pub fn notice_notes(
    visible: &[Notice],
    state: &NotifyState,
    enabled: bool,
    focused: bool,
    now_ms: u64,
    lang: &str,
) -> Vec<OsNote> {
    if !enabled || focused {
        return Vec::new();
    }
    visible
        .iter()
        .filter(|notice| {
            notice.level() == Level::Warning && notice.active_at(now_ms) && !state.notice_notified(notice.id())
        })
        .map(|notice| OsNote {
            key: format!("notice:{}", notice.id()),
            title: notice.title(lang).to_owned(),
            body: notice
                .body(lang)
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("")
                .chars()
                .take(MAX_NOTE_BODY_CHARS)
                .collect(),
        })
        .collect()
}

/// Accept an HTTPS feed or an explicit loopback HTTP origin (QA bundles).
///
/// The feed URL is fixed at build time and carries no query string, fragment or userinfo, so those
/// are rejected outright; an HTTPS URL must also be a well-formed http(s) URL.
pub fn url_allowed(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if url.contains(['?', '#', '@']) {
        return false;
    }
    if url.starts_with("https://") {
        return crate::media::validate_http_url(url).is_ok();
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = authority.rsplit_once(':').map_or((authority, None), |(host, port)| (host, Some(port)));
    matches!(host, "localhost" | "127.0.0.1")
        && port.is_none_or(|port| port.parse::<u16>().is_ok_and(|port| port > 0))
}

/// Test-only notice builder; production notices only come from a verified document.
#[cfg(test)]
pub(crate) fn sample(
    id: &str,
    level: Level,
    link: Option<&str>,
    starts: Option<u64>,
    expires: Option<u64>,
) -> Notice {
    Notice {
        id: id.to_owned(),
        level,
        title: BTreeMap::from([("en".to_owned(), format!("Title {id}")), ("vi".to_owned(), format!("Tiêu đề {id}"))]),
        body: BTreeMap::from([("en".to_owned(), format!("First line of {id}\nSecond line"))]),
        link: link.map(str::to_owned),
        platforms: None,
        min: None,
        max: None,
        starts,
        expires,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::setup;
    use serde_json::json;

    const VECTOR_SEED: [u8; 32] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        30, 31,
    ];
    const VECTOR_PUBLIC_KEY_HEX: &str = "03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8";
    const VECTOR_CANONICAL: &str = r#"{"notices":[{"body":{"en":"Sync may pause on 5 Dec, 02:00–03:00 UTC.\nLocal boards keep working.","vi":"Đồng bộ có thể tạm dừng \"một lúc\"."},"expires_at":1796000000,"id":"relay-maint-2026-12","level":"warning","link":"https://miref.e18.us/","max_version":"0.3.0","min_version":"0.2.0-beta.20","platforms":["macos","windows"],"starts_at":1795000000,"title":{"en":"Relay maintenance","vi":"Bảo trì relay"}}],"product":"MiRef","public_key_id":"miref-release-1","published_at":1795000000,"schema":1}"#;
    const VECTOR_SIGNATURE: &str =
        "QnY4J+mdsxlvvDe1Ll+Y34ZV4vYiGVOKM+KoiyiGI1ARa6raW+6LxHGfR4xr7boxcJSE0/P9jBsPvVJiXOk4CQ==";
    const VECTOR_SHA256: &str = "5f46907910f04f172bef74c8a01010628396749e1065d89278db3c3ed4053a7a";

    fn vector_key() -> [u8; 32] {
        let mut key = [0u8; 32];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&VECTOR_PUBLIC_KEY_HEX[i * 2..i * 2 + 2], 16).unwrap();
        }
        key
    }

    fn canonical_hex(bytes: &[u8]) -> String {
        use sha2::Digest as _;
        sha2::Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn signed_doc(mut root: Value) -> Vec<u8> {
        use ed25519_dalek::Signer as _;
        let key = ed25519_dalek::SigningKey::from_bytes(&VECTOR_SEED);
        let signature = key.sign(&crate::update::canonical_bytes(&root).unwrap());
        root.as_object_mut()
            .unwrap()
            .insert("signature".into(), Value::String(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, signature.to_bytes())));
        serde_json::to_vec(&root).unwrap()
    }

    fn notice_json(id: &str) -> Value {
        json!({"id": id, "level": "info", "title": {"en": "Title"}, "body": {"en": "Body"}})
    }

    fn doc(notices: Vec<Value>) -> Value {
        json!({
            "schema": 1,
            "product": "MiRef",
            "public_key_id": crate::update::PUBLIC_KEY_ID,
            "published_at": 1_795_000_000u64,
            "notices": notices,
        })
    }

    #[test]
    fn shared_signing_vector_matches_the_publish_tool() {
        let mut root: Value = serde_json::from_str(VECTOR_CANONICAL).unwrap();
        let canonical = crate::update::canonical_bytes(&root).unwrap();
        assert_eq!(canonical, VECTOR_CANONICAL.as_bytes());
        assert_eq!(canonical_hex(&canonical), VECTOR_SHA256);

        let signature = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, VECTOR_SIGNATURE).unwrap();
        root.as_object_mut()
            .unwrap()
            .insert("signature".into(), Value::String(VECTOR_SIGNATURE.into()));
        let bytes = serde_json::to_vec(&root).unwrap();
        let list = verify_with_key(&bytes, &vector_key()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id(), "relay-maint-2026-12");
        assert_eq!(list[0].level(), Level::Warning);
        assert_eq!(list[0].title("vi"), "Bảo trì relay");
        assert_eq!(list[0].title("de"), "Relay maintenance");
        assert_eq!(list[0].body("vi"), "Đồng bộ có thể tạm dừng \"một lúc\".");
        assert_eq!(list[0].link(), Some("https://miref.e18.us/"));
        assert!(list[0].applies("macos", Some(&semver::Version::parse("0.2.0").unwrap())));
        assert!(!list[0].applies("linux", Some(&semver::Version::parse("0.2.0").unwrap())));

        // One flipped byte anywhere in the signed bytes fails `verify_strict`.
        let mut flipped = canonical.clone();
        let last = flipped.len() - 2;
        flipped[last] ^= 0x01;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&vector_key()).unwrap();
        let signature = ed25519_dalek::Signature::from_slice(&signature).unwrap();
        assert!(key.verify_strict(&canonical, &signature).is_ok());
        assert!(key.verify_strict(&flipped, &signature).is_err());

        // A build without the pinned key fails closed.
        assert!(verify(&bytes).is_err());
    }

    #[test]
    fn a_document_is_accepted_or_rejected_as_a_whole() {
        assert!(verify_with_key(&signed_doc(doc(vec![notice_json("rel-1")])), &vector_key()).is_ok());
        assert!(verify_with_key(&signed_doc(doc(vec![])), &vector_key()).unwrap().is_empty());

        let over_long = "x".repeat(MAX_TITLE_CHARS + 1);
        let mut bad_id = notice_json("Bad Id");
        bad_id["id"] = json!("Bad Id");
        let mut missing_en = notice_json("rel-1");
        missing_en["title"] = json!({"vi": "Chỉ tiếng Việt"});
        let mut http_link = notice_json("rel-1");
        http_link["link"] = json!("http://miref.e18.us/");
        let mut long_text = notice_json("rel-1");
        long_text["title"] = json!({ "en": over_long });
        let mut control = notice_json("rel-1");
        control["body"] = json!({"en": "Line\u{7}bell"});
        let mut schema_two = doc(vec![notice_json("rel-1")]);
        schema_two["schema"] = json!(2);
        let mut other_product = doc(vec![notice_json("rel-1")]);
        other_product["product"] = json!("Other");
        let mut other_key = doc(vec![notice_json("rel-1")]);
        other_key["public_key_id"] = json!("miref-release-0");
        let mut missing_published = doc(vec![notice_json("rel-1")]);
        missing_published.as_object_mut().unwrap().remove("published_at");
        let mut negative_published = doc(vec![notice_json("rel-1")]);
        negative_published["published_at"] = json!(-1);
        let mut hostless_link = notice_json("rel-1");
        hostless_link["link"] = json!("https://");
        let mut credential_link = notice_json("rel-1");
        credential_link["link"] = json!("https://user:pass@miref.e18.us/");
        let mut huge_version = notice_json("rel-1");
        huge_version["min_version"] = json!("999999999999999999999.0.0");
        let mut bad_level = notice_json("rel-1");
        bad_level["level"] = json!("critical");
        let four = vec![notice_json("a"), notice_json("b"), notice_json("c"), notice_json("d")];
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("bad id", signed_doc(doc(vec![bad_id]))),
            ("duplicate id", signed_doc(doc(vec![notice_json("rel-1"), notice_json("rel-1")]))),
            ("missing en", signed_doc(doc(vec![missing_en]))),
            ("http link", signed_doc(doc(vec![http_link]))),
            ("hostless link", signed_doc(doc(vec![hostless_link]))),
            ("credential link", signed_doc(doc(vec![credential_link]))),
            ("over-long text", signed_doc(doc(vec![long_text]))),
            ("control character", signed_doc(doc(vec![control]))),
            ("four notices", signed_doc(doc(four))),
            ("schema 2", signed_doc(schema_two)),
            ("other product", signed_doc(other_product)),
            ("other key id", signed_doc(other_key)),
            ("no published_at", signed_doc(missing_published)),
            ("negative published_at", signed_doc(negative_published)),
            ("version number over u64", signed_doc(doc(vec![huge_version]))),
            ("bad level", signed_doc(doc(vec![bad_level]))),
        ];
        for (name, bytes) in cases {
            assert!(verify_with_key(&bytes, &vector_key()).is_err(), "{name} must be rejected");
        }

        // Inputs that are not a document at all.
        assert!(verify_with_key(b"[]", &vector_key()).is_err());
        assert!(verify_with_key(b"{", &vector_key()).is_err());
        assert!(verify_with_key(&vec![b' '; MAX_NOTICE_BYTES + 1], &vector_key()).is_err());

        // A tampered signed document is rejected even when its JSON is intact.
        let mut tampered = signed_doc(doc(vec![notice_json("rel-1")]));
        let position = tampered.windows(7).position(|window| window == b"\"Title\"").unwrap() + 2;
        tampered[position] = b'A';
        assert!(verify_with_key(&tampered, &vector_key()).is_err());

        // A zero verification key never accepts anything.
        assert!(verify_with_key(&signed_doc(doc(vec![])), &[0; 32]).is_err());
    }

    #[test]
    fn filters_cover_platforms_versions_pre_releases_and_time_windows() {
        let version = |text: &str| semver::Version::parse(text).unwrap();
        let bounded = Notice {
            id: "rel-1".into(),
            level: Level::Info,
            title: BTreeMap::from([("en".into(), "Title".to_string()), ("vi".into(), "Tiêu đề".into())]),
            body: BTreeMap::from([("en".into(), "Body".into())]),
            link: None,
            platforms: Some(vec!["macos".into()]),
            min: Some(version("0.2.0-beta.20")),
            max: Some(version("0.3.0")),
            starts: Some(100),
            expires: Some(200),
        };
        assert!(bounded.applies("macos", Some(&version("0.2.0-beta.20"))), "min bound is inclusive");
        assert!(!bounded.applies("macos", Some(&version("0.2.0-beta.19"))), "pre-release order is semver order");
        assert!(bounded.applies("macos", Some(&version("0.2.0"))));
        assert!(bounded.applies("macos", Some(&version("0.3.0"))), "max bound is inclusive");
        assert!(!bounded.applies("macos", Some(&version("0.3.1"))));
        assert!(!bounded.applies("windows", Some(&version("0.2.0"))));
        assert!(!bounded.applies("beos", Some(&version("0.2.0"))), "unknown platform matches no device");
        assert!(!bounded.applies("macos", None), "no version means no ranged notice");

        let unbounded = sample("plain", Level::Info, None, None, None);
        assert!(unbounded.applies("linux", None));

        assert!(!bounded.active_at(99_999));
        assert!(bounded.active_at(100_000));
        assert!(bounded.active_at(199_999));
        assert!(!bounded.active_at(200_000));
        assert!(unbounded.active_at(u64::MAX), "no time window is always active");

        assert_eq!(bounded.title("vi"), "Tiêu đề");
        assert_eq!(bounded.title("de"), "Title", "missing locale falls back to English");
    }

    #[test]
    fn notify_state_round_trips_and_keeps_every_id() {
        let mut state = NotifyState::default();
        state.mark_update("0.3.0 Beta 1");
        state.mark_notice("rel-1");
        state.dismiss("rel-1");
        assert_eq!(NotifyState::from_json(&state.to_json()), state);
        assert!(state.update_notified("0.3.0 Beta 1"));
        assert!(state.notice_notified("rel-1"));
        assert!(state.is_dismissed("rel-1"));

        // Only a signed file can add ids (at most three per file), so the state has no cap.
        for n in 0..100 {
            state.dismiss(&format!("notice-{n}"));
            state.mark_notice(&format!("notice-{n}"));
        }
        let reloaded = NotifyState::from_json(&state.to_json());
        assert_eq!(reloaded.dismissed.len(), 101);
        assert_eq!(reloaded.notified.len(), 101);

        // Missing or damaged state is empty and is rewritten on the next change.
        assert_eq!(NotifyState::from_json(b""), NotifyState::default());
        assert_eq!(NotifyState::from_json(b"{\"notified\": 7}"), NotifyState::default());
    }

    #[test]
    fn visible_and_select_banner_follow_dismissals_news_and_level() {
        let list = vec![
            sample("info-1", Level::Info, None, None, None),
            sample("warn-1", Level::Warning, None, None, None),
            sample("warn-2", Level::Warning, None, None, None),
        ];
        assert_eq!(visible(&list, &NotifyState::default(), true), list);
        assert!(visible(&list, &NotifyState::default(), false).is_empty(), "news off hides every notice");

        let mut dismissed = NotifyState::default();
        dismissed.dismiss("info-1");
        assert_eq!(visible(&list, &dismissed, true).len(), 2);
        assert_eq!(visible(&list, &dismissed, false).len(), 0);

        let now = 1_000_000u64;
        assert_eq!(select_banner(&list, now).unwrap().id(), "warn-1", "warnings first, then feed order");
        let mut dismissed_warning = NotifyState::default();
        dismissed_warning.dismiss("warn-1");
        let remaining = visible(&list, &dismissed_warning, true);
        assert_eq!(select_banner(&remaining, now).unwrap().id(), "warn-2");

        let expired = vec![sample("warn-1", Level::Warning, None, Some(1), Some(2)), sample("info-1", Level::Info, None, None, None)];
        assert_eq!(select_banner(&expired, now).unwrap().id(), "info-1");
        assert!(select_banner(&expired, 3_000).unwrap().id() == "info-1");
        assert!(select_banner(&vec![sample("gone", Level::Info, None, Some(1), Some(2))], now).is_none());
    }

    #[test]
    fn os_notes_follow_version_level_focus_and_once_per_id() {
        let available = UpdateStatus::Available {
            version: "0.3.0".into(),
            notes: "# Notes\n- One fix.".into(),
            download_url: "https://miref.e18.us/a.dmg".into(),
            changelog_url: "https://miref.e18.us/a.md".into(),
        };
        let mut state = NotifyState::default();
        let note = update_note(&available, &state, true, false).unwrap();
        assert_eq!(note.key, "update:0.3.0");
        assert_eq!(note.title, "MiRef 0.3.0 is available");
        assert!(!note.body.is_empty());

        assert!(update_note(&available, &state, false, false).is_none(), "toggle off");
        assert!(update_note(&available, &state, true, true).is_none(), "window focused");

        // Delivered while `Available`; the same version is not notified again when `Ready`.
        state.mark_update("0.3.0");
        assert!(update_note(&available, &state, true, false).is_none());
        let ready = UpdateStatus::Ready { version: "0.3.0".into(), notes: String::new() };
        assert!(update_note(&ready, &state, true, false).is_none());
        let newer = UpdateStatus::Ready { version: "0.4.0".into(), notes: String::new() };
        assert_eq!(update_note(&newer, &state, true, false).unwrap().title, "MiRef 0.4.0 is ready to install");

        for other in [UpdateStatus::UpToDate, UpdateStatus::Checking, UpdateStatus::Failed("offline".into())] {
            assert!(update_note(&other, &state, true, false).is_none());
        }

        let now = 1_000_000;
        let list = vec![
            Notice { platforms: None, min: None, max: None, ..sample("warn-1", Level::Warning, None, None, None) },
            sample("info-1", Level::Info, None, None, None),
            sample("later", Level::Warning, None, Some(2_000), None),
        ];
        let notes = notice_notes(&list, &state, true, false, now, "vi");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].key, "notice:warn-1");
        assert_eq!(notes[0].title, "Tiêu đề warn-1");
        assert_eq!(notes[0].body, "First line of warn-1", "body is the first line only");
        assert!(notice_notes(&list, &state, false, false, now, "vi").is_empty(), "toggle off");
        assert!(notice_notes(&list, &state, true, true, now, "vi").is_empty(), "window focused");

        let mut notified = state.clone();
        notified.mark_notice("warn-1");
        assert!(notice_notes(&list, &notified, true, false, now, "vi").is_empty(), "once per id");
    }

    #[test]
    fn urls_allow_https_and_loopback_http_only() {
        for allowed in ["https://miref.e18.us/notice.json", "http://127.0.0.1:8080/notice.json", "http://localhost/notice.json"] {
            assert!(url_allowed(allowed), "{allowed}");
        }
        for rejected in [
            "https://",
            "https:///notice.json",
            "https://?x=1",
            "https://miref.e18.us/notice.json?id=1",
            "https://miref.e18.us/notice.json#frag",
            "https://user:pass@miref.e18.us/notice.json",
            "http://miref.e18.us/notice.json",
            "http://127.0.0.2/notice.json",
            "http://127.0.0.1:99999/notice.json",
            "http://127.0.0.1:0/notice.json",
            "http://localhost:abc/notice.json",
            "ftp://miref.e18.us/notice.json",
            "https://miref.e18.us/notice .json",
            "",
        ] {
            assert!(!url_allowed(rejected), "{rejected}");
        }
    }

    #[test]
    fn texts_are_shown_trimmed_and_notifications_skip_blank_lines() {
        let mut padded = notice_json("rel-1");
        padded["title"] = json!({"en": "  Relay maintenance  "});
        padded["body"] = json!({"en": "\nSync may pause.\n\nLocal boards keep working.\n"});
        let list = verify_with_key(&signed_doc(doc(vec![padded])), &vector_key()).unwrap();
        assert_eq!(list[0].title("en"), "Relay maintenance");
        assert_eq!(list[0].body("en"), "Sync may pause.\n\nLocal boards keep working.");
        assert_eq!(list[0].title("de"), "Relay maintenance", "the English fallback is trimmed too");

        // The notification body is the first non-empty line, so a leading newline cannot empty it.
        let mut notice = sample("warn-1", Level::Warning, None, None, None);
        notice.body = BTreeMap::from([(
            "en".to_owned(),
            "\n\nSync may pause on 5 Dec.\nLocal boards keep working.".to_owned(),
        )]);
        let notes = notice_notes(&[notice], &NotifyState::default(), true, false, 0, "en");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body, "Sync may pause on 5 Dec.");
    }

    #[test]
    fn canonical_order_matches_the_publish_tool_on_unknown_fields() {
        // Shared with `scripts/tests/publish_notice.test.cjs`: array-index keys ("10" before "2"),
        // a key that sorts before "0", and "__proto__" (a plain JS object would reorder or drop all
        // three). Both sides must reproduce the same canonical bytes byte for byte.
        const SHARED_CANONICAL: &str = r#"{"-a":"x","0":"y","10":"a","2":"b","__proto__":1,"notices":[{"body":{"en":"Sync may pause.\nLocal boards keep working."},"expires_at":1796000000,"id":"relay-maint-2026-12","level":"warning","starts_at":1795000000,"title":{"en":"Relay maintenance"}}],"product":"MiRef","public_key_id":"miref-release-1","published_at":1795000000,"schema":1}"#;
        let root: Value = serde_json::from_str(SHARED_CANONICAL).unwrap();
        assert_eq!(crate::update::canonical_bytes(&root).unwrap(), SHARED_CANONICAL.as_bytes());
    }

    #[test]
    fn banner_tick_redraws_at_start_and_expiry_boundaries_only() {
        let (mut core, _, now) = setup();
        core.media.notices = vec![sample("rel-1", Level::Info, None, Some(1_000), Some(2_000))];

        now.set(999_999);
        assert!(banner_tick(&mut core).is_empty());
        assert_eq!(core.media.notice_shown, None);

        now.set(1_000_000);
        assert_eq!(banner_tick(&mut core), vec![Effect::View]);
        assert_eq!(core.media.notice_shown.as_deref(), Some("rel-1"));

        now.set(1_500_000);
        assert!(banner_tick(&mut core).is_empty(), "nothing changes inside the window");

        now.set(2_000_000);
        assert_eq!(banner_tick(&mut core), vec![Effect::View]);
        assert_eq!(core.media.notice_shown, None);
    }

    #[test]
    fn notices_event_and_news_toggle_are_wired_into_the_core() {
        let (mut core, _, _) = setup();
        let list = vec![sample("rel-1", Level::Warning, None, None, None)];
        let effects = core.dispatch(crate::Event::Notices(list.clone()), &Default::default());
        assert_eq!(core.media.notices, list);
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.media.notice_shown.as_deref(), Some("rel-1"));

        // Turning the news toggle either way asks the shell for a refresh.
        let effects = core.dispatch(crate::Event::Set("notifyNews".into(), crate::settings::Value::Bool(false)), &Default::default());
        assert!(effects.contains(&Effect::CheckNotices), "{effects:?}");
        assert_eq!(core.settings.get("notifyNews"), Some(&crate::settings::Value::Bool(false)));
        let effects = core.dispatch(crate::Event::Set("notifyNews".into(), crate::settings::Value::Bool(true)), &Default::default());
        assert!(effects.contains(&Effect::CheckNotices), "turning news back on refreshes too: {effects:?}");
        assert_eq!(core.settings.get("notifyNews"), Some(&crate::settings::Value::Bool(true)));

        // A build without software updates never fetches notices, so the toggle asks for nothing.
        core.set_capabilities(crate::Capabilities::viewer());
        let effects = core.dispatch(crate::Event::Set("notifyNews".into(), crate::settings::Value::Bool(false)), &Default::default());
        assert!(!effects.contains(&Effect::CheckNotices), "{effects:?}");

        // The default is on for both toggles.
        let (fresh, _, _) = setup();
        assert_eq!(fresh.settings.get("notifyUpdates"), Some(&crate::settings::Value::Bool(true)));
        assert_eq!(fresh.settings.get("notifyNews"), Some(&crate::settings::Value::Bool(true)));
    }

    #[test]
    fn show_update_replays_the_status_and_puts_the_update_card_first() {
        let (mut core, _, _) = setup();
        let status = UpdateStatus::Ready { version: "0.3.0".into(), notes: "Install on restart.".into() };
        let effects = core.dispatch(crate::Event::ShowUpdate(status.clone()), &Default::default());
        assert!(effects.contains(&Effect::View));
        assert_eq!(*core.settings.update_status(), status);
        assert_eq!(core.dialog, Some(crate::ui::Panel::About));
        assert!(core.media.about_update_first);

        let tree = crate::panels::about::build(&core).unwrap();
        let dialog = match &tree.widget {
            crate::ui::Widget::Dialog { .. } => &tree,
            _ => panic!("About is a dialog"),
        };
        assert_eq!(dialog.children[0].id, "about:hero");
        assert_eq!(dialog.children[2].id, "about:update", "the update section comes right after the hero and its rule");

        // Closing About clears the flag so the next opening uses the normal order.
        crate::panels::about::handle(&mut core, "about:done", crate::ui::Value::Click);
        assert!(!core.media.about_update_first);
        core.dialog = Some(crate::ui::Panel::About);
        let tree = crate::panels::about::build(&core).unwrap();
        let position = tree.children.iter().position(|child| child.id == "about:update").unwrap();
        assert_eq!(position, 2, "the update section always sits right under the hero");
        assert!(!core.media.about_update_first);

        // Any other close path also drops the promotion: a profile change closes About from outside
        // the About handler.
        core.dispatch(crate::Event::ShowUpdate(UpdateStatus::Ready { version: "0.3.1".into(), notes: String::new() }), &Default::default());
        assert!(core.media.about_update_first);
        core.set_capabilities(crate::Capabilities::viewer());
        assert_eq!(core.dialog, None);
        assert!(!core.media.about_update_first);

        // A viewer without help dialogs applies the status but opens nothing.
        core.set_capabilities(crate::Capabilities::viewer());
        let effects = core.dispatch(crate::Event::ShowUpdate(UpdateStatus::Available {
            version: "0.4.0".into(),
            notes: String::new(),
            download_url: "https://miref.e18.us/a.dmg".into(),
            changelog_url: "https://miref.e18.us/a.md".into(),
        }), &Default::default());
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.dialog, None);
        assert!(!core.media.about_update_first);
    }
}
