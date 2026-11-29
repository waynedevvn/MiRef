//! Single kept board state machine (spec §6.2, §7, §8.3, §8.4, §9, §10).

use crate::blobs::BlobBackend;
use crate::limits::{AccountsMode, Limits, RateLimiter};
use crate::store::{BoardMeta, BoardStore};
use anyhow::Result;
use ref_keep::entry::{Entry, KIND_SNAPSHOT, KIND_UPDATE, verify_entry};
use ref_keep::record::{Acl, Head, SignedKeep, verify, verify_head_next};
use ref_keep::wire::{
    FromKeeper, LinkProof, REASON_BAD_REQUEST, REASON_BAD_SIGNATURE, REASON_LINK_EXPIRED,
    REASON_NO_WRITE, REASON_NOT_ALLOWED, REASON_OVER_LIMIT, REASON_RATE_LIMITED,
    REASON_STALE_EPOCH, REASON_STALE_REV, REASON_TURNED_OFF, State, ToKeeper, verify_link_proof,
};
use ref_keep::PROTOCOL_VERSION;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const BLOB_LIST_CHUNK: usize = 1024;

/// Authenticated caller identity on a control or blob request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    /// QUIC TLS Ed25519 peer public key.
    pub node: [u8; 32],
    /// Verified link public key when the caller opened via a `LinkProof`, else `None`.
    pub link: Option<[u8; 32]>,
    /// Verified Google account pseudonym for this connection (`None` if not signed in).
    pub account: Option<[u8; 16]>,
}

/// Destination for a `FromKeeper` response emitted by [`Board::handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Caller,
    Others,
    Node([u8; 32]),
}

/// Effective rights of an open subscriber after passing auth and link-expiry checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerRight {
    /// Key that signs entries (`node` key or `link` key).
    pub key: [u8; 32],
    pub write: bool,
    pub is_link: bool,
}

#[derive(Clone, Copy, Debug)]
struct Subscriber {
    link: Option<[u8; 32]>,
}

/// In-memory handle for one kept board, backed by [`BoardStore`] and [`BlobBackend`].
pub struct Board {
    keep_id: [u8; 16],
    keeper_node: [u8; 32],
    store: BoardStore,
    record: SignedKeep,
    head: Head,
    acl: Acl,
    state: State,
    subscribers: HashMap<[u8; 32], Subscriber>,
    /// Nodes whose link session expired; refused with `REASON_LINK_EXPIRED` until they open again.
    expired: HashSet<[u8; 32]>,
    limits: Arc<Limits>,
    rate_limiter: Arc<Mutex<RateLimiter>>,
    blobs: Arc<dyn BlobBackend>,
}

impl Board {
    pub(crate) fn new(
        keep_id: [u8; 16],
        keeper_node: [u8; 32],
        store: BoardStore,
        record: SignedKeep,
        head: Head,
        acl: Acl,
        blob_bytes: u64,
        limits: Arc<Limits>,
        rate_limiter: Arc<Mutex<RateLimiter>>,
        blobs: Arc<dyn BlobBackend>,
    ) -> Self {
        let meta = store.meta();
        let state = State {
            rev: meta.rev,
            epoch: meta.epoch,
            snap_seq: meta.snap_seq,
            head_seq: meta.head_seq,
            log_bytes: store.log_bytes(),
            blob_bytes,
        };
        Self {
            keep_id,
            keeper_node,
            store,
            record,
            head,
            acl,
            state,
            subscribers: HashMap::new(),
            expired: HashSet::new(),
            limits,
            rate_limiter,
            blobs,
        }
    }

