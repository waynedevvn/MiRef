//! Import a PureRef (`.pur`) or MiRef board file into the open board.
//!
//! A board file dropped on an open board first asks "new board" or "into this board". The second path
//! reuses [`library::prepare_board_import`] (the same `.pur` parser, the same stored originals), then
//! adds the prepared items, groups and media beside the existing content (no page frame, no wrapper)
//! with a single [`Command::PutBundle`], so one undo removes the whole import.
use std::collections::{BTreeMap, VecDeque};

use anyhow::{Context, Result, ensure};
use ref_editor::{Command, Editor, Kind, Node as BoardNode};

use crate::i18n::{tr, trf};
use crate::library::{self, MAX_FILE_BYTES, PreparedBoardImport};
use crate::panels::import_progress::{self, Progress};
use crate::tool::Tool;
use crate::ui::{ButtonKind, Node, Panel, TextStyle, Tone, Value, Widget};
use crate::{Core, Effect, OpenDisposition, OpenSource, theme};

/// Space between the existing content and the imported items, in world units.
const GAP: f64 = 80.;

/// A import waiting for its off-thread preparation.
#[derive(Clone, Debug)]
struct Running {
    job_id: u64,
    staging: String,
    target: String,
    title: String,
}

/// Pending dialog files and the queue of imports.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Files dropped while the choice dialog is open.
    pending: Vec<(String, Vec<u8>)>,
    /// Files still to import after the running one.
    queue: VecDeque<(String, Vec<u8>)>,
    running: Option<Running>,
    /// Scratch boards of cancelled jobs `(job_id, staging)`: removed once the worker reports back.
    abandoned: Vec<(u64, String)>,
}

impl State {
    /// Forget queued and running imports (the user cancelled).
    pub(crate) fn cancel(&mut self) {
        self.queue.clear();
        if let Some(run) = self.running.take() {
            self.abandoned.push((run.job_id, run.staging));
        }
    }

    pub(crate) fn pending_is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending = Vec::new();
    }

    /// Whether `id` is the scratch board of a running or cancelled import (hidden from the Library).
    pub(crate) fn is_scratch(&self, id: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.staging == id) || self.abandoned.iter().any(|(_, s)| s == id)
    }
}

/// Cancel imports and delete the scratch board of the one that was running.
pub(crate) fn cancel(core: &mut Core) {
    cut!();
    core.pur_page.cancel();
    for (_, staging) in &core.pur_page.abandoned {
        remove_staging(core, &staging);
    }
}

/// A job whose result is dropped (cancelled): delete its scratch board now the worker is done.
pub(crate) fn sweep(core: &mut Core, job_id: u64) {
    cut!();
    let (done, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut core.pur_page.abandoned).into_iter().partition(|(id, _)| *id == job_id);
    core.pur_page.abandoned = keep;
    for (_, staging) in done {
        remove_staging(core, &staging);
    }
}

pub(crate) fn is_board_file(name: &str) -> bool {
    matches!(name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str(), "pur" | "mir")
}

/// Whether the open board can take the items of a board file right now.
pub(crate) fn can_import_here(core: &Core) -> bool {
    core.caps.edit && core.caps.import && core.accepts_drop()
}

/// Show the "into this board or new board" choice for dropped board files (adds to an open dialog).
pub(crate) fn request(core: &mut Core, files: Vec<(String, Vec<u8>)>) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::ImportChoice) {
        core.pur_page.pending.clear();
    }
    core.pur_page.pending.extend(files.into_iter().filter(|(name, _)| is_board_file(name)));
    if core.pur_page.pending.is_empty() {
        return Vec::new();
    }
    core.popover = None;
    core.dialog = Some(Panel::ImportChoice);
    // A note being edited behind the modal must not keep taking keys.
    vec![Effect::EndEdit, Effect::View]
}

/// Start importing every file into the board, one after the other.
fn begin(core: &mut Core, files: Vec<(String, Vec<u8>)>) -> Vec<Effect> {
    if !can_import_here(core) {
        return vec![Effect::Error(tr("You have view access to this board.").into_owned())];
    }
    if core.pur_page.running.is_some() || core.sync.import_progress.as_ref().is_some_and(|p| !p.finished && !p.cancelled) {
        return vec![Effect::Error(tr("An import is already in progress.").into_owned())];
    }
    core.pur_page.queue = files.into();
    next(core)
}

