//! The Share dialog: signed-out, owner/member management, and guest waiting (`31`/`32`/`33`).
use crate::access::{self, Role};
use crate::i18n::{tr, trf};
use crate::keep::{self, KeepStatus};
use crate::panels::toasts;
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{auth, settings, sync, Core, Effect};

const KEEP_OFF_CONFIRM_KEY: &str = ":share:keep-off-confirm";
const KEEP_FIRST_LINK_KEY: &str = ":share:keep-first-link";
const KEEP_FIRST_LINK_CHOICE_KEY: &str = ":share:keep-first-link-choice";

fn clear_keep_prompts(core: &mut Core) {
    core.setting_drafts.remove(KEEP_OFF_CONFIRM_KEY);
    core.setting_drafts.remove(KEEP_FIRST_LINK_KEY);
    core.setting_drafts.remove(KEEP_FIRST_LINK_CHOICE_KEY);
    core.setting_drafts.remove(KEEP_FIRST_LINK_ROLE_KEY);
    core.setting_drafts.remove(JOIN_PASSWORD_KEY);
    for slug in ["view", "comment", "edit"] {
        core.setting_drafts.remove(&format!(":share:pw:{slug}"));
    }
}

fn keep_default_choice(core: &Core) -> &str {
    match core.settings.get("keepDefault") {
        Some(settings::Value::Text(v)) => v.as_str(),
        _ => "ask",
    }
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
            toasts::push_error(core, tr("Share error"), msg.clone());
            vec![Effect::Error(msg), Effect::View]
        }
    }
}

/// Civil date `YYYY-MM-DD` (UTC) for a Unix-millisecond timestamp.
fn utc_date(ms: u64) -> String {
    let z = (ms / DAY_MS) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn role_label(role: Role) -> std::borrow::Cow<'static, str> {
    match role {
        Role::Owner => tr("Owner"),
        Role::Manager => tr("Can manage"),
        Role::Editor => tr("Can edit"),
        Role::Viewer => tr("Can view"),
        Role::Commenter => tr("Can comment"),
    }
}

fn days_left(now: u64, until: u64) -> String {
    let days = until.saturating_sub(now).div_ceil(24 * 3600 * 1000);
    if days <= 1 { tr("Expires within a day").into_owned() } else { trf("Expires in {days} days", &[("days", &days.to_string())]) }
}

fn target_board(core: &Core) -> Option<&str> {
    core.access.share_board.as_deref().or(core.board_id.as_deref())
}

pub(crate) fn link_for(core: &Core, id: &str) -> Option<String> {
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
    link_for(core, target_board(core)?)
}

fn privacy_row(id: &str, icon: &str, title: &str, body: &str) -> Node {
    Node::with(
        id,
        Widget::Row { gap: theme::SPACE_11 },
        vec![
            Node::leaf(
                format!("{id}:icon"),
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some(icon.into()),
                    dot: false,
                },
            ),
            Node::with(
                format!("{id}:copy"),
                Widget::Stack { gap: theme::SPACE_2 },
                vec![text(&format!("{id}:title"), title), muted(&format!("{id}:body"), body)],
            ),
        ],
    )
}

fn build_signed_out(core: &Core, subtitle: Option<String>) -> Node {
    let mut children = Vec::new();
    if let Some(sub) = subtitle {
        children.push(muted("share:subtitle", sub));
    }
    let unconfigured = core.auth.configured == Some(false);
    let mut signin_children = vec![
        Node::leaf(
            "share:signin-icon",
            Widget::Badge {
                label: String::new(),
                tone: BadgeTone::Neutral,
                icon: Some("user-plus.svg".into()),
                dot: false,
            },
        ),
        text("share:identity", tr("Sign in to share or join boards")),
        muted(
            "share:identity-help",
            if unconfigured {
                tr(auth::UNCONFIGURED_MSG)
            } else {
                tr("Your Google name and email show who owns a board and who changed it. \
                    Sign-in opens in your browser and returns here automatically.")
            },
        ),
        action_btn(
            "share:sign-in",
            &tr("Sign in with Google"),
            Some("sign-in.svg"),
            ButtonKind::Gold,
            core.auth.busy || unconfigured,
        ),
    ];
    if core.auth.busy {
        signin_children.push(action_btn("share:sign-in:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false));
    }
    children.push(Node::with(
        "share:signin-card",
        Widget::Stack { gap: theme::SPACE_12 },
        signin_children,
    ));
    children.push(Node::with(
        "share:privacy",
        Widget::Stack { gap: theme::SPACE_10 },
        vec![
            privacy_row(
                "share:privacy:access",
                "shield-check.svg",
                &tr("Owner-controlled access"),
                &tr("Choose who can edit and who can only view. Approve or decline every join request."),
            ),
            privacy_row(
                "share:privacy:sync",
                "lan-wifi.svg",
                &tr("Direct peer-to-peer sync"),
                &tr("Images and edits travel directly between teammates on your studio network without cloud storage."),
            ),
            privacy_row(
                "share:privacy:history",
                "save.svg",
                &tr("Local-first history"),
                &tr("Your board and version history stay saved on this device even when sharing is turned off."),
            ),
        ],
    ));
    let sync_err = target_board(core)
        .and_then(|id| sync::board_error(core, id))
        .or_else(|| (target_board(core).is_none() && !core.sync.last_error.is_empty()).then_some(core.sync.last_error.as_str()));
    if let Some(err) = sync_err {
        children.push(Node::leaf(
            "share:sync-error",
            Widget::Text { text: err.to_owned(), tone: Tone::Error },
        ));
    }

    if !core.auth.error.is_empty() {
        children.push(Node::leaf(
            "share:error",
            Widget::Text { text: core.auth.error.clone(), tone: Tone::Error },
        ));
    }
    children.push(Node::leaf("share:foot-divider", Widget::Divider));
    children.push(Node::with(
        "share:foot",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            muted("share:foot-note", tr("Sign in to share or join boards.")),
            action_btn("share:recovery:use", &tr("Use recovery key…"), None, ButtonKind::Ghost, false),
            action_btn("share:done", &tr("Done"), None, ButtonKind::Surface, false),
        ],
    ));
    Node::with("share", Widget::Dialog { title: tr("Share board").into_owned() }, children)
}

fn build_guest_waiting(core: &Core, board_id: &str) -> Node {
    let subtitle = access::board_title(core, board_id);
    let pending = core.access.pending.get(board_id);
    let awaiting_approval = pending.is_some_and(|p| p.waiting_for_approval(core.device.now_ms()));
    let owner_info = access::owner_info(core, board_id).or_else(|| {
        pending.and_then(|p| core.sync.sessions.get(board_id)?.peers.get(&p.owner))
            .map(|user| (access::display_name(&user.name, &user.email), user.email.clone()))
    });

    let heading = if core.access.password_required.contains_key(board_id) {
        tr("This link is password protected").into_owned()
    } else if let Some(notice) = core.access.notice.get(board_id) {
        notice.clone()
    } else if keep::link_refused(core, board_id) {
        tr("This invite link no longer works. Ask for a new one.").into_owned()
    } else if pending.is_some_and(|p| access::is_unreachable(core, p)) {
        tr("The board owner is unreachable. Ask them to open MiRef, then reopen the invite link.").into_owned()
    } else if awaiting_approval {
        tr("Waiting for the board owner to let you in").into_owned()
    } else {
        tr("Connecting").into_owned()
    };
    // A viewer cannot leave for another board; once the request ended it can only reopen a link.
    let viewer = !core.caps.library;
    let mut copy = vec![text("share:waiting", heading)];
    if core.access.password_required.contains_key(board_id) {
        // The password prompt supplies the next step.
    } else if viewer && pending.is_none() {
        copy.push(muted("share:waiting-detail", tr("Ask the board owner for a new invite link.")));
    } else if awaiting_approval {
        let detail = match &owner_info {
            Some((owner_name, _)) => trf("The board opens here as soon as {owner} approves your request.", &[("owner", owner_name)]),
            None => tr("The board opens here as soon as the board owner approves your request.").into_owned(),
        };
        copy.push(muted("share:waiting-detail", detail));
    }

    let mut wait_children = vec![Node::with(
        "share:wait-head",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "share:wait-icon",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some("hourglass.svg".into()),
                    dot: false,
                },
            ),
            Node::with(
                "share:wait-copy",
                Widget::Stack { gap: theme::SPACE_2 },
                copy,
            ),
        ],
    )];

    if let Some(p) = pending.filter(|_| !core.access.password_required.contains_key(board_id)) {
        let via_relay = sync::uses_relay(core, Some(board_id));
        let (status_left, status_right, tone) = if p.asked_at.is_some() {
            (
                if via_relay { tr("Connected to owner via relay") } else { tr("Connected to owner on local network") },
                awaiting_approval.then(|| tr("Request sent")),
                BadgeTone::Live,
            )
        } else if access::is_unreachable(core, p) {
            (
                if via_relay { tr("Owner unreachable via relay") } else { tr("Owner unreachable on local network") },
                Some(tr("Unreachable")),
                BadgeTone::Warn,
            )
        } else {
            (
                if via_relay { tr("Connecting to owner via relay…") } else { tr("Connecting to owner on local network…") },
                None,
                BadgeTone::Neutral,
            )
        };
        let mut status = vec![Node::leaf(
            "share:wait-status:left",
            Widget::Badge { label: status_left.into_owned(), tone, icon: None, dot: true },
        )];
        if let Some(label) = status_right {
            status.push(muted("share:wait-status:right", label));
        }
        wait_children.push(Node::with(
            "share:wait-status",
            Widget::Row { gap: theme::SPACE_10 },
            status,
        ));
    }

    let mut children = vec![
        muted("share:subtitle", subtitle),
        Node::with("share:wait-card", Widget::Stack { gap: theme::SPACE_10 }, wait_children),
    ];

    if core.access.password_required.contains_key(board_id) {
        let typed = draft(core, JOIN_PASSWORD_KEY);
        let mut prompt = vec![
            text("share:password:title", tr("This link is password protected")),
            muted("share:password:help", tr("Enter the password the person who shared it gave you.")),
            field("share:password:input", typed, &tr("Password"), 128),
        ];
        if let Some(err) = core.access.password_error.get(board_id) {
            let message = if err == "Wrong password. Try again." { tr("Wrong password. Try again.").into_owned() } else { err.clone() };
            prompt.push(Node::leaf("share:password:error", Widget::Text { text: message, tone: Tone::Error }));
        }
        prompt.push(action_btn("share:password:submit", &tr("Join"), None, ButtonKind::Gold, typed.trim().is_empty()));
        children.push(Node::with("share:password", Widget::Stack { gap: theme::SPACE_8 }, prompt));
    }

    if let Some(user) = &core.auth.user {
        let display_name = access::display_name(&user.name, &user.email);
        let mut account_row = vec![
            Node::leaf(
                "share:account:avatar",
                Widget::Avatar {
                    initials: access::initials(&user.name, &user.email),
                    peer_index: 4,
                    medium: true,
                    online: None,
                    image: core.avatar_image(&user.picture),
                },
            ),
            Node::with(
                "share:account:info",
                Widget::Stack { gap: theme::SPACE_1 },
                vec![text("share:account:name", display_name), muted("share:account:email", &user.email)],
            ),
            Node::leaf(
                "share:account:tag",
                Widget::Badge {
                    label: tr("Signed in with Google").into_owned(),
                    tone: BadgeTone::Neutral,
                    icon: None,
                    dot: false,
                },
            ),
        ];
        if !core.caps.library {
            account_row.push(action_btn("share:sign-out", &tr("Sign out"), None, ButtonKind::Ghost, core.auth.busy));
        }
        children.push(Node::with(
            "share:account",
            Widget::Row { gap: theme::SPACE_11 },
            account_row,
        ));
    }

    let hint = match &owner_info {
        Some((owner_name, owner_email)) if viewer => trf(
            "Only {owner} ({email}) can invite people or change access for this board.",
            &[("owner", owner_name), ("email", owner_email)],
        ),
        None if viewer => tr("Only the board owner can invite people or change access for this board.").into_owned(),
        Some((owner_name, owner_email)) => trf(
            "Only {owner} ({email}) can invite people or change access for this board. \
             You can keep working on another board while waiting.",
            &[("owner", owner_name), ("email", owner_email)],
        ),
        None => tr("Only the board owner can invite people or change access for this board. \
            You can keep working on another board while waiting.")
        .into_owned(),
    };
    children.push(muted("share:wait-hint", hint));

    let sync_err = sync::board_error(core, board_id);
    if let Some(err) = sync_err {
        children.push(Node::leaf(
            "share:sync-error",
            Widget::Text { text: err.to_owned(), tone: Tone::Error },
        ));
    }

    if !core.auth.error.is_empty() {
        children.push(Node::leaf(
            "share:error",
            Widget::Text { text: core.auth.error.clone(), tone: Tone::Error },
        ));
    }

    let mut foot = Vec::new();
    if pending.is_some() || !viewer {
        let cancel = if awaiting_approval { tr("Cancel request") } else { tr("Cancel") };
        foot.push(action_btn("share:cancel-request", &cancel, None, ButtonKind::DangerQuiet, false));
    }
    if !viewer {
        foot.push(action_btn("share:keep-waiting", &tr("Keep waiting in background"), None, ButtonKind::Gold, false));
    }
    if !foot.is_empty() {
        children.push(Node::leaf("share:foot-divider", Widget::Divider));
        children.push(Node::with("share:foot", Widget::Row { gap: theme::SPACE_12 }, foot));
    }
    Node::with("share", Widget::Dialog { title: tr("Joining shared board").into_owned() }, children)
}

