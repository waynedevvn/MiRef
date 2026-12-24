//! Messages between the core and the shell's network transport.
//!
//! Desktop maps these one to one onto `ref_sync::SyncHandle` calls and `ref_sync::SyncEvent`s.
//! The core never opens sockets; it decides what to send, to whom, and what to accept.

/// A person as a peer announces itself. Only trusted after `access` verifies it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerUser {
    /// Display name.
    pub name: String,
    /// Email, lower case.
    pub email: String,
    /// Cursor colour `#rrggbb`.
    pub color: String,
    /// Photo URL, empty for none.
    pub picture: String,
}

/// Live pointer and view of one peer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presence {
    /// Cursor in board coordinates.
    pub cursor: Option<[f64; 2]>,
    /// Rectangle being dragged in board coordinates `[x, y, w, h]`.
    pub drag_rect: Option<[f64; 4]>,
    /// Selected item ids.
    pub selection: Vec<String>,
    /// Visible board area `[x, y, w, h]`.
    pub viewport: [f64; 4],
    /// Versioned ephemeral live-edit preview / draft payload (empty when idle).
    pub live: Vec<u8>,
}

/// How traffic with one peer travels right now, fastest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PeerPath {
    /// A local-network address.
    Lan,
    /// Straight over the Internet.
    Direct,
    /// Direct over a WebRTC data channel.
    WebRtc,
    /// Forwarded by a relay server.
    Relay,
}

/// Something the transport reports to the core.
#[derive(Clone, Debug, PartialEq)]
pub enum In {
    /// The transport started (or updated its dial ticket) for `board`.
    Started {
        /// Board id this dial ticket belongs to (empty for legacy single-board callers).
        board: String,
        /// This device's node id.
        node: String,
        /// Dial ticket to put in share links (no relay URL for LAN-only boards).
        ticket: String,
    },
    /// A peer connected to a board session.
    PeerUp {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// What the peer says about itself.
        user: PeerUser,
    },
    /// A peer left.
    PeerDown {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
    },
    /// A peer is reachable but not yet allowed (before access is settled).
    PeerSeen {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
    },
    /// A peer sent its document version vector.
    DocHello {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// Encoded Loro version vector.
        version: Vec<u8>,
    },
    /// A peer sent document updates.
    DocUpdate {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// Encoded Loro updates.
        bytes: Vec<u8>,
    },
    /// A peer's live pointer and view.
    Presence {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// The presence.
        presence: Presence,
    },
    /// An access message (request, signed member list) from a peer.
    Access {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// JSON message bytes, see `access`.
        bytes: Vec<u8>,
    },
    /// A wanted blob is now stored locally under the board's canonical blob path (`boards/<board>/blobs/<hash>`).
    BlobReady {
        /// Board id.
        board: String,
        /// Blob hash.
        hash: String,
    },
    /// Download progress for a blob.
    BlobProgress {
        /// Board id.
        board: String,
        /// Blob hash.
        hash: String,
        /// Bytes received.
        done: u64,
        /// Total bytes.
        total: u64,
    },
    /// A peer finished downloading a whole blob served by this device (local transport event, not on the wire).
    BlobServed {
        /// Board id.
        board: String,
        /// Content-addressed blob hash that was served.
        hash: String,
        /// Peer node id that received the blob.
        node: String,
    },
    /// Whether the OS firewall appears to block local LAN discovery or inbound connections.
    FirewallBlocked(bool),
    /// A board-scoped transport error (e.g. an unreachable custom relay on one tab).
    /// Leaves other boards' sessions, peers and Keeper memberships untouched.
    BoardError {
        /// Board id whose relay or transport policy failed.
        board: String,
        /// Human-readable error message for that board.
        message: String,
    },
    /// The transport failed globally.
    Error(String),
    /// The keeper connection for a board opened through `Out::KeepOpen` is up.
    KeeperUp {
        /// Board id.
        board: String,
    },
    /// The keeper connection for a board went down.
    KeeperDown {
        /// Board id.
        board: String,
    },
    /// One `FromKeeper` frame for a board, still postcard encoded.
    KeeperFrame {
        /// Board id.
        board: String,
        /// Postcard `ref_keep::wire::FromKeeper`.
        bytes: Vec<u8>,
    },
    /// The keeper connection kept for the signed-in account (no board) is up.
    KeeperAccountUp,
    /// One `FromKeeper` frame that belongs to no board, still postcard encoded.
    KeeperAccountFrame {
        /// Postcard `ref_keep::wire::FromKeeper`.
        bytes: Vec<u8>,
    },
    /// A keep record a peer sent in `Ctrl::Keep`.
    KeepRecord {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// Postcard `ref_keep::record::SignedKeep`.
        bytes: Vec<u8>,
    },
    /// An image upload to the keeper ended.
    KeptBlob {
        /// Board id.
        board: String,
        /// File hash.
        hash: String,
        /// Whether the keeper has the image now.
        ok: bool,
        /// blake3 of the uploaded ciphertext.
        ct_hash: [u8; 32],
    },
    /// Whether a peer speaks the comments document and signed ops (`CAP_SHARE2`).
    PeerCaps {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// The peer advertises `CAP_SHARE2`.
        share2: bool,
    },
    /// How traffic with a joined peer travels now.
    PeerPath {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// The selected path.
        path: PeerPath,
    },
    /// A peer sent its comments-document version vector.
    CommentsHello {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// Encoded Loro version vector.
        version: Vec<u8>,
    },
    /// A peer sent comments-document updates.
    CommentsUpdate {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// Encoded Loro updates.
        bytes: Vec<u8>,
    },
}