fn next(core: &mut Core) -> Vec<Effect> {
    let Some((name, bytes)) = core.pur_page.queue.pop_front() else { return Vec::new() };
    match start(core, name, bytes) {
        Ok(effects) => effects,
        Err(err) => {
            cancel(core);
            vec![Effect::Error(err.to_string()), Effect::View]
        }
    }
}

fn import_title(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem).trim();
    if stem.is_empty() { name.to_owned() } else { stem.to_owned() }
}

fn start(core: &mut Core, name: String, bytes: Vec<u8>) -> Result<Vec<Effect>> {
    ensure!(is_board_file(&name), "{}", tr("Choose a PureRef or MiRef board."));
    ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "{}", tr("This file is too large to import (max 2 GB)."));
    if !core.caps.library {
        library::validate_media_size_for(core, bytes.len() as u64).map_err(anyhow::Error::msg)?;
    }
    let target = core.board_id.clone().context(tr("No board is open."))?;
    let staging = format!("{}{}", library::PAGE_IMPORT_PREFIX, library::fresh_id(core));
    let title = import_title(&name);
    if core.async_import {
        if core.sync.import_progress.as_ref().is_some_and(|p| !p.finished && !p.cancelled) {
            anyhow::bail!("{}", tr("An import is already in progress."));
        }
        let job_id = core.next_import_job_id();
        import_progress::start_job(core, job_id, &staging, &name, bytes.len() as u64);
        if let Some(progress) = core.sync.import_progress.as_mut() {
            progress.page = true;
        }
        core.pur_page.running = Some(Running { job_id, staging: staging.clone(), target, title });
        return Ok(vec![
            Effect::RunBoardImport { job_id, board_id: staging, name, bytes },
            Effect::View,
        ]);
    }
    let prepared = library::prepare_board_import(&staging, &name, bytes, |_| true)?;
    let warnings = prepared.warnings.clone();
    let dropped = prepared.dropped_images;
    let committed = commit_current(core, &staging, &target, prepared);
    remove_staging(core, &staging);
    let mut effects = committed?;
    if dropped > 0 {
        let n = dropped.to_string();
        effects.push(Effect::Notice(if dropped == 1 {
            tr("1 image could not be imported").into_owned()
        } else {
            trf("{count} images could not be imported", &[("count", &n)])
        }));
    }
    effects.extend(warnings.into_iter().map(Effect::Notice));
    effects.extend(next(core));
    Ok(effects)
}

/// Delete an import scratch folder. Only `~page-import-*` ids are ever removed: a real board id that
/// reaches here by mistake (e.g. a progress event with no running import) is left alone.
fn remove_staging(core: &Core, staging: &str) {
    if library::is_page_import_staging(staging) {
        let _ = core.store.remove(&format!("boards/{staging}"));
    }
}

