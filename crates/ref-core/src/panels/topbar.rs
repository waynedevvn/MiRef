//! Floating top-left and top-right board chrome islands (`10-board.html`, `11-board-working.html`).
use crate::access;
use crate::action::Action;
use crate::i18n::{tr, trf};
use crate::keep::{self, KeepStatus};
use crate::ui::{AvatarItem, BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, Event, library, sync, theme};
use ref_editor::Command;

const TITLE_MAX_LEN: usize = 120;
/// Width (points) the inline board title keeps when the desktop window host draws the tab strip above
/// the top-bar islands: the active tab already shows the board name, so the field only needs to stay
/// editable and glanceable. [`title_max_width`] hands this cap to the shell, which owns the field's box;
/// the field's value stays the whole board title.
pub const TITLE_TABS_MAX_W: f32 = 128.0;
/// Narrowest outer window that still fits the full desktop top bar on one row with tab chrome.
///
/// The shell anchors `topbar:left` and `topbar:right` to opposite corners, so their measured widths
/// must fit between the `2 * SPACE_14` page inset (plus the Windows caption inset the shell already
/// reserves) and the macOS traffic-light spacer on the left. The full row needs the brand, boards and
/// menu buttons, the title, save status, retry and cloud badge on the left (about 380 px, 449 px with
/// the traffic lights) and peers, five icon buttons and Share on the right (about 355 px) — about
/// 800 px before the longest translations. Below this width the top bar uses its one-row compact form
/// (brand/menu, title, save status, at most two faces and one More menu), which keeps
/// `topbar:left`/`topbar:right` apart even in a `WINDOW_MIN_W` (720 px) window.
pub const TOPBAR_FULL_MIN_W: f32 = 1080.0;
/// Popover id of the compact top bar's More menu.
const MORE_MENU: &str = "topbar:more";
/// Faces shown in the compact top bar before a "+N" chip.
const COMPACT_FACES: usize = 2;

/// Build the top-left and top-right islands for the current board or empty workspace.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    let waiting = core.waiting_for_access();
    if waiting || core.board.is_none() {
        // Canvas-first chrome drops the brand here too.
        let mut left_children = Vec::new();
        if !core.canvas_first() && (waiting || !core.caps.library) {
            left_children.push(Node::leaf("topbar:brand", Widget::Brand { kind: crate::ui::BrandKind::Mark }));
        }
        if waiting && core.caps.library {
            left_children.push(Node::leaf("topbar:waiting-home", Widget::Text { text: tr("Your boards").into_owned(), tone: Tone::Normal }));
        }
        if !waiting && (core.caps.edit || core.caps.library) && !core.caps.system_menu {
            left_children.push(app_menu_button(core));
        }
        let mut children = Vec::new();
        if !left_children.is_empty() {
            children.push(Node::with(
                "topbar:left",
                Widget::Island { solid: false, gap: theme::SPACE_3 },
                left_children,
            ));
        }
        if let Some(user) = &core.auth.user && (waiting || !core.caps.library) {
            let mut right_items = vec![Node::leaf(
                "topbar:self-avatar",
                Widget::Avatar {
                    initials: crate::access::initials(&user.name, &user.email),
                    peer_index: 4,
                    medium: false,
                    online: None,
                    image: core.avatar_image(&user.picture),
                },
            )];
            if !core.caps.library {
                right_items.push(Node::leaf(
                    "topbar:sign-out",
                    Widget::ActionButton {
                        label: tr("Sign out").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: core.auth.busy,
                    },
                ));
            }
            let right = Node::with(
                "topbar:right",
                Widget::Island { solid: false, gap: theme::SPACE_3 },
                right_items,
            );
            children.push(right);
        }
        return (!children.is_empty()).then(|| Node::with("topbar", Widget::Row { gap: 0. }, children));
    }
    let board = core.board.as_ref()?;
    if uses_compact_topbar(core) {
        return Some(build_compact(core, board));
    }
    let caps = core.caps;
    let read_only = sync::read_only(core);
    // The sync note warns browser guests whose storage can be cleared; the desktop keeps its old label.
    let sync_note = if caps.library { None } else { sync::status_note(core) };
    let note = sync_note.or_else(|| guest_offline_note(core));
    let save_label = save_status_text(core, note);
    let save_tone = if core.library.save_failed { Tone::Error } else { Tone::Muted };

    // Canvas-first chrome drops the logo, boards button and title chip: the board name lives in the window title.
    let canvas_first = core.canvas_first();
    let mut left_children = Vec::new();
    if !canvas_first {
        left_children.push(Node::leaf("topbar:brand", Widget::Brand { kind: crate::ui::BrandKind::Mark }));
    }
    if caps.allows(Action::OpenLibrary) && !canvas_first {
        left_children.push(icon_btn("topbar:boards", "boards-grid.svg", &tr("Your boards"), false, false));
    }
    // The web viewer has no main menu panel; its few actions sit in the top bar instead.
    // Shells with a native system menu bar (macOS) omit the in-app hamburger button.
    if (caps.edit || caps.library) && !caps.system_menu {
        left_children.push(app_menu_button(core));
    }
    if !canvas_first {
        left_children.push(Node::leaf("topbar:sep-title", Widget::Divider));
        left_children.push(Node::leaf(
            "topbar:title",
            Widget::Field {
                label: String::new(),
                value: board.title().to_owned(),
                placeholder: tr("Untitled board").into_owned(),
                max_len: TITLE_MAX_LEN,
                error: String::new(),
                disabled: read_only || !caps.edit,
            },
        ));
    }
    if caps.library || caps.edit {
        // Saving is automatic, so a settled save shows nothing; only "Saving online…", a failure or a note appear.
        if !save_label.is_empty() {
            left_children.push(Node::leaf("topbar:save", Widget::Text { text: save_label, tone: save_tone }));
        }
        if core.library.save_failed {
            left_children.push(Node::leaf(
                "topbar:retry-save",
                Widget::ActionButton {
                    label: tr("Retry save").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            ));
        }
    }
    if let Some(badge) = keep_badge(core, false) {
        left_children.push(badge);
    }
    let left = (!left_children.is_empty())
        .then(|| Node::with("topbar:left", Widget::Island { solid: false, gap: theme::SPACE_3 }, left_children));

    let mut right_children = Vec::new();
    let peers = peer_avatars(core);
    if !peers.is_empty() {
        right_children.push(Node::leaf("topbar:peers", Widget::AvatarStack { members: peers }));
        right_children.push(Node::leaf("topbar:sep-peers", Widget::Divider));
    }
    if caps.allows(Action::BoardComments) {
        let has_comments = super::comments::core_has_open_comments(core);
        let comments_id = if has_comments { "topbar:comments:unread" } else { "topbar:comments" };
        right_children.push(icon_btn(comments_id, "comment.svg", &tr("Board comments"), core.dialog == Some(Panel::Comments), false));
    }
    if caps.allows(Action::ToggleLayers) {
        right_children.push(icon_btn("topbar:layers", "layers.svg", &tr("Layers and pages"), core.dialog == Some(Panel::Layers), false));
    }
    if caps.allows(Action::OverlayMode) {
        right_children.push(icon_btn("topbar:overlay", "overlay-mode.svg", &tr("Overlay mode"), core.modes.overlay, false));
    }
    right_children.push(icon_btn("topbar:focus", "focus-mode.svg", &tr("Focus mode"), core.modes.focus, false));
    // A viewer has no main menu, so the slideshow needs its own button (touch has no Alt+S).
    if !caps.edit && !caps.library {
        right_children.push(icon_btn("topbar:slideshow", "play.svg", &tr("Slideshow"), core.modes.slideshow.is_some(), false));
    }
    if caps.allows(Action::VersionHistory) {
        right_children.push(icon_btn(
            "topbar:versions",
            "history.svg",
            &tr("Version history"),
            core.dialog == Some(Panel::Versions),
            false,
        ));
    }
    if core.can_auto_hide_chrome() && caps.allows(Action::PinToolbars) {
        right_children.push(icon_btn("topbar:pin", "pin.svg", &tr("Pin UI"), core.chrome_pinned(), false));
    }
    if super::share::can_request_edit(core) {
        right_children.push(Node::leaf(
            "topbar:request-edit",
            Widget::ActionButton {
                label: request_edit_label(core),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: request_edit_sent(core),
            },
        ));
    }
    if caps.allows(Action::Share) {
        right_children.push(Node::leaf("topbar:sep-share", Widget::Divider));
        let live = core.board_id.as_deref().is_some_and(|id| core.sync.sessions.contains_key(id));
        let share_id = if live { "topbar:share:live" } else { "topbar:share" };
        // Share keeps its colour while drawing or dragging (owner feedback 25/11: greying it on every stroke flickered).
        let share_kind = ButtonKind::Gold;
        right_children.push(Node::leaf(
            share_id,
            Widget::ActionButton {
                label: tr("Share").into_owned(),
                icon: None,
                shortcut: None,
                kind: share_kind,
                disabled: false,
            },
        ));
        right_children.extend(request_badge(core));
    }
    if !caps.library && core.auth.user.is_some() {
        right_children.push(Node::leaf("topbar:sep-account", Widget::Divider));
        right_children.push(Node::leaf(
            "topbar:sign-out",
            Widget::ActionButton {
                label: tr("Sign out").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: core.auth.busy,
            },
        ));
    }

    let right = Node::with(
        "topbar:right",
        Widget::Island { solid: false, gap: theme::SPACE_3 },
        right_children,
    );

    let mut children: Vec<Node> = left.into_iter().collect();
    children.push(right);
    children.extend(following_island(core));
    Some(Node::with("topbar", Widget::Row { gap: 0. }, children))
}

