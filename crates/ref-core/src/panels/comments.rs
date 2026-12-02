//! Item comments, priority highlights, replies, edits, and the grouped board comments list (`21-comments.html`).
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::settings;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, identity, modes, sync, theme};
use ref_editor::{Command, Kind, Node as BoardNode};
use serde::{Deserialize, Serialize};

pub(crate) const MODE_KEY: &str = ":comments:mode";
const PRIO_KEY: &str = ":comments:prio";
const DRAFT_PREFIX: &str = ":comments:draft:";
const EDIT_TARGET_KEY: &str = ":comments:editing";
const EDIT_DRAFT_PREFIX: &str = ":comments:edit:";
const REPLY_TARGET_KEY: &str = ":comments:replying";
const REPLY_DRAFT_PREFIX: &str = ":comments:reply:";

const PRIORITIES: [([u8; 4], &str, &str, BadgeTone); 4] = [
    ([217, 107, 104, 255], "#d96b68", tr_key("Critical"), BadgeTone::Danger),
    ([224, 169, 82, 255], "#e0a952", tr_key("Important"), BadgeTone::Warn),
    ([105, 190, 147, 255], "#69be93", tr_key("Nice to have"), BadgeTone::Live),
    ([116, 168, 232, 255], "#74a8e8", tr_key("Note"), BadgeTone::Neutral),
];

fn is_false(v: &bool) -> bool { !*v }

fn is_zero(v: &u64) -> bool { *v == 0 }

/// Fields a newer build wrote that this one does not know: kept so a rewrite here hands them back.
type Extra = serde_json::Map<String, serde_json::Value>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Thread {
    v: u8,
    highlight_on: bool,
    highlight_color: [u8; 4],
    entries: Vec<Entry>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Reply {
    id: String,
    author: String,
    /// Who wrote it (`google:<sub>` or `node:<key>`), empty in replies from before author ids.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    author_id: String,
    text: String,
    /// When it was posted, Unix milliseconds UTC. Old replies only hold a UTC clock in `when`.
    #[serde(default, skip_serializing_if = "is_zero")]
    at_ms: u64,
    /// The posted UTC clock `HH:MM`. Always written: builds before `at_ms` require the field (a
    /// thread without it fails to parse there) and show it as the time.
    #[serde(default)]
    when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    edited: bool,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    id: String,
    author: String,
    /// Who wrote it (`google:<sub>` or `node:<key>`), empty in entries from before author ids.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    author_id: String,
    text: String,
    color: [u8; 4],
    label: String,
    resolved: bool,
    /// When it was posted, Unix milliseconds UTC. Old entries only hold a UTC clock in `when`.
    #[serde(default, skip_serializing_if = "is_zero")]
    at_ms: u64,
    /// The posted UTC clock `HH:MM`. Always written: builds before `at_ms` require the field (a
    /// thread without it fails to parse there) and show it as the time.
    #[serde(default)]
    when: String,
    #[serde(default, skip_serializing_if = "is_false")]
    edited: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replies: Vec<Reply>,
    #[serde(flatten)]
    extra: Extra,
}

fn parse(raw: &str) -> Thread {
    let fallback = Thread {
        v: 1, highlight_on: true, highlight_color: PRIORITIES[1].0, entries: Vec::new(), extra: Extra::new(),
    };
    if let Some(json) = raw.strip_prefix("miref-comments:v1:") {
        serde_json::from_str(json).unwrap_or(fallback)
    } else if raw.trim().is_empty() {
        fallback
    } else {
        let mut thread = fallback;
        thread.entries.push(Entry {
            id: "legacy".into(),
            author: "Note".into(),
            author_id: String::new(),
            text: raw.into(),
            color: PRIORITIES[1].0,
            label: "Note".into(),
            resolved: false,
            at_ms: 0,
            when: String::new(),
            edited: false,
            replies: Vec::new(),
            extra: Extra::new(),
        });
        thread
    }
}

fn encode(thread: &Thread) -> String {
    if thread.entries.is_empty() {
        String::new()
    } else {
        format!("miref-comments:v1:{}", serde_json::to_string(thread).unwrap_or_default())
    }
}

/// Whether the comments panel is currently showing an item thread rather than the board list.
pub fn is_item_mode(core: &Core) -> bool {
    let mode = core.setting_drafts.get(MODE_KEY).map(String::as_str);
    mode != Some("board") && !core.selection.is_empty()
}

/// Node id of the reply composer of thread `key` (`comments:reply-draft:<key>`).
fn reply_draft_id(key: &str) -> String {
    format!("comments:reply-draft:{key}")
}

/// The composer a freshly opened item-comment panel will show, if it has one.
///
/// Opening the panel by click (selection toolbar, context menu) or by shortcut otherwise leaves
/// focus on the canvas, so the first keys ran canvas hotkeys instead of writing a comment
/// (QA 28/11). Replies take the same route through [`Effect::FocusUi`].
pub fn composer_focus(core: &Core) -> Option<String> {
    if !core.caps.comments || core.dialog != Some(Panel::Comments) || !is_item_mode(core) {
        return None;
    }
    // `build_item` only draws the card for exactly one selected item, and skips a locked thread.
    let [item_id] = core.selection.as_slice() else { return None };
    let item = core.board.as_ref()?.get(item_id)?;
    if item.locked || sync::read_only(core) {
        return None;
    }
    Some(format!("comments:draft:{item_id}"))
}

/// The priority picked for new comments on `target` (an item id or the board), kept apart per thread.
fn priority_index(core: &Core, target: &str, thread: Option<&Thread>) -> usize {
    if let Some(raw) = core.setting_drafts.get(&format!("{PRIO_KEY}:{target}"))
        && let Ok(idx) = raw.parse::<usize>()
        && idx < PRIORITIES.len()
    {
        return idx;
    }
    if let Some(t) = thread
        && let Some(pos) = PRIORITIES.iter().position(|(rgba, ..)| *rgba == t.highlight_color)
    {
        return pos;
    }
    if target == BOARD { 3 } else { 1 }
}

fn badge_tone_for(color: [u8; 4], label: &str) -> BadgeTone {
    if let Some((_, _, _, tone)) = PRIORITIES.iter().find(|(rgba, _, lbl, _)| *rgba == color || *lbl == label) {
        return *tone;
    }
    BadgeTone::Gold
}

/// The real name my entries are stored with: settings display name, else the signed-in name, else
/// this machine's name. Never "Me", which only means me on my own screen.
fn current_author(core: &Core) -> String {
    identity::author_name(core)
}

/// Stable id my entries are stored with, so "mine" never depends on a name two guests can share.
fn current_author_id(core: &Core) -> String {
    identity::author_id(core)
}

/// Whether the entry or reply at `key` (`target:entry[:reply]`) is mine: posted from this device.
fn is_own(core: &Core, key: &str, author_id: &str) -> bool {
    identity::is_mine(core, key, author_id)
}

/// Whose entry this is on my screen: "Me" for my own, else the name the author announced.
fn display_author(core: &Core, key: &str, author: &str, author_id: &str) -> String {
    if is_own(core, key, author_id) {
        return tr("Me").into_owned();
    }
    let trimmed = author.trim();
    if trimmed.is_empty() || identity::is_self_alias(trimmed) {
        // Old builds had every unsigned guest announce the literal "Me"/"You"; those entries carry
        // no id, so the only honest label is that they came from a guest.
        return tr("Guest").into_owned();
    }
    trimmed.to_owned()
}

fn item_kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Page => "tool-page.svg",
        Kind::Frame => "tool-frame.svg",
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed => "import-media.svg",
        Kind::Note => "tool-note.svg",
        Kind::Text => "tool-text.svg",
        Kind::Swatch => "tool-swatch.svg",
        Kind::Chip => "tool-chip.svg",
        Kind::Table => "tool-table.svg",
        Kind::Sticker => "tool-sticker.svg",
        Kind::Rectangle => "tool-rectangle.svg",
        Kind::Ellipse => "tool-ellipse.svg",
        Kind::Path => "tool-draw.svg",
        Kind::Connector => "tool-connector.svg",
    }
}

fn item_display_name(core: &Core, item: &BoardNode) -> String {
    if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)
        && let Some(file) = core.source_name(item)
    {
        return file.to_owned();
    }
    let trimmed = item.name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    if matches!(item.kind, Kind::Text | Kind::Note | Kind::Chip) {
        let first = item.text.trim().lines().next().unwrap_or("").trim();
        if !first.is_empty() {
            return first.chars().take(40).collect();
        }
    }
    match item.kind {
        Kind::Page => tr("Page"),
        Kind::Frame => tr("Frame"),
        Kind::Image => tr("Image"),
        Kind::Gif => std::borrow::Cow::Borrowed("GIF"),
        Kind::Video => tr("Video"),
        Kind::Embed => tr("Embed"),
        Kind::Note => tr("Sticky note"),
        Kind::Text => tr("Text"),
        Kind::Swatch => tr("Colour swatch"),
        Kind::Chip => tr("Tag chip"),
        Kind::Table => tr("Table"),
        Kind::Sticker => tr("Reaction sticker"),
        Kind::Rectangle => tr("Rectangle"),
        Kind::Ellipse => tr("Ellipse"),
        Kind::Path => tr("Drawing"),
        Kind::Connector => tr("Connector"),
    }
    .into_owned()
}

