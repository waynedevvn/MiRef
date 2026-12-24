//! The signed-in account's boards on every device (docs/plans/2026-12-16-devsync.md §2.4–2.10).
//!
//! The open board is brought online by its own core ([`step`] from [`tick`]). The lead core lists the account's cards
//! and takes the closed boards one by one through the background job of `keep`. `sync/devsync.json` is shared by
//! every core of the process: it is read again before each change.

use crate::access::{self, SignedAccess};
use crate::hub::{self, Cmd};
use crate::i18n::tr;
use crate::keep::{self, BgState, Job};
use crate::{Core, Effect, auth, net, sync};
use ref_keep::account::{self, Card};
use ref_keep::record::Head;
use ref_keep::wire::{self, CardRow, FromKeeper, ToKeeper};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Shortest time between two lists asked for by the UI.
const LIST_GAP_MS: u64 = 30_000;
/// How often the open board is looked at, and the state shown for every board is worked out again.
const STEP_MS: u64 = 1_000;
const VIEW_MS: u64 = 5_000;
/// No answer to a card frame or a list within this: ask again.
const ANSWER_MS: u64 = 30_000;
/// After three refused cards in a row.
const CARD_PAUSE_MS: u64 = 5_000;
/// A background session that does not get its record and card accepted ends.
const SESSION_MS: u64 = 60_000;
/// How long the content of a board opened from another device may take.
const CONTENT_MS: u64 = 5 * 60_000;
/// How long a core that does not list itself waits for fresh counts after "over limit".
const JUDGE_MS: u64 = 3_000;
/// After a transfer: wait this long for the previous owner's device to name the new one in the old copy.
const HANDOVER_MS: u64 = 60_000;
/// Background jobs per board between two lists.
const MAX_RUNS: u8 = 3;

const SAVED: &str = "sync/devsync.json";

/// `sync/devsync.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// The first account that used devsync in this library.
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<SavedAccount>,
    /// Answers of other accounts to "save the boards that are not online yet to this account too?".
    claims: BTreeMap<String, bool>,
    /// Keep ids removed from this device only.
    hidden: BTreeSet<String>,
    boards: BTreeMap<String, SavedBoard>,
    /// The keeper's last `Hello` had everything devsync needs.
    supported: bool,
    /// Boards whose sharing was stopped before devsync are marked ([`mark_stopped`]).
    stopped_marked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedAccount {
    sub: String,
    email: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedBoard {
    /// Account key this device last wrote into the access record.
    #[serde(skip_serializing_if = "Option::is_none")]
    abk: Option<String>,
    /// The card this device last read or wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    card: Option<SavedCard>,
    /// Access revision of the card in the last list, for the tab that has the board open.
    #[serde(skip_serializing_if = "is_zero")]
    seen: u64,
    /// The user asked for a new online copy although the old one is gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    again: bool,
    /// Made here by [`open_remote`], and this device is not an owner yet: a read-only copy without own edits.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    joining: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedCard {
    keep: String,
    rev: u64,
    title_hash: String,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// A board of this account that is online but not on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteBoard {
    pub keep: [u8; 16],
    pub board: String,
    pub title: String,
    pub color: Option<String>,
    pub swatches: Vec<String>,
    pub updated_ms: u64,
}

/// The account's boards at the keeper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub active: u32,
    pub off: u32,
    pub limit: u32,
}

/// Where a local board stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LocalState {
    #[default]
    Online,
    Uploading,
    OnlyHere(Why),
}

/// The online saving status shared by the Library, toolbar and Share dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlineWord {
    Saved,
    Saving,
    OnlyHere,
    Offline,
    Off,
}

/// Why a board is only on this device.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    Limit,
    Cooldown,
    TooBig,
    InternetOff,
    Stopped,
    Gone,
    OtherAccount,
    SignIn,
    NeedsKey,
    NotMine,
    Problem(u8),
}

/// Boards without an access record wait for the user's word before a second account takes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimQuestion {
    /// The account these boards were used with so far.
    pub first_email: String,
}

/// How to delete an owned board that has an online copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteMode {
    /// Only from this device. The copy in the trash keeps what did not go online yet.
    DeviceOnly,
    OnlineToo,
}

/// What every tab shows (copied from the lead core, see `hub`). Panel tests fill it by hand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub(crate) enabled: bool,
    pub(crate) remote: Vec<RemoteBoard>,
    pub(crate) unreadable: usize,
    pub(crate) hidden: usize,
    pub(crate) counts: Option<Counts>,
    /// State per local board id; a board without an entry shows no mark.
    pub(crate) local: BTreeMap<String, LocalState>,
    pub(crate) claim: Option<ClaimQuestion>,
    pub(crate) opening: Option<[u8; 16]>,
    /// Local boards this account owns that have an online copy.
    pub(crate) online: std::collections::BTreeSet<String>,
    pub(crate) deleting: Option<String>,
}

/// The board of [`open_remote`] on its way here (lead only).
struct Opening {
    keep: [u8; 16],
    board: String,
    since: u64,
    /// It cannot even start. Said on the next tick, so that a tab that follows sees it begin and end.
    refused: bool,
}

/// An online copy being taken down before the local delete.
struct Deletion {
    board: String,
    since: u64,
    /// What the take-down replaced (see `keep::take_down_cancel`).
    marker: (bool, Option<String>),
    /// The transport was started for it.
    started: bool,
    /// It could not even start (see [`Opening::refused`]).
    refused: bool,
    /// What others changed since this device had the board open comes first: the trash must hold all of it.
    fetching: bool,
}

/// A `CardPut` without an answer.
struct Sent {
    board: String,
    rev: u64,
    title_hash: String,
    /// An empty card: the board is not this account's any more.
    delete: bool,
    /// The access revision in the card that makes this device an owner: saved once the card is accepted.
    join: Option<SignedAccess>,
    at: u64,
}

/// Device sync state kept by the core. Anything only the lead needs goes beside `view`.
#[derive(Default)]
pub struct State {
    pub(crate) view: View,
    /// The account and key everything here belongs to.
    who: Option<(String, Option<auth::AccountKey>)>,
    supported: Option<bool>,
    /// Lists: when one was asked for, the rows so far, when the last one was complete.
    asked: Option<u64>,
    last_ask: Option<u64>,
    rows: Vec<CardRow>,
    listed: Option<u64>,
    /// Cards of [`View::remote`], with their revision at the keeper.
    pub(crate) cards: BTreeMap<[u8; 16], (u64, Card)>,
    /// Closed boards that are not complete, and the one being worked on since when.
    queue: VecDeque<String>,
    job: Option<(String, u64)>,
    runs: BTreeMap<String, u8>,
    puts: BTreeMap<[u8; 16], Sent>,
    gets: BTreeMap<String, u64>,
    /// Refused cards in a row, and no card frame before that time.
    tries: BTreeMap<String, (u8, u64)>,
    /// Boards the keeper (or the size check) refused; not tried again by themselves.
    refused: BTreeMap<String, Why>,
    /// Record 1 was sent by this core.
    founding: BTreeSet<String>,
    /// "Over limit" came: fresh counts tell whether it is the board or the account.
    judge: BTreeMap<String, u64>,
    /// Open boards whose copy named by a card was looked for.
    probed: BTreeSet<String>,
    /// When this account's board was first seen on the previous owner's copy.
    handover: BTreeMap<String, u64>,
    opening: Option<Opening>,
    deletion: Option<Deletion>,
    /// When the keeper's card of a board this device joins was last read, while the keep record is ahead of it.
    looked: BTreeMap<String, u64>,
    next_step: u64,
    pub(crate) next_view: u64,
}

// ---------- small helpers ----------

fn load(core: &Core) -> Saved {
    core.store.read(SAVED).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Change the saved state: read again first, other cores write it too.
fn change(core: &Core, edit: impl FnOnce(&mut Saved)) {
    let before = load(core);
    let mut saved = before.clone();
    edit(&mut saved);
    if saved != before && let Ok(bytes) = serde_json::to_vec(&saved) {
        let _ = core.store.write(SAVED, &bytes);
    }
}

fn saved_board(core: &Core, board: &str) -> SavedBoard {
    load(core).boards.remove(board).unwrap_or_default()
}

fn set_card(core: &Core, board: &str, card: Option<SavedCard>) {
    change(core, |s| {
        if card.is_some() || s.boards.contains_key(board) {
            s.boards.entry(board.into()).or_default().card = card;
        }
    });
}

/// The account key this device last wrote into the board's access record.
pub(crate) fn remembered_entry(core: &Core, board: &str) -> Option<String> {
    cut!();
    saved_board(core, board).abk
}

pub(crate) fn remember_entry(core: &Core, board: &str, key: &str) {
    cut!();
    change(core, |s| s.boards.entry(board.into()).or_default().abk = Some(key.into()));
}

fn hex(bytes: &[u8]) -> String {
    ref_keep::encode_hex(bytes)
}

fn title_hash(title: &str) -> String {
    hex(&blake3::hash(title.as_bytes()).as_bytes()[..16])
}

fn account_id(user: &auth::User) -> String {
    if user.sub.is_empty() { user.email.trim().to_lowercase() } else { user.sub.clone() }
}

fn same_account(saved: &SavedAccount, user: &auth::User) -> bool {
    if saved.sub.is_empty() || user.sub.is_empty() {
        saved.email.eq_ignore_ascii_case(user.email.trim())
    } else {
        saved.sub == user.sub
    }
}

fn account_key(core: &Core) -> Option<[u8; 32]> {
    core.auth.user.as_ref()?;
    core.auth.account_key.as_ref().map(|k| k.key)
}

fn supported(core: &Core) -> bool {
    core.caps.library && core.devsync.supported.unwrap_or_else(|| load(core).supported) && keep::keeper_available(core)
}

/// Everything automatic needs this: a supported keeper, a signed-in account and its key.
fn ready(core: &Core) -> bool {
    account_key(core).is_some() && supported(core)
}

fn exists(core: &Core, board: &str) -> bool {
    core.board_id.as_deref() == Some(board) || core.store.exists(&format!("boards/{board}/doc.loro"))
}

pub(crate) fn has_default_online_boards(core: &Core) -> bool {
    core.store.list("boards").into_iter().any(|board| {
        sync::valid_board_id(&board)
            && !crate::library::is_page_import_staging(&board)
            && exists(core, &board)
            && sync::config(core, &board).keep.is_none()
            && !keep::found_blocked(core, &board)
            && access::join_link(core, &board).is_none()
            && match access::record(core, &board) {
                Some(rec) => access::is_owner(&rec, &core.device.node_id()) && !keep::is_kept(core, &board),
                None => !keep::holds(core, &board),
            }
    })
}

fn is_open(core: &Core, board: &str) -> bool {
    core.board_id.as_deref() == Some(board)
}

fn now(core: &Core) -> u64 {
    core.device.now_ms()
}

// ---------- which boards, and why not ----------

/// Whether `board` is this account's (plan 2.4 and 2.10).
fn mine(core: &Core, board: &str) -> Result<(), Why> {
    let user = core.auth.user.as_ref().ok_or(Why::SignIn)?;
    if let Some(rec) = access::record(core, board) {
        if !access::is_owner(&rec, &core.device.node_id()) { return Err(Why::NotMine); }
        return if access::owned_by_account(core, &rec.body) { Ok(()) } else { Err(Why::OtherAccount) };
    }
    // A guest that is not admitted yet.
    if access::join_link(core, board).is_some() || keep::holds(core, board) { return Err(Why::NotMine); }
    let saved = load(core);
    let first = saved.account.as_ref().is_none_or(|a| same_account(a, user));
    if first || saved.claims.get(&account_id(user)) == Some(&true) { Ok(()) } else { Err(Why::OtherAccount) }
}

/// Why no automatic step may touch the board.
fn blocked(core: &Core, board: &str) -> Option<Why> {
    if let Err(why) = mine(core, board) { return Some(why); }
    if crate::akey::needs_sign_in(core) { return Some(Why::SignIn); }
    if account_key(core).is_none() { return Some(Why::NeedsKey); }
    // Sharing stopped, "never", or its online copy switched off.
    if keep::found_blocked(core, board) { return Some(Why::Stopped); }
    if keep::gone(core, board) && !saved_board(core, board).again { return Some(Why::Gone); }
    (!keep::allowed(core, board)).then_some(Why::InternetOff)
}

/// The account has no room for another board.
fn account_full(core: &Core) -> Option<Why> {
    let c = core.devsync.view.counts?;
    if c.active >= c.limit { Some(Why::Limit) } else if c.off >= c.limit { Some(Why::Cooldown) } else { None }
}

/// The online copy the last list had of a board that came to this device since (say from a peer).
fn listed_copy(core: &Core, board: &str) -> Option<[u8; 16]> {
    core.devsync.view.remote.iter().find(|r| r.board == board).map(|r| r.keep)
}

fn needs_copy(core: &Core, board: &str) -> bool {
    !keep::is_kept(core, board) || keep::gone(core, board) || keep::foreign_copy(core, board)
}

/// What a closed board still needs; `None` when it is complete.
fn todo(core: &mut Core, board: &str) -> Option<Job> {
    if access::can_join(core, board) {
        if keep::is_kept(core, board) { return Some(Job::Session); }
        let keep = saved_board(core, board).card.and_then(|c| ref_keep::decode_hex_exact::<16>(&c.keep).ok())?;
        return Some(Job::Join(keep));
    }
    if access::record(core, board).is_none() || needs_copy(core, board) || keep::turning_on(core, board) {
        return Some(Job::Upload);
    }
    if keep::unsent(core, board) && keep::problem(core, board) == 0 { return Some(Job::Upload); }
    let complete = !access::needs_account_link(core, board) && keep::in_step(core, board) && card_current(core, board);
    (!complete).then_some(Job::Session)
}

/// The card this device last read or wrote says what the board says now.
fn card_current(core: &Core, board: &str) -> bool {
    let (Some(rec), Some(keep), Some(card)) =
        (access::record(core, board), keep::keep_id(core, board), saved_board(core, board).card)
    else {
        return false;
    };
    card.keep == hex(&keep) && card.rev == rec.body.rev
        && card.title_hash == title_hash(&access::board_title(core, board))
}

fn standing(core: &Core, board: &str) -> LocalState {
    let turning_on = keep::turning_on(core, board);
    // Saving stopped by hand: the old online copy stays, but this device no longer updates it.
    if keep::online_off(core, board) && mine(core, board).is_ok() { return LocalState::OnlyHere(Why::Stopped); }
    if keep::is_kept(core, board) && !turning_on && !keep::gone(core, board) {
        let waits = !is_open(core, board) && !hub::open_elsewhere(core, board) && !keep::acked(core, board)
            && keep::problem(core, board) == 0 && !access::can_join(core, board) && blocked(core, board).is_none();
        return if waits { LocalState::Uploading } else { LocalState::Online };
    }
    if let Some(why) = blocked(core, board) { return LocalState::OnlyHere(why); }
    if turning_on || core.devsync.job.as_ref().is_some_and(|(b, _)| b == board) { return LocalState::Uploading; }
    if let Some(why) = account_full(core) { return LocalState::OnlyHere(why); }
    if let Some(why) = core.devsync.refused.get(board) { return LocalState::OnlyHere(why.clone()); }
    match keep::problem(core, board) {
        wire::REASON_SIGN_IN_NEEDED => LocalState::OnlyHere(Why::SignIn),
        wire::REASON_OVER_LIMIT => LocalState::OnlyHere(Why::TooBig),
        0 | wire::REASON_BUSY | wire::REASON_RATE_LIMITED | wire::REASON_NOT_KEPT => LocalState::Uploading,
        why => LocalState::OnlyHere(Why::Problem(why)),
    }
}

/// Work out what every tab shows (lead only). True when it changed.
fn update_view(core: &mut Core) -> bool {
    let mut view = core.devsync.view.clone();
    view.enabled = supported(core) && core.auth.user.is_some();
    view.local.clear();
    view.online.clear();
    view.claim = None;
    if supported(core) {
        let mut unclaimed = false;
        for board in core.store.list("boards") {
            if !sync::valid_board_id(&board) || crate::library::is_page_import_staging(&board) || !exists(core, &board) {
                continue;
            }
            if hub::open_elsewhere(core, &board) { keep::reload(core, &board); }
            let state = standing(core, &board);
            if mine(core, &board).is_ok() && keep::is_kept(core, &board) && !keep::gone(core, &board) {
                view.online.insert(board.clone());
            }
            unclaimed |= state == LocalState::OnlyHere(Why::OtherAccount) && access::record(core, &board).is_none();
            view.local.insert(board, state);
        }
        let saved = load(core);
        if let (true, Some(user), Some(first)) = (unclaimed, core.auth.user.as_ref(), saved.account)
            && !saved.claims.contains_key(&account_id(user))
        {
            view.claim = Some(ClaimQuestion { first_email: first.email });
        }
    } else {
        view.remote.clear();
        view.counts = None;
        (view.unreadable, view.hidden) = (0, 0);
    }
    let changed = view != core.devsync.view;
    core.devsync.view = view;
    changed
}

// ---------- the account's list ----------

fn send_list(core: &mut Core) -> Vec<Effect> {
    let Ok(frame) = wire::encode(&ToKeeper::Mine) else { return Vec::new() };
    let now = now(core);
    core.devsync.asked = Some(now);
    core.devsync.last_ask = Some(now);
    core.devsync.rows.clear();
    vec![Effect::Net(net::Out::KeepAccountSend { frame })]
}

/// The whole list is here: card by card, then the closed boards that are not complete.
fn on_list(core: &mut Core) -> Vec<Effect> {
    let rows = std::mem::take(&mut core.devsync.rows);
    let Some(ak) = account_key(core) else { return Vec::new() };
    let hidden = load(core).hidden;
    let mut effects = Vec::new();
    let (mut remote, mut cards) = (Vec::new(), BTreeMap::new());
    let (mut unreadable, mut hidden_here) = (0, 0);
    let mut seen = BTreeSet::new();
    for row in rows {
        seen.insert(hex(&row.keep));
        let Some(card) = open_card(&ak, &row) else {
            unreadable += 1;
            continue;
        };
        if exists(core, &card.board) {
            effects.extend(take_listed(core, row.keep, row.rev, &card));
        } else if hidden.contains(&hex(&row.keep)) {
            hidden_here += 1;
        } else if openable(core, &card) {
            remote.push(RemoteBoard {
                keep: row.keep,
                board: card.board.clone(),
                title: card.title.clone(),
                color: card.color.clone(),
                swatches: card.swatches.clone(),
                updated_ms: card.updated_ms,
            });
            cards.insert(row.keep, (row.rev, card));
        }
    }
    remote.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.title.cmp(&b.title)));
    // A card that is gone went with its online copy.
    let own: Vec<String> = load(core).boards.keys().filter(|b| mine(core, b).is_ok()).cloned().collect();
    change(core, |s| {
        for board in own {
            if let Some(b) = s.boards.get_mut(&board)
                && b.card.as_ref().is_some_and(|c| !seen.contains(&c.keep))
            {
                b.card = None;
            }
        }
    });
    let at = now(core);
    let state = &mut core.devsync;
    (state.view.remote, state.view.unreadable, state.view.hidden) = (remote, unreadable, hidden_here);
    state.cards = cards;
    state.runs.clear();
    state.refused.retain(|_, why| *why == Why::TooBig);
    state.listed = Some(at);
    core.devsync.next_view = 0;
    fill_queue(core);
    effects.push(Effect::View);
    effects
}

