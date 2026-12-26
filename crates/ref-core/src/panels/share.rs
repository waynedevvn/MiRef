//! The Share dialog: signed-out, owner/member management, and guest waiting (`31`/`32`/`33`).
use crate::access::{self, Role};
use crate::i18n::{tr, trf};
use crate::keep::{self, KeepStatus};
use crate::panels::toasts;
use crate::theme;
use crate::ui::{BadgeTone, BoardMark, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{auth, sync, Core, Effect};

const STOP_CONFIRM_KEY: &str = ":share:stop-confirm";
/// `board|pick|asked at (ms)`: a copy that finishes when the link is ready.
const COPY_WAIT_KEY: &str = ":share:copy-wait";
/// After this long the copy is forgotten, so the clipboard never changes behind the user's back.
const COPY_WAIT_MS: u64 = 15_000;
const ADVANCED_KEY: &str = ":share:advanced";
const CONFIRM_KEY: &str = ":share:confirm";
const INVITE_ERR_KEY: &str = ":share:invite-error";
const INVITE_NOTE_KEY: &str = ":share:invite-note";
const LINK_NOTE_KEY: &str = ":share:link-note";
const PEOPLE_NOTE_KEY: &str = ":share:people-note";
const COPY_DONE_KEY: &str = ":share:copy-done";
const EXPIRY_OPT: &str = "__expires__";
const REMOVE_OPT: &str = "__remove__";
const CONFIRM_PREFIX_LINK_DOWN: &str = "link-down:";
const CONFIRM_PREFIX_LEGACY_OFF: &str = "legacy-off:";
const CONFIRM_PREFIX_LINK_ID_OFF: &str = "link-id-off:";
const CONFIRM_PREFIX_REMOVE_MEMBER: &str = "remove-member:";
const CONFIRM_PREFIX_REMOVE_GUEST: &str = "remove-guest:";
const CONFIRM_LINK_OFF: &str = "link-off";
const CONFIRM_STOP_SHARING: &str = "stop-sharing";
const STOP_ERR_KEY: &str = ":share:stop-error";

pub(crate) fn clear_keep_prompts(core: &mut Core) {
    cut!();
    for key in [
        STOP_CONFIRM_KEY,
        COPY_WAIT_KEY,
        ADVANCED_KEY,
        CONFIRM_KEY,
        INVITE_ERR_KEY,
        INVITE_NOTE_KEY,
        LINK_NOTE_KEY,
        PEOPLE_NOTE_KEY,
        COPY_DONE_KEY,
        STOP_ERR_KEY,
        ACTIVITY_KEY,
        JOIN_PASSWORD_KEY,
    ] {
        core.setting_drafts.remove(key);
    }
    for slug in ["view", "comment", "edit"] {
        core.setting_drafts.remove(&format!(":share:pw:{slug}"));
    }
}

// ---------- copying a link ----------

/// What a Copy button copies.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    /// The link of one role; made on first use.
    Role(Role),
    /// The sign-in link ("Only people I add").
    People,
    /// An older extra link.
    Link(String),
}

impl Pick {
    fn parse(text: &str) -> Option<Self> {
        match text.strip_prefix("id:") {
            Some(id) => Some(Self::Link(id.to_owned())),
            None if text == "people" => Some(Self::People),
            None => slug_role(text).map(Self::Role),
        }
    }

    fn slug(&self) -> String {
        match self {
            Self::Role(role) => slug_of(*role).to_owned(),
            Self::People => "people".into(),
            Self::Link(id) => format!("id:{id}"),
        }
    }
}

fn role_rank(role: Role) -> u8 {
    match role {
        Role::Viewer => 1,
        Role::Commenter => 2,
        Role::Editor => 3,
        Role::Manager => 4,
        Role::Owner => 5,
    }
}

fn pick_rank(pick: &Pick) -> u8 {
    match pick {
        Pick::Role(role) => role_rank(*role),
        Pick::People | Pick::Link(_) => 0,
    }
}

fn live_role_links<'a>(record: &'a access::SignedAccess, now: u64) -> Vec<&'a access::Link> {
    record.body.links.iter()
        .filter(|l| !l.revoked && l.expires_ms.is_none_or(|t| now < t) && l.max_uses.is_none())
        .collect()
}

fn higher_role_links<'a>(record: &'a access::SignedAccess, pick: &Pick, now: u64) -> Vec<&'a access::Link> {
    let rank = pick_rank(pick);
    live_role_links(record, now)
        .into_iter()
        .filter(|l| role_rank(l.role) > rank)
        .collect()
}

/// The choice of the link menu.
fn selected_pick(core: &Core, board: &str) -> Pick {
    match draft(core, &link_role_key(board)) {
        "commenter" => Pick::Role(Role::Commenter),
        "editor" => Pick::Role(Role::Editor),
        "viewer" => Pick::Role(Role::Viewer),
        "off" | "people" => Pick::People,
        _ => {
            if let Some(record) = access::record(core, board) {
                let now = core.device.now_ms();
                if let Some(best) = live_role_links(&record, now).into_iter().max_by_key(|l| role_rank(l.role)) {
                    return Pick::Role(best.role);
                }
            }
            Pick::People
        }
    }
}

fn is_link_offline(core: &Core, board: &str) -> bool {
    connection_failed(core, board)
        || crate::devsync::online_word(core, board) == Some(crate::devsync::OnlineWord::Offline)
        || (keep::is_kept(core, board) && (!sync::internet_mode(core) || keep::connection_down(core, board)))
}

fn owns(core: &Core, board: &str) -> bool {
    access::record(core, board).is_some_and(|r| access::is_owner(&r, &core.device.node_id()))
}

/// The owner's copy would carry no relay although Internet is on (no session, relay error, relay failed over to
/// LAN, or the relay ticket not in yet): the link would not reach other networks, so nothing is copied.
pub(crate) fn owner_copy_blocked(core: &Core, board_id: Option<&str>) -> bool {
    let Some(id) = board_id else { return false };
    (sync::internet_mode(core) || sync::uses_relay(core, board_id))
        && access::record(core, id).is_some_and(|r| r.body.owner_node == core.device.node_id())
        && !sync::ticket_for(core, id).is_some_and(|t| sync::peer_ticket_relay(t).is_some())
}

/// A recovery key the user saved; the account key's own entry in `recovery` is not one for them.
fn user_recovery_in(core: &Core, record: &access::SignedAccess) -> bool {
    let linked = access::account_entries(core, &record.body.board);
    record.body.recovery.iter().any(|entry| !linked.contains(entry))
}

/// The board has nobody in it but its owner and no links: it is simply saved online.
pub(crate) fn saved_online_only(core: &Core, board: &str) -> bool {
    access::record(core, board).is_some_and(|record| {
        record.body.members.len() == 1
            && record.body.links.is_empty()
            && record.body.guests.is_empty()
            && record.body.domains.is_empty()
    })
}

/// Links only reach the local network, by setting (not because a connection failed).
fn local_only(core: &Core, board: &str) -> bool {
    !sync::internet_mode(core) && !sync::uses_relay(core, Some(board)) && !core.sync.lan_fallback.contains(board)
}

/// Why the online copy is not updated now: Internet is off in MiRef, or it is on and cannot be reached.
pub(super) fn paused_copy_label() -> String {
    tr("Offline").into_owned()
}

fn connection_failed(core: &Core, board: &str) -> bool {
    core.sync.lan_fallback.contains(board) || sync::board_error(core, board).is_some()
}

/// A link copied now would open the board.
fn link_ready(core: &Core, board: &str) -> bool {
    let Some(record) = access::record(core, board) else { return false };
    if record.body.owner_node != core.device.node_id() { return true; }
    // From Your boards: the online copy answers the link while the board stays closed.
    if is_closed(core, board) { return keep::is_kept(core, board) && !keep::gone(core, board); }
    if local_only(core, board) { return core.sync.sessions.contains_key(board); }
    !owner_copy_blocked(core, Some(board))
}

/// The dialog is about a board that is open nowhere (Share… in Your boards). Changes of people and links go into its
/// record; the background saving of closed boards takes them to the online copy.
fn is_closed(core: &Core, board: &str) -> bool {
    core.caps.library && core.board_id.as_deref() != Some(board) && !core.sync.sessions.contains_key(board)
}

/// What needs the board itself (its first link, sharing again): open it, with this dialog on it.
fn open_to_share(core: &mut Core, board: &str) -> Vec<Effect> {
    access::share_once_open(core, board);
    core.dialog = None;
    core.access.share_board = None;
    let mut effects = core.open_or_intent(crate::OpenSource::Board(board.into()), crate::OpenDisposition::Default);
    effects.push(Effect::View);
    effects
}

fn copy_waiting(core: &Core) -> Option<(String, Pick, u64)> {
    let mut parts = core.setting_drafts.get(COPY_WAIT_KEY)?.splitn(3, '|');
    let (board, pick, at) = (parts.next()?, parts.next()?, parts.next()?);
    Some((board.to_owned(), Pick::parse(pick)?, at.parse().ok()?))
}

/// A copy still waits for `board`'s link: the dialog is open on that board and the time is not over.
fn copy_waits(core: &Core, board: &str) -> bool {
    copy_waiting(core).is_some_and(|(b, _, at)| {
        b == board
            && core.dialog == Some(Panel::Share)
            && target_board(core) == Some(board)
            && core.device.now_ms().saturating_sub(at) < COPY_WAIT_MS
    })
}

/// Forget a waiting copy of `board` (its connection failed).
pub(crate) fn drop_copy(core: &mut Core, board: &str) {
    cut!();
    if copy_waiting(core).is_some_and(|(b, ..)| b == board) {
        core.setting_drafts.remove(COPY_WAIT_KEY);
    }
}

/// Forget a waiting copy whose time is over, or whose dialog closed or moved to another board.
pub(crate) fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some((board, ..)) = copy_waiting(core) else { return Vec::new() };
    if copy_waits(core, &board) { return Vec::new(); }
    core.setting_drafts.remove(COPY_WAIT_KEY);
    vec![Effect::View]
}

/// The transport of `board` is up: finish the copy that waited for it.
pub(crate) fn finish_copy(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    let Some((waiting, pick, _)) = copy_waiting(core) else { return Vec::new() };
    if waiting != board { return Vec::new(); }
    if !copy_waits(core, board) {
        core.setting_drafts.remove(COPY_WAIT_KEY);
        return Vec::new();
    }
    if !link_ready(core, board) { return Vec::new(); }
    core.setting_drafts.remove(COPY_WAIT_KEY);
    copy_or_wait(core, board, &pick)
}

/// One click on Copy: start or repair sharing when needed, then copy once the link works.
fn copy(core: &mut Core, board: &str, pick: &Pick) -> Vec<Effect> {
    let mut effects = Vec::new();
    if !link_ready(core, board) {
        if is_closed(core, board) { return open_to_share(core, board); }
        if connection_failed(core, board) {
            effects = sync::retry_connect(core, board);
        } else if !core.sync.sessions.contains_key(board) {
            core.sync.auto_host_failed.remove(board);
            effects = sync::host(core, board);
        }
        if effects.iter().any(|e| matches!(e, Effect::Error(_))) { return effects; }
    }
    effects.extend(copy_or_wait(core, board, pick));
    effects
}

fn copy_or_wait(core: &mut Core, board: &str, pick: &Pick) -> Vec<Effect> {
    if !link_ready(core, board) {
        let now = core.device.now_ms();
        core.setting_drafts.insert(COPY_WAIT_KEY.into(), format!("{board}|{}|{now}", pick.slug()));
        return vec![Effect::View];
    }
    copy_now(core, board, pick).unwrap_or_else(|error| share_error(core, error))
}

fn share_error(core: &mut Core, error: anyhow::Error) -> Vec<Effect> {
    let msg = error.to_string();
    toasts::push_error(core, tr("Couldn't update sharing"), msg.clone());
    vec![Effect::Error(msg), Effect::View]
}

fn copy_now(core: &mut Core, board: &str, pick: &Pick) -> anyhow::Result<Vec<Effect>> {
    if let Pick::Role(role) = pick
        && !crate::linked_images::is_shared(core, board)
        && let Some(effects) = access::before_guest_link(
            core, board, *role, crate::linked_images::carry::ShareAfter::CopyRoleLink(*role),
        )?
    {
        return Ok(effects);
    }
    let (mut effects, url, body) = make_url(core, board, pick)?;
    if let Some(url) = url {
        core.setting_drafts.insert(COPY_DONE_KEY.into(), board.to_owned());
        if local_only(core, board) {
            toasts::push_warn(core, tr("Link copied"), tr("Only people on your network can open it."));
        } else {
            toasts::push_notice(core, tr("Link copied"), body);
        }
        effects.push(Effect::Copy(url));
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    Ok(effects)
}

pub(crate) fn resume_role_link_copy(core: &mut Core, board: &str, role: Role) -> Vec<Effect> {
    cut!();
    copy_now(core, board, &Pick::Role(role)).unwrap_or_else(|error| share_error(core, error))
}

/// The URL of `pick` (made on first use, keeping the board online as on a copy) and what it allows.
fn make_url(
    core: &mut Core, board: &str, pick: &Pick,
) -> anyhow::Result<(Vec<Effect>, Option<String>, std::borrow::Cow<'static, str>)> {
    let keep = keep_wanted(core, board);
    let mut effects = Vec::new();
    let link = match pick {
        Pick::Role(role) => {
            let (id, fx) = access::ensure_role_link(core, board, *role)?;
            effects.extend(fx);
            Some(id)
        }
        Pick::Link(id) => Some(id.clone()),
        Pick::People => None,
    };
    // Before the URL is made: it names the online copy.
    if keep && !is_closed(core, board) {
        effects.extend(keep_online(core, board));
    }
    let (url, body) = match link {
        Some(id) => (access::guest_link_url(core, board, &id), "".into()),
        None => (link_for(core, board), tr("They sign in with Google to open it.")),
    };
    Ok((effects, url, body))
}

/// A member who cannot invite: ask the owner for a link, wait, then copy the link they sent.
fn invite_row(core: &Core, board: &str, owner: Option<&str>) -> Node {
    let owner = owner.map_or_else(|| tr("The owner").into_owned(), str::to_owned);
    let (line, button) = if core.access.invite_links.contains_key(board) {
        (trf("{owner} sent you a link to pass on.", &[("owner", &owner)]), Some(("share:invite-link:copy", tr("Copy link"))))
    } else if core.access.invite_asked.contains(board) {
        (tr("Request sent").into_owned(), None)
    } else {
        (trf("Only {owner} can invite people.", &[("owner", &owner)]), Some(("share:ask-invite", tr("Ask for a link"))))
    };
    let mut row = vec![muted("share:invite-hint", line)];
    if let Some((id, label)) = button {
        row.push(action_btn(id, &label, None, ButtonKind::Surface, false));
    }
    Node::with("share:invite-row", Widget::Row { gap: theme::SPACE_8 }, row)
}

/// The owner answers "Ask for a link": send that person a link with their own role (never more). When the link
/// cannot be made yet (local network only, still connecting), Share opens instead so the owner sees why.
pub(crate) fn send_link_to(core: &mut Core, board: &str, node: &str) -> Vec<Effect> {
    cut!();
    access::drop_invite_ask(core, board, node);
    let Some(record) = access::record(core, board) else { return vec![Effect::View] };
    let Some(role) = access::active_role_of(&record, node, core.device.now_ms()) else { return vec![Effect::View] };
    let role = match role { Role::Owner | Role::Manager => Role::Editor, r => r };
    if local_only(core, board) || !link_ready(core, board) {
        core.access.share_board = Some(board.into());
        core.dialog = Some(crate::ui::Panel::Share);
        return vec![Effect::View];
    }
    match make_url(core, board, &Pick::Role(role)) {
        Ok((mut effects, Some(url), _)) => {
            effects.extend(access::send_invite_link(board, node, &url));
            toasts::push_notice(core, tr("Link sent"), "");
            effects.push(Effect::View);
            effects
        }
        Ok((effects, None, _)) => effects,
        Err(error) => share_error(core, error),
    }
}

/// An owned board follows its Save online preference when making a link.
fn keep_wanted(core: &Core, board: &str) -> bool {
    owns(core, board) && !keep::found_blocked(core, board) && keep::keeper_available(core)
        && !keep::is_kept(core, board) && keep::pending_off(core, board).is_none()
}

/// Keep `board` online now, or as soon as the Internet is on.
fn keep_online(core: &mut Core, board: &str) -> Vec<Effect> {
    if !keep::allowed(core, board) {
        keep::keep_when_allowed(core, board);
        return Vec::new();
    }
    keep::turn_on(core, board).unwrap_or_else(|error| {
        let msg = error.to_string();
        toasts::push_error(core, tr("Not saved online"), msg.clone());
        vec![Effect::Error(msg)]
    })
}

/// Remember the owner's own choice about the online copy of `board` for later copies.
#[cfg(test)]
fn remember_keep(core: &mut Core, board: &str, on: bool) {
    let mut config = sync::config(core, board);
    config.keep = Some(on);
    let _ = sync::set_config(core, board, &config);
}

pub(crate) fn text(id: &str, value: impl Into<String>) -> Node {
    Node::leaf(id, Widget::Text { text: value.into(), tone: Tone::Normal })
}

pub(crate) fn muted(id: &str, value: impl Into<String>) -> Node {
    Node::leaf(id, Widget::Text { text: value.into(), tone: Tone::Muted })
}

fn action_btn(id: &str, label: &str, icon: Option<&str>, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton {
        label: label.into(), icon: icon.map(str::to_owned), shortcut: None, kind, disabled,
    })
}

fn relative_time(now_ms: u64, at_ms: u64) -> String {
    let elapsed = now_ms.saturating_sub(at_ms);
    if elapsed < 60_000 {
        tr("just now").into_owned()
    } else if elapsed < 3_600_000 {
        trf("{n} min ago", &[("n", &(elapsed / 60_000).to_string())])
    } else if elapsed < DAY_MS {
        trf("{n} h ago", &[("n", &(elapsed / 3_600_000).to_string())])
    } else if elapsed < 30 * DAY_MS {
        trf("{n} d ago", &[("n", &(elapsed / DAY_MS).to_string())])
    } else {
        utc_date(at_ms)
    }
}

/// Remove an unused `paused_copy_label`? Wait — keep `pub(super) fn paused_copy_label` since topbar may use it.
fn person_role_select(id: &str, selected: Role, allow_manager: bool) -> Node {
    let mut options = vec![
        Choice { value: "viewer".into(), label: tr("Can view").into_owned(), icon: None },
        Choice { value: "commenter".into(), label: tr("Can comment").into_owned(), icon: None },
        Choice { value: "editor".into(), label: tr("Can edit").into_owned(), icon: None },
    ];
    if allow_manager {
        options.push(Choice { value: "manager".into(), label: tr("Can manage").into_owned(), icon: None });
    }
    options.push(Choice { value: EXPIRY_OPT.into(), label: tr("Expires…").into_owned(), icon: None });
    options.push(Choice { value: REMOVE_OPT.into(), label: tr("Remove").into_owned(), icon: None });
    let value = match selected {
        Role::Viewer => "viewer",
        Role::Commenter => "commenter",
        Role::Manager if allow_manager => "manager",
        _ => "editor",
    };
    Node::leaf(id, Widget::Select { label: String::new(), value: value.into(), options })
}

fn short_date(ms: u64) -> String {
    utc_date(ms)
}

fn role_select(id: &str, selected: Role, allow_manager: bool) -> Node {
    let mut options = vec![
        Choice { value: "viewer".into(), label: tr("Can view").into_owned(), icon: None },
        Choice { value: "commenter".into(), label: tr("Can comment").into_owned(), icon: None },
        Choice { value: "editor".into(), label: tr("Can edit").into_owned(), icon: None },
    ];
    if allow_manager {
        options.push(Choice { value: "manager".into(), label: tr("Can manage").into_owned(), icon: None });
    }
    let value = match selected {
        Role::Viewer => "viewer",
        Role::Commenter => "commenter",
        Role::Manager if allow_manager => "manager",
        _ => "editor",
    };
    Node::leaf(id, Widget::Select { label: String::new(), value: value.into(), options })
}

const DAY_MS: u64 = 24 * 3600 * 1000;
const ACTIVITY_KEY: &str = ":share:activity";
const DOMAIN_INPUT_KEY: &str = ":share:domain-input";
const DOMAIN_ROLE_KEY: &str = ":share:domain-role";
const JOIN_PASSWORD_KEY: &str = ":share:join-password";

fn link_role_key(board: &str) -> String { format!(":share:link-role:{board}") }

/// The three role links shown in Share: `(row slug, role)`.
const ROLE_LINKS: [(&str, Role); 3] = [("view", Role::Viewer), ("comment", Role::Commenter), ("edit", Role::Editor)];

fn choice(value: &str, label: impl Into<String>) -> Choice {
    Choice { value: value.into(), label: label.into(), icon: None }
}

/// Select showing the preset closest to what remains of `expires_ms` (`none_label` names "no expiry").
fn expiry_select(id: &str, now: u64, expires_ms: Option<u64>, none_label: &str, none_value: &str) -> Node {
    let value = match expires_ms {
        None => none_value,
        Some(t) if t.saturating_sub(now) <= 4 * DAY_MS => "1d",
        Some(t) if t.saturating_sub(now) <= 18 * DAY_MS + DAY_MS / 2 => "7d",
        Some(_) => "30d",
    };
    let options = vec![
        choice("1d", tr("1 day")),
        choice("7d", tr("7 days")),
        choice("30d", tr("30 days")),
        choice(none_value, none_label),
    ];
    Node::leaf(id, Widget::Select { label: String::new(), value: value.into(), options })
}

/// Absolute expiry for a preset value; `None` for the "no expiry" value.
fn expiry_from(value: &Value, now: u64) -> Option<Option<u64>> {
    let Value::Text(text) = value else { return None };
    Some(match text.as_str() {
        "1d" => Some(now + DAY_MS),
        "7d" => Some(now + 7 * DAY_MS),
        "30d" => Some(now + 30 * DAY_MS),
        "never" | "none" => None,
        _ => return None,
    })
}

fn link_expiry_from(value: &Value) -> Option<access::LinkExpiry> {
    match value {
        Value::Text(t) => match t.as_str() {
            "1d" => Some(access::LinkExpiry::Day1),
            "7d" => Some(access::LinkExpiry::Days7),
            "30d" => Some(access::LinkExpiry::Days30),
            "never" => Some(access::LinkExpiry::Never),
            _ => None,
        },
        _ => None,
    }
}

/// The active link that serves `role` in the three-row UI (same pick as `access::ensure_role_link`).
fn role_link(record: &access::SignedAccess, role: Role, now: u64) -> Option<&access::Link> {
    record.body.links.iter().find(|l| {
        l.role == role && !l.revoked && l.expires_ms.is_none_or(|t| now < t) && l.max_uses.is_none()
    })
}

fn draft<'a>(core: &'a Core, key: &str) -> &'a str {
    core.setting_drafts.get(key).map(String::as_str).unwrap_or("")
}

fn field(id: &str, value: &str, placeholder: &str, max_len: usize) -> Node {
    Node::leaf(id, Widget::Field {
        label: String::new(),
        value: value.to_owned(),
        placeholder: placeholder.to_owned(),
        max_len,
        error: String::new(),
        disabled: false,
    })
}

/// Whether this device holds a read-only share (viewer or commenter) that could ask for more access.
pub(crate) fn can_request_edit(core: &Core) -> bool {
    let Some(board) = core.board_id.as_deref() else { return false };
    let Some(record) = access::record(core, board) else { return false };
    matches!(
        access::active_role_of(&record, &core.device.node_id(), core.device.now_ms()),
        Some(Role::Viewer | Role::Commenter)
    )
}

/// Ask the board's signers to upgrade this device to an editor without losing the current access.
pub(crate) fn request_edit(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board_id.clone() else { return vec![] };
    if !can_request_edit(core) || core.access.upgrade_pending.contains_key(&board) {
        return vec![];
    }
    match access::request_upgrade(core, &board, Role::Editor) {
        Ok(mut fx) => {
            toasts::push_notice(
                core,
                tr("Edit access requested"),
                tr("The board owner will see your request."),
            );
            if !fx.contains(&Effect::View) { fx.push(Effect::View); }
            fx
        }
        Err(error) => {
            let msg = error.to_string();
            toasts::push_error(core, tr("Couldn't update sharing"), msg.clone());
            vec![Effect::Error(msg), Effect::View]
        }
    }
}