/// A clock time in this device's local time: `ms` is a Unix instant (UTC), `offset_ms` is local
/// minus UTC. Entries stay stored as UTC and are converted only here, when drawn.
fn local_clock(ms: i64, offset_ms: i64) -> String {
    let mins = ms.saturating_add(offset_ms).rem_euclid(86_400_000) / 60_000;
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

/// The UTC clock `HH:MM` of a Unix instant: the `when` field builds before `at_ms` read and show.
fn format_when(now_ms: u64) -> String {
    if now_ms == 0 {
        return String::new();
    }
    let mins = (now_ms / 60_000) % 1440;
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

/// Milliseconds after UTC midnight for a stored `HH:MM` clock, when it parses as one.
fn clock_ms(when: &str) -> Option<i64> {
    let (hours, mins) = when.trim().split_once(':')?;
    let (hours, mins): (i64, i64) = (hours.parse().ok()?, mins.parse().ok()?);
    if !(0..24).contains(&hours) || !(0..60).contains(&mins) {
        return None;
    }
    Some((hours * 60 + mins) * 60_000)
}

/// The clock shown on an entry: the local time of the posted instant. Entries from before `at_ms`
/// stored only a UTC `HH:MM`, shifted by today's offset so they read local too.
fn entry_time(core: &Core, at_ms: u64, when: &str) -> String {
    let offset = core.device.utc_offset_ms();
    if at_ms > 0 {
        return local_clock(at_ms as i64, offset);
    }
    match clock_ms(when) {
        Some(utc_ms) => local_clock(utc_ms, offset),
        None => when.to_owned(),
    }
}

fn priority_row(target_id: &str, active: usize, disabled: bool) -> Node {
    let dots: Vec<Node> = PRIORITIES
        .iter()
        .enumerate()
        .map(|(i, &(_, hex, name, _))| {
            Node::leaf(
                format!("comments:prio:{target_id}:{i}"),
                Widget::Button {
                    label: tr_str(name).into_owned(),
                    icon: None,
                    shortcut: None,
                    selected: i == active,
                    disabled,
                    danger: false,
                    swatch: Some(hex.into()),
                },
            )
        })
        .collect();
    Node::with(
        "comments:prio:row",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf("comments:prio:lbl", Widget::Text { text: tr("Priority").into_owned(), tone: Tone::Muted }),
            Node::with("comments:prio:dots", Widget::Row { gap: theme::SPACE_6 }, dots),
            Node::leaf(
                "comments:prio:name",
                Widget::Text { text: tr_str(PRIORITIES[active].2).into_owned(), tone: Tone::Normal },
            ),
        ],
    )
}

fn reply_row(core: &Core, key: &str, reply: &Reply, locked: bool) -> Node {
    let rkey = format!("{key}:{}", reply.id);
    let own = is_own(core, &rkey, &reply.author_id);
    let editing = core.setting_drafts.get(EDIT_TARGET_KEY).map(String::as_str) == Some(rkey.as_str());
    let mut meta = Vec::new();
    if reply.edited {
        meta.push(Node::leaf(
            format!("comments:reply:edited:{rkey}"),
            Widget::Text { text: tr("Edited").into_owned(), tone: Tone::Muted },
        ));
    }
    let when = entry_time(core, reply.at_ms, &reply.when);
    if !when.is_empty() {
        meta.push(Node::leaf(
            format!("comments:reply:when:{rkey}"),
            Widget::Text { text: when, tone: Tone::Muted },
        ));
    }
    let head = Node::with(
        format!("comments:reply:head:{rkey}"),
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                format!("comments:reply:author:{rkey}"),
                Widget::Text { text: display_author(core, &rkey, &reply.author, &reply.author_id), tone: Tone::Normal },
            ),
            Node::with(format!("comments:reply:meta:{rkey}"), Widget::Row { gap: theme::SPACE_6 }, meta),
        ],
    );
    let mut parts = vec![head];
    if editing && own && !locked {
        let draft = core
            .setting_drafts
            .get(&format!("{EDIT_DRAFT_PREFIX}{rkey}"))
            .cloned()
            .unwrap_or_else(|| reply.text.clone());
        let has_text = !draft.trim().is_empty();
        let sc = crate::keys::display_for("mod+enter", core.platform);
        parts.push(Node::with(
            format!("comments:reply-edit-box:{rkey}"),
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    format!("comments:reply-edit-draft:{rkey}"),
                    Widget::Field {
                        label: String::new(),
                        value: draft,
                        placeholder: trf("Edit reply… ({key} to save)", &[("key", &sc)]),
                        max_len: 2000,
                        error: String::new(),
                        disabled: false,
                    },
                ),
                Node::with(
                    format!("comments:reply-edit-actions:{rkey}"),
                    Widget::Row { gap: theme::SPACE_4 },
                    vec![
                        Node::leaf(
                            format!("comments:reply-edit-save:{rkey}"),
                            Widget::ActionButton {
                                label: tr("Save").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: if has_text { ButtonKind::Gold } else { ButtonKind::Surface },
                                disabled: !has_text,
                            },
                        ),
                        Node::leaf(
                            format!("comments:reply-edit-cancel:{rkey}"),
                            Widget::ActionButton {
                                label: tr("Cancel").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Ghost,
                                disabled: false,
                            },
                        ),
                    ],
                ),
            ],
        ));
    } else {
        parts.push(Node::leaf(
            format!("comments:reply:body:{rkey}"),
            Widget::Text { text: reply.text.clone(), tone: Tone::Normal },
        ));
        if !locked && own {
            let mut action_btns = Vec::new();
            action_btns.push(Node::leaf(
                format!("comments:reply-edit-open:{rkey}"),
                Widget::ActionButton {
                    label: tr("Edit").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Ghost,
                    disabled: false,
                },
            ));
            action_btns.push(Node::leaf(
                format!("comments:reply-delete:{rkey}"),
                Widget::ActionButton {
                    label: tr("Delete").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::DangerQuiet,
                    disabled: false,
                },
            ));
            parts.push(Node::with(
                format!("comments:reply:actions:{rkey}"),
                Widget::Row { gap: theme::SPACE_4 },
                action_btns,
            ));
        }
    }
    Node::with(format!("comments:reply:{rkey}"), Widget::Stack { gap: theme::SPACE_4 }, parts)
}

