// clipboard + per-image export: rich copy request, edited image PNGs, save original, export each.
use ref_core::action::Action;
use ref_core::ui::{Panel, Value};
use ref_core::{Capabilities, Core, Effect, Event, Store, fixtures, library};
use ref_editor::{CropShape, ImageAdjust, Kind};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Default)]
struct Mem(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for Mem {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.into());
        Ok(())
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        let prefix = format!("{name}/");
        self.0.borrow_mut().retain(|k, _| k != name && !k.starts_with(&prefix));
        Ok(())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        let mut names = std::collections::BTreeSet::new();
        for key in self.0.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix)
                && let Some(head) = rest.split('/').next().filter(|h| !h.is_empty())
            {
                names.insert(head.to_owned());
            }
        }
        names.into_iter().collect()
    }
}

fn core() -> Core {
    let mut core = Core::new(Box::new(Mem::default()), 7);
    core.set_capabilities(Capabilities::all());
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    library::create(&mut core, "Clip", "");
    core
}

fn solid_png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba(color));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn half_png() -> Vec<u8> {
    let img = image::RgbaImage::from_fn(4, 4, |x, _| {
        if x < 2 { image::Rgba([220, 40, 40, 255]) } else { image::Rgba([40, 40, 220, 255]) }
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Add a media file and return the selected item id.
fn add(core: &mut Core, name: &str, bytes: Vec<u8>) -> String {
    core.dispatch(Event::File { purpose: "add-media".into(), name: name.into(), bytes }, &Default::default());
    core.selection()[0].clone()
}

fn item(core: &Core, id: &str) -> ref_editor::Node {
    core.board().unwrap().get(id).unwrap().clone()
}

fn put(core: &mut Core, node: ref_editor::Node) {
    fixtures::put_item(core, node);
}

fn select(core: &mut Core, ids: &[String]) {
    fixtures::select_ids(core, ids);
}

fn png_of(effects: Vec<Effect>) -> image::RgbaImage {
    let bytes = effects.into_iter().find_map(|e| match e {
        Effect::SaveFile { bytes, .. } => Some(bytes),
        Effect::CopyImage { bytes, .. } => Some(bytes),
        _ => None,
    }).expect("png effect");
    image::load_from_memory(&bytes).expect("decode png").into_rgba8()
}

fn action(core: &mut Core, action: Action) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(action), &state)
}

#[test]
fn copy_writes_the_items_payload_and_a_png_render_with_the_export_rect() {
    let mut core = core();
    let a = add(&mut core, "shot.png", solid_png(40, 30, [10, 20, 30, 255]));
    let b = add(&mut core, "other.png", solid_png(20, 30, [30, 20, 10, 255]));
    select(&mut core, &[a, b]);
    let export_png = action(&mut core, Action::ExportPng).into_iter().find_map(|e| match e {
        Effect::RenderPng { rect, scale, items, .. } => Some((rect, scale, items)),
        _ => None,
    }).expect("export render");

    let effects = action(&mut core, Action::Copy);
    let (text, render) = effects.into_iter().find_map(|e| match e {
        Effect::CopyRich { text, render } => Some((text, render)),
        _ => None,
    }).expect("rich copy");
    assert!(text.starts_with("miref-items:v2:"), "{text}");
    let render = render.expect("selection render request");
    assert_eq!((render.rect, render.scale), (export_png.0, export_png.1), "same rect and 2x cap as export");
    assert_eq!(render.items, export_png.2);
    assert!(render.scale <= 2.0);
}

/// A JPEG stored 16 x 8 with EXIF orientation 6 (upright 8 x 16): stored left half red, right half blue.
fn exif6_jpeg() -> Vec<u8> {
    let img = image::RgbImage::from_fn(16, 8, |x, _| if x < 8 { image::Rgb([230, 20, 20]) } else { image::Rgb([20, 20, 230]) });
    let mut jpeg = std::io::Cursor::new(Vec::new());
    img.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
    let jpeg = jpeg.into_inner();
    // APP1 "Exif" with a big-endian TIFF IFD holding one Orientation (0x0112) = 6 entry.
    let tiff: [u8; 26] = [b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0];
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    [&jpeg[..2], &app1[..], &jpeg[2..]].concat()
}

#[test]
fn cmd_c_of_one_image_puts_its_original_or_edit_and_the_payload_in_one_item() {
    let mut core = core();
    let source = exif6_jpeg();
    let id = add(&mut core, "portrait.jpg", source.clone());
    select(&mut core, std::slice::from_ref(&id));

    // Unedited: the exact JPEG under its MIME, with the items payload in the same clipboard item.
    let [Effect::CopyImage { bytes, mime, text }] = &action(&mut core, Action::Copy)[..] else { panic!("expected CopyImage") };
    assert_eq!((bytes, mime.as_str()), (&source, "image/jpeg"));
    assert!(text.starts_with("miref-items:v2:"), "{text}");

    // Edited: the top half of the UPRIGHT image (the stored left half, red) at source resolution.
    let mut node = item(&core, &id);
    node.crop = Some([0.0, 0.0, 1.0, 0.5]);
    put(&mut core, node);
    let [Effect::CopyImage { bytes, mime, text }] = &action(&mut core, Action::Copy)[..] else { panic!("expected CopyImage") };
    assert_eq!(mime, "image/png");
    assert!(text.starts_with("miref-items:v2:"));
    let png = image::load_from_memory(bytes).unwrap().into_rgba8();
    assert_eq!(png.dimensions(), (8, 8), "upright 8 x 16 cropped to its top half");
    let [r, _, b, _] = png.get_pixel(4, 4).0;
    assert!(r > 150 && b < 100, "top of the upright image is the red half: {:?}", png.get_pixel(4, 4).0);
}

#[test]
fn copy_as_image_is_png_only_and_works_for_a_group() {
    let mut core = core();
    let a = add(&mut core, "a.png", solid_png(20, 20, [200, 10, 10, 255]));
    let b = add(&mut core, "b.png", solid_png(20, 20, [10, 10, 200, 255]));
    select(&mut core, &[a.clone(), b.clone()]);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Group), &state);

    let effects = action(&mut core, Action::CopyAsImage);
    let (text, render) = effects.into_iter().find_map(|e| match e {
        Effect::CopyRich { text, render } => Some((text, render)),
        _ => None,
    }).expect("image copy");
    assert!(text.is_empty(), "image-only copy carries no item payload");
    let render = render.expect("render request");
    assert!(render.items.contains(&a) && render.items.contains(&b), "{:?}", render.items);
}

