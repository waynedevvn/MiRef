//! Google ID token verification and per-account pseudonym hashing (spec §14.4).
//!
//! Tokens are verified completely (RS256 signature, issuer, audience, nonce bound to the
//! QUIC peer's node id, verified email, expiry and age) before deriving the 16-byte keyed
//! account hash. Tokens and raw claims are dropped immediately and never logged.

use anyhow::{Context, Result, anyhow, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ref_keep::encode_hex;
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

/// Google's published OAuth2 JWKS endpoint.
pub const GOOGLE_CERTS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
/// Maximum accepted age of an ID token since `iat` (matches `ref_core::access`).
pub const TOKEN_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
/// Maximum accepted JWT byte length (matches `ref_core::access`).
pub const MAX_TOKEN_BYTES: usize = 32 * 1024;
/// Maximum accepted JWKS JSON byte length (matches `ref_core::access`).
pub const MAX_CERTS_BYTES: usize = 256 * 1024;
/// How often Google's signing keys are refreshed over HTTPS in production.
pub const CERTS_REFRESH_INTERVAL: Duration = Duration::from_secs(3600);
/// Retry interval if the initial HTTPS cert fetch fails.
pub const CERTS_RETRY_INTERVAL: Duration = Duration::from_secs(30);

const CLOCK_SKEW_SECS: i64 = 300;
const MISS_REFRESH_COOLDOWN: Duration = Duration::from_secs(60);

/// Configuration for per-account Google ID token checks (`--accounts required`).
#[derive(Clone, Debug)]
pub struct AccountConfig {
    /// Accepted Google OAuth client id, or a comma-separated list of accepted client ids.
    pub client_id: String,
    pub account_key_path: PathBuf,
    /// Optional local JWKS file (`--certs`), for tests only. `None` fetches Google's URL.
    pub certs_path: Option<PathBuf>,
}

/// Split a comma-separated list of OAuth client ids, trimming whitespace, skipping empty entries,
/// and removing duplicates while preserving order.
pub fn parse_client_ids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for id in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !out.iter().any(|existing| existing == id) {
            out.push(id.to_owned());
        }
    }
    out
}

/// Static failure reasons for token verification (carries no token or claim data).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyError {
    TooLarge,
    Malformed,
    UnsupportedAlg,
    UnknownKey,
    BadSignature,
    WrongIssuer,
    WrongAudience,
    WrongNonce,
    EmailNotVerified,
    MissingSubject,
    Expired,
    TooOld,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::TooLarge => "ID token too large",
            Self::Malformed => "malformed ID token",
            Self::UnsupportedAlg => "unexpected token algorithm",
            Self::UnknownKey => "unknown signing key",
            Self::BadSignature => "invalid token signature",
            Self::WrongIssuer => "wrong issuer",
            Self::WrongAudience => "wrong audience",
            Self::WrongNonce => "token belongs to another device",
            Self::EmailNotVerified => "email not verified",
            Self::MissingSubject => "missing subject",
            Self::Expired => "token expired",
            Self::TooOld => "token too old",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for VerifyError {}

/// Compute the Google ID token nonce for a node id string (matches `ref_core::access::identity_nonce`).
pub fn identity_nonce(node: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("miref-identity-v1:{node}").as_bytes()))
}

/// Compute the Google ID token nonce for a 32-byte Ed25519 node public key.
pub fn identity_nonce_for_key(node: &[u8; 32]) -> String {
    identity_nonce(&encode_hex(node))
}

/// Derive the 16-byte stored account pseudonym: `blake3_keyed(account_key, sub)[..16]`.
pub fn account_id(account_key: &[u8; 32], sub: &str) -> [u8; 16] {
    let hash = blake3::keyed_hash(account_key, sub.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&hash.as_bytes()[..16]);
    out
}

/// Load a 32-byte account HMAC/BLAKE3 key from `path`, or create one with mode `0600`.
pub fn load_or_create_account_key(path: &Path) -> Result<[u8; 32]> {
    if path.exists() {
        let bytes = fs::read(path).with_context(|| format!("reading account key {}", path.display()))?;
        let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            anyhow!("account key {} must be 32 bytes, got {}", path.display(), bytes.len())
        })?;
        return Ok(arr);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let key = ref_keep::keys::random32();
    write_secret_file(path, &key)?;
    Ok(key)
}

