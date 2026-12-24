//! Deleted boards. They stay on this device for 30 days, then go for good.
//!
//! `trash/<id>/board` is the board's folder, `trash/<id>/state` what this device knew about sharing it, and
//! `trash/<id>/entry.json` what the list shows.

use crate::access;
use crate::i18n::tr;
use crate::library::{self, BoardPreview};
use crate::{Core, Store};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a deleted board is kept.
pub const KEEP_MS: u64 = 30 * DAY_MS;
/// How often a running app looks for boards kept long enough.
const SWEEP_MS: u64 = 60 * 60 * 1000;

/// A board in the trash.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    /// Its folder in the trash: the same board can be here more than once.
    #[serde(skip)]
    pub id: String,
    pub board: String,
    pub title: String,
    pub deleted_ms: u64,
    pub preview: BoardPreview,
    /// It was taken away from everyone: its old links and online copy are gone for good, so it comes back as a new
    /// board that is not shared.
    pub(crate) as_new: bool,
    /// The online copy that stays and is not offered on this device meanwhile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hidden: Option<String>,
    /// The board joined by itself when it was opened.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    joins: bool,
}

impl Entry {
    /// Whole days left before it goes, at least one.
    pub fn days_left(&self, now_ms: u64) -> u64 {
        (self.deleted_ms.saturating_add(KEEP_MS).saturating_sub(now_ms)).div_ceil(DAY_MS).clamp(1, KEEP_MS / DAY_MS)
    }
}

/// What this device knew about sharing a board, read before it leaves the board.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known { files: Vec<(String, Vec<u8>)>, joins: bool }

impl Known {
    pub(crate) fn read(core: &Core, board: &str) -> Self {
        Self {
            files: access::state_files(board).into_iter().filter_map(|n| core.store.read(&n).map(|b| (n, b))).collect(),
            joins: crate::sync::config(core, board).lan,
        }
    }
}

/// How a board goes to the trash.
#[derive(Clone, Debug, Default)]
pub(crate) struct Kind {
    pub(crate) as_new: bool,
    pub(crate) hidden: Option<String>,
    pub(crate) known: Known,
}

fn dir(id: &str) -> String { format!("trash/{id}") }

fn board_dir(id: &str) -> String { format!("trash/{id}/board") }

/// Move the closed board here. Nothing is lost when a step fails: the board stays where it was.
pub(crate) fn put(core: &Core, board: &str, kind: &Kind) -> Result<()> {
    ensure!(library::valid_id(board), "Invalid board id");
    let summary = library::list(core).into_iter().find(|b| b.id == board);
    let (title, preview) = summary.map(|b| (b.title, b.preview)).unwrap_or_default();
    let now = core.device.now_ms();
    let entry = Entry {
        id: String::new(), board: board.into(), title, deleted_ms: now, preview, as_new: kind.as_new,
        hidden: kind.hidden.clone(), joins: kind.known.joins,
    };
    let store = &*core.store;
    // The same board may have been deleted, opened from its link and deleted again: both stay.
    let mut id = blake3::hash(format!("{board} {now}").as_bytes()).to_hex()[..32].to_owned();
    while !store.list(&dir(&id)).is_empty() { id.push('x'); }
    let moved = (|| -> std::io::Result<()> {
        for (name, bytes) in &kind.known.files { store.write(&format!("{}/state/{name}", dir(&id)), bytes)?; }
        store.write(&format!("{}/entry.json", dir(&id)), &serde_json::to_vec(&entry)?)?;
        store.rename(&format!("boards/{board}"), &board_dir(&id))
    })();
    if let Err(error) = moved {
        // The copying `rename` may have got through before it failed to clear the original.
        if store.exists(&format!("boards/{board}/doc.loro")) { let _ = store.remove(&dir(&id)); }
        return Err(error.into());
    }
    Ok(())
}

fn entry(store: &dyn Store, id: &str) -> Option<Entry> {
    if !library::valid_id(id) || !store.exists(&format!("{}/doc.loro", board_dir(id))) { return None; }
    let mut entry: Entry = store.read(&format!("{}/entry.json", dir(id)))
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    entry.id = id.into();
    Some(entry)
}

/// The deleted boards, newest first.
pub fn list(core: &Core) -> std::rc::Rc<Vec<Entry>> {
    cut!();
    let epoch = library::catalog_epoch();
    if let Some((at, entries)) = core.library.trash.borrow().as_ref() && *at == epoch { return entries.clone(); }
    let mut entries: Vec<Entry> = core.store.list("trash").iter().filter_map(|id| entry(&*core.store, id)).collect();
    entries.sort_by(|a, b| b.deleted_ms.cmp(&a.deleted_ms).then_with(|| a.id.cmp(&b.id)));
    let entries = std::rc::Rc::new(entries);
    *core.library.trash.borrow_mut() = Some((epoch, entries.clone()));
    entries
}

