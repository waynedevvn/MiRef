//! Import side of linked images: route picks and OS drops, prepare previews, place items.
//!
//! Only OS file provenance (picker or OS drop) qualifies for linking; paste, URLs, promised/temp
//! files, capture, fetched bytes, board files and videos always embed. Paths stay in-process:
//! they enter through [`ImportInput`] and leave only into `boards/<id>/links.json` via
//! [`super::commit_link`].

use super::{
    ImportDone, ImportInput, ImportJob, ItemFailure, LinkEntry, OriginalsDone, OriginalsJob,
    PreparedLink, RelinkCandidate, RelinkScanDone, RelinkScanJob, SourceError, StoredPath, text,
    trf_dyn,
};
use crate::{Core, Effect, Store, library, media, theme};
use ref_editor::{Command, Kind, LinkedImage, Node, valid_hash};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Longest side of a generated link preview in pixels.
pub const PREVIEW_MAX_SIDE: u32 = 512;
/// Maximum encoded size of a generated link preview in bytes (2 MiB).
pub const PREVIEW_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum folder entries visited by a link repair scan (matches `library::scan_folder`).
#[cfg(not(target_arch = "wasm32"))]
const RELINK_SCAN_LIMIT: usize = 20_000;
/// Maximum folder depth visited by a link repair scan (matches `library::scan_folder`).
#[cfg(not(target_arch = "wasm32"))]
const RELINK_SCAN_DEPTH: usize = 4;

/// Source path for `hash` from the open board's verified (`Ok`) linked entries.
/// Used by native pixel sampling as the same fallback the canvas uses after `find_blob`.
pub fn source_path<'a>(core: &'a Core, hash: &str) -> Option<&'a Path> {
    cut!();
    let board = core.board_id.as_deref()?;
    if core.linked.board_id.as_deref() != Some(board) || core.linked.unreadable {
        return None;
    }
    if !super::native_supported(core) || super::is_shared(core, board) {
        return None;
    }
    core.linked.paths.get(hash).map(PathBuf::as_path)
}

/// Whether a path names a video container (videos always embed, never link).
pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "webm" | "mov" | "m4v"))
}

/// Basename of a local path without any parent directory.
pub fn basename(path: &Path) -> String {
    path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_owned()
}

fn err_not_linked(name: &str) -> String {
    trf_dyn(text::ERR_NOT_LINKED, &[("name", name)])
}

/// Start a link-import job for the open board if Link is enabled and allowed.
/// Returns `None` when the board must embed instead (setting is Embed, Home, shared, read-only, web).
pub fn start_import(core: &mut Core, inputs: Vec<ImportInput>, at: Option<[f64; 2]>) -> Option<Vec<Effect>> {
    cut!();
    let board_id = core.board_id.clone()?;
    if inputs.is_empty() || super::storage_for_import(core) != super::Storage::Link {
        return None;
    }
    let job = core.linked.start_job();
    Some(vec![Effect::ImportLinkedImages(ImportJob {
        job,
        board_id,
        inputs,
        max_file_bytes: core.media_limits.max_file_bytes,
        max_pixels: core.media_limits.max_pixels,
        at,
    })])
}

/// Prepare one local image for linking: read read-only under `max_file_bytes`, hash H, probe
/// upright metadata, enforce `max_pixels` with checked arithmetic before decode, decode the first
/// upright frame, and encode a metadata-free PNG preview (longest side ≤ 512, ≤ 2 MiB, no
/// enlargement, preserving aspect and alpha).
#[cfg(not(target_arch = "wasm32"))]
pub fn prepare_one(input: &ImportInput, max_file_bytes: u64, max_pixels: u64) -> Result<PreparedLink, ItemFailure> {
    use std::io::Read as _;

    let name = if input.name.is_empty() { basename(&input.path) } else { input.name.clone() };
    let fail = |message: String| ItemFailure { index: Some(input.index), name: name.clone(), message };
    let fail_not_linked = || fail(err_not_linked(&name));

    let (file, meta) = super::open_regular(&input.path, max_file_bytes).map_err(|err| fail(err.message(&name)))?;
    let mtime = super::mtime_ms(&meta);
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(16 * 1024 * 1024));
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| fail(SourceError::Unreadable.message(&name)))?;
    let size = bytes.len() as u64;
    if size > max_file_bytes {
        return Err(fail(SourceError::TooLarge.message(&name)));
    }

    let hash = blake3::hash(&bytes).to_hex().to_string();
    let probe = ref_pur::probe::probe(&bytes).ok_or_else(fail_not_linked)?;
    if !library::is_supported_image_mime(probe.mime) {
        return Err(fail_not_linked());
    }
    let (upright_w, upright_h) = probe.upright();
    if upright_w == 0 || upright_h == 0 {
        return Err(fail_not_linked());
    }
    let probed_pixels = u64::from(upright_w).checked_mul(u64::from(upright_h)).ok_or_else(fail_not_linked)?;
    if probed_pixels > max_pixels {
        return Err(fail_not_linked());
    }

    let img = decode_upright_bounded(&bytes, probe.width, probe.height, max_pixels).ok_or_else(fail_not_linked)?;
    let dhash = crate::dedup::dhash_image(&img);
    let has_alpha = img.color().has_alpha();
    let preview_img = if img.width() > PREVIEW_MAX_SIDE || img.height() > PREVIEW_MAX_SIDE {
        img.thumbnail(PREVIEW_MAX_SIDE, PREVIEW_MAX_SIDE)
    } else {
        img
    };
    let preview = encode_preview_png(&preview_img, has_alpha).ok_or_else(fail_not_linked)?;
    if preview.is_empty() || preview.len() > PREVIEW_MAX_BYTES {
        return Err(fail_not_linked());
    }
    let preview_hash = blake3::hash(&preview).to_hex().to_string();

    Ok(PreparedLink {
        index: input.index,
        hash,
        name,
        mime: probe.mime.to_owned(),
        size,
        width: upright_w as f64,
        height: upright_h as f64,
        animated: probe.animated,
        dhash,
        preview_hash,
        preview,
        path: input.path.clone(),
        mtime,
    })
}

