//! Separate synced CRDT document for board and item comments (`boards/<id>/comments.loro`).
//!
//! Layout inside a `loro::LoroDoc`:
//! - Root map `"meta"`: `"board"` (`String`, checked on every import/merge like `studio.id`) and optional
//!   `"endorsed"` (`String`, written by [`CommentsDoc::endorse`] for writer-removal endorsing commits).
//! - Root map `"threads"`: maps `target_id` (`"@board"` or `<item_id>`) -> mergeable child `LoroMap`:
//!   - `"style"`: JSON [`ThreadStyle`] (`{ highlight_on, highlight_color }`)
//!   - `"entries"`: mergeable child `LoroMap` of `entry_id` -> JSON [`StoredEntry`]
//!   - `"replies"`: mergeable child `LoroMap` of `reply_id` -> JSON [`StoredReply`]
//!
//! Every commit in `CommentsDoc` must carry a valid `miref-op:v1:` Ed25519 signature (`Scope::Comments`).
//! Deletes are written as signed tombstones (`deleted: true`) so legacy `Node.comment` entries stay deleted
//! in mixed-version sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail, ensure};
use loro::json::{JsonOpContent, MapOp};
use loro::{
    ContainerID, ContainerTrait, ExportMode, Frontiers, Index, LoroDoc, LoroMap, LoroValue,
    Subscription, ValueOrContainer, VersionVector,
};
use serde::{Deserialize, Serialize};

use crate::op_sign::{self, Authorizer, OpSigner, Scope, VerifiedChange, VerifyContext};

/// Target id of the board-level thread (`@board`).
pub const BOARD_TARGET: &str = "@board";

/// Default priority highlight colour (`Important` gold), matching `panels::comments::PRIORITIES[1]`.
pub const DEFAULT_HIGHLIGHT_COLOR: [u8; 4] = [224, 169, 82, 255];

/// Maximum UTF-8 byte length for one comment entry or reply record (`CommentsDoc` authoring & import).
pub const MAX_COMMENT_TEXT_BYTES: usize = 20_000;

/// Maximum UTF-8 byte length for one comment entry or reply id.
pub const MAX_COMMENT_ID_BYTES: usize = 128;

/// Fields a newer build wrote that this one does not know: preserved across rewrites.
pub type Extra = serde_json::Map<String, serde_json::Value>;

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Link from a migrated continuation record back to its head record when legacy text exceeded [`MAX_COMMENT_TEXT_BYTES`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextChunk {
    pub head_id: String,
    pub index: u32,
}

/// Legacy & effective thread presentation shared with `panels/comments.rs`, `panels/layers.rs`, and `.pur`/`.mir` export.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Thread {
    pub v: u8,
    pub highlight_on: bool,
    pub highlight_color: [u8; 4],
    pub entries: Vec<Entry>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for Thread {
    fn default() -> Self {
        Self {
            v: 1,
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
            entries: Vec::new(),
            extra: Extra::new(),
        }
    }
}

/// One reply inside an effective [`Entry`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Reply {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub at_ms: u64,
    #[serde(default)]
    pub when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

/// One top-level comment inside an effective [`Thread`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    pub text: String,
    pub color: [u8; 4],
    pub label: String,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub at_ms: u64,
    #[serde(default)]
    pub when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<Reply>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Per-target highlight settings stored under `threads[target]["style"]`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadStyle {
    pub highlight_on: bool,
    pub highlight_color: [u8; 4],
}

impl Default for ThreadStyle {
    fn default() -> Self {
        Self {
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
        }
    }
}

/// Per-entry JSON record stored under `threads[target]["entries"][entry_id]`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredEntry {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    /// Ed25519 key of the signing device (`""` for migrated legacy entries so migrators do not inherit authorship).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signer: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub migrated: bool,
    pub text: String,
    pub color: [u8; 4],
    pub label: String,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub at_ms: u64,
    #[serde(default)]
    pub when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub text_chunks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_of: Option<TextChunk>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Per-reply JSON record stored under `threads[target]["replies"][reply_id]`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredReply {
    pub entry_id: String,
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    /// Ed25519 key of the signing device (`""` for migrated legacy replies).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signer: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub migrated: bool,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub at_ms: u64,
    #[serde(default)]
    pub when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub text_chunks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_of: Option<TextChunk>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Raw stored records for one thread (including tombstones).
#[derive(Clone, Debug, Default)]
pub struct RawThread {
    pub style: Option<ThreadStyle>,
    pub entries: BTreeMap<String, StoredEntry>,
    pub replies: BTreeMap<String, StoredReply>,
}

/// Parse a legacy `board.comment()` or `Node.comment` string (`miref-comments:v1:...` or plain note text).
pub fn parse_legacy(raw: &str) -> Thread {
    let fallback = Thread::default();
    if let Some(json) = raw.strip_prefix("miref-comments:v1:") {
        serde_json::from_str(json).unwrap_or(fallback)
    } else if raw.trim().is_empty() {
        fallback
    } else {
        let mut thread = fallback;
        thread.entries.push(Entry {
            id: "legacy".into(),
            author: "Note".into(),
            author_id: String::new(),
            text: raw.into(),
            color: DEFAULT_HIGHLIGHT_COLOR,
            label: "Note".into(),
            resolved: false,
            at_ms: 0,
            when: String::new(),
            edited: false,
            replies: Vec::new(),
            extra: Extra::new(),
        });
        thread
    }
}

/// Encode a [`Thread`] in the legacy `miref-comments:v1:...` string format (used for `.pur`/`.mir` export).
pub fn encode_legacy(thread: &Thread) -> String {
    if thread.entries.is_empty() {
        String::new()
    } else {
        format!(
            "miref-comments:v1:{}",
            serde_json::to_string(thread).unwrap_or_default()
        )
    }
}

/// Deterministic id for migrating a legacy entry (`entry.id` if non-`"legacy"`, else `legacy-<blake3[..12]>`).
pub fn legacy_entry_id(target_id: &str, idx: usize, entry_id: &str, text: &str) -> String {
    let trimmed = entry_id.trim();
    if !trimmed.is_empty() && trimmed != "legacy" {
        return trimmed.to_owned();
    }
    let mut h = blake3::Hasher::new();
    h.update(target_id.as_bytes());
    h.update(b"\0");
    h.update(&(idx as u64).to_be_bytes());
    h.update(b"\0");
    h.update(text.as_bytes());
    let hex = h.finalize().to_hex();
    format!("legacy-{}", &hex[..12])
}

/// Deterministic id for migrating a legacy reply, namespaced by `(target_id, entry_id)` so two
/// parent entries whose legacy replies shared an id never collide in the thread's shared `replies` map.
pub fn legacy_reply_id(
    target_id: &str,
    entry_id: &str,
    idx: usize,
    reply_id: &str,
    text: &str,
) -> String {
    let mut ph = blake3::Hasher::new();
    ph.update(target_id.as_bytes());
    ph.update(b"\0");
    ph.update(entry_id.as_bytes());
    let p_hex = ph.finalize().to_hex();
    let p_tag = &p_hex[..10];

    let trimmed = reply_id.trim();
    if !trimmed.is_empty() && trimmed != "legacy" && !trimmed.contains(':') {
        let candidate = format!("legacy-r-{p_tag}-{trimmed}");
        if candidate.len() <= MAX_COMMENT_ID_BYTES {
            return candidate;
        }
    }
    let mut h = blake3::Hasher::new();
    h.update(target_id.as_bytes());
    h.update(b"\0");
    h.update(entry_id.as_bytes());
    h.update(b"\0");
    h.update(&(idx as u64).to_be_bytes());
    h.update(b"\0");
    h.update(trimmed.as_bytes());
    h.update(b"\0");
    h.update(text.as_bytes());
    let hex = h.finalize().to_hex();
    format!("legacy-r-{p_tag}-{}", &hex[..12])
}

fn legacy_chunk_id(kind: char, target_id: &str, head_id: &str, chunk_idx: usize) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&[kind as u8]);
    h.update(b"\0");
    h.update(target_id.as_bytes());
    h.update(b"\0");
    h.update(head_id.as_bytes());
    let hex = h.finalize().to_hex();
    format!("legacy-{kind}-{}-{chunk_idx}", &hex[..12])
}

/// Validate a [`StoredEntry`] before local commit or remote import.
pub fn validate_stored_entry(entry_id: &str, entry: &StoredEntry) -> Result<()> {
    ensure!(
        !entry_id.is_empty() && entry_id.len() <= MAX_COMMENT_ID_BYTES && entry.id == entry_id,
        "Entry id mismatch"
    );
    ensure!(
        entry.text.len() <= MAX_COMMENT_TEXT_BYTES,
        "Comment text too large (max {MAX_COMMENT_TEXT_BYTES} bytes)"
    );
    if let Some(chunk) = &entry.chunk_of {
        ensure!(
            entry.migrated
                && !chunk.head_id.is_empty()
                && chunk.head_id.len() <= MAX_COMMENT_ID_BYTES
                && chunk.index > 0,
            "Invalid comment text chunk"
        );
    }
    if !entry.migrated {
        ensure!(
            entry.chunk_of.is_none() && entry.text_chunks <= 1,
            "Chunked text is only valid for migrated comments"
        );
    }
    Ok(())
}

/// Validate a [`StoredReply`] before local commit or remote import.
pub fn validate_stored_reply(reply_id: &str, reply: &StoredReply) -> Result<()> {
    ensure!(
        !reply_id.is_empty()
            && reply_id.len() <= MAX_COMMENT_ID_BYTES
            && reply.id == reply_id
            && !reply.entry_id.is_empty()
            && reply.entry_id.len() <= MAX_COMMENT_ID_BYTES,
        "Reply id/entry_id mismatch"
    );
    ensure!(
        reply.text.len() <= MAX_COMMENT_TEXT_BYTES,
        "Reply text too large (max {MAX_COMMENT_TEXT_BYTES} bytes)"
    );
    if let Some(chunk) = &reply.chunk_of {
        ensure!(
            reply.migrated
                && !chunk.head_id.is_empty()
                && chunk.head_id.len() <= MAX_COMMENT_ID_BYTES
                && chunk.index > 0,
            "Invalid reply text chunk"
        );
    }
    if !reply.migrated {
        ensure!(
            reply.chunk_of.is_none() && reply.text_chunks <= 1,
            "Chunked text is only valid for migrated replies"
        );
    }
    Ok(())
}

fn split_utf8_chunks(text: &str, max_bytes: usize) -> Vec<&str> {
    if text.len() <= max_bytes {
        return vec![text];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + max_bytes).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text[start..]
                .char_indices()
                .nth(1)
                .map_or(text.len(), |(i, _)| start + i);
        }
        chunks.push(&text[start..end]);
        start = end;
    }
    chunks
}

/// Synced CRDT document holding all comments for one board (`boards/<id>/comments.loro`).
pub struct CommentsDoc {
    doc: LoroDoc,
    board_id: String,
    commit_sub: Option<Subscription>,
    next_seq: u64,
}