/// Civil `(year, month, day)` (UTC) for a Unix-millisecond timestamp.
fn civil_date(ms: u64) -> (i64, u32, u32) {
    let z = (ms / DAY_MS) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

/// Civil date `YYYY-MM-DD` (UTC) for a Unix-millisecond timestamp.
pub(crate) fn utc_date(ms: u64) -> String {
    let (y, m, d) = civil_date(ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Locale-formatted calendar date (UTC) for cooldown messages (e.g. en `Jan 18, 2027`, vi `18/01/2027`).
pub(crate) fn locale_date(ms: u64) -> String {
    const EN_MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, m, d) = civil_date(ms);
    match crate::i18n::lang() {
        crate::i18n::Lang::Vi | crate::i18n::Lang::Fr | crate::i18n::Lang::Es | crate::i18n::Lang::PtBr => {
            format!("{d:02}/{m:02}/{y:04}")
        }
        crate::i18n::Lang::De => format!("{d:02}.{m:02}.{y:04}"),
        crate::i18n::Lang::Ja | crate::i18n::Lang::ZhCn | crate::i18n::Lang::ZhTw => {
            format!("{y:04}年{m}月{d}日")
        }
        crate::i18n::Lang::Ko => format!("{y:04}년 {m}월 {d}일"),
        crate::i18n::Lang::En => {
            let mon = EN_MONTHS.get(m.saturating_sub(1) as usize).copied().unwrap_or("Jan");
            format!("{mon} {d}, {y:04}")
        }
    }
}

pub(crate) fn role_label(role: Role) -> std::borrow::Cow<'static, str> {
    match role {
        Role::Owner => tr("Owner"),
        Role::Manager => tr("Can manage"),
        Role::Editor => tr("Can edit"),
        Role::Viewer => tr("Can view"),
        Role::Commenter => tr("Can comment"),
    }
}

fn target_board(core: &Core) -> Option<&str> {
    core.access.share_board.as_deref().or(core.board_id.as_deref())
}

pub(crate) fn link_for(core: &Core, id: &str) -> Option<String> {
    cut!();
    let record = access::record(core, id)?;
    let me = core.device.node_id();
    // A new device must pin the signing owner, even when an editor copies the link.
    let peer = if record.body.owner_node == me {
        sync::ticket_for(core, id).unwrap_or(&record.body.owner_node)
    } else {
        &record.body.owner_node
    };
    Some(sync::make_link(id, Some(peer)))
}

pub(crate) fn link(core: &Core) -> Option<String> {
    cut!();
    link_for(core, target_board(core)?)
}

/// The one card of opening or signing in to a board. Its lines are always all there, an empty one too, so nothing moves
/// when the state changes: board mark, heading, one short line, the password field if any, the buttons.
fn join_card(id: &str, mark: BoardMark, heading: Node, line: Node, field: Option<Node>, actions: Vec<Node>) -> Node {
    let mut children = vec![Node::leaf("share:mark", Widget::BoardMark { state: mark }), heading, line];
    children.extend(field);
    children.push(Node::with("share:actions", Widget::Row { gap: theme::SPACE_8 }, actions));
    Node::with(id, Widget::Stack { gap: 0. }, children)
}

/// The web page without a board: what is shared with this browser and, once signed in, with this account.
fn build_web_list(core: &Core) -> Node {
    let mut children = crate::panels::library::web_shared_sections(core);
    children.push(Node::leaf("share:foot-divider", Widget::Divider));
    let foot = if let Some(user) = &core.auth.user {
        vec![muted("share:account:email", &user.email),
            action_btn("share:sign-out", &tr("Sign out"), None, ButtonKind::Ghost, core.auth.busy)]
    } else {
        let mut foot = Vec::new();
        if core.auth.busy { foot.push(action_btn("share:sign-in:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false)); }
        foot.push(action_btn("share:sign-in", &tr("Sign in with Google"), Some("sign-in.svg"), ButtonKind::Gold,
            core.auth.busy || core.auth.configured == Some(false)));
        foot
    };
    children.push(Node::with("share:foot", Widget::Row { gap: theme::SPACE_12 }, foot));
    Node::with("share", Widget::Dialog { title: tr("Shared boards").into_owned() }, children)
}

fn error_line(id: &str, message: std::borrow::Cow<'static, str>) -> Node {
    Node::leaf(id, Widget::Text { text: message.into_owned(), tone: Tone::Error })
}

fn build_signed_out(core: &Core) -> Node {
    let unconfigured = core.auth.configured == Some(false);
    let joining = access::join_needs_sign_in(core, target_board(core));
    let line = if unconfigured {
        muted("share:identity-help", tr("Sign-in unavailable"))
    } else if !core.auth.error.is_empty() && core.auth.error != tr("Sign in again") {
        error_line("share:error", tr("Sign-in unavailable"))
    } else if joining {
        muted("share:identity-help", tr("The owner sees your name and email."))
    } else {
        muted("share:identity-help", "")
    };
    let mut actions = Vec::new();
    if core.auth.busy {
        actions.push(action_btn("share:sign-in:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false));
    } else if !joining || core.caps.library {
        // A browser guest has nothing behind this dialog to go back to.
        actions.push(action_btn("share:done", &if joining { tr("Cancel") } else { tr("Done") }, None, ButtonKind::Ghost, false));
    }
    actions.push(action_btn("share:sign-in", &tr("Sign in with Google"), Some("sign-in.svg"), ButtonKind::Gold,
        core.auth.busy || unconfigured));
    let heading = text("share:identity", if joining { tr("Sign in to open this board") } else { tr("Sign in to share") });
    let title = if joining { tr("Joining shared board") } else { tr("Share board") };
    Node::with("share", Widget::Dialog { title: title.into_owned() }, vec![
        join_card("share:signin-card", BoardMark::Locked, heading, line, None, actions),
    ])
}

// ---------- a guest joining ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestStep {
    Connecting,
    Password,
    Failed,
    Away,
    LocalOnly,
    Waiting,
    Ended,
}

/// Reaching the owner takes longer than this: say what the wait is for.
const LOOKING_MS: u64 = 3_000;

/// Where a join stands: one heading and at most one line.
pub(crate) struct GuestState {
    step: GuestStep,
    pub(crate) heading: String,
    pub(crate) detail: Option<String>,
}

/// The line under an ended join.
pub(crate) fn ended_detail(notice: &str) -> Option<String> {
    cut!();
    (notice == tr("Link unavailable")).then(|| tr("Ask for a new one.").into_owned())
}

pub(crate) fn guest_state(core: &Core, board: &str) -> GuestState {
    let state = |step, heading: std::borrow::Cow<'static, str>, detail: Option<std::borrow::Cow<'static, str>>| GuestState {
        step, heading: heading.into_owned(), detail: detail.map(std::borrow::Cow::into_owned),
    };
    if core.access.password_required.contains_key(board) {
        return state(GuestStep::Password, tr("Enter the password"), Some(tr("Ask the person who sent the link.")));
    }
    if let Some(notice) = core.access.notice.get(board) {
        return GuestState { step: GuestStep::Ended, heading: notice.clone(), detail: ended_detail(notice) };
    }
    if keep::deleted_by_owner(core, board) {
        return state(GuestStep::Ended, tr("This board was deleted"), Some(tr("Ask the owner if you still need it.")));
    }
    if keep::link_refused(core, board) {
        return state(GuestStep::Ended, tr("Link unavailable"), Some(tr("Ask for a new one.")));
    }
    let Some(pending) = core.access.pending.get(board) else {
        return state(GuestStep::Connecting, tr("Connecting…"), None);
    };
    if sync::board_error(core, board).is_some() {
        return state(GuestStep::Failed, tr("Can't connect"), Some(tr("Check your internet.")));
    }
    if access::is_unreachable(core, board, pending) {
        if access::is_nearby_link(core, board) {
            return state(GuestStep::LocalOnly, tr("Can't reach the owner"), Some(tr("This link only works on their network.")));
        }
        return state(GuestStep::Away, tr("Owner offline"), None);
    }
    if pending.waiting_for_approval(core.device.now_ms()) {
        return state(GuestStep::Waiting, tr("Waiting for approval"), None);
    }
    let waited = core.device.now_ms().saturating_sub(pending.since);
    let detail = if pending.asked_at.is_some() || keep::answers(core, board) {
        Some(tr("Getting board…"))
    } else {
        (waited >= LOOKING_MS).then(|| tr("Waiting for the owner's device…"))
    };
    state(GuestStep::Connecting, tr("Connecting…"), detail)
}

/// Try to reach the owner of a pending join again.
fn retry_join(core: &mut Core, board: &str) -> Vec<Effect> {
    let now = core.device.now_ms();
    let Some(pending) = core.access.pending.get_mut(board) else { return Vec::new() };
    pending.since = now;
    let owner = pending.owner.clone();
    if core.sync.sessions.contains_key(board) {
        return sync::retry_connect(core, board);
    }
    core.sync.board_errors.remove(board);
    let link = access::join_link(core, board).unwrap_or_else(|| {
        let peer = access::held_link_ticket(core, board).unwrap_or(&owner);
        sync::make_link(board, Some(peer))
    });
    sync::open_link(core, &link)
}

/// The Google account a sign-in link is judged by.
fn account_row(core: &Core, board: &str) -> Option<Node> {
    let needs_google = match core.access.pending.get(board) {
        Some(pending) => pending.grant.is_none(),
        None => access::join_link(core, board).is_none(),
    };
    let user = core.auth.user.as_ref().filter(|_| needs_google)?;
    let mut row = vec![
        Node::leaf("share:account:avatar", Widget::Avatar {
            initials: access::initials(&user.name, &user.email),
            peer_index: 4,
            medium: true,
            online: None,
            image: core.avatar_image(&user.picture),
        }),
        muted("share:account:email", &user.email),
    ];
    if !core.caps.library {
        row.push(action_btn("share:sign-out", &tr("Sign out"), None, ButtonKind::Ghost, core.auth.busy));
    }
    Some(Node::with("share:account", Widget::Row { gap: theme::SPACE_11 }, row))
}

fn build_guest_waiting(core: &Core, board: &str) -> Node {
    let state = guest_state(core, board);
    // A viewer has no board list to go back to: an ended join has nothing to close.
    let viewer = !core.caps.library;
    let (mark, detail) = match state.step {
        GuestStep::Connecting => (BoardMark::Opening, state.detail.map_or(tr("Connecting…"), Into::into)),
        GuestStep::Password => (BoardMark::Locked, tr("Ask the person who sent the link.")),
        GuestStep::Failed => (BoardMark::Problem, tr("Check your internet.")),
        GuestStep::Away => (BoardMark::Waiting, tr("Keep MiRef open or try later.")),
        GuestStep::Waiting => (BoardMark::Waiting, tr("The board opens once you are let in.")),
        GuestStep::LocalOnly => (BoardMark::Problem, tr("This link only works on their network.")),
        GuestStep::Ended if state.heading == tr("Request declined") => (BoardMark::Ended, tr("Talk to the owner if you need this board.")),
        GuestStep::Ended => (BoardMark::Ended, state.detail.map_or("".into(), Into::into)),
    };
    let heading = if state.step == GuestStep::Connecting { tr("Opening board…").into_owned() } else { state.heading };
    let mut line = muted("share:waiting-detail", detail);
    let mut field_node = None;
    let mut actions = Vec::new();
    if state.step == GuestStep::Password {
        let typed = draft(core, JOIN_PASSWORD_KEY);
        if let Some(err) = core.access.password_error.get(board) {
            line = error_line("share:password:error",
                if err == "Wrong password. Try again." { tr("Wrong password. Try again.") } else { tr("Can't open board") });
        }
        field_node = Some(field("share:password:input", typed, &tr("Password"), 128));
        actions.push(action_btn("share:password:submit", &tr("Open board"), None, ButtonKind::Gold, typed.trim().is_empty()));
    }
    let cancel = |label: &str| action_btn("share:cancel-request", label, None, ButtonKind::Ghost, false);
    actions.extend(match state.step {
        GuestStep::Password => Vec::new(),
        GuestStep::Connecting if viewer && !core.access.pending.contains_key(board) => Vec::new(),
        GuestStep::Connecting => vec![cancel(&tr("Cancel"))],
        GuestStep::Failed | GuestStep::Away | GuestStep::LocalOnly => vec![
            cancel(&tr("Cancel")),
            action_btn("share:try-again", &tr("Try again"), None, ButtonKind::Gold, false),
        ],
        GuestStep::Waiting => {
            let mut foot = vec![cancel(&tr("Cancel request"))];
            if !viewer {
                foot.push(action_btn("share:keep-waiting", &tr("Wait in background"), None, ButtonKind::Gold, false));
            }
            foot
        }
        GuestStep::Ended if viewer =>
            vec![action_btn("share:boards", &tr("Your shared boards"), None, ButtonKind::Surface, false)],
        GuestStep::Ended => vec![action_btn("share:done", &tr("Close"), None, ButtonKind::Surface, false)],
    });
    let mut card = join_card("share:wait-card", mark, text("share:waiting", heading), line, field_node, actions);
    if state.step == GuestStep::Connecting {
        // Right above the buttons. No size is known before the board is here, so the bar moves.
        card.children.insert(card.children.len() - 1, Node::leaf("share:progress", Widget::Progress { percent: None }));
    }
    let mut children = vec![card];
    if state.step != GuestStep::Password {
        children.extend(account_row(core, board));
    }
    Node::with("share", Widget::Dialog { title: tr("Joining shared board").into_owned() }, children)
}

// ---------- the status line ----------

struct Status {
    text: String,
    sub: Option<String>,
    attendance: Option<String>,
    tone: BadgeTone,
    button: Option<(&'static str, std::borrow::Cow<'static, str>)>,
}

impl Status {
    fn new(text: impl Into<String>, tone: BadgeTone) -> Self {
        Self { text: text.into(), sub: None, attendance: None, tone, button: None }
    }

    fn button(mut self, id: &'static str, label: std::borrow::Cow<'static, str>) -> Self {
        self.button = Some((id, label));
        self
    }

    /// "· 2 people here now", only when someone is.
    fn here(mut self, people: usize) -> Self {
        if people > 0 {
            let here = if people == 1 {
                tr("1 person here").into_owned()
            } else {
                trf("{count} people here", &[("count", &people.to_string())])
            };
            self.attendance = Some(here);
        }
        self
    }

    fn status_sub(mut self, sub: impl Into<String>) -> Self {
        let s = sub.into();
        if !s.is_empty() {
            self.sub = Some(s);
        }
        self
    }

    fn node(self) -> Node {
        let mut copy = vec![Node::leaf("share:status", Widget::Badge { label: self.text, tone: self.tone, icon: None, dot: true })];
        if let Some(sub) = self.sub {
            copy.push(muted("share:status:sub", sub));
        }
        if let Some(attendance) = self.attendance {
            copy.push(muted("share:attendance", attendance));
        }
        let mut row = vec![Node::with("share:status:copy", Widget::Stack { gap: theme::SPACE_2 }, copy)];
        if let Some((id, label)) = self.button {
            row.push(action_btn(id, &label, None, ButtonKind::Ghost, false));
        }
        Node::with("share:status-row", Widget::Row { gap: theme::SPACE_8 }, row)
    }
}

/// Images this device still gets from the others: `(here, all)`. Small copies are not counted.
pub(crate) fn receiving(core: &Core, session: &sync::Session) -> Option<(usize, usize)> {
    if session.progress.is_empty() && session.want.is_empty() { return None; }
    let small: std::collections::BTreeSet<&str> = crate::small::shown(core).into_iter().map(|(_, file)| file).collect();
    let settled = crate::small::settled(core);
    let count = |hashes: &mut dyn Iterator<Item = &String>| hashes.filter(|h| !small.contains(h.as_str())).count();
    let mut missing = session.want.iter().filter(|h| !settled.contains(h.as_str()));
    let (done, want) = (count(&mut session.have.iter()), count(&mut missing));
    if want == 0 && !small.is_empty() { return None; }
    Some((done, (done + want).max(count(&mut session.progress.keys()))))
}

fn receiving_status((done, total): (usize, usize)) -> Status {
    Status::new(tr("Getting images…"), BadgeTone::Gold)
        .status_sub(format!("{done}/{total}"))
}

/// The one status line of someone who manages the board.
fn share_status(core: &Core, board: &str) -> Status {
    use crate::devsync::{online_word, OnlineWord};
    use crate::panels::devices::online_word_label;

    let preparing = || Status::new(tr("Connecting…"), BadgeTone::Neutral);
    let failed = || Status::new(tr("Can't connect"), BadgeTone::Danger)
        .status_sub(tr("Check your internet."))
        .button("share:try-again", tr("Try again"));
    let waits = copy_waits(core, board);
    let owner = owns(core, board);

    // Pending delete not yet acknowledged: say so plainly without keeper/LAN words.
    if keep::pending_off(core, board).is_some()
        && (!sync::internet_mode(core) || sync::board_error(core, board).is_some())
    {
        let line = Status::new(
            tr("Deletion pending"),
            BadgeTone::Warn,
        );
        return if sync::internet_mode(core) {
            line.button("share:take-down:retry", tr("Try again"))
        } else {
            line
        };
    }

    if let Some(session) = core.sync.sessions.get(board) {
        let here = session.peers.len();
        if connection_failed(core, board) {
            return failed();
        }
        if local_only(core, board) {
            return Status::new(online_word_label(OnlineWord::OnlyHere), BadgeTone::Warn)
                .here(here)
                .button("share:status:go-online", tr("Share online"));
        }
        if waits || owner_copy_blocked(core, Some(board)) {
            return preparing();
        }
        if let Some(images) = receiving(core, session) {
            return receiving_status(images);
        }
        let images = keep::images(core, board);
        match keep::status(core, board) {
            KeepStatus::Problem(ref_keep::wire::REASON_SIGN_IN_NEEDED) => {
                return Status::new(tr("Sign in to save"), BadgeTone::Warn)
                    .button("share:sign-in", tr("Sign in with Google"));
            }
            KeepStatus::Problem(ref_keep::wire::REASON_OVER_LIMIT) => {
                let (label, help) = if keep::is_kept(core, board) {
                    (tr("Board too large"), tr("Some changes are only on this device."))
                } else {
                    (tr("Online board limit"), tr("Turn off an online copy to save this board."))
                };
                return Status::new(label, BadgeTone::Warn).status_sub(help);
            }
            KeepStatus::TurningOn | KeepStatus::Behind if images.left > 0 => {
                return Status::new(tr("Saving online…"), BadgeTone::Gold)
                    .status_sub(format!("{}/{}", images.done, images.done + images.left));
            }
            _ => {}
        }
        if let Some(word) = online_word(core, board) {
            let label = online_word_label(word);
            let tone = match word {
                OnlineWord::Saved => BadgeTone::Live,
                OnlineWord::Saving => BadgeTone::Gold,
                OnlineWord::Offline => BadgeTone::Warn,
                OnlineWord::OnlyHere | OnlineWord::Off => BadgeTone::Neutral,
            };
            let mut status = Status::new(label, tone).here(here);
            match word {
                OnlineWord::Saved | OnlineWord::Saving => {
                    if owner {
                        status = status.button("share:status:turn-off", tr("Turn off"));
                    }
                }
                OnlineWord::Offline => {
                    status = status.status_sub(tr("Changes will save when you're back online."));
                    if owner {
                        status = status.button("share:status:turn-off", tr("Turn off"));
                    }
                }
                OnlineWord::Off => {
                    if let Some(at) = keep::save_again_at(core, board) {
                        status = status.status_sub(trf("You can save this board online again on {date}.", &[("date", &locale_date(at))]));
                    }
                    if owner {
                        status = status.button("share:status:turn-on", tr("Save online"));
                    }
                }
                OnlineWord::OnlyHere => {}
            }
            return status;
        }
        return Status::new(tr("Connected"), BadgeTone::Live).here(here);
    }

    if waits { return preparing(); }
    if sync::board_error(core, board).is_some() { return failed(); }
    if access::record(core, board).is_none() {
        return Status::new(tr("Ready to share"), BadgeTone::Neutral);
    }
    if !sync::internet_mode(core) && owner {
        return Status::new(online_word_label(OnlineWord::OnlyHere), BadgeTone::Warn)
            .button("share:status:go-online", tr("Share online"));
    }
    // Shared and closed: links and people reach the online copy, or nobody until the board is open.
    if is_closed(core, board) && sync::config(core, board).lan && online_word(core, board).is_none() {
        return if link_ready(core, board) {
            Status::new(online_word_label(OnlineWord::Saved), BadgeTone::Live)
        } else {
            Status::new(tr("Board closed"), BadgeTone::Neutral).status_sub(tr("Others can join while you have it open."))
        };
    }
    if let Some(word) = online_word(core, board) {
        let tone = match word {
            OnlineWord::Saved => BadgeTone::Live,
            OnlineWord::Saving => BadgeTone::Gold,
            OnlineWord::Offline => BadgeTone::Warn,
            OnlineWord::OnlyHere | OnlineWord::Off => BadgeTone::Neutral,
        };
        let mut status = Status::new(online_word_label(word), tone);
        match word {
            OnlineWord::Saved | OnlineWord::Saving => {
                if owner {
                    status = status.button("share:status:turn-off", tr("Turn off"));
                }
            }
            OnlineWord::Offline => {
                status = status.status_sub(tr("Changes will save when you're back online."));
                if owner {
                    status = status.button("share:status:turn-off", tr("Turn off"));
                }
            }
            OnlineWord::Off => {
                if let Some(at) = keep::save_again_at(core, board) {
                    status = status.status_sub(trf("You can save this board online again on {date}.", &[("date", &locale_date(at))]));
                }
                if owner {
                    status = status.button("share:status:turn-on", tr("Save online"));
                }
            }
            OnlineWord::OnlyHere => {}
        }
        return status;
    }
    if access::record(core, board).is_none() {
        Status::new(tr("Ready to share"), BadgeTone::Neutral)
    } else {
        Status::new(tr("Sharing stopped"), BadgeTone::Neutral).button("share:start", tr("Share again"))
    }
}

// ---------- the dialog of an owner or manager ----------

fn share_title(core: &Core, board: &str) -> String {
    const MAX: usize = 40;
    let name = access::board_title(core, board);
    let mut shown: String = name.chars().take(MAX).collect();
    if name.chars().count() > MAX { shown.push('…'); }
    trf("Share “{board}”", &[("board", &shown)])
}

fn auth_error_row(core: &Core) -> Option<Node> {
    if core.auth.error.is_empty() { return None; }
    let mut row = vec![Node::leaf("share:error", Widget::Text { text: tr("Sign-in unavailable").into_owned(), tone: Tone::Error })];
    if core.auth.configured != Some(false) {
        row.push(action_btn("share:retry", &tr("Retry"), Some("retry.svg"), ButtonKind::Surface, core.auth.busy));
    }
    Some(Node::with("share:error-row", Widget::Row { gap: theme::SPACE_10 }, row))
}

fn foot(buttons: Vec<Node>) -> [Node; 2] {
    [
        Node::leaf("share:foot-divider", Widget::Divider),
        Node::with("share:foot", Widget::Row { gap: theme::SPACE_12 }, buttons),
    ]
}

fn build_invite_section(core: &Core, board: &str, record: Option<&access::SignedAccess>, owner: bool) -> Node {
    let email = &core.access.invite_email;
    let role = core.access.invite_role.unwrap_or(Role::Viewer);
    let mut rows = vec![
        muted("share:invite-label", tr("Email address")),
        Node::with("share:invite-form", Widget::Row { gap: theme::SPACE_8 }, vec![
            field("share:invite-email", email, &tr("Add email address"), 254),
            role_select("share:invite-role", role, owner),
            action_btn("share:invite", &tr("Invite"), None, ButtonKind::Gold, email.trim().is_empty() || record.is_none()),
        ]),
    ];
    let err = draft(core, INVITE_ERR_KEY);
    let note = draft(core, INVITE_NOTE_KEY);
    if !err.is_empty() {
        rows.push(Node::leaf("share:invite-error", Widget::Text { text: err.to_owned(), tone: Tone::Error }));
    } else if !note.is_empty() {
        let msg = if note == "queued" {
            tr("Invite queued").into_owned()
        } else if note.starts_with("invited:") {
            tr("Invite sent").into_owned()
        } else {
            note.to_owned()
        };
        rows.push(muted("share:invite-note", msg));
    } else if is_link_offline(core, board) {
        rows.push(muted("share:invite-note", tr("Offline")));
    }
    Node::with("share:invite-section", Widget::Stack { gap: theme::SPACE_6 }, rows)
}

fn build_manager(core: &Core, board: &str, record: Option<&access::SignedAccess>) -> Node {
    let title = share_title(core, board);
    let mut children = Vec::new();
    if draft(core, ACTIVITY_KEY) == "all" {
        children.push(build_activity_view(core, board));
        children.extend(auth_error_row(core));
        children.extend(foot(vec![action_btn("share:done", &tr("Done"), None, ButtonKind::Surface, false)]));
        return Node::with("share", Widget::Dialog { title }, children);
    }

    let owner = record.is_some_and(|r| access::is_owner(r, &core.device.node_id()));
    children.push(build_invite_section(core, board, record, owner));
    if let Some(record) = record {
        children.extend(build_offer(core, board));
        children.extend(build_requests(core, board, owner));
        children.push(build_people(core, board, record, true, owner));
    } else {
        children.push(build_people_empty());
    }
    let ppl_note = draft(core, PEOPLE_NOTE_KEY);
    if !ppl_note.is_empty() {
        children.push(muted("share:people-note", tr("Person removed")));
    }
    children.push(build_link_band(core, board, record));
    children.push(share_status(core, board).node());
    if owner && record.is_some_and(is_shared) { children.extend(build_save_code(core)); }
    children.push(build_activity_line(core, board));
    if let Some(record) = record {
        children.push(build_advanced(core, board, record, owner));
    }
    children.extend(auth_error_row(core));
    if let Some(confirm) = build_confirm(core, board, record) {
        children.push(confirm);
    }
    children.extend(foot(vec![action_btn("share:done", &tr("Done"), None, ButtonKind::Surface, false)]));
    Node::with("share", Widget::Dialog { title }, children)
}

/// Someone else can reach the board: by name, or with a link.
fn is_shared(record: &access::SignedAccess) -> bool {
    record.body.members.len() + record.body.guests.len() > 1 || record.body.links.iter().any(|l| !l.revoked)
}

/// Once a board is shared, the code that opens the account's boards on another computer matters. Until it is saved.
fn build_save_code(core: &Core) -> Option<Node> {
    crate::akey::recovery_code(core).filter(|_| !crate::akey::code_saved(core))?;
    Some(Node::with("share:save-code", Widget::Row { gap: theme::SPACE_12 }, vec![
        Node::with("share:save-code:copy", Widget::Stack { gap: theme::SPACE_1 }, vec![
            text("share:save-code:title", tr("Save your recovery code")),
            muted("share:save-code:why", tr("You need it on a new or reset computer.")),
        ]),
        action_btn("share:save-code:show", &tr("Show code"), None, ButtonKind::Surface, false),
    ]))
}

fn role_link_off_confirm(role: Role, pick: &Pick) -> (String, String, String, bool) {
    let (title, ok) = match role {
        Role::Editor => (tr("Turn off edit link?"), tr("Turn off edit link")),
        Role::Commenter => (tr("Turn off comment link?"), tr("Turn off comment link")),
        _ => (tr("Turn off view link?"), tr("Turn off view link")),
    };
    let body = match pick {
        Pick::Role(Role::Viewer) => tr("The view-only link will keep working."),
        Pick::Role(Role::Commenter) => tr("The comment link will keep working."),
        _ => tr("People who were invited by email keep their access."),
    };
    (title.into_owned(), body.into_owned(), ok.into_owned(), true)
}

fn build_confirm(core: &Core, board: &str, record: Option<&access::SignedAccess>) -> Option<Node> {
    let key = draft(core, CONFIRM_KEY);
    if key.is_empty() { return None; }
    let offline = is_link_offline(core, board);
    let link_hint = tr("Connect to the internet to change link access.");
    let now = core.device.now_ms();
    let pick = selected_pick(core, board);
    let (title, body, ok_label, needs_online) = if key == CONFIRM_LINK_OFF {
        (
            tr("Turn off all links?").into_owned(),
            tr("People who were invited by email keep their access.").into_owned(),
            tr("Turn off all links").into_owned(),
            true,
        )
    } else if let Some(slug) = key.strip_prefix(CONFIRM_PREFIX_LINK_DOWN) {
        let to = slug_role(slug)?;
        let (title, ok) = match to {
            Role::Commenter => (tr("Change to comment only?"), tr("Change to comment only")),
            _ => (tr("Change to view only?"), tr("Change to view only")),
        };
        (
            title.into_owned(),
            tr("Links with more access will stop working.").into_owned(),
            ok.into_owned(),
            true,
        )
    } else if let Some(slug) = key.strip_prefix(CONFIRM_PREFIX_LEGACY_OFF) {
        let role = slug_role(slug)?;
        role_link_off_confirm(role, &pick)
    } else if let Some(link_id) = key.strip_prefix(CONFIRM_PREFIX_LINK_ID_OFF) {
        let role = record
            .and_then(|r| r.body.links.iter().find(|l| l.id == link_id && !l.revoked))
            .map(|l| l.role)?;
        role_link_off_confirm(role, &pick)
    } else if let Some(email) = key.strip_prefix(CONFIRM_PREFIX_REMOVE_MEMBER) {
        let name = record
            .and_then(|r| r.body.members.iter().find(|m| m.email == email))
            .map(|m| access::display_name(&m.name, &m.email))
            .unwrap_or_else(|| email.to_owned());
        let has_link = record.is_some_and(|r| !live_role_links(r, now).is_empty());
        let body = if has_link {
            tr("They can still open this board with the share link.")
        } else {
            tr("They will no longer be able to open this board.")
        };
        (
            trf("Remove {name} from this board?", &[("name", &name)]),
            body.into_owned(),
            tr("Remove").into_owned(),
            false,
        )
    } else if let Some(node) = key.strip_prefix(CONFIRM_PREFIX_REMOVE_GUEST) {
        let name = record
            .and_then(|r| r.body.guests.iter().find(|g| g.node == node))
            .map(|g| g.name.clone())
            .unwrap_or_else(|| node.to_owned());
        let has_link = record.is_some_and(|r| !live_role_links(r, now).is_empty());
        let body = if has_link {
            tr("They can still open this board with the share link.")
        } else {
            tr("They will no longer be able to open this board.")
        };
        (
            trf("Remove {name} from this board?", &[("name", &name)]),
            body.into_owned(),
            tr("Remove").into_owned(),
            false,
        )
    } else if key == CONFIRM_STOP_SHARING {
        (
            tr("Stop sharing this board?").into_owned(),
            tr("Invited people and anyone with the link will lose access.").into_owned(),
            tr("Stop sharing").into_owned(),
            true,
        )
    } else {
        return None;
    };

    let mut content = vec![
        text("share:confirm:title", title),
        muted("share:confirm:body", body),
    ];
    let disable_ok = needs_online && offline;
    if disable_ok {
        content.push(Node::leaf("share:confirm:offline", Widget::Text { text: link_hint.into_owned(), tone: Tone::Error }));
    }
    content.push(Node::with("share:confirm:actions", Widget::Row { gap: theme::SPACE_8 }, vec![
        action_btn("share:confirm:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false),
        action_btn("share:confirm:ok", &ok_label, None, ButtonKind::DangerQuiet, disable_ok),
    ]));
    Some(Node::with("share:confirm", Widget::Stack { gap: theme::SPACE_12 }, content))
}

fn link_expiry_text(now: u64, expires_ms: Option<u64>) -> String {
    match expires_ms.map(|t| t.saturating_sub(now).div_ceil(DAY_MS)) {
        None => tr("No expiry").into_owned(),
        Some(0 | 1) => tr("Expires within a day").into_owned(),
        Some(days) => trf("Expires in {days} days", &[("days", &days.to_string())]),
    }
}

/// Live links other than the one the menu shows (same or lower role only).
fn other_links<'a>(record: &'a access::SignedAccess, pick: &Pick, now: u64) -> Vec<&'a access::Link> {
    let shown = match pick {
        Pick::Role(role) => role_link(record, *role, now).map(|l| l.id.as_str()),
        _ => None,
    };
    let max_rank = pick_rank(pick);
    record.body.links.iter()
        .filter(|l| {
            !l.revoked
                && l.expires_ms.is_none_or(|t| now < t)
                && Some(l.id.as_str()) != shown
                && role_rank(l.role) <= max_rank
        })
        .collect()
}

/// The Link access section: one select (Off / Can view / Can comment / Can edit), quiet Copy link button,
/// and inline notes (edit warning, still-working higher link, action confirmation).
fn build_link_band(core: &Core, board: &str, record: Option<&access::SignedAccess>) -> Node {
    let now = core.device.now_ms();
    let pick = selected_pick(core, board);
    let link = match (&pick, record) {
        (Pick::Role(role), Some(record)) => role_link(record, *role, now),
        _ => None,
    };
    let is_off = matches!(pick, Pick::People);
    let elsewhere = link.is_some_and(|l| !access::has_link_secret(core, board, &l.id));
    let waits = copy_waits(core, board);
    let copied = draft(core, COPY_DONE_KEY) == board;
    let copy_label = if waits {
        tr("Getting link…")
    } else if copied {
        tr("Link copied")
    } else {
        tr("Copy link")
    };
    let copy_icon = if copied { "check.svg" } else { "duplicate.svg" };

    let mut rows = vec![
        muted("share:link-head", tr("Link access")),
        Node::with("share:link-row", Widget::Row { gap: theme::SPACE_8 }, vec![
            pick_select(&pick),
            action_btn(
                "share:copy",
                &copy_label,
                Some(copy_icon),
                ButtonKind::Surface,
                is_off || waits || elsewhere || core.auth.busy,
            ),
        ]),
    ];

    let mut notes = Vec::new();
    if elsewhere {
        notes.push(muted(
            "share:link-elsewhere",
            tr("Copy this link on the device that made it."),
        ));
    }
    if matches!(pick, Pick::Role(Role::Editor)) {
        notes.push(muted("share:link-warning", tr("Anyone with this link can edit.")));
    }
    if let Some(record) = record
        && let Some(best_higher) = higher_role_links(record, &pick, now).into_iter().max_by_key(|l| role_rank(l.role))
    {
        let (msg, btn_label, slug) = match best_higher.role {
            Role::Editor => (tr("An older link still allows editing."), tr("Turn off edit link"), "edit"),
            Role::Commenter => (tr("An older link still allows commenting."), tr("Turn off comment link"), "comment"),
            _ => (tr("An older link still allows viewing."), tr("Turn off view link"), "view"),
        };
        notes.push(Node::with("share:higher-link", Widget::Row { gap: theme::SPACE_8 }, vec![
            muted("share:higher-link:text", msg),
            action_btn(&format!("share:higher-link:off:{slug}"), &btn_label, None, ButtonKind::Ghost, false),
        ]));
    }
    let link_note = draft(core, LINK_NOTE_KEY);
    if matches!(link_note, "stop-pending" | "stop-sharing") {
        let msg = if link_note == "stop-pending" && keep::pending_off(core, board).is_some() {
            if sync::board_error(core, board).is_some() {
                tr("Couldn't stop sharing")
            } else {
                tr("Stopping sharing…")
            }
        } else {
            tr("Sharing stopped")
        };
        notes.push(muted("share:link-note", msg));
    }
    if !draft(core, STOP_ERR_KEY).is_empty() {
        notes.push(Node::with("share:stop-error", Widget::Row { gap: theme::SPACE_8 }, vec![
            Node::leaf("share:stop-error:text", Widget::Text { text: tr("Couldn't stop sharing").into_owned(), tone: Tone::Error }),
            action_btn("share:stop:retry", &tr("Try again"), None, ButtonKind::Ghost, false),
        ]));
    }
    if !notes.is_empty() {
        rows.push(Node::with("share:link-notes", Widget::Stack { gap: theme::SPACE_4 }, notes));
    }
    Node::with("share:link-band", Widget::Stack { gap: theme::SPACE_6 }, rows)
}

fn pick_select(pick: &Pick) -> Node {
    let value = match pick {
        Pick::Role(Role::Commenter) => "commenter",
        Pick::Role(Role::Editor) => "editor",
        Pick::Role(Role::Viewer) => "viewer",
        _ => "off",
    };
    Node::leaf("share:links:role", Widget::Select { label: String::new(), value: value.into(), options: vec![
        choice("off", tr("Off")),
        choice("viewer", tr("Can view")),
        choice("commenter", tr("Can comment")),
        choice("editor", tr("Can edit")),
    ] })
}

/// The role a waiting person gets unless the owner picks another: what they asked for, or what their link allows.
pub(crate) fn request_role(core: &Core, board: &str, node: &str) -> Role {
    if let Some(role) = core.access.request_roles.get(&access::role_key(board, node)) { return *role; }
    let by_link = core.access.requests.get(board).and_then(|r| r.get(node)).is_some_and(|r| r.link.is_some());
    core.access.request_meta.get(board).and_then(|m| m.get(node))
        .filter(|m| m.upgrade || by_link)
        .map_or(Role::Editor, |m| m.requested_role)
}

fn build_requests(core: &Core, board: &str, owner: bool) -> Option<Node> {
    let requests = core.access.requests.get(board).filter(|r| !r.is_empty())?;
    let rows = requests.values().enumerate().map(|(idx, request)| {
        let prefix = format!("share:request:{}", request.node);
        let upgrade = core.access.request_meta.get(board).and_then(|m| m.get(&request.node)).is_some_and(|m| m.upgrade);
        let detail = if upgrade { tr("Wants to edit").into_owned() }
            else if request.verified { request.user.email.clone() }
            else { tr("Opened your link").into_owned() };
        Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, vec![
            Node::leaf(format!("{prefix}:avatar"), Widget::Avatar {
                initials: access::initials(&request.user.name, &request.user.email),
                peer_index: ((4 + idx) % 5) as u8,
                medium: true,
                online: None,
                image: core.avatar_image(&request.user.picture),
            }),
            Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, vec![
                text(&format!("{prefix}:name"), access::display_name(&request.user.name, &request.user.email)),
                muted(&format!("{prefix}:email"), detail),
            ]),
            Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, vec![
                role_select(&format!("{prefix}:role"), request_role(core, board, &request.node), owner && request.verified),
                action_btn(&format!("{prefix}:deny"), &tr("Decline"), None, ButtonKind::Ghost, false),
                action_btn(&format!("{prefix}:approve"), &if upgrade { tr("Approve") } else { tr("Let in") }, None, ButtonKind::Surface, false),
            ]),
        ])
    }).collect();
    Some(Node::with("share:requests", Widget::Group {
        title: trf("Asking to join ({count})", &[("count", &requests.len().to_string())]),
    }, rows))
}

fn build_expiry_popover(core: &Core, prefix: &str, name: &str, expires_ms: Option<u64>) -> Node {
    let pop_id = format!("{prefix}:expiry-pop");
    let now = core.device.now_ms();
    let help = match expires_ms {
        Some(at) => trf("Until {date}", &[("date", &short_date(at))]),
        None => tr("No expiry").into_owned(),
    };
    Node::with(pop_id, Widget::Stack { gap: theme::SPACE_8 }, vec![
        Node::with(format!("{prefix}:expiry-pop:head"), Widget::Row { gap: theme::SPACE_8 }, vec![
            text(&format!("{prefix}:expiry-pop:title"), trf("Access expires for {name}", &[("name", name)])),
            Node::leaf(format!("{prefix}:expiry-pop:close"), Widget::IconButton {
                icon: "close.svg".into(), tooltip: tr("Close").into_owned(), selected: false, disabled: false,
            }),
        ]),
        expiry_select(&format!("{prefix}:expiry"), now, expires_ms, &tr("Never"), "none"),
        muted(&format!("{prefix}:expiry-pop:help"), help),
    ])
}

fn build_people_empty() -> Node {
    Node::with("share:people-section", Widget::Stack { gap: theme::SPACE_6 }, vec![
        muted("share:people-head", tr("People with access")),
        Node::with("share:people", Widget::Stack { gap: 0.0 }, vec![
            muted("share:people:empty", tr("Only you")),
        ]),
    ])
}

fn build_people(core: &Core, board: &str, record: &access::SignedAccess, manage: bool, owner: bool) -> Node {
    let me = core.device.node_id();
    let my_email = core.auth.user.as_ref().map(|u| u.email.as_str()).unwrap_or("");
    let session = core.sync.sessions.get(board);
    let mut rows = Vec::new();
    // Owner first, then other members, preserving original order inside each group.
    let mut ordered_members: Vec<(usize, &access::Member)> = record.body.members.iter().enumerate().collect();
    ordered_members.sort_by_key(|(idx, m)| (u8::from(m.role != Role::Owner), *idx));
    for (idx, member) in ordered_members {
        let prefix = format!("share:member:{}", member.email);
        let is_me = !my_email.is_empty() && member.email.eq_ignore_ascii_case(my_email);
        let base_name = access::display_name(&member.name, &member.email);
        let shown_name = if is_me { trf("{name} (you)", &[("name", &base_name)]) } else { base_name.clone() };
        let online = member.nodes.iter().any(|node| {
            node == &me || session.is_some_and(|sess| sess.peers.contains_key(node))
        });
        let email_line = match member.expires_ms {
            Some(at) => format!("{} · {}", member.email, trf("until {date}", &[("date", &short_date(at))])),
            None => member.email.clone(),
        };
        let mut row = vec![
            Node::leaf(format!("{prefix}:avatar"), Widget::Avatar {
                initials: access::initials(&member.name, &member.email),
                peer_index: (idx % 5) as u8,
                medium: true,
                online: Some(online),
                image: core.avatar_image(&member.picture),
            }),
            Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, vec![
                text(&format!("{prefix}:name"), shown_name),
                muted(&format!("{prefix}:email"), email_line),
            ]),
        ];
        let editable = member.role != Role::Owner && manage && (owner || member.role != Role::Manager);
        if editable {
            row.push(person_role_select(&format!("{prefix}:role"), member.role, owner));
        } else {
            row.push(muted(&format!("{prefix}:role"), role_label(member.role)));
        }
        let row_node = Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, row);
        let pop_id = format!("{prefix}:expiry-pop");
        if editable && core.popover.as_deref() == Some(pop_id.as_str()) {
            rows.push(Node::with(format!("{prefix}:wrap"), Widget::Stack { gap: theme::SPACE_4 }, vec![
                row_node,
                build_expiry_popover(core, &prefix, &base_name, member.expires_ms),
            ]));
        } else {
            rows.push(row_node);
        }
    }
    for (idx, guest) in record.body.guests.iter().enumerate() {
        let prefix = format!("share:guest:{}", guest.node);
        // An online guest announced the name it uses now (its settings display name); the
        // admitted name may predate that, so the list matches its cursor and comments.
        let live_name = session
            .and_then(|sess| sess.peers.get(&guest.node))
            .map(|peer| peer.name.trim())
            .filter(|name| !name.is_empty() && !crate::identity::is_self_alias(name));
        let guest_name = live_name.unwrap_or(&guest.name);
        let name = if guest.node == me { trf("{name} (you)", &[("name", guest_name)]) } else { guest_name.to_owned() };
        let online = guest.node == me || session.is_some_and(|sess| sess.peers.contains_key(&guest.node));
        let kind_line = match guest.expires_ms {
            Some(at) => format!("{} · {}", tr("Joined with a link"), trf("until {date}", &[("date", &short_date(at))])),
            None => tr("Joined with a link").into_owned(),
        };
        let mut row = vec![
            Node::leaf(format!("{prefix}:avatar"), Widget::Avatar {
                initials: access::initials(guest_name, ""),
                peer_index: ((record.body.members.len() + idx) % 5) as u8,
                medium: true,
                online: Some(online),
                image: None,
            }),
            Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, vec![
                text(&format!("{prefix}:name"), name),
                muted(&format!("{prefix}:kind"), kind_line),
            ]),
        ];
        if manage {
            row.push(person_role_select(&format!("{prefix}:role"), guest.role, false));
        } else {
            row.push(muted(&format!("{prefix}:role"), role_label(guest.role)));
        }
        let row_node = Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, row);
        let pop_id = format!("{prefix}:expiry-pop");
        if manage && core.popover.as_deref() == Some(pop_id.as_str()) {
            rows.push(Node::with(format!("{prefix}:wrap"), Widget::Stack { gap: theme::SPACE_4 }, vec![
                row_node,
                build_expiry_popover(core, &prefix, guest_name, guest.expires_ms),
            ]));
        } else {
            rows.push(row_node);
        }
    }
    if rows.is_empty() {
        return build_people_empty();
    }
    let total = record.body.members.len() + record.body.guests.len();
    let heading = if total > 3 {
        trf("People with access ({count})", &[("count", &total.to_string())])
    } else {
        tr("People with access").into_owned()
    };
    Node::with("share:people-section", Widget::Stack { gap: theme::SPACE_6 }, vec![
        muted("share:people-head", heading),
        Node::with("share:people", Widget::Stack { gap: 0.0 }, rows),
    ])
}