/// How many people are waiting to be let in to this board, next to Share.
fn request_badge(core: &Core) -> Option<Node> {
    let count = super::toasts::request_count(core, core.board_id.as_deref()?);
    (count > 0).then(|| Node::leaf(
        "topbar:share-count",
        Widget::Badge { label: count.to_string(), tone: BadgeTone::Danger, icon: None, dot: false },
    ))
}

/// Outer window width as the user sees it: `Event::Viewport` carries the canvas working area the shell
/// already inset by `2 * VIEW_INSET_X` on each side.
fn window_width(core: &Core) -> f32 {
    // Canvas-first reports the whole window; otherwise the inset canvas area.
    let inset = if core.canvas_first() { 0. } else { 2. * theme::VIEW_INSET_X };
    core.viewport[2] as f32 + inset
}

/// Whether tab chrome makes the top bar too narrow for its full desktop row.
///
/// The shell reports the inset canvas area, so compare the outer width; without a reported viewport the
/// normal desktop row stays (test and headless builds never size a window).
fn narrow_tabs(core: &Core) -> bool {
    core.caps.tabs && core.viewport[2] > 0. && window_width(core) < TOPBAR_FULL_MIN_W
}

/// The one-row top bar with the overflow menu: phones, and narrow desktop windows with tab chrome.
fn uses_compact_topbar(core: &Core) -> bool {
    core.compact || (!core.canvas_first() && narrow_tabs(core))
}

/// Widest box the shell gives the inline title field when it lays the top bar out.
///
/// The field's `Widget::Field::value` is the live edit buffer, so it always carries the whole board
/// title; only the box is capped. Under tab chrome at a narrow window the title gives way to the tab
/// strip's copy of the name and stays at [`TITLE_TABS_MAX_W`]. Elsewhere the shell keeps its
/// hug-the-text width up to `POPOVER_MENU_W`, growing to `TITLE_EDIT_MAX_W` while editing.
pub fn title_max_width(core: &Core, focused: bool) -> f32 {
    if narrow_tabs(core) {
        TITLE_TABS_MAX_W
    } else if focused {
        theme::TITLE_EDIT_MAX_W
    } else {
        theme::POPOVER_MENU_W
    }
}

/// The "Following {name}" island with its Stop button, while this device follows a peer.
fn following_island(core: &Core) -> Option<Node> {
    let (peer_index, label) = following_peer(core)?;
    Some(Node::with(
        "topbar:following",
        Widget::Island { solid: false, gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "topbar:following:label",
                Widget::Badge {
                    label: trf("Following {name}", &[("name", &label)]),
                    tone: crate::ui::BadgeTone::Peer(peer_index),
                    icon: None,
                    dot: true,
                },
            ),
            Node::leaf(
                "topbar:stop-follow",
                Widget::ActionButton {
                    label: tr("Stop").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Ghost,
                    disabled: false,
                },
            ),
        ],
    ))
}