/// A picture of a board that is in the trash.
pub(crate) fn blob(core: &Core, id: &str, hash: &str) -> Option<Vec<u8>> {
    if !library::valid_id(id) || !library::valid_hash(hash) { return None; }
    core.store.read(&format!("{}/blobs/{hash}", board_dir(id)))
}

/// Put the board that was deleted last under this board id back (Undo).
pub(crate) fn undo(core: &mut Core, board: &str) -> Result<String> {
    let id = list(core).iter().find(|e| e.board == board).map(|e| e.id.clone());
    restore(core, &id.unwrap_or_default())
}

/// Put a deleted board back. The board id it has now: one that was taken away from everyone gets a new one, and so does
/// one that came back here by other means meanwhile.
pub fn restore(core: &mut Core, id: &str) -> Result<String> {
    ensure!(!crate::EMBED, "No library");
    let Some(entry) = entry(&*core.store, id) else { anyhow::bail!("{}", tr("This board is no longer in the trash.")) };
    let here = |core: &Core| core.store.exists(&format!("boards/{}/doc.loro", entry.board));
    let restored = if entry.as_new || !library::valid_id(&entry.board) || here(core) {
        library::copy_folder(core, &entry.board, &board_dir(id), Some(&entry.title))?.0
    } else {
        let board = entry.board.clone();
        access::forget(core, &board);
        // Before the board: without them someone else's board would look like this person's own.
        for name in access::state_files(&board) {
            if let Some(bytes) = core.store.read(&format!("{}/state/{name}", dir(id))) { core.store.write(&name, &bytes)?; }
        }
        let mut config = crate::sync::config(core, &board);
        if config.lan != entry.joins {
            config.lan = entry.joins;
            crate::sync::set_config(core, &board, &config)?;
        }
        if let Err(error) = core.store.rename(&board_dir(id), &format!("boards/{board}")) {
            if !here(core) { access::forget(core, &board); }
            return Err(error.into());
        }
        crate::keep::reload(core, &board);
        if let Some(keep) = &entry.hidden { crate::devsync::unhide(core, keep); }
        board
    };
    let _ = core.store.remove(&dir(id));
    access::changed();
    library::invalidate_cache(core);
    Ok(restored)
}

/// Delete boards of the trash for good.
pub fn delete_forever(core: &Core, ids: &[String]) -> Result<()> {
    ensure!(!crate::EMBED, "No library");
    let result = ids.iter().filter(|id| library::valid_id(id)).try_for_each(|id| core.store.remove(&dir(id)));
    library::invalidate_cache(core);
    Ok(result?)
}

/// Let go of the boards kept long enough. `true` when something went.
pub fn sweep(store: &dyn Store, now_ms: u64) -> bool {
    cut!();
    let mut any = false;
    for id in store.list("trash") {
        if !library::valid_id(&id) { continue; }
        let path = format!("{}/entry.json", dir(&id));
        let found: Option<Entry> = store.read(&path).and_then(|b| serde_json::from_slice(&b).ok());
        match found.filter(|e| e.deleted_ms > 0) {
            // Also one whose files are not all here (a folder still syncing): it goes with its time, not before.
            Some(found) if now_ms.saturating_sub(found.deleted_ms) >= KEEP_MS => any |= store.remove(&dir(&id)).is_ok(),
            Some(_) => {}
            // Its date is unreadable: the 30 days start now.
            None if store.exists(&format!("{}/doc.loro", board_dir(&id))) => {
                let entry = Entry { deleted_ms: now_ms, as_new: true, ..Default::default() };
                if let Ok(bytes) = serde_json::to_vec(&entry) { let _ = store.write(&path, &bytes); }
            }
            None => {}
        }
    }
    any
}