/// A card of the list that this account's key opens and that belongs to its keep id.
fn open_card(ak: &[u8; 32], row: &CardRow) -> Option<Card> {
    let card = account::open_card(ak, &row.keep, &row.card).ok()?;
    let keep = ref_keep::keys::keep_id(&ref_keep::keys::keep_salt(&card.board), &card.founder);
    (keep == row.keep && sync::valid_board_id(&card.board)).then_some(card)
}

fn records(card: &Card) -> Vec<SignedAccess> {
    card.access.iter().filter_map(|r| serde_json::from_str(r).ok()).collect()
}

/// A new device can become an owner through this card: the account's key is in its newest record, with no open
/// ownership offer.
fn openable(core: &Core, card: &Card) -> bool {
    access::join_base(core, &card.board, records(card)).is_some()
}

/// A listed card of a board that is on this device.
fn take_listed(core: &mut Core, keep: [u8; 16], rev: u64, card: &Card) -> Vec<Effect> {
    let board = card.board.as_str();
    if !is_open(core, board) {
        if hub::open_elsewhere(core, board) {
            // That tab holds the board's records: it asks for the card itself.
            change(core, |s| s.boards.entry(board.into()).or_default().seen = rev);
            return Vec::new();
        }
        keep::reload(core, board);
    }
    take_card(core, board, keep, rev, card, false)
}

/// Once per library: a board shared before and not shared now was stopped by its owner in a version without devsync.
/// Nobody in its old member list gets it back by an automatic step.
fn mark_stopped(core: &Core) {
    if load(core).stopped_marked { return; }
    let me = core.device.node_id();
    for board in core.store.list("boards") {
        if sync::valid_board_id(&board) && !sync::config(core, &board).lan && !keep::is_kept(core, &board)
            && access::record(core, &board).is_some_and(|r| access::is_owner(&r, &me))
        {
            keep::set_online_off(core, &board, true);
        }
    }
    change(core, |s| s.stopped_marked = true);
}

/// Every closed board that is not complete, newest first.
fn fill_queue(core: &mut Core) {
    let mut boards = crate::library::list(core);
    boards.sort_by_key(|b| std::cmp::Reverse(b.updated));
    core.devsync.queue.clear();
    for board in boards {
        if is_open(core, &board.id) || hub::open_elsewhere(core, &board.id) { continue; }
        keep::reload(core, &board.id);
        let joins = access::can_join(core, &board.id);
        if (joins || blocked(core, &board.id).is_none()) && todo(core, &board.id).is_some() {
            core.devsync.queue.push_back(board.id);
        }
    }
}

// ---------- cards (plan 2.9) ----------

/// Take over what a card of a local board knows. `rev` is its revision at the keeper. `lost`: a card of this device
/// was refused because of it, so its own newer records give way.
fn take_card(core: &mut Core, board: &str, keep: [u8; 16], rev: u64, card: &Card, lost: bool) -> Vec<Effect> {
    if card.board == board && access::can_join(core, board) { return take_join(core, board, keep, rev, card); }
    if card.board != board || account_key(core).is_none() || mine(core, board).is_err() { return Vec::new(); }
    let list = records(card);
    let saved = saved_board(core, board).card.filter(|c| c.keep == hex(&keep));
    let acked = saved.map_or(0, |c| c.rev);
    let mut effects = Vec::new();
    if access::card_forks(core, board, list.clone(), acked) {
        // The saved revision stays, so this device's card is refused and it comes here again with `lost`.
        if !lost { return effects; }
        match access::settle_lost(core, board, list, acked) {
            Ok(Some((fx, dropped))) => {
                effects.extend(fx);
                if dropped {
                    crate::panels::toasts::push_notice(core, tr("Sharing change not saved"),
                        tr("Your last sharing change was not saved because access was changed on another of your devices. Please do it again."));
                }
            }
            _ => return effects,
        }
    } else {
        match access::adopt_records(core, board, list.clone()) {
            Ok(fx) => effects.extend(fx),
            Err(_) => return effects,
        }
        // Not taken over: nothing may be built on that card.
        let newest = list.iter().map(|r| r.body.rev).max().unwrap_or(0);
        if access::record(core, board).is_none_or(|r| r.body.rev < newest) {
            // Another device's record left this one out of the owner's devices: join again from there.
            let left_out = access::join_base(core, board, list)
                .is_some_and(|r| !access::is_owner(&r, &core.device.node_id()));
            if left_out { effects.extend(take_join(core, board, keep, rev, card)); }
            return effects;
        }
    }
    set_card(core, board, Some(SavedCard { keep: hex(&keep), rev, title_hash: title_hash(&card.title) }));
    effects
}

/// Take over the newer access records of a card of a local board.
pub fn adopt_card(core: &mut Core, board: &str, card: &Card) -> Vec<Effect> {
    cut!();
    let keep = ref_keep::keys::keep_id(&ref_keep::keys::keep_salt(&card.board), &card.founder);
    let rev = records(card).iter().map(|r| r.body.rev).max().unwrap_or(0);
    take_card(core, board, keep, rev, card, false)
}

/// A card frame of `board` may go out now.
fn card_free(core: &Core, board: &str, keep: &[u8; 16]) -> bool {
    let now = now(core);
    let fresh = |at: u64| now.saturating_sub(at) < ANSWER_MS;
    !core.devsync.puts.get(keep).is_some_and(|s| fresh(s.at))
        && !core.devsync.gets.get(board).is_some_and(|at| fresh(*at))
        && core.devsync.tries.get(board).is_none_or(|(_, until)| *until <= now)
}

/// [`card_get`] for a newer access record that another owner device may have put there since: once a minute, because
/// the answer may be the same card.
fn look(core: &mut Core, board: &str) -> Vec<Effect> {
    let at = now(core);
    if core.devsync.looked.get(board).is_some_and(|l| at.saturating_sub(*l) < SESSION_MS) { return Vec::new(); }
    let effects = card_get(core, board);
    if !effects.is_empty() { core.devsync.looked.insert(board.into(), at); }
    effects
}

fn card_get(core: &mut Core, board: &str) -> Vec<Effect> {
    let Some(head) = keep::card_session(core, board) else { return Vec::new() };
    if !card_free(core, board, &head.keep_id) { return Vec::new(); }
    let at = now(core);
    core.devsync.gets.insert(board.into(), at);
    keep::send_frame(board, &ToKeeper::CardGet { keep: head.keep_id })
}

/// Send the board's card when the one at the keeper is older. The board must be open at the keeper.
pub fn card_put(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let Some(ak) = account_key(core).filter(|_| ready(core) && mine(core, board).is_ok()) else { return Vec::new() };
    let Some(head) = keep::card_session(core, board) else { return Vec::new() };
    if !card_free(core, board, &head.keep_id) || card_current(core, board) { return Vec::new(); }
    let Some(rec) = access::record(core, board) else { return Vec::new() };
    let base = saved_board(core, board).card.filter(|c| c.keep == hex(&head.keep_id)).map_or(0, |c| c.rev);
    // The keeper has a newer card: that one first.
    if base > rec.body.rev { return card_get(core, board); }
    send_card(core, board, &ak, &head, base, rec, None)
}

/// Send the card of `board` with `rec` as its newest access record.
fn send_card(core: &mut Core, board: &str, ak: &[u8; 32], head: &Head, base: u64, rec: SignedAccess,
    join: Option<SignedAccess>) -> Vec<Effect> {
    let title = access::board_title(core, board);
    let summary = crate::library::list(core).into_iter().find(|b| b.id == board);
    let (preview, updated) = summary.map(|b| (b.preview, b.updated)).unwrap_or_default();
    let mut log = access::history(core, board);
    log.retain(|r| r.body.rev < rec.body.rev);
    log.push(rec.clone());
    let card = Card {
        v: account::CARD_VERSION,
        board: board.into(),
        title: title.clone(),
        founder: head.founder,
        keeper: head.keeper.clone(),
        access: log.iter().filter_map(|r| serde_json::to_string(r).ok()).collect(),
        updated_ms: if updated == 0 { now(core) } else { updated },
        color: preview.color,
        swatches: preview.swatches,
    };
    let card = account::seal_card(ak, &head.keep_id, &card);
    let at = now(core);
    if card.len() > account::MAX_CARD_BYTES {
        core.devsync.tries.insert(board.into(), (0, at + 10 * 60_000));
        return Vec::new();
    }
    core.devsync.puts.insert(head.keep_id, Sent {
        board: board.into(), rev: rec.body.rev, title_hash: title_hash(&title), delete: false, join, at,
    });
    keep::send_frame(board, &ToKeeper::CardPut { keep: head.keep_id, base, rev: rec.body.rev, card })
}

/// The board went to another account: delete the card this account has for it.
pub(crate) fn card_delete(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if core.auth.user.is_none() { return Vec::new(); }
    let Some(rec) = access::record(core, board).filter(|r| !access::owned_by_account(core, &r.body)) else {
        return Vec::new();
    };
    let Some(saved) = saved_board(core, board).card else { return Vec::new() };
    let Some(head) = keep::card_session(core, board).filter(|h| hex(&h.keep_id) == saved.keep) else { return Vec::new() };
    let at = now(core);
    let rev = rec.body.rev.max(saved.rev);
    core.devsync.puts.insert(head.keep_id, Sent { board: board.into(), rev, title_hash: String::new(), delete: true, join: None, at });
    keep::send_frame(board, &ToKeeper::CardPut { keep: head.keep_id, base: saved.rev, rev, card: Vec::new() })
}

fn on_card_ack(core: &mut Core, keep: [u8; 16], why: u8) -> Vec<Effect> {
    let at = now(core);
    let Some(sent) = core.devsync.puts.remove(&keep) else {
        // A refused `CardGet`.
        if let Some(board) = keep::board_of(core, &keep) && core.devsync.gets.remove(&board).is_some() {
            core.devsync.tries.insert(board, (0, at + ANSWER_MS));
        }
        return Vec::new();
    };
    match why {
        wire::REASON_OK => {
            core.devsync.tries.remove(&sent.board);
            let mut effects = Vec::new();
            if let Some(join) = sent.join {
                // Not saved (say newer records came meanwhile): the next list starts again from this card.
                let Ok(fx) = access::save_join(core, &sent.board, join) else { return effects };
                effects = fx;
                end_joining(core, &sent.board);
            }
            let card = SavedCard { keep: hex(&keep), rev: sent.rev, title_hash: sent.title_hash };
            set_card(core, &sent.board, (!sent.delete).then_some(card));
            effects
        }
        wire::REASON_STALE_REV => {
            let count = core.devsync.tries.get(&sent.board).map_or(0, |(n, _)| *n) + 1;
            if count > 3 {
                core.devsync.tries.insert(sent.board, (0, at + CARD_PAUSE_MS));
                return Vec::new();
            }
            core.devsync.tries.insert(sent.board.clone(), (count, 0));
            card_get(core, &sent.board)
        }
        _ => {
            core.devsync.tries.insert(sent.board, (0, at + ANSWER_MS));
            Vec::new()
        }
    }
}

fn on_card(core: &mut Core, keep: [u8; 16], rev: u64, bytes: Vec<u8>) -> Vec<Effect> {
    let Some(board) = keep::board_of(core, &keep) else { return Vec::new() };
    core.devsync.gets.remove(&board);
    let Some(ak) = account_key(core) else { return Vec::new() };
    let joins = access::can_join(core, &board);
    // The account deleted its card: the board is not its own any more.
    if joins && bytes.is_empty() && rev > 0 { return join_lost(core, &board); }
    let card = open_card(&ak, &CardRow { keep, rev, card: bytes });
    if joins {
        return match card.filter(|c| c.board == board) {
            Some(card) => take_join(core, &board, keep, rev, &card),
            None => {
                let until = now(core) + ANSWER_MS;
                core.devsync.tries.insert(board, (0, until));
                Vec::new()
            }
        };
    }
    let mut effects = match card.filter(|c| c.board == board) {
        Some(card) => take_card(core, &board, keep, rev, &card, true),
        None => {
            // None, or one made with an older account key: this device writes it again.
            set_card(core, &board, Some(SavedCard { keep: hex(&keep), rev, title_hash: String::new() }));
            Vec::new()
        }
    };
    // This device's card differs or must follow: send it now, unless the card was not taken over.
    let known = saved_board(core, &board).card.is_some_and(|c| c.rev == rev);
    if known {
        effects.extend(card_put(core, &board));
    } else {
        let until = now(core) + ANSWER_MS;
        core.devsync.tries.insert(board, (0, until));
    }
    effects
}

/// Answers of the keeper for the account: on the connection without a board (`board` is `None`, lead only), or on
/// an open board's.
pub(crate) fn on_frame(core: &mut Core, board: Option<&str>, msg: &FromKeeper) -> Vec<Effect> {
    cut!();
    match msg {
        FromKeeper::Hello { caps, limits, .. } => {
            let on = caps.contains(&account::cap_account()) && caps.contains(&ref_keep::cap_device_add())
                && limits.account != wire::ACCOUNT_OFF;
            core.devsync.supported = Some(on);
            change(core, |s| s.supported = on);
            core.devsync.next_view = 0;
            Vec::new()
        }
        FromKeeper::Account { ok: true, .. } if board.is_none() && hub::leads(core) && ready(core) => send_list(core),
        FromKeeper::Mine { cards, more, active, off, limit } if core.devsync.asked.is_some() => {
            core.devsync.rows.extend(cards.iter().cloned());
            core.devsync.view.counts = Some(Counts { active: *active, off: *off, limit: *limit });
            if *more { return Vec::new(); }
            core.devsync.asked = None;
            on_list(core)
        }
        FromKeeper::CardAck { keep, .. } if *keep == [0; 16] => {
            core.devsync.asked = None;
            core.devsync.rows.clear();
            Vec::new()
        }
        FromKeeper::CardAck { keep, why, .. } => on_card_ack(core, *keep, *why),
        FromKeeper::Card { keep, rev, card } => on_card(core, *keep, *rev, card.clone()),
        _ => Vec::new(),
    }
}

// ---------- bringing a board online ----------

/// Read the answer to record 1 of this core, once it came.
fn founded(core: &mut Core, board: &str) {
    if core.devsync.founding.contains(board) && !keep::turning_on(core, board) {
        core.devsync.founding.remove(board);
        core.devsync.next_view = 0;
        if !needs_copy(core, board) {
            if hub::leads(core) && let Some(c) = core.devsync.view.counts.as_mut() { c.active += 1; }
            return;
        }
        match keep::take_own_refused(core, board).unwrap_or_else(|| keep::problem(core, board)) {
            0 | wire::REASON_SIGN_IN_NEEDED => {}
            wire::REASON_OVER_LIMIT => {
                let at = now(core);
                core.devsync.judge.insert(board.into(), at);
            }
            why => { core.devsync.refused.insert(board.into(), Why::Problem(why)); }
        }
    }
}

/// "Over limit": with fresh counts, the account is full or this one board is too big. True when decided.
fn judged(core: &mut Core, board: &str) -> bool {
    let Some(at) = core.devsync.judge.get(board).copied() else { return true };
    let fresh = core.devsync.listed.is_some_and(|l| l >= at) && core.devsync.asked.is_none();
    if account_full(core).is_none() && !fresh && now(core).saturating_sub(at) < JUDGE_MS { return false; }
    core.devsync.judge.remove(board);
    core.devsync.next_view = 0;
    if account_full(core).is_none() { core.devsync.refused.insert(board.into(), Why::TooBig); }
    true
}

/// [`save_online_again`] was carried out.
fn asked_again_done(core: &Core, board: &str) {
    change(core, |s| if let Some(b) = s.boards.get_mut(board) { b.again = false; });
}

/// Fresh counts for [`judged`].
fn ask_counts(core: &mut Core) -> Vec<Effect> {
    if !hub::leads(core) { return vec![Effect::Account(hub::Out::Cmd(Cmd::Refresh))]; }
    if core.devsync.asked.is_some() { return Vec::new(); }
    send_list(core)
}

/// A new copy may be made: the list was read, the account has room, and the board was not refused.
fn may_found(core: &Core, board: &str) -> bool {
    core.devsync.view.counts.is_some() && account_full(core).is_none() && !core.devsync.refused.contains_key(board)
}

/// The previous owner's copy can still be taken over in order: not yet time for an own one.
fn handing_over(core: &mut Core, board: &str) -> bool {
    if !keep::foreign_copy(core, board) || (!keep::foreign_owner_unknown(core, board) && keep::in_step(core, board)) {
        return false;
    }
    let at = now(core);
    let since = *core.devsync.handover.entry(board.into()).or_insert(at);
    at.saturating_sub(since) < HANDOVER_MS
}