#[cfg(unix)]
fn write_secret_file(path: &Path, bytes: &[u8; 32]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating account key {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_secret_file(path: &Path, bytes: &[u8; 32]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("creating account key {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[derive(Deserialize)]
struct RawJwk {
    #[serde(default)]
    kid: String,
    #[serde(default)]
    kty: Option<String>,
    #[serde(default)]
    n: String,
    #[serde(default)]
    e: String,
}

#[derive(Deserialize)]
struct RawJwks {
    keys: Vec<RawJwk>,
}

/// Parsed set of RSA public keys indexed by JWK `kid`.
#[derive(Clone, Debug, Default)]
pub struct Jwks {
    keys: HashMap<String, RsaPublicKey>,
}

impl Jwks {
    /// Parse a JWKS JSON document (`{"keys": [...]}`).
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= MAX_CERTS_BYTES, "signing keys JSON too large");
        let raw: RawJwks = serde_json::from_slice(bytes).context("parsing JWKS JSON")?;
        let mut keys = HashMap::with_capacity(raw.keys.len());
        for jwk in raw.keys {
            if jwk.kty.as_deref().is_some_and(|k| k != "RSA") {
                continue;
            }
            ensure!(!jwk.kid.is_empty(), "JWK missing kid");
            let n_bytes = URL_SAFE_NO_PAD.decode(&jwk.n).context("invalid JWK modulus")?;
            let e_bytes = URL_SAFE_NO_PAD.decode(&jwk.e).context("invalid JWK exponent")?;
            let key = RsaPublicKey::new(
                BigUint::from_bytes_be(&n_bytes),
                BigUint::from_bytes_be(&e_bytes),
            )
            .context("invalid RSA public key")?;
            ensure!((256..=1024).contains(&key.size()), "invalid RSA key size");
            keys.insert(jwk.kid, key);
        }
        Ok(Self { keys })
    }

    /// Load a JWKS JSON file from disk (used with `--certs <file>` in tests).
    pub fn load_file(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("reading certs file {}", path.display()))?;
        Self::from_json(&bytes)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn get(&self, kid: &str) -> Option<&RsaPublicKey> {
        self.keys.get(kid)
    }
}

#[derive(Deserialize)]
struct JwtHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    kid: String,
}

#[derive(Deserialize)]
struct JwtClaims {
    iss: String,
    aud: String,
    iat: i64,
    exp: i64,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    email_verified: bool,
    #[serde(default)]
    sub: String,
}

/// Verifies Google ID tokens against a cached JWKS and derives per-account hashes.
pub struct AccountVerifier {
    client_ids: Vec<String>,
    account_key: [u8; 32],
    certs: RwLock<Jwks>,
    certs_url: Option<String>,
    last_refresh: Mutex<Option<Instant>>,
}

impl fmt::Debug for AccountVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountVerifier")
            .field("client_ids", &self.client_ids)
            .field("remote", &self.certs_url.is_some())
            .finish()
    }
}

impl AccountVerifier {
    /// Build a verifier from an in-memory JWKS (no remote refresh).
    /// `client_id` may be a single OAuth client id or a comma-separated list.
    pub fn from_jwks(client_id: String, account_key: [u8; 32], jwks: Jwks) -> Result<Self> {
        Self::from_jwks_many(parse_client_ids(&client_id), account_key, jwks)
    }

    /// Build a verifier from an explicit list of accepted OAuth client ids and an in-memory JWKS.
    pub fn from_jwks_many(
        client_ids: impl IntoIterator<Item = String>,
        account_key: [u8; 32],
        jwks: Jwks,
    ) -> Result<Self> {
        let mut parsed = Vec::new();
        for raw in client_ids {
            for id in parse_client_ids(&raw) {
                if !parsed.contains(&id) {
                    parsed.push(id);
                }
            }
        }
        ensure!(!parsed.is_empty(), "client_id must not be empty");
        Ok(Self {
            client_ids: parsed,
            account_key,
            certs: RwLock::new(jwks),
            certs_url: None,
            last_refresh: Mutex::new(None),
        })
    }

