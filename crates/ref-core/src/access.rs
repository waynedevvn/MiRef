//! Owner-signed board access records and Google identity verification, compatible with Studio.
use crate::i18n::tr;
use crate::{auth, net, Core, Effect};
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const SIGNING_CONTEXT: &[u8] = b"miref-board-access-v1\0";
const OWNER_PIN_CONTEXT: &[u8] = b"miref-owner-pin-v1\0";
const TOKEN_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
const CERTS_RETRY_MS: u64 = 5 * 60 * 1000;
const MAX_REQUESTS: usize = 50;
const REQUEST_GAP_MS: u64 = 2_000;
const OWNER_REPLY_MS: u64 = 15_000;
const APPROVAL_FALLBACK_MS: u64 = 2_000;
// Give the owner-side rate limit a margin for differences in request transit time.
const JOIN_RETRY_MS: u64 = REQUEST_GAP_MS + 500;

/// A member's permission on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    /// The account that owns the board; any of its devices signs access lists.
    Owner,
    /// May invite people, change editors and viewers, and manage guest links.
    Manager,
    /// May modify board content.
    Editor,
    /// May read board content.
    Viewer,
}

/// A verified Google account and its admitted devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    /// Normalized Google email.
    pub email: String,
    /// Google display name.
    pub name: String,
    /// Account permission.
    pub role: Role,
    /// Authorized device public keys.
    pub nodes: Vec<String>,
    /// Google profile photo, omitted for compatibility with older signatures.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub picture: String,
}

/// The canonical signed payload; field order is part of the wire format.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessBody {
    /// Board library id.
    pub board: String,
    /// The device that first shared the board; joiners pin it as the board's root.
    pub owner_node: String,
    /// Monotonically increasing revision.
    pub rev: u64,
    /// Authorized accounts.
    pub members: Vec<Member>,
    /// Node that signed this revision (empty in v1 records, which `owner_node` signed).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signer: String,
    /// Public keys of saved recovery keys; each may act as the owner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovery: Vec<String>,
    /// Email the owner offered ownership to, until that person accepts.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pending_owner: String,
    /// Guest links that admit people without an account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    /// Devices admitted through guest links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guests: Vec<Guest>,
}

/// A guest link; possession of its secret (whose hash is stored here) admits a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    /// Short random id carried in the link.
    pub id: String,
    /// Permission given to people who join with it (viewer or editor).
    pub role: Role,
    /// Joins wait for an owner or manager to let them in.
    #[serde(default)]
    pub approval: bool,
    /// Milliseconds since the Unix epoch after which the link stops working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Maximum number of devices the link admits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// Devices admitted so far.
    #[serde(default)]
    pub uses: u32,
    /// SHA-256 of the link secret, lowercase hex.
    pub secret_hash: String,
    /// Revoked links admit nobody new.
    #[serde(default)]
    pub revoked: bool,
}

/// A device admitted through a guest link, without a verified account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guest {
    /// Device public key.
    pub node: String,
    /// Name the guest typed.
    pub name: String,
    /// Viewer or editor.
    pub role: Role,
    /// Id of the link it came through.
    pub link: String,
}

/// An access payload signed by its owner's node key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedAccess {
    /// Signed payload.
    pub body: AccessBody,
    /// Ed25519 signature in hex.
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerPin {
    board: String,
    owner_node: String,
    signature: String,
}

#[derive(Clone, PartialEq, Eq)]
struct VerifiedAccess {
    me: String,
    record: SignedAccess,
    pin: Option<OwnerPin>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Message {
    Request {
        token: String,
        #[serde(default)]
        approval_status: bool,
    },
    Record(SignedAccess),
    Denied { reason: String },
    /// Ask for the records after `since` when a pushed record skips revisions.
    Need { since: u64 },
    /// Consecutive records, oldest first.
    History(Vec<SignedAccess>),
    /// Join through a guest link; a valid Google token makes the joiner a member instead of a guest.
    LinkJoin {
        link: String,
        secret: String,
        name: String,
        #[serde(default)]
        token: Option<String>,
        /// Older guests omit this field and cannot read the new reply.
        #[serde(default)]
        approval_status: bool,
    },
    AwaitingApproval { link: Option<String> },
    /// Prove a recovery key: `signature` by `key` over the recovery challenge for this node.
    Recover { key: String, signature: String },
}

#[derive(Clone)]
pub(crate) struct Request {
    pub(crate) node: String,
    pub(crate) user: auth::User,
    /// Guest link the request came through; `None` for a verified account.
    pub(crate) link: Option<String>,
    /// The joiner signed in, so admission makes them a member rather than a guest.
    pub(crate) verified: bool,
}

pub(crate) struct Pending {
    pub(crate) owner: String,
    pub(crate) since: u64,
    pub(crate) asked_at: Option<u64>,
    pub(crate) approval_confirmed: bool,
    /// Retry silence once per connection so an older owner receives at most one repeat.
    pub(crate) retried: bool,
    /// Guest link id and secret from the invite link.
    pub(crate) grant: Option<(String, String)>,
}

impl Pending {
    pub(crate) fn waiting_for_approval(&self, now: u64) -> bool {
        self.asked_at.is_some_and(|at| {
            self.approval_confirmed || now.saturating_sub(at) >= APPROVAL_FALLBACK_MS
        })
    }
}

/// Access state and device-bound identity, kept separately from the shell's account status.
#[derive(Default)]
pub struct State {
    pub(crate) records: BTreeMap<String, SignedAccess>,
    pins: BTreeMap<String, OwnerPin>,
    pub(crate) pending: BTreeMap<String, Pending>,
    /// Boards the guest chose to wait for in the background and should auto-open once admitted.
    pub(crate) auto_open: BTreeSet<String>,
    /// Explicit board targeted by the Share dialog (e.g. from a background access-request alert).
    pub(crate) share_board: Option<String>,
    pub(crate) requests: BTreeMap<String, BTreeMap<String, Request>>,
    pub(crate) notice: BTreeMap<String, String>,
    pub(crate) client_id: String,
    /// Additional accepted peer ID token audiences baked via `MIREF_OAUTH_LEGACY_CLIENT_IDS`.
    legacy_client_ids: Vec<String>,
    pub(crate) token: Option<String>,
    pub(crate) pending_token: Option<String>,
    pub(crate) resume_host: Option<String>,
    pub(crate) resume_link: Option<String>,
    pub(crate) invite_email: String,
    pub(crate) transfer_email: String,
    pub(crate) invite_role: Option<Role>,
    pub(crate) request_roles: BTreeMap<String, Role>,
    pub(crate) dismissed_alert: BTreeMap<String, usize>,
    last_request: BTreeMap<(String, String), u64>,
    /// Last `(rev, now_ms)` at which a removal record was sent to a formerly-admitted peer on `PeerSeen`.
    last_removed_notice: BTreeMap<(String, String), (u64, u64)>,
    /// Guest link secrets this device created, so it can copy them again (board -> link id -> secret).
    pub(crate) link_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// Inviter tickets from opened links, kept in memory until a signed access record admits this device
    /// and names the ticket's node as a member (board -> ticket); only then saved for relaunches.
    link_peers: BTreeMap<String, String>,
    /// Recovery key the user loaded to reclaim a board's ownership on this device.
    pub(crate) recovery_key: Option<(String, [u8; 32])>,
    /// Name a guest shows to others when joining without an account.
    pub(crate) guest_name: String,
    /// Options for the next guest link created in the Share dialog.
    pub(crate) link_role: Option<Role>,
    pub(crate) link_approval: Option<bool>,
    certs_fetched: Option<u64>,
    deferred: BTreeMap<(String, String), (String, bool)>,
    /// Cache of the latest verified `(me, record, pin)` per board so repeated permission checks
    /// skip redundant Ed25519 verifications while the record and pin are unchanged.
    verified: std::cell::RefCell<BTreeMap<String, VerifiedAccess>>,
}

/// Optional comma-separated list of legacy Google OAuth client ids baked at build time
/// (`MIREF_OAUTH_LEGACY_CLIENT_IDS`). Accepted as peer ID token audiences alongside the app's
/// own client id during an OAuth client switch; sign-in still uses only the primary client id.
const COMPILED_LEGACY_CLIENT_IDS: Option<&str> = option_env!("MIREF_OAUTH_LEGACY_CLIENT_IDS");

fn parse_client_ids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for id in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !out.iter().any(|existing| existing == id) {
            out.push(id.to_owned());
        }
    }
    out
}

fn compiled_legacy_client_ids() -> Vec<String> {
    COMPILED_LEGACY_CLIENT_IDS.map(parse_client_ids).unwrap_or_default()
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            legacy_client_ids: compiled_legacy_client_ids(),
            ..Self::default()
        }
    }

    pub(crate) fn clear_verified(&mut self) {
        self.verified.get_mut().clear();
    }
}

/// The nonce Google must sign for a particular device key.
pub fn identity_nonce(node: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("miref-identity-v1:{node}").as_bytes()))
}

fn signing_bytes(body: &AccessBody) -> Result<Vec<u8>> {
    let mut bytes = SIGNING_CONTEXT.to_vec();
    bytes.extend(serde_json::to_vec(body)?);
    Ok(bytes)
}

fn pin_bytes(board: &str, owner: &str) -> Vec<u8> {
    let mut bytes = OWNER_PIN_CONTEXT.to_vec();
    bytes.extend(board.as_bytes());
    bytes.push(0);
    bytes.extend(owner.as_bytes());
    bytes
}

fn valid_pin(core: &Core, pin: &OwnerPin, board: &str) -> bool {
    pin.board == board && pin.owner_node != core.device.node_id()
        && verify_node_signature(&core.device.node_id(), &pin_bytes(board, &pin.owner_node), &pin.signature)
}

fn hex(bytes: &str) -> Option<Vec<u8>> {
    if !bytes.len().is_multiple_of(2) { return None; }
    (0..bytes.len()).step_by(2)
        .map(|i| u8::from_str_radix(bytes.get(i..i + 2)?, 16).ok()).collect()
}

