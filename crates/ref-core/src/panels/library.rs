//! The home screen (`01-home`, `02-home-empty`), board library, and per-board menus.
use crate::action::Action;
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::keep::{self, KeepStatus};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, OpenDisposition, OpenSource, library, settings};

/// App version label shown on the empty home footer and About dialog.
/// Version shown in the app: `MIREF_VERSION` from the release script, or the current beta label in local builds.
pub(crate) fn app_version() -> String {
    crate::update::version_label(option_env!("MIREF_VERSION").unwrap_or("0.2.0 Beta 3"))
}/// Tooltip shown on the Home top-bar account avatar trigger.
pub const ACCOUNT_TOOLTIP: &str = tr_key("Account");
/// Tooltip shown on the collapsed "Showing 4 of N" control in All boards.
pub const SHOW_ALL_TOOLTIP: &str = tr_key("Show all boards");

/// Construct a service dialog button.
pub(crate) fn button(id: &str, label: &str, disabled: bool, danger: bool) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: None,
            shortcut: None,
            selected: false,
            disabled,
            danger,
            swatch: None,
        },
    )
}

fn action_btn(
    id: impl Into<String>,
    label: impl Into<String>,
    icon: Option<&str>,
    kind: ButtonKind,
    disabled: bool,
) -> Node {
    Node::leaf(
        id,
        Widget::ActionButton {
            label: label.into(),
            icon: icon.map(str::to_owned),
            shortcut: None,
            kind,
            disabled,
        },
    )
}

fn user_display_name(core: &Core) -> String {
    if let Some(user) = &core.auth.user
        && !user.name.trim().is_empty()
    {
        return user.name.trim().to_owned();
    }
    if let Some(settings::Value::Text(name)) = core.settings.get("displayName")
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    tr("Me").into_owned()
}

fn initials_for(name: &str) -> String {
    let mut parts = name.split_whitespace().filter(|w| !w.is_empty());
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => {
            let mut out = String::new();
            if let Some(ch) = a.chars().next() {
                out.push(ch.to_ascii_uppercase());
            }
            if let Some(ch) = b.chars().next() {
                out.push(ch.to_ascii_uppercase());
            }
            out
        }
        (Some(a), None) => a.chars().take(2).map(|c| c.to_ascii_uppercase()).collect(),
        _ => "ME".into(),
    }
}

fn team_label(core: &Core) -> Option<String> {
    let email = core.auth.user.as_ref()?.email.trim();
    let domain = email.split_once('@')?.1.trim();
    (!domain.is_empty()).then(|| domain.to_owned())
}

fn item_count_text(count: usize) -> String {
    if count == 1 {
        tr("1 item").into_owned()
    } else {
        let n = count.to_string();
        trf("{count} items", &[("count", &n)])
    }
}

fn board_count_text(count: usize) -> String {
    if count == 1 {
        tr("1 board on this device").into_owned()
    } else {
        let n = count.to_string();
        trf("{count} boards on this device", &[("count", &n)])
    }
}

fn month_day(ms: u64) -> String {
    const MONTHS: [&str; 12] = [
        tr_key("Jan"), tr_key("Feb"), tr_key("Mar"), tr_key("Apr"), tr_key("May"), tr_key("Jun"),
        tr_key("Jul"), tr_key("Aug"), tr_key("Sep"), tr_key("Oct"), tr_key("Nov"), tr_key("Dec"),
    ];
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as usize;
    let label = tr_str(MONTHS.get(month.saturating_sub(1)).copied().unwrap_or("Jan"));
    let day_s = day.to_string();
    trf("{month} {day}", &[("month", label.as_ref()), ("day", &day_s)])
}

fn card_time(updated: u64, now: u64) -> Option<String> {
    if updated == 0 {
        return None;
    }
    let age = now.saturating_sub(updated);
    let label = if age < 60_000 {
        tr("Just now").into_owned()
    } else if age < 3_600_000 {
        let n = (age / 60_000).to_string();
        trf("{count} min ago", &[("count", &n)])
    } else if age < 86_400_000 {
        let n = (age / 3_600_000).to_string();
        trf("{count} hr ago", &[("count", &n)])
    } else if age < 172_800_000 {
        tr("Yesterday").into_owned()
    } else {
        month_day(updated)
    };
    Some(label)
}

fn live_badge(core: &Core, board_id: &str) -> Option<String> {
    let count = core.sync.sessions.get(board_id).map_or(0, |s| s.peers.len());
    (count > 0).then(|| {
        let n = count.to_string();
        trf("{count} live", &[("count", &n)])
    })
}

/// Cloud-status mark on a library board tile (kept, behind, problem; greyed in LAN-only mode).
fn keep_badge(core: &Core, board_id: &str) -> Option<Node> {
    let kept = keep::is_kept(core, board_id);
    let (label, tone, icon) = match keep::status(core, board_id) {
        KeepStatus::Off => return None,
        KeepStatus::LanOnly => {
            if !kept {
                return None;
            }
            (tr("Kept online (LAN only)").into_owned(), BadgeTone::Neutral, "lan-wifi.svg")
        }
        KeepStatus::Kept => (tr("Kept online").into_owned(), BadgeTone::Live, "shield-check.svg"),
        KeepStatus::TurningOn | KeepStatus::Behind | KeepStatus::Pending => {
            (tr("Saving online…").into_owned(), BadgeTone::Gold, "upload.svg")
        }
        KeepStatus::Problem(_) => (tr("Online copy problem").into_owned(), BadgeTone::Danger, "alert-triangle.svg"),
    };
    Some(Node::leaf(
        format!("board:{board_id}:keep"),
        Widget::Badge { label, tone, icon: Some(icon.into()), dot: false },
    ))
}

