//! Signed release manifest verification and release-notes helpers (wasm-clean).
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use serde_json::Value;

/// Signed macOS update feed URL.
pub const FEED_MACOS: &str = "https://miref.e18.us/update-studio-macos.json";
/// Signed Windows update feed URL.
pub const FEED_WINDOWS: &str = "https://miref.e18.us/update-studio-windows.json";
/// Signed Linux update feed URL (unused while self-updates are disabled on Linux).
pub const FEED_LINUX: &str = "https://miref.e18.us/update-studio-linux.json";
/// Display label for a release version: `0.2.0-beta.4` becomes `0.2.0 Beta 4`; other versions are shown as they are.
/// Turn a [`version_label`] back into the release version: "0.2.0 Beta 62" -> "0.2.0-beta.62".
/// A raw version passes through unchanged.
pub fn version_from_label(label: &str) -> String {
    let mut parts = label.split_whitespace();
    let Some(core) = parts.next() else { return String::new() };
    match parts.next() {
        Some(tag) => {
            let rest: Vec<&str> = parts.collect();
            let tag = tag.to_lowercase();
            if rest.is_empty() { format!("{core}-{tag}") } else { format!("{core}-{tag}.{}", rest.join(".")) }
        }
        None => core.to_owned(),
    }
}

#[cfg(test)]
#[test]
fn version_label_round_trips() {
    for raw in ["0.2.0-beta.62", "0.2.0-build5", "1.0.0", "0.3.0-rc.1.2"] {
        assert_eq!(version_from_label(&version_label(raw)), raw);
    }
}

pub fn version_label(raw: &str) -> String {
    match raw.split_once('-') {
        Some((core, pre)) => {
            let mut parts = pre.split('.');
            let tag = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            let mut chars = tag.chars();
            let tag = match chars.next() {
                Some(c) => c.to_uppercase().chain(chars).collect::<String>(),
                None => return raw.to_owned(),
            };
            if rest.is_empty() { format!("{core} {tag}") } else { format!("{core} {tag} {}", rest.join(".")) }
        }
        None => raw.to_owned(),
    }
}

/// Target platform identifier in macOS manifests.
pub const PLATFORM_MACOS: &str = "macos-universal";
/// Target platform identifier in Windows manifests.
pub const PLATFORM_WINDOWS: &str = "windows-x86_64";
/// Target platform identifier in Linux manifests.
#[cfg(target_arch = "aarch64")]
pub const PLATFORM_LINUX: &str = "linux-aarch64";
/// Target platform identifier in Linux manifests.
#[cfg(not(target_arch = "aarch64"))]
pub const PLATFORM_LINUX: &str = "linux-x86_64";
/// Expected signing key identifier.
pub const PUBLIC_KEY_ID: &str = "miref-release-1";
/// Maximum accepted manifest JSON size in bytes.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Maximum accepted release archive size in bytes.
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum accepted release notes text size in bytes.
pub const MAX_NOTES_BYTES: usize = 64 * 1024;

/// Compile-time pinned Ed25519 release public key. Fails closed (`[0; 32]`) until provisioned.
pub const RELEASE_PUBLIC_KEY: [u8; 32] = match option_env!("MIREF_RELEASE_PUBLIC_KEY_HEX") {
    Some(key) => parse_public_key(key),
    None => [0; 32],
};

/// Build number compiled into this binary (`MIREF_BUILD`, defaulting to `1`).
pub const fn current_build() -> u64 {
    match option_env!("MIREF_BUILD") {
        None => 1,
        Some(value) => {
            let bytes = value.as_bytes();
            assert!(!bytes.is_empty(), "MIREF_BUILD must be a positive integer");
            let mut n = 0u64;
            let mut i = 0;
            while i < bytes.len() {
                assert!(bytes[i] >= b'0' && bytes[i] <= b'9', "MIREF_BUILD must be a positive integer");
                n = match n.checked_mul(10) {
                    Some(v) => v,
                    None => panic!("MIREF_BUILD overflow"),
                };
                n = match n.checked_add((bytes[i] - b'0') as u64) {
                    Some(v) => v,
                    None => panic!("MIREF_BUILD overflow"),
                };
                i += 1;
            }
            assert!(n > 0, "MIREF_BUILD must be positive");
            n
        }
    }
}

