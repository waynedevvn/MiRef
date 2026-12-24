//! Dialogs about the account's boards on every device (docs/plans/2026-12-16-devsync.md §2.2, §2.10): adding this
//! device, the recovery code and which copy of a board to delete; and the question another device asks, which is never
//! a dialog.
use crate::akey::{self, AddRequest, CodeError, KeyProblem, KeyState};
use crate::i18n::{tr, trf};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, TextStyle, ToastTone, Tone, Value, Widget};
use crate::devsync::{self, DeleteMode, OnlineWord};
use crate::{Core, Effect};

/// Draft key: which dialog is open (`add`, `code`, `neither`, `recovery`, `delete`).
const DIALOG_KEY: &str = ":devices:dialog";
/// Draft key: the board of the delete question.
const DELETE_KEY: &str = ":devices:delete";
/// Draft key: the email of the person chosen to get the board.
const HEIR_KEY: &str = ":devices:heir";
/// Draft key: Share opens again when the recovery code is closed.
const CODE_RETURN_KEY: &str = ":devices:code-return";
/// Draft key: the board of the "stop saving online" question.
const ONLINE_OFF_KEY: &str = ":devices:online-off";
const ONLINE_RETURN_KEY: &str = ":devices:online-return";
const ONLINE_MENU_KEY: &str = ":devices:online-menu";
const ONLINE_PENDING_KEY: &str = ":devices:online-pending";
/// Draft keys: the add-device and the recovery dialog opened by themselves already.
const SHOWN_ADD_KEY: &str = ":devices:shown-add";
const SHOWN_RECOVERY_KEY: &str = ":devices:shown-recovery";
/// Draft key: the recovery code typed so far, kept while the field shows an error.
const CODE_KEY: &str = ":devices:code";
/// Draft key: the error under the recovery code field.
const CODE_ERROR_KEY: &str = ":devices:code-error";
/// Where the user stands in the add-device dialog.
const ADD: &str = "add";
const CODE: &str = "code";
const ADDED: &str = "added";
const RECOVERY: &str = "recovery";
const DELETE: &str = "delete";
const GIVE: &str = "give";
const FOREVER: &str = "forever";
const ONLINE_OFF: &str = "online-off";
const ONLINE_DELETE: &str = "online-delete";
const ONLINE_ENABLE: &str = "online-enable";

pub fn online_word_label(word: OnlineWord) -> String {
    match word {
        OnlineWord::Saved => tr("Saved online"),
        OnlineWord::Saving => tr("Saving online…"),
        OnlineWord::OnlyHere => tr("Only on this device"),
        OnlineWord::Offline => tr("Offline"),
        OnlineWord::Off => tr("Online saving off"),
    }.into_owned()
}

fn draft(core: &Core, key: &str) -> String {
    core.setting_drafts.get(key).cloned().unwrap_or_default()
}

fn open(core: &mut Core, which: &str) -> Vec<Effect> {
    core.setting_drafts.insert(DIALOG_KEY.into(), which.into());
    core.setting_drafts.remove(CODE_RETURN_KEY);
    core.dialog = Some(Panel::Devices);
    vec![Effect::View]
}

pub(crate) fn close(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.dialog == Some(Panel::Devices) {
        core.dialog = core.setting_drafts.contains_key(CODE_RETURN_KEY).then_some(Panel::Share);
    }
    for key in [DIALOG_KEY, CODE_KEY, CODE_ERROR_KEY, DELETE_KEY, HEIR_KEY, CODE_RETURN_KEY, ONLINE_OFF_KEY,
        ONLINE_RETURN_KEY, ONLINE_MENU_KEY, ONLINE_PENDING_KEY] {
        core.setting_drafts.remove(key);
    }
    vec![Effect::View]
}

/// The open dialog.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::Devices) {
        return None;
    }
    match draft(core, DIALOG_KEY).as_str() {
        DELETE => delete_question(core),
        GIVE => give_question(core),
        FOREVER => forever_question(core),
        ONLINE_OFF | ONLINE_DELETE => online_off_question(core),
        ONLINE_ENABLE => online_enable_question(core),
        RECOVERY => recovery(core),
        _ => add_device(core),
    }
}

/// After every event: close a dialog whose reason is gone (the device was added, the board deleted) and open the two
/// that must not be missed, once each, on the home screen. `true` when something changed.
pub(crate) fn settle(core: &mut Core) -> bool {
    if core.dialog == Some(Panel::Devices) {
        let screen = draft(core, DIALOG_KEY);
        if matches!(screen.as_str(), ADD | CODE) && akey::state(core) == KeyState::Ready {
            open(core, ADDED);
            super::toasts::push_notice(core, tr("Device added"), "");
            return true;
        }
        let board = draft(core, ONLINE_OFF_KEY);
        if core.setting_drafts.contains_key(ONLINE_PENDING_KEY) && crate::keep::pending_off(core, &board).is_none() {
            if !crate::keep::is_kept(core, &board) {
                super::toasts::push_notice(core, tr("Online copy deleted"), "");
            }
            return !finish_online_question(core, false).is_empty();
        }
        return build(core).is_none() && !close(core).is_empty();
    }
    if core.dialog.is_some() || core.board.is_some() || !core.caps.library {
        return false;
    }
    let (key, which) = if core.auth.account_key.is_some() && !akey::code_saved(core) {
        (SHOWN_RECOVERY_KEY, RECOVERY)
    } else if matches!(core.akey.view.state, KeyState::Asking { .. }) {
        (SHOWN_ADD_KEY, ADD)
    } else {
        return false;
    };
    if core.setting_drafts.insert(key.into(), "1".into()).is_some() {
        return false;
    }
    !open(core, which).is_empty()
}

/// Ask before `board` goes to the trash.
pub(crate) fn ask_delete(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    // Open in another tab or device: said at once, there is nothing to answer.
    if let Err(error) = crate::library::can_delete(core, board) { return vec![Effect::Error(error.to_string())]; }
    core.setting_drafts.insert(DELETE_KEY.into(), board.into());
    core.setting_drafts.remove(HEIR_KEY);
    open(core, DELETE)
}

/// Flip the per-board "Save online" switch. Turning it off for a board that already has an online copy asks what to
/// do with that copy; nothing is deleted without that answer.
pub(crate) fn toggle_saving_online(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if !devsync::is_mine(core, board) {
        return Vec::new();
    }
    if devsync::saving_online(core, board) {
        return ask_online_question(core, board, ONLINE_OFF);
    }
    if crate::keep::save_again_at(core, board).is_some() {
        return ask_online_question(core, board, ONLINE_ENABLE);
    }
    viewed(devsync::save_online_again(core, board))
}

/// Open the delete-only confirmation for an existing copy.
pub fn ask_delete_online(core: &mut Core, board: &str) -> Vec<Effect> {
    cut!();
    if !devsync::is_mine(core, board) || !has_online_copy(core, board) {
        return Vec::new();
    }
    let mode = if devsync::saving_online(core, board) { ONLINE_OFF } else { ONLINE_DELETE };
    ask_online_question(core, board, mode)
}

