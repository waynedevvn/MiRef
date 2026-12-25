//! Core library for `miref-keeper` (no networking, no `ref-core`, no Loro).
//!
//! Coordinates per-board state machines ([`board::Board`]), crash-safe disk storage
//! ([`store::BoardStore`]), encrypted image storage ([`blobs::BlobBackend`]), and server-wide
//! limits, bans, storage budgets, and monthly traffic accounting ([`limits`]).

pub mod account;
pub mod admin;
pub mod blob_r2;
pub mod blobs;
pub mod board;
pub mod devices;
pub mod limits;
pub mod metrics;
pub mod relay;
pub mod server;
pub mod store;
pub mod web_blobs;

use crate::blobs::{BlobBackend, DiskBlobBackend};
use crate::board::{Board, Caller, Target};
use crate::limits::{AccountsMode, Bans, Limits, RateLimiter, StorageStatus, TrafficMeter, disk_free_bytes};
use crate::store::BoardStore;
use anyhow::Result;
use ref_keep::account::cap_account;
use ref_keep::entry::{KIND_COMMENT_SNAPSHOT, KIND_SNAPSHOT, verify_entry};
use ref_keep::record::{verify, verify_first};
use ref_keep::wire::{
    BlobGet, BlobGetResp, BlobPut, BlobPutResp, CardRow, FromKeeper, REASON_BAD_REQUEST,
    REASON_BAD_SIGNATURE, REASON_BANNED, REASON_BUSY, REASON_NO_WRITE, REASON_NOT_ALLOWED,
    REASON_NOT_KEPT, REASON_OVER_LIMIT, REASON_RATE_LIMITED, REASON_SIGN_IN_NEEDED,
    REASON_STALE_EPOCH, REASON_TURNED_OFF, State, ToKeeper,
};
use ref_keep::PROTOCOL_VERSION;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Unfinished `.part` uploads older than this are deleted by [`Keeper::purge_expired`].
const STALE_PART_MS: u64 = 7 * 86_400_000;
/// Unfinished uploads one board may hold at a time.
const MAX_PARTS_PER_BOARD: usize = 16;
/// Card bytes put into one `FromKeeper::Mine` frame (lower when the control-frame limit is).
const MINE_FRAME_CARD_BYTES: usize = 256 * 1024;
/// Room for a card row's own fields in a `Mine` frame.
const CARD_ROW_OVERHEAD: usize = 64;
/// `Mine` calls one account may make per minute: each one can read 20 cards under the global lock.
const MINE_PER_MINUTE: usize = 30;

/// Result of starting a [`BlobPut`] stream.
pub enum BlobPutStart {
    Have,
    Send { offset: u64, writer: Box<dyn Write + Send> },
    Refused { why: u8 },
}

/// Result of starting a [`BlobGet`] stream.
pub enum BlobGetStart {
    Ok { total: u64, offset: u64, reader: Box<dyn Read + Send> },
    Missing,
    Refused { why: u8 },
}

/// Summary of one kept board (for `miref-keeper ls` and metrics).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardSummary {
    pub keep_id: [u8; 16],
    pub founder: [u8; 32],
    pub state: State,
    pub off: bool,
    pub moved: Option<[u8; 16]>,
    pub last_use_ms: u64,
    pub last_signer_open_ms: u64,
}

/// Multi-board keeper state combining boards, blobs, bans, rate limits, storage and traffic budgets.
pub struct Keeper {
    root: PathBuf,
    keeper_node: [u8; 32],
    limits: Arc<Limits>,
    bans: Bans,
    traffic: TrafficMeter,
    rate_limiter: Arc<Mutex<RateLimiter>>,
    blobs: Arc<dyn BlobBackend>,
    boards: HashMap<[u8; 16], Board>,
    total_stored_bytes: u64,
    disk_free_override: Option<u64>,
    relay: relay::Relay,
    mine_calls: HashMap<[u8; 16], Vec<u64>>,
}

impl Keeper {
    /// Open (or initialize) a keeper rooted at `root` using the disk blob backend.
    pub fn open(root: impl Into<PathBuf>, keeper_node: [u8; 32], limits: Limits, now_ms: u64) -> Result<Self> {
        let root = root.into();
        let blobs: Arc<dyn BlobBackend> = Arc::new(DiskBlobBackend::new(&root));
        Self::with_backend(root, keeper_node, limits, blobs, now_ms)
    }