fn node_key(node: &str) -> Option<[u8; 32]> {
    if node.len() == 64 {
        if node.bytes().any(|b| b.is_ascii_uppercase()) { return None; }
        return hex(node)?.try_into().ok();
    }
    if node.len() != 52 { return None; }
    let mut bytes = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in node.bytes() {
        let v = match b.to_ascii_uppercase() {
            b'A'..=b'Z' => b.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | u32::from(v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    if acc != 0 { return None; }
    bytes.try_into().ok()
}

/// Verify a transport node signature, accepting iroh's hex and base32 public key encodings.
pub fn verify_node_signature(node: &str, bytes: &[u8], signature: &str) -> bool {
    let Some(key) = node_key(node).and_then(|b| ed25519_dalek::VerifyingKey::from_bytes(&b).ok()) else {
        return false;
    };
    let Some(signature) = hex(signature).and_then(|b| ed25519_dalek::Signature::from_slice(&b).ok()) else {
        return false;
    };
    key.verify_strict(bytes, &signature).is_ok()
}

/// The node that signed a record (v1 records were always signed by `owner_node`).
pub fn signer_of(body: &AccessBody) -> &str {
    if body.signer.is_empty() { &body.owner_node } else { &body.signer }
}

/// Nodes allowed to act as the owner: the owner account's devices and saved recovery keys.
pub fn owner_nodes(body: &AccessBody) -> BTreeSet<String> {
    body.members.iter().filter(|m| m.role == Role::Owner).flat_map(|m| m.nodes.iter().cloned())
        .chain(body.recovery.iter().cloned()).collect()
}

/// Nodes allowed to sign the next record: owner nodes plus every manager's devices.
pub fn signers(body: &AccessBody) -> BTreeSet<String> {
    let mut out = owner_nodes(body);
    out.extend(body.members.iter().filter(|m| m.role == Role::Manager).flat_map(|m| m.nodes.iter().cloned()));
    out
}

/// Check the board, pinned root, one owner, and that an allowed signer signed it.
pub fn is_authentic(record: &SignedAccess, board: &str, root: &str) -> bool {
    let body = &record.body;
    let signer = signer_of(body);
    body.board == board && body.owner_node == root
        && body.members.iter().filter(|m| m.role == Role::Owner).count() == 1
        && signers(body).contains(signer)
        && signing_bytes(body).is_ok_and(|b| verify_node_signature(signer, &b, &record.signature))
}

fn same_people(a: &AccessBody, b: &AccessBody, roles: &[Role]) -> bool {
    let pick = |body: &AccessBody| -> Vec<Member> {
        let mut out: Vec<Member> = body.members.iter().filter(|m| roles.contains(&m.role)).cloned().collect();
        out.sort_by(|x, y| x.email.cmp(&y.email));
        out
    };
    pick(a) == pick(b)
}

/// Whether `next` may follow `prev`: right board and revision, signed by someone `prev` trusts,
/// and a manager only touched editors, viewers, guests and links.
pub fn verify_next(prev: &SignedAccess, next: &SignedAccess) -> Result<()> {
    let (p, n) = (&prev.body, &next.body);
    ensure!(n.board == p.board && n.owner_node == p.owner_node, "Access record is for another board");
    ensure!(Some(n.rev) == p.rev.checked_add(1), "Access record skips a revision");
    ensure!(is_authentic(next, &p.board, &p.owner_node), "Access record signature is not valid");
    let signer = signer_of(n);
    if !p.pending_owner.is_empty()
        && p.members.iter().any(|m| m.email == p.pending_owner && m.nodes.iter().any(|x| x == signer))
    {
        let mut expected = p.clone();
        for m in &mut expected.members {
            if m.role == Role::Owner { m.role = Role::Manager; }
            if m.email == p.pending_owner { m.role = Role::Owner; }
        }
        expected.pending_owner.clear();
        expected.rev = n.rev;
        expected.signer = n.signer.clone();
        ensure!(&expected == n, "Accepting ownership may not change anything else");
        return Ok(());
    }
    ensure!(signers(p).contains(signer), "This device may not change access to the board");
    if !owner_nodes(p).contains(signer) {
        ensure!(same_people(p, n, &[Role::Owner, Role::Manager]), "Only the owner can change the owner or managers");
        ensure!(p.recovery == n.recovery && p.pending_owner == n.pending_owner,
            "Only the owner can change recovery keys or ownership");
        ensure!(n.guests.iter().all(|g| matches!(g.role, Role::Editor | Role::Viewer))
            && n.links.iter().all(|l| matches!(l.role, Role::Editor | Role::Viewer)),
            "Guests can only view or edit");
    }
    Ok(())
}

pub(crate) fn record(core: &Core, board: &str) -> Option<SignedAccess> {
    if !crate::sync::valid_board_id(board) { return None; }
    let record = core.access.records.get(board).cloned().or_else(|| {
        serde_json::from_slice(&core.store.read(&format!("access/{board}.json"))?).ok()
    })?;
    let me = core.device.node_id();
    let pin = if record.body.owner_node == me {
        None
    } else {
        Some(core.access.pins.get(board).cloned().or_else(|| {
            serde_json::from_slice(&core.store.read(&format!("access/{board}.pin.json"))?).ok()
        })?)
    };
    if core.access.verified.borrow().get(board).is_some_and(|v| {
        v.me == me && v.record == record && v.pin == pin
    }) {
        return Some(record);
    }
    let trusted = match &pin {
        None => is_authentic(&record, board, &me),
        Some(pin) => valid_pin(core, pin, board)
            && pin.owner_node == record.body.owner_node
            && is_authentic(&record, board, &pin.owner_node),
    };
    if trusted {
        core.access.verified.borrow_mut().insert(
            board.to_owned(),
            VerifiedAccess { me, record: record.clone(), pin },
        );
        Some(record)
    } else {
        core.access.verified.borrow_mut().remove(board);
        None
    }
}

/// Permission for a device: its account's role, or its guest role.
pub fn role_of(record: &SignedAccess, node: &str) -> Option<Role> {
    record.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)).map(|m| m.role)
        .or_else(|| record.body.guests.iter().find(|g| g.node == node).map(|g| g.role))
}

/// Whether a device may change who has access (owner devices, managers, recovery keys).
pub fn can_manage(record: &SignedAccess, node: &str) -> bool {
    signers(&record.body).contains(node)
}

/// Whether a device belongs to the owner account.
pub fn is_owner(record: &SignedAccess, node: &str) -> bool {
    owner_nodes(&record.body).contains(node)
}

/// Whether a node's document updates may be accepted.
pub fn can_write(core: &Core, board: &str, node: &str) -> bool {
    record(core, board).and_then(|r| role_of(&r, node)).is_some_and(|r| r != Role::Viewer)
}

/// Whether `node` belongs to a verified member account on `board` (not a guest link).
pub fn is_member(core: &Core, board: &str, node: &str) -> bool {
    record(core, board)
        .is_some_and(|r| r.body.members.iter().any(|m| m.nodes.iter().any(|n| n == node)))
}

/// Whether this device already has a valid signed access record granting a role on `board`.
pub(crate) fn has_device_access(core: &Core, board: &str) -> bool {
    let me = core.device.node_id();
    !me.is_empty() && record(core, board).is_some_and(|r| role_of(&r, &me).is_some())
}

/// Identity for this device from `board`'s signed access record when Google status is absent.
pub(crate) fn device_peer_user(core: &Core, board: &str) -> Option<net::PeerUser> {
    let me = core.device.node_id();
    if me.is_empty() { return None; }
    let rec = record(core, board)?;
    let (name, email, picture) = identity(&rec, &me)?;
    Some(net::PeerUser { name, email, color: core.user_color(), picture })
}

/// Name, email and picture of a device: its account, or the name a guest typed (no email, no picture).
pub(crate) fn identity(record: &SignedAccess, node: &str) -> Option<(String, String, String)> {
    match record.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)) {
        Some(m) => Some((m.name.clone(), m.email.clone(), m.picture.clone())),
        None => record.body.guests.iter().find(|g| g.node == node)
            .map(|g| (g.name.clone(), String::new(), String::new())),
    }
}

/// A viewer (no board library) whose join ended stays on the join dialog, which shows `notice`.
pub(crate) fn show_ended(core: &mut Core, board: &str, notice: String) -> Vec<Effect> {
    core.access.notice.insert(board.into(), notice);
    if let Some(id) = core.board_id.clone() {
        crate::library::release_writer(core, &id);
    }
    core.board = None;
    core.board_id = Some(board.into());
    core.selection.clear();
    core.popover = None;
    core.dialog = Some(crate::ui::Panel::Share);
    vec![Effect::BoardChanged, Effect::View]
}

/// Drop all access state belonging to a deleted board.
pub fn forget(core: &mut Core, board: &str) {
    if !crate::sync::valid_board_id(board) { return; }
    core.access.records.remove(board);
    core.access.pins.remove(board);
    core.access.verified.get_mut().remove(board);
    core.access.pending.remove(board);
    core.access.auto_open.remove(board);
    if core.access.share_board.as_deref() == Some(board) {
        core.access.share_board = None;
    }
    core.access.requests.remove(board);
    core.access.notice.remove(board);
    core.access.dismissed_alert.remove(board);
    core.access.last_request.retain(|(b, _), _| b != board);
    core.access.last_removed_notice.retain(|(b, _), _| b != board);
    core.access.deferred.retain(|(b, _), _| b != board);
    let _ = core.store.remove(&format!("access/{board}.json"));
    let _ = core.store.remove(&format!("access/{board}.pin.json"));
    let _ = core.store.remove(&join_link_path(board));
    drop_peer_ticket(core, board);
    crate::keep::forget(core, board);
}

/// Verified `Name (email)` of a device, suitable for version history labels.
pub fn person(core: &Core, board: &str, node: &str) -> Option<String> {
    let (name, email, _) = identity(&record(core, board)?, node)?;
    Some(display(&name, &email)).filter(|s| !s.trim().is_empty())
}

pub(crate) fn person_name(core: &Core, board: &str, node: &str) -> Option<String> {
    let (name, email, _) = identity(&record(core, board)?, node)?;
    Some(display_name(&name, &email)).filter(|s| !s.trim().is_empty())
}

/// "Name (email)" for a board member known by name, so a version author shows who exactly made it.
pub(crate) fn person_by_name(core: &Core, board: &str, name: &str) -> Option<String> {
    let record = record(core, board)?;
    match record.body.members.iter().find(|m| m.name.trim() == name.trim()) {
        Some(member) => Some(display(&member.name, &member.email)),
        None => record.body.guests.iter().find(|g| g.name.trim() == name.trim()).map(|g| g.name.trim().to_owned()),
    }
}

pub(crate) fn display_name(name: &str, email: &str) -> String {
    if name.trim().is_empty() { email.into() } else { name.trim().into() }
}

pub(crate) fn owner_info(core: &Core, board: &str) -> Option<(String, String)> {
    let record = record(core, board)?;
    let owner = record.body.members.iter().find(|m| m.role == Role::Owner)?;
    Some((display_name(&owner.name, &owner.email), owner.email.clone()))
}

pub(crate) fn board_title(core: &Core, board: &str) -> String {
    if core.board_id.as_deref() == Some(board)
        && let Some(title) = core.board.as_ref().map(|b| b.title().trim()).filter(|t| !t.is_empty())
    {
        return title.to_owned();
    }
    crate::library::list(core)
        .into_iter()
        .find(|summary| summary.id == board && !summary.title.trim().is_empty())
        .map_or_else(|| board.to_owned(), |summary| summary.title)
}

pub(crate) fn initials(name: &str, email: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('?');
        let b = words[1].chars().next().unwrap_or('?');
        return format!("{a}{b}").to_uppercase();
    }
    let source = if !words.is_empty() { words[0] } else { email.split('@').next().unwrap_or("?") };
    let out: String = source.chars().take(2).collect();
    if out.is_empty() { "?".into() } else { out.to_uppercase() }
}

pub(crate) fn is_unreachable(core: &Core, pending: &Pending) -> bool {
    pending.asked_at.is_none() && core.device.now_ms().saturating_sub(pending.since) >= OWNER_REPLY_MS
}

fn display(name: &str, email: &str) -> String {
    if name.trim().is_empty() || name.eq_ignore_ascii_case(email) { email.into() }
    else if email.trim().is_empty() { name.trim().into() }
    else { format!("{} ({email})", name.trim()) }
}

pub(crate) fn allow(core: &Core, board: &str) -> Effect {
    let me = core.device.node_id();
    let nodes = record(core, board).map(|r| all_nodes(&r).into_iter().filter(|n| *n != me).collect())
        .unwrap_or_else(|| core.access.pending.get(board).map(|p| vec![p.owner.clone()]).unwrap_or_default());
    Effect::Net(net::Out::Allow { board: board.into(), nodes: Some(nodes) })
}

/// Peers this device should dial when joining or rejoining `board`: every other verified member
/// device in the saved access record, or the inviter while a join request is pending.
/// The core never asks for a guest to be dialled: an offline guest would be dialled forever.
/// Guests reach each other in the transport, which dials the guests a member device reports online
/// (see docs/specs/2026-11-23-guest-mesh.md). Returns empty when this device is no longer in the access record.
///
/// The inviter's saved ticket stands in for its bare node id: it holds the addresses a restored guest
/// needs to reach a LAN-only owner that sends no LAN beacon (re-QA N1, 29/11).
///
/// While a link join waits for admission, the held ticket of the pending inviter stands in instead, so a
/// transport restart (retry) dials the same addresses as the first join, with nothing saved yet.
pub(crate) fn dial_peers(core: &Core, board: &str) -> Vec<String> {
    let nodes = dial_nodes(core, board);
    let held = core.access.link_peers.get(board).and_then(|ticket| {
        let node = crate::sync::peer_node(ticket)?;
        core.access.pending.get(board).is_some_and(|p| p.owner == node).then(|| (node, ticket.clone()))
    });
    let Some((node, ticket)) = held.or_else(|| peer_ticket(core, board)) else { return nodes };
    nodes.into_iter().map(|n| if n == node { ticket.clone() } else { n }).collect()
}

/// Node ids behind [`dial_peers`], without the saved ticket.
pub(crate) fn dial_nodes(core: &Core, board: &str) -> Vec<String> {
    let me = core.device.node_id();
    if let Some(r) = record(core, board) {
        if role_of(&r, &me).is_some() {
            return member_nodes(&r).into_iter().filter(|n| *n != me).collect();
        }
        return Vec::new();
    }
    core.access.pending.get(board).map(|p| vec![p.owner.clone()]).unwrap_or_default()
}

fn member_nodes(record: &SignedAccess) -> BTreeSet<String> {
    record.body.members.iter().flat_map(|m| m.nodes.iter().cloned()).collect()
}

fn all_nodes(record: &SignedAccess) -> BTreeSet<String> {
    record.body.members.iter().flat_map(|m| m.nodes.iter().cloned())
        .chain(record.body.guests.iter().map(|g| g.node.clone())).collect()
}

/// Screen fixtures: sign a list where this device owns `board` and `editors` (name, node) may edit.
pub(crate) fn fixture_owner(core: &mut Core, board: &str, editors: &[(&str, String)]) -> Result<()> {
    let me = core.device.node_id();
    let mut members = vec![Member {
        email: "mai@example.com".into(), name: "Mai Tran".into(), role: Role::Owner, nodes: vec![me.clone()], picture: String::new(),
    }];
    for (name, node) in editors {
        let email = match *name {
            "Ana Nguyen" => "ana@example.com",
            "Minh Le" => "minh@example.com",
            "Linh Vo" => "linh@example.com",
            _ => "peer@example.com",
        }.into();
        members.push(Member { email, name: (*name).into(), role: Role::Editor, nodes: vec![node.clone()], picture: String::new() });
    }
    let signed = sign(core, AccessBody { board: board.into(), owner_node: me, rev: 1, members, ..Default::default() })?;
    save(core, signed)
}

const HISTORY_KEEP: usize = 128;

