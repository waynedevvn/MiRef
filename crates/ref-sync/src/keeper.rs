//! Keeper transport client (`e18keep/1`): one connection per endpoint generation,
//! opened while a board is open through `keeper_open` or the signed-in account keeps one
//! (`keeper_account`), plus encrypted blob upload (`BlobPut`) and download (`BlobGet`) streams
//! with chunked resume.
//!
//! # Cursor (`after`) ordering contract with the keeper (`crates/miref-keeper/src/board.rs`)
//! - `Board::handle_append` assigns `seq = head_seq + 1` sequentially, replies
//!   `FromKeeper::Ack { tag, seq }` to the caller, and pushes `FromKeeper::Entry { seq }`
//!   to `Target::Others` only (never echoing the caller's own entry back).
//! - `Board::handle_put` and `Board::handle_compact` reply `FromKeeper::Ack` with
//!   `head_seq` / `covers` without creating a new entry.
//! - Therefore this client advances a board's `after` cursor on `FromKeeper::Entry { seq }`
//!   (`after = after.max(seq)`) and on an `Ack { tag, seq }` **only** when the matching
//!   outgoing request was `ToKeeper::Append` **and** `seq == after + 1`. When the keeper
//!   delivers pushes and Acks in strict `seq` order, our own appends advance `after` without
//!   being re-fetched on reconnect; if an earlier `Entry` from another writer has not arrived
//!   yet, `after` does not skip past the gap so reconnect catch-up never loses entries.
//! - An explicit `keeper_open(..., after)` sets `after` verbatim so the core can rewind and
//!   re-fetch entries it could not apply yet.

use crate::blobs::{self, BlobIo, SinkOutcome};
use crate::node::{Msg, dial_backoff};
use crate::rt::{self, Instant};
use crate::web_blobs::WebPasses;
use crate::{Events, KeptBlob, SyncEvent, valid_hash};
use anyhow::{Result, anyhow, bail, ensure};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use ref_keep::blob::{BLOB_CHUNK, CIPHER_CHUNK, Decryptor, Encryptor, chunk_cipher_offset, chunk_file_offset, ciphertext_len};
use ref_keep::wire::{self as kwire, BlobGet, BlobGetResp, BlobPut, BlobPutResp, BlobReq, FromKeeper, LinkProof, ToKeeper};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Largest `e18keep/1` control frame accepted (two 64 MiB snapshots for `PutV2` + 256 KiB record + envelope).
pub const MAX_KEEPER_FRAME: u32 = 129 * 1024 * 1024;

/// How long a connection must stay up after receiving `FromKeeper::Hello` before dial backoff resets.
pub(crate) const HEALTHY_CONN_AGE: Duration = Duration::from_secs(30);

/// Idle timeout for each network read/write step on a keeper blob stream.
pub(crate) const BLOB_STALL_TIMEOUT: Duration = Duration::from_secs(30);

const PROGRESS_EVERY: Duration = Duration::from_millis(100);
const READ_CHUNK: usize = 64 * 1024;
#[cfg(target_arch = "wasm32")]
const WEB_WRITE_SLICE: usize = 32 * 1024;

/// The keeper explicitly refused a blob download or upload request.
#[derive(Debug)]
pub(crate) struct Refused {
    pub why: u8,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "keeper refused blob request (why={})", self.why)
    }
}

impl std::error::Error for Refused {}

/// Parse a keeper address: `"<node id>@<relay url>"`, `"<node id>@<ip:port>"`, or a hex ticket.
pub(crate) fn parse_addr(s: &str) -> Option<EndpointAddr> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((id_str, target)) = s.split_once('@') {
        let id: EndpointId = id_str.trim().parse().ok()?;
        let target = target.trim();
        if target.is_empty() {
            return None;
        }
        if let Ok(sock) = target.parse::<SocketAddr>() {
            return Some(EndpointAddr::new(id).with_ip_addr(sock));
        }
        if let Ok(relay) = target.parse::<iroh::RelayUrl>() {
            return Some(EndpointAddr::new(id).with_relay_url(relay));
        }
        return None;
    }
    crate::decode_peer(s)
}

const MAX_KEEPER_BATCH_BYTES: usize = 1024 * 1024;
const MAX_KEEPER_BATCH_FRAMES: usize = 64;

fn append_framed_limit(buf: &mut Vec<u8>, body: &[u8], max_frame_bytes: usize) -> Result<()> {
    ensure!(body.len() <= max_frame_bytes, "keeper frame too large ({} bytes)", body.len());
    buf.reserve(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(body);
    Ok(())
}

fn append_framed(buf: &mut Vec<u8>, body: &[u8]) -> Result<()> {
    append_framed_limit(buf, body, MAX_KEEPER_FRAME as usize)
}

#[derive(Debug, PartialEq, Eq)]
enum BatchOutcome {
    Ready,
    Oversized,
}

/// Pack frames into `batch` in strict FIFO order without exceeding `max_batch_bytes` /
/// `max_batch_frames` (a single valid frame larger than `max_batch_bytes` still goes alone).
/// On an oversized later frame, stops without discarding the valid prefix already in `batch`.
fn fill_batch(
    batch: &mut Vec<u8>,
    first: Vec<u8>,
    carry: &mut Option<Vec<u8>>,
    try_next: &mut impl FnMut() -> Option<Vec<u8>>,
    max_frame_bytes: usize,
    max_batch_bytes: usize,
    max_batch_frames: usize,
) -> BatchOutcome {
    batch.clear();
    if append_framed_limit(batch, &first, max_frame_bytes).is_err() {
        return BatchOutcome::Oversized;
    }
    let mut count = 1usize;
    while count < max_batch_frames && batch.len() < max_batch_bytes {
        let Some(next) = try_next() else {
            break;
        };
        if next.len() > max_frame_bytes {
            return BatchOutcome::Oversized;
        }
        let framed_len = 4usize.saturating_add(next.len());
        if batch.len().saturating_add(framed_len) > max_batch_bytes {
            *carry = Some(next);
            break;
        }
        if append_framed_limit(batch, &next, max_frame_bytes).is_err() {
            return BatchOutcome::Oversized;
        }
        count += 1;
    }
    BatchOutcome::Ready
}

/// Write one length-prefixed raw postcard frame on a keeper stream in a single write.
pub(crate) async fn write_raw(w: &mut SendStream, body: &[u8]) -> Result<()> {
    let mut buf = Vec::new();
    append_framed(&mut buf, body)?;
    w.write_all(&buf).await?;
    Ok(())
}

/// Read one length-prefixed raw postcard frame from a keeper stream.
pub(crate) async fn read_raw(r: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len);
    if n > MAX_KEEPER_FRAME {
        bail!("keeper frame too large ({n} bytes)");
    }
    let mut body = vec![0u8; n as usize];
    r.read_exact(&mut body).await?;
    Ok(body)
}

pub(crate) async fn write_msg<T: serde::Serialize>(w: &mut SendStream, msg: &T) -> Result<()> {
    let body = kwire::encode(msg)?;
    write_raw(w, &body).await
}

pub(crate) async fn read_msg<T: serde::de::DeserializeOwned>(r: &mut RecvStream) -> Result<T> {
    let body = read_raw(r).await?;
    kwire::decode(&body)
}

// ------------------------------------------------------------ zero-copy postcard header peeks

