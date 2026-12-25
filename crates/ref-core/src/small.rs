//! Small copies of a shared board's pictures.
//!
//! The board carries, beside its items, a blur of a few bytes per picture and the id of a copy at most [`SIDE`]
//! pixels long. Whoever opens the board sees the blur at once, then every small copy, then the originals. A small
//! copy only ever stands in on the canvas: exports, copies and edits read the original.

use crate::{Core, Effect, access, library, linked_images::carry, sync};
#[cfg(not(target_arch = "wasm32"))]
use image::RgbaImage;
use ref_editor::{Kind, SmallPicture};
use ref_pur::look;
use std::collections::BTreeSet;

/// Larger pictures keep their original only: decoding one takes a lot of memory.
pub const MAX_PIXELS: u64 = 64_000_000;
/// Longest side of a small copy.
pub const SIDE: u32 = 512;
/// A lighter original is as quick to load as a copy of it: it gets a blur only.
pub const WORTH_BYTES: usize = 96 * 1024;
/// The copy must weigh at most this fraction of the original.
pub const WORTH_FACTOR: usize = 3;
/// Pictures per job, so that others see the first ones while the rest is made.
const BATCH: usize = 16;
const GIVE_UP_MS: u64 = 120_000;

/// Pictures of `board` that need a small copy; answer with [`crate::Event::SmallMade`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub board: String,
    pub assets: Vec<String>,
}

/// One made copy: its file is already in the board's store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub asset: String,
    /// `thumbhash` bytes in base64.
    pub look: String,
    pub file: Option<String>,
}

#[derive(Default)]
pub(crate) struct State {
    board: String,
    /// Asked once per opened board, also when it failed.
    asked: BTreeSet<String>,
    /// When the running job was asked for; one that never answers is given up.
    busy: Option<u64>,
}

/// Blur of an original and, when it is heavy enough to be worth a file, its small pixels.
#[cfg(not(target_arch = "wasm32"))]
fn shrink(bytes: &[u8]) -> Option<(String, Option<RgbaImage>)> {
    let probe = ref_pur::probe::probe(bytes)?;
    if u64::from(probe.width) * u64::from(probe.height) > MAX_PIXELS { return None; }
    let fit = |img: image::DynamicImage, side: u32| {
        if img.width().max(img.height()) > side { img.thumbnail(side, side) } else { img }
    };
    let small = fit(ref_pur::probe::decode_upright(bytes).ok()?, SIDE);
    let tiny = fit(small.clone(), look::SOURCE_SIDE).into_rgba8();
    let look = look::encode(tiny.width(), tiny.height(), tiny.as_raw())?;
    Some((look, (bytes.len() >= WORTH_BYTES).then(|| small.into_rgba8())))
}

/// [`shrink`] with the file encoded, where that saves enough. A browser decodes, shrinks and
/// encodes with its own code (`web/src/canvas/small-copy.ts`): its core has no room for this.
#[cfg(not(target_arch = "wasm32"))]
pub fn make(bytes: &[u8]) -> Option<(String, Option<Vec<u8>>)> {
    use image::ImageEncoder as _;
    let (look, small) = shrink(bytes)?;
    let Some(small) = small else { return Some((look, None)) };
    let mut file = Vec::new();
    if small.pixels().all(|p| p.0[3] == 255) {
        let rgb = image::RgbImage::from_fn(small.width(), small.height(), |x, y| {
            let [r, g, b, _] = small.get_pixel(x, y).0;
            image::Rgb([r, g, b])
        });
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 75).encode_image(&rgb).ok()?;
    } else {
        image::codecs::png::PngEncoder::new(&mut file)
            .write_image(small.as_raw(), small.width(), small.height(), image::ExtendedColorType::Rgba8).ok()?;
    }
    Some((look, (file.len() * WORTH_FACTOR <= bytes.len()).then_some(file)))
}

/// [`make`] for a stored original, with the file put in the same board's store. `None` when it cannot be read.
#[cfg(not(target_arch = "wasm32"))]
pub fn make_stored(store: &dyn crate::Store, board: &str, asset: &str) -> Option<Made> {
    let bytes = store.read(&library::blob_path(Some(board), asset)?)
        .or_else(|| store.read(&library::legacy_blob_path(asset)?))?;
    let (look, copy) = make(&bytes)?;
    let file = copy.and_then(|copy| {
        let hash = blake3::hash(&copy).to_hex().to_string();
        store.publish_blob(&library::blob_path(Some(board), &hash)?, &copy).ok()?;
        Some(hash)
    });
    Some(Made { asset: asset.to_owned(), look, file })
}

