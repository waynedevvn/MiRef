//! Encrypted, signed log entries and snapshots (spec §7, §8).

use crate::{MAX_ENTRY_BYTES, MAX_PAYLOAD_NAME_CHARS, MAX_SNAPSHOT_BYTES, codec, keys};
use anyhow::{Result, anyhow, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

/// Entry kind: incremental Loro update.
pub const KIND_UPDATE: u8 = 0;
/// Entry kind: full Loro snapshot covering entries up to `covers`.
pub const KIND_SNAPSHOT: u8 = 1;
/// Entry kind: incremental comments document update.
pub const KIND_COMMENT_UPDATE: u8 = 2;
/// Entry kind: comments document snapshot covering entries up to `covers`.
pub const KIND_COMMENT_SNAPSHOT: u8 = 3;

const SIGNING_CONTEXT: &[u8] = b"miref-keep-entry-v1\0";

/// One encrypted, author-signed entry in the keeper's log or snapshot slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: u8,
    pub epoch: u32,
    pub covers: u64,
    pub author: [u8; 32],
    pub salt: [u8; 24],
    pub ct: Vec<u8>,
    #[serde(with = "codec::bytes64")]
    pub sig: [u8; 64],
}

/// Plaintext payload inside `Entry.ct`, serialized with postcard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub node: [u8; 32],
    pub name: String,
    pub doc: Vec<u8>,
}

fn ciphertext_limit(kind: u8, covers: u64) -> Result<usize> {
    match kind {
        KIND_UPDATE | KIND_COMMENT_UPDATE => {
            ensure!(covers == 0, "update entry must have covers == 0");
            Ok(MAX_ENTRY_BYTES)
        }
        KIND_SNAPSHOT | KIND_COMMENT_SNAPSHOT => Ok(MAX_SNAPSHOT_BYTES),
        _ => Err(anyhow!("invalid entry kind {kind}")),
    }
}

fn entry_key(bck: &[u8; 32], kind: u8, salt: &[u8; 24]) -> [u8; 32] {
    let document_key = match kind {
        KIND_COMMENT_UPDATE | KIND_COMMENT_SNAPSHOT => keys::comments_key(bck),
        _ => keys::doc_key(bck),
    };
    *blake3::keyed_hash(&document_key, salt).as_bytes()
}

fn entry_aad(keep_id: &[u8; 16], kind: u8, epoch: u32, covers: u64, author: &[u8; 32]) -> [u8; 61] {
    let mut aad = [0u8; 61];
    aad[..16].copy_from_slice(keep_id);
    aad[16] = kind;
    aad[17..21].copy_from_slice(&epoch.to_be_bytes());
    aad[21..29].copy_from_slice(&covers.to_be_bytes());
    aad[29..61].copy_from_slice(author);
    aad
}

/// Domain-separated bytes signed by `author` for an entry:
/// `"miref-keep-entry-v1\0" || keep || kind || epoch || covers || blake3(salt || ct)`.
pub fn entry_signing_bytes(keep_id: &[u8; 16], entry: &Entry) -> [u8; 81] {
    entry_signing_bytes_parts(keep_id, entry.kind, entry.epoch, entry.covers, &entry.salt, &entry.ct)
}

fn entry_signing_bytes_parts(
    keep_id: &[u8; 16],
    kind: u8,
    epoch: u32,
    covers: u64,
    salt: &[u8; 24],
    ct: &[u8],
) -> [u8; 81] {
    let mut h = blake3::Hasher::new();
    h.update(salt);
    h.update(ct);
    let ct_hash = h.finalize();

    let mut msg = [0u8; 81];
    msg[..20].copy_from_slice(SIGNING_CONTEXT);
    msg[20..36].copy_from_slice(keep_id);
    msg[36] = kind;
    msg[37..41].copy_from_slice(&epoch.to_be_bytes());
    msg[41..49].copy_from_slice(&covers.to_be_bytes());
    msg[49..81].copy_from_slice(ct_hash.as_bytes());
    msg
}