#[test]
fn save_image_applies_crop_flip_mask_and_adjust() {
    let mut core = core();
    let id = add(&mut core, "half.png", half_png());
    let mut node = item(&core, &id);
    node.crop = Some([0.0, 0.0, 0.5, 1.0]);
    put(&mut core, node);
    // The left half is red; cropping to it must produce a 2 px wide red PNG.
    let cropped = png_of(action(&mut core, Action::SaveImageAs));
    assert_eq!(cropped.dimensions(), (2, 4));
    assert_eq!(cropped.get_pixel(0, 0).0[0..3], [220, 40, 40]);

    // Flipping the right-half crop maps the blue half to the left edge.
    let mut node = item(&core, &id);
    node.crop = Some([0.5, 0.0, 0.5, 1.0]);
    node.flip_x = true;
    put(&mut core, node);
    let flipped = png_of(action(&mut core, Action::CopyImage));
    assert_eq!(flipped.get_pixel(0, 0).0[0..3], [40, 40, 220]);

    // An ellipse mask leaves the corners transparent; adjustment brightens the middle.
    let mut node = item(&core, &id);
    node.crop = None;
    node.flip_x = false;
    node.crop_shape = CropShape::Ellipse;
    node.adjust = Some(ImageAdjust::default());
    put(&mut core, node);
    let masked = png_of(action(&mut core, Action::SaveImageAs));
    assert_eq!(masked.get_pixel(0, 0).0[3], 0, "outside the ellipse is transparent");
    assert_eq!(masked.get_pixel(2, 2).0[3], 255, "inside the ellipse stays opaque");
    let plain_middle = masked.get_pixel(2, 2).0;

    let mut node = item(&core, &id);
    node.adjust = Some(ImageAdjust { exposure: 0.5, ..Default::default() });
    put(&mut core, node);
    let bright = png_of(action(&mut core, Action::SaveImageAs));
    assert!(u16::from(bright.get_pixel(2, 2).0[1]) > u16::from(plain_middle[1]), "+exposure brightens");
}

