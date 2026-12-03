//! Board keeper client (spec `docs/specs/2026-11-23-board-keeper.md`): the keep record, kept entries and images.
//!
//! Pure functions over `Core` that return effects, like `access.rs`. Nothing here writes an access record or
//! `access.pending`, and nothing that comes from the keeper or from a peer's keep record reaches the access code
//! (spec section 18). Every effect that reaches the keeper (`KeepOpen`, `KeepSend`, `KeepBlobs`) passes
//! [`allowed`] first: the Internet gate.

use crate::access::{self, Role, SignedAccess};
use crate::doc::{self, Board};
use crate::i18n::tr;
use crate::{net, sync, Core, Effect, Store};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::SigningKey;
use ref_keep::entry::{self, Entry, Payload, KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE};
use ref_keep::record::{self, Acl, Head, KeeperAddr, LinkEntry, NodeEntry, SignedKeep};
use ref_keep::wire::{self, FromKeeper, ToKeeper};
use ref_keep::{blob, keys};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Wait before an `Append` while a live peer is confirmed on the board (spec 8.6).
pub const KEEP_FLUSH_LIVE_MS: u64 = 2_000;
/// Wait before an `Append` while no live peer is confirmed.
pub const KEEP_FLUSH_SOLO_MS: u64 = 200;
/// Wait with no ticket peer answer before probing the keeper (spec 8.6, D8).
pub const KEEP_PROBE_WAIT_MS: u64 = 4_000;
/// Largest number of signer candidates tried during a D8 probe.
pub const MAX_PROBE_CANDIDATES: usize = 8;
/// Log size after which a writer uploads a snapshot.
pub const KEEP_COMPACT_BYTES: u64 = 512 * 1024;
/// Entries since the snapshot after which a writer uploads a snapshot.
pub const KEEP_COMPACT_ENTRIES: u64 = 500;
/// Largest random wait before that upload.
pub const KEEP_COMPACT_JITTER_MS: u64 = 5_000;
/// A member device waits this long before it uploads an image it did not add.
pub const KEEP_BLOB_GRACE_MS: u64 = 10_000;
/// A `Put` with no answer for this long may be sent again.
const PUT_TIMEOUT_MS: u64 = 30_000;
/// Held records kept per board (spec 6.3, rule 4).
const MAX_HELD: usize = 8;
/// Catch-up entries held back for one import stop at this many bytes (the rest is imported in another batch).
const MAX_CATCH_UP_BYTES: usize = 8 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    /// Tests lower the catch-up byte cap to cut a catch-up into several imports.
    static CATCH_UP_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_CATCH_UP_BYTES) };
}

fn catch_up_cap() -> usize {
    #[cfg(test)]
    return CATCH_UP_CAP.with(|c| c.get());
    #[cfg(not(test))]
    MAX_CATCH_UP_BYTES
}

/// What the Share dialog, the top bar and the library tile show (spec section 12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepStatus {
    /// Not kept.
    Off,
    /// Connection is "LAN only" and the board has no relay: the keeper is never contacted (kept or not).
    LanOnly,
    /// The first record and snapshot are on their way.
    TurningOn,
    /// The keeper has everything this device has.
    Kept,
    /// Edits are still to be sent.
    Behind,
    /// Access changed and the online copy is not updated yet (re-seal waiting, or a stale record).
    Pending,
    /// The keeper refused something; a reason code of `ref_keep::wire`.
    Problem(u8),
}

/// An entry from the keeper that passed every check (signature, writer, key). K5 imports `doc`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// Board id.
    pub board: String,
    /// The key that signed the entry (a node key or a link key), 64 hex.
    pub author: String,
    /// Display name carried in the entry payload (may be empty).
    pub name: String,
    /// A Loro update or snapshot.
    pub doc: Vec<u8>,
    /// Earlier entries of the same catch-up, held back so the importer takes them all at once (oldest first).
    pub earlier: Vec<Vec<u8>>,
    /// False while more catch-up entries follow (seq below the keeper's head): the importer may leave the
    /// board unsaved, one write at the end instead of one per entry (each write waits for the disk).
    pub persist: bool,
}

/// What [`on_net`] returns: effects, and the entries to import.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Effects for the shell.
    pub effects: Vec<Effect>,
    /// Entries to import, in order.
    pub accepted: Vec<Accepted>,
}

/// The keeper state of one board, persisted as `keep/<board>.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct State {
    /// Keep id in use; before a record is trusted, the id from `k=` or the ticket node.
    keep: Option<[u8; 16]>,
    /// The trusted keep record.
    record: Option<SignedKeep>,
    /// The trusted `rev`; never goes down.
    rev: u64,
    /// Records that passed the checks but are not trusted yet (rule 4, chain gaps).
    held: Vec<SignedKeep>,
    /// Board key of every epoch this device was given.
    keys: BTreeMap<u32, [u8; 32]>,
    /// Last entry seq processed.
    after: u64,
    /// The Loro version the keeper is known to have.
    kept: Vec<u8>,
    /// Ciphertext hash of every image this device uploaded, by file hash.
    uploaded: BTreeMap<String, [u8; 32]>,
    /// Record 1 is on its way.
    turning_on: bool,
    /// Signed `off` record waiting for keeper `Ack`.
    turning_off: Option<SignedKeep>,
    /// Someone lost a right and the re-seal is not done yet.
    reseal: bool,
    /// Last refusal from the keeper (0 = none).
    problem: u8,
    /// A kept snapshot was handed over for import.
    imported: bool,
    /// The comments-document version the keeper is known to have.
    comments_kept: Vec<u8>,
}

/// Per board, not persisted.
#[derive(Default)]
struct Run {
    opened: bool,
    up: bool,
    state: Option<wire::State>,
    in_flight: Option<u32>,
    dirty_since: Option<u64>,
    /// Compaction: (time to send, `snap_seq` when it was planned).
    compact: Option<(u64, u64)>,
    /// A `Put` in flight: (tag, sent at).
    put: Option<(u32, u64)>,
    listed: BTreeMap<[u8; 16], [u8; 8]>,
    listed_known: bool,
    missing_since: BTreeMap<String, u64>,
    failed: BTreeSet<String>,
    sent_blobs: Option<Vec<net::KeptBlob>>,
    need_record: bool,
    dropped: u64,
    /// Remaining keep ids to try on `Refused(REASON_NOT_KEPT)` during an untrusted D8 probe.
    probe: VecDeque<[u8; 16]>,
    probing: bool,
    /// Opened with the `k=` of a link: a refusal means the link no longer works.
    hinted: bool,
    /// The last `Open` carried a link proof: the keeper judges this device by the link.
    proved: bool,
    /// Record 1 is acked and the board's images are still going up (founder, no grace wait).
    first_upload: bool,
    /// Checked catch-up entries not handed over yet: imported together at the last one (each import rebuilds
    /// the whole board view), or on the next tick / disconnect. The newest entry is last.
    catch_up: Vec<Held>,
    catch_up_bytes: usize,
    /// Highest comment entry seq imported while board entries of the same catch-up are still held.
    comment_after: u64,
    /// Highest processed entry seq waiting behind a held or evicted keeper comment before advancing `st.after`.
    deferred_after: u64,
    /// Lowest keeper comment seq evicted from `held_kept_comments` (pins `st.after` until reopened below it).
    evicted_comment_seq: Option<u64>,
    /// A comments `Append` in flight.
    comments_in_flight: Option<u32>,
    /// The ID token sent in `Account` on this connection (spec 14.4); cleared when the connection goes.
    account: Option<String>,
}

/// A catch-up entry held back: its seq, the doc version it ends at, whether it is a snapshot, and the entry.
/// The cursor (`after`, `kept`) moves only when it is handed over, so a re-open fetches it again if it is dropped.
struct Held {
    seq: u64,
    end: Option<Vec<u8>>,
    snapshot: bool,
    entry: Accepted,
}

enum Tag {
    Append { board: String, version: Vec<u8> },
    AppendComments { board: String, version: Vec<u8> },
    Compact { board: String },
    Put { board: String, record: SignedKeep, key: (u32, [u8; 32]) },
    Off { board: String },
    Moved,
}

/// The part of `State` that must never reach disk ahead of the board file.
#[derive(Clone)]
struct Cursor {
    after: u64,
    kept: Vec<u8>,
    imported: bool,
}

/// Keeper client state of every board.
#[derive(Default)]
pub struct AllState {
    boards: BTreeMap<String, State>,
    run: BTreeMap<String, Run>,
    tags: BTreeMap<u32, Tag>,
    next_tag: u32,
    pub(super) keeper: Option<String>,
    /// Version of each closed board's saved file, so `status` never decodes a snapshot.
    versions: std::cell::RefCell<BTreeMap<String, Vec<u8>>>,
    /// The cursor (`after`, `kept`, `imported`) as of the last saved board file, while catch-up entries handed
    /// over since are not saved yet: `keep/<board>.json` holds this one until `doc_saved`, so a crash re-fetches.
    durable: std::cell::RefCell<BTreeMap<String, Cursor>>,
    /// Boards to keep online once they pass the Internet gate (Settings "Always", spec 12).
    waiting: BTreeSet<String>,
    /// `limits.account` of the keeper's last `Hello` (0 until one came: the closed test).
    level: u8,
    /// A keeper `Hello` came since start: before it, `level` is unknown and record 1 waits (it says whether
    /// `Account` must go first).
    hello_seen: bool,
    /// The keeper's last `Hello` advertised `CAP_KEEP_COMMENTS` (it takes `PutV2` and comment entries).
    comments_cap: bool,
    /// Boards whose record 1 waits for a sign-in, with the token the keeper refused (`None`: none was sent).
    sign_in_wait: BTreeMap<String, Option<String>>,
    /// A token the keeper answered `Account { ok: false }` to; it is not sent again.
    rejected: Option<String>,
    /// A fresh token was asked for since the last `Account { ok: true }` (at most one silent ask).
    token_asked: bool,
    /// A refused token already led to one fresh ask since the last `Account { ok: true }` (no loop).
    reasked: bool,
}

impl AllState {
    /// Read every `keep/<board>.json` of the store.
    pub(crate) fn load(store: &dyn Store) -> Self {
        let mut all = Self::default();
        for name in store.list("keep") {
            let Some(board) = name.strip_suffix(".json") else { continue };
            if !sync::valid_board_id(board) { continue; }
            if let Some(state) = store.read(&format!("keep/{name}")).and_then(|b| serde_json::from_slice(&b).ok()) {
                all.boards.insert(board.to_owned(), state);
            }
        }
        all.waiting = store.read(GATE_WAIT).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        all
    }
}

// ---------- small helpers ----------

fn hex(bytes: &[u8]) -> String {
    ref_keep::encode_hex(bytes)
}

/// A node id as the transport prints it (64 hex or 52 base32) to its key bytes.
fn node_bytes(node: &str) -> Option<[u8; 32]> {
    if node.len() == 64 {
        return ref_keep::decode_hex_exact::<32>(node).ok();
    }
    if node.len() != 52 { return None; }
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(32), 0u32, 0u32);
    for b in node.bytes() {
        let v = match b.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | u32::from(v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    out.try_into().ok()
}

fn me(core: &Core) -> Option<[u8; 32]> {
    node_bytes(&core.device.node_id())
}

fn device_sign(core: &Core, bytes: &[u8]) -> Result<[u8; 64]> {
    ref_keep::decode_hex_exact::<64>(&core.device.sign(bytes)).context("Device signing failed")
}

fn state<'a>(core: &'a Core, board: &str) -> Option<&'a State> {
    core.keep.boards.get(board)
}

fn run<'a>(core: &'a mut Core, board: &str) -> &'a mut Run {
    core.keep.run.entry(board.to_owned()).or_default()
}

/// Lowest keeper comment seq still waiting (held in memory or evicted on overflow): `st.after` must stay below it.
fn min_pending_comment_seq(core: &Core, board: &str) -> Option<u64> {
    let held = sync::held_comment_seq(core, board);
    let evicted = core.keep.run.get(board).and_then(|r| r.evicted_comment_seq);
    match (held, evicted) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn effective_after(core: &Core, board: &str, after: u64) -> u64 {
    min_pending_comment_seq(core, board).map_or(after, |seq| after.min(seq.saturating_sub(1)))
}

/// Record that `seq` was processed and advance `st.after` only as far as no held/evicted keeper comment pins it.
fn advance_after(core: &mut Core, board: &str, seq: u64) {
    let next = {
        let r = run(core, board);
        r.deferred_after = r.deferred_after.max(seq);
        r.deferred_after
    };
    let capped = effective_after(core, board, next);
    let cur_capped = state(core, board).map(|st| effective_after(core, board, st.after));
    if let (Some(st), Some(cur)) = (core.keep.boards.get_mut(board), cur_capped) {
        st.after = cur.max(capped);
    }
}

/// Write `keep/<board>.json`; the cursor part is the one saved with the board file (`durable`).
fn save(core: &Core, board: &str) {
    let Some(st) = state(core, board) else { return };
    // A comment entry held or evicted for missing history is fetched again after a restart.
    let below = min_pending_comment_seq(core, board).map(|seq| seq.saturating_sub(1));
    let bytes = match (core.keep.durable.borrow().get(board), below) {
        (Some(c), _) => {
            let mut st = st.clone();
            (st.after, st.kept, st.imported) = (c.after, c.kept.clone(), c.imported);
            st.after = below.map_or(st.after, |b| st.after.min(b));
            serde_json::to_vec(&st)
        }
        (None, Some(b)) if st.after > b => {
            let mut st = st.clone();
            st.after = b;
            serde_json::to_vec(&st)
        }
        (None, _) => serde_json::to_vec(st),
    };
    if let Ok(bytes) = bytes {
        let _ = core.store.write(&format!("keep/{board}.json"), &bytes);
    }
}

pub(crate) fn hint_keep(core: &Core, board: &str) -> Option<[u8; 16]> {
    state(core, board).and_then(|s| s.keep)
}

/// Kept comment entries evicted from `held_kept_comments` still pin `st.after` below their lowest seq until reopen.
pub(crate) fn evicted_comments(core: &mut Core, board: &str, seqs: impl IntoIterator<Item = u64>) {
    let Some(min_seq) = seqs.into_iter().min() else { return };
    let r = run(core, board);
    r.evicted_comment_seq = Some(r.evicted_comment_seq.map_or(min_seq, |cur| cur.min(min_seq)));
    let limit = min_seq.saturating_sub(1);
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.after = st.after.min(limit);
    }
    save(core, board);
}

/// Rewind the keeper cursor after discarding unsent local comments, and reopen so kept comments are fetched again
/// when this device still has active access to the board.
pub(crate) fn rewind_comments(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(st) = core.keep.boards.get_mut(board) else { return Vec::new() };
    st.after = 0;
    st.comments_kept.clear();
    core.keep.durable.get_mut().remove(board);
    if let Some(r) = core.keep.run.get_mut(board) {
        r.comment_after = 0;
        r.deferred_after = 0;
        r.evicted_comment_seq = None;
        r.comments_in_flight = None;
    }
    save(core, board);
    let me = core.device.node_id();
    let now = core.device.now_ms();
    let active = access::record(core, board).is_some_and(|r| access::active_role_of(&r, &me, now).is_some());
    if is_kept(core, board) && active {
        open(core, board, None, None)
    } else {
        Vec::new()
    }
}

fn forget_board(core: &mut Core, board: &str) {
    core.keep.boards.remove(board);
    core.keep.durable.get_mut().remove(board);
    let _ = core.store.remove(&format!("keep/{board}.json"));
}

/// Close `board` at the keeper if it is open (leaving a session or losing access).
pub(crate) fn close(core: &mut Core, board: &str) -> Vec<Effect> {
    if core.keep.run.remove(board).is_some_and(|r| r.opened) {
        vec![out(net::Out::KeepClose { board: board.into() })]
    } else {
        Vec::new()
    }
}

/// Clear persisted and in-memory keeper state for `board` (called when forgetting a board's access).
pub(crate) fn forget(core: &mut Core, board: &str) {
    forget_board(core, board);
    core.keep.versions.borrow_mut().remove(board);
    core.keep.run.remove(board);
    core.keep.sign_in_wait.remove(board);
    core.keep.tags.retain(|_, t| match t {
        Tag::Append { board: b, .. }
        | Tag::AppendComments { board: b, .. }
        | Tag::Compact { board: b }
        | Tag::Put { board: b, .. }
        | Tag::Off { board: b } => b != board,
        Tag::Moved => true,
    });
}

/// Head and acl of a record that was verified when it was trusted.
fn parse(rec: &SignedKeep) -> Option<(Head, Acl)> {
    Some((serde_json::from_slice(&rec.head).ok()?, serde_json::from_slice(&rec.acl).ok()?))
}

fn trusted(core: &Core, board: &str) -> Option<(Head, Acl)> {
    parse(state(core, board)?.record.as_ref()?)
}

/// Parse a node id (hex or base32) into its 32-byte key.
pub(crate) fn node_key(node: &str) -> Option<[u8; 32]> {
    node_bytes(node.trim())
}

/// `(key, write, comment)` entries from the trusted keep record. When `links_only` is true (an authoritative
/// access record is present), omit `acl.nodes` so lagging keep reseals cannot keep removed device keys writable.
pub(crate) fn acl_entries(core: &Core, board: &str, links_only: bool) -> Vec<([u8; 32], bool, bool)> {
    let Some((head, acl)) = trusted(core, board) else { return Vec::new() };
    if head.off { return Vec::new(); }
    let mut out = Vec::new();
    if !links_only {
        for n in &acl.nodes {
            out.push((n.key, n.write, n.write || n.comment));
        }
    }
    for l in &acl.links {
        if !out.iter().any(|(k, _, _)| *k == l.key) {
            out.push((l.key, l.write, l.write || l.comment));
        }
    }
    out
}

/// The link key an un-admitted first-time link guest signs its board and comment changes with (spec §2.3).
pub(crate) fn link_signer(core: &Core, board: &str) -> Option<std::sync::Arc<dyn crate::op_sign::OpSigner>> {
    if my_role(core, board).is_some() { return None; }
    let rev = access::record(core, board).map_or(0, |r| r.body.rev);
    Some(std::sync::Arc::new(crate::op_sign::SigningKeySigner::new(grant_key(core, board)?, rev)))
}

fn out(effect: net::Out) -> Effect {
    Effect::Net(effect)
}

fn send(board: &str, msg: &ToKeeper) -> Vec<Effect> {
    wire::encode(msg).map(|frame| vec![out(net::Out::KeepSend { board: board.into(), frame })]).unwrap_or_default()
}

/// `Ctrl::Keep` to the board's peers.
fn share(board: &str, rec: &SignedKeep) -> Vec<Effect> {
    wire::encode(rec).map(|bytes| vec![out(net::Out::KeepRecord { board: board.into(), bytes })]).unwrap_or_default()
}

fn new_tag(core: &mut Core, tag: Tag) -> u32 {
    core.keep.next_tag = core.keep.next_tag.wrapping_add(1).max(1);
    let id = core.keep.next_tag;
    core.keep.tags.insert(id, tag);
    id
}

fn vv(bytes: &[u8]) -> loro::VersionVector {
    loro::VersionVector::decode(bytes).unwrap_or_else(|_| loro::VersionVector::new())
}

pub(crate) fn merged(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut v = vv(a);
    v.merge(&vv(b));
    v.encode()
}

/// Whether version `a` holds every operation of version `b`.
pub(crate) fn includes(a: &[u8], b: &[u8]) -> bool {
    vv(a).includes_vv(&vv(b))
}

/// Version of a saved snapshot from its header (no full decode).
fn file_version(bytes: &[u8]) -> Option<Vec<u8>> {
    loro::LoroDoc::decode_import_blob_meta(bytes, false).ok().map(|m| m.partial_end_vv.encode())
}

/// A board file was written (`library::persist`): remember its version for `status`, and save the cursor of
/// the catch-up entries it now holds.
pub(crate) fn doc_saved(core: &Core, board: &str, snapshot: &[u8]) {
    let mut versions = core.keep.versions.borrow_mut();
    match file_version(snapshot) {
        Some(v) => { versions.insert(board.to_owned(), v); }
        None => { versions.remove(board); }
    }
    drop(versions);
    doc_current(core, board);
}

/// The board file holds every catch-up entry handed over so far (just saved, or nothing new): save the cursor.
pub(crate) fn doc_current(core: &Core, board: &str) {
    let held = core.keep.durable.borrow_mut().remove(board).is_some();
    if held {
        save(core, board);
    }
}

/// The board's version: the open doc, else the cached version of its file (read once).
fn doc_version(core: &Core, board: &str) -> Option<Vec<u8>> {
    if core.board_id.as_deref() == Some(board) {
        return core.board.as_ref().map(Board::version);
    }
    if let Some(v) = core.keep.versions.borrow().get(board) {
        return Some(v.clone());
    }
    let v = file_version(&core.store.read(&format!("boards/{board}/doc.loro"))?)?;
    core.keep.versions.borrow_mut().insert(board.to_owned(), v.clone());
    Some(v)
}

fn with_doc<T>(core: &Core, board: &str, f: impl FnOnce(&Board) -> T) -> Option<T> {
    if core.board_id.as_deref() == Some(board) {
        return core.board.as_ref().map(f);
    }
    let bytes = core.store.read(&format!("boards/{board}/doc.loro"))?;
    Board::from_snapshot(&bytes, core.seed).ok().as_ref().map(f)
}

fn jitter() -> u64 {
    let r = keys::random32();
    u64::from_le_bytes(r[..8].try_into().unwrap_or_default()) % (KEEP_COMPACT_JITTER_MS + 1)
}

// ---------- the access record, read only ----------

fn key_role(rec: &SignedAccess, key: &[u8; 32]) -> Option<Role> {
    let is = |n: &String| node_bytes(n).as_ref() == Some(key);
    rec.body.members.iter().find(|m| m.nodes.iter().any(is)).map(|m| m.role)
        .or_else(|| rec.body.guests.iter().find(|g| is(&g.node)).map(|g| g.role))
}

fn keys_of(nodes: BTreeSet<String>) -> Vec<[u8; 32]> {
    nodes.iter().filter_map(|n| node_bytes(n)).collect()
}

fn is_signer(rec: &SignedAccess, key: &[u8; 32]) -> bool {
    keys_of(access::signers(&rec.body)).contains(key)
}

fn is_owner_key(rec: &SignedAccess, key: &[u8; 32]) -> bool {
    keys_of(access::owner_nodes(&rec.body)).contains(key)
}

fn my_role(core: &Core, board: &str) -> Option<Role> {
    let me = core.device.node_id();
    access::record(core, board).and_then(|r| access::role_of(&r, &me))
}

fn grant_key(core: &Core, board: &str) -> Option<SigningKey> {
    let (id, secret) = core.access.pending.get(board)?.grant.clone()?;
    Some(keys::link_key(board, &id, &secret))
}

/// The auth secret of a link this device created (the URL secret, or the password-derived one).
fn link_secret(core: &Core, board: &str, id: &str) -> Option<String> {
    access::link_auth_secret(core, board, id)
}

/// `idHash` of a link in the keep record: a password link hashes its `secret_hash` in too, so setting, changing or
/// clearing the password gives the link a new entry (and key) instead of carrying the old one over.
fn link_hash(salt: &[u8; 32], link: &access::Link) -> [u8; 16] {
    if link.has_password {
        keys::link_id_hash_with_secret(salt, &link.id, &link.secret_hash)
    } else {
        keys::link_id_hash(salt, &link.id)
    }
}

/// `(write, comment)` a role gives in the keep record (`comment` only for comments-only roles).
fn rights(role: Role) -> (bool, bool) {
    let write = role.edits_board();
    (write, !write && role.comments())
}

/// Whether `next` keeps every right `prev` gave (a board writer may comment too).
fn keeps_rights(prev: (bool, bool), next: (bool, bool)) -> bool {
    (next.0 || !prev.0) && (next.0 || next.1 || !prev.1)
}

fn link_keepable(link: &access::Link) -> bool {
    !link.revoked && !link.approval && link.max_uses.is_none()
}

fn link_usable(link: &access::Link, now: u64) -> bool {
    link_keepable(link) && link.expires_ms.is_none_or(|e| e > now)
}

/// Rule 5: the record gives a right that the access record does not. Expiry is not looked at.
fn stale(core: &Core, board: &str, head: &Head, acl: &Acl) -> bool {
    let Some(rec) = access::record(core, board) else { return false };
    if head.access_rev > rec.body.rev { return false; }
    let bad_node = acl.nodes.iter().any(|n| match key_role(&rec, &n.key) {
        None => true,
        Some(role) => !keeps_rights((n.write, n.comment), rights(role)),
    });
    let bad_link = acl.links.iter().any(|e| {
        !rec.body.links.iter().any(|l| {
            link_keepable(l) && link_hash(&head.salt, l) == e.id_hash && keeps_rights((e.write, e.comment), rights(l.role))
        })
    });
    bad_node || bad_link
}

// ---------- the contract ----------

/// The Internet gate (spec section 3): the keeper is used for a board only while the board uses the Internet.
pub fn allowed(core: &Core, board: &str) -> bool {
    sync::uses_relay(core, Some(board))
}

/// Configured keeper address (`"<node id>@<relay url>"`), if any.
pub fn keeper(core: &Core) -> Option<&str> {
    core.keep.keeper.as_deref()
}

/// Whether a keeper can be used: one is set, or one would be picked when sync starts (env, link, keep record, build
/// default). Share and Settings ask this before the transport runs; the address itself is chosen at start, once the
/// open board is known, so a cold start never dials another board's keeper.
pub fn keeper_available(core: &Core) -> bool {
    keeper(core).is_some() || crate::sync::default_keeper(core).is_some()
}

/// Set the keeper address (`"<node id>@<relay url>"`) and tell the transport.
/// Tests: the keeper's Hello (accounts off) came already, so record 1 goes at once.
#[cfg(test)]
pub(crate) fn hello_came(core: &mut Core) {
    core.keep.hello_seen = true;
}

pub fn set_keeper(core: &mut Core, addr: Option<String>) -> Vec<Effect> {
    core.keep.keeper = addr.clone();
    vec![out(net::Out::Keeper { addr })]
}