/// Whether Home renders its own window-titlebar row (`library:top` with brand + traffic-light clearance).
///
/// When `caps.tabs` is enabled, the desktop `WindowHost` renders the top tab strip across Home,
/// Waiting and Board views, so Home omits the duplicate internal titlebar chrome while keeping
/// shortcuts, settings and account controls reachable inside the page.
/// Label of the "show this board's folder" command in the OS's own words.
pub fn reveal_label(platform: crate::Platform) -> String {
    match platform {
        crate::Platform::Mac => tr("Show in Finder"),
        crate::Platform::Windows => tr("Show in Explorer"),
        crate::Platform::Linux => tr("Show in folder"),
    }
    .into_owned()
}

pub fn shows_window_titlebar(core: &Core) -> bool {
    core.board.is_none() && !core.caps.tabs
}

/// If `id` is a per-board library menu mutation (`rename`, `delete`, `clean-media`), return the
/// validated board ID so a multi-tab desktop host can route it to the live owning tab.
pub fn board_mutation_target(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("board:")?;
    let (board, action) = rest.split_once(':')?;
    (library::valid_id(board) && matches!(action, "rename" | "delete" | "clean-media"))
        .then_some(board)
}

fn user_controls(core: &Core, empty: bool) -> Node {
    let name = user_display_name(core);
    let account_open = core.popover.as_deref() == Some("library:account");
    let mut account_menu = Vec::new();
    if let Some(user) = &core.auth.user {
        let email = user.email.trim();
        let header = if !email.is_empty() { email.to_owned() } else { name.clone() };
        account_menu.push(Node::leaf(
            "library:account:email",
            Widget::Text { text: header, tone: Tone::Muted },
        ));
        account_menu.push(Node::leaf("library:account:divider", Widget::Divider));
        account_menu.push(button("library:account:profile", &tr("Profile settings"), false, false));
        account_menu.push(button("library:account:sign-out", &tr("Sign out"), core.auth.busy, true));
    } else {
        let unconfigured = core.auth.configured == Some(false);
        account_menu.push(Node::leaf(
            "library:account:email",
            Widget::Text {
                text: if unconfigured { tr(crate::auth::UNCONFIGURED_MSG) } else { tr("Not signed in") }.into_owned(),
                tone: Tone::Muted,
            },
        ));
        account_menu.push(Node::leaf("library:account:divider", Widget::Divider));
        account_menu.push(button(
            "library:account:sign-in",
            &tr("Sign in with Google"),
            core.auth.busy || unconfigured,
            false,
        ));
        account_menu.push(button("library:account:profile", &tr("Profile settings"), false, false));
    }
    let picture = core.auth.user.as_ref().map(|u| u.picture.as_str()).unwrap_or("");
    let avatar_trigger = Node::leaf(
        "library:avatar",
        Widget::Avatar {
            initials: initials_for(&name),
            peer_index: 0,
            medium: false,
            online: None,
            image: core.avatar_image(picture),
        },
    );
    let account_popover = Node::with(
        "library:account",
        Widget::Popover { trigger: Box::new(avatar_trigger), open: account_open },
        vec![Node::with("library:account:menu", Widget::Menu, account_menu)],
    );
    let mut user_children = vec![
        Node::leaf(
            "library:shortcuts",
            Widget::IconButton {
                icon: "help-circle.svg".into(),
                tooltip: if empty { tr("Keyboard shortcuts") } else { tr("Keyboard shortcuts (?)") }.into_owned(),
                selected: core.dialog == Some(Panel::Shortcuts),
                disabled: false,
            },
        ),
        Node::leaf(
            "library:settings",
            Widget::IconButton {
                icon: "settings.svg".into(),
                tooltip: tr("Settings").into_owned(),
                selected: core.dialog == Some(Panel::Settings),
                disabled: false,
            },
        ),
        account_popover,
    ];
    if !empty {
        user_children.push(Node::leaf(
            "library:user-name",
            Widget::Text { text: name, tone: Tone::Normal },
        ));
    }
    Node::with("library:user", Widget::Row { gap: theme::SPACE_6 }, user_children)
}

fn top_bar(core: &Core, empty: bool) -> Node {
    let mut brand_children = vec![Node::leaf(
        "library:brand:mark",
        Widget::Brand { kind: crate::ui::BrandKind::Wordmark },
    )];
    if let Some(team) = team_label(core) {
        brand_children.push(Node::leaf(
            "library:brand:team",
            Widget::Text { text: team, tone: Tone::Muted },
        ));
    }
    Node::with(
        "library:top",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::with("library:brand", Widget::Row { gap: theme::SPACE_10 }, brand_children),
            user_controls(core, empty),
        ],
    )
}

