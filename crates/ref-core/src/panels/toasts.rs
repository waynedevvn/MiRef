//! Toasts and alerts stacked over the board (notices, errors, version and access alerts).
use crate::access;
use crate::i18n::{tr, trf};
use crate::settings::UpdateStatus;
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, ToastTone, Tone, Value, Widget};
use crate::{Core, Effect};

/// Default auto-dismiss timeout for informational notice toasts (milliseconds).
pub const NOTICE_TTL_MS: u64 = 4_000;
/// Default auto-dismiss timeout for warning toasts (milliseconds).
pub const WARN_TTL_MS: u64 = 6_000;
/// A notice that can take something back stays longer.
pub const UNDO_TTL_MS: u64 = 10_000;
/// Maximum number of stacked toasts kept simultaneously.
const MAX_TOASTS: usize = 5;

/// Optional inline action button rendered inside a [`ToastItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastAction {
    /// Open the settings used to control online saving.
    OpenSettings { label: String },
    /// Select and zoom to an existing board item (e.g. duplicate-image warning).
    ShowItem {
        /// Translated button label rendered in the toast.
        label: String,
        /// Board item ID to select and fit in the viewport.
        item_id: String,
    },
    /// Take a deleted board out of the trash.
    RestoreBoard { label: String, board: String },
    /// Withdraw the offer to give a board to someone.
    CancelTransfer { label: String, board: String },
    /// Import the same `.pur` again as a new board (shown after reopening an earlier import).
    ImportCopy {
        /// Translated button label rendered in the toast.
        label: String,
        /// Original file name.
        name: String,
        /// File content to import.
        bytes: Vec<u8>,
    },
}

/// One queued toast notification displayed in the bottom-right stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastItem {
    /// Monotonic identifier used in node ids (`toasts:item:<id>`).
    pub id: u64,
    /// Primary toast headline.
    pub title: String,
    /// Optional explanatory copy beneath the title.
    pub body: String,
    /// Visual tone (`Notice`, `Warn`, `Error`).
    pub tone: ToastTone,
    /// Timestamp in milliseconds when the toast was created.
    pub created_ms: u64,
    /// Auto-dismiss duration in milliseconds, or `None` to stay until dismissed.
    pub ttl_ms: Option<u64>,
    /// Optional action button shown inside the toast.
    pub action: Option<ToastAction>,
}

/// Top-center alert shown after a remote collaborator deletes many items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionAlert {
    /// Display name of the collaborator who removed items.
    pub author: String,
    /// Number of removed items.
    pub removed: usize,
}

/// Core toast queue and top-center version alert state.
#[derive(Default)]
pub struct State {
    /// Active bottom-right toast stack, oldest first.
    pub items: Vec<ToastItem>,
    /// Active top-center version alert after a remote mass delete, if any.
    pub version_alert: Option<VersionAlert>,
    pub(crate) next_id: u64,
    pub(crate) push_count: u64,
}

/// Push a notice toast that auto-dismisses after [`NOTICE_TTL_MS`].
pub fn push_notice(core: &mut Core, title: impl Into<String>, body: impl Into<String>) -> u64 {
    push_with_ttl(core, title, body, ToastTone::Notice, Some(NOTICE_TTL_MS))
}

pub(crate) fn online_saving_migrated(core: &mut Core) {
    push_with_action(
        core,
        tr("Your boards now save online. You can change this in Settings."),
        "",
        ToastTone::Notice,
        None,
        Some(ToastAction::OpenSettings { label: tr("Open Settings").into_owned() }),
    );
}

/// Push a warning toast that auto-dismisses after [`WARN_TTL_MS`].
pub fn push_warn(core: &mut Core, title: impl Into<String>, body: impl Into<String>) -> u64 {
    push_with_ttl(core, title, body, ToastTone::Warn, Some(WARN_TTL_MS))
}

/// Push a persistent error toast that remains until dismissed by the user.
pub fn push_error(core: &mut Core, title: impl Into<String>, body: impl Into<String>) -> u64 {
    push_with_ttl(core, title, body, ToastTone::Error, None)
}

/// Push a warning toast for a duplicate image with a "Show" action targeting the existing item.
pub fn push_duplicate_warning(core: &mut Core, existing_item_id: impl Into<String>) -> u64 {
    push_with_action(
        core,
        tr("Already on this board"),
        String::new(),
        ToastTone::Warn,
        Some(WARN_TTL_MS),
        Some(ToastAction::ShowItem {
            label: tr("Show").into_owned(),
            item_id: existing_item_id.into(),
        }),
    )
}

/// Push a toast with an explicit tone and optional auto-dismiss timeout.
pub fn push_with_ttl(
    core: &mut Core,
    title: impl Into<String>,
    body: impl Into<String>,
    tone: ToastTone,
    ttl_ms: Option<u64>,
) -> u64 {
    push_with_action(core, title, body, tone, ttl_ms, None)
}

/// Push a toast with an explicit tone, optional auto-dismiss timeout, and optional action button.
pub fn push_with_action(
    core: &mut Core,
    title: impl Into<String>,
    body: impl Into<String>,
    tone: ToastTone,
    ttl_ms: Option<u64>,
    action: Option<ToastAction>,
) -> u64 {
    let title = title.into();
    let body = body.into();
    let now = core.device.now_ms();
    let state = &mut core.sync.toasts;
    state.push_count = state.push_count.wrapping_add(1);
    if let Some(last) = state.items.last_mut()
        && last.title == title
        && last.body == body
        && last.tone == tone
    {
        last.created_ms = now;
        last.ttl_ms = ttl_ms;
        last.action = action;
        return last.id;
    }
    state.next_id = state.next_id.wrapping_add(1).max(1);
    let id = state.next_id;
    state.items.push(ToastItem {
        id,
        title,
        body,
        tone,
        created_ms: now,
        ttl_ms,
        action,
    });
    if state.items.len() > MAX_TOASTS {
        let excess = state.items.len() - MAX_TOASTS;
        state.items.drain(0..excess);
    }
    id
}

/// Dismiss a single toast by id, returning whether one was removed.
pub fn dismiss(core: &mut Core, id: u64) -> bool {
    let before = core.sync.toasts.items.len();
    core.sync.toasts.items.retain(|item| item.id != id);
    core.sync.toasts.items.len() != before
}

fn run_toast_action(core: &mut Core, id: u64) -> Vec<Effect> {
    let Some(pos) = core.sync.toasts.items.iter().position(|item| item.id == id) else {
        return Vec::new();
    };
    let item = core.sync.toasts.items.remove(pos);
    let mut effects = vec![Effect::View];
    if matches!(item.action, Some(ToastAction::OpenSettings { .. })) {
        core.settings.ui_section = Some("system".into());
        effects.extend(core.run_action(crate::action::Action::OpenSettings));
        return effects;
    }
    if let Some(ToastAction::RestoreBoard { board, .. }) = &item.action {
        return match crate::trash::undo(core, board) {
            Ok(_) => effects,
            Err(error) => {
                push_error(core, tr("Couldn't restore the board"), error.to_string());
                effects
            }
        };
    }
    if let Some(ToastAction::CancelTransfer { board, .. }) = &item.action {
        effects.extend(access::cancel_transfer(core, board).unwrap_or_default());
        return effects;
    }
    if let Some(ToastAction::ImportCopy { name, bytes, .. }) = item.action {
        effects.extend(crate::library::import_new_copy(core, &name, bytes));
        return effects;
    }
    if let Some(ToastAction::ShowItem { item_id, .. }) = item.action
        && core.board.as_ref().is_some_and(|b| b.get(&item_id).is_some())
    {
        crate::sync::stop_following(core);
        core.crop_mode = false;
        core.selection = vec![item_id];
        effects.push(Effect::Selection);
        for fx in crate::modes::fit(core, true) {
            if !effects.contains(&fx) {
                effects.push(fx);
            }
        }
    }
    effects
}