    /// Open a keeper with a custom [`BlobBackend`] (used by tests and future R2 tier).
    pub fn with_backend(
        root: impl Into<PathBuf>,
        keeper_node: [u8; 32],
        limits: Limits,
        blobs: Arc<dyn BlobBackend>,
        now_ms: u64,
    ) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("boards"))?;

        let bans = Bans::load(&root.join("bans.json"))?;
        let traffic = TrafficMeter::load(root.join("traffic.json"), now_ms)?;
        let rate_limiter = Arc::new(Mutex::new(RateLimiter::new(
            limits.append_rate_per_sec,
            limits.append_burst,
        )));
        let limits = Arc::new(limits.clamped());

        let mut boards = HashMap::new();
        let mut total_stored_bytes = 0u64;
        for keep_id in BoardStore::list_keep_ids(&root)? {
            let (store, record) = BoardStore::open(&root, &keep_id)?;
            let (head, acl) = verify(&record)?;
            if head.off {
                // An `off` commit may have crashed before its images were deleted.
                let _ = blobs.remove_all(&keep_id);
            }
            let blob_bytes = if head.off { 0 } else { blobs.total_bytes(&keep_id)? };
            let board = Board::new(
                keep_id,
                keeper_node,
                store,
                record,
                head,
                acl,
                blob_bytes,
                Arc::clone(&limits),
                Arc::clone(&rate_limiter),
                Arc::clone(&blobs),
            );
            total_stored_bytes = total_stored_bytes.saturating_add(board.stored_bytes());
            boards.insert(keep_id, board);
        }

        Ok(Self {
            root,
            keeper_node,
            limits,
            bans,
            traffic,
            rate_limiter,
            blobs,
            boards,
            total_stored_bytes,
            disk_free_override: None,
            relay: relay::Relay::default(),
            mine_calls: HashMap::new(),
        })
    }

    /// Shared blob backend (the server hashes finished uploads with it outside the keeper lock).
    pub fn blob_backend(&self) -> Arc<dyn BlobBackend> {
        Arc::clone(&self.blobs)
    }

    /// Optional blob-tier metrics (`None` when using the plain disk backend).
    pub fn blob_tier_stats(&self) -> Option<crate::blobs::BlobTierStats> {
        self.blobs.tier_stats()
    }

    /// Write in-memory counters (board use/traffic, monthly traffic, blob tier manifest) to disk, fsynced.
    pub fn flush(&mut self) -> Result<()> {
        let mut first_err = None;
        for board in self.boards.values_mut() {
            if let Err(e) = board.flush() {
                first_err.get_or_insert(e);
            }
        }
        if let Err(e) = self.traffic.flush() {
            first_err.get_or_insert(e);
        }
        if let Err(e) = self.blobs.flush() {
            first_err.get_or_insert(e);
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Drop a board from memory when `miref-keeper rm` deleted its folder under a running
    /// keeper. Returns true if it was dropped.
    pub fn evict_if_removed(&mut self, keep: &[u8; 16]) -> bool {
        if self.boards.get(keep).is_none_or(Board::exists_on_disk) {
            return false;
        }
        self.boards.remove(keep);
        let _ = self.blobs.remove_all(keep);
        self.total_stored_bytes = self.boards.values().map(Board::stored_bytes).sum();
        true
    }

    /// Drop every board `miref-keeper rm` deleted under the running keeper (used before a
    /// metrics scrape so the board and byte counts do not keep a removed board).
    pub fn evict_removed_boards(&mut self) -> usize {
        let keeps: Vec<[u8; 16]> = self.boards.keys().copied().collect();
        keeps.iter().filter(|k| self.evict_if_removed(k)).count()
    }

    /// Re-read a board's blob bytes (committed + unfinished parts) and update the totals.
    fn refresh_blob_bytes(&mut self, keep: &[u8; 16]) {
        let Some(board) = self.boards.get_mut(keep) else {
            return;
        };
        let Ok(fresh) = self.blobs.total_bytes(keep) else {
            return;
        };
        let before = board.stored_bytes();
        board.update_blob_bytes(fresh);
        self.total_stored_bytes = self.total_stored_bytes.saturating_sub(before).saturating_add(board.stored_bytes());
    }

    /// Count an interrupted upload's `.part` bytes right away.
    pub fn note_interrupted_blob_put(&mut self, keep: &[u8; 16]) {
        self.refresh_blob_bytes(keep);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn keeper_node(&self) -> [u8; 32] {
        self.keeper_node
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn bans(&self) -> &Bans {
        &self.bans
    }

    /// Override the filesystem free-space reading (for deterministic tests).
    pub fn set_disk_free_override(&mut self, bytes: Option<u64>) {
        self.disk_free_override = bytes;
    }

    fn effective_disk_free(&self) -> Option<u64> {
        self.disk_free_override.or_else(|| disk_free_bytes(&self.root))
    }

    pub fn storage_status(&self) -> StorageStatus {
        let disk_free_bytes = self.effective_disk_free();
        let alert = self.limits.storage_alert(self.total_stored_bytes, disk_free_bytes);
        StorageStatus {
            stored_bytes: self.total_stored_bytes,
            disk_free_bytes,
            alert,
        }
    }

    pub fn traffic_bytes(&mut self, now_ms: u64) -> u64 {
        self.traffic.bytes_sent(now_ms)
    }

    pub fn record_traffic(&mut self, bytes: u64, now_ms: u64) -> Result<u64> {
        self.traffic.record(bytes, now_ms)
    }

    pub fn board(&self, keep: &[u8; 16]) -> Option<&Board> {
        self.boards.get(keep)
    }

    pub fn board_state(&self, keep: &[u8; 16]) -> Option<State> {
        self.boards.get(keep).map(Board::state)
    }

    pub fn is_subscribed(&self, keep: &[u8; 16], node: &[u8; 32]) -> bool {
        self.boards.get(keep).is_some_and(|b| b.is_subscribed(node))
    }

    pub fn subscribers(&self, keep: &[u8; 16]) -> Vec<[u8; 32]> {
        self.boards.get(keep).map(Board::subscribers).unwrap_or_default()
    }

    pub fn active_subscribers(&mut self, keep: &[u8; 16], now_ms: u64) -> Vec<[u8; 32]> {
        self.boards.get_mut(keep).map(|b| b.active_subscribers(now_ms)).unwrap_or_default()
    }

    /// Unsubscribe `node` from one board.
    pub fn unsubscribe_board(&mut self, keep: &[u8; 16], node: &[u8; 32]) {
        if let Some(board) = self.boards.get_mut(keep) {
            board.unsubscribe(node);
        }
    }

    /// Unsubscribe `node` from every board (call when a client connection closes).
    pub fn disconnect_node(&mut self, node: &[u8; 32]) {
        for board in self.boards.values_mut() {
            board.unsubscribe(node);
        }
    }

    /// Reload `bans.json` from disk, evicting any newly banned boards or nodes.
    pub fn reload_bans(&mut self) -> Result<(Vec<[u8; 16]>, Vec<[u8; 32]>)> {
        let fresh = Bans::load(&self.root.join("bans.json"))?;
        let new_boards: Vec<[u8; 16]> = fresh
            .boards
            .iter()
            .filter(|b| !self.bans.boards.contains(*b))
            .copied()
            .collect();
        let new_nodes: Vec<[u8; 32]> = fresh
            .nodes
            .iter()
            .filter(|n| !self.bans.nodes.contains(*n))
            .copied()
            .collect();
        self.bans = fresh;
        for keep in &new_boards {
            if let Some(board) = self.boards.get_mut(keep) {
                for sub in board.subscribers() {
                    board.unsubscribe(&sub);
                }
            }
        }
        for node in &new_nodes {
            self.disconnect_node(node);
        }
        Ok((new_boards, new_nodes))
    }

    pub fn list_boards(&self) -> Vec<BoardSummary> {
        let mut out: Vec<_> = self
            .boards
            .values()
            .map(|b| {
                let m = b.meta();
                BoardSummary {
                    keep_id: b.keep_id(),
                    founder: m.founder,
                    state: b.state(),
                    off: m.off,
                    moved: m.moved,
                    last_use_ms: m.last_use_ms,
                    last_signer_open_ms: m.last_signer_open_ms,
                }
            })
            .collect();
        out.sort_unstable_by_key(|s| s.keep_id);
        out
    }

    pub fn active_board_count_for_founder(&self, founder: &[u8; 32]) -> usize {
        self.boards
            .values()
            .filter(|b| !b.is_off() && &b.meta().founder == founder)
            .count()
    }

    /// Boards a founder turned off that are still retained (30 / 180 days).
    pub fn off_board_count_for_founder(&self, founder: &[u8; 32]) -> usize {
        self.boards
            .values()
            .filter(|b| b.is_off() && &b.meta().founder == founder)
            .count()
    }

    pub fn active_board_count_for_account(&self, account: &[u8; 16]) -> usize {
        self.boards
            .values()
            .filter(|b| !b.is_off() && b.meta().account.as_ref() == Some(account))
            .count()
    }

    pub fn off_board_count_for_account(&self, account: &[u8; 16]) -> usize {
        self.boards
            .values()
            .filter(|b| b.is_off() && b.meta().account.as_ref() == Some(account))
            .count()
    }

    /// Binds the caller's open closed-test boards to its account once Account arrives after Open.
    pub fn bind_account_on_boards(&mut self, node: [u8; 32], keeps: &[[u8; 16]], account: [u8; 16]) {
        for keep in keeps {
            if let Some(board) = self.boards.get_mut(keep) {
                board.try_bind_account(&node, account);
            }
        }
    }

    /// A connection of `node` with `keeps` open is now signed in to `account` (or to none). Returns the boards it
    /// had open only through the account entry of another account and may no longer use.
    pub fn account_changed(
        &mut self,
        node: &[u8; 32],
        keeps: &[[u8; 16]],
        account: Option<[u8; 16]>,
        now_ms: u64,
    ) -> Vec<[u8; 16]> {
        keeps
            .iter()
            .filter(|keep| self.boards.get_mut(*keep).is_some_and(|b| b.account_changed(node, account, now_ms)))
            .copied()
            .collect()
    }

    /// Consume one rate-limit token for `node` at `now_ms`.
    pub fn check_rate_limit(&self, node: [u8; 32], now_ms: u64) -> bool {
        self.rate_limiter
            .lock()
            .expect("rate limiter mutex poisoned")
            .allow(node, now_ms)
    }

    pub fn ban_board(&mut self, keep: [u8; 16]) -> Result<()> {
        self.bans.boards.insert(keep);
        if let Some(board) = self.boards.get_mut(&keep) {
            for sub in board.subscribers() {
                board.unsubscribe(&sub);
            }
        }
        self.bans.save(&self.root.join("bans.json"))
    }

    pub fn unban_board(&mut self, keep: &[u8; 16]) -> Result<()> {
        self.bans.boards.remove(keep);
        self.bans.save(&self.root.join("bans.json"))
    }

    pub fn ban_node(&mut self, node: [u8; 32]) -> Result<()> {
        self.bans.nodes.insert(node);
        self.disconnect_node(&node);
        self.bans.save(&self.root.join("bans.json"))
    }

    pub fn unban_node(&mut self, node: &[u8; 32]) -> Result<()> {
        self.bans.nodes.remove(node);
        self.bans.save(&self.root.join("bans.json"))
    }

    /// Delete a board and all its files from disk (`miref-keeper rm`).
    pub fn remove_board(&mut self, keep: &[u8; 16]) -> Result<bool> {
        let Some(board) = self.boards.remove(keep) else {
            return Ok(false);
        };
        let bytes = board.stored_bytes();
        let _ = self.blobs.remove_all(keep);
        let dir = BoardStore::board_dir(&self.root, keep);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        self.total_stored_bytes = self.total_stored_bytes.saturating_sub(bytes);
        Ok(true)
    }

    /// Purge boards past their `off` retention window (30 d / 180 d with `moved`)
    /// or idle active boards with no signer open for 180 days (spec §14.4, §15).
    pub fn purge_expired(&mut self, now_ms: u64) -> Result<usize> {
        devices::purge(&self.root, now_ms);
        let to_remove: Vec<[u8; 16]> = self
            .boards
            .values()
            .filter_map(|b| {
                let m = b.meta();
                if m.off {
                    let off_at = m.off_at_ms.unwrap_or(m.last_use_ms);
                    let retain = self.limits.off_retain_ms(m.moved.is_some());
                    (now_ms.saturating_sub(off_at) >= retain).then_some(b.keep_id())
                } else {
                    let idle = self.limits.idle_board_ms();
                    (now_ms.saturating_sub(m.last_signer_open_ms) >= idle).then_some(b.keep_id())
                }
            })
            .collect();
        let mut removed = 0;
        for id in to_remove {
            if self.remove_board(&id)? {
                removed += 1;
            }
        }
        // Uploads left unfinished for a week are dropped.
        let stale_before = now_ms.saturating_sub(STALE_PART_MS);
        let keeps: Vec<[u8; 16]> = self.boards.keys().copied().collect();
        for keep in keeps {
            if self.blobs.purge_stale_parts(&keep, stale_before).unwrap_or(0) > 0 {
                self.refresh_blob_bytes(&keep);
            }
        }
        Ok(removed)
    }

    /// Handle one control-stream message from `caller` at `now_ms`.
    pub fn handle(&mut self, caller: Caller, msg: ToKeeper, now_ms: u64) -> Vec<(Target, FromKeeper)> {
        match &msg {
            ToKeeper::Hello { .. } => {
                return vec![(
                    Target::Caller,
                    FromKeeper::Hello {
                        v: PROTOCOL_VERSION,
                        caps: vec![ref_keep::cap_keep_comments(), cap_account(), ref_keep::cap_device_add()],
                        limits: self.limits.to_wire(),
                    },
                )];
            }
            ToKeeper::Account { .. } | ToKeeper::AccountResume { .. } => {
                return vec![(
                    Target::Caller,
                    FromKeeper::Account { ok: false, why: REASON_NOT_ALLOWED },
                )];
            }
            ToKeeper::Mine => return self.handle_mine(caller, now_ms),
            ToKeeper::KeyReg { base, r#gen, kid } => {
                return match self.device_caller(&caller, now_ms) {
                    Ok(account) => vec![(Target::Caller, relay::key_reg(&self.root, account, *base, *r#gen, *kid))],
                    Err(why) => vec![(Target::Caller, FromKeeper::KeyReg { why, r#gen: 0, kid: [0; 8] })],
                };
            }
            ToKeeper::DeviceAsk { id, req } => {
                return match self.device_caller(&caller, now_ms) {
                    Ok(account) => self.relay.ask(account, caller.node, *id, req.clone(), now_ms),
                    Err(why) => vec![(Target::Caller, FromKeeper::DeviceAck { id: *id, why, left_ms: 0 })],
                };
            }
            ToKeeper::DeviceAnswer { id, ans } => {
                return match self.device_caller(&caller, now_ms) {
                    Ok(account) => self.relay.answer(account, caller.node, *id, ans.clone(), now_ms),
                    Err(why) => vec![(Target::Caller, FromKeeper::DeviceAck { id: *id, why, left_ms: 0 })],
                };
            }
            _ => {}
        }

        let keep = match &msg {
            ToKeeper::Open { keep, .. }
            | ToKeeper::Close { keep }
            | ToKeeper::Put { keep, .. }
            | ToKeeper::PutV2 { keep, .. }
            | ToKeeper::Append { keep, .. }
            | ToKeeper::Compact { keep, .. }
            | ToKeeper::Heads { keep, .. }
            | ToKeeper::Blobs { keep }
            | ToKeeper::CardPut { keep, .. }
            | ToKeeper::CardGet { keep } => *keep,
            ToKeeper::Hello { .. }
            | ToKeeper::Account { .. }
            | ToKeeper::AccountResume { .. }
            | ToKeeper::Mine
            | ToKeeper::KeyReg { .. }
            | ToKeeper::DeviceAsk { .. }
            | ToKeeper::DeviceAnswer { .. } => unreachable!(),
        };
        self.evict_if_removed(&keep);

        if self.bans.is_node_banned(&caller.node) || self.bans.is_board_banned(&keep) {
            return match msg {
                ToKeeper::Close { .. } => Vec::new(),
                ToKeeper::Put { tag, .. }
                | ToKeeper::PutV2 { tag, .. }
                | ToKeeper::Append { tag, .. }
                | ToKeeper::Compact { tag, .. } => {
                    vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BANNED })]
                }
                ToKeeper::CardPut { .. } | ToKeeper::CardGet { .. } => {
                    vec![(Target::Caller, FromKeeper::CardAck { keep, why: REASON_BANNED, rev: 0 })]
                }
                _ => vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_BANNED })],
            };
        }

        if let Some(board) = self.boards.get_mut(&keep) {
            let before = board.stored_bytes();
            let res = board.handle(caller, msg, now_ms);
            let after = board.stored_bytes();
            self.total_stored_bytes = self.total_stored_bytes.saturating_sub(before).saturating_add(after);
            return res;
        }

        // Board does not exist yet.
        match msg {
            ToKeeper::Put { keep, tag, record, snapshot } => {
                self.handle_found(caller, keep, tag, record, snapshot, None, now_ms)
            }
            ToKeeper::PutV2 { keep, tag, record, snapshot, comment_snapshot } => {
                self.handle_found(caller, keep, tag, record, snapshot, comment_snapshot, now_ms)
            }
            ToKeeper::Close { .. } => Vec::new(),
            ToKeeper::Append { tag, .. } | ToKeeper::Compact { tag, .. } => {
                vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_KEPT })]
            }
            ToKeeper::Open { keep, .. }
            | ToKeeper::Heads { keep, .. }
            | ToKeeper::Blobs { keep } => {
                vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_NOT_KEPT })]
            }
            ToKeeper::CardPut { keep, .. } | ToKeeper::CardGet { keep } => {
                vec![(Target::Caller, FromKeeper::CardAck { keep, why: REASON_NOT_KEPT, rev: 0 })]
            }
            ToKeeper::Hello { .. }
            | ToKeeper::Account { .. }
            | ToKeeper::AccountResume { .. }
            | ToKeeper::Mine
            | ToKeeper::KeyReg { .. }
            | ToKeeper::DeviceAsk { .. }
            | ToKeeper::DeviceAnswer { .. } => unreachable!(),
        }
    }

    /// What every key-register and add-device call needs: not banned, signed in, under the per-node limiter.
    fn device_caller(&self, caller: &Caller, now_ms: u64) -> Result<[u8; 16], u8> {
        if self.bans.is_node_banned(&caller.node) {
            return Err(REASON_BANNED);
        }
        let Some(account) = caller.account else {
            return Err(match self.limits.accounts {
                AccountsMode::Off => REASON_NOT_ALLOWED,
                AccountsMode::Required => REASON_SIGN_IN_NEEDED,
            });
        };
        if !self.check_rate_limit(caller.node, now_ms) {
            return Err(REASON_RATE_LIMITED);
        }
        Ok(account)
    }

    /// A connection of `account` was verified: the open add-device requests of its other devices, and its own
    /// answer if one came while it was away. All for `Target::Caller`.
    pub fn device_account_verified(&mut self, account: [u8; 16], node: [u8; 32], now_ms: u64) -> Vec<(Target, FromKeeper)> {
        if self.bans.is_node_banned(&node) {
            return Vec::new();
        }
        self.relay.on_account(account, node, now_ms)
    }

    /// End add-device requests past their time (`DeviceGone` to the account's devices).
    pub fn expire_device_requests(&mut self, now_ms: u64) -> Vec<(Target, FromKeeper)> {
        self.relay.expire(now_ms)
    }

    /// List the cards of the caller's account in as many frames as needed, and count it as use of its boards.
    fn handle_mine(&mut self, caller: Caller, now_ms: u64) -> Vec<(Target, FromKeeper)> {
        let refused = |why| vec![(Target::Caller, FromKeeper::CardAck { keep: [0; 16], why, rev: 0 })];
        if self.bans.is_node_banned(&caller.node) {
            return refused(REASON_BANNED);
        }
        let Some(account) = caller.account else {
            return refused(match self.limits.accounts {
                AccountsMode::Off => REASON_NOT_ALLOWED,
                AccountsMode::Required => REASON_SIGN_IN_NEEDED,
            });
        };
        let calls = self.mine_calls.entry(account).or_default();
        calls.retain(|t| now_ms.saturating_sub(*t) < 60_000);
        if calls.len() >= MINE_PER_MINUTE {
            return refused(REASON_RATE_LIMITED);
        }
        calls.push(now_ms);

        let mut keeps: Vec<[u8; 16]> = self
            .boards
            .values()
            .filter(|b| b.meta().account == Some(account))
            .map(Board::keep_id)
            .collect();
        keeps.sort_unstable();
        keeps.retain(|keep| !self.evict_if_removed(keep));
        let active = self.active_board_count_for_account(&account) as u32;
        let off = self.off_board_count_for_account(&account) as u32;
        let limit = self.limits.max_boards_per_founder;

        let frame_bytes = MINE_FRAME_CARD_BYTES.min((self.limits.max_control_frame() as usize).saturating_sub(CARD_ROW_OVERHEAD));
        let mut frames: Vec<Vec<CardRow>> = vec![Vec::new()];
        let mut used = 0;
        for keep in keeps {
            let Some(board) = self.boards.get_mut(&keep).filter(|b| !b.is_off()) else {
                continue;
            };
            let Some(row) = board.list_card(now_ms).filter(|_| !self.bans.is_board_banned(&keep)) else {
                continue;
            };
            let size = row.card.len() + CARD_ROW_OVERHEAD;
            if used > 0 && used + size > frame_bytes {
                frames.push(Vec::new());
                used = 0;
            }
            used += size;
            frames.last_mut().expect("never empty").push(row);
        }
        let last = frames.len() - 1;
        frames
            .into_iter()
            .enumerate()
            .map(|(i, cards)| (Target::Caller, FromKeeper::Mine { cards, more: i < last, active, off, limit }))
            .collect()
    }

    fn handle_found(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        tag: u32,
        record: ref_keep::record::SignedKeep,
        snapshot: Option<ref_keep::entry::Entry>,
        comment_snapshot: Option<ref_keep::entry::Entry>,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if record.head.len().saturating_add(record.acl.len()).saturating_add(64)
            > self.limits.max_record_bytes as usize
        {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        let (head, acl) = match verify_first(&record, None) {
            Ok(v) => v,
            Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })],
        };
        if head.keep_id != keep || head.off {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if head.founder != caller.node {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        let max_boards = self.limits.max_boards_per_founder as usize;
        let board_account = match self.limits.accounts {
            AccountsMode::Off => {
                if !self.limits.is_founder_allowed(&head.founder) {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
                }
                if self.active_board_count_for_founder(&head.founder) >= max_boards {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
                }
                // Boards turned off stay on disk for 30-180 days: cap them too, so found + off
                // in a loop cannot fill the disk.
                if self.off_board_count_for_founder(&head.founder) >= max_boards {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
                }
                None
            }
            AccountsMode::Required => {
                let Some(acct) = caller.account else {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_SIGN_IN_NEEDED })];
                };
                // Founders list is not consulted in required mode (spec §14.4).
                if self.active_board_count_for_account(&acct) >= max_boards {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
                }
                if self.off_board_count_for_account(&acct) >= max_boards {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
                }
                Some(acct)
            }
        };

        let Some(snap) = snapshot else {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        };
        if snap.kind != KIND_SNAPSHOT || snap.covers != 0 {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if snap.epoch != 1 {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
        }
        if snap.ct.len() as u64 > self.limits.max_snapshot_bytes {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        if snap.author != caller.node || !acl.node(&snap.author).is_some_and(|n| n.write) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
        }
        if verify_entry(&keep, &snap).is_err() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
        }
        if let Some(csnap) = &comment_snapshot {
            if csnap.kind != KIND_COMMENT_SNAPSHOT || csnap.covers != 0 {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }
            if csnap.epoch != 1 {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
            }
            if csnap.ct.len() as u64 > self.limits.max_snapshot_bytes {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
            }
            if csnap.author != caller.node || !acl.node(&csnap.author).is_some_and(|n| n.write || n.comment) {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
            }
            if verify_entry(&keep, csnap).is_err() {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
            }
        }

        let est_incoming = (record.head.len()
            + record.acl.len()
            + snap.ct.len()
            + comment_snapshot.as_ref().map_or(0, |c| c.ct.len())) as u64;
        if !self.limits.storage_allows(self.total_stored_bytes, self.effective_disk_free(), est_incoming) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BUSY })];
        }

        let store = match BoardStore::create_with_account_and_comments(
            &self.root,
            &keep,
            &record,
            &head,
            &snap,
            comment_snapshot.as_ref(),
            board_account,
            now_ms,
        ) {
            Ok(s) => s,
            Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
        };
        let board = Board::new(
            keep,
            self.keeper_node,
            store,
            record,
            head,
            acl,
            0,
            Arc::clone(&self.limits),
            Arc::clone(&self.rate_limiter),
            Arc::clone(&self.blobs),
        );
        let state = board.state();
        self.total_stored_bytes = self.total_stored_bytes.saturating_add(board.stored_bytes());
        self.boards.insert(keep, board);

        vec![(Target::Caller, FromKeeper::Ack { tag, seq: state.head_seq, state })]
    }

    /// Begin a blob upload (`BlobPut`, spec §7, §11).
    pub fn begin_blob_put(&mut self, caller: Caller, req: BlobPut, now_ms: u64) -> BlobPutStart {
        if self.bans.is_node_banned(&caller.node) || self.bans.is_board_banned(&req.keep) {
            return BlobPutStart::Refused { why: REASON_BANNED };
        }
        self.evict_if_removed(&req.keep);
        // Unfinished uploads count: pick up bytes from interrupted ones.
        self.refresh_blob_bytes(&req.keep);
        let Some(board) = self.boards.get_mut(&req.keep) else {
            return BlobPutStart::Refused { why: REASON_NOT_KEPT };
        };
        if board.is_off() {
            return BlobPutStart::Refused { why: REASON_TURNED_OFF };
        }
        let right = match board.check_subscriber(&caller, now_ms) {
            Ok(r) => r,
            Err(why) => return BlobPutStart::Refused { why },
        };
        if !right.write {
            return BlobPutStart::Refused { why: REASON_NO_WRITE };
        }

        // Check existing copy (same hash -> Have; different hash -> node-key replacement rules).
        let existing_hash = match self.blobs.hash(&req.keep, &req.id) {
            Ok(h) => h,
            Err(_) => return BlobPutStart::Refused { why: REASON_BAD_REQUEST },
        };
        let existing_size = self.blobs.size(&req.keep, &req.id).ok().flatten().unwrap_or(0);
        if existing_hash == Some(req.hash) {
            return BlobPutStart::Have;
        }
        // In required mode, a board founded without an account takes no new images until bound (spec §14.4).
        if self.limits.accounts == AccountsMode::Required && board.meta().account.is_none() {
            return BlobPutStart::Refused { why: REASON_SIGN_IN_NEEDED };
        }
        if existing_hash.is_some() {
            if right.is_link {
                return BlobPutStart::Refused { why: REASON_NOT_ALLOWED };
            }
            let count = self.blobs.replaces_today(&req.keep, &req.id, now_ms).unwrap_or(u32::MAX);
            if count >= self.limits.max_blob_replaces_per_day {
                return BlobPutStart::Refused { why: REASON_OVER_LIMIT };
            }
        }

        if req.total > self.limits.max_blob_bytes {
            return BlobPutStart::Refused { why: REASON_OVER_LIMIT };
        }
        // A resumed `.part` is already in blob_bytes; do not count it twice.
        let part_now = self.blobs.part_size(&req.keep, &req.id, &req.hash).ok().flatten();
        if part_now.is_none() && self.blobs.part_count(&req.keep).unwrap_or(0) >= MAX_PARTS_PER_BOARD {
            return BlobPutStart::Refused { why: REASON_OVER_LIMIT };
        }
        let already = existing_size.saturating_add(part_now.unwrap_or(0));
        let projected_board = board.state().blob_bytes.saturating_sub(already).saturating_add(req.total);
        if projected_board > self.limits.max_board_blobs_bytes {
            return BlobPutStart::Refused { why: REASON_OVER_LIMIT };
        }
        let delta = req.total.saturating_sub(already);
        let disk_free = self.effective_disk_free();
        if !self.limits.storage_allows(self.total_stored_bytes, disk_free, delta) {
            return BlobPutStart::Refused { why: REASON_BUSY };
        }

        let offset = match self.blobs.prepare_part(&req.keep, &req.id, &req.hash, req.total) {
            Ok(off) => off,
            Err(_) => return BlobPutStart::Refused { why: REASON_BAD_REQUEST },
        };
        match self.blobs.open_write(&req.keep, &req.id, &req.hash, offset) {
            Ok(writer) => BlobPutStart::Send { offset, writer },
            Err(_) => BlobPutStart::Refused { why: REASON_BUSY },
        }
    }

    /// Finalize a blob upload after the client finished streaming ciphertext bytes.
    /// Drop the `writer` returned by [`Self::begin_blob_put`] before calling this.
    pub fn finish_blob_put(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        id: [u8; 16],
        hash: [u8; 32],
        now_ms: u64,
    ) -> std::result::Result<Vec<(Target, FromKeeper)>, u8> {
        if self.bans.is_node_banned(&caller.node) || self.bans.is_board_banned(&keep) {
            let _ = self.blobs.abort_part(&keep, &id, &hash);
            return Err(REASON_BANNED);
        }
        self.evict_if_removed(&keep);
        let disk_free = self.effective_disk_free();
        let Some(board) = self.boards.get_mut(&keep) else {
            let _ = self.blobs.abort_part(&keep, &id, &hash);
            return Err(REASON_NOT_KEPT);
        };
        if board.is_off() {
            let _ = self.blobs.abort_part(&keep, &id, &hash);
            return Err(REASON_TURNED_OFF);
        }
        let right = match board.check_subscriber(&caller, now_ms) {
            Ok(r) => r,
            Err(why) => {
                let _ = self.blobs.abort_part(&keep, &id, &hash);
                return Err(why);
            }
        };
        if !right.write {
            let _ = self.blobs.abort_part(&keep, &id, &hash);
            return Err(REASON_NO_WRITE);
        }

        let existing_hash = self.blobs.hash(&keep, &id).ok().flatten();
        let existing_size = self.blobs.size(&keep, &id).ok().flatten().unwrap_or(0);
        let is_replace = match existing_hash {
            Some(h) if h == hash => {
                let _ = self.blobs.abort_part(&keep, &id, &hash);
                return Ok(Vec::new());
            }
            Some(_) => {
                if self.limits.accounts == AccountsMode::Required && board.meta().account.is_none() {
                    let _ = self.blobs.abort_part(&keep, &id, &hash);
                    return Err(REASON_SIGN_IN_NEEDED);
                }
                if right.is_link {
                    let _ = self.blobs.abort_part(&keep, &id, &hash);
                    return Err(REASON_NOT_ALLOWED);
                }
                let count = self.blobs.replaces_today(&keep, &id, now_ms).unwrap_or(u32::MAX);
                if count >= self.limits.max_blob_replaces_per_day {
                    let _ = self.blobs.abort_part(&keep, &id, &hash);
                    return Err(REASON_OVER_LIMIT);
                }
                true
            }
            None => {
                if self.limits.accounts == AccountsMode::Required && board.meta().account.is_none() {
                    let _ = self.blobs.abort_part(&keep, &id, &hash);
                    return Err(REASON_SIGN_IN_NEEDED);
                }
                false
            }
        };

        // Re-check quotas before committing the rename. `fresh` already holds this `.part`
        // (and the blob it replaces), so the commit itself adds nothing new.
        if let Ok(Some(new_size)) = self.blobs.part_size(&keep, &id, &hash) {
            if new_size > self.limits.max_blob_bytes {
                let _ = self.blobs.abort_part(&keep, &id, &hash);
                return Err(REASON_OVER_LIMIT);
            }
            let fresh = self.blobs.total_bytes(&keep).unwrap_or(board.state().blob_bytes);
            if fresh.saturating_sub(existing_size) > self.limits.max_board_blobs_bytes {
                let _ = self.blobs.abort_part(&keep, &id, &hash);
                return Err(REASON_OVER_LIMIT);
            }
            let stored = self.total_stored_bytes.saturating_sub(board.state().blob_bytes).saturating_add(fresh);
            if !self.limits.storage_allows(stored.saturating_sub(new_size), disk_free, new_size.saturating_sub(existing_size)) {
                let _ = self.blobs.abort_part(&keep, &id, &hash);
                return Err(REASON_BUSY);
            }
        }

        let before = board.stored_bytes();
        if self.blobs.finish(&keep, &id, &hash).is_err() {
            return Err(REASON_BAD_REQUEST);
        }
        if is_replace {
            let _ = self.blobs.record_replace(&keep, &id, now_ms);
        }

        let new_blob_bytes = self.blobs.total_bytes(&keep).unwrap_or(board.state().blob_bytes);
        board.update_blob_bytes(new_blob_bytes);
        let after = board.stored_bytes();
        self.total_stored_bytes = self.total_stored_bytes.saturating_sub(before).saturating_add(after);

        Ok(board.blob_arrival_events(id, &hash, now_ms))
    }

    pub fn abort_blob_put(&mut self, keep: [u8; 16], id: [u8; 16], hash: [u8; 32]) {
        let _ = self.blobs.abort_part(&keep, &id, &hash);
    }

    /// Begin a blob download (`BlobGet`, spec §7, §14.4).
    pub fn begin_blob_get(&mut self, caller: Caller, req: BlobGet, now_ms: u64) -> BlobGetStart {
        if self.bans.is_node_banned(&caller.node) || self.bans.is_board_banned(&req.keep) {
            return BlobGetStart::Refused { why: REASON_BANNED };
        }
        self.evict_if_removed(&req.keep);
        let Some(board) = self.boards.get_mut(&req.keep) else {
            return BlobGetStart::Refused { why: REASON_NOT_KEPT };
        };
        if board.is_off() {
            return BlobGetStart::Refused { why: REASON_TURNED_OFF };
        }
        if let Err(why) = board.check_subscriber(&caller, now_ms) {
            return BlobGetStart::Refused { why };
        }
        self.open_blob(&req.keep, &req.id, req.offset, now_ms)
    }

    /// Whether `caller` may read `keep`'s blobs now (what a pass is given for, see `web_blobs`).
    pub fn may_read_blobs(&mut self, caller: &Caller, keep: &[u8; 16], now_ms: u64) -> std::result::Result<(), u8> {
        if self.bans.is_node_banned(&caller.node) || self.bans.is_board_banned(keep) { return Err(REASON_BANNED); }
        self.evict_if_removed(keep);
        let board = self.boards.get_mut(keep).ok_or(REASON_NOT_KEPT)?;
        if board.is_off() { return Err(REASON_TURNED_OFF); }
        board.check_subscriber(caller, now_ms).map(|_| ())
    }

    /// A read with a valid pass: the reader was checked when it got the pass, the board is checked now.
    pub fn begin_pass_get(&mut self, keep: &[u8; 16], id: &[u8; 16], offset: u64, now_ms: u64) -> BlobGetStart {
        if self.bans.is_board_banned(keep) { return BlobGetStart::Refused { why: REASON_BANNED }; }
        self.evict_if_removed(keep);
        match self.boards.get(keep) {
            None => BlobGetStart::Refused { why: REASON_NOT_KEPT },
            Some(board) if board.is_off() => BlobGetStart::Refused { why: REASON_TURNED_OFF },
            Some(_) => self.open_blob(keep, id, offset, now_ms),
        }
    }

    fn open_blob(&mut self, keep: &[u8; 16], id: &[u8; 16], offset: u64, now_ms: u64) -> BlobGetStart {
        if !self.traffic.allows_blob_get(now_ms, self.limits.monthly_traffic_bytes) {
            return BlobGetStart::Refused { why: REASON_BUSY };
        }
        let Some(total) = self.blobs.size(keep, id).ok().flatten() else {
            return BlobGetStart::Missing;
        };
        if offset > total {
            return BlobGetStart::Refused { why: REASON_BAD_REQUEST };
        }
        match self.blobs.open_read(keep, id, offset) {
            Ok(Some(reader)) => BlobGetStart::Ok { total, offset, reader },
            Ok(None) => BlobGetStart::Missing,
            Err(_) => BlobGetStart::Refused { why: REASON_BAD_REQUEST },
        }
    }

    /// Convenience helper for recording outbound bytes both globally and on a board.
    pub fn record_board_traffic(&mut self, keep: &[u8; 16], bytes: u64, now_ms: u64) -> Result<u64> {
        self.evict_if_removed(keep);
        if let Some(board) = self.boards.get_mut(keep) {
            board.record_traffic(bytes);
        }
        self.traffic.record(bytes, now_ms)
    }
}