/// Finish an off-thread import: add the items, or report the failure.
pub(crate) fn on_finish(
    core: &mut Core,
    progress: Progress,
    result: Result<PreparedBoardImport, String>,
) -> Vec<Effect> {
    cut!();
    let running = core.pur_page.running.take();
    let staging = running.as_ref().map_or_else(|| progress.board_id.clone(), |r| r.staging.clone());
    let outcome = match (result, running.as_ref()) {
        (Ok(prepared), Some(run)) => {
            let counts = (prepared.media_total, prepared.notes, prepared.dropped_images, prepared.warnings.clone());
            commit_current(core, &run.staging, &run.target, prepared)
                .map(|effects| (effects, counts))
                .map_err(|err| err.to_string())
        }
        (Ok(_), None) => Err(tr("Could not import board").into_owned()),
        (Err(message), _) => Err(message),
    };
    remove_staging(core, &staging);
    match outcome {
        Ok((mut effects, (_, _, dropped, _))) => {
            // No summary dialog after an import (owner 02/12: users don't care about conversion warnings);
            // only dropped images get a notice.
            import_progress::clear(core);
            if dropped > 0 {
                let n = dropped.to_string();
                effects.push(Effect::Notice(if dropped == 1 {
                    tr("1 image could not be imported").into_owned()
                } else {
                    trf("{count} images could not be imported", &[("count", &n)])
                }));
            }
            effects.extend(next(core));
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        Err(message) => {
            cancel(core);
            import_progress::clear(core);
            crate::panels::toasts::push_error(core, tr("Could not import board"), message.clone());
            vec![Effect::Error(message), Effect::View]
        }
    }
}

/// Add a prepared board import to the open board, beside its content (one undo step).
fn commit_current(
    core: &mut Core,
    staging: &str,
    target: &str,
    mut prepared: PreparedBoardImport,
) -> Result<Vec<Effect>> {
    ensure!(
        core.board.is_some() && core.board_id.as_deref() == Some(target),
        "{}",
        tr("The board was closed before the import finished.")
    );
    ensure!(can_import_here(core), "{}", tr("You have view access to this board."));
    let view = Editor::from_snapshot(&prepared.snapshot)?.view()?;
    let items = view.items;
    ensure!(!items.is_empty(), "{}", tr("Nothing to import."));

    // Build the command first (cheap; rejects empty/non-finite content), then publish originals
    // (idempotent, verified by the store), then commit, then the catalogue. A blob is never removed
    // here: one this import left unreferenced is a harmless orphan the blob GC collects, while
    // deleting it could destroy a blob the board already used.
    let center = core.camera.to_world(core.viewport_center());
    let board = core.board.as_mut().context("No board is open.")?;
    let command = bundle(board, items, view.groups, center)?;
    let new_ids: Vec<String> = match &command {
        Command::PutBundle { items, .. } => items.iter().map(|n| n.id.clone()).collect(),
        _ => unreachable!("bundle builds a PutBundle"),
    };
    if !core.caps.library {
        ensure!(
            prepared.assets.len() <= core.media_limits.max_files,
            "{}",
            tr("This file has too many images for this device.")
        );
        for asset in prepared.assets.values() {
            library::validate_media_size_for(core, asset.size).map_err(anyhow::Error::msg)?;
        }
    }
    let board_id = core.board_id.clone();
    for hash in prepared.assets.keys() {
        let bytes = match prepared.blobs.remove(hash) {
            Some(bytes) => bytes,
            None => {
                let path = library::blob_path(Some(staging), hash).context(tr("Invalid blob path"))?;
                core.store.read(&path).with_context(|| trf("Missing imported media {hash}", &[("hash", hash)]))?
            }
        };
        library::publish_blob(core, board_id.as_deref(), hash, &bytes)?;
    }
    core.end_crop_scale_group();
    let mut effects = core.commit_board(command);
    if let Some(message) = effects.iter().find_map(|e| match e {
        Effect::Error(message) => Some(message.clone()),
        _ => None,
    }) {
        anyhow::bail!(message);
    }
    // The import is committed: never undo it. A failed catalogue write is retried on the next save.
    for asset in prepared.assets.values() {
        let _ = library::record_stored_asset(core, asset.clone(), false);
    }
    if let Err(err) = library::flush_assets(core) {
        core.library.assets_unflushed = true;
        effects.push(Effect::Error(err.to_string()));
    }
    core.selection = new_ids;
    core.tool = Tool::Select;
    effects.push(Effect::Selection);
    effects.push(Effect::View);
    Ok(effects)
}

/// The one command that adds `items` and their groups: fresh ids, original sizes and relative
/// positions, placed in a free spot to the right of the existing content (centred on an empty board).
fn bundle(
    board: &mut crate::doc::Board,
    mut items: Vec<BoardNode>,
    groups: BTreeMap<String, ref_editor::Group>,
    center: [f64; 2],
) -> Result<Command> {
    // A `.mir` brings its own page frames: the content lands directly in the board, so drop them.
    let page_ids: Vec<String> = items.iter().filter(|n| n.kind == Kind::Page).map(|n| n.id.clone()).collect();
    items.retain(|n| n.kind != Kind::Page);
    for item in &mut items {
        if item.group.as_ref().is_some_and(|g| page_ids.contains(g)) {
            item.group = None;
        }
    }
    ensure!(!items.is_empty(), "{}", tr("Nothing to import."));
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for item in &items {
        let [x, y, w, h] = crate::arrange::bounds(item);
        if [x, y, w, h].iter().all(|v| v.is_finite()) {
            min = [min[0].min(x), min[1].min(y)];
            max = [max[0].max(x + w), max[1].max(y + h)];
        }
    }
    ensure!(min[0].is_finite() && max[0].is_finite(), "{}", tr("Nothing to import."));
    let (width, height) = (max[0] - min[0], max[1] - min[1]);

    let existing = board.items();
    let origin = if existing.is_empty() {
        [center[0] - width / 2., center[1] - height / 2.]
    } else {
        let bounds: Vec<[f64; 4]> = existing.iter().map(|n| crate::arrange::bounds(n)).filter(|b| b.iter().all(|v| v.is_finite())).collect();
        let right = bounds.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
        let top = bounds.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        if right.is_finite() && top.is_finite() { [right + GAP, top] } else { [center[0] - width / 2., center[1] - height / 2.] }
    };
    let base_z = board.committed_max_z();

    let (dx, dy) = (origin[0] - min[0], origin[1] - min[1]);
    items.sort_by(|a, b| a.z.total_cmp(&b.z));
    let mut ids = BTreeMap::new();
    for item in &items {
        ids.insert(item.id.clone(), crate::ops::fresh_id(board));
    }
    let mut group_ids = BTreeMap::new();
    for id in groups.keys() {
        group_ids.insert(id.clone(), crate::ops::fresh_id(board));
    }
    let mut placed = Vec::with_capacity(items.len());
    for (index, mut item) in items.into_iter().enumerate() {
        item.id = ids[&item.id].clone();
        item.group = item.group.as_ref().and_then(|g| group_ids.get(g).cloned());
        item.start_binding = item.start_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.end_binding = item.end_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.parent_id = item.parent_id.as_ref().and_then(|id| ids.get(id).cloned());
        item.x += dx;
        item.y += dy;
        item.z = base_z + 1. + index as f64;
        placed.push(item);
    }
    let groups = groups
        .into_iter()
        .map(|(id, mut group)| {
            group.parent = group.parent.as_ref().and_then(|p| group_ids.get(p).cloned());
            (group_ids[&id].clone(), group)
        })
        .collect();
    Ok(Command::PutBundle { groups, items: placed })
}

fn button(id: &str, label: String, kind: ButtonKind) -> Node {
    Node::leaf(id, Widget::ActionButton { label, icon: None, shortcut: None, kind, disabled: false })
}

/// Build the choice dialog for dropped board files.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::ImportChoice) {
        return None;
    }
    let files = &core.pur_page.pending;
    let first = files.first()?;
    let many = files.len() > 1;
    let title = if many {
        trf("Import {count} board files", &[("count", &files.len().to_string())])
    } else {
        trf("Import {name}", &[("name", &first.0)])
    };
    let both = core.caps.library;
    let body = match (many, both) {
        (false, true) => tr("Add it to this board, or open it as its own board?"),
        (true, true) => tr("Add each file to this board, or open each as its own board?"),
        (false, false) => tr("Add it to this board."),
        (true, false) => tr("Add each file to this board."),
    };
    let mut children = vec![Node::leaf(
        "import-choice:body",
        Widget::TextStyled { text: body.into_owned(), tone: Tone::Muted, style: TextStyle::CaptionWrap },
    )];
    if many {
        let names = files
            .iter()
            .take(6)
            .enumerate()
            .map(|(i, (name, _))| {
                Node::leaf(format!("import-choice:file:{i}"), Widget::Text { text: name.clone(), tone: Tone::Normal })
            })
            .collect();
        children.push(Node::with("import-choice:files", Widget::Stack { gap: theme::SPACE_4 }, names));
    }
    let mut actions = vec![button("import-choice:cancel", tr("Cancel").into_owned(), ButtonKind::Surface)];
    if both {
        actions.push(button("import-choice:board", tr("New board").into_owned(), ButtonKind::Surface));
    }
    actions.push(button("import-choice:current", tr("Into this board").into_owned(), ButtonKind::Gold));
    children.push(Node::with("import-choice:foot", Widget::Row { gap: theme::SPACE_8 }, actions));
    Some(Node::with("import-choice", Widget::Dialog { title }, children))
}