/// Web builds have no local filesystem sources.
#[cfg(target_arch = "wasm32")]
pub fn prepare_one(input: &ImportInput, _max_file_bytes: u64, _max_pixels: u64) -> Result<PreparedLink, ItemFailure> {
    let name = if input.name.is_empty() { basename(&input.path) } else { input.name.clone() };
    Err(ItemFailure { index: Some(input.index), name: name.clone(), message: err_not_linked(&name) })
}

/// Decode the first frame with `image::Limits` checked before pixel allocation, then apply EXIF
/// orientation once (matching `ref_pur::probe::decode_upright`).
#[cfg(not(target_arch = "wasm32"))]
fn decode_upright_bounded(bytes: &[u8], expected_w: u32, expected_h: u32, max_pixels: u64) -> Option<image::DynamicImage> {
    use image::ImageDecoder as _;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(expected_w.max(1));
    limits.max_image_height = Some(expected_h.max(1));
    if max_pixels != u64::MAX {
        let cap = max_pixels.saturating_mul(16).min(512 * 1024 * 1024);
        limits.max_alloc = Some(cap.max(1024 * 1024));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (dw, dh) = decoder.dimensions();
    let decoded_pixels = u64::from(dw).checked_mul(u64::from(dh))?;
    if dw == 0 || dh == 0 || decoded_pixels > max_pixels {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    Some(img)
}

/// Encode `img` as a metadata-free 8-bit PNG (RGBA when `has_alpha`, else RGB), staying ≤ 2 MiB.
#[cfg(not(target_arch = "wasm32"))]
fn encode_preview_png(img: &image::DynamicImage, has_alpha: bool) -> Option<Vec<u8>> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};

    let (color, data): (image::ExtendedColorType, Vec<u8>) = if has_alpha {
        (image::ExtendedColorType::Rgba8, img.to_rgba8().into_raw())
    } else {
        (image::ExtendedColorType::Rgb8, img.to_rgb8().into_raw())
    };
    for compression in [CompressionType::Default, CompressionType::Best] {
        let mut out = Vec::new();
        let encoder = PngEncoder::new_with_quality(&mut out, compression, FilterType::Adaptive);
        encoder.write_image(&data, img.width(), img.height(), color).ok()?;
        if out.len() <= PREVIEW_MAX_BYTES {
            return Some(out);
        }
    }
    None
}

/// Run an [`ImportJob`] across `inputs`, acquiring a worker gate slot per item and stopping early
/// when `is_cancelled()` becomes true (returns `None` when cancelled).
pub fn prepare_links_job<G>(
    job: &ImportJob,
    is_cancelled: impl Fn() -> bool,
    acquire: impl Fn() -> G,
) -> Option<ImportDone> {
    let mut links = Vec::new();
    let mut failed = Vec::new();
    for input in &job.inputs {
        if is_cancelled() {
            return None;
        }
        let _slot = acquire();
        if is_cancelled() {
            return None;
        }
        match prepare_one(input, job.max_file_bytes, job.max_pixels) {
            Ok(link) => links.push(link),
            Err(err) => failed.push(err),
        }
    }
    if is_cancelled() {
        return None;
    }
    links.sort_by_key(|link| link.index);
    Some(ImportDone {
        job: job.job,
        board_id: job.board_id.clone(),
        links,
        failed,
        at: job.at,
    })
}