fn history(core: &Core, board: &str) -> Vec<SignedAccess> {
    core.store.read(&format!("access/{board}.log.json"))
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(core: &mut Core, record: SignedAccess) -> Result<()> {
    let board = record.body.board.clone();
    let mut log = history(core, &board);
    log.retain(|r| r.body.rev < record.body.rev);
    log.push(record.clone());
    if log.len() > HISTORY_KEEP { log.drain(..log.len() - HISTORY_KEEP); }
    core.store.write(&format!("access/{board}.json"), &serde_json::to_vec(&record)?)?;
    core.store.write(&format!("access/{board}.log.json"), &serde_json::to_vec(&log)?)?;
    core.access.records.insert(board, record);
    Ok(())
}

fn pin_owner(core: &mut Core, board: &str, owner: &str) -> Result<()> {
    let pin = OwnerPin { board: board.into(), owner_node: owner.into(), signature: core.device.sign(&pin_bytes(board, owner)) };
    ensure!(valid_pin(core, &pin, board), "Device signing failed");
    core.store.write(&format!("access/{board}.pin.json"), &serde_json::to_vec(&pin)?)?;
    core.access.pins.insert(board.into(), pin);
    Ok(())
}

pub(crate) fn sign(core: &Core, mut body: AccessBody) -> Result<SignedAccess> {
    body.signer = core.device.node_id();
    let signature = core.device.sign(&signing_bytes(&body)?);
    let signed = SignedAccess { body, signature };
    let root = signed.body.owner_node.clone();
    ensure!(is_authentic(&signed, &signed.body.board, &root), "Device signing failed");
    Ok(signed)
}

fn hex_of(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn sign_with_key(secret: &[u8; 32], mut body: AccessBody) -> Result<SignedAccess> {
    use ed25519_dalek::Signer;
    let key = ed25519_dalek::SigningKey::from_bytes(secret);
    body.signer = hex_of(key.verifying_key().as_bytes());
    let signature = hex_of(&key.sign(&signing_bytes(&body)?).to_bytes());
    Ok(SignedAccess { body, signature })
}

pub(crate) fn send(board: &str, node: &str, message: &impl Serialize) -> Effect {
    Effect::Net(net::Out::Access {
        board: board.into(), node: node.into(), bytes: serde_json::to_vec(message).unwrap_or_default(),
    })
}

/// Prepare an authenticated host; the first sharer becomes the signing owner.
pub fn prepare_host(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    ensure!(crate::sync::valid_board_id(board), "Invalid board id");
    let me = core.device.node_id();
    if let Some(current) = record(core, board) {
        ensure!(role_of(&current, &me).is_some(), "{}", tr("You no longer have access to this board."));
    } else {
        // A guest that reached the board through the keeper has no record yet: it never becomes an owner.
        ensure!(join_link(core, board).is_none() && !crate::keep::holds(core, board), "{}",
            tr("Ask the board owner for a new invite link."));
        let user = core.auth.user.as_ref().context(tr("Sign in with Google to share or join boards."))?;
        ensure!(core.access.token.is_some(), "{}", tr("Confirm your Google account"));
        let owner = Member {
            email: user.email.trim().to_lowercase(), name: user.name.clone(), role: Role::Owner,
            nodes: vec![me.clone()], picture: clean_picture(&user.picture),
        };
        let signed = sign(core, AccessBody { board: board.into(), owner_node: me, rev: 1, members: vec![owner], ..Default::default() })?;
        save(core, signed)?;
    }
    core.access.notice.remove(board);
    Ok(vec![allow(core, board)])
}

/// The signed record that removed `node` from `board`, if `node` had a role in an earlier
/// revision in the access log and no longer has a role in `current`.
fn removal_record(core: &Core, board: &str, node: &str, current: &SignedAccess) -> Option<SignedAccess> {
    if role_of(current, node).is_some() {
        return None;
    }
    let log = history(core, board);
    let last_admitted = log.iter().rposition(|r| role_of(r, node).is_some())?;
    Some(log.get(last_admitted + 1).cloned().unwrap_or_else(|| current.clone()))
}

fn request_join(core: &mut Core, board: &str, node: &str) -> Vec<Effect> {
    let fallback_name = crate::identity::author_name(core);
    let Some(pending) = core.access.pending.get(board) else { return Vec::new() };
    let message = if let Some((key_board, secret)) = &core.access.recovery_key && key_board == board {
        let (key, signature) = recovery_proof(secret, board, &core.device.node_id());
        Message::Recover { key, signature }
    } else if let Some((link, secret)) = &pending.grant {
        let typed = core.access.guest_name.trim();
        // A name typed on the join screen wins; otherwise join under the same name presence and
        // comments use, never the reader's "Me" placeholder.
        let name = if !typed.is_empty() && !crate::identity::is_self_alias(typed) {
            typed.to_owned()
        } else {
            fallback_name
        };
        Message::LinkJoin { link: link.clone(), secret: secret.clone(), name, token: core.access.token.clone(), approval_status: true }
    } else if let Some(token) = &core.access.token {
        Message::Request { token: token.clone(), approval_status: true }
    } else {
        return Vec::new();
    };
    let now = core.device.now_ms();
    let pending = core.access.pending.get_mut(board).expect("pending join");
    pending.retried = pending.asked_at.is_some();
    pending.asked_at.get_or_insert(now);
    vec![send(board, node, &message)]
}

pub(crate) fn peer_seen(core: &mut Core, board: &str, node: &str) -> Vec<Effect> {
    if let Some(pending) = core.access.pending.get(board) {
        if pending.owner != node || pending.asked_at.is_some() { return Vec::new(); }
        return request_join(core, board, node);
    } else if let Some(current) = record(core, board) {
        if role_of(&current, node).is_some() {
            return vec![send(board, node, &Message::Record(current))];
        }
        if let Some(removed) = removal_record(core, board, node, &current) {
            let now = core.device.now_ms();
            let key = (board.to_string(), node.to_string());
            let recently_sent = core.access.last_removed_notice.get(&key)
                .is_some_and(|&(rev, last)| rev == removed.body.rev && now.saturating_sub(last) < REQUEST_GAP_MS);
            if !recently_sent {
                if core.access.last_removed_notice.len() >= MAX_REQUESTS * 4 {
                    core.access.last_removed_notice.retain(|_, (_, last)| now.saturating_sub(*last) < REQUEST_GAP_MS);
                }
                core.access.last_removed_notice.insert(key, (removed.body.rev, now));
                return vec![send(board, node, &Message::Record(removed))];
            }
        }
    }
    Vec::new()
}

pub(crate) fn peer_down(core: &mut Core, board: &str, node: &str) {
    if let Some(pending) = core.access.pending.get_mut(board)
        && pending.owner == node
        && pending.asked_at.take().is_some()
    {
        pending.since = core.device.now_ms();
        pending.approval_confirmed = false;
        pending.retried = false;
    }
}

pub(crate) fn tick_pending(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let retries: Vec<_> = core.access.pending.iter()
        .filter(|(_, p)| !p.approval_confirmed && !p.retried
            && p.asked_at.is_some_and(|at| now.saturating_sub(at) >= JOIN_RETRY_MS))
        .map(|(board, p)| (board.clone(), p.owner.clone()))
        .collect();
    let mut effects = Vec::new();
    for (board, owner) in retries {
        effects.extend(request_join(core, &board, &owner));
    }
    effects
}

pub(crate) fn waiting_text(core: &Core, board: &str) -> Option<String> {
    if let Some(notice) = core.access.notice.get(board) { return Some(notice.clone()); }
    // Open through the keeper: the status note shows the quiet line instead (spec section 12).
    if crate::keep::link_role(core, board).is_some() { return None; }
    if crate::keep::link_refused(core, board) { return Some(tr("This invite link no longer works. Ask for a new one.").into_owned()); }
    core.access.pending.get(board).map(|p| {
        if is_unreachable(core, p) {
            tr("The board owner is unreachable. Ask them to open MiRef, then reopen the invite link.").into_owned()
        } else if p.waiting_for_approval(core.device.now_ms()) {
            tr("Waiting for the board owner to let you in.").into_owned()
        } else {
            tr("Connecting").into_owned()
        }
    })
}

pub(crate) fn queue_board_avatars(core: &mut Core, board: &str, effects: &mut Vec<Effect>) {
    if let Some(rec) = record(core, board) {
        for member in &rec.body.members {
            core.queue_avatar_fetch(&member.picture, effects);
        }
    }
    let req_pics: Vec<String> = core
        .access
        .requests
        .get(board)
        .map(|reqs| reqs.values().map(|r| r.user.picture.clone()).collect())
        .unwrap_or_default();
    for pic in req_pics {
        core.queue_avatar_fetch(&pic, effects);
    }
}

fn publish(core: &mut Core, current: &SignedAccess, mut body: AccessBody) -> Result<Vec<Effect>> {
    ensure!(can_manage(current, &core.device.node_id()), "{}", tr("Only the board owner or a manager can change access."));
    body.rev = current.body.rev.checked_add(1).context("Access revision overflow")?;
    let signed = sign(core, body)?;
    verify_next(current, &signed)?;
    save(core, signed.clone())?;
    let board = signed.body.board.clone();
    let mut effects = broadcast(core, current, signed);
    queue_board_avatars(core, &board, &mut effects);
    // A kept board's keep record follows the access record (spec 6.5).
    effects.extend(crate::keep::reconcile(core, &board));
    Ok(effects)
}

fn broadcast(core: &mut Core, current: &SignedAccess, signed: SignedAccess) -> Vec<Effect> {
    let mut effects: Vec<_> = all_nodes(current).union(&all_nodes(&signed))
        .filter(|n| **n != core.device.node_id())
        .map(|n| send(&signed.body.board, n, &Message::Record(signed.clone()))).collect();
    effects.push(allow(core, &signed.body.board));
    effects.extend(crate::sync::prune_unwritable_live(core, &signed.body.board));
    // Member devices added or removed: rejoin with the new list (the transport replaces its ticket peers with it).
    if member_nodes(&signed) != member_nodes(current) {
        effects.extend(crate::sync::refresh_join(core, &signed.body.board));
    }
    effects.push(Effect::View);
    effects
}

/// The current record when this device may change access (owner devices and managers).
fn owner_record(core: &Core, board: &str) -> Result<SignedAccess> {
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    ensure!(can_manage(&current, &core.device.node_id()), "{}", tr("Only the board owner or a manager can change access."));
    Ok(current)
}

/// Invite an account by Google email, without admitting any unverified device.
pub fn invite(core: &mut Core, board: &str, email: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("A board has one owner."));
    let email = email.trim().to_lowercase();
    ensure!(email.len() <= 254 && !email.contains(char::is_whitespace)
        && email.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.')),
        "{}", tr("Enter a valid email address."));
    let current = owner_record(core, board)?;
    ensure!(current.body.members.iter().all(|m| m.email != email), "{}", tr("That person already has access."));
    let mut body = current.body.clone();
    body.members.push(Member { email, name: String::new(), role, nodes: vec![], picture: String::new() });
    publish(core, &current, body)
}

/// Change an existing non-owner account's permission.
pub fn set_role(core: &mut Core, board: &str, email: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("A board has one owner."));
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let member = body.members.iter_mut().find(|m| m.email == email.trim().to_lowercase())
        .context(tr("That person has no access."))?;
    ensure!(member.role != Role::Owner, "{}", tr("The owner's access cannot be changed."));
    member.role = role;
    publish(core, &current, body)
}

/// Remove an account and all its devices; the signing owner cannot be removed.
pub fn remove(core: &mut Core, board: &str, email: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let index = body.members.iter().position(|m| m.email == email.trim().to_lowercase())
        .context(tr("That person has no access."))?;
    ensure!(body.members[index].role != Role::Owner, "{}", tr("The owner cannot be removed."));
    body.members.remove(index);
    publish(core, &current, body)
}

/// Admit a verified pending device with the selected permission.
pub fn approve(core: &mut Core, board: &str, node: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("A board has one owner."));
    let current = owner_record(core, board)?;
    let request = core.access.requests.get(board).and_then(|r| r.get(node)).cloned()
        .context(tr("That request is no longer waiting."))?;
    ensure!(request.link.is_none() || matches!(role, Role::Editor | Role::Viewer), "{}", tr("Guests can only view or edit."));
    let mut body = current.body.clone();
    if let Some(link) = &request.link
        && let Some(entry) = body.links.iter_mut().find(|l| &l.id == link)
    {
        entry.uses = entry.uses.saturating_add(1);
    }
    if request.link.is_some() && !request.verified {
        body.guests.retain(|g| g.node != node);
        body.guests.push(Guest { node: node.into(), name: request.user.name, role, link: request.link.unwrap_or_default() });
    } else if let Some(member) = body.members.iter_mut().find(|m| m.email == request.user.email) {
        if !member.nodes.iter().any(|n| n == node) { member.nodes.push(node.into()); }
        member.name = request.user.name;
        member.picture = request.user.picture;
    } else {
        body.members.push(Member {
            email: request.user.email, name: request.user.name, picture: request.user.picture,
            role, nodes: vec![node.into()],
        });
    }
    let effects = publish(core, &current, body)?;
    if let Some(requests) = core.access.requests.get_mut(board) {
        requests.remove(node);
        if requests.is_empty() { core.access.dismissed_alert.remove(board); }
    }
    core.access.request_roles.remove(node);
    Ok(effects)
}

/// Decline a pending device without changing the member list.
pub fn deny(core: &mut Core, board: &str, node: &str) -> Result<Vec<Effect>> {
    owner_record(core, board)?;
    let request = core.access.requests.get_mut(board).and_then(|r| r.remove(node));
    ensure!(request.is_some(), "{}", tr("That request is no longer waiting."));
    core.access.request_roles.remove(node);
    if core.access.requests.get(board).is_none_or(BTreeMap::is_empty) {
        core.access.dismissed_alert.remove(board);
    }
    Ok(vec![send(board, node, &Message::Denied { reason: tr("The owner declined your request.").into_owned() }), Effect::View])
}