#[test]
fn save_original_returns_the_untouched_source_file() {
    let mut core = core();
    let source = half_png();
    let id = add(&mut core, "half.png", source.clone());
    let mut node = item(&core, &id);
    node.crop = Some([0.25, 0.25, 0.5, 0.5]);
    node.adjust = Some(ImageAdjust { exposure: 0.5, ..Default::default() });
    put(&mut core, node);

    let effects = action(&mut core, Action::SaveOriginal);
    let (name, bytes) = effects.into_iter().find_map(|e| match e {
        Effect::SaveFile { name, bytes } => Some((name, bytes)),
        _ => None,
    }).expect("save original");
    assert_eq!(name, "half.png");
    assert_eq!(bytes, source, "original bytes are copied verbatim");
    assert!(action(&mut core, Action::SaveImageAs).into_iter().any(|e| matches!(e, Effect::SaveFile { .. })));
}

#[test]
fn export_each_image_picks_a_folder_then_writes_deduped_edited_pngs() {
    let mut core = core();
    // Two different images with the same original file name.
    let a = add(&mut core, "Shot.png", solid_png(12, 8, [200, 0, 0, 255]));
    let b = add(&mut core, "Shot.png", solid_png(12, 8, [0, 0, 200, 255]));
    let jpeg = exif6_jpeg();
    let c = add(&mut core, "Shot.jpg", jpeg.clone());
    select(&mut core, &[a.clone(), b.clone(), c]);
    let mut node = item(&core, &b);
    node.crop = Some([0.0, 0.0, 0.5, 1.0]);
    put(&mut core, node);

    let pick = action(&mut core, Action::ExportEachImage);
    assert_eq!(pick, vec![Effect::PickFolder { purpose: "export-images".into() }]);

    let effects = core.dispatch(
        Event::Folder { purpose: "export-images".into(), path: "/tmp/out".into() },
        &Default::default(),
    );
    let (folder, files) = effects.iter().find_map(|e| match e {
        Effect::SaveFiles { folder, files } => Some((folder.clone(), files.clone())),
        _ => None,
    }).expect("save files");
    assert_eq!(folder, "/tmp/out");
    // Names deduplicate with the extension actually written; the unedited JPEG keeps its bytes.
    assert_eq!(files.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Shot.png", "Shot (2).png", "Shot.jpg"]);
    let cropped = image::load_from_memory(&files[1].1).unwrap().into_rgba8();
    assert_eq!(cropped.width(), 6, "crop applied before writing");
    assert_eq!(files[2].1, jpeg);
    assert!(effects.iter().any(|e| matches!(e, Effect::Notice(msg) if msg == "Exported 3 images")), "{effects:?}");

    // One image is not enough: the action is disabled and never opens a picker.
    select(&mut core, &[a.clone()]);
    let state = core.ui_state(false, false);
    assert!(!ref_core::action::enabled(Action::ExportEachImage, &state));
    assert!(action(&mut core, Action::ExportEachImage).is_empty());
}

fn menu_ids(core: &mut Core, id: &str) -> Vec<String> {
    let node = item(core, id);
    let r = core.camera().rect_to_screen([node.x, node.y, node.width, node.height]);
    let at = format!("ctx:open:{:.0},{:.0}", r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::ContextMenu, at, Value::Click), &state);
    let menu = core.panel(Panel::ContextMenu).expect("context menu");
    menu.children.iter().map(|node| node.id.clone()).collect()
}