fn entry_card(core: &Core, item_id: &str, entry: &Entry, locked: bool) -> Node {
    let state_tag = if entry.resolved { "resolved" } else { "open" };
    let key = format!("{item_id}:{}", entry.id);
    let own = is_own(core, &key, &entry.author_id);
    let editing = core.setting_drafts.get(EDIT_TARGET_KEY).map(String::as_str) == Some(key.as_str());
    let replying = core.setting_drafts.get(REPLY_TARGET_KEY).map(String::as_str) == Some(key.as_str());
    let head = Node::with(
        format!("comments:entry:head:{key}"),
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::with(
                format!("comments:entry:who:{key}"),
                Widget::Row { gap: theme::SPACE_6 },
                vec![
                    Node::leaf(
                        format!("comments:entry:author:{key}"),
                        Widget::Text {
                            text: display_author(core, &key, &entry.author, &entry.author_id),
                            tone: Tone::Normal,
                        },
                    ),
                ],
            ),
            Node::with(
                format!("comments:entry:meta:{key}"),
                Widget::Row { gap: theme::SPACE_8 },
                {
                    let mut meta = vec![Node::leaf(
                        format!("comments:entry:prio:{key}"),
                        Widget::Badge {
                            label: tr_str(&entry.label).into_owned(),
                            tone: badge_tone_for(entry.color, &entry.label),
                            icon: None,
                            dot: true,
                        },
                    )];
                    if entry.edited {
                        meta.push(Node::leaf(
                            format!("comments:entry:edited:{key}"),
                            Widget::Text { text: tr("Edited").into_owned(), tone: Tone::Muted },
                        ));
                    }
                    let when = entry_time(core, entry.at_ms, &entry.when);
                    if !when.is_empty() {
                        meta.push(Node::leaf(
                            format!("comments:entry:when:{key}"),
                            Widget::Text { text: when, tone: Tone::Muted },
                        ));
                    }
                    meta
                },
            ),
        ],
    );
    let mut action_btns = vec![
        Node::leaf(
            format!("comments:resolve:{key}"),
            Widget::ActionButton {
                label: if entry.resolved { tr("Reopen") } else { tr("Resolve") }.into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: locked,
            },
        ),
        Node::leaf(
            format!("comments:reply-open:{key}"),
            Widget::ActionButton {
                label: tr("Reply").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: locked,
            },
        ),
    ];
    if own && !locked {
        action_btns.push(Node::leaf(
            format!("comments:edit-open:{key}"),
            Widget::ActionButton {
                label: tr("Edit").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: false,
            },
        ));
        action_btns.push(Node::leaf(
            format!("comments:delete:{key}"),
            Widget::ActionButton {
                label: tr("Delete").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::DangerQuiet,
                disabled: false,
            },
        ));
    }
    let actions = Node::with(
        format!("comments:entry:actions:{key}"),
        Widget::Row { gap: theme::SPACE_4 },
        action_btns,
    );
    let mut card_children = vec![head];
    if editing && own && !locked {
        let draft = core
            .setting_drafts
            .get(&format!("{EDIT_DRAFT_PREFIX}{key}"))
            .cloned()
            .unwrap_or_else(|| entry.text.clone());
        let has_text = !draft.trim().is_empty();
        let sc = crate::keys::display_for("mod+enter", core.platform);
        card_children.push(Node::with(
            format!("comments:edit-box:{key}"),
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    format!("comments:edit-draft:{key}"),
                    Widget::Field {
                        label: String::new(),
                        value: draft,
                        placeholder: trf("Edit comment… ({key} to save)", &[("key", &sc)]),
                        max_len: 2000,
                        error: String::new(),
                        disabled: false,
                    },
                ),
                Node::with(
                    format!("comments:edit-actions:{key}"),
                    Widget::Row { gap: theme::SPACE_4 },
                    vec![
                        Node::leaf(
                            format!("comments:edit-save:{key}"),
                            Widget::ActionButton {
                                label: tr("Save").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: if has_text { ButtonKind::Gold } else { ButtonKind::Surface },
                                disabled: !has_text,
                            },
                        ),
                        Node::leaf(
                            format!("comments:edit-cancel:{key}"),
                            Widget::ActionButton {
                                label: tr("Cancel").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Ghost,
                                disabled: false,
                            },
                        ),
                    ],
                ),
            ],
        ));
    } else {
        card_children.push(Node::leaf(
            format!("comments:entry:body:{key}"),
            Widget::Text { text: entry.text.clone(), tone: Tone::Normal },
        ));
    }
    if !entry.replies.is_empty() {
        let reply_nodes: Vec<Node> = entry
            .replies
            .iter()
            .map(|r| reply_row(core, &key, r, locked))
            .collect();
        card_children.push(Node::with(
            format!("comments:replies:{key}"),
            Widget::Stack { gap: theme::SPACE_6 },
            reply_nodes,
        ));
    }
    if replying && !locked {
        let draft = core
            .setting_drafts
            .get(&format!("{REPLY_DRAFT_PREFIX}{key}"))
            .cloned()
            .unwrap_or_default();
        let has_text = !draft.trim().is_empty();
        let sc = crate::keys::display_for("mod+enter", core.platform);
        card_children.push(Node::with(
            format!("comments:reply-box:{key}"),
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    format!("comments:reply-draft:{key}"),
                    Widget::Field {
                        label: String::new(),
                        value: draft,
                        placeholder: trf("Write a reply… ({key} to post)", &[("key", &sc)]),
                        max_len: 2000,
                        error: String::new(),
                        disabled: false,
                    },
                ),
                Node::with(
                    format!("comments:reply-actions:{key}"),
                    Widget::Row { gap: theme::SPACE_4 },
                    vec![
                        Node::leaf(
                            format!("comments:reply-post:{key}"),
                            Widget::ActionButton {
                                label: tr("Reply").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: if has_text { ButtonKind::Gold } else { ButtonKind::Surface },
                                disabled: !has_text,
                            },
                        ),
                        Node::leaf(
                            format!("comments:reply-cancel:{key}"),
                            Widget::ActionButton {
                                label: tr("Cancel").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Ghost,
                                disabled: false,
                            },
                        ),
                    ],
                ),
            ],
        ));
    }
    card_children.push(actions);
    Node::with(
        format!("comments:entry:{state_tag}:{key}"),
        Widget::Stack { gap: theme::SPACE_6 },
        card_children,
    )
}

fn composer(core: &Core, target_id: Option<&str>, locked: bool) -> Node {
    let key = target_id.map(|id| format!("{DRAFT_PREFIX}{id}")).unwrap_or_default();
    let draft = if target_id.is_some() {
        core.setting_drafts.get(&key).cloned().unwrap_or_default()
    } else {
        String::new()
    };
    let disabled = target_id.is_none() || locked;
    let id_suffix = target_id.unwrap_or("none");
    let has_text = !draft.trim().is_empty();
    let placeholder = if locked {
        tr("Component is locked").into_owned()
    } else {
        let sc = crate::keys::display_for("mod+enter", core.platform);
        trf("Leave a thought… ({key} to post)", &[("key", &sc)])
    };
    Node::with(
        "comments:compose",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                format!("comments:draft:{id_suffix}"),
                Widget::Field {
                    label: String::new(),
                    value: draft,
                    placeholder,
                    max_len: 2000,
                    error: String::new(),
                    disabled,
                },
            ),
            Node::leaf(
                format!("comments:post:{id_suffix}"),
                Widget::ActionButton {
                    label: tr("Post comment").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: if has_text && !disabled { ButtonKind::Gold } else { ButtonKind::Surface },
                    disabled: disabled || !has_text,
                },
            ),
        ],
    )
}

/// Whether a comment thread has an entry nobody resolved yet.
pub fn has_open(raw: &str) -> bool {
    parse(raw).entries.iter().any(|e| !e.resolved)
}

/// Whether the board or any item on it has an unresolved comment (drives the top-bar unread dot).
pub fn board_has_open(board: &crate::doc::Board) -> bool {
    has_open(board.comment()) || board.items().iter().any(|item| has_open(&item.comment))
}

/// A commented item with its highlight on, placed on screen (`21-comments`: ring, priority chip, count pin).
#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    /// Screen rectangle `[x, y, w, h]` around the item.
    pub rect: [f64; 4],
    /// Ring and chip dot colour, 0xRRGGBBAA.
    pub color: u32,
    /// Priority name in the chip.
    pub label: String,
    /// Number of comments in the thread.
    pub count: usize,
}

impl Core {
    /// Highlight rings of the commented items on the open board.
    pub fn comment_highlights(&self) -> Vec<Highlight> {
        if self.waiting_for_access() { return Vec::new(); }
        let Some(board) = self.board.as_ref() else { return Vec::new() };
        // Studio draws them while "Show comments" is on, never over other apps in overlay mode.
        let shown = !matches!(self.settings.get("showComments"), Some(settings::Value::Bool(false)));
        if !shown || self.modes.overlay { return Vec::new(); }
        board.items().iter().filter_map(|item| {
            if !self.modes.shows(item) { return None; }
            let thread = parse(&item.comment);
            if !thread.highlight_on || thread.entries.is_empty() { return None; }
            let [r, g, b, a] = thread.highlight_color;
            let label = PRIORITIES.iter().find(|p| p.0 == thread.highlight_color).map_or("Note", |p| p.2);
            Some(Highlight { rect: self.screen_rect(item), color: u32::from_be_bytes([r, g, b, a]), label: tr_str(label).into_owned(), count: thread.entries.len() })
        }).collect()
    }

    /// Screen rectangle `[x, y, w, h]` around an item as drawn (keep-size items at their screen size).
    pub fn screen_rect(&self, item: &ref_editor::Node) -> [f64; 4] {
        let cam = self.shown_camera();
        cam.rect_to_screen(crate::arrange::bounds(&crate::text::on_screen(item, cam.zoom)))
    }
}

/// Target id of the board-level thread in node ids (`comments:post:@board`).
const BOARD: &str = "@board";

/// Build the floating card with the selected item's thread (`21-comments`: beside the item).
pub fn build_item(core: &Core) -> Option<Node> {
    if !core.caps.comments || core.dialog != Some(Panel::Comments) || !is_item_mode(core) {
        return None;
    }
    let board = core.board.as_ref()?;
    let read_only = sync::read_only(core);
    let [item_id] = core.selection.as_slice() else { return None };
    let item = board.get(item_id)?;
    {
        let thread = parse(&item.comment);
        let locked = item.locked || read_only;
        let prio = priority_index(core, item_id, Some(&thread));
        let count_s = thread.entries.len().to_string();
        let mut children = vec![
            Node::leaf(
                "comments:title",
                Widget::Text { text: trf("Item comments ({count})", &[("count", &count_s)]), tone: Tone::Normal },
            ),
            Node::leaf(
                format!("comments:highlight:{item_id}"),
                Widget::Toggle {
                    label: tr("Highlight component").into_owned(),
                    value: thread.highlight_on,
                    disabled: locked,
                },
            ),
            priority_row(item_id, prio, locked),
        ];
        let mut cards: Vec<Node> = thread.entries.iter().map(|e| entry_card(core, item_id, e, locked)).collect();
        if cards.is_empty() {
            cards.push(Node::leaf(
                "comments:empty",
                Widget::Text { text: tr("No comments yet. Add feedback below.").into_owned(), tone: Tone::Muted },
            ));
        }
        children.push(Node::with("comments:list", Widget::Stack { gap: theme::SPACE_8 }, cards));
        children.push(composer(core, Some(item_id), locked));

        Some(Node::with("comments", Widget::Stack { gap: theme::SPACE_10 }, children))
    }
}