/// Handle the dialog buttons: into this board (default), board, cancel or close.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::ImportChoice) || value != Value::Click {
        return Vec::new();
    }
    match id {
        "import-choice:current" => {
            let files = std::mem::take(&mut core.pur_page.pending);
            core.dialog = None;
            let mut effects = begin(core, files);
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
        "import-choice:board" if core.caps.library => {
            let mut files = std::mem::take(&mut core.pur_page.pending);
            core.dialog = None;
            if !core.caps.tabs {
                files.truncate(1);
            }
            let mut effects = Vec::new();
            for (name, bytes) in files {
                effects.extend(core.open_or_intent(OpenSource::BoardFile { name, bytes }, OpenDisposition::Default));
            }
            effects.push(Effect::View);
            effects
        }
        "import-choice" | "import-choice:cancel" => {
            core.pur_page.pending.clear();
            core.dialog = None;
            vec![Effect::View]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{setup, successful};
    use crate::ui::Panel;
    use crate::{Event, Store, action::Action};
    use ref_editor::Group;

    fn png(shade: u8) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(16, 12, image::Rgba([shade, 20, 100, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    /// A `.pur` with two grouped images and a note, exported from a scratch board.
    fn study_pur() -> Vec<u8> {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Study", ""));
        crate::library::tests::populate(&mut core, 1);
        successful(library::file(&mut core, "add-media", "a.png", png(10)));
        successful(library::file(&mut core, "add-media", "b.png", png(200)));
        let images: Vec<String> = core.board().unwrap().items().iter().filter(|n| n.kind == Kind::Image).map(|n| n.id.clone()).collect();
        let board = core.board.as_mut().unwrap();
        let groups = BTreeMap::from([("g1".to_owned(), Group { name: "Refs".into(), parent: None, fill: None, ..Default::default() })]);
        board.commit(Command::PutGroups { groups }).unwrap();
        let fields = serde_json::Map::from_iter([("group".to_owned(), serde_json::json!("g1"))]);
        board.commit(Command::Patch { ids: images, fields }).unwrap();
        library::export_pur(&mut core)
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
            .expect("pur bytes")
    }

    fn open_board() -> Core {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Target", ""));
        crate::library::tests::populate(&mut core, 1);
        core
    }

    fn ui(core: &mut Core, id: &str) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ImportChoice, id.into(), Value::Click), &state)
    }

    fn drop_file(core: &mut Core, name: &str, bytes: &[u8]) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(Event::File { purpose: "drop".into(), name: name.into(), bytes: bytes.to_vec() }, &state)
    }

    fn page_assets(core: &Core) -> Vec<String> {
        let mut hashes: Vec<String> =
            core.board().unwrap().items().iter().filter_map(|n| n.asset.clone()).collect();
        hashes.sort();
        hashes
    }

    #[test]
    fn drop_on_open_board_asks_then_adds_items_beside_content_with_groups_and_originals() {
        let pur = study_pur();
        // What the board import stores for the same file.
        let (mut reference, _, _) = setup();
        successful(library::file(&mut reference, "import", "Study.pur", pur.clone()));
        let want_assets = page_assets(&reference);
        assert_eq!(want_assets.len(), 2);

        let mut core = open_board();
        let old: Vec<BoardNode> = core.board().unwrap().items().into_iter().cloned().collect();
        let before = old.len();
        let effects = drop_file(&mut core, "Study.pur", &pur);
        assert!(!effects.iter().any(|e| matches!(e, Effect::OpenIntent(_) | Effect::Error(_))), "{effects:?}");
        assert_eq!(core.dialog, Some(Panel::ImportChoice));
        let tree = core.panel(Panel::ImportChoice).unwrap();
        assert!(tree.find("import-choice:current").is_some() && tree.find("import-choice:board").is_some());
        assert!(tree.find("import-choice:page").is_none(), "no page choice any more");
        assert_eq!(core.board().unwrap().items().len(), before, "nothing changes before the choice");

        successful(ui(&mut core, "import-choice:current"));
        assert_eq!(core.dialog, None);
        let items = core.board().unwrap().items();
        assert!(items.iter().all(|n| n.kind != Kind::Page), "no page frame");
        assert_eq!(items.len(), before + 3, "2 images + note, no wrapper");
        let added: Vec<&&BoardNode> = items.iter().filter(|n| !old.iter().any(|o| o.id == n.id)).collect();
        assert_eq!(core.selection.len(), 3);
        assert!(added.iter().all(|n| core.selection.contains(&n.id)), "imported items are selected");
        assert_eq!(page_assets(&core), want_assets, "same originals as the board import");
        for hash in &want_assets {
            assert_eq!(library::blob(&core, hash), library::blob(&reference, hash));
        }
        let board = core.board().unwrap();
        let grouped: Vec<_> = items.iter().filter(|n| n.group.is_some()).collect();
        assert_eq!(grouped.len(), 2);
        let gid = grouped[0].group.clone().unwrap();
        assert_eq!(board.groups().get(&gid).map(|g| g.name.as_str()), Some("Refs"));
        // Free spot: nothing imported overlaps what was already there.
        let overlaps = |a: &BoardNode, b: &BoardNode| {
            let (a, b) = (crate::arrange::bounds(a), crate::arrange::bounds(b));
            a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
        };
        for n in &added {
            assert!(old.iter().all(|o| !overlaps(n, o)), "{} overlaps existing content", n.id);
        }

        // One undo removes the whole import.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let after = core.board().unwrap().items();
        assert_eq!(after.len(), before);
        assert!(board_groups_empty(&core));
    }

    fn board_groups_empty(core: &Core) -> bool {
        core.board().unwrap().groups().is_empty()
    }

    #[test]
    fn home_screen_cancel_board_choice_and_batches() {
        let pur = study_pur();
        // Home screen: no dialog, the board opens as before.
        let (mut home, _, _) = setup();
        let effects = drop_file(&mut home, "Study.pur", &pur);
        assert!(effects.iter().any(|e| matches!(e, Effect::OpenIntent(_))), "{effects:?}");
        assert_eq!(home.dialog, None);

        // Cancel leaves the board untouched.
        let mut core = open_board();
        let before = core.board().unwrap().items().len();
        drop_file(&mut core, "Study.pur", &pur);
        ui(&mut core, "import-choice:cancel");
        assert_eq!((core.dialog, core.board().unwrap().items().len()), (None, before));

        // "New board" opens every file as a board.
        drop_file(&mut core, "Study.pur", &pur);
        let effects = ui(&mut core, "import-choice:board");
        assert!(effects.iter().any(|e| matches!(e, Effect::OpenIntent(i) if matches!(&i.source, OpenSource::BoardFile { name, .. } if name == "Study.pur"))));

        // Two files dropped together share one dialog and import together (Enter = into this board).
        drop_file(&mut core, "One.pur", &pur);
        drop_file(&mut core, "Two.pur", &pur);
        assert_eq!(core.pur_page.pending.len(), 2);
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Key(crate::keys::parse("enter").unwrap()), &state));
        let items = core.board().unwrap().items();
        assert_eq!(items.iter().filter(|n| n.kind == Kind::Image).count(), 4, "both files added");
        assert!(items.iter().all(|n| n.kind != Kind::Page));
    }

    #[test]
    fn async_import_uses_staging_board_and_commits_into_the_open_board() {
        let pur = study_pur();
        let (mut core, store, _) = setup();
        successful(library::create(&mut core, "Target", ""));
        let target = core.board_id().unwrap().to_owned();
        core.set_async_import(true);
        let state = core.ui_state(false, false);
        drop_file(&mut core, "Study.pur", &pur);
        let picked = ui(&mut core, "import-choice:current");
        let (job_id, staging, name, bytes) = picked
            .into_iter()
            .find_map(|e| match e {
                Effect::RunBoardImport { job_id, board_id, name, bytes } => Some((job_id, board_id, name, bytes)),
                _ => None,
            })
            .expect("RunBoardImport");
        assert_ne!(staging, target, "the open board is never the import's scratch board");
        assert!(core.sync.import_progress.as_ref().is_some_and(|p| p.page));
        // The shell prepares off-thread and writes the blobs under the scratch board.
        let mut prepared = library::prepare_board_import(&staging, &name, bytes, |_| true).unwrap();
        for (hash, blob) in std::mem::take(&mut prepared.blobs) {
            store.write(&library::blob_path(Some(&staging), &hash).unwrap(), &blob).unwrap();
        }
        successful(core.dispatch(Event::ImportFinish { job_id, result: Ok(prepared) }, &state));
        assert_eq!(core.board_id(), Some(target.as_str()));
        assert!(core.board().unwrap().items().iter().all(|n| n.kind != Kind::Page));
        assert_eq!(page_assets(&core).len(), 2);
        assert!(core.board().unwrap().items().iter().filter_map(|n| n.asset.as_ref()).all(|h| library::blob(&core, h).is_some()));
        assert!(store.list(&format!("boards/{staging}")).is_empty(), "scratch board removed");
        assert!(core.sync.import_progress.is_none());
    }

    #[test]
    fn second_import_is_refused_and_cancelled_scratch_is_hidden_and_swept() {
        let pur = study_pur();
        let (mut core, store, _) = setup();
        successful(library::create(&mut core, "Target", ""));
        core.set_async_import(true);
        let state = core.ui_state(false, false);
        let file = |core: &mut Core| {
            drop_file(core, "A.pur", &pur);
            ui(core, "import-choice:current")
        };
        let first = file(&mut core);
        let (job_id, staging) = first
            .iter()
            .find_map(|e| match e { Effect::RunBoardImport { job_id, board_id, .. } => Some((*job_id, board_id.clone())), _ => None })
            .expect("RunBoardImport");
        // The scratch folder can never pass for a board in any tab.
        assert!(library::is_page_import_staging(&staging) && !library::valid_id(&staging), "{staging}");
        // A second import does not wipe the running one.
        let second = file(&mut core);
        assert!(second.iter().any(|e| matches!(e, Effect::Error(_))), "{second:?}");
        assert!(core.pur_page.running.as_ref().is_some_and(|r| r.job_id == job_id));
        // The scratch board is not a Library entry while the job runs.
        store.write(&format!("boards/{staging}/blobs/x"), b"x").unwrap();
        assert!(core.pur_page.is_scratch(&staging));
        // Cancel, then the worker still finishes: the scratch board is deleted when it reports.
        ui_progress_cancel(&mut core);
        store.write(&format!("boards/{staging}/blobs/y"), b"y").unwrap();
        assert!(core.pur_page.is_scratch(&staging));
        let prepared = library::prepare_board_import(&staging, "A.pur", pur.clone(), |_| true).unwrap();
        core.dispatch(Event::ImportFinish { job_id, result: Ok(prepared) }, &state);
        assert!(store.list(&format!("boards/{staging}")).is_empty());
        assert!(!core.pur_page.is_scratch(&staging));
    }

    #[test]
    fn staging_cleanup_never_removes_a_real_board() {
        let (core, store, _) = setup();
        store.write("boards/realboard1/blobs/x", b"x").unwrap();
        remove_staging(&core, "realboard1");
        assert!(!store.list("boards/realboard1").is_empty(), "a real board id is never deleted as scratch");
        let scratch = format!("{}abc123", library::PAGE_IMPORT_PREFIX);
        store.write(&format!("boards/{scratch}/blobs/x"), b"x").unwrap();
        remove_staging(&core, &scratch);
        assert!(store.list(&format!("boards/{scratch}")).is_empty());
    }

    #[test]
    fn startup_sweep_removes_only_page_import_scratch_folders() {
        let (core, store, _) = setup();
        let scratch = format!("{}abc-1", library::PAGE_IMPORT_PREFIX);
        store.write(&format!("boards/{scratch}/blobs/x"), b"x").unwrap();
        store.write("boards/real-1/doc.loro", b"d").unwrap();
        store.write("boards/~other/x", b"o").unwrap();
        assert!(!library::is_page_import_staging("~page-import-../x") && !library::is_page_import_staging("real-1"));
        library::sweep_page_import_staging(&*core.store);
        let mut left = store.list("boards");
        left.sort();
        assert_eq!(left, vec!["real-1".to_owned(), "~other".to_owned()]);
    }

    #[test]
    fn failed_catalog_write_keeps_the_items_and_their_blobs_and_retries_on_save() {
        let pur = study_pur();
        let (mut core, store, _) = setup();
        successful(library::create(&mut core, "Target", ""));
        crate::library::tests::populate(&mut core, 1);
        let target = core.board_id().unwrap().to_owned();
        let catalog = format!("boards/{target}/assets.json");
        store.write(&catalog, b"not json").unwrap();
        drop_file(&mut core, "Study.pur", &pur);
        let effects = ui(&mut core, "import-choice:current");
        assert!(effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert_eq!(core.board().unwrap().items().iter().filter(|n| n.kind == Kind::Image).count(), 2, "items kept");
        let hashes = page_assets(&core);
        assert_eq!(hashes.len(), 2);
        assert!(hashes.iter().all(|h| library::blob(&core, h).is_some()), "no blob deleted");
        // The next save writes the catalogue once it can.
        store.remove(&catalog).unwrap();
        core.library.dirty = true;
        library::save(&mut core);
        let saved: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&store.read(&catalog).unwrap()).unwrap();
        assert!(hashes.iter().all(|h| saved.contains_key(h)), "{saved:?}");
        assert!(!core.library.assets_unflushed);
    }

    fn ui_progress_cancel(core: &mut Core) {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ImportProgress, "import-progress:cancel".into(), Value::Click), &state);
    }

    #[test]
    fn choice_dialog_is_modal_and_frees_its_files() {
        let pur = study_pur();
        let mut core = open_board();
        let before = core.board().unwrap().items().len();
        drop_file(&mut core, "Study.pur", &pur);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(crate::keys::parse("delete").unwrap()), &state);
        // macOS menu shortcuts arrive as commands and menu clicks, text keys from an open editor.
        core.selection = core.board().unwrap().items().iter().map(|n| n.id.clone()).collect();
        core.dispatch(Event::Run(Action::Delete), &state);
        core.dispatch(Event::Run(Action::Duplicate), &state);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:edit:select-all".into(), Value::Click), &state);
        assert!(core.dispatch(Event::TextKey(crate::keys::parse("backspace").unwrap()), &state).is_empty());
        assert_eq!(core.dialog, Some(Panel::ImportChoice));
        assert_eq!(core.board().unwrap().items().len(), before, "nothing reached the board");
        core.dispatch(Event::Key(crate::keys::parse("escape").unwrap()), &state);
        assert_eq!((core.dialog, core.board().unwrap().items().len()), (None, before));
        assert!(core.pur_page.pending.is_empty());
        // The web dialog sends Enter on itself as a panel key: it takes the default (into this board).
        drop_file(&mut core, "Study.pur", &pur);
        let enter = crate::keys::parse("enter").unwrap();
        successful(core.dispatch(Event::UiKey { panel: Panel::ImportChoice, id: "import-choice".into(), chord: enter, text: String::new() }, &state));
        assert_eq!(core.dialog, None);
        assert_eq!(core.board().unwrap().items().iter().filter(|n| n.kind == Kind::Image).count(), 2);
        // Any other way out of the dialog frees the buffers too.
        drop_file(&mut core, "Study.pur", &pur);
        core.dialog = None;
        core.dispatch(Event::Key(crate::keys::parse("a").unwrap()), &state);
        assert!(core.pur_page.pending.is_empty());
    }

    #[test]
    fn new_page_default_fill_is_dark_and_import_flattens_mir_pages() {
        let page = crate::tool::place(Tool::Page, [0., 0.], 1., 0).unwrap();
        assert_eq!(page.fill, crate::tool::PAGE_FILL, "new pages start dark, never white");
        let mut core = open_board();
        let mut note = crate::tool::place(Tool::Note, [10., 10.], 1., 0).unwrap();
        note.id = "n".into();
        let board = core.board.as_mut().unwrap();
        let mut page = page;
        page.id = "p".into();
        assert!(bundle(board, vec![page.clone()], BTreeMap::new(), [0., 0.]).is_err(), "an empty page is nothing to import");
        let Command::PutBundle { items, .. } = bundle(board, vec![page, note], BTreeMap::new(), [0., 0.]).unwrap() else { panic!() };
        assert_eq!(items.len(), 1);
        assert!(items.iter().all(|n| n.kind != Kind::Page));
    }

    #[test]
    fn page_import_entry_points_are_gone() {
        let mut core = open_board();
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::File { purpose: "import-page".into(), name: "A.pur".into(), bytes: study_pur() }, &state);
        assert!(!effects.iter().any(|e| matches!(e, Effect::RunBoardImport { .. })));
        assert!(core.panel(Panel::Layers).and_then(|t| t.find("layers:import-page").cloned()).is_none());
    }
}