/// Where a keeper address from a link (`keeper=`, dev builds) is saved.
const LINK_KEEPER: &str = "sync/keeper.txt";

/// Use the keeper address of a link and save it, so the next start still reaches that keeper.
pub(crate) fn set_link_keeper(core: &mut Core, addr: String) -> Vec<Effect> {
    let _ = core.store.write(LINK_KEEPER, addr.as_bytes());
    set_keeper(core, Some(addr))
}

/// The keeper address saved from a link, if any.
pub(crate) fn link_keeper(core: &Core) -> Option<String> {
    let addr = String::from_utf8(core.store.read(LINK_KEEPER)?).ok()?;
    Some(addr.trim().to_owned()).filter(|a| a.contains('@'))
}

/// The keeper named by a trusted keep record (the open board's first), for a start with no keeper set.
pub(crate) fn record_keeper(core: &Core) -> Option<String> {
    let open = core.board_id.iter().cloned();
    open.chain(core.keep.boards.keys().cloned()).find_map(|b| pending_off(core, &b).or_else(|| {
        trusted(core, &b).map(|(head, _)| head).filter(|head| !head.off)
    })).map(|head| keeper_setting(&head.keeper))
}

pub(crate) fn pending_off(core: &Core, board: &str) -> Option<Head> {
    // This record is signed locally when turning off, including when rebased on a newer trusted head.
    let (head, _) = parse(state(core, board)?.turning_off.as_ref()?)?;
    head.off.then_some(head)
}

fn keeper_setting(addr: &KeeperAddr) -> String {
    format!("{}@{}", hex(&addr.node), addr.relay)
}

/// Keep id of a kept board (trusted keep record that is not turned off).
pub fn keep_id(core: &Core, board: &str) -> Option<[u8; 16]> {
    if state(core, board).is_some_and(|s| s.turning_off.is_some()) { return None; }
    trusted(core, board).filter(|(h, _)| !h.off).map(|(h, _)| h.keep_id)
}

/// Whether this device trusts a keep record for the board.
/// This device has keeper state for `board` (a keep id, a record or keys).
pub(crate) fn holds(core: &Core, board: &str) -> bool {
    state(core, board).is_some_and(|s| s.keep.is_some() || s.record.is_some() || !s.keys.is_empty())
}

pub fn is_kept(core: &Core, board: &str) -> bool {
    keep_id(core, board).is_some()
}

/// Emit `Out::KeepRecord` (`Ctrl::Keep`) for a board's trusted keep record (spec 6.4, e.g. on `PeerUp`).
/// Peer-to-peer only, so it still runs in LAN-only mode.
pub fn share_record(core: &Core, board: &str) -> Vec<Effect> {
    if !is_kept(core, board) || state(core, board).is_some_and(|s| s.turning_on) { return Vec::new(); }
    let Some(rec) = state(core, board).and_then(|s| s.record.as_ref()) else { return Vec::new() };
    share(board, rec)
}

/// The role a first-time link guest has through the keep record; `Some` only after the kept snapshot was imported.
pub fn link_role(core: &Core, board: &str) -> Option<Role> {
    if !state(core, board)?.imported { return None; }
    if my_role(core, board).is_some() { return None; }
    let key = grant_key(core, board)?.verifying_key().to_bytes();
    let (_, acl) = trusted(core, board)?;
    acl.link(&key).map(|l| if l.write { Role::Editor } else if l.comment { Role::Commenter } else { Role::Viewer })
}

/// Whether this device may edit: its role in the access record, or, with no role there, an edit link.
pub fn writer(core: &Core, board: &str) -> bool {
    match my_role(core, board) {
        Some(role) => role.edits_board(),
        None => link_role(core, board).is_some_and(Role::edits_board),
    }
}

/// Spec section 10, rule 2: whether an entry signed by `author` may be imported.
pub fn may_write(core: &Core, board: &str, author: &[u8; 32]) -> bool {
    let Some((head, acl)) = trusted(core, board) else { return false };
    let in_keep = acl.node(author).map(|n| n.write).or_else(|| acl.link(author).map(|l| l.write)).unwrap_or(false);
    if !in_keep { return false; }
    let Some(rec) = access::record(core, board) else { return true };
    if let Some(role) = key_role(&rec, author) {
        return role.edits_board();
    }
    let Some(entry) = acl.link(author) else { return false };
    rec.body.links.iter().any(|l| {
        link_hash(&head.salt, l) == entry.id_hash && l.role.edits_board() && link_keepable(l)
    })
}

/// Whether a comment entry signed by `author` may be imported (rule 2 with the comment right).
pub fn may_comment(core: &Core, board: &str, author: &[u8; 32]) -> bool {
    let Some((head, acl)) = trusted(core, board) else { return false };
    let scope = |w: bool, c: bool| w || c;
    let in_keep = acl.node(author).map(|n| scope(n.write, n.comment))
        .or_else(|| acl.link(author).map(|l| scope(l.write, l.comment))).unwrap_or(false);
    if !in_keep { return false; }
    let Some(rec) = access::record(core, board) else { return true };
    if let Some(role) = key_role(&rec, author) {
        return role.comments();
    }
    let Some(entry) = acl.link(author) else { return false };
    rec.body.links.iter().any(|l| link_hash(&head.salt, l) == entry.id_hash && l.role.comments() && link_keepable(l))
}

/// Whether the keeper has everything this device has.
pub fn acked(core: &Core, board: &str) -> bool {
    let Some(st) = state(core, board) else { return false };
    if st.record.is_none() || core.keep.run.get(board).is_some_and(|r| r.in_flight.is_some()) {
        return false;
    }
    doc_version(core, board).is_some_and(|v| includes(&st.kept, &v))
}

/// The state the UI shows (spec section 12).
pub fn status(core: &Core, board: &str) -> KeepStatus {
    if !allowed(core, board) { return KeepStatus::LanOnly; }
    let Some(st) = state(core, board) else { return KeepStatus::Off };
    if st.turning_off.is_some() {
        return if st.problem != 0 { KeepStatus::Problem(st.problem) } else { KeepStatus::Off };
    }
    let Some((head, acl)) = trusted(core, board).filter(|(h, _)| !h.off) else {
        return if st.problem != 0 { KeepStatus::Problem(st.problem) } else { KeepStatus::Off };
    };
    if st.turning_on { return KeepStatus::TurningOn; }
    if st.problem != 0 { return KeepStatus::Problem(st.problem); }
    let img = images(core, board);
    // The keeper refuses images only over the board limit (spec 15); the document still syncs.
    if img.refused > 0 { return KeepStatus::Problem(wire::REASON_OVER_LIMIT); }
    if st.reseal || stale(core, board, &head, &acl) { return KeepStatus::Pending; }
    if !acked(core, board) { return KeepStatus::Behind; }
    if img.left == 0 { return KeepStatus::Kept; }
    if core.keep.run.get(board).is_some_and(|r| r.first_upload) { KeepStatus::TurningOn } else { KeepStatus::Behind }
}

/// Images of the open board as the Share dialog counts them (spec 12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Images {
    /// At the keeper.
    pub done: usize,
    /// Still to go up from this device.
    pub left: usize,
    /// Refused by the keeper.
    pub refused: usize,
}

/// Count the open board's images: at the keeper, still to upload from here, refused.
pub(crate) fn images(core: &Core, board: &str) -> Images {
    let mut out = Images::default();
    if core.board_id.as_deref() != Some(board) { return out; }
    let (Some(doc), Some(st)) = (core.board.as_ref(), state(core, board)) else { return out };
    let r = core.keep.run.get(board);
    let uploader = writer(core, board);
    let member = access::is_member(core, board, &core.device.node_id());
    let first = st.turning_on || r.is_some_and(|r| r.first_upload);
    let added: BTreeSet<String> = if uploader { sync::pending_uploads_for(core, board).into_iter().collect() } else { BTreeSet::new() };
    let hashes: BTreeSet<&str> = doc.items().iter().filter_map(|i| i.asset.as_deref())
        .filter(|h| crate::library::valid_blob_hash(h)).collect();
    // The top bar asks for this on every frame: derive each key's id key once, not once per image.
    let listed_ids: Vec<[u8; 32]> = match r {
        Some(r) if !r.listed.is_empty() => st.keys.values().map(keys::blob_id_key).collect(),
        _ => Vec::new(),
    };
    let listed = |hash: &str| {
        !listed_ids.is_empty()
            && r.is_some_and(|r| {
                ref_keep::decode_hex_exact::<32>(&hash.to_ascii_lowercase())
                    .is_ok_and(|file| listed_ids.iter().any(|k| r.listed.contains_key(&blob::blob_id_with(k, &file))))
            })
    };
    for hash in hashes {
        if st.uploaded.contains_key(hash) || listed(hash) {
            out.done += 1;
        } else if r.is_some_and(|r| r.failed.contains(hash)) {
            out.refused += 1;
        } else if uploader && (added.contains(hash) || ((member || first) && crate::library::has_blob(core, Some(board), hash))) {
            out.left += 1;
        }
    }
    out
}

/// Access changed and the online copy does not show it yet (re-seal waiting, newer access record, or a stale record).
pub(crate) fn access_pending(core: &Core, board: &str) -> bool {
    if state(core, board).is_some_and(|s| s.reseal) { return true; }
    let Some((head, acl)) = trusted(core, board) else { return false };
    access::record(core, board).is_some_and(|r| head.access_rev < r.body.rev) || stale(core, board, &head, &acl)
}

/// Whether the trusted keep record lists the guest link `id`.
pub(crate) fn link_kept(core: &Core, board: &str, link: &access::Link) -> bool {
    trusted(core, board).is_some_and(|(head, acl)| acl.link_by_id_hash(&link_hash(&head.salt, link)).is_some())
}

/// A link guest whose link (opened with its `k=`) the keeper refused: the link expired or was revoked.
pub(crate) fn link_refused(core: &Core, board: &str) -> bool {
    my_role(core, board).is_none()
        && core.access.pending.get(board).is_some_and(|p| p.grant.is_some())
        && core.keep.run.get(board).is_some_and(|r| r.hinted)
        && state(core, board).is_some_and(|s| matches!(s.problem, wire::REASON_LINK_EXPIRED | wire::REASON_NOT_ALLOWED))
}

/// Where the boards waiting for the Internet gate are saved.
const GATE_WAIT: &str = "sync/keep-wait.json";

/// Settings "Always" with the Internet gate closed: keep the board online once it opens (spec 12).
pub(crate) fn keep_when_allowed(core: &mut Core, board: &str) {
    if core.keep.waiting.insert(board.into()) {
        save_waiting(core);
    }
}

fn save_waiting(core: &Core) {
    if let Ok(bytes) = serde_json::to_vec(&core.keep.waiting) {
        let _ = core.store.write(GATE_WAIT, &bytes);
    }
}

/// Turn keeping on (owner devices only, spec D3): record 1, sent with the first snapshot.
pub fn turn_on(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    ensure!(allowed(core, board), tr("Turn on Internet connection to keep this board online"));
    let rec = access::record(core, board).context(tr("Share this board first."))?;
    let me = me(core).context(tr("This device has no key yet."))?;
    ensure!(is_owner_key(&rec, &me), tr("Only the owner can keep this board online."));
    ensure!(!is_kept(core, board), tr("This board is already kept online."));
    let keeper = keeper_addr(core).context(tr("Keep online is not available yet."))?;
    if core.keep.level != wire::ACCOUNT_OFF && usable_token(core).is_none() {
        return Ok(sign_in_needed(core, board, None));
    }
    let (version, snapshot) = with_doc(core, board, |d| (d.version(), d.snapshot())).context(tr("Board not found on device"))?;
    let snapshot = snapshot?;
    let salt = keys::keep_salt(board);
    let keep = keys::keep_id(&salt, &me);
    let bck = keys::random32();
    let now = core.device.now_ms();
    let acl = Acl {
        nodes: node_entries(&rec, &keep, 1, &bck, core.device.now_ms()),
        links: link_entries(core, board, &rec, &salt, None, &keep, 1, &bck, now),
        prev_keys: keys::prev_keys_seal(&bck, &keep, 1, &[]),
        seal_vv: keys::seal_vv(&bck, &keep, 1, &version),
    };
    let head = Head {
        v: 1, keep_id: keep, salt, founder: me, rev: 1, access_rev: rec.body.rev, epoch: 1, signer: me,
        signers: keys_of(access::signers(&rec.body)), owners: keys_of(access::owner_nodes(&rec.body)),
        keeper, acl_hash: [0; 32], off: false, moved: None,
    };
    let signed = record::sign_with(&head, &acl, |b| device_sign(core, b))?;
    let snap = seal(core, board, keep, KIND_SNAPSHOT, 1, 0, bck, snapshot).context(tr("Could not encrypt the board."))?;
    core.keep.boards.insert(board.into(), State {
        keep: Some(keep), record: Some(signed.clone()), rev: 1, keys: BTreeMap::from([(1, bck)]), kept: version,
        turning_on: true, ..Default::default()
    });
    save(core, board);
    let tag = new_tag(core, Tag::Put { board: board.into(), record: signed.clone(), key: (1, bck) });
    core.keep.sign_in_wait.remove(board);
    let mut effects = open(core, board, None, None);
    // Before the keeper's Hello it is not known whether Account must go first: the Hello sends record 1.
    if !core.keep.hello_seen {
        core.keep.tags.remove(&tag);
        return Ok(effects);
    }
    run(core, board).put = Some((tag, now));
    send_account(core, board, &mut effects);
    effects.extend(send(board, &ToKeeper::Put { keep, tag, record: signed, snapshot: Some(snap) }));
    Ok(effects)
}

/// Turn keeping off (owner devices only): a record with `off`; the keeper deletes the board's data.
pub fn turn_off(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    ensure!(allowed(core, board), tr("Turn on Internet connection to update the online copy"));
    let rec = access::record(core, board).context(tr("Share this board first."))?;
    let me = me(core).context(tr("This device has no key yet."))?;
    ensure!(is_owner_key(&rec, &me), tr("Only the owner can keep this board online."));
    let (head, acl) = trusted(core, board).context(tr("This board is not kept online."))?;
    let signed = next_record(core, &head, &acl, |h| h.off = true)?;
    let now = core.device.now_ms();
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.turning_off = Some(signed.clone());
        st.turning_on = false;
        st.problem = 0;
        save(core, board);
    }
    let mut effects = if !core.keep.run.get(board).is_some_and(|r| r.opened) {
        open_keep(core, board, head.keep_id, false)
    } else {
        Vec::new()
    };
    let tag = new_tag(core, Tag::Off { board: board.into() });
    run(core, board).put = Some((tag, now));
    effects.extend(send(board, &ToKeeper::Put { keep: head.keep_id, tag, record: signed, snapshot: None }));
    Ok(effects)
}

fn probe_candidates(core: &Core, board: &str, hint: Option<[u8; 16]>, ticket_node: Option<&str>) -> Vec<[u8; 16]> {
    let salt = keys::keep_salt(board);
    let mut out = Vec::new();
    let mut push = |k: [u8; 16]| {
        if out.len() < MAX_PROBE_CANDIDATES && !out.contains(&k) {
            out.push(k);
        }
    };
    if let Some(k) = hint {
        push(k);
        return out;
    }
    if let Some(k) = ticket_node.and_then(node_bytes).map(|n| keys::keep_id(&salt, &n)) {
        push(k);
    } else if !core.keep.run.get(board).is_some_and(|r| r.probing)
        && let Some(k) = state(core, board).and_then(|s| s.keep)
    {
        push(k);
    }
    if let Some(rec) = access::record(core, board) {
        // Owner devices are the only ones allowed to found a kept board (spec D3), so try them first.
        for key in keys_of(access::owner_nodes(&rec.body)) {
            push(keys::keep_id(&salt, &key));
        }
        for key in keys_of(access::signers(&rec.body)) {
            push(keys::keep_id(&salt, &key));
        }
    }
    out
}

fn open_keep(core: &mut Core, board: &str, keep: [u8; 16], probing: bool) -> Vec<Effect> {
    let proof = match (my_role(core, board), grant_key(core, board), me(core), keeper_node(core, board)) {
        (None, Some(key), Some(me), Some(keeper)) => wire::encode(&wire::link_proof(&key, &keep, &me, &keeper)).ok(),
        _ => None,
    };
    let cur_after = state(core, board).map_or(0, |s| s.after);
    let after = effective_after(core, board, cur_after);
    let st = core.keep.boards.entry(board.into()).or_default();
    st.keep = Some(keep);
    st.after = after;
    if !probing {
        save(core, board);
    }
    let r = run(core, board);
    r.opened = true;
    r.probing = probing;
    r.proved = proof.is_some();
    if !probing && r.evicted_comment_seq.is_some() {
        r.deferred_after = after;
        r.evicted_comment_seq = None;
    }
    vec![out(net::Out::KeepOpen { board: board.into(), keep, proof, after })]
}

/// Open a board at the keeper. `hint` is the `k=` of a link, `ticket_node` the node of its ticket.
/// A device with a link grant and no role in the access record proves the link.
/// When no keep record is trusted yet, probes up to [`MAX_PROBE_CANDIDATES`] signer candidates (spec D8),
/// advancing on `Refused(REASON_NOT_KEPT)`.
pub fn open(core: &mut Core, board: &str, hint: Option<[u8; 16]>, ticket_node: Option<&str>) -> Vec<Effect> {
    if !allowed(core, board) { return Vec::new(); }
    let head = pending_off(core, board).or_else(|| {
        trusted(core, board).map(|(head, _)| head).filter(|head| !head.off)
    });
    if let Some(head) = head {
        run(core, board).probe.clear();
        return open_keep(core, board, head.keep_id, false);
    }
    let mut candidates = probe_candidates(core, board, hint, ticket_node);
    if candidates.is_empty() { return Vec::new(); }
    let first = candidates.remove(0);
    let r = run(core, board);
    r.probe = candidates.into();
    r.hinted = hint.is_some();
    open_keep(core, board, first, true)
}

/// After the Connection setting or a board's relay changed: close or open the keeper for every kept board.
pub fn gate_changed(core: &mut Core) -> Vec<Effect> {
    let mut effects = Vec::new();
    let open_now: Vec<String> = core.keep.waiting.iter().filter(|b| allowed(core, b)).cloned().collect();
    for board in open_now {
        core.keep.waiting.remove(&board);
        save_waiting(core);
        let always = matches!(core.settings.get("keepDefault"), Some(crate::settings::Value::Text(v)) if v == "always");
        if always && !is_kept(core, &board) && let Ok(fx) = turn_on(core, &board) {
            effects.extend(fx);
        }
    }
    let boards: Vec<String> = core.keep.boards.keys().cloned().collect();
    for board in boards {
        let opened = core.keep.run.get(&board).is_some_and(|r| r.opened);
        if allowed(core, &board) {
            if !opened && (is_kept(core, &board) || pending_off(core, &board).is_some()) {
                effects.extend(open(core, &board, None, None));
            }
        } else if opened {
            let was_probing = core.keep.run.remove(&board).is_some_and(|r| r.probing);
            if was_probing
                && state(core, &board).is_some_and(|s| s.record.is_none() && s.held.is_empty() && s.keys.is_empty() && s.after == 0 && s.problem == 0)
            {
                forget_board(core, &board);
            }
            effects.push(out(net::Out::KeepClose { board }));
        }
    }
    effects
}

/// Send the edits the keeper lacks now, also while another `Append` is in flight (spec 8.1).
pub fn flush(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    let now = core.device.now_ms();
    append(core, &board, now, Flush::Force)
}

/// Right after a local comment write: send it to the keeper (comments never wait for a live peer).
pub fn send_comments_now(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    append_comments(core, &board)
}

/// Right after a local edit (the shells' send-now path, 50 ms gap): with no live peer the edit goes to the keeper
/// at once instead of on a later tick; with a live peer only the `KEEP_FLUSH_LIVE` wait starts here.
pub fn send_now(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    let now = core.device.now_ms();
    append(core, &board, now, Flush::Now)
}

/// Timers: edit flush (8.1), compaction (8.4), the image list (11), and reconcile when a listed link expired.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let mut effects = resume_after_sign_in(core);
    let boards: Vec<String> = core.keep.boards.keys().cloned().collect();
    for board in boards {
        if !allowed(core, &board) { continue; }
        if let Some(r) = core.keep.run.get_mut(&board)
            && r.put.is_some_and(|(_, at)| now.saturating_sub(at) > PUT_TIMEOUT_MS)
        {
            r.put = None;
        }
        if state(core, &board).is_some_and(|s| s.turning_off.is_some()) {
            if !core.keep.run.get(&board).is_some_and(|r| r.put.is_some()) {
                effects.extend(resend_off(core, &board, now));
            }
            continue;
        }
        if trusted(core, &board).is_none() { continue; }
        if member_reopen_due(core, &board) {
            effects.extend(open(core, &board, None, None));
        }
        if state(core, &board).is_some_and(|s| s.turning_on) {
            if !core.keep.run.get(&board).is_some_and(|r| r.put.is_some()) {
                effects.extend(resend_first(core, &board, now));
            }
            continue;
        }
        effects.extend(account_kept(core, &board));
        effects.extend(append(core, &board, now, Flush::Tick));
        effects.extend(append_comments(core, &board));
        effects.extend(compact(core, &board, now));
        effects.extend(blob_list(core, &board, now));
        effects.extend(reconcile_inner(core, &board));
    }
    effects
}

/// Record 1 had no answer (timeout, restart): send it again with a fresh snapshot.
fn resend_first(core: &mut Core, board: &str, now: u64) -> Vec<Effect> {
    if !core.keep.hello_seen { return Vec::new(); }
    let Some(st) = state(core, board) else { return Vec::new() };
    let (Some(keep), Some(record), Some(&bck)) = (st.keep, st.record.clone(), st.keys.get(&1)) else {
        return Vec::new();
    };
    let Some(Ok(doc)) = with_doc(core, board, |d| d.snapshot()) else { return Vec::new() };
    let Some(snap) = seal(core, board, keep, KIND_SNAPSHOT, 1, 0, bck, doc) else { return Vec::new() };
    let mut effects = Vec::new();
    if !send_account(core, board, &mut effects) {
        return sign_in_needed(core, board, None);
    }
    let tag = new_tag(core, Tag::Put { board: board.into(), record: record.clone(), key: (1, bck) });
    run(core, board).put = Some((tag, now));
    effects.extend(send(board, &ToKeeper::Put { keep, tag, record, snapshot: Some(snap) }));
    effects
}

/// Signed `off` record had no answer (timeout, disconnect, restart): send it again.
fn resend_off(core: &mut Core, board: &str, now: u64) -> Vec<Effect> {
    let Some(st) = state(core, board) else { return Vec::new() };
    let (Some(keep), Some(record)) = (st.keep, st.turning_off.clone()) else { return Vec::new() };
    let tag = new_tag(core, Tag::Off { board: board.into() });
    run(core, board).put = Some((tag, now));
    send(board, &ToKeeper::Put { keep, tag, record, snapshot: None })
}

/// The access record changed (or the device connected): look at held records again, and on a signer device bring
/// the keep record in step with the access record (spec 6.5), with a re-seal when someone lost a right (9).
pub fn reconcile(core: &mut Core, board: &str) -> Vec<Effect> {
    let mut effects = retry_held(core, board);
    effects.extend(reconcile_inner(core, board));
    effects
}

/// Something from the transport about the keeper or a peer's keep record.
pub fn on_net(core: &mut Core, incoming: net::In) -> Outcome {
    let mut res = Outcome::default();
    match incoming {
        net::In::KeeperUp { board } if sync::valid_board_id(&board) => res.effects = keeper_up(core, &board),
        net::In::KeeperDown { board } => {
            res.accepted.extend(take_catch_up(core, &board).map(|a| Accepted { persist: true, ..a }));
            if let Some(r) = core.keep.run.get_mut(&board) {
                r.up = false;
                r.state = None;
                r.in_flight = None;
                r.comments_in_flight = None;
                r.put = None;
                r.listed_known = false;
                r.account = None;
            }
        }
        net::In::KeeperFrame { board, bytes } if sync::valid_board_id(&board) => {
            if let Ok(msg) = wire::decode::<FromKeeper>(&bytes) {
                from_keeper(core, &board, msg, &mut res);
            }
        }
        net::In::KeepRecord { board, node: _, bytes } if sync::valid_board_id(&board) => {
            if let Ok(rec) = wire::decode::<SignedKeep>(&bytes) {
                res.effects = on_record(core, &board, rec);
            }
        }
        net::In::KeptBlob { board, hash, ok, ct_hash } => kept_blob(core, &board, &hash, ok, ct_hash),
        _ => {}
    }
    res
}

// ---------- records ----------

fn keeper_addr(core: &Core) -> Option<KeeperAddr> {
    let addr = core.keep.keeper.as_deref().map(std::borrow::Cow::Borrowed)
        .or_else(|| sync::default_keeper(core).map(std::borrow::Cow::Owned))?;
    let (node, relay) = addr.split_once('@')?;
    Some(KeeperAddr { node: node_bytes(node)?, relay: relay.into() })
}

fn keeper_node(core: &Core, board: &str) -> Option<[u8; 32]> {
    trusted(core, board).map(|(h, _)| h.keeper.node).or_else(|| keeper_addr(core).map(|k| k.node))
}

fn node_entries(rec: &SignedAccess, keep: &[u8; 16], epoch: u32, bck: &[u8; 32], now: u64) -> Vec<NodeEntry> {
    let mut seen = BTreeSet::new();
    let devices = rec.body.members.iter().flat_map(|m| m.nodes.iter().map(move |n| (n, m.role, m.expires_ms)))
        .chain(rec.body.guests.iter().map(|g| (&g.node, g.role, g.expires_ms)));
    devices.filter_map(|(node, role, expires_ms)| {
        // A person whose access ran out has no place in the record any more (a re-seal follows, rule 9).
        if role != Role::Owner && expires_ms.is_some_and(|e| e <= now) { return None; }
        let key = node_bytes(node)?;
        if !seen.insert(key) { return None; }
        let (write, comment) = rights(role);
        Some(NodeEntry { key, write, comment, expires_ms: expires_ms.filter(|_| role != Role::Owner),
            wrap: keys::seal(&key, keep, epoch, bck).ok()? })
    }).collect()
}