/// Build the docked panel with the board's own thread (`Board::comment`) and items that have comments,
/// grouped by item so clicking an item focuses it (`21-comments`).
pub fn build(core: &Core) -> Option<Node> {
    if !core.caps.comments || core.dialog != Some(Panel::Comments) {
        return None;
    }
    let board = core.board.as_ref()?;
    let read_only = sync::read_only(core);
    let thread = parse(board.comment());
    let prio = priority_index(core, BOARD, None);
    let board_count_s = thread.entries.len().to_string();
    let mut children = vec![
        Node::leaf(
            "comments:title",
            Widget::Text { text: trf("Board comments ({count})", &[("count", &board_count_s)]), tone: Tone::Normal },
        ),
        priority_row(BOARD, prio, read_only),
    ];
    let mut list: Vec<Node> = thread.entries.iter().map(|entry| entry_card(core, BOARD, entry, read_only)).collect();

    let mut commented_items: Vec<(&BoardNode, Thread)> = board
        .items()
        .into_iter()
        .filter_map(|item| {
            let t = parse(&item.comment);
            (!t.entries.is_empty()).then_some((item, t))
        })
        .collect();
    commented_items.sort_by(|(a, ta), (b, tb)| {
        let a_open = ta.entries.iter().any(|e| !e.resolved);
        let b_open = tb.entries.iter().any(|e| !e.resolved);
        b_open
            .cmp(&a_open)
            .then_with(|| a.y.total_cmp(&b.y))
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.id.cmp(&b.id))
    });

    if !commented_items.is_empty() {
        let total_item_comments: usize = commented_items.iter().map(|(_, t)| t.entries.len()).sum();
        if !list.is_empty() {
            list.push(Node::leaf("comments:items:sep", Widget::Divider));
        }
        let item_count_s = total_item_comments.to_string();
        list.push(Node::leaf(
            "comments:items:head",
            Widget::Text { text: trf("Item comments ({count})", &[("count", &item_count_s)]), tone: Tone::Muted },
        ));
        for (item, item_thread) in commented_items {
            let item_locked = item.locked || read_only;
            let mut group_children = vec![Node::leaf(
                format!("comments:board:{}", item.id),
                Widget::Button {
                    label: item_display_name(core, item),
                    icon: Some(item_kind_icon(item.kind).into()),
                    shortcut: Some(item_thread.entries.len().to_string()),
                    selected: core.selection.contains(&item.id),
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            )];
            for entry in &item_thread.entries {
                group_children.push(entry_card(core, &item.id, entry, item_locked));
            }
            list.push(Node::with(
                format!("comments:item-group:{}", item.id),
                Widget::Stack { gap: theme::SPACE_6 },
                group_children,
            ));
        }
    }

    if list.is_empty() {
        list.push(Node::leaf(
            "comments:empty",
            Widget::Text { text: tr("No comments yet. Add feedback below.").into_owned(), tone: Tone::Muted },
        ));
    }
    children.push(Node::with("comments:list", Widget::Stack { gap: theme::SPACE_10 }, list));
    children.push(composer(core, Some(BOARD), read_only));
    Some(Node::with("comments", Widget::Stack { gap: theme::SPACE_10 }, children))
}

