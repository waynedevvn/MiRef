//! Key derivation, Ed25519->X25519 Diffie-Hellman, and ChaCha20-Poly1305 sealing (spec §5, §6.1).

use anyhow::{Result, anyhow, ensure};
use ed25519_dalek::{SigningKey, VerifyingKey};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use sha2::{Digest, Sha512};

/// Context for deriving `K_doc_e` from `BCK_e`.
pub const CTX_DOC: &str = "miref-keep doc v1";
/// Context for deriving the comments document key from `BCK_e`.
pub const CTX_COMMENTS: &str = "miref-keep comments v1";
/// Context for deriving `K_id_e` from `BCK_e`.
pub const CTX_BLOB_ID: &str = "miref-keep blob-id v1";
/// Context for deriving per-blob encryption keys from `BCK_e || file_hash`.
pub const CTX_BLOB: &str = "miref-keep blob v1";
/// Context for deriving a link's Ed25519 seed from `board || \0 || link_id || \0 || secret`.
pub const CTX_LINK: &str = "miref-keep link v1";
/// Context for deriving the key-wrapping key for a sealed copy of `BCK_e`.
pub const CTX_SEAL: &str = "miref-keep seal v1";
/// Context for deriving the encryption key for `prevKeys`.
pub const CTX_HIST: &str = "miref-keep hist v1";
/// Context for deriving the encryption key for `sealVv`.
pub const CTX_VV: &str = "miref-keep vv v1";

const PREFIX_SALT: &[u8] = b"miref-keep-salt-v1\0";
const PREFIX_KEEP_ID: &[u8] = b"miref-keep-id-v1\0";
const PREFIX_LINK_ID: &[u8] = b"miref-keep-link-id-v1\0";
const PREFIX_PASSWORD_LINK_ID: &[u8] = b"miref-keep-password-link-id-v1\0";

/// 32 cryptographically random bytes from the operating system (or browser Web Crypto on wasm).
pub fn random32() -> [u8; 32] {
    let mut out = [0u8; 32];
    getrandom::getrandom(&mut out).expect("OS RNG unavailable");
    out
}

/// 24 cryptographically random bytes (used for per-entry salts).
pub fn random24() -> [u8; 24] {
    let mut out = [0u8; 24];
    getrandom::getrandom(&mut out).expect("OS RNG unavailable");
    out
}

/// `K_doc_e = derive("miref-keep doc v1", BCK_e)`.
pub fn doc_key(bck: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key(CTX_DOC, bck)
}

/// Derive the comments document key for an epoch.
pub fn comments_key(bck: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key(CTX_COMMENTS, bck)
}

/// `K_id_e = derive("miref-keep blob-id v1", BCK_e)`.
pub fn blob_id_key(bck: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key(CTX_BLOB_ID, bck)
}

/// Derive a link's deterministic Ed25519 key pair from the board id, link id, and link secret.
pub fn link_key(board: &str, link_id: &str, secret: &str) -> SigningKey {
    let mut input = Vec::with_capacity(board.len() + link_id.len() + secret.len() + 2);
    input.extend_from_slice(board.as_bytes());
    input.push(0);
    input.extend_from_slice(link_id.as_bytes());
    input.push(0);
    input.extend_from_slice(secret.as_bytes());
    let seed = blake3::derive_key(CTX_LINK, &input);
    SigningKey::from_bytes(&seed)
}

/// `salt = blake3("miref-keep-salt-v1\0" || board)`.
pub fn keep_salt(board: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(PREFIX_SALT);
    h.update(board.as_bytes());
    *h.finalize().as_bytes()
}

/// `keep_id = blake3("miref-keep-id-v1\0" || salt || founder)[..16]`.
pub fn keep_id(salt: &[u8; 32], founder: &[u8; 32]) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(PREFIX_KEEP_ID);
    h.update(salt);
    h.update(founder);
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