/// The one-row top bar: phones, and narrow desktop windows with tab chrome (spec 2026-11-22). One row
/// with the brand as the app menu button, the title (one line, cut with an ellipsis by the shell), a save
/// dot, at most two faces, and one More menu with the other actions. No Layers button: the layers panel
/// is not shown on a phone.
fn build_compact(core: &Core, board: &crate::doc::Board) -> Node {
    let caps = core.caps;
    let read_only = sync::read_only(core);
    let mut left_children = Vec::new();
    if (caps.edit || caps.library) && !caps.system_menu {
        left_children.push(Node::with(
            "topbar:menu",
            Widget::IconButton {
                icon: "menu.svg".into(),
                tooltip: tr("App menu").into_owned(),
                selected: core.menu_open(),
                disabled: false,
            },
            vec![Node::leaf("topbar:brand", Widget::Brand { kind: crate::ui::BrandKind::Mark })],
        ));
    } else {
        left_children.push(Node::leaf("topbar:brand", Widget::Brand { kind: crate::ui::BrandKind::Mark }));
    }
    left_children.push(Node::leaf(
        "topbar:title",
        Widget::Field {
            label: String::new(),
            value: board.title().to_owned(),
            placeholder: tr("Untitled board").into_owned(),
            max_len: TITLE_MAX_LEN,
            error: String::new(),
            disabled: read_only || !caps.edit,
        },
    ));
    if caps.library || caps.edit {
        let sync_note = if caps.library { None } else { sync::status_note(core) };
        let pending = core.library.locked_by.is_none()
            && (sync_note.is_some() || saving(core));
        let note = sync_note.or_else(|| guest_offline_note(core));
        let tone = if core.library.save_failed {
            BadgeTone::Danger
        } else if pending {
            BadgeTone::Gold
        } else {
            BadgeTone::Neutral
        };
        let label = save_status_text(core, note);
        if !label.is_empty() {
            left_children.push(Node::leaf("topbar:save", Widget::Badge { label, tone, icon: None, dot: true }));
        }
        if core.library.save_failed {
            left_children.push(icon_btn("topbar:retry-save", "retry.svg", &tr("Retry save"), false, false));
        }
    }
    if let Some(badge) = keep_badge(core, true) {
        left_children.push(badge);
    }
    let left = Node::with("topbar:left", Widget::Island { solid: false, gap: theme::SPACE_3 }, left_children);

    let mut right_children = Vec::new();
    let mut peers = peer_avatars(core);
    if peers.len() > COMPACT_FACES {
        let hidden = peers.len() - COMPACT_FACES;
        let n = hidden.to_string();
        peers.truncate(COMPACT_FACES);
        peers.push(AvatarItem {
            id: String::new(),
            initials: format!("+{hidden}"),
            peer_index: 0,
            name: trf("{n} more people", &[("n", &n)]),
            online: None,
            active: false,
            image: None,
        });
    }
    if !peers.is_empty() {
        right_children.push(Node::leaf("topbar:peers", Widget::AvatarStack { members: peers }));
    }
    let item = |id: &str, icon: &str, label: &str, selected: bool| {
        Node::leaf(
            id,
            Widget::Button {
                label: label.into(),
                icon: Some(icon.into()),
                shortcut: None,
                selected,
                disabled: false,
                danger: false,
                swatch: None,
            },
        )
    };
    let mut rows = Vec::new();
    if caps.allows(Action::Share) {
        let live = core.board_id.as_deref().is_some_and(|id| core.sync.sessions.contains_key(id));
        rows.push(item(if live { "topbar:share:live" } else { "topbar:share" }, "user-plus.svg", &tr("Share"), false));
    }
    if super::share::can_request_edit(core) {
        let mut request = item("topbar:request-edit", "user-plus.svg", &request_edit_label(core), false);
        if let Widget::Button { disabled, .. } = &mut request.widget { *disabled = request_edit_sent(core); }
        rows.push(request);
    }
    if caps.allows(Action::BoardComments) {
        let id = if super::comments::core_has_open_comments(core) { "topbar:comments:unread" } else { "topbar:comments" };
        rows.push(item(id, "comment.svg", &tr("Board comments"), core.dialog == Some(Panel::Comments)));
    }
    // The phone never shows the layers panel; a narrow tabbed desktop window still needs its toggle.
    if !core.compact && caps.allows(Action::ToggleLayers) {
        rows.push(item("topbar:layers", "layers.svg", &tr("Layers and pages"), core.dialog == Some(Panel::Layers)));
    }
    if caps.allows(Action::VersionHistory) {
        rows.push(item("topbar:versions", "history.svg", &tr("Version history"), core.dialog == Some(Panel::Versions)));
    }
    if !caps.edit && !caps.library {
        rows.push(item("topbar:slideshow", "play.svg", &tr("Slideshow"), core.modes.slideshow.is_some()));
    }
    rows.push(item("topbar:focus", "focus-mode.svg", &tr("Focus mode"), core.modes.focus));
    if caps.allows(Action::OverlayMode) {
        rows.push(item("topbar:overlay", "overlay-mode.svg", &tr("Overlay mode"), core.modes.overlay));
    }
    if caps.allows(Action::OpenLibrary) {
        rows.push(item("topbar:boards", "boards-grid.svg", &tr("Your boards"), false));
    }
    if core.can_auto_hide_chrome() && caps.allows(Action::PinToolbars) {
        rows.push(item("topbar:pin", "pin.svg", &tr("Pin UI"), core.chrome_pinned()));
    }
    if !caps.library && core.auth.user.is_some() {
        rows.push(Node::leaf(
            "topbar:sign-out",
            Widget::Button {
                label: tr("Sign out").into_owned(),
                icon: None,
                shortcut: None,
                selected: false,
                disabled: core.auth.busy,
                danger: true,
                swatch: None,
            },
        ));
    }
    // Share sits in the More menu here: the count stays visible beside it.
    if caps.allows(Action::Share) {
        right_children.extend(request_badge(core));
    }
    let trigger = icon_btn("topbar:more:trigger", "more.svg", &tr("More"), false, false);
    right_children.push(Node::with(
        MORE_MENU,
        Widget::Popover { trigger: Box::new(trigger), open: core.popover.as_deref() == Some(MORE_MENU), width: None },
        vec![Node::with("topbar:more:list", Widget::Menu, rows)],
    ));
    let right = Node::with("topbar:right", Widget::Island { solid: false, gap: theme::SPACE_3 }, right_children);

    let mut children = vec![left, right];
    children.extend(following_island(core));
    Node::with("topbar", Widget::Row { gap: 0. }, children)
}