pub(crate) fn on_message(core: &mut Core, board: &str, node: &str, bytes: &[u8]) -> Result<Vec<Effect>> {
    ensure!(crate::sync::valid_board_id(board), "Invalid board id");
    ensure!(bytes.len() <= 256 * 1024, "Access message too large");
    match serde_json::from_slice::<Message>(bytes)? {
        Message::Request { token, approval_status } => {
            let current = owner_record(core, board)?;
            let key = (board.to_string(), node.to_string());
            if rate_limited(core, board, node) { return Ok(vec![]); }
            match verify_peer_identity(core, &token, node) {
                Ok(user) => accept_request(core, board, node, user, &current, approval_status),
                Err(error) => {
                    if error.to_string() == "Unknown Google signing key" {
                        if core.access.deferred.len() < MAX_REQUESTS {
                            core.access.deferred.insert(key, (token, approval_status));
                        }
                        Ok(fetch_certs(core))
                    } else {
                        Ok(vec![send(board, node, &Message::Denied {
                            reason: tr("Google could not confirm your account. \
                                Sign in again, then reopen the invite link.").into_owned(),
                        })])
                    }
                }
            }
        }
        Message::Record(incoming) => apply_records(core, board, node, vec![incoming]),
        Message::History(list) => apply_records(core, board, node, list.into_iter().take(HISTORY_KEEP).collect()),
        Message::Need { since } => {
            let Some(current) = record(core, board) else { return Ok(vec![]) };
            if rate_limited(core, board, node) { return Ok(vec![]); }
            let max_rev = if role_of(&current, node).is_some() {
                current.body.rev
            } else if let Some(removed) = removal_record(core, board, node, &current) {
                removed.body.rev
            } else {
                return Ok(vec![]);
            };
            let list: Vec<_> = history(core, board).into_iter()
                .filter(|r| r.body.rev > since && r.body.rev <= max_rev)
                .collect();
            Ok(vec![send(board, node, &Message::History(list))])
        }
        Message::LinkJoin { link, secret, name, token, approval_status } => {
            let current = owner_record(core, board)?;
            if rate_limited(core, board, node) { return Ok(vec![]); }
            link_join(core, board, node, &current, &link, &secret, &name, token, approval_status)
        }
        Message::AwaitingApproval { link } => {
            if let Some(pending) = core.access.pending.get_mut(board)
                && pending.owner == node && pending.asked_at.is_some()
                && pending.grant.as_ref().map(|(id, _)| id) == link.as_ref()
            {
                pending.approval_confirmed = true;
                return Ok(vec![Effect::View]);
            }
            Ok(vec![])
        }
        Message::Recover { key, signature } => {
            let Some(current) = record(core, board) else { return Ok(vec![]) };
            if rate_limited(core, board, node) { return Ok(vec![]); }
            let challenge = recovery_challenge(board, node);
            if current.body.recovery.contains(&key) && verify_node_signature(&key, &challenge, &signature) {
                return Ok(vec![send(board, node, &Message::Record(current))]);
            }
            Ok(vec![send(board, node, &Message::Denied { reason: tr("That recovery key does not belong to this board.").into_owned() })])
        }
        Message::Denied { reason } => {
            if core.access.pending.get(board).is_none_or(|p| p.owner != node) { return Ok(vec![]); }
            core.access.auto_open.remove(board);
            let mut effects = crate::sync::leave(core, board);
            let message: String = reason.chars().take(200).collect();
            core.access.notice.insert(board.into(), message.clone());
            crate::panels::toasts::push_error(core, tr("Access declined"), message.clone());
            if core.board_id.as_deref() == Some(board) && !core.caps.library {
                effects.extend(show_ended(core, board, message));
            } else if core.board_id.as_deref() == Some(board) {
                crate::library::release_writer(core, board);
                core.board = None;
                core.board_id = None;
                core.selection.clear();
                core.popover = None;
                if core.dialog == Some(crate::ui::Panel::Share) {
                    core.dialog = None;
                }
                effects.push(Effect::BoardChanged);
            }
            Ok(effects)
        }
    }
}

fn rate_limited(core: &mut Core, board: &str, node: &str) -> bool {
    let now = core.device.now_ms();
    let key = (board.to_string(), node.to_string());
    if core.access.last_request.get(&key).is_some_and(|last| now.saturating_sub(*last) < REQUEST_GAP_MS) {
        return true;
    }
    if core.access.last_request.len() >= MAX_REQUESTS * 4 {
        core.access.last_request.retain(|_, last| now.saturating_sub(*last) < REQUEST_GAP_MS);
    }
    core.access.last_request.insert(key, now);
    false
}

/// Apply records in revision order. A board already known follows the signed chain; the first
/// record of a board being joined must come from the inviter the link named.
fn apply_records(core: &mut Core, board: &str, sender: &str, mut list: Vec<SignedAccess>) -> Result<Vec<Effect>> {
    list.sort_by_key(|r| r.body.rev);
    let me = core.device.node_id();
    let before = record(core, board);
    let mut current = before.clone();
    let mut effects = Vec::new();
    for incoming in list {
        match &current {
            Some(cur) => {
                if incoming.body.rev <= cur.body.rev { continue; }
                if incoming.body.rev > cur.body.rev + 1 {
                    effects.push(send(board, sender, &Message::Need { since: cur.body.rev }));
                    break;
                }
                if verify_next(cur, &incoming).is_err() { break; }
                save(core, incoming.clone())?;
                current = Some(incoming);
            }
            None => {
                // The link names either the board's root key or the inviter's own device. The first record is
                // trusted only from that device: a record merely naming it as `owner_node` can be signed by
                // anyone who lists themselves as an owner, so it proves nothing on its own.
                let root = incoming.body.owner_node.clone();
                let Some(named) = core.access.pending.get(board).map(|p| p.owner.clone()) else { return Ok(vec![]) };
                if named != sender || !is_authentic(&incoming, board, &root) { return Ok(vec![]); }
                if root != me { pin_owner(core, board, &root)?; }
                save(core, incoming.clone())?;
                current = Some(incoming);
                if role_of(current.as_ref().expect("set"), &me).is_none()
                    && let Some(own) = recover_into(core, board)?
                {
                    current = Some(own);
                }
                if role_of(current.as_ref().expect("set"), &me).is_none() {
                    forget_record(core, board);
                    return Ok(effects);
                }
            }
        }
    }
    let Some(incoming) = current.filter(|c| before.as_ref().is_none_or(|b| b.body.rev < c.body.rev)) else {
        return Ok(effects);
    };
    for member in &incoming.body.members {
        core.queue_avatar_fetch(&member.picture, &mut effects);
    }
    let admitted = role_of(&incoming, &me).is_some();
    let was_pending = core.access.pending.remove(board).is_some();
    if admitted {
        let _ = core.store.remove(&join_link_path(board));
    }
    effects.extend(before.as_ref().map(all_nodes).unwrap_or_default()
        .union(&all_nodes(&incoming)).filter(|n| **n != me && n.as_str() != sender)
        .map(|n| send(board, n, &Message::Record(incoming.clone()))));
    effects.push(allow(core, board));
    effects.extend(crate::sync::prune_unwritable_live(core, board));
    if admitted {
        if was_pending {
            if core.board_id.as_deref() == Some(board) {
                core.access.auto_open.remove(board);
                if core.dialog == Some(crate::ui::Panel::Share) {
                    core.dialog = None;
                    core.access.share_board = None;
                }
                effects.push(Effect::BoardChanged);
            } else if core.store.exists(&format!("boards/{board}/doc.loro")) {
                core.access.auto_open.remove(board);
                if core.board.is_some() && core.library.dirty {
                    effects.extend(crate::library::save(core));
                }
                core.dialog = None;
                core.access.share_board = None;
                effects.extend(crate::library::open(core, board));
            } else {
                core.access.auto_open.insert(board.into());
            }
        }
        let was_writer = before.as_ref().is_some_and(|b| role_of(b, &me).is_some_and(|r| r != Role::Viewer));
        let can_write_now = role_of(&incoming, &me).is_some_and(|r| r != Role::Viewer);
        if !can_write_now && (was_writer || crate::sync::unsent_changes_for(core, board)) {
            let show_notice = crate::sync::unconfirmed_local_changes_for(core, board);
            effects.extend(crate::sync::discard_unsent_for_viewer(core, board, show_notice));
        } else {
            effects.extend(crate::sync::refresh_join(core, board));
        }
        // Held keep records may be trusted now; a signer device brings the keep record in step.
        effects.extend(crate::keep::reconcile(core, board));
    } else {
        let had_unsent = !core.caps.library
            && (crate::sync::unconfirmed_local_changes_for(core, board)
                || crate::sync::unsent_changes_for(core, board));
        let message = if had_unsent {
            tr("Your changes made offline were not saved because your access changed.").into_owned()
        } else {
            tr("The owner removed your access to this board.").into_owned()
        };
        if had_unsent {
            crate::sync::discard_removed_board(core, board);
        } else {
            crate::sync::clear_pending_uploads(core, board);
            crate::sync::clear_synced_version(core, board);
            crate::sync::clear_remote_version(core, board);
        }
        core.access.auto_open.remove(board);
        effects.extend(crate::sync::leave(core, board));
        core.access.notice.insert(board.into(), message.clone());
        crate::panels::toasts::push_error(core, tr("Access removed"), message.clone());
        if had_unsent {
            effects.push(Effect::Notice(message.clone()));
        }
        if core.board_id.as_deref() == Some(board) {
            if !core.caps.library {
                effects.extend(show_ended(core, board, message));
            } else {
                crate::library::release_writer(core, board);
                core.board = None;
                core.board_id = None;
                core.selection.clear();
                core.popover = None;
                if core.dialog == Some(crate::ui::Panel::Share) {
                    core.dialog = None;
                    core.access.share_board = None;
                }
                effects.push(Effect::BoardChanged);
            }
        }
    }
    effects.push(Effect::View);
    Ok(effects)
}

fn forget_record(core: &mut Core, board: &str) {
    core.access.records.remove(board);
    core.access.pins.remove(board);
    core.access.verified.get_mut().remove(board);
    let _ = core.store.remove(&format!("access/{board}.json"));
    let _ = core.store.remove(&format!("access/{board}.log.json"));
    let _ = core.store.remove(&format!("access/{board}.pin.json"));
}

fn sha256_hex(text: &str) -> String { hex_of(&Sha256::digest(text.as_bytes())) }

static RANDOM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Unpredictable bytes from this device's secret key, the clock and a counter.
fn random_bytes(core: &Core, label: &str) -> [u8; 32] {
    let seq = RANDOM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = core.device.sign(format!("miref-random-v1\0{label}\0{}\0{seq}", core.device.now_ms()).as_bytes());
    Sha256::digest(seed.as_bytes()).into()
}

const LINK_DAYS_MS: u64 = 7 * 24 * 3600 * 1000;

fn link_join(core: &mut Core, board: &str, node: &str, current: &SignedAccess, link: &str, secret: &str,
    name: &str, token: Option<String>, approval_status: bool) -> Result<Vec<Effect>> {
    let now = core.device.now_ms();
    let valid = current.body.links.iter().find(|l| l.id == link).filter(|l| {
        !l.revoked && l.expires_ms.is_none_or(|t| now < t) && l.max_uses.is_none_or(|m| l.uses < m)
            && l.secret_hash == sha256_hex(secret)
    }).cloned();
    let Some(entry) = valid else {
        return Ok(vec![send(board, node, &Message::Denied {
            reason: tr("This invite link no longer works. Ask for a new one.").into_owned(),
        })]);
    };
    if role_of(current, node).is_some() {
        return Ok(vec![send(board, node, &Message::Record(current.clone()))]);
    }
    let user = token.and_then(|t| verify_peer_identity(core, &t, node).ok());
    let name: String = name.trim().chars().take(40).collect();
    let name = if !name.is_empty() { name } else if let Some(u) = &user { u.name.clone() } else { tr("Guest").into_owned() };
    let requester = user.clone().unwrap_or_else(|| auth::User { name: name.clone(), ..Default::default() });
    let request = Request { node: node.into(), user: requester, link: Some(entry.id.clone()), verified: user.is_some() };
    if entry.approval {
        let mut effects = vec![Effect::View];
        let pic = request.user.picture.clone();
        let requests = core.access.requests.entry(board.into()).or_default();
        if requests.len() < MAX_REQUESTS || requests.contains_key(node) {
            requests.insert(node.into(), request);
            core.access.request_roles.insert(node.into(), entry.role);
            core.access.dismissed_alert.remove(board);
            core.queue_avatar_fetch(&pic, &mut effects);
            if approval_status {
                effects.push(send(board, node, &Message::AwaitingApproval { link: Some(entry.id) }));
            }
        }
        return Ok(effects);
    }
    core.access.requests.entry(board.into()).or_default().insert(node.into(), request);
    approve(core, board, node, entry.role)
}

fn link_secrets_path(board: &str) -> String { format!("access/{board}.links.json") }