fn has_online_copy(core: &Core, board: &str) -> bool {
    crate::keep::is_kept(core, board) && !crate::keep::gone(core, board)
}

fn ask_online_question(core: &mut Core, board: &str, which: &str) -> Vec<Effect> {
    let return_to = match core.dialog {
        Some(Panel::Share) => "share",
        Some(Panel::Library) => "library",
        _ => "",
    };
    core.setting_drafts.insert(ONLINE_RETURN_KEY.into(), return_to.into());
    if let Some(menu) = core.popover.take() {
        core.setting_drafts.insert(ONLINE_MENU_KEY.into(), menu);
    }
    core.setting_drafts.insert(ONLINE_OFF_KEY.into(), board.into());
    open(core, which)
}

fn finish_online_question(core: &mut Core, cancelled: bool) -> Vec<Effect> {
    let return_to = match draft(core, ONLINE_RETURN_KEY).as_str() {
        "share" => Some(Panel::Share),
        "library" => Some(Panel::Library),
        _ => None,
    };
    let menu = core.setting_drafts.remove(ONLINE_MENU_KEY);
    let effects = close(core);
    core.dialog = return_to;
    if cancelled {
        core.popover = menu;
    }
    effects
}

pub(crate) fn dismiss_dialog(core: &mut Core) -> Vec<Effect> {
    cut!();
    if matches!(draft(core, DIALOG_KEY).as_str(), ONLINE_OFF | ONLINE_DELETE | ONLINE_ENABLE) {
        if crate::keep::pending_off(core, &draft(core, ONLINE_OFF_KEY)).is_some() {
            return Vec::new();
        }
        return finish_online_question(core, true);
    }
    close(core)
}

/// The device code in two groups of four, the way both devices show it.
pub(crate) fn device_code(code: &str) -> String {
    let digits: String = code.chars().filter(char::is_ascii_digit).take(8).collect();
    match digits.len() {
        0 => code.trim().to_owned(),
        1..=4 => digits,
        _ => format!("{} {}", &digits[..4], &digits[4..]),
    }
}

/// The recovery code as 4 lines of 4 groups of 4 (`A1B2 C3D4 E5F6 G7H8`).
pub(crate) fn recovery_lines(code: &str) -> Vec<String> {
    cut!();
    let chars: Vec<char> = code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    chars
        .chunks(4)
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|line| line.iter().map(|g| g.iter().collect::<String>()).collect::<Vec<_>>().join(" "))
        .collect()
}

fn time_left(left_ms: u64) -> String {
    let seconds = left_ms.div_ceil(1_000);
    let minutes = (seconds / 60).to_string();
    let seconds = (seconds % 60).to_string();
    trf("Expires in {minutes} min {seconds} s", &[("minutes", &minutes), ("seconds", &seconds)])
}

fn cut_name(name: &str) -> String {
    let mut shown: String = name.trim().chars().take(40).collect();
    if name.trim().chars().count() > 40 {
        shown.push('…');
    }
    if shown.is_empty() { tr("Another device").into_owned() } else { shown }
}

fn button(id: &str, label: impl Into<String>, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label: label.into(), icon: None, shortcut: None, kind, disabled })
}

fn body(id: &str, text: impl Into<String>) -> Node {
    Node::leaf(id, Widget::Text { text: text.into(), tone: Tone::Normal })
}

fn muted(id: &str, text: impl Into<String>) -> Node {
    Node::leaf(id, Widget::Text { text: text.into(), tone: Tone::Muted })
}

fn code_line(id: &str, line: &str) -> Node {
    Node::leaf(id, Widget::TextStyled { text: line.to_owned(), tone: Tone::Normal, style: TextStyle::Code })
}

fn dialog(id: &str, title: impl Into<String>, children: Vec<Node>) -> Node {
    Node::with(id, Widget::Dialog { title: title.into() }, children)
}

/// Open the add-device dialog, asking again when no request is open.
pub(crate) fn open_add(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = open(core, ADD);
    if matches!(akey::state(core), KeyState::Problem(_)) {
        effects.extend(akey::request_key(core));
    }
    effects
}

/// Open the recovery code from the line above the grid or from Settings.
pub(crate) fn show_recovery(core: &mut Core) -> Vec<Effect> {
    cut!();
    open(core, RECOVERY)
}

fn add_device(core: &Core) -> Option<Node> {
    let state = akey::state(core);
    let screen = draft(core, DIALOG_KEY);
    if !core.caps.library || state == KeyState::Problem(KeyProblem::Unsupported) {
        return Some(device_frame(
            "info-circle.svg", tr("Open MiRef on your computer."), "", vec![],
            vec![button("devices:add", tr("Done"), ButtonKind::Ghost, false)],
        ));
    }
    Some(match (screen.as_str(), state) {
        (ADDED, KeyState::Ready) => device_frame(
            "check.svg", tr("Device added"), "", vec![],
            vec![button("devices:add", tr("Done"), ButtonKind::Ghost, false)],
        ),
        (_, KeyState::Off | KeyState::Ready) => return None,
        (CODE, _) => code_entry(core),
        (_, KeyState::Asking { code, left_ms }) => asking(&device_code(&code), left_ms),
        (_, KeyState::Problem(problem)) => problem_card(&problem),
        _ => device_frame(
            "refresh.svg", tr("Finding devices…"), "", vec![],
            vec![use_recovery(), button("devices:add", tr("Cancel"), ButtonKind::Ghost, false)],
        ),
    })
}

fn device_frame(
    icon: &str,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    mut extra: Vec<Node>,
    footer: Vec<Node>,
) -> Node {
    let tone = match icon {
        "check.svg" => BadgeTone::Live,
        "close.svg" => BadgeTone::Danger,
        "history.svg" => BadgeTone::Warn,
        _ => BadgeTone::Neutral,
    };
    let mut children = vec![
        Node::leaf("devices:add:icon", Widget::Badge {
            label: String::new(), tone, icon: Some(icon.into()), dot: false,
        }),
        body("devices:add:title", title),
    ];
    let subtitle = subtitle.into();
    if !subtitle.is_empty() {
        children.push(muted("devices:add:problem", subtitle));
    }
    children.append(&mut extra);
    dialog("devices:add", tr("Open your boards here"), vec![
        Node::with("devices:add:body", Widget::Stack { gap: theme::SPACE_8 }, children),
        Node::with("devices:add:footer", Widget::Row { gap: theme::SPACE_8 }, footer),
    ])
}

fn use_recovery() -> Node {
    button("devices:add:code-open", tr("Use recovery code"), ButtonKind::Surface, false)
}

fn asking(code: &str, left_ms: u64) -> Node {
    device_frame(
        "device-pair.svg",
        tr("Approve this device"),
        tr("Match this code in MiRef and choose Allow."),
        vec![code_line("devices:add:code", code), muted("devices:add:left", time_left(left_ms))],
        vec![use_recovery(), button("devices:add", tr("Cancel"), ButtonKind::Ghost, false)],
    )
}

