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
use ref_keep::record::{self, AccountEntry, Acl, Head, KeeperAddr, LinkEntry, NodeEntry, SignedKeep};
use ref_keep::wire::{self, FromKeeper, ToKeeper};
use ref_keep::{blob, keys};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Wait before an `Append` while a live peer is confirmed on the board (spec 8.6).
pub const KEEP_FLUSH_LIVE_MS: u64 = 2_000;
/// Wait before an `Append` while no live peer is confirmed.
pub const KEEP_FLUSH_SOLO_MS: u64 = 200;
/// Wait with no ticket peer answer before probing the keeper (spec 8.6, D8).
pub const KEEP_PROBE_WAIT_MS: u64 = 1_000;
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
/// How long the keeper remembers a board that was turned off: a copy this device opened longer ago and the keeper
/// does not know any more may have been taken down, not lost.
pub const KEEP_OFF_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// A background job with no answer from the keeper for this long ends.
const BACKGROUND_OPEN_MS: u64 = 60_000;
/// The same while images go up (one big image can take long, with no event in between).
const BACKGROUND_UPLOAD_MS: u64 = 30 * 60_000;
/// Room for the entry payload around a snapshot (`ref_keep::entry`).
const SNAPSHOT_OVERHEAD: usize = 1024;

#[cfg(test)]
thread_local! {
    /// Tests lower the catch-up byte cap to cut a catch-up into several imports.
    static CATCH_UP_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_CATCH_UP_BYTES) };
    /// Tests lower the snapshot limit of a background upload.
    static SNAPSHOT_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(ref_keep::MAX_SNAPSHOT_BYTES) };
}

#[cfg(test)]
pub(crate) fn set_snapshot_cap(bytes: usize) {
    cut!();
    SNAPSHOT_CAP.with(|c| c.set(bytes));
}

fn snapshot_cap() -> usize {
    #[cfg(test)]
    return SNAPSHOT_CAP.with(|c| c.get());
    #[cfg(not(test))]
    ref_keep::MAX_SNAPSHOT_BYTES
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
    /// What the keeper said about itself, and card frames: for `devsync`.
    pub account: Vec<FromKeeper>,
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
    /// When the keeper last opened this copy for this device (0: not since this was recorded).
    last_open_ms: u64,
    /// The keeper does not have the copy, and this device was away too long to know why (see [`gone`]).
    gone: bool,
    /// The copy of the previous owner this one replaces, until record 1 is accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    replaces: Option<Box<State>>,
    /// The previous owner's copy this device left: its last known record, until it is seen turned off.
    #[serde(skip_serializing_if = "Option::is_none")]
    leaving: Option<SignedKeep>,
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
    /// Revision of the trusted record on top of which the keeper refused this device's next one.
    refused_on: Option<u64>,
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
    /// That proof was the account's: the device joins, or its own key is not in the record yet.
    by_account: bool,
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
    /// Entries this device cannot check yet because its access record is behind: the lowest seq (pins `st.after`
    /// below it) and the access revision it waits for.
    access_pin: Option<(u64, u64)>,
    /// The copy was opened again from below `access_pin`: the next `Opened` is followed by those entries.
    pin_reopened: bool,
    /// The keeper's newest record of this copy while it is not trusted (signed under an access revision this device
    /// does not have yet). Only ever used to hold entries, never to accept one.
    newer: Option<(Head, Acl)>,
    /// The ID token sent in `Account` on this connection (spec 14.4); cleared when the connection goes.
    account: Option<String>,
    /// The account entry of this keep record was checked, for this key and record revision (see [`account_stale`]).
    account_checked: Option<([u8; 32], u64)>,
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

/// What a background job does with the copy of a board that is not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// Found the online copy (or finish an upload that stopped), with the board's images and comments.
    Upload,
    /// Only open the copy of an already kept board, so the caller can send a record or a card.
    Session,
    /// Open the copy with this keep id for a device that joins the board with the account's key, and bring its content.
    Join([u8; 16]),
}

/// Where the background job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgState {
    /// Waiting for the keeper.
    Opening,
    /// `Job::Upload`: the copy exists, images are going up.
    Uploading,
    /// `Job::Session`, `Job::Join`: the copy is open; end it with [`background_end`].
    Ready,
    /// `Job::Upload`: everything is at the keeper and the copy is closed.
    Done,
    /// Ended early and closed: a reason code of `ref_keep::wire`, or 0 when the keeper was not reached, did not
    /// answer, or the board was opened meanwhile.
    Failed(u8),
}

impl BgState {
    fn over(self) -> bool { matches!(self, BgState::Done | BgState::Failed(_)) }
}

struct Background {
    board: String,
    job: Job,
    state: BgState,
    /// The copy was closed and the transport released.
    ended: bool,
    /// Images of the board on disk (`Job::Upload`).
    images: BTreeSet<String>,
    local_links: BTreeSet<String>,
    /// The copy was open at the keeper before the job: it stays open.
    was_open: bool,
    /// The job started the transport for this board.
    started: bool,
    /// Last sign of life from the keeper.
    since: u64,
}

/// Keeper client state of every board.
#[derive(Default)]
pub struct AllState {
    pub(crate) link_reads: BTreeMap<String, crate::linked_images::carry::KeeperRead>,
    pub(crate) link_attempts: BTreeMap<String, BTreeSet<String>>,
    pub(crate) link_verified: BTreeMap<String, BTreeSet<String>>,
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
    /// The background job for a board that is not open (one at a time), kept after its end until it is read.
    background: Option<Background>,
    /// Why the keeper refused an own copy of a board whose previous owner's copy goes on.
    own_refused: BTreeMap<String, u8>,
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

/// Lowest keeper entry seq still waiting: `st.after` must stay below it. A comment entry held in memory or evicted
/// on overflow, or an entry whose author this device cannot check yet (`access_pin`).
fn min_pending_seq(core: &Core, board: &str) -> Option<u64> {
    let r = core.keep.run.get(board);
    let held = sync::held_comment_seq(core, board);
    let evicted = r.and_then(|r| r.evicted_comment_seq);
    let access = r.and_then(|r| r.access_pin).map(|(seq, _)| seq);
    [held, evicted, access].into_iter().flatten().min()
}

fn effective_after(core: &Core, board: &str, after: u64) -> u64 {
    min_pending_seq(core, board).map_or(after, |seq| after.min(seq.saturating_sub(1)))
}

/// Record that `seq` was processed and advance `st.after` only as far as no waiting entry pins it.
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
    // An entry that waits (for its history, or for an access record) is fetched again after a restart.
    let below = min_pending_seq(core, board).map(|seq| seq.saturating_sub(1));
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
    cut!();
    state(core, board).and_then(|s| s.keep)
}

/// Kept comment entries evicted from `held_kept_comments` still pin `st.after` below their lowest seq until reopen.
pub(crate) fn evicted_comments(core: &mut Core, board: &str, seqs: impl IntoIterator<Item = u64>) {
    cut!();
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
    cut!();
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
    cut!();
    // A take-down on its way stays open until the keeper answers; its `Ack` closes the board.
    if pending_off(core, board).is_some() && allowed(core, board) { return Vec::new(); }
    if core.keep.run.remove(board).is_some_and(|r| r.opened) {
        vec![out(net::Out::KeepClose { board: board.into() })]
    } else {
        Vec::new()
    }
}

/// Clear persisted and in-memory keeper state for `board` (called when forgetting a board's access).
pub(crate) fn forget(core: &mut Core, board: &str) {
    cut!();
    forget_board(core, board);
    core.keep.versions.borrow_mut().remove(board);
    core.keep.run.remove(board);
    core.keep.sign_in_wait.remove(board);
    forget_tags(core, board);
}

/// Ignore the answers to requests of `board` still on their way.
fn forget_tags(core: &mut Core, board: &str) {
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
    cut!();
    node_bytes(node.trim())
}

