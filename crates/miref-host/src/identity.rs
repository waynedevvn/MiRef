//! Who the host is: its node key (`ref_core::Device`) and, for an owner, a local sign-in.
//!
//! The core lets a device share a board only after a Google sign-in. A headless host has no browser,
//! so an owner host answers the core's sign-in requests itself: it issues an RS256 ID token for its own
//! nonce and hands the core the matching signing key as "the" certificates (both through the normal
//! `auth::In` events, the way the desktop sign-in adapter does). The key lives only in memory and in
//! this host's own data folder, so it can vouch for this host and nobody else. Guests that join with a
//! guest link need no sign-in at all, which is the case the web viewer cares about.
use anyhow::Result;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ref_core::{Device, auth};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Client id the local sign-in issues tokens for.
pub const CLIENT_ID: &str = "miref-host.local";
const KID: &str = "miref-host-local";

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Clock and node key for the core; the key file is the one `ref_sync` uses, so ids match.
pub struct KeyDevice {
    key_path: PathBuf,
    node: String,
    name: String,
}

impl KeyDevice {
    pub fn open(key_path: PathBuf, name: &str) -> Result<Self> {
        let node = ref_sync::node_id_from_key_file(&key_path)?;
        Ok(Self { key_path, node, name: name.to_owned() })
    }

    pub fn node(&self) -> &str {
        &self.node
    }
}

impl Device for KeyDevice {
    fn now_ms(&self) -> u64 {
        now_ms()
    }
    fn node_id(&self) -> String {
        self.node.clone()
    }
    fn sign(&self, bytes: &[u8]) -> String {
        ref_sync::sign_with_key_file(&self.key_path, bytes).unwrap_or_default()
    }
    /// Shown as the guest's name when this host joins with a guest link.
    fn machine_name(&self) -> String {
        self.name.clone()
    }
    fn process_id(&self) -> u32 {
        std::process::id()
    }
    /// Diffie-Hellman with this node key, for the keep record's sealed copies.
    fn dh(&self, their_public: &[u8; 32]) -> Option<[u8; 32]> {
        let secret = <[u8; 32]>::try_from(std::fs::read(&self.key_path).ok()?.as_slice()).ok()?;
        ref_keep::keys::node_dh(&secret, their_public)
    }
}

/// The owner host's account and its in-memory token signer.
pub struct LocalSignIn {
    pub user: auth::User,
    key: Option<rsa::RsaPrivateKey>,
}

impl LocalSignIn {
    /// Several hosts of one account: the Google key lives in `<dir>/google-key.json` (made by the first that needs
    /// it), so every host signs tokens the same keeper accepts, and `<dir>/certs.json` has the matching JWKS.
    pub fn shared(dir: &std::path::Path, name: &str, email: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join("google-key.json");
        let mut me = Self::new(name, email);
        if let Ok(raw) = std::fs::read(&file) {
            let v: serde_json::Value = serde_json::from_slice(&raw)?;
            let big = |k: &str| -> Result<rsa::BigUint> {
                let hex = v[k].as_str().ok_or_else(|| anyhow::anyhow!("google-key.json: no {k}"))?;
                rsa::BigUint::parse_bytes(hex.as_bytes(), 16).ok_or_else(|| anyhow::anyhow!("google-key.json: bad {k}"))
            };
            let primes = v["primes"].as_array().map(|a| a.iter().filter_map(|p| rsa::BigUint::parse_bytes(p.as_str()?.as_bytes(), 16)).collect()).unwrap_or_default();
            me.key = Some(rsa::RsaPrivateKey::from_components(big("n")?, big("e")?, big("d")?, primes)?);
        } else {
            let key = me.key()?.clone();
            let v = serde_json::json!({
                "n": key.n().to_str_radix(16), "e": key.e().to_str_radix(16), "d": key.d().to_str_radix(16),
                "primes": key.primes().iter().map(|p| p.to_str_radix(16)).collect::<Vec<_>>(),
            });
            let tmp = dir.join(format!("google-key.{}.tmp", std::process::id()));
            std::fs::write(&tmp, serde_json::to_vec(&v)?)?;
            std::fs::rename(&tmp, &file)?;
        }
        std::fs::write(dir.join("certs.json"), me.certs()?)?;
        Ok(me)
    }