fn problem_card(problem: &KeyProblem) -> Node {
    let (icon, title, subtitle) = match problem {
        KeyProblem::Refused => ("close.svg", tr("Request declined"), "".into()),
        KeyProblem::Expired => ("history.svg", tr("No answer in time"), "".into()),
        KeyProblem::Offline => ("alert-triangle.svg", tr("Offline"), tr("Check your internet.")),
        KeyProblem::TooMany => ("alert-triangle.svg", tr("Try again later"), "".into()),
        KeyProblem::SignIn => ("info-circle.svg", tr("Sign in again"), tr("Sign in with Google again.")),
        _ => ("alert-triangle.svg", tr("Couldn't add this device"), "".into()),
    };
    let action = if *problem == KeyProblem::SignIn { tr("Sign in with Google") } else { tr("Send a new request") };
    device_frame(icon, title, subtitle, vec![], vec![
        use_recovery(),
        button("devices:add:ask", action, ButtonKind::Gold, false),
    ])
}

fn code_entry(core: &Core) -> Node {
    let value = draft(core, CODE_KEY);
    let error = match draft(core, CODE_ERROR_KEY).as_str() {
        "invalid" => tr("Check your recovery code.").into_owned(),
        "offline" => tr("Check your internet.").into_owned(),
        _ => String::new(),
    };
    let disabled = akey::decode_code(&value).is_err();
    device_frame(
        "shield-check.svg",
        tr("Enter recovery code"),
        tr("Enter your saved code."),
        vec![Node::leaf(
            "devices:add:code-field",
            Widget::Field {
                label: String::new(),
                value,
                placeholder: tr("Paste or type your code").into_owned(),
                max_len: 100,
                error,
                disabled: false,
            },
        )],
        vec![
            button("devices:add:code-back", tr("Back"), ButtonKind::Ghost, false),
            button("devices:add:code-submit", tr("Continue"), ButtonKind::Gold, disabled),
        ],
    )
}

fn recovery(core: &Core) -> Option<Node> {
    let code = akey::recovery_code(core)?;
    let lines = recovery_lines(&code)
        .into_iter()
        .enumerate()
        .map(|(idx, line)| code_line(&format!("devices:recovery:line:{idx}"), &line))
        .collect();
    let children = vec![
        body("devices:recovery:lead", recovery_lead()),
        Node::with("devices:recovery:code", Widget::Stack { gap: theme::SPACE_4 }, lines),
        Node::with(
            "devices:recovery:actions",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                button("devices:recovery:copy", tr("Copy"), ButtonKind::Surface, false),
                button("devices:recovery:download", tr("Save as .txt"), ButtonKind::Surface, false),
                Node::leaf("devices:recovery:gap", Widget::Spacer),
                button("devices:recovery:saved", tr("I saved it"), ButtonKind::Gold, false),
            ],
        ),
    ];
    Some(dialog("devices:recovery", tr("Your recovery code"), children))
}

fn recovery_lead() -> String {
    tr(
        "Save this code to open your boards on a new device.",
    )
    .into_owned()
}

/// The code the way the dialog shows it: 4 lines of 4 groups, for Copy and the text file.
/// Pasting it back works as is: the code field skips spaces, dashes and line breaks.
fn recovery_text(code: &str) -> String {
    recovery_lines(code).join("\n")
}

/// The `.txt` the dialog offers: title, the code, and why to keep it.
fn recovery_file(code: &str) -> String {
    format!("{}\n\n{}\n\n{}\n", tr("Your recovery code"), recovery_text(code), recovery_lead())
}

/// Stop saving a board that has an online copy: keep that copy as it is, or delete it. The board stays here either way.
fn online_off_question(core: &Core) -> Option<Node> {
    let board = draft(core, ONLINE_OFF_KEY);
    if !devsync::is_mine(core, &board) {
        return None;
    }
    let delete_only = draft(core, DIALOG_KEY) == ONLINE_DELETE;
    let pending = crate::keep::pending_off(core, &board).is_some();
    let exists = has_online_copy(core, &board);
    let offline = online_delete_offline(core, &board);
    let mut children = vec![body(
        "devices:online-off:text",
        tr("Changes will stay on this device."),
    )];
    let mut footer = vec![button("devices:online-off:cancel", tr("Cancel"), ButtonKind::Ghost, pending)];
    if !delete_only && exists {
        children.push(online_choice(
            "devices:online-off:keep-choice",
            vec![
                muted("devices:online-off:keep-text", tr("The link still opens the last saved version.")),
                end_row("devices:online-off:keep-actions", button(
                    "devices:online-off:keep", tr("Keep the online copy"), ButtonKind::Surface, pending,
                )),
            ],
        ));
    }
    if exists || pending {
        let at = crate::sync::config(core, &board).again_ms
            .filter(|_| pending)
            .unwrap_or_else(|| core.device.now_ms().saturating_add(crate::keep::KEEP_OFF_RETENTION_MS));
        let date = super::share::locale_date(at);
        let mut choice = vec![
            muted("devices:online-off:delete-text", tr("Links work only while this board is open on your computer.")),
            muted("devices:online-off:date", trf("You can save online again from {date}.", &[("date", &date)])),
        ];
        if offline {
            choice.push(muted("devices:online-off:offline", tr("Connect to the internet to delete the online copy.")));
        }
        if pending {
            choice.push(muted("devices:online-off:pending", tr("Deleting online copy…")));
        }
        let delete = button(
            "devices:online-off:delete",
            if pending { tr("Deleting online copy…") } else { tr("Delete the online copy") },
            ButtonKind::DangerQuiet,
            offline || pending,
        );
        if delete_only {
            children.extend(choice);
            footer.push(delete);
        } else {
            choice.push(end_row("devices:online-off:delete-actions", delete));
            children.push(online_choice("devices:online-off:delete-choice", choice));
        }
    } else if !delete_only {
        footer.push(button("devices:online-off:keep", tr("Stop saving online"), ButtonKind::Gold, false));
    }
    let has_choices = !delete_only && (exists || pending);
    let title = if delete_only { tr("Delete the online copy?") } else { tr("Stop saving online?") };
    Some(dialog("devices:online-off", title, vec![
        Node::with(
            "devices:online-off:body",
            Widget::Stack { gap: if has_choices { theme::SPACE_12 } else { theme::SPACE_6 } },
            children,
        ),
        Node::with("devices:online-off:footer", Widget::Row { gap: theme::SPACE_8 }, footer),
    ]))
}

fn online_enable_question(core: &Core) -> Option<Node> {
    let board = draft(core, ONLINE_OFF_KEY);
    if !devsync::is_mine(core, &board) {
        return None;
    }
    let at = crate::keep::save_again_at(core, &board);
    let mut children = vec![body("devices:online-off:enable-text",
        tr("Open this board on your other devices."))];
    if let Some(at) = at {
        let date = super::share::locale_date(at);
        children.push(muted("devices:online-off:cooldown",
            trf("You can save this board online again on {date}.", &[("date", &date)])));
    }
    let footer = vec![
        button("devices:online-off:cancel", tr("Cancel"), ButtonKind::Ghost, false),
        button("devices:online-off:enable", tr("Save online"), ButtonKind::Gold, at.is_some()),
    ];
    Some(dialog("devices:online-off", tr("Save this board online?"), vec![
        Node::with("devices:online-off:body", Widget::Stack { gap: theme::SPACE_6 }, children),
        Node::with("devices:online-off:footer", Widget::Row { gap: theme::SPACE_8 }, footer),
    ]))
}

