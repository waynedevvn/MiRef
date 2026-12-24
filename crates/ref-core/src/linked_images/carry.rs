//! Carry checked originals into copies, sharing and Keeper uploads.

use super::{
    EmbedPlan, LinkEntry, LinksFile, LinksState, OriginalSource, OriginalsDone, OriginalsJob,
    OriginalsPurpose,
};
use crate::{Core, Effect, library};
use ref_editor::{LinkedImage, Node};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn original_source(
    core: &Core,
    board: &str,
    node: &Node,
    link: &LinkedImage,
) -> OriginalSource {
    let entry = core.linked_entry_for(board, node);
    original_source_with_entry(core, board, node, link, entry.as_ref())
}

fn original_source_with_entry(
    core: &Core,
    board: &str,
    node: &Node,
    link: &LinkedImage,
    entry: Option<&LinkEntry>,
) -> OriginalSource {
    let name = entry
        .map(|entry| entry.name.clone())
        .or_else(|| {
            (core.board_id.as_deref() == Some(board))
                .then(|| core.library.assets.get(&link.for_asset))
                .flatten()
                .map(|asset| asset.name.clone())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            if node.name.is_empty() {
                node.id.clone()
            } else {
                node.name.clone()
            }
        });
    OriginalSource {
        item: node.id.clone(),
        asset: link.for_asset.clone(),
        name,
        path: entry.and_then(|entry| entry.path.to_path()),
    }
}

fn authorized_links<'a>(core: &'a Core, board: &str) -> Option<Cow<'a, LinksFile>> {
    if !super::native_supported(core) || super::is_shared(core, board) {
        return None;
    }
    if core.linked.board_id.as_deref() == Some(board) {
        return (!core.linked.unreadable && !core.linked.file.links.is_empty())
            .then_some(Cow::Borrowed(&core.linked.file));
    }
    let (links, state) = super::read_links(core.store.as_ref(), board);
    (state == LinksState::Ok && !links.links.is_empty()).then_some(Cow::Owned(links))
}

/// Preview first, then original and poster. Every consumer keeps its own ordering or deduplication.
pub(crate) fn media_hashes<'a>(
    node: &'a Node,
    catalog: &'a BTreeMap<String, library::Asset>,
) -> impl Iterator<Item = &'a str> {
    let original = node.asset.as_deref();
    let preview = node.linked_image.as_ref().map(|link| link.preview.as_str());
    let poster = original
        .and_then(|hash| catalog.get(hash))
        .and_then(|asset| asset.poster.as_deref());
    preview
        .into_iter()
        .chain(original)
        .chain(poster)
        .filter(|hash| library::valid_blob_hash(hash))
}

pub(crate) fn active_link(node: &Node) -> Option<&LinkedImage> {
    cut!();
    node.linked_image
        .as_ref()
        .filter(|link| node.asset.as_deref() == Some(link.for_asset.as_str()))
}

pub(crate) fn has_local_link(core: &Core, board: &str, hash: &str) -> bool {
    let Some(links) = authorized_links(core, board) else {
        return false;
    };
    linked_nodes(core, board).is_ok_and(|nodes| {
        nodes
            .iter()
            .any(|node| node.asset.as_deref() == Some(hash) && links.entry_for_node(node).is_some())
    })
}

/// A local link does not automatically fetch H. A distinct embedded user still needs it.
pub(crate) fn local_link_only_hashes(core: &Core, board: &str) -> BTreeSet<String> {
    let Some(doc) = core
        .board
        .as_ref()
        .filter(|_| core.board_id.as_deref() == Some(board))
    else {
        return BTreeSet::new();
    };
    linked_only_hashes(core, board, doc)
}

pub(crate) fn linked_only_hashes(
    core: &Core,
    board: &str,
    doc: &crate::doc::Board,
) -> BTreeSet<String> {
    let Some(links) = authorized_links(core, board) else {
        return BTreeSet::new();
    };
    let mut linked = BTreeSet::new();
    let mut embedded = BTreeSet::new();
    for node in doc.items() {
        if let Some(link) = &node.linked_image {
            embedded.insert(&link.preview);
        }
        let Some(hash) = &node.asset else { continue };
        if links.entry_for_node(node).is_some() {
            linked.insert(hash);
        } else {
            embedded.insert(hash);
        }
    }
    linked
        .difference(&embedded)
        .map(|hash| (*hash).clone())
        .collect()
}

pub(crate) struct ShareRead {
    job: u64,
    board: String,
    revision: (u64, u64),
    items: BTreeMap<String, LinkedImage>,
    after: ShareAfter,
    access: Option<crate::access::SignedAccess>,
}