    pub fn new(name: &str, email: &str) -> Self {
        let user = auth::User { sub: format!("miref-host:{email}"), email: email.to_lowercase(), name: name.into(), picture: String::new() };
        Self { user, key: None }
    }

    fn key(&mut self) -> Result<&rsa::RsaPrivateKey> {
        if self.key.is_none() {
            self.key = Some(rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?);
        }
        Ok(self.key.as_ref().expect("key just set"))
    }

    /// The JWKS the core checks tokens against (`auth::In::Certs`).
    pub fn certs(&mut self) -> Result<Vec<u8>> {
        let key = self.key()?;
        let jwk = serde_json::json!({
            "kid": KID, "kty": "RSA", "alg": "RS256", "use": "sig",
            "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
        });
        Ok(serde_json::to_vec(&serde_json::json!({ "keys": [jwk] }))?)
    }

    /// An ID token for `nonce` (`auth::In::Token`), valid for one hour.
    pub fn token(&mut self, nonce: &str) -> Result<String> {
        let now = (now_ms() / 1000) as i64;
        let claims = serde_json::json!({
            "iss": "https://accounts.google.com", "aud": CLIENT_ID, "iat": now, "exp": now + 3600,
            "nonce": nonce, "email": self.user.email, "email_verified": true,
            "name": self.user.name, "sub": self.user.sub,
        });
        let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({ "alg": "RS256", "kid": KID, "typ": "JWT" }))?);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let message = format!("{header}.{payload}");
        let digest = Sha256::digest(message.as_bytes());
        let signature = self.key()?.sign(rsa::Pkcs1v15Sign::new::<Sha256>(), &digest)?;
        Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(dir: &std::path::Path, name: &str) -> (KeyDevice, [u8; 32]) {
        let device = KeyDevice::open(dir.join(name), name).unwrap();
        let public = ref_keep::decode_hex_exact::<32>(device.node()).unwrap();
        (device, public)
    }

    #[test]
    fn dh_of_two_keys_agrees() {
        let dir = std::env::temp_dir().join(format!("miref-host-dh-{}", std::process::id()));
        let (a, pa) = device(&dir, "a.key");
        let (b, pb) = device(&dir, "b.key");
        let ab = a.dh(&pb).expect("a dh");
        assert_eq!(Some(ab), b.dh(&pa));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The account key of a host, in `<data>/account-key.json` (`{ <sub>: { key: hex, gen } }`): what the desktop keeps
/// in the OS keyring. Test and dev host only.
pub struct KeyFile(pub PathBuf);

impl KeyFile {
    fn read(&self) -> serde_json::Map<String, serde_json::Value> {
        std::fs::read(&self.0).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn load(&self, sub: &str) -> Option<([u8; 32], u32)> {
        let e = self.read().remove(sub)?;
        let key = <[u8; 32]>::try_from(decode_hex(e["key"].as_str()?)?.as_slice()).ok()?;
        Some((key, e["gen"].as_u64()? as u32))
    }

    pub fn store(&self, sub: &str, key: [u8; 32], key_gen: u32) -> Result<()> {
        let mut map = self.read();
        map.insert(sub.to_owned(), serde_json::json!({ "key": encode_hex(&key), "gen": key_gen }));
        std::fs::write(&self.0, serde_json::to_vec(&map)?)?;
        Ok(())
    }

    /// The stored key, or 32 new random bytes stored first.
    pub fn create(&self, sub: &str) -> Result<([u8; 32], u32)> {
        if let Some(found) = self.load(sub) {
            return Ok(found);
        }
        let mut key = [0u8; 32];
        rsa::rand_core::RngCore::fill_bytes(&mut rsa::rand_core::OsRng, &mut key);
        self.store(sub, key, 1)?;
        Ok((key, 1))
    }
}

pub fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}
