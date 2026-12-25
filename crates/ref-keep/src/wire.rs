//! Wire messages for `e18keep/1` and link proofs (spec §7, §14.4).
//!
//! Postcard enum variants are append-only: existing variant indices and field layouts are frozen
//! and pinned in `tests/wire_snapshot.rs`.

use crate::codec;
use crate::entry::Entry;
use crate::record::SignedKeep;
use anyhow::{Result, anyhow};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const LINK_PROOF_CONTEXT: &[u8] = b"miref-keep-open-v1\0";

/// `Limits.account`: per-account sign-in is off (closed test).
pub const ACCOUNT_OFF: u8 = 0;
/// `Limits.account`: per-account sign-in is requested.
pub const ACCOUNT_ASKED: u8 = 1;
/// `Limits.account`: per-account sign-in is required before founding a kept board.
pub const ACCOUNT_NEEDED: u8 = 2;

/// Reason code: ok / no error.
pub const REASON_OK: u8 = 0;
/// Reason code: board is not kept at this keeper.
pub const REASON_NOT_KEPT: u8 = 1;
/// Reason code: caller is not listed in the keep record (or proof invalid).
pub const REASON_NOT_ALLOWED: u8 = 2;
/// Reason code: link's `expiresMs` has passed.
pub const REASON_LINK_EXPIRED: u8 = 3;
/// Reason code: board keeping was turned off by the owner.
pub const REASON_TURNED_OFF: u8 = 4;
/// Reason code: keeper is temporarily busy (storage/traffic budget or connection limit).
pub const REASON_BUSY: u8 = 5;
/// Reason code: board or node id is banned at this keeper.
pub const REASON_BANNED: u8 = 6;
/// Reason code: keep record `rev` does not follow the stored record.
pub const REASON_STALE_REV: u8 = 7;
/// Reason code: entry `epoch` does not match the current epoch.
pub const REASON_STALE_EPOCH: u8 = 8;
/// Reason code: caller key does not have write permission.
pub const REASON_NO_WRITE: u8 = 9;
/// Reason code: board, entry, log, blob, or founder limit exceeded.
pub const REASON_OVER_LIMIT: u8 = 10;
/// Reason code: invalid record or entry signature.
pub const REASON_BAD_SIGNATURE: u8 = 11;
/// Reason code: Google sign-in token is required to found a board.
pub const REASON_SIGN_IN_NEEDED: u8 = 12;
/// Reason code: malformed request (e.g. missing snapshot on rev 1 / epoch raise, hash mismatch).
pub const REASON_BAD_REQUEST: u8 = 13;
/// Reason code: per-client rate limit exceeded.
pub const REASON_RATE_LIMITED: u8 = 14;

/// Keeper limits advertised in `FromKeeper::Hello` (spec §7, §14.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_entry_bytes: u64,
    pub max_snapshot_bytes: u64,
    pub max_log_bytes: u64,
    pub max_blob_bytes: u64,
    pub max_board_blobs_bytes: u64,
    pub max_record_bytes: u32,
    pub max_boards: u32,
    /// `ACCOUNT_OFF` (0), `ACCOUNT_ASKED` (1), or `ACCOUNT_NEEDED` (2).
    pub account: u8,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entry_bytes: 4 * 1024 * 1024,
            max_snapshot_bytes: 64 * 1024 * 1024,
            max_log_bytes: 128 * 1024 * 1024,
            max_blob_bytes: 256 * 1024 * 1024,
            max_board_blobs_bytes: 2 * 1024 * 1024 * 1024,
            max_record_bytes: 256 * 1024,
            max_boards: 20,
            account: ACCOUNT_OFF,
        }
    }
}

/// Proof of possession of a link key, bound to `(keep, client, keeper)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkProof {
    pub key: [u8; 32],
    #[serde(with = "codec::bytes64")]
    pub sig: [u8; 64],
}

/// Summary of a kept board's stored state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub rev: u64,
    pub epoch: u32,
    pub snap_seq: u64,
    pub head_seq: u64,
    pub log_bytes: u64,
    pub blob_bytes: u64,
}