/// Show the top-center version alert for a remote mass delete.
pub fn set_version_alert(core: &mut Core, author: impl Into<String>, removed: usize) {
    if removed == 0 {
        return;
    }
    core.sync.toasts.version_alert = Some(VersionAlert { author: author.into(), removed });
}

/// Clear the active version alert.
pub fn clear_version_alert(core: &mut Core) {
    core.sync.toasts.version_alert = None;
}

/// Expire timed-out toasts on `Event::Tick` using the core device clock.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let before = core.sync.toasts.items.len();
    core.sync.toasts.items.retain(|item| {
        item.ttl_ms.is_none_or(|ttl| now.saturating_sub(item.created_ms) < ttl)
    });
    if core.sync.toasts.items.len() != before {
        vec![Effect::View]
    } else {
        Vec::new()
    }
}

/// Whether the signed-in person may answer `board`'s requests from this device. The record names the account: the next
/// one signed in here sees nothing of them.
fn may_approve(core: &Core, board: &str) -> bool {
    access::record(core, board).is_some_and(|r| {
        matches!(access::my_role(core, &r, core.device.now_ms()), Some(access::Role::Owner | access::Role::Manager))
    })
}

/// Open requests of one board that this device may answer (the Share and tab badges).
pub fn request_count(core: &Core, board: &str) -> usize {
    cut!();
    let count = core.access.requests.get(board).map_or(0, |r| r.len());
    if count > 0 && may_approve(core, board) { count } else { 0 }
}

/// One open request, as a system notification shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRequest {
    pub board: String,
    /// Who asks: the verified email, otherwise the device. Stable across reconnects and restarts.
    pub person: String,
    pub title: String,
    pub body: String,
}

/// Every open request this device may answer, over all boards this core knows.
pub fn open_requests(core: &Core) -> Vec<OpenRequest> {
    cut!();
    let mut out = Vec::new();
    for (board, requests) in &core.access.requests {
        if requests.is_empty() || !may_approve(core, board) {
            continue;
        }
        let body = access::board_title(core, board);
        for (node, request) in requests {
            let name = access::request_name(&request.user, request.verified);
            let title = if access::is_upgrade_request(core, board, node) {
                trf("{name} wants to edit", &[("name", &name)])
            } else {
                trf("{name} wants to join", &[("name", &name)])
            };
            let person = if request.verified && !request.user.email.is_empty() {
                request.user.email.clone()
            } else {
                node.clone()
            };
            out.push(OpenRequest { board: board.clone(), person, title, body: body.clone() });
        }
    }
    out
}

/// Boards whose request queue this device holds and may answer, answered ones included.
pub fn request_boards(core: &Core) -> Vec<String> {
    cut!();
    core.access.requests.keys().filter(|board| may_approve(core, board)).cloned().collect()
}

fn active_request_board(core: &Core) -> Option<String> {
    if core.dialog == Some(Panel::Share) {
        return None;
    }
    let is_active = |board: &str| {
        let count = request_count(core, board);
        count > 0 && core.access.dismissed_alert.get(board).copied() != Some(count)
    };
    if let Some(id) = core.board_id.as_deref()
        && is_active(id)
    {
        return Some(id.to_owned());
    }
    core.access
        .requests
        .keys()
        .find(|id| is_active(id))
        .cloned()
}

fn active_wait_board(core: &Core) -> Option<String> {
    if core.dialog == Some(Panel::Share) {
        return None;
    }
    // A link guest who already sees the online copy waits for nothing, whoever is there.
    let waits = |id: &str| core.access.pending.contains_key(id) && crate::keep::link_role(core, id).is_none();
    if let Some(id) = core.board_id.as_deref().filter(|id| waits(id)) {
        return Some(id.to_owned());
    }
    core.access.pending.keys().find(|id| waits(id)).cloned()
}

fn build_owner_request_alert(core: &Core, board: &str) -> Option<Node> {
    let requests = core.access.requests.get(board)?;
    let (first_node, first) = requests.iter().next()?;
    let name = access::request_name(&first.user, first.verified);
    let args = [("name", name.as_str()), ("board", &access::board_title(core, board))];
    let title = if access::is_upgrade_request(core, board, first_node) {
        trf("{name} wants to edit {board}", &args)
    } else {
        trf("{name} wants to join {board}", &args)
    };
    let mut copy = vec![Node::leaf("toasts:access-request:title", Widget::Text { text: title, tone: Tone::Normal })];
    // "Let in" acts at once and anyone can pick a name: show the address Google confirmed and the role it gives.
    let mut about = Vec::new();
    if !first.user.email.is_empty() && first.user.email != name {
        about.push(first.user.email.clone());
    }
    about.push(crate::panels::share::role_label(crate::panels::share::request_role(core, board, first_node)).into_owned());
    if requests.len() > 1 {
        about.push(trf("{count} more waiting", &[("count", &(requests.len() - 1).to_string())]));
    }
    copy.push(Node::leaf("toasts:access-request:body", Widget::Text { text: about.join(", "), tone: Tone::Muted }));
    Some(Node::with(
        "toasts:access-request",
        Widget::Island { solid: true, gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "toasts:access-request:icon",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some("user-plus.svg".into()),
                    dot: false,
                },
            ),
            Node::with(
                "toasts:access-request:copy",
                Widget::Stack { gap: theme::SPACE_1 },
                copy,
            ),
            Node::with(
                "toasts:access-request:actions",
                Widget::Row { gap: theme::SPACE_6 },
                vec![
                    Node::leaf(
                        "toasts:access-request:review",
                        Widget::ActionButton {
                            label: tr("Review").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Ghost,
                            disabled: false,
                        },
                    ),
                    Node::leaf(
                        // The person shown is in the id: a stale or second click never admits someone else.
                        format!("toasts:access-request:approve:{first_node}"),
                        Widget::ActionButton {
                            label: tr("Let in").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Gold,
                            disabled: false,
                        },
                    ),
                    Node::leaf(
                        "toasts:access-request:dismiss",
                        Widget::IconButton {
                            icon: "close.svg".into(),
                            tooltip: tr("Dismiss alert").into_owned(),
                            selected: false,
                            disabled: false,
                        },
                    ),
                ],
            ),
        ],
    ))
}

/// A line over the open board: what happened, a short note, and what to do.
fn board_alert(key: &str, icon: &str, title: String, note: std::borrow::Cow<'static, str>, actions: Vec<Node>) -> Node {
    let mut children = vec![
        Node::leaf(format!("toasts:{key}:icon"), Widget::Badge {
            label: String::new(), tone: BadgeTone::Neutral, icon: Some(icon.into()), dot: false,
        }),
        Node::with(format!("toasts:{key}:copy"), Widget::Stack { gap: theme::SPACE_1 }, vec![
            Node::leaf(format!("toasts:{key}:title"), Widget::Text { text: title, tone: Tone::Normal }),
            Node::leaf(format!("toasts:{key}:body"), Widget::Text { text: note.into_owned(), tone: Tone::Muted }),
        ]),
    ];
    if !actions.is_empty() {
        children.push(Node::with(format!("toasts:{key}:actions"), Widget::Row { gap: theme::SPACE_6 }, actions));
    }
    Node::with(format!("toasts:{key}"), Widget::Island { solid: true, gap: theme::SPACE_12 }, children)
}