/// Usable links: an entry of `prev` is carried over by `idHash`; a missing link is added when its secret is here.
#[allow(clippy::too_many_arguments)]
fn link_entries(core: &Core, board: &str, rec: &SignedAccess, salt: &[u8; 32], prev: Option<&Acl>, keep: &[u8; 16],
    epoch: u32, bck: &[u8; 32], now: u64) -> Vec<LinkEntry> {
    let mut list = Vec::new();
    for link in rec.body.links.iter().filter(|l| link_usable(l, now)) {
        let id_hash = link_hash(salt, link);
        // The secret here (whose hash the record signs) wins over a carried-over entry: after a password change the
        // old key must not stay.
        let local = link_secret(core, board, &link.id)
            .filter(|secret| !link.has_password || access::sha256_hex(secret) == link.secret_hash);
        let key = match (local, prev.and_then(|a| a.link_by_id_hash(&id_hash))) {
            (Some(secret), _) => keys::link_key(board, &link.id, &secret).verifying_key().to_bytes(),
            (None, Some(entry)) => entry.key,
            (None, None) => continue,
        };
        let Ok(wrap) = keys::seal(&key, keep, epoch, bck) else { continue };
        let (write, comment) = rights(link.role);
        list.push(LinkEntry { key, id_hash, write, comment, expires_ms: link.expires_ms, wrap });
    }
    list
}

fn next_record(core: &Core, prev: &Head, acl: &Acl, edit: impl FnOnce(&mut Head)) -> Result<SignedKeep> {
    let mut head = prev.clone();
    head.rev += 1;
    head.signer = me(core).context("No device key")?;
    edit(&mut head);
    record::sign_with(&head, acl, |b| device_sign(core, b))
}

fn hold(core: &mut Core, board: &str, rec: SignedKeep) {
    let st = core.keep.boards.entry(board.into()).or_default();
    if st.held.iter().any(|r| r.head == rec.head) { return; }
    st.held.push(rec);
    if st.held.len() > MAX_HELD {
        st.held.remove(0);
    }
    save(core, board);
}

fn ask_heads(core: &mut Core, board: &str, keep: [u8; 16], from_rev: u64) -> Vec<Effect> {
    if !allowed(core, board) || !core.keep.run.get(board).is_some_and(|r| r.opened) { return Vec::new(); }
    send(board, &ToKeeper::Heads { keep, from_rev })
}

/// Invariants required when establishing trust in a `keep_id` not yet trusted by a client with an access record.
fn unanchored_ok(a: &SignedAccess, head: &Head) -> bool {
    is_owner_key(a, &head.founder)
        && head.owners.iter().all(|o| is_owner_key(a, o))
        && (is_owner_key(a, &head.signer) || (!head.off && head.moved.is_none()))
}

/// The trust rules of spec 6.3 for a record from the keeper or a peer.
fn on_record(core: &mut Core, board: &str, rec: SignedKeep) -> Vec<Effect> {
    let Ok((head, acl)) = record::verify(&rec) else { return Vec::new() };
    let salt = keys::keep_salt(board);
    if head.salt != salt { return Vec::new(); }
    let known = state(core, board);
    if known.is_some_and(|s| s.keep == Some(head.keep_id) && s.record.is_some() && head.rev <= s.rev) {
        return Vec::new();
    }
    let access = access::record(core, board);
    match trusted(core, board).map(|(h, _)| h) {
        Some(cur) if cur.keep_id == head.keep_id => {
            if head.rev > cur.rev + 1 {
                hold(core, board, rec);
                return ask_heads(core, board, head.keep_id, cur.rev + 1);
            }
            if record::verify_head_next(&cur, &head).is_err() { return Vec::new(); }
            if access.as_ref().is_some_and(|a| !is_signer(a, &head.signer)) {
                hold(core, board, rec);
                return Vec::new();
            }
            trust(core, board, rec, head, acl, false)
        }
        Some(cur) => other_copy(core, board, rec, head, acl, cur, access),
        None => match access {
            Some(a) if !is_signer(&a, &head.signer) => {
                hold(core, board, rec);
                Vec::new()
            }
            Some(a) if !unanchored_ok(&a, &head) => Vec::new(),
            Some(a) if is_owner_key(&a, &head.signer) => trust(core, board, rec, head, acl, false),
            Some(_) => {
                // Manager-signed unanchored record (rev >= 2): verify the chain from owner-signed rev 1.
                hold(core, board, rec);
                ask_heads(core, board, head.keep_id, 1)
            }
            None => {
                if known.and_then(|s| s.keep) != Some(head.keep_id) { return Vec::new(); }
                if head.rev == 1 {
                    if record::verify_head_first(&head, Some(&salt)).is_err() { return Vec::new(); }
                    return trust(core, board, rec, head, acl, false);
                }
                hold(core, board, rec);
                ask_heads(core, board, head.keep_id, 1)
            }
        },
    }
}

/// Rule 3 (and chain gaps): walk the heads and trust the newest held record on the chain.
fn on_heads(core: &mut Core, board: &str, keep: [u8; 16], heads: Vec<(Vec<u8>, [u8; 64])>) -> Vec<Effect> {
    let Some(st) = state(core, board) else { return Vec::new() };
    let salt = keys::keep_salt(board);
    let anchor = st.keep;
    let access = access::record(core, board);
    let mut prev = trusted(core, board).map(|(h, _)| h).filter(|h| h.keep_id == keep);
    let anchored = prev.is_some();
    let mut chain = Vec::new();
    for (bytes, sig) in heads {
        let Ok(head) = record::verify_head(&bytes, &sig) else { break };
        if head.keep_id != keep || head.salt != salt { break; }
        match &prev {
            Some(p) if head.rev <= p.rev => continue,
            Some(p) => {
                if record::verify_head_next(p, &head).is_err() { break; }
            }
            None => {
                if anchor != Some(keep)
                    || record::verify_head_first(&head, Some(&salt)).is_err()
                    || access.as_ref().is_some_and(|a| !unanchored_ok(a, &head))
                {
                    break;
                }
            }
        }
        chain.push(bytes);
        prev = Some(head);
    }
    let best = st.held.iter().filter(|r| chain.contains(&r.head))
        .filter_map(|r| record::verify(r).ok().map(|(h, a)| (r.clone(), h, a)))
        .filter(|(_, h, _)| access.as_ref().is_none_or(|a| {
            is_signer(a, &h.signer) && (anchored || unanchored_ok(a, h))
        }))
        .max_by_key(|(_, h, _)| h.rev);
    match best {
        Some((rec, head, acl)) => trust(core, board, rec, head, acl, false),
        None => Vec::new(),
    }
}

/// Look at held records again, oldest first.
fn retry_held(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(st) = core.keep.boards.get_mut(board) else { return Vec::new() };
    let mut held = std::mem::take(&mut st.held);
    if held.is_empty() { return Vec::new(); }
    held.sort_by_key(|r| parse(r).map(|(h, _)| h.rev).unwrap_or(0));
    let mut effects = Vec::new();
    for rec in held {
        effects.extend(on_record(core, board, rec));
    }
    save(core, board);
    effects
}

/// Rule 6: a record of another keep id for the same board.
#[allow(clippy::too_many_arguments)]
fn other_copy(core: &mut Core, board: &str, rec: SignedKeep, head: Head, acl: Acl, cur: Head,
    access: Option<SignedAccess>) -> Vec<Effect> {
    // A link-only client follows `moved` of the chain it trusts instead.
    let Some(a) = access else { return Vec::new() };
    if head.off || !is_owner_key(&a, &head.signer) || !unanchored_ok(&a, &head) {
        return Vec::new();
    }
    let wins = head.keep_id < cur.keep_id || !is_owner_key(&a, &cur.founder);
    let owner = me(core).is_some_and(|m| is_owner_key(&a, &m)) && allowed(core, board);
    let mut effects = Vec::new();
    if wins {
        if owner && let Some((ch, cacl)) = trusted(core, board) {
            effects.extend(moved_off(core, board, &ch, &cacl, head.keep_id));
        }
        if core.keep.run.remove(board).is_some_and(|r| r.opened) {
            effects.push(out(net::Out::KeepClose { board: board.into() }));
        }
        effects.extend(trust(core, board, rec, head, acl, true));
    } else if owner {
        effects.extend(moved_off(core, board, &head, &acl, cur.keep_id));
    }
    effects
}

fn moved_off(core: &mut Core, board: &str, loser: &Head, acl: &Acl, winner: [u8; 16]) -> Vec<Effect> {
    let Ok(rec) = next_record(core, loser, acl, |h| {
        h.off = true;
        h.moved = Some(winner);
    }) else {
        return Vec::new();
    };
    let tag = new_tag(core, Tag::Moved);
    send(board, &ToKeeper::Put { keep: loser.keep_id, tag, record: rec, snapshot: None })
}

/// The board key for this device in a record: its node's sealed copy, or the copy of the link it holds.
fn open_key(core: &Core, board: &str, head: &Head, acl: &Acl) -> Option<[u8; 32]> {
    if let Some(me) = me(core)
        && let Some(node) = acl.node(&me)
        && let Ok(key) = keys::open_with_dh(&me, |e| core.device.dh(e), &head.keep_id, head.epoch, &node.wrap)
    {
        return Some(key);
    }
    let link = grant_key(core, board)?;
    let entry = acl.link(&link.verifying_key().to_bytes())?;
    keys::open(&link.to_bytes(), &head.keep_id, head.epoch, &entry.wrap).ok()
}

/// Trust a checked record. `adopt` starts over on another keep id (rule 6).
fn trust(core: &mut Core, board: &str, rec: SignedKeep, head: Head, acl: Acl, adopt: bool) -> Vec<Effect> {
    let mut effects = Vec::new();
    if head.off {
        forget_board(core, board);
        core.keep.run.remove(board);
        effects.extend(share(board, &rec));
        effects.push(out(net::Out::KeepClose { board: board.into() }));
        if let Some(moved) = head.moved {
            core.keep.boards.entry(board.into()).or_default().keep = Some(moved);
            save(core, board);
            effects.extend(open(core, board, Some(moved), None));
        }
        return effects;
    }
    let prev = if adopt { None } else { trusted(core, board).map(|(h, _)| h) };
    let keep_changed = state(core, board).and_then(|s| s.keep) != Some(head.keep_id);
    let key = open_key(core, board, &head, &acl);
    let st = core.keep.boards.entry(board.into()).or_default();
    if adopt {
        *st = State { keep: Some(head.keep_id), imported: st.imported, ..Default::default() };
    }
    if let Some(key) = key {
        st.keys.insert(head.epoch, key);
        if let Ok(old) = keys::prev_keys_open(&key, &head.keep_id, head.epoch, &acl.prev_keys) {
            for (i, k) in old.into_iter().enumerate() {
                st.keys.entry(i as u32 + 1).or_insert(k);
            }
        }
        let raised = prev.as_ref().is_some_and(|p| head.epoch > p.epoch);
        if !adopt && (prev.is_none() || raised)
            && let Ok(v) = keys::open_vv(&key, &head.keep_id, head.epoch, &acl.seal_vv)
        {
            // After a re-seal the keeper holds the snapshot and nothing else (spec 9, step 6).
            st.kept = if raised { v } else { merged(&st.kept, &v) };
        }
    }
    st.keep = Some(head.keep_id);
    st.record = Some(rec.clone());
    st.rev = head.rev;
    st.problem = 0;
    st.held.retain(|r| parse(r).is_some_and(|(h, _)| h.keep_id == head.keep_id && h.rev > head.rev));
    save(core, board);
    if core.keep.keeper.is_none() {
        effects.extend(set_keeper(core, Some(keeper_setting(&head.keeper))));
    }
    let epoch_changed = prev.as_ref().is_some_and(|p| p.epoch != head.epoch);
    let r = run(core, board);
    r.probe.clear();
    r.probing = false;
    if epoch_changed {
        r.listed.clear();
        r.listed_known = false;
        r.sent_blobs = None;
    }
    let reopen = std::mem::take(&mut r.need_record) || member_reopen_due(core, board);
    let r = run(core, board);
    let opened = r.opened;
    let ask_blobs = epoch_changed || (r.up && !r.listed_known);
    if state(core, board).is_some_and(|s| s.turning_off.is_some()) {
        if let Ok(off) = next_record(core, &head, &acl, |h| h.off = true) {
            if let Some(st) = core.keep.boards.get_mut(board) {
                st.turning_off = Some(off);
                save(core, board);
            }
            if allowed(core, board) {
                effects.extend(resend_off(core, board, core.device.now_ms()));
            }
        }
        return effects;
    }
    effects.extend(share(board, &rec));
    if allowed(core, board) {
        if !opened || reopen || keep_changed {
            effects.extend(open(core, board, None, None));
        } else if ask_blobs {
            effects.extend(send(board, &ToKeeper::Blobs { keep: head.keep_id }));
        }
    }
    effects.extend(retry_held(core, board));
    effects.extend(reconcile_inner(core, board));
    effects
}

/// Opened with the link proof, and the trusted record now lists this admitted device: open again without the proof.
/// The keeper judges a session by what it was opened with, and a link session ends with the link (a re-seal or a
/// revoke can drop it) while the device still has its own place in the record.
fn member_reopen_due(core: &Core, board: &str) -> bool {
    core.keep.run.get(board).is_some_and(|r| r.opened && r.proved)
        && my_role(core, board).is_some()
        && me(core).is_some_and(|me| trusted(core, board).is_some_and(|(h, acl)| !h.off && acl.node(&me).is_some()))
}

/// Spec 6.5 and section 9 on a signer device.
fn reconcile_inner(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(rec) = access::record(core, board) else { return Vec::new() };
    let Some(me) = me(core) else { return Vec::new() };
    if !is_signer(&rec, &me) { return Vec::new() };
    let Some((head, acl)) = trusted(core, board) else { return Vec::new() };
    let Some(st) = state(core, board) else { return Vec::new() };
    if head.off || st.turning_on || st.turning_off.is_some() { return Vec::new(); }
    let now = core.device.now_ms();
    let expired = acl.links.iter().any(|l| l.expires_ms.is_some_and(|e| e <= now))
        || acl.nodes.iter().any(|n| n.expires_ms.is_some_and(|e| e <= now));
    if head.access_rev >= rec.body.rev && !expired && !stale(core, board, &head, &acl) {
        if st.reseal {
            if let Some(s) = core.keep.boards.get_mut(board) { s.reseal = false; }
            save(core, board);
        }
        return Vec::new();
    }
    // Who may read and write after this step; a key that loses a right means a re-seal.
    let probe = [0u8; 32];
    let nodes = node_entries(&rec, &head.keep_id, head.epoch, &probe, now);
    let links = link_entries(core, board, &rec, &head.salt, Some(&acl), &head.keep_id, head.epoch, &probe, now);
    let lost = acl.nodes.iter().any(|n| !nodes.iter().any(|m| m.key == n.key && keeps_rights((n.write, n.comment), (m.write, m.comment))))
        || acl.links.iter().any(|n| !links.iter().any(|m| m.key == n.key && keeps_rights((n.write, n.comment), (m.write, m.comment))));
    if lost && !st.reseal {
        if let Some(s) = core.keep.boards.get_mut(board) { s.reseal = true; }
        save(core, board);
    }
    let st = state(core, board).cloned().unwrap_or_default();
    let r = core.keep.run.get(board);
    if !allowed(core, board) || !r.is_some_and(|r| r.up) || r.is_some_and(|r| r.put.is_some()) { return Vec::new(); }
    let after = effective_after(core, board, st.after);
    let caught_up = min_pending_comment_seq(core, board).is_none()
        && r.and_then(|r| r.state.as_ref()).is_some_and(|s| after >= s.head_seq);
    if lost && !caught_up { return Vec::new(); }
    let epoch = if lost { head.epoch + 1 } else { head.epoch };
    let bck = if lost { keys::random32() } else {
        match st.keys.get(&epoch) { Some(k) => *k, None => return Vec::new() }
    };
    let keep = head.keep_id;
    let (prev_keys, seal_vv, snapshot) = if lost {
        let old: Option<Vec<[u8; 32]>> = (1..=head.epoch).map(|e| st.keys.get(&e).copied()).collect();
        let Some(old) = old else { return Vec::new() };
        let Some((version, Ok(doc))) = with_doc(core, board, |d| (d.version(), d.snapshot())) else { return Vec::new() };
        let Some(snap) = seal(core, board, keep, KIND_SNAPSHOT, epoch, after, bck, doc) else { return Vec::new() };
        (keys::prev_keys_seal(&bck, &keep, epoch, &old), keys::seal_vv(&bck, &keep, epoch, &version), Some(snap))
    } else {
        (acl.prev_keys.clone(), acl.seal_vv.clone(), None)
    };
    // The comments document goes under the new epoch too (`PutV2`), so the one who lost the right cannot read it.
    let comment_snapshot = if lost && core.keep.comments_cap {
        comments_snapshot(core, board).and_then(|doc| seal(core, board, keep, KIND_COMMENT_SNAPSHOT, epoch, after, bck, doc))
    } else {
        None
    };
    let next = Acl {
        nodes: node_entries(&rec, &keep, epoch, &bck, now),
        links: link_entries(core, board, &rec, &head.salt, Some(&acl), &keep, epoch, &bck, now),
        prev_keys,
        seal_vv,
    };
    let owner = head.owners.contains(&me);
    let Ok(signed) = next_record(core, &head, &next, |h| {
        h.epoch = epoch;
        h.access_rev = h.access_rev.max(rec.body.rev);
        if owner {
            h.signers = keys_of(access::signers(&rec.body));
            h.owners = keys_of(access::owner_nodes(&rec.body));
        }
    }) else {
        return Vec::new();
    };
    let tag = new_tag(core, Tag::Put { board: board.into(), record: signed.clone(), key: (epoch, bck) });
    run(core, board).put = Some((tag, now));
    if core.keep.comments_cap {
        send(board, &ToKeeper::PutV2 { keep, tag, record: signed, snapshot, comment_snapshot })
    } else {
        send(board, &ToKeeper::Put { keep, tag, record: signed, snapshot })
    }
}

/// Snapshot of the board's comments document (the open one, or `comments.loro`), when it holds anything.
fn comments_snapshot(core: &Core, board: &str) -> Option<Vec<u8>> {
    if core.board_id.as_deref() == Some(board) {
        return core.comments.as_ref().filter(|c| !c.is_empty()).and_then(|c| c.snapshot().ok());
    }
    let bytes = core.store.read(&format!("boards/{board}/comments.loro"))?;
    let doc = crate::comments_doc::CommentsDoc::from_snapshot(&bytes, Some(board), None).ok()?;
    (!doc.is_empty()).then_some(bytes)
}

// ---------- entries ----------

/// Encrypt and sign an entry as this device (node key), or as the link it holds (first-time link guest).
#[allow(clippy::too_many_arguments)]
fn seal(core: &Core, board: &str, keep: [u8; 16], kind: u8, epoch: u32, covers: u64, key: [u8; 32], doc: Vec<u8>)
    -> Option<Entry> {
    let node = me(core)?;
    let typed = core.access.guest_name.trim();
    let name = if typed.is_empty() || crate::identity::is_self_alias(typed) {
        sync::local_peer_user(core).name
    } else {
        typed.to_owned()
    };
    let payload = Payload { node, name: name.chars().take(ref_keep::MAX_PAYLOAD_NAME_CHARS).collect(), doc };
    if my_role(core, board).is_some() {
        entry::seal_entry_with(&keep, kind, epoch, covers, node, &key, &payload, |b| device_sign(core, b)).ok()
    } else {
        entry::seal_entry(&keep, kind, epoch, covers, &key, &payload, &grant_key(core, board)?).ok()
    }
}

/// The current epoch and its key when this device may upload under the trusted record (rule 5, the gate, writer).
fn upload_key(core: &Core, board: &str) -> Option<(Head, [u8; 32])> {
    if !allowed(core, board) || !writer(core, board) { return None; }
    let st = state(core, board)?;
    let (head, acl) = trusted(core, board)?;
    if head.off || st.turning_on || st.turning_off.is_some() || stale(core, board, &head, &acl) { return None; }
    let key = *st.keys.get(&head.epoch)?;
    Some((head, key))
}

/// When [`append`] may send.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flush {
    /// The timer: wait `KEEP_FLUSH_LIVE` / `KEEP_FLUSH_SOLO` after the first unsent edit, one `Append` in flight.
    Tick,
    /// Right after an edit or an `Ack`: send now unless a live peer is confirmed or an `Append` is in flight.
    Now,
    /// Send now, also while another `Append` is in flight.
    Force,
}

fn append(core: &mut Core, board: &str, now: u64, mode: Flush) -> Vec<Effect> {
    if core.board_id.as_deref() != Some(board) || !allowed(core, board) { return Vec::new(); }
    let Some(version) = core.board.as_ref().map(|b| b.version()) else { return Vec::new() };
    let Some(st) = state(core, board) else { return Vec::new() };
    if st.problem != 0 { return Vec::new(); }
    if includes(&st.kept, &version) {
        if let Some(r) = core.keep.run.get_mut(board) { r.dirty_since = None; }
        return Vec::new();
    }
    let kept = st.kept.clone();
    let live = core.sync.sessions.get(board).is_some_and(|s| !s.peers.is_empty());
    let r = run(core, board);
    // The waits count from the edit (send-now path), not from the first tick that saw it.
    let since = *r.dirty_since.get_or_insert(now);
    let wait = if live { KEEP_FLUSH_LIVE_MS } else { KEEP_FLUSH_SOLO_MS };
    let hold = match mode {
        Flush::Force => false,
        Flush::Now => live || r.in_flight.is_some(),
        Flush::Tick => r.in_flight.is_some() || now.saturating_sub(since) < wait,
    };
    if hold { return Vec::new(); }
    let Some((head, key)) = upload_key(core, board) else { return Vec::new() };
    let Some(Ok(bytes)) = core.board.as_ref().map(|b| b.updates_since(&kept)) else { return Vec::new() };
    if bytes.len() > ref_keep::MAX_ENTRY_BYTES { return Vec::new(); }
    let Some(entry) = seal(core, board, head.keep_id, KIND_UPDATE, head.epoch, 0, key, bytes) else { return Vec::new() };
    let tag = new_tag(core, Tag::Append { board: board.into(), version });
    let r = run(core, board);
    r.in_flight = Some(tag);
    r.dirty_since = None;
    send(board, &ToKeeper::Append { keep: head.keep_id, tag, entry })
}

/// Send comment changes the keeper does not have yet (`KIND_COMMENT_UPDATE`), one `Append` in flight.
fn append_comments(core: &mut Core, board: &str) -> Vec<Effect> {
    if !core.keep.comments_cap || core.board_id.as_deref() != Some(board) || !allowed(core, board) { return Vec::new(); }
    let Some(comments) = core.comments.as_ref().filter(|c| !c.is_empty()) else { return Vec::new() };
    let version = comments.version();
    let Some(st) = state(core, board) else { return Vec::new() };
    if st.problem != 0 || includes(&st.comments_kept, &version) { return Vec::new(); }
    if core.keep.run.get(board).is_some_and(|r| r.comments_in_flight.is_some()) { return Vec::new(); }
    let Ok(bytes) = comments.updates_since(&st.comments_kept) else { return Vec::new() };
    if bytes.len() > ref_keep::MAX_ENTRY_BYTES { return Vec::new(); }
    let Some((head, key)) = comment_upload_key(core, board) else { return Vec::new() };
    let Some(entry) = seal(core, board, head.keep_id, KIND_COMMENT_UPDATE, head.epoch, 0, key, bytes) else {
        return Vec::new();
    };
    let tag = new_tag(core, Tag::AppendComments { board: board.into(), version });
    run(core, board).comments_in_flight = Some(tag);
    send(board, &ToKeeper::Append { keep: head.keep_id, tag, entry })
}

/// [`upload_key`] for comment entries: any role with the comment right (or a comment/edit link).
fn comment_upload_key(core: &Core, board: &str) -> Option<(Head, [u8; 32])> {
    let may = match my_role(core, board) {
        Some(role) => role.comments(),
        None => link_role(core, board).is_some_and(Role::comments),
    };
    if !allowed(core, board) || !may { return None; }
    let st = state(core, board)?;
    let (head, acl) = trusted(core, board)?;
    if head.off || st.turning_on || st.turning_off.is_some() || stale(core, board, &head, &acl) { return None; }
    let key = *st.keys.get(&head.epoch)?;
    Some((head, key))
}

fn compact(core: &mut Core, board: &str, now: u64) -> Vec<Effect> {
    let Some(r) = core.keep.run.get_mut(board) else { return Vec::new() };
    let Some((due, snap)) = r.compact else { return Vec::new() };
    if now < due { return Vec::new(); }
    r.compact = None;
    // Someone else compacted during the wait.
    if r.state.as_ref().is_none_or(|s| s.snap_seq != snap) { return Vec::new(); }
    if core.board_id.as_deref() != Some(board) { return Vec::new(); }
    let Some((head, key)) = upload_key(core, board) else { return Vec::new() };
    let Some(Ok(doc)) = core.board.as_ref().map(|b| b.snapshot()) else { return Vec::new() };
    if doc.len() > ref_keep::MAX_SNAPSHOT_BYTES || min_pending_comment_seq(core, board).is_some() {
        return Vec::new();
    }
    let covers = state(core, board).map_or(0, |s| effective_after(core, board, s.after));
    let Some(entry) = seal(core, board, head.keep_id, KIND_SNAPSHOT, head.epoch, covers, key, doc) else {
        return Vec::new();
    };
    let tag = new_tag(core, Tag::Compact { board: board.into() });
    send(board, &ToKeeper::Compact { keep: head.keep_id, tag, entry })
}

/// Spec 8.2: check, decrypt, hand over. The last entry of a catch-up hands over the held ones, also when it is
/// dropped itself.
fn on_entry(core: &mut Core, board: &str, keep: [u8; 16], seq: u64, entry: Entry, res: &mut Outcome) {
    let last = !core.keep.run.get(board).and_then(|r| r.state.as_ref()).is_some_and(|s| s.head_seq > seq);
    if !check_entry(core, board, keep, seq, entry, res) && last {
        res.accepted.extend(take_catch_up(core, board).map(|a| Accepted { persist: true, ..a }));
    }
}

