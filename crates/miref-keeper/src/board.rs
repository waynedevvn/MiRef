//! Single kept board state machine (spec §6.2, §7, §8.3, §8.4, §9, §10).

use crate::blobs::BlobBackend;
use crate::limits::{AccountsMode, Limits, RateLimiter};
use crate::store::{BoardMeta, BoardStore};
use anyhow::Result;
use ref_keep::account::{MAX_CARD_BYTES, cap_account};
use ref_keep::entry::{Entry, KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE, verify_entry};
use ref_keep::record::{Acl, Head, SignedKeep, verify, verify_head_next};
use ref_keep::wire::{
    CardRow, FromKeeper, LinkProof, REASON_BAD_REQUEST, REASON_BAD_SIGNATURE, REASON_BUSY, REASON_LINK_EXPIRED,
    REASON_NO_WRITE, REASON_NOT_ALLOWED, REASON_OK, REASON_OVER_LIMIT, REASON_RATE_LIMITED,
    REASON_SIGN_IN_NEEDED, REASON_STALE_EPOCH, REASON_STALE_REV, REASON_TURNED_OFF, State, ToKeeper, verify_link_proof,
};
use ref_keep::PROTOCOL_VERSION;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const BLOB_LIST_CHUNK: usize = 1024;

fn scope_rank(write: bool, comment: bool) -> u8 {
    if write {
        2
    } else if comment {
        1
    } else {
        0
    }
}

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
    /// Every connection of the account that sent the add-device cap, except those of `except`'s device.
    Account { account: [u8; 16], except: [u8; 32] },
}

/// Effective rights of an open subscriber after passing auth and link-expiry checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerRight {
    /// Key that signs entries (`node` key or `link` key).
    pub key: [u8; 32],
    pub write: bool,
    pub comment: bool,
    pub is_link: bool,
}