/// Everything most people never need, closed until asked for.
fn build_advanced(core: &Core, board: &str, record: &access::SignedAccess, owner: bool) -> Node {
    let open = draft(core, ADVANCED_KEY) == "open";
    let mut rows = vec![action_btn(
        "share:advanced:toggle",
        &tr("Advanced"),
        Some(if open { "chevron-down.svg" } else { "chevron-right.svg" }),
        ButtonKind::Ghost,
        false,
    )];
    if open {
        let mut settings_rows = Vec::new();
        settings_rows.extend(build_domains(core, record));
        settings_rows.extend(build_ownership(core, record, owner));
        if owner {
            settings_rows.push(Node::with("share:recovery:row", Widget::Row { gap: theme::SPACE_8 }, vec![
                Node::with("share:recovery:copy", Widget::Stack { gap: theme::SPACE_1 }, vec![
                    text("share:recovery:label", tr("Recovery code")),
                    muted("share:recovery:desc", tr("Lets you open your boards on a new computer")),
                ]),
                action_btn("share:recovery:open", &tr("Open"), Some("chevron-right.svg"), ButtonKind::Ghost, false),
            ]));
        }
        // Ask-me-first approval toggle for the currently selected live role link.
        let now = core.device.now_ms();
        if let Pick::Role(role) = selected_pick(core, board)
            && let Some(link) = role_link(record, role, now)
        {
            let slug = slug_of(role);
            settings_rows.push(Node::leaf(format!("share:rlink:{slug}:approval"), Widget::Toggle {
                label: tr("Ask me first").into_owned(),
                value: link.approval,
                disabled: false,
            }));
            settings_rows.extend(existing_link_meta_rows(&format!("share:rlink:{slug}"), link, is_link_offline(core, board)));
        }
        settings_rows.extend(build_links(core, board, record));
        if !settings_rows.is_empty() {
            rows.push(Node::with("share:advanced:body", Widget::Stack { gap: theme::SPACE_8 }, settings_rows));
        }

        let mut danger_rows = Vec::new();
        if core.sync.sessions.contains_key(board) {
            let label = if owner { tr("Stop sharing") } else { tr("Disconnect") };
            let desc = if owner {
                tr("Invited people and link guests lose access")
            } else {
                tr("Leave this shared board on this device")
            };
            danger_rows.push(Node::with("share:stop:row", Widget::Stack { gap: theme::SPACE_2 }, vec![
                action_btn("share:stop", &label, None, ButtonKind::DangerQuiet, false),
                muted("share:stop:desc", desc),
            ]));
        }
        if owner && keep::is_kept(core, board) && !keep::gone(core, board) {
            danger_rows.push(Node::with("share:online:delete:row", Widget::Stack { gap: theme::SPACE_2 }, vec![
                action_btn("share:online:delete", &tr("Delete the online copy"), None, ButtonKind::DangerQuiet, false),
                muted("share:online:delete:desc", tr("Changes will stay on this device.")),
            ]));
        }
        if !danger_rows.is_empty() {
            rows.push(Node::with("share:advanced:danger", Widget::Stack { gap: theme::SPACE_8 }, danger_rows));
        }
    }
    Node::with("share:advanced", Widget::Stack { gap: theme::SPACE_10 }, rows)
}

/// Quiet Advanced rows for an existing link that already carries an expiry or password (clear-only; no set controls).
fn existing_link_meta_rows(prefix: &str, link: &access::Link, offline: bool) -> Vec<Node> {
    let mut rows = Vec::new();
    if let Some(at) = link.expires_ms {
        rows.push(Node::with(format!("{prefix}:expiry-row"), Widget::Row { gap: theme::SPACE_8 }, vec![
            muted(&format!("{prefix}:expiry-text"), trf("Link expires {date}", &[("date", &short_date(at))])),
            action_btn(&format!("{prefix}:expiry:clear"), &tr("Remove"), None, ButtonKind::Ghost, offline),
        ]));
    }
    if link.has_password {
        rows.push(Node::with(format!("{prefix}:password-row"), Widget::Row { gap: theme::SPACE_8 }, vec![
            muted(&format!("{prefix}:password-text"), tr("Link has a password")),
            action_btn(&format!("{prefix}:password:clear"), &tr("Remove"), None, ButtonKind::Ghost, offline),
        ]));
    }
    rows
}

/// Links that still work besides the one in the link menu (same or weaker role only).
fn build_links(core: &Core, board: &str, record: &access::SignedAccess) -> Option<Node> {
    let now = core.device.now_ms();
    let offline = is_link_offline(core, board);
    let rows: Vec<Node> = other_links(record, &selected_pick(core, board), now).into_iter().flat_map(|link| {
        let prefix = format!("share:link:{}", link.id);
        let mut controls = Vec::new();
        if access::has_link_secret(core, board, &link.id) {
            controls.push(action_btn(&format!("{prefix}:copy"), &tr("Copy"), Some("duplicate.svg"), ButtonKind::Surface,
                copy_waits(core, board)));
        }
        controls.push(action_btn(&format!("{prefix}:revoke"), &tr("Turn off"), None, ButtonKind::DangerQuiet, false));
        let mut items = vec![Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, vec![
            Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, vec![
                text(&format!("{prefix}:name"), role_label(link.role)),
                muted(&format!("{prefix}:detail"), link_detail(link, now)),
            ]),
            Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, controls),
        ])];
        items.extend(existing_link_meta_rows(&prefix, link, offline));
        items
    }).collect();
    (!rows.is_empty()).then(|| Node::with("share:links", Widget::Group { title: tr("Other links still working").into_owned() }, rows))
}

fn link_detail(link: &access::Link, now: u64) -> String {
    let mut detail = vec![link_expiry_text(now, link.expires_ms)];
    if link.approval { detail.push(tr("Approval required").into_owned()); }
    detail.join(" ")
}

/// Ownership offered to this device: the one thing here that needs an answer.
fn build_offer(core: &Core, board: &str) -> Option<Node> {
    access::offered_to_me(core, board).then(|| Node::with("share:offer", Widget::Stack { gap: theme::SPACE_8 }, vec![
        muted("share:transfer:offer", tr("Accept to take ownership of this board.")),
        action_btn("share:transfer:accept", &tr("Accept ownership"), None, ButtonKind::Gold, false),
    ]))
}

/// The dialog of someone who cannot change the sharing.
fn build_member(core: &Core, board: &str, record: &access::SignedAccess) -> Node {
    let me = core.device.node_id();
    let session = core.sync.sessions.get(board);
    let owner = access::owner_info(core, board).map(|(name, _)| name);
    let mut children = Vec::new();
    if let Some(role) = access::active_role_of(record, &me, core.device.now_ms()) {
        children.push(text("share:my-role", trf("Your access: {role}", &[("role", &role_label(role))])));
    }
    if can_request_edit(core) {
        children.push(if core.access.upgrade_pending.contains_key(board) {
            muted("share:request-edit:sent", tr("Edit access requested"))
        } else {
            action_btn("share:request-edit", &tr("Ask to edit"), None, ButtonKind::Surface, false)
        });
    }
    children.extend(build_offer(core, board));
    let status = if sync::board_error(core, board).is_some() {
        Some(Status::new(tr("Can't connect"), BadgeTone::Danger).status_sub(tr("Check your internet.")).button("share:try-again", tr("Try again")))
    } else if let Some(session) = session {
        receiving(core, session).map(receiving_status)
    } else {
        Some(Status::new(tr("Disconnected"), BadgeTone::Neutral))
    };
    children.extend(status.map(Status::node));
    children.push(build_people(core, board, record, false, false));
    children.push(invite_row(core, board, owner.as_deref()));
    children.extend(auth_error_row(core));
    children.extend(foot(vec![
        if session.is_some() { action_btn("share:stop", &tr("Disconnect"), None, ButtonKind::DangerQuiet, false) }
        else { action_btn("share:start", &tr("Reconnect"), None, ButtonKind::Surface, core.auth.busy) },
        action_btn("share:done", &tr("Done"), None, ButtonKind::Surface, false),
    ]));
    Node::with("share", Widget::Dialog { title: share_title(core, board) }, children)
}