/// An image the keeper holds or should get, with its keeper id and key (`ref_sync::KeptBlob`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBlob {
    /// File hash (blake3 hex).
    pub hash: String,
    /// Image id at the keeper.
    pub id: [u8; 16],
    /// Encryption key of the image.
    pub key: [u8; 32],
    /// Upload it (true) or only fetch it from the keeper when needed (false).
    pub upload: bool,
}

/// Something the core asks the transport to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Start the transport (or update `board`'s relay policy) announcing this user.
    Start {
        /// Board id this start/relay policy applies to.
        board: String,
        /// Who this device is.
        user: PeerUser,
        /// Optional custom relay URL (`None` = local Wi-Fi / LAN only).
        relay_url: Option<String>,
    },
    /// Update the local user's display name or cursor colour on an active transport.
    UpdateUser {
        /// Updated local user metadata.
        user: PeerUser,
    },
    /// Join or host a board session.
    Join {
        /// Board id.
        board: String,
        /// Our encoded version vector for the hello.
        version: Vec<u8>,
        /// Tickets or node ids to dial; empty when hosting.
        peers: Vec<String>,
    },
    /// Leave a board session.
    Leave {
        /// Board id.
        board: String,
    },
    /// Only these nodes may connect to the board; `None` lets anyone in (before access exists).
    Allow {
        /// Board id.
        board: String,
        /// Allowed node ids.
        nodes: Option<Vec<String>>,
    },
    /// Send document updates to one peer, or to all when `to` is `None`.
    Doc {
        /// Board id.
        board: String,
        /// Peer node id, or all peers.
        to: Option<String>,
        /// Encoded Loro updates.
        bytes: Vec<u8>,
    },
    /// Send an access message to one peer.
    Access {
        /// Board id.
        board: String,
        /// Peer node id.
        node: String,
        /// JSON message bytes.
        bytes: Vec<u8>,
    },
    /// Broadcast this device's presence.
    Presence {
        /// Board id.
        board: String,
        /// The presence.
        presence: Presence,
    },
    /// Tell peers which blobs this device has.
    HaveBlobs {
        /// Board id.
        board: String,
        /// Blob hashes.
        hashes: Vec<String>,
    },
    /// Ask peers for blobs this device is missing.
    WantBlobs {
        /// Board id.
        board: String,
        /// Blob hashes.
        hashes: Vec<String>,
    },
    /// Fetch these wanted blobs first (they are on screen).
    PrioritizeBlobs {
        /// Board id.
        board: String,
        /// Blob hashes.
        hashes: Vec<String>,
    },
    /// The keeper to use: `"<node id>@<relay url>"`, `None` for no keeper.
    Keeper {
        /// Keeper address.
        addr: Option<String>,
    },
    /// Open a kept board at the keeper and receive the entries after `after`.
    KeepOpen {
        /// Board id.
        board: String,
        /// Keep id.
        keep: [u8; 16],
        /// Postcard `ref_keep::wire::LinkProof` when this device opens with a link.
        proof: Option<Vec<u8>>,
        /// Last entry seq this device processed.
        after: u64,
    },
    /// Stop using the keeper for a board.
    KeepClose {
        /// Board id.
        board: String,
    },
    /// Send one frame to the keeper.
    KeepSend {
        /// Board id.
        board: String,
        /// Postcard `ref_keep::wire::ToKeeper`.
        frame: Vec<u8>,
    },
    /// Keep a connection to this keeper for the signed-in account, with or without boards (starting the transport when
    /// no board did), or stop keeping it (`None`, sign-out). Each connect reports `In::KeeperAccountUp`.
    KeepAccount {
        /// Keeper address.
        addr: Option<String>,
    },
    /// Send one frame that belongs to no board on the connection of `KeepAccount`. Dropped when it is down.
    KeepAccountSend {
        /// Postcard `ref_keep::wire::ToKeeper`.
        frame: Vec<u8>,
    },
    /// The images of a kept board; replaces the previous list.
    KeepBlobs {
        /// Board id.
        board: String,
        /// Images.
        blobs: Vec<KeptBlob>,
    },
    /// Send a keep record to the capable, confirmed peers of a board (`Ctrl::Keep`).
    KeepRecord {
        /// Board id.
        board: String,
        /// Postcard `ref_keep::record::SignedKeep`.
        bytes: Vec<u8>,
    },
    /// Ask peers for comments-document updates (`Ctrl::CommentsJoin`, `CAP_SHARE2` peers only).
    CommentsJoin {
        /// Board id.
        board: String,
        /// Our encoded comments version vector.
        version: Vec<u8>,
    },
    /// Send comments-document updates to one peer, or to all `CAP_SHARE2` peers when `to` is `None`.
    CommentsDoc {
        /// Board id.
        board: String,
        /// Peer node id, or all peers.
        to: Option<String>,
        /// Encoded Loro updates of `comments.loro`.
        bytes: Vec<u8>,
    },
}
