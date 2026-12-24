//! Owner-signed keep records and chain verification rules (spec §6.1, §6.2).

use crate::{MAX_RECORD_BYTES, codec, keys};
use anyhow::{Result, anyhow, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

const SIGNING_CONTEXT: &[u8] = b"miref-board-keep-v1\0";

/// Keeper endpoint address stored inside a keep record head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeeperAddr {
    #[serde(with = "codec::hex32")]
    pub node: [u8; 32],
    pub relay: String,
}

/// Signed head of a keep record. Unknown JSON fields are ignored so future builds can extend it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    pub v: u16,
    #[serde(with = "codec::hex16")]
    pub keep_id: [u8; 16],
    #[serde(with = "codec::hex32")]
    pub salt: [u8; 32],
    #[serde(with = "codec::hex32")]
    pub founder: [u8; 32],
    pub rev: u64,
    pub access_rev: u64,
    pub epoch: u32,
    #[serde(with = "codec::hex32")]
    pub signer: [u8; 32],
    #[serde(with = "codec::vec_hex32")]
    pub signers: Vec<[u8; 32]>,
    #[serde(with = "codec::vec_hex32")]
    pub owners: Vec<[u8; 32]>,
    pub keeper: KeeperAddr,
    #[serde(with = "codec::hex32")]
    pub acl_hash: [u8; 32],
    #[serde(default)]
    pub off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "codec::opt_hex16")]
    pub moved: Option<[u8; 16]>,
    /// With `off`: the owner deleted the board, and did not only stop keeping it online.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// One admitted device entry in `Acl.nodes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeEntry {
    #[serde(with = "codec::hex32")]
    pub key: [u8; 32],
    pub write: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub comment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    #[serde(with = "codec::b64_80")]
    pub wrap: [u8; 80],
}

/// One usable link entry in `Acl.links`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEntry {
    #[serde(with = "codec::hex32")]
    pub key: [u8; 32],
    #[serde(with = "codec::hex16")]
    pub id_hash: [u8; 16],
    pub write: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub comment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    #[serde(with = "codec::b64_80")]
    pub wrap: [u8; 80],
}

/// The account's own key for this board (`account::board_key`) and the board key sealed for it, so every device of
/// the owner's account can open the board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEntry {
    #[serde(with = "codec::hex32")]
    pub key: [u8; 32],
    #[serde(with = "codec::b64_80")]
    pub wrap: [u8; 80],
}

/// Access list and sealed keys covered by `Head.acl_hash`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Acl {
    #[serde(default)]
    pub nodes: Vec<NodeEntry>,
    #[serde(default)]
    pub links: Vec<LinkEntry>,
    #[serde(default, with = "codec::b64_vec")]
    pub prev_keys: Vec<u8>,
    #[serde(default, with = "codec::b64_vec")]
    pub seal_vv: Vec<u8>,
    /// Not a node or link entry: older builds re-seal when they see an unknown one, and ignore an unknown field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountEntry>,
}

impl Acl {
    /// Look up a device entry by its 32-byte Ed25519 public key.
    pub fn node(&self, key: &[u8; 32]) -> Option<&NodeEntry> {
        self.nodes.iter().find(|n| &n.key == key)
    }

    /// Look up a link entry by its 32-byte Ed25519 link public key.
    pub fn link(&self, key: &[u8; 32]) -> Option<&LinkEntry> {
        self.links.iter().find(|l| &l.key == key)
    }

    /// Look up a link entry by its 16-byte `idHash`.
    pub fn link_by_id_hash(&self, hash: &[u8; 16]) -> Option<&LinkEntry> {
        self.links.iter().find(|l| &l.id_hash == hash)
    }
}

/// Keep record on the wire and on disk: exact signed `head` bytes, Ed25519 signature, and `acl` bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedKeep {
    pub head: Vec<u8>,
    #[serde(with = "codec::bytes64")]
    pub sig: [u8; 64],
    pub acl: Vec<u8>,
}