fn online_delete_offline(core: &Core, board: &str) -> bool {
    !crate::sync::internet_mode(core) || !crate::keep::allowed(core, board)
        || !crate::keep::keeper_available(core) || crate::keep::connection_down(core, board)
}

fn online_choice(id: &str, children: Vec<Node>) -> Node {
    Node::with(id, Widget::Group { title: String::new() }, children)
}

fn end_row(id: &str, action: Node) -> Node {
    Node::with(id, Widget::Row { gap: theme::SPACE_8 }, vec![
        Node::leaf(format!("{id}:spacer"), Widget::Spacer),
        action,
    ])
}

/// The board of the open question, while it is still here.
fn asked_board(core: &Core) -> Option<(String, String)> {
    let board = draft(core, DELETE_KEY);
    let title = crate::library::list(core).into_iter().find(|b| b.id == board)?.title;
    let title = if title.trim().is_empty() { tr("Untitled board").into_owned() } else { title };
    Some((board, title))
}

/// Whether deleting `board` is this person's decision for everyone.
fn owns(core: &Core, board: &str) -> bool {
    crate::access::join_link(core, board).is_none()
        && crate::access::record(core, board).is_none_or(|r| crate::access::is_owner(&r, &core.device.node_id()))
}

/// "Delete this board?": what happens to it and to the people who use it.
fn delete_question(core: &Core) -> Option<Node> {
    let (board, title) = asked_board(core)?;
    let args = [("board", title.as_str())];
    let cancel = || button("devices:delete:cancel", tr("Cancel"), ButtonKind::Ghost, false);
    let footer = |left: Option<Node>, delete: Node| Node::with(
        "devices:delete:footer",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            left.unwrap_or_else(|| muted("devices:delete:none", "")),
            Node::with("devices:delete:actions", Widget::Row { gap: theme::SPACE_8 }, vec![cancel(), delete]),
        ],
    );
    if !owns(core, &board) {
        return Some(dialog("devices:delete", trf("Remove {board}?", &args), vec![
            muted("devices:delete:note", tr("Nothing changes for the others.")),
            footer(None, button("devices:delete:plain", tr("Remove from this device"), ButtonKind::DangerQuiet, false)),
        ]));
    }
    let deleting = devsync::deleting(core).as_deref() == Some(board.as_str());
    let online = deleting || devsync::online_copy(core, &board);
    // Internet off is what "the keeper is not reachable" means to the user here.
    let offline = online && !deleting && (!crate::sync::internet_mode(core) || !crate::keep::keeper_available(core));
    let shared = crate::access::shared_list(core);
    let entry = shared.by_me.iter().find(|e| e.board == board);
    let others = entry.map_or(0, |e| e.people.len().saturating_sub(1));
    let note = if offline {
        tr("Connect to the internet to delete it for everyone.")
    } else if others == 0 && entry.is_some_and(|e| e.link) {
        tr("The link stops working.")
    } else {
        tr("It stays in your trash for 30 days.")
    };
    let mut children = vec![muted("devices:delete:note", note)];
    if let Some(entry) = entry && others > 0 {
        let count = [("count", others.to_string())];
        let count = [(count[0].0, count[0].1.as_str())];
        let asked = crate::access::offered_to(core, &board);
        let line = if let Some(name) = &asked {
            trf("Waiting for {name} to take it", &[("name", name)])
        } else if online && !offline {
            if others == 1 { tr("1 person will be told").into_owned() } else { trf("{count} people will be told", &count) }
        } else if others == 1 {
            tr("1 person uses this board").into_owned()
        } else {
            trf("{count} people use this board", &count)
        };
        let mut row = vec![Node::with("devices:delete:lead", Widget::Row { gap: theme::SPACE_10 }, vec![
            super::library::people_stack(core, "devices:delete:people".into(), entry),
            body("devices:delete:told", line),
        ])];
        if asked.is_none() && !deleting && !crate::access::heirs(core, &board).is_empty() {
            row.push(button("devices:delete:give", tr("Give to someone"), ButtonKind::Surface, false));
        }
        children.push(Node::with("devices:delete:who", Widget::Row { gap: theme::SPACE_10 }, row));
    }
    let left = (online && !deleting)
        .then(|| button("devices:delete:device", tr("Only on this device"), ButtonKind::Ghost, false));
    let (id, label) = if online { ("devices:delete:online", if deleting { tr("Deleting…") } else { tr("Delete") }) }
        else { ("devices:delete:plain", tr("Delete")) };
    children.push(footer(left, button(id, label, ButtonKind::DangerQuiet, offline || deleting)));
    Some(dialog("devices:delete", trf("Delete {board}?", &args), children))
}

/// Who gets the board instead of deleting it.
fn give_question(core: &Core) -> Option<Node> {
    let (board, title) = asked_board(core)?;
    let chosen = draft(core, HEIR_KEY);
    let mut asks = None;
    let people = crate::access::heirs(core, &board).into_iter().map(|(email, name, can)| {
        let selected = can && email == chosen;
        if selected { asks = Some(name.clone()); }
        let label = if !can { trf("{name} hasn't opened it yet", &[("name", &name)]) }
            else if name == email { name } else { format!("{name} ({email})") };
        Node::leaf(format!("devices:give:to:{email}"), Widget::Button {
            label, icon: None, shortcut: None, selected, disabled: !can, danger: false, swatch: None,
        })
    }).collect();
    let ask = match &asks {
        Some(name) => trf("Ask {name}", &[("name", name)]),
        None => tr("Ask").into_owned(),
    };
    Some(dialog("devices:give", trf("Give {board} to…", &[("board", &title)]), vec![
        muted("devices:give:note", tr("They become the owner. You can still edit.")),
        Node::with("devices:give:people", Widget::Stack { gap: theme::SPACE_2 }, people),
        Node::with("devices:give:footer", Widget::Row { gap: theme::SPACE_8 }, vec![
            button("devices:give:back", tr("Back"), ButtonKind::Ghost, false),
            button("devices:give:ask", ask, ButtonKind::Gold, asks.is_none()),
        ]),
    ]))
}

/// Ask before one board of the trash (`id`), or all of them (empty), goes for good.
pub(crate) fn ask_forever(core: &mut Core, id: &str) -> Vec<Effect> {
    core.setting_drafts.insert(DELETE_KEY.into(), id.into());
    open(core, FOREVER)
}