/// The open board: hosted, linked to the account, kept, with a current card.
fn step_open(core: &mut Core, board: &str) -> Vec<Effect> {
    if !core.sync.sessions.contains_key(board) {
        if core.board.is_none() || core.auth.busy || core.sync.auto_host_failed.contains(board)
            || crate::linked_images::carry::host_pending(core, board) { return Vec::new(); }
        if access::record(core, board).is_none() && !access::confirmed(core) { return keep::ask_token(core); }
        let effects = sync::host_for_device_sync(core, board);
        // Said once; a sign-in or the user tries again.
        if !core.sync.sessions.contains_key(board) { core.sync.auto_host_failed.insert(board.into()); }
        return effects;
    }
    let SavedBoard { seen, again, .. } = saved_board(core, board);
    // Asked for in another tab.
    if again { core.devsync.refused.remove(board); }
    let saved_rev = access::record(core, board).map_or(0, |r| r.body.rev);
    if seen > saved_rev { return card_get(core, board); }
    if keep::behind(core, board) { return look(core, board); }
    let mut effects = access::link_account(core, board).unwrap_or_default();
    if keep::turning_on(core, board) { return effects; }
    let waiting = core.devsync.judge.contains_key(board);
    founded(core, board);
    if !waiting && core.devsync.judge.contains_key(board) { effects.extend(ask_counts(core)); }
    if !judged(core, board) { return effects; }
    if needs_copy(core, board) {
        if keep::probing(core, board) || handing_over(core, board) { return effects; }
        let known = saved_board(core, board).card.and_then(|c| ref_keep::decode_hex_exact::<16>(&c.keep).ok())
            .or_else(|| listed_copy(core, board));
        if let Some(keep) = known
            && !keep::is_kept(core, board)
            && core.devsync.probed.insert(board.into())
        {
            effects.extend(keep::open(core, board, Some(keep), None));
            return effects;
        }
        if !may_found(core, board) { return effects; }
        if keep::too_big(core, board) {
            asked_again_done(core, board);
            keep::note_problem(core, board, wire::REASON_OVER_LIMIT);
            core.devsync.refused.insert(board.into(), Why::TooBig);
            return effects;
        }
        match keep::turn_on(core, board) {
            Ok(fx) => {
                effects.extend(fx);
                core.devsync.founding.insert(board.into());
                asked_again_done(core, board);
            }
            Err(_) => { core.devsync.refused.insert(board.into(), Why::Problem(0)); }
        }
        return effects;
    }
    effects.extend(card_put(core, board));
    effects
}

// ---------- joining a board of the account (plan 2.5) ----------

/// `board` is the read-only copy [`open_remote`] made, until this device is an owner.
pub(crate) fn joining(core: &Core, board: &str) -> bool {
    access::record(core, board).is_some_and(|r| !access::is_owner(&r, &core.device.node_id()))
        && saved_board(core, board).joining
}

fn end_joining(core: &Core, board: &str) {
    change(core, |s| if let Some(b) = s.boards.get_mut(board) { b.joining = false; });
}

/// The card of a board this device is about to join: its records are the base of the next revision. They already name
/// this device when the app quit between the answer to its card and the save.
fn take_join(core: &mut Core, board: &str, keep: [u8; 16], rev: u64, card: &Card) -> Vec<Effect> {
    let list = records(card);
    if access::join_base(core, board, list.clone()).is_none() { return join_lost(core, board); }
    let before = access::record(core, board);
    if !access::take_join_base(core, board, list).unwrap_or(false)
        && before.is_none_or(|b| b.body.rev <= rev) { return Vec::new(); }
    set_card(core, board, Some(SavedCard { keep: hex(&keep), rev, title_hash: String::new() }));
    if !access::can_join(core, board) {
        end_joining(core, board);
        return keep::reconcile(core, board);
    }
    join_step(core, board)
}

/// Sign this device in as an owner: the card first, the record only after the keeper took the card, and then the
/// keep record (`keep::reconcile`, signed with the account's key).
fn join_step(core: &mut Core, board: &str) -> Vec<Effect> {
    let (Some(ak), Some(head)) = (account_key(core), keep::card_session(core, board)) else { return Vec::new() };
    let Some(rec) = access::record(core, board).filter(|_| exists(core, board)) else { return Vec::new() };
    if !card_free(core, board, &head.keep_id) { return Vec::new(); }
    if keep::behind(core, board) {
        return look(core, board);
    }
    let SavedBoard { seen, card, .. } = saved_board(core, board);
    let Some(card) = card.filter(|c| c.keep == hex(&head.keep_id)) else { return card_get(core, board) };
    if card.rev > rec.body.rev || seen > rec.body.rev { return card_get(core, board); }
    // Sent again without an answer: the same record, the keeper may have taken it.
    let sent = core.devsync.puts.get(&head.keep_id).and_then(|s| s.join.clone())
        .filter(|j| access::verify_next(&rec, j).is_ok());
    let Some(signed) = sent.or_else(|| access::sign_join(core, board).ok().flatten()) else { return Vec::new() };
    send_card(core, board, &ak, &head, card.rev, signed.clone(), Some(signed))
}

/// The board belongs to someone else now: the read-only copy made here goes, and its card is not offered again.
pub(crate) fn join_lost(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if !joining(core, board) { return Vec::new(); }
    if let Some(keep) = keep::hint_keep(core, board) { change(core, |s| { s.hidden.insert(hex(&keep)); }); }
    if core.devsync.opening.as_ref().is_some_and(|o| o.board == board) {
        return end_opening(core, Some((tr("This board belongs to someone else now"), tr("It was removed from this device."))));
    }
    let mut effects = end_job(core, board);
    effects.extend(drop_copy(core, board));
    crate::panels::toasts::push_notice(core, tr("This board belongs to someone else now"), tr("It was removed from this device."));
    effects.push(Effect::View);
    effects
}

/// Remove a copy that was never this device's to edit.
fn drop_copy(core: &mut Core, board: &str) -> Vec<Effect> {
    if !sync::valid_board_id(board) { return Vec::new(); }
    let mut effects = keep::close(core, board);
    effects.extend(sync::leave(core, board));
    if exists(core, board) { effects.extend(crate::library::delete(core, board)); } else { access::forget(core, board); }
    change(core, |s| { s.boards.remove(board); });
    core.devsync.puts.retain(|_, s| s.board != board);
    core.devsync.gets.remove(board);
    core.devsync.next_view = 0;
    effects
}

/// The card says nothing newer than this device has, and the keep record was made under a later access revision: a
/// member changed access while no owner device was on, and only a member's device can send those records.
fn waits_for_member(core: &Core, board: &str) -> bool {
    exists(core, board) && keep::caught_up(core, board) && keep::behind(core, board)
        && core.devsync.looked.contains_key(board) && !core.devsync.gets.contains_key(board)
}

/// Stop the background job when it works on `board`.
fn end_job(core: &mut Core, board: &str) -> Vec<Effect> {
    if core.devsync.job.as_ref().is_none_or(|(b, _)| b != board) { return Vec::new(); }
    core.devsync.job = None;
    core.devsync.puts.retain(|_, s| s.board != board);
    core.devsync.gets.remove(board);
    keep::background_end(core)
}

type Said = (std::borrow::Cow<'static, str>, std::borrow::Cow<'static, str>);

fn could_not_open() -> Said {
    (tr("Could not open this board"), tr("Check your connection and try again."))
}

/// The board of [`open_remote`] is here, or it could not be brought (`failed`).
fn end_opening(core: &mut Core, failed: Option<Said>) -> Vec<Effect> {
    let Some(Opening { keep, board, .. }) = core.devsync.opening.take() else { return Vec::new() };
    let mut effects = keep::background_end(core);
    core.devsync.puts.remove(&keep);
    core.devsync.gets.remove(&board);
    core.devsync.looked.remove(&board);
    core.devsync.view.opening = None;
    core.devsync.next_view = 0;
    let here = failed.is_none();
    if here || load(core).hidden.contains(&hex(&keep)) {
        core.devsync.view.remote.retain(|r| r.keep != keep);
        core.devsync.cards.remove(&keep);
    }
    if !here && (joining(core, &board) || !exists(core, &board)) { effects.extend(drop_copy(core, &board)); }
    crate::library::invalidate_cache(core);
    effects.extend(hub::settle(core, failed));
    effects.push(Effect::View);
    effects
}

/// Follow the board of [`open_remote`] until this device is an owner of it (lead only).
fn drive_opening(core: &mut Core) -> Vec<Effect> {
    let Some(Opening { board, since, refused, .. }) = &core.devsync.opening else { return Vec::new() };
    let (board, since) = (board.clone(), *since);
    if *refused { return end_opening(core, Some(could_not_open())); }
    let here = exists(core, &board);
    if here && keep::joined(core, &board) { return end_opening(core, None); }
    let state = keep::background(core).filter(|(b, _)| *b == board).map(|(_, s)| s);
    let mut effects = Vec::new();
    let over = match state {
        Some(BgState::Opening) => false,
        Some(BgState::Ready) => {
            if access::can_join(core, &board) { effects.extend(join_step(core, &board)); }
            waits_for_member(core, &board)
        }
        _ => true,
    };
    let limit = if here { SESSION_MS } else { CONTENT_MS };
    if core.devsync.opening.is_none() || !(over || now(core).saturating_sub(since) > limit) { return effects; }
    // With its content here it opens, read-only until a later step makes this device an owner.
    let failed = (!here).then(could_not_open);
    effects.extend(end_opening(core, failed));
    effects
}

/// The board in this tab is not this device's own yet.
fn join_open(core: &mut Core, board: &str) -> Vec<Effect> {
    // `sync::tick` starts the session; members are asked for newer records there.
    if !core.sync.sessions.contains_key(board) { return Vec::new(); }
    if keep::is_kept(core, board) && keep::caught_up(core, board) { join_step(core, board) } else { Vec::new() }
}

/// Start the background job a closed board needs.
fn step_closed(core: &mut Core, board: &str) -> Vec<Effect> {
    if core.devsync.job.is_some() || keep::background(core).is_some_and(|(_, s)| !matches!(s, BgState::Done | BgState::Failed(_))) {
        return Vec::new();
    }
    let runs = core.devsync.runs.entry(board.into()).or_default();
    *runs += 1;
    if *runs > MAX_RUNS { return Vec::new(); }
    let Some(job) = todo(core, board) else { return Vec::new() };
    if job == Job::Upload && needs_copy(core, board) {
        if handing_over(core, board) { return Vec::new(); }
        if !may_found(core, board) { return Vec::new(); }
        if keep::needs_token(core) { return keep::ask_token(core); }
        // A card names a copy this device does not know: it is found when the board is opened.
        if !keep::is_kept(core, board) && !keep::gone(core, board) 
            && (saved_board(core, board).card.is_some() || listed_copy(core, board).is_some())
        {
            return Vec::new();
        }
    }
    // Sent after the transport of the board started.
    let mut later = Vec::new();
    if access::record(core, board).is_none() {
        if !access::confirmed(core) { return keep::ask_token(core); }
        let Ok(fx) = access::prepare_host(core, board) else { return Vec::new() };
        later.extend(fx);
    }
    let mut cfg = sync::config(core, board);
    if !cfg.lan {
        // Shared from now on: opening it joins by itself.
        cfg.lan = true;
        let _ = sync::set_config(core, board, &cfg);
    }
    later.extend(access::link_account(core, board).unwrap_or_default());
    let founds = needs_copy(core, board) || keep::turning_on(core, board);
    let Ok(mut effects) = keep::background_start(core, board, job) else { return Vec::new() };
    effects.extend(later);
    if keep::background(core).is_some_and(|(_, s)| s == BgState::Failed(wire::REASON_OVER_LIMIT)) {
        // Found before anything was sent.
        keep::note_problem(core, board, wire::REASON_OVER_LIMIT);
        core.devsync.refused.insert(board.into(), Why::TooBig);
        effects.extend(keep::background_end(core));
        return effects;
    }
    if founds {
        core.devsync.founding.insert(board.into());
        asked_again_done(core, board);
    }
    let at = now(core);
    core.devsync.job = Some((board.into(), at));
    core.devsync.next_view = 0;
    effects
}

/// The queue: follow the running job, or start the next one (lead only).
fn drive(core: &mut Core) -> Vec<Effect> {
    if core.devsync.opening.is_some() { return Vec::new(); }
    let mut effects = Vec::new();
    if let Some((board, since)) = core.devsync.job.clone() {
        let state = keep::background(core).filter(|(b, _)| *b == board).map(|(_, s)| s);
        // Another tab opened the board: its core goes on.
        let state = state.filter(|_| !hub::open_elsewhere(core, &board));
        let over = match state {
            Some(BgState::Opening) => false,
            Some(BgState::Uploading) => {
                founded(core, &board);
                effects.extend(card_put(core, &board));
                false
            }
            Some(BgState::Ready) if access::can_join(core, &board) => {
                effects.extend(join_step(core, &board));
                waits_for_member(core, &board) || now(core).saturating_sub(since) > SESSION_MS
            }
            Some(BgState::Ready) => {
                effects.extend(access::link_account(core, &board).unwrap_or_default());
                if keep::behind(core, &board) {
                    effects.extend(look(core, &board));
                } else if keep::in_step(core, &board) {
                    effects.extend(card_put(core, &board));
                }
                blocked(core, &board).is_some() || todo(core, &board).is_none()
                    || now(core).saturating_sub(since) > SESSION_MS
            }
            Some(BgState::Done | BgState::Failed(_)) | None => true,
        };
        if !over { return effects; }
        effects.extend(keep::background_end(core));
        core.devsync.job = None;
        core.devsync.puts.retain(|_, s| s.board != board);
        core.devsync.gets.remove(&board);
        core.devsync.next_view = 0;
        founded(core, &board);
        if core.devsync.judge.contains_key(&board) { effects.extend(ask_counts(core)); }
        // Say the card was not answered before the copy closed.
        let finished = matches!(state, Some(BgState::Done | BgState::Failed(wire::REASON_OVER_LIMIT)));
        if finished && !needs_copy(core, &board) && blocked(core, &board).is_none() && todo(core, &board).is_some() {
            core.devsync.queue.push_front(board);
        }
        effects.push(Effect::View);
        return effects;
    }
    let judging: Vec<String> = core.devsync.judge.keys().filter(|b| !is_open(core, b)).cloned().collect();
    let mut waits = false;
    for board in judging { waits |= !judged(core, &board); }
    if waits { return effects; }
    if let Some(board) = core.devsync.queue.pop_front() {
        effects.extend(step(core, &board));
    }
    effects
}

/// Another account, another key, or signed out: what was learned for the old one goes.
fn follow_account(core: &mut Core) -> Vec<Effect> {
    let who = core.auth.user.as_ref().map(|u| (account_id(u), core.auth.account_key.clone()));
    if who == core.devsync.who { return Vec::new(); }
    if core.devsync.who.is_none() {
        // Nothing here belongs to another account.
        core.devsync.who = who;
        return Vec::new();
    }
    let supported = core.devsync.supported;
    let mut effects = end_opening(core, Some(could_not_open()));
    effects.extend(cancel_deletion(core));
    if core.devsync.job.is_some() { effects.extend(keep::background_end(core)); }
    let mut view = std::mem::take(&mut core.devsync.view);
    view.remote.clear();
    view.counts = None;
    (view.unreadable, view.hidden) = (0, 0);
    core.devsync = State { view, who, supported, ..Default::default() };
    effects.push(Effect::View);
    effects
}

/// Timers of the open board and, in the lead, of the list, the queue and the shown state.
pub(crate) fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    let lead = hub::leads(core);
    let mut effects = if lead { follow_account(core) } else { Vec::new() };
    if !lead {
        if core.devsync.job.take().is_some() { effects.extend(keep::background_end(core)); }
        effects.extend(end_opening(core, Some(could_not_open())));
    }
    effects.extend(drive_opening(core));
    effects.extend(drive_deletion(core));
    let now = now(core);
    if ready(core) {
        if lead {
            if core.devsync.asked.is_some_and(|at| now.saturating_sub(at) > ANSWER_MS) { core.devsync.asked = None; }
            let due = core.devsync.last_ask.is_none_or(|at| now.saturating_sub(at) >= LIST_GAP_MS);
            if core.devsync.listed.is_none() && core.devsync.asked.is_none() && due {
                remember_account(core);
                effects.extend(send_list(core));
            }
            effects.extend(drive(core));
        }
        if now >= core.devsync.next_step {
            core.devsync.next_step = now + STEP_MS;
            if let Some(board) = core.board_id.clone() { effects.extend(step(core, &board)); }
        }
    }
    if lead && now >= core.devsync.next_view {
        core.devsync.next_view = now + VIEW_MS;
        if (supported(core) || core.devsync.view.enabled) && update_view(core) { effects.push(Effect::View); }
    }
    effects
}

/// The first account that uses devsync here owns the boards nobody shared yet.
fn remember_account(core: &Core) {
    let Some(user) = core.auth.user.as_ref() else { return };
    change(core, |s| {
        s.account.get_or_insert_with(|| SavedAccount { sub: user.sub.clone(), email: user.email.trim().to_lowercase() });
    });
}

// ---------- the interface ----------

/// Signed in, with a keeper that supports it.
pub fn enabled(core: &Core) -> bool {
    core.devsync.view.enabled
}

/// Ask the keeper for the account's boards.
pub fn refresh(core: &mut Core) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::Refresh) {
        return fx;
    }
    let recent = core.devsync.last_ask.is_some_and(|at| now(core).saturating_sub(at) < LIST_GAP_MS);
    if !ready(core) || recent { return Vec::new(); }
    remember_account(core);
    send_list(core)
}

/// Bring one local board online: the open board in its own tab's core, a closed one (not open in another tab, see
/// `hub::open_elsewhere`) in the lead.
pub fn step(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if !sync::valid_board_id(board) || !ready(core) { return Vec::new(); }
    let open = is_open(core, board);
    if !open {
        if !hub::leads(core) || hub::open_elsewhere(core, board) || !exists(core, board) { return Vec::new(); }
        keep::reload(core, board);
    }
    remember_account(core);
    mark_stopped(core);
    if access::can_join(core, board) {
        return if open { join_open(core, board) } else { step_closed(core, board) };
    }
    if blocked(core, board).is_some() { return Vec::new(); }
    if open { step_open(core, board) } else { step_closed(core, board) }
}

pub fn remote_boards(core: &Core) -> Vec<RemoteBoard> {
    cut!();
    core.devsync.view.remote.clone()
}

/// Boards whose card this device cannot read.
pub fn unreadable(core: &Core) -> usize {
    core.devsync.view.unreadable
}

/// Boards removed from this device only.
pub fn hidden(core: &Core) -> usize {
    core.devsync.view.hidden
}

pub fn counts(core: &Core) -> Option<Counts> {
    cut!();
    core.devsync.view.counts
}

pub fn local_state(core: &Core, board: &str) -> LocalState {
    core.devsync.view.local.get(board).cloned().unwrap_or_default()
}

pub fn online_word(core: &Core, board: &str) -> Option<OnlineWord> {
    cut!();
    use keep::KeepStatus;
    if !is_mine(core, board) {
        return None;
    }
    if !saving_online(core, board) {
        return Some(OnlineWord::Off);
    }
    let standing = online_standing(core, board);
    let status = keep::status(core, board);
    let copy = keep::is_kept(core, board) && !keep::gone(core, board);
    Some(match standing {
        LocalState::OnlyHere(Why::Stopped) => OnlineWord::Off,
        LocalState::OnlyHere(Why::Problem(_)) if copy && matches!(status, KeepStatus::Problem(_)) => OnlineWord::Offline,
        LocalState::OnlyHere(_) => OnlineWord::OnlyHere,
        _ if copy && (keep::connection_down(core, board)
            || matches!(status, KeepStatus::Problem(why) if why != wire::REASON_OVER_LIMIT && why != wire::REASON_SIGN_IN_NEEDED)) => OnlineWord::Offline,
        _ if matches!(status, KeepStatus::Problem(_)) => OnlineWord::OnlyHere,
        LocalState::Uploading => OnlineWord::Saving,
        _ if !copy || matches!(status, KeepStatus::TurningOn | KeepStatus::Pending)
            || status == KeepStatus::Behind && keep::unsent(core, board) => OnlineWord::Saving,
        _ => OnlineWord::Saved,
    })
}