    /// Build a verifier from `--account-key`, `--client-id`, and optional `--certs`.
    pub fn from_config(cfg: &AccountConfig) -> Result<Self> {
        let client_ids = parse_client_ids(&cfg.client_id);
        ensure!(!client_ids.is_empty(), "--client-id must not be empty");
        let account_key = load_or_create_account_key(&cfg.account_key_path)?;
        if let Some(path) = &cfg.certs_path {
            let jwks = Jwks::load_file(path)?;
            Self::from_jwks_many(client_ids, account_key, jwks)
        } else {
            Ok(Self {
                client_ids,
                account_key,
                certs: RwLock::new(Jwks::default()),
                certs_url: Some(GOOGLE_CERTS_URL.to_owned()),
                last_refresh: Mutex::new(None),
            })
        }
    }

    /// True if this verifier fetches certs over HTTPS rather than using a static `--certs` file.
    pub fn uses_remote_certs(&self) -> bool {
        self.certs_url.is_some()
    }

    /// True if at least one signing key is currently loaded.
    pub fn has_certs(&self) -> bool {
        !self.certs.read().expect("certs rwlock poisoned").is_empty()
    }

    /// Replace the cached JWKS.
    pub fn update_jwks(&self, jwks: Jwks) {
        *self.certs.write().expect("certs rwlock poisoned") = jwks;
    }

    /// Fetch certs from the configured HTTPS URL and swap them into the cache. Only a successful
    /// fetch stamps the refresh time, so a failed one never delays the next on-miss refresh.
    pub async fn refresh_certs(&self) -> Result<()> {
        let Some(url) = self.certs_url.as_deref() else {
            return Ok(());
        };
        let jwks = fetch_certs_https(url).await?;
        self.update_jwks(jwks);
        *self.last_refresh.lock().expect("last_refresh mutex poisoned") = Some(Instant::now());
        Ok(())
    }

    /// Claims one on-miss refresh after an unknown `kid`: true at most once per cooldown, checked
    /// and stamped under one lock so concurrent misses start a single fetch.
    pub fn try_claim_miss_refresh(&self) -> bool {
        if self.certs_url.is_none() {
            return false;
        }
        let mut guard = self.last_refresh.lock().expect("last_refresh mutex poisoned");
        if guard.is_some_and(|last| last.elapsed() < MISS_REFRESH_COOLDOWN) {
            return false;
        }
        *guard = Some(Instant::now());
        true
    }

    /// Verify a Google ID token for `peer_node` at `now_secs` (Unix seconds).
    /// Returns the 16-byte keyed hash of `sub` on success. Never logs or echoes the token.
    pub fn verify(
        &self,
        token: &str,
        peer_node: &[u8; 32],
        now_secs: i64,
    ) -> std::result::Result<[u8; 16], VerifyError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(VerifyError::TooLarge);
        }
        let mut parts = token.split('.');
        let header_b64 = parts.next().ok_or(VerifyError::Malformed)?;
        let payload_b64 = parts.next().ok_or(VerifyError::Malformed)?;
        let sig_b64 = parts.next().ok_or(VerifyError::Malformed)?;
        if parts.next().is_some() {
            return Err(VerifyError::Malformed);
        }

        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|_| VerifyError::Malformed)?;
        let header: JwtHeader =
            serde_json::from_slice(&header_bytes).map_err(|_| VerifyError::Malformed)?;
        if header.alg != "RS256" {
            return Err(VerifyError::UnsupportedAlg);
        }
        if header.kid.is_empty() {
            return Err(VerifyError::Malformed);
        }

        let key = {
            let guard = self.certs.read().expect("certs rwlock poisoned");
            guard.get(&header.kid).cloned().ok_or(VerifyError::UnknownKey)?
        };

        let sig = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| VerifyError::BadSignature)?;
        let mut hasher = Sha256::new();
        hasher.update(header_b64.as_bytes());
        hasher.update(b".");
        hasher.update(payload_b64.as_bytes());
        let digest = hasher.finalize();
        key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &sig)
            .map_err(|_| VerifyError::BadSignature)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| VerifyError::Malformed)?;
        let claims: JwtClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| VerifyError::Malformed)?;

        if !matches!(
            claims.iss.as_str(),
            "accounts.google.com" | "https://accounts.google.com"
        ) {
            return Err(VerifyError::WrongIssuer);
        }
        if claims.aud.is_empty() || !self.client_ids.iter().any(|id| id == &claims.aud) {
            return Err(VerifyError::WrongAudience);
        }
        let expected_nonce = identity_nonce_for_key(peer_node);
        if claims.nonce != expected_nonce {
            return Err(VerifyError::WrongNonce);
        }
        if !claims.email_verified {
            return Err(VerifyError::EmailNotVerified);
        }
        if claims.sub.is_empty() {
            return Err(VerifyError::MissingSubject);
        }
        if now_secs >= claims.exp || claims.iat > claims.exp {
            return Err(VerifyError::Expired);
        }
        if claims.iat > now_secs.saturating_add(CLOCK_SKEW_SECS)
            || now_secs.saturating_sub(claims.iat) > TOKEN_MAX_AGE_SECS
        {
            return Err(VerifyError::TooOld);
        }

        Ok(account_id(&self.account_key, &claims.sub))
    }

    /// The account of a Google id, for a device known from an earlier token. `None` for an empty or oversized one.
    pub fn account_of(&self, sub: &str) -> Option<[u8; 16]> {
        (!sub.is_empty() && sub.len() <= 255).then(|| account_id(&self.account_key, sub))
    }
}