impl CommentsDoc {
    /// Create a new comments document for `board_id`, installing the pre-commit signing hook BEFORE
    /// committing `meta.board`.
    pub fn new(board_id: &str, signer: Option<Arc<dyn OpSigner>>) -> Result<Self> {
        ensure!(
            !board_id.is_empty() && board_id.len() <= 256,
            "Invalid board ID"
        );
        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        let mut this = Self {
            doc,
            board_id: board_id.to_owned(),
            commit_sub: None,
            next_seq: 1,
        };
        this.set_signer(signer);
        this.doc.get_map("meta").insert("board", board_id)?;
        this.doc.commit();
        Ok(this)
    }

    /// Create a new comments document using the thread-local [`crate::Device`] signer for the initial commit.
    pub fn new_with_device(
        board_id: &str,
        device: &mut Box<dyn crate::Device>,
        access_rev: u64,
    ) -> Result<Self> {
        op_sign::with_device_signing(device, access_rev, || Self::new(board_id, None))
    }

    /// Load a persisted comments snapshot, validating `meta.board` and installing `signer` for future commits.
    pub fn from_snapshot(
        bytes: &[u8],
        expected_board: Option<&str>,
        signer: Option<Arc<dyn OpSigner>>,
    ) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        let status = doc.import(bytes)?;
        ensure!(
            status.pending.as_ref().is_none_or(|p| p.is_empty()),
            "Comments snapshot has pending missing dependencies"
        );
        let board_id = read_meta_board(&doc)?;
        if let Some(expected) = expected_board {
            ensure!(board_id == expected, "Comments document belongs to another board");
        }
        let mut this = Self {
            doc,
            board_id,
            commit_sub: None,
            next_seq: 1,
        };
        this.set_signer(signer);
        Ok(this)
    }

    /// Load and cryptographically verify a full comments snapshot received from a peer or keeper.
    pub fn from_snapshot_verified(
        bytes: &[u8],
        expected_board: &str,
        ctx: &VerifyContext<'_>,
        signer: Option<Arc<dyn OpSigner>>,
    ) -> Result<Self> {
        let probe = LoroDoc::new();
        probe.set_change_merge_interval(-1);
        let before_vv = probe.oplog_vv();
        let status = probe.import(bytes)?;
        ensure!(
            status.pending.as_ref().is_none_or(|p| p.is_empty()),
            "Cannot load comments snapshot with pending missing dependencies"
        );
        ensure!(
            !probe.is_shallow() && probe.shallow_since_vv().is_empty(),
            "Shallow or state-only comments snapshot rejected"
        );
        let board_id = read_meta_board(&probe)?;
        ensure!(board_id == expected_board, "Comments document belongs to another board");
        let after_vv = probe.oplog_vv();
        verify_comments_changes(
            &probe,
            &before_vv,
            &after_vv,
            &BTreeMap::new(),
            expected_board,
            ctx,
        )?;
        let mut this = Self {
            doc: probe,
            board_id,
            commit_sub: None,
            next_seq: 1,
        };
        this.set_signer(signer);
        Ok(this)
    }

    /// Replace the pre-commit signing hook on this document (`None` falls back to `op_sign::with_device_signing`).
    pub fn set_signer(&mut self, signer: Option<Arc<dyn OpSigner>>) {
        let doc = self.doc.clone();
        let hook = op_sign::make_pre_commit_hook(Scope::Comments, self.board_id.clone(), signer);
        self.commit_sub = Some(self.doc.subscribe_pre_commit(Box::new(move |payload| {
            if let Some(msg) = hook(&doc, payload) {
                payload.modifier.set_message(&msg);
            }
            true
        })));
    }

    /// Board id recorded in `meta.board`.
    pub fn board_id(&self) -> &str {
        &self.board_id
    }

    /// Generate a replica-unique comment or reply id (`<prefix>-<now_ms>-<replica_tag>-<seq>`).
    pub fn next_comment_id(
        &mut self,
        prefix: &str,
        target_id: &str,
        now_ms: u64,
        device_hint: &str,
    ) -> String {
        let mut h = blake3::Hasher::new();
        h.update(&self.doc.peer_id().to_be_bytes());
        h.update(b"\0");
        h.update(device_hint.as_bytes());
        let hex = h.finalize().to_hex();
        let tag = &hex[..10];
        let raw = self.thread_raw(target_id);
        loop {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            let candidate = format!("{prefix}-{now_ms}-{tag}-{seq}");
            let taken = raw.as_ref().is_some_and(|r| {
                r.entries.contains_key(&candidate) || r.replies.contains_key(&candidate)
            });
            if !taken {
                return candidate;
            }
        }
    }

    /// Encoded version vector for sync hellos.
    pub fn version(&self) -> Vec<u8> {
        self.doc.oplog_vv().encode()
    }

    /// Committed oplog version vector.
    pub fn oplog_vv(&self) -> VersionVector {
        self.doc.oplog_vv()
    }

    /// Export full snapshot bytes.
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        Ok(self.doc.export(ExportMode::Snapshot)?)
    }

    /// Export incremental updates newer than `version` (empty requests a snapshot).
    pub fn updates_since(&self, version: &[u8]) -> Result<Vec<u8>> {
        if version.is_empty() {
            return self.snapshot();
        }
        let vv = VersionVector::decode(version)?;
        Ok(self.doc.export(ExportMode::updates(&vv))?)
    }

    /// Append a signed endorsing commit referencing all current DAG frontiers.
    pub fn endorse(&mut self, tag: &str) -> Result<()> {
        self.doc.get_map("meta").insert("endorsed", tag)?;
        self.doc.commit();
        Ok(())
    }

    /// Whether no threads have been written to this document yet.
    pub fn is_empty(&self) -> bool {
        let mut any = false;
        self.doc.get_map("threads").for_each(|_, _| {
            any = true;
        });
        !any
    }

    /// List all target ids present in `"threads"`.
    pub fn target_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        self.doc.get_map("threads").for_each(|k, _| {
            ids.push(k.to_string());
        });
        ids.sort();
        ids
    }

    /// Read the raw stored thread (including tombstoned entries and replies) for `target_id`.
    pub fn thread_raw(&self, target_id: &str) -> Option<RawThread> {
        read_raw_thread(&self.doc, target_id)
    }

    /// Read the effective thread for `target_id`: live `CommentsDoc` records unioned with any legacy
    /// entries/replies in `legacy_raw` whose deterministic ids are absent from `CommentsDoc`.
    pub fn effective_thread(&self, target_id: &str, legacy_raw: &str) -> Thread {
        let raw = self.thread_raw(target_id);
        let legacy = if legacy_raw.trim().is_empty() {
            None
        } else {
            Some(parse_legacy(legacy_raw))
        };

        let style = raw
            .as_ref()
            .and_then(|r| r.style)
            .or_else(|| {
                legacy.as_ref().map(|t| ThreadStyle {
                    highlight_on: t.highlight_on,
                    highlight_color: t.highlight_color,
                })
            })
            .unwrap_or_default();

        let known_entry_ids: BTreeSet<String> = raw
            .as_ref()
            .map(|r| r.entries.keys().cloned().collect())
            .unwrap_or_default();
        let known_reply_ids: BTreeSet<String> = raw
            .as_ref()
            .map(|r| r.replies.keys().cloned().collect())
            .unwrap_or_default();

        let mut reply_chunks: BTreeMap<(&str, u32), &StoredReply> = BTreeMap::new();
        let mut entry_chunks: BTreeMap<(&str, u32), &StoredEntry> = BTreeMap::new();
        if let Some(ref r) = raw {
            for sr in r.replies.values() {
                if !sr.deleted
                    && let Some(ref chunk) = sr.chunk_of
                {
                    reply_chunks.insert((chunk.head_id.as_str(), chunk.index), sr);
                }
            }
            for se in r.entries.values() {
                if !se.deleted
                    && let Some(ref chunk) = se.chunk_of
                {
                    entry_chunks.insert((chunk.head_id.as_str(), chunk.index), se);
                }
            }
        }

        let mut replies_by_entry: BTreeMap<String, Vec<Reply>> = BTreeMap::new();
        if let Some(ref r) = raw {
            for sr in r.replies.values() {
                if sr.deleted || sr.chunk_of.is_some() {
                    continue;
                }
                let mut text = sr.text.clone();
                if sr.text_chunks > 1 {
                    for idx in 1..sr.text_chunks {
                        if let Some(c) = reply_chunks.get(&(sr.id.as_str(), idx)) {
                            text.push_str(&c.text);
                        }
                    }
                }
                replies_by_entry
                    .entry(sr.entry_id.clone())
                    .or_default()
                    .push(Reply {
                        id: sr.id.clone(),
                        author: sr.author.clone(),
                        author_id: sr.author_id.clone(),
                        text,
                        at_ms: sr.at_ms,
                        when: sr.when.clone(),
                        edited: sr.edited,
                        extra: sr.extra.clone(),
                    });
            }
        }

        let mut entries: Vec<Entry> = Vec::new();
        let mut live_entry_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(ref r) = raw {
            for se in r.entries.values() {
                if se.deleted || se.chunk_of.is_some() {
                    continue;
                }
                live_entry_ids.insert(se.id.clone());
                let mut text = se.text.clone();
                if se.text_chunks > 1 {
                    for idx in 1..se.text_chunks {
                        if let Some(c) = entry_chunks.get(&(se.id.as_str(), idx)) {
                            text.push_str(&c.text);
                        }
                    }
                }
                entries.push(Entry {
                    id: se.id.clone(),
                    author: se.author.clone(),
                    author_id: se.author_id.clone(),
                    text,
                    color: se.color,
                    label: se.label.clone(),
                    resolved: se.resolved,
                    at_ms: se.at_ms,
                    when: se.when.clone(),
                    edited: se.edited,
                    replies: Vec::new(),
                    extra: se.extra.clone(),
                });
            }
        }

        // Union unmigrated, non-tombstoned legacy entries and replies (mixed-version fallback).
        if let Some(ref leg) = legacy {
            for (idx, le) in leg.entries.iter().enumerate() {
                let det_id = legacy_entry_id(target_id, idx, &le.id, &le.text);
                if !known_entry_ids.contains(&det_id) {
                    live_entry_ids.insert(det_id.clone());
                    entries.push(Entry {
                        id: det_id.clone(),
                        author: le.author.clone(),
                        author_id: le.author_id.clone(),
                        text: le.text.clone(),
                        color: le.color,
                        label: le.label.clone(),
                        resolved: le.resolved,
                        at_ms: le.at_ms,
                        when: le.when.clone(),
                        edited: le.edited,
                        replies: Vec::new(),
                        extra: le.extra.clone(),
                    });
                }
                if live_entry_ids.contains(&det_id) {
                    for (ridx, lr) in le.replies.iter().enumerate() {
                        let det_rid = legacy_reply_id(target_id, &det_id, ridx, &lr.id, &lr.text);
                        // A native reply that a legacy rewrite echoed back keeps its own id (live or tombstoned).
                        let native = raw.as_ref().and_then(|r| r.replies.get(lr.id.trim()))
                            .is_some_and(|sr| sr.entry_id == det_id);
                        if !native && !known_reply_ids.contains(&det_rid) {
                            replies_by_entry
                                .entry(det_id.clone())
                                .or_default()
                                .push(Reply {
                                    id: det_rid,
                                    author: lr.author.clone(),
                                    author_id: lr.author_id.clone(),
                                    text: lr.text.clone(),
                                    at_ms: lr.at_ms,
                                    when: lr.when.clone(),
                                    edited: lr.edited,
                                    extra: lr.extra.clone(),
                                });
                        }
                    }
                }
            }
        }

        for entry in &mut entries {
            let mut reps = replies_by_entry.remove(&entry.id).unwrap_or_default();
            reps.sort_by(|a, b| {
                a.at_ms
                    .cmp(&b.at_ms)
                    .then_with(|| cmp_natural_id(&a.id, &b.id))
            });
            entry.replies = reps;
        }
        entries.sort_by(|a, b| {
            a.at_ms
                .cmp(&b.at_ms)
                .then_with(|| cmp_natural_id(&a.id, &b.id))
        });

        Thread {
            v: 1,
            highlight_on: style.highlight_on,
            highlight_color: style.highlight_color,
            entries,
            extra: legacy.map(|l| l.extra).unwrap_or_default(),
        }
    }

    /// Encode the effective thread for `target_id` in legacy `miref-comments:v1:...` format (empty if no entries).
    pub fn encode_effective_thread(&self, target_id: &str, legacy_raw: &str) -> String {
        encode_legacy(&self.effective_thread(target_id, legacy_raw))
    }

    /// Update the highlight style for `target_id`.
    pub fn set_style(&mut self, target_id: &str, style: ThreadStyle) -> Result<()> {
        let tmap = self.ensure_thread_map(target_id)?;
        tmap.insert("style", serde_json::to_string(&style)?)?;
        self.doc.commit();
        Ok(())
    }

    /// Insert or update an entry in `target_id`'s `"entries"` map in one commit.
    pub fn put_entry(&mut self, target_id: &str, entry: &StoredEntry) -> Result<()> {
        validate_stored_entry(&entry.id, entry)?;
        let encoded = serde_json::to_string(entry)?;
        let entries = self.ensure_entries_map(target_id)?;
        entries.insert(&entry.id, encoded)?;
        self.doc.commit();
        Ok(())
    }

    /// Insert an entry and update `target_id`'s highlight style in one atomic commit.
    pub fn put_entry_with_style(
        &mut self,
        target_id: &str,
        entry: &StoredEntry,
        style: ThreadStyle,
    ) -> Result<()> {
        validate_stored_entry(&entry.id, entry)?;
        let encoded_entry = serde_json::to_string(entry)?;
        let encoded_style = serde_json::to_string(&style)?;
        let tmap = self.ensure_thread_map(target_id)?;
        tmap.insert("style", encoded_style)?;
        let entries = tmap.ensure_mergeable_map("entries")?;
        entries.insert(&entry.id, encoded_entry)?;
        self.doc.commit();
        Ok(())
    }

    /// Insert or update a reply in `target_id`'s `"replies"` map in one commit.
    pub fn put_reply(&mut self, target_id: &str, reply: &StoredReply) -> Result<()> {
        validate_stored_reply(&reply.id, reply)?;
        let encoded = serde_json::to_string(reply)?;
        let replies = self.ensure_replies_map(target_id)?;
        replies.insert(&reply.id, encoded)?;
        self.doc.commit();
        Ok(())
    }

    /// Deterministically migrate any unmigrated legacy entries/replies from `legacy_raw` into `target_id`.
    ///
    /// Existing keys (live or tombstoned) are never overwritten, so migration is idempotent across concurrent editors.
    /// Returns `true` if at least one entry, reply, or style was written.
    pub fn migrate_thread(&mut self, target_id: &str, legacy_raw: &str) -> Result<bool> {
        let changed = self.stage_legacy_migration(target_id, legacy_raw)?;
        if changed {
            self.doc.commit();
        }
        Ok(changed)
    }

    /// Migrate all legacy comments (`board.comment()` and every `item.comment`) from `board` in a single commit.
    /// Does not mutate `board`. Returns `true` if any legacy data was written.
    pub fn migrate_from_board(&mut self, board: &crate::doc::Board) -> Result<bool> {
        let mut changed = self.stage_legacy_migration(BOARD_TARGET, board.comment())?;
        for item in board.items() {
            if !item.comment.trim().is_empty() {
                changed |= self.stage_legacy_migration(&item.id, &item.comment)?;
            }
        }
        if changed {
            self.doc.commit();
        }
        Ok(changed)
    }

    fn stage_legacy_migration(&mut self, target_id: &str, legacy_raw: &str) -> Result<bool> {
        if legacy_raw.trim().is_empty() {
            return Ok(false);
        }
        let legacy = parse_legacy(legacy_raw);
        if legacy.entries.is_empty() {
            return Ok(false);
        }
        let existing = self.thread_raw(target_id).unwrap_or_default();
        let mut changed = false;

        let tmap = self.ensure_thread_map(target_id)?;
        if existing.style.is_none() {
            let style = ThreadStyle {
                highlight_on: legacy.highlight_on,
                highlight_color: legacy.highlight_color,
            };
            tmap.insert("style", serde_json::to_string(&style)?)?;
            changed = true;
        }
        let entries_map = tmap.ensure_mergeable_map("entries")?;
        let mut replies_map: Option<LoroMap> = None;

        for (idx, le) in legacy.entries.iter().enumerate() {
            let det_id = legacy_entry_id(target_id, idx, &le.id, &le.text);
            let entry_tombstoned = existing.entries.get(&det_id).is_some_and(|e| e.deleted);
            changed |= insert_migrated_entry(
                &entries_map,
                &existing.entries,
                target_id,
                &det_id,
                entry_tombstoned,
                le,
            )?;
            if !entry_tombstoned && !le.replies.is_empty() {
                let rmap = match replies_map.as_ref() {
                    Some(m) => m.clone(),
                    None => {
                        let m = tmap.ensure_mergeable_map("replies")?;
                        replies_map = Some(m.clone());
                        m
                    }
                };
                for (ridx, lr) in le.replies.iter().enumerate() {
                    if existing.replies.get(lr.id.trim()).is_some_and(|sr| sr.entry_id == det_id) {
                        continue;
                    }
                    let det_rid = legacy_reply_id(target_id, &det_id, ridx, &lr.id, &lr.text);
                    changed |= insert_migrated_reply(
                        &rmap,
                        &existing.replies,
                        target_id,
                        &det_id,
                        &det_rid,
                        lr,
                    )?;
                }
            }
        }
        Ok(changed)
    }

    /// Clone all threads (and tombstones, plus any unmigrated legacy threads from `view`) into a brand new
    /// `CommentsDoc` bound to `new_board_id` (used by `library::duplicate_board`).
    pub fn clone_for_board(
        &self,
        new_board_id: &str,
        view: Option<&ref_editor::View>,
        signer: Option<Arc<dyn OpSigner>>,
    ) -> Result<Self> {
        let out = Self::new(new_board_id, signer)?;
        let mut targets: BTreeSet<String> = self.target_ids().into_iter().collect();
        if let Some(v) = view {
            if !v.comment.trim().is_empty() {
                targets.insert(BOARD_TARGET.to_owned());
            }
            for item in &v.items {
                if !item.comment.trim().is_empty() {
                    targets.insert(item.id.clone());
                }
            }
        }
        let mut wrote = false;
        for target_id in targets {
            let legacy_raw = view
                .map(|v| {
                    if target_id == BOARD_TARGET {
                        v.comment.as_str()
                    } else {
                        v.items
                            .iter()
                            .find(|i| i.id == target_id)
                            .map_or("", |i| i.comment.as_str())
                    }
                })
                .unwrap_or("");
            let raw = self.thread_raw(&target_id);
            let effective = self.effective_thread(&target_id, legacy_raw);
            let has_tombstones = raw.as_ref().is_some_and(|r| {
                r.entries.values().any(|e| e.deleted) || r.replies.values().any(|x| x.deleted)
            });
            if effective.entries.is_empty() && !has_tombstones {
                continue;
            }
            let tmap = out.ensure_thread_map(&target_id)?;
            let style = ThreadStyle {
                highlight_on: effective.highlight_on,
                highlight_color: effective.highlight_color,
            };
            tmap.insert("style", serde_json::to_string(&style)?)?;
            let emap = tmap.ensure_mergeable_map("entries")?;
            let mut rmap: Option<LoroMap> = None;

            // Preserve tombstones so legacy strings copied in `doc.loro` stay deleted in the duplicate.
            if let Some(ref r) = raw {
                for (eid, se) in &r.entries {
                    if se.deleted {
                        let mut cloned = se.clone();
                        cloned.migrated = true;
                        cloned.signer.clear();
                        emap.insert(eid, serde_json::to_string(&cloned)?)?;
                        wrote = true;
                    }
                }
                for (rid, sr) in &r.replies {
                    if sr.deleted {
                        let m = match rmap.as_ref() {
                            Some(m) => m.clone(),
                            None => {
                                let m = tmap.ensure_mergeable_map("replies")?;
                                rmap = Some(m.clone());
                                m
                            }
                        };
                        let mut cloned = sr.clone();
                        cloned.migrated = true;
                        cloned.signer.clear();
                        m.insert(rid, serde_json::to_string(&cloned)?)?;
                        wrote = true;
                    }
                }
            }

            for entry in effective.entries {
                let entry_id = entry.id.clone();
                let empty_entries = BTreeMap::new();
                wrote |= insert_migrated_entry(
                    &emap,
                    &empty_entries,
                    &target_id,
                    &entry_id,
                    false,
                    &entry,
                )?;
                if !entry.replies.is_empty() {
                    let m = match rmap.as_ref() {
                        Some(m) => m.clone(),
                        None => {
                            let m = tmap.ensure_mergeable_map("replies")?;
                            rmap = Some(m.clone());
                            m
                        }
                    };
                    let empty_replies = BTreeMap::new();
                    for reply in entry.replies {
                        let rid = reply.id.clone();
                        wrote |= insert_migrated_reply(
                            &m,
                            &empty_replies,
                            &target_id,
                            &entry_id,
                            &rid,
                            &reply,
                        )?;
                    }
                }
            }
        }
        if wrote {
            out.doc.commit();
        }
        Ok(out)
    }

    /// Validate and import one remote update or snapshot on a fork before mutating `self.doc`.
    pub fn import_verified(&mut self, bytes: &[u8], ctx: &VerifyContext<'_>) -> Result<()> {
        self.import_batch_verified(std::slice::from_ref(&bytes.to_vec()), ctx)
    }

    /// Validate and import a batch of updates/snapshots on a fork before mutating `self.doc`.
    pub fn import_batch_verified(
        &mut self,
        updates: &[Vec<u8>],
        ctx: &VerifyContext<'_>,
    ) -> Result<()> {
        ensure!(
            ctx.scope == Scope::Comments && ctx.board_id == self.board_id,
            "VerifyContext mismatch for CommentsDoc"
        );
        for update in updates {
            let alone = LoroDoc::new();
            alone.set_change_merge_interval(-1);
            if alone.import(update).is_ok()
                && let Ok(other) = read_meta_board(&alone)
            {
                ensure!(
                    other == self.board_id,
                    "Cannot merge comments from different boards"
                );
            }
        }
        let before_threads = snapshot_all_threads(&self.doc);
        let probe = LoroDoc::new();
        probe.set_change_merge_interval(-1);
        probe.import(&self.snapshot()?)?;
        let before_vv = probe.oplog_vv();
        let status = probe.import_batch(updates)?;
        if status.pending.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err(ref_editor::MissingHistory.into());
        }
        ensure!(
            !probe.is_shallow() && probe.shallow_since_vv().is_empty(),
            "Shallow or state-only comments update rejected"
        );
        let after_vv = probe.oplog_vv();
        let after_board = read_meta_board(&probe)?;
        ensure!(
            after_board == self.board_id,
            "Cannot merge comments from different boards"
        );
        verify_comments_changes(
            &probe,
            &before_vv,
            &after_vv,
            &before_threads,
            &self.board_id,
            ctx,
        )?;
        self.doc.import_batch(updates)?;
        Ok(())
    }

    fn ensure_thread_map(&self, target_id: &str) -> Result<LoroMap> {
        ensure!(
            !target_id.is_empty() && target_id.len() <= 256,
            "Invalid comment target id"
        );
        Ok(self.doc.get_map("threads").ensure_mergeable_map(target_id)?)
    }

    fn ensure_entries_map(&self, target_id: &str) -> Result<LoroMap> {
        Ok(self
            .ensure_thread_map(target_id)?
            .ensure_mergeable_map("entries")?)
    }

    fn ensure_replies_map(&self, target_id: &str) -> Result<LoroMap> {
        Ok(self
            .ensure_thread_map(target_id)?
            .ensure_mergeable_map("replies")?)
    }
}