/// Client -> keeper control-stream messages. Append-only enum.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToKeeper {
    Hello {
        v: u16,
        caps: Vec<[u8; 16]>,
    },
    Open {
        keep: [u8; 16],
        proof: Option<LinkProof>,
        after: u64,
    },
    Close {
        keep: [u8; 16],
    },
    Put {
        keep: [u8; 16],
        tag: u32,
        record: SignedKeep,
        snapshot: Option<Entry>,
    },
    Append {
        keep: [u8; 16],
        tag: u32,
        entry: Entry,
    },
    Compact {
        keep: [u8; 16],
        tag: u32,
        entry: Entry,
    },
    Heads {
        keep: [u8; 16],
        from_rev: u64,
    },
    Blobs {
        keep: [u8; 16],
    },
    Account {
        token: String,
    },
    PutV2 {
        keep: [u8; 16],
        tag: u32,
        record: SignedKeep,
        snapshot: Option<Entry>,
        comment_snapshot: Option<Entry>,
    },
    /// Store `card` (empty: delete it) if the stored card revision is `base` (0: none yet) and `rev >= base`.
    /// Answered by `CardAck`.
    CardPut {
        keep: [u8; 16],
        base: u64,
        rev: u64,
        card: Vec<u8>,
    },
    /// Ask for the stored card. Answered by `Card`, or by `CardAck` when refused.
    CardGet {
        keep: [u8; 16],
    },
    /// List the cards of the signed-in account's boards. Answered by one or more `Mine`, or by `CardAck` with an
    /// all-zero `keep` when refused.
    Mine,
    /// Account key register: `gen` 0 reads, else store `(gen, kid)` if the stored `gen` is `base`. Answered by `KeyReg`.
    KeyReg {
        base: u32,
        r#gen: u32,
        kid: [u8; 8],
    },
    /// Ask the account's other devices to add this one (empty `req`: take the request back). Answered by `DeviceAck`.
    DeviceAsk {
        id: [u8; 16],
        req: Vec<u8>,
    },
    /// Answer another device's request. Answered by `DeviceAck`.
    DeviceAnswer {
        id: [u8; 16],
        ans: Vec<u8>,
    },
    /// Sign in as Google account `sub` without a token: the keeper accepts it from a device whose token of that account
    /// it verified before, and which it heard from since. Answered by `Account`. An empty `sub` makes the keeper
    /// forget the device (sign-out).
    AccountResume {
        sub: String,
    },
}

/// One board in [`FromKeeper::Mine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRow {
    pub keep: [u8; 16],
    pub rev: u64,
    pub card: Vec<u8>,
}

/// Keeper -> client control-stream messages. Append-only enum.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromKeeper {
    Hello {
        v: u16,
        caps: Vec<[u8; 16]>,
        limits: Limits,
    },
    Opened {
        keep: [u8; 16],
        record: SignedKeep,
        state: State,
    },
    Refused {
        keep: [u8; 16],
        why: u8,
    },
    Record {
        keep: [u8; 16],
        record: SignedKeep,
    },
    Entry {
        keep: [u8; 16],
        seq: u64,
        entry: Entry,
    },
    Ack {
        tag: u32,
        seq: u64,
        state: State,
    },
    Nack {
        tag: u32,
        why: u8,
    },
    Heads {
        keep: [u8; 16],
        #[serde(with = "codec::vec_head_sig")]
        heads: Vec<(Vec<u8>, [u8; 64])>,
    },
    Blobs {
        keep: [u8; 16],
        ids: Vec<([u8; 16], [u8; 8])>,
        more: bool,
    },
    Account {
        ok: bool,
        why: u8,
    },
    /// `more` is set on all but the last frame. `active` and `off` are the account's board counts and `limit` the
    /// most it may have of each.
    Mine {
        cards: Vec<CardRow>,
        more: bool,
        active: u32,
        off: u32,
        limit: u32,
    },
    /// Result of `CardPut`, and the refusal of `CardGet` and `Mine`. `rev` is the stored card revision for
    /// `REASON_OK` and `REASON_STALE_REV`, else 0.
    CardAck {
        keep: [u8; 16],
        why: u8,
        rev: u64,
    },
    /// The stored card; empty when there is none.
    Card {
        keep: [u8; 16],
        rev: u64,
        card: Vec<u8>,
    },
    /// The account's key register after the call (`gen` 0: none).
    KeyReg {
        why: u8,
        r#gen: u32,
        kid: [u8; 8],
    },
    /// Result of `DeviceAsk` and `DeviceAnswer`.
    DeviceAck {
        id: [u8; 16],
        why: u8,
        left_ms: u64,
    },
    /// Another device of the account (`node`) asks to be added.
    DeviceAsk {
        id: [u8; 16],
        node: [u8; 32],
        req: Vec<u8>,
        left_ms: u64,
    },
    /// The answer of `from` to this device's request.
    DeviceAnswer {
        id: [u8; 16],
        from: [u8; 32],
        ans: Vec<u8>,
    },
    /// A request ended (answered, taken back or expired).
    DeviceGone {
        id: [u8; 16],
    },
}