fn take_varint_u64(input: &mut &[u8]) -> Option<u64> {
    let mut out = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = input.split_first()?;
        *input = rest;
        if shift == 63 && b > 1 {
            return None;
        }
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

fn take_varint_u32(input: &mut &[u8]) -> Option<u32> {
    let v = take_varint_u64(input)?;
    u32::try_from(v).ok()
}

fn take_keep(input: &mut &[u8]) -> Option<[u8; 16]> {
    if input.len() < 16 {
        return None;
    }
    let (head, rest) = input.split_at(16);
    *input = rest;
    head.try_into().ok()
}

#[derive(Debug, PartialEq, Eq)]
enum OutgoingHeader {
    Tagged { tag: u32, is_append: bool },
    Account,
    Other,
}

/// Peek only the postcard variant and routing fields of an outgoing `ToKeeper` frame.
/// Variant indices are frozen in `crates/ref-keep/tests/wire_snapshot.rs`:
/// 0 Hello, 1 Open, 2 Close, 3 Put, 4 Append, 5 Compact, 6 Heads, 7 Blobs, 8 Account, 9 PutV2.
fn peek_to_keeper(mut bytes: &[u8]) -> Option<OutgoingHeader> {
    let variant = take_varint_u32(&mut bytes)?;
    match variant {
        3 | 5 | 9 => {
            let _keep = take_keep(&mut bytes)?;
            let tag = take_varint_u32(&mut bytes)?;
            Some(OutgoingHeader::Tagged { tag, is_append: false })
        }
        4 => {
            let _keep = take_keep(&mut bytes)?;
            let tag = take_varint_u32(&mut bytes)?;
            Some(OutgoingHeader::Tagged { tag, is_append: true })
        }
        8 | 16 => Some(OutgoingHeader::Account),
        0 | 1 | 2 | 6 | 7 => Some(OutgoingHeader::Other),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IncomingHeader {
    Hello,
    Board { keep: [u8; 16] },
    Entry { keep: [u8; 16], seq: u64 },
    Ack { tag: u32, seq: u64 },
    Nack { tag: u32 },
    Account,
    /// `Card` / `CardAck`: routed to the board of `keep` when one is open, else to the account.
    Card { keep: [u8; 16] },
    /// A frame that belongs to no board: `Mine`, `KeyReg`, `Device*`.
    AccountOnly,
}

/// Peek only the postcard variant and routing fields of an incoming `FromKeeper` frame.
/// Variant indices are frozen in `crates/ref-keep/tests/wire_snapshot.rs`:
/// 0 Hello, 1 Opened, 2 Refused, 3 Record, 4 Entry, 5 Ack, 6 Nack, 7 Heads, 8 Blobs, 9 Account,
/// 10 Mine, 11 CardAck, 12 Card, 13 KeyReg, 14 DeviceAck, 15 DeviceAsk, 16 DeviceAnswer, 17 DeviceGone.
/// Unknown future variants (>= 18) return `None` so callers skip them without closing (spec §7).
fn peek_from_keeper(mut bytes: &[u8]) -> Option<IncomingHeader> {
    let variant = take_varint_u32(&mut bytes)?;
    match variant {
        0 => Some(IncomingHeader::Hello),
        1 | 2 | 3 | 7 | 8 => Some(IncomingHeader::Board { keep: take_keep(&mut bytes)? }),
        4 => {
            let keep = take_keep(&mut bytes)?;
            let seq = take_varint_u64(&mut bytes)?;
            Some(IncomingHeader::Entry { keep, seq })
        }
        5 => {
            let tag = take_varint_u32(&mut bytes)?;
            let seq = take_varint_u64(&mut bytes)?;
            Some(IncomingHeader::Ack { tag, seq })
        }
        6 => Some(IncomingHeader::Nack { tag: take_varint_u32(&mut bytes)? }),
        9 => Some(IncomingHeader::Account),
        11 | 12 => Some(IncomingHeader::Card { keep: take_keep(&mut bytes)? }),
        10 | 13..=17 => Some(IncomingHeader::AccountOnly),
        _ => None,
    }
}

fn send_to_boards(mut boards: Vec<String>, bytes: Vec<u8>, events: &Events) {
    let Some(last) = boards.pop() else {
        return;
    };
    for board in boards {
        events.send(SyncEvent::KeeperFrame { board, bytes: bytes.clone() });
    }
    events.send(SyncEvent::KeeperFrame { board: last, bytes });
}

// ------------------------------------------------------------ keeper client state

/// Per-board keeper subscription state.
pub(crate) struct KeeperBoard {
    pub keep: [u8; 16],
    pub proof: Option<LinkProof>,
    pub after: u64,
    pub up: bool,
    /// Blobs the keeper holds (`!b.upload`), keyed by file hash.
    pub downloadable: HashMap<String, KeptBlob>,
    /// Blobs requested to be uploaded (`b.upload`), keyed by file hash.
    pub pending_uploads: HashMap<String, KeptBlob>,
}

struct ActiveConn {
    conn: Connection,
    web: Arc<WebPasses>,
    sid: usize,
    out: mpsc::UnboundedSender<Vec<u8>>,
    connected_at: Instant,
    saw_hello: bool,
    max_blob_bytes: u64,
    /// `tag -> FIFO queue of (board, is_append)` for routing `Ack` and `Nack`.
    pending_tags: HashMap<u32, VecDeque<(String, bool)>>,
    /// FIFO queue of boards that sent `ToKeeper::Account`.
    account_boards: VecDeque<String>,
    /// Raw bytes of `FromKeeper::Hello` on this connection (replayed to boards opened later).
    last_hello: Option<Vec<u8>>,
    /// The keeper's `Hello` on this connection carried the device-add and account capabilities.
    account_caps: bool,
}

impl ActiveConn {
    fn send_raw(&mut self, board: Option<&str>, frame: Vec<u8>) {
        if let Some(board) = board {
            track_outgoing(self, board, &frame);
        }
        let _ = self.out.send(frame);
    }

    fn send_msg(&mut self, board: Option<&str>, msg: &ToKeeper) {
        if let Ok(raw) = kwire::encode(msg) {
            self.send_raw(board, raw);
        }
    }
}

fn track_outgoing(active: &mut ActiveConn, board: &str, frame: &[u8]) {
    match peek_to_keeper(frame) {
        Some(OutgoingHeader::Tagged { tag, is_append }) => {
            active.pending_tags.entry(tag).or_default().push_back((board.to_owned(), is_append));
        }
        Some(OutgoingHeader::Account) => {
            active.account_boards.push_back(board.to_owned());
        }
        Some(OutgoingHeader::Other) | None => {}
    }
}

/// Connection, routing, and blob-list state for the single board keeper.
#[derive(Default)]
pub(crate) struct KeeperClient {
    addr_str: Option<String>,
    addr: Option<EndpointAddr>,
    /// Keeper kept for the signed-in account even with no board open (`SyncHandle::keeper_account`).
    /// It shares the connection with boards on the same keeper.
    account_addr_str: Option<String>,
    account_addr: Option<EndpointAddr>,
    /// `SyncEvent::KeeperAccountUp` was sent on the current connection.
    account_up: bool,
    conn: Option<ActiveConn>,
    dialing: bool,
    failures: u32,
    next_dial: Option<Instant>,
    pub boards: HashMap<String, KeeperBoard>,
    keep_to_board: HashMap<[u8; 16], String>,
    /// Plaintext lengths learned from chunk 0, used to resume interrupted downloads.
    pub plain_lens: HashMap<(String, String), u64>,
    /// In-flight keeper blob uploads `(board, hash)`.
    pub uploading: HashSet<(String, String)>,
    /// Earliest retry time for transient upload failures `(board, hash)`.
    upload_retry: HashMap<(String, String), Instant>,
}

impl KeeperClient {
    pub(crate) fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    pub(crate) fn active_sid(&self) -> Option<usize> {
        self.conn.as_ref().map(|c| c.sid)
    }

    pub(crate) fn conn(&self) -> Option<Connection> {
        self.conn.as_ref().map(|c| c.conn.clone())
    }

    /// Where this connection's blobs may be had over the web (browsers only).
    pub(crate) fn web_passes(&self) -> Arc<WebPasses> {
        self.conn.as_ref().map(|c| c.web.clone()).unwrap_or_default()
    }

    pub(crate) fn max_blob_bytes(&self) -> u64 {
        self.conn
            .as_ref()
            .map_or_else(|| kwire::Limits::default().max_blob_bytes, |c| c.max_blob_bytes)
    }

    pub(crate) fn has_board(&self, board: &str) -> bool {
        self.boards.contains_key(board)
    }

    /// A connection is wanted while a board is open or the signed-in account keeps one.
    pub(crate) fn wants_keeper(&self) -> bool {
        !self.boards.is_empty() || self.keeps_account()
    }

    /// The signed-in account keeps this connection even with no board open.
    pub(crate) fn keeps_account(&self) -> bool {
        self.account_addr.is_some()
    }

    /// The keeper to connect to: the boards' keeper, else the account's.
    fn keeper_addr(&self) -> Option<&EndpointAddr> {
        self.addr.as_ref().or(self.account_addr.as_ref())
    }

    fn keeper_addr_str(&self) -> Option<&str> {
        self.addr_str.as_deref().or(self.account_addr_str.as_deref())
    }

    /// Drop the connection and the backoff when the keeper itself changed; keep both when the
    /// account and the boards only hand the same keeper over to each other.
    fn retarget(&mut self, before: Option<String>, events: &Events) {
        if before.as_deref() == self.keeper_addr_str() {
            return;
        }
        self.dialing = false;
        self.reset_backoff();
        self.drop_conn(events);
    }

    pub(crate) fn relay(&self) -> Option<&iroh::RelayUrl> {
        self.keeper_addr()?.relay_urls().next()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn is_dialing(&self) -> bool {
        self.dialing
    }

    pub(crate) fn reset_backoff(&mut self) {
        self.failures = 0;
        self.next_dial = None;
    }

    /// Allow an immediate dial attempt without clearing `failures`, so repeated rapid closes
    /// still back off if the keeper keeps rejecting connections.
    pub(crate) fn nudge_dial(&mut self) {
        self.next_dial = None;
    }

    /// Clear accumulated dial failures once the current connection has received `Hello` and
    /// stayed up for at least [`HEALTHY_CONN_AGE`].
    pub(crate) fn check_healthy(&mut self, now: Instant) {
        if self.failures > 0
            && let Some(active) = &self.conn
            && active.saw_hello
            && now.saturating_duration_since(active.connected_at) >= HEALTHY_CONN_AGE
        {
            self.failures = 0;
        }
    }

    /// Configure or clear the keeper address. A malformed address clears any previous address,
    /// drops the active connection, and emits `SyncEvent::Error`.
    /// Returns true if a new dial may be needed.
    pub(crate) fn set_addr(&mut self, addr: Option<String>, events: &Events) -> bool {
        if self.addr_str == addr {
            return false;
        }
        let before = self.keeper_addr_str().map(str::to_owned);
        let (addr_str, parsed) = match addr {
            None => (None, None),
            Some(s) => match parse_addr(&s) {
                Some(a) => (Some(s), Some(a)),
                None => {
                    events.send(SyncEvent::Error(format!("bad keeper address {s:?}")));
                    (None, None)
                }
            },
        };
        self.addr_str = addr_str;
        self.addr = parsed;
        self.retarget(before, events);
        self.keeper_addr().is_some() && self.wants_keeper()
    }

    /// Keep (`Some`) or stop keeping (`None`) a connection for the signed-in account, with or
    /// without boards. Returns true if a new dial may be needed.
    pub(crate) fn set_account(&mut self, addr: Option<String>, events: &Events) -> bool {
        if self.account_addr_str == addr {
            // Another core of the app may ask now: it needs to hear that the connection is up.
            self.account_up = false;
            self.account_wake(events);
            return false;
        }
        let before = self.keeper_addr_str().map(str::to_owned);
        let (addr_str, parsed) = match addr {
            None => (None, None),
            Some(s) => match parse_addr(&s) {
                Some(a) => (Some(s), Some(a)),
                None => {
                    events.send(SyncEvent::Error(format!("bad keeper address {s:?}")));
                    (None, None)
                }
            },
        };
        self.account_addr_str = addr_str;
        self.account_addr = parsed;
        self.account_up = false;
        // The account setting never tears down a connection that a board holds: they share it.
        if self.boards.is_empty() && before.as_deref() != self.keeper_addr_str() {
            self.dialing = false;
            self.reset_backoff();
            self.drop_conn(events);
        }
        self.account_wake(events);
        self.keeper_addr().is_some() && self.wants_keeper() && self.conn.is_none()
    }

    /// Report a live connection that already showed both capabilities, so a call made while a
    /// board holds the connection does not wait for another connect.
    fn account_wake(&mut self, events: &Events) {
        if !self.keeps_account() || self.account_up {
            return;
        }
        if let Some(active) = self.conn.as_ref().filter(|c| c.account_caps) {
            let hello = active.last_hello.clone();
            self.account_up = true;
            // A device without boards hears what the keeper can do only here.
            if let Some(bytes) = hello {
                events.send(SyncEvent::KeeperAccountFrame { bytes });
            }
            events.send(SyncEvent::KeeperAccountUp);
        }
    }

    /// Send one frame that belongs to no board. Dropped while the connection is down and before
    /// the keeper's `Hello`; the core sends again on `SyncEvent::KeeperAccountUp`.
    pub(crate) fn send_account(&mut self, frame: Vec<u8>) {
        if !self.keeps_account() {
            return;
        }
        let Some(active) = &mut self.conn else {
            return;
        };
        if !active.saw_hello {
            return;
        }
        // Keeps the `Account` replies in order: an empty board name marks the account's own.
        track_outgoing(active, "", &frame);
        active.send_raw(None, frame);
    }

    /// Hand one frame that belongs to no board to the signed-in account's connection.
    fn account_frame(&self, bytes: Vec<u8>, events: &Events) {
        if self.keeps_account() {
            events.send(SyncEvent::KeeperAccountFrame { bytes });
        }
    }

    /// Open (or re-open) a board at the keeper.
    /// Sets `after` verbatim so the core can rewind and re-fetch entries it could not apply yet.
    pub(crate) fn open(
        &mut self,
        board: String,
        keep: [u8; 16],
        proof_bytes: Option<Vec<u8>>,
        after: u64,
        events: &Events,
    ) {
        let proof = match proof_bytes {
            None => None,
            Some(bytes) => match kwire::decode::<LinkProof>(&bytes) {
                Ok(p) => Some(p),
                Err(_) => {
                    events.send(SyncEvent::Error("invalid keeper link proof".into()));
                    return;
                }
            },
        };
        if let Some(prev) = self.boards.get_mut(&board) {
            let keep_changed = prev.keep != keep;
            if keep_changed {
                let old_keep = prev.keep;
                self.keep_to_board.remove(&old_keep);
                if let Some(active) = &mut self.conn {
                    active.send_msg(None, &ToKeeper::Close { keep: old_keep });
                }
                prev.keep = keep;
                prev.downloadable.clear();
                prev.pending_uploads.clear();
                self.upload_retry.retain(|(b, _), _| b != &board);
                self.plain_lens.retain(|(b, _), _| b != &board);
            }
            prev.after = after;
            prev.proof = proof.clone();
            let was_up = prev.up;
            self.keep_to_board.insert(keep, board.clone());
            if let Some(active) = &mut self.conn {
                active.send_msg(None, &ToKeeper::Open { keep, proof, after });
                prev.up = true;
                let hello = active.last_hello.clone();
                if !was_up {
                    events.send(SyncEvent::KeeperUp { board: board.clone() });
                    if let Some(h) = hello {
                        events.send(SyncEvent::KeeperFrame { board: board.clone(), bytes: h });
                    }
                }
            }
        } else {
            let mut kb = KeeperBoard {
                keep,
                proof: proof.clone(),
                after,
                up: false,
                downloadable: HashMap::new(),
                pending_uploads: HashMap::new(),
            };
            self.keep_to_board.insert(keep, board.clone());
            if let Some(active) = &mut self.conn {
                active.send_msg(None, &ToKeeper::Open { keep, proof, after });
                kb.up = true;
                let hello = active.last_hello.clone();
                self.boards.insert(board.clone(), kb);
                events.send(SyncEvent::KeeperUp { board: board.clone() });
                if let Some(h) = hello {
                    events.send(SyncEvent::KeeperFrame { board, bytes: h });
                }
            } else {
                self.boards.insert(board, kb);
            }
        }
    }

    /// Close a board at the keeper; closes the connection when the last board leaves.
    pub(crate) fn close(&mut self, board: &str) {
        let Some(kb) = self.boards.remove(board) else {
            return;
        };
        if self.keep_to_board.get(&kb.keep).is_some_and(|b| b == board) {
            self.keep_to_board.remove(&kb.keep);
        }
        self.plain_lens.retain(|(b, _), _| b != board);
        self.upload_retry.retain(|(b, _), _| b != board);
        if let Some(active) = &mut self.conn {
            active.send_msg(None, &ToKeeper::Close { keep: kb.keep });
            if self.boards.is_empty() && !self.keeps_account() {
                // Dropping `active.out` lets the writer flush `Close`, send FIN, and close the conn.
                self.conn = None;
                self.dialing = false;
                self.account_up = false;
            }
        } else if self.boards.is_empty() && !self.keeps_account() {
            self.dialing = false;
            self.account_up = false;
        }
    }

    /// Send one postcard-encoded `ToKeeper` frame for an open board.
    /// Does not queue while disconnected: the core owns sending/resending unacked frames on `KeeperUp`.
    pub(crate) fn send(&mut self, board: &str, frame: Vec<u8>) {
        if !self.boards.get(board).is_some_and(|kb| kb.up) {
            return;
        }
        if let Some(active) = &mut self.conn {
            active.send_raw(Some(board), frame);
        }
    }

    /// Replace the keeper blob list for `board`.
    pub(crate) fn set_blobs(&mut self, board: &str, blobs: Vec<KeptBlob>) {
        let Some(kb) = self.boards.get_mut(board) else {
            return;
        };
        kb.downloadable.clear();
        kb.pending_uploads.clear();
        self.upload_retry.retain(|(b, _), _| b != board);
        for b in blobs {
            if !valid_hash(&b.hash) {
                continue;
            }
            if b.upload {
                kb.pending_uploads.insert(b.hash.clone(), b);
            } else {
                kb.downloadable.insert(b.hash.clone(), b);
            }
        }
    }

    /// Look up a downloadable blob at the keeper for `(board, hash)`.
    pub(crate) fn downloadable(&self, board: &str, hash: &str) -> Option<([u8; 16], KeptBlob)> {
        let kb = self.boards.get(board)?;
        if !kb.up {
            return None;
        }
        kb.downloadable.get(hash).cloned().map(|b| (kb.keep, b))
    }

    pub(crate) fn remove_downloadable(&mut self, board: &str, hash: &str) {
        if let Some(kb) = self.boards.get_mut(board) {
            kb.downloadable.remove(hash);
        }
    }

    /// Next pending upload that is not already in flight and whose retry time has passed.
    pub(crate) fn next_upload(&self, now: Instant) -> Option<(String, [u8; 16], KeptBlob)> {
        for (board, kb) in &self.boards {
            if !kb.up {
                continue;
            }
            for (hash, blob) in &kb.pending_uploads {
                let key = (board.clone(), hash.clone());
                if !self.uploading.contains(&key)
                    && self.upload_retry.get(&key).is_none_or(|until| *until <= now)
                {
                    return Some((board.clone(), kb.keep, blob.clone()));
                }
            }
        }
        None
    }

    pub(crate) fn remove_pending_upload(&mut self, board: &str, hash: &str) {
        if let Some(kb) = self.boards.get_mut(board) {
            kb.pending_uploads.remove(hash);
        }
        self.upload_retry.remove(&(board.to_owned(), hash.to_owned()));
    }

    pub(crate) fn defer_upload(&mut self, board: String, hash: String, until: Instant) {
        if self.boards.get(&board).is_some_and(|kb| kb.pending_uploads.contains_key(&hash)) {
            self.upload_retry.insert((board, hash), until);
        }
    }

    pub(crate) fn prune_upload_retries(&mut self, now: Instant) {
        self.upload_retry.retain(|_, until| *until > now);
    }

    /// Dial the keeper if an address is set, a board or the account needs it, and backoff allows.
    pub(crate) fn maybe_dial(
        &mut self,
        ep: &Endpoint,
        ep_gen: u64,
        tx: &mpsc::UnboundedSender<Msg>,
        now: Instant,
        dial_timeout: Duration,
        relay_online: bool,
    ) {
        #[cfg(target_arch = "wasm32")]
        if !relay_online {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = relay_online;

        if self.conn.is_some() || self.dialing || !self.wants_keeper() {
            return;
        }
        let Some(addr) = self.keeper_addr().cloned() else {
            return;
        };
        if self.next_dial.is_some_and(|t| t > now) {
            return;
        }
        self.dialing = true;
        let (ep, tx) = (ep.clone(), tx.clone());
        rt::spawn(async move {
            match rt::timeout(dial_timeout, ep.connect(addr, ref_keep::ALPN_KEEP)).await {
                Ok(Ok(conn)) => {
                    let _ = tx.send(Msg::KeeperConn { conn, ep_gen });
                }
                _ => {
                    let _ = tx.send(Msg::KeeperDialFailed { ep_gen });
                }
            }
        });
    }

    pub(crate) fn on_dial_failed(&mut self, now: Instant, backoff: Duration) {
        self.dialing = false;
        self.failures = self.failures.saturating_add(1);
        self.next_dial = Some(now + backoff);
    }

    pub(crate) fn failures_after_increment(&self) -> u32 {
        self.failures.saturating_add(1)
    }

    /// Install a newly established keeper connection, send `Hello` (and `Open` for every open board).
    /// Does not clear `failures` yet: backoff resets only after `Hello` and [`HEALTHY_CONN_AGE`].
    pub(crate) fn on_connected(
        &mut self,
        conn: Connection,
        now: Instant,
        tx: &mpsc::UnboundedSender<Msg>,
        events: &Events,
    ) -> bool {
        self.dialing = false;
        let expected_id = self.keeper_addr().map(|a| a.id);
        if !self.wants_keeper() || expected_id != Some(conn.remote_id()) {
            conn.close(0u32.into(), b"unused");
            return false;
        }
        if let Some(old) = self.conn.take() {
            old.conn.close(0u32.into(), b"replaced");
        }
        self.next_dial = None;
        self.upload_retry.clear();
        self.account_up = false;

        let sid = conn.stable_id();
        let (out, out_rx) = mpsc::unbounded_channel();
        spawn_conn_tasks(conn.clone(), sid, out_rx, tx.clone());

        let mut active = ActiveConn {
            conn,
            web: Arc::default(),
            sid,
            out,
            connected_at: now,
            saw_hello: false,
            max_blob_bytes: kwire::Limits::default().max_blob_bytes,
            pending_tags: HashMap::new(),
            account_boards: VecDeque::new(),
            last_hello: None,
            account_caps: false,
        };
        active.send_msg(
            None,
            &ToKeeper::Hello { v: ref_keep::PROTOCOL_VERSION, caps: vec![ref_keep::cap_device_add()] },
        );

        let board_names: Vec<String> = self.boards.keys().cloned().collect();
        for name in &board_names {
            let kb = self.boards.get_mut(name).expect("board");
            active.send_msg(
                None,
                &ToKeeper::Open { keep: kb.keep, proof: kb.proof.clone(), after: kb.after },
            );
            kb.up = true;
        }
        self.conn = Some(active);
        for name in board_names {
            events.send(SyncEvent::KeeperUp { board: name });
        }
        true
    }

    /// Handle an unexpected keeper connection close, applying exponential backoff when
    /// the connection did not stay healthy past [`HEALTHY_CONN_AGE`].
    pub(crate) fn on_closed(&mut self, now: Instant, is_wasm: bool, events: &Events) {
        self.check_healthy(now);
        self.drop_conn(events);
        if self.wants_keeper() && self.keeper_addr().is_some() {
            self.failures = self.failures.saturating_add(1);
            let backoff = dial_backoff(self.failures, is_wasm);
            self.next_dial = Some(now + backoff);
        }
    }

    /// Drop the active keeper connection (on close, rebind, or address change).
    pub(crate) fn drop_conn(&mut self, events: &Events) {
        self.account_up = false;
        if let Some(old) = self.conn.take() {
            old.conn.close(0u32.into(), b"bye");
        }
        let mut down = Vec::new();
        for (name, kb) in &mut self.boards {
            if kb.up {
                kb.up = false;
                down.push(name.clone());
            }
        }
        for board in down {
            events.send(SyncEvent::KeeperDown { board });
        }
    }

    pub(crate) fn on_rebound(&mut self, events: &Events) {
        self.dialing = false;
        self.reset_backoff();
        self.drop_conn(events);
    }

    /// Route one incoming `FromKeeper` frame by peeking only its header (no full payload decode
    /// or clone on single-board frames) and update `after` per the K1 ordering contract.
    pub(crate) fn on_frame(&mut self, sid: usize, bytes: Vec<u8>, events: &Events) {
        if self.active_sid() != Some(sid) {
            return;
        }
        // Unknown variants from a newer keeper are skipped without closing the connection (spec §7).
        let Some(header) = peek_from_keeper(&bytes) else {
            return;
        };
        match header {
            IncomingHeader::Hello => {
                let Ok(FromKeeper::Hello { caps, limits, .. }) = kwire::decode::<FromKeeper>(&bytes) else {
                    return;
                };
                let capable = caps.contains(&ref_keep::cap_device_add())
                    && caps.contains(&ref_keep::account::cap_account());
                if let Some(active) = &mut self.conn {
                    active.saw_hello = true;
                    active.account_caps = capable;
                    if limits.max_blob_bytes > 0 {
                        active.max_blob_bytes = limits.max_blob_bytes;
                    }
                    active.last_hello = Some(bytes.clone());
                }
                if !capable {
                    self.account_frame(bytes.clone(), events);
                }
                self.account_wake(events);
                let boards: Vec<String> = self.boards.keys().cloned().collect();
                send_to_boards(boards, bytes, events);
            }
            IncomingHeader::Board { keep } => {
                if let Some(board) = self.keep_to_board.get(&keep).cloned() {
                    events.send(SyncEvent::KeeperFrame { board, bytes });
                }
            }
            IncomingHeader::Entry { keep, seq } => {
                if let Some(board) = self.keep_to_board.get(&keep).cloned() {
                    if let Some(kb) = self.boards.get_mut(&board) {
                        kb.after = kb.after.max(seq);
                    }
                    events.send(SyncEvent::KeeperFrame { board, bytes });
                }
            }
            IncomingHeader::Ack { tag, seq } => {
                if let Some((board, is_append)) = self.pop_tag(tag) {
                    if is_append
                        && let Some(kb) = self.boards.get_mut(&board)
                        && kb.after.checked_add(1) == Some(seq)
                    {
                        kb.after = seq;
                    }
                    events.send(SyncEvent::KeeperFrame { board, bytes });
                }
            }
            IncomingHeader::Nack { tag } => {
                if let Some((board, _)) = self.pop_tag(tag) {
                    events.send(SyncEvent::KeeperFrame { board, bytes });
                }
            }
            IncomingHeader::Account => {
                let target = self
                    .conn
                    .as_mut()
                    .and_then(|c| c.account_boards.pop_front())
                    .filter(|b| self.boards.contains_key(b));
                let for_account = self.keeps_account();
                if for_account {
                    events.send(SyncEvent::KeeperAccountFrame { bytes: bytes.clone() });
                }
                match target {
                    Some(board) => events.send(SyncEvent::KeeperFrame { board, bytes }),
                    None => send_to_boards(self.boards.keys().cloned().collect(), bytes, events),
                }
            }
            // A card of an open board is that board's; every other one belongs to the account.
            IncomingHeader::Card { keep } => {
                let board = if keep == [0u8; 16] { None } else { self.keep_to_board.get(&keep).cloned() };
                match board {
                    Some(board) => events.send(SyncEvent::KeeperFrame { board, bytes }),
                    None => self.account_frame(bytes, events),
                }
            }
            IncomingHeader::AccountOnly => self.account_frame(bytes, events),
        }
    }

    fn pop_tag(&mut self, tag: u32) -> Option<(String, bool)> {
        let active = self.conn.as_mut()?;
        let q = active.pending_tags.get_mut(&tag)?;
        let entry = q.pop_front();
        if q.is_empty() {
            active.pending_tags.remove(&tag);
        }
        entry.filter(|(b, _)| self.boards.contains_key(b))
    }
}

fn spawn_conn_tasks(
    conn: Connection,
    sid: usize,
    mut out: mpsc::UnboundedReceiver<Vec<u8>>,
    tx: mpsc::UnboundedSender<Msg>,
) {
    {
        let (conn, tx) = (conn.clone(), tx.clone());
        rt::spawn(async move {
            let Ok(mut s) = conn.open_uni().await else {
                let _ = tx.send(Msg::KeeperClosed { sid });
                return;
            };
            let mut failed = false;
            let mut batch = Vec::new();
            let mut carry: Option<Vec<u8>> = None;
            loop {
                let first = match carry.take() {
                    Some(raw) => raw,
                    None => match out.recv().await {
                        Some(raw) => raw,
                        None => break,
                    },
                };
                let outcome = fill_batch(
                    &mut batch,
                    first,
                    &mut carry,
                    &mut || out.try_recv().ok(),
                    MAX_KEEPER_FRAME as usize,
                    MAX_KEEPER_BATCH_BYTES,
                    MAX_KEEPER_BATCH_FRAMES,
                );
                if !batch.is_empty() && s.write_all(&batch).await.is_err() {
                    failed = true;
                    break;
                }
                if outcome == BatchOutcome::Oversized {
                    failed = true;
                    break;
                }
                if batch.capacity() > 64 * 1024 {
                    batch = Vec::new();
                }
            }
            let _ = s.finish();
            if failed {
                let _ = tx.send(Msg::KeeperClosed { sid });
            } else {
                let _ = rt::timeout(Duration::from_millis(500), s.stopped()).await;
                conn.close(0u32.into(), b"bye");
            }
        });
    }
    rt::spawn(async move {
        if let Ok(mut s) = conn.accept_uni().await {
            while let Ok(bytes) = read_raw(&mut s).await {
                if tx.send(Msg::KeeperFrameRaw { sid, bytes }).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(Msg::KeeperClosed { sid });
    });
}

// ------------------------------------------------------------ keeper blob streams

async fn with_stall_timeout<T, E: Into<anyhow::Error>>(
    limit: Duration,
    label: &str,
    fut: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    match rt::timeout(limit, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => bail!("keeper blob stream stalled ({label})"),
    }
}

/// Outcome of a single keeper blob download attempt.
pub(crate) struct FetchReport {
    pub plain_len: Option<u64>,
    pub made_progress: bool,
    pub result: Result<()>,
}

/// Where the ciphertext of a download comes from.
enum Body {
    Quic(RecvStream),
    #[cfg(target_arch = "wasm32")]
    Web(crate::web_blobs::Reader),
}

impl Body {
    async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        match self {
            Self::Quic(recv) => Ok(recv.read(buf).await?),
            #[cfg(target_arch = "wasm32")]
            Self::Web(reader) => reader.read(buf).await,
        }
    }
}

/// Ask for one blob on a stream of its own: `(total, offset, stream)`.
async fn ask_blob(conn: &Connection, keep: [u8; 16], blob: &KeptBlob, offset: u64, wait: Duration) -> Result<(u64, u64, RecvStream)> {
    let (mut send, mut recv) = with_stall_timeout(wait, "open_bi", conn.open_bi()).await?;
    let req = BlobReq::Get(BlobGet { keep, id: blob.id, offset });
    with_stall_timeout(wait, "write_req", write_msg(&mut send, &req)).await?;
    send.finish()?;
    match with_stall_timeout(wait, "read_resp", read_msg::<BlobGetResp>(&mut recv)).await? {
        BlobGetResp::Ok { total, offset } => Ok((total, offset, recv)),
        BlobGetResp::Missing => Err(blobs::Missing.into()),
        BlobGetResp::Refused { why } => Err(Refused { why }.into()),
    }
}

/// Download and decrypt one blob from the keeper into `store`, resuming from any complete chunk
/// already in `<final>.part` when `known_plain_len` is available.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_blob(
    conn: Connection,
    web: Arc<WebPasses>,
    keep: [u8; 16],
    board: String,
    blob: KeptBlob,
    known_plain_len: Option<u64>,
    max_blob_bytes: u64,
    store: Arc<dyn BlobIo>,
    events: Events,
) -> FetchReport {
    fetch_blob_with_timeout(
        conn,
        web,
        keep,
        board,
        blob,
        known_plain_len,
        max_blob_bytes,
        BLOB_STALL_TIMEOUT,
        store,
        events,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_blob_with_timeout(
    conn: Connection,
    web: Arc<WebPasses>,
    keep: [u8; 16],
    board: String,
    blob: KeptBlob,
    known_plain_len: Option<u64>,
    max_blob_bytes: u64,
    stall_timeout: Duration,
    store: Arc<dyn BlobIo>,
    events: Events,
) -> FetchReport {
    if store.has(&board, &blob.hash) {
        return FetchReport { plain_len: known_plain_len, made_progress: false, result: Ok(()) };
    }
    let have = store.partial_len(&board, &blob.hash).await;
    let (start_chunk, req_ct_offset) = match known_plain_len {
        Some(pl) if have >= (BLOB_CHUNK - 8) as u64 && have <= pl => {
            let chunks = (have + 8) / BLOB_CHUNK as u64;
            let file_off = chunk_file_offset(chunks, pl);
            let total_ct = ciphertext_len(pl);
            if let Some(ct_off) = chunk_cipher_offset(chunks)
                && file_off <= have
                && ct_off < total_ct
            {
                (chunks, ct_off)
            } else {
                (0, 0)
            }
        }
        _ => (0, 0),
    };

    #[cfg(target_arch = "wasm32")]
    if req_ct_offset == 0
        && let Some(size) = web.elsewhere(&conn, keep, &board, &blob, max_blob_bytes, &*store, stall_timeout).await
    {
        events.send(SyncEvent::BlobProgress { board, hash: blob.hash, done: size, total: size });
        return FetchReport { plain_len: Some(size), made_progress: true, result: Ok(()) };
    }
    #[cfg(target_arch = "wasm32")]
    let direct = web.open(&conn, keep, &blob.id, req_ct_offset, stall_timeout).await.map(|(total, offset, r)| (total, offset, Body::Web(r)));
    #[cfg(not(target_arch = "wasm32"))]
    let direct = {
        let _ = web;
        None
    };
    let (total_ct, resp_offset, mut body) = match direct {
        Some(direct) => direct,
        None => match ask_blob(&conn, keep, &blob, req_ct_offset, stall_timeout).await {
            Ok((total, offset, recv)) => (total, offset, Body::Quic(recv)),
            Err(e) => return FetchReport { plain_len: known_plain_len, made_progress: false, result: Err(e) },
        },
    };

    if total_ct > max_blob_bytes {
        return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
    }
    if resp_offset > req_ct_offset || resp_offset > total_ct || resp_offset % CIPHER_CHUNK as u64 != 0 {
        return FetchReport {
            plain_len: known_plain_len,
            made_progress: false,
            result: Err(anyhow!("keeper returned invalid resume offset {resp_offset} (requested {req_ct_offset})")),
        };
    }

    let actual_chunk = resp_offset / CIPHER_CHUNK as u64;
    let mut plain_len: Option<u64>;
    let mut dec = if actual_chunk == 0 {
        plain_len = None;
        match Decryptor::new(blob.key, blob.id, total_ct) {
            Ok(d) => d,
            Err(_) => {
                return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
            }
        }
    } else {
        let Some(pl) = known_plain_len else {
            return FetchReport {
                plain_len: None,
                made_progress: false,
                result: Err(anyhow!("unexpected non-zero resume offset without plain_len")),
            };
        };
        if total_ct != ciphertext_len(pl) {
            return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
        }
        plain_len = Some(pl);
        match Decryptor::from_chunk(blob.key, blob.id, total_ct, actual_chunk, pl) {
            Ok(d) => d,
            Err(_) => {
                return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
            }
        }
    };

    let start_file_off = if actual_chunk == 0 {
        0
    } else {
        chunk_file_offset(actual_chunk, plain_len.expect("plain_len"))
    };
    if start_file_off > have {
        return FetchReport {
            plain_len,
            made_progress: false,
            result: Err(anyhow!("resume file offset {start_file_off} exceeds partial length {have}")),
        };
    }

    let mut sink: Option<Box<dyn blobs::BlobSink>> = None;
    let mut hasher: Option<blake3::Hasher> = None;
    let mut done = start_file_off;
    let mut last_progress = Instant::now();

    if actual_chunk > 0 {
        let pl = plain_len.expect("plain_len");
        let s = match store.open_sink(&board, &blob.hash, start_file_off, pl).await {
            Ok(s) => s,
            Err(e) => return FetchReport { plain_len, made_progress: false, result: Err(e) },
        };
        if !s.verifies_on_finish() {
            let _ = s.finish(SinkOutcome::Discard).await;
            return FetchReport {
                plain_len: None,
                made_progress: false,
                result: Err(anyhow!("non-zero resume offset for non-resumable sink")),
            };
        }
        events.send(SyncEvent::BlobProgress { board: board.clone(), hash: blob.hash.clone(), done, total: pl });
        sink = Some(s);
    }

    let mut buf = vec![0u8; READ_CHUNK];
    let mut plain_out = Vec::with_capacity(BLOB_CHUNK);
    let mut ct_received = resp_offset;

    loop {
        let n = match rt::timeout(stall_timeout, body.read(&mut buf)).await {
            Ok(Ok(Some(n))) => n,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                if let Some(s) = sink {
                    let _ = s.finish(SinkOutcome::Interrupted).await;
                }
                return FetchReport { plain_len, made_progress: done > start_file_off, result: Err(e.into()) };
            }
            Err(_) => {
                if let Some(s) = sink {
                    let _ = s.finish(SinkOutcome::Interrupted).await;
                }
                return FetchReport {
                    plain_len,
                    made_progress: done > start_file_off,
                    result: Err(anyhow!("keeper blob download stalled")),
                };
            }
        };
        ct_received += n as u64;
        if ct_received > total_ct {
            if let Some(s) = sink {
                let _ = s.finish(SinkOutcome::Discard).await;
            }
            return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
        }
        plain_out.clear();
        if dec.push(&buf[..n], &mut plain_out).is_err() {
            if let Some(s) = sink {
                let _ = s.finish(SinkOutcome::Discard).await;
            }
            return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
        }
        if sink.is_none()
            && let Some(pl) = dec.plain_len()
        {
            plain_len = Some(pl);
            let s = match store.open_sink(&board, &blob.hash, 0, pl).await {
                Ok(s) => s,
                Err(e) => return FetchReport { plain_len, made_progress: false, result: Err(e) },
            };
            if !s.verifies_on_finish() {
                hasher = Some(blake3::Hasher::new());
            }
            events.send(SyncEvent::BlobProgress { board: board.clone(), hash: blob.hash.clone(), done: 0, total: pl });
            sink = Some(s);
        }
        if !plain_out.is_empty() {
            if let Some(h) = &mut hasher {
                h.update(&plain_out);
            }
            if let Some(s) = &mut sink
                && let Err(e) = s.write(&plain_out).await
            {
                let s = sink.take().unwrap();
                let _ = s.finish(SinkOutcome::Interrupted).await;
                return FetchReport { plain_len, made_progress: done > start_file_off, result: Err(e) };
            }
            done += plain_out.len() as u64;
            if let Some(pl) = plain_len
                && last_progress.elapsed() >= PROGRESS_EVERY
            {
                last_progress = Instant::now();
                events.send(SyncEvent::BlobProgress { board: board.clone(), hash: blob.hash.clone(), done, total: pl });
            }
        }
    }

    if dec.finish().is_err() {
        if let Some(s) = sink {
            let _ = s.finish(SinkOutcome::Interrupted).await;
        }
        return FetchReport {
            plain_len,
            made_progress: done > start_file_off,
            result: Err(anyhow!("keeper blob stream ended early ({ct_received} of {total_ct} bytes)")),
        };
    }

    let Some(pl) = plain_len else {
        return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
    };
    let Some(s) = sink else {
        return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
    };
    if done != pl {
        let _ = s.finish(SinkOutcome::Discard).await;
        return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
    }
    events.send(SyncEvent::BlobProgress { board: board.clone(), hash: blob.hash.clone(), done, total: pl });

    if let Some(h) = hasher
        && h.finalize().to_hex().as_str() != blob.hash
    {
        let _ = s.finish(SinkOutcome::Discard).await;
        return FetchReport { plain_len: None, made_progress: false, result: Err(blobs::Corrupt.into()) };
    }
    let result = s.finish(SinkOutcome::Complete).await;
    let _ = start_chunk;
    FetchReport { plain_len: Some(pl), made_progress: done > start_file_off, result }
}

/// Encrypt and upload one blob from `store` to the keeper, returning the blake3 hash of the
/// ciphertext on success.
pub(crate) async fn upload_blob(
    conn: Connection,
    keep: [u8; 16],
    board: String,
    blob: KeptBlob,
    store: Arc<dyn BlobIo>,
) -> Result<[u8; 32]> {
    upload_blob_with_timeout(conn, keep, board, blob, BLOB_STALL_TIMEOUT, store).await
}

async fn upload_blob_with_timeout(
    conn: Connection,
    keep: [u8; 16],
    board: String,
    blob: KeptBlob,
    stall_timeout: Duration,
    store: Arc<dyn BlobIo>,
) -> Result<[u8; 32]> {
    let mut src = store
        .open_source(&board, &blob.hash, 0)
        .await?
        .ok_or_else(|| anyhow::Error::new(blobs::Missing))?;
    let plain_len = src.total();
    ensure!(src.offset() == 0, "blob source must start at 0");
    let total_ct = ciphertext_len(plain_len);

    // Pass 1: verify plaintext blake3 against `blob.hash` and compute the ciphertext hash up front.
    let mut enc = Encryptor::new(blob.key, blob.id, plain_len)?;
    let mut plain_hasher = blake3::Hasher::new();
    let mut ct_hasher = blake3::Hasher::new();
    let mut rbuf = vec![0u8; READ_CHUNK];
    let mut ct_buf = Vec::with_capacity(CIPHER_CHUNK);
    let mut hashed_ct = 0u64;
    loop {
        let n = src.read(&mut rbuf).await?;
        if n == 0 {
            break;
        }
        plain_hasher.update(&rbuf[..n]);
        ct_buf.clear();
        enc.push(&rbuf[..n], &mut ct_buf)?;
        if !ct_buf.is_empty() {
            ct_hasher.update(&ct_buf);
            hashed_ct += ct_buf.len() as u64;
            #[cfg(target_arch = "wasm32")]
            rt::sleep(Duration::ZERO).await;
        }
    }
    if plain_hasher.finalize().to_hex().as_str() != blob.hash {
        return Err(blobs::Corrupt.into());
    }
    ct_buf.clear();
    enc.finish(&mut ct_buf)?;
    if !ct_buf.is_empty() {
        ct_hasher.update(&ct_buf);
        hashed_ct += ct_buf.len() as u64;
    }
    ensure!(hashed_ct == total_ct, "encrypted size mismatch ({hashed_ct} != {total_ct})");
    let ct_hash = *ct_hasher.finalize().as_bytes();
    drop(src);

    // Open bi stream and send BlobPut header.
    let (mut send, mut recv) = with_stall_timeout(stall_timeout, "open_bi", conn.open_bi()).await?;
    let req = BlobReq::Put(BlobPut { keep, id: blob.id, total: total_ct, hash: ct_hash });
    with_stall_timeout(stall_timeout, "write_req", write_msg(&mut send, &req)).await?;

    let send_offset = match with_stall_timeout(stall_timeout, "read_resp", read_msg::<BlobPutResp>(&mut recv)).await? {
        BlobPutResp::Have => {
            let _ = send.finish();
            return Ok(ct_hash);
        }
        BlobPutResp::Refused { why } => {
            let _ = send.finish();
            return Err(Refused { why }.into());
        }
        BlobPutResp::Send { offset } => offset,
    };
    ensure!(send_offset <= total_ct, "keeper requested offset {send_offset} past total {total_ct}");

    // Pass 2: stream ciphertext from `send_offset..total_ct`.
    if send_offset < total_ct {
        let start_chunk = send_offset / CIPHER_CHUNK as u64;
        let mut skip = (send_offset % CIPHER_CHUNK as u64) as usize;
        let mut enc = Encryptor::from_chunk(blob.key, blob.id, plain_len, start_chunk)?;
        let file_off = enc.file_offset();
        let mut src = store
            .open_source(&board, &blob.hash, file_off)
            .await?
            .ok_or_else(|| anyhow::Error::new(blobs::Missing))?;
        ensure!(src.total() == plain_len, "blob {} changed size during upload", blob.hash);
        ensure!(src.offset() <= file_off, "blob source sought past {file_off}");

        // Advance if the BlobSource does not support seeking directly to `file_off`.
        let mut to_discard = file_off - src.offset();
        while to_discard > 0 {
            let take = (to_discard as usize).min(rbuf.len());
            let n = src.read(&mut rbuf[..take]).await?;
            ensure!(n > 0, "unexpected EOF seeking blob source");
            to_discard -= n as u64;
        }

        let mut sent = 0u64;
        loop {
            let n = src.read(&mut rbuf).await?;
            if n == 0 {
                break;
            }
            ct_buf.clear();
            enc.push(&rbuf[..n], &mut ct_buf)?;
            sent += write_ct_slice(&mut send, &ct_buf, &mut skip, stall_timeout).await?;
        }
        ct_buf.clear();
        enc.finish(&mut ct_buf)?;
        sent += write_ct_slice(&mut send, &ct_buf, &mut skip, stall_timeout).await?;
        ensure!(sent == total_ct - send_offset, "short upload ({sent} != {})", total_ct - send_offset);
    }

    send.finish()?;
    if with_stall_timeout(stall_timeout, "stopped", send.stopped()).await?.is_some() {
        bail!("keeper stopped upload stream");
    }
    // Wait for server to finish its send half (or report a reset on hash/quota error).
    let mut eof = [0u8; 1];
    with_stall_timeout(stall_timeout, "read_eof", recv.read(&mut eof)).await?;
    Ok(ct_hash)
}

async fn write_ct_slice(
    send: &mut SendStream,
    ct: &[u8],
    skip: &mut usize,
    stall_timeout: Duration,
) -> Result<u64> {
    if *skip >= ct.len() {
        *skip -= ct.len();
        return Ok(0);
    }
    let slice = &ct[*skip..];
    *skip = 0;
    #[cfg(target_arch = "wasm32")]
    {
        for part in slice.chunks(WEB_WRITE_SLICE) {
            with_stall_timeout(stall_timeout, "write_ct", send.write_all(part)).await?;
            rt::sleep(Duration::ZERO).await;
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    with_stall_timeout(stall_timeout, "write_ct", send.write_all(slice)).await?;
    Ok(slice.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use ref_keep::entry::{Entry, KIND_COMMENT_SNAPSHOT, KIND_SNAPSHOT, KIND_UPDATE};
    use ref_keep::record::SignedKeep;
    use ref_keep::wire::{Limits, State};

    #[cfg(not(target_arch = "wasm32"))]
    fn test_events() -> (Events, std::sync::mpsc::Receiver<SyncEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Events::new_std(tx), rx)
    }

    #[test]
    fn append_framed_packs_length_and_body_and_coalesces() {
        let mut buf = Vec::new();
        append_framed(&mut buf, b"hi").unwrap();
        append_framed(&mut buf, b"world").unwrap();
        assert_eq!(buf, [0, 0, 0, 2, b'h', b'i', 0, 0, 0, 5, b'w', b'o', b'r', b'l', b'd']);
    }

    #[test]
    fn fill_batch_keeps_valid_prefix_on_oversized_frame() {
        let mut queue = VecDeque::from([b"ok1".to_vec(), b"ok2".to_vec(), b"too-large".to_vec(), b"after".to_vec()]);
        let mut batch = Vec::new();
        let mut carry = None;
        let first = queue.pop_front().unwrap();
        let outcome = fill_batch(&mut batch, first, &mut carry, &mut || queue.pop_front(), 5, 1024, 64);
        assert_eq!(outcome, BatchOutcome::Oversized);
        assert_eq!(batch, [0, 0, 0, 3, b'o', b'k', b'1', 0, 0, 0, 3, b'o', b'k', b'2']);
        assert!(carry.is_none());
        assert_eq!(queue.into_iter().collect::<Vec<_>>(), vec![b"after".to_vec()]);

        // An oversized first frame produces an empty batch and signals Oversized.
        let mut queue = VecDeque::from([b"too-large".to_vec()]);
        let first = queue.pop_front().unwrap();
        let outcome = fill_batch(&mut batch, first, &mut carry, &mut || queue.pop_front(), 5, 1024, 64);
        assert_eq!(outcome, BatchOutcome::Oversized);
        assert!(batch.is_empty());
    }

    #[test]
    fn fill_batch_caps_bytes_and_frames_in_fifo_order() {
        let inputs = [b"aa".to_vec(), b"bbb".to_vec(), b"cc".to_vec(), b"dddd".to_vec(), b"e".to_vec()];
        let mut queue: VecDeque<Vec<u8>> = inputs.iter().cloned().collect();
        let mut carry = None;
        let mut batch = Vec::new();
        let mut batches = Vec::new();
        let mut decoded = Vec::new();
        // max_batch_bytes = 14 fits at most "aa"(6)+"bbb"(7)=13, leaving "cc"(6) carried over.
        loop {
            let Some(first) = carry.take().or_else(|| queue.pop_front()) else { break };
            let outcome = fill_batch(&mut batch, first, &mut carry, &mut || queue.pop_front(), 100, 14, 2);
            assert_eq!(outcome, BatchOutcome::Ready);
            assert!(batch.len() <= 14);
            let mut rest = batch.as_slice();
            let mut count = 0;
            while !rest.is_empty() {
                let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
                decoded.push(rest[4..4 + len].to_vec());
                rest = &rest[4 + len..];
                count += 1;
            }
            assert!(count <= 2);
            batches.push(count);
        }
        assert_eq!(decoded, inputs);
        assert!(batches.len() >= 3);

        // A single valid frame larger than max_batch_bytes still fits alone.
        let mut queue = VecDeque::from([vec![7u8; 20], b"z".to_vec()]);
        let first = queue.pop_front().unwrap();
        let outcome = fill_batch(&mut batch, first, &mut carry, &mut || queue.pop_front(), 100, 14, 2);
        assert_eq!(outcome, BatchOutcome::Ready);
        assert_eq!(batch.len(), 24);
        assert!(carry.is_none());
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn parse_addr_supports_node_relay_node_ip_and_tickets() {
        let key = SecretKey::from_bytes(&[7; 32]);
        let id = key.public();

        let relay = parse_addr(&format!("{id}@https://relay.miref.e18.us:8443/")).unwrap();
        assert_eq!(relay.id, id);
        assert_eq!(
            relay.relay_urls().next().map(ToString::to_string).as_deref(),
            Some("https://relay.miref.e18.us:8443/")
        );

        let direct = parse_addr(&format!("{id}@127.0.0.1:47182")).unwrap();
        assert_eq!(direct.id, id);
        assert_eq!(direct.ip_addrs().next().map(|a| a.to_string()).as_deref(), Some("127.0.0.1:47182"));

        let ticket = crate::encode_ticket(&relay);
        assert_eq!(parse_addr(&ticket), Some(relay));

        assert!(parse_addr("").is_none());
        assert!(parse_addr(&format!("{id}@")).is_none());
        assert!(parse_addr("not-an-id@https://relay.miref.e18.us:8443").is_none());
        assert!(parse_addr(&format!("{id}@not a url")).is_none());
    }

    #[test]
    fn header_peek_matches_every_to_and_from_keeper_variant_and_large_frames() {
        let keep = [0x33u8; 16];
        let rec = SignedKeep { head: b"{}".to_vec(), sig: [1; 64], acl: b"{}".to_vec() };
        let big_entry = Entry {
            kind: KIND_SNAPSHOT,
            epoch: 2,
            covers: 99,
            author: [2; 32],
            salt: [3; 24],
            ct: vec![0xaa; 2 * 1024 * 1024],
            sig: [4; 64],
        };
        let upd = Entry { kind: KIND_UPDATE, ct: vec![1, 2, 3], ..big_entry.clone() };

        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Hello { v: 1, caps: vec![] }).unwrap()),
            Some(OutgoingHeader::Other)
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Open { keep, proof: None, after: 5 }).unwrap()),
            Some(OutgoingHeader::Other)
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Close { keep }).unwrap()),
            Some(OutgoingHeader::Other)
        );
        assert_eq!(
            peek_to_keeper(
                &kwire::encode(&ToKeeper::Put { keep, tag: u32::MAX, record: rec.clone(), snapshot: Some(big_entry.clone()) })
                    .unwrap()
            ),
            Some(OutgoingHeader::Tagged { tag: u32::MAX, is_append: false })
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Append { keep, tag: 300_000, entry: upd }).unwrap()),
            Some(OutgoingHeader::Tagged { tag: 300_000, is_append: true })
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Compact { keep, tag: 42, entry: big_entry.clone() }).unwrap()),
            Some(OutgoingHeader::Tagged { tag: 42, is_append: false })
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Heads { keep, from_rev: 1 }).unwrap()),
            Some(OutgoingHeader::Other)
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Blobs { keep }).unwrap()),
            Some(OutgoingHeader::Other)
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::AccountResume { sub: "1".into() }).unwrap()),
            Some(OutgoingHeader::Account)
        );
        assert_eq!(
            peek_to_keeper(&kwire::encode(&ToKeeper::Account { token: "tok".into() }).unwrap()),
            Some(OutgoingHeader::Account)
        );
        let small_snap = Entry { ct: vec![1, 2, 3], ..big_entry.clone() };
        let small_csnap = Entry { kind: KIND_COMMENT_SNAPSHOT, ct: vec![4, 5, 6], ..big_entry.clone() };
        let put_v2_bytes = kwire::encode(&ToKeeper::PutV2 {
            keep,
            tag: 999_999,
            record: rec.clone(),
            snapshot: Some(small_snap),
            comment_snapshot: Some(small_csnap),
        })
        .unwrap();
        assert!(put_v2_bytes.len() < 1024);
        assert_eq!(
            peek_to_keeper(&put_v2_bytes),
            Some(OutgoingHeader::Tagged { tag: 999_999, is_append: false })
        );
        assert_eq!(peek_to_keeper(&[10, 0]), None);
        assert_eq!(peek_to_keeper(&[9, 0]), None);
        assert_eq!(peek_to_keeper(&[4, 0, 1]), None);

        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Hello { v: 1, caps: vec![], limits: Limits::default() }).unwrap()),
            Some(IncomingHeader::Hello)
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Opened { keep, record: rec.clone(), state: State::default() }).unwrap()),
            Some(IncomingHeader::Board { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Refused { keep, why: 2 }).unwrap()),
            Some(IncomingHeader::Board { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Record { keep, record: rec }).unwrap()),
            Some(IncomingHeader::Board { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Entry { keep, seq: u64::MAX, entry: big_entry }).unwrap()),
            Some(IncomingHeader::Entry { keep, seq: u64::MAX })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Ack { tag: 123_456, seq: 987_654_321, state: State::default() }).unwrap()),
            Some(IncomingHeader::Ack { tag: 123_456, seq: 987_654_321 })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Nack { tag: 77, why: 8 }).unwrap()),
            Some(IncomingHeader::Nack { tag: 77 })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Heads { keep, heads: vec![] }).unwrap()),
            Some(IncomingHeader::Board { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Blobs { keep, ids: vec![], more: false }).unwrap()),
            Some(IncomingHeader::Board { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Account { ok: true, why: 0 }).unwrap()),
            Some(IncomingHeader::Account)
        );
        let zero = [0u8; 16];
        assert_eq!(
            peek_from_keeper(
                &kwire::encode(&FromKeeper::Mine { cards: vec![], more: false, active: 1, off: 0, limit: 20 }).unwrap()
            ),
            Some(IncomingHeader::AccountOnly)
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::CardAck { keep: zero, why: 1, rev: 0 }).unwrap()),
            Some(IncomingHeader::Card { keep: zero })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::Card { keep, rev: 3, card: vec![1, 2] }).unwrap()),
            Some(IncomingHeader::Card { keep })
        );
        assert_eq!(
            peek_from_keeper(&kwire::encode(&FromKeeper::KeyReg { why: 0, r#gen: 1, kid: [7; 8] }).unwrap()),
            Some(IncomingHeader::AccountOnly)
        );
        for device in [
            FromKeeper::DeviceAck { id: zero, why: 0, left_ms: 1 },
            FromKeeper::DeviceAsk { id: zero, node: [1; 32], req: vec![2], left_ms: 3 },
            FromKeeper::DeviceAnswer { id: zero, from: [1; 32], ans: vec![2] },
            FromKeeper::DeviceGone { id: zero },
        ] {
            assert_eq!(peek_from_keeper(&kwire::encode(&device).unwrap()), Some(IncomingHeader::AccountOnly));
        }
        // Unknown future variant and truncated inputs are skipped cleanly.
        assert_eq!(peek_from_keeper(&[18, 0]), None);
        assert_eq!(peek_from_keeper(&[11, 0]), None);
        assert_eq!(peek_from_keeper(&[4, 0, 1, 2]), None);
        assert_eq!(peek_from_keeper(&[]), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn bad_keeper_addr_clears_previous_address_and_emits_error() {
        let (events, rx) = test_events();
        let mut client = KeeperClient::default();
        let id = SecretKey::from_bytes(&[5; 32]).public();
        let valid = format!("{id}@127.0.0.1:47182");

        client.open("b1".into(), [1; 16], None, 0, &events);
        assert!(client.set_addr(Some(valid), &events));
        assert!(client.addr.is_some());

        // Switching to a malformed address clears the old one and reports Error.
        assert!(!client.set_addr(Some("not-valid-addr".into()), &events));
        assert!(client.addr.is_none());
        assert!(client.addr_str.is_none());
        assert!(matches!(rx.try_recv(), Ok(SyncEvent::Error(m)) if m.contains("bad keeper address")));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn explicit_open_can_rewind_after_and_send_while_down_does_not_queue() {
        let (events, _rx) = test_events();
        let mut client = KeeperClient::default();
        let keep = [0x22; 16];

        client.open("b1".into(), keep, None, 10, &events);
        assert_eq!(client.boards["b1"].after, 10);

        // Sending while disconnected drops the frame cleanly (no transport queue).
        client.send("b1", kwire::encode(&ToKeeper::Blobs { keep }).unwrap());

        // Explicit reopen with a lower `after` rewinds the cursor.
        client.open("b1".into(), keep, None, 4, &events);
        assert_eq!(client.boards["b1"].after, 4);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn upload_retry_defers_until_deadline_and_clears_on_set_blobs() {
        let (events, _rx) = test_events();
        let mut client = KeeperClient::default();
        let keep = [0x33; 16];
        let hash = "a".repeat(64);
        let blob = KeptBlob { hash: hash.clone(), id: [1; 16], key: [2; 32], upload: true };

        client.open("b1".into(), keep, None, 0, &events);
        client.boards.get_mut("b1").unwrap().up = true;
        client.set_blobs("b1", vec![blob.clone()]);

        let t0 = Instant::now();
        assert!(client.next_upload(t0).is_some());

        client.defer_upload("b1".into(), hash.clone(), t0 + Duration::from_secs(5));
        assert!(client.next_upload(t0 + Duration::from_secs(4)).is_none());
        assert!(client.next_upload(t0 + Duration::from_secs(5)).is_some());

        // Explicit set_blobs resets retry delay for the board.
        client.defer_upload("b1".into(), hash, t0 + Duration::from_secs(50));
        assert!(client.next_upload(t0 + Duration::from_secs(10)).is_none());
        client.set_blobs("b1", vec![blob]);
        assert!(client.next_upload(t0 + Duration::from_secs(10)).is_some());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn quick_close_backs_off_and_healthy_connection_resets_failures() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let srv = Endpoint::builder(iroh::endpoint::presets::Minimal)
                .alpns(vec![ref_keep::ALPN_KEEP.to_vec()])
                .bind()
                .await
                .unwrap();
            let cli = Endpoint::builder(iroh::endpoint::presets::Minimal).bind().await.unwrap();
            let port = srv.bound_sockets()[0].port();
            let srv_sock = SocketAddr::from(([127, 0, 0, 1], port));
            let srv_addr = EndpointAddr::new(srv.id()).with_ip_addr(srv_sock);
            let srv_addr_str = format!("{}@{srv_sock}", srv.id());

            let (events, _rx) = test_events();
            let (tx, _rx_msg) = mpsc::unbounded_channel();
            let mut client = KeeperClient::default();
            client.set_addr(Some(srv_addr_str), &events);
            client.open("b1".into(), [0x44; 16], None, 0, &events);

            let connect_pair = || async {
                let accept = async { srv.accept().await.unwrap().accept().unwrap().await.unwrap() };
                let dial = async { cli.connect(srv_addr.clone(), ref_keep::ALPN_KEEP).await.unwrap() };
                tokio::join!(accept, dial)
            };

            let t0 = Instant::now();

            // 1. Quick close without Hello -> failures 1 (2s backoff).
            let (_sc1, cc1) = connect_pair().await;
            assert!(client.on_connected(cc1, t0, &tx, &events));
            client.on_closed(t0 + Duration::from_millis(50), false, &events);
            assert_eq!(client.failures, 1);
            assert_eq!(client.next_dial, Some(t0 + Duration::from_millis(50) + Duration::from_secs(2)));

            // 2. Quick close WITH Hello (< 30s) -> failures 2 (4s backoff), not cleared!
            let (_sc2, cc2) = connect_pair().await;
            let t1 = t0 + Duration::from_secs(3);
            assert!(client.on_connected(cc2, t1, &tx, &events));
            let sid2 = client.active_sid().unwrap();
            let hello = kwire::encode(&FromKeeper::Hello { v: 1, caps: vec![], limits: Limits::default() }).unwrap();
            client.on_frame(sid2, hello.clone(), &events);
            client.on_closed(t1 + Duration::from_secs(1), false, &events);
            assert_eq!(client.failures, 2);
            assert_eq!(client.next_dial, Some(t1 + Duration::from_secs(1) + Duration::from_secs(4)));

            // nudge_dial clears next_dial without resetting failures.
            client.nudge_dial();
            assert_eq!(client.next_dial, None);
            assert_eq!(client.failures, 2);

            // 3. Connection that receives Hello and stays up >= 30s resets failures before next drop.
            let (_sc3, cc3) = connect_pair().await;
            let t2 = t1 + Duration::from_secs(6);
            assert!(client.on_connected(cc3, t2, &tx, &events));
            let sid3 = client.active_sid().unwrap();
            client.on_frame(sid3, hello, &events);
            client.check_healthy(t2 + HEALTHY_CONN_AGE);
            assert_eq!(client.failures, 0);
            client.on_closed(t2 + HEALTHY_CONN_AGE + Duration::from_secs(1), false, &events);
            assert_eq!(client.failures, 1);
            assert_eq!(
                client.next_dial,
                Some(t2 + HEALTHY_CONN_AGE + Duration::from_secs(1) + Duration::from_secs(2))
            );

            cli.close().await;
            srv.close().await;
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn blob_streams_enforce_stall_timeout_max_blob_bytes_and_local_plaintext_hash() {
        use crate::BlobStore;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TmpStore(PathBuf);
        impl BlobStore for TmpStore {
            fn path(&self, board: &str, hash: &str) -> PathBuf {
                self.0.join(board).join(hash)
            }
            fn has(&self, board: &str, hash: &str) -> bool {
                self.path(board, hash).is_file()
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "ref-sync-keeper-unit-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(dir.join("b1")).unwrap();
        let store: Arc<dyn BlobIo> = Arc::new(blobs::fs::FsBlobIo::new(Arc::new(TmpStore(dir.clone()))));
        let (events, _rx) = test_events();

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let srv = Endpoint::builder(iroh::endpoint::presets::Minimal)
                .alpns(vec![ref_keep::ALPN_KEEP.to_vec()])
                .bind()
                .await
                .unwrap();
            let cli = Endpoint::builder(iroh::endpoint::presets::Minimal).bind().await.unwrap();
            let port = srv.bound_sockets()[0].port();
            let srv_addr = EndpointAddr::new(srv.id()).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));

            let (sc, cc) = tokio::join!(
                async { srv.accept().await.unwrap().accept().unwrap().await.unwrap() },
                async { cli.connect(srv_addr, ref_keep::ALPN_KEEP).await.unwrap() }
            );

            let bi_count = Arc::new(AtomicUsize::new(0));
            let bi_count_srv = bi_count.clone();
            let hold_streams = Arc::new(tokio::sync::Mutex::new(Vec::new()));
            let hold_srv = hold_streams.clone();
            let srv_task = tokio::spawn(async move {
                while let Ok((mut send, mut recv)) = sc.accept_bi().await {
                    bi_count_srv.fetch_add(1, Ordering::SeqCst);
                    let req: BlobReq = read_msg(&mut recv).await.unwrap();
                    match req {
                        BlobReq::Get(g) if g.id == [0x11; 16] => {
                            // Oversized total response (> max_blob_bytes).
                            write_msg(&mut send, &BlobGetResp::Ok { total: 4096, offset: 0 }).await.unwrap();
                            let _ = send.finish();
                        }
                        BlobReq::Get(_) | BlobReq::Put(_) | BlobReq::Pass(_) => {
                            // Hold stream open without replying -> triggers stall timeout.
                            hold_srv.lock().await.push((send, recv));
                        }
                    }
                }
            });

            let keep = [0x99; 16];
            let short = Duration::from_millis(120);

            // 1. Corrupt local file fails upload before opening any stream (Finding 9).
            let expected_hash = blake3::hash(b"good-content").to_hex().to_string();
            std::fs::write(dir.join("b1").join(&expected_hash), b"corrupted-disk-bytes").unwrap();
            let bad_local = KeptBlob { hash: expected_hash, id: [0x22; 16], key: [3; 32], upload: true };
            let err = upload_blob_with_timeout(cc.clone(), keep, "b1".into(), bad_local, short, store.clone())
                .await
                .unwrap_err();
            assert!(err.is::<blobs::Corrupt>(), "expected Corrupt, got {err:#}");
            assert_eq!(bi_count.load(Ordering::SeqCst), 0, "corrupt local file must not open a stream");

            // 2. Download exceeding `max_blob_bytes` fails immediately as Corrupt (Finding 10).
            let over = KeptBlob { hash: "b".repeat(64), id: [0x11; 16], key: [4; 32], upload: false };
            let rep = fetch_blob_with_timeout(cc.clone(), Arc::default(), keep, "b1".into(), over, None, 1024, short, store.clone(), events.clone()).await;
            assert!(rep.result.unwrap_err().is::<blobs::Corrupt>());

            // 3. Stalled download times out cleanly instead of hanging (Finding 8).
            let stall_dl = KeptBlob { hash: "c".repeat(64), id: [0x33; 16], key: [5; 32], upload: false };
            let rep = fetch_blob_with_timeout(cc.clone(), Arc::default(), keep, "b1".into(), stall_dl, None, 65536, short, store.clone(), events).await;
            let err = rep.result.unwrap_err();
            assert!(err.to_string().contains("stalled"), "expected stall timeout, got {err:#}");

            // 4. Stalled upload (never receives BlobPutResp) times out cleanly (Finding 8).
            let ok_data = b"valid-upload-payload";
            let ok_hash = blake3::hash(ok_data).to_hex().to_string();
            std::fs::write(dir.join("b1").join(&ok_hash), ok_data).unwrap();
            let stall_up = KeptBlob { hash: ok_hash, id: [0x44; 16], key: [6; 32], upload: true };
            let err = upload_blob_with_timeout(cc, keep, "b1".into(), stall_up, short, store).await.unwrap_err();
            assert!(err.to_string().contains("stalled"), "expected stall timeout, got {err:#}");

            srv_task.abort();
            cli.close().await;
            srv.close().await;
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