fn join_link_path(board: &str) -> String { format!("access/{board}.join") }

/// The guest link this device opened for `board` and was not admitted by yet. Reopening the board opens it
/// again, so a guest that only reached the board through the keeper stays a guest.
pub(crate) fn join_link(core: &Core, board: &str) -> Option<String> {
    core.store.read(&join_link_path(board)).and_then(|b| String::from_utf8(b).ok())
}

/// Save the grant link of `board` with its inviter ticket cut down to the inviter's node id: the ticket's
/// addresses are unverified until a signed record admits this device, so a replay never dials them.
pub(crate) fn save_join_link(core: &Core, board: &str, link: &str) {
    let link = match crate::sync::parse_board_link(link).ok().and_then(|l| l.peer) {
        Some(ticket) => match crate::sync::peer_node(&ticket) {
            Some(node) => link.replacen(&ticket, &node, 1),
            None => link.replacen(&ticket, "", 1),
        },
        None => link.to_owned(),
    };
    let _ = core.store.write(&join_link_path(board), link.as_bytes());
}

fn peer_ticket_path(board: &str) -> String { format!("access/{board}.peer") }

/// Hold the dial ticket of the device whose link opened `board` (its addresses at that time) until
/// [`confirm_peer_ticket`] can save it. A link alone proves nothing: it may be modified or not yet admitted.
pub(crate) fn offer_peer_ticket(core: &mut Core, board: &str, ticket: &str) {
    core.access.link_peers.insert(board.to_owned(), ticket.to_owned());
    confirm_peer_ticket(core, board);
}

/// Save the held inviter ticket of `board` once a verified access record lists this device and the
/// ticket's node as a current member.
pub(crate) fn confirm_peer_ticket(core: &mut Core, board: &str) {
    let Some(ticket) = core.access.link_peers.get(board) else { return };
    let Some(node) = crate::sync::peer_node(ticket) else {
        core.access.link_peers.remove(board);
        return;
    };
    let Some(r) = record(core, board) else { return };
    if role_of(&r, &core.device.node_id()).is_none() || !member_nodes(&r).contains(&node) {
        return;
    }
    let Some(ticket) = core.access.link_peers.remove(board) else { return };
    if peer_ticket(core, board).is_some_and(|(_, saved)| saved == ticket) {
        return;
    }
    let _ = core.store.write(&peer_ticket_path(board), ticket.as_bytes());
}

/// Forget the held and saved inviter ticket of `board` (leave, sign-out).
pub(crate) fn drop_peer_ticket(core: &mut Core, board: &str) {
    core.access.link_peers.remove(board);
    let _ = core.store.remove(&peer_ticket_path(board));
}

/// Forget every held and saved inviter ticket, of open and closed boards alike (sign-out).
pub(crate) fn drop_all_peer_tickets(core: &mut Core) {
    core.access.link_peers.clear();
    for name in core.store.list("access") {
        if name.ends_with(".peer") {
            let _ = core.store.remove(&format!("access/{name}"));
        }
    }
}

/// The saved inviter ticket of `board` and the node it names.
fn peer_ticket(core: &Core, board: &str) -> Option<(String, String)> {
    let ticket = String::from_utf8(core.store.read(&peer_ticket_path(board))?).ok()?;
    let node = crate::sync::peer_node(&ticket)?;
    Some((node, ticket))
}

/// Whether this device holds the secret for `link` (and so can copy it again).
pub(crate) fn has_link_secret(core: &Core, board: &str, link: &str) -> bool {
    match core.access.link_secrets.get(board) {
        Some(map) => map.contains_key(link),
        None => core.store.read(&link_secrets_path(board))
            .and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
            .is_some_and(|m| m.contains_key(link)),
    }
}

fn load_link_secrets(core: &mut Core, board: &str) {
    if core.access.link_secrets.contains_key(board) { return; }
    let map: BTreeMap<String, String> = core.store.read(&link_secrets_path(board))
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    core.access.link_secrets.insert(board.into(), map);
}

/// The full guest link for a link this device created, or `None` when its secret is not here.
pub(crate) fn guest_link_url(core: &mut Core, board: &str, link: &str) -> Option<String> {
    load_link_secrets(core, board);
    let secret = core.access.link_secrets.get(board)?.get(link)?.clone();
    let peer = crate::sync::ticket_for(core, board)
        .map(str::to_owned)
        .unwrap_or_else(|| core.device.node_id());
    // Only a link the keep record can list opens at the keeper (no approval, no use limit).
    let keepable = record(core, board).and_then(|r| r.body.links.into_iter().find(|l| l.id == link))
        .is_some_and(|l| !l.approval && l.max_uses.is_none());
    let keep = crate::keep::keep_id(core, board).filter(|_| keepable);
    Some(crate::sync::make_kept_grant_link(board, &peer, link, &secret, keep))
}

/// Create a guest link (expires in 7 days) and copy it.
pub fn create_link(core: &mut Core, board: &str, role: Role, approval: bool) -> Result<Vec<Effect>> {
    ensure!(matches!(role, Role::Editor | Role::Viewer), "{}", tr("Guests can only view or edit."));
    let current = owner_record(core, board)?;
    ensure!(current.body.links.iter().filter(|l| !l.revoked).count() < 20, "{}", tr("Revoke an old link before creating another."));
    let id = hex_of(&random_bytes(core, "link-id")[..6]);
    let secret = hex_of(&random_bytes(core, "link-secret")[..20]);
    let mut body = current.body.clone();
    body.links.push(Link {
        id: id.clone(), role, approval, expires_ms: Some(core.device.now_ms() + LINK_DAYS_MS), max_uses: None,
        uses: 0, secret_hash: sha256_hex(&secret), revoked: false,
    });
    // The secret is known before `publish`, so the keep record lists the new link at once.
    load_link_secrets(core, board);
    core.access.link_secrets.entry(board.into()).or_default().insert(id.clone(), secret);
    let effects = publish(core, &current, body);
    let map = core.access.link_secrets.entry(board.into()).or_default();
    let mut effects = match effects {
        Ok(effects) => effects,
        Err(error) => {
            map.remove(&id);
            return Err(error);
        }
    };
    let bytes = serde_json::to_vec(&map)?;
    core.store.write(&link_secrets_path(board), &bytes)?;
    if let Some(url) = guest_link_url(core, board, &id) {
        crate::panels::toasts::push_notice(core, tr("Guest link copied"), tr("Anyone with this link can join until it expires or you revoke it."));
        effects.push(Effect::Copy(url));
    }
    Ok(effects)
}

/// Stop a guest link from admitting anyone new; people already in keep their access.
pub fn revoke_link(core: &mut Core, board: &str, link: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let entry = body.links.iter_mut().find(|l| l.id == link).context(tr("That link no longer exists."))?;
    entry.revoked = true;
    publish(core, &current, body)
}

/// Change a guest's permission.
pub fn set_guest_role(core: &mut Core, board: &str, node: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(matches!(role, Role::Editor | Role::Viewer), "{}", tr("Guests can only view or edit."));
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    body.guests.iter_mut().find(|g| g.node == node).context(tr("That person has no access."))?.role = role;
    publish(core, &current, body)
}

/// Remove a guest device.
pub fn remove_guest(core: &mut Core, board: &str, node: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let before = body.guests.len();
    body.guests.retain(|g| g.node != node);
    ensure!(body.guests.len() < before, "{}", tr("That person has no access."));
    publish(core, &current, body)
}

/// Offer ownership to a member who has signed in on at least one device.
pub fn transfer(core: &mut Core, board: &str, email: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Only the owner can transfer the board."));
    let email = email.trim().to_lowercase();
    let member = current.body.members.iter().find(|m| m.email == email).context(tr("That person has no access."))?;
    ensure!(member.role != Role::Owner, "{}", tr("That person already owns this board."));
    ensure!(!member.nodes.is_empty(), "{}", tr("They need to open the board once before it can be transferred."));
    let mut body = current.body.clone();
    body.pending_owner = email;
    publish(core, &current, body)
}

/// Withdraw an ownership offer that has not been accepted yet.
pub fn cancel_transfer(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Only the owner can transfer the board."));
    let mut body = current.body.clone();
    body.pending_owner.clear();
    publish(core, &current, body)
}

/// Accept ownership offered to this device's account; the previous owner becomes a manager.
pub fn accept_transfer(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    let me = core.device.node_id();
    let mine = current.body.members.iter().any(|m| m.email == current.body.pending_owner && m.nodes.contains(&me));
    ensure!(!current.body.pending_owner.is_empty() && mine, "{}", tr("No ownership offer is waiting for you."));
    let mut body = current.body.clone();
    for m in &mut body.members {
        if m.role == Role::Owner { m.role = Role::Manager; }
        if m.email == current.body.pending_owner { m.role = Role::Owner; }
    }
    body.pending_owner.clear();
    body.rev = current.body.rev + 1;
    let signed = sign(core, body)?;
    verify_next(&current, &signed)?;
    save(core, signed.clone())?;
    Ok(broadcast(core, &current, signed))
}

/// Whether an ownership offer is waiting for this device's account.
pub(crate) fn offered_to_me(core: &Core, board: &str) -> bool {
    let me = core.device.node_id();
    record(core, board).is_some_and(|r| !r.body.pending_owner.is_empty()
        && r.body.members.iter().any(|m| m.email == r.body.pending_owner && m.nodes.contains(&me)))
}

fn recovery_challenge(board: &str, node: &str) -> Vec<u8> {
    format!("miref-recover-v1\0{board}\0{node}").into_bytes()
}

fn recovery_proof(secret: &[u8; 32], board: &str, node: &str) -> (String, String) {
    use ed25519_dalek::Signer;
    let key = ed25519_dalek::SigningKey::from_bytes(secret);
    (hex_of(key.verifying_key().as_bytes()), hex_of(&key.sign(&recovery_challenge(board, node)).to_bytes()))
}

/// Make a recovery key for a board this device owns and hand it to the user as a text file.
pub fn create_recovery(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Only the owner can make a recovery key."));
    let secret = random_bytes(core, "recovery");
    let public = hex_of(ed25519_dalek::SigningKey::from_bytes(&secret).verifying_key().as_bytes());
    let mut body = current.body.clone();
    body.recovery = vec![public];
    let mut effects = publish(core, &current, body)?;
    let title = board_title(core, board);
    let key: Vec<String> = hex_of(&secret).as_bytes().chunks(8).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    // The two key lines stay in English so the file reads back in any language.
    let text = format!("{}\n{title}\n\nBoard id: {board}\nKey: {}\n\n{}\n",
        tr("MiRef board recovery key"), key.join("-"),
        tr("Keep this file private. With it you can take back ownership of the board on a new device."));
    effects.push(Effect::SaveFile { name: format!("{title} recovery key.txt"), bytes: text.into_bytes() });
    Ok(effects)
}

/// Read a recovery key file: returns the board id and secret.
pub fn parse_recovery(text: &str) -> Result<(String, [u8; 32])> {
    let field = |name: &str| text.lines().find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_owned()));
    let invalid = || anyhow::anyhow!("{}", tr("This is not a MiRef recovery key."));
    let board = field("Board id:").filter(|b| crate::sync::valid_board_id(b)).ok_or_else(invalid)?;
    let digits: String = field("Key:").ok_or_else(invalid)?.chars().filter(char::is_ascii_hexdigit).collect();
    let secret: [u8; 32] = hex(&digits.to_lowercase()).and_then(|b| b.try_into().ok()).ok_or_else(invalid)?;
    Ok((board, secret))
}

/// Read a recovery key file the user picked.
pub(crate) fn recover_file(core: &mut Core, bytes: Vec<u8>) -> Vec<Effect> {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(16 * 1024)]).into_owned();
    recover(core, &text).unwrap_or_else(|e| {
        crate::panels::toasts::push_error(core, tr("Recovery key"), e.to_string());
        vec![Effect::View]
    })
}

/// Use a recovery key: on a device that already has the board, take ownership at once;
/// otherwise keep the key until the board is joined through any invite link.
pub fn recover(core: &mut Core, text: &str) -> Result<Vec<Effect>> {
    let (board, secret) = parse_recovery(text)?;
    core.access.recovery_key = Some((board.clone(), secret));
    if record(core, &board).is_some() {
        let current = record(core, &board).expect("checked");
        if let Some(own) = recover_into(core, &board)? {
            return Ok(broadcast(core, &current, own));
        }
        core.access.recovery_key = None;
        anyhow::bail!("{}", tr("That recovery key does not belong to this board."));
    }
    crate::panels::toasts::push_notice(core, tr("Recovery key loaded"), tr("Open any invite link to this board to take back ownership."));
    Ok(vec![Effect::View])
}

/// With a loaded recovery key for `board`, sign a record adding this device to the owner account.
fn recover_into(core: &mut Core, board: &str) -> Result<Option<SignedAccess>> {
    let Some((key_board, secret)) = core.access.recovery_key.clone() else { return Ok(None) };
    if key_board != board { return Ok(None); }
    let Some(current) = record(core, board) else { return Ok(None) };
    let (public, _) = recovery_proof(&secret, board, "");
    if !current.body.recovery.contains(&public) { return Ok(None); }
    let me = core.device.node_id();
    let mut body = current.body.clone();
    let owner = body.members.iter_mut().find(|m| m.role == Role::Owner).context("Board has no owner")?;
    if !owner.nodes.contains(&me) { owner.nodes.push(me); }
    body.guests.retain(|g| !owner_nodes_contains(&current.body, &g.node));
    body.rev = current.body.rev + 1;
    let signed = sign_with_key(&secret, body)?;
    verify_next(&current, &signed)?;
    save(core, signed.clone())?;
    core.access.recovery_key = None;
    crate::panels::toasts::push_notice(core, tr("Ownership restored"), tr("This device now owns the board."));
    Ok(Some(signed))
}