/// [`sweep`] once an hour while the app runs.
pub(crate) fn tick(core: &mut Core) -> Vec<crate::Effect> {
    let now = core.device.now_ms();
    if !core.caps.library || now.saturating_sub(core.library.trash_swept) < SWEEP_MS { return Vec::new(); }
    core.library.trash_swept = now;
    if !sweep(&*core.store, now) { return Vec::new(); }
    library::invalidate_cache(core);
    vec![crate::Effect::View]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{populate, setup, successful};

    fn files(core: &Core, dir: &str) -> usize { core.store.list(dir).len() }

    fn bin(core: &mut Core, board: &str) {
        let known = Known::read(core, board);
        successful(library::trash(core, board, Kind { known, ..Default::default() }));
    }

    fn days(core: &Core, now: u64) -> u64 { list(core)[0].days_left(now) }

    #[test]
    fn a_deleted_board_comes_back_as_it_was_and_goes_after_30_days() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Mood", ""));
        populate(&mut core, 3);
        let id = core.board_id.clone().unwrap();
        core.store.write(&format!("access/{id}.links.json"), b"{}").unwrap();
        let mut config = crate::sync::config(&core, &id);
        config.lan = true;
        crate::sync::set_config(&core, &id, &config).unwrap();
        // The last edit was not saved yet.
        core.library.dirty = true;
        let known = Known::read(&core, &id);
        // As leaving a shared board does.
        crate::sync::leave(&mut core, &id);
        successful(library::trash(&mut core, &id, Kind { known, ..Default::default() }));
        assert!(core.board.is_none() && library::list(&core).is_empty() && !core.store.exists(&format!("access/{id}.links.json")));
        let entry = list(&core)[0].clone();
        assert_eq!((entry.board.as_str(), entry.title.as_str(), entry.days_left(now.get())), (id.as_str(), "Mood", 30));

        assert_eq!(undo(&mut core, &id).unwrap(), id);
        assert!(list(&core).is_empty() && core.store.exists(&format!("access/{id}.links.json")));
        assert!(crate::sync::config(&core, &id).lan, "it joins by itself again");
        assert_eq!(library::list(&core)[0].item_count, 3);
        assert_eq!(files(&core, "trash"), 0);

        bin(&mut core, &id);
        now.set(now.get() + KEEP_MS - 1);
        assert!(!sweep(&*core.store, now.get()));
        assert_eq!(days(&core, now.get()), 1);
        now.set(now.get() + 1);
        assert!(sweep(&*core.store, now.get()));
        library::invalidate_cache(&core);
        assert!(list(&core).is_empty() && undo(&mut core, &id).is_err());
    }

    #[test]
    fn a_board_taken_from_everyone_comes_back_as_a_new_one_with_its_history_and_links() {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Mood", ""));
        populate(&mut core, 2);
        successful(crate::versions::save_manual(&mut core, "Review"));
        let id = core.board_id.clone().unwrap();
        let links = crate::linked_images::links_path(&id);
        core.store.write(&links, b"{\"v\":1,\"links\":{}}").unwrap();
        // An edit whose save failed before a restart.
        let mut doc = crate::doc::Board::from_snapshot(&core.store.read(&format!("boards/{id}/doc.loro")).unwrap(), 9).unwrap();
        let before = doc.version();
        doc.commit(ref_editor::Command::Rename { title: "Renamed".into() }).unwrap();
        core.store.write(&format!("boards/{id}/pending.loro"), &doc.updates_since(&before).unwrap()).unwrap();
        (core.board, core.board_id) = (None, None);
        successful(library::trash(&mut core, &id, Kind { as_new: true, ..Default::default() }));
        let new = undo(&mut core, &id).unwrap();
        assert_ne!(new, id);
        let boards = library::list(&core);
        assert_eq!((boards.len(), boards[0].id.as_str(), boards[0].item_count), (1, new.as_str(), 2));
        assert!(core.store.exists(&crate::linked_images::links_path(&new)));
        assert!(!core.store.exists(&format!("boards/{id}/doc.loro")) && list(&core).is_empty());
        successful(library::open(&mut core, &new));
        assert_eq!(core.board.as_ref().unwrap().title(), "Renamed");
        assert!(crate::versions::list(&core).iter().any(|v| v.label == "Review"));
    }

    #[test]
    fn the_same_board_deleted_twice_is_there_twice_and_both_come_back() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Mood", ""));
        let id = core.board_id.clone().unwrap();
        let first = core.store.read(&format!("boards/{id}/doc.loro")).unwrap();
        bin(&mut core, &id);
        now.set(now.get() + 5_000);
        // Back from its link, then deleted again.
        core.store.write(&format!("boards/{id}/doc.loro"), &first).unwrap();
        library::invalidate_cache(&core);
        bin(&mut core, &id);
        assert_eq!(list(&core).len(), 2);
        assert_eq!(undo(&mut core, &id).unwrap(), id);
        assert_ne!(undo(&mut core, &id).unwrap(), id, "the id is taken: it comes back beside the other");
        assert_eq!((library::list(&core).len(), list(&core).len()), (2, 0));
    }

    #[test]
    fn a_sweep_never_takes_a_board_whose_date_or_files_are_unknown() {
        let (mut core, _, now) = setup();
        successful(library::create(&mut core, "Mood", ""));
        let id = core.board_id.clone().unwrap();
        bin(&mut core, &id);
        let id = list(&core)[0].id.clone();
        core.store.write(&format!("trash/{id}/entry.json"), b"?").unwrap();
        // Another computer's folder that is still arriving.
        let half = Entry { deleted_ms: now.get(), ..Default::default() };
        core.store.write("trash/half/entry.json", &serde_json::to_vec(&half).unwrap()).unwrap();
        assert!(!sweep(&*core.store, now.get()));
        library::invalidate_cache(&core);
        assert_eq!((list(&core).len(), days(&core, now.get()), files(&core, "trash")), (1, 30, 2));
        assert!(sweep(&*core.store, now.get() + KEEP_MS));
        assert_eq!(files(&core, "trash"), 0);
    }
}