#[derive(PartialEq, Eq)]
pub(crate) enum ShareAfter {
    Host,
    CopyRoleLink(crate::access::Role),
    CreateLink(crate::access::Role, bool),
}

pub(crate) fn host_pending(core: &Core, board: &str) -> bool {
    core.sync
        .share_read
        .as_ref()
        .is_some_and(|read| read.board == board)
}

/// A manual LAN host can only announce the board after all linked items have been embedded.
pub(crate) fn before_host(core: &mut Core, board: &str) -> Option<Vec<Effect>> {
    cut!();
    before_share(core, board, ShareAfter::Host)
}

pub(crate) fn before_share(core: &mut Core, board: &str, after: ShareAfter) -> Option<Vec<Effect>> {
    cut!();
    if !super::native_supported(core) || super::is_shared(core, board) {
        return None;
    }
    if core.board_id.as_deref() != Some(board) {
        return None;
    }
    let doc = core.board.as_ref()?;
    let mut items = BTreeMap::new();
    let mut sources = Vec::new();
    for visible in doc.items() {
        let Some(node) = doc.committed(&visible.id) else {
            continue;
        };
        let Some(link) = active_link(node) else {
            continue;
        };
        items.insert(node.id.clone(), link.clone());
        sources.push(original_source(core, board, node, link));
    }
    if sources.is_empty() {
        return None;
    }
    let revision = doc.revision();
    let access = crate::access::record(core, board);
    if core
        .sync
        .share_read
        .as_ref()
        .is_some_and(|read| {
            read.board == board && read.revision == revision && read.after == after && read.access == access
        })
    {
        return Some(Vec::new());
    }
    if !core.accepts_drop() {
        return Some(vec![Effect::Error(
            crate::i18n::tr("You have view access to this board.").into_owned(),
        )]);
    }
    let job = core.linked.start_job();
    let mut effects = Vec::new();
    if let Some(previous) = core.sync.share_read.replace(ShareRead {
        job,
        board: board.to_owned(),
        revision,
        items,
        after,
        access,
    }) {
        core.linked.live_jobs.remove(&previous.job);
        effects.push(Effect::CancelLinkedJob(previous.job));
    }
    effects.push(Effect::ReadLinkedOriginals(OriginalsJob {
        job,
        board_id: board.to_owned(),
        purpose: OriginalsPurpose::Share,
        items: sources,
        max_file_bytes: core.media_limits.max_file_bytes,
    }));
    Some(effects)
}

pub(crate) struct KeeperRead {
    job: u64,
    items: BTreeMap<String, LinkedImage>,
}

fn linked_nodes(core: &Core, board: &str) -> anyhow::Result<Vec<Node>> {
    if core.board_id.as_deref() == Some(board) {
        let doc = core
            .board
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No board is open."))?;
        return Ok(doc
            .items()
            .iter()
            .filter_map(|node| doc.committed(&node.id).cloned())
            .collect());
    }
    let bytes = core
        .store
        .read(&format!("boards/{board}/doc.loro"))
        .ok_or_else(|| anyhow::anyhow!("Board not found on device"))?;
    Ok(ref_editor::Editor::from_snapshot(&bytes)?.view()?.items)
}

/// Queue at most one batch per board. A failed binding is tried again after a relink (fresh B).
pub(crate) fn stage_for_keeper(
    core: &mut Core,
    board: &str,
    known: &BTreeSet<String>,
) -> Vec<Effect> {
    cut!();
    if !super::native_supported(core)
        || super::is_shared(core, board)
        || core.keep.link_reads.contains_key(board)
    {
        return Vec::new();
    }
    let staged = library::with_existing_board_claim(core, board, |core| {
        let mut items = BTreeMap::new();
        let mut sources = Vec::new();
        let Some(links) = authorized_links(core, board) else {
            return Ok((items, sources));
        };
        for node in linked_nodes(core, board)? {
            let Some(link) = active_link(&node) else {
                continue;
            };
            if known.contains(&link.for_asset)
                || core
                    .keep
                    .link_attempts
                    .get(board)
                    .is_some_and(|set| set.contains(&link.binding))
            {
                continue;
            }
            let Some(entry) = links.entry_for_node(&node) else {
                continue;
            };
            let source = original_source_with_entry(core, board, &node, link, Some(entry));
            if source.path.is_some() {
                sources.push(source);
                items.insert(node.id.clone(), link.clone());
            }
        }
        Ok((items, sources))
    });
    let Ok((items, sources)) = staged else {
        return Vec::new();
    };
    if sources.is_empty() {
        return Vec::new();
    }
    let job = core.linked.start_job();
    core.linked.live_jobs.remove(&job);
    core.keep
        .link_reads
        .insert(board.to_owned(), KeeperRead { job, items });
    vec![Effect::ReadLinkedOriginals(OriginalsJob {
        job,
        board_id: board.to_owned(),
        purpose: OriginalsPurpose::Keeper,
        items: sources,
        max_file_bytes: core.media_limits.max_file_bytes,
    })]
}