fn owner_nodes_contains(body: &AccessBody, node: &str) -> bool { owner_nodes(body).contains(node) }

fn accept_request(core: &mut Core, board: &str, node: &str, user: auth::User,
    current: &SignedAccess, approval_status: bool) -> Result<Vec<Effect>> {
    if let Some(index) = current.body.members.iter().position(|m| m.email == user.email) {
        let mut body = current.body.clone();
        let member = &mut body.members[index];
        if !member.nodes.iter().any(|n| n == node) { member.nodes.push(node.into()); }
        member.name = user.name;
        member.picture = user.picture;
        publish(core, current, body)
    } else {
        let mut effects = vec![Effect::View];
        let pic = user.picture.clone();
        let requests = core.access.requests.entry(board.into()).or_default();
        if requests.len() < MAX_REQUESTS || requests.contains_key(node) {
            requests.insert(node.into(), Request { node: node.into(), user, link: None, verified: true });
            core.access.dismissed_alert.remove(board);
            core.queue_avatar_fetch(&pic, &mut effects);
            if approval_status {
                effects.push(send(board, node, &Message::AwaitingApproval { link: None }));
            }
        }
        Ok(effects)
    }
}

fn parse_google_avatar_url(url: &str) -> Option<(&str, &str)> {
    if url.len() > 2048 || url.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\') {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..auth_end];
    let after_auth = &rest[auth_end..];
    // Require an explicit path starting with `/` (rejects missing slash, `?`, or `#` in authority).
    if !after_auth.starts_with('/') || after_auth.len() <= 1 {
        return None;
    }
    // Reject userinfo (`@`), ports (`:`), and invalid host characters (`=`, `%`, etc.).
    if host.contains('@') || host.contains(':') {
        return None;
    }
    let host_lower = host.to_ascii_lowercase();
    if host_lower.len() <= ".googleusercontent.com".len()
        || !host_lower.ends_with(".googleusercontent.com")
    {
        return None;
    }
    if host.split('.').any(|label| {
        label.is_empty()
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || label.starts_with('-')
            || label.ends_with('-')
    }) {
        return None;
    }
    Some((host, after_auth))
}

/// Validate a Google profile picture URL: HTTPS on `*.googleusercontent.com` only.
pub fn clean_picture(url: &str) -> String {
    if parse_google_avatar_url(url).is_some() { url.into() } else { String::new() }
}

/// Normalize a validated Google avatar URL to request a `96px` image (`s96`).
pub fn avatar_fetch_url(url: &str) -> Option<String> {
    let (host, after_auth) = parse_google_avatar_url(url)?;
    let path_and_query = after_auth.split('#').next().unwrap_or(after_auth);
    if let Some((path, query)) = path_and_query.split_once('?') {
        let mut params: Vec<String> = query
            .split('&')
            .filter(|part| !part.is_empty() && !part.starts_with("sz="))
            .map(ToOwned::to_owned)
            .collect();
        params.push("sz=96".into());
        return Some(format!("https://{host}{path}?{}", params.join("&")));
    }
    if let Some(slash) = path_and_query.rfind('/')
        && let Some(eq_rel) = path_and_query[slash..].rfind("=s")
    {
        let eq = slash + eq_rel;
        let rest = &path_and_query[eq + 2..];
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Some(format!("https://{host}{}=s96-c", &path_and_query[..eq]));
        }
    }
    Some(format!("https://{host}{path_and_query}=s96-c"))
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    iat: i64,
    exp: i64,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    email_verified: bool,
    #[serde(default)]
    name: String,
    #[serde(default)]
    picture: String,
    #[serde(default)]
    sub: String,
}

fn check_claims(
    claims: Claims,
    own_audience: &str,
    legacy_audiences: &[String],
    nonce: &str,
    now: i64,
) -> Result<auth::User> {
    ensure!(matches!(claims.iss.as_str(), "accounts.google.com" | "https://accounts.google.com"), "wrong issuer");
    let aud_ok = !own_audience.trim().is_empty()
        && !claims.aud.is_empty()
        && (claims.aud == own_audience
            || legacy_audiences.iter().any(|legacy| !legacy.is_empty() && claims.aud == *legacy));
    ensure!(aud_ok, "token was issued for another app");
    ensure!(claims.nonce == nonce, "token belongs to another device");
    ensure!(claims.email_verified && !claims.email.is_empty(), "Google has not verified this email");
    ensure!(now < claims.exp && claims.iat <= claims.exp,
        "sign-in has expired");
    ensure!(claims.iat <= now.saturating_add(300) && now.saturating_sub(claims.iat) <= TOKEN_MAX_AGE_SECS,
        "sign-in is too old");
    let email = claims.email.trim().to_lowercase();
    let name = if claims.name.trim().is_empty() { email.clone() } else { claims.name.trim().into() };
    Ok(auth::User { sub: claims.sub, email, name, picture: clean_picture(&claims.picture) })
}

#[derive(Deserialize)]
struct Header { alg: String, kid: String }
#[derive(Deserialize)]
struct Jwk { kid: String, n: String, e: String }
#[derive(Deserialize)]
struct Jwks { keys: Vec<Jwk> }

pub(crate) fn verify_local_identity(core: &Core, token: &str) -> Result<auth::User> {
    verify_identity(core, token, &core.device.node_id(), &[])
}

fn verify_peer_identity(core: &Core, token: &str, node: &str) -> Result<auth::User> {
    verify_identity(core, token, node, &core.access.legacy_client_ids)
}

fn verify_identity(core: &Core, token: &str, node: &str, legacy_audiences: &[String]) -> Result<auth::User> {
    ensure!(token.len() <= 32 * 1024, "ID token too large");
    let parts: Vec<_> = token.split('.').collect();
    ensure!(parts.len() == 3, "not a Google ID token");
    let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0])?)?;
    ensure!(header.alg == "RS256", "unexpected token algorithm");
    let certs: Jwks = core.store.read("sync/google-certs.json")
        .and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| anyhow!("Unknown Google signing key"))?;
    let key = certs.keys.iter().find(|k| k.kid == header.kid).context("Unknown Google signing key")?;
    let n = rsa::BigUint::from_bytes_be(&URL_SAFE_NO_PAD.decode(&key.n)?);
    let e = rsa::BigUint::from_bytes_be(&URL_SAFE_NO_PAD.decode(&key.e)?);
    let key = rsa::RsaPublicKey::new(n, e)?;
    use rsa::traits::PublicKeyParts;
    ensure!((256..=1024).contains(&key.size()), "Invalid Google RSA key size");
    let message = format!("{}.{}", parts[0], parts[1]);
    key.verify(rsa::Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(message.as_bytes()),
        &URL_SAFE_NO_PAD.decode(parts[2])?).map_err(|_| anyhow!("token signature is not valid"))?;
    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1])?)?;
    check_claims(
        claims,
        &core.access.client_id,
        legacy_audiences,
        &identity_nonce(node),
        (core.device.now_ms() / 1000) as i64,
    )
}

pub(crate) fn fetch_certs(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    if core.access.certs_fetched.is_some_and(|last| now.saturating_sub(last) < CERTS_RETRY_MS) { return vec![]; }
    core.access.certs_fetched = Some(now);
    vec![Effect::Auth(auth::Out::FetchCerts)]
}

pub(crate) fn receive_certs(core: &mut Core, bytes: &[u8]) -> Result<Vec<Effect>> {
    ensure!(bytes.len() <= 256 * 1024, "Google signing keys too large");
    let _: Jwks = serde_json::from_slice(bytes)?;
    core.store.write("sync/google-certs.json", bytes)?;
    let deferred = std::mem::take(&mut core.access.deferred);
    let mut effects = Vec::new();
    for ((board, node), (token, approval_status)) in deferred {
        if let Ok(user) = verify_peer_identity(core, &token, &node)
            && let Ok(current) = owner_record(core, &board) {
            effects.extend(accept_request(core, &board, &node, user, &current, approval_status)?);
        }
    }
    Ok(effects)
}

