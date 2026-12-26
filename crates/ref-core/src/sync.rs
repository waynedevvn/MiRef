//! Board sessions and document exchange through the shell's transport port.
use crate::i18n::{tr, trf};
use crate::{access, doc::Board, keep, net, op_sign, Core, Effect};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Persisted LAN settings, using Studio's `studio-sync.json` board map.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardSyncConfig {
    /// Automatically host this board on the LAN.
    pub lan: bool,
    /// Optional relay preference retained for the transport adapter.
    pub relay_url: String,
    /// The owner's explicit Save online preference, if they made one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// Earliest time the owner can save a deleted online copy again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_ms: Option<u64>,
    /// An owner took the online copy down (`keep::online_off`): nothing uploads the board again by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub online_off: bool,
    /// The "off" record that set `online_off` (a hash).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) off_record: Option<String>,
    /// "Off" records the user overruled by turning the board on again: seeing them again changes nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) off_dismissed: Vec<String>,
    /// The owner deleted the board (`keep::deleted_by_owner`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) deleted: bool,
}

#[derive(Default)]
pub(crate) struct Session {
    pub(crate) peers: BTreeMap<String, net::PeerUser>,
    /// Current path to each joined peer; shown in the People list.
    pub(crate) peer_paths: BTreeMap<String, net::PeerPath>,
    pub(crate) presence: BTreeMap<String, net::Presence>,
    /// Decoded, validated live previews/drafts per peer node: `(arrival_seq, received_at_ms, live)`.
    pub(crate) peer_live: BTreeMap<String, (u64, u64, crate::live::LivePresence)>,
    peer_live_seq: u64,
    /// Merged remote item previews across all active peers (last presence wins).
    pub(crate) remote_previews: BTreeMap<String, crate::live::ResolvedItemPreview>,
    /// Structured pre-commit live previews/drafts held after local commits until the matching `Out::Doc`
    /// is flushed, so receivers never see an idle clear before the commit arrives (cancellation clears
    /// immediately; overlapping gestures inside the send gap merge on top without dropping earlier commits).
    held_live: Option<crate::live::LivePresence>,
    pub(crate) progress: BTreeMap<String, (u64, u64)>,
    /// Pictures are arriving: since when, and when the last piece came (ms).
    pub(crate) arriving: Option<(u64, u64)>,
    sent: Vec<u8>,
    /// Version vector last known to have been confirmed by at least one peer (persisted in `boards/<id>/synced-version.bin`).
    synced: Option<Vec<u8>>,
    /// Version vector last moved by a remote import or confirmed by a peer (`boards/<id>/remote-version.bin`).
    /// Never advanced on local send, so a demotion/removal after `DocHello` still knows whether local edits went unaccepted.
    remote_synced: Option<Vec<u8>>,
    /// Latest document version vector reported by each connected peer via `DocHello`.
    peer_versions: BTreeMap<String, Vec<u8>>,
    pub(crate) have: BTreeSet<String>,
    pub(crate) want: BTreeSet<String>,
    /// Wanted on-screen blobs last sent with `PrioritizeBlobs`.
    prioritized: Vec<String>,
    /// Small copies are waited for since then (ms); [`SMALL_GIVEN_UP`] once their originals are asked for instead.
    small_since: Option<u64>,
    /// Originals an output asked for with [`request_blob`]: wanted first, wherever their items are.
    pub(crate) on_demand: Vec<String>,
    /// `Out::CommentsJoin` went out for this session (the transport repeats it to later `CAP_SHARE2` peers).
    comments_joined: bool,
    /// Comments-document version every `CAP_SHARE2` peer was sent.
    comments_sent: Vec<u8>,
    /// Comments-document version each peer reported with `CommentsHello`.
    comments_peer_versions: BTreeMap<String, Vec<u8>>,
    /// Cooldown for full-history requests after a held queue overflows (board, comments).
    history_retry_at: [u64; 2],
}

/// A planned D8 probe: since, the link's `k=`, the link's ticket node.
type KeepProbe = (u64, Option<[u8; 16]>, Option<String>);

/// Active transport sessions, peer identities, versions and blob progress.
#[derive(Default)]
pub struct State {
    pub(crate) share_read: Option<crate::linked_images::carry::ShareRead>,
    pub(crate) ticket: String,
    /// Per-board dial tickets reported by `net::In::Started { board, .. }`.
    pub(crate) tickets: BTreeMap<String, String>,
    pub(crate) sessions: BTreeMap<String, Session>,
    /// Locally added blobs on shared boards awaiting peer download confirmation (`boards/<id>/pending-blobs.json`).
    pub(crate) pending_blobs: BTreeMap<String, BTreeSet<String>>,
    /// Blobs already confirmed on at least one peer (`BlobServed`, peer `Have`, or `BlobReady`) so re-pasting them
    /// never re-arms `"Sending N images…"`.
    pub(crate) confirmed_blobs: BTreeMap<String, BTreeSet<String>>,
    pub(crate) join_link: String,
    pub(crate) toasts: crate::panels::toasts::State,
    pub(crate) import_media: crate::panels::import_media::State,
    pub(crate) import_progress: Option<crate::panels::import_progress::Progress>,
    pub(crate) auto_host_failed: BTreeSet<String>,
    /// Boards whose relay failed while hosted: they share on the local network only until Connection changes,
    /// the owner retries, or the board is left.
    pub(crate) lan_fallback: BTreeSet<String>,
    pub(crate) local_cursor: Option<[f64; 2]>,
    pub(crate) loading_shown: bool,
    /// [`pictures_come`] at the last tick.
    pictures_come: bool,
    /// Device pixels per logical pixel of a page that fetches originals only when they show sharper than their small
    /// copy; `None` (the app) fetches them all.
    pub(crate) screen_density: Option<f64>,
    /// The page is hidden: teammates see neither a pointer nor a selection until it shows again.
    pub(crate) away: bool,
    pub(crate) local_drag_rect: Option<[f64; 4]>,
    pub(crate) following: Option<String>,
    pub(crate) started_relay: Option<String>,
    /// Per-board relay URL last requested via `net::Out::Start { board, .. }`.
    pub(crate) started_relays: BTreeMap<String, Option<String>>,
    pub(crate) relay_draft: Option<String>,
    pub(crate) relay_error: String,
    pub(crate) last_error: String,
    /// Per-board transport errors reported by `net::In::BoardError { board, .. }`.
    pub(crate) board_errors: BTreeMap<String, String>,
    /// D8 probe waiting for a ticket peer answer, by board.
    keep_probe: BTreeMap<String, KeepProbe>,
    /// Boards probed at the keeper in this session (once per board).
    keep_probed: BTreeSet<String>,
    pub(crate) firewall_blocked: bool,
    pub(crate) started: bool,
    /// Synced / remote markers ([0] / [1]) of imports whose board file is not saved yet (keeper catch-up, a
    /// board locked by another machine): read before the files, written with the board file (`doc_saved`).
    unsaved_versions: std::cell::RefCell<BTreeMap<String, [Option<Vec<u8>>; 2]>>,
    /// Board updates that arrived before the history they build on (in a mesh of three or more peers one peer's
    /// edit can overtake the edit it builds on), by board.
    pub(crate) held_docs: BTreeMap<String, VecDeque<HeldUpdate>>,
    held_comments: BTreeMap<String, VecDeque<HeldUpdate>>,
    /// The keeper's own budget: peer traffic cannot evict entries that pin its cursor.
    pub(crate) held_kept_comments: BTreeMap<String, VecDeque<HeldUpdate>>,
}

/// An update refused only because its history has not arrived yet: who sent it (checked again on retry), the
/// bytes, and the keeper seq for a kept comment entry.
pub(crate) struct HeldUpdate {
    pub(crate) sender: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) seq: Option<u64>,
}

const MAX_HELD_UPDATES: usize = 256;
const MAX_HELD_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const HISTORY_RETRY_MS: u64 = 1_000;

#[cfg(test)]
thread_local! {
    static HELD_UPDATES_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_HELD_UPDATES) };
    static HELD_BYTES_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_HELD_BYTES) };
}

#[cfg(test)]
pub(crate) fn with_held_caps<R>(max_updates: usize, max_bytes: usize, f: impl FnOnce() -> R) -> R {
    let prev_u = HELD_UPDATES_CAP.with(|c| c.replace(max_updates));
    let prev_b = HELD_BYTES_CAP.with(|c| c.replace(max_bytes));
    struct Reset(usize, usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            HELD_UPDATES_CAP.with(|c| c.set(self.0));
            HELD_BYTES_CAP.with(|c| c.set(self.1));
        }
    }
    let _guard = Reset(prev_u, prev_b);
    f()
}

fn held_updates_cap() -> usize {
    #[cfg(test)]
    { HELD_UPDATES_CAP.with(|c| c.get()) }
    #[cfg(not(test))]
    { MAX_HELD_UPDATES }
}

fn held_bytes_cap() -> usize {
    #[cfg(test)]
    { HELD_BYTES_CAP.with(|c| c.get()) }
    #[cfg(not(test))]
    { MAX_HELD_BYTES }
}

/// Retain a bounded backlog per board and source, deduplicated by keeper seq or by peer and payload.
fn hold(
    held: &mut BTreeMap<String, VecDeque<HeldUpdate>>, board: &str, sender: &str, bytes: &[u8], seq: Option<u64>,
    mut dropped: impl FnMut(Option<u64>),
) {
    let max_updates = held_updates_cap().max(1);
    let max_bytes = held_bytes_cap();
    if bytes.len() > max_bytes {
        dropped(seq);
        return;
    }
    let list = held.entry(board.to_owned()).or_default();
    if list.iter().any(|h| match seq {
        Some(seq) => h.seq == Some(seq),
        None => h.sender == sender && h.bytes == bytes,
    }) {
        return;
    }
    let mut size = list.iter().map(|h| h.bytes.len()).sum::<usize>() + bytes.len();
    while list.len() >= max_updates || size > max_bytes {
        let old = list.pop_front().unwrap();
        size -= old.bytes.len();
        dropped(old.seq);
    }
    list.push_back(HeldUpdate { sender: sender.into(), bytes: bytes.to_vec(), seq });
}

fn request_peer_history(core: &mut Core, board: &str, comments: bool) -> Vec<Effect> {
    let now = core.device.now_ms();
    let Some(session) = core.sync.sessions.get_mut(board) else { return Vec::new() };
    let due = &mut session.history_retry_at[usize::from(comments)];
    if now < *due { return Vec::new(); }
    *due = now.saturating_add(HISTORY_RETRY_MS);
    let message = if comments {
        net::Out::CommentsJoin { board: board.into(), version: Vec::new() }
    } else {
        net::Out::Join { board: board.into(), version: Vec::new(), peers: access::dial_peers(core, board) }
    };
    vec![Effect::Net(message)]
}

pub(crate) fn clear_held_updates(core: &mut Core, board: &str) {
    core.sync.held_docs.remove(board);
    core.sync.held_comments.remove(board);
    core.sync.held_kept_comments.remove(board);
}

pub(crate) fn valid_board_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The Internet relay setting used when no relay URL is configured. A paid n0 key selects the
/// authenticated n0 map, while builds without it retain the existing relay override or public map.
pub const DEFAULT_RELAY: &str = select_default_relay(option_env!("MIREF_N0_API_KEY"), option_env!("MIREF_DEFAULT_RELAY"));

const fn nonblank_build_value(value: Option<&str>) -> Option<&str> {
    match value {
        Some(value) if !value.trim_ascii().is_empty() => Some(value.trim_ascii()),
        _ => None,
    }
}

const fn select_default_relay<'a>(api_key: Option<&str>, default_relay: Option<&'a str>) -> &'a str {
    match (nonblank_build_value(api_key), nonblank_build_value(default_relay)) {
        (None, Some(relay)) => relay,
        _ => "n0",
    }
}

/// Optional board keeper (`"<node id>@<relay url>"`) injected by an official build.
/// Open-source builds leave this unset so a user must configure or receive a keeper address.
pub const DEFAULT_KEEPER: Option<&str> = nonblank_build_value(option_env!("MIREF_DEFAULT_KEEPER"));

/// The keeper to use when none was set: `MIREF_KEEPER`, else the one saved from a link, else the one a
/// trusted keep record names, else the build-time [`DEFAULT_KEEPER`].
pub(crate) fn default_keeper(core: &Core) -> Option<String> {
    std::env::var("MIREF_KEEPER").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
        .or_else(|| keep::link_keeper(core))
        .or_else(|| keep::record_keeper(core))
        .or_else(|| DEFAULT_KEEPER.map(str::to_owned))
}

/// Web address every board link points at; the page hands the link to the installed app.
pub const LINK_BASE: &str = "https://miref.e18.us/b/";

/// Create a board link. The fragment never reaches the web server.
pub fn make_link(board: &str, peer: Option<&str>) -> String {
    match peer {
        Some(peer) => format!("{LINK_BASE}{board}#t={peer}"),
        None => format!("{LINK_BASE}{board}"),
    }
}

/// Create a guest link: anyone holding it may join with the link's permission.
pub fn make_grant_link(board: &str, peer: &str, link: &str, secret: &str) -> String {
    make_kept_grant_link(board, peer, link, secret, None)
}

/// [`make_grant_link`] with the keep id (`&k=`) of a kept board, so the link opens while every member is offline.
pub fn make_kept_grant_link(board: &str, peer: &str, link: &str, secret: &str, keep: Option<[u8; 16]>) -> String {
    let base = format!("{LINK_BASE}{board}#t={peer}&l={link}&s={secret}");
    match keep {
        Some(k) => format!("{base}&k={}", ref_keep::encode_hex(&k)),
        None => base,
    }
}

/// A parsed board link: board id, inviter ticket, a guest grant (link id, secret), and the keeper parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardLink {
    pub board: String,
    pub peer: Option<String>,
    pub grant: Option<(String, String)>,
    /// Keep id of a kept board (`k=`, 32 hex).
    pub keep: Option<[u8; 16]>,
    /// Test keeper address (`keeper=<node>@<relay>`), read only for dev links.
    pub keeper: Option<String>,
    /// `p=1`: the link needs a typed password (never in the URL; older builds ignore the hint).
    pub password_hint: bool,
}

#[cfg(all(not(debug_assertions), feature = "dev-links"))]
compile_error!("feature `dev-links` must not be enabled in release builds");

#[cfg(debug_assertions)]
static DEV_LINKS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(cfg!(feature = "dev-links"));

/// Local testing (debug builds only): accept `http(s)://localhost|127.0.0.1|[::1]/b/…` links
/// and loopback `http://` relays from tickets. Release builds always keep https-only real hosts.
pub fn set_dev_links(on: bool) {
    #[cfg(debug_assertions)]
    DEV_LINKS.store(on, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(debug_assertions))]
    let _ = on;
}

/// Whether local testing origins and loopback `http://` ticket relays are allowed.
/// Always `false` in release builds.
pub fn dev_links() -> bool {
    #[cfg(debug_assertions)]
    {
        DEV_LINKS.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Parse a board link in the web form or the older `miref://board/<id>?peer=` form.
pub fn parse_board_link(link: &str) -> Result<BoardLink> {
    parse_board_link_in(link, dev_links())
}

/// Verify `<loopback>[:port]` authority at the start of `rest` (after scheme `://`) and return the tail.
fn loopback_tail(rest: &str) -> Option<&str> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(end);
    let (host, port) = match auth.strip_prefix('[') {
        Some(v6) => {
            let (h, after) = v6.split_once(']')?;
            match after {
                "" => (h, None),
                s => (h, Some(s.strip_prefix(':')?)),
            }
        }
        None => match auth.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (auth, None),
        },
    };
    let port_ok = match port {
        None => true,
        Some(p) => !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()),
    };
    let loopback = ["localhost", "127.0.0.1", "::1"].iter().any(|h| host.eq_ignore_ascii_case(h));
    (loopback && port_ok).then_some(tail)
}

/// `http(s)://<loopback>[:port]/b/` prefix stripped, for local web viewer and host tests.
fn strip_local_origin(link: &str) -> Option<&str> {
    let rest = link.strip_prefix("http://").or_else(|| link.strip_prefix("https://"))?;
    loopback_tail(rest)?.strip_prefix("/b/")
}

fn parse_board_link_in(link: &str, dev: bool) -> Result<BoardLink> {
    let link = link.trim();
    let rest = ["https://miref.e18.us/b/", "http://miref.e18.us/b/", "miref://b/", "miref://board/"].iter()
        .find_map(|p| link.strip_prefix(p))
        .or_else(|| if dev { strip_local_origin(link) } else { None })
        .context("not a miref board link")?;
    let cut = rest.find(['?', '#']).unwrap_or(rest.len());
    let (id, params) = (rest[..cut].trim_end_matches('/'), rest.get(cut + 1..).unwrap_or(""));
    ensure!(valid_board_id(id), "bad board id in link");
    let get = |key: &str| params.split(['&', '#', '?']).find_map(|p| p.strip_prefix(key))
        .filter(|v| !v.is_empty() && v.len() <= 4096).map(str::to_owned);
    let peer = get("t=").or_else(|| get("peer="));
    let grant = get("l=").zip(get("s="))
        .filter(|(l, s)| [l, s].iter().all(|v| v.len() <= 128 && v.bytes().all(|b| b.is_ascii_alphanumeric())));
    let keep = get("k=").and_then(|k| ref_keep::decode_hex_exact::<16>(&k.to_ascii_lowercase()).ok());
    let keeper = if dev { get("keeper=").filter(|k| k.split_once('@').is_some_and(|(n, r)| !n.is_empty() && !r.is_empty())) } else { None };
    let password_hint = get("p=").as_deref() == Some("1");
    Ok(BoardLink { board: id.into(), peer, grant, keep, keeper, password_hint })
}

/// Whether `href` is the web page without a board: the list of boards shared with this browser.
pub fn is_boards_page(href: &str) -> bool {
    href.split(['?', '#']).next().and_then(|path| path.split_once("://")).and_then(|(_, rest)| rest.split_once('/'))
        .is_some_and(|(_, path)| matches!(path.trim_end_matches('/'), "b" | "b/index.html"))
}

/// Parse a board link into its board id and inviter ticket.
pub fn parse_link(link: &str) -> Result<(String, Option<String>)> {
    let parsed = parse_board_link(link)?;
    Ok((parsed.board, parsed.peer))
}

pub(crate) fn peer_node(peer: &str) -> Option<String> {
    let peer = peer.trim();
    // EndpointAddr's postcard representation starts with the raw 32-byte public key.
    // PublicKey serializes as a fixed array for binary serializers (no length prefix).
    if peer.len() > 64 {
        if peer.len() > 4096 || !peer.len().is_multiple_of(2) || !peer.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
    }
    let node = if peer.len() == 52 || peer.len() == 64 { peer } else { peer.get(..64)? };
    // Check a real curve point rather than trusting a ticket's arbitrary leading bytes.
    if node.len() == 64 {
        let bytes: Option<Vec<_>> = (0..64).step_by(2)
            .map(|i| u8::from_str_radix(node.get(i..i + 2)?, 16).ok()).collect();
        let bytes: [u8; 32] = bytes?.try_into().ok()?;
        ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok()?;
        Some(node.to_lowercase())
    } else {
        // Base32 ids are accepted by the transport; normalize so the pinned owner matches its events.
        let mut bytes = Vec::new();
        let (mut acc, mut bits) = (0u32, 0u32);
        for b in node.bytes() {
            let v = match b.to_ascii_uppercase() {
                b'A'..=b'Z' => b.to_ascii_uppercase() - b'A', b'2'..=b'7' => b - b'2' + 26, _ => return None,
            };
            acc = (acc << 5) | u32::from(v);
            bits += 5;
            if bits >= 8 { bits -= 8; bytes.push((acc >> bits) as u8); }
            acc &= (1 << bits) - 1;
        }
        if acc != 0 { return None; }
        let bytes: [u8; 32] = bytes.try_into().ok()?;
        ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok()?;
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

fn read_varint(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let mut out = 0usize;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = *bytes.get(*pos)?;
        *pos += 1;
        out |= usize::from(b & 0x7f).checked_shl(shift)?;
        if b & 0x80 == 0 { return Some(out); }
        shift += 7;
    }
    None
}

/// Extract a relay URL embedded in a hex-encoded postcard `EndpointAddr` ticket, if present.
pub fn peer_ticket_relay(peer: &str) -> Option<String> {
    let peer = peer.trim();
    if peer.len() <= 64 || peer.len() > 4096 || !peer.len().is_multiple_of(2) { return None; }
    let bytes: Option<Vec<u8>> = (0..peer.len()).step_by(2)
        .map(|i| u8::from_str_radix(peer.get(i..i + 2)?, 16).ok()).collect();
    let bytes = bytes?;
    let mut pos = 32;
    let count = read_varint(&bytes, &mut pos)?;
    if count == 0 { return None; }
    // `BTreeSet<TransportAddr>` sorts `TransportAddr::Relay` (variant 0) before `Ip` (1) and `Custom` (2).
    if read_varint(&bytes, &mut pos)? != 0 { return None; }
    let len = read_varint(&bytes, &mut pos)?;
    let url = std::str::from_utf8(bytes.get(pos..pos.checked_add(len)?)?).ok()?;
    validate_relay_url(url).ok().filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("n0"))
}

/// Read the board's LAN configuration while ignoring obsolete settings.
pub fn config(core: &Core, board: &str) -> BoardSyncConfig {
    core.store.read("studio-sync.json").and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| serde_json::from_value(v.get("boards")?.get(board)?.clone()).ok()).unwrap_or_default()
}

/// Persist one board's LAN configuration, preserving Studio's other settings and recents.
pub fn set_config(core: &Core, board: &str, config: &BoardSyncConfig) -> Result<()> {
    ensure!(valid_board_id(board), "Invalid board id");
    let mut settings = core.store.read("studio-sync.json")
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let object = settings.as_object_mut().context("Invalid sync settings")?;
    let boards = object.entry("boards").or_insert_with(|| serde_json::json!({}));
    boards.as_object_mut().context("Invalid board settings")?.insert(board.into(), serde_json::to_value(config)?);
    core.store.write("studio-sync.json", &serde_json::to_vec(&settings)?)?;
    Ok(())
}

pub(crate) fn local_peer_user(core: &Core) -> net::PeerUser {
    let color = core.user_color();
    // Presence, cursors and comment authors all come from this one name, so a guest never shows up
    // as "Me" on someone else's screen (see `identity`).
    let name = crate::identity::author_name(core);
    core.auth
        .user
        .as_ref()
        .map(|u| net::PeerUser {
            name: name.clone(),
            email: u.email.clone(),
            color: color.clone(),
            picture: u.picture.clone(),
        })
        .or_else(|| {
            core.board_id
                .as_deref()
                .and_then(|board| access::device_peer_user(core, board))
                .map(|mut u| {
                    u.name = name.clone();
                    u.color = color.clone();
                    u
                })
        })
        .unwrap_or_else(|| net::PeerUser {
            name,
            color,
            ..Default::default()
        })
}

/// Push updated local profile settings (`displayName` / `userColor`) to an active transport.
pub(crate) fn update_user(core: &Core) -> Vec<Effect> {
    cut!();
    if !core.sync.started {
        return Vec::new();
    }
    vec![Effect::Net(net::Out::UpdateUser { user: local_peer_user(core) })]
}

/// Validate a custom relay URL for cross-network sync; empty string clears the override.
pub fn validate_relay_url(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > 512 {
        return Err(tr("Relay URL is too long (maximum 512 characters).").into_owned());
    }
    if trimmed.eq_ignore_ascii_case("n0") {
        return Ok("n0".into());
    }
    // Accept iroh's FQDN relay URLs whose hostname ends with a single dot (e.g. `https://relay.example.com./`).
    let normalized = strip_fqdn_dot(trimmed);
    let _ = crate::media::validate_http_url(normalized.as_deref().unwrap_or(trimmed)).map_err(|_| {
        tr("Enter a valid https:// or http:// relay URL, or leave blank for default.").into_owned()
    })?;
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(tr("Relay URL cannot include query parameters or fragments.").into_owned());
    }
    Ok(trimmed.to_owned())
}

fn strip_fqdn_dot(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("https://") { 8 } else if lower.starts_with("http://") { 7 } else { return None };
    let rest = &url[scheme_len..];
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(auth_end);
    if auth.starts_with('[') { return None; }
    let (host, port) = auth.split_once(':').map_or((auth, ""), |(h, p)| (h, p));
    let host_no_dot = host.strip_suffix('.')?;
    if host_no_dot.ends_with('.') { return None; }
    let port_part = if port.is_empty() { String::new() } else { format!(":{port}") };
    Some(format!("{}{}{}{}", &url[..scheme_len], host_no_dot, port_part, tail))
}

/// Whether global sync settings enable Internet relay connections.
pub fn internet_mode(core: &Core) -> bool {
    matches!(core.settings.get("syncConnection"), Some(crate::settings::Value::Text(v)) if v == "internet")
}

/// Global custom relay URL configured in Settings → Advanced (empty = default public relays in Internet mode).
pub fn configured_relay_url(core: &Core) -> &str {
    match core.settings.get("syncRelayUrl") {
        Some(crate::settings::Value::Text(url)) => url.trim(),
        _ => "",
    }
}

/// Resolved relay URL for `board`, combining per-board override and global Connection / Relay URL settings.
pub fn effective_relay(core: &Core, board: Option<&str>) -> Option<String> {
    effective_relay_with_default(core, board, DEFAULT_RELAY)
}

fn effective_relay_with_default(core: &Core, board: Option<&str>, build_default: &str) -> Option<String> {
    if board.is_some_and(|id| core.sync.lan_fallback.contains(id)) {
        return None;
    }
    let per_board = board.map(|id| config(core, id).relay_url).unwrap_or_default();
    let per_board = per_board.trim();
    if !per_board.is_empty() {
        return Some(per_board.to_owned());
    }
    if internet_mode(core) {
        let custom = configured_relay_url(core);
        Some(if custom.is_empty() { build_default.into() } else { custom.to_owned() })
    } else {
        None
    }
}

/// Whether `board` currently uses an internet relay rather than LAN-only sync.
pub fn uses_relay(core: &Core, board: Option<&str>) -> bool {
    effective_relay(core, board).is_some()
}

/// Dial ticket reported for `board` (falling back to the open board's legacy ticket field).
/// Strips any embedded relay URL when `board` is configured for LAN-only sync.
pub fn ticket_for<'a>(core: &'a Core, board: &str) -> Option<&'a str> {
    let raw = core.sync
        .tickets
        .get(board)
        .filter(|t| !t.is_empty())
        .map(String::as_str)
        .or_else(|| {
            (core.board_id.as_deref() == Some(board) && !core.sync.ticket.is_empty())
                .then_some(core.sync.ticket.as_str())
        })?;
    if !uses_relay(core, Some(board)) && peer_ticket_relay(raw).is_some() {
        raw.trim().get(..64)
    } else {
        Some(raw)
    }
}

fn scrub_ticket_for_board(core: &Core, board: &str, ticket: &str) -> String {
    if !uses_relay(core, Some(board)) && peer_ticket_relay(ticket).is_some() {
        core.device.node_id()
    } else {
        ticket.to_owned()
    }
}

fn scrub_lan_ticket(core: &mut Core, board: &str) {
    if uses_relay(core, Some(board)) {
        return;
    }
    let node = core.device.node_id();
    if let Some(ticket) = core.sync.tickets.get_mut(board)
        && peer_ticket_relay(ticket).is_some()
    {
        *ticket = node.clone();
    }
    if core.board_id.as_deref() == Some(board) && peer_ticket_relay(&core.sync.ticket).is_some() {
        core.sync.ticket = node;
    }
}

/// Board-scoped transport error currently recorded for `board`, if any.
pub fn board_error<'a>(core: &'a Core, board: &str) -> Option<&'a str> {
    core.sync
        .board_errors
        .get(board)
        .filter(|e| !e.is_empty())
        .map(String::as_str)
        .or_else(|| {
            (core.board_id.as_deref() == Some(board) && !core.sync.last_error.is_empty())
                .then_some(core.sync.last_error.as_str())
        })
}

pub(crate) fn board_started(core: &Core, board: &str) -> bool {
    core.sync.started_relays.contains_key(board)
        || (core.sync.started && core.sync.started_relays.is_empty())
}

fn sync_active_board_views(core: &mut Core, board: &str) {
    core.sync.ticket = core.sync
        .tickets
        .get(board)
        .filter(|t| !t.is_empty())
        .map(|t| scrub_ticket_for_board(core, board, t))
        .unwrap_or_default();
    core.sync.last_error = core.sync.board_errors.get(board).cloned().unwrap_or_default();
    core.sync.started_relay = core.sync.started_relays.get(board).cloned().flatten();
}

fn start_for(core: &mut Core, board: Option<&str>) -> Vec<Effect> {
    start_for_inner(core, board, false)
}

fn start_for_inner(core: &mut Core, board: Option<&str>, restart_keeper: bool) -> Vec<Effect> {
    let relay_url = effective_relay(core, board);
    let board_id = board.map(str::to_owned).or_else(|| core.board_id.clone()).unwrap_or_default();
    let already_same = if !board_id.is_empty() {
        core.sync.started_relays.get(&board_id) == Some(&relay_url)
    } else {
        core.sync.started && core.sync.started_relay == relay_url
    };
    if already_same {
        return vec![];
    }
    let was_started = core.sync.started;
    let restarting = if !board_id.is_empty() {
        core.sync.started_relays.contains_key(&board_id)
    } else {
        was_started
    };
    let has_other_boards = !board_id.is_empty()
        && core.sync.started_relays.keys().any(|b| b != &board_id);
    core.sync.started = true;
    if !board_id.is_empty() {
        core.sync.started_relays.insert(board_id.clone(), relay_url.clone());
        core.sync.board_errors.remove(&board_id);
        if restarting {
            core.sync.tickets.remove(&board_id);
        }
        if core.board_id.as_deref() == Some(board_id.as_str()) {
            core.sync.started_relay = relay_url.clone();
            core.sync.last_error.clear();
            if restarting {
                core.sync.ticket.clear();
            }
        }
    } else {
        core.sync.started_relay = relay_url.clone();
        core.sync.last_error.clear();
        if restarting {
            core.sync.ticket.clear();
        }
    }
    let user = local_peer_user(core);
    let mut effects = vec![Effect::Net(net::Out::Start { board: board_id.clone(), user, relay_url })];
    if keep::keeper(core).is_none()
        && let Some(addr) = default_keeper(core)
    {
        effects.extend(keep::set_keeper(core, Some(addr)));
    } else if let Some(addr) = keep::keeper(core) {
        effects.push(Effect::Net(net::Out::Keeper { addr: Some(addr.to_owned()) }));
    }
    // A fresh endpoint knows no keeper boards yet. When starting an additional board on an
    // already-live transport, leave sibling boards' keeper state untouched (the caller opens
    // `board_id` via `keep_open`). When restarting one board while siblings stay live, close
    // and reopen only `board_id` if kept rather than resetting sibling boards in `keep.run`.
    if !was_started || board_id.is_empty() {
        effects.extend(keep::restarted(core));
    } else if restart_keeper || restarting {
        if has_other_boards && keep::is_kept(core, &board_id) {
            let closed = keep::close(core, &board_id);
            if !closed.is_empty() {
                effects.extend(closed);
                effects.extend(keep::open(core, &board_id, None, None));
            }
        } else if !has_other_boards {
            effects.extend(keep::restarted(core));
        }
    }
    effects
}

/// Apply changes to global `syncConnection` or `syncRelayUrl` immediately on active sessions.
pub(crate) fn on_sync_settings_changed(core: &mut Core) -> Vec<Effect> {
    cut!();
    core.sync.lan_fallback.clear();
    let mut effects = restart_for_settings(core);
    let known: Vec<String> = core.sync.tickets.keys().cloned().chain(core.board_id.clone()).collect();
    for board in known {
        scrub_lan_ticket(core, &board);
    }
    effects.extend(keep::gate_changed(core));
    effects
}

fn restart_for_settings(core: &mut Core) -> Vec<Effect> {
    if !core.sync.started && core.sync.sessions.is_empty() && core.sync.started_relays.is_empty() {
        return Vec::new();
    }
    let mut boards: Vec<String> = core.sync.sessions.keys().cloned().collect();
    if boards.is_empty()
        && let Some(active) = core.board_id.clone()
    {
        boards.push(active);
    }
    let mut effects = Vec::new();
    for board in boards {
        let desired = effective_relay(core, Some(&board));
        if core.sync.started_relays.get(&board) == Some(&desired) {
            continue;
        }
        core.sync.started_relays.remove(&board);
        core.sync.tickets.remove(&board);
        core.sync.board_errors.remove(&board);
        if core.board_id.as_deref() == Some(board.as_str()) {
            core.sync.started_relay = None;
            core.sync.last_error.clear();
            core.sync.ticket.clear();
            core.sync.following = None;
        }
        let mut had_live = false;
        let mut stale_previews = Vec::new();
        if let Some(session) = core.sync.sessions.get_mut(&board) {
            session.peers.clear();
            session.peer_paths.clear();
            session.presence.clear();
            had_live = !session.peer_live.is_empty();
            session.peer_live.clear();
            session.held_live = None;
            if !session.remote_previews.is_empty() {
                stale_previews = std::mem::take(&mut session.remote_previews).into_keys().collect();
            }
            session.progress.clear();
            session.peer_versions.clear();
            session.have.clear();
            session.want.clear();
            session.on_demand.clear();
        }
        if core.board_id.as_deref() == Some(board.as_str()) {
            if !stale_previews.is_empty() {
                if let Some(doc) = core.board.as_ref() {
                    append_bound_connectors(doc, &mut stale_previews);
                }
                effects.push(Effect::Items { changed: stale_previews, deleted: Vec::new() });
            }
            if had_live {
                effects.push(Effect::View);
            }
        }
        effects.extend(start_for_inner(core, Some(&board), true));
        if core.sync.sessions.contains_key(&board) {
            let version = if core.board_id.as_deref() == Some(board.as_str()) {
                core.board.as_ref().map(Board::version).unwrap_or_default()
            } else {
                Vec::new()
            };
            effects.push(access::allow(core, &board));
            effects.push(Effect::Net(net::Out::Join {
                board: board.clone(),
                version,
                peers: access::dial_peers(core, &board),
            }));
            effects.extend(blobs(core, &board));
        }
    }
    effects
}

fn restart_board_transport(core: &mut Core, board: &str) -> Vec<Effect> {
    core.sync.started_relays.remove(board);
    core.sync.tickets.remove(board);
    core.sync.board_errors.remove(board);
    if core.board_id.as_deref() == Some(board) {
        core.sync.started_relay = None;
        core.sync.last_error.clear();
        core.sync.ticket.clear();
        core.sync.following = None;
    }
    let mut stale_previews = Vec::new();
    if let Some(session) = core.sync.sessions.get_mut(board) {
        session.peers.clear();
        session.peer_paths.clear();
        session.presence.clear();
        session.peer_live.clear();
        session.held_live = None;
        if !session.remote_previews.is_empty() {
            stale_previews = std::mem::take(&mut session.remote_previews).into_keys().collect();
        }
        session.progress.clear();
        session.peer_versions.clear();
        session.have.clear();
        session.want.clear();
        session.on_demand.clear();
    }
    let version = if core.board_id.as_deref() == Some(board) {
        core.board.as_ref().map(Board::version).unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut effects = start_for_inner(core, Some(board), true);
    if core.board_id.as_deref() == Some(board) && !stale_previews.is_empty() {
        if let Some(doc) = core.board.as_ref() {
            append_bound_connectors(doc, &mut stale_previews);
        }
        effects.push(Effect::Items { changed: stale_previews, deleted: Vec::new() });
    }
    effects.push(access::allow(core, board));
    effects.push(Effect::Net(net::Out::Join {
        board: board.into(),
        version,
        peers: access::dial_peers(core, board),
    }));
    effects.extend(blobs(core, board));
    effects.push(Effect::View);
    effects
}

/// Retry starting the sync transport for `board` using its saved relay configuration.
pub fn retry_connect(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    core.sync.lan_fallback.remove(board);
    core.sync.board_errors.remove(board);
    if core.board_id.as_deref() == Some(board) {
        core.sync.last_error.clear();
    }
    core.sync.auto_host_failed.remove(board);
    if core.sync.sessions.contains_key(board) {
        let mut effects = restart_board_transport(core, board);
        effects.extend(keep::gate_changed(core));
        return effects;
    }
    if core.board_id.as_deref() == Some(board) && core.board.is_some() {
        return host(core, board);
    }
    Vec::new()
}

/// Validate, save, and apply a custom relay URL for `board`, restarting active sync if needed.
pub fn set_relay_url(core: &mut Core, board: &str, raw: &str) -> Vec<Effect> {
    cut!();
    let clean = match validate_relay_url(raw) {
        Ok(url) => url,
        Err(message) => {
            core.sync.relay_draft = Some(raw.chars().take(512).collect());
            core.sync.relay_error = message;
            return vec![Effect::View];
        }
    };
    core.sync.relay_draft = None;
    core.sync.relay_error.clear();
    core.sync.board_errors.remove(board);
    if core.board_id.as_deref() == Some(board) {
        core.sync.last_error.clear();
    }
    let mut cfg = config(core, board);
    cfg.relay_url = clean.clone();
    if let Err(error) = set_config(core, board, &cfg) {
        return vec![Effect::Error(error.to_string()), Effect::View];
    }
    let desired = effective_relay(core, Some(board));
    let mut effects = if core.sync.sessions.contains_key(board)
        && core.sync.started_relays.get(board) != Some(&desired)
    {
        restart_board_transport(core, board)
    } else {
        scrub_lan_ticket(core, board);
        vec![Effect::View]
    };
    effects.extend(keep::gate_changed(core));
    effects
}

/// Host the open board, using a valid stored access record when present or requesting Google sign-in.
pub fn host(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    host_impl(core, board, true)
}

pub(crate) fn host_for_device_sync(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    host_impl(core, board, false)
}

fn host_impl(core: &mut Core, board: &str, embed_links: bool) -> Vec<Effect> {
    if !valid_board_id(board) || core.board_id.as_deref() != Some(board) || core.board.is_none() {
        return vec![Effect::Error(tr("Open a library board before sharing it.").into_owned())];
    }
    if access::record(core, board).is_none() {
        // A guest not admitted yet (say it only reached the board through the keeper) opens its link again.
        if let Some(link) = access::join_link(core, board) {
            return open_link(core, &link);
        }
        if keep::holds(core, board) {
            return vec![Effect::Error(tr("Ask the board owner for a new link.").into_owned())];
        }
    }
    let has_access = access::has_device_access(core, board);
    if !has_access && access::record(core, board).is_none() && !access::confirmed(core) {
        core.access.resume_host = Some(board.into());
        core.access.resume_link = None;
        return access::require_token(core);
    }
    if embed_links && let Some(effects) = crate::linked_images::carry::before_host(core, board) {
        return effects;
    }
    // A board shared for the first time: every original it holds so far exists only on this device
    // until a peer or Keeper confirms it, so it stays pinned (and counted as sending) after the flip.
    let newly_shared = !is_shared_board(core, board);
    let result = (|| -> Result<Vec<Effect>> {
        let access_effects = access::prepare_host(core, board)?;
        let version = core.board.as_ref().context("No board open")?.version();
        // Sharing was off here and is turned on by hand (a restart or reconnect finds it on already).
        if !config(core, board).lan {
            keep::set_online_off(core, board, false);
        }
        let mut cfg = config(core, board);
        cfg.lan = true;
        set_config(core, board, &cfg)?;
        core.sync.auto_host_failed.remove(board);
        core.auth.error.clear();
        core.auth.error_dismissed = false;
        core.auth.retry = None;
        let prev_synced = read_synced_version(core, board);
        let prev_remote = read_remote_version(core, board);
        let write_synced = prev_synced.is_none();
        let write_remote = if prev_remote.is_none() {
            Some(prev_synced.clone().unwrap_or_else(|| version.clone()))
        } else {
            None
        };
        let was_live = core.sync.sessions.contains_key(board);
        if !was_live {
            core.sync.started_relays.remove(board);
            core.sync.tickets.remove(board);
            if core.board_id.as_deref() == Some(board) {
                core.sync.ticket.clear();
                core.sync.started_relay = None;
            }
        }
        {
            let session = core.sync.sessions.entry(board.into()).or_default();
            if let Some(synced) = prev_synced {
                session.sent = synced.clone();
                session.synced = Some(synced);
            } else {
                session.sent = version.clone();
                session.synced = Some(version.clone());
            }
            if let Some(remote) = prev_remote {
                session.remote_synced = Some(remote);
            } else if let Some(initial) = &write_remote {
                session.remote_synced = Some(initial.clone());
            }
        }
        if write_synced {
            write_synced_version(core, board, &version);
        }
        if let Some(initial) = write_remote {
            write_remote_version(core, board, &initial);
        }
        if newly_shared {
            let held: Vec<String> = referenced_blobs(core)
                .into_iter()
                .filter(|hash| crate::library::has_blob(core, Some(board), hash))
                .collect();
            for hash in &held {
                note_pending_upload(core, board, hash);
            }
        }
        load_pending_uploads(core, board);
        let mut effects = start_for(core, Some(board));
        effects.extend(access_effects);
        effects.push(Effect::Net(net::Out::Join {
            board: board.into(),
            version,
            peers: access::dial_peers(core, board),
        }));
        effects.extend(keep_open(core, board, None, None));
        effects.extend(blobs(core, board));
        effects.push(Effect::View);
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Open a kept board at the keeper, or plan the D8 probe (spec 8.6) for a board not known to be kept: it runs from
/// [`tick`] when no peer answered within `KEEP_PROBE_WAIT_MS`, once per board and session.
fn keep_open(core: &mut Core, board: &str, hint: Option<[u8; 16]>, ticket_node: Option<String>) -> Vec<Effect> {
    // A `&p=1` link waits for the password before proving the link at the keeper (avoid a wasted bare-secret open).
    if core.access.password_required.contains_key(board) {
        let now = core.device.now_ms();
        let probe = core.sync.keep_probe.entry(board.into()).or_insert((now, None, None));
        probe.1 = hint.or(probe.1);
        probe.2 = ticket_node.or(probe.2.take());
        return Vec::new();
    }
    if keep::is_kept(core, board) || keep::pending_off(core, board).is_some() {
        return keep::open(core, board, None, None);
    }
    // A link with `k=` says the board is kept: open it at the keeper now, next to the ticket peer, instead of
    // after `KEEP_PROBE_WAIT_MS` with nobody answering (a kept board is opened at once on every later join too).
    if hint.is_some() && !core.sync.keep_probed.contains(board) && keep::keeper(core).is_some()
        && keep::allowed(core, board)
    {
        core.sync.keep_probe.remove(board);
        core.sync.keep_probed.insert(board.into());
        return keep::open(core, board, hint, ticket_node.as_deref());
    }
    if !core.sync.keep_probed.contains(board) {
        let now = core.device.now_ms();
        let probe = core.sync.keep_probe.entry(board.into()).or_insert((now, None, None));
        probe.1 = hint.or(probe.1);
        probe.2 = ticket_node.or(probe.2.take());
    }
    Vec::new()
}

/// Resume keeper opening after the user submits a link password (`submit_link_password`).
pub(crate) fn resume_keep_after_password(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let (hint, ticket_node) = core.sync.keep_probe.remove(board)
        .map(|(_, hint, node)| (hint, node))
        .unwrap_or((None, None));
    let hint = hint.or_else(|| keep::hint_keep(core, board));
    core.sync.keep_probed.remove(board);
    keep_open(core, board, hint, ticket_node)
}

/// A peer of `board` answered: no probe needed.
fn keep_answered(core: &mut Core, board: &str) {
    core.sync.keep_probe.remove(board);
}

/// The D8 probes that are due. Never while the Internet gate is closed (they wait for it).
fn keep_probe_tick(core: &mut Core) -> Vec<Effect> {
    if core.sync.keep_probe.is_empty() { return Vec::new(); }
    let now = core.device.now_ms();
    let due: Vec<String> = core.sync.keep_probe.iter()
        .filter(|(b, (since, _, _))| !core.access.password_required.contains_key(*b) && now.saturating_sub(*since) >= keep::KEEP_PROBE_WAIT_MS)
        .map(|(b, _)| b.clone()).collect();
    let mut effects = Vec::new();
    for board in due {
        let answered = core.sync.sessions.get(&board).is_some_and(|s| !s.peers.is_empty());
        if answered || keep::is_kept(core, &board) || !core.sync.sessions.contains_key(&board) {
            core.sync.keep_probe.remove(&board);
            continue;
        }
        if keep::keeper(core).is_none() || !keep::allowed(core, &board) { continue; }
        let Some((_, hint, node)) = core.sync.keep_probe.remove(&board) else { continue };
        core.sync.keep_probed.insert(board.clone());
        effects.extend(keep::open(core, &board, hint, node.as_deref()));
    }
    effects
}

pub(crate) fn refresh_join(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if !core.sync.sessions.contains_key(board) { return vec![]; }
    let version = if core.board_id.as_deref() == Some(board) {
        core.board.as_ref().map(Board::version).unwrap_or_default()
    } else { vec![] };
    vec![Effect::Net(net::Out::Join { board: board.into(), version, peers: access::dial_peers(core, board) })]
}

/// The owner stops sharing `board`: its online copy is taken down, then the session ends. The signed "off" waits
/// on this device until the keeper has it.
pub fn stop_sharing(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    if keep::is_kept(core, board) {
        match keep::take_down(core, board, false) {
            Ok(fx) => {
                effects.extend(fx);
                let mut cfg = config(core, board);
                cfg.keep = Some(true);
                let _ = set_config(core, board, &cfg);
            }
            // Never say "stopped" while links still open the online copy.
            Err(error) => return vec![Effect::Error(error.to_string()), Effect::View],
        }
    } else {
        // Not online yet: no automatic step shares it again, also one of a later sign-in.
        keep::set_online_off(core, board, true);
    }
    keep::cancel_waiting(core, board);
    effects.extend(leave(core, board));
    effects
}

/// A take-down the keeper has not confirmed, on a board that is open but not shared any more: start the transport
/// for it, so the online copy does not stay up (say the app quit before the answer).
fn resume_take_down(core: &mut Core, board: &str) -> Vec<Effect> {
    if !keep::take_down_waits(core, board) || core.sync.auto_host_failed.contains(board) { return Vec::new(); }
    let mut effects = start_for(core, Some(board));
    effects.extend(keep::open(core, board, None, None));
    effects
}

/// Start the transport for a background keeper job on a board that is not open. The flag says whether this call
/// started it for that board (then [`background_transport_end`] releases it).
pub(crate) fn background_transport(core: &mut Core, board: &str) -> (Vec<Effect>, bool) {
    cut!();
    if core.sync.started_relays.contains_key(board) { return (Vec::new(), false); }
    (start_for(core, Some(board)), true)
}

/// Release the transport of a background job. A session that began on the board meanwhile keeps it.
pub(crate) fn background_transport_end(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if core.sync.sessions.contains_key(board) { return Vec::new(); }
    core.sync.started_relays.remove(board);
    core.sync.tickets.remove(board);
    core.sync.board_errors.remove(board);
    if core.sync.started_relays.is_empty() && core.sync.sessions.is_empty() {
        core.sync.started = false;
        core.sync.started_relay = None;
    }
    vec![Effect::Net(net::Out::Leave { board: board.into() })]
}

/// The owner asked to send a failed take-down again: clear the error and the auto-host block, then reconnect only
/// for the take-down (the board is not shared again).
pub(crate) fn retry_take_down(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    core.sync.board_errors.remove(board);
    core.sync.auto_host_failed.remove(board);
    if core.board_id.as_deref() == Some(board) {
        core.sync.last_error.clear();
    }
    let mut effects = resume_take_down(core, board);
    effects.push(Effect::View);
    effects
}

/// Leave a session and disable its automatic LAN setting.
pub fn leave(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    core.sync.lan_fallback.remove(board);
    let removed = core.sync.sessions.remove(board);
    access::clear_board_peer_caps(core, board);
    clear_held_updates(core, board);
    core.sync.started_relays.remove(board);
    core.sync.tickets.remove(board);
    core.sync.board_errors.remove(board);
    core.sync.keep_probe.remove(board);
    core.sync.confirmed_blobs.remove(board);
    core.sync.auto_host_failed.remove(board);
    // Leaving a join still unanswered cancels it (or it was declined).
    if core.access.pending.remove(board).is_some() {
        access::drop_waiting(core, board);
    }
    access::drop_peer_ticket(core, board);
    if core.sync.started_relays.is_empty() && core.sync.sessions.is_empty() {
        core.sync.started = false;
        core.sync.started_relay = None;
    }
    if core.board_id.as_deref() == Some(board) {
        core.sync.following = None;
        core.sync.last_error.clear();
        core.sync.ticket.clear();
    }
    core.access.auto_open.remove(board);
    if matches!(&core.auth.retry, Some(crate::auth::RetryAction::Host(b)) if b == board) {
        core.auth.retry = None;
        core.auth.error.clear();
    }
    let mut cfg = config(core, board);
    cfg.lan = false;
    let mut effects = vec![Effect::Net(net::Out::Leave { board: board.into() }), Effect::View];
    if let Some(items_fx) = invalidate_removed_session_live(core, board, removed) {
        effects.push(items_fx);
    }
    effects.extend(keep::close(core, board));
    if let Err(error) = set_config(core, board, &cfg) { effects.push(Effect::Error(error.to_string())); }
    effects
}

/// Emit an `Effect::Items` invalidation (including bound connectors) when a torn-down session
/// held active remote live previews on the currently open board.
pub(crate) fn invalidate_removed_session_live(core: &Core, board: &str, removed: Option<Session>) -> Option<Effect> {
    if core.board_id.as_deref() != Some(board) {
        return None;
    }
    let session = removed?;
    if session.remote_previews.is_empty() {
        return None;
    }
    let mut changed: Vec<String> = session.remote_previews.into_keys().collect();
    if let Some(doc) = core.board.as_ref() {
        append_bound_connectors(doc, &mut changed);
    }
    Some(Effect::Items { changed, deleted: Vec::new() })
}

/// Drop remote live previews/drafts belonging to peers that can no longer write `board`
/// (e.g. after Editor→Viewer demotion or revocation) and invalidate affected open-board items.
pub(crate) fn prune_unwritable_live(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let unwritable: Vec<String> = core
        .sync
        .sessions
        .get(board)
        .map(|s| {
            s.peer_live
                .keys()
                .filter(|node| !access::can_write(core, board, node))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if unwritable.is_empty() {
        return Vec::new();
    }
    let is_open = core.board_id.as_deref() == Some(board);
    let active_board = is_open.then(|| core.board.as_ref()).flatten();
    let Some(session) = core.sync.sessions.get_mut(board) else { return Vec::new() };
    for node in unwritable {
        session.peer_live.remove(&node);
    }
    let changed = rebuild_remote_previews(session, active_board);
    if is_open && !changed.is_empty() {
        vec![Effect::Items { changed, deleted: Vec::new() }]
    } else {
        Vec::new()
    }
}

/// Append bound connectors for any committed item in `changed` that currently has an active remote preview
/// (e.g. locking an item locally snaps it and its bound connectors back immediately).
pub(crate) fn append_bound_connectors_for_remote_previews(core: &Core, board: &Board, changed: &mut Vec<String>) {
    cut!();
    let Some(board_id) = core.board_id.as_deref() else { return };
    let Some(session) = core.sync.sessions.get(board_id) else { return };
    if session.remote_previews.is_empty() {
        return;
    }
    if changed.iter().any(|id| session.remote_previews.contains_key(id)) {
        append_bound_connectors(board, changed);
    }
}

/// Hold committed local live previews across the send-gap until `Out::Doc` is flushed, while
/// clearing cancelled gestures immediately and preserving earlier held commits across overlapping
/// local gestures.
pub(crate) fn reconcile_held_live(
    core: &mut Core,
    pre_live: Option<crate::live::LivePresence>,
    post_live_active: bool,
    committed_local: bool,
) -> bool {
    let Some(id) = core.board_id.as_deref() else { return false };
    let Some(board) = core.board.as_ref() else { return false };
    let version = board.version();
    let can_write = core.caps.edit
        && core.library.locked_by.is_none()
        && !core.access.pending.contains_key(id)
        && access::can_write(core, id, &core.device.node_id());
    let Some(session) = core.sync.sessions.get_mut(id) else { return false };
    let has_unsent = can_write && !same_version(&session.sent, &version);
    if !has_unsent {
        return session.held_live.take().is_some();
    }
    if let Some(pre) = pre_live {
        if !post_live_active && committed_local {
            let next = match session.held_live.as_ref() {
                Some(existing) => crate::live::merge_live_presence(existing, &pre, board, false),
                None => pre,
            };
            let changed = session.held_live.as_ref() != Some(&next);
            session.held_live = Some(next);
            return changed;
        }
        return false;
    }
    if committed_local {
        return crate::live::prune_held_for_board(&mut session.held_live, board);
    }
    false
}

fn append_bound_connectors(board: &Board, changed: &mut Vec<String>) {
    if changed.is_empty() {
        return;
    }
    let snapshot: BTreeSet<String> = changed.iter().cloned().collect();
    for item in board.items() {
        if item.kind == ref_editor::Kind::Connector
            && (item.start_binding.as_deref().is_some_and(|id| snapshot.contains(id))
                || item.end_binding.as_deref().is_some_and(|id| snapshot.contains(id)))
            && !changed.contains(&item.id)
        {
            changed.push(item.id.clone());
        }
    }
}

fn rebuild_remote_previews(session: &mut Session, board: Option<&Board>) -> Vec<String> {
    let mut ordered: Vec<(u64, &crate::live::LivePreview)> = session
        .peer_live
        .values()
        .filter_map(|(seq, _, live)| live.preview.as_ref().map(|p| (*seq, p)))
        .collect();
    ordered.sort_by_key(|(seq, _)| *seq);
    let next = crate::live::merge_peer_previews(ordered.into_iter().map(|(_, p)| p));
    let mut changed = Vec::new();
    for (id, prev) in &session.remote_previews {
        if next.get(id) != Some(prev) {
            changed.push(id.clone());
        }
    }
    for (id, cur) in &next {
        if session.remote_previews.get(id) != Some(cur) && !changed.contains(id) {
            changed.push(id.clone());
        }
    }
    session.remote_previews = next;
    if let Some(board) = board {
        append_bound_connectors(board, &mut changed);
    }
    changed
}

pub(crate) fn build_presence(core: &Core) -> net::Presence {
    // Zero visible area marks a hidden page; older apps just stop drawing the pointer and selection.
    if core.sync.away { return net::Presence::default(); }
    let zoom = core.camera.zoom.max(1e-6);
    let a = core.camera.to_world([core.viewport[0], core.viewport[1]]);
    let b = core.camera.to_world([core.viewport[0] + core.viewport[2], core.viewport[1] + core.viewport[3]]);
    let top_left = [a[0].min(b[0]), a[1].min(b[1])];
    let live = if core.waiting_for_access() || core.modes.slideshow.is_some() {
        Vec::new()
    } else {
        let local = crate::live::build_local(core);
        let held = core
            .board_id
            .as_deref()
            .and_then(|id| core.sync.sessions.get(id))
            .and_then(|s| s.held_live.as_ref());
        match (held, local, core.board.as_ref()) {
            (Some(h), Some(l), Some(board)) => {
                crate::live::encode(&crate::live::merge_live_presence(h, &l, board, true))
            }
            (_, Some(l), _) => crate::live::encode(&l),
            (Some(h), None, _) => crate::live::encode(h),
            (None, None, _) => Vec::new(),
        }
    };
    net::Presence {
        cursor: core.sync.local_cursor,
        drag_rect: core.sync.local_drag_rect,
        selection: core.selection.iter().take(crate::live::MAX_PEER_SELECTION_IDS).cloned().collect(),
        viewport: [top_left[0], top_left[1], core.viewport[2] / zoom, core.viewport[3] / zoom],
        live,
    }
}

/// One colour per person for the pointer, the selection and drafts: the one they chose, else the one of their avatar.
/// The default setting is nobody's choice; drawing it made one person look like two.
fn peer_color(index: usize, peer: &net::PeerUser) -> u32 {
    let colors = crate::theme::PEER_COLORS;
    crate::theme::parse_hex_rgba(&peer.color)
        .filter(|_| !peer.color.eq_ignore_ascii_case(crate::settings::DEFAULT_USER_COLOR))
        .unwrap_or(colors[(index + 1) % colors.len()])
}

/// Whether a teammate's page is hidden: it then announces no visible area at all.
pub(crate) fn peer_away(presence: &net::Presence) -> bool {
    presence.viewport == [0.; 4] && presence.cursor.is_none() && presence.selection.is_empty()
}

/// The page was hidden or shown again.
pub(crate) fn set_away(core: &mut Core, away: bool) -> Vec<Effect> {
    if core.sync.away == away { return Vec::new(); }
    core.sync.away = away;
    presence_effect(core).into_iter().collect()
}

pub(crate) fn presence_effect(core: &Core) -> Option<Effect> {
    if core.waiting_for_access() || core.board.is_none() {
        return None;
    }
    let id = core.board_id.as_deref()?;
    if !board_started(core, id) || !core.sync.sessions.contains_key(id) {
        return None;
    }
    Some(Effect::Net(net::Out::Presence { board: id.into(), presence: build_presence(core) }))
}

/// Stop following a teammate; returns `true` when follow mode was active.
pub fn stop_following(core: &mut Core) -> bool {
    core.sync.following.take().is_some()
}

fn follow_camera(core: &mut Core, board: &str, node: &str) -> bool {
    if crate::modes::camera_locked(core) || core.modes.slideshow.is_some() || core.waiting_for_access() {
        return false;
    }
    if core.viewport[2] <= 0.0 || core.viewport[3] <= 0.0 {
        return false;
    }
    let Some(presence) = core.sync.sessions.get(board).and_then(|s| s.presence.get(node)).cloned() else {
        return false;
    };
    let [vx, vy, vw, vh] = presence.viewport;
    let flip_x = core.camera.flip_x;
    let target = if vx.is_finite() && vy.is_finite() && vw.is_finite() && vh.is_finite() && vw > 1.0 && vh > 1.0 {
        let zoom = (core.viewport[2] / vw)
            .min(core.viewport[3] / vh)
            .clamp(crate::camera::ZOOM_MIN, crate::camera::ZOOM_MAX);
        let cx = vx + vw / 2.0;
        let cy = vy + vh / 2.0;
        let vc = core.viewport_center();
        let sx = if flip_x { -zoom } else { zoom };
        crate::camera::Camera { x: vc[0] - cx * sx, y: vc[1] - cy * zoom, zoom, flip_x }
    } else if let Some([cx, cy]) = presence.cursor.filter(|p| p[0].is_finite() && p[1].is_finite()) {
        let zoom = core.camera.zoom;
        let vc = core.viewport_center();
        let sx = if flip_x { -zoom } else { zoom };
        crate::camera::Camera { x: vc[0] - cx * sx, y: vc[1] - cy * zoom, zoom, flip_x }
    } else if !presence.selection.is_empty()
        && let Some(doc) = core.board.as_ref()
    {
        let items: Vec<_> = presence
            .selection
            .iter()
            .filter_map(|id| doc.get(id))
            .filter(|item| core.modes.shows(item))
            .collect();
        let Some(ext) = crate::camera::extent(&items) else { return false };
        crate::camera::Camera::fit_flipped(ext, core.viewport, flip_x)
    } else {
        return false;
    };
    if target != core.camera {
        core.camera = target;
        true
    } else {
        false
    }
}

/// Click a peer avatar: jump to their viewport/cursor and toggle live follow mode.
pub fn jump_or_follow(core: &mut Core, node: &str) -> Vec<Effect> {
    if core.modes.slideshow.is_some() || core.waiting_for_access() {
        return Vec::new();
    }
    if core.sync.following.as_deref() == Some(node) {
        core.sync.following = None;
        return vec![Effect::View];
    }
    if crate::modes::camera_locked(core) {
        return vec![Effect::Notice(tr("Unlock the canvas to follow a teammate.").into_owned()), Effect::View];
    }
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    let exists = core.sync.sessions.get(&board).is_some_and(|s| s.peers.contains_key(node));
    if !exists {
        return Vec::new();
    }
    core.sync.following = Some(node.to_owned());
    let moved = follow_camera(core, &board, node);
    let mut effects = vec![Effect::View];
    if moved && let Some(presence) = presence_effect(core) {
        effects.push(presence);
    }
    effects
}

/// Flush local updates and announce the current view, without echoing imported remote operations.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = crate::panels::toasts::tick(core);
    // The loading line comes after a moment and goes when nothing arrives any more.
    let loading = load_progress(core).is_some();
    if std::mem::replace(&mut core.sync.loading_shown, loading) != loading { effects.push(Effect::View); }
    // The last one who has the pictures left, or the first one came: what stands in for them changes.
    let come = pictures_come(core);
    if std::mem::replace(&mut core.sync.pictures_come, come) != come
        && open_session(core).is_some_and(|s| !s.want.is_empty())
    {
        if let Some(session) = core.board_id.as_ref().and_then(|id| core.sync.sessions.get_mut(id)) { session.small_since = None; }
        effects.push(Effect::BoardChanged);
    }
    // Small copies that do not come: their originals are asked for after all.
    if core.sync.screen_density.is_some() && open_session(core).is_some_and(|s| s.small_since.is_some_and(|since| since != SMALL_GIVEN_UP))
    {
        effects.extend(prioritize_visible(core));
    }
    effects.extend(crate::panels::import_progress::tick(core));
    // Catch-up entries whose last one did not come: import them before the keep state is saved.
    for entry in keep::take_held(core) {
        match import_kept(core, entry) {
            Ok(fx) => effects.extend(fx),
            Err(error) => effects.push(Effect::Error(format!("{error:#}"))),
        }
    }
    effects.extend(keep::tick(core));
    effects.extend(crate::akey::tick(core));
    effects.extend(keep_probe_tick(core));
    effects.extend(access::tick_pending(core));
    effects.extend(crate::panels::share::tick(core));
    if core.access.pending.keys().any(|id| Some(id.as_str()) != core.board_id.as_deref()) {
        effects.push(Effect::View);
    }
    let Some(id) = core.board_id.clone() else { return effects; };
    if !core.sync.sessions.contains_key(&id) {
        if config(core, &id).lan
            && !core.sync.auto_host_failed.contains(&id)
            && !core.auth.busy
            && (access::has_device_access(core, &id) || core.auth.user.is_some())
        {
            effects.extend(host(core, &id));
        } else {
            effects.extend(resume_take_down(core, &id));
        }
        return effects;
    }
    if !board_started(core, &id) {
        if access::waiting_text(core, &id).is_some() { effects.push(Effect::View); }
        return effects;
    }
    let Some(board) = core.board.as_ref() else {
        if access::waiting_text(core, &id).is_some() { effects.push(Effect::View); }
        return effects;
    };
    let version = board.version();
    if core.caps.edit
        && !core.access.pending.contains_key(&id)
        && access::can_write(core, &id, &core.device.node_id())
    {
        let send_since = {
            let session = core.sync.sessions.get(&id).unwrap();
            if !same_version(&session.sent, &version) {
                Some(session.sent.clone())
            } else {
                None
            }
        };
        if let Some(since) = send_since {
            crate::library::record_pending_edits(core, &id);
            match core.board.as_ref().unwrap().updates_since(&since) {
                Ok(bytes) => {
                    let session = core.sync.sessions.get_mut(&id).unwrap();
                    session.sent = version.clone();
                    session.held_live = None;
                    effects.push(Effect::Net(net::Out::Doc { board: id.clone(), to: None, bytes }));
                }
                Err(error) => {
                    if let Some(session) = core.sync.sessions.get_mut(&id) {
                        session.sent = version.clone();
                        session.held_live = None;
                    }
                    effects.push(Effect::Error(error.to_string()));
                }
            }
        } else if let Some(session) = core.sync.sessions.get_mut(&id) {
            session.held_live = None;
        }
    } else {
        // A viewer must never flush local edits after a later promotion, while preserving
        // any persisted unsent-edits marker until the access discard rule runs.
        let session = core.sync.sessions.get_mut(&id).unwrap();
        session.held_live = None;
        if session.synced.as_deref().is_none_or(|s| same_version(s, &version)) {
            session.sent = version;
        }
    }
    effects.push(Effect::Net(net::Out::Presence { board: id.clone(), presence: build_presence(core) }));
    // Drop remote live previews/drafts from peers whose presence went silent (hang / network stall).
    let now_ms = core.device.now_ms();
    let expired_changed = if let Some(session) = core.sync.sessions.get_mut(&id) {
        let before = session.peer_live.len();
        session.peer_live.retain(|_, (_, at, _)| {
            now_ms.saturating_sub(*at) < crate::live::PEER_PREVIEW_TIMEOUT_MS
        });
        if session.peer_live.len() != before {
            Some(rebuild_remote_previews(session, core.board.as_ref()))
        } else {
            None
        }
    } else {
        None
    };
    if let Some(changed) = expired_changed {
        if !changed.is_empty() {
            effects.push(Effect::Items { changed, deleted: Vec::new() });
        }
        effects.push(Effect::View);
    }
    effects.extend(blobs(core, &id));
    if access::waiting_text(core, &id).is_some() { effects.push(Effect::View); }
    effects
}

/// Waiting devices, viewers, and boards locked by another machine cannot change the board.
pub fn read_only(core: &Core) -> bool {
    if core.library.locked_by.is_some() {
        return true;
    }
    let Some(board) = core.board_id.as_deref() else { return false; };
    if !core.sync.sessions.contains_key(board) { return crate::devsync::joining(core, board); }
    if core.access.pending.contains_key(board) {
        // A first-time guest of an edit link may edit the copy it opened from the keeper (spec 8.2).
        return keep::link_role(core, board) != Some(access::Role::Editor);
    }
    !access::can_write(core, board, &core.device.node_id())
}

/// Whether this device may add, reply to and resolve comments on the open board (`Role::comments`; board
/// editors, Commenters, and a first-time guest of an edit or comment link on its kept copy).
pub fn can_comment(core: &Core) -> bool {
    if core.library.locked_by.is_some() {
        return false;
    }
    let Some(board) = core.board_id.as_deref() else { return true; };
    if !core.sync.sessions.contains_key(board) { return !crate::devsync::joining(core, board); }
    if core.access.pending.contains_key(board) {
        return keep::link_role(core, board).is_some_and(access::Role::comments);
    }
    access::can_comment(core, board, &core.device.node_id())
}

/// Join a Studio share link, pinning the owner's key before accepting a record or document.
pub fn open_link(core: &mut Core, link: &str) -> Vec<Effect> {
    cut!();
    open_link_in(core, link, dev_links())
}

fn open_link_in(core: &mut Core, link: &str, dev: bool) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        let BoardLink { board: id, peer, grant, keep: keep_hint, keeper, password_hint } = parse_board_link_in(link, dev)?;
        core.access.web_list = false;
        let current = access::record(core, &id);
        let me = core.device.node_id();
        let role = current.as_ref().and_then(|r| access::role_of(r, &me));
        let admitted = role.is_some();
        let recovering = core.access.recovery_key.as_ref().is_some_and(|(b, _)| *b == id);
        // A guest not admitted yet opened the board with no link (say the web page `/b/<board>`): its saved link.
        if !admitted && peer.is_none() && grant.is_none() && !recovering
            && let Some(saved) = access::join_link(core, &id).filter(|l| l != link)
        {
            return Ok(open_link_in(core, &saved, dev));
        }
        if !admitted && grant.is_none() && !recovering {
            access::drop_stale_token(core);
        }
        if !admitted && grant.is_none() && !recovering && core.access.token.is_none() {
            core.access.resume_link = Some(link.into());
            core.access.resume_host = None;
            if !core.caps.share_manage {
                // Web: a sign-in popup needs a user gesture, so the Share panel asks for it (no `auth.busy` here).
                core.access.share_board = Some(id.clone());
                core.dialog = Some(crate::ui::Panel::Share);
                return Ok(vec![Effect::View]);
            }
            return Ok(access::require_token(core));
        }
        let owner = current.as_ref().map(|r| r.body.owner_node.clone())
            .or_else(|| peer.as_deref().and_then(peer_node)).context(tr("Ask the board owner for a new link."))?;
        ensure!(admitted || owner != me, "{}", tr("This board has no access list on this device."));
        let mut effects = Vec::new();
        if core.board_id.as_deref() != Some(&id) {
            if core.store.read(&format!("boards/{id}/doc.loro")).is_some() {
                effects.extend(crate::library::open(core, &id));
            } else {
                effects.extend(crate::library::close_board(core));
                core.board = None;
                core.selection.clear();
                core.board_id = Some(id.clone());
                crate::library::reset_state_keeping_session(core);
                effects.push(Effect::BoardChanged);
            }
            sync_active_board_views(core, &id);
        }
        if !admitted {
            if grant.is_some() {
                access::save_join_link(core, &id, link);
            }
            // `p=1`: ask for the password before the first join request instead of after a refusal.
            if password_hint && let Some((link_id, _)) = &grant
                && !core.access.password_required.contains_key(&id)
            {
                core.access.password_required.insert(id.clone(), link_id.clone());
            }
            core.access.sign_in.remove(&id);
            core.access.pending.insert(id.clone(), access::Pending {
                owner, since: core.device.now_ms(), asked_at: None, approval_confirmed: false, retried: false, grant,
            });
            if !recovering {
                access::note_waiting(core, &id, link);
            }
            core.selection.clear();
            core.popover = None;
            core.dialog = Some(crate::ui::Panel::Share);
        }
        core.access.notice.remove(&id);
        load_pending_uploads(core, &id);
        let mut version = core.board.as_ref().map(Board::version).unwrap_or_default();
        let prev_synced = read_synced_version(core, &id);
        let prev_remote = read_remote_version(core, &id);
        let has_board = core.board.is_some();
        let write_synced = has_board && prev_synced.is_none();
        let write_remote = if has_board && prev_remote.is_none() {
            Some(prev_synced.clone().unwrap_or_else(|| version.clone()))
        } else {
            None
        };
        let was_live = core.sync.sessions.contains_key(&id);
        if !was_live {
            core.sync.started_relays.remove(&id);
            core.sync.tickets.remove(&id);
            if core.board_id.as_deref() == Some(id.as_str()) {
                core.sync.ticket.clear();
                core.sync.started_relay = None;
            }
        }
        {
            let session = core.sync.sessions.entry(id.clone()).or_default();
            if has_board {
                if let Some(synced) = prev_synced {
                    session.sent = synced.clone();
                    session.synced = Some(synced);
                } else {
                    session.sent = version.clone();
                    session.synced = Some(version.clone());
                }
                if let Some(remote) = prev_remote {
                    session.remote_synced = Some(remote);
                } else if let Some(initial) = &write_remote {
                    session.remote_synced = Some(initial.clone());
                }
            } else {
                session.sent.clear();
                session.synced = None;
                session.remote_synced = None;
            }
        }
        if write_synced {
            write_synced_version(core, &id, &version);
        }
        if let Some(initial) = write_remote {
            write_remote_version(core, &id, &initial);
        }
        if admitted && !access::can_write(core, &id, &core.device.node_id()) && unsent_changes_for(core, &id) {
            effects.extend(discard_unsent_for_viewer_inner(core, &id, false, true));
            version.clear();
        }
        let members = access::dial_nodes(core, &id);
        let peer = peer.filter(|ticket| {
            !admitted || peer_node(ticket).is_some_and(|node| members.contains(&node))
        });
        // A later relaunch with no link rejoins through these addresses (see `access::dial_peers`),
        // saved only once a signed record admits this device and lists the ticket's node. A bare node id
        // (say a replayed `.join` link) carries no address and must not replace a held ticket.
        if let Some(ticket) = peer.as_deref()
            && ticket.trim().len() > 64
            && peer_node(ticket).is_some_and(|node| node != me)
        {
            access::offer_peer_ticket(core, &id, ticket);
        }
        let mut cfg = config(core, &id);
        cfg.lan = true;
        // A fresh ticket from an inviter can replace or clear a guest's saved board relay.
        if role != Some(access::Role::Owner) && let Some(ticket) = peer.as_deref() {
            match peer_ticket_relay(ticket) {
                Some(url) if ticket_relay_allowed(&url, dev) => {
                    cfg.relay_url = if is_n0_ticket_relay(&url) { "n0".into() } else { url };
                }
                None => cfg.relay_url.clear(),
                Some(_) => {}
            }
        }
        set_config(core, &id, &cfg)?;
        let mut transport = start_for(core, Some(&id));
        transport.append(&mut effects);
        effects = transport;
        if let Some(addr) = keeper {
            effects.extend(keep::set_link_keeper(core, addr));
        }
        effects.push(access::allow(core, &id));
        let mut peers: Vec<String> = peer.iter().cloned().collect();
        let ticket_node = peer.as_deref().and_then(peer_node);
        for node in members {
            if ticket_node.as_deref() != Some(node.as_str()) && !peers.contains(&node) {
                peers.push(node);
            }
        }
        effects.push(Effect::Net(net::Out::Join { board: id.clone(), version, peers }));
        effects.extend(keep_open(core, &id, keep_hint, ticket_node));
        effects.push(Effect::View);
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Relays from a ticket: https only, plus loopback plain http (e.g. `iroh-relay --dev`) when testing locally.
fn ticket_relay_allowed(url: &str, dev: bool) -> bool {
    let url = url.to_ascii_lowercase();
    url.starts_with("https://")
        || (dev && url.strip_prefix("http://").and_then(loopback_tail).is_some())
}

/// The ticket has already passed relay URL validation, so its authority has no userinfo.
fn is_n0_ticket_relay(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else { return false };
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase().ends_with(".relay.n0.iroh.link")
}

fn authorized(core: &Core, board: &str, node: &str) -> bool {
    core.sync.sessions.contains_key(board) && !core.access.pending.contains_key(board)
        && access::record(core, board).is_some_and(|r| {
            access::role_of(&r, node).is_some()
                && access::role_of(&r, &core.device.node_id()).is_some()
        })
}

/// Handle transport events; peers never acquire write access through their announced identity.
pub fn on_net(core: &mut Core, incoming: net::In) -> Vec<Effect> {
    cut!();
    let result = on_net_inner(core, incoming);
    result.unwrap_or_else(|error| vec![Effect::Error(error.to_string())])
}

/// A connection error in plain words. The raw text goes out as `Effect::Error`, which only reaches the log because a
/// toast is queued already.
fn push_net_error(core: &mut Core) {
    crate::panels::toasts::push_error(core, tr("Can't connect"), tr("Check your internet."));
}

fn on_net_inner(core: &mut Core, incoming: net::In) -> Result<Vec<Effect>> {
    match incoming {
        net::In::Started { board, node, ticket } => {
            ensure!(node == core.device.node_id(), "Transport device key does not match core device key");
            if !board.is_empty() {
                let known = core.sync.started_relays.contains_key(&board)
                    || core.sync.sessions.contains_key(&board)
                    || core.board_id.as_deref() == Some(board.as_str());
                if !known {
                    return Ok(vec![]);
                }
                // Never leak an internet relay URL into a LAN-only board's ticket/share link.
                let clean_ticket = if !uses_relay(core, Some(&board)) && peer_ticket_relay(&ticket).is_some() {
                    node
                } else {
                    ticket
                };
                core.sync.tickets.insert(board.clone(), clean_ticket.clone());
                core.sync.board_errors.remove(&board);
                if core.board_id.as_deref() == Some(board.as_str()) {
                    core.sync.ticket = clean_ticket;
                    core.sync.last_error.clear();
                }
                let mut effects = crate::panels::share::finish_copy(core, &board);
                effects.push(Effect::View);
                return Ok(effects);
            } else {
                let clean_ticket = if let Some(active) = core.board_id.as_deref()
                    && !uses_relay(core, Some(active))
                    && peer_ticket_relay(&ticket).is_some()
                {
                    node
                } else {
                    ticket
                };
                if let Some(active) = core.board_id.clone() {
                    core.sync.tickets.insert(active.clone(), clean_ticket.clone());
                    core.sync.board_errors.remove(&active);
                }
                core.sync.ticket = clean_ticket;
                core.sync.last_error.clear();
            }
            let mut effects = match core.board_id.clone() {
                Some(active) => crate::panels::share::finish_copy(core, &active),
                None => Vec::new(),
            };
            effects.push(Effect::View);
            Ok(effects)
        }
        net::In::FirewallBlocked(blocked) => {
            if core.sync.firewall_blocked != blocked {
                core.sync.firewall_blocked = blocked;
                Ok(vec![Effect::View])
            } else {
                Ok(vec![])
            }
        }
        net::In::BoardError { board, message } => {
            crate::panels::share::drop_copy(core, &board);
            keep::background_failed(core, &board, 0);
            // The relay failed under a board this device hosts: keep sharing on the local network instead of
            // leaving it. Its tickets stay relay-less, so invite links are not copyable (see share.rs).
            if uses_relay(core, Some(&board))
                && core.sync.sessions.contains_key(&board)
                && core.board_id.as_deref() == Some(board.as_str())
                && access::record(core, &board).is_some_and(|r| r.body.owner_node == core.device.node_id())
            {
                core.sync.lan_fallback.insert(board.clone());
                core.sync.sessions.remove(&board);
                core.sync.started_relays.remove(&board);
                core.sync.tickets.remove(&board);
                core.sync.ticket.clear();
                crate::panels::toasts::push_warn(
                    core,
                    tr("Can't connect"),
                    tr("Check your internet.").into_owned(),
                );
                let mut effects = host(core, &board);
                if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                    // A toast is queued already, so this line only reaches the log.
                    effects.push(Effect::Notice(message));
                    return Ok(effects);
                }
                // Hosting on the LAN failed too: fall through to the plain error below.
                effects.clear();
                core.sync.lan_fallback.remove(&board);
            }
            core.sync.auto_host_failed.insert(board.clone());
            let removed = core.sync.sessions.remove(&board);
            core.sync.started_relays.remove(&board);
            core.sync.tickets.remove(&board);
            core.sync.keep_probe.remove(&board);
            core.sync.board_errors.insert(board.clone(), message.clone());
            if core.sync.started_relays.is_empty() && core.sync.sessions.is_empty() {
                core.sync.started = false;
                core.sync.started_relay = None;
            }
            if core.board_id.as_deref() == Some(board.as_str()) {
                core.sync.following = None;
                core.sync.ticket.clear();
                core.sync.last_error = message.clone();
                push_net_error(core);
                let mut effects = vec![Effect::Error(message), Effect::View];
                if let Some(session) = removed && !session.remote_previews.is_empty() {
                    let mut changed: Vec<String> = session.remote_previews.into_keys().collect();
                    if let Some(doc) = core.board.as_ref() {
                        append_bound_connectors(doc, &mut changed);
                    }
                    effects.push(Effect::Items { changed, deleted: Vec::new() });
                }
                Ok(effects)
            } else {
                Ok(vec![Effect::View])
            }
        }
        net::In::Error(error) => {
            for board_id in core.sync.sessions.keys() {
                core.sync.auto_host_failed.insert(board_id.clone());
            }
            if let Some(board_id) = &core.board_id {
                core.sync.auto_host_failed.insert(board_id.clone());
            }
            let active_changed: Vec<String> = core
                .board_id
                .as_deref()
                .and_then(|id| core.sync.sessions.get(id))
                .map(|s| s.remote_previews.keys().cloned().collect())
                .unwrap_or_default();
            core.sync.sessions.clear();
            core.sync.started_relays.clear();
            core.sync.tickets.clear();
            core.sync.board_errors.clear();
            core.sync.keep_probe.clear();
            core.sync.following = None;
            core.sync.ticket.clear();
            core.sync.started = false;
            core.sync.started_relay = None;
            core.sync.last_error = error.clone();
            push_net_error(core);
            let mut effects = vec![Effect::Error(error), Effect::View];
            if !active_changed.is_empty() {
                let mut changed = active_changed;
                if let Some(doc) = core.board.as_ref() {
                    append_bound_connectors(doc, &mut changed);
                }
                effects.push(Effect::Items { changed, deleted: Vec::new() });
            }
            Ok(effects)
        }
        net::In::Access { board, node, bytes } => {
            if !core.sync.sessions.contains_key(&board) { return Ok(vec![]); }
            let effects = access::on_message(core, &board, &node, &bytes);
            access::confirm_peer_ticket(core, &board);
            effects
        }
        net::In::PeerCaps { board, node, share2 } => {
            let Some(session) = core.sync.sessions.get(&board) else { return Ok(vec![]) };
            let confirmed = session.peers.contains_key(&node);
            access::set_peer_share2(core, &board, &node, share2);
            Ok(if share2 && confirmed { comments_join(core, &board) } else { Vec::new() })
        }
        net::In::PeerPath { board, node, path } => {
            let Some(session) = core.sync.sessions.get_mut(&board) else { return Ok(vec![]) };
            if !session.peers.contains_key(&node) { return Ok(vec![]); }
            let changed = session.peer_paths.insert(node, path) != Some(path);
            Ok(if changed { vec![Effect::View] } else { Vec::new() })
        }
        net::In::CommentsHello { board, node, version } => Ok(on_comments_hello(core, &board, &node, &version)),
        net::In::CommentsUpdate { board, node, bytes } => Ok(on_comments_update(core, &board, &node, &bytes)),
        net::In::PeerSeen { board, node } => {
            if !core.sync.sessions.contains_key(&board) { return Ok(vec![]); }
            keep_answered(core, &board);
            let mut effects = access::peer_seen(core, &board, &node);
            if !effects.is_empty() && core.access.pending.contains_key(&board) {
                effects.push(Effect::View);
            }
            Ok(effects)
        }
        net::In::PeerUp { board, node, user: announced } => {
            if !authorized(core, &board, &node) { return Ok(vec![]); }
            let record = access::record(core, &board).context("no access record")?;
            // Guests from a guest link are admitted too; they have a name but no account.
            let (recorded, email, picture) = access::identity(&record, &node).context("unknown peer")?;
            // A peer's own announcement is the same identity its comments carry. Old builds
            // announce the placeholder "Me"/"You" for unsigned guests; those keep the admitted name.
            let announced_name = announced.name.trim();
            let name = if announced_name.is_empty() || crate::identity::is_self_alias(announced_name) {
                recorded
            } else {
                announced_name.to_owned()
            };
            let color = if crate::theme::parse_hex_rgba(&announced.color).is_some() {
                announced.color
            } else {
                "#2458d3".into()
            };
            let user = net::PeerUser { name, email, picture: picture.clone(), color };
            let Some(session) = core.sync.sessions.get_mut(&board) else { return Ok(vec![]) };
            session.peers.insert(node.clone(), user);
            keep_answered(core, &board);
            let mut effects = access::peer_seen(core, &board, &node);
            core.queue_avatar_fetch(&picture, &mut effects);
            // Spec 6.4: a peer that connects learns the keep record.
            effects.extend(keep::share_record(core, &board));
            effects.push(Effect::View);
            Ok(effects)
        }
        net::In::PeerDown { board, node } => {
            access::peer_down(core, &board, &node);
            access::clear_peer_share2(core, &board, &node);
            if let Some(session) = core.sync.sessions.get_mut(&board) { session.comments_peer_versions.remove(&node); }
            let active_board = (core.board_id.as_deref() == Some(board.as_str()))
                .then(|| core.board.as_ref())
                .flatten();
            let mut changed = Vec::new();
            if let Some(session) = core.sync.sessions.get_mut(&board) {
                session.peers.remove(&node);
                session.peer_paths.remove(&node);
                session.presence.remove(&node);
                session.peer_versions.remove(&node);
                if session.peer_live.remove(&node).is_some() {
                    changed = rebuild_remote_previews(session, active_board);
                }
                if session.peers.is_empty()
                    && let Some(synced) = session.synced.clone()
                {
                    session.sent = synced;
                }
            }
            if core.board_id.as_deref() == Some(&board) && core.sync.following.as_deref() == Some(&node) {
                core.sync.following = None;
            }
            let mut effects = Vec::new();
            if !changed.is_empty() && core.board_id.as_deref() == Some(board.as_str()) {
                effects.push(Effect::Items { changed, deleted: Vec::new() });
            }
            effects.push(Effect::View);
            Ok(effects)
        }
        net::In::DocHello { board, node, version } => {
            if !authorized(core, &board, &node) { return Ok(vec![]); }
            let prev_peer_ver = core
                .sync
                .sessions
                .get_mut(&board)
                .and_then(|s| s.peer_versions.insert(node.clone(), version.clone()));
            let loaded_board = if core.board_id.as_deref() == Some(&board) {
                None
            } else {
                core.store.read(&format!("boards/{board}/doc.loro"))
                    .map(|bytes| Board::from_snapshot(&bytes, core.seed)).transpose()?
            };
            let target = if core.board_id.as_deref() == Some(&board) {
                core.board.as_ref()
            } else {
                loaded_board.as_ref()
            };
            let cur_version = target.map(Board::version);
            let peer_matches = cur_version.as_deref().is_some_and(|cur| same_version(&version, cur));
            let should_send = !peer_matches && (version.is_empty() || prev_peer_ver.is_none());
            // The reply to this peer is computed first: it is the step that can fail, and nothing may be marked
            // sent before it succeeds.
            let reply = match target {
                Some(b) if should_send => Some(b.updates_since(&version)?),
                _ => None,
            };
            let mut effects = Vec::new();
            // The reply goes first: it holds everything this peer lacks, so the broadcast below adds nothing for it
            // (and a peer that starts from nothing never gets an update whose history it lacks first).
            if let Some(bytes) = reply {
                effects.push(Effect::Net(net::Out::Doc { board: board.clone(), to: Some(node), bytes }));
            }
            // Local edits nobody has been sent yet go to everybody: the reply reaches only this peer, and `sent`
            // is advanced to the current version below (with several peers the others would never get them).
            let mut release_held = false;
            if core.board_id.as_deref() == Some(&board)
                && core.caps.edit
                && access::can_write(core, &board, &core.device.node_id())
                && let (Some(b), Some(session)) = (core.board.as_ref(), core.sync.sessions.get_mut(&board))
                && !same_version(&session.sent, &b.version())
            {
                let bytes = b.updates_since(&session.sent)?;
                session.sent = b.version();
                release_held = session.held_live.take().is_some();
                effects.push(Effect::Net(net::Out::Doc { board: board.clone(), to: None, bytes }));
            }
            if release_held && let Some(presence) = presence_effect(core) {
                effects.push(presence);
            }
            if let Some(cur) = cur_version {
                if peer_matches {
                    let was_unsent = unsent_changes_for(core, &board);
                    if let Some(session) = core.sync.sessions.get_mut(&board) {
                        session.sent = cur.clone();
                        session.synced = Some(cur.clone());
                        session.remote_synced = Some(cur.clone());
                    }
                    write_synced_version(core, &board, &cur);
                    write_remote_version(core, &board, &cur);
                    if was_unsent {
                        effects.push(Effect::View);
                    }
                } else if should_send
                    && core.caps.edit
                    && access::can_write(core, &board, &core.device.node_id())
                    && let Some(session) = core.sync.sessions.get_mut(&board)
                {
                    session.sent = cur;
                }
            }
            effects.extend(blobs(core, &board));
            Ok(effects)
        }
        net::In::DocUpdate { board, node, bytes } => {
            if !authorized(core, &board, &node) || !access::can_write(core, &board, &node) { return Ok(vec![]); }
            apply_update(core, &board, &node, &bytes)
        }
        net::In::Presence { board, node, mut presence } => {
            if authorized(core, &board, &node) {
                crate::live::sanitize_selection(&mut presence.selection);
                let decoded_live = if access::can_write(core, &board, &node) {
                    crate::live::decode(&presence.live)
                } else {
                    None
                };
                let now_ms = core.device.now_ms();
                let is_open = core.board_id.as_deref() == Some(board.as_str());
                let active_board = is_open.then(|| core.board.as_ref()).flatten();
                let changed = {
                    let session = core.sync.sessions.get_mut(&board).unwrap();
                    session.presence.insert(node.clone(), presence);
                    if let Some(live) = decoded_live {
                        let seq = match session.peer_live.get(&node) {
                            Some((prev_seq, _, old)) if old.preview == live.preview => *prev_seq,
                            _ => {
                                session.peer_live_seq = session.peer_live_seq.wrapping_add(1);
                                session.peer_live_seq
                            }
                        };
                        session.peer_live.insert(node.clone(), (seq, now_ms, live));
                    } else {
                        session.peer_live.remove(&node);
                    }
                    rebuild_remote_previews(session, active_board)
                };
                if is_open && core.sync.following.as_deref() == Some(node.as_str()) {
                    follow_camera(core, &board, &node);
                }
                let mut effects = Vec::new();
                if is_open && !changed.is_empty() {
                    effects.push(Effect::Items { changed, deleted: Vec::new() });
                }
                effects.push(Effect::View);
                Ok(effects)
            } else { Ok(vec![]) }
        }
        net::In::BlobProgress { board, hash, done, total } => {
            let now = core.device.now_ms();
            if let Some(session) = core.sync.sessions.get_mut(&board) && session.want.contains(&hash) {
                note_arriving(session, now);
                session.progress.insert(hash, (done.min(total), total));
            }
            Ok(vec![Effect::View])
        }
        net::In::BlobReady { board, hash } => {
            let now = core.device.now_ms();
            if let Some(session) = core.sync.sessions.get_mut(&board) {
                session.progress.remove(&hash);
                if session.want.remove(&hash) { note_arriving(session, now); }
                session.on_demand.retain(|h| h != &hash);
            }
            if !crate::linked_images::carry::has_local_link(core, &board, &hash) {
                confirm_pending_upload(core, &board, &hash);
            }
            let is_open = core.board_id.as_deref() == Some(&board);
            if is_open {
                core.invalidate_adjust_histogram(&hash);
            }
            // One small copy changes nothing else that is wanted: a big board has as many of them as pictures.
            let small = is_open && crate::small::shown(core).iter().any(|(_, file)| *file == hash);
            let mut effects = match core.sync.sessions.get_mut(&board) {
                Some(session) if small => {
                    session.prioritized.retain(|h| h != &hash);
                    if session.have.insert(hash.clone()) {
                        vec![Effect::Net(net::Out::HaveBlobs { board, hashes: vec![hash] })]
                    } else {
                        Vec::new()
                    }
                }
                _ => blobs(core, &board),
            };
            effects.push(Effect::View);
            if is_open { effects.push(Effect::BoardChanged); }
            Ok(effects)
        }
        net::In::BlobServed { board, hash, node } => {
            // Only a peer that keeps and serves blobs replicates the original: a view-only guest
            // reads it and leaves, so its download must not release this device's only copy.
            let serves = match access::record(core, &board) {
                Some(record) => access::role_of(&record, &node).is_some_and(|r| r != access::Role::Viewer),
                None => true,
            };
            if serves && !crate::linked_images::carry::has_local_link(core, &board, &hash)
                && confirm_pending_upload(core, &board, &hash) {
                Ok(vec![Effect::View])
            } else {
                Ok(vec![])
            }
        }
        net::In::KeeperAccountUp => Ok(crate::akey::on_up(core)),
        net::In::KeeperAccountFrame { bytes } => {
            let Ok(msg) = ref_keep::wire::decode(&bytes) else { return Ok(vec![]) };
            let mut effects = crate::akey::on_frame(core, &msg).unwrap_or_default();
            effects.extend(crate::devsync::on_frame(core, None, &msg));
            effects.extend(crate::panels::devices::on_request_frame(core, &msg));
            Ok(effects)
        }
        // Keeper events: nothing from here reaches the access store (spec section 18).
        incoming @ (net::In::KeeperUp { .. } | net::In::KeeperDown { .. } | net::In::KeeperFrame { .. }
        | net::In::KeepRecord { .. } | net::In::KeptBlob { .. }) => {
            // A keeper Ack can clear "Not synced yet" or change the keep status (spec 12): redraw when it does.
            let shown = |core: &Core| {
                (status_note(core), core.board_id.as_deref().map(|b| keep::status(core, b)))
            };
            let before = shown(core);
            let connection_changed = matches!(&incoming, net::In::KeeperUp { .. } | net::In::KeeperDown { .. });
            // An image that went up (or was refused) changes the image counts of the Share dialog.
            let image_done = matches!(&incoming, net::In::KeptBlob { board, .. } if core.board_id.as_deref() == Some(board));
            if let net::In::KeptBlob { board, hash, ok: true, .. } = &incoming {
                confirm_pending_upload(core, board, hash);
            }
            let board = match &incoming {
                net::In::KeeperFrame { board, .. } => Some(board.clone()),
                _ => None,
            };
            let outcome = keep::on_net(core, incoming);
            let mut effects = outcome.effects;
            for msg in &outcome.account {
                effects.extend(crate::devsync::on_frame(core, board.as_deref(), msg));
            }
            for entry in outcome.accepted {
                effects.extend(import_kept(core, entry)?);
            }
            if (connection_changed || image_done || shown(core) != before) && !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            Ok(effects)
        }
    }
}

// ---------- signed ops: who may author board and comment changes ----------

/// [`op_sign::Authorizer`] over a board's signed access record, its verified history, and the trusted keep record.
pub(crate) struct BoardAuthorizer {
    record: Option<access::SignedAccess>,
    history: Vec<access::SignedAccess>,
    /// `(key, write, comment)` from the trusted keep record (devices and links), used when the key has no place in
    /// the access record (a first-time link guest) or there is no access record yet.
    keep: Vec<([u8; 32], bool, bool)>,
    now: u64,
    /// The transport sender (or keeper entry author): it vouches for authors no record here knows yet.
    sender: Option<[u8; 32]>,
}

impl BoardAuthorizer {
    pub(crate) fn new(core: &Core, board: &str) -> Self {
        let now = core.device.now_ms();
        let record = access::record(core, board);
        let mut history = access::history(core, board);
        if let Some(rec) = &record && !history.iter().any(|r| r.body.rev == rec.body.rev) {
            history.push(rec.clone());
        }
        let keep = keep::acl_entries(core, board, record.is_some());
        Self { record, history, keep, now, sender: None }
    }

    /// A key no access record (current or past) nor the keep record lists: someone admitted by a record this
    /// device has not received yet.
    fn unknown(&self, key: &[u8; 32]) -> bool {
        !self.history.iter().any(|r| Self::role_in(r, key, None).is_some()) && !self.keep.iter().any(|(k, _, _)| k == key)
    }

    fn known_can_write(&self, key: &[u8; 32], scope: op_sign::Scope) -> bool {
        if let Some(rec) = &self.record && self.in_record(key) {
            return Self::role_in(rec, key, Some(self.now)).is_some_and(|(role, _)| scope_allows(role, scope));
        }
        // A device an earlier record lists and the current one does not was removed: a keep record that lags (a
        // reseal not acknowledged yet) gives it nothing.
        if self.record.is_some() && self.history.iter().any(|r| Self::role_in(r, key, None).is_some()) {
            return false;
        }
        // No place in the access record: only a right the trusted keep record gives (a link key).
        self.keep.iter().find(|(k, _, _)| k == key).is_some_and(|(_, w, c)| match scope {
            op_sign::Scope::Board => *w,
            op_sign::Scope::Comments => *c,
        })
    }

    fn role_in(rec: &access::SignedAccess, key: &[u8; 32], now: Option<u64>) -> Option<(access::Role, Option<op_sign::MemberIdentity>)> {
        let same = |n: &String| keep::node_key(n).as_ref() == Some(key);
        if let Some(m) = rec.body.members.iter().find(|m| m.nodes.iter().any(same)) {
            if now.is_some_and(|now| m.expires_ms.is_some_and(|e| e <= now) && m.role != access::Role::Owner) {
                return None;
            }
            let id = op_sign::MemberIdentity { sub: m.sub.clone(), member_key: m.email.trim().to_ascii_lowercase() };
            return Some((m.role, Some(id)));
        }
        rec.body.guests.iter().find(|g| same(&g.node))
            .filter(|g| now.is_none_or(|now| g.expires_ms.is_none_or(|e| e > now)))
            .map(|g| (g.role, None))
    }

    fn in_record(&self, key: &[u8; 32]) -> bool {
        self.record.as_ref().is_some_and(|r| Self::role_in(r, key, None).is_some())
    }
}

fn scope_allows(role: access::Role, scope: op_sign::Scope) -> bool {
    match scope {
        op_sign::Scope::Board => role.edits_board(),
        op_sign::Scope::Comments => role.comments(),
    }
}

impl op_sign::Authorizer for BoardAuthorizer {
    fn can_write(&self, author_key: &str, scope: op_sign::Scope) -> bool {
        keep::node_key(author_key).is_some_and(|key| self.known_can_write(&key, scope))
    }

    /// A writer relays the change of someone admitted by a record newer than ours (the record and the document
    /// race). That gives the sender nothing it could not write itself. Removed writers stay refused: they are in
    /// the history, or (a joiner without the log) their signature claims a revision no newer than our record.
    fn vouches_for(&self, author_key: &str, scope: op_sign::Scope, access_rev: u64) -> bool {
        let Some(key) = keep::node_key(author_key) else { return false };
        let ours = self.record.as_ref().map_or(0, |r| r.body.rev);
        access_rev > ours && self.unknown(&key) && self.sender.is_some_and(|s| s != key && self.known_can_write(&s, scope))
    }

    fn can_write_at_rev(&self, author_key: &str, scope: op_sign::Scope, access_rev: u64) -> Option<bool> {
        let key = keep::node_key(author_key)?;
        let rec = self.history.iter().find(|r| r.body.rev == access_rev)?;
        Some(Self::role_in(rec, &key, None).is_some_and(|(role, _)| scope_allows(role, scope)))
    }

    fn member_identity(&self, author_key: &str) -> Option<op_sign::MemberIdentity> {
        let key = keep::node_key(author_key)?;
        Self::role_in(self.record.as_ref()?, &key, Some(self.now))?.1
    }

    fn member_identity_at_rev(&self, author_key: &str, access_rev: u64) -> Option<op_sign::MemberIdentity> {
        let key = keep::node_key(author_key)?;
        match self.history.iter().find(|r| r.body.rev == access_rev) {
            Some(rec) => Self::role_in(rec, &key, None)?.1,
            None => self.member_identity(author_key),
        }
    }
}

/// Check every board change a remote import brings (signed ops must verify; unsigned ones need a writing sender).
fn verify_board(probe: &loro::LoroDoc, before: &loro::VersionVector, after: &loro::VersionVector, board: &str,
    sender: Option<&str>, auth: &BoardAuthorizer) -> Result<()> {
    let ctx = op_sign::VerifyContext { scope: op_sign::Scope::Board, board_id: board, sender_key: sender, seal_vv: None, authorizer: auth };
    op_sign::verify_changes(probe, before, after, &ctx).map(|_| ())
}

/// The authorizer and the normalised hex key of `sender` (a peer, or a keeper entry's author) for a `VerifyContext`.
pub(crate) fn verifier(core: &Core, board: &str, sender: Option<&str>) -> (BoardAuthorizer, Option<String>) {
    let mut auth = BoardAuthorizer::new(core, board);
    auth.sender = sender.and_then(keep::node_key);
    let hex = auth.sender.map(|k| op_sign::encode_hex(&k));
    (auth, hex)
}

// ---------- comments document sync (`CAP_SHARE2` peers) ----------

/// The comments document of `board`: the open one, or the saved `comments.loro`.
pub(crate) fn stored_comments(core: &Core, board: &str) -> Option<crate::comments_doc::CommentsDoc> {
    let bytes = core.store.read(&format!("boards/{board}/comments.loro"))?;
    crate::comments_doc::CommentsDoc::from_snapshot(&bytes, Some(board), None).ok()
}

fn comments_version(core: &Core, board: &str) -> Vec<u8> {
    if core.board_id.as_deref() == Some(board) {
        return core.comments.as_ref().map(|c| c.version()).unwrap_or_default();
    }
    stored_comments(core, board).map(|c| c.version()).unwrap_or_default()
}

/// Ask `CAP_SHARE2` peers for comment updates once per session (the transport repeats it to peers that join later).
fn comments_join(core: &mut Core, board: &str) -> Vec<Effect> {
    let version = comments_version(core, board);
    let Some(session) = core.sync.sessions.get_mut(board) else { return Vec::new() };
    if session.comments_joined { return Vec::new(); }
    session.comments_joined = true;
    vec![Effect::Net(net::Out::CommentsJoin { board: board.into(), version })]
}

/// Send local comment changes nobody was sent yet to every `CAP_SHARE2` peer (after a local comment write).
pub(crate) fn comments_changed(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board_id.clone() else { return Vec::new() };
    if !access::has_share2_peer(core, &board)
        || !access::can_comment(core, &board, &core.device.node_id()) {
        return Vec::new();
    }
    let Some(comments) = core.comments.as_ref() else { return Vec::new() };
    let version = comments.version();
    let session = core.sync.sessions.get_mut(&board).unwrap();
    if !session.comments_sent.is_empty() && same_version(&session.comments_sent, &version) { return Vec::new(); }
    let Ok(bytes) = comments.updates_since(&session.comments_sent) else { return Vec::new() };
    session.comments_sent = version.clone();
    note_comments_elsewhere(core, &board, &version);
    vec![Effect::Net(net::Out::CommentsDoc { board, to: None, bytes })]
}

/// Send the open board's local changes (and comment changes) no peer was sent yet, e.g. an endorsing commit.
pub(crate) fn send_unsent(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if core.board_id.as_deref() != Some(board) || !access::can_write(core, board, &core.device.node_id()) {
        return comments_changed(core);
    }
    let mut effects = Vec::new();
    if let (Some(doc), Some(session)) = (core.board.as_ref(), core.sync.sessions.get_mut(board))
        && !session.sent.is_empty() && !same_version(&session.sent, &doc.version())
        && let Ok(bytes) = doc.updates_since(&session.sent)
    {
        session.sent = doc.version();
        effects.push(Effect::Net(net::Out::Doc { board: board.into(), to: None, bytes }));
    }
    effects.extend(comments_changed(core));
    effects
}

/// Whether the open board's comments document holds changes that are neither elsewhere (sent to or received from
/// a peer, `comments-synced.bin`; sent this session) nor kept by the keeper, whether or not a peer is online.
pub(crate) fn unsent_comments(core: &Core, board: &str) -> bool {
    let may = access::can_comment(core, board, &core.device.node_id())
        || (core.access.pending.contains_key(board)
            && keep::link_role(core, board).is_some_and(access::Role::comments));
    core.board_id.as_deref() == Some(board) && may && unsent_comments_any(core, board)
}

/// [`unsent_comments`] for the open or a stored board, whatever this device's right is now (a demotion asks
/// after the new record is in).
pub(crate) fn unsent_comments_any(core: &Core, board: &str) -> bool {
    let open = core.board_id.as_deref() == Some(board);
    let stored = if open { None } else { stored_comments(core, board) };
    let Some(comments) = (if open { core.comments.as_ref() } else { stored.as_ref() }) else { return false };
    if comments.is_empty() { return false; }
    let mut have = keep::comments_kept(core, board);
    if let Some(elsewhere) = core.store.read(&comments_synced_path(board)) {
        have = keep::merged(&have, &elsewhere);
    }
    if let Some(session) = core.sync.sessions.get(board) {
        have = keep::merged(&have, &session.comments_sent);
    }
    !keep::includes(&have, &comments.version())
}

fn comments_synced_path(board: &str) -> String {
    format!("boards/{board}/comments-synced.bin")
}

/// Record that the comments-document `version` of `board` is held elsewhere too (a peer has it).
fn note_comments_elsewhere(core: &Core, board: &str, version: &[u8]) {
    if !valid_board_id(board) || version.is_empty() { return; }
    let path = comments_synced_path(board);
    let old = core.store.read(&path).unwrap_or_default();
    if !old.is_empty() && keep::includes(&old, version) { return; }
    let _ = core.store.write(&path, &keep::merged(&old, version));
}

/// The comment right of this device on `board` is gone (demotion, expiry, removal): its comment changes nobody has
/// are dropped, like unsent board writes. The comments document is fetched again from peers (and the keeper).
pub(crate) fn discard_unsent_comments(core: &mut Core, board: &str, show_notice: bool) -> Vec<Effect> {
    cut!();
    let _ = core.store.remove(&format!("boards/{board}/comments.loro"));
    let _ = core.store.remove(&comments_synced_path(board));
    core.sync.held_comments.remove(board);
    core.sync.held_kept_comments.remove(board);
    let mut effects = keep::rewind_comments(core, board);
    if core.board_id.as_deref() == Some(board) {
        core.comments = None;
        core.comments_dirty = false;
        if let Err(error) = crate::library::load_and_migrate_comments(core, board) {
            effects.push(Effect::Error(format!("{error:#}")));
        }
    }
    if let Some(session) = core.sync.sessions.get_mut(board) {
        session.comments_sent.clear();
        session.comments_peer_versions.clear();
        session.comments_joined = true;
        // An empty version: every peer sends its whole comments document again.
        effects.push(Effect::Net(net::Out::CommentsJoin { board: board.into(), version: Vec::new() }));
    }
    if show_notice {
        effects.push(Effect::Notice(
            tr("Your changes made offline were not saved because your access changed.").into_owned(),
        ));
    }
    effects.push(Effect::View);
    effects
}

/// Keep only `(peer_id, counter)` entries that `local` already contains (`0 < counter <= local[peer_id]`),
/// never clamping an inflated counter down to falsely confirm unsent local operations.
fn verified_peer_version(local: &loro::VersionVector, peer: &loro::VersionVector) -> Vec<u8> {
    let mut out = loro::VersionVector::new();
    for (&peer_id, &counter) in peer.iter() {
        if counter > 0 && local.get(&peer_id).copied().unwrap_or(0) >= counter {
            out.insert(peer_id, counter);
        }
    }
    if out.is_empty() { Vec::new() } else { out.encode() }
}

fn on_comments_hello(core: &mut Core, board: &str, node: &str, version: &[u8]) -> Vec<Effect> {
    if !authorized(core, board, node) { return Vec::new(); }
    let peer = if version.is_empty() {
        loro::VersionVector::new()
    } else {
        let Ok(peer) = loro::VersionVector::decode(version) else { return Vec::new() };
        if peer.iter().any(|(_, &counter)| counter < 0) { return Vec::new(); }
        peer
    };
    let prev = core.sync.sessions.get_mut(board)
        .and_then(|s| s.comments_peer_versions.insert(node.into(), version.to_vec()));
    let open = core.board_id.as_deref() == Some(board);
    let loaded = if open { None } else { stored_comments(core, board) };
    let Some(doc) = (if open { core.comments.as_ref() } else { loaded.as_ref() }) else { return Vec::new() };
    let cur = doc.version();
    let peer_can_comment = access::can_comment(core, board, node);
    if peer_can_comment
        && let Ok(local) = loro::VersionVector::decode(&cur)
    {
        let confirmed = verified_peer_version(&local, &peer);
        if !confirmed.is_empty() {
            note_comments_elsewhere(core, board, &confirmed);
            if let Some(session) = core.sync.sessions.get_mut(board) {
                session.comments_sent = keep::merged(&session.comments_sent, &confirmed);
            }
        }
    }
    let mut effects = Vec::new();
    if !same_version(version, &cur) && (version.is_empty() || prev.is_none()) && !doc.is_empty()
        && let Ok(bytes) = doc.updates_since(version)
    {
        effects.push(Effect::Net(net::Out::CommentsDoc { board: board.into(), to: Some(node.into()), bytes }));
    }
    if open && peer_can_comment { effects.extend(comments_changed(core)); }
    effects
}

fn on_comments_update(core: &mut Core, board: &str, node: &str, bytes: &[u8]) -> Vec<Effect> {
    if !authorized(core, board, node) || !access::can_comment(core, board, node) { return Vec::new(); }
    let open = core.board_id.as_deref() == Some(board);
    let mut effects = if open { comments_changed(core) } else { Vec::new() };
    let (imported, recovery) = import_comments_or_hold(core, board, node, bytes, None);
    effects.extend(recovery);
    if open && imported == Imported::Done {
        effects.push(Effect::View);
    }
    effects
}

/// What became of a comments update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Imported {
    Done,
    /// It builds on history not here yet: held and retried after later imports.
    Held,
    Refused,
}

/// [`import_comments`], holding an update whose history has not arrived yet, and retrying the held ones after
/// each import. `seq` is the keeper seq of a kept entry.
pub(crate) fn import_comments_or_hold(
    core: &mut Core, board: &str, sender: &str, bytes: &[u8], seq: Option<u64>,
) -> (Imported, Vec<Effect>) {
    let result = import_comments(core, board, sender, bytes);
    let mut effects = Vec::new();
    match result {
        Imported::Done => effects.extend(retry_held_comments(core, board)),
        Imported::Held => {
            let mut dropped = Vec::new();
            let queue = if seq.is_some() { &mut core.sync.held_kept_comments } else { &mut core.sync.held_comments };
            hold(queue, board, sender, bytes, seq, |seq| dropped.push(seq));
            let overflow = !dropped.is_empty();
            keep::evicted_comments(core, board, dropped.into_iter().flatten());
            if overflow {
                effects.extend(request_peer_history(core, board, true));
            }
        }
        Imported::Refused => {}
    }
    (result, effects)
}

/// Import the held comment updates of `board` whose history has arrived, until none more goes in. A kept entry
/// that goes in lets the keep cursor advance past it and resumes any waiting re-seal.
fn retry_held_comments(core: &mut Core, board: &str) -> Vec<Effect> {
    let mut released = false;
    loop {
        let mut progress = false;
        for kept in [false, true] {
            let queue = if kept { &mut core.sync.held_kept_comments } else { &mut core.sync.held_comments };
            let Some(held) = queue.remove(board) else { continue };
            let mut left = VecDeque::new();
            for update in held {
                match import_comments(core, board, &update.sender, &update.bytes) {
                    Imported::Done => {
                        progress = true;
                        released |= kept;
                    }
                    Imported::Held => left.push_back(update),
                    Imported::Refused => released |= kept,
                }
            }
            if !left.is_empty() {
                let queue = if kept { &mut core.sync.held_kept_comments } else { &mut core.sync.held_comments };
                queue.insert(board.into(), left);
            }
        }
        if !progress { break; }
    }
    if released {
        keep::held_comments_released(core, board)
    } else {
        Vec::new()
    }
}

/// The lowest keeper seq of a held comment entry of `board`: the saved keep cursor stays below it.
pub(crate) fn held_comment_seq(core: &Core, board: &str) -> Option<u64> {
    core.sync.held_kept_comments.get(board)?.iter().filter_map(|h| h.seq).min()
}

/// Import comment updates (or a snapshot) from `sender` (a peer, or a keeper entry's author) into the board's
/// comments document, checking every signed change on a fork first, and save it.
pub(crate) fn import_comments(core: &mut Core, board: &str, sender: &str, bytes: &[u8]) -> Imported {
    let is_active = core.board_id.as_deref() == Some(board);
    if is_active && core.comments_load_failed { return Imported::Refused; }
    let open = is_active && core.comments.is_some();
    let path = format!("boards/{board}/comments.loro");
    let mut loaded = if open { None } else {
        match stored_comments(core, board) {
            Some(doc) => Some(doc),
            // An unreadable file is never overwritten.
            None if core.store.exists(&path) => return Imported::Refused,
            None => {
                if let Some(signer) = keep::link_signer(core, board) {
                    crate::comments_doc::CommentsDoc::new(board, Some(signer)).ok()
                } else {
                    let rev = access::record(core, board).map_or(0, |r| r.body.rev);
                    crate::comments_doc::CommentsDoc::new_with_device(board, &mut core.device, rev).ok()
                }
            }
        }
    };
    let (auth, sender) = verifier(core, board, Some(sender));
    let ctx = op_sign::VerifyContext {
        scope: op_sign::Scope::Comments, board_id: board, sender_key: sender.as_deref(), seal_vv: None, authorizer: &auth,
    };
    let doc = if open { core.comments.as_mut() } else { loaded.as_mut() };
    // A refused update (forged signature, another author's text, no comment right) is dropped whole.
    let Some(doc) = doc else { return Imported::Refused };
    // An empty `CommentsDoc` holds only its local `meta.board` bootstrap commit (zero real comments):
    // once remote comments arrive, that bootstrap commit must not look like an unsent local comment.
    let pre_empty = if doc.is_empty() { Some(doc.version()) } else { None };
    match doc.import_verified(bytes, &ctx) {
        Ok(()) => {}
        Err(error) if ref_editor::is_missing_history(&error) => return Imported::Held,
        Err(_) => return Imported::Refused,
    }
    if open {
        core.comments_dirty = true;
        if crate::library::save_comments(core).is_err() { core.library.save_failed = true; }
    } else if let Some(doc) = loaded {
        if let Ok(snap) = doc.snapshot() {
            let _ = core.store.write(&path, &snap);
        }
        if is_active {
            core.comments = Some(doc);
        }
    }
    // What came in is held by its sender (or the keeper).
    if let Ok(meta) = loro::LoroDoc::decode_import_blob_meta(bytes, false) {
        let mut imported = meta.partial_end_vv.encode();
        if let Some(empty_ver) = pre_empty {
            imported = keep::merged(&imported, &empty_ver);
        }
        note_comments_elsewhere(core, board, &imported);
        if let Some(session) = core.sync.sessions.get_mut(board) {
            session.comments_sent = keep::merged(&session.comments_sent, &imported);
        }
    }
    Imported::Done
}

/// Order-independent equality for encoded Loro version vectors.
pub fn same_version(a: &[u8], b: &[u8]) -> bool {
    ref_editor::versions_equal(a, b).unwrap_or(false)
}

/// True only when both version vectors decode and represent different versions.
/// Undecodable vectors are treated as not-unsent so a decode failure never triggers a false discard.
fn versions_differ(a: &[u8], b: &[u8]) -> bool {
    matches!(ref_editor::versions_equal(a, b), Some(false))
}

fn synced_version_path(board: &str) -> String {
    format!("boards/{board}/synced-version.bin")
}

/// A marker not written yet, else none (`unsaved_versions`).
fn unsaved_version(core: &Core, board: &str, which: usize) -> Option<Vec<u8>> {
    core.sync.unsaved_versions.borrow().get(board).and_then(|v| v[which].clone())
}

/// Forget a marker not written yet (the file is written or cleared).
fn drop_unsaved_version(core: &Core, board: &str, which: usize) {
    let mut all = core.sync.unsaved_versions.borrow_mut();
    if let Some(v) = all.get_mut(board) {
        v[which] = None;
        if v.iter().all(Option::is_none) {
            all.remove(board);
        }
    }
}

/// The board file was written (`library::persist`): write the markers of the imports it holds.
pub(crate) fn doc_saved(core: &Core, board: &str) {
    let Some([synced, remote]) = core.sync.unsaved_versions.borrow_mut().remove(board) else { return };
    if let Some(v) = synced {
        write_synced_version(core, board, &v);
    }
    if let Some(v) = remote {
        write_remote_version(core, board, &v);
    }
}

fn read_synced_version(core: &Core, board: &str) -> Option<Vec<u8>> {
    if !valid_board_id(board) {
        return None;
    }
    if let Some(v) = unsaved_version(core, board, 0) {
        return Some(v);
    }
    let path = synced_version_path(board);
    let bytes = core.store.read(&path)?;
    if ref_editor::is_valid_version(&bytes) {
        Some(bytes)
    } else {
        let _ = core.store.remove(&path);
        None
    }
}

fn write_synced_version(core: &Core, board: &str, version: &[u8]) {
    drop_unsaved_version(core, board, 0);
    if valid_board_id(board) {
        let _ = core.store.write(&synced_version_path(board), version);
    }
}

pub(crate) fn clear_synced_version(core: &Core, board: &str) {
    drop_unsaved_version(core, board, 0);
    if valid_board_id(board) {
        let _ = core.store.remove(&synced_version_path(board));
    }
}

fn remote_version_path(board: &str) -> String {
    format!("boards/{board}/remote-version.bin")
}

fn read_remote_version(core: &Core, board: &str) -> Option<Vec<u8>> {
    if !valid_board_id(board) {
        return None;
    }
    if let Some(v) = unsaved_version(core, board, 1) {
        return Some(v);
    }
    let path = remote_version_path(board);
    let bytes = core.store.read(&path)?;
    if ref_editor::is_valid_version(&bytes) {
        Some(bytes)
    } else {
        let _ = core.store.remove(&path);
        None
    }
}

fn write_remote_version(core: &Core, board: &str, version: &[u8]) {
    drop_unsaved_version(core, board, 1);
    if valid_board_id(board) {
        let _ = core.store.write(&remote_version_path(board), version);
    }
}

pub(crate) fn clear_remote_version(core: &Core, board: &str) {
    drop_unsaved_version(core, board, 1);
    if valid_board_id(board) {
        let _ = core.store.remove(&remote_version_path(board));
    }
}

fn pending_blobs_path(board: &str) -> String {
    format!("boards/{board}/pending-blobs.json")
}

fn read_pending_uploads(core: &Core, board: &str) -> BTreeSet<String> {
    if !valid_board_id(board) {
        return BTreeSet::new();
    }
    core.store
        .read(&pending_blobs_path(board))
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .map(|list| list.into_iter().filter(|h| crate::library::valid_blob_hash(h)).collect())
        .unwrap_or_default()
}

fn write_pending_uploads(core: &Core, board: &str, set: &BTreeSet<String>) {
    if !valid_board_id(board) {
        return;
    }
    if set.is_empty() {
        let _ = core.store.remove(&pending_blobs_path(board));
    } else if let Ok(bytes) = serde_json::to_vec(&set.iter().collect::<Vec<_>>()) {
        let _ = core.store.write(&pending_blobs_path(board), &bytes);
    }
}

/// Whether `board` is shared (active session, stored access record, or a guest's invite link / Keeper copy
/// not admitted yet: other devices hold its originals).
pub(crate) fn is_shared_board(core: &Core, board: &str) -> bool {
    core.sync.sessions.contains_key(board)
        || access::record(core, board).is_some()
        || access::join_link(core, board).is_some()
        || crate::keep::holds(core, board)
}

fn load_pending_uploads_only(core: &mut Core, board: &str) {
    if !valid_board_id(board) {
        return;
    }
    let set = read_pending_uploads(core, board);
    core.sync.pending_blobs.insert(board.to_owned(), set);
}

/// Load a board's persisted `pending-blobs.json` into memory so `pending_uploads` and `status_note` are O(1),
/// and refresh active-board ticket/error views when opening `board`.
pub(crate) fn load_pending_uploads(core: &mut Core, board: &str) {
    cut!();
    load_pending_uploads_only(core, board);
    if core.board_id.as_deref() == Some(board) {
        sync_active_board_views(core, board);
    }
}

/// Record a locally stored blob hash on a shared board as awaiting peer download confirmation.
pub(crate) fn note_pending_upload(core: &mut Core, board: &str, hash: &str) {
    if !valid_board_id(board) || !crate::library::valid_blob_hash(hash) {
        return;
    }
    if core.sync.confirmed_blobs.get(board).is_some_and(|s| s.contains(hash)) {
        return;
    }
    if !core.sync.pending_blobs.contains_key(board) {
        load_pending_uploads_only(core, board);
    }
    let set = core.sync.pending_blobs.entry(board.to_owned()).or_default();
    if set.insert(hash.to_owned()) {
        let snapshot = set.clone();
        write_pending_uploads(core, board, &snapshot);
    }
}

/// Persist a Keeper upload pin before publishing an original. A peer acknowledgement does not supersede it.
pub(crate) fn pin_keeper_original(core: &mut Core, board: &str, hash: &str) -> Result<()> {
    ensure!(valid_board_id(board) && crate::library::valid_blob_hash(hash), "Invalid original");
    let mut pending = core.sync.pending_blobs.get(board).cloned().unwrap_or_else(|| read_pending_uploads(core, board));
    if pending.insert(hash.to_owned()) {
        core.store.write(&pending_blobs_path(board), &serde_json::to_vec(&pending)?)?;
        core.sync.pending_blobs.insert(board.to_owned(), pending);
    }
    Ok(())
}

pub(crate) fn remove_pending_upload(core: &mut Core, board: &str, hash: &str) -> bool {
    if !valid_board_id(board) || !crate::library::valid_blob_hash(hash) {
        return false;
    }
    if !core.sync.pending_blobs.contains_key(board) {
        load_pending_uploads_only(core, board);
    }
    let Some(set) = core.sync.pending_blobs.get_mut(board) else {
        return false;
    };
    if !set.remove(hash) {
        return false;
    }
    let snapshot = set.clone();
    write_pending_uploads(core, board, &snapshot);
    true
}

fn confirm_pending_upload(core: &mut Core, board: &str, hash: &str) -> bool {
    if !valid_board_id(board) || !crate::library::valid_blob_hash(hash) {
        return false;
    }
    core.sync.confirmed_blobs.entry(board.to_owned()).or_default().insert(hash.to_owned());
    remove_pending_upload(core, board, hash)
}

/// The original `hash` of the open board is wanted and somebody who may have it is connected: it is on its way.
pub fn picture_arriving(core: &Core, hash: &str) -> bool {
    pictures_come(core) && open_session(core).is_some_and(|s| s.want.contains(hash))
}

/// Said on a picture that is wanted while nobody who has it is there.
pub const NOT_LOADED: &str = crate::i18n::tr_key("Not loaded yet");

/// The original `hash` of the open board is wanted, whoever is there now.
pub fn picture_wanted(core: &Core, hash: &str) -> bool {
    open_session(core).is_some_and(|s| s.want.contains(hash))
}

fn small_copies_wanted(core: &Core) -> bool {
    crate::small::shown(core).iter().any(|(_, file)| picture_wanted(core, file))
}

fn open_session(core: &Core) -> Option<&Session> { core.sync.sessions.get(core.board_id.as_deref()?) }

fn pictures_come(core: &Core) -> bool {
    open_session(core).is_some_and(|s| !s.peers.is_empty())
        || core.board_id.as_deref().is_some_and(|id| keep::answers(core, id))
}

/// Pictures of the open board that are here, of how many, and how far along the rest is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LoadProgress {
    pub(crate) loaded: usize,
    pub(crate) total: usize,
    pub(crate) percent: u32,
}

/// A load shorter than this says nothing: one pasted picture is there before anyone could read it.
const LOAD_SHOW_MS: u64 = 800;
/// Nothing came for this long (everyone left, or the rest is off screen in a browser): no more progress to show.
const LOAD_QUIET_MS: u64 = 10_000;

fn note_arriving(session: &mut Session, now: u64) {
    let since = session.arriving.filter(|(_, last)| now.saturating_sub(*last) < LOAD_QUIET_MS).map_or(now, |(since, _)| since);
    session.arriving = Some((since, now));
}

/// Progress of the pictures coming in from others, while they do.
pub(crate) fn load_progress(core: &Core) -> Option<LoadProgress> {
    cut!();
    if core.board.is_none() || core.waiting_for_access() { return None; }
    let session = core.sync.sessions.get(core.board_id.as_deref()?)?;
    let (since, last) = session.arriving?;
    let now = core.device.now_ms();
    if session.want.is_empty() || now.saturating_sub(since) < LOAD_SHOW_MS || now.saturating_sub(last) >= LOAD_QUIET_MS {
        return None;
    }
    // Counted from what is on the board now: a picture deleted while it loads leaves both numbers.
    let on_board = original_blobs(core);
    let settled = crate::small::settled(core);
    let missing = on_board.iter().filter(|hash| session.want.contains(*hash) && !settled.contains(hash.as_str())).count();
    if missing == 0 { return None; }
    let (total, loaded) = (on_board.len(), on_board.len() - missing);
    let partly: f64 = session.progress.iter()
        .filter(|(hash, (_, size))| *size > 0 && on_board.contains(*hash) && session.want.contains(*hash) && !settled.contains(hash.as_str()))
        .map(|(_, (done, size))| *done as f64 / *size as f64)
        .sum();
    let percent = ((loaded as f64 + partly) * 100. / total as f64) as u32;
    Some(LoadProgress { loaded, total, percent: percent.min(99) })
}

/// Blob hashes the open board's items (their asset posters and small copies too) reference.
pub(crate) fn referenced_blobs(core: &Core) -> BTreeSet<String> {
    let mut referenced = original_blobs(core);
    referenced.extend(crate::small::shown(core).into_iter().map(|(_, file)| file.to_owned()));
    referenced
}

/// [`referenced_blobs`] without the small copies: what a person counts as the board's pictures.
fn original_blobs(core: &Core) -> BTreeSet<String> {
    let mut referenced = BTreeSet::new();
    let Some(doc) = core.board.as_ref() else {
        return referenced;
    };
    for item in doc.items() {
        referenced.extend(crate::linked_images::carry::media_hashes(item, &core.library.assets).map(str::to_owned));
    }
    referenced
}

/// Originals of the open board that exist only on this device, so a size-capped store must never
/// evict them: blobs no serving peer or Keeper confirmed yet ([`pending_uploads`]) and, on a board
/// that is not shared, every original it references (nothing else ever holds a copy).
pub fn unreplicated_blobs(core: &Core) -> Vec<String> {
    let Some(board) = core.board_id.as_deref() else {
        return Vec::new();
    };
    let mut pins: BTreeSet<String> = pending_uploads_for(core, board).into_iter().collect();
    if !is_shared_board(core, board) {
        pins.extend(referenced_blobs(core));
    }
    pins.into_iter().collect()
}

/// Remove pending upload hashes that no item (or its asset poster) on `board` currently references.
/// Returns `true` when at least one unreferenced hash was pruned.
pub(crate) fn prune_pending_uploads(core: &mut Core, board: &str) -> bool {
    cut!();
    if !valid_board_id(board) || core.board_id.as_deref() != Some(board) || core.board.is_none() {
        return false;
    }
    if !core.sync.pending_blobs.contains_key(board) {
        load_pending_uploads(core, board);
    }
    if core.sync.pending_blobs.get(board).is_none_or(BTreeSet::is_empty) {
        return false;
    }
    if core.board.is_none() {
        return false;
    }
    let referenced = referenced_blobs(core);
    let Some(set) = core.sync.pending_blobs.get_mut(board) else {
        return false;
    };
    let before = set.len();
    set.retain(|h| referenced.contains(h));
    if set.len() == before {
        return false;
    }
    let snapshot = set.clone();
    write_pending_uploads(core, board, &snapshot);
    true
}

pub(crate) fn clear_pending_uploads(core: &mut Core, board: &str) {
    cut!();
    core.sync.pending_blobs.remove(board);
    if valid_board_id(board) {
        let _ = core.store.remove(&pending_blobs_path(board));
    }
}

pub(crate) fn pending_uploads_for(core: &Core, board: &str) -> Vec<String> {
    if let Some(set) = core.sync.pending_blobs.get(board) {
        set.iter().cloned().collect()
    } else {
        read_pending_uploads(core, board).into_iter().collect()
    }
}

/// Persist any dirty board snapshot and emit pending `net::Out::Doc` updates immediately,
/// without waiting for the next `Event::Tick`.
///
/// Contract (spec 6.9, E4): saves via `library::save_result` when dirty and emits pending
/// `net::Out::Doc` updates only when this device can write (`caps.edit && access::can_write`).
pub fn flush(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    if read_only(core) {
        return effects;
    }
    if crate::library::needs_save(core) {
        if let Err(error) = crate::library::save_result(core) {
            if let Some(id) = core.board_id.clone() {
                crate::library::record_pending_edits(core, &id);
            }
            core.library.save_failed = true;
            effects.push(Effect::Error(error.to_string()));
            effects.push(Effect::View);
        }
        if core.library.locked_by.is_some() {
            return vec![Effect::View];
        }
    }
    effects.extend(send_pending(core));
    // A kept board sends what the keeper lacks at once (spec 8.1).
    effects.extend(keep::flush(core));
    effects
}

/// [`send_pending`] once the session has started (nothing goes out before, as on `Event::Tick`).
/// A kept board with no live peer also sends the edit to the keeper now, not on a later tick (spec 8.1).
pub fn send_pending_started(core: &mut Core) -> Vec<Effect> {
    cut!();
    let started = core.board_id.as_deref().is_some_and(|id| board_started(core, id));
    let mut effects = if started { send_pending(core) } else { Vec::new() };
    effects.extend(keep::send_now(core));
    effects
}

/// Emit the open board's unsent local edits as one `net::Out::Doc` now, without saving.
///
/// The web shell calls this right after an edit so peers see it within a frame instead of on the next
/// 1 Hz `Event::Tick`. Same rule as [`flush`]: only when this device can write the board; imported
/// remote operations are never echoed (`apply_update` advances `sent` past them).
pub fn send_pending(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    if let Some(id) = core.board_id.clone()
        && let Some(board) = core.board.as_ref()
        && core.sync.sessions.contains_key(&id)
        && core.caps.edit
        && core.library.locked_by.is_none()
        && !core.access.pending.contains_key(&id)
        && access::can_write(core, &id, &core.device.node_id())
    {
        let version = board.version();
        let send_since = {
            let session = core.sync.sessions.get(&id).unwrap();
            if !same_version(&session.sent, &version) {
                Some(session.sent.clone())
            } else {
                None
            }
        };
        if let Some(since) = send_since {
            crate::library::record_pending_edits(core, &id);
            match core.board.as_ref().unwrap().updates_since(&since) {
                Ok(bytes) => {
                    let session = core.sync.sessions.get_mut(&id).unwrap();
                    session.sent = version.clone();
                    let release_held = session.held_live.take().is_some();
                    effects.push(Effect::Net(net::Out::Doc { board: id.clone(), to: None, bytes }));
                    if release_held && let Some(presence) = presence_effect(core) {
                        effects.push(presence);
                    }
                    // A dropped or pasted image goes with its `Have`, so peers can fetch it at once.
                    effects.extend(blobs(core, &id));
                }
                Err(error) => {
                    let release_held = core
                        .sync
                        .sessions
                        .get_mut(&id)
                        .map(|s| {
                            s.sent = version.clone();
                            s.held_live.take().is_some()
                        })
                        .unwrap_or(false);
                    effects.push(Effect::Error(error.to_string()));
                    if release_held && let Some(presence) = presence_effect(core) {
                        effects.push(presence);
                    }
                }
            }
        } else if core
            .sync
            .sessions
            .get_mut(&id)
            .is_some_and(|s| s.held_live.take().is_some())
            && let Some(presence) = presence_effect(core)
        {
            effects.push(presence);
        }
    }
    effects
}

/// Whether `board` holds local edits that no peer has received yet (checking both in-memory
/// session state and the persisted `synced-version.bin` vector across reloads).
pub(crate) fn unsent_changes_for(core: &Core, board: &str) -> bool {
    if core.board_id.as_deref() != Some(board) {
        let Some(synced) = read_synced_version(core, board) else {
            return false;
        };
        let Some(bytes) = core.store.read(&format!("boards/{board}/doc.loro")) else {
            return false;
        };
        let Ok(doc) = Board::from_snapshot(&bytes, core.seed) else {
            return false;
        };
        return versions_differ(&doc.version(), &synced);
    }
    let Some(doc) = core.board.as_ref() else {
        return false;
    };
    let version = doc.version();
    if let Some(session) = core.sync.sessions.get(board) {
        if let Some(synced) = session.synced.as_ref() {
            return versions_differ(&version, synced);
        }
        return !session.sent.is_empty() && versions_differ(&version, &session.sent);
    }
    read_synced_version(core, board).is_some_and(|synced| versions_differ(&version, &synced))
}

/// Whether `board` differs from the version vector last moved by a remote import (`apply_update`).
/// Unlike [`unsent_changes_for`], this marker is never moved by local sends (`DocHello`, `tick`, `flush`),
/// so a demotion or removal arriving after `DocHello` still knows whether local edits may have been dropped.
pub(crate) fn unconfirmed_local_changes_for(core: &Core, board: &str) -> bool {
    if core.board_id.as_deref() != Some(board) {
        let Some(remote) = read_remote_version(core, board) else {
            return false;
        };
        let Some(bytes) = core.store.read(&format!("boards/{board}/doc.loro")) else {
            return false;
        };
        let Ok(doc) = Board::from_snapshot(&bytes, core.seed) else {
            return false;
        };
        return versions_differ(&doc.version(), &remote);
    }
    let Some(doc) = core.board.as_ref() else {
        return false;
    };
    let version = doc.version();
    if let Some(remote) = core
        .sync
        .sessions
        .get(board)
        .and_then(|s| s.remote_synced.as_ref())
    {
        return versions_differ(&version, remote);
    }
    read_remote_version(core, board).is_some_and(|remote| versions_differ(&version, &remote))
}

/// Whether the open board holds local edits that no peer has received yet.
///
/// Contract (spec 6.9, E4): true when the local board version differs from `session.sent`,
/// or when there is no connected peer and the board changed since it last synced.
pub fn unsent_changes(core: &Core) -> bool {
    let Some(id) = core.board_id.as_deref() else {
        return false;
    };
    // The keeper having every edit counts as "a peer has my changes".
    (unsent_changes_for(core, id) && !keep::acked(core, id)) || unsent_comments(core, id)
}

/// Content hashes of locally added blobs on the open shared board awaiting peer confirmation.
///
/// Contract (spec 6.6, E4): `library::store_blob` on a shared board records each hash in
/// `boards/<id>/pending-blobs.json`, and `net::In::BlobServed` removes it.
pub fn pending_uploads(core: &Core) -> Vec<String> {
    let Some(id) = core.board_id.as_deref() else {
        return Vec::new();
    };
    pending_uploads_for(core, id)
}

/// Short sync or upload status note for the top bar, or `None` when synced.
///
/// Contract (spec 6.6, 6.9, E1, E4): returns translated `"Sending 1 image…"` / `"Sending {count} images…"`
/// while [`pending_uploads`] is non-empty, or `"Not synced yet"` while [`unsent_changes`] is true.
pub fn status_note(core: &Core) -> Option<String> {
    let uploads = pending_uploads(core).len();
    if uploads == 1 {
        return Some(tr("Sending 1 image…").into_owned());
    }
    if uploads > 1 {
        let count = uploads.to_string();
        return Some(trf("Sending {count} images…", &[("count", &count)]));
    }
    if unsent_changes(core) {
        return Some(tr("Not synced yet").into_owned());
    }
    None
}

/// Discard local edits when this device was demoted to Viewer, request the authoritative
/// document from peers with an empty version vector, and optionally raise the access-changed notice.
pub(crate) fn discard_unsent_for_viewer(core: &mut Core, board: &str, show_notice: bool) -> Vec<Effect> {
    cut!();
    discard_unsent_for_viewer_inner(core, board, true, show_notice)
}

fn discard_unsent_for_viewer_inner(
    core: &mut Core,
    board: &str,
    emit_join: bool,
    show_notice: bool,
) -> Vec<Effect> {
    core.sync.held_docs.remove(board);
    let _ = core.store.remove(&format!("boards/{board}/doc.loro"));
    clear_synced_version(core, board);
    clear_remote_version(core, board);
    clear_pending_uploads(core, board);
    core.sync.confirmed_blobs.remove(board);
    crate::library::invalidate_cache(core);
    let mut effects = Vec::new();
    if core.board_id.as_deref() == Some(board) {
        crate::library::release_writer(core, board);
        core.board = None;
        core.selection.clear();
        core.popover = None;
        crate::library::clear_open_persistence(core);
        effects.push(Effect::BoardChanged);
    }
    if let Some(session) = core.sync.sessions.get_mut(board) {
        session.sent.clear();
        session.synced = None;
        session.remote_synced = None;
        session.peer_versions.clear();
        session.have.clear();
        session.want.clear();
        session.on_demand.clear();
        session.progress.clear();
        session.prioritized.clear();
    }
    if emit_join && core.sync.sessions.contains_key(board) {
        effects.push(Effect::Net(net::Out::Join {
            board: board.into(),
            version: Vec::new(),
            peers: access::dial_peers(core, board),
        }));
    }
    if show_notice {
        effects.push(Effect::Notice(
            tr("Your changes made offline were not saved because your access changed.").into_owned(),
        ));
    }
    effects.push(Effect::View);
    effects
}

/// Remove the local document, pending blobs, and version markers when a non-library device with
/// unsent offline edits is removed from the board's access record.
pub(crate) fn discard_removed_board(core: &mut Core, board: &str) {
    clear_held_updates(core, board);
    let _ = core.store.remove(&format!("boards/{board}/doc.loro"));
    for hash in pending_uploads_for(core, board) {
        if let Some(path) = crate::library::blob_path(Some(board), &hash) {
            let _ = core.store.remove(&path);
        }
    }
    clear_pending_uploads(core, board);
    core.sync.confirmed_blobs.remove(board);
    clear_synced_version(core, board);
    clear_remote_version(core, board);
    if core.board_id.as_deref() == Some(board) {
        crate::library::clear_open_persistence(core);
    }
    crate::library::invalidate_cache(core);
}

/// Forward newly imported remote operations to every other connected, authorized peer that has
/// completed its initial `DocHello` and is not already confirmed at `version`.
/// Only verified member writers forward (never guests or viewers), avoiding mesh amplification
/// and preventing a guest with a stale access record from relaying edits.
fn forward_imported(
    core: &Core,
    board: &Board,
    id: &str,
    from: &str,
    pre_version: &[u8],
    version: &[u8],
) -> Result<Vec<Effect>> {
    let me = core.device.node_id();
    if !core.caps.edit || !access::is_member(core, id, &me) || !access::can_write(core, id, &me) {
        return Ok(Vec::new());
    }
    let Some(session) = core.sync.sessions.get(id) else {
        return Ok(Vec::new());
    };
    let recipients: Vec<String> = session
        .peers
        .keys()
        .filter(|peer| {
            peer.as_str() != from
                && authorized(core, id, peer)
                && session
                    .peer_versions
                    .get(peer.as_str())
                    .is_some_and(|pv| !same_version(pv, version))
        })
        .cloned()
        .collect();
    if recipients.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = board.updates_since(pre_version)?;
    Ok(recipients
        .into_iter()
        .map(|peer| Effect::Net(net::Out::Doc { board: id.into(), to: Some(peer), bytes: bytes.clone() }))
        .collect())
}

/// Import an entry from the keeper (spec 8.2). The author is the person of the access record, or the name in the
/// payload, or "Someone".
fn import_kept(core: &mut Core, entry: keep::Accepted) -> Result<Vec<Effect>> {
    let Ok(key) = ref_keep::decode_hex_exact::<32>(&entry.author) else { return Ok(Vec::new()) };
    if !keep::may_write(core, &entry.board, &key) { return Ok(Vec::new()); }
    let board = entry.board.clone();
    // The access record may print the node in another case; match it so `person` finds it.
    let node = access::record(core, &board).and_then(|r| {
        r.body.members.iter().flat_map(|m| m.nodes.iter()).chain(r.body.guests.iter().map(|g| &g.node))
            .find(|n| n.eq_ignore_ascii_case(&entry.author)).cloned()
    }).unwrap_or(entry.author);
    let name = Some(entry.name.trim().to_owned()).filter(|n| !n.is_empty());
    let was_visible = core.board.is_some();
    let mut docs = entry.earlier;
    docs.push(entry.doc);
    let mut effects = match import_updates(core, &board, &node, &docs, Some((name, entry.persist))) {
        // It builds on an entry held until a newer access record is here: both are fetched again then.
        Err(error) if ref_editor::is_missing_history(&error) && keep::pinned(core, &board) => return Ok(Vec::new()),
        result => result?,
    };
    // A live peer's update that came before this history goes in now.
    effects.extend(retry_held_docs(core, &board));
    // A first-time link guest (spec 8.2): the kept copy opens the board; `pending` stays and the device keeps
    // dialling the inviter.
    if core.board_id.as_deref() == Some(board.as_str())
        && core.access.pending.contains_key(&board)
        && core.board.is_some()
        && keep::link_role(core, &board).is_some()
    {
        if core.dialog == Some(crate::ui::Panel::Share) {
            core.dialog = None;
            core.access.share_board = None;
        }
        if !was_visible && !effects.iter().any(|e| matches!(e, Effect::BoardChanged)) {
            effects.push(Effect::BoardChanged);
        }
        effects.push(Effect::View);
    }
    Ok(effects)
}

pub(crate) fn apply_update(core: &mut Core, id: &str, node: &str, bytes: &[u8]) -> Result<Vec<Effect>> {
    match import_updates(core, id, node, std::slice::from_ref(&bytes.to_vec()), None) {
        Ok(mut effects) => {
            effects.extend(retry_held_docs(core, id));
            Ok(effects)
        }
        // Not an error: the history it builds on is on its way (from its author, or forwarded by another peer).
        Err(error) if ref_editor::is_missing_history(&error) => {
            let mut overflow = false;
            hold(&mut core.sync.held_docs, id, node, bytes, None, |_| overflow = true);
            Ok(if overflow { request_peer_history(core, id, false) } else { Vec::new() })
        }
        Err(error) => Err(error),
    }
}

/// Import the held board updates of `board` whose history has arrived, until none more goes in.
pub(crate) fn retry_held_docs(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    loop {
        let Some(held) = core.sync.held_docs.remove(board) else { return effects };
        let mut progress = false;
        let mut left = VecDeque::new();
        for update in held {
            match import_updates(core, board, &update.sender, std::slice::from_ref(&update.bytes), None) {
                Ok(fx) => {
                    effects.extend(fx);
                    progress = true;
                }
                Err(error) if ref_editor::is_missing_history(&error) => left.push_back(update),
                // Refused for good (its author lost the right meanwhile, a bad signature): dropped like any refusal.
                Err(_) => {}
            }
        }
        if !left.is_empty() {
            core.sync.held_docs.insert(board.into(), left);
        }
        if !progress { return effects; }
    }
}

/// Move the synced and remote markers after a remote import: in the live session when there is one, and on disk
/// (`saved`: the board file holds the import), else in `unsaved_versions` until the board file is written.
fn note_imported(core: &mut Core, id: &str, had_local: bool, pre_version: &[u8], version: &[u8], saved: bool) {
    let (update_synced, update_remote) = match core.sync.sessions.get_mut(id) {
        Some(session) => {
            session.sent = version.to_vec();
            let peer_confirms = session.peer_versions.values().any(|pv| same_version(pv, version));
            let update_synced = !had_local
                || session.synced.as_deref().is_none_or(|s| same_version(s, pre_version))
                || peer_confirms;
            if update_synced {
                session.synced = Some(version.to_vec());
            }
            let update_remote = !had_local
                || session.remote_synced.as_deref().is_none_or(|r| same_version(r, pre_version))
                || peer_confirms;
            if update_remote {
                session.remote_synced = Some(version.to_vec());
            }
            (update_synced, update_remote)
        }
        None => (
            !had_local || read_synced_version(core, id).is_none_or(|s| same_version(&s, pre_version)),
            !had_local || read_remote_version(core, id).is_none_or(|r| same_version(&r, pre_version)),
        ),
    };
    if saved {
        if update_synced {
            write_synced_version(core, id, version);
        }
        if update_remote {
            write_remote_version(core, id, version);
        }
    } else if update_synced || update_remote {
        let mut all = core.sync.unsaved_versions.borrow_mut();
        let v = all.entry(id.to_owned()).or_default();
        if update_synced {
            v[0] = Some(version.to_vec());
        }
        if update_remote {
            v[1] = Some(version.to_vec());
        }
    }
}

/// Import `bytes` from `node` (a peer, or the author of a kept entry). Works without a live session.
/// `persist: false` leaves the open board unsaved: `library::tick` saves it (more keeper catch-up follows).
/// Import remote updates (or snapshots), oldest first, with one view rebuild for all of them.
fn import_updates(
    core: &mut Core, id: &str, node: &str, docs: &[Vec<u8>], kept: Option<(Option<String>, bool)>,
) -> Result<Vec<Effect>> {
    let Some((first, rest)) = docs.split_first() else { return Ok(Vec::new()) };
    let active = core.board_id.as_deref() == Some(id);
    let someone = || tr("Someone").into_owned();
    let persist = kept.as_ref().is_none_or(|(_, persist)| *persist);
    let from_keeper = kept.is_some();
    let kept_name = kept.and_then(|(name, _)| name);
    let author = access::person(core, id, node).or_else(|| kept_name.clone()).unwrap_or_else(someone);
    let live = core.sync.sessions.contains_key(id);
    let mut effects = Vec::new();
    if active && core.board.is_some() {
        let was_unsent = unsent_changes_for(core, id);
        let pre_version = core.board.as_ref().unwrap().version();
        // Flush unsent local edits first. Advancing the sent vector after importing must not lose them.
        let mut flushed_local = false;
        let mut release_held = false;
        if core.caps.edit && access::can_write(core, id, &core.device.node_id()) {
            let board = core.board.as_ref().unwrap();
            let cur = board.version();
            let send_bytes = if let Some(session) = core.sync.sessions.get(id)
                && !same_version(&session.sent, &cur)
            {
                Some(board.updates_since(&session.sent)?)
            } else {
                None
            };
            if let Some(bytes) = send_bytes {
                if let Some(session) = core.sync.sessions.get_mut(id) {
                    release_held = session.held_live.take().is_some();
                }
                effects.push(Effect::Net(net::Out::Doc {
                    board: id.into(), to: None, bytes,
                }));
                if release_held && let Some(presence) = presence_effect(core) {
                    effects.push(presence);
                }
                flushed_local = true;
            }
        }
        let (auth, sender) = verifier(core, id, Some(node));
        let change = core.board.as_mut().unwrap().import_batch_verified(docs, |probe, before, after| {
            verify_board(probe, before, after, id, sender.as_deref(), &auth)
        })?;
        let version = core.board.as_ref().unwrap().version();
        let imported_remote = !same_version(&pre_version, &version);
        let was_writable = core.library.locked_by.is_none();
        let save = persist && crate::library::can_save_board(core, id);
        if was_writable && core.library.locked_by.is_some() {
            effects.push(Effect::View);
        }
        if !imported_remote {
            if flushed_local
                && let Some(session) = core.sync.sessions.get_mut(id)
            {
                session.sent = version;
            }
            // The end of a catch-up whose last entries were here already: save the ones imported before it.
            if save {
                if core.library.dirty {
                    let board = core.board.as_ref().unwrap();
                    let (title, snap) = (board.title().to_owned(), board.snapshot()?);
                    crate::library::persist_snapshot(core, id, &title, &snap)?;
                    crate::library::mark_synced_snapshot(core, snap);
                } else {
                    keep::doc_current(core, id);
                }
            }
            return Ok(effects);
        }
        core.library.dirty = true;
        if core.caps.library {
            let version_effects = crate::versions::note_remote(core, &author);
            if version_effects.iter().any(|e| matches!(e, Effect::Notice(_))) {
                let name = access::person_name(core, id, node).or(kept_name).unwrap_or_else(someone);
                crate::panels::toasts::set_version_alert(core, name, change.deleted.len().max(1));
            }
            effects.extend(version_effects);
        }
        if save {
            let board = core.board.as_ref().unwrap();
            let title = board.title().to_owned();
            let snap = board.snapshot()?;
            crate::library::persist_snapshot(core, id, &title, &snap)?;
            crate::library::mark_synced_snapshot(core, snap);
        }
        note_imported(core, id, true, &pre_version, &version, save);
        effects.extend(forward_imported(
            core,
            core.board.as_ref().unwrap(),
            id,
            node,
            &pre_version,
            &version,
        )?);
        if live && !version.is_empty() {
            effects.push(Effect::Net(net::Out::Join {
                board: id.into(),
                version,
                peers: vec![],
            }));
        }
        if prune_pending_uploads(core, id) || (was_unsent && !unsent_changes_for(core, id)) {
            effects.push(Effect::View);
        }
        let before = core.selection.len();
        core.selection.retain(|id| !change.deleted.contains(id));
        // A peer deleted a selected item: its style-bar sheet, table or context menu would act on what is left.
        if core.selection.len() != before
            && core.popover.as_deref().is_some_and(|p| p.starts_with("sel:") || p.starts_with("table:") || p.starts_with("ctx:"))
        {
            core.popover = None;
            effects.push(Effect::View);
        }
        let mut changed = change.changed;
        if let Some(board) = core.board.as_ref() {
            if let Some(session) = core.sync.sessions.get_mut(id) {
                let changed_set: std::collections::HashSet<&str> = changed.iter().map(String::as_str).collect();
                let deleted_set: std::collections::HashSet<&str> = change.deleted.iter().map(String::as_str).collect();
                let mut live_modified = false;
                session.peer_live.retain(|_, (_, _, live)| {
                    if crate::live::prune_live_for_import(live, board, &changed_set, &deleted_set) {
                        live_modified = true;
                    }
                    live.preview.is_some() || live.draft.is_some()
                });
                if live_modified {
                    for extra in rebuild_remote_previews(session, Some(board)) {
                        if !changed.contains(&extra) && !change.deleted.contains(&extra) {
                            changed.push(extra);
                        }
                    }
                }
            }
            append_bound_connectors(board, &mut changed);
            changed.retain(|id| !change.deleted.contains(id));
        }
        effects.push(Effect::Items { changed, deleted: change.deleted });
        effects.push(Effect::Selection);
        if core.board.as_mut().is_some_and(|b| b.take_groups_changed()) && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    } else {
        let mut had_local = false;
        let mut pre_version = Vec::new();
        let mut board = if let Some(snapshot) = core.store.read(&format!("boards/{id}/doc.loro")) {
            let mut board = Board::from_snapshot(&snapshot, core.seed)?;
            had_local = true;
            pre_version = board.version();
            let (auth, sender) = verifier(core, id, Some(node));
            board.import_batch_verified(docs, |probe, before, after| {
                verify_board(probe, before, after, id, sender.as_deref(), &auth)
            })?;
            board
        } else if from_keeper {
            let mut board = Board::from_snapshot(first, core.seed)?;
            if !rest.is_empty() {
                board.import_batch(rest)?;
            }
            board
        } else {
            let (auth, sender) = verifier(core, id, Some(node));
            let editor = ref_editor::Editor::from_snapshot_verified(first, |probe| {
                verify_board(probe, &loro::VersionVector::new(), &probe.oplog_vv(), id, sender.as_deref(), &auth)
            })?;
            let mut board = Board::from_editor(editor, core.seed)?;
            if !rest.is_empty() {
                board.import_batch_verified(rest, |probe, before, after| {
                    verify_board(probe, before, after, id, sender.as_deref(), &auth)
                })?;
            }
            board
        };
        let replayed_pending = crate::library::replay_pending_edits(core, id, &mut board);
        let version = board.version();
        let imported_remote = !had_local || !same_version(&pre_version, &version) || replayed_pending;
        let pending_auto_open = !active && core.access.auto_open.contains(id);
        if !imported_remote {
            // The board file holds every entry already.
            keep::doc_current(core, id);
            if !active && !pending_auto_open {
                return Ok(effects);
            }
        }
        // Validate snapshot compatibility even on first receipt, then persist with board.json metadata.
        board.clear_preview();
        let title = board.title().to_owned();
        let snap = board.snapshot()?;
        if imported_remote {
            crate::library::persist_snapshot(core, id, &title, &snap)?;
            note_imported(core, id, had_local, &pre_version, &version, true);
            // Skip forwarding on first receipt (`!had_local`): `pre_version` is empty so
            // `updates_since(&[])` would re-send the whole board snapshot.
            if had_local {
                effects.extend(forward_imported(core, &board, id, node, &pre_version, &version)?);
            }
            if live && !version.is_empty() {
                effects.push(Effect::Net(net::Out::Join {
                    board: id.into(),
                    version,
                    peers: vec![],
                }));
            }
        }
        let should_auto_open = !active && core.access.auto_open.remove(id);
        if active {
            crate::library::claim_open_board(core, id);
            let comments = core.comments.take();
            let comments_dirty = core.comments_dirty;
            let comments_load_failed = core.comments_load_failed;
            effects.extend(core.dispatch(crate::Event::Open(board), &Default::default()));
            if comments.is_some() || comments_load_failed {
                core.comments = comments;
                core.comments_dirty = comments_dirty;
                core.comments_load_failed = comments_load_failed;
            } else if let Err(error) = crate::library::load_and_migrate_comments(core, id) {
                effects.push(Effect::Error(error.to_string()));
            }
            crate::library::mark_synced_snapshot(core, snap);
            if core.caps.library {
                effects.extend(crate::versions::note_remote(core, &author));
            }
            effects.push(Effect::BoardChanged);
        } else if should_auto_open {
            if core.board.is_some() && core.library.dirty {
                effects.extend(crate::library::save(core));
            }
            core.dialog = None;
            core.access.share_board = None;
            core.popover = None;
            effects.extend(crate::library::open(core, id));
            if core.caps.library {
                effects.extend(crate::versions::note_remote(core, &author));
            }
        }
    }
    effects.extend(blobs(core, id));
    Ok(effects)
}

pub(crate) fn blobs(core: &mut Core, id: &str) -> Vec<Effect> {
    if core.board_id.as_deref() != Some(id) { return vec![]; }
    // The keeper's image list goes next to `WantBlobs` / `HaveBlobs` (kept boards that pass the gate only).
    let mut effects = keep::blobs(core, id);
    effects.extend(peer_blobs(core, id));
    effects.extend(crate::small::plan(core, id));
    effects
}

fn peer_blobs(core: &mut Core, id: &str) -> Vec<Effect> {
    let pruned = prune_pending_uploads(core, id);
    let hashes = referenced_blobs(core);
    let local_links = crate::linked_images::carry::local_link_only_hashes(core, id);
    let present: BTreeSet<_> = hashes.iter()
        .filter(|hash| crate::library::has_blob(core, Some(id), hash))
        .cloned()
        .collect();
    // A small copy is of no use beside its original.
    let spare: BTreeSet<String> = crate::small::shown(core).into_iter()
        .filter(|(asset, _)| present.contains(*asset)).map(|(_, file)| file.to_owned()).collect();
    let Some(session) = core.sync.sessions.get_mut(id) else { return vec![]; };
    let (mut have, mut want) = (Vec::new(), Vec::new());
    for hash in hashes {
        if present.contains(&hash) {
            session.want.remove(&hash);
            session.progress.remove(&hash);
            if session.have.insert(hash.clone()) { have.push(hash); }
        } else if local_links.contains(&hash) || spare.contains(&hash) {
            session.want.remove(&hash);
            session.progress.remove(&hash);
            session.have.remove(&hash);
        } else if session.want.insert(hash.clone()) { want.push(hash); }
    }
    let mut effects = Vec::new();
    if !have.is_empty() { effects.push(Effect::Net(net::Out::HaveBlobs { board: id.into(), hashes: have })); }
    if !want.is_empty() { effects.push(Effect::Net(net::Out::WantBlobs { board: id.into(), hashes: want })); }
    effects.extend(prioritize(core, id, true));
    if pruned {
        effects.push(Effect::View);
    }
    effects
}

/// Ask for one original of the open board regardless of the viewport (an export or copy needs its bytes and the
/// shell no longer has them). It leaves `have`, joins `want` and goes first in `WantBlobs` / `PrioritizeBlobs`,
/// and the keeper list is recomputed. Ignored for another board, an unknown hash or a board without a session.
pub fn request_blob(core: &mut Core, board: &str, hash: &str) -> Vec<Effect> {
    cut!();
    if core.board_id.as_deref() != Some(board) || !crate::library::valid_blob_hash(hash) {
        return vec![];
    }
    let on_board = referenced_blobs(core).contains(hash);
    if !on_board || crate::library::has_blob(core, Some(board), hash) {
        return vec![];
    }
    let Some(session) = core.sync.sessions.get_mut(board) else { return vec![] };
    session.have.remove(hash);
    session.want.insert(hash.to_owned());
    if !session.on_demand.iter().any(|h| h == hash) {
        session.on_demand.insert(0, hash.to_owned());
    }
    let mut effects = keep::blobs(core, board);
    effects.push(Effect::Net(net::Out::WantBlobs { board: board.into(), hashes: vec![hash.to_owned()] }));
    effects.extend(prioritize(core, board, true));
    effects
}

/// Nothing came for this long: small copies still missing are not waited for any more.
const SMALL_WAIT_MS: u64 = 4_000;
const SMALL_GIVEN_UP: u64 = u64::MAX;

/// Wanted blobs: on-demand originals first, then the small copies of the whole board (on screen first), then the
/// originals on screen in draw order, without repeats. A page leaves out originals whose small copy is as sharp.
fn visible_wanted(core: &Core, id: &str) -> Vec<String> {
    let (Some(board), Some(session)) = (core.board.as_ref(), core.sync.sessions.get(id)) else { return vec![] };
    let [vx, vy, vw, vh] = core.viewport;
    let mut out: Vec<String> = session.on_demand.iter().filter(|h| session.want.contains(*h)).cloned().collect();
    let on_screen = |item: &ref_editor::Node| {
        let r = core.camera.rect_to_screen([item.x, item.y, item.width, item.height]);
        core.modes.shows(item) && r[0] + r[2] >= vx && r[1] + r[3] >= vy && r[0] <= vx + vw && r[1] <= vy + vh
    };
    let mut listed: BTreeSet<String> = out.iter().cloned().collect();
    for seen in [true, false] {
        for item in board.items() {
            let Some(file) = item.asset.as_deref().and_then(|asset| board.small_file(asset)) else { continue };
            if session.want.contains(file) && !listed.contains(file) && on_screen(item) == seen {
                listed.insert(file.to_owned());
                out.push(file.to_owned());
            }
        }
    }
    let coming = session.small_since.is_some_and(|since| since != SMALL_GIVEN_UP);
    let enough = crate::small::Enough::on(core);
    for item in board.items() {
        if on_screen(item) && !enough.shows(item, coming) {
            for hash in crate::linked_images::carry::media_hashes(item, &core.library.assets) {
                if session.want.contains(hash) && listed.insert(hash.to_owned()) {
                    out.push(hash.to_owned());
                }
            }
        }
    }
    out
}

/// Send the on-screen wanted blobs; an empty list (nothing wanted on screen) drops off-screen requests.
/// `always` re-sends an unchanged non-empty list (after sync events); camera moves send only changes.
fn prioritize(core: &mut Core, id: &str, always: bool) -> Vec<Effect> {
    if core.sync.screen_density.is_some() {
        let now = core.device.now_ms();
        let waits = small_copies_wanted(core);
        if let Some(session) = core.sync.sessions.get_mut(id) {
            session.small_since = waits.then(|| {
                let since = session.small_since.unwrap_or(now);
                let last = session.arriving.map_or(since, |(_, last)| last.max(since));
                if since == SMALL_GIVEN_UP || now.saturating_sub(last) >= SMALL_WAIT_MS { SMALL_GIVEN_UP } else { since }
            });
        }
    }
    let visible = visible_wanted(core, id);
    let Some(session) = core.sync.sessions.get_mut(id) else { return vec![] };
    let changed = session.prioritized != visible;
    if !changed && !(always && !visible.is_empty()) { return vec![]; }
    session.prioritized = visible.clone();
    vec![Effect::Net(net::Out::PrioritizeBlobs { board: id.into(), hashes: visible })]
}

/// After the camera or viewport moved (fit, pan, zoom, resize): re-rank downloads for what is now on screen.
pub(crate) fn prioritize_visible(core: &mut Core) -> Vec<Effect> {
    let Some(id) = core.board_id.clone() else { return vec![] };
    if core.board.is_none() || !core.sync.sessions.contains_key(&id) { return vec![]; }
    prioritize(core, &id, false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::access::{tests::{core, shared}, Role};
    use ref_editor::Command;

    fn board() -> Board { Board::from_items("Shared", vec![], 1).unwrap() }

    #[test]
    fn internet_blank_relay_uses_n0_or_the_build_override() {
        const API_KEY: &str = "secret-test-key";
        let mut core = core(7);
        core.settings.set("syncConnection", crate::settings::Value::Text("internet".into())).unwrap();
        let override_url = "https://relay.example.org";
        for (api_key, paid) in [(None, false), (Some(""), false), (Some(" \n"), false), (Some(API_KEY), true)] {
            for (override_setting, fallback) in [
                (None, "n0"),
                (Some(""), "n0"),
                (Some(" \t"), "n0"),
                (Some(" https://relay.example.org\n"), override_url),
            ] {
                let expected = if paid { "n0" } else { fallback };
                let selected = select_default_relay(api_key, override_setting);
                assert_eq!(selected, expected);
                let effective = effective_relay_with_default(&core, None, selected).unwrap();
                assert_eq!(effective, expected);
                assert!(!effective.contains(API_KEY));
            }
        }
        set_relay_url(&mut core, "board-1", "n0");
        assert_eq!(effective_relay_with_default(&core, Some("board-1"), override_url).as_deref(), Some("n0"));
    }

    #[test]
    fn user_relay_url_wins_over_the_build_default() {
        let mut core = core(7);
        core.settings.set("syncConnection", crate::settings::Value::Text("internet".into())).unwrap();
        core.settings.set("syncRelayUrl", crate::settings::Value::Text("https://user.example/relay".into())).unwrap();
        assert_eq!(effective_relay(&core, None).as_deref(), Some("https://user.example/relay"));
    }

    #[test]
    fn the_copied_https_link_is_only_board_ticket_link_secret_and_keep() {
        // The transport proves tickets never hold the relay key (ref-sync); the link Share copies must add nothing else.
        let node = core(7).device.node_id();
        let ticket = encode_relay_ticket(&node, "https://aps1-1.relay.n0.iroh.link./");
        let link = make_kept_grant_link("board-net", &ticket, "link1", "secret1", Some([7; 16]));
        let keep = ref_keep::encode_hex(&[7; 16]);
        assert_eq!(link, format!("{LINK_BASE}board-net#t={ticket}&l=link1&s=secret1&k={keep}"));
        assert!(!link.to_ascii_lowercase().contains("token"));
    }

    #[test]
    fn board_links_round_trip_the_home_relay_and_join_through_it() {
        let node = core(7).device.node_id();
        for (relay, setting) in [
            ("https://aps1-1.relay.n0.iroh.link./", "n0"),
            ("https://USE1-1.relay.n0.iroh.link/", "n0"),
            ("https://relay.miref.e18.us:8443/", "https://relay.miref.e18.us:8443/"),
            ("https://other.test/aps1-1.relay.n0.iroh.link/", "https://other.test/aps1-1.relay.n0.iroh.link/"),
        ] {
            let ticket = encode_relay_ticket(&node, relay);
            let link = make_grant_link("board-net", &ticket, "link1", "secret1");
            let parsed = parse_board_link(&link).unwrap();
            assert_eq!(parsed.peer.as_deref().and_then(peer_ticket_relay).as_deref(), Some(relay));

            let mut guest = core(8);
            let effects = open_link_in(&mut guest, &link, false);
            assert_eq!(config(&guest, "board-net").relay_url, setting);
            assert!(effects.iter().any(|e| matches!(
                e, Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == setting
            )), "{effects:?}");
            assert!(effects.iter().any(|e| matches!(
                e, Effect::Net(net::Out::Join { peers, .. }) if peers.contains(&ticket)
            )), "{effects:?}");
        }
    }

    #[test]
    fn viewer_updates_are_dropped() {
        let mut owner = core(7);
        let viewer = core(8).device.node_id();
        shared(&mut owner, &viewer, Role::Viewer);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let before = owner.board.as_ref().unwrap().version();
        let mut remote = Board::from_snapshot(&owner.board.as_ref().unwrap().snapshot().unwrap(), 2).unwrap();
        remote.commit(Command::Rename { title: "Unauthorized".into() }).unwrap();
        let effects = on_net(&mut owner, net::In::DocUpdate {
            board: "board-1".into(), node: viewer, bytes: remote.snapshot().unwrap(),
        });
        assert!(effects.is_empty());
        assert_eq!(owner.board.as_ref().unwrap().version(), before);
        assert_eq!(owner.board.as_ref().unwrap().title(), "Shared");
    }

    #[test]
    fn admitted_link_guest_coming_up_is_listed_by_its_guest_name() {
        let mut owner = core(7);
        shared(&mut owner, "peer", Role::Viewer);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        access::create_link(&mut owner, "board-1", Role::Viewer, false).unwrap();
        let link = access::record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets["board-1"][&link].clone();
        let guest = core(8).device.node_id();
        let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": "Guest B" } });
        access::on_message(&mut owner, "board-1", &guest, &serde_json::to_vec(&join).unwrap()).unwrap();
        assert_eq!(access::role_of(&access::record(&owner, "board-1").unwrap(), &guest), Some(Role::Viewer));
        let effects = on_net(&mut owner, net::In::PeerUp {
            board: "board-1".into(), node: guest.clone(), user: net::PeerUser::default(),
        });
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let user = &owner.sync.sessions["board-1"].peers[&guest];
        assert_eq!((user.name.as_str(), user.email.as_str()), ("Guest B", ""));
    }

    /// Owner (seed 7) plus four link guests: me (8, editor), `ed` (9, editor), `vw` (10, viewer), `rm` (11, editor).
    /// `me` holds the signed record and has an open session; the guests' nodes are returned in that order.
    struct Mesh { owner: Core, me: Core, ed: String, vw: String, rm: String }

    fn guest_mesh() -> Mesh {
        let mut owner = core(7);
        shared(&mut owner, "peer", Role::Viewer);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let (mut me, ed, vw, rm) = (core(8), core(9).device.node_id(), core(10).device.node_id(), core(11).device.node_id());
        access::create_link(&mut owner, "board-1", Role::Editor, false).unwrap();
        access::create_link(&mut owner, "board-1", Role::Viewer, false).unwrap();
        let links = access::record(&owner, "board-1").unwrap().body.links;
        for (node, name, link) in [
            (me.device.node_id(), "Me", &links[0]), (ed.clone(), "Ed", &links[0]),
            (vw.clone(), "Vw", &links[1]), (rm.clone(), "Rm", &links[0]),
        ] {
            let secret = owner.access.link_secrets["board-1"][&link.id].clone();
            let join = serde_json::json!({ "linkJoin": { "link": link.id, "secret": secret, "name": name } });
            access::on_message(&mut owner, "board-1", &node, &serde_json::to_vec(&join).unwrap()).unwrap();
        }
        let owner_node = owner.device.node_id();
        me.access.token = Some(access::tests::token(&owner, &me.device.node_id()));
        open_link(&mut me, &make_link("board-1", Some(&owner_node)));
        let record = serde_json::to_vec(&serde_json::json!({ "record": access::record(&owner, "board-1").unwrap() })).unwrap();
        on_net(&mut me, net::In::Access { board: "board-1".into(), node: owner_node, bytes: record });
        me.board_id = Some("board-1".into());
        me.board = Some(board());
        let sent = me.board.as_ref().unwrap().version();
        me.sync.sessions.insert("board-1".into(), Session { sent, ..Session::default() });
        Mesh { owner, me, ed, vw, rm }
    }

    fn peer_up(core: &mut Core, node: &str) {
        on_net(core, net::In::PeerUp { board: "board-1".into(), node: node.into(), user: net::PeerUser::default() });
    }

    fn renamed(core: &Core, title: &str) -> Vec<u8> {
        let mut remote = Board::from_snapshot(&core.board.as_ref().unwrap().snapshot().unwrap(), 2).unwrap();
        remote.commit(Command::Rename { title: title.into() }).unwrap();
        remote.snapshot().unwrap()
    }

    #[test]
    fn a_guest_accepts_another_guest_as_a_peer() {
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        assert_eq!(m.me.sync.sessions["board-1"].peers[&m.ed].name, "Ed");
    }

    #[test]
    fn a_guest_takes_edits_from_an_editor_guest_and_not_from_a_viewer_guest() {
        let mut m = guest_mesh();
        let bytes = renamed(&m.me, "From viewer");
        on_net(&mut m.me, net::In::DocUpdate { board: "board-1".into(), node: m.vw.clone(), bytes });
        assert_eq!(m.me.board.as_ref().unwrap().title(), "Shared");
        let bytes = renamed(&m.me, "From editor");
        on_net(&mut m.me, net::In::DocUpdate { board: "board-1".into(), node: m.ed.clone(), bytes });
        assert_eq!(m.me.board.as_ref().unwrap().title(), "From editor");
    }

    #[test]
    fn a_hello_from_a_new_peer_does_not_swallow_unsent_local_edits() {
        // A local edit not yet broadcast, then a new peer says hello: the edit must still go to everybody,
        // not only to the newcomer (which is all the reply to the hello carries).
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        let mut other = Board::from_snapshot(&m.me.board.as_ref().unwrap().snapshot().unwrap(), 5).unwrap();
        m.me.board.as_mut().unwrap().commit(Command::Rename { title: "Local".into() }).unwrap();
        let effects = on_net(&mut m.me, net::In::DocHello { board: "board-1".into(), node: m.ed.clone(), version: Vec::new() });
        let broadcast = effects.iter().find_map(|e| match e {
            Effect::Net(net::Out::Doc { to: None, bytes, .. }) => Some(bytes.clone()),
            _ => None,
        });
        let bytes = broadcast.unwrap_or_else(|| panic!("unsent edit not broadcast: {effects:?}"));
        other.import(&bytes).unwrap();
        assert_eq!(other.title(), "Local");
    }

    #[test]
    fn a_viewer_does_not_broadcast_on_a_hello() {
        let mut m = guest_mesh();
        let me_node = m.me.device.node_id();
        let demote = access::set_guest_role(&mut m.owner, "board-1", &me_node, Role::Viewer).unwrap();
        let bytes = demote.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if *node == me_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        on_net(&mut m.me, net::In::Access { board: "board-1".into(), node: m.owner.device.node_id(), bytes });
        assert!(!access::can_write(&m.me, "board-1", &me_node));
        m.me.board = Some(board());
        let sent = m.me.board.as_ref().unwrap().version();
        m.me.sync.sessions.get_mut("board-1").unwrap().sent = sent;
        m.me.board.as_mut().unwrap().commit(Command::Rename { title: "Local".into() }).unwrap();
        peer_up(&mut m.me, &m.ed);
        let effects = on_net(&mut m.me, net::In::DocHello {
            board: "board-1".into(), node: m.ed.clone(), version: Vec::new(),
        });
        assert!(!effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { to: None, .. }))), "{effects:?}");
        assert!(effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { to: Some(n), .. }) if *n == m.ed)), "{effects:?}");
    }

    #[test]
    fn after_a_hello_flush_the_next_send_has_nothing_left() {
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        m.me.board.as_mut().unwrap().commit(Command::Rename { title: "Local".into() }).unwrap();
        let effects = on_net(&mut m.me, net::In::DocHello {
            board: "board-1".into(), node: m.ed.clone(), version: Vec::new(),
        });
        assert!(effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { to: None, .. }))), "{effects:?}");
        let next = send_pending(&mut m.me);
        assert!(!next.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))), "{next:?}");
    }

    #[test]
    fn a_link_guest_gets_every_member_device_when_its_record_arrives() {
        let mut owner = core(7);
        let owner_node = owner.device.node_id();
        let second_member = core(12).device.node_id();
        shared(&mut owner, &second_member, Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        access::create_link(&mut owner, "board-1", Role::Editor, false).unwrap();
        let link = access::record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets["board-1"][&link].clone();
        let other_guest = core(9).device.node_id();
        let mut guest = core(8);
        let guest_node = guest.device.node_id();
        for (node, name) in [(&other_guest, "Other"), (&guest_node, "Guest")] {
            let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": name } });
            access::on_message(&mut owner, "board-1", node, &serde_json::to_vec(&join).unwrap()).unwrap();
        }
        open_link(&mut guest, &make_grant_link("board-1", &owner_node, &link, &secret));
        let rec_bytes = serde_json::to_vec(&serde_json::json!({
            "record": access::record(&owner, "board-1").unwrap()
        })).unwrap();
        let effects = on_net(&mut guest, net::In::Access {
            board: "board-1".into(), node: owner_node.clone(), bytes: rec_bytes,
        });
        let peers = effects.iter().find_map(|e| match e {
            Effect::Net(net::Out::Join { board, peers, .. }) if board == "board-1" => Some(peers.clone()),
            _ => None,
        }).expect("Out::Join in effects");
        assert!(peers.contains(&owner_node), "{peers:?}");
        assert!(peers.contains(&second_member), "{peers:?}");
        assert!(!peers.contains(&other_guest), "{peers:?}");
        assert!(!peers.contains(&guest_node), "{peers:?}");
    }

    #[test]
    fn an_admitted_editor_only_uses_reinvite_tickets_from_board_members() {
        let board = "board-1";
        let mut owner = core(7);
        let owner_node = owner.device.node_id();
        let mut guest = core(8);
        guest.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
        let guest_node = guest.device.node_id();
        let record = shared(&mut owner, &guest_node, Role::Editor);
        guest.access.token = Some("fixture-token".into());
        let link = |ticket: &str| format!("https://miref.e18.us/b/{board}#t={ticket}");
        open_link_in(&mut guest, &link(&owner_node), false);
        let bytes = serde_json::to_vec(&serde_json::json!({ "record": record })).unwrap();
        on_net(&mut guest, net::In::Access { board: board.into(), node: owner_node.clone(), bytes });
        assert_eq!(access::role_of(&access::record(&guest, board).unwrap(), &guest_node), Some(Role::Editor));

        let attacker = core(9).device.node_id();
        let untrusted = encode_relay_ticket(&attacker, "https://attacker.example/");
        let effects = open_link_in(&mut guest, &link(&untrusted), false);
        assert!(!uses_relay(&guest, Some(board)));
        assert!(effects.iter().any(|e| matches!(e,
            Effect::Net(net::Out::Join { peers, .. }) if peers == std::slice::from_ref(&owner_node)
        )), "{effects:?}");

        let old = "https://old.relay.test/";
        set_relay_url(&mut guest, board, old);
        assert_eq!(effective_relay(&guest, Some(board)).as_deref(), Some(old));
        let effects = open_link_in(&mut guest, &link(&owner_node), false);
        assert!(!uses_relay(&guest, Some(board)));
        assert!(effects.iter().any(|e| matches!(e,
            Effect::Net(net::Out::Start { relay_url: None, .. })
        )), "{effects:?}");
    }

    #[test]
    fn approving_a_member_device_makes_the_signer_dial_it() {
        let mut owner = core(7);
        shared(&mut owner, "existing-member", Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let new_member = core(8).device.node_id();
        let tok = access::tests::token(&owner, &new_member);
        let req = serde_json::to_vec(&serde_json::json!({ "request": { "token": tok } })).unwrap();
        access::on_message(&mut owner, "board-1", &new_member, &req).unwrap();
        let effects = access::approve(&mut owner, "board-1", &new_member, Role::Editor).unwrap();
        let allow_idx = effects.iter().position(|e| matches!(
            e, Effect::Net(net::Out::Allow { board, .. }) if board == "board-1"
        )).expect("Out::Allow in effects");
        let (join_idx, peers) = effects.iter().enumerate().find_map(|(i, e)| match e {
            Effect::Net(net::Out::Join { board, peers, .. }) if board == "board-1" => Some((i, peers.clone())),
            _ => None,
        }).expect("Out::Join in effects");
        assert!(join_idx > allow_idx, "Join must follow Allow: {effects:?}");
        assert!(peers.contains(&new_member), "{peers:?}");
    }

    #[test]
    fn removing_a_member_device_makes_the_signer_rejoin_without_it() {
        // The transport replaces its ticket peers with a non-empty join list, so a removed (or demoted) member
        // device stops being trusted as a hub on the signer too, not only on the devices that receive the record.
        let mut owner = core(7);
        let gone = core(8).device.node_id();
        shared(&mut owner, &gone, Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let effects = access::remove(&mut owner, "board-1", "peer@example.com").unwrap();
        let peers = effects.iter().find_map(|e| match e {
            Effect::Net(net::Out::Join { board, peers, .. }) if board == "board-1" => Some(peers.clone()),
            _ => None,
        }).unwrap_or_else(|| panic!("no Join after removing a member: {effects:?}"));
        assert!(!peers.contains(&gone), "{peers:?}");
    }

    #[test]
    fn admitting_a_guest_sends_no_join_from_the_signer() {
        let mut owner = core(7);
        shared(&mut owner, "existing-member", Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        access::create_link(&mut owner, "board-1", Role::Editor, false).unwrap();
        let link = access::record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets["board-1"][&link].clone();
        let guest = core(8).device.node_id();
        let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": "Guest" } });
        let effects = access::on_message(&mut owner, "board-1", &guest, &serde_json::to_vec(&join).unwrap()).unwrap();
        assert_eq!(access::role_of(&access::record(&owner, "board-1").unwrap(), &guest), Some(Role::Editor));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { .. }))), "{effects:?}");
    }

    #[test]
    fn a_hello_from_a_peer_that_already_has_an_edit_still_sends_it_to_the_others() {
        // The peer got the edit earlier as a reply; the others never did. Its matching hello must not mark it sent.
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        let mut other = Board::from_snapshot(&m.me.board.as_ref().unwrap().snapshot().unwrap(), 5).unwrap();
        m.me.board.as_mut().unwrap().commit(Command::Rename { title: "Local".into() }).unwrap();
        let version = m.me.board.as_ref().unwrap().version();
        let effects = on_net(&mut m.me, net::In::DocHello { board: "board-1".into(), node: m.ed.clone(), version });
        let bytes = effects.iter().find_map(|e| match e {
            Effect::Net(net::Out::Doc { to: None, bytes, .. }) => Some(bytes.clone()),
            _ => None,
        }).unwrap_or_else(|| panic!("unsent edit not broadcast: {effects:?}"));
        other.import(&bytes).unwrap();
        assert_eq!(other.title(), "Local");
    }

    #[test]
    fn a_guest_does_not_forward_what_it_imports() {
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        peer_up(&mut m.me, &m.rm);
        m.me.sync.sessions.get_mut("board-1").unwrap().peer_versions.insert(m.rm.clone(), Vec::new());
        let bytes = renamed(&m.me, "Imported");
        let effects = on_net(&mut m.me, net::In::DocUpdate { board: "board-1".into(), node: m.ed.clone(), bytes });
        assert_eq!(m.me.board.as_ref().unwrap().title(), "Imported");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))), "{effects:?}");
    }

    #[test]
    fn a_guest_drops_a_guest_removed_by_a_record_that_came_from_another_guest() {
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.rm);
        let me_node = m.me.device.node_id();
        let removal = access::remove_guest(&mut m.owner, "board-1", &m.rm).unwrap();
        let bytes = removal.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if *node == me_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        let rev = access::record(&m.owner, "board-1").unwrap().body.rev;
        let effects = on_net(&mut m.me, net::In::Access { board: "board-1".into(), node: m.ed.clone(), bytes: bytes.clone() });
        assert_eq!(access::record(&m.me, "board-1").unwrap().body.rev, rev);
        let allowed = effects.iter().find_map(|e| match e {
            Effect::Net(net::Out::Allow { nodes: Some(nodes), .. }) => Some(nodes.clone()),
            _ => None,
        }).expect("Allow");
        assert!(!allowed.contains(&m.rm) && allowed.contains(&m.ed), "{allowed:?}");
        let mut told: Vec<String> = effects.iter().filter_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes: b, .. }) if *b == bytes => Some(node.clone()),
            _ => None,
        }).collect();
        told.sort();
        let mut expected: Vec<String> = allowed.iter().chain([&m.rm]).filter(|n| **n != me_node && **n != m.ed).cloned().collect();
        expected.sort();
        assert_eq!(told, expected);
        assert!(told.contains(&m.rm));
        let bytes = renamed(&m.me, "From removed");
        assert!(on_net(&mut m.me, net::In::DocUpdate { board: "board-1".into(), node: m.rm.clone(), bytes }).is_empty());
        let presence = net::Presence { cursor: Some([1., 2.]), ..Default::default() };
        on_net(&mut m.me, net::In::Presence { board: "board-1".into(), node: m.rm.clone(), presence });
        assert_eq!(m.me.board.as_ref().unwrap().title(), "Shared");
        assert!(!m.me.sync.sessions["board-1"].presence.contains_key(&m.rm));
    }

    #[test]
    fn a_guest_shows_another_guests_presence() {
        let mut m = guest_mesh();
        peer_up(&mut m.me, &m.ed);
        let presence = net::Presence { cursor: Some([10., 20.]), ..Default::default() };
        on_net(&mut m.me, net::In::Presence { board: "board-1".into(), node: m.ed.clone(), presence });
        let cursors = m.me.peer_cursors();
        assert_eq!(cursors.len(), 1);
        assert_eq!(cursors[0].name, "Ed");
    }

    #[test]
    fn local_origins_and_http_relays_only_when_testing_locally() {
        for link in ["http://localhost:8080/b/board-1#t=abc", "http://127.0.0.1/b/board-1", "https://[::1]:5173/b/board-1?x"] {
            assert_eq!(parse_board_link_in(link, true).unwrap().board, "board-1", "{link}");
            assert!(parse_board_link_in(link, false).is_err(), "{link}");
        }
        for link in ["http://evil.com/b/board-1", "http://localhost.evil.com/b/board-1", "http://127.0.0.1:99999x/b/board-1",
            "http://localhost/c/board-1", "http://[::2]/b/board-1"] {
            assert!(parse_board_link_in(link, true).is_err(), "{link}");
        }
        assert_eq!(parse_board_link_in("https://miref.e18.us/b/board-1", false).unwrap().board, "board-1");
        assert!(ticket_relay_allowed("https://relay.example.com/", false));
        assert!(!ticket_relay_allowed("http://127.0.0.1:3340/", false));
        assert!(ticket_relay_allowed("http://127.0.0.1:3340/", true));
        assert!(ticket_relay_allowed("http://localhost:3340/", true));
        assert!(ticket_relay_allowed("http://[::1]:3340/", true));
        for bad in [
            "http://evil.example.com/",
            "http://evil.example.com:3340/",
            "http://127.0.0.1@evil.example.com/",
            "http://localhost.evil.com:3340/",
            "http://192.168.1.5:3340/",
            "http://127.0.0.1:/",
            "http://[::1]evil/",
        ] {
            assert!(!ticket_relay_allowed(bad, true), "must reject non-loopback or malformed http relay {bad}");
        }
    }

    #[test]
    fn visible_wanted_skips_hidden_and_non_current_slideshow_items() {
        let mut core = core(7);
        let h_visible = "11".repeat(32);
        let h_hidden = "22".repeat(32);
        let h_other = "33".repeat(32);
        let mk = |id: &str, hash: &str, hidden: bool| -> ref_editor::Node {
            let mut n: ref_editor::Node = serde_json::from_value(serde_json::json!({
                "id": id, "kind": "image", "x": 0, "y": 0, "width": 100, "height": 100,
                "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "", "fill": "transparent",
                "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 16, "points": [],
                "asset": hash, "url": null, "comment": ""
            })).unwrap();
            n.hidden = hidden;
            n
        };
        core.board_id = Some("board-vis".into());
        core.board = Some(Board::from_items("B", vec![
            mk("i1", &h_visible, false),
            mk("i2", &h_hidden, true),
            mk("i3", &h_other, false),
        ], 1).unwrap());
        core.viewport = [0., 0., 800., 600.];
        core.camera = crate::camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let mut session = Session::default();
        session.want.insert(h_visible.clone());
        session.want.insert(h_hidden.clone());
        session.want.insert(h_other.clone());
        core.sync.sessions.insert("board-vis".into(), session);

        // Hidden item is excluded even though its rect overlaps the viewport.
        assert_eq!(visible_wanted(&core, "board-vis"), vec![h_visible.clone(), h_other.clone()]);

        // During slideshow on i1, overlapping non-current i3 is excluded.
        core.selection = vec!["i1".into()];
        let _ = crate::modes::run(&mut core, crate::action::Action::Slideshow);
        assert!(core.modes.slideshow.is_some());
        assert_eq!(visible_wanted(&core, "board-vis"), vec![h_visible]);
    }

    #[test]
    fn request_blob_wants_an_off_screen_original_first_and_only_on_its_board() {
        let mut core = core(7);
        let (far, near) = ("cd".repeat(32), "ef".repeat(32));
        let mk = |id: &str, hash: &str, x: f64| -> ref_editor::Node {
            serde_json::from_value(serde_json::json!({
                "id": id, "kind": "image", "x": x, "y": 0, "width": 100, "height": 100,
                "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "", "fill": "transparent",
                "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 16, "points": [],
                "asset": hash, "url": null, "comment": ""
            })).unwrap()
        };
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("Shared", vec![mk("far", &far, 90_000.), mk("near", &near, 0.)], 1).unwrap());
        let mut session = Session::default();
        // The shell evicted `far` after it had arrived: the session still lists it as had.
        session.have.insert(far.clone());
        session.want.insert(near.clone());
        core.sync.sessions.insert("board-1".into(), session);
        core.dispatch(crate::Event::Viewport([0., 0., 800., 600.]), &Default::default());

        // Another board, a hash not on this board, or a malformed hash: nothing is asked.
        assert!(core.request_blob("board-2", &far).is_empty());
        assert!(core.request_blob("board-1", &"99".repeat(32)).is_empty());
        assert!(core.request_blob("board-1", "../x").is_empty());

        let fx = core.request_blob("board-1", &far);
        assert!(fx.contains(&Effect::Net(net::Out::WantBlobs { board: "board-1".into(), hashes: vec![far.clone()] })), "{fx:?}");
        let prioritized = fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::PrioritizeBlobs { hashes, .. }) => Some(hashes.clone()),
            _ => None,
        });
        assert_eq!(prioritized, Some(vec![far.clone(), near.clone()]), "off-screen on-demand original goes first");
        let session = &core.sync.sessions["board-1"];
        assert!(!session.have.contains(&far) && session.want.contains(&far));

        // Once it is stored the on-demand entry is gone and the viewport order is back.
        let _ = on_net(&mut core, net::In::BlobReady { board: "board-1".into(), hash: far.clone() });
        assert!(core.sync.sessions["board-1"].on_demand.is_empty());
        assert_eq!(visible_wanted(&core, "board-1"), vec![near]);
    }

    #[test]
    fn camera_moves_reprioritize_on_screen_blobs_and_clear_when_none_are_visible() {
        let mut core = core(7);
        let hash = "ab".repeat(32);
        let image: ref_editor::Node = serde_json::from_value(serde_json::json!({
            "id": "img", "kind": "image", "x": 0, "y": 0, "width": 100, "height": 100,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "", "fill": "transparent",
            "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 16, "points": [],
            "asset": hash, "url": null, "comment": ""
        })).unwrap();
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("Shared", vec![image], 1).unwrap());
        core.sync.sessions.insert("board-1".into(), Session::default());
        core.dispatch(crate::Event::Viewport([0., 0., 800., 600.]), &Default::default());
        let prioritized = |fx: &[Effect]| fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::PrioritizeBlobs { hashes, .. }) => Some(hashes.clone()),
            _ => None,
        });
        let fx = blobs(&mut core, "board-1");
        assert_eq!(prioritized(&fx), Some(vec![hash.clone()]));
        // Same view, same list: nothing to send.
        let fx = core.dispatch(crate::Event::Viewport([0., 0., 800., 600.]), &Default::default());
        assert_eq!(prioritized(&fx), None);
        // Image scrolled off screen: an empty list drops the request.
        core.camera.x = -5000.;
        let fx = core.dispatch(crate::Event::Viewport([0., 0., 801., 600.]), &Default::default());
        assert_eq!(prioritized(&fx), Some(vec![]));
        // Fit brings it back.
        let fx = core.dispatch(crate::Event::Run(crate::action::Action::FitAll), &Default::default());
        assert_eq!(prioritized(&fx), Some(vec![hash]));
    }

    #[test]
    fn link_guest_is_named_in_history_and_toasts() {
        let mut owner = core(7);
        shared(&mut owner, "peer", Role::Viewer);
        access::create_link(&mut owner, "board-1", Role::Viewer, false).unwrap();
        let link = access::record(&owner, "board-1").unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets["board-1"][&link].clone();
        let guest = core(8).device.node_id();
        let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": "Guest B" } });
        access::on_message(&mut owner, "board-1", &guest, &serde_json::to_vec(&join).unwrap()).unwrap();
        assert_eq!(access::person(&owner, "board-1", &guest).as_deref(), Some("Guest B"));
        assert_eq!(access::person_name(&owner, "board-1", &guest).as_deref(), Some("Guest B"));
        assert_eq!(access::person(&owner, "board-1", "stranger"), None);
        // The guest device itself, holding the owner's record, announces its typed name.
        let record = access::record(&owner, "board-1").unwrap();
        assert_eq!(access::identity(&record, &guest).map(|i| i.0).as_deref(), Some("Guest B"));
    }

    #[test]
    fn hello_answers_missing_updates() {
        let mut owner = core(7);
        let peer = crate::access::tests::core(8).device.node_id();
        shared(&mut owner, &peer, Role::Viewer);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let mut remote = Board::from_snapshot(&owner.board.as_ref().unwrap().snapshot().unwrap(), 2).unwrap();
        let version = remote.version();
        owner.board.as_mut().unwrap().commit(Command::Rename { title: "New title".into() }).unwrap();
        let effects = on_net(&mut owner, net::In::DocHello {
            board: "board-1".into(), node: peer.clone(), version,
        });
        let bytes = effects.into_iter().find_map(|e| match e {
            Effect::Net(net::Out::Doc { to: Some(node), bytes, .. }) if node == peer => Some(bytes),
            _ => None,
        }).unwrap();
        remote.import(&bytes).unwrap();
        assert_eq!(remote.title(), "New title");
        assert_eq!(remote.version(), owner.board.as_ref().unwrap().version());
    }

    #[test]
    fn link_open_resets_history() {
        let mut core = core(7);
        let _ = crate::library::create(&mut core, "Board A", "");
        let board_a = core.board_id.clone().unwrap();
        let a_versions = core.store.list(&format!("boards/{board_a}/versions")).len();
        let board_b = "board-b";
        let snapshot = Board::from_items("Board B", vec![], core.seed).unwrap().snapshot().unwrap();
        core.store.write("boards/board-b/doc.loro", &snapshot).unwrap();
        let peer = crate::access::tests::core(8).device.node_id();
        core.access.token = Some("token".into());
        let effects = open_link(&mut core, &make_link(board_b, Some(&peer)));
        assert!(effects.iter().all(|e| !matches!(e, Effect::Error(_))));
        assert_eq!(core.board_id.as_deref(), Some(board_b));
        core.board.as_mut().unwrap().commit(Command::Rename { title: "Saved B".into() }).unwrap();
        core.library.dirty = true;
        let _ = crate::library::save(&mut core);
        let _ = crate::versions::note_saved(&mut core);
        assert!(!crate::versions::list(&core).is_empty());
        assert_eq!(core.store.list(&format!("boards/{board_a}/versions")).len(), a_versions);
    }

    #[test]
    fn blob_ready_announces_have_clears_want_and_reads_legacy_blobs() {
        let mut core = core(7);
        let board_id = "board-blobs";
        let hash_new = "a".repeat(64);
        let hash_legacy = "b".repeat(64);
        let mut item_a = crate::library::item("i1", ref_editor::Kind::Image, 0., 0.);
        item_a.asset = Some(hash_new.clone());
        let mut item_b = crate::library::item("i2", ref_editor::Kind::Image, 100., 0.);
        item_b.asset = Some(hash_legacy.clone());
        core.board_id = Some(board_id.into());
        core.board = Some(Board::from_items("Blobs", vec![item_a, item_b], 1).unwrap());
        core.sync.sessions.insert(board_id.into(), Session::default());
        // Legacy blob at blobs/{hash} is still recognized as present.
        core.store.write(&format!("blobs/{hash_legacy}"), b"legacy-img").unwrap();

        let initial = blobs(&mut core, board_id);
        assert!(initial.contains(&Effect::Net(net::Out::HaveBlobs {
            board: board_id.into(), hashes: vec![hash_legacy.clone()],
        })));
        assert!(initial.contains(&Effect::Net(net::Out::WantBlobs {
            board: board_id.into(), hashes: vec![hash_new.clone()],
        })));
        core.sync.sessions.get_mut(board_id).unwrap().progress.insert(hash_new.clone(), (50, 100));

        // Transport saves received blob to canonical boards/{board}/blobs/{hash} and fires BlobReady.
        core.store.write(&format!("boards/{board_id}/blobs/{hash_new}"), b"new-img").unwrap();
        let ready = on_net(&mut core, net::In::BlobReady {
            board: board_id.into(), hash: hash_new.clone(),
        });
        assert!(ready.contains(&Effect::Net(net::Out::HaveBlobs {
            board: board_id.into(), hashes: vec![hash_new.clone()],
        })));
        assert!(!ready.iter().any(|e| matches!(e, Effect::Net(net::Out::WantBlobs { .. }))));
        let sess = core.sync.sessions.get(board_id).unwrap();
        assert!(sess.want.is_empty());
        assert!(sess.progress.is_empty());
        assert!(sess.have.contains(&hash_new));
        assert!(sess.have.contains(&hash_legacy));
        // Subsequent ticks do not re-request already-received blobs.
        assert!(!blobs(&mut core, board_id).iter().any(|e| matches!(e, Effect::Net(net::Out::WantBlobs { .. }))));
    }

    #[test]
    fn auto_host_uses_stored_access_record_without_google_token() {
        let mut owner = core(7);
        shared(&mut owner, "peer-a", Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        owner.access.token = None;
        owner.auth.user = None;
        set_config(&owner, "board-1", &BoardSyncConfig { lan: true, relay_url: String::new(), ..Default::default() }).unwrap();

        let effects = owner.dispatch(crate::Event::Tick, &Default::default());
        assert!(!effects.iter().any(|e| matches!(e, Effect::Auth(_))));
        assert!(effects.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { board, .. }) if board == "board-1")));
        assert!(owner.sync.sessions.contains_key("board-1"));
    }

    #[test]
    fn failed_sign_in_stops_auto_host_ticks_until_retry() {
        let mut owner = core(7);
        owner.board_id = Some("board-new".into());
        owner.board = Some(board());
        owner.access.token = None;
        set_config(&owner, "board-new", &BoardSyncConfig { lan: true, relay_url: String::new(), ..Default::default() }).unwrap();

        // First tick asks for a token once.
        let first = owner.dispatch(crate::Event::Tick, &Default::default());
        assert!(first.iter().any(|e| matches!(e, Effect::Auth(crate::auth::Out::Token { .. }))));
        // While sign-in is in flight, ticks do not launch another sign-in.
        assert!(!owner.dispatch(crate::Event::Tick, &Default::default())
            .iter().any(|e| matches!(e, Effect::Auth(_))));

        // Offline / cancelled sign-in fails -> stops auto-retry and exposes Retry action.
        let _ = owner.dispatch(crate::Event::Auth(crate::auth::In::Failed("Sign-in cancelled".into())), &Default::default());
        for _ in 0..3 {
            let later = owner.dispatch(crate::Event::Tick, &Default::default());
            assert!(!later.iter().any(|e| matches!(e, Effect::Auth(_))));
        }
        assert!(owner.panel(crate::ui::Panel::Toasts).unwrap().find("toasts:auth-error:retry").is_some());

        // Explicit Retry starts sign-in again once.
        let retried = owner.dispatch(
            crate::Event::Ui(crate::ui::Panel::Toasts, "toasts:auth-error:retry".into(), crate::ui::Value::Click),
            &Default::default(),
        );
        assert!(retried.iter().any(|e| matches!(e, Effect::Auth(crate::auth::Out::Token { .. }))));
    }

    #[test]
    fn loading_pictures_are_counted_while_they_arrive_and_only_then() {
        let (mut guest, clock) = access::tests::core_with_clock(8);
        let hash = |c: char| c.to_string().repeat(64);
        let picture = |id: &str, c: char| {
            let mut item = crate::library::item(id, ref_editor::Kind::Image, 0., 0.);
            item.asset = Some(hash(c));
            item
        };
        // Four files; one is used twice and one is here already.
        let items = vec![picture("a", 'a'), picture("a2", 'a'), picture("b", 'b'), picture("c", 'c'), picture("d", 'd')];
        guest.board_id = Some("board-1".into());
        guest.board = Some(Board::from_items("Shared", items, 1).unwrap());
        let session = Session { want: ['b', 'c', 'd'].map(hash).into(), ..Default::default() };
        guest.sync.sessions.insert("board-1".into(), session);
        assert_eq!(load_progress(&guest), None, "nothing arrives yet");
        let progress = |core: &mut Core, c: char, done: u64| {
            on_net(core, net::In::BlobProgress { board: "board-1".into(), hash: hash(c), done, total: 100 });
        };
        progress(&mut guest, 'b', 50);
        assert_eq!(load_progress(&guest), None, "not for a moment's work");
        clock.set(clock.get() + LOAD_SHOW_MS);
        assert_eq!(load_progress(&guest), Some(LoadProgress { loaded: 1, total: 4, percent: 37 }));
        assert!(tick(&mut guest).contains(&Effect::View), "the line appears");
        let tree = crate::panels::toasts::build(&guest).unwrap();
        assert!(matches!(&tree.find("toasts:loading:count").unwrap().widget, crate::ui::Widget::TextStyled { text, .. } if text == "1/4"));
        assert!(matches!(tree.find("toasts:loading:bar").unwrap().widget, crate::ui::Widget::Progress { percent: Some(37) }));
        // The others leave: the line goes, and comes back with the next piece.
        clock.set(clock.get() + LOAD_QUIET_MS);
        assert_eq!(load_progress(&guest), None);
        progress(&mut guest, 'b', 60);
        clock.set(clock.get() + LOAD_SHOW_MS);
        assert!(load_progress(&guest).is_some());
        // Nobody who has them is here: they are wanted, but not on their way; the board is drawn again when that changes.
        assert!(picture_wanted(&guest, &hash('c')) && !picture_arriving(&guest, &hash('c')));
        tick(&mut guest);
        guest.sync.sessions.get_mut("board-1").unwrap().peers.insert("p".into(), Default::default());
        assert!(picture_arriving(&guest, &hash('c')) && !picture_arriving(&guest, &hash('a')), "a is here already");
        assert!(tick(&mut guest).contains(&Effect::BoardChanged));
        assert!(!tick(&mut guest).contains(&Effect::BoardChanged));
        guest.sync.sessions.get_mut("board-1").unwrap().want.clear();
        assert_eq!(load_progress(&guest), None, "all here");
        assert!(!picture_arriving(&guest, &hash('c')));
    }

    #[test]
    fn a_person_has_one_colour_for_pointer_and_selection_and_is_marked_while_their_page_is_hidden() {
        let mut owner = core(7);
        let node = core(8).device.node_id();
        shared(&mut owner, &node, Role::Editor);
        let mut item = crate::library::item("item-1", ref_editor::Kind::Rectangle, 400., 300.);
        (item.width, item.height) = (200., 120.);
        owner.board_id = Some("board-1".into());
        owner.board = Some(Board::from_items("Shared", vec![item], 1).unwrap());
        owner.dispatch(crate::Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        owner.sync.started = true;
        owner.sync.sessions.insert("board-1".into(), Session::default());
        let default = crate::settings::DEFAULT_USER_COLOR;
        for (chosen, expected) in [
            (default, crate::theme::PEER_COLORS[1]), ("", crate::theme::PEER_COLORS[1]),
            ("#44bb88", crate::theme::parse_hex_rgba("#44bb88").unwrap()),
        ] {
            let user = net::PeerUser { name: "An".into(), color: chosen.into(), ..Default::default() };
            on_net(&mut owner, net::In::PeerUp { board: "board-1".into(), node: node.clone(), user });
            on_net(&mut owner, net::In::Presence { board: "board-1".into(), node: node.clone(), presence: net::Presence {
                cursor: Some([10., 10.]), selection: vec!["item-1".into()], viewport: [0., 0., 800., 600.], ..Default::default()
            }});
            assert_eq!((owner.peer_cursors()[0].color, owner.peer_selections()[0].color), (expected, expected), "{chosen:?}");
        }
        let dot = |core: &Core| crate::panels::topbar::peer_avatars(core)[0].online;
        assert_eq!(dot(&owner), None);
        on_net(&mut owner, net::In::Presence { board: "board-1".into(), node: node.clone(), presence: Default::default() });
        assert!(owner.peer_cursors().is_empty() && owner.peer_selections().is_empty());
        assert_eq!(dot(&owner), Some(false), "still connected, not looking");
    }

    #[test]
    fn presence_transmits_cursor_drag_and_selections_and_follows_peer() {
        let mut owner = core(7);
        let peer_node = core(8).device.node_id();
        shared(&mut owner, &peer_node, Role::Editor);
        let mut item = crate::library::item("item-1", ref_editor::Kind::Rectangle, 400., 300.);
        item.width = 200.;
        item.height = 120.;
        owner.board_id = Some("board-1".into());
        owner.board = Some(Board::from_items("Shared", vec![item], 1).unwrap());
        owner.dispatch(crate::Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        owner.sync.started = true;
        owner.sync.sessions.insert("board-1".into(), Session::default());

        // Pointer move and marquee drag populate local presence immediately and on tick.
        let ptr = crate::gesture::Pointer {
            at: [100., 80.], button: crate::gesture::Button::Left,
            shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None,
                                                                          pressure: None,
        };
        let moved = owner.dispatch(crate::Event::PointerMove(ptr), &Default::default());
        assert!(moved.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Presence { presence, .. })
                if presence.cursor == Some([100., 80.])
        )));
        owner.dispatch(crate::Event::PointerDown(ptr), &Default::default());
        let dragged = owner.dispatch(crate::Event::PointerMove(crate::gesture::Pointer {
            at: [180., 160.], ..ptr
        }), &Default::default());
        assert!(dragged.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Presence { presence, .. })
                if presence.drag_rect == Some([100., 80., 80., 80.])
        )));
        owner.dispatch(crate::Event::PointerUp(crate::gesture::Pointer { at: [180., 160.], ..ptr }), &Default::default());
        assert_eq!(owner.sync.local_drag_rect, None);

        // A hidden page shows neither pointer nor selection to others, and takes both back when it shows again.
        let sent = |fx: Vec<Effect>| fx.into_iter().find_map(|e| match e {
            Effect::Net(net::Out::Presence { presence, .. }) => Some(presence),
            _ => None,
        }).expect("presence goes out at once");
        let selected = std::mem::replace(&mut owner.selection, vec!["item-1".into()]);
        assert!(peer_away(&sent(owner.set_away(true))));
        assert!(owner.set_away(true).is_empty());
        let back = sent(owner.set_away(false));
        assert!(!peer_away(&back) && back.cursor.is_some() && back.selection == ["item-1"]);
        owner.selection = selected;

        // Remote peer connects and announces selection + viewport + cursor.
        on_net(&mut owner, net::In::PeerUp {
            board: "board-1".into(), node: peer_node.clone(), user: net::PeerUser::default(),
        });
        on_net(&mut owner, net::In::Presence {
            board: "board-1".into(),
            node: peer_node.clone(),
            presence: net::Presence {
                cursor: Some([500., 360.]),
                drag_rect: Some([350., 250., 100., 50.]),
                selection: vec!["item-1".into()],
                viewport: [200., 100., 600., 400.],
                live: Vec::new(),
            },
        });
        let sels = owner.peer_selections();
        assert_eq!(sels.len(), 2);
        assert!(sels.iter().any(|s| !s.marquee && (s.rect[0] - 400.).abs() < 1e-6 && (s.rect[2] - 200.).abs() < 1e-6));
        assert!(sels.iter().any(|s| s.marquee && (s.rect[0] - 350.).abs() < 1e-6 && (s.rect[2] - 100.).abs() < 1e-6));

        // Clicking peer avatar jumps camera to peer viewport and enables live follow.
        owner.dispatch(
            crate::Event::Ui(crate::ui::Panel::TopBar, "topbar:peers".into(), crate::ui::Value::Text(peer_node.clone())),
            &Default::default(),
        );
        assert_eq!(owner.sync.following.as_deref(), Some(peer_node.as_str()));
        assert!((owner.camera.zoom - 2.0).abs() < 1e-6);
        let center_screen = owner.camera.to_screen([500., 300.]);
        assert!((center_screen[0] - 600.).abs() < 1e-6 && (center_screen[1] - 400.).abs() < 1e-6);
        assert!(owner.panel(crate::ui::Panel::TopBar).unwrap().find("topbar:following").is_some());

        // Subsequent peer viewport updates move our camera automatically while following.
        on_net(&mut owner, net::In::Presence {
            board: "board-1".into(),
            node: peer_node.clone(),
            presence: net::Presence {
                cursor: Some([900., 700.]),
                drag_rect: None,
                selection: vec![],
                viewport: [600., 500., 1200., 800.],
                live: Vec::new(),
            },
        });
        assert!((owner.camera.zoom - 1.0).abs() < 1e-6);
        assert!((owner.camera.x - (-600.)).abs() < 1e-6);

        // Manual zoom/wheel disengages follow mode.
        owner.dispatch(crate::Event::Wheel(crate::gesture::Wheel {
            at: [600., 400.], dx: 0., dy: -120., ctrl: false, shift: false, alt: false, lines: false, precise: false,
        }), &Default::default());
        assert_eq!(owner.sync.following, None);
    }

    #[test]
    fn relay_url_validates_restarts_transport_and_surfaces_connect_errors() {
        let mut owner = core(7);
        shared(&mut owner, "peer-a", Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(board());
        let _ = host(&mut owner, "board-1");

        // Invalid relay URL is rejected without overwriting saved config.
        let _ = set_relay_url(&mut owner, "board-1", "ftp://bad");
        assert!(config(&owner, "board-1").relay_url.is_empty());
        assert!(!owner.sync.relay_error.is_empty());

        // Valid relay URL saves and restarts transport with the relay URL.
        let effects = set_relay_url(&mut owner, "board-1", "https://relay.example.com");
        assert!(owner.sync.relay_error.is_empty());
        assert_eq!(config(&owner, "board-1").relay_url, "https://relay.example.com");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.example.com"
        )));

        // Transport connect failure clears sessions, suppresses presence ticks, and Retry restarts it.
        let _ = on_net(&mut owner, net::In::Error("Could not connect to relay.".into()));
        assert!(owner.sync.sessions.is_empty());
        let after_err_tick = tick(&mut owner);
        assert!(!after_err_tick.iter().any(|e| matches!(e, Effect::Net(net::Out::Presence { .. }))));
        let retried = retry_connect(&mut owner, "board-1");
        assert!(retried.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.example.com"
        )));
    }

    #[test]
    fn first_time_synced_guest_board_writes_board_json_metadata() {
        let mut owner = core(7);
        let mut guest = core(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        owner.board_id = Some("board-1".into());
        owner.board = Some(Board::from_items("Synced Board", vec![], 1).unwrap());
        crate::access::tests::shared(&mut owner, "peer-other", crate::access::Role::Viewer);
        owner.sync.sessions.insert("board-1".into(), Session::default());

        let tok = crate::access::tests::token(&owner, &guest_node);
        guest.access.token = Some(tok.clone());
        let link = make_link("board-1", Some(&owner_node));
        let _ = open_link(&mut guest, &link);
        let req = serde_json::to_vec(&serde_json::json!({ "request": { "token": tok } })).unwrap();
        crate::access::on_message(&mut owner, "board-1", &guest_node, &req).unwrap();
        let approve_fx = crate::access::approve(&mut owner, "board-1", &guest_node, crate::access::Role::Editor).unwrap();
        let rec_bytes = approve_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        let _ = on_net(&mut guest, net::In::Access {
            board: "board-1".into(), node: owner_node.clone(), bytes: rec_bytes,
        });

        let snap = owner.board.as_ref().unwrap().snapshot().unwrap();
        let fx = on_net(&mut guest, net::In::DocUpdate {
            board: "board-1".into(),
            node: owner_node,
            bytes: snap,
        });
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        let meta_bytes = guest.store.read("boards/board-1/board.json").expect("board.json written");
        let meta: serde_json::Value = serde_json::from_slice(&meta_bytes).unwrap();
        assert_eq!(meta["title"], "Synced Board");
        assert!(meta["updated"].as_u64().unwrap_or(0) > 0);
        let boards = crate::library::list(&guest);
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].title, "Synced Board");
        assert!(boards[0].updated > 0);
    }

    #[test]
    fn guest_keep_waiting_auto_opens_board_when_approved_and_doc_arrives() {
        let mut owner = core(7);
        let mut guest = core(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        owner.board_id = Some("board-1".into());
        owner.board = Some(Board::from_items("Shared Board", vec![], 1).unwrap());
        crate::access::tests::shared(&mut owner, "peer-other", crate::access::Role::Viewer);
        owner.sync.sessions.insert("board-1".into(), Session::default());

        // Guest joins board-1 and clicks "Keep waiting in background".
        let tok = crate::access::tests::token(&owner, &guest_node);
        guest.access.token = Some(tok.clone());
        let link = make_link("board-1", Some(&owner_node));
        let join_fx = open_link(&mut guest, &link);
        assert!(!join_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{join_fx:?}");
        assert_eq!(guest.dialog, Some(crate::ui::Panel::Share));
        assert!(guest.waiting_for_access());

        let wait_fx = crate::panels::share::handle(&mut guest, "share:keep-waiting", crate::ui::Value::Click);
        assert!(wait_fx.contains(&Effect::BoardChanged));
        assert!(guest.board().is_none());
        assert!(guest.dialog.is_none());
        assert!(guest.access.auto_open.contains("board-1"));

        // Guest works on another local board while waiting.
        let _ = crate::library::create(&mut guest, "Other Local Board", "");
        let other_id = guest.board_id().unwrap().to_owned();
        assert_eq!(other_id.is_empty(), false);

        // Owner receives guest request and approves them.
        let req = serde_json::to_vec(&serde_json::json!({ "request": { "token": tok } })).unwrap();
        crate::access::on_message(&mut owner, "board-1", &guest_node, &req).unwrap();
        let approve_fx = crate::access::approve(&mut owner, "board-1", &guest_node, crate::access::Role::Editor).unwrap();
        let rec_bytes = approve_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();

        // Guest receives admission record (doc not yet on disk -> stays in auto_open and refreshes join).
        let admit_fx = on_net(&mut guest, net::In::Access {
            board: "board-1".into(), node: owner_node.clone(), bytes: rec_bytes,
        });
        assert!(admit_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { board, .. }) if board == "board-1")));
        assert!(guest.access.auto_open.contains("board-1"));

        // Owner sends the board snapshot; guest auto-opens board-1.
        let snap = owner.board.as_ref().unwrap().snapshot().unwrap();
        let doc_fx = on_net(&mut guest, net::In::DocUpdate {
            board: "board-1".into(), node: owner_node, bytes: snap,
        });
        assert!(doc_fx.contains(&Effect::BoardChanged));
        assert_eq!(guest.board_id(), Some("board-1"));
        assert_eq!(guest.board().unwrap().title(), "Shared Board");
        assert!(!guest.access.auto_open.contains("board-1"));
    }

    fn encode_relay_ticket(node_hex: &str, relay_url: &str) -> String {
        // Matches postcard::to_stdvec(&EndpointAddr { id, addrs: [TransportAddr::Relay(url)] }).
        let mut bytes: Vec<u8> = (0..64).step_by(2)
            .map(|i| u8::from_str_radix(&node_hex[i..i + 2], 16).unwrap()).collect();
        bytes.push(1); // BTreeSet len = 1
        bytes.push(0); // TransportAddr::Relay variant = 0
        let mut len = relay_url.len();
        loop {
            let mut b = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 { b |= 0x80; }
            bytes.push(b);
            if len == 0 { break; }
        }
        bytes.extend_from_slice(relay_url.as_bytes());
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn internet_setting_enables_relay_fallback_custom_url_and_share_join_flow() {
        let mut owner = core(7);
        let mut guest = core(8);
        for c in [&mut owner, &mut guest] { c.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap(); }
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        owner.board_id = Some("board-net".into());
        owner.board = Some(Board::from_items("Remote Board", vec![], 1).unwrap());
        owner.access.token = Some("owner-tok".into());

        // Default Connection is LAN only -> Start uses relay_url: None.
        let lan_fx = host(&mut owner, "board-net");
        assert!(lan_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Start { relay_url: None, .. }))));

        // Switching Connection to Internet with empty Relay URL uses the n0 map or build override.
        let net_fx = owner.dispatch(
            crate::Event::Set("syncConnection".into(), crate::settings::Value::Text("internet".into())),
            &Default::default(),
        );
        assert!(net_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == DEFAULT_RELAY
        )));

        // Setting a custom Relay URL (including iroh FQDN trailing dot) restarts transport with that URL.
        let custom_fx = owner.dispatch(
            crate::Event::Set("syncRelayUrl".into(), crate::settings::Value::Text("https://relay.e18.us.".into())),
            &Default::default(),
        );
        assert!(custom_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.e18.us."
        )));

        // Invalid Relay URL is rejected without overwriting the saved setting.
        let bad_fx = owner.dispatch(
            crate::Event::Set("syncRelayUrl".into(), crate::settings::Value::Text("ftp://bad".into())),
            &Default::default(),
        );
        assert!(bad_fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!(configured_relay_url(&owner), "https://relay.e18.us.");

        // The link is ready once the transport reports its relay ticket; Copy then copies it.
        owner.dialog = Some(crate::ui::Panel::Share);
        let pending_share = crate::panels::share::build(&owner).unwrap();
        assert!(matches!(
            &pending_share.find("share:status").unwrap().widget,
            crate::ui::Widget::Badge { label, .. } if label == "Connecting…"
        ));
        crate::panels::share::handle(&mut owner, "share:links:role", crate::ui::Value::Text("viewer".into()));
        let ticket = encode_relay_ticket(&owner_node, "https://relay.e18.us./");
        assert_eq!(peer_ticket_relay(&ticket).as_deref(), Some("https://relay.e18.us./"));
        let _ = on_net(&mut owner, net::In::Started { board: "board-net".into(), node: owner_node.clone(), ticket: ticket.clone() });
        let copy_fx = crate::panels::share::handle(&mut owner, "share:copy", crate::ui::Value::Click);
        let copied_link = copy_fx.iter().find_map(|e| match e {
            Effect::Copy(link) => Some(link.clone()),
            _ => None,
        }).expect("invite link copied");
        assert!(copied_link.starts_with(&make_link("board-net", Some(&ticket))), "{copied_link}");

        // Guest (still in default LAN-only global setting) opens the invite link:
        // adopts the https:// relay for this board, pins owner, and starts transport with that relay.
        let tok = crate::access::tests::token(&owner, &guest_node);
        guest.access.token = Some(tok.clone());
        let join_fx = open_link(&mut guest, &copied_link);
        assert!(!internet_mode(&guest), "global setting stays LAN only");
        assert!(join_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.e18.us./"
        )));
        assert!(join_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Join { board, peers, .. }) if board == "board-net" && peers == &vec![ticket.clone()]
        )));

        // Uninvited edits are dropped before owner approval.
        let mut fake = Board::from_items("Hijack", vec![], 9).unwrap();
        fake.commit(Command::Rename { title: "Tampered".into() }).unwrap();
        assert!(on_net(&mut owner, net::In::DocUpdate {
            board: "board-net".into(), node: guest_node.clone(), bytes: fake.snapshot().unwrap(),
        }).is_empty());

        // Owner verifies Google token, approves guest, and both exchange a live doc edit.
        let req = serde_json::to_vec(&serde_json::json!({ "request": { "token": tok } })).unwrap();
        crate::access::on_message(&mut owner, "board-net", &guest_node, &req).unwrap();
        let approve_fx = crate::access::approve(&mut owner, "board-net", &guest_node, crate::access::Role::Editor).unwrap();
        let rec_bytes = approve_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        let _ = on_net(&mut guest, net::In::Access {
            board: "board-net".into(), node: owner_node.clone(), bytes: rec_bytes.clone(),
        });
        // Re-delivering the same access revision is ignored (no re-broadcast amplification).
        let dup_fx = on_net(&mut guest, net::In::Access {
            board: "board-net".into(), node: owner_node.clone(), bytes: rec_bytes,
        });
        assert!(dup_fx.is_empty());

        let snap = owner.board.as_ref().unwrap().snapshot().unwrap();
        let _ = on_net(&mut guest, net::In::DocUpdate { board: "board-net".into(), node: owner_node.clone(), bytes: snap });
        assert_eq!(guest.board().unwrap().title(), "Remote Board");

        // Untrusted http:// relay inside a ticket is not auto-adopted in LAN-only mode, and malformed hex is rejected.
        let mut other = core(9);
        other.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
        other.access.token = Some("t".into());
        let http_ticket = encode_relay_ticket(&owner_node, "http://127.0.0.1:3340/");
        let http_fx = open_link(&mut other, &make_link("board-http", Some(&http_ticket)));
        #[cfg(not(feature = "dev-links"))]
        assert!(!dev_links(), "dev_links must default to false in unit tests");
        let expected = dev_links().then(|| "http://127.0.0.1:3340/".to_owned());
        assert!(http_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Start { relay_url, .. }) if *relay_url == expected)));
        assert!(peer_node(&format!("{owner_node}zzzz")).is_none());

        // Internet mode still dials the inviter through the relay its ticket names.
        let mut roaming = core(10);
        roaming.access.token = Some("t".into());
        roaming.dispatch(crate::Event::Set("syncConnection".into(), crate::settings::Value::Text("internet".into())), &Default::default());
        assert!(internet_mode(&roaming));
        let fx = open_link(&mut roaming, &make_link("board-roam", Some(&ticket)));
        assert!(fx.iter().any(|e| matches!(
            e, Effect::Net(net::Out::Start { relay_url: Some(url), .. }) if url == "https://relay.e18.us./"
        )), "{fx:?}");
    }

    /// K5: the keeper hooks (spec `docs/specs/2026-11-23-board-keeper.md`, plan section K5).
    /// Spec §2.3–§2.4: the comments document, signed ops, and writer-removal endorsement across real peers.
    mod share2 {
        use super::*;
        use crate::comments_doc::{CommentsDoc, BOARD_TARGET};
        use crate::ui::{Panel, Value};

        const B: &str = "board-1";

        fn node(c: &Core) -> String { c.device.node_id() }

        fn record_msg(owner: &Core) -> Vec<u8> {
            serde_json::to_vec(&serde_json::json!({ "record": access::record(owner, B).unwrap() })).unwrap()
        }

        fn signing(c: &mut Core) {
            let hook = op_sign::make_pre_commit_hook(op_sign::Scope::Board, B.into(), None);
            c.board.as_mut().unwrap().set_commit_hook(hook);
        }

        /// The owner (seed 7, board open, comments document) and one admitted link guest per role, all peers up
        /// with `CAP_SHARE2` both ways.
        fn mesh(roles: &[Role]) -> (Core, Vec<Core>) {
            let mut owner = core(7);
            shared(&mut owner, "peer", Role::Viewer);
            owner.board_id = Some(B.into());
            owner.board = Some(board());
            signing(&mut owner);
            let sent = owner.board.as_ref().unwrap().version();
            owner.sync.sessions.insert(B.into(), Session { sent, ..Session::default() });
            owner.comments = Some(CommentsDoc::new_with_device(B, &mut owner.device, 1).unwrap());
            let mut guests: Vec<Core> = Vec::new();
            for (i, role) in roles.iter().enumerate() {
                let (id, _) = access::ensure_role_link(&mut owner, B, *role).unwrap();
                let secret = owner.access.link_secrets[B][&id].clone();
                let g = core(20 + i as u8);
                let join = serde_json::json!({ "linkJoin": { "link": id, "secret": secret, "name": format!("G{i}") } });
                access::on_message(&mut owner, B, &node(&g), &serde_json::to_vec(&join).unwrap()).unwrap();
                guests.push(g);
            }
            let snap = owner.board.as_ref().unwrap().snapshot().unwrap();
            let csnap = owner.comments.as_ref().unwrap().snapshot().unwrap();
            for (i, g) in guests.iter_mut().enumerate() {
                admit(&owner, g, &snap, &csnap, 30 + i as u64);
            }
            for i in 0..guests.len() {
                connect(&mut owner, &mut guests[i]);
                for j in 0..i {
                    let (a, b) = guests.split_at_mut(i);
                    connect(&mut a[j], &mut b[0]);
                }
            }
            (owner, guests)
        }

        fn admit(owner: &Core, g: &mut Core, snap: &[u8], csnap: &[u8], seed: u64) {
            let owner_node = node(owner);
            g.access.token = Some(access::tests::token(owner, &node(g)));
            open_link(g, &make_link(B, Some(&owner_node)));
            on_net(g, net::In::Access { board: B.into(), node: owner_node, bytes: record_msg(owner) });
            g.board_id = Some(B.into());
            g.board = Some(Board::from_snapshot(snap, seed).unwrap());
            signing(g);
            let sent = g.board.as_ref().unwrap().version();
            g.sync.sessions.insert(B.into(), Session { sent, ..Session::default() });
            g.comments = Some(CommentsDoc::from_snapshot(csnap, Some(B), None).unwrap());
        }

        fn connect(a: &mut Core, b: &mut Core) {
            let (na, nb) = (node(a), node(b));
            for (x, y) in [(nb, &mut *a), (na, &mut *b)] {
                peer_up(y, &x);
                on_net(y, net::In::PeerCaps { board: B.into(), node: x, share2: true });
            }
        }

        fn comments_out(fx: &[Effect]) -> Vec<u8> {
            fx.iter().find_map(|e| match e {
                Effect::Net(net::Out::CommentsDoc { to: None, bytes, .. }) => Some(bytes.clone()),
                _ => None,
            }).unwrap_or_else(|| panic!("no comments broadcast: {fx:?}"))
        }

        fn ui(c: &mut Core, id: String, value: Value) -> Vec<Effect> {
            c.dispatch(crate::Event::Ui(Panel::Comments, id, value), &Default::default())
        }

        fn thread(c: &Core) -> crate::comments_doc::Thread {
            c.comments.as_ref().unwrap().effective_thread(BOARD_TARGET, "")
        }

        fn deliver(to: &mut Core, from: &Core, bytes: Vec<u8>) {
            on_net(to, net::In::CommentsUpdate { board: B.into(), node: node(from), bytes });
        }

        #[test]
        fn a_commenter_comments_and_shows_its_cursor_while_its_board_writes_are_dropped() {
            let (mut o, mut gs) = mesh(&[Role::Commenter]);
            let g = &mut gs[0];
            // The owner posts; the commenter replies to it, resolves it, and posts its own comment.
            let fx = ui(&mut o, "comments:text:@board".into(), Value::Text("Owner note".into()));
            deliver(g, &o, comments_out(&fx));
            let id = thread(g).entries[0].id.clone();
            let key = format!("@board:{id}");
            ui(g, format!("comments:reply-draft:{key}"), Value::Text("On it".into()));
            let reply = ui(g, format!("comments:reply-post:{key}"), Value::Click);
            let resolve = ui(g, format!("comments:resolve:{key}"), Value::Click);
            let post = ui(g, "comments:text:@board".into(), Value::Text("Guest note".into()));
            for fx in [reply, resolve, post] {
                deliver(&mut o, g, comments_out(&fx));
            }
            let t = thread(&o);
            assert_eq!(t.entries.len(), 2);
            let owner_entry = t.entries.iter().find(|e| e.id == id).unwrap();
            assert!(owner_entry.resolved && owner_entry.replies[0].text == "On it", "{t:?}");
            assert!(t.entries.iter().any(|e| e.text == "Guest note"));
            // Its cursor reaches the owner; a board change it sends does not.
            let presence = net::Presence { cursor: Some([4.0, 5.0]), ..Default::default() };
            on_net(&mut o, net::In::Presence { board: B.into(), node: node(g), presence });
            assert_eq!(o.sync.sessions[B].presence[&node(g)].cursor, Some([4.0, 5.0]));
            assert!(read_only(g) && can_comment(g));
            let bytes = renamed(g, "By commenter");
            on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(g), bytes });
            assert_eq!(o.board.as_ref().unwrap().title(), "Shared");
        }

        /// A board change committed on `c`'s own board: only the new operations.
        fn edit(c: &mut Core, title: &str) -> Vec<u8> {
            let b = c.board.as_mut().unwrap();
            let v = b.version();
            b.commit(Command::Rename { title: title.into() }).unwrap();
            b.updates_since(&v).unwrap()
        }

        fn no_error(fx: &[Effect]) { assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}"); }

        #[test]
        fn updates_that_overtake_their_history_on_a_mesh_of_three_are_held_until_it_comes() {
            let (mut o, mut gs) = mesh(&[Role::Editor, Role::Editor]);
            let (c, rest) = gs.split_first_mut().unwrap();
            let b = &mut rest[0];
            // C edits; B gets it and edits on top; B's edit reaches the owner before C's.
            let from_c = edit(c, "By C");
            no_error(&on_net(b, net::In::DocUpdate { board: B.into(), node: node(c), bytes: from_c.clone() }));
            let from_b = edit(b, "By B");
            no_error(&on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(b), bytes: from_b }));
            assert_eq!(o.board.as_ref().unwrap().title(), "Shared");
            assert_eq!(o.sync.held_docs[B].len(), 1);
            no_error(&on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(c), bytes: from_c }));
            assert_eq!(o.board.as_ref().unwrap().title(), "By B", "the owner converges with B");
            assert!(!o.sync.held_docs.contains_key(B));
            // The same for comments.
            let from_c = comments_out(&ui(c, "comments:text:@board".into(), Value::Text("C note".into())));
            deliver(b, c, from_c.clone());
            let from_b = comments_out(&ui(b, "comments:text:@board".into(), Value::Text("B note".into())));
            no_error(&on_net(&mut o, net::In::CommentsUpdate { board: B.into(), node: node(b), bytes: from_b }));
            assert!(thread(&o).entries.is_empty());
            deliver(&mut o, c, from_c);
            assert_eq!(thread(&o).entries.len(), 2);
            assert!(!o.sync.held_comments.contains_key(B));
        }

        #[test]
        fn a_commenter_s_live_drag_frames_are_dropped_and_an_editor_s_are_kept() {
            let (mut o, gs) = mesh(&[Role::Commenter, Role::Editor]);
            let r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
            o.board.as_mut().unwrap().commit(Command::Put { items: vec![r1] }).unwrap();
            let live = crate::live::encode(&crate::live::LivePresence {
                preview: Some(crate::live::LivePreview::Move { ids: vec!["r1".into()], delta: [70., 0.], base_first: [100., 100.] }),
                draft: None,
                ink: None,
            });
            for g in &gs {
                let presence = net::Presence { cursor: Some([1.0, 2.0]), live: live.clone(), ..Default::default() };
                on_net(&mut o, net::In::Presence { board: B.into(), node: node(g), presence });
            }
            let session = &o.sync.sessions[B];
            assert_eq!(session.presence[&node(&gs[0])].cursor, Some([1.0, 2.0]), "the commenter's cursor shows");
            assert!(!session.peer_live.contains_key(&node(&gs[0])), "its drag is a board write: dropped");
            assert!(session.peer_live.contains_key(&node(&gs[1])));
        }

        #[test]
        fn comments_nobody_has_count_as_unsent_with_no_peer_online() {
            let (o, mut gs) = mesh(&[Role::Commenter]);
            let g = &mut gs[0];
            let owner = node(&o);
            on_net(g, net::In::PeerDown { board: B.into(), node: owner.clone() });
            on_net(g, net::In::PeerCaps { board: B.into(), node: owner.clone(), share2: true });
            assert!(!g.unsent_changes());
            let fx = ui(g, "comments:text:@board".into(), Value::Text("Offline note".into()));
            assert!(!fx.iter().any(|e| matches!(e, Effect::Net(net::Out::CommentsDoc { .. }))));
            assert!(g.unsent_changes(), "the page warns before closing");
            // The advertised peer confirms the board, so the comment can now go out.
            peer_up(g, &owner);
            comments_out(&comments_changed(g));
            assert!(!g.unsent_changes());
            g.sync.sessions.get_mut(B).unwrap().comments_sent.clear();
            assert!(!g.unsent_changes(), "what a peer was sent is remembered on disk");
        }

        #[test]
        fn losing_the_board_then_the_comment_right_discards_the_unsent_writes_on_the_device() {
            let (mut o, mut gs) = mesh(&[Role::Editor]);
            let ed = &mut gs[0];
            let ed_node = node(ed);
            access::clear_peer_share2(ed, B, &node(&o));
            ui(ed, "comments:text:@board".into(), Value::Text("Offline note".into()));
            edit(ed, "Offline edit");
            let mut demote = |o: &mut Core, ed: &mut Core, role| {
                access::set_guest_role(o, B, &ed_node, role).unwrap();
                on_net(ed, net::In::Access { board: B.into(), node: node(o), bytes: record_msg(o) })
            };
            // Editor -> Commenter: the board edit goes, the comment stays (still allowed).
            let fx = demote(&mut o, ed, Role::Commenter);
            assert!(ed.board.is_none(), "{fx:?}");
            assert_eq!(thread(ed).entries.len(), 1);
            // Commenter -> Viewer: the unsent comment goes too, and the comments are fetched again.
            let fx = demote(&mut o, ed, Role::Viewer);
            assert!(thread(ed).entries.is_empty());
            assert!(!ed.store.exists(&format!("boards/{B}/comments.loro")) || !unsent_comments_any(ed, B));
            assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))), "{fx:?}");
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::CommentsJoin { version, .. }) if version.is_empty())));
        }

        #[test]
        fn a_password_link_says_p_1_and_asks_the_password_before_any_join_request() {
            let (mut o, _) = mesh(&[]);
            let (link, _) = access::ensure_role_link(&mut o, B, Role::Commenter).unwrap();
            access::set_link_password(&mut o, B, &link, Some("hunter2")).unwrap();
            let url = access::guest_link_url(&mut o, B, &link).unwrap();
            assert!(url.contains("&p=1") && !url.contains("hunter2"), "{url}");
            assert!(parse_board_link(&url).unwrap().password_hint);
            let mut g = core(30);
            g.access.token = Some(access::tests::token(&o, &node(&g)));
            open_link(&mut g, &url);
            assert_eq!(g.access.password_required.get(B), Some(&link), "the prompt shows at once");
            assert!(access::peer_seen(&mut g, B, &node(&o)).is_empty(), "no join request with the bare URL secret");
            // The typed password admits over P2P.
            let fx = access::submit_link_password(&mut g, B, "hunter2");
            let ask = fx.iter().find_map(|e| match e {
                Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes.clone()),
                _ => None,
            }).expect("join request");
            let reply = access::on_message(&mut o, B, &node(&g), &ask).unwrap();
            assert!(access::role_of(&access::record(&o, B).unwrap(), &node(&g)) == Some(Role::Commenter), "{reply:?}");
        }

        #[test]
        fn a_signed_out_web_guest_opening_a_link_gets_the_share_panel_to_sign_in() {
            let (o, _) = mesh(&[]);
            // A member's link: the board and the owner's ticket, no guest grant.
            let url = make_link(B, Some(&node(&o)));
            assert!(url.contains("#t="), "{url}");
            let mut g = core(31);
            g.caps = crate::caps::Capabilities::web_editor();
            g.access.token = None;
            let fx = open_link(&mut g, &url);
            assert_eq!((g.dialog, g.access.share_board.as_deref()), (Some(Panel::Share), Some(B)), "{fx:?}");
            assert_eq!(g.access.resume_link.as_deref(), Some(url.as_str()));
            assert!(!fx.iter().any(|e| matches!(e, Effect::Net(_))), "no sign-in popup without a user gesture");
        }

        #[test]
        fn a_writer_losing_access_endorses_board_and_comments_once_not_on_every_later_change() {
            let (mut o, gs) = mesh(&[Role::Editor, Role::Viewer]);
            ui(&mut o, "comments:text:@board".into(), Value::Text("Note".into()));
            let versions = |o: &Core| (o.board.as_ref().unwrap().version(), o.comments.as_ref().unwrap().version());
            let before = versions(&o);
            let now = o.device.now_ms();
            access::set_guest_expiry(&mut o, B, &node(&gs[0]), Some(now - 1)).unwrap();
            let after = versions(&o);
            assert!(after.0 != before.0 && after.1 != before.1, "both documents get an endorsing commit");
            // The editor had already expired: removing the viewer loses no writer.
            access::remove_guest(&mut o, B, &node(&gs[1])).unwrap();
            assert!(versions(&o) == after, "no new endorsement");
        }

        #[test]
        fn a_removed_device_is_no_writer_while_the_keep_record_still_lists_it() {
            let (mut o, gs) = mesh(&[Role::Editor]);
            let key = keep::node_key(&node(&gs[0])).unwrap();
            access::remove_guest(&mut o, B, &node(&gs[0])).unwrap();
            let mut auth = BoardAuthorizer::new(&o, B);
            auth.keep.push((key, true, true)); // the reseal is not acknowledged yet
            assert!(!auth.known_can_write(&key, op_sign::Scope::Board));
            assert!(!auth.known_can_write(&key, op_sign::Scope::Comments));
            let link = [9u8; 32];
            auth.keep.push((link, true, false));
            assert!(auth.known_can_write(&link, op_sign::Scope::Board), "a link key still writes through the keep record");
        }

        /// A test signer that claims a real key but signs with garbage.
        struct Forger(String);
        impl op_sign::OpSigner for Forger {
            fn author_key(&self) -> String { self.0.clone() }
            fn access_rev(&self) -> u64 { 1 }
            fn sign(&self, _: &[u8]) -> String { "00".repeat(64) }
        }

        #[test]
        fn forged_signed_ops_and_cross_author_comment_edits_are_refused_while_unsigned_relays_pass() {
            let (mut o, mut gs) = mesh(&[Role::Editor, Role::Commenter]);
            let (ed, rest) = gs.split_first_mut().unwrap();
            let cm = &mut rest[0];
            // An unsigned board change (an old build) relayed by an editor imports.
            let bytes = renamed(ed, "Unsigned relay");
            on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(ed), bytes });
            assert_eq!(o.board.as_ref().unwrap().title(), "Unsigned relay");
            // A change whose `miref-op:v1:` signature does not verify is refused, even from an editor.
            let mut forged = Board::from_snapshot(&o.board.as_ref().unwrap().snapshot().unwrap(), 41).unwrap();
            let forger: std::sync::Arc<dyn op_sign::OpSigner> = std::sync::Arc::new(Forger(op_sign::encode_hex(&keep::node_key(&node(ed)).unwrap())));
            forged.set_commit_hook(op_sign::make_pre_commit_hook(op_sign::Scope::Board, B.into(), Some(forger)));
            let v = forged.version();
            forged.commit(Command::Rename { title: "Forged".into() }).unwrap();
            let bytes = forged.updates_since(&v).unwrap();
            on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(ed), bytes });
            assert_eq!(o.board.as_ref().unwrap().title(), "Unsigned relay");
            // The commenter rewrites the owner's comment text: refused whole.
            let fx = ui(&mut o, "comments:text:@board".into(), Value::Text("Owner note".into()));
            deliver(cm, &o, comments_out(&fx));
            let mut entry = cm.comments.as_ref().unwrap().thread_raw(BOARD_TARGET).unwrap().entries.into_values().next().unwrap();
            entry.text = "Rewritten".into();
            let before = cm.comments.as_ref().unwrap().version();
            let rev = cm.open_access_rev();
            let c = cm.comments.as_mut().unwrap();
            op_sign::with_device_signing(&mut cm.device, rev, || c.put_entry(BOARD_TARGET, &entry)).unwrap();
            let bytes = cm.comments.as_ref().unwrap().updates_since(&before).unwrap();
            deliver(&mut o, cm, bytes);
            assert_eq!(thread(&o).entries[0].text, "Owner note");
        }

        #[test]
        fn a_writer_edit_survives_its_removal_and_reaches_a_new_joiner_without_the_log() {
            let (mut o, mut gs) = mesh(&[Role::Editor]);
            let ed = &mut gs[0];
            // The editor's signed edit reaches the owner, then the owner removes it at once (rev + 1).
            let v = ed.board.as_ref().unwrap().version();
            let rev = ed.open_access_rev();
            let b = ed.board.as_mut().unwrap();
            op_sign::with_device_signing(&mut ed.device, rev, || b.commit(Command::Rename { title: "By editor".into() })).unwrap();
            let bytes = ed.board.as_ref().unwrap().updates_since(&v).unwrap();
            on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(ed), bytes });
            assert_eq!(o.board.as_ref().unwrap().title(), "By editor");
            let fx = access::remove_guest(&mut o, B, &node(ed)).unwrap();
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { to: None, .. }))), "endorsement goes out: {fx:?}");
            // A viewer joins afterwards: it only ever sees the newest record, and takes the owner's whole board.
            let (id, _) = access::ensure_role_link(&mut o, B, Role::Viewer).unwrap();
            let secret = o.access.link_secrets[B][&id].clone();
            let mut joiner = core(40);
            let join = serde_json::json!({ "linkJoin": { "link": id, "secret": secret, "name": "Late" } });
            access::on_message(&mut o, B, &node(&joiner), &serde_json::to_vec(&join).unwrap()).unwrap();
            admit(&o, &mut joiner, &board().snapshot().unwrap(), &o.comments.as_ref().unwrap().snapshot().unwrap(), 50);
            assert_eq!(access::history(&joiner, B).len(), 1);
            peer_up(&mut joiner, &node(&o));
            let all = o.board.as_ref().unwrap().updates_since(&joiner.board.as_ref().unwrap().version()).unwrap();
            on_net(&mut joiner, net::In::DocUpdate { board: B.into(), node: node(&o), bytes: all });
            assert_eq!(joiner.board.as_ref().unwrap().title(), "By editor");
            // The removed editor's later edit, still claiming its old revision, is refused even relayed by a writer.
            let v = ed.board.as_ref().unwrap().version();
            let b = ed.board.as_mut().unwrap();
            op_sign::with_device_signing(&mut ed.device, rev, || b.commit(Command::Rename { title: "After removal".into() })).unwrap();
            let bytes = ed.board.as_ref().unwrap().updates_since(&v).unwrap();
            on_net(&mut joiner, net::In::DocUpdate { board: B.into(), node: node(&o), bytes });
            assert_eq!(joiner.board.as_ref().unwrap().title(), "By editor");
        }

        #[test]
        fn held_queues_cap_bytes_and_count_request_history_and_clear_on_teardown() {
            let (mut o, mut gs) = mesh(&[Role::Editor, Role::Editor]);
            let (c, rest) = gs.split_first_mut().unwrap();
            let b = &mut rest[0];
            // Create a chain of 4 dependent edits on B built on C's edit so none applies on O until C arrives.
            let from_c = edit(c, "By C");
            no_error(&on_net(b, net::In::DocUpdate { board: B.into(), node: node(c), bytes: from_c }));
            let u1 = edit(b, "B1");
            let u2 = edit(b, "B2");
            let u3 = edit(b, "B3");
            let cap_two = u1.len() + u2.len();
            with_held_caps(256, cap_two, || {
                // Deduplication: same update twice stays count 1, no overflow.
                let fx = on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(b), bytes: u1.clone() });
                assert!(fx.is_empty(), "{fx:?}");
                let fx = on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(b), bytes: u1.clone() });
                assert!(fx.is_empty(), "{fx:?}");
                assert_eq!(o.sync.held_docs[B].len(), 1);
                let fx = on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(b), bytes: u2.clone() });
                assert!(fx.is_empty(), "{fx:?}");
                assert_eq!(o.sync.held_docs[B].len(), 2);
                // Third exceeds byte cap: drops oldest and requests full board history (Join with empty version).
                let fx = on_net(&mut o, net::In::DocUpdate { board: B.into(), node: node(b), bytes: u3.clone() });
                assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Join { version, .. }) if version.is_empty())), "{fx:?}");
                assert!(o.sync.held_docs[B].iter().map(|h| h.bytes.len()).sum::<usize>() <= cap_two);
                assert!(!o.sync.held_docs[B].iter().any(|h| h.bytes == u1), "oldest evicted");
            });

            // Same byte cap + CommentsJoin retry for held_comments.
            let cc = comments_out(&ui(c, "comments:text:@board".into(), Value::Text("C note".into())));
            deliver(b, c, cc);
            let cu1 = comments_out(&ui(b, "comments:text:@board".into(), Value::Text("B c1".into())));
            let cu2 = comments_out(&ui(b, "comments:text:@board".into(), Value::Text("B c2".into())));
            let c_cap = cu1.len();
            with_held_caps(256, c_cap, || {
                let fx = on_net(&mut o, net::In::CommentsUpdate { board: B.into(), node: node(b), bytes: cu1.clone() });
                assert!(!fx.iter().any(|e| matches!(e, Effect::Net(net::Out::CommentsJoin { .. }))), "{fx:?}");
                let fx = on_net(&mut o, net::In::CommentsUpdate { board: B.into(), node: node(b), bytes: cu2.clone() });
                assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::CommentsJoin { version, .. }) if version.is_empty())), "{fx:?}");
                assert_eq!(o.sync.held_comments[B].len(), 1);
            });

            // Teardown: viewer discard clears held_docs (keeps held_comments); leave and library::delete clear all.
            let snap = o.board.as_ref().unwrap().snapshot().unwrap();
            discard_unsent_for_viewer(&mut o, B, false);
            assert!(!o.sync.held_docs.contains_key(B));
            assert!(o.sync.held_comments.contains_key(B));
            o.sync.held_docs.entry(B.into()).or_default().push_back(HeldUpdate { sender: node(b), bytes: u3.clone(), seq: None });
            o.sync.held_kept_comments.entry(B.into()).or_default().push_back(HeldUpdate { sender: node(b), bytes: cu2.clone(), seq: Some(9) });
            leave(&mut o, B);
            assert!(!o.sync.held_docs.contains_key(B) && !o.sync.held_comments.contains_key(B) && !o.sync.held_kept_comments.contains_key(B));

            crate::library::persist_snapshot(&mut o, B, "Shared", &snap).unwrap();
            o.sync.held_docs.entry(B.into()).or_default().push_back(HeldUpdate { sender: node(b), bytes: u3, seq: None });
            o.sync.held_comments.entry(B.into()).or_default().push_back(HeldUpdate { sender: node(b), bytes: cu2.clone(), seq: None });
            o.sync.held_kept_comments.entry(B.into()).or_default().push_back(HeldUpdate { sender: node(b), bytes: cu2, seq: Some(10) });
            let del_fx = crate::library::delete(&mut o, B);
            no_error(&del_fx);
            assert!(!o.sync.held_docs.contains_key(B) && !o.sync.held_comments.contains_key(B) && !o.sync.held_kept_comments.contains_key(B));
        }

        #[test]
        fn incremental_doc_update_before_doc_loro_exists_is_held_and_applied_after_snapshot() {
            let (mut o, mut gs) = mesh(&[Role::Editor, Role::Editor]);
            let (a, rest) = gs.split_first_mut().unwrap();
            let b = &mut rest[0];
            // Demote A to Viewer so A drops doc.loro and waits for a fresh snapshot.
            let a_node = node(a);
            access::set_guest_role(&mut o, B, &a_node, Role::Viewer).unwrap();
            no_error(&on_net(a, net::In::Access { board: B.into(), node: node(&o), bytes: record_msg(&o) }));
            assert!(a.board.is_none() && !a.store.exists(&format!("boards/{B}/doc.loro")));

            // B makes a live signed edit on top of the base snapshot; B's delta reaches A before O's full snapshot.
            let base_snap = o.board.as_ref().unwrap().snapshot().unwrap();
            let rev = b.open_access_rev();
            let v0 = b.board.as_ref().unwrap().version();
            let b_doc = b.board.as_mut().unwrap();
            op_sign::with_device_signing(&mut b.device, rev, || b_doc.commit(Command::Rename { title: "Live from B".into() })).unwrap();
            let u1 = b.board.as_ref().unwrap().updates_since(&v0).unwrap();

            let fx = on_net(a, net::In::DocUpdate { board: B.into(), node: node(b), bytes: u1 });
            no_error(&fx);
            assert!(a.board.is_none(), "board still waits for base snapshot");
            assert_eq!(a.sync.held_docs[B].len(), 1, "incremental update held instead of dropped");

            // A forged initial snapshot fails verify_board instead of opening.
            let mut forged = Board::from_snapshot(&base_snap, 99).unwrap();
            let forger: std::sync::Arc<dyn op_sign::OpSigner> = std::sync::Arc::new(Forger(op_sign::encode_hex(&keep::node_key(&node(b)).unwrap())));
            forged.set_commit_hook(op_sign::make_pre_commit_hook(op_sign::Scope::Board, B.into(), Some(forger)));
            forged.commit(Command::Rename { title: "Forged".into() }).unwrap();
            let bad = on_net(a, net::In::DocUpdate { board: B.into(), node: node(b), bytes: forged.snapshot().unwrap() });
            assert!(bad.iter().any(|e| matches!(e, Effect::Error(_))), "forged initial snapshot must fail verify_board: {bad:?}");
            assert!(a.board.is_none());

            // Now O's full snapshot arrives: A opens the board and replays B's held delta immediately.
            let fx = on_net(a, net::In::DocUpdate { board: B.into(), node: node(&o), bytes: base_snap });
            no_error(&fx);
            assert_eq!(a.board.as_ref().unwrap().title(), "Live from B");
            assert!(!a.sync.held_docs.contains_key(B));
        }

        #[test]
        fn background_comments_update_preserves_unsent_and_comments_hello_verifies_peer_version() {
            let (mut o, mut gs) = mesh(&[Role::Commenter, Role::Viewer]);
            let (c, rest) = gs.split_first_mut().unwrap();
            let v = &mut rest[0];
            // Commenter C writes an offline comment while no share2 peer is online.
            access::clear_peer_share2(c, B, &node(&o));
            access::clear_peer_share2(c, B, &node(v));
            ui(c, "comments:text:@board".into(), Value::Text("Offline on B".into()));
            assert!(unsent_comments_any(c, B));

            // Viewer sends CommentsHello with an inflated counter for C's peer_id: must not silence unsent_comments.
            let local_vv = loro::VersionVector::decode(&c.comments.as_ref().unwrap().version()).unwrap();
            let mut inflated = loro::VersionVector::new();
            for (&pid, &ctr) in local_vv.iter() {
                inflated.insert(pid, ctr + 1000);
            }
            on_net(c, net::In::CommentsHello { board: B.into(), node: node(v), version: inflated.encode() });
            assert!(unsent_comments_any(c, B), "viewer inflated CommentsHello must not mark unsent comments synced");
            // Even an authorized Commenter/Owner sending an inflated counter must not clamp and confirm local unsent ops.
            on_net(c, net::In::CommentsHello { board: B.into(), node: node(&o), version: inflated.encode() });
            assert!(unsent_comments_any(c, B), "inflated CommentsHello from owner must not confirm unsent ops");
            // Viewer sending the exact local version also must not confirm (a Viewer cannot relay CommentsDoc).
            on_net(c, net::In::CommentsHello { board: B.into(), node: node(v), version: local_vv.encode() });
            assert!(unsent_comments_any(c, B), "viewer CommentsHello must never confirm comments");

            // Switch C to another board while B's session stays open; owner's CommentsUpdate arrives on background B.
            c.board_id = Some("other-board".into());
            let from_o = comments_out(&ui(&mut o, "comments:text:@board".into(), Value::Text("Owner note".into())));
            on_net(c, net::In::CommentsUpdate { board: B.into(), node: node(&o), bytes: from_o });
            assert!(unsent_comments_any(c, B), "background CommentsUpdate must not mark C's unsent comment as sent");

            // Switch back to B: unsent_changes is still true and comments_changed broadcasts C's offline comment.
            c.board_id = Some(B.into());
            c.comments = stored_comments(c, B);
            assert!(c.unsent_changes());
            access::set_peer_share2(c, B, &node(&o), true);
            let out = comments_out(&comments_changed(c));
            deliver(&mut o, c, out);
            assert!(thread(&o).entries.iter().any(|e| e.text == "Offline on B"));
            assert!(!c.unsent_changes());
        }

        #[test]
        fn password_kept_link_defers_keep_open_until_password_is_submitted() {
            let (mut o, _) = mesh(&[]);
            o.dispatch(crate::Event::Set("syncConnection".into(), crate::settings::Value::Text("internet".into())), &Default::default());
            let keeper_addr = format!("{}@https://relay.test", core(90).device.node_id());
            keep::set_keeper(&mut o, Some(keeper_addr.clone()));
            let hello = ref_keep::wire::encode(&ref_keep::wire::FromKeeper::Hello {
                v: 1, caps: vec![ref_keep::cap_keep_comments()], limits: ref_keep::wire::Limits::default(),
            }).unwrap();
            on_net(&mut o, net::In::KeeperFrame { board: B.into(), bytes: hello.clone() });
            keep::turn_on(&mut o, B).unwrap();
            let (link, _) = access::ensure_role_link(&mut o, B, Role::Commenter).unwrap();
            access::set_link_password(&mut o, B, &link, Some("hunter2")).unwrap();
            let url = access::guest_link_url(&mut o, B, &link).unwrap();
            assert!(url.contains("&p=1") && url.contains("&k="), "{url}");

            let mut g = core(32);
            g.dispatch(crate::Event::Set("syncConnection".into(), crate::settings::Value::Text("internet".into())), &Default::default());
            keep::set_keeper(&mut g, Some(keeper_addr));
            on_net(&mut g, net::In::KeeperFrame { board: B.into(), bytes: hello });
            let fx = open_link(&mut g, &url);
            assert!(!fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { .. }))), "must not open keeper before password: {fx:?}");
            // Even after KEEP_PROBE_WAIT_MS, tick must not send KeepOpen before password entry.
            let fx_tick = tick(&mut g);
            assert!(!fx_tick.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { .. }))), "{fx_tick:?}");

            // Submitting the password opens the board at the keeper with a proof under the derived link key.
            let fx = access::submit_link_password(&mut g, B, "hunter2");
            assert!(
                fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { proof: Some(_), .. }))),
                "submit_link_password must open keeper with password-derived proof: {fx:?}"
            );
        }

        #[test]
        fn joiner_without_history_ignores_lagging_keep_node_entry_for_removed_device() {
            let (mut o, gs) = mesh(&[Role::Editor]);
            let removed = &gs[0];
            let (link_id, _) = access::ensure_role_link(&mut o, B, Role::Editor).unwrap();
            let link_secret = o.access.link_secrets[B][&link_id].clone();
            let link_key = ref_keep::keys::link_key(B, &link_id, &link_secret).verifying_key().to_bytes();

            // Trust a keep record that lists both `removed` in acl.nodes and the active link in acl.links.
            let keeper_node = keep::node_key(&core(91).device.node_id()).unwrap();
            let founder = keep::node_key(&node(&o)).unwrap();
            let removed_pk = keep::node_key(&node(removed)).unwrap();
            let salt = ref_keep::keys::keep_salt(B);
            let kid = ref_keep::keys::keep_id(&salt, &founder);
            let bck = [7u8; 32];
            let mut joiner = core(42);
            let joiner_pk = keep::node_key(&node(&joiner)).unwrap();
            let acl = ref_keep::record::Acl {
                nodes: vec![
                    ref_keep::record::NodeEntry {
                        key: founder, write: true, comment: true, expires_ms: None,
                        wrap: ref_keep::keys::seal(&founder, &kid, 1, &bck).unwrap(),
                    },
                    ref_keep::record::NodeEntry {
                        key: removed_pk, write: true, comment: true, expires_ms: None,
                        wrap: ref_keep::keys::seal(&removed_pk, &kid, 1, &bck).unwrap(),
                    },
                    ref_keep::record::NodeEntry {
                        key: joiner_pk, write: false, comment: false, expires_ms: None,
                        wrap: ref_keep::keys::seal(&joiner_pk, &kid, 1, &bck).unwrap(),
                    },
                ],
                links: vec![ref_keep::record::LinkEntry {
                    key: link_key, id_hash: ref_keep::keys::link_id_hash(&salt, &link_id),
                    write: true, comment: true, expires_ms: None,
                    wrap: ref_keep::keys::seal(&link_key, &kid, 1, &bck).unwrap(),
                }],
                prev_keys: Vec::new(),
                seal_vv: Vec::new(),
                ..Default::default()
            };
            let head = ref_keep::record::Head {
                v: 1, keep_id: kid, salt, founder, rev: 1, access_rev: 1, epoch: 1, signer: founder,
                signers: vec![founder], owners: vec![founder],
                keeper: ref_keep::record::KeeperAddr { node: keeper_node, relay: "https://relay.test".into() },
                acl_hash: [0; 32], off: false, moved: None, deleted: false,
            };
            let signed_keep = ref_keep::record::sign_with(&head, &acl, |b| {
                ref_keep::decode_hex_exact::<64>(&o.device.sign(b)).map_err(|e| anyhow::anyhow!("{e}"))
            }).unwrap();

            // Owner removes `removed` and admits `joiner` as a Viewer afterwards: `joiner` receives ONLY
            // the post-removal access record (no prior history) plus the lagging keep record that still lists `removed`.
            access::remove_guest(&mut o, B, &node(removed)).unwrap();
            let (vlink, _) = access::ensure_role_link(&mut o, B, Role::Viewer).unwrap();
            let vsecret = o.access.link_secrets[B][&vlink].clone();
            let join_msg = serde_json::json!({ "linkJoin": { "link": vlink, "secret": vsecret, "name": "Joiner" } });
            access::on_message(&mut o, B, &node(&joiner), &serde_json::to_vec(&join_msg).unwrap()).unwrap();
            admit(&o, &mut joiner, &o.board.as_ref().unwrap().snapshot().unwrap(), &o.comments.as_ref().unwrap().snapshot().unwrap(), 42);
            assert_eq!(access::history(&joiner, B).len(), 1, "joiner has only the current post-removal record");
            keep::on_net(&mut joiner, net::In::KeepRecord {
                board: B.into(), node: node(&o), bytes: ref_keep::wire::encode(&signed_keep).unwrap(),
            });
            assert!(keep::is_kept(&joiner, B), "joiner trusts the lagging keep record");

            let auth = BoardAuthorizer::new(&joiner, B);
            let removed_hex = op_sign::encode_hex(&removed_pk);
            let link_hex = op_sign::encode_hex(&link_key);
            assert!(!op_sign::Authorizer::can_write(&auth, &removed_hex, op_sign::Scope::Board), "lagging keep acl.nodes must not authorize removed device");
            assert!(!op_sign::Authorizer::can_write(&auth, &removed_hex, op_sign::Scope::Comments));
            assert!(op_sign::Authorizer::can_write(&auth, &link_hex, op_sign::Scope::Board), "acl.links still authorizes link key");
        }

        #[test]
        fn only_access_record_signer_appends_endorsing_commit_on_writer_removal() {
            let (mut o, mut gs) = mesh(&[Role::Editor, Role::Editor]);
            let (e1, rest) = gs.split_first_mut().unwrap();
            let e2 = &mut rest[0];
            let fx = ui(&mut o, "comments:text:@board".into(), Value::Text("Shared note".into()));
            deliver(e1, &o, comments_out(&fx));
            let versions = |c: &Core| (c.board.as_ref().unwrap().version(), c.comments.as_ref().unwrap().version());
            let o_before = versions(&o);
            let e1_before = versions(e1);

            // Owner (record signer) removes E2 -> Owner appends endorsing commits on both docs.
            access::remove_guest(&mut o, B, &node(e2)).unwrap();
            let o_after = versions(&o);
            assert!(o_after.0 != o_before.0 && o_after.1 != o_before.1, "record signer endorses both docs");

            // Active Editor E1 receives the removal record -> non-signer E1 appends NO duplicate endorsing commits.
            no_error(&on_net(e1, net::In::Access { board: B.into(), node: node(&o), bytes: record_msg(&o) }));
            assert_eq!(versions(e1), e1_before, "non-signer active writer must not append redundant endorsing commits");
        }
    }

    mod keeper {
        use super::*;
        use crate::access::Pending;
        use crate::keep::tests::{appends, head, id, keeper_bound, Dev, Memory, KEEPER};
        use crate::settings::Value;
        use crate::{Event, Store};
        use ed25519_dalek::SigningKey;
        use ref_keep::entry::Entry;
        use ref_keep::record::SignedKeep;
        use ref_keep::wire::{self, FromKeeper};
        use std::{cell::Cell, rc::Rc};

        const B: &str = "board-1";

        fn keeper_addr() -> String { format!("{}@https://relay.test", id(KEEPER)) }

        struct Node { core: Core, clock: Rc<Cell<u64>>, store: Memory }
        impl Node {
            /// A device in Internet mode with a keeper set up.
            fn new(seed: u8) -> Self { Self::with_store(seed, Memory::default()) }
            /// The same device started again on what it saved.
            fn with_store(seed: u8, store: Memory) -> Self {
                let clock = Rc::new(Cell::new(1_000_100_000));
                let mut core = Core::new(Box::new(store.clone()), seed as u64);
                core.set_device(Box::new(Dev { key: SigningKey::from_bytes(&[seed; 32]), clock: clock.clone() }));
                core.access.client_id = "app".into();
                core.settings.set("syncConnection", Value::Text("internet".into())).unwrap();
                keep::set_keeper(&mut core, Some(keeper_addr()));
                keep::hello_came(&mut core);
                Node { core, clock, store }
            }
            fn id(&self) -> String { self.core.device.node_id() }
            fn set(&mut self, key: &str, value: &str) -> Vec<Effect> {
                self.core.dispatch(Event::Set(key.into(), Value::Text(value.into())), &Default::default())
            }
            /// `sync::tick` every 500 ms for `ms`; every effect.
            fn ticks(&mut self, ms: u64) -> Vec<Effect> {
                let mut fx = Vec::new();
                for _ in 0..ms / 500 {
                    self.clock.set(self.clock.get() + 500);
                    fx.extend(tick(&mut self.core));
                }
                fx
            }
            fn frame(&mut self, msg: FromKeeper) -> Vec<Effect> {
                on_net(&mut self.core, net::In::KeeperFrame { board: B.into(), bytes: wire::encode(&msg).unwrap() })
            }
            fn edit(&mut self, title: &str) {
                self.core.board.as_mut().unwrap().commit(Command::Rename { title: title.into() }).unwrap();
            }
            fn title(&self) -> String { self.core.board.as_ref().unwrap().title().to_owned() }
            /// Take the access record of `from` the way a device being admitted does.
            fn admit(&mut self, from: &Node) {
                self.core.access.pending.insert(B.into(), Pending { owner: from.id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None });
                let msg = serde_json::to_vec(&serde_json::json!({ "record": access::record(&from.core, B).unwrap() })).unwrap();
                access::on_message(&mut self.core, B, &from.id(), &msg).unwrap();
            }
        }

        fn puts(fx: &[Effect]) -> Vec<(u32, SignedKeep, Option<Entry>)> {
            crate::keep::tests::puts(fx).into_iter().map(|(tag, _, rec, snap)| (tag, rec, snap)).collect()
        }
        fn opens(fx: &[Effect]) -> Vec<[u8; 16]> {
            crate::keep::tests::opens(fx).into_iter().map(|(keep, _, _)| keep).collect()
        }
        fn any_keep(fx: &[Effect]) -> bool {
            keeper_bound(fx) || fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { .. } | net::Out::KeepRecord { .. })))
        }
        fn kstate(head: u64) -> wire::State {
            wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: head, log_bytes: 0, blob_bytes: 0 }
        }

        /// Owner (seed 7) hosting board-1 with "Ana Nguyen" (seed 8) as an editor.
        fn owner() -> Node {
            let mut o = Node::new(7);
            o.core.board_id = Some(B.into());
            o.core.board = Some(board());
            access::fixture_owner(&mut o.core, B, &[("Ana Nguyen", id(8))]).unwrap();
            host(&mut o.core, B);
            o
        }

        /// Turn keeping on and let the keeper accept it with `head_seq`: record 1 and its snapshot entry.
        fn keep_on(o: &mut Node, head_seq: u64) -> (SignedKeep, Entry) {
            let fx = keep::turn_on(&mut o.core, B).unwrap();
            let (tag, rec, snap) = puts(&fx).remove(0);
            o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(head_seq) });
            assert!(keep::is_kept(&o.core, B));
            (rec, snap.unwrap())
        }

        fn create_link(o: &mut Node, role: access::Role) -> (String, Vec<Effect>) {
            let fx = access::create_link(&mut o.core, B, role, false).unwrap();
            let link = access::record(&o.core, B).unwrap().body.links.last().unwrap().id.clone();
            (link, fx)
        }

        /// A first-time guest (seed 9) of a link of a kept board, its link opened, nobody answering.
        struct Guest { o: Node, g: Node, rec: SignedKeep, snap: Entry, link: String, joined: Vec<Effect> }

        fn link_guest(role: access::Role) -> Guest {
            let mut o = owner();
            let (link, _) = create_link(&mut o, role);
            let (rec, snap) = keep_on(&mut o, 1);
            let url = access::guest_link_url(&mut o.core, B, &link).unwrap();
            let mut g = Node::new(9);
            let joined = open_link_in(&mut g.core, &url, false);
            Guest { o, g, rec, snap, link, joined }
        }

        impl Guest {
            /// The open at the keeper (with the link), then the keeper's record and the kept snapshot.
            fn load(&mut self) -> Vec<Effect> {
                assert_eq!(opens(&self.joined), vec![head(&self.rec).keep_id]);
                let keep = head(&self.rec).keep_id;
                let mut fx = self.g.frame(FromKeeper::Opened { keep, record: self.rec.clone(), state: kstate(1) });
                fx.extend(self.g.frame(FromKeeper::Entry { keep, seq: 1, entry: self.snap.clone() }));
                fx
            }

            /// The guest joins through its link at the owner: the owner's record that admits it, as sent to it.
            fn inviter_record(&mut self) -> Vec<u8> {
                let secret = self.o.core.access.link_secrets[B][&self.link].clone();
                let join = serde_json::json!({ "linkJoin": { "link": self.link, "secret": secret, "name": "Gina" } });
                let fx = access::on_message(&mut self.o.core, B, &self.g.id(), &serde_json::to_vec(&join).unwrap()).unwrap();
                fx.iter().find_map(|e| match e {
                    Effect::Net(net::Out::Access { node, bytes, .. }) if *node == self.g.id() => Some(bytes.clone()),
                    _ => None,
                }).unwrap()
            }
        }

        /// An editor device (seed 8) with the access record and the keep record, editing its copy of the board.
        fn editor_entry(o: &Node, rec: &SignedKeep, title: &str) -> Entry {
            let mut e = Node::new(8);
            e.admit(o);
            on_net(&mut e.core, net::In::KeepRecord { board: B.into(), node: o.id(), bytes: wire::encode(rec).unwrap() });
            assert!(keep::is_kept(&e.core, B));
            let snap = o.core.board.as_ref().unwrap().snapshot().unwrap();
            e.core.board_id = Some(B.into());
            e.core.board = Some(Board::from_snapshot(&snap, 8).unwrap());
            e.edit(title);
            appends(&flush(&mut e.core)).remove(0).1
        }

        // 1
        #[test]
        fn a_link_of_a_kept_board_carries_the_keep_id() {
            let mut o = owner();
            let (rec, _) = keep_on(&mut o, 1);
            let (_, fx) = create_link(&mut o, access::Role::Editor);
            let url = fx.iter().find_map(|e| match e { Effect::Copy(u) => Some(u.clone()), _ => None }).unwrap();
            let keep = head(&rec).keep_id;
            assert!(url.ends_with(&format!("&k={}", ref_keep::encode_hex(&keep))), "{url}");
            assert_eq!(parse_board_link(&url).unwrap().keep, Some(keep));
            let plain = parse_board_link("https://miref.e18.us/b/board-1#t=abc&l=l1&s=s1").unwrap();
            assert_eq!((plain.keep, plain.grant), (None, Some(("l1".into(), "s1".into()))));
            let old = parse_board_link("miref://board/board-1?peer=abc").unwrap();
            assert_eq!(old, BoardLink { board: B.into(), peer: Some("abc".into()), grant: None, keep: None, keeper: None, password_hint: false });
        }

        // 2
        #[test]
        fn a_link_with_k_opens_the_keeper_at_once_and_one_without_k_probes_after_a_second() {
            let mut t = link_guest(access::Role::Editor);
            let keep = head(&t.rec).keep_id;
            // `k=` says the board is kept: no wait for the ticket peer (plan Q2: open within 3 s).
            assert_eq!(opens(&t.joined), vec![keep]);
            assert!(opens(&t.g.ticks(10_000)).is_empty());
            // The keeper does not know it: nothing more in this session, also after the link is opened again.
            t.g.frame(FromKeeper::Refused { keep, why: wire::REASON_NOT_KEPT });
            let url = access::guest_link_url(&mut t.o.core, B, &t.link).unwrap();
            assert!(opens(&open_link_in(&mut t.g.core, &url, false)).is_empty());
            assert!(opens(&t.g.ticks(10_000)).is_empty());
            // Without `k=`: the id comes from the ticket node.
            let mut g = Node::new(10);
            assert!(opens(&open_link_in(&mut g.core, url.split("&k=").next().unwrap(), false)).is_empty());
            assert!(opens(&g.ticks(500)).is_empty());
            let salt = ref_keep::keys::keep_salt(B);
            let from_ticket = ref_keep::keys::keep_id(&salt, &ref_keep::decode_hex_exact::<32>(&t.o.id()).unwrap());
            assert_eq!(opens(&g.ticks(500)), vec![from_ticket]);
        }

        // 3
        #[test]
        fn a_first_time_edit_link_guest_opens_the_kept_copy() {
            let mut t = link_guest(access::Role::Editor);
            // Before the snapshot: today's waiting state.
            assert!(!t.g.core.board_visible());
            assert_eq!(t.g.core.dialog, Some(crate::ui::Panel::Share));
            assert!(access::waiting_text(&t.g.core, B).is_some());
            assert!(read_only(&t.g.core));
            let fx = t.load();
            assert!(fx.iter().any(|e| matches!(e, Effect::BoardChanged)), "{fx:?}");
            assert!(t.g.core.board_visible());
            assert_eq!(t.g.core.dialog, None);
            assert_eq!(access::waiting_text(&t.g.core, B), None);
            assert!(t.g.core.access.pending.contains_key(B));
            assert!(!read_only(&t.g.core));
            t.g.edit("By guest");
            assert_eq!(appends(&flush(&mut t.g.core)).len(), 1);
        }

        // 3 (view link)
        #[test]
        fn a_first_time_view_link_guest_is_read_only() {
            let mut t = link_guest(access::Role::Viewer);
            t.load();
            assert!(t.g.core.board_visible());
            assert!(read_only(&t.g.core));
        }

        // 3b: a first-time Commenter link guest on a kept board reports unsent comments until the keeper acks them,
        // and both link-key and returning-Google guest entries/replies verify on a second core.
        #[test]
        fn a_first_time_comment_link_guest_reports_unsent_comments_until_keeper_acks() {
            let mut t = link_guest(access::Role::Commenter);
            let keep = head(&t.rec).keep_id;
            let hello = FromKeeper::Hello {
                v: 1,
                caps: vec![ref_keep::cap_keep_comments()],
                limits: wire::Limits::default(),
            };
            t.o.frame(hello.clone());
            t.g.frame(hello);
            t.load();
            assert!(t.g.core.access.pending.contains_key(B));
            assert!(access::record(&t.g.core, B).is_none());
            assert!(read_only(&t.g.core) && can_comment(&t.g.core));
            assert!(!unsent_changes(&t.g.core));

            // 1. Un-admitted first-time link guest posts an entry and a reply under its link key.
            let fx = t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    "comments:text:@board".into(),
                    crate::ui::Value::Text("Guest comment before admission".into()),
                ),
                &Default::default(),
            );
            let mut sent = appends(&fx);
            assert_eq!(sent.len(), 1, "guest comment is appended to keeper: {fx:?}");
            assert!(unsent_changes(&t.g.core), "unacked guest comment counts as unsent before signed access arrives");
            assert!(status_note(&t.g.core).is_some());

            let (tag, entry_frame) = sent.remove(0);
            t.g.frame(FromKeeper::Ack { tag, seq: 2, state: kstate(2) });
            assert!(!unsent_changes(&t.g.core), "keeper ack clears unsent_comments for the link guest");
            assert!(status_note(&t.g.core).is_none());

            let entry_id = crate::panels::comments::effective_thread(&t.g.core, "@board")
                .expect("guest entry").entries[0].id.clone();
            t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    format!("comments:reply-draft:@board:{entry_id}"),
                    crate::ui::Value::Text("Link guest reply".into()),
                ),
                &Default::default(),
            );
            let reply_fx = t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    format!("comments:reply-post:@board:{entry_id}"),
                    crate::ui::Value::Click,
                ),
                &Default::default(),
            );
            let (rtag, reply_frame) = appends(&reply_fx).remove(0);
            t.g.frame(FromKeeper::Ack { tag: rtag, seq: 3, state: kstate(3) });

            // 2. Returning Google user on the same Comment link (still un-admitted, then admitted as Guest).
            t.g.core.auth.user = Some(crate::auth::User {
                sub: "returning-google-sub".into(),
                email: "gina@example.com".into(),
                name: "Gina".into(),
                picture: String::new(),
            });
            let g_fx = t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    "comments:text:@board".into(),
                    crate::ui::Value::Text("Signed-in link guest comment".into()),
                ),
                &Default::default(),
            );
            let (gtag, g_frame) = appends(&g_fx).remove(0);
            t.g.frame(FromKeeper::Ack { tag: gtag, seq: 4, state: kstate(4) });

            // Deliver all three keeper entries to the owner's core and verify import succeeds.
            t.o.frame(FromKeeper::Entry { keep, seq: 2, entry: entry_frame });
            t.o.frame(FromKeeper::Entry { keep, seq: 3, entry: reply_frame });
            t.o.frame(FromKeeper::Entry { keep, seq: 4, entry: g_frame });
            let owner_thread = crate::panels::comments::effective_thread(&t.o.core, "@board")
                .expect("owner imported link-guest comments");
            assert_eq!(owner_thread.entries.len(), 2);
            assert_eq!(owner_thread.entries[0].text, "Guest comment before admission");
            assert_eq!(owner_thread.entries[0].replies.len(), 1);
            assert_eq!(owner_thread.entries[0].replies[0].text, "Link guest reply");
            assert_eq!(owner_thread.entries[1].text, "Signed-in link guest comment");
            assert!(owner_thread.entries[1].author_id.starts_with("node:"));

            // 3. After admission into SignedAccess.guests, the signed-in Google user still authors under node:<device>.
            on_net(&mut t.o.core, net::In::PeerCaps { board: B.into(), node: t.g.id(), share2: true });
            let record_bytes = t.inviter_record();
            on_net(&mut t.g.core, net::In::Access { board: B.into(), node: t.o.id(), bytes: record_bytes });
            let before_vv = t.g.core.comments.as_ref().unwrap().version();
            t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    "comments:text:@board".into(),
                    crate::ui::Value::Text("Admitted Google guest entry".into()),
                ),
                &Default::default(),
            );
            let admitted_id = crate::panels::comments::effective_thread(&t.g.core, "@board")
                .unwrap().entries.last().unwrap().id.clone();
            t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    format!("comments:reply-draft:@board:{admitted_id}"),
                    crate::ui::Value::Text("Admitted Google guest reply".into()),
                ),
                &Default::default(),
            );
            t.g.core.dispatch(
                Event::Ui(
                    crate::ui::Panel::Comments,
                    format!("comments:reply-post:@board:{admitted_id}"),
                    crate::ui::Value::Click,
                ),
                &Default::default(),
            );
            let delta = t.g.core.comments.as_ref().unwrap().updates_since(&before_vv).unwrap();
            on_net(&mut t.o.core, net::In::CommentsUpdate { board: B.into(), node: t.g.id(), bytes: delta });
            let owner_thread = crate::panels::comments::effective_thread(&t.o.core, "@board").unwrap();
            assert_eq!(owner_thread.entries.len(), 3);
            assert_eq!(owner_thread.entries[2].text, "Admitted Google guest entry");
            assert_eq!(owner_thread.entries[2].author_id, format!("node:{}", t.g.id()));
            assert_eq!(owner_thread.entries[2].replies.len(), 1);
            assert_eq!(owner_thread.entries[2].replies[0].text, "Admitted Google guest reply");
            assert_eq!(owner_thread.entries[2].replies[0].author_id, format!("node:{}", t.g.id()));
        }

        // 4b (K8 bug 3): a guest that only reached the board through the keeper is reopened without its link.
        #[test]
        fn a_reopened_keeper_link_guest_stays_a_guest() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            let snap = t.g.core.board.as_ref().unwrap().snapshot().unwrap();
            let reopen = |store: Memory, signed_in: bool| {
                let mut g = Node::with_store(9, store);
                g.core.board_id = Some(B.into());
                g.core.board = Some(Board::from_snapshot(&snap, 9).unwrap());
                if signed_in {
                    g.core.auth.user = Some(crate::auth::User { email: "gina@example.com".into(), name: "Gina".into(), ..Default::default() });
                    g.core.access.token = Some("token".into());
                }
                let fx = host(&mut g.core, B);
                (g, fx)
            };
            let (g, fx) = reopen(t.g.store.clone(), true);
            assert!(access::record(&g.core, B).is_none(), "it made itself owner");
            assert!(g.core.access.pending.get(B).is_some_and(|p| p.grant.is_some()), "it waits as a link guest");
            let proof = fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { proof: Some(_), .. })));
            assert!(proof, "it opens the keeper with the link: {fx:?}");
            assert!(g.core.board_visible() && !read_only(&g.core));

            // Keeper state but no saved link (say from an older build): still no record of its own.
            let store = t.g.store.clone();
            store.0.borrow_mut().retain(|n, _| !n.ends_with(".join"));
            let (g, _) = reopen(store, true);
            assert!(access::record(&g.core, B).is_none(), "it made itself owner");

            // Admitted: the saved link is gone.
            let bytes = t.inviter_record();
            on_net(&mut t.g.core, net::In::Access { board: B.into(), node: t.o.id(), bytes });
            assert!(!t.g.store.0.borrow().keys().any(|n| n.ends_with(".join")));
        }

        // 4c: the web page opens `/b/<board>` with no link in the address; the saved guest link is used.
        #[test]
        fn a_keeper_link_guest_opened_without_its_link_uses_the_saved_link() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            let mut g = Node::with_store(9, t.g.store.clone());
            let fx = open_link_in(&mut g.core, "https://miref.e18.us/b/board-1", false);
            assert!(g.core.access.resume_link.is_none(), "no sign-in asked: {fx:?}");
            assert!(g.core.access.pending.get(B).is_some_and(|p| p.grant.is_some()), "it waits as a link guest");
            assert!(access::record(&g.core, B).is_none());
            assert!(g.core.board_visible() && !read_only(&g.core));
        }

        // 4
        #[test]
        fn the_inviters_record_then_makes_the_guest_a_normal_guest() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            let bytes = t.inviter_record();
            let version = t.g.core.board.as_ref().unwrap().version();
            let fx = on_net(&mut t.g.core, net::In::Access { board: B.into(), node: t.o.id(), bytes });
            assert!(!t.g.core.access.pending.contains_key(B));
            assert_eq!(access::role_of(&access::record(&t.g.core, B).unwrap(), &t.g.id()), Some(access::Role::Editor));
            assert!(t.g.core.board_visible() && !read_only(&t.g.core));
            // Nothing is downloaded again: the board stays, and it joins with the version it has.
            assert_eq!(t.g.core.board.as_ref().unwrap().version(), version);
            assert!(fx.iter().all(|e| !matches!(e, Effect::Net(net::Out::Join { version, .. }) if version.is_empty())), "{fx:?}");
        }

        // 5
        #[test]
        fn removing_reseals_after_the_catch_up_and_admitting_keeps_the_epoch() {
            let mut o = owner();
            let (rec, snap) = keep_on(&mut o, 3);
            // Admitting someone: a Put in the same epoch.
            let (_, fx) = create_link(&mut o, access::Role::Editor);
            let (tag, next, _) = puts(&fx).remove(0);
            assert_eq!(head(&next).epoch, 1);
            o.frame(FromKeeper::Ack { tag, seq: 1, state: kstate(3) });
            // Removing Ana: re-seal waits until this device has the keeper's log (head 3, seen 1).
            let fx = access::remove(&mut o.core, B, "ana@example.com").unwrap();
            assert!(puts(&fx).is_empty());
            assert_eq!(keep::status(&o.core, B), keep::KeepStatus::Pending);
            let keep = head(&rec).keep_id;
            let fx = o.frame(FromKeeper::Entry { keep, seq: 3, entry: snap });
            let (_, resealed, _) = puts(&fx).remove(0);
            assert_eq!(head(&resealed).epoch, 2);
        }

        // 6
        #[test]
        fn a_keeper_ack_with_no_peer_clears_the_status_note() {
            let mut o = owner();
            keep_on(&mut o, 1);
            o.edit("Edited");
            assert!(unsent_changes(&o.core) && status_note(&o.core).is_some());
            let (tag, _) = appends(&o.ticks(1_000)).remove(0);
            let fx = o.frame(FromKeeper::Ack { tag, seq: 2, state: kstate(2) });
            assert!(!unsent_changes(&o.core));
            assert_eq!(status_note(&o.core), None);
            assert!(fx.contains(&Effect::View), "{fx:?}");
        }

        // 7
        #[test]
        fn a_kept_update_for_a_closed_board_without_a_session_is_saved() {
            let mut o = owner();
            let (rec, _) = keep_on(&mut o, 1);
            let entry = editor_entry(&o, &rec, "From Ana");
            let snap = o.core.board.as_ref().unwrap().snapshot().unwrap();
            crate::library::persist_snapshot(&o.core, B, "Shared", &snap).unwrap();
            o.core.board = None;
            o.core.board_id = None;
            o.core.sync.sessions.clear();
            o.frame(FromKeeper::Entry { keep: head(&rec).keep_id, seq: 2, entry });
            let saved = o.core.store.read(&format!("boards/{B}/doc.loro")).unwrap();
            assert_eq!(Board::from_snapshot(&saved, 1).unwrap().title(), "From Ana");
        }

        // 13
        #[test]
        fn a_kept_update_for_the_open_board_without_a_session_is_imported() {
            let mut o = owner();
            let (rec, _) = keep_on(&mut o, 1);
            let entry = editor_entry(&o, &rec, "From Ana");
            o.core.sync.sessions.clear();
            o.frame(FromKeeper::Entry { keep: head(&rec).keep_id, seq: 2, entry });
            assert_eq!(o.title(), "From Ana");
        }

        // 8
        #[test]
        fn a_board_that_is_not_kept_never_talks_to_the_keeper() {
            let mut o = owner();
            let fx = on_net(&mut o.core, net::In::PeerUp { board: B.into(), node: id(8), user: net::PeerUser::default() });
            let mut all = fx;
            o.edit("Edited");
            all.extend(o.ticks(10_000));
            all.extend(flush(&mut o.core));
            assert!(!any_keep(&all), "{all:?}");
        }

        // 10
        #[test]
        fn an_entry_by_a_viewer_is_not_imported_even_when_the_keep_record_says_write() {
            let mut o = owner();
            let (rec, _) = keep_on(&mut o, 1);
            let entry = editor_entry(&o, &rec, "From Ana");
            // Ana becomes a viewer; the keep record still lists her as a writer until the re-seal is acked.
            access::set_role(&mut o.core, B, "ana@example.com", access::Role::Viewer).unwrap();
            o.frame(FromKeeper::Entry { keep: head(&rec).keep_id, seq: 2, entry });
            assert_eq!(o.title(), "Shared");
        }

        // 11
        #[test]
        fn an_expired_edit_link_entry_is_imported_and_the_owner_reseals_without_the_link() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            t.g.edit("By guest");
            let (_, entry) = appends(&flush(&mut t.g.core)).remove(0);
            t.o.clock.set(t.o.clock.get() + 8 * 24 * 3_600_000);
            t.o.frame(FromKeeper::Entry { keep: head(&t.rec).keep_id, seq: 2, entry });
            assert_eq!(t.o.title(), "By guest");
            let fx = t.o.ticks(500);
            let (_, resealed, _) = puts(&fx).remove(0);
            let (h, acl) = ref_keep::record::verify(&resealed).unwrap();
            assert_eq!((h.epoch, acl.links.len()), (2, 0));
        }

        // 12
        #[test]
        fn records_from_a_third_device_or_from_the_keeper_never_reach_the_access_store() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            let third = id(12);
            let forged = access::tests::forged_owner_record(12, &t.o.id());
            let msg = serde_json::to_vec(&serde_json::json!({ "record": forged })).unwrap();
            let fx = on_net(&mut t.g.core, net::In::Access { board: B.into(), node: third.clone(), bytes: msg });
            assert!(fx.iter().all(|e| !matches!(e, Effect::Net(net::Out::Access { node, .. }) if *node == third)), "{fx:?}");
            let json = serde_json::to_vec(&forged).unwrap();
            on_net(&mut t.g.core, net::In::KeepRecord { board: B.into(), node: third.clone(), bytes: json.clone() });
            on_net(&mut t.g.core, net::In::KeeperFrame { board: B.into(), bytes: json });
            assert!(access::record(&t.g.core, B).is_none());
            assert!(t.g.core.access.pending.contains_key(B));
            assert!(!authorized(&t.g.core, B, &third));
            // The inviter's own record is accepted as today.
            let bytes = t.inviter_record();
            on_net(&mut t.g.core, net::In::Access { board: B.into(), node: t.o.id(), bytes });
            assert!(!t.g.core.access.pending.contains_key(B));
        }

        // 14
        #[test]
        fn flush_sends_an_unsent_edit_of_a_kept_board_at_once() {
            let mut o = owner();
            keep_on(&mut o, 1);
            o.edit("Edited");
            assert_eq!(appends(&flush(&mut o.core)).len(), 1);
        }

        // keeper-perf: the shells' send-now path (`Core::send_pending`) reaches the keeper too, not only the tick.
        #[test]
        fn send_pending_sends_an_edit_of_a_kept_board_to_the_keeper() {
            let mut o = owner();
            keep_on(&mut o, 1);
            o.edit("Edited");
            assert_eq!(appends(&o.core.send_pending()).len(), 1);
        }

        // 15
        #[test]
        fn lan_only_never_reaches_the_keeper() {
            let mut o = owner();
            keep_on(&mut o, 1);
            let url = {
                let (link, _) = create_link(&mut o, access::Role::Editor);
                access::guest_link_url(&mut o.core, B, &link).unwrap()
            };
            let fx = o.set("syncConnection", "lan");
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { .. }))), "{fx:?}");
            let mut all = host(&mut o.core, B);
            o.edit("Edited");
            all.extend(o.ticks(10_000));
            all.extend(flush(&mut o.core));
            let mut g = Node::new(9);
            g.set("syncConnection", "lan");
            all.extend(open_link_in(&mut g.core, &url, false));
            all.extend(g.ticks(10_000));
            all.extend(flush(&mut g.core));
            assert!(!keeper_bound(&all), "{all:?}");
            assert!(g.core.sync.keep_probed.is_empty());
            assert_eq!(opens(&o.set("syncConnection", "internet")).len(), 1);
            let fx = o.set("syncConnection", "lan");
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { .. }))), "{fx:?}");
        }

        // 16
        #[test]
        fn a_keeper_in_a_link_is_read_only_for_dev_links() {
            let o = Node::new(7);
            let link = format!("https://miref.e18.us/b/board-1#t={}&l=l1&s=s1&keeper={}", o.id(), keeper_addr());
            assert_eq!(parse_board_link_in(&link, true).unwrap().keeper, Some(keeper_addr()));
            assert_eq!(parse_board_link_in(&link, false).unwrap().keeper, None);
            let is_keeper = |e: &Effect| matches!(e, Effect::Net(net::Out::Keeper { addr: Some(a) }) if *a == keeper_addr());
            let mut g = Node::new(9);
            keep::set_keeper(&mut g.core, None);
            assert!(open_link_in(&mut g.core, &link, true).iter().any(is_keeper));
            let mut g = Node::new(10);
            keep::set_keeper(&mut g.core, None);
            assert!(!open_link_in(&mut g.core, &link, false).iter().any(is_keeper));
        }

        #[test]
        fn a_keeper_from_a_link_is_used_again_after_a_restart() {
            let o = Node::new(7);
            let link = format!("https://miref.e18.us/b/board-1#t={}&l=l1&s=s1&keeper={}", o.id(), keeper_addr());
            let mut g = Node::new(9);
            keep::set_keeper(&mut g.core, None);
            open_link_in(&mut g.core, &link, true);
            let cold = Core::new(Box::new(g.store.clone()), 9);
            // Nothing is cached before a board opens; Share still knows a keeper can be used.
            assert_eq!(keep::keeper(&cold), None);
            assert!(keep::keeper_available(&cold));
            let mut again = Node::with_store(9, g.store.clone());
            keep::set_keeper(&mut again.core, None);
            let fx = start_for(&mut again.core, Some(B));
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Keeper { addr: Some(a) }) if *a == keeper_addr())), "{fx:?}");
            assert_eq!(keep::keeper(&again.core), Some(keeper_addr().as_str()));
        }

        #[test]
        fn a_start_with_no_keeper_set_uses_the_keep_records_keeper() {
            let mut o = owner();
            keep::turn_on(&mut o.core, B).unwrap();
            let mut again = Node::with_store(7, o.store.clone());
            keep::set_keeper(&mut again.core, None);
            let fx = start_for(&mut again.core, Some(B));
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Keeper { addr: Some(a) }) if *a == keeper_addr())), "{fx:?}");
        }

        /// The owner admits guest `g` that opened its link `link`: the guest receives the signed record.
        fn admit_link_guest(o: &mut Node, g: &mut Node, link: &str) {
            let secret = o.core.access.link_secrets[B][link].clone();
            let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": "Gina" } });
            let fx = access::on_message(&mut o.core, B, &g.id(), &serde_json::to_vec(&join).unwrap()).unwrap();
            let record = fx.iter().find_map(|e| match e {
                Effect::Net(net::Out::Access { node, bytes, .. }) if *node == g.id() => Some(bytes.clone()),
                _ => None,
            }).unwrap();
            on_net(&mut g.core, net::In::Access { board: B.into(), node: o.id(), bytes: record });
        }

        fn join_peers(fx: &[Effect]) -> Option<Vec<String>> {
            fx.iter().find_map(|e| match e {
                Effect::Net(net::Out::Join { board, peers, .. }) if board == B => Some(peers.clone()),
                _ => None,
            })
        }

        /// N1 (re-QA 29/11): a guest admitted through a link, restarted with no link, rejoins the owner on
        /// the restored tab (library open, then `tick` auto-hosts) on LAN-only and internet boards alike.
        #[test]
        fn a_restored_link_guest_rejoins_the_owner_after_relaunch() {
            for internet in [false, true] {
                let mut o = owner();
                if !internet {
                    o.set("syncConnection", "lan");
                }
                let (link, _) = create_link(&mut o, access::Role::Editor);
                // The owner's dial ticket: its LAN address (192.168.1.20:54321) or its relay.
                let ticket = if internet {
                    encode_relay_ticket(&o.id(), "https://relay.test/")
                } else {
                    format!("{}010100c0a80114b1a803", o.id())
                };
                o.core.sync.ticket = ticket.clone();
                let url = access::guest_link_url(&mut o.core, B, &link).unwrap();
                let mut g = Node::new(9);
                keep::set_keeper(&mut g.core, None);
                if !internet {
                    g.set("syncConnection", "lan");
                }
                open_link_in(&mut g.core, &url, false);
                // Not admitted yet: the link's ticket is used for this dial and a transport retry, not saved.
                let fx = retry_connect(&mut g.core, B);
                assert!(join_peers(&fx).is_some_and(|p| p.contains(&ticket)), "internet={internet} {fx:?}");
                assert!(!g.store.exists(&format!("access/{B}.peer")), "internet={internet}");
                admit_link_guest(&mut o, &mut g, &link);
                assert!(access::has_device_access(&g.core, B));
                let snap = o.core.board.as_ref().unwrap().snapshot().unwrap();
                on_net(&mut g.core, net::In::DocUpdate { board: B.into(), node: o.id(), bytes: snap });
                g.ticks(1_000);
                crate::library::save(&mut g.core);
                assert!(g.store.exists(&format!("boards/{B}/doc.loro")), "internet={internet}");
                // Cmd-Q: the app leaves its sessions.
                crate::library::close_board(&mut g.core);

                let mut again = Node::with_store(9, g.store.clone());
                keep::set_keeper(&mut again.core, None);
                if !internet {
                    again.set("syncConnection", "lan");
                }
                let mut fx = crate::library::open(&mut again.core, B);
                fx.extend(again.ticks(1_000));
                let started = fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Start { .. })));
                let joined = join_peers(&fx);
                // A bare node id is not enough: a LAN-only owner without a beacon is only found at its address.
                assert!(started && joined.as_ref().is_some_and(|p| p.contains(&ticket) && !p.contains(&o.id())), "internet={internet} {fx:?}");

                // Leave drops the saved ticket.
                leave(&mut again.core, B);
                assert!(!again.store.exists(&format!("access/{B}.peer")), "internet={internet}");
            }
        }

        /// Sign-out drops the saved inviter ticket even of a board whose session already ended (BoardError).
        #[test]
        fn sign_out_drops_the_saved_ticket_of_a_board_with_no_session() {
            let mut o = owner();
            let (link, _) = create_link(&mut o, access::Role::Editor);
            o.core.sync.ticket = encode_relay_ticket(&o.id(), "https://relay.test/");
            let url = access::guest_link_url(&mut o.core, B, &link).unwrap();
            let mut g = Node::new(9);
            keep::set_keeper(&mut g.core, None);
            open_link_in(&mut g.core, &url, false);
            admit_link_guest(&mut o, &mut g, &link);
            assert!(g.store.exists(&format!("access/{B}.peer")));
            on_net(&mut g.core, net::In::BoardError { board: B.into(), message: "down".into() });
            assert!(!g.core.sync.sessions.contains_key(B));
            crate::auth::sign_out(&mut g.core);
            assert!(!g.store.exists(&format!("access/{B}.peer")));
        }

        /// A link whose ticket was swapped for a non-member's never saves or replays that ticket: the
        /// saved `.join` keeps only its node id, and the owner's record names no member at that node.
        #[test]
        fn a_modified_link_ticket_is_never_saved() {
            let mut o = owner();
            let (link, _) = create_link(&mut o, access::Role::Editor);
            let ticket = encode_relay_ticket(&o.id(), "https://relay.test/");
            o.core.sync.ticket = ticket.clone();
            let url = access::guest_link_url(&mut o.core, B, &link).unwrap();
            assert!(url.contains(&ticket), "{url}");
            let swapped = encode_relay_ticket(&Node::new(5).id(), "https://relay.test/");
            let url = url.replace(&ticket, &swapped);
            let mut g = Node::new(9);
            keep::set_keeper(&mut g.core, None);
            open_link_in(&mut g.core, &url, false);
            let saved = access::join_link(&g.core, B).unwrap();
            assert!(!saved.contains(&swapped) && saved.contains(&Node::new(5).id()), "{saved}");
            // Reopening the bare board link replays the saved grant without the unverified addresses.
            let mut again = Node::with_store(9, g.store.clone());
            keep::set_keeper(&mut again.core, None);
            let fx = open_link_in(&mut again.core, &format!("miref://b/{B}"), false);
            let peers = join_peers(&fx).unwrap_or_else(|| panic!("{fx:?}"));
            assert!(!peers.contains(&swapped), "{peers:?}");
            admit_link_guest(&mut o, &mut g, &link);
            assert!(!g.store.exists(&format!("access/{B}.peer")));
        }

        // K6b note: a browser never sets "Internet"; the link ticket's relay opens the gate for that board.
        #[test]
        fn a_guest_on_default_settings_joins_through_the_invite_relay() {
            let mut t = link_guest(access::Role::Editor);
            let relay = "https://relay.test/";
            let ticket = encode_relay_ticket(&t.o.id(), relay);
            t.o.core.sync.ticket = ticket.clone();
            let url = access::guest_link_url(&mut t.o.core, B, &t.link).unwrap();
            for previous_relay in ["", "https://old.relay.test/"] {
                let mut g = access::tests::core(10);
                g.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
                keep::set_keeper(&mut g, Some(keeper_addr()));
                keep::hello_came(&mut g);
                assert!(!internet_mode(&g));
                if !previous_relay.is_empty() {
                    set_config(&g, B, &BoardSyncConfig { lan: true, relay_url: previous_relay.into(), ..Default::default() }).unwrap();
                }

                let fx = g.execute_open(crate::OpenSource::Link(url.clone()));
                assert!(fx.iter().any(|e| matches!(e,
                    Effect::Net(net::Out::Start { board, relay_url: Some(url), .. }) if board == B && url == relay
                )), "{fx:?}");
                assert!(fx.iter().any(|e| matches!(e,
                    Effect::Net(net::Out::Join { board, peers, .. }) if board == B && peers.as_slice() == std::slice::from_ref(&ticket)
                )), "{fx:?}");
                assert_eq!(opens(&fx), vec![head(&t.rec).keep_id]);
                assert_eq!(effective_relay(&g, Some("unrelated-board")), None);
            }

            let mut guest = access::tests::core(10);
            guest.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
            set_config(&guest, B, &BoardSyncConfig { lan: true, relay_url: relay.into(), ..Default::default() }).unwrap();
            t.o.core.sync.ticket = t.o.id();
            set_config(&t.o.core, B, &BoardSyncConfig { lan: true, relay_url: String::new(), ..Default::default() }).unwrap();
            let url = access::guest_link_url(&mut t.o.core, B, &t.link).unwrap();
            let effects = open_link_in(&mut guest, &url, false);
            assert!(effects.iter().any(|e| matches!(e,
                Effect::Net(net::Out::Start { board, relay_url: None, .. }) if board == B
            )), "{effects:?}");
            assert!(config(&guest, B).relay_url.is_empty());
        }

        // K2 fix: frames sent before the keeper connection came up are sent again by the core.
        #[test]
        fn keeper_up_sends_the_first_put_again() {
            let mut o = owner();
            let fx = keep::turn_on(&mut o.core, B).unwrap();
            assert_eq!(puts(&fx).len(), 1);
            let fx = on_net(&mut o.core, net::In::KeeperUp { board: B.into() });
            assert_eq!(puts(&fx).len(), 1, "{fx:?}");
        }

        // K6b note: a new endpoint (relay change) opens the kept board at the keeper again.
        #[test]
        fn a_transport_restart_opens_the_kept_board_again() {
            let mut o = owner();
            keep_on(&mut o, 1);
            let fx = set_relay_url(&mut o.core, B, "https://relay.other.test");
            assert_eq!(opens(&fx).len(), 1, "{fx:?}");
        }

        // R3-5
        #[test]
        fn kept_blob_ok_clears_pending_upload_status_note() {
            let mut o = owner();
            keep_on(&mut o, 1);
            let hash = ref_keep::encode_hex(blake3::hash(b"img").as_bytes());
            note_pending_upload(&mut o.core, B, &hash);
            assert!(status_note(&o.core).is_some());
            let fx = on_net(&mut o.core, net::In::KeptBlob {
                board: B.into(), hash, ok: true, ct_hash: [1; 32],
            });
            assert!(pending_uploads(&o.core).is_empty());
            assert_eq!(status_note(&o.core), None);
            assert!(fx.contains(&Effect::View), "{fx:?}");
        }

        // R3-8
        #[test]
        fn inviter_record_without_guest_keeps_active_keeper_state_and_leave_closes_keeper() {
            let mut t = link_guest(access::Role::Editor);
            t.load();
            assert!(keep::is_kept(&t.g.core, B) && t.g.core.board_visible());
            // Inviter sends an access record that does not list the guest yet (before LinkJoin is processed).
            let pre_join = serde_json::to_vec(&serde_json::json!({
                "record": access::record(&t.o.core, B).unwrap(),
            })).unwrap();
            on_net(&mut t.g.core, net::In::Access { board: B.into(), node: t.o.id(), bytes: pre_join });
            assert!(keep::is_kept(&t.g.core, B), "forget_record must not wipe keeper state");
            assert!(t.g.core.board_visible());
            assert!(t.g.store.read(&format!("keep/{B}.json")).is_some());

            // Leaving a session with an open keeper board emits Out::KeepClose.
            let fx = leave(&mut t.g.core, B);
            assert!(fx.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { board }) if board == B)), "{fx:?}");
        }
    }

    #[test]
    fn board_scoped_start_started_and_errors_isolate_lan_and_relay_boards() {
        let mut owner = core(7);
        owner.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
        let me = owner.device.node_id();
        owner.access.token = Some("tok".into());
        owner.board_id = Some("board-lan".into());
        owner.board = Some(board());

        // Host LAN-only board-lan: Start carries board-lan and relay_url: None.
        let fx_lan = host(&mut owner, "board-lan");
        assert!(fx_lan.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: None, .. }) if board == "board-lan"
        )), "{fx_lan:?}");

        // Delivering Started for board-lan stores its LAN ticket; a leaked relay ticket on a LAN-only
        // board is scrubbed down to the bare node id so an internet relay never enters a LAN link.
        let relay_ticket = encode_relay_ticket(&me, "https://relay.example:8443/");
        let _ = on_net(&mut owner, net::In::Started {
            board: "board-lan".into(),
            node: me.clone(),
            ticket: relay_ticket.clone(),
        });
        assert_eq!(ticket_for(&owner, "board-lan"), Some(me.as_str()));
        assert_eq!(owner.sync.ticket, me);

        // Configure a second board with a custom relay and start it while board-lan stays open.
        set_config(&owner, "board-net", &BoardSyncConfig {
            lan: true,
            relay_url: "https://relay.example:8443/".into(),
            ..Default::default()
        }).unwrap();
        owner.sync.sessions.insert("board-net".into(), Session::default());
        let fx_net = start_for(&mut owner, Some("board-net"));
        assert!(fx_net.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == "https://relay.example:8443/"
        )), "{fx_net:?}");

        // Started for board-net stores board-net's relay ticket without overwriting open board-lan's ticket.
        let _ = on_net(&mut owner, net::In::Started {
            board: "board-net".into(),
            node: me.clone(),
            ticket: relay_ticket.clone(),
        });
        assert_eq!(ticket_for(&owner, "board-net"), Some(relay_ticket.as_str()));
        assert_eq!(ticket_for(&owner, "board-lan"), Some(me.as_str()));
        assert_eq!(owner.sync.ticket, me, "relayed board-net ticket must not leak into LAN-only board-lan");

        // A board-scoped error on board-net fails only board-net and leaves board-lan's session,
        // ticket and error state intact.
        let err_fx = on_net(&mut owner, net::In::BoardError {
            board: "board-net".into(),
            message: "Could not connect to relay https://relay.example:8443/".into(),
        });
        assert!(!owner.sync.sessions.contains_key("board-net"));
        assert_eq!(board_error(&owner, "board-net"), Some("Could not connect to relay https://relay.example:8443/"));
        assert!(owner.sync.sessions.contains_key("board-lan"));
        assert_eq!(ticket_for(&owner, "board-lan"), Some(me.as_str()));
        assert!(owner.sync.last_error.is_empty());
        assert!(!err_fx.iter().any(|e| matches!(e, Effect::Error(_))), "background board error must not overwrite active board error: {err_fx:?}");

        // Switching to a failing active board surfaces its error via BoardError and clears on retry + Started.
        owner.board_id = Some("board-net".into());
        let active_err = on_net(&mut owner, net::In::BoardError {
            board: "board-net".into(),
            message: "Relay unreachable".into(),
        });
        assert_eq!(owner.sync.last_error, "Relay unreachable");
        assert!(active_err.iter().any(|e| matches!(e, Effect::Error(m) if m == "Relay unreachable")));
        assert!(owner.sync.sessions.contains_key("board-lan"), "board-lan still lives while board-net failed");

        let retry_fx = retry_connect(&mut owner, "board-net");
        assert!(retry_fx.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == "https://relay.example:8443/"
        )), "{retry_fx:?}");
        assert!(owner.sync.last_error.is_empty());

        // Leaving board-net clears only board-net; board-lan stays started and keeps its ticket.
        let leave_fx = leave(&mut owner, "board-net");
        assert!(leave_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Leave { board }) if board == "board-net")));
        assert!(owner.sync.sessions.contains_key("board-lan"));
        assert!(board_started(&owner, "board-lan"));
        assert_eq!(ticket_for(&owner, "board-lan"), Some(me.as_str()));
    }

    #[test]
    fn rehost_and_rejoin_after_session_removal_emits_start_for_internet_board() {
        let mut owner = core(11);
        let me = owner.device.node_id();
        owner.access.token = Some("tok".into());
        owner.board_id = Some("board-net".into());
        owner.board = Some(board());
        let custom = "https://relay.example:8443/";
        set_config(&owner, "board-net", &BoardSyncConfig {
            lan: true,
            relay_url: custom.into(),
            ..Default::default()
        }).unwrap();

        let fx1 = host(&mut owner, "board-net");
        assert!(fx1.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == custom
        )), "{fx1:?}");
        let relay_ticket = encode_relay_ticket(&me, custom);
        let _ = on_net(&mut owner, net::In::Started {
            board: "board-net".into(),
            node: me.clone(),
            ticket: relay_ticket.clone(),
        });

        // Simulate sign_out / access removal dropping the session directly without `sync::leave`.
        owner.sync.sessions.remove("board-net");
        assert!(owner.sync.started_relays.contains_key("board-net"));

        // Re-hosting must clear stale started_relays and re-emit Out::Start with the internet relay.
        let fx2 = host(&mut owner, "board-net");
        assert!(fx2.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == custom
        )), "re-host after session removal must re-emit Out::Start: {fx2:?}");

        // Same for a guest re-joining via link after access removal removed the session.
        let mut guest = core(12);
        guest.access.token = Some("tok".into());
        let link = make_link("board-net", Some(&relay_ticket));
        let g1 = open_link_in(&mut guest, &link, false);
        assert!(g1.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == custom
        )), "{g1:?}");
        guest.sync.sessions.remove("board-net");
        let g2 = open_link_in(&mut guest, &link, false);
        assert!(g2.iter().any(|e| matches!(
            e,
            Effect::Net(net::Out::Start { board, relay_url: Some(url), .. })
                if board == "board-net" && url == custom
        )), "re-join via open_link after session removal must re-emit Out::Start: {g2:?}");
    }

    #[test]
    fn switching_boards_and_clearing_relay_never_leaks_relay_ticket_or_error() {
        let mut owner = core(13);
        owner.settings.set("syncConnection", crate::settings::Value::Text("lan".into())).unwrap();
        let me = owner.device.node_id();
        owner.access.token = Some("tok".into());
        let custom = "https://private.relay:8443/";

        // Create two real library boards: board-net (custom relay) and board-lan (LAN-only).
        let _ = crate::library::create(&mut owner, "Net", "");
        let board_net = owner.board_id.clone().unwrap();
        let _ = crate::library::create(&mut owner, "Lan", "");
        let board_lan = owner.board_id.clone().unwrap();

        // Open board-net, host it with custom relay, populate relay ticket and an error.
        let _ = crate::library::open(&mut owner, &board_net);
        set_config(&owner, &board_net, &BoardSyncConfig {
            lan: true,
            relay_url: custom.into(),
            ..Default::default()
        }).unwrap();
        let _ = host(&mut owner, &board_net);
        let relay_ticket = encode_relay_ticket(&me, custom);
        let _ = on_net(&mut owner, net::In::Started {
            board: board_net.clone(),
            node: me.clone(),
            ticket: relay_ticket.clone(),
        });
        assert_eq!(owner.sync.ticket, relay_ticket);

        // Open LAN-only board-lan via library::open (which calls load_pending_uploads):
        // board-net's relay ticket and error must NOT leak onto board-lan.
        owner.sync.board_errors.insert(board_net.clone(), "Relay down".into());
        owner.sync.last_error = "Relay down".into();
        let _ = crate::library::open(&mut owner, &board_lan);
        assert!(owner.sync.ticket.is_empty(), "relay ticket leaked across library::open: {}", owner.sync.ticket);
        assert!(owner.sync.last_error.is_empty(), "error leaked across library::open: {}", owner.sync.last_error);

        // Clearing custom relay on an inactive board (not in sessions) must scrub its cached relay ticket.
        owner.sync.sessions.remove(&board_net);
        owner.sync.tickets.insert(board_net.clone(), relay_ticket.clone());
        let _ = crate::library::open(&mut owner, &board_net);
        assert_eq!(owner.sync.ticket, relay_ticket);
        let _ = set_relay_url(&mut owner, &board_net, "");
        assert_eq!(ticket_for(&owner, &board_net), Some(me.as_str()));
        assert_eq!(owner.sync.ticket, me);
        assert_eq!(peer_ticket_relay(&owner.sync.ticket), None);

        // Guard in ticket_for strips relay URL even if a relay ticket is still stored on a LAN-only board.
        owner.sync.tickets.insert(board_lan.clone(), relay_ticket.clone());
        assert_eq!(ticket_for(&owner, &board_lan), Some(me.as_str()));

        // Global switch from Internet to LAN-only scrubs relay tickets even for non-session boards.
        let _ = owner.settings.set("syncConnection", crate::settings::Value::Text("internet".into()));
        owner.sync.tickets.insert(board_lan.clone(), relay_ticket);
        let _ = owner.settings.set("syncConnection", crate::settings::Value::Text("lan".into()));
        let _ = on_sync_settings_changed(&mut owner);
        assert_eq!(owner.sync.tickets.get(&board_lan).map(String::as_str), Some(me.as_str()));
    }

    #[test]
    fn starting_or_restarting_one_board_preserves_sibling_keeper_state() {
        let mut owner = core(14);
        owner.access.token = Some("tok".into());
        let _ = owner.settings.set("syncConnection", crate::settings::Value::Text("internet".into()));
        let keeper = format!("{}@https://relay.example:8443", owner.device.node_id());
        let _ = keep::set_keeper(&mut owner, Some(keeper));

        // Open and keep board-a.
        let _ = crate::library::create(&mut owner, "BoardA", "");
        let board_a = owner.board_id.clone().unwrap();
        let _ = host(&mut owner, &board_a);
        let _ = keep::turn_on(&mut owner, &board_a).unwrap();

        // Starting a second board-b on the same Core must NOT emit KeepOpen for untouched board-a.
        let _ = crate::library::create(&mut owner, "BoardB", "");
        let board_b = owner.board_id.clone().unwrap();
        let fx_start_b = host(&mut owner, &board_b);
        assert!(
            !fx_start_b.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { board, .. }) if board == &board_a)),
            "starting board-b must not reset sibling board-a keeper: {fx_start_b:?}"
        );

        // Keep board-b too, then change board-b's relay: only board-b is closed and reopened.
        let _ = keep::turn_on(&mut owner, &board_b).unwrap();
        let fx_restart_b = set_relay_url(&mut owner, &board_b, "https://relay.other.test:8443");
        assert!(
            fx_restart_b.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepClose { board }) if board == &board_b)),
            "restarting board-b with sibling open must emit KeepClose for board-b: {fx_restart_b:?}"
        );
        assert!(
            fx_restart_b.iter().any(|e| matches!(e, Effect::Net(net::Out::KeepOpen { board, .. }) if board == &board_b)),
            "restarting board-b with sibling open must emit KeepOpen for board-b: {fx_restart_b:?}"
        );
        assert!(
            !fx_restart_b.iter().any(|e| matches!(
                e,
                Effect::Net(net::Out::KeepOpen { board, .. } | net::Out::KeepClose { board }) if board == &board_a
            )),
            "restarting board-b must leave sibling board-a keeper untouched: {fx_restart_b:?}"
        );
    }

    #[test]
    fn flush_skips_sync_and_keeper_for_foreign_locked_board() {
        let mut owner = core(15);
        let _ = crate::library::create(&mut owner, "Locked", "");
        let board = owner.board_id.clone().unwrap();
        let _ = host(&mut owner, &board);
        owner.board.as_mut().unwrap().commit(crate::Command::Rename { title: "LocalEdit".into() }).unwrap();
        owner.library.dirty = true;
        owner.library.locked_by = Some("Other-Mac".into());

        let effects = flush(&mut owner);
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::Net(_))),
            "flush must not emit sync or Keeper network ops for a foreign-locked board: {effects:?}"
        );
    }

    pub(crate) fn two_peers(items: Vec<ref_editor::Node>) -> (Core, Core, std::rc::Rc<std::cell::Cell<u64>>) {
        let (mut a, _clock_a) = crate::access::tests::core_with_clock(7);
        let (mut b, clock_b) = crate::access::tests::core_with_clock(8);
        let node_a = a.device.node_id();
        let node_b = b.device.node_id();
        let record = shared(&mut a, &node_b, Role::Editor);
        // Share the exact same board snapshot and signed access record to peer B.
        let board_a = Board::from_items("Live", items, 1).unwrap();
        let snap = board_a.snapshot().unwrap();
        let board_b = Board::from_snapshot(&snap, 2).unwrap();
        let ver = board_a.version();
        a.board_id = Some("board-1".into());
        a.board = Some(board_a);
        a.dispatch(crate::Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        a.sync.started = true;
        a.sync.sessions.insert("board-1".into(), Session { sent: ver.clone(), ..Session::default() });
        peer_up(&mut a, &node_b);

        b.access.token = Some(crate::access::tests::token(&a, &node_b));
        open_link(&mut b, &make_link("board-1", Some(&node_a)));
        let rec_bytes = serde_json::to_vec(&serde_json::json!({ "record": record })).unwrap();
        on_net(&mut b, net::In::Access { board: "board-1".into(), node: node_a.clone(), bytes: rec_bytes });
        b.board_id = Some("board-1".into());
        b.board = Some(board_b);
        b.dispatch(crate::Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        b.sync.started = true;
        b.sync.sessions.insert("board-1".into(), Session { sent: ver, ..Session::default() });
        peer_up(&mut b, &node_a);
        assert!(authorized(&b, "board-1", &node_a), "peer B must authorize peer A");
        assert!(access::can_write(&b, "board-1", &node_a), "peer A must be writable on peer B");
        (a, b, clock_b)
    }

    fn last_presence(effects: &[Effect]) -> Option<net::Presence> {
        effects.iter().rev().find_map(|e| match e {
            Effect::Net(net::Out::Presence { presence, .. }) => Some(presence.clone()),
            _ => None,
        })
    }

    fn relay_presence(from: &Core, effects: &[Effect], to: &mut Core) -> Vec<Effect> {
        let Some(p) = last_presence(effects) else { return Vec::new() };
        on_net(to, net::In::Presence { board: "board-1".into(), node: from.device.node_id(), presence: p })
    }

    fn sync_doc(from: &mut Core, to: &mut Core) -> Vec<Effect> {
        let out = send_pending(from);
        let bytes = out
            .into_iter()
            .find_map(|e| match e {
                Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
                _ => None,
            })
            .expect("expected immediate Out::Doc from send_pending");
        on_net(to, net::In::DocUpdate { board: "board-1".into(), node: from.device.node_id(), bytes })
    }

    fn ptr(at: [f64; 2]) -> crate::gesture::Pointer {
        crate::gesture::Pointer {
            at,
            button: crate::gesture::Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false, held: None,
            pressure: None,
        }
    }

    #[test]
    fn peer_live_drag_cancel_peer_down_timeout_and_commit_without_double_jump() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 120.;
        r1.height = 80.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 400., 100.);
        r2.width = 120.;
        r2.height = 80.;
        let mut conn = crate::library::item("c1", ref_editor::Kind::Connector, 220., 140.);
        conn.width = 180.;
        conn.height = 1.;
        conn.points = vec![[0., 0.], [180., 0.]];
        conn.start_binding = Some("r1".into());
        conn.end_binding = Some("r2".into());

        let (mut a, mut b, clock_b) = two_peers(vec![r1, r2, conn]);
        let node_a = a.device.node_id();

        // 1. Peer A drags r1 by (+60, +40); doc on A is NOT written yet, presence carries live Move.
        a.dispatch(crate::Event::PointerDown(ptr([150., 140.])), &Default::default());
        let drag_fx = a.dispatch(crate::Event::PointerMove(ptr([210., 180.])), &Default::default());
        assert!(send_pending(&mut a).is_empty(), "live drag must not write to CRDT before release");
        let b_fx = relay_presence(&a, &drag_fx, &mut b);
        let changed = b_fx.iter().find_map(|e| match e {
            Effect::Items { changed, .. } => Some(changed.clone()),
            _ => None,
        }).expect("remote preview must emit Effect::Items");
        assert!(changed.contains(&"r1".to_owned()) && changed.contains(&"c1".to_owned()), "bound connector included: {changed:?}");
        let rendered = b.render_item_by_id("r1").unwrap();
        assert!((rendered.x - 160.).abs() < 1e-6 && (rendered.y - 140.).abs() < 1e-6);
        assert_eq!(b.board.as_ref().unwrap().committed("r1").unwrap().x, 100., "committed doc untouched");
        // Peer selection box follows the dragged item.
        let sel = b.peer_selections();
        assert!(sel.iter().any(|s| !s.marquee && (s.rect[0] - 160.).abs() < 1e-6 && (s.rect[1] - 140.).abs() < 1e-6));

        // 2. Esc / PointerCancel on A clears preview and snaps B back to doc state.
        let cancel_fx = a.dispatch(crate::Event::PointerCancel, &Default::default());
        let b_cancel = relay_presence(&a, &cancel_fx, &mut b);
        assert!(b_cancel.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()))));
        assert!((b.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);

        // 3. Drag again, then simulate DocUpdate arriving BEFORE the cleared presence -> no double jump!
        a.dispatch(crate::Event::PointerDown(ptr([150., 140.])), &Default::default());
        let drag2 = a.dispatch(crate::Event::PointerMove(ptr([200., 170.])), &Default::default());
        relay_presence(&a, &drag2, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 150.).abs() < 1e-6);
        let up_fx = a.dispatch(crate::Event::PointerUp(ptr([200., 170.])), &Default::default());
        sync_doc(&mut a, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 150.).abs() < 1e-6, "no double-jump on commit");
        assert!((b.board.as_ref().unwrap().committed("r1").unwrap().x - 150.).abs() < 1e-6);
        relay_presence(&a, &up_fx, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 150.).abs() < 1e-6);

        // 4. Drag again, then simulate presence timeout on B -> snaps back cleanly.
        a.dispatch(crate::Event::PointerDown(ptr([200., 170.])), &Default::default());
        let drag3 = a.dispatch(crate::Event::PointerMove(ptr([260., 170.])), &Default::default());
        relay_presence(&a, &drag3, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 210.).abs() < 1e-6);
        clock_b.set(clock_b.get() + crate::live::PEER_PREVIEW_TIMEOUT_MS + 100);
        let tick_fx = tick(&mut b);
        assert!(tick_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()))));
        assert!((b.render_item_by_id("r1").unwrap().x - 150.).abs() < 1e-6, "snapped back on timeout");

        // 5. Re-deliver drag, then simulate PeerDown -> snaps back cleanly.
        relay_presence(&a, &drag3, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 210.).abs() < 1e-6);
        let down_fx = on_net(&mut b, net::In::PeerDown { board: "board-1".into(), node: node_a });
        assert!(down_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()))));
        assert!((b.render_item_by_id("r1").unwrap().x - 150.).abs() < 1e-6, "snapped back on PeerDown");
    }

    #[test]
    fn peer_live_resize_rotate_crop_param_and_panel_previews() {
        let mut rect = crate::library::item("rect", ref_editor::Kind::Rectangle, 100., 100.);
        rect.width = 120.;
        rect.height = 80.;
        rect.shape = Some(ref_editor::ShapeKind::Star);
        rect.fill = "#ff0000".into();
        rect.stroke = "#00ff00".into();
        let mut img = crate::library::item("img", ref_editor::Kind::Image, 300., 100.);
        img.width = 200.;
        img.height = 150.;
        img.asset = Some("a".repeat(64));
        let mut tbl = crate::library::item("tbl", ref_editor::Kind::Table, 600., 100.);
        tbl.width = 240.;
        tbl.height = 96.;
        tbl.table = Some(ref_editor::Table {
            columns: vec![120., 120.],
            heights: vec![48., 48.],
            rows: vec![
                vec![ref_editor::Cell { text: "A".into(), fill: None }, ref_editor::Cell { text: "B".into(), fill: None }],
                vec![ref_editor::Cell { text: "C".into(), fill: None }, ref_editor::Cell { text: "D".into(), fill: None }],
            ],
            header_row: true,
            header_col: false,
        });

        let (mut a, mut b, _) = two_peers(vec![rect, img, tbl]);

        // Properties sliders: angle, opacity, shape-ratio, fill color picker -> all emit Presence automatically.
        a.selection = vec!["rect".into()];
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:angle".into(), crate::ui::Value::Number(45.)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert!((b.render_item_by_id("rect").unwrap().rotation - 45.).abs() < 1e-6);

        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:opacity".into(), crate::ui::Value::Number(35.)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert!((b.render_item_by_id("rect").unwrap().opacity - 0.35).abs() < 1e-3);

        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:shape-ratio".into(), crate::ui::Value::Number(70.)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert!((b.render_item_by_id("rect").unwrap().shape_ratio.unwrap() - 0.7).abs() < 1e-6);

        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:fill:sv".into(), crate::ui::Value::Point(0.5, 0.5)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert_ne!(b.render_item_by_id("rect").unwrap().fill, "#ff0000");

        // Selection bar color picker preview (panels/selection.rs).
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Selection, "sel:color:stroke:sv".into(), crate::ui::Value::Point(0.2, 0.8)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert_ne!(b.render_item_by_id("rect").unwrap().stroke, "#00ff00");

        // Release/commit clears preview and syncs doc.
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:angle".into(), crate::ui::Value::Click),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);

        // Adjust Color preview on image (lib.rs::preview_image_adjust).
        a.selection = vec!["img".into()];
        a.popover = Some("sel:adjust:popover".into());
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Selection, "sel:adjust:exposure".into(), crate::ui::Value::Number(0.6)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        assert!((b.render_item_by_id("img").unwrap().adjust.unwrap().exposure - 0.6).abs() < 1e-4);
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Selection, "sel:adjust:exposure".into(), crate::ui::Value::Click),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        a.popover = None;

        // Crop preview via board.preview (crop edge / crop pan).
        let mut cropped = a.board.as_ref().unwrap().committed("img").unwrap().clone();
        cropped.crop = Some([0.1, 0.2, 0.6, 0.5]);
        cropped.width = 120.;
        cropped.height = 75.;
        a.board.as_mut().unwrap().preview(vec![cropped]);
        let p = build_presence(&a);
        on_net(&mut b, net::In::Presence { board: "board-1".into(), node: a.device.node_id(), presence: p });
        let r_img = b.render_item_by_id("img").unwrap();
        assert_eq!(r_img.crop, Some([0.1, 0.2, 0.6, 0.5]));
        assert!((r_img.width - 120.).abs() < 1e-6);

        // Table column resize preview (panels/table.rs).
        a.selection = vec!["tbl".into()];
        a.editing_table = Some("tbl".into());
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Table, "table:col-resize:0".into(), crate::ui::Value::Number(40.)),
            &Default::default(),
        );
        relay_presence(&a, &fx, &mut b);
        let r_tbl = b.render_item_by_id("tbl").unwrap();
        assert!((r_tbl.table.as_ref().unwrap().columns[0] - 160.).abs() < 1e-6);
        assert!((r_tbl.width - 280.).abs() < 1e-6);
    }

    #[test]
    fn peer_ink_ghost_matches_the_live_stroke_and_the_commit() {
        let (mut a, mut b, _) = two_peers(Vec::new());
        a.dispatch(crate::Event::Run(crate::action::Action::DrawMode(crate::tool::DrawMode::Pen)), &Default::default());
        a.dispatch(crate::Event::Run(crate::action::Action::PenPreset(crate::ink::PenPreset::Brush)), &Default::default());
        let n = 200;
        let pen = |i: usize| crate::gesture::Pointer {
            pressure: Some(0.15 + 0.8 * i as f32 / n as f32),
            ..ptr([40. + i as f64 * 3., 300. + (i as f64 * 0.05).sin() * 60.])
        };
        a.dispatch(crate::Event::PointerDown(pen(0)), &Default::default());
        let mut compared = 0;
        for i in 1..n {
            let fx = a.dispatch(crate::Event::PointerMove(pen(i)), &Default::default());
            if relay_presence(&a, &fx, &mut b).is_empty() && last_presence(&fx).is_none() {
                continue;
            }
            let live = a.live_ink().expect("A draws ink");
            let mine: Vec<Vec<[f32; 2]>> = live.parts.iter().flatten().chain(live.tail).cloned().collect();
            let drafts = b.peer_drafts();
            let [draft] = drafts.as_slice() else { panic!("one ghost, got {drafts:?}") };
            let (origin, ghost) = draft.kind.ink_contours().expect("ghost drawn as ink");
            assert_eq!(origin, live.origin);
            assert_eq!(ghost, mine, "ghost after move {i}");
            compared += 1;
            if i == n - 1 {
                // Half-width near the tapered start is narrower than in the middle.
                let PeerDraftKind::Stroke { points, .. } = &draft.kind else { unreachable!() };
                let half = |k: usize| {
                    let c = [points[k][0] - origin[0], points[k][1] - origin[1]];
                    ghost.iter().flatten().map(|v| (f64::from(v[0]) - c[0]).hypot(f64::from(v[1]) - c[1])).fold(f64::MAX, f64::min)
                };
                assert!(half(2) < 0.85 * half(n / 2), "start {} middle {}", half(2), half(n / 2));
            }
        }
        assert!(compared > 0, "no presence was relayed");
        a.dispatch(crate::Event::PointerUp(pen(n - 1)), &Default::default());
        sync_doc(&mut a, &mut b);
        let stroke = |core: &Core| {
            core.board.as_ref().unwrap().items().into_iter().find(|item| item.ink.is_some()).cloned().expect("ink stroke")
        };
        assert_eq!(stroke(&a), stroke(&b));
    }

    #[test]
    fn peer_live_drafts_stroke_connector_reconnect_crop_marquee_and_overflow_cap() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 100.;
        r1.height = 80.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 400., 100.);
        r2.width = 100.;
        r2.height = 80.;
        let mut img = crate::library::item("img", ref_editor::Kind::Image, 100., 300.);
        img.width = 200.;
        img.height = 150.;
        img.asset = Some("b".repeat(64));
        let mut conn = crate::library::item("c1", ref_editor::Kind::Connector, 200., 140.);
        conn.width = 200.;
        conn.height = 1.;
        conn.points = vec![[0., 0.], [200., 0.]];
        conn.start_binding = Some("r1".into());
        conn.end_binding = Some("r2".into());

        let (mut a, mut b, _) = two_peers(vec![r1, r2, img, conn]);

        // 1. Freehand draw stroke in progress -> PeerDraftKind::Stroke.
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Draw)), &st);
        a.dispatch(crate::Event::PointerDown(ptr([20., 20.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerMove(ptr([60., 45.])), &Default::default());
        relay_presence(&a, &fx, &mut b);
        assert!(b.peer_drafts().iter().any(|d| matches!(&d.kind, PeerDraftKind::Stroke { points, .. } if points.len() >= 2)));
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        relay_presence(&a, &cancel, &mut b);
        assert!(b.peer_drafts().is_empty());

        // 2. Connector being drawn -> PeerDraftKind::Connector.
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Connector)), &st);
        a.dispatch(crate::Event::PointerDown(ptr([150., 140.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerMove(ptr([320., 210.])), &Default::default());
        relay_presence(&a, &fx, &mut b);
        assert!(b.peer_drafts().iter().any(|d| matches!(d.kind, PeerDraftKind::Connector { .. })));
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        relay_presence(&a, &cancel, &mut b);

        // 3. Reconnecting an existing connector -> live item preview moves endpoint & detaches end_binding.
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Select)), &st);
        a.selection = vec!["c1".into()];
        // Drag the end handle of c1 (at ~[396, 140]) down to [350, 260].
        a.dispatch(crate::Event::PointerDown(ptr([396., 140.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerMove(ptr([350., 260.])), &Default::default());
        relay_presence(&a, &fx, &mut b);
        let rc = b.render_item_by_id("c1").unwrap();
        assert_eq!(rc.end_binding, None, "detached endpoint synced during reconnect");
        assert!((rc.y + rc.points[1][1] - 260.).abs() < 2.0, "live connector tip moved to cursor");
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        relay_presence(&a, &cancel, &mut b);
        assert_eq!(b.render_item_by_id("c1").unwrap().end_binding.as_deref(), Some("r2"));

        // 4. CropRegion draft outline -> PeerDraftKind::Crop.
        a.selection = vec!["img".into()];
        a.crop_mode = true;
        a.crop_shape = ref_editor::CropShape::Ellipse;
        a.dispatch(crate::Event::PointerDown(ptr([120., 320.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerMove(ptr([260., 420.])), &Default::default());
        relay_presence(&a, &fx, &mut b);
        assert!(b.peer_drafts().iter().any(|d| matches!(d.kind, PeerDraftKind::Crop(crate::select::Marquee::Ellipse { .. }))));
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        relay_presence(&a, &cancel, &mut b);
        a.crop_mode = false;

        // 5. Shaped marquee (Lasso) -> PeerDraftKind::Marquee.
        a.selection.clear();
        a.select_mode = crate::tool::SelectMode::Lasso;
        a.dispatch(crate::Event::PointerDown(ptr([500., 500.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerMove(ptr([560., 540.])), &Default::default());
        relay_presence(&a, &fx, &mut b);
        assert!(b.peer_drafts().iter().any(|d| matches!(d.kind, PeerDraftKind::Marquee(crate::select::Marquee::Lasso(_)))));
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        relay_presence(&a, &cancel, &mut b);

        // 6. Cap > 256 items collapses to GhostBox.
        let many: Vec<ref_editor::Node> = (0..(crate::live::MAX_PREVIEW_ITEMS + 5))
            .map(|i| {
                let mut n = crate::library::item(&format!("m{i}"), ref_editor::Kind::Rectangle, i as f64 * 10., 0.);
                n.width = 20.;
                n.height = 20.;
                n
            })
            .collect();
        let (mut a2, mut b2, _) = two_peers(many.clone());
        let shifted: Vec<ref_editor::Node> = many.into_iter().map(|mut n| { n.x += 50.; n }).collect();
        a2.board.as_mut().unwrap().preview(shifted);
        let p = build_presence(&a2);
        on_net(&mut b2, net::In::Presence { board: "board-1".into(), node: a2.device.node_id(), presence: p });
        assert!(b2.peer_drafts().iter().any(|d| matches!(d.kind, PeerDraftKind::GhostBox(_))));
        assert_eq!(b2.render_item_by_id("m0").unwrap().x, 0., "ghost box does not patch individual items");
    }

    #[test]
    fn peer_live_filters_locked_hidden_viewer_local_precedence_and_last_writer_wins() {
        let mut m = guest_mesh();
        let mut unlocked = crate::library::item("u1", ref_editor::Kind::Rectangle, 10., 20.);
        unlocked.width = 50.;
        unlocked.height = 50.;
        let mut locked = crate::library::item("l1", ref_editor::Kind::Rectangle, 100., 20.);
        locked.width = 50.;
        locked.height = 50.;
        locked.locked = true;
        m.me.board = Some(Board::from_items("Shared", vec![unlocked, locked], 1).unwrap());
        peer_up(&mut m.me, &m.ed);
        peer_up(&mut m.me, &m.rm);
        peer_up(&mut m.me, &m.vw);

        let make_move = |ids: Vec<&str>, dx: f64| {
            crate::live::encode(&crate::live::LivePresence {
                preview: Some(crate::live::LivePreview::Move {
                    ids: ids.into_iter().map(str::to_owned).collect(),
                    delta: [dx, 0.],
                    base_first: [10., 20.],
                }),
                draft: None,
                ink: None,
            })
        };

        // Viewer live payload is ignored.
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.vw.clone(),
            presence: net::Presence { live: make_move(vec!["u1"], 99.), ..Default::default() },
        });
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 10., "viewer cannot move items live");

        // Locked item & unknown ID are ignored; unlocked item moves.
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(vec!["u1", "l1", "missing"], 40.), ..Default::default() },
        });
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 50.);
        assert_eq!(m.me.render_item_by_id("l1").unwrap().x, 100., "locked item ignores remote preview");

        // Second editor drags the same item -> last presence wins visually.
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.rm.clone(),
            presence: net::Presence { live: make_move(vec!["u1"], 120.), ..Default::default() },
        });
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 130., "last presence wins");

        // Local preview takes precedence over remote preview.
        let mut local_moved = m.me.board.as_ref().unwrap().committed("u1").unwrap().clone();
        local_moved.x = 777.;
        m.me.board.as_mut().unwrap().preview(vec![local_moved]);
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 777., "local preview wins over remote");
    }

    #[test]
    fn committed_actions_sync_promptly_between_two_peers() {
        let mut txt = crate::library::item("t1", ref_editor::Kind::Text, 10., 10.);
        txt.text = "hi".into();
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 60.;
        r1.z = 1.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 300., 160.);
        r2.width = 80.;
        r2.height = 60.;
        r2.z = 2.;
        let mut img = crate::library::item("img", ref_editor::Kind::Image, 500., 100.);
        img.width = 200.;
        img.height = 150.;
        img.asset = Some("c".repeat(64));
        let mut tbl = crate::library::item("tbl", ref_editor::Kind::Table, 100., 300.);
        tbl.width = 200.;
        tbl.height = 80.;
        tbl.table = Some(ref_editor::Table {
            columns: vec![100., 100.],
            heights: vec![40., 40.],
            rows: vec![
                vec![ref_editor::Cell { text: "A1".into(), fill: None }, ref_editor::Cell { text: "B1".into(), fill: None }],
                vec![ref_editor::Cell { text: "A2".into(), fill: None }, ref_editor::Cell { text: "B2".into(), fill: None }],
            ],
            header_row: false,
            header_col: false,
        });

        let (mut a, mut b, _) = two_peers(vec![txt, r1, r2, img, tbl]);
        let node_a = a.device.node_id();
        let mut clock_ms = 1_000u64;
        let mut last_send_ms = 0u64;
        let mut send_due = false;
        let mut run_scheduled = |a: &mut Core, b: &mut Core, fx: Vec<Effect>, label: &str| {
            if fx.iter().any(|e| matches!(e, Effect::Items { .. } | Effect::View | Effect::Selection)) {
                send_due = true;
            }
            assert!(send_due, "{label} must emit an effect that schedules send_pending");
            // Advance fake clock by 10 ms to exercise the 50 ms send gap, then flush when due.
            clock_ms += 10;
            let elapsed = clock_ms.saturating_sub(last_send_ms);
            if elapsed < 50 {
                clock_ms += 50 - elapsed;
            }
            send_due = false;
            let out = a.send_pending();
            assert!(!out.is_empty(), "{label} must emit Out::Doc on scheduled flush");
            last_send_ms = clock_ms;
            let mut saw_doc = false;
            for e in out {
                match e {
                    Effect::Net(net::Out::Doc { bytes, .. }) => {
                        saw_doc = true;
                        on_net(b, net::In::DocUpdate { board: "board-1".into(), node: node_a.clone(), bytes });
                    }
                    Effect::Net(net::Out::Presence { presence, .. }) => {
                        on_net(b, net::In::Presence { board: "board-1".into(), node: node_a.clone(), presence });
                    }
                    _ => {}
                }
            }
            assert!(saw_doc, "{label} must flush Out::Doc");
        };

        // 1. Text typing per keystroke.
        a.dispatch(crate::Event::TextStart, &Default::default());
        let fx = a.dispatch(crate::Event::Text("t1".into(), "hello".into()), &Default::default());
        run_scheduled(&mut a, &mut b, fx, "text typing");
        assert_eq!(b.board.as_ref().unwrap().get("t1").unwrap().text, "hello");
        a.dispatch(crate::Event::TextEnd, &Default::default());

        // 2. Create item (place rectangle).
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Rectangle)), &st);
        let mut fx = a.dispatch(crate::Event::PointerDown(ptr([50., 450.])), &Default::default());
        fx.extend(a.dispatch(crate::Event::PointerUp(ptr([50., 450.])), &Default::default()));
        run_scheduled(&mut a, &mut b, fx, "create rectangle");
        assert_eq!(b.board.as_ref().unwrap().items().len(), 6);

        // 3. Duplicate.
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Select)), &st);
        a.selection = vec!["r1".into()];
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Duplicate), &st);
        run_scheduled(&mut a, &mut b, fx, "duplicate");
        assert_eq!(b.board.as_ref().unwrap().items().len(), 7);

        // 4. Paste text -> creates text node.
        let fx = a.dispatch(crate::Event::Paste("pasted".into()), &Default::default());
        run_scheduled(&mut a, &mut b, fx, "paste");
        assert!(b.board.as_ref().unwrap().items().iter().any(|n| n.text == "pasted"));

        // 5. Delete.
        let pasted_id = a.board.as_ref().unwrap().items().iter().find(|n| n.text == "pasted").unwrap().id.clone();
        a.selection = vec![pasted_id.clone()];
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Delete), &st);
        run_scheduled(&mut a, &mut b, fx, "delete");
        assert!(b.board.as_ref().unwrap().get(&pasted_id).is_none());

        // 6. Group / Ungroup.
        a.selection = vec!["r1".into(), "r2".into()];
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Group), &st);
        run_scheduled(&mut a, &mut b, fx, "group");
        let grp = b.board.as_ref().unwrap().get("r1").unwrap().group.clone();
        assert!(grp.is_some() && grp == b.board.as_ref().unwrap().get("r2").unwrap().group);
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Ungroup), &st);
        run_scheduled(&mut a, &mut b, fx, "ungroup");
        assert_eq!(b.board.as_ref().unwrap().get("r1").unwrap().group, None);

        // 7. Z-order (BringToFront / SendToBack).
        a.selection = vec!["r1".into()];
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::BringToFront), &st);
        run_scheduled(&mut a, &mut b, fx, "bring to front");
        assert!(b.board.as_ref().unwrap().get("r1").unwrap().z > b.board.as_ref().unwrap().get("r2").unwrap().z);
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::SendToBack), &st);
        run_scheduled(&mut a, &mut b, fx, "send to back");
        assert!(b.board.as_ref().unwrap().get("r1").unwrap().z < b.board.as_ref().unwrap().get("r2").unwrap().z);

        // 8. Lock / Unlock.
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::ToggleLock), &st);
        run_scheduled(&mut a, &mut b, fx, "lock");
        assert!(b.board.as_ref().unwrap().get("r1").unwrap().locked);
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::ToggleLock), &st);
        run_scheduled(&mut a, &mut b, fx, "unlock");
        assert!(!b.board.as_ref().unwrap().get("r1").unwrap().locked);

        // 9. Align / Arrange.
        a.selection = vec!["r1".into(), "r2".into()];
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Arrange(crate::arrange::Layout::Left)), &st);
        run_scheduled(&mut a, &mut b, fx, "arrange");
        assert_eq!(b.board.as_ref().unwrap().get("r1").unwrap().x, b.board.as_ref().unwrap().get("r2").unwrap().x);

        // 10. Table edit (cell text).
        a.selection = vec!["tbl".into()];
        a.editing_table = Some("tbl".into());
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Table, "table:cell:0:0".into(), crate::ui::Value::Text("Updated".into())),
            &Default::default(),
        );
        run_scheduled(&mut a, &mut b, fx, "table cell edit");
        assert_eq!(b.board.as_ref().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "Updated");

        // 11. Undo / Redo.
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Undo), &st);
        run_scheduled(&mut a, &mut b, fx, "undo");
        assert_eq!(b.board.as_ref().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "A1");
        let st = a.ui_state(false, false);
        let fx = a.dispatch(crate::Event::Run(crate::action::Action::Redo), &st);
        run_scheduled(&mut a, &mut b, fx, "redo");
        assert_eq!(b.board.as_ref().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "Updated");

        // 12. Crop apply (CropRegion commit).
        a.selection = vec!["img".into()];
        a.crop_mode = true;
        a.crop_shape = ref_editor::CropShape::Ellipse;
        a.dispatch(crate::Event::PointerDown(ptr([520., 120.])), &Default::default());
        a.dispatch(crate::Event::PointerMove(ptr([640., 210.])), &Default::default());
        let fx = a.dispatch(crate::Event::PointerUp(ptr([640., 210.])), &Default::default());
        run_scheduled(&mut a, &mut b, fx, "crop apply");
        assert!(b.board.as_ref().unwrap().get("img").unwrap().crop.is_some());
        assert_eq!(b.board.as_ref().unwrap().get("img").unwrap().crop_shape, ref_editor::CropShape::Ellipse);
        a.crop_mode = false;

        // 13. Sketch recognition replace (DrawMode::Sketch -> recognized rectangle).
        a.selection.clear();
        let st = a.ui_state(false, false);
        a.dispatch(crate::Event::Run(crate::action::Action::Tool(crate::tool::Tool::Draw)), &st);
        a.draw_mode = crate::tool::DrawMode::Sketch;
        let count_before = b.board.as_ref().unwrap().items().len();
        let box_pts = [
            [700., 300.], [740., 300.], [780., 300.], [820., 300.],
            [820., 340.], [820., 380.], [820., 420.],
            [780., 420.], [740., 420.], [700., 420.],
            [700., 380.], [700., 340.], [702., 302.],
        ];
        a.dispatch(crate::Event::PointerDown(ptr(box_pts[0])), &Default::default());
        for &pt in &box_pts[1..box_pts.len() - 1] {
            a.dispatch(crate::Event::PointerMove(ptr(pt)), &Default::default());
        }
        let fx = a.dispatch(crate::Event::PointerUp(ptr(*box_pts.last().unwrap())), &Default::default());
        run_scheduled(&mut a, &mut b, fx, "sketch recognition");
        assert_eq!(b.board.as_ref().unwrap().items().len(), count_before + 1);
        assert!(
            b.board.as_ref().unwrap().items().iter().any(|n| {
                n.kind == ref_editor::Kind::Rectangle
                    && n.shape == Some(ref_editor::ShapeKind::Rectangle)
                    && (n.x - 700.).abs() < 20.
            }),
            "recognized sketch rectangle synced to peer"
        );
    }

    #[test]
    fn drag_release_orders_commit_before_idle_clear_under_throttled_scheduler_while_cancel_is_immediate() {
        const SEND_GAP_MS: u64 = 50;
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 100.;
        r1.height = 80.;
        let (mut a, mut b, _) = two_peers(vec![r1]);
        let node_a = a.device.node_id();

        struct FakeScheduler {
            send_due: bool,
            last_send_ms: u64,
        }
        impl FakeScheduler {
            fn on_effects(&mut self, effects: &[Effect]) {
                if effects.iter().any(|e| matches!(e, Effect::Items { .. } | Effect::View | Effect::Selection)) {
                    self.send_due = true;
                }
            }
            fn send_now(&mut self, now_ms: u64, core: &mut Core) -> (u64, Vec<Effect>) {
                if !self.send_due {
                    return (0, Vec::new());
                }
                let elapsed = now_ms.saturating_sub(self.last_send_ms);
                if elapsed < SEND_GAP_MS {
                    return (SEND_GAP_MS - elapsed, Vec::new());
                }
                self.send_due = false;
                let fx = core.send_pending();
                if !fx.is_empty() {
                    self.last_send_ms = now_ms;
                }
                (0, fx)
            }
        }
        let deliver = |effects: &[Effect], to: &mut Core| -> Vec<&'static str> {
            let mut order = Vec::new();
            for e in effects {
                match e {
                    Effect::Net(net::Out::Doc { bytes, .. }) => {
                        order.push("doc");
                        on_net(to, net::In::DocUpdate { board: "board-1".into(), node: node_a.clone(), bytes: bytes.clone() });
                    }
                    Effect::Net(net::Out::Presence { presence, .. }) => {
                        order.push(if presence.live.is_empty() { "presence:idle" } else { "presence:live" });
                        on_net(to, net::In::Presence { board: "board-1".into(), node: node_a.clone(), presence: presence.clone() });
                    }
                    _ => {}
                }
            }
            order
        };

        let mut sched = FakeScheduler { send_due: false, last_send_ms: 0 };

        // First edit at t=1000 flushes immediately and arms the 50 ms send gap.
        let fx = a.dispatch(crate::Event::PointerDown(ptr([150., 140.])), &Default::default());
        sched.on_effects(&fx);
        let fx = a.dispatch(crate::Event::PointerMove(ptr([190., 140.])), &Default::default());
        sched.on_effects(&fx);
        deliver(&fx, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 140.).abs() < 1e-6);
        let up1 = a.dispatch(crate::Event::PointerUp(ptr([190., 140.])), &Default::default());
        sched.on_effects(&up1);
        deliver(&up1, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 140.).abs() < 1e-6, "must not snap back before send_now");
        let (wait, flush1) = sched.send_now(1000, &mut a);
        assert_eq!(wait, 0);
        let order1 = deliver(&flush1, &mut b);
        assert_eq!(order1, vec!["doc", "presence:idle"]);
        assert!((b.board.as_ref().unwrap().committed("r1").unwrap().x - 140.).abs() < 1e-6);

        // Second drag released 10 ms later (t=1010, inside 50 ms gap):
        // PointerUp MUST NOT clear live prematurely; send_now waits 40 ms then emits Doc BEFORE idle Presence.
        let fx = a.dispatch(crate::Event::PointerDown(ptr([190., 140.])), &Default::default());
        sched.on_effects(&fx);
        let fx = a.dispatch(crate::Event::PointerMove(ptr([250., 140.])), &Default::default());
        sched.on_effects(&fx);
        deliver(&fx, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 200.).abs() < 1e-6);
        let up2 = a.dispatch(crate::Event::PointerUp(ptr([250., 140.])), &Default::default());
        sched.on_effects(&up2);
        let up2_order = deliver(&up2, &mut b);
        assert!(!up2_order.contains(&"presence:idle"), "release must not emit idle clear before commit flush: {up2_order:?}");
        assert!((b.render_item_by_id("r1").unwrap().x - 200.).abs() < 1e-6, "no snap-back during 50 ms send gap");

        let (wait, early) = sched.send_now(1010, &mut a);
        assert_eq!(wait, 40);
        assert!(early.is_empty());
        assert!((b.render_item_by_id("r1").unwrap().x - 200.).abs() < 1e-6);

        let (wait2, flush2) = sched.send_now(1010 + wait, &mut a);
        assert_eq!(wait2, 0);
        let order2 = deliver(&flush2, &mut b);
        assert_eq!(order2, vec!["doc", "presence:idle"]);
        assert!((b.render_item_by_id("r1").unwrap().x - 200.).abs() < 1e-6);
        assert!((b.board.as_ref().unwrap().committed("r1").unwrap().x - 200.).abs() < 1e-6);

        // Cancellation stays immediate even inside the 50 ms gap.
        a.dispatch(crate::Event::PointerDown(ptr([250., 140.])), &Default::default());
        let drag3 = a.dispatch(crate::Event::PointerMove(ptr([310., 140.])), &Default::default());
        deliver(&drag3, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 260.).abs() < 1e-6);
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        let cancel_order = deliver(&cancel, &mut b);
        assert!(cancel_order.contains(&"presence:idle"), "cancel must clear immediately");
        assert!((b.render_item_by_id("r1").unwrap().x - 200.).abs() < 1e-6);
    }

    #[test]
    fn three_peer_forwarded_unrelated_doc_does_not_drop_active_drag() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 60.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 300., 100.);
        r2.width = 80.;
        r2.height = 60.;

        // Build 3-peer mesh: Carol (observer), Alice (ed), Bob (rm).
        let mut m = guest_mesh();
        let board = Board::from_items("Shared", vec![r1, r2], 1).unwrap();
        let snap = board.snapshot().unwrap();
        let ver = board.version();
        m.me.board = Some(board);
        m.me.sync.sessions.get_mut("board-1").unwrap().sent = ver.clone();
        peer_up(&mut m.me, &m.ed); // Alice
        peer_up(&mut m.me, &m.rm); // Bob

        // Alice holds a live drag preview of r1 by (+70, 0).
        let alice_drag = crate::live::encode(&crate::live::LivePresence {
            preview: Some(crate::live::LivePreview::Move {
                ids: vec!["r1".into()],
                delta: [70., 0.],
                base_first: [100., 100.],
            }),
            draft: None,
                ink: None,
        });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: alice_drag, ..Default::default() },
        });
        assert!((m.me.render_item_by_id("r1").unwrap().x - 170.).abs() < 1e-6);

        // Bob edits r2 (different item) and Alice forwards Bob's DocUpdate to Carol (transport sender = Alice).
        let mut bob_board = Board::from_snapshot(&snap, 99).unwrap();
        let mut r2_edited = bob_board.committed("r2").unwrap().clone();
        r2_edited.x = 500.;
        bob_board.commit(ref_editor::Command::Put { items: vec![r2_edited] }).unwrap();
        let bob_bytes = bob_board.updates_since(&ver).unwrap();

        on_net(&mut m.me, net::In::DocUpdate {
            board: "board-1".into(),
            node: m.ed.clone(), // forwarded by Alice!
            bytes: bob_bytes,
        });
        assert_eq!(m.me.board.as_ref().unwrap().committed("r2").unwrap().x, 500., "Bob's edit applied");
        assert!(
            (m.me.render_item_by_id("r1").unwrap().x - 170.).abs() < 1e-6,
            "forwarded unrelated edit must NOT drop Alice's active drag preview"
        );

        // When Alice commits her matching drag on r1, Carol clears Alice's preview cleanly.
        let mut alice_board = Board::from_snapshot(&snap, 88).unwrap();
        let mut r1_committed = alice_board.committed("r1").unwrap().clone();
        r1_committed.x = 170.;
        alice_board.commit(ref_editor::Command::Put { items: vec![r1_committed] }).unwrap();
        let alice_bytes = alice_board.updates_since(&ver).unwrap();
        on_net(&mut m.me, net::In::DocUpdate {
            board: "board-1".into(),
            node: m.ed.clone(),
            bytes: alice_bytes,
        });
        assert_eq!(m.me.board.as_ref().unwrap().committed("r1").unwrap().x, 170.);
        assert!((m.me.render_item_by_id("r1").unwrap().x - 170.).abs() < 1e-6);
        assert!(
            !m.me.sync.sessions["board-1"].peer_live.contains_key(&m.ed),
            "matching commit clears Alice's preview"
        );
    }

    #[test]
    fn heartbeats_refresh_expiry_without_reordering_winners() {
        let mut m = guest_mesh();
        let (clock_core, clock) = crate::access::tests::core_with_clock(8);
        m.me.device = clock_core.device;
        let mut r1 = crate::library::item("u1", ref_editor::Kind::Rectangle, 10., 20.);
        r1.width = 50.;
        r1.height = 50.;
        m.me.board = Some(Board::from_items("Shared", vec![r1], 1).unwrap());
        peer_up(&mut m.me, &m.ed);
        peer_up(&mut m.me, &m.rm);

        let make_move = |dx: f64| {
            crate::live::encode(&crate::live::LivePresence {
                preview: Some(crate::live::LivePreview::Move {
                    ids: vec!["u1".into()],
                    delta: [dx, 0.],
                    base_first: [10., 20.],
                }),
                draft: None,
                ink: None,
            })
        };

        // At t=0: Editor A holds u1 at +40 (x=50), then Editor B holds u1 at +120 (x=130). B wins.
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(40.), ..Default::default() },
        });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.rm.clone(),
            presence: net::Presence { live: make_move(120.), ..Default::default() },
        });
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 130.);

        // At t=+2000ms: Editor A sends an identical 2 s heartbeat -> B must STILL win, while A's expiry refreshes.
        clock.set(clock.get() + 2_000);
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(40.), ..Default::default() },
        });
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 130., "unchanged heartbeat must not steal winner");

        // At t=+6500ms: B times out (6.5 s since t=0), while A is still alive (4.5 s since heartbeat at t=2s).
        clock.set(clock.get() + 4_500);
        tick(&mut m.me);
        assert_eq!(m.me.render_item_by_id("u1").unwrap().x, 50., "A stayed alive via heartbeat refresh");
    }

    #[test]
    fn teardown_restart_demotion_lock_and_selection_cap_invariants() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 100.;
        r1.height = 80.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 300., 100.);
        r2.width = 100.;
        r2.height = 80.;
        let mut conn = crate::library::item("c1", ref_editor::Kind::Connector, 200., 140.);
        conn.width = 100.;
        conn.height = 1.;
        conn.points = vec![[0., 0.], [100., 0.]];
        conn.start_binding = Some("r1".into());
        conn.end_binding = Some("r2".into());
        let mut vid = crate::library::item("v1", ref_editor::Kind::Video, 50., 300.);
        vid.width = 240.;
        vid.height = 140.;

        let make_move = |ids: Vec<&str>, base: [f64; 2], dx: f64| {
            crate::live::encode(&crate::live::LivePresence {
                preview: Some(crate::live::LivePreview::Move {
                    ids: ids.into_iter().map(str::to_owned).collect(),
                    delta: [dx, 0.],
                    base_first: base,
                }),
                draft: None,
                ink: None,
            })
        };

        // 1. B1: duplicate/oversized selection IDs are sanitized and bounded.
        let mut m = guest_mesh();
        m.me.board = Some(Board::from_items("Shared", vec![r1.clone(), r2.clone(), conn.clone(), vid.clone()], 1).unwrap());
        m.me.dispatch(crate::Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        peer_up(&mut m.me, &m.ed);
        let mut bloated_sel: Vec<String> = (0..500).map(|_| "r1".to_owned()).collect();
        bloated_sel.extend((0..300).map(|i| format!("extra-{i}")));
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence {
                selection: bloated_sel,
                live: make_move(vec!["r1"], [100., 100.], 80.),
                ..Default::default()
            },
        });
        let stored_sel = &m.me.sync.sessions["board-1"].presence[&m.ed].selection;
        assert_eq!(stored_sel.len(), crate::live::MAX_PEER_SELECTION_IDS);
        assert_eq!(stored_sel.iter().filter(|id| id.as_str() == "r1").count(), 1);
        let peer_sels = m.me.peer_selections();
        assert!(peer_sels.iter().any(|s| !s.marquee && (s.rect[0] - 180.).abs() < 1e-6));

        // 2. A2: media_badges follows remote preview geometry.
        m.me.media.playback.insert("v1".into(), crate::media::Playback { playing: true, time: 4.0, duration: 10.0, ..Default::default() });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(vec!["v1"], [50., 300.], 90.), ..Default::default() },
        });
        let badges = m.me.media_badges();
        assert_eq!(badges.len(), 1);
        assert!((badges[0].rect[0] - 140.).abs() < 1e-6, "media badge must follow preview x");

        // 3. A2: multi_selection_box, selection_anchor, and group_selection_overlay follow remote preview geometry.
        m.me.selection = vec!["r1".into(), "r2".into()];
        let st = m.me.ui_state(false, false);
        m.me.dispatch(crate::Event::Run(crate::action::Action::Group), &st);
        let orig_ov = m.me.group_selection_overlay().unwrap();
        // The group's box is its padded background (the rect its outline and handles sit on).
        let orig_multi = m.me.multi_selection_box().unwrap();
        for i in 0..4 {
            assert!((f64::from(orig_multi[i]) - orig_ov.screen_box[i]).abs() < 0.5, "group box is the handle frame: {orig_multi:?} vs {:?}", orig_ov.screen_box);
        }
        let orig_anchor = crate::panels::selection::selection_anchor(&m.me).unwrap().0;
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(vec!["r1"], [100., 100.], -50.), ..Default::default() },
        });
        assert!((m.me.multi_selection_box().unwrap()[0] - (orig_multi[0] - 50.)).abs() < 1e-3, "multi_selection_box must follow remote preview");
        assert!((crate::panels::selection::selection_anchor(&m.me).unwrap().0[0] - (orig_anchor[0] - 50.)).abs() < 1e-3, "selection_anchor must follow remote preview");
        let shifted_ov = m.me.group_selection_overlay().unwrap();
        assert_ne!(shifted_ov.corners, orig_ov.corners, "group overlay must follow remote preview");

        // 4. A6: locking an item locally while remotely dragged includes its bound connector in Effect::Items.
        m.me.selection = vec!["r1".into()];
        let st = m.me.ui_state(false, false);
        let lock_fx = m.me.dispatch(crate::Event::Run(crate::action::Action::ToggleLock), &st);
        let lock_changed = lock_fx.iter().find_map(|e| match e {
            Effect::Items { changed, .. } => Some(changed.clone()),
            _ => None,
        }).unwrap();
        assert!(lock_changed.contains(&"r1".to_owned()) && lock_changed.contains(&"c1".to_owned()), "lock_changed={lock_changed:?}");
        // Unlock again for subsequent checks.
        let st = m.me.ui_state(false, false);
        m.me.dispatch(crate::Event::Run(crate::action::Action::ToggleLock), &st);

        // 5. A1: transport restart clears peer_live/remote_previews and emits Effect::Items including bound connector.
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(vec!["r1"], [100., 100.], 60.), ..Default::default() },
        });
        assert!((m.me.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6);
        let restart_fx = restart_board_transport(&mut m.me, "board-1");
        assert!(restart_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()) && changed.contains(&"c1".to_owned()))));
        assert!((m.me.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);

        // 6. A1: Editor -> Viewer demotion prunes unwritable peer_live on BOTH owner (`broadcast`)
        // and guest (`apply_records`) and emits Effect::Items including bound connector.
        m.owner.board = Some(Board::from_items("Shared", vec![r1.clone(), r2.clone(), conn.clone()], 1).unwrap());
        peer_up(&mut m.owner, &m.ed);
        peer_up(&mut m.me, &m.ed);
        let live_drag = make_move(vec!["r1"], [100., 100.], 65.);
        on_net(&mut m.owner, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: live_drag.clone(), ..Default::default() },
        });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: live_drag, ..Default::default() },
        });
        assert!((m.owner.render_item_by_id("r1").unwrap().x - 165.).abs() < 1e-6);
        assert!((m.me.render_item_by_id("r1").unwrap().x - 165.).abs() < 1e-6);
        let owner_demote_fx = access::set_guest_role(&mut m.owner, "board-1", &m.ed, Role::Viewer).unwrap();
        assert!(owner_demote_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()) && changed.contains(&"c1".to_owned()))));
        assert!((m.owner.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);
        let rec_bytes = serde_json::to_vec(&serde_json::json!({ "record": access::record(&m.owner, "board-1").unwrap() })).unwrap();
        let me_demote_fx = on_net(&mut m.me, net::In::Access {
            board: "board-1".into(),
            node: m.owner.device.node_id(),
            bytes: rec_bytes,
        });
        assert!(me_demote_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()) && changed.contains(&"c1".to_owned()))));
        assert!((m.me.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);

        // 7. B7: sign-out clears active session and emits Effect::Items including bound connector.
        let _ = access::set_guest_role(&mut m.owner, "board-1", &m.ed, Role::Editor).unwrap();
        let rec_bytes = serde_json::to_vec(&serde_json::json!({ "record": access::record(&m.owner, "board-1").unwrap() })).unwrap();
        on_net(&mut m.me, net::In::Access { board: "board-1".into(), node: m.owner.device.node_id(), bytes: rec_bytes });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: make_move(vec!["r1"], [100., 100.], 75.), ..Default::default() },
        });
        assert!((m.me.render_item_by_id("r1").unwrap().x - 175.).abs() < 1e-6);
        let signout_fx = crate::auth::sign_out(&mut m.me);
        assert!(signout_fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".to_owned()) && changed.contains(&"c1".to_owned()))));
        assert!((m.me.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);
    }

    #[test]
    fn import_batch_and_adjust_popover_close_emit_cleared_presence() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 60.;
        let mut img = crate::library::item("img", ref_editor::Kind::Image, 300., 100.);
        img.width = 200.;
        img.height = 150.;
        img.asset = Some("a".repeat(64));

        let (mut a, mut b, _) = two_peers(vec![r1, img]);

        // 1. A4: Local slider preview cleared by incoming DocUpdate (`Board::import_batch`) emits idle Presence.
        a.selection = vec!["r1".into()];
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Properties, "properties:angle".into(), crate::ui::Value::Number(30.)),
            &Default::default(),
        );
        assert!(!last_presence(&fx).unwrap().live.is_empty());
        // Peer B commits an unrelated edit and sends DocUpdate to A.
        let mut img_b = b.board.as_ref().unwrap().committed("img").unwrap().clone();
        img_b.x = 340.;
        b.board.as_mut().unwrap().commit(ref_editor::Command::Put { items: vec![img_b] }).unwrap();
        let bytes = b.board.as_ref().unwrap().updates_since(&b.sync.sessions["board-1"].sent).unwrap();
        let import_fx = a.dispatch(
            crate::Event::Net(net::In::DocUpdate { board: "board-1".into(), node: b.device.node_id(), bytes }),
            &Default::default(),
        );
        let cleared = last_presence(&import_fx).expect("import_batch clearing preview must emit Presence");
        assert!(cleared.live.is_empty(), "cleared presence must carry empty live bytes");

        // 2. A4: Dismissing Adjust Color popover by clicking empty canvas after dragging back to 0 (no-op)
        // overwrites handle_pointer's stale Presence with live: [].
        a.selection = vec!["img".into()];
        a.popover = Some("sel:adjust:popover".into());
        let fx = a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Selection, "sel:adjust:exposure".into(), crate::ui::Value::Number(0.5)),
            &Default::default(),
        );
        assert!(!last_presence(&fx).unwrap().live.is_empty());
        // Return slider to 0.0 (preview still present in board.preview, committed unchanged) then click empty canvas.
        a.dispatch(
            crate::Event::Ui(crate::ui::Panel::Selection, "sel:adjust:exposure".into(), crate::ui::Value::Number(0.0)),
            &Default::default(),
        );
        let dismiss_fx = a.dispatch(crate::Event::PointerDown(ptr([10., 10.])), &Default::default());
        let dismiss_p = last_presence(&dismiss_fx).expect("dismiss must emit Presence");
        assert!(dismiss_p.live.is_empty(), "dismissed Adjust Color popover must not leave stale live bytes");
    }

    #[test]
    fn pen_stroke_live_draft_clears_on_cancel_and_is_held_across_commit() {
        use crate::tool::{DrawMode, Tool};
        enum End { Escape, ToolSwitch, Release }
        for style in [ref_editor::StrokeStyle::Solid, ref_editor::StrokeStyle::Sketchy] {
            for end in [End::Escape, End::ToolSwitch, End::Release] {
                let (mut a, _b, _) = two_peers(vec![]);
                let st = a.ui_state(false, false);
                a.dispatch(crate::Event::Run(crate::Action::DrawMode(DrawMode::Pen)), &st);
                let slot = DrawMode::Pen.slot();
                a.tool_defaults.insert(slot.into(), crate::tool::ToolStyleDefaults {
                    stroke_style: style,
                    ..crate::tool::ToolStyleDefaults::for_slot(slot)
                });
                a.dispatch(crate::Event::PointerDown(ptr([100., 100.])), &Default::default());
                let moved = a.dispatch(crate::Event::PointerMove(ptr([160., 130.])), &Default::default());
                assert!(!last_presence(&moved).expect("move sends presence").live.is_empty(), "{style:?}");
                let st = a.ui_state(false, false);
                let fx = match end {
                    End::Escape => a.dispatch(crate::Event::Key(crate::keys::parse("escape").unwrap()), &st),
                    End::ToolSwitch => a.dispatch(crate::Event::Run(crate::Action::Tool(Tool::Select)), &st),
                    End::Release => a.dispatch(crate::Event::PointerUp(ptr([200., 150.])), &Default::default()),
                };
                let live = last_presence(&fx).expect("the end of the stroke sends presence").live;
                let held = a.sync.sessions["board-1"].held_live.is_some();
                if matches!(end, End::Release) {
                    assert_eq!(a.board.as_ref().unwrap().items().len(), 1, "{style:?}");
                    assert!(held && !live.is_empty(), "{style:?}: draft held until the doc is sent");
                } else {
                    assert!(!held && live.is_empty(), "{style:?}: cancelled draft cleared on peers");
                }
            }
        }
    }

    #[test]
    fn held_live_clears_cancel_with_pending_edit_and_keeps_earlier_commit_across_overlap() {
        const SEND_GAP_MS: u64 = 50;
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 80.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 300., 100.);
        r2.width = 80.;
        r2.height = 80.;
        let (mut a, mut b, _) = two_peers(vec![r1, r2]);
        let node_a = a.device.node_id();
        struct FakeScheduler {
            send_due: bool,
            last_send_ms: u64,
        }
        impl FakeScheduler {
            fn on_effects(&mut self, effects: &[Effect]) {
                if effects.iter().any(|e| matches!(e, Effect::Items { .. } | Effect::View | Effect::Selection)) {
                    self.send_due = true;
                }
            }
            fn send_now(&mut self, now_ms: u64, core: &mut Core) -> (u64, Vec<Effect>) {
                if !self.send_due {
                    return (0, Vec::new());
                }
                let elapsed = now_ms.saturating_sub(self.last_send_ms);
                if elapsed < SEND_GAP_MS {
                    return (SEND_GAP_MS - elapsed, Vec::new());
                }
                self.send_due = false;
                let fx = core.send_pending();
                if !fx.is_empty() {
                    self.last_send_ms = now_ms;
                }
                (0, fx)
            }
        }
        let deliver = |effects: &[Effect], peer: &mut Core| -> Vec<&'static str> {
            let mut order = Vec::new();
            for e in effects {
                match e {
                    Effect::Net(net::Out::Doc { board, bytes, .. }) => {
                        order.push("doc");
                        on_net(peer, net::In::DocUpdate { board: board.clone(), node: node_a.clone(), bytes: bytes.clone() });
                    }
                    Effect::Net(net::Out::Presence { board, presence }) => {
                        order.push(if presence.live.is_empty() { "presence:idle" } else { "presence:live" });
                        on_net(peer, net::In::Presence { board: board.clone(), node: node_a.clone(), presence: presence.clone() });
                    }
                    _ => {}
                }
            }
            order
        };
        let mut sched = FakeScheduler { send_due: false, last_send_ms: 0 };

        // Establish a recent flush at t=1000 so subsequent edits stay inside the 50 ms send gap.
        let mut r2_nudge = a.board.as_ref().unwrap().committed("r2").unwrap().clone();
        r2_nudge.y = 105.;
        a.board.as_mut().unwrap().commit(ref_editor::Command::Put { items: vec![r2_nudge] }).unwrap();
        sched.send_due = true;
        let (wait, flush0) = sched.send_now(1000, &mut a);
        assert_eq!(wait, 0);
        deliver(&flush0, &mut b);

        // 1. Unrelated edit pending (has_unsent == true) inside the 50 ms gap:
        //    starting and cancelling a drag on r1 MUST clear immediately (commit_rev did not change).
        a.selection = vec!["r2".into()];
        let st = a.ui_state(false, false);
        let nudge_fx = a.dispatch(crate::Event::Run(crate::Action::Nudge(0, 5)), &st);
        sched.on_effects(&nudge_fx);
        let (wait, _) = sched.send_now(1005, &mut a);
        assert!(wait > 0, "unrelated nudge must be held inside send gap");

        let fx = a.dispatch(crate::Event::PointerDown(ptr([140., 140.])), &Default::default());
        sched.on_effects(&fx);
        let drag = a.dispatch(crate::Event::PointerMove(ptr([200., 140.])), &Default::default());
        deliver(&drag, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6);
        let cancel = a.dispatch(crate::Event::PointerCancel, &Default::default());
        let cancel_order = deliver(&cancel, &mut b);
        assert!(cancel_order.contains(&"presence:idle"), "cancel with pending unrelated edit must clear immediately");
        assert!((b.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);

        // Flush the pending nudge at t=1050 to start a clean 50 ms window.
        let (wait, flush1) = sched.send_now(1050, &mut a);
        assert_eq!(wait, 0);
        deliver(&flush1, &mut b);

        // 2. Overlapping gestures inside the 50 ms gap:
        //    commit r1 (+60 px), then drag r2 (+50 px) before Out::Doc flushes.
        //    r1 MUST stay at 160 on Peer B (never snap back to 100) while r2 moves to 350!
        a.dispatch(crate::Event::PointerDown(ptr([140., 140.])), &Default::default());
        let drag_r1 = a.dispatch(crate::Event::PointerMove(ptr([200., 140.])), &Default::default());
        deliver(&drag_r1, &mut b);
        let up_r1 = a.dispatch(crate::Event::PointerUp(ptr([200., 140.])), &Default::default());
        sched.on_effects(&up_r1);
        deliver(&up_r1, &mut b);
        assert!((b.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6);

        a.dispatch(crate::Event::PointerDown(ptr([340., 150.])), &Default::default());
        let drag_r2 = a.dispatch(crate::Event::PointerMove(ptr([390., 150.])), &Default::default());
        deliver(&drag_r2, &mut b);
        assert!(
            (b.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6,
            "earlier held commit r1 must not snap back when overlapping r2 drag begins"
        );
        assert!((b.render_item_by_id("r2").unwrap().x - 350.).abs() < 1e-6);

        // Cancelling r2 clears r2 immediately while keeping r1 held at 160.
        let cancel_r2 = a.dispatch(crate::Event::PointerCancel, &Default::default());
        deliver(&cancel_r2, &mut b);
        assert!((b.render_item_by_id("r2").unwrap().x - 300.).abs() < 1e-6, "cancelled r2 snaps back immediately");
        assert!((b.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6, "held r1 stays intact after r2 cancel");

        // Flush at t=1100 delivers Doc before idle Presence and settles r1 cleanly.
        let (wait, flush2) = sched.send_now(1100, &mut a);
        assert_eq!(wait, 0);
        let order = deliver(&flush2, &mut b);
        assert_eq!(order, vec!["doc", "presence:idle"]);
        assert!((b.board.as_ref().unwrap().committed("r1").unwrap().x - 160.).abs() < 1e-6);
        assert!((b.render_item_by_id("r1").unwrap().x - 160.).abs() < 1e-6);
    }

    #[test]
    fn selected_group_cache_not_poisoned_by_remote_preview_after_cancel() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 60.;
        r1.group = Some("g1".into());
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 220., 100.);
        r2.width = 80.;
        r2.height = 60.;
        r2.group = Some("g1".into());
        let mut m = guest_mesh();
        let board = Board::from_items("Shared", vec![r1, r2], 1).unwrap();
        m.me.board = Some(board);
        m.me.viewport = [0., 0., 1200., 800.];
        m.me.camera.zoom = 1.0;
        peer_up(&mut m.me, &m.ed);

        // Peer drags r1 +200 px while local user selects the group and queries ui_state (selected_group_locked).
        let remote_drag = crate::live::encode(&crate::live::LivePresence {
            preview: Some(crate::live::LivePreview::Move {
                ids: vec!["r1".into()],
                delta: [200., 0.],
                base_first: [100., 100.],
            }),
            draft: None,
                ink: None,
        });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: remote_drag, ..Default::default() },
        });
        m.me.selection = vec!["r1".into(), "r2".into()];
        let _ = m.me.ui_state(false, false);
        let during = m.me.group_selection_overlay().expect("group overlay during remote drag");
        assert!(
            (during.screen_box[0] - 220.).abs() < 1e-6 && (during.screen_box[2] - 160.).abs() < 1e-6,
            "during drag group box should span r2(220..300) and previewed r1(300..380), got {:?}",
            during.screen_box
        );

        // Remote peer cancels (board_rev unchanged): group frame MUST snap back to original 100..300!
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: Vec::new(), ..Default::default() },
        });
        let after = m.me.group_selection_overlay().expect("group overlay after remote cancel");
        assert!(
            (after.screen_box[0] - 100.).abs() < 1e-6 && (after.screen_box[2] - 200.).abs() < 1e-6,
            "after remote cancel group box must snap back to 100..300 (not poisoned), got {:?}",
            after.screen_box
        );
    }

    #[test]
    fn import_locking_previewed_item_drops_preview_and_invalidates_bound_connector() {
        let mut r1 = crate::library::item("r1", ref_editor::Kind::Rectangle, 100., 100.);
        r1.width = 80.;
        r1.height = 60.;
        let mut r2 = crate::library::item("r2", ref_editor::Kind::Rectangle, 400., 100.);
        r2.width = 80.;
        r2.height = 60.;
        let mut conn = crate::library::item("c1", ref_editor::Kind::Connector, 180., 130.);
        conn.points = vec![[0., 0.], [220., 0.]];
        conn.start_binding = Some("r1".into());
        conn.end_binding = Some("r2".into());

        let mut m = guest_mesh();
        let board = Board::from_items("Shared", vec![r1, r2, conn], 1).unwrap();
        let snap = board.snapshot().unwrap();
        let ver = board.version();
        m.me.board = Some(board);
        m.me.sync.sessions.get_mut("board-1").unwrap().sent = ver.clone();
        peer_up(&mut m.me, &m.ed);
        peer_up(&mut m.me, &m.rm);

        // Alice drags r1 (+90, 0).
        let drag = crate::live::encode(&crate::live::LivePresence {
            preview: Some(crate::live::LivePreview::Move {
                ids: vec!["r1".into()],
                delta: [90., 0.],
                base_first: [100., 100.],
            }),
            draft: None,
                ink: None,
        });
        on_net(&mut m.me, net::In::Presence {
            board: "board-1".into(),
            node: m.ed.clone(),
            presence: net::Presence { live: drag, ..Default::default() },
        });
        assert!((m.me.render_item_by_id("r1").unwrap().x - 190.).abs() < 1e-6);

        // Bob locks r1; Carol imports Bob's DocUpdate.
        let mut bob = Board::from_snapshot(&snap, 99).unwrap();
        let mut locked = bob.committed("r1").unwrap().clone();
        locked.locked = true;
        bob.commit(ref_editor::Command::Put { items: vec![locked] }).unwrap();
        let bytes = bob.updates_since(&ver).unwrap();
        let fx = on_net(&mut m.me, net::In::DocUpdate {
            board: "board-1".into(),
            node: m.rm.clone(),
            bytes,
        });
        assert!(!m.me.sync.sessions["board-1"].peer_live.contains_key(&m.ed), "locked item preview dropped");
        assert!((m.me.render_item_by_id("r1").unwrap().x - 100.).abs() < 1e-6);
        assert!(
            fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.contains(&"r1".into()) && changed.contains(&"c1".into()))),
            "import locking r1 must invalidate both r1 and bound connector c1: {fx:?}"
        );
    }

    fn image(id: &str, hash: &str) -> ref_editor::Node {
        let mut img = crate::tool::place(crate::tool::Tool::Rectangle, [0., 0.], 1.0, 0).unwrap();
        img.id = id.into();
        img.kind = ref_editor::Kind::Image;
        img.asset = Some(hash.into());
        img
    }

    #[test]
    fn sharing_keeps_pre_share_originals_pinned_and_guest_boards_pin_only_their_own() {
        let (held, remote) = ("aa".repeat(32), "bb".repeat(32));
        let mut owner = core(7);
        owner.access.token = Some("token".into());
        let _ = crate::library::create_fixture(&mut owner, "Local", vec![image("i1", &held), image("i2", &remote)]);
        let board = owner.board_id.clone().unwrap();
        owner.store.write(&crate::library::blob_path(Some(&board), &held).unwrap(), b"x").unwrap();
        assert_eq!(unreplicated_blobs(&owner), vec![held.clone(), remote.clone()]);
        let fx = host(&mut owner, &board);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        // Only this device holds `held` until a peer or Keeper confirms it.
        assert_eq!(pending_uploads_for(&owner, &board), vec![held.clone()]);
        assert_eq!(unreplicated_blobs(&owner), vec![held.clone()]);

        // A link guest not admitted yet (owner offline): the board's originals live elsewhere.
        let mut guest = core(8);
        let _ = crate::library::create_fixture(&mut guest, "Guest", vec![image("i2", &remote)]);
        let guest_board = guest.board_id.clone().unwrap();
        assert_eq!(unreplicated_blobs(&guest), vec![remote.clone()]);
        access::save_join_link(&guest, &guest_board, "https://miref.e18.us/b/x");
        assert!(unreplicated_blobs(&guest).is_empty());
    }
}

/// A collaborator's live pointer, placed on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerCursor {
    /// Name shown in the tag.
    pub name: String,
    /// Peer colour, the same as the peer's avatar.
    pub color: u32,
    /// Screen position of the arrow tip.
    pub at: [f64; 2],
    /// Dimmed while local chrome recedes during active drags (`11-board-working.html`).
    pub receded: bool,
}

/// A collaborator's live selection frame or marquee rectangle, placed on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerSelection {
    /// Name shown on the frame's corner tag.
    pub name: String,
    /// Peer colour, the same as the peer's avatar and cursor.
    pub color: u32,
    /// Screen-space bounding box `[x, y, width, height]`.
    pub rect: [f64; 4],
    /// True when this box represents a live drag-marquee rather than selected items.
    pub marquee: bool,
}

/// A collaborator's live ephemeral draft (drawing stroke, connector, crop outline, shaped marquee, or overflow ghost box).
#[derive(Clone, Debug, PartialEq)]
pub struct PeerDraft {
    /// Peer colour (`0xrrggbbaa`), matching the peer's avatar and cursor.
    pub color: u32,
    /// Draft geometry in world coordinates.
    pub kind: PeerDraftKind,
}

/// Geometry of a collaborator's live ephemeral draft in world coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum PeerDraftKind {
    /// Freehand pen, highlighter, sketch or straight-line stroke in progress. `ink` carries the
    /// pressures (one per point) and outline of a Pen ink stroke; draw it with `ink::contours`.
    Stroke { points: Vec<[f64; 2]>, width: f32, highlighter: bool, ink: Option<(Vec<u8>, ref_editor::Ink)> },
    /// New connector being dragged from a source item.
    Connector { from: [f64; 2], to: [f64; 2] },
    /// Crop region draft in crop mode.
    Crop(crate::select::Marquee),
    /// Shaped marquee (ellipse or lasso) in progress.
    Marquee(crate::select::Marquee),
    /// Moved union box when a peer transforms more than `MAX_PREVIEW_ITEMS` items at once.
    GhostBox([f64; 4]),
}

impl PeerDraftKind {
    /// Ink ghost of a peer's Pen stroke: the origin (first point, world) and the contours relative to
    /// it, computed exactly as the drawing peer's `InkBuilder` does. `None` for other drafts or when
    /// the geometry is degenerate (draw the plain polyline then).
    pub fn ink_contours(&self) -> Option<([f64; 2], Vec<Vec<[f32; 2]>>)> {
        let Self::Stroke { points, width, highlighter: false, ink: Some((pressures, ink)) } = self else {
            return None;
        };
        let origin = *points.first()?;
        let local: Vec<[f64; 2]> = points.iter().map(|p| [p[0] - origin[0], p[1] - origin[1]]).collect();
        let contours = crate::ink::contours(&local, Some(pressures), f64::from(*width), ink);
        (!contours.is_empty()).then_some((origin, contours))
    }
}

impl crate::Core {
    /// Return `item` overlaid with any active remote peer live preview for canvas rendering.
    ///
    /// Respects locked items, local preview precedence, slideshow/access gates, and ignores
    /// items that do not exist in the board.
    pub fn render_item<'a>(&'a self, item: &'a ref_editor::Node) -> std::borrow::Cow<'a, ref_editor::Node> {
        if self.waiting_for_access() || self.modes.slideshow.is_some() || item.locked {
            return std::borrow::Cow::Borrowed(item);
        }
        let Some(board) = self.board.as_ref() else {
            return std::borrow::Cow::Borrowed(item);
        };
        let patch = self.board_id.as_deref()
            .and_then(|id| self.sync.sessions.get(id))
            .and_then(|session| session.remote_previews.get(&item.id))
            .filter(|_| !board.has_local_preview(&item.id));
        let mut rendered = match patch {
            Some(patch) => std::borrow::Cow::Owned(crate::live::apply_resolved(item, patch, |id| {
                board.committed(id).map(|n| [n.x, n.y])
            })),
            None => std::borrow::Cow::Borrowed(item),
        };
        if self.erase_hover() == Some(item.id.as_str()) && self.caps.edit && !read_only(self) {
            rendered.to_mut().opacity *= 0.25;
        }
        rendered
    }

    /// Look up an item by ID for canvas rendering, applying any active remote peer live preview.
    pub fn render_item_by_id<'a>(&'a self, id: &str) -> Option<std::borrow::Cow<'a, ref_editor::Node>> {
        let item = self.board.as_ref()?.get(id)?;
        Some(self.render_item(item))
    }

    /// Ephemeral live drafts (strokes, connectors, crop outlines, shaped marquees, overflow ghost boxes)
    /// of peers on the open board, in world coordinates.
    pub fn peer_drafts(&self) -> Vec<PeerDraft> {
        if self.waiting_for_access() || self.modes.slideshow.is_some() {
            return Vec::new();
        }
        let Some(board_id) = self.board_id.as_deref() else { return Vec::new() };
        let Some(session) = self.sync.sessions.get(board_id) else { return Vec::new() };
        let mut out = Vec::new();
        for (index, (node, peer)) in session.peers.iter().enumerate() {
            let Some((_, _, live)) = session.peer_live.get(node) else { continue };
            let color = peer_color(index, peer);
            if let Some(crate::live::LivePreview::GhostBox(rect)) = &live.preview {
                out.push(PeerDraft { color, kind: PeerDraftKind::GhostBox(*rect) });
            }
            if let Some(draft) = &live.draft {
                let kind = match draft {
                    crate::live::LiveDraft::Stroke { points, width, highlighter } => {
                        PeerDraftKind::Stroke {
                            points: points.clone(),
                            width: *width,
                            highlighter: *highlighter,
                            ink: live.ink.as_ref().map(|tail| (tail.pressures.clone(), tail.ink)),
                        }
                    }
                    crate::live::LiveDraft::Connector { from, to } => {
                        PeerDraftKind::Connector { from: *from, to: *to }
                    }
                    crate::live::LiveDraft::Crop(m) => PeerDraftKind::Crop(m.into()),
                    crate::live::LiveDraft::Marquee(m) => PeerDraftKind::Marquee(m.into()),
                };
                out.push(PeerDraft { color, kind });
            }
        }
        out
    }

    /// Pointers of the peers on the open board, coloured like their avatars in the top bar.
    pub fn peer_cursors(&self) -> Vec<PeerCursor> {
        if self.waiting_for_access() || self.modes.slideshow.is_some() { return Vec::new(); }
        let Some(board) = self.board_id.as_deref() else { return Vec::new() };
        let Some(session) = self.sync.sessions.get(board) else { return Vec::new() };
        let receded = self.chrome_receded();
        session.peers.iter().enumerate().filter_map(|(index, (node, peer))| {
            let cursor = session.presence.get(node)?.cursor?;
            let name = if peer.name.trim().is_empty() { peer.email.trim() } else { peer.name.trim() };
            let color = peer_color(index, peer);
            Some(PeerCursor { name: name.into(), color, at: self.shown_camera().to_screen(cursor), receded })
        }).collect()
    }

    /// Selection frames and active marquee boxes of peers on the open board.
    pub fn peer_selections(&self) -> Vec<PeerSelection> {
        if self.waiting_for_access() || self.modes.slideshow.is_some() { return Vec::new(); }
        let Some(board_id) = self.board_id.as_deref() else { return Vec::new() };
        if self.board.is_none() { return Vec::new(); }
        let Some(session) = self.sync.sessions.get(board_id) else { return Vec::new() };
        let mut out = Vec::new();
        for (index, (node, peer)) in session.peers.iter().enumerate() {
            let Some(presence) = session.presence.get(node) else { continue };
            let name = if peer.name.trim().is_empty() { peer.email.trim() } else { peer.name.trim() };
            let color = peer_color(index, peer);
            if !presence.selection.is_empty() {
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(
                    presence.selection.len().min(crate::live::MAX_PEER_SELECTION_IDS),
                );
                let mut bounds: Option<[f64; 4]> = None;
                for id in &presence.selection {
                    if seen.len() >= crate::live::MAX_PEER_SELECTION_IDS {
                        break;
                    }
                    if !seen.insert(id.as_str()) {
                        continue;
                    }
                    let Some(item) = self.render_item_by_id(id) else { continue };
                    if !self.modes.shows(&item) {
                        continue;
                    }
                    let ext = crate::camera::item_extent(&item);
                    bounds = Some(bounds.map_or(ext, |cur| [
                        cur[0].min(ext[0]),
                        cur[1].min(ext[1]),
                        cur[2].max(ext[2]),
                        cur[3].max(ext[3]),
                    ]));
                }
                if let Some([x0, y0, x1, y1]) = bounds.filter(|e| e[2] > e[0] && e[3] > e[1]) {
                    let r = self.shown_camera().rect_to_screen([x0, y0, x1 - x0, y1 - y0]);
                    out.push(PeerSelection {
                        name: name.into(),
                        color,
                        rect: [r[0], r[1], r[2].max(1.0), r[3].max(1.0)],
                        marquee: false,
                    });
                }
            }
            if let Some([x, y, w, h]) = presence.drag_rect
                && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && (w > 0.0 || h > 0.0)
            {
                let r = self.shown_camera().rect_to_screen([x, y, w, h]);
                out.push(PeerSelection {
                    name: name.into(),
                    color,
                    rect: [r[0], r[1], r[2].max(1.0), r[3].max(1.0)],
                    marquee: true,
                });
            }
        }
        out
    }
}