#[test]
fn shell_without_a_folder_picker_gets_the_images_as_downloads() {
    let mut core = core();
    core.set_capabilities(Capabilities { folder_picker: false, ..Capabilities::all() });
    let a = add(&mut core, "One.png", solid_png(10, 10, [1, 2, 3, 255]));
    let b = add(&mut core, "Two.png", solid_png(10, 10, [4, 5, 6, 255]));
    select(&mut core, &[a, b]);
    let fx = action(&mut core, Action::ExportEachImage);
    let (folder, files) = fx.iter().find_map(|e| match e {
        Effect::SaveFiles { folder, files } => Some((folder.clone(), files.clone())),
        _ => None,
    }).expect("no folder picker: files go straight to the shell download sink");
    assert!(folder.is_empty());
    assert_eq!(files.len(), 2);
    assert!(fx.iter().any(|e| matches!(e, Effect::Notice(msg) if msg == "Exported 2 images")));

    // Browsers keep image saving/copying with only `image_export`, while board and vector export stay off.
    core.set_capabilities(Capabilities { export: false, ..Capabilities::all() });
    let first = core.selection()[0].clone();
    select(&mut core, &[first]);
    assert!(ref_core::action::enabled_for(Action::SaveImageAs, &core.ui_state(false, false), core.capabilities()));
    assert!(!ref_core::action::enabled_for(Action::ExportPng, &core.ui_state(false, false), core.capabilities()));
    assert!(action(&mut core, Action::SaveImageAs).iter().any(|e| matches!(e, Effect::SaveFile { .. })));
}

#[test]
fn context_menu_offers_image_copy_save_and_export_each() {
    let mut core = core();
    let a = add(&mut core, "a.png", solid_png(30, 20, [20, 30, 40, 255]));
    let b = add(&mut core, "b.png", solid_png(30, 20, [40, 30, 20, 255]));
    // Fit the demo camera over the images so hit-testing opens the item menu.
    core.dispatch(Event::Run(Action::FitAll), &Default::default());

    select(&mut core, &[a.clone()]);
    let single = menu_ids(&mut core, &a);
    for row in ["ctx:save-image", "ctx:save-original", "ctx:copy-image", "ctx:copy-as-image"] {
        assert!(single.contains(&row.to_owned()), "single image menu has {row}: {single:?}");
    }
    assert!(!single.contains(&"ctx:export-each".to_owned()));

    select(&mut core, &[a.clone(), b.clone()]);
    let multi = menu_ids(&mut core, &a);
    assert!(multi.contains(&"ctx:export-each".to_owned()), "{multi:?}");
    assert!(!multi.contains(&"ctx:save-image".to_owned()));
    assert!(multi.contains(&"ctx:copy-as-image".to_owned()));

    // Any selection: a text item can be copied as an image too.
    let mut text = fixtures::item("t1", Kind::Note, 40., 40.);
    text.text = "note".into();
    put(&mut core, text);
    select(&mut core, &["t1".to_owned()]);
    let note = menu_ids(&mut core, "t1");
    assert!(note.contains(&"ctx:copy-as-image".to_owned()), "{note:?}");
    assert!(!note.contains(&"ctx:save-image".to_owned()));

    // The render request produced for a plain shape is a valid recoverable PNG.
    let rendered = action(&mut core, Action::CopyAsImage).into_iter().find_map(|e| match e {
        Effect::CopyRich { render, .. } => render,
        _ => None,
    }).expect("selection render");
    assert!(ref_core::export::render_request_png(&core, &rendered).is_some());
}