/// Domain-separated bytes signed for a keep record head: `"miref-board-keep-v1\0" || head`.
pub fn head_signing_bytes(head: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIGNING_CONTEXT.len() + head.len());
    out.extend_from_slice(SIGNING_CONTEXT);
    out.extend_from_slice(head);
    out
}

/// Serialize `head` (updating `acl_hash` from `acl`) and sign the exact head bytes with `sign_fn`.
pub fn sign_with<F>(head: &Head, acl: &Acl, sign_fn: F) -> Result<SignedKeep>
where
    F: FnOnce(&[u8]) -> Result<[u8; 64]>,
{
    let acl_bytes = serde_json::to_vec(acl)?;
    let mut head = head.clone();
    head.acl_hash = *blake3::hash(&acl_bytes).as_bytes();
    let head_bytes = serde_json::to_vec(&head)?;
    ensure!(
        head_bytes.len().saturating_add(acl_bytes.len()).saturating_add(64) <= MAX_RECORD_BYTES,
        "keep record exceeds 256 KiB limit"
    );
    let sig = sign_fn(&head_signing_bytes(&head_bytes))?;
    Ok(SignedKeep { head: head_bytes, sig, acl: acl_bytes })
}

/// Serialize and sign a keep record using an Ed25519 `SigningKey`.
pub fn sign(head: &Head, acl: &Acl, signer: &SigningKey) -> Result<SignedKeep> {
    sign_with(head, acl, |bytes| Ok(signer.sign(bytes).to_bytes()))
}

fn check_record_size(record: &SignedKeep) -> Result<()> {
    ensure!(
        record.head.len().saturating_add(record.acl.len()).saturating_add(64) <= MAX_RECORD_BYTES,
        "keep record exceeds 256 KiB limit"
    );
    Ok(())
}

fn verify_acl(head: &Head, acl_bytes: &[u8]) -> Result<Acl> {
    let actual_acl_hash = blake3::hash(acl_bytes);
    ensure!(actual_acl_hash.as_bytes() == &head.acl_hash, "aclHash does not match acl bytes");
    let acl: Acl = serde_json::from_slice(acl_bytes)?;
    Ok(acl)
}

/// Verify a signed head (used both by full record verification and `Heads` chain walks).
pub fn verify_head(head_bytes: &[u8], sig: &[u8; 64]) -> Result<Head> {
    ensure!(head_bytes.len() <= MAX_RECORD_BYTES, "keep head exceeds 256 KiB limit");
    let head: Head = serde_json::from_slice(head_bytes)?;
    let vk = VerifyingKey::from_bytes(&head.signer).map_err(|_| anyhow!("invalid signer public key"))?;
    let signature = Signature::from_bytes(sig);
    vk.verify_strict(&head_signing_bytes(head_bytes), &signature)
        .map_err(|_| anyhow!("invalid keep record signature"))?;
    ensure!(head.v == 1, "unsupported keep record version {}", head.v);
    ensure!(
        head.keep_id == keys::keep_id(&head.salt, &head.founder),
        "keepId does not match salt and founder"
    );
    ensure!(head.rev >= 1, "keep record rev must be >= 1");
    ensure!(head.epoch >= 1, "keep record epoch must be >= 1");
    ensure!(head.access_rev >= 1, "keep record accessRev must be >= 1");
    ensure!(!head.owners.is_empty(), "keep record owners must not be empty");
    ensure!(
        head.owners.iter().all(|o| head.signers.contains(o)),
        "owners must be a subset of signers"
    );
    ensure!(head.moved.is_none() || head.off, "moved requires off = true");
    ensure!(head.moved != Some(head.keep_id), "moved must not point to self");
    if head.rev == 1 {
        verify_head_first(&head, None)?;
    }
    Ok(head)
}

/// Verify a `SignedKeep`: checks size, head signature, `keepId` binding, and `aclHash` before parsing `acl`.
pub fn verify(record: &SignedKeep) -> Result<(Head, Acl)> {
    check_record_size(record)?;
    let head = verify_head(&record.head, &record.sig)?;
    let acl = verify_acl(&head, &record.acl)?;
    Ok((head, acl))
}

