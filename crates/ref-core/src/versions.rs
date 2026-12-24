//! Studio-compatible version files and retention through the storage port.
use crate::i18n::{tr, trf};
use crate::{Core, Effect};
use anyhow::{Context, Result, ensure};
use ref_editor::{Command, Group, Kind, Node};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Version history state for the open board.
#[derive(Default)]
pub struct State {
    tracker: Option<Tracker>,
    /// Selected version in the history dialog.
    pub selected: String,
    /// Draft name for a manual version.
    pub name: String,
}

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// An ongoing edit produces at most one automatic version per interval.
const AUTO_INTERVAL: u64 = 10 * MINUTE;
const GUARD_GAP: u64 = 30_000;
/// When someone else starts editing, the previous person's work becomes its own
/// version, at most this often.
const AUTHOR_GAP: u64 = MINUTE;
const KEEP_ALL_FOR: u64 = 2 * HOUR;
const KEEP_HOURLY_FOR: u64 = 2 * DAY;
const KEEP_DAILY_FOR: u64 = 90 * DAY;
const MAX_GUARD: usize = 50;
const MAX_SAFETY: usize = 20;
const MAX_NAME: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Why a state copy was retained in history.
pub enum VersionKind {
    /// Initial board state.
    First,
    /// Automatic save.
    Auto,
    /// State before a large remote change.
    Guard,
    /// Named version.
    Manual,
    /// State before restoring.
    Safety,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Metadata shared with Studio and the shell version graph.
pub struct VersionMeta {
    /// Stable version file identifier.
    pub id: String,
    /// Creation time in milliseconds.
    pub created: u64,
    /// Reason for retaining the version.
    pub kind: VersionKind,
    /// Human-readable version label.
    pub label: String,
    /// Number of items in the saved state.
    pub items: usize,
    /// Number of image or GIF items.
    pub images: usize,
    /// Last remote author, or this device when absent.
    pub author: Option<String>,
    /// For the copy kept before a restore: the version that was restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from: Option<String>,
    /// Anyone else whose edits are part of this version. `author` edited last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_by: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct VersionFile {
    meta: VersionMeta,
    title: String,
    items: Vec<Node>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<String, Group>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
/// Item counts describing a transition between board states.
pub struct VersionDiff {
    /// Items absent from the prior state.
    pub added: usize,
    /// Items missing from the new state.
    pub removed: usize,
    /// Existing items whose fields changed.
    pub changed: usize,
}

#[derive(Clone)]
/// A version stores the board title and complete editor nodes.
pub struct BoardState {
    /// Board title.
    pub title: String,
    /// Full item state.
    pub items: Vec<Node>,
    /// Board group metadata.
    pub groups: BTreeMap<String, Group>,
}

#[derive(Clone)]
struct Tracker {
    title: String,
    base: HashMap<String, Node>,
    /// The board as last observed, which can be newer than `base`.
    seen: BoardState,
    seen_items: HashMap<String, Node>,
    /// Who changed the board since `base`, last editor at the end. `None` is
    /// this device.
    editors: Vec<Option<String>>,
    last_saved: u64,
    last_guard: u64,
}

impl Tracker {
    fn new(state: BoardState, last_saved: u64) -> Self {
        let base = index_items(&state.items);
        Self {
            title: state.title.clone(),
            seen_items: base.clone(),
            base,
            seen: state,
            editors: Vec::new(),
            last_saved,
            last_guard: 0,
        }
    }

    fn see(&mut self, state: &BoardState) {
        self.seen = state.clone();
        self.seen_items = index_items(&state.items);
    }

    fn rebase(&mut self, state: &BoardState) {
        self.title = state.title.clone();
        self.base = index_items(&state.items);
        self.see(state);
        self.editors.clear();
    }

    fn differs_from_base(&self, state: &BoardState) -> bool {
        self.title != state.title || diff_items(&self.base, &state.items) != VersionDiff::default()
    }

    fn note_editor(&mut self, editor: Option<String>) {
        self.editors.retain(|known| *known != editor);
        self.editors.push(editor);
    }