fn finish_keeper(core: &mut Core, done: OriginalsDone) -> Vec<Effect> {
    let board = done.board_id;
    if core
        .keep
        .link_reads
        .get(&board)
        .is_none_or(|read| read.job != done.job)
    {
        return Vec::new();
    }
    let read = core.keep.link_reads.remove(&board).unwrap();
    if super::is_shared(core, &board) || !crate::keep::is_kept(core, &board) {
        return Vec::new();
    }
    let published = library::with_existing_board_claim(core, &board, |core| {
        let current: BTreeMap<_, _> = linked_nodes(core, &board)?
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect();
        let mut attempts = BTreeSet::new();
        let Some(links) = authorized_links(core, &board) else {
            return Ok(());
        };
        for (item, expected) in &read.items {
            if current.get(item).is_some_and(|node| {
                active_link(node) == Some(expected) && links.entry_for_node(node).is_some()
            }) {
                attempts.insert(expected.binding.clone());
            }
        }
        for (item, hash, bytes) in done.read {
            if !read
                .items
                .get(&item)
                .is_some_and(|link| link.for_asset == hash && attempts.contains(&link.binding))
            {
                continue;
            }
            if blake3::hash(&bytes).to_hex().as_str() != hash {
                continue;
            }
            // Pin before publication so a failed send or a restart cannot orphan the staged copy.
            if crate::sync::pin_keeper_original(core, &board, &hash).is_ok()
                && library::publish_blob(core, Some(&board), &hash, &bytes).is_ok()
            {
                core.keep
                    .link_verified
                    .entry(board.clone())
                    .or_default()
                    .insert(hash);
            }
        }
        core.keep
            .link_attempts
            .entry(board.clone())
            .or_default()
            .extend(attempts);
        Ok(())
    });
    if published.is_err() {
        return Vec::new();
    }
    let mut effects = crate::keep::blobs(core, &board);
    effects.push(Effect::View);
    effects
}

/// Drops only the board-scoped H, after Keeper acknowledgement and a fail-closed retention check.
pub(crate) fn drop_uploaded_original(core: &mut Core, board: &str, hash: &str) -> bool {
    if super::is_shared(core, board) {
        return false;
    }
    library::with_existing_board_claim(core, board, |core| {
        if !has_local_link(core, board, hash)
            || super::blob_still_needed(core, board, hash, &BTreeSet::new())?
        {
            return Ok(false);
        }
        let Some(path) = library::blob_path(Some(board), hash) else {
            return Ok(false);
        };
        if !core.store.exists(&path) {
            return Ok(false);
        }
        core.store.remove(&path)?;
        crate::sync::remove_pending_upload(core, board, hash);
        Ok(true)
    })
    .unwrap_or(false)
}

pub(crate) fn save_before_sharing(core: &mut Core, board: &str) -> anyhow::Result<()> {
    let message = crate::i18n::tr("Could not save board. Try again.");
    anyhow::ensure!(library::can_save_board(core, board), "{}", message);
    library::save_result(core)?;
    anyhow::ensure!(!core.library.dirty, "{}", message);
    Ok(())
}