/// Parse a 64-character hexadecimal Ed25519 public key at compile time.
pub const fn parse_public_key(key: &str) -> [u8; 32] {
    const fn nibble(b: u8) -> u8 {
        match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => panic!("invalid public key hex"),
        }
    }
    assert!(key.len() == 64, "public key must be 32 bytes of hex");
    let bytes = key.as_bytes();
    let mut output = [0; 32];
    let mut i = 0;
    while i < 32 {
        output[i] = nibble(bytes[i * 2]) * 16 + nibble(bytes[i * 2 + 1]);
        i += 1;
    }
    output
}

/// A cryptographically verified release manifest ready for download or install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRelease {
    /// Release version string (semver).
    pub version: String,
    /// Monotonic release build number.
    pub build: u64,
    /// Target platform (`macos-universal` or `windows-x86_64`).
    pub platform: String,
    /// Verified release archive download URL (`https://miref.e18.us/releases/...`).
    pub url: String,
    /// Exact archive byte length.
    pub size: u64,
    /// Expected archive SHA-256 digest.
    pub sha256: [u8; 32],
    /// Verified release notes URL (`https://miref.e18.us/releases/...`).
    pub changelog_url: String,
    /// Optional inline release notes included in the signed manifest.
    pub notes: String,
}

/// Where signed release files may live: the site itself, or the R2 download bucket behind `dl.e18.us`.
pub const RELEASE_PREFIXES: [&str; 2] = ["https://miref.e18.us/releases/", "https://dl.e18.us/miref/releases/"];

/// Return whether `url` points strictly to an HTTPS release artifact in one of [`RELEASE_PREFIXES`].
pub fn is_allowed_release_url(url: &str) -> bool {
    let Some(rest) = RELEASE_PREFIXES.iter().find_map(|p| url.strip_prefix(p)) else {
        return false;
    };
    if rest.is_empty()
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || rest.contains(['?', '#', '\\', '@', ':'])
    {
        return false;
    }
    !rest.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// Canonical JSON bytes signed by `scripts/sign_studio_release.cjs` (sorted keys, root `signature`
/// omitted). Written by hand so the bytes never depend on serde_json's `preserve_order` feature, which
/// the desktop app's dependencies turn on.
pub fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    let map = value.as_object().context("manifest must be an object")?;
    let mut keys: Vec<&String> = map.keys().filter(|k| *k != "signature").collect();
    keys.sort();
    Ok(write_object(map, &keys))
}

/// The bytes 0.2.0 Beta 4 signed and checked: with `preserve_order` on, removing `signature` from the
/// sorted keys moved the last key into its place. Accepted as a fallback so Beta 4 can still update.
pub fn legacy_swap_order_bytes(value: &Value) -> Result<Vec<u8>> {
    let map = value.as_object().context("manifest must be an object")?;
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    if let Some(i) = keys.iter().position(|k| *k == "signature") {
        keys.swap_remove(i);
    }
    Ok(write_object(map, &keys))
}

fn write_object(map: &serde_json::Map<String, Value>, keys: &[&String]) -> Vec<u8> {
    fn write(value: &Value, out: &mut Vec<u8>) {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.extend(write_object(map, &keys));
            }
            Value::Array(items) => {
                out.push(b'[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    write(item, out);
                }
                out.push(b']');
            }
            other => out.extend(serde_json::to_vec(other).unwrap_or_default()),
        }
    }
    let mut out = vec![b'{'];
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend(serde_json::to_vec(key).unwrap_or_default());
        out.push(b':');
        write(&map[key.as_str()], &mut out);
    }
    out.push(b'}');
    out
}