/// Encrypt `payload` under `BCK_epoch` and sign the entry using `sign_fn` (for `Device::sign`).
#[allow(clippy::too_many_arguments)]
pub fn seal_entry_with<F>(
    keep_id: &[u8; 16],
    kind: u8,
    epoch: u32,
    covers: u64,
    author: [u8; 32],
    bck: &[u8; 32],
    payload: &Payload,
    sign_fn: F,
) -> Result<Entry>
where
    F: FnOnce(&[u8]) -> Result<[u8; 64]>,
{
    ensure!(epoch >= 1, "entry epoch must be >= 1");
    let max_ct = ciphertext_limit(kind, covers)?;
    ensure!(
        payload.name.chars().count() <= MAX_PAYLOAD_NAME_CHARS,
        "payload name exceeds {MAX_PAYLOAD_NAME_CHARS} chars"
    );

    let pt = postcard::to_stdvec(payload)?;
    ensure!(
        pt.len().saturating_add(16) <= max_ct,
        "entry ciphertext exceeds {max_ct} byte limit"
    );
    let salt = keys::random24();
    let entry_key = entry_key(bck, kind, &salt);
    let aad = entry_aad(keep_id, kind, epoch, covers, &author);
    let ct = keys::aead_seal(&entry_key, &[0u8; 12], &aad, &pt);
    let to_sign = entry_signing_bytes_parts(keep_id, kind, epoch, covers, &salt, &ct);
    let sig = sign_fn(&to_sign)?;

    Ok(Entry { kind, epoch, covers, author, salt, ct, sig })
}

/// Encrypt `payload` under `BCK_epoch` and sign with `signer`.
pub fn seal_entry(
    keep_id: &[u8; 16],
    kind: u8,
    epoch: u32,
    covers: u64,
    bck: &[u8; 32],
    payload: &Payload,
    signer: &SigningKey,
) -> Result<Entry> {
    let author = signer.verifying_key().to_bytes();
    seal_entry_with(keep_id, kind, epoch, covers, author, bck, payload, |bytes| {
        Ok(signer.sign(bytes).to_bytes())
    })
}

/// Verify an entry's metadata invariants and Ed25519 signature without decrypting (what the keeper runs).
pub fn verify_entry(keep_id: &[u8; 16], entry: &Entry) -> Result<()> {
    ensure!(entry.epoch >= 1, "entry epoch must be >= 1");
    let max_ct = ciphertext_limit(entry.kind, entry.covers)?;
    ensure!(entry.ct.len() >= 16, "entry ciphertext shorter than AEAD tag");
    ensure!(entry.ct.len() <= max_ct, "entry ciphertext exceeds {max_ct} byte limit");
    let vk = VerifyingKey::from_bytes(&entry.author).map_err(|_| anyhow!("invalid author public key"))?;
    let sig = Signature::from_bytes(&entry.sig);
    let msg = entry_signing_bytes(keep_id, entry);
    vk.verify_strict(&msg, &sig).map_err(|_| anyhow!("invalid entry signature"))?;
    Ok(())
}

/// Verify signature, then decrypt and decode an entry payload (clients only).
pub fn open_entry(keep_id: &[u8; 16], bck: &[u8; 32], entry: &Entry) -> Result<Payload> {
    verify_entry(keep_id, entry)?;
    let entry_key = entry_key(bck, entry.kind, &entry.salt);
    let aad = entry_aad(keep_id, entry.kind, entry.epoch, entry.covers, &entry.author);
    let pt = keys::aead_open(&entry_key, &[0u8; 12], &aad, &entry.ct)?;
    let payload: Payload = postcard::from_bytes(&pt)?;
    ensure!(
        payload.name.chars().count() <= MAX_PAYLOAD_NAME_CHARS,
        "payload name exceeds {MAX_PAYLOAD_NAME_CHARS} chars"
    );
    Ok(payload)
}