/// `idHash = blake3("miref-keep-link-id-v1\0" || salt || link_id)[..16]`.
pub fn link_id_hash(salt: &[u8; 32], link_id: &str) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(PREFIX_LINK_ID);
    h.update(salt);
    h.update(link_id.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

/// Identify a password-protected link by its id and current hex-encoded secret hash.
pub fn link_id_hash_with_secret(salt: &[u8; 32], link_id: &str, secret_hash: &str) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(PREFIX_PASSWORD_LINK_ID);
    h.update(salt);
    h.update(link_id.as_bytes());
    h.update(b"\0");
    h.update(secret_hash.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

fn is_all_zero(bytes: &[u8; 32]) -> bool {
    // blake3::Hash::eq compares in constant time (via constant_time_eq).
    blake3::Hash::from_bytes(*bytes) == blake3::Hash::from_bytes([0u8; 32])
}

/// X25519 Diffie-Hellman between our 32-byte Ed25519 secret seed and their compressed Edwards public key.
///
/// Returns `None` if `their_public` does not decompress to a valid Edwards point or if the
/// X25519 output is all zero (a low-order point).
pub fn node_dh(secret: &[u8; 32], their_public: &[u8; 32]) -> Option<[u8; 32]> {
    let vk = VerifyingKey::from_bytes(their_public).ok()?;
    let mont = vk.to_montgomery();
    let hash = Sha512::digest(secret);
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&hash[..32]);
    let shared = mont.mul_clamped(scalar).to_bytes();
    if is_all_zero(&shared) {
        return None;
    }
    Some(shared)
}

pub(crate) fn aead_seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, key).expect("32-byte ChaCha20-Poly1305 key");
    let aead = LessSafeKey::new(unbound);
    let mut buf = Vec::with_capacity(plaintext.len() + 16);
    buf.extend_from_slice(plaintext);
    aead.seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), &mut buf)
        .expect("AEAD seal failed");
    buf
}

pub(crate) fn aead_open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
    ensure!(ciphertext.len() >= 16, "ciphertext shorter than AEAD tag");
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, key).expect("32-byte ChaCha20-Poly1305 key");
    let aead = LessSafeKey::new(unbound);
    let mut buf = ciphertext.to_vec();
    let pt = aead
        .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), &mut buf)
        .map_err(|_| anyhow!("AEAD authentication failed"))?;
    let len = pt.len();
    buf.truncate(len);
    Ok(buf)
}

fn epoch_aad(keep_id: &[u8; 16], epoch: u32) -> [u8; 20] {
    let mut aad = [0u8; 20];
    aad[..16].copy_from_slice(keep_id);
    aad[16..].copy_from_slice(&epoch.to_be_bytes());
    aad
}

fn seal_wrap_key(shared: &[u8; 32], ephem_pub: &[u8; 32], recipient_pub: &[u8; 32]) -> [u8; 32] {
    let mut input = [0u8; 96];
    input[..32].copy_from_slice(shared);
    input[32..64].copy_from_slice(ephem_pub);
    input[64..96].copy_from_slice(recipient_pub);
    blake3::derive_key(CTX_SEAL, &input)
}

/// Seal a 32-byte board key `key` for `recipient_public` (compressed Edwards public key).
///
/// Format (80 bytes): `E (32, compressed Edwards) || AEAD(derive(CTX_SEAL, dh(e, P) || E || P), keep_id || epoch, key)`.
pub fn seal(recipient_public: &[u8; 32], keep_id: &[u8; 16], epoch: u32, key: &[u8; 32]) -> Result<[u8; 80]> {
    let e_seed = random32();
    let e_pub = SigningKey::from_bytes(&e_seed).verifying_key().to_bytes();
    let shared = node_dh(&e_seed, recipient_public)
        .ok_or_else(|| anyhow!("invalid or low-order recipient public key"))?;
    let wrap_key = seal_wrap_key(&shared, &e_pub, recipient_public);
    let aad = epoch_aad(keep_id, epoch);
    let ct = aead_seal(&wrap_key, &[0u8; 12], &aad, key);
    debug_assert_eq!(ct.len(), 48);
    let mut out = [0u8; 80];
    out[..32].copy_from_slice(&e_pub);
    out[32..].copy_from_slice(&ct);
    Ok(out)
}

