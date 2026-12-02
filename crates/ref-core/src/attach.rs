//! Ink that follows the image it was drawn on.
//!
//! A stroke attaches to an image through the existing group mechanism: both carry the same
//! `group` value, so selecting, moving, resizing, flipping and syncing the image carries the stroke.
//! The shared value is derived from the image id, so two peers who annotate the same ungrouped
//! image at the same time write the same group and no stroke is orphaned.
use crate::doc::Board;
use ref_editor::{Command, Kind, Node};
use std::collections::BTreeMap;

/// Prefix of a group made by attaching ink to an image. Item and user group ids start with hex
/// digits (`{16 hex}-{n}`), so this cannot collide with them; `-` (not `:`) keeps it a valid id.
pub const PREFIX: &str = "ink-";
/// Longest id the document accepts.
const MAX_ID: usize = 128;

/// The ink group of an image: `ink-` plus its id, or plus a stable hash when that is too long.
pub fn group_id(image_id: &str) -> String {
    if PREFIX.len() + image_id.len() <= MAX_ID {
        format!("{PREFIX}{image_id}")
    } else {
        let hash = blake3::hash(image_id.as_bytes()).to_hex();
        format!("{PREFIX}{}", &hash.as_str()[..32])
    }
}

/// Whether `group` is an ink group made by [`group_id`].
fn is_ink_group(group: &str) -> bool {
    group.starts_with(PREFIX)
}

/// World position of a stroke's local point.
fn world(stroke: &Node, point: [f64; 2]) -> [f64; 2] {
    crate::select::to_world(stroke, point)
}

/// The image a new stroke attaches to: the topmost visible, unlocked image under the stroke's first
/// point, if at least half of the stroke's points lie inside that image's box.
pub fn target<'a>(items: &[&'a Node], stroke: &Node) -> Option<&'a Node> {
    let points: Vec<[f64; 2]> = stroke.points.iter().map(|p| world(stroke, *p)).collect();
    let first = *points.first()?;
    let image = items
        .iter()
        .copied()
        .filter(|i| i.kind == Kind::Image && !i.hidden && !i.locked && crate::select::point_in_item(i, first))
        .max_by(|a, b| a.z.total_cmp(&b.z))?;
    let inside = points.iter().filter(|p| crate::select::point_in_item(image, **p)).count();
    (inside * 2 >= points.len()).then_some(image)
}

/// The nodes to commit for a new stroke: the stroke carrying the image's group and, when that group
/// is new to the image, the image too. Without a target the stroke is returned as it is.
pub fn attach(items: &[&Node], mut stroke: Node) -> Vec<Node> {
    let Some(image) = target(items, &stroke) else { return vec![stroke] };
    let group = image.group.clone().unwrap_or_else(|| group_id(&image.id));
    stroke.group = Some(group.clone());
    if image.group.as_deref() == Some(group.as_str()) {
        vec![stroke]
    } else {
        let mut image = image.clone();
        image.group = Some(group);
        vec![stroke, image]
    }
}

/// Ids of the selected, unlocked paths that share their direct group with an image.
fn detachable<'a>(board: &'a Board, ids: &[String]) -> Vec<&'a Node> {
    let items = board.items();
    ids.iter()
        .filter_map(|id| board.get(id))
        .filter(|item| item.kind == Kind::Path && !item.locked)
        .filter(|path| {
            path.group.as_deref().is_some_and(|g| {
                items.iter().any(|i| i.kind == Kind::Image && i.group.as_deref() == Some(g))
            })
        })
        .collect()
}

/// Whether Detach would change anything for this selection.
pub fn can_detach(board: &Board, ids: &[String]) -> bool {
    !detachable(board, ids).is_empty()
}

/// One `Put` that clears the group of every selected stroke tied to an image. When an image's group
/// is its own ink group and no other item is left in it, the image moves up to the ink group's parent.
pub fn detach(board: &Board, ids: &[String]) -> Option<Command> {
    let paths = detachable(board, ids);
    if paths.is_empty() {
        return None;
    }
    let detached: Vec<&str> = paths.iter().map(|p| p.id.as_str()).collect();
    let mut changed: Vec<Node> = paths
        .iter()
        .map(|path| {
            let mut next = (*path).clone();
            next.group = None;
            next
        })
        .collect();
    let items = board.items();
    for image in items.iter().filter(|i| i.kind == Kind::Image && !i.locked) {
        let Some(group) = image.group.as_deref() else { continue };
        if group != group_id(&image.id) || !paths.iter().any(|p| p.group.as_deref() == Some(group)) {
            continue;
        }
        let has_other_member = items.iter().any(|i| {
            i.id != image.id && i.group.as_deref() == Some(group) && !detached.contains(&i.id.as_str())
        });
        if !has_other_member {
            let mut next = (*image).clone();
            next.group = board.groups().get(group).and_then(|g| g.parent.clone());
            changed.push(next);
        }
    }
    Some(Command::Put { items: changed })
}

/// The group a copy gets when its original sat in an ink group; `None` when the original's group is
/// not an ink group (the caller keeps its own group rule). `ids` maps copied item ids to their
/// copies' ids: a copy follows the copy of its image when that is in the set, and is otherwise
/// detached, so a pasted stroke never stays tied to the original image.
pub fn remap_group(original: Option<&str>, ids: &BTreeMap<String, String>) -> Option<Option<String>> {
    let group = original.filter(|g| is_ink_group(g))?;
    Some(ids.iter().find(|(old, _)| group_id(old) == group).map(|(_, new)| group_id(new)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(id: &str, x: f64, y: f64) -> Node {
        let mut n = crate::fixtures::item(id, Kind::Image, x, y);
        (n.width, n.height) = (200., 100.);
        n
    }

    fn stroke(points: &[[f64; 2]]) -> Node {
        let mut n = crate::fixtures::item("", Kind::Path, 0., 0.);
        n.x = 0.;
        n.y = 0.;
        n.points = points.to_vec();
        n.width = 400.;
        n.height = 400.;
        n
    }

    #[test]
    fn attach_group_id_is_valid_and_bounded() {
        assert_eq!(group_id("img-1"), "ink-img-1");
        let long = "a".repeat(128);
        let g = group_id(&long);
        assert!(g.len() <= MAX_ID && g.starts_with(PREFIX));
        assert_eq!(g, group_id(&long));
        assert_ne!(g, group_id(&"b".repeat(128)));
    }

    #[test]
    fn attach_target_needs_half_the_points_inside_and_an_unlocked_image() {
        let img = image("img", 0., 0.);
        let mut locked = image("locked", 0., 0.);
        locked.locked = true;
        let inside = stroke(&[[10., 10.], [50., 50.], [90., 60.], [300., 300.]]);
        assert_eq!(target(&[&img], &inside).map(|i| i.id.as_str()), Some("img"));
        let mostly_outside = stroke(&[[10., 10.], [300., 300.], [320., 320.], [340., 340.]]);
        assert!(target(&[&img], &mostly_outside).is_none());
        assert!(target(&[&locked], &inside).is_none());
    }

    #[test]
    fn attach_remap_follows_the_copied_image_or_detaches() {
        let ids: BTreeMap<String, String> = [("img".to_owned(), "img2".to_owned())].into();
        assert_eq!(remap_group(Some("ink-img"), &ids), Some(Some("ink-img2".to_owned())));
        assert_eq!(remap_group(Some("ink-other"), &ids), Some(None));
        assert_eq!(remap_group(Some("abc-1"), &ids), None);
        assert_eq!(remap_group(None, &ids), None);
    }
}