    pub fn keep_id(&self) -> [u8; 16] {
        self.keep_id
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn head(&self) -> &Head {
        &self.head
    }

    pub fn acl(&self) -> &Acl {
        &self.acl
    }

    pub fn record(&self) -> &SignedKeep {
        &self.record
    }

    pub fn meta(&self) -> &BoardMeta {
        self.store.meta()
    }

    pub fn is_off(&self) -> bool {
        self.head.off
    }

    pub fn is_subscribed(&self, node: &[u8; 32]) -> bool {
        self.subscribers.contains_key(node)
    }

    pub fn subscribers(&self) -> Vec<[u8; 32]> {
        self.subscribers.keys().copied().collect()
    }

    /// Binds a closed-test board (no account yet) to the account of a signed-in owner that has it
    /// open as itself (spec §14.4). Called on Open and when Account arrives after Open.
    pub fn try_bind_account(&mut self, node: &[u8; 32], account: [u8; 16]) {
        if self.limits.accounts == AccountsMode::Required
            && self.store.meta().account.is_none()
            && self.subscribers.get(node).is_some_and(|s| s.link.is_none())
            && self.head.owners.contains(node)
        {
            let _ = self.store.set_account(account);
        }
    }

    pub fn unsubscribe(&mut self, node: &[u8; 32]) {
        self.subscribers.remove(node);
        self.expired.remove(node);
    }

    /// Total stored bytes on disk for this board (document files + blobs).
    pub fn stored_bytes(&self) -> u64 {
        self.store.doc_disk_bytes().saturating_add(self.state.blob_bytes)
    }

    pub(crate) fn update_blob_bytes(&mut self, blob_bytes: u64) {
        self.state.blob_bytes = blob_bytes;
    }

    pub(crate) fn record_traffic(&mut self, bytes: u64) {
        self.store.add_board_traffic(bytes);
    }

    /// Write in-memory counters to `meta.json`.
    pub(crate) fn flush(&mut self) -> Result<()> {
        self.store.flush_meta()
    }

    /// False once `miref-keeper rm` removed the board folder under a running keeper.
    pub(crate) fn exists_on_disk(&self) -> bool {
        self.store.exists_on_disk()
    }

    fn rate_allows(&self, node: [u8; 32], now_ms: u64) -> bool {
        self.rate_limiter.lock().expect("rate limiter mutex poisoned").allow(node, now_ms)
    }

    fn expire(&mut self, node: &[u8; 32]) {
        self.subscribers.remove(node);
        self.expired.insert(*node);
    }

    /// Build a `FromKeeper::Blobs` push when a blob upload/replacement commits.
    pub(crate) fn blob_arrival_events(
        &self,
        id: [u8; 16],
        hash: &[u8; 32],
    ) -> Vec<(Target, FromKeeper)> {
        if !self.has_listeners() {
            return Vec::new();
        }
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&hash[..8]);
        vec![(
            Target::Others,
            FromKeeper::Blobs {
                keep: self.keep_id,
                ids: vec![(id, prefix)],
                more: false,
            },
        )]
    }

    /// Check that `caller` is currently subscribed, still listed in the ACL, and
    /// (for link callers) that the link has not expired at `now_ms`.
    /// Removes the subscriber on expiry or removal.
    pub fn check_subscriber(&mut self, caller: &Caller, now_ms: u64) -> std::result::Result<CallerRight, u8> {
        let Some(sub) = self.subscribers.get(&caller.node).copied() else {
            if self.expired.contains(&caller.node) {
                return Err(REASON_LINK_EXPIRED);
            }
            return Err(REASON_NOT_ALLOWED);
        };
        match sub.link {
            None => match self.acl.node(&caller.node) {
                Some(n) => Ok(CallerRight { key: n.key, write: n.write, is_link: false }),
                None => {
                    self.subscribers.remove(&caller.node);
                    Err(REASON_NOT_ALLOWED)
                }
            },
            Some(link_key) => match self.acl.link(&link_key) {
                Some(l) => {
                    if l.expires_ms.is_some_and(|exp| now_ms >= exp) {
                        self.expire(&caller.node);
                        return Err(REASON_LINK_EXPIRED);
                    }
                    Ok(CallerRight { key: l.key, write: l.write, is_link: true })
                }
                None => {
                    self.subscribers.remove(&caller.node);
                    Err(REASON_NOT_ALLOWED)
                }
            },
        }
    }

    /// Handle one control-stream message for this board (spec §7, §9).
    pub fn handle(&mut self, caller: Caller, msg: ToKeeper, now_ms: u64) -> Vec<(Target, FromKeeper)> {
        match msg {
            ToKeeper::Hello { .. } => vec![(
                Target::Caller,
                FromKeeper::Hello {
                    v: PROTOCOL_VERSION,
                    caps: Vec::new(),
                    limits: self.limits.to_wire(),
                },
            )],
            ToKeeper::Account { .. } => vec![(
                Target::Caller,
                FromKeeper::Account { ok: false, why: REASON_NOT_ALLOWED },
            )],
            ToKeeper::Close { .. } => {
                self.unsubscribe(&caller.node);
                Vec::new()
            }
            ToKeeper::Open { keep, proof, after } => self.handle_open(caller, keep, proof, after, now_ms),
            ToKeeper::Heads { keep, from_rev } => self.handle_heads(caller, keep, from_rev, now_ms),
            ToKeeper::Blobs { keep } => self.handle_blobs(caller, keep, now_ms),
            ToKeeper::Append { keep, tag, entry } => self.handle_append(caller, keep, tag, entry, now_ms),
            ToKeeper::Compact { keep, tag, entry } => self.handle_compact(caller, keep, tag, entry, now_ms),
            ToKeeper::Put { keep, tag, record, snapshot } => {
                self.handle_put(caller, keep, tag, record, snapshot, now_ms)
            }
        }
    }