fn valid_semver(version: &str) -> bool {
    if version.is_empty() || version.len() > 64 {
        return false;
    }
    let (core, rest) = match version.split_once(['-', '+']) {
        Some((c, r)) if !r.is_empty() => (c, Some(r)),
        Some(_) => return false,
        None => (version, None),
    };
    let mut parts = core.split('.');
    let Some((a, b, c)) = parts.next().zip(parts.next()).zip(parts.next()).map(|((a, b), c)| (a, b, c)) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let valid_num = |s: &str| !s.is_empty() && s.bytes().all(|ch| ch.is_ascii_digit()) && (s.len() == 1 || !s.starts_with('0'));
    if !valid_num(a) || !valid_num(b) || !valid_num(c) {
        return false;
    }
    rest.is_none_or(|r| r.bytes().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-' | b'+')))
}

/// Verify a signed manifest against the compile-time pinned public key.
/// Returns `Ok(None)` when the signed manifest is authentic but not newer than `current_build`.
pub fn verify_manifest(bytes: &[u8], current_build: u64, platform: &str) -> Result<Option<VerifiedRelease>> {
    ensure!(RELEASE_PUBLIC_KEY != [0; 32], "release verification key is not provisioned");
    verify_manifest_with_key(bytes, current_build, platform, &RELEASE_PUBLIC_KEY)
}

/// Verify a signed manifest against `key`, authenticating before comparing build numbers.
pub fn verify_manifest_with_key(
    bytes: &[u8],
    current_build: u64,
    platform: &str,
    key: &[u8; 32],
) -> Result<Option<VerifiedRelease>> {
    ensure!(bytes.len() <= MAX_MANIFEST_BYTES, "manifest too large");
    #[derive(Deserialize)]
    struct Wire {
        schema: u32,
        product: String,
        platform: String,
        version: String,
        build: u64,
        url: String,
        size: u64,
        sha256: String,
        signature: String,
        public_key_id: String,
        changelog_url: String,
        #[serde(default)]
        notes: String,
    }
    let value: Value = serde_json::from_slice(bytes)?;
    let w: Wire = serde_json::from_value(value.clone())?;
    ensure!(
        w.schema == 1
            && w.build > 0
            && matches!(w.product.as_str(), "MiRef" | "MiRef Studio")
            && w.platform == platform,
        "unsupported release"
    );
    ensure!(valid_semver(&w.version), "invalid release version");
    ensure!(w.size > 0 && w.size <= MAX_ARCHIVE_BYTES, "invalid archive size");
    ensure!(w.public_key_id == PUBLIC_KEY_ID, "unknown release key");
    ensure!(
        is_allowed_release_url(&w.url) && is_allowed_release_url(&w.changelog_url),
        "release URL must use the release HTTPS origin"
    );
    ensure!(
        w.sha256.len() == 64 && w.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid SHA-256"
    );
    let mut sha256 = [0u8; 32];
    for (i, b) in sha256.iter_mut().enumerate() {
        *b = u8::from_str_radix(&w.sha256[i * 2..i * 2 + 2], 16)?;
    }
    let signature = STANDARD.decode(&w.signature)?;
    let (key, signature) = (VerifyingKey::from_bytes(key)?, Signature::from_slice(&signature)?);
    if key.verify_strict(&canonical_bytes(&value)?, &signature).is_err() {
        key.verify_strict(&legacy_swap_order_bytes(&value)?, &signature)?;
    }
    if w.build <= current_build {
        return Ok(None);
    }
    Ok(Some(VerifiedRelease {
        version: w.version,
        build: w.build,
        platform: w.platform,
        url: w.url,
        size: w.size,
        sha256,
        changelog_url: w.changelog_url,
        notes: clean_notes(&w.notes),
    }))
}

/// Normalize raw changelog/notes text for display inside the About dialog.
pub fn clean_notes(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if lines.last().is_some_and(|prev: &String| !prev.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        lines.push(trimmed.to_owned());
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let joined = lines.join("\n");
    joined.chars().take(2000).collect()
}

/// Extract a concise single-line summary from release notes, skipping Markdown heading markers.
pub fn summary_line(notes: &str) -> String {
    for line in notes.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.trim_start_matches(['-', '*', '•']).trim();
        if !cleaned.is_empty() {
            return cleaned.chars().take(180).collect();
        }
    }
    notes.lines().map(str::trim).find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches('#').trim().chars().take(180).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    fn sign(mut value: Value, key: &SigningKey) -> Vec<u8> {
        let canonical = canonical_bytes(&value).unwrap();
        value["signature"] = STANDARD.encode(key.sign(&canonical).to_bytes()).into();
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn signed_bytes_are_sorted_and_beta4_order_still_verifies() {
        let value = json!({"version": "1", "size": 2, "signature": "x", "build": 3, "a": {"z": 1, "b": [2, 1]}});
        assert_eq!(canonical_bytes(&value).unwrap(), br#"{"a":{"b":[2,1],"z":1},"build":3,"size":2,"version":"1"}"#);
        assert_eq!(
            legacy_swap_order_bytes(&value).unwrap(),
            br#"{"a":{"b":[2,1],"z":1},"build":3,"version":"1","size":2}"#
        );
        // A manifest signed over the Beta 4 order verifies too.
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let mut raw = json!({
            "schema": 1, "product": "MiRef Studio", "platform": "macos-universal", "version": "0.2.0-beta.5",
            "build": 5, "url": "https://miref.e18.us/releases/MiRef-0.2.0-beta.5-macos.dmg", "size": 1024,
            "sha256": "a".repeat(64), "public_key_id": "miref-release-1",
            "changelog_url": "https://miref.e18.us/releases/0.2.0-beta.5/changelog.md", "signature": ""
        });
        raw["signature"] = STANDARD.encode(key.sign(&legacy_swap_order_bytes(&raw).unwrap()).to_bytes()).into();
        let bytes = serde_json::to_vec(&raw).unwrap();
        let pubkey = key.verifying_key().to_bytes();
        assert_eq!(verify_manifest_with_key(&bytes, 4, PLATFORM_MACOS, &pubkey).unwrap().unwrap().build, 5);
    }

    #[test]
    fn verify_manifest_checks_signature_origin_and_build() {
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let pubkey = key.verifying_key().to_bytes();
        let raw = json!({
            "schema": 1,
            "product": "MiRef",
            "platform": "macos-universal",
            "version": "0.2.0-beta.4",
            "build": 5,
            "url": "https://miref.e18.us/releases/MiRef-0.2.0-build5-macos.dmg",
            "size": 1024,
            "sha256": "a".repeat(64),
            "public_key_id": "miref-release-1",
            "changelog_url": "https://miref.e18.us/releases/0.2.0-build5/changelog.md",
            "notes": "# MiRef 0.2.0 Beta 4\n- Faster PureRef import.\n- Lower texture memory."
        });
        let signed = sign(raw.clone(), &key);

        let verified = verify_manifest_with_key(&signed, 4, PLATFORM_MACOS, &pubkey).unwrap().unwrap();
        assert_eq!(verified.version, "0.2.0-beta.4");
        assert_eq!(verified.build, 5);
        assert_eq!(summary_line(&verified.notes), "Faster PureRef import.");
        assert!(verify_manifest_with_key(&signed, 5, PLATFORM_MACOS, &pubkey).unwrap().is_none());

        // Tampering is rejected even when current_build is already higher.
        let mut tampered: Value = serde_json::from_slice(&signed).unwrap();
        tampered["version"] = "0.2.0-beta.5".into();
        assert!(verify_manifest_with_key(&serde_json::to_vec(&tampered).unwrap(), 99, PLATFORM_MACOS, &pubkey).is_err());

        // Untrusted origin is rejected even if signed.
        let mut bad_url = raw;
        bad_url["url"] = "https://evil.example/releases/a.dmg".into();
        assert!(verify_manifest_with_key(&sign(bad_url, &key), 1, PLATFORM_MACOS, &pubkey).is_err());
    }

    #[test]
    fn version_label_reads_like_the_product() {
        assert_eq!(version_label("0.2.0-beta.4"), "0.2.0 Beta 4");
        assert_eq!(version_label("0.2.0"), "0.2.0");
        assert_eq!(version_label("0.2.0 Beta 3"), "0.2.0 Beta 3");
    }
}