/// Fetch Google's JWKS JSON over HTTPS using the `reqwest` + `rustls` already in the tree.
pub async fn fetch_certs_https(url: &str) -> Result<Jwks> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .user_agent("MiRef-Keeper/0.1")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTPS client for Google certs")?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .context("fetching Google signing keys")?
        .error_for_status()
        .context("Google signing keys HTTP error")?;
    if let Some(len) = resp.content_length() {
        ensure!(len <= MAX_CERTS_BYTES as u64, "Google signing keys too large");
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("reading Google signing keys")? {
        ensure!(
            body.len().saturating_add(chunk.len()) <= MAX_CERTS_BYTES,
            "Google signing keys too large"
        );
        body.extend_from_slice(&chunk);
    }
    let jwks = Jwks::from_json(&body)?;
    ensure!(!jwks.is_empty(), "Google signing keys response contained no RSA keys");
    Ok(jwks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use rsa::RsaPrivateKey;
    use std::sync::OnceLock;
    use tempfile::tempdir;

    const CLIENT_ID: &str = "test-client-id.apps.googleusercontent.com";
    const KID: &str = "test-kid-1";
    const NOW: i64 = 1_795_000_000;

    fn test_rsa_key() -> &'static RsaPrivateKey {
        static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
        KEY.get_or_init(|| RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap())
    }

    fn test_jwks_json(key: &RsaPrivateKey, kid: &str) -> Vec<u8> {
        let jwk = serde_json::json!({
            "keys": [{
                "kid": kid,
                "kty": "RSA",
                "alg": "RS256",
                "use": "sig",
                "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
                "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
            }]
        });
        serde_json::to_vec(&jwk).unwrap()
    }

    fn sign_token(key: &RsaPrivateKey, kid: &str, alg: &str, claims: &serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&serde_json::json!({ "alg": alg, "kid": kid, "typ": "JWT" })).unwrap(),
        );
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let msg = format!("{header}.{payload}");
        let digest = Sha256::digest(msg.as_bytes());
        let sig = key.sign(Pkcs1v15Sign::new::<Sha256>(), &digest).unwrap();
        format!("{msg}.{}", URL_SAFE_NO_PAD.encode(sig))
    }

    fn valid_claims(node: &[u8; 32], sub: &str) -> serde_json::Value {
        serde_json::json!({
            "iss": "https://accounts.google.com",
            "aud": CLIENT_ID,
            "iat": NOW - 60,
            "exp": NOW + 3600,
            "nonce": identity_nonce_for_key(node),
            "email": "user@example.com",
            "email_verified": true,
            "sub": sub,
        })
    }

    // Known-answer test pinning identity_nonce to match ref_core::access::identity_nonce.
    #[test]
    fn identity_nonce_matches_known_answers() {
        let zero_hex = "00".repeat(32);
        assert_eq!(identity_nonce(&zero_hex), "nEO61m8I4blLhjVrHt-oeo5QS3Te-rCyBwdz5dXhbaA");
        assert_eq!(identity_nonce_for_key(&[0u8; 32]), "nEO61m8I4blLhjVrHt-oeo5QS3Te-rCyBwdz5dXhbaA");

        // Key [7; 32] matches ref_core::access::tests::node_signature_matches_transport.
        let key7_pub = SigningKey::from_bytes(&[7u8; 32]).verifying_key().to_bytes();
        assert_eq!(
            encode_hex(&key7_pub),
            "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
        );
        assert_eq!(
            identity_nonce_for_key(&key7_pub),
            "Ee0IyfWRls3ILzkbmUVvzftkpGiMPvoQn7FN_v7tV-M"
        );
    }

    // Plan K12 test 1: valid token gives an account; wrong signature, issuer, audience,
    // expired token, unverified email, and nonce for another node id are each refused.
    #[test]
    fn k12_test_1_verify_valid_and_reject_invalid_tokens() {
        let key = test_rsa_key();
        let jwks = Jwks::from_json(&test_jwks_json(key, KID)).unwrap();
        let verifier = AccountVerifier::from_jwks(CLIENT_ID.into(), [0x42; 32], jwks).unwrap();

        let node_a = SigningKey::from_bytes(&[1u8; 32]).verifying_key().to_bytes();
        let node_b = SigningKey::from_bytes(&[2u8; 32]).verifying_key().to_bytes();

        // Valid token (both https://accounts.google.com and accounts.google.com).
        let base = valid_claims(&node_a, "google-sub-123");
        let good = sign_token(key, KID, "RS256", &base);
        let acct = verifier.verify(&good, &node_a, NOW).unwrap();
        assert_eq!(acct, account_id(&[0x42; 32], "google-sub-123"));

        let mut bare_iss = base.clone();
        bare_iss["iss"] = serde_json::json!("accounts.google.com");
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &bare_iss), &node_a, NOW).unwrap(),
            acct
        );

        // Wrong signature (tamper signature bytes).
        let mut bad_sig = good.clone().into_bytes();
        let idx = bad_sig.len() - 5;
        bad_sig[idx] = if bad_sig[idx] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            verifier.verify(&String::from_utf8(bad_sig).unwrap(), &node_a, NOW),
            Err(VerifyError::BadSignature)
        );

        // Wrong issuer.
        let mut bad_iss = base.clone();
        bad_iss["iss"] = serde_json::json!("https://evil.example");
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &bad_iss), &node_a, NOW),
            Err(VerifyError::WrongIssuer)
        );

        // Wrong audience.
        let mut bad_aud = base.clone();
        bad_aud["aud"] = serde_json::json!("other-client-id");
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &bad_aud), &node_a, NOW),
            Err(VerifyError::WrongAudience)
        );

        // Expired token.
        let mut expired = base.clone();
        expired["exp"] = serde_json::json!(NOW);
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &expired), &node_a, NOW),
            Err(VerifyError::Expired)
        );

        // Token too old (iat older than TOKEN_MAX_AGE_SECS).
        let mut too_old = base.clone();
        too_old["iat"] = serde_json::json!(NOW - TOKEN_MAX_AGE_SECS - 1);
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &too_old), &node_a, NOW),
            Err(VerifyError::TooOld)
        );

        // Unverified email.
        let mut unverified = base.clone();
        unverified["email_verified"] = serde_json::json!(false);
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "RS256", &unverified), &node_a, NOW),
            Err(VerifyError::EmailNotVerified)
        );

        // Nonce made for another node id (presenting node_a's token from node_b).
        assert_eq!(
            verifier.verify(&good, &node_b, NOW),
            Err(VerifyError::WrongNonce)
        );

        // Unknown kid and unsupported alg.
        assert_eq!(
            verifier.verify(&sign_token(key, "other-kid", "RS256", &base), &node_a, NOW),
            Err(VerifyError::UnknownKey)
        );
        assert_eq!(
            verifier.verify(&sign_token(key, KID, "HS256", &base), &node_a, NOW),
            Err(VerifyError::UnsupportedAlg)
        );
        // An empty kid is a bad token, not a reason to fetch certs.
        assert_eq!(
            verifier.verify(&sign_token(key, "", "RS256", &base), &node_a, NOW),
            Err(VerifyError::Malformed)
        );
    }

    // A failed certs fetch does not use up the on-miss refresh; a claim is taken once per cooldown.
    #[tokio::test]
    async fn failed_certs_fetch_leaves_the_miss_refresh_open() {
        let verifier = AccountVerifier {
            client_ids: vec![CLIENT_ID.into()],
            account_key: [0; 32],
            certs: RwLock::new(Jwks::default()),
            certs_url: Some("https://127.0.0.1:1/certs".into()),
            last_refresh: Mutex::new(None),
        };
        assert!(verifier.refresh_certs().await.is_err());
        assert!(verifier.try_claim_miss_refresh());
        assert!(!verifier.try_claim_miss_refresh());
    }

    #[test]
    fn verify_accepts_own_and_legacy_client_ids_and_rejects_unknown() {
        const LEGACY_ID: &str = "legacy-client.apps.googleusercontent.com";
        let key = test_rsa_key();
        let jwks = Jwks::from_json(&test_jwks_json(key, KID)).unwrap();
        let account_key = [0x55; 32];
        let verifier = AccountVerifier::from_jwks(
            format!(" {CLIENT_ID} , , {LEGACY_ID} , {CLIENT_ID} "),
            account_key,
            jwks.clone(),
        )
        .unwrap();
        let node = SigningKey::from_bytes(&[7u8; 32]).verifying_key().to_bytes();
        let expected_acct = account_id(&account_key, "google-sub-same");

        for (aud, expected) in [
            (CLIENT_ID, Ok(expected_acct)),
            (LEGACY_ID, Ok(expected_acct)),
            ("unknown-client.apps.googleusercontent.com", Err(VerifyError::WrongAudience)),
            ("", Err(VerifyError::WrongAudience)),
        ] {
            let mut claims = valid_claims(&node, "google-sub-same");
            claims["aud"] = serde_json::json!(aud);
            let tok = sign_token(key, KID, "RS256", &claims);
            assert_eq!(verifier.verify(&tok, &node, NOW), expected, "aud={aud:?}");
        }

        // Single-value config stays strict and blank config is refused.
        let single = AccountVerifier::from_jwks(CLIENT_ID.into(), account_key, jwks.clone()).unwrap();
        let mut legacy_claims = valid_claims(&node, "google-sub-same");
        legacy_claims["aud"] = serde_json::json!(LEGACY_ID);
        assert_eq!(
            single.verify(&sign_token(key, KID, "RS256", &legacy_claims), &node, NOW),
            Err(VerifyError::WrongAudience)
        );
        assert!(AccountVerifier::from_jwks(" , ".into(), account_key, jwks).is_err());
    }

    // Plan K12 test 2: same sub across two node ids gives the same account; another sub gives another.
    #[test]
    fn k12_test_2_same_sub_same_account_different_sub_different_account() {
        let key = test_rsa_key();
        let jwks = Jwks::from_json(&test_jwks_json(key, KID)).unwrap();
        let verifier = AccountVerifier::from_jwks(CLIENT_ID.into(), [0x99; 32], jwks).unwrap();

        let node_1 = SigningKey::from_bytes(&[10u8; 32]).verifying_key().to_bytes();
        let node_2 = SigningKey::from_bytes(&[11u8; 32]).verifying_key().to_bytes();

        let tok_1 = sign_token(key, KID, "RS256", &valid_claims(&node_1, "sub-alice"));
        let tok_2 = sign_token(key, KID, "RS256", &valid_claims(&node_2, "sub-alice"));
        let tok_bob = sign_token(key, KID, "RS256", &valid_claims(&node_1, "sub-bob"));

        let acct_1 = verifier.verify(&tok_1, &node_1, NOW).unwrap();
        let acct_2 = verifier.verify(&tok_2, &node_2, NOW).unwrap();
        let acct_bob = verifier.verify(&tok_bob, &node_1, NOW).unwrap();

        assert_eq!(acct_1, acct_2);
        assert_ne!(acct_1, acct_bob);
    }

    #[test]
    fn account_key_created_mode_0600_and_reloaded() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("account.key");
        let k1 = load_or_create_account_key(&path).unwrap();
        let k2 = load_or_create_account_key(&path).unwrap();
        assert_eq!(k1, k2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