fn build_owner_or_member(core: &Core, subtitle: Option<String>) -> Node {
    let mut children = Vec::new();
    if let Some(sub) = subtitle {
        children.push(muted("share:subtitle", sub));
    }
    let board_id = target_board(core);
    let session = board_id.and_then(|id| core.sync.sessions.get(id));

    // Section 1: Board link
    let mut link_head = vec![muted("share:link-label", tr("Board link"))];
    if session.is_some() {
        link_head.push(Node::leaf(
            "share:live-badge",
            Widget::Badge {
                label: tr("Sharing active").into_owned(),
                tone: BadgeTone::Live,
                icon: None,
                dot: true,
            },
        ));
    }
    let mut link_band = vec![Node::with("share:link-head", Widget::Row { gap: theme::SPACE_8 }, link_head)];
    if let Some(url) = link(core) {
        let via_relay = sync::uses_relay(core, board_id);
        let board_err = board_id.and_then(|id| sync::board_error(core, id));
        let has_ticket = board_id.and_then(|id| sync::ticket_for(core, id)).is_some();
        let owner_waiting_ticket = session.is_some()
            && via_relay
            && !has_ticket
            && board_err.is_none()
            && board_id.and_then(|id| access::record(core, id)).is_some_and(|r| r.body.owner_node == core.device.node_id());
        link_band.push(Node::with(
            "share:link-row",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    "share:link",
                    Widget::Field {
                        label: String::new(),
                        value: url,
                        placeholder: String::new(),
                        max_len: 4096,
                        error: String::new(),
                        disabled: true,
                    },
                ),
                action_btn("share:copy", &tr("Copy invite link"), Some("duplicate.svg"), ButtonKind::Gold, owner_waiting_ticket),
            ],
        ));
        if let Some(sess) = session {
            let connected = sess.peers.len();
            let count_s = connected.to_string();
            let (status, tone) = if owner_waiting_ticket {
                (tr("Connecting to relay…").into_owned(), BadgeTone::Neutral)
            } else if via_relay {
                let text = if connected == 1 {
                    tr("Sharing via internet relay. 1 other person is connected.").into_owned()
                } else {
                    trf("Sharing via internet relay. {count} other people are connected.", &[("count", &count_s)])
                };
                (text, BadgeTone::Live)
            } else {
                let text = if connected == 1 {
                    tr("Sharing is on. 1 other person is connected.").into_owned()
                } else {
                    trf("Sharing is on. {count} other people are connected.", &[("count", &count_s)])
                };
                (text, BadgeTone::Live)
            };
            link_band.push(Node::leaf(
                "share:status",
                Widget::Badge { label: status, tone, icon: None, dot: true },
            ));
        } else {
            link_band.push(Node::with(
                "share:status-row",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    muted("share:status", tr("Sharing is off.")),
                    action_btn("share:start", &tr("Share board"), None, ButtonKind::Surface, core.auth.busy),
                ],
            ));
        }
    } else {
        link_band.push(action_btn(
            "share:start",
            &tr("Share board"),
            Some("user-plus.svg"),
            ButtonKind::Gold,
            core.auth.busy || board_id.is_none(),
        ));
    }
    children.push(Node::with("share:link-band", Widget::Stack { gap: theme::SPACE_8 }, link_band));

    if let Some(id) = board_id {
        if let Some(waiting) = access::waiting_text(core, id) {
            children.push(muted("share:waiting", waiting));
        }
        if let Some(record) = access::record(core, id) {
            let me = core.device.node_id();
            let manage = access::can_manage(&record, &me);
            let owner = access::is_owner(&record, &me);
            let my_email = core.auth.user.as_ref().map(|u| u.email.as_str()).unwrap_or("");

            if let Some(keep_node) = build_keep(core, id, owner) {
                children.push(keep_node);
            }
            if can_request_edit(core) {
                let sent = core.access.upgrade_pending.contains_key(id);
                children.push(action_btn(
                    "share:request-edit",
                    &if sent { tr("Edit access requested") } else { tr("Request edit access") },
                    None,
                    ButtonKind::Surface,
                    sent,
                ));
            }

            // Section 2: Asking to join (owner only, shown above People with access as in demo 32)
            if manage && let Some(requests) = core.access.requests.get(id) && !requests.is_empty() {
                let req_count = requests.len().to_string();
                let mut pending = vec![muted("share:requests:count", trf("{count} waiting", &[("count", &req_count)]))];
                for (idx, request) in requests.values().enumerate() {
                    let prefix = format!("share:request:{}", request.node);
                    let display = access::display_name(&request.user.name, &request.user.email);
                    let meta = core.access.request_meta.get(id).and_then(|m| m.get(&request.node));
                    let upgrade = meta.is_some_and(|m| m.upgrade);
                    let detail = if upgrade {
                        tr("Asked for edit access").into_owned()
                    } else if request.verified { request.user.email.clone() } else { tr("Guest from an invite link").into_owned() };
                    let selected_role = core.access.request_roles.get(&request.node).copied()
                        .or_else(|| meta.filter(|m| m.upgrade).map(|m| m.requested_role))
                        .unwrap_or(Role::Editor);
                    pending.push(Node::with(
                        &prefix,
                        Widget::Row { gap: theme::SPACE_10 },
                        vec![
                            Node::leaf(
                                format!("{prefix}:avatar"),
                                Widget::Avatar {
                                    initials: access::initials(&request.user.name, &request.user.email),
                                    peer_index: ((4 + idx) % 5) as u8,
                                    medium: true,
                                    online: None,
                                    image: core.avatar_image(&request.user.picture),
                                },
                            ),
                            Node::with(
                                format!("{prefix}:info"),
                                Widget::Stack { gap: theme::SPACE_1 },
                                vec![
                                    text(&format!("{prefix}:name"), display),
                                    muted(&format!("{prefix}:email"), detail),
                                ],
                            ),
                            Node::with(
                                format!("{prefix}:controls"),
                                Widget::Row { gap: theme::SPACE_6 },
                                vec![
                                    role_select(&format!("{prefix}:role"), selected_role, owner && request.verified),
                                    action_btn(&format!("{prefix}:deny"), &tr("Decline"), None, ButtonKind::Ghost, false),
                                    action_btn(
                                        &format!("{prefix}:approve"),
                                        &if upgrade { tr("Approve") } else { tr("Let in") },
                                        None,
                                        ButtonKind::Surface,
                                        false,
                                    ),
                                ],
                            ),
                        ],
                    ));
                }
                children.push(Node::with(
                    "share:requests",
                    Widget::Group { title: tr("Asking to join").into_owned() },
                    pending,
                ));
            }

            // Section 3: People with access + Invite form
            let count_label = if record.body.members.len() == 1 {
                tr("1 member").into_owned()
            } else {
                let n = record.body.members.len().to_string();
                trf("{count} members", &[("count", &n)])
            };
            let mut members = vec![muted("share:members:count", count_label)];
            for (idx, member) in record.body.members.iter().enumerate() {
                let prefix = format!("share:member:{}", member.email);
                let is_me = !my_email.is_empty() && member.email.eq_ignore_ascii_case(my_email);
                let base_name = access::display_name(&member.name, &member.email);
                let shown_name = if is_me { trf("{name} (you)", &[("name", &base_name)]) } else { base_name.clone() };
                let online = member.nodes.iter().any(|node| {
                    node == &me || session.is_some_and(|sess| sess.peers.contains_key(node))
                });
                let mut row = vec![
                    Node::leaf(
                        format!("{prefix}:avatar"),
                        Widget::Avatar {
                            initials: access::initials(&member.name, &member.email),
                            peer_index: (idx % 5) as u8,
                            medium: true,
                            online: Some(online),
                            image: core.avatar_image(&member.picture),
                        },
                    ),
                    Node::with(
                        format!("{prefix}:info"),
                        Widget::Stack { gap: theme::SPACE_1 },
                        vec![
                            text(&format!("{prefix}:name"), shown_name),
                            muted(&format!("{prefix}:email"), &member.email),
                        ],
                    ),
                ];
                if member.role == Role::Owner {
                    row.push(muted(&format!("{prefix}:role"), tr("Owner")));
                } else if manage && (owner || member.role != Role::Manager) {
                    row.push(Node::with(
                        format!("{prefix}:controls"),
                        Widget::Row { gap: theme::SPACE_6 },
                        vec![
                            role_select(&format!("{prefix}:role"), member.role, owner),
                            expiry_select(&format!("{prefix}:expiry"), core.device.now_ms(), member.expires_ms, &tr("No expiry"), "none"),
                            Node::leaf(
                                format!("{prefix}:remove"),
                                Widget::IconButton {
                                    icon: "user-minus.svg".into(),
                                    tooltip: trf("Remove {name}", &[("name", &base_name)]),
                                    selected: false,
                                    disabled: false,
                                },
                            ),
                        ],
                    ));
                } else {
                    let role_text = role_label(member.role);
                    row.push(muted(&format!("{prefix}:role"), role_text));
                }
                members.push(Node::with(prefix, Widget::Row { gap: theme::SPACE_10 }, row));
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
                        muted(&format!("{prefix}:kind"), trf(
                            "joined via {role} link · #{id}",
                            &[("role", &link_role_name(&record, guest)), ("id", &guest.link)],
                        )),
                    ]),
                ];
                if manage {
                    row.push(Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, vec![
                        role_select(&format!("{prefix}:role"), guest.role, false),
                        expiry_select(&format!("{prefix}:expiry"), core.device.now_ms(), guest.expires_ms, &tr("No expiry"), "none"),
                        Node::leaf(format!("{prefix}:remove"), Widget::IconButton {
                            icon: "user-minus.svg".into(),
                            tooltip: trf("Remove {name}", &[("name", guest_name)]),
                            selected: false,
                            disabled: false,
                        }),
                    ]));
                } else {
                    row.push(muted(&format!("{prefix}:role"), role_label(guest.role)));
                }
                members.push(Node::with(prefix, Widget::Row { gap: theme::SPACE_10 }, row));
            }
            if manage {
                members.push(Node::leaf("share:invite-divider", Widget::Divider));
                members.push(Node::with(
                    "share:invite-form",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        Node::leaf(
                            "share:invite-email",
                            Widget::Field {
                                label: String::new(),
                                value: core.access.invite_email.clone(),
                                placeholder: tr("Add by Google email").into_owned(),
                                max_len: 254,
                                error: String::new(),
                                disabled: false,
                            },
                        ),
                        role_select("share:invite-role", core.access.invite_role.unwrap_or(Role::Editor), owner),
                        action_btn(
                            "share:invite",
                            &tr("Add"),
                            None,
                            ButtonKind::Surface,
                            core.access.invite_email.trim().is_empty(),
                        ),
                    ],
                ));
            }
            children.push(Node::with(
                "share:members",
                Widget::Group { title: tr("People with access").into_owned() },
                members,
            ));
            if manage {
                children.push(build_links(core, id, &record, owner));
                children.push(build_domains(core, &record));
            }
            if let Some(node) = build_ownership(core, id, &record, owner) {
                children.push(node);
            }
            children.push(muted(
                "share:privacy-note",
                tr("Removing someone or revoking a link stops future updates and rotates the online encryption key. \
                    People keep any copy already downloaded to their device, and offline peers update when they reconnect."),
            ));
            children.push(build_activity(core, id));
        }
    }

    let sync_err = target_board(core)
        .and_then(|id| sync::board_error(core, id))
        .or_else(|| (target_board(core).is_none() && !core.sync.last_error.is_empty()).then_some(core.sync.last_error.as_str()));
    if let Some(err) = sync_err {
        children.push(Node::leaf(
            "share:sync-error",
            Widget::Text { text: err.to_owned(), tone: Tone::Error },
        ));
    }

    if !core.auth.error.is_empty() {
        let unconfigured = core.auth.configured == Some(false);
        let mut row = vec![Node::leaf(
            "share:error",
            Widget::Text { text: core.auth.error.clone(), tone: Tone::Error },
        )];
        if !unconfigured {
            row.push(action_btn(
                "share:retry",
                &tr("Retry"),
                Some("retry.svg"),
                ButtonKind::Surface,
                core.auth.busy,
            ));
        }
        children.push(Node::with("share:error-row", Widget::Row { gap: theme::SPACE_10 }, row));
    }

    children.push(Node::leaf("share:foot-divider", Widget::Divider));
    let mut foot = Vec::new();
    if session.is_some() {
        foot.push(action_btn("share:stop", &tr("Stop sharing"), None, ButtonKind::DangerQuiet, false));
    }
    foot.push(action_btn("share:done", &tr("Done"), None, ButtonKind::Surface, false));
    children.push(Node::with("share:foot", Widget::Row { gap: theme::SPACE_12 }, foot));

    Node::with("share", Widget::Dialog { title: tr("Share board").into_owned() }, children)
}