fn forever_question(core: &Core) -> Option<Node> {
    let id = draft(core, DELETE_KEY);
    let entries = crate::trash::list(core);
    let (title, note) = if !id.is_empty() {
        let title = super::library::trash_title(entries.iter().find(|e| e.id == id)?);
        (trf("Delete {board} forever?", &[("board", &title)]), tr("You can't get it back."))
    } else if entries.len() > 1 {
        (trf("Delete {count} boards forever?", &[("count", &entries.len().to_string())]), tr("You can't get them back."))
    } else {
        let title = super::library::trash_title(entries.first()?);
        (trf("Delete {board} forever?", &[("board", &title)]), tr("You can't get it back."))
    };
    Some(dialog("devices:delete", title, vec![
        muted("devices:delete:note", note),
        Node::with("devices:delete:footer", Widget::Row { gap: theme::SPACE_8 }, vec![
            muted("devices:delete:none", ""),
            Node::with("devices:delete:actions", Widget::Row { gap: theme::SPACE_8 }, vec![
                button("devices:delete:cancel", tr("Cancel"), ButtonKind::Ghost, false),
                button("devices:delete:forever", tr("Delete forever"), ButtonKind::DangerQuiet, false),
            ]),
        ]),
    ]))
}

/// Ask the chosen person. They can only answer while the board is open here, so it opens.
fn ask_heir(core: &mut Core) -> Vec<Effect> {
    let (board, email) = (draft(core, DELETE_KEY), draft(core, HEIR_KEY));
    let Some((_, name, _)) = crate::access::heirs(core, &board).into_iter().find(|(e, _, can)| *can && *e == email) else {
        return Vec::new();
    };
    match crate::access::transfer(core, &board, &email) {
        Ok(mut effects) => {
            close(core);
            let undo = super::toasts::ToastAction::CancelTransfer { label: tr("Undo").into_owned(), board: board.clone() };
            super::toasts::push_with_action(core, trf("{name} has been asked", &[("name", &name)]),
                tr("Keep this board open until they answer."), ToastTone::Notice, Some(super::toasts::UNDO_TTL_MS), Some(undo));
            if core.board_id.as_deref() != Some(board.as_str()) {
                effects.extend(core.open_or_intent(crate::OpenSource::Board(board), crate::OpenDisposition::Default));
            }
            viewed(effects)
        }
        Err(error) => {
            super::toasts::push_error(core, tr("Couldn't update sharing"), error.to_string());
            vec![Effect::View]
        }
    }
}

/// Show the recovery code over Share, and Share again after it.
pub(crate) fn show_recovery_from_share(core: &mut Core) -> Vec<Effect> {
    let effects = open(core, RECOVERY);
    core.setting_drafts.insert(CODE_RETURN_KEY.into(), "1".into());
    effects
}

const ANSWER_PREFIX: &str = ":devices:answer:";
const ENDED_PREFIX: &str = ":devices:ended:";

/// One notice per request, on Home and on a board.
pub(crate) fn request_alert(request: &AddRequest, pending: bool) -> Node {
    let id = format!("devices:request:{}", hex(&request.id));
    let name = cut_name(&request.name);
    let title = trf("{name} wants to open your boards", &[("name", &name)]);
    let code = device_code(&request.code);
    let sub = if request.clash {
        tr("Request a new code on the other device.").into_owned()
    } else {
        trf("Match code {code}", &[("code", &code)])
    };
    let mut row = vec![Node::with(
        format!("{id}:copy"),
        Widget::Stack { gap: theme::SPACE_2 },
        vec![body(&format!("{id}:title"), title), muted(&format!("{id}:code"), sub)],
    )];
    if !request.clash {
        row.push(button(&format!("{id}:refuse"), tr("Not me"), ButtonKind::Ghost, pending));
        row.push(button(&format!("{id}:approve"), tr("Allow"), ButtonKind::Gold, pending));
    }
    Node::with(id, Widget::Island { solid: true, gap: theme::SPACE_8 }, row)
}

pub(crate) fn request_alerts(core: &Core) -> impl Iterator<Item = Node> + '_ {
    let active = akey::requests(core).into_iter().filter(|request| {
        !core.setting_drafts.contains_key(&format!("{ENDED_PREFIX}{}", hex(&request.id)))
    }).map(|request| {
        let pending = core.setting_drafts.contains_key(&format!("{ANSWER_PREFIX}{}", hex(&request.id)));
        request_alert(&request, pending)
    });
    let ended = core.setting_drafts.iter().filter_map(|(key, name)| {
        let raw = key.strip_prefix(ENDED_PREFIX)?;
        let id = format!("devices:request:{raw}");
        let mut copy = vec![muted(&format!("{id}:ended"), tr("Request ended"))];
        if !name.is_empty() {
            copy.insert(0, body(&format!("{id}:title"), name.clone()));
        }
        let copy = Node::with(format!("{id}:copy"), Widget::Stack { gap: theme::SPACE_2 }, copy);
        let close = button(&format!("{id}:close"), tr("Close"), ButtonKind::Surface, false);
        Some(Node::with(id, Widget::Island { solid: true, gap: theme::SPACE_8 }, vec![copy, close]))
    });
    active.chain(ended)
}

pub(crate) fn answer_request(core: &mut Core, request_id: [u8; 16], allow: bool) -> Vec<Effect> {
    cut!();
    let raw = hex(&request_id);
    let request = akey::requests(core).into_iter().find(|request| request.id == request_id);
    let Some(request) = request.filter(|request| request.left_ms > 0) else {
        core.setting_drafts.insert(format!("{ENDED_PREFIX}{raw}"), String::new());
        return vec![Effect::View];
    };
    if request.clash { return vec![]; }
    let effects = if allow { akey::approve(core, request_id) } else { akey::refuse(core, request_id) };
    if effects.is_empty() {
        core.setting_drafts.insert(format!("{ENDED_PREFIX}{raw}"), cut_name(&request.name));
        return vec![Effect::View];
    }
    if crate::hub::leads(core) {
        let choice = if allow { "1" } else { "0" };
        core.setting_drafts.insert(format!("{ANSWER_PREFIX}{raw}"), format!("{choice}{}", cut_name(&request.name)));
    }
    effects
}

/// Use the existing keeper acknowledgement before confirming an answer.
pub(crate) fn on_request_frame(core: &mut Core, msg: &ref_keep::wire::FromKeeper) -> Vec<Effect> {
    cut!();
    use ref_keep::wire::{FromKeeper, REASON_OK};
    let (id, accepted) = match msg {
        FromKeeper::DeviceAck { id, why, left_ms: 0 } => (id, *why == REASON_OK),
        FromKeeper::DeviceGone { id } => (id, false),
        _ => return vec![],
    };
    let raw = hex(id);
    let Some(answer) = core.setting_drafts.remove(&format!("{ANSWER_PREFIX}{raw}")) else {
        return vec![];
    };
    let (choice, name) = answer.split_at(1);
    if accepted {
        core.setting_drafts.remove(&format!("{ENDED_PREFIX}{raw}"));
        let (text, tone) = if choice == "1" {
            (tr("Device added").into_owned(), ToastTone::Notice)
        } else {
            (tr("Request declined").into_owned(), ToastTone::Error)
        };
        super::toasts::push_with_ttl(core, text, "", tone, Some(super::toasts::NOTICE_TTL_MS));
    } else {
        core.setting_drafts.insert(format!("{ENDED_PREFIX}{raw}"), name.into());
    }
    vec![Effect::View]
}