/// Checks one entry and holds it back for import; false when it is dropped.
fn check_entry(core: &mut Core, board: &str, keep: [u8; 16], seq: u64, entry: Entry, res: &mut Outcome) -> bool {
    let Some(st) = state(core, board) else { return false };
    if st.keep != Some(keep) { return false; }
    if trusted(core, board).is_none() {
        let r = run(core, board);
        r.need_record = true;
        r.dropped += 1;
        return false;
    }
    let comments = matches!(entry.kind, KIND_COMMENT_UPDATE | KIND_COMMENT_SNAPSHOT);
    let may = if comments { may_comment(core, board, &entry.author) } else { may_write(core, board, &entry.author) };
    if entry::verify_entry(&keep, &entry).is_err() || !may {
        run(core, board).dropped += 1;
        return false;
    }
    let Some(key) = st.keys.get(&entry.epoch).copied() else {
        let r = run(core, board);
        r.dropped += 1;
        let asked = std::mem::replace(&mut r.need_record, true);
        if !asked {
            // Opening again brings the current record.
            res.effects.extend(open(core, board, None, None));
        }
        return false;
    };
    let Ok(payload) = entry::open_entry(&keep, &key, &entry) else {
        run(core, board).dropped += 1;
        return false;
    };
    let snapshot = entry.kind == KIND_SNAPSHOT;
    // More of the same catch-up follows: hold it back until its last entry (or the next tick).
    let more = run(core, board).state.as_ref().is_some_and(|s| s.head_seq > seq);
    if comments {
        // Comment entries go straight into `comments.loro` (saved at once), each checked per signed change.
        // One that builds on history not here yet is held, not dropped: `st.after` stays below it until it goes in.
        let (imported, fx) = sync::import_comments_or_hold(core, board, &hex(&entry.author), &payload.doc, Some(seq));
        res.effects.extend(fx);
        if imported == sync::Imported::Refused {
            run(core, board).dropped += 1;
        }
        let catch_up_empty = {
            let r = run(core, board);
            if let Some(s) = r.state.as_mut() { s.head_seq = s.head_seq.max(seq); }
            if r.catch_up.is_empty() {
                true
            } else {
                r.comment_after = r.comment_after.max(seq);
                false
            }
        };
        if catch_up_empty {
            advance_after(core, board, seq);
            save(core, board);
        }
        if !more {
            res.accepted.extend(take_catch_up(core, board));
        }
        if state(core, board).is_some_and(|s| s.reseal) {
            res.effects.extend(reconcile_inner(core, board));
        }
        return true;
    }
    let end = doc::end_version(&payload.doc).ok();
    let r = run(core, board);
    if let Some(s) = r.state.as_mut() {
        s.head_seq = s.head_seq.max(seq);
        if snapshot {
            s.snap_seq = s.snap_seq.max(seq);
        }
    }
    r.catch_up_bytes += payload.doc.len();
    let entry = Accepted {
        board: board.into(),
        author: hex(&entry.author),
        name: payload.name,
        doc: payload.doc,
        earlier: Vec::new(),
        persist: !more,
    };
    r.catch_up.push(Held { seq, end, snapshot, entry });
    if !more || r.catch_up_bytes >= catch_up_cap() {
        res.accepted.extend(take_catch_up(core, board));
    }
    if state(core, board).is_some_and(|s| s.reseal) {
        res.effects.extend(reconcile_inner(core, board));
    }
    true
}

/// The held catch-up entries of `board` as one entry: the newest, with the others in `earlier`.
fn take_catch_up(core: &mut Core, board: &str) -> Option<Accepted> {
    let r = core.keep.run.get_mut(board)?;
    r.catch_up_bytes = 0;
    let held = std::mem::take(&mut r.catch_up);
    let comment_after = std::mem::take(&mut r.comment_after);
    if held.is_empty() { return None; }
    if comment_after > 0 {
        advance_after(core, board, comment_after);
    }
    let mut max_seq = 0u64;
    let mut docs = Vec::with_capacity(held.len());
    let mut last = None;
    {
        let st = core.keep.boards.get_mut(board)?;
        // The cursor moves in memory now; on disk only once the board file holds these entries (`doc_saved`).
        core.keep.durable.get_mut().entry(board.to_owned())
            .or_insert_with(|| Cursor { after: st.after, kept: st.kept.clone(), imported: st.imported });
        for h in held {
            max_seq = max_seq.max(h.seq);
            if let Some(end) = &h.end {
                st.kept = merged(&st.kept, end);
            }
            st.imported |= h.snapshot;
            if let Some(prev) = last.replace(h.entry) {
                docs.push(prev.doc);
            }
        }
    }
    if max_seq > 0 {
        advance_after(core, board, max_seq);
    }
    let mut last: Accepted = last?;
    last.earlier = docs;
    Some(last)
}

/// The comments-document version the keeper acknowledged for `board` (empty when none).
pub(crate) fn comments_kept(core: &Core, board: &str) -> Vec<u8> {
    state(core, board).map(|s| s.comments_kept.clone()).unwrap_or_default()
}

/// Held comment entries of `board` went in: advance `st.after` past them, save, and resume any waiting re-seal.
pub(crate) fn held_comments_released(core: &mut Core, board: &str) -> Vec<Effect> {
    let deferred = core.keep.run.get(board).map_or(0, |r| r.deferred_after);
    if deferred > 0 {
        advance_after(core, board, deferred);
    }
    save(core, board);
    if state(core, board).is_some_and(|s| s.reseal) {
        reconcile_inner(core, board)
    } else {
        Vec::new()
    }
}

/// Catch-up entries still held back (the last one did not come: disconnect, or a slow catch-up): import them now.
pub(crate) fn take_held(core: &mut Core) -> Vec<Accepted> {
    let boards: Vec<String> =
        core.keep.run.iter().filter(|(_, r)| !r.catch_up.is_empty()).map(|(b, _)| b.clone()).collect();
    boards.iter().filter_map(|b| take_catch_up(core, b)).map(|a| Accepted { persist: true, ..a }).collect()
}

// ---------- accounts (spec 14.4) ----------

/// Whether this device is an owner device of the board (only those ever send a token to the keeper).
fn owner_device(core: &Core, board: &str) -> bool {
    match (access::record(core, board), me(core)) {
        (Some(rec), Some(me)) => is_owner_key(&rec, &me),
        _ => false,
    }
}

/// The ID token the access code holds, unless the keeper refused it.
fn usable_token(core: &Core) -> Option<String> {
    core.access.token.clone().filter(|t| core.keep.rejected.as_ref() != Some(t))
}

/// Ask the sign-in flow for a fresh token bound to this device, once until the keeper accepts one.
/// Signed out: the Share dialog's sign-in button does it.
fn ask_token(core: &mut Core) -> Vec<Effect> {
    let node = core.device.node_id();
    if core.keep.token_asked || core.auth.busy || core.auth.user.is_none() || node.is_empty() { return Vec::new(); }
    core.keep.token_asked = true;
    vec![Effect::Auth(crate::auth::Out::Token { nonce: access::identity_nonce(&node) })]
}

/// Before a `Put` of record 1: send `Account` when the keeper counts per account and this connection has none yet.
/// False when there is no token to send.
fn send_account(core: &mut Core, board: &str, effects: &mut Vec<Effect>) -> bool {
    if core.keep.level == wire::ACCOUNT_OFF || !owner_device(core, board) { return true; }
    if run(core, board).account.is_some() { return true; }
    let Some(token) = usable_token(core) else { return false };
    effects.extend(send(board, &ToKeeper::Account { token: token.clone() }));
    run(core, board).account = Some(token);
    true
}

/// Record 1 cannot go without a sign-in: no record, status "sign-in needed", and keeping starts again once a
/// token other than `tried` is here.
fn sign_in_needed(core: &mut Core, board: &str, tried: Option<String>) -> Vec<Effect> {
    let st = core.keep.boards.entry(board.into()).or_default();
    st.turning_on = false;
    st.record = None;
    st.keys.clear();
    st.problem = wire::REASON_SIGN_IN_NEEDED;
    save(core, board);
    run(core, board).put = None;
    core.keep.sign_in_wait.insert(board.into(), tried);
    let mut effects = ask_token(core);
    effects.push(Effect::View);
    effects
}

/// A kept board on an owner device: tell the keeper the account after each (re)connect, so it can count and bind
/// the board. Without a token, ask for one quietly; the board stays kept.
fn account_kept(core: &mut Core, board: &str) -> Vec<Effect> {
    if core.keep.level == wire::ACCOUNT_OFF || !is_kept(core, board) || !owner_device(core, board) { return Vec::new(); }
    if state(core, board).is_some_and(|s| s.turning_on) { return Vec::new(); }
    if !core.keep.run.get(board).is_some_and(|r| r.up && r.account.is_none()) { return Vec::new(); }
    let mut effects = Vec::new();
    if !send_account(core, board, &mut effects) {
        return ask_token(core);
    }
    effects
}

/// A token came after "sign-in needed": turn keeping on again for the boards that wait (one try per token).
fn resume_after_sign_in(core: &mut Core) -> Vec<Effect> {
    let Some(token) = usable_token(core) else { return Vec::new() };
    let boards: Vec<String> = core.keep.sign_in_wait.iter()
        .filter(|(b, tried)| tried.as_deref() != Some(token.as_str()) && allowed(core, b))
        .map(|(b, _)| b.clone()).collect();
    let mut effects = Vec::new();
    for board in boards {
        core.keep.sign_in_wait.remove(&board);
        if !is_kept(core, &board) && let Ok(fx) = turn_on(core, &board) {
            effects.extend(fx);
        }
    }
    effects
}

// ---------- keeper frames ----------

fn keeper_up(core: &mut Core, board: &str) -> Vec<Effect> {
    let r = run(core, board);
    let was_up = std::mem::replace(&mut r.up, true);
    // The transport does not queue while disconnected: frames sent before this were lost, send them again.
    let lost: Vec<u32> = if was_up { Vec::new() } else {
        r.listed_known = false;
        r.account = None;
        r.in_flight.take().into_iter().chain(r.put.take().map(|(tag, _)| tag)).collect()
    };
    for tag in lost {
        core.keep.tags.remove(&tag);
    }
    let mut effects = Vec::new();
    if let Some(st) = core.keep.boards.get_mut(board) {
        if matches!(st.problem, wire::REASON_BUSY | wire::REASON_RATE_LIMITED) {
            st.problem = 0;
        }
    }
    if !was_up && allowed(core, board) {
        let now = core.device.now_ms();
        if state(core, board).is_some_and(|s| s.turning_on) {
            effects.extend(resend_first(core, board, now));
        } else if state(core, board).is_some_and(|s| s.turning_off.is_some()) {
            effects.extend(resend_off(core, board, now));
        } else {
            effects.extend(append(core, board, now, Flush::Force));
            effects.extend(append_comments(core, board));
        }
    }
    effects.extend(reconcile_inner(core, board));
    effects
}

/// The transport started again (new relay or endpoint): every open board must be opened at the keeper again.
pub(crate) fn restarted(core: &mut Core) -> Vec<Effect> {
    let boards: Vec<String> = core.keep.run.iter().filter(|(_, r)| r.opened).map(|(b, _)| b.clone()).collect();
    let mut effects = Vec::new();
    for board in boards {
        let r = run(core, &board);
        r.up = false;
        r.state = None;
        let lost: Vec<u32> = r.in_flight.take().into_iter().chain(r.put.take().map(|(tag, _)| tag)).collect();
        r.listed_known = false;
        r.account = None;
        let probing = r.probing;
        for tag in lost {
            core.keep.tags.remove(&tag);
        }
        // A board that left the gate is closed by `gate_changed`.
        if !allowed(core, &board) { continue; }
        if let Some(keep) = state(core, &board).and_then(|s| s.keep) {
            effects.extend(open_keep(core, &board, keep, probing));
        }
    }
    effects
}

fn set_problem(core: &mut Core, board: &str, why: u8) {
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.problem = why;
        save(core, board);
    }
}

fn clear_probe(core: &mut Core, board: &str, res: &mut Outcome) {
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.keep = None;
        if st.record.is_none() && st.held.is_empty() && st.keys.is_empty() && st.after == 0 && st.problem == 0 {
            forget_board(core, board);
        }
    }
    if core.keep.run.remove(board).is_some_and(|r| r.opened) {
        res.effects.push(out(net::Out::KeepClose { board: board.into() }));
    }
}

fn from_keeper(core: &mut Core, board: &str, msg: FromKeeper, res: &mut Outcome) {
    let current = state(core, board).and_then(|s| s.keep);
    match msg {
        FromKeeper::Opened { keep, record, state } => {
            if current != Some(keep) { return; }
            let r = run(core, board);
            r.state = Some(state);
            r.up = true;
            r.probe.clear();
            r.probing = false;
            res.effects.extend(on_record(core, board, record));
            res.effects.extend(reconcile_inner(core, board));
            // The keeper answers `Blobs` only once it has opened the board for us (not while turning on): ask now.
            if allowed(core, board)
                && trusted(core, board).is_some_and(|(h, _)| h.keep_id == keep)
                && !core.keep.run.get(board).is_some_and(|r| r.listed_known)
            {
                res.effects.extend(send(board, &ToKeeper::Blobs { keep }));
            }
        }
        FromKeeper::Refused { keep, why } => {
            if current != Some(keep) { return; }
            if matches!(why, wire::REASON_TURNED_OFF | wire::REASON_NOT_KEPT)
                && self::state(core, board).is_some_and(|s| s.turning_off.is_some())
            {
                forget_board(core, board);
                if core.keep.run.remove(board).is_some_and(|r| r.opened) {
                    res.effects.push(out(net::Out::KeepClose { board: board.into() }));
                }
                return;
            }
            if why == wire::REASON_TURNED_OFF
                && self::state(core, board).is_some_and(|s| {
                    s.held.iter().any(|r| parse(r).is_some_and(|(h, _)| h.keep_id == keep && h.off))
                })
            {
                // Waiting for `Heads` to verify the held `off` record (and follow `moved`).
                return;
            }
            let turning_on = self::state(core, board).is_some_and(|s| s.turning_on);
            if why == wire::REASON_NOT_KEPT && turning_on { return; }
            if why == wire::REASON_NOT_KEPT && trusted(core, board).is_none() {
                if allowed(core, board)
                    && let Some(next) = core.keep.run.get_mut(board).and_then(|r| r.probe.pop_front())
                {
                    res.effects.extend(open_keep(core, board, next, true));
                } else {
                    clear_probe(core, board, res);
                }
                return;
            }
            set_problem(core, board, why);
            if why == wire::REASON_TURNED_OFF && core.keep.run.remove(board).is_some_and(|r| r.opened) {
                res.effects.push(out(net::Out::KeepClose { board: board.into() }));
            }
        }
        FromKeeper::Record { record, .. } => res.effects.extend(on_record(core, board, record)),
        FromKeeper::Entry { keep, seq, entry } => on_entry(core, board, keep, seq, entry, res),
        FromKeeper::Ack { tag, seq, state } => res.effects.extend(on_ack(core, tag, seq, state)),
        FromKeeper::Nack { tag, why } => res.effects.extend(on_nack(core, tag, why)),
        FromKeeper::Heads { keep, heads } => res.effects.extend(on_heads(core, board, keep, heads)),
        FromKeeper::Blobs { keep, ids, more } => {
            if current != Some(keep) { return; }
            let r = run(core, board);
            r.listed.extend(ids);
            if !more {
                r.listed_known = true;
                res.effects.extend(blob_list(core, board, core.device.now_ms()));
            }
        }
        FromKeeper::Hello { limits, caps, .. } => {
            core.keep.level = limits.account;
            core.keep.comments_cap = caps.contains(&ref_keep::cap_keep_comments());
            core.keep.hello_seen = true;
            // Record 1 that waited for the first Hello goes now.
            let put_waits = core.keep.run.get(board).is_some_and(|r| r.up && r.put.is_none());
            if put_waits && state(core, board).is_some_and(|s| s.turning_on) && allowed(core, board) {
                let now = core.device.now_ms();
                res.effects.extend(resend_first(core, board, now));
            }
            res.effects.extend(account_kept(core, board));
        }
        FromKeeper::Account { ok, .. } => {
            if ok {
                core.keep.token_asked = false;
                core.keep.reasked = false;
            } else if let Some(token) = core.keep.run.get_mut(board).and_then(|r| r.account.take()) {
                // The connection has no account now; this token is not sent again. One fresh token is
                // asked for per run of refusals, so a keeper that refuses every token is not asked in a loop.
                core.keep.rejected = Some(token);
                if !std::mem::replace(&mut core.keep.reasked, true) {
                    core.keep.token_asked = false;
                }
                res.effects.extend(ask_token(core));
            }
        }
    }
}

fn on_ack(core: &mut Core, tag: u32, seq: u64, state: wire::State) -> Vec<Effect> {
    let raw = tag;
    let Some(tag) = core.keep.tags.remove(&tag) else { return Vec::new() };
    let now = core.device.now_ms();
    match tag {
        Tag::AppendComments { board, version } => {
            let contiguous = {
                let Some(st) = core.keep.boards.get_mut(&board) else { return Vec::new() };
                st.comments_kept = merged(&st.comments_kept, &version);
                // Only the cursor of an unbroken run moves: an entry of someone else between them is fetched on open.
                st.after + 1 >= seq
            };
            if contiguous {
                advance_after(core, &board, seq);
            }
            save(core, &board);
            let r = run(core, &board);
            r.up = true;
            if r.comments_in_flight == Some(raw) { r.comments_in_flight = None; }
            append_comments(core, &board)
        }
        Tag::Append { board, version } => {
            {
                let Some(st) = core.keep.boards.get_mut(&board) else { return Vec::new() };
                st.kept = merged(&st.kept, &version);
            }
            advance_after(core, &board, seq);
            let after = self::state(core, &board).map_or(0, |s| s.after);
            let pending_comments = min_pending_comment_seq(core, &board).is_some();
            save(core, &board);
            let r = run(core, &board);
            r.up = true;
            // An older `Append` answered while a forced one is still out: that one stays in flight.
            if r.in_flight == Some(raw) {
                r.in_flight = None;
            }
            let over = state.log_bytes > KEEP_COMPACT_BYTES
                || state.head_seq.saturating_sub(state.snap_seq) > KEEP_COMPACT_ENTRIES;
            if over && after >= state.head_seq && r.compact.is_none() && !pending_comments {
                r.compact = Some((now + jitter(), state.snap_seq));
            }
            r.state = Some(state);
            // Edits made while this one was in flight follow at once when no live peer has them.
            append(core, &board, now, Flush::Now)
        }
        Tag::Compact { board } => {
            let r = run(core, &board);
            r.up = true;
            r.state = Some(state);
            Vec::new()
        }
        Tag::Put { board, record, key } => {
            let snap_seq = state.snap_seq;
            let r = run(core, &board);
            r.up = true;
            r.put = None;
            r.state = Some(state);
            let first = {
                let Some(st) = core.keep.boards.get_mut(&board) else { return Vec::new() };
                let first = std::mem::take(&mut st.turning_on);
                st.keys.insert(key.0, key.1);
                st.reseal = false;
                first
            };
            advance_after(core, &board, snap_seq);
            save(core, &board);
            if first {
                core.keep.sign_in_wait.remove(&board);
                // The founder uploads the board's images at once; the status stays "Saving online" until they are up.
                let left = images(core, &board).left > 0;
                run(core, &board).first_upload = left;
                // The board exists at the keeper now: share record 1, subscribe, and reconcile any changes made while turning on.
                let mut effects = share(&board, &record);
                effects.extend(open(core, &board, None, None));
                effects.extend(reconcile_inner(core, &board));
                return effects;
            }
            let Ok((head, acl)) = record::verify(&record) else { return Vec::new() };
            trust(core, &board, record, head, acl, false)
        }
        Tag::Off { board } => {
            let rec = self::state(core, &board).and_then(|s| s.turning_off.clone());
            forget_board(core, &board);
            core.keep.run.remove(&board);
            let mut effects = rec.map(|r| share(&board, &r)).unwrap_or_default();
            effects.push(out(net::Out::KeepClose { board }));
            effects
        }
        Tag::Moved => Vec::new(),
    }
}

fn on_nack(core: &mut Core, tag: u32, why: u8) -> Vec<Effect> {
    let Some(tag) = core.keep.tags.remove(&tag) else { return Vec::new() };
    match tag {
        Tag::AppendComments { board, .. } => {
            run(core, &board).comments_in_flight = None;
            if !matches!(why, wire::REASON_STALE_EPOCH | wire::REASON_BUSY | wire::REASON_RATE_LIMITED) {
                set_problem(core, &board, why);
            }
            Vec::new()
        }
        Tag::Append { board, .. } => {
            run(core, &board).in_flight = None;
            // A stale epoch is answered by the new record: the next Append goes out under it.
            if !matches!(why, wire::REASON_STALE_EPOCH | wire::REASON_BUSY | wire::REASON_RATE_LIMITED) {
                set_problem(core, &board, why);
            }
            Vec::new()
        }
        Tag::Compact { board } => {
            run(core, &board).compact = None;
            Vec::new()
        }
        Tag::Put { board, .. } => {
            run(core, &board).put = None;
            let first = core.keep.boards.get_mut(&board).is_some_and(|st| {
                let first = std::mem::take(&mut st.turning_on);
                if first {
                    st.record = None;
                    st.keys.clear();
                }
                first
            });
            save(core, &board);
            if first && why == wire::REASON_SIGN_IN_NEEDED {
                let tried = core.keep.run.get(&board).and_then(|r| r.account.clone());
                return sign_in_needed(core, &board, tried);
            }
            if why != wire::REASON_STALE_REV {
                set_problem(core, &board, why);
                return Vec::new();
            }
            // A stale rev: the keeper has a newer record (say its ack was lost when the app quit, or another
            // signer's). Opening again brings it; trusting it reconciles on top of it.
            if first { return Vec::new(); }
            open(core, &board, None, None)
        }
        Tag::Off { board } => {
            run(core, &board).put = None;
            if why == wire::REASON_STALE_REV {
                return open(core, &board, None, None);
            }
            if matches!(why, wire::REASON_NOT_KEPT | wire::REASON_TURNED_OFF) {
                forget_board(core, &board);
                core.keep.run.remove(&board);
                return vec![out(net::Out::KeepClose { board })];
            }
            set_problem(core, &board, why);
            Vec::new()
        }
        Tag::Moved => Vec::new(),
    }
}

// ---------- images ----------

/// Emit `KeepBlobs` for `board` when its keeper image list changed (called by `sync::blobs`).
pub(crate) fn blobs(core: &mut Core, board: &str) -> Vec<Effect> {
    let now = core.device.now_ms();
    blob_list(core, board, now)
}

fn blob_list(core: &mut Core, board: &str, now: u64) -> Vec<Effect> {
    if core.board_id.as_deref() != Some(board) || !allowed(core, board) { return Vec::new(); }
    let Some((head, _)) = trusted(core, board) else { return Vec::new() };
    let Some(st) = state(core, board).cloned() else { return Vec::new() };
    let Some(&key) = st.keys.get(&head.epoch) else { return Vec::new() };
    if !core.keep.run.get(board).is_some_and(|r| r.listed_known) { return Vec::new(); }
    let Some(doc) = core.board.as_ref() else { return Vec::new() };
    let hashes: BTreeSet<String> = doc.items().iter().filter_map(|i| i.asset.clone())
        .filter(|h| crate::library::valid_blob_hash(h)).collect();
    let files: Vec<(String, [u8; 32], bool)> = hashes.into_iter().filter_map(|h| {
        let file = ref_keep::decode_hex_exact::<32>(&h.to_ascii_lowercase()).ok()?;
        let have = crate::library::has_blob(core, Some(board), &h);
        Some((h, file, have))
    }).collect();
    let uploader = upload_key(core, board).is_some();
    let member = access::is_member(core, board, &core.device.node_id());
    let added: BTreeSet<String> = sync::pending_uploads_for(core, board).into_iter().collect();
    let r = run(core, board);
    let first = r.first_upload;
    let mut list = Vec::new();
    for (hash, file, have) in files {
        let listed = st.keys.values().rev().find_map(|k| {
            let id = blob::blob_id(k, &file);
            r.listed.get(&id).map(|prefix| (id, *k, *prefix))
        });
        let failed = r.failed.contains(&hash);
        match listed {
            Some((id, k, prefix)) => {
                r.missing_since.remove(&hash);
                // A copy at the keeper that differs from the one this device uploaded is replaced (spec 11).
                let again = uploader && have && !failed && st.uploaded.get(&hash).is_some_and(|ct| ct[..8] != prefix);
                if again || !have {
                    list.push(net::KeptBlob { hash, id, key: blob::blob_key(&k, &file), upload: again });
                }
            }
            None => {
                if !uploader || !have || failed { continue; }
                let since = *r.missing_since.entry(hash.clone()).or_insert(now);
                let due = added.contains(&hash) || first || (member && now.saturating_sub(since) >= KEEP_BLOB_GRACE_MS);
                if due {
                    list.push(net::KeptBlob {
                        id: blob::blob_id(&key, &file), key: blob::blob_key(&key, &file), hash, upload: true,
                    });
                }
            }
        }
    }
    if r.sent_blobs.as_ref() == Some(&list) { return Vec::new(); }
    r.sent_blobs = Some(list.clone());
    vec![out(net::Out::KeepBlobs { board: board.into(), blobs: list })]
}