/// Apply a user interaction from the top-left or top-right board islands.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if uses_compact_topbar(core) && matches!(value, Value::Click) {
        if matches!(id, "topbar:more" | "topbar:more:trigger") {
            core.popover = if core.popover.as_deref() == Some(MORE_MENU) { None } else { Some(MORE_MENU.into()) };
            return vec![Effect::View];
        }
        if core.popover.as_deref() == Some(MORE_MENU) {
            // A pick from the More menu closes it before it runs.
            core.popover = None;
            let mut effects = handle(core, id, value);
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            return effects;
        }
    }
    match (id, value) {
        ("topbar:overlay", Value::Click) => run(core, Action::OverlayMode),
        ("topbar:focus", Value::Click) => run(core, Action::FocusMode),
        ("topbar:slideshow", Value::Click) => run(core, Action::Slideshow),
        ("topbar:boards", Value::Click) => run(core, Action::OpenLibrary),
        ("topbar:menu", Value::Click) => {
            if core.menu_open() {
                core.popover = None;
            } else if let Some(first) = super::menu::first_category(core) {
                // The bar alone: a title click drops its menu down. A phone has no bar, only the one sheet, so it
                // opens the first category (15343c6c left the sheet empty there).
                core.popover = Some(if core.compact { format!("menu:{first}") } else { super::menu::BAR_ONLY.into() });
            }
            vec![Effect::View]
        }
        ("topbar:title", Value::Text(raw)) => {
            if !core.caps.edit {
                Vec::new()
            } else {
                rename_open_board(core, &raw)
            }
        }
        ("topbar:peers", Value::Text(node)) => sync::jump_or_follow(core, &node),
        ("topbar:stop-follow", Value::Click) => {
            if sync::stop_following(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("topbar:retry-save", Value::Click) => {
            if !(core.caps.library || core.caps.edit) {
                return Vec::new();
            }
            let mut effects = library::save(core);
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        ("topbar:versions", Value::Click) => run(core, Action::VersionHistory),
        ("topbar:comments" | "topbar:comments:unread", Value::Click) => run(core, Action::BoardComments),
        ("topbar:layers", Value::Click) => run(core, Action::ToggleLayers),
        ("topbar:pin", Value::Click) => run(core, Action::PinToolbars),
        ("topbar:share" | "topbar:share:live" | "topbar:keep", Value::Click) => run(core, Action::Share),
        ("topbar:request-edit", Value::Click) => super::share::request_edit(core),
        ("topbar:sign-out", Value::Click) if !core.caps.library && core.auth.user.is_some() => {
            crate::auth::sign_out(core)
        }
        _ => Vec::new(),
    }
}

fn request_edit_sent(core: &Core) -> bool {
    core.board_id.as_deref().is_some_and(|id| core.access.upgrade_pending.contains_key(id))
}

fn request_edit_label(core: &Core) -> String {
    if request_edit_sent(core) { tr("Edit access requested") } else { tr("Request edit access") }.into_owned()
}

fn rename_open_board(core: &mut Core, raw: &str) -> Vec<Effect> {
    let title = raw.trim();
    if title.is_empty() {
        return vec![Effect::View];
    }
    if core.board.as_ref().is_some_and(|b| b.title() == title) {
        return Vec::new();
    }
    if let Some(board_id) = core.board_id.clone() {
        return library::rename(core, &board_id, title);
    }
    if sync::read_only(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    let Some(board) = &mut core.board else { return Vec::new() };
    match board.commit(Command::Rename { title: title.into() }) {
        Ok(_) => vec![Effect::BoardChanged, Effect::View],
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

fn run(core: &mut Core, action: Action) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(action), &state)
}

pub(crate) fn peer_avatars(core: &Core) -> Vec<AvatarItem> {
    let Some(board_id) = core.board_id.as_deref() else { return Vec::new() };
    let Some(session) = core.sync.sessions.get(board_id) else { return Vec::new() };
    let following = core.sync.following.as_deref();
    session
        .peers
        .iter()
        .enumerate()
        .map(|(index, (node, peer))| {
            let label = if peer.name.trim().is_empty() {
                peer.email.trim()
            } else {
                peer.name.trim()
            };
            let active = following == Some(node.as_str());
            let tip = if label.is_empty() {
                String::new()
            } else if active {
                trf("Stop following {name}", &[("name", label)])
            } else {
                trf("Jump to {name}", &[("name", label)])
            };
            AvatarItem {
                id: node.clone(),
                initials: initials(label),
                peer_index: ((index + 1) % theme::PEER_COLORS.len()) as u8,
                name: tip,
                // Connected with the page hidden: here, but not looking.
                online: session.presence.get(node).filter(|p| crate::sync::peer_away(p)).map(|_| false),
                active,
                image: core.avatar_image(&peer.picture),
            }
        })
        .collect()
}

fn following_peer(core: &Core) -> Option<(u8, String)> {
    let target = core.sync.following.as_deref()?;
    let board_id = core.board_id.as_deref()?;
    let session = core.sync.sessions.get(board_id)?;
    session.peers.iter().enumerate().find_map(|(index, (node, peer))| {
        if node != target {
            return None;
        }
        let label = if peer.name.trim().is_empty() { peer.email.trim() } else { peer.name.trim() };
        let label = if label.is_empty() { tr("teammate").into_owned() } else { label.to_owned() };
        Some((((index + 1) % theme::PEER_COLORS.len()) as u8, label))
    })
}

fn initials(name: &str) -> String {
    let mut parts = name.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!(
            "{}{}",
            a.chars().next().unwrap_or('?').to_ascii_uppercase(),
            b.chars().next().unwrap_or('?').to_ascii_uppercase(),
        ),
        (Some(a), None) => a.chars().take(2).map(|c| c.to_ascii_uppercase()).collect(),
        _ => "?".into(),
    }
}

fn save_status_text(core: &Core, status_note: Option<String>) -> String {
    if core.library.locked_by.is_some() {
        tr("Read-only").into_owned()
    } else if core.library.save_failed {
        tr("Save failed").into_owned()
    } else if let Some(note) = status_note {
        note
    } else if saving(core) {
        tr("Saving online…").into_owned()
    } else {
        // Every change saves on its own (owner feedback 29/11): a settled save needs no label.
        String::new()
    }
}

/// A local save normally lands within about a second of an edit, so the badge keeps saying "Saved" through
/// strokes and drags; it only says "Saving online…" when a change has waited longer than that (owner feedback 25/11:
/// the badge flickering on every stroke was noise). A failed save says "Save failed" instead.
const SAVING_VISIBLE_AFTER_MS: u64 = 3000;

fn saving(core: &Core) -> bool {
    core.library.dirty
        && core.library.changed_at.is_some_and(|t| core.device.now_ms().saturating_sub(t) >= SAVING_VISIBLE_AFTER_MS)
}

/// Quiet status note for a guest editing a kept board while every member device is offline (spec section 12).
fn guest_offline_note(core: &Core) -> Option<String> {
    let id = core.board_id.as_deref()?;
    if !keep::is_kept(core, id) || !keep::allowed(core, id) || !keep::writer(core, id) {
        return None;
    }
    // Cheap checks first: the top bar is built on every frame and `keep::status` walks every image.
    let me = core.device.node_id();
    if access::is_member(core, id, &me) {
        return None;
    }
    if matches!(keep::status(core, id), KeepStatus::Problem(_)) {
        return None;
    }
    let member_online = core.sync.sessions.get(id).is_some_and(|sess| {
        sess.peers.keys().any(|peer| access::is_member(core, id, peer))
    });
    if member_online {
        return None;
    }
    Some(tr("Owner offline").into_owned())
}

/// Cloud-status mark for a kept board in the top bar (kept, behind, problem; greyed in LAN-only mode).
fn keep_badge(core: &Core, compact: bool) -> Option<Node> {
    let id = core.board_id.as_deref()?;
    let kept = keep::is_kept(core, id);
    if (crate::devsync::enabled(core) || kept)
        && let Some(word) = crate::devsync::online_word(core, id)
    {
        use crate::devsync::OnlineWord;
        let label = super::devices::online_word_label(word);
        let icon = match word {
            OnlineWord::Saved => "shield-check.svg",
            OnlineWord::Saving => "upload.svg",
            OnlineWord::Offline | OnlineWord::OnlyHere => "alert-triangle.svg",
            OnlineWord::Off => "lan-wifi.svg",
        };
        let disabled = !core.caps.allows(Action::Share);
        if compact {
            return Some(icon_btn("topbar:keep", icon, &label, false, disabled));
        }
        return Some(Node::leaf("topbar:keep", Widget::ActionButton {
            label,
            icon: Some(icon.into()),
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled,
        }));
    }
    let (label, tone, icon) = match keep::status(core, id) {
        KeepStatus::Off => return None,
        KeepStatus::LanOnly => {
            if !kept {
                return None;
            }
            let label = super::share::paused_copy_label();
            // Share is where Internet is turned on again, so the mark leads there.
            if core.caps.allows(Action::Share) {
                return Some(if compact {
                    icon_btn("topbar:keep", "lan-wifi.svg", &label, false, false)
                } else {
                    Node::leaf("topbar:keep", Widget::ActionButton {
                        label, icon: Some("lan-wifi.svg".into()), shortcut: None, kind: ButtonKind::Ghost, disabled: false,
                    })
                });
            }
            (label, BadgeTone::Neutral, "lan-wifi.svg")
        }
        // A board nobody was invited to is simply saved online, not shared.
        KeepStatus::Kept if crate::panels::share::saved_online_only(core, id) => {
            (tr("Saved online").into_owned(), BadgeTone::Live, "shield-check.svg")
        }
        KeepStatus::Kept => (tr("Saved online").into_owned(), BadgeTone::Live, "shield-check.svg"),
        KeepStatus::TurningOn | KeepStatus::Behind | KeepStatus::Pending => {
            (tr("Saving online…").into_owned(), BadgeTone::Gold, "upload.svg")
        }
        KeepStatus::Problem(_) => (tr("Not saved online").into_owned(), BadgeTone::Danger, "alert-triangle.svg"),
    };
    Some(Node::leaf(
        "topbar:keep",
        Widget::Badge {
            label: if compact { String::new() } else { label },
            tone,
            icon: Some(icon.into()),
            dot: false,
        },
    ))
}

fn icon_btn(id: &str, icon: &str, tooltip: &str, selected: bool, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::IconButton {
            icon: icon.into(),
            tooltip: tooltip.into(),
            selected,
            disabled,
        },
    )
}

/// App menu control for the top bar or a desktop window's tab strip.
pub fn app_menu_button(core: &Core) -> Node {
    icon_btn("topbar:menu", "menu.svg", &tr("App menu"), core.menu_open(), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::Store;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    struct FixedClock(u64);
    impl crate::Device for FixedClock {
        fn now_ms(&self) -> u64 { self.0 }
        fn node_id(&self) -> String { String::new() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    fn core_with_board() -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("9682 Art direction", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core
    }

    #[test]
    fn request_edit_is_available_on_desktop_and_compact_topbars() {
        for role in [access::Role::Viewer, access::Role::Commenter] {
            for compact in [false, true] {
                let (mut owner, mut guest) = super::super::share::tests::joined_guest(role);
                guest.set_compact_layout(compact);
                owner.auth.user.as_mut().unwrap().email = access::record(&owner, "board-1").unwrap().body.members[0].email.clone();
                owner.board_id = Some("board-1".into());
                owner.board = Some(Board::from_items("Board", vec![], 1).unwrap());
                let tree = build(&guest).unwrap();
                assert!(tree.find("topbar:request-edit").is_some());
                let fx = handle(&mut guest, "topbar:request-edit", Value::Click);
                let pending = build(&guest).unwrap();
                let widget = &pending.find("topbar:request-edit").unwrap().widget;
                assert!(matches!(widget, Widget::Button { disabled: true, .. } | Widget::ActionButton { disabled: true, .. }));
                super::super::share::tests::deliver(&mut guest, &mut owner, &fx);
                let node = guest.device.node_id();
                assert!(owner.access.requests.get("board-1").unwrap().contains_key(&node));
                let count = |core: &Core| build(core).and_then(|t| t.find("topbar:share-count").map(|n| n.widget.clone()));
                assert!(matches!(count(&owner), Some(Widget::Badge { label, .. }) if label == "1"));
                assert!(count(&guest).is_none(), "the person asking sees no count");
                let fx = super::super::share::handle(&mut owner, &format!("share:request:{node}:approve"), Value::Click);
                assert!(count(&owner).is_none(), "the count clears once answered");
                super::super::share::tests::deliver(&mut owner, &mut guest, &fx);
                assert!(access::can_write(&guest, "board-1", &node));
                assert!(build(&guest).unwrap().find("topbar:request-edit").is_none());
            }
        }
    }

    #[test]
    fn unread_comments_doc_shows_in_both_topbars() {
        let mut core = core_with_board();
        core.dialog = Some(Panel::Comments);
        super::super::comments::handle(&mut core, "comments:text:@board", Value::Text("Note".into()));
        assert!(core.comments.is_some());
        for compact in [false, true] {
            core.set_compact_layout(compact);
            assert!(build(&core).unwrap().find("topbar:comments:unread").is_some());
        }
    }

    #[test]
    fn compact_topbar_shows_at_most_two_faces_then_more() {
        let mut core = core_with_board();
        core.board_id = Some("board-1".into());
        core.set_compact_layout(true);
        let faces = |core: &Core| match core.panel(Panel::TopBar).unwrap().find("topbar:peers").map(|n| n.widget.clone()) {
            Some(Widget::AvatarStack { members }) => members.iter().map(|m| m.initials.clone()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let mut sess = sync::Session::default();
        for (node, name) in [("n1", "Ana Nguyen"), ("n2", "Linh Vo")] {
            sess.peers.insert(node.into(), crate::net::PeerUser { name: name.into(), ..Default::default() });
        }
        core.sync.sessions.insert("board-1".into(), sess);
        assert_eq!(faces(&core).len(), 2, "two faces fit");
        assert!(!faces(&core).iter().any(|f| f.starts_with('+')));
        core.sync.sessions.get_mut("board-1").unwrap().peers
            .insert("n3".into(), crate::net::PeerUser { name: "Alex Tran".into(), ..Default::default() });
        let shown = faces(&core);
        assert_eq!(shown.len(), 3, "two faces and a chip: {shown:?}");
        assert_eq!(shown[2], "+1");
    }

    #[test]
    fn topbar_reflects_save_working_and_menu_state() {
        let mut core = core_with_board();
        let tree = core.panel(Panel::TopBar).unwrap();
        assert!(tree.find("topbar:save").is_none(), "a settled save shows no label");
        assert!(matches!(
            &tree.find("topbar:share").unwrap().widget,
            Widget::ActionButton { label, kind: ButtonKind::Gold, .. } if label == "Share"
        ));

        // A stroke or drag with a pending save shows no save label and the gold Share (no flicker per stroke, 25/11).
        core.library.dirty = true;
        core.library.changed_at = Some(0);
        core.working = true;
        core.invalidate_topbar();
        let tree = core.panel(Panel::TopBar).unwrap();
        assert!(tree.find("topbar:save").is_none(), "a settled save shows no label");
        assert!(matches!(
            &tree.find("topbar:share").unwrap().widget,
            Widget::ActionButton { kind: ButtonKind::Gold, .. }
        ));
        // A save still waiting after 3 s says so.
        core.set_device(Box::new(FixedClock(SAVING_VISIBLE_AFTER_MS)));
        core.invalidate_topbar();
        let tree = core.panel(Panel::TopBar).unwrap();
        assert!(matches!(
            &tree.find("topbar:save").unwrap().widget,
            Widget::Text { text, .. } if text == "Saving online…"
        ));
        core.working = false;

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:menu".into(), Value::Click), &state);
        assert!(core.menu_open());
        let tree = core.panel(Panel::TopBar).unwrap();
        assert!(matches!(
            tree.find("topbar:menu").unwrap().widget,
            Widget::IconButton { selected: true, .. }
        ));
    }

    #[test]
    fn phone_menu_button_opens_a_category_sheet_not_the_bare_bar() {
        let mut core = core_with_board();
        core.compact = true;
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:menu".into(), Value::Click), &state);
        let menu = core.panel(Panel::MainMenu).unwrap();
        assert!(menu.children.len() > 1, "the phone sheet needs a dropdown, a lone bar shows nothing");
    }

    fn title_shown(core: &Core) -> String {
        match &core.panel(Panel::TopBar).unwrap().find("topbar:title").unwrap().widget {
            Widget::Field { value, .. } => value.clone(),
            other => panic!("topbar:title is not a field: {other:?}"),
        }
    }

    /// Report `outer` px of window width the way the shell does: the inset canvas area only.
    fn viewport(core: &mut Core, outer: f32) {
        let state = core.ui_state(false, false);
        let inner = f64::from(outer - 2. * theme::VIEW_INSET_X);
        core.dispatch(Event::Viewport([0., 0., inner.max(1.), 600.]), &state);
        core.invalidate_topbar();
    }

    #[test]
    fn narrow_tab_windows_keep_the_whole_title_in_the_field() {
        let mut core = core_with_board();
        viewport(&mut core, theme::WINDOW_MIN_W);
        assert!(narrow_tabs(&core));
        assert_eq!(title_shown(&core), "9682 Art direction", "the field keeps the editable title");

        // Enter on an untouched field commits the whole title unchanged and never renames.
        let state = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::Ui(Panel::TopBar, "topbar:title".into(), Value::Text("9682 Art direction".into())),
            &state,
        );
        assert!(!effects.contains(&Effect::BoardChanged));
        assert_eq!(core.board().unwrap().title(), "9682 Art direction");

        // A real edit still renames.
        let effects = core.dispatch(
            Event::Ui(Panel::TopBar, "topbar:title".into(), Value::Text("Pirate".into())),
            &state,
        );
        assert!(effects.contains(&Effect::BoardChanged));
        assert_eq!(core.board().unwrap().title(), "Pirate");
        assert_eq!(title_shown(&core), "Pirate");
    }

    #[test]
    fn narrow_tab_windows_use_the_one_row_compact_top_bar() {
        fn island_children(core: &Core, id: &str) -> Vec<String> {
            core.panel(Panel::TopBar)
                .unwrap()
                .find(id)
                .unwrap_or_else(|| panic!("{id} missing"))
                .children
                .iter()
                .map(|child| child.id.clone())
                .collect()
        }
        let mut core = core_with_board();
        viewport(&mut core, 1440.);
        assert!(island_children(&core, "topbar:right").contains(&"topbar:share".to_owned()));
        assert!(island_children(&core, "topbar:left").contains(&"topbar:boards".to_owned()));
        assert!(core.panel(Panel::TopBar).unwrap().find("topbar:more").is_none(), "no overflow menu wide");

        // The boundary compares the window width, not the inset canvas area the shell reports.
        viewport(&mut core, TOPBAR_FULL_MIN_W - 1.);
        assert!(narrow_tabs(&core));
        assert!(core.panel(Panel::TopBar).unwrap().find("topbar:more").is_some());
        viewport(&mut core, TOPBAR_FULL_MIN_W + 1.);
        assert!(!narrow_tabs(&core), "a reported viewport one pixel wider keeps the full row");
        assert!(island_children(&core, "topbar:right").contains(&"topbar:share".to_owned()));

        // At the minimum window the wide row's items move into the More menu, so the islands stay
        // short enough to share the row instead of overlapping the tab strip or each other.
        viewport(&mut core, theme::WINDOW_MIN_W);
        assert!(core.panel(Panel::TopBar).unwrap().find("topbar:save").is_none(), "a settled save shows no badge");
        let left = island_children(&core, "topbar:left");
        let right = island_children(&core, "topbar:right");
        for id in ["topbar:menu", "topbar:title"] {
            assert!(left.contains(&id.to_owned()), "narrow row keeps {id}: {left:?}");
        }
        for id in ["topbar:boards", "topbar:layers"] {
            assert!(!left.contains(&id.to_owned()), "narrow row moves {id} into More: {left:?}");
        }
        assert_eq!(right, ["topbar:more"], "the right island is just the overflow menu");
        let more: Vec<String> = core.panel(Panel::TopBar).unwrap().find("topbar:more:list").unwrap()
            .children.iter().map(|row| row.id.clone()).collect();
        for id in ["topbar:share", "topbar:boards", "topbar:layers", "topbar:pin"] {
            assert!(core.panel(Panel::TopBar).unwrap().find(id).is_some(), "More keeps {id} reachable");
        }
        assert_eq!(more.len(), 8, "Share, comments, layers, versions, focus, overlay, boards, pin: {more:?}");

        // More opens on a narrow desktop row exactly like it does on a phone.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:more:trigger".into(), Value::Click), &state);
        assert_eq!(core.popover.as_deref(), Some("topbar:more"), "More opens on a narrow desktop row");
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:more:trigger".into(), Value::Click), &state);
        assert_eq!(core.popover, None);
        // The app menu button still opens the main menu (Windows/Linux have no native menu bar).
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:menu".into(), Value::Click), &state);
        assert!(core.menu_open(), "the hamburger keeps opening the app menu at the minimum window");
    }

    #[test]
    fn title_max_width_only_caps_the_box_under_narrow_tab_chrome() {
        let mut core = core_with_board();
        // No viewport reported yet: the shell's own clamps.
        assert_eq!(title_max_width(&core, false), theme::POPOVER_MENU_W);
        assert_eq!(title_max_width(&core, true), theme::TITLE_EDIT_MAX_W);

        viewport(&mut core, 1440.);
        assert_eq!(title_max_width(&core, false), theme::POPOVER_MENU_W);
        assert_eq!(title_max_width(&core, true), theme::TITLE_EDIT_MAX_W);

        viewport(&mut core, theme::WINDOW_MIN_W);
        assert_eq!(title_max_width(&core, false), TITLE_TABS_MAX_W);
        assert_eq!(title_max_width(&core, true), TITLE_TABS_MAX_W);

        // A shell without tab chrome keeps its normal field width at the same window size.
        core.set_capabilities(crate::Capabilities::viewer());
        viewport(&mut core, theme::WINDOW_MIN_W);
        assert_eq!(title_max_width(&core, false), theme::POPOVER_MENU_W);
        assert_eq!(title_max_width(&core, true), theme::TITLE_EDIT_MAX_W);
    }

    #[test]
    fn viewer_profile_keeps_the_full_title_at_the_minimum_window() {
        // The web profiles render one board; there is no tab strip showing the full name instead.
        let mut core = core_with_board();
        core.set_capabilities(crate::Capabilities::viewer());
        viewport(&mut core, theme::WINDOW_MIN_W);
        assert_eq!(title_shown(&core), "9682 Art direction");
        assert!(!topbar_has(&core, "topbar:more"), "the web viewer never gets the desktop overflow menu");
    }

    #[test]
    fn topbar_menu_is_available_without_a_board() {
        for caps in [crate::Capabilities::all(), crate::Capabilities::web_editor()] {
            let mut core = Core::new(Box::new(NullStore), 1);
            core.set_capabilities(caps);
            let tree = core.panel(Panel::TopBar).unwrap();
            assert!(matches!(
                tree.find("topbar:menu").unwrap().widget,
                Widget::IconButton { disabled: false, .. }
            ));
            core.dispatch(Event::Ui(Panel::TopBar, "topbar:menu".into(), Value::Click), &Default::default());
            assert!(core.menu_open());
            assert!(core.panel(Panel::MainMenu).is_some());
        }
    }

    #[test]
    fn topbar_hides_menu_button_with_system_menu_capability() {
        let mut core = core_with_board();
        assert!(core.panel(Panel::TopBar).unwrap().find("topbar:menu").is_some());

        core.set_capabilities(crate::Capabilities::macos());
        let tree = core.panel(Panel::TopBar).unwrap();
        assert!(tree.find("topbar:menu").is_none());
        assert!(tree.find("topbar:boards").is_some());
        assert!(tree.find("topbar:title").is_some());
    }

    fn pointer(at: [f64; 2]) -> crate::gesture::Pointer {
        crate::gesture::Pointer {
            at, button: crate::gesture::Button::Middle, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None,
                                                                                                                    pressure: None,
        }
    }

    fn wheel(core: &mut Core, dy: f64) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        let wheel = crate::gesture::Wheel { at: [400., 300.], dx: 0., dy, ctrl: true, shift: false, alt: false, lines: false, precise: false };
        core.dispatch(Event::Wheel(wheel), &state)
    }

    /// (says "Saving online…", Share button kind is gold) of the top bar as built now.
    fn save_and_share(core: &Core) -> (bool, bool) {
        let tree = core.panel(Panel::TopBar).unwrap();
        let gold = matches!(&tree.find("topbar:share").unwrap().widget, Widget::ActionButton { kind: ButtonKind::Gold, .. });
        (format!("{tree:?}").contains("Saving"), gold)
    }

    fn view_only(effects: &[Effect]) -> bool {
        effects.iter().all(|e| matches!(e, Effect::View | Effect::Net(crate::net::Out::Presence { .. })))
    }

    #[test]
    fn panning_and_zooming_are_view_changes_not_saves() {
        let mut core = core_with_board();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &state);
        let start = core.camera();
        core.dispatch(Event::PointerDown(pointer([400., 300.])), &state);
        for at in [[420., 310.], [460., 330.], [520., 360.]] {
            let fx = core.dispatch(Event::PointerMove(pointer(at)), &state);
            assert!(view_only(&fx) && core.last_event_view_only());
            assert!(!core.working());
            assert_eq!(save_and_share(&core), (false, true));
        }
        core.dispatch(Event::PointerUp(pointer([520., 360.])), &state);
        assert_ne!(core.camera(), start);
        let fx = wheel(&mut core, -40.);
        assert!(view_only(&fx) && core.last_event_view_only());
        let fx = core.dispatch(Event::Pinch { at: [400., 300.], delta: 0.2, alt: false }, &state);
        assert!(view_only(&fx) && core.last_event_view_only());
        assert!(!core.library.dirty);
        assert_eq!(save_and_share(&core), (false, true));
    }

    fn topbar_has(core: &Core, id: &str) -> bool {
        fn walk(n: &crate::ui::Node, id: &str) -> bool { n.id == id || n.children.iter().any(|c| walk(c, id)) }
        core.panel(crate::ui::Panel::TopBar).is_some_and(|n| walk(&n, id))
    }

    #[test]
    fn a_zoom_that_stops_following_rebuilds_the_cached_top_bar() {
        let mut core = core_with_board();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &state);
        wheel(&mut core, -10.);
        core.sync.following = Some("peer".into());
        core.invalidate_topbar();
        let following = topbar_has(&core, "topbar:following");
        wheel(&mut core, -40.);
        assert!(core.sync.following.is_none());
        assert!(!core.last_event_view_only(), "stopping the follow changes the top bar");
        if following { assert!(!topbar_has(&core, "topbar:following")); }
    }

    #[test]
    fn a_save_outside_dispatch_rebuilds_the_cached_top_bar() {
        let mut core = core_with_board();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &state);
        core.set_device(Box::new(FixedClock(SAVING_VISIBLE_AFTER_MS)));
        core.library.dirty = true;
        core.library.changed_at = Some(0);
        wheel(&mut core, -40.);
        assert!(core.last_event_view_only());
        assert_eq!(save_and_share(&core).0, true);
        // A save that happens outside `dispatch` (the shell's flush or send timer) must not leave "Saving online…" cached.
        core.library.dirty = false;
        core.send_pending();
        assert_eq!(save_and_share(&core).0, false, "Saved shows, not the cached Saving");
        core.library.dirty = true;
        wheel(&mut core, -40.);
        core.library.dirty = false;
        core.flush();
        assert_eq!(save_and_share(&core).0, false);
        core.set_compact_layout(!core.compact);
        assert!(!core.last_event_view_only());
    }

    struct Counting(Box<dyn Store>, std::rc::Rc<std::cell::Cell<usize>>);
    impl Counting {
        fn hit(&self) { self.1.set(self.1.get() + 1); }
    }
    impl Store for Counting {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.hit(); self.0.read(name) }
        fn exists(&self, name: &str) -> bool { self.hit(); self.0.exists(name) }
        fn size(&self, name: &str) -> Option<u64> { self.hit(); self.0.size(name) }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> { self.0.write(name, bytes) }
        fn list(&self, dir: &str) -> Vec<String> { self.hit(); self.0.list(dir) }
        fn remove(&self, name: &str) -> std::io::Result<()> { self.0.remove(name) }
    }

    #[test]
    fn zoom_on_a_kept_board_sends_nothing_and_reads_nothing_per_frame() {
        use crate::panels::share::tests::{keep_owner, kept};
        let mut core = keep_owner();
        kept(&mut core);
        core.dialog = None;
        core.sync.started = true;
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let inner = std::mem::replace(&mut core.store, Box::new(NullStore));
        core.store = Box::new(Counting(inner, reads.clone()));
        assert!(view_only(&wheel(&mut core, -40.)));
        let built = core.panel(Panel::TopBar);
        let after_first = reads.get();
        assert!(after_first > 0, "the first frame reads the sync settings");
        for dy in [-40., 40., -40.] {
            let fx = wheel(&mut core, dy);
            assert!(view_only(&fx) && core.last_event_view_only(), "{fx:?}");
            assert_eq!(core.panel(Panel::TopBar), built);
        }
        assert_eq!(reads.get(), after_first, "zoom frames reuse the top bar");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::TopBar, "topbar:menu".into(), Value::Click), &state);
        assert!(!core.last_event_view_only());
        assert!(matches!(core.panel(Panel::TopBar).unwrap().find("topbar:menu").unwrap().widget, Widget::IconButton { selected: true, .. }));
        assert!(reads.get() > after_first, "any other event builds it again");
    }

    #[test]
    fn topbar_renames_open_board() {
        let mut core = core_with_board();
        let state = core.ui_state(false, false);
        let effects = core.dispatch(
            Event::Ui(Panel::TopBar, "topbar:title".into(), Value::Text("Pirate Ghost Ship".into())),
            &state,
        );
        assert!(effects.contains(&Effect::BoardChanged));
        assert_eq!(core.board().unwrap().title(), "Pirate Ghost Ship");
    }

    #[test]
    fn topbar_save_status_shows_sync_note_unless_locked_or_failed() {
        let mut core = core_with_board();
        assert_eq!(save_status_text(&core, None), "");
        assert_eq!(
            save_status_text(&core, Some("Sending 2 images…".into())),
            "Sending 2 images…",
        );
        assert_eq!(
            save_status_text(&core, Some("Not synced yet".into())),
            "Not synced yet",
        );

        core.library.save_failed = true;
        assert_eq!(save_status_text(&core, Some("Not synced yet".into())), "Save failed");

        core.library.save_failed = false;
        core.library.locked_by = Some("other".into());
        assert_eq!(save_status_text(&core, Some("Not synced yet".into())), "Read-only");
    }

    #[test]
    fn owned_board_badge_uses_online_words_and_opens_share() {
        use crate::panels::share::tests::{internet, keep_owner, kept, KB};
        let mut core = keep_owner();
        core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        core.devsync.view.enabled = true;
        let label = |core: &Core| match keep_badge(core, false).unwrap().widget {
            Widget::ActionButton { label, .. } => label,
            other => panic!("expected a clickable badge, got {other:?}"),
        };
        assert_eq!(label(&core), "Saving online…");
        kept(&mut core);
        assert_eq!(label(&core), "Saved online");
        core.sync.lan_fallback.insert(KB.into());
        assert_eq!(label(&core), "Offline");
        core.sync.lan_fallback.clear();
        internet(&mut core, false);
        assert_eq!(label(&core), "Only on this device");
        keep::set_online_off(&core, KB, true);
        assert_eq!(label(&core), "Online saving off");
        core.dialog = None;
        handle(&mut core, "topbar:keep", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Share));
        assert!(keep::online_off(&core, KB));
    }

    #[test]
    fn kept_board_carries_a_cloud_mark_greyed_in_lan_only_mode() {
        use crate::panels::share::tests::{internet, keep_owner, kept, KB};
        let mut core = keep_owner();
        assert!(build(&core).unwrap().find("topbar:keep").is_none());
        kept(&mut core);
        assert!(matches!(
            &build(&core).unwrap().find("topbar:keep").unwrap().widget,
            Widget::Badge { tone: BadgeTone::Live, label, .. } if label == "Saved online"
        ));
        internet(&mut core, false);
        assert!(matches!(
            &build(&core).unwrap().find("topbar:keep").unwrap().widget,
            Widget::ActionButton { label, icon: Some(icon), disabled: false, .. } if label == "Offline" && icon == "lan-wifi.svg"
        ));
        // The mark opens Share, which has no network-mode shortcut.
        handle(&mut core, "topbar:keep", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Share));
        assert!(core.panel(Panel::Share).unwrap().find("share:open-settings").is_none());
        core.dialog = None;
        core.set_compact_layout(true);
        assert!(matches!(
            &build(&core).unwrap().find("topbar:keep").unwrap().widget,
            Widget::IconButton { tooltip, .. } if tooltip == "Offline"
        ));
        // Internet is on but this board cannot reach it: the mark must not say it is off.
        core.set_compact_layout(false);
        internet(&mut core, true);
        core.sync.lan_fallback.insert(KB.into());
        assert!(matches!(
            &build(&core).unwrap().find("topbar:keep").unwrap().widget,
            Widget::ActionButton { label, .. } if label == "Offline"
        ));

        // A board nobody was invited to is simply saved online, not shared.
        let mut alone = keep_owner();
        let me = alone.device.node_id();
        alone.access.records.insert(KB.into(), crate::access::tests::forged_owner_record(7, &me));
        kept(&mut alone);
        assert!(matches!(
            &build(&alone).unwrap().find("topbar:keep").unwrap().widget,
            Widget::Badge { tone: BadgeTone::Live, label, .. } if label == "Saved online"
        ));
    }

    #[test]
    fn guest_on_a_kept_board_with_no_member_online_sees_the_offline_line() {
        use crate::access::{self, Pending, Role};
        use crate::panels::share::tests::{internet, keep_owner, kept, KB};
        let mut owner = keep_owner();
        kept(&mut owner);
        access::create_link(&mut owner, KB, Role::Editor, false).unwrap();
        let link = access::record(&owner, KB).unwrap().body.links[0].id.clone();
        let secret = owner.access.link_secrets[KB][&link].clone();

        let mut guest = crate::access::tests::core(10);
        guest.auth.user = None;
        let join = serde_json::json!({ "linkJoin": { "link": link, "secret": secret, "name": "Guest" } });
        let guest_id = guest.device.node_id();
        access::on_message(&mut owner, KB, &guest_id, &serde_json::to_vec(&join).unwrap()).unwrap();
        let owner_id = owner.device.node_id();
        guest.access.pending.insert(KB.into(), Pending { owner: owner_id.clone(), since: 0, asked_at: Some(0), approval_confirmed: false, retried: false, grant: None });
        let rec = serde_json::json!({ "record": access::record(&owner, KB).unwrap() });
        access::on_message(&mut guest, KB, &owner_id, &serde_json::to_vec(&rec).unwrap()).unwrap();
        for fx in crate::keep::share_record(&owner, KB) {
            if let Effect::Net(crate::net::Out::KeepRecord { bytes, .. }) = fx {
                crate::keep::on_net(&mut guest, crate::net::In::KeepRecord { board: KB.into(), node: owner_id.clone(), bytes });
            }
        }
        internet(&mut guest, true);
        guest.board_id = Some(KB.into());
        guest.board = Some(crate::doc::Board::from_items("Kept", vec![], 1).unwrap());
        guest.sync.sessions.insert(KB.into(), sync::Session::default());
        assert!(crate::keep::is_kept(&guest, KB));
        assert_eq!(
            guest_offline_note(&guest).as_deref(),
            Some("Owner offline")
        );

        // A member device online: as today.
        let session = guest.sync.sessions.get_mut(KB).unwrap();
        session.peers.insert(owner_id, Default::default());
        assert_eq!(guest_offline_note(&guest), None);
    }

    #[test]
    fn waiting_top_bar_has_no_brand_under_canvas_first() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.caps.library = false;
        assert!(build(&core).unwrap().find("topbar:brand").is_some());
        core.set_capabilities(core.capabilities().with_canvas_first());
        assert!(build(&core).unwrap().find("topbar:brand").is_none());
    }

    #[test]
    fn pin_button_sits_in_topbar_toggles_ui_pinned_and_skips_compact() {
        let mut core = core_with_board();
        let pin = build(&core).unwrap().find("topbar:pin").expect("topbar:pin present").widget.clone();
        assert!(matches!(pin, Widget::IconButton { icon, selected: true, disabled: false, .. } if icon == "pin.svg"));

        core.dispatch(Event::Ui(Panel::TopBar, "topbar:pin".into(), Value::Click), &Default::default());
        assert!(!core.chrome_pinned());
        let pin = build(&core).unwrap().find("topbar:pin").unwrap().widget.clone();
        assert!(matches!(pin, Widget::IconButton { selected: false, .. }));

        core.set_compact_layout(true);
        assert!(build(&core).unwrap().find("topbar:pin").is_none(), "compact phone topbar stays unchanged");
        assert!(core.panel(Panel::MainMenu).is_none_or(|m| m.find("menu:view:pin-toolbars").is_none()));
        core.set_compact_layout(false);
        core.set_hover_capable(false);
        assert!(build(&core).unwrap().find("topbar:pin").is_none(), "hoverless touch hides topbar:pin");
    }
}