fn card(core: &Core, board: &library::Summary, pinned: bool, now: u64) -> Node {
    let id = format!("board:{}", board.id);
    let more = format!("{id}:more");
    let open = core.popover.as_deref() == Some(&more);
    let items = item_count_text(board.item_count);
    let subtitle = match card_time(board.updated, now) {
        Some(when) => format!("{items}\t{when}"),
        None => items,
    };
    let pin_label = if pinned { tr("Unpin") } else { tr("Pin") };
    let mut menu = Vec::new();
    if core.caps.tabs {
        menu.push(button(&format!("{id}:open-current"), &tr("Open in current tab"), false, false));
        menu.push(button(&format!("{id}:open-new-tab"), &tr("Open in new tab"), false, false));
    } else {
        menu.push(button(&format!("{id}:open"), &tr("Open"), false, false));
    }
    menu.extend([
        Node::leaf(
            format!("{id}:rename"),
            Widget::Field {
                label: tr("Rename").into_owned(),
                value: board.title.clone(),
                placeholder: tr("Board name").into_owned(),
                max_len: 200,
                error: String::new(),
                disabled: false,
            },
        ),
        button(&format!("{id}:pin"), &pin_label, false, false),
        button(&format!("{id}:duplicate"), &tr("Duplicate board"), false, false),
    ]);
    if core.caps.folder_picker {
        menu.push(button(&format!("{id}:reveal"), &reveal_label(core.platform()), false, false));
    }
    menu.extend([
        button(&format!("{id}:clean-media"), &tr("Clean up unused media"), false, false),
        button(&format!("{id}:export"), &tr("Export as PureRef…"), false, false),
        Node::leaf(format!("{id}:divider"), Widget::Divider),
        button(&format!("{id}:delete"), &tr("Delete"), false, true),
    ]);
    let trigger = Node::leaf(
        format!("{id}:more:trigger"),
        Widget::IconButton {
            icon: "more.svg".into(),
            tooltip: tr("More actions").into_owned(),
            selected: open,
            disabled: false,
        },
    );
    let popover = Node::with(
        &more,
        Widget::Popover { trigger: Box::new(trigger), open },
        vec![Node::with(format!("{id}:menu"), Widget::Menu, menu)],
    );
    let thumb_data = Node::leaf(
        format!("{id}:thumb"),
        Widget::Custom {
            kind: "board-thumbnail".into(),
            data: serde_json::json!({
                "boardId": board.id,
                "blobs": board.preview.blobs,
                "swatches": board.preview.swatches,
                "tiles": board.preview.tiles,
                "pinned": pinned,
            })
            .to_string(),
        },
    );
    let selected = core.board_id.as_deref() == Some(board.id.as_str());
    let badge = live_badge(core, &board.id);
    let badge_live = badge.is_some();
    let mut card_children = vec![thumb_data];
    if let Some(keep) = keep_badge(core, &board.id) {
        card_children.push(keep);
    }
    card_children.push(popover);
    Node::with(
        &id,
        Widget::ThumbnailCard {
            title: board.title.clone(),
            subtitle,
            badge,
            badge_live,
            preview_color: board.preview.color.clone(),
            pinned,
            selected,
        },
        card_children,
    )
}

fn corrupt_card(cb: &library::CorruptBoard) -> Node {
    let id = format!("board:corrupt:{}", cb.id);
    Node::with(
        &id,
        Widget::Card {
            title: cb.title.clone(),
            subtitle: cb.reason.clone(),
            selected: false,
        },
        vec![action_btn(
            format!("{id}:remove"),
            tr("Remove"),
            Some("trash.svg"),
            ButtonKind::DangerQuiet,
            false,
        )],
    )
}