    /// Save `state` as an automatic version credited to the people who made it.
    fn commit(&mut self, core: &mut Core, state: &BoardState, now: u64) -> Result<()> {
        let mut people = std::mem::take(&mut self.editors);
        let author = people.pop().flatten();
        let also_by = people.into_iter().map(|person| person.unwrap_or_else(|| "You".into())).collect();
        write_version_from(core, VersionKind::Auto, "Automatic checkpoint".into(), author, None, also_by, state, now)?;
        self.rebase(state);
        self.last_saved = now;
        Ok(())
    }
}

fn index_items(items: &[Node]) -> HashMap<String, Node> {
    items.iter().map(|item| (item.id.clone(), item.clone())).collect()
}

/// What changed going from `base` to `items`.
fn diff_items(base: &HashMap<String, Node>, items: &[Node]) -> VersionDiff {
    let mut diff = VersionDiff::default();
    let mut kept = 0;
    for item in items {
        match base.get(&item.id) {
            None => diff.added += 1,
            Some(old) => {
                kept += 1;
                if old != item {
                    diff.changed += 1;
                }
            }
        }
    }
    diff.removed = base.len() - kept;
    diff
}

fn is_destructive(base_len: usize, diff: VersionDiff) -> bool {
    diff.removed > 0
        && ((diff.removed == base_len && base_len >= 2) || diff.removed >= 5.max(base_len / 5))
}

fn is_mass_change(base_len: usize, diff: VersionDiff) -> bool {
    diff.changed >= 10.max(base_len / 2)
}

fn plural(count: usize) -> String {
    if count == 1 { "1 item".into() } else { format!("{count} items") }
}

fn expired(metas: &[VersionMeta], now: u64) -> BTreeSet<String> {
    let mut drop = BTreeSet::new();
    let mut hours = BTreeSet::new();
    let mut days = BTreeSet::new();
    let (mut guards, mut safety) = (0, 0);
    for meta in metas.iter().rev() {
        let age = now.saturating_sub(meta.created);
        let keep = match meta.kind {
            VersionKind::First | VersionKind::Manual => true,
            VersionKind::Guard => {
                guards += 1;
                guards <= MAX_GUARD
            }
            VersionKind::Safety => {
                safety += 1;
                safety <= MAX_SAFETY
            }
            VersionKind::Auto if age <= KEEP_ALL_FOR => true,
            VersionKind::Auto if age <= KEEP_HOURLY_FOR => hours.insert(meta.created / HOUR),
            VersionKind::Auto if age <= KEEP_DAILY_FOR => days.insert(meta.created / DAY),
            VersionKind::Auto => false,
        };
        if !keep {
            drop.insert(meta.id.clone());
        }
    }
    drop
}

fn current(core: &Core) -> Option<BoardState> {
    let board = core.board.as_ref()?;
    // History records committed editor state, never a pointer gesture's preview layer.
    let bytes = board.snapshot().ok()?;
    let view = ref_editor::Editor::from_snapshot(&bytes).ok()?.view().ok()?;
    Some(BoardState { title: view.title, items: view.items, groups: view.groups })
}

fn path(core: &Core, id: &str) -> Result<String> {
    ensure!(!id.is_empty() && id.len() <= 40, "{}", tr("That version does not exist."));
    ensure!(id.bytes().all(|b| b.is_ascii_digit() || b == b'-'), "{}", tr("That version does not exist."));
    let board = core.board_id.as_deref().context(tr("No board is open."))?;
    Ok(format!("boards/{board}/versions/{id}.json"))
}

fn read_version(core: &Core, id: &str) -> Result<VersionFile> {
    let bytes = core.store.read(&path(core, id)?).context(tr("That version does not exist."))?;
    decode_version(&bytes).context(tr("That version could not be read."))
}

fn decode_version(bytes: &[u8]) -> Result<VersionFile> {
    let mut file: VersionFile = serde_json::from_slice(bytes)?;
    for item in &mut file.items {
        if let Some(link) = &item.linked_image {
            link.validate(item.kind)?;
            if item.asset.as_deref() != Some(&link.for_asset) {
                item.linked_image = None;
            }
        }
    }
    Ok(file)
}

/// Read Studio's version files, newest first.
pub fn list(core: &Core) -> Vec<VersionMeta> {
    cut!();
    let Some(board) = &core.board_id else { return Vec::new() };
    let mut metas: Vec<_> = core.store.list(&format!("boards/{board}/versions")).iter()
        .filter_map(|name| read_version(core, name.strip_suffix(".json")?).ok().map(|v| v.meta))
        .collect();
    metas.sort_by(|a, b| (b.created, &b.id).cmp(&(a.created, &a.id)));
    metas
}

/// Reference sets of every saved version snapshot of `board_id`: catalogue hashes (H and P), the
/// blobs that must stay local (embedded and inert users' H, every P) and the link
/// bindings. Returns an error if any version JSON file cannot be read or parsed so cleanup never
/// drops needed blobs.
pub(crate) fn referenced(
    core: &Core, board_id: &str, links: Option<&crate::linked_images::LinksFile>,
) -> Result<crate::linked_images::Retention> {
    let mut out = crate::linked_images::Retention::default();
    let dir = format!("boards/{board_id}/versions");
    for name in core.store.list(&dir) {
        if !name.ends_with(".json") {
            continue;
        }
        let path = format!("{dir}/{name}");
        let bytes = core.store.read(&path).with_context(|| trf("Could not read version {name}", &[("name", &name)]))?;
        let file = decode_version(&bytes)
            .with_context(|| trf("Could not parse version {name}", &[("name", &name)]))?;
        for item in &file.items {
            out.add_node(item, links);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn write_version_from(
    core: &mut Core, kind: VersionKind, label: String, author: Option<String>,
    restored_from: Option<String>, also_by: Vec<String>, state: &BoardState, now: u64,
) -> Result<VersionMeta> {
    let mut counter = 0u64;
    let id = loop {
        let id = format!("{now:013}-{counter}");
        if core.store.read(&path(core, &id)?).is_none() { break id }
        counter += 1;
    };
    let images = state.items.iter().filter(|n| matches!(n.kind, Kind::Image | Kind::Gif)).count();
    let meta = VersionMeta {
        id, created: now, kind, label, items: state.items.len(), images, author, restored_from, also_by,
    };
    let file = VersionFile {
        meta: meta.clone(),
        title: state.title.clone(),
        items: state.items.clone(),
        groups: state.groups.clone(),
    };
    core.store.write(&path(core, &meta.id)?, &serde_json::to_vec(&file)?)?;
    let mut metas = list(core);
    metas.reverse();
    for id in expired(&metas, now) { core.store.remove(&path(core, &id)?)?; }
    Ok(meta)
}

/// Reset tracking after opening a board, preserving any existing Studio history.
pub fn opened(core: &mut Core) -> Vec<Effect> {
    cut!();
    core.versions = State::default();
    if !core.caps.library {
        return Vec::new();
    }
    if let Some(meta) = list(core).first()
        && let Ok(file) = read_version(core, &meta.id)
    {
        core.versions.tracker = Some(Tracker::new(
            BoardState { title: file.title, items: file.items, groups: file.groups }, meta.created,
        ));
    }
    note_saved(core)
}

fn observe(core: &mut Core, remote: Option<&str>) -> Result<Vec<Effect>> {
    if !core.caps.library || core.library.locked_by.is_some() { return Ok(Vec::new()) }
    let Some(id) = core.board_id.clone() else { return Ok(Vec::new()) };
    if !crate::library::can_save_board(core, &id) {
        return Ok(vec![Effect::View]);
    }
    let Some(after) = current(core) else { return Ok(Vec::new()) };
    let now = core.device.now_ms();
    if core.versions.tracker.is_none() {
        write_version_from(core, VersionKind::First, "First saved version".into(), None,
            None, Vec::new(), &after, now)?;
        core.versions.tracker = Some(Tracker::new(after, now));
        return Ok(Vec::new());
    }
    let mut tracker = core.versions.tracker.clone().unwrap();
    let mut effects = Vec::new();
    let changed = tracker.seen.title != after.title
        || diff_items(&tracker.seen_items, &after.items) != VersionDiff::default();
    if changed {
        let editor = remote.map(str::to_owned);
        if tracker.editors.last().is_some_and(|last| *last != editor)
            && now.saturating_sub(tracker.last_saved) >= AUTHOR_GAP
        {
            tracker.commit(core, &tracker.seen.clone(), now)?;
        }
        tracker.note_editor(editor);
    }
    let diff = diff_items(&tracker.base, &after.items);
    if diff == VersionDiff::default() && tracker.title == after.title {
        tracker.editors.clear();
    } else if let Some(author) = remote
        && (is_destructive(tracker.base.len(), diff) || is_mass_change(tracker.base.len(), diff))
        && now.saturating_sub(tracker.last_guard) >= GUARD_GAP
    {
        let destructive = is_destructive(tracker.base.len(), diff);
        let what = if destructive {
            format!("removed {}", plural(diff.removed))
        } else {
            format!("changed {}", plural(diff.changed))
        };
        write_version_from(core, VersionKind::Guard, format!("Before {author} {what}"),
            Some(author.into()), None, Vec::new(), &tracker.seen, now)?;
        if destructive {
            let count = diff.removed.to_string();
            effects.push(Effect::Notice(trf(
                "{author} removed {count} items. Open Version history to restore them.",
                &[("author", author), ("count", &count)],
            )));
        }
        tracker.rebase(&after);
        tracker.last_saved = now;
        tracker.last_guard = now;
    } else if now.saturating_sub(tracker.last_saved) >= AUTO_INTERVAL {
        tracker.commit(core, &after, now)?;
    }
    tracker.see(&after);
    core.versions.tracker = Some(tracker);
    Ok(effects)
}

/// Observe a local save, retaining remote attribution when nothing else changed.
pub fn note_saved(core: &mut Core) -> Vec<Effect> {
    cut!();
    observe(core, None).unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Observe a remote merge before saving it; a guard retains the last observed state.
pub fn note_remote(core: &mut Core, author: &str) -> Vec<Effect> {
    cut!();
    observe(core, Some(author)).unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Flush pending versions when the automatic timer is due.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !core.caps.library { return Vec::new() }
    let Some(tracker) = &core.versions.tracker else { return Vec::new() };
    if core.device.now_ms().saturating_sub(tracker.last_saved) < AUTO_INTERVAL { return Vec::new() }
    note_saved(core)
}

fn commit_pending(core: &mut Core) -> Result<()> {
    if core.library.locked_by.is_some() { return Ok(()) }
    if let Some(mut tracker) = core.versions.tracker.clone()
        && !tracker.editors.is_empty() && tracker.differs_from_base(&tracker.seen)
    {
        tracker.commit(core, &tracker.seen.clone(), core.device.now_ms())?;
        core.versions.tracker = Some(tracker);
    }
    Ok(())
}

/// Flush pending changes before displaying the history dialog.
pub fn show(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !core.caps.library { return Vec::new() }
    let mut effects = crate::library::save(core);
    if let Err(error) = commit_pending(core) { effects.push(Effect::Error(error.to_string())); }
    let metas = list(core);
    if !metas.iter().any(|m| m.id == core.versions.selected) {
        core.versions.selected = metas.first().map(|m| m.id.clone()).unwrap_or_default();
    }
    core.dialog = Some(crate::ui::Panel::Versions);
    effects.push(Effect::View);
    effects
}

/// Seed the deterministic history shown by the native screen harness (`30-versions.html`).
pub fn seed_fixture(core: &mut Core) {
    cut!();
    // The open board holds 244 items: the art board plus copies stacked under its plates.
    const CURRENT: usize = 244;
    let Some(base) = current(core) else { return };
    let copies: Vec<Node> = base.items.iter().cycle().take(CURRENT.saturating_sub(base.items.len())).enumerate().map(|(n, item)| {
        let mut item = item.clone();
        item.id = format!("{}-c{n}", item.id);
        item.z -= 1000. + n as f64;
        item
    }).collect();
    if !copies.is_empty() { let _ = core.commit_board(ref_editor::Command::Put { items: copies }); }
    let Some(state) = current(core) else { return };
    // The demo lists exactly these versions; drop the ones opening the fixture board wrote.
    for meta in list(core) {
        if let Ok(path) = path(core, &meta.id) { let _ = core.store.remove(&path); }
    }
    // The authors are the board's members, so the details show their emails.
    if let Some(board) = core.board_id.clone() {
        let nodes = ["1b2e1d7a0c4f8e11", "3c7f5a9d2e1b0a22", "7e4a2c9f1b6d0e33"];
        let editors: Vec<(&str, String)> = crate::fixtures::PEERS.iter().zip(nodes).map(|(name, node)| (*name, node.into())).collect();
        let _ = crate::access::fixture_owner(core, &board, &editors);
    }
    let now = core.device.now_ms();
    let minutes = |m: u64| now.saturating_sub(m * 60_000);
    // (label, kind, author, also by, minutes before now, item count), oldest first.
    let entries: [(&str, VersionKind, Option<&str>, &[&str], u64, usize); 7] = [
        ("First saved version", VersionKind::First, None, &[], 6338, 186),
        ("Symbol sheet sign-off", VersionKind::Manual, None, &[], 3170, 227),
        ("Automatic checkpoint", VersionKind::Auto, Some("Linh Vo"), &[], 1590, 255),
        ("Saved before restoring Symbol sheet sign-off", VersionKind::Safety, None, &[], 1372, 252),
        ("Automatic checkpoint", VersionKind::Auto, Some("Minh Le"), &["Linh Vo"], 190, 266),
        ("Before Ana Nguyen removed 12 items", VersionKind::Guard, Some("Ana Nguyen"), &["Minh Le"], 105, 254),
        ("Pre-review lighting pass", VersionKind::Manual, None, &[], 18, 260),
    ];
    for (label, kind, author, also, age, count) in entries {
        // Pad the board's own items with copies so each version holds the demo's item count.
        let mut items: Vec<Node> = state.items.iter().cycle().take(count).enumerate().map(|(n, item)| {
            let mut item = item.clone();
            if n >= state.items.len() { item.id = format!("{}-v{n}", item.id); }
            item
        }).collect();
        if kind == VersionKind::Guard {
            // Restoring it brings back the 12 removed items, changes 4 and removes the 2 added since.
            items = state.items[..state.items.len() - 2].to_vec();
            items.extend(state.items.iter().take(12).enumerate().map(|(n, item)| {
                let mut item = item.clone();
                item.id = format!("{}-removed{n}", item.id);
                item
            }));
            for item in items.iter_mut().rev().skip(12).take(4) { item.x += 8.; }
        }
        let at = BoardState { title: state.title.clone(), items, groups: state.groups.clone() };
        // The restore safety copy points back at the version it restored, drawn as a dashed link.
        let from = (kind == VersionKind::Safety).then(|| list(core).into_iter()
            .find(|m| m.label == "Symbol sheet sign-off").map(|m| m.id)).flatten();
        let _ = write_version_from(core, kind, label.into(), author.map(str::to_owned), from,
            also.iter().map(|s| (*s).to_owned()).collect(), &at, minutes(age));
    }
    // The open board is the current state, so no checkpoint is due for it.
    core.versions.tracker = Some(Tracker::new(state, now));
    if let Some(meta) = list(core).into_iter().find(|meta| meta.label == "Before Ana Nguyen removed 12 items") {
        core.versions.selected = meta.id;
    }
    core.versions.name = "Before colour pass v2".into();
}

/// Save the current state under a trimmed name of at most 80 characters.
pub fn save_manual(core: &mut Core, name: &str) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<()> {
        ensure!(!crate::sync::read_only(core), "{}", tr("You have view access to this board."));
        let name: String = name.trim().chars().take(MAX_NAME).collect();
        ensure!(!name.is_empty(), "{}", tr("Give this version a name."));
        crate::library::save_result(core)?;
        observe(core, None)?;
        ensure!(!crate::sync::read_only(core), "{}", tr("You have view access to this board."));
        commit_pending(core)?;
        let state = current(core).context(tr("No board is open."))?;
        let now = core.device.now_ms();
        let meta = write_version_from(core, VersionKind::Manual, name, None, None, Vec::new(), &state, now)?;
        core.versions.selected = meta.id;
        core.versions.name.clear();
        core.versions.tracker = Some(Tracker::new(state, now));
        Ok(())
    })();
    result.map_or_else(|e| vec![Effect::Error(e.to_string())], |_| Vec::new())
}

/// Compute the changes restoring the selected version would make.
pub fn preview(core: &Core, id: &str) -> Result<VersionDiff> {
    let present = current(core).context(tr("No board is open."))?;
    Ok(diff_items(&index_items(&present.items), &read_version(core, id)?.items))
}

/// Keep a safety version, then restore as ordinary edits in one undo group.
pub fn restore(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(!crate::sync::read_only(core), "{}", tr("You have view access to this board."));
        if let Some(board) = core.board_id.clone() {
            ensure!(crate::library::can_save_board(core, &board), "{}", tr("You have view access to this board."));
        }
        let file = read_version(core, id)?;
        let present = current(core).context(tr("No board is open."))?;
        let now = core.device.now_ms();
        commit_pending(core)?;
        write_version_from(core, VersionKind::Safety, format!("Saved before restoring {}", file.meta.label),
            None, Some(file.meta.id), Vec::new(), &present, now)?;
        let board = core.board.as_mut().unwrap();
        board.clear_preview();
        board.end_group();
        board.begin_group()?;
        let result = (|| -> Result<Vec<Effect>> {
            let wanted: BTreeSet<_> = file.items.iter().map(|n| n.id.as_str()).collect();
            let ids = present.items.iter().filter(|n| !wanted.contains(n.id.as_str()))
                .map(|n| n.id.clone()).collect();
            let deleted = board.commit(Command::Delete { ids })?.deleted;
            let changed = board.commit(Command::Put { items: file.items })?.changed;
            let drop_groups: Vec<String> = present
                .groups
                .keys()
                .filter(|id| !file.groups.contains_key(*id))
                .cloned()
                .collect();
            if !drop_groups.is_empty() {
                board.commit(Command::DeleteGroups { ids: drop_groups })?;
            }
            if !file.groups.is_empty() {
                board.commit(Command::PutGroups { groups: file.groups })?;
            }
            board.commit(Command::Rename { title: file.title })?;
            Ok(vec![Effect::Items { changed, deleted }, Effect::Selection, Effect::View])
        })();
        board.end_group();
        let mut effects = result?;
        core.selection.clear();
        core.library.dirty = true;
        crate::library::save_result(core)?;
        core.versions.tracker = Some(Tracker::new(current(core).unwrap(), now));
        effects.push(Effect::BoardChanged);
        Ok(effects)
    })();
    // A failed restore can turn the board read-only (lost lock): redraw so the banner shows.
    let mut effects = result.unwrap_or_else(|e| vec![Effect::Error(e.to_string()), Effect::View]);
    effects.extend(crate::linked_images::refresh_authority(core));
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{self, tests::{populate, setup, successful}};
    use crate::{Event, Store, action::Action};

    fn meta(id: &str, created: u64, kind: VersionKind) -> VersionMeta {
        VersionMeta {
            id: id.into(), created, kind, label: String::new(), items: 0, images: 0, author: None,
            restored_from: None, also_by: Vec::new(),
        }
    }

    #[test]
    fn retention_keeps_recent_hourly_daily() {
        let now = 200 * DAY;
        let mut all = vec![meta("first", 0, VersionKind::First), meta("named", 1, VersionKind::Manual)];
        all.push(meta("daily", now - 10 * DAY, VersionKind::Auto));
        all.push(meta("too-old", now - 100 * DAY, VersionKind::Auto));
        all.sort_by_key(|m| m.created);
        for i in 0..200u64 { all.push(meta(&format!("g{i}"), now - 200 + i, VersionKind::Guard)); }
        let dropped = expired(&all, now);
        for kept in ["first", "named", "daily", "g199"] { assert!(!dropped.contains(kept)); }
        assert!(dropped.contains("too-old") && dropped.contains("g0"));
        assert_eq!(dropped.len(), 151);
        let all = vec![
            meta("day-old", now - 10 * DAY + 1000, VersionKind::Auto),
            meta("day-new", now - 10 * DAY + 2000, VersionKind::Auto),
            meta("hour-old", now - 3 * HOUR + 1000, VersionKind::Auto),
            meta("hour-new", now - 3 * HOUR + 2000, VersionKind::Auto),
            meta("recent-old", now - MINUTE, VersionKind::Auto),
            meta("recent-new", now, VersionKind::Auto),
        ];
        let dropped = expired(&all, now);
        assert_eq!(dropped, BTreeSet::from(["day-old".into(), "hour-old".into()]));
    }

    #[test]
    fn guard_before_remote_delete() {
        let (mut core, store, now) = setup();
        successful(library::create(&mut core, "Guard", ""));
        populate(&mut core, 20);
        successful(library::save(&mut core));
        now.set(now.get() + AUTO_INTERVAL);
        successful(tick(&mut core));
        let ids = (0..12).map(|n| format!("n{n}")).collect();
        core.board.as_mut().unwrap().commit(Command::Delete { ids }).unwrap();
        now.set(now.get() + GUARD_GAP);
        let effects = note_remote(&mut core, "Ana");
        assert!(effects.contains(&Effect::Notice(
            "Ana removed 12 items. Open Version history to restore them.".into(),
        )));
        successful(effects);
        let guard = list(&core).into_iter().find(|m| m.kind == VersionKind::Guard).unwrap();
        assert_eq!(read_version(&core, &guard.id).unwrap().items.len(), 20);
        assert_eq!(guard.author.as_deref(), Some("Ana"));
        // The guard was written while the persisted document still contained the original items.
        let bytes = store.read(&format!("boards/{}/doc.loro", core.board_id().unwrap())).unwrap();
        assert_eq!(ref_editor::Editor::from_snapshot(&bytes).unwrap().view().unwrap().items.len(), 20);
        successful(library::save(&mut core));
        successful(restore(&mut core, &guard.id));
        assert_eq!(core.board().unwrap().items().len(), 20);
    }

    #[test]
    fn restore_keeps_safety_copy() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Safety", ""));
        populate(&mut core, 4);
        let put_group = |fill: &str| Command::PutGroups {
            groups: BTreeMap::from([("g".into(), Group {
                fill: Some(fill.into()), ..Default::default()
            })]),
        };
        core.board.as_mut().unwrap().commit(put_group("#303030")).unwrap();
        successful(save_manual(&mut core, "  Art review  "));
        let saved = list(&core).into_iter().find(|m| m.kind == VersionKind::Manual).unwrap();
        assert_eq!(saved.label, "Art review");
        core.board.as_mut().unwrap().commit(Command::Delete {
            ids: vec!["n0".into(), "n1".into(), "n2".into()],
        }).unwrap();
        core.board.as_mut().unwrap().commit(Command::Rename { title: "After review".into() }).unwrap();
        core.board.as_mut().unwrap().commit(put_group("#d0d0d080")).unwrap();
        now.set(now.get() + 1000);
        let preview = preview(&core, &saved.id).unwrap();
        assert_eq!(preview.added, 3);
        successful(restore(&mut core, &saved.id));
        let safety = list(&core).into_iter().find(|m| m.kind == VersionKind::Safety).unwrap();
        assert_eq!(safety.items, 1);
        assert_eq!(safety.restored_from.as_deref(), Some(saved.id.as_str()));
        assert_eq!(read_version(&core, &safety.id).unwrap().title, "After review");
        assert_eq!(read_version(&core, &safety.id).unwrap().groups["g"].fill.as_deref(), Some("#d0d0d080"));
        assert_eq!(core.board().unwrap().items().len(), 4);
        assert_eq!(core.board().unwrap().title(), "Safety");
        assert_eq!(core.board().unwrap().groups()["g"].fill.as_deref(), Some("#303030"));
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Run(Action::Undo), &state));
        assert_eq!(core.board().unwrap().items().len(), 1);
        assert_eq!(core.board().unwrap().title(), "After review");
        assert_eq!(core.board().unwrap().groups()["g"].fill.as_deref(), Some("#d0d0d080"));
    }
}