pub(crate) fn online_standing(core: &Core, board: &str) -> LocalState {
    if !sync::internet_mode(core) {
        return LocalState::OnlyHere(Why::InternetOff);
    }
    match blocked(core, board) {
        Some(Why::InternetOff) if core.sync.lan_fallback.contains(board) => {
            if keep::is_kept(core, board) { LocalState::Online } else { LocalState::Uploading }
        }
        Some(why) => LocalState::OnlyHere(why),
        None => core.devsync.view.local.get(board).filter(|state| {
            !matches!(state, LocalState::OnlyHere(Why::InternetOff | Why::Stopped | Why::NeedsKey | Why::SignIn))
        }).cloned().unwrap_or_else(|| standing(core, board)),
    }
}

pub fn claim_question(core: &Core) -> Option<ClaimQuestion> {
    cut!();
    core.devsync.view.claim.clone()
}

pub fn answer_claim(core: &mut Core, yes: bool) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::AnswerClaim(yes)) {
        return fx;
    }
    let Some(user) = core.auth.user.as_ref() else { return Vec::new() };
    change(core, |s| { s.claims.insert(account_id(user), yes); });
    core.devsync.view.claim = None;
    core.devsync.next_view = 0;
    if yes && ready(core) && core.devsync.listed.is_some() { fill_queue(core); }
    vec![Effect::View]
}

/// Make a new online copy of a board whose copy was removed.
pub fn save_online_again(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if keep::save_again_at(core, board).is_some() {
        return vec![Effect::View];
    }
    if let Some(fx) = hub::forward(core, Cmd::SaveOnlineAgain(board.to_owned())) {
        return fx;
    }
    if mine(core, board).is_err() { return Vec::new(); }
    let mut cfg = sync::config(core, board);
    if cfg.again_ms.take().is_some() {
        let _ = sync::set_config(core, board, &cfg);
    }
    keep::set_online_off(core, board, false);
    if keep::found_blocked(core, board) {
        let mut cfg = sync::config(core, board);
        cfg.keep = Some(true);
        let _ = sync::set_config(core, board, &cfg);
    }
    change(core, |s| s.boards.entry(board.into()).or_default().again = true);
    core.devsync.refused.remove(board);
    core.devsync.runs.remove(board);
    core.devsync.next_step = 0;
    core.devsync.next_view = 0;
    if !is_open(core, board) && !hub::open_elsewhere(core, board) {
        core.devsync.queue.retain(|b| b != board);
        core.devsync.queue.push_front(board.into());
    }
    vec![Effect::View]
}

/// The per-board "Save online" switch (Library menu, Share, top bar): on unless keeping is refused or saving was
/// stopped. New boards start on.
pub fn is_mine(core: &Core, board: &str) -> bool {
    mine(core, board).is_ok()
}

/// See [`stop_saving_online`].
pub fn saving_online(core: &Core, board: &str) -> bool {
    mine(core, board).is_ok() && !keep::found_blocked(core, board)
}

/// Stop saving `board` online from this device. An online copy stays as it was, frozen: nothing here updates it,
/// takes it down or deletes the board. [`save_online_again`] undoes it.
pub fn stop_saving_online(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::StopSavingOnline(board.to_owned())) {
        return fx;
    }
    if mine(core, board).is_err() { return Vec::new(); }
    keep::set_online_off(core, board, true);
    let mut effects = end_job(core, board);
    core.devsync.queue.retain(|b| b != board);
    core.devsync.next_view = 0;
    effects.push(Effect::View);
    effects
}

/// Open a board of [`remote_boards`]. It opens in the tab that asked once it is on this device.
pub fn open_remote(core: &mut Core, keep: [u8; 16]) -> Vec<Effect> {
    cut!();
    let forward = hub::forward(core, Cmd::OpenRemote(keep));
    hub::await_board(core, keep);
    forward.unwrap_or_else(|| open_here(core, keep))
}

/// [`open_remote`] in the lead, also for another tab.
pub(crate) fn open_here(core: &mut Core, keep: [u8; 16]) -> Vec<Effect> {
    cut!();
    if core.devsync.opening.is_some() { return Vec::new(); }
    let refuse = |core: &mut Core, board: String| {
        core.devsync.opening = Some(Opening { keep, board, since: 0, refused: true });
        core.devsync.view.opening = Some(keep);
        vec![Effect::View]
    };
    let Some((rev, card)) = core.devsync.cards.get(&keep).cloned().filter(|_| ready(core)) else {
        return refuse(core, String::new());
    };
    let board = card.board.clone();
    let at = now(core);
    let begin = |core: &mut Core| -> anyhow::Result<Vec<Effect>> {
        anyhow::ensure!(!exists(core, &board) && keep::allowed(core, &board), "Not now");
        anyhow::ensure!(access::take_join_base(core, &board, records(&card))?, "Not this account's board");
        let mut cfg = sync::config(core, &board);
        (cfg.lan, cfg.online_off) = (true, false);
        sync::set_config(core, &board, &cfg)?;
        // Removed here before, the records may name this device already: then there is nothing to join.
        let joins = access::can_join(core, &board);
        change(core, |s| {
            let b = s.boards.entry(board.clone()).or_default();
            b.joining = joins;
            b.card = Some(SavedCard { keep: hex(&keep), rev, title_hash: String::new() });
        });
        // The user waits for this one: the running upload goes back to the queue.
        let mut effects = Vec::new();
        if let Some((other, _)) = core.devsync.job.clone() {
            effects.extend(end_job(core, &other));
            if let Some(runs) = core.devsync.runs.get_mut(&other) { *runs = runs.saturating_sub(1); }
            core.devsync.queue.push_front(other);
        }
        effects.extend(keep::background_start(core, &board, Job::Join(keep))?);
        if keep::needs_token(core) { effects.extend(keep::ask_token(core)); }
        Ok(effects)
    };
    core.devsync.opening = Some(Opening { keep, board: board.clone(), since: at, refused: false });
    core.devsync.view.opening = Some(keep);
    match begin(core) {
        Ok(mut effects) => {
            effects.push(Effect::View);
            effects
        }
        // Here already: just open it.
        Err(_) if exists(core, &board) => end_opening(core, None),
        Err(_) => refuse(core, board.clone()),
    }
}

pub fn opening(core: &Core) -> Option<[u8; 16]> {
    cut!();
    core.devsync.view.opening
}

/// This account owns `board` and it has an online copy: deleting it must ask.
pub fn online_copy(core: &Core, board: &str) -> bool {
    core.devsync.view.online.contains(board)
}

/// Delete `board` here, and with [`DeleteMode::OnlineToo`] its online copy first. Another tab's click goes to the
/// lead, except for the board that is open in this very tab: only this core holds it.
pub fn delete(core: &mut Core, board: &str, mode: DeleteMode) -> Vec<Effect> {
    cut!();
    // Said where the user clicked; nothing is touched before it is sure that the local delete can follow.
    if let Err(error) = crate::library::can_delete(core, board) { return vec![Effect::Error(error.to_string())]; }
    if core.devsync.view.deleting.is_some() { return vec![busy()]; }
    if !is_open(core, board) && let Some(fx) = hub::forward(core, Cmd::Delete(board.to_owned(), mode)) {
        if mode == DeleteMode::OnlineToo { hub::await_delete(core, board); } else { said_deleted(core, board, false); }
        return fx;
    }
    let effects = delete_for(core, board, mode);
    if core.devsync.deletion.as_ref().is_some_and(|d| d.board == board) {
        hub::await_delete(core, board);
    } else if !exists(core, board) {
        said_deleted(core, board, mode == DeleteMode::OnlineToo);
    }
    effects
}

/// Delete a board without an online copy of this account: one that is only here, or someone else's.
pub fn delete_plain(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let mine = access::record(core, board).is_none_or(|r| access::is_owner(&r, &core.device.node_id()))
        && access::join_link(core, board).is_none();
    let effects = delete_here(core, board, false, None);
    if !exists(core, board) { said_deleted(core, board, mine); }
    effects
}

/// The owner deleted `board`: go on with this copy as a board of one's own.
pub(crate) fn keep_own_copy(core: &mut Core, board: &str) -> anyhow::Result<Vec<Effect>> {
    crate::library::can_delete(core, board)?;
    let title = core.board.as_ref().filter(|_| is_open(core, board)).map(|b| b.title().to_owned()).unwrap_or_default();
    let (own, _) = crate::library::copy_as_new(core, board, Some(&title))?;
    let mut effects = drop_copy(core, board);
    crate::library::invalidate_cache(core);
    effects.extend(core.open_or_intent(crate::OpenSource::Board(own), crate::OpenDisposition::CurrentTab));
    Ok(effects)
}

/// Say where the board went, with the way back.
pub(crate) fn said_deleted(core: &mut Core, board: &str, everywhere: bool) {
    let title = if everywhere { tr("Moved to trash") } else { tr("Removed from this device") };
    let action = crate::panels::toasts::ToastAction::RestoreBoard { label: tr("Undo").into_owned(), board: board.into() };
    crate::panels::toasts::push_with_action(core, title, "", crate::ui::ToastTone::Notice,
        Some(crate::panels::toasts::UNDO_TTL_MS), Some(action));
}


/// [`delete`] in the core that does it, also for another tab.
pub(crate) fn delete_for(core: &mut Core, board: &str, mode: DeleteMode) -> Vec<Effect> {
    cut!();
    if let Err(error) = crate::library::can_delete(core, board) { return vec![Effect::Error(error.to_string())]; }
    if core.devsync.deletion.is_some() || core.devsync.opening.as_ref().is_some_and(|o| o.board == board) {
        return vec![busy()];
    }
    // Another tab may have written them.
    keep::reload(core, board);
    let mut effects = end_job(core, board);
    if mode != DeleteMode::OnlineToo || !keep::is_kept(core, board) {
        let keep = keep::keep_id(core, board).filter(|_| mode != DeleteMode::OnlineToo);
        effects.extend(delete_here(core, board, false, keep));
        return effects;
    }
    let cfg = sync::config(core, board);
    let marker = (cfg.online_off, cfg.off_record);
    let refused = !supported(core) || mine(core, board).is_err() || !keep::allowed(core, board);
    let since = now(core);
    core.devsync.deletion = Some(Deletion { board: board.into(), since, marker, started: false, refused, fetching: true });
    core.devsync.view.deleting = Some(board.into());
    if !refused { effects.extend(fetch_or_take_down(core)); }
    effects.push(Effect::View);
    effects
}

fn busy() -> Effect { Effect::Error(tr("Another board is being deleted. Try again in a moment.").into_owned()) }

/// Get what the online copy has and this device does not, then take the copy down.
fn fetch_or_take_down(core: &mut Core) -> Vec<Effect> {
    let Some(d) = core.devsync.deletion.as_ref().filter(|d| d.fetching) else { return Vec::new() };
    let (board, late) = (d.board.clone(), now(core).saturating_sub(d.since) > ANSWER_MS);
    let mut effects = Vec::new();
    let here = if core.sync.sessions.contains_key(&board) {
        keep::caught_up(core, &board)
    } else if is_open(core, &board) {
        // Open but not shared any more: it does not follow the online copy.
        true
    } else {
        match keep::background(core).filter(|(b, _)| *b == board) {
            Some((_, BgState::Ready)) => keep::caught_up(core, &board),
            Some((_, BgState::Failed(_))) => return cancel_deletion(core),
            Some(_) => false,
            None => {
                // The upload of another board gives way; it goes on afterwards.
                if let Some((other, _)) = core.devsync.job.clone() { effects.extend(end_job(core, &other)); }
                if let Ok(fx) = keep::background_start(core, &board, Job::Session) { effects.extend(fx); }
                false
            }
        }
    };
    if !here {
        if late { effects.extend(cancel_deletion(core)); }
        return effects;
    }
    if keep::background(core).is_some_and(|(b, _)| b == board) { effects.extend(keep::background_end(core)); }
    let Ok(taken) = keep::turn_off_deleted(core, &board) else {
        effects.extend(cancel_deletion(core));
        return effects;
    };
    let (start, started) = if core.sync.sessions.contains_key(&board) { (Vec::new(), false) } else {
        sync::background_transport(core, &board)
    };
    effects.extend(start);
    effects.extend(taken);
    let since = now(core);
    if let Some(d) = core.devsync.deletion.as_mut() { (d.fetching, d.started, d.since) = (false, started, since); }
    effects
}

/// The local delete, into the trash. `gone`: nobody has it online any more. `hide`: the online copy stays and is not
/// offered here again.
fn delete_here(core: &mut Core, board: &str, gone: bool, hide: Option<[u8; 16]>) -> Vec<Effect> {
    if let Err(error) = crate::library::can_delete(core, board) { return vec![Effect::Error(error.to_string())]; }
    // Leaving forgets part of it.
    let known = crate::trash::Known::read(core, board);
    let mut effects = keep::close(core, board);
    effects.extend(sync::leave(core, board));
    effects.extend(crate::library::trash(core, board, crate::trash::Kind {
        as_new: gone, hidden: hide.map(|keep| hex(&keep)), known: if gone { Default::default() } else { known },
    }));
    if exists(core, board) { return effects; }
    change(core, |s| {
        s.boards.remove(board);
        if let Some(keep) = hide { s.hidden.insert(hex(&keep)); }
    });
    if hide.is_some() { core.devsync.view.hidden += 1; }
    core.devsync.view.online.remove(board);
    core.devsync.view.local.remove(board);
    core.devsync.queue.retain(|b| b != board);
    core.devsync.next_view = 0;
    effects
}

/// The online copy is gone: the local delete follows. Refused or no answer: everything stays.
fn drive_deletion(core: &mut Core) -> Vec<Effect> {
    let Some(d) = &core.devsync.deletion else { return Vec::new() };
    let (board, since) = (d.board.clone(), d.since);
    if d.refused {
        let mut effects = end_deletion(core);
        effects.extend(hub::settle(core, None));
        return effects;
    }
    if d.fetching { return fetch_or_take_down(core); }
    if keep::pending_off(core, &board).is_some() {
        let failed = keep::problem(core, &board) != 0 || now(core).saturating_sub(since) > ANSWER_MS;
        return if failed { cancel_deletion(core) } else { Vec::new() };
    }
    let mut effects = end_deletion(core);
    effects.extend(delete_here(core, &board, true, None));
    if let Some(c) = core.devsync.view.counts.as_mut() { c.active = c.active.saturating_sub(1); }
    effects.extend(hub::settle(core, None));
    // Fresh counts.
    core.devsync.listed = None;
    effects
}

fn end_deletion(core: &mut Core) -> Vec<Effect> {
    core.devsync.view.deleting = None;
    core.devsync.next_view = 0;
    let mut effects = vec![Effect::View];
    if let Some(d) = core.devsync.deletion.take() && d.started {
        effects.extend(sync::background_transport_end(core, &d.board));
    }
    effects
}

/// Nothing is deleted.
fn cancel_deletion(core: &mut Core) -> Vec<Effect> {
    let Some(d) = &core.devsync.deletion else { return Vec::new() };
    let (board, marker, refused) = (d.board.clone(), d.marker.clone(), d.refused);
    let fetching = d.fetching;
    let mut effects = if refused || fetching { Vec::new() } else { keep::take_down_cancel(core, &board, marker) };
    if fetching && keep::background(core).is_some_and(|(b, _)| b == board) { effects.extend(keep::background_end(core)); }
    effects.extend(end_deletion(core));
    effects.extend(hub::settle(core, None));
    effects
}

/// The lead's view came: what this tab does itself stays in it.
pub(crate) fn take_view(core: &mut Core, view: View) {
    cut!();
    core.devsync.view = view;
    if let Some(d) = &core.devsync.deletion { core.devsync.view.deleting = Some(d.board.clone()); }
}

/// The file of `board` is on this device.
pub(crate) fn local_board_here(core: &Core, board: &str) -> bool {
    core.store.exists(&format!("boards/{board}/doc.loro"))
}

/// The board whose online copy is being deleted.
pub fn deleting(core: &Core) -> Option<String> {
    cut!();
    core.devsync.view.deleting.clone()
}

/// A board removed from this device is back: its online copy is offered again.
pub(crate) fn unhide(core: &mut Core, keep: &str) {
    change(core, |s| { s.hidden.remove(keep); });
    core.devsync.view.hidden = core.devsync.view.hidden.saturating_sub(1);
    // What the account has of it is asked again at once.
    core.devsync.listed = None;
    core.devsync.next_view = 0;
}