/// Panels redraw on `Effect::View`; a call that only changes the view must ask for one.
pub(crate) fn viewed(mut effects: Vec<Effect>) -> Vec<Effect> {
    cut!();
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 16];
    for (idx, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(idx * 2..idx * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Handle a click or a typed code in any account-key dialog.
pub(crate) fn handle(core: &mut Core, id: &str, value: Value) -> Option<Vec<Effect>> {
    cut!();
    if id == "devices:add:code-field" && let Value::Text(typed) = value {
        if core.dialog != Some(Panel::Devices) || draft(core, DIALOG_KEY) != CODE {
            return Some(vec![]);
        }
        core.setting_drafts.insert(CODE_KEY.into(), typed.chars().take(100).collect());
        core.setting_drafts.remove(CODE_ERROR_KEY);
        return Some(vec![Effect::View]);
    }
    if value == Value::Click
        && let Some(request) = id.strip_prefix("devices:request:")
        && let Some((raw, action)) = request.split_once(':')
        && let Some(request_id) = unhex(raw)
    {
        return match action {
            "approve" | "refuse" => Some(answer_request(core, request_id, action == "approve")),
            "close" => {
                core.setting_drafts.remove(&format!("{ENDED_PREFIX}{raw}"));
                Some(vec![Effect::View])
            }
            _ => None,
        };
    }
    if value != Value::Click {
        return None;
    }
    Some(match id {
        "devices:add" | "devices:recovery" | "devices:delete" | "devices:delete:cancel" => close(core),
        "devices:online-off" | "devices:online-off:cancel" => dismiss_dialog(core),
        "devices:online-off:enable" if draft(core, DIALOG_KEY) == ONLINE_ENABLE => {
            let board = draft(core, ONLINE_OFF_KEY);
            if crate::keep::save_again_at(core, &board).is_some() {
                return Some(vec![Effect::View]);
            }
            finish_online_question(core, false);
            viewed(devsync::save_online_again(core, &board))
        }
        "devices:online-off:keep" => {
            let board = draft(core, ONLINE_OFF_KEY);
            if draft(core, DIALOG_KEY) != ONLINE_OFF || crate::keep::pending_off(core, &board).is_some() {
                return Some(Vec::new());
            }
            let kept = has_online_copy(core, &board);
            finish_online_question(core, false);
            if kept {
                super::toasts::push_notice(core, tr("Last online copy kept"), "");
            }
            viewed(devsync::stop_saving_online(core, &board))
        }
        "devices:online-off:delete" => {
            let board = draft(core, ONLINE_OFF_KEY);
            if core.dialog != Some(Panel::Devices) || !devsync::is_mine(core, &board)
                || !has_online_copy(core, &board) || online_delete_offline(core, &board)
                || crate::keep::pending_off(core, &board).is_some()
            {
                return Some(Vec::new());
            }
            let old = crate::sync::config(core, &board);
            let mut config = old.clone();
            config.again_ms = Some(core.device.now_ms().saturating_add(crate::keep::KEEP_OFF_RETENTION_MS));
            if let Err(error) = crate::sync::set_config(core, &board, &config) {
                return Some(vec![Effect::Error(error.to_string())]);
            }
            match crate::keep::turn_off(core, &board) {
                Ok(mut effects) => {
                    core.setting_drafts.insert(ONLINE_PENDING_KEY.into(), "1".into());
                    effects.extend(devsync::stop_saving_online(core, &board));
                    viewed(effects)
                }
                Err(error) => {
                    let _ = crate::sync::set_config(core, &board, &old);
                    let msg = error.to_string();
                    crate::panels::toasts::push_error(core, tr("Couldn't delete copy"), msg.clone());
                    vec![Effect::Error(msg), Effect::View]
                }
            }
        }
        "devices:delete:device" | "devices:delete:plain" => {
            let board = draft(core, DELETE_KEY);
            if core.dialog != Some(Panel::Devices) || board.is_empty() { return Some(Vec::new()); }
            close(core);
            viewed(if id.ends_with(":plain") { devsync::delete_plain(core, &board) }
                else { devsync::delete(core, &board, DeleteMode::DeviceOnly) })
        }
        "devices:delete:forever" if draft(core, DIALOG_KEY) == FOREVER => {
            let id = draft(core, DELETE_KEY);
            let ids: Vec<String> = crate::trash::list(core).iter().map(|e| e.id.clone())
                .filter(|e| id.is_empty() || *e == id).collect();
            close(core);
            match crate::trash::delete_forever(core, &ids) {
                Ok(()) => vec![Effect::View],
                Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
            }
        }
        "devices:delete:give" => open(core, GIVE),
        "devices:give" => close(core),
        "devices:give:back" => open(core, DELETE),
        "devices:give:ask" => ask_heir(core),
        _ if id.starts_with("devices:give:to:") => {
            core.setting_drafts.insert(HEIR_KEY.into(), id["devices:give:to:".len()..].into());
            vec![Effect::View]
        }
        // Stays open and says "Deleting…" until the online copy is gone; `settle` closes it.
        "devices:delete:online" => viewed(devsync::delete(core, &draft(core, DELETE_KEY), DeleteMode::OnlineToo)),
        "devices:add:code-open" => open(core, CODE),
        "devices:add:code-back" => {
            core.setting_drafts.remove(CODE_KEY);
            core.setting_drafts.remove(CODE_ERROR_KEY);
            open(core, ADD)
        }
        "devices:add:code-submit" => {
            let code = draft(core, CODE_KEY);
            if core.dialog != Some(Panel::Devices) || draft(core, DIALOG_KEY) != CODE || akey::decode_code(&code).is_err() {
                return Some(vec![]);
            }
            match akey::enter_code(core, &code) {
                Ok(effects) => {
                    core.setting_drafts.remove(CODE_KEY);
                    open(core, ADD);
                    viewed(effects)
                }
                Err(error) => {
                    let kind = if error == CodeError::NotConnected { "offline" } else { "invalid" };
                    core.setting_drafts.insert(CODE_ERROR_KEY.into(), kind.into());
                    vec![Effect::View]
                }
            }
        }
        "devices:add:ask" => {
            core.setting_drafts.insert(DIALOG_KEY.into(), ADD.into());
            akey::request_key(core)
        }
        "devices:recovery:copy" => match akey::recovery_code(core) {
            Some(code) => vec![Effect::Copy(recovery_text(&code)), Effect::View],
            None => vec![Effect::View],
        },
        "devices:recovery:download" => match akey::recovery_code(core) {
            Some(code) => vec![
                Effect::SaveFile { name: "MiRef recovery code.txt".into(), bytes: recovery_file(&code).into_bytes() },
                Effect::View,
            ],
            None => vec![Effect::View],
        },
        "devices:recovery:saved" => {
            close(core);
            viewed(akey::mark_code_saved(core))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> Core {
        let (core, _, _) = crate::library::tests::setup();
        core
    }

    fn with_state(state: KeyState) -> Core {
        let mut core = core();
        core.akey.view.state = state;
        core
    }

    #[test]
    fn a_device_code_is_two_groups_and_a_recovery_code_is_four_lines() {
        assert_eq!(device_code("12345678"), "1234 5678");
        assert_eq!(device_code("1234 5678"), "1234 5678");
        let code = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopq";
        let lines = recovery_lines(code);
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|line| line.split(' ').count() == 4), "{lines:?}");
        assert_eq!(lines[0].split(' ').next(), Some("0123"));
        assert_eq!(recovery_lines(&"a".repeat(64)).join("").replace(' ', ""), "a".repeat(64));
        assert_eq!(recovery_lines(&"a".repeat(64)).len(), 4);
    }

    #[test]
    fn the_waiting_card_shows_the_code_and_the_time_left() {
        let core = with_state(KeyState::Asking { code: "81630722".into(), left_ms: 9 * 60_000 });
        let tree = add_device(&core).unwrap();
        assert!(matches!(
            &tree.find("devices:add:code").unwrap().widget,
            Widget::TextStyled { text, .. } if text == "8163 0722"
        ));
        assert!(matches!(
            &tree.find("devices:add:left").unwrap().widget,
            Widget::Text { text, .. } if text == "Expires in 9 min 0 s"
        ));
        assert!(tree.find("devices:add:footer").unwrap().find("devices:add:code-open").is_some());
    }

    #[test]
    fn device_problem_screens_share_the_frame_and_offer_the_right_actions() {
        for (problem, title, can_ask) in [
            (KeyProblem::Expired, "No answer in time", true),
            (KeyProblem::Refused, "Request declined", true),
            (KeyProblem::Unsupported, "Open MiRef on your computer.", false),
        ] {
            let mut core = with_state(KeyState::Problem(problem));
            open(&mut core, ADD);
            let tree = build(&core).unwrap();
            assert_eq!(tree.id, "devices:add");
            assert!(matches!(&tree.find("devices:add:title").unwrap().widget, Widget::Text { text, .. } if text == title));
            assert_eq!(tree.find("devices:add:footer").unwrap().find("devices:add:ask").is_some(), can_ask);
        }
    }

    #[test]
    fn recovery_code_requires_valid_input_and_an_explicit_submit() {
        let mut core = with_state(KeyState::Asking { code: "81630722".into(), left_ms: 60_000 });
        open(&mut core, CODE);
        let field = "devices:add:code-field";
        let submit = "devices:add:code-submit";
        handle(&mut core, field, Value::Text("nope".into()));
        assert!(matches!(build(&core).unwrap().find(submit).unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        assert!(handle(&mut core, submit, Value::Click).unwrap().is_empty());
        core.akey.view.registered = Some([0; 8]);
        let code = akey::encode_code(&[4; 32], 1);
        assert_eq!(handle(&mut core, field, Value::Text(code)).unwrap(), vec![Effect::View]);
        assert!(matches!(build(&core).unwrap().find(submit).unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        handle(&mut core, submit, Value::Click);
        assert!(matches!(&build(&core).unwrap().find(field).unwrap().widget, Widget::Field { error, .. }
            if error == "Check your recovery code."));
    }

    fn request(seed: u8, name: &str, clash: bool) -> AddRequest {
        AddRequest { id: [seed; 16], name: name.into(), code: "81630722".into(), left_ms: 60_000, clash }
    }

    #[test]
    fn approvals_render_once_per_request_on_home_and_board_and_clashes_have_no_actions() {
        let mut core = core();
        core.akey.view.requests = vec![request(3, "Laptop", false), request(4, "Desktop", true)];
        let first = format!("devices:request:{}", hex(&[3; 16]));
        let second = format!("devices:request:{}", hex(&[4; 16]));
        for board_open in [false, true] {
            if board_open { core.board = Some(crate::doc::Board::from_items("Board", vec![], 1).unwrap()); }
            let tree = super::super::toasts::build(&core).unwrap();
            let alerts = tree.find("toasts:alerts").unwrap();
            assert_eq!(alerts.children.iter().filter(|node| node.id.starts_with("devices:request:")).count(), 2);
            let row = alerts.find(&first).unwrap();
            assert!(matches!(&row.find(&format!("{first}:code")).unwrap().widget,
                Widget::Text { text, .. } if text == "Match code 8163 0722"));
            for (action, label) in [("approve", "Allow"), ("refuse", "Not me")] {
                assert!(matches!(&row.find(&format!("{first}:{action}")).unwrap().widget,
                    Widget::ActionButton { label: actual, .. } if actual == label));
                assert!(alerts.find(&format!("{second}:{action}")).is_none());
            }
            if let Some(library) = super::super::library::build(&core) {
                assert!(library.find(&first).is_none() && library.find(&second).is_none());
            }
        }
    }

    #[test]
    fn approval_acknowledgements_resolve_only_the_clicked_request() {
        let mut core = core();
        core.dispatch(crate::Event::Account(crate::hub::In::Role { lead: false, others: false, open: vec![] }), &Default::default());
        for (seed, allow, name, confirmation) in [
            (3, true, "Laptop", "Device added"),
            (4, false, "Desktop", "Request declined"),
        ] {
            let id = [seed; 16];
            core.akey.view.requests = vec![request(seed, name, false), request(8, "Other device", false)];
            let action = if allow { "approve" } else { "refuse" };
            let effects = handle(&mut core, &format!("devices:request:{}:{action}", hex(&id)), Value::Click).unwrap();
            assert!(effects.contains(&Effect::Account(crate::hub::Out::Cmd(
                if allow { crate::hub::Cmd::Approve(id) } else { crate::hub::Cmd::Refuse(id) }
            ))));
            // The lead tracks the pending action until the keeper acknowledges it.
            let choice = if allow { "1" } else { "0" };
            core.setting_drafts.insert(format!("{ANSWER_PREFIX}{}", hex(&id)), format!("{choice}{name}"));
            assert!(on_request_frame(&mut core, &ref_keep::wire::FromKeeper::DeviceAck {
                id: [8; 16], why: ref_keep::wire::REASON_OK, left_ms: 0,
            }).is_empty());
            on_request_frame(&mut core, &ref_keep::wire::FromKeeper::DeviceAck {
                id, why: ref_keep::wire::REASON_OK, left_ms: 0,
            });
            assert_eq!(core.sync.toasts.items.last().unwrap().title, confirmation);
        }
    }

    #[test]
    fn clicking_an_ended_request_shows_a_dismissible_notice() {
        let mut core = core();
        let id = format!("devices:request:{}", hex(&[3; 16]));
        handle(&mut core, &format!("{id}:approve"), Value::Click);
        let row = request_alerts(&core).next().unwrap();
        assert!(matches!(&row.find(&format!("{id}:ended")).unwrap().widget,
            Widget::Text { text, .. } if text == "Request ended"));
        handle(&mut core, &format!("{id}:close"), Value::Click);
        assert!(request_alerts(&core).next().is_none());
    }

    #[test]
    fn stopping_online_saving_keeps_the_copy_until_explicit_delete() {
        use crate::panels::share::tests::{internet, keep_owner, kept, keeper_frame, put_tag, KB};
        use ref_keep::wire::{FromKeeper, State};
        let mut core = keep_owner();
        core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        kept(&mut core);

        toggle_saving_online(&mut core, KB);
        handle(&mut core, "devices:online-off:cancel", Value::Click);
        assert_eq!(core.dialog, Some(Panel::Share));
        assert!(devsync::saving_online(&core, KB));
        toggle_saving_online(&mut core, KB);
        internet(&mut core, false);
        assert!(matches!(build(&core).unwrap().find("devices:online-off:delete").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }));
        assert!(handle(&mut core, "devices:online-off:delete", Value::Click).unwrap().is_empty());
        let effects = handle(&mut core, "devices:online-off:keep", Value::Click).unwrap();
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Net(crate::net::Out::KeepSend { .. }))));
        assert!(crate::keep::is_kept(&core, KB) && crate::keep::pending_off(&core, KB).is_none());
        assert!(!devsync::saving_online(&core, KB));
        internet(&mut core, true);
        toggle_saving_online(&mut core, KB);
        assert!(devsync::saving_online(&core, KB) && crate::keep::is_kept(&core, KB));

        toggle_saving_online(&mut core, KB);
        let fx = handle(&mut core, "devices:online-off:delete", Value::Click).unwrap();
        let at = core.device.now_ms() + crate::keep::KEEP_OFF_RETENTION_MS;
        assert_eq!(crate::sync::config(&core, KB).again_ms, Some(at));
        assert!(build(&core).unwrap().find("devices:online-off:pending").is_some());
        keeper_frame(&mut core, FromKeeper::Ack {
            tag: put_tag(&fx), seq: 1,
            state: State { rev: 2, epoch: 1, snap_seq: 1, head_seq: 1, log_bytes: 0, blob_bytes: 0 },
        });
        assert!(settle(&mut core));
        assert!(!crate::keep::is_kept(&core, KB));
        assert_eq!(crate::sync::config(&core, KB).again_ms, Some(at));
        assert_eq!(toggle_saving_online(&mut core, KB), vec![Effect::View]);
        assert_eq!(devsync::online_word(&core, KB), Some(OnlineWord::Off));
        let question = build(&core).unwrap();
        assert!(question.find("devices:online-off:cooldown").is_some());
        assert!(matches!(&question.find("devices:online-off:cooldown").unwrap().widget,
            Widget::Text { text, .. } if !text.contains("1970-")));
        assert!(matches!(question.find("devices:online-off:enable").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
    }

    #[test]
    fn online_confirms_omit_choice_cards_and_use_tight_body_gap() {
        use crate::panels::share::tests::{keep_owner, kept, KB};
        let mut core = keep_owner();
        core.auth.user = Some(crate::auth::User { email: "owner@example.com".into(), ..Default::default() });
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        kept(&mut core);

        let body_gap = |tree: &Node| match tree.find("devices:online-off:body").unwrap().widget {
            Widget::Stack { gap } => gap,
            ref w => panic!("expected stack body, got {w:?}"),
        };

        // Two-choice Stop-saving dialog keeps card spacing.
        toggle_saving_online(&mut core, KB);
        let choices = build(&core).unwrap();
        assert!(choices.find("devices:online-off:keep-choice").is_some());
        assert!(choices.find("devices:online-off:delete-choice").is_some());
        assert_eq!(body_gap(&choices), theme::SPACE_12);

        // Delete-only one-step confirm has no choice cards, tight body gap, Ghost cancel + DangerQuiet delete.
        let _ = devsync::stop_saving_online(&mut core, KB);
        ask_delete_online(&mut core, KB);
        let del = build(&core).unwrap();
        assert!(matches!(&del.widget, Widget::Dialog { title } if title == "Delete the online copy?"));
        assert!(del.find("devices:online-off:keep-choice").is_none());
        assert!(del.find("devices:online-off:delete-choice").is_none());
        assert_eq!(body_gap(&del), theme::SPACE_6);
        assert!(matches!(del.find("devices:online-off:cancel").unwrap().widget,
            Widget::ActionButton { kind: ButtonKind::Ghost, .. }));
        assert!(matches!(del.find("devices:online-off:delete").unwrap().widget,
            Widget::ActionButton { kind: ButtonKind::DangerQuiet, .. }));

        // Enable/cooldown one-step confirm also uses tight body gap and no choice cards.
        open(&mut core, ONLINE_ENABLE);
        let enable = build(&core).unwrap();
        assert!(matches!(&enable.widget, Widget::Dialog { title } if title == "Save this board online?"));
        assert!(enable.find("devices:online-off:keep-choice").is_none());
        assert!(enable.find("devices:online-off:delete-choice").is_none());
        assert_eq!(body_gap(&enable), theme::SPACE_6);
    }

    #[test]
    fn the_recovery_code_shows_once_and_leaves_a_line_after_it_is_saved() {
        let mut core = core();
        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        let tree = recovery(&core).unwrap();
        let block = tree.find("devices:recovery:code").expect("one code block");
        assert_eq!(block.children.iter().filter(|c| c.id.starts_with("devices:recovery:line:")).count(), 4);
        let code = akey::recovery_code(&core).unwrap();
        // Copy keeps the lines and groups the dialog shows; the code field reads it back as is.
        let fx = handle(&mut core, "devices:recovery:copy", Value::Click).unwrap();
        let Some(Effect::Copy(copied)) = fx.first() else { panic!("copy") };
        assert_eq!(copied.lines().count(), 4);
        assert_eq!(copied.split_whitespace().collect::<String>(), code);
        // The text file carries the same lines.
        let fx = handle(&mut core, "devices:recovery:download", Value::Click).unwrap();
        let Some(Effect::SaveFile { name, bytes }) = fx.first() else { panic!("save") };
        assert!(name.ends_with(".txt"));
        assert!(String::from_utf8(bytes.clone()).unwrap().contains(copied.as_str()));
        show_recovery(&mut core);
        handle(&mut core, "devices:recovery:saved", Value::Click);
        assert!(akey::code_saved(&core) && core.dialog.is_none());
        show_recovery(&mut core);
        assert!(build(&core).is_some(), "Settings and the grid line can show it again");
    }

    #[test]
    fn the_add_dialog_opens_once_and_shows_done_after_success() {
        let mut core = with_state(KeyState::Asking { code: "81630722".into(), left_ms: 60_000 });
        assert!(settle(&mut core) && build(&core).is_some());
        close(&mut core);
        assert!(!settle(&mut core) && core.dialog.is_none(), "closed stays closed");
        open_add(&mut core);
        core.akey.view.state = KeyState::Ready;
        assert!(settle(&mut core));
        assert!(matches!(&build(&core).unwrap().find("devices:add:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Device added"));
        handle(&mut core, "devices:add", Value::Click);
        assert!(core.dialog.is_none());
    }
}