/// Convert wire `BlobPutResp` helper for callers that just inspect `BlobPutStart`.
impl BlobPutStart {
    pub fn response(&self) -> BlobPutResp {
        match self {
            BlobPutStart::Have => BlobPutResp::Have,
            BlobPutStart::Send { offset, .. } => BlobPutResp::Send { offset: *offset },
            BlobPutStart::Refused { why } => BlobPutResp::Refused { why: *why },
        }
    }
}

impl BlobGetStart {
    pub fn response(&self) -> BlobGetResp {
        match self {
            BlobGetStart::Ok { total, offset, .. } => BlobGetResp::Ok { total: *total, offset: *offset },
            BlobGetStart::Missing => BlobGetResp::Missing,
            BlobGetStart::Refused { why } => BlobGetResp::Refused { why: *why },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Founders;
    use ed25519_dalek::SigningKey;
    use ref_keep::entry::{
        Entry, KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE, Payload, seal_entry,
    };
    use ref_keep::keys::{keep_id, keep_salt, link_id_hash, link_key, seal};
    use ref_keep::record::{AccountEntry, Acl, Head, KeeperAddr, LinkEntry, NodeEntry, SignedKeep, sign};
    use ref_keep::wire::{ACCOUNT_OFF, REASON_LINK_EXPIRED, REASON_OK, REASON_STALE_REV, link_proof};
    use tempfile::tempdir;

    const T0: u64 = 1_795_000_000_000; // 2026-11-18 UTC

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn test_limits() -> Limits {
        Limits { min_disk_free_bytes: 0, ..Limits::default() }
    }

    fn pubkey(sk: &SigningKey) -> [u8; 32] {
        sk.verifying_key().to_bytes()
    }

    fn caller_node(sk: &SigningKey) -> Caller {
        Caller { node: pubkey(sk), link: None, account: None }
    }

    fn dummy_addr(keeper_node: [u8; 32]) -> KeeperAddr {
        KeeperAddr { node: keeper_node, relay: "https://relay.example:8443".into() }
    }

    fn make_record(
        board_name: &str,
        founder: &SigningKey,
        signer: &SigningKey,
        keeper_node: [u8; 32],
        rev: u64,
        access_rev: u64,
        epoch: u32,
        bck: &[u8; 32],
        nodes: &[(&SigningKey, bool)],
        links: &[(&SigningKey, [u8; 16], bool, Option<u64>)],
        off: bool,
        moved: Option<[u8; 16]>,
    ) -> ([u8; 16], SignedKeep) {
        let salt = keep_salt(board_name);
        let founder_pk = pubkey(founder);
        let kid = keep_id(&salt, &founder_pk);
        let mut node_entries = Vec::new();
        for (sk, write) in nodes {
            let pk = pubkey(sk);
            let wrap = seal(&pk, &kid, epoch, bck).unwrap();
            node_entries.push(NodeEntry { key: pk, write: *write, comment: false, expires_ms: None, wrap });
        }
        let mut link_entries = Vec::new();
        for (lsk, id_hash, write, expires_ms) in links {
            let lpk = pubkey(lsk);
            let wrap = seal(&lpk, &kid, epoch, bck).unwrap();
            link_entries.push(LinkEntry {
                key: lpk,
                id_hash: *id_hash,
                write: *write,
                comment: false,
                expires_ms: *expires_ms,
                wrap,
            });
        }
        let head = Head {
            v: 1,
            keep_id: kid,
            salt,
            founder: founder_pk,
            rev,
            access_rev,
            epoch,
            signer: pubkey(signer),
            signers: vec![founder_pk],
            owners: vec![founder_pk],
            keeper: dummy_addr(keeper_node),
            acl_hash: [0u8; 32],
            off,
            moved,
            deleted: false,
        };
        let acl = Acl {
            nodes: node_entries,
            links: link_entries,
            prev_keys: Vec::new(),
            seal_vv: Vec::new(),
            account: None,
        };
        (kid, sign(&head, &acl, signer).unwrap())
    }

    fn make_snap(kid: &[u8; 16], epoch: u32, covers: u64, bck: &[u8; 32], signer: &SigningKey, doc: &[u8]) -> Entry {
        let payload = Payload { node: pubkey(signer), name: "owner".into(), doc: doc.to_vec() };
        seal_entry(kid, KIND_SNAPSHOT, epoch, covers, bck, &payload, signer).unwrap()
    }

    fn make_update(kid: &[u8; 16], epoch: u32, bck: &[u8; 32], signer: &SigningKey, doc: &[u8]) -> Entry {
        let payload = Payload { node: pubkey(signer), name: "writer".into(), doc: doc.to_vec() };
        seal_entry(kid, KIND_UPDATE, epoch, 0, bck, &payload, signer).unwrap()
    }

    fn found_board(
        keeper: &mut Keeper,
        board_name: &str,
        founder: &SigningKey,
        bck: &[u8; 32],
        nodes: &[(&SigningKey, bool)],
        links: &[(&SigningKey, [u8; 16], bool, Option<u64>)],
        now_ms: u64,
    ) -> [u8; 16] {
        let (kid, rec) = make_record(
            board_name,
            founder,
            founder,
            keeper.keeper_node(),
            1,
            1,
            1,
            bck,
            nodes,
            links,
            false,
            None,
        );
        let snap = make_snap(&kid, 1, 0, bck, founder, b"init-snap");
        let out = keeper.handle(
            caller_node(founder),
            ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) },
            now_ms,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Ack { tag: 1, seq: 0, .. })]), "got {out:?}");
        kid
    }

    // Test 1: Found (record 1 + snapshot, missing snapshot, bad id, founder list, 21st board limit)
    #[test]
    fn test_1_found_rules_and_limits() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let outsider = key(2);
        let bck = [7u8; 32];

        let mut limits = test_limits();
        limits.founders = Some(Founders::from_iter([pubkey(&founder)]));
        let mut keeper = Keeper::open(dir.path(), keeper_node, limits, T0).unwrap();

        // Hello advertises account = 0 and Account answers ok: false.
        let hello = keeper.handle(caller_node(&founder), ToKeeper::Hello { v: 1, caps: vec![] }, T0);
        assert!(matches!(
            hello.as_slice(),
            [(Target::Caller, FromKeeper::Hello { limits, .. })] if limits.account == ACCOUNT_OFF
        ));
        let acct = keeper.handle(caller_node(&founder), ToKeeper::Account { token: "tok".into() }, T0);
        assert!(matches!(acct.as_slice(), [(Target::Caller, FromKeeper::Account { ok: false, .. })]));

        // Missing snapshot is refused.
        let (kid0, rec0) = make_record("b0", &founder, &founder, keeper_node, 1, 1, 1, &bck, &[(&founder, true)], &[], false, None);
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid0, tag: 1, record: rec0.clone(), snapshot: None }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 1, why: REASON_BAD_REQUEST })]));

        // Non-fitting keep id is refused.
        let bad_kid = [0xAA; 16];
        let snap0 = make_snap(&kid0, 1, 0, &bck, &founder, b"snap");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: bad_kid, tag: 2, record: rec0.clone(), snapshot: Some(snap0.clone()) }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 2, why: REASON_BAD_REQUEST })]));

        // Founder outside the list is refused.
        let (kid_out, rec_out) = make_record("bout", &outsider, &outsider, keeper_node, 1, 1, 1, &bck, &[(&outsider, true)], &[], false, None);
        let snap_out = make_snap(&kid_out, 1, 0, &bck, &outsider, b"snap");
        let out = keeper.handle(caller_node(&outsider), ToKeeper::Put { keep: kid_out, tag: 3, record: rec_out, snapshot: Some(snap_out) }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 3, why: REASON_NOT_ALLOWED })]));

        // Valid founder can create 20 boards; 21st is refused.
        for i in 0..20 {
            found_board(&mut keeper, &format!("board-{i}"), &founder, &bck, &[(&founder, true)], &[], T0);
        }
        let (kid21, rec21) = make_record("board-20", &founder, &founder, keeper_node, 1, 1, 1, &bck, &[(&founder, true)], &[], false, None);
        let snap21 = make_snap(&kid21, 1, 0, &bck, &founder, b"snap");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid21, tag: 21, record: rec21, snapshot: Some(snap21) }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 21, why: REASON_OVER_LIMIT })]));
    }

    // Test 2: Open (listed node, unlisted node, valid link proof, proof for another node, expired link)
    #[test]
    fn test_2_open_auth_and_link_proof() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let member = key(2);
        let stranger = key(3);
        let guest_dev = key(4);
        let other_dev = key(5);
        let bck = [8u8; 32];

        let salt = keep_salt("open-board");
        let lsk_valid = link_key("open-board", "l1", "sec1");
        let lsk_expired = link_key("open-board", "l2", "sec2");

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(
            &mut keeper,
            "open-board",
            &founder,
            &bck,
            &[(&founder, true), (&member, false)],
            &[
                (&lsk_valid, link_id_hash(&salt, "l1"), true, Some(T0 + 60_000)),
                (&lsk_expired, link_id_hash(&salt, "l2"), true, Some(T0 - 1)),
            ],
            T0,
        );

        // Listed node is let in.
        let out = keeper.handle(caller_node(&member), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));

        // Unlisted node is refused.
        let out = keeper.handle(caller_node(&stranger), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_NOT_ALLOWED, .. })]));

        // Valid link proof is let in.
        let proof = link_proof(&lsk_valid, &kid, &pubkey(&guest_dev), &keeper_node);
        let out = keeper.handle(caller_node(&guest_dev), ToKeeper::Open { keep: kid, proof: Some(proof.clone()), after: 0 }, T0);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));

        // Same proof presented by another node id is refused.
        let out = keeper.handle(caller_node(&other_dev), ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_NOT_ALLOWED, .. })]));

        // Expired link is refused.
        let exp_proof = link_proof(&lsk_expired, &kid, &pubkey(&other_dev), &keeper_node);
        let out = keeper.handle(caller_node(&other_dev), ToKeeper::Open { keep: kid, proof: Some(exp_proof), after: 0 }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
    }

    // Test 3 & 4: Append seq 1, 2, 3; viewer, wrong epoch, wrong author, bad sig, oversized; push to others only
    #[test]
    fn test_3_and_4_append_and_fanout() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let writer = key(2);
        let viewer = key(3);
        let bck = [9u8; 32];

        let mut limits = test_limits();
        limits.max_entry_bytes = 256;
        let mut keeper = Keeper::open(dir.path(), keeper_node, limits, T0).unwrap();
        let kid = found_board(
            &mut keeper,
            "append-board",
            &founder,
            &bck,
            &[(&founder, true), (&writer, true), (&viewer, false)],
            &[],
            T0,
        );

        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&writer), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&viewer), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        // Writer gets seq 1, 2, 3 and entries fan out to Others only (never Caller).
        for expected_seq in 1..=3 {
            let e = make_update(&kid, 1, &bck, &writer, format!("edit-{expected_seq}").as_bytes());
            let out = keeper.handle(
                caller_node(&writer),
                ToKeeper::Append { keep: kid, tag: expected_seq as u32, entry: e },
                T0 + expected_seq * 100,
            );
            assert_eq!(out.len(), 2);
            assert!(matches!(out[0], (Target::Caller, FromKeeper::Ack { seq, .. }) if seq == expected_seq));
            assert!(matches!(out[1], (Target::Others, FromKeeper::Entry { seq, .. }) if seq == expected_seq));
        }

        // Viewer refused with REASON_NO_WRITE.
        let ev = make_update(&kid, 1, &bck, &viewer, b"nope");
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Append { keep: kid, tag: 10, entry: ev }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 10, why: REASON_NO_WRITE })]));

        // Wrong epoch refused with REASON_STALE_EPOCH.
        let e_epoch = make_update(&kid, 2, &bck, &writer, b"old");
        let out = keeper.handle(caller_node(&writer), ToKeeper::Append { keep: kid, tag: 11, entry: e_epoch }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 11, why: REASON_STALE_EPOCH })]));

        // Author != caller refused with REASON_NOT_ALLOWED.
        let e_other = make_update(&kid, 1, &bck, &founder, b"spoof");
        let out = keeper.handle(caller_node(&writer), ToKeeper::Append { keep: kid, tag: 12, entry: e_other }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 12, why: REASON_NOT_ALLOWED })]));

        // Bad signature refused with REASON_BAD_SIGNATURE.
        let mut e_sig = make_update(&kid, 1, &bck, &writer, b"tamper");
        e_sig.sig[0] ^= 0xff;
        let out = keeper.handle(caller_node(&writer), ToKeeper::Append { keep: kid, tag: 13, entry: e_sig }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 13, why: REASON_BAD_SIGNATURE })]));

        // Oversized entry refused with REASON_OVER_LIMIT.
        let e_big = make_update(&kid, 1, &bck, &writer, &[0x42u8; 400]);
        let out = keeper.handle(caller_node(&writer), ToKeeper::Append { keep: kid, tag: 14, entry: e_big }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 14, why: REASON_OVER_LIMIT })]));
    }

    // Test 5 & 6: Catch-up (after >= snap_seq vs after < snap_seq) and Compact
    #[test]
    fn test_5_and_6_catchup_and_compact() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let reader = key(2);
        let bck = [10u8; 32];

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(&mut keeper, "compact-board", &founder, &bck, &[(&founder, true), (&reader, false)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        for i in 1..=5 {
            let e = make_update(&kid, 1, &bck, &founder, format!("u{i}").as_bytes());
            keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: i, entry: e }, T0 + i as u64);
        }

        // Compact up to covers = 3: entries 1..=3 gone, 4 and 5 stay.
        let snap3 = make_snap(&kid, 1, 3, &bck, &founder, b"snap-3");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Compact { keep: kid, tag: 50, entry: snap3 }, T0 + 10);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Ack { tag: 50, seq: 3, state })] if state.snap_seq == 3 && state.head_seq == 5));

        // covers below current snap_seq is refused.
        let snap2 = make_snap(&kid, 1, 2, &bck, &founder, b"snap-2");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Compact { keep: kid, tag: 51, entry: snap2 }, T0 + 11);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 51, why: REASON_BAD_REQUEST })]));

        // Catch-up with after = 4 (>= snap_seq 3): returns tail only (seq 5, no snapshot).
        let out = keeper.handle(caller_node(&reader), ToKeeper::Open { keep: kid, proof: None, after: 4 }, T0 + 12);
        let entries: Vec<(u64, u8)> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, entry, .. } => Some((*seq, entry.kind)),
            _ => None,
        }).collect();
        assert_eq!(entries, vec![(5, KIND_UPDATE)]);

        // Catch-up with after = 2 (< snap_seq 3): returns snapshot at 3 plus tail 4, 5.
        let out = keeper.handle(caller_node(&reader), ToKeeper::Open { keep: kid, proof: None, after: 2 }, T0 + 13);
        let entries: Vec<(u64, u8)> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, entry, .. } => Some((*seq, entry.kind)),
            _ => None,
        }).collect();
        assert_eq!(entries, vec![(3, KIND_SNAPSHOT), (4, KIND_UPDATE), (5, KIND_UPDATE)]);
    }

    // Test 7 & 8: Re-seal (whole log dropped, snap_seq == old head, next append == head + 1,
    // removed sub closed, others get Record, old epoch append Nacked) + stale rev & lower accessRev
    #[test]
    fn test_7_and_8_reseal_and_record_rules() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let stayed = key(2);
        let removed = key(3);
        let bck1 = [11u8; 32];
        let bck2 = [22u8; 32];

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(
            &mut keeper,
            "reseal-board",
            &founder,
            &bck1,
            &[(&founder, true), (&stayed, true), (&removed, true)],
            &[],
            T0,
        );
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&stayed), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&removed), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        for i in 1..=3 {
            let e = make_update(&kid, 1, &bck1, &stayed, format!("e{i}").as_bytes());
            keeper.handle(caller_node(&stayed), ToKeeper::Append { keep: kid, tag: i, entry: e }, T0 + i as u64);
        }

        // Stale rev (rev 1 again) -> Nack(stale rev), then the current record so the caller can catch up.
        let (_, rec_stale) = make_record("reseal-board", &founder, &founder, keeper_node, 1, 2, 1, &bck1, &[(&founder, true)], &[], false, None);
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 20, record: rec_stale, snapshot: None }, T0 + 10);
        assert!(matches!(out.as_slice(), [
            (Target::Caller, FromKeeper::Nack { tag: 20, why: REASON_STALE_REV }),
            (Target::Caller, FromKeeper::Record { keep, record }),
        ] if *keep == kid && ref_keep::record::verify(record).unwrap().0.rev == 1), "{out:?}");

        // Raise accessRev to 2 in rev 2 first, then test lower accessRev (1) in rev 3.
        let (_, rec2_same) = make_record(
            "reseal-board", &founder, &founder, keeper_node, 2, 2, 1, &bck1,
            &[(&founder, true), (&stayed, true), (&removed, true)], &[], false, None,
        );
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 21, record: rec2_same, snapshot: None }, T0 + 11);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 21, .. }))));

        // Lower accessRev (1 < 2) is refused.
        let (_, rec_low_ar) = make_record(
            "reseal-board", &founder, &founder, keeper_node, 3, 1, 1, &bck1,
            &[(&founder, true), (&stayed, true), (&removed, true)], &[], false, None,
        );
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 22, record: rec_low_ar, snapshot: None }, T0 + 12);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 22, why: REASON_BAD_REQUEST })]));

        // Re-seal (epoch 2) without snapshot is refused.
        let (_, rec3_reseal) = make_record(
            "reseal-board", &founder, &founder, keeper_node, 3, 3, 2, &bck2,
            &[(&founder, true), (&stayed, true)], &[], false, None,
        );
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 23, record: rec3_reseal.clone(), snapshot: None }, T0 + 13);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 23, why: REASON_BAD_REQUEST })]));

        // Re-seal with snapshot whose covers (2) is below head (3): accepted!
        let snap_e2 = make_snap(&kid, 2, 2, &bck2, &founder, b"reseal-snap");
        let out = keeper.handle(
            caller_node(&founder),
            ToKeeper::Put { keep: kid, tag: 24, record: rec3_reseal, snapshot: Some(snap_e2) },
            T0 + 14,
        );
        assert!(matches!(
            out.first(),
            Some((Target::Caller, FromKeeper::Ack { tag: 24, state, .. }))
            if state.epoch == 2 && state.snap_seq == 3 && state.head_seq == 3 && state.log_bytes == 0
        ));
        assert!(out.iter().any(|(t, m)| *t == Target::Node(pubkey(&removed)) && matches!(m, FromKeeper::Refused { why: REASON_NOT_ALLOWED, .. })));
        assert!(out.iter().any(|(t, m)| *t == Target::Others && matches!(m, FromKeeper::Record { .. })));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&removed)));
        assert!(keeper.is_subscribed(&kid, &pubkey(&stayed)));

        // No log-*.bin file of the old epoch left on disk.
        let bdir = BoardStore::board_dir(dir.path(), &kid);
        for entry in fs::read_dir(&bdir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.starts_with("log-"), "old log file remained on disk: {name}");
        }
        assert!(bdir.join("snap-3.bin").exists());
        assert!(!bdir.join("snap-0.bin").exists());

        // Old-epoch Append from stayed gets Nack(stale epoch).
        let old_e = make_update(&kid, 1, &bck1, &stayed, b"old-ep");
        let out = keeper.handle(caller_node(&stayed), ToKeeper::Append { keep: kid, tag: 25, entry: old_e }, T0 + 15);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 25, why: REASON_STALE_EPOCH })]));

        // New-epoch Append gets old head + 1 = 4.
        let new_e = make_update(&kid, 2, &bck2, &stayed, b"new-ep");
        let out = keeper.handle(caller_node(&stayed), ToKeeper::Append { keep: kid, tag: 26, entry: new_e }, T0 + 16);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 26, seq: 4, .. }))));
    }

    // Test 9: Restart persistence (including right after re-seal emptied log) + torn last log entry
    #[test]
    fn test_9_restart_and_torn_log_recovery() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let bck1 = [12u8; 32];
        let bck2 = [23u8; 32];

        let kid = {
            let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
            let kid = found_board(&mut keeper, "restart-board", &founder, &bck1, &[(&founder, true)], &[], T0);
            keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
            for i in 1..=3 {
                let e = make_update(&kid, 1, &bck1, &founder, format!("m{i}").as_bytes());
                keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: i, entry: e }, T0 + i as u64);
            }
            // Re-seal empties the log; head_seq must remain 3 across restart.
            let (_, rec2) = make_record("restart-board", &founder, &founder, keeper_node, 2, 2, 2, &bck2, &[(&founder, true)], &[], false, None);
            let snap2 = make_snap(&kid, 2, 3, &bck2, &founder, b"snap-e2");
            keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 10, record: rec2, snapshot: Some(snap2) }, T0 + 10);
            kid
        };

        // Reload right after re-seal emptied the log: head_seq and snap_seq must still be 3.
        {
            let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0 + 20).unwrap();
            let st = keeper.board_state(&kid).unwrap();
            assert_eq!(st.head_seq, 3);
            assert_eq!(st.snap_seq, 3);
            assert_eq!(st.epoch, 2);

            keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 21);
            // Append entries 4 and 5, then cut entry 5 in half on disk.
            let e4 = make_update(&kid, 2, &bck2, &founder, b"entry-4");
            let e5 = make_update(&kid, 2, &bck2, &founder, b"entry-5-that-gets-torn");
            keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 4, entry: e4 }, T0 + 22);
            keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 5, entry: e5 }, T0 + 23);
        }

        // Truncate the last log file to cut entry 5 in half.
        let bdir = BoardStore::board_dir(dir.path(), &kid);
        let log_path = bdir.join("log-4.bin");
        let full_len = fs::metadata(&log_path).unwrap().len();
        let f = fs::OpenOptions::new().write(true).open(&log_path).unwrap();
        f.set_len(full_len - 20).unwrap();

        // Reload: entry 4 survives, torn entry 5 is ignored/truncated, catch-up returns snap(3) + entry(4).
        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0 + 30).unwrap();
        let out = keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 30);
        let seqs: Vec<u64> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, .. } => Some(*seq),
            _ => None,
        }).collect();
        assert_eq!(seqs, vec![3, 4]);
    }

    // Test 10: Blobs (wrong hash, resume, same hash Have, replace by node writer, 4th replace refused,
    // link replace refused, concurrent different-hash parts isolated, viewer refused, board quota)
    #[test]
    fn test_10_blobs_upload_resume_replace_and_quota() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let viewer = key(2);
        let link_dev = key(3);
        let bck = [13u8; 32];

        let salt = keep_salt("blob-board");
        let lsk = link_key("blob-board", "edit-link", "sec");

        let mut limits = test_limits();
        limits.max_board_blobs_bytes = 200;
        let mut keeper = Keeper::open(dir.path(), keeper_node, limits, T0).unwrap();
        let kid = found_board(
            &mut keeper,
            "blob-board",
            &founder,
            &bck,
            &[(&founder, true), (&viewer, false)],
            &[(&lsk, link_id_hash(&salt, "edit-link"), true, Some(T0 + 86_400_000 * 7))],
            T0,
        );
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&viewer), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        let lproof = link_proof(&lsk, &kid, &pubkey(&link_dev), &keeper_node);
        keeper.handle(caller_node(&link_dev), ToKeeper::Open { keep: kid, proof: Some(lproof), after: 0 }, T0);

        let id = [0x11; 16];
        let data1 = b"ciphertext-version-1-payload";
        let hash1 = *blake3::hash(data1).as_bytes();

        // Viewer is refused.
        let start = keeper.begin_blob_put(caller_node(&viewer), BlobPut { keep: kid, id, total: data1.len() as u64, hash: hash1 }, T0);
        assert!(matches!(start, BlobPutStart::Refused { why: REASON_NO_WRITE }));

        // Wrong hash is refused and leaves nothing.
        let bad_hash = [0xFF; 32];
        if let BlobPutStart::Send { offset: 0, mut writer } = keeper.begin_blob_put(
            caller_node(&founder),
            BlobPut { keep: kid, id, total: data1.len() as u64, hash: bad_hash },
            T0,
        ) {
            writer.write_all(data1).unwrap();
            drop(writer);
        } else {
            panic!("expected Send");
        }
        assert_eq!(keeper.finish_blob_put(caller_node(&founder), kid, id, bad_hash, T0), Err(REASON_BAD_REQUEST));
        assert!(!keeper.blobs.has(&kid, &id).unwrap());

        // Partial upload resumes at stored offset, and two different hashes do not touch each other.
        let data_other = b"another-concurrent-ciphertext";
        let hash_other = *blake3::hash(data_other).as_bytes();
        let mut w_a = match keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: data1.len() as u64, hash: hash1 }, T0) {
            BlobPutStart::Send { offset: 0, writer } => writer,
            _ => panic!("expected Send at 0"),
        };
        let mut w_b = match keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: data_other.len() as u64, hash: hash_other }, T0) {
            BlobPutStart::Send { offset: 0, writer } => writer,
            _ => panic!("expected Send at 0 for second hash"),
        };
        w_a.write_all(&data1[..10]).unwrap();
        w_b.write_all(&data_other[..12]).unwrap();
        drop(w_a);
        drop(w_b);

        // Resume hash1 at offset 10 and finish.
        match keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: data1.len() as u64, hash: hash1 }, T0) {
            BlobPutStart::Send { offset, mut writer } => {
                assert_eq!(offset, 10);
                writer.write_all(&data1[10..]).unwrap();
            }
            _ => panic!("expected resume at 10"),
        }
        let pushed = keeper.finish_blob_put(caller_node(&founder), kid, id, hash1, T0).unwrap();
        assert!(matches!(pushed.as_slice(), [(Target::Others, FromKeeper::Blobs { ids, .. })] if ids.len() == 1));

        // Second upload with SAME hash gets Have.
        let same = keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: data1.len() as u64, hash: hash1 }, T0);
        assert!(matches!(same, BlobPutStart::Have));

        // Replacement from link-key caller is refused.
        let data2 = b"ciphertext-version-2-payload";
        let hash2 = *blake3::hash(data2).as_bytes();
        let link_rep = keeper.begin_blob_put(caller_node(&link_dev), BlobPut { keep: kid, id, total: data2.len() as u64, hash: hash2 }, T0);
        assert!(matches!(link_rep, BlobPutStart::Refused { why: REASON_NOT_ALLOWED }));

        // Node writer can replace 3 times in a day; list shows new hash prefix; 4th replacement is refused.
        for rep in 1..=3u8 {
            let body = format!("replacement-body-{rep}").into_bytes();
            let h = *blake3::hash(&body).as_bytes();
            match keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: body.len() as u64, hash: h }, T0) {
                BlobPutStart::Send { offset: 0, mut writer } => writer.write_all(&body).unwrap(),
                other => panic!("expected Send on replace #{rep}, got {:?}", other.response()),
            }
            keeper.finish_blob_put(caller_node(&founder), kid, id, h, T0).unwrap();

            let list = keeper.handle(caller_node(&founder), ToKeeper::Blobs { keep: kid }, T0);
            let prefix = match &list[0] {
                (Target::Caller, FromKeeper::Blobs { ids, .. }) => ids[0].1,
                _ => panic!("expected Blobs list"),
            };
            assert_eq!(&prefix[..], &h[..8]);
        }

        let body4 = b"fourth-replacement-refused";
        let h4 = *blake3::hash(body4).as_bytes();
        let rep4 = keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id, total: body4.len() as u64, hash: h4 }, T0);
        assert!(matches!(rep4, BlobPutStart::Refused { why: REASON_OVER_LIMIT }));

        // Board quota (200 bytes) enforced for another blob.
        let id2 = [0x22; 16];
        let big = vec![0x77u8; 190];
        let big_h = *blake3::hash(&big).as_bytes();
        let over = keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id: id2, total: big.len() as u64, hash: big_h }, T0);
        assert!(matches!(over, BlobPutStart::Refused { why: REASON_OVER_LIMIT }));
    }

    // Test 11: Off (data gone, record stays, Open sends Record with moved then Refused(turned off))
    #[test]
    fn test_11_off_and_moved() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let member = key(2);
        let bck = [14u8; 32];
        let winner_kid = [0x01; 16];

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(&mut keeper, "off-board", &founder, &bck, &[(&founder, true), (&member, false)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        let e1 = make_update(&kid, 1, &bck, &founder, b"some-edit");
        keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 1, entry: e1 }, T0);

        let (_, rec_off) = make_record(
            "off-board", &founder, &founder, keeper_node, 2, 2, 1, &bck,
            &[(&founder, true), (&member, false)], &[], true, Some(winner_kid),
        );
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 2, record: rec_off, snapshot: None }, T0 + 10);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 2, .. }))));

        // Data files (snap and log) are gone; record stays.
        let bdir = BoardStore::board_dir(dir.path(), &kid);
        assert!(bdir.join("record.bin").exists());
        assert!(!bdir.join("snap-0.bin").exists());
        for entry in fs::read_dir(&bdir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.starts_with("log-") && !name.starts_with("snap-"));
        }

        // Open answers Record (with moved set) then Refused(turned off).
        let out = keeper.handle(caller_node(&member), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 20);
        assert_eq!(out.len(), 2);
        match &out[0] {
            (Target::Caller, FromKeeper::Record { record, .. }) => {
                let (h, _) = verify(record).unwrap();
                assert!(h.off);
                assert_eq!(h.moved, Some(winner_kid));
            }
            other => panic!("expected Record, got {other:?}"),
        }
        assert!(matches!(out[1], (Target::Caller, FromKeeper::Refused { why: REASON_TURNED_OFF, .. })));
    }

    // Test 12: Limits (rate limit, log size limit lifted by compaction, storage stop mark allows Append
    // but refuses new board & new image, traffic budget refuses BlobGet while catch-up still works & resets next month)
    #[test]
    fn test_12_rate_log_storage_and_traffic_limits() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let bck = [15u8; 32];
        let nov = 1_796_083_100_000; // 2026-11-30 UTC
        let dec = 1_796_083_200_000; // 2026-12-01 UTC

        let mut limits = test_limits();
        limits.append_rate_per_sec = 10;
        limits.append_burst = 3;
        limits.max_log_bytes = 750;
        limits.min_disk_free_bytes = 100;
        limits.monthly_traffic_bytes = 100;

        let mut keeper = Keeper::open(dir.path(), keeper_node, limits, nov).unwrap();
        keeper.set_disk_free_override(Some(10_000));
        let kid = found_board(&mut keeper, "lim-board", &founder, &bck, &[(&founder, true)], &[], nov);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, nov);

        // Rate limit: burst of 3 passes at t=nov, 4th is refused.
        for i in 1..=3 {
            let e = make_update(&kid, 1, &bck, &founder, b"a");
            let out = keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: i, entry: e }, nov);
            assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { .. }))));
        }
        let e4 = make_update(&kid, 1, &bck, &founder, b"a");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 4, entry: e4 }, nov);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 4, why: ref_keep::wire::REASON_RATE_LIMITED })]));

        // Advance time 1s so rate limiter refills, then fill log past max_log_bytes (500).
        let t1 = nov + 1000;
        let big = make_update(&kid, 1, &bck, &founder, &[0x11u8; 300]);
        let out = keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 5, entry: big.clone() }, t1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 5, why: REASON_OVER_LIMIT })]));

        // Compaction lifts the log size limit.
        let snap = make_snap(&kid, 1, 3, &bck, &founder, b"compacted");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Compact { keep: kid, tag: 6, entry: snap }, t1 + 10);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 6, .. }))));
        let out = keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 7, entry: big }, t1 + 20);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 7, seq: 4, .. }))));

        // Upload one small blob before hitting storage stop mark.
        let bid = [0x33; 16];
        let bdata = b"tiny-blob";
        let bhash = *blake3::hash(bdata).as_bytes();
        if let BlobPutStart::Send { offset: 0, mut writer } = keeper.begin_blob_put(
            caller_node(&founder),
            BlobPut { keep: kid, id: bid, total: bdata.len() as u64, hash: bhash },
            t1 + 30,
        ) {
            writer.write_all(bdata).unwrap();
        } else {
            panic!("expected Send");
        }
        keeper.finish_blob_put(caller_node(&founder), kid, bid, bhash, t1 + 30).unwrap();

        // Storage stop mark (via disk_free_override < min_disk_free_bytes):
        // refuses new board and new image, while Append still passes.
        keeper.set_disk_free_override(Some(1));
        let (kid2, rec2) = make_record("lim-board-2", &founder, &founder, keeper_node, 1, 1, 1, &bck, &[(&founder, true)], &[], false, None);
        let snap2 = make_snap(&kid2, 1, 0, &bck, &founder, b"s2");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid2, tag: 8, record: rec2, snapshot: Some(snap2) }, t1 + 40);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 8, why: REASON_BUSY })]));

        let bid2 = [0x44; 16];
        let bput = keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: kid, id: bid2, total: 10, hash: [1u8; 32] }, t1 + 40);
        assert!(matches!(bput, BlobPutStart::Refused { why: REASON_BUSY }));

        let e_ok = make_update(&kid, 1, &bck, &founder, b"still-passes");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Append { keep: kid, tag: 9, entry: e_ok }, t1 + 500);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 9, seq: 5, .. }))));
        keeper.set_disk_free_override(Some(10_000));

        // Also verify stored_bytes >= storage_stop_bytes refuses new board and new image while Append passes.
        let stop_dir = tempdir().unwrap();
        let mut stop_limits = test_limits();
        stop_limits.storage_stop_bytes = 2500;
        let mut stop_keeper = Keeper::open(stop_dir.path(), keeper_node, stop_limits, nov).unwrap();
        stop_keeper.set_disk_free_override(Some(1_000_000_000));
        let stop_kid = found_board(&mut stop_keeper, "stop-board", &founder, &bck, &[(&founder, true)], &[], nov);
        stop_keeper.handle(caller_node(&founder), ToKeeper::Open { keep: stop_kid, proof: None, after: 0 }, nov);
        // Push stored_bytes over 2500 with appends.
        for i in 1..=10 {
            let e = make_update(&stop_kid, 1, &bck, &founder, &[0x99u8; 250]);
            let out = stop_keeper.handle(caller_node(&founder), ToKeeper::Append { keep: stop_kid, tag: i, entry: e }, nov + i as u64 * 200);
            assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { .. }))));
        }
        assert!(stop_keeper.storage_status().stored_bytes >= 2500);
        let (sk2, sr2) = make_record("stop-board-2", &founder, &founder, keeper_node, 1, 1, 1, &bck, &[(&founder, true)], &[], false, None);
        let ss2 = make_snap(&sk2, 1, 0, &bck, &founder, b"s");
        let out = stop_keeper.handle(caller_node(&founder), ToKeeper::Put { keep: sk2, tag: 99, record: sr2, snapshot: Some(ss2) }, nov + 3000);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 99, why: REASON_BUSY })]));
        let bput2 = stop_keeper.begin_blob_put(caller_node(&founder), BlobPut { keep: stop_kid, id: [0x77; 16], total: 8, hash: [2u8; 32] }, nov + 3000);
        assert!(matches!(bput2, BlobPutStart::Refused { why: REASON_BUSY }));
        let e_after_stop = make_update(&stop_kid, 1, &bck, &founder, b"append-still-ok");
        let out = stop_keeper.handle(caller_node(&founder), ToKeeper::Append { keep: stop_kid, tag: 100, entry: e_after_stop }, nov + 3200);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 100, seq: 11, .. }))));

        // Traffic budget: spend 100 bytes -> BlobGet refused, catch-up Open still works; new month resets it.
        keeper.record_traffic(100, t1 + 600).unwrap();
        let bg = keeper.begin_blob_get(caller_node(&founder), BlobGet { keep: kid, id: bid, offset: 0 }, t1 + 600);
        assert!(matches!(bg, BlobGetStart::Refused { why: REASON_BUSY }));

        let catchup = keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 3 }, t1 + 600);
        assert!(matches!(catchup.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        assert!(catchup.iter().any(|(_, m)| matches!(m, FromKeeper::Entry { seq: 5, .. })));

        // New month (December) resets traffic counter: BlobGet succeeds again.
        let bg_dec = keeper.begin_blob_get(caller_node(&founder), BlobGet { keep: kid, id: bid, offset: 0 }, dec);
        assert!(matches!(bg_dec, BlobGetStart::Ok { total, offset: 0, .. } if total == bdata.len() as u64));
    }

    // Test 13: Link expiry during a session (Append, Compact, BlobPut each get link expired and close subscriber)
    #[test]
    fn test_13_link_expiry_during_session() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let guest = key(2);
        let bck = [16u8; 32];
        let salt = keep_salt("exp-board");
        let lsk = link_key("exp-board", "temp-link", "secret");
        let expires_ms = T0 + 10_000;

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(
            &mut keeper,
            "exp-board",
            &founder,
            &bck,
            &[(&founder, true)],
            &[(&lsk, link_id_hash(&salt, "temp-link"), true, Some(expires_ms))],
            T0,
        );
        let proof = link_proof(&lsk, &kid, &pubkey(&guest), &keeper_node);

        // 1. Open before expiry -> Append after expiry -> Nack(link expired) + closed.
        keeper.handle(caller_node(&guest), ToKeeper::Open { keep: kid, proof: Some(proof.clone()), after: 0 }, T0);
        assert!(keeper.is_subscribed(&kid, &pubkey(&guest)));
        let e = make_update(&kid, 1, &bck, &lsk, b"late-edit");
        let out = keeper.handle(caller_node(&guest), ToKeeper::Append { keep: kid, tag: 1, entry: e }, expires_ms);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 1, why: REASON_LINK_EXPIRED })]));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&guest)));

        // 2. Open before expiry -> Compact after expiry -> Nack(link expired) + closed.
        keeper.handle(caller_node(&guest), ToKeeper::Open { keep: kid, proof: Some(proof.clone()), after: 0 }, T0 + 100);
        assert!(keeper.is_subscribed(&kid, &pubkey(&guest)));
        let snap = make_snap(&kid, 1, 0, &bck, &lsk, b"late-snap");
        let out = keeper.handle(caller_node(&guest), ToKeeper::Compact { keep: kid, tag: 2, entry: snap }, expires_ms + 1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 2, why: REASON_LINK_EXPIRED })]));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&guest)));

        // 3. Open before expiry -> BlobPut after expiry -> Refused(link expired) + closed.
        keeper.handle(caller_node(&guest), ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, T0 + 200);
        assert!(keeper.is_subscribed(&kid, &pubkey(&guest)));
        let bput = keeper.begin_blob_put(
            caller_node(&guest),
            BlobPut { keep: kid, id: [0x55; 16], total: 16, hash: [0x66; 32] },
            expires_ms + 2,
        );
        assert!(matches!(bput, BlobPutStart::Refused { why: REASON_LINK_EXPIRED }));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&guest)));
    }

    fn turn_off(keeper: &mut Keeper, name: &str, founder: &SigningKey, bck: &[u8; 32], moved: Option<[u8; 16]>, now: u64) {
        let (kid, rec) = make_record(name, founder, founder, keeper.keeper_node(), 2, 2, 1, bck, &[(founder, true)], &[], true, moved);
        let out = keeper.handle(caller_node(founder), ToKeeper::Put { keep: kid, tag: 9, record: rec, snapshot: None }, now);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { .. }))), "got {out:?}");
    }

    // R1 #1: `miref-keeper rm` under a running keeper drops the board instead of serving it
    // from memory and writing a broken folder back.
    #[test]
    fn test_14_live_rm_evicts_board() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let bck = [17u8; 32];
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], test_limits(), T0).unwrap();
        let kid = found_board(&mut keeper, "rm-board", &founder, &bck, &[(&founder, true)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        assert!(admin::remove_board(dir.path(), &kid).unwrap());
        let out = keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_NOT_KEPT, .. })]), "got {out:?}");
        keeper.record_board_traffic(&kid, 100, T0 + 2).unwrap();
        keeper.flush().unwrap();
        assert!(!BoardStore::board_dir(dir.path(), &kid).exists());
        assert_eq!(keeper.storage_status().stored_bytes, 0);
        drop(keeper);
        assert!(Keeper::open(dir.path(), [99u8; 32], test_limits(), T0 + 3).unwrap().list_boards().is_empty());
    }

    // Q3: after a live rm the metrics counts drop the board without any client touching it.
    #[test]
    fn live_rm_leaves_the_metrics_counts() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], test_limits(), T0).unwrap();
        let kid = found_board(&mut keeper, "rm-metrics", &founder, &[19u8; 32], &[(&founder, true)], &[], T0);
        assert!(keeper.storage_status().stored_bytes > 0);
        assert!(admin::remove_board(dir.path(), &kid).unwrap());
        let metrics = crate::metrics::Metrics::new(std::sync::Arc::new(std::sync::Mutex::new(keeper)));
        let text = metrics.render(T0 + 1);
        assert!(text.contains("miref_keeper_boards 0\n"), "{text}");
        assert!(text.contains("miref_keeper_stored_bytes 0\n"), "{text}");
    }

    // R1 #3: bytes of an interrupted upload count toward the board's image quota.
    #[test]
    fn test_15_unfinished_uploads_count_toward_quota() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let bck = [18u8; 32];
        let limits = Limits { max_board_blobs_bytes: 12, ..test_limits() };
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], limits, T0).unwrap();
        let kid = found_board(&mut keeper, "part-board", &founder, &bck, &[(&founder, true)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        let put = |id: u8, hash: u8| BlobPut { keep: kid, id: [id; 16], total: 10, hash: [hash; 32] };
        match keeper.begin_blob_put(caller_node(&founder), put(1, 1), T0) {
            BlobPutStart::Send { mut writer, .. } => writer.write_all(&[0u8; 9]).unwrap(),
            _ => panic!("expected Send"),
        }
        // Stream stopped at 9 of 10: the part stays for resume and is counted.
        let again = keeper.begin_blob_put(caller_node(&founder), put(1, 1), T0 + 1);
        assert!(matches!(again, BlobPutStart::Send { offset: 9, .. }));
        drop(again);
        let other = keeper.begin_blob_put(caller_node(&founder), put(2, 2), T0 + 2);
        assert!(matches!(other, BlobPutStart::Refused { why: REASON_OVER_LIMIT }));
        assert_eq!(keeper.board_state(&kid).unwrap().blob_bytes, 9);
    }

    // R1 #5 + #2: Put, Compact and Heads use the per-node rate limit like Append.
    #[test]
    fn test_16_put_compact_and_heads_are_rate_limited() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let stranger = key(2);
        let bck = [19u8; 32];
        let limits = Limits { append_rate_per_sec: 1, append_burst: 1, ..test_limits() };
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], limits, T0).unwrap();
        let kid = found_board(&mut keeper, "rate-board", &founder, &bck, &[(&founder, true)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        let snap = make_snap(&kid, 1, 0, &bck, &founder, b"c1");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Compact { keep: kid, tag: 1, entry: snap.clone() }, T0);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 1, .. }))));
        let out = keeper.handle(caller_node(&founder), ToKeeper::Compact { keep: kid, tag: 2, entry: snap }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 2, why: REASON_RATE_LIMITED })]));
        let (_, rec2) = make_record("rate-board", &founder, &founder, [99u8; 32], 2, 2, 1, &bck, &[(&founder, true)], &[], false, None);
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid, tag: 3, record: rec2, snapshot: None }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 3, why: REASON_RATE_LIMITED })]));

        let heads = || ToKeeper::Heads { keep: kid, from_rev: 1 };
        let out = keeper.handle(caller_node(&stranger), heads(), T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Heads { .. })]));
        let out = keeper.handle(caller_node(&stranger), heads(), T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_RATE_LIMITED, .. })]));
    }

    // R1 #5: boards turned off (kept 30-180 days) are capped per founder too.
    #[test]
    fn test_17_off_boards_are_capped_per_founder() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let bck = [20u8; 32];
        let limits = Limits { max_boards_per_founder: 1, ..test_limits() };
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], limits, T0).unwrap();
        found_board(&mut keeper, "off-a", &founder, &bck, &[(&founder, true)], &[], T0);
        turn_off(&mut keeper, "off-a", &founder, &bck, Some([1u8; 16]), T0 + 1);

        let (kid_b, rec_b) = make_record("off-b", &founder, &founder, [99u8; 32], 1, 1, 1, &bck, &[(&founder, true)], &[], false, None);
        let snap_b = make_snap(&kid_b, 1, 0, &bck, &founder, b"s");
        let out = keeper.handle(caller_node(&founder), ToKeeper::Put { keep: kid_b, tag: 1, record: rec_b, snapshot: Some(snap_b) }, T0 + 2);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 1, why: REASON_OVER_LIMIT })]), "got {out:?}");
    }

    // R1 #6 + #9: once a link session expired, every later request on it is refused
    // (Heads, Blobs, BlobGet, Put included) until the node opens again.
    #[test]
    fn test_18_link_expiry_holds_for_every_request() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let guest = key(2);
        let bck = [21u8; 32];
        let salt = keep_salt("exp2-board");
        let lsk = link_key("exp2-board", "l", "s");
        let expires_ms = T0 + 10_000;
        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let links = [(&lsk, link_id_hash(&salt, "l"), true, Some(expires_ms))];
        let kid = found_board(&mut keeper, "exp2-board", &founder, &bck, &[(&founder, true)], &links, T0);
        let proof = link_proof(&lsk, &kid, &pubkey(&guest), &keeper_node);
        let g = caller_node(&guest);
        keeper.handle(g, ToKeeper::Open { keep: kid, proof: Some(proof.clone()), after: 0 }, T0);

        let e = make_update(&kid, 1, &bck, &lsk, b"late");
        let out = keeper.handle(g, ToKeeper::Append { keep: kid, tag: 1, entry: e }, expires_ms);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { why: REASON_LINK_EXPIRED, .. })]));
        let out = keeper.handle(g, ToKeeper::Heads { keep: kid, from_rev: 1 }, expires_ms + 1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]), "got {out:?}");
        let out = keeper.handle(g, ToKeeper::Blobs { keep: kid }, expires_ms + 2);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
        let bg = keeper.begin_blob_get(g, BlobGet { keep: kid, id: [1; 16], offset: 0 }, expires_ms + 3);
        assert!(matches!(bg, BlobGetStart::Refused { why: REASON_LINK_EXPIRED }));
        let (_, rec2) = make_record("exp2-board", &founder, &founder, keeper_node, 2, 2, 1, &bck, &[(&founder, true)], &links, false, None);
        let out = keeper.handle(g, ToKeeper::Put { keep: kid, tag: 2, record: rec2, snapshot: None }, expires_ms + 4);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 2, why: REASON_LINK_EXPIRED })]));
        let out = keeper.handle(g, ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, expires_ms + 5);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
    }

    // R1 #6: a viewer device that holds an edit link writes with the link.
    #[test]
    fn test_19_viewer_device_with_edit_link_can_write() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let viewer = key(2);
        let bck = [22u8; 32];
        let salt = keep_salt("vl-board");
        let lsk = link_key("vl-board", "e", "s");
        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(
            &mut keeper, "vl-board", &founder, &bck,
            &[(&founder, true), (&viewer, false)],
            &[(&lsk, link_id_hash(&salt, "e"), true, None)],
            T0,
        );
        let proof = link_proof(&lsk, &kid, &pubkey(&viewer), &keeper_node);
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, T0);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        let e = make_update(&kid, 1, &bck, &lsk, b"edit");
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Append { keep: kid, tag: 1, entry: e }, T0 + 1);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 1, seq: 1, .. }))), "got {out:?}");
        // A bad proof from a listed node still opens with the node's own (read) rights.
        let bad = link_proof(&lsk, &kid, &pubkey(&founder), &keeper_node);
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Open { keep: kid, proof: Some(bad), after: 1 }, T0 + 2);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
    }

    // R1 #7: a refused Open (expired link) does not end the session the node already has.
    #[test]
    fn test_20_refused_open_keeps_existing_session() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let founder = key(1);
        let guest = key(2);
        let bck = [23u8; 32];
        let salt = keep_salt("ro-board");
        let good = link_key("ro-board", "g", "s");
        let old = link_key("ro-board", "o", "s");
        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(
            &mut keeper, "ro-board", &founder, &bck, &[(&founder, true)],
            &[(&good, link_id_hash(&salt, "g"), true, None), (&old, link_id_hash(&salt, "o"), true, Some(T0 - 1))],
            T0,
        );
        let g = caller_node(&guest);
        keeper.handle(g, ToKeeper::Open { keep: kid, proof: Some(link_proof(&good, &kid, &g.node, &keeper_node)), after: 0 }, T0);
        let out = keeper.handle(g, ToKeeper::Open { keep: kid, proof: Some(link_proof(&old, &kid, &g.node, &keeper_node)), after: 0 }, T0);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
        assert!(keeper.is_subscribed(&kid, &g.node));
    }

    // R1 #9: purge_expired drops off boards after 30 days (180 with `moved`) and boards no
    // signer opened for 180 days.
    #[test]
    fn test_21_purge_expired() {
        let dir = tempdir().unwrap();
        let founder = key(1);
        let bck = [24u8; 32];
        let day = 86_400_000u64;
        let mut keeper = Keeper::open(dir.path(), [99u8; 32], test_limits(), T0).unwrap();
        let off = found_board(&mut keeper, "p-off", &founder, &bck, &[(&founder, true)], &[], T0);
        turn_off(&mut keeper, "p-off", &founder, &bck, None, T0);
        let moved = found_board(&mut keeper, "p-moved", &founder, &bck, &[(&founder, true)], &[], T0);
        turn_off(&mut keeper, "p-moved", &founder, &bck, Some([5u8; 16]), T0);
        let idle = found_board(&mut keeper, "p-idle", &founder, &bck, &[(&founder, true)], &[], T0);
        let used = found_board(&mut keeper, "p-used", &founder, &bck, &[(&founder, true)], &[], T0);
        keeper.handle(caller_node(&founder), ToKeeper::Open { keep: used, proof: None, after: 0 }, T0 + 100 * day);

        let ids = |k: &Keeper| k.list_boards().iter().map(|b| b.keep_id).collect::<Vec<_>>();
        assert_eq!(keeper.purge_expired(T0 + 30 * day - 1).unwrap(), 0);
        assert_eq!(keeper.purge_expired(T0 + 30 * day).unwrap(), 1);
        assert!(!ids(&keeper).contains(&off));
        assert_eq!(keeper.purge_expired(T0 + 180 * day).unwrap(), 2);
        assert_eq!(ids(&keeper), vec![used]);
        assert!(!BoardStore::board_dir(dir.path(), &idle).exists());
        assert!(!BoardStore::board_dir(dir.path(), &moved).exists());
    }

    // K12: required mode founding, per-account 20-board cap across devices, and legacy binding.
    #[test]
    fn test_22_k12_accounts_required_limits_and_binding() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let owner1 = key(40);
        let owner2 = key(41);
        let guest = key(42);
        let other = key(43);
        let bck = [25u8; 32];
        let acct_alice = [0xAA; 16];
        let acct_bob = [0xBB; 16];

        // 1. Found one legacy board in off mode (no account).
        let legacy_kid = {
            let mut k = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
            found_board(
                &mut k,
                "legacy-k12",
                &owner1,
                &bck,
                &[(&owner1, true), (&guest, true)],
                &[],
                T0,
            )
        };

        // 2. Reopen in required mode (with a restrictive founders list that must be ignored).
        let mut limits = test_limits();
        limits.accounts = AccountsMode::Required;
        limits.founders = Some(Founders::from_iter([pubkey(&other)]));
        let mut keeper = Keeper::open(dir.path(), keeper_node, limits.clone(), T0 + 1).unwrap();

        // Hello advertises ACCOUNT_NEEDED (2).
        let hello = keeper.handle(caller_node(&owner1), ToKeeper::Hello { v: 1, caps: vec![] }, T0 + 1);
        assert!(matches!(
            hello.as_slice(),
            [(Target::Caller, FromKeeper::Hello { limits, .. })] if limits.account == ref_keep::wire::ACCOUNT_NEEDED
        ));

        // Unbound legacy board: signed-in guest opens -> does NOT bind, BlobPut refused.
        let guest_signed = Caller { node: pubkey(&guest), link: None, account: Some(acct_bob) };
        let out = keeper.handle(guest_signed, ToKeeper::Open { keep: legacy_kid, proof: None, after: 0 }, T0 + 2);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        assert_eq!(keeper.board(&legacy_kid).unwrap().meta().account, None);

        let bid = [0x12; 16];
        let bdata = b"img-ct";
        let bhash = *blake3::hash(bdata).as_bytes();
        let bput = keeper.begin_blob_put(guest_signed, BlobPut { keep: legacy_kid, id: bid, total: bdata.len() as u64, hash: bhash }, T0 + 2);
        assert!(matches!(bput, BlobPutStart::Refused { why: REASON_SIGN_IN_NEEDED }));

        // Unsigned owner opens -> still unbound, BlobPut still refused.
        let out = keeper.handle(caller_node(&owner1), ToKeeper::Open { keep: legacy_kid, proof: None, after: 0 }, T0 + 3);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        assert_eq!(keeper.board(&legacy_kid).unwrap().meta().account, None);
        let bput = keeper.begin_blob_put(caller_node(&owner1), BlobPut { keep: legacy_kid, id: bid, total: bdata.len() as u64, hash: bhash }, T0 + 3);
        assert!(matches!(bput, BlobPutStart::Refused { why: REASON_SIGN_IN_NEEDED }));

        // Signed-in owner opens -> binds legacy board to acct_alice, BlobPut now succeeds.
        let alice1 = Caller { node: pubkey(&owner1), link: None, account: Some(acct_alice) };
        let out = keeper.handle(alice1, ToKeeper::Open { keep: legacy_kid, proof: None, after: 0 }, T0 + 4);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        assert_eq!(keeper.board(&legacy_kid).unwrap().meta().account, Some(acct_alice));
        let bput = keeper.begin_blob_put(alice1, BlobPut { keep: legacy_kid, id: bid, total: bdata.len() as u64, hash: bhash }, T0 + 4);
        assert!(matches!(bput, BlobPutStart::Send { offset: 0, .. }));

        // Founding without account -> Nack(REASON_SIGN_IN_NEEDED).
        let (kid_unauth, rec_unauth) = make_record("unauth", &owner1, &owner1, keeper_node, 1, 1, 1, &bck, &[(&owner1, true)], &[], false, None);
        let snap_unauth = make_snap(&kid_unauth, 1, 0, &bck, &owner1, b"s");
        let out = keeper.handle(
            caller_node(&owner1),
            ToKeeper::Put { keep: kid_unauth, tag: 1, record: rec_unauth, snapshot: Some(snap_unauth) },
            T0 + 5,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 1, why: REASON_SIGN_IN_NEEDED })]));

        // Alice already has 1 board (legacy_kid); found 19 more on device 1 (total 20).
        for i in 0..19u32 {
            let (kid, rec) = make_record(&format!("alice-{i}"), &owner1, &owner1, keeper_node, 1, 1, 1, &bck, &[(&owner1, true)], &[], false, None);
            let snap = make_snap(&kid, 1, 0, &bck, &owner1, b"s");
            let out = keeper.handle(alice1, ToKeeper::Put { keep: kid, tag: i + 10, record: rec, snapshot: Some(snap) }, T0 + 10 + i as u64);
            assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Ack { .. })]), "board {i}: {out:?}");
        }

        // 21st board from Alice's second device (owner2) is refused with REASON_OVER_LIMIT.
        let alice2 = Caller { node: pubkey(&owner2), link: None, account: Some(acct_alice) };
        let (kid21, rec21) = make_record("alice-21", &owner2, &owner2, keeper_node, 1, 1, 1, &bck, &[(&owner2, true)], &[], false, None);
        let snap21 = make_snap(&kid21, 1, 0, &bck, &owner2, b"s");
        let out = keeper.handle(alice2, ToKeeper::Put { keep: kid21, tag: 99, record: rec21, snapshot: Some(snap21) }, T0 + 50);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 99, why: REASON_OVER_LIMIT })]));

        // Bob (different account) still founds a board.
        let bob = Caller { node: pubkey(&other), link: None, account: Some(acct_bob) };
        let (kid_bob, rec_bob) = make_record("bob-1", &other, &other, keeper_node, 1, 1, 1, &bck, &[(&other, true)], &[], false, None);
        let snap_bob = make_snap(&kid_bob, 1, 0, &bck, &other, b"s");
        let out = keeper.handle(bob, ToKeeper::Put { keep: kid_bob, tag: 100, record: rec_bob, snapshot: Some(snap_bob) }, T0 + 51);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Ack { tag: 100, .. })]));

        // Binding persists across reload.
        drop(keeper);
        let reloaded = Keeper::open(dir.path(), keeper_node, limits, T0 + 60).unwrap();
        assert_eq!(reloaded.board(&legacy_kid).unwrap().meta().account, Some(acct_alice));
        assert_eq!(reloaded.active_board_count_for_account(&acct_alice), 20);
        assert_eq!(reloaded.active_board_count_for_account(&acct_bob), 1);
    }

    #[test]
    fn test_23_share2_comment_scopes_node_expiry_dual_compact_and_put_v2() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let owner = key(60);
        let commenter = key(61);
        let viewer = key(62);
        let expiring = key(63);
        let guest_dev = key(64);
        let bck1 = [31u8; 32];
        let bck2 = [32u8; 32];
        let board_name = "share2-board";
        let salt = keep_salt(board_name);
        let fpk = pubkey(&owner);
        let kid = keep_id(&salt, &fpk);
        let comment_link = link_key(board_name, "link-c", "secret-c");
        let comment_link_pk = pubkey(&comment_link);

        let build_rec = |rev: u64, epoch: u32, bck: &[u8; 32], exp_ms: Option<u64>| -> SignedKeep {
            let head = Head {
                v: 1,
                keep_id: kid,
                salt,
                founder: fpk,
                rev,
                access_rev: rev,
                epoch,
                signer: fpk,
                signers: vec![fpk],
                owners: vec![fpk],
                keeper: dummy_addr(keeper_node),
                acl_hash: [0u8; 32],
                off: false,
                moved: None, deleted: false,
            };
            let acl = Acl {
                nodes: vec![
                    NodeEntry { key: fpk, write: true, comment: true, expires_ms: None, wrap: seal(&fpk, &kid, epoch, bck).unwrap() },
                    NodeEntry { key: pubkey(&commenter), write: false, comment: true, expires_ms: None, wrap: seal(&pubkey(&commenter), &kid, epoch, bck).unwrap() },
                    NodeEntry { key: pubkey(&viewer), write: false, comment: false, expires_ms: None, wrap: seal(&pubkey(&viewer), &kid, epoch, bck).unwrap() },
                    NodeEntry { key: pubkey(&expiring), write: true, comment: true, expires_ms: exp_ms, wrap: seal(&pubkey(&expiring), &kid, epoch, bck).unwrap() },
                ],
                links: vec![LinkEntry {
                    key: comment_link_pk,
                    id_hash: link_id_hash(&salt, "link-c"),
                    write: false,
                    comment: true,
                    expires_ms: None,
                    wrap: seal(&comment_link_pk, &kid, epoch, bck).unwrap(),
                }],
                prev_keys: vec![],
                seal_vv: vec![],
                account: None,
            };
            sign(&head, &acl, &owner).unwrap()
        };

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();

        // 1. Hello advertises CAP_KEEP_COMMENTS.
        let hello = keeper.handle(caller_node(&owner), ToKeeper::Hello { v: 1, caps: vec![] }, T0);
        assert!(matches!(
            hello.as_slice(),
            [(Target::Caller, FromKeeper::Hello { caps, .. })] if caps.contains(&ref_keep::cap_keep_comments())
        ));

        // 2. PutV2 founding writes snap at 0 and csnap at 1 (head_seq = 1).
        let rec1 = build_rec(1, 1, &bck1, Some(T0 + 500));
        let snap0 = seal_entry(&kid, KIND_SNAPSHOT, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"s0".to_vec() }, &owner).unwrap();
        let csnap0 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"cs0".to_vec() }, &owner).unwrap();
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 1, record: rec1, snapshot: Some(snap0), comment_snapshot: Some(csnap0) },
            T0,
        );
        assert!(matches!(
            out.as_slice(),
            [(Target::Caller, FromKeeper::Ack { tag: 1, seq: 1, state })] if state.snap_seq == 0 && state.head_seq == 1
        ));

        // 3. Commenter node appends kind 2 & compacts kind 3, but is refused on kind 0, kind 1, and blob Put.
        let _ = keeper.handle(caller_node(&owner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 1);
        let _ = keeper.handle(caller_node(&commenter), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 1);

        let bad_board_upd = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&commenter), name: "c".into(), doc: b"no".to_vec() }, &commenter).unwrap();
        let out = keeper.handle(caller_node(&commenter), ToKeeper::Append { keep: kid, tag: 2, entry: bad_board_upd }, T0 + 2);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 2, why: REASON_NO_WRITE })]));

        let bdata = b"blob-ct";
        let bput = keeper.begin_blob_put(
            caller_node(&commenter),
            BlobPut { keep: kid, id: [0x22; 16], total: bdata.len() as u64, hash: *blake3::hash(bdata).as_bytes() },
            T0 + 2,
        );
        assert!(matches!(bput, BlobPutStart::Refused { why: REASON_NO_WRITE }));

        let cupd1 = seal_entry(&kid, KIND_COMMENT_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&commenter), name: "c".into(), doc: b"c1".to_vec() }, &commenter).unwrap();
        let out = keeper.handle(caller_node(&commenter), ToKeeper::Append { keep: kid, tag: 3, entry: cupd1 }, T0 + 3);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 3, seq: 2, .. }))));

        // 4. Viewer node holding a comment link proof upgrades to comment scope and can append kind 2 (still refused on kind 0).
        let viewer_proof = link_proof(&comment_link, &kid, &pubkey(&viewer), &keeper_node);
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Open { keep: kid, proof: Some(viewer_proof), after: 0 }, T0 + 4);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        let link_cupd = seal_entry(&kid, KIND_COMMENT_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&viewer), name: "v".into(), doc: b"c2".to_vec() }, &comment_link).unwrap();
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Append { keep: kid, tag: 4, entry: link_cupd }, T0 + 5);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 4, seq: 3, .. }))));
        let link_bupd = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&viewer), name: "v".into(), doc: b"no".to_vec() }, &comment_link).unwrap();
        let out = keeper.handle(caller_node(&viewer), ToKeeper::Append { keep: kid, tag: 5, entry: link_bupd }, T0 + 5);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 5, why: REASON_NO_WRITE })]));

        // 5. Expiring NodeEntry succeeds before expiry and gets REASON_LINK_EXPIRED at/after expiry.
        let out = keeper.handle(caller_node(&expiring), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 100);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Opened { .. }))));
        let exp_upd = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&expiring), name: "e".into(), doc: b"b1".to_vec() }, &expiring).unwrap();
        let out = keeper.handle(caller_node(&expiring), ToKeeper::Append { keep: kid, tag: 6, entry: exp_upd.clone() }, T0 + 200);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 6, seq: 4, .. }))));
        let out = keeper.handle(caller_node(&expiring), ToKeeper::Append { keep: kid, tag: 7, entry: exp_upd }, T0 + 500);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 7, why: REASON_LINK_EXPIRED })]));
        let out = keeper.handle(caller_node(&expiring), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 501);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));

        // 6. Interleaved log + independent board/comment Compact + collision + Open { after } catch-up.
        // Currently: snap@0, csnap@1, c1@2 (kind2), c2@3 (kind2), b1@4 (kind0).
        // Add c3@5 (kind2) and b2@6 (kind0).
        let cupd3 = seal_entry(&kid, KIND_COMMENT_UPDATE, 1, 0, &bck1, &Payload { node: pubkey(&commenter), name: "c".into(), doc: b"c3".to_vec() }, &commenter).unwrap();
        let _ = keeper.handle(caller_node(&commenter), ToKeeper::Append { keep: kid, tag: 8, entry: cupd3 }, T0 + 502); // seq 5
        let bupd2 = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"b2".to_vec() }, &owner).unwrap();
        let _ = keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 9, entry: bupd2 }, T0 + 503); // seq 6

        // Board compacts with covers=5 (collides with surviving kind-2 at seq 5!) -> snap_seq becomes head_seq+1 = 7, kind-0 at seq 4 pruned, kind-2 at seq 5 and kind-0 at seq 6 survive!
        let bsnap5 = seal_entry(&kid, KIND_SNAPSHOT, 1, 5, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"bsnap5".to_vec() }, &owner).unwrap();
        let out = keeper.handle(caller_node(&owner), ToKeeper::Compact { keep: kid, tag: 10, entry: bsnap5 }, T0 + 504);
        assert!(matches!(
            out.as_slice(),
            [(Target::Caller, FromKeeper::Ack { tag: 10, seq: 7, state })] if state.snap_seq == 7 && state.head_seq == 7
        ));

        // Open with after=3 (after < snap_seq=7 && after >= csnap_seq=1): MUST receive c3@5, b2@6, bsnap@7 in ascending seq order!
        let guest_proof = link_proof(&comment_link, &kid, &pubkey(&guest_dev), &keeper_node);
        let out = keeper.handle(caller_node(&guest_dev), ToKeeper::Open { keep: kid, proof: Some(guest_proof.clone()), after: 3 }, T0 + 505);
        let entries: Vec<(u64, u8)> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, entry, .. } => Some((*seq, entry.kind)),
            _ => None,
        }).collect();
        assert_eq!(entries, vec![(5, KIND_COMMENT_UPDATE), (6, KIND_UPDATE), (7, KIND_SNAPSHOT)]);

        // Now commenter compacts comments with covers=6 (collides with surviving kind-0 at seq 6!) -> csnap_seq becomes head_seq+1 = 8, snap_seq stays 7!
        let csnap6 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 1, 6, &bck1, &Payload { node: pubkey(&commenter), name: "c".into(), doc: b"csnap6".to_vec() }, &commenter).unwrap();
        let out = keeper.handle(caller_node(&commenter), ToKeeper::Compact { keep: kid, tag: 11, entry: csnap6 }, T0 + 506);
        assert!(matches!(
            out.as_slice(),
            [(Target::Caller, FromKeeper::Ack { tag: 11, seq: 8, state })] if state.snap_seq == 7 && state.head_seq == 8
        ));

        // Add b3@9 (kind0), then Open with after=7 (after >= snap_seq=7 && after < csnap_seq=8): MUST receive csnap@8 and b3@9!
        let bupd3 = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"b3".to_vec() }, &owner).unwrap();
        let _ = keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 12, entry: bupd3 }, T0 + 507); // seq 9
        let out = keeper.handle(caller_node(&guest_dev), ToKeeper::Open { keep: kid, proof: Some(guest_proof.clone()), after: 7 }, T0 + 508);
        let entries: Vec<(u64, u8)> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, entry, .. } => Some((*seq, entry.kind)),
            _ => None,
        }).collect();
        assert_eq!(entries, vec![(8, KIND_COMMENT_SNAPSHOT), (9, KIND_UPDATE)]);

        // 7. PutV2 epoch re-seal assigns snap at S=9 and csnap at S+1=10 (head_seq = 10).
        let rec2 = build_rec(2, 2, &bck2, None);
        let snap_e2 = seal_entry(&kid, KIND_SNAPSHOT, 2, 9, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"e2".to_vec() }, &owner).unwrap();
        let csnap_e2 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 2, 9, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"ce2".to_vec() }, &owner).unwrap();
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 13, record: rec2, snapshot: Some(snap_e2), comment_snapshot: Some(csnap_e2) },
            T0 + 509,
        );
        assert!(matches!(
            out.first(),
            Some((Target::Caller, FromKeeper::Ack { tag: 13, seq: 10, state })) if state.epoch == 2 && state.snap_seq == 9 && state.head_seq == 10
        ));

        // Client reconnecting with after=9 (disconnected right after snap@9) still receives csnap@10!
        let out = keeper.handle(caller_node(&guest_dev), ToKeeper::Open { keep: kid, proof: Some(guest_proof), after: 9 }, T0 + 510);
        let entries: Vec<(u64, u8)> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, entry, .. } => Some((*seq, entry.kind)),
            _ => None,
        }).collect();
        assert_eq!(entries, vec![(10, KIND_COMMENT_SNAPSHOT)]);
    }

    // W1 #5: an idle expired node or link subscriber must be evicted and receive no pushes when another subscriber appends.
    #[test]
    fn test_24_idle_expired_subscribers_receive_no_live_pushes() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let owner = key(70);
        let exp_node = key(71);
        let active_viewer = key(72);
        let guest = key(73);
        let bck = [41u8; 32];
        let board_name = "idle-exp-board";
        let salt = keep_salt(board_name);
        let fpk = pubkey(&owner);
        let kid = keep_id(&salt, &fpk);
        let exp_link = link_key(board_name, "exp-l", "secret");
        let exp_ms = T0 + 1_000;

        let head = Head {
            v: 1,
            keep_id: kid,
            salt,
            founder: fpk,
            rev: 1,
            access_rev: 1,
            epoch: 1,
            signer: fpk,
            signers: vec![fpk],
            owners: vec![fpk],
            keeper: dummy_addr(keeper_node),
            acl_hash: [0u8; 32],
            off: false,
            moved: None, deleted: false,
        };
        let acl = Acl {
            nodes: vec![
                NodeEntry { key: fpk, write: true, comment: true, expires_ms: None, wrap: seal(&fpk, &kid, 1, &bck).unwrap() },
                NodeEntry { key: pubkey(&exp_node), write: false, comment: false, expires_ms: Some(exp_ms), wrap: seal(&pubkey(&exp_node), &kid, 1, &bck).unwrap() },
                NodeEntry { key: pubkey(&active_viewer), write: false, comment: false, expires_ms: None, wrap: seal(&pubkey(&active_viewer), &kid, 1, &bck).unwrap() },
            ],
            links: vec![LinkEntry {
                key: pubkey(&exp_link),
                id_hash: link_id_hash(&salt, "exp-l"),
                write: false,
                comment: false,
                expires_ms: Some(exp_ms),
                wrap: seal(&pubkey(&exp_link), &kid, 1, &bck).unwrap(),
            }],
            prev_keys: vec![],
            seal_vv: vec![],
            account: None,
        };
        let rec = sign(&head, &acl, &owner).unwrap();
        let snap = make_snap(&kid, 1, 0, &bck, &owner, b"s");

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        keeper.handle(caller_node(&owner), ToKeeper::Put { keep: kid, tag: 1, record: rec, snapshot: Some(snap) }, T0);
        keeper.handle(caller_node(&owner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&exp_node), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        keeper.handle(caller_node(&active_viewer), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);
        let proof = link_proof(&exp_link, &kid, &pubkey(&guest), &keeper_node);
        keeper.handle(caller_node(&guest), ToKeeper::Open { keep: kid, proof: Some(proof), after: 0 }, T0);

        // Neither `exp_node` nor `guest` sends anything after `exp_ms`.
        // `owner` appends at `exp_ms`: expired subscribers must be evicted and excluded from delivery.
        let upd = make_update(&kid, 1, &bck, &owner, b"after-deadline");
        let out = keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 2, entry: upd }, exp_ms);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 2, seq: 1, .. }))));
        assert!(out.iter().any(|(t, m)| *t == Target::Node(pubkey(&exp_node)) && matches!(m, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })));
        assert!(out.iter().any(|(t, m)| *t == Target::Node(pubkey(&guest)) && matches!(m, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })));
        assert!(out.iter().any(|(t, m)| *t == Target::Others && matches!(m, FromKeeper::Entry { seq: 1, .. })));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&exp_node)));
        assert!(!keeper.is_subscribed(&kid, &pubkey(&guest)));
        assert!(keeper.is_subscribed(&kid, &pubkey(&active_viewer)));
        assert_eq!(keeper.active_subscribers(&kid, exp_ms).into_iter().collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from([fpk, pubkey(&active_viewer)]));

        // Later Heads from quiet expired subscribers also returns REASON_LINK_EXPIRED.
        let out = keeper.handle(caller_node(&exp_node), ToKeeper::Heads { keep: kid, from_rev: 1 }, exp_ms + 1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
        let out = keeper.handle(caller_node(&guest), ToKeeper::Heads { keep: kid, from_rev: 1 }, exp_ms + 1);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { why: REASON_LINK_EXPIRED, .. })]));
    }

    // W1 #7: once comments exist (log update or csnap), legacy Put and PutV2 without a covering csnap cannot reseal.
    #[test]
    fn test_25_reseal_requires_covering_comment_snapshot_once_comments_exist() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let owner = key(80);
        let fpk = pubkey(&owner);
        let bck1 = [51u8; 32];
        let bck2 = [52u8; 32];
        let bck3 = [53u8; 32];

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let kid = found_board(&mut keeper, "reseal-comments", &owner, &bck1, &[(&owner, true)], &[], T0);
        keeper.handle(caller_node(&owner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0);

        // Append one board update (seq 1) and one comment update (seq 2).
        let bu1 = make_update(&kid, 1, &bck1, &owner, b"b1");
        keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 1, entry: bu1 }, T0 + 1);
        let cu1 = seal_entry(&kid, KIND_COMMENT_UPDATE, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"c1".to_vec() }, &owner).unwrap();
        keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 2, entry: cu1 }, T0 + 2);

        let (_, rec2) = make_record("reseal-comments", &owner, &owner, keeper_node, 2, 2, 2, &bck2, &[(&owner, true)], &[], false, None);
        let snap_e2 = make_snap(&kid, 2, 2, &bck2, &owner, b"snap-e2");

        // Legacy Put without comment_snapshot must be refused.
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::Put { keep: kid, tag: 3, record: rec2.clone(), snapshot: Some(snap_e2.clone()) },
            T0 + 3,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 3, why: REASON_BAD_REQUEST })]));

        // PutV2 with comment_snapshot: None must be refused.
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 4, record: rec2.clone(), snapshot: Some(snap_e2.clone()), comment_snapshot: None },
            T0 + 4,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 4, why: REASON_BAD_REQUEST })]));

        // PutV2 with stale comment_snapshot (covers = 1 < accepted comment seq 2) must be refused.
        let csnap_stale = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 2, 1, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"stale".to_vec() }, &owner).unwrap();
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 5, record: rec2.clone(), snapshot: Some(snap_e2.clone()), comment_snapshot: Some(csnap_stale) },
            T0 + 5,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 5, why: REASON_BAD_REQUEST })]));

        // State and comment log remain intact at epoch 1.
        assert_eq!(keeper.board_state(&kid).unwrap().epoch, 1);

        // PutV2 with csnap covering seq 2 succeeds and preserves comments for fresh joiners.
        let csnap_e2 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 2, 2, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"cs-e2".to_vec() }, &owner).unwrap();
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 6, record: rec2, snapshot: Some(snap_e2), comment_snapshot: Some(csnap_e2.clone()) },
            T0 + 6,
        );
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 6, seq: 3, state })) if state.epoch == 2));

        // Even with empty log in epoch 2, a subsequent epoch-3 Put without comment_snapshot is refused.
        let (_, rec3) = make_record("reseal-comments", &owner, &owner, keeper_node, 3, 3, 3, &bck3, &[(&owner, true)], &[], false, None);
        let snap_e3 = make_snap(&kid, 3, 3, &bck3, &owner, b"snap-e3");
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::Put { keep: kid, tag: 7, record: rec3, snapshot: Some(snap_e3) },
            T0 + 7,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Nack { tag: 7, why: REASON_BAD_REQUEST })]));

        // Existing csnap_e2 is still intact for Open catch-up.
        let out = keeper.handle(caller_node(&owner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 8);
        assert!(out.iter().any(|(_, m)| matches!(m, FromKeeper::Entry { seq: 3, entry, .. } if entry == &csnap_e2)));
    }

    // W1 #14: handle_open must fail without emitting Opened or partial entries when a snapshot or tail cannot be read.
    #[test]
    fn test_26_open_fails_closed_when_snapshot_or_tail_is_missing_or_unreadable() {
        let dir = tempdir().unwrap();
        let keeper_node = [99u8; 32];
        let owner = key(90);
        let joiner = key(91);
        let fpk = pubkey(&owner);
        let bck = [61u8; 32];
        let (kid, rec) = make_record("open-fail", &owner, &owner, keeper_node, 1, 1, 1, &bck, &[(&owner, true), (&joiner, false)], &[], false, None);
        let snap0 = make_snap(&kid, 1, 0, &bck, &owner, b"s0");
        let csnap0 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 1, 0, &bck, &Payload { node: fpk, name: "o".into(), doc: b"cs0".to_vec() }, &owner).unwrap();

        let mut keeper = Keeper::open(dir.path(), keeper_node, test_limits(), T0).unwrap();
        let out = keeper.handle(
            caller_node(&owner),
            ToKeeper::PutV2 { keep: kid, tag: 1, record: rec, snapshot: Some(snap0), comment_snapshot: Some(csnap0) },
            T0,
        );
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Ack { tag: 1, seq: 1, .. })]));
        keeper.handle(caller_node(&owner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 1);
        let upd2 = make_update(&kid, 1, &bck, &owner, b"u2");
        let out = keeper.handle(caller_node(&owner), ToKeeper::Append { keep: kid, tag: 2, entry: upd2 }, T0 + 2);
        assert!(matches!(out.first(), Some((Target::Caller, FromKeeper::Ack { tag: 2, seq: 2, .. }))));

        let bdir = BoardStore::board_dir(dir.path(), &kid);
        let csnap_path = bdir.join("csnap-1.bin");
        let csnap_bytes = fs::read(&csnap_path).unwrap();

        // 1. Missing csnap-1.bin while log entry @2 is readable: must refuse Open and emit neither Opened nor @2.
        fs::remove_file(&csnap_path).unwrap();
        let out = keeper.handle(caller_node(&joiner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 3);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })] if *keep == kid), "got {out:?}");
        assert!(!keeper.is_subscribed(&kid, &pubkey(&joiner)));
        fs::write(&csnap_path, &csnap_bytes).unwrap();

        // 2. Missing snap-0.bin: must refuse Open with no Opened / Entry.
        let snap_path = bdir.join("snap-0.bin");
        let snap_bytes = fs::read(&snap_path).unwrap();
        fs::remove_file(&snap_path).unwrap();
        let out = keeper.handle(caller_node(&joiner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 4);
        assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })] if *keep == kid), "got {out:?}");
        assert!(!keeper.is_subscribed(&kid, &pubkey(&joiner)));
        fs::write(&snap_path, &snap_bytes).unwrap();

        // 3. Unreadable log segment: must refuse Open without emitting Opened or snapshots.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let log_path = bdir.join("log-2.bin");
            fs::set_permissions(&log_path, fs::Permissions::from_mode(0o000)).unwrap();
            let out = keeper.handle(caller_node(&joiner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 5);
            fs::set_permissions(&log_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(out.as_slice(), [(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })] if *keep == kid), "got {out:?}");
            assert!(!keeper.is_subscribed(&kid, &pubkey(&joiner)));
        }

        // Once all files are present and readable, Open succeeds with all 3 frames in ascending seq.
        let out = keeper.handle(caller_node(&joiner), ToKeeper::Open { keep: kid, proof: None, after: 0 }, T0 + 6);
        let seqs: Vec<u64> = out.iter().filter_map(|(_, m)| match m {
            FromKeeper::Entry { seq, .. } => Some(*seq),
            _ => None,
        }).collect();
        assert_eq!(seqs, vec![0, 1, 2]);
        assert!(keeper.is_subscribed(&kid, &pubkey(&joiner)));
    }

    // ---------- devsync: account proof, cards, card list ----------

    const ALICE: [u8; 16] = [0xA1; 16];
    const BOB: [u8; 16] = [0xB0; 16];
    const DAY: u64 = 86_400_000;

    fn signed_in(sk: &SigningKey, account: [u8; 16]) -> Caller {
        Caller { account: Some(account), ..caller_node(sk) }
    }

    fn account_limits() -> Limits {
        Limits { accounts: AccountsMode::Required, append_burst: 10_000, ..test_limits() }
    }

    /// A record of `founder`'s board whose owners and signers include the account key `abk`.
    fn account_record(
        board: &str,
        founder: &SigningKey,
        signer: &SigningKey,
        abk: &SigningKey,
        rev: u64,
        owners: &[&SigningKey],
        others: &[&SigningKey],
    ) -> ([u8; 16], SignedKeep) {
        let (bck, salt) = ([0x5A; 32], keep_salt(board));
        let kid = keep_id(&salt, &pubkey(founder));
        let owner_keys: Vec<_> = owners.iter().map(|k| pubkey(k)).chain([pubkey(abk)]).collect();
        let head = Head {
            v: 1,
            keep_id: kid,
            salt,
            founder: pubkey(founder),
            rev,
            access_rev: rev,
            epoch: 1,
            signer: pubkey(signer),
            signers: owner_keys.iter().copied().chain(others.iter().map(|k| pubkey(k))).collect(),
            owners: owner_keys,
            keeper: dummy_addr([99; 32]),
            acl_hash: [0; 32],
            off: false,
            moved: None, deleted: false,
        };
        let wrap = |k: &SigningKey| seal(&pubkey(k), &kid, 1, &bck).unwrap();
        let link = account_test_link(board);
        let acl = Acl {
            nodes: owners
                .iter()
                .chain(others)
                .map(|k| NodeEntry { key: pubkey(k), write: true, comment: false, expires_ms: None, wrap: wrap(k) })
                .collect(),
            links: vec![LinkEntry {
                key: pubkey(&link),
                id_hash: link_id_hash(&salt, "l"),
                write: true,
                comment: false,
                expires_ms: None,
                wrap: wrap(&link),
            }],
            account: Some(AccountEntry { key: pubkey(abk), wrap: wrap(abk) }),
            ..Acl::default()
        };
        (kid, sign(&head, &acl, signer).unwrap())
    }

    fn account_test_link(board: &str) -> SigningKey {
        link_key(board, "l", "secret")
    }

    fn reply(keeper: &mut Keeper, caller: Caller, msg: ToKeeper, now: u64) -> FromKeeper {
        let (target, msg) = keeper.handle(caller, msg, now).into_iter().next().expect("a reply");
        assert_eq!(target, Target::Caller);
        msg
    }

    /// Found `board` by `founder` (one of `owners`) signed in to `account`.
    fn found_account_board(
        keeper: &mut Keeper,
        board: &str,
        founder: &SigningKey,
        abk: &SigningKey,
        others: &[&SigningKey],
        account: [u8; 16],
        now: u64,
    ) -> [u8; 16] {
        let (kid, record) = account_record(board, founder, founder, abk, 1, &[founder], others);
        let snapshot = Some(make_snap(&kid, 1, 0, &[0x5A; 32], founder, b"snap"));
        let out = reply(keeper, signed_in(founder, account), ToKeeper::Put { keep: kid, tag: 1, record, snapshot }, now);
        assert!(matches!(out, FromKeeper::Ack { .. }), "got {out:?}");
        kid
    }

    fn open_with(keeper: &mut Keeper, caller: Caller, keep: [u8; 16], key: Option<&SigningKey>) -> Option<u8> {
        let proof = key.map(|k| link_proof(k, &keep, &caller.node, &[99; 32]));
        open_refusal(reply(keeper, caller, ToKeeper::Open { keep, proof, after: 0 }, T0))
    }

    fn open_refusal(msg: FromKeeper) -> Option<u8> {
        match msg {
            FromKeeper::Opened { .. } => None,
            FromKeeper::Refused { why, .. } => Some(why),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn card_put(keeper: &mut Keeper, caller: Caller, keep: [u8; 16], base: u64, rev: u64, card: &[u8]) -> (u8, u64) {
        match reply(keeper, caller, ToKeeper::CardPut { keep, base, rev, card: card.to_vec() }, T0) {
            FromKeeper::CardAck { keep: k, why, rev } if k == keep => (why, rev),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn account_proof_opens_only_for_the_bound_account() {
        let dir = tempdir().unwrap();
        let (a, b, abk, wrong) = (key(1), key(2), key(50), key(51));
        // Founded before accounts were on: no bound account.
        let unbound = {
            let mut k = Keeper::open(dir.path(), [99; 32], test_limits(), T0).unwrap();
            found_account_board(&mut k, "unbound", &a, &abk, &[], ALICE, T0)
        };
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        let kid = found_account_board(&mut k, "acct", &a, &abk, &[], ALICE, T0);
        let (b_alice, b_bob) = (signed_in(&b, ALICE), signed_in(&b, BOB));

        assert_eq!(open_with(&mut k, b_alice, kid, None), Some(REASON_NOT_ALLOWED));
        assert_eq!(open_with(&mut k, caller_node(&b), kid, Some(&abk)), Some(REASON_SIGN_IN_NEEDED));
        assert_eq!(open_with(&mut k, b_bob, kid, Some(&abk)), Some(REASON_NOT_ALLOWED));
        assert_eq!(open_with(&mut k, b_alice, unbound, Some(&abk)), Some(REASON_NOT_ALLOWED));
        assert_eq!(open_with(&mut k, b_alice, kid, Some(&wrong)), Some(REASON_NOT_ALLOWED));
        let stolen = link_proof(&abk, &kid, &pubkey(&a), &[99; 32]);
        let out = reply(&mut k, b_alice, ToKeeper::Open { keep: kid, proof: Some(stolen), after: 0 }, T0);
        assert_eq!(open_refusal(out), Some(REASON_NOT_ALLOWED));
        assert!(!k.is_subscribed(&kid, &b_alice.node));

        assert_eq!(open_with(&mut k, b_alice, kid, Some(&abk)), None);
        // The session is worth nothing on a connection without the account.
        let blobs = ToKeeper::Blobs { keep: kid };
        assert!(matches!(reply(&mut k, b_alice, blobs.clone(), T0), FromKeeper::Blobs { .. }));
        assert_eq!(reply(&mut k, b_bob, blobs, T0), FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED });
        assert_eq!(k.account_changed(&b_alice.node, &[kid], Some(BOB), T0), vec![kid]);
        assert!(k.account_changed(&b_alice.node, &[kid], Some(ALICE), T0).is_empty());
    }

    #[test]
    fn account_session_is_read_only_until_the_device_is_listed() {
        let dir = tempdir().unwrap();
        let (a, b, abk) = (key(1), key(2), key(50));
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        let kid = found_account_board(&mut k, "join", &a, &abk, &[], ALICE, T0);
        let caller = signed_in(&b, ALICE);
        assert_eq!(open_with(&mut k, caller, kid, Some(&abk)), None);

        let append = || ToKeeper::Append { keep: kid, tag: 7, entry: make_update(&kid, 1, &[0x5A; 32], &b, b"u") };
        let blob = BlobPut { keep: kid, id: [1; 16], total: 4, hash: [2; 32] };
        for _ in 0..2 {
            // Twice: the refusal must not end the session.
            assert_eq!(reply(&mut k, caller, append(), T0), FromKeeper::Nack { tag: 7, why: REASON_NO_WRITE });
            assert!(matches!(k.begin_blob_put(caller, blob, T0), BlobPutStart::Refused { why: REASON_NO_WRITE }));
        }

        // Signed by the account key, which is in `head.signers`.
        let (_, record) = account_record("join", &a, &abk, &abk, 2, &[&a, &b], &[]);
        let out = reply(&mut k, caller, ToKeeper::Put { keep: kid, tag: 8, record, snapshot: None }, T0);
        assert!(matches!(out, FromKeeper::Ack { tag: 8, .. }), "got {out:?}");
        assert!(matches!(reply(&mut k, caller, append(), T0), FromKeeper::Ack { tag: 7, .. }));
        assert!(matches!(k.begin_blob_put(caller, blob, T0), BlobPutStart::Send { .. }));

        // Signed in to another account, B goes on as a listed device only: removing it ends the session although
        // the account entry is still there.
        let caller = signed_in(&b, BOB);
        assert!(k.account_changed(&caller.node, &[kid], Some(BOB), T0).is_empty());
        assert!(matches!(reply(&mut k, caller, append(), T0), FromKeeper::Ack { .. }));
        let (_, record) = account_record("join", &a, &a, &abk, 3, &[&a], &[]);
        k.handle(caller_node(&a), ToKeeper::Put { keep: kid, tag: 9, record, snapshot: None }, T0);
        assert!(!k.is_subscribed(&kid, &caller.node));

        // An older build re-seals without the account entry: an account session ends.
        let caller = signed_in(&b, ALICE);
        assert_eq!(open_with(&mut k, caller, kid, Some(&abk)), None);
        let (_, record) = make_record("join", &a, &a, [99; 32], 4, 4, 1, &[0x5A; 32], &[(&a, true)], &[], false, None);
        let out = k.handle(caller_node(&a), ToKeeper::Put { keep: kid, tag: 10, record, snapshot: None }, T0);
        assert!(out.contains(&(Target::Node(caller.node), FromKeeper::Refused { keep: kid, why: REASON_NOT_ALLOWED })));
        assert!(!k.is_subscribed(&kid, &caller.node));
    }

    #[test]
    fn card_put_is_a_compare_and_swap() {
        let dir = tempdir().unwrap();
        let (a, b, abk) = (key(1), key(2), key(50));
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        let kid = found_account_board(&mut k, "cas", &a, &abk, &[], ALICE, T0);
        let (ca, cb) = (signed_in(&a, ALICE), signed_in(&b, ALICE));
        assert_eq!(open_with(&mut k, ca, kid, None), None);
        assert_eq!(open_with(&mut k, cb, kid, Some(&abk)), None);
        let get = |k: &mut Keeper, c| reply(k, c, ToKeeper::CardGet { keep: kid }, T0);
        let card = |rev, card: &[u8]| FromKeeper::Card { keep: kid, rev, card: card.to_vec() };

        assert_eq!(get(&mut k, ca), card(0, b""));
        let before = k.storage_status().stored_bytes;
        assert_eq!(card_put(&mut k, ca, kid, 0, 5, b"first"), (REASON_OK, 5));
        assert!(k.storage_status().stored_bytes > before);
        assert_eq!(card_put(&mut k, cb, kid, 0, 5, b"second"), (REASON_STALE_REV, 5));
        assert_eq!(get(&mut k, cb), card(5, b"first"));
        assert_eq!(card_put(&mut k, cb, kid, 5, 5, b"title"), (REASON_OK, 5));
        assert_eq!(card_put(&mut k, ca, kid, 5, 4, b"older"), (REASON_STALE_REV, 5));
        let max = ref_keep::account::MAX_CARD_BYTES;
        assert_eq!(card_put(&mut k, ca, kid, 5, 6, &vec![1; max + 1]), (REASON_OVER_LIMIT, 0));
        assert_eq!(card_put(&mut k, ca, kid, 5, 6, &vec![1; max]), (REASON_OK, 6));

        // Deleting keeps the revision, also across a restart.
        assert_eq!(card_put(&mut k, ca, kid, 6, 6, b""), (REASON_OK, 6));
        assert_eq!(card_put(&mut k, ca, kid, 0, 7, b"x"), (REASON_STALE_REV, 6));
        assert_eq!(card_put(&mut k, ca, kid, 6, 7, b"kept"), (REASON_OK, 7));
        drop(k);
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        assert_eq!(open_with(&mut k, ca, kid, None), None);
        assert_eq!(get(&mut k, ca), card(7, b"kept"));

        // Off and `rm` remove the card.
        let file = BoardStore::board_dir(dir.path(), &kid).join("card.bin");
        assert!(file.exists());
        turn_off(&mut k, "cas", &a, &[0x5A; 32], None, T0);
        assert!(!file.exists());
        assert_eq!(get(&mut k, ca), FromKeeper::CardAck { keep: kid, why: REASON_TURNED_OFF, rev: 0 });
        k.remove_board(&kid).unwrap();
        assert_eq!(card_put(&mut k, ca, kid, 0, 1, b"x"), (REASON_NOT_KEPT, 0));
        let kid = found_account_board(&mut k, "cas", &a, &abk, &[], ALICE, T0);
        assert_eq!(open_with(&mut k, ca, kid, None), None);
        assert_eq!(card_put(&mut k, ca, kid, 0, 1, b"x"), (REASON_OK, 1));
    }

    #[test]
    fn card_is_only_for_owner_devices_of_the_account() {
        let dir = tempdir().unwrap();
        let (a, manager, guest, abk) = (key(1), key(3), key(4), key(50));
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        let kid = found_account_board(&mut k, "who", &a, &abk, &[&manager], ALICE, T0);
        let owner = signed_in(&a, ALICE);
        assert_eq!(card_put(&mut k, owner, kid, 0, 1, b"c"), (REASON_NOT_ALLOWED, 0), "not open");
        assert_eq!(open_with(&mut k, owner, kid, None), None);
        assert_eq!(card_put(&mut k, owner, kid, 0, 1, b"c"), (REASON_OK, 1));

        assert_eq!(open_with(&mut k, signed_in(&manager, ALICE), kid, None), None);
        assert_eq!(open_with(&mut k, signed_in(&guest, ALICE), kid, Some(&account_test_link("who"))), None);
        for (name, caller, why) in [
            ("owner device, no account", caller_node(&a), REASON_SIGN_IN_NEEDED),
            ("owner device, another account", signed_in(&a, BOB), REASON_NOT_ALLOWED),
            ("manager device", signed_in(&manager, ALICE), REASON_NOT_ALLOWED),
            ("link session", signed_in(&guest, ALICE), REASON_NOT_ALLOWED),
        ] {
            assert_eq!(card_put(&mut k, caller, kid, 1, 2, b"d"), (why, 0), "{name}");
            let got = reply(&mut k, caller, ToKeeper::CardGet { keep: kid }, T0);
            assert_eq!(got, FromKeeper::CardAck { keep: kid, why, rev: 0 }, "{name}");
        }

        // A listed device that is not an owner yet reaches the card with the account proof and keeps its rights.
        let listed = signed_in(&manager, ALICE);
        assert_eq!(open_with(&mut k, listed, kid, Some(&abk)), None);
        assert_eq!(card_put(&mut k, listed, kid, 1, 2, b"d"), (REASON_OK, 2));
        let entry = make_update(&kid, 1, &[0x5A; 32], &manager, b"u");
        assert!(matches!(reply(&mut k, listed, ToKeeper::Append { keep: kid, tag: 1, entry }, T0), FromKeeper::Ack { .. }));
    }

    /// All frames of a `Mine`: the rows, the number of frames, and the counts.
    fn mine(k: &mut Keeper, caller: Caller, now: u64) -> (Vec<CardRow>, usize, (u32, u32, u32)) {
        let out = k.handle(caller, ToKeeper::Mine, now);
        let (mut rows, mut counts) = (Vec::new(), None);
        for (i, (target, msg)) in out.iter().enumerate() {
            let bytes = ref_keep::wire::encode(msg).unwrap().len();
            assert!(bytes <= k.limits().max_control_frame() as usize, "frame of {bytes} bytes");
            let FromKeeper::Mine { cards, more, active, off, limit } = msg else { panic!("unexpected {msg:?}") };
            assert_eq!((*target, *more), (Target::Caller, i + 1 < out.len()));
            assert!(counts.replace((*active, *off, *limit)).is_none_or(|c| c == (*active, *off, *limit)));
            rows.extend(cards.iter().cloned());
        }
        (rows, out.len(), counts.unwrap())
    }

    #[test]
    fn mine_lists_the_accounts_cards_and_counts() {
        let dir = tempdir().unwrap();
        let (a, b, bob, abk) = (key(1), key(2), key(5), key(50));
        // A small control-frame limit, so the split is checked against it.
        let limits = Limits { max_snapshot_bytes: 4096, max_record_bytes: 64 * 1024, ..account_limits() };
        let mut k = Keeper::open(dir.path(), [99; 32], limits, T0).unwrap();
        let refused = |why| FromKeeper::CardAck { keep: [0; 16], why, rev: 0 };
        assert_eq!(reply(&mut k, caller_node(&a), ToKeeper::Mine, T0), refused(REASON_SIGN_IN_NEEDED));
        assert_eq!(mine(&mut k, signed_in(&b, ALICE), T0), (vec![], 1, (0, 0, 20)));

        found_account_board(&mut k, "bobs", &bob, &abk, &[], BOB, T0);
        let max = ref_keep::account::MAX_CARD_BYTES;
        let mut want = Vec::new();
        for i in 0..20u8 {
            let kid = found_account_board(&mut k, &format!("m{i}"), &a, &abk, &[], ALICE, T0);
            assert_eq!(open_with(&mut k, signed_in(&a, ALICE), kid, None), None);
            if i > 0 {
                assert_eq!(card_put(&mut k, signed_in(&a, ALICE), kid, 0, 3, &vec![i; max]), (REASON_OK, 3));
                want.push(CardRow { keep: kid, rev: 3, card: vec![i; max] });
            }
        }
        want.sort_by_key(|r| r.keep);
        let (rows, frames, counts) = mine(&mut k, signed_in(&b, ALICE), T0);
        assert_eq!(rows, want);
        assert!(frames > 1);
        assert_eq!(counts, (20, 0, 20));

        // The counts say why founding is refused: 20 active, then 20 turned off.
        let found_one_more = |k: &mut Keeper| {
            let (kid, record) = account_record("more", &a, &a, &abk, 1, &[&a], &[]);
            let snapshot = Some(make_snap(&kid, 1, 0, &[0x5A; 32], &a, b"s"));
            reply(k, signed_in(&a, ALICE), ToKeeper::Put { keep: kid, tag: 1, record, snapshot }, T0)
        };
        assert_eq!(found_one_more(&mut k), FromKeeper::Nack { tag: 1, why: REASON_OVER_LIMIT });
        for i in 0..20 {
            turn_off(&mut k, &format!("m{i}"), &a, &[0x5A; 32], None, T0);
        }
        assert_eq!(mine(&mut k, signed_in(&b, ALICE), T0), (vec![], 1, (0, 20, 20)));
        assert_eq!(found_one_more(&mut k), FromKeeper::Nack { tag: 1, why: REASON_OVER_LIMIT });
    }

    #[test]
    fn mine_has_its_own_budget_and_cards_keep_the_append_limit() {
        let dir = tempdir().unwrap();
        let (a, abk) = (key(1), key(50));
        let limits = Limits { append_burst: 4, append_rate_per_sec: 1, ..account_limits() };
        let mut k = Keeper::open(dir.path(), [99; 32], limits, T0).unwrap();
        let kid = found_account_board(&mut k, "rate", &a, &abk, &[], ALICE, T0);
        let caller = signed_in(&a, ALICE);
        assert_eq!(open_with(&mut k, caller, kid, None), None);
        assert_eq!(card_put(&mut k, caller, kid, 0, 1, b"c"), (REASON_OK, 1));
        // Listing does not use the append tokens, so cards are still written after the list limit.
        for _ in 0..MINE_PER_MINUTE {
            mine(&mut k, caller, T0);
        }
        let refused = FromKeeper::CardAck { keep: [0; 16], why: REASON_RATE_LIMITED, rev: 0 };
        assert_eq!(reply(&mut k, caller, ToKeeper::Mine, T0), refused);
        assert_eq!(card_put(&mut k, caller, kid, 1, 2, b"d"), (REASON_OK, 2));
        mine(&mut k, caller, T0 + 60_000);
    }

    #[test]
    fn mine_keeps_the_accounts_boards_from_the_idle_clean_up() {
        let dir = tempdir().unwrap();
        let (a, b, bob, abk) = (key(1), key(2), key(5), key(50));
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0).unwrap();
        let used = found_account_board(&mut k, "used", &a, &abk, &[], ALICE, T0);
        let idle = found_account_board(&mut k, "idle", &bob, &abk, &[], BOB, T0);
        let last_use = |k: &Keeper| k.board(&used).unwrap().meta().last_signer_open_ms;

        mine(&mut k, signed_in(&b, ALICE), T0 + DAY - 1);
        assert_eq!(last_use(&k), T0, "at most once a day");
        mine(&mut k, signed_in(&b, ALICE), T0 + 100 * DAY);
        assert_eq!(last_use(&k), T0 + 100 * DAY);
        // The new time survives a restart.
        k.flush().unwrap();
        drop(k);
        let mut k = Keeper::open(dir.path(), [99; 32], account_limits(), T0 + 180 * DAY).unwrap();
        assert_eq!(k.purge_expired(T0 + 180 * DAY).unwrap(), 1);
        assert!(k.board(&used).is_some() && k.board(&idle).is_none());
    }
}