fn alert_button(id: &str, label: std::borrow::Cow<'static, str>, kind: ButtonKind) -> Node {
    Node::leaf(id, Widget::ActionButton { label: label.into_owned(), icon: None, shortcut: None, kind, disabled: false })
}

/// The owner deleted the open board: this copy is all that is left of it here.
fn build_gone_alert(core: &Core, board: &str) -> Node {
    let title = match access::owner_info(core, board) {
        Some((name, email)) if !access::display_name(&name, &email).is_empty() =>
            trf("{name} deleted this board", &[("name", &access::display_name(&name, &email))]),
        _ => tr("The owner deleted this board").into_owned(),
    };
    if !core.caps.library {
        return board_alert("board-gone", "trash.svg", title, tr("Ask the owner if you still need it."), Vec::new());
    }
    board_alert("board-gone", "trash.svg", title, tr("Keep a copy to go on working."), vec![
        alert_button("toasts:board-gone:remove", tr("Remove from this device"), ButtonKind::Ghost),
        alert_button("toasts:board-gone:keep", tr("Keep a copy"), ButtonKind::Gold),
    ])
}

/// Someone wants to give the open board to the person here.
fn offer_open(core: &Core) -> Option<&str> {
    let board = core.board_id.as_deref()?;
    (core.dialog != Some(Panel::Share) && !core.setting_drafts.contains_key(&offer_key(board))
        && access::offered_to_me(core, board)).then_some(board)
}

fn offer_key(board: &str) -> String { format!(":toasts:offer-later:{board}") }

fn build_offer_alert(core: &Core, board: &str) -> Node {
    let name = access::owner_info(core, board).map(|(name, email)| access::display_name(&name, &email)).unwrap_or_default();
    board_alert("board-offer", "user-plus.svg", trf("{name} wants to give you this board", &[("name", &name)]),
        tr("You decide who gets in."), vec![
            alert_button("toasts:board-offer:later", tr("Not now"), ButtonKind::Ghost),
            alert_button("toasts:board-offer:take", tr("Take it"), ButtonKind::Gold),
        ])
}

/// A member asked this signer for a link to pass on: one button sends it.
fn build_invite_ask_alert(core: &Core) -> Option<Node> {
    let (board, node) = core.access.invite_asks.iter().find_map(|(b, nodes)| nodes.iter().next().map(|n| (b, n)))?;
    let name = access::person_name(core, board, node).unwrap_or_else(|| tr("Someone").into_owned());
    let title = trf("{name} wants to invite people to {board}", &[("name", &name), ("board", &access::board_title(core, board))]);
    let btn = |id: String, label: std::borrow::Cow<'static, str>, kind: ButtonKind| Node::leaf(id, Widget::ActionButton {
        label: label.into_owned(), icon: None, shortcut: None, kind, disabled: false,
    });
    Some(Node::with("toasts:invite-ask", Widget::Island { solid: true, gap: theme::SPACE_12 }, vec![
        Node::leaf("toasts:invite-ask:icon", Widget::Badge {
            label: String::new(), tone: BadgeTone::Neutral, icon: Some("user-plus.svg".into()), dot: false,
        }),
        Node::with("toasts:invite-ask:copy", Widget::Stack { gap: theme::SPACE_1 }, vec![
            Node::leaf("toasts:invite-ask:title", Widget::Text { text: title, tone: Tone::Normal }),
            Node::leaf("toasts:invite-ask:body", Widget::Text {
                text: tr("Send them a link they can pass on.").into_owned(), tone: Tone::Muted,
            }),
        ]),
        Node::with("toasts:invite-ask:actions", Widget::Row { gap: theme::SPACE_6 }, vec![
            btn(format!("toasts:invite-ask:dismiss:{board}|{node}"), tr("Not now"), ButtonKind::Ghost),
            btn(format!("toasts:invite-ask:send:{board}|{node}"), tr("Send link"), ButtonKind::Gold),
        ]),
    ]))
}

fn build_guest_wait_alert(core: &Core, board: &str) -> Node {
    let state = crate::panels::share::guest_state(core, board);
    let mut copy = vec![Node::leaf(
        "toasts:access-wait:title",
        Widget::Text { text: state.heading, tone: Tone::Normal },
    )];
    copy.extend(state.detail.map(|text| Node::leaf("toasts:access-wait:body", Widget::Text { text, tone: Tone::Muted })));
    let children = vec![
        Node::leaf(
            "toasts:access-wait:icon",
            Widget::Badge {
                label: String::new(),
                tone: BadgeTone::Neutral,
                icon: Some("hourglass.svg".into()),
                dot: false,
            },
        ),
        Node::with(
            "toasts:access-wait:copy",
            Widget::Stack { gap: theme::SPACE_1 },
            copy,
        ),
        Node::with(
            "toasts:access-wait:actions",
            Widget::Row { gap: theme::SPACE_6 },
            vec![Node::leaf(
                "toasts:access-wait:cancel",
                Widget::ActionButton {
                    label: tr("Cancel").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            )],
        ),
    ];
    Node::with(
        "toasts:access-wait",
        Widget::Island { solid: true, gap: theme::SPACE_12 },
        children,
    )
}

fn build_version_alert(alert: &VersionAlert) -> Node {
    let title = if alert.removed == 1 {
        trf("{author} removed 1 item", &[("author", &alert.author)])
    } else {
        let count = alert.removed.to_string();
        trf("{author} removed {count} items", &[("author", &alert.author), ("count", &count)])
    };
    Node::with(
        "toasts:version-alert",
        Widget::Toast {
            title,
            body: tr("The board from just before this is saved in Version history.").into_owned(),
            tone: ToastTone::Warn,
            dismissible: true,
        },
        vec![Node::leaf(
            "toasts:version-alert:review",
            Widget::ActionButton {
                label: tr("Review").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Gold,
                disabled: false,
            },
        )],
    )
}

fn build_busy_pill(message: &str) -> Node {
    Node::with(
        "toasts:busy",
        Widget::Island { solid: true, gap: theme::SPACE_9 },
        vec![
            Node::leaf(
                "toasts:busy:icon",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Gold,
                    icon: Some("spinner.svg".into()),
                    dot: false,
                },
            ),
            Node::leaf("toasts:busy:label", Widget::Text { text: message.into(), tone: Tone::Normal }),
        ],
    )
}