fn empty_home(core: &Core) -> Node {
    let hero = Node::with(
        "library:header",
        Widget::Stack { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "library:empty:preview",
                Widget::Custom { kind: "empty-home-preview".into(), data: "{}".into() },
            ),
            Node::leaf(
                "library:title",
                Widget::Text {
                    text: tr("Start your first reference board").into_owned(),
                    tone: Tone::Normal,
                },
            ),
            Node::leaf(
                "library:empty",
                Widget::Text {
                    text: tr("Gather concept art, colour palettes, videos, and studio notes on one \
                        quiet canvas. Boards save automatically on this device and sync directly \
                        with your team.")
                        .into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::with(
                "library:actions",
                Widget::Row { gap: theme::SPACE_10 },
                vec![
                    action_btn("library:new", tr("New board"), Some("plus.svg"), ButtonKind::Gold, false),
                    action_btn(
                        "library:import",
                        tr("Open board file"),
                        Some("folder-open.svg"),
                        ButtonKind::Surface,
                        false,
                    ),
                ],
            ),
        ],
    );
    let templates = [
        (
            "library:template:three-pages",
            tr_key("3-page board"),
            tr_key("Separate pages for mood, assets, and final sign-off."),
        ),
        (
            "library:template:hyper-casual",
            tr_key("Hyper Casual"),
            tr_key("Framed for gameplay loops, props, shaders, and UI kits."),
        ),
        (
            "library:template:web",
            tr_key("Web Direction"),
            tr_key("Grid layout for typography, palettes, and page references."),
        ),
        (
            "library:template:demo",
            tr_key("Demo board"),
            tr_key("Explore a ready-made board with palettes, art, and notes."),
        ),
    ]
    .into_iter()
    .map(|(id, title, subtitle)| {
        Node::leaf(
            id,
            Widget::Card { title: tr_str(title).into_owned(), subtitle: tr_str(subtitle).into_owned(), selected: false },
        )
    })
    .collect();
    let starter = Node::with(
        "library:templates",
        Widget::Group { title: tr("Start from a template").into_owned() },
        vec![
            Node::leaf(
                "library:drop-hint",
                Widget::Text {
                    text: tr("Or drag a .pur or .mir file anywhere on this window").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::with(
                "library:templates:grid",
                Widget::Grid { min_width: theme::POPOVER_MENU_W },
                templates,
            ),
        ],
    );
    let footer = Node::with(
        "library:footer",
        Widget::Row { gap: theme::SPACE_16 },
        vec![
            Node::leaf(
                "library:footer:formats",
                Widget::Text {
                    text: tr("Supports PureRef (.pur), MiRef (.mir), images, GIFs, and video.")
                        .into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf(
                "library:footer:shortcuts",
                Widget::Text { text: tr("Press ? for keyboard shortcuts").into_owned(), tone: Tone::Muted },
            ),
            Node::leaf(
                "library:footer:version",
                Widget::Text {
                    text: format!("MiRef {}", app_version()),
                    tone: Tone::Muted,
                },
            ),
        ],
    );
    let mut children = Vec::with_capacity(4);
    if shows_window_titlebar(core) {
        children.push(top_bar(core, true));
    } else {
        children.push(Node::with(
            "library:page-bar",
            Widget::Row { gap: theme::SPACE_12 },
            vec![user_controls(core, true)],
        ));
    }
    children.extend([hero, starter, footer]);
    Node::with(
        "library",
        Widget::Stack { gap: theme::SPACE_24 },
        children,
    )
}

fn sorted_boards(core: &Core) -> Vec<library::Summary> {
    // The library is ordered by modification time; opening a board only changes Recent.
    library::list(core)
}

/// Build the library full window (`01-home` / `02-home-empty`) or the Boards dialog.
pub fn build(core: &Core) -> Option<Node> {
    if core.board.is_some() && core.dialog != Some(Panel::Library) {
        return None;
    }
    let recent = library::recents(core);
    let boards = sorted_boards(core);
    let corrupt = library::corrupt_boards(core);
    let is_pinned = |id: &str| recent.iter().any(|r| r.id == id && r.pinned);
    if core.board.is_none() && boards.is_empty() && corrupt.is_empty() {
        return Some(empty_home(core));
    }
    let now = core.device.now_ms();
    let actions = Node::with(
        "library:actions",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "library:search",
                Widget::Field {
                    label: String::new(),
                    value: core.library.search.clone(),
                    placeholder: tr("Search boards").into_owned(),
                    max_len: 120,
                    error: String::new(),
                    disabled: false,
                },
            ),
            action_btn(
                "library:import",
                tr("Open board file"),
                Some("folder-open.svg"),
                ButtonKind::Surface,
                false,
            ),
            action_btn("library:new", tr("New board"), Some("plus.svg"), ButtonKind::Gold, false),
        ],
    );
    let mut children = Vec::new();
    if core.board.is_none() {
        if shows_window_titlebar(core) {
            children.push(top_bar(core, false));
        }
        children.push(Node::with(
            "library:header",
            Widget::Row { gap: theme::SPACE_12 },
            vec![
                Node::leaf(
                    "library:title",
                    Widget::Text { text: tr("Your boards").into_owned(), tone: Tone::Normal },
                ),
                Node::leaf(
                    "library:count",
                    Widget::Text { text: board_count_text(boards.len()), tone: Tone::Muted },
                ),
                actions,
            ],
        ));
    } else {
        children.push(Node::with(
            "library:header",
            Widget::Row { gap: theme::SPACE_12 },
            vec![
                Node::leaf(
                    "library:count",
                    Widget::Text { text: board_count_text(boards.len()), tone: Tone::Muted },
                ),
                actions,
            ],
        ));
    }
    let templates_strip = Node::with(
        "library:templates",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "library:templates:label",
                Widget::Text { text: tr("Templates").into_owned(), tone: Tone::Muted },
            ),
            action_btn(
                "library:template:three-pages",
                tr("3-page board"),
                None,
                ButtonKind::Surface,
                false,
            ),
            action_btn(
                "library:template:hyper-casual",
                tr("Hyper Casual"),
                None,
                ButtonKind::Surface,
                false,
            ),
            action_btn(
                "library:template:web",
                tr("Web Direction"),
                None,
                ButtonKind::Surface,
                false,
            ),
            action_btn(
                "library:template:demo",
                tr("Demo board"),
                Some("sparkle.svg"),
                ButtonKind::Surface,
                false,
            ),
        ],
    );
    let mut utility_children = vec![templates_strip];
    if core.board.is_none() && !shows_window_titlebar(core) {
        utility_children.push(user_controls(core, false));
    }
    children.push(Node::with(
        "library:utility",
        Widget::Row { gap: theme::SPACE_16 },
        utility_children,
    ));
    children.push(Node::leaf("library:utility:divider", Widget::Divider));

    let query = core.library.search.trim().to_ascii_lowercase();
    let matches_query = |b: &library::Summary| {
        query.is_empty() || b.title.to_ascii_lowercase().contains(&query)
    };
    let searching = !query.is_empty();
    let pinned_boards: Vec<_> = boards
        .iter()
        .filter(|b| !searching && is_pinned(&b.id))
        .collect();
    // Recent: last opened (up to 6), not already shown as pinned; hidden while searching.
    let recent_boards: Vec<_> = if searching {
        Vec::new()
    } else {
        // `recentFilesCount` bounds the unpinned recents (`library::recent_files`).
        let files = library::recent_files(core);
        let mut opened: Vec<_> = files.iter().filter(|r| !r.pinned).collect();
        opened.sort_by(|a, b| b.opened.cmp(&a.opened));
        opened
            .into_iter()
            .filter_map(|r| boards.iter().find(|b| b.id == r.id))
            .collect()
    };
    let in_top = |id: &str| pinned_boards.iter().any(|b| b.id == id) || recent_boards.iter().any(|b| b.id == id);
    if !pinned_boards.is_empty() {
        let pinned_cards = pinned_boards.iter().map(|b| card(core, b, true, now)).collect();
        children.push(Node::with(
            "library:pinned",
            Widget::Group { title: tr("Pinned").into_owned() },
            vec![
                Node::leaf(
                    "library:drop-hint",
                    Widget::Text {
                        text: tr("Drag .pur or .mir files here to import").into_owned(),
                        tone: Tone::Muted,
                    },
                ),
                Node::with(
                    "library:pinned:grid",
                    Widget::Grid { min_width: theme::THUMB_H * 2.0 },
                    pinned_cards,
                ),
            ],
        ));
    }

    if !recent_boards.is_empty() {
        let mut items = vec![action_btn(
            "library:clear-recent",
            tr("Clear recent"),
            None,
            ButtonKind::Ghost,
            false,
        )];
        items.push(Node::with(
            "library:recent:grid",
            Widget::Grid { min_width: theme::SWATCH_GRID_W },
            recent_boards.iter().map(|b| card(core, b, is_pinned(&b.id), now)).collect(),
        ));
        children.push(Node::with(
            "library:recent",
            Widget::Group { title: tr("Recent").into_owned() },
            items,
        ));
    }

    let all_boards: Vec<_> = boards
        .iter()
        .filter(|b| !in_top(&b.id) && matches_query(b))
        .collect();
    let total_unpinned = boards.iter().filter(|b| !in_top(&b.id)).count();
    if !all_boards.is_empty() {
        let can_toggle = query.is_empty() && all_boards.len() > 4;
        let showing_all = !query.is_empty() || core.library.show_all_boards || !can_toggle;
        let visible_count = if showing_all { all_boards.len() } else { all_boards.len().min(4) };
        let all_cards = all_boards
            .iter()
            .take(visible_count)
            .map(|b| card(core, b, is_pinned(&b.id), now))
            .collect();
        let shown_s = visible_count.to_string();
        let total_s = total_unpinned.to_string();
        let showing_label = trf("Showing {shown} of {total}", &[("shown", &shown_s), ("total", &total_s)]);
        let header_right = if can_toggle && !core.library.show_all_boards {
            action_btn(
                "library:all:toggle",
                showing_label,
                None,
                ButtonKind::Ghost,
                false,
            )
        } else if can_toggle {
            Node::with(
                "library:all:note",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "library:all:count",
                        Widget::Text {
                            text: showing_label,
                            tone: Tone::Muted,
                        },
                    ),
                    action_btn("library:all:toggle", tr("Show fewer"), None, ButtonKind::Ghost, false),
                ],
            )
        } else {
            Node::leaf(
                "library:all:note",
                Widget::Text {
                    text: showing_label,
                    tone: Tone::Muted,
                },
            )
        };
        children.push(Node::with(
            "library:all",
            Widget::Group { title: tr("All boards").into_owned() },
            vec![
                header_right,
                Node::with(
                    "library:all:grid",
                    Widget::Grid { min_width: theme::SWATCH_GRID_W },
                    all_cards,
                ),
            ],
        ));
    } else if boards.is_empty() && corrupt.is_empty() {
        children.push(Node::with(
            "library:all",
            Widget::Group { title: tr("All boards").into_owned() },
            vec![Node::leaf(
                "library:empty",
                Widget::Text { text: tr("No boards yet").into_owned(), tone: Tone::Muted },
            )],
        ));
    } else if pinned_boards.is_empty() && recent_boards.is_empty() && corrupt.is_empty() {
        children.push(Node::with(
            "library:all",
            Widget::Group { title: tr("All boards").into_owned() },
            vec![Node::leaf(
                "library:empty",
                Widget::Text { text: tr("No matching boards").into_owned(), tone: Tone::Muted },
            )],
        ));
    }

    let matching_corrupt: Vec<_> = corrupt
        .iter()
        .filter(|cb| {
            query.is_empty()
                || cb.title.to_ascii_lowercase().contains(&query)
                || cb.reason.to_ascii_lowercase().contains(&query)
        })
        .collect();
    if !matching_corrupt.is_empty() {
        let cards = matching_corrupt.into_iter().map(corrupt_card).collect();
        children.push(Node::with(
            "library:corrupt",
            Widget::Group { title: tr("Damaged boards").into_owned() },
            vec![Node::with(
                "library:corrupt:grid",
                Widget::Grid { min_width: theme::SWATCH_GRID_W },
                cards,
            )],
        ));
    }

    let widget = if core.board.is_some() {
        Widget::Dialog { title: tr("Your boards").into_owned() }
    } else {
        Widget::Stack { gap: theme::SPACE_16 }
    };
    Some(Node::with("library", widget, children))
}