/// List the boards removed from this device again.
pub fn show_hidden(core: &mut Core) -> Vec<Effect> {
    cut!();
    if let Some(fx) = hub::forward(core, Cmd::ShowHidden) {
        return fx;
    }
    change(core, |s| s.hidden.clear());
    core.devsync.view.hidden = 0;
    let mut effects = if ready(core) && core.devsync.asked.is_none() { send_list(core) } else { Vec::new() };
    effects.push(Effect::View);
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Role;
    use crate::doc::Board;
    use crate::keep::tests::{Dev, KEEPER, Memory, id};
    use crate::settings::Value;
    use crate::{Event, Store};
    use ed25519_dalek::SigningKey;
    use ref_editor::Command;
    use ref_keep::entry::Entry;
    use ref_keep::record::{self, SignedKeep};
    use std::cell::Cell;
    use std::rc::Rc;

    const B: &str = "board-1";
    const A_MAIL: &str = "ana@example.com";
    const C_MAIL: &str = "chi@example.com";
    const AK: [u8; 32] = [5; 32];

    /// A keeper in memory: records, entries and cards, with the card's compare-and-swap. The token is the account.
    #[derive(Default)]
    struct Keeper {
        boards: BTreeMap<[u8; 16], Kept>,
        limit: u32,
        off: u32,
        /// Refuse record 1 with this reason.
        refuse: Option<u8>,
        /// Everything that came in.
        log: Vec<ToKeeper>,
        /// Nodes that sent their account; only checked when `strict`.
        signed_in: BTreeSet<String>,
        strict: bool,
        /// Lose the answer to a card, or every record after the first (both the record and its answer).
        lose_card_ack: bool,
        lose_records: bool,
        /// Refuse a take-down.
        refuse_off: bool,
    }

    struct Kept {
        account: String,
        records: Vec<SignedKeep>,
        entries: Vec<(u64, Entry)>,
        seq: u64,
        snap: u64,
        card: (u64, Vec<u8>),
        off: bool,
        /// Devices that opened with the account's key.
        proved: BTreeSet<String>,
    }

    impl Kept {
        fn state(&self) -> wire::State {
            let head = record::verify(self.records.last().unwrap()).unwrap().0;
            wire::State { rev: head.rev, epoch: head.epoch, snap_seq: self.snap, head_seq: self.seq, log_bytes: 0, blob_bytes: 0 }
        }
    }

    impl Keeper {
        fn new() -> Self { Self { limit: 20, ..Default::default() } }

        fn open(&mut self, token: &str, node: &str, keep: [u8; 16], proof: Option<&[u8]>, after: u64) -> Vec<FromKeeper> {
            let Some(b) = self.boards.get_mut(&keep) else {
                return vec![FromKeeper::Refused { keep, why: wire::REASON_NOT_KEPT }];
            };
            if b.off {
                let record = b.records.last().unwrap().clone();
                return vec![FromKeeper::Record { keep, record }, FromKeeper::Refused { keep, why: wire::REASON_TURNED_OFF }];
            }
            let acl = acl(b);
            if self.strict && proof.is_some() && !self.signed_in.contains(node) {
                return vec![FromKeeper::Refused { keep, why: wire::REASON_SIGN_IN_NEEDED }];
            }
            let listed = acl.nodes.iter().any(|n| hex(&n.key) == node);
            let proof = proof.map(|p| wire::decode::<wire::LinkProof>(p).unwrap());
            let account = proof.is_some_and(|p| {
                let key = |h: &str| ref_keep::decode_hex_exact::<32>(h).unwrap();
                acl.account.is_some_and(|a| a.key == p.key) && b.account == token
                    && wire::verify_link_proof(&p, &keep, &key(node), &key(&id(KEEPER))).is_ok()
            });
            if !listed && !account { return vec![FromKeeper::Refused { keep, why: wire::REASON_NOT_ALLOWED }]; }
            if account { b.proved.insert(node.into()); } else { b.proved.remove(node); }
            let b = &self.boards[&keep];
            let mut out = vec![FromKeeper::Opened { keep, record: b.records.last().unwrap().clone(), state: b.state() }];
            out.extend(b.entries.iter().filter(|(s, _)| *s > after)
                .map(|(seq, entry)| FromKeeper::Entry { keep, seq: *seq, entry: entry.clone() }));
            out
        }

        fn put(&mut self, token: &str, keep: [u8; 16], tag: u32, rec: SignedKeep, snap: Option<Entry>) -> FromKeeper {
            let (head, _) = record::verify(&rec).unwrap();
            let nack = |why| FromKeeper::Nack { tag, why };
            match self.boards.get(&keep) {
                None => {
                    if let Some(why) = self.refuse { return nack(why); }
                    if snap.is_none() { return nack(wire::REASON_NOT_KEPT); }
                    record::verify_head_first(&head, Some(&head.salt)).unwrap();
                    self.boards.insert(keep, Kept {
                        account: token.into(), records: vec![], entries: vec![], seq: 0, snap: 0, card: (0, vec![]), off: false, proved: BTreeSet::new(),
                    });
                }
                Some(b) => {
                    let prev = record::verify(b.records.last().unwrap()).unwrap().0;
                    if head.rev != prev.rev + 1 { return nack(wire::REASON_STALE_REV); }
                    if record::verify_head_next(&prev, &head).is_err() { return nack(wire::REASON_NOT_ALLOWED); }
                }
            }
            let b = self.boards.get_mut(&keep).unwrap();
            b.records.push(rec);
            b.off = head.off;
            if b.off { b.card.1.clear(); }
            if let Some(snap) = snap {
                b.seq += 1;
                b.snap = b.seq;
                b.entries = vec![(b.seq, snap)];
            }
            FromKeeper::Ack { tag, seq: b.seq, state: b.state() }
        }

        fn answer(&mut self, token: &str, node: &str, msg: ToKeeper) -> Vec<FromKeeper> {
            self.log.push(msg.clone());
            match msg {
                ToKeeper::Account { .. } => {
                    self.signed_in.insert(node.into());
                    vec![FromKeeper::Account { ok: true, why: 0 }]
                }
                ToKeeper::Put { snapshot: None, .. } | ToKeeper::PutV2 { snapshot: None, .. } if self.lose_records => vec![],
                ToKeeper::Put { tag, record, .. } if self.refuse_off && keep_head(&record).off =>
                    vec![FromKeeper::Nack { tag, why: wire::REASON_NOT_ALLOWED }],
                ToKeeper::Put { keep, tag, record, snapshot } | ToKeeper::PutV2 { keep, tag, record, snapshot, .. } =>
                    vec![self.put(token, keep, tag, record, snapshot)],
                ToKeeper::Append { keep, tag, entry } => {
                    let b = self.boards.get_mut(&keep).unwrap();
                    assert!(acl(b).nodes.iter().any(|n| hex(&n.key) == node), "only listed devices write");
                    b.seq += 1;
                    b.entries.push((b.seq, entry));
                    vec![FromKeeper::Ack { tag, seq: b.seq, state: b.state() }]
                }
                ToKeeper::Heads { keep, from_rev } => {
                    let heads = self.boards[&keep].records.iter()
                        .filter(|r| record::verify(r).unwrap().0.rev >= from_rev)
                        .map(|r| (r.head.clone(), r.sig)).collect();
                    vec![FromKeeper::Heads { keep, heads }]
                }
                ToKeeper::Blobs { keep } => vec![FromKeeper::Blobs { keep, ids: vec![], more: false }],
                ToKeeper::CardPut { keep, base, rev, card } => {
                    let b = self.boards.get_mut(&keep).unwrap();
                    let head = record::verify(b.records.last().unwrap()).unwrap().0;
                    let owner = head.owners.iter().any(|o| hex(o) == node) || b.proved.contains(node);
                    let why = if !owner || b.account != token { wire::REASON_NOT_ALLOWED }
                        else if base != b.card.0 || rev < base { wire::REASON_STALE_REV } else { wire::REASON_OK };
                    if why == wire::REASON_OK { b.card = (rev, card); }
                    if self.lose_card_ack { return vec![]; }
                    vec![FromKeeper::CardAck { keep, why, rev: b.card.0 }]
                }
                ToKeeper::CardGet { keep } => {
                    let (rev, card) = self.boards[&keep].card.clone();
                    vec![FromKeeper::Card { keep, rev, card }]
                }
                ToKeeper::Mine => {
                    let own = || self.boards.iter().filter(|(_, b)| b.account == token);
                    let mut cards: Vec<CardRow> = own().filter(|(_, b)| !b.card.1.is_empty())
                        .map(|(keep, b)| CardRow { keep: *keep, rev: b.card.0, card: b.card.1.clone() }).collect();
                    let active = own().filter(|(_, b)| !b.off).count() as u32;
                    let last = cards.split_off(cards.len() / 2);
                    let (off, limit) = (self.off, self.limit);
                    vec![FromKeeper::Mine { cards, more: true, active, off, limit },
                        FromKeeper::Mine { cards: last, more: false, active, off, limit }]
                }
                _ => vec![],
            }
        }

        fn only(&self) -> &Kept {
            assert_eq!(self.boards.len(), 1);
            self.boards.values().next().unwrap()
        }
        fn card(&self, ak: &[u8; 32]) -> Card {
            let keep = *self.boards.keys().next().unwrap();
            account::open_card(ak, &keep, &self.only().card.1).unwrap()
        }
        /// Records sent with a snapshot (a whole upload), and cards.
        fn uploads(&self) -> usize {
            self.log.iter().filter(|m| matches!(m, ToKeeper::Put { snapshot: Some(_), .. } | ToKeeper::PutV2 { snapshot: Some(_), .. })).count()
        }
    }

    struct Node { core: Core, clock: Rc<Cell<u64>>, store: Memory, seed: u8, up: BTreeSet<String>, later: Vec<Effect> }

    impl Node {
        fn new(seed: u8, mail: &str, ak: Option<[u8; 32]>) -> Self { Self::with_store(seed, mail, ak, Memory::default()) }
        fn with_store(seed: u8, mail: &str, ak: Option<[u8; 32]>, store: Memory) -> Self {
            let clock = Rc::new(Cell::new(1_000_100_000));
            let mut core = Core::new(Box::new(store.clone()), u64::from(seed));
            core.set_device(Box::new(Dev { key: SigningKey::from_bytes(&[seed; 32]), clock: clock.clone() }));
            core.access.client_id = "app".into();
            core.settings.set("syncConnection", Value::Text("internet".into())).unwrap();
            core.keep.keeper = Some(format!("{}@https://relay.test", id(KEEPER)));
            let mut n = Node { core, clock, store, seed, up: BTreeSet::new(), later: vec![] };
            n.sign_in(mail, ak);
            n
        }
        fn sign_in(&mut self, mail: &str, ak: Option<[u8; 32]>) {
            self.core.auth.user = Some(auth::User { email: mail.into(), name: mail.into(), ..Default::default() });
            self.core.access.token = Some(mail.into());
            self.core.auth.account_key = ak.map(|key| auth::AccountKey { key, key_gen: 1 });
        }
        fn id(&self) -> String { id(self.seed) }
        fn save_board(&self, board: &str, title: &str) {
            let doc = Board::from_items(title, vec![], u64::from(self.seed)).unwrap();
            crate::library::persist_snapshot(&self.core, board, title, &doc.snapshot().unwrap()).unwrap();
            crate::library::invalidate_cache(&self.core);
        }
        fn open(&mut self, board: &str) {
            let bytes = self.store.read(&format!("boards/{board}/doc.loro")).unwrap();
            self.core.board = Some(Board::from_snapshot(&bytes, u64::from(self.seed)).unwrap());
            self.core.board_id = Some(board.into());
        }
        fn close(&mut self, kp: &mut Keeper) {
            let board = self.core.board_id.clone().unwrap();
            let fx = sync::leave(&mut self.core, &board);
            self.pump(kp, fx);
            // `leave` is also what the user does by hand: the board stays shared.
            let mut cfg = sync::config(&self.core, &board);
            cfg.lan = true;
            sync::set_config(&self.core, &board, &cfg).unwrap();
            (self.core.board, self.core.board_id) = (None, None);
        }
        fn frame(&mut self, board: Option<&str>, msg: &FromKeeper) -> Vec<Effect> {
            let bytes = wire::encode(msg).unwrap();
            sync::on_net(&mut self.core, match board {
                Some(b) => net::In::KeeperFrame { board: b.into(), bytes },
                None => net::In::KeeperAccountFrame { bytes },
            })
        }
        fn hello() -> FromKeeper {
            FromKeeper::Hello {
                v: 1,
                caps: vec![account::cap_account(), ref_keep::cap_device_add()],
                limits: wire::Limits { account: wire::ACCOUNT_NEEDED, ..Default::default() },
            }
        }
        /// The connection without a board comes up and the account is verified.
        fn connect(&mut self, kp: &mut Keeper) {
            self.frame(None, &Self::hello());
            let fx = self.frame(None, &FromKeeper::Account { ok: true, why: 0 });
            self.pump(kp, fx);
        }
        /// Carry effects to the keeper and its answers back until nothing is left.
        fn pump(&mut self, kp: &mut Keeper, fx: Vec<Effect>) {
            let mut todo = VecDeque::from(fx);
            let mut steps = 0;
            while let Some(effect) = todo.pop_front() {
                steps += 1;
                assert!(steps < 3000, "no end: {:?}", kp.log.last());
                let token = self.core.access.token.clone().unwrap_or_default();
                let (board, answers) = match effect {
                    Effect::Net(net::Out::KeepOpen { board, keep, after, proof }) => {
                        if self.up.insert(board.clone()) {
                            // What was sent before the connection is lost.
                            todo.retain(|e| !matches!(e, Effect::Net(net::Out::KeepSend { board: b, .. }) if *b == board));
                            todo.extend(sync::on_net(&mut self.core, net::In::KeeperUp { board: board.clone() }));
                            todo.extend(self.frame(Some(&board), &Self::hello()));
                        }
                        let node = self.id();
                        (Some(board), kp.open(&token, &node, keep, proof.as_deref(), after))
                    }
                    Effect::Net(net::Out::KeepSend { board, frame }) => {
                        let answers = kp.answer(&token, &self.id(), wire::decode(&frame).unwrap());
                        (Some(board), answers)
                    }
                    Effect::Net(net::Out::KeepAccountSend { frame }) =>
                        (None, kp.answer(&token, &self.id(), wire::decode(&frame).unwrap())),
                    Effect::Net(net::Out::KeepClose { board }) => { self.up.remove(&board); continue; }
                    // The shell opens the board, here in the same tab.
                    Effect::OpenIntent(intent) => {
                        todo.extend(self.core.dispatch(Event::ExecuteOpen(intent.source), &Default::default()));
                        continue;
                    }
                    _ => continue,
                };
                for msg in answers { todo.extend(self.frame(board.as_deref(), &msg)); }
            }
        }
        /// Effects of a call made by the test: carried out with the next [`Node::ticks`].
        fn does(&mut self, fx: anyhow::Result<Vec<Effect>>) { self.later.extend(fx.unwrap()); }
        fn ticks(&mut self, kp: &mut Keeper, count: usize) {
            let fx = std::mem::take(&mut self.later);
            self.pump(kp, fx);
            for _ in 0..count {
                self.clock.set(self.clock.get() + 500);
                let fx = self.core.dispatch(Event::Tick, &Default::default());
                self.pump(kp, fx);
            }
        }
        /// Ticks without a connection.
        fn offline_ticks(&mut self, count: usize) -> Vec<Effect> {
            (0..count).flat_map(|_| {
                self.clock.set(self.clock.get() + 500);
                self.core.dispatch(Event::Tick, &Default::default())
            }).collect()
        }
        fn rec(&self) -> SignedAccess { access::record(&self.core, B).unwrap() }
        fn own(&self) -> String { access::account_public(&self.core, B).unwrap() }
        /// Access record of another device, as its peer connection would bring it.
        fn from_peer(&mut self, from: &Node) {
            let peer = from.id();
            for rec in access::history(&from.core, B) {
                let msg = serde_json::to_vec(&serde_json::json!({ "record": rec })).unwrap();
                let fx = access::on_message(&mut self.core, B, &peer, &msg);
                self.does(fx);
            }
        }
        /// First contact: wait to be admitted by `from`.
        fn admit(&mut self, from: &Node) {
            let rec = from.rec();
            self.core.access.pending.insert(B.into(), access::Pending {
                owner: from.id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
            });
            let msg = serde_json::to_vec(&serde_json::json!({ "record": rec })).unwrap();
            let fx = access::on_message(&mut self.core, B, &from.id(), &msg);
            self.does(fx);
            assert_eq!(self.rec(), rec);
        }
        /// The board is shared here.
        fn share(&self) {
            let mut cfg = sync::config(&self.core, B);
            cfg.lan = true;
            sync::set_config(&self.core, B, &cfg).unwrap();
        }
        /// This device has `from`'s record and its own `joined` after it.
        fn admit_tail(&mut self, from: &Node, joined: &SignedAccess) {
            let log = serde_json::to_vec(&[&from.rec(), joined]).unwrap();
            access::tests::pin(&mut self.core, B, &from.id());
            self.core.store.write(&format!("access/{B}.log.json"), &log).unwrap();
            self.core.store.write(&format!("access/{B}.json"), &serde_json::to_vec(joined).unwrap()).unwrap();
            assert_eq!(self.rec(), *joined);
        }
        /// Save the next record, signed by this device.
        fn change_access(&mut self, edit: impl FnOnce(&mut access::AccessBody)) {
            let next = access::tests::signed_by(self.seed, &self.rec(), edit);
            let me = self.id();
            let msg = serde_json::to_vec(&serde_json::json!({ "record": next })).unwrap();
            let fx = access::on_message(&mut self.core, B, &me, &msg);
            self.does(fx);
            assert_eq!(self.rec(), next);
        }
        fn add_member(&mut self, email: &str, role: Role, node: String) {
            self.change_access(|b| b.members.push(access::Member {
                email: email.into(), name: String::new(), role, nodes: vec![node], picture: String::new(),
                expires_ms: None, sub: String::new(),
            }));
        }
        fn notices(&self) -> bool {
            self.core.sync.toasts.push_count > 0
        }
        fn errors(&self) -> bool {
            self.core.sync.toasts.items.iter().any(|t| t.tone == crate::ui::ToastTone::Error)
        }
    }

    fn device(seed: u8, kp: &mut Keeper) -> Node {
        let mut n = Node::new(seed, A_MAIL, Some(AK));
        n.connect(kp);
        n
    }

    /// Device 7 with one open board that is online with its card.
    fn published(kp: &mut Keeper) -> Node {
        let mut a = device(7, kp);
        a.save_board(B, "Plans");
        a.open(B);
        a.ticks(kp, 8);
        assert_eq!(kp.card(&AK).title, "Plans");
        a
    }

    /// [`published`], and device 8 of the same account as an owner device with the same records, board open.
    fn two_devices(kp: &mut Keeper) -> (Node, Node) {
        let mut a = published(kp);
        a.change_access(|b| b.members[0].nodes.push(id(8)));
        a.ticks(kp, 8);
        let mut b = device(8, kp);
        b.admit(&a);
        b.share();
        b.save_board(B, "Plans");
        b.open(B);
        b.ticks(kp, 12);
        assert!(keep::is_kept(&b.core, B));
        assert!(card_current(&a.core, B) && card_current(&b.core, B));
        (a, b)
    }

    fn keep_head(rec: &SignedKeep) -> Head { record::verify(rec).unwrap().0 }

    fn acl(b: &Kept) -> record::Acl { record::verify(b.records.last().unwrap()).unwrap().1 }

    /// The account's key opens the current board key of the newest record.
    fn entry_opens(n: &Node, b: &Kept) -> bool {
        let (head, acl) = record::verify(b.records.last().unwrap()).unwrap();
        let key = account::board_key(&AK, B);
        let Some(entry) = acl.account else { return false };
        entry.key == key.verifying_key().to_bytes() && head.signers.contains(&entry.key) && head.owners.contains(&entry.key)
            && ref_keep::keys::open(&key.to_bytes(), &head.keep_id, head.epoch, &entry.wrap).is_ok()
            && n.rec().body.recovery.contains(&hex(&entry.key))
    }

    #[test]
    fn an_open_or_closed_unshared_board_ends_kept_with_the_entry_and_a_card() {
        for open in [true, false] {
            let mut kp = Keeper::new();
            let mut a = Node::new(7, A_MAIL, Some(AK));
            a.save_board(B, "Plans");
            if open { a.open(B); }
            a.connect(&mut kp);
            a.ticks(&mut kp, 12);
            assert!(entry_opens(&a, kp.only()), "open: {open}");
            // A build that does not know `Acl.account` reads the same signed record.
            #[derive(Deserialize)]
            struct OldAcl { nodes: Vec<record::NodeEntry> }
            let rec = kp.only().records.last().unwrap();
            assert_eq!(serde_json::from_slice::<OldAcl>(&rec.acl).unwrap().nodes.len(), 1);
            let card = kp.card(&AK);
            assert_eq!((card.title.as_str(), card.board.as_str()), ("Plans", B));
            assert_eq!(records(&card).last(), Some(&a.rec()));
            assert_eq!(a.rec().body.rev, 1, "a new record starts with the entry");
            assert_eq!(local_state(&a.core, B), LocalState::Online);
            assert!(online_copy(&a.core, B) && enabled(&a.core));
            assert_eq!(kp.uploads(), 1);
            // Nothing more to do: a quiet minute sends nothing.
            let sent = kp.log.len();
            a.ticks(&mut kp, 120);
            assert_eq!(kp.log.len(), sent, "{:?}", kp.log.last());
        }
    }

    #[test]
    fn online_word_tracks_upload_ack_connection_and_board_preference() {
        let mut kp = Keeper::new();
        let mut a = Node::new(7, A_MAIL, Some(AK));
        a.save_board(B, "Plans");
        a.open(B);
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Saving));
        a.connect(&mut kp);
        a.ticks(&mut kp, 8);
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Saved));

        a.core.dispatch(Event::Net(net::In::KeeperDown { board: B.into() }), &Default::default());
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Offline));
        a.core.dispatch(Event::Net(net::In::KeeperUp { board: B.into() }), &Default::default());
        a.core.sync.lan_fallback.insert(B.into());
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Offline));
        a.core.sync.lan_fallback.remove(B);
        a.core.settings.set("syncConnection", Value::Text("lan".into())).unwrap();
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::OnlyHere));
        keep::set_online_off(&a.core, B, true);
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Off));

        a.core.auth.user = Some(auth::User { email: "different@example.com".into(), ..Default::default() });
        assert_eq!(online_word(&a.core, B), None);
    }

    #[test]
    fn saving_online_uses_the_preference_on_new_and_existing_boards() {
        for (raw, expected) in [
            ("{}", true),
            (r#"{"keepDefault":"ask"}"#, true),
            (r#"{"keepDefault":"always"}"#, true),
            (r#"{"keepDefault":"never"}"#, false),
        ] {
            let mut a = Node::new(7, A_MAIL, Some(AK));
            a.core.settings = crate::settings::Settings::from_json(raw);
            a.save_board(B, "Existing board");
            for board in [B, "new-board"] {
                assert_eq!(saving_online(&a.core, board), expected, "{raw} {board}");
                for preference in [true, false] {
                    sync::set_config(&a.core, board, &sync::BoardSyncConfig {
                        keep: Some(preference), ..Default::default()
                    }).unwrap();
                    assert_eq!(saving_online(&a.core, board), preference);
                }
                keep::set_online_off(&a.core, board, true);
                assert_eq!(online_word(&a.core, board), Some(OnlineWord::Off));
            }
        }
    }

    #[test]
    fn migration_notifies_only_when_an_existing_board_starts_saving() {
        let mut a = Node::new(7, A_MAIL, Some(AK));
        a.save_board(B, "Paused");
        a.save_board("stopped", "Stopped");
        sync::set_config(&a.core, B, &sync::BoardSyncConfig { keep: Some(false), ..Default::default() }).unwrap();
        keep::set_online_off(&a.core, "stopped", true);
        a.core.set_capabilities(crate::Capabilities::all());
        assert!(!a.notices());
        assert_eq!(online_word(&a.core, B), Some(OnlineWord::Off));
        assert_eq!(online_word(&a.core, "stopped"), Some(OnlineWord::Off));

        a.save_board("local", "Existing local board");
        a.store.write("settings.json", b"{}").unwrap();
        let mut restored = Node::with_store(7, A_MAIL, Some(AK), a.store.clone());
        restored.core.set_capabilities(crate::Capabilities::all());
        assert!(restored.notices());
        let mut restart = Node::with_store(7, A_MAIL, Some(AK), a.store);
        restart.core.set_capabilities(crate::Capabilities::all());
        assert!(!restart.notices());
    }

    #[test]
    fn saving_can_resume_on_the_cooldown_date() {
        let mut a = Node::new(7, A_MAIL, Some(AK));
        a.save_board(B, "Plans");
        let date = a.clock.get() + 1;
        sync::set_config(&a.core, B, &sync::BoardSyncConfig {
            online_off: true, again_ms: Some(date), ..Default::default()
        }).unwrap();
        save_online_again(&mut a.core, B);
        assert!(!saving_online(&a.core, B));
        assert!(a.core.devsync.queue.is_empty());
        a.clock.set(date);
        save_online_again(&mut a.core, B);
        assert!(saving_online(&a.core, B));
        assert_eq!(a.core.devsync.queue.front().map(String::as_str), Some(B));
        assert_eq!(sync::config(&a.core, B).again_ms, None);
    }

    #[test]
    fn a_closed_board_kept_before_gets_entry_and_card_without_an_upload() {
        let mut kp = Keeper::new();
        let mut a = Node::new(7, A_MAIL, None);
        a.save_board(B, "Plans");
        a.open(B);
        let fx = sync::host(&mut a.core, B);
        a.pump(&mut kp, fx);
        let fx = keep::turn_on(&mut a.core, B).unwrap();
        a.pump(&mut kp, fx);
        a.frame(Some(B), &Node::hello());
        a.ticks(&mut kp, 4);
        assert!(acl(kp.only()).account.is_none());
        a.close(&mut kp);
        a.core.auth.account_key = Some(auth::AccountKey { key: AK, key_gen: 1 });
        a.connect(&mut kp);
        a.ticks(&mut kp, 12);
        assert_eq!((a.rec().body.rev, kp.uploads()), (2, 1));
        assert!(entry_opens(&a, kp.only()));
        assert_eq!(records(&kp.card(&AK)).len(), 2);
        assert!(keep::background(&a.core).is_none() && a.core.devsync.job.is_none());
    }

    #[test]
    fn the_account_entry_and_a_recovery_key_do_not_replace_each_other() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        let first = a.own();
        assert!(!access::has_user_recovery(&a.core, B));
        let fx = access::create_recovery(&mut a.core, B);
        a.does(fx);
        let fx = access::create_recovery(&mut a.core, B);
        a.does(fx);
        let keys = a.rec().body.recovery;
        assert!(keys.len() == 2 && keys.contains(&first) && access::has_user_recovery(&a.core, B));
        let user = keys.iter().find(|k| **k != first).unwrap().clone();
        a.core.auth.account_key = Some(auth::AccountKey { key: [6; 32], key_gen: 2 });
        a.ticks(&mut kp, 12);
        let keys = a.rec().body.recovery;
        assert!(keys.len() == 2 && keys.contains(&user) && keys.contains(&a.own()) && a.own() != first);
        assert_eq!(hex(&acl(kp.only()).account.unwrap().key), a.own());
        assert_eq!(kp.card(&[6; 32]).title, "Plans");
        let said: Vec<String> = access::activity(&a.core, B).into_iter().map(|e| e.summary).collect();
        assert_eq!(said, ["Linked this board to your account", "Created a recovery key", "Created a recovery key", "Shared the board"]);
    }

    #[test]
    fn the_entry_survives_re_seals_and_is_put_back_when_an_old_build_dropped_it() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.add_member("min@example.com", Role::Manager, id(10));
        a.add_member("eve@example.com", Role::Editor, id(11));
        a.ticks(&mut kp, 8);
        // A manager with another account re-seals: the entry is carried over, with the new key.
        let mut m = Node::new(10, "min@example.com", Some([8; 32]));
        m.connect(&mut kp);
        m.admit(&a);
        m.save_board(B, "Plans");
        m.open(B);
        let fx = sync::host(&mut m.core, B);
        m.does(Ok(fx));
        m.ticks(&mut kp, 12);
        let epoch = |kp: &Keeper| record::verify(kp.only().records.last().unwrap()).unwrap().0.epoch;
        assert_eq!(epoch(&kp), 1);
        let fx = access::remove(&mut m.core, B, "eve@example.com");
        m.does(fx);
        m.ticks(&mut kp, 12);
        assert_eq!(epoch(&kp), 2);
        a.from_peer(&m);
        assert!(entry_opens(&a, kp.only()));
        // The owner's own device without a devsync build: same record, no entry.
        let (head, mut acl) = record::verify(kp.only().records.last().unwrap()).unwrap();
        acl.account = None;
        let mut head = head.clone();
        (head.rev, head.signer) = (head.rev + 1, SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes());
        let rec = record::sign(&head, &acl, &SigningKey::from_bytes(&[7; 32])).unwrap();
        let keep = head.keep_id;
        kp.boards.get_mut(&keep).unwrap().records.push(rec.clone());
        let fx = a.frame(Some(B), &FromKeeper::Record { keep, record: rec });
        a.pump(&mut kp, fx);
        a.ticks(&mut kp, 8);
        assert!(entry_opens(&a, kp.only()));
    }

    #[test]
    fn limits_are_told_apart_and_one_big_board_does_not_stop_the_pass() {
        // Full or cooling down: said by the list, nothing is asked.
        for (limit, off, why) in [(0, 0, Why::Limit), (3, 3, Why::Cooldown)] {
            let mut kp = Keeper { limit, off, ..Keeper::new() };
            let mut a = Node::new(7, A_MAIL, Some(AK));
            a.save_board(B, "Plans");
            a.connect(&mut kp);
            a.ticks(&mut kp, 12);
            assert_eq!(local_state(&a.core, B), LocalState::OnlyHere(why));
            assert!(kp.log.iter().all(|m| matches!(m, ToKeeper::Mine)), "{:?}", kp.log);
        }
        // The keeper refuses the record although there is room: this board is too big.
        for open in [true, false] {
            let mut kp = Keeper { refuse: Some(wire::REASON_OVER_LIMIT), ..Keeper::new() };
            let mut a = Node::new(7, A_MAIL, Some(AK));
            a.save_board(B, "Plans");
            if open { a.open(B); }
            a.connect(&mut kp);
            a.ticks(&mut kp, 60);
            assert_eq!(local_state(&a.core, B), LocalState::OnlyHere(Why::TooBig), "open: {open}");
            assert_eq!(kp.uploads(), 1, "asked once");
        }
        // Too big before anything is sent; the next board goes up.
        let mut kp = Keeper::new();
        let mut a = Node::new(7, A_MAIL, Some(AK));
        let long: String = (0..6_000u64).map(|i| format!("{:x} ", i.wrapping_mul(0x9E37_79B9_7F4A_7C15))).collect();
        a.save_board("big", &long);
        a.save_board(B, "Plans");
        keep::set_snapshot_cap(15_000);
        a.connect(&mut kp);
        a.ticks(&mut kp, 20);
        keep::set_snapshot_cap(ref_keep::MAX_SNAPSHOT_BYTES);
        assert_eq!(local_state(&a.core, "big"), LocalState::OnlyHere(Why::TooBig));
        assert_eq!((local_state(&a.core, B), kp.uploads()), (LocalState::Online, 1));
        assert_eq!(counts(&a.core).unwrap().active, 1);
    }

    #[test]
    fn every_reason_to_stay_on_this_device_is_shown_and_sends_nothing() {
        type Set = fn(&mut Node);
        let keep_off: Set = |n| {
            sync::set_config(&n.core, B, &sync::BoardSyncConfig { keep: Some(false), ..Default::default() }).unwrap();
        };
        let cases: [(Set, Why); 7] = [
            (|n| n.core.settings.set("syncConnection", Value::Text("lan".into())).unwrap(), Why::InternetOff),
            (|n| n.core.settings.set("keepDefault", Value::Text("never".into())).unwrap(), Why::Stopped),
            (keep_off, Why::Stopped),
            (|n| keep::set_online_off(&n.core, B, true), Why::Stopped),
            (|n| n.core.auth.user = None, Why::SignIn),
            (|n| n.core.auth.account_key = None, Why::NeedsKey),
            (|n| access::save_join_link(&n.core, B, "https://miref.e18.us/b/board-1#g=1"), Why::NotMine),
        ];
        for open in [true, false] {
            for (set, why) in &cases {
                let mut kp = Keeper::new();
                let mut a = Node::new(7, A_MAIL, Some(AK));
                a.save_board(B, "Plans");
                if open { a.open(B); }
                set(&mut a);
                a.connect(&mut kp);
                a.ticks(&mut kp, 12);
                assert_eq!(local_state(&a.core, B), LocalState::OnlyHere(why.clone()), "open: {open}");
                assert!(kp.log.iter().all(|m| matches!(m, ToKeeper::Mine)), "{why:?}: {:?}", kp.log);
                assert!(access::record(&a.core, B).is_none());
            }
        }
    }

    #[test]
    fn a_copy_that_is_gone_is_made_again_only_when_asked() {
        for open in [true, false] {
            let mut kp = Keeper::new();
            let mut a = published(&mut kp);
            if !open { a.close(&mut kp); }
            kp.boards.clear();
            a.clock.set(a.clock.get() + keep::KEEP_OFF_RETENTION_MS + 1);
            let (keep, _) = (keep::keep_id(&a.core, B).unwrap(), ());
            if !open { a.frame(Some(B), &FromKeeper::Refused { keep, why: wire::REASON_NOT_KEPT }); }
            if open {
                let fx = keep::open(&mut a.core, B, None, None);
                a.pump(&mut kp, fx);
            }
            a.connect(&mut kp);
            a.ticks(&mut kp, 20);
            assert!(kp.boards.is_empty());
            assert_eq!(local_state(&a.core, B), LocalState::OnlyHere(Why::Gone), "open: {open}");
            save_online_again(&mut a.core, B);
            a.ticks(&mut kp, 20);
            assert_eq!(local_state(&a.core, B), LocalState::Online, "open: {open}");
            assert_eq!(kp.card(&AK).board, B);
        }
    }

    #[test]
    fn another_account_takes_unshared_boards_only_after_a_yes() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.close(&mut kp);
        a.save_board("second", "Second");
        a.sign_in(C_MAIL, Some([9; 32]));
        a.connect(&mut kp);
        a.ticks(&mut kp, 12);
        let uploads = kp.uploads();
        assert_eq!(uploads, 1);
        assert_eq!(local_state(&a.core, "second"), LocalState::OnlyHere(Why::OtherAccount));
        assert_eq!(local_state(&a.core, B), LocalState::Online, "still synced by the device key");
        assert!(!online_copy(&a.core, B));
        assert_eq!(claim_question(&a.core), Some(ClaimQuestion { first_email: A_MAIL.into() }));
        answer_claim(&mut a.core, false);
        a.ticks(&mut kp, 12);
        assert_eq!((claim_question(&a.core), kp.uploads()), (None, 1));
        // The first account goes on as before, whatever the other one answered.
        a.sign_in(A_MAIL, Some(AK));
        a.connect(&mut kp);
        a.ticks(&mut kp, 12);
        assert_eq!((local_state(&a.core, "second"), kp.uploads()), (LocalState::Online, 2));
        a.save_board("third", "Third");
        a.sign_in(C_MAIL, Some([9; 32]));
        a.connect(&mut kp);
        answer_claim(&mut a.core, true);
        a.ticks(&mut kp, 12);
        assert_eq!((local_state(&a.core, "third"), kp.uploads()), (LocalState::Online, 3));
        assert!(access::owned_by_account(&a.core, &access::record(&a.core, "third").unwrap().body));
    }

    #[test]
    fn the_list_shows_boards_of_other_devices_and_counts_what_it_cannot_read() {
        let mut kp = Keeper::new();
        published(&mut kp);
        let keep = *kp.boards.keys().next().unwrap();
        let mut b = device(8, &mut kp);
        assert_eq!(remote_boards(&b.core).len(), 1);
        assert_eq!((remote_boards(&b.core)[0].title.as_str(), remote_boards(&b.core)[0].keep), ("Plans", keep));
        assert_eq!(counts(&b.core), Some(Counts { active: 1, off: 0, limit: 20 }));
        // The floor of 30 s for the UI.
        assert!(refresh(&mut b.core).is_empty());
        b.clock.set(b.clock.get() + LIST_GAP_MS);
        change(&b.core, |s| { s.hidden.insert(hex(&keep)); });
        let fx = refresh(&mut b.core);
        b.pump(&mut kp, fx);
        assert_eq!((remote_boards(&b.core).len(), hidden(&b.core)), (0, 1));
        let mut other = Node::new(9, A_MAIL, Some([6; 32]));
        other.connect(&mut kp);
        assert_eq!((remote_boards(&other.core).len(), unreadable(&other.core)), (0, 1));
    }

    #[test]
    fn an_access_change_made_while_a_device_was_off_is_taken_from_the_card() {
        let mut kp = Keeper::new();
        let (mut a, mut b) = two_devices(&mut kp);
        let start = a.rec().body.rev;
        // A is off. B invites someone and edits.
        let fx = access::invite(&mut b.core, B, "eve@example.com", Role::Editor);
        b.does(fx);
        b.ticks(&mut kp, 12);
        b.core.board.as_mut().unwrap().commit(Command::Rename { title: "New name".into() }).unwrap();
        b.core.library.dirty = true;
        b.ticks(&mut kp, 12);
        assert_eq!(kp.card(&AK).title, "New name");
        // A comes back on the keeper only.
        a.up.clear();
        sync::on_net(&mut a.core, net::In::KeeperDown { board: B.into() });
        let fx = keep::restarted(&mut a.core);
        a.pump(&mut kp, fx);
        a.ticks(&mut kp, 12);
        assert_eq!(a.rec(), b.rec());
        assert_eq!(a.rec().body.rev, start + 1);
        assert_eq!(a.core.board.as_ref().unwrap().title(), "New name");
        assert!(card_current(&a.core, B) && !a.notices());
    }

    #[test]
    fn a_card_is_adopted_by_chain_or_directly_and_never_backwards() {
        let mut kp = Keeper::new();
        let (a, mut b) = two_devices(&mut kp);
        let old = kp.card(&AK);
        for mail in ["x@example.com", "y@example.com", "z@example.com"] {
            let fx = access::invite(&mut b.core, B, mail, Role::Viewer);
            b.does(fx);
        }
        b.ticks(&mut kp, 12);
        let full = kp.card(&AK);
        let newest = b.rec();
        let files = a.store.0.borrow().clone();
        // Each case starts from A's files.
        let fresh = || {
            let store = Memory::default();
            *store.0.borrow_mut() = files.clone();
            let mut n = Node::with_store(7, A_MAIL, Some(AK), store);
            n.core.devsync.supported = Some(true);
            n
        };
        let mut tail = full.clone();
        tail.access = vec![serde_json::to_string(&newest).unwrap()];
        for card in [&full, &tail] {
            let mut n = fresh();
            adopt_card(&mut n.core, B, card);
            assert_eq!(n.rec(), newest);
            // Older or equal: nothing.
            adopt_card(&mut n.core, B, &old);
            assert_eq!(n.rec(), newest);
        }
        let before = fresh().rec();
        // Another root, and another owner, however high the revision.
        let mut forged = tail.clone();
        let stranger = access::tests::signed_by(8, &newest, |b| b.owner_node = id(8));
        forged.access = vec![serde_json::to_string(&stranger).unwrap()];
        let mut foreign = tail.clone();
        foreign.access = vec![serde_json::to_string(&access::tests::signed_by(8, &newest, |b| b.members[0].email = C_MAIL.into())).unwrap()];
        for card in [forged, foreign] {
            let mut n = fresh();
            adopt_card(&mut n.core, B, &card);
            assert_eq!(n.rec(), before);
        }
    }

    #[test]
    fn the_device_whose_card_lost_ends_on_the_winners_record() {
        // (what A does, what B does, A is told)
        type Act = fn(&mut Node);
        let invite_a: Act = |n| { let fx = access::invite(&mut n.core, B, "from-a@example.com", Role::Editor); n.does(fx); };
        let invite_b: Act = |n| { let fx = access::invite(&mut n.core, B, "from-b@example.com", Role::Editor); n.does(fx); };
        let join: Act = |n| n.change_access(|b| b.members[0].nodes.push(id(21)));
        let cases: [(&str, Act, Act, bool, bool); 2] = [
            ("winner only added a device", invite_a, join, true, false),
            ("two hand-made changes", invite_a, invite_b, false, true),
        ];
        for (name, at_a, at_b, keeps_mine, told) in cases {
            let mut kp = Keeper::new();
            let (mut a, mut b) = two_devices(&mut kp);
            let start = a.rec().body.rev;
            at_a(&mut a);
            let lost = a.rec();
            at_b(&mut b);
            b.ticks(&mut kp, 12);
            assert_eq!(kp.only().card.0, start + 1, "{name}");
            a.ticks(&mut kp, 12);
            let end = a.rec();
            assert_eq!(end.body.rev, start + 2, "{name}");
            assert_eq!(end.body.members.iter().any(|m| m.email == "from-a@example.com"), keeps_mine, "{name}");
            let winner = records(&kp.card(&AK)).into_iter().find(|r| r.body.rev == start + 1).unwrap();
            assert_eq!(winner, b.rec(), "{name}");
            assert!(winner.body.members[0].nodes.iter().all(|n| end.body.members[0].nodes.contains(n)), "{name}");
            assert_eq!(a.notices(), told, "{name}");
            assert!(access::verify_next(&lost, &end).is_ok() && access::verify_next(&b.rec(), &end).is_ok(), "{name}");
            assert_eq!(kp.only().card.0, start + 2, "{name}");
            b.ticks(&mut kp, 12);
        }
        // This device only added itself: nothing of it is missed.
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        let mut b = device(8, &mut kp);
        // B signed itself in with the account's key while A changed something.
        let joined = access::tests::signed_with(&account::board_key(&AK, B), &a.rec(), |r| r.members[0].nodes.push(id(8)));
        b.save_board(B, "Plans");
        b.admit_tail(&a, &joined);
        invite_a(&mut a);
        a.ticks(&mut kp, 12);
        let list = records(&kp.card(&AK));
        let winner = a.rec();
        let (_, dropped) = access::settle_lost(&mut b.core, B, list, winner.body.rev - 1).unwrap().unwrap();
        assert!(!dropped && access::is_owner(&b.rec(), &b.id()) && access::verify_next(&winner, &b.rec()).is_ok());
        assert!(b.rec().body.members.iter().any(|m| m.email == "from-a@example.com"));
    }

    #[test]
    fn an_ownership_offer_takes_the_entry_out_until_it_is_cancelled() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.add_member(C_MAIL, Role::Editor, id(9));
        a.ticks(&mut kp, 8);
        let fx = access::transfer(&mut a.core, B, C_MAIL);
        a.does(fx);
        a.ticks(&mut kp, 12);
        assert!(a.rec().body.recovery.is_empty(), "not put back while the offer is open");
        assert!(acl(kp.only()).account.is_none());
        let b = device(8, &mut kp);
        assert!(remote_boards(&b.core).is_empty(), "no new device joins an offered board");
        let fx = access::cancel_transfer(&mut a.core, B);
        a.does(fx);
        a.ticks(&mut kp, 12);
        assert!(entry_opens(&a, kp.only()));
    }

    #[test]
    fn after_a_transfer_the_new_owner_makes_its_own_copy_and_the_old_one_goes() {
        // When A's device hears that C accepted: before C makes a copy, after it, or only with C's new keep record.
        for order in ["at once", "late", "with the new copy"] {
            let mut kp = Keeper::new();
            let mut a = published(&mut kp);
            a.add_member(C_MAIL, Role::Editor, id(9));
            let mut c = Node::new(9, C_MAIL, Some([9; 32]));
            c.connect(&mut kp);
            c.admit(&a);
            c.save_board(B, "Plans");
            c.open(B);
            let fx = sync::host(&mut c.core, B);
            c.does(Ok(fx));
            a.ticks(&mut kp, 8);
            c.ticks(&mut kp, 12);
            let first = *kp.boards.keys().next().unwrap();
            assert_eq!(keep::keep_id(&c.core, B), Some(first), "{order}");
            let fx = access::transfer(&mut a.core, B, C_MAIL);
            a.does(fx);
            a.ticks(&mut kp, 12);
            c.from_peer(&a);
            let fx = access::accept_transfer(&mut c.core, B);
            c.does(fx);
            let accepted = c.rec();
            let hear = |a: &mut Node, kp: &mut Keeper| {
                let bytes = serde_json::to_vec(&serde_json::json!({ "record": accepted })).unwrap();
                let fx = sync::on_net(&mut a.core, net::In::Access { board: B.into(), node: id(9), bytes });
                a.pump(kp, fx);
                assert!(kp.boards[&first].card.1.is_empty(), "the old account's card is deleted");
            };
            let peer_keep = |n: &mut Node, kp: &mut Keeper, rec: &SignedKeep| {
                let bytes = wire::encode(rec).unwrap();
                let fx = sync::on_net(&mut n.core, net::In::KeepRecord { board: B.into(), node: "peer".into(), bytes });
                n.pump(kp, fx);
            };
            if order == "at once" { hear(&mut a, &mut kp); }
            c.ticks(&mut kp, 12);
            c.ticks(&mut kp, if order == "at once" { 1 } else { 130 });
            assert_eq!(kp.boards.len(), 2, "{order}");
            let keep = *kp.boards.keys().find(|k| **k != first).unwrap();
            assert_eq!((kp.boards[&keep].account.as_str(), keep::keep_id(&c.core, B)), (C_MAIL, Some(keep)), "{order}");
            assert_eq!(account::open_card(&[9; 32], &keep, &kp.boards[&keep].card.1).unwrap().title, "Plans");
            assert_eq!(kp.boards[&first].off, order == "at once", "{order}");
            if order == "late" {
                hear(&mut a, &mut kp);
                let old = kp.boards[&first].records.last().unwrap().clone();
                peer_keep(&mut c, &mut kp, &old);
            } else {
                a.from_peer(&c);
                a.later.clear();
                let new = kp.boards[&keep].records.last().unwrap().clone();
                peer_keep(&mut a, &mut kp, &new);
                assert_eq!(keep::keep_id(&a.core, B), Some(keep), "{order}");
            }
            assert!(kp.boards[&first].off, "{order}");
        }
    }

    #[test]
    fn a_tab_that_does_not_lead_works_on_its_own_board_only() {
        let mut kp = Keeper::new();
        let mut lead = Node::new(7, A_MAIL, Some(AK));
        lead.save_board(B, "Plans");
        lead.save_board("second", "Second");
        lead.core.dispatch(Event::Account(hub::In::Role { lead: true, others: true, open: vec![B.into()] }), &Default::default());
        lead.connect(&mut kp);
        lead.ticks(&mut kp, 12);
        assert_eq!(kp.card(&AK).board, "second");
        let mut tab = Node::with_store(7, A_MAIL, None, lead.store.clone());
        tab.open(B);
        tab.core.dispatch(Event::Account(hub::In::Role { lead: false, others: true, open: vec![] }), &Default::default());
        let view = hub::View {
            sub: lead.core.auth.user.as_ref().map(|u| u.sub.clone()).unwrap_or_default(),
            key: lead.core.auth.account_key.clone(), akey: Default::default(), devsync: lead.core.devsync.view.clone(),
        };
        tab.core.dispatch(Event::Account(hub::In::View(Box::new(view))), &Default::default());
        tab.ticks(&mut kp, 12);
        assert_eq!(kp.boards.len(), 2);
        assert!(kp.boards.values().all(|b| !b.card.1.is_empty()));
        lead.ticks(&mut kp, 12);
        assert_eq!(local_state(&lead.core, B), LocalState::Online);
        assert!(lead.offline_ticks(4).iter().all(|e| !matches!(e, Effect::Net(_))));
    }

    // ---------- a new device ----------

    fn clicks(n: &mut Node, kp: &mut Keeper) {
        let keep = remote_boards(&n.core)[0].keep;
        let fx = open_remote(&mut n.core, keep);
        assert_eq!(opening(&n.core), Some(keep));
        n.pump(kp, fx);
    }

    /// The board of device 7, opened on device `seed` of the same account.
    fn opened(kp: &mut Keeper, seed: u8) -> Node {
        let mut n = device(seed, kp);
        clicks(&mut n, kp);
        n.ticks(kp, 6);
        n
    }

    fn owner_here(n: &Node, kp: &Keeper) -> bool {
        let head = keep_head(kp.only().records.last().unwrap());
        let me = n.id();
        access::record(&n.core, B).is_some_and(|r| access::is_owner(&r, &me))
            && head.owners.iter().any(|o| hex(o) == me) && acl(kp.only()).nodes.iter().any(|x| hex(&x.key) == me && x.write)
    }

    fn rename(n: &mut Node, title: &str) {
        n.core.board.as_mut().unwrap().commit(Command::Rename { title: title.into() }).unwrap();
        n.core.library.dirty = true;
    }

    /// The same device after a restart: what was not on disk is gone.
    fn restarted(n: Node, kp: &mut Keeper) -> Node {
        let mut next = Node::with_store(n.seed, A_MAIL, Some(AK), n.store.clone());
        next.clock.set(n.clock.get() + 1_000);
        kp.signed_in.remove(&next.id());
        next.connect(kp);
        next
    }

    #[test]
    fn a_new_device_opens_a_board_while_the_first_one_is_off_and_edits_go_both_ways() {
        for strict in [false, true] {
            let mut kp = Keeper { strict, ..Keeper::new() };
            let mut a = published(&mut kp);
            a.add_member("min@example.com", Role::Manager, id(10));
            a.ticks(&mut kp, 8);
            let mut m = Node::new(10, "min@example.com", Some([8; 32]));
            m.connect(&mut kp);
            m.admit(&a);
            m.save_board(B, "Plans");
            m.open(B);
            let fx = sync::host(&mut m.core, B);
            m.does(Ok(fx));
            m.ticks(&mut kp, 8);
            a.close(&mut kp);
            let mut b = opened(&mut kp, 8);
            assert!(owner_here(&b, &kp), "strict: {strict}");
            assert_eq!((opening(&b.core), b.core.board_id.as_deref()), (None, Some(B)), "it opens where it was clicked");
            assert!(remote_boards(&b.core).is_empty() && !joining(&b.core, B));
            assert!(access::verify_next(&a.rec(), &b.rec()).is_ok(), "a build without devsync takes it");
            let heads: Vec<_> = kp.only().records.iter().map(keep_head).collect();
            assert!(heads.windows(2).all(|w| record::verify_head_next(&w[0], &w[1]).is_ok()));
            b.ticks(&mut kp, 6);
            assert!(!sync::read_only(&b.core));
            rename(&mut b, "From B");
            b.ticks(&mut kp, 8);
            b.close(&mut kp);
            // A manager's device takes B's revision and its keep record.
            m.from_peer(&b);
            m.up.clear();
            sync::on_net(&mut m.core, net::In::KeeperDown { board: B.into() });
            let fx = keep::restarted(&mut m.core);
            m.pump(&mut kp, fx);
            m.ticks(&mut kp, 4);
            assert_eq!(m.core.board.as_ref().unwrap().title(), "From B");
            // A starts with its old access revision and was never on together with B.
            let mut a = restarted(a, &mut kp);
            a.open(B);
            a.ticks(&mut kp, 12);
            assert_eq!(a.rec(), b.rec());
            assert_eq!(a.core.board.as_ref().unwrap().title(), "From B");
            assert!(!keep::pinned(&a.core, B) && !a.notices() && card_current(&a.core, B));
        }
    }

    #[test]
    fn two_devices_that_join_at_the_same_time_both_end_as_owners() {
        let mut kp = Keeper::new();
        let a = published(&mut kp);
        let start = a.rec().body.rev;
        let (mut b, mut c) = (device(8, &mut kp), device(9, &mut kp));
        // B's card is in, its keep record is not: C writes its card on the same base.
        kp.lose_records = true;
        clicks(&mut b, &mut kp);
        b.ticks(&mut kp, 1);
        assert_eq!(kp.only().card.0, start + 1);
        clicks(&mut c, &mut kp);
        c.ticks(&mut kp, 1);
        kp.lose_records = false;
        assert_eq!((kp.only().card.0, c.rec().body.rev), (start + 2, start + 2));
        for _ in 0..80 {
            b.ticks(&mut kp, 1);
            c.ticks(&mut kp, 1);
        }
        let nodes = &c.rec().body.members[0].nodes;
        assert!([id(7), id(8), id(9)].iter().all(|n| nodes.contains(n)));
        assert!(owner_here(&c, &kp) && acl(kp.only()).nodes.iter().any(|n| hex(&n.key) == id(8)));
        assert!(owner_here(&b, &kp));
    }

    #[test]
    fn a_join_that_was_cut_off_is_finished_after_a_restart() {
        // The answer to the card was lost, or the record was saved and the keep record did not go out.
        for lost_answer in [true, false] {
            let mut kp = Keeper::new();
            let a = published(&mut kp);
            let start = a.rec().body.rev;
            let mut b = device(8, &mut kp);
            (kp.lose_card_ack, kp.lose_records) = (lost_answer, !lost_answer);
            clicks(&mut b, &mut kp);
            b.ticks(&mut kp, 1);
            assert_eq!(b.rec().body.rev, start + u64::from(!lost_answer));
            assert_eq!(kp.only().card.0, start + 1);
            (kp.lose_card_ack, kp.lose_records) = (false, false);
            assert!(!owner_here(&b, &kp));
            let mut b = restarted(b, &mut kp);
            b.ticks(&mut kp, 12);
            assert!(owner_here(&b, &kp), "lost answer: {lost_answer}");
            assert_eq!(b.rec().body.rev, start + 1, "no second revision");
            assert!(!joining(&b.core, B));
        }
    }

    #[test]
    fn a_card_that_proves_nothing_is_not_listed_and_does_not_open() {
        type Edit = fn(&mut Card);
        fn set(c: &mut Card, key: SigningKey, edit: impl FnOnce(&mut access::AccessBody)) {
            let last = records(c).pop().unwrap();
            c.access = vec![serde_json::to_string(&access::tests::signed_with(&key, &last, edit)).unwrap()];
        }
        let cases: [(&str, Edit); 6] = [
            ("not signed by its owner", |c| set(c, SigningKey::from_bytes(&[66; 32]), |_| {})),
            ("another owner", |c| set(c, SigningKey::from_bytes(&[7; 32]), |b| b.members[0].email = C_MAIL.into())),
            ("an open offer", |c| set(c, SigningKey::from_bytes(&[7; 32]), |b| b.pending_owner = C_MAIL.into())),
            ("no account entry", |c| set(c, SigningKey::from_bytes(&[7; 32]), |b| b.recovery.clear())),
            ("another keep id", |c| c.founder = [3; 32]),
            ("another board", |c| c.board = "board-2".into()),
        ];
        for (name, edit) in cases {
            let mut kp = Keeper::new();
            published(&mut kp);
            let keep = *kp.boards.keys().next().unwrap();
            let mut b = device(8, &mut kp);
            let mut card = kp.card(&AK);
            edit(&mut card);
            kp.boards.get_mut(&keep).unwrap().card.1 = account::seal_card(&AK, &keep, &card);
            let fx = send_list(&mut b.core);
            b.pump(&mut kp, fx);
            assert!(remote_boards(&b.core).is_empty(), "{name}");
            // A click on what the list showed before.
            b.core.devsync.cards.insert(keep, (kp.only().card.0, card.clone()));
            let sent = kp.log.len();
            let fx = open_remote(&mut b.core, keep);
            if !matches!(name, "another keep id" | "another board") {
                assert!(fx.iter().all(|e| !matches!(e, Effect::Net(_))), "{name}");
                b.pump(&mut kp, fx);
                b.ticks(&mut kp, 4);
                assert_eq!(kp.log.len(), sent, "{name}");
                assert!(!exists(&b.core, B) && access::record(&b.core, B).is_none() && opening(&b.core).is_none(), "{name}");
            }
        }
    }

    /// Carry access messages between two devices that are on together, starting with `from` seeing `to`.
    fn meet(from: &mut Node, to: &mut Node, kp: &mut Keeper) {
        let peer = to.id();
        let mut todo: VecDeque<(bool, Vec<Effect>)> = VecDeque::from([(true,
            sync::on_net(&mut from.core, net::In::PeerSeen { board: B.into(), node: peer }))]);
        for _ in 0..20 {
            let Some((mine, fx)) = todo.pop_front() else { return };
            let (a, b) = if mine { (&mut *from, &mut *to) } else { (&mut *to, &mut *from) };
            let (me, other) = (a.id(), b.id());
            for effect in fx {
                match effect {
                    Effect::Net(net::Out::Access { node, bytes, .. }) if node == other =>
                        todo.push_back((!mine, sync::on_net(&mut b.core, net::In::Access { board: B.into(), node: me.clone(), bytes }))),
                    Effect::Net(net::Out::Access { .. }) => {}
                    other => a.pump(kp, vec![other]),
                }
            }
        }
        panic!("no end");
    }

    /// A is off, the manager 10 changed access, device 8 opened the board: its card is older than the keep record.
    fn opened_behind(kp: &mut Keeper) -> (Node, Node, Node) {
        let mut a = published(kp);
        a.add_member("min@example.com", Role::Manager, id(10));
        a.add_member(C_MAIL, Role::Editor, id(9));
        a.ticks(kp, 8);
        let mut m = Node::new(10, "min@example.com", None);
        m.connect(kp);
        m.admit(&a);
        m.save_board(B, "Plans");
        m.open(B);
        let fx = sync::host(&mut m.core, B);
        m.does(Ok(fx));
        m.ticks(kp, 8);
        a.close(kp);
        for mail in ["x@example.com", "y@example.com"] {
            let fx = access::invite(&mut m.core, B, mail, Role::Viewer);
            m.does(fx);
            m.ticks(kp, 4);
        }
        let mut b = opened(kp, 8);
        b.ticks(kp, 4);
        assert_eq!(b.core.board_id.as_deref(), Some(B));
        assert!(sync::read_only(&b.core) && joining(&b.core, B) && !owner_here(&b, kp));
        assert_eq!(b.rec(), a.rec());
        (a, b, m)
    }

    #[test]
    fn a_card_older_than_the_keep_record_opens_read_only_until_a_member_is_on() {
        let mut kp = Keeper::new();
        let (_, mut b, mut m) = opened_behind(&mut kp);
        meet(&mut b, &mut m, &mut kp);
        assert_eq!(b.rec(), m.rec());
        b.ticks(&mut kp, 12);
        assert!(owner_here(&b, &kp) && !sync::read_only(&b.core) && !joining(&b.core, B));
        assert_eq!((b.rec().body.rev, kp.only().card.0), (m.rec().body.rev + 1, m.rec().body.rev + 1));
        assert!(access::verify_next(&m.rec(), &b.rec()).is_ok());
    }

    #[test]
    fn a_board_that_was_given_away_does_not_let_the_old_account_in() {
        // The keeper refuses the old account's key.
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        let mut late = device(8, &mut kp);
        a.add_member(C_MAIL, Role::Editor, id(9));
        let fx = access::transfer(&mut a.core, B, C_MAIL);
        a.does(fx);
        a.ticks(&mut kp, 12);
        clicks(&mut late, &mut kp);
        late.ticks(&mut kp, 4);
        assert!(!exists(&late.core, B) && access::record(&late.core, B).is_none() && opening(&late.core).is_none());
        assert!(late.notices());
        // A copy that opened read-only before goes when a member says whose the board is.
        let mut kp = Keeper::new();
        let (mut a, mut b, mut m) = opened_behind(&mut kp);
        a.from_peer(&m);
        let fx = access::transfer(&mut a.core, B, C_MAIL);
        a.does(fx);
        m.from_peer(&a);
        assert!(m.rec().body.recovery.is_empty());
        meet(&mut b, &mut m, &mut kp);
        assert!(!exists(&b.core, B) && b.core.board_id.is_none() && b.notices());
        b.ticks(&mut kp, 12);
        let fx = send_list(&mut b.core);
        b.pump(&mut kp, fx);
        assert!(remote_boards(&b.core).is_empty() && !exists(&b.core, B));
        assert!(!m.rec().body.members.iter().any(|x| x.nodes.contains(&id(8))));
    }

    #[test]
    fn a_take_down_on_one_device_stops_every_upload_of_the_other() {
        let mut kp = Keeper::new();
        let (mut a, mut b) = two_devices(&mut kp);
        b.close(&mut kp);
        let fx = sync::stop_sharing(&mut a.core, B);
        a.pump(&mut kp, fx);
        let uploads = kp.uploads();
        b.open(B);
        b.ticks(&mut kp, 6);
        b.close(&mut kp);
        b.connect(&mut kp);
        b.ticks(&mut kp, 12);
        assert!(keep::online_off(&b.core, B));
        assert_eq!((local_state(&b.core, B), kp.uploads()), (LocalState::OnlyHere(Why::Stopped), uploads));
        b.open(B);
        let fx = sync::leave(&mut b.core, B);
        b.pump(&mut kp, fx);
        let fx = sync::host(&mut b.core, B);
        b.pump(&mut kp, fx);
        assert!(!keep::online_off(&b.core, B));
    }

    #[test]
    fn delete_removes_the_board_here_or_online_too_and_nothing_when_the_keeper_refuses() {
        for open in [true, false] {
            let mut kp = Keeper::new();
            let mut a = published(&mut kp);
            if !open { a.close(&mut kp); }
            a.connect(&mut kp);
            a.ticks(&mut kp, 12);
            assert!(online_copy(&a.core, B));
            let fx = delete(&mut a.core, B, DeleteMode::DeviceOnly);
            a.pump(&mut kp, fx);
            let again = |a: &mut Node, kp: &mut Keeper| { let fx = send_list(&mut a.core); a.pump(kp, fx); };
            again(&mut a, &mut kp);
            a.ticks(&mut kp, 4);
            assert!(!exists(&a.core, B) && a.core.board_id.is_none() && !kp.only().off, "open: {open}");
            assert_eq!((remote_boards(&a.core).len(), hidden(&a.core)), (0, 1));
            // Another device still opens it, and so does this one after "Show".
            assert!(owner_here(&opened(&mut kp, 8), &kp));
            let fx = show_hidden(&mut a.core);
            a.pump(&mut kp, fx);
            assert_eq!((remote_boards(&a.core).len(), hidden(&a.core)), (1, 0));
            clicks(&mut a, &mut kp);
            a.ticks(&mut kp, 6);
            assert!(exists(&a.core, B) && owner_here(&a, &kp) && a.core.board_id.is_some(), "open: {open}");
            assert!(!saved_board(&a.core, B).joining, "it was an owner already: nothing is left to join");
        }
        for open in [true, false] {
            for (refuse, answers) in [(false, true), (true, true), (false, false)] {
                let mut kp = Keeper::new();
                let (mut a, mut b) = two_devices(&mut kp);
                if !open { a.close(&mut kp); }
                a.connect(&mut kp);
                a.ticks(&mut kp, 12);
                kp.refuse_off = refuse;
                let fx = delete(&mut a.core, B, DeleteMode::OnlineToo);
                assert_eq!(deleting(&a.core).as_deref(), Some(B));
                let name = format!("open: {open}, refuse: {refuse}, answers: {answers}");
                if answers {
                    a.pump(&mut kp, fx);
                    a.ticks(&mut kp, 4);
                } else {
                    a.offline_ticks(70);
                }
                assert!(deleting(&a.core).is_none(), "{name}");
                if refuse || !answers {
                    assert!(exists(&a.core, B) && keep::is_kept(&a.core, B) && !keep::online_off(&a.core, B), "{name}");
                    assert!(a.notices() && !kp.only().off && keep::pending_off(&a.core, B).is_none(), "{name}");
                    continue;
                }
                assert!(!exists(&a.core, B) && !a.errors() && kp.only().off && kp.only().card.1.is_empty(), "{name}");
                assert_eq!((hidden(&a.core), counts(&a.core).unwrap().active), (0, 0), "{name}");
                b.up.clear();
                sync::on_net(&mut b.core, net::In::KeeperDown { board: B.into() });
                let fx = keep::restarted(&mut b.core);
                b.pump(&mut kp, fx);
                b.ticks(&mut kp, 12);
                assert!(exists(&b.core, B) && keep::online_off(&b.core, B) && kp.only().off, "{name}");
            }
        }
        // Without the Internet: said at once, nothing is signed.
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.core.settings.set("syncConnection", Value::Text("lan".into())).unwrap();
        delete(&mut a.core, B, DeleteMode::OnlineToo);
        a.offline_ticks(2);
        assert!(exists(&a.core, B) && a.notices() && deleting(&a.core).is_none() && !keep::online_off(&a.core, B));
    }

    #[test]
    fn edits_that_did_not_go_out_before_closing_go_up_and_keep_the_board_here_until_then() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.close(&mut kp);
        let file = format!("boards/{B}/doc.loro");
        let mut doc = Board::from_snapshot(&a.store.read(&file).unwrap(), 70).unwrap();
        doc.commit(Command::Rename { title: "Offline".into() }).unwrap();
        crate::library::persist_snapshot(&a.core, B, "Offline", &doc.snapshot().unwrap()).unwrap();
        let mut a = restarted(a, &mut kp);
        let fx = delete(&mut a.core, B, DeleteMode::DeviceOnly);
        a.pump(&mut kp, fx);
        assert!(!exists(&a.core, B) && hidden(&a.core) == 1);
        assert_eq!(crate::trash::undo(&mut a.core, B).unwrap(), B, "the only copy of these edits is in the trash");
        assert!(exists(&a.core, B) && hidden(&a.core) == 0 && keep::is_kept(&a.core, B));
        // Comments of nobody, as a peer's empty document leaves them.
        let empty = crate::comments_doc::CommentsDoc::new(B, None).unwrap().snapshot().unwrap();
        a.core.store.write(&format!("boards/{B}/comments.loro"), &empty).unwrap();
        // The account's list is asked again first.
        a.ticks(&mut kp, 90);
        assert_eq!(local_state(&a.core, B), LocalState::Online);
        assert!(todo(&mut a.core, B).is_none() && a.core.devsync.job.is_none());
        let fx = delete(&mut a.core, B, DeleteMode::DeviceOnly);
        a.pump(&mut kp, fx);
        assert!(!exists(&a.core, B));
        assert_eq!(opened(&mut kp, 8).core.board.as_ref().unwrap().title(), "Offline");
    }

    #[test]
    fn the_trash_has_what_others_changed_while_the_board_was_closed_here() {
        let mut kp = Keeper::new();
        let (mut a, mut b) = two_devices(&mut kp);
        a.close(&mut kp);
        let doc = b.core.board.as_mut().unwrap();
        doc.commit(Command::Rename { title: "Changed elsewhere".into() }).unwrap();
        b.ticks(&mut kp, 12);
        b.close(&mut kp);
        a.connect(&mut kp);
        a.ticks(&mut kp, 12);
        let fx = delete(&mut a.core, B, DeleteMode::OnlineToo);
        a.pump(&mut kp, fx);
        a.ticks(&mut kp, 10);
        assert!(!exists(&a.core, B) && kp.only().off && !a.errors());
        assert_eq!(crate::trash::list(&a.core).len(), 1);
        let own = crate::trash::undo(&mut a.core, B).unwrap();
        let doc = Board::from_snapshot(&a.store.read(&format!("boards/{own}/doc.loro")).unwrap(), 70).unwrap();
        assert_eq!(doc.title(), "Changed elsewhere");
        assert!(own != B && access::record(&a.core, &own).is_none());
    }

    #[test]
    fn a_board_whose_sharing_was_stopped_is_not_uploaded_also_when_an_old_version_stopped_it() {
        for old in [true, false] {
            let mut kp = Keeper::new();
            let mut a = Node::new(7, A_MAIL, None);
            a.save_board(B, "Plans");
            a.open(B);
            sync::host(&mut a.core, B);
            a.add_member(C_MAIL, Role::Editor, id(9));
            sync::stop_sharing(&mut a.core, B);
            if old { keep::set_online_off(&a.core, B, false); }
            (a.core.board, a.core.board_id) = (None, None);
            a.later.clear();
            let mut a = restarted(a, &mut kp);
            a.ticks(&mut kp, 12);
            assert!(kp.boards.is_empty() && !sync::config(&a.core, B).lan, "old: {old}");
            assert_eq!(local_state(&a.core, B), LocalState::OnlyHere(Why::Stopped), "old: {old}");
            a.open(B);
            a.ticks(&mut kp, 12);
            assert!(kp.boards.is_empty() && !a.core.sync.sessions.contains_key(B), "old: {old}");
        }
    }

    #[test]
    fn an_owner_behind_the_keep_record_asks_for_the_card_once_a_minute() {
        let mut kp = Keeper::new();
        let (a, _, _) = opened_behind(&mut kp);
        for open in [true, false] {
            let mut a = restarted(Node::with_store(7, A_MAIL, Some(AK), a.store.clone()), &mut kp);
            if open { a.open(B); }
            a.ticks(&mut kp, 4);
            assert!(keep::behind(&a.core, B), "open: {open}");
            kp.log.clear();
            a.ticks(&mut kp, 60);
            let asked = kp.log.iter().filter(|m| matches!(m, ToKeeper::CardGet { .. })).count();
            assert!(asked <= 1, "open: {open}, asked {asked} times in 30 s");
        }
    }

    #[test]
    fn after_a_transfer_a_refused_own_copy_leaves_the_old_one_working() {
        let mut kp = Keeper::new();
        let mut a = published(&mut kp);
        a.add_member(C_MAIL, Role::Editor, id(9));
        let mut c = Node::new(9, C_MAIL, Some([9; 32]));
        c.connect(&mut kp);
        c.admit(&a);
        c.save_board(B, "Plans");
        c.open(B);
        let fx = sync::host(&mut c.core, B);
        c.does(Ok(fx));
        a.ticks(&mut kp, 8);
        c.ticks(&mut kp, 12);
        let fx = access::transfer(&mut a.core, B, C_MAIL);
        a.does(fx);
        a.ticks(&mut kp, 12);
        c.from_peer(&a);
        let fx = access::accept_transfer(&mut c.core, B);
        c.does(fx);
        kp.refuse = Some(wire::REASON_OVER_LIMIT);
        c.ticks(&mut kp, 200);
        assert_eq!(kp.boards.len(), 1);
        assert_eq!(c.core.devsync.refused.get(B), Some(&Why::TooBig));
        let before = kp.only().seq;
        rename(&mut c, "From C");
        c.ticks(&mut kp, 12);
        assert!(kp.only().seq > before && keep::problem(&c.core, B) == 0);
    }

    #[test]
    fn signed_out_the_board_goes_on_and_the_list_is_empty() {
        let mut kp = Keeper::new();
        published(&mut kp);
        let mut b = opened(&mut kp, 8);
        b.core.auth.user = None;
        b.core.auth.account_key = None;
        b.save_board("second", "Second");
        rename(&mut b, "Signed out");
        let entries = kp.only().seq;
        b.ticks(&mut kp, 12);
        assert!(kp.only().seq > entries && kp.boards.len() == 1 && remote_boards(&b.core).is_empty());
    }

    #[test]
    fn a_click_in_another_tab_opens_the_board_there_and_says_what_failed() {
        let tabs = |lead: &mut Node, kp: &mut Keeper| {
            let role = |lead| Event::Account(hub::In::Role { lead, others: true, open: vec![] });
            lead.core.dispatch(role(true), &Default::default());
            lead.connect(kp);
            let mut tab = Node::with_store(lead.seed, A_MAIL, None, lead.store.clone());
            tab.core.dispatch(role(false), &Default::default());
            tab
        };
        let pass = |lead: &Node, tab: &mut Node| {
            let view = hub::View {
                sub: lead.core.auth.user.as_ref().map(|u| u.sub.clone()).unwrap_or_default(),
                key: lead.core.auth.account_key.clone(), akey: Default::default(), devsync: lead.core.devsync.view.clone(),
            };
            let fx = tab.core.dispatch(Event::Account(hub::In::View(Box::new(view))), &Default::default());
            for effect in fx {
                if let Effect::OpenIntent(intent) = effect {
                    tab.core.dispatch(Event::ExecuteOpen(intent.source), &Default::default());
                }
            }
        };
        let click = |fx: Vec<Effect>, lead: &mut Node| {
            let Some(Effect::Account(hub::Out::Cmd(cmd))) = fx.into_iter().next() else { panic!("not sent to the lead") };
            let fx = lead.core.dispatch(Event::Account(hub::In::Cmd(cmd)), &Default::default());
            lead.later.extend(fx);
        };
        for works in [true, false] {
            let mut kp = Keeper::new();
            published(&mut kp);
            let mut lead = Node::new(8, A_MAIL, Some(AK));
            let mut tab = tabs(&mut lead, &mut kp);
            pass(&lead, &mut tab);
            let keep = remote_boards(&tab.core)[0].keep;
            if !works { lead.core.devsync.cards.clear(); }
            let fx = open_remote(&mut tab.core, keep);
            click(fx, &mut lead);
            pass(&lead, &mut tab);
            assert_eq!((opening(&tab.core), tab.core.board_id.clone()), (Some(keep), None));
            lead.ticks(&mut kp, 6);
            pass(&lead, &mut tab);
            assert_eq!((opening(&tab.core), tab.core.board_id.as_deref()), (None, works.then_some(B)));
            assert!(lead.core.board_id.is_none() && !lead.notices());
            assert_eq!(tab.notices(), !works);
            if !works { continue; }
            assert!(keep::is_kept(&tab.core, B), "the tab reads what the lead wrote");
            // Open in the other tab: the lead cannot delete it.
            lead.core.dispatch(Event::Account(hub::In::Role { lead: true, others: true, open: vec![B.into()] }), &Default::default());
            let title = tab.core.board.as_ref().unwrap().title().to_owned();
            assert_eq!(title, "Plans");
            // That tab deletes its own board itself.
            let fx = delete(&mut tab.core, B, DeleteMode::DeviceOnly);
            assert!(fx.iter().all(|e| !matches!(e, Effect::Account(_))));
            assert!(!exists(&tab.core, B) && load(&lead.core).hidden.len() == 1);
        }
        // A delete that failed is said where it was clicked.
        let mut kp = Keeper { refuse_off: true, ..Keeper::new() };
        let mut lead = published(&mut kp);
        lead.close(&mut kp);
        let mut tab = tabs(&mut lead, &mut kp);
        lead.ticks(&mut kp, 12);
        pass(&lead, &mut tab);
        let fx = delete(&mut tab.core, B, DeleteMode::OnlineToo);
        click(fx, &mut lead);
        pass(&lead, &mut tab);
        assert_eq!(deleting(&tab.core).as_deref(), Some(B));
        lead.ticks(&mut kp, 4);
        pass(&lead, &mut tab);
        assert!(deleting(&tab.core).is_none() && tab.notices() && !lead.notices() && exists(&tab.core, B));
    }
}
