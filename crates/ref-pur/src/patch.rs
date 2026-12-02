//! Narrow SQLite updates: never normalize a column which was not edited.
use crate::write_v2::{TempDb, argb, doubles, note_html, rect_path, transform};
use crate::{PurBoard, PurText, geom::Aff};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use std::collections::HashSet;

pub(crate) fn write(source: &[u8], before: &PurBoard, after: &PurBoard) -> Result<Vec<u8>> {
    write_with_thumbnail(source, before, after, None)
}

/// `thumbnail: Some` replaces the thumbnail in `metadata` and in the container header; `None`
/// keeps whatever the source has.
pub(crate) fn write_with_thumbnail(
    source: &[u8],
    before: &PurBoard,
    after: &PurBoard,
    thumbnail: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let off = crate::v2::sqlite_offset(source).context("source is not PureRef 2")?;
    let tmp = TempDb::new()?;
    std::fs::write(&tmp.0, crate::v2::sqlite_bytes(source, off))?;
    let mut db = Connection::open(&tmp.0)?;
    let tx = db.transaction()?;
    let old = identities(before);
    let requested = identities(after);
    let mut seen = HashSet::new();
    for (id, _) in &requested {
        ensure!(seen.insert(*id), "duplicate source ID {id}");
    }
    let mut next: i64 =
        tx.query_row("SELECT COALESCE(MAX(id),-1)+1 FROM items", [], |r| r.get(0))?;
    next = next.max(requested.iter().map(|(id, _)| id + 1).max().unwrap_or(0));
    for (id, kind) in &requested {
        if let Some((_, old_kind)) = old.iter().find(|(n, _)| n == id) {
            ensure!(kind == old_kind, "source ID {id} changed item kind");
        } else {
            let exists: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE id=?)", [id], |r| {
                    r.get(0)
                })?;
            ensure!(
                !exists,
                "source ID {id} collides with an opaque source item"
            );
        }
    }
    for (id, _) in &old {
        if !seen.contains(id) {
            for table in [
                "items_images",
                "items_notes",
                "items_groups",
                "items_drawings",
                "items",
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE id=?"), [id])?;
            }
        }
    }
    let deleted: HashSet<i64> = old
        .iter()
        .filter(|(id, _)| !seen.contains(id))
        .map(|(id, _)| *id)
        .collect();
    // Reserve identities before inserting any rows, allowing parents to be
    // inserted after their children. Explicit IDs are supported for new trees.
    for &id in after.scene.keys() {
        world(after, id, &mut HashSet::new())?;
    }
    let mut create = |id: Option<i64>| {
        id.unwrap_or_else(|| {
            let id = next;
            next += 1;
            id
        })
    };
    for n in &after.texts {
        let id = create(n.source_id);
        let prev = before.texts.iter().find(|x| x.source_id == Some(id));
        if prev == Some(n) && untouched_scene(before, after, id, &deleted) {
            continue;
        }
        let fresh = prev.is_none();
        let k = n.source_scale.unwrap_or(1.0);
        ensure!(k.is_finite() && k > 0.0, "invalid note source scale");
        let default_world = Aff::from_parts(k, k, 0.0, n.x + n.w / 2.0, n.y + n.h / 2.0);
        item(
            &tx,
            before,
            after,
            id,
            fresh,
            None,
            None,
            n.z,
            n.opacity,
            n.locked,
            &n.comment,
            prev.map(|p| (p.z, p.opacity, p.locked, &p.comment)),
            default_world,
            &deleted,
        )?;
        if fresh {
            tx.execute("INSERT INTO items_notes(id) VALUES (?)", [id])?;
        }
        if fresh || prev.is_some_and(|p| p.raw_html != n.raw_html || !same_format(p, n)) {
            let html = if prev.is_some_and(|p| p.raw_html != n.raw_html)
                || (fresh && n.raw_html.is_some())
            {
                n.raw_html.clone().unwrap_or_else(|| note_html(n, k))
            } else {
                edited_html(prev, n, k)
            };
            set(&tx, "items_notes", "text", id, html.into())?;
            set(&tx, "items_notes", "text_color", id, argb(n.color).into())?;
        }
        if fresh || prev.is_some_and(|p| p.background != n.background) {
            set(
                &tx,
                "items_notes",
                "background_color",
                id,
                argb(n.background.unwrap_or([0; 4])).into(),
            )?;
        }
        if fresh || prev.is_some_and(|p| p.compact != n.compact) {
            set(&tx, "items_notes", "style", id, i64::from(n.compact).into())?;
        }
        if fresh
            || prev.is_some_and(|p| {
                p.fixed_dimensions != n.fixed_dimensions
                    || p.fixed_size != n.fixed_size
                    || (n.fixed_size
                        && (p.w != n.w || p.h != n.h || p.source_scale != n.source_scale))
            })
        {
            let exact_changed =
                fresh || prev.is_some_and(|p| p.fixed_dimensions != n.fixed_dimensions);
            let size = if exact_changed {
                n.fixed_dimensions.unwrap_or(if n.fixed_size {
                    [n.w / k, n.h / k]
                } else {
                    [-1.0, -1.0]
                })
            } else if n.fixed_size {
                [n.w / k, n.h / k]
            } else {
                [-1.0, -1.0]
            };
            ensure!(
                size.iter().all(|v| v.is_finite()),
                "nonfinite note constraint"
            );
            set(
                &tx,
                "items_notes",
                "fixed_size",
                id,
                doubles(22, &size).into(),
            )?;
        }
        if let Some(p) = prev
            && !scene_transform_changed(before, after, id)
            && (p.x != n.x
                || p.y != n.y
                || p.w != n.w
                || p.h != n.h
                || p.source_scale != n.source_scale)
        {
            // Preserve the entire source linear matrix when translating a
            // note; apply world deltas through the parent's inverse.
            let mut w = before
                .scene
                .get(&id)
                .map(|s| aff(s.world))
                .unwrap_or(default_world);
            w.tx += n.x + n.w / 2.0 - p.x - p.w / 2.0;
            w.ty += n.y + n.h / 2.0 - p.y - p.h / 2.0;
            let ratio = k / p.source_scale.unwrap_or(1.0);
            w.a *= ratio;
            w.b *= ratio;
            w.c *= ratio;
            w.d *= ratio;
            set_world(&tx, after, id, w)?;
        }
    }
    for i in &after.images {
        let id = create(i.source_id);
        let prev = before.images.iter().find(|p| p.source_id == Some(id));
        if prev == Some(i) && untouched_scene(before, after, id, &deleted) {
            continue;
        }
        let fresh = prev.is_none();
        let bytes_changed = fresh || prev.is_some_and(|p| p.bytes != i.bytes);
        let geometry_changed = fresh
            || prev.is_some_and(|p| {
                (p.x, p.y, p.scale_x, p.scale_y, p.rotation, p.crop)
                    != (i.x, i.y, i.scale_x, i.scale_y, i.rotation, i.crop)
            });
        let mut dims = None;
        let mut format = None;
        if bytes_changed || geometry_changed {
            let probed = crate::probe::probe(&i.bytes)
                .with_context(|| format!("missing/invalid image bytes: {}", i.name))?;
            let (w, h) = probed.upright();
            dims = Some((w as f64, h as f64));
            // PureRef's own name for the real format (`JPG`, `TIFF`), never the file extension.
            format = Some(
                crate::probe::pureref_format(probed.mime)
                    .with_context(|| format!("{} is not a format PureRef opens: {}", probed.mime, i.name))?,
            );
        }
        let p = dims.map(|(w, h)| crate::geom::Placement::from_image(i, w, h));
        let default_world = p
            .as_ref()
            .map(|p| Aff::translate(p.w / 2.0, p.h / 2.0).then(&p.pix))
            .unwrap_or(Aff::ID);
        item(
            &tx,
            before,
            after,
            id,
            fresh,
            Some(&i.name),
            prev.map(|p| p.name.as_str()),
            i.z,
            i.opacity,
            i.locked,
            &i.comment,
            prev.map(|p| (p.z, p.opacity, p.locked, &p.comment)),
            default_world,
            &deleted,
        )?;
        if fresh {
            tx.execute("INSERT INTO items_images(id) VALUES (?)", [id])?;
        }
        if bytes_changed {
            let rid: i64 = tx.query_row("SELECT COALESCE(MAX(id),-1)+1 FROM images", [], |r| {
                r.get(0)
            })?;
            // Copy unknown resource columns on replacement; shared resources
            // belonging to other placements must never be modified in place.
            if !fresh {
                let old_rid: i64 =
                    tx.query_row("SELECT image FROM items_images WHERE id=?", [id], |r| {
                        r.get(0)
                    })?;
                copy_resource(&tx, old_rid, rid)?;
            } else {
                tx.execute("INSERT INTO images(id) VALUES (?)", [rid])?;
            }
            let (w, h) = dims.unwrap();
            tx.execute("UPDATE images SET source_type=1,origin=?,source=?,format=?,checksum=?,data=?,width=?,height=? WHERE id=?",params![i.origin,i.source_path,format,format!("{:x}",md5::compute(&i.bytes)),i.bytes,w,h,rid])?;
            set(&tx, "items_images", "image", id, rid.into())?;
            if fresh {
                let shared:Option<i64>=tx.query_row("SELECT id FROM images WHERE id<>? AND data=? AND origin=? AND source=? LIMIT 1",params![rid,i.bytes,i.origin,i.source_path],|r|r.get(0)).optional()?;
                if let Some(shared) = shared {
                    set(&tx, "items_images", "image", id, shared.into())?;
                    tx.execute("DELETE FROM images WHERE id=?", [rid])?;
                }
            }
        } else if prev.is_some_and(|p| {
            p.origin != i.origin || p.source_path != i.source_path || p.source != i.source
        }) {
            let rid: i64 = tx.query_row("SELECT COALESCE(MAX(id),-1)+1 FROM images", [], |r| {
                r.get(0)
            })?;
            let old_rid: i64 =
                tx.query_row("SELECT image FROM items_images WHERE id=?", [id], |r| {
                    r.get(0)
                })?;
            copy_resource(&tx, old_rid, rid)?;
            tx.execute(
                "UPDATE images SET origin=?,source=? WHERE id=?",
                params![i.origin, i.source_path, rid],
            )?;
            set(&tx, "items_images", "image", id, rid.into())?;
        }
        if let Some(p) = p {
            let linear_changed = fresh
                || bytes_changed
                || prev.is_some_and(|v| {
                    (v.scale_x, v.scale_y, v.rotation, v.crop)
                        != (i.scale_x, i.scale_y, i.rotation, i.crop)
                });
            if linear_changed {
                ensure!(p.crop[2] > p.crop[0] && p.crop[3] > p.crop[1], "empty crop");
                if fresh
                    || prev.is_some_and(|v| {
                        (v.scale_x, v.scale_y, v.rotation) != (i.scale_x, i.scale_y, i.rotation)
                    })
                {
                    set(
                        &tx,
                        "items_images",
                        "image_transform",
                        id,
                        transform(Aff::translate(-p.w / 2.0, -p.h / 2.0)).into(),
                    )?;
                    set(
                        &tx,
                        "items_images",
                        "image_bounds",
                        id,
                        rect_path([
                            p.crop[0] - p.w / 2.0,
                            p.crop[1] - p.h / 2.0,
                            p.crop[2] - p.w / 2.0,
                            p.crop[3] - p.h / 2.0,
                        ])
                        .into(),
                    )?;
                    if !scene_transform_changed(before, after, id) {
                        set_world(&tx, after, id, default_world)?;
                    }
                } else {
                    // Replacing pixels/cropping is not a request to erase the
                    // original item's shear, mirror, parent or image matrix.
                    let raw: Value = tx.query_row(
                        "SELECT image_transform FROM items_images WHERE id=?",
                        [id],
                        |r| r.get(0),
                    )?;
                    let mut itf = crate::v2::transform(&crate::v2::qbytes((&raw).into())?)?.0;
                    // New pixels of another size keep the image matrix's shear/mirror but are
                    // re-centred where the old image's centre was, so the item does not shift.
                    if bytes_changed
                        && let Some((ow, oh)) =
                            prev.and_then(|old| crate::probe::probe(&old.bytes)).map(|o| o.upright())
                        && (ow as f64, oh as f64) != (p.w, p.h)
                    {
                        let (cx, cy) = itf.apply(ow as f64 / 2.0, oh as f64 / 2.0);
                        let (nx, ny) = Aff { tx: 0.0, ty: 0.0, ..itf }.apply(p.w / 2.0, p.h / 2.0);
                        itf.tx = cx - nx;
                        itf.ty = cy - ny;
                        set(&tx, "items_images", "image_transform", id, transform(itf).into())?;
                    }
                    set(
                        &tx,
                        "items_images",
                        "image_bounds",
                        id,
                        crop_path(p.crop, itf).into(),
                    )?;
                    if let Some(old) = prev
                        && !scene_transform_changed(before, after, id)
                        && (old.x != i.x || old.y != i.y)
                    {
                        let mut w = aff(before.scene[&id].world);
                        w.tx += i.x - old.x;
                        w.ty += i.y - old.y;
                        set_world(&tx, after, id, w)?;
                    }
                }
            } else if let Some(old) = prev
                && !scene_transform_changed(before, after, id)
                && (old.x != i.x || old.y != i.y)
            {
                let mut w = aff(before
                    .scene
                    .get(&id)
                    .context("image missing scene metadata")?
                    .world);
                w.tx += i.x - old.x;
                w.ty += i.y - old.y;
                set_world(&tx, after, id, w)?;
            }
        }
        for (col, new, old) in [
            (
                "playback_state",
                Value::Integer(i.playback_state),
                prev.map(|p| Value::Integer(p.playback_state)),
            ),
            (
                "playback_frame",
                Value::Integer(i.playback_frame),
                prev.map(|p| Value::Integer(p.playback_frame)),
            ),
            (
                "playback_speed",
                Value::Real(i.playback_speed),
                prev.map(|p| Value::Real(p.playback_speed)),
            ),
        ] {
            if old.as_ref() != Some(&new) {
                set(&tx, "items_images", col, id, new)?;
            }
        }
        if fresh || prev.is_some_and(|p| p.grayscale != i.grayscale || p.smooth != i.smooth) {
            let flags: i64 = tx.query_row(
                "SELECT COALESCE(flags,0) FROM items_images WHERE id=?",
                [id],
                |r| r.get(0),
            )?;
            set(
                &tx,
                "items_images",
                "flags",
                id,
                ((flags & !3) | i64::from(i.smooth) | (i64::from(i.grayscale) << 1)).into(),
            )?;
        }
    }
    for g in &after.groups {
        let id = create(g.source_id);
        let prev = before.groups.iter().find(|p| p.source_id == Some(id));
        let fresh = prev.is_none();
        if prev == Some(g) && untouched_scene(before, after, id, &deleted) {
            continue;
        }
        item(
            &tx,
            before,
            after,
            id,
            fresh,
            Some(&g.name),
            prev.map(|p| p.name.as_str()),
            0.0,
            g.opacity,
            g.locked,
            &g.comment,
            prev.map(|p| (0.0, p.opacity, p.locked, &p.comment)),
            Aff::ID,
            &deleted,
        )?;
        if fresh {
            tx.execute("INSERT INTO items_groups(id) VALUES (?)", [id])?;
        }
        if fresh || prev.is_some_and(|p| p.background != g.background) {
            set(
                &tx,
                "items_groups",
                "background_color",
                id,
                g.background
                    .map(argb)
                    .map(Value::Text)
                    .unwrap_or(Value::Null),
            )?;
        }
        if fresh || prev.is_some_and(|p| p.lock_mode != g.lock_mode) {
            set(&tx, "items_groups", "lock_mode", id, g.lock_mode.into())?;
        }
        if (fresh || prev.is_some_and(|p| p.parent_id != g.parent_id))
            && let Some(parent) = g.parent_id
        {
            set(&tx, "items", "parent", id, parent.into())?;
        }
    }
    for d in &after.drawings {
        let id = create(d.source_id);
        let prev = before.drawings.iter().find(|p| p.source_id == Some(id));
        let fresh = prev.is_none();
        if prev == Some(d) && untouched_scene(before, after, id, &deleted) {
            continue;
        }
        item(
            &tx,
            before,
            after,
            id,
            fresh,
            Some(&d.name),
            prev.map(|p| p.name.as_str()),
            0.0,
            d.opacity,
            d.locked,
            &d.comment,
            prev.map(|p| (0.0, p.opacity, p.locked, &p.comment)),
            Aff::ID,
            &deleted,
        )?;
        if fresh {
            tx.execute("INSERT INTO items_drawings(id) VALUES (?)", [id])?;
        }
        if fresh || prev.is_some_and(|p| p.strokes != d.strokes) {
            set(
                &tx,
                "items_drawings",
                "strokes",
                id,
                Value::Text(d.strokes.iter().copied().map(char::from).collect()),
            )?;
        }
        if (fresh || prev.is_some_and(|p| p.parent_id != d.parent_id))
            && let Some(parent) = d.parent_id
        {
            set(&tx, "items", "parent", id, parent.into())?;
        }
    }
    if let Some(t) = thumbnail {
        tx.execute("UPDATE metadata SET thumbnail=?", [t])?;
    }
    tx.commit()?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "SQLite integrity: {integrity}");
    drop(db);
    wrap_source(source, &std::fs::read(&tmp.0)?, thumbnail)
}