fn domain_rule_select(id: &str, role: Option<Role>) -> Node {
    let value = match role {
        None => "off",
        Some(Role::Commenter) => "commenter",
        Some(Role::Editor) => "editor",
        Some(_) => "viewer",
    };
    let options = vec![
        choice("off", tr("Off")),
        choice("viewer", tr("Can view")),
        choice("commenter", tr("Can comment")),
        choice("editor", tr("Can edit")),
    ];
    Node::leaf(id, Widget::Select { label: String::new(), value: value.into(), options })
}

fn parse_domain_role(value: &Value) -> Option<Option<Role>> {
    match value {
        Value::Text(t) => match t.as_str() {
            "off" => Some(None),
            "viewer" => Some(Some(Role::Viewer)),
            "commenter" => Some(Some(Role::Commenter)),
            "editor" => Some(Some(Role::Editor)),
            _ => None,
        },
        _ => None,
    }
}

/// Google Workspace organisation sharing: a quick row for the signed-in domain plus custom domains.
fn build_domains(core: &Core, record: &access::SignedAccess) -> Option<Node> {
    if core.access.local_hd.is_none() && record.body.domains.is_empty() { return None; }
    let mut rows = Vec::new();
    let rule_of = |domain: &str| record.body.domains.iter().find(|d| d.domain == domain).map(|d| d.role);
    if let Some(hd) = core.access.local_hd.as_deref() {
        rows.push(Node::with("share:domain:quick", Widget::Row { gap: theme::SPACE_10 }, vec![
            text("share:domain:quick:name", trf("Anyone at {domain}", &[("domain", hd)])),
            domain_rule_select("share:domain:quick:role", rule_of(hd)),
        ]));
    }
    for rule in record.body.domains.iter().filter(|d| core.access.local_hd.as_deref() != Some(d.domain.as_str())) {
        let prefix = format!("share:domain:rule:{}", rule.domain);
        rows.push(Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, vec![
            text(&format!("{prefix}:name"), trf("Anyone at {domain}", &[("domain", &rule.domain)])),
            domain_rule_select(&format!("{prefix}:role"), Some(rule.role)),
        ]));
    }
    let typed = draft(core, DOMAIN_INPUT_KEY);
    let role = match draft(core, DOMAIN_ROLE_KEY) { "commenter" => Role::Commenter, "editor" => Role::Editor, _ => Role::Viewer };
    rows.push(Node::with("share:domain:form", Widget::Row { gap: theme::SPACE_8 }, vec![
        field("share:domain:input", typed, &tr("For example: studio.example"), 253),
        role_select("share:domain:role", role, false),
        action_btn("share:domain:add", &tr("Add"), None, ButtonKind::Surface, typed.trim().is_empty()),
    ]));
    Some(Node::with("share:domains", Widget::Group { title: tr("Limit by email domain").into_owned() }, rows))
}

/// One-line summary of the latest access change, with "View activity" to open the full list.
fn build_activity_line(core: &Core, board: &str) -> Node {
    let events = access::activity(core, board);
    let now = core.device.now_ms();
    let Some(latest) = events.first() else {
        return Node::with("share:activity-line", Widget::Row { gap: theme::SPACE_8 }, vec![
            muted("share:activity:summary", tr("No activity yet")),
        ]);
    };
    let line = match latest.at_ms {
        Some(ms) => format!("{} · {}", latest.summary, relative_time(now, ms)),
        None => latest.summary.clone(),
    };
    Node::with("share:activity-line", Widget::Row { gap: theme::SPACE_8 }, vec![
        muted("share:activity:summary", line),
        action_btn("share:activity:open", &tr("View activity"), None, ButtonKind::Ghost, false),
    ])
}

/// Full activity list view (swapped inside the fixed Share dialog frame).
fn build_activity_view(core: &Core, board: &str) -> Node {
    let events = access::activity(core, board);
    let now = core.device.now_ms();
    let mut rows = vec![
        Node::with("share:activity:head", Widget::Row { gap: theme::SPACE_8 }, vec![
            action_btn("share:activity:back", &tr("Back"), Some("chevron-left.svg"), ButtonKind::Ghost, false),
            text("share:activity:title", tr("Activity")),
        ]),
    ];
    if events.is_empty() {
        rows.push(muted("share:activity:empty", tr("No activity yet")));
    }
    let mut list = Vec::new();
    for (idx, event) in events.iter().take(50).enumerate() {
        let prefix = format!("share:activity:{}", event.rev);
        let when = event.at_ms.map(|ms| relative_time(now, ms)).unwrap_or_default();
        let mut copy = vec![text(&format!("{prefix}:summary"), event.summary.clone())];
        if !when.is_empty() {
            copy.push(muted(&format!("{prefix}:meta"), when));
        }
        let mut row = Vec::new();
        if !event.actor.trim().is_empty() && event.actor != tr("Recovery key") {
            row.push(Node::leaf(format!("{prefix}:avatar"), Widget::Avatar {
                initials: access::initials(&event.actor, ""),
                peer_index: (idx % 5) as u8,
                medium: true,
                online: None,
                image: None,
            }));
        }
        row.push(Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, copy));
        list.push(Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, row));
    }
    if !list.is_empty() {
        rows.push(Node::with("share:activity:list", Widget::Stack { gap: theme::SPACE_8 }, list));
    }
    Node::with("share:activity-view", Widget::Stack { gap: theme::SPACE_10 }, rows)
}

fn build_ownership(core: &Core, record: &access::SignedAccess, owner: bool) -> Option<Node> {
    let pending = &record.body.pending_owner;
    let mut rows = Vec::new();
    if owner && !pending.is_empty() {
        rows.push(muted("share:transfer:waiting", tr("Transfer pending")));
        rows.push(action_btn("share:transfer:cancel", &tr("Cancel transfer"), None, ButtonKind::DangerQuiet, false));
    } else if owner {
        rows.push(Node::with("share:transfer-form", Widget::Row { gap: theme::SPACE_8 }, vec![
            Node::leaf("share:transfer:email", Widget::Field {
                label: String::new(),
                value: core.access.transfer_email.clone(),
                placeholder: tr("New owner's Google email").into_owned(),
                max_len: 254,
                error: String::new(),
                disabled: false,
            }),
            action_btn("share:transfer:start", &tr("Transfer"), None, ButtonKind::Surface, core.access.transfer_email.trim().is_empty()),
        ]));
    }
    if owner {
        let help = if user_recovery_in(core, record) {
            tr("A new key replaces the old key.")
        } else {
            tr("Save a key to recover this board.")
        };
        rows.push(Node::with("share:recovery", Widget::Row { gap: theme::SPACE_8 }, vec![
            muted("share:recovery:help", help),
            action_btn("share:recovery:save", &tr("Save recovery key"), Some("save.svg"), ButtonKind::Surface, false),
        ]));
    }
    (!rows.is_empty()).then(|| Node::with("share:ownership", Widget::Group { title: tr("Ownership").into_owned() }, rows))
}

/// Build the tree only when Share is the current dialog.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::Share) {
        return None;
    }
    if core.access.web_list {
        return Some(build_web_list(core));
    }
    // A signed-out `#t=` web session must sign in first, not sit in guest-waiting.
    if access::join_needs_sign_in(core, target_board(core)) {
        return Some(build_signed_out(core));
    }
    let Some(board) = target_board(core) else {
        return Some(build_signed_out(core));
    };
    if core.access.pending.contains_key(board)
        || (!access::has_device_access(core, board)
            && (core.access.notice.contains_key(board) || !core.caps.share_manage))
    {
        return Some(build_guest_waiting(core, board));
    }
    let me = core.device.node_id();
    let record = access::record(core, board);
    let guest_device = record.as_ref().is_some_and(|r| r.body.guests.iter().any(|g| g.node == me));
    if core.auth.user.is_none() && !guest_device {
        return Some(build_signed_out(core));
    }
    Some(match &record {
        Some(record) if !access::can_manage(record, &me) => build_member(core, board, record),
        record => build_manager(core, board, record.as_ref()),
    })
}


fn parse_role(value: &Value) -> Option<Role> {
    match value {
        Value::Text(text) if text == "editor" => Some(Role::Editor),
        Value::Text(text) if text == "viewer" => Some(Role::Viewer),
        Value::Text(text) if text == "commenter" => Some(Role::Commenter),
        Value::Text(text) if text == "manager" => Some(Role::Manager),
        _ => None,
    }
}

fn slug_role(slug: &str) -> Option<Role> {
    ROLE_LINKS.iter().find(|(s, _)| *s == slug).map(|(_, r)| *r)
}

fn slug_of(role: Role) -> &'static str {
    ROLE_LINKS.iter().find(|(_, r)| *r == role).map_or("view", |(s, _)| s)
}

/// Run `sync::stop_sharing` and report pending/success only after its result is known; errors stay retryable.
fn run_stop_sharing(core: &mut Core, board: &str) -> Vec<Effect> {
    core.setting_drafts.remove(COPY_WAIT_KEY);
    core.setting_drafts.remove(COPY_DONE_KEY);
    core.setting_drafts.remove(STOP_ERR_KEY);
    let mut fx = sync::stop_sharing(core, board);
    let err = fx.iter().find_map(|e| match e {
        Effect::Error(msg) => Some(msg.clone()),
        _ => None,
    });
    if let Some(msg) = err {
        if matches!(draft(core, LINK_NOTE_KEY), "stop-sharing" | "stop-pending") {
            core.setting_drafts.remove(LINK_NOTE_KEY);
        }
        core.setting_drafts.insert(STOP_ERR_KEY.into(), msg);
    } else if keep::pending_off(core, board).is_some() {
        core.setting_drafts.insert(LINK_NOTE_KEY.into(), "stop-pending".into());
    } else {
        core.setting_drafts.insert(LINK_NOTE_KEY.into(), "stop-sharing".into());
    }
    if !fx.contains(&Effect::View) {
        fx.push(Effect::View);
    }
    fx
}

/// Turn a link off; guests who already joined keep access, so say how many remain.
fn revoke_link_with_notice(core: &mut Core, board: &str, link: &str) -> anyhow::Result<Vec<Effect>> {
    if is_link_offline(core, board) {
        return Ok(vec![]);
    }
    // A copy waiting for a link must not make a fresh one after this one was turned off.
    core.setting_drafts.remove(COPY_WAIT_KEY);
    let joined = access::record(core, board)
        .map_or(0, |r| r.body.guests.iter().filter(|g| g.link == link).count());
    let effects = access::revoke_link(core, board, link)?;
    let body = if joined > 0 { tr("Existing guests keep access.") } else { "".into() };
    toasts::push_notice(core, tr("Link turned off"), body);
    Ok(effects)
}

/// Events from one of the three role link rows (`share:rlink:<slug>:<action>`).
fn handle_role_link(core: &mut Core, board: &str, rest: &str, value: Value) -> anyhow::Result<Vec<Effect>> {
    let Some((slug, action)) = rest.split_once(':') else { return Ok(vec![]) };
    let Some(role) = slug_role(slug) else { return Ok(vec![]) };
    let Some(record) = access::record(core, board) else { return Ok(vec![]) };
    let link = role_link(&record, role, core.device.now_ms()).map(|l| l.id.clone());
    let pw_key = format!(":share:pw:{slug}");
    match (action, link) {
        ("copy", _) if value == Value::Click => Ok(copy(core, board, &Pick::Role(role))),
        ("revoke", Some(link)) if value == Value::Click => revoke_link_with_notice(core, board, &link),
        ("expiry", Some(link)) => match link_expiry_from(&value) {
            Some(expiry) => access::set_link_expiry(core, board, &link, expiry),
            None => Ok(vec![]),
        },
        ("expiry:clear", Some(link)) if value == Value::Click => {
            if is_link_offline(core, board) {
                return Ok(vec![]);
            }
            access::set_link_expiry(core, board, &link, access::LinkExpiry::Never)
        }
        ("approval", Some(link)) => match value {
            Value::Bool(on) => access::set_link_approval(core, board, &link, on),
            _ => Ok(vec![]),
        },
        ("password", _) => {
            if let Value::Text(pw) = value {
                core.setting_drafts.insert(pw_key, pw.chars().take(128).collect());
            }
            Ok(vec![Effect::View])
        }
        ("password:set", Some(link)) if value == Value::Click => {
            let pw = draft(core, &pw_key).trim().to_owned();
            if pw.is_empty() {
                return Ok(vec![]);
            }
            let fx = access::set_link_password(core, board, &link, Some(&pw))?;
            core.setting_drafts.remove(&pw_key);
            Ok(fx)
        }
        ("password:clear", Some(link)) if value == Value::Click => {
            if is_link_offline(core, board) {
                return Ok(vec![]);
            }
            access::set_link_password(core, board, &link, None)
        }
        _ => Ok(vec![]),
    }
}