fn insert_migrated_entry(
    entries_map: &LoroMap,
    existing: &BTreeMap<String, StoredEntry>,
    target_id: &str,
    det_id: &str,
    entry_tombstoned: bool,
    le: &Entry,
) -> Result<bool> {
    let chunks = split_utf8_chunks(&le.text, MAX_COMMENT_TEXT_BYTES);
    let total_chunks = if chunks.len() > 1 { chunks.len() as u32 } else { 0 };
    let mut changed = false;
    if !existing.contains_key(det_id) {
        let stored = StoredEntry {
            id: det_id.to_owned(),
            author: le.author.clone(),
            author_id: le.author_id.clone(),
            signer: String::new(),
            migrated: true,
            text: chunks[0].to_owned(),
            color: le.color,
            label: le.label.clone(),
            resolved: le.resolved,
            at_ms: le.at_ms,
            when: le.when.clone(),
            edited: le.edited,
            deleted: false,
            text_chunks: total_chunks,
            chunk_of: None,
            extra: le.extra.clone(),
        };
        entries_map.insert(det_id, serde_json::to_string(&stored)?)?;
        changed = true;
    }
    if !entry_tombstoned && chunks.len() > 1 {
        for (idx, chunk) in chunks.iter().enumerate().skip(1) {
            let cid = legacy_chunk_id('e', target_id, det_id, idx);
            if !existing.contains_key(&cid) {
                let stored_chunk = StoredEntry {
                    id: cid.clone(),
                    author: le.author.clone(),
                    author_id: le.author_id.clone(),
                    signer: String::new(),
                    migrated: true,
                    text: (*chunk).to_owned(),
                    color: le.color,
                    label: le.label.clone(),
                    resolved: le.resolved,
                    at_ms: le.at_ms,
                    when: le.when.clone(),
                    edited: le.edited,
                    deleted: false,
                    text_chunks: 0,
                    chunk_of: Some(TextChunk {
                        head_id: det_id.to_owned(),
                        index: idx as u32,
                    }),
                    extra: Extra::new(),
                };
                entries_map.insert(&cid, serde_json::to_string(&stored_chunk)?)?;
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn insert_migrated_reply(
    replies_map: &LoroMap,
    existing: &BTreeMap<String, StoredReply>,
    target_id: &str,
    entry_id: &str,
    det_rid: &str,
    lr: &Reply,
) -> Result<bool> {
    let chunks = split_utf8_chunks(&lr.text, MAX_COMMENT_TEXT_BYTES);
    let total_chunks = if chunks.len() > 1 { chunks.len() as u32 } else { 0 };
    let mut changed = false;
    if !existing.contains_key(det_rid) {
        let stored_r = StoredReply {
            entry_id: entry_id.to_owned(),
            id: det_rid.to_owned(),
            author: lr.author.clone(),
            author_id: lr.author_id.clone(),
            signer: String::new(),
            migrated: true,
            text: chunks[0].to_owned(),
            at_ms: lr.at_ms,
            when: lr.when.clone(),
            edited: lr.edited,
            deleted: false,
            text_chunks: total_chunks,
            chunk_of: None,
            extra: lr.extra.clone(),
        };
        replies_map.insert(det_rid, serde_json::to_string(&stored_r)?)?;
        changed = true;
    }
    if chunks.len() > 1 {
        for (idx, chunk) in chunks.iter().enumerate().skip(1) {
            let cid = legacy_chunk_id('r', target_id, det_rid, idx);
            if !existing.contains_key(&cid) {
                let stored_chunk = StoredReply {
                    entry_id: entry_id.to_owned(),
                    id: cid.clone(),
                    author: lr.author.clone(),
                    author_id: lr.author_id.clone(),
                    signer: String::new(),
                    migrated: true,
                    text: (*chunk).to_owned(),
                    at_ms: lr.at_ms,
                    when: lr.when.clone(),
                    edited: lr.edited,
                    deleted: false,
                    text_chunks: 0,
                    chunk_of: Some(TextChunk {
                        head_id: det_rid.to_owned(),
                        index: idx as u32,
                    }),
                    extra: Extra::new(),
                };
                replies_map.insert(&cid, serde_json::to_string(&stored_chunk)?)?;
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn read_meta_board(doc: &LoroDoc) -> Result<String> {
    let val = doc
        .get_map("meta")
        .get("board")
        .ok_or_else(|| anyhow!("Comments document missing meta.board"))?
        .get_deep_value();
    let LoroValue::String(s) = val else {
        bail!("Invalid meta.board value");
    };
    let id = s.to_string();
    ensure!(!id.is_empty() && id.len() <= 256, "Invalid meta.board id");
    Ok(id)
}

fn read_raw_thread(doc: &LoroDoc, target_id: &str) -> Option<RawThread> {
    let ValueOrContainer::Container(loro::Container::Map(tmap)) =
        doc.get_map("threads").get(target_id)?
    else {
        return None;
    };
    let mut raw = RawThread::default();
    if let Some(ValueOrContainer::Value(LoroValue::String(s))) = tmap.get("style") {
        raw.style = serde_json::from_str(s.as_str()).ok();
    }
    if let Some(ValueOrContainer::Container(loro::Container::Map(emap))) = tmap.get("entries") {
        emap.for_each(|k, v| {
            if let ValueOrContainer::Value(LoroValue::String(s)) = v
                && let Ok(entry) = serde_json::from_str::<StoredEntry>(s.as_str())
            {
                raw.entries.insert(k.to_string(), entry);
            }
        });
    }
    if let Some(ValueOrContainer::Container(loro::Container::Map(rmap))) = tmap.get("replies") {
        rmap.for_each(|k, v| {
            if let ValueOrContainer::Value(LoroValue::String(s)) = v
                && let Ok(reply) = serde_json::from_str::<StoredReply>(s.as_str())
            {
                raw.replies.insert(k.to_string(), reply);
            }
        });
    }
    Some(raw)
}

fn snapshot_all_threads(doc: &LoroDoc) -> BTreeMap<String, RawThread> {
    let mut out = BTreeMap::new();
    doc.get_map("threads").for_each(|k, _| {
        let target = k.to_string();
        if let Some(raw) = read_raw_thread(doc, &target) {
            out.insert(target, raw);
        }
    });
    out
}

fn cmp_natural_id(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.rsplit_once('-'), b.rsplit_once('-')) {
        (Some((pa, na)), Some((pb, nb))) if pa == pb => match (na.parse::<u64>(), nb.parse::<u64>()) {
            (Ok(xa), Ok(xb)) => xa.cmp(&xb).then_with(|| a.cmp(b)),
            _ => a.cmp(b),
        },
        _ => a.cmp(b),
    }
}

enum ContainerRole {
    Meta,
    ThreadsRoot,
    Thread(String),
    Entries(String),
    Replies(String),
}

fn classify_container(probe: &LoroDoc, cid: &ContainerID) -> Result<ContainerRole> {
    if let ContainerID::Root { name, .. } = cid {
        if name.as_str() == "meta" {
            return Ok(ContainerRole::Meta);
        }
        if name.as_str() == "threads" {
            return Ok(ContainerRole::ThreadsRoot);
        }
        // Note: Loro 1.18 mergeable child maps also use `ContainerID::Root` with an internal
        // namespace prefix, so fall through to `get_path_to_container` to resolve their logical path.
    }
    let path = probe
        .get_path_to_container(cid)
        .ok_or_else(|| anyhow!("Unreachable container in CommentsDoc"))?;
    let keys: Vec<&str> = path
        .iter()
        .map(|(_, idx)| match idx {
            Index::Key(k) => Ok(k.as_str()),
            _ => bail!("Non-map index in CommentsDoc container path"),
        })
        .collect::<Result<_>>()?;
    let threads_cid = probe.get_map("threads").id();
    match keys.as_slice() {
        ["meta"] => Ok(ContainerRole::Meta),
        ["threads"] => Ok(ContainerRole::ThreadsRoot),
        ["threads", target] => {
            let expected =
                ContainerID::new_mergeable(&threads_cid, target, loro::ContainerType::Map);
            ensure!(
                *cid == expected,
                "Non-canonical thread container id for '{target}'"
            );
            Ok(ContainerRole::Thread((*target).to_owned()))
        }
        ["threads", target, "entries"] => {
            let tmap_cid =
                ContainerID::new_mergeable(&threads_cid, target, loro::ContainerType::Map);
            let expected =
                ContainerID::new_mergeable(&tmap_cid, "entries", loro::ContainerType::Map);
            ensure!(
                *cid == expected,
                "Non-canonical entries container id for '{target}'"
            );
            Ok(ContainerRole::Entries((*target).to_owned()))
        }
        ["threads", target, "replies"] => {
            let tmap_cid =
                ContainerID::new_mergeable(&threads_cid, target, loro::ContainerType::Map);
            let expected =
                ContainerID::new_mergeable(&tmap_cid, "replies", loro::ContainerType::Map);
            ensure!(
                *cid == expected,
                "Non-canonical replies container id for '{target}'"
            );
            Ok(ContainerRole::Replies((*target).to_owned()))
        }
        _ => bail!("Unexpected container path in CommentsDoc: {keys:?}"),
    }
}

fn expected_mergeable_map_marker(target_id: Option<&str>, key: &str) -> Option<LoroValue> {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).ok()?;
    let parent = match target_id {
        None => doc.get_map("threads"),
        Some(tid) => {
            let tmap = doc.get_map("threads").ensure_mergeable_map(tid).ok()?;
            doc.commit();
            tmap
        }
    };
    let before = doc.oplog_vv();
    parent.ensure_mergeable_map(key).ok()?;
    doc.commit();
    let start = before.get(&1).copied().unwrap_or(0);
    let end = doc.oplog_vv().get(&1).copied().unwrap_or(0);
    let changes = doc.export_json_in_id_span(loro::IdSpan::new(1, start, end));
    for ch in changes {
        for op in ch.ops {
            if let JsonOpContent::Map(MapOp::Insert { key: op_key, value }) = op.content
                && op_key == key
            {
                return Some(value);
            }
        }
    }
    None
}

fn is_canonical_mergeable_map_insert(
    parent: &LoroMap,
    target_id: Option<&str>,
    key: &str,
    value: &LoroValue,
) -> bool {
    let expected_cid = ContainerID::new_mergeable(&parent.id(), key, loro::ContainerType::Map);
    let current_ok = matches!(
        parent.get(key),
        Some(ValueOrContainer::Container(loro::Container::Map(ref m))) if m.id() == expected_cid
    );
    if !current_ok {
        return false;
    }
    match value {
        LoroValue::Container(cid) => *cid == expected_cid,
        LoroValue::Binary(_) => expected_mergeable_map_marker(target_id, key)
            .is_some_and(|expected_marker| *value == expected_marker),
        _ => false,
    }
}

fn verify_comments_changes(
    probe: &LoroDoc,
    before_vv: &VersionVector,
    after_vv: &VersionVector,
    before_threads: &BTreeMap<String, RawThread>,
    board_id: &str,
    ctx: &VerifyContext<'_>,
) -> Result<()> {
    let mut verified = op_sign::verify_changes(probe, before_vv, after_vv, ctx)?;
    if verified.is_empty() {
        return Ok(());
    }
    // Sort in causal topological order (lamport, peer, counter).
    verified.sort_by_key(|vc| (vc.change.lamport, vc.change.id.peer, vc.change.id.counter));

    let mut entries_state: BTreeMap<(String, String), StoredEntry> = BTreeMap::new();
    let mut replies_state: BTreeMap<(String, String), StoredReply> = BTreeMap::new();
    for (target, raw) in before_threads {
        for (eid, entry) in &raw.entries {
            entries_state.insert((target.clone(), eid.clone()), entry.clone());
        }
        for (rid, reply) in &raw.replies {
            replies_state.insert((target.clone(), rid.clone()), reply.clone());
        }
    }

    for vc in &verified {
        let author_key = vc
            .author_key
            .as_deref()
            .ok_or_else(|| anyhow!("Unsigned change rejected in CommentsDoc"))?;
        let access_rev = vc.access_rev.unwrap_or(0);
        for op in &vc.change.ops {
            let JsonOpContent::Map(map_op) = &op.content else {
                bail!("Non-map op rejected in CommentsDoc");
            };
            match classify_container(probe, &op.container)? {
                ContainerRole::Meta => match map_op {
                    MapOp::Insert { key, value } if key == "board" => {
                        let LoroValue::String(s) = value else {
                            bail!("meta.board must be a string");
                        };
                        ensure!(s.as_str() == board_id, "meta.board mismatch");
                    }
                    MapOp::Insert { key, value } if key == "endorsed" => {
                        ensure!(
                            matches!(value, LoroValue::String(_)),
                            "meta.endorsed must be a string"
                        );
                    }
                    _ => bail!("Disallowed meta mutation in CommentsDoc"),
                },
                ContainerRole::ThreadsRoot => match map_op {
                    MapOp::Insert { key, value } => {
                        ensure!(!key.is_empty() && key.len() <= 256, "Invalid thread target id");
                        ensure!(
                            is_canonical_mergeable_map_insert(&probe.get_map("threads"), None, key, value),
                            "threads entry must be the canonical mergeable child map"
                        );
                    }
                    MapOp::Delete { .. } => bail!("Deleting threads is not allowed in CommentsDoc"),
                },
                ContainerRole::Thread(target_id) => match map_op {
                    MapOp::Insert { key, value } if key == "style" => {
                        let LoroValue::String(s) = value else {
                            bail!("thread.style must be JSON string");
                        };
                        let _: ThreadStyle = serde_json::from_str(s.as_str())
                            .map_err(|_| anyhow!("Invalid thread.style JSON"))?;
                    }
                    MapOp::Insert { key, value } if key == "entries" || key == "replies" => {
                        let Some(ValueOrContainer::Container(loro::Container::Map(tmap))) =
                            probe.get_map("threads").get(&target_id)
                        else {
                            bail!("Missing parent thread map '{target_id}'");
                        };
                        ensure!(
                            is_canonical_mergeable_map_insert(&tmap, Some(&target_id), key, value),
                            "thread.{key} must be the canonical mergeable child map"
                        );
                    }
                    _ => bail!("Disallowed thread map mutation in CommentsDoc"),
                },
                ContainerRole::Entries(target_id) => {
                    let MapOp::Insert { key: entry_id, value } = map_op else {
                        bail!("Deleting entry keys directly is forbidden; use tombstone deleted=true");
                    };
                    let LoroValue::String(raw_json) = value else {
                        bail!("Entry value must be a JSON string");
                    };
                    let next: StoredEntry = serde_json::from_str(raw_json.as_str())
                        .map_err(|_| anyhow!("Invalid StoredEntry JSON"))?;
                    validate_stored_entry(entry_id, &next)?;

                    let map_key = (target_id.clone(), entry_id.clone());
                    let prev_in_order = entries_state.get(&map_key);
                    validate_entry_write(
                        probe,
                        vc,
                        &target_id,
                        entry_id,
                        prev_in_order,
                        &next,
                        author_key,
                        access_rev,
                        ctx.authorizer,
                    )?;
                    entries_state.insert(map_key, next);
                }
                ContainerRole::Replies(target_id) => {
                    let MapOp::Insert { key: reply_id, value } = map_op else {
                        bail!("Deleting reply keys directly is forbidden; use tombstone deleted=true");
                    };
                    let LoroValue::String(raw_json) = value else {
                        bail!("Reply value must be a JSON string");
                    };
                    let next: StoredReply = serde_json::from_str(raw_json.as_str())
                        .map_err(|_| anyhow!("Invalid StoredReply JSON"))?;
                    validate_stored_reply(reply_id, &next)?;

                    let map_key = (target_id.clone(), reply_id.clone());
                    let prev_in_order = replies_state.get(&map_key);
                    validate_reply_write(
                        probe,
                        vc,
                        &target_id,
                        reply_id,
                        prev_in_order,
                        &next,
                        author_key,
                        access_rev,
                        ctx.authorizer,
                    )?;
                    replies_state.insert(map_key, next);
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_entry_write(
    probe: &LoroDoc,
    vc: &VerifiedChange,
    target_id: &str,
    entry_id: &str,
    prev_in_order: Option<&StoredEntry>,
    next: &StoredEntry,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    match prev_in_order {
        None => validate_new_entry(vc, entry_id, next, author_key, access_rev, authorizer),
        Some(prev) => {
            if check_entry_mutation(prev, next, author_key, access_rev, authorizer).is_ok() {
                return Ok(());
            }
            // Handle concurrent valid edits (e.g. B resolving while A concurrently edited text):
            // inspect the exact causal parent state at `vc.change.deps` on a fork.
            if let Some(causal_prev) = entry_at_deps(probe, &vc.change.deps, target_id, entry_id) {
                return check_entry_mutation(&causal_prev, next, author_key, access_rev, authorizer);
            }
            // `entry_id` did not exist at `vc.change.deps`, yet already exists in `prev`:
            // only identical idempotent migrated inserts are allowed to collide on an existing id.
            if prev.migrated && next.migrated && prev == next {
                return validate_new_entry(vc, entry_id, next, author_key, access_rev, authorizer);
            }
            bail!("Cannot overwrite existing entry '{entry_id}' from another author")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_reply_write(
    probe: &LoroDoc,
    vc: &VerifiedChange,
    target_id: &str,
    reply_id: &str,
    prev_in_order: Option<&StoredReply>,
    next: &StoredReply,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    match prev_in_order {
        None => validate_new_reply(vc, reply_id, next, author_key, access_rev, authorizer),
        Some(prev) => {
            if check_reply_mutation(prev, next, author_key, access_rev, authorizer).is_ok() {
                return Ok(());
            }
            if let Some(causal_prev) = reply_at_deps(probe, &vc.change.deps, target_id, reply_id) {
                return check_reply_mutation(&causal_prev, next, author_key, access_rev, authorizer);
            }
            if prev.migrated && next.migrated && prev == next {
                return validate_new_reply(vc, reply_id, next, author_key, access_rev, authorizer);
            }
            bail!("Cannot overwrite existing reply '{reply_id}' from another author")
        }
    }
}

fn signer_holds_board_write(
    vc: &VerifiedChange,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> bool {
    if authorizer.can_write(author_key, Scope::Board) {
        return true;
    }
    if vc.covered_by_seal {
        return true;
    }
    vc.endorsed && authorizer.can_write_at_rev(author_key, Scope::Board, access_rev) != Some(false)
}

fn validate_author_id(
    author_id: &str,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    let id = author_id.trim();
    ensure!(
        !id.is_empty() && id != "device:guest",
        "Rejected unauthenticated author_id '{id}'"
    );
    if let Some(node_hex) = id.strip_prefix("node:") {
        ensure!(
            node_hex.eq_ignore_ascii_case(author_key),
            "author_id node key does not match signer"
        );
        return Ok(());
    }
    if let Some(sub) = id.strip_prefix("google:") {
        ensure!(!sub.is_empty(), "Empty google sub in author_id");
        let member = authorizer
            .member_identity_at_rev(author_key, access_rev)
            .ok_or_else(|| anyhow!("Non-member cannot author google:<sub> comment"))?;
        if !member.sub.is_empty() {
            ensure!(
                member.sub == sub,
                "author_id google sub does not match SignedAccess Member.sub"
            );
        }
        return Ok(());
    }
    bail!("Unsupported author_id scheme '{id}'")
}

fn validate_new_entry(
    vc: &VerifiedChange,
    entry_id: &str,
    next: &StoredEntry,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    if next.migrated {
        ensure!(
            signer_holds_board_write(vc, author_key, access_rev, authorizer),
            "Only edits_board writers may insert migrated legacy comments"
        );
        ensure!(
            entry_id != "legacy",
            "Migrated legacy entry must use a deterministic id, not literal 'legacy'"
        );
        ensure!(
            next.signer.is_empty(),
            "Migrated entry must leave signer empty so migrators do not inherit authorship"
        );
        return Ok(());
    }
    ensure!(
        next.signer == author_key,
        "Entry signer field must match commit author_key"
    );
    validate_author_id(&next.author_id, author_key, access_rev, authorizer)
}

fn validate_new_reply(
    vc: &VerifiedChange,
    reply_id: &str,
    next: &StoredReply,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    if next.migrated {
        ensure!(
            signer_holds_board_write(vc, author_key, access_rev, authorizer),
            "Only edits_board writers may insert migrated legacy replies"
        );
        ensure!(
            reply_id != "legacy",
            "Migrated legacy reply must use a deterministic id, not literal 'legacy'"
        );
        ensure!(
            next.signer.is_empty(),
            "Migrated reply must leave signer empty so migrators do not inherit authorship"
        );
        return Ok(());
    }
    ensure!(
        next.signer == author_key,
        "Reply signer field must match commit author_key"
    );
    validate_author_id(&next.author_id, author_key, access_rev, authorizer)
}

fn is_original_author(
    prev_signer: &str,
    prev_author_id: &str,
    prev_migrated: bool,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> bool {
    if !prev_migrated && !prev_signer.is_empty() && prev_signer == author_key {
        return true;
    }
    // Same SignedAccess Member across multiple devices.
    if !prev_signer.is_empty()
        && let (Some(a), Some(b)) = (
            authorizer.member_identity_at_rev(prev_signer, access_rev),
            authorizer.member_identity_at_rev(author_key, access_rev),
        )
        && !a.member_key.is_empty()
        && a.member_key == b.member_key
    {
        return true;
    }
    // Original author of a migrated entry (or Member editing via verified google:<sub>).
    if let Some(node_hex) = prev_author_id.strip_prefix("node:")
        && node_hex.eq_ignore_ascii_case(author_key)
    {
        return true;
    }
    if let Some(sub) = prev_author_id.strip_prefix("google:")
        && !sub.is_empty()
        && let Some(member) = authorizer.member_identity_at_rev(author_key, access_rev)
        && !member.sub.is_empty()
        && member.sub == sub
    {
        return true;
    }
    false
}

fn check_entry_mutation(
    prev: &StoredEntry,
    next: &StoredEntry,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    if prev == next {
        return Ok(());
    }
    // Immutable identity fields even for the original author.
    ensure!(
        next.id == prev.id
            && next.author_id == prev.author_id
            && next.at_ms == prev.at_ms
            && next.migrated == prev.migrated
            && next.signer == prev.signer,
        "Immutable entry fields cannot be modified"
    );
    if is_original_author(
        &prev.signer,
        &prev.author_id,
        prev.migrated,
        author_key,
        access_rev,
        authorizer,
    ) {
        return Ok(());
    }
    // Non-authors with comments scope may ONLY flip `resolved`.
    let mut only_resolved = prev.clone();
    only_resolved.resolved = next.resolved;
    ensure!(
        *next == only_resolved,
        "Non-author may only toggle entry.resolved"
    );
    Ok(())
}

fn check_reply_mutation(
    prev: &StoredReply,
    next: &StoredReply,
    author_key: &str,
    access_rev: u64,
    authorizer: &dyn Authorizer,
) -> Result<()> {
    if prev == next {
        return Ok(());
    }
    ensure!(
        next.id == prev.id
            && next.entry_id == prev.entry_id
            && next.author_id == prev.author_id
            && next.at_ms == prev.at_ms
            && next.migrated == prev.migrated
            && next.signer == prev.signer,
        "Immutable reply fields cannot be modified"
    );
    ensure!(
        is_original_author(
            &prev.signer,
            &prev.author_id,
            prev.migrated,
            author_key,
            access_rev,
            authorizer,
        ),
        "Only the original author may edit or delete a reply"
    );
    Ok(())
}

fn entry_at_deps(
    probe: &LoroDoc,
    deps: &[loro::ID],
    target_id: &str,
    entry_id: &str,
) -> Option<StoredEntry> {
    let fork = probe.fork_at(&Frontiers::from(deps)).ok()?;
    read_raw_thread(&fork, target_id)?.entries.remove(entry_id)
}

fn reply_at_deps(
    probe: &LoroDoc,
    deps: &[loro::ID],
    target_id: &str,
    reply_id: &str,
) -> Option<StoredReply> {
    let fork = probe.fork_at(&Frontiers::from(deps)).ok()?;
    read_raw_thread(&fork, target_id)?.replies.remove(reply_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op_sign::{MemberIdentity, SigningKeySigner};
    use ed25519_dalek::SigningKey;

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[derive(Default)]
    struct TestAuth {
        editors: BTreeSet<String>,
        commenters: BTreeSet<String>,
        members: BTreeMap<String, MemberIdentity>,
        history: BTreeMap<(String, u64), (bool, bool)>,
    }

    impl TestAuth {
        fn add_editor(&mut self, k: &str, member: Option<MemberIdentity>) {
            self.editors.insert(k.to_owned());
            self.commenters.insert(k.to_owned());
            if let Some(m) = member {
                self.members.insert(k.to_owned(), m);
            }
        }
        fn add_commenter(&mut self, k: &str, member: Option<MemberIdentity>) {
            self.commenters.insert(k.to_owned());
            if let Some(m) = member {
                self.members.insert(k.to_owned(), m);
            }
        }
    }

    impl Authorizer for TestAuth {
        fn can_write(&self, author_key: &str, scope: Scope) -> bool {
            match scope {
                Scope::Board => self.editors.contains(author_key),
                Scope::Comments => self.commenters.contains(author_key),
            }
        }
        fn can_write_at_rev(&self, author_key: &str, scope: Scope, rev: u64) -> Option<bool> {
            if let Some(&(b, c)) = self.history.get(&(author_key.to_owned(), rev)) {
                return Some(match scope {
                    Scope::Board => b,
                    Scope::Comments => c,
                });
            }
            Some(self.can_write(author_key, scope))
        }
        fn member_identity(&self, author_key: &str) -> Option<MemberIdentity> {
            self.members.get(author_key).cloned()
        }
    }

    fn mk_entry(id: &str, signer: &str, author_id: &str, text: &str, at_ms: u64) -> StoredEntry {
        StoredEntry {
            id: id.into(),
            author: "User".into(),
            author_id: author_id.into(),
            signer: signer.into(),
            migrated: false,
            text: text.into(),
            color: DEFAULT_HIGHLIGHT_COLOR,
            label: "Important".into(),
            resolved: false,
            at_ms,
            when: "12:00".into(),
            edited: false,
            deleted: false,
            text_chunks: 0,
            chunk_of: None,
            extra: Extra::new(),
        }
    }

    fn mk_reply(
        entry_id: &str,
        id: &str,
        signer: &str,
        author_id: &str,
        text: &str,
        at_ms: u64,
    ) -> StoredReply {
        StoredReply {
            entry_id: entry_id.into(),
            id: id.into(),
            author: "User".into(),
            author_id: author_id.into(),
            signer: signer.into(),
            migrated: false,
            text: text.into(),
            at_ms,
            when: "12:01".into(),
            edited: false,
            deleted: false,
            text_chunks: 0,
            chunk_of: None,
            extra: Extra::new(),
        }
    }

    fn verify_ctx<'a>(board_id: &'a str, auth: &'a TestAuth) -> VerifyContext<'a> {
        VerifyContext {
            scope: Scope::Comments,
            board_id,
            sender_key: None,
            seal_vv: None,
            authorizer: auth,
        }
    }

    #[test]
    fn concurrent_posts_replies_and_resolves_merge_without_loss() {
        let alice = Arc::new(SigningKeySigner::new(key(1), 1));
        let bob = Arc::new(SigningKeySigner::new(key(2), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(
            alice.author_key_hex(),
            Some(MemberIdentity { sub: "sub-a".into(), member_key: "alice@example.test".into() }),
        );
        auth.add_commenter(bob.author_key_hex(), None);

        let mut doc_a = CommentsDoc::new("b1", Some(alice.clone())).unwrap();
        let snap0 = doc_a.snapshot().unwrap();
        let mut doc_b = CommentsDoc::from_snapshot(&snap0, Some("b1"), Some(bob.clone())).unwrap();

        // Both peers concurrently post on the same brand-new target "item1" (tests ensure_mergeable_map).
        let va0 = doc_a.version();
        let vb0 = doc_b.version();
        let e_a = mk_entry("e-a", alice.author_key_hex(), "google:sub-a", "From Alice", 100);
        let e_b = mk_entry(
            "e-b",
            bob.author_key_hex(),
            &format!("node:{}", bob.author_key_hex()),
            "From Bob",
            200,
        );
        doc_a.put_entry("item1", &e_a).unwrap();
        doc_b.put_entry("item1", &e_b).unwrap();

        let up_a = doc_a.updates_since(&va0).unwrap();
        let up_b = doc_b.updates_since(&vb0).unwrap();
        doc_a.import_verified(&up_b, &verify_ctx("b1", &auth)).unwrap();
        doc_b.import_verified(&up_a, &verify_ctx("b1", &auth)).unwrap();

        let ta = doc_a.effective_thread("item1", "");
        let tb = doc_b.effective_thread("item1", "");
        assert_eq!(ta.entries.len(), 2);
        assert_eq!(tb.entries.len(), 2);

        // Concurrent reply by Bob + resolve by Bob + edit by Alice on e-a all merge cleanly.
        let va1 = doc_a.version();
        let vb1 = doc_b.version();
        let mut e_a_edited = e_a.clone();
        e_a_edited.text = "From Alice (edited)".into();
        e_a_edited.edited = true;
        doc_a.put_entry("item1", &e_a_edited).unwrap();

        let mut e_a_resolved = e_a.clone();
        e_a_resolved.resolved = true;
        doc_b.put_entry("item1", &e_a_resolved).unwrap();
        let r_b = mk_reply(
            "e-a",
            "r-b",
            bob.author_key_hex(),
            &format!("node:{}", bob.author_key_hex()),
            "Bob reply",
            300,
        );
        doc_b.put_reply("item1", &r_b).unwrap();

        let up_a2 = doc_a.updates_since(&va1).unwrap();
        let up_b2 = doc_b.updates_since(&vb1).unwrap();
        doc_a.import_verified(&up_b2, &verify_ctx("b1", &auth)).unwrap();
        doc_b.import_verified(&up_a2, &verify_ctx("b1", &auth)).unwrap();

        let merged_a = doc_a.effective_thread("item1", "");
        let merged_b = doc_b.effective_thread("item1", "");
        assert_eq!(merged_a.entries[0].replies.len(), 1);
        assert_eq!(merged_b.entries[0].replies.len(), 1);
        assert_eq!(merged_a.entries[0].replies[0].text, "Bob reply");
    }

    #[test]
    fn foreign_legacy_and_plain_strings_migrate_idempotently_and_pass_verification() {
        let editor_a = Arc::new(SigningKeySigner::new(key(3), 1));
        let editor_b = Arc::new(SigningKeySigner::new(key(4), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(editor_a.author_key_hex(), None);
        auth.add_editor(editor_b.author_key_hex(), None);

        let foreign_legacy = encode_legacy(&Thread {
            v: 1,
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
            entries: vec![Entry {
                id: "c-99-1".into(),
                author: "External".into(),
                author_id: "node:deadbeef".into(),
                text: "Old structured note".into(),
                color: DEFAULT_HIGHLIGHT_COLOR,
                label: "Important".into(),
                resolved: false,
                at_ms: 50,
                when: "00:00".into(),
                edited: false,
                replies: vec![Reply {
                    id: "r-99-1".into(),
                    author: "External2".into(),
                    author_id: "node:cafebabe".into(),
                    text: "Old reply".into(),
                    at_ms: 55,
                    when: "00:00".into(),
                    edited: false,
                    extra: Extra::new(),
                }],
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });

        let mut doc_a = CommentsDoc::new("b-mig", Some(editor_a.clone())).unwrap();
        let snap0 = doc_a.snapshot().unwrap();
        let mut doc_b = CommentsDoc::from_snapshot(&snap0, Some("b-mig"), Some(editor_b.clone())).unwrap();

        let va = doc_a.version();
        let vb = doc_b.version();
        assert!(doc_a.migrate_thread("item1", &foreign_legacy).unwrap());
        assert!(doc_a.migrate_thread("item2", "Plain legacy string").unwrap());
        assert!(!doc_a.migrate_thread("item1", &foreign_legacy).unwrap(), "idempotent second run");

        // Concurrent migration by editor B produces identical deterministic entries and passes verify.
        assert!(doc_b.migrate_thread("item1", &foreign_legacy).unwrap());
        assert!(doc_b.migrate_thread("item2", "Plain legacy string").unwrap());

        doc_a
            .import_verified(&doc_b.updates_since(&vb).unwrap(), &verify_ctx("b-mig", &auth))
            .unwrap();
        doc_b
            .import_verified(&doc_a.updates_since(&va).unwrap(), &verify_ctx("b-mig", &auth))
            .unwrap();

        let t1 = doc_a.effective_thread("item1", &foreign_legacy);
        assert_eq!(t1.entries.len(), 1);
        assert_eq!(t1.entries[0].id, "c-99-1");
        assert_eq!(t1.entries[0].replies.len(), 1);

        let t2 = doc_a.effective_thread("item2", "Plain legacy string");
        assert_eq!(t2.entries.len(), 1);
        assert!(t2.entries[0].id.starts_with("legacy-"));
        assert_eq!(t2.entries[0].text, "Plain legacy string");

        // Migrator (editor_a) is NOT the original author of foreign entry `c-99-1`, so editing its text is rejected!
        let mut bad_edit = doc_a.thread_raw("item1").unwrap().entries["c-99-1"].clone();
        bad_edit.text = "Hijacked".into();
        let v_bad = doc_a.version();
        doc_a.put_entry("item1", &bad_edit).unwrap();
        assert!(
            doc_b
                .import_verified(&doc_a.updates_since(&v_bad).unwrap(), &verify_ctx("b-mig", &auth))
                .is_err(),
            "migrator cannot edit foreign migrated comment text"
        );
    }

    #[test]
    fn rejects_spoofing_cross_author_edits_unsigned_and_unendorsed_commits() {
        let owner = Arc::new(SigningKeySigner::new(key(5), 2));
        let owner_phone = Arc::new(SigningKeySigner::new(key(6), 2));
        let guest = Arc::new(SigningKeySigner::new(key(7), 2));
        let removed = Arc::new(SigningKeySigner::new(key(8), 1));

        let mut auth = TestAuth::default();
        let owner_member = MemberIdentity { sub: "owner-sub".into(), member_key: "owner@example.test".into() };
        auth.add_editor(owner.author_key_hex(), Some(owner_member.clone()));
        auth.add_editor(owner_phone.author_key_hex(), Some(owner_member));
        auth.add_commenter(guest.author_key_hex(), None);
        auth.history.insert((removed.author_key_hex().into(), 1), (false, true));

        let mut doc_owner = CommentsDoc::new("b-sec", Some(owner.clone())).unwrap();
        let entry = mk_entry("e1", owner.author_key_hex(), "google:owner-sub", "Owner text", 10);
        doc_owner.put_entry("item1", &entry).unwrap();
        let snap1 = doc_owner.snapshot().unwrap();

        // 1. Guest spoofing `google:owner-sub` is rejected.
        let mut doc_guest = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(guest.clone())).unwrap();
        let vg = doc_guest.version();
        doc_guest
            .put_entry("item1", &mk_entry("e-spoof", guest.author_key_hex(), "google:owner-sub", "Spoof", 20))
            .unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_guest.updates_since(&vg).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );

        // 2. Guest posting `device:guest` is rejected.
        let mut doc_guest2 = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(guest.clone())).unwrap();
        let vg2 = doc_guest2.version();
        doc_guest2
            .put_entry("item1", &mk_entry("e-dg", guest.author_key_hex(), "device:guest", "No id", 21))
            .unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_guest2.updates_since(&vg2).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );

        // 3. Guest editing owner's comment text OR tombstoning owner's comment is rejected.
        let mut doc_tamper = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(guest.clone())).unwrap();
        let vt = doc_tamper.version();
        let mut edited = entry.clone();
        edited.text = "Hacked by guest".into();
        doc_tamper.put_entry("item1", &edited).unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_tamper.updates_since(&vt).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );

        let mut doc_del = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(guest.clone())).unwrap();
        let vd = doc_del.version();
        let mut deleted = entry.clone();
        deleted.deleted = true;
        doc_del.put_entry("item1", &deleted).unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_del.updates_since(&vd).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );

        // 4. Guest flipping ONLY `resolved` on owner's comment is ACCEPTED.
        let mut doc_res = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(guest.clone())).unwrap();
        let vr = doc_res.version();
        let mut resolved = entry.clone();
        resolved.resolved = true;
        doc_res.put_entry("item1", &resolved).unwrap();
        doc_owner
            .import_verified(&doc_res.updates_since(&vr).unwrap(), &verify_ctx("b-sec", &auth))
            .unwrap();
        assert!(doc_owner.effective_thread("item1", "").entries[0].resolved);

        // 5. Same Member's second device (`owner_phone`) CAN edit owner's comment.
        let snap2 = doc_owner.snapshot().unwrap();
        let mut doc_phone = CommentsDoc::from_snapshot(&snap2, Some("b-sec"), Some(owner_phone.clone())).unwrap();
        let vp = doc_phone.version();
        let mut phone_edit = doc_phone.thread_raw("item1").unwrap().entries["e1"].clone();
        phone_edit.text = "Updated from phone".into();
        phone_edit.edited = true;
        doc_phone.put_entry("item1", &phone_edit).unwrap();
        doc_owner
            .import_verified(&doc_phone.updates_since(&vp).unwrap(), &verify_ctx("b-sec", &auth))
            .unwrap();
        assert_eq!(doc_owner.effective_thread("item1", "").entries[0].text, "Updated from phone");

        // 6. Unsigned CommentsDoc update is rejected.
        let mut doc_unsigned = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), None).unwrap();
        let vu = doc_unsigned.version();
        doc_unsigned
            .put_entry("item1", &mk_entry("e-u", owner.author_key_hex(), "google:owner-sub", "Unsigned", 30))
            .unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_unsigned.updates_since(&vu).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );

        // 7. Un-endorsed post-removal commit by `removed` claiming rev 1 is rejected.
        let mut doc_rem = CommentsDoc::from_snapshot(&snap1, Some("b-sec"), Some(removed.clone())).unwrap();
        let vrem = doc_rem.version();
        doc_rem
            .put_entry(
                "item1",
                &mk_entry(
                    "e-rem",
                    removed.author_key_hex(),
                    &format!("node:{}", removed.author_key_hex()),
                    "Forged after removal",
                    40,
                ),
            )
            .unwrap();
        assert!(
            doc_owner
                .import_verified(&doc_rem.updates_since(&vrem).unwrap(), &verify_ctx("b-sec", &auth))
                .is_err()
        );
    }

    #[test]
    fn rejects_pending_updates_and_shallow_or_state_only_snapshots() {
        let alice = Arc::new(SigningKeySigner::new(key(30), 1));
        let malloy = Arc::new(SigningKeySigner::new(key(31), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(alice.author_key_hex(), None);
        auth.add_commenter(malloy.author_key_hex(), None);

        let mut doc_a = CommentsDoc::new("b-pend", Some(alice.clone())).unwrap();
        let snap0 = doc_a.snapshot().unwrap();
        let v0 = doc_a.version();
        doc_a
            .put_entry(
                "item1",
                &mk_entry("e1", alice.author_key_hex(), &format!("node:{}", alice.author_key_hex()), "First", 1),
            )
            .unwrap();
        let u1 = doc_a.updates_since(&v0).unwrap();
        let v1 = doc_a.version();
        doc_a
            .put_entry(
                "item1",
                &mk_entry("e2", alice.author_key_hex(), &format!("node:{}", alice.author_key_hex()), "Second", 2),
            )
            .unwrap();
        let u2 = doc_a.updates_since(&v1).unwrap();

        // Pending update `u2` (missing dep `u1`) must be rejected and NOT buffered in live `doc_b`.
        let mut doc_b = CommentsDoc::from_snapshot(&snap0, Some("b-pend"), None).unwrap();
        let refused = doc_b.import_verified(&u2, &verify_ctx("b-pend", &auth)).unwrap_err();
        assert!(ref_editor::is_missing_history(&refused), "{refused:#}");
        // Importing `u1` alone later must NOT reveal `u2`.
        doc_b.import_verified(&u1, &verify_ctx("b-pend", &auth)).unwrap();
        assert_eq!(doc_b.effective_thread("item1", "").entries.len(), 1);
        assert_eq!(doc_b.effective_thread("item1", "").entries[0].id, "e1");

        // Complete out-of-order batch `[u2, u1]` succeeds cleanly.
        let mut doc_c = CommentsDoc::from_snapshot(&snap0, Some("b-pend"), None).unwrap();
        doc_c.import_batch_verified(&[u2, u1], &verify_ctx("b-pend", &auth)).unwrap();
        assert_eq!(doc_c.effective_thread("item1", "").entries.len(), 2);

        // Unsigned comment embedded in a shallow or state-only snapshot must be rejected by `from_snapshot_verified`.
        let forged_raw = LoroDoc::new();
        forged_raw.set_change_merge_interval(-1);
        forged_raw.get_map("meta").insert("board", "b-pend").unwrap();
        forged_raw.commit();
        let f_mid = forged_raw.oplog_frontiers();
        let emap = forged_raw
            .get_map("threads")
            .ensure_mergeable_map("item1")
            .unwrap()
            .ensure_mergeable_map("entries")
            .unwrap();
        let forged_entry = mk_entry(
            "e-forged",
            malloy.author_key_hex(),
            &format!("node:{}", malloy.author_key_hex()),
            "Forged shallow",
            99,
        );
        emap.insert("e-forged", serde_json::to_string(&forged_entry).unwrap()).unwrap();
        forged_raw.commit();

        let shallow_bytes = forged_raw.export(ExportMode::shallow_snapshot(&f_mid)).unwrap();
        assert!(
            CommentsDoc::from_snapshot_verified(&shallow_bytes, "b-pend", &verify_ctx("b-pend", &auth), None)
                .is_err()
        );
        let state_only_bytes = forged_raw.export(ExportMode::state_only(None)).unwrap();
        assert!(
            CommentsDoc::from_snapshot_verified(&state_only_bytes, "b-pend", &verify_ctx("b-pend", &auth), None)
                .is_err()
        );
    }

    #[test]
    fn rejects_child_map_identity_replacement_and_preserves_visible_thread() {
        let alice = Arc::new(SigningKeySigner::new(key(32), 1));
        let malloy = Arc::new(SigningKeySigner::new(key(33), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(alice.author_key_hex(), None);
        auth.add_commenter(malloy.author_key_hex(), None);

        let mut doc_a = CommentsDoc::new("b-map", Some(alice.clone())).unwrap();
        doc_a
            .put_entry(
                "item1",
                &mk_entry("e1", alice.author_key_hex(), &format!("node:{}", alice.author_key_hex()), "Alice comment", 10),
            )
            .unwrap();
        doc_a
            .put_reply(
                "item1",
                &mk_reply("e1", "r1", alice.author_key_hex(), &format!("node:{}", alice.author_key_hex()), "Alice reply", 11),
            )
            .unwrap();
        let snap = doc_a.snapshot().unwrap();

        // Attempt 1: commenter replaces `tmap["entries"]` with a non-canonical LoroMap.
        let doc_rep_entries = CommentsDoc::from_snapshot(&snap, Some("b-map"), Some(malloy.clone())).unwrap();
        let v1 = doc_rep_entries.version();
        let tmap = doc_rep_entries.doc.get_map("threads").ensure_mergeable_map("item1").unwrap();
        tmap.insert_container("entries", LoroMap::new()).unwrap();
        doc_rep_entries.doc.commit();
        assert!(
            doc_a
                .import_verified(&doc_rep_entries.updates_since(&v1).unwrap(), &verify_ctx("b-map", &auth))
                .is_err()
        );

        // Attempt 2: commenter replaces `tmap["replies"]` with a non-canonical LoroMap.
        let doc_rep_replies = CommentsDoc::from_snapshot(&snap, Some("b-map"), Some(malloy.clone())).unwrap();
        let v2 = doc_rep_replies.version();
        let tmap2 = doc_rep_replies.doc.get_map("threads").ensure_mergeable_map("item1").unwrap();
        tmap2.insert_container("replies", LoroMap::new()).unwrap();
        doc_rep_replies.doc.commit();
        assert!(
            doc_a
                .import_verified(&doc_rep_replies.updates_since(&v2).unwrap(), &verify_ctx("b-map", &auth))
                .is_err()
        );

        // Attempt 3: commenter replaces `threads["item1"]` with a non-canonical LoroMap.
        let doc_rep_thread = CommentsDoc::from_snapshot(&snap, Some("b-map"), Some(malloy.clone())).unwrap();
        let v3 = doc_rep_thread.version();
        doc_rep_thread.doc.get_map("threads").insert_container("item1", LoroMap::new()).unwrap();
        doc_rep_thread.doc.commit();
        assert!(
            doc_a
                .import_verified(&doc_rep_thread.updates_since(&v3).unwrap(), &verify_ctx("b-map", &auth))
                .is_err()
        );

        // Visible thread contents remain intact.
        let thread = doc_a.effective_thread("item1", "");
        assert_eq!(thread.entries.len(), 1);
        assert_eq!(thread.entries[0].text, "Alice comment");
        assert_eq!(thread.entries[0].replies.len(), 1);
        assert_eq!(thread.entries[0].replies[0].text, "Alice reply");
    }

    #[test]
    fn legacy_migration_namespaces_colliding_reply_ids_by_parent() {
        let editor = Arc::new(SigningKeySigner::new(key(34), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(editor.author_key_hex(), None);

        let legacy = encode_legacy(&Thread {
            v: 1,
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
            entries: vec![
                Entry {
                    id: "e-parent-1".into(),
                    author: "A".into(),
                    author_id: "node:1111".into(),
                    text: "First parent".into(),
                    color: DEFAULT_HIGHLIGHT_COLOR,
                    label: "Important".into(),
                    resolved: false,
                    at_ms: 10,
                    when: "00:01".into(),
                    edited: false,
                    replies: vec![Reply {
                        id: "r-1".into(),
                        author: "B".into(),
                        author_id: "node:2222".into(),
                        text: "Reply on first".into(),
                        at_ms: 11,
                        when: "00:01".into(),
                        edited: false,
                        extra: Extra::new(),
                    }],
                    extra: Extra::new(),
                },
                Entry {
                    id: "e-parent-2".into(),
                    author: "C".into(),
                    author_id: "node:3333".into(),
                    text: "Second parent".into(),
                    color: DEFAULT_HIGHLIGHT_COLOR,
                    label: "Important".into(),
                    resolved: false,
                    at_ms: 20,
                    when: "00:02".into(),
                    edited: false,
                    replies: vec![Reply {
                        id: "r-1".into(),
                        author: "D".into(),
                        author_id: "node:4444".into(),
                        text: "Reply on second".into(),
                        at_ms: 21,
                        when: "00:02".into(),
                        edited: false,
                        extra: Extra::new(),
                    }],
                    extra: Extra::new(),
                },
            ],
            extra: Extra::new(),
        });

        let mut doc = CommentsDoc::new("b-rcol", Some(editor.clone())).unwrap();
        assert!(doc.migrate_thread("item1", &legacy).unwrap());
        let snap = doc.snapshot().unwrap();
        let verified = CommentsDoc::from_snapshot_verified(&snap, "b-rcol", &verify_ctx("b-rcol", &auth), None).unwrap();
        let thread = verified.effective_thread("item1", &legacy);
        assert_eq!(thread.entries.len(), 2);
        assert_eq!(thread.entries[0].replies.len(), 1);
        assert_eq!(thread.entries[0].replies[0].text, "Reply on first");
        assert_eq!(thread.entries[1].replies.len(), 1);
        assert_eq!(thread.entries[1].replies[0].text, "Reply on second");
    }

    #[test]
    fn enforces_shared_20k_text_limit_on_writes_and_migrates_oversized_multibyte_losslessly() {
        let editor = Arc::new(SigningKeySigner::new(key(35), 1));
        let mut auth = TestAuth::default();
        auth.add_editor(editor.author_key_hex(), None);

        let mut doc = CommentsDoc::new("b-len", Some(editor.clone())).unwrap();
        let ak = editor.author_key_hex();
        let aid = format!("node:{ak}");

        // Multibyte boundary: 'é' is 2 bytes, '😀' is 4 bytes.
        // 19,998 bytes of 'é' (9,999 chars) + 'é' = 20,000 bytes (accepted), + '😀' = 20,002 bytes (rejected).
        let exact_20k = "é".repeat(10_000);
        assert_eq!(exact_20k.len(), 20_000);
        assert!(doc.put_entry("item1", &mk_entry("e-ok", ak, &aid, &exact_20k, 1)).is_ok());

        let over_multibyte = format!("{}{}", "é".repeat(9_999), "😀");
        assert_eq!(over_multibyte.len(), 20_002);
        assert!(doc.put_entry("item1", &mk_entry("e-bad", ak, &aid, &over_multibyte, 2)).is_err());
        assert!(
            doc.put_entry_with_style(
                "item1",
                &mk_entry("e-bad2", ak, &aid, &over_multibyte, 3),
                ThreadStyle::default(),
            )
            .is_err()
        );
        assert!(doc.put_reply("item1", &mk_reply("e-ok", "r-bad", ak, &aid, &over_multibyte, 4)).is_err());

        // Legacy thread with oversized multibyte entry (45,000+ bytes) and oversized multibyte reply migrates losslessly
        // and passes verification on a peer alongside normal entries.
        let huge_entry_text = format!("{}😀{}", "é".repeat(10_000), "漢".repeat(8_500));
        assert!(huge_entry_text.len() > 45_000);
        let huge_reply_text = format!("{}🚀{}", "a".repeat(19_999), "b".repeat(5_000));
        assert!(huge_reply_text.len() > 25_000);

        let legacy = encode_legacy(&Thread {
            v: 1,
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
            entries: vec![Entry {
                id: "leg-huge".into(),
                author: "Old".into(),
                author_id: "node:aaaa".into(),
                text: huge_entry_text.clone(),
                color: DEFAULT_HIGHLIGHT_COLOR,
                label: "Note".into(),
                resolved: false,
                at_ms: 5,
                when: "00:00".into(),
                edited: false,
                replies: vec![Reply {
                    id: "rep-huge".into(),
                    author: "Old2".into(),
                    author_id: "node:bbbb".into(),
                    text: huge_reply_text.clone(),
                    at_ms: 6,
                    when: "00:00".into(),
                    edited: false,
                    extra: Extra::new(),
                }],
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });

        assert!(doc.migrate_thread("item2", &legacy).unwrap());
        let snap = doc.snapshot().unwrap();
        let peer = CommentsDoc::from_snapshot_verified(&snap, "b-len", &verify_ctx("b-len", &auth), None).unwrap();
        let t1 = peer.effective_thread("item1", "");
        assert_eq!(t1.entries.len(), 1);
        assert_eq!(t1.entries[0].text, exact_20k);

        let t2 = peer.effective_thread("item2", &legacy);
        assert_eq!(t2.entries.len(), 1);
        assert_eq!(t2.entries[0].text, huge_entry_text);
        assert_eq!(t2.entries[0].replies.len(), 1);
        assert_eq!(t2.entries[0].replies[0].text, huge_reply_text);
    }

    #[test]
    fn migrated_oversized_edited_legacy_comment_and_reply_keep_full_text() {
        let editor = Arc::new(SigningKeySigner::new(key(36), 1));
        let mut doc = CommentsDoc::new("b-edit", Some(editor)).unwrap();
        let entry_text = format!("{}{}", "x".repeat(20_000), "y".repeat(10_000));
        let reply_text = format!("{}{}", "r".repeat(20_000), "s".repeat(10_000));
        let legacy = encode_legacy(&Thread {
            v: 1,
            highlight_on: true,
            highlight_color: DEFAULT_HIGHLIGHT_COLOR,
            entries: vec![Entry {
                id: "leg-edit".into(),
                author: "Old".into(),
                author_id: "node:aaaa".into(),
                text: entry_text.clone(),
                color: DEFAULT_HIGHLIGHT_COLOR,
                label: "Note".into(),
                resolved: false,
                at_ms: 5,
                when: "00:00".into(),
                edited: true,
                replies: vec![Reply {
                    id: "rep-edit".into(),
                    author: "Old2".into(),
                    author_id: "node:bbbb".into(),
                    text: reply_text.clone(),
                    at_ms: 6,
                    when: "00:00".into(),
                    edited: true,
                    extra: Extra::new(),
                }],
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });
        assert!(doc.migrate_thread("item", &legacy).unwrap());
        let thread = doc.effective_thread("item", &legacy);
        assert_eq!(thread.entries[0].text, entry_text);
        assert!(thread.entries[0].edited);
        assert_eq!(thread.entries[0].replies[0].text, reply_text);
        assert!(thread.entries[0].replies[0].edited);
    }
}