fn build_keep(core: &Core, board: &str, owner: bool) -> Option<Node> {
    let is_kept = keep::is_kept(core, board);
    if !keep::keeper_available(core) && !is_kept {
        return None;
    }
    let status = keep::status(core, board);
    let allowed = keep::allowed(core, board);
    let pending_access = is_kept && keep::access_pending(core, board);
    let img = keep::images(core, board);

    let (toggle_on, toggle_disabled, badge, desc, desc_tone) = match status {
        KeepStatus::Off => (
            false,
            false,
            if owner {
                None
            } else {
                Some((tr("Off").into_owned(), BadgeTone::Neutral, None))
            },
            tr("People with a link can open this board only while one of your devices is on.").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::LanOnly if !is_kept => (
            false,
            true,
            if owner {
                None
            } else {
                Some((tr("LAN only").into_owned(), BadgeTone::Neutral, Some("lan-wifi.svg")))
            },
            tr("Turn on Internet connection to keep this board online").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::LanOnly if pending_access => (
            true,
            true,
            Some((tr("LAN only").into_owned(), BadgeTone::Warn, Some("lan-wifi.svg"))),
            tr("Access changed. Turn on Internet connection to update the online copy").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::LanOnly => (
            true,
            true,
            Some((tr("LAN only").into_owned(), BadgeTone::Neutral, Some("lan-wifi.svg"))),
            tr("Turn on Internet connection to update the online copy").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::TurningOn => {
            let desc = if img.left > 0 {
                let d = img.done.to_string();
                let t = (img.done + img.left).to_string();
                trf("Saving online… {done} of {total} images", &[("done", &d), ("total", &t)])
            } else {
                tr("Saving online…").into_owned()
            };
            (
                true,
                false,
                Some((tr("Saving online…").into_owned(), BadgeTone::Gold, Some("spinner.svg"))),
                desc,
                Tone::Muted,
            )
        }
        KeepStatus::Kept => (
            true,
            false,
            Some((tr("Kept online").into_owned(), BadgeTone::Live, Some("shield-check.svg"))),
            tr("Kept online. Links open this board when your devices are off. The server stores it encrypted and cannot read it.").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::Behind => {
            let desc = if img.left == 1 {
                tr("1 image left to save").into_owned()
            } else if img.left > 1 {
                let n = img.left.to_string();
                trf("{count} images left to save", &[("count", &n)])
            } else {
                tr("Saving changes…").into_owned()
            };
            (
                true,
                false,
                Some((tr("Saving changes…").into_owned(), BadgeTone::Gold, Some("upload.svg"))),
                desc,
                Tone::Muted,
            )
        }
        KeepStatus::Pending => (
            true,
            false,
            Some((tr("Updating…").into_owned(), BadgeTone::Warn, Some("spinner.svg"))),
            tr("Access changed. Updating the online copy…").into_owned(),
            Tone::Muted,
        ),
        KeepStatus::Problem(why) => {
            let left = img.refused;
            let desc = match why {
                ref_keep::wire::REASON_SIGN_IN_NEEDED => {
                    tr("Sign in with Google to keep this board online").into_owned()
                }
                ref_keep::wire::REASON_OVER_LIMIT if !is_kept => {
                    tr("You have reached the limit of 20 boards kept online.").into_owned()
                }
                ref_keep::wire::REASON_OVER_LIMIT if left == 1 => {
                    tr("This board is over the 2 GB limit. 1 image is not kept online.").into_owned()
                }
                ref_keep::wire::REASON_OVER_LIMIT if left > 1 => {
                    let n = left.to_string();
                    trf("This board is over the 2 GB limit. {count} images are not kept online.", &[("count", &n)])
                }
                ref_keep::wire::REASON_OVER_LIMIT => {
                    tr("This board is over the 2 GB limit.").into_owned()
                }
                _ => tr("Cannot reach the online copy. Retrying.").into_owned(),
            };
            (
                is_kept,
                false,
                Some((tr("Problem").into_owned(), BadgeTone::Danger, Some("alert-triangle.svg"))),
                desc,
                Tone::Error,
            )
        }
    };

    let mut head_row = Vec::new();
    if owner {
        head_row.push(Node::leaf(
            "share:keep:toggle",
            Widget::Toggle {
                label: tr("Keep online").into_owned(),
                value: toggle_on,
                disabled: toggle_disabled,
            },
        ));
    }
    if let Some((label, tone, icon)) = badge {
        let badge_id = if owner { "share:keep:badge" } else { "share:keep:state" };
        head_row.push(Node::leaf(
            badge_id,
            Widget::Badge { label, tone, icon: icon.map(str::to_owned), dot: false },
        ));
    }

    let mut rows = vec![
        Node::with("share:keep:row", Widget::Row { gap: theme::SPACE_8 }, head_row),
        Node::leaf("share:keep:desc", Widget::Text { text: desc, tone: desc_tone }),
    ];
    if owner && status == KeepStatus::Problem(ref_keep::wire::REASON_SIGN_IN_NEEDED) {
        let unconfigured = core.auth.configured == Some(false);
        rows.push(action_btn(
            "share:sign-in",
            &tr("Sign in with Google"),
            Some("sign-in.svg"),
            ButtonKind::Gold,
            core.auth.busy || unconfigured,
        ));
    }

    let confirming_off = owner
        && is_kept
        && allowed
        && core.setting_drafts.get(KEEP_OFF_CONFIRM_KEY).map(String::as_str) == Some(board);
    if confirming_off {
        rows.push(Node::with(
            "share:keep:confirm",
            Widget::Stack { gap: theme::SPACE_8 },
            vec![
                text(
                    "share:keep:confirm:text",
                    tr("Remove the online copy? People will need one of your devices to be on."),
                ),
                Node::with(
                    "share:keep:confirm:actions",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        action_btn("share:keep:confirm:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false),
                        action_btn(
                            "share:keep:confirm:remove",
                            &tr("Remove online copy"),
                            None,
                            ButtonKind::DangerQuiet,
                            false,
                        ),
                    ],
                ),
            ],
        ));
    }

    Some(Node::with(
        "share:keep",
        Widget::Group { title: tr("Keep online").into_owned() },
        rows,
    ))
}

fn link_role_name(record: &access::SignedAccess, guest: &access::Guest) -> String {
    let role = record.body.links.iter().find(|l| l.id == guest.link).map_or(guest.role, |l| l.role);
    match role {
        Role::Viewer => tr("View"),
        Role::Commenter => tr("Comment"),
        _ => tr("Edit"),
    }
    .into_owned()
}

fn link_detail(link: &access::Link, now: u64, with_role: bool) -> String {
    let mut detail = Vec::new();
    if with_role { detail.push(role_label(link.role).into_owned()); }
    if link.approval { detail.push(tr("you approve each person").into_owned()); }
    match link.expires_ms {
        Some(t) => detail.push(days_left(now, t)),
        None => detail.push(tr("Never expires").into_owned()),
    }
    if link.has_password { detail.push(tr("Password protected").into_owned()); }
    if link.uses == 1 { detail.push(tr("Used once").into_owned()); }
    else if link.uses > 1 { detail.push(trf("Used {count} times", &[("count", &link.uses.to_string())])); }
    detail.join(", ")
}

fn kept_badge(core: &Core, board: &str, prefix: &str, link: &access::Link) -> Option<Node> {
    (keep::is_kept(core, board) && !link.approval && keep::link_kept(core, board, link)).then(|| {
        Node::leaf(format!("{prefix}:kept"), Widget::Badge {
            label: tr("Works offline").into_owned(),
            tone: if keep::allowed(core, board) { BadgeTone::Live } else { BadgeTone::Neutral },
            icon: Some("shield-check.svg".into()),
            dot: false,
        })
    })
}

/// One of the three role rows (View / Comment / Edit); Copy creates the link on first use.
fn role_link_row(core: &Core, board: &str, slug: &str, role: Role, link: Option<&access::Link>, now: u64) -> Node {
    let p = format!("share:rlink:{slug}");
    let mut head = vec![text(&format!("{p}:name"), role_label(role))];
    let mut body = Vec::new();
    let mut actions = vec![action_btn(
        &format!("{p}:copy"),
        &tr("Copy"),
        Some("duplicate.svg"),
        ButtonKind::Surface,
        link.is_some_and(|l| !access::has_link_secret(core, board, &l.id)),
    )];
    if let Some(link) = link {
        head.extend(kept_badge(core, board, &p, link));
        body.push(muted(&format!("{p}:detail"), link_detail(link, now, false)));
        actions.push(action_btn(&format!("{p}:revoke"), &tr("Revoke"), None, ButtonKind::DangerQuiet, false));
        body.push(Node::with(format!("{p}:settings"), Widget::Row { gap: theme::SPACE_8 }, vec![
            expiry_select(&format!("{p}:expiry"), now, link.expires_ms, &tr("Never"), "never"),
            Node::leaf(format!("{p}:approval"), Widget::Toggle {
                label: tr("Approve each person").into_owned(),
                value: link.approval,
                disabled: false,
            }),
        ]));
        if role == Role::Editor && link.expires_ms.is_none() {
            body.push(Node::leaf(format!("{p}:warning"), Widget::Text {
                text: tr("Anyone with this link can edit until you revoke it.").into_owned(),
                tone: Tone::Error,
            }));
        }
        if access::has_link_secret(core, board, &link.id) {
            let typed = draft(core, &format!(":share:pw:{slug}"));
            let mut pw = vec![
                field(&format!("{p}:password"), typed, &tr("Password"), 128),
                action_btn(
                    &format!("{p}:password:set"),
                    &if link.has_password { tr("Change password") } else { tr("Set password") },
                    None,
                    ButtonKind::Surface,
                    typed.trim().is_empty(),
                ),
            ];
            if link.has_password {
                pw.push(action_btn(&format!("{p}:password:clear"), &tr("Remove password"), None, ButtonKind::Ghost, false));
            }
            body.push(Node::with(format!("{p}:pw"), Widget::Row { gap: theme::SPACE_8 }, pw));
        } else if keep::is_kept(core, board) && !link.approval && kept_badge(core, board, &p, link).is_none() {
            body.push(muted(
                &format!("{p}:keep-note"),
                tr("Open MiRef on the device that made this link to keep it online"),
            ));
        }
        if keep::is_kept(core, board) && link.approval {
            body.push(muted(&format!("{p}:keep-note"), tr("Needs you online to let people in")));
        }
    }
    let mut rows = vec![Node::with(format!("{p}:head"), Widget::Row { gap: theme::SPACE_8 }, {
        let mut r = head;
        r.extend(actions);
        r
    })];
    rows.extend(body);
    Node::with(p, Widget::Stack { gap: theme::SPACE_6 }, rows)
}

/// An older extra link (several per role, or limited uses) keeps its plain Copy / Revoke row.
fn legacy_link_row(core: &Core, board: &str, link: &access::Link, now: u64) -> Node {
    let prefix = format!("share:link:{}", link.id);
    let mut controls = Vec::new();
    if access::has_link_secret(core, board, &link.id) {
        controls.push(action_btn(&format!("{prefix}:copy"), &tr("Copy"), Some("duplicate.svg"), ButtonKind::Surface, false));
    }
    controls.push(action_btn(&format!("{prefix}:revoke"), &tr("Revoke"), None, ButtonKind::DangerQuiet, false));
    let mut name_row = vec![text(&format!("{prefix}:name"), tr("Guest link"))];
    let mut keep_note: Option<String> = None;
    if keep::is_kept(core, board) {
        if link.approval {
            keep_note = Some(tr("Needs you online to let people in").into_owned());
        } else if let Some(badge) = kept_badge(core, board, &prefix, link) {
            name_row.push(badge);
        } else if !access::has_link_secret(core, board, &link.id) {
            keep_note = Some(tr("Open MiRef on the device that made this link to keep it online").into_owned());
        }
    }
    let mut info = Vec::new();
    if name_row.len() == 1 {
        info.push(name_row.remove(0));
    } else {
        info.push(Node::with(format!("{prefix}:head"), Widget::Row { gap: theme::SPACE_6 }, name_row));
    }
    info.push(muted(&format!("{prefix}:detail"), link_detail(link, now, true)));
    if let Some(note) = keep_note {
        info.push(muted(&format!("{prefix}:keep-note"), note));
    }
    Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, vec![
        Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, info),
        Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, controls),
    ])
}

fn build_links(core: &Core, board: &str, record: &access::SignedAccess, owner: bool) -> Node {
    let now = core.device.now_ms();
    let kept = keep::is_kept(core, board);
    let allowed = keep::allowed(core, board);
    let mut rows = vec![muted("share:links:help", tr("Anyone with a guest link can join without a Google account."))];
    rows.push(muted("share:links:approval-note", tr("New domain members and approval requests need you or a manager online once to let their device in.")));
    let mut shown = Vec::new();
    for (slug, role) in ROLE_LINKS {
        let link = role_link(record, role, now);
        shown.extend(link.map(|l| l.id.clone()));
        rows.push(role_link_row(core, board, slug, role, link, now));
    }
    for link in record.body.links.iter().filter(|l| {
        !l.revoked && l.expires_ms.is_none_or(|t| now < t) && !shown.contains(&l.id)
    }) {
        rows.push(legacy_link_row(core, board, link, now));
    }
    let ask_first_link = owner
        && keep::keeper_available(core)
        && !kept
        && allowed
        && core.setting_drafts.get(KEEP_FIRST_LINK_KEY).map(String::as_str) == Some(board);
    if ask_first_link {
        let choice_on = core.setting_drafts.get(KEEP_FIRST_LINK_CHOICE_KEY).map(String::as_str) != Some("off");
        rows.push(Node::with(
            "share:keep:first-link",
            Widget::Stack { gap: theme::SPACE_8 },
            vec![
                text("share:keep:first-link:title", tr("Keep this board online?")),
                muted(
                    "share:keep:first-link:desc",
                    tr("Links open this board when your devices are off. You can change this later in Settings."),
                ),
                Node::leaf(
                    "share:keep:first-link:toggle",
                    Widget::Toggle {
                        label: tr("Keep online").into_owned(),
                        value: choice_on,
                        disabled: false,
                    },
                ),
                Node::with(
                    "share:keep:first-link:actions",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        action_btn("share:keep:first-link:cancel", &tr("Cancel"), None, ButtonKind::Ghost, false),
                        action_btn(
                            "share:keep:first-link:confirm",
                            &tr("Create guest link"),
                            Some("duplicate.svg"),
                            ButtonKind::Gold,
                            false,
                        ),
                    ],
                ),
            ],
        ));
    }
    Node::with("share:links", Widget::Group { title: tr("Share links").into_owned() }, rows)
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
fn build_domains(core: &Core, record: &access::SignedAccess) -> Node {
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
        field("share:domain:input", typed, &tr("Add a Google Workspace domain"), 253),
        role_select("share:domain:role", role, false),
        action_btn("share:domain:add", &tr("Add"), None, ButtonKind::Surface, typed.trim().is_empty()),
    ]));
    Node::with("share:domains", Widget::Group { title: tr("Workspace domain").into_owned() }, rows)
}