/// Scan `job.folder` (depth 4, 20,000 entries, no symlinked folders) for wanted link sources.
/// Compares lowercase basename, then size, then streaming BLAKE3 hash H.
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_linked_folder(job: &RelinkScanJob, is_cancelled: impl Fn() -> bool) -> Option<RelinkScanDone> {
    use std::collections::{BTreeSet, VecDeque};

    let base = |name: &str| name.rsplit(['/', '\\']).next().unwrap_or(name).trim().to_lowercase();
    let wanted_names: BTreeSet<String> = job
        .wanted
        .iter()
        .map(|w| base(&w.name))
        .filter(|name| !name.is_empty())
        .collect();

    let mut found: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut queue = VecDeque::from([(job.folder.clone(), 0usize)]);
    let mut visited = 0usize;
    let mut truncated = false;

    'walk: while let Some((dir, depth)) = queue.pop_front() {
        if is_cancelled() {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if is_cancelled() {
                return None;
            }
            visited += 1;
            if visited > RELINK_SCAN_LIMIT {
                truncated = true;
                break 'walk;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                if depth < RELINK_SCAN_DEPTH {
                    queue.push_back((path, depth + 1));
                } else {
                    truncated = true;
                }
            } else if kind.is_file() || (kind.is_symlink() && std::fs::metadata(&path).is_ok_and(|m| m.is_file())) {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if wanted_names.contains(&name) {
                    found.entry(name).or_default().push(path);
                }
            }
        }
    }

    let mut verified = Vec::new();
    let mut changed = Vec::new();
    let mut not_found = Vec::new();
    let mut hashed: BTreeMap<PathBuf, (String, u64, i64)> = BTreeMap::new();

    for wanted in &job.wanted {
        if is_cancelled() {
            return None;
        }
        let key = base(&wanted.name);
        let Some(candidates) = found.get(&key) else {
            not_found.push(wanted.binding.clone());
            continue;
        };
        let mut exact_match = None;
        let mut first_changed = None;
        for path in candidates {
            if is_cancelled() {
                return None;
            }
            let Ok(meta) = std::fs::metadata(path) else { continue };
            if !meta.is_file() || meta.len() > job.max_file_bytes {
                continue;
            }
            let size = meta.len();
            if size != wanted.size {
                if first_changed.is_none()
                    && let Ok((hash, sz, mtime)) = cached_hash(&mut hashed, path, job.max_file_bytes)
                {
                    first_changed = Some(RelinkCandidate {
                        binding: wanted.binding.clone(),
                        path: path.clone(),
                        hash,
                        size: sz,
                        mtime,
                    });
                }
                continue;
            }
            if let Ok((hash, sz, mtime)) = cached_hash(&mut hashed, path, job.max_file_bytes) {
                let candidate = RelinkCandidate {
                    binding: wanted.binding.clone(),
                    path: path.clone(),
                    hash: hash.clone(),
                    size: sz,
                    mtime,
                };
                if hash == wanted.asset {
                    exact_match = Some(candidate);
                    break;
                } else if first_changed.is_none() {
                    first_changed = Some(candidate);
                }
            }
        }
        if let Some(hit) = exact_match {
            verified.push(hit);
        } else if let Some(diff) = first_changed {
            changed.push(diff);
        } else {
            not_found.push(wanted.binding.clone());
        }
    }

    Some(RelinkScanDone {
        job: job.job,
        board_id: job.board_id.clone(),
        verified,
        changed,
        not_found,
        truncated,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn cached_hash(
    cache: &mut BTreeMap<PathBuf, (String, u64, i64)>,
    path: &Path,
    max_file_bytes: u64,
) -> Result<(String, u64, i64), SourceError> {
    if let Some(hit) = cache.get(path) {
        return Ok(hit.clone());
    }
    let hashed = super::hash_source(path, max_file_bytes)?;
    cache.insert(path.to_path_buf(), hashed.clone());
    Ok(hashed)
}

/// Web builds have no local filesystem folders to scan.
#[cfg(target_arch = "wasm32")]
pub fn scan_linked_folder(job: &RelinkScanJob, _is_cancelled: impl Fn() -> bool) -> Option<RelinkScanDone> {
    Some(RelinkScanDone {
        job: job.job,
        board_id: job.board_id.clone(),
        verified: Vec::new(),
        changed: Vec::new(),
        not_found: job.wanted.iter().map(|w| w.binding.clone()).collect(),
        truncated: false,
    })
}

/// Read and verify original bytes for an [`OriginalsJob`] off the UI thread.
/// Sources with `path: Some(_)` read via [`super::read_source`]; `None` reads the board's blob.
pub fn read_originals(
    job: &OriginalsJob,
    store: &dyn Store,
    is_cancelled: impl Fn() -> bool,
) -> Option<OriginalsDone> {
    let mut read = Vec::new();
    let mut failed = Vec::new();
    for source in &job.items {
        if is_cancelled() {
            return None;
        }
        let outcome = if let Some(path) = &source.path {
            super::read_source(path, &source.asset, job.max_file_bytes)
        } else {
            let blob = library::blob_path(Some(&job.board_id), &source.asset)
                .and_then(|rel| store.read(&rel))
                .or_else(|| library::legacy_blob_path(&source.asset).and_then(|rel| store.read(&rel)));
            match blob {
                Some(bytes) if bytes.len() as u64 > job.max_file_bytes => Err(SourceError::TooLarge),
                Some(bytes) if blake3::hash(&bytes).to_hex().as_str() == source.asset => Ok(bytes),
                Some(_) => Err(SourceError::Changed),
                None => Err(SourceError::Missing),
            }
        };
        match outcome {
            Ok(bytes) => read.push((source.item.clone(), source.asset.clone(), bytes)),
            Err(err) => failed.push(ItemFailure {
                index: None,
                name: source.name.clone(),
                message: err.message(&source.name),
            }),
        }
    }
    if is_cancelled() {
        return None;
    }
    Some(OriginalsDone {
        job: job.job,
        board_id: job.board_id.clone(),
        purpose: job.purpose,
        read,
        failed,
    })
}

/// A prepared batch arrived from the worker: validate → publish P → write `links.json` → record
/// truthful H and P metadata in `assets.json` → commit ONE `Command::Put` (which raises `studio.version`
/// to 3 in the same Loro change). Never writes H to the blob store.
pub fn on_imported(core: &mut Core, mut done: ImportDone) -> Vec<Effect> {
    cut!();
    // Drop late results from another tab/board or after close/reopen.
    if core.board_id.as_deref() != Some(done.board_id.as_str())
        || core.linked.board_id.as_deref() != Some(done.board_id.as_str())
    {
        return Vec::new();
    }

    let mut effects: Vec<Effect> = done.failed.into_iter().map(|f| Effect::Error(f.message)).collect();
    if done.links.is_empty() {
        return effects;
    }
    if !super::link_allowed(core, &done.board_id) {
        let key = if super::is_shared(core, &done.board_id) {
            text::ERR_SHARED
        } else {
            text::ERR_UNAVAILABLE
        };
        effects.push(Effect::Error(trf_dyn(key, &[])));
        return effects;
    }

    done.links.sort_by_key(|link| link.index);
    let board_id = done.board_id;
    let nearest = media::default_nearest_sampling(core);
    let mut base_z = core
        .board
        .as_ref()
        .map(|b| b.items().iter().map(|n| n.z).fold(0.0f64, f64::max))
        .unwrap_or(0.0);
    let mut existing_dup: Option<String> = None;
    let mut nodes: Vec<Node> = Vec::new();
    let mut verified_bindings: Vec<(String, (u64, i64))> = Vec::new();
    let mut catalog_changed = false;

    for link in done.links {
        if !valid_prepared_link(core, &link) {
            effects.push(Effect::Error(err_not_linked(&link.name)));
            continue;
        }
        let preview_dims = match library::probe_media(&link.preview) {
            Some((mime, pw, ph)) if mime == "image/png" && pw > 0.0 && ph > 0.0 => (pw, ph),
            _ => {
                effects.push(Effect::Error(err_not_linked(&link.name)));
                continue;
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if !matches!(super::is_managed_source(core, &link.path), Ok(false)) {
            effects.push(Effect::Error(err_not_linked(&link.name)));
            continue;
        }

        // Publish P only — never write H through store_blob. For a tiny image where P == H,
        // the blob deduplicates and the descriptor still marks the item as linked.
        if library::publish_blob(core, Some(&board_id), &link.preview_hash, &link.preview).is_err() {
            effects.push(Effect::Error(err_not_linked(&link.name)));
            continue;
        }

        let (item_id, binding) = {
            let board = core.board.as_mut().unwrap();
            (board.new_id(), board.new_id())
        };
        let entry = LinkEntry {
            item: item_id.clone(),
            asset: link.hash.clone(),
            preview: link.preview_hash.clone(),
            name: link.name.clone(),
            path: StoredPath::from_path(&link.path),
            size: link.size,
            mtime: link.mtime,
        };
        let stat = (link.size, link.mtime);
        if let Err(err) = super::commit_link(core, &board_id, &binding, entry, stat) {
            effects.push(Effect::Error(err.to_string()));
            continue;
        }
        verified_bindings.push((binding.clone(), stat));

        let kind = library::media_kind(&link.mime, link.animated);
        if existing_dup.is_none() {
            existing_dup = crate::dedup::find_existing_match(
                core,
                &link.hash,
                link.dhash,
                matches!(kind, Kind::Image | Kind::Gif),
            );
        }
        if let Some(dhash) = link.dhash {
            core.arrange.dhashes.entry(link.hash.clone()).or_insert(Some(dhash));
        } else {
            core.arrange.dhashes.entry(link.hash.clone()).or_insert(None);
        }

        // Record H's truthful metadata (basename only, never a path). Keep an existing record
        // intact if an embedded twin already created one.
        if !core.library.assets.contains_key(&link.hash) {
            core.library.assets.insert(
                link.hash.clone(),
                library::Asset {
                    id: link.hash.clone(),
                    name: link.name.clone(),
                    mime: link.mime.clone(),
                    size: link.size,
                    width: link.width,
                    height: link.height,
                    duration: None,
                    poster: None,
                    storage: "native".into(),
                    dhash: link.dhash,
                    animated: link.animated,
                },
            );
            catalog_changed = true;
        }
        // Record P's truthful metadata unless P == H (never overwrite H's record).
        if link.preview_hash != link.hash && !core.library.assets.contains_key(&link.preview_hash) {
            core.library.assets.insert(
                link.preview_hash.clone(),
                library::Asset {
                    id: link.preview_hash.clone(),
                    name: String::new(),
                    mime: "image/png".into(),
                    size: link.preview.len() as u64,
                    width: preview_dims.0,
                    height: preview_dims.1,
                    duration: None,
                    poster: None,
                    storage: "native".into(),
                    dhash: None,
                    animated: false,
                },
            );
            catalog_changed = true;
        }

        base_z += 1.0;
        let mut node = library::item(&item_id, kind, 0.0, 0.0);
        node.width = link.width;
        node.height = link.height;
        node.name = link.name;
        node.asset = Some(link.hash.clone());
        node.linked_image = Some(LinkedImage {
            for_asset: link.hash,
            preview: link.preview_hash,
            binding,
        });
        if matches!(kind, Kind::Image | Kind::Gif) {
            node.nearest = nearest;
        }
        node.z = base_z;
        nodes.push(node);
    }

    if catalog_changed && let Err(err) = library::flush_assets(core) {
        effects.push(Effect::Error(err.to_string()));
    }
    if nodes.is_empty() {
        return effects;
    }

    let sizes: Vec<(f64, f64)> = nodes.iter().map(|n| media::native_media_size(core, n)).collect();
    let scale = media::placement_scale(core, &sizes);
    for node in &mut nodes {
        media::scale_media_node(core, node, scale);
    }
    let target = done.at.unwrap_or_else(|| core.shown_camera().to_world(core.viewport_center()));
    let gap = f64::from(theme::ARRANGE_GAP) / core.shown_camera().zoom.max(1e-6);
    media::pack_or_center_new_nodes(core, &mut nodes, target, gap);
    let select = media::select_new_images(core);

    let board = core.board.as_mut().unwrap();
    match board.commit(Command::Put { items: nodes }) {
        Ok(change) => {
            core.library.dirty = true;
            effects.push(Effect::Items { changed: change.changed.clone(), deleted: change.deleted });
            if select {
                core.selection = change.changed;
                effects.push(Effect::Selection);
            }
            crate::dedup::warn_if_duplicate(core, existing_dup, &mut effects);
            // Activate the newly committed bindings immediately as verified Ok (we just read and
            // hashed them in this import), without resetting existing active links back to Checking.
            core.linked.active = super::active_bindings(core);
            for (binding, stat) in verified_bindings {
                if core.linked.active.contains(&binding) {
                    core.linked.status.insert(binding.clone(), super::LinkStatus::Ok);
                    core.linked.verified.insert(binding, stat);
                }
            }
            core.linked.rebuild_paths();
        }
        Err(err) => effects.push(Effect::Error(err.to_string())),
    }
    effects
}

pub(super) fn valid_prepared_link(core: &Core, link: &PreparedLink) -> bool {
    valid_hash(&link.hash)
        && valid_hash(&link.preview_hash)
        && !link.preview.is_empty()
        && link.preview.len() <= PREVIEW_MAX_BYTES
        && blake3::hash(&link.preview).to_hex().as_str() == link.preview_hash
        && link.size <= core.media_limits.max_file_bytes
        && link.width.is_finite()
        && link.width > 0.0
        && link.height.is_finite()
        && link.height > 0.0
        && library::is_supported_image_mime(&link.mime)
        && link.path.is_absolute()
        && !link.path.as_os_str().as_encoded_bytes().contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{Memory, setup, successful};
    use crate::linked_images::{ItemStorage, LinkStatus, Storage, read_links, require_original, storage_of};
    use crate::{Event, library, linked_images};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    fn temp_dir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "miref-linked-import-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    fn make_gradient_png(w: u32, h: u32, alpha: u8) -> Vec<u8> {
        let mut img = image::RgbaImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, alpha]);
        }
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    fn make_exif_rotated_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([40, 120, 200]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode_image(&img)
            .unwrap();
        // Insert an APP1 EXIF segment with Orientation = 6 (Rotate 90 CW).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"Exif\0\0");
        tiff.extend_from_slice(b"MM\x00\x2a\x00\x00\x00\x08"); // TIFF big-endian header
        tiff.extend_from_slice(&1u16.to_be_bytes()); // 1 IFD entry
        tiff.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation tag
        tiff.extend_from_slice(&3u16.to_be_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_be_bytes()); // count = 1
        tiff.extend_from_slice(&6u16.to_be_bytes()); // value = 6 (Rotate90)
        tiff.extend_from_slice(&0u16.to_be_bytes()); // padding
        tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0
        let seg_len = (tiff.len() + 2) as u16;
        let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 4);
        out.extend_from_slice(&jpeg[..2]); // SOI
        out.extend_from_slice(&[0xff, 0xe1]); // APP1
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(&tiff);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn make_two_frame_gif(w: u16, h: u16) -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, RgbaImage};
        let mut buf = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut buf);
            enc.set_repeat(Repeat::Infinite).unwrap();
            let f1 = Frame::from_parts(
                RgbaImage::from_pixel(w as u32, h as u32, image::Rgba([255, 0, 0, 255])),
                0, 0, Delay::from_numer_denom_ms(100, 1),
            );
            let f2 = Frame::from_parts(
                RgbaImage::from_pixel(w as u32, h as u32, image::Rgba([0, 0, 255, 255])),
                0, 0, Delay::from_numer_denom_ms(100, 1),
            );
            enc.encode_frame(f1).unwrap();
            enc.encode_frame(f2).unwrap();
        }
        buf
    }

    fn png_chunks(bytes: &[u8]) -> Vec<[u8; 4]> {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let mut pos = 8;
        let mut out = Vec::new();
        while pos + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let ty: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
            out.push(ty);
            pos += 12 + len;
        }
        out
    }

    fn link_board() -> (Core, Memory, String) {
        let (mut core, store, _now) = setup();
        successful(library::create(&mut core, "Priv", ""));
        let board = core.board_id().unwrap().to_owned();
        let _ = core.settings.set(linked_images::SETTING_KEY, crate::settings::Value::Text("link".into()));
        (core, store, board)
    }

    fn has_blob(store: &Memory, board: &str, hash: &str) -> bool {
        store.read(&library::blob_path(Some(board), hash).unwrap()).is_some()
    }

    #[test]
    fn private_link_writes_no_h_blob_and_reopens_from_preview() {
        let dir = temp_dir();
        let bytes = make_gradient_png(900, 600, 255);
        let h = blake3::hash(&bytes).to_hex().to_string();
        let src = dir.join("hero.png");
        std::fs::write(&src, &bytes).unwrap();

        let (mut core, store, board) = link_board();
        let fx = start_import(
            &mut core,
            vec![ImportInput { index: 0, path: src.clone(), name: "hero.png".into() }],
            Some([100.0, 50.0]),
        )
        .expect("private board in Link mode starts job");
        let job = match fx.as_slice() {
            [Effect::ImportLinkedImages(job)] => job.clone(),
            other => panic!("expected ImportLinkedImages, got {other:?}"),
        };
        let done = prepare_links_job(&job, || false, || ()).unwrap();
        assert_eq!(done.links.len(), 1);
        assert!(done.failed.is_empty());
        let p = done.links[0].preview_hash.clone();
        assert_ne!(p, h);
        assert!(done.links[0].preview.len() <= PREVIEW_MAX_BYTES);
        let chunks = png_chunks(&done.links[0].preview);
        assert!(chunks.iter().all(|c| matches!(c, b"IHDR" | b"IDAT" | b"IEND")), "metadata-free PNG: {chunks:?}");

        let fx = on_imported(&mut core, done);
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        assert!(!has_blob(&store, &board, &h), "private Link must never write H blob");
        assert!(has_blob(&store, &board, &p), "preview P must be published");
        assert_eq!(source_path(&core, &h), Some(src.as_path()));
        successful(library::save(&mut core));

        let mut reopened = Core::new(Box::new(store.clone()), 7);
        successful(library::open(&mut reopened, &board));
        let items = reopened.board().unwrap().items();
        assert_eq!(items.len(), 1);
        let node = items[0].clone();
        assert_eq!(node.asset.as_deref(), Some(h.as_str()));
        let link = node.linked_image.as_ref().expect("linkedImage survives reopen");
        assert_eq!(link.preview, p);
        assert_eq!(reopened.library.assets[&h].name, "hero.png");
        assert_eq!((reopened.library.assets[&h].width, reopened.library.assets[&h].height), (900.0, 600.0));
        assert_eq!(reopened.library.assets[&p].mime, "image/png");
        assert_eq!(reopened.library.assets[&p].width, 512.0);
        assert!(reopened.library.assets[&p].name.is_empty());
        assert_eq!(require_original(&reopened, &board, &node).unwrap(), bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_drop_with_identical_names_keeps_distinct_bindings_and_paths() {
        let dir = temp_dir();
        let d1 = dir.join("one");
        let d2 = dir.join("two");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        let bytes = make_gradient_png(80, 60, 255);
        let p1 = d1.join("same.png");
        let p2 = d2.join("same.png");
        std::fs::write(&p1, &bytes).unwrap();
        std::fs::write(&p2, &bytes).unwrap();

        let (mut core, store, board) = link_board();
        let fx = start_import(
            &mut core,
            vec![
                ImportInput { index: 0, path: p1.clone(), name: "same.png".into() },
                ImportInput { index: 1, path: p2.clone(), name: "same.png".into() },
            ],
            None,
        )
        .unwrap();
        let [Effect::ImportLinkedImages(job)] = fx.as_slice() else { panic!("expected job") };
        let done = prepare_links_job(job, || false, || ()).unwrap();
        on_imported(&mut core, done);

        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 2);
        let b1 = items[0].linked_image.as_ref().unwrap().binding.clone();
        let b2 = items[1].linked_image.as_ref().unwrap().binding.clone();
        assert_ne!(b1, b2);
        let (file, _) = read_links(&store, &board);
        assert_eq!(file.links.len(), 2);
        let paths: std::collections::BTreeSet<PathBuf> =
            file.links.values().filter_map(|e| e.path.to_path()).collect();
        assert_eq!(paths, [p1, p2].into_iter().collect());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orientation_alpha_gif_and_no_enlargement_are_preserved() {
        let dir = temp_dir();
        let jpeg_path = dir.join("turned.jpg");
        std::fs::write(&jpeg_path, make_exif_rotated_jpeg(120, 60)).unwrap();
        let alpha_path = dir.join("alpha.png");
        std::fs::write(&alpha_path, make_gradient_png(600, 300, 90)).unwrap();
        let gif_path = dir.join("anim.gif");
        std::fs::write(&gif_path, make_two_frame_gif(32, 24)).unwrap();

        let rotated = prepare_one(
            &ImportInput { index: 0, path: jpeg_path, name: "turned.jpg".into() },
            library::MAX_MEDIA_FILE_BYTES,
            u64::MAX,
        )
        .unwrap();
        assert_eq!((rotated.width, rotated.height), (60.0, 120.0));
        let (_, pw, ph) = library::probe_media(&rotated.preview).unwrap();
        assert_eq!((pw, ph), (60.0, 120.0), "small image is not enlarged");
        assert!(!png_chunks(&rotated.preview).iter().any(|c| c == b"eXIf"));

        let alpha = prepare_one(
            &ImportInput { index: 1, path: alpha_path, name: "alpha.png".into() },
            library::MAX_MEDIA_FILE_BYTES,
            u64::MAX,
        )
        .unwrap();
        let alpha_decoded = image::load_from_memory(&alpha.preview).unwrap();
        assert!(alpha_decoded.color().has_alpha());
        assert_eq!((alpha_decoded.width(), alpha_decoded.height()), (512, 256));

        let gif = prepare_one(
            &ImportInput { index: 2, path: gif_path, name: "anim.gif".into() },
            library::MAX_MEDIA_FILE_BYTES,
            u64::MAX,
        )
        .unwrap();
        assert_eq!(gif.mime, "image/gif");
        assert_eq!((gif.width, gif.height), (32.0, 24.0));
        assert_eq!(library::media_kind(&gif.mime, gif.animated), Kind::Gif);
        let gif_preview = image::load_from_memory(&gif.preview).unwrap();
        assert_eq!(gif_preview.to_rgba8().get_pixel(0, 0).0, [255, 0, 0, 255], "first frame");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn limits_unsupported_and_cancel_skip_without_writing() {
        let dir = temp_dir();
        let ok_path = dir.join("ok.png");
        std::fs::write(&ok_path, make_png(16, 16, [10, 20, 30, 255])).unwrap();
        let bad_path = dir.join("broken.png");
        std::fs::write(&bad_path, b"not a real image").unwrap();
        let mp4_path = dir.join("clip.mp4");
        assert!(is_video_path(&mp4_path));
        assert!(!is_video_path(&ok_path));

        // Pixel limit rejects before full decode.
        let err = prepare_one(
            &ImportInput { index: 0, path: ok_path.clone(), name: "ok.png".into() },
            library::MAX_MEDIA_FILE_BYTES,
            100,
        )
        .unwrap_err();
        assert!(err.message.contains("in the board"));

        // Byte limit rejects before reading.
        let err = prepare_one(
            &ImportInput { index: 0, path: ok_path.clone(), name: "ok.png".into() },
            10,
            u64::MAX,
        )
        .unwrap_err();
        assert!(err.message.contains("too large"));

        // Corrupt image fails with Embed fallback message.
        let err = prepare_one(
            &ImportInput { index: 1, path: bad_path, name: "broken.png".into() },
            library::MAX_MEDIA_FILE_BYTES,
            u64::MAX,
        )
        .unwrap_err();
        assert!(err.message.contains("in the board"));

        // Cancelled job returns None.
        let job = ImportJob {
            job: 9,
            board_id: "b".into(),
            inputs: vec![ImportInput { index: 0, path: ok_path, name: "ok.png".into() }],
            max_file_bytes: library::MAX_MEDIA_FILE_BYTES,
            max_pixels: u64::MAX,
            at: None,
        };
        let cancel = AtomicBool::new(true);
        assert!(prepare_links_job(&job, || cancel.load(Ordering::Relaxed), || ()).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_switch_and_shared_board_never_link() {
        let dir = temp_dir();
        let src = dir.join("tab.png");
        let bytes = make_gradient_png(24, 24, 255);
        std::fs::write(&src, &bytes).unwrap();

        let (mut core, store, board_a) = link_board();
        let fx = start_import(
            &mut core,
            vec![ImportInput { index: 0, path: src.clone(), name: "tab.png".into() }],
            None,
        )
        .unwrap();
        let [Effect::ImportLinkedImages(job)] = fx.as_slice() else { panic!("expected job") };
        let done = prepare_links_job(job, || false, || ()).unwrap();

        // Switch to another board while the worker ran: result is dropped cleanly.
        successful(library::create(&mut core, "Other", ""));
        let board_b = core.board_id().unwrap().to_owned();
        assert_ne!(board_a, board_b);
        assert!(on_imported(&mut core, done.clone()).is_empty());
        assert!(core.board().unwrap().items().is_empty());
        assert_eq!(read_links(&store, &board_a).0.links.len(), 0);
        assert_eq!(read_links(&store, &board_b).0.links.len(), 0);

        // Shared board refuses start_import and on_imported.
        successful(library::open(&mut core, &board_a));
        core.store.write(&format!("access/{board_a}.json"), b"{}").unwrap();
        assert!(start_import(
            &mut core,
            vec![ImportInput { index: 0, path: src, name: "tab.png".into() }],
            None,
        )
        .is_none());
        let fx = on_imported(&mut core, done);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.board().unwrap().items().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn embed_setting_is_default_and_never_links() {
        let (mut core, store, board) = setup_default_board();
        let fx = core.dispatch(
            Event::File {
                purpose: "add-media".into(),
                name: "embed.png".into(),
                bytes: make_png(12, 12, [1, 2, 3, 255]),
            },
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let node = core.board().unwrap().items()[0].clone();
        assert!(node.linked_image.is_none());
        assert_eq!(storage_of(&core, &node), ItemStorage::Embedded);
        assert_eq!(read_links(&store, &board).0.links.len(), 0);
        assert!(start_import(&mut core, Vec::new(), None).is_none());
        assert_eq!(linked_images::storage_for_import(&core), Storage::Embed);
    }

    fn setup_default_board() -> (Core, Memory, String) {
        let (mut core, store, _now) = setup();
        successful(library::create(&mut core, "Def", ""));
        let board = core.board_id().unwrap().to_owned();
        (core, store, board)
    }

    #[test]
    fn scan_linked_folder_distinguishes_exact_changed_and_missing() {
        let dir = temp_dir();
        let ok_bytes = make_png(10, 10, [10, 20, 30, 255]);
        let other_bytes = make_png(10, 10, [90, 80, 70, 255]);
        let ok_hash = blake3::hash(&ok_bytes).to_hex().to_string();
        std::fs::write(dir.join("exact.png"), &ok_bytes).unwrap();
        std::fs::write(dir.join("changed.png"), &other_bytes).unwrap();

        let job = RelinkScanJob {
            job: 1,
            board_id: "b".into(),
            folder: dir.clone(),
            wanted: vec![
                linked_images::WantedLink {
                    binding: "0123456789abcdef-0".into(),
                    item: "i0".into(),
                    asset: ok_hash.clone(),
                    name: "exact.png".into(),
                    size: ok_bytes.len() as u64,
                },
                linked_images::WantedLink {
                    binding: "0123456789abcdef-1".into(),
                    item: "i1".into(),
                    asset: ok_hash,
                    name: "changed.png".into(),
                    size: ok_bytes.len() as u64,
                },
                linked_images::WantedLink {
                    binding: "0123456789abcdef-2".into(),
                    item: "i2".into(),
                    asset: "a".repeat(64),
                    name: "gone.png".into(),
                    size: 10,
                },
            ],
            max_file_bytes: library::MAX_MEDIA_FILE_BYTES,
        };
        let done = scan_linked_folder(&job, || false).unwrap();
        assert_eq!(done.verified.len(), 1);
        assert_eq!(done.verified[0].binding, "0123456789abcdef-0");
        assert_eq!(done.changed.len(), 1);
        assert_eq!(done.changed[0].binding, "0123456789abcdef-1");
        assert_eq!(done.not_found, vec!["0123456789abcdef-2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_originals_checks_hash_for_sources_and_blobs() {
        let dir = temp_dir();
        let bytes = make_png(8, 8, [5, 6, 7, 255]);
        let h = blake3::hash(&bytes).to_hex().to_string();
        let src = dir.join("s.png");
        std::fs::write(&src, &bytes).unwrap();
        let store = Memory::default();
        store.write(&library::blob_path(Some("b1"), &h).unwrap(), &bytes).unwrap();

        let job = OriginalsJob {
            job: 3,
            board_id: "b1".into(),
            purpose: linked_images::OriginalsPurpose::Keeper,
            items: vec![
                linked_images::OriginalSource {
                    item: "i1".into(),
                    asset: h.clone(),
                    name: "s.png".into(),
                    path: Some(src.clone()),
                },
                linked_images::OriginalSource {
                    item: "i2".into(),
                    asset: h.clone(),
                    name: "blob.png".into(),
                    path: None,
                },
                linked_images::OriginalSource {
                    item: "i3".into(),
                    asset: "b".repeat(64),
                    name: "wrong.png".into(),
                    path: Some(src),
                },
            ],
            max_file_bytes: library::MAX_MEDIA_FILE_BYTES,
        };
        let done = read_originals(&job, &store, || false).unwrap();
        assert_eq!(done.read.len(), 2);
        assert_eq!(done.failed.len(), 1);
        assert_eq!(done.failed[0].name, "wrong.png");
        assert_eq!(LinkStatus::Ok, LinkStatus::Ok);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