/// Check the record-1 invariants on an already-verified `Head`.
pub fn verify_head_first(head: &Head, expected_salt: Option<&[u8; 32]>) -> Result<()> {
    if let Some(salt) = expected_salt {
        ensure!(&head.salt == salt, "keep record salt does not match board");
    }
    ensure!(head.rev == 1, "first keep record must have rev 1");
    ensure!(head.epoch == 1, "first keep record must have epoch 1");
    ensure!(head.access_rev >= 1, "first keep record must have accessRev >= 1");
    ensure!(head.signer == head.founder, "first keep record must be signed by founder");
    ensure!(head.owners.contains(&head.founder), "founder must be in owners");
    ensure!(
        head.owners.iter().all(|o| head.signers.contains(o)),
        "owners must be a subset of signers"
    );
    Ok(())
}

/// Verify record 1 of a board (spec §6.2).
///
/// The keeper passes `expected_salt = None`; clients pass `Some(&keys::keep_salt(board))`.
pub fn verify_first(record: &SignedKeep, expected_salt: Option<&[u8; 32]>) -> Result<(Head, Acl)> {
    check_record_size(record)?;
    let head = verify_head(&record.head, &record.sig)?;
    verify_head_first(&head, expected_salt)?;
    let acl = verify_acl(&head, &record.acl)?;
    Ok((head, acl))
}

fn same_keys(a: &[[u8; 32]], b: &[[u8; 32]]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut a_sorted = a.to_vec();
    let mut b_sorted = b.to_vec();
    a_sorted.sort_unstable();
    b_sorted.sort_unstable();
    a_sorted == b_sorted
}

/// Most an `accessRev` may grow from one keep record to the next. Access records go up by one per change, so a
/// device away for over 1000 changes re-opens instead of chaining.
pub const MAX_ACCESS_REV_STEP: u64 = 1000;

/// Check the chain transition rules from `prev` to `next` on already-verified `Head`s (spec §6.2).
pub fn verify_head_next(prev: &Head, next: &Head) -> Result<()> {
    ensure!(next.keep_id == prev.keep_id, "keepId changed");
    ensure!(next.salt == prev.salt, "salt changed");
    ensure!(next.founder == prev.founder, "founder changed");
    ensure!(Some(next.rev) == prev.rev.checked_add(1), "rev must increment by 1");
    ensure!(
        next.epoch == prev.epoch || Some(next.epoch) == prev.epoch.checked_add(1),
        "epoch must stay the same or increment by 1"
    );
    ensure!(next.access_rev >= prev.access_rev, "accessRev must not decrease");
    // A signer (a manager, say) must not push `accessRev` far ahead of any real access record: every device would
    // wait for a record that never comes, and a removed manager would never be sealed out (review devsync-w1 #3).
    ensure!(
        next.access_rev <= prev.access_rev.saturating_add(MAX_ACCESS_REV_STEP),
        "accessRev jumps too far"
    );
    ensure!(!next.owners.is_empty(), "keep record owners must not be empty");
    ensure!(
        next.owners.iter().all(|o| next.signers.contains(o)),
        "owners must be a subset of signers"
    );
    ensure!(prev.signers.contains(&next.signer), "signer not in previous signers");
    if !prev.owners.contains(&next.signer) {
        ensure!(same_keys(&prev.signers, &next.signers), "manager may not change signers");
        ensure!(same_keys(&prev.owners, &next.owners), "manager may not change owners");
        ensure!(next.keeper == prev.keeper, "manager may not change keeper");
        ensure!(next.off == prev.off, "manager may not change off");
        ensure!(next.moved == prev.moved, "manager may not change moved");
    }
    Ok(())
}

/// Verify that `next` may follow an already-trusted `prev` head (spec §6.2).
pub fn verify_next(prev: &Head, next: &SignedKeep) -> Result<(Head, Acl)> {
    check_record_size(next)?;
    let head = verify_head(&next.head, &next.sig)?;
    verify_head_next(prev, &head)?;
    let acl = verify_acl(&head, &next.acl)?;
    Ok((head, acl))
}