/// Collapsible list of the latest verified access changes.
fn build_activity(core: &Core, board: &str) -> Node {
    let open = draft(core, ACTIVITY_KEY) == "open";
    let mut rows = vec![Node::leaf("share:activity:toggle", Widget::Toggle {
        label: tr("Show activity").into_owned(),
        value: open,
        disabled: false,
    })];
    if open {
        let events = access::activity(core, board);
        if events.is_empty() {
            rows.push(muted("share:activity:empty", tr("No changes yet.")));
        }
        for event in events.iter().take(50) {
            let prefix = format!("share:activity:{}", event.rev);
            let when = event.at_ms.map(|ms| format!(" \u{b7} {}", utc_date(ms))).unwrap_or_default();
            rows.push(Node::with(&prefix, Widget::Stack { gap: theme::SPACE_1 }, vec![
                text(&format!("{prefix}:summary"), event.summary.clone()),
                muted(&format!("{prefix}:meta"), format!("{} \u{b7} #{}{when}", event.actor, event.rev)),
            ]));
        }
    }
    Node::with("share:activity", Widget::Group { title: tr("Activity").into_owned() }, rows)
}

fn build_ownership(core: &Core, board: &str, record: &access::SignedAccess, owner: bool) -> Option<Node> {
    let pending = &record.body.pending_owner;
    let mut rows = Vec::new();
    if access::offered_to_me(core, board) {
        rows.push(muted("share:transfer:offer", tr("The owner offered this board to you. Accept to become the owner; they become a manager.")));
        rows.push(action_btn("share:transfer:accept", &tr("Accept ownership"), None, ButtonKind::Gold, false));
    } else if owner && !pending.is_empty() {
        rows.push(muted("share:transfer:waiting", trf("Waiting for {email} to accept ownership.", &[("email", pending)])));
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
        let help = if record.body.recovery.is_empty() {
            tr("Save a recovery key so you can take the board back if you lose this device.")
        } else {
            tr("A recovery key is saved. Making a new one stops the old one from working.")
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
    if core.dialog != Some(Panel::Share) {
        return None;
    }
    let board_id = target_board(core);
    let subtitle = board_id.map(|id| access::board_title(core, id));
    // A signed-out `#t=` web session must sign in first, not sit in guest-waiting.
    if core.auth.user.is_none() && core.access.resume_link.is_some() {
        return Some(build_signed_out(core, subtitle));
    }
    if let Some(id) = board_id
        && (core.access.pending.contains_key(id)
            || (!access::has_device_access(core, id)
                && (core.access.notice.contains_key(id) || !core.caps.share_manage)))
    {
        return Some(build_guest_waiting(core, id));
    }
    let guest_device = board_id.is_some_and(|id| {
        access::record(core, id)
            .is_some_and(|r| r.body.guests.iter().any(|g| g.node == core.device.node_id()))
    });
    if core.auth.user.is_none() && !guest_device {
        return Some(build_signed_out(core, subtitle));
    }
    Some(build_owner_or_member(core, subtitle))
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

const KEEP_FIRST_LINK_ROLE_KEY: &str = ":share:keep-first-link-role";

fn slug_role(slug: &str) -> Option<Role> {
    ROLE_LINKS.iter().find(|(s, _)| *s == slug).map(|(_, r)| *r)
}

fn slug_of(role: Role) -> &'static str {
    ROLE_LINKS.iter().find(|(_, r)| *r == role).map_or("view", |(s, _)| s)
}

/// Copy the link for `role`, creating it with the role's default expiry on first use.
fn copy_role_link(core: &mut Core, board: &str, role: Role, turn_keep_on: bool) -> anyhow::Result<Vec<Effect>> {
    let (id, mut effects) = access::ensure_role_link(core, board, role)?;
    if turn_keep_on && keep::allowed(core, board) && !keep::is_kept(core, board) {
        match keep::turn_on(core, board) {
            Ok(keep_fx) => effects.extend(keep_fx),
            Err(err) => {
                let msg = err.to_string();
                toasts::push_error(core, tr("Share error"), msg.clone());
                effects.push(Effect::Error(msg));
            }
        }
    }
    if let Some(url) = access::guest_link_url(core, board, &id) {
        toasts::push_notice(core, tr("Guest link copied"), tr("Anyone with this link can join until it expires or you revoke it."));
        effects.push(Effect::Copy(url));
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    Ok(effects)
}

/// Revoke a link; guests who already joined keep access, so say how many remain.
fn revoke_link_with_notice(core: &mut Core, board: &str, link: &str) -> anyhow::Result<Vec<Effect>> {
    let joined = access::record(core, board)
        .map_or(0, |r| r.body.guests.iter().filter(|g| g.link == link).count());
    let effects = access::revoke_link(core, board, link)?;
    let (title, body) = match joined {
        0 => (tr("Link revoked"), tr("Nobody new can join with this link.").into_owned()),
        1 => (tr("Link revoked"), tr("1 person still has access. Remove them in People with access if needed.").into_owned()),
        n => (tr("Link revoked"), trf(
            "{count} people still have access. Remove them in People with access if needed.",
            &[("count", &n.to_string())],
        )),
    };
    toasts::push_notice(core, title, body);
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
        ("copy", link) if value == Value::Click => {
            let is_owner = access::is_owner(&record, &core.device.node_id());
            let first = link.is_none() && is_owner;
            if first && keep::keeper_available(core) && !keep::is_kept(core, board) && keep::allowed(core, board) {
                match keep_default_choice(core) {
                    "ask" if record.body.links.is_empty() => {
                        core.setting_drafts.insert(KEEP_FIRST_LINK_KEY.into(), board.to_owned());
                        core.setting_drafts.insert(KEEP_FIRST_LINK_CHOICE_KEY.into(), "on".into());
                        core.setting_drafts.insert(KEEP_FIRST_LINK_ROLE_KEY.into(), slug_of(role).into());
                        return Ok(vec![Effect::View]);
                    }
                    "always" => return copy_role_link(core, board, role, true),
                    _ => {}
                }
            }
            let fx = copy_role_link(core, board, role, false);
            // "Always" waits for the Internet gate (spec 12).
            let waits = fx.is_ok() && first && keep::keeper_available(core) && !keep::is_kept(core, board)
                && !keep::allowed(core, board) && keep_default_choice(core) == "always";
            if waits {
                keep::keep_when_allowed(core, board);
            }
            fx
        }
        ("revoke", Some(link)) if value == Value::Click => revoke_link_with_notice(core, board, &link),
        ("expiry", Some(link)) => match link_expiry_from(&value) {
            Some(expiry) => access::set_link_expiry(core, board, &link, expiry),
            None => Ok(vec![]),
        },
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
        ("password:clear", Some(link)) if value == Value::Click => access::set_link_password(core, board, &link, None),
        _ => Ok(vec![]),
    }
}

/// Apply a Share node event, enforcing owner rules independently of widget state.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if core.dialog != Some(Panel::Share) {
        return vec![];
    }
    if matches!(id, "share" | "share:done" | "share:keep-waiting") && value == Value::Click {
        let waiting = core.waiting_for_access();
        if !core.caps.library && (waiting || core.board.is_none()) { return vec![]; }
        let waiting_board = if waiting { core.board_id.clone() } else { None };
        core.dialog = None;
        core.access.share_board = None;
        clear_keep_prompts(core);
        if let Some(board) = waiting_board {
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
    if id == "share:sign-in" && value == Value::Click {
        let resume = target_board(core).map(str::to_owned);
        return auth::sign_in(core, resume);
    }
    if id == "share:sign-in:cancel" && value == Value::Click {
        return auth::cancel_sign_in(core);
    }
    if id == "share:sign-out" && value == Value::Click && !core.caps.library && core.auth.user.is_some() {
        return auth::sign_out(core);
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
        return sync::host(core, &board);
    }
    if id == "share:stop" && value == Value::Click {
        return sync::leave(core, &board);
    }
    if id == "share:cancel-request" && value == Value::Click {
        clear_keep_prompts(core);
        let waiting = core.board_id.as_deref() == Some(board.as_str()) && core.waiting_for_access();
        core.access.notice.remove(&board);
        if waiting && !core.caps.library {
            let mut effects = sync::leave(core, &board);
            effects.extend(access::show_ended(core, &board, tr("You cancelled your request.").into_owned()));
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
        return link_for(core, &board)
            .map(|url| {
                toasts::push_notice(
                    core,
                    tr("Link copied"),
                    tr("Send the link to the people you want to invite."),
                );
                vec![Effect::Copy(url), Effect::Notice(tr("Link copied").into_owned()), Effect::View]
            })
            .unwrap_or_default();
    }
    let result = if id == "share:invite-email" {
        if let Value::Text(email) = value {
            core.access.invite_email = email.chars().take(254).collect();
        }
        Ok(vec![Effect::View])
    } else if id == "share:invite-role" {
        if let Some(role) = parse_role(&value) {
            core.access.invite_role = Some(role);
        }
        Ok(vec![Effect::View])
    } else if id == "share:invite" && value == Value::Click {
        let email = core.access.invite_email.clone();
        let result = access::invite(core, &board, &email, core.access.invite_role.unwrap_or(Role::Editor));
        if result.is_ok() {
            core.access.invite_email.clear();
        }
        result
    } else if id == "share:keep:toggle" {
        let is_owner = access::record(core, &board)
            .is_some_and(|r| access::is_owner(&r, &core.device.node_id()));
        if !is_owner || !keep::allowed(core, &board) {
            return vec![];
        }
        match value {
            Value::Bool(true) => {
                core.setting_drafts.remove(KEEP_OFF_CONFIRM_KEY);
                keep::turn_on(core, &board).map(|mut fx| {
                    if !fx.contains(&Effect::View) {
                        fx.push(Effect::View);
                    }
                    fx
                })
            }
            Value::Bool(false) => {
                if keep::is_kept(core, &board) {
                    core.setting_drafts.insert(KEEP_OFF_CONFIRM_KEY.into(), board.clone());
                    Ok(vec![Effect::View])
                } else {
                    Ok(vec![])
                }
            }
            _ => Ok(vec![]),
        }
    } else if id == "share:keep:confirm:cancel" && value == Value::Click {
        core.setting_drafts.remove(KEEP_OFF_CONFIRM_KEY);
        Ok(vec![Effect::View])
    } else if id == "share:keep:confirm:remove" && value == Value::Click {
        let is_owner = access::record(core, &board)
            .is_some_and(|r| access::is_owner(&r, &core.device.node_id()));
        core.setting_drafts.remove(KEEP_OFF_CONFIRM_KEY);
        if !is_owner || !keep::allowed(core, &board) {
            return vec![];
        }
        keep::turn_off(core, &board).map(|mut fx| {
            if !fx.contains(&Effect::View) {
                fx.push(Effect::View);
            }
            fx
        })
    } else if id == "share:keep:first-link:toggle" {
        if let Value::Bool(on) = value {
            core.setting_drafts.insert(KEEP_FIRST_LINK_CHOICE_KEY.into(), if on { "on" } else { "off" }.into());
        }
        Ok(vec![Effect::View])
    } else if id == "share:keep:first-link:cancel" && value == Value::Click {
        core.setting_drafts.remove(KEEP_FIRST_LINK_KEY);
        core.setting_drafts.remove(KEEP_FIRST_LINK_CHOICE_KEY);
        core.setting_drafts.remove(KEEP_FIRST_LINK_ROLE_KEY);
        Ok(vec![Effect::View])
    } else if id == "share:keep:first-link:confirm" && value == Value::Click {
        let keep_on = core.setting_drafts.get(KEEP_FIRST_LINK_CHOICE_KEY).map(String::as_str) != Some("off");
        let role = core.setting_drafts.get(KEEP_FIRST_LINK_ROLE_KEY).and_then(|s| slug_role(s)).unwrap_or(Role::Viewer);
        core.setting_drafts.remove(KEEP_FIRST_LINK_KEY);
        core.setting_drafts.remove(KEEP_FIRST_LINK_CHOICE_KEY);
        core.setting_drafts.remove(KEEP_FIRST_LINK_ROLE_KEY);
        let choice = if keep_on { "always" } else { "never" };
        let _ = core.settings.set("keepDefault", settings::Value::Text(choice.into()));
        let _ = core.store.write("settings.json", core.settings.to_json().as_bytes());
        copy_role_link(core, &board, role, keep_on).map(|mut fx| {
            fx.push(Effect::SettingsChanged);
            fx
        })
    } else if let Some(rest) = id.strip_prefix("share:rlink:") {
        handle_role_link(core, &board, rest, value)
    } else if let Some(link) = id.strip_prefix("share:link:") {
        if let Some(link) = link.strip_suffix(":revoke") && value == Value::Click {
            revoke_link_with_notice(core, &board, link)
        } else if let Some(link) = link.strip_suffix(":copy") && value == Value::Click {
            Ok(access::guest_link_url(core, &board, link).map(|url| {
                toasts::push_notice(core, tr("Guest link copied"), tr("Anyone with this link can join until it expires or you revoke it."));
                vec![Effect::Copy(url), Effect::View]
            }).unwrap_or_default())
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
        if let Some(node) = guest.strip_suffix(":role") && let Some(role) = parse_role(&value) {
            access::set_guest_role(core, &board, node, role)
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
        if let Some(email) = member.strip_suffix(":role") && let Some(role) = parse_role(&value) {
            access::set_role(core, &board, email, role)
        } else if let Some(email) = member.strip_suffix(":expiry") && let Some(at) = expiry_from(&value, core.device.now_ms()) {
            access::set_member_expiry(core, &board, email, at)
        } else if let Some(email) = member.strip_suffix(":remove") && value == Value::Click {
            access::remove(core, &board, email)
        } else {
            Ok(vec![])
        }
    } else if let Some(request) = id.strip_prefix("share:request:") {
        if let Some(node) = request.strip_suffix(":role") && let Some(role) = parse_role(&value) {
            core.access.request_roles.insert(node.into(), role);
            Ok(vec![Effect::View])
        } else if let Some(node) = request.strip_suffix(":approve") && value == Value::Click {
            let role = core.access.request_roles.get(node).copied()
                .or_else(|| core.access.request_meta.get(&board).and_then(|m| m.get(node)).filter(|m| m.upgrade).map(|m| m.requested_role))
                .unwrap_or(Role::Editor);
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
    result.unwrap_or_else(|error| {
        let msg = error.to_string();
        toasts::push_error(core, tr("Share error"), msg.clone());
        vec![Effect::Error(msg), Effect::View]
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::access::tests::{core as access_core, shared};
    use crate::access::{Pending, Request};
    use crate::doc::Board;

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
                Widget::Text { text, .. } if text == "Connecting"
            ));
            assert!(connecting.find("share:waiting-detail").is_none());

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
                    Widget::Text { text, .. } if text == "Waiting for the board owner to let you in"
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
            Widget::Text { text, .. } if text == "Connecting"));
        clock.set(clock.get() + 1);
        assert!(matches!(&build(&guest).unwrap().find("share:waiting").unwrap().widget,
            Widget::Text { text, .. } if text == "Waiting for the board owner to let you in"));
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
        assert!(signed_out.find("share:privacy:access").is_some());
        assert!(signed_out.find("share:privacy:sync").is_some());
        assert!(signed_out.find("share:privacy:history").is_some());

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
            Widget::ActionButton { label, icon, kind: ButtonKind::Gold, .. }
                if label == "Copy invite link" && icon.as_deref() == Some("duplicate.svg")
        ));
        assert!(matches!(
            &owner_tree.find("share:member:peer@example.com:role").unwrap().widget,
            Widget::Select { value, options, .. }
                if value == "viewer" && options[0].label == "Can view" && options[1].label == "Can comment" && options[2].label == "Can edit"
        ));
        assert!(matches!(
            &owner_tree.find("share:member:peer@example.com:remove").unwrap().widget,
            Widget::IconButton { icon, .. } if icon == "user-minus.svg"
        ));
        assert!(owner_tree.find("share:stop").is_some());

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
            Widget::Text { text, .. } if text == "Waiting for the board owner to let you in"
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
        for id in ["share:request:guest-node:name", "share:request:guest-node:email", "share:request:guest-node:deny", "share:request:guest-node:approve", "share:links", "share:rlink:view", "share:stop"] {
            assert!(tree.find(id).is_some(), "missing {id}");
        }
        for action in ["copy", "revoke", "expiry", "approval"] {
            assert!(tree.find(&format!("share:rlink:view:{action}")).is_some(), "missing {action}");
        }
        assert!(tree.find("share:rlink:edit:revoke").is_none(), "no Edit link exists yet");
        assert!(core.popover.is_none());
    }

    #[test]
    fn share_owner_fixture_reflects_viewer_role_and_two_connected_peers() {
        let mut core = access_core(7);
        let _ = crate::fixtures::open_board(&mut core);
        core.dialog = Some(Panel::Share);
        crate::fixtures::share_owner(&mut core);
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("share:status").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Live, dot: true, .. }
                if label == "Sharing is on. 2 other people are connected."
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
            "denied": { "reason": "The owner declined your request." }
        })).unwrap();
        let deny_effects = access::on_message(&mut declined, "board-1", &owner_node, &deny_bytes).unwrap();
        assert!(deny_effects.contains(&Effect::BoardChanged));
        assert!(declined.board().is_none());
        assert!(declined.board_id().is_none());
        assert!(declined.dialog.is_none());
        assert!(!declined.waiting_for_access());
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
            Widget::Text { text, .. } if text == auth::UNCONFIGURED_MSG
        ));
    }

    #[test]
    fn background_access_alert_review_targets_requesting_board() {
        let mut owner = access_core(7);
        shared(&mut owner, "peer-a", Role::Editor);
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

    // ---------- Keep online (spec section 12) ----------

    pub(crate) const KB: &str = "board-1";

    /// Owner (seed 7) of a shared board-1 in Internet mode with a keeper set and the Share dialog open.
    pub(crate) fn keep_owner() -> Core {
        let mut core = access_core(7);
        core.board_id = Some(KB.into());
        core.board = Some(Board::from_items("Kept", vec![], 1).unwrap());
        shared(&mut core, &access_core(9).device.node_id(), Role::Editor);
        core.sync.sessions.insert(KB.into(), sync::Session::default());
        internet(&mut core, true);
        keep::set_keeper(&mut core, Some(format!("{}@https://relay.test", "ab".repeat(32))));
        keep::hello_came(&mut core);
        core.dialog = Some(Panel::Share);
        core
    }

    pub(crate) fn internet(core: &mut Core, on: bool) {
        let mode = if on { "internet" } else { "lan" };
        core.settings.set("syncConnection", settings::Value::Text(mode.into())).unwrap();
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

    /// Turn keeping on through the toggle and let the keeper accept it.
    pub(crate) fn kept(core: &mut Core) {
        let fx = handle(core, "share:keep:toggle", Value::Bool(true));
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert_eq!(keep::status(core, KB), KeepStatus::Kept);
    }

    /// (toggle value, toggle disabled, description) of the owner's Keep online row.
    fn keep_row(core: &Core) -> (bool, bool, String) {
        let tree = build(core).unwrap();
        let Widget::Toggle { value, disabled, .. } = tree.find("share:keep:toggle").unwrap().widget.clone() else {
            panic!("no toggle")
        };
        let Widget::Text { text, .. } = tree.find("share:keep:desc").unwrap().widget.clone() else { panic!("no desc") };
        (value, disabled, text)
    }

    #[test]
    fn keep_off_shows_an_enabled_toggle() {
        let core = keep_owner();
        let row = keep_row(&core);
        assert_eq!(row, (false, false, "People with a link can open this board only while one of your devices is on.".into()));
    }

    #[test]
    fn keep_online_is_hidden_when_no_keeper_is_configured() {
        let mut core = keep_owner();
        keep::set_keeper(&mut core, None);
        assert!(build(&core).unwrap().find("share:keep").is_none());
    }

    #[test]
    fn keep_lan_only_not_kept_disables_the_toggle_and_ignores_clicks() {
        let mut core = keep_owner();
        internet(&mut core, false);
        assert_eq!(keep_row(&core), (false, true, "Turn on Internet connection to keep this board online".into()));
        assert!(handle(&mut core, "share:keep:toggle", Value::Bool(true)).is_empty());
        assert!(!keep::is_kept(&core, KB));
    }

    #[test]
    fn keep_lan_only_kept_disables_the_toggle_and_ignores_clicks() {
        let mut core = keep_owner();
        kept(&mut core);
        internet(&mut core, false);
        assert_eq!(keep_row(&core), (true, true, "Turn on Internet connection to update the online copy".into()));
        assert!(handle(&mut core, "share:keep:toggle", Value::Bool(false)).is_empty());
        assert!(build(&core).unwrap().find("share:keep:confirm").is_none());
        assert!(keep::is_kept(&core, KB));
    }

    #[test]
    fn keep_lan_only_access_change_asks_for_internet() {
        let mut core = keep_owner();
        kept(&mut core);
        internet(&mut core, false);
        access::set_role(&mut core, KB, "peer@example.com", Role::Viewer).unwrap();
        assert_eq!(
            keep_row(&core),
            (true, true, "Access changed. Turn on Internet connection to update the online copy".into())
        );
    }

    #[test]
    fn keep_sign_in_needed_says_so() {
        let mut core = keep_owner();
        let fx = handle(&mut core, "share:keep:toggle", Value::Bool(true));
        let why = ref_keep::wire::REASON_SIGN_IN_NEEDED;
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Nack { tag: put_tag(&fx), why });
        assert_eq!(keep_row(&core), (false, false, "Sign in with Google to keep this board online".into()));
        assert!(build(&core).unwrap().find("share:sign-in").is_some());
    }

    #[test]
    fn keep_turning_on_shows_saving() {
        let mut core = keep_owner();
        handle(&mut core, "share:keep:toggle", Value::Bool(true));
        assert_eq!(keep::status(&core, KB), KeepStatus::TurningOn);
        assert_eq!(keep_row(&core), (true, false, "Saving online…".into()));
    }

    #[test]
    fn keep_kept_shows_the_kept_text_and_mark() {
        let mut core = keep_owner();
        kept(&mut core);
        let (on, disabled, desc) = keep_row(&core);
        assert!(on && !disabled);
        assert!(desc.starts_with("Kept online. Links open this board"));
        assert!(matches!(
            &build(&core).unwrap().find("share:keep:badge").unwrap().widget,
            Widget::Badge { tone: BadgeTone::Live, icon: Some(icon), .. } if icon == "shield-check.svg"
        ));
    }

    #[test]
    fn keep_behind_shows_saving_changes() {
        let mut core = keep_owner();
        kept(&mut core);
        core.board.as_mut().unwrap().commit(ref_editor::Command::Rename { title: "Edited".into() }).unwrap();
        assert_eq!(keep_row(&core), (true, false, "Saving changes…".into()));
    }

    #[test]
    fn keep_access_change_shows_updating() {
        let mut core = keep_owner();
        kept(&mut core);
        access::set_role(&mut core, KB, "peer@example.com", Role::Viewer).unwrap();
        assert_eq!(keep::status(&core, KB), KeepStatus::Pending);
        assert_eq!(keep_row(&core), (true, false, "Access changed. Updating the online copy…".into()));
    }

    #[test]
    fn keep_problem_shows_the_reason() {
        let mut core = keep_owner();
        kept(&mut core);
        let keep_id = keep::keep_id(&core, KB).unwrap();
        let why = ref_keep::wire::REASON_OVER_LIMIT;
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Refused { keep: keep_id, why });
        assert_eq!(keep_row(&core), (true, false, "This board is over the 2 GB limit.".into()));
    }

    #[test]
    fn keep_turning_off_asks_first() {
        let mut core = keep_owner();
        kept(&mut core);
        handle(&mut core, "share:keep:toggle", Value::Bool(false));
        assert!(keep::is_kept(&core, KB));
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("share:keep:confirm:text").unwrap().widget,
            Widget::Text { text, .. } if text == "Remove the online copy? People will need one of your devices to be on."
        ));
        handle(&mut core, "share:keep:confirm:remove", Value::Click);
        assert!(!keep::is_kept(&core, KB));
        assert!(build(&core).unwrap().find("share:keep:confirm").is_none());
    }

    #[test]
    fn keep_manager_sees_the_state_not_the_toggle() {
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
        let tree = build(&manager).unwrap();
        assert!(tree.find("share:keep:toggle").is_none());
        assert!(tree.find("share:keep:state").is_some());
    }

    #[test]
    fn keep_approval_link_needs_the_owner_online() {
        let mut core = keep_owner();
        kept(&mut core);
        access::create_link(&mut core, KB, Role::Editor, true).unwrap();
        assert!(matches!(
            &build(&core).unwrap().find("share:rlink:edit:keep-note").unwrap().widget,
            Widget::Text { text, .. } if text == "Needs you online to let people in"
        ));
    }

    #[test]
    fn keep_first_link_question_is_not_asked_in_lan_only_mode() {
        let mut core = keep_owner();
        internet(&mut core, false);
        handle(&mut core, "share:rlink:view:copy", Value::Click);
        assert_eq!(access::record(&core, KB).unwrap().body.links.len(), 1);
        assert!(build(&core).unwrap().find("share:keep:first-link").is_none());

        let mut online = keep_owner();
        handle(&mut online, "share:rlink:view:copy", Value::Click);
        assert!(access::record(&online, KB).unwrap().body.links.is_empty());
        assert!(build(&online).unwrap().find("share:keep:first-link").is_some());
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

    fn keep_desc(core: &Core) -> String {
        keep_row(core).2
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
        let mut core = keep_owner();
        let hash = add_image(&mut core, b"one image", false);
        let fx = handle(&mut core, "share:keep:toggle", Value::Bool(true));
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert_eq!(keep_desc(&core), "Saving online… 0 of 1 images");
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
        let mut core = keep_owner();
        kept(&mut core);
        add_image(&mut core, b"one image", true);
        let fx = keep::flush(&mut core);
        let (tag, _) = crate::keep::tests::appends(&fx).remove(0);
        let state = ref_keep::wire::State { rev: 1, epoch: 1, snap_seq: 1, head_seq: 2, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag, seq: 2, state });
        assert_eq!(keep_desc(&core), "1 image left to save");
    }

    #[test]
    fn keep_refused_images_show_the_over_limit_problem() {
        let mut core = keep_owner();
        kept(&mut core);
        let one = add_image(&mut core, b"image one", true);
        let two = add_image(&mut core, b"image two", true);
        kept_blob(&mut core, &one, false);
        kept_blob(&mut core, &two, false);
        assert_eq!(keep::status(&core, KB), KeepStatus::Problem(ref_keep::wire::REASON_OVER_LIMIT));
        assert_eq!(keep_desc(&core), "This board is over the 2 GB limit. 2 images are not kept online.");
        kept_blob(&mut core, &one, true);
        assert_eq!(keep_desc(&core), "This board is over the 2 GB limit. 1 image is not kept online.");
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
        let text = "This invite link no longer works. Ask for a new one.";
        assert_eq!(access::waiting_text(&guest, KB).as_deref(), Some(text));
        assert!(matches!(
            &build(&guest).unwrap().find("share:waiting").unwrap().widget,
            Widget::Text { text: t, .. } if t == text
        ));
    }

    #[test]
    fn keep_always_waits_for_the_internet_gate() {
        let mut core = keep_owner();
        core.settings.set("keepDefault", settings::Value::Text("always".into())).unwrap();
        internet(&mut core, false);
        handle(&mut core, "share:rlink:view:copy", Value::Click);
        assert!(!keep::is_kept(&core, KB));
        internet(&mut core, true);
        sync::on_sync_settings_changed(&mut core);
        assert_eq!(keep::status(&core, KB), KeepStatus::TurningOn);
    }

    #[test]
    fn keep_a_link_in_the_online_copy_works_offline() {
        let mut core = keep_owner();
        kept(&mut core);
        let fx = access::create_link(&mut core, KB, Role::Editor, false).unwrap();
        let state = ref_keep::wire::State { rev: 2, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert!(build(&core).unwrap().find("share:rlink:edit:kept").is_some());
    }

    #[test]
    fn keep_a_link_from_another_device_asks_to_open_that_device() {
        let mut core = keep_owner();
        kept(&mut core);
        internet(&mut core, false);
        access::create_link(&mut core, KB, Role::Editor, false).unwrap();
        core.access.link_secrets.remove(KB);
        core.store.write(&format!("access/{KB}.links.json"), b"{}").unwrap();
        assert!(matches!(
            &build(&core).unwrap().find("share:rlink:edit:keep-note").unwrap().widget,
            Widget::Text { text, .. } if text == "Open MiRef on the device that made this link to keep it online"
        ));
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

    fn select_value(tree: &Node, id: &str) -> String {
        match &tree.find(id).unwrap_or_else(|| panic!("missing {id}")).widget {
            Widget::Select { value, .. } => value.clone(),
            other => panic!("{id} is not a select: {other:?}"),
        }
    }

    #[test]
    fn role_links_create_copy_expire_protect_and_revoke() {
        let mut core = owner_core();
        let now = core.device.now_ms();
        let tree = build(&core).unwrap();
        for slug in ["view", "comment", "edit"] {
            assert!(tree.find(&format!("share:rlink:{slug}:copy")).is_some());
            assert!(tree.find(&format!("share:rlink:{slug}:revoke")).is_none(), "no {slug} link yet");
        }
        for slug in ["comment", "edit"] {
            assert!(copied(&handle(&mut core, &format!("share:rlink:{slug}:copy"), Value::Click)).is_some());
        }
        let record = access::record(&core, BOARD).unwrap();
        let ttl = |role| record.body.links.iter().find(|l| l.role == role).unwrap().expires_ms.unwrap() - now;
        assert_eq!((ttl(Role::Commenter), ttl(Role::Editor)), (30 * DAY_MS, 7 * DAY_MS));
        let tree = build(&core).unwrap();
        assert_eq!(select_value(&tree, "share:rlink:comment:expiry"), "30d");
        assert_eq!(select_value(&tree, "share:rlink:edit:expiry"), "7d");

        // Edit + Never warns; another preset clears the warning.
        handle(&mut core, "share:rlink:edit:expiry", Value::Text("never".into()));
        assert!(build(&core).unwrap().find("share:rlink:edit:warning").is_some());
        handle(&mut core, "share:rlink:edit:expiry", Value::Text("1d".into()));
        assert!(build(&core).unwrap().find("share:rlink:edit:warning").is_none());

        handle(&mut core, "share:rlink:comment:approval", Value::Bool(true));
        let link_of = |core: &Core, role| access::record(core, BOARD).unwrap().body.links.into_iter().find(|l| l.role == role).unwrap();
        assert!(link_of(&core, Role::Commenter).approval);

        handle(&mut core, "share:rlink:comment:password", Value::Text("hunter2".into()));
        handle(&mut core, "share:rlink:comment:password:set", Value::Click);
        assert!(link_of(&core, Role::Commenter).has_password);
        assert!(build(&core).unwrap().find("share:rlink:comment:password:clear").is_some());
        handle(&mut core, "share:rlink:comment:password:clear", Value::Click);
        assert!(!link_of(&core, Role::Commenter).has_password);

        handle(&mut core, "share:rlink:comment:revoke", Value::Click);
        assert!(link_of(&core, Role::Commenter).revoked);
        assert_eq!(core.sync.toasts.items.last().unwrap().title, "Link revoked");
        assert!(build(&core).unwrap().find("share:rlink:comment:revoke").is_none());
    }

    #[test]
    fn guests_show_their_link_and_expire_while_revoking_keeps_them() {
        let (mut owner, guest) = joined_guest(Role::Viewer);
        let node = guest.device.node_id();
        let id = access::record(&owner, BOARD).unwrap().body.links[0].id.clone();
        let tree = build(&owner).unwrap();
        assert!(matches!(
            &tree.find(&format!("share:guest:{node}:kind")).unwrap().widget,
            Widget::Text { text, .. } if *text == format!("joined via View link · #{id}")
        ));

        handle(&mut owner, &format!("share:guest:{node}:expiry"), Value::Text("7d".into()));
        let now = owner.device.now_ms();
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests[0].expires_ms, Some(now + 7 * DAY_MS));
        assert_eq!(select_value(&build(&owner).unwrap(), &format!("share:guest:{node}:expiry")), "7d");
        handle(&mut owner, &format!("share:guest:{node}:role"), Value::Text("commenter".into()));
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests[0].role, Role::Commenter);

        handle(&mut owner, "share:rlink:view:revoke", Value::Click);
        assert_eq!(access::record(&owner, BOARD).unwrap().body.guests.len(), 1, "revoking keeps joined guests");
        assert_eq!(owner.sync.toasts.items.last().unwrap().body, "1 person still has access. Remove them in People with access if needed.");
        handle(&mut owner, &format!("share:guest:{node}:remove"), Value::Click);
        assert!(access::record(&owner, BOARD).unwrap().body.guests.is_empty());
    }

    #[test]
    fn revoke_notice_uses_the_localized_people_section_name() {
        let (mut owner, _) = joined_guest(Role::Viewer);
        crate::i18n::set_lang(crate::i18n::Lang::Vi);
        let section = match &build(&owner).unwrap().find("share:members").unwrap().widget {
            Widget::Group { title } => title.clone(),
            other => panic!("expected people group: {other:?}"),
        };
        handle(&mut owner, "share:rlink:view:revoke", Value::Click);
        let toast = owner.sync.toasts.items.last().unwrap();
        assert!(toast.body.contains(&section));
        assert!(!toast.body.contains(&toast.title));
        crate::i18n::set_lang(crate::i18n::Lang::En);
    }

    #[test]
    fn member_expiry_and_commenter_role_are_selectable() {
        let mut core = owner_core();
        let id = "share:member:peer@example.com";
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
        assert!(build(&core).unwrap().find("share:links:approval-note").is_some());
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
                Widget::ActionButton { label, disabled: false, .. } if label == "Request edit access"));
            assert!(!access::can_write(&guest, BOARD, &node));

            let fx = handle(&mut guest, "share:request-edit", Value::Click);
            deliver(&mut guest, &mut owner, &fx);
            assert!(matches!(&build(&guest).unwrap().find("share:request-edit").unwrap().widget,
                Widget::ActionButton { label, disabled: true, .. } if label == "Edit access requested"));

            let tree = build(&owner).unwrap();
            let req = format!("share:request:{node}");
            assert!(matches!(&tree.find(&format!("{req}:email")).unwrap().widget,
                Widget::Text { text, .. } if text == "Asked for edit access"));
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
        handle(&mut core, "share:activity:toggle", Value::Bool(true));
        assert_eq!(build(&core).unwrap().find("share:activity").unwrap().children[1].id, format!("share:activity:{rev}"));
        assert!(build(&core).unwrap().find(&format!("share:activity:{rev}:summary")).is_some());
        handle(&mut core, "share:activity:toggle", Value::Bool(false));
        assert!(build(&core).unwrap().find("share:activity:toggle").is_some());
    }

    #[test]
    fn utc_date_formats_civil_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_000_100_000 + 20_000 * DAY_MS), "2024-10-15");
    }
}