/// The blur of a picture a browser shrank to at most 100 px.
pub fn look_of(width: u32, height: u32, rgba: &[u8]) -> Option<String> { look::encode(width, height, rgba) }

/// What the open board says about the small copy of `asset`.
pub fn of<'a>(core: &'a Core, asset: &str) -> Option<SmallPicture<'a>> {
    Some(SmallPicture::parse(core.board.as_ref()?.small().get(asset)?))
}

/// The blur of `asset` as width, height and RGBA pixels.
pub fn blur(core: &Core, asset: &str) -> Option<(u32, u32, Vec<u8>)> { look::decode(of(core, asset)?.look) }

/// The small copy of `asset` when it is on this device.
pub fn here<'a>(core: &'a Core, asset: &str) -> Option<&'a str> {
    let file = of(core, asset)?.file?;
    library::has_blob(core, core.board_id.as_deref(), file).then_some(file)
}

/// Small copies of the pictures the open board shows, in board order.
pub(crate) fn shown(core: &Core) -> Vec<(&str, &str)> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    board.items().into_iter()
        .filter_map(|item| {
            let asset = item.asset.as_deref()?;
            Some((asset, board.small_file(asset)?))
        })
        .collect()
}

/// The next pictures this device should make small copies of: it may edit the shared board and has the original.
pub(crate) fn plan(core: &mut Core, id: &str) -> Vec<Effect> {
    if core.board_id.as_deref() != Some(id) || !core.sync.sessions.contains_key(id) || sync::read_only(core)
        || core.access.pending.contains_key(id) || !access::can_write(core, id, &core.device.node_id())
    {
        return Vec::new();
    }
    if core.small.board != id { core.small = State { board: id.to_owned(), ..State::default() }; }
    let now = core.device.now_ms();
    if core.small.busy.is_some_and(|since| now.saturating_sub(since) < GIVE_UP_MS) { return Vec::new(); }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut assets: Vec<String> = Vec::new();
    for item in board.items() {
        if assets.len() == BATCH { break; }
        if !matches!(item.kind, Kind::Image | Kind::Gif) || carry::active_link(item).is_some() { continue; }
        let Some(asset) = item.asset.as_deref().filter(|hash| ref_editor::valid_hash(hash)) else { continue };
        if board.small().contains_key(asset) || core.small.asked.contains(asset) || assets.iter().any(|a| a == asset)
            || !library::has_blob(core, Some(id), asset)
        {
            continue;
        }
        assets.push(asset.to_owned());
    }
    if assets.is_empty() { return Vec::new(); }
    core.small.asked.extend(assets.iter().cloned());
    core.small.busy = Some(now);
    vec![Effect::MakeSmall(Job { board: id.to_owned(), assets })]
}