/// How an open session got in. Rights are looked up in the current ACL on every use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Session {
    /// As a listed device.
    Node,
    /// With a link proof for this link key.
    Link([u8; 32]),
    /// With a proof for the account entry's key: read-only, plus the rights of the device's own entry once it
    /// has one.
    Account([u8; 32]),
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
    subscribers: HashMap<[u8; 32], Session>,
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

    /// Rights of `node`'s `session` under the current ACL at `now_ms`, or why it has none any more.
    fn session_right(&self, node: &[u8; 32], session: Session, now_ms: u64) -> std::result::Result<CallerRight, u8> {
        let live = |exp: Option<u64>| if exp.is_some_and(|e| now_ms >= e) { Err(REASON_LINK_EXPIRED) } else { Ok(()) };
        match session {
            Session::Node => {
                let n = self.acl.node(node).ok_or(REASON_NOT_ALLOWED)?;
                live(n.expires_ms)?;
                Ok(CallerRight { key: n.key, write: n.write, comment: n.comment, is_link: false })
            }
            Session::Link(key) => {
                let l = self.acl.link(&key).ok_or(REASON_NOT_ALLOWED)?;
                live(l.expires_ms)?;
                Ok(CallerRight { key: l.key, write: l.write, comment: l.comment, is_link: true })
            }
            Session::Account(key) => self.session_right(node, Session::Node, now_ms).or_else(|_| {
                if self.is_account_key(&key) {
                    Ok(CallerRight { key, write: false, comment: false, is_link: false })
                } else {
                    Err(REASON_NOT_ALLOWED)
                }
            }),
        }
    }

    fn is_account_key(&self, key: &[u8; 32]) -> bool {
        self.acl.account.as_ref().is_some_and(|a| &a.key == key)
    }

    /// The connection is signed in to the account this board is bound to.
    fn check_account(&self, account: Option<[u8; 16]>) -> std::result::Result<(), u8> {
        match account {
            None => Err(REASON_SIGN_IN_NEEDED),
            Some(a) if self.store.meta().account == Some(a) => Ok(()),
            Some(_) => Err(REASON_NOT_ALLOWED),
        }
    }

    /// True when `node`'s session rests only on the account entry, and a connection signed in to `account`
    /// (or to none) may not use it.
    fn account_session_lost(&self, node: &[u8; 32], account: Option<[u8; 16]>, now_ms: u64) -> bool {
        matches!(self.subscribers.get(node), Some(Session::Account(_)))
            && self.session_right(node, Session::Node, now_ms).is_err()
            && self.check_account(account).is_err()
    }

    /// A connection of `node` is now signed in to `account` (or to none). A session opened with the proof of
    /// another account goes on as the device's own entry; true when it has none and the session must end.
    pub(crate) fn account_changed(&mut self, node: &[u8; 32], account: Option<[u8; 16]>, now_ms: u64) -> bool {
        let lost = self.account_session_lost(node, account, now_ms);
        if !lost && self.check_account(account).is_err()
            && let Some(session @ Session::Account(_)) = self.subscribers.get_mut(node)
        {
            *session = Session::Node;
        }
        lost
    }

    fn is_subscriber_expired(&self, node: &[u8; 32], session: Session, now_ms: u64) -> bool {
        self.session_right(node, session, now_ms) == Err(REASON_LINK_EXPIRED)
    }

    /// Evict any subscribed node whose node entry or link has reached its expiry at `now_ms`.
    pub fn evict_expired(&mut self, now_ms: u64) -> Vec<[u8; 32]> {
        let mut expired: Vec<[u8; 32]> = self
            .subscribers
            .iter()
            .filter(|(node, sub)| self.is_subscriber_expired(node, **sub, now_ms))
            .map(|(node, _)| *node)
            .collect();
        expired.sort_unstable();
        for node in &expired {
            self.expire(node);
        }
        expired
    }

    /// Active (non-expired at `now_ms`) subscribers, evicting any expired sessions first.
    pub fn active_subscribers(&mut self, now_ms: u64) -> Vec<[u8; 32]> {
        self.evict_expired(now_ms);
        self.subscribers()
    }

    /// Binds a closed-test board (no account yet) to the account of a signed-in owner that has it
    /// open as itself (spec §14.4). Called on Open and when Account arrives after Open.
    pub fn try_bind_account(&mut self, node: &[u8; 32], account: [u8; 16]) {
        if self.limits.accounts == AccountsMode::Required
            && self.store.meta().account.is_none()
            && self.subscribers.get(node) == Some(&Session::Node)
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
        &mut self,
        id: [u8; 16],
        hash: &[u8; 32],
        now_ms: u64,
    ) -> Vec<(Target, FromKeeper)> {
        let expired = self.evict_expired(now_ms);
        let mut out: Vec<(Target, FromKeeper)> = expired
            .into_iter()
            .map(|node| (Target::Node(node), FromKeeper::Refused { keep: self.keep_id, why: REASON_LINK_EXPIRED }))
            .collect();
        if self.has_listeners() {
            let mut prefix = [0u8; 8];
            prefix.copy_from_slice(&hash[..8]);
            out.push((
                Target::Others,
                FromKeeper::Blobs {
                    keep: self.keep_id,
                    ids: vec![(id, prefix)],
                    more: false,
                },
            ));
        }
        out
    }

    /// Check that `caller` is currently subscribed, still listed in the ACL, and
    /// (for link callers) that the link has not expired at `now_ms`. A caller let in by the account entry must
    /// also still be signed in to the board's account on this connection.
    /// Removes the subscriber on expiry or removal.
    pub fn check_subscriber(&mut self, caller: &Caller, now_ms: u64) -> std::result::Result<CallerRight, u8> {
        let Some(session) = self.subscribers.get(&caller.node).copied() else {
            if self.expired.contains(&caller.node) {
                return Err(REASON_LINK_EXPIRED);
            }
            return Err(REASON_NOT_ALLOWED);
        };
        match self.session_right(&caller.node, session, now_ms) {
            Ok(_) if self.account_session_lost(&caller.node, caller.account, now_ms) => {
                Err(self.check_account(caller.account).err().unwrap_or(REASON_NOT_ALLOWED))
            }
            Ok(right) => Ok(right),
            Err(why) => {
                if why == REASON_LINK_EXPIRED {
                    self.expire(&caller.node);
                } else {
                    self.subscribers.remove(&caller.node);
                }
                Err(why)
            }
        }
    }

    /// Handle one control-stream message for this board (spec §7, §9).
    pub fn handle(&mut self, caller: Caller, msg: ToKeeper, now_ms: u64) -> Vec<(Target, FromKeeper)> {
        match msg {
            ToKeeper::Hello { .. } => vec![(
                Target::Caller,
                FromKeeper::Hello {
                    v: PROTOCOL_VERSION,
                    caps: vec![ref_keep::cap_keep_comments(), cap_account(), ref_keep::cap_device_add()],
                    limits: self.limits.to_wire(),
                },
            )],
            ToKeeper::Account { .. } | ToKeeper::AccountResume { .. } => vec![(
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
                self.handle_put(caller, keep, tag, record, snapshot, None, now_ms)
            }
            ToKeeper::PutV2 { keep, tag, record, snapshot, comment_snapshot } => {
                self.handle_put(caller, keep, tag, record, snapshot, comment_snapshot, now_ms)
            }
            ToKeeper::CardPut { base, rev, card, .. } => {
                let (why, rev) = match self.put_card(&caller, base, rev, card, now_ms) {
                    Ok(()) => (REASON_OK, rev),
                    Err(REASON_STALE_REV) => (REASON_STALE_REV, self.store.card_rev()),
                    Err(why) => (why, 0),
                };
                vec![(Target::Caller, FromKeeper::CardAck { keep: self.keep_id, why, rev })]
            }
            ToKeeper::CardGet { .. } => {
                let keep = self.keep_id;
                let reply = match self.get_card(&caller, now_ms) {
                    Ok((rev, card)) => FromKeeper::Card { keep, rev, card },
                    Err(why) => FromKeeper::CardAck { keep, why, rev: 0 },
                };
                vec![(Target::Caller, reply)]
            }
            // Not about one board: answered by `Keeper::handle`.
            ToKeeper::Mine
            | ToKeeper::KeyReg { .. }
            | ToKeeper::DeviceAsk { .. }
            | ToKeeper::DeviceAnswer { .. } => vec![(
                Target::Caller,
                FromKeeper::CardAck { keep: [0; 16], why: REASON_BAD_REQUEST, rev: 0 },
            )],
        }
    }

    /// Only the account's own devices reach the card: signed in to the board's account on this connection, with
    /// the board open as an owner device or with the account proof.
    fn check_card_caller(&mut self, caller: &Caller, now_ms: u64) -> std::result::Result<(), u8> {
        if self.head.off {
            return Err(REASON_TURNED_OFF);
        }
        self.check_subscriber(caller, now_ms)?;
        self.check_account(caller.account)?;
        let allowed = match self.subscribers.get(&caller.node) {
            Some(Session::Node) => self.head.owners.contains(&caller.node),
            Some(Session::Account(key)) => self.is_account_key(key) || self.head.owners.contains(&caller.node),
            Some(Session::Link(_)) | None => false,
        };
        if !allowed {
            return Err(REASON_NOT_ALLOWED);
        }
        if !self.rate_allows(caller.node, now_ms) {
            return Err(REASON_RATE_LIMITED);
        }
        Ok(())
    }

    /// Compare-and-swap: the first writer for a `base` wins, a later one is told the stored revision.
    fn put_card(&mut self, caller: &Caller, base: u64, rev: u64, card: Vec<u8>, now_ms: u64) -> std::result::Result<(), u8> {
        self.check_card_caller(caller, now_ms)?;
        if card.len() > MAX_CARD_BYTES {
            return Err(REASON_OVER_LIMIT);
        }
        if base != self.store.card_rev() || rev < base {
            return Err(REASON_STALE_REV);
        }
        self.store.write_card(rev, card).map_err(|_| REASON_BUSY)
    }

    fn get_card(&mut self, caller: &Caller, now_ms: u64) -> std::result::Result<(u64, Vec<u8>), u8> {
        self.check_card_caller(caller, now_ms)?;
        self.store.read_card().map_err(|_| REASON_BUSY)
    }

    /// The card for a list of the account's boards (`None` when there is none), counted as use of the board.
    pub(crate) fn list_card(&mut self, now_ms: u64) -> Option<CardRow> {
        self.store.note_account_use(now_ms);
        let (rev, card) = self.store.read_card().ok()?;
        (!card.is_empty()).then_some(CardRow { keep: self.keep_id, rev, card })
    }

    /// Any open session at all. Pushes go to `Target::Others`; the server also delivers them to
    /// the caller node's other connections, so one node with two connections still gets them.
    fn has_listeners(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Check if a subscriber's node or link session expired, on a request that doesn't require Open.
    /// Stays true for that node until it opens again.
    fn check_if_subscribed_link_expired(&mut self, node: &[u8; 32], now_ms: u64) -> bool {
        if self.expired.contains(node) {
            return true;
        }
        if let Some(sub) = self.subscribers.get(node).copied()
            && self.is_subscriber_expired(node, sub, now_ms)
        {
            self.expire(node);
            return true;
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

        // The account proof is tried first: it also gives a device that is already listed access to the card, and
        // the session keeps the rights of the device's own entry.
        // An active listed node with write rights opens as itself. Otherwise a valid link proof
        // is used when the node is not active or the link grants higher scope (e.g. a viewer
        // device holding a comment/edit link, or a commenter holding an edit link). A failed
        // proof falls back to an active node entry. A refused Open never drops an existing session.
        let node_right = self.session_right(&caller.node, Session::Node, now_ms);
        let node_rank = node_right.ok().map(|r| scope_rank(r.write, r.comment));
        let proved: Option<std::result::Result<(Session, u8), u8>> = match proof {
            Some(p) if self.is_account_key(&p.key) => {
                Some(self.check_account_proof(&p, &caller).map(|s| (s, u8::MAX)))
            }
            Some(p) if node_rank != Some(2) => Some(
                self.check_link_proof(&p, &caller.node, now_ms)
                    .map(|(key, write, comment)| (Session::Link(key), scope_rank(write, comment))),
            ),
            _ => None,
        };
        let session = match (node_rank, proved) {
            (Some(nr), Some(Ok((session, rank)))) if rank > nr => session,
            (Some(_), _) => Session::Node,
            (None, Some(Ok((session, _)))) => session,
            (None, Some(Err(why))) => return vec![(Target::Caller, FromKeeper::Refused { keep, why })],
            (None, None) => {
                let why = node_right.err().unwrap_or(REASON_NOT_ALLOWED);
                return vec![(Target::Caller, FromKeeper::Refused { keep, why })];
            }
        };

        // Assemble and validate the complete catch-up before subscribing or reporting Opened,
        // so a missing referenced snapshot or unreadable tail never advances the caller's cursor.
        let Ok(frames) = self.assemble_catchup(after) else {
            return vec![(Target::Caller, FromKeeper::Refused { keep, why: REASON_BAD_REQUEST })];
        };

        self.subscribers.insert(caller.node, session);
        self.expired.remove(&caller.node);
        let is_signer = match session {
            Session::Node => self.head.signers.contains(&caller.node),
            Session::Link(_) => false,
            Session::Account(_) => true,
        };
        self.store.update_use(now_ms, is_signer);
        if let Some(acct) = caller.account {
            self.try_bind_account(&caller.node, acct);
        }

        let mut out = Vec::with_capacity(1 + frames.len());
        out.push((
            Target::Caller,
            FromKeeper::Opened {
                keep,
                record: self.record.clone(),
                state: self.state,
            },
        ));
        for (seq, entry) in frames {
            out.push((Target::Caller, FromKeeper::Entry { keep, seq, entry }));
        }

        out
    }

    fn assemble_catchup(&self, after: u64) -> Result<Vec<(u64, Entry)>> {
        // Dual-stream catch-up (plan §2.4): select board (snap + kind-0 tail) and comments
        // (csnap + kind-2 tail) independently, then emit all frames sorted by ascending `seq`.
        let mut frames: Vec<(u64, Entry)> = Vec::new();
        let snap_seq = self.state.snap_seq;
        let mut board_tail_after = after;
        if after == 0 || after < snap_seq {
            let snap = self
                .store
                .read_snapshot()?
                .ok_or_else(|| anyhow::anyhow!("missing board snapshot at seq {snap_seq}"))?;
            board_tail_after = after.max(snap.covers);
            frames.push((snap_seq, snap));
        }
        let mut comment_tail_after = after;
        if let Some(csnap_seq) = self.store.meta().csnap_seq {
            if after == 0 || after < csnap_seq {
                let csnap = self
                    .store
                    .read_comment_snapshot()?
                    .ok_or_else(|| anyhow::anyhow!("missing comment snapshot at seq {csnap_seq}"))?;
                comment_tail_after = after.max(csnap.covers);
                frames.push((csnap_seq, csnap));
            }
        }
        let min_after = board_tail_after.min(comment_tail_after);
        for (seq, entry) in self.store.read_entries_after(min_after)? {
            let keep_entry = match entry.kind {
                KIND_UPDATE => seq > board_tail_after,
                KIND_COMMENT_UPDATE => seq > comment_tail_after,
                _ => false,
            };
            if keep_entry {
                frames.push((seq, entry));
            }
        }
        frames.sort_by_key(|(seq, _)| *seq);
        Ok(frames)
    }

    /// Verify a proof made with the account entry's key, on a connection signed in to the board's account.
    fn check_account_proof(&self, proof: &LinkProof, caller: &Caller) -> std::result::Result<Session, u8> {
        if verify_link_proof(proof, &self.keep_id, &caller.node, &self.keeper_node).is_err() {
            return Err(REASON_NOT_ALLOWED);
        }
        self.check_account(caller.account)?;
        Ok(Session::Account(proof.key))
    }

    /// Verify a link proof for `node`; returns the link key and its `(write, comment)` rights.
    fn check_link_proof(
        &self,
        proof: &LinkProof,
        node: &[u8; 32],
        now_ms: u64,
    ) -> std::result::Result<([u8; 32], bool, bool), u8> {
        if verify_link_proof(proof, &self.keep_id, node, &self.keeper_node).is_err() {
            return Err(REASON_NOT_ALLOWED);
        }
        let l = self.acl.link(&proof.key).ok_or(REASON_NOT_ALLOWED)?;
        if l.expires_ms.is_some_and(|exp| now_ms >= exp) {
            return Err(REASON_LINK_EXPIRED);
        }
        Ok((l.key, l.write, l.comment))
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
        let comment_kind = entry.kind == KIND_COMMENT_UPDATE;
        if !(if comment_kind { right.write || right.comment } else { right.write }) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
        }
        if entry.author != right.key {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        if !matches!(entry.kind, KIND_UPDATE | KIND_COMMENT_UPDATE) {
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

        let expired = self.evict_expired(now_ms);
        let mut out = vec![(Target::Caller, FromKeeper::Ack { tag, seq, state: self.state })];
        for node in expired {
            out.push((Target::Node(node), FromKeeper::Refused { keep, why: REASON_LINK_EXPIRED }));
        }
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
        let comment_kind = entry.kind == KIND_COMMENT_SNAPSHOT;
        if !(if comment_kind { right.write || right.comment } else { right.write }) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
        }
        if entry.author != right.key {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NOT_ALLOWED })];
        }
        if !matches!(entry.kind, KIND_SNAPSHOT | KIND_COMMENT_SNAPSHOT) {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
        }
        if entry.epoch != self.head.epoch {
            return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
        }
        let min_covers = if comment_kind {
            self.store.meta().csnap_seq.unwrap_or(0)
        } else {
            self.state.snap_seq
        };
        if entry.covers < min_covers || entry.covers > self.state.head_seq {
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
        let (assigned_seq, new_log_bytes) = if comment_kind {
            match self.store.compact_comments(covers, &entry, now_ms) {
                Ok(v) => v,
                Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
            }
        } else {
            match self.store.compact(covers, &entry, now_ms) {
                Ok(v) => v,
                Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
            }
        };
        if !comment_kind {
            self.state.snap_seq = assigned_seq;
        }
        self.state.head_seq = self.store.meta().head_seq;
        self.state.log_bytes = new_log_bytes;
        vec![(Target::Caller, FromKeeper::Ack { tag, seq: assigned_seq, state: self.state })]
    }

    fn handle_put(
        &mut self,
        caller: Caller,
        keep: [u8; 16],
        tag: u32,
        record: SignedKeep,
        snapshot: Option<Entry>,
        comment_snapshot: Option<Entry>,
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

            let expired = self.evict_expired(now_ms);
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
            for node in expired {
                out.push((Target::Node(node), FromKeeper::Refused { keep, why: REASON_LINK_EXPIRED }));
            }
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
            let min_comment_covers = match self.store.comment_reseal_min_covers() {
                Ok(v) => v,
                Err(_) => return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })],
            };
            if min_comment_covers.is_some() && comment_snapshot.is_none() {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }
            if let Some(csnap) = &comment_snapshot {
                if csnap.kind != KIND_COMMENT_SNAPSHOT {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
                }
                if csnap.epoch != new_head.epoch {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_STALE_EPOCH })];
                }
                if csnap.covers > self.state.head_seq
                    || min_comment_covers.is_some_and(|min| csnap.covers < min)
                {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
                }
                if csnap.ct.len() as u64 > self.limits.max_snapshot_bytes {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_OVER_LIMIT })];
                }
                if !new_acl.node(&csnap.author).is_some_and(|n| n.write || n.comment) {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_NO_WRITE })];
                }
                if verify_entry(&self.keep_id, csnap).is_err() {
                    return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_SIGNATURE })];
                }
            }

            if self
                .store
                .commit_reseal(&record, &new_head, &snap, comment_snapshot.as_ref(), now_ms)
                .is_err()
            {
                return vec![(Target::Caller, FromKeeper::Nack { tag, why: REASON_BAD_REQUEST })];
            }

            self.record = record.clone();
            self.head = new_head;
            self.acl = new_acl;
            self.state.rev = self.head.rev;
            self.state.epoch = self.head.epoch;
            self.state.snap_seq = self.store.meta().snap_seq;
            self.state.head_seq = self.store.meta().head_seq;
            self.state.log_bytes = 0;

            return self.finalize_record_update(keep, tag, record, now_ms);
        }

        // Case 3: same-epoch record update.
        if snapshot.is_some() || comment_snapshot.is_some() {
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
        let mut evicted: Vec<([u8; 32], u8)> = self
            .subscribers
            .iter()
            .filter_map(|(node, session)| Some((*node, self.session_right(node, *session, now_ms).err()?)))
            .collect();
        for (node, _) in &evicted {
            self.subscribers.remove(node);
        }
        evicted.sort_unstable_by_key(|(n, _)| *n);

        let mut out = vec![(
            Target::Caller,
            FromKeeper::Ack { tag, seq: self.state.head_seq, state: self.state },
        )];
        for (node, why) in evicted {
            if why == REASON_LINK_EXPIRED {
                self.expired.insert(node);
            }
            out.push((Target::Node(node), FromKeeper::Refused { keep, why }));
        }
        if self.has_listeners() {
            out.push((Target::Others, FromKeeper::Record { keep, record }));
        }
        out
    }
}