/// Blob download request on a dedicated bidirectional stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobGet {
    pub keep: [u8; 16],
    pub id: [u8; 16],
    pub offset: u64,
}

/// Blob upload request on a dedicated bidirectional stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPut {
    pub keep: [u8; 16],
    pub id: [u8; 16],
    pub total: u64,
    pub hash: [u8; 32],
}

/// First frame on a blob bidirectional stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobReq {
    Get(BlobGet),
    Put(BlobPut),
    /// Ask for a web address under which a browser may read this board's blobs for a while. A keeper that does not
    /// know the question, or has no such address, resets the stream.
    Pass([u8; 16]),
}

/// Keeper reply to [`BlobReq::Pass`]: `GET <url><blob id, 32 hex>` answers with the ciphertext (`Range: bytes=N-` to
/// resume). The address itself is the permission, so it lasts only `ttl_ms`; it opens nothing but ciphertext.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobPassResp {
    Ok { url: String, ttl_ms: u32 },
    Refused { why: u8 },
}

/// Keeper reply to [`BlobGet`]; `Ok` is followed by raw ciphertext bytes `offset..total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobGetResp {
    Ok { total: u64, offset: u64 },
    Missing,
    Refused { why: u8 },
}

/// Keeper reply to [`BlobPut`]; `Send` is followed by client ciphertext bytes `offset..total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobPutResp {
    Have,
    Send { offset: u64 },
    Refused { why: u8 },
}

fn link_proof_bytes(keep: &[u8; 16], client: &[u8; 32], keeper: &[u8; 32]) -> [u8; 99] {
    let mut msg = [0u8; 99];
    msg[..19].copy_from_slice(LINK_PROOF_CONTEXT);
    msg[19..35].copy_from_slice(keep);
    msg[35..67].copy_from_slice(client);
    msg[67..99].copy_from_slice(keeper);
    msg
}

/// Sign a link proof binding `link_key` to `(keep, client, keeper)`.
pub fn link_proof(link_key: &SigningKey, keep: &[u8; 16], client: &[u8; 32], keeper: &[u8; 32]) -> LinkProof {
    let msg = link_proof_bytes(keep, client, keeper);
    LinkProof {
        key: link_key.verifying_key().to_bytes(),
        sig: link_key.sign(&msg).to_bytes(),
    }
}

/// Verify a link proof against `(keep, client, keeper)`.
pub fn verify_link_proof(proof: &LinkProof, keep: &[u8; 16], client: &[u8; 32], keeper: &[u8; 32]) -> Result<()> {
    let vk = VerifyingKey::from_bytes(&proof.key).map_err(|_| anyhow!("invalid link public key"))?;
    let sig = Signature::from_bytes(&proof.sig);
    let msg = link_proof_bytes(keep, client, keeper);
    vk.verify_strict(&msg, &sig).map_err(|_| anyhow!("invalid link proof signature"))?;
    Ok(())
}

/// Serialize a wire message with postcard.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(msg)?)
}

/// Deserialize a wire message with postcard.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    Ok(postcard::from_bytes(bytes)?)
}
