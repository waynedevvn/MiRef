//! Owner-signed board access records and Google identity verification, compatible with Studio.
use crate::i18n::{tr, trf};
use crate::{auth, net, Core, Effect};
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const SIGNING_CONTEXT: &[u8] = b"miref-board-access-v1\0";
const OWNER_PIN_CONTEXT: &[u8] = b"miref-owner-pin-v1\0";
const TOKEN_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
/// A token this close to its end may be refused by the time it arrives.
const TOKEN_MARGIN_SECS: i64 = 60;
const CERTS_RETRY_MS: u64 = 5 * 60 * 1000;
const MAX_REQUESTS: usize = 50;
const REQUEST_TTL_MS: u64 = 30 * 24 * 3600 * 1000;
const REQUEST_GAP_MS: u64 = 2_000;
const OWNER_REPLY_MS: u64 = 15_000;
/// The same for a link that names no way in but the owner's own network: a device there answers at once.
const NEARBY_REPLY_MS: u64 = 6_000;
const APPROVAL_FALLBACK_MS: u64 = 2_000;
// Give the owner-side rate limit a margin for differences in request transit time.
const JOIN_RETRY_MS: u64 = REQUEST_GAP_MS + 500;
const LINK_PW_ROUNDS: usize = 100_000;
const LINK_PW_MAX_CHARS: usize = 128;
const LOCAL_HD_PATH: &str = "access/local-hd.json";

fn is_false(v: &bool) -> bool { !*v }

/// A member's permission on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    /// The account that owns the board; any of its devices signs access lists.
    Owner,
    /// May invite people, change editors, commenters and viewers, and manage links.
    Manager,
    /// May modify board content and comments.
    Editor,
    /// May read board content.
    Viewer,
    /// May read board content, broadcast cursors/presence, and add/reply/resolve comments.
    Commenter,
}

impl Role {
    /// Whether this role may mutate board items, groups, and assets.
    pub const fn edits_board(self) -> bool {
        matches!(self, Self::Owner | Self::Manager | Self::Editor)
    }

    /// Whether this role may post, reply to, edit own, or resolve comments.
    pub const fn comments(self) -> bool {
        !matches!(self, Self::Viewer)
    }
}

const fn role_rank(role: Role) -> u8 {
    match role {
        Role::Viewer => 1,
        Role::Commenter => 2,
        Role::Editor => 3,
        Role::Manager => 4,
        Role::Owner => 5,
    }
}

const fn best_role(a: Role, b: Role) -> Role {
    if role_rank(a) >= role_rank(b) { a } else { b }
}

/// Standard expiry presets for share links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkExpiry {
    Day1,
    Days7,
    Days30,
    Never,
}

impl LinkExpiry {
    /// Default link expiry for a role: 30 days for View/Comment, 7 days for Edit.
    pub const fn default_for(role: Role) -> Self {
        match role {
            Role::Editor => Self::Days7,
            Role::Viewer | Role::Commenter | Role::Manager | Role::Owner => Self::Days30,
        }
    }

    /// Duration in milliseconds, or `None` for [`LinkExpiry::Never`].
    pub const fn duration_ms(self) -> Option<u64> {
        const DAY_MS: u64 = 24 * 3600 * 1000;
        match self {
            Self::Day1 => Some(DAY_MS),
            Self::Days7 => Some(7 * DAY_MS),
            Self::Days30 => Some(30 * DAY_MS),
            Self::Never => None,
        }
    }

    /// Absolute Unix millisecond expiry timestamp from `now_ms`.
    pub const fn expires_at(self, now_ms: u64) -> Option<u64> {
        match self.duration_ms() {
            Some(d) => Some(now_ms.saturating_add(d)),
            None => None,
        }
    }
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
    /// Optional expiry timestamp in Unix milliseconds (not permitted on `Role::Owner`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Verified Google subject id (`sub`), populated once v2 fields are active on the board.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sub: String,
}

/// A Google Workspace organisation (`hd`) rule granting automatic membership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainRule {
    /// Lowercase ASCII Workspace domain (e.g. `example.com`).
    pub domain: String,
    /// Role granted to verified accounts matching `domain` (`Viewer`, `Commenter`, or `Editor`).
    pub role: Role,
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
    /// Google Workspace organisation rules (`hd` claim).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<DomainRule>,
    /// Unix milliseconds when this revision was signed (omitted while mixed-version v1 compat is active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
}

impl AccessBody {
    /// Whether this body uses any v2 sharing feature (excluding `at_ms` itself).
    fn has_v2_features(&self) -> bool {
        self.members.iter().any(|m| m.role == Role::Commenter || m.expires_ms.is_some() || !m.sub.is_empty())
            || self.guests.iter().any(|g| g.role == Role::Commenter || g.expires_ms.is_some())
            || self.links.iter().any(|l| l.role == Role::Commenter || l.has_password)
            || !self.domains.is_empty()
    }

    /// Whether this body carries any v2 field/variant that older (non-`CAP_SHARE2`) peers cannot re-serialize.
    pub fn uses_v2(&self) -> bool {
        self.has_v2_features() || self.at_ms.is_some()
    }
}

/// A guest link; possession of its secret (whose hash is stored here) admits a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    /// Short random id carried in the link.
    pub id: String,
    /// Permission given to people who join with it (viewer, commenter, or editor).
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
    /// SHA-256 of the link auth secret, lowercase hex.
    pub secret_hash: String,
    /// Revoked links admit nobody new.
    #[serde(default)]
    pub revoked: bool,
    /// Whether an extra hand-typed password is mixed into `secret_hash`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_password: bool,
}

/// A device admitted through a guest link, without a verified account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guest {
    /// Device public key.
    pub node: String,
    /// Name the guest typed.
    pub name: String,
    /// Viewer, commenter, or editor.
    pub role: Role,
    /// Id of the link it came through.
    pub link: String,
    /// Optional expiry timestamp in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