fn build_board_lock_alert(machine: &str) -> Node {
    Node::with(
        "toasts:board-lock",
        Widget::Toast {
            title: trf("Open on {machine}. Changes here aren't saved.", &[("machine", &machine)]),
            body: String::new(),
            tone: ToastTone::Warn,
            dismissible: false,
        },
        vec![Node::leaf(
            "toasts:board-lock:open-anyway",
            Widget::ActionButton {
                label: tr("Open anyway").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        )],
    )
}

fn build_startup_error(title: &str, detail: &str, has_custom_folder: bool) -> Node {
    let mut actions = vec![Node::leaf(
        "toasts:startup-error:retry",
        Widget::ActionButton {
            label: "Retry".into(),
            icon: Some("retry.svg".into()),
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: false,
        },
    )];
    if has_custom_folder {
        actions.push(Node::leaf(
            "toasts:startup-error:use-default",
            Widget::ActionButton {
                label: tr("Use default folder").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
    }
    Node::with(
        "toasts:startup-error",
        Widget::Island { solid: true, gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "toasts:startup-error:icon",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Danger,
                    icon: Some("error-circle.svg".into()),
                    dot: false,
                },
            ),
            Node::with(
                "toasts:startup-error:copy",
                Widget::Stack { gap: theme::SPACE_2 },
                vec![
                    Node::leaf("toasts:startup-error:title", Widget::Text { text: title.into(), tone: Tone::Normal }),
                    Node::leaf("toasts:startup-error:body", Widget::Text { text: detail.into(), tone: Tone::Muted }),
                ],
            ),
            Node::with(
                "toasts:startup-error:actions",
                Widget::Row { gap: theme::SPACE_6 },
                actions,
            ),
        ],
    )
}

fn build_update_banner(core: &Core) -> Option<Node> {
    // About already shows the ready update with its own Restart button (`05-about.html`).
    if !core.caps.updates || core.media.update_banner_dismissed || core.dialog == Some(crate::ui::Panel::About) {
        return None;
    }
    let restarting = matches!(core.settings.update_status(), UpdateStatus::Restarting { .. });
    match core.settings.update_status() {
        UpdateStatus::Ready { version, .. } | UpdateStatus::Restarting { version, .. } => Some(Node::with(
            "toasts:update-banner",
            Widget::Island { solid: true, gap: theme::SPACE_10 },
            vec![
                Node::leaf(
                    "toasts:update-banner:badge",
                    Widget::Badge {
                        label: tr("An update is ready").into_owned(),
                        tone: BadgeTone::Live,
                        icon: None,
                        dot: true,
                    },
                ),
                Node::leaf(
                    "toasts:update-banner:ver",
                    Widget::Kbd { keys: format!("MiRef {version}"), boxed: false },
                ),
                Node::leaf("toasts:update-banner:sep", Widget::Divider),
                Node::leaf(
                    "toasts:update-banner:apply",
                    Widget::ActionButton {
                        label: tr("Save and update").into_owned(),
                        icon: Some(if restarting { "spinner.svg" } else { "refresh.svg" }.into()),
                        shortcut: None,
                        kind: ButtonKind::Gold,
                        disabled: restarting,
                    },
                ),
                Node::leaf(
                    "toasts:update-banner:notes",
                    Widget::ActionButton {
                        label: tr("What's new").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: false,
                    },
                ),
                Node::leaf(
                    "toasts:update-banner:later",
                    Widget::ActionButton {
                        label: tr("Later").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: restarting,
                    },
                ),
            ],
        )),
        UpdateStatus::Available { version, .. } => Some(Node::with(
            "toasts:update-banner",
            Widget::Island { solid: true, gap: theme::SPACE_10 },
            vec![
                Node::leaf(
                    "toasts:update-banner:badge",
                    Widget::Badge {
                        label: trf("MiRef {version} is available", &[("version", version)]),
                        tone: BadgeTone::Gold,
                        icon: None,
                        dot: true,
                    },
                ),
                Node::leaf("toasts:update-banner:sep", Widget::Divider),
                Node::leaf(
                    "toasts:update-banner:download",
                    Widget::ActionButton {
                        label: tr("Download update").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Gold,
                        disabled: false,
                    },
                ),
                Node::leaf(
                    "toasts:update-banner:notes",
                    Widget::ActionButton {
                        label: tr("What's new").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: false,
                    },
                ),
                Node::leaf(
                    "toasts:update-banner:later",
                    Widget::ActionButton {
                        label: tr("Dismiss").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: false,
                    },
                ),
            ],
        )),
        UpdateStatus::Downloading { version, received, total } => {
            let label = if *total > 0 && *received >= *total {
                tr("Verifying update…").into_owned()
            } else if *total > 0 {
                let pct = (*received * 100 / *total).min(100).to_string();
                trf("Downloading MiRef {version} ({pct}%)…", &[("version", version), ("pct", &pct)])
            } else {
                tr("Downloading update…").into_owned()
            };
            Some(Node::with(
                "toasts:update-banner",
                Widget::Island { solid: true, gap: theme::SPACE_10 },
                vec![
                    Node::leaf(
                        "toasts:update-banner:badge",
                        Widget::Badge {
                            label,
                            tone: BadgeTone::Gold,
                            icon: Some("spinner.svg".into()),
                            dot: false,
                        },
                    ),
                ],
            ))
        }
        UpdateStatus::UpToDate | UpdateStatus::Checking | UpdateStatus::Failed(_) => None,
    }
}

/// One signed server notice, styled like the startup alert. Only shown when no update banner is
/// pending (the update banner wins) and the build has software updates.
fn build_notice_banner(core: &Core) -> Option<Node> {
    if !core.caps.updates {
        return None;
    }
    let notice = crate::notice::select_banner(&core.media.notices, core.device.now_ms())?;
    let lang = crate::i18n::lang().code();
    let (tone, icon) = match notice.level() {
        crate::notice::Level::Warning => (BadgeTone::Warn, "alert-triangle.svg"),
        crate::notice::Level::Info => (BadgeTone::Neutral, "info-circle.svg"),
    };
    let mut actions = Vec::new();
    if notice.link().is_some() {
        actions.push(Node::leaf(
            "toasts:notice:link",
            Widget::ActionButton {
                label: tr("Learn more").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: false,
            },
        ));
    }
    actions.push(Node::leaf(
        "toasts:notice:dismiss",
        Widget::ActionButton {
            label: tr("Dismiss").into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: false,
        },
    ));
    Some(Node::with(
        "toasts:notice",
        Widget::Island { solid: true, gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "toasts:notice:badge",
                Widget::Badge { label: String::new(), tone, icon: Some(icon.into()), dot: false },
            ),
            Node::with(
                "toasts:notice:copy",
                Widget::Stack { gap: theme::SPACE_2 },
                vec![
                    Node::leaf(
                        "toasts:notice:title",
                        Widget::Text { text: notice.title(lang).to_owned(), tone: Tone::Normal },
                    ),
                    Node::leaf(
                        "toasts:notice:body",
                        Widget::Text { text: notice.body(lang).to_owned(), tone: Tone::Muted },
                    ),
                ],
            ),
            Node::with("toasts:notice:actions", Widget::Row { gap: theme::SPACE_6 }, actions),
        ],
    ))
}

/// "Loading pictures 14/32 44%" over a bar. Label, count and percent have places of their own, so running digits move nothing.
fn build_loading_pill(progress: crate::sync::LoadProgress) -> Node {
    let number = |id: &str, text: String| Node::leaf(id, Widget::TextStyled { text, tone: Tone::Normal, style: crate::ui::TextStyle::TabularValue });
    Node::with("toasts:loading", Widget::Island { solid: true, gap: theme::SPACE_8 }, vec![
        Node::leaf("toasts:loading:label", Widget::Text { text: tr("Loading pictures").into_owned(), tone: Tone::Muted }),
        number("toasts:loading:count", format!("{}/{}", progress.loaded, progress.total)),
        number("toasts:loading:percent", format!("{}%", progress.percent)),
        Node::leaf("toasts:loading:bar", Widget::Progress { percent: Some(progress.percent) }),
    ])
}

/// Build the toasts, busy pill, startup error, update banner and top-center alerts tree.
pub fn build(core: &Core) -> Option<Node> {
    let mut alerts = Vec::new();
    if let Some(msg) = core.media.busy.as_deref() {
        alerts.push(build_busy_pill(&crate::i18n::tr_str(msg)));
    }
    if let Some((title, detail)) = &core.media.startup_error {
        alerts.push(build_startup_error(title, detail, !core.library_folder().is_empty()));
    }
    if let Some(progress) = crate::sync::load_progress(core) {
        alerts.push(build_loading_pill(progress));
    }
    if core.board.is_some()
        && let Some(machine) = core.library.locked_by.as_deref()
    {
        alerts.push(build_board_lock_alert(machine));
    }
    if let Some(board) = active_request_board(core)
        && let Some(alert) = build_owner_request_alert(core, &board)
    {
        alerts.push(alert);
    }
    // Shown even over Share: the dialog has no other place for it.
    if let Some(alert) = build_invite_ask_alert(core) {
        alerts.push(alert);
    }
    if let Some(board) = active_wait_board(core)
    {
        alerts.push(build_guest_wait_alert(core, &board));
    }
    if !crate::EMBED && core.board.is_some() && let Some(board) = core.board_id.as_deref() {
        if crate::keep::deleted_by_owner(core, board) { alerts.push(build_gone_alert(core, board)); }
        if let Some(board) = offer_open(core) { alerts.push(build_offer_alert(core, board)); }
    }
    alerts.extend(crate::panels::devices::request_alerts(core));
    if core.caps.library && let Some(version_alert) = &core.sync.toasts.version_alert {
        alerts.push(build_version_alert(version_alert));
    }
    let update_banner = build_update_banner(core);
    // The update banner wins over a notice; the notice only fills the island when no update is due.
    let notice_banner = if update_banner.is_none() { build_notice_banner(core) } else { None };

    let mut stack_items: Vec<Node> = core
        .sync
        .toasts
        .items
        .iter()
        .map(|item| {
            let children = match &item.action {
                Some(ToastAction::ShowItem { label, .. } | ToastAction::ImportCopy { label, .. }
                    | ToastAction::OpenSettings { label } | ToastAction::RestoreBoard { label, .. }
                    | ToastAction::CancelTransfer { label, .. }) => vec![Node::leaf(
                    format!("toasts:item:{}:action", item.id),
                    Widget::ActionButton {
                        label: label.clone(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: false,
                    },
                )],
                None => Vec::new(),
            };
            Node::with(
                format!("toasts:item:{}", item.id),
                Widget::Toast {
                    title: item.title.clone(),
                    body: item.body.clone(),
                    tone: item.tone,
                    dismissible: true,
                },
                children,
            )
        })
        .collect();
    if !core.auth.error.is_empty() && !core.auth.error_dismissed {
        // A join that waited in the background until its sign-in ran out: nothing failed.
        let again = core.auth.error == tr("Sign in again");
        let actions = if core.auth.configured == Some(false) {
            Vec::new()
        } else {
            vec![Node::leaf(
                "toasts:auth-error:retry",
                Widget::ActionButton {
                    label: tr("Retry").into_owned(),
                    icon: Some("retry.svg".into()),
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: core.auth.busy,
                },
            )]
        };
        stack_items.push(Node::with(
            "toasts:auth-error",
            Widget::Toast {
                title: if again { core.auth.error.clone() } else { tr("Google sign-in failed").into_owned() },
                body: if again { String::new() } else { core.auth.error.clone() },
                tone: ToastTone::Error,
                dismissible: true,
            },
            actions,
        ));
    }

    if alerts.is_empty() && stack_items.is_empty() && update_banner.is_none() && notice_banner.is_none() {
        return None;
    }

    let mut children = Vec::new();
    if !alerts.is_empty() {
        children.push(Node::with("toasts:alerts", Widget::Stack { gap: theme::SPACE_12 }, alerts));
    }
    if let Some(banner) = update_banner {
        children.push(banner);
    } else if let Some(banner) = notice_banner {
        children.push(banner);
    }
    if !stack_items.is_empty() {
        children.push(Node::with("toasts:stack", Widget::Stack { gap: theme::SPACE_10 }, stack_items));
    }
    Some(Node::with("toasts", Widget::Stack { gap: theme::SPACE_12 }, children))
}

/// Apply a user click on a toast or floating alert node.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if value != Value::Click {
        return Vec::new();
    }
    // The "Add this device?" alert over an open board carries the Devices panel's buttons.
    if id.starts_with("devices:request:") {
        return crate::panels::devices::handle(core, id, value).unwrap_or_default();
    }
    if let Some(raw) = id.strip_prefix("toasts:item:") {
        if let Some(id_str) = raw.strip_suffix(":action")
            && let Ok(toast_id) = id_str.parse::<u64>()
        {
            return run_toast_action(core, toast_id);
        }
        if let Ok(toast_id) = raw.parse::<u64>() && dismiss(core, toast_id) {
            return vec![Effect::View];
        }
        return Vec::new();
    }
    match id {
        "toasts:version-alert" => {
            clear_version_alert(core);
            vec![Effect::View]
        }
        "toasts:version-alert:review" => {
            clear_version_alert(core);
            if !core.caps.library {
                return vec![Effect::View];
            }
            let mut effects = crate::versions::show(core);
            effects.push(Effect::View);
            effects
        }
        "toasts:board-gone:remove" | "toasts:board-gone:keep" if !crate::EMBED && core.caps.library => {
            let Some(board) = core.board_id.clone().filter(|b| crate::keep::deleted_by_owner(core, b)) else { return Vec::new() };
            if id.ends_with(":remove") { return crate::devsync::delete_plain(core, &board); }
            match crate::devsync::keep_own_copy(core, &board) {
                Ok(effects) => {
                    push_notice(core, tr("This copy is yours now"), "");
                    effects
                }
                Err(error) => {
                    push_error(core, tr("Couldn't copy the board"), error.to_string());
                    vec![Effect::View]
                }
            }
        }
        "toasts:board-offer:later" | "toasts:board-offer:take" if !crate::EMBED => {
            let Some(board) = offer_open(core).map(str::to_owned) else { return Vec::new() };
            if id.ends_with(":later") {
                core.setting_drafts.insert(offer_key(&board), "1".into());
                return vec![Effect::View];
            }
            match access::accept_transfer(core, &board) {
                Ok(mut effects) => {
                    push_notice(core, tr("This board is yours now"), "");
                    effects.push(Effect::View);
                    effects
                }
                Err(error) => {
                    push_error(core, tr("Couldn't update sharing"), error.to_string());
                    vec![Effect::View]
                }
            }
        }
        "toasts:access-request:review" => {
            core.access.share_board = active_request_board(core);
            core.dialog = Some(Panel::Share);
            vec![Effect::View]
        }
        // A click on the system notification: Share on that board.
        _ if !crate::EMBED && id.starts_with("toasts:access-request:open:") => {
            let board = &id["toasts:access-request:open:".len()..];
            if request_count(core, board) == 0 { return Vec::new(); }
            core.access.share_board = Some(board.to_owned());
            core.popover = None;
            core.dialog = Some(Panel::Share);
            vec![Effect::View]
        }
        _ if !crate::EMBED && id.starts_with("toasts:invite-ask:") => {
            let Some((action, target)) = id["toasts:invite-ask:".len()..].split_once(':') else { return Vec::new() };
            let Some((board, node)) = target.split_once('|') else { return Vec::new() };
            if !core.access.invite_asks.get(board).is_some_and(|n| n.contains(node)) { return Vec::new(); }
            let (board, node) = (board.to_owned(), node.to_owned());
            match action {
                "send" => crate::panels::share::send_link_to(core, &board, &node),
                "dismiss" => {
                    access::drop_invite_ask(core, &board, &node);
                    vec![Effect::View]
                }
                _ => Vec::new(),
            }
        }
        _ if !crate::EMBED && id.starts_with("toasts:access-request:approve:") => {
            let node = id["toasts:access-request:approve:".len()..].to_owned();
            let Some(board) = active_request_board(core) else { return Vec::new() };
            if !core.access.requests.get(&board).is_some_and(|r| r.contains_key(&node)) { return Vec::new(); }
            let role = crate::panels::share::request_role(core, &board, &node);
            match access::approve(core, &board, &node, role) {
                Ok(mut effects) => {
                    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
                    effects
                }
                Err(error) => {
                    let msg = error.to_string();
                    push_error(core, tr("Couldn't update sharing"), msg.clone());
                    vec![Effect::Error(msg), Effect::View]
                }
            }
        }
        "toasts:access-request:dismiss" => {
            if let Some(board) = active_request_board(core) {
                let count = core.access.requests.get(&board).map_or(0, |r| r.len());
                core.access.dismissed_alert.insert(board, count);
                return vec![Effect::View];
            }
            Vec::new()
        }
        "toasts:access-wait:cancel" => {
            if let Some(board) = active_wait_board(core) {
                let waiting_current =
                    core.board_id.as_deref() == Some(board.as_str()) && core.waiting_for_access();
                core.access.notice.remove(&board);
                let mut effects = crate::sync::leave(core, &board);
                if waiting_current {
                    if !core.caps.library {
                        effects.extend(crate::access::show_ended(
                            core,
                            &board,
                            tr("Request cancelled").into_owned(),
                        ));
                    } else {
                        crate::library::release_writer(core, &board);
                        core.board = None;
                        core.board_id = None;
                        core.selection.clear();
                        core.popover = None;
                        effects.push(Effect::BoardChanged);
                    }
                }
                return effects;
            }
            Vec::new()
        }
        "toasts:auth-error" => {
            core.auth.error_dismissed = true;
            vec![Effect::View]
        }
        "toasts:auth-error:retry" => crate::auth::retry(core),
        "toasts:startup-error:retry" => {
            vec![Effect::RetryStartup, Effect::View]
        }
        "toasts:startup-error:use-default" => {
            crate::library::use_default_folder(core)
        }
        "toasts:board-lock:open-anyway" => {
            crate::library::open_anyway(core)
        }
        "toasts:update-banner:apply" => {
            if !core.caps.updates {
                return Vec::new();
            }
            crate::media::apply_update(core)
        }
        "toasts:update-banner:download" => {
            if !core.caps.updates {
                return Vec::new();
            }
            if let UpdateStatus::Available { download_url, .. } = core.settings.update_status() {
                return match crate::media::validate_http_url(download_url) {
                    Ok(valid) => vec![Effect::OpenUrl(valid)],
                    Err(msg) => vec![Effect::Error(msg)],
                };
            }
            Vec::new()
        }
        "toasts:update-banner:notes" => {
            if !core.caps.updates {
                return Vec::new();
            }
            crate::panels::about::open_whats_new(core)
        }
        "toasts:update-banner:later" => {
            if matches!(core.settings.update_status(), UpdateStatus::Restarting { .. }) {
                return Vec::new();
            }
            core.media.update_banner_dismissed = true;
            vec![Effect::View]
        }
        "toasts:notice:link" => {
            if !core.caps.updates {
                return Vec::new();
            }
            let Some(link) = crate::notice::select_banner(&core.media.notices, core.device.now_ms())
                .and_then(|notice| notice.link().map(str::to_owned))
            else {
                return Vec::new();
            };
            match crate::media::validate_http_url(&link) {
                Ok(valid) => vec![Effect::OpenUrl(valid)],
                Err(msg) => vec![Effect::Error(msg)],
            }
        }
        "toasts:notice:dismiss" => {
            if !core.caps.updates {
                return Vec::new();
            }
            let Some(id) = crate::notice::select_banner(&core.media.notices, core.device.now_ms())
                .map(|notice| notice.id().to_owned())
            else {
                return Vec::new();
            };
            core.media.notices.retain(|notice| notice.id() != id);
            // Move the banner selection to the next notice so the redraw already reflects it.
            let _ = crate::notice::banner_tick(core);
            vec![Effect::DismissNotice(id), Effect::View]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::tests::{core as access_core, shared};
    use crate::access::{Pending, Request, Role};
    use crate::{Device, Event, Store};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct Mem(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
    impl Store for Mem {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
    }

    struct ClockDevice(Rc<Cell<u64>>);
    impl Device for ClockDevice {
        fn now_ms(&self) -> u64 { self.0.get() }
        fn node_id(&self) -> String { String::new() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    #[test]
    fn toast_queue_expires_on_tick_and_dismisses() {
        let now = Rc::new(Cell::new(10_000));
        let mut core = Core::new(Box::new(Mem::default()), 1);
        core.set_device(Box::new(ClockDevice(now.clone())));
        assert!(build(&core).is_none());

        let notice_id = push_notice(&mut core, "Link copied", "Send the link to the people you want to invite.");
        let err_id = push_error(
            &mut core,
            "Could not export PureRef file",
            "Not enough free disk space on Macintosh HD (142 MiB required).",
        );
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find(&format!("toasts:item:{notice_id}")).unwrap().widget,
            Widget::Toast { title, body, tone: ToastTone::Notice, dismissible: true }
                if title == "Link copied" && body == "Send the link to the people you want to invite."
        ));
        assert!(matches!(
            &tree.find(&format!("toasts:item:{err_id}")).unwrap().widget,
            Widget::Toast { title, tone: ToastTone::Error, .. }
                if title == "Could not export PureRef file"
        ));

        now.set(10_000 + NOTICE_TTL_MS - 1);
        assert!(core.dispatch(Event::Tick, &Default::default()).is_empty());
        assert_eq!(core.sync.toasts.items.len(), 2);

        now.set(10_000 + NOTICE_TTL_MS);
        let effects = core.dispatch(Event::Tick, &Default::default());
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.sync.toasts.items.len(), 1);
        assert_eq!(core.sync.toasts.items[0].id, err_id);

        handle(&mut core, &format!("toasts:item:{err_id}"), Value::Click);
        assert!(build(&core).is_none());
    }

    #[test]
    fn access_and_version_alerts_match_demo_strings() {
        let mut owner = access_core(7);
        crate::access::tests::shared_by_me(&mut owner, "peer-a", Role::Editor);
        owner.board_id = Some("board-1".into());
        owner.board = Some(crate::doc::Board::from_items("9682 Art direction", vec![], 1).unwrap());
        let reqs = owner.access.requests.entry("board-1".into()).or_default();
        reqs.insert("n1".into(), Request {
            node: "n1".into(), link: None, verified: true,
            user: crate::auth::User {
                name: "Kien Pham".into(), email: "kien.pham@example.com".into(), ..Default::default()
            },
        });
        reqs.insert("n2".into(), Request {
            node: "n2".into(), link: None, verified: true,
            user: crate::auth::User {
                name: "Sofia Chen".into(), email: "sofia.chen@example.com".into(), ..Default::default()
            },
        });
        set_version_alert(&mut owner, "Ana Nguyen", 12);

        let tree = build(&owner).unwrap();
        assert!(matches!(
            &tree.find("toasts:access-request:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Kien Pham wants to join 9682 Art direction"
        ));
        assert!(matches!(
            &tree.find("toasts:access-request:body").unwrap().widget,
            Widget::Text { text, .. } if text == "kien.pham@example.com, Can edit, 1 more waiting"
        ));
        assert!(matches!(
            &tree.find("toasts:version-alert").unwrap().widget,
            Widget::Toast { title, body, tone: ToastTone::Warn, dismissible: true }
                if title == "Ana Nguyen removed 12 items"
                    && body == "The board from just before this is saved in Version history."
        ));

        // "Let in" admits the person shown, without opening Share; the next one takes the place.
        handle(&mut owner, "toasts:access-request:approve:n1", Value::Click);
        assert!(owner.dialog.is_none());
        // A second (stale) click on Kien's button never admits Sofia, who now shows.
        handle(&mut owner, "toasts:access-request:approve:n1", Value::Click);
        assert!(!access::record(&owner, "board-1").unwrap().body.members.iter().any(|m| m.email == "sofia.chen@example.com"));
        let record = access::record(&owner, "board-1").unwrap();
        assert!(record.body.members.iter().any(|m| m.email == "kien.pham@example.com" && m.role == Role::Editor));
        assert!(matches!(
            &build(&owner).unwrap().find("toasts:access-request:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Sofia Chen wants to join 9682 Art direction"
        ));

        handle(&mut owner, "toasts:access-request:dismiss", Value::Click);
        assert!(build(&owner).unwrap().find("toasts:access-request").is_none());

        handle(&mut owner, "toasts:version-alert:review", Value::Click);
        assert_eq!(owner.dialog, Some(Panel::Versions));
        assert!(owner.sync.toasts.version_alert.is_none());

        let mut guest = access_core(8);
        guest.board_id = Some("board-1".into());
        guest.access.pending.insert("board-1".into(), Pending {
            owner: owner.device.node_id(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None,
        });
        let guest_tree = build(&guest).unwrap();
        assert!(matches!(
            &guest_tree.find("toasts:access-wait:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Waiting for approval"
        ));
        assert!(guest_tree.find("toasts:access-wait:body").is_none(), "no redundant help line");
        handle(&mut guest, "toasts:access-wait:cancel", Value::Click);
        assert!(!guest.access.pending.contains_key("board-1"));
    }

    fn asking(core: &mut Core, node: &str, email: &str) {
        core.access.requests.entry("board-1".into()).or_default().insert(node.into(), Request {
            node: node.into(), link: None, verified: true,
            user: crate::auth::User { name: "Linh P.".into(), email: email.into(), ..Default::default() },
        });
    }

    /// A second device that pinned the owner of board-1 and is listed there with `role`.
    fn member_core(role: Role) -> Core {
        use crate::panels::share::tests::joined_guest;
        let (owner, mut member) = joined_guest(Role::Viewer);
        let mut body = access::record(&owner, "board-1").unwrap().body;
        let node = member.device.node_id();
        body.guests.retain(|g| g.node != node);
        body.members.retain(|m| !m.nodes.contains(&node));
        body.members.push(access::Member {
            email: "user8@example.com".into(), name: "User 8".into(), role,
            nodes: vec![node], picture: String::new(), expires_ms: None, sub: String::new(),
        });
        body.rev += 1;
        let record = access::sign(&owner, body).unwrap();
        member.access.records.insert("board-1".into(), record);
        assert!(access::record(&member, "board-1").is_some());
        member
    }

    #[test]
    fn manager_who_is_not_the_owner_sees_the_alert() {
        let mut manager = member_core(Role::Manager);
        asking(&mut manager, "n1", "linh.p@example.com");
        assert!(build(&manager).unwrap().find("toasts:access-request:approve:n1").is_some());
        assert_eq!(request_count(&manager, "board-1"), 1);
    }

    #[test]
    fn viewer_gets_no_alert_and_no_count() {
        let mut viewer = member_core(Role::Viewer);
        asking(&mut viewer, "n1", "linh.p@example.com");
        assert!(build(&viewer).is_none());
        assert_eq!(request_count(&viewer, "board-1"), 0);
        assert!(open_requests(&viewer).is_empty());
    }

    #[test]
    fn count_clears_when_answered_and_survives_dismiss() {
        let mut owner = access_core(7);
        crate::access::tests::shared_by_me(&mut owner, "peer-a", Role::Editor);
        owner.board_id = Some("board-1".into());
        asking(&mut owner, "n1", "linh.p@example.com");
        handle(&mut owner, "toasts:access-request:dismiss", Value::Click);
        assert_eq!(request_count(&owner, "board-1"), 1);
        let open = open_requests(&owner);
        assert_eq!((open[0].person.as_str(), open[0].title.as_str()), ("linh.p@example.com", "Linh P. wants to join"));
        access::deny(&mut owner, "board-1", "n1").unwrap();
        assert_eq!(request_count(&owner, "board-1"), 0);
        assert!(open_requests(&owner).is_empty());
    }

    #[test]
    fn the_next_account_on_this_device_sees_no_requests_of_the_last_one() {
        let mut owner = access_core(7);
        crate::access::tests::shared_by_me(&mut owner, "peer-a", Role::Editor);
        asking(&mut owner, "n1", "linh.p@example.com");
        assert_eq!(request_count(&owner, "board-1"), 1);
        owner.auth.user = Some(crate::auth::User { sub: "other".into(), email: "other@example.com".into(), ..Default::default() });
        assert_eq!(request_count(&owner, "board-1"), 0);
        assert!(open_requests(&owner).is_empty() && build(&owner).is_none());
    }

    #[test]
    fn signed_out_device_counts_nothing() {
        let mut owner = access_core(7);
        shared(&mut owner, "peer-a", Role::Editor);
        asking(&mut owner, "n1", "linh.p@example.com");
        owner.auth.user = None;
        assert_eq!(request_count(&owner, "board-1"), 0);
    }

    #[test]
    fn notification_click_opens_share_on_that_board() {
        let mut owner = access_core(7);
        crate::access::tests::shared_by_me(&mut owner, "peer-a", Role::Editor);
        asking(&mut owner, "n1", "linh.p@example.com");
        handle(&mut owner, "toasts:access-request:open:board-1", Value::Click);
        assert_eq!(owner.dialog, Some(Panel::Share));
        assert_eq!(owner.access.share_board.as_deref(), Some("board-1"));
    }

    #[test]
    fn background_join_alert_updates_when_the_owner_is_unreachable() {
        let (mut guest, clock) = access::tests::core_with_clock(8);
        let board = "board-1";
        let since = clock.get();
        guest.access.pending.insert(board.into(), access::Pending {
            owner: "offline".into(), since, asked_at: None, approval_confirmed: false, retried: false, grant: None,
        });
        for (elapsed, expected) in [
            (14_999, "Connecting…"),
            (15_000, "Owner offline"),
        ] {
            clock.set(since + elapsed);
            assert!(matches!(&build(&guest).unwrap().find("toasts:access-wait:title").unwrap().widget,
                Widget::Text { text, .. } if text == expected));
        }
    }

    #[test]
    fn notice_banner_yields_to_the_update_and_dismisses_with_one_effect() {
        use crate::library::tests::setup;
        use crate::notice::{Level, sample};
        let (mut core, _, _) = setup();
        core.media.notices = vec![sample("info-1", Level::Info, Some("https://miref.e18.us/"), None, None)];

        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("toasts:notice:badge").unwrap().widget,
            Widget::Badge { tone: BadgeTone::Neutral, .. }
        ));
        assert!(matches!(
            &tree.find("toasts:notice:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Title info-1"
        ));
        assert!(matches!(
            &tree.find("toasts:notice:body").unwrap().widget,
            Widget::Text { text, .. } if text == "First line of info-1\nSecond line"
        ));
        assert_eq!(
            handle(&mut core, "toasts:notice:link", Value::Click),
            vec![Effect::OpenUrl("https://miref.e18.us/".into())]
        );

        // A stored link is validated again at click time instead of being trusted.
        core.media.notices = vec![sample("info-1", Level::Info, Some("javascript:alert(1)"), None, None)];
        assert!(matches!(handle(&mut core, "toasts:notice:link", Value::Click).as_slice(), [Effect::Error(_)]));

        core.media.notices = vec![
            sample("warn-1", Level::Warning, None, None, None),
            sample("info-1", Level::Info, Some("https://miref.e18.us/"), None, None),
        ];
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("toasts:notice:badge").unwrap().widget,
            Widget::Badge { tone: BadgeTone::Warn, .. }
        ));
        assert!(tree.find("toasts:notice:link").is_none(), "warnings carry no link here");

        // Dismissing hides this notice locally and tells the broker; the next notice takes its place.
        let effects = handle(&mut core, "toasts:notice:dismiss", Value::Click);
        assert!(effects.contains(&Effect::DismissNotice("warn-1".into())), "{effects:?}");
        assert_eq!(core.media.notices.len(), 1);
        assert_eq!(core.media.notice_shown.as_deref(), Some("info-1"));
        assert!(matches!(
            &build(&core).unwrap().find("toasts:notice:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Title info-1"
        ));

        // The update banner wins over a notice.
        core.settings.set_update_status(UpdateStatus::Ready { version: "0.3.0".into(), notes: String::new() });
        let tree = build(&core).unwrap();
        assert!(tree.find("toasts:update-banner").is_some());
        assert!(tree.find("toasts:notice").is_none());

        // A build without software updates never fetches notices, so it must not act on one either.
        let (mut viewer, _, _) = setup();
        viewer.set_capabilities(crate::Capabilities::viewer());
        viewer.media.notices = vec![sample("info-1", Level::Info, Some("https://miref.e18.us/"), None, None)];
        assert!(handle(&mut viewer, "toasts:notice:link", Value::Click).is_empty());
        assert!(handle(&mut viewer, "toasts:notice:dismiss", Value::Click).is_empty());
    }

    #[test]
    fn restart_banner_disables_immediately_and_surfaces_a_failure() {
        use crate::library::tests::setup;

        let (mut core, _, _) = setup();
        let ready = UpdateStatus::Ready { version: "0.2.0-beta.21".into(), notes: String::new() };
        core.settings.set_update_status(ready.clone());
        assert_eq!(
            handle(&mut core, "toasts:update-banner:notes", Value::Click),
            vec![Effect::OpenUrl("https://github.com/waynedevvn/MiRef/releases/tag/v0.2.0-beta.21".into())]
        );
        assert!(core.dialog.is_none());
        assert!(matches!(
            &build(&core).unwrap().find("toasts:update-banner:apply").unwrap().widget,
            Widget::ActionButton { label, icon, disabled: false, .. }
                if label == "Save and update" && icon.as_deref() == Some("refresh.svg")
        ));
        assert_eq!(
            handle(&mut core, "toasts:update-banner:apply", Value::Click),
            vec![Effect::ApplyUpdate, Effect::View]
        );
        // A report from an older check must not undo restart feedback.
        assert!(core.apply_update_status(ready).is_empty());
        assert!(matches!(
            &build(&core).unwrap().find("toasts:update-banner:apply").unwrap().widget,
            Widget::ActionButton { label, icon, disabled: true, .. }
                if label == "Save and update" && icon.as_deref() == Some("spinner.svg")
        ));
        let failed = UpdateStatus::Failed("Updater exited".into());
        let effects = core.dispatch(crate::Event::UpdateStatus(failed.clone()), &Default::default());
        assert!(effects.contains(&Effect::Error("Updater exited".into())));
        assert_eq!(core.settings.update_status(), &failed);
        // Downloading at 100% shows "Verifying update…" in the banner badge.
        core.settings.set_update_status(UpdateStatus::Downloading {
            version: "0.2.0-beta.21".into(),
            received: 1000,
            total: 1000,
        });
        assert!(matches!(
            &build(&core).unwrap().find("toasts:update-banner:badge").unwrap().widget,
            Widget::Badge { label, .. } if label == "Verifying update…"
        ));
    }

    #[test]
    fn startup_retry_and_effect_toast_routing_work_without_duplicates() {
        let store = Mem::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        core.set_startup_error(Some(("Could not open local workspace storage".into(), "disk offline".into())));

        // Retry requests storage probe without prematurely clearing startup_error.
        let retry_fx = handle(&mut core, "toasts:startup-error:retry", Value::Click);
        assert!(retry_fx.contains(&Effect::RetryStartup));
        assert!(core.media.startup_error.is_some());

        // Failed probe preserves startup_error and queues a core error toast.
        let err_fx = core.dispatch(Event::StartupRetried(Err("permission denied".into())), &Default::default());
        assert!(err_fx.contains(&Effect::View));
        assert!(core.media.startup_error.as_ref().is_some_and(|(_, d)| d == "permission denied"));
        assert!(core.sync.toasts.items.iter().any(|t| t.tone == ToastTone::Error && t.body == "permission denied"));

        // Successful probe clears startup_error and reloads settings.json.
        store.write("settings.json", br#"{"theme":"light"}"#).unwrap();
        let ok_fx = core.dispatch(Event::StartupRetried(Ok(())), &Default::default());
        assert!(ok_fx.contains(&Effect::SettingsChanged));
        assert!(core.media.startup_error.is_none());
        assert_eq!(core.settings.get("theme"), Some(&crate::settings::Value::Text("light".into())));

        // Core::dispatch routes Effect::Error into Panel::Toasts and avoids double-pushing deduplicated toasts.
        core.sync.toasts.items.clear();
        let err_dispatch = core.dispatch(Event::OpenBoard("../bad".into()), &Default::default());
        assert!(err_dispatch.iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!(core.sync.toasts.items.len(), 1);
        assert_eq!(core.sync.toasts.items[0].tone, ToastTone::Error);

        // Two identical share:copy clicks refresh the single toast instead of duplicating it.
        let mut owner = access_core(7);
        owner.board_id = Some("board-1".into());
        owner.board = Some(crate::doc::Board::from_items("Test", vec![], 1).unwrap());
        shared(&mut owner, "peer-a", Role::Editor);
        owner.dialog = Some(Panel::Share);
        owner.dispatch(Event::Ui(Panel::Share, "share:links:role".into(), Value::Text("viewer".into())), &Default::default());
        owner.dispatch(Event::Ui(Panel::Share, "share:copy".into(), Value::Click), &Default::default());
        owner.dispatch(Event::Ui(Panel::Share, "share:copy".into(), Value::Click), &Default::default());
        assert_eq!(owner.sync.toasts.items.len(), 1);
        assert_eq!(owner.sync.toasts.items[0].title, "Link copied");
    }
}