/// Handle a key press inside a Comments composer, reply, or edit field (`⌘Enter` submits, `Esc` cancels).
pub fn handle_key(core: &mut Core, id: &str, chord: &crate::keys::Chord, text: String) -> Vec<Effect> {
    if let Some(target_id) = id.strip_prefix("comments:draft:")
        && crate::keys::is_submit_chord(chord)
    {
        let key = format!("{DRAFT_PREFIX}{target_id}");
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || target_id == "none" {
            return Vec::new();
        }
        let mut effects = post_entry(core, target_id, trimmed);
        if effects.is_empty() {
            // The board is read-only or the item is locked: nothing was posted, so keep the text.
            return effects;
        }
        core.setting_drafts.remove(&key);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if let Some(key) = id.strip_prefix("comments:edit-draft:") {
        if crate::keys::is_cancel_chord(chord) {
            clear_edit(core, key);
            return vec![Effect::View];
        }
        if crate::keys::is_submit_chord(chord) {
            core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{key}"), text);
            return save_entry_edit(core, key);
        }
    }
    if let Some(key) = id.strip_prefix("comments:reply-draft:") {
        if crate::keys::is_cancel_chord(chord) {
            clear_reply(core, key);
            return vec![Effect::View];
        }
        if crate::keys::is_submit_chord(chord) {
            core.setting_drafts.insert(format!("{REPLY_DRAFT_PREFIX}{key}"), text);
            return post_reply(core, key);
        }
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-edit-draft:") {
        if crate::keys::is_cancel_chord(chord) {
            clear_edit(core, rkey);
            return vec![Effect::View];
        }
        if crate::keys::is_submit_chord(chord) {
            core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{rkey}"), text);
            return save_reply_edit(core, rkey);
        }
    }
    Vec::new()
}

/// Commit an item comment, reply, edit, highlight toggle, priority selection, resolve/reopen, delete, or item focus.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if matches!(id, "comments" | "comments:close") && matches!(value, Value::Click) {
        if core.dialog == Some(Panel::Comments) {
            core.dialog = None;
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if id == "comments:item-close" && matches!(value, Value::Click) {
        if core.dialog == Some(Panel::Comments) && is_item_mode(core) {
            core.setting_drafts.insert(MODE_KEY.into(), "board".into());
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if let Some(item_id) = id.strip_prefix("comments:board:")
        && matches!(value, Value::Click | Value::DoubleClick)
    {
        if core.board.as_ref().and_then(|b| b.get(item_id)).is_none() {
            return Vec::new();
        }
        core.selection = vec![item_id.into()];
        core.setting_drafts.insert(MODE_KEY.into(), "item".into());
        let mut effects = vec![Effect::Selection];
        effects.extend(modes::fit(core, true));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if let Some(rest) = id.strip_prefix("comments:prio:")
        && matches!(value, Value::Click)
        && let Some((target_id, idx_raw)) = rest.rsplit_once(':')
        && let Ok(idx) = idx_raw.parse::<usize>()
        && idx < PRIORITIES.len()
    {
        core.setting_drafts.insert(format!("{PRIO_KEY}:{target_id}"), idx.to_string());
        let color = PRIORITIES[idx].0;
        if target_id != BOARD {
            let has_entries = core
                .board
                .as_ref()
                .and_then(|b| b.get(target_id))
                .is_some_and(|n| !parse(&n.comment).entries.is_empty());
            if has_entries {
                return comment_put(core, target_id, |t| t.highlight_color = color);
            }
        }
        return vec![Effect::View];
    }
    if let Some(item_id) = id.strip_prefix("comments:draft:")
        && let Value::Text(ref text) = value
    {
        let key = format!("{DRAFT_PREFIX}{item_id}");
        if text.is_empty() {
            core.setting_drafts.remove(&key);
        } else {
            core.setting_drafts.insert(key, text.clone());
        }
        return vec![Effect::View];
    }
    if let Some(item_id) = id.strip_prefix("comments:post:")
        && matches!(value, Value::Click)
    {
        let key = format!("{DRAFT_PREFIX}{item_id}");
        let text = core.setting_drafts.get(&key).cloned().unwrap_or_default();
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || item_id == "none" {
            return Vec::new();
        }
        let effects = post_entry(core, item_id, trimmed);
        if effects.is_empty() {
            // Read-only board or locked item: nothing was posted, so keep the composed text.
            return effects;
        }
        core.setting_drafts.remove(&key);
        return effects;
    }
    if let Some(item_id) = id.strip_prefix("comments:text:")
        && let Value::Text(text) = value
    {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            return Vec::new();
        }
        core.setting_drafts.remove(&format!("{DRAFT_PREFIX}{item_id}"));
        return post_entry(core, item_id, trimmed);
    }
    if let Some(key) = id.strip_prefix("comments:edit-open:")
        && matches!(value, Value::Click)
        && let Some((target_id, entry_id)) = key.rsplit_once(':')
    {
        if let Some(entry_text) = find_own_entry_text(core, target_id, entry_id) {
            core.setting_drafts.insert(EDIT_TARGET_KEY.into(), key.into());
            core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{key}"), entry_text);
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if let Some(key) = id.strip_prefix("comments:edit-draft:")
        && let Value::Text(text) = value
    {
        core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{key}"), text);
        return vec![Effect::View];
    }
    if let Some(key) = id.strip_prefix("comments:edit-save:")
        && matches!(value, Value::Click)
    {
        return save_entry_edit(core, key);
    }
    if let Some(key) = id.strip_prefix("comments:edit-cancel:")
        && matches!(value, Value::Click)
    {
        clear_edit(core, key);
        return vec![Effect::View];
    }
    if let Some(key) = id.strip_prefix("comments:reply-open:")
        && matches!(value, Value::Click)
    {
        if core.setting_drafts.get(REPLY_TARGET_KEY).map(String::as_str) == Some(key) {
            clear_reply(core, key);
            return vec![Effect::View];
        }
        core.setting_drafts.insert(REPLY_TARGET_KEY.into(), key.into());
        // Reply opens the box *and* puts the caret in it. The click leaves focus on the canvas
        // otherwise, so the first keys ran canvas hotkeys (QA 28/11, Mac + Windows).
        return vec![Effect::FocusUi(Some(reply_draft_id(key))), Effect::View];
    }
    if let Some(key) = id.strip_prefix("comments:reply-draft:")
        && let Value::Text(text) = value
    {
        let draft_key = format!("{REPLY_DRAFT_PREFIX}{key}");
        if text.is_empty() {
            core.setting_drafts.remove(&draft_key);
        } else {
            core.setting_drafts.insert(draft_key, text);
        }
        return vec![Effect::View];
    }
    if let Some(key) = id.strip_prefix("comments:reply-post:")
        && matches!(value, Value::Click)
    {
        return post_reply(core, key);
    }
    if let Some(key) = id.strip_prefix("comments:reply-cancel:")
        && matches!(value, Value::Click)
    {
        clear_reply(core, key);
        return vec![Effect::View];
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-edit-open:")
        && matches!(value, Value::Click)
        && let Some((target_id, entry_id, reply_id)) = split_reply_key(rkey)
    {
        if let Some(reply_text) = find_own_reply_text(core, target_id, entry_id, reply_id) {
            core.setting_drafts.insert(EDIT_TARGET_KEY.into(), rkey.into());
            core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{rkey}"), reply_text);
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-edit-draft:")
        && let Value::Text(text) = value
    {
        core.setting_drafts.insert(format!("{EDIT_DRAFT_PREFIX}{rkey}"), text);
        return vec![Effect::View];
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-edit-save:")
        && matches!(value, Value::Click)
    {
        return save_reply_edit(core, rkey);
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-edit-cancel:")
        && matches!(value, Value::Click)
    {
        clear_edit(core, rkey);
        return vec![Effect::View];
    }
    if let Some(rkey) = id.strip_prefix("comments:reply-delete:")
        && matches!(value, Value::Click)
        && let Some((target_id, entry_id, reply_id)) = split_reply_key(rkey)
    {
        if find_own_reply_text(core, target_id, entry_id, reply_id).is_none() {
            return Vec::new();
        }
        clear_edit(core, rkey);
        let entry_id = entry_id.to_owned();
        let reply_id = reply_id.to_owned();
        return comment_put(core, target_id, |t| {
            if let Some(entry) = t.entries.iter_mut().find(|e| e.id == entry_id) {
                entry.replies.retain(|r| r.id != reply_id);
            }
        });
    }
    if let Some(item_id) = id.strip_prefix("comments:highlight:")
        && let Value::Bool(on) = value
    {
        return comment_put(core, item_id, |t| t.highlight_on = on);
    }
    if let Some(rest) = id.strip_prefix("comments:resolve:")
        && matches!(value, Value::Click)
        && let Some((item_id, entry_id)) = rest.rsplit_once(':')
    {
        return comment_put(core, item_id, |t| {
            if let Some(entry) = t.entries.iter_mut().find(|e| e.id == entry_id) {
                entry.resolved = !entry.resolved;
            }
        });
    }
    if let Some(rest) = id.strip_prefix("comments:delete:")
        && matches!(value, Value::Click)
        && let Some((item_id, entry_id)) = rest.rsplit_once(':')
    {
        if find_own_entry_text(core, item_id, entry_id).is_none() {
            return Vec::new();
        }
        clear_edit(core, rest);
        clear_reply(core, rest);
        return comment_put(core, item_id, |t| {
            t.entries.retain(|e| e.id != entry_id);
        });
    }
    Vec::new()
}

fn split_reply_key(rkey: &str) -> Option<(&str, &str, &str)> {
    let (prefix, reply_id) = rkey.rsplit_once(':')?;
    let (target_id, entry_id) = prefix.rsplit_once(':')?;
    Some((target_id, entry_id, reply_id))
}

fn read_thread(core: &Core, target_id: &str) -> Option<Thread> {
    let board = core.board.as_ref()?;
    if target_id == BOARD {
        Some(parse(board.comment()))
    } else {
        board.get(target_id).map(|n| parse(&n.comment))
    }
}

fn find_own_entry_text(core: &Core, target_id: &str, entry_id: &str) -> Option<String> {
    let thread = read_thread(core, target_id)?;
    let entry = thread.entries.iter().find(|e| e.id == entry_id)?;
    is_own(core, &format!("{target_id}:{entry_id}"), &entry.author_id).then(|| entry.text.clone())
}

fn find_own_reply_text(core: &Core, target_id: &str, entry_id: &str, reply_id: &str) -> Option<String> {
    let thread = read_thread(core, target_id)?;
    let entry = thread.entries.iter().find(|e| e.id == entry_id)?;
    let reply = entry.replies.iter().find(|r| r.id == reply_id)?;
    is_own(core, &format!("{target_id}:{entry_id}:{reply_id}"), &reply.author_id).then(|| reply.text.clone())
}

fn clear_edit(core: &mut Core, key: &str) {
    if core.setting_drafts.get(EDIT_TARGET_KEY).map(String::as_str) == Some(key) {
        core.setting_drafts.remove(EDIT_TARGET_KEY);
    }
    core.setting_drafts.remove(&format!("{EDIT_DRAFT_PREFIX}{key}"));
}

fn clear_reply(core: &mut Core, key: &str) {
    if core.setting_drafts.get(REPLY_TARGET_KEY).map(String::as_str) == Some(key) {
        core.setting_drafts.remove(REPLY_TARGET_KEY);
    }
    core.setting_drafts.remove(&format!("{REPLY_DRAFT_PREFIX}{key}"));
}

fn save_entry_edit(core: &mut Core, key: &str) -> Vec<Effect> {
    let Some((target_id, entry_id)) = key.rsplit_once(':') else { return Vec::new() };
    let draft = core
        .setting_drafts
        .get(&format!("{EDIT_DRAFT_PREFIX}{key}"))
        .cloned()
        .unwrap_or_default();
    let trimmed = draft.trim().to_owned();
    if trimmed.is_empty() || find_own_entry_text(core, target_id, entry_id).is_none() {
        return Vec::new();
    }
    let mut updated = false;
    let entry_id = entry_id.to_owned();
    let mut effects = comment_put(core, target_id, |t| {
        if let Some(entry) = t.entries.iter_mut().find(|e| e.id == entry_id) {
            if entry.text != trimmed {
                entry.text = trimmed;
                entry.edited = true;
            }
            updated = true;
        }
    });
    if updated {
        clear_edit(core, key);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    }
    effects
}

fn post_reply(core: &mut Core, key: &str) -> Vec<Effect> {
    let Some((target_id, entry_id)) = key.rsplit_once(':') else { return Vec::new() };
    let draft = core
        .setting_drafts
        .get(&format!("{REPLY_DRAFT_PREFIX}{key}"))
        .cloned()
        .unwrap_or_default();
    let trimmed = draft.trim().to_owned();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let author = current_author(core);
    let author_id = current_author_id(core);
    let now_ms = core.device.now_ms();
    let entry_id = entry_id.to_owned();
    let mut posted = None;
    let mut effects = comment_put(core, target_id, |t| {
        if let Some(entry) = t.entries.iter_mut().find(|e| e.id == entry_id) {
            let reply_id = format!("r-{now_ms}-{}", entry.replies.len() + 1);
            posted = Some(reply_id.clone());
            entry.replies.push(Reply {
                id: reply_id,
                author,
                author_id,
                text: trimmed,
                at_ms: now_ms,
                when: format_when(now_ms),
                edited: false,
                extra: Extra::new(),
            });
        }
    });
    // Record ownership only when the commit really landed (read-only or locked boards reject it).
    if let Some(reply_id) = posted.filter(|r| committed_thread(core, target_id)
        .is_some_and(|t| t.entries.iter().any(|e| e.replies.iter().any(|x| &x.id == r))))
    {
        identity::remember_mine(core, &format!("{key}:{reply_id}"));
        clear_reply(core, key);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    }
    effects
}

fn save_reply_edit(core: &mut Core, rkey: &str) -> Vec<Effect> {
    let Some((target_id, entry_id, reply_id)) = split_reply_key(rkey) else { return Vec::new() };
    let draft = core
        .setting_drafts
        .get(&format!("{EDIT_DRAFT_PREFIX}{rkey}"))
        .cloned()
        .unwrap_or_default();
    let trimmed = draft.trim().to_owned();
    if trimmed.is_empty() || find_own_reply_text(core, target_id, entry_id, reply_id).is_none() {
        return Vec::new();
    }
    let entry_id = entry_id.to_owned();
    let reply_id = reply_id.to_owned();
    let mut updated = false;
    let mut effects = comment_put(core, target_id, |t| {
        if let Some(entry) = t.entries.iter_mut().find(|e| e.id == entry_id)
            && let Some(reply) = entry.replies.iter_mut().find(|r| r.id == reply_id)
        {
            if reply.text != trimmed {
                reply.text = trimmed;
                reply.edited = true;
            }
            updated = true;
        }
    });
    if updated {
        clear_edit(core, rkey);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    }
    effects
}

fn post_entry(core: &mut Core, item_id: &str, text: String) -> Vec<Effect> {
    let thread = (item_id != BOARD).then(|| core.board.as_ref().and_then(|b| b.get(item_id)).map(|n| parse(&n.comment))).flatten();
    let prio = priority_index(core, item_id, thread.as_ref());
    let (color, _, label, _) = PRIORITIES[prio];
    let author = current_author(core);
    let author_id = current_author_id(core);
    let now_ms = core.device.now_ms();
    let mut posted = None;
    let effects = comment_put(core, item_id, |t| {
        let entry_id = format!("c-{now_ms}-{}", t.entries.len() + 1);
        posted = Some(entry_id.clone());
        t.entries.push(Entry {
            id: entry_id,
            author,
            author_id,
            text,
            color,
            label: label.into(),
            resolved: false,
            at_ms: now_ms,
            when: format_when(now_ms),
            edited: false,
            replies: Vec::new(),
            extra: Extra::new(),
        });
        t.highlight_color = color;
        t.highlight_on = true;
    });
    if let Some(entry_id) = posted.filter(|e| committed_thread(core, item_id)
        .is_some_and(|t| t.entries.iter().any(|x| &x.id == e)))
    {
        identity::remember_mine(core, &format!("{item_id}:{entry_id}"));
    }
    effects
}

/// The thread as the board holds it now, after any commit attempt.
fn committed_thread(core: &Core, id: &str) -> Option<Thread> {
    let board = core.board.as_ref()?;
    if id == BOARD {
        return Some(parse(board.comment()));
    }
    board.get(id).map(|item| parse(&item.comment))
}

fn comment_put<F: FnOnce(&mut Thread)>(core: &mut Core, id: &str, f: F) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    if id == BOARD {
        if sync::read_only(core) { return Vec::new(); }
        let mut thread = parse(board.comment());
        f(&mut thread);
        return core.commit_board(Command::Comment { comment: encode(&thread) });
    }
    let Some(item) = board.get(id) else { return Vec::new() };
    if item.locked {
        return Vec::new();
    }
    let mut next = item.clone();
    let mut thread = parse(&next.comment);
    f(&mut thread);
    next.comment = encode(&thread);
    core.commit_board(Command::Put { items: vec![next] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool::Tool;
    use crate::ui::Panel;
    use crate::{Effect, Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn comment_set_and_board_list() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.id = "item".into();
        item.name = "Hero".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core.selection = vec!["item".into()];
        assert!(core.panel(Panel::Comments).is_none());
        core.dialog = Some(Panel::Comments);

        core.dispatch(
            Event::Ui(Panel::Comments, "comments:prio:item:0".into(), Value::Click),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, "comments:text:item".into(), Value::Text("Hello".into())),
            &Default::default(),
        );
        let tree = core.panel(Panel::ItemComments).unwrap();
        assert!(tree.find("comments:highlight:item").is_some());
        assert!(core.panel(Panel::Comments).unwrap().find("comments:draft:@board").is_some());
        assert!(tree.find("comments:prio:row").is_some());
        assert!(tree.find("comments:draft:item").is_some());
        let raw = &core.board.as_ref().unwrap().get("item").unwrap().comment;
        assert!(!raw.is_empty());
        let thread = parse(raw);
        assert_eq!(thread.entries.len(), 1);
        assert_eq!(thread.entries[0].label, "Critical");
        let eid = thread.entries[0].id.clone();

        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:resolve:item:{eid}"), Value::Click),
            &Default::default(),
        );
        assert!(parse(&core.board.as_ref().unwrap().get("item").unwrap().comment).entries[0].resolved);

        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:delete:item:{eid}"), Value::Click),
            &Default::default(),
        );
        assert!(core.board.as_ref().unwrap().get("item").unwrap().comment.is_empty());

        // Board mode writes the board's own thread, one undo step.
        core.selection.clear();
        core.dispatch(
            Event::Ui(Panel::Comments, "comments:text:@board".into(), Value::Text("Board note".into())),
            &Default::default(),
        );
        assert_eq!(parse(core.board.as_ref().unwrap().comment()).entries.len(), 1);
        let tree = core.panel(Panel::Comments).unwrap();
        assert!(tree.find("comments:title").is_some());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert!(core.board.as_ref().unwrap().comment().is_empty());

        // Close buttons close item card and side panels even though SIDE_PANELS are excluded from popover_open.
        core.selection = vec!["item".into()];
        core.dispatch(Event::Run(crate::action::Action::OpenComments), &core.ui_state(false, false));
        assert!(core.panel(Panel::ItemComments).is_some());
        core.dispatch(Event::Ui(Panel::ItemComments, "comments:item-close".into(), Value::Click), &Default::default());
        assert!(core.panel(Panel::ItemComments).is_none());
        assert!(core.panel(Panel::Comments).is_some());
        core.dispatch(Event::Ui(Panel::Comments, "comments:close".into(), Value::Click), &Default::default());
        assert!(core.panel(Panel::Comments).is_none());

        core.dispatch(Event::Run(crate::action::Action::OpenProperties), &core.ui_state(false, false));
        assert!(core.panel(Panel::Properties).is_some());
        core.dispatch(Event::Ui(Panel::Properties, "properties:close".into(), Value::Click), &Default::default());
        assert!(core.panel(Panel::Properties).is_none());

        core.dispatch(Event::Run(crate::action::Action::ToggleLayers), &core.ui_state(false, false));
        assert!(core.panel(Panel::Layers).is_some());
        core.dispatch(Event::Ui(Panel::Layers, "layers:close".into(), Value::Click), &Default::default());
        assert!(core.panel(Panel::Layers).is_none());
    }

    #[test]
    fn board_list_includes_items_unread_dot_replies_and_own_edits() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Rectangle, [400., 300.], 1., 0).unwrap();
        item.id = "hero".into();
        item.name = "Hero plate".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core.dialog = Some(Panel::Comments);

        // Post an item comment; board thread is empty, yet topbar unread dot activates.
        core.dispatch(
            Event::Ui(Panel::Comments, "comments:text:hero".into(), Value::Text("Check lighting".into())),
            &Default::default(),
        );
        let topbar = core.panel(Panel::TopBar).unwrap();
        assert!(topbar.find("topbar:comments:unread").is_some());

        // Board comments panel lists the commented item grouped under comments:board:hero; clicking focuses it.
        core.selection.clear();
        let cam_before = core.camera;
        let board_panel = core.panel(Panel::Comments).unwrap();
        assert!(board_panel.find("comments:board:hero").is_some());
        core.dispatch(
            Event::Ui(Panel::Comments, "comments:board:hero".into(), Value::Click),
            &Default::default(),
        );
        assert_eq!(core.selection, vec!["hero".to_string()]);
        assert_ne!(core.camera, cam_before);

        // Reply to the comment and edit our own comment; both persist in item.comment.
        let eid = parse(&core.board.as_ref().unwrap().get("hero").unwrap().comment).entries[0].id.clone();
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-open:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-draft:hero:{eid}"), Value::Text("On it".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-post:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        let thread = parse(&core.board.as_ref().unwrap().get("hero").unwrap().comment);
        assert_eq!(thread.entries[0].replies.len(), 1);
        assert_eq!(thread.entries[0].replies[0].text, "On it");

        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:edit-open:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:edit-draft:hero:{eid}"), Value::Text("Check rim light".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:edit-save:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        let thread = parse(&core.board.as_ref().unwrap().get("hero").unwrap().comment);
        assert_eq!(thread.entries[0].text, "Check rim light");
        assert!(thread.entries[0].edited);

        // Another user cannot edit a comment written by someone else (by author id, not by name).
        core.dispatch(
            Event::Set("displayName".into(), settings::Value::Text("Other".into())),
            &Default::default(),
        );
        let mut foreign = core.board.as_ref().unwrap().get("hero").unwrap().clone();
        let mut thread = parse(&foreign.comment);
        thread.entries[0].author_id = "node:another-device".into();
        foreign.comment = encode(&thread);
        let _ = core.commit_board(ref_editor::Command::Put { items: vec![foreign] });
        let panel = core.panel(Panel::ItemComments).unwrap();
        assert!(panel.find(&format!("comments:edit-open:hero:{eid}")).is_none());
        assert!(panel.find(&format!("comments:delete:hero:{eid}")).is_none());
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:edit-draft:hero:{eid}"), Value::Text("Tamper".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:edit-save:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:delete:hero:{eid}"), Value::Click),
            &Default::default(),
        );
        assert_eq!(parse(&core.board.as_ref().unwrap().get("hero").unwrap().comment).entries[0].text, "Check rim light");
    }

    /// Somewhere between 20:00 and 14:09 UTC, so a UTC clock and a UTC+7 clock disagree (QA: 14:09 vs 21:09).
    const NOW: u64 = 1_795_118_400_000 - 5 * 3_600_000 - 51 * 60_000;
    const HOUR: i64 = 3_600_000;

    /// A device with a fixed clock, a UTC+7 zone and a machine name, so local times are deterministic.
    struct ClockDevice {
        offset: i64,
        machine: String,
    }

    impl crate::Device for ClockDevice {
        fn now_ms(&self) -> u64 { NOW }
        fn utc_offset_ms(&self) -> i64 { self.offset }
        fn node_id(&self) -> String { "a".repeat(64) }
        fn sign(&self, _: &[u8]) -> String { String::new() }
        fn machine_name(&self) -> String { self.machine.clone() }
        fn process_id(&self) -> u32 { 7 }
    }

    fn core_on_board(machine: &str) -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_device(Box::new(ClockDevice { offset: 7 * HOUR, machine: machine.into() }));
        let mut item = crate::tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.id = "item".into();
        item.name = "Hero".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core.selection = vec!["item".into()];
        core.dialog = Some(Panel::Comments);
        core
    }

    fn submit(core: &mut Core, id: &str, text: &str) {
        let _ = core.dispatch(
            Event::UiKey {
                panel: Panel::Comments,
                id: id.into(),
                chord: crate::keys::Chord { key: "enter".into(), cmd: true, ctrl: false, alt: false, shift: false },
                text: text.into(),
            },
            &Default::default(),
        );
    }

    fn store_comment(core: &mut Core, item_id: &str, thread: &Thread) {
        let mut item = core.board.as_ref().unwrap().get(item_id).unwrap().clone();
        item.comment = encode(thread);
        let _ = core.commit_board(ref_editor::Command::Put { items: vec![item] });
    }

    fn read_comment(core: &Core, item_id: &str) -> Thread {
        parse(&core.board.as_ref().unwrap().get(item_id).unwrap().comment)
    }

    fn text_of(core: &Core, panel: Panel, id: &str) -> Option<String> {
        match &core.panel(panel)?.find(id)?.widget {
            Widget::Text { text, .. } => Some(text.clone()),
            _ => None,
        }
    }

    fn field_value(core: &Core, panel: Panel, id: &str) -> Option<String> {
        match &core.panel(panel)?.find(id)?.widget {
            Widget::Field { value, .. } => Some(value.clone()),
            _ => None,
        }
    }

    fn entry(author: &str, author_id: &str, text: &str) -> Entry {
        Entry {
            id: "e1".into(),
            author: author.into(),
            author_id: author_id.into(),
            text: text.into(),
            color: PRIORITIES[1].0,
            label: "Important".into(),
            resolved: false,
            at_ms: 0,
            when: String::new(),
            edited: false,
            replies: Vec::new(),
            extra: Extra::new(),
        }
    }

    fn thread_of(entries: Vec<Entry>) -> Thread {
        Thread { v: 1, highlight_on: true, highlight_color: PRIORITIES[1].0, entries, extra: Extra::new() }
    }

    #[test]
    fn comment_time_is_stored_in_utc_and_shown_in_local_time() {
        let mut core = core_on_board("studio-mac");
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Check lighting".into())),
            &Default::default(),
        );
        submit(&mut core, "comments:draft:item", "Check lighting");

        // Stored: the UTC instant, plus the UTC clock older builds read; never a local clock.
        let thread = read_comment(&core, "item");
        assert_eq!(thread.entries[0].at_ms, NOW);
        assert_eq!(thread.entries[0].when, "14:09");

        // Shown: local time of that instant (14:09 UTC is 21:09 in UTC+7).
        let id = thread.entries[0].id.clone();
        assert_eq!(text_of(&core, Panel::ItemComments, &format!("comments:entry:when:item:{id}")).as_deref(), Some("21:09"));

        // Replies are stamped the same way.
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-open:item:{id}"), Value::Click),
            &Default::default(),
        );
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-draft:item:{id}"), Value::Text("On it".into())),
            &Default::default(),
        );
        submit(&mut core, &format!("comments:reply-draft:item:{id}"), "On it");
        let thread = read_comment(&core, "item");
        let reply = &thread.entries[0].replies[0];
        assert_eq!(reply.at_ms, NOW);
        assert_eq!(reply.when, "14:09");
        assert_eq!(
            text_of(&core, Panel::ItemComments, &format!("comments:reply:when:item:{id}:{}", reply.id)).as_deref(),
            Some("21:09"),
        );

        // Comments from builds that stored only a UTC clock are shifted to local time too.
        let mut legacy = entry("Ana Nguyen", "node:ana", "Warm the lanterns");
        legacy.when = "14:09".into();
        store_comment(&mut core, "item", &thread_of(vec![legacy]));
        assert_eq!(text_of(&core, Panel::ItemComments, "comments:entry:when:item:e1").as_deref(), Some("21:09"));
    }

    #[test]
    fn opening_a_composer_puts_the_caret_in_it() {
        let mut core = core_on_board("studio-mac");
        // The panel opens by click (selection toolbar or context menu): its composer takes the caret.
        core.dialog = None;
        let fx = core.dispatch(Event::Run(crate::action::Action::OpenComments), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::FocusUi(Some("comments:draft:item".into()))));
        assert!(core.panel(Panel::ItemComments).unwrap().find("comments:draft:item").is_some());

        // Without a single selected item no composer is drawn, so no focus is claimed.
        core.dialog = None;
        core.selection.clear();
        let fx = core.dispatch(Event::Run(crate::action::Action::OpenComments), &core.ui_state(false, false));
        assert!(!fx.iter().any(|e| matches!(e, Effect::FocusUi(_))));

        // Reply opens the box with the caret in it; clicking Reply again closes it without a claim.
        core.selection = vec!["item".into()];
        submit(&mut core, "comments:draft:item", "Check lighting");
        let eid = read_comment(&core, "item").entries[0].id.clone();
        let reply_id = format!("comments:reply-draft:item:{eid}");
        let open = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-open:item:{eid}"), Value::Click),
            &Default::default(),
        );
        assert!(open.contains(&Effect::FocusUi(Some(reply_id.clone()))));
        assert!(core.panel(Panel::ItemComments).unwrap().find(&reply_id).is_some());
        let close = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-open:item:{eid}"), Value::Click),
            &Default::default(),
        );
        assert!(!close.iter().any(|e| matches!(e, Effect::FocusUi(_))));
    }

    #[test]
    fn unsigned_guests_announce_a_real_name_and_only_my_comments_are_mine() {
        let mut core = core_on_board("studio-mac");
        // The settings default is the reader's word "Me": it must not reach the stored author.
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Check lighting".into())),
            &Default::default(),
        );
        submit(&mut core, "comments:draft:item", "Check lighting");
        let thread = read_comment(&core, "item");
        assert_eq!(thread.entries[0].author, "Guest AAAA", "a nickname from the node key, never the host name");
        assert_eq!(thread.entries[0].author_id, format!("node:{}", "a".repeat(64)));
        let id = thread.entries[0].id.clone();
        assert_eq!(text_of(&core, Panel::ItemComments, &format!("comments:entry:author:item:{id}")).as_deref(), Some("Me"));

        // My entry: Edit and Delete; another guest's entry (even under my name) has neither.
        let panel = core.panel(Panel::ItemComments).unwrap();
        assert!(panel.find(&format!("comments:edit-open:item:{id}")).is_some());
        assert!(panel.find(&format!("comments:delete:item:{id}")).is_some());
        let mut foreign = entry("Guest AAAA", "node:another-device", "Not mine");
        foreign.id = "f1".into();
        let mut old_guest = entry("Me", "", "Posted by an unsigned guest");
        old_guest.id = "f2".into();
        // A peer writes my own author id into its comment: it arrives as data, so it is not mine.
        let mut spoofed = entry("Mallory", &format!("node:{}", "a".repeat(64)), "Pretending to be you");
        spoofed.id = "f3".into();
        store_comment(&mut core, "item", &thread_of(vec![foreign, old_guest, spoofed]));
        let panel = core.panel(Panel::ItemComments).unwrap();
        for id in ["f1", "f2", "f3"] {
            assert!(panel.find(&format!("comments:edit-open:item:{id}")).is_none(), "{id} is not mine");
            assert!(panel.find(&format!("comments:delete:item:{id}")).is_none(), "{id} is not mine");
        }
        // A same-name entry with someone else's id is not mine; the old "Me" guest reads as a guest.
        assert_eq!(text_of(&core, Panel::ItemComments, "comments:entry:author:item:f1").as_deref(), Some("Guest AAAA"));
        assert_eq!(text_of(&core, Panel::ItemComments, "comments:entry:author:item:f2").as_deref(), Some("Guest"));
        assert_eq!(text_of(&core, Panel::ItemComments, "comments:entry:author:item:f3").as_deref(), Some("Mallory"));

        // Tampering with a foreign entry is refused, by handler as well as by the hidden buttons.
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:edit-draft:item:f1".into(), Value::Text("Tampered".into())),
            &Default::default(),
        );
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:edit-save:item:f1".into(), Value::Click), &Default::default());
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:delete:item:f1".into(), Value::Click), &Default::default());
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:edit-draft:item:f3".into(), Value::Text("Tampered".into())),
            &Default::default(),
        );
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:edit-save:item:f3".into(), Value::Click), &Default::default());
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:delete:item:f3".into(), Value::Click), &Default::default());
        let thread = read_comment(&core, "item");
        assert_eq!(thread.entries.len(), 3);
        assert_eq!(thread.entries[0].text, "Not mine");
        assert_eq!(thread.entries[2].text, "Pretending to be you");
    }

    /// The thread shape of builds before author ids (0.2.0-beta.20): `when` required, no `at_ms`.
    #[derive(Serialize, Deserialize)]
    struct OldThread { v: u8, highlight_on: bool, highlight_color: [u8; 4], entries: Vec<OldEntry> }
    #[derive(Serialize, Deserialize)]
    struct OldEntry {
        id: String, author: String, text: String, color: [u8; 4], label: String, resolved: bool, when: String,
        #[serde(default)]
        replies: Vec<OldReply>,
    }
    #[derive(Serialize, Deserialize)]
    struct OldReply { id: String, author: String, text: String, when: String }

    #[test]
    fn an_old_peer_reads_new_comments_and_its_rewrite_keeps_mine_and_the_time() {
        let mut core = core_on_board("studio-mac");
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Check lighting".into())),
            &Default::default(),
        );
        submit(&mut core, "comments:draft:item", "Check lighting");
        let id = read_comment(&core, "item").entries[0].id.clone();
        let _ = core.dispatch(Event::Ui(Panel::Comments, format!("comments:reply-open:item:{id}"), Value::Click), &Default::default());
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-draft:item:{id}"), Value::Text("On it".into())),
            &Default::default(),
        );
        submit(&mut core, &format!("comments:reply-draft:item:{id}"), "On it");

        // The old peer parses the thread (it requires `when`) and shows the clock it always did.
        let raw = core.board.as_ref().unwrap().get("item").unwrap().comment.clone();
        let json = raw.strip_prefix("miref-comments:v1:").unwrap();
        let mut old: OldThread = serde_json::from_str(json).expect("an old build parses a new thread");
        assert_eq!(old.entries[0].when, "14:09");
        assert_eq!(old.entries[0].replies[0].when, "14:09");

        // It rewrites the thread (adds its own reply), dropping `at_ms` and `author_id` it does not know.
        old.entries[0].replies.push(OldReply { id: "r-old".into(), author: "Ana".into(), text: "Seen".into(), when: "14:10".into() });
        let mut item = core.board.as_ref().unwrap().get("item").unwrap().clone();
        item.comment = format!("miref-comments:v1:{}", serde_json::to_string(&old).unwrap());
        let _ = core.commit_board(ref_editor::Command::Put { items: vec![item] });

        // Here the entry and my reply stay mine and keep their local time; the old peer's reply is not mine.
        let reply_id = read_comment(&core, "item").entries[0].replies[0].id.clone();
        let panel = core.panel(Panel::ItemComments).unwrap();
        assert!(panel.find(&format!("comments:edit-open:item:{id}")).is_some(), "still mine after the rewrite");
        assert_eq!(text_of(&core, Panel::ItemComments, &format!("comments:entry:author:item:{id}")).as_deref(), Some("Me"));
        assert_eq!(text_of(&core, Panel::ItemComments, &format!("comments:entry:when:item:{id}")).as_deref(), Some("21:09"));
        assert_eq!(
            text_of(&core, Panel::ItemComments, &format!("comments:reply:when:item:{id}:{reply_id}")).as_deref(),
            Some("21:09"),
        );
        assert!(find_own_reply_text(&core, "item", &id, &reply_id).is_some());
        assert!(find_own_reply_text(&core, "item", &id, "r-old").is_none());

        // Fields from a newer build survive a rewrite here.
        let newer = format!(
            "miref-comments:v1:{}",
            json.replacen("\"entries\":[{", "\"pinned\":true,\"entries\":[{\"mood\":\"calm\",", 1),
        );
        let again = encode(&parse(&newer));
        assert!(again.contains("\"pinned\":true") && again.contains("\"mood\":\"calm\""), "{again}");
    }

    #[test]
    fn presence_and_comment_authors_use_one_identity() {
        // (display name in settings, signed-in account name, the name both must use)
        let cases = [(Some("Linh Vo"), Some("Linh Google"), "Linh Vo"), (None, Some("Linh Google"), "Linh Google"), (None, None, "Guest AAAA")];
        for (display_name, account, expected) in cases {
            let mut core = core_on_board("studio-mac");
            if let Some(name) = display_name {
                let _ = core.dispatch(Event::Set("displayName".into(), settings::Value::Text(name.into())), &Default::default());
            }
            if let Some(name) = account {
                core.auth.user = Some(crate::auth::User {
                    sub: "sub-1".into(),
                    email: "linh@example.com".into(),
                    name: name.into(),
                    picture: String::new(),
                });
            }
            let _ = core.dispatch(
                Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Hello".into())),
                &Default::default(),
            );
            submit(&mut core, "comments:draft:item", "Hello");
            assert_eq!(read_comment(&core, "item").entries[0].author, expected);
            assert_eq!(sync::local_peer_user(&core).name, expected, "presence and comments share one name");
            assert!(!matches!(expected, "Me" | "You"));
        }
    }

    #[test]
    fn composer_clears_after_a_successful_post() {
        let mut core = core_on_board("studio-mac");
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Check lighting".into())),
            &Default::default(),
        );
        assert_eq!(core.setting_drafts.get(":comments:draft:item").map(String::as_str), Some("Check lighting"));

        // Cmd/Ctrl+Enter posts and clears the composer.
        submit(&mut core, "comments:draft:item", "Check lighting");
        assert_eq!(read_comment(&core, "item").entries.len(), 1);
        assert!(core.setting_drafts.get(":comments:draft:item").is_none(), "the draft is gone");
        assert_eq!(field_value(&core, Panel::ItemComments, "comments:draft:item").as_deref(), Some(""));

        // The Post button path clears it too.
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Second".into())),
            &Default::default(),
        );
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:post:item".into(), Value::Click), &Default::default());
        assert_eq!(read_comment(&core, "item").entries.len(), 2);
        assert!(core.setting_drafts.get(":comments:draft:item").is_none());
        assert_eq!(field_value(&core, Panel::ItemComments, "comments:draft:item").as_deref(), Some(""));

        // An empty draft posts nothing and leaves the composer alone.
        let _ = core.dispatch(Event::Ui(Panel::Comments, "comments:post:item".into(), Value::Click), &Default::default());
        assert_eq!(read_comment(&core, "item").entries.len(), 2);

        // Replies: the reply box closes and its draft is dropped after posting.
        let id = read_comment(&core, "item").entries[0].id.clone();
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-open:item:{id}"), Value::Click),
            &Default::default(),
        );
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, format!("comments:reply-draft:item:{id}"), Value::Text("On it".into())),
            &Default::default(),
        );
        submit(&mut core, &format!("comments:reply-draft:item:{id}"), "On it");
        assert_eq!(read_comment(&core, "item").entries[0].replies.len(), 1);
        assert!(core.setting_drafts.get(&format!(":comments:reply:item:{id}")).is_none());
        assert!(core.setting_drafts.get(REPLY_TARGET_KEY).is_none());

        // A post that could not be written (locked item) keeps the text, so nothing is lost.
        let mut locked = core.board.as_ref().unwrap().get("item").unwrap().clone();
        locked.locked = true;
        let _ = core.commit_board(ref_editor::Command::Put { items: vec![locked] });
        let _ = core.dispatch(
            Event::Ui(Panel::Comments, "comments:draft:item".into(), Value::Text("Keep me".into())),
            &Default::default(),
        );
        submit(&mut core, "comments:draft:item", "Keep me");
        assert_eq!(read_comment(&core, "item").entries.len(), 2, "a locked item takes no comment");
        assert_eq!(core.setting_drafts.get(":comments:draft:item").map(String::as_str), Some("Keep me"));
    }
}