fn identities(b: &PurBoard) -> Vec<(i64, u8)> {
    b.images
        .iter()
        .filter_map(|v| v.source_id.map(|id| (id, 0)))
        .chain(b.texts.iter().filter_map(|v| v.source_id.map(|id| (id, 1))))
        .chain(
            b.groups
                .iter()
                .filter_map(|v| v.source_id.map(|id| (id, 2))),
        )
        .chain(
            b.drawings
                .iter()
                .filter_map(|v| v.source_id.map(|id| (id, 3))),
        )
        .collect()
}
fn set(db: &Connection, table: &str, col: &str, id: i64, value: Value) -> Result<()> {
    if let Value::Real(v) = &value {
        ensure!(v.is_finite(), "nonfinite {table}.{col}");
    }
    db.execute(
        &format!("UPDATE {table} SET {col}=? WHERE id=?"),
        params![value, id],
    )?;
    Ok(())
}
fn aff([a, b, c, d, tx, ty]: [f64; 6]) -> Aff {
    Aff { a, b, c, d, tx, ty }
}
fn world(board: &PurBoard, id: i64, visiting: &mut HashSet<i64>) -> Result<Aff> {
    if id == -1 {
        return Ok(Aff::ID);
    }
    let s = board
        .scene
        .get(&id)
        .with_context(|| format!("missing parent/item {id}"))?;
    ensure!(
        s.local.iter().all(|v| v.is_finite()),
        "nonfinite local transform at {id}"
    );
    ensure!(visiting.insert(id), "cycle in scene at {id}");
    let m = aff(s.local).then(&world(board, s.parent_id, visiting)?);
    visiting.remove(&id);
    Ok(m)
}
fn scene_transform_changed(a: &PurBoard, b: &PurBoard, id: i64) -> bool {
    match (a.scene.get(&id), b.scene.get(&id)) {
        (Some(a), Some(b)) => {
            a.local != b.local || a.world != b.world || a.parent_id != b.parent_id
        }
        (_, Some(_)) => true,
        _ => false,
    }
}
fn untouched_scene(a: &PurBoard, b: &PurBoard, id: i64, deleted: &HashSet<i64>) -> bool {
    a.scene.get(&id) == b.scene.get(&id)
        && !b
            .scene
            .get(&id)
            .is_some_and(|s| deleted.contains(&s.parent_id))
}
fn set_world(db: &Connection, b: &PurBoard, id: i64, w: Aff) -> Result<()> {
    let parent = b.scene.get(&id).map_or(-1, |s| s.parent_id);
    let inv = world(b, parent, &mut HashSet::new())?
        .inverse()
        .context("singular parent transform")?;
    let local = w.then(&inv);
    ensure!(
        [local.a, local.b, local.c, local.d, local.tx, local.ty]
            .iter()
            .all(|v| v.is_finite()),
        "nonfinite transform"
    );
    set(db, "items", "transform", id, transform(local).into())
}
#[allow(clippy::too_many_arguments)]
fn item(
    db: &Connection,
    before: &PurBoard,
    after: &PurBoard,
    id: i64,
    fresh: bool,
    name: Option<&str>,
    old_name: Option<&str>,
    z: f64,
    opacity: f64,
    locked: bool,
    comment: &Option<String>,
    prev: Option<(f64, f64, bool, &Option<String>)>,
    default_world: Aff,
    deleted: &HashSet<i64>,
) -> Result<()> {
    if fresh {
        db.execute("INSERT INTO items(id,parent,transform,sort_order,z,opacity,locked) VALUES (?,-1,?,?,?,1,0)",params![id,transform(default_world),order(z)?,z])?;
    }
    if (fresh || name != old_name)
        && let Some(n) = name
    {
        set(db, "items", "name", id, n.to_string().into())?;
    }
    if fresh || prev.is_some_and(|p| p.0 != z) {
        set(db, "items", "z", id, z.into())?;
        if !fresh {
            set(db, "items", "sort_order", id, order(z)?.into())?;
        }
    }
    if fresh || prev.is_some_and(|p| p.1 != opacity) {
        set(db, "items", "opacity", id, opacity.into())?;
    }
    if fresh || prev.is_some_and(|p| p.2 != locked) {
        set(db, "items", "locked", id, i64::from(locked).into())?;
    }
    if fresh || prev.is_some_and(|p| p.3 != comment) {
        set(
            db,
            "items",
            "comment",
            id,
            comment.clone().map(Value::Text).unwrap_or(Value::Null),
        )?;
    }
    if let Some(s) = after.scene.get(&id) {
        let p = before.scene.get(&id);
        if fresh || p.is_some_and(|p| p.name != s.name) {
            set(
                db,
                "items",
                "name",
                id,
                s.name.clone().map(Value::Text).unwrap_or(Value::Null),
            )?;
        }
        if fresh || p.is_some_and(|p| p.z != s.z) {
            set(db, "items", "z", id, s.z.into())?;
            if s.sort_order.is_empty() || p.is_some_and(|p| p.sort_order == s.sort_order) {
                set(db, "items", "sort_order", id, order(s.z)?.into())?;
            }
        }
        if (fresh && !s.sort_order.is_empty()) || p.is_some_and(|p| p.sort_order != s.sort_order) {
            set(
                db,
                "items",
                "sort_order",
                id,
                s.sort_order
                    .iter()
                    .copied()
                    .map(char::from)
                    .collect::<String>()
                    .into(),
            )?;
        }
        if fresh || p.is_some_and(|p| p.parent_id != s.parent_id) {
            set(db, "items", "parent", id, s.parent_id.into())?;
        }
        if fresh || p.is_some_and(|p| p.local != s.local) {
            set(db, "items", "transform", id, transform(aff(s.local)).into())?;
        } else if p.is_some_and(|p| p.world != s.world) {
            set_world(db, after, id, aff(s.world))?;
        }
        if deleted.contains(&s.parent_id) {
            set(db, "items", "parent", id, (-1i64).into())?;
            set(
                db,
                "items",
                "transform",
                id,
                transform(aff(p.unwrap_or(s).world)).into(),
            )?;
        }
    }
    Ok(())
}
fn same_format(a: &PurText, b: &PurText) -> bool {
    a.text == b.text
        && a.size == b.size
        && a.color == b.color
        && a.bold == b.bold
        && a.runs == b.runs
        && a.paras == b.paras
        && a.source_scale == b.source_scale
}
fn edited_html(prev: Option<&PurText>, n: &PurText, k: f64) -> String {
    let mut styled = n.clone();
    if let Some(p) = prev {
        // Scalar controls are whole-note edits unless callers supplied an
        // explicitly modified run array. Never let imported runs mask them.
        if p.runs == n.runs {
            for r in &mut styled.runs {
                if p.bold != n.bold {
                    r.bold = n.bold;
                    r.weight = if n.bold { 700 } else { 400 };
                }
                if p.color != n.color {
                    r.color = n.color;
                }
                if p.size != n.size && p.size > 0.0 {
                    r.size *= n.size / p.size;
                }
            }
        }
    }
    note_html(&styled, k)
}
fn copy_resource(db: &Connection, old: i64, new: i64) -> Result<()> {
    let cols: Vec<String> = db
        .prepare("PRAGMA table_info(images)")?
        .query_map([], |r| r.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    let names = cols
        .iter()
        .map(|s| format!("\"{}\"", s.replace('"', "\"\"")))
        .collect::<Vec<_>>();
    let select = cols
        .iter()
        .zip(&names)
        .map(|(s, n)| if s == "id" { "?".into() } else { n.clone() })
        .collect::<Vec<String>>();
    db.execute(
        &format!(
            "INSERT INTO images ({}) SELECT {} FROM images WHERE id=?",
            names.join(","),
            select.join(",")
        ),
        params![new, old],
    )?;
    Ok(())
}
fn crop_path([x0, y0, x1, y1]: [f64; 4], m: Aff) -> String {
    let mut raw = 5u32.to_be_bytes().to_vec();
    for (j, (x, y)) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]
        .into_iter()
        .enumerate()
    {
        let (x, y) = m.apply(x, y);
        raw.extend_from_slice(&u32::from(j != 0).to_be_bytes());
        raw.extend_from_slice(&x.to_be_bytes());
        raw.extend_from_slice(&y.to_be_bytes());
    }
    raw.extend_from_slice(&[0; 8]);
    let mut out = 1024u32.to_be_bytes().to_vec();
    out.push(0);
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"QPainterPath\0");
    out.extend_from_slice(&raw);
    out.into_iter().map(char::from).collect()
}
fn order(z: f64) -> Result<String> {
    ensure!(z.is_finite(), "nonfinite stacking order");
    fn integer(n: u64, shift: usize, negative: bool) -> Vec<u8> {
        let mut limbs = vec![0u32; shift / 32 + 3];
        for j in 0..64 {
            if n & (1u64 << j) != 0 {
                let bit = j + shift;
                limbs[bit / 32] |= 1u32 << (bit % 32);
            }
        }
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        let sign = if limbs.is_empty() {
            0u32
        } else if negative {
            u32::MAX
        } else {
            1
        };
        let mut out = sign.to_be_bytes().to_vec();
        out.extend_from_slice(&(limbs.len() as u64).to_be_bytes());
        for n in limbs {
            out.extend_from_slice(&n.to_be_bytes());
        }
        out
    }
    let bits = z.abs().to_bits();
    let e = ((bits >> 52) & 0x7ff) as i32;
    let m = (bits & ((1u64 << 52) - 1)) | if e == 0 { 0 } else { 1u64 << 52 };
    let shift = if e == 0 { -1074 } else { e - 1023 - 52 };
    let mut payload = integer(m, shift.max(0) as usize, z.is_sign_negative());
    payload.extend_from_slice(&integer(1, (-shift).max(0) as usize, false));
    let mut raw = 1024u32.to_be_bytes().to_vec();
    raw.push(0);
    raw.extend_from_slice(&12u32.to_be_bytes());
    raw.extend_from_slice(b"BigRational\0");
    raw.extend_from_slice(&payload);
    Ok(raw.into_iter().map(char::from).collect())
}
pub(crate) fn wrap_source(source: &[u8], db: &[u8], thumbnail: Option<&[u8]>) -> Result<Vec<u8>> {
    let off = crate::v2::sqlite_offset(source).context("invalid source container")?;
    let h = source.len() - off;
    let (_, p) = crate::geom::qstring(source, 0)?;
    let (_, app_end) = crate::geom::qstring(source, p + 12)?;
    let (_, checksum_end) = crate::geom::qstring(source, app_end)?;
    ensure!(checksum_end <= h, "invalid header extent");
    // The rewritten header always carries a 32-hex MD5 QString (4 + 64 bytes), whatever the
    // source's checksum looked like, so the header/db split is measured on the output prefix.
    let new_checksum_end = app_end + 4 + 64;
    // `Some` swaps the header thumbnail (QByteArray); `None` keeps the source's.
    let mut head = match thumbnail {
        Some(t) => {
            let mut v = u32::try_from(t.len())?.to_be_bytes().to_vec();
            v.extend_from_slice(t);
            v
        }
        None => source[checksum_end..h].to_vec(),
    };
    // Deleting images can shrink the database below the header: an old thumbnail then no
    // longer fits behind it, so it is dropped (empty QByteArray).
    if thumbnail.is_none() && new_checksum_end + head.len() > db.len() {
        head = 0u32.to_be_bytes().to_vec();
    }
    let h = new_checksum_end + head.len();
    ensure!(h <= db.len(), "invalid header extent");
    let mut prefix = source[..app_end].to_vec();
    prefix[p + 4..p + 12].copy_from_slice(&(db.len() as u64).to_be_bytes());
    let mut tail = head;
    tail.extend_from_slice(&db[h..]);
    tail.extend_from_slice(&db[..h]);
    crate::geom::put_qstring(&mut prefix, &format!("{:x}", md5::compute(&tail)));
    prefix.extend_from_slice(&tail);
    Ok(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_v2::rational;
    use crate::{PurText, read, read_lossless_bytes, write_lossless};

    #[test]
    fn wrap_source_handles_empty_checksum_and_shrunk_database() {
        let jpeg = [vec![0xFF, 0xD8, 0xFF, 0xE0], vec![9; 80]].concat();
        let base = crate::write_v2_bytes_with_thumbnail(
            &crate::PurBoard {
                version: String::new(),
                images: vec![],
                texts: vec![],
                groups: vec![],
                drawings: vec![],
                scene: Default::default(),
                warnings: vec![],
            },
            &[],
            Some(&jpeg),
        )
        .unwrap();
        let off = crate::v2::sqlite_offset(&base).unwrap();
        let db = crate::v2::sqlite_bytes(&base, off);
        let (_, p) = crate::geom::qstring(&base, 0).unwrap();
        let (_, app_end) = crate::geom::qstring(&base, p + 12).unwrap();
        // The same container, but with an empty header checksum (a valid 2.x variant).
        let split = |thumb: &[u8]| {
            let mut head = (thumb.len() as u32).to_be_bytes().to_vec();
            head.extend_from_slice(thumb);
            let mut out = base[..app_end].to_vec();
            out[p + 4..p + 12].copy_from_slice(&(db.len() as u64).to_be_bytes());
            crate::geom::put_qstring(&mut out, "");
            let h = out.len() + head.len();
            out.extend_from_slice(&head);
            out.extend_from_slice(&db[h..]);
            out.extend_from_slice(&db[..h]);
            out
        };
        let source = split(&jpeg);
        assert_eq!(crate::v2::sqlite_offset(&source), Some(db.len()));
        for thumb in [None, Some(&jpeg[..])] {
            let out = wrap_source(&source, &db, thumb).unwrap();
            let o = crate::v2::sqlite_offset(&out).expect("output keeps a valid split");
            assert_eq!(crate::v2::sqlite_bytes(&out, o), db);
            assert_eq!(crate::extract_thumbnail_bytes(&out).as_deref(), Some(&jpeg[..]));
        }
        // A header thumbnail larger than the (shrunk) database is dropped instead of failing.
        let big = [vec![0xFF, 0xD8, 0xFF, 1], vec![7; 10_000]].concat();
        let source = split(&big);
        let small = &db[..8192];
        let out = wrap_source(&source, small, None).unwrap();
        let o = crate::v2::sqlite_offset(&out).unwrap();
        assert_eq!(crate::v2::sqlite_bytes(&out, o), small);
        assert_eq!(crate::extract_thumbnail_bytes(&out), None);
    }

    fn png(color: u8) -> Vec<u8> {
        let mut out = vec![];
        image::RgbImage::from_pixel(24, 12, image::Rgb([color, 60, 80]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }
    fn image(id: i64, name: &str) -> crate::PurImage {
        crate::PurImage {
            source_id: Some(id),
            bytes: png(40),
            ext: "png".into(),
            name: name.into(),
            x: 2.0,
            y: 5.0,
            scale_x: -2.0,
            scale_y: 3.0,
            rotation: 23.0,
            crop: Some([0.1, 0.2, 0.7, 0.6]),
            z: id as f64,
            grayscale: false,
            placed: true,
            source: "origin-label".into(),
            origin: "origin-label".into(),
            source_path: "assets/linked.png".into(),
            opacity: 0.7,
            locked: true,
            comment: Some("hello".into()),
            playback_state: 3,
            playback_frame: 7,
            playback_speed: 0.75,
            smooth: false,
        }
    }
    fn rows(db: &Connection, table: &str, filter: &str) -> Vec<Vec<Value>> {
        let mut s = db
            .prepare(&format!("SELECT * FROM {table} {filter}"))
            .unwrap();
        let n = s.column_count();
        s.query_map([], |r| {
            (0..n)
                .map(|i| r.get(i))
                .collect::<rusqlite::Result<Vec<Value>>>()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }
    fn stroke_payload(width: f64, style: u32) -> Vec<u8> {
        let name = b"QList<GraphicsDrawItem::Stroke>\0";
        let mut out = 1024u32.to_be_bytes().to_vec();
        out.push(0);
        out.extend_from_slice(&(name.len() as u32).to_be_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&[100, 1]);
        for v in [200u16 * 257, 88 * 257, 252 * 257, 0, 0] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&4u32.to_be_bytes());
        for (kind, x, y) in [
            (0u32, 0f64, 0f64),
            (2, 60.0, 0.0),
            (3, 60.0, 40.0),
            (3, 100.0, 40.0),
        ] {
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
        }
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&[0; 16]);
        out.extend_from_slice(&style.to_be_bytes());
        out
    }

    /// Every `images.format` cell of a written document.
    fn formats(raw: &[u8]) -> Vec<String> {
        let tmp = TempDb::new().unwrap();
        std::fs::write(&tmp.0, crate::v2::sqlite_bytes(raw, crate::v2::sqlite_offset(raw).unwrap())).unwrap();
        let db = Connection::open(&tmp.0).unwrap();
        let mut q = db.prepare("SELECT format FROM images ORDER BY id").unwrap();
        q.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn format_comes_from_the_bytes_and_a_resized_replacement_stays_centred() {
        let mut jpeg = vec![];
        image::RgbImage::from_pixel(24, 12, image::Rgb([1, 2, 3]))
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let mut photo = image(1, "photo");
        (photo.bytes, photo.ext, photo.crop, photo.rotation) = (jpeg, "jpeg".into(), None, 0.0);
        let board = PurBoard {
            version: String::new(),
            images: vec![photo],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let raw = crate::write_v2::write(&board).unwrap();
        assert_eq!(formats(&raw), ["JPG"], "PureRef's name, not the `.jpeg` extension");

        // New pixels of another size (40 × 12 PNG) at the same place and scale.
        let mut value = read_lossless_bytes(raw).unwrap();
        let centre = |i: &crate::PurImage, w: f64, h: f64| (i.x + w * i.scale_x.abs() / 2.0, i.y + h * i.scale_y.abs() / 2.0);
        let before = centre(&value.board.images[0], 24.0, 12.0);
        let mut wide = vec![];
        image::RgbImage::from_pixel(40, 12, image::Rgb([9, 9, 9]))
            .write_to(&mut std::io::Cursor::new(&mut wide), image::ImageFormat::Png)
            .unwrap();
        value.board.images[0].bytes = wide;
        let out = write(&value.source, &value.source_board, &value.board).unwrap();
        assert_eq!(formats(&out).last().map(String::as_str), Some("PNG"), "the new resource row");
        let back = crate::read_bytes(&out).unwrap();
        let after = centre(&back.images[0], 40.0, 12.0);
        assert!((after.0 - before.0).abs() < 1e-6 && (after.1 - before.1).abs() < 1e-6, "{before:?} -> {after:?}");
    }

    #[test]
    fn mixed_mutation_preserves_unrelated_rows_header_and_nested_affine() {
        let mut board = PurBoard {
            version: String::new(),
            images: vec![
                image(10, "untouched"),
                image(11, "replace"),
                image(12, "delete"),
                image(13, "move"),
            ],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        for (id, text) in [(20, "custom"), (21, "format"), (22, "keep HTML")] {
            board.texts.push(PurText {
                source_id: Some(id),
                text: text.into(),
                w: 180.0,
                h: 60.0,
                size: 22.0,
                color: [220, 210, 200, 255],
                opacity: 0.8,
                fixed_size: true,
                z: id as f64,
                ..Default::default()
            });
        }
        let tmp = TempDb::new().unwrap();
        let raw = crate::write_v2::write(&board).unwrap();
        std::fs::write(
            &tmp.0,
            crate::v2::sqlite_bytes(&raw, crate::v2::sqlite_offset(&raw).unwrap()),
        )
        .unwrap();
        let src = Connection::open(&tmp.0).unwrap();
        src.execute_batch("ALTER TABLE items ADD COLUMN vendor_item BLOB; UPDATE items SET vendor_item=x'ff0012'; ALTER TABLE images ADD COLUMN vendor_resource TEXT; UPDATE images SET vendor_resource='retain'; ALTER TABLE items_notes ADD COLUMN vendor_note TEXT; UPDATE items_notes SET vendor_note='preserve'; CREATE TABLE vendor(payload BLOB); INSERT INTO vendor VALUES(x'0011ff'); UPDATE metadata SET last_save_path='original',horizontal_scroll=812,vertical_scroll=-37;").unwrap();
        let group_tf = transform(Aff {
            a: 1.5,
            b: 0.3,
            c: -0.2,
            d: 2.0,
            tx: 100.0,
            ty: 200.0,
        });
        src.execute("INSERT INTO items (id,parent,name,transform,sort_order,z,opacity,locked,comment,vendor_item) VALUES(100,-1,'parent',?,?,0,0.4,1,'group comment',x'abcdef')",params![group_tf,rational(1)]).unwrap();
        src.execute("INSERT INTO items_groups VALUES (100,'#99887766',1)", [])
            .unwrap();
        src.execute("INSERT INTO items (id,parent,name,transform,sort_order,z,opacity,locked,comment) VALUES(101,100,'child group',?,?,1,1,0,NULL)",params![transform(Aff::translate(20.0,-30.0)),rational(2)]).unwrap();
        src.execute("INSERT INTO items_groups VALUES (101,NULL,0)", [])
            .unwrap();
        let asymmetric = transform(Aff {
            a: -2.0,
            b: 0.4,
            c: 0.7,
            d: 3.0,
            tx: 50.0,
            ty: 70.0,
        });
        src.execute(
            "UPDATE items SET parent=101,transform=? WHERE id IN (20,21,22,10,11,13)",
            [&asymmetric],
        )
        .unwrap();
        src.execute("UPDATE items_notes SET fixed_size=?,text='<html><body><p style=\"font-size:22px\">keep HTML  </p><!-- private --></body></html>',background_color=NULL,style=7 WHERE id=22",[doubles(22,&[240.0,-1.0])]).unwrap();
        src.execute(
            "UPDATE items_notes SET fixed_size=? WHERE id=21",
            [doubles(22, &[-1.0, 120.0])],
        )
        .unwrap();
        // A valid empty stroke-list QVariant. Preserve BLOB storage class too.
        let mut strokes = 1024u32.to_be_bytes().to_vec();
        strokes.push(0);
        let name = b"QList<GraphicsDrawItem::Stroke>\0";
        strokes.extend_from_slice(&(name.len() as u32).to_be_bytes());
        strokes.extend_from_slice(name);
        strokes.extend_from_slice(&0u32.to_be_bytes());
        src.execute("INSERT INTO items (id,parent,name,transform,sort_order,z,opacity,locked) VALUES(102,101,'drawing',?,?,2,0.3,0)",params![asymmetric,rational(3)]).unwrap();
        src.execute("INSERT INTO items_drawings VALUES(102,?)", [&strokes])
            .unwrap();
        src.execute("UPDATE items_images SET flags=flags|128 WHERE id=10", [])
            .unwrap();
        src.execute("UPDATE images SET origin='distinct-origin',source='relative/source.png',source_type=2 WHERE id=(SELECT image FROM items_images WHERE id=10)",[]).unwrap();
        let original_resource_rows = rows(&src, "images", "ORDER BY id");
        let orig = std::fs::read(&tmp.0).unwrap();
        // Nondefault app version, reserved bits and a real nonempty header
        // thumbnail must survive a changed database, not only a raw copy.
        let mut prefix = vec![];
        crate::geom::put_qstring(&mut prefix, "2.1");
        prefix.extend_from_slice(&77u32.to_be_bytes());
        prefix.extend_from_slice(&(orig.len() as u64).to_be_bytes());
        crate::geom::put_qstring(&mut prefix, "2.9.7-private");
        let thumb = b"header thumbnail opaque bytes";
        let h = prefix.len() + 68 + 4 + thumb.len();
        let mut tail = (thumb.len() as u32).to_be_bytes().to_vec();
        tail.extend_from_slice(thumb);
        tail.extend_from_slice(&orig[h..]);
        tail.extend_from_slice(&orig[..h]);
        crate::geom::put_qstring(&mut prefix, &format!("{:x}", md5::compute(&tail)));
        prefix.extend_from_slice(&tail);
        let source = prefix;
        let mut value = read_lossless_bytes(source.clone()).unwrap();
        assert_eq!(value.board.images[0].origin, "distinct-origin");
        assert_eq!(value.board.images[0].source_path, "relative/source.png");
        let note = value
            .board
            .texts
            .iter_mut()
            .find(|n| n.source_id == Some(20))
            .unwrap();
        note.text = "changed note".into();
        note.x += 31.0;
        note.y -= 17.0;
        let fmt = value
            .board
            .texts
            .iter_mut()
            .find(|n| n.source_id == Some(21))
            .unwrap();
        fmt.bold = true;
        fmt.color = [20, 90, 170, 255];
        fmt.paras[0].align = 2;
        value.board.images.retain(|i| i.source_id != Some(12));
        let replace = value
            .board
            .images
            .iter_mut()
            .find(|i| i.source_id == Some(11))
            .unwrap();
        replace.bytes = png(230);
        replace.name = "replaced image".into();
        replace.crop = Some([0.2, 0.1, 0.5, 0.7]);
        replace.z = 91.0;
        let moved = value
            .board
            .images
            .iter_mut()
            .find(|i| i.source_id == Some(13))
            .unwrap();
        moved.x += 45.0;
        moved.y += 22.0;
        value.board.images.push(image(1000, "new image"));
        value.board.groups.push(crate::PurGroup {
            source_id: Some(1001),
            name: "new group".into(),
            parent_id: Some(100),
            opacity: 0.9,
            ..Default::default()
        });
        value.board.drawings.push(crate::PurDrawing {
            source_id: Some(1002),
            name: "new drawing".into(),
            parent_id: Some(1001),
            opacity: 0.6,
            strokes: strokes.clone(),
            ..Default::default()
        });
        value.board.texts.push(PurText {
            source_id: Some(1003),
            text: String::new(),
            fixed_dimensions: Some([200.0, -1.0]),
            opacity: 1.0,
            ..Default::default()
        });
        let dest = tmp.0.with_extension("pur");
        write_lossless(&dest, &value).unwrap();
        let output = std::fs::read(&dest).unwrap();
        let back = read(&dest).unwrap();
        assert_eq!(back.images.len(), 4);
        assert_eq!(back.groups.len(), 3);
        assert_eq!(back.drawings.len(), 2);
        assert_eq!(back.texts.len(), 4);
        assert_eq!(
            back.texts
                .iter()
                .find(|n| n.source_id == Some(1003))
                .unwrap()
                .fixed_dimensions,
            Some([200.0, -1.0])
        );
        assert!(
            back.texts
                .iter()
                .find(|n| n.source_id == Some(21))
                .unwrap()
                .bold
        );
        assert_eq!(
            back.scene[&11].local, value.board.scene[&11].local,
            "resource replacement/crop must retain source item affine"
        );
        let was = value.board.scene[&13].world;
        let moved = back.scene[&13].world;
        for j in 0..4 {
            assert!((was[j] - moved[j]).abs() < 1e-9);
        }
        assert!((moved[4] - was[4] - 45.0).abs() < 1e-9);
        assert!((moved[5] - was[5] - 22.0).abs() < 1e-9);
        let before = value.board.scene.get(&20).unwrap().world;
        let now = back.scene.get(&20).unwrap().world;
        for j in 0..4 {
            assert!((before[j] - now[j]).abs() < 1e-9)
        }
        assert!((now[4] - before[4] - 31.0).abs() < 1e-9);
        assert!((now[5] - before[5] + 17.0).abs() < 1e-9);
        let out_db = TempDb::new().unwrap();
        std::fs::write(
            &out_db.0,
            crate::v2::sqlite_bytes(&output, crate::v2::sqlite_offset(&output).unwrap()),
        )
        .unwrap();
        let dst = Connection::open(&out_db.0).unwrap();
        for (table, filter) in [
            ("items", "WHERE id IN (10,21,22,100,101,102) ORDER BY id"),
            ("items_images", "WHERE id=10"),
            ("items_notes", "WHERE id=22"),
            ("items_groups", "ORDER BY id LIMIT 2"),
            ("items_drawings", "WHERE id=102"),
            ("metadata", ""),
            ("vendor", ""),
        ] {
            assert_eq!(
                rows(&src, table, filter),
                rows(&dst, table, filter),
                "unrelated {table} {filter}"
            );
        }
        for old in original_resource_rows {
            let id = match &old[0] {
                Value::Integer(id) => *id,
                _ => panic!(),
            };
            assert_eq!(rows(&dst, "images", &format!("WHERE id={id}"))[0], old);
        }
        assert_eq!(rows(&dst, "items", "WHERE id=12").len(), 0);
        assert_eq!(
            dst.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        let (_, p) = crate::geom::qstring(&output, 0).unwrap();
        assert_eq!(crate::geom::u32_at(&output, p).unwrap(), 77);
        let (app, p) = crate::geom::qstring(&output, p + 12).unwrap();
        assert_eq!(app, "2.9.7-private");
        let (_, p) = crate::geom::qstring(&output, p).unwrap();
        assert_eq!(&output[p + 4..p + 4 + thumb.len()], thumb);
        if let Ok(dir) = std::env::var("REF_PUR_INTEROP_DIR") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(std::path::Path::new(&dir).join("mixed-source.pur"), source).unwrap();
            std::fs::write(std::path::Path::new(&dir).join("mixed-output.pur"), output).unwrap();
        }
        std::fs::remove_file(dest).unwrap();
    }

    #[test]
    fn failed_atomic_save_keeps_destination_and_cleans_unique_temps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.pur");
        std::fs::write(&path, b"original").unwrap();
        std::fs::create_dir(path.with_extension("pur.bak")).unwrap();
        assert!(crate::write_atomic(&path, b"new").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        std::fs::remove_dir(path.with_extension("pur.bak")).unwrap();
        crate::write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(
            std::fs::read(path.with_extension("pur.bak")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn relative_linked_source_resolves_without_embedding_and_missing_remote_are_reported() {
        let board = PurBoard {
            version: String::new(),
            images: vec![image(10, "linked")],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let raw = crate::write_v2::write(&board).unwrap();
        let tmp = TempDb::new().unwrap();
        std::fs::write(
            &tmp.0,
            crate::v2::sqlite_bytes(&raw, crate::v2::sqlite_offset(&raw).unwrap()),
        )
        .unwrap();
        let db = Connection::open(&tmp.0).unwrap();
        db.execute("UPDATE images SET source_type=2,data=NULL,origin='do-not-open-origin',source='assets/local.png'",[]).unwrap();
        drop(db);
        let raw = crate::write_v2::wrap(&std::fs::read(&tmp.0).unwrap(), None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/local.png"), png(90)).unwrap();
        let path = dir.path().join("board.pur");
        std::fs::write(&path, raw).unwrap();
        let mut b = crate::read_lossless(&path).unwrap();
        assert_eq!(b.board.images[0].bytes, png(90));
        assert_eq!(b.board.images[0].origin, "do-not-open-origin");
        b.board.images[0].locked = false;
        crate::write_lossless(&path, &b).unwrap();
        let out = std::fs::read(&path).unwrap();
        std::fs::write(
            &tmp.0,
            crate::v2::sqlite_bytes(&out, crate::v2::sqlite_offset(&out).unwrap()),
        )
        .unwrap();
        let db = Connection::open(&tmp.0).unwrap();
        assert_eq!(
            db.query_row("SELECT data FROM images", [], |r| r
                .get::<_, Option<Vec<u8>>>(0))
                .unwrap(),
            None
        );
        assert_eq!(
            db.query_row("SELECT source_type FROM images", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        std::fs::remove_file(dir.path().join("assets/local.png")).unwrap();
        let missing = crate::read_lossless(&path).unwrap();
        assert!(missing.board.images[0].bytes.is_empty());
        assert!(
            missing
                .board
                .warnings
                .iter()
                .any(|s| s.contains("unavailable"))
        );
        let mut invalid = missing.clone();
        invalid.board.images.push(image(100, "bad new image"));
        invalid.board.images.last_mut().unwrap().bytes.clear();
        let saved = std::fs::read(&path).unwrap();
        assert!(crate::write_lossless(&path, &invalid).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        db.execute(
            "UPDATE images SET source='https://example.invalid/image.png'",
            [],
        )
        .unwrap();
        drop(db);
        std::fs::write(
            &path,
            crate::write_v2::wrap(&std::fs::read(&tmp.0).unwrap(), None).unwrap(),
        )
        .unwrap();
        let remote = crate::read_lossless(&path).unwrap();
        assert!(
            remote
                .board
                .warnings
                .iter()
                .any(|s| s.contains("remote resource not fetched"))
        );
    }

    #[test]
    fn public_affine_and_group_drawing_edits_are_synchronized_without_touching_other_rows() {
        let mut board = PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![PurText {
                source_id: Some(1),
                text: "  whitespace  \n".into(),
                w: 100.0,
                h: 50.0,
                size: 22.0,
                opacity: 1.0,
                ..Default::default()
            }],
            groups: vec![crate::PurGroup {
                source_id: Some(2),
                name: "parent".into(),
                opacity: 1.0,
                ..Default::default()
            }],
            drawings: vec![crate::PurDrawing {
                source_id: Some(3),
                name: "drawing".into(),
                parent_id: Some(2),
                strokes: stroke_payload(5.0, 0),
                opacity: 0.8,
                ..Default::default()
            }],
            scene: Default::default(),
            warnings: vec![],
        };
        let matrix = crate::PurAffine::from_parts(-2.0, 3.0, 37.0, 20.0, 90.0);
        let local = [matrix.a, matrix.b, matrix.c, matrix.d, matrix.tx, matrix.ty];
        board.scene.insert(
            1,
            crate::PurSceneItem {
                parent_id: 2,
                name: Some("note name".into()),
                local,
                world: local,
                sort_order: vec![],
                z: 5.0,
                children: vec![],
            },
        );
        board.scene.insert(
            2,
            crate::PurSceneItem {
                parent_id: -1,
                name: Some("parent".into()),
                local: [1.0, 0.0, 0.0, 1.0, 100.0, 200.0],
                world: [1.0, 0.0, 0.0, 1.0, 100.0, 200.0],
                sort_order: vec![],
                z: 0.0,
                children: vec![1],
            },
        );
        let source = crate::write_v2::write(&board).unwrap();
        let mut b = read_lossless_bytes(source).unwrap();
        assert_eq!(b.board.texts[0].text, "  whitespace  \n");
        let parent = aff(b.board.scene[&2].world);
        let desired = matrix
            .then(&parent)
            .then(&crate::PurAffine::translate(70.0, -19.0));
        let local = desired.then(&parent.inverse().unwrap());
        b.board.scene.get_mut(&1).unwrap().local =
            [local.a, local.b, local.c, local.d, local.tx, local.ty];
        b.board.groups[0].locked = true;
        b.board.groups[0].background = Some([10, 20, 30, 140]);
        b.board.groups[0].lock_mode = 1;
        b.board.groups[0].name = "renamed".into();
        b.board.drawings[0].strokes = stroke_payload(12.0, 1);
        b.board.drawings[0].opacity = 0.4;
        b.board.drawings[0].comment = Some("edited stroke".into());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.pur");
        write_lossless(&path, &b).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.groups[0].name, "renamed");
        assert!(back.groups[0].locked);
        assert_eq!(back.groups[0].background, Some([10, 20, 30, 140]));
        assert_eq!(back.groups[0].lock_mode, 1);
        let world = aff(back.scene[&1].world);
        assert!((world.tx - desired.tx).abs() < 1e-9 && (world.ty - desired.ty).abs() < 1e-9);
        assert_eq!(back.texts[0].raw_html, b.board.texts[0].raw_html);
        assert_eq!(back.drawings[0].strokes, stroke_payload(12.0, 1));
        assert_eq!(back.drawings[0].opacity, 0.4);
        assert_eq!(back.drawings[0].comment.as_deref(), Some("edited stroke"));
        if let Ok(dir) = std::env::var("REF_PUR_INTEROP_DIR") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(&path, std::path::Path::new(&dir).join("drawing-edited.pur")).unwrap();
        }
    }

    #[test]
    fn format_only_edit_preserves_asymmetric_nested_matrix_and_partial_constraint() {
        let board = PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![PurText {
                text: "custom".into(),
                size: 22.0,
                color: [255; 4],
                w: 100.0,
                h: 40.0,
                ..Default::default()
            }],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let raw = crate::write_v2::write(&board).unwrap();
        let tmp = crate::write_v2::TempDb::new().unwrap();
        std::fs::write(
            &tmp.0,
            crate::v2::sqlite_bytes(&raw, crate::v2::sqlite_offset(&raw).unwrap()),
        )
        .unwrap();
        let db = Connection::open(&tmp.0).unwrap();
        db.execute_batch("ALTER TABLE items_notes ADD COLUMN private TEXT; UPDATE items_notes SET private='opaque'; CREATE TABLE vendor (payload BLOB); INSERT INTO vendor VALUES (x'00ff12');").unwrap();
        let matrix = crate::write_v2::transform(Aff {
            a: -2.0,
            b: 0.4,
            c: 0.7,
            d: 3.0,
            tx: 100.0,
            ty: 230.0,
        });
        let fixed = crate::write_v2::doubles(22, &[170.0, -1.0]);
        db.execute("UPDATE items SET transform=?", [&matrix])
            .unwrap();
        db.execute("UPDATE items_notes SET fixed_size=?", [&fixed])
            .unwrap();
        drop(db);
        let raw = crate::write_v2::wrap(&std::fs::read(&tmp.0).unwrap(), None).unwrap();
        let mut value = read_lossless_bytes(raw).unwrap();
        value.board.texts[0].bold = true;
        value.board.texts[0].color = [25, 80, 140, 255];
        let dest = tmp.0.with_extension("pur");
        write_lossless(&dest, &value).unwrap();
        let back = read(&dest).unwrap();
        assert!(back.texts[0].bold, "format-only edit must not be ignored");
        let raw = std::fs::read(&dest).unwrap();
        std::fs::write(
            &tmp.0,
            crate::v2::sqlite_bytes(&raw, crate::v2::sqlite_offset(&raw).unwrap()),
        )
        .unwrap();
        let db = Connection::open(&tmp.0).unwrap();
        assert_eq!(
            db.query_row("SELECT transform FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            matrix
        );
        assert_eq!(
            db.query_row("SELECT fixed_size FROM items_notes", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            fixed
        );
        assert_eq!(
            db.query_row("SELECT private FROM items_notes", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "opaque"
        );
        assert_eq!(
            db.query_row("SELECT payload FROM vendor", [], |r| r.get::<_, Vec<u8>>(0))
                .unwrap(),
            [0, 255, 18]
        );
        let _ = std::fs::remove_file(dest);
    }
}