fn kept_blob(core: &mut Core, board: &str, hash: &str, ok: bool, ct_hash: [u8; 32]) {
    if !ok {
        if let Some(r) = core.keep.run.get_mut(board) {
            r.failed.insert(hash.to_owned());
        }
        return;
    }
    if let Some(r) = core.keep.run.get_mut(board) {
        r.failed.remove(hash);
    }
    let Some(st) = core.keep.boards.get_mut(board) else { return };
    st.uploaded.insert(hash.to_owned(), ct_hash);
    let id = trusted(core, board).and_then(|(h, _)| {
        let key = state(core, board)?.keys.get(&h.epoch).copied()?;
        let file = ref_keep::decode_hex_exact::<32>(hash).ok()?;
        Some(blob::blob_id(&key, &file))
    });
    save(core, board);
    if let Some(id) = id {
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&ct_hash[..8]);
        run(core, board).listed.insert(id, prefix);
    }
    if images(core, board).left == 0 {
        run(core, board).first_upload = false;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::access::{tests::shared, Pending};
    use crate::{settings::Value, Device};
    use ed25519_dalek::Signer;
    use ref_editor::{Command, Kind};
    use std::{cell::{Cell, RefCell}, rc::Rc};

    #[test]
    fn the_default_keeper_is_only_present_for_a_build_override() {
        assert_eq!(sync::DEFAULT_KEEPER, option_env!("MIREF_DEFAULT_KEEPER")
            .map(str::trim_ascii).filter(|value| !value.is_empty()));
    }

    const B: &str = "board-1";

    #[derive(Clone, Default)]
    pub(crate) struct Memory(pub(crate) Rc<RefCell<BTreeMap<String, Vec<u8>>>>, Rc<Cell<usize>>);
    impl Store for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            if name.ends_with("/doc.loro") { self.1.set(self.1.get() + 1); }
            self.0.borrow().get(name).cloned()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
        fn list(&self, dir: &str) -> Vec<String> {
            let prefix = format!("{dir}/");
            let names: BTreeSet<_> = self.0.borrow().keys()
                .filter_map(|n| Some(n.strip_prefix(&prefix)?.split('/').next()?.to_owned())).collect();
            names.into_iter().collect()
        }
        fn remove(&self, name: &str) -> std::io::Result<()> {
            self.0.borrow_mut().retain(|n, _| n != name && !n.starts_with(&format!("{name}/")));
            Ok(())
        }
    }

    pub(crate) struct Dev { pub(crate) key: SigningKey, pub(crate) clock: Rc<Cell<u64>> }
    impl Device for Dev {
        fn now_ms(&self) -> u64 { self.clock.get() }
        fn node_id(&self) -> String { hex(self.key.verifying_key().as_bytes()) }
        fn sign(&self, bytes: &[u8]) -> String { hex(&self.key.sign(bytes).to_bytes()) }
        fn dh(&self, their: &[u8; 32]) -> Option<[u8; 32]> { keys::node_dh(&self.key.to_bytes(), their) }
    }

    fn sk(seed: u8) -> SigningKey { SigningKey::from_bytes(&[seed; 32]) }
    fn pk(seed: u8) -> [u8; 32] { sk(seed).verifying_key().to_bytes() }
    pub(crate) fn id(seed: u8) -> String { hex(&pk(seed)) }
    pub(crate) const KEEPER: u8 = 99;

    struct Node { core: Core, clock: Rc<Cell<u64>>, store: Memory, seed: u8 }
    impl Node {
        fn new(seed: u8) -> Self { Self::with_store(seed, Memory::default()) }
        fn with_store(seed: u8, store: Memory) -> Self {
            let clock = Rc::new(Cell::new(1_000_100_000));
            let mut core = Core::new(Box::new(store.clone()), seed as u64);
            core.set_device(Box::new(Dev { key: sk(seed), clock: clock.clone() }));
            core.access.client_id = "app".into();
            core.settings.set("syncConnection", Value::Text("internet".into())).unwrap();
            core.keep.keeper = Some(format!("{}@https://relay.test", id(KEEPER)));
            // The keeper's Hello (accounts off) came already; `a_cold_turn_on_waits_for_the_keepers_hello` starts without.
            core.keep.hello_seen = true;
            Node { core, clock, store, seed }
        }
        fn id(&self) -> String { id(self.seed) }
        fn wait(&self, ms: u64) { self.clock.set(self.clock.get() + ms) }
        fn lan_only(&mut self) { self.core.settings.set("syncConnection", Value::Text("lan".into())).unwrap(); }
        fn open_board(&mut self, board: Board) {
            self.core.board_id = Some(B.into());
            self.core.board = Some(board);
        }
        fn copy_of(&mut self, other: &Node) {
            let bytes = other.core.board.as_ref().unwrap().snapshot().unwrap();
            self.open_board(Board::from_snapshot(&bytes, self.seed as u64).unwrap());
        }
        fn edit(&mut self, title: &str) {
            self.core.board.as_mut().unwrap().commit(Command::Rename { title: title.into() }).unwrap();
        }
        fn frame(&mut self, msg: FromKeeper) -> Outcome {
            on_net(&mut self.core, net::In::KeeperFrame { board: B.into(), bytes: wire::encode(&msg).unwrap() })
        }
        fn peer(&mut self, rec: &SignedKeep) -> Outcome {
            on_net(&mut self.core, net::In::KeepRecord { board: B.into(), node: "peer".into(), bytes: wire::encode(rec).unwrap() })
        }
        /// Ticks every 100 ms for `ms`; every effect.
        fn ticks(&mut self, ms: u64) -> Vec<Effect> {
            let mut fx = Vec::new();
            for _ in 0..ms / 100 {
                self.wait(100);
                fx.extend(tick(&mut self.core));
            }
            fx
        }
        fn st(&self) -> &State { state(&self.core, B).unwrap() }
        fn key(&self, epoch: u32) -> [u8; 32] { self.st().keys[&epoch] }
        fn access(&self) -> SignedAccess { access::record(&self.core, B).unwrap() }
        /// Hand this device an access record from `owner` (the first one as to a device waiting to be admitted).
        fn give(&mut self, owner: &str, rec: &SignedAccess) {
            if access::record(&self.core, B).is_none() {
                self.core.access.pending.insert(B.into(), Pending { owner: owner.into(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None });
            }
            let msg = serde_json::to_vec(&serde_json::json!({ "record": rec })).unwrap();
            access::on_message(&mut self.core, B, owner, &msg).unwrap();
            assert_eq!(self.access().body.rev, rec.body.rev);
        }
        fn grant(&mut self, owner: &str, link: &(String, String)) {
            self.core.access.pending.insert(B.into(), Pending {
                owner: owner.into(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: Some(link.clone()),
            });
        }
    }

    fn shared_board() -> Board { Board::from_items("Shared", vec![], 1).unwrap() }

    /// Owner device (seed 7) with the board open.
    fn owner() -> Node {
        let mut o = Node::new(7);
        o.open_board(shared_board());
        o
    }

    /// Owner with editors / viewers: `(name, seed, role)`; names from `access::fixture_owner`.
    fn owner_with(people: &[(&str, u8, Role)]) -> Node {
        let mut o = owner();
        let editors: Vec<(&str, String)> = people.iter().map(|(n, s, _)| (*n, id(*s))).collect();
        access::fixture_owner(&mut o.core, B, &editors).unwrap();
        for (name, _, role) in people {
            if *role != Role::Editor {
                let email = format!("{}@example.com", name.split_whitespace().next().unwrap().to_lowercase());
                access::set_role(&mut o.core, B, &email, *role).unwrap();
            }
        }
        o
    }

    pub(crate) fn sent(fx: &[Effect]) -> Vec<ToKeeper> {
        fx.iter().filter_map(|e| match e {
            Effect::Net(net::Out::KeepSend { frame, .. }) => wire::decode(frame).ok(),
            _ => None,
        }).collect()
    }
    pub(crate) fn puts(fx: &[Effect]) -> Vec<(u32, [u8; 16], SignedKeep, Option<Entry>)> {
        sent(fx).into_iter().filter_map(|m| match m {
            ToKeeper::Put { keep, tag, record, snapshot } => Some((tag, keep, record, snapshot)),
            _ => None,
        }).collect()
    }
    pub(crate) fn appends(fx: &[Effect]) -> Vec<(u32, Entry)> {
        sent(fx).into_iter().filter_map(|m| match m { ToKeeper::Append { tag, entry, .. } => Some((tag, entry)), _ => None }).collect()
    }
    fn compacts(fx: &[Effect]) -> usize {
        sent(fx).iter().filter(|m| matches!(m, ToKeeper::Compact { .. })).count()
    }
    pub(crate) fn opens(fx: &[Effect]) -> Vec<([u8; 16], Option<Vec<u8>>, u64)> {
        fx.iter().filter_map(|e| match e {
            Effect::Net(net::Out::KeepOpen { keep, proof, after, .. }) => Some((*keep, proof.clone(), *after)),
            _ => None,
        }).collect()
    }
    fn uploads(fx: &[Effect]) -> Vec<String> {
        fx.iter().flat_map(|e| match e {
            Effect::Net(net::Out::KeepBlobs { blobs, .. }) => blobs.iter().filter(|b| b.upload).map(|b| b.hash.clone()).collect(),
            _ => Vec::new(),
        }).collect()
    }
    pub(crate) fn keeper_bound(fx: &[Effect]) -> bool {
        fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { .. } | net::Out::KeepSend { .. } | net::Out::KeepBlobs { .. })))
    }
    fn closes(fx: &[Effect]) -> bool { fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { .. }))) }
    fn kstate(head: u64, snap: u64) -> wire::State {
        wire::State { rev: 1, epoch: 1, snap_seq: snap, head_seq: head, log_bytes: 0, blob_bytes: 0 }
    }
    pub(crate) fn head(rec: &SignedKeep) -> Head { record::verify(rec).unwrap().0 }
    fn acl(rec: &SignedKeep) -> Acl { record::verify(rec).unwrap().1 }

    /// Turn keeping on and let the keeper accept it: record 1 and its snapshot entry.
    fn keep_on(o: &mut Node) -> (SignedKeep, Entry) {
        let fx = turn_on(&mut o.core, B).unwrap();
        let (tag, _, rec, snap) = puts(&fx).remove(0);
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        assert!(!o.st().turning_on);
        (rec, snap.unwrap())
    }

    fn signed_next(prev: &SignedKeep, signer: &SigningKey, edit: impl FnOnce(&mut Head, &mut Acl)) -> SignedKeep {
        let (mut h, mut a) = record::verify(prev).unwrap();
        h.rev += 1;
        h.signer = signer.verifying_key().to_bytes();
        edit(&mut h, &mut a);
        record::sign(&h, &a, signer).unwrap()
    }

    /// The next record with a new board key for the same keys (what a re-seal looks like to a reader).
    fn next_epoch(prev: &SignedKeep, signer: &SigningKey, old: [u8; 32], vv: &[u8]) -> (SignedKeep, [u8; 32]) {
        let bck = keys::random32();
        let rec = signed_next(prev, signer, |h, a| {
            h.epoch += 1;
            for n in &mut a.nodes { n.wrap = keys::seal(&n.key, &h.keep_id, h.epoch, &bck).unwrap(); }
            for l in &mut a.links { l.wrap = keys::seal(&l.key, &h.keep_id, h.epoch, &bck).unwrap(); }
            a.prev_keys = keys::prev_keys_seal(&bck, &h.keep_id, h.epoch, &[old]);
            a.seal_vv = keys::seal_vv(&bck, &h.keep_id, h.epoch, vv);
        });
        (rec, bck)
    }

    fn first_record(founder: &SigningKey, board: &str, owners: Vec<[u8; 32]>, nodes: &[[u8; 32]]) -> SignedKeep {
        let f = founder.verifying_key().to_bytes();
        let (salt, bck) = (keys::keep_salt(board), keys::random32());
        let keep = keys::keep_id(&salt, &f);
        let acl = Acl {
            nodes: nodes.iter().map(|k| NodeEntry { key: *k, write: true, comment: false, expires_ms: None, wrap: keys::seal(k, &keep, 1, &bck).unwrap() }).collect(),
            links: vec![], prev_keys: keys::prev_keys_seal(&bck, &keep, 1, &[]), seal_vv: keys::seal_vv(&bck, &keep, 1, &[]),
        };
        let head = Head {
            v: 1, keep_id: keep, salt, founder: f, rev: 1, access_rev: 1, epoch: 1, signer: f, signers: owners.clone(), owners,
            keeper: KeeperAddr { node: pk(KEEPER), relay: "https://relay.test".into() }, acl_hash: [0; 32], off: false, moved: None,
        };
        record::sign(&head, &acl, founder).unwrap()
    }

    fn entry_by(signer: &SigningKey, rec: &SignedKeep, epoch: u32, bck: &[u8; 32], doc: Vec<u8>) -> Entry {
        let payload = Payload { node: signer.verifying_key().to_bytes(), name: "x".into(), doc };
        entry::seal_entry(&head(rec).keep_id, KIND_UPDATE, epoch, 0, bck, &payload, signer).unwrap()
    }

    fn give_entry(n: &mut Node, rec: &SignedKeep, seq: u64, entry: Entry) -> Outcome {
        n.frame(FromKeeper::Entry { keep: head(rec).keep_id, seq, entry })
    }

    /// A guest joins the owner's board through `link` (the access record gains a guest).
    /// Effects include the keep record `Put` from `access::publish` (K5 hook).
    fn join(o: &mut Node, link: &(String, String), seed: u8) -> Vec<Effect> {
        let msg = serde_json::json!({ "linkJoin": { "link": link.0, "secret": link.1, "name": "Guest" } });
        let fx = access::on_message(&mut o.core, B, &id(seed), &serde_json::to_vec(&msg).unwrap()).unwrap();
        assert!(access::role_of(&o.access(), &id(seed)).is_some());
        fx
    }

    fn new_link(o: &mut Node, role: Role, approval: bool) -> (String, String) {
        access::create_link(&mut o.core, B, role, approval).unwrap();
        let link = o.access().body.links.last().unwrap().id.clone();
        let secret = o.core.access.link_secrets[B][&link].clone();
        (link, secret)
    }

    fn add_image(n: &mut Node) -> String {
        let bytes = b"image bytes".to_vec();
        let hash = hex(blake3::hash(&bytes).as_bytes());
        n.core.store.write(&format!("boards/{B}/blobs/{hash}"), &bytes).unwrap();
        let mut item = crate::tool::place(crate::tool::Tool::Rectangle, [10., 10.], 1., 0).unwrap();
        item.kind = Kind::Image;
        item.id = n.core.board.as_mut().unwrap().new_id();
        item.asset = Some(hash.clone());
        n.core.board.as_mut().unwrap().commit(Command::Put { items: vec![item] }).unwrap();
        hash
    }

    // 1
    #[test]
    fn turn_on_builds_record_one_with_a_snapshot() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        let old = new_link(&mut o, Role::Viewer, false);
        o.wait(24 * 3600 * 1000);
        let edit = new_link(&mut o, Role::Editor, false);
        new_link(&mut o, Role::Editor, true);
        let revoked = new_link(&mut o, Role::Editor, false);
        access::revoke_link(&mut o.core, B, &revoked.0).unwrap();
        o.wait(6 * 24 * 3600 * 1000 + 1); // the first link expired
        let fx = turn_on(&mut o.core, B).unwrap();
        assert_eq!(sent(&fx).len(), 1);
        let (_, keep, rec, snap) = puts(&fx).remove(0);
        let salt = keys::keep_salt(B);
        let (h, a) = record::verify_first(&rec, Some(&salt)).unwrap();
        assert_eq!((h.founder, h.signer, keep), (pk(7), pk(7), h.keep_id));
        assert_eq!(a.nodes.len(), 2);
        assert!(a.node(&pk(7)).unwrap().write && !a.node(&pk(8)).unwrap().write);
        assert_eq!(a.links.len(), 1, "only the usable link without approval whose secret is here");
        assert_eq!(a.links[0].id_hash, keys::link_id_hash(&salt, &edit.0));
        assert!(a.links[0].write);
        assert!(a.link_by_id_hash(&keys::link_id_hash(&salt, &old.0)).is_none());
        let bck = o.key(1);
        let payload = entry::open_entry(&keep, &bck, &snap.unwrap()).unwrap();
        let version = o.core.board.as_ref().unwrap().version();
        assert!(sync::same_version(&Board::from_snapshot(&payload.doc, 1).unwrap().version(), &version));
        assert!(sync::same_version(&keys::open_vv(&bck, &keep, 1, &a.seal_vv).unwrap(), &version));
        assert_eq!(status(&o.core, B), KeepStatus::TurningOn);
        // No answer before a restart: record 1 goes again.
        let mut again = Node::with_store(7, o.store.clone());
        again.copy_of(&o);
        let (_, _, resent, snap) = puts(&tick(&mut again.core)).remove(0);
        assert_eq!(resent, rec);
        assert!(snap.is_some());
    }

    #[test]
    fn status_of_a_closed_board_does_not_read_its_snapshot() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        keep_on(&mut o);
        crate::library::persist_snapshot(&o.core, B, "Shared", &o.core.board.as_ref().unwrap().snapshot().unwrap()).unwrap();
        o.core.board_id = None;
        o.core.board = None;
        let reads = o.store.1.get();
        assert_eq!(status(&o.core, B), KeepStatus::Kept);
        assert_eq!(o.store.1.get(), reads, "status must not read doc.loro");
        // A fresh start reads the file header once, then never again.
        let again = Node::with_store(7, o.store.clone());
        let reads = o.store.1.get();
        assert_eq!(status(&again.core, B), KeepStatus::Kept);
        assert_eq!(status(&again.core, B), KeepStatus::Kept);
        assert_eq!(o.store.1.get(), reads + 1);
    }

    // 2
    #[test]
    fn trust_rules_one_two_three_and_strangers() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let link = new_link(&mut o, Role::Editor, false);
        let (rec1, _) = keep_on(&mut o);
        let keep = head(&rec1).keep_id;
        // `create_link` publishes, and publishing reconciles (K5 hook).
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let (_, _, rec2, _) = puts(&fx).remove(0);
        let stranger = first_record(&sk(66), B, vec![pk(66)], &[pk(66)]);
        let mut forged = signed_next(&rec1, &sk(66), |_, _| {});

        // Rule 2: holds the access record and the signer is in it; a stranger's record is not trusted.
        let mut m = Node::new(8);
        set_keeper(&mut m.core, None);
        m.give(&o.id(), &o.access());
        m.peer(&stranger);
        assert!(!is_kept(&m.core, B));
        assert_eq!(keeper(&m.core), None);
        let effects = m.peer(&rec1).effects;
        let addr = keeper_setting(&head(&rec1).keeper);
        assert_eq!(keeper(&m.core), Some(addr.as_str()));
        let set = effects.iter().position(|e| matches!(e, Effect::Net(net::Out::Keeper { addr: Some(a) }) if a == &addr));
        let opened = effects.iter().position(|e| matches!(e, Effect::Net(net::Out::KeepOpen { .. })));
        assert!(matches!((set, opened), (Some(set), Some(opened)) if set < opened), "{effects:?}");
        assert_eq!(m.st().rev, 1);
        // Rule 1: the chain; a record signed by a key outside `signers` is dropped.
        m.peer(&forged);
        assert_eq!(m.st().rev, 1);
        m.peer(&rec2);
        assert_eq!(m.st().rev, 2);
        forged = signed_next(&rec2, &sk(66), |_, _| {});
        m.peer(&forged);
        assert_eq!(m.st().rev, 2);

        // Rule 3 with `k=`, and with the ticket node; a stranger's record does not fit the id.
        for hint in [Some(keep), None] {
            let mut g = Node::new(9);
            g.grant(&o.id(), &link);
            open(&mut g.core, B, hint, Some(&o.id()));
            g.peer(&stranger);
            assert!(!is_kept(&g.core, B));
            g.peer(&rec1);
            assert_eq!(g.st().rev, 1);
        }
        // Rule 3, chain walk: record 2 first, then the heads from record 1.
        let mut g = Node::new(9);
        g.grant(&o.id(), &link);
        open(&mut g.core, B, Some(keep), None);
        let fx = g.peer(&rec2).effects;
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Heads { from_rev: 1, .. })));
        assert!(!is_kept(&g.core, B));
        g.frame(FromKeeper::Heads { keep, heads: vec![(rec1.head.clone(), rec1.sig), (rec2.head.clone(), rec2.sig)] });
        assert_eq!(g.st().rev, 2);
    }

    // 3
    #[test]
    fn entries_from_writers_only() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor), ("Minh Le", 11, Role::Viewer)]);
        let link = new_link(&mut o, Role::Editor, false);
        let (rec, _) = keep_on(&mut o);
        access::revoke_link(&mut o.core, B, &link.0).unwrap();
        let bck = o.key(1);
        let before = (o.st().after, o.st().kept.clone());
        let res = give_entry(&mut o, &rec, 2, entry_by(&sk(10), &rec, 1, &bck, b"w".to_vec()));
        assert_eq!(res.accepted.len(), 1);
        assert_eq!(res.accepted[0].author, id(10));
        assert_eq!(o.st().after, 2);
        let before = (before.0.max(2), before.1);
        let link_key = keys::link_key(B, &link.0, &link.1);
        let mut bad = entry_by(&sk(10), &rec, 1, &bck, b"w".to_vec());
        bad.sig[0] ^= 1;
        for e in [entry_by(&sk(11), &rec, 1, &bck, b"v".to_vec()), entry_by(&link_key, &rec, 1, &bck, b"l".to_vec()), bad] {
            let res = give_entry(&mut o, &rec, 3, e);
            assert!(res.accepted.is_empty());
            assert_eq!((o.st().after, o.st().kept.clone()), before);
        }
        let res = give_entry(&mut o, &rec, 3, entry_by(&sk(10), &rec, 2, &bck, b"w".to_vec()));
        assert!(res.accepted.is_empty());
        assert_eq!(opens(&res.effects).len(), 1, "a record is asked for");
    }

    #[test]
    fn a_catch_up_is_handed_over_and_saved_once_at_its_last_entry() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let (rec, _) = keep_on(&mut o);
        let bck = o.key(1);
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(4, 1) });
        let stored = |o: &Node| AllState::load(&o.store).boards[B].after;
        let before = stored(&o);
        for seq in 2..=3 {
            let res = give_entry(&mut o, &rec, seq, entry_by(&sk(10), &rec, 1, &bck, vec![b'0' + seq as u8]));
            assert!(res.accepted.is_empty(), "entry {seq} of 4: held for one import");
            assert_eq!((o.st().after, stored(&o)), (before, before), "the cursor waits for the import");
        }
        let res = give_entry(&mut o, &rec, 4, entry_by(&sk(10), &rec, 1, &bck, b"4".to_vec()));
        let [a] = res.accepted.as_slice() else { panic!("one import for the whole catch-up") };
        assert_eq!((a.earlier.clone(), a.doc.clone(), a.persist), (vec![b"2".to_vec(), b"3".to_vec()], b"4".to_vec(), true));
        assert_eq!((o.st().after, stored(&o)), (4, before), "on disk once the board file holds them");
        let snap = o.core.board.as_ref().unwrap().snapshot().unwrap();
        crate::library::persist_snapshot(&o.core, B, "Shared", &snap).unwrap();
        assert_eq!(stored(&o), 4);
        // A catch-up cut short is handed over by the tick (`sync::tick` takes it).
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(9, 1) });
        assert!(give_entry(&mut o, &rec, 5, entry_by(&sk(10), &rec, 1, &bck, b"5".to_vec())).accepted.is_empty());
        let [a] = take_held(&mut o.core).try_into().unwrap_or_else(|_| panic!("one held entry"));
        assert!(a.persist && a.earlier.is_empty());
        // Its last entry dropped (an unknown epoch) still hands over the held ones.
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(7, 1) });
        assert!(give_entry(&mut o, &rec, 6, entry_by(&sk(10), &rec, 1, &bck, b"6".to_vec())).accepted.is_empty());
        let res = give_entry(&mut o, &rec, 7, entry_by(&sk(10), &rec, 9, &bck, b"7".to_vec()));
        assert!(matches!(res.accepted.as_slice(), [a] if a.persist && a.doc == b"6"));
    }

    /// A crash (no tick) in the middle of a catch-up and right after one: the next start has every entry, and
    /// `keep/<board>.json` never runs ahead of the board file.
    #[test]
    fn a_crash_during_or_after_a_catch_up_loses_no_entry() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let (rec, _) = keep_on(&mut o);
        let bck = o.key(1);
        let snap = o.core.board.as_ref().unwrap().snapshot().unwrap();
        crate::library::persist_snapshot(&o.core, B, "Shared", &snap).unwrap();
        // Ana's four edits, one entry each (seq 2..=5).
        let mut ana = Board::from_snapshot(&snap, 10).unwrap();
        let mut docs = Vec::new();
        for n in 2..=5 {
            let v = ana.version();
            ana.commit(Command::Rename { title: format!("Ana {n}") }).unwrap();
            docs.push(ana.updates_since(&v).unwrap());
        }
        let stored = |store: &Memory| AllState::load(store).boards[B].after;
        let catch_up = |n: &mut Node, seqs: std::ops::RangeInclusive<u64>| {
            n.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(5, 1) });
            for seq in seqs {
                let entry = entry_by(&sk(10), &rec, 1, &bck, docs[seq as usize - 2].clone());
                let bytes = wire::encode(&FromKeeper::Entry { keep: head(&rec).keep_id, seq, entry }).unwrap();
                let fx = sync::on_net(&mut n.core, net::In::KeeperFrame { board: B.into(), bytes });
                assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
            }
        };
        let restart = |store: &Memory| {
            let mut n = Node::with_store(7, store.clone());
            let fx = crate::library::open(&mut n.core, B);
            assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
            n
        };
        // Every entry is its own import (the byte cap), unsaved until the last one.
        CATCH_UP_CAP.with(|c| c.set(1));
        let markers = |store: &Memory| ["synced", "remote"].map(|m| store.read(&format!("boards/{B}/{m}-version.bin")));
        let saved_markers = markers(&o.store);
        catch_up(&mut o, 2..=3);
        assert_eq!(markers(&o.store), saved_markers, "version markers wait for the board file too");
        assert_eq!(o.st().after, 3);
        save(&o.core, B); // any other keep change (an ack, a blob) saves the state meanwhile
        assert_eq!(stored(&o.store), 1, "the board file does not hold 2..=3 yet");
        let store = o.store.clone();
        drop(o);
        // Restart: entry 5 came over a live peer first, so the catch-up's last entry imports nothing new. It builds
        // on 2..=4, which are not here yet: it is held (no error), and goes in once the catch-up brings them.
        let mut o = restart(&store);
        let fx = sync::apply_update(&mut o.core, B, &id(10), &docs[3]).unwrap();
        assert!(fx.is_empty(), "{fx:?}");
        assert_eq!(o.core.sync.held_docs[B].len(), 1);
        catch_up(&mut o, 2..=5);
        assert!(!o.core.sync.held_docs.contains_key(B));
        assert_eq!(stored(&store), 5);
        drop(o);
        let o = restart(&store);
        assert!(includes(&o.core.board.as_ref().unwrap().version(), &ana.version()), "every entry was saved");
        CATCH_UP_CAP.with(|c| c.set(MAX_CATCH_UP_BYTES));
    }

    // 4
    #[test]
    fn flush_waits_and_keeps_one_append_in_flight() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec, _) = keep_on(&mut o);
        o.edit("A");
        assert!(tick(&mut o.core).is_empty());
        o.wait(199);
        assert!(appends(&tick(&mut o.core)).is_empty());
        o.wait(1);
        let (a1, _) = appends(&tick(&mut o.core)).remove(0);
        let v1 = o.core.board.as_ref().unwrap().version();
        o.edit("B");
        assert!(appends(&o.ticks(1000)).is_empty(), "waits for the Ack");
        // The Ack sends what came meanwhile at once (no live peer).
        let (a2, _) = appends(&o.frame(FromKeeper::Ack { tag: a1, seq: 2, state: kstate(2, 1) }).effects).remove(0);
        assert!(includes(&o.st().kept, &v1));
        o.frame(FromKeeper::Ack { tag: a2, seq: 3, state: kstate(3, 1) });
        // A confirmed live peer: 2 s.
        let mut session = sync::Session::default();
        session.peers.insert(id(8), net::PeerUser::default());
        o.core.sync.sessions.insert(B.into(), session);
        o.edit("C");
        tick(&mut o.core);
        o.wait(1999);
        assert!(appends(&tick(&mut o.core)).is_empty());
        o.wait(1);
        let (a3, e3) = appends(&tick(&mut o.core)).remove(0);
        assert_eq!(e3.epoch, 1);
        // A re-seal record arrives, then the Append in the old epoch is refused: it goes again under epoch 2.
        let vv = o.core.board.as_ref().unwrap().version();
        let (rec2, _) = next_epoch(&rec, &sk(7), o.key(1), &vv);
        o.frame(FromKeeper::Record { keep: head(&rec).keep_id, record: rec2 });
        o.frame(FromKeeper::Nack { tag: a3, why: wire::REASON_STALE_EPOCH });
        o.edit("D");
        let fx = o.ticks(2500);
        let (_, e4) = appends(&fx).remove(0);
        assert_eq!(e4.epoch, 2);
    }

    // 5
    #[test]
    fn a_viewer_never_appends() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        let (rec, _) = keep_on(&mut o);
        let mut v = Node::new(8);
        v.give(&o.id(), &o.access());
        v.copy_of(&o);
        v.peer(&rec);
        assert!(is_kept(&v.core, B));
        v.edit("mine");
        let mut fx = v.ticks(3000);
        fx.extend(flush(&mut v.core));
        assert!(appends(&fx).is_empty());
    }

    // 6
    #[test]
    fn compaction_after_a_big_log_unless_someone_else_did_it() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec, _) = keep_on(&mut o);
        let big = |head: u64| wire::State { log_bytes: KEEP_COMPACT_BYTES + 1, ..kstate(head, 1) };
        o.edit("A");
        let (a, _) = appends(&o.ticks(300)).remove(0);
        o.frame(FromKeeper::Ack { tag: a, seq: 2, state: big(2) });
        assert_eq!(compacts(&o.ticks(KEEP_COMPACT_JITTER_MS + 200)), 1);
        o.edit("B");
        let (b, _) = appends(&o.ticks(300)).remove(0);
        o.frame(FromKeeper::Ack { tag: b, seq: 3, state: big(3) });
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(3, 3) });
        assert_eq!(compacts(&o.ticks(KEEP_COMPACT_JITTER_MS + 200)), 0);
    }

    // 7
    #[test]
    fn reconcile_adds_in_the_same_epoch_and_reseals_after_catch_up() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        let (rec1, _) = keep_on(&mut o);
        let (tag, _, rec2, snap) = puts(&join(&mut o, &link, 9)).remove(0);
        let (h2, a2) = (head(&rec2), acl(&rec2));
        assert!(snap.is_none());
        assert_eq!((h2.epoch, a2.nodes.len(), a2.links.len()), (1, acl(&rec1).nodes.len() + 1, 1));
        assert!(a2.node(&pk(9)).is_some());
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        assert_eq!(o.st().rev, 2);

        // The keeper's log is ahead before the removal (with the K5 hook, removing reconciles at once).
        o.frame(FromKeeper::Opened { keep: h2.keep_id, record: rec2.clone(), state: kstate(3, 1) });
        assert!(puts(&access::remove_guest(&mut o.core, B, &id(9)).unwrap()).is_empty(), "catch up first");
        assert!(puts(&reconcile(&mut o.core, B)).is_empty(), "catch up first");
        assert_eq!(status(&o.core, B), KeepStatus::Pending);
        let bck = o.key(1);
        give_entry(&mut o, &rec2, 2, entry_by(&sk(10), &rec2, 1, &bck, b"a".to_vec()));
        let res = give_entry(&mut o, &rec2, 3, entry_by(&sk(10), &rec2, 1, &bck, b"b".to_vec()));
        let (_, _, rec3, snap) = puts(&res.effects).remove(0);
        let (h3, a3) = (head(&rec3), acl(&rec3));
        assert_eq!(h3.epoch, 2);
        assert!(a3.node(&pk(9)).is_none());
        let snap = snap.unwrap();
        assert_eq!((snap.kind, snap.epoch, snap.covers), (KIND_SNAPSHOT, 2, 3));
    }

    // 8
    #[test]
    fn a_first_time_link_guest_opens_reads_and_writes_with_the_link_key() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let edit = new_link(&mut o, Role::Editor, false);
        let view = new_link(&mut o, Role::Viewer, false);
        let (rec, snap) = keep_on(&mut o);
        let keep = head(&rec).keep_id;

        let mut g = Node::new(9);
        g.core.access.guest_name = "Guest A".into();
        g.grant(&o.id(), &edit);
        g.core.board_id = Some(B.into());
        let (k, proof, _) = opens(&open(&mut g.core, B, Some(keep), None)).remove(0);
        assert_eq!(k, keep);
        let proof: wire::LinkProof = wire::decode(&proof.unwrap()).unwrap();
        wire::verify_link_proof(&proof, &keep, &pk(9), &pk(KEEPER)).unwrap();
        g.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        assert_eq!(g.key(1), o.key(1), "the key comes from the link's sealed copy");
        assert_eq!(link_role(&g.core, B), None);
        assert!(g.core.waiting_for_access());
        let res = give_entry(&mut g, &rec, 1, snap.clone());
        g.core.board = Some(Board::from_snapshot(&res.accepted[0].doc, 9).unwrap());
        assert_eq!(link_role(&g.core, B), Some(Role::Editor));
        assert!(!g.core.waiting_for_access() && g.core.board_visible() && writer(&g.core, B));
        g.edit("guest edit");
        let (_, e) = appends(&g.ticks(300)).remove(0);
        assert_eq!(e.author, keys::link_key(B, &edit.0, &edit.1).verifying_key().to_bytes());
        let payload = entry::open_entry(&keep, &g.key(1), &e).unwrap();
        assert_eq!((payload.node, payload.name.as_str()), (pk(9), "Guest A"));

        let mut v = Node::new(14);
        v.grant(&o.id(), &view);
        v.core.board_id = Some(B.into());
        open(&mut v.core, B, Some(keep), None);
        v.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        give_entry(&mut v, &rec, 1, snap);
        assert_eq!(link_role(&v.core, B), Some(Role::Viewer));
        assert!(!writer(&v.core, B));
    }

    // keeper-perf: a link guest opens at the keeper at once (`k=`), before the owner admits it.
    #[test]
    fn a_link_guest_admitted_later_opens_again_as_a_member() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let edit = new_link(&mut o, Role::Editor, false);
        let (rec, _) = keep_on(&mut o);
        let keep = head(&rec).keep_id;
        let mut g = Node::new(8);
        g.grant(&o.id(), &edit);
        g.core.board_id = Some(B.into());
        let (_, proof, _) = opens(&open(&mut g.core, B, Some(keep), None)).remove(0);
        assert!(proof.is_some());
        g.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) });
        assert!(opens(&g.ticks(1000)).is_empty(), "not admitted yet: the link session stays");
        g.give(&o.id(), &o.access());
        let fx = g.ticks(100);
        assert_eq!(opens(&fx).len(), 1, "admitted and listed: open again");
        assert_eq!(opens(&fx)[0].1, None, "as a member, without the proof");
        assert!(opens(&g.ticks(1000)).is_empty(), "once");
    }

    // 9
    #[test]
    fn keys_after_and_rev_survive_a_reload_and_never_go_down() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec1, _) = keep_on(&mut o);
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let (tag, _, _, _) = puts(&fx).remove(0);
        o.frame(FromKeeper::Ack { tag, seq: 5, state: kstate(5, 5) });
        let before = (o.key(1), o.st().after, o.st().rev);
        assert_eq!((before.1, before.2), (5, 2));
        let mut again = Node::with_store(7, o.store.clone());
        again.copy_of(&o);
        assert_eq!((again.key(1), again.st().after, again.st().rev), before);
        again.frame(FromKeeper::Record { keep: head(&rec1).keep_id, record: rec1.clone() });
        let e = entry_by(&sk(7), &rec1, 1, &before.0, b"x".to_vec());
        give_entry(&mut again, &rec1, 3, e);
        assert_eq!((again.st().after, again.st().rev), (5, 2));
    }

    // 10
    #[test]
    fn an_off_record_clears_the_keep_state() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec, _) = keep_on(&mut o);
        let mut m = Node::new(8);
        m.give(&o.id(), &o.access());
        m.peer(&rec);
        let (_, _, off, _) = puts(&turn_off(&mut o.core, B).unwrap()).remove(0);
        assert!(head(&off).off);
        let fx = m.peer(&off).effects;
        assert!(closes(&fx));
        assert!(!is_kept(&m.core, B) && state(&m.core, B).is_none());
        assert!(m.store.read(&format!("keep/{B}.json")).is_none());
    }

    // 11
    #[test]
    fn rule_4_a_signer_the_access_record_does_not_list_is_held() {
        let mut o = owner_with(&[("Ana Nguyen", 11, Role::Editor), ("Minh Le", 12, Role::Editor), ("Linh Vo", 13, Role::Editor)]);
        let rev1 = o.access();
        access::set_role(&mut o.core, B, "ana@example.com", Role::Manager).unwrap();
        let rev2 = o.access();
        let (rec1, _) = keep_on(&mut o);
        assert!(head(&rec1).signers.contains(&pk(11)));
        access::set_role(&mut o.core, B, "ana@example.com", Role::Editor).unwrap();
        let mut d = Node::new(12);
        d.copy_of(&o);
        d.give(&o.id(), &rev2);
        d.peer(&rec1);
        d.give(&o.id(), &o.access());
        let bck2 = keys::random32();
        let by_manager = signed_next(&rec1, &sk(11), |h, a| {
            h.access_rev = 999;
            h.epoch = 2;
            for n in &mut a.nodes { n.wrap = keys::seal(&n.key, &h.keep_id, 2, &bck2).unwrap(); }
        });
        d.peer(&by_manager);
        assert_eq!(d.st().rev, 1);
        assert_eq!(d.st().held.len(), 1);
        assert!(!d.st().keys.contains_key(&2), "no key is taken from a held record");
        d.edit("d");
        assert!(appends(&d.ticks(500)).iter().all(|(_, e)| e.epoch == 1));
        let by_owner = signed_next(&by_manager, &sk(7), |_, _| {});
        let fx = d.peer(&by_owner).effects;
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Heads { from_rev: 2, .. })));
        let heads = [&rec1, &by_manager, &by_owner].iter().map(|r| (r.head.clone(), r.sig)).collect();
        d.frame(FromKeeper::Heads { keep: head(&rec1).keep_id, heads });
        assert_eq!(d.st().rev, 3);

        // A held record is trusted once an access record that lists its signer arrives.
        let mut d2 = Node::new(13);
        d2.give(&o.id(), &rev1);
        d2.peer(&rec1);
        d2.peer(&signed_next(&rec1, &sk(11), |_, _| {}));
        assert_eq!(d2.st().rev, 1);
        d2.give(&o.id(), &rev2);
        reconcile(&mut d2.core, B);
        assert_eq!(d2.st().rev, 2);
    }

    // 12
    #[test]
    fn rule_5_no_upload_under_a_list_that_gives_away_too_much() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor), ("Minh Le", 10, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        join(&mut o, &link, 9);
        let with_guest = o.access();
        let (rec1, _) = keep_on(&mut o);
        access::remove_guest(&mut o.core, B, &id(9)).unwrap();

        let mut d = Node::new(8);
        d.copy_of(&o);
        d.give(&o.id(), &o.access());
        d.peer(&rec1);
        assert!(is_kept(&d.core, B));
        add_image(&mut d);
        d.frame(FromKeeper::Blobs { keep: head(&rec1).keep_id, ids: vec![], more: false });
        d.edit("d");
        let fx = d.ticks(3000);
        assert!(appends(&fx).is_empty() && compacts(&fx) == 0 && uploads(&fx).is_empty());
        assert_eq!(status(&d.core, B), KeepStatus::Pending);

        // A signer device in the same state re-seals.
        let copy = Memory::default();
        for (name, bytes) in o.store.0.borrow().iter().filter(|(n, _)| n.starts_with("access/")) {
            copy.write(name, bytes).unwrap();
        }
        let mut o2 = Node::with_store(7, copy);
        o2.copy_of(&o);
        open(&mut o2.core, B, Some(head(&rec1).keep_id), None);
        let fx = o2.frame(FromKeeper::Opened { keep: head(&rec1).keep_id, record: rec1.clone(), state: kstate(0, 0) }).effects;
        let (_, _, rec2, _) = puts(&fx).remove(0);
        assert_eq!(head(&rec2).epoch, 2);

        // A record whose accessRev is above the device's access rev is used; an expired link does not matter.
        let mut e = Node::new(10);
        e.copy_of(&o);
        e.give(&o.id(), &with_guest);
        e.wait(8 * 24 * 3600 * 1000);
        e.peer(&rec2);
        assert!(head(&rec2).access_rev > e.access().body.rev && !acl(&rec2).links.is_empty());
        e.edit("e");
        assert_eq!(appends(&e.ticks(300)).len(), 1);
    }

    // 13
    #[test]
    fn rule_6_two_keep_ids_converge_on_the_smaller_owner_founded_one() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor), ("Minh Le", 11, Role::Editor)]);
        access::set_role(&mut o.core, B, "minh@example.com", Role::Manager).unwrap();
        let fx = access::create_recovery(&mut o.core, B).unwrap();
        let text = fx.iter().find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()), _ => None }).unwrap();
        let recovery = SigningKey::from_bytes(&access::parse_recovery(&text).unwrap().1);
        let (c1, _) = keep_on(&mut o);
        let c2 = first_record(&recovery, B, vec![recovery.verifying_key().to_bytes(), pk(7)], &[pk(7), pk(8)]);
        let by_manager = first_record(&sk(11), B, vec![pk(11)], &[pk(8)]);
        let (small, big) = if head(&c1).keep_id < head(&c2).keep_id { (&c1, &c2) } else { (&c2, &c1) };
        let (small_id, big_id) = (head(small).keep_id, head(big).keep_id);

        // A member device adopts the smaller id with after = 0.
        let mut d = Node::new(8);
        d.give(&o.id(), &o.access());
        d.peer(big);
        let (k, _, after) = opens(&d.peer(small).effects).pop().unwrap();
        assert_eq!((k, after, d.st().keep), (small_id, 0, Some(small_id)));
        d.peer(big);
        assert_eq!(d.st().keep, Some(small_id));
        // A copy not founded by an owner device is never adopted; a former owner's copy loses to a current owner's.
        d.peer(&by_manager);
        assert_eq!(d.st().keep, Some(small_id));
        let mut d2 = Node::new(8);
        d2.give(&o.id(), &o.access());
        d2.peer(&by_manager);
        assert!(!is_kept(&d2.core, B));
        // Find a recovery key with a smaller keep_id than c1, adopt its copy, then rotate the recovery key away.
        let mut o_rot = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let salt = keys::keep_salt(B);
        let c1_id = head(&c1).keep_id;
        let former = loop {
            let fx = access::create_recovery(&mut o_rot.core, B).unwrap();
            let text = fx.iter().find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()),
                _ => None,
            }).unwrap();
            let rk = SigningKey::from_bytes(&access::parse_recovery(&text).unwrap().1);
            if keys::keep_id(&salt, &rk.verifying_key().to_bytes()) < c1_id {
                break rk;
            }
        };
        let by_former = first_record(&former, B, vec![former.verifying_key().to_bytes(), pk(7)], &[pk(7), pk(8)]);
        let mut d3 = Node::new(8);
        d3.give(&o_rot.id(), &o_rot.access());
        d3.peer(&by_former);
        assert_eq!(d3.st().keep, Some(head(&by_former).keep_id));
        // Replacing the recovery key removes `former` from owner_nodes; `c1_rot` now wins despite a larger keep_id.
        access::create_recovery(&mut o_rot.core, B).unwrap();
        d3.give(&o_rot.id(), &o_rot.access());
        let c1_rot = first_record(&sk(7), B, vec![pk(7)], &[pk(7), pk(8)]);
        d3.peer(&c1_rot);
        assert_eq!(d3.st().keep, Some(c1_id));

        // The owner device signs off + moved on the loser.
        let fx = o.peer(&c2).effects;
        let (_, keep, off, _) = puts(&fx).into_iter().find(|(_, _, r, _)| head(r).off).unwrap();
        assert_eq!((keep, head(&off).moved), (big_id, Some(small_id)));

        // A link-only client follows `moved` and checks the new chain from its record 1.
        let mut g = Node::new(9);
        open(&mut g.core, B, Some(big_id), None);
        g.peer(big);
        assert_eq!(g.st().rev, 1);
        let fx = g.peer(&off).effects;
        assert!(closes(&fx));
        assert_eq!(opens(&fx).pop().unwrap().0, small_id);
        g.peer(small);
        assert!(is_kept(&g.core, B));
        assert_eq!(g.st().keep, Some(small_id));
    }

    // 14
    #[test]
    fn the_record_of_another_board_is_dropped() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec1, _) = keep_on(&mut o);
        let other = first_record(&sk(7), "board-2", vec![pk(7)], &[pk(7), pk(8)]);
        let other_next = signed_next(&rec1, &sk(7), |h, _| h.salt = keys::keep_salt("board-2"));
        let mut d = Node::new(8);
        d.give(&o.id(), &o.access());
        d.peer(&other);
        assert!(state(&d.core, B).is_none_or(|s| s.record.is_none() && s.held.is_empty()));
        d.peer(&rec1);
        d.peer(&other_next);
        d.peer(&other);
        assert_eq!((d.st().rev, d.st().keep), (1, Some(head(&rec1).keep_id)));
        let mut g = Node::new(9);
        open(&mut g.core, B, Some(head(&other).keep_id), None);
        g.peer(&other);
        assert!(!is_kept(&g.core, B) && g.st().held.is_empty());
    }

    // 15
    #[test]
    fn after_a_new_epoch_the_append_holds_what_the_snapshot_lacks() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let (rec1, _) = keep_on(&mut o);
        let sealed = o.core.board.as_ref().unwrap().version();
        let mut w = Node::new(10);
        w.copy_of(&o);
        w.give(&o.id(), &o.access());
        w.peer(&rec1);
        o.edit("from the owner");
        let update = o.core.board.as_ref().unwrap().updates_since(&sealed).unwrap();
        w.core.board.as_mut().unwrap().import(&update).unwrap();
        w.edit("from w");
        let (rec2, bck2) = next_epoch(&rec1, &sk(7), o.key(1), &sealed);
        w.frame(FromKeeper::Record { keep: head(&rec1).keep_id, record: rec2.clone() });
        assert!(sync::same_version(&w.st().kept, &sealed));
        let (_, e) = appends(&w.ticks(300)).remove(0);
        assert_eq!(e.epoch, 2);
        let payload = entry::open_entry(&head(&rec2).keep_id, &bck2, &e).unwrap();
        assert_eq!(payload.doc, w.core.board.as_ref().unwrap().updates_since(&sealed).unwrap());
        let mut check = Board::from_snapshot(&o.core.board.as_ref().unwrap().snapshot().unwrap(), 3).unwrap();
        check.import(&payload.doc).unwrap();
        assert!(sync::same_version(&check.version(), &w.core.board.as_ref().unwrap().version()));
    }

    // 16
    #[test]
    fn flush_sends_at_once_also_with_one_in_flight() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        keep_on(&mut o);
        assert!(flush(&mut o.core).is_empty());
        o.edit("A");
        let (a1, _) = appends(&flush(&mut o.core)).remove(0);
        o.edit("B");
        let (a2, _) = appends(&flush(&mut o.core)).remove(0);
        // a2 is still out: the Ack of a1 sends nothing again.
        assert!(appends(&o.frame(FromKeeper::Ack { tag: a1, seq: 2, state: kstate(2, 1) }).effects).is_empty());
        o.frame(FromKeeper::Ack { tag: a2, seq: 3, state: kstate(3, 1) });
        assert!(flush(&mut o.core).is_empty());
        assert!(acked(&o.core, B));
    }

    #[test]
    fn with_no_live_peer_an_edit_goes_to_the_keeper_on_send_now_not_on_a_tick() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        keep_on(&mut o);
        assert!(send_now(&mut o.core).is_empty(), "nothing new");
        o.edit("A");
        let (a1, _) = appends(&send_now(&mut o.core)).remove(0);
        o.edit("B");
        assert!(appends(&send_now(&mut o.core)).is_empty(), "one Append in flight");
        let v2 = o.core.board.as_ref().unwrap().version();
        let (a2, _) = appends(&o.frame(FromKeeper::Ack { tag: a1, seq: 2, state: kstate(2, 1) }).effects).remove(0);
        assert!(appends(&o.frame(FromKeeper::Ack { tag: a2, seq: 3, state: kstate(3, 1) }).effects).is_empty());
        assert!(includes(&o.st().kept, &v2));
    }

    #[test]
    fn with_a_live_peer_send_now_starts_the_live_wait_from_the_edit() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        keep_on(&mut o);
        let mut session = sync::Session::default();
        session.peers.insert(id(8), net::PeerUser::default());
        o.core.sync.sessions.insert(B.into(), session);
        o.edit("A");
        assert!(send_now(&mut o.core).is_empty(), "the live peer has it; the keeper waits");
        o.wait(KEEP_FLUSH_LIVE_MS);
        assert_eq!(appends(&tick(&mut o.core)).len(), 1, "the first tick after the wait sends");
    }

    // 17
    #[test]
    fn internet_gate_lan_only_sends_nothing_to_the_keeper() {
        let mut lan = owner();
        lan.lan_only();
        shared(&mut lan.core, &id(8), Role::Editor);
        let err = turn_on(&mut lan.core, B).unwrap_err();
        assert_eq!(err.to_string(), "Turn on Internet connection to keep this board online");
        assert!(state(&lan.core, B).is_none());

        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        join(&mut o, &link, 9);
        let (rec, _) = keep_on(&mut o);
        o.lan_only();
        assert!(closes(&gate_changed(&mut o.core)));
        let mut fx = open(&mut o.core, B, None, None);
        o.edit("A");
        add_image(&mut o);
        fx.extend(o.ticks(10_000));
        fx.extend(flush(&mut o.core));
        access::remove_guest(&mut o.core, B, &id(9)).unwrap();
        fx.extend(reconcile(&mut o.core, B));
        assert!(!keeper_bound(&fx), "{fx:?}");
        assert_eq!(status(&o.core, B), KeepStatus::LanOnly);
        let fx = o.frame(FromKeeper::Ack { tag: 999, seq: 9, state: kstate(9, 1) }).effects;
        assert!(!keeper_bound(&fx));

        let mut d = Node::new(8);
        d.lan_only();
        d.give(&o.id(), &o.access());
        let fx = d.peer(&rec).effects;
        assert!(!keeper_bound(&fx));
        assert!(is_kept(&d.core, B));
        assert_eq!(status(&d.core, B), KeepStatus::LanOnly);
        d.core.settings.set("syncConnection", Value::Text("internet".into())).unwrap();
        assert_eq!(opens(&gate_changed(&mut d.core)).len(), 1);
        d.lan_only();
        assert!(closes(&gate_changed(&mut d.core)));
        // A board with its own relay passes while the global setting is "LAN only".
        let config = sync::BoardSyncConfig { relay_url: "https://relay.example".into(), ..Default::default() };
        sync::set_config(&d.core, B, &config).unwrap();
        assert!(allowed(&d.core, B));
        assert_eq!(opens(&gate_changed(&mut d.core)).len(), 1);
    }

    // 18
    #[test]
    fn a_link_made_on_another_device_is_matched_by_id_hash_and_revoked_by_reseal() {
        let mut o = owner_with(&[("Ana Nguyen", 11, Role::Editor)]);
        access::set_role(&mut o.core, B, "ana@example.com", Role::Manager).unwrap();
        let one = new_link(&mut o, Role::Editor, false);
        let two = new_link(&mut o, Role::Editor, false);
        let (rec1, _) = keep_on(&mut o);
        let mut m = Node::new(11);
        m.copy_of(&o);
        m.give(&o.id(), &o.access());
        m.peer(&rec1);
        assert!(m.core.access.link_secrets.get(B).is_none_or(|s| s.is_empty()));
        let key = keys::link_key(B, &one.0, &one.1);
        let bck = m.key(1);
        assert_eq!(give_entry(&mut m, &rec1, 1, entry_by(&key, &rec1, 1, &bck, b"1".to_vec())).accepted.len(), 1);
        access::revoke_link(&mut o.core, B, &one.0).unwrap();
        m.give(&o.id(), &o.access());
        assert!(give_entry(&mut m, &rec1, 2, entry_by(&key, &rec1, 1, &bck, b"2".to_vec())).accepted.is_empty());
        let fx = m.frame(FromKeeper::Opened { keep: head(&rec1).keep_id, record: rec1.clone(), state: kstate(1, 1) }).effects;
        let (_, _, rec2, _) = puts(&fx).remove(0);
        let (h2, a2) = (head(&rec2), acl(&rec2));
        let salt = keys::keep_salt(B);
        assert_eq!(h2.epoch, 2);
        assert!(a2.link_by_id_hash(&keys::link_id_hash(&salt, &one.0)).is_none());
        let kept = a2.link_by_id_hash(&keys::link_id_hash(&salt, &two.0)).unwrap();
        let old = acl(&rec1).link_by_id_hash(&keys::link_id_hash(&salt, &two.0)).unwrap().clone();
        assert_eq!(kept.key, old.key);
        assert_ne!(kept.wrap, old.wrap);
        let two_key = keys::link_key(B, &two.0, &two.1);
        assert!(keys::open(&two_key.to_bytes(), &h2.keep_id, 2, &kept.wrap).is_ok());
    }

    // 19
    #[test]
    fn an_image_is_uploaded_again_when_the_keeper_lists_another_hash() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec, _) = keep_on(&mut o);
        let keep = head(&rec).keep_id;
        let hash = add_image(&mut o);
        sync::note_pending_upload(&mut o.core, B, &hash);
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false }).effects;
        assert_eq!(uploads(&fx), vec![hash.clone()]);
        on_net(&mut o.core, net::In::KeptBlob { board: B.into(), hash: hash.clone(), ok: true, ct_hash: [1; 32] });
        assert!(uploads(&tick(&mut o.core)).is_empty());
        let id = blob::blob_id(&o.key(1), &ref_keep::decode_hex_exact::<32>(&hash).unwrap());
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![(id, [2; 8])], more: false }).effects;
        assert_eq!(uploads(&fx), vec![hash.clone()]);
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![(id, [1; 8])], more: false }).effects;
        assert!(uploads(&fx).is_empty() && uploads(&tick(&mut o.core)).is_empty());
    }

    // 19b
    #[test]
    fn after_keep_on_the_image_list_is_asked_once_the_keeper_opened_the_board() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let hash = add_image(&mut o);
        sync::note_pending_upload(&mut o.core, B, &hash);
        let fx = turn_on(&mut o.core, B).unwrap();
        let (_, keep, rec, _) = puts(&fx).remove(0);
        // The transport comes up (record 1 is sent again) while the keeper does not have the board yet: anything
        // asked now is refused.
        let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        let (tag, _, _, _) = puts(&fx).remove(0);
        o.frame(FromKeeper::Refused { keep, why: wire::REASON_NOT_KEPT });
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        let fx = o.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) }).effects;
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Blobs { keep: k } if *k == keep)), "{fx:?}");
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false }).effects;
        assert_eq!(uploads(&fx), vec![hash]);
    }

    // 19c: the keeper already holds the next record (its ack was lost when the app quit).
    #[test]
    fn a_put_refused_as_stale_opens_again_and_the_next_link_builds_on_the_keepers_record() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let (rec1, _) = keep_on(&mut o);
        let keep = head(&rec1).keep_id;
        o.frame(FromKeeper::Opened { keep, record: rec1, state: kstate(1, 1) });
        let (tag, _, rec2, _) = puts(&access::create_link(&mut o.core, B, Role::Editor, false).unwrap()).remove(0);
        let fx = o.frame(FromKeeper::Nack { tag, why: wire::REASON_STALE_REV }).effects;
        assert_eq!(opens(&fx).len(), 1, "opening again brings the keeper's record: {fx:?}");
        o.frame(FromKeeper::Opened { keep, record: rec2, state: kstate(1, 1) });
        assert_eq!(o.st().rev, 2);
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let (_, _, rec3, _) = puts(&fx).remove(0);
        assert_eq!((head(&rec3).rev, acl(&rec3).links.len()), (3, 2));
    }

    // 20
    #[test]
    fn d8_probe_tries_up_to_8_signer_candidates_and_clears_without_problem() {
        // Two owner keys (owner + recovery): founder is the second candidate in probe order.
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let fx = access::create_recovery(&mut o.core, B).unwrap();
        let text = fx.iter().find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()),
            _ => None,
        }).unwrap();
        let recovery = SigningKey::from_bytes(&access::parse_recovery(&text).unwrap().1);
        let salt = keys::keep_salt(B);
        let owners = keys_of(access::owner_nodes(&o.access().body));
        assert_eq!(owners.len(), 2);
        let first_id = keys::keep_id(&salt, &owners[0]);
        let second_id = keys::keep_id(&salt, &owners[1]);
        let founder_sk = if owners[1] == pk(7) { sk(7) } else { recovery.clone() };
        let rec = first_record(&founder_sk, B, owners.clone(), &[pk(7), pk(8)]);
        assert_eq!(head(&rec).keep_id, second_id);

        let mut m = Node::new(8);
        m.give(&o.id(), &o.access());
        let (k1, _, _) = opens(&open(&mut m.core, B, None, None)).remove(0);
        assert_eq!(k1, first_id);
        assert_eq!(keep_id(&m.core, B), None, "untrusted probe is not a kept board");
        let fx = m.frame(FromKeeper::Refused { keep: k1, why: wire::REASON_NOT_KEPT }).effects;
        assert_eq!(status(&m.core, B), KeepStatus::Off, "NOT_KEPT on probe must not set a problem");
        let (k2, _, _) = opens(&fx).remove(0);
        assert_eq!(k2, second_id);
        m.frame(FromKeeper::Opened { keep: k2, record: rec.clone(), state: kstate(1, 1) });
        assert!(is_kept(&m.core, B));
        assert_eq!(keep_id(&m.core, B), Some(second_id));

        // More than 8 signers: caps at 8 distinct candidates, never sets problem, closes & clears on exhaustion.
        let o10 = owner();
        let body = access::AccessBody {
            board: B.into(),
            owner_node: o10.id(),
            rev: 1,
            members: vec![
                access::Member {
                    email: "owner@example.com".into(), name: "Owner".into(), role: Role::Owner,
                    nodes: vec![o10.id()], picture: String::new(), expires_ms: None, sub: String::new(),
                },
                access::Member {
                    email: "mgr@example.com".into(), name: "Manager".into(), role: Role::Manager,
                    nodes: (21u8..30).map(id).collect(), picture: String::new(), expires_ms: None, sub: String::new(),
                },
                access::Member {
                    email: "viewer@example.com".into(), name: "Viewer".into(), role: Role::Viewer,
                    nodes: vec![id(30)], picture: String::new(), expires_ms: None, sub: String::new(),
                },
            ],
            ..Default::default()
        };
        let mut to_sign = b"miref-board-access-v1\0".to_vec();
        to_sign.extend(serde_json::to_vec(&body).unwrap());
        let rec10 = SignedAccess { signature: o10.core.device.sign(&to_sign), body };
        assert_eq!(access::signers(&rec10.body).len(), 10);
        let mut v = Node::new(30);
        v.give(&o10.id(), &rec10);
        let mut tried = Vec::new();
        let (mut cur, _, _) = opens(&open(&mut v.core, B, None, None)).remove(0);
        tried.push(cur);
        assert_eq!(cur, keys::keep_id(&salt, &pk(7)), "owner device is probed before managers");
        for step in 1..MAX_PROBE_CANDIDATES {
            let fx = v.frame(FromKeeper::Refused { keep: cur, why: wire::REASON_NOT_KEPT }).effects;
            assert_eq!(status(&v.core, B), KeepStatus::Off, "step {step} must not set problem");
            assert!(!closes(&fx));
            let (next, _, _) = opens(&fx).remove(0);
            assert!(!tried.contains(&next));
            tried.push(next);
            cur = next;
        }
        assert_eq!(tried.len(), MAX_PROBE_CANDIDATES);
        let fx = v.frame(FromKeeper::Refused { keep: cur, why: wire::REASON_NOT_KEPT }).effects;
        assert!(opens(&fx).is_empty(), "stops after 8 candidates");
        assert!(closes(&fx));
        assert_eq!(status(&v.core, B), KeepStatus::Off);
        assert!(state(&v.core, B).is_none());

        // Explicit ticket_node is not pinned by a prior untrusted probe, and link-only NOT_KEPT clears cleanly.
        let mut g = Node::new(31);
        let (a, _, _) = opens(&open(&mut g.core, B, None, Some(&id(21)))).remove(0);
        let (b, _, _) = opens(&open(&mut g.core, B, None, Some(&id(22)))).remove(0);
        assert_ne!(a, b);
        assert_eq!(b, keys::keep_id(&salt, &pk(22)));
        let fx = g.frame(FromKeeper::Refused { keep: b, why: wire::REASON_NOT_KEPT }).effects;
        assert!(opens(&fx).is_empty() && closes(&fx));
        assert_eq!(status(&g.core, B), KeepStatus::Off);
        assert!(state(&g.core, B).is_none());
    }

    // 21
    #[test]
    fn share_record_and_k5_helpers() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        assert!(keeper(&o.core).is_some());
        set_keeper(&mut o.core, None);
        assert_eq!(keeper(&o.core), None);
        let addr = format!("{}@https://relay.test", id(KEEPER));
        set_keeper(&mut o.core, Some(addr.clone()));
        assert_eq!(keeper(&o.core), Some(addr.as_str()));

        assert_eq!(keep_id(&o.core, B), None);
        assert!(share_record(&o.core, B).is_empty());

        let (rec, _) = keep_on(&mut o);
        let keep = head(&rec).keep_id;
        assert_eq!(keep_id(&o.core, B), Some(keep));

        // share_record emits Ctrl::Keep (Out::KeepRecord), including in LAN-only mode (spec 6.4).
        o.lan_only();
        assert_eq!(status(&o.core, B), KeepStatus::LanOnly);
        let fx = share_record(&o.core, B);
        assert_eq!(fx.len(), 1);
        let Effect::Net(net::Out::KeepRecord { board, bytes }) = &fx[0] else {
            panic!("expected KeepRecord, got {fx:?}");
        };
        assert_eq!(board, B);
        assert_eq!(wire::decode::<SignedKeep>(bytes).unwrap(), rec);

        // Accepted carries payload.name.
        o.core.settings.set("syncConnection", Value::Text("internet".into())).unwrap();
        let payload = Payload { node: pk(10), name: "Ana".into(), doc: b"upd".to_vec() };
        let e = entry::seal_entry(&keep, KIND_UPDATE, 1, 0, &o.key(1), &payload, &sk(10)).unwrap();
        let res = give_entry(&mut o, &rec, 2, e);
        assert_eq!(res.accepted.len(), 1);
        assert_eq!((res.accepted[0].author.as_str(), res.accepted[0].name.as_str()), (id(10).as_str(), "Ana"));

        // blobs() emits KeepBlobs without running tick().
        o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false });
        let hash = add_image(&mut o);
        sync::note_pending_upload(&mut o.core, B, &hash);
        assert_eq!(uploads(&blobs(&mut o.core, B)), vec![hash]);
        assert!(uploads(&blobs(&mut o.core, B)).is_empty(), "deduplicated on repeat call");

        // forget() clears persisted file and in-memory state.
        assert!(o.store.read(&format!("keep/{B}.json")).is_some());
        forget(&mut o.core, B);
        assert!(!is_kept(&o.core, B));
        assert_eq!(keep_id(&o.core, B), None);
        assert!(share_record(&o.core, B).is_empty());
        assert!(o.store.read(&format!("keep/{B}.json")).is_none());
        assert!(!o.core.keep.run.contains_key(B));
    }

    // R3-1
    #[test]
    fn manager_cannot_hijack_or_found_unanchored_keep_record() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor), ("Minh Le", 11, Role::Editor)]);
        access::set_role(&mut o.core, B, "minh@example.com", Role::Manager).unwrap();
        let (rec1, _) = keep_on(&mut o);
        let salt = keys::keep_salt(B);

        // 1a: a manager cannot found a copy on an unanchored member (trusted == None).
        let by_manager = first_record(&sk(11), B, vec![pk(11)], &[pk(8), pk(11)]);
        let mut d = Node::new(8);
        d.give(&o.id(), &o.access());
        d.peer(&by_manager);
        assert!(!is_kept(&d.core, B), "manager-founded copy must never be adopted");

        // 1b: a manager cannot forge rev 999 with founder = owner and owners = [manager].
        let forge = |founder: [u8; 32], owners: Vec<[u8; 32]>, off: bool| {
            let keep = keys::keep_id(&salt, &founder);
            let bck = keys::random32();
            let acl = Acl {
                nodes: vec![
                    NodeEntry { key: pk(8), write: true, comment: false, expires_ms: None, wrap: keys::seal(&pk(8), &keep, 1, &bck).unwrap() },
                    NodeEntry { key: pk(11), write: true, comment: false, expires_ms: None, wrap: keys::seal(&pk(11), &keep, 1, &bck).unwrap() },
                ],
                links: vec![],
                prev_keys: keys::prev_keys_seal(&bck, &keep, 1, &[]),
                seal_vv: keys::seal_vv(&bck, &keep, 1, &[]),
            };
            let head = Head {
                v: 1, keep_id: keep, salt, founder, rev: 999, access_rev: 1, epoch: 1, signer: pk(11),
                signers: vec![pk(7), pk(11)], owners,
                keeper: KeeperAddr { node: pk(KEEPER), relay: "https://relay.test".into() },
                acl_hash: [0; 32], off, moved: None,
            };
            record::sign(&head, &acl, &sk(11)).unwrap()
        };
        d.peer(&forge(pk(7), vec![pk(11)], false));
        assert!(!is_kept(&d.core, B), "forged owners=[manager] must be rejected");
        d.peer(&forge(pk(7), vec![pk(7)], true));
        assert!(!is_kept(&d.core, B), "manager-signed off record must be rejected");

        // 1c: an unanchored rev >= 2 signed by a manager with valid owners must verify the chain from rev 1.
        let keep = head(&rec1).keep_id;
        let legit_rev2 = signed_next(&rec1, &sk(11), |_, _| {});
        let forged_rev999 = forge(pk(7), vec![pk(7)], false);
        let mut d2 = Node::new(8);
        d2.give(&o.id(), &o.access());
        open(&mut d2.core, B, Some(keep), None);
        let fx = d2.frame(FromKeeper::Opened { keep, record: forged_rev999, state: kstate(1, 1) }).effects;
        assert!(!is_kept(&d2.core, B), "unanchored manager record must not be trusted without heads");
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Heads { from_rev: 1, .. })), "{fx:?}");
        // Only rev 1 is on the chain: forged rev 999 is not trusted.
        d2.frame(FromKeeper::Heads { keep, heads: vec![(rec1.head.clone(), rec1.sig)] });
        assert!(!is_kept(&d2.core, B));
        // A legitimate manager rev 2 chained from owner-signed rev 1 IS trusted once heads arrive.
        d2.frame(FromKeeper::Record { keep, record: legit_rev2.clone() });
        assert!(!is_kept(&d2.core, B));
        d2.frame(FromKeeper::Heads { keep, heads: vec![(rec1.head.clone(), rec1.sig), (legit_rev2.head.clone(), legit_rev2.sig)] });
        assert_eq!(d2.st().rev, 2);

        // 1d: in other_copy, a manager-signed record for a smaller owner-founded keep_id cannot hijack or wipe cur.
        let recovery = loop {
            let fx = access::create_recovery(&mut o.core, B).unwrap();
            let text = fx.iter().find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()),
                _ => None,
            }).unwrap();
            let rk = SigningKey::from_bytes(&access::parse_recovery(&text).unwrap().1);
            if keys::keep_id(&salt, &rk.verifying_key().to_bytes()) < keep {
                break rk;
            }
        };
        let fake_smaller = forge(recovery.verifying_key().to_bytes(), vec![recovery.verifying_key().to_bytes()], false);
        let fx = o.peer(&fake_smaller).effects;
        assert_eq!(keep_id(&o.core, B), Some(keep), "owner must not adopt manager-signed other_copy");
        assert!(puts(&fx).is_empty(), "owner must not send off+moved on forged other_copy: {fx:?}");
    }

    // R3-2
    #[test]
    fn reseal_after_keeper_down_waits_for_fresh_opened_head_seq() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        let _ = keep_on(&mut o);
        let (tag, _, rec2, _) = puts(&join(&mut o, &link, 9)).remove(0);
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        let keep = head(&rec2).keep_id;
        let bck = o.key(1);
        o.frame(FromKeeper::Opened { keep, record: rec2.clone(), state: kstate(5, 1) });
        give_entry(&mut o, &rec2, 5, entry_by(&sk(10), &rec2, 1, &bck, b"e5".to_vec()));
        assert_eq!(o.st().after, 5);

        // Connection drops; while offline, another editor appends 6 and 7, and owner removes guest 9.
        on_net(&mut o.core, net::In::KeeperDown { board: B.into() });
        assert!(puts(&access::remove_guest(&mut o.core, B, &id(9)).unwrap()).is_empty());
        assert_eq!(status(&o.core, B), KeepStatus::Pending);

        // KeeperUp arrives before Opened: must NOT re-seal using stale head_seq = 5!
        let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        assert!(puts(&fx).is_empty(), "must wait for fresh Opened state before re-sealing: {fx:?}");

        // Opened reports head_seq = 7: still must wait for entries 6 and 7.
        let fx = o.frame(FromKeeper::Opened { keep, record: rec2.clone(), state: kstate(7, 1) }).effects;
        assert!(puts(&fx).is_empty(), "head_seq is 7, after is 5: {fx:?}");
        give_entry(&mut o, &rec2, 6, entry_by(&sk(10), &rec2, 1, &bck, b"e6".to_vec()));
        let res = give_entry(&mut o, &rec2, 7, entry_by(&sk(10), &rec2, 1, &bck, b"e7".to_vec()));
        let (tag, _, rec3, snap) = puts(&res.effects).remove(0);
        assert_eq!((head(&rec3).epoch, snap.unwrap().covers), (2, 7));
        o.frame(FromKeeper::Ack { tag, seq: 7, state: kstate(7, 7) });

        // Already caught up on reconnect: KeeperUp waits, then Opened immediately sends the pending re-seal.
        on_net(&mut o.core, net::In::KeeperDown { board: B.into() });
        access::set_role(&mut o.core, B, "ana@example.com", Role::Viewer).unwrap();
        assert!(puts(&on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects).is_empty());
        let fx = o.frame(FromKeeper::Opened { keep, record: rec3, state: kstate(7, 7) }).effects;
        let (_, _, rec4, snap) = puts(&fx).remove(0);
        assert_eq!((head(&rec4).epoch, snap.unwrap().covers), (3, 7));
    }

    /// `PutV2` frames: (tag, record, board snapshot, comments snapshot).
    fn put_v2s(fx: &[Effect]) -> Vec<(u32, SignedKeep, Option<Entry>, Option<Entry>)> {
        sent(fx).into_iter().filter_map(|m| match m {
            ToKeeper::PutV2 { tag, record, snapshot, comment_snapshot, .. } => Some((tag, record, snapshot, comment_snapshot)),
            _ => None,
        }).collect()
    }

    /// Keeping on with a keeper that takes comments, opened and caught up, and one board comment.
    fn kept_with_comments(o: &mut Node) -> SignedKeep {
        let (rec, _) = keep_on(o);
        o.frame(FromKeeper::Hello { v: 1, caps: vec![ref_keep::cap_keep_comments()], limits: wire::Limits::default() });
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(1, 1) });
        let fx = o.core.dispatch(
            crate::Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("Note".into())),
            &Default::default(),
        );
        let (tag, entry) = appends(&fx).remove(0);
        assert_eq!(entry.kind, KIND_COMMENT_UPDATE, "a comment goes to the keeper at once");
        o.frame(FromKeeper::Ack { tag, seq: 2, state: kstate(2, 1) });
        rec
    }

    #[test]
    fn a_password_on_a_kept_link_rotates_its_entry_and_reseals_the_board_and_comments() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        let rec = kept_with_comments(&mut o);
        let old_key = keys::link_key(B, &link.0, &link.1).verifying_key().to_bytes();
        assert!(acl(&rec).link(&old_key).is_some());
        let fx = access::set_link_password(&mut o.core, B, &link.0, Some("hunter2")).unwrap();
        let (_, rec2, snap, csnap) = put_v2s(&fx).remove(0);
        let (h2, a2) = record::verify(&rec2).unwrap();
        assert_eq!(h2.epoch, 2, "the old link key lost its place: re-seal");
        assert!(a2.link(&old_key).is_none(), "the bare URL copied before the password opens nothing");
        let auth = access::derive_link_auth(B, &link.0, &link.1, "hunter2");
        let new_key = keys::link_key(B, &link.0, &auth).verifying_key().to_bytes();
        let entry = a2.link(&new_key).expect("the password link is listed under its new key");
        let secret_hash = access::sha256_hex(&auth);
        assert_eq!(entry.id_hash, keys::link_id_hash_with_secret(&h2.salt, &link.0, &secret_hash));
        assert_eq!((snap.unwrap().kind, csnap.unwrap().kind), (KIND_SNAPSHOT, KIND_COMMENT_SNAPSHOT));
    }

    #[test]
    fn demotion_and_expiry_narrow_the_keep_record_and_reseal() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Editor)]);
        let ana = sk(10).verifying_key().to_bytes();
        let rec = kept_with_comments(&mut o);
        assert!(acl(&rec).node(&ana).is_some_and(|n| n.write));
        let keep = head(&rec).keep_id;
        let mut seq = 2;
        let mut step = |o: &mut Node, fx: Vec<Effect>| {
            let (tag, rec, _, _) = put_v2s(&fx).remove(0);
            seq += 1;
            o.frame(FromKeeper::Ack { tag, seq, state: kstate(seq, seq) });
            o.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(seq, seq) });
            record::verify(&rec).unwrap()
        };
        // Editor -> Commenter: comments only, under a new epoch.
        let fx = access::set_role(&mut o.core, B, "ana@example.com", Role::Commenter).unwrap();
        let (h, a) = step(&mut o, fx);
        let n = a.node(&ana).unwrap();
        assert_eq!((h.epoch, n.write, n.comment), (2, false, true));
        // Commenter -> Viewer: no comment right, new epoch again.
        let fx = access::set_role(&mut o.core, B, "ana@example.com", Role::Viewer).unwrap();
        let (h, a) = step(&mut o, fx);
        let n = a.node(&ana).unwrap();
        assert_eq!((h.epoch, n.write, n.comment), (3, false, false));
        // An expiry is listed for the keeper; once it passes, the device leaves the record (new epoch).
        let until = o.clock.get() + 60_000;
        let fx = access::set_member_expiry(&mut o.core, B, "ana@example.com", Some(until)).unwrap();
        let (h, a) = step(&mut o, fx);
        assert_eq!((h.epoch, a.node(&ana).unwrap().expires_ms), (3, Some(until)));
        o.wait(60_001);
        let fx = tick(&mut o.core);
        let (h, a) = step(&mut o, fx);
        assert!(a.node(&ana).is_none());
        assert_eq!(h.epoch, 4);
    }

    #[test]
    fn kept_comment_entries_import_into_the_comments_document_and_a_viewer_s_are_dropped() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Commenter), ("Minh Le", 11, Role::Viewer)]);
        let rec = kept_with_comments(&mut o);
        let bck = o.key(1);
        let comments = o.core.comments.as_ref().unwrap().snapshot().unwrap();
        let rev = o.access().body.rev;
        // Each author writes a signed comment on its own copy of the comments document.
        let write = |seed: u8, text: &str| {
            let mut doc = crate::comments_doc::CommentsDoc::from_snapshot(&comments, Some(B), None).unwrap();
            let signer = std::sync::Arc::new(crate::op_sign::SigningKeySigner::new(sk(seed), rev));
            let key = signer.author_key_hex().to_owned();
            doc.set_signer(Some(signer));
            let before = doc.version();
            let entry: crate::comments_doc::StoredEntry = serde_json::from_value(serde_json::json!({
                "id": format!("c-{seed}"), "author": "x", "authorId": format!("node:{key}"), "author_id": format!("node:{key}"),
                "signer": key, "text": text, "color": [0, 0, 0, 255], "label": "", "resolved": false, "at_ms": 1u64,
            })).unwrap();
            doc.put_entry(crate::comments_doc::BOARD_TARGET, &entry).unwrap();
            let payload = Payload { node: sk(seed).verifying_key().to_bytes(), name: "x".into(), doc: doc.updates_since(&before).unwrap() };
            entry::seal_entry(&head(&rec).keep_id, KIND_COMMENT_UPDATE, 1, 0, &bck, &payload, &sk(seed)).unwrap()
        };
        let (ana, minh) = (write(10, "From Ana"), write(11, "From Minh"));
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(4, 1) });
        give_entry(&mut o, &rec, 3, ana);
        give_entry(&mut o, &rec, 4, minh);
        let thread = o.core.comments.as_ref().unwrap().effective_thread(crate::comments_doc::BOARD_TARGET, "");
        let texts: Vec<&str> = thread.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["From Ana", "Note"], "the viewer's entry is dropped");
        assert_eq!(o.st().after, 3, "a dropped entry moves the cursor no more than a dropped board entry does");
    }

    #[test]
    fn a_kept_comment_entry_ahead_of_its_history_is_held_and_the_saved_cursor_waits_for_it() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Commenter)]);
        let rec = kept_with_comments(&mut o);
        let bck = o.key(1);
        let comments = o.core.comments.as_ref().unwrap().snapshot().unwrap();
        let signer = std::sync::Arc::new(crate::op_sign::SigningKeySigner::new(sk(10), o.access().body.rev));
        let key = signer.author_key_hex().to_owned();
        let mut doc = crate::comments_doc::CommentsDoc::from_snapshot(&comments, Some(B), None).unwrap();
        doc.set_signer(Some(signer));
        // Ana's two comments, the second written on top of the first; the keeper stores them the other way round.
        let mut write = |id: &str, text: &str| {
            let before = doc.version();
            let entry: crate::comments_doc::StoredEntry = serde_json::from_value(serde_json::json!({
                "id": id, "author": "x", "authorId": format!("node:{key}"), "author_id": format!("node:{key}"),
                "signer": key, "text": text, "color": [0, 0, 0, 255], "label": "", "resolved": false, "at_ms": 1u64,
            })).unwrap();
            doc.put_entry(crate::comments_doc::BOARD_TARGET, &entry).unwrap();
            let payload = Payload { node: sk(10).verifying_key().to_bytes(), name: "x".into(), doc: doc.updates_since(&before).unwrap() };
            entry::seal_entry(&head(&rec).keep_id, KIND_COMMENT_UPDATE, 1, 0, &bck, &payload, &sk(10)).unwrap()
        };
        let (first, second) = (write("c-1", "First"), write("c-2", "Second"));
        let texts = |o: &Node| {
            let mut t: Vec<String> = o.core.comments.as_ref().unwrap()
                .effective_thread(crate::comments_doc::BOARD_TARGET, "").entries.into_iter().map(|e| e.text).collect();
            t.sort();
            t
        };
        let saved = |o: &Node| AllState::load(&o.store).boards[B].after;
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(4, 1) });
        give_entry(&mut o, &rec, 3, second);
        assert_eq!(texts(&o), ["Note"], "held, not shown and not dropped");
        assert_eq!(saved(&o), 2, "a restart fetches the held entry again");
        give_entry(&mut o, &rec, 4, first);
        assert_eq!(texts(&o), ["First", "Note", "Second"]);
        assert_eq!(saved(&o), 4);
        assert!(!o.core.sync.held_kept_comments.contains_key(B));
    }

    #[test]
    fn held_keeper_comment_blocks_in_memory_after_reseal_and_survives_p2p_eviction() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Commenter), ("Minh Le", 11, Role::Viewer)]);
        let rec = kept_with_comments(&mut o);
        let bck = o.key(1);
        let comments = o.core.comments.as_ref().unwrap().snapshot().unwrap();
        let signer = std::sync::Arc::new(crate::op_sign::SigningKeySigner::new(sk(10), o.access().body.rev));
        let key = signer.author_key_hex().to_owned();
        let mut doc = crate::comments_doc::CommentsDoc::from_snapshot(&comments, Some(B), None).unwrap();
        doc.set_signer(Some(signer));
        let mut make_delta = |id: &str, text: &str| {
            let before = doc.version();
            let entry: crate::comments_doc::StoredEntry = serde_json::from_value(serde_json::json!({
                "id": id, "author": "x", "authorId": format!("node:{key}"), "author_id": format!("node:{key}"),
                "signer": key, "text": text, "color": [0, 0, 0, 255], "label": "", "resolved": false, "at_ms": 1u64,
            })).unwrap();
            doc.put_entry(crate::comments_doc::BOARD_TARGET, &entry).unwrap();
            doc.updates_since(&before).unwrap()
        };
        let first_delta = make_delta("c-1", "First");
        let second_delta = make_delta("c-2", "Second");
        let seal_comment = |delta: Vec<u8>| {
            let payload = Payload { node: sk(10).verifying_key().to_bytes(), name: "x".into(), doc: delta };
            entry::seal_entry(&head(&rec).keep_id, KIND_COMMENT_UPDATE, 1, 0, &bck, &payload, &sk(10)).unwrap()
        };
        let saved = |o: &Node| AllState::load(&o.store).boards[B].after;

        // Keeper reports head_seq = 3 and delivers seq 3 (`second`) before its parent `first`.
        o.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(3, 1) });
        give_entry(&mut o, &rec, 3, seal_comment(second_delta));
        assert_eq!(o.st().after, 2, "in-memory st.after must not advance past held comment seq 3");
        assert_eq!(saved(&o), 2, "on-disk cursor stays below seq 3");

        // Owner removes Minh: re-seal must wait because seq 3 is still held (no Put/PutV2 that would prune seq 3).
        let fx = access::remove(&mut o.core, B, "minh@example.com").unwrap();
        assert!(put_v2s(&fx).is_empty() && puts(&fx).is_empty(), "re-seal must not run while comment seq 3 is held: {fx:?}");
        assert!(o.st().reseal);

        // Flood P2P held_comments beyond its count cap: keeper's seq 3 in held_kept_comments is never evicted.
        let p2p_deltas: Vec<Vec<u8>> = (3..=8).map(|i| make_delta(&format!("p-{i}"), &format!("P2P {i}"))).collect();
        sync::with_held_caps(2, 8 * 1024 * 1024, || {
            for delta in &p2p_deltas {
                let (imp, _) = sync::import_comments_or_hold(&mut o.core, B, &id(10), delta, None);
                assert_eq!(imp, sync::Imported::Held);
            }
        });
        assert_eq!(o.core.sync.held_kept_comments[B].len(), 1, "P2P flood must not evict keeper entry");
        save(&o.core, B);
        assert_eq!(saved(&o), 2, "saved cursor stays pinned below seq 3");
        let reopen = open(&mut o.core, B, None, None);
        assert_eq!(opens(&reopen)[0].2, 2, "reopen asks keeper starting after 2");

        // Now `first` arrives over P2P: seq 3 replays, st.after advances to 3, and the waiting re-seal fires with both comments.
        let (imp, fx) = sync::import_comments_or_hold(&mut o.core, B, &id(10), &first_delta, None);
        assert_eq!(imp, sync::Imported::Done);
        assert!(!o.core.sync.held_kept_comments.contains_key(B));
        assert_eq!(o.st().after, 3);
        assert_eq!(saved(&o), 3);
        let (_, _, snap, csnap) = put_v2s(&fx).remove(0);
        assert_eq!((snap.unwrap().covers, csnap.unwrap().covers), (3, 3));
        let mut texts: Vec<String> = o.core.comments.as_ref().unwrap()
            .effective_thread(crate::comments_doc::BOARD_TARGET, "").entries.into_iter().map(|e| e.text).collect();
        texts.sort();
        assert!(texts.contains(&"First".to_owned()) && texts.contains(&"Second".to_owned()), "{texts:?}");
    }

    #[test]
    fn demotion_to_viewer_keeps_clean_comments_and_rewinds_keeper_when_discarding_unsent() {
        let mut o = owner_with(&[("Ana Nguyen", 10, Role::Commenter)]);
        let rec = kept_with_comments(&mut o);
        let keep = head(&rec).keep_id;
        let bck = o.key(1);
        let comments_snap = o.core.comments.as_ref().unwrap().snapshot().unwrap();
        let comment_entry = {
            let payload = Payload { node: pk(7), name: "Owner".into(), doc: comments_snap };
            entry::seal_entry(&keep, KIND_COMMENT_SNAPSHOT, 1, 2, &bck, &payload, &sk(7)).unwrap()
        };

        let setup_commenter = |o: &Node| {
            let mut c = Node::new(10);
            c.give(&o.id(), &o.access());
            c.core.board_id = Some(B.into());
            c.core.board = Some(crate::doc::Board::from_snapshot(&o.core.board.as_ref().unwrap().snapshot().unwrap(), 10).unwrap());
            c.core.comments = Some(crate::comments_doc::CommentsDoc::new(B, None).unwrap());
            c.peer(&rec);
            c.frame(FromKeeper::Hello { v: 1, caps: vec![ref_keep::cap_keep_comments()], limits: wire::Limits::default() });
            c.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(2, 1) });
            give_entry(&mut c, &rec, 2, comment_entry.clone());
            assert_eq!(c.st().after, 2);
            assert!(!sync::unsent_comments_any(&c.core, B));
            c
        };

        // Case 1: Clean comments.loro (zero unsent comments) — demotion to Viewer keeps kept comments intact.
        let mut clean = setup_commenter(&o);
        access::set_role(&mut o.core, B, "ana@example.com", Role::Viewer).unwrap();
        let demote_msg = serde_json::to_vec(&serde_json::json!({ "record": o.access() })).unwrap();
        let fx = access::on_message(&mut clean.core, B, &o.id(), &demote_msg).unwrap();
        assert!(!fx.iter().any(|e| matches!(e, Effect::Notice(_))), "clean demotion shows no discard notice: {fx:?}");
        let entries = &clean.core.comments.as_ref().unwrap().effective_thread(crate::comments_doc::BOARD_TARGET, "").entries;
        assert_eq!(entries.len(), 1, "clean kept comment must survive demotion without P2P peers");
        assert_eq!(entries[0].text, "Note");

        // Case 2: Unsent offline comment — demotion discards local comments AND rewinds + reopens keeper at after=0.
        let mut o2 = owner_with(&[("Ana Nguyen", 10, Role::Commenter)]);
        let rec2 = kept_with_comments(&mut o2);
        let keep2 = head(&rec2).keep_id;
        let bck2 = o2.key(1);
        let csnap2 = {
            let payload = Payload { node: pk(7), name: "Owner".into(), doc: o2.core.comments.as_ref().unwrap().snapshot().unwrap() };
            entry::seal_entry(&keep2, KIND_COMMENT_SNAPSHOT, 1, 2, &bck2, &payload, &sk(7)).unwrap()
        };
        let mut dirty = Node::new(10);
        dirty.give(&o2.id(), &o2.access());
        dirty.core.board_id = Some(B.into());
        dirty.core.board = Some(crate::doc::Board::from_snapshot(&o2.core.board.as_ref().unwrap().snapshot().unwrap(), 10).unwrap());
        dirty.core.comments = Some(crate::comments_doc::CommentsDoc::new(B, None).unwrap());
        dirty.peer(&rec2);
        dirty.frame(FromKeeper::Hello { v: 1, caps: vec![ref_keep::cap_keep_comments()], limits: wire::Limits::default() });
        dirty.frame(FromKeeper::Opened { keep: keep2, record: rec2.clone(), state: kstate(2, 1) });
        give_entry(&mut dirty, &rec2, 2, csnap2);
        dirty.core.dispatch(
            crate::Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("Unsent".into())),
            &Default::default(),
        );
        assert!(sync::unsent_comments_any(&dirty.core, B));
        access::set_role(&mut o2.core, B, "ana@example.com", Role::Viewer).unwrap();
        let demote_msg2 = serde_json::to_vec(&serde_json::json!({ "record": o2.access() })).unwrap();
        let fx = access::on_message(&mut dirty.core, B, &o2.id(), &demote_msg2).unwrap();
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))), "unsent discard raises notice: {fx:?}");
        assert_eq!(dirty.st().after, 0, "keeper cursor must rewind to 0");
        assert_eq!(AllState::load(&dirty.store).boards[B].after, 0, "persisted cursor must rewind to 0");
        assert!(opens(&fx).iter().any(|(k, _, after)| *k == keep2 && *after == 0), "must reopen keeper at after=0: {fx:?}");
    }

    // R3-3
    #[test]
    fn approval_and_max_uses_links_are_stale_and_cannot_write() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor), ("Minh Le", 11, Role::Editor)]);
        access::set_role(&mut o.core, B, "minh@example.com", Role::Manager).unwrap();
        let approval_link = new_link(&mut o, Role::Editor, true);
        let max_link = new_link(&mut o, Role::Editor, false);
        // Set max_uses = Some(1) on `max_link` in a valid owner-signed access record.
        let mut body = o.access().body;
        body.rev += 1;
        body.signer = o.id();
        body.links.iter_mut().find(|l| l.id == max_link.0).unwrap().max_uses = Some(1);
        let mut to_sign = b"miref-board-access-v1\0".to_vec();
        to_sign.extend(serde_json::to_vec(&body).unwrap());
        let with_max = SignedAccess { signature: o.core.device.sign(&to_sign), body };
        o.give(&o.id(), &with_max);

        let (rec1, _) = keep_on(&mut o);
        let salt = keys::keep_salt(B);
        let keep = head(&rec1).keep_id;
        let bck = o.key(1);
        let mk_entry = |(id, secret): &(String, String)| {
            let lk = keys::link_key(B, id, secret).verifying_key().to_bytes();
            LinkEntry {
                key: lk,
                id_hash: keys::link_id_hash(&salt, id),
                write: true,
                comment: false,
                expires_ms: None,
                wrap: keys::seal(&lk, &keep, 1, &bck).unwrap(),
            }
        };
        let app_entry = mk_entry(&approval_link);
        let max_entry = mk_entry(&max_link);

        for bad_entry in [app_entry, max_entry] {
            let rogue = signed_next(&rec1, &sk(11), |_, a| a.links.push(bad_entry.clone()));
            let mut d = Node::new(8);
            d.copy_of(&o);
            d.give(&o.id(), &with_max);
            d.peer(&rec1);
            d.peer(&rogue);
            assert!(!may_write(&d.core, B, &bad_entry.key), "approval/max_uses link must not write");
            assert_eq!(status(&d.core, B), KeepStatus::Pending, "record listing approval/max_uses link is stale");
            d.edit("blocked");
            assert!(appends(&d.ticks(500)).is_empty(), "must not upload under stale record");
        }
    }

    // R3-4
    #[test]
    fn access_change_during_turn_on_is_reconciled_after_ack() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        join(&mut o, &link, 9);
        let fx = turn_on(&mut o.core, B).unwrap();
        let (tag, keep, rec1, _) = puts(&fx).remove(0);
        assert!(o.st().turning_on);

        // Remove guest 9 while record 1 is still in flight.
        assert!(puts(&access::remove_guest(&mut o.core, B, &id(9)).unwrap()).is_empty());

        // Ack for record 1 arrives: must reconcile (re-seal out guest 9) without needing another access change.
        let mut fx = o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) }).effects;
        fx.extend(o.frame(FromKeeper::Opened { keep, record: rec1, state: kstate(1, 1) }).effects);
        fx.extend(tick(&mut o.core));
        let (_, _, rec2, snap) = puts(&fx).into_iter().next().expect("reconcile Put after turn_on Ack");
        assert_eq!(head(&rec2).epoch, 2);
        assert!(acl(&rec2).node(&pk(9)).is_none());
        assert!(snap.is_some());
    }

    // R3-6
    #[test]
    fn blobs_frame_emits_keep_blobs_and_delayed_trust_asks_blobs() {
        let mut o = owner_with(&[("Ana Nguyen", 11, Role::Editor), ("Minh Le", 12, Role::Editor)]);
        let rev1 = o.access();
        access::set_role(&mut o.core, B, "ana@example.com", Role::Manager).unwrap();
        let rev2 = o.access();
        let (rec1, _) = keep_on(&mut o);
        let keep = head(&rec1).keep_id;

        // Part A: FromKeeper::Blobs { more: false } emits Out::KeepBlobs immediately (no tick needed).
        let hash = add_image(&mut o);
        sync::note_pending_upload(&mut o.core, B, &hash);
        assert!(uploads(&o.frame(FromKeeper::Blobs { keep, ids: vec![], more: true }).effects).is_empty());
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false }).effects;
        assert_eq!(uploads(&fx), vec![hash]);

        // Part B: record in Opened is held (Rule 4); later trust() must send ToKeeper::Blobs.
        let mut m = Node::new(12);
        m.give(&o.id(), &rev1);
        open(&mut m.core, B, Some(keep), None);
        let by_mgr = signed_next(&rec1, &sk(11), |_, _| {});
        let fx = m.frame(FromKeeper::Opened { keep, record: by_mgr.clone(), state: kstate(1, 1) }).effects;
        assert!(!sent(&fx).iter().any(|m| matches!(m, ToKeeper::Blobs { .. })));
        m.give(&o.id(), &rev2);
        let mut fx = reconcile(&mut m.core, B);
        // After rev2 arrives, unanchored manager record asks Heads; once Heads trusts it, Blobs must be sent.
        fx.extend(m.frame(FromKeeper::Heads {
            keep,
            heads: vec![(rec1.head.clone(), rec1.sig), (by_mgr.head.clone(), by_mgr.sig)],
        }).effects);
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Blobs { keep: k } if *k == keep)), "{fx:?}");
    }

    // R3-7
    #[test]
    fn link_guest_follows_moved_off_record_at_rev_2_despite_refused_turned_off() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let (big, _) = keep_on(&mut o);
        let big_id = head(&big).keep_id;
        let small_id = [0x00; 16];
        let off = signed_next(&big, &sk(7), |h, _| {
            h.off = true;
            h.moved = Some(small_id);
        });

        let mut g = Node::new(9);
        open(&mut g.core, B, Some(big_id), None);
        let fx = g.frame(FromKeeper::Record { keep: big_id, record: off.clone() }).effects;
        assert!(sent(&fx).iter().any(|m| matches!(m, ToKeeper::Heads { keep, from_rev: 1 } if *keep == big_id)));
        // Keeper immediately follows with Refused(REASON_TURNED_OFF): must wait for Heads!
        let fx = g.frame(FromKeeper::Refused { keep: big_id, why: wire::REASON_TURNED_OFF }).effects;
        assert!(!closes(&fx), "must not close before Heads arrives: {fx:?}");
        assert_ne!(status(&g.core, B), KeepStatus::Problem(wire::REASON_TURNED_OFF));

        let fx = g.frame(FromKeeper::Heads {
            keep: big_id,
            heads: vec![(big.head.clone(), big.sig), (off.head.clone(), off.sig)],
        }).effects;
        assert!(closes(&fx));
        assert_eq!(opens(&fx).pop().unwrap().0, small_id);
    }

    // R3-9
    #[test]
    fn turn_on_shares_only_after_ack_and_turn_off_retries_until_ack() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let has_share = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepRecord { .. })));

        let fx = turn_on(&mut o.core, B).unwrap();
        assert!(!has_share(&fx), "turn_on must not share Ctrl::Keep before Ack");
        assert!(share_record(&o.core, B).is_empty(), "share_record must stay empty while turning_on");
        let (tag, _, _, _) = puts(&fx).remove(0);
        let fx = o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) }).effects;
        assert!(has_share(&fx), "on_ack must share record 1 with peers: {fx:?}");

        // turn_off retains the signed off record until Ack and resends on KeeperUp / timeout.
        let fx = turn_off(&mut o.core, B).unwrap();
        assert_eq!(puts(&fx).len(), 1);
        assert!(!is_kept(&o.core, B));
        assert_eq!(status(&o.core, B), KeepStatus::Off);
        assert!(o.store.read(&format!("keep/{B}.json")).is_some(), "retained until Ack");

        let mut again = Node::with_store(7, o.store.clone());
        assert_eq!(record_keeper(&again.core), keeper(&o.core).map(str::to_owned));
        again.copy_of(&o);
        let fx = sync::host(&mut again.core, B);
        assert_eq!(opens(&fx).len(), 1, "{fx:?}");
        let fx = on_net(&mut again.core, net::In::KeeperUp { board: B.into() }).effects;
        assert!(head(&puts(&fx)[0].2).off, "restart must resend the pending off Put");

        on_net(&mut o.core, net::In::KeeperDown { board: B.into() });
        let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        let (tag, _, off, _) = puts(&fx).into_iter().next().expect("KeeperUp must resend off Put");
        assert!(head(&off).off);
        let fx = o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) }).effects;
        assert!(closes(&fx));
        assert!(has_share(&fx));
        assert!(o.store.read(&format!("keep/{B}.json")).is_none(), "cleared after Ack");
    }

    // ---------- accounts (K13, spec 14.4) ----------

    fn hello(n: &mut Node, account: u8) -> Outcome {
        n.frame(FromKeeper::Hello { v: 1, caps: vec![], limits: wire::Limits { account, ..Default::default() } })
    }
    fn accounts(fx: &[Effect]) -> Vec<String> {
        sent(fx).into_iter().filter_map(|m| match m { ToKeeper::Account { token } => Some(token), _ => None }).collect()
    }
    fn asks_token(fx: &[Effect]) -> bool {
        fx.iter().any(|e| matches!(e, Effect::Auth(crate::auth::Out::Token { .. })))
    }
    fn signed_in(n: &mut Node, token: Option<&str>) {
        n.core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        n.core.access.token = token.map(str::to_owned);
    }

    #[test]
    fn an_owner_device_sends_its_account_before_record_one_and_after_a_reconnect() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        signed_in(&mut o, Some("tok-1"));
        hello(&mut o, wire::ACCOUNT_NEEDED);
        let fx = turn_on(&mut o.core, B).unwrap();
        let msgs = sent(&fx);
        assert!(matches!(&msgs[..], [ToKeeper::Account { token }, ToKeeper::Put { .. }] if token == "tok-1"));
        // The connection dropped before the answer: the account goes again before record 1.
        on_net(&mut o.core, net::In::KeeperDown { board: B.into() });
        let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        assert!(matches!(&sent(&fx)[..], [ToKeeper::Account { .. }, ToKeeper::Put { .. }]));
        let tag = puts(&fx)[0].0;
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        assert!(is_kept(&o.core, B));
        // Kept board, new connection: the account goes once on the keeper's Hello.
        on_net(&mut o.core, net::In::KeeperDown { board: B.into() });
        on_net(&mut o.core, net::In::KeeperUp { board: B.into() });
        assert_eq!(accounts(&hello(&mut o, wire::ACCOUNT_NEEDED).effects), vec!["tok-1".to_string()]);
        assert!(accounts(&o.ticks(500)).is_empty());
    }

    #[test]
    fn guests_and_other_members_never_send_a_token() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let edit = new_link(&mut o, Role::Editor, false);
        let (rec, _) = keep_on(&mut o);
        let keep = head(&rec).keep_id;
        let mut member = Node::new(8);
        member.give(&o.id(), &o.access());
        member.copy_of(&o);
        member.peer(&rec);
        let mut guest = Node::new(9);
        guest.grant(&o.id(), &edit);
        guest.core.board_id = Some(B.into());
        open(&mut guest.core, B, Some(keep), None);
        for n in [&mut member, &mut guest] {
            signed_in(n, Some("tok"));
            let mut fx = on_net(&mut n.core, net::In::KeeperUp { board: B.into() }).effects;
            fx.extend(hello(n, wire::ACCOUNT_NEEDED).effects);
            fx.extend(n.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) }).effects);
            fx.extend(n.ticks(1000));
            assert!(accounts(&fx).is_empty() && !asks_token(&fx));
        }
    }

    #[test]
    fn without_a_token_keeping_waits_for_a_sign_in_and_sends_no_put() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        signed_in(&mut o, None);
        hello(&mut o, wire::ACCOUNT_NEEDED);
        let fx = turn_on(&mut o.core, B).unwrap();
        assert!(puts(&fx).is_empty() && asks_token(&fx), "asks the sign-in flow for a token");
        assert_eq!(status(&o.core, B), KeepStatus::Problem(wire::REASON_SIGN_IN_NEEDED));
        assert!(puts(&o.ticks(500)).is_empty());
        // The token comes: keeping starts again by itself.
        o.core.access.token = Some("tok-1".into());
        let fx = o.ticks(100);
        assert_eq!(accounts(&fx), vec!["tok-1".to_string()]);
        let tag = puts(&fx)[0].0;
        assert_eq!(status(&o.core, B), KeepStatus::TurningOn);
        // The keeper refuses that account: "sign-in needed" again, and no retry with the same token.
        o.frame(FromKeeper::Account { ok: false, why: 0 });
        o.frame(FromKeeper::Nack { tag, why: wire::REASON_SIGN_IN_NEEDED });
        assert_eq!(status(&o.core, B), KeepStatus::Problem(wire::REASON_SIGN_IN_NEEDED));
        assert!(o.st().record.is_none());
        assert!(puts(&o.ticks(1000)).is_empty());
        // A new sign-in gives a new token: one more try.
        o.core.access.token = Some("tok-2".into());
        assert_eq!(accounts(&o.ticks(100)), vec!["tok-2".to_string()]);
    }

    #[test]
    fn a_cold_turn_on_waits_for_the_keepers_hello() {
        let mut o = owner();
        o.core.keep.hello_seen = false;
        shared(&mut o.core, &id(8), Role::Viewer);
        signed_in(&mut o, Some("tok-1"));
        assert!(puts(&turn_on(&mut o.core, B).unwrap()).is_empty());
        assert!(puts(&on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects).is_empty());
        assert!(puts(&o.ticks(500)).is_empty());
        let fx = hello(&mut o, wire::ACCOUNT_NEEDED).effects;
        assert!(matches!(&sent(&fx)[..], [ToKeeper::Account { token }, ToKeeper::Put { .. }] if token == "tok-1"));
    }

    #[test]
    fn a_refused_token_asks_for_one_fresh_token_only() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        signed_in(&mut o, None);
        hello(&mut o, wire::ACCOUNT_NEEDED);
        assert!(asks_token(&turn_on(&mut o.core, B).unwrap()));
        // The answer is a token the keeper refuses: one fresh ask.
        o.core.access.token = Some("tok-old".into());
        let tag = puts(&o.ticks(100))[0].0;
        assert!(asks_token(&o.frame(FromKeeper::Account { ok: false, why: 0 }).effects));
        o.frame(FromKeeper::Nack { tag, why: wire::REASON_SIGN_IN_NEEDED });
        // The fresh one is refused too: no more silent asks.
        o.core.access.token = Some("tok-new".into());
        let tag = puts(&o.ticks(100))[0].0;
        assert!(!asks_token(&o.frame(FromKeeper::Account { ok: false, why: 0 }).effects));
        o.frame(FromKeeper::Nack { tag, why: wire::REASON_SIGN_IN_NEEDED });
        assert!(!asks_token(&o.ticks(1000)));
    }

    #[test]
    fn with_accounts_off_nothing_changes() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Viewer);
        signed_in(&mut o, Some("tok-1"));
        hello(&mut o, wire::ACCOUNT_OFF);
        let fx = turn_on(&mut o.core, B).unwrap();
        assert_eq!(sent(&fx).len(), 1);
        assert_eq!(puts(&fx).len(), 1);
        on_net(&mut o.core, net::In::KeeperUp { board: B.into() });
        let mut fx = hello(&mut o, wire::ACCOUNT_OFF).effects;
        fx.extend(o.ticks(1000));
        assert!(accounts(&fx).is_empty() && !asks_token(&fx));
    }
}