/// Apply a Share node event, enforcing owner rules independently of widget state.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::Share) {
        return vec![];
    }
    if id == "share" && value == Value::Click {
        // Escape / backdrop closes the top layer inside Share first.
        if core.popover.take().is_some() {
            return vec![Effect::View];
        }
        if core.setting_drafts.remove(CONFIRM_KEY).is_some() {
            return vec![Effect::View];
        }
        if draft(core, ACTIVITY_KEY) == "all" {
            core.setting_drafts.remove(ACTIVITY_KEY);
            return vec![Effect::View];
        }
    }
    if matches!(id, "share" | "share:done" | "share:keep-waiting") && value == Value::Click {
        let waiting = core.waiting_for_access();
        if !core.caps.library && (core.access.web_list || waiting || core.board.is_none()) { return vec![]; }
        let waiting_board = if waiting { core.board_id.clone() } else { None };
        // An ended join was read: closing it forgets it.
        if let Some(board) = target_board(core).map(str::to_owned)
            && !waiting && !access::has_device_access(core, &board)
        {
            core.access.notice.remove(&board);
        }
        let needs_sign_in = access::join_needs_sign_in(core, target_board(core));
        if needs_sign_in { core.access.resume_link = None; }
        core.dialog = None;
        core.access.share_board = None;
        clear_keep_prompts(core);
        if let Some(board) = waiting_board {
            if needs_sign_in { access::ask_sign_in_later(core); }
            crate::library::release_writer(core, &board);
            core.access.auto_open.insert(board);
            core.board = None;
            core.board_id = None;
            core.selection.clear();
            core.popover = None;
            return vec![Effect::BoardChanged, Effect::View];
        }
        return vec![Effect::View];
    }
    if id == "share:sign-in" && value == Value::Click && access::join_needs_sign_in(core, target_board(core)) {
        let mut effects = access::require_token(core);
        effects.push(Effect::View);
        return effects;
    }
    if id == "share:sign-in" && value == Value::Click {
        let resume = target_board(core).map(str::to_owned);
        return auth::sign_in(core, resume);
    }
    if core.access.web_list && value == Value::Click && let Some(rest) = id.strip_prefix("library:shared:") {
        return crate::panels::library::shared_action(core, rest);
    }
    if id == "share:boards" && value == Value::Click && !core.caps.library {
        return core.show_shared_boards();
    }
    if id == "share:sign-in:cancel" && value == Value::Click {
        return auth::cancel_sign_in(core);
    }
    if id == "share:sign-out" && value == Value::Click && !core.caps.library && core.auth.user.is_some() {
        let mut effects = auth::sign_out(core);
        if core.access.web_list { effects.extend(core.show_shared_boards()); }
        return effects;
    }
    if id == "share:retry" && value == Value::Click {
        return auth::retry(core);
    }
    if id == "share:recovery:use" && value == Value::Click {
        return vec![Effect::PickFile { purpose: "recovery-key".into(), extensions: vec!["txt".into()] }];
    }
    let Some(board) = target_board(core).map(str::to_owned) else {
        return vec![];
    };
    if id == "share:start" && value == Value::Click {
        core.sync.auto_host_failed.remove(&board);
        core.setting_drafts.remove(STOP_ERR_KEY);
        if is_closed(core, &board) { return open_to_share(core, &board); }
        return sync::host(core, &board);
    }
    if id == "share:stop" && value == Value::Click {
        if owns(core, &board) {
            core.setting_drafts.insert(CONFIRM_KEY.into(), CONFIRM_STOP_SHARING.into());
            return vec![Effect::View];
        }
        return sync::leave(core, &board);
    }
    if id == "share:status:turn-off" && value == Value::Click {
        return crate::panels::devices::toggle_saving_online(core, &board);
    }
    if id == "share:status:turn-on" && value == Value::Click {
        return crate::panels::devices::toggle_saving_online(core, &board);
    }
    // The setting "Only people on my network" is what keeps every link of this device on that network.
    if id == "share:status:go-online" && value == Value::Click {
        return crate::panels::settings::allow_internet(core);
    }
    if id == "share:online:delete" && value == Value::Click {
        return crate::panels::devices::ask_delete_online(core, &board);
    }
    if id == "share:save-code:show" && value == Value::Click {
        return crate::panels::devices::show_recovery_from_share(core);
    }
    if id == "share:recovery:open" && value == Value::Click {
        return crate::panels::devices::show_recovery(core);
    }
    if id == "share:confirm:cancel" && value == Value::Click {
        core.setting_drafts.remove(CONFIRM_KEY);
        return vec![Effect::View];
    }
    if id == "share:confirm:ok" && value == Value::Click {
        let Some(confirm) = core.setting_drafts.get(CONFIRM_KEY).cloned() else {
            return vec![];
        };
        let offline = is_link_offline(core, &board);
        let result: anyhow::Result<Vec<Effect>> = (|| {
            if confirm == CONFIRM_LINK_OFF {
                if offline { return Ok(vec![]); }
                core.setting_drafts.remove(CONFIRM_KEY);
                let now = core.device.now_ms();
                let ids: Vec<String> = access::record(core, &board)
                    .map(|r| live_role_links(&r, now).into_iter().map(|l| l.id.clone()).collect())
                    .unwrap_or_default();
                let mut fx = Vec::new();
                for link_id in ids {
                    fx.extend(revoke_link_with_notice(core, &board, &link_id)?);
                }
                core.setting_drafts.insert(link_role_key(&board), "off".into());
                core.setting_drafts.remove(COPY_DONE_KEY);
                core.setting_drafts.remove(LINK_NOTE_KEY);
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if let Some(slug) = confirm.strip_prefix(CONFIRM_PREFIX_LINK_DOWN) {
                if offline { return Ok(vec![]); }
                let Some(new_role) = slug_role(slug) else { return Ok(vec![]) };
                core.setting_drafts.remove(CONFIRM_KEY);
                let now = core.device.now_ms();
                let higher_ids: Vec<String> = access::record(core, &board)
                    .map(|r| live_role_links(&r, now).into_iter()
                        .filter(|l| role_rank(l.role) > role_rank(new_role))
                        .map(|l| l.id.clone())
                        .collect())
                    .unwrap_or_default();
                let mut fx = Vec::new();
                let (_, make_fx) = access::ensure_role_link(core, &board, new_role)?;
                fx.extend(make_fx);
                for link_id in higher_ids {
                    fx.extend(revoke_link_with_notice(core, &board, &link_id)?);
                }
                let key_val = match new_role {
                    Role::Commenter => "commenter",
                    Role::Editor => "editor",
                    _ => "viewer",
                };
                core.setting_drafts.insert(link_role_key(&board), key_val.into());
                core.setting_drafts.remove(COPY_DONE_KEY);
                core.setting_drafts.remove(LINK_NOTE_KEY);
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if let Some(slug) = confirm.strip_prefix(CONFIRM_PREFIX_LEGACY_OFF) {
                if offline { return Ok(vec![]); }
                let Some(role) = slug_role(slug) else { return Ok(vec![]) };
                core.setting_drafts.remove(CONFIRM_KEY);
                let now = core.device.now_ms();
                let ids: Vec<String> = access::record(core, &board)
                    .map(|r| live_role_links(&r, now).into_iter()
                        .filter(|l| l.role == role)
                        .map(|l| l.id.clone())
                        .collect())
                    .unwrap_or_default();
                let mut fx = Vec::new();
                for link_id in ids {
                    fx.extend(revoke_link_with_notice(core, &board, &link_id)?);
                }
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if let Some(link_id) = confirm.strip_prefix(CONFIRM_PREFIX_LINK_ID_OFF) {
                if offline { return Ok(vec![]); }
                core.setting_drafts.remove(CONFIRM_KEY);
                let mut fx = revoke_link_with_notice(core, &board, link_id)?;
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if let Some(email) = confirm.strip_prefix(CONFIRM_PREFIX_REMOVE_MEMBER) {
                core.setting_drafts.remove(CONFIRM_KEY);
                let name = access::record(core, &board)
                    .and_then(|r| r.body.members.iter().find(|m| m.email == email).map(|m| access::display_name(&m.name, &m.email)))
                    .unwrap_or_else(|| email.to_owned());
                let mut fx = access::remove(core, &board, email)?;
                core.setting_drafts.insert(PEOPLE_NOTE_KEY.into(), name);
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if let Some(node) = confirm.strip_prefix(CONFIRM_PREFIX_REMOVE_GUEST) {
                core.setting_drafts.remove(CONFIRM_KEY);
                let name = access::record(core, &board)
                    .and_then(|r| r.body.guests.iter().find(|g| g.node == node).map(|g| g.name.clone()))
                    .unwrap_or_else(|| node.to_owned());
                let mut fx = access::remove_guest(core, &board, node)?;
                core.setting_drafts.insert(PEOPLE_NOTE_KEY.into(), name);
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            } else if confirm == CONFIRM_STOP_SHARING {
                if offline { return Ok(vec![]); }
                core.setting_drafts.remove(CONFIRM_KEY);
                Ok(run_stop_sharing(core, &board))
            } else {
                core.setting_drafts.remove(CONFIRM_KEY);
                Ok(vec![Effect::View])
            }
        })();
        return result.unwrap_or_else(|error| share_error(core, error));
    }
    if let Some(slug) = id.strip_prefix("share:higher-link:off:") && value == Value::Click {
        if slug_role(slug).is_some() {
            core.setting_drafts.insert(CONFIRM_KEY.into(), format!("{CONFIRM_PREFIX_LEGACY_OFF}{slug}"));
        }
        return vec![Effect::View];
    }
    if id == "share:advanced:toggle" && value == Value::Click {
        if core.setting_drafts.remove(ADVANCED_KEY).is_none() {
            core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());
        }
        return vec![Effect::View];
    }
    if id == "share:activity:open" && value == Value::Click {
        core.setting_drafts.insert(ACTIVITY_KEY.into(), "all".into());
        return vec![Effect::View];
    }
    if id == "share:activity:back" && value == Value::Click {
        core.setting_drafts.remove(ACTIVITY_KEY);
        return vec![Effect::View];
    }
    if id.ends_with(":expiry-pop:close") && value == Value::Click {
        core.popover = None;
        return vec![Effect::View];
    }
    // A stopped board never shares again from a retry: only the take-down is sent again.
    let stopped = !core.sync.sessions.contains_key(&board) && keep::pending_off(core, &board).is_some();
    if id == "share:stop:retry" && value == Value::Click {
        if is_link_offline(core, &board) {
            return vec![Effect::View];
        }
        return if core.sync.sessions.contains_key(&board) {
            run_stop_sharing(core, &board)
        } else if keep::pending_off(core, &board).is_some() {
            core.setting_drafts.remove(STOP_ERR_KEY);
            sync::retry_take_down(core, &board)
        } else {
            core.setting_drafts.remove(STOP_ERR_KEY);
            vec![Effect::View]
        };
    }
    if (id == "share:take-down:retry" || (id == "share:try-again" && stopped)) && value == Value::Click {
        core.setting_drafts.remove(STOP_ERR_KEY);
        return sync::retry_take_down(core, &board);
    }
    if id == "share:ask-invite" && value == Value::Click {
        return access::ask_invite(core, &board).unwrap_or_else(|error| share_error(core, error));
    }
    if id == "share:invite-link:copy" && value == Value::Click {
        return match core.access.invite_links.get(&board).cloned() {
            Some(url) => {
                toasts::push_notice(core, tr("Link copied"), "");
                vec![Effect::Copy(url), Effect::View]
            }
            None => vec![],
        };
    }
    if id == "share:try-again" && value == Value::Click {
        return if core.access.pending.contains_key(&board) { retry_join(core, &board) } else { sync::retry_connect(core, &board) };
    }
    if id == "share:cancel-request" && value == Value::Click {
        clear_keep_prompts(core);
        let waiting = core.board_id.as_deref() == Some(board.as_str()) && core.waiting_for_access();
        core.access.notice.remove(&board);
        if waiting && !core.caps.library {
            let mut effects = sync::leave(core, &board);
            effects.extend(access::show_ended(core, &board, tr("Request cancelled").into_owned()));
            return effects;
        }
        core.dialog = None;
        core.access.share_board = None;
        let mut effects = sync::leave(core, &board);
        if waiting {
            crate::library::release_writer(core, &board);
            core.board = None;
            core.board_id = None;
            core.selection.clear();
            core.popover = None;
            effects.push(Effect::BoardChanged);
        }
        return effects;
    }
    if id == "share:copy" && value == Value::Click {
        let pick = selected_pick(core, &board);
        if matches!(pick, Pick::People) {
            return vec![];
        }
        return copy(core, &board, &pick);
    }
    let result = if id == "share:invite-email" {
        if let Value::Text(email) = value {
            core.access.invite_email = email.chars().take(254).collect();
            core.setting_drafts.remove(INVITE_ERR_KEY);
            core.setting_drafts.remove(INVITE_NOTE_KEY);
        }
        Ok(vec![Effect::View])
    } else if id == "share:invite-role" {
        if let Some(role) = parse_role(&value) {
            core.access.invite_role = Some(role);
        }
        Ok(vec![Effect::View])
    } else if id == "share:invite" && value == Value::Click {
        let email = core.access.invite_email.trim().to_owned();
        if email.is_empty() {
            return vec![];
        }
        let role = core.access.invite_role.unwrap_or(Role::Viewer);
        match access::invite(core, &board, &email, role) {
            Ok(mut fx) => {
                core.access.invite_email.clear();
                core.setting_drafts.remove(INVITE_ERR_KEY);
                let note = if is_link_offline(core, &board) {
                    "queued".to_owned()
                } else {
                    let name = access::display_name("", &email);
                    format!("invited:{name}")
                };
                core.setting_drafts.insert(INVITE_NOTE_KEY.into(), note);
                if !fx.contains(&Effect::View) { fx.push(Effect::View); }
                Ok(fx)
            }
            Err(error) => {
                core.setting_drafts.insert(INVITE_ERR_KEY.into(), error.to_string());
                core.setting_drafts.remove(INVITE_NOTE_KEY);
                Ok(vec![Effect::View])
            }
        }
    } else if id == "share:links:role" {
        if let Value::Text(role) = value && matches!(role.as_str(), "off" | "people" | "viewer" | "commenter" | "editor") {
            let cur_pick = selected_pick(core, &board);
            let cur_rank = pick_rank(&cur_pick);
            let new_pick = match role.as_str() {
                "commenter" => Pick::Role(Role::Commenter),
                "editor" => Pick::Role(Role::Editor),
                "viewer" => Pick::Role(Role::Viewer),
                _ => Pick::People,
            };
            let new_rank = pick_rank(&new_pick);
            let now = core.device.now_ms();
            let has_any_live = access::record(core, &board).is_some_and(|r| !live_role_links(&r, now).is_empty());
            let has_higher_live = access::record(core, &board)
                .is_some_and(|r| !higher_role_links(&r, &new_pick, now).is_empty());
            // A changed mind drops any pending LAN question or waiting copy.
            core.setting_drafts.remove(COPY_WAIT_KEY);
            core.popover = None;
            if matches!(new_pick, Pick::People) && (cur_rank > 0 && has_any_live) {
                core.setting_drafts.insert(CONFIRM_KEY.into(), CONFIRM_LINK_OFF.into());
            } else if new_rank > 0 && new_rank < cur_rank && has_higher_live {
                let slug = match new_pick {
                    Pick::Role(r) => slug_of(r),
                    _ => "view",
                };
                core.setting_drafts.insert(CONFIRM_KEY.into(), format!("{CONFIRM_PREFIX_LINK_DOWN}{slug}"));
            } else {
                let key_val = match new_pick {
                    Pick::Role(Role::Commenter) => "commenter",
                    Pick::Role(Role::Editor) => "editor",
                    Pick::Role(Role::Viewer) => "viewer",
                    _ => "off",
                };
                core.setting_drafts.insert(link_role_key(&board), key_val.into());
                core.setting_drafts.remove(COPY_DONE_KEY);
                core.setting_drafts.remove(LINK_NOTE_KEY);
            }
        }
        Ok(vec![Effect::View])
    } else if let Some(rest) = id.strip_prefix("share:rlink:") {
        handle_role_link(core, &board, rest, value)
    } else if let Some(link) = id.strip_prefix("share:link:") {
        if let Some(link) = link.strip_suffix(":revoke") && value == Value::Click {
            if access::record(core, &board).is_some_and(|r| r.body.links.iter().any(|l| l.id == link && !l.revoked)) {
                core.setting_drafts.insert(CONFIRM_KEY.into(), format!("{CONFIRM_PREFIX_LINK_ID_OFF}{link}"));
            }
            Ok(vec![Effect::View])
        } else if let Some(link) = link.strip_suffix(":expiry:clear") && value == Value::Click {
            if is_link_offline(core, &board) {
                Ok(vec![])
            } else {
                access::set_link_expiry(core, &board, link, access::LinkExpiry::Never)
            }
        } else if let Some(link) = link.strip_suffix(":password:clear") && value == Value::Click {
            if is_link_offline(core, &board) {
                Ok(vec![])
            } else {
                access::set_link_password(core, &board, link, None)
            }
        } else if let Some(link) = link.strip_suffix(":copy") && value == Value::Click {
            Ok(copy(core, &board, &Pick::Link(link.to_owned())))
        } else {
            Ok(vec![])
        }
    } else if id == "share:request-edit" && value == Value::Click {
        Ok(request_edit(core))
    } else if id == "share:password:input" {
        if let Value::Text(pw) = value {
            core.setting_drafts.insert(JOIN_PASSWORD_KEY.into(), pw.chars().take(128).collect());
        }
        Ok(vec![Effect::View])
    } else if id == "share:password:submit" && value == Value::Click {
        let pw = core.setting_drafts.remove(JOIN_PASSWORD_KEY).unwrap_or_default();
        let mut fx = access::submit_link_password(core, &board, &pw);
        fx.push(Effect::View);
        Ok(fx)
    } else if id == "share:activity:toggle" {
        if let Value::Bool(on) = value {
            if on { core.setting_drafts.insert(ACTIVITY_KEY.into(), "open".into()); } else { core.setting_drafts.remove(ACTIVITY_KEY); }
        }
        Ok(vec![Effect::View])
    } else if id == "share:domain:input" {
        if let Value::Text(domain) = value {
            core.setting_drafts.insert(DOMAIN_INPUT_KEY.into(), domain.chars().take(253).collect());
        }
        Ok(vec![Effect::View])
    } else if id == "share:domain:role" {
        if let Some(role) = parse_role(&value).filter(|r| matches!(r, Role::Viewer | Role::Commenter | Role::Editor)) {
            let slug = match role { Role::Commenter => "commenter", Role::Editor => "editor", _ => "viewer" };
            core.setting_drafts.insert(DOMAIN_ROLE_KEY.into(), slug.into());
        }
        Ok(vec![Effect::View])
    } else if id == "share:domain:add" && value == Value::Click {
        let domain = draft(core, DOMAIN_INPUT_KEY).to_owned();
        let role = match draft(core, DOMAIN_ROLE_KEY) { "commenter" => Role::Commenter, "editor" => Role::Editor, _ => Role::Viewer };
        let result = access::set_domain_role(core, &board, &domain, Some(role));
        if result.is_ok() { core.setting_drafts.remove(DOMAIN_INPUT_KEY); }
        result
    } else if id == "share:domain:quick:role" {
        match (parse_domain_role(&value), core.access.local_hd.clone()) {
            (Some(role), Some(hd)) => access::set_domain_role(core, &board, &hd, role),
            _ => Ok(vec![]),
        }
    } else if let Some(domain) = id.strip_prefix("share:domain:rule:").and_then(|d| d.strip_suffix(":role")) {
        match parse_domain_role(&value) {
            Some(role) => access::set_domain_role(core, &board, domain, role),
            None => Ok(vec![]),
        }
    } else if let Some(guest) = id.strip_prefix("share:guest:") {
        if let Some(node) = guest.strip_suffix(":role") {
            if value == Value::Text(EXPIRY_OPT.into()) {
                core.popover = Some(format!("share:guest:{node}:expiry-pop"));
                Ok(vec![Effect::View])
            } else if value == Value::Text(REMOVE_OPT.into()) {
                core.popover = None;
                core.setting_drafts.insert(CONFIRM_KEY.into(), format!("{CONFIRM_PREFIX_REMOVE_GUEST}{node}"));
                Ok(vec![Effect::View])
            } else if let Some(role) = parse_role(&value) {
                access::set_guest_role(core, &board, node, role)
            } else {
                Ok(vec![])
            }
        } else if let Some(node) = guest.strip_suffix(":expiry") && let Some(at) = expiry_from(&value, core.device.now_ms()) {
            access::set_guest_expiry(core, &board, node, at)
        } else if let Some(node) = guest.strip_suffix(":remove") && value == Value::Click {
            access::remove_guest(core, &board, node)
        } else {
            Ok(vec![])
        }
    } else if id == "share:transfer:email" {
        if let Value::Text(email) = value {
            core.access.transfer_email = email.chars().take(254).collect();
        }
        Ok(vec![Effect::View])
    } else if id == "share:transfer:start" && value == Value::Click {
        let email = core.access.transfer_email.clone();
        let result = access::transfer(core, &board, &email);
        if result.is_ok() { core.access.transfer_email.clear(); }
        result
    } else if id == "share:transfer:cancel" && value == Value::Click {
        access::cancel_transfer(core, &board)
    } else if id == "share:transfer:accept" && value == Value::Click {
        access::accept_transfer(core, &board)
    } else if id == "share:recovery:save" && value == Value::Click {
        access::create_recovery(core, &board)
    } else if let Some(member) = id.strip_prefix("share:member:") {
        if let Some(email) = member.strip_suffix(":role") {
            if value == Value::Text(EXPIRY_OPT.into()) {
                core.popover = Some(format!("share:member:{email}:expiry-pop"));
                Ok(vec![Effect::View])
            } else if value == Value::Text(REMOVE_OPT.into()) {
                core.popover = None;
                core.setting_drafts.insert(CONFIRM_KEY.into(), format!("{CONFIRM_PREFIX_REMOVE_MEMBER}{email}"));
                Ok(vec![Effect::View])
            } else if let Some(role) = parse_role(&value) {
                access::set_role(core, &board, email, role)
            } else {
                Ok(vec![])
            }
        } else if let Some(email) = member.strip_suffix(":expiry") && let Some(at) = expiry_from(&value, core.device.now_ms()) {
            access::set_member_expiry(core, &board, email, at)
        } else if let Some(email) = member.strip_suffix(":remove") && value == Value::Click {
            access::remove(core, &board, email)
        } else {
            Ok(vec![])
        }
    } else if let Some(request) = id.strip_prefix("share:request:") {
        if let Some(node) = request.strip_suffix(":role") && let Some(role) = parse_role(&value) {
            core.access.request_roles.insert(access::role_key(&board, node), role);
            Ok(vec![Effect::View])
        } else if let Some(node) = request.strip_suffix(":approve") && value == Value::Click {
            let role = request_role(core, &board, node);
            access::approve(core, &board, node, role)
        } else if let Some(node) = request.strip_suffix(":approve:editor") && value == Value::Click {
            access::approve(core, &board, node, Role::Editor)
        } else if let Some(node) = request.strip_suffix(":approve:viewer") && value == Value::Click {
            access::approve(core, &board, node, Role::Viewer)
        } else if let Some(node) = request.strip_suffix(":deny") && value == Value::Click {
            access::deny(core, &board, node)
        } else {
            Ok(vec![])
        }
    } else {
        Ok(vec![])
    };
    result.unwrap_or_else(|error| share_error(core, error))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::access::tests::{core as access_core, shared};
    use crate::access::{Pending, Request};
    use crate::doc::Board;

    fn shown(tree: &Node, id: &str) -> String {
        match &tree.find(id).unwrap_or_else(|| panic!("missing {id}")).widget {
            Widget::Text { text, .. } => text.clone(),
            Widget::Badge { label, .. } | Widget::ActionButton { label, .. } => label.clone(),
            other => panic!("{id} shows no text: {other:?}"),
        }
    }

    /// The status line: its text, tone and button id.
    fn status_line(core: &Core) -> (String, BadgeTone, Option<String>) {
        let tree = build(core).unwrap();
        let row = tree.find("share:status-row").expect("a status line");
        let badge = row.find("share:status").expect("a status badge");
        let Widget::Badge { label, tone, .. } = &badge.widget else { panic!("no status") };
        let button = row.children.iter().find(|n| matches!(n.widget, Widget::ActionButton { .. })).map(|n| n.id.clone());
        (label.clone(), *tone, button)
    }

    #[test]
    fn expiry_select_uses_nearest_remaining_preset() {
        for (days, expected) in [(0, "1d"), (4, "1d"), (5, "7d"), (18, "7d"), (19, "30d")] {
            let node = expiry_select("expiry", 0, Some(days * DAY_MS), "Never", "never");
            assert!(matches!(node.widget, Widget::Select { value, .. } if value == expected));
        }
    }

    #[test]
    fn guest_link_shows_approval_only_after_the_owner_requests_it() {
        let board = "board-1";
        for approval in [false, true] {
            let mut owner = access_core(7);
            shared(&mut owner, "peer-a", Role::Viewer);
            let link = access::create_link(&mut owner, board, Role::Editor, approval).unwrap()
                .into_iter().find_map(|effect| match effect {
                    Effect::Copy(link) => Some(link),
                    _ => None,
                }).unwrap();
            let mut guest = access_core(8);
            sync::open_link(&mut guest, &link);
            let owner_node = owner.device.node_id();
            let mut request = access::peer_seen(&mut guest, board, &owner_node);
            let Some(Effect::Net(crate::net::Out::Access { bytes, .. })) = request.pop() else {
                panic!("the guest should send a join request when it reaches the owner");
            };
            let connecting = build(&guest).unwrap();
            assert!(matches!(
                &connecting.find("share:waiting").unwrap().widget,
                Widget::Text { text, .. } if text == "Opening board…"
            ));
            assert_eq!(shown(&connecting, "share:waiting-detail"), "Getting board…");

            let guest_node = guest.device.node_id();
            let reply = access::on_message(&mut owner, board, &guest_node, &bytes).unwrap();
            for effect in reply {
                if let Effect::Net(crate::net::Out::Access { node, bytes, .. }) = effect
                    && node == guest_node
                {
                    access::on_message(&mut guest, board, &owner_node, &bytes).unwrap();
                }
            }
            if approval {
                let waiting = build(&guest).unwrap();
                assert!(matches!(
                    &waiting.find("share:waiting").unwrap().widget,
                    Widget::Text { text, .. } if text == "Waiting for approval"
                ));
            } else {
                assert!(access::has_device_access(&guest, board));
                assert!(!guest.access.pending.contains_key(board));
            }
        }
    }

    #[test]
    fn guest_link_waits_for_approval_after_an_older_owner_stays_silent() {
        let board = "board-1";
        let mut owner = access_core(7);
        shared(&mut owner, "peer-a", Role::Viewer);
        let link = access::create_link(&mut owner, board, Role::Editor, true).unwrap()
            .into_iter().find_map(|e| if let Effect::Copy(url) = e { Some(url) } else { None }).unwrap();
        let (mut guest, clock) = access::tests::core_with_clock(8);
        sync::open_link(&mut guest, &link);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        let Some(Effect::Net(crate::net::Out::Access { bytes, .. })) =
            access::peer_seen(&mut guest, board, &owner_node).pop()
        else { panic!("expected the guest join request") };
        // Reproduce the older owner handling the join without the approval capability.
        let mut request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(request["linkJoin"].as_object_mut().unwrap().remove("approval_status").is_some());
        let effects = access::on_message(&mut owner, board, &guest_node, &serde_json::to_vec(&request).unwrap()).unwrap();
        assert!(owner.access.requests[board].contains_key(&guest_node));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Access { .. }))));

        clock.set(clock.get() + 1_999);
        assert!(matches!(&build(&guest).unwrap().find("share:waiting").unwrap().widget,
            Widget::Text { text, .. } if text == "Opening board…"));
        clock.set(clock.get() + 1);
        assert!(matches!(&build(&guest).unwrap().find("share:waiting").unwrap().widget,
            Widget::Text { text, .. } if text == "Waiting for approval"));
    }

    #[test]
    fn share_signed_out_owner_and_guest_waiting_match_demos() {
        // 31: Signed out
        let mut core = access_core(7);
        core.auth.user = None;
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("9682 Art direction", vec![], 1).unwrap());
        core.dialog = Some(Panel::Share);
        let signed_out = build(&core).unwrap();
        assert!(matches!(&signed_out.widget, Widget::Dialog { title } if title == "Share board"));
        assert!(matches!(
            &signed_out.find("share:sign-in").unwrap().widget,
            Widget::ActionButton { label, icon, kind: ButtonKind::Gold, .. }
                if label == "Sign in with Google" && icon.as_deref() == Some("sign-in.svg")
        ));
        assert_eq!(shown(&signed_out, "share:identity"), "Sign in to share");
        assert_eq!(shown(&signed_out, "share:identity-help"), "", "the line keeps its place");

        // 32: Owner
        core.auth.user = Some(auth::User {
            name: "Owner".into(), email: "owner@example.com".into(), ..Default::default()
        });
        shared(&mut core, "peer-a", Role::Viewer);
        core.sync.sessions.insert("board-1".into(), sync::Session::default());
        core.access.requests.entry("board-1".into()).or_default().insert(
            "req-1".into(),
            Request {
                node: "req-1".into(), link: None, verified: true,
                user: auth::User {
                    name: "Kien Pham".into(), email: "kien.pham@example.com".into(), ..Default::default()
                },
            },
        );
        let owner_tree = build(&core).unwrap();
        assert!(matches!(
            &owner_tree.find("share:copy").unwrap().widget,
            Widget::ActionButton { label, icon, kind: ButtonKind::Surface, disabled: true, .. }
                if label == "Copy link" && icon.as_deref() == Some("duplicate.svg")
        ));
        assert!(matches!(
            &owner_tree.find("share:member:peer@example.com:role").unwrap().widget,
            Widget::Select { value, options, .. }
                if value == "viewer"
                    && options[0].label == "Can view"
                    && options[1].label == "Can comment"
                    && options[2].label == "Can edit"
                    && options.iter().any(|o| o.value == EXPIRY_OPT)
                    && options.iter().any(|o| o.value == REMOVE_OPT)
        ));
        // Advanced holds Stop sharing (closed by default).
        assert!(owner_tree.find("share:stop").is_none());
        handle(&mut core, "share:advanced:toggle", Value::Click);
        assert!(build(&core).unwrap().find("share:stop").is_some());

        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        let copied = handle(&mut core, "share:copy", Value::Click);
        assert!(copied.iter().any(|e| matches!(e, Effect::Copy(_))));
        assert_eq!(core.sync.toasts.items.len(), 1);
        assert_eq!(core.sync.toasts.items[0].title, "Link copied");

        // 33: Guest waiting
        let mut guest = access_core(8);
        guest.board_id = Some("board-2".into());
        guest.access.pending.insert("board-2".into(), Pending {
            owner: core.device.node_id(), since: guest.device.now_ms(), asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
        });
        guest.dialog = Some(Panel::Share);
        let waiting_tree = build(&guest).unwrap();
        assert!(matches!(&waiting_tree.widget, Widget::Dialog { title } if title == "Joining shared board"));
        assert!(matches!(
            &waiting_tree.find("share:waiting").unwrap().widget,
            Widget::Text { text, .. } if text == "Waiting for approval"
        ));
        assert!(waiting_tree.find("share:cancel-request").is_some());
        assert!(waiting_tree.find("share:keep-waiting").is_some());

        handle(&mut guest, "share:keep-waiting", Value::Click);
        assert!(guest.dialog.is_none());
        assert!(guest.access.pending.contains_key("board-2"));
    }

    #[test]
    fn guest_link_fixture_shows_approval_and_link_controls() {
        let mut core = access_core(7);
        let _ = crate::fixtures::open_board(&mut core);
        core.dialog = Some(Panel::Share);
        crate::fixtures::share_guest_link(&mut core);
        let board = core.board_id().unwrap();
        let record = access::record(&core, board).unwrap();
        assert_eq!(record.body.members.len(), 1);
        assert_eq!(record.body.links.len(), 1);
        assert!(record.body.links[0].approval);
        let tree = build(&core).unwrap();
        for id in ["share:request:guest-node:name", "share:request:guest-node:email", "share:request:guest-node:deny", "share:request:guest-node:approve", "share:copy"] {
            assert!(tree.find(id).is_some(), "missing {id}");
        }
        assert!(tree.find("share:links:menu").is_none(), "no v2 link expiry/password popover");
        handle(&mut core, "share:advanced:toggle", Value::Click);
        let tree = build(&core).unwrap();
        assert!(tree.find("share:rlink:view:approval").is_some(), "missing ask-me-first approval toggle");
        assert!(tree.find("share:stop").is_some(), "missing stop sharing under Advanced");
        assert!(tree.find("share:rlink:edit:revoke").is_none(), "no Edit link exists yet");
        assert!(core.popover.is_none());
    }

    #[test]
    fn share_owner_fixture_reflects_viewer_role_and_two_connected_peers() {
        let mut core = access_core(7);
        internet(&mut core, false);
        let _ = crate::fixtures::open_board(&mut core);
        core.dialog = Some(Panel::Share);
        crate::fixtures::share_owner(&mut core);
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("share:status").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Warn, dot: true, .. }
                if label == "Only on this device"
        ));
        assert!(matches!(
            &tree.find("share:member:ana@example.com:role").unwrap().widget,
            Widget::Select { value, .. } if value == "editor"
        ));
        assert!(matches!(
            &tree.find("share:member:minh@example.com:role").unwrap().widget,
            Widget::Select { value, .. } if value == "editor"
        ));
        assert!(matches!(
            &tree.find("share:member:linh@example.com:role").unwrap().widget,
            Widget::Select { value, .. } if value == "viewer"
        ));
        assert!(matches!(
            tree.find("share:member:ana@example.com:avatar").unwrap().widget,
            Widget::Avatar { online: Some(true), .. }
        ));
        assert!(matches!(
            tree.find("share:member:linh@example.com:avatar").unwrap().widget,
            Widget::Avatar { online: Some(false), .. }
        ));

        let board = core.board_id.clone().unwrap();
        let record = access::record(&core, &board).unwrap();
        let ana = record.body.members.iter().find(|m| m.email == "ana@example.com").unwrap().nodes[0].clone();
        for path in [crate::net::PeerPath::Relay, crate::net::PeerPath::WebRtc] {
            sync::on_net(&mut core, crate::net::In::PeerPath { board: board.clone(), node: ana.clone(), path });
            assert_eq!(core.sync.sessions[&board].peer_paths[&ana], path);
            assert!(build(&core).unwrap().find("share:member:ana@example.com:path").is_none());
        }
    }

    #[test]
    fn guest_waiting_hides_board_until_approved_and_returns_home_if_declined() {
        let mut owner = access_core(7);
        let mut guest = access_core(8);
        let owner_node = owner.device.node_id();
        let guest_node = guest.device.node_id();
        shared(&mut owner, "existing-peer", Role::Viewer);

        let mut rect = crate::tool::place(crate::tool::Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        rect.id = "r1".into();
        guest.board_id = Some("board-1".into());
        guest.board = Some(Board::from_items("Secret board", vec![rect], 1).unwrap());
        guest.selection = vec!["r1".into()];
        guest.dialog = Some(Panel::Share);
        guest.access.pending.insert("board-1".into(), Pending {
            owner: owner_node.clone(), since: guest.device.now_ms(), asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
        });
        guest.sync.sessions.insert("board-1".into(), sync::Session::default());

        assert!(guest.waiting_for_access());
        assert!(!guest.board_visible());
        for hidden in [Panel::Dock, Panel::Pages, Panel::Camera, Panel::Selection, Panel::Layers, Panel::Empty] {
            assert!(guest.panel(hidden).is_none(), "{hidden:?} must stay hidden while waiting");
        }
        let top = guest.panel(Panel::TopBar).unwrap();
        assert!(top.find("topbar:waiting-home").is_some());
        assert!(top.find("topbar:self-avatar").is_some());
        assert!(top.find("topbar:title").is_none());
        assert!(top.find("topbar:share").is_none());
        assert!(guest.panel(Panel::Share).unwrap().find("share:wait-card").is_some());

        // Board is not hit-testable while waiting.
        let down = crate::gesture::Pointer {
            at: [100., 100.], button: crate::gesture::Button::Left,
            shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None,
                                                                          pressure: None,
        };
        let state = guest.ui_state(false, false);
        assert!(guest.dispatch(crate::Event::PointerDown(down), &state).is_empty());

        // Approval reveals the board and closes the waiting dialog.
        let tok = crate::access::tests::token(&owner, &guest_node);
        let req_bytes = serde_json::to_vec(&serde_json::json!({ "request": { "token": tok } })).unwrap();
        access::on_message(&mut owner, "board-1", &guest_node, &req_bytes).unwrap();
        let approve_effects = access::approve(&mut owner, "board-1", &guest_node, Role::Editor).unwrap();
        let rec_bytes = approve_effects.iter().find_map(|e| match e {
            Effect::Net(crate::net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).unwrap();
        let guest_effects = access::on_message(&mut guest, "board-1", &owner_node, &rec_bytes).unwrap();
        assert!(guest_effects.contains(&Effect::BoardChanged));
        assert!(!guest.waiting_for_access());
        assert!(guest.board_visible());
        assert!(guest.dialog.is_none());
        assert!(guest.panel(Panel::Dock).is_some());
        assert!(guest.panel(Panel::TopBar).unwrap().find("topbar:title").is_some());

        // Decline returns a waiting guest home.
        let mut declined = access_core(9);
        declined.board_id = Some("board-1".into());
        declined.board = Some(Board::from_items("Secret board", vec![], 1).unwrap());
        declined.dialog = Some(Panel::Share);
        declined.access.pending.insert("board-1".into(), Pending {
            owner: owner_node.clone(), since: declined.device.now_ms(), asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
        });
        declined.sync.sessions.insert("board-1".into(), sync::Session::default());
        let deny_bytes = serde_json::to_vec(&serde_json::json!({
            "denied": { "reason": "Request declined" }
        })).unwrap();
        let deny_effects = access::on_message(&mut declined, "board-1", &owner_node, &deny_bytes).unwrap();
        assert!(deny_effects.contains(&Effect::BoardChanged));
        assert!(declined.board().is_none());
        assert!(declined.board_id().is_none());
        assert!(!declined.waiting_for_access());
        // The card says what happened until it is closed.
        let card = build(&declined).unwrap();
        assert_eq!(shown(&card, "share:waiting"), "Request declined");
        handle(&mut declined, "share:done", Value::Click);
        assert!(declined.dialog.is_none());
        assert!(declined.access.notice.is_empty());
    }

    #[test]
    fn live_invite_input_enables_add_and_unconfigured_or_sign_out_updates_share() {
        for id in ["share:invite-email", "share:password:input", "share:domain:input", "share:rlink:view:password", "share:rlink:comment:password", "share:rlink:edit:password", "share:transfer:email"] {
            assert!(crate::ui::field_is_live(id), "{id}");
        }
        let mut core = access_core(7);
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("9682 Art direction", vec![], 1).unwrap());
        shared(&mut core, "peer-a", Role::Editor);
        core.sync.sessions.insert("board-1".into(), sync::Session::default());
        core.dialog = Some(Panel::Share);

        // Typing into invite email immediately enables the Add button.
        let before = build(&core).unwrap();
        assert!(matches!(
            before.find("share:invite").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        handle(&mut core, "share:invite-email", Value::Text("tuan@example.com".into()));
        let after = build(&core).unwrap();
        assert!(matches!(
            after.find("share:invite").unwrap().widget,
            Widget::ActionButton { disabled: false, .. }
        ));

        // Sign out via Settings -> Profile clears tokens, active sessions, and returns Share to signed-out.
        core.dialog = Some(Panel::Settings);
        let fx = crate::panels::settings::handle(&mut core, "settings:sign-out", Value::Click);
        assert!(fx.contains(&Effect::Auth(auth::Out::SignOut)));
        assert!(fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Leave { board }) if board == "board-1")));
        assert!(core.auth.user.is_none());
        assert!(core.access.token.is_none());
        assert!(core.sync.sessions.is_empty());

        core.dialog = Some(Panel::Share);
        let signed_out = build(&core).unwrap();
        assert!(signed_out.find("share:sign-in").is_some());

        // Signing in from Share on a board with a device id requests a device-bound token directly.
        let sign_in_fx = handle(&mut core, "share:sign-in", Value::Click);
        assert!(sign_in_fx.iter().any(|e| matches!(e, Effect::Auth(auth::Out::Token { .. }))));
        core.auth.busy = false;

        // Unconfigured OAuth disables sign-in buttons and surfaces the friendly message.
        auth::on_auth(&mut core, auth::In::Status { user: None, client_id: String::new() });
        assert_eq!(core.auth.configured, Some(false));
        let uncfg = build(&core).unwrap();
        assert!(matches!(
            uncfg.find("share:sign-in").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        assert!(matches!(
            &uncfg.find("share:identity-help").unwrap().widget,
            Widget::Text { text, .. } if text == "Sign-in unavailable"
        ));
    }

    #[test]
    fn background_access_alert_review_targets_requesting_board() {
        let mut owner = access_core(7);
        access::tests::shared_by_me(&mut owner, "peer-a", Role::Editor);
        // Active board is board-2, while board-1 (shared in background) has a join request.
        owner.board_id = Some("board-2".into());
        owner.board = Some(Board::from_items("Active Board", vec![], 1).unwrap());
        owner.access.requests.entry("board-1".into()).or_default().insert(
            "guest-node".into(),
            Request {
                node: "guest-node".into(), link: None, verified: true,
                user: auth::User {
                    name: "Kien Pham".into(), email: "kien.pham@example.com".into(), ..Default::default()
                },
            },
        );

        let toast_tree = crate::panels::toasts::build(&owner).unwrap();
        assert!(toast_tree.find("toasts:access-request:review").is_some());

        // Clicking Review targets board-1 (not board-2) and lets the owner approve it.
        crate::panels::toasts::handle(&mut owner, "toasts:access-request:review", Value::Click);
        assert_eq!(owner.dialog, Some(Panel::Share));
        assert_eq!(owner.access.share_board.as_deref(), Some("board-1"));
        let share_tree = build(&owner).unwrap();
        assert!(share_tree.find("share:request:guest-node:approve").is_some());

        let fx = handle(&mut owner, "share:request:guest-node:approve", Value::Click);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(owner.access.requests.get("board-1").is_none_or(|r| r.is_empty()));
        assert!(access::record(&owner, "board-1").unwrap().body.members.iter().any(|m| m.email == "kien.pham@example.com"));

        handle(&mut owner, "share:done", Value::Click);
        assert!(owner.access.share_board.is_none());
    }


    // ---------- LAN-only invite links ----------

    use crate::access::tests::relay_test_ticket as relay_ticket;

    fn copy_fx(fx: &[Effect]) -> Option<&String> {
        fx.iter().find_map(|e| if let Effect::Copy(url) = e { Some(url) } else { None })
    }

    #[test]
    fn local_links_copy_without_a_prompt_and_online_links_wait_until_ready() {
        let mut core = keep_owner();
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        internet(&mut core, false);
        let fx = handle(&mut core, "share:copy", Value::Click);
        assert!(copy_fx(&fx).is_some());
        assert!(build(&core).unwrap().find("share:lan-confirm").is_none());
        assert_eq!(core.sync.toasts.items.last().unwrap().body, "Only people on your network can open it.");
        core.sync.ticket.clear();
        internet(&mut core, true);
        let fx = handle(&mut core, "share:copy", Value::Click);
        assert!(copy_fx(&fx).is_none());
        let tree = build(&core).unwrap();
        assert!(tree.find("share:lan-confirm").is_none());
        assert!(matches!(&tree.find("share:copy").unwrap().widget,
            Widget::ActionButton { label, disabled: true, .. } if label == "Getting link…"));
        assert_eq!(status_line(&core), ("Connecting…".into(), BadgeTone::Neutral, None));
        let fx = started(&mut core);
        let url = copy_fx(&fx).expect("the waiting copy finished");
        assert!(url.contains(&relay_ticket(&core.device.node_id(), RELAY)));
        assert!(!core.setting_drafts.contains_key(COPY_WAIT_KEY));
        assert!(copy_fx(&started(&mut core)).is_none(), "one click copies once");
    }

    #[test]
    fn a_waiting_copy_is_dropped_when_it_is_no_longer_wanted() {
        let waiting = || {
            let (mut core, clock) = keep_owner_with_clock();
            handle(&mut core, "share:links:role", Value::Text("viewer".into()));
            core.sync.ticket.clear();
            assert!(copy_fx(&handle(&mut core, "share:copy", Value::Click)).is_none());
            assert!(core.setting_drafts.contains_key(COPY_WAIT_KEY));
            (core, clock)
        };
        // The dialog closed.
        let (mut core, _) = waiting();
        handle(&mut core, "share:done", Value::Click);
        assert!(copy_fx(&started(&mut core)).is_none());
        // The dialog moved to another board.
        let (mut core, _) = waiting();
        core.access.share_board = Some("board-other".into());
        assert!(copy_fx(&started(&mut core)).is_none());
        // Too late: the clipboard must not change behind the user's back.
        let (mut core, clock) = waiting();
        clock.set(clock.get() + COPY_WAIT_MS);
        assert_eq!(tick(&mut core), vec![Effect::View]);
        assert!(copy_fx(&started(&mut core)).is_none());
        // The connection failed.
        let (mut core, _) = waiting();
        sync::on_net(&mut core, crate::net::In::BoardError { board: KB.into(), message: "relay down".into() });
        assert!(!core.setting_drafts.contains_key(COPY_WAIT_KEY));
    }

    #[test]
    fn guest_opening_a_relayless_link_is_told_it_is_local_once_the_owner_is_unreachable() {
        let owner = access_core(7).device.node_id();
        // An IP-only ticket (what a desktop LAN invite carries) and a relay ticket.
        let ip_only = format!("{owner}010100c0a80105c03e");
        let mut shown_for = Vec::new();
        for ticket in [ip_only, relay_ticket(&owner, RELAY)] {
            let (mut guest, clock) = access::tests::core_with_clock(8);
            let fx = sync::open_link(&mut guest, &sync::make_grant_link("board-2", &ticket, "lnk1", "sec1"));
            assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
            guest.board_id = Some("board-2".into());
            guest.dialog = Some(Panel::Share);
            assert_eq!(shown(&build(&guest).unwrap(), "share:waiting"), "Opening board…");
            clock.set(clock.get() + 6_000);
            let early = shown(&build(&guest).unwrap(), "share:waiting");
            assert_eq!(early == "Opening board…", sync::peer_ticket_relay(&ticket).is_some(), "{early}");
            clock.set(clock.get() + 10 * 60_000);
            let tree = build(&guest).unwrap();
            shown_for.push((shown(&tree, "share:waiting"), tree.find("share:waiting-detail").map(|_| shown(&tree, "share:waiting-detail")).unwrap_or_default(), tree.find("share:try-again").is_some()));
        }
        assert_eq!(shown_for, vec![
            ("Can't reach the owner".to_owned(), "This link only works on their network.".to_owned(), true),
            ("Owner offline".to_owned(), "Keep MiRef open or try later.".to_owned(), true),
        ]);
    }

    #[test]
    fn a_browser_lists_what_is_shared_with_it_and_opens_a_board_in_its_own_tab() {
        let (owner, mut guest) = joined_guest(Role::Viewer);
        guest.caps = crate::caps::Capabilities::web_editor();
        (guest.board, guest.board_id) = (None, None);
        guest.show_shared_boards();
        let tree = build(&guest).unwrap();
        let open = tree.find("library:shared:open:board-1").expect("the board shared with this browser");
        assert!(matches!(&open.widget, Widget::ActionButton { label, .. } if label == "Open"));
        assert!(tree.find("library:shared:by-me").is_none());
        let fx = handle(&mut guest, "library:shared:open:board-1", Value::Click);
        let url = fx.iter().find_map(|e| match e { Effect::OpenUrl(url) => Some(url.clone()), _ => None }).expect("a new tab");
        assert!(url.contains("/b/board-1?web#t="), "{url}");
        assert_eq!(sync::parse_link(&url).unwrap().0, "board-1");
        assert!(build(&guest).unwrap().find("share:foot").is_some(), "the list stays");
        // Opening a link in this page replaces the list.
        sync::open_link(&mut guest, &sync::make_link("board-9", Some(&owner.device.node_id())));
        assert!(!guest.access.web_list);
        for (href, list) in [("https://miref.e18.us/b/", true), ("https://miref.e18.us/b", true), ("https://miref.e18.us/b/?web#x", true),
            ("https://miref.e18.us/b/board-1#t=1", false), ("https://miref.e18.us/", false)] {
            assert_eq!(sync::is_boards_page(href), list, "{href}");
        }
    }

    #[test]
    fn share_in_your_boards_works_without_opening_the_board() {
        for online in [true, false] {
            let mut core = keep_owner();
            started(&mut core);
            access::create_link(&mut core, KB, Role::Viewer, false).unwrap();
            let link = access::record(&core, KB).unwrap().body.links[0].id.clone();
            if online {
                kept(&mut core);
                assert!(keep::is_kept(&core, KB));
            }
            crate::library::persist_snapshot(&core, KB, "Kept", &core.board.as_ref().unwrap().snapshot().unwrap()).unwrap();
            // Closed: only Your boards is showing.
            core.sync.sessions.remove(KB);
            let mut config = sync::config(&core, KB);
            config.lan = true;
            sync::set_config(&core, KB, &config).unwrap();
            (core.board, core.board_id, core.dialog) = (None, None, Some(Panel::Share));
            core.access.share_board = Some(KB.into());
            assert_eq!(status_line(&core).0, if online { "Saved online" } else { "Board closed" });
            handle(&mut core, "share:links:role", Value::Text("viewer".into()));
            let fx = handle(&mut core, "share:copy", Value::Click);
            if online {
                let url = copy_fx(&fx).expect("the online copy answers this link");
                assert!(url.contains(&format!("l={link}")) && url.contains("k="), "{url}");
                assert_eq!(core.dialog, Some(Panel::Share));
            } else {
                assert!(copy_fx(&fx).is_none());
                assert!(fx.iter().any(|e| matches!(e, Effect::OpenIntent(_))), "a link nobody answers is not copied: {fx:?}");
            }
        }
    }

    #[test]
    fn the_join_card_keeps_the_same_lines_in_every_state() {
        let owner = access_core(7).device.node_id();
        let lines = |core: &Core| {
            let tree = build(core).unwrap();
            let card = tree.children[0].clone();
            assert!(matches!(card.id.as_str(), "share:wait-card" | "share:signin-card"), "{}", card.id);
            card.children.iter().filter(|n| !matches!(n.id.as_str(), "share:password:input" | "share:progress")).map(|n| match &n.widget {
                Widget::BoardMark { .. } => "mark",
                Widget::Text { .. } => "text",
                Widget::Row { .. } => "actions",
                other => panic!("{other:?}"),
            }).collect::<Vec<_>>()
        };
        let mark = |core: &Core| match build(core).unwrap().find("share:mark").unwrap().widget { Widget::BoardMark { state } => state, _ => unreachable!() };
        let (mut guest, clock) = access::tests::core_with_clock(8);
        sync::open_link(&mut guest, &sync::make_grant_link("board-2", &relay_ticket(&owner, RELAY), "lnk1", "sec1"));
        guest.dialog = Some(Panel::Share);
        let mut seen = vec![(lines(&guest), mark(&guest))];
        clock.set(clock.get() + 10 * 60_000);
        seen.push((lines(&guest), mark(&guest)));
        guest.access.password_required.insert("board-2".into(), "lnk1".into());
        seen.push((lines(&guest), mark(&guest)));
        guest.access.password_error.insert("board-2".into(), "Wrong password. Try again.".into());
        assert_eq!(shown(&build(&guest).unwrap(), "share:password:error"), "Wrong password. Try again.");
        seen.push((lines(&guest), mark(&guest)));
        guest.access.password_required.clear();
        guest.access.notice.insert("board-2".into(), "Request declined".into());
        seen.push((lines(&guest), mark(&guest)));
        assert_eq!(seen.iter().map(|(_, m)| *m).collect::<Vec<_>>(),
            [BoardMark::Opening, BoardMark::Waiting, BoardMark::Locked, BoardMark::Locked, BoardMark::Ended]);
        assert!(seen.iter().all(|(l, _)| *l == ["mark", "text", "text", "actions"]), "{seen:?}");
    }

    #[test]
    fn try_again_dials_the_owner_again_and_goes_back_to_opening() {
        let owner = access_core(7).device.node_id();
        let (mut guest, clock) = access::tests::core_with_clock(8);
        sync::open_link(&mut guest, &sync::make_grant_link("board-2", &relay_ticket(&owner, RELAY), "lnk1", "sec1"));
        guest.board_id = Some("board-2".into());
        guest.dialog = Some(Panel::Share);
        clock.set(clock.get() + 10 * 60_000);
        let fx = handle(&mut guest, "share:try-again", Value::Click);
        assert!(fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Join { board, .. }) if board == "board-2")), "{fx:?}");
        assert_eq!(shown(&build(&guest).unwrap(), "share:waiting"), "Opening board…");
        assert!(guest.access.pending["board-2"].grant.is_some(), "the retry still uses the link");
    }

    #[test]
    fn a_failed_connection_offers_try_again_and_never_copies_a_link_that_cannot_work() {
        let mut core = ready_owner();
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        assert!(copy_fx(&handle(&mut core, "share:copy", Value::Click)).is_some());
        // Relay error: the ticket is gone.
        core.sync.tickets.clear();
        core.sync.ticket.clear();
        core.sync.board_errors.insert(KB.into(), "relay timed out".into());
        assert_eq!(status_line(&core), (
            "Can't connect".into(),
            BadgeTone::Danger, Some("share:try-again".into()),
        ));
        for button in ["share:copy", "share:rlink:view:copy"] {
            core.sync.board_errors.insert(KB.into(), "relay timed out".into());
            assert!(copy_fx(&handle(&mut core, button, Value::Click)).is_none(), "{button}");
        }
        core.setting_drafts.remove(COPY_WAIT_KEY);
        core.sync.board_errors.insert(KB.into(), "relay timed out".into());
        let fx = handle(&mut core, "share:try-again", Value::Click);
        assert!(fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Start { relay_url: Some(_), .. }))), "{fx:?}");
        started(&mut core);
        assert_ne!(status_line(&core).1, BadgeTone::Danger);
        // Sharing stopped: Copy starts it again and waits for the link.
        core.sync.tickets.clear();
        core.sync.ticket.clear();
        core.sync.sessions.clear();
        assert_eq!(status_line(&core), ("Sharing stopped".into(), BadgeTone::Neutral, Some("share:start".into())));
        let fx = handle(&mut core, "share:copy", Value::Click);
        assert!(copy_fx(&fx).is_none() && core.sync.sessions.contains_key(KB));
        assert!(copy_fx(&started(&mut core)).is_some());
    }

    #[test]
    fn the_first_copy_on_a_new_board_starts_sharing_and_copies() {
        let mut core = access_core(7);
        core.board_id = Some("board-new".into());
        core.board = Some(Board::from_items("New", vec![], 1).unwrap());
        core.access.token = Some(access::tests::token(&access_core(7), &core.device.node_id()));
        internet(&mut core, true);
        core.dialog = Some(Panel::Share);
        assert_eq!(status_line(&core).0, "Ready to share");
        assert!(build(&core).unwrap().find("share:people:empty").is_some());
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        assert!(copy_fx(&handle(&mut core, "share:copy", Value::Click)).is_none());
        let node = core.device.node_id();
        let ticket = relay_ticket(&node, RELAY);
        let fx = sync::on_net(&mut core, crate::net::In::Started { board: "board-new".into(), node, ticket });
        assert!(copy_fx(&fx).is_some(), "{fx:?}");
        assert_eq!(core.sync.toasts.items.last().unwrap().body, "");
    }

    #[test]
    fn local_only_sharing_has_no_transport_settings_or_firewall_details() {
        let mut core = keep_owner();
        internet(&mut core, false);
        core.sync.firewall_blocked = true;
        core.platform = crate::Platform::Windows;
        assert_eq!(status_line(&core), ("Only on this device".into(), BadgeTone::Warn, Some("share:status:go-online".into())));
        let tree = build(&core).unwrap();
        assert!(tree.find("share:firewall-hint").is_none());
        assert!(tree.find("share:status:sub").is_none());
        // One click and the links of this device work everywhere.
        handle(&mut core, "share:status:go-online", Value::Click);
        assert!(sync::internet_mode(&core));
        assert_ne!(status_line(&core).0, "Only on this device");
    }

    #[test]
    fn an_opening_board_says_what_it_waits_for() {
        let owner = access_core(7).device.node_id();
        let (mut guest, clock) = access::tests::core_with_clock(8);
        sync::open_link(&mut guest, &sync::make_grant_link("board-2", &relay_ticket(&owner, RELAY), "lnk1", "sec1"));
        guest.board_id = Some("board-2".into());
        guest.dialog = Some(Panel::Share);
        let line = |core: &Core| shown(&build(core).unwrap(), "share:waiting-detail");
        assert_eq!(line(&guest), "Connecting…");
        assert!(matches!(build(&guest).unwrap().find("share:progress").unwrap().widget, Widget::Progress { percent: None }));
        clock.set(clock.get() + LOOKING_MS);
        assert_eq!(line(&guest), "Waiting for the owner's device…");
        guest.access.pending.get_mut("board-2").unwrap().asked_at = Some(clock.get());
        assert_eq!(line(&guest), "Getting board…");
        assert_eq!(shown(&build(&guest).unwrap(), "share:waiting"), "Opening board…");
    }

    #[test]
    fn the_status_line_counts_images_this_device_still_gets() {
        let mut core = ready_owner();
        let session = core.sync.sessions.get_mut(KB).unwrap();
        session.have.extend(["a".into(), "b".into()]);
        session.want.insert("c".into());
        assert_eq!(status_line(&core), ("Getting images…".into(), BadgeTone::Gold, None));
        assert_eq!(shown(&build(&core).unwrap(), "share:status:sub"), "2/3");
    }

    #[test]
    fn a_failed_relay_keeps_the_hosted_board_on_the_local_network() {
        let mut core = keep_owner();
        core.board = Some(Board::from_items("Kept", vec![], 1).unwrap());
        core.sync.started_relays.insert(KB.into(), sync::effective_relay(&core, Some(KB)));
        let fx = sync::on_net(&mut core, crate::net::In::BoardError { board: KB.into(), message: "relay down".into() });
        assert!(core.sync.lan_fallback.contains(KB));
        assert!(fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Start { relay_url: None, .. }))), "{fx:?}");
        assert!(fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::Join { .. }))));
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.sync.sessions.contains_key(KB));
        let toast = core.sync.toasts.items.last().unwrap();
        assert_eq!((toast.title.as_str(), toast.body.as_str()), ("Can't connect", "Check your internet."));
        // Its link would not reach anyone outside, so the status line says why.
        assert_eq!(status_line(&core).2.as_deref(), Some("share:try-again"));
        assert!(copy_fx(&handle(&mut core, "share:copy", Value::Click)).is_none());
        core.sync.lan_fallback.insert(KB.into());
        // Changing Connection tries the relay again.
        let _ = sync::on_sync_settings_changed(&mut core);
        assert!(core.sync.lan_fallback.is_empty());
    }

    // ---------- Keep online (spec section 12) ----------

    pub(crate) const KB: &str = "board-1";

    /// Owner (seed 7) of a shared board-1 in Internet mode with a keeper set and the Share dialog open.
    pub(crate) fn keep_owner() -> Core {
        keep_owner_with_clock().0
    }

    fn keep_owner_with_clock() -> (Core, std::rc::Rc<std::cell::Cell<u64>>) {
        let (mut core, clock) = access::tests::core_with_clock(7);
        core.board_id = Some(KB.into());
        core.board = Some(Board::from_items("Kept", vec![], 1).unwrap());
        shared(&mut core, &access_core(9).device.node_id(), Role::Editor);
        core.sync.sessions.insert(KB.into(), sync::Session::default());
        core.sync.sessions.insert(KB.into(), sync::Session::default());
        internet(&mut core, true);
        keep::set_keeper(&mut core, Some(format!("{}@https://relay.test", "ab".repeat(32))));
        keep::hello_came(&mut core);
        core.dialog = Some(Panel::Share);
        core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());
        (core, clock)
    }

    const RELAY: &str = "https://relay.test/";

    /// The transport of board-1 reports its relay ticket.
    fn started(core: &mut Core) -> Vec<Effect> {
        let node = core.device.node_id();
        let ticket = relay_ticket(&node, RELAY);
        sync::on_net(core, crate::net::In::Started { board: KB.into(), node, ticket })
    }

    /// [`keep_owner`] whose link is ready.
    fn ready_owner() -> Core {
        let mut core = keep_owner();
        started(&mut core);
        core
    }

    pub(crate) fn internet(core: &mut Core, on: bool) {
        let mode = if on { "internet" } else { "lan" };
        core.settings.set("syncConnection", crate::settings::Value::Text(mode.into())).unwrap();
    }

    pub(crate) fn keeper_frame(core: &mut Core, msg: ref_keep::wire::FromKeeper) {
        let bytes = ref_keep::wire::encode(&msg).unwrap();
        keep::on_net(core, crate::net::In::KeeperFrame { board: KB.into(), bytes });
    }

    /// The tag of the record `Put` that turning keeping on sent.
    pub(crate) fn put_tag(fx: &[Effect]) -> u32 {
        fx.iter()
            .find_map(|e| match e {
                Effect::Net(crate::net::Out::KeepSend { frame, .. }) => {
                    match ref_keep::wire::decode::<ref_keep::wire::ToKeeper>(frame).ok()? {
                        ref_keep::wire::ToKeeper::Put { tag, .. } => Some(tag),
                        _ => None,
                    }
                }
                _ => None,
            })
            .unwrap()
    }

    /// Turn keeping on directly and let the keeper accept it.
    pub(crate) fn kept(core: &mut Core) {
        let fx = keep::turn_on(core, KB).unwrap();
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert_eq!(keep::status(core, KB), KeepStatus::Kept);
    }

    /// [`ready_owner`] wired with matching account email and account key so `devsync::online_word` resolves.
    fn online_owner() -> Core {
        let mut core = ready_owner();
        core.auth.user.as_mut().unwrap().email = "owner@example.com".into();
        core.auth.account_key = Some(crate::auth::AccountKey { key: [9; 32], key_gen: 1 });
        core
    }

    #[test]
    fn status_line_uses_online_word_and_has_no_share_keep_ids() {
        let mut core = online_owner();
        let tree = build(&core).unwrap();
        assert!(tree.find("share:keep").is_none());
        assert!(tree.find("share:keep:toggle").is_none());
        assert!(tree.find("share:keep:confirm").is_none());
        assert_eq!(status_line(&core).0, "Saving online…");

        kept(&mut core);
        assert_eq!(status_line(&core), ("Saved online".into(), BadgeTone::Live, Some("share:status:turn-off".into())));

        // Offline (lan_fallback) reports Offline via online_word and shows Try again in Share.
        core.sync.lan_fallback.insert(KB.into());
        assert_eq!(crate::devsync::online_word(&core, KB), Some(crate::devsync::OnlineWord::Offline));
        assert_eq!(status_line(&core), ("Can't connect".into(), BadgeTone::Danger, Some("share:try-again".into())));
        core.sync.lan_fallback.remove(KB);

        // Turn off opens the Stop-saving dialog in Panel::Devices.
        handle(&mut core, "share:status:turn-off", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Devices));
        assert!(core.panel(Panel::Devices).unwrap().find("devices:online-off").is_some());
    }

    #[test]
    fn keep_sign_in_needed_says_so() {
        let mut core = ready_owner();
        let fx = keep::turn_on(&mut core, KB).unwrap();
        let why = ref_keep::wire::REASON_SIGN_IN_NEEDED;
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Nack { tag: put_tag(&fx), why });
        assert_eq!(status_line(&core), (
            "Sign in to save".into(), BadgeTone::Warn, Some("share:sign-in".into()),
        ));
    }

    #[test]
    fn keep_kept_works_with_the_computer_off_also_while_changes_go_out() {
        let mut core = online_owner();
        kept(&mut core);
        let ready = ("Saved online".to_owned(), BadgeTone::Live, Some("share:status:turn-off".into()));
        assert_eq!(status_line(&core), ready);
        core.board.as_mut().unwrap().commit(ref_editor::Command::Rename { title: "Edited".into() }).unwrap();
        assert_eq!(keep::status(&core, KB), KeepStatus::Behind);
        assert_eq!(status_line(&core).0, "Saving online…");
    }

    #[test]
    fn keep_problem_shows_the_reason() {
        let mut core = ready_owner();
        kept(&mut core);
        let keep_id = keep::keep_id(&core, KB).unwrap();
        let why = ref_keep::wire::REASON_OVER_LIMIT;
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Refused { keep: keep_id, why });
        assert_eq!(status_line(&core).0, "Board too large");
    }

    #[test]
    fn keep_manager_sees_the_state_not_the_turn_off_action() {
        let mut owner = keep_owner();
        let mut manager = access_core(8);
        let record = shared(&mut owner, &manager.device.node_id(), Role::Manager);
        manager.access.pending.insert(KB.into(), Pending {
            owner: owner.device.node_id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
        });
        let msg = serde_json::to_vec(&serde_json::json!({ "record": record })).unwrap();
        access::on_message(&mut manager, KB, &owner.device.node_id(), &msg).unwrap();
        manager.board_id = Some(KB.into());
        manager.board = Some(Board::from_items("Kept", vec![], 1).unwrap());
        manager.sync.sessions.insert(KB.into(), sync::Session::default());
        keep::set_keeper(&mut manager, Some(format!("{}@https://relay.test", "ab".repeat(32))));
        manager.dialog = Some(Panel::Share);
        handle(&mut manager, "share:advanced:toggle", Value::Click);
        let tree = build(&manager).unwrap();
        assert!(tree.find("share:keep:toggle").is_none());
        assert!(tree.find("share:status").is_some());
        assert_eq!(shown(&tree, "share:stop"), "Disconnect", "a manager only leaves");
    }

    #[test]
    fn keep_approval_link_needs_the_owner_online() {
        let mut core = keep_owner();
        kept(&mut core);
        access::create_link(&mut core, KB, Role::Editor, true).unwrap();
        handle(&mut core, "share:links:role", Value::Text("editor".into()));
        assert!(matches!(
            &build(&core).unwrap().find("share:rlink:edit:approval").unwrap().widget,
            Widget::Toggle { value: true, .. }
        ));
    }

    #[test]
    fn copying_a_link_follows_the_boards_online_preference() {
        let mut core = ready_owner();
        let fx = handle(&mut core, "share:rlink:view:copy", Value::Click);
        assert!(copy_fx(&fx).unwrap().contains("&k="), "the link names the online copy: {fx:?}");
        assert_eq!(keep::status(&core, KB), KeepStatus::TurningOn);

        // "Never" in Settings.
        let mut never = ready_owner();
        never.settings.set("keepDefault", crate::settings::Value::Text("never".into())).unwrap();
        assert!(copy_fx(&handle(&mut never, "share:rlink:view:copy", Value::Click)).is_some());
        assert_eq!(keep::status(&never, KB), KeepStatus::Off);

        // Turned off for this board: a later copy leaves it off.
        let mut off = ready_owner();
        kept(&mut off);
        remember_keep(&mut off, KB, false);
        keep::cancel_waiting(&mut off, KB);
        keep::turn_off(&mut off, KB).unwrap();
        assert_eq!(sync::config(&off, KB).keep, Some(false));
        assert!(copy_fx(&handle(&mut off, "share:rlink:edit:copy", Value::Click)).is_some());
        assert!(!keep::is_kept(&off, KB));

        // Existing links do not change the default online saving preference.
        let mut old = ready_owner();
        access::create_link(&mut old, KB, Role::Viewer, false).unwrap();
        handle(&mut old, "share:rlink:view:copy", Value::Click);
        assert_eq!(keep::status(&old, KB), KeepStatus::TurningOn);
    }

    /// The take-down record on its way to the keeper, by tag.
    fn off_tag(fx: &[Effect]) -> Option<u32> {
        fx.iter().find_map(|e| match e {
            Effect::Net(crate::net::Out::KeepSend { frame, .. }) => {
                match ref_keep::wire::decode::<ref_keep::wire::ToKeeper>(frame).ok()? {
                    ref_keep::wire::ToKeeper::Put { tag, .. } => Some(tag),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    #[test]
    fn stop_sharing_asks_then_ends_the_session_and_takes_the_online_copy_down() {
        let mut core = ready_owner();
        kept(&mut core);
        assert!(handle(&mut core, "share:confirm:ok", Value::Click).is_empty(), "nobody was asked yet");
        handle(&mut core, "share:stop", Value::Click);
        assert!(core.sync.sessions.contains_key(KB), "only asked");
        assert_eq!(
            shown(&build(&core).unwrap(), "share:confirm:title"),
            "Stop sharing this board?"
        );
        handle(&mut core, "share:confirm:cancel", Value::Click);
        assert!(build(&core).unwrap().find("share:confirm").is_none());

        handle(&mut core, "share:stop", Value::Click);
        let fx = handle(&mut core, "share:confirm:ok", Value::Click);
        let tag = off_tag(&fx).expect("the keeper is told");
        let closed = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::KeepClose { .. })));
        assert!(!closed(&fx), "the take-down stays open until the keeper has it");
        assert!(!core.sync.sessions.contains_key(KB) && !keep::is_kept(&core, KB));
        assert_eq!(shown(&build(&core).unwrap(), "share:link-note"), "Stopping sharing…");
        let state = ref_keep::wire::State { rev: 2, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        let bytes = ref_keep::wire::encode(&ref_keep::wire::FromKeeper::Ack { tag, seq: 1, state }).unwrap();
        let fx = sync::on_net(&mut core, crate::net::In::KeeperFrame { board: KB.into(), bytes });
        assert!(closed(&fx), "{fx:?}");
        assert!(keep::pending_off(&core, KB).is_none());
        assert_eq!(shown(&build(&core).unwrap(), "share:link-note"), "Sharing stopped");
    }

    #[test]
    fn stop_sharing_failure_shows_error_and_retry_without_claiming_stopped() {
        let mut core = ready_owner();
        kept(&mut core);
        // Confirm while owned, then remove the signed access record so keep::take_down returns an error.
        handle(&mut core, "share:stop", Value::Click);
        let saved_mem = core.access.records.remove(KB);
        let rec_path = format!("access/{KB}.json");
        let saved_disk = core.store.read(&rec_path);
        core.store.remove(&rec_path).ok();

        let fx = handle(&mut core, "share:confirm:ok", Value::Click);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))), "expected error effect: {fx:?}");
        assert!(core.sync.sessions.contains_key(KB), "session stays open on failure");
        let tree = build(&core).unwrap();
        assert!(tree.find("share:link-note").is_none_or(|n| !matches!(&n.widget, Widget::Text { text, .. } if text.contains("Sharing stopped"))));
        assert!(tree.find("share:stop-error:text").is_some(), "error text must be shown");
        assert!(tree.find("share:stop:retry").is_some(), "retry action must be shown");

        // Retrying after restoring the access record succeeds and leaves pending state.
        if let Some(rec) = saved_mem {
            core.access.records.insert(KB.into(), rec);
        }
        if let Some(bytes) = saved_disk {
            core.store.write(&rec_path, &bytes).unwrap();
        }
        let fx = handle(&mut core, "share:stop:retry", Value::Click);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "retry should succeed: {fx:?}");
        assert!(build(&core).unwrap().find("share:stop-error").is_none());
        assert!(!core.sync.sessions.contains_key(KB));
        assert_eq!(shown(&build(&core).unwrap(), "share:link-note"), "Stopping sharing…");
    }

    #[test]
    fn a_keep_waiting_for_sign_in_never_uploads_after_stop_or_when_switched_off() {
        let uploads = |fx: &[Effect]| fx.iter().any(|e| matches!(e,
            Effect::Net(crate::net::Out::KeepOpen { .. })) || off_tag(fx).is_some());
        for stop in [true, false] {
            let mut core = ready_owner();
            let fx = keep::turn_on(&mut core, KB).unwrap();
            let why = ref_keep::wire::REASON_SIGN_IN_NEEDED;
            keeper_frame(&mut core, ref_keep::wire::FromKeeper::Nack { tag: put_tag(&fx), why });
            if stop {
                handle(&mut core, "share:stop", Value::Click);
                handle(&mut core, "share:confirm:ok", Value::Click);
            } else {
                // The owner switches this board's online copy off while it waits for a sign-in.
                remember_keep(&mut core, KB, false);
                keep::cancel_waiting(&mut core, KB);
            }
            core.access.token = Some("a-fresh-token".into());
            let fx = keep::tick(&mut core);
            assert!(!uploads(&fx), "stop={stop}: {fx:?}");
            assert!(!keep::is_kept(&core, KB));
        }
    }

    #[test]
    fn a_failed_take_down_retries_only_the_take_down() {
        let mut core = ready_owner();
        kept(&mut core);
        handle(&mut core, "share:stop", Value::Click);
        handle(&mut core, "share:confirm:ok", Value::Click);
        // The connection fails before the keeper has the "off".
        let _ = sync::on_net(&mut core, crate::net::In::BoardError { board: KB.into(), message: "timeout".into() });
        assert_eq!(status_line(&core), (
            "Deletion pending".into(),
            BadgeTone::Warn, Some("share:take-down:retry".into()),
        ));
        for id in ["share:take-down:retry", "share:try-again"] {
            handle(&mut core, id, Value::Click);
            assert!(!core.sync.sessions.contains_key(KB), "{id} must not share the stopped board again");
            assert!(!sync::config(&core, KB).lan || keep::pending_off(&core, KB).is_some());
        }
    }

    #[test]
    fn an_offline_stop_sends_the_take_down_once_the_internet_is_back() {
        let mut core = ready_owner();
        kept(&mut core);
        internet(&mut core, false);
        sync::on_sync_settings_changed(&mut core);
        handle(&mut core, "share:stop", Value::Click);
        assert!(matches!(
            &build(&core).unwrap().find("share:confirm:ok").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        assert!(build(&core).unwrap().find("share:confirm:offline").is_some());
        // Offline confirm click does nothing.
        assert!(handle(&mut core, "share:confirm:ok", Value::Click).is_empty());
        assert!(core.sync.sessions.contains_key(KB));
        // Online stop sends the take-down.
        let mut online = ready_owner();
        kept(&mut online);
        handle(&mut online, "share:stop", Value::Click);
        let fx = handle(&mut online, "share:confirm:ok", Value::Click);
        assert!(off_tag(&fx).is_some() || fx.iter().any(|e| matches!(e, Effect::Net(crate::net::Out::KeepOpen { .. }))), "{fx:?}");
        assert!(!online.sync.sessions.contains_key(KB));
    }

    /// An image item on the open board and its file on this device (`added`: added here, not seen by a peer yet).
    fn add_image(core: &mut Core, bytes: &[u8], added: bool) -> String {
        let hash = ref_keep::encode_hex(blake3::hash(bytes).as_bytes());
        core.store.write(&format!("boards/{KB}/blobs/{hash}"), bytes).unwrap();
        let board = core.board.as_mut().unwrap();
        let mut item = crate::tool::place(crate::tool::Tool::Rectangle, [10., 10.], 1., 0).unwrap();
        item.kind = ref_editor::Kind::Image;
        item.id = board.new_id();
        item.asset = Some(hash.clone());
        board.commit(ref_editor::Command::Put { items: vec![item] }).unwrap();
        if added {
            sync::note_pending_upload(core, KB, &hash);
        }
        hash
    }

    fn blob_uploads(fx: &[Effect]) -> Vec<String> {
        fx.iter()
            .flat_map(|e| match e {
                Effect::Net(crate::net::Out::KeepBlobs { blobs, .. }) => {
                    blobs.iter().filter(|b| b.upload).map(|b| b.hash.clone()).collect()
                }
                _ => Vec::new(),
            })
            .collect()
    }

    fn kept_blob(core: &mut Core, hash: &str, ok: bool) -> Vec<Effect> {
        let ev = crate::net::In::KeptBlob { board: KB.into(), hash: hash.into(), ok, ct_hash: [1; 32] };
        sync::on_net(core, ev)
    }

    #[test]
    fn keep_turning_on_counts_images_until_they_are_up() {
        let mut core = ready_owner();
        let hash = add_image(&mut core, b"one image", false);
        let fx = keep::turn_on(&mut core, KB).unwrap();
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert_eq!(status_line(&core).0, "Saving online…");
        // The founder uploads at once, without the grace time of other members.
        let keep = keep::keep_id(&core, KB).unwrap();
        let bytes = ref_keep::wire::encode(&ref_keep::wire::FromKeeper::Blobs { keep, ids: vec![], more: false }).unwrap();
        let out = keep::on_net(&mut core, crate::net::In::KeeperFrame { board: KB.into(), bytes });
        assert_eq!(blob_uploads(&out.effects), vec![hash.clone()]);
        assert!(kept_blob(&mut core, &hash, true).contains(&Effect::View));
        assert_eq!(keep::status(&core, KB), KeepStatus::Kept);
    }

    #[test]
    fn keep_an_image_not_up_yet_keeps_the_board_behind() {
        let mut core = ready_owner();
        kept(&mut core);
        add_image(&mut core, b"one image", true);
        let fx = keep::flush(&mut core);
        let (tag, _) = crate::keep::tests::appends(&fx).remove(0);
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 2, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag, seq: 2, state });
        assert_eq!(status_line(&core).0, "Saving online…");
    }

    #[test]
    fn keep_refused_images_show_the_over_limit_problem() {
        let mut core = ready_owner();
        kept(&mut core);
        let one = add_image(&mut core, b"image one", true);
        let two = add_image(&mut core, b"image two", true);
        kept_blob(&mut core, &one, false);
        kept_blob(&mut core, &two, false);
        assert_eq!(keep::status(&core, KB), KeepStatus::Problem(ref_keep::wire::REASON_OVER_LIMIT));
        assert_eq!(status_line(&core).0, "Board too large");
        kept_blob(&mut core, &one, true);
        assert_eq!(status_line(&core).0, "Board too large");
    }

    #[test]
    fn keep_only_keepable_links_carry_the_keep_id() {
        let mut core = keep_owner();
        kept(&mut core);
        access::create_link(&mut core, KB, Role::Editor, true).unwrap();
        access::create_link(&mut core, KB, Role::Editor, false).unwrap();
        let links: Vec<String> = access::record(&core, KB).unwrap().body.links.iter().map(|l| l.id.clone()).collect();
        let approval = access::guest_link_url(&mut core, KB, &links[0]).unwrap();
        let plain = access::guest_link_url(&mut core, KB, &links[1]).unwrap();
        assert!(!approval.contains("&k=") && plain.contains("&k="), "{approval} {plain}");
    }

    #[test]
    fn keep_a_link_the_keeper_refuses_no_longer_works() {
        let owner = keep_owner();
        let mut guest = access_core(8);
        guest.access.pending.insert(KB.into(), Pending {
            owner: owner.device.node_id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: Some(("aa11".into(), "secret".into())),
        });
        guest.board_id = Some(KB.into());
        guest.sync.sessions.insert(KB.into(), sync::Session::default());
        internet(&mut guest, true);
        keep::set_keeper(&mut guest, Some(format!("{}@https://relay.test", "ab".repeat(32))));
        guest.dialog = Some(Panel::Share);
        keep::open(&mut guest, KB, Some([5; 16]), None);
        let why = ref_keep::wire::REASON_LINK_EXPIRED;
        keeper_frame(&mut guest, ref_keep::wire::FromKeeper::Refused { keep: [5; 16], why });
        let text = "Link unavailable";
        assert_eq!(access::waiting_text(&guest, KB).as_deref(), Some(text));
        assert!(matches!(
            &build(&guest).unwrap().find("share:waiting").unwrap().widget,
            Widget::Text { text: t, .. } if t == text
        ));
    }

    #[test]
    fn keep_always_waits_for_the_internet_gate() {
        let mut core = keep_owner();
        core.settings.set("keepDefault", crate::settings::Value::Text("always".into())).unwrap();
        internet(&mut core, false);
        handle(&mut core, "share:rlink:view:copy", Value::Click);
        assert!(!keep::is_kept(&core, KB));
        internet(&mut core, true);
        sync::on_sync_settings_changed(&mut core);
        assert_eq!(keep::status(&core, KB), KeepStatus::TurningOn);
    }

    #[test]
    fn a_link_from_another_device_is_copied_there_or_turned_off() {
        let mut core = ready_owner();
        access::create_link(&mut core, KB, Role::Editor, false).unwrap();
        core.access.link_secrets.remove(KB);
        core.store.write(&format!("access/{KB}.links.json"), b"{}").unwrap();
        handle(&mut core, "share:links:role", Value::Text("editor".into()));
        let tree = build(&core).unwrap();
        assert!(tree.find("share:link-elsewhere").is_some());
        assert!(matches!(tree.find("share:copy").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        handle(&mut core, "share:rlink:edit:revoke", Value::Click);
        let tree = build(&core).unwrap();
        assert!(tree.find("share:link-elsewhere").is_none());
        assert!(matches!(tree.find("share:copy").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
    }

    // ---- Drive-style roles, links, domains, requests and activity ----

    const BOARD: &str = "board-1";

    fn owner_core() -> Core {
        owner_with_clock().0
    }

    fn owner_with_clock() -> (Core, std::rc::Rc<std::cell::Cell<u64>>) {
        let (mut core, clock) = access::tests::core_with_clock(7);
        shared(&mut core, "peer-a", Role::Viewer);
        core.board_id = Some(BOARD.into());
        core.dialog = Some(Panel::Share);
        core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());
        (core, clock)
    }

    fn copied(fx: &[Effect]) -> Option<String> {
        fx.iter().find_map(|e| if let Effect::Copy(url) = e { Some(url.clone()) } else { None })
    }

    /// Hand every access message `from` addressed to `to` over to `to`.
    pub(crate) fn deliver(from: &mut Core, to: &mut Core, fx: &[Effect]) {
        let (from_node, to_node) = (from.device.node_id(), to.device.node_id());
        for effect in fx {
            if let Effect::Net(crate::net::Out::Access { node, bytes, .. }) = effect
                && *node == to_node
            {
                let reply = access::on_message(to, BOARD, &from_node, bytes).unwrap();
                deliver(to, from, &reply);
            }
        }
    }

    /// An owner and a second device admitted through the owner's `role` link (no approval).
    pub(crate) fn joined_guest(role: Role) -> (Core, Core) {
        let (mut owner, clock) = owner_with_clock();
        let url = copied(&handle(&mut owner, &format!("share:rlink:{}:copy", slug_of(role)), Value::Click)).unwrap();
        let mut guest = access_core(8);
        sync::open_link(&mut guest, &url);
        let (owner_node, guest_node) = (owner.device.node_id(), guest.device.node_id());
        // Both devices advertise `CAP_SHARE2`, which Comment links and the new roles need.
        access::set_peer_share2(&mut owner, BOARD, &guest_node, true);
        access::set_peer_share2(&mut guest, BOARD, &owner_node, true);
        let hello = access::peer_seen(&mut guest, BOARD, &owner_node);
        deliver(&mut guest, &mut owner, &hello);
        guest.board_id = Some(BOARD.into());
        guest.board = Some(Board::from_items("Board", vec![], 1).unwrap());
        // Past the owner's per-device request gap, so a later upgrade request is not rate limited.
        clock.set(clock.get() + 5_000);
        (owner, guest)
    }

    #[test]
    fn a_member_asks_for_a_link_and_the_owner_sends_one_with_their_role() {
        let (mut owner, mut guest) = joined_guest(Role::Viewer);
        guest.dialog = Some(Panel::Share);
        let tree = build(&guest).unwrap();
        assert!(shown(&tree, "share:invite-hint").starts_with("Only "));
        let fx = handle(&mut guest, "share:ask-invite", Value::Click);
        assert!(shown(&build(&guest).unwrap(), "share:invite-hint") == "Request sent");
        deliver(&mut guest, &mut owner, &fx);
        assert_eq!(owner.access.invite_asks.get(BOARD).map(|n| n.len()), Some(1), "{fx:?}");

        // The owner sees who asks, with one button.
        let guest_node = guest.device.node_id();
        let alert = crate::panels::toasts::build(&owner).unwrap();
        assert!(shown(&alert, "toasts:invite-ask:title").ends_with("wants to invite people to Board")
            || alert.find("toasts:invite-ask:title").is_some());
        let send = format!("toasts:invite-ask:send:{BOARD}|{guest_node}");
        assert!(alert.find(&send).is_some());
        let fx = crate::panels::toasts::handle(&mut owner, &send, Value::Click);
        assert!(crate::panels::toasts::build(&owner).map_or(true, |t| t.find("toasts:invite-ask").is_none()));
        deliver(&mut owner, &mut guest, &fx);

        // The member copies a link with their own role (Can view), never more.
        assert!(shown(&build(&guest).unwrap(), "share:invite-hint").contains("sent you a link to pass on."));
        let url = copied(&handle(&mut guest, "share:invite-link:copy", Value::Click)).expect("copied");
        assert!(url.starts_with(&format!("{}{BOARD}#", sync::LINK_BASE)));
        let link = access::record(&owner, BOARD).unwrap().body.links.iter()
            .find(|l| url.contains(&format!("l={}", l.id))).map(|l| l.role);
        assert_eq!(link, Some(Role::Viewer));
    }

    #[test]
    fn only_a_signer_can_hand_out_a_link_and_only_for_this_board() {
        let (mut owner, mut guest) = joined_guest(Role::Editor);
        let stranger = "cd".repeat(32);
        let msg = |url: &str| serde_json::to_vec(&serde_json::json!({"inviteLink": {"url": url}})).unwrap();
        access::on_message(&mut guest, BOARD, &stranger, &msg(&format!("{}{BOARD}#t=x", sync::LINK_BASE))).unwrap();
        let owner_node = owner.device.node_id();
        access::on_message(&mut guest, BOARD, &owner_node, &msg("https://evil.example/b/x#t=1")).unwrap();
        assert!(!guest.access.invite_links.contains_key(BOARD));
        // An ask from someone without access is ignored.
        access::on_message(&mut owner, BOARD, &stranger, &serde_json::to_vec(&serde_json::json!("askInvite")).unwrap()).unwrap();
        assert!(owner.access.invite_asks.is_empty());
    }

    fn select_value(tree: &Node, id: &str) -> String {
        match &tree.find(id).unwrap_or_else(|| panic!("missing {id}")).widget {
            Widget::Select { value, .. } => value.clone(),
            other => panic!("{id} is not a select: {other:?}"),
        }
    }

    #[test]
    fn the_chosen_link_maps_to_pick_and_off_disables_copy() {
        let mut core = owner_core();
        let tree = build(&core).unwrap();
        let row = tree.find("share:link-row").unwrap();
        assert_eq!(
            row.children.iter().map(|node| node.id.as_str()).collect::<Vec<_>>(),
            ["share:links:role", "share:copy"],
        );
        assert_eq!(select_value(&tree, "share:links:role"), "off");
        assert!(matches!(&tree.find("share:copy").unwrap().widget, Widget::ActionButton { disabled: true, .. }));

        // Upgrade Off -> Editor: Copy enabled, edit warning shown.
        handle(&mut core, "share:links:role", Value::Text("editor".into()));
        let tree = build(&core).unwrap();
        assert_eq!(select_value(&tree, "share:links:role"), "editor");
        assert!(tree.find("share:link-note").is_none());
        assert!(matches!(&tree.find("share:copy").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        assert_eq!(shown(&tree, "share:link-warning"), "Anyone with this link can edit.");
        assert!(access::record(&core, BOARD).unwrap().body.links.is_empty(), "choosing makes no link");

        // Copy creates the Editor link and updates button to Link copied.
        handle(&mut core, "share:copy", Value::Click);
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.find("share:copy").unwrap().widget, Widget::ActionButton { label, .. } if label == "Link copied"));
        assert!(tree.find("share:links:menu").is_none(), "no v2 link expiry/password popover");
    }

    #[test]
    fn link_off_and_downgrade_confirm_before_revoking_while_upgrade_keeps_weaker_links() {
        let mut core = owner_core();
        // Create Viewer then upgrade to Editor: weaker Viewer link stays listed under Advanced.
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        assert!(copied(&handle(&mut core, "share:copy", Value::Click)).is_some());
        handle(&mut core, "share:links:role", Value::Text("editor".into()));
        assert!(copied(&handle(&mut core, "share:copy", Value::Click)).is_some());
        let tree = build(&core).unwrap();
        let link_rows: Vec<&Node> = tree.find("share:links").unwrap().children.iter()
            .filter(|n| !n.id.ends_with(":expiry-row") && !n.id.ends_with(":password-row"))
            .collect();
        assert_eq!(link_rows.len(), 1, "weaker viewer link kept under Advanced");

        // Downgrade Editor -> Viewer asks first; Cancel keeps Editor and revokes nothing.
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        assert_eq!(shown(&build(&core).unwrap(), "share:confirm:title"), "Change to view only?");
        handle(&mut core, "share:confirm:cancel", Value::Click);
        assert_eq!(select_value(&build(&core).unwrap(), "share:links:role"), "editor");
        assert_eq!(live_role_links(&access::record(&core, BOARD).unwrap(), core.device.now_ms()).len(), 2);

        // Downgrade Editor -> Viewer confirmed revokes Editor and keeps Viewer.
        handle(&mut core, "share:links:role", Value::Text("viewer".into()));
        handle(&mut core, "share:confirm:ok", Value::Click);
        let now = core.device.now_ms();
        let rec = access::record(&core, BOARD).unwrap();
        let live = live_role_links(&rec, now);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].role, Role::Viewer);
        let tree = build(&core).unwrap();
        assert_eq!(select_value(&tree, "share:links:role"), "viewer");
        assert!(tree.find("share:link-note").is_none());

        // Off asks first; Cancel revokes nothing.
        handle(&mut core, "share:links:role", Value::Text("off".into()));
        assert_eq!(shown(&build(&core).unwrap(), "share:confirm:title"), "Turn off all links?");
        handle(&mut core, "share:confirm:cancel", Value::Click);
        assert_eq!(live_role_links(&access::record(&core, BOARD).unwrap(), now).len(), 1);

        // Off confirmed revokes every role link and disables Copy.
        handle(&mut core, "share:links:role", Value::Text("off".into()));
        handle(&mut core, "share:confirm:ok", Value::Click);
        assert!(live_role_links(&access::record(&core, BOARD).unwrap(), now).is_empty());
        let tree = build(&core).unwrap();
        assert_eq!(select_value(&tree, "share:links:role"), "off");
        assert!(tree.find("share:link-note").is_none());
        assert!(matches!(&tree.find("share:copy").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
    }

    #[test]
    fn higher_role_link_still_working_shows_under_link_row() {
        let mut core = owner_core();
        access::create_link(&mut core, BOARD, Role::Editor, false).unwrap();
        // When a Viewer link is explicitly selected alongside an older Editor link, show the warning line.
        core.setting_drafts.insert(link_role_key(BOARD), "viewer".into());
        let tree = build(&core).unwrap();
        assert_eq!(shown(&tree, "share:higher-link:text"), "An older link still allows editing.");
        assert!(tree.find("share:higher-link:off:edit").is_some());

        handle(&mut core, "share:higher-link:off:edit", Value::Click);
        assert_eq!(shown(&build(&core).unwrap(), "share:confirm:title"), "Turn off edit link?");
        handle(&mut core, "share:confirm:ok", Value::Click);
        assert!(build(&core).unwrap().find("share:higher-link").is_none());
    }

    #[test]
    fn people_list_keeps_top_level_children_stable_between_1_and_8_people() {
        let mut core = owner_core();
        core.setting_drafts.remove(ADVANCED_KEY);
        let one = build(&core).unwrap();
        let one_ids: Vec<String> = one.children.iter().map(|c| c.id.clone()).collect();
        for i in 0..7 {
            let email = format!("p{i}@studio.example");
            access::invite(&mut core, BOARD, &email, Role::Viewer).unwrap();
        }
        let eight = build(&core).unwrap();
        let eight_ids: Vec<String> = eight.children.iter().map(|c| c.id.clone()).collect();
        assert_eq!(one_ids, eight_ids);
        assert!(eight.find("share:people").unwrap().children.len() >= 8);
    }

    #[test]
    fn expires_and_remove_in_role_select_work_with_popover_and_confirm() {
        let mut core = owner_core();
        access::invite(&mut core, BOARD, "hoa@studio.example", Role::Commenter).unwrap();
        let role_id = "share:member:hoa@studio.example:role";
        handle(&mut core, role_id, Value::Text(EXPIRY_OPT.into()));
        let tree = build(&core).unwrap();
        assert!(tree.find("share:member:hoa@studio.example:expiry-pop").is_some());
        assert!(shown(&tree, "share:member:hoa@studio.example:expiry-pop:title").contains("hoa@studio.example"));

        handle(&mut core, "share:member:hoa@studio.example:expiry", Value::Text("7d".into()));
        let tree = build(&core).unwrap();
        assert!(shown(&tree, "share:member:hoa@studio.example:email").contains("until "));

        // Escape closes popover before closing dialog.
        handle(&mut core, "share", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Share));
        assert!(core.popover.is_none());

        // Remove opens confirm; Cancel keeps person, OK removes.
        handle(&mut core, role_id, Value::Text(REMOVE_OPT.into()));
        assert!(build(&core).unwrap().find("share:confirm").is_some());
        handle(&mut core, "share:confirm:cancel", Value::Click);
        assert!(access::record(&core, BOARD).unwrap().body.members.iter().any(|m| m.email == "hoa@studio.example"));
        handle(&mut core, role_id, Value::Text(REMOVE_OPT.into()));
        handle(&mut core, "share:confirm:ok", Value::Click);
        assert!(!access::record(&core, BOARD).unwrap().body.members.iter().any(|m| m.email == "hoa@studio.example"));
    }

    #[test]
    fn activity_line_formats_and_view_activity_swaps_in_place() {
        let (mut core, clock) = owner_with_clock();
        clock.set(1_700_000_000_000);
        handle(&mut core, "share:rlink:view:copy", Value::Click);
        let rev = access::activity(&core, BOARD).first().unwrap().rev;
        assert!(build(&core).unwrap().find("share:activity:open").is_some());
        let summary = shown(&build(&core).unwrap(), "share:activity:summary");
        assert!(!summary.is_empty() && summary != "No activity yet", "got: {summary}");

        // Relative time buckets
        let now = clock.get();
        assert_eq!(relative_time(now, now), "just now");
        assert_eq!(relative_time(now + 5 * 60_000, now), "5 min ago");
        assert_eq!(relative_time(now + 2 * 3_600_000, now), "2 h ago");
        assert_eq!(relative_time(now + 3 * DAY_MS, now), "3 d ago");

        handle(&mut core, "share:activity:open", Value::Click);
        let tree = build(&core).unwrap();
        assert!(tree.find("share:activity-view").is_some());
        assert!(tree.find(&format!("share:activity:{rev}")).is_some());
        // Escape returns from activity view without closing Share.
        handle(&mut core, "share", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Share));
        assert!(build(&core).unwrap().find("share:activity-view").is_none());
    }

    #[test]
    fn links_other_than_the_chosen_one_are_listed_under_advanced() {
        let mut core = owner_core();
        core.setting_drafts.remove(ADVANCED_KEY);
        for role in [Role::Editor, Role::Commenter, Role::Viewer] {
            access::create_link(&mut core, BOARD, role, false).unwrap();
        }
        // Selecting Viewer keeps stronger links out of Advanced; they only appear under the link row.
        core.setting_drafts.insert(link_role_key(BOARD), "viewer".into());
        let tree = build(&core).unwrap();
        assert!(tree.find("share:higher-link").is_some(), "higher link always visible under link row");
        for id in ["share:links", "share:ownership"] { assert!(tree.find(id).is_none(), "{id} is under Advanced"); }
        handle(&mut core, "share:advanced:toggle", Value::Click);
        let tree = build(&core).unwrap();
        assert!(tree.find("share:links").is_none(), "stronger links must not be listed under Advanced");
        assert!(tree.find("share:ownership").is_some());

        // Selecting Editor lists only same-or-weaker links (Commenter + Viewer) in Advanced.
        core.setting_drafts.insert(link_role_key(BOARD), "editor".into());
        let tree = build(&core).unwrap();
        assert!(tree.find("share:higher-link").is_none());
        let links_group = tree.find("share:links").unwrap();
        let link_rows: Vec<&Node> = links_group.children.iter()
            .filter(|n| !n.id.ends_with(":expiry-row") && !n.id.ends_with(":password-row"))
            .collect();
        assert_eq!(link_rows.len(), 2, "only weaker commenter and viewer links listed");

        handle(&mut core, "share:advanced:toggle", Value::Click);
        assert!(build(&core).unwrap().find("share:links").is_none());
    }

    #[test]
    fn advanced_link_revoke_confirms_and_refuses_offline() {
        let mut core = owner_core();
        access::create_link(&mut core, BOARD, Role::Viewer, false).unwrap();
        let viewer = access::record(&core, BOARD).unwrap().body.links.iter()
            .find(|l| l.role == Role::Viewer).unwrap().id.clone();
        access::create_link(&mut core, BOARD, Role::Editor, false).unwrap();
        core.setting_drafts.insert(link_role_key(BOARD), "editor".into());
        core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());

        // Clicking Turn off in Advanced opens confirm; Cancel revokes nothing.
        let revoke_id = format!("share:link:{viewer}:revoke");
        handle(&mut core, &revoke_id, Value::Click);
        assert_eq!(shown(&build(&core).unwrap(), "share:confirm:title"), "Turn off view link?");
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().any(|l| l.id == viewer && !l.revoked));
        handle(&mut core, "share:confirm:cancel", Value::Click);
        assert!(build(&core).unwrap().find("share:confirm").is_none());
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().any(|l| l.id == viewer && !l.revoked));

        // Offline: confirm OK and direct revoke handler both refuse.
        core.sync.lan_fallback.insert(BOARD.into());
        handle(&mut core, &revoke_id, Value::Click);
        assert!(matches!(
            &build(&core).unwrap().find("share:confirm:ok").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        assert!(handle(&mut core, "share:confirm:ok", Value::Click).is_empty());
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().any(|l| l.id == viewer && !l.revoked));
        assert!(revoke_link_with_notice(&mut core, BOARD, &viewer).unwrap().is_empty());
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().any(|l| l.id == viewer && !l.revoked));

        // Online: confirm OK revokes the link.
        core.sync.lan_fallback.remove(BOARD);
        handle(&mut core, "share:confirm:ok", Value::Click);
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().any(|l| l.id == viewer && l.revoked));
    }

    #[test]
    fn existing_link_expiry_and_password_rows_show_only_when_set_and_remove_clears() {
        let mut core = owner_core();
        access::create_link(&mut core, BOARD, Role::Viewer, false).unwrap();
        let viewer = access::record(&core, BOARD).unwrap().body.links.iter()
            .find(|l| l.role == Role::Viewer).unwrap().id.clone();
        core.setting_drafts.insert(link_role_key(BOARD), "viewer".into());
        core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());

        // Clear default 30-day expiry so neither expiry nor password is set: neither row appears.
        access::set_link_expiry(&mut core, BOARD, &viewer, access::LinkExpiry::Never).unwrap();
        let tree = build(&core).unwrap();
        assert!(tree.find("share:rlink:view:expiry-row").is_none());
        assert!(tree.find("share:rlink:view:password-row").is_none());

        // Set expiry only: only expiry row shows, Remove clears it.
        access::set_link_expiry(&mut core, BOARD, &viewer, access::LinkExpiry::Days7).unwrap();
        let tree = build(&core).unwrap();
        assert!(shown(&tree, "share:rlink:view:expiry-text").starts_with("Link expires "));
        assert!(tree.find("share:rlink:view:password-row").is_none());
        handle(&mut core, "share:rlink:view:expiry:clear", Value::Click);
        assert!(access::record(&core, BOARD).unwrap().body.links.iter().find(|l| l.id == viewer).unwrap().expires_ms.is_none());
        assert!(build(&core).unwrap().find("share:rlink:view:expiry-row").is_none());

        // Set password only: only password row shows, Remove clears it.
        access::set_link_password(&mut core, BOARD, &viewer, Some("secret")).unwrap();
        let tree = build(&core).unwrap();
        assert!(tree.find("share:rlink:view:expiry-row").is_none());
        assert_eq!(shown(&tree, "share:rlink:view:password-text"), "Link has a password");
        handle(&mut core, "share:rlink:view:password:clear", Value::Click);
        assert!(!access::record(&core, BOARD).unwrap().body.links.iter().find(|l| l.id == viewer).unwrap().has_password);
        assert!(build(&core).unwrap().find("share:rlink:view:password-row").is_none());
    }

    #[test]
    fn link_meta_clear_buttons_disabled_and_refuse_offline() {
        let mut core = owner_core();
        access::create_link(&mut core, BOARD, Role::Viewer, false).unwrap();
        access::create_link(&mut core, BOARD, Role::Editor, false).unwrap();
        let record = access::record(&core, BOARD).unwrap();
        let viewer = record.body.links.iter().find(|l| l.role == Role::Viewer).unwrap().id.clone();
        let editor = record.body.links.iter().find(|l| l.role == Role::Editor).unwrap().id.clone();
        for id in [&viewer, &editor] {
            access::set_link_expiry(&mut core, BOARD, id, access::LinkExpiry::Days7).unwrap();
            access::set_link_password(&mut core, BOARD, id, Some("secret")).unwrap();
        }
        core.setting_drafts.insert(link_role_key(BOARD), "editor".into());
        core.setting_drafts.insert(ADVANCED_KEY.into(), "open".into());

        let buttons = [
            "share:rlink:edit:expiry:clear".to_owned(),
            "share:rlink:edit:password:clear".to_owned(),
            format!("share:link:{viewer}:expiry:clear"),
            format!("share:link:{viewer}:password:clear"),
        ];
        let link_of = |core: &Core, id: &str| {
            access::record(core, BOARD).unwrap().body.links.into_iter().find(|l| l.id == id).unwrap()
        };

        core.sync.lan_fallback.insert(BOARD.into());
        let tree = build(&core).unwrap();
        for id in &buttons {
            assert!(
                matches!(&tree.find(id).unwrap().widget, Widget::ActionButton { disabled: true, .. }),
                "{id} should be disabled offline"
            );
            assert!(handle(&mut core, id, Value::Click).is_empty(), "{id} should refuse offline");
        }
        for id in [&viewer, &editor] {
            let link = link_of(&core, id);
            assert!(link.expires_ms.is_some());
            assert!(link.has_password);
        }

        core.sync.lan_fallback.remove(BOARD);
        let tree = build(&core).unwrap();
        for id in &buttons {
            assert!(
                matches!(&tree.find(id).unwrap().widget, Widget::ActionButton { disabled: false, .. }),
                "{id} should be enabled online"
            );
            handle(&mut core, id, Value::Click);
        }
        for id in [&viewer, &editor] {
            let link = link_of(&core, id);
            assert!(link.expires_ms.is_none());
            assert!(!link.has_password);
        }
    }

    #[test]
    fn role_links_create_copy_and_revoke() {
        let mut core = owner_core();
        let now = core.device.now_ms();
        for slug in ["comment", "edit"] {
            assert!(copied(&handle(&mut core, &format!("share:rlink:{slug}:copy"), Value::Click)).is_some());
        }
        let record = access::record(&core, BOARD).unwrap();
        let ttl = |role| record.body.links.iter().find(|l| l.role == role).unwrap().expires_ms.unwrap() - now;
        assert_eq!((ttl(Role::Commenter), ttl(Role::Editor)), (30 * DAY_MS, 7 * DAY_MS));
        handle(&mut core, "share:rlink:comment:approval", Value::Bool(true));
        let link_of = |core: &Core, role| access::record(core, BOARD).unwrap().body.links.into_iter().find(|l| l.role == role).unwrap();
        assert!(link_of(&core, Role::Commenter).approval);
        handle(&mut core, "share:rlink:comment:revoke", Value::Click);
        assert!(link_of(&core, Role::Commenter).revoked);
        assert_eq!(core.sync.toasts.items.last().unwrap().title, "Link turned off");
    }

    #[test]
    fn guests_show_their_link_and_expire_while_revoking_keeps_them() {
        let (mut owner, guest) = joined_guest(Role::Viewer);
        let node = guest.device.node_id();
        let tree = build(&owner).unwrap();
        assert!(matches!(
            &tree.find(&format!("share:guest:{node}:kind")).unwrap().widget,
            Widget::Text { text, .. } if text == "Joined with a link"
        ));

        handle(&mut owner, &format!("share:guest:{node}:role"), Value::Text(EXPIRY_OPT.into()));
        handle(&mut owner, &format!("share:guest:{node}:expiry"), Value::Text("7d".into()));
        let now = owner.device.now_ms();
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests[0].expires_ms, Some(now + 7 * DAY_MS));
        assert_eq!(select_value(&build(&owner).unwrap(), &format!("share:guest:{node}:expiry")), "7d");
        handle(&mut owner, &format!("share:guest:{node}:role"), Value::Text("commenter".into()));
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests[0].role, Role::Commenter);

        handle(&mut owner, "share:rlink:view:revoke", Value::Click);
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests.len(), 1, "revoking keeps joined guests");
        assert_eq!(owner.sync.toasts.items.last().unwrap().body, "Existing guests keep access.");
        handle(&mut owner, &format!("share:guest:{node}:remove"), Value::Click);
        assert!(access::record(&owner, BOARD).unwrap().body.guests.is_empty());
    }

    #[test]
    fn member_expiry_and_commenter_role_are_selectable() {
        let mut core = owner_core();
        let id = "share:member:peer@example.com";
        handle(&mut core, &format!("{id}:role"), Value::Text(EXPIRY_OPT.into()));
        assert_eq!(select_value(&build(&core).unwrap(), &format!("{id}:expiry")), "none");
        handle(&mut core, &format!("{id}:expiry"), Value::Text("30d".into()));
        let now = core.device.now_ms();
        assert_eq!(access::record(&core, BOARD).unwrap().body.members[1].expires_ms, Some(now + 30 * DAY_MS));
        handle(&mut core, &format!("{id}:role"), Value::Text("commenter".into()));
        assert_eq!(access::record(&core, BOARD).unwrap().body.members[1].role, Role::Commenter);
        assert_eq!(select_value(&build(&core).unwrap(), &format!("{id}:role")), "commenter");
        handle(&mut core, &format!("{id}:expiry"), Value::Text("none".into()));
        assert_eq!(access::record(&core, BOARD).unwrap().body.members[1].expires_ms, None);
    }

    #[test]
    fn workspace_domain_rows_add_change_and_remove() {
        let mut core = owner_core();
        let rules = |core: &Core| access::record(core, BOARD).unwrap().body.domains;
        assert!(build(&core).unwrap().find("share:domain:quick").is_none(), "no signed-in Workspace domain");
        core.access.local_hd = Some("example.com".into());
        assert_eq!(select_value(&build(&core).unwrap(), "share:domain:quick:role"), "off");
        for (choice, role) in [("commenter", Role::Commenter), ("editor", Role::Editor)] {
            handle(&mut core, "share:domain:quick:role", Value::Text(choice.into()));
            assert_eq!(rules(&core)[0].role, role);
        }
        handle(&mut core, "share:domain:quick:role", Value::Text("off".into()));
        assert!(rules(&core).is_empty());

        handle(&mut core, "share:domain:input", Value::Text("Acme.io".into()));
        handle(&mut core, "share:domain:role", Value::Text("editor".into()));
        handle(&mut core, "share:domain:add", Value::Click);
        assert_eq!((rules(&core)[0].domain.as_str(), rules(&core)[0].role), ("acme.io", Role::Editor));
        assert_eq!(select_value(&build(&core).unwrap(), "share:domain:rule:acme.io:role"), "editor");
        handle(&mut core, "share:domain:rule:acme.io:role", Value::Text("off".into()));
        assert!(rules(&core).is_empty());
    }

    #[test]
    fn password_prompt_and_signed_out_link_route_to_the_right_cards() {
        let mut guest = access_core(8);
        guest.board_id = Some(BOARD.into());
        guest.dialog = Some(Panel::Share);
        guest.access.pending.insert(BOARD.into(), Pending {
            owner: "owner-node".into(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false,
            grant: Some(("l1".into(), "secret".into())),
        });
        assert!(build(&guest).unwrap().find("share:password").is_none());
        guest.access.password_required.insert(BOARD.into(), "l1".into());
        guest.access.password_error.insert(BOARD.into(), "Wrong password. Try again.".into());
        let tree = build(&guest).unwrap();
        assert!(tree.find("share:password:input").is_some() && tree.find("share:password:error").is_some());
        assert!(matches!(&tree.find("share:password:submit").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        handle(&mut guest, "share:password:input", Value::Text("hunter2".into()));
        assert!(matches!(&build(&guest).unwrap().find("share:password:submit").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        handle(&mut guest, "share:password:submit", Value::Click);
        assert!(guest.access.password_required.get(BOARD).is_none(), "the join was retried");
        assert!(build(&guest).unwrap().find("share:password:input").is_none());

        // A signed-out `#t=` session shows the sign-in card, not guest waiting.
        guest.auth.user = None;
        guest.access.resume_link = Some("https://miref.e18.us/b/#t=x".into());
        let tree = build(&guest).unwrap();
        assert!(tree.find("share:sign-in").is_some() && tree.find("share:waiting").is_none());
    }

    #[test]
    fn viewer_and_commenter_request_edit_access_and_the_owner_approves() {
        for role in [Role::Viewer, Role::Commenter] {
            let (mut owner, mut guest) = joined_guest(role);
            let node = guest.device.node_id();
            guest.dialog = Some(Panel::Share);
            let tree = build(&guest).unwrap();
            assert!(matches!(&tree.find("share:request-edit").unwrap().widget,
                Widget::ActionButton { label, disabled: false, .. } if label == "Ask to edit"));
            assert_eq!(shown(&tree, "share:my-role"), format!("Your access: {}", role_label(role)));
            for id in ["share:copy", "share:more", "share:invite", "share:status-row"] {
                assert!(tree.find(id).is_none(), "a member has no {id}");
            }
            assert!(!access::can_write(&guest, BOARD, &node));

            let fx = handle(&mut guest, "share:request-edit", Value::Click);
            deliver(&mut guest, &mut owner, &fx);
            let tree = build(&guest).unwrap();
            assert!(tree.find("share:request-edit").is_none() && shown(&tree, "share:request-edit:sent") == "Edit access requested");

            let tree = build(&owner).unwrap();
            let req = format!("share:request:{node}");
            assert!(matches!(&tree.find(&format!("{req}:email")).unwrap().widget,
                Widget::Text { text, .. } if text == "Wants to edit"));
            assert!(matches!(&tree.find(&format!("{req}:approve")).unwrap().widget,
                Widget::ActionButton { label, .. } if label == "Approve"));
            assert!(tree.find(&format!("{req}:deny")).is_some());
            let fx = handle(&mut owner, &format!("{req}:approve"), Value::Click);
            deliver(&mut owner, &mut guest, &fx);
            assert!(access::can_write(&guest, BOARD, &node));
            assert!(build(&guest).unwrap().find("share:request-edit").is_none());
        }
    }

    #[test]
    fn a_member_sees_a_disconnect_and_can_reconnect() {
        let (_, mut guest) = joined_guest(Role::Viewer);
        guest.dialog = Some(Panel::Share);
        assert_eq!(shown(&build(&guest).unwrap(), "share:stop"), "Disconnect");
        handle(&mut guest, "share:stop", Value::Click);
        assert_eq!(status_line(&guest).0, "Disconnected");
        let tree = build(&guest).unwrap();
        assert_eq!(shown(&tree, "share:start"), "Reconnect");
        assert!(shown(&tree, "share:invite-hint").ends_with("can invite people."));
        handle(&mut guest, "share:start", Value::Click);
        assert!(guest.sync.sessions.contains_key(BOARD));
    }

    #[test]
    fn owner_can_decline_an_edit_access_request() {
        let (mut owner, mut guest) = joined_guest(Role::Viewer);
        let node = guest.device.node_id();
        let fx = handle(&mut guest, "share:request-edit", Value::Click);
        deliver(&mut guest, &mut owner, &fx);
        let fx = handle(&mut owner, &format!("share:request:{node}:deny"), Value::Click);
        deliver(&mut owner, &mut guest, &fx);
        assert!(!access::can_write(&guest, BOARD, &node));
        assert!(!owner.access.requests.get(BOARD).is_some_and(|r| r.contains_key(&node)));
    }

    #[test]
    fn activity_lists_verified_access_changes_when_opened() {
        let mut core = owner_core();
        handle(&mut core, "share:rlink:view:copy", Value::Click);
        let rev = access::activity(&core, BOARD).first().unwrap().rev;
        assert!(build(&core).unwrap().find(&format!("share:activity:{rev}:summary")).is_none(), "collapsed");
        handle(&mut core, "share:activity:open", Value::Click);
        assert!(build(&core).unwrap().find(&format!("share:activity:{rev}:summary")).is_some());
        handle(&mut core, "share:activity:back", Value::Click);
        assert!(build(&core).unwrap().find(&format!("share:activity:{rev}:summary")).is_none());
    }

    #[test]
    fn utc_date_formats_civil_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_000_100_000 + 20_000 * DAY_MS), "2024-10-15");
    }

    #[test]
    fn locale_date_matches_active_language() {
        // 2027-01-18T00:00:00Z = 20_836 days after 1970-01-01
        let jan_18_2027 = 20_836 * DAY_MS;
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(locale_date(jan_18_2027), "Jan 18, 2027");
        crate::i18n::set_lang(crate::i18n::Lang::Vi);
        assert_eq!(locale_date(jan_18_2027), "18/01/2027");
        crate::i18n::set_lang(crate::i18n::Lang::En);
    }

    // ---------- the account key is not a recovery key; an uninvited board is only saved online ----------

    fn account_public(board: &str) -> String {
        ref_keep::account::board_key(&[9; 32], board).verifying_key().as_bytes().iter()
            .map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn the_account_entry_in_recovery_is_not_a_user_recovery_key() {
        let mut core = access_core(7);
        let record = shared(&mut core, &access_core(9).device.node_id(), Role::Editor);
        core.auth.account_key = Some(crate::auth::AccountKey { key: [9; 32], key_gen: 1 });
        let mut record = record;
        record.body.recovery = vec![account_public(KB)];
        assert!(!user_recovery_in(&core, &record), "the account entry is the app's, not the user's");
        let tree = build_ownership(&core, &record, true).unwrap();
        assert_eq!(
            shown(&tree, "share:recovery:help"),
            "Save a key to recover this board."
        );

        record.body.recovery.push("ab".repeat(32));
        assert!(user_recovery_in(&core, &record));
        let tree = build_ownership(&core, &record, true).unwrap();
        assert_eq!(
            shown(&tree, "share:recovery:help"),
            "A new key replaces the old key."
        );
    }

    #[test]
    fn a_board_with_only_its_owner_and_no_links_reads_saved_online() {
        let mut core = online_owner();
        let me = core.device.node_id();
        core.auth.user.as_mut().unwrap().email = "x@example.com".into();
        core.access.records.insert(KB.into(), crate::access::tests::forged_owner_record(7, &me));
        assert_eq!(access::record(&core, KB).expect("the record verifies").body.members.len(), 1);
        assert!(saved_online_only(&core, KB));
        kept(&mut core);
        assert_eq!(status_line(&core), ("Saved online".into(), BadgeTone::Live, Some("share:status:turn-off".into())));
    }
}