pub(crate) fn require_token(core: &mut Core) -> Vec<Effect> {
    if core.auth.busy { return vec![]; }
    if core.auth.configured == Some(false) {
        let msg = tr(auth::UNCONFIGURED_MSG).into_owned();
        core.auth.error = msg.clone();
        core.auth.error_dismissed = false;
        return vec![Effect::Error(msg), Effect::View];
    }
    core.auth.busy = true;
    core.auth.error.clear();
    let node = core.device.node_id();
    if !node.is_empty() {
        vec![Effect::Auth(auth::Out::Token { nonce: identity_nonce(&node) })]
    } else {
        vec![Effect::Auth(auth::Out::SignIn)]
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Device, Store};
    use ed25519_dalek::Signer;
    use std::{cell::{Cell, RefCell}, rc::Rc, sync::OnceLock};

    #[derive(Clone, Default)]
    struct Memory(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
    impl Store for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
        fn list(&self, prefix: &str) -> Vec<String> {
            let prefix = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
            let names: std::collections::BTreeSet<_> = self.0.borrow().keys().filter_map(|name| {
                let rest = name.strip_prefix(&prefix)?;
                Some(rest.split('/').next()?.to_owned())
            }).collect();
            names.into_iter().collect()
        }
    }
    struct TestDevice(ed25519_dalek::SigningKey, Rc<Cell<u64>>);
    impl Device for TestDevice {
        fn now_ms(&self) -> u64 { self.1.get() }
        fn node_id(&self) -> String {
            self.0.verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect()
        }
        fn sign(&self, bytes: &[u8]) -> String {
            self.0.sign(bytes).to_bytes().iter().map(|b| format!("{b:02x}")).collect()
        }
    }

    pub(crate) fn core(seed: u8) -> Core {
        core_with_clock(seed).0
    }

    pub(crate) fn core_with_clock(seed: u8) -> (Core, Rc<Cell<u64>>) {
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut core = Core::new(Box::new(Memory::default()), seed as u64);
        core.set_device(Box::new(TestDevice(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]), clock.clone())));
        core.access.client_id = "app".into();
        core.auth.user = Some(auth::User {
            email: format!("user{seed}@example.com"), name: format!("User {seed}"), ..Default::default()
        });
        (core, clock)
    }

    pub(crate) fn shared(core: &mut Core, peer: &str, role: Role) -> SignedAccess {
        let owner = core.device.node_id();
        let body = AccessBody {
            board: "board-1".into(), owner_node: owner.clone(), rev: 1,
            members: vec![
                Member { email: "owner@example.com".into(), name: "Owner".into(), role: Role::Owner,
                    nodes: vec![owner], picture: String::new() },
                Member { email: "peer@example.com".into(), name: "Peer".into(), role,
                    nodes: vec![peer.into()], picture: String::new() },
            ], ..Default::default()
        };
        let signed = sign(core, body).unwrap();
        save(core, signed.clone()).unwrap();
        signed
    }

    /// A record for board-1 that names `owner` as `owner_node` and lists the device `seed` as the owner, signed by it.
    pub(crate) fn forged_owner_record(seed: u8, owner: &str) -> SignedAccess {
        let me = hex_of(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key().as_bytes());
        sign_with_key(&[seed; 32], AccessBody {
            board: "board-1".into(), owner_node: owner.into(), rev: 1,
            members: vec![Member { email: "x@example.com".into(), name: "X".into(), role: Role::Owner,
                nodes: vec![me], picture: String::new() }], ..Default::default()
        }).unwrap()
    }

    /// The signed and serialised access types stay byte for byte (keeper spec section 2, item 3).
    fn frozen_body() -> AccessBody {
        AccessBody {
            board: "board-1".into(), owner_node: "aa".repeat(32), rev: 3,
            members: vec![Member { email: "o@example.com".into(), name: "O".into(), role: Role::Owner,
                nodes: vec!["aa".repeat(32)], picture: String::new() }],
            links: vec![Link { id: "l1".into(), role: Role::Editor, approval: false, expires_ms: Some(5), max_uses: None,
                uses: 1, secret_hash: "ff".into(), revoked: false }],
            guests: vec![Guest { node: "bb".repeat(32), name: "G".into(), role: Role::Viewer, link: "l1".into() }],
            ..Default::default()
        }
    }

    #[test]
    fn frozen_record_bytes() {
        const BODY: &str = r#"{"board":"board-1","ownerNode":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","rev":3,"members":[{"email":"o@example.com","name":"O","role":"owner","nodes":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}],"links":[{"id":"l1","role":"editor","approval":false,"expiresMs":5,"uses":1,"secretHash":"ff","revoked":false}],"guests":[{"node":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","name":"G","role":"viewer","link":"l1"}]}"#;
        // Made with the code before the keeper (K5).
        const SIGNED: &str = r#"{"body":{"board":"board-1","ownerNode":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","rev":3,"members":[{"email":"o@example.com","name":"O","role":"owner","nodes":["ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"]}],"signer":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","links":[{"id":"l1","role":"editor","approval":false,"expiresMs":5,"uses":1,"secretHash":"ff","revoked":false}],"guests":[{"node":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","name":"G","role":"viewer","link":"l1"}]},"signature":"642563b5446c6d6f6a4fdfa546ac94c48e7ca76416952fce7ace1e165d63ab53ff301c2c32792360e36515ef42ef513bcb8d1ff39a60463b492093a274b91e00"}"#;
        assert_eq!(String::from_utf8(serde_json::to_vec(&frozen_body()).unwrap()).unwrap(), BODY);
        let signed: SignedAccess = serde_json::from_str(SIGNED).unwrap();
        assert!(is_authentic(&signed, "board-1", &signed.body.owner_node));
    }

    #[test]
    fn record_signature_roundtrip() {
        let mut core = core(7);
        let signed = shared(&mut core, "peer", Role::Viewer);
        let encoded = serde_json::to_vec(&signed).unwrap();
        let decoded: SignedAccess = serde_json::from_slice(&encoded).unwrap();
        assert!(is_authentic(&decoded, "board-1", &core.device.node_id()));
        assert_eq!(role_of(&decoded, "peer"), Some(Role::Viewer));
        assert!(!can_write(&core, "board-1", "peer"));
        assert_eq!(record(&core, "board-1"), Some(signed));
    }

    #[test]
    fn tampered_record_rejected() {
        let mut core = core(7);
        let signed = shared(&mut core, "peer", Role::Viewer);
        let owner = core.device.node_id();
        let mut tampered = signed.clone();
        tampered.body.members[1].role = Role::Editor;
        assert!(!is_authentic(&tampered, "board-1", &owner));
        assert!(!is_authentic(&signed, "board-2", &owner));
        assert!(!is_authentic(&signed, "board-1", &super::tests::core(8).device.node_id()));
        let other = super::tests::core(8);
        tampered.signature = other.device.sign(&signing_bytes(&tampered.body).unwrap());
        assert!(!is_authentic(&tampered, "board-1", &owner));
    }

    #[test]
    fn forged_disk_record_ignored() {
        let victim = core(7);
        let forger = core(8);
        let owner = forger.device.node_id();
        let record = sign(&forger, AccessBody {
            board: "board-1".into(), owner_node: owner.clone(), rev: 1,
            members: vec![Member { email: "forger@example.com".into(), name: "Forger".into(), role: Role::Owner,
                nodes: vec![owner.clone()], picture: String::new() }], ..Default::default()
        }).unwrap();
        victim.store.write("access/board-1.json", &serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(!can_write(&victim, "board-1", &owner));
    }

    #[test]
    fn pinned_owner_record_trusted() {
        let owner = core(7);
        let guest = core(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        let record = sign(&owner, AccessBody {
            board: "board-1".into(), owner_node: owner_node.clone(), rev: 1,
            members: vec![
                Member { email: "owner@example.com".into(), name: "Owner".into(), role: Role::Owner,
                    nodes: vec![owner_node.clone()], picture: String::new() },
                Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                    nodes: vec![guest_node.clone()], picture: String::new() },
            ], ..Default::default()
        }).unwrap();
        let pin = OwnerPin { board: "board-1".into(), owner_node: owner_node.clone(),
            signature: guest.device.sign(&pin_bytes("board-1", &owner_node)) };
        guest.store.write("access/board-1.json", &serde_json::to_vec(&record).unwrap()).unwrap();
        guest.store.write("access/board-1.pin.json", &serde_json::to_vec(&pin).unwrap()).unwrap();
        assert!(can_write(&guest, "board-1", &guest_node));
    }

    #[test]
    fn network_record_with_other_owner_dropped() {
        let mut guest = core(8);
        let owner = core(7).device.node_id();
        let other = core(9);
        guest.access.pending.insert("board-1".into(), Pending { owner, since: 0, asked_at: None, approval_confirmed: false, retried: false, grant: None });
        let node = other.device.node_id();
        let incoming = sign(&other, AccessBody {
            board: "board-1".into(), owner_node: node.clone(), rev: 1,
            members: vec![Member { email: "other@example.com".into(), name: "Other".into(), role: Role::Owner,
                nodes: vec![node], picture: String::new() }], ..Default::default()
        }).unwrap();
        on_message(&mut guest, "board-1", &other.device.node_id(),
            &serde_json::to_vec(&Message::Record(incoming)).unwrap()).unwrap();
        assert!(record(&guest, "board-1").is_none());
        assert!(guest.store.read("access/board-1.pin.json").is_none());
    }

    #[test]
    fn a_first_record_naming_the_real_owner_but_sent_by_a_stranger_is_dropped() {
        // A stranger that knows the board id and the owner's node id dials a device that waits to be let in and
        // hands it a record with the right owner_node, itself as the owner and the victim as an editor.
        let mut guest = core(8);
        let owner = core(7).device.node_id();
        let attacker = core(9);
        let attacker_node = attacker.device.node_id();
        let guest_node = guest.device.node_id();
        guest.access.pending.insert("board-1".into(), Pending { owner: owner.clone(), since: 0, asked_at: None, approval_confirmed: false, retried: false, grant: None });
        let forged = sign_with_key(&[9; 32], AccessBody {
            board: "board-1".into(), owner_node: owner, rev: 1,
            members: vec![
                Member { email: "x@example.com".into(), name: "X".into(), role: Role::Owner,
                    nodes: vec![attacker_node.clone()], picture: String::new() },
                Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                    nodes: vec![guest_node], picture: String::new() },
            ], ..Default::default()
        }).unwrap();
        on_message(&mut guest, "board-1", &attacker_node, &serde_json::to_vec(&Message::Record(forged)).unwrap()).unwrap();
        assert!(record(&guest, "board-1").is_none());
        assert!(guest.access.pending.contains_key("board-1"));
    }

    #[test]
    fn rev_rollback_dropped() {
        let owner = core(7);
        let mut guest = core(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        let members = vec![
            Member { email: "owner@example.com".into(), name: "Owner".into(), role: Role::Owner,
                nodes: vec![owner_node.clone()], picture: String::new() },
            Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                nodes: vec![guest_node], picture: String::new() },
        ];
        let current = sign(&owner, AccessBody { board: "board-1".into(), owner_node: owner_node.clone(), rev: 2, members: members.clone(), ..Default::default() }).unwrap();
        let rollback = sign(&owner, AccessBody { board: "board-1".into(), owner_node: owner_node.clone(), rev: 1, members, ..Default::default() }).unwrap();
        let pin = OwnerPin { board: "board-1".into(), owner_node: owner_node.clone(),
            signature: guest.device.sign(&pin_bytes("board-1", &owner_node)) };
        guest.store.write("access/board-1.json", &serde_json::to_vec(&current).unwrap()).unwrap();
        guest.store.write("access/board-1.pin.json", &serde_json::to_vec(&pin).unwrap()).unwrap();
        on_message(&mut guest, "board-1", &owner_node, &serde_json::to_vec(&Message::Record(rollback)).unwrap()).unwrap();
        assert_eq!(record(&guest, "board-1").unwrap().body.rev, 2);
    }

    #[test]
    fn node_signature_matches_transport() {
        // Generated once with ref_sync::{node_id_from_key_file, sign_with_key_file}, key [7; 32].
        let node = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
        let base32 = "5JFGYY7CTRJAVPXVKB5RGLWF7GKUO5VOX27HXESCD3VGSFCG2IWA";
        let signature = concat!(
            "fbedba29e19bde0ce4427dd0b506c2ceb1fb69daf80601a610cae9b06dd3e2ba",
            "11fdc92d10b070b9642d928355a5401864d248bb0f4d2737dcab7701035d4702"
        );
        assert!(verify_node_signature(node, b"MiRef core access vector", signature));
        assert!(verify_node_signature(base32, b"MiRef core access vector", signature));
        assert!(!verify_node_signature(node, b"changed", signature));
        assert!(!verify_node_signature("invalid", b"MiRef core access vector", signature));
    }

    fn rsa_key() -> &'static rsa::RsaPrivateKey {
        static KEY: OnceLock<rsa::RsaPrivateKey> = OnceLock::new();
        KEY.get_or_init(|| rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap())
    }

    pub(crate) fn token(core: &Core, node: &str) -> String {
        token_claims(core, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app", "iat": 1_000_000, "exp": 1_000_100_000,
            "nonce": identity_nonce(node), "email": "Guest@Example.com", "email_verified": true,
            "name": "Guest", "sub": "guest-sub"
        }))
    }

    fn token_claims(core: &Core, claims: serde_json::Value) -> String {
        use rsa::traits::PublicKeyParts;
        let key = rsa_key();
        let jwks = serde_json::json!({ "keys": [{ "kid": "test", "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()) }] });
        core.store.write("sync/google-certs.json", &serde_json::to_vec(&jwks).unwrap()).unwrap();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"test"}"#);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let message = format!("{header}.{payload}");
        let sig = key.sign(rsa::Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(message.as_bytes())).unwrap();
        format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig))
    }

    #[test]
    fn token_claims_checked() {
        let core = core(7);
        let node = core.device.node_id();
        let good = token(&core, &node);
        assert_eq!(verify_local_identity(&core, &good).unwrap().email, "guest@example.com");
        let base = serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app", "iat": 1_000_000, "exp": 1_000_100_000,
            "nonce": identity_nonce(&node), "email": "a@example.com", "email_verified": true
        });
        for (key, value) in [("aud", serde_json::json!("other")), ("nonce", serde_json::json!("other")),
            ("iat", serde_json::json!(1_000_100 - TOKEN_MAX_AGE_SECS - 1)),
            ("exp", serde_json::json!(1_000_100)),
            ("email_verified", serde_json::json!(false)), ("iss", serde_json::json!("evil"))] {
            let mut bad = base.clone();
            bad[key] = value;
            assert!(verify_local_identity(&core, &token_claims(&core, bad)).is_err());
        }
        let mut bad = base.clone();
        bad["iat"] = serde_json::json!(1_000_101);
        bad["exp"] = serde_json::json!(1_000_100);
        assert!(verify_local_identity(&core, &token_claims(&core, bad)).is_err());
        let mut tampered = good.into_bytes();
        let last = tampered.len() - 10;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert!(verify_local_identity(&core, &String::from_utf8(tampered).unwrap()).is_err());

        // An unknown kid pauses authentication, fetches once and resumes after the certs arrive.
        let mut core = core;
        let good = token(&core, &node);
        let certs = core.store.read("sync/google-certs.json").unwrap();
        core.store.write("sync/google-certs.json", br#"{"keys":[]}"#).unwrap();
        core.auth.user.as_mut().unwrap().email = "guest@example.com".into();
        let incoming = auth::In::Token { nonce: identity_nonce(&node), token: good };
        let effects = auth::on_auth(&mut core, incoming.clone());
        assert_eq!(effects, vec![Effect::Auth(auth::Out::FetchCerts)]);
        assert!(core.access.token.is_none());
        assert!(auth::on_auth(&mut core, incoming).is_empty());
        assert!(!auth::on_auth(&mut core, auth::In::Certs(certs)).iter()
            .any(|effect| matches!(effect, Effect::Error(_))));
        assert!(core.access.token.is_some());
        assert_eq!(core.auth.user.as_ref().unwrap().name, "Guest");
    }

    #[test]
    fn accepted_audiences_include_own_and_legacy_ids() {
        let mut core = core(7);
        core.access.client_id = "new-client.apps.googleusercontent.com".into();
        core.access.legacy_client_ids = parse_client_ids(
            " legacy-a.apps.googleusercontent.com , , legacy-b.apps.googleusercontent.com , legacy-a.apps.googleusercontent.com ",
        );
        assert_eq!(
            core.access.legacy_client_ids,
            vec!["legacy-a.apps.googleusercontent.com", "legacy-b.apps.googleusercontent.com"]
        );
        let node = core.device.node_id();
        let make = |core: &Core, aud: &str| {
            token_claims(core, serde_json::json!({
                "iss": "https://accounts.google.com", "aud": aud, "iat": 1_000_000, "exp": 1_000_100_000,
                "nonce": identity_nonce(&node), "email": "peer@example.com", "email_verified": true,
                "name": "Peer", "sub": "peer-sub"
            }))
        };
        for (aud, expect_ok) in [
            ("new-client.apps.googleusercontent.com", true),
            ("legacy-a.apps.googleusercontent.com", true),
            ("legacy-b.apps.googleusercontent.com", true),
            ("unknown-client.apps.googleusercontent.com", false),
            ("", false),
        ] {
            let res = verify_peer_identity(&core, &make(&core, aud), &node);
            if expect_ok {
                let user = res.unwrap_or_else(|e| panic!("expected aud {aud:?} to pass, got {e:#}"));
                assert_eq!(user.sub, "peer-sub");
                assert_eq!(user.email, "peer@example.com");
            } else {
                let err = res.expect_err(&format!("expected aud {aud:?} to fail"));
                assert!(err.to_string().contains("token was issued for another app"), "unexpected error: {err:#}");
            }
        }
        for (primary, aud) in [
            ("", "legacy-a.apps.googleusercontent.com"),
            (" ", "legacy-a.apps.googleusercontent.com"),
            (" ", " "),
        ] {
            core.access.client_id = primary.into();
            let error = verify_peer_identity(&core, &make(&core, aud), &node).unwrap_err();
            assert_eq!(error.to_string(), "token was issued for another app");
        }
    }

    #[test]
    fn legacy_audience_authenticates_a_peer_but_not_the_local_session() {
        let mut owner = core(7);
        let mut guest = core(8);
        owner.access.legacy_client_ids = vec!["legacy-app".into()];
        guest.access.legacy_client_ids = owner.access.legacy_client_ids.clone();
        guest.auth.user = None;
        shared(&mut owner, "existing-peer", Role::Viewer);

        let node = guest.device.node_id();
        let nonce = identity_nonce(&node);
        let token = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "legacy-app", "iat": 1_000_000, "exp": 1_000_100_000,
            "nonce": nonce, "email": "guest@example.com", "email_verified": true
        }));
        let request = Message::Request { token: token.clone(), approval_status: false };
        on_message(&mut owner, "board-1", &node, &serde_json::to_vec(&request).unwrap()).unwrap();
        let accepted = &owner.access.requests["board-1"][&node];
        assert!(accepted.verified);
        assert_eq!(accepted.user.email, "guest@example.com");

        let certs = owner.store.read("sync/google-certs.json").unwrap();
        guest.store.write("sync/google-certs.json", &certs).unwrap();
        let effects = auth::on_auth(&mut guest, auth::In::Token { nonce, token });
        assert!(effects.contains(&Effect::Error("token was issued for another app".into())));
        assert!(guest.auth.user.is_none());
        assert!(guest.access.token.is_none());
    }

    #[test]
    fn request_then_approve() {
        let mut owner = core(7);
        let mut guest = core(8);
        let node = guest.device.node_id();
        shared(&mut owner, "existing-peer", Role::Viewer);
        let token = token(&owner, &node);
        guest.access.token = Some(token);
        guest.access.pending.insert("board-1".into(), Pending {
            owner: owner.device.node_id(), since: guest.device.now_ms(), asked_at: None, approval_confirmed: false, retried: false, grant: None,
        });
        let sender = owner.device.node_id();
        let request = sent_to(&peer_seen(&mut guest, "board-1", &sender), &sender);
        assert!(!guest.access.pending["board-1"].waiting_for_approval(guest.device.now_ms()));
        let reply = on_message(&mut owner, "board-1", &node, &request).unwrap();
        on_message(&mut guest, "board-1", &sender, &sent_to(&reply, &node)).unwrap();
        assert!(guest.access.pending["board-1"].waiting_for_approval(guest.device.now_ms()));
        assert_eq!(owner.access.requests["board-1"].len(), 1);
        assert!(!can_write(&owner, "board-1", &node));
        let effects = approve(&mut owner, "board-1", &node, Role::Editor).unwrap();
        let bytes = effects.iter().find_map(|effect| match effect {
            Effect::Net(net::Out::Access { node: to, bytes, .. }) if to == &node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        on_message(&mut guest, "board-1", &sender, &bytes).unwrap();
        assert!(can_write(&guest, "board-1", &node));
        assert!(!guest.access.pending.contains_key("board-1"));
        assert!(owner.access.requests["board-1"].is_empty());
        // Owner powers stay with the original device even for another device on the same account.
        let record = record(&guest, "board-1").unwrap();
        assert_eq!(role_of(&record, &node), Some(Role::Editor));
        assert!(remove(&mut guest, "board-1", "owner@example.com").is_err());
    }

    fn sent_to(effects: &[Effect], to: &str) -> Vec<u8> {
        effects.iter().find_map(|effect| match effect {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == to => Some(bytes.clone()),
            _ => None,
        }).expect("message sent")
    }

    #[test]
    fn an_unanswered_join_retries_after_rate_limiting_and_on_reconnect() {
        let board = "board-1";
        let (mut owner, owner_clock) = core_with_clock(7);
        shared(&mut owner, "peer", Role::Viewer);
        let url = create_link(&mut owner, board, Role::Editor, false).unwrap()
            .into_iter().find_map(|e| if let Effect::Copy(url) = e { Some(url) } else { None }).unwrap();
        let (mut guest, guest_clock) = core_with_clock(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        assert!(!rate_limited(&mut owner, board, &guest_node));

        crate::sync::open_link(&mut guest, &url);
        let seen = || net::In::PeerSeen { board: board.into(), node: owner_node.clone() };
        let request = sent_to(&crate::sync::on_net(&mut guest, seen()), &owner_node);
        assert!(on_message(&mut owner, board, &guest_node, &request).unwrap().is_empty());
        assert!(tick_pending(&mut guest).is_empty());

        owner_clock.set(owner_clock.get() + JOIN_RETRY_MS);
        guest_clock.set(guest_clock.get() + JOIN_RETRY_MS);
        let retry = sent_to(&crate::sync::tick(&mut guest), &owner_node);
        let reply = on_message(&mut owner, board, &guest_node, &retry).unwrap();
        assert!(role_of(&record(&owner, board).unwrap(), &guest_node).is_some());
        // The connection drops before the guest receives the successful reply.
        assert!(tick_pending(&mut guest).is_empty());
        crate::sync::on_net(&mut guest, net::In::PeerDown { board: board.into(), node: owner_node.clone() });
        assert!(guest.access.pending[board].asked_at.is_none());
        assert!(!guest.access.pending[board].waiting_for_approval(guest_clock.get()));
        assert_eq!(sent_to(&crate::sync::on_net(&mut guest, seen()), &owner_node), retry);
        crate::sync::on_net(&mut guest, net::In::Access {
            board: board.into(), node: owner_node, bytes: sent_to(&reply, &guest_node),
        });
        assert!(has_device_access(&guest, board));
    }

    #[test]
    fn guest_link_needs_the_secret_and_stops_when_revoked() {
        let mut owner = core(7);
        shared(&mut owner, "peer", Role::Viewer);
        create_link(&mut owner, "board-1", Role::Editor, false).unwrap();
        let link = record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets["board-1"][&link].clone();
        let join = |secret: &str| serde_json::to_vec(&Message::LinkJoin {
            link: link.clone(), secret: secret.into(), name: "Guest A".into(), token: None, approval_status: false,
        }).unwrap();

        let thief = core(9).device.node_id();
        on_message(&mut owner, "board-1", &thief, &join("0000")).unwrap();
        assert_eq!(role_of(&record(&owner, "board-1").unwrap(), &thief), None);

        let mut guest = core(8);
        guest.auth.user = None;
        let node = guest.device.node_id();
        guest.access.pending.insert("board-1".into(), Pending {
            owner: owner.device.node_id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: Some((link.clone(), secret.clone())),
        });
        let effects = on_message(&mut owner, "board-1", &node, &join(&secret)).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert_eq!(role_of(&rec, &node), Some(Role::Editor));
        assert_eq!(rec.body.links[0].uses, 1);
        on_message(&mut guest, "board-1", &owner.device.node_id(), &sent_to(&effects, &node)).unwrap();
        assert!(can_write(&guest, "board-1", &node));
        assert!(!guest.access.pending.contains_key("board-1"));

        revoke_link(&mut owner, "board-1", &link).unwrap();
        let late = core(10).device.node_id();
        on_message(&mut owner, "board-1", &late, &join(&secret)).unwrap();
        assert_eq!(role_of(&record(&owner, "board-1").unwrap(), &late), None);
        // People already in keep their access.
        assert_eq!(role_of(&record(&owner, "board-1").unwrap(), &node), Some(Role::Editor));
    }

    #[test]
    fn manager_changes_people_but_not_owner_or_managers() {
        let mut owner = core(7);
        let manager = core(8);
        let manager_node = manager.device.node_id();
        let current = shared(&mut owner, &manager_node, Role::Manager);
        let mut body = current.body.clone();
        body.rev += 1;
        body.members.push(Member { email: "e@example.com".into(), name: "E".into(), role: Role::Editor,
            nodes: vec!["e-node".into()], picture: String::new() });
        assert!(verify_next(&current, &sign(&manager, body.clone()).unwrap()).is_ok());
        let mut promote = body.clone();
        promote.members.last_mut().unwrap().role = Role::Manager;
        assert!(verify_next(&current, &sign(&manager, promote).unwrap()).is_err());
        let mut takeover = current.body.clone();
        takeover.rev += 1;
        takeover.members[0].role = Role::Viewer;
        takeover.members[1].role = Role::Owner;
        assert!(verify_next(&current, &sign(&manager, takeover).unwrap()).is_err());
        let mut outsider = current.body.clone();
        outsider.rev += 1;
        assert!(sign(&core(9), outsider).is_err());
    }

    #[test]
    fn transfer_needs_the_new_owner_to_accept_and_changes_nothing_else() {
        let mut owner = core(7);
        let mut heir = core(8);
        heir.auth.user = Some(auth::User { email: "peer@example.com".into(), name: "Peer".into(), ..Default::default() });
        let heir_node = heir.device.node_id();
        shared(&mut owner, &heir_node, Role::Editor);
        transfer(&mut owner, "board-1", "peer@example.com").unwrap();
        let offered = record(&owner, "board-1").unwrap();
        save_trusted(&mut heir, &owner, offered.clone());
        assert!(offered_to_me(&heir, "board-1"));
        let mut sneaky = offered.body.clone();
        sneaky.rev += 1;
        sneaky.pending_owner.clear();
        for m in &mut sneaky.members { m.role = if m.email == "peer@example.com" { Role::Owner } else { Role::Viewer }; }
        assert!(verify_next(&offered, &sign(&heir, sneaky).unwrap()).is_err());
        accept_transfer(&mut heir, "board-1").unwrap();
        let after = record(&heir, "board-1").unwrap();
        assert!(verify_next(&offered, &after).is_ok());
        assert!(is_owner(&after, &heir_node));
        assert_eq!(role_of(&after, &owner.device.node_id()), Some(Role::Manager));
    }

    #[test]
    fn recovery_key_restores_ownership_on_a_new_device() {
        let mut owner = core(7);
        shared(&mut owner, "peer", Role::Viewer);
        let effects = create_recovery(&mut owner, "board-1").unwrap();
        let text = effects.iter().find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()),
            _ => None,
        }).unwrap();
        let (board, _) = parse_recovery(&text).unwrap();
        assert_eq!(board, "board-1");
        assert!(parse_recovery("Board id: board-1\nKey: 1234").is_err());

        let mut fresh = core(11);
        let fresh_node = fresh.device.node_id();
        let current = record(&owner, "board-1").unwrap();
        save_trusted(&mut fresh, &owner, current.clone());
        let effects = recover(&mut fresh, &text).unwrap();
        let restored = record(&fresh, "board-1").unwrap();
        assert!(is_owner(&restored, &fresh_node));
        assert!(verify_next(&current, &restored).is_ok());
        // The old owner device accepts the change it receives.
        let bytes = sent_to(&effects, &owner.device.node_id());
        on_message(&mut owner, "board-1", &fresh_node, &bytes).unwrap();
        assert!(is_owner(&record(&owner, "board-1").unwrap(), &fresh_node));
    }

    /// Store a record on another device as if it had joined through the owner's link.
    fn save_trusted(core: &mut Core, owner: &Core, record: SignedAccess) {
        pin_owner(core, "board-1", &owner.device.node_id()).unwrap();
        save(core, record).unwrap();
    }

    #[test]
    fn board_links_parse_web_and_old_forms() {
        let link = crate::sync::make_grant_link("board-1", "abc", "l1", "s3cret");
        let parsed = crate::sync::parse_board_link(&link).unwrap();
        assert_eq!(parsed.board, "board-1");
        assert_eq!(parsed.peer.as_deref(), Some("abc"));
        assert_eq!(parsed.grant, Some(("l1".into(), "s3cret".into())));
        let old = crate::sync::parse_board_link("miref://board/board-2?peer=xyz").unwrap();
        assert_eq!((old.board.as_str(), old.peer.as_deref(), old.grant), ("board-2", Some("xyz"), None));
        assert!(crate::sync::parse_board_link("https://miref.e18.us/b/../x#t=a").is_err());
    }

    #[test]
    fn verified_record_cache_rejects_tampering_and_device_switch() {
        let mut owner = core(21);
        shared(&mut owner, "peer", Role::Editor);
        let rec = record(&owner, "board-1").expect("initial verify");
        assert!(owner.access.verified.borrow().contains_key("board-1"));
        assert_eq!(record(&owner, "board-1"), Some(rec.clone()));

        // Tampering with the cached record invalidates verification immediately.
        let mut bad = rec.clone();
        bad.body.rev += 1;
        owner.access.records.insert("board-1".into(), bad);
        assert!(record(&owner, "board-1").is_none());
        assert!(!owner.access.verified.borrow().contains_key("board-1"));

        // Restoring the genuine record verifies again; switching devices clears the cache.
        owner.access.records.insert("board-1".into(), rec);
        assert!(record(&owner, "board-1").is_some());
        owner.set_device(Box::new(TestDevice(ed25519_dalek::SigningKey::from_bytes(&[22; 32]), Rc::new(Cell::new(1_000_100_000)))));
        assert!(owner.access.verified.borrow().is_empty());
        assert!(record(&owner, "board-1").is_none());
    }
}