    /// Any open session at all. Pushes go to `Target::Others`; the server also delivers them to
    /// the caller node's other connections, so one node with two connections still gets them.
    fn has_listeners(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Check if a link caller's session expired, on a request that doesn't require Open.
    /// Stays true for that node until it opens again.
    fn check_if_subscribed_link_expired(&mut self, node: &[u8; 32], now_ms: u64) -> bool {
        if self.expired.contains(node) {
            return true;
        }
        if let Some(Subscriber { link: Some(link_key) }) = self.subscribers.get(node).copied() {
            if let Some(l) = self.acl.link(&link_key) {
                if l.expires_ms.is_some_and(|exp| now_ms >= exp) {
                    self.expire(node);
                    return true;
                }
            }
        }
        false
    }

    fn handle_open(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        proof: Option<LinkProof>,
        after: u64,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })];
        }
        if self.head.off {
            self.subscribers.remove(&caller.node);
            return vec![
                (Target::Caller, FromKeeper::Record { keep, record: self.record.clone() }),
                (Target::Caller, FromKeeper::Refused { keep, why: REASON_TURNED_OFF }),
            ];
        }

        // A listed node with write rights opens as itself. Otherwise a valid link proof is used
        // when the node is not listed or the link grants write (a viewer device holding an edit
        // link). A failed proof falls back to the node entry. A refused Open never drops a
        // session the node already has (it may be another connection's).
        let node_entry = self.acl.node(&caller.node).map(|n| n.write);
        let node_writes = node_entry == Some(true);
        let link_res: Option<std::result::Result<([u8; 32], bool), u8>> = match proof {
            Some(p) if !node_writes => Some(self.check_link_proof(&p, &caller.node, now_ms)),
            _ => None,
        };
        let effective_link = match (node_entry, link_res) {
            (Some(_), Some(Ok((key, true)))) => Some(key),
            (Some(_), _) => None,
            (None, Some(Ok((key, _)))) => Some(key),
            (None, Some(Err(why))) => return vec![(Target::Caller, FromKeeper::Refused { keep, why })],
            (None, None) => return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_NOT_ALLOWED })],
        };

        self.subscribers.insert(caller.node, Subscriber { link: effective_link });
        self.expired.remove(&caller.node);
        let is_signer = effective_link.is_none() && self.head.signers.contains(&caller.node);
        self.store.update_use(now_ms, is_signer);
        if let Some(acct) = caller.account {
            self.try_bind_account(&caller.node, acct);
        }

        let mut out = Vec::new();
        out.push((
            Target::Caller,
            FromKeeper::Opened {
                keep,
                record: self.record.clone(),
                state: self.state,
            },
        ));

        // Catch-up (spec §8.3):
        // Send snapshot + tail after snap_seq when first open (after == 0) or after < snap_seq;
        // otherwise send only entries after `after`.
        if after == 0 || after < self.state.snap_seq {
            if let Ok(Some(snap)) = self.store.read_snapshot() {
                out.push((
                    Target::Caller,
                    FromKeeper::Entry { keep, seq: self.state.snap_seq, entry: snap },
                ));
            }
            if let Ok(tail) = self.store.read_entries_after(self.state.snap_seq) {
                for (seq, entry) in tail {
                    out.push((Target::Caller, FromKeeper::Entry { keep, seq, entry }));
                }
            }
        } else if let Ok(tail) = self.store.read_entries_after(after) {
            for (seq, entry) in tail {
                out.push((Target::Caller, FromKeeper::Entry { keep, seq, entry }));
            }
        }

        out
    }

    /// Verify a link proof for `node`; returns the link key and its write right.
    fn check_link_proof(
        &self,
        proof: &LinkProof,
        node: &[u8; 32],
        now_ms: u64,
    ) -> std::result::Result<([u8; 32], bool), u8> {
        if verify_link_proof(proof, &self.keep_id, node, &self.keeper_node).is_err() {
            return Err(REASON_NOT_ALLOWED);
        }
        let l = self.acl.link(&proof.key).ok_or(REASON_NOT_ALLOWED)?;
        if l.expires_ms.is_some_and(|exp| now_ms >= exp) {
            return Err(REASON_LINK_EXPIRED);
        }
        Ok((l.key, l.write))
    }

    fn handle_heads(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        from_rev: u64,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })];
        }
        if self.check_if_subscribed_link_expired(&caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_LINK_EXPIRED })];
        }
        // Heads needs no Open (chain walk), so it shares the per-node rate limit.
        if !self.rate_allows(caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_RATE_LIMITED })];
        }
        let heads = self.store.read_heads_from(from_rev).unwrap_or_default();
        vec![(Target::Caller, FromKeeper::Heads { keep, heads })]
    }

    fn handle_blobs(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })];
        }
        if self.head.off {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_TURNED_OFF })];
        }
        if let Err(why) = self.check_subscriber(&caller, now_ms) {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why })];
        }
        let ids = self.blobs.list(&self.keep_id).unwrap_or_default();
        if ids.is_empty() {
            return vec![(Target::Caller, FromKeeper::Blobs { keep, ids, more: false })];
        }
        let chunks: Vec<_> = ids.chunks(BLOB_LIST_CHUNK).collect();
        let last = chunks.len() - 1;
        chunks
            .into_iter()
            .enumerate()
            .map(|(i, slice)| {
                (
                    Target::Caller,
                    FromKeeper::Blobs { keep, ids: slice.to_vec(), more: i < last },
                )
            })
            .collect()
    }

    fn handle_append(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        tag: u32,
        entry: Entry,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if self.head.off {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_TURNED_OFF })];
        }
        let right = match self.check_subscriber(&caller, now_ms) {
            Ok(r) => r,
            Err(why) => return vec![(Target::Caller, FromKeeper::Nack { tag, why })],
        };
        if !right.write {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
        }
        if entry.author != right.key {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        if entry.kind != KIND_UPDATE {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if entry.epoch != self.head.epoch {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
        }
        if entry.ct.len() as u64 > self.limits.max_entry_bytes {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        if !self.rate_allows(caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_RATE_LIMITED })];
        }
        let est_entry_bytes = ref_keep::wire::encode(&entry).map(|v| v.len() as u64 + 16).unwrap_or(0);
        if self.state.log_bytes.saturating_add(est_entry_bytes) > self.limits.max_log_bytes {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        if verify_entry(&self.keep_id, &entry).is_err() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
        }

        let seq = self.state.head_seq.saturating_add(1);
        let new_log_bytes = match self.store.append_batch(&[(seq, entry.clone())], now_ms) {
            Ok(b) => b,
            Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
        };
        self.state.head_seq = seq;
        self.state.log_bytes = new_log_bytes;

        let mut out = vec![(Target::Caller, FromKeeper::Ack { tag, seq, state: self.state })];
        if self.has_listeners() {
            out.push((Target::Others, FromKeeper::Entry { keep, seq, entry }));
        }
        out
    }

    fn handle_compact(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        tag: u32,
        entry: Entry,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if self.head.off {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_TURNED_OFF })];
        }
        let right = match self.check_subscriber(&caller, now_ms) {
            Ok(r) => r,
            Err(why) => return vec![(Target::Caller, FromKeeper::Nack { tag, why })],
        };
        if !right.write {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
        }
        if entry.author != right.key {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        if entry.kind != KIND_SNAPSHOT {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if entry.epoch != self.head.epoch {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
        }
        if entry.covers < self.state.snap_seq || entry.covers > self.state.head_seq {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if entry.ct.len() as u64 > self.limits.max_snapshot_bytes {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        if !self.rate_allows(caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_RATE_LIMITED })];
        }
        if verify_entry(&self.keep_id, &entry).is_err() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
        }

        let covers = entry.covers;
        let new_log_bytes = match self.store.compact(covers, &entry, now_ms) {
            Ok(b) => b,
            Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
        };
        self.state.snap_seq = covers;
        self.state.log_bytes = new_log_bytes;
        vec![(Target::Caller, FromKeeper::Ack { tag, seq: covers, state: self.state })]
    }

    fn handle_put(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        tag: u32,
        record: SignedKeep,
        snapshot: Option<Entry>,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        if keep != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if self.head.off {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_TURNED_OFF })];
        }
        if self.check_if_subscribed_link_expired(&caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_LINK_EXPIRED })];
        }
        let record_bytes = record.head.len().saturating_add(record.acl.len()).saturating_add(64);
        if record_bytes > self.limits.max_record_bytes as usize {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }
        if !self.rate_allows(caller.node, now_ms) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_RATE_LIMITED })];
        }

        let (new_head, new_acl) = match verify(&record) {
            Ok(v) => v,
            Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })],
        };
        if new_head.keep_id != self.keep_id {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if Some(new_head.rev) != self.head.rev.checked_add(1) {
            let mut out = vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_REV })];
            // The current record lets the caller catch up (spec 9); only to a caller that opened the board.
            if self.subscribers.contains_key(&caller.node) {
                out.push((Target::Caller, FromKeeper::Record { keep, record: self.record.clone() }));
            }
            return out;
        }
        if !self.head.signers.contains(&new_head.signer) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        if verify_head_next(&self.head, &new_head).is_err() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }

        // Case 1: turning keeping off (deletes snapshot, logs, and blobs; retains record).
        if new_head.off {
            if self.store.commit_off(&record, &new_head, now_ms).is_err() {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }
            let _ = self.blobs.remove_all(&self.keep_id);

            self.record = record.clone();
            self.head = new_head;
            self.acl = new_acl;
            self.state.rev = self.head.rev;
            self.state.epoch = self.head.epoch;
            self.state.log_bytes = 0;
            self.state.blob_bytes = 0;

            let others: Vec<[u8; 32]> = self
                .subscribers
                .keys()
                .copied()
                .filter(|n| n != &caller.node)
                .collect();
            self.subscribers.clear();

            let mut out = vec![(
                Target::Caller,
                FromKeeper::Ack { tag, seq: self.state.head_seq, state: self.state },
            )];
            for node in others {
                out.push((Target::Node(node), FromKeeper::Record { keep, record: record.clone() }));
                out.push((Target::Node(node), FromKeeper::Refused { keep, why: REASON_TURNED_OFF }));
            }
            return out;
        }

        // heads.log keeps every record for chain walks; cap it like the entry log
        // (turning keeping off above stays possible).
        if self.store.heads_log_bytes().saturating_add(record_bytes as u64 + 16) > self.limits.max_log_bytes {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
        }

        // Case 2: epoch-raising re-seal (spec §9 step 5).
        if new_head.epoch > self.head.epoch {
            let Some(snap) = snapshot else {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            };
            if snap.kind != KIND_SNAPSHOT {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }
            if snap.epoch != new_head.epoch {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
            }
            if snap.covers > self.state.head_seq {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }
            if snap.ct.len() as u64 > self.limits.max_snapshot_bytes {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
            }
            if !new_acl.node(&snap.author).is_some_and(|n| n.write) {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
            }
            if verify_entry(&self.keep_id, &snap).is_err() {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
            }

            if self.store.commit_reseal(&record, &new_head, &snap, now_ms).is_err() {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }

            self.record = record.clone();
            self.head = new_head;
            self.acl = new_acl;
            self.state.rev = self.head.rev;
            self.state.epoch = self.head.epoch;
            self.state.snap_seq = self.state.head_seq;
            self.state.log_bytes = 0;

            return self.finalize_record_update(keep, tag, record, now_ms);
        }

        // Case 3: same-epoch record update.
        if snapshot.is_some() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if self.store.commit_same_epoch_record(&record, &new_head, now_ms).is_err() {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }

        self.record = record.clone();
        self.head = new_head;
        self.acl = new_acl;
        self.state.rev = self.head.rev;

        self.finalize_record_update(keep, tag, record, now_ms)
    }

    fn finalize_record_update(
        &mut self,
        keep: [u8; 16],
        tag: u32,
        record: SignedKeep,
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        let mut evicted: Vec<([u8; 32], u8)> = Vec::new();
        self.subscribers.retain(|node, sub| match sub.link {
            None => {
                if self.acl.node(node).is_some() {
                    true
                } else {
                    evicted.push((*node, REASON_NOT_ALLOWED));
                    false
                }
            }
            Some(link_key) => match self.acl.link(&link_key) {
                Some(l) if !l.expires_ms.is_some_and(|exp| now_ms >= exp) => true,
                Some(_) => {
                    evicted.push((*node, REASON_LINK_EXPIRED));
                    false
                }
                None => {
                    evicted.push((*node, REASON_NOT_ALLOWED));
                    false
                }
            },
        });
        evicted.sort_unstable_by_key(|(n, _)| *n);

        let mut out = vec![(
            Target::Caller,
            FromKeeper::Ack { tag, seq: self.state.head_seq, state: self.state },
        )];
        for (node, why) in evicted {
            out.push((Target::Node(node), FromKeeper::Refused { keep, why }));
        }
        if self.has_listeners() {
            out.push((Target::Others, FromKeeper::Record { keep, record }));
        }
        out
    }
}