/// Handle library actions and the stable board menu node IDs.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if id == "library" && value == Value::Click {
        core.dialog = None;
        return vec![Effect::View];
    }
    if id == "library:new" && value == Value::Click {
        return core.run_action(Action::NewBoard);
    }
    if id == "library:import" && value == Value::Click {
        return core.run_action(Action::ImportFile);
    }
    if id == "library:shortcuts" && value == Value::Click {
        core.dialog = Some(Panel::Shortcuts);
        return vec![Effect::View];
    }
    if id == "library:settings" && value == Value::Click {
        core.dialog = Some(Panel::Settings);
        return vec![Effect::View];
    }
    if matches!(id, "library:account" | "library:avatar") && value == Value::Click {
        core.popover = if core.popover.as_deref() == Some("library:account") {
            None
        } else {
            Some("library:account".into())
        };
        return vec![Effect::View];
    }
    if id == "library:account:profile" && value == Value::Click {
        core.popover = None;
        core.settings.ui_section = Some("profile".into());
        core.dialog = Some(Panel::Settings);
        return vec![Effect::View];
    }
    if id == "library:account:sign-out" && value == Value::Click {
        return crate::auth::sign_out(core);
    }
    if id == "library:account:sign-in" && value == Value::Click {
        core.popover = None;
        return crate::auth::sign_in(core, None);
    }
    if id == "library:all:toggle" && value == Value::Click {
        core.library.show_all_boards = !core.library.show_all_boards;
        return vec![Effect::View];
    }
    if id == "library:search"
        && let Value::Text(query) = value
    {
        core.library.search = query.chars().take(120).collect();
        return vec![Effect::View];
    }
    if id == "library:clear-recent" && value == Value::Click {
        return library::clear_recent(core);
    }
    if let Some(rest) = id.strip_prefix("board:corrupt:")
        && value == Value::Click
    {
        if let Some(board) = rest.strip_suffix(":remove")
            && library::valid_id(board)
        {
            return library::delete(core, board);
        }
        return Vec::new();
    }
    if let Some(rest) = id.strip_prefix("library:template:")
        && value == Value::Click
    {
        let (template, disposition) = match rest.rsplit_once(':') {
            Some((tpl, "current")) => (tpl, OpenDisposition::CurrentTab),
            Some((tpl, "new-tab")) => (tpl, OpenDisposition::NewTab),
            _ => (rest, OpenDisposition::Default),
        };
        return core.open_or_intent(
            OpenSource::Template {
                title: tr("Untitled board").into_owned(),
                template: template.into(),
            },
            disposition,
        );
    }
    if let Some(rest) = id.strip_prefix("recent:")
        && value == Value::Click
    {
        if let Some(board) = rest.strip_suffix(":pin") {
            return library::toggle_pin(core, board);
        }
        let (board, disposition) = match rest.rsplit_once(':') {
            Some((b, "current")) => (b, OpenDisposition::CurrentTab),
            Some((b, "new-tab")) => (b, OpenDisposition::NewTab),
            _ => (rest, OpenDisposition::Default),
        };
        return core.open_or_intent(OpenSource::Board(board.into()), disposition);
    }
    let Some(rest) = id.strip_prefix("board:") else {
        return Vec::new();
    };
    let (board, action) = rest.split_once(':').unwrap_or((rest, "open"));
    if !library::valid_id(board) {
        return Vec::new();
    }
    match (action, value) {
        ("open" | "open-current" | "open-new-tab", Value::Click) => {
            let had_popover = core.popover.take().is_some();
            let disposition = match action {
                "open-current" => OpenDisposition::CurrentTab,
                "open-new-tab" => OpenDisposition::NewTab,
                _ => OpenDisposition::Default,
            };
            let mut effects = core.open_or_intent(OpenSource::Board(board.into()), disposition);
            if had_popover && !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        ("rename", Value::Text(title)) => {
            core.popover = None;
            let mut effects = library::rename(core, board, &title);
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        ("pin", Value::Click) => {
            core.popover = None;
            library::toggle_pin(core, board)
        }
        ("duplicate", Value::Click) => {
            core.popover = None;
            library::duplicate_board(core, board)
        }
        ("reveal", Value::Click) if core.caps.folder_picker => {
            core.popover = None;
            vec![Effect::RevealBoard(board.into()), Effect::View]
        }
        ("clean-media", Value::Click) => {
            core.popover = None;
            library::clean_unused_media_for(core, board)
        }
        ("delete", Value::Click) => {
            core.popover = None;
            library::delete(core, board)
        }
        ("export", Value::Click) => {
            core.popover = None;
            let mut effects = library::export_board(core, board);
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        ("more" | "more:trigger", Value::Click) => {
            let id = format!("board:{board}:more");
            core.popover = if core.popover.as_ref() == Some(&id) { None } else { Some(id) };
            vec![Effect::View]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{populate, setup, successful};

    #[test]
    fn opening_an_older_board_does_not_reorder_all_boards() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Older", ""));
        let older = core.board_id().unwrap().to_owned();
        now.set(now.get() + 2000);
        successful(library::create(&mut core, "Newer", ""));
        let newer = core.board_id().unwrap().to_owned();
        core.board = None;
        now.set(now.get() + 2000);
        successful(library::open(&mut core, &older));
        let recent = library::recents(&core);
        assert_eq!(recent[0].id, older);
        let boards = sorted_boards(&core);
        assert_eq!(boards[0].id, newer);
        assert_eq!(boards[1].id, older);
    }

    #[test]
    fn empty_home_matches_demo_copy_and_templates() {
        let (mut core, _, _) = setup();
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("library:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Start your first reference board"
        ));
        assert!(tree.find("library:new").is_some());
        assert!(tree.find("library:import").is_some());
        for tpl in ["three-pages", "hyper-casual", "web", "demo"] {
            assert!(tree.find(&format!("library:template:{tpl}")).is_some());
        }
        // Under default desktop tabs, clicking a template emits OpenIntent without mutating Core.
        let fx = handle(&mut core, "library:template:demo", Value::Click);
        assert!(core.board().is_none(), "intent must not mutate core before execute_open");
        let intent = fx.into_iter().find_map(|e| match e {
            Effect::OpenIntent(intent) => Some(intent),
            _ => None,
        }).expect("expected OpenIntent");
        assert_eq!(intent.disposition, OpenDisposition::Default);
        // The template contents are asserted once, in `tests/open_intents_drag.rs`.
        successful(core.execute_open(intent.source));
        assert_eq!(core.board().unwrap().title(), "Demo board");
    }

    #[test]
    fn library_tree_cards_order_and_ids() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "First", ""));
        let first = core.board_id().unwrap().to_owned();
        populate(&mut core, 1);
        successful(library::save(&mut core));
        now.set(now.get() + 2000);
        successful(library::create(&mut core, "Second", ""));
        let second = core.board_id().unwrap().to_owned();
        successful(library::toggle_pin(&mut core, &first));
        core.board = None;
        core.board_id = None;

        let tree = build(&core).unwrap();
        assert!(tree.find("library:header").is_some());
        assert!(tree.find("library:templates").is_some());
        assert!(tree.find("library:search").is_some());
        let pinned_grid = tree.find("library:pinned:grid").unwrap();
        assert!(matches!(pinned_grid.widget, Widget::Grid { .. }));
        assert_eq!(pinned_grid.children.len(), 1);
        assert_eq!(pinned_grid.children[0].id, format!("board:{first}"));
        assert!(matches!(
            &pinned_grid.children[0].widget,
            Widget::ThumbnailCard { title, subtitle, pinned, selected, .. }
                if title == "First" && subtitle.starts_with("1 item") && *pinned && !selected
        ));
        let recent_grid = tree.find("library:recent:grid").unwrap();
        assert_eq!(recent_grid.children.len(), 1);
        assert_eq!(recent_grid.children[0].id, format!("board:{second}"));
        assert!(tree.find("library:all:grid").is_none());
        for suffix in ["", ":more", ":rename", ":delete", ":thumb"] {
            assert!(tree.find(&format!("board:{first}{suffix}")).is_some());
        }

        handle(&mut core, "library:search", Value::Text("Sec".into()));
        let filtered = build(&core).unwrap();
        assert!(filtered.find("library:pinned").is_none());
        assert_eq!(filtered.find("library:all:grid").unwrap().children.len(), 1);
        handle(&mut core, "library:search", Value::Text(String::new()));

        handle(&mut core, &format!("board:{first}:more"), Value::Click);
        assert_eq!(core.popover.as_deref(), Some(format!("board:{first}:more").as_str()));
        successful(handle(&mut core, &format!("board:{first}:rename"), Value::Text("Renamed".into())));
        assert_eq!(library::list(&core).iter().find(|b| b.id == first).unwrap().title, "Renamed");
        let open_fx = handle(&mut core, &format!("board:{second}"), Value::Click);
        assert!(core.board_id.is_none(), "intent must not open directly when caps.tabs is true");
        let intent = open_fx.into_iter().find_map(|e| match e {
            Effect::OpenIntent(intent) => Some(intent),
            _ => None,
        }).expect("expected OpenIntent");
        assert_eq!(intent.source, OpenSource::Board(second.clone()));
        assert_eq!(intent.disposition, OpenDisposition::Default);
        successful(core.execute_open(intent.source));
        assert_eq!(core.board_id.as_deref(), Some(second.as_str()));
        successful(handle(&mut core, &format!("board:{first}:delete"), Value::Click));
        assert!(library::list(&core).iter().all(|b| b.id != first));
    }

    #[test]
    fn board_thumbnail_exposes_image_blobs_and_swatches() {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Art board", "demo"));
        let id = core.board_id().unwrap().to_owned();
        let png = {
            let img = image::RgbaImage::from_pixel(8, 6, image::Rgba([40, 120, 180, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        successful(library::file(&mut core, "add-media", "key.png", png.clone()));
        successful(library::save(&mut core));
        core.board = None;
        core.board_id = None;

        let preview = library::thumbnail(&core, &id).unwrap();
        assert_eq!(preview.blobs.len(), 1);
        assert_eq!(library::board_blob(&core, &id, &preview.blobs[0]).unwrap(), png);
        assert_eq!(preview.color.as_deref(), Some("#18364a"));

        let tree = build(&core).unwrap();
        let thumb = tree.find(&format!("board:{id}:thumb")).unwrap();
        let Widget::Custom { kind, data } = &thumb.widget else {
            panic!("expected board-thumbnail custom node");
        };
        assert_eq!(kind, "board-thumbnail");
        let parsed: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(parsed["blobs"][0], preview.blobs[0]);
        assert_eq!(parsed["swatches"][0], "#18364a");
    }

    #[test]
    fn home_actions_emit_view_effect() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Alpha", ""));
        let alpha = core.board_id().unwrap().to_owned();
        now.set(now.get() + 2000);
        successful(library::create(&mut core, "Beta", ""));
        let beta = core.board_id().unwrap().to_owned();
        // Return to Home (no board open).
        core.board = None;
        core.board_id = None;

        // Pin and unpin from the card menu emit Effect::View.
        let fx = handle(&mut core, &format!("board:{alpha}:pin"), Value::Click);
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert!(library::recents(&core).iter().any(|r| r.id == alpha && r.pinned));

        let fx = handle(&mut core, &format!("board:{alpha}:pin"), Value::Click);
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert!(library::recents(&core).iter().any(|r| r.id == alpha && !r.pinned));

        // Clear recent emits Effect::View.
        let fx = handle(&mut core, "library:clear-recent", Value::Click);
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert!(library::recents(&core).is_empty());

        // Rename and delete of a closed board emit Effect::View.
        let fx = handle(&mut core, &format!("board:{beta}:rename"), Value::Text("Beta Renamed".into()));
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert_eq!(library::list(&core).iter().find(|b| b.id == beta).unwrap().title, "Beta Renamed");

        let fx = handle(&mut core, &format!("board:{beta}:delete"), Value::Click);
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert!(library::list(&core).iter().all(|b| b.id != beta));
    }

    #[test]
    fn home_shows_corrupt_board_remove_duplicate_and_no_import_report() {
        use crate::Store;
        let (mut core, store, now) = setup();
        successful(library::create(&mut core, "First", ""));
        let first = core.board_id().unwrap().to_owned();
        now.set(now.get() + 2000);
        successful(library::create(&mut core, "Second", ""));
        store.write("boards/corrupt-1/board.json", br#"{"title":"Damaged"}"#).unwrap();
        store.write("boards/corrupt-1/doc.loro", b"broken").unwrap();
        library::invalidate_cache(&core);
        core.board = None;
        core.board_id = None;

        let tree = build(&core).unwrap();
        assert!(tree.find("library:reports").is_none());

        // Corrupt board shows as a card with a working Remove button.
        assert!(tree.find("board:corrupt:corrupt-1").is_some());
        let removed = handle(&mut core, "board:corrupt:corrupt-1:remove", Value::Click);
        assert!(removed.contains(&Effect::View));
        assert!(library::corrupt_boards(&core).is_empty());

        // Duplicate board menu action works on Home.
        assert!(tree.find(&format!("board:{first}:duplicate")).is_some());
        let dup = handle(&mut core, &format!("board:{first}:duplicate"), Value::Click);
        assert!(dup.contains(&Effect::View));
        assert_eq!(library::list(&core).len(), 3);
    }

    #[test]
    fn home_file_drop_creates_board_for_media_and_rejects_unsupported() {
        let (mut core, _, _) = setup();
        assert!(core.board().is_none());

        // Dragging over Home shows the drop hint via Panel::Empty.
        let fx = core.set_dragging_files(true, Some(("ref.png".into(), 1)));
        assert!(fx.contains(&Effect::View));
        assert!(core.panel(Panel::Empty).and_then(|n| n.find("empty:drop-hint").cloned()).is_some());

        // Dropping an unsupported file on Home refuses with an error and creates no board.
        let fx = core.dispatch(
            crate::Event::File { purpose: "drop".into(), name: "notes.txt".into(), bytes: b"hello".to_vec() },
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(fx.contains(&Effect::View));
        assert!(!core.dragging_files());
        assert!(core.board().is_none());
        assert!(library::list(&core).is_empty());

        // Dropping media on Home creates and opens a new board; a second dropped image joins it.
        let png = {
            let img = image::RgbaImage::from_pixel(12, 10, image::Rgba([200, 150, 80, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let fx = core.dispatch(
            crate::Event::File { purpose: "drop".into(), name: "first.png".into(), bytes: png.clone() },
            &Default::default(),
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(fx.contains(&Effect::BoardChanged));
        let created_id = core.board_id().unwrap().to_owned();
        assert_eq!(core.board().unwrap().items().len(), 1);

        let fx = core.dispatch(
            crate::Event::File { purpose: "drop".into(), name: "second.png".into(), bytes: png },
            &Default::default(),
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert_eq!(core.board_id(), Some(created_id.as_str()));
        assert_eq!(core.board().unwrap().items().len(), 2);
    }

    #[test]
    fn home_splits_recent_and_all_boards_without_duplicates() {
        let (mut core, _, now) = setup();
        let mut ids = Vec::new();
        for idx in 1..=8 {
            now.set(now.get() + 1_000);
            successful(library::create(&mut core, &format!("Board {idx}"), ""));
            ids.push(core.board_id().unwrap().to_owned());
        }
        successful(library::toggle_pin(&mut core, &ids[7]));
        core.board = None;
        core.board_id = None;

        let tree = build(&core).unwrap();
        assert!(tree.find("library:utility").unwrap().find("library:recent").is_none());
        let ids_in = |gid: &str| -> Vec<String> {
            tree.find(gid).unwrap().children.iter().map(|c| c.id.clone()).collect()
        };
        let pinned = ids_in("library:pinned:grid");
        let recent = ids_in("library:recent:grid");
        let all = ids_in("library:all:grid");
        assert_eq!(pinned, vec![format!("board:{}", ids[7])]);
        assert_eq!(recent.len(), 5);
        assert_eq!(recent[0], format!("board:{}", ids[6]));
        assert!(tree.find("library:clear-recent").is_some());
        let mut seen: Vec<_> = pinned.iter().chain(&recent).chain(&all).cloned().collect();
        let total = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), total, "no board in two groups");
        assert_eq!(total, 8);

        // A search is one flat list: no Recent or Pinned split.
        handle(&mut core, "library:search", Value::Text("Board".into()));
        let flat = build(&core).unwrap();
        assert!(flat.find("library:recent").is_none() && flat.find("library:pinned").is_none());
        assert_eq!(flat.find("library:all:grid").unwrap().children.len(), 8);
    }

    #[test]
    fn home_all_boards_toggles_show_all_and_more_menu_does_not_open_board() {
        let (mut core, _, now) = setup();
        let mut ids = Vec::new();
        for idx in 1..=7 {
            now.set(now.get() + 1_000);
            successful(library::create(&mut core, &format!("Board {idx}"), ""));
            ids.push(core.board_id().unwrap().to_owned());
        }
        successful(library::clear_recent(&mut core));
        core.board = None;
        core.board_id = None;

        // Default collapsed row shows 4 of 7 with a toggle button.
        let collapsed = build(&core).unwrap();
        assert_eq!(collapsed.find("library:all:grid").unwrap().children.len(), 4);
        assert!(matches!(
            &collapsed.find("library:all:toggle").unwrap().widget,
            Widget::ActionButton { label, .. } if label == "Showing 4 of 7"
        ));

        // Clicking the toggle expands All boards to all 7 cards and offers "Show fewer".
        let fx = handle(&mut core, "library:all:toggle", Value::Click);
        assert!(fx.contains(&Effect::View));
        let expanded = build(&core).unwrap();
        assert_eq!(expanded.find("library:all:grid").unwrap().children.len(), 7);
        assert!(matches!(
            &expanded.find("library:all:toggle").unwrap().widget,
            Widget::ActionButton { label, .. } if label == "Show fewer"
        ));

        // Clicking again collapses back to 4; searching still shows all matching boards.
        handle(&mut core, "library:all:toggle", Value::Click);
        assert_eq!(build(&core).unwrap().find("library:all:grid").unwrap().children.len(), 4);
        handle(&mut core, "library:search", Value::Text("Board".into()));
        assert_eq!(build(&core).unwrap().find("library:all:grid").unwrap().children.len(), 7);

        // Clicking the card "..." menu trigger toggles only the popover without opening the board.
        let target = &ids[0];
        let more_fx = handle(&mut core, &format!("board:{target}:more:trigger"), Value::Click);
        assert!(more_fx.contains(&Effect::View));
        assert_eq!(core.popover.as_deref(), Some(format!("board:{target}:more").as_str()));
        assert!(core.board().is_none());

        // Home avatar popover opens account actions and signs out cleanly.
        core.auth.user = Some(crate::auth::User {
            name: "Wayne Tran".into(), email: "wayne@example.com".into(), ..Default::default()
        });
        handle(&mut core, "library:avatar", Value::Click);
        assert_eq!(core.popover.as_deref(), Some("library:account"));
        let out_fx = handle(&mut core, "library:account:sign-out", Value::Click);
        assert!(out_fx.contains(&Effect::Auth(crate::auth::Out::SignOut)));
        assert!(core.auth.user.is_none());
        assert!(core.popover.is_none());
    }

    #[test]
    fn kept_board_tile_carries_the_cloud_mark() {
        use crate::panels::share::tests::{internet, keep_owner, kept, KB};
        let mut core = keep_owner();
        assert!(keep_badge(&core, KB).is_none());
        kept(&mut core);
        assert!(matches!(
            keep_badge(&core, KB).unwrap().widget,
            Widget::Badge { tone: BadgeTone::Live, .. }
        ));
        internet(&mut core, false);
        assert!(matches!(
            keep_badge(&core, KB).unwrap().widget,
            Widget::Badge { tone: BadgeTone::Neutral, icon: Some(ref icon), .. } if icon == "lan-wifi.svg"
        ));
    }
}
