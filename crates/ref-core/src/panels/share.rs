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
        Choice { value: "editor".into(), label: tr("Can edit").into_owned(), icon: None },
    ];
    if allow_manager {
        options.push(Choice { value: "manager".into(), label: tr("Can manage").into_owned(), icon: None });
    }
    let value = match selected { Role::Viewer => "viewer", Role::Manager if allow_manager => "manager", _ => "editor" };
    Node::leaf(id, Widget::Select { label: String::new(), value: value.into(), options })
}

fn role_label(role: Role) -> std::borrow::Cow<'static, str> {
    match role {
        Role::Owner => tr("Owner"),
        Role::Manager => tr("Can manage"),
        Role::Editor => tr("Can edit"),
        Role::Viewer => tr("Can view"),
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
    children.push(Node::with(
        "share:signin-card",
        Widget::Stack { gap: theme::SPACE_12 },
        vec![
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
        ],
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

    let heading = if let Some(notice) = core.access.notice.get(board_id) {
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
    if viewer && pending.is_none() {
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

    if let Some(p) = pending {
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

    if let Some(user) = &core.auth.user {
        let display_name = access::display_name(&user.name, &user.email);
        children.push(Node::with(
            "share:account",
            Widget::Row { gap: theme::SPACE_11 },
            vec![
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
            ],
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

            // Section 2: Asking to join (owner only, shown above People with access as in demo 32)
            if manage && let Some(requests) = core.access.requests.get(id) && !requests.is_empty() {
                let req_count = requests.len().to_string();
                let mut pending = vec![muted("share:requests:count", trf("{count} waiting", &[("count", &req_count)]))];
                for (idx, request) in requests.values().enumerate() {
                    let prefix = format!("share:request:{}", request.node);
                    let display = access::display_name(&request.user.name, &request.user.email);
                    let detail = if request.verified { request.user.email.clone() } else { tr("Guest from an invite link").into_owned() };
                    let selected_role = core.access.request_roles.get(&request.node).copied().unwrap_or(Role::Editor);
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
                                        &tr("Let in"),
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
                        muted(&format!("{prefix}:kind"), tr("Guest, joined with a link")),
                    ]),
                ];
                if manage {
                    row.push(Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, vec![
                        role_select(&format!("{prefix}:role"), guest.role, false),
                        Node::leaf(format!("{prefix}:remove"), Widget::IconButton {
                            icon: "user-minus.svg".into(),
                            tooltip: trf("Remove {name}", &[("name", &guest.name)]),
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
            }
            if let Some(node) = build_ownership(core, id, &record, owner) {
                children.push(node);
            }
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

fn build_links(core: &Core, board: &str, record: &access::SignedAccess, owner: bool) -> Node {
    let now = core.device.now_ms();
    let kept = keep::is_kept(core, board);
    let allowed = keep::allowed(core, board);
    let mut rows = vec![muted("share:links:help", tr("Anyone with a guest link can join without a Google account."))];
    for link in record.body.links.iter().filter(|l| !l.revoked && l.expires_ms.is_none_or(|t| now < t)) {
        let prefix = format!("share:link:{}", link.id);
        let uses = if link.uses == 1 { tr("Used once").into_owned() } else { trf("Used {count} times", &[("count", &link.uses.to_string())]) };
        let mut detail = vec![role_label(link.role).into_owned()];
        if link.approval { detail.push(tr("you approve each person").into_owned()); }
        detail.push(link.expires_ms.map(|t| days_left(now, t)).unwrap_or_default());
        detail.push(uses);
        let detail: Vec<String> = detail.into_iter().filter(|d| !d.is_empty()).collect();
        let mut controls = Vec::new();
        if access::has_link_secret(core, board, &link.id) {
            controls.push(action_btn(&format!("{prefix}:copy"), &tr("Copy"), Some("duplicate.svg"), ButtonKind::Surface, false));
        }
        controls.push(action_btn(&format!("{prefix}:revoke"), &tr("Revoke"), None, ButtonKind::DangerQuiet, false));

        let mut name_row = vec![text(&format!("{prefix}:name"), tr("Guest link"))];
        let mut info = Vec::new();
        let mut keep_note: Option<String> = None;
        if kept {
            if link.approval {
                keep_note = Some(tr("Needs you online to let people in").into_owned());
            } else if keep::link_kept(core, board, &link.id) {
                name_row.push(Node::leaf(
                    format!("{prefix}:kept"),
                    Widget::Badge {
                        label: tr("Works offline").into_owned(),
                        tone: if allowed { BadgeTone::Live } else { BadgeTone::Neutral },
                        icon: Some("shield-check.svg".into()),
                        dot: false,
                    },
                ));
            } else if !access::has_link_secret(core, board, &link.id) {
                keep_note = Some(tr("Open MiRef on the device that made this link to keep it online").into_owned());
            }
        }
        if name_row.len() == 1 {
            info.push(name_row.remove(0));
        } else {
            info.push(Node::with(format!("{prefix}:head"), Widget::Row { gap: theme::SPACE_6 }, name_row));
        }
        info.push(muted(&format!("{prefix}:detail"), detail.join(", ")));
        if let Some(note) = keep_note {
            info.push(muted(&format!("{prefix}:keep-note"), note));
        }
        rows.push(Node::with(&prefix, Widget::Row { gap: theme::SPACE_10 }, vec![
            Node::with(format!("{prefix}:info"), Widget::Stack { gap: theme::SPACE_1 }, info),
            Node::with(format!("{prefix}:controls"), Widget::Row { gap: theme::SPACE_6 }, controls),
        ]));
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
    rows.push(Node::with("share:link-new", Widget::Row { gap: theme::SPACE_8 }, vec![
        role_select("share:link-role", core.access.link_role.unwrap_or(Role::Viewer), false),
        Node::leaf("share:link-approval", Widget::Toggle {
            label: tr("Approve each person").into_owned(),
            value: core.access.link_approval.unwrap_or(true),
            disabled: false,
        }),
        action_btn("share:link-create", &tr("Create guest link"), Some("duplicate.svg"), ButtonKind::Surface, false),
    ]));
    Node::with("share:links", Widget::Group { title: tr("Guest links").into_owned() }, rows)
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
        Value::Text(text) if text == "manager" => Some(Role::Manager),
        _ => None,
    }
}

fn create_link_with_keep(
    core: &mut Core,
    board: &str,
    role: Role,
    approval: bool,
    turn_keep_on: bool,
) -> anyhow::Result<Vec<Effect>> {
    let mut effects = access::create_link(core, board, role, approval)?;
    if turn_keep_on && keep::allowed(core, board) && !keep::is_kept(core, board) {
        match keep::turn_on(core, board) {
            Ok(keep_fx) => {
                effects.extend(keep_fx);
                if let Some(link_id) = access::record(core, board)
                    .and_then(|r| r.body.links.last().map(|l| l.id.clone()))
                    && let Some(url) = access::guest_link_url(core, board, &link_id)
                {
                    if let Some(slot) = effects.iter_mut().find(|e| matches!(e, Effect::Copy(_))) {
                        *slot = Effect::Copy(url);
                    } else {
                        effects.push(Effect::Copy(url));
                    }
                }
            }
            Err(err) => {
                let msg = err.to_string();
                toasts::push_error(core, tr("Share error"), msg.clone());
                effects.push(Effect::Error(msg));
            }
        }
    }
    Ok(effects)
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
        Ok(vec![Effect::View])
    } else if id == "share:keep:first-link:confirm" && value == Value::Click {
        let keep_on = core.setting_drafts.get(KEEP_FIRST_LINK_CHOICE_KEY).map(String::as_str) != Some("off");
        core.setting_drafts.remove(KEEP_FIRST_LINK_KEY);
        core.setting_drafts.remove(KEEP_FIRST_LINK_CHOICE_KEY);
        let choice = if keep_on { "always" } else { "never" };
        let _ = core.settings.set("keepDefault", settings::Value::Text(choice.into()));
        let _ = core.store.write("settings.json", core.settings.to_json().as_bytes());
        let (role, approval) = (core.access.link_role.unwrap_or(Role::Viewer), core.access.link_approval.unwrap_or(true));
        create_link_with_keep(core, &board, role, approval, keep_on).map(|mut fx| {
            fx.push(Effect::SettingsChanged);
            if !fx.contains(&Effect::View) {
                fx.push(Effect::View);
            }
            fx
        })
    } else if id == "share:link-role" {
        if let Some(role) = parse_role(&value).filter(|r| *r != Role::Manager) {
            core.access.link_role = Some(role);
        }
        Ok(vec![Effect::View])
    } else if id == "share:link-approval" {
        if let Value::Bool(on) = value {
            core.access.link_approval = Some(on);
        }
        Ok(vec![Effect::View])
    } else if id == "share:link-create" && value == Value::Click {
        let (role, approval) = (core.access.link_role.unwrap_or(Role::Viewer), core.access.link_approval.unwrap_or(true));
        let rec = access::record(core, &board);
        let is_owner = rec.as_ref().is_some_and(|r| access::is_owner(r, &core.device.node_id()));
        let can_keep = is_owner
            && keep::keeper_available(core)
            && !keep::is_kept(core, &board)
            && keep::allowed(core, &board);
        if can_keep {
            match keep_default_choice(core) {
                "ask" if rec.as_ref().is_some_and(|r| r.body.links.is_empty()) => {
                    core.setting_drafts.insert(KEEP_FIRST_LINK_KEY.into(), board.clone());
                    core.setting_drafts.insert(KEEP_FIRST_LINK_CHOICE_KEY.into(), "on".into());
                    Ok(vec![Effect::View])
                }
                "always" => create_link_with_keep(core, &board, role, approval, true),
                _ => access::create_link(core, &board, role, approval),
            }
        } else {
            let fx = access::create_link(core, &board, role, approval);
            // "Always" waits for the Internet gate (spec 12).
            let waits = fx.is_ok() && is_owner && keep::keeper_available(core) && !keep::is_kept(core, &board)
                && !keep::allowed(core, &board) && keep_default_choice(core) == "always";
            if waits {
                keep::keep_when_allowed(core, &board);
            }
            fx
        }
    } else if let Some(link) = id.strip_prefix("share:link:") {
        if let Some(link) = link.strip_suffix(":revoke") && value == Value::Click {
            access::revoke_link(core, &board, link)
        } else if let Some(link) = link.strip_suffix(":copy") && value == Value::Click {
            Ok(access::guest_link_url(core, &board, link).map(|url| {
                toasts::push_notice(core, tr("Guest link copied"), tr("Anyone with this link can join until it expires or you revoke it."));
                vec![Effect::Copy(url), Effect::View]
            }).unwrap_or_default())
        } else {
            Ok(vec![])
        }
    } else if let Some(guest) = id.strip_prefix("share:guest:") {
        if let Some(node) = guest.strip_suffix(":role") && let Some(role) = parse_role(&value) {
            access::set_guest_role(core, &board, node, role)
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
            let role = core.access.request_roles.get(node).copied().unwrap_or(Role::Editor);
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
                if value == "viewer" && options[0].label == "Can view" && options[1].label == "Can edit"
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
        for id in ["share:request:guest-node:name", "share:request:guest-node:email", "share:request:guest-node:deny", "share:request:guest-node:approve", "share:links", "share:link-create", "share:stop"] {
            assert!(tree.find(id).is_some(), "missing {id}");
        }
        let link = &record.body.links[0].id;
        for action in ["copy", "revoke"] {
            assert!(tree.find(&format!("share:link:{link}:{action}")).is_some());
        }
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
        assert!(crate::ui::field_is_live("share:invite-email"));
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
        let link = access::record(&core, KB).unwrap().body.links[0].id.clone();
        assert!(matches!(
            &build(&core).unwrap().find(&format!("share:link:{link}:keep-note")).unwrap().widget,
            Widget::Text { text, .. } if text == "Needs you online to let people in"
        ));
    }

    #[test]
    fn keep_first_link_question_is_not_asked_in_lan_only_mode() {
        let mut core = keep_owner();
        internet(&mut core, false);
        handle(&mut core, "share:link-create", Value::Click);
        assert_eq!(access::record(&core, KB).unwrap().body.links.len(), 1);
        assert!(build(&core).unwrap().find("share:keep:first-link").is_none());

        let mut online = keep_owner();
        handle(&mut online, "share:link-create", Value::Click);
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
        core.access.link_approval = Some(false);
        internet(&mut core, false);
        handle(&mut core, "share:link-create", Value::Click);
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
        let link = access::record(&core, KB).unwrap().body.links[0].id.clone();
        let state = ref_keep::wire::State { rev: 2, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 };
        keeper_frame(&mut core, ref_keep::wire::FromKeeper::Ack { tag: put_tag(&fx), seq: 1, state });
        assert!(build(&core).unwrap().find(&format!("share:link:{link}:kept")).is_some());
    }

    #[test]
    fn keep_a_link_from_another_device_asks_to_open_that_device() {
        let mut core = keep_owner();
        kept(&mut core);
        internet(&mut core, false);
        access::create_link(&mut core, KB, Role::Editor, false).unwrap();
        let link = access::record(&core, KB).unwrap().body.links[0].id.clone();
        core.access.link_secrets.remove(KB);
        core.store.write(&format!("access/{KB}.links.json"), b"{}").unwrap();
        assert!(matches!(
            &build(&core).unwrap().find(&format!("share:link:{link}:keep-note")).unwrap().widget,
            Widget::Text { text, .. } if text == "Open MiRef on the device that made this link to keep it online"
        ));
    }
}