/// `(key, write, comment)` entries from the trusted keep record. When `links_only` is true (an authoritative
/// access record is present), omit `acl.nodes` so lagging keep reseals cannot keep removed device keys writable.
pub(crate) fn acl_entries(core: &Core, board: &str, links_only: bool) -> Vec<([u8; 32], bool, bool)> {
    cut!();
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
    cut!();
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
    cut!();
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
    cut!();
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
    cut!();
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

// ---------- the account's entry (devsync, plan 2.1) ----------

/// The key `Acl.account` must name: this account's own one, else the one of the previous record. Only while the access
/// record lists it.
fn account_key(core: &Core, board: &str, rec: &SignedAccess, prev: Option<&Acl>) -> Option<[u8; 32]> {
    let own = access::account_signer(core, board).map(|k| k.verifying_key().to_bytes());
    own.into_iter().chain(prev.and_then(|a| a.account.as_ref()).map(|e| e.key))
        .find(|k| rec.body.recovery.iter().any(|r| node_bytes(r).as_ref() == Some(k)))
}

/// `Acl.account` for a new record: every place that builds an `Acl` uses this.
fn account_entry(core: &Core, board: &str, rec: &SignedAccess, prev: Option<&Acl>, keep: &[u8; 16], epoch: u32,
    bck: &[u8; 32]) -> Option<AccountEntry> {
    let key = account_key(core, board, rec, prev)?;
    Some(AccountEntry { key, wrap: keys::seal(&key, keep, epoch, bck).ok()? })
}

/// The account entry is missing, of an older key, does not open, or is not a signer: the record must be made again.
fn account_stale(core: &mut Core, board: &str, rec: &SignedAccess, head: &Head, acl: &Acl) -> bool {
    let Some(key) = account_key(core, board, rec, Some(acl)) else { return acl.account.is_some() };
    if core.keep.run.get(board).is_some_and(|r| r.account_checked == Some((key, head.rev))) { return false; }
    let Some(entry) = acl.account.as_ref().filter(|e| e.key == key) else { return true };
    if me(core).is_some_and(|m| head.owners.contains(&m)) && !(head.owners.contains(&key) && head.signers.contains(&key)) {
        return true;
    }
    let current = state(core, board).and_then(|s| s.keys.get(&head.epoch));
    if let (Some(current), Some(secret)) = (current, access::account_signer(core, board))
        && secret.verifying_key().to_bytes() == key
        && keys::open(&secret.to_bytes(), &head.keep_id, head.epoch, &entry.wrap).ok().as_ref() != Some(current)
    {
        return true;
    }
    if let Some(r) = core.keep.run.get_mut(board) { r.account_checked = Some((key, head.rev)); }
    false
}

/// The account key the trusted keep record names.
pub(crate) fn account_entry_key(core: &Core, board: &str) -> Option<[u8; 32]> {
    cut!();
    trusted(core, board)?.1.account.map(|e| e.key)
}

/// The trusted copy was founded by someone who is not an owner any more (after a transfer).
pub(crate) fn foreign_copy(core: &Core, board: &str) -> bool {
    match (trusted(core, board), access::record(core, board)) {
        (Some((head, _)), Some(rec)) => !head.off && !is_owner_key(&rec, &head.founder),
        _ => false,
    }
}

/// Read a board that is not open here again from disk: another tab may have written it since.
pub(crate) fn reload(core: &mut Core, board: &str) {
    cut!();
    if core.board_id.as_deref() == Some(board) || core.sync.sessions.contains_key(board)
        || core.keep.run.contains_key(board) || core.keep.durable.borrow().contains_key(board)
    {
        return;
    }
    core.keep.versions.borrow_mut().remove(board);
    core.access.records.remove(board);
    core.sync.pending_blobs.remove(board);
    match core.store.read(&format!("keep/{board}.json")).map(|b| serde_json::from_slice(&b)) {
        Some(Ok(st)) => { core.keep.boards.insert(board.into(), st); }
        Some(Err(_)) => {}
        None => { core.keep.boards.remove(board); }
    }
}

/// Last refusal of the keeper for `board` (0: none).
pub(crate) fn problem(core: &Core, board: &str) -> u8 {
    state(core, board).map_or(0, |s| s.problem)
}

/// Why the own copy of `board` was refused, when the previous owner's goes on. Read once.
pub(crate) fn take_own_refused(core: &mut Core, board: &str) -> Option<u8> {
    cut!();
    core.keep.own_refused.remove(board)
}

/// Note a refusal found here, before the keeper was asked (0: forget it).
pub(crate) fn note_problem(core: &mut Core, board: &str, why: u8) {
    cut!();
    if why == 0 && state(core, board).is_none() { return; }
    core.keep.boards.entry(board.into()).or_default().problem = why;
    save(core, board);
}

pub(crate) fn turning_on(core: &Core, board: &str) -> bool {
    state(core, board).is_some_and(|s| s.turning_on)
}

/// Trying keep ids at the keeper: whether the board is kept is not known yet.
pub(crate) fn probing(core: &Core, board: &str) -> bool {
    core.keep.run.get(board).is_some_and(|r| r.probing && r.opened)
}

/// The snapshot is over the keeper's limit.
pub(crate) fn too_big(core: &Core, board: &str) -> bool {
    with_doc(core, board, Board::snapshot)
        .is_some_and(|s| s.is_ok_and(|s| s.len().saturating_add(SNAPSHOT_OVERHEAD) > snapshot_cap()))
}

/// The keeper needs a Google sign-in for a new copy and there is no usable token.
pub(crate) fn needs_token(core: &Core) -> bool {
    core.keep.level != wire::ACCOUNT_OFF && !can_sign_in(core)
}

/// The keep id and head, while card frames can go out: the copy is open, the account was sent on this connection, and
/// the keeper's record names this device an owner.
pub(crate) fn card_session(core: &Core, board: &str) -> Option<Head> {
    cut!();
    let r = core.keep.run.get(board).filter(|r| r.opened && r.up && r.state.is_some() && r.account.is_some())?;
    if turning_on(core, board) || r.probing || !is_kept(core, board) || !allowed(core, board) { return None; }
    let (head, _) = trusted(core, board)?;
    let me = me(core)?;
    let proved = r.by_account && account_proof_key(core, board).is_some_and(|k| head.owners.contains(k.verifying_key().as_bytes()));
    (proved || head.owners.contains(&me)).then_some(head)
}

/// The account's key for a board this device cannot use as an owner device yet: it is about to join, or it joined and
/// the keep record does not list it (the app quit before the re-seal).
fn account_proof_key(core: &Core, board: &str) -> Option<SigningKey> {
    let joins = access::can_join(core, board);
    if !joins {
        let (head, _) = trusted(core, board)?;
        if head.owners.contains(&me(core)?) || !owner_device(core, board) { return None; }
    }
    let rec = access::record(core, board)?;
    let key = access::account_signer(core, board)?;
    is_owner_key(&rec, key.verifying_key().as_bytes()).then_some(key)
}

/// The trusted copy names this device an owner, and everything the keeper sent is in the board file.
pub(crate) fn joined(core: &Core, board: &str) -> bool {
    caught_up(core, board) && owner_device(core, board)
        && trusted(core, board).is_some_and(|(h, _)| me(core).is_some_and(|m| h.owners.contains(&m)))
}

/// Every entry the keeper has is handed over, or waits for a newer access record.
pub(crate) fn caught_up(core: &Core, board: &str) -> bool {
    let Some(r) = core.keep.run.get(board) else { return false };
    let Some(head) = r.state.as_ref().map(|s| s.head_seq) else { return false };
    r.catch_up.is_empty() && state(core, board).is_some_and(|s| s.after >= head || min_pending_seq(core, board).is_some())
}

/// The keep record follows the access record, with this account's entry in it.
pub(crate) fn in_step(core: &mut Core, board: &str) -> bool {
    let (Some(rec), Some((head, acl))) = (access::record(core, board), trusted(core, board)) else { return false };
    head.access_rev >= rec.body.rev && !access_pending(core, board) && !account_stale(core, board, &rec, &head, &acl)
}

/// Send a frame on the board's keeper connection.
pub(crate) fn send_frame(board: &str, msg: &ToKeeper) -> Vec<Effect> {
    cut!();
    send(board, msg)
}

/// The local board with this keep id.
pub(crate) fn board_of(core: &Core, keep: &[u8; 16]) -> Option<String> {
    cut!();
    core.keep.boards.iter().find(|(_, s)| s.keep.as_ref() == Some(keep)).map(|(b, _)| b.clone())
}

// ---------- the contract ----------

/// The Internet gate (spec section 3): the keeper is used for a board only while the board uses the Internet.
pub fn allowed(core: &Core, board: &str) -> bool {
    sync::uses_relay(core, Some(board))
}

/// Configured keeper address (`"<node id>@<relay url>"`), if any.
pub fn keeper(core: &Core) -> Option<&str> {
    cut!();
    core.keep.keeper.as_deref()
}

/// Whether a keeper can be used: one is set, or one would be picked when sync starts (env, link, keep record, build
/// default). Share and Settings ask this before the transport runs; the address itself is chosen at start, once the
/// open board is known, so a cold start never dials another board's keeper.
pub fn keeper_available(core: &Core) -> bool {
    keeper(core).is_some() || crate::sync::default_keeper(core).is_some()
}

/// The board's relay or keeper connection is down. An idle closed board needs no connection.
pub(crate) fn connection_down(core: &Core, board: &str) -> bool {
    core.sync.lan_fallback.contains(board)
        || core.keep.run.get(board).is_some_and(|run| run.opened && !run.up)
}

/// The local cooldown survives the keeper acknowledging the deletion and forgetting its record.
pub(crate) fn save_again_at(core: &Core, board: &str) -> Option<u64> {
    cut!();
    sync::config(core, board).again_ms.filter(|&at| core.device.now_ms() < at)
}

/// Set the keeper address (`"<node id>@<relay url>"`) and tell the transport.
/// Tests: the keeper's Hello (accounts off) came already, so record 1 goes at once.
#[cfg(test)]
pub(crate) fn hello_came(core: &mut Core) {
    cut!();
    core.keep.hello_seen = true;
}

pub fn set_keeper(core: &mut Core, addr: Option<String>) -> Vec<Effect> {
    cut!();
    core.keep.keeper = addr.clone();
    vec![out(net::Out::Keeper { addr })]
}

/// Where a keeper address from a link (`keeper=`, dev builds) is saved.
const LINK_KEEPER: &str = "sync/keeper.txt";

/// Use the keeper address of a link and save it, so the next start still reaches that keeper.
pub(crate) fn set_link_keeper(core: &mut Core, addr: String) -> Vec<Effect> {
    cut!();
    let _ = core.store.write(LINK_KEEPER, addr.as_bytes());
    set_keeper(core, Some(addr))
}

/// The keeper address saved from a link, if any.
pub(crate) fn link_keeper(core: &Core) -> Option<String> {
    cut!();
    let addr = String::from_utf8(core.store.read(LINK_KEEPER)?).ok()?;
    Some(addr.trim().to_owned()).filter(|a| a.contains('@'))
}

/// The keeper named by a trusted keep record (the open board's first), for a start with no keeper set.
pub(crate) fn record_keeper(core: &Core) -> Option<String> {
    cut!();
    let open = core.board_id.iter().cloned();
    open.chain(core.keep.boards.keys().cloned()).find_map(|b| pending_off(core, &b).or_else(|| {
        trusted(core, &b).map(|(head, _)| head).filter(|head| !head.off)
    })).map(|head| keeper_setting(&head.keeper))
}

pub(crate) fn pending_off(core: &Core, board: &str) -> Option<Head> {
    cut!();
    // This record is signed locally when turning off, including when rebased on a newer trusted head.
    let (head, _) = parse(state(core, board)?.turning_off.as_ref()?)?;
    head.off.then_some(head)
}

fn keeper_setting(addr: &KeeperAddr) -> String {
    format!("{}@{}", hex(&addr.node), addr.relay)
}

/// Keep id of a kept board (trusted keep record that is not turned off).
pub fn keep_id(core: &Core, board: &str) -> Option<[u8; 16]> {
    cut!();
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
    cut!();
    if !is_kept(core, board) || state(core, board).is_some_and(|s| s.turning_on) { return Vec::new(); }
    let Some(rec) = state(core, board).and_then(|s| s.record.as_ref()) else { return Vec::new() };
    share(board, rec)
}

/// The role a first-time link guest has through the keep record; `Some` only after the kept snapshot was imported.
pub fn link_role(core: &Core, board: &str) -> Option<Role> {
    cut!();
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

/// Something of a kept board that is not open is only on this device: edits, comments or images.
pub(crate) fn unsent(core: &Core, board: &str) -> bool {
    is_kept(core, board)
        && (!acked(core, board)
            || !sync::pending_uploads_for(core, board).is_empty()
            || sync::stored_comments(core, board)
                .is_some_and(|c| !c.is_empty() && state(core, board).is_none_or(|st| !includes(&st.comments_kept, &c.version()))))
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

/// Image hashes of the open board, or of the board a background job uploads (read from disk when it started).
fn board_images<'a>(core: &'a Core, board: &str) -> Option<BTreeSet<&'a str>> {
    if core.board_id.as_deref() == Some(board) {
        return core.board.as_ref().map(|doc| image_hashes(doc, &core.library.assets));
    }
    let bg = core.keep.background.as_ref().filter(|bg| bg.board == board && bg.job == Job::Upload && !bg.ended)?;
    Some(bg.images.iter().map(String::as_str).collect())
}

fn image_hashes<'a>(doc: &'a Board, catalog: &'a BTreeMap<String, crate::library::Asset>) -> BTreeSet<&'a str> {
    doc.items().into_iter()
        .flat_map(|node| {
            let small = node.asset.as_deref().and_then(|asset| doc.small_file(asset));
            crate::linked_images::carry::media_hashes(node, catalog).chain(small)
        })
        .collect()
}

fn local_link_originals(core: &Core, board: &str) -> BTreeSet<String> {
    if core.board_id.as_deref() == Some(board) {
        return crate::linked_images::carry::local_link_only_hashes(core, board);
    }
    core.keep.background.as_ref().filter(|bg| bg.board == board && !bg.ended)
        .map(|bg| bg.local_links.clone()).unwrap_or_default()
}

/// Count the images of the open board (or of the background upload): at the keeper, still to upload from here, refused.
pub(crate) fn images(core: &Core, board: &str) -> Images {
    let mut out = Images::default();
    let (Some(assets), Some(st)) = (board_images(core, board), state(core, board)) else { return out };
    let r = core.keep.run.get(board);
    let uploader = writer(core, board);
    let member = access::is_member(core, board, &core.device.node_id());
    let first = st.turning_on || r.is_some_and(|r| r.first_upload);
    let added: BTreeSet<String> = if uploader { sync::pending_uploads_for(core, board).into_iter().collect() } else { BTreeSet::new() };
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
    let local_links = local_link_originals(core, board);
    let verified = core.keep.link_verified.get(board);
    // Small copies travel along; a person counts pictures.
    let small: BTreeSet<&str> = if core.board_id.as_deref() == Some(board) {
        crate::small::shown(core).into_iter().map(|(_, file)| file).collect()
    } else {
        BTreeSet::new()
    };
    for hash in assets.into_iter().filter(|hash| !small.contains(hash)) {
        if st.uploaded.contains_key(hash) || listed(hash) {
            out.done += 1;
        } else if r.is_some_and(|r| r.failed.contains(hash)) {
            out.refused += 1;
        } else if uploader && (added.contains(hash) || member || first)
            && crate::library::has_blob(core, Some(board), hash)
            && (!local_links.contains(hash) || verified.is_some_and(|set| set.contains(hash)))
        {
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

/// The link that opened `board` named its online copy (`k=`).
pub(crate) fn opened_by_link(core: &Core, board: &str) -> bool {
    core.keep.run.get(board).is_some_and(|r| r.hinted)
}

/// The online copy of `board` opened for this device: its content is on the way. A refusal is an answer too, but
/// brings nothing.
pub(crate) fn answers(core: &Core, board: &str) -> bool {
    core.keep.run.get(board).is_some_and(|r| r.up && r.state.is_some())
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

/// A link was copied with the Internet gate closed: keep the board online once it opens (spec 12).
pub(crate) fn keep_when_allowed(core: &mut Core, board: &str) {
    cut!();
    if core.keep.waiting.insert(board.into()) {
        save_waiting(core);
    }
}

/// Sharing stopped, or keeping was turned off: the board no longer waits for the Internet gate.
/// Forget every pending start of keeping for `board`: the Internet gate and a sign-in still to come (Stop sharing,
/// or the owner switched keeping off), so nothing uploads it later.
pub(crate) fn cancel_waiting(core: &mut Core, board: &str) {
    cut!();
    if core.keep.waiting.remove(board) {
        save_waiting(core);
    }
    if core.keep.sign_in_wait.remove(board).is_some()
        && let Some(st) = core.keep.boards.get_mut(board)
        && st.problem == wire::REASON_SIGN_IN_NEEDED
    {
        st.problem = 0;
        save(core, board);
    }
}

/// Keeping stays off for boards whose owner chose so: "never" globally, unless this board was switched on by hand.
fn keeping_refused(core: &Core, board: &str) -> bool {
    let never = matches!(core.settings.get("keepDefault"), Some(crate::settings::Value::Text(v)) if v == "never");
    match crate::sync::config(core, board).keep {
        Some(on) => !on,
        None => never,
    }
}

fn save_waiting(core: &Core) {
    if let Ok(bytes) = serde_json::to_vec(&core.keep.waiting) {
        let _ = core.store.write(GATE_WAIT, &bytes);
    }
}

/// An owner took this board's online copy down, here or on another device: no automatic step uploads it again.
/// Cleared by a user action here, or by trusting an active copy an owner key signed.
pub fn online_off(core: &Core, board: &str) -> bool {
    sync::config(core, board).online_off
}

/// Set or clear the [`online_off`] marker by hand. Clearing also dismisses the "off" record that set it: the keeper
/// sends that one again on the next probe, and it must not undo what the user just chose.
pub fn set_online_off(core: &Core, board: &str, off: bool) {
    cut!();
    let mut cfg = sync::config(core, board);
    if cfg.online_off == off || !off && cfg.again_ms.is_some_and(|at| core.device.now_ms() < at) {
        return;
    }
    cfg.online_off = off;
    if !off && let Some(id) = cfg.off_record.take() {
        dismiss_off(&mut cfg, id);
    }
    let _ = sync::set_config(core, board, &cfg);
}

fn dismiss_off(cfg: &mut sync::BoardSyncConfig, id: String) {
    if cfg.off_dismissed.contains(&id) { return; }
    cfg.off_dismissed.push(id);
    if cfg.off_dismissed.len() > MAX_HELD {
        cfg.off_dismissed.remove(0);
    }
}

fn off_id(rec: &SignedKeep) -> String {
    hex(&blake3::hash(&rec.head).as_bytes()[..16])
}

/// An "off" record an owner key signed counts as a take-down, unless the user dismissed this very record.
fn note_off(core: &Core, board: &str, rec: &SignedKeep) {
    let (mut cfg, id) = (sync::config(core, board), off_id(rec));
    if cfg.off_dismissed.contains(&id) { return; }
    cfg.online_off = true;
    cfg.off_record = Some(id);
    let _ = sync::set_config(core, board, &cfg);
}

/// The owner deleted `board` (or shares it again): what a guest is told. The owner's own devices are not guests.
fn note_deleted(core: &Core, board: &str, deleted: bool) {
    let mut cfg = sync::config(core, board);
    let deleted = deleted && !owner_device(core, board);
    if cfg.deleted == deleted { return; }
    cfg.deleted = deleted;
    let _ = sync::set_config(core, board, &cfg);
    access::changed();
}

/// The owner of `board` deleted it. The copy on this device is all that is left of it here.
pub fn deleted_by_owner(core: &Core, board: &str) -> bool {
    cut!();
    sync::config(core, board).deleted
}

/// The gate of every automatic upload: keeping is refused by a setting, or the online copy was taken down.
pub fn found_blocked(core: &Core, board: &str) -> bool {
    keeping_refused(core, board) || online_off(core, board) || save_again_at(core, board).is_some()
}

/// The keeper does not have a copy this device last opened longer ago than the keeper remembers a take-down: it may
/// have been turned off, so nothing uploads it by itself. [`turn_on`] clears it.
pub fn gone(core: &Core, board: &str) -> bool {
    state(core, board).is_some_and(|s| s.gone)
}

/// Whether the keep record was made under a newer access revision than this device has: the trusted one, or the
/// keeper's newest one that cannot be trusted before that revision is here.
pub fn behind(core: &Core, board: &str) -> bool {
    let Some(rec) = access::record(core, board) else { return false };
    newer_records(core, board, rec.body.rev).next().is_some()
}

/// The trusted record and the keeper's newer untrusted one, when they name an access revision above `rev`.
fn newer_records(core: &Core, board: &str, rev: u64) -> impl Iterator<Item = (Head, Acl)> {
    let cur = trusted(core, board);
    let cur_rev = cur.as_ref().map_or(0, |(h, _)| h.rev);
    let newer = core.keep.run.get(board).and_then(|r| r.newer.clone()).filter(|(h, _)| h.rev > cur_rev);
    cur.into_iter().chain(newer).filter(move |(h, _)| !h.off && h.access_rev > rev)
}

/// Turn keeping on (owner devices only, spec D3): record 1, sent with the first snapshot.
pub fn turn_on(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    ensure!(save_again_at(core, board).is_none(), tr("Online saving is off"));
    ensure!(allowed(core, board), tr("Turn on Internet to keep this board online."));
    let rec = access::record(core, board).context(tr("Share this board first."))?;
    let me = me(core).context(tr("This device has no key yet."))?;
    ensure!(is_owner_key(&rec, &me), tr("Only the owner can keep this board online."));
    let foreign = foreign_copy(core, board);
    ensure!(!is_kept(core, board) || gone(core, board) || foreign, tr("This board is already kept online."));
    let keeper = keeper_addr(core).context(tr("Keep online is not available yet."))?;
    set_online_off(core, board, false);
    if core.keep.level != wire::ACCOUNT_OFF && !can_sign_in(core) {
        // The previous owner's copy stays in use until this one can be made.
        return Ok(if foreign { ask_token(core) } else { sign_in_needed(core, board, None) });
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
        account: account_entry(core, board, &rec, None, &keep, 1, &bck),
    };
    let head = Head {
        v: 1, keep_id: keep, salt, founder: me, rev: 1, access_rev: rec.body.rev, epoch: 1, signer: me,
        signers: keys_of(access::signers(&rec.body)), owners: keys_of(access::owner_nodes(&rec.body)),
        keeper, acl_hash: [0; 32], off: false, moved: None, deleted: false,
    };
    let signed = record::sign_with(&head, &acl, |b| device_sign(core, b))?;
    let snap = seal(core, board, keep, KIND_SNAPSHOT, 1, 0, bck, snapshot).context(tr("Could not encrypt the board."))?;
    let mut effects = Vec::new();
    core.keep.link_attempts.remove(board);
    core.keep.link_verified.remove(board);
    let mut replaces = None;
    if foreign {
        replaces = core.keep.boards.remove(board).map(Box::new);
        core.keep.durable.get_mut().remove(board);
        forget_tags(core, board);
        if core.keep.run.remove(board).is_some_and(|r| r.opened) {
            effects.push(out(net::Out::KeepClose { board: board.into() }));
        }
    }
    core.keep.boards.insert(board.into(), State {
        keep: Some(keep), record: Some(signed.clone()), rev: 1, keys: BTreeMap::from([(1, bck)]), kept: version,
        turning_on: true, replaces, ..Default::default()
    });
    save(core, board);
    effects.extend(crate::linked_images::carry::stage_for_keeper(core, board, &BTreeSet::new()));
    let tag = new_tag(core, Tag::Put { board: board.into(), record: signed.clone(), key: (1, bck) });
    core.keep.sign_in_wait.remove(board);
    effects.extend(open(core, board, None, None));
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
    ensure!(allowed(core, board), tr("Turn on Internet to update the online copy."));
    take_down(core, board, false)
}

/// [`turn_off`] because the owner deletes the board: the others are told so.
pub fn turn_off_deleted(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    ensure!(allowed(core, board), tr("Turn on Internet to update the online copy."));
    take_down(core, board, true)
}

/// [`turn_off`], also without the Internet: the signed record then waits here and goes once the board may reach the
/// keeper again.
pub(crate) fn take_down(core: &mut Core, board: &str, deleted: bool) -> Result<Vec<Effect>> {
    let rec = access::record(core, board).context(tr("Share this board first."))?;
    let me = me(core).context(tr("This device has no key yet."))?;
    ensure!(is_owner_key(&rec, &me), tr("Only the owner can keep this board online."));
    let (head, acl) = trusted(core, board).context(tr("This board is not kept online."))?;
    let signed = next_record(core, &head, &acl, |h| (h.off, h.deleted) = (true, deleted))?;
    note_off(core, board, &signed);
    let now = core.device.now_ms();
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.turning_off = Some(signed.clone());
        st.turning_on = false;
        st.problem = 0;
        save(core, board);
    }
    if !allowed(core, board) { return Ok(Vec::new()); }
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

/// Give up a take-down the keeper did not confirm: the board stays as it was. `marker` is what
/// [`take_down`] found in `online_off` and its record.
pub(crate) fn take_down_cancel(core: &mut Core, board: &str, marker: (bool, Option<String>)) -> Vec<Effect> {
    cut!();
    let mut cfg = sync::config(core, board);
    (cfg.online_off, cfg.off_record) = marker;
    let _ = sync::set_config(core, board, &cfg);
    forget_tags(core, board);
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.turning_off = None;
        st.problem = 0;
        save(core, board);
    }
    let was_open = core.keep.run.remove(board).is_some_and(|r| r.opened);
    if core.sync.sessions.contains_key(board) { return open(core, board, None, None); }
    if was_open { vec![out(net::Out::KeepClose { board: board.into() })] } else { Vec::new() }
}

/// A take-down the keeper does not have yet, with the board not open there.
pub(crate) fn take_down_waits(core: &Core, board: &str) -> bool {
    pending_off(core, board).is_some() && allowed(core, board) && !core.keep.run.get(board).is_some_and(|r| r.opened)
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
    if let Some(mut rec) = access::record(core, board) {
        // Only devices found a copy, never a recovery key.
        rec.body.recovery.clear();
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
    let account = account_proof_key(core, board);
    let by_account = account.is_some();
    let proof = match (account.as_ref().map_or_else(|| my_role(core, board), |_| None), account.or_else(|| grant_key(core, board)), me(core), keeper_node(core, board)) {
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
    r.by_account = by_account && r.proved;
    if !probing && r.evicted_comment_seq.is_some() {
        r.deferred_after = after;
        r.evicted_comment_seq = None;
    }
    r.pin_reopened = !probing && r.access_pin.is_some();
    vec![out(net::Out::KeepOpen { board: board.into(), keep, proof, after })]
}

/// Open a board at the keeper. `hint` is the `k=` of a link, `ticket_node` the node of its ticket.
/// A device with a link grant and no role in the access record proves the link.
/// When no keep record is trusted yet, probes up to [`MAX_PROBE_CANDIDATES`] signer candidates (spec D8),
/// advancing on `Refused(REASON_NOT_KEPT)`.
pub fn open(core: &mut Core, board: &str, hint: Option<[u8; 16]>, ticket_node: Option<&str>) -> Vec<Effect> {
    cut!();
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
    cut!();
    let mut effects = Vec::new();
    let open_now: Vec<String> = core.keep.waiting.iter().filter(|b| allowed(core, b)).cloned().collect();
    for board in open_now {
        core.keep.waiting.remove(&board);
        save_waiting(core);
        if !found_blocked(core, &board) && !is_kept(core, &board) && let Ok(fx) = turn_on(core, &board) {
            effects.extend(fx);
        }
    }
    let boards: Vec<String> = core.keep.boards.keys().cloned().collect();
    for board in boards {
        let opened = core.keep.run.get(&board).is_some_and(|r| r.opened);
        if allowed(core, &board) {
            // Without a session the take-down waits for `sync::resume_take_down`, which starts the transport first.
            let off = pending_off(core, &board).is_some() && core.sync.sessions.contains_key(&board);
            if !opened && (is_kept(core, &board) || off) {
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
    cut!();
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    let now = core.device.now_ms();
    let effects = append(core, &board, now, Flush::Force);
    crate::library::record_pending_edits(core, &board);
    effects
}

/// Right after a local comment write: send it to the keeper (comments never wait for a live peer).
pub fn send_comments_now(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    append_comments(core, &board)
}

/// Right after a local edit (the shells' send-now path, 50 ms gap): with no live peer the edit goes to the keeper
/// at once instead of on a later tick; with a live peer only the `KEEP_FLUSH_LIVE` wait starts here.
pub fn send_now(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    let now = core.device.now_ms();
    let effects = append(core, &board, now, Flush::Now);
    crate::library::record_pending_edits(core, &board);
    effects
}

/// Timers: edit flush (8.1), compaction (8.4), the image list (11), and reconcile when a listed link expired.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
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
        if trusted(core, &board).is_none() {
            effects.extend(account_kept(core, &board));
            continue;
        }
        if member_reopen_due(core, &board) {
            effects.extend(open(core, &board, None, None));
        }
        if state(core, &board).is_some_and(|s| s.turning_on) {
            // A background upload that stopped waits here, closed, for its next job.
            let idle = core.keep.run.get(&board).is_some_and(|r| r.opened && r.put.is_none());
            if idle || (core.board_id.as_deref() == Some(board.as_str()) && !core.keep.run.contains_key(&board)) {
                effects.extend(resend_first(core, &board, now));
            }
            continue;
        }
        effects.extend(reopen_pinned(core, &board));
        effects.extend(account_kept(core, &board));
        effects.extend(append(core, &board, now, Flush::Tick));
        effects.extend(append_comments(core, &board));
        effects.extend(compact(core, &board, now));
        effects.extend(blob_list(core, &board, now, true));
        effects.extend(reconcile_inner(core, &board));
    }
    effects.extend(background_step(core));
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
    cut!();
    let mut effects = retry_held(core, board);
    effects.extend(reopen_pinned(core, board));
    effects.extend(reconcile_inner(core, board));
    effects
}

/// Something from the transport about the keeper or a peer's keep record.
pub fn on_net(core: &mut Core, incoming: net::In) -> Outcome {
    let mut res = Outcome::default();
    if let net::In::KeeperUp { board } | net::In::KeeperFrame { board, .. } | net::In::KeptBlob { board, .. } = &incoming {
        let now = core.device.now_ms();
        if let Some(bg) = core.keep.background.as_mut().filter(|bg| bg.board == *board) { bg.since = now; }
    }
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
                r.pin_reopened = false;
            }
            background_failed(core, &board, 0);
        }
        net::In::KeeperFrame { board, bytes } if sync::valid_board_id(&board) => {
            if let Ok(msg) = wire::decode::<FromKeeper>(&bytes) {
                let closed = !core.keep.run.contains_key(&board);
                from_keeper(core, &board, msg, &mut res);
                // An answer that came after the close must not leave a connection state behind: it would say "up" and
                // "in flight" for frames that were never sent, and the next open would wait for them forever.
                if closed && core.keep.run.get(&board).is_some_and(|r| !r.opened) {
                    core.keep.run.remove(&board);
                }
            }
        }
        net::In::KeepRecord { board, node: _, bytes } if sync::valid_board_id(&board) => {
            if let Ok(rec) = wire::decode::<SignedKeep>(&bytes) {
                res.effects = on_record(core, &board, rec);
            }
        }
        net::In::KeptBlob { board, hash, ok, ct_hash } => {
            kept_blob(core, &board, &hash, ok, ct_hash);
            if ok {
                sync::remove_pending_upload(core, &board, &hash);
            }
            if ok && is_kept(core, &board) && crate::linked_images::carry::drop_uploaded_original(core, &board, &hash)
                && core.board_id.as_deref() == Some(board.as_str())
            {
                res.effects.push(Effect::BoardChanged);
            }
        }
        _ => {}
    }
    res.effects.extend(background_step(core));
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
    next_record_by(core, prev, acl, None, edit)
}

/// [`next_record`] signed with `key` instead of the device key.
fn next_record_by(core: &Core, prev: &Head, acl: &Acl, key: Option<&SigningKey>, edit: impl FnOnce(&mut Head))
    -> Result<SignedKeep> {
    let mut head = prev.clone();
    head.rev += 1;
    head.signer = match key {
        Some(key) => key.verifying_key().to_bytes(),
        None => me(core).context("No device key")?,
    };
    edit(&mut head);
    match key {
        Some(key) => record::sign(&head, acl, key),
        None => record::sign_with(&head, acl, |b| device_sign(core, b)),
    }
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
    let left = leave_old(core, board, &rec, &head, &acl, &cur);
    if !left.is_empty() { return left; }
    if head.off || !is_owner_key(&a, &head.signer) || !unanchored_ok(&a, &head) {
        return Vec::new();
    }
    let given_away = !is_owner_key(&a, &cur.founder);
    let wins = head.keep_id < cur.keep_id || given_away;
    // After a transfer the old copy knows the previous owner's devices only: they take it down.
    let owner = me(core).is_some_and(|m| is_owner_key(&a, &m) || (given_away && cur.owners.contains(&m)))
        && allowed(core, board);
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

/// Record 1 of this copy is accepted: take the previous owner's copy down when this device may sign for it.
fn leave_replaced(core: &mut Core, board: &str, record: &SignedKeep) -> Vec<Effect> {
    let Some(old) = core.keep.boards.get_mut(board).and_then(|s| s.replaces.take()) else { return Vec::new() };
    save(core, board);
    let Some(((head, acl), (new, _))) = old.record.as_ref().and_then(parse).zip(parse(record)) else { return Vec::new() };
    // Remembered also when it is signed off here: a newer record of it means that the keeper refused that one.
    if let Some(st) = core.keep.boards.get_mut(board) { st.leaving = old.record; }
    save(core, board);
    if !me(core).is_some_and(|m| head.owners.contains(&m)) { return Vec::new(); }
    moved_off(core, board, &head, &acl, new.keep_id)
}

/// A newer record of the copy this device left (see [`State::leaving`]): take it down once it names this device.
fn leave_old(core: &mut Core, board: &str, rec: &SignedKeep, head: &Head, acl: &Acl, cur: &Head) -> Vec<Effect> {
    let Some((old, _)) = state(core, board).and_then(|s| s.leaving.as_ref()).and_then(parse) else { return Vec::new() };
    if head.keep_id != old.keep_id || head.rev <= old.rev { return Vec::new(); }
    let named = !head.off && me(core).is_some_and(|m| head.owners.contains(&m));
    if record::verify_head_next(&old, head).is_err() {
        // Records in between were missed: the keeper checks the signer, but nothing is remembered from this one.
        return if named && allowed(core, board) { moved_off(core, board, head, acl, cur.keep_id) } else { Vec::new() };
    }
    if named && !allowed(core, board) { return Vec::new(); }
    if let Some(st) = core.keep.boards.get_mut(board) { st.leaving = (!head.off).then(|| rec.clone()); }
    save(core, board);
    if named { moved_off(core, board, head, acl, cur.keep_id) } else { Vec::new() }
}

/// The previous owner's copy does not name this device an owner yet: only then can this device take it down.
pub(crate) fn foreign_owner_unknown(core: &Core, board: &str) -> bool {
    foreign_copy(core, board)
        && trusted(core, board).is_some_and(|(h, _)| !me(core).is_some_and(|m| h.owners.contains(&m)))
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
    if let (Some(secret), Some(entry)) = (access::account_signer(core, board), &acl.account)
        && secret.verifying_key().to_bytes() == entry.key
        && let Ok(key) = keys::open(&secret.to_bytes(), &head.keep_id, head.epoch, &entry.wrap)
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
    // Someone who gave the board away is still an owner in the old copy, not in the access record.
    let owner = head.owners.contains(&head.signer)
        && access::record(core, board).is_none_or(|a| is_owner_key(&a, &head.signer));
    note_deleted(core, board, head.off && head.deleted && head.moved.is_none() && owner);
    if head.off {
        // The keeper still holds the "off" of an earlier take-down, so it refuses the new copy: say so.
        let refused = head.moved.is_none()
            && state(core, board).is_some_and(|s| s.turning_on || s.problem == wire::REASON_TURNED_OFF);
        if head.moved.is_none() && owner_device(core, board)
            && access::record(core, board).is_some_and(|a| is_owner_key(&a, &head.signer))
        {
            note_off(core, board, &rec);
            if online_off(core, board) { cancel_waiting(core, board); }
        }
        background_failed(core, board, wire::REASON_TURNED_OFF);
        forget_board(core, board);
        core.keep.run.remove(board);
        if refused {
            core.keep.boards.entry(board.into()).or_default().problem = wire::REASON_TURNED_OFF;
            save(core, board);
        }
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
    if let Some(off) = state(core, board).and_then(|s| s.turning_off.as_ref()) {
        let deleted = parse(off).is_some_and(|(h, _)| h.deleted);
        if let Ok(off) = next_record(core, &head, &acl, |h| (h.off, h.deleted) = (true, deleted)) {
            // The same take-down under a new signature: it keeps the choice made since.
            let mut cfg = sync::config(core, board);
            if cfg.online_off { cfg.off_record = Some(off_id(&off)); } else { dismiss_off(&mut cfg, off_id(&off)); }
            let _ = sync::set_config(core, board, &cfg);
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
    // An owner device turned the board on again: this device follows that copy.
    let mut cfg = sync::config(core, board);
    if cfg.online_off && access::record(core, board).is_some_and(|a| is_owner_key(&a, &head.signer)) {
        cfg.online_off = false;
        let _ = sync::set_config(core, board, &cfg);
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
        && account_proof_key(core, board).is_none()
}

/// Spec 6.5 and section 9 on a signer device.
fn reconcile_inner(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(rec) = access::record(core, board) else { return Vec::new() };
    let Some(me) = me(core) else { return Vec::new() };
    if !is_signer(&rec, &me) { return Vec::new() };
    // Stopped here: a new record would be acked, trusted, and turn saving back on by itself.
    if online_off(core, board) { return Vec::new(); }
    let Some((head, acl)) = trusted(core, board) else { return Vec::new() };
    let Some(st) = state(core, board) else { return Vec::new() };
    if head.off || st.turning_on || st.turning_off.is_some() { return Vec::new(); }
    // A list built from an older access record would take rights away from the people added since.
    if head.access_rev > rec.body.rev { return Vec::new(); }
    if core.keep.run.get(board).is_some_and(|r| r.refused_on == Some(head.rev)) { return Vec::new(); }
    let now = core.device.now_ms();
    let expired = acl.links.iter().any(|l| l.expires_ms.is_some_and(|e| e <= now))
        || acl.nodes.iter().any(|n| n.expires_ms.is_some_and(|e| e <= now));
    let reseal = st.reseal;
    if head.access_rev >= rec.body.rev && !expired && !stale(core, board, &head, &acl)
        && !account_stale(core, board, &rec, &head, &acl)
    {
        if reseal {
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
    if lost && !reseal {
        if let Some(s) = core.keep.boards.get_mut(board) { s.reseal = true; }
        save(core, board);
    }
    let st = state(core, board).cloned().unwrap_or_default();
    let r = core.keep.run.get(board);
    if !allowed(core, board) || !r.is_some_and(|r| r.up) || r.is_some_and(|r| r.put.is_some()) { return Vec::new(); }
    let after = effective_after(core, board, st.after);
    let caught_up = min_pending_seq(core, board).is_none()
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
        account: account_entry(core, board, &rec, Some(&acl), &keep, epoch, &bck),
    };
    // Not in the record yet: the first re-seal of a device that joined is signed with the account's key.
    let account = account_proof_key(core, board).filter(|k| head.signers.contains(k.verifying_key().as_bytes()));
    let signer = account.as_ref().map_or(me, |k| k.verifying_key().to_bytes());
    let owner = head.owners.contains(&signer);
    let Ok(signed) = next_record_by(core, &head, &next, account.as_ref(), |h| {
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

// ---------- background jobs: a board that is not open ----------

/// The background job and where it is; `None` when there is none. One that ended stays until [`background_end`] or
/// the next start.
pub fn background(core: &Core) -> Option<(String, BgState)> {
    cut!();
    core.keep.background.as_ref().map(|bg| (bg.board.clone(), bg.state))
}

/// Start `job` for a board that is not open. One job at a time. The caller reads [`background`] as ticks and keeper
/// events come in. A snapshot over the keeper's limit ends the job before anything is sent.
pub fn background_start(core: &mut Core, board: &str, job: Job) -> Result<Vec<Effect>> {
    ensure!(sync::valid_board_id(board), "Invalid board id");
    ensure!(core.board_id.as_deref() != Some(board), "The open board is not a background job");
    ensure!(core.keep.background.as_ref().is_none_or(|bg| bg.ended), "Another background job is running");
    ensure!(allowed(core, board), tr("Turn on Internet to keep this board online."));
    ensure!(pending_off(core, board).is_none(), tr("This board is not kept online."));
    let kept = is_kept(core, board) && !gone(core, board) && !(job == Job::Upload && foreign_copy(core, board));
    let mut images = BTreeSet::new();
    let mut local_links = BTreeSet::new();
    let mut state = BgState::Opening;
    match job {
        Job::Session => ensure!(kept, tr("This board is not kept online.")),
        Job::Join(_) => ensure!(access::record(core, board).is_some(), tr("Share this board first.")),
        Job::Upload => {
            ensure!(!found_blocked(core, board), tr("This board is not kept online."));
            ensure!(access::record(core, board).is_some(), tr("Share this board first."));
            ensure!(owner_device(core, board), tr("Only the owner can keep this board online."));
            ensure!(keeper_addr(core).is_some(), tr("Keep online is not available yet."));
            let catalog = crate::library::read_asset_catalog(core, board)?;
            let (list, links, size) = with_doc(core, board, |doc| {
                let hashes = image_hashes(doc, &catalog).into_iter().map(str::to_owned).collect();
                let links = crate::linked_images::carry::linked_only_hashes(core, board, doc);
                (hashes, links, doc.snapshot().map(|snapshot| snapshot.len()))
            }).context(tr("Board not found on device"))?;
            images = list;
            local_links = links;
            if !kept {
                // Not at the keeper yet, also when the app quits before they are.
                for hash in images.iter().filter(|h| crate::library::has_blob(core, Some(board), h)).cloned().collect::<Vec<_>>() {
                    sync::note_pending_upload(core, board, &hash);
                }
            }
            if (!kept || core.keep.boards.get(board).is_some_and(|s| s.turning_on))
                && size?.saturating_add(SNAPSHOT_OVERHEAD) > snapshot_cap()
            {
                state = BgState::Failed(wire::REASON_OVER_LIMIT);
            }
        }
    }
    let over = state.over();
    core.keep.background = Some(Background {
        board: board.into(), job, state, ended: over, images, local_links,
        was_open: core.keep.run.get(board).is_some_and(|r| r.opened), started: false, since: core.device.now_ms(),
    });
    if over { return Ok(vec![Effect::View]); }
    let (mut effects, started) = sync::background_transport(core, board);
    if let Some(bg) = core.keep.background.as_mut() { bg.started = started; }
    if kept {
        if job == Job::Upload { run(core, board).first_upload = true; }
        if !core.keep.run.get(board).is_some_and(|r| r.opened) {
            effects.extend(open(core, board, None, None));
        }
    } else if let Job::Join(keep) = job {
        effects.extend(open(core, board, Some(keep), None));
    } else {
        match turn_on(core, board) {
            Ok(fx) => effects.extend(fx),
            Err(_) => background_failed(core, board, 0),
        }
    }
    if kept && job == Job::Upload {
        let known = core.keep.boards.get(board).map(|saved| saved.uploaded.keys().cloned().collect()).unwrap_or_default();
        effects.extend(crate::linked_images::carry::stage_for_keeper(core, board, &known));
        effects.extend(blobs(core, board));
    }
    effects.extend(background_step(core));
    Ok(effects)
}

/// End the job (closing the copy when the job opened it) and forget its result. Answers still on their way are
/// ignored; the next open brings what the keeper has.
pub fn background_end(core: &mut Core) -> Vec<Effect> {
    cut!();
    let effects = background_close(core);
    core.keep.background = None;
    effects
}

/// The running job of `board` ends with `why`; [`background_step`] closes it.
pub(crate) fn background_failed(core: &mut Core, board: &str, why: u8) {
    cut!();
    if let Some(bg) = core.keep.background.as_mut().filter(|bg| bg.board == board && !bg.state.over()) {
        bg.state = BgState::Failed(why);
    }
}

fn background_step(core: &mut Core) -> Vec<Effect> {
    let Some(bg) = core.keep.background.as_ref().filter(|bg| !bg.ended) else { return Vec::new() };
    let (board, job, was, since) = (bg.board.clone(), bg.job, bg.state, bg.since);
    let idle = core.device.now_ms().saturating_sub(since);
    let mut effects = Vec::new();
    let next = if was.over() {
        was
    } else if core.board_id.as_deref() == Some(board.as_str()) {
        // Opened by the user: the open board goes on by itself.
        BgState::Failed(0)
    } else if let Some(r) = core.keep.run.get(&board) {
        let turning_on = state(core, &board).is_none_or(|s| s.turning_on);
        let open = r.state.is_some() && !turning_on && is_kept(core, &board);
        let quiet = r.put.is_none() && r.comments_in_flight.is_none() && r.in_flight.is_none();
        match (was, job) {
            (BgState::Opening, Job::Session | Job::Join(_)) if open => BgState::Ready,
            (BgState::Opening, Job::Upload) if open => BgState::Uploading,
            (BgState::Uploading, Job::Upload) if open => {
                // The closed board's document and comments go up from disk, retried on every step, so a lost ack,
                // an edit made before closing or a refused comment never ends the job early (review devsync-w1 #2).
                let (sent, doc) = append_stored(core, &board);
                effects.extend(sent);
                let comments = match sync::stored_comments(core, &board) {
                    Some(c) => {
                        effects.extend(append_comments_of(core, &board, &c));
                        // No thread in it: there is nothing to send.
                        c.is_empty() || state(core, &board).is_some_and(|st| includes(&st.comments_kept, &c.version()))
                    }
                    None => true,
                };
                let settled = quiet && effects.is_empty() && !access_pending(core, &board) && !core.keep.link_reads.contains_key(&board);
                let images = images(core, &board);
                match (doc, comments, images.left, images.refused) {
                    (Stored::TooBig, ..) => BgState::Failed(wire::REASON_OVER_LIMIT),
                    (Stored::Kept, true, 0, 0) if settled => BgState::Done,
                    (Stored::Kept, true, 0, _) if settled => BgState::Failed(wire::REASON_OVER_LIMIT),
                    _ if idle > BACKGROUND_UPLOAD_MS => BgState::Failed(0),
                    _ => was,
                }
            }
            (BgState::Uploading, _) if open && quiet && !access_pending(core, &board) => {
                let images = images(core, &board);
                match (images.left, images.refused) {
                    (0, 0) => BgState::Done,
                    (0, _) => BgState::Failed(wire::REASON_OVER_LIMIT),
                    _ if idle > BACKGROUND_UPLOAD_MS => BgState::Failed(0),
                    _ => was,
                }
            }
            (BgState::Uploading, _) if idle > BACKGROUND_UPLOAD_MS => BgState::Failed(0),
            (BgState::Opening, _) if idle > BACKGROUND_OPEN_MS => BgState::Failed(0),
            _ => was,
        }
    } else {
        // Closed by something else: the Internet gate, a take-down.
        BgState::Failed(0)
    };
    if next != was {
        if let Some(bg) = core.keep.background.as_mut() { bg.state = next; }
        if next == BgState::Done { sync::clear_pending_uploads(core, &board); }
        // A board with nothing more to send is done at once.
        if next == BgState::Uploading { effects.extend(background_step(core)); }
    }
    if next.over() { effects.extend(background_close(core)); }
    if next != was || next.over() { effects.push(Effect::View); }
    effects
}

/// Close the copy at the keeper and release the transport. An unfinished record 1 stays on disk: the next upload
/// sends the same one.
fn background_close(core: &mut Core) -> Vec<Effect> {
    let Some(bg) = core.keep.background.as_mut().filter(|bg| !bg.ended) else { return Vec::new() };
    bg.ended = true;
    let (board, was_open, started) = (bg.board.clone(), bg.was_open, bg.started);
    // A sign-in later starts a new job, not an upload nobody watches.
    core.keep.sign_in_wait.remove(&board);
    if core.board_id.as_deref() == Some(board.as_str()) { return Vec::new(); }
    let mut effects = Vec::new();
    if !was_open {
        if pending_off(core, &board).is_none() { forget_tags(core, &board); }
        effects.extend(close(core, &board));
    }
    if started { effects.extend(sync::background_transport_end(core, &board)); }
    effects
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
    if !allowed(core, board) || !writer(core, board) || online_off(core, board) { return None; }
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

/// Where a closed board's document stands against the keeper during a background upload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stored {
    /// The keeper has every change of the board file.
    Kept,
    /// Changes are on their way, or wait for an `Append` slot or a usable key.
    Sending,
    /// The unsent part is larger than one entry may be.
    TooBig,
}

/// Send the changes of a closed board's file that the keeper does not have yet (one `Append` in flight).
fn append_stored(core: &mut Core, board: &str) -> (Vec<Effect>, Stored) {
    let Some(version) = doc_version(core, board) else { return (Vec::new(), Stored::Kept) };
    let Some(st) = state(core, board) else { return (Vec::new(), Stored::Sending) };
    if includes(&st.kept, &version) { return (Vec::new(), Stored::Kept); }
    let kept = st.kept.clone();
    if st.problem != 0 || !allowed(core, board) || core.keep.run.get(board).is_some_and(|r| r.in_flight.is_some()) {
        return (Vec::new(), Stored::Sending);
    }
    let Some((head, key)) = upload_key(core, board) else { return (Vec::new(), Stored::Sending) };
    let Some(Ok(bytes)) = with_doc(core, board, |b| b.updates_since(&kept)) else { return (Vec::new(), Stored::Sending) };
    if bytes.len() > ref_keep::MAX_ENTRY_BYTES { return (Vec::new(), Stored::TooBig); }
    let Some(entry) = seal(core, board, head.keep_id, KIND_UPDATE, head.epoch, 0, key, bytes) else {
        return (Vec::new(), Stored::Sending);
    };
    let tag = new_tag(core, Tag::Append { board: board.into(), version });
    run(core, board).in_flight = Some(tag);
    (send(board, &ToKeeper::Append { keep: head.keep_id, tag, entry }), Stored::Sending)
}

/// Send comment changes the keeper does not have yet (`KIND_COMMENT_UPDATE`), one `Append` in flight.
fn append_comments(core: &mut Core, board: &str) -> Vec<Effect> {
    if core.board_id.as_deref() != Some(board) { return Vec::new(); }
    let Some(comments) = core.comments.take() else { return Vec::new() };
    let effects = append_comments_of(core, board, &comments);
    core.comments = Some(comments);
    effects
}

fn append_comments_of(core: &mut Core, board: &str, comments: &crate::comments_doc::CommentsDoc) -> Vec<Effect> {
    if !core.keep.comments_cap || comments.is_empty() || !allowed(core, board) { return Vec::new(); }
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
    // The owner stopped saving this board online on this device: its comments stay here too.
    if !allowed(core, board) || !may || online_off(core, board) { return None; }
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
    if doc.len() > ref_keep::MAX_SNAPSHOT_BYTES || min_pending_seq(core, board).is_some() {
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
    if entry::verify_entry(&keep, &entry).is_err() {
        run(core, board).dropped += 1;
        return false;
    }
    if !may {
        match waits_for_access(core, board, &entry.author, comments) {
            Some(rev) => pin_entry(core, board, seq, rev, res),
            None => run(core, board).dropped += 1,
        }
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

/// The access revision an entry of `author` waits for: a keep record made under a newer access revision than this
/// device has gives the author the right (say another owner device let them in while this one was off).
fn waits_for_access(core: &Core, board: &str, author: &[u8; 32], comments: bool) -> Option<u64> {
    let saved = access::record(core, board)?.body.rev;
    newer_records(core, board, saved).find(|(_, acl)| {
        acl.node(author).map(|n| (n.write, n.comment)).or_else(|| acl.link(author).map(|l| (l.write, l.comment)))
            .is_some_and(|(write, comment)| write || (comments && comment))
    }).map(|(head, _)| head.access_rev)
}

/// Hold, do not drop: the cursor stays below `seq` until the access record reaches `rev`, then [`reopen_pinned`]
/// fetches it again.
fn pin_entry(core: &mut Core, board: &str, seq: u64, rev: u64, res: &mut Outcome) {
    let r = run(core, board);
    let first = r.access_pin.is_none();
    r.access_pin = Some(r.access_pin.map_or((seq, rev), |(s, v)| (s.min(seq), v.max(rev))));
    if let Some(s) = r.state.as_mut() { s.head_seq = s.head_seq.max(seq); }
    if first {
        // The entries before it must not share an import with later ones, which may build on this one.
        res.accepted.extend(take_catch_up(core, board).map(|a| Accepted { persist: true, ..a }));
    }
    if let Some(st) = core.keep.boards.get_mut(board) {
        st.after = st.after.min(seq.saturating_sub(1));
    }
    save(core, board);
}

/// Whether entries of `board` wait for a newer access record.
pub(crate) fn pinned(core: &Core, board: &str) -> bool {
    core.keep.run.get(board).is_some_and(|r| r.access_pin.is_some())
}

/// The access record reached the revision the pinned entries wait for: open the copy again from below them.
fn reopen_pinned(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(r) = core.keep.run.get(board) else { return Vec::new() };
    let Some((_, rev)) = r.access_pin.filter(|_| r.opened && !r.pin_reopened) else { return Vec::new() };
    if access::record(core, board).is_none_or(|a| a.body.rev < rev) { return Vec::new(); }
    open(core, board, None, None)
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
    cut!();
    state(core, board).map(|s| s.comments_kept.clone()).unwrap_or_default()
}

/// Held comment entries of `board` went in: advance `st.after` past them, save, and resume any waiting re-seal.
pub(crate) fn held_comments_released(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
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
    cut!();
    let boards: Vec<String> =
        core.keep.run.iter().filter(|(_, r)| !r.catch_up.is_empty()).map(|(b, _)| b.clone()).collect();
    boards.iter().filter_map(|b| take_catch_up(core, b)).map(|a| Accepted { persist: true, ..a }).collect()
}

// ---------- accounts (spec 14.4) ----------

/// Stands in for the token on a connection that signed in by `AccountResume`.
const RESUMED: &str = "resumed";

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

/// Whether the keeper can be told the account now.
fn can_sign_in(core: &Core) -> bool {
    usable_token(core).is_some() || crate::akey::remembered(core)
}

/// Ask the sign-in flow for a fresh token bound to this device, once until the keeper accepts one. Never opens the
/// browser: nobody clicked. Signed out, or no token left: the Share dialog's sign-in button does it.
pub(crate) fn ask_token(core: &mut Core) -> Vec<Effect> {
    cut!();
    let node = core.device.node_id();
    if core.keep.token_asked || core.auth.busy || core.auth.user.is_none() || node.is_empty() { return Vec::new(); }
    core.keep.token_asked = true;
    vec![Effect::Auth(crate::auth::Out::TokenQuiet { nonce: access::identity_nonce(&node) })]
}

/// Before a `Put` of record 1: send `Account` when the keeper counts per account and this connection has none yet.
/// False when there is no token to send.
fn send_account(core: &mut Core, board: &str, effects: &mut Vec<Effect>) -> bool {
    let joins = run(core, board).by_account;
    if core.keep.level == wire::ACCOUNT_OFF || !(joins || owner_device(core, board)) { return true; }
    if run(core, board).account.is_some() { return true; }
    if crate::akey::remembered(core) {
        let sub = core.auth.user.as_ref().map(|u| u.sub.clone()).unwrap_or_default();
        effects.extend(send(board, &ToKeeper::AccountResume { sub }));
        run(core, board).account = Some(RESUMED.to_owned());
        return true;
    }
    let Some(token) = usable_token(core) else { return false };
    effects.extend(send(board, &ToKeeper::Account { token: token.clone() }));
    run(core, board).account = Some(token);
    true
}

/// Record 1 cannot go without a sign-in: no record, status "sign-in needed", and keeping starts again once a
/// token other than `tried` is here.
fn sign_in_needed(core: &mut Core, board: &str, tried: Option<String>) -> Vec<Effect> {
    if let Some(old) = core.keep.boards.get_mut(board).and_then(|s| s.replaces.take()) {
        // Go on with the previous owner's copy; `devsync` tries again.
        core.keep.boards.insert(board.into(), *old);
        core.keep.run.remove(board);
        save(core, board);
        let mut effects = open(core, board, None, None);
        effects.extend(ask_token(core));
        return effects;
    }
    let st = core.keep.boards.entry(board.into()).or_default();
    st.turning_on = false;
    st.record = None;
    st.keys.clear();
    st.problem = wire::REASON_SIGN_IN_NEEDED;
    save(core, board);
    run(core, board).put = None;
    core.keep.sign_in_wait.insert(board.into(), tried);
    background_failed(core, board, wire::REASON_SIGN_IN_NEEDED);
    let mut effects = ask_token(core);
    effects.push(Effect::View);
    effects
}

/// A kept board on an owner device: tell the keeper the account after each (re)connect, so it can count and bind
/// the board. Without a token, ask for one quietly; the board stays kept.
fn account_kept(core: &mut Core, board: &str) -> Vec<Effect> {
    let joins = core.keep.run.get(board).is_some_and(|r| r.by_account);
    if core.keep.level == wire::ACCOUNT_OFF || !(joins || is_kept(core, board) && owner_device(core, board)) {
        return Vec::new();
    }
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
        if found_blocked(core, &board) {
            continue;
        }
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
    cut!();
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
    background_failed(core, board, why);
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
            let unpinned = std::mem::take(&mut r.pin_reopened);
            if unpinned { r.access_pin = None; }
            if let Some(st) = core.keep.boards.get_mut(board) {
                st.last_open_ms = core.device.now_ms();
                st.gone = false;
                if st.problem == wire::REASON_NOT_KEPT { st.problem = 0; }
                let after = st.after;
                // Entries above the pin come again: only those move the cursor now.
                if unpinned { run(core, board).deferred_after = after; }
                save(core, board);
            }
            res.effects.extend(keeper_record(core, board, record));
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
            // Opened before the account was sent on this connection: its answer opens it again.
            if why == wire::REASON_SIGN_IN_NEEDED && core.keep.run.get(board).is_some_and(|r| r.by_account) { return; }
            if why == wire::REASON_NOT_KEPT && trusted(core, board).is_none() {
                if allowed(core, board)
                    && let Some(next) = core.keep.run.get_mut(board).and_then(|r| r.probe.pop_front())
                {
                    res.effects.extend(open_keep(core, board, next, true));
                } else {
                    background_failed(core, board, why);
                    clear_probe(core, board, res);
                }
                return;
            }
            if why == wire::REASON_NOT_KEPT && owner_device(core, board) {
                let at = self::state(core, board).map_or(0, |s| s.last_open_ms);
                if at > 0 && core.device.now_ms().saturating_sub(at) < KEEP_OFF_RETENTION_MS {
                    // A take-down would still be known there: the keeper lost the copy. Forget it, so it can be
                    // founded again.
                    background_failed(core, board, why);
                    forget_tags(core, board);
                    forget_board(core, board);
                    if core.keep.run.remove(board).is_some_and(|r| r.opened) {
                        res.effects.push(out(net::Out::KeepClose { board: board.into() }));
                    }
                    return;
                }
                if let Some(st) = core.keep.boards.get_mut(board) { st.gone = true; }
            }
            set_problem(core, board, why);
            if why == wire::REASON_TURNED_OFF && core.keep.run.remove(board).is_some_and(|r| r.opened) {
                res.effects.push(out(net::Out::KeepClose { board: board.into() }));
            }
        }
        FromKeeper::Record { record, .. } => res.effects.extend(keeper_record(core, board, record)),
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
                res.effects.extend(blob_list(core, board, core.device.now_ms(), false));
            }
        }
        FromKeeper::Hello { v, limits, caps } => {
            res.account.push(FromKeeper::Hello { v, limits: limits.clone(), caps: caps.clone() });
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
        FromKeeper::Account { ok, why } => {
            if ok {
                core.keep.token_asked = false;
                core.keep.reasked = false;
                crate::akey::remember(core, true);
                // The keeper takes the account's proof only on a connection that is signed in: open again.
                let waits = core.keep.run.get(board).filter(|r| r.by_account && r.state.is_none()).map(|r| r.probing);
                if let (Some(probing), Some(keep)) = (waits, current) {
                    res.effects.extend(open_keep(core, board, keep, probing));
                }
            } else if core.keep.run.get(board).is_some_and(|r| r.account.as_deref() == Some(RESUMED)) {
                run(core, board).account = None;
                if matches!(why, wire::REASON_BUSY | wire::REASON_RATE_LIMITED) { return; }
                // The keeper does not know this device any more: go on with a token.
                crate::akey::remember(core, false);
                if !send_account(core, board, &mut res.effects) {
                    res.effects.extend(ask_token(core));
                }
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
        // Answers about the account's boards and cards.
        other => res.account.push(other),
    }
}

/// [`on_record`] for a record the keeper sent: one that cannot be trusted yet is remembered, so entries made under
/// it are held instead of dropped.
fn keeper_record(core: &mut Core, board: &str, rec: SignedKeep) -> Vec<Effect> {
    let parsed = record::verify(&rec).ok();
    let effects = on_record(core, board, rec);
    let Some((cur, _)) = trusted(core, board) else { return effects };
    if let Some(r) = core.keep.run.get_mut(board) {
        r.newer = parsed.filter(|(h, _)| h.keep_id == cur.keep_id && h.rev > cur.rev);
    }
    effects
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
            let kept = {
                let Some(st) = core.keep.boards.get_mut(&board) else { return Vec::new() };
                st.kept = merged(&st.kept, &version);
                st.kept.clone()
            };
            advance_after(core, &board, seq);
            let after = self::state(core, &board).map_or(0, |s| s.after);
            let pending = min_pending_seq(core, &board).is_some();
            save(core, &board);
            crate::library::clear_pending_edits_if_covered(core, &board, &kept);
            let r = run(core, &board);
            r.up = true;
            // An older `Append` answered while a forced one is still out: that one stays in flight.
            if r.in_flight == Some(raw) {
                r.in_flight = None;
            }
            let over = state.log_bytes > KEEP_COMPACT_BYTES
                || state.head_seq.saturating_sub(state.snap_seq) > KEEP_COMPACT_ENTRIES;
            if over && after >= state.head_seq && r.compact.is_none() && !pending {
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
                st.last_open_ms = now;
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
                effects.extend(leave_replaced(core, &board, &record));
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
        Tag::Put { board, .. } if state(core, &board).is_some_and(|s| s.turning_on && s.replaces.is_some())
            && why != wire::REASON_STALE_REV =>
        {
            // No copy of its own: go on with the previous owner's.
            let old = core.keep.boards.get_mut(&board).and_then(|s| s.replaces.take());
            core.keep.run.remove(&board);
            if let Some(old) = old { core.keep.boards.insert(board.clone(), *old); }
            let effects = open(core, &board, None, None);
            // Not a problem of the old copy: edits still go there.
            background_failed(core, &board, why);
            core.keep.own_refused.insert(board, why);
            effects
        }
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
                    // `turn_on` claimed the whole document as kept before any ack. Nothing of record 1 was
                    // accepted, so forget that claim: the reopen below rebuilds `kept` from what the keeper
                    // really holds, and the catch-up resends the rest (review devsync-w1 #1).
                    st.kept.clear();
                    st.comments_kept.clear();
                    st.uploaded.clear();
                    st.after = 0;
                    st.imported = false;
                }
                first
            });
            if first {
                core.keep.durable.get_mut().remove(&board);
            }
            save(core, &board);
            if first && why == wire::REASON_SIGN_IN_NEEDED {
                let tried = core.keep.run.get(&board).and_then(|r| r.account.clone());
                return sign_in_needed(core, &board, tried);
            }
            if why == wire::REASON_NOT_ALLOWED && !first && foreign_owner_unknown(core, &board) {
                // After a transfer the copy still answers to its previous owner. Edits go on there; the record is not
                // tried again before that owner's device changed it.
                let rev = trusted(core, &board).map(|(h, _)| h.rev);
                run(core, &board).refused_on = rev;
                background_failed(core, &board, why);
                return Vec::new();
            }
            if why != wire::REASON_STALE_REV {
                set_problem(core, &board, why);
                return Vec::new();
            }
            // A stale rev: the keeper has a newer record (say its ack was lost when the app quit, or another
            // signer's). Opening again brings it; trusting it reconciles on top of it. After a lost ack of record 1
            // that is this device's own copy.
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
    cut!();
    let now = core.device.now_ms();
    blob_list(core, board, now, false)
}

// Link preflight belongs to the device's upload scheduler. Peer events only see the blob store.
fn blob_list(core: &mut Core, board: &str, now: u64, preflight: bool) -> Vec<Effect> {
    if !allowed(core, board) { return Vec::new(); }
    let closed = core.board_id.as_deref() != Some(board);
    if closed && core.keep.background.as_ref().is_none_or(|bg| bg.board != board) { return Vec::new(); }
    let Some((head, _)) = trusted(core, board) else { return Vec::new() };
    let Some(st) = state(core, board).cloned() else { return Vec::new() };
    let Some(&key) = st.keys.get(&head.epoch) else { return Vec::new() };
    if !core.keep.run.get(board).is_some_and(|r| r.listed_known) { return Vec::new(); }
    let Some(hashes) = board_images(core, board) else { return Vec::new() };
    let r = &core.keep.run[board];
    let known: BTreeSet<String> = if preflight {
        hashes.iter().filter(|hash| {
            let Ok(file) = ref_keep::decode_hex_exact::<32>(hash) else { return false };
            st.keys.values().any(|key| r.listed.contains_key(&blob::blob_id(key, &file)))
        }).map(|hash| (*hash).to_owned()).collect()
    } else {
        BTreeSet::new()
    };
    let uploader = upload_key(core, board).is_some();
    let local_links = local_link_originals(core, board);
    let verified = core.keep.link_verified.get(board);
    // Only the device that made a small copy has it; it is of no use beside its original.
    let (mut copies, mut spare) = (BTreeSet::<String>::new(), BTreeSet::<String>::new());
    if !closed {
        for (asset, file) in crate::small::shown(core) {
            if crate::library::has_blob(core, Some(board), asset) { spare.insert(file.to_owned()); }
            copies.insert(file.to_owned());
        }
    }
    let mut files: Vec<_> = hashes.into_iter().filter_map(|h| {
        let file = ref_keep::decode_hex_exact::<32>(&h.to_ascii_lowercase()).ok()?;
        let have = crate::library::has_blob(core, Some(board), h)
            && (!local_links.contains(h) || verified.is_some_and(|set| set.contains(h)));
        // Background jobs never download bytes. Local links continue reading their source after acknowledgement.
        (have || (!closed && !local_links.contains(h) && !spare.contains(h))).then(|| (h.to_owned(), file, have))
    }).collect();
    if let Some(doc) = core.board.as_ref().filter(|_| !closed) {
        let previews: BTreeSet<_> = doc.items().into_iter()
            .filter_map(|node| node.linked_image.as_ref().map(|link| link.preview.as_str())).collect();
        files.sort_by_key(|(hash, _, _)| !previews.contains(hash.as_str()) && !copies.contains(hash));
    }
    let mut effects = if uploader && preflight {
        crate::linked_images::carry::stage_for_keeper(core, board, &known)
    } else {
        Vec::new()
    };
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
                let due = added.contains(&hash) || first || copies.contains(&hash) || (member && now.saturating_sub(since) >= KEEP_BLOB_GRACE_MS);
                if due {
                    list.push(net::KeptBlob {
                        id: blob::blob_id(&key, &file), key: blob::blob_key(&key, &file), hash, upload: true,
                    });
                }
            }
        }
    }
    if r.sent_blobs.as_ref() != Some(&list) {
        r.sent_blobs = Some(list.clone());
        effects.push(out(net::Out::KeepBlobs { board: board.into(), blobs: list }));
    }
    effects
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
            ..Default::default()
        };
        let head = Head {
            v: 1, keep_id: keep, salt, founder: f, rev: 1, access_rev: 1, epoch: 1, signer: f, signers: owners.clone(), owners,
            keeper: KeeperAddr { node: pk(KEEPER), relay: "https://relay.test".into() }, acl_hash: [0; 32], off: false, moved: None, deleted: false,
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

    /// The next access record, signed by `o`'s device.
    fn access_next(o: &Node, prev: &SignedAccess, edit: impl FnOnce(&mut access::AccessBody)) -> SignedAccess {
        let mut body = prev.body.clone();
        body.rev += 1;
        edit(&mut body);
        let mut bytes = b"miref-board-access-v1\0".to_vec();
        bytes.extend(serde_json::to_vec(&body).unwrap());
        SignedAccess { signature: o.core.device.sign(&bytes), body }
    }

    /// Save the open board and close it, as the library does.
    fn close_board(n: &mut Node) {
        let bytes = n.core.board.take().unwrap().snapshot().unwrap();
        n.core.store.write(&format!("boards/{B}/doc.loro"), &bytes).unwrap();
        n.core.board_id = None;
    }

    fn job(n: &Node) -> BgState { background(&n.core).unwrap().1 }

    fn add_image(n: &mut Node) -> String { add_image_of(n, b"image bytes") }

    fn add_image_of(n: &mut Node, bytes: &[u8]) -> String {
        let bytes = bytes.to_vec();
        let hash = hex(blake3::hash(&bytes).as_bytes());
        n.core.store.write(&format!("boards/{B}/blobs/{hash}"), &bytes).unwrap();
        let mut item = crate::tool::place(crate::tool::Tool::Rectangle, [10., 10.], 1., 0).unwrap();
        item.kind = Kind::Image;
        item.id = n.core.board.as_mut().unwrap().new_id();
        item.asset = Some(hash.clone());
        n.core.board.as_mut().unwrap().commit(Command::Put { items: vec![item] }).unwrap();
        hash
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn linked_owner() -> (Node, std::path::PathBuf, String, String) {
        use crate::linked_images::{LinksFile, LinkEntry, StoredPath};
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let mut o = owner_with(&[]);
        o.core.set_capabilities(crate::Capabilities::all());
        let original = b"test original";
        let preview = b"test preview";
        let hash = hex(blake3::hash(original).as_bytes());
        let p = hex(blake3::hash(preview).as_bytes());
        let path = std::env::temp_dir().join(format!(
            "miref-keeper-source-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::write(&path, original).unwrap();
        let mut node = crate::library::item("image", Kind::Image, 0.0, 0.0);
        let binding = "0123456789abcdef-1";
        node.asset = Some(hash.clone());
        node.linked_image = Some(ref_editor::LinkedImage { for_asset: hash.clone(), preview: p.clone(), binding: binding.into() });
        o.core.board.as_mut().unwrap().commit(Command::Put { items: vec![node] }).unwrap();
        let mut file = LinksFile::default();
        file.links.insert(binding.into(), LinkEntry {
            item: "image".into(), asset: hash.clone(), preview: p.clone(),
            path: StoredPath::from_path(&path), name: "linked.png".into(), size: original.len() as u64, mtime: 0,
        });
        crate::linked_images::write_links(&o.store, B, &file).unwrap();
        o.store.write(&crate::library::blob_path(Some(B), &p).unwrap(), preview).unwrap();
        (o, path, hash, p)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn closed_link_upload_uses_its_own_record_and_only_drops_h_after_keeper_ack() {
        use crate::linked_images::import::read_originals;
        for available in [true, false] {
            let (mut o, source, hash, preview) = linked_owner();
            close_board(&mut o);
            // Another board is foreground when the linked board is read and when Keeper acks.
            o.core.board_id = Some("foreground".into());
            o.core.board = Some(shared_board());
            let fx = background_start(&mut o.core, B, Job::Upload).unwrap();
            let (tag, keep, _, _) = puts(&fx).remove(0);
            let work = fx.iter().find_map(|effect| match effect {
                Effect::ReadLinkedOriginals(job) => Some(job),
                _ => None,
            }).unwrap();
            assert_eq!(work.items[0].path.as_deref(), Some(source.as_path()));
            let path = crate::library::blob_path(Some(B), &hash).unwrap();
            assert!(!o.store.exists(&path));
            if !available { std::fs::remove_file(&source).unwrap(); }
            let done = read_originals(work, &o.store, || false).unwrap();
            crate::linked_images::on_event_originals(&mut o.core, done);
            assert_eq!(o.store.exists(&path), available);
            assert_eq!(sync::pending_uploads_for(&o.core, B).contains(&hash), available);
            o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
            let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false }).effects;
            let uploads: Vec<_> = fx.iter().flat_map(|effect| match effect {
                Effect::Net(net::Out::KeepBlobs { blobs, .. }) => blobs.iter().map(|blob| blob.hash.as_str()).collect(),
                _ => Vec::new(),
            }).collect();
            assert!(uploads.contains(&preview.as_str()), "{fx:?}");
            assert_eq!(uploads.contains(&hash.as_str()), available);
            if available {
                assert!(o.store.exists(&path), "a scheduled upload still holds H");
                sync::on_net(&mut o.core, net::In::KeptBlob { board: B.into(), hash: hash.clone(), ok: true, ct_hash: [1; 32] });
                assert!(!o.store.exists(&path));
                assert!(!sync::pending_uploads_for(&o.core, B).contains(&hash));
                assert_eq!(std::fs::read(&source).unwrap(), b"test original");
                std::fs::remove_file(source).unwrap();
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn direct_keep_on_net_kept_blob_drops_pending_upload_and_link_only_original() {
        use crate::linked_images::import::read_originals;
        let (mut o, source, hash, _) = linked_owner();
        close_board(&mut o);
        let fx = background_start(&mut o.core, B, Job::Upload).unwrap();
        let work = fx.iter().find_map(|effect| match effect {
            Effect::ReadLinkedOriginals(job) => Some(job),
            _ => None,
        }).unwrap();
        let done = read_originals(work, &o.store, || false).unwrap();
        crate::linked_images::on_event_originals(&mut o.core, done);
        let path = crate::library::blob_path(Some(B), &hash).unwrap();
        assert!(o.store.exists(&path));
        assert!(sync::pending_uploads_for(&o.core, B).contains(&hash));
        on_net(&mut o.core, net::In::KeptBlob { board: B.into(), hash: hash.clone(), ok: true, ct_hash: [2; 32] });
        assert!(!o.store.exists(&path));
        assert!(!sync::pending_uploads_for(&o.core, B).contains(&hash));
        std::fs::remove_file(source).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn missing_link_refuses_manual_host_before_join_or_doc_changes() {
        let (mut o, source, _, _) = linked_owner();
        let before = o.core.board.as_ref().unwrap().version();
        std::fs::remove_file(source).unwrap();
        let fx = sync::host(&mut o.core, B);
        let [Effect::ReadLinkedOriginals(work)] = fx.as_slice() else { panic!("{fx:?}") };
        let done = crate::linked_images::import::read_originals(work, &o.store, || false).unwrap();
        let fx = crate::linked_images::on_event_originals(&mut o.core, done);
        assert!(matches!(fx.as_slice(), [Effect::Error(message)] if message.contains("linked.png")));
        assert_eq!(o.core.board.as_ref().unwrap().version(), before);
        assert!(!o.core.sync.sessions.contains_key(B));
        assert_eq!(o.access().body.rev, 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn shared_board_can_undo_embedding_without_reading_the_source_again() {
        let (mut o, source, hash, _) = linked_owner();
        assert!(!crate::linked_images::is_shared(&o.core, B));
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let [Effect::ReadLinkedOriginals(work)] = fx.as_slice() else { panic!("{fx:?}") };
        assert!(o.access().body.links.is_empty());
        let done = crate::linked_images::import::read_originals(work, &o.store, || false).unwrap();
        let fx = crate::linked_images::on_event_originals(&mut o.core, done);
        assert!(fx.iter().any(|effect| matches!(effect, Effect::Copy(_))), "{fx:?}");
        assert!(crate::linked_images::is_shared(&o.core, B));
        assert!(o.core.board.as_ref().unwrap().committed("image").unwrap().linked_image.is_none());
        std::fs::remove_file(source).unwrap();
        o.core.commit_board(Command::Undo);
        let image = o.core.board.as_ref().unwrap().committed("image").unwrap();
        assert!(image.linked_image.is_some());
        assert_eq!(crate::linked_images::require_original(&o.core, B, image).unwrap(), b"test original");
        let roots = crate::linked_images::retention(&o.core, B).unwrap();
        assert!(roots.needs_blob(&hash));
        assert!(!crate::linked_images::link_allowed(&o.core, B));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn guest_link_refuses_a_missing_source_before_publication() {
        let (mut o, source, _, _) = linked_owner();
        let before = o.core.board.as_ref().unwrap().revision();
        std::fs::remove_file(source).unwrap();
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let [Effect::ReadLinkedOriginals(work)] = fx.as_slice() else { panic!("{fx:?}") };
        let done = crate::linked_images::import::read_originals(work, &o.store, || false).unwrap();
        let fx = crate::linked_images::on_event_originals(&mut o.core, done);
        assert!(matches!(fx.as_slice(), [Effect::Error(message)] if message.contains("linked.png") && message.contains("Find")));
        assert_eq!(o.access().body.rev, 1);
        assert_eq!(o.core.board.as_ref().unwrap().revision(), before);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn guest_link_ignores_a_worker_result_after_the_board_changes() {
        let (mut o, source, _, _) = linked_owner();
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let [Effect::ReadLinkedOriginals(work)] = fx.as_slice() else { panic!("{fx:?}") };
        let done = crate::linked_images::import::read_originals(work, &o.store, || false).unwrap();
        std::fs::remove_file(source).unwrap();
        o.core.commit_board(Command::Put { items: vec![crate::library::item("added", Kind::Note, 0.0, 0.0)] });
        let fx = crate::linked_images::on_event_originals(&mut o.core, done);
        assert!(matches!(fx.as_slice(), [Effect::Error(message)] if message == "The board changed. Try again."));
        assert_eq!(o.access().body.rev, 1);
        assert!(o.core.board.as_ref().unwrap().committed("image").unwrap().linked_image.is_some());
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
        assert!(!answers(&g.core, B));
        g.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        assert!(answers(&g.core, B));
        assert_eq!(g.key(1), o.key(1), "the key comes from the link's sealed copy");
        assert_eq!(link_role(&g.core, B), None);
        assert!(g.core.waiting_for_access());
        let pill = |core: &Core| crate::panels::toasts::build(core).is_some_and(|tree| tree.find("toasts:access-wait").is_some());
        assert!(pill(&g.core));
        let res = give_entry(&mut g, &rec, 1, snap.clone());
        g.core.board = Some(Board::from_snapshot(&res.accepted[0].doc, 9).unwrap());
        assert_eq!(link_role(&g.core, B), Some(Role::Editor));
        assert!(!g.core.waiting_for_access() && g.core.board_visible() && writer(&g.core, B));
        assert!(!pill(&g.core), "the board is there: nothing to wait for");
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
        assert_eq!(err.to_string(), "Turn on Internet to keep this board online.");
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

    // Review devsync-w1 #1: record 1 was stored but its ack lost, the board was edited, and the next record 1 is
    // refused as stale. Nothing of the second record 1 was accepted, so this device must not believe the keeper
    // holds the edit: `kept` is cleared and rebuilt from the keeper's copy on open.
    #[test]
    fn a_first_put_refused_as_stale_forgets_the_kept_version_it_claimed() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let fx = turn_on(&mut o.core, B).unwrap();
        let (_, keep, rec1, _) = puts(&fx).remove(0);
        assert!(!o.st().kept.is_empty(), "turn_on claims the document");
        // The ack of record 1 is lost; the user edits; record 1 goes out again and the keeper says stale.
        o.edit("after the lost ack");
        let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        let (tag, _, _, _) = puts(&fx).remove(0);
        let fx = o.frame(FromKeeper::Nack { tag, why: wire::REASON_STALE_REV }).effects;
        assert_eq!(opens(&fx).len(), 1, "{fx:?}");
        assert!(o.st().kept.is_empty() && o.st().after == 0, "no claim survives the refusal");
        assert!(!acked(&o.core, B), "the edit is not on the keeper yet");
        o.frame(FromKeeper::Opened { keep, record: rec1, state: kstate(1, 1) });
        assert!(!acked(&o.core, B), "the keeper's copy is older than the board: the edit must still go up");
    }

    // 20
    #[test]
    fn d8_probe_tries_up_to_8_signer_candidates_and_clears_without_problem() {
        // Two owner devices: the founder is the second candidate in probe order. The recovery key is never probed.
        let o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let salt = keys::keep_salt(B);
        let two = access_next(&o, &o.access(), |b| b.members[0].nodes.push(id(12)));
        let owners = keys_of(access::owner_nodes(&two.body));
        assert_eq!(owners.len(), 2);
        let recovered = access_next(&o, &two, |b| b.recovery = vec![id(40)]);
        let first_id = keys::keep_id(&salt, &owners[0]);
        let second_id = keys::keep_id(&salt, &owners[1]);
        let founder_sk = if owners[1] == pk(7) { sk(7) } else { sk(12) };
        let rec = first_record(&founder_sk, B, owners.clone(), &[pk(7), pk(8)]);
        assert_eq!(head(&rec).keep_id, second_id);

        let mut m = Node::new(8);
        m.give(&o.id(), &recovered);
        assert_eq!(probe_candidates(&m.core, B, None, None), [first_id, second_id]);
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
                ..Default::default()
            };
            let head = Head {
                v: 1, keep_id: keep, salt, founder, rev: 999, access_rev: 1, epoch: 1, signer: pk(11),
                signers: vec![pk(7), pk(11)], owners,
                keeper: KeeperAddr { node: pk(KEEPER), relay: "https://relay.test".into() },
                acl_hash: [0; 32], off, moved: None, deleted: false,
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
        fx.iter().any(|e| matches!(e, Effect::Auth(crate::auth::Out::Token { .. } | crate::auth::Out::TokenQuiet { .. })))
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

    // ---------- devsync-engine ----------

    /// An editor device (seed 8) one access revision behind the keep record that lets seed 9 in.
    fn behind_by_one() -> (Node, Node, SignedKeep) {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let link = new_link(&mut o, Role::Editor, false);
        let (rec1, _) = keep_on(&mut o);
        let mut m = Node::new(8);
        m.give(&o.id(), &o.access());
        m.copy_of(&o);
        m.peer(&rec1);
        m.frame(FromKeeper::Opened { keep: head(&rec1).keep_id, record: rec1.clone(), state: kstate(1, 1) });
        assert!(!behind(&m.core, B));
        let (_, _, rec2, _) = puts(&join(&mut o, &link, 9)).remove(0);
        m.frame(FromKeeper::Record { keep: head(&rec2).keep_id, record: rec2.clone() });
        assert!(behind(&m.core, B));
        (o, m, rec2)
    }

    fn dropped(n: &Node) -> u64 { n.core.keep.run[B].dropped }

    #[test]
    fn entries_wait_for_the_access_record_instead_of_being_dropped() {
        let (o, mut m, rec) = behind_by_one();
        let bck = m.key(1);
        let by = |seed: u8, doc: &[u8]| entry_by(&sk(seed), &rec, 1, &bck, doc.to_vec());
        let keep = head(&rec).keep_id;
        assert_eq!(give_entry(&mut m, &rec, 2, by(7, b"a")).accepted.len(), 1);
        assert!(give_entry(&mut m, &rec, 3, by(9, b"b")).accepted.is_empty());
        assert_eq!(give_entry(&mut m, &rec, 4, by(7, b"c")).accepted.len(), 1, "later entries still come in");
        assert_eq!((m.st().after, dropped(&m)), (2, 0));

        // This device's own edit goes up; its ack neither passes the pin nor plans a compaction.
        m.edit("mine");
        let (tag, _) = appends(&m.ticks(300)).remove(0);
        m.frame(FromKeeper::Ack { tag, seq: 5, state: wire::State { log_bytes: KEEP_COMPACT_BYTES + 1, ..kstate(5, 1) } });
        assert_eq!(compacts(&m.ticks(KEEP_COMPACT_JITTER_MS + 200)), 0);
        assert_eq!(m.st().after, 2);
        doc_current(&m.core, B); // the board file is saved
        let saved: State = serde_json::from_slice(&m.store.read(&format!("keep/{B}.json")).unwrap()).unwrap();
        assert_eq!(saved.after, 2, "a restart fetches it again");

        // What can never be accepted is dropped as before.
        let mut forged = by(9, b"x");
        forged.sig[0] ^= 1;
        give_entry(&mut m, &rec, 6, forged);
        give_entry(&mut m, &rec, 7, by(40, b"stranger"));
        assert_eq!(dropped(&m), 2);

        // The transport reconnects on its own cursor: the pin stays.
        on_net(&mut m.core, net::In::KeeperDown { board: B.into() });
        m.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(7, 1) });
        assert!(pinned(&m.core, B));

        // The access record arrives: opened again from the pin, and everything from there goes in.
        let msg = serde_json::to_vec(&serde_json::json!({ "record": o.access() })).unwrap();
        let fx = access::on_message(&mut m.core, B, &o.id(), &msg).unwrap();
        assert_eq!(opens(&fx).iter().map(|o| o.2).collect::<Vec<_>>(), [2]);
        assert!(opens(&tick(&mut m.core)).is_empty(), "once");
        m.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(5, 1) });
        assert!(!pinned(&m.core, B));
        give_entry(&mut m, &rec, 3, by(9, b"b"));
        give_entry(&mut m, &rec, 4, by(7, b"c"));
        let last = give_entry(&mut m, &rec, 5, by(8, b"d")).accepted.remove(0);
        assert_eq!((last.earlier, last.doc), (vec![b"b".to_vec(), b"c".to_vec()], b"d".to_vec()));
        assert_eq!((m.st().after, dropped(&m)), (5, 2));
    }

    #[test]
    fn an_edit_that_builds_on_a_waiting_one_is_no_error_and_comes_in_with_it() {
        let (o, mut m, rec) = behind_by_one();
        let bck = m.key(1);
        let mut other = Board::from_snapshot(&o.core.board.as_ref().unwrap().snapshot().unwrap(), 9).unwrap();
        let v0 = other.version();
        other.commit(Command::Rename { title: "Nine".into() }).unwrap();
        let (v1, nine) = (other.version(), other.updates_since(&v0).unwrap());
        let mut seven = Board::from_snapshot(&other.snapshot().unwrap(), 77).unwrap();
        seven.commit(Command::Rename { title: "Seven".into() }).unwrap();
        let on_it = seven.updates_since(&v1).unwrap();
        let give = |m: &mut Node, seq, seed, doc: &[u8]| {
            let entry = entry_by(&sk(seed), &rec, 1, &bck, doc.to_vec());
            let bytes = wire::encode(&FromKeeper::Entry { keep: head(&rec).keep_id, seq, entry }).unwrap();
            sync::on_net(&mut m.core, net::In::KeeperFrame { board: B.into(), bytes })
        };
        give(&mut m, 2, 9, &nine);
        let fx = give(&mut m, 3, 7, &on_it);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!((m.core.board.as_ref().unwrap().title(), m.st().after), ("Shared", 1));
        m.give(&o.id(), &o.access());
        m.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(3, 1) });
        give(&mut m, 2, 9, &nine);
        give(&mut m, 3, 7, &on_it);
        assert_eq!((m.core.board.as_ref().unwrap().title(), m.st().after), ("Seven", 3));
    }

    #[test]
    fn a_catch_up_is_cut_at_the_pin_so_earlier_entries_are_not_lost() {
        let (_, mut m, rec) = behind_by_one();
        let bck = m.key(1);
        m.frame(FromKeeper::Opened { keep: head(&rec).keep_id, record: rec.clone(), state: kstate(4, 1) });
        assert!(give_entry(&mut m, &rec, 2, entry_by(&sk(7), &rec, 1, &bck, b"a".to_vec())).accepted.is_empty());
        let res = give_entry(&mut m, &rec, 3, entry_by(&sk(9), &rec, 1, &bck, b"b".to_vec()));
        assert_eq!(res.accepted.iter().map(|a| a.doc.clone()).collect::<Vec<_>>(), [b"a".to_vec()]);
        let res = give_entry(&mut m, &rec, 4, entry_by(&sk(7), &rec, 1, &bck, b"c".to_vec()));
        assert!(res.accepted[0].earlier.is_empty());
        assert_eq!(m.st().after, 2);
    }

    #[test]
    fn entries_wait_also_while_the_keepers_newer_record_is_not_trusted() {
        // An owner device added at access 2 signs the keep record of access 3: access 1 knows neither.
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let (rec1, _) = keep_on(&mut o);
        let mut m = Node::new(8);
        m.give(&o.id(), &o.access());
        m.copy_of(&o);
        m.peer(&rec1);
        let (bck, base) = (m.key(1), o.access().body.rev);
        let rec2 = signed_next(&rec1, &sk(7), |h, a| {
            h.access_rev = base + 1;
            h.owners.push(pk(9));
            h.signers.push(pk(9));
            a.nodes.push(NodeEntry { key: pk(9), write: true, comment: false, expires_ms: None, wrap: keys::seal(&pk(9), &h.keep_id, 1, &bck).unwrap() });
        });
        let rec3 = signed_next(&rec2, &sk(9), |h, _| h.access_rev = base + 2);
        m.frame(FromKeeper::Opened { keep: head(&rec1).keep_id, record: rec3.clone(), state: kstate(2, 1) });
        assert_eq!(m.st().rev, 1, "not trusted");
        assert!(behind(&m.core, B));
        assert!(give_entry(&mut m, &rec3, 2, entry_by(&sk(9), &rec3, 1, &bck, b"b".to_vec())).accepted.is_empty());
        assert_eq!((dropped(&m), pinned(&m.core, B)), (0, true));
    }

    /// Owner devices 7 and 9, manager 10, editor 8; the keep record of 7 trusted on device `seed`.
    fn kept_on(seed: u8) -> (Node, Node, SignedKeep) {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor), ("Minh Le", 10, Role::Manager)]);
        let next = access_next(&o, &o.access(), |b| b.members[0].nodes.push(id(9)));
        let me = o.id();
        o.give(&me, &next);
        let (rec, _) = keep_on(&mut o);
        let mut n = Node::new(seed);
        n.give(&me, &o.access());
        n.peer(&rec);
        assert!(is_kept(&n.core, B));
        (o, n, rec)
    }

    #[test]
    fn an_owners_take_down_marks_the_board_on_the_other_owner_devices_only() {
        let off = |rec: &SignedKeep, moved| signed_next(rec, &sk(7), |h, _| { h.off = true; h.moved = moved; });
        for (seed, moved, marked) in [(9, None, true), (9, Some([3; 16]), false), (8, None, false), (10, None, false)] {
            let (_, mut n, rec) = kept_on(seed);
            n.peer(&off(&rec, moved));
            assert!(!is_kept(&n.core, B));
            assert_eq!(online_off(&n.core, B), marked, "device {seed}, moved {moved:?}");
            assert_eq!(found_blocked(&n.core, B), marked);
        }
        // The device that runs it, with the settings it had.
        let (mut o, _, _) = kept_on(9);
        take_down(&mut o.core, B, false).unwrap();
        assert!(online_off(&o.core, B));

        // An active copy of an owner clears it; the same "off" coming back from a slow peer sets it again.
        let (_, mut n, rec) = kept_on(9);
        let gone_off = off(&rec, None);
        n.peer(&gone_off);
        n.peer(&rec);
        assert!(is_kept(&n.core, B) && !online_off(&n.core, B));
        n.peer(&gone_off);
        assert!(online_off(&n.core, B));
        // The user turns it on here: that "off" no longer counts, a later one does.
        set_online_off(&n.core, B, false);
        n.peer(&gone_off);
        assert!(!online_off(&n.core, B));
        n.peer(&rec);
        n.peer(&signed_next(&rec, &sk(7), |h, a| { h.off = true; a.seal_vv.clear(); }));
        assert!(online_off(&n.core, B));
    }

    #[test]
    fn guests_learn_that_the_owner_deleted_the_board_and_not_when_it_only_went_offline() {
        let off = |rec: &SignedKeep, deleted| signed_next(rec, &sk(7), |h, _| { h.off = true; h.deleted = deleted; });
        // 8 is a guest, 9 another device of the owner.
        for (seed, deleted, told) in [(8, true, true), (8, false, false), (9, true, false)] {
            let (_, mut n, rec) = kept_on(seed);
            n.peer(&off(&rec, deleted));
            assert_eq!(deleted_by_owner(&n.core, B), told, "device {seed}, deleted {deleted}");
        }
        // A manager may keep the copy up to date, not say that the board is gone.
        let (_, mut n, rec) = kept_on(8);
        n.peer(&signed_next(&rec, &sk(8), |h, _| { h.off = true; h.deleted = true; }));
        assert!(!deleted_by_owner(&n.core, B));
        // Nor may someone who has given the board away, though the old copy still names them.
        let (o, mut g, rec2) = kept_on(8);
        let given = access_next(&o, &o.access(), |b| {
            for m in &mut b.members {
                m.role = match m.role { Role::Owner => Role::Manager, Role::Manager => Role::Owner, other => other };
            }
        });
        g.give(&o.id(), &given);
        assert!(!is_owner_key(&access::record(&g.core, B).unwrap(), &pk(7)));
        g.peer(&off(&rec2, true));
        assert!(!deleted_by_owner(&g.core, B));
        // Shared again: the note goes.
        n.peer(&off(&rec, true));
        assert!(deleted_by_owner(&n.core, B));
        n.peer(&rec);
        assert!(!deleted_by_owner(&n.core, B));
    }

    #[test]
    fn an_old_link_of_a_deleted_board_says_so() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let (rec, _) = keep_on(&mut o);
        let id = head(&rec).keep_id;
        let off = signed_next(&rec, &sk(7), |h, _| { h.off = true; h.deleted = true; });
        let mut g = Node::new(9);
        open(&mut g.core, B, Some(id), None);
        g.frame(FromKeeper::Record { keep: id, record: off.clone() });
        g.frame(FromKeeper::Refused { keep: id, why: wire::REASON_TURNED_OFF });
        g.frame(FromKeeper::Heads { keep: id, heads: vec![(rec.head.clone(), rec.sig), (off.head.clone(), off.sig)] });
        assert!(deleted_by_owner(&g.core, B));
        assert_eq!(crate::panels::share::guest_state(&g.core, B).heading, "This board was deleted");
    }

    #[test]
    fn a_held_take_down_marks_the_board_once_its_signer_is_known() {
        let (mut o, mut n, rec) = kept_on(9);
        let next = access_next(&o, &o.access(), |b| b.members[0].nodes.push(id(12)));
        let rec2 = signed_next(&rec, &sk(7), |h, _| { h.owners.push(pk(12)); h.signers.push(pk(12)); h.access_rev += 1; });
        n.peer(&rec2);
        n.peer(&signed_next(&rec2, &sk(12), |h, _| h.off = true));
        assert!(is_kept(&n.core, B) && !online_off(&n.core, B));
        let me = o.id();
        o.give(&me, &next);
        n.give(&me, &next);
        assert!(!is_kept(&n.core, B) && online_off(&n.core, B));
    }

    #[test]
    fn automatic_uploads_are_blocked_by_never_the_switch_and_a_take_down() {
        let mut o = owner();
        assert!(!found_blocked(&o.core, B));
        for (never, keep, off, blocked) in [
            (true, None, false, true), (true, Some(true), false, false), (false, Some(false), false, true),
            (false, None, true, true), (false, Some(true), true, true), (false, Some(true), false, false),
        ] {
            o.core.settings.set("keepDefault", Value::Text(if never { "never" } else { "ask" }.into())).unwrap();
            sync::set_config(&o.core, B, &sync::BoardSyncConfig { keep, online_off: off, ..Default::default() }).unwrap();
            assert_eq!(found_blocked(&o.core, B), blocked, "never {never}, switch {keep:?}, off {off}");
        }
    }

    #[test]
    fn turning_keeping_or_sharing_on_by_hand_clears_the_take_down() {
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        set_online_off(&o.core, B, true);
        turn_on(&mut o.core, B).unwrap();
        assert!(!online_off(&o.core, B));
        for (lan, left) in [(false, false), (true, true)] {
            let mut o = owner();
            shared(&mut o.core, &id(8), Role::Editor);
            sync::set_config(&o.core, B, &sync::BoardSyncConfig { lan, online_off: true, ..Default::default() }).unwrap();
            sync::host(&mut o.core, B);
            assert_eq!(online_off(&o.core, B), left, "hosting again on its own (lan {lan}) is not a user action");
        }
    }

    #[test]
    fn a_copy_the_keeper_lacks_is_forgotten_when_seen_lately_else_gone() {
        for (seed, away, forgotten) in [(9, KEEP_OFF_RETENTION_MS - 1, true), (9, KEEP_OFF_RETENTION_MS, false), (8, 1, false)] {
            let (_, mut n, rec) = kept_on(seed);
            let keep = head(&rec).keep_id;
            n.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
            n.wait(away);
            let fx = n.frame(FromKeeper::Refused { keep, why: wire::REASON_NOT_KEPT }).effects;
            assert_eq!((is_kept(&n.core, B), closes(&fx)), (!forgotten, forgotten), "device {seed} away {away}");
            assert_eq!(gone(&n.core, B), seed == 9 && !forgotten);
        }
        // Turning it on by hand founds it again.
        let mut o = owner();
        shared(&mut o.core, &id(8), Role::Editor);
        let (rec, _) = keep_on(&mut o);
        o.wait(KEEP_OFF_RETENTION_MS);
        o.frame(FromKeeper::Refused { keep: head(&rec).keep_id, why: wire::REASON_NOT_KEPT });
        assert!(gone(&o.core, B));
        assert_eq!(puts(&turn_on(&mut o.core, B).unwrap()).len(), 1);
        assert!(!gone(&o.core, B));
    }

    /// Owner with a closed, shared board holding two images.
    fn closed_owner() -> (Node, Vec<String>) {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let images = vec![add_image(&mut o), add_image_of(&mut o, b"another image")];
        close_board(&mut o);
        (o, images)
    }

    #[test]
    fn a_closed_board_is_uploaded_with_its_images_and_closed_again() {
        let (mut o, images) = closed_owner();
        let fx = background_start(&mut o.core, B, Job::Upload).unwrap();
        assert!(matches!(fx[0], Effect::Net(net::Out::Start { ref board, .. }) if board == B), "{fx:?}");
        assert_eq!(job(&o), BgState::Opening);
        let (tag, keep, rec, snap) = puts(&fx).remove(0);
        assert!(background_start(&mut o.core, "board-2", Job::Session).is_err(), "one at a time");
        let fx = o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) }).effects;
        assert_eq!((job(&o), closes(&fx)), (BgState::Uploading, false));
        o.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        let fx = o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false }).effects;
        let mut sent = uploads(&fx);
        sent.sort();
        let mut want = images.clone();
        want.sort();
        assert_eq!(sent, want);
        let up = |o: &mut Node, hash: &String| {
            on_net(&mut o.core, net::In::KeptBlob { board: B.into(), hash: hash.clone(), ok: true, ct_hash: [5; 32] }).effects
        };
        assert!(!closes(&up(&mut o, &images[0])));
        assert_eq!(job(&o), BgState::Uploading);
        let fx = up(&mut o, &images[1]);
        assert!(closes(&fx) && fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Leave { .. }))), "{fx:?}");
        assert_eq!(job(&o), BgState::Done);
        assert!(is_kept(&o.core, B) && !keeper_bound(&o.ticks(60_000)), "nothing goes on after it");
        assert!(background_end(&mut o.core).is_empty() && background(&o.core).is_none());

        // Another device opens and reads the copy.
        let mut m = Node::new(8);
        m.give(&id(7), &o.access());
        m.core.board_id = Some(B.into());
        m.peer(&rec);
        m.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        let res = give_entry(&mut m, &rec, 1, snap.unwrap());
        assert_eq!(Board::from_snapshot(&res.accepted[0].doc, 1).unwrap().items().len(), 2);
    }

    #[test]
    fn an_answer_after_the_close_does_not_stop_the_next_upload() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let (rec, _) = keep_on(&mut o);
        let keep = keep_id(&o.core, B).unwrap();
        close(&mut o.core, B);
        o.core.board.as_mut().unwrap().commit(ref_editor::Command::Rename { title: "Later".into() }).unwrap();
        o.frame(FromKeeper::Opened { keep, record: rec.clone(), state: kstate(1, 1) });
        assert!(!o.core.keep.run.contains_key(B));
        open(&mut o.core, B, None, None);
        let mut fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects;
        fx.extend(o.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) }).effects);
        fx.extend(o.ticks(20_000));
        assert!(!appends(&fx).is_empty());
    }

    #[test]
    fn comments_of_a_closed_board_go_up_with_it() {
        let (mut o, _) = closed_owner();
        let mut doc = crate::comments_doc::CommentsDoc::new(B, None).unwrap();
        doc.set_style("item", Default::default()).unwrap();
        o.core.store.write(&format!("boards/{B}/comments.loro"), &doc.snapshot().unwrap()).unwrap();
        o.core.keep.comments_cap = true;
        let (tag, ..) = puts(&background_start(&mut o.core, B, Job::Upload).unwrap()).remove(0);
        let fx = o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) }).effects;
        assert_eq!(appends(&fx).iter().map(|(_, e)| e.kind).collect::<Vec<_>>(), [KIND_COMMENT_UPDATE]);
    }

    #[test]
    fn a_background_session_lets_the_caller_put_a_record() {
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        let (rec, _) = keep_on(&mut o);
        close(&mut o.core, B);
        close_board(&mut o);
        let fx = background_start(&mut o.core, B, Job::Session).unwrap();
        assert_eq!((opens(&fx).len(), job(&o)), (1, BgState::Opening));
        let keep = head(&rec).keep_id;
        o.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) });
        assert_eq!(job(&o), BgState::Ready);
        let fx = access::create_link(&mut o.core, B, Role::Viewer, false).unwrap();
        let (tag, _, rec2, snap) = puts(&fx).remove(0);
        assert!(snap.is_none());
        o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(1, 1) });
        assert_eq!((o.st().rev, job(&o)), (head(&rec2).rev, BgState::Ready));
        assert!(closes(&background_end(&mut o.core)) && background(&o.core).is_none());
    }

    #[test]
    fn a_background_job_is_refused_or_fails_cleanly() {
        let mut open = owner_with(&[]);
        assert!(background_start(&mut open.core, B, Job::Upload).is_err(), "the open board");
        let (mut o, _) = closed_owner();
        assert!(background_start(&mut o.core, B, Job::Session).is_err(), "not kept");
        set_online_off(&o.core, B, true);
        assert!(background_start(&mut o.core, B, Job::Upload).is_err(), "taken down");
        set_online_off(&o.core, B, false);

        // Too big: nothing is sent.
        SNAPSHOT_CAP.with(|c| c.set(10));
        let fx = background_start(&mut o.core, B, Job::Upload).unwrap();
        SNAPSHOT_CAP.with(|c| c.set(ref_keep::MAX_SNAPSHOT_BYTES));
        assert_eq!((fx, job(&o)), (vec![Effect::View], BgState::Failed(wire::REASON_OVER_LIMIT)));

        // Every refusal of record 1 ends it, and the transport is released.
        for why in [wire::REASON_OVER_LIMIT, wire::REASON_SIGN_IN_NEEDED, wire::REASON_BUSY, wire::REASON_TURNED_OFF] {
            let (tag, ..) = puts(&background_start(&mut o.core, B, Job::Upload).unwrap()).remove(0);
            let fx = o.frame(FromKeeper::Nack { tag, why }).effects;
            assert_eq!((job(&o), closes(&fx)), (BgState::Failed(why), true));
            assert!(!keeper_bound(&o.ticks(60_000)) && !is_kept(&o.core, B));
        }

        // Signed out with a keeper that counts per account.
        o.core.keep.level = wire::ACCOUNT_NEEDED;
        assert!(puts(&background_start(&mut o.core, B, Job::Upload).unwrap()).is_empty());
        assert_eq!(job(&o), BgState::Failed(wire::REASON_SIGN_IN_NEEDED));
        assert!(o.core.keep.sign_in_wait.is_empty());
    }

    // Review devsync-w1 #2: the keeper already had record 1 (lost ack) but not the board as it is on disk now. The job
    // sends the missing changes from the file and is not done before the keeper acknowledged them.
    #[test]
    fn a_closed_upload_sends_the_files_changes_the_keeper_lacks_before_it_is_done() {
        // No images, so only the document decides when the job is done.
        let mut o = owner_with(&[("Ana Nguyen", 8, Role::Editor)]);
        close_board(&mut o);
        let (tag, keep, rec, _) = puts(&background_start(&mut o.core, B, Job::Upload).unwrap()).remove(0);
        o.frame(FromKeeper::Nack { tag, why: wire::REASON_STALE_REV });
        // The board was edited after the copy the keeper holds (its record 1 ack was lost before the edit).
        let path = format!("boards/{B}/doc.loro");
        let mut doc = Board::from_snapshot(&o.store.read(&path).unwrap(), 7).unwrap();
        doc.commit(Command::Rename { title: "edited before closing".into() }).unwrap();
        o.store.write(&path, &doc.snapshot().unwrap()).unwrap();
        o.core.keep.versions.borrow_mut().remove(B);
        let fx = o.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) }).effects;
        assert_eq!(job(&o), BgState::Uploading);
        let sent = appends(&fx);
        assert_eq!(sent.len(), 1, "the file's changes go up: {fx:?}");
        o.frame(FromKeeper::Blobs { keep, ids: vec![], more: false });
        tick(&mut o.core);
        assert_eq!(job(&o), BgState::Uploading, "not done while the Append is unanswered");
        o.frame(FromKeeper::Ack { tag: sent[0].0, seq: 2, state: kstate(2, 1) });
        tick(&mut o.core);
        assert_eq!(job(&o), BgState::Done);
    }

    #[test]
    fn an_upload_cut_by_the_connection_waits_and_goes_on_with_the_same_record() {
        let (mut o, _) = closed_owner();
        let (_, keep, rec, _) = puts(&background_start(&mut o.core, B, Job::Upload).unwrap()).remove(0);
        let fx = on_net(&mut o.core, net::In::KeeperDown { board: B.into() }).effects;
        assert_eq!((job(&o), closes(&fx)), (BgState::Failed(0), true));
        assert!(!keeper_bound(&o.ticks(60_000)), "no upload outside a job");
        assert_eq!(opens(&background_start(&mut o.core, B, Job::Upload).unwrap()).len(), 1);
        let (tag, _, again, _) = puts(&on_net(&mut o.core, net::In::KeeperUp { board: B.into() }).effects).remove(0);
        assert_eq!(again, rec);
        // The keeper had it already (only the ack was lost): this device's own copy is opened.
        let fx = o.frame(FromKeeper::Nack { tag, why: wire::REASON_STALE_REV }).effects;
        assert_eq!(opens(&fx)[0].0, keep);
        o.frame(FromKeeper::Opened { keep, record: rec, state: kstate(1, 1) });
        assert_eq!(job(&o), BgState::Uploading);

        // No answer at all also ends it, and so does opening the board (which keeps the copy open).
        o.wait(BACKGROUND_UPLOAD_MS + 1);
        tick(&mut o.core);
        assert_eq!(job(&o), BgState::Failed(0));
        background_start(&mut o.core, B, Job::Session).unwrap();
        let bytes = o.store.read(&format!("boards/{B}/doc.loro")).unwrap();
        o.open_board(Board::from_snapshot(&bytes, 7).unwrap());
        assert!(!closes(&tick(&mut o.core)));
        assert_eq!(job(&o), BgState::Failed(0));
    }
}