/// Write finished copies into the board and offer their files to the others. They are not pending uploads: whoever
/// has the original needs none, so nobody might ever fetch them, and nothing is lost with them.
pub(crate) fn on_made(core: &mut Core, board: &str, made: Vec<Made>) -> Vec<Effect> {
    if core.small.board != board { return Vec::new(); }
    core.small.busy = None;
    if core.board_id.as_deref() != Some(board) || sync::read_only(core) {
        // Asked again when the board is next open.
        core.small = State::default();
        return Vec::new();
    }
    let entries: Vec<(String, String)> = made.into_iter()
        .filter(|made| of(core, &made.asset).is_none())
        .map(|made| {
            let file = made.file.filter(|file| library::has_blob(core, Some(board), file));
            (made.asset, file.map_or_else(|| made.look.clone(), |file| [made.look.as_str(), &file].join(" ")))
        })
        .collect();
    let mut effects = Vec::new();
    if !entries.is_empty() {
        let rev = access::record(core, board).map_or(0, |record| record.body.rev);
        let Some(doc) = core.board.as_mut() else { return effects };
        match crate::op_sign::with_device_signing(&mut core.device, rev, || doc.set_small(&entries)) {
            Ok(()) => {
                core.library.dirty = true;
                effects.extend(sync::blobs(core, board));
            }
            Err(error) => eprintln!("small copies were not saved: {error}"),
        }
    }
    effects.extend(plan(core, board));
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, access::{Role, tests::{core, shared}}, doc::Board, net, sync::Session};

    fn hash(c: char) -> String { c.to_string().repeat(64) }

    fn picture(id: &str, c: char, x: f64) -> ref_editor::Node {
        let mut item = library::item(id, Kind::Image, x, 0.);
        item.asset = Some(hash(c));
        item
    }

    /// Noise, so that the encoded file is heavy.
    fn noisy(side: u32, alpha: u8) -> Vec<u8> {
        let mut seed = 7u32;
        let img = image::RgbaImage::from_fn(side, side, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, _] = seed.to_be_bytes();
            image::Rgba([r, g, b, alpha])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn open(core: &mut Core, items: Vec<ref_editor::Node>) {
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("Shared", items, 1).unwrap());
        core.sync.sessions.insert("board-1".into(), Session::default());
        core.viewport = [0., 0., 800., 600.];
    }

    fn put(core: &Core, hash: &str) {
        core.store.write(&library::blob_path(Some("board-1"), hash).unwrap(), b"file").unwrap();
    }

    fn jobs(effects: &[Effect]) -> Vec<Vec<String>> {
        effects.iter().filter_map(|e| if let Effect::MakeSmall(job) = e { Some(job.assets.clone()) } else { None }).collect()
    }

    fn note(core: &mut Core, asset: char, file: Option<char>) {
        let small = [make(&noisy(8, 255)).unwrap().0, file.map(hash).unwrap_or_default()].join(" ");
        core.board.as_mut().unwrap().set_small(&[(hash(asset), small)]).unwrap();
    }

    #[test]
    fn a_heavy_picture_gets_a_light_copy_and_a_light_one_only_a_blur() {
        let heavy = noisy(1200, 255);
        let (look, file) = make(&heavy).unwrap();
        let file = file.expect("worth a copy");
        assert!(file.len() * WORTH_FACTOR <= heavy.len());
        assert_eq!(image::guess_format(&file).unwrap(), image::ImageFormat::Jpeg);
        let copy = image::load_from_memory(&file).unwrap();
        assert_eq!((copy.width(), copy.height()), (SIDE, SIDE));
        let (w, h, rgba) = look::decode(&look).unwrap();
        assert!(w <= 32 && h <= 32 && look.len() < 60 && rgba.len() == (w * h * 4) as usize);
        let clear = make(&noisy(1200, 120)).unwrap().1.expect("worth a copy");
        assert!(image::load_from_memory(&clear).unwrap().to_rgba8().pixels().all(|p| p.0[3] == 120), "see-through stays so");
        assert_eq!(make(&noisy(64, 255)).unwrap().1, None);
        assert_eq!(make(b"not a picture"), None);
        for text in ["", "!!", "AAAA", &"A".repeat(400)] { assert_eq!(look::decode(text), None, "{text}"); }
    }

    #[test]
    fn an_editor_makes_missing_copies_once_and_a_viewer_never() {
        let mut owner = core(7);
        let peer = core(8).device.node_id();
        shared(&mut owner, &peer, Role::Viewer);
        open(&mut owner, vec![picture("a", 'a', 0.), picture("a2", 'a', 50.), picture("b", 'b', 100.), picture("c", 'c', 200.)]);
        put(&owner, &hash('a'));
        put(&owner, &hash('b'));
        let effects = sync::blobs(&mut owner, "board-1");
        assert_eq!(jobs(&effects), [[hash('a'), hash('b')]], "c is not here");
        assert_eq!(jobs(&sync::blobs(&mut owner, "board-1")), Vec::<Vec<String>>::new(), "asked already");
        put(&owner, &hash('5'));
        let undo = owner.board.as_ref().unwrap().can_undo();
        let look = make(&noisy(8, 255)).unwrap().0;
        let made = vec![Made { asset: hash('a'), look, file: Some(hash('5')) }];
        let effects = owner.dispatch(Event::SmallMade { board: "board-1".into(), made }, &Default::default());
        assert_eq!(here(&owner, &hash('a')), Some(hash('5').as_str()));
        assert!(effects.iter().any(|e| matches!(e, Effect::Net(net::Out::HaveBlobs { hashes, .. }) if hashes.contains(&hash('5')))));
        assert!(sync::pending_uploads(&owner).is_empty(), "nobody is told to wait for it");
        assert_eq!(owner.board.as_ref().unwrap().can_undo(), undo);
        assert_eq!(owner.items_showing(&hash('5')), ["a", "a2"]);
        // Saved with the board, and read by the next one who opens it.
        let copy = Board::from_snapshot(&owner.board.as_ref().unwrap().snapshot().unwrap(), 2).unwrap();
        assert_eq!(copy.small_file(&hash('a')), Some(hash('5').as_str()));

        let mut viewer = core(8);
        let owner_node = core(7).device.node_id();
        let mut record = shared(&mut core(7), &peer, Role::Viewer);
        record.body.owner_node = owner_node;
        viewer.access.records.insert("board-1".into(), record);
        open(&mut viewer, vec![picture("a", 'a', 0.)]);
        put(&viewer, &hash('a'));
        assert!(jobs(&sync::blobs(&mut viewer, "board-1")).is_empty());
    }

    #[test]
    fn copies_that_come_after_the_board_was_left_are_asked_for_again() {
        let mut owner = core(7);
        let peer = core(8).device.node_id();
        shared(&mut owner, &peer, Role::Editor);
        open(&mut owner, vec![picture("a", 'a', 0.)]);
        put(&owner, &hash('a'));
        assert_eq!(jobs(&sync::blobs(&mut owner, "board-1")).len(), 1);
        owner.board_id = Some("board-2".into());
        assert!(on_made(&mut owner, "board-1", Vec::new()).is_empty());
        owner.board_id = Some("board-1".into());
        assert_eq!(jobs(&sync::blobs(&mut owner, "board-1")).len(), 1);
    }

    #[test]
    fn an_arrived_copy_is_offered_on_and_never_counted_as_a_picture() {
        let mut guest = core(8);
        open(&mut guest, vec![picture("a", 'a', 0.), picture("b", 'b', 0.)]);
        note(&mut guest, 'a', Some('1'));
        sync::blobs(&mut guest, "board-1");
        put(&guest, &hash('1'));
        let effects = guest.dispatch(Event::Net(net::In::BlobReady { board: "board-1".into(), hash: hash('1') }), &Default::default());
        assert!(effects.iter().any(|e| matches!(e, Effect::Net(net::Out::HaveBlobs { hashes, .. }) if *hashes == [hash('1')])));
        assert!(effects.contains(&Effect::BoardChanged));
        let session = &guest.sync.sessions["board-1"];
        assert_eq!(session.want, [hash('a'), hash('b')].into());
        assert_eq!(crate::panels::share::receiving(&guest, session), Some((0, 2)));
    }

    #[test]
    fn small_copies_of_the_whole_board_come_before_the_originals_on_screen() {
        let mut guest = core(8);
        open(&mut guest, vec![picture("far", 'a', 90_000.), picture("near", 'b', 0.), picture("plain", 'c', 10.), picture("here", 'd', 20.)]);
        for (asset, file) in [('a', '1'), ('b', '2'), ('d', '4')] { note(&mut guest, asset, Some(file)); }
        put(&guest, &hash('d'));
        let effects = sync::blobs(&mut guest, "board-1");
        let order = effects.iter().rev().find_map(|e| match e {
            Effect::Net(net::Out::PrioritizeBlobs { hashes, .. }) => Some(hashes.clone()),
            _ => None,
        }).unwrap();
        assert_eq!(order, [hash('2'), hash('1'), hash('b'), hash('c')]);
        let want = &guest.sync.sessions["board-1"].want;
        assert!(!want.contains(&hash('4')), "its original is here");
    }

    #[test]
    fn a_blur_that_arrives_draws_its_picture_again() {
        let mut owner = Board::from_items("Shared", vec![picture("a", 'a', 0.), picture("b", 'b', 0.)], 1).unwrap();
        let mut guest = Board::from_snapshot(&owner.snapshot().unwrap(), 2).unwrap();
        owner.set_small(&[(hash('a'), "AAAAAAAA".into())]).unwrap();
        let change = guest.import(&owner.snapshot().unwrap()).unwrap();
        assert_eq!(change.changed, ["a"]);
        assert_eq!(guest.small(), owner.small());
        assert!(guest.import(&owner.snapshot().unwrap()).unwrap().changed.is_empty());
    }
}
