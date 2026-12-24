//! The home screen (`01-home`, `02-home-empty`), board library, and per-board menus.
use crate::access::{self, AskingEntry, Role, SharedEntry, SharedList};
use crate::action::Action;
use crate::devsync::{self, LocalState, OnlineWord, RemoteBoard, Why};
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::theme;
use crate::ui::{AvatarItem, BadgeTone, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, OpenDisposition, OpenSource, akey, library, settings};
use crate::panels::devices::{self, viewed};

/// App version label shown on the empty home footer and About dialog.
/// Version shown in the app: `MIREF_VERSION` from the release script, or the current beta label in local builds.
pub(crate) fn app_version() -> String {
    crate::update::version_label(option_env!("MIREF_VERSION").unwrap_or("0.2.0 Beta 3"))
}/// Tooltip shown on the Home top-bar account avatar trigger.
pub const ACCOUNT_TOOLTIP: &str = tr_key("Account");
/// Tooltip shown on the collapsed "Show all" control in All boards.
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

/// Show the owner's actual online status, with a quiet cloud for an up-to-date copy.
fn keep_badge(core: &Core, board: &str) -> Option<Node> {
    if !devsync::enabled(core) && !crate::keep::is_kept(core, board) {
        return None;
    }
    let word = devsync::online_word(core, board)?;
    let label = match word {
        OnlineWord::Off => tr("Online saving off").into_owned(),
        _ => devices::online_word_label(word),
    };
    let id = format!("board:{board}:keep");
    if word == OnlineWord::Saved {
        return Some(Node::leaf(id, Widget::IconButton {
            // The shell draws the quiet cloud on the board card.
            icon: String::new(),
            tooltip: label,
            selected: false,
            disabled: false,
        }));
    }
    let tone = match word {
        OnlineWord::Saving => BadgeTone::Live,
        OnlineWord::Offline => BadgeTone::Warn,
        _ => BadgeTone::Neutral,
    };
    Some(Node::leaf(id, Widget::Badge { label, tone, icon: None, dot: true }))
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

/// Escape in the name field of a card: the board keeps its name.
pub(crate) fn handle_key(core: &mut Core, id: &str, chord: &crate::keys::Chord) -> Vec<Effect> {
    let field = core.library.renaming.as_ref().is_some_and(|board| *id == format!("board:{board}:name"));
    if !field || !crate::keys::is_cancel_chord(chord) { return Vec::new(); }
    core.library.renaming = None;
    vec![Effect::FocusUi(None), Effect::View]
}

/// If `id` is a per-board library menu mutation (`rename`, `delete`, `clean-media`), return the
/// validated board ID so a multi-tab desktop host can route it to the live owning tab.
pub fn board_mutation_target(id: &str) -> Option<&str> {
    cut!();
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
        Widget::Popover { trigger: Box::new(avatar_trigger), open: account_open, width: None },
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

/// Who a shared board's card is shared with or from.
fn share_line(core: &Core, shared: &SharedList, board: &str) -> Option<String> {
    if let Some(entry) = shared.with_me.iter().find(|e| e.board == board) {
        if crate::keep::deleted_by_owner(core, board) {
            return Some(trf("Deleted by {name}", &[("name", &entry.owner)]));
        }
        return Some(trf("From {name}", &[("name", &entry.owner)]));
    }
    let entry = shared.by_me.iter().find(|e| e.board == board)?;
    if entry.people.len() > 1 {
        if let Some(name) = access::offered_to(core, board) {
            return Some(trf("Waiting for {name} to take it", &[("name", &name)]));
        }
        Some(trf("{count} people", &[("count", &entry.people.len().to_string())]))
    } else {
        entry.link.then(|| tr("Shared by link").into_owned())
    }
}

fn card(core: &Core, shared: &SharedList, board: &library::Summary, pinned: bool, now: u64) -> Node {
    let id = format!("board:{}", board.id);
    let mine = !shared.with_me.iter().any(|e| e.board == board.id);
    let more = format!("{id}:more");
    let open = core.popover.as_deref() == Some(&more);
    let items = share_line(core, shared, &board.id).unwrap_or_else(|| item_count_text(board.item_count));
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
    let divider = |n: usize| Node::leaf(format!("{id}:divider:{n}"), Widget::Divider);
    menu.extend([
        divider(1),
        button(&format!("{id}:rename"), &tr("Rename"), false, false),
        button(&format!("{id}:pin"), &pin_label, false, false),
        button(&format!("{id}:duplicate"), &tr("Duplicate board"), false, false),
    ]);
    let mut online = Vec::new();
    if shared.by_me.iter().any(|e| e.board == board.id) {
        online.push(button(&format!("library:shared:share:{}", board.id), &tr("Share…"), false, false));
    }
    let reason = board_status_reason(core, &board.id);
    let action = match reason {
        Some(Why::Gone) => Some(("save-again", tr("Save online again"))),
        Some(Why::OtherAccount) => Some(("claim", tr("Save to this account"))),
        Some(Why::SignIn) => Some(("sign-in", tr("Sign in again"))),
        Some(Why::NeedsKey) => Some(("add-device", tr("Add this device"))),
        _ => None,
    };
    if let Some((key, label)) = action {
        online.push(button(&format!("{id}:{key}"), &label, false, false));
    }
    let mut subtitle = subtitle;
    if let Some(why) = reason {
        if !subtitle.is_empty() { subtitle.push_str(" · "); }
        subtitle.push_str(&why_text(core, &why));
    } else if devsync::online_word(core, &board.id) == Some(OnlineWord::Offline) {
        if !subtitle.is_empty() { subtitle.push_str(" · "); }
        subtitle.push_str(&tr("Changes will save when you're back online."));
    }
    if devsync::enabled(core) && devsync::is_mine(core, &board.id) {
        let mut row = button(&format!("{id}:online"), &tr("Save online"), false, false);
        if let Widget::Button { selected, .. } = &mut row.widget {
            *selected = devsync::saving_online(core, &board.id);
        }
        online.push(row);
    }
    if !online.is_empty() {
        menu.push(divider(2));
        menu.extend(online);
    }
    menu.push(divider(3));
    if core.caps.folder_picker {
        menu.push(button(&format!("{id}:reveal"), &reveal_label(core.platform()), false, false));
    }
    menu.extend([
        button(&format!("{id}:export"), &tr("Export as PureRef…"), false, false),
        button(&format!("{id}:clean-media"), &tr("Clean up unused media"), false, false),
        divider(4),
        button(&format!("{id}:delete"), &if mine { tr("Delete") } else { tr("Remove from this device") }, false, true),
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
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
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
    card_children.extend(keep_badge(core, &board.id));
    card_children.push(popover);
    if core.library.renaming.as_deref() == Some(board.id.as_str()) {
        // Edited where it stands, in place of the title.
        card_children.push(Node::leaf(format!("{id}:name"), Widget::Field {
            label: String::new(),
            value: board.title.clone(),
            placeholder: tr("Board name").into_owned(),
            max_len: 200,
            error: String::new(),
            disabled: false,
        }));
    }
    let requests = shared.asking.iter().filter(|a| a.board == board.id).count();
    if requests > 0 {
        card_children.push(Node::leaf(
            format!("{id}:requests"),
            Widget::Badge { label: requests.to_string(), tone: BadgeTone::Live, icon: None, dot: false },
        ));
    }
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

/// Why `board` is only here, in the user's words.
fn why_text(core: &Core, why: &Why) -> String {
    match why {
        Why::Limit => {
            let limit = devsync::counts(core).map(|c| c.limit).filter(|limit| *limit > 0).unwrap_or(20);
            trf("{limit} boards online", &[("limit", &limit.to_string())])
        }
        Why::TooBig => tr("Board too large").into_owned(),
        Why::Cooldown => tr("Try again later").into_owned(),
        Why::InternetOff => tr("Only on this device").into_owned(),
        Why::Stopped => tr("Online saving off").into_owned(),
        Why::Gone => tr("Online copy removed").into_owned(),
        Why::OtherAccount => tr("Another account").into_owned(),
        Why::SignIn => tr("Sign in again").into_owned(),
        Why::NeedsKey => tr("Add this device").into_owned(),
        Why::NotMine => tr("Another account").into_owned(),
        Why::Problem(_) => tr("Not saved online").into_owned(),
    }
}

fn account_action(why: &Why) -> Option<Node> {
    let (id, label) = match why {
        Why::SignIn => ("library:devsync:sign-in", tr("Sign in again")),
        Why::NeedsKey => ("library:devsync:add", tr("Add this device")),
        _ => return None,
    };
    Some(action_btn(id, label, None, ButtonKind::Surface, false))
}

fn board_status_reason(core: &Core, board: &str) -> Option<Why> {
    if !devsync::enabled(core) && akey::state(core) == crate::akey::KeyState::Off {
        return None;
    }
    if !devsync::is_mine(core, board) {
        return match devsync::local_state(core, board) {
            LocalState::OnlyHere(why @ (Why::OtherAccount | Why::SignIn)) => Some(why),
            _ => None,
        };
    }
    match (devsync::online_word(core, board), devsync::online_standing(core, board)) {
        (Some(OnlineWord::OnlyHere), LocalState::OnlyHere(why)) => Some(why),
        _ => None,
    }
}

/// Boards of the account that are not on this device, as cards with no thumbnail.
fn hex16(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex16(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 16];
    for (idx, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(idx * 2..idx * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn remote_card(core: &Core, board: &RemoteBoard) -> Node {
    let id = format!("remote:{}", hex16(&board.keep));
    let opening = devsync::opening(core) == Some(board.keep);
    let state = if opening { tr("Getting board…") } else { tr("On another device") };
    Node::leaf(
        id,
        Widget::ThumbnailCard {
            title: board.title.clone(),
            subtitle: state.into_owned(),
            badge: None,
            badge_live: false,
            preview_color: board.color.clone().or_else(|| board.swatches.first().cloned()),
            pinned: false,
            selected: false,
        },
    )
}

/// The account's boards that are only online, under the local ones.
fn remote_group(core: &Core) -> Option<Node> {
    let boards = devsync::remote_boards(core);
    if boards.is_empty() {
        return None;
    }
    Some(Node::with(
        "library:remote",
        Widget::Group { title: tr("On another device").into_owned() },
        vec![Node::with(
            "library:remote:grid",
            Widget::Grid { min_width: theme::SWATCH_GRID_W, max_rows: None },
            boards.iter().map(|board| remote_card(core, board)).collect(),
        )],
    ))
}

/// Lines about the account's boards that belong above the grid, not on every card.
fn account_lines(core: &Core, no_boards: bool) -> Vec<Node> {
    let mut lines: Vec<Node> = claim_question(core).into_iter().collect();
    if no_boards { lines.extend(add_device_line(core)); }
    if akey::recovery_code(core).is_some() && !akey::code_saved(core) {
        lines.push(Node::with(
            "library:recovery-line",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    "library:recovery-line:text",
                    Widget::Text { text: tr("Save your recovery code").into_owned(), tone: Tone::Normal },
                ),
                action_btn("library:recovery-line:show", tr("Show"), None, ButtonKind::Surface, false),
            ],
        ));
    }
    let unreadable = devsync::unreadable(core);
    if unreadable > 0 {
        let text = if unreadable == 1 {
            tr("1 board unavailable").into_owned()
        } else {
            trf("{count} boards unavailable", &[("count", &unreadable.to_string())])
        };
        lines.push(Node::leaf("library:devsync:unreadable", Widget::Text { text, tone: Tone::Muted }));
    }
    // Those still in the trash come back from there.
    let in_trash = crate::trash::list(core).iter().filter(|e| e.hidden.is_some()).count();
    let hidden = devsync::hidden(core).saturating_sub(in_trash);
    if hidden > 0 {
        lines.push(Node::with(
            "library:hidden-line",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    "library:hidden-line:text",
                    Widget::Text {
                        text: trf("{count} removed", &[("count", &hidden.to_string())]),
                        tone: Tone::Muted,
                    },
                ),
                action_btn("library:hidden-line:show", tr("Show"), None, ButtonKind::Surface, false),
            ],
        ));
    }
    lines
}

/// A device without the account key and without boards of its own still says why the list is empty.
fn add_device_line(core: &Core) -> Option<Node> {
    use crate::akey::{KeyProblem, KeyState};
    if akey::state(core) == KeyState::Problem(KeyProblem::SignIn) {
        let text = tr("Sign in again").into_owned();
        let text = Node::leaf("library:devsync:reason", Widget::Text { text, tone: Tone::Muted });
        let row = std::iter::once(text).chain(account_action(&Why::SignIn)).collect();
        return Some(Node::with("library:devsync:line", Widget::Row { gap: theme::SPACE_8 }, row));
    }
    if !matches!(akey::state(core), KeyState::Asking { .. } | KeyState::Problem(KeyProblem::Expired | KeyProblem::Refused | KeyProblem::TooMany)) {
        return None;
    }
    let text = Node::leaf("library:devsync:reason", Widget::Text { text: why_text(core, &Why::NeedsKey), tone: Tone::Muted });
    let row = std::iter::once(text).chain(account_action(&Why::NeedsKey)).collect();
    Some(Node::with("library:devsync:line", Widget::Row { gap: theme::SPACE_8 }, row))
}

/// A second Google account on this computer: asked once, never a blocking question.
fn claim_question(core: &Core) -> Option<Node> {
    let claim = devsync::claim_question(core)?;
    let email = core.auth.user.as_ref().map(|user| user.email.clone()).unwrap_or_default();
    Some(Node::with(
        "library:claim",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "library:claim:text",
                Widget::Text {
                    text: trf(
                        "The boards on this computer belong to {first}. Save the boards that are not online yet to {email} too?",
                        &[("first", claim.first_email.trim()), ("email", email.trim())],
                    ),
                    tone: Tone::Normal,
                },
            ),
            Node::with(
                "library:claim:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    action_btn("library:claim:keep", tr("Keep them on this computer"), None, ButtonKind::Surface, false),
                    action_btn("library:claim:save", tr("Save to this account"), None, ButtonKind::Gold, false),
                ],
            ),
        ],
    ))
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
                Widget::Grid { min_width: theme::POPOVER_MENU_W, max_rows: None },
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

fn tab_switch(core: &Core, requests: usize) -> Node {
    let shared = if requests > 0 {
        format!("{} {requests}", tr("Shared"))
    } else {
        tr("Shared").into_owned()
    };
    let option = |value: &str, label: String| Choice { value: value.into(), label, icon: None };
    Node::leaf(
        "library:tab",
        Widget::Segmented {
            label: tr("Your boards").into_owned(),
            options: vec![option("all", tr("All").into_owned()), option("shared", shared)],
            value: if core.access.list_shared { "shared" } else { "all" }.into(),
            show_label: false,
        },
    )
}

/// "Asked today, 14:05", or the date once a day has passed, in this device's local time.
fn asked_text(core: &Core, asked: u64) -> String {
    const DAY_MS: u64 = 86_400_000;
    let offset = core.device.utc_offset_ms();
    let local = |at: u64| (at as i64).saturating_add(offset).max(0) as u64;
    let (asked, now) = (local(asked), local(core.device.now_ms()));
    if asked / DAY_MS >= now / DAY_MS {
        let time = format!("{:02}:{:02}", asked / 3_600_000 % 24, asked / 60_000 % 60);
        trf("Asked today, {time}", &[("time", &time)])
    } else {
        trf("Asked {date}", &[("date", &month_day(asked))])
    }
}

/// One line of the Shared list: picture, name over a short note, then what can be done.
fn shared_row(
    key: &str,
    board: Option<&library::Summary>,
    name: Node,
    note: String,
    actions: Vec<Node>,
) -> Node {
    board_row(format!("library:shared:row:{key}"), board, name, note, actions)
}

fn board_row(id: String, board: Option<&library::Summary>, name: Node, note: String, actions: Vec<Node>) -> Node {
    let mut children = Vec::with_capacity(3);
    if let Some(board) = board {
        children.push(Node::leaf(
            format!("{id}:thumb"),
            Widget::Custom {
                kind: "board-thumbnail".into(),
                data: serde_json::json!({
                    "boardId": board.id,
                    "blobs": board.preview.blobs,
                    "swatches": board.preview.swatches,
                    "tiles": board.preview.tiles,
                    "pinned": false,
                })
                .to_string(),
            },
        ));
    }
    children.push(Node::with(
        format!("{id}:copy"),
        Widget::Stack { gap: theme::SPACE_2 },
        vec![name, Node::leaf(format!("{id}:note"), Widget::Text { text: note, tone: Tone::Muted })],
    ));
    children.push(Node::with(format!("{id}:actions"), Widget::Row { gap: theme::SPACE_8 }, actions));
    Node::with(id, Widget::Row { gap: theme::SPACE_12 }, children)
}

/// The trash: what was deleted, how long it stays, and the way back.
fn trash_page(core: &Core) -> Vec<Node> {
    let entries = crate::trash::list(core);
    let now = core.device.now_ms();
    let lead = vec![
        Node::leaf("library:trash:back", Widget::IconButton {
            icon: "chevron-left.svg".into(), tooltip: tr("Your boards").into_owned(), selected: false, disabled: false,
        }),
        Node::leaf("library:trash:title", Widget::Text { text: tr("Trash").into_owned(), tone: Tone::Normal }),
    ];
    let mut head = vec![Node::with("library:trash:lead", Widget::Row { gap: theme::SPACE_10 }, lead)];
    if !entries.is_empty() {
        head.push(action_btn("library:trash:empty", tr("Empty trash"), None, ButtonKind::Ghost, false));
    }
    let mut page = vec![Node::with("library:trash:header", Widget::Row { gap: theme::SPACE_12 }, head)];
    if entries.is_empty() {
        page.push(Node::with("library:trash:none", Widget::Stack { gap: theme::SPACE_6 }, vec![
            Node::leaf("library:trash:none:title", Widget::Text { text: tr("Trash is empty").into_owned(), tone: Tone::Normal }),
            Node::leaf("library:trash:none:help", Widget::Text {
                text: tr("Deleted boards stay here for 30 days.").into_owned(), tone: Tone::Muted,
            }),
        ]));
        return page;
    }
    page.extend(entries.iter().map(|entry| {
        let days = entry.days_left(now);
        let left = if days == 1 { tr("Kept for 1 more day").into_owned() }
            else { trf("Kept for {count} more days", &[("count", &days.to_string())]) };
        let title = trash_title(entry);
        let row = format!("library:trash:row:{}", entry.id);
        let summary = library::Summary { id: entry.id.clone(), preview: entry.preview.clone(), ..Default::default() };
        board_row(row.clone(), Some(&summary),
            Node::leaf(format!("{row}:name"), Widget::Text { text: title, tone: Tone::Normal }), left, vec![
                action_btn(format!("library:trash:forever:{}", entry.id), tr("Delete forever"), None, ButtonKind::Ghost, false),
                action_btn(format!("library:trash:restore:{}", entry.id), tr("Restore"), None, ButtonKind::Surface, false),
            ])
    }));
    page
}

pub(crate) fn trash_title(entry: &crate::trash::Entry) -> String {
    if entry.title.trim().is_empty() { tr("Untitled board").into_owned() } else { entry.title.clone() }
}

fn trash_action(core: &mut Core, rest: &str) -> Vec<Effect> {
    match rest.split_once(':').unwrap_or((rest, "")) {
        ("open", "") => core.library.show_trash = true,
        ("back", "") => core.library.show_trash = false,
        ("empty", "") => return devices::ask_forever(core, ""),
        ("forever", id) => return devices::ask_forever(core, id),
        ("restore", id) => match crate::trash::restore(core, id) {
            Ok(_) => {
                super::toasts::push_notice(core, tr("Board restored"), "");
                if crate::trash::list(core).is_empty() { core.library.show_trash = false; }
            }
            Err(error) => {
                super::toasts::push_error(core, tr("Couldn't restore the board"), error.to_string());
            }
        },
        _ => return Vec::new(),
    }
    vec![Effect::View]
}

fn row_name(key: &str, text: String) -> Node {
    Node::leaf(format!("library:shared:row:{key}:name"), Widget::Text { text, tone: Tone::Normal })
}

fn asking_row(core: &Core, ask: &AskingEntry, title: &str, board: Option<&library::Summary>) -> Node {
    let key = format!("ask:{}:{}", ask.board, ask.node);
    let who = if ask.name.trim().is_empty() { tr("Guest").into_owned() } else { ask.name.clone() };
    let args = [("name", who.as_str()), ("board", title)];
    let line = if ask.upgrade {
        trf("{name} wants to edit {board}", &args)
    } else {
        trf("{name} wants to join {board}", &args)
    };
    let from = if ask.guest || ask.email.is_empty() { tr("Joined with a link").into_owned() } else { ask.email.clone() };
    let note = format!("{from}, {}", crate::panels::share::role_label(ask.role));
    let at = format!("{}:{}", ask.board, ask.node);
    shared_row(&key, board, row_name(&key, line), note, vec![
        action_btn(format!("library:shared:decline:{at}"), tr("Decline"), None, ButtonKind::Surface, core.auth.busy),
        action_btn(format!("library:shared:let-in:{at}"), tr("Let in"), None, ButtonKind::Gold, core.auth.busy),
    ])
}

pub(crate) fn people_stack(core: &Core, id: String, entry: &SharedEntry) -> Node {
    let me = core.auth.user.as_ref().map(|u| u.email.as_str()).unwrap_or_default();
    let members = entry
        .people
        .iter()
        .filter(|(_, email)| email.is_empty() || !email.eq_ignore_ascii_case(me))
        .take(3)
        .enumerate()
        .map(|(index, (name, email))| AvatarItem {
            id: String::new(),
            initials: access::initials(name, email),
            peer_index: ((index + 1) % theme::PEER_COLORS.len()) as u8,
            name: access::display_name(name, email),
            online: None,
            active: false,
            image: None,
        })
        .collect();
    Node::leaf(id, Widget::AvatarStack { members })
}

/// A shared board like any other card. One that is not on this device yet has no picture and opens from its link.
fn shared_card(core: &Core, shared: &SharedList, entry: &SharedEntry, board: Option<&library::Summary>, title: String) -> Node {
    if let Some(board) = board {
        let pinned = library::recents(core).iter().any(|r| r.id == board.id && r.pinned);
        return card(core, shared, board, pinned, core.device.now_ms());
    }
    let subtitle = share_line(core, shared, &entry.board).unwrap_or_default();
    plain_card(format!("library:shared:open:{}", entry.board), title, subtitle, Vec::new())
}

fn plain_card(id: String, title: String, subtitle: String, children: Vec<Node>) -> Node {
    Node::with(id, Widget::ThumbnailCard {
        title, subtitle, badge: None, badge_live: false, preview_color: None, pinned: false, selected: false,
    }, children)
}

/// The Shared tab: only the sections that have rows, filtered by the search field.
fn shared_sections(core: &Core, shared: &SharedList, boards: &[library::Summary]) -> Vec<Node> {
    let query = core.library.search.trim().to_lowercase();
    let found = |texts: &[&str]| query.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(&query));
    let summary = |id: &str| boards.iter().find(|b| b.id == id);
    let title = |id: &str| {
        summary(id)
            .map(|b| b.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| tr("Shared board").into_owned())
    };
    let asking: Vec<Node> = shared
        .asking
        .iter()
        .filter(|a| found(&[&title(&a.board), &a.name, &a.email]))
        .map(|a| asking_row(core, a, &title(&a.board), summary(&a.board)))
        .collect();
    let waiting: Vec<Node> = shared
        .waiting
        .iter()
        .filter(|w| found(&[&title(&w.board)]))
        .map(|w| {
            if !core.access.web_list {
                let id = format!("library:shared:continue:{}", w.board);
                let more = format!("{id}:more");
                let open = core.popover.as_deref() == Some(&more);
                let trigger = Node::leaf(format!("{more}:trigger"), Widget::IconButton {
                    icon: "more.svg".into(), tooltip: tr("More actions").into_owned(), selected: open, disabled: false,
                });
                let menu = vec![button(&format!("library:shared:cancel:{}", w.board), &tr("Cancel request"), false, true)];
                let more = Node::with(&more, Widget::Popover { trigger: Box::new(trigger), open, width: None },
                    vec![Node::with(format!("{id}:menu"), Widget::Menu, menu)]);
                return plain_card(id, title(&w.board), asked_text(core, w.asked_ms), vec![more]);
            }
            let key = format!("waiting:{}", w.board);
            // The name is the way back into the join: a press continues it.
            let name = action_btn(
                format!("library:shared:continue:{}", w.board),
                title(&w.board),
                None,
                ButtonKind::Ghost,
                false,
            );
            let cancel = action_btn(
                format!("library:shared:cancel:{}", w.board),
                tr("Cancel request"),
                None,
                ButtonKind::Surface,
                false,
            );
            shared_row(&key, summary(&w.board), name, asked_text(core, w.asked_ms), vec![cancel])
        })
        .collect();
    let by_me: Vec<Node> = shared.by_me.iter().filter(|e| found(&[&title(&e.board)]))
        .map(|e| shared_card(core, shared, e, summary(&e.board), title(&e.board))).collect();
    let with_me: Vec<Node> = shared.with_me.iter().filter(|e| found(&[&title(&e.board), &e.owner])).map(|e| {
        if !core.access.web_list { return shared_card(core, shared, e, summary(&e.board), title(&e.board)); }
        let key = format!("with-me:{}", e.board);
        let args = [("name", e.owner.as_str())];
        let note = if crate::keep::deleted_by_owner(core, &e.board) {
            trf("Deleted by {name}", &args)
        } else if e.role.edits_board() {
            trf("From {name}, you can edit", &args)
        } else if e.role == Role::Commenter {
            trf("From {name}, you can comment", &args)
        } else {
            trf("From {name}, view only", &args)
        };
        let open = action_btn(format!("library:shared:open:{}", e.board), tr("Open"), None, ButtonKind::Surface, false);
        shared_row(&key, None, row_name(&key, title(&e.board)), note, vec![open])
    }).collect();
    let sections: Vec<Node> = [
        ("library:shared:asking", tr("Asking to join"), asking),
        ("library:shared:waiting", tr("Waiting for approval"), waiting),
        ("library:shared:by-me", tr("Shared by you"), by_me),
        ("library:shared:with-me", tr("Shared with you"), with_me),
    ]
    .into_iter()
    .filter(|(_, _, rows)| !rows.is_empty())
    .map(|(id, label, rows)| {
        // Boards look the same as under All; people asking are lines.
        let cards = rows.iter().all(|r| matches!(r.widget, Widget::ThumbnailCard { .. }));
        let rows = if cards {
            vec![Node::with(format!("{id}:grid"), Widget::Grid { min_width: theme::SWATCH_GRID_W, max_rows: None }, rows)]
        } else { rows };
        Node::with(id, Widget::Group { title: label.into_owned() }, rows)
    })
    .collect();
    if !sections.is_empty() {
        return sections;
    }
    let (head, help) = if shared.is_empty() {
        (tr("No shared boards yet"), Some(tr("Open a board and choose Share.")))
    } else {
        (tr("No matching boards"), None)
    };
    let mut lines = vec![Node::leaf(
        "library:shared:empty:title",
        Widget::Text { text: head.into_owned(), tone: Tone::Normal },
    )];
    lines.extend(help.map(|text| {
        Node::leaf("library:shared:empty:help", Widget::Text { text: text.into_owned(), tone: Tone::Muted })
    }));
    vec![Node::with("library:shared:empty", Widget::Stack { gap: theme::SPACE_6 }, lines)]
}

/// The Shared list of a browser: what others share with it, without pictures (they are on the board itself).
pub(crate) fn web_shared_sections(core: &Core) -> Vec<Node> {
    cut!();
    let shared = access::shared_list(core);
    let shared = SharedList { waiting: shared.waiting, with_me: shared.with_me, ..Default::default() };
    if shared.is_empty() {
        return vec![Node::leaf("library:shared:empty:title", Widget::Text { text: tr("No shared boards yet").into_owned(), tone: Tone::Muted })];
    }
    let mut sections = shared_sections(core, &shared, &library::list(core));
    for row in sections.iter_mut().flat_map(|section| &mut section.children) {
        row.children.retain(|child| !child.id.ends_with(":thumb"));
    }
    sections
}

/// The link that opens `board` of the web list in its own browser tab, without the "app or browser" question.
fn web_board_url(link: &str) -> String {
    link.replacen('#', "?web#", 1)
}

/// The buttons of the Shared list (`library:shared:<verb>:<board>[:<device>]`).
pub(crate) fn shared_action(core: &mut Core, rest: &str) -> Vec<Effect> {
    let Some((verb, target)) = rest.split_once(':') else { return Vec::new() };
    let (board, node) = target.split_once(':').unwrap_or((target, ""));
    if !library::valid_id(board) {
        return Vec::new();
    }
    if let ("continue", "more" | "more:trigger") = (verb, node) {
        let id = format!("library:shared:continue:{board}:more");
        core.popover = if core.popover.as_ref() == Some(&id) { None } else { Some(id) };
        return vec![Effect::View];
    }
    core.popover = None;
    // Only what this person's list shows can be answered.
    let shared = access::shared_list(core);
    match verb {
        "let-in" | "decline" => {
            if !shared.asking.iter().any(|a| a.board == board && a.node == node) {
                return vec![Effect::View];
            }
            let role = shared.asking.iter().find(|a| a.board == board && a.node == node).map(|a| a.role);
            let result = access::answer_request(core, board, node, role.filter(|_| verb == "let-in"));
            match result {
                Ok(effects) => {
                    // The answer travels with the board: nobody hears it while the board is closed everywhere.
                    if verb == "let-in" && core.board_id.as_deref() != Some(board) && !crate::hub::open_elsewhere(core, board) {
                        let name = shared.asking.iter().find(|a| a.board == board && a.node == node)
                            .map(|a| a.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| tr("Guest").into_owned());
                        let title = access::board_title(core, board);
                        super::toasts::push_notice(core,
                            trf("{name} can join once you open {board}.", &[("name", &name), ("board", &title)]), "");
                    }
                    viewed(effects)
                }
                Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
            }
        }
        "cancel" if shared.waiting.iter().any(|w| w.board == board) => access::cancel_join(core, board),
        "continue" => {
            if !core.access.pending.contains_key(board) && access::waits_in_a_tab(core, board) {
                super::toasts::push_notice(core, tr("Waiting for approval"), tr("The board opens once you are let in."));
                return vec![Effect::View];
            }
            if core.access.pending.contains_key(board) {
                core.access.share_board = Some(board.into());
                core.dialog = Some(Panel::Share);
                return vec![Effect::View];
            }
            match shared.waiting.into_iter().find(|w| w.board == board) {
                Some(w) if core.access.web_list => vec![Effect::OpenUrl(web_board_url(&w.link))],
                Some(w) => core.open_or_intent(OpenSource::Link(w.link), OpenDisposition::Default),
                None => Vec::new(),
            }
        }
        "share" if shared.by_me.iter().any(|e| e.board == board) => {
            if crate::hub::open_elsewhere(core, board) {
                // Its own tab knows who is there now.
                access::share_once_open(core, board);
                return core.open_or_intent(OpenSource::Board(board.into()), OpenDisposition::Default);
            }
            access::reread(core, board);
            access::load_requests(core, board);
            core.access.share_board = Some(board.into());
            core.popover = None;
            core.dialog = Some(Panel::Share);
            vec![Effect::View]
        }
        "open" => match shared.with_me.iter().find(|e| e.board == board) {
            Some(entry) => {
                let link = access::join_link(core, board)
                    .unwrap_or_else(|| crate::sync::make_link(board, Some(&entry.owner_node)));
                if core.access.web_list { return vec![Effect::OpenUrl(web_board_url(&link))]; }
                core.open_or_intent(OpenSource::Link(link), OpenDisposition::Default)
            }
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn sorted_boards(core: &Core) -> Vec<library::Summary> {
    // The library is ordered by modification time; opening a board only changes Recent.
    library::list(core)
}

/// Build the library full window (`01-home` / `02-home-empty`) or the Boards dialog.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.board.is_some() && core.dialog != Some(Panel::Library) {
        return None;
    }
    let recent = library::recents(core);
    let boards = sorted_boards(core);
    let corrupt = library::corrupt_boards(core);
    let is_pinned = |id: &str| recent.iter().any(|r| r.id == id && r.pinned);
    let account = account_lines(core, boards.is_empty());
    let shared = access::shared_list(core);
    let shared_tab = core.access.list_shared;
    if core.board.is_none()
        && shared.is_empty()
        && !shared_tab
        && boards.is_empty()
        && corrupt.is_empty()
        && account.is_empty()
        && devsync::remote_boards(core).is_empty()
        && crate::trash::list(core).is_empty()
        && !core.library.show_trash
    {
        return Some(empty_home(core));
    }
    let page = |children| {
        let widget = if core.board.is_some() {
            Widget::Dialog { title: tr("Your boards").into_owned() }
        } else {
            Widget::Stack { gap: theme::SPACE_16 }
        };
        Some(Node::with("library", widget, children))
    };
    let deleted = !crate::trash::list(core).is_empty();
    if core.library.show_trash {
        let mut children = Vec::new();
        if core.board.is_none() && shows_window_titlebar(core) { children.push(top_bar(core, false)); }
        children.extend(trash_page(core));
        return page(children);
    }
    let now = core.device.now_ms();
    let mut actions = vec![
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
    ];
    if deleted {
        actions.insert(0, Node::leaf("library:trash:open", Widget::IconButton {
            icon: "trash.svg".into(), tooltip: tr("Trash").into_owned(), selected: false, disabled: false,
        }));
    }
    let actions = Node::with("library:actions", Widget::Row { gap: theme::SPACE_8 }, actions);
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
                tab_switch(core, shared.asking.len()),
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
                tab_switch(core, shared.asking.len()),
                Node::leaf(
                    "library:count",
                    Widget::Text { text: board_count_text(boards.len()), tone: Tone::Muted },
                ),
                actions,
            ],
        ));
    }
    if shared_tab {
        children.extend(shared_sections(core, &shared, &boards));
        return page(children);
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
    children.extend(account);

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
        let pinned_cards = pinned_boards.iter().map(|b| card(core, &shared, b, true, now)).collect();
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
                    Widget::Grid { min_width: theme::THUMB_H * 2.0, max_rows: None },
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
            Widget::Grid { min_width: theme::SWATCH_GRID_W, max_rows: None },
            recent_boards.iter().map(|b| card(core, &shared, b, is_pinned(&b.id), now)).collect(),
        ));
        children.push(Node::with(
            "library:recent",
            Widget::Group { title: tr("Recent").into_owned() },
            items,
        ));
    }

    children.extend(remote_group(core));

    let all_boards: Vec<_> = boards
        .iter()
        .filter(|b| !in_top(&b.id) && matches_query(b))
        .collect();
    if !all_boards.is_empty() {
        let browsing = query.is_empty();
        let all_cards = all_boards
            .iter()
            .map(|b| card(core, &shared, b, is_pinned(&b.id), now))
            .collect();
        let mut group = Vec::new();
        if browsing && all_boards.len() > 1 {
            let label = if core.library.show_all_boards {
                tr("Show fewer").into_owned()
            } else {
                let total = all_boards.len().to_string();
                trf("Show all ({total})", &[("total", &total)])
            };
            group.push(action_btn("library:all:toggle", label, None, ButtonKind::Ghost, false));
        }
        group.push(Node::with(
            "library:all:grid",
            Widget::Grid {
                min_width: theme::SWATCH_GRID_W,
                max_rows: (browsing && !core.library.show_all_boards).then_some(1),
            },
            all_cards,
        ));
        children.push(Node::with(
            "library:all",
            Widget::Group { title: tr("All boards").into_owned() },
            group,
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
                Widget::Grid { min_width: theme::SWATCH_GRID_W, max_rows: None },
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
    cut!();
    if id == "library" && value == Value::Click {
        core.dialog = None;
        return vec![Effect::View];
    }
    if id.starts_with("devices:") {
        return devices::handle(core, id, value).unwrap_or_default();
    }
    if id == "library:recovery-line:show" && value == Value::Click {
        return devices::show_recovery(core);
    }
    if id == "library:devsync:add" && value == Value::Click {
        return viewed(devices::open_add(core));
    }
    if id == "library:devsync:sign-in" && value == Value::Click {
        return crate::auth::sign_in(core, None);
    }
    if matches!(id, "library:claim:keep" | "library:claim:save") && value == Value::Click {
        return viewed(devsync::answer_claim(core, id == "library:claim:save"));
    }
    if id == "library:hidden-line:show" && value == Value::Click {
        return viewed(devsync::show_hidden(core));
    }
    if let Some(rest) = id.strip_prefix("remote:")
        && value == Value::Click
    {
        return match unhex16(rest) {
            Some(keep) => viewed(devsync::open_remote(core, keep)),
            None => Vec::new(),
        };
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
    if id == "library:tab"
        && let Value::Text(tab) = &value
    {
        core.access.list_shared = tab == "shared";
        return vec![Effect::View];
    }
    if let Some(rest) = id.strip_prefix("library:trash:")
        && value == Value::Click
    {
        return trash_action(core, rest);
    }
    if let Some(rest) = id.strip_prefix("library:shared:")
        && value == Value::Click
    {
        return shared_action(core, rest);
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
        ("rename", Value::Click) => {
            core.popover = None;
            // Open in another tab or device: said before anything is typed.
            if let Err(error) = library::can_delete(core, board) {
                return vec![Effect::Error(error.to_string()), Effect::View];
            }
            core.library.renaming = Some(board.into());
            vec![Effect::FocusUi(Some(format!("board:{board}:name"))), Effect::View]
        }
        ("name", Value::Text(title)) => {
            // Leaving the field after Enter or Escape says it again.
            if core.library.renaming.as_deref() != Some(board) { return Vec::new(); }
            core.library.renaming = None;
            let same = library::list(core).iter().any(|b| b.id == board && b.title.trim() == title.trim());
            if same || title.trim().is_empty() { return vec![Effect::View]; }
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
        ("online", Value::Click) if devsync::enabled(core) && devsync::is_mine(core, board) => {
            devices::toggle_saving_online(core, board)
        }
        ("save-again", Value::Click) if board_status_reason(core, board) == Some(Why::Gone) => {
            core.popover = None;
            viewed(devsync::save_online_again(core, board))
        }
        ("claim", Value::Click) if board_status_reason(core, board) == Some(Why::OtherAccount) => {
            core.popover = None;
            viewed(devsync::answer_claim(core, true))
        }
        ("sign-in", Value::Click) if board_status_reason(core, board) == Some(Why::SignIn) => {
            core.popover = None;
            crate::auth::sign_in(core, None)
        }
        ("add-device", Value::Click) if board_status_reason(core, board) == Some(Why::NeedsKey) => {
            core.popover = None;
            devices::open_add(core)
        }
        ("delete", Value::Click) => {
            core.popover = None;
            devices::ask_delete(core, board)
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
        // The template contents are asserted once, in `tests/it/open_intents_drag.rs`.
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
        // Rename edits the name on the card; Escape and an empty name leave it.
        let field = format!("board:{first}:name");
        let rename = |core: &mut Core| {
            let fx = handle(core, &format!("board:{first}:rename"), Value::Click);
            assert!(fx.contains(&Effect::FocusUi(Some(field.clone()))) && core.popover.is_none());
            assert!(build(core).unwrap().find(&field).is_some());
        };
        rename(&mut core);
        assert!(!handle_key(&mut core, &field, &crate::keys::parse("escape").unwrap()).is_empty());
        assert!(build(&core).unwrap().find(&field).is_none());
        assert!(handle(&mut core, &field, Value::Text("Too late".into())).is_empty(), "leaving the field after Escape");
        rename(&mut core);
        handle(&mut core, &field, Value::Text("  ".into()));
        assert_eq!(library::list(&core).iter().find(|b| b.id == first).unwrap().title, "First");
        rename(&mut core);
        successful(handle(&mut core, &field, Value::Text("Renamed".into())));
        assert!(build(&core).unwrap().find(&field).is_none());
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
        successful(handle(&mut core, "devices:delete:plain", Value::Click));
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
        handle(&mut core, &format!("board:{beta}:rename"), Value::Click);
        let fx = handle(&mut core, &format!("board:{beta}:name"), Value::Text("Beta Renamed".into()));
        assert!(fx.contains(&Effect::View), "{fx:?}");
        assert_eq!(library::list(&core).iter().find(|b| b.id == beta).unwrap().title, "Beta Renamed");

        handle(&mut core, &format!("board:{beta}:delete"), Value::Click);
        let fx = handle(&mut core, "devices:delete:plain", Value::Click);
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

        let collapsed = build(&core).unwrap();
        let fx = handle(&mut core, "library:all:toggle", Value::Click);
        assert!(fx.contains(&Effect::View));
        let expanded = build(&core).unwrap();
        for (tree, expected_label, expected_rows) in [
            (&collapsed, "Show all (7)", Some(1)),
            (&expanded, "Show fewer", None),
        ] {
            let group = tree.find("library:all").unwrap();
            let [toggle, grid] = group.children.as_slice() else {
                panic!("expected the All boards toggle followed by its grid");
            };
            assert_eq!(toggle.id, "library:all:toggle");
            assert!(matches!(
                &toggle.widget,
                Widget::ActionButton { label, kind: ButtonKind::Ghost, .. } if label == expected_label
            ));
            assert_eq!(grid.id, "library:all:grid");
            assert!(matches!(grid.widget, Widget::Grid { max_rows, .. } if max_rows == expected_rows));
            assert_eq!(grid.children.len(), 7);
        }
        assert_eq!(
            collapsed.find("library:all:grid").unwrap().children,
            expanded.find("library:all:grid").unwrap().children,
        );

        handle(&mut core, "library:all:toggle", Value::Click);
        assert_eq!(build(&core).unwrap().find("library:all"), collapsed.find("library:all"));
        handle(&mut core, "library:search", Value::Text("Board".into()));
        let results = build(&core).unwrap();
        assert!(results.find("library:all:toggle").is_none());
        let grid = results.find("library:all:grid").unwrap();
        assert!(matches!(grid.widget, Widget::Grid { max_rows: None, .. }));
        assert_eq!(grid.children.len(), 7);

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
    fn saved_board_tile_carries_a_quiet_cloud_with_a_tooltip() {
        use crate::panels::share::tests::{keep_owner, kept, KB};
        let mut core = keep_owner();
        core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        kept(&mut core);
        assert!(matches!(
            keep_badge(&core, KB).unwrap().widget,
            Widget::IconButton { tooltip, .. } if tooltip == "Saved online"
        ));
    }

    // ---------- boards on every device ----------

    use crate::devsync::ClaimQuestion;

    fn homes(count: usize) -> (Core, Vec<String>) {
        let (mut core, _, now) = setup();
        let mut ids = Vec::new();
        for idx in 0..count {
            now.set(now.get() + 1_000);
            successful(library::create(&mut core, &format!("Board {idx}"), ""));
            ids.push(core.board_id().unwrap().to_owned());
        }
        core.board = None;
        core.board_id = None;
        (core, ids)
    }

    fn follower(core: &mut Core) {
        core.dispatch(
            crate::Event::Account(crate::hub::In::Role { lead: false, others: false, open: Vec::new() }),
            &Default::default(),
        );
    }

    fn account_out(effects: &[Effect]) -> Option<crate::hub::Out> {
        effects.iter().find_map(|effect| match effect {
            Effect::Account(out) => Some(out.clone()),
            _ => None,
        })
    }

    fn text_at(tree: &Node, id: &str) -> String {
        match &tree.find(id).unwrap_or_else(|| panic!("missing {id}")).widget {
            Widget::Text { text, .. } => text.clone(),
            Widget::Badge { label, .. } | Widget::ActionButton { label, .. } => label.clone(),
            other => panic!("{id} shows no text: {other:?}"),
        }
    }

    #[test]
    fn a_board_on_another_device_shows_its_title_colours_and_opens_on_click() {
        let (mut core, _) = homes(0);
        core.devsync.view.enabled = true;
        let remote = RemoteBoard {
            keep: [1; 16],
            board: "b1".into(),
            title: "Studio refs".into(),
            color: Some("#112233".into()),
            swatches: vec!["#abcdef".into()],
            updated_ms: 0,
        };
        core.devsync.view.remote = vec![remote.clone()];
        let tree = build(&core).unwrap();
        let card_id = format!("remote:{}", "01".repeat(16));
        assert_eq!(tree.find("library:remote").unwrap().children[0].id, "library:remote:grid");
        let card = tree.find(&card_id).unwrap();
        assert!(matches!(&card.widget, Widget::ThumbnailCard { title, subtitle, preview_color: Some(color), .. }
            if title == "Studio refs" && subtitle == "On another device" && color == "#112233"));
        assert!(card.children.is_empty(), "no thumbnail and no actions");

        core.devsync.view.opening = Some([1; 16]);
        assert!(matches!(&build(&core).unwrap().find(&card_id).unwrap().widget,
            Widget::ThumbnailCard { subtitle, .. } if subtitle == "Getting board…"));

        follower(&mut core);
        let fx = handle(&mut core, &card_id, Value::Click);
        assert!(matches!(
            account_out(&fx),
            Some(crate::hub::Out::Cmd(crate::hub::Cmd::OpenRemote(keep))) if keep == [1; 16]
        ));
    }

    #[test]
    fn board_cards_show_real_words_and_local_network_has_no_per_board_action() {
        let (mut core, ids) = homes(1);
        let board = &ids[0];
        let id = format!("board:{board}");
        core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        core.devsync.view.enabled = true;
        core.devsync.view.local.insert(board.clone(), LocalState::Uploading);
        let tree = build(&core).unwrap();
        assert_eq!(text_at(&tree, &format!("{id}:keep")), "Saving online…");
        assert!(matches!(tree.find(&format!("{id}:online")).unwrap().widget, Widget::Button { selected: true, .. }));

        core.settings.set("syncConnection", settings::Value::Text("lan".into())).unwrap();
        let tree = build(&core).unwrap();
        assert_eq!(text_at(&tree, &format!("{id}:keep")), "Only on this device");
        assert!(matches!(&tree.find(&id).unwrap().widget, Widget::ThumbnailCard { subtitle, .. }
            if subtitle.contains("Only on this device") && !subtitle.contains("Offline")));
        assert!(tree.find("library:devsync:internet").is_none() && tree.find("library:devsync:count").is_none());

        crate::keep::set_online_off(&core, board, true);
        let tree = build(&core).unwrap();
        assert_eq!(text_at(&tree, &format!("{id}:keep")), "Online saving off");
        assert!(matches!(tree.find(&format!("{id}:online")).unwrap().widget, Widget::Button { selected: false, .. }));
    }

    #[test]
    fn deleting_a_board_asks_first_and_says_what_happens() {
        let delete = |core: &mut Core, board: &str| {
            assert_eq!(handle(core, &format!("board:{board}:delete"), Value::Click), vec![Effect::View]);
            assert!(library::list(core).iter().any(|b| b.id == board), "nothing is deleted before the answer");
            core.panel(Panel::Devices).unwrap()
        };
        // Only here: one answer, then the trash, and back with Undo.
        let (mut core, ids) = homes(1);
        let tree = delete(&mut core, &ids[0]);
        assert_eq!(text_at(&tree, "devices:delete:note"), "It stays in your trash for 30 days.");
        assert!(tree.find("devices:delete:device").is_none());
        handle(&mut core, "devices:delete:cancel", Value::Click);
        assert!(core.dialog.is_none() && library::list(&core).len() == 1);
        delete(&mut core, &ids[0]);
        handle(&mut core, "devices:delete:plain", Value::Click);
        assert!(core.dialog.is_none() && library::list(&core).is_empty());
        let toast = core.sync.toasts.items.last().unwrap().clone();
        assert_eq!(toast.title, "Moved to trash");
        crate::panels::toasts::handle(&mut core, &format!("toasts:item:{}:action", toast.id), Value::Click);
        assert_eq!(library::list(&core)[0].id, ids[0]);

        // Saved online too: the copy on this device alone can go, also without the internet.
        let board = ids[0].clone();
        core.devsync.view.enabled = true;
        core.devsync.view.online.insert(board.clone());
        let tree = delete(&mut core, &board);
        assert!(tree.find("devices:delete:device").is_some() && tree.find("devices:delete:online").is_some());
        crate::panels::share::tests::internet(&mut core, false);
        let tree = core.panel(Panel::Devices).unwrap();
        assert_eq!(text_at(&tree, "devices:delete:note"), "Connect to the internet to delete it for everyone.");
        assert!(matches!(&tree.find("devices:delete:online").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        handle(&mut core, "devices:delete:device", Value::Click);
        assert!(library::list(&core).is_empty() && core.dialog.is_none());
        assert_eq!(core.sync.toasts.items.last().unwrap().title, "Removed from this device");
    }

    #[test]
    fn the_trash_lists_restores_and_empties() {
        let (mut core, ids) = homes(3);
        assert!(build(&core).unwrap().find("library:trash:open").is_none(), "no trash, no button");
        for id in &ids { successful(library::trash(&mut core, id, Default::default())); }
        assert!(build(&core).unwrap().find("library:trash:open").is_some(), "not the first-start page");
        handle(&mut core, "library:trash:open", Value::Click);
        let ids: Vec<String> = ids.iter().map(|b| crate::trash::list(&core).iter().find(|e| e.board == *b).unwrap().id.clone()).collect();
        let tree = build(&core).unwrap();
        assert_eq!(text_at(&tree, &format!("library:trash:row:{}:note", ids[0])), "Kept for 30 more days");
        handle(&mut core, &format!("library:trash:restore:{}", ids[0]), Value::Click);
        assert_eq!((library::list(&core).len(), crate::trash::list(&core).len()), (1, 2));

        handle(&mut core, &format!("library:trash:forever:{}", ids[1]), Value::Click);
        assert_eq!(crate::trash::list(&core).len(), 2, "asked first");
        handle(&mut core, "devices:delete:forever", Value::Click);
        assert_eq!(crate::trash::list(&core).iter().map(|e| e.id.clone()).collect::<Vec<_>>(), [ids[2].clone()]);
        handle(&mut core, "library:trash:empty", Value::Click);
        handle(&mut core, "devices:delete:forever", Value::Click);
        assert!(build(&core).unwrap().find("library:trash:none").is_some());
        handle(&mut core, "library:trash:back", Value::Click);
        assert!(build(&core).unwrap().find("library:trash:none").is_none());
    }

    #[test]
    fn a_second_account_is_asked_once_before_it_takes_the_boards() {
        let (mut core, _) = homes(1);
        core.devsync.view.enabled = true;
        core.devsync.view.claim = Some(ClaimQuestion { first_email: "first@example.com".into() });
        core.auth.user = Some(crate::auth::User { email: "me@example.com".into(), ..Default::default() });
        let tree = build(&core).unwrap();
        assert!(text_at(&tree, "library:claim:text").contains("first@example.com"));
        assert!(text_at(&tree, "library:claim:text").contains("me@example.com"));
        assert!(tree.find("library:claim:keep").is_some() && tree.find("library:claim:save").is_some());
        let fx = handle(&mut core, "library:claim:save", Value::Click);
        assert!(fx.contains(&Effect::View));
        assert!(devsync::claim_question(&core).is_none());
    }

    #[test]
    fn the_account_lines_name_what_to_do_about_the_boards() {
        let (mut core, ids) = homes(1);
        core.devsync.view.enabled = true;
        core.devsync.view.unreadable = 2;
        core.devsync.view.hidden = 1;
        let tree = build(&core).unwrap();
        assert_eq!(text_at(&tree, "library:devsync:unreadable"), "2 boards unavailable");
        assert_eq!(text_at(&tree, "library:hidden-line:text"), "1 removed");
        assert!(tree.find("library:hidden-line:show").is_some());
        handle(&mut core, "library:hidden-line:show", Value::Click);
        assert!(build(&core).unwrap().find("library:recovery-line").is_none());

        // Without the account key on this device there is no recovery line.
        assert!(build(&core).unwrap().find("library:recovery-line").is_none());
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        assert!(devices::settle(&mut core) && core.panel(Panel::Devices).is_some(), "shown once, unasked");
        devices::close(&mut core);
        assert!(!devices::settle(&mut core), "once");
        let tree = build(&core).unwrap();
        assert!(tree.find("library:recovery-line").is_some(), "closed unsaved: the line stays");
        let _ = ids;
    }

}