/// One verified entry in a board's access activity log, derived by diffing `access/<board>.log.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessEvent {
    /// Signed revision number.
    pub rev: u64,
    /// Unix milliseconds when this revision was signed, if present.
    pub at_ms: Option<u64>,
    /// Display name/email of the signer (or `"Recovery key"`).
    pub actor: String,
    /// Human-readable summary of what changed in this revision.
    pub summary: String,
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
    Denied {
        reason: String,
        /// The owner could not confirm the Google account: a fresh sign-in answers it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sign_in: bool,
    },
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
    Recover {
        key: String,
        signature: String,
        /// The asking device has the record of this revision: answer with the ones after it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<u64>,
    },
    /// Link requires a hand-typed password in addition to the URL secret.
    PasswordRequired { link: String },
    /// Admitted Viewer/Commenter asking signers for a higher role without losing current access.
    RequestUpgrade {
        role: Role,
        #[serde(default)]
        token: Option<String>,
    },
    /// Signer declined a `RequestUpgrade`; requester keeps current access.
    UpgradeDenied { reason: String },
    /// A member who cannot invite asks the signers for a link to pass on.
    AskInvite,
    /// A signer's answer to `AskInvite`: a link the member may pass on (their own role at most).
    InviteLink { url: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RequestMeta {
    pub(crate) requested_role: Role,
    pub(crate) upgrade: bool,
    pub(crate) at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRequest {
    node: String,
    user: auth::User,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    #[serde(default)]
    verified: bool,
    requested_role: Role,
    #[serde(default)]
    upgrade: bool,
    #[serde(default)]
    at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum LinkSecretEntry {
    Plain(String),
    Pair { url: String, auth: String },
}

impl LinkSecretEntry {
    fn url(&self) -> &str {
        match self {
            Self::Plain(s) => s,
            Self::Pair { url, .. } => url,
        }
    }

    fn auth(&self) -> &str {
        match self {
            Self::Plain(s) => s,
            Self::Pair { auth, .. } => auth,
        }
    }
}

enum DeferredAuth {
    Request {
        token: String,
        approval_status: bool,
    },
    LinkJoin {
        link: String,
        secret: String,
        name: String,
        token: String,
        approval_status: bool,
    },
    RequestUpgrade {
        role: Role,
        token: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalHd {
    sub: String,
    hd: String,
}

#[derive(Debug)]
pub(crate) struct VerifiedId {
    pub(crate) user: auth::User,
    pub(crate) hd: Option<String>,
    /// When Google issued the token, seconds since the epoch.
    pub(crate) iat: i64,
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
    /// Extra metadata for queued requests (requested role, upgrade flag, timestamp).
    pub(crate) request_meta: BTreeMap<String, BTreeMap<String, RequestMeta>>,
    /// Boards whose persisted `access/<board>.requests.json` has been loaded into memory.
    requests_loaded: BTreeSet<String>,
    pub(crate) notice: BTreeMap<String, String>,
    pub(crate) client_id: String,
    /// Verified Google Workspace domain (`hd` claim) for the signed-in account, persisted in `access/local-hd.json`.
    pub(crate) local_hd: Option<String>,
    /// Additional accepted peer ID token audiences baked via `MIREF_OAUTH_CLIENT_ID`,
    /// `MIREF_WEB_OAUTH_CLIENT_ID`, and `MIREF_OAUTH_LEGACY_CLIENT_IDS`.
    legacy_client_ids: Vec<String>,
    pub(crate) token: Option<String>,
    /// A sign-in for a token is under way: a `Status` that arrives meanwhile must not start another.
    pub(crate) token_asked: bool,
    /// Pending joins that wait for a fresh Google sign-in, and whether their owner is connected.
    pub(crate) sign_in: BTreeMap<String, bool>,
    /// An owner refused the token the shell may still hold: the next sign-in must bring a new one.
    pub(crate) token_refused: bool,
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
    /// When a peer was last asked for newer records with the account's key (board, node).
    join_asked: BTreeMap<(String, String), u64>,
    /// Guest link URL secrets this device created, so it can copy them again (board -> link id -> url secret).
    pub(crate) link_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// Derived auth secrets for links this device created (board -> link id -> auth secret).
    pub(crate) link_auth_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// Boards whose pending link join requires a password (board -> link id).
    pub(crate) password_required: BTreeMap<String, String>,
    /// Error shown on the link password prompt after a wrong attempt (board -> message).
    pub(crate) password_error: BTreeMap<String, String>,
    /// Original URL secret for a pending password-protected link join (board -> url secret).
    link_url_secrets: BTreeMap<String, String>,
    /// In-flight role upgrade requests sent by this device (board -> requested role).
    pub(crate) upgrade_pending: BTreeMap<String, Role>,
    /// Boards where this device asked for a link to pass on and has no answer yet.
    pub(crate) invite_asked: BTreeSet<String>,
    /// Links a signer sent this device to pass on (board -> URL).
    pub(crate) invite_links: BTreeMap<String, String>,
    /// Members asking this signer for a link to pass on (board -> asking nodes).
    pub(crate) invite_asks: BTreeMap<String, BTreeSet<String>>,
    /// Per-board peer `CAP_SHARE2` capability map (board -> node -> share2).
    peer_share2: BTreeMap<String, BTreeMap<String, bool>>,
    /// Expired member/guest nodes already handled by `tick_pending` for each board.
    handled_expired: BTreeMap<String, BTreeSet<String>>,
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
    pub(crate) certs_in_flight: bool,
    pub(crate) certs_fetch_failed: bool,
    deferred: BTreeMap<(String, String), DeferredAuth>,
    /// The `Shared` list of `Your boards` is showing.
    pub(crate) list_shared: bool,
    /// The web page shows the boards shared with this browser instead of one board.
    pub(crate) web_list: bool,
    /// Disk scan behind [`shared_list`], keyed by the access and library change counters.
    scan: std::cell::RefCell<Option<((u64, u64), std::rc::Rc<Scan>)>>,
    /// Joins this core saved as waiting: a missing file means another tab cancelled them.
    noted_waiting: BTreeSet<String>,
    /// Change counter [`adopt_saved`] last acted on.
    seen_epoch: u64,
    /// Cache of the latest verified `(me, record, pin)` per board so repeated permission checks
    /// skip redundant Ed25519 verifications while the record and pin are unchanged.
    verified: std::cell::RefCell<BTreeMap<String, VerifiedAccess>>,
}

/// Optional compiled desktop/web/legacy Google OAuth client ids accepted as peer ID token
/// audiences alongside the app's own `client_id` so desktop and web peers verify each other.
const COMPILED_OAUTH_CLIENT_ID: Option<&str> = option_env!("MIREF_OAUTH_CLIENT_ID");
const COMPILED_WEB_OAUTH_CLIENT_ID: Option<&str> = option_env!("MIREF_WEB_OAUTH_CLIENT_ID");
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

fn compiled_peer_client_ids() -> Vec<String> {
    let mut out = Vec::new();
    for raw in [COMPILED_OAUTH_CLIENT_ID, COMPILED_WEB_OAUTH_CLIENT_ID, COMPILED_LEGACY_CLIENT_IDS]
        .into_iter()
        .flatten()
    {
        for id in parse_client_ids(raw) {
            if !out.iter().any(|existing| existing == &id) {
                out.push(id);
            }
        }
    }
    out
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            legacy_client_ids: compiled_peer_client_ids(),
            ..Self::default()
        }
    }

    pub(crate) fn clear_verified(&mut self) {
        self.verified.get_mut().clear();
    }
}

pub(crate) fn clear_session_state(core: &mut Core) {
    cut!();
    core.access.local_hd = None;
    core.access.request_meta.clear();
    core.access.requests_loaded.clear();
    core.access.password_required.clear();
    core.access.password_error.clear();
    core.access.link_url_secrets.clear();
    core.access.upgrade_pending.clear();
    core.access.peer_share2.clear();
    core.access.handled_expired.clear();
    core.access.list_shared = false;
    core.access.noted_waiting.clear();
}

/// Record whether a connected peer on `board` advertises `CAP_SHARE2`.
pub(crate) fn set_peer_share2(core: &mut Core, board: &str, node: &str, share2: bool) {
    cut!();
    core.access.peer_share2.entry(board.into()).or_default().insert(node.into(), share2);
}

/// Drop a disconnected peer's `CAP_SHARE2` state.
pub(crate) fn clear_peer_share2(core: &mut Core, board: &str, node: &str) {
    cut!();
    if let Some(map) = core.access.peer_share2.get_mut(board) {
        map.remove(node);
    }
}

/// Whether `node` has advertised `CAP_SHARE2` for this board, including before admission.
pub(crate) fn peer_has_share2(core: &Core, board: &str, node: &str) -> bool {
    core.access.peer_share2.get(board).and_then(|m| m.get(node)).copied().unwrap_or(false)
}

/// Whether at least one admitted and confirmed peer on `board` advertises `CAP_SHARE2`.
pub(crate) fn has_share2_peer(core: &Core, board: &str) -> bool {
    core.sync.sessions.get(board).is_some_and(|session| {
        session.peers.keys().any(|node| peer_has_share2(core, board, node))
    })
}

pub(crate) fn clear_board_peer_caps(core: &mut Core, board: &str) {
    cut!();
    core.access.peer_share2.remove(board);
}

/// Whether at least one peer is tracked on `board` and every connected/tracked peer advertises `CAP_SHARE2`.
pub(crate) fn all_peers_share2(core: &Core, board: &str) -> bool {
    let session_peers = core.sync.sessions.get(board).map(|s| &s.peers);
    let caps = core.access.peer_share2.get(board);
    let mut saw_any = false;
    if let Some(peers) = session_peers {
        for node in peers.keys() {
            saw_any = true;
            if !caps.and_then(|m| m.get(node)).copied().unwrap_or(false) {
                return false;
            }
        }
    }
    if let Some(map) = caps {
        for &v in map.values() {
            saw_any = true;
            if !v {
                return false;
            }
        }
    }
    saw_any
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

pub(crate) fn node_key(node: &str) -> Option<[u8; 32]> {
    cut!();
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

/// [`signers`] at `now_ms`, dropping managers whose `expires_ms` has passed.
pub fn signers_at(body: &AccessBody, now_ms: u64) -> BTreeSet<String> {
    let mut out = owner_nodes(body);
    out.extend(
        body.members
            .iter()
            .filter(|m| m.role == Role::Manager && !member_expired(m, now_ms))
            .flat_map(|m| m.nodes.iter().cloned()),
    );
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
/// and a manager only touched editors, commenters, viewers, guests, links, and domains.
///
/// This is the structural rule for a chain that is already trusted as a checkpoint (the locally
/// stored head or history log). It cannot prove that the signer had not expired when the record was
/// made: `Member.expires_ms` is absolute, but `at_ms` is signer-controlled and can be backdated.
/// Records received now go through [`verify_next_at`] instead.
pub fn verify_next(prev: &SignedAccess, next: &SignedAccess) -> Result<()> {
    verify_next_chain(prev, next, None)
}

/// [`verify_next`] for a record accepted now: the signer, and an ownership heir accepting a
/// transfer, must still hold unexpired authority at `now_ms` (the receiver's clock), so an expired
/// manager or an expired heir cannot advance a live board.
pub fn verify_next_at(prev: &SignedAccess, next: &SignedAccess, now_ms: u64) -> Result<()> {
    verify_next_chain(prev, next, Some(now_ms))
}

fn verify_next_chain(prev: &SignedAccess, next: &SignedAccess, now_ms: Option<u64>) -> Result<()> {
    let (p, n) = (&prev.body, &next.body);
    ensure!(n.board == p.board && n.owner_node == p.owner_node, "Access record is for another board");
    ensure!(Some(n.rev) == p.rev.checked_add(1), "Access record skips a revision");
    ensure!(is_authentic(next, &p.board, &p.owner_node), "Access record signature is not valid");
    let signer = signer_of(n);
    if !p.pending_owner.is_empty()
        && p.members.iter().any(|m| {
            m.email == p.pending_owner
                && m.nodes.iter().any(|x| x == signer)
                && now_ms.is_none_or(|now| !member_expired(m, now))
        })
    {
        let mut expected = p.clone();
        for m in &mut expected.members {
            if m.role == Role::Owner { m.role = Role::Manager; }
            if m.email == p.pending_owner {
                m.role = Role::Owner;
                m.expires_ms = None;
            }
        }
        expected.pending_owner.clear();
        expected.rev = n.rev;
        expected.signer = n.signer.clone();
        expected.at_ms = n.at_ms;
        ensure!(&expected == n, "Accepting ownership may not change anything else");
        return Ok(());
    }
    ensure!(
        match now_ms {
            Some(now) => signers_at(p, now).contains(signer),
            None => signers(p).contains(signer),
        },
        "This device may not change access to the board"
    );
    ensure!(
        n.members.iter().all(|m| m.role != Role::Owner || m.expires_ms.is_none()),
        "The owner cannot have an expiry"
    );
    ensure!(
        n.guests.iter().all(|g| matches!(g.role, Role::Editor | Role::Commenter | Role::Viewer))
            && n.links.iter().all(|l| matches!(l.role, Role::Editor | Role::Commenter | Role::Viewer)),
        "Guests can only view, comment, or edit"
    );
    ensure!(
        n.domains.iter().all(|d| {
            matches!(d.role, Role::Editor | Role::Commenter | Role::Viewer)
                && valid_workspace_domain(&d.domain).as_deref() == Some(d.domain.as_str())
        }),
        "Domain rules must use a valid Workspace domain and view, comment, or edit role"
    );
    if !owner_nodes(p).contains(signer) {
        ensure!(same_people(p, n, &[Role::Owner, Role::Manager]), "Only the owner can change the owner or managers");
        ensure!(p.recovery == n.recovery && p.pending_owner == n.pending_owner,
            "Only the owner can change recovery keys or ownership");
    }
    Ok(())
}

pub(crate) fn record(core: &Core, board: &str) -> Option<SignedAccess> {
    cut!();
    if !crate::sync::valid_board_id(board) { return None; }
    let record = core.access.records.get(board).cloned().or_else(|| saved_record(core, board))?;
    verified_record(core, board, record)
}

fn saved_record(core: &Core, board: &str) -> Option<SignedAccess> {
    serde_json::from_slice(&core.store.read(&format!("access/{board}.json"))?).ok()
}

/// `record` when it is signed by the owner this device trusts for `board`.
fn verified_record(core: &Core, board: &str, record: SignedAccess) -> Option<SignedAccess> {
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

fn member_expired(member: &Member, now_ms: u64) -> bool {
    member.role != Role::Owner && member.expires_ms.is_some_and(|exp| exp <= now_ms)
}

fn guest_expired(guest: &Guest, now_ms: u64) -> bool {
    guest.expires_ms.is_some_and(|exp| exp <= now_ms)
}

/// Whether a verified Google identity may extend an existing member record without the owner: the
/// email must match and, once a subject is bound, the verified subject must be that same account.
/// Only a record with no subject and no devices is an unbound invitation that the first verified
/// account may claim: a v1 record (empty subject) that already has devices belongs to whoever
/// joined with that address before, which a reassigned Workspace address cannot prove.
fn member_identity_matches(member: &Member, user: &auth::User) -> bool {
    !user.email.is_empty()
        && member.email == user.email
        && if member.sub.is_empty() { member.nodes.is_empty() } else { member.sub == user.sub }
}

/// Whether `member` is bound to a different Google account than `user`. The owner may still attach
/// a device to an unbound (v1) record by approving it; a bound subject mismatch is never attached.
fn member_subject_conflicts(member: &Member, user: &auth::User) -> bool {
    !member.sub.is_empty() && member.sub != user.sub
}

/// Admit `user` on `node` under a Workspace domain rule, reusing or re-issuing the member record
/// with that email. Returns `false` when an active member already holds the email for a different
/// Google account: the caller must queue the request for the owner instead of attaching the device
/// and handing over that record's role and device list.
fn admit_domain_member(
    body: &mut AccessBody,
    user: &auth::User,
    node: &str,
    role: Role,
    wants_sub: bool,
    now_ms: u64,
) -> bool {
    if !body.members.iter().any(|m| m.email == user.email) {
        body.members.push(Member {
            email: user.email.clone(),
            name: user.name.clone(),
            picture: user.picture.clone(),
            role,
            nodes: vec![node.into()],
            expires_ms: None,
            sub: if wants_sub { user.sub.clone() } else { String::new() },
        });
        return true;
    }
    let member = body.members.iter_mut().find(|m| m.email == user.email).expect("checked");
    if !member_identity_matches(member, user) {
        // Possibly a different holder of a reassigned address: re-issue the expired record to the
        // verified account, dropping the former holder's devices; leave an active record to the owner.
        if !member_expired(member, now_ms) {
            return false;
        }
        member.nodes.clear();
        member.sub.clear();
    }
    if !member.nodes.iter().any(|n| n == node) {
        member.nodes.push(node.into());
    }
    member.role = role;
    member.name = user.name.clone();
    member.picture = user.picture.clone();
    member.expires_ms = None;
    if wants_sub && !user.sub.is_empty() {
        member.sub = user.sub.clone();
    }
    true
}

/// Permission for a device: its account's role, or its guest role (ignoring per-person expiry).
pub fn role_of(record: &SignedAccess, node: &str) -> Option<Role> {
    cut!();
    record.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)).map(|m| m.role)
        .or_else(|| record.body.guests.iter().find(|g| g.node == node).map(|g| g.role))
}

/// Active permission for a device at `now_ms`, returning `None` once a member or guest's
/// `expires_ms` has passed (`Role::Owner` never expires).
pub fn active_role_of(record: &SignedAccess, node: &str, now_ms: u64) -> Option<Role> {
    cut!();
    if let Some(member) = record.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)) {
        return (!member_expired(member, now_ms)).then_some(member.role);
    }
    record
        .body
        .guests
        .iter()
        .find(|g| g.node == node && !guest_expired(g, now_ms))
        .map(|g| g.role)
}

/// Whether a device may change who has access (owner devices, managers, recovery keys).
pub fn can_manage(record: &SignedAccess, node: &str) -> bool {
    signers(&record.body).contains(node)
}

fn can_manage_at(record: &SignedAccess, node: &str, now_ms: u64) -> bool {
    is_owner(record, node)
        || (can_manage(record, node) && active_role_of(record, node, now_ms).is_some())
}

/// Whether a device belongs to the owner account.
pub fn is_owner(record: &SignedAccess, node: &str) -> bool {
    owner_nodes(&record.body).contains(node)
}

/// Whether a node's board document updates may be accepted (`Role::edits_board`).
pub fn can_write(core: &Core, board: &str, node: &str) -> bool {
    let now = core.device.now_ms();
    record(core, board)
        .and_then(|r| active_role_of(&r, node, now))
        .is_some_and(Role::edits_board)
}

/// Whether a node's comment document updates may be accepted (`Role::comments`).
pub fn can_comment(core: &Core, board: &str, node: &str) -> bool {
    let now = core.device.now_ms();
    record(core, board)
        .and_then(|r| active_role_of(&r, node, now))
        .is_some_and(Role::comments)
}

/// Whether `node` belongs to an active verified member account on `board` (not a guest link).
pub fn is_member(core: &Core, board: &str, node: &str) -> bool {
    let now = core.device.now_ms();
    record(core, board).is_some_and(|r| {
        r.body
            .members
            .iter()
            .any(|m| !member_expired(m, now) && m.nodes.iter().any(|n| n == node))
    })
}

/// Whether this device already has a valid, unexpired signed access record granting a role on `board`.
pub(crate) fn has_device_access(core: &Core, board: &str) -> bool {
    let me = core.device.node_id();
    let now = core.device.now_ms();
    !me.is_empty() && record(core, board).is_some_and(|r| active_role_of(&r, &me, now).is_some())
}

/// Identity for this device from `board`'s signed access record when Google status is absent.
pub(crate) fn device_peer_user(core: &Core, board: &str) -> Option<net::PeerUser> {
    cut!();
    let me = core.device.node_id();
    if me.is_empty() { return None; }
    let rec = record(core, board)?;
    let (name, email, picture) = identity(&rec, &me)?;
    Some(net::PeerUser { name, email, color: core.user_color(), picture })
}

/// Name, email and picture of a device: its account, or the name a guest typed (no email, no picture).
pub(crate) fn identity(record: &SignedAccess, node: &str) -> Option<(String, String, String)> {
    cut!();
    match record.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)) {
        Some(m) => Some((m.name.clone(), m.email.clone(), m.picture.clone())),
        None => record.body.guests.iter().find(|g| g.node == node)
            .map(|g| (g.name.clone(), String::new(), String::new())),
    }
}

/// A viewer (no board library) whose join ended stays on the join dialog, which shows `notice`.
pub(crate) fn show_ended(core: &mut Core, board: &str, notice: String) -> Vec<Effect> {
    cut!();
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

/// What this device has saved about sharing `board`, besides an open question to join it.
pub(crate) fn state_files(board: &str) -> [String; 7] {
    [
        format!("access/{board}.json"), format!("access/{board}.log.json"), format!("access/{board}.pin.json"),
        requests_path(board), link_secrets_path(board), join_link_path(board), format!("keep/{board}.json"),
    ]
}

/// Saved access state changed behind this module's back.
pub(crate) fn changed() { touch(); }

/// Drop all access state belonging to a deleted board.
pub fn forget(core: &mut Core, board: &str) {
    cut!();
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
    core.access.request_meta.remove(board);
    core.access.requests_loaded.remove(board);
    core.access.notice.remove(board);
    core.access.dismissed_alert.remove(board);
    core.access.last_request.retain(|(b, _), _| b != board);
    core.access.last_removed_notice.retain(|(b, _), _| b != board);
    core.access.join_asked.retain(|(b, _), _| b != board);
    core.access.deferred.retain(|(b, _), _| b != board);
    core.access.link_secrets.remove(board);
    core.access.link_auth_secrets.remove(board);
    core.access.password_required.remove(board);
    core.access.password_error.remove(board);
    core.access.link_url_secrets.remove(board);
    core.access.upgrade_pending.remove(board);
    core.access.peer_share2.remove(board);
    core.access.handled_expired.remove(board);
    core.access.noted_waiting.remove(board);
    let _ = core.store.remove(&waiting_path(board));
    for name in state_files(board) { let _ = core.store.remove(&name); }
    drop_peer_ticket(core, board);
    crate::keep::forget(core, board);
    touch();
}

/// Verified `Name (email)` of a device, suitable for version history labels.
pub fn person(core: &Core, board: &str, node: &str) -> Option<String> {
    cut!();
    let (name, email, _) = identity(&record(core, board)?, node)?;
    Some(display(&name, &email)).filter(|s| !s.trim().is_empty())
}

pub(crate) fn person_name(core: &Core, board: &str, node: &str) -> Option<String> {
    cut!();
    let (name, email, _) = identity(&record(core, board)?, node)?;
    Some(display_name(&name, &email)).filter(|s| !s.trim().is_empty())
}

/// "Name (email)" for a board member known by name, so a version author shows who exactly made it.
pub(crate) fn person_by_name(core: &Core, board: &str, name: &str) -> Option<String> {
    cut!();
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
    cut!();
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
        .map_or_else(|| tr("Shared board").into_owned(), |summary| summary.title)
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

pub(crate) fn is_unreachable(core: &Core, board: &str, pending: &Pending) -> bool {
    let wait = if is_nearby_link(core, board) { NEARBY_REPLY_MS } else { OWNER_REPLY_MS };
    pending.asked_at.is_none() && core.device.now_ms().saturating_sub(pending.since) >= wait
}

/// The link was copied on a device that shares on its own network only: it carries addresses there and nothing else,
/// and no online copy answers for it.
pub(crate) fn is_nearby_link(core: &Core, board: &str) -> bool {
    held_link_ticket(core, board).is_some_and(|t| t.trim().len() > 64 && crate::sync::peer_ticket_relay(t).is_none())
        && !crate::keep::opened_by_link(core, board)
}

fn display(name: &str, email: &str) -> String {
    if name.trim().is_empty() || name.eq_ignore_ascii_case(email) { email.into() }
    else if email.trim().is_empty() { name.trim().into() }
    else { format!("{} ({email})", name.trim()) }
}

pub(crate) fn allow(core: &Core, board: &str) -> Effect {
    let me = core.device.node_id();
    let now = core.device.now_ms();
    let nodes = record(core, board)
        .map(|r| active_all_nodes(&r, now).into_iter().filter(|n| *n != me).collect())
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
    cut!();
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
    cut!();
    let me = core.device.node_id();
    let now = core.device.now_ms();
    if let Some(r) = record(core, board) {
        if active_role_of(&r, &me, now).is_some() || can_join(core, board) {
            return active_member_nodes(&r, now).into_iter().filter(|n| *n != me).collect();
        }
        return Vec::new();
    }
    core.access.pending.get(board).map(|p| vec![p.owner.clone()]).unwrap_or_default()
}

fn active_member_nodes(record: &SignedAccess, now_ms: u64) -> BTreeSet<String> {
    record
        .body
        .members
        .iter()
        .filter(|m| !member_expired(m, now_ms))
        .flat_map(|m| m.nodes.iter().cloned())
        .collect()
}

fn all_nodes(record: &SignedAccess) -> BTreeSet<String> {
    record.body.members.iter().flat_map(|m| m.nodes.iter().cloned())
        .chain(record.body.guests.iter().map(|g| g.node.clone())).collect()
}

fn active_all_nodes(record: &SignedAccess, now_ms: u64) -> BTreeSet<String> {
    active_member_nodes(record, now_ms)
        .into_iter()
        .chain(
            record
                .body
                .guests
                .iter()
                .filter(|g| !guest_expired(g, now_ms))
                .map(|g| g.node.clone()),
        )
        .collect()
}

/// Screen fixtures: sign a list where this device owns `board` and `editors` (name, node) may edit.
pub(crate) fn fixture_owner(core: &mut Core, board: &str, editors: &[(&str, String)]) -> Result<()> {
    let me = core.device.node_id();
    let mut members = vec![Member {
        email: "mai@example.com".into(), name: "Mai Tran".into(), role: Role::Owner, nodes: vec![me.clone()], picture: String::new(),
        expires_ms: None, sub: String::new(),
    }];
    for (name, node) in editors {
        let email = match *name {
            "Ana Nguyen" => "ana@example.com",
            "Minh Le" => "minh@example.com",
            "Linh Vo" => "linh@example.com",
            _ => "peer@example.com",
        }.into();
        members.push(Member {
            email, name: (*name).into(), role: Role::Editor, nodes: vec![node.clone()], picture: String::new(),
            expires_ms: None, sub: String::new(),
        });
    }
    let signed = sign(core, AccessBody { board: board.into(), owner_node: me, rev: 1, members, ..Default::default() })?;
    save(core, signed)
}

/// Demo data of the Shared tab: two shared boards, three people asking and one join that waits.
pub(crate) fn fixture_shared(core: &mut Core, boards: [&str; 2]) -> Result<()> {
    fixture_owner(core, boards[0], &[("Ana Nguyen", "fixture-ana".into()), ("Minh Le", "fixture-minh".into())])?;
    fixture_owner(core, boards[1], &[])?;
    create_link(core, boards[1], Role::Viewer, false)?;
    let link = record(core, boards[1]).and_then(|r| r.body.links.first().map(|l| l.id.clone()));
    let now = core.device.now_ms();
    for (board, node, name, email, link) in [
        (boards[0], "fixture-an", "An N.", "an.n@example.com", None),
        (boards[0], "fixture-linh", "Linh P.", "linh.p@example.com", None),
        (boards[1], "fixture-guest", "", "", link),
    ] {
        let user = auth::User { sub: String::new(), email: email.into(), name: name.into(), picture: String::new() };
        core.access.requests.entry(board.into()).or_default().insert(node.into(), Request {
            node: node.into(), verified: link.is_none(), link, user,
        });
        core.access.request_meta.entry(board.into()).or_default().insert(node.into(), RequestMeta {
            requested_role: Role::Viewer, upgrade: false, at_ms: now,
        });
        save_requests(core, board);
    }
    note_waiting(core, "fixture-waiting", &crate::sync::make_link("fixture-waiting", Some("4f8a9c1b7e2d6f0a")));
    core.access.list_shared = true;
    Ok(())
}

const HISTORY_KEEP: usize = 128;

pub(crate) fn history(core: &Core, board: &str) -> Vec<SignedAccess> {
    cut!();
    core.store.read(&format!("access/{board}.log.json"))
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Spec §2.3 rule 3: when a writer loses its right, an active writer appends an empty endorsing commit on the
/// open board and comments documents, so changes made before the removal stay valid for every peer (also a new
/// joiner without `access/<board>.log.json`), while later forgeries under the old revision have no endorser.
fn endorse_after_removal(core: &mut Core, prev: &SignedAccess, next: &SignedAccess) {
    let board = next.body.board.as_str();
    if core.board_id.as_deref() != Some(board) { return; }
    let me = core.device.node_id();
    // Only the device signing the access record appends the endorsing commit (avoid N duplicate commits across writers).
    if signer_of(&next.body) != me { return; }
    let now = core.device.now_ms();
    // Active roles on both sides: a member whose access had already expired lost nothing now (no endorsement on
    // every later record change).
    let lost = |keep: fn(Role) -> bool| {
        let mut devices = prev.body.members.iter().flat_map(|m| m.nodes.iter()).chain(prev.body.guests.iter().map(|g| &g.node));
        devices.any(|node| active_role_of(prev, node, now).is_some_and(keep) && !active_role_of(next, node, now).is_some_and(keep))
    };
    let mine = active_role_of(next, &me, now);
    let tag = format!("rev:{}", next.body.rev);
    let rev = next.body.rev;
    if lost(Role::edits_board) && mine.is_some_and(Role::edits_board)
        && let Some(doc) = core.board.as_mut()
        && crate::op_sign::with_device_signing(&mut core.device, rev, || doc.endorse(&tag)).is_ok()
    {
        core.library.dirty = true;
    }
    if (lost(Role::comments) || lost(Role::edits_board)) && mine.is_some_and(Role::comments)
        && !core.comments_load_failed
        && let Some(comments) = core.comments.as_mut().filter(|c| !c.is_empty())
        && crate::op_sign::with_device_signing(&mut core.device, rev, || comments.endorse(&tag)).is_ok()
    {
        core.comments_dirty = true;
        let _ = crate::library::save_comments(core);
    }
}

fn save(core: &mut Core, record: SignedAccess) -> Result<()> {
    let board = record.body.board.clone();
    if let Some(prev) = core.access.records.get(&board).cloned() && prev.body.rev < record.body.rev {
        endorse_after_removal(core, &prev, &record);
    }
    let mut log = history(core, &board);
    log.retain(|r| r.body.rev < record.body.rev);
    log.push(record.clone());
    if log.len() > HISTORY_KEEP { log.drain(..log.len() - HISTORY_KEEP); }
    core.store.write(&format!("access/{board}.json"), &serde_json::to_vec(&record)?)?;
    core.store.write(&format!("access/{board}.log.json"), &serde_json::to_vec(&log)?)?;
    let me = core.device.node_id();
    let given = core.access.records.get(&board).is_some_and(|prev| is_owner(prev, &me)) && !is_owner(&record, &me);
    let owner = owner_of(&record.body).map(|m| display_name(&m.name, &m.email));
    core.access.records.insert(board.clone(), record);
    touch();
    if given && let Some(name) = owner {
        let title = board_title(core, &board);
        crate::panels::toasts::push_notice(core, trf("{name} owns {board} now", &[("name", &name), ("board", &title)]), "");
    }
    Ok(())
}

fn pin_owner(core: &mut Core, board: &str, owner: &str) -> Result<()> {
    let pin = OwnerPin { board: board.into(), owner_node: owner.into(), signature: core.device.sign(&pin_bytes(board, owner)) };
    ensure!(valid_pin(core, &pin, board), "Device signing failed");
    core.store.write(&format!("access/{board}.pin.json"), &serde_json::to_vec(&pin)?)?;
    core.access.pins.insert(board.into(), pin);
    touch();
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
    let now = core.device.now_ms();
    if let Some(current) = record(core, board) {
        ensure!(active_role_of(&current, &me, now).is_some() || can_join(core, board), "{}",
            tr("Access removed"));
        if can_manage_at(&current, &me, now) {
            load_requests(core, board);
        }
    } else {
        // A guest that reached the board through the keeper has no record yet: it never becomes an owner.
        ensure!(join_link(core, board).is_none() && !crate::keep::holds(core, board), "{}",
            tr("Ask the board owner for a new link."));
        let user = core.auth.user.as_ref().context(tr("Sign in with Google to share or join boards."))?;
        ensure!(confirmed(core), "{}", tr("Confirm your Google account"));
        let owner = Member {
            email: user.email.trim().to_lowercase(), name: user.name.clone(), role: Role::Owner,
            nodes: vec![me.clone()], picture: clean_picture(&user.picture),
            expires_ms: None, sub: String::new(),
        };
        let entry = account_public(core, board);
        let recovery = entry.iter().cloned().collect();
        let signed = sign(core, AccessBody { board: board.into(), owner_node: me, rev: 1, members: vec![owner], recovery, ..Default::default() })?;
        save(core, signed)?;
        if let Some(entry) = entry { crate::devsync::remember_entry(core, board, &entry); }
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
    drop_stale_token(core);
    let Some(pending) = core.access.pending.get(board) else { return Vec::new() };
    let message = if let Some((key_board, secret)) = &core.access.recovery_key && key_board == board {
        let (key, signature) = recovery_proof(secret, board, &core.device.node_id());
        Message::Recover { key, signature, since: None }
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
        return need_sign_in(core, board);
    };
    let now = core.device.now_ms();
    let pending = core.access.pending.get_mut(board).expect("pending join");
    pending.retried = pending.asked_at.is_some();
    pending.asked_at.get_or_insert(now);
    vec![send(board, node, &message)]
}

/// Forget a Google token that expired (or is about to): the board owner would refuse it.
pub(crate) fn drop_stale_token(core: &mut Core) {
    #[derive(Deserialize)]
    struct Expiry { exp: i64 }
    let expiry = core.access.token.as_deref().and_then(|token| token.split('.').nth(1))
        .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
        .and_then(|body| serde_json::from_slice::<Expiry>(&body).ok());
    if expiry.is_some_and(|e| e.exp <= (core.device.now_ms() / 1000) as i64 + TOKEN_MARGIN_SECS) {
        core.access.token = None;
    }
}

/// Whether `board` (the one the Share dialog is about) waits for this person to sign in with Google.
pub(crate) fn join_needs_sign_in(core: &Core, board: Option<&str>) -> bool {
    if core.access.token.is_some() { return false; }
    board.is_some_and(|b| waits_for_sign_in(core, b))
        || (core.access.resume_link.is_some()
            && (core.auth.user.is_none() || board.is_none_or(|b| !has_device_access(core, b))))
}

fn waits_for_sign_in(core: &Core, board: &str) -> bool {
    core.access.sign_in.contains_key(board) && core.access.pending.contains_key(board)
}

/// Whether any join goes on once this person signed in.
pub(crate) fn joins_wait_for_sign_in(core: &Core) -> bool {
    core.access.sign_in.keys().any(|board| core.access.pending.contains_key(board))
}

/// The join of `board` needs a fresh Google sign-in. It stays pending, quietly: the open join card offers the sign-in,
/// a join in the background says it once in a toast, and [`continue_joins`] goes on with all of them.
fn need_sign_in(core: &mut Core, board: &str) -> Vec<Effect> {
    core.access.token = None;
    if let Some(pending) = core.access.pending.get_mut(board) {
        pending.asked_at = None;
        pending.retried = false;
    }
    let known = core.access.sign_in.insert(board.to_owned(), true).is_some();
    if core.board_id.as_deref() != Some(board) && !known {
        ask_sign_in_later(core);
    }
    vec![Effect::View]
}

/// The toast of a join in the background that needs a sign-in; its Retry signs in.
pub(crate) fn ask_sign_in_later(core: &mut Core) {
    core.auth.error = tr("Sign in again").into_owned();
    core.auth.error_dismissed = false;
    core.auth.retry = Some(auth::RetryAction::Joins);
}

/// Go on with every join that waited for the sign-in: ask the owners who are connected, the others once they are.
pub(crate) fn continue_joins(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let mut effects = Vec::new();
    for (board, connected) in std::mem::take(&mut core.access.sign_in) {
        let Some(pending) = core.access.pending.get_mut(&board) else { continue };
        pending.since = now;
        let owner = pending.owner.clone();
        if connected { effects.extend(request_join(core, &board, &owner)); }
    }
    effects
}

pub(crate) fn peer_seen(core: &mut Core, board: &str, node: &str) -> Vec<Effect> {
    cut!();
    if let Some(pending) = core.access.pending.get(board) {
        if pending.owner != node || pending.asked_at.is_some()
            || core.access.password_required.contains_key(board)
        {
            return Vec::new();
        }
        return request_join(core, board, node);
    } else if let Some(current) = record(core, board) {
        let now = core.device.now_ms();
        let share2 = peer_has_share2(core, board, node);
        if can_join(core, board) { return ask_newer(core, board, node, &current); }
        if active_role_of(&current, node, now).is_some() {
            if !current.body.uses_v2() || share2 {
                return vec![send(board, node, &Message::Record(current))];
            }
            return Vec::new();
        }
        let notice_rec = if role_of(&current, node).is_some() {
            Some(current)
        } else {
            removal_record(core, board, node, &current)
        };
        if let Some(removed) = notice_rec
            && (!removed.body.uses_v2() || share2)
        {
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
    cut!();
    if core.access.pending.get(board).is_some_and(|p| p.owner == node)
        && let Some(connected) = core.access.sign_in.get_mut(board)
    {
        *connected = false;
    }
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
    cut!();
    let mut effects = adopt_saved(core);
    effects.extend(show_share_next(core));
    effects.extend(take_answers(core));
    say_waiting(core);
    let now = core.device.now_ms();
    let retries: Vec<_> = core.access.pending.iter()
        .filter(|(board, p)| !core.access.password_required.contains_key(*board)
            && !p.approval_confirmed && !p.retried
            && p.asked_at.is_some_and(|at| now.saturating_sub(at) >= JOIN_RETRY_MS))
        .map(|(board, p)| (board.clone(), p.owner.clone()))
        .collect();
    for (board, owner) in retries {
        effects.extend(request_join(core, &board, &owner));
    }
    // Check active boards for newly crossed per-person `expires_ms`.
    let mut boards: BTreeSet<String> = core.sync.sessions.keys().cloned().collect();
    if let Some(board) = core.board_id.clone() {
        boards.insert(board);
    }
    let me = core.device.node_id();
    for board in boards {
        let Some(rec) = record(core, &board) else { continue };
        if !me.is_empty() && role_of(&rec, &me).is_some() && active_role_of(&rec, &me, now).is_none() {
            let had_unsent = !core.caps.library
                && (crate::sync::unconfirmed_local_changes_for(core, &board)
                    || crate::sync::unsent_changes_for(core, &board));
            let message = "Your access to this board has expired.".to_owned();
            effects.extend(end_local_access(core, &board, "Access expired", message, had_unsent));
            effects.push(Effect::View);
            continue;
        }
        let expired_now: BTreeSet<String> = rec
            .body
            .members
            .iter()
            .filter(|m| member_expired(m, now))
            .flat_map(|m| m.nodes.iter().cloned())
            .chain(
                rec.body
                    .guests
                    .iter()
                    .filter(|g| guest_expired(g, now))
                    .map(|g| g.node.clone()),
            )
            .collect();
        let newly_expired = {
            let handled = core.access.handled_expired.entry(board.clone()).or_default();
            let has_new = expired_now.iter().any(|n| !handled.contains(n));
            *handled = expired_now;
            has_new
        };
        if newly_expired {
            effects.push(allow(core, &board));
            effects.extend(crate::sync::prune_unwritable_live(core, &board));
            effects.extend(crate::keep::reconcile(core, &board));
            effects.push(Effect::View);
        }
    }
    effects
}

pub(crate) fn waiting_text(core: &Core, board: &str) -> Option<String> {
    cut!();
    let asked = core.access.password_required.contains_key(board) || core.access.notice.contains_key(board);
    // Open through the keeper: the status note shows the quiet line instead (spec section 12).
    if !asked && crate::keep::link_role(core, board).is_some() { return None; }
    (asked || core.access.pending.contains_key(board) || crate::keep::link_refused(core, board))
        .then(|| crate::panels::share::guest_state(core, board).heading)
}

pub(crate) fn queue_board_avatars(core: &mut Core, board: &str, effects: &mut Vec<Effect>) {
    cut!();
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
    let me = core.device.node_id();
    let now = core.device.now_ms();
    ensure!(can_manage_at(current, &me, now), "{}", tr("Only owners and managers can change access."));
    body.rev = current.body.rev.checked_add(1).context("Access revision overflow")?;
    // Keep v1 byte compatibility (`at_ms = None`, empty `Member.sub`) while no v2 feature is used
    // and not all connected peers are confirmed `CAP_SHARE2`.
    body.at_ms = None;
    let use_v2 = body.has_v2_features() || all_peers_share2(core, &body.board);
    if use_v2 {
        body.at_ms = Some(now);
        if let Some(user) = core.auth.user.as_ref()
            && !user.sub.is_empty()
            && let Some(member) = body.members.iter_mut().find(|m| m.email.eq_ignore_ascii_case(&user.email) && m.nodes.contains(&me))
            && member.sub.is_empty()
            && (is_owner(current, &me) || !matches!(member.role, Role::Owner | Role::Manager))
        {
            member.sub = user.sub.clone();
        }
    }
    let signed = sign(core, body)?;
    verify_next_at(current, &signed, now)?;
    let board = signed.body.board.clone();
    let mut effects = Vec::new();
    if crate::linked_images::native_supported(core)
        && !crate::linked_images::is_shared(core, &board)
        && (signed.body.members.len() != 1 || !signed.body.links.is_empty()
            || !signed.body.guests.is_empty() || !signed.body.domains.is_empty()
            || !signed.body.pending_owner.is_empty())
    {
        let guest_link_added = signed.body.links.len() > current.body.links.len();
        let ids = if core.board_id.as_deref() == Some(board.as_str()) {
            core.board.as_ref().context(tr("No board is open."))?.items().into_iter()
                .filter(|node| crate::linked_images::carry::active_link(node).is_some())
                .map(|node| node.id.clone()).collect::<Vec<_>>()
        } else {
            let bytes = core.store.read(&format!("boards/{board}/doc.loro")).context(tr("Board not found on device"))?;
            let doc = ref_editor::Editor::from_snapshot(&bytes)?.view()?;
            ensure!(!doc.items.iter().any(|node| crate::linked_images::carry::active_link(node).is_some()),
                "{}", tr("Open a library board before sharing it."));
            Vec::new()
        };
        if !ids.is_empty() {
            // New guest links must finish their worker before entering publication.
            if guest_link_added {
                let names = ids.iter().filter_map(|id| {
                    let node = core.board.as_ref()?.get(id)?;
                    let link = crate::linked_images::carry::active_link(node)?;
                    Some(crate::linked_images::carry::original_source(core, &board, node, link).name)
                }).collect::<Vec<_>>().join(", ");
                anyhow::bail!("{}", crate::linked_images::trf_dyn(
                    crate::linked_images::text::SHARE_REFUSED, &[("names", &names)],
                ));
            }
            let embed = crate::linked_images::embed_items(core, &ids).map_err(|error| anyhow::anyhow!(
                crate::linked_images::trf_dyn(crate::linked_images::text::SHARE_REFUSED, &[("names", &error.to_string())])
            ))?;
            effects.extend(embed);
            crate::linked_images::carry::save_before_sharing(core, &board)?;
        } else if guest_link_added && core.board_id.as_deref() == Some(board.as_str()) && core.library.dirty {
            // An earlier worker may have embedded the items before a failed save.
            crate::linked_images::carry::save_before_sharing(core, &board)?;
        }
    }
    save(core, signed.clone())?;
    effects.extend(broadcast(core, current, signed));
    // An endorsing commit made by `save` goes out now, after `Allow` (never to the one who lost access).
    effects.extend(crate::sync::send_unsent(core, &board));
    queue_board_avatars(core, &board, &mut effects);
    // A kept board's keep record follows the access record (spec 6.5).
    effects.extend(crate::keep::reconcile(core, &board));
    Ok(effects)
}

fn broadcast(core: &mut Core, current: &SignedAccess, signed: SignedAccess) -> Vec<Effect> {
    let now = core.device.now_ms();
    let board = signed.body.board.clone();
    let needs_share2 = signed.body.uses_v2();
    let mut effects: Vec<_> = all_nodes(current).union(&all_nodes(&signed))
        .filter(|n| **n != core.device.node_id())
        .filter(|n| !needs_share2 || peer_has_share2(core, &board, n))
        .map(|n| send(&board, n, &Message::Record(signed.clone()))).collect();
    effects.push(allow(core, &board));
    effects.extend(crate::sync::prune_unwritable_live(core, &board));
    // Member devices added, removed, or expired: rejoin with the new list (the transport replaces its ticket peers with it).
    if active_member_nodes(&signed, now) != active_member_nodes(current, now) {
        effects.extend(crate::sync::refresh_join(core, &board));
    }
    effects.push(Effect::View);
    effects
}

/// The current record when this device may change access (owner devices and active managers).
fn owner_record(core: &Core, board: &str) -> Result<SignedAccess> {
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    ensure!(
        can_manage_at(&current, &core.device.node_id(), core.device.now_ms()),
        "{}",
        tr("Only owners and managers can change access.")
    );
    Ok(current)
}

/// Invite an account by Google email, without admitting any unverified device.
pub fn invite(core: &mut Core, board: &str, email: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("One owner per board"));
    let email = email.trim().to_lowercase();
    ensure!(email.len() <= 254 && !email.contains(char::is_whitespace)
        && email.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.')),
        "{}", tr("Enter a valid email address."));
    let current = owner_record(core, board)?;
    ensure!(current.body.members.iter().all(|m| m.email != email), "{}", tr("Access already granted"));
    let mut body = current.body.clone();
    body.members.push(Member {
        email, name: String::new(), role, nodes: vec![], picture: String::new(),
        expires_ms: None, sub: String::new(),
    });
    publish(core, &current, body)
}

/// Change an existing non-owner account's permission.
pub fn set_role(core: &mut Core, board: &str, email: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("One owner per board"));
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let member = body.members.iter_mut().find(|m| m.email == email.trim().to_lowercase())
        .context(tr("No access"))?;
    ensure!(member.role != Role::Owner, "{}", tr("Owner access is required."));
    member.role = role;
    publish(core, &current, body)
}

/// Set or clear an expiry timestamp (`expires_ms`) on an existing non-owner member.
pub fn set_member_expiry(core: &mut Core, board: &str, email: &str, expires_ms: Option<u64>) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let member = body.members.iter_mut().find(|m| m.email == email.trim().to_lowercase())
        .context(tr("No access"))?;
    ensure!(member.role != Role::Owner, "The owner's access cannot expire.");
    member.expires_ms = expires_ms;
    publish(core, &current, body)
}

/// Set or clear an expiry timestamp (`expires_ms`) on an admitted guest device.
pub fn set_guest_expiry(core: &mut Core, board: &str, node: &str, expires_ms: Option<u64>) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let guest = body.guests.iter_mut().find(|g| g.node == node)
        .context(tr("No access"))?;
    guest.expires_ms = expires_ms;
    publish(core, &current, body)
}

/// Add, update, or remove (`role = None`) a Google Workspace organisation (`hd`) rule.
pub fn set_domain_role(core: &mut Core, board: &str, domain: &str, role: Option<Role>) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let domain = valid_workspace_domain(domain)
        .context(tr("Enter a valid Google Workspace domain."))?;
    let mut body = current.body.clone();
    match role {
        Some(role) => {
            ensure!(
                matches!(role, Role::Viewer | Role::Commenter | Role::Editor),
                "Domain access can only view, comment, or edit."
            );
            if let Some(existing) = body.domains.iter_mut().find(|d| d.domain == domain) {
                existing.role = role;
            } else {
                body.domains.push(DomainRule { domain, role });
            }
        }
        None => {
            let before = body.domains.len();
            body.domains.retain(|d| d.domain != domain);
            if body.domains.len() == before {
                return Ok(vec![Effect::View]);
            }
        }
    }
    publish(core, &current, body)
}

/// Remove an account and all its devices; the signing owner cannot be removed.
pub fn remove(core: &mut Core, board: &str, email: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let index = body.members.iter().position(|m| m.email == email.trim().to_lowercase())
        .context(tr("No access"))?;
    ensure!(body.members[index].role != Role::Owner, "{}", tr("The owner cannot be removed."));
    body.members.remove(index);
    publish(core, &current, body)
}

fn requests_path(board: &str) -> String { format!("access/{board}.requests.json") }

fn save_requests(core: &Core, board: &str) {
    touch();
    let Some(reqs) = core.access.requests.get(board) else {
        let _ = core.store.remove(&requests_path(board));
        return;
    };
    if reqs.is_empty() {
        let _ = core.store.remove(&requests_path(board));
        return;
    }
    let meta_map = core.access.request_meta.get(board);
    let now = core.device.now_ms();
    let mut list: Vec<PersistedRequest> = reqs
        .values()
        .map(|r| {
            let meta = meta_map.and_then(|m| m.get(&r.node));
            let requested_role = meta
                .map(|m| m.requested_role)
                .or_else(|| core.access.request_roles.get(&role_key(board, &r.node)).copied())
                .unwrap_or(Role::Viewer);
            PersistedRequest {
                node: r.node.clone(),
                user: r.user.clone(),
                link: r.link.clone(),
                verified: r.verified,
                requested_role,
                upgrade: meta.is_some_and(|m| m.upgrade),
                at_ms: meta.map_or(now, |m| m.at_ms),
            }
        })
        .collect();
    list.sort_by_key(|r| r.at_ms);
    if list.len() > MAX_REQUESTS {
        list.drain(..list.len() - MAX_REQUESTS);
    }
    if let Ok(bytes) = serde_json::to_vec(&list) {
        let _ = core.store.write(&requests_path(board), &bytes);
    }
}

/// Load persisted pending join/upgrade requests for `board` (once), then prune the queue: the 30-day
/// deadline and stale upgrades are enforced on every call, not only on the first load.
/// The role picked for one request: the same device may ask for several boards.
pub(crate) fn role_key(board: &str, node: &str) -> String { format!("{board}/{node}") }

pub(crate) fn load_requests(core: &mut Core, board: &str) {
    cut!();
    if !crate::sync::valid_board_id(board) {
        return;
    }
    if !core.access.requests_loaded.contains(board) {
        core.access.requests_loaded.insert(board.into());
        if let Some(bytes) = core.store.read(&requests_path(board))
            && let Ok(mut list) = serde_json::from_slice::<Vec<PersistedRequest>>(&bytes)
        {
            list.sort_by_key(|r| r.at_ms);
            if list.len() > MAX_REQUESTS {
                list.drain(..list.len() - MAX_REQUESTS);
            }
            let reqs = core.access.requests.entry(board.into()).or_default();
            let metas = core.access.request_meta.entry(board.into()).or_default();
            for item in list {
                if reqs.len() >= MAX_REQUESTS && !reqs.contains_key(&item.node) {
                    break;
                }
                // A plain request names no role; the dialog's default applies, as when it arrived.
                if item.upgrade || item.link.is_some() {
                    core.access.request_roles.entry(role_key(board, &item.node)).or_insert(item.requested_role);
                }
                metas.entry(item.node.clone()).or_insert(RequestMeta {
                    requested_role: item.requested_role,
                    upgrade: item.upgrade,
                    at_ms: item.at_ms,
                });
                reqs.entry(item.node.clone()).or_insert(Request {
                    node: item.node,
                    user: item.user,
                    link: item.link,
                    verified: item.verified,
                });
            }
        }
    }
    prune_requests(core, board);
}

/// Whether a queued request, `(asked at, upgrade, wanted role)`, no longer waits for an answer.
fn stale_request(current: Option<&SignedAccess>, node: &str, meta: Option<(u64, bool, Role)>, now: u64) -> bool {
    if meta.is_some_and(|(at, ..)| at > 0 && now.saturating_sub(at) >= REQUEST_TTL_MS) {
        return true;
    }
    let Some(record) = current else { return false };
    let active = active_role_of(record, node, now);
    match meta {
        Some((_, true, wanted)) => active.is_none_or(|role| role_rank(role) >= role_rank(wanted)),
        _ => active.is_some(),
    }
}

/// Drop expired and no-longer-applicable requests from a running `Core` and persist the removal, so
/// a stale request can neither hold one of the 50 slots nor still be approved.
pub(crate) fn prune_requests(core: &mut Core, board: &str) {
    cut!();
    let now = core.device.now_ms();
    let current = record(core, board);
    let Some(reqs) = core.access.requests.get(board) else { return };
    let metas = core.access.request_meta.get(board);
    let stale: Vec<String> = reqs
        .values()
        .filter(|r| {
            let meta = metas.and_then(|m| m.get(&r.node))
                .map(|m| (m.at_ms, m.upgrade, m.requested_role));
            stale_request(current.as_ref(), &r.node, meta, now)
        })
        .map(|r| r.node.clone())
        .collect();
    if stale.is_empty() {
        return;
    }
    if let Some(reqs) = core.access.requests.get_mut(board) {
        for node in &stale {
            reqs.remove(node);
        }
    }
    if let Some(metas) = core.access.request_meta.get_mut(board) {
        for node in &stale {
            metas.remove(node);
        }
    }
    for node in &stale {
        core.access.request_roles.remove(node);
    }
    if core.access.requests.get(board).is_none_or(BTreeMap::is_empty) {
        core.access.dismissed_alert.remove(board);
    }
    save_requests(core, board);
}

/// Whether `node`'s pending request on `board` is a role-upgrade request.
#[allow(dead_code)]
pub(crate) fn is_upgrade_request(core: &Core, board: &str, node: &str) -> bool {
    core.access
        .request_meta
        .get(board)
        .and_then(|m| m.get(node))
        .is_some_and(|meta| meta.upgrade)
}

/// Admit a verified pending device with the selected permission, or upgrade an existing person in place.
pub fn approve(core: &mut Core, board: &str, node: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(role != Role::Owner, "{}", tr("One owner per board"));
    let current = owner_record(core, board)?;
    load_requests(core, board);
    let request = core.access.requests.get(board).and_then(|r| r.get(node)).cloned()
        .context(tr("That request is no longer waiting."))?;
    let meta = core.access.request_meta.get(board).and_then(|m| m.get(node)).cloned();
    let is_upgrade = meta.as_ref().is_some_and(|m| m.upgrade);
    ensure!(
        request.link.is_none() || matches!(role, Role::Editor | Role::Commenter | Role::Viewer),
        "{}",
        tr("Guests can only view or edit.")
    );
    let now = core.device.now_ms();
    let mut body = current.body.clone();
    let wants_sub = body.has_v2_features() || role == Role::Commenter || all_peers_share2(core, board);
    if is_upgrade {
        if let Some(member) = body.members.iter_mut().find(|m| {
            m.nodes.iter().any(|n| n == node) || member_identity_matches(m, &request.user)
        }) {
            ensure!(member.role != Role::Owner, "{}", tr("Owner access is required."));
            member.role = role;
            if member_expired(member, now) {
                member.expires_ms = None;
            }
            if wants_sub && member.sub.is_empty() && !request.user.sub.is_empty() {
                member.sub = request.user.sub.clone();
            }
        } else if let Some(guest) = body.guests.iter_mut().find(|g| g.node == node) {
            ensure!(
                matches!(role, Role::Editor | Role::Commenter | Role::Viewer),
                "{}",
                tr("Guests can only view or edit.")
            );
            guest.role = role;
            if guest_expired(guest, now) {
                guest.expires_ms = None;
            }
        } else {
            anyhow::bail!("{}", tr("No access"));
        }
    } else {
        if let Some(link) = &request.link
            && let Some(entry) = body.links.iter_mut().find(|l| &l.id == link)
        {
            entry.uses = entry.uses.saturating_add(1);
        }
        if request.link.is_some() && !request.verified {
            body.guests.retain(|g| g.node != node);
            body.guests.push(Guest {
                node: node.into(),
                name: request.user.name,
                role,
                link: request.link.unwrap_or_default(),
                expires_ms: None,
            });
        } else if let Some(index) = body.members.iter().position(|m| m.email == request.user.email) {
            ensure!(
                !member_subject_conflicts(&body.members[index], &request.user),
                "That email already belongs to a different Google account. Remove that person first."
            );
            let member = &mut body.members[index];
            if !member.nodes.iter().any(|n| n == node) { member.nodes.push(node.into()); }
            member.name = request.user.name;
            member.picture = request.user.picture;
            if member_expired(member, now) {
                member.role = role;
                member.expires_ms = None;
            }
            if wants_sub && member.sub.is_empty() && !request.user.sub.is_empty() {
                member.sub = request.user.sub.clone();
            }
        } else {
            body.members.push(Member {
                email: request.user.email,
                name: request.user.name,
                picture: request.user.picture,
                role,
                nodes: vec![node.into()],
                expires_ms: None,
                sub: if wants_sub { request.user.sub } else { String::new() },
            });
        }
    }
    let effects = publish(core, &current, body)?;
    if let Some(requests) = core.access.requests.get_mut(board) {
        requests.remove(node);
        if requests.is_empty() { core.access.dismissed_alert.remove(board); }
    }
    if let Some(metas) = core.access.request_meta.get_mut(board) {
        metas.remove(node);
    }
    core.access.request_roles.remove(node);
    save_requests(core, board);
    Ok(effects)
}

/// Decline a pending device without changing the member list.
pub fn deny(core: &mut Core, board: &str, node: &str) -> Result<Vec<Effect>> {
    owner_record(core, board)?;
    load_requests(core, board);
    let request = core.access.requests.get_mut(board).and_then(|r| r.remove(node));
    ensure!(request.is_some(), "{}", tr("That request is no longer waiting."));
    let meta = core.access.request_meta.get_mut(board).and_then(|m| m.remove(node));
    core.access.request_roles.remove(node);
    if core.access.requests.get(board).is_none_or(BTreeMap::is_empty) {
        core.access.dismissed_alert.remove(board);
    }
    save_requests(core, board);
    let msg = if meta.is_some_and(|m| m.upgrade) {
        send(board, node, &Message::UpgradeDenied {
            reason: "The owner declined your request for edit access.".to_owned(),
        })
    } else {
        send(board, node, &Message::Denied {
            reason: tr("Request declined").into_owned(),
            sign_in: false,
        })
    };
    Ok(vec![msg, Effect::View])
}

/// Ask online owners/managers to upgrade this device's current Viewer/Commenter role without losing access.
pub fn request_upgrade(core: &mut Core, board: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(
        matches!(role, Role::Commenter | Role::Editor),
        "You can only request comment or edit access."
    );
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    let me = core.device.node_id();
    let now = core.device.now_ms();
    let my_role = active_role_of(&current, &me, now)
        .context(tr("Access removed"))?;
    ensure!(role_rank(role) > role_rank(my_role), "You already have this level of access.");
    let msg = Message::RequestUpgrade {
        role,
        token: core.access.token.clone(),
    };
    let mut effects: Vec<Effect> = signers(&current.body)
        .into_iter()
        .filter(|n| n != &me)
        .map(|n| send(board, &n, &msg))
        .collect();
    core.access.upgrade_pending.insert(board.into(), role);
    effects.push(Effect::View);
    Ok(effects)
}

/// Ask the board's signers for a link this device may pass on.
pub(crate) fn ask_invite(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    let me = core.device.node_id();
    let mut effects: Vec<Effect> = signers(&current.body)
        .into_iter()
        .filter(|n| n != &me)
        .map(|n| send(board, &n, &Message::AskInvite))
        .collect();
    core.access.invite_asked.insert(board.into());
    effects.push(Effect::View);
    Ok(effects)
}

/// A signer sends `node` a link to pass on.
pub(crate) fn send_invite_link(board: &str, node: &str, url: &str) -> Vec<Effect> {
    cut!();
    vec![send(board, node, &Message::InviteLink { url: url.to_owned() })]
}

/// Forget one member's ask (answered or dismissed).
pub(crate) fn drop_invite_ask(core: &mut Core, board: &str, node: &str) {
    cut!();
    if let Some(asks) = core.access.invite_asks.get_mut(board) {
        asks.remove(node);
        if asks.is_empty() { core.access.invite_asks.remove(board); }
    }
}

fn handle_request_upgrade(
    core: &mut Core,
    board: &str,
    node: &str,
    current: &SignedAccess,
    role: Role,
    token: Option<String>,
    can_defer: bool,
) -> Result<Vec<Effect>> {
    if !matches!(role, Role::Commenter | Role::Editor) {
        return Ok(vec![send(board, node, &Message::UpgradeDenied {
            reason: "That role cannot be requested.".to_owned(),
        })]);
    }
    let now = core.device.now_ms();
    let Some(cur_role) = active_role_of(current, node, now) else {
        return Ok(vec![]);
    };
    if role_rank(cur_role) >= role_rank(role) {
        if !current.body.uses_v2() || peer_has_share2(core, board, node) {
            return Ok(vec![send(board, node, &Message::Record(current.clone()))]);
        }
        return Ok(vec![]);
    }
    let verified_id = match token {
        Some(t) => match verify_peer_identity(core, &t, node) {
            Ok(id) => Some(id),
            Err(error) if can_defer && error.to_string() == "Unknown Google signing key" => {
                let key = (board.to_string(), node.to_string());
                if core.access.deferred.len() < MAX_REQUESTS || core.access.deferred.contains_key(&key) {
                    core.access.deferred.insert(key, DeferredAuth::RequestUpgrade { role, token: t });
                }
                return Ok(fetch_certs(core));
            }
            Err(_) => None,
        },
        None => None,
    };
    // If a verified Workspace `hd` matches a domain rule granting at least `role`, auto-upgrade.
    if let Some(ref id) = verified_id
        && let Some(d_role) = domain_role(&current.body, id.hd.as_deref())
        && role_rank(d_role) > role_rank(cur_role)
    {
        let mut body = current.body.clone();
        let target_role = best_role(cur_role, d_role);
        let wants_sub = body.has_v2_features() || target_role == Role::Commenter || all_peers_share2(core, board);
        // Find this device's member record, or any record already holding the token's email: a
        // guest whose email belongs to someone else must not get a second member with that email.
        let index = body
            .members
            .iter()
            .position(|m| m.nodes.iter().any(|n| n == node) || m.email == id.user.email);
        // A record of another Google account (or of another device's unbound v1 account) is not
        // upgraded from this token: the owner decides.
        let same_account = index.is_none_or(|i| {
            let member = &body.members[i];
            if member.nodes.iter().any(|n| n == node) {
                member.email == id.user.email && !member_subject_conflicts(member, &id.user)
            } else {
                member_identity_matches(member, &id.user)
            }
        });
        if same_account {
            if let Some(index) = index {
                let member = &mut body.members[index];
                if !member.nodes.iter().any(|n| n == node) { member.nodes.push(node.into()); }
                member.role = best_role(member.role, target_role);
                member.name = id.user.name.clone();
                member.picture = id.user.picture.clone();
                member.expires_ms = None;
                if wants_sub && !id.user.sub.is_empty() {
                    member.sub = id.user.sub.clone();
                }
            } else {
                body.guests.retain(|g| g.node != node);
                body.members.push(Member {
                    email: id.user.email.clone(),
                    name: id.user.name.clone(),
                    role: target_role,
                    nodes: vec![node.into()],
                    picture: id.user.picture.clone(),
                    expires_ms: None,
                    sub: if wants_sub { id.user.sub.clone() } else { String::new() },
                });
            }
            return publish(core, current, body);
        }
    }

    load_requests(core, board);
    let (user, link, verified) = if let Some(member) = current.body.members.iter().find(|m| m.nodes.iter().any(|n| n == node)) {
        let mut u = auth::User {
            sub: member.sub.clone(),
            email: member.email.clone(),
            name: member.name.clone(),
            picture: member.picture.clone(),
        };
        if let Some(id) = verified_id {
            if u.sub.is_empty() { u.sub = id.user.sub; }
            if !id.user.name.is_empty() { u.name = id.user.name; }
            if !id.user.picture.is_empty() { u.picture = id.user.picture; }
        }
        (u, None, true)
    } else if let Some(guest) = current.body.guests.iter().find(|g| g.node == node) {
        match verified_id {
            Some(id) => (id.user, Some(guest.link.clone()), true),
            None => (auth::User { name: guest.name.clone(), ..Default::default() }, Some(guest.link.clone()), false),
        }
    } else {
        return Ok(vec![]);
    };
    let mut effects = vec![Effect::View];
    let pic = user.picture.clone();
    let requests = core.access.requests.entry(board.into()).or_default();
    if requests.len() < MAX_REQUESTS || requests.contains_key(node) {
        requests.insert(node.into(), Request { node: node.into(), user, link, verified });
        core.access.request_meta.entry(board.into()).or_default().insert(
            node.into(),
            RequestMeta { requested_role: role, upgrade: true, at_ms: now },
        );
        core.access.request_roles.insert(role_key(board, node), role);
        core.access.dismissed_alert.remove(board);
        core.queue_avatar_fetch(&pic, &mut effects);
        save_requests(core, board);
        effects.push(send(board, node, &Message::AwaitingApproval { link: None }));
    }
    Ok(effects)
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
                Ok(id) => accept_request(core, board, node, id, &current, approval_status),
                Err(error) => {
                    if error.to_string() == "Unknown Google signing key" {
                        if core.access.deferred.len() < MAX_REQUESTS || core.access.deferred.contains_key(&key) {
                            core.access.deferred.insert(key, DeferredAuth::Request { token, approval_status });
                        }
                        Ok(fetch_certs(core))
                    } else {
                        Ok(vec![send(board, node, &Message::Denied {
                            reason: tr("Google could not confirm your account. \
                                Sign in again, then reopen the invite link.").into_owned(),
                            sign_in: true,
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
            let now = core.device.now_ms();
            let max_rev = if active_role_of(&current, node, now).is_some() || role_of(&current, node).is_some() {
                current.body.rev
            } else if let Some(removed) = removal_record(core, board, node, &current) {
                removed.body.rev
            } else {
                return Ok(vec![]);
            };
            let share2 = peer_has_share2(core, board, node);
            let list: Vec<_> = history(core, board).into_iter()
                .filter(|r| r.body.rev > since && r.body.rev <= max_rev)
                .take_while(|r| !r.body.uses_v2() || share2)
                .collect();
            Ok(vec![send(board, node, &Message::History(list))])
        }
        Message::LinkJoin { link, secret, name, token, approval_status } => {
            let current = owner_record(core, board)?;
            if rate_limited(core, board, node) { return Ok(vec![]); }
            link_join(core, board, node, &current, &link, &secret, &name, token, approval_status, true)
        }
        Message::AwaitingApproval { link } => {
            if let Some(pending) = core.access.pending.get_mut(board)
                && pending.owner == node && pending.asked_at.is_some()
                && pending.grant.as_ref().map(|(id, _)| id) == link.as_ref()
            {
                pending.approval_confirmed = true;
                return Ok(vec![Effect::View]);
            }
            if link.is_none()
                && core.access.upgrade_pending.contains_key(board)
                && record(core, board).is_some_and(|r| can_manage(&r, node))
            {
                return Ok(vec![Effect::View]);
            }
            Ok(vec![])
        }
        Message::PasswordRequired { link } => {
            if let Some(pending) = core.access.pending.get_mut(board)
                && pending.owner == node
                && pending.grant.as_ref().is_some_and(|(id, _)| id == &link)
            {
                pending.asked_at = None;
                pending.approval_confirmed = false;
                pending.retried = false;
                if core.access.link_url_secrets.contains_key(board) {
                    core.access.password_error.insert(board.into(), "Wrong password. Try again.".to_owned());
                } else {
                    core.access.password_error.remove(board);
                }
                core.access.password_required.insert(board.into(), link);
                return Ok(vec![Effect::View]);
            }
            Ok(vec![])
        }
        Message::RequestUpgrade { role, token } => {
            let current = owner_record(core, board)?;
            if rate_limited(core, board, node) { return Ok(vec![]); }
            handle_request_upgrade(core, board, node, &current, role, token, true)
        }
        Message::AskInvite => {
            let Some(current) = record(core, board) else { return Ok(vec![]) };
            let now = core.device.now_ms();
            if !can_manage_at(&current, &core.device.node_id(), now) || active_role_of(&current, node, now).is_none() {
                return Ok(vec![]);
            }
            if rate_limited(core, board, node) { return Ok(vec![]); }
            let asks = core.access.invite_asks.entry(board.into()).or_default();
            if asks.len() < MAX_REQUESTS { asks.insert(node.into()); }
            Ok(vec![Effect::View])
        }
        Message::InviteLink { url } => {
            // Only a signer of this board may hand out its links, and only one of this board.
            if !record(core, board).is_some_and(|r| can_manage(&r, node))
                || !url.starts_with(&format!("{}{board}#", crate::sync::LINK_BASE))
                || url.len() > 4096
            {
                return Ok(vec![]);
            }
            core.access.invite_asked.remove(board);
            core.access.invite_links.insert(board.into(), url);
            crate::panels::toasts::push_notice(
                core,
                tr("Link ready"),
                tr("You got a link to pass on. Copy it in Share."),
            );
            Ok(vec![Effect::View])
        }
        Message::UpgradeDenied { reason } => {
            if !record(core, board).is_some_and(|r| can_manage(&r, node)) {
                return Ok(vec![]);
            }
            core.access.upgrade_pending.remove(board);
            let message: String = reason.chars().take(200).collect();
            crate::panels::toasts::push_notice(core, "Access request declined", message);
            Ok(vec![Effect::View])
        }
        Message::Recover { key, signature, since } => {
            let Some(current) = record(core, board) else { return Ok(vec![]) };
            if rate_limited(core, board, node) { return Ok(vec![]); }
            let challenge = recovery_challenge(board, node);
            if current.body.recovery.contains(&key) && verify_node_signature(&key, &challenge, &signature) {
                // A legacy peer cannot deserialize or re-sign a v2 record: withhold it like `peer_seen`.
                if !current.body.uses_v2() || peer_has_share2(core, board, node) {
                    let Some(since) = since else { return Ok(vec![send(board, node, &Message::Record(current))]) };
                    return Ok(history_after(core, board, &current, since).into_iter()
                        .map(|list| send(board, node, &Message::History(list))).collect());
                }
                return Ok(vec![]);
            }
            Ok(vec![send(board, node, &Message::Denied { reason: tr("Key for another board").into_owned(), sign_in: false })])
        }
        Message::Denied { .. } if !core.access.pending.contains_key(board) && crate::devsync::joining(core, board) => {
            // The answer to this account's `Recover`. Only people who may change access can tell.
            let knows = record(core, board).is_some_and(|r| can_manage_at(&r, node, core.device.now_ms()));
            Ok(if knows { crate::devsync::join_lost(core, board) } else { Vec::new() })
        }
        Message::Denied { reason, sign_in } => {
            let Some(pending) = core.access.pending.get(board).filter(|p| p.owner == node) else { return Ok(vec![]) };
            // Older owners send only the text, in their own language.
            let unconfirmed = "Google could not confirm your account. Sign in again, then reopen the invite link.";
            if pending.grant.is_none() && !pending.approval_confirmed
                && (sign_in || crate::i18n::is_text(&reason, unconfirmed))
            {
                core.access.token_refused = true;
                return Ok(need_sign_in(core, board));
            }
            let declined = "The owner declined your request.";
            let heading = if pending.approval_confirmed || reason == declined || reason == tr("Request declined") {
                tr("Request declined").into_owned()
            } else if pending.grant.is_some() {
                // Nobody looked at this join: the link itself expired or was turned off.
                tr("Link unavailable").into_owned()
            } else {
                reason.chars().take(200).collect()
            };
            core.access.auto_open.remove(board);
            core.access.password_required.remove(board);
            core.access.password_error.remove(board);
            core.access.link_url_secrets.remove(board);
            let mut effects = crate::sync::leave(core, board);
            core.access.notice.insert(board.into(), heading.clone());
            // The join card says it when it is open; a join waiting in the background says it in a toast.
            let card = core.caps.library && core.dialog == Some(crate::ui::Panel::Share)
                && core.access.share_board.as_deref().or(core.board_id.as_deref()) == Some(board);
            if !card {
                let detail = crate::panels::share::ended_detail(&heading).unwrap_or_default();
                crate::panels::toasts::push_warn(core, heading.clone(), detail);
            }
            if core.board_id.as_deref() == Some(board) && !core.caps.library {
                effects.extend(show_ended(core, board, heading));
            } else if core.board_id.as_deref() == Some(board) {
                crate::library::release_writer(core, board);
                core.board = None;
                core.board_id = None;
                core.selection.clear();
                core.popover = None;
                if card {
                    core.access.share_board = Some(board.to_owned());
                }
                effects.push(Effect::BoardChanged);
            }
            Ok(effects)
        }
    }
}

fn end_local_access(core: &mut Core, board: &str, title: &str, message: String, had_unsent: bool) -> Vec<Effect> {
    // Comments nobody has go too, on every device (the comment right is gone).
    let comments_unsent = crate::sync::unsent_comments_any(core, board);
    if comments_unsent {
        let _ = crate::sync::discard_unsent_comments(core, board, false);
    }
    if had_unsent {
        crate::sync::discard_removed_board(core, board);
    } else {
        crate::sync::clear_pending_uploads(core, board);
        crate::sync::clear_synced_version(core, board);
        crate::sync::clear_remote_version(core, board);
    }
    core.access.auto_open.remove(board);
    core.access.upgrade_pending.remove(board);
    core.access.password_required.remove(board);
    core.access.password_error.remove(board);
    core.access.link_url_secrets.remove(board);
    let mut effects = crate::sync::leave(core, board);
    core.access.notice.insert(board.into(), message.clone());
    crate::panels::toasts::push_error(core, title, message.clone());
    if had_unsent || comments_unsent {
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
    effects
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
/// Whether `next` may be held during catch-up although [`verify_next_at`] rejects it now: it is a
/// structurally valid manager step (the signer is a manager of `prev`, not an owner node or the
/// heir accepting a transfer), so it cannot change the owner, managers, recovery keys, or a pending
/// transfer. It is applied only once a later record in the same batch passes [`verify_next_at`]:
/// that live signer built on it, which endorses it without trusting the signer-controlled `at_ms`.
fn endorsable_step(prev: &SignedAccess, next: &SignedAccess) -> bool {
    let (p, signer) = (&prev.body, signer_of(&next.body));
    let manager = p.members.iter().any(|m| m.role == Role::Manager && m.nodes.iter().any(|n| n == signer));
    let heir = !p.pending_owner.is_empty()
        && p.members.iter().any(|m| m.email == p.pending_owner && m.nodes.iter().any(|n| n == signer));
    manager && !heir && !owner_nodes(p).contains(signer) && verify_next(prev, next).is_ok()
}

fn apply_records(core: &mut Core, board: &str, sender: &str, mut list: Vec<SignedAccess>) -> Result<Vec<Effect>> {
    list.sort_by_key(|r| r.body.rev);
    let me = core.device.node_id();
    let before = record(core, board);
    let mut current = before.clone();
    let mut effects = Vec::new();
    // Manager steps whose signer has expired by now, held until a later record in the same batch
    // that a live owner or unexpired manager signed endorses them (see [`endorsable_step`]).
    let mut held: Vec<SignedAccess> = Vec::new();
    for incoming in list {
        match &current {
            Some(cur) => {
                let tip = held.last().unwrap_or(cur);
                if incoming.body.rev <= tip.body.rev { continue; }
                if incoming.body.rev > tip.body.rev + 1 {
                    effects.push(send(board, sender, &Message::Need { since: cur.body.rev }));
                    break;
                }
                if verify_next_at(tip, &incoming, core.device.now_ms()).is_ok() {
                    for step in held.drain(..) {
                        save(core, step)?;
                    }
                    save(core, incoming.clone())?;
                    current = Some(incoming);
                } else if endorsable_step(tip, &incoming) {
                    held.push(incoming);
                } else {
                    break;
                }
            }
            None => {
                // The link names either the board's root key or the inviter's own device. The first record is
                // trusted only from that device: a record merely naming it as `owner_node` can be signed by
                // anyone who lists themselves as an owner, so it proves nothing on its own.
                let root = incoming.body.owner_node.clone();
                let Some(named) = core.access.pending.get(board).map(|p| p.owner.clone()) else { return Ok(vec![]) };
                // The sending device must hold live authority in that record: an expired manager whose
                // node an older invite named cannot admit anyone after its expiry.
                if named != sender
                    || !is_authentic(&incoming, board, &root)
                    || !signers_at(&incoming.body, core.device.now_ms()).contains(sender)
                {
                    return Ok(vec![]);
                }
                if root != me { pin_owner(core, board, &root)?; }
                save(core, incoming.clone())?;
                current = Some(incoming);
                if active_role_of(current.as_ref().expect("set"), &me, core.device.now_ms()).is_none()
                    && let Some(own) = recover_into(core, board)?
                {
                    current = Some(own);
                }
                if active_role_of(current.as_ref().expect("set"), &me, core.device.now_ms()).is_none() {
                    forget_record(core, board);
                    return Ok(effects);
                }
            }
        }
    }
    let Some(incoming) = current.filter(|c| before.as_ref().is_none_or(|b| b.body.rev < c.body.rev)) else {
        return Ok(effects);
    };
    record_applied(core, board, sender, before, incoming, effects)
}

/// What follows a record of another device that was saved: peers, the transport, and this device's own rights.
fn record_applied(core: &mut Core, board: &str, sender: &str, before: Option<SignedAccess>, incoming: SignedAccess,
    mut effects: Vec<Effect>) -> Result<Vec<Effect>> {
    let me = core.device.node_id();
    for member in &incoming.body.members {
        core.queue_avatar_fetch(&member.picture, &mut effects);
    }
    let now = core.device.now_ms();
    let my_role_now = active_role_of(&incoming, &me, now);
    let admitted = my_role_now.is_some();
    let was_pending = core.access.pending.remove(board).is_some();
    if admitted {
        forget_waiting(core, board);
        let _ = core.store.remove(&join_link_path(board));
        core.access.password_required.remove(board);
        core.access.password_error.remove(board);
        core.access.link_url_secrets.remove(board);
        if let Some(req_role) = core.access.upgrade_pending.get(board).copied()
            && my_role_now.is_some_and(|r| role_rank(r) >= role_rank(req_role))
        {
            core.access.upgrade_pending.remove(board);
        }
    }
    let needs_share2 = incoming.body.uses_v2();
    effects.extend(before.as_ref().map(all_nodes).unwrap_or_default()
        .union(&all_nodes(&incoming))
        .filter(|n| **n != me && n.as_str() != sender)
        .filter(|n| !needs_share2 || peer_has_share2(core, board, n))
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
        let was_writer = before.as_ref().is_some_and(|b| active_role_of(b, &me, now).is_some_and(Role::edits_board));
        let can_write_now = my_role_now.is_some_and(Role::edits_board);
        // Comments are judged before the board is dropped (the comments document goes with the open board).
        let comments_unsent = crate::sync::unsent_comments_any(core, board);
        if !can_write_now && (was_writer || crate::sync::unsent_changes_for(core, board)) {
            let show_notice = crate::sync::unconfirmed_local_changes_for(core, board);
            effects.extend(crate::sync::discard_unsent_for_viewer(core, board, show_notice));
        } else {
            effects.extend(crate::sync::refresh_join(core, board));
        }
        if !my_role_now.is_some_and(Role::comments) && comments_unsent {
            effects.extend(crate::sync::discard_unsent_comments(core, board, true));
        }
        // The board went to another account: its card goes while the keep record still names this device an owner.
        effects.extend(crate::devsync::card_delete(core, board));
        // Held keep records may be trusted now; a signer device brings the keep record in step.
        effects.extend(crate::keep::reconcile(core, board));
    } else if can_join(core, board) {
        // Newer records for a device of this account that is about to join: `devsync` goes on from them.
        effects.extend(crate::keep::reconcile(core, board));
    } else if crate::devsync::joining(core, board) {
        effects.extend(crate::devsync::join_lost(core, board));
    } else {
        let expired = role_of(&incoming, &me).is_some();
        let had_unsent = !core.caps.library
            && (crate::sync::unconfirmed_local_changes_for(core, board)
                || crate::sync::unsent_changes_for(core, board));
        let (title, message) = if expired {
            (std::borrow::Cow::Borrowed("Access expired"), "Your access to this board has expired.".to_owned())
        } else if had_unsent {
            (
                tr("Access removed"),
                tr("Your changes made offline were not saved because your access changed.").into_owned(),
            )
        } else {
            (tr("Access removed"), tr("You no longer have access to this board").into_owned())
        };
        effects.extend(end_local_access(core, board, &title, message, had_unsent));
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
    touch();
}

pub(crate) fn sha256_hex(text: &str) -> String { hex_of(&Sha256::digest(text.as_bytes())) }

static RANDOM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Unpredictable bytes from this device's secret key, the clock and a counter.
fn random_bytes(core: &Core, label: &str) -> [u8; 32] {
    let seq = RANDOM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = core.device.sign(format!("miref-random-v1\0{label}\0{}\0{seq}", core.device.now_ms()).as_bytes());
    Sha256::digest(seed.as_bytes()).into()
}

/// Derive the link authentication secret (40 lowercase hex chars when password is set).
/// When `password` is empty (after trimming), returns `url_secret` unchanged.
pub fn derive_link_auth(board: &str, link_id: &str, url_secret: &str, password: &str) -> String {
    let pw = password.trim();
    if pw.is_empty() {
        return url_secret.to_owned();
    }
    let mut input = Vec::with_capacity(board.len() + link_id.len() + url_secret.len() + pw.len() + 3);
    input.extend_from_slice(board.as_bytes());
    input.push(0);
    input.extend_from_slice(link_id.as_bytes());
    input.push(0);
    input.extend_from_slice(url_secret.as_bytes());
    input.push(0);
    input.extend_from_slice(pw.as_bytes());
    let h0 = blake3::derive_key("miref-link-pw-v1", &input);
    let mut cur = h0;
    for _ in 0..LINK_PW_ROUNDS {
        cur = *blake3::keyed_hash(&h0, &cur).as_bytes();
    }
    hex_of(&cur[..20])
}

/// Submit a hand-typed password for a pending password-protected link join and retry the join request.
pub fn submit_link_password(core: &mut Core, board: &str, password: &str) -> Vec<Effect> {
    cut!();
    let Some((owner, link_id, current_secret)) = core
        .access
        .pending
        .get(board)
        .and_then(|p| p.grant.as_ref().map(|(id, s)| (p.owner.clone(), id.clone(), s.clone())))
    else {
        return Vec::new();
    };
    let url_secret = core
        .access
        .link_url_secrets
        .entry(board.into())
        .or_insert(current_secret)
        .clone();
    let auth_secret = derive_link_auth(board, &link_id, &url_secret, password);
    if let Some(pending) = core.access.pending.get_mut(board) {
        pending.grant = Some((link_id, auth_secret));
        pending.asked_at = None;
        pending.approval_confirmed = false;
        pending.retried = false;
    }
    core.access.password_required.remove(board);
    core.access.password_error.remove(board);
    let mut effects = request_join(core, board, &owner);
    effects.extend(crate::sync::resume_keep_after_password(core, board));
    effects.push(Effect::View);
    effects
}

fn domain_role(body: &AccessBody, hd: Option<&str>) -> Option<Role> {
    let hd = hd?;
    body.domains.iter().find(|d| d.domain == hd).map(|d| d.role)
}

#[allow(clippy::too_many_arguments)]
fn link_join(
    core: &mut Core,
    board: &str,
    node: &str,
    current: &SignedAccess,
    link: &str,
    secret: &str,
    name: &str,
    token: Option<String>,
    approval_status: bool,
    can_defer: bool,
) -> Result<Vec<Effect>> {
    let now = core.device.now_ms();
    let candidate = current
        .body
        .links
        .iter()
        .find(|l| l.id == link)
        .filter(|l| !l.revoked && l.expires_ms.is_none_or(|t| now < t) && l.max_uses.is_none_or(|m| l.uses < m))
        .cloned();
    let Some(entry) = candidate else {
        return Ok(vec![send(board, node, &Message::Denied {
            reason: tr("Link unavailable").into_owned(),
            sign_in: false,
        })]);
    };
    if entry.secret_hash != sha256_hex(secret) {
        if entry.has_password {
            return Ok(vec![send(board, node, &Message::PasswordRequired { link: entry.id })]);
        }
        return Ok(vec![send(board, node, &Message::Denied {
            reason: tr("Link unavailable").into_owned(),
            sign_in: false,
        })]);
    }
    if active_role_of(current, node, now).is_some() {
        if !current.body.uses_v2() || peer_has_share2(core, board, node) {
            return Ok(vec![send(board, node, &Message::Record(current.clone()))]);
        }
        return Ok(vec![]);
    }
    let verified_id = match token {
        Some(t) => match verify_peer_identity(core, &t, node) {
            Ok(id) => Some(id),
            Err(error) if can_defer && error.to_string() == "Unknown Google signing key" => {
                let key = (board.to_string(), node.to_string());
                if core.access.deferred.len() < MAX_REQUESTS || core.access.deferred.contains_key(&key) {
                    core.access.deferred.insert(
                        key,
                        DeferredAuth::LinkJoin {
                            link: link.into(),
                            secret: secret.into(),
                            name: name.into(),
                            token: t,
                            approval_status,
                        },
                    );
                }
                return Ok(fetch_certs(core));
            }
            Err(_) => None,
        },
        None => None,
    };
    // Google Workspace `hd` rule auto-admits verified accounts immediately (even on approval links).
    if let Some(ref id) = verified_id
        && let Some(d_role) = domain_role(&current.body, id.hd.as_deref())
    {
        let existing_active = current
            .body
            .members
            .iter()
            .find(|m| m.email == id.user.email)
            .is_some_and(|m| !member_expired(m, now));
        if !existing_active {
            let role = best_role(entry.role, d_role);
            let mut body = current.body.clone();
            let wants_sub = body.has_v2_features() || role == Role::Commenter || all_peers_share2(core, board);
            if admit_domain_member(&mut body, &id.user, node, role, wants_sub, now) {
                if let Some(link_entry) = body.links.iter_mut().find(|l| l.id == entry.id) {
                    link_entry.uses = link_entry.uses.saturating_add(1);
                }
                return publish(core, current, body);
            }
        }
    }
    // A verified address that already belongs to another account's member record is not attached
    // through a link: the joiner comes in as a link guest under the name they typed instead.
    let user = verified_id.map(|id| id.user).filter(|u| {
        current.body.members.iter().find(|m| m.email == u.email).is_none_or(|m| member_identity_matches(m, u))
    });
    let name: String = name.trim().chars().take(40).collect();
    let name = if !name.is_empty() { name } else if let Some(u) = &user { u.name.clone() } else { tr("Guest").into_owned() };
    let requester = user.clone().unwrap_or_else(|| auth::User { name: name.clone(), ..Default::default() });
    let request = Request { node: node.into(), user: requester, link: Some(entry.id.clone()), verified: user.is_some() };
    load_requests(core, board);
    if entry.approval {
        let mut effects = vec![Effect::View];
        let pic = request.user.picture.clone();
        let requests = core.access.requests.entry(board.into()).or_default();
        if requests.len() < MAX_REQUESTS || requests.contains_key(node) {
            requests.insert(node.into(), request);
            core.access.request_meta.entry(board.into()).or_default().insert(
                node.into(),
                RequestMeta { requested_role: entry.role, upgrade: false, at_ms: now },
            );
            core.access.request_roles.insert(role_key(board, node), entry.role);
            core.access.dismissed_alert.remove(board);
            core.queue_avatar_fetch(&pic, &mut effects);
            save_requests(core, board);
            if approval_status {
                effects.push(send(board, node, &Message::AwaitingApproval { link: Some(entry.id) }));
            }
        }
        return Ok(effects);
    }
    core.access.requests.entry(board.into()).or_default().insert(node.into(), request);
    core.access.request_meta.entry(board.into()).or_default().insert(
        node.into(),
        RequestMeta { requested_role: entry.role, upgrade: false, at_ms: now },
    );
    approve(core, board, node, entry.role)
}

fn link_secrets_path(board: &str) -> String { format!("access/{board}.links.json") }

fn join_link_path(board: &str) -> String { format!("access/{board}.join") }

/// The guest link this device opened for `board` and was not admitted by yet. Reopening the board opens it
/// again, so a guest that only reached the board through the keeper stays a guest.
pub(crate) fn join_link(core: &Core, board: &str) -> Option<String> {
    cut!();
    core.store.read(&join_link_path(board)).and_then(|b| String::from_utf8(b).ok())
}

/// Save the grant link of `board` with its inviter ticket cut down to the inviter's node id: the ticket's
/// addresses are unverified until a signed record admits this device, so a replay never dials them.
pub(crate) fn save_join_link(core: &Core, board: &str, link: &str) {
    cut!();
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

/// The inviter ticket this device joined `board` with, while the join is still held.
pub(crate) fn held_link_ticket<'a>(core: &'a Core, board: &str) -> Option<&'a str> {
    cut!();
    core.access.link_peers.get(board).map(String::as_str)
}

/// Hold the dial ticket of the device whose link opened `board` (its addresses at that time) until
/// [`confirm_peer_ticket`] can save it. A link alone proves nothing: it may be modified or not yet admitted.
pub(crate) fn offer_peer_ticket(core: &mut Core, board: &str, ticket: &str) {
    cut!();
    core.access.link_peers.insert(board.to_owned(), ticket.to_owned());
    confirm_peer_ticket(core, board);
}

/// Save the held inviter ticket of `board` once a verified access record lists this device and the
/// ticket's node as a current member.
pub(crate) fn confirm_peer_ticket(core: &mut Core, board: &str) {
    cut!();
    let Some(ticket) = core.access.link_peers.get(board) else { return };
    let Some(node) = crate::sync::peer_node(ticket) else {
        core.access.link_peers.remove(board);
        return;
    };
    let Some(r) = record(core, board) else { return };
    let now = core.device.now_ms();
    if active_role_of(&r, &core.device.node_id(), now).is_none() || !active_member_nodes(&r, now).contains(&node) {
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
    cut!();
    core.access.link_peers.remove(board);
    let _ = core.store.remove(&peer_ticket_path(board));
}

/// Forget every held and saved inviter ticket, of open and closed boards alike (sign-out).
pub(crate) fn drop_all_peer_tickets(core: &mut Core) {
    cut!();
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
            .and_then(|b| serde_json::from_slice::<BTreeMap<String, LinkSecretEntry>>(&b).ok())
            .is_some_and(|m| m.contains_key(link)),
    }
}

fn load_link_secrets(core: &mut Core, board: &str) {
    if core.access.link_secrets.contains_key(board) { return; }
    let raw: BTreeMap<String, LinkSecretEntry> = core.store.read(&link_secrets_path(board))
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut urls = BTreeMap::new();
    let mut auths = BTreeMap::new();
    for (id, entry) in raw {
        urls.insert(id.clone(), entry.url().to_owned());
        auths.insert(id, entry.auth().to_owned());
    }
    core.access.link_secrets.insert(board.into(), urls);
    core.access.link_auth_secrets.insert(board.into(), auths);
}

fn save_link_secrets(core: &Core, board: &str) -> Result<()> {
    let urls = core.access.link_secrets.get(board);
    let auths = core.access.link_auth_secrets.get(board);
    let mut map: BTreeMap<String, LinkSecretEntry> = BTreeMap::new();
    if let Some(urls) = urls {
        for (id, url) in urls {
            let auth = auths.and_then(|a| a.get(id)).map(String::as_str).unwrap_or(url.as_str());
            let entry = if auth == url {
                LinkSecretEntry::Plain(url.clone())
            } else {
                LinkSecretEntry::Pair { url: url.clone(), auth: auth.to_owned() }
            };
            map.insert(id.clone(), entry);
        }
    }
    let bytes = serde_json::to_vec(&map)?;
    core.store.write(&link_secrets_path(board), &bytes)?;
    Ok(())
}

/// URL secret for `link` (carried in `#s=`), if created on this device.
#[allow(dead_code)]
pub(crate) fn link_url_secret(core: &Core, board: &str, link: &str) -> Option<String> {
    cut!();
    if let Some(map) = core.access.link_secrets.get(board) {
        return map.get(link).cloned();
    }
    core.store
        .read(&link_secrets_path(board))
        .and_then(|b| serde_json::from_slice::<BTreeMap<String, LinkSecretEntry>>(&b).ok())?
        .get(link)
        .map(|e| e.url().to_owned())
}

/// Derived auth secret for `link` (used for `secret_hash` and keeper `link_key`), if created on this device.
#[allow(dead_code)]
pub(crate) fn link_auth_secret(core: &Core, board: &str, link: &str) -> Option<String> {
    cut!();
    if let Some(auth) = core.access.link_auth_secrets.get(board).and_then(|m| m.get(link)) {
        return Some(auth.clone());
    }
    if let Some(url) = core.access.link_secrets.get(board).and_then(|m| m.get(link)) {
        return Some(url.clone());
    }
    core.store
        .read(&link_secrets_path(board))
        .and_then(|b| serde_json::from_slice::<BTreeMap<String, LinkSecretEntry>>(&b).ok())?
        .get(link)
        .map(|e| e.auth().to_owned())
}

/// The full guest link for a link this device created, or `None` when its secret is not here.
pub(crate) fn guest_link_url(core: &mut Core, board: &str, link: &str) -> Option<String> {
    cut!();
    load_link_secrets(core, board);
    let secret = core.access.link_secrets.get(board)?.get(link)?.clone();
    let peer = crate::sync::ticket_for(core, board)
        .map(str::to_owned)
        .unwrap_or_else(|| core.device.node_id());
    // Only a link the keep record can list opens at the keeper (no approval, no use limit).
    let entry = record(core, board).and_then(|r| r.body.links.into_iter().find(|l| l.id == link));
    let keepable = entry.as_ref().is_some_and(|l| !l.approval && l.max_uses.is_none());
    let keep = crate::keep::keep_id(core, board).filter(|_| keepable);
    let url = crate::sync::make_kept_grant_link(board, &peer, link, &secret, keep);
    // `&p=1` only hints that a password is asked; the password itself never goes in the URL.
    if entry.is_some_and(|l| l.has_password) {
        return Some(match url.find("&k=") {
            Some(at) => format!("{}&p=1{}", &url[..at], &url[at..]),
            None => format!("{url}&p=1"),
        });
    }
    Some(url)
}

fn check_new_link(core: &Core, board: &str, role: Role) -> Result<SignedAccess> {
    ensure!(
        matches!(role, Role::Editor | Role::Commenter | Role::Viewer),
        "{}",
        tr("Guests can only view or edit.")
    );
    let current = owner_record(core, board)?;
    ensure!(
        current.body.links.iter().filter(|l| !l.revoked).count() < 20,
        "{}",
        tr("Turn off an old link first.")
    );
    Ok(current)
}

pub(crate) fn before_guest_link(
    core: &mut Core, board: &str, role: Role, after: crate::linked_images::carry::ShareAfter,
) -> Result<Option<Vec<Effect>>> {
    check_new_link(core, board, role)?;
    Ok(crate::linked_images::carry::before_share(core, board, after))
}

fn create_link_inner(
    core: &mut Core,
    board: &str,
    role: Role,
    approval: bool,
    expiry: LinkExpiry,
) -> Result<(String, Vec<Effect>)> {
    let current = check_new_link(core, board, role)?;
    let id = hex_of(&random_bytes(core, "link-id")[..6]);
    let secret = hex_of(&random_bytes(core, "link-secret")[..20]);
    let mut body = current.body.clone();
    body.links.push(Link {
        id: id.clone(),
        role,
        approval,
        expires_ms: expiry.expires_at(core.device.now_ms()),
        max_uses: None,
        uses: 0,
        secret_hash: sha256_hex(&secret),
        revoked: false,
        has_password: false,
    });
    // The secret is known before `publish`, so the keep record lists the new link at once.
    load_link_secrets(core, board);
    core.access.link_secrets.entry(board.into()).or_default().insert(id.clone(), secret.clone());
    core.access.link_auth_secrets.entry(board.into()).or_default().insert(id.clone(), secret);
    let effects = match publish(core, &current, body) {
        Ok(effects) => effects,
        Err(error) => {
            if let Some(m) = core.access.link_secrets.get_mut(board) { m.remove(&id); }
            if let Some(m) = core.access.link_auth_secrets.get_mut(board) { m.remove(&id); }
            return Err(error);
        }
    };
    save_link_secrets(core, board)?;
    Ok((id, effects))
}

/// Create a guest link (expires in 7 days) and copy it.
pub fn create_link(core: &mut Core, board: &str, role: Role, approval: bool) -> Result<Vec<Effect>> {
    if let Some(effects) = before_guest_link(
        core, board, role, crate::linked_images::carry::ShareAfter::CreateLink(role, approval),
    )? {
        return Ok(effects);
    }
    let (id, mut effects) = create_link_inner(core, board, role, approval, LinkExpiry::Days7)?;
    if let Some(url) = guest_link_url(core, board, &id) {
        crate::panels::toasts::push_notice(
            core,
            tr("Link copied"),
            "",
        );
        effects.push(Effect::Copy(url));
    }
    Ok(effects)
}

/// Return the active link id for `role`, creating one with the role's default expiry if none exists.
pub fn ensure_role_link(core: &mut Core, board: &str, role: Role) -> Result<(String, Vec<Effect>)> {
    ensure!(
        matches!(role, Role::Editor | Role::Commenter | Role::Viewer),
        "{}",
        tr("Guests can only view or edit.")
    );
    let current = owner_record(core, board)?;
    let now = core.device.now_ms();
    if let Some(existing) = current.body.links.iter().find(|l| {
        l.role == role && !l.revoked && l.expires_ms.is_none_or(|t| now < t) && l.max_uses.is_none()
    }) {
        return Ok((existing.id.clone(), Vec::new()));
    }
    create_link_inner(core, board, role, false, LinkExpiry::default_for(role))
}

/// Update the expiry preset of an active share link.
pub fn set_link_expiry(core: &mut Core, board: &str, link: &str, expiry: LinkExpiry) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let entry = body.links.iter_mut().find(|l| l.id == link && !l.revoked)
        .context(tr("Link unavailable"))?;
    entry.expires_ms = expiry.expires_at(core.device.now_ms());
    publish(core, &current, body)
}

/// Toggle whether joins via an active share link require owner/manager approval.
pub fn set_link_approval(core: &mut Core, board: &str, link: &str, approval: bool) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let entry = body.links.iter_mut().find(|l| l.id == link && !l.revoked)
        .context(tr("Link unavailable"))?;
    entry.approval = approval;
    publish(core, &current, body)
}

/// Set, change, or clear (`None` / empty) the optional password on an active link created on this device.
pub fn set_link_password(core: &mut Core, board: &str, link: &str, password: Option<&str>) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let pw = password.map(str::trim).unwrap_or("");
    ensure!(pw.chars().count() <= LINK_PW_MAX_CHARS, "{}", tr("Password is too long."));
    load_link_secrets(core, board);
    let url_secret = core
        .access
        .link_secrets
        .get(board)
        .and_then(|m| m.get(link))
        .cloned()
        .context(tr("Create a new link on this device to set a password."))?;
    let auth_secret = derive_link_auth(board, link, &url_secret, pw);
    let mut body = current.body.clone();
    let entry = body.links.iter_mut().find(|l| l.id == link && !l.revoked)
        .context(tr("Link unavailable"))?;
    entry.secret_hash = sha256_hex(&auth_secret);
    entry.has_password = !pw.is_empty();
    let prev_auth = core
        .access
        .link_auth_secrets
        .entry(board.into())
        .or_default()
        .insert(link.into(), auth_secret);
    let effects = match publish(core, &current, body) {
        Ok(effects) => effects,
        Err(error) => {
            let map = core.access.link_auth_secrets.entry(board.into()).or_default();
            match prev_auth {
                Some(old) => { map.insert(link.into(), old); }
                None => { map.remove(link); }
            }
            return Err(error);
        }
    };
    save_link_secrets(core, board)?;
    Ok(effects)
}

/// Stop a guest link from admitting anyone new; people already in keep their access.
pub fn revoke_link(core: &mut Core, board: &str, link: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let entry = body.links.iter_mut().find(|l| l.id == link).context(tr("Link unavailable"))?;
    entry.revoked = true;
    publish(core, &current, body)
}

/// Change a guest's permission.
pub fn set_guest_role(core: &mut Core, board: &str, node: &str, role: Role) -> Result<Vec<Effect>> {
    ensure!(
        matches!(role, Role::Editor | Role::Commenter | Role::Viewer),
        "{}",
        tr("Guests can only view or edit.")
    );
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    body.guests.iter_mut().find(|g| g.node == node).context(tr("No access"))?.role = role;
    publish(core, &current, body)
}

/// Remove a guest device.
pub fn remove_guest(core: &mut Core, board: &str, node: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    let mut body = current.body.clone();
    let before = body.guests.len();
    body.guests.retain(|g| g.node != node);
    ensure!(body.guests.len() < before, "{}", tr("No access"));
    publish(core, &current, body)
}

/// The people `board` can be given to: email, name, and whether they have opened it (only then they can take it).
pub(crate) fn heirs(core: &Core, board: &str) -> Vec<(String, String, bool)> {
    let Some(record) = record(core, board) else { return Vec::new() };
    let now = core.device.now_ms();
    record.body.members.iter()
        .filter(|m| m.role != Role::Owner && !m.email.is_empty() && !member_expired(m, now))
        .map(|m| (m.email.clone(), display_name(&m.name, &m.email), !m.nodes.is_empty()))
        .collect()
}

/// Who was asked to take `board` over and has not answered.
pub(crate) fn offered_to(core: &Core, board: &str) -> Option<String> {
    let record = record(core, board)?;
    let email = &record.body.pending_owner;
    if email.is_empty() { return None; }
    Some(record.body.members.iter().find(|m| m.email == *email)
        .map_or_else(|| email.clone(), |m| display_name(&m.name, &m.email)))
}

/// Offer ownership to a member who has signed in on at least one device.
pub fn transfer(core: &mut Core, board: &str, email: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Only the owner can transfer this board."));
    let email = email.trim().to_lowercase();
    let member = current.body.members.iter().find(|m| m.email == email).context(tr("No access"))?;
    ensure!(member.role != Role::Owner, "{}", tr("Already the owner"));
    ensure!(!member.nodes.is_empty(), "{}", tr("Ask them to open the board first."));
    let mut body = current.body.clone();
    body.pending_owner = email;
    // The account's other devices must not act as the owner once the board is given away.
    let linked = account_entries(core, board);
    body.recovery.retain(|k| !linked.contains(k));
    publish(core, &current, body)
}

/// Withdraw an ownership offer that has not been accepted yet.
pub fn cancel_transfer(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = owner_record(core, board)?;
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Only the owner can transfer this board."));
    let mut body = current.body.clone();
    body.pending_owner.clear();
    publish(core, &current, body)
}

/// Accept ownership offered to this device's account; the previous owner becomes a manager.
pub fn accept_transfer(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    let current = record(core, board).context(tr("This board is not shared yet."))?;
    let me = core.device.node_id();
    let now = core.device.now_ms();
    let mine = current
        .body
        .members
        .iter()
        .any(|m| m.email == current.body.pending_owner && m.nodes.contains(&me) && !member_expired(m, now));
    ensure!(!current.body.pending_owner.is_empty() && mine, "{}", tr("No ownership offer"));
    let mut body = current.body.clone();
    for m in &mut body.members {
        if m.role == Role::Owner { m.role = Role::Manager; }
        if m.email == current.body.pending_owner {
            m.role = Role::Owner;
            m.expires_ms = None;
        }
    }
    body.pending_owner.clear();
    body.rev = current.body.rev + 1;
    body.at_ms = None;
    if body.has_v2_features() || all_peers_share2(core, board) {
        body.at_ms = Some(now);
    }
    let signed = sign(core, body)?;
    verify_next_at(&current, &signed, now)?;
    save(core, signed.clone())?;
    let mut effects = broadcast(core, &current, signed);
    effects.extend(crate::keep::reconcile(core, board));
    Ok(effects)
}

/// Whether an ownership offer is waiting for this device's account.
pub(crate) fn offered_to_me(core: &Core, board: &str) -> bool {
    let me = core.device.node_id();
    let now = core.device.now_ms();
    record(core, board).is_some_and(|r| {
        !r.body.pending_owner.is_empty()
            && r.body
                .members
                .iter()
                .any(|m| m.email == r.body.pending_owner && m.nodes.contains(&me) && !member_expired(m, now))
    })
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
    ensure!(is_owner(&current, &core.device.node_id()), "{}", tr("Ask the owner for a recovery key."));
    let secret = random_bytes(core, "recovery");
    let public = hex_of(ed25519_dalek::SigningKey::from_bytes(&secret).verifying_key().as_bytes());
    let mut body = current.body.clone();
    let linked = account_entries(core, board);
    body.recovery.retain(|k| linked.contains(k));
    body.recovery.push(public);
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
    let invalid = || anyhow::anyhow!("{}", tr("Invalid recovery key"));
    let board = field("Board id:").filter(|b| crate::sync::valid_board_id(b)).ok_or_else(invalid)?;
    let digits: String = field("Key:").ok_or_else(invalid)?.chars().filter(char::is_ascii_hexdigit).collect();
    let secret: [u8; 32] = hex(&digits.to_lowercase()).and_then(|b| b.try_into().ok()).ok_or_else(invalid)?;
    Ok((board, secret))
}

/// Read a recovery key file the user picked.
pub(crate) fn recover_file(core: &mut Core, bytes: Vec<u8>) -> Vec<Effect> {
    cut!();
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
        anyhow::bail!("{}", tr("Key for another board"));
    }
    crate::panels::toasts::push_notice(core, tr("Recovery key loaded"), tr("Open any link to this board to take back ownership."));
    Ok(vec![Effect::View])
}

/// With a loaded recovery key for `board`, sign a record adding this device to the owner account.
fn recover_into(core: &mut Core, board: &str) -> Result<Option<SignedAccess>> {
    let Some((key_board, secret)) = core.access.recovery_key.clone() else { return Ok(None) };
    if key_board != board { return Ok(None); }
    let Some(current) = record(core, board) else { return Ok(None) };
    let Some(signed) = with_this_device(core, &current, &secret)? else { return Ok(None) };
    save(core, signed.clone())?;
    core.access.recovery_key = None;
    crate::panels::toasts::push_notice(core, tr("Ownership restored"), tr("This device now owns the board."));
    Ok(Some(signed))
}

/// The revision after `current` with this device as the owner's, signed with a key of `recovery`. Not saved.
fn with_this_device(core: &Core, current: &SignedAccess, secret: &[u8; 32]) -> Result<Option<SignedAccess>> {
    let (public, _) = recovery_proof(secret, &current.body.board, "");
    if !current.body.recovery.contains(&public) { return Ok(None); }
    let me = core.device.node_id();
    let now = core.device.now_ms();
    let mut body = current.body.clone();
    let owner = body.members.iter_mut().find(|m| m.role == Role::Owner).context("Board has no owner")?;
    if !owner.nodes.contains(&me) { owner.nodes.push(me.clone()); }
    body.guests.retain(|g| g.node != me && !owner_nodes_contains(&current.body, &g.node));
    body.rev = current.body.rev.checked_add(1).context("Access revision overflow")?;
    if body.at_ms.is_some() { body.at_ms = Some(now); }
    let signed = sign_with_key(secret, body)?;
    verify_next_at(current, &signed, now)?;
    Ok(Some(signed))
}

// ---------- the account's own key in the record (devsync, plan 2.1) ----------

/// This account's key for `board`, while the account key is here.
pub(crate) fn account_signer(core: &Core, board: &str) -> Option<ed25519_dalek::SigningKey> {
    cut!();
    core.auth.user.as_ref()?;
    core.auth.account_key.as_ref().map(|k| ref_keep::account::board_key(&k.key, board))
}

/// Public half of [`account_signer`], as `recovery` lists it.
pub(crate) fn account_public(core: &Core, board: &str) -> Option<String> {
    cut!();
    account_signer(core, board).map(|k| hex_of(k.verifying_key().as_bytes()))
}

/// The keys of `recovery` that belong to an account and not to a recovery key the user made: this account's own one,
/// and the one this device last wrote (when it wrote none, the one the trusted keep record names).
pub(crate) fn account_entries(core: &Core, board: &str) -> BTreeSet<String> {
    let written = crate::devsync::remembered_entry(core, board)
        .or_else(|| crate::keep::account_entry_key(core, board).map(|k| hex_of(&k)));
    account_public(core, board).into_iter().chain(written).collect()
}

/// Whether the user made a recovery key for `board` (the account's own entry does not count).
pub fn has_user_recovery(core: &Core, board: &str) -> bool {
    let linked = account_entries(core, board);
    record(core, board).is_some_and(|r| r.body.recovery.iter().any(|k| !linked.contains(k)))
}

/// `board` belongs to the signed-in account: its owner has that email, and not another Google subject.
pub(crate) fn owned_by_account(core: &Core, body: &AccessBody) -> bool {
    let Some(user) = core.auth.user.as_ref() else { return false };
    let owner = body.members.iter().find(|m| m.role == Role::Owner);
    owner.is_some_and(|m| {
        !user.email.trim().is_empty() && m.email.eq_ignore_ascii_case(user.email.trim())
            && (m.sub.is_empty() || user.sub.is_empty() || m.sub == user.sub)
    })
}

/// The account entry of `board` is missing or an older one. Never while an ownership offer is open.
pub(crate) fn needs_account_link(core: &Core, board: &str) -> bool {
    let (Some(rec), Some(own)) = (record(core, board), account_public(core, board)) else { return false };
    rec.body.pending_owner.is_empty() && owned_by_account(core, &rec.body)
        && is_owner(&rec, &core.device.node_id())
        && (!rec.body.recovery.contains(&own)
            || account_entries(core, board).iter().any(|k| *k != own && rec.body.recovery.contains(k)))
}

/// Publish a revision that lists this account's key instead of an older one.
pub(crate) fn link_account(core: &mut Core, board: &str) -> Result<Vec<Effect>> {
    if !needs_account_link(core, board) { return Ok(Vec::new()); }
    let current = owner_record(core, board)?;
    let own = account_public(core, board).context("No account key")?;
    let linked = account_entries(core, board);
    let mut body = current.body.clone();
    body.recovery.retain(|k| !linked.contains(k));
    body.recovery.push(own.clone());
    let effects = publish(core, &current, body)?;
    crate::devsync::remember_entry(core, board, &own);
    Ok(effects)
}

// ---------- this device joins a board of its account (devsync, plan 2.5) ----------

/// `body` lets a device of the signed-in account become an owner device: the account owns it, no ownership offer is
/// open, and the account's key is one of its recovery keys.
fn joinable(core: &Core, body: &AccessBody) -> bool {
    body.pending_owner.is_empty() && owned_by_account(core, body)
        && account_public(core, &body.board).is_some_and(|own| body.recovery.contains(&own))
}

/// This device is not an owner of the board yet, and its account's key can make it one.
pub(crate) fn can_join(core: &Core, board: &str) -> bool {
    if core.auth.user.is_none() || core.auth.account_key.is_none() { return false; }
    let me = core.device.node_id();
    record(core, board).is_some_and(|r| !is_owner(&r, &me) && joinable(core, &r.body))
}

/// The newest record of a card, when a device of this account can join with it. Only for records out of a card: the
/// account key sealed it, so the root key it names can be trusted on first sight.
pub(crate) fn join_base(core: &Core, board: &str, list: Vec<SignedAccess>) -> Option<SignedAccess> {
    cut!();
    let newest = list.into_iter().max_by_key(|r| r.body.rev)?;
    let root = record(core, board).map_or_else(|| newest.body.owner_node.clone(), |r| r.body.owner_node);
    (node_key(&root).is_some() && is_authentic(&newest, board, &root) && joinable(core, &newest.body)).then_some(newest)
}

/// Save the records of a card on a device that is not an owner there. Nothing of its own can be lost: such a device
/// never signed a record. False when they are older than the saved one, or do not let this account in.
pub(crate) fn take_join_base(core: &mut Core, board: &str, list: Vec<SignedAccess>) -> Result<bool> {
    let Some(newest) = join_base(core, board, list.clone()) else { return Ok(false) };
    let root = newest.body.owner_node.clone();
    let mine = record(core, board);
    if mine.as_ref().is_some_and(|m| m.body.rev > newest.body.rev) { return Ok(false); }
    if mine.as_ref() == Some(&newest) { return Ok(true); }
    if mine.is_none() && root != core.device.node_id() { pin_owner(core, board, &root)?; }
    let mut list: Vec<_> = list.into_iter().filter(|r| is_authentic(r, board, &root)).collect();
    list.sort_by_key(|r| r.body.rev);
    let from = mine.map_or(0, |m| m.body.rev);
    for rec in list.into_iter().filter(|r| r.body.rev >= from) { save(core, rec)?; }
    if let Some(own) = account_public(core, board) { crate::devsync::remember_entry(core, board, &own); }
    Ok(true)
}

/// The next revision with this device as an owner, signed with the account's key and not saved: the card decides
/// first whether it counts.
pub(crate) fn sign_join(core: &Core, board: &str) -> Result<Option<SignedAccess>> {
    if !can_join(core, board) { return Ok(None); }
    let (Some(current), Some(key)) = (record(core, board), account_signer(core, board)) else { return Ok(None) };
    with_this_device(core, &current, &key.to_bytes())
}

/// The card with `signed` was accepted: save it and tell the others.
pub(crate) fn save_join(core: &mut Core, board: &str, signed: SignedAccess) -> Result<Vec<Effect>> {
    let current = record(core, board).context("No record")?;
    verify_next_at(&current, &signed, core.device.now_ms())?;
    save(core, signed.clone())?;
    let me = core.device.node_id();
    record_applied(core, board, &me, Some(current), signed, Vec::new())
}

/// Ask a peer for the records this device missed, with the account's key as the proof.
fn ask_newer(core: &mut Core, board: &str, node: &str, current: &SignedAccess) -> Vec<Effect> {
    let now = core.device.now_ms();
    let key = (board.to_owned(), node.to_owned());
    if role_of(current, node).is_none()
        || core.access.join_asked.get(&key).is_some_and(|at| now.saturating_sub(*at) < JOIN_RETRY_MS)
    {
        return Vec::new();
    }
    let Some(secret) = account_signer(core, board) else { return Vec::new() };
    core.access.join_asked.insert(key, now);
    let (key, signature) = recovery_proof(&secret.to_bytes(), board, &core.device.node_id());
    vec![send(board, node, &Message::Recover { key, signature, since: Some(current.body.rev) })]
}

/// The records after `since` up to `current`, as many of the first ones as one message holds. `None`: nothing newer.
fn history_after(core: &Core, board: &str, current: &SignedAccess, since: u64) -> Option<Vec<SignedAccess>> {
    let mut room = 200 * 1024usize;
    let list: Vec<_> = history(core, board).into_iter()
        .filter(|r| r.body.rev > since && r.body.rev <= current.body.rev)
        .take_while(|r| {
            let size = serde_json::to_vec(r).map_or(usize::MAX, |b| b.len());
            let fits = size <= room;
            room = room.saturating_sub(size);
            fits
        }).collect();
    (!list.is_empty()).then_some(list)
}

fn owner_of(body: &AccessBody) -> Option<&Member> {
    body.members.iter().find(|m| m.role == Role::Owner)
}

/// What a record says, without what changes on every signature. `owners` replaces the owner's devices.
fn content(body: &AccessBody, owners: &BTreeSet<String>) -> AccessBody {
    let mut out = body.clone();
    (out.rev, out.at_ms) = (0, None);
    out.signer.clear();
    for m in &mut out.members {
        m.sub.clear();
        if m.role == Role::Owner { m.nodes = owners.iter().cloned().collect(); }
    }
    out.guests.retain(|g| !owners.contains(&g.node));
    out.recovery.sort();
    out
}

fn devices(body: &AccessBody) -> BTreeSet<String> {
    owner_of(body).map(|m| m.nodes.iter().cloned().collect()).unwrap_or_default()
}

/// The records of a card that belong to this board under the root this device trusts, oldest first.
fn card_records(core: &Core, board: &str, mut list: Vec<SignedAccess>) -> Option<(SignedAccess, Vec<SignedAccess>)> {
    let mine = record(core, board)?;
    list.retain(|r| is_authentic(r, board, &mine.body.owner_node));
    list.sort_by_key(|r| r.body.rev);
    let newest = list.last()?;
    let same_owner = owner_of(&newest.body).map(|m| &m.email) == owner_of(&mine.body).map(|m| &m.email);
    (same_owner && owned_by_account(core, &mine.body) && owned_by_account(core, &newest.body)).then_some((mine, list))
}

/// First revision where this device's records and a card's differ. `acked` is the revision of the card this device
/// last read or wrote: later ones of its own are in no card yet.
fn fork_rev(core: &Core, board: &str, mine: &SignedAccess, list: &[SignedAccess], acked: u64) -> Option<u64> {
    let log = history(core, board);
    let own = |rev: u64| if rev == mine.body.rev { Some(mine) } else { log.iter().find(|r| r.body.rev == rev) };
    list.iter().find(|r| own(r.body.rev).is_some_and(|o| o != *r)).map(|r| r.body.rev).or_else(|| {
        let overlap = list.first().is_some_and(|r| r.body.rev <= mine.body.rev);
        (!overlap && acked > 0 && mine.body.rev > acked).then_some(acked + 1)
    })
}

/// Whether the card's records leave this device's own ones out (another device wrote the card first).
pub(crate) fn card_forks(core: &Core, board: &str, list: Vec<SignedAccess>, acked: u64) -> bool {
    card_records(core, board, list).is_some_and(|(mine, list)| fork_rev(core, board, &mine, &list, acked).is_some())
}

/// Take over the newer access records of a card (plan 2.9): through the chain, or the newest one directly when this
/// device missed more revisions than the card holds. Never an equal or lower revision, and never one that does not
/// list this device as the owner's.
pub(crate) fn adopt_records(core: &mut Core, board: &str, list: Vec<SignedAccess>) -> Result<Vec<Effect>> {
    let me = core.device.node_id();
    let Some((mine, list)) = card_records(core, board, list) else { return Ok(Vec::new()) };
    let newest = list.last().cloned().context("No record")?;
    if newest.body.rev <= mine.body.rev || !devices(&newest.body).contains(&me) { return Ok(Vec::new()); }
    let now = core.device.now_ms();
    let mut tip = mine.clone();
    for next in list.iter().filter(|r| r.body.rev > mine.body.rev) {
        if verify_next_at(&tip, next, now).is_err() { break; }
        tip = next.clone();
    }
    if tip.body.rev == newest.body.rev {
        return apply_records(core, board, &me, list);
    }
    save(core, newest.clone())?;
    record_applied(core, board, &me, Some(mine), newest, Vec::new())
}

/// Another device of the account wrote the card first: its newest record W wins over this device's own ones since the
/// last common record (plan 2.9). Signs the next revision on top of W, so peers that hold either line accept it.
/// `None` when nothing could be signed; the flag says that a change made here by hand was dropped.
pub(crate) fn settle_lost(core: &mut Core, board: &str, list: Vec<SignedAccess>, acked: u64)
    -> Result<Option<(Vec<Effect>, bool)>> {
    let me = core.device.node_id();
    let Some((mine, list)) = card_records(core, board, list) else { return Ok(None) };
    let Some(fork) = fork_rev(core, board, &mine, &list, acked) else { return Ok(None) };
    let winner = list.last().cloned().context("No record")?;
    let log = history(core, board);
    let base = log.iter().find(|r| r.body.rev + 1 == fork).cloned();
    let (w, l) = (&winner.body, &mine.body);
    let same = content(l, &devices(l)) == content(w, &devices(w));
    let joined_only = base.as_ref().is_some_and(|p| {
        let mut owners = devices(&p.body);
        owners.insert(me.clone());
        content(&p.body, &owners) == content(l, &devices(l))
    });
    let winner_joined = base.as_ref().is_some_and(|p| {
        devices(&p.body).is_subset(&devices(w)) && content(&p.body, &devices(w)) == content(w, &devices(w))
    });
    let mut owners = devices(w);
    owners.insert(me.clone());
    let keep_mine = winner_joined && !joined_only && !same;
    let mut body = if keep_mine {
        owners.extend(devices(l));
        l.clone()
    } else {
        w.clone()
    };
    for m in body.members.iter_mut().filter(|m| m.role == Role::Owner) {
        m.nodes = m.nodes.iter().cloned().chain(owners.iter().cloned()).fold(Vec::new(), |mut all, n| {
            if !all.contains(&n) { all.push(n); }
            all
        });
    }
    body.guests.retain(|g| !owners.contains(&g.node));
    let dropped = !keep_mine && !joined_only && !same
        && log.iter().chain([&mine]).any(|r| r.body.rev >= fork && signer_of(&r.body) == me);
    let now = core.device.now_ms();
    body.at_ms = (body.has_v2_features() || w.at_ms.is_some()).then_some(now);
    // Past this device's own last revision too: a peer that holds it takes the next one only.
    let mut signed = vec![winner.clone()];
    for rev in w.rev + 1..=w.rev.max(l.rev) + 1 {
        body.rev = rev;
        let prev = signed.last().expect("not empty");
        let next = if owner_nodes(&prev.body).contains(&me) {
            sign(core, body.clone())?
        } else {
            let Some(key) = account_signer(core, board) else { return Ok(None) };
            sign_with_key(&key.to_bytes(), body.clone())?
        };
        if verify_next_at(prev, &next, now).is_err() { return Ok(None); }
        signed.push(next);
    }
    let last = signed.last().cloned().expect("not empty");
    for r in list.into_iter().filter(|r| r.body.rev >= fork && r.body.rev < winner.body.rev).chain(signed) {
        save(core, r)?;
    }
    Ok(Some((record_applied(core, board, &me, Some(mine), last, Vec::new())?, dropped)))
}

fn owner_nodes_contains(body: &AccessBody, node: &str) -> bool { owner_nodes(body).contains(node) }

fn accept_request(
    core: &mut Core,
    board: &str,
    node: &str,
    id: VerifiedId,
    current: &SignedAccess,
    approval_status: bool,
) -> Result<Vec<Effect>> {
    let now = core.device.now_ms();
    let d_role = domain_role(&current.body, id.hd.as_deref());
    let user = id.user;
    let index = current.body.members.iter().position(|m| m.email == user.email);
    if let Some(index) = index {
        let existing = &current.body.members[index];
        if !member_expired(existing, now) && member_identity_matches(existing, &user) {
            let mut body = current.body.clone();
            let wants_sub = body.has_v2_features() || all_peers_share2(core, board);
            let member = &mut body.members[index];
            if !member.nodes.iter().any(|n| n == node) { member.nodes.push(node.into()); }
            member.name = user.name;
            member.picture = user.picture;
            if wants_sub && member.sub.is_empty() && !user.sub.is_empty() {
                member.sub = user.sub;
            }
            return publish(core, current, body);
        }
    }
    if let Some(role) = d_role {
        let mut body = current.body.clone();
        let wants_sub = body.has_v2_features() || role == Role::Commenter || all_peers_share2(core, board);
        if admit_domain_member(&mut body, &user, node, role, wants_sub, now) {
            return publish(core, current, body);
        }
    }
    load_requests(core, board);
    let mut effects = vec![Effect::View];
    let pic = user.picture.clone();
    let requests = core.access.requests.entry(board.into()).or_default();
    if requests.len() < MAX_REQUESTS || requests.contains_key(node) {
        requests.insert(node.into(), Request { node: node.into(), user, link: None, verified: true });
        core.access.request_meta.entry(board.into()).or_default().insert(
            node.into(),
            RequestMeta { requested_role: Role::Viewer, upgrade: false, at_ms: now },
        );
        core.access.dismissed_alert.remove(board);
        core.queue_avatar_fetch(&pic, &mut effects);
        save_requests(core, board);
        if approval_status {
            effects.push(send(board, node, &Message::AwaitingApproval { link: None }));
        }
    }
    Ok(effects)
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
    cut!();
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

/// Validate and normalize a Google Workspace domain (`hd` claim), rejecting consumer Gmail domains.
pub fn valid_workspace_domain(raw: &str) -> Option<String> {
    cut!();
    let domain = raw.trim().to_ascii_lowercase();
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return None;
    }
    if matches!(domain.as_str(), "gmail.com" | "googlemail.com") {
        return None;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    if !labels.last().is_some_and(|tld| tld.len() >= 2 && tld.bytes().any(|b| b.is_ascii_lowercase())) {
        return None;
    }
    Some(domain)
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
    #[serde(default)]
    hd: String,
}

fn check_claims(
    claims: Claims,
    own_audience: &str,
    legacy_audiences: &[String],
    nonce: &str,
    now: i64,
) -> Result<VerifiedId> {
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
    let hd = if claims.email_verified { valid_workspace_domain(&claims.hd) } else { None };
    let iat = claims.iat;
    Ok(VerifiedId {
        iat,
        user: auth::User { sub: claims.sub, email, name, picture: clean_picture(&claims.picture) },
        hd,
    })
}

#[derive(Deserialize)]
struct Header { alg: String, kid: String }
#[derive(Deserialize)]
struct Jwk { kid: String, n: String, e: String }
#[derive(Deserialize)]
struct Jwks { keys: Vec<Jwk> }

pub(crate) fn persist_local_hd(core: &mut Core, sub: &str, hd: Option<String>) {
    cut!();
    core.access.local_hd = hd.clone();
    match hd {
        Some(domain) if !sub.is_empty() => {
            if let Ok(bytes) = serde_json::to_vec(&LocalHd { sub: sub.into(), hd: domain }) {
                let _ = core.store.write(LOCAL_HD_PATH, &bytes);
            }
        }
        _ => {
            let _ = core.store.remove(LOCAL_HD_PATH);
        }
    }
}

pub(crate) fn load_local_hd(core: &mut Core) {
    cut!();
    let Some(sub) = core.auth.user.as_ref().map(|u| u.sub.clone()).filter(|s| !s.is_empty()) else {
        core.access.local_hd = None;
        return;
    };
    let saved = core
        .store
        .read(LOCAL_HD_PATH)
        .and_then(|b| serde_json::from_slice::<LocalHd>(&b).ok());
    match saved {
        Some(entry) if entry.sub == sub => {
            core.access.local_hd = valid_workspace_domain(&entry.hd);
        }
        Some(_) => {
            core.access.local_hd = None;
            let _ = core.store.remove(LOCAL_HD_PATH);
        }
        None => {
            core.access.local_hd = None;
        }
    }
}

pub(crate) fn clear_local_hd(core: &mut Core, remove_file: bool) {
    cut!();
    core.access.local_hd = None;
    if remove_file {
        let _ = core.store.remove(LOCAL_HD_PATH);
    }
}

pub(crate) fn verify_local_identity(core: &mut Core, token: &str) -> Result<auth::User> {
    let id = verify_identity(core, token, &core.device.node_id(), &[])?;
    if core.auth.user.as_ref().is_none_or(|u| u.email.eq_ignore_ascii_case(&id.user.email)) {
        persist_local_hd(core, &id.user.sub, id.hd);
    }
    Ok(id.user)
}

pub(crate) fn verify_peer_identity(core: &Core, token: &str, node: &str) -> Result<VerifiedId> {
    verify_identity(core, token, node, &core.access.legacy_client_ids)
}

fn verify_identity(core: &Core, token: &str, node: &str, legacy_audiences: &[String]) -> Result<VerifiedId> {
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
    cut!();
    let now = core.device.now_ms();
    if core.access.certs_fetched.is_some_and(|last| now.saturating_sub(last) < CERTS_RETRY_MS) { return vec![]; }
    core.access.certs_fetched = Some(now);
    core.access.certs_in_flight = true;
    core.access.certs_fetch_failed = false;
    vec![Effect::Auth(auth::Out::FetchCerts)]
}

/// User-initiated local sign-in retry: bypasses the 5-minute throttle after a failed fetch while
/// keeping unsolicited peer requests throttled in [`fetch_certs`].
pub(crate) fn fetch_certs_for_sign_in(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.access.certs_in_flight {
        return vec![];
    }
    let now = core.device.now_ms();
    let throttled = !core.access.certs_fetch_failed
        && core.access.certs_fetched.is_some_and(|last| now.saturating_sub(last) < CERTS_RETRY_MS);
    if throttled {
        return vec![];
    }
    core.access.certs_fetched = Some(now);
    core.access.certs_in_flight = true;
    core.access.certs_fetch_failed = false;
    vec![Effect::Auth(auth::Out::FetchCerts)]
}

pub(crate) fn receive_certs(core: &mut Core, bytes: &[u8]) -> Result<Vec<Effect>> {
    core.access.certs_in_flight = false;
    let stored = (|| -> Result<()> {
        ensure!(bytes.len() <= 256 * 1024, "Google signing keys too large");
        let _: Jwks = serde_json::from_slice(bytes)?;
        core.store.write("sync/google-certs.json", bytes)?;
        Ok(())
    })();
    if let Err(err) = stored {
        core.access.certs_fetch_failed = true;
        return Err(err);
    }
    core.access.certs_fetch_failed = false;
    let deferred = std::mem::take(&mut core.access.deferred);
    let mut effects = Vec::new();
    for ((board, node), pending) in deferred {
        let Ok(current) = owner_record(core, &board) else { continue };
        match pending {
            DeferredAuth::Request { token, approval_status } => {
                if let Ok(id) = verify_peer_identity(core, &token, &node) {
                    effects.extend(accept_request(core, &board, &node, id, &current, approval_status)?);
                }
            }
            DeferredAuth::LinkJoin { link, secret, name, token, approval_status } => {
                effects.extend(link_join(
                    core, &board, &node, &current, &link, &secret, &name, Some(token), approval_status, false,
                )?);
            }
            DeferredAuth::RequestUpgrade { role, token } => {
                effects.extend(handle_request_upgrade(
                    core, &board, &node, &current, role, Some(token), false,
                )?);
            }
        }
    }
    Ok(effects)
}

fn role_word(role: Role) -> std::borrow::Cow<'static, str> {
    match role {
        Role::Owner => tr("Owner"),
        Role::Manager => tr("Manager"),
        Role::Editor => tr("Editor"),
        Role::Commenter => tr("Commenter"),
        Role::Viewer => tr("Viewer"),
    }
}

fn member_label(m: &Member) -> String {
    display(&m.name, &m.email)
}

fn guest_label(g: &Guest) -> String {
    let trimmed = g.name.trim();
    if trimmed.is_empty() {
        g.node.chars().take(8).collect()
    } else {
        trimmed.to_owned()
    }
}

fn actor_of(prev: Option<&SignedAccess>, next: &SignedAccess) -> String {
    let signer = signer_of(&next.body);
    if let Some((name, email, _)) = identity(next, signer).or_else(|| prev.and_then(|p| identity(p, signer))) {
        let shown = display(&name, &email);
        if !shown.trim().is_empty() {
            return shown;
        }
    }
    if next.body.recovery.iter().any(|k| k == signer)
        || prev.is_some_and(|p| p.body.recovery.iter().any(|k| k == signer))
    {
        return tr("Recovery key").into_owned();
    }
    signer.chars().take(8).collect()
}

fn diff_summary(prev: Option<&SignedAccess>, next: &SignedAccess, linked: &BTreeSet<String>) -> String {
    let Some(prev) = prev else {
        return tr("Shared the board").into_owned();
    };
    let (p, n) = (&prev.body, &next.body);
    let mut parts: Vec<String> = Vec::new();

    // Ownership transfer & recovery.
    let prev_owner = p.members.iter().find(|m| m.role == Role::Owner).map(|m| m.email.as_str());
    let next_owner = n.members.iter().find(|m| m.role == Role::Owner).map(|m| m.email.as_str());
    let ownership_transferred = prev_owner != next_owner;
    if ownership_transferred {
        if let Some(old) = prev_owner {
            parts.push(trf("Accepted ownership from {email}", &[("email", old)]));
        } else {
            parts.push(tr("Transferred ownership").into_owned());
        }
    } else if p.pending_owner != n.pending_owner {
        if !n.pending_owner.is_empty() {
            parts.push(trf("Offered ownership to {email}", &[("email", &n.pending_owner)]));
        } else {
            parts.push(trf("Cancelled ownership transfer to {email}", &[("email", &p.pending_owner)]));
        }
    }

    let signer = signer_of(n);
    if p.recovery.iter().any(|k| k == signer) && !linked.contains(signer) && !ownership_transferred {
        parts.push(tr("Restored ownership with recovery key").into_owned());
    }
    let user_keys = |b: &AccessBody| -> Vec<String> { b.recovery.iter().filter(|k| !linked.contains(*k)).cloned().collect() };
    let (old_keys, new_keys) = (user_keys(p), user_keys(n));
    if new_keys.iter().any(|k| !old_keys.contains(k)) {
        parts.push(tr("Created a recovery key").into_owned());
    } else if new_keys.is_empty() && !old_keys.is_empty() {
        parts.push(tr("Removed recovery key").into_owned());
    }
    if n.recovery.iter().any(|k| linked.contains(k) && !p.recovery.contains(k)) {
        parts.push(tr("Linked this board to your account").into_owned());
    }

    // Members.
    for m in &n.members {
        match p.members.iter().find(|old| old.email == m.email) {
            None => {
                let who = member_label(m);
                let role = role_word(m.role);
                if m.nodes.is_empty() {
                    parts.push(trf("Invited {name} as {role}", &[("name", &who), ("role", &role)]));
                } else {
                    parts.push(trf("Added {name} as {role}", &[("name", &who), ("role", &role)]));
                }
            }
            Some(old) => {
                let who = member_label(m);
                let skip_swap = ownership_transferred
                    && (Some(m.email.as_str()) == prev_owner || Some(m.email.as_str()) == next_owner);
                if !skip_swap && old.role != m.role {
                    let from = role_word(old.role);
                    let to = role_word(m.role);
                    parts.push(trf("Changed {name} from {from} to {to}", &[("name", &who), ("from", &from), ("to", &to)]));
                }
                if !skip_swap && old.expires_ms != m.expires_ms {
                    match (old.expires_ms, m.expires_ms) {
                        (None, Some(_)) => parts.push(trf("Set expiry for {name}", &[("name", &who)])),
                        (Some(_), None) => parts.push(trf("Removed expiry for {name}", &[("name", &who)])),
                        (Some(_), Some(_)) => parts.push(trf("Updated expiry for {name}", &[("name", &who)])),
                        (None, None) => {}
                    }
                }
                if old.role == m.role && old.expires_ms == m.expires_ms && m.nodes.len() > old.nodes.len() && parts.is_empty() {
                    parts.push(trf("Admitted device for {name}", &[("name", &who)]));
                }
            }
        }
    }
    for old in &p.members {
        if !n.members.iter().any(|m| m.email == old.email) {
            let who = member_label(old);
            parts.push(trf("Removed {name}", &[("name", &who)]));
        }
    }

    // Guests.
    for g in &n.guests {
        match p.guests.iter().find(|old| old.node == g.node) {
            None => {
                let who = guest_label(g);
                let role = role_word(g.role);
                parts.push(trf("{name} joined as {role} via #{link}", &[("name", &who), ("role", &role), ("link", &g.link)]));
            }
            Some(old) => {
                let who = guest_label(g);
                if old.role != g.role {
                    let from = role_word(old.role);
                    let to = role_word(g.role);
                    parts.push(trf("Changed guest {name} from {from} to {to}", &[("name", &who), ("from", &from), ("to", &to)]));
                }
                if old.expires_ms != g.expires_ms {
                    match (old.expires_ms, g.expires_ms) {
                        (None, Some(_)) => parts.push(trf("Set expiry for guest {name}", &[("name", &who)])),
                        (Some(_), None) => parts.push(trf("Removed expiry for guest {name}", &[("name", &who)])),
                        (Some(_), Some(_)) => parts.push(trf("Updated expiry for guest {name}", &[("name", &who)])),
                        (None, None) => {}
                    }
                }
            }
        }
    }
    for old in &p.guests {
        if !n.guests.iter().any(|g| g.node == old.node) {
            let who = guest_label(old);
            parts.push(trf("Removed guest {name}", &[("name", &who)]));
        }
    }

    // Workspace domains.
    for d in &n.domains {
        match p.domains.iter().find(|old| old.domain == d.domain) {
            None => {
                let role = role_word(d.role);
                parts.push(trf("Shared with @{domain} as {role}", &[("domain", &d.domain), ("role", &role)]));
            }
            Some(old) if old.role != d.role => {
                let from = role_word(old.role);
                let to = role_word(d.role);
                parts.push(trf("Changed @{domain} from {from} to {to}", &[("domain", &d.domain), ("from", &from), ("to", &to)]));
            }
            Some(_) => {}
        }
    }
    for old in &p.domains {
        if !n.domains.iter().any(|d| d.domain == old.domain) {
            parts.push(trf("Removed @{domain} domain access", &[("domain", &old.domain)]));
        }
    }

    // Links.
    for l in &n.links {
        let role = role_word(l.role);
        match p.links.iter().find(|old| old.id == l.id) {
            None => {
                parts.push(trf("Created {role} link #{link}", &[("role", &role), ("link", &l.id)]));
            }
            Some(old) => {
                if !old.revoked && l.revoked {
                    parts.push(trf("Revoked {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                }
                if old.expires_ms != l.expires_ms {
                    if l.expires_ms.is_none() {
                        parts.push(trf("Set {role} link #{link} to never expire", &[("role", &role), ("link", &l.id)]));
                    } else {
                        parts.push(trf("Updated expiry on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    }
                }
                if old.has_password != l.has_password || (l.has_password && old.secret_hash != l.secret_hash) {
                    if !old.has_password && l.has_password {
                        parts.push(trf("Set password on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    } else if old.has_password && !l.has_password {
                        parts.push(trf("Removed password on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    } else {
                        parts.push(trf("Changed password on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    }
                }
                if old.approval != l.approval {
                    if l.approval {
                        parts.push(trf("Enabled approval on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    } else {
                        parts.push(trf("Disabled approval on {role} link #{link}", &[("role", &role), ("link", &l.id)]));
                    }
                }
            }
        }
    }

    if parts.is_empty() {
        tr("Updated access").into_owned()
    } else {
        parts.join("; ")
    }
}

/// Build the verified access activity log for `board` from `access/<board>.log.json`, newest first.
pub fn activity(core: &Core, board: &str) -> Vec<AccessEvent> {
    cut!();
    let Some(current) = record(core, board) else { return Vec::new() };
    let root = current.body.owner_node.clone();
    let log = history(core, board);
    let mut by_rev: BTreeMap<u64, SignedAccess> = BTreeMap::new();
    for rec in log {
        if is_authentic(&rec, board, &root) {
            by_rev.insert(rec.body.rev, rec);
        }
    }
    by_rev.insert(current.body.rev, current.clone());
    // Walk backward from the pinned current record so tampered or broken log prefixes are ignored.
    let mut chain = vec![current];
    loop {
        let head = chain.last().expect("non-empty");
        let Some(prev_rev) = head.body.rev.checked_sub(1) else { break };
        let Some(prev) = by_rev.get(&prev_rev) else { break };
        if verify_next(prev, head).is_err() {
            break;
        }
        chain.push(prev.clone());
    }
    chain.reverse();
    let linked = account_entries(core, board);
    let mut events = Vec::with_capacity(chain.len());
    for (idx, rec) in chain.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|i| chain.get(i));
        events.push(AccessEvent {
            rev: rec.body.rev,
            at_ms: rec.body.at_ms,
            actor: actor_of(prev, rec),
            summary: diff_summary(prev, rec, &linked),
        });
    }
    events.reverse();
    events
}

/// The signed-in account was confirmed by Google on this device: a token is here, or the keeper saw one.
pub(crate) fn confirmed(core: &Core) -> bool {
    core.access.token.is_some() || crate::akey::remembered(core)
}

pub(crate) fn require_token(core: &mut Core) -> Vec<Effect> {
    cut!();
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
    // The shell answers a token request from its cache while that token looks valid here; a refused one does not help.
    if !node.is_empty() && !core.access.token_refused {
        core.access.token_asked = true;
        vec![Effect::Auth(auth::Out::Token { nonce: identity_nonce(&node) })]
    } else {
        vec![Effect::Auth(auth::Out::SignIn)]
    }
}

/// Bumped whenever an access record, request queue or waiting join changes on disk, in any tab.
static SHARED_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The board whose Share dialog opens as soon as a tab has it open, and when that was asked.
static SHARE_NEXT: std::sync::Mutex<Option<(String, u64)>> = std::sync::Mutex::new(None);

/// "Share…" on a closed board: whichever tab opens it shows the Share dialog.
pub(crate) fn share_once_open(core: &Core, board: &str) {
    if let Ok(mut next) = SHARE_NEXT.lock() { *next = Some((board.into(), core.device.now_ms())); }
}

fn show_share_next(core: &mut Core) -> Vec<Effect> {
    if core.board.is_none() || core.dialog.is_some_and(|d| d != crate::ui::Panel::Library) { return Vec::new(); }
    let Ok(mut next) = SHARE_NEXT.lock() else { return Vec::new() };
    let Some((board, at)) = next.as_ref() else { return Vec::new() };
    if core.board_id.as_deref() != Some(board.as_str()) { return Vec::new(); }
    let late = core.device.now_ms().saturating_sub(*at) >= TAB_REPLY_MS;
    *next = None;
    if late { return Vec::new(); }
    core.popover = None;
    core.access.share_board = None;
    core.dialog = Some(crate::ui::Panel::Share);
    vec![Effect::View]
}

fn touch() {
    SHARED_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A join this device asked for and has no answer to (`access/<board>.waiting.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WaitingJoin {
    pub(crate) board: String,
    pub(crate) link: String,
    pub(crate) asked_ms: u64,
    /// Email of the account that asked; empty for a guest without one.
    #[serde(default)]
    pub(crate) account: String,
}

fn waiting_path(board: &str) -> String { format!("access/{board}.waiting.json") }

fn saved_waiting(core: &Core, board: &str) -> Option<WaitingJoin> {
    serde_json::from_slice::<WaitingJoin>(&core.store.read(&waiting_path(board))?).ok()
        .filter(|w| w.board == board)
}

/// Remember a join that was just asked, keeping the time of the first ask.
pub(crate) fn note_waiting(core: &mut Core, board: &str, link: &str) {
    cut!();
    if !crate::sync::valid_board_id(board) { return; }
    let asked_ms = saved_waiting(core, board).map_or_else(|| core.device.now_ms(), |w| w.asked_ms);
    let account = core.auth.user.as_ref().map(|u| u.email.clone()).unwrap_or_default();
    let entry = WaitingJoin { board: board.into(), link: link.into(), asked_ms, account };
    if let Ok(bytes) = serde_json::to_vec(&entry)
        && core.store.write(&waiting_path(board), &bytes).is_ok()
    {
        core.access.noted_waiting.insert(board.into());
        touch();
    }
}

fn forget_waiting(core: &mut Core, board: &str) {
    core.access.noted_waiting.remove(board);
    if core.store.exists(&waiting_path(board)) && core.store.remove(&waiting_path(board)).is_ok() {
        touch();
    }
}

/// A pending join was cancelled or declined: neither the row nor its saved link stays.
pub(crate) fn drop_waiting(core: &mut Core, board: &str) {
    cut!();
    if !crate::sync::valid_board_id(board) { return; }
    forget_waiting(core, board);
    let _ = core.store.remove(&join_link_path(board));
}

/// The account left this device: its waiting joins go with it.
pub(crate) fn forget_all_waiting(core: &mut Core) {
    cut!();
    for name in core.store.list("access") {
        if let Some(board) = name.strip_suffix(".waiting.json") {
            forget_waiting(core, board);
        }
    }
}

/// Cancel a join from anywhere, live in this tab or only saved on disk.
pub(crate) fn cancel_join(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let current = core.board_id.as_deref() == Some(board) && core.waiting_for_access();
    core.access.notice.remove(board);
    core.access.sign_in.remove(board);
    core.access.auto_open.remove(board);
    core.access.password_required.remove(board);
    core.access.password_error.remove(board);
    core.access.link_url_secrets.remove(board);
    let link = saved_waiting(core, board).map(|w| w.link);
    if link.is_some() && core.access.resume_link == link {
        core.access.resume_link = None;
    }
    let mut effects = if core.access.pending.contains_key(board) {
        crate::sync::leave(core, board)
    } else {
        Vec::new()
    };
    drop_waiting(core, board);
    if current {
        crate::library::release_writer(core, board);
        core.board = None;
        core.board_id = None;
        core.selection.clear();
        core.popover = None;
        effects.push(Effect::BoardChanged);
    }
    effects.push(Effect::View);
    effects
}

/// Another tab changed what is saved: take its newer records (and pass them on to the peers of this tab),
/// and end joins it cancelled.
fn adopt_saved(core: &mut Core) -> Vec<Effect> {
    let epoch = SHARED_EPOCH.load(std::sync::atomic::Ordering::Relaxed);
    if core.access.seen_epoch == epoch { return Vec::new(); }
    core.access.seen_epoch = epoch;
    let mut effects = Vec::new();
    let newer: Vec<(SignedAccess, SignedAccess)> = core.access.records.iter()
        .filter_map(|(board, cached)| {
            let saved = saved_record(core, board).filter(|r| r.body.rev > cached.body.rev)?;
            Some((cached.clone(), verified_record(core, board, saved)?))
        })
        .collect();
    for (before, saved) in newer {
        let board = saved.body.board.clone();
        core.access.records.insert(board.clone(), saved.clone());
        prune_requests(core, &board);
        if core.sync.sessions.contains_key(&board) {
            effects.extend(broadcast(core, &before, saved));
            effects.extend(crate::keep::reconcile(core, &board));
        }
    }
    let cancelled: Vec<String> = core.access.noted_waiting.iter()
        .filter(|board| core.access.pending.contains_key(*board) && !core.store.exists(&waiting_path(board)))
        .cloned()
        .collect();
    for board in cancelled {
        if has_device_access(core, &board) {
            // Not cancelled but let in, in another tab: that one has the board.
            core.access.noted_waiting.remove(&board);
            core.access.pending.remove(&board);
            core.access.sign_in.remove(&board);
            core.access.auto_open.remove(&board);
            effects.push(Effect::View);
        } else {
            effects.extend(cancel_join(core, &board));
        }
    }
    // Requests this tab only remembers: another one may have answered them.
    let idle: Vec<String> = core.access.requests_loaded.iter().filter(|b| !core.sync.sessions.contains_key(*b)).cloned().collect();
    for board in idle {
        core.access.requests.remove(&board);
        core.access.request_meta.remove(&board);
        core.access.requests_loaded.remove(&board);
        load_requests(core, &board);
    }
    effects
}

/// What [`shared_list`] reads from disk.
struct Scan {
    boards: Vec<(SignedAccess, Vec<PersistedRequest>)>,
    waiting: Vec<WaitingJoin>,
}

fn scan(core: &Core) -> std::rc::Rc<Scan> {
    let key = (SHARED_EPOCH.load(std::sync::atomic::Ordering::Relaxed), crate::library::catalog_epoch());
    if let Some((cached, scan)) = core.access.scan.borrow().as_ref()
        && *cached == key
    {
        return scan.clone();
    }
    let mut boards = Vec::new();
    let mut waiting = Vec::new();
    for name in core.store.list("access") {
        if let Some(board) = name.strip_suffix(".waiting.json") {
            waiting.extend(saved_waiting(core, board));
        } else if let Some(board) = name.strip_suffix(".json")
            && crate::sync::valid_board_id(board)
            && let Some(record) = saved_record(core, board).and_then(|r| verified_record(core, board, r))
            && record.body.board == board
        {
            let requests = core.store.read(&requests_path(board))
                .and_then(|bytes| serde_json::from_slice::<Vec<PersistedRequest>>(&bytes).ok())
                .unwrap_or_default();
            boards.push((record, requests));
        }
    }
    let scan = std::rc::Rc::new(Scan { boards, waiting });
    *core.access.scan.borrow_mut() = Some((key, scan.clone()));
    scan
}

/// Someone asking to join a board this account may manage.
#[derive(Clone, Debug)]
pub(crate) struct AskingEntry {
    pub(crate) board: String,
    pub(crate) node: String,
    pub(crate) name: String,
    pub(crate) email: String,
    /// Came through a link without a verified account.
    pub(crate) guest: bool,
    pub(crate) upgrade: bool,
    /// What "Let in" gives.
    pub(crate) role: Role,
    pub(crate) at_ms: u64,
}

/// A board this account shares, or one shared with it.
#[derive(Clone, Debug)]
pub(crate) struct SharedEntry {
    pub(crate) board: String,
    /// The owner, the members and the guests, as `(name, email)`.
    pub(crate) people: Vec<(String, String)>,
    /// A link still admits people.
    pub(crate) link: bool,
    pub(crate) owner: String,
    /// This person's role.
    pub(crate) role: Role,
    /// Owner device to dial when the board is not on this device.
    pub(crate) owner_node: String,
}

/// Everything behind the `Shared` list of `Your boards`, for the signed-in person only.
#[derive(Clone, Debug, Default)]
pub(crate) struct SharedList {
    pub(crate) asking: Vec<AskingEntry>,
    pub(crate) waiting: Vec<WaitingJoin>,
    pub(crate) by_me: Vec<SharedEntry>,
    pub(crate) with_me: Vec<SharedEntry>,
}

impl SharedList {
    pub(crate) fn is_empty(&self) -> bool {
        self.asking.is_empty() && self.waiting.is_empty() && self.by_me.is_empty() && self.with_me.is_empty()
    }
}

/// This person's live role in `record`: a member entry counts only for the account it names.
pub(crate) fn my_role(core: &Core, record: &SignedAccess, now: u64) -> Option<Role> {
    let me = core.device.node_id();
    if let Some(member) = record.body.members.iter().find(|m| m.nodes.contains(&me)) {
        let user = core.auth.user.as_ref()?;
        // A record made before the first sign-in names no address.
        let same = (member.email.is_empty() || member.email.eq_ignore_ascii_case(&user.email))
            && (member.sub.is_empty() || user.sub.is_empty() || member.sub == user.sub);
        return (same && !member_expired(member, now)).then_some(member.role);
    }
    record.body.guests.iter().find(|g| g.node == me && !guest_expired(g, now)).map(|g| g.role)
}

/// The boards, requests and waiting joins of the signed-in person. Cheap to call on every frame: the disk
/// is read again only after something changed.
pub(crate) fn shared_list(core: &Core) -> SharedList {
    cut!();
    let scan = scan(core);
    let now = core.device.now_ms();
    let me = core.device.node_id();
    let mut list = SharedList::default();
    let mut admitted = BTreeSet::new();
    for (record, requests) in &scan.boards {
        let body = &record.body;
        let Some(role) = my_role(core, record, now) else { continue };
        admitted.insert(body.board.as_str());
        let before = list.asking.len();
        if matches!(role, Role::Owner | Role::Manager) && can_manage_at(record, &me, now) {
            for request in requests {
                let meta = (request.at_ms, request.upgrade, request.requested_role);
                if stale_request(Some(record), &request.node, Some(meta), now)
                    || answered(&body.board, &request.node, now) { continue; }
                list.asking.push(AskingEntry {
                    board: body.board.clone(),
                    node: request.node.clone(),
                    name: request_name(&request.user, request.verified),
                    email: request.user.email.clone(),
                    role: if request.upgrade || request.link.is_some() { request.requested_role } else { Role::Editor },
                    guest: request.link.is_some() && !request.verified,
                    upgrade: request.upgrade,
                    at_ms: request.at_ms,
                });
            }
        }
        let mut people: Vec<(String, String)> = body.members.iter()
            .filter(|m| !member_expired(m, now))
            .map(|m| (m.name.clone(), m.email.clone()))
            .collect();
        people.extend(body.guests.iter().filter(|g| !guest_expired(g, now)).map(|g| (g.name.clone(), String::new())));
        let link = body.links.iter().any(|l| {
            !l.revoked && l.expires_ms.is_none_or(|at| at > now) && l.max_uses.is_none_or(|max| l.uses < max)
        });
        let entry = SharedEntry {
            board: body.board.clone(),
            people,
            link,
            owner: owner_of(body).map(|m| display_name(&m.name, &m.email)).unwrap_or_default(),
            role,
            owner_node: body.owner_node.clone(),
        };
        if role != Role::Owner {
            list.with_me.push(entry);
        } else if entry.people.len() > 1 || entry.link || list.asking.len() > before {
            list.by_me.push(entry);
        }
    }
    list.asking.sort_by_key(|a| a.at_ms);
    let email = core.auth.user.as_ref().map(|u| u.email.as_str()).unwrap_or_default();
    list.waiting = scan.waiting.iter()
        .filter(|w| !admitted.contains(w.board.as_str())
            && (w.account.is_empty() || w.account.eq_ignore_ascii_case(email)))
        .cloned()
        .collect();
    list.waiting.sort_by_key(|w| w.asked_ms);
    list
}

/// Forget what this core cached of `board`, so an answer given from the list starts from what is saved
/// (another tab may have hosted the board since).
pub(crate) fn reread(core: &mut Core, board: &str) {
    cut!();
    core.access.records.remove(board);
    core.access.requests.remove(board);
    core.access.request_meta.remove(board);
    core.access.requests_loaded.remove(board);
    let mine = role_key(board, "");
    core.access.request_roles.retain(|key, _| !key.starts_with(&mine));
}

/// Name of someone who asks. Anyone can type a name on a link: those say so.
pub(crate) fn request_name(user: &auth::User, verified: bool) -> String {
    let name = display_name(&user.name, &user.email);
    if verified { name } else if name.trim().is_empty() { tr("Guest").into_owned() } else { format!("{name} ({})", tr("Guest")) }
}

/// An answer given in the Shared list while another tab has the board: only that tab can deliver it.
struct Answer { board: String, node: String, let_in: Option<Role>, at_ms: u64 }
static ANSWERS: std::sync::Mutex<Vec<Answer>> = std::sync::Mutex::new(Vec::new());
/// Joins that wait in the background of a tab, and when that tab last said so.
static WAITING_TABS: std::sync::Mutex<BTreeMap<String, u64>> = std::sync::Mutex::new(BTreeMap::new());
/// How long another tab may take (it ticks once a second).
const TAB_REPLY_MS: u64 = 10_000;

/// Answer a request from the Shared list: here when the board is closed, else in the tab that has it open.
pub(crate) fn answer_request(core: &mut Core, board: &str, node: &str, let_in: Option<Role>) -> Result<Vec<Effect>> {
    if core.board_id.as_deref() != Some(board) && crate::hub::open_elsewhere(core, board) {
        let at_ms = core.device.now_ms();
        if let Ok(mut answers) = ANSWERS.lock() {
            answers.push(Answer { board: board.into(), node: node.into(), let_in, at_ms });
        }
        return Ok(vec![Effect::View]);
    }
    if core.board_id.as_deref() != Some(board) { reread(core, board); }
    load_requests(core, board);
    match let_in {
        Some(role) => approve(core, board, node, role),
        None => deny(core, board, node),
    }
}

fn answered(board: &str, node: &str, now: u64) -> bool {
    ANSWERS.lock().is_ok_and(|answers| answers.iter()
        .any(|a| a.board == board && a.node == node && now.saturating_sub(a.at_ms) < TAB_REPLY_MS))
}

/// Give the answers other tabs left for the board open here.
fn take_answers(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let Some(open) = core.board_id.clone().filter(|b| core.sync.sessions.contains_key(b)) else { return Vec::new() };
    let mut mine = Vec::new();
    if let Ok(mut answers) = ANSWERS.lock() {
        let (take, keep) = std::mem::take(&mut *answers).into_iter().partition(|a| a.board == open);
        (mine, *answers) = (take, keep);
    }
    let mut effects = Vec::new();
    for answer in mine {
        if now.saturating_sub(answer.at_ms) >= TAB_REPLY_MS { continue; }
        load_requests(core, &open);
        let result = match answer.let_in {
            Some(role) => approve(core, &open, &answer.node, role),
            None => deny(core, &open, &answer.node),
        };
        effects.extend(result.unwrap_or_else(|error| vec![Effect::Error(error.to_string()), Effect::View]));
    }
    effects
}

/// Whether some tab keeps waiting for `board` in the background: it opens there once this person is let in.
pub(crate) fn waits_in_a_tab(core: &Core, board: &str) -> bool {
    let now = core.device.now_ms();
    WAITING_TABS.lock().is_ok_and(|tabs| tabs.get(board).is_some_and(|at| now.saturating_sub(*at) < TAB_REPLY_MS))
}

fn say_waiting(core: &Core) {
    let now = core.device.now_ms();
    let waits = core.access.auto_open.iter().filter(|b| core.access.pending.contains_key(*b));
    if let Ok(mut tabs) = WAITING_TABS.lock() {
        for board in waits { tabs.insert(board.clone(), now); }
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
        fn remove(&self, name: &str) -> std::io::Result<()> {
            let prefix = format!("{name}/");
            self.0.borrow_mut().retain(|k, _| k != name && !k.starts_with(&prefix));
            Ok(())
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

    /// A dial ticket: the node id followed by one relay URL.
    pub(crate) fn relay_test_ticket(node: &str, url: &str) -> String {
        let mut bytes: Vec<u8> = (0..64).step_by(2).map(|i| u8::from_str_radix(&node[i..i + 2], 16).unwrap()).collect();
        bytes.extend([1, 0, url.len() as u8]);
        bytes.extend(url.bytes());
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn core_with_clock(seed: u8) -> (Core, Rc<Cell<u64>>) {
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut core = Core::new(Box::new(Memory::default()), seed as u64);
        core.set_device(Box::new(TestDevice(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]), clock.clone())));
        core.access.client_id = "app".into();
        core.auth.user = Some(auth::User {
            email: format!("user{seed}@example.com"), name: format!("User {seed}"), ..Default::default()
        });
        // Internet is the default Connection: an open board already has its relay ticket (a relay-less one
        // would block the owner's copy, see `share::owner_copy_blocked`).
        core.sync.ticket = relay_test_ticket(&core.device.node_id(), "https://relay.test/");
        (core, clock)
    }

    pub(crate) fn shared(core: &mut Core, peer: &str, role: Role) -> SignedAccess {
        let owner = core.device.node_id();
        let body = AccessBody {
            board: "board-1".into(), owner_node: owner.clone(), rev: 1,
            members: vec![
                Member { email: "owner@example.com".into(), name: "Owner".into(), role: Role::Owner,
                    nodes: vec![owner], picture: String::new(), expires_ms: None, sub: String::new() },
                Member { email: "peer@example.com".into(), name: "Peer".into(), role,
                    nodes: vec![peer.into()], picture: String::new(), expires_ms: None, sub: String::new() },
            ], ..Default::default()
        };
        let signed = sign(core, body).unwrap();
        save(core, signed.clone()).unwrap();
        signed
    }

    /// [`shared`] with the record's owner signed in, as in the app.
    pub(crate) fn shared_by_me(core: &mut Core, peer: &str, role: Role) {
        shared(core, peer, role);
        core.auth.user.as_mut().unwrap().email = "owner@example.com".into();
    }

    /// The record after `prev`, changed by `edit` and signed by `key`.
    pub(crate) fn signed_with(key: &ed25519_dalek::SigningKey, prev: &SignedAccess, edit: impl FnOnce(&mut AccessBody)) -> SignedAccess {
        let mut body = prev.body.clone();
        body.rev += 1;
        edit(&mut body);
        sign_with_key(&key.to_bytes(), body).unwrap()
    }

    /// [`signed_with`] the device key of `seed`.
    pub(crate) fn signed_by(seed: u8, prev: &SignedAccess, edit: impl FnOnce(&mut AccessBody)) -> SignedAccess {
        signed_with(&ed25519_dalek::SigningKey::from_bytes(&[seed; 32]), prev, edit)
    }

    pub(crate) fn pin(core: &mut Core, board: &str, owner: &str) {
        pin_owner(core, board, owner).unwrap();
    }

    /// A record for board-1 that names `owner` as `owner_node` and lists the device `seed` as the owner, signed by it.
    pub(crate) fn forged_owner_record(seed: u8, owner: &str) -> SignedAccess {
        let me = hex_of(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key().as_bytes());
        sign_with_key(&[seed; 32], AccessBody {
            board: "board-1".into(), owner_node: owner.into(), rev: 1,
            members: vec![Member { email: "x@example.com".into(), name: "X".into(), role: Role::Owner,
                nodes: vec![me], picture: String::new(), expires_ms: None, sub: String::new() }], ..Default::default()
        }).unwrap()
    }

    /// The signed and serialised access types stay byte for byte (keeper spec section 2, item 3).
    fn frozen_body() -> AccessBody {
        AccessBody {
            board: "board-1".into(), owner_node: "aa".repeat(32), rev: 3,
            members: vec![Member { email: "o@example.com".into(), name: "O".into(), role: Role::Owner,
                nodes: vec!["aa".repeat(32)], picture: String::new(), expires_ms: None, sub: String::new() }],
            links: vec![Link { id: "l1".into(), role: Role::Editor, approval: false, expires_ms: Some(5), max_uses: None,
                uses: 1, secret_hash: "ff".into(), revoked: false, has_password: false }],
            guests: vec![Guest { node: "bb".repeat(32), name: "G".into(), role: Role::Viewer, link: "l1".into(), expires_ms: None }],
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
                nodes: vec![owner.clone()], picture: String::new(), expires_ms: None, sub: String::new() }], ..Default::default()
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
                    nodes: vec![owner_node.clone()], picture: String::new(), expires_ms: None, sub: String::new() },
                Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                    nodes: vec![guest_node.clone()], picture: String::new(), expires_ms: None, sub: String::new() },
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
                nodes: vec![node], picture: String::new(), expires_ms: None, sub: String::new() }], ..Default::default()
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
                    nodes: vec![attacker_node.clone()], picture: String::new(), expires_ms: None, sub: String::new() },
                Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                    nodes: vec![guest_node], picture: String::new(), expires_ms: None, sub: String::new() },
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
                nodes: vec![owner_node.clone()], picture: String::new(), expires_ms: None, sub: String::new() },
            Member { email: "guest@example.com".into(), name: "Guest".into(), role: Role::Editor,
                nodes: vec![guest_node], picture: String::new(), expires_ms: None, sub: String::new() },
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

    pub(crate) fn token_claims(core: &Core, claims: serde_json::Value) -> String {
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
        let mut core = core(7);
        let node = core.device.node_id();
        let good = token(&core, &node);
        assert_eq!(verify_local_identity(&mut core, &good).unwrap().email, "guest@example.com");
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
            let tok = token_claims(&core, bad);
            assert!(verify_local_identity(&mut core, &tok).is_err());
        }
        let mut bad = base.clone();
        bad["iat"] = serde_json::json!(1_000_101);
        bad["exp"] = serde_json::json!(1_000_100);
        let tok = token_claims(&core, bad);
        assert!(verify_local_identity(&mut core, &tok).is_err());
        let mut tampered = good.into_bytes();
        let last = tampered.len() - 10;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert!(verify_local_identity(&mut core, &String::from_utf8(tampered).unwrap()).is_err());

        // An unknown kid pauses authentication, fetches once and resumes after the certs arrive.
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
    fn certs_fetch_failure_allows_user_retry_but_keeps_unsolicited_throttle() {
        let mut core = core(7);
        let node = core.device.node_id();
        let good = token(&core, &node);
        let certs = core.store.read("sync/google-certs.json").unwrap();
        core.store.write("sync/google-certs.json", br#"{"keys":[]}"#).unwrap();
        core.auth.user.as_mut().unwrap().email = "guest@example.com".into();
        let incoming = auth::In::Token { nonce: identity_nonce(&node), token: good };

        // First fetch fails.
        assert_eq!(auth::on_auth(&mut core, incoming.clone()), vec![Effect::Auth(auth::Out::FetchCerts)]);
        let failed = auth::on_auth(&mut core, auth::In::Failed("network".into()));
        assert!(failed.iter().any(|e| matches!(e, Effect::Error(_))));

        // Unsolicited peer fetch stays throttled within CERTS_RETRY_MS.
        assert!(fetch_certs(&mut core).is_empty());

        // User-initiated retry immediately emits FetchCerts and succeeds when certs arrive.
        assert_eq!(auth::on_auth(&mut core, incoming), vec![Effect::Auth(auth::Out::FetchCerts)]);
        let ok = auth::on_auth(&mut core, auth::In::Certs(certs));
        assert!(!ok.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.access.token.is_some());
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
                let id = res.unwrap_or_else(|e| panic!("expected aud {aud:?} to pass, got {e:#}"));
                assert_eq!(id.user.sub, "peer-sub");
                assert_eq!(id.user.email, "peer@example.com");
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

    /// A guest signed in with an account link, waiting for the owner; its Google token ends at `exp` (seconds).
    fn account_guest(owner: &Core, seed: u8, exp: i64) -> Core {
        let mut guest = core(seed);
        guest.caps = crate::caps::Capabilities::web_editor();
        guest.auth.user = Some(auth::User { sub: "guest-sub".into(), email: "guest@example.com".into(), name: "Guest".into(), picture: String::new() });
        let now = (guest.device.now_ms() / 1000) as i64;
        guest.access.token = Some(token_claims(owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app", "iat": now, "exp": now + 3600,
            "nonce": identity_nonce(&guest.device.node_id()), "email": "guest@example.com", "email_verified": true, "sub": "guest-sub"
        })));
        crate::sync::open_link(&mut guest, &crate::sync::make_link("board-1", Some(&owner.device.node_id())));
        assert!(guest.access.pending.contains_key("board-1"), "a usable token joins without asking");
        let kept = token_claims(owner, serde_json::json!({ "exp": exp }));
        guest.access.token = Some(kept);
        guest
    }

    fn sign_in_card(core: &Core) -> bool {
        crate::panels::share::build(core).is_some_and(|tree| tree.find("share:signin-card").is_some())
    }

    #[test]
    fn a_join_whose_sign_in_ran_out_offers_one_click_and_goes_on_with_the_new_token() {
        let owner = core(7);
        let mut guest = account_guest(&owner, 8, 1);
        let node = guest.device.node_id();
        // The owner comes online after the token ended: nothing goes out that they would refuse.
        let effects = peer_seen(&mut guest, "board-1", &owner.device.node_id());
        assert!(!effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Access { .. }))), "{effects:?}");
        assert!(guest.access.token.is_none() && guest.auth.user.is_some());
        assert!(sign_in_card(&guest), "signed in on screen, yet it asks for the sign-in it needs");
        let state = guest.ui_state(false, false);
        let effects = guest.dispatch(crate::Event::Ui(crate::ui::Panel::Share, "share:sign-in".into(), crate::ui::Value::Click), &state);
        let nonce = identity_nonce(&node);
        assert!(effects.contains(&Effect::Auth(auth::Out::Token { nonce: nonce.clone() })), "{effects:?}");
        guest.access.client_id = "app".into();
        let fresh = token(&owner, &node);
        guest.store.write("sync/google-certs.json", &owner.store.read("sync/google-certs.json").unwrap()).unwrap();
        let effects = auth::on_auth(&mut guest, auth::In::Token { nonce, token: fresh });
        assert!(guest.access.pending.contains_key("board-1") && !sign_in_card(&guest), "the join goes on by itself");
        let request = sent_to(&effects, &owner.device.node_id());
        assert!(matches!(serde_json::from_slice::<Message>(&request).unwrap(), Message::Request { .. }));
    }

    #[test]
    fn an_owner_who_cannot_confirm_the_account_leads_to_a_new_sign_in_not_a_dead_end() {
        // `None`: an owner whose app marks the reason; else an older one that answers in its own language.
        for old_text in [None, Some("en"), Some("fr")] {
            let mut owner = core(7);
            shared(&mut owner, "existing-peer", Role::Viewer);
            // The guest's clock is behind: only the owner sees that the token ended.
            let mut guest = account_guest(&owner, 8, 1_000_000_000_000);
            let (node, sender) = (guest.device.node_id(), owner.device.node_id());
            let request = sent_to(&peer_seen(&mut guest, "board-1", &sender), &sender);
            let mut reply = sent_to(&on_message(&mut owner, "board-1", &node, &request).unwrap(), &node);
            if let Some(lang) = old_text {
                let mut old: serde_json::Value = serde_json::from_slice(&reply).unwrap();
                let denied = old["denied"].as_object_mut().unwrap();
                denied.remove("sign_in").expect("the reason is marked");
                if lang == "fr" {
                    let fr: BTreeMap<String, String> = serde_json::from_str(include_str!("../locales/fr.json")).unwrap();
                    denied["reason"] = fr[denied["reason"].as_str().unwrap()].clone().into();
                }
                reply = serde_json::to_vec(&old).unwrap();
            }
            on_message(&mut guest, "board-1", &sender, &reply).unwrap();
            assert!(guest.access.token.is_none(), "the refused token is never sent again");
            assert!(sign_in_card(&guest));
            let state = guest.ui_state(false, false);
            let effects = guest.dispatch(crate::Event::Ui(crate::ui::Panel::Share, "share:sign-in".into(), crate::ui::Value::Click), &state);
            assert!(effects.contains(&Effect::Auth(auth::Out::SignIn)), "a new sign-in, not the shell's cached token: {effects:?}");
        }
    }

    #[test]
    fn joins_in_the_background_ask_for_one_sign_in_and_all_go_on_after_it() {
        let owner = core(7);
        let sender = owner.device.node_id();
        let mut guest = account_guest(&owner, 8, 1);
        guest.access.pending.insert("board-2".into(), Pending {
            owner: sender.clone(), since: 0, asked_at: None, approval_confirmed: false, retried: false, grant: None,
        });
        (guest.board_id, guest.dialog) = (None, None);
        peer_seen(&mut guest, "board-1", &sender);
        peer_seen(&mut guest, "board-2", &sender);
        assert!(guest.dialog.is_none(), "no dialog over other work");
        let nonce = identity_nonce(&guest.device.node_id());
        assert!(auth::retry(&mut guest).contains(&Effect::Auth(auth::Out::Token { nonce: nonce.clone() })));
        // One owner went away meanwhile: that join waits for the next connection.
        peer_down(&mut guest, "board-2", &sender);
        guest.access.client_id = "app".into();
        let fresh = token(&owner, &guest.device.node_id());
        guest.store.write("sync/google-certs.json", &owner.store.read("sync/google-certs.json").unwrap()).unwrap();
        let effects = auth::on_auth(&mut guest, auth::In::Token { nonce, token: fresh });
        let asked = |fx: &[Effect]| fx.iter().filter_map(|e| match e {
            Effect::Net(net::Out::Access { board, .. }) => Some(board.clone()),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(asked(&effects), ["board-1"]);
        assert_eq!(asked(&peer_seen(&mut guest, "board-2", &sender)), ["board-2"]);
    }

    #[test]
    fn another_account_never_continues_what_the_last_one_opened() {
        let owner = core(7);
        let link = crate::sync::make_link("board-1", Some(&owner.device.node_id()));
        let user = |mail: &str| auth::User { sub: mail.into(), email: mail.into(), name: "Guest".into(), picture: String::new() };
        for (shared_first, next) in [(false, None), (true, None), (false, Some(user("b@example.com")))] {
            let mut guest = core(8);
            guest.auth.user = Some(user("a@example.com"));
            guest.access.token = None;
            crate::sync::open_link(&mut guest, &link);
            assert!(guest.access.resume_link.is_some() && guest.access.token_asked);
            // A sibling tab signs out or in as someone else; the two reports may come in either order.
            if shared_first { auth::apply_shared(&mut guest, next.clone(), "app"); }
            auth::on_auth(&mut guest, auth::In::Status { user: next.clone(), client_id: "app".into() });
            auth::apply_shared(&mut guest, next, "app");
            assert!(guest.access.resume_link.is_none() && !guest.access.token_asked && !guest.auth.busy);
            assert!(guest.access.pending.is_empty() && guest.access.sign_in.is_empty());
        }
    }

    #[test]
    fn a_status_that_arrives_while_a_link_waits_for_its_token_starts_no_second_sign_in() {
        let owner = core(7);
        let link = crate::sync::make_link("board-1", Some(&owner.device.node_id()));
        let user = auth::User { sub: "guest-sub".into(), email: "guest@example.com".into(), name: "Guest".into(), picture: String::new() };
        for account in [Some(user), None] {
            // A tab that just opened: the stored account is not known yet.
            let mut guest = core(8);
            (guest.auth.user, guest.access.token) = (None, None);
            let asks = |effects: &[Effect]| effects.iter().filter(|e| matches!(e, Effect::Auth(auth::Out::Token { .. } | auth::Out::SignIn))).count();
            assert_eq!(asks(&crate::sync::open_link(&mut guest, &link)), 1);
            let effects = auth::on_auth(&mut guest, auth::In::Status { user: account, client_id: "app".into() });
            assert_eq!(asks(&effects), 0, "one browser page, not two");
            assert_eq!(guest.access.resume_link.as_deref(), Some(link.as_str()));
            let node = guest.device.node_id();
            let fresh = token(&guest, &node);
            auth::on_auth(&mut guest, auth::In::Token { nonce: identity_nonce(&node), token: fresh });
            assert!(guest.access.pending.contains_key("board-1") && !guest.auth.busy, "the join goes on after the sign-in");
        }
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
            nodes: vec!["e-node".into()], picture: String::new(), expires_ms: None, sub: String::new() });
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
    fn a_board_is_given_from_the_delete_question_and_taken_on_the_board() {
        use crate::ui::{Panel, Value, Widget};
        let mut owner = core(7);
        let mut heir = core(8);
        heir.auth.user = Some(auth::User { email: "peer@example.com".into(), name: "Peer".into(), ..Default::default() });
        shared(&mut owner, &heir.device.node_id(), Role::Editor);
        crate::library::persist_snapshot(&owner, "board-1", "Mood", &crate::doc::Board::from_items("Mood", vec![], 1).unwrap().snapshot().unwrap()).unwrap();
        crate::library::invalidate_cache(&owner);
        let press = |core: &mut Core, id: &str| crate::panels::devices::handle(core, id, Value::Click).unwrap();
        crate::panels::devices::ask_delete(&mut owner, "board-1");
        press(&mut owner, "devices:delete:give");
        let ask = |core: &Core| match core.panel(Panel::Devices).unwrap().find("devices:give:ask").unwrap().widget.clone() {
            Widget::ActionButton { disabled, .. } => !disabled,
            _ => unreachable!(),
        };
        assert!(!ask(&owner), "nobody chosen yet");
        press(&mut owner, "devices:give:to:peer@example.com");
        assert!(ask(&owner));
        press(&mut owner, "devices:give:ask");
        assert_eq!(offered_to(&owner, "board-1").as_deref(), Some("Peer"));

        let offered = record(&owner, "board-1").unwrap();
        save_trusted(&mut heir, &owner, offered);
        heir.board = Some(crate::doc::Board::from_items("Mood", vec![], 2).unwrap());
        heir.board_id = Some("board-1".into());
        let alert = |core: &Core| core.panel(Panel::Toasts).is_some_and(|t| t.find("toasts:board-offer").is_some());
        assert!(alert(&heir));
        crate::panels::toasts::handle(&mut heir, "toasts:board-offer:take", Value::Click);
        let after = record(&heir, "board-1").unwrap();
        assert!(is_owner(&after, &heir.device.node_id()) && !alert(&heir));
        // The one who gave it hears that it was taken.
        save(&mut owner, after).unwrap();
        assert_eq!(owner.sync.toasts.items.last().unwrap().title, "Peer owns Mood now");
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

    fn core_with_store(seed: u8, store: Memory, clock: Rc<Cell<u64>>) -> Core {
        let mut core = Core::new(Box::new(store), seed as u64);
        core.set_device(Box::new(TestDevice(ed25519_dalek::SigningKey::from_bytes(&[seed; 32]), clock)));
        core.access.client_id = "app".into();
        core.auth.user = Some(auth::User {
            sub: format!("sub-{seed}"),
            email: format!("user{seed}@example.com"),
            name: format!("User {seed}"),
            picture: String::new(),
        });
        core
    }

    fn click(core: &mut Core, id: &str) -> Vec<Effect> {
        crate::panels::library::handle(core, id, crate::ui::Value::Click)
    }

    /// The `Shared` tab of `Your boards`, as the shells get it.
    fn shared_tab(core: &mut Core) -> crate::ui::Node {
        crate::panels::library::handle(core, "library:tab", crate::ui::Value::Text("shared".into()));
        crate::panels::library::build(core).unwrap()
    }

    /// Make Mai the signed-in owner of a library board that is not open.
    fn closed_own_board(core: &mut Core) -> String {
        core.auth.user.as_mut().unwrap().email = "mai@example.com".into();
        crate::library::create_fixture(core, "Moodboard", vec![]);
        let board = core.board_id.take().unwrap();
        crate::library::release_writer(core, &board);
        core.board = None;
        fixture_owner(core, &board, &[]).unwrap();
        board
    }

    #[test]
    fn an_auto_saved_board_is_not_shared() {
        let store = Memory::default();
        let mut owner = core_with_store(60, store, Rc::new(Cell::new(1_000_100_000)));
        let board = closed_own_board(&mut owner);
        assert!(shared_list(&owner).is_empty(), "the owner record of online saving alone");
        assert!(shared_tab(&mut owner).find("library:shared:empty:help").is_some());
        invite(&mut owner, &board, "friend@example.com", Role::Editor).unwrap();
        assert_eq!(shared_list(&owner).by_me.len(), 1, "the invite refreshes the cached list");
        assert!(shared_tab(&mut owner).find(&format!("board:{board}")).is_some());
        owner.auth.user = None;
        assert!(shared_list(&owner).is_empty(), "nothing of the account after sign-out");
    }

    #[test]
    fn an_answer_from_the_list_is_given_by_the_tab_that_has_the_board_open() {
        for let_in in [true, false] {
            let seed = if let_in { 65 } else { 66 };
            let (store, clock) = (Memory::default(), Rc::new(Cell::new(1_000_100_000)));
            let mut host = core_with_store(seed, store.clone(), clock.clone());
            let board = closed_own_board(&mut host);
            crate::library::open(&mut host, &board);
            host.sync.sessions.insert(board.clone(), Default::default());
            let node = core(67).device.node_id();
            let tok = token(&host, &node);
            let ask = Message::Request { token: tok, approval_status: true };
            on_message(&mut host, &board, &node, &serde_json::to_vec(&ask).unwrap()).unwrap();

            let mut home = core_with_store(seed, store.clone(), clock.clone());
            home.auth.user.as_mut().unwrap().email = "mai@example.com".into();
            crate::hub::on_in(&mut home, crate::hub::In::Role { lead: false, others: true, open: vec![board.clone()] });
            shared_tab(&mut home);
            let verb = if let_in { "let-in" } else { "decline" };
            let effects = click(&mut home, &format!("library:shared:{verb}:{board}:{node}"));
            assert!(!effects.iter().any(|e| matches!(e, Effect::Net(_))), "this tab cannot deliver it");
            assert!(shared_list(&home).asking.is_empty(), "the row goes at once");
            let effects = tick_pending(&mut host);
            let sent = effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Access { node: to, .. }) if *to == node));
            assert!(sent, "{effects:?}");
            assert_eq!(role_of(&record(&host, &board).unwrap(), &node), let_in.then_some(Role::Editor), "the role the row names");
            assert!(host.access.requests.get(&board).is_none_or(BTreeMap::is_empty));
            clock.set(clock.get() + TAB_REPLY_MS);
            tick_pending(&mut home);
            assert!(shared_list(&home).asking.is_empty(), "answered for good");
        }
    }

    #[test]
    fn a_join_that_waits_in_one_tab_is_not_opened_twice_and_ends_quietly_when_let_in() {
        let owner = core(7);
        let (store, clock) = (Memory::default(), Rc::new(Cell::new(1_000_100_000)));
        let mut first = core_with_store(68, store.clone(), clock.clone());
        first.access.token = Some("tok".into());
        let link = crate::sync::make_link("two-tabs", Some(&owner.device.node_id()));
        crate::sync::open_link(&mut first, &link);
        first.access.auto_open.insert("two-tabs".into());
        tick_pending(&mut first);
        let mut second = core_with_store(68, store.clone(), clock.clone());
        shared_tab(&mut second);
        let effects = click(&mut second, "library:shared:continue:two-tabs");
        assert!(!effects.iter().any(|e| matches!(e, Effect::OpenIntent(_))), "the first tab still waits");
        clock.set(clock.get() + TAB_REPLY_MS);
        let effects = click(&mut second, "library:shared:continue:two-tabs");
        assert!(effects.iter().any(|e| matches!(e, Effect::OpenIntent(_))), "that tab is gone");
    }

    #[test]
    fn the_same_person_asking_for_two_boards_gets_the_role_of_each() {
        let mut owner = core(69);
        owner.access.request_roles.insert(role_key("board-a", "n"), Role::Editor);
        let user = auth::User { name: "boss@example.com".into(), ..Default::default() };
        owner.access.requests.entry("board-b".into()).or_default().insert("n".into(), Request { node: "n".into(), user: user.clone(), link: Some("l".into()), verified: false });
        owner.access.request_meta.entry("board-b".into()).or_default().insert("n".into(), RequestMeta { requested_role: Role::Viewer, upgrade: false, at_ms: 1 });
        assert_eq!(crate::panels::share::request_role(&owner, "board-b", "n"), Role::Viewer);
        assert_eq!(request_name(&user, false), "boss@example.com (Guest)", "a typed name is no address");
    }

    #[test]
    fn a_new_tab_opens_no_sign_in_page_for_a_join_that_waits() {
        let owner = core(7);
        let mut guest = account_guest(&owner, 8, 1);
        peer_seen(&mut guest, "board-1", &owner.device.node_id());
        assert!(joins_wait_for_sign_in(&guest));
        let status = auth::In::Status { user: guest.auth.user.clone(), client_id: "app".into() };
        let effects = auth::on_auth(&mut guest, status.clone());
        assert!(!effects.iter().any(|e| matches!(e, Effect::Auth(auth::Out::Token { .. } | auth::Out::SignIn))), "{effects:?}");
        assert!(effects.iter().any(|e| matches!(e, Effect::Auth(auth::Out::TokenQuiet { .. }))));
        guest.access.token_refused = true;
        auth::on_auth(&mut guest, status);
        assert!(guest.access.token_refused, "still the token an owner refused");
    }

    #[test]
    fn the_demo_library_fills_the_shared_tab() {
        let mut core = core_with_store(64, Memory::default(), Rc::new(Cell::new(1_000_100_000)));
        crate::fixtures::sign_in_demo(&mut core);
        crate::fixtures::home_library(&mut core);
        crate::fixtures::shared_boards(&mut core);
        let list = shared_list(&core);
        assert_eq!((list.asking.len(), list.waiting.len(), list.by_me.len()), (3, 1, 2));
        let tree = crate::panels::library::build(&core).unwrap();
        assert!(tree.find("library:shared:asking").is_some() && tree.find("library:shared:waiting").is_some());
    }

    #[test]
    fn share_in_your_boards_shows_the_dialog_and_opens_the_board_only_for_a_first_link() {
        let mut owner = core_with_store(63, Memory::default(), Rc::new(Cell::new(1_000_100_000)));
        let board = closed_own_board(&mut owner);
        invite(&mut owner, &board, "friend@example.com", Role::Editor).unwrap();
        shared_tab(&mut owner);
        click(&mut owner, &format!("library:shared:share:{board}"));
        assert_eq!((owner.dialog, owner.board_id.as_deref()), (Some(crate::ui::Panel::Share), None), "the dialog, not the board");
        // Its first link needs the board: the tab the shell picks opens it, with the dialog.
        crate::panels::share::tests::internet(&mut owner, true);
        let effects = owner.dispatch(crate::Event::Ui(crate::ui::Panel::Share, "share:links:role".into(), crate::ui::Value::Text("viewer".into())), &Default::default());
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let effects = owner.dispatch(crate::Event::Ui(crate::ui::Panel::Share, "share:copy".into(), crate::ui::Value::Click), &Default::default());
        assert!(effects.iter().any(|e| matches!(e, Effect::OpenIntent(i) if i.source == crate::OpenSource::Board(board.clone()))), "{effects:?}");
        crate::library::open(&mut owner, &board);
        owner.dialog = None;
        tick_pending(&mut owner);
        assert_eq!(owner.dialog, Some(crate::ui::Panel::Share));
        owner.dialog = None;
        tick_pending(&mut owner);
        assert!(owner.dialog.is_none(), "once, not on every tick");
    }

    #[test]
    fn a_request_of_a_closed_board_is_let_in_after_a_restart() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut owner = core_with_store(61, store.clone(), clock.clone());
        let board = closed_own_board(&mut owner);
        let node = core(62).device.node_id();
        let tok = token(&owner, &node);
        let ask = Message::Request { token: tok, approval_status: true };
        on_message(&mut owner, &board, &node, &serde_json::to_vec(&ask).unwrap()).unwrap();

        let mut reloaded = core_with_store(61, store.clone(), clock);
        reloaded.auth.user.as_mut().unwrap().email = "mai@example.com".into();
        let id = format!("{board}:{node}");
        assert!(shared_tab(&mut reloaded).find(&format!("library:shared:row:ask:{id}")).is_some());
        click(&mut reloaded, &format!("library:shared:let-in:{id}"));
        let signed = record(&reloaded, &board).unwrap();
        assert!(role_of(&signed, &node).is_some(), "the signed record admits the device");
        assert!(store.read(&requests_path(&board)).is_none());
        assert!(shared_list(&reloaded).asking.is_empty());
    }

    #[test]
    fn a_waiting_join_survives_a_restart_and_goes_with_its_answer() {
        let owner = core(63).device.node_id();
        let link = crate::sync::make_link("board-1", Some(&owner));
        let clock = Rc::new(Cell::new(1_000_100_000));
        let asked = |store: &Memory| {
            let mut guest = core_with_store(64, store.clone(), clock.clone());
            guest.access.token = Some(token_claims(&guest, serde_json::json!({ "exp": 2_000_000 })));
            crate::sync::open_link(&mut guest, &link);
            save_join_link(&guest, "board-1", &link);
            assert_eq!(shared_list(&guest).waiting.len(), 1);
            guest
        };
        let restarted = |store: &Memory| core_with_store(64, store.clone(), clock.clone());
        let gone = |store: &Memory| store.read(&waiting_path("board-1")).is_none();

        // Restart: listed again, and continuing without a token goes through the sign-in path.
        let store = Memory::default();
        asked(&store);
        let mut again = restarted(&store);
        assert!(shared_tab(&mut again).find("library:shared:continue:board-1").is_some());
        for effect in click(&mut again, "library:shared:continue:board-1") {
            if let Effect::OpenIntent(crate::OpenIntent { source: crate::OpenSource::Link(link), .. }) = effect {
                crate::sync::open_link(&mut again, &link);
            }
        }
        assert_eq!(again.access.resume_link.as_deref(), Some(link.as_str()));
        assert_eq!(shared_list(&again).waiting.len(), 1);
        // Cancelled from the list after the restart.
        click(&mut again, "library:shared:cancel:board-1");
        assert!(gone(&store) && join_link(&again, "board-1").is_none() && again.access.resume_link.is_none());

        // Declined: the session is left.
        let store = Memory::default();
        let mut guest = asked(&store);
        let deny = serde_json::to_vec(&Message::Denied { reason: "no".into(), sign_in: false }).unwrap();
        guest.access.pending.get_mut("board-1").unwrap().approval_confirmed = true;
        on_message(&mut guest, "board-1", &owner, &deny).unwrap();
        assert!(gone(&store) && join_link(&guest, "board-1").is_none());

        // Signed out.
        let store = Memory::default();
        let mut guest = asked(&store);
        auth::sign_out(&mut guest);
        assert!(gone(&store));

        // Admitted.
        let store = Memory::default();
        let mut guest = asked(&store);
        let mut host = core(63);
        let node = guest.device.node_id();
        let signed = shared(&mut host, &node, Role::Editor);
        let admit = serde_json::to_vec(&Message::Record(signed)).unwrap();
        on_message(&mut guest, "board-1", &owner, &admit).unwrap();
        assert!(!guest.access.pending.contains_key("board-1") && gone(&store));
    }

    #[test]
    fn v1_signature_stays_byte_identical_and_need_filters_v2_for_legacy_peers() {
        let mut owner = core(31);
        owner.auth.user.as_mut().unwrap().sub = "owner-sub".into();
        let legacy_peer = core(32).device.node_id();
        let v2_peer = core(33).device.node_id();
        shared(&mut owner, &legacy_peer, Role::Viewer);
        set_peer_share2(&mut owner, "board-1", &legacy_peer, false);
        set_peer_share2(&mut owner, "board-1", &v2_peer, true);
        assert!(peer_has_share2(&owner, "board-1", &v2_peer));
        assert!(!all_peers_share2(&owner, "board-1"));

        // Rev 2: ordinary v1 mutation while a legacy peer is present keeps `at_ms = None` and `sub = ""`.
        invite(&mut owner, "board-1", "bob@example.com", Role::Editor).unwrap();
        let rev2 = record(&owner, "board-1").unwrap();
        assert_eq!(rev2.body.rev, 2);
        assert!(!rev2.body.uses_v2());
        assert_eq!(rev2.body.at_ms, None);
        assert!(rev2.body.members.iter().all(|m| m.sub.is_empty()));
        let raw_v2_json = String::from_utf8(serde_json::to_vec(&rev2.body).unwrap()).unwrap();
        assert!(!raw_v2_json.contains("atMs") && !raw_v2_json.contains("domains") && !raw_v2_json.contains("expiresMs") && !raw_v2_json.contains("hasPassword"));

        // Rev 3: v2 mutation (Commenter) stamps `at_ms`, is withheld from legacy peer on broadcast & peer_seen.
        let fx = invite(&mut owner, "board-1", "carol@example.com", Role::Commenter).unwrap();
        let rev3 = record(&owner, "board-1").unwrap();
        assert_eq!(rev3.body.rev, 3);
        assert!(rev3.body.uses_v2());
        assert!(rev3.body.at_ms.is_some());
        assert!(!fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Access { node, .. }) if node == &legacy_peer)));
        assert!(peer_seen(&mut owner, "board-1", &legacy_peer).is_empty());

        // Rev 4: another v2 mutation (Workspace domain).
        set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Commenter)).unwrap();
        assert_eq!(record(&owner, "board-1").unwrap().body.rev, 4);

        // Message::Need from legacy peer stops before rev 3 (`.take_while`), returning only `[rev 2]`.
        let need = serde_json::to_vec(&Message::Need { since: 1 }).unwrap();
        let legacy_reply = on_message(&mut owner, "board-1", &legacy_peer, &need).unwrap();
        let Message::History(legacy_hist) = serde_json::from_slice(&sent_to(&legacy_reply, &legacy_peer)).unwrap() else {
            panic!("expected History");
        };
        let legacy_revs: Vec<u64> = legacy_hist.iter().map(|r| r.body.rev).collect();
        assert_eq!(legacy_revs, vec![2]);

        // Message::Need from CAP_SHARE2 peer receives `[rev 2, rev 3, rev 4]` (admit v2_peer first).
        let cur = record(&owner, "board-1").unwrap();
        let mut body = cur.body.clone();
        body.members.push(Member {
            email: "v2@example.com".into(), name: "V2".into(), role: Role::Editor,
            nodes: vec![v2_peer.clone()], picture: String::new(), expires_ms: None, sub: String::new(),
        });
        publish(&mut owner, &cur, body).unwrap();
        let v2_reply = on_message(&mut owner, "board-1", &v2_peer, &need).unwrap();
        let Message::History(v2_hist) = serde_json::from_slice(&sent_to(&v2_reply, &v2_peer)).unwrap() else {
            panic!("expected History");
        };
        let v2_revs: Vec<u64> = v2_hist.iter().map(|r| r.body.rev).collect();
        assert_eq!(v2_revs, vec![2, 3, 4, 5]);

        // Once legacy peer leaves and only CAP_SHARE2 peers remain, even v1 mutations stamp `at_ms`.
        clear_peer_share2(&mut owner, "board-1", &legacy_peer);
        assert!(all_peers_share2(&owner, "board-1"));
    }

    #[test]
    fn accept_transfer_clears_expires_ms_verifies_at_ms_and_reconciles_keep() {
        let (mut owner, clock) = core_with_clock(34);
        let (mut heir, _) = core_with_clock(35);
        heir.auth.user = Some(auth::User {
            sub: "heir-sub".into(), email: "peer@example.com".into(), name: "Peer".into(), picture: String::new(),
        });
        let heir_node = heir.device.node_id();
        shared(&mut owner, &heir_node, Role::Editor);
        set_member_expiry(&mut owner, "board-1", "peer@example.com", Some(clock.get() + 60_000)).unwrap();
        assert!(record(&owner, "board-1").unwrap().body.at_ms.is_some());

        transfer(&mut owner, "board-1", "peer@example.com").unwrap();
        let offered = record(&owner, "board-1").unwrap();
        assert_eq!(offered.body.members[1].expires_ms, Some(clock.get() + 60_000));
        save_trusted(&mut heir, &owner, offered.clone());
        assert!(offered_to_me(&heir, "board-1"));

        // Seed a keeper address on heir so `keep::reconcile` runs on `accept_transfer` (no crash, clears expiry).
        let _ = crate::keep::set_keeper(&mut heir, Some(format!("{}@https://relay.example", "11".repeat(32))));
        let _fx = accept_transfer(&mut heir, "board-1").unwrap();
        let after = record(&heir, "board-1").unwrap();
        assert!(verify_next(&offered, &after).is_ok());
        assert!(is_owner(&after, &heir_node));
        let new_owner = after.body.members.iter().find(|m| m.role == Role::Owner).unwrap();
        assert_eq!(new_owner.expires_ms, None, "promoted Owner must have expires_ms cleared");

        // An owner with `expires_ms` set is rejected by `verify_next` and `set_member_expiry`.
        assert!(set_member_expiry(&mut heir, "board-1", "peer@example.com", Some(clock.get() + 60_000)).is_err());
        let mut bad = after.body.clone();
        bad.rev += 1;
        bad.members.iter_mut().find(|m| m.role == Role::Owner).unwrap().expires_ms = Some(clock.get() + 60_000);
        assert!(verify_next(&after, &sign(&heir, bad).unwrap()).is_err());
    }

    #[test]
    fn verify_next_manager_rules_and_commenter_scopes() {
        let (mut owner, clock) = core_with_clock(36);
        let manager = core(37);
        let manager_node = manager.device.node_id();
        let current = shared(&mut owner, &manager_node, Role::Manager);

        // Role scope helpers.
        assert!(Role::Owner.edits_board() && Role::Owner.comments());
        assert!(Role::Manager.edits_board() && Role::Manager.comments());
        assert!(Role::Editor.edits_board() && Role::Editor.comments());
        assert!(!Role::Commenter.edits_board() && Role::Commenter.comments());
        assert!(!Role::Viewer.edits_board() && !Role::Viewer.comments());

        // Manager can add Commenter member with expiry, Commenter guest with expiry, password link, and Workspace domain.
        let mut body = current.body.clone();
        body.rev += 1;
        body.at_ms = Some(clock.get());
        body.members.push(Member {
            email: "c@example.com".into(), name: "C".into(), role: Role::Commenter,
            nodes: vec!["c-node".into()], picture: String::new(), expires_ms: Some(clock.get() + 10_000), sub: "c-sub".into(),
        });
        body.guests.push(Guest {
            node: "g-node".into(), name: "G".into(), role: Role::Commenter, link: "l1".into(),
            expires_ms: Some(clock.get() + 10_000),
        });
        body.links.push(Link {
            id: "l1".into(), role: Role::Commenter, approval: false, expires_ms: LinkExpiry::Days30.expires_at(clock.get()),
            max_uses: None, uses: 0, secret_hash: sha256_hex("sec"), revoked: false, has_password: true,
        });
        body.domains.push(DomainRule { domain: "example.com".into(), role: Role::Commenter });
        let next = sign(&manager, body.clone()).unwrap();
        assert!(verify_next(&current, &next).is_ok());

        // Check `can_write` vs `can_comment` on Commenter vs Viewer vs Editor.
        save(&mut owner, next).unwrap();
        assert!(!can_write(&owner, "board-1", "c-node"));
        assert!(can_comment(&owner, "board-1", "c-node"));
        assert!(!can_write(&owner, "board-1", "g-node"));
        assert!(can_comment(&owner, "board-1", "g-node"));

        // Manager cannot grant Manager in domains/links/guests or set expiry on Owner/Manager.
        let mut bad_domain_role = body.clone();
        bad_domain_role.domains[0].role = Role::Manager;
        assert!(verify_next(&current, &sign(&manager, bad_domain_role).unwrap()).is_err());

        let mut bad_domain_gmail = body.clone();
        bad_domain_gmail.domains[0].domain = "gmail.com".into();
        assert!(verify_next(&current, &sign(&manager, bad_domain_gmail).unwrap()).is_err());

        let mut bad_mgr_exp = body;
        bad_mgr_exp.members[1].expires_ms = Some(clock.get() + 10_000);
        assert!(verify_next(&current, &sign(&manager, bad_mgr_exp).unwrap()).is_err());
    }

    #[test]
    fn link_password_kdf_prompt_retry_and_role_link_defaults() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut owner = core_with_store(38, store.clone(), clock.clone());
        let owner_node = owner.device.node_id();
        shared(&mut owner, "peer", Role::Viewer);

        // `derive_link_auth` determinism & empty passthrough.
        assert_eq!(derive_link_auth("board-1", "l1", "urlsec", ""), "urlsec");
        assert_eq!(derive_link_auth("board-1", "l1", "urlsec", "   "), "urlsec");
        let a1 = derive_link_auth("board-1", "l1", "urlsec", "secret-pw");
        let a2 = derive_link_auth("board-1", "l1", "urlsec", "  secret-pw  ");
        assert_eq!(a1, a2);
        assert_eq!(a1.len(), 40);
        assert_ne!(a1, "urlsec");
        assert_ne!(a1, derive_link_auth("board-1", "l1", "urlsec", "other-pw"));
        assert_ne!(a1, derive_link_auth("board-2", "l1", "urlsec", "secret-pw"));

        // `ensure_role_link` defaults: View/Comment = 30d, Edit = 7d; second call reuses same link.
        let (comment_link, _) = ensure_role_link(&mut owner, "board-1", Role::Commenter).unwrap();
        let (same_comment_link, fx) = ensure_role_link(&mut owner, "board-1", Role::Commenter).unwrap();
        assert_eq!(comment_link, same_comment_link);
        assert!(fx.is_empty());
        let (edit_link, _) = ensure_role_link(&mut owner, "board-1", Role::Editor).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        let cl = rec.body.links.iter().find(|l| l.id == comment_link).unwrap();
        let el = rec.body.links.iter().find(|l| l.id == edit_link).unwrap();
        assert_eq!(cl.expires_ms, LinkExpiry::Days30.expires_at(clock.get()));
        assert_eq!(el.expires_ms, LinkExpiry::Days7.expires_at(clock.get()));

        // Expiry + approval + password setters.
        set_link_expiry(&mut owner, "board-1", &comment_link, LinkExpiry::Never).unwrap();
        set_link_approval(&mut owner, "board-1", &comment_link, false).unwrap();
        set_link_password(&mut owner, "board-1", &comment_link, Some("p@ss123")).unwrap();
        let url_sec = link_url_secret(&owner, "board-1", &comment_link).unwrap();
        let auth_sec = link_auth_secret(&owner, "board-1", &comment_link).unwrap();
        assert_ne!(url_sec, auth_sec);
        assert_eq!(auth_sec, derive_link_auth("board-1", &comment_link, &url_sec, "p@ss123"));
        // Persisted JSON holds `{url, auth}` and never the plaintext password.
        let raw_links = String::from_utf8(store.read(&link_secrets_path("board-1")).unwrap()).unwrap();
        assert!(!raw_links.contains("p@ss123"));
        let reloaded = core_with_store(38, store, clock.clone());
        assert_eq!(link_url_secret(&reloaded, "board-1", &comment_link).as_deref(), Some(url_sec.as_str()));
        assert_eq!(link_auth_secret(&reloaded, "board-1", &comment_link).as_deref(), Some(auth_sec.as_str()));

        // Guest joining without password receives `PasswordRequired` (not `Denied`).
        let mut guest = core(39);
        guest.auth.user = None;
        let guest_node = guest.device.node_id();
        set_peer_share2(&mut owner, "board-1", &guest_node, true);
        guest.access.pending.insert("board-1".into(), Pending {
            owner: owner_node.clone(), since: 0, asked_at: None, approval_confirmed: false, retried: false,
            grant: Some((comment_link.clone(), url_sec.clone())),
        });
        let join_msg = sent_to(&peer_seen(&mut guest, "board-1", &owner_node), &owner_node);
        let reply = on_message(&mut owner, "board-1", &guest_node, &join_msg).unwrap();
        let pw_req = sent_to(&reply, &guest_node);
        assert!(matches!(serde_json::from_slice::<Message>(&pw_req).unwrap(), Message::PasswordRequired { .. }));
        on_message(&mut guest, "board-1", &owner_node, &pw_req).unwrap();
        assert_eq!(guest.access.password_required.get("board-1").map(String::as_str), Some(comment_link.as_str()));
        assert!(!guest.access.password_error.contains_key("board-1"));

        // Wrong password triggers `PasswordRequired` again + sets `password_error`.
        clock.set(clock.get() + REQUEST_GAP_MS + 10);
        let wrong_fx = submit_link_password(&mut guest, "board-1", "wrong-pw");
        let wrong_reply = on_message(&mut owner, "board-1", &guest_node, &sent_to(&wrong_fx, &owner_node)).unwrap();
        on_message(&mut guest, "board-1", &owner_node, &sent_to(&wrong_reply, &guest_node)).unwrap();
        assert!(guest.access.password_required.contains_key("board-1"));
        assert!(guest.access.password_error.contains_key("board-1"));

        // Correct password admits guest as Commenter and clears prompt state.
        clock.set(clock.get() + REQUEST_GAP_MS + 10);
        let ok_fx = submit_link_password(&mut guest, "board-1", "p@ss123");
        let ok_reply = on_message(&mut owner, "board-1", &guest_node, &sent_to(&ok_fx, &owner_node)).unwrap();
        on_message(&mut guest, "board-1", &owner_node, &sent_to(&ok_reply, &guest_node)).unwrap();
        assert_eq!(active_role_of(&record(&guest, "board-1").unwrap(), &guest_node, guest.device.now_ms()), Some(Role::Commenter));
        assert!(!guest.access.password_required.contains_key("board-1"));
        assert!(!guest.access.password_error.contains_key("board-1"));
    }

    #[test]
    fn workspace_hd_auto_admits_rejects_gmail_persists_local_hd_and_defers_certs() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut owner = core_with_store(40, store.clone(), clock.clone());
        owner.access.legacy_client_ids = vec!["web-client.apps.googleusercontent.com".into()];
        shared(&mut owner, "peer", Role::Viewer);

        // Domain validation rejects gmail/googlemail/invalid.
        assert!(set_domain_role(&mut owner, "board-1", "gmail.com", Some(Role::Viewer)).is_err());
        assert!(set_domain_role(&mut owner, "board-1", "googlemail.com", Some(Role::Viewer)).is_err());
        assert!(set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Manager)).is_err());
        set_domain_role(&mut owner, "board-1", "Example.COM", Some(Role::Commenter)).unwrap();
        assert_eq!(record(&owner, "board-1").unwrap().body.domains, vec![DomainRule { domain: "example.com".into(), role: Role::Commenter }]);

        // 1. Workspace user with web `aud` auto-admits via `Message::Request` without manual approval.
        let ws_node = core(41).device.node_id();
        set_peer_share2(&mut owner, "board-1", &ws_node, true);
        let ws_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "web-client.apps.googleusercontent.com",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&ws_node),
            "email": "linh@example.com", "email_verified": true, "name": "Linh", "sub": "sub-linh", "hd": "example.com"
        }));
        on_message(&mut owner, "board-1", &ws_node, &serde_json::to_vec(&Message::Request { token: ws_tok, approval_status: true }).unwrap()).unwrap();
        assert_eq!(active_role_of(&record(&owner, "board-1").unwrap(), &ws_node, clock.get()), Some(Role::Commenter));
        assert!(owner.access.requests.get("board-1").is_none_or(BTreeMap::is_empty));

        // 2. Gmail user, missing `hd` (even with `@example.com` email!), and unverified email are NOT auto-admitted.
        let gmail_node = core(42).device.node_id();
        let gmail_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&gmail_node),
            "email": "bob@example.test", "email_verified": true, "name": "Bob", "sub": "sub-bob", "hd": "gmail.com"
        }));
        assert_eq!(verify_peer_identity(&owner, &gmail_tok, &gmail_node).unwrap().hd, None);
        on_message(&mut owner, "board-1", &gmail_node, &serde_json::to_vec(&Message::Request { token: gmail_tok, approval_status: true }).unwrap()).unwrap();
        assert_eq!(active_role_of(&record(&owner, "board-1").unwrap(), &gmail_node, clock.get()), None);
        assert!(owner.access.requests["board-1"].contains_key(&gmail_node));

        let spoof_node = core(43).device.node_id();
        let no_hd_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&spoof_node),
            "email": "spoof@example.com", "email_verified": true, "name": "Spoof", "sub": "sub-spoof"
        }));
        assert_eq!(verify_peer_identity(&owner, &no_hd_tok, &spoof_node).unwrap().hd, None);
        let bad_nonce_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": "wrong-nonce",
            "email": "x@example.com", "email_verified": true, "hd": "example.com"
        }));
        assert!(verify_peer_identity(&owner, &bad_nonce_tok, &spoof_node).is_err());

        // 3. `verify_local_identity` persists `access/local-hd.json`; reloads on `In::Status` & `apply_shared`; clears on sign-out.
        let owner_node = owner.device.node_id();
        owner.auth.user = Some(auth::User { sub: "sub-owner".into(), email: "owner@example.com".into(), name: "Owner".into(), picture: String::new() });
        let local_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&owner_node),
            "email": "owner@example.com", "email_verified": true, "name": "Owner", "sub": "sub-owner", "hd": "example.com"
        }));
        verify_local_identity(&mut owner, &local_tok).unwrap();
        assert_eq!(owner.access.local_hd.as_deref(), Some("example.com"));

        let mut cold = core_with_store(40, store.clone(), clock.clone());
        cold.auth.user = None;
        auth::on_auth(&mut cold, auth::In::Status { user: owner.auth.user.clone(), client_id: "app".into() });
        assert_eq!(cold.access.local_hd.as_deref(), Some("example.com"));

        let mut sibling = core_with_store(40, store.clone(), clock.clone());
        sibling.auth.user = None;
        auth::apply_shared(&mut sibling, owner.auth.user.clone(), "app");
        assert_eq!(sibling.access.local_hd.as_deref(), Some("example.com"));

        auth::sign_out(&mut sibling);
        assert_eq!(sibling.access.local_hd, None);
        assert!(store.read(LOCAL_HD_PATH).is_none());

        // 4. Uncached Google certs defer `LinkJoin` and `RequestUpgrade` (never downgrading to anonymous Guest).
        create_link(&mut owner, "board-1", Role::Viewer, true).unwrap();
        let link_id = record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let link_sec = link_url_secret(&owner, "board-1", &link_id).unwrap();
        let joiner_node = core(44).device.node_id();
        let joiner_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&joiner_node),
            "email": "an@example.com", "email_verified": true, "name": "An", "sub": "sub-an", "hd": "example.com"
        }));
        let certs = store.read("sync/google-certs.json").unwrap();
        store.write("sync/google-certs.json", br#"{"keys":[]}"#).unwrap();

        let lj = Message::LinkJoin {
            link: link_id, secret: link_sec, name: "An".into(), token: Some(joiner_tok), approval_status: true,
        };
        let defer_fx = on_message(&mut owner, "board-1", &joiner_node, &serde_json::to_vec(&lj).unwrap()).unwrap();
        assert!(defer_fx.contains(&Effect::Auth(auth::Out::FetchCerts)));
        assert!(record(&owner, "board-1").unwrap().body.guests.is_empty(), "must not downgrade to Guest");

        // Also queue a deferred `RequestUpgrade` while certs are empty (for `ws_node`, currently Commenter).
        let up_tok = token_claims(&core(45), serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&ws_node),
            "email": "linh@example.com", "email_verified": true, "name": "Linh", "sub": "sub-linh", "hd": "example.com"
        }));
        clock.set(clock.get() + REQUEST_GAP_MS + 10);
        let up_msg = Message::RequestUpgrade { role: Role::Editor, token: Some(up_tok) };
        on_message(&mut owner, "board-1", &ws_node, &serde_json::to_vec(&up_msg).unwrap()).unwrap();
        assert!(owner.access.deferred.contains_key(&("board-1".into(), ws_node.clone())));

        // Delivering certs replays both deferred `LinkJoin` (auto-admits as Workspace Member!) and `RequestUpgrade`.
        receive_certs(&mut owner, &certs).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert!(rec.body.members.iter().any(|m| m.email == "an@example.com" && m.role == Role::Commenter));
        assert!(rec.body.guests.is_empty());
        assert!(is_upgrade_request(&owner, "board-1", &ws_node));
    }

    #[test]
    fn per_person_expiry_drops_role_allow_and_ends_local_session() {
        let (mut owner, owner_clock) = core_with_clock(46);
        let (mut member, member_clock) = core_with_clock(47);
        let member_node = member.device.node_id();
        shared(&mut owner, &member_node, Role::Editor);
        set_peer_share2(&mut owner, "board-1", &member_node, true);

        let exp = owner_clock.get() + 5_000;
        let fx = set_member_expiry(&mut owner, "board-1", "peer@example.com", Some(exp)).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        save_trusted(&mut member, &owner, rec.clone());
        let _ = fx;

        // Before expiry: active, writable, in `allow` and `dial_nodes`.
        assert_eq!(active_role_of(&rec, &member_node, owner_clock.get()), Some(Role::Editor));
        assert!(can_write(&owner, "board-1", &member_node));
        assert!(matches!(allow(&owner, "board-1"), Effect::Net(net::Out::Allow { nodes: Some(ref n), .. }) if n.contains(&member_node)));
        assert!(dial_nodes(&owner, "board-1").contains(&member_node));

        // Cross expiry on owner: dropped from `active_role_of`, `allow`, `dial_nodes`; `tick_pending` refreshes once.
        owner.sync.sessions.insert("board-1".into(), Default::default());
        owner_clock.set(exp);
        assert_eq!(active_role_of(&rec, &member_node, owner_clock.get()), None);
        assert!(!can_write(&owner, "board-1", &member_node));
        assert!(matches!(allow(&owner, "board-1"), Effect::Net(net::Out::Allow { nodes: Some(ref n), .. }) if !n.contains(&member_node)));
        assert!(!dial_nodes(&owner, "board-1").contains(&member_node));
        let tick1 = tick_pending(&mut owner);
        assert!(tick1.iter().any(|e| matches!(e, Effect::Net(net::Out::Allow { .. }))));
        let tick2 = tick_pending(&mut owner);
        assert!(tick2.is_empty(), "expiry refresh fires once per crossing");

        // Cross expiry on member: local session ends with expiration notice.
        member.board_id = Some("board-1".into());
        member.sync.sessions.insert("board-1".into(), Default::default());
        member_clock.set(exp);
        let end_fx = tick_pending(&mut member);
        assert!(end_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Leave { board }) if board == "board-1")));
        assert_eq!(member.access.notice.get("board-1").map(String::as_str), Some("Your access to this board has expired."));
    }

    #[test]
    fn persistent_requests_survive_reload_and_prune_after_30_days() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut owner = core_with_store(48, store.clone(), clock.clone());
        shared(&mut owner, "peer", Role::Viewer);

        let guest_node = core(49).device.node_id();
        let tok = token(&owner, &guest_node);
        on_message(&mut owner, "board-1", &guest_node, &serde_json::to_vec(&Message::Request { token: tok, approval_status: true }).unwrap()).unwrap();
        assert!(store.read(&requests_path("board-1")).is_some());

        // Reload a fresh Core on the same Store -> `prepare_host` restores the pending request.
        let mut reloaded = core_with_store(48, store.clone(), clock.clone());
        prepare_host(&mut reloaded, "board-1").unwrap();
        assert!(reloaded.access.requests["board-1"].contains_key(&guest_node));

        // A running Core prunes the in-memory queue too, without a reload: the stale request can no
        // longer be approved, and the removal is persisted.
        clock.set(clock.get() + REQUEST_TTL_MS + 1);
        assert!(approve(&mut reloaded, "board-1", &guest_node, Role::Viewer).is_err());
        assert!(reloaded.access.requests.get("board-1").is_none_or(BTreeMap::is_empty));
        assert!(store.read(&requests_path("board-1")).is_none());

        // A full queue of stale requests makes room for a new one on the same running Core.
        for i in 0..MAX_REQUESTS {
            let node = format!("stale-{i}");
            reloaded.access.requests.entry("board-1".into()).or_default().insert(node.clone(), Request {
                node: node.clone(),
                user: auth::User { email: format!("stale{i}@example.com"), ..Default::default() },
                link: None,
                verified: true,
            });
            reloaded.access.request_meta.entry("board-1".into()).or_default().insert(node, RequestMeta {
                requested_role: Role::Viewer, upgrade: false, at_ms: clock.get(),
            });
        }
        save_requests(&reloaded, "board-1");
        clock.set(clock.get() + REQUEST_TTL_MS + 1);
        let fresh = core(65).device.node_id();
        let now_s = (clock.get() / 1000) as i64;
        let tok = token_claims(&reloaded, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": now_s, "exp": now_s + 600, "nonce": identity_nonce(&fresh),
            "email": "fresh@example.com", "email_verified": true, "name": "Fresh", "sub": "sub-fresh"
        }));
        on_message(&mut reloaded, "board-1", &fresh, &serde_json::to_vec(&Message::Request { token: tok, approval_status: true }).unwrap()).unwrap();
        let reqs = reloaded.access.requests.get("board-1").unwrap();
        assert_eq!(reqs.len(), 1, "stale requests must free their slots");
        assert!(reqs.contains_key(&fresh));
        let persisted = String::from_utf8(store.read(&requests_path("board-1")).unwrap()).unwrap();
        assert!(!persisted.contains("stale-0"));

        // After 30 days, a fresh Core prunes the stale request.
        clock.set(clock.get() + REQUEST_TTL_MS + 1);
        let mut aged = core_with_store(48, store.clone(), clock);
        prepare_host(&mut aged, "board-1").unwrap();
        assert!(aged.access.requests.get("board-1").is_none_or(BTreeMap::is_empty));
        assert!(store.read(&requests_path("board-1")).is_none());
    }

    #[test]
    fn request_upgrade_deny_keeps_access_and_approve_upgrades_in_place() {
        let (mut owner, clock) = core_with_clock(50);
        let mut viewer = core(51);
        let owner_node = owner.device.node_id();
        let viewer_node = viewer.device.node_id();
        let rec = shared(&mut owner, &viewer_node, Role::Viewer);
        save_trusted(&mut viewer, &owner, rec);

        // Viewer asks for Editor access.
        let req_fx = request_upgrade(&mut viewer, "board-1", Role::Editor).unwrap();
        assert_eq!(viewer.access.upgrade_pending.get("board-1"), Some(&Role::Editor));
        let owner_fx = on_message(&mut owner, "board-1", &viewer_node, &sent_to(&req_fx, &owner_node)).unwrap();
        assert!(is_upgrade_request(&owner, "board-1", &viewer_node));
        assert_eq!(owner.access.request_roles.get(&role_key("board-1", &viewer_node)), Some(&Role::Editor));
        let awaiting = sent_to(&owner_fx, &viewer_node);
        assert!(matches!(serde_json::from_slice::<Message>(&awaiting).unwrap(), Message::AwaitingApproval { link: None }));

        // Owner declines -> sends `UpgradeDenied`; viewer keeps Viewer access.
        let deny_fx = deny(&mut owner, "board-1", &viewer_node).unwrap();
        let denied_bytes = sent_to(&deny_fx, &viewer_node);
        assert!(matches!(serde_json::from_slice::<Message>(&denied_bytes).unwrap(), Message::UpgradeDenied { .. }));
        on_message(&mut viewer, "board-1", &owner_node, &denied_bytes).unwrap();
        assert!(!viewer.access.upgrade_pending.contains_key("board-1"));
        assert_eq!(active_role_of(&record(&viewer, "board-1").unwrap(), &viewer_node, viewer.device.now_ms()), Some(Role::Viewer));

        // Viewer asks again -> Owner approves in place (same member count, now Editor).
        clock.set(clock.get() + REQUEST_GAP_MS + 10);
        let req2 = request_upgrade(&mut viewer, "board-1", Role::Editor).unwrap();
        on_message(&mut owner, "board-1", &viewer_node, &sent_to(&req2, &owner_node)).unwrap();
        let approve_fx = approve(&mut owner, "board-1", &viewer_node, Role::Editor).unwrap();
        let updated = record(&owner, "board-1").unwrap();
        assert_eq!(updated.body.members.len(), 2, "upgraded in place without duplicating member");
        assert_eq!(active_role_of(&updated, &viewer_node, clock.get()), Some(Role::Editor));
        on_message(&mut viewer, "board-1", &owner_node, &sent_to(&approve_fx, &viewer_node)).unwrap();
        assert!(can_write(&viewer, "board-1", &viewer_node));
        assert!(!viewer.access.upgrade_pending.contains_key("board-1"));
    }

    #[test]
    fn activity_verifies_chain_and_diffs_each_mutation_kind() {
        let (mut owner, clock) = core_with_clock(52);
        shared(&mut owner, "peer", Role::Viewer);
        invite(&mut owner, "board-1", "alice@example.com", Role::Commenter).unwrap();
        set_role(&mut owner, "board-1", "alice@example.com", Role::Editor).unwrap();
        set_member_expiry(&mut owner, "board-1", "alice@example.com", Some(clock.get() + 86_400_000)).unwrap();
        set_member_expiry(&mut owner, "board-1", "alice@example.com", None).unwrap();
        set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Commenter)).unwrap();
        set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Editor)).unwrap();
        set_domain_role(&mut owner, "board-1", "example.com", None).unwrap();
        let (link_id, _) = ensure_role_link(&mut owner, "board-1", Role::Commenter).unwrap();
        set_link_expiry(&mut owner, "board-1", &link_id, LinkExpiry::Never).unwrap();
        set_link_approval(&mut owner, "board-1", &link_id, true).unwrap();
        set_link_password(&mut owner, "board-1", &link_id, Some("pw1")).unwrap();
        set_link_password(&mut owner, "board-1", &link_id, Some("pw2")).unwrap();
        set_link_password(&mut owner, "board-1", &link_id, None).unwrap();
        set_link_approval(&mut owner, "board-1", &link_id, false).unwrap();
        let url_sec = link_url_secret(&owner, "board-1", &link_id).unwrap();
        let guest_node = core(53).device.node_id();
        let lj = Message::LinkJoin { link: link_id.clone(), secret: url_sec, name: "Minh".into(), token: None, approval_status: false };
        on_message(&mut owner, "board-1", &guest_node, &serde_json::to_vec(&lj).unwrap()).unwrap();
        set_guest_role(&mut owner, "board-1", &guest_node, Role::Editor).unwrap();
        set_guest_expiry(&mut owner, "board-1", &guest_node, Some(clock.get() + 86_400_000)).unwrap();
        remove_guest(&mut owner, "board-1", &guest_node).unwrap();
        revoke_link(&mut owner, "board-1", &link_id).unwrap();
        remove(&mut owner, "board-1", "alice@example.com").unwrap();
        create_recovery(&mut owner, "board-1").unwrap();
        transfer(&mut owner, "board-1", "peer@example.com").unwrap();
        cancel_transfer(&mut owner, "board-1").unwrap();

        let events = activity(&owner, "board-1");
        assert_eq!(events.len(), 24);
        assert_eq!(events.first().unwrap().rev, 24);
        assert_eq!(events.last().unwrap().rev, 1);
        let joined: Vec<&str> = events.iter().map(|e| e.summary.as_str()).collect();
        for needle in [
            "Shared the board",
            "Invited alice@example.com as Commenter",
            "Changed alice@example.com from Commenter to Editor",
            "Set expiry for alice@example.com",
            "Removed expiry for alice@example.com",
            "Shared with @example.com as Commenter",
            "Changed @example.com from Commenter to Editor",
            "Removed @example.com domain access",
            &format!("Created Commenter link #{link_id}"),
            &format!("Set Commenter link #{link_id} to never expire"),
            &format!("Enabled approval on Commenter link #{link_id}"),
            &format!("Set password on Commenter link #{link_id}"),
            &format!("Changed password on Commenter link #{link_id}"),
            &format!("Removed password on Commenter link #{link_id}"),
            &format!("Minh joined as Commenter via #{link_id}"),
            "Changed guest Minh from Commenter to Editor",
            "Set expiry for guest Minh",
            "Removed guest Minh",
            &format!("Revoked Commenter link #{link_id}"),
            "Removed alice@example.com",
            "Created a recovery key",
            "Offered ownership to peer@example.com",
            "Cancelled ownership transfer to peer@example.com",
        ] {
            assert!(joined.iter().any(|s| s.contains(needle)), "missing activity {needle:?} in {joined:?}");
        }

        let prev_lang = crate::i18n::lang();
        crate::i18n::set_lang(crate::i18n::Lang::Vi);
        let vi_events = activity(&owner, "board-1");
        crate::i18n::set_lang(prev_lang);
        let vi_joined: Vec<&str> = vi_events.iter().map(|e| e.summary.as_str()).collect();
        for needle in [
            "Đã chia sẻ bảng",
            "Đã mời alice@example.com với quyền Người bình luận",
        ] {
            assert!(vi_joined.iter().any(|s| s.contains(needle)), "missing vi activity {needle:?} in {vi_joined:?}");
        }

        // Tampering with rev 10 on disk truncates the verified suffix at rev 11.
        let mut log = history(&owner, "board-1");
        log.iter_mut().find(|r| r.body.rev == 10).unwrap().signature = "00".repeat(64);
        owner.store.write("access/board-1.log.json", &serde_json::to_vec(&log).unwrap()).unwrap();
        let trimmed = activity(&owner, "board-1");
        assert_eq!(trimmed.last().unwrap().rev, 11);
    }

    #[test]
    fn expired_manager_and_expired_heir_cannot_advance_access() {
        let (mut owner, clock) = core_with_clock(54);
        let manager = core(55);
        let manager_node = manager.device.node_id();
        shared(&mut owner, &manager_node, Role::Manager);
        let exp = clock.get() + 60_000;
        set_member_expiry(&mut owner, "board-1", "peer@example.com", Some(exp)).unwrap();
        let current = record(&owner, "board-1").unwrap();
        let mut body = current.body.clone();
        body.rev += 1;
        body.members.push(Member {
            email: "e@example.com".into(), name: "E".into(), role: Role::Editor,
            nodes: vec!["e-node".into()], picture: String::new(), expires_ms: None, sub: String::new(),
        });
        let signed = sign(&manager, body).unwrap();
        // The structural rule still accepts it as history; live acceptance needs unexpired authority.
        assert!(verify_next(&current, &signed).is_ok());
        assert!(verify_next_at(&current, &signed, exp - 1).is_ok());
        assert!(verify_next_at(&current, &signed, exp).is_err());

        // The owner rejects the record after the manager's expiry instead of saving it.
        clock.set(exp);
        on_message(&mut owner, "board-1", &manager_node, &serde_json::to_vec(&Message::Record(signed)).unwrap()).unwrap();
        assert_eq!(record(&owner, "board-1").unwrap().body.rev, current.body.rev);

        // An expired heir cannot accept an ownership transfer.
        let (mut owner2, clock2) = core_with_clock(56);
        let heir = core(57);
        let heir_node = heir.device.node_id();
        shared(&mut owner2, &heir_node, Role::Editor);
        set_member_expiry(&mut owner2, "board-1", "peer@example.com", Some(clock2.get() + 60_000)).unwrap();
        transfer(&mut owner2, "board-1", "peer@example.com").unwrap();
        let offered = record(&owner2, "board-1").unwrap();
        let mut accepted = offered.body.clone();
        accepted.rev += 1;
        accepted.pending_owner.clear();
        for m in &mut accepted.members {
            if m.role == Role::Owner { m.role = Role::Manager; }
            if m.email == "peer@example.com" {
                m.role = Role::Owner;
                m.expires_ms = None;
            }
        }
        let accepted = sign(&heir, accepted).unwrap();
        assert!(verify_next(&offered, &accepted).is_ok());
        assert!(verify_next_at(&offered, &accepted, clock2.get() + 59_999).is_ok());
        let after_expiry = clock2.get() + 60_000;
        assert!(verify_next_at(&offered, &accepted, after_expiry).is_err());
        clock2.set(after_expiry);
        on_message(&mut owner2, "board-1", &heir_node, &serde_json::to_vec(&Message::Record(accepted)).unwrap()).unwrap();
        assert_eq!(record(&owner2, "board-1").unwrap().body.rev, offered.body.rev);
    }

    #[test]
    fn google_admission_requires_the_bound_subject() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_100_000));
        let mut owner = core_with_store(58, store.clone(), clock.clone());
        shared(&mut owner, "peer", Role::Viewer);
        set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Editor)).unwrap();
        // Alice's address is bound to one Google account; Bob's is an unbound invitation.
        let cur = record(&owner, "board-1").unwrap();
        let alice_dev = core(61).device.node_id();
        let mut body = cur.body.clone();
        body.members.push(Member {
            email: "alice@example.com".into(), name: "Alice".into(), role: Role::Commenter,
            nodes: vec![alice_dev.clone()], picture: String::new(), expires_ms: None, sub: "sub-alice".into(),
        });
        body.members.push(Member {
            email: "bob@example.com".into(), name: "Bob".into(), role: Role::Viewer,
            nodes: Vec::new(), picture: String::new(), expires_ms: None, sub: String::new(),
        });
        publish(&mut owner, &cur, body).unwrap();

        // A different account holding Alice's reassigned address is not attached to her record.
        let thief = core(59).device.node_id();
        let tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&thief),
            "email": "alice@example.com", "email_verified": true, "name": "Not Alice",
            "sub": "sub-imposter", "hd": "example.com"
        }));
        on_message(&mut owner, "board-1", &thief, &serde_json::to_vec(&Message::Request { token: tok, approval_status: true }).unwrap()).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        let alice = rec.body.members.iter().find(|m| m.email == "alice@example.com").unwrap();
        assert!(!alice.nodes.contains(&thief), "a bound member must not accept another account's device");
        assert_eq!(alice.sub, "sub-alice");
        assert_eq!(alice.role, Role::Commenter);
        assert!(owner.access.requests["board-1"].contains_key(&thief), "the request waits for the owner");
        assert_eq!(rec.body.members.len(), 4, "no duplicate member for the same address");

        // Approving that request cannot relabel the bound member either.
        assert!(approve(&mut owner, "board-1", &thief, Role::Editor).is_err());
        let rec = record(&owner, "board-1").unwrap();
        assert!(!rec.body.members.iter().any(|m| m.email == "alice@example.com" && m.nodes.contains(&thief)));
        assert_eq!(rec.body.members.len(), 4);

        // An unbound invitation is still claimed by the first verified account.
        let bob_dev = core(60).device.node_id();
        let bob_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&bob_dev),
            "email": "bob@example.com", "email_verified": true, "name": "Bob", "sub": "sub-bob"
        }));
        on_message(&mut owner, "board-1", &bob_dev, &serde_json::to_vec(&Message::Request { token: bob_tok, approval_status: true }).unwrap()).unwrap();
        let bob = record(&owner, "board-1").unwrap().body.members.iter().find(|m| m.email == "bob@example.com").cloned().unwrap();
        assert!(bob.nodes.contains(&bob_dev));
        assert_eq!(bob.sub, "sub-bob");

        // A Workspace token for a different account cannot upgrade Alice's bound record.
        let up_tok = token_claims(&owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(&alice_dev),
            "email": "alice@example.com", "email_verified": true, "name": "Not Alice",
            "sub": "sub-imposter", "hd": "example.com"
        }));
        on_message(&mut owner, "board-1", &alice_dev, &serde_json::to_vec(&Message::RequestUpgrade { role: Role::Editor, token: Some(up_tok) }).unwrap()).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert_eq!(rec.body.members.iter().find(|m| m.email == "alice@example.com").unwrap().role, Role::Commenter);
        assert_eq!(rec.body.members.len(), 4);
        assert!(is_upgrade_request(&owner, "board-1", &alice_dev), "the upgrade waits for the owner");
    }

    #[test]
    fn recovery_record_waits_for_a_share2_peer() {
        let (mut owner, _clock) = core_with_clock(62);
        shared(&mut owner, "peer", Role::Viewer);
        invite(&mut owner, "board-1", "carol@example.com", Role::Commenter).unwrap();
        let effects = create_recovery(&mut owner, "board-1").unwrap();
        let text = effects.iter().find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(String::from_utf8(bytes.clone()).unwrap()),
            _ => None,
        }).unwrap();
        let (_, secret) = parse_recovery(&text).unwrap();
        assert!(record(&owner, "board-1").unwrap().body.uses_v2(), "a Commenter record is v2");

        // A legacy peer cannot deserialize the v2 record, so recovery withholds it.
        let legacy = core(63).device.node_id();
        set_peer_share2(&mut owner, "board-1", &legacy, false);
        let (key, signature) = recovery_proof(&secret, "board-1", &legacy);
        let fx = on_message(&mut owner, "board-1", &legacy, &serde_json::to_vec(&Message::Recover { key, signature, since: None }).unwrap()).unwrap();
        assert!(!fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Access { node, .. }) if node == &legacy)));

        // A `CAP_SHARE2` peer still receives the current record.
        let current = core(64).device.node_id();
        set_peer_share2(&mut owner, "board-1", &current, true);
        let (key, signature) = recovery_proof(&secret, "board-1", &current);
        let fx = on_message(&mut owner, "board-1", &current, &serde_json::to_vec(&Message::Recover { key, signature, since: None }).unwrap()).unwrap();
        let bytes = sent_to(&fx, &current);
        assert!(matches!(serde_json::from_slice::<Message>(&bytes).unwrap(), Message::Record(_)));
    }

    #[test]
    fn reassigned_address_never_takes_over_a_member() {
        let (mut owner, _clock) = core_with_clock(72);
        shared(&mut owner, "peer", Role::Viewer);
        set_domain_role(&mut owner, "board-1", "example.com", Some(Role::Editor)).unwrap();
        let cur = record(&owner, "board-1").unwrap();
        let alice_dev = core(73).device.node_id();
        let guest_dev = core(74).device.node_id();
        let mut body = cur.body.clone();
        body.members.push(Member {
            email: "alice@example.com".into(), name: "Alice".into(), role: Role::Commenter,
            nodes: vec![alice_dev], picture: String::new(), expires_ms: None, sub: "sub-alice".into(),
        });
        body.guests.push(Guest { node: guest_dev.clone(), name: "G".into(), role: Role::Viewer, link: String::new(), expires_ms: None });
        publish(&mut owner, &cur, body).unwrap();
        let members = record(&owner, "board-1").unwrap().body.members.len();
        let tok = |owner: &Core, node: &str, email: &str, sub: &str| token_claims(owner, serde_json::json!({
            "iss": "https://accounts.google.com", "aud": "app",
            "iat": 1_000_000, "exp": 1_000_100_000, "nonce": identity_nonce(node),
            "email": email, "email_verified": true, "name": "Other", "sub": sub, "hd": "example.com"
        }));

        // v1 records have no subject: an address that already has devices (here the Owner) is not
        // claimed by whichever account holds it now; the request waits for the owner.
        let new_holder = core(75).device.node_id();
        let t = tok(&owner, &new_holder, "owner@example.com", "sub-new");
        on_message(&mut owner, "board-1", &new_holder, &serde_json::to_vec(&Message::Request { token: t, approval_status: true }).unwrap()).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert!(!rec.body.members.iter().any(|m| m.nodes.contains(&new_holder)), "must not attach to the v1 owner");
        assert!(owner.access.requests["board-1"].contains_key(&new_holder));

        // A guest upgrading with a token for a bound member's address gets no second member record.
        let t = tok(&owner, &guest_dev, "alice@example.com", "sub-imposter");
        on_message(&mut owner, "board-1", &guest_dev, &serde_json::to_vec(&Message::RequestUpgrade { role: Role::Editor, token: Some(t) }).unwrap()).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert_eq!(rec.body.members.iter().filter(|m| m.email == "alice@example.com").count(), 1);
        assert_eq!(rec.body.members.len(), members);
        assert!(is_upgrade_request(&owner, "board-1", &guest_dev), "the upgrade waits for the owner");

        // An open link admits the colliding address as a link guest, leaving no stranded request.
        create_link(&mut owner, "board-1", Role::Viewer, false).unwrap();
        let link = record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = link_url_secret(&owner, "board-1", &link).unwrap();
        let joiner = core(76).device.node_id();
        let t = tok(&owner, &joiner, "alice@example.com", "sub-imposter2");
        let lj = Message::LinkJoin { link, secret, name: "J".into(), token: Some(t), approval_status: false };
        on_message(&mut owner, "board-1", &joiner, &serde_json::to_vec(&lj).unwrap()).unwrap();
        let rec = record(&owner, "board-1").unwrap();
        assert!(rec.body.guests.iter().any(|g| g.node == joiner && g.role == Role::Viewer));
        assert!(!rec.body.members.iter().any(|m| m.nodes.contains(&joiner)));
        assert!(!owner.access.requests["board-1"].contains_key(&joiner));
    }

    #[test]
    fn catch_up_passes_an_expired_managers_step_endorsed_later() {
        let (mut owner, _clock) = core_with_clock(77);
        let manager = core(78);
        let manager_node = manager.device.node_id();
        shared(&mut owner, &manager_node, Role::Manager);
        let exp = owner.device.now_ms() + 60_000;
        set_member_expiry(&mut owner, "board-1", "peer@example.com", Some(exp)).unwrap();
        let base = record(&owner, "board-1").unwrap();
        // The manager adds an editor before its expiry; the owner builds on it after the expiry.
        let mut b2 = base.body.clone();
        b2.rev += 1;
        b2.members.push(Member {
            email: "e@example.com".into(), name: "E".into(), role: Role::Editor,
            nodes: vec!["e-node".into()], picture: String::new(), expires_ms: None, sub: String::new(),
        });
        let by_manager = sign(&manager, b2).unwrap();
        let mut b3 = by_manager.body.clone();
        b3.rev += 1;
        b3.members.retain(|m| m.email != "peer@example.com");
        let by_owner = sign(&owner, b3).unwrap();

        // An offline replica of the owner at `base` reconnects after the expiry.
        let (mut replica, rclock) = core_with_clock(77);
        save(&mut replica, base.clone()).unwrap();
        rclock.set(exp);
        apply_records(&mut replica, "board-1", &manager_node, vec![by_manager.clone()]).unwrap();
        assert_eq!(record(&replica, "board-1").unwrap().body.rev, base.body.rev, "an unendorsed expired step waits");
        apply_records(&mut replica, "board-1", &manager_node, vec![by_manager, by_owner.clone()]).unwrap();
        assert_eq!(record(&replica, "board-1").unwrap(), by_owner);
        assert_eq!(history(&replica, "board-1").iter().map(|r| r.body.rev).collect::<Vec<_>>(),
            vec![base.body.rev, base.body.rev + 1, base.body.rev + 2]);
    }

    #[test]
    fn initial_join_rejects_a_record_from_an_expired_manager() {
        let (mut owner, _clock) = core_with_clock(79);
        let manager = core(80);
        let manager_node = manager.device.node_id();
        shared(&mut owner, &manager_node, Role::Manager);
        let exp = owner.device.now_ms() + 60_000;
        set_member_expiry(&mut owner, "board-1", "peer@example.com", Some(exp)).unwrap();
        let join_at = |now: u64| {
            let (mut joiner, clock) = core_with_clock(81);
            clock.set(now);
            let mut body = record(&owner, "board-1").unwrap().body;
            body.rev += 1;
            body.members.push(Member {
                email: "j@example.com".into(), name: "J".into(), role: Role::Viewer,
                nodes: vec![joiner.device.node_id()], picture: String::new(), expires_ms: None, sub: String::new(),
            });
            let rec = sign(&manager, body).unwrap();
            joiner.access.pending.insert("board-1".into(), Pending {
                owner: manager_node.clone(), since: 0, asked_at: None, approval_confirmed: false, retried: false, grant: None,
            });
            apply_records(&mut joiner, "board-1", &manager_node, vec![rec]).unwrap();
            record(&joiner, "board-1").is_some()
        };
        assert!(join_at(exp - 1), "a live manager may admit a joiner");
        assert!(!join_at(exp), "an expired manager may not");
    }
}
