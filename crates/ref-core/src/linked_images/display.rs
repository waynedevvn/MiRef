//! Display resolution for linked images. Scene consumers receive hashes and labels only.

use super::{CheckDone, ItemStorage, LinkStatus, storage_of, text};
use crate::{Core, Effect, i18n::tr, library};
use ref_editor::{LinkedImage, Node};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

fn descriptor(node: &Node) -> Option<&LinkedImage> {
    node.linked_image.as_ref().filter(|link| node.asset.as_deref() == Some(&link.for_asset))
}

/// Verified native sources for the active board, for the renderer binding only.
pub fn source_paths(core: &Core) -> &BTreeMap<String, PathBuf> {
    static EMPTY: BTreeMap<String, PathBuf> = BTreeMap::new();
    if core.linked.board_id.is_some() && core.linked.board_id.as_deref() == core.board_id() {
        &core.linked.paths
    } else {
        &EMPTY
    }
}

/// Whether display can use H from the library or a verified link.
pub fn original_available(core: &Core, hash: &str) -> bool {
    source_paths(core).contains_key(hash) || library::has_blob(core, core.board_id.as_deref(), hash)
}

/// A linked image's display source and the label to draw alongside it.
#[derive(Debug, Hash)]
pub struct LinkedPixels<'a> {
    pub hash: Option<&'a str>,
    pub preview: bool,
    pub badge: Option<&'static str>,
}

pub fn pixels<'a>(core: &Core, node: &'a Node) -> Option<LinkedPixels<'a>> {
    let link = descriptor(node)?;
    let original = original_available(core, &link.for_asset);
    let preview = !original && library::has_blob(core, core.board_id.as_deref(), &link.preview);
    let badge = match storage_of(core, node) {
        ItemStorage::Linked(LinkStatus::Missing) => Some(text::BADGE_MISSING),
        ItemStorage::Linked(LinkStatus::Changed) => Some(text::BADGE_CHANGED),
        ItemStorage::PreviewOnly if preview => Some(text::ROW_PREVIEW_ONLY),
        _ => None,
    };
    let hash = if original { Some(link.for_asset.as_str()) } else { preview.then_some(link.preview.as_str()) };
    Some(LinkedPixels { hash, preview, badge })
}

/// Hierarchy status for link-mode images, independent of parenting and URL attachment.
pub fn hierarchy_status(core: &Core, node: &Node) -> Option<String> {
    let link = descriptor(node)?;
    let label = match storage_of(core, node) {
        ItemStorage::Linked(LinkStatus::Checking) => text::STATUS_CHECKING,
        ItemStorage::Linked(LinkStatus::Ok) => text::ROW_LINKED,
        ItemStorage::Linked(LinkStatus::Missing) => text::STATUS_MISSING,
        ItemStorage::Linked(LinkStatus::Changed) => text::STATUS_CHANGED,
        ItemStorage::PreviewOnly if !source_paths(core).contains_key(&link.for_asset) => text::ROW_PREVIEW_ONLY,
        _ => return None,
    };
    Some(tr(label).into_owned())
}

/// Catalogue name for a missing-media card.
pub fn missing_name<'a>(core: &'a Core, node: &'a Node) -> &'a str {
    node.asset.as_ref()
        .and_then(|hash| core.library.assets.get(hash))
        .map(|asset| asset.name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(&node.name)
}

/// Thumbnails always use the preview for link-mode items.
pub(crate) fn thumbnail_hash(node: &Node) -> Option<&str> {
    descriptor(node).map(|link| link.preview.as_str()).or(node.asset.as_deref())
}

/// Redraw the linked items and any embedded twins that used the old verified paths.
pub(super) fn invalidate(core: &Core, had_path: impl Fn(&str) -> bool) -> Vec<Effect> {
    let Some(board) = core.board() else { return Vec::new() };
    let changed: Vec<_> = board.items().into_iter()
        .filter(|item| descriptor(item).is_some() || item.asset.as_deref().is_some_and(&had_path))
        .map(|item| item.id.clone())
        .collect();
    if changed.is_empty() {
        Vec::new()
    } else {
        vec![Effect::Items { changed, deleted: Vec::new() }, Effect::View]
    }
}

/// Fold a finished check into the model and refresh the pixels and hierarchy together.
pub fn on_checked(core: &mut Core, done: CheckDone) -> Vec<Effect> {
    let mut effects = super::refresh_authority(core);
    let old_paths: BTreeSet<_> = source_paths(core).keys().cloned().collect();
    if core.linked.apply_check(&done) {
        effects.extend(invalidate(core, |hash| old_paths.contains(hash)
            || source_paths(core).contains_key(hash)));
    }
    effects
}