/// Open a sealed 80-byte board key using a `Device::dh`-style callback.
///
/// The ephemeral public key `E` passed to `dh` is in compressed Edwards form.
pub fn open_with_dh<F>(
    recipient_public: &[u8; 32],
    dh: F,
    keep_id: &[u8; 16],
    epoch: u32,
    sealed: &[u8; 80],
) -> Result<[u8; 32]>
where
    F: FnOnce(&[u8; 32]) -> Option<[u8; 32]>,
{
    let mut e_pub = [0u8; 32];
    e_pub.copy_from_slice(&sealed[..32]);
    let shared = dh(&e_pub).ok_or_else(|| anyhow!("invalid or low-order ephemeral public key"))?;
    ensure!(!is_all_zero(&shared), "invalid or low-order ephemeral public key");
    let wrap_key = seal_wrap_key(&shared, &e_pub, recipient_public);
    let aad = epoch_aad(keep_id, epoch);
    let pt = aead_open(&wrap_key, &[0u8; 12], &aad, &sealed[32..])?;
    pt.try_into().map_err(|_| anyhow!("unexpected unwrapped key length"))
}

/// Open a sealed 80-byte board key directly with a 32-byte Ed25519 secret seed (e.g. a link key).
pub fn open(
    recipient_secret: &[u8; 32],
    keep_id: &[u8; 16],
    epoch: u32,
    sealed: &[u8; 80],
) -> Result<[u8; 32]> {
    let recipient_pub = SigningKey::from_bytes(recipient_secret).verifying_key().to_bytes();
    open_with_dh(&recipient_pub, |e| node_dh(recipient_secret, e), keep_id, epoch, sealed)
}

/// Encrypt previous epoch keys `BCK_1 || ... || BCK_(e-1)` under `BCK_e`.
pub fn prev_keys_seal(bck: &[u8; 32], keep_id: &[u8; 16], epoch: u32, prev: &[[u8; 32]]) -> Vec<u8> {
    let k = blake3::derive_key(CTX_HIST, bck);
    let aad = epoch_aad(keep_id, epoch);
    let mut pt = Vec::with_capacity(prev.len() * 32);
    for key in prev {
        pt.extend_from_slice(key);
    }
    aead_seal(&k, &[0u8; 12], &aad, &pt)
}

/// Decrypt previous epoch keys `BCK_1 .. BCK_(e-1)` using `BCK_e`.
pub fn prev_keys_open(bck: &[u8; 32], keep_id: &[u8; 16], epoch: u32, ct: &[u8]) -> Result<Vec<[u8; 32]>> {
    let k = blake3::derive_key(CTX_HIST, bck);
    let aad = epoch_aad(keep_id, epoch);
    let pt = aead_open(&k, &[0u8; 12], &aad, ct)?;
    let (chunks, rem) = pt.as_chunks::<32>();
    ensure!(rem.is_empty(), "prevKeys plaintext not a multiple of 32 bytes");
    Ok(chunks.to_vec())
}

/// Encrypt the epoch-starting snapshot version vector (`sealVv`, spec §6.1).
pub fn seal_vv(bck: &[u8; 32], keep_id: &[u8; 16], epoch: u32, vv: &[u8]) -> Vec<u8> {
    let k = blake3::derive_key(CTX_VV, bck);
    let aad = epoch_aad(keep_id, epoch);
    aead_seal(&k, &[0u8; 12], &aad, vv)
}

/// Decrypt `sealVv` using `BCK_e`.
pub fn open_vv(bck: &[u8; 32], keep_id: &[u8; 16], epoch: u32, ct: &[u8]) -> Result<Vec<u8>> {
    let k = blake3::derive_key(CTX_VV, bck);
    let aad = epoch_aad(keep_id, epoch);
    aead_open(&k, &[0u8; 12], &aad, ct)
}