pub fn on_originals(core: &mut Core, done: OriginalsDone) -> Vec<Effect> {
    cut!();
    match done.purpose {
        OriginalsPurpose::Keeper => finish_keeper(core, done),
        OriginalsPurpose::Share => {
            if core
                .sync
                .share_read
                .as_ref()
                .is_none_or(|read| read.job != done.job)
            {
                return Vec::new();
            }
            let read = core.sync.share_read.take().unwrap();
            core.linked.live_jobs.remove(&done.job);
            if core.board_id.as_deref() != Some(&read.board)
                || done.board_id != read.board
                || crate::access::record(core, &read.board) != read.access
                || core
                    .board
                    .as_ref()
                    .is_none_or(|board| board.revision() != read.revision)
            {
                return vec![Effect::Error(
                    crate::i18n::tr("The board changed. Try again.").into_owned(),
                )];
            }
            if !done.failed.is_empty() {
                let names = done
                    .failed
                    .into_iter()
                    .map(|failure| failure.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                return vec![Effect::Error(super::trf_dyn(
                    super::text::SHARE_REFUSED,
                    &[("names", &names)],
                ))];
            }
            if done.read.len() != read.items.len() {
                return vec![Effect::Error(
                    crate::i18n::tr("The board changed. Try again.").into_owned(),
                )];
            }
            let mut items = Vec::with_capacity(done.read.len());
            let mut expected = read.items;
            for (item, hash, bytes) in done.read {
                let Some(link) = expected.remove(&item).filter(|link| link.for_asset == hash)
                else {
                    return vec![Effect::Error(
                        crate::i18n::tr("The board changed. Try again.").into_owned(),
                    )];
                };
                if blake3::hash(&bytes).to_hex().as_str() != hash {
                    return vec![Effect::Error(
                        crate::i18n::tr("The board changed. Try again.").into_owned(),
                    )];
                }
                items.push((item, link, bytes));
            }
            let plan = EmbedPlan {
                board_id: read.board.clone(),
                board_instance: read.revision.0,
                items,
            };
            match super::commit_embed(core, plan) {
                Ok(mut effects) => {
                    if let Err(error) = save_before_sharing(core, &read.board) {
                        effects.push(Effect::Error(error.to_string()));
                        return effects;
                    }
                    effects.extend(match read.after {
                        ShareAfter::Host => crate::sync::host(core, &read.board),
                        ShareAfter::CopyRoleLink(role) => {
                            crate::panels::share::resume_role_link_copy(core, &read.board, role)
                        }
                        ShareAfter::CreateLink(role, approval) => {
                            crate::access::create_link(core, &read.board, role, approval)
                                .unwrap_or_else(|error| vec![Effect::Error(error.to_string())])
                        }
                    });
                    effects
                }
                Err(error) => vec![Effect::Error(error.to_string())],
            }
        }
        OriginalsPurpose::Embed => Vec::new(),
    }
}

/// Protect link sources when the native shell resolves the final save destination.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_export_destinations(
    store: &dyn crate::Store,
    destinations: &[std::path::PathBuf],
) -> std::io::Result<()> {
    let mut targets = BTreeSet::new();
    for destination in destinations {
        targets.extend(
            super::source_locations(destination)
                .map_err(|_| std::io::Error::other("Could not resolve export destination."))?,
        );
    }
    for board in store
        .list("boards")
        .into_iter()
        .filter(|id| library::valid_id(id))
    {
        let (file, _) = super::read_links(store, &board);
        for source in file.links.values().filter_map(|entry| entry.path.to_path()) {
            if destinations.contains(&source)
                || super::source_locations(&source)
                    .is_ok_and(|locations| !locations.is_disjoint(&targets))
            {
                return Err(std::io::Error::other(
                    "Choose a different destination from the linked original.",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
impl Core {
    /// Check external save targets against this library's local link records.
    pub fn check_export_destinations(&self, paths: &[std::path::PathBuf]) -> std::io::Result<()> {
        check_export_destinations(self.store.as_ref(), paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{setup, successful};
    use ref_editor::{Command, Kind};

    #[test]
    fn share_on_originals_reports_error_on_count_item_or_hash_mismatch() {
        let cases: Vec<Vec<(String, String, Vec<u8>)>> = vec![
            vec![],
            vec![("other".into(), blake3::hash(b"ok").to_hex().to_string(), b"ok".to_vec())],
            vec![("img".into(), blake3::hash(b"ok").to_hex().to_string(), b"tampered".to_vec())],
        ];
        for read in cases {
            let (mut core, _, _) = setup();
            successful(library::create(&mut core, "Share", ""));
            let board_id = core.board_id.clone().unwrap();
            let hash = blake3::hash(b"ok").to_hex().to_string();
            let preview = blake3::hash(b"prev").to_hex().to_string();
            let link = LinkedImage { for_asset: hash.clone(), preview, binding: "0123456789abcdef-1".into() };
            let mut node = library::item("img", Kind::Image, 0.0, 0.0);
            node.asset = Some(hash);
            node.linked_image = Some(link.clone());
            core.board.as_mut().unwrap().commit(Command::Put { items: vec![node] }).unwrap();
            let revision = core.board.as_ref().unwrap().revision();
            let job = core.linked.start_job();
            core.sync.share_read = Some(ShareRead {
                job,
                board: board_id.clone(),
                revision,
                items: BTreeMap::from([("img".into(), link)]),
                after: ShareAfter::Host,
                access: crate::access::record(&core, &board_id),
            });
            let fx = on_originals(&mut core, OriginalsDone {
                job,
                board_id,
                purpose: OriginalsPurpose::Share,
                read,
                failed: Vec::new(),
            });
            assert!(
                matches!(fx.as_slice(), [Effect::Error(msg)] if msg == "The board changed. Try again."),
                "{fx:?}"
            );
            assert!(core.sync.share_read.is_none());
        }
    }
}
