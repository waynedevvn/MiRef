// Wave C QA (markup-c-qa): an adjusted, ellipse-cropped image through the real panel path, then SVG export, the CPU
// thumbnail and a `.mir` save/reload. Files go to $QA_OUT (default target/qa-adjust) for a human to look at.
use ref_core::action::Action;
use ref_core::gesture::{Button, Pointer};
use ref_core::ui::{Panel, Value};
use ref_core::{Capabilities, Core, Effect, Event, Store, export, library};
use ref_editor::{CropShape, Kind};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Default)]
struct Mem(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for Mem {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> { self.0.borrow_mut().insert(name.into(), bytes.into()); Ok(()) }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        let prefix = format!("{name}/");
        self.0.borrow_mut().retain(|k, _| k != name && !k.starts_with(&prefix));
        Ok(())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        let mut names = std::collections::BTreeSet::new();
        for key in self.0.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                if let Some(head) = rest.split('/').next().filter(|h| !h.is_empty()) { names.insert(head.to_owned()); }
            }
        }
        names.into_iter().collect()
    }
}

fn core() -> Core {
    let mut core = Core::new(Box::new(Mem::default()), 7);
    core.set_capabilities(Capabilities::all());
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    core
}

fn gradient_png() -> Vec<u8> {
    let img = image::RgbaImage::from_fn(240, 160, |x, y| image::Rgba([(x * 255 / 239) as u8, (y * 255 / 159) as u8, 90, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn ui(core: &mut Core, id: &str, value: Value) {
    core.dispatch(Event::Ui(Panel::Selection, id.into(), value), &Default::default());
}

#[test]
fn adjusted_ellipse_cropped_image_exports_and_survives_mir_round_trip() {
    let out = std::path::PathBuf::from(std::env::var("QA_OUT").unwrap_or_else(|_| "target/qa-adjust".into()));
    std::fs::create_dir_all(&out).unwrap();
    let mut core = core();
    library::create(&mut core, "Adjust QA", "");
    let png = gradient_png();
    core.dispatch(Event::File { purpose: "add-media".into(), name: "g.png".into(), bytes: png.clone() }, &Default::default());
    let id = core.selection()[0].clone();
    let hash = core.board().unwrap().get(&id).unwrap().asset.clone().unwrap();

    // The panel path the UI uses: open Adjust, drag exposure/saturation/sepia (preview + release commit), then crop to an ellipse.
    ui(&mut core, "sel:adjust", Value::Click);
    for (field, v) in [("exposure", 0.4), ("saturation", -0.6), ("sepia", 0.5)] {
        ui(&mut core, &format!("sel:adjust:{field}"), Value::Number(v));
        ui(&mut core, &format!("sel:adjust:{field}"), Value::Click);
    }
    ui(&mut core, "sel:adjust", Value::Click); // close
    { let st = core.ui_state(false, false); core.dispatch(Event::Run(Action::Crop), &st); }
    { let st = core.ui_state(false, false); core.dispatch(Event::Run(Action::CropShape(CropShape::Ellipse)), &st); }
    // Drag an ellipse over the middle of the image: pointer up commits the crop.
    let it = core.board().unwrap().get(&id).unwrap().clone();
    let at = |fx: f64, fy: f64| core.camera().to_screen([it.x + it.width * fx, it.y + it.height * fy]);
    let (a, b) = (at(0.15, 0.15), at(0.85, 0.85));
    let pointer = |at| Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None };
    let st = Default::default();
    core.dispatch(Event::PointerDown(pointer(a)), &st);
    core.dispatch(Event::PointerMove(pointer(b)), &st);
    core.dispatch(Event::PointerUp(pointer(b)), &st);
    let item = core.board().unwrap().get(&id).unwrap().clone();
    let adjust = item.adjust.expect("adjust stored on the node");
    assert!((adjust.exposure - 0.4).abs() < 1e-4 && (adjust.saturation + 0.6).abs() < 1e-4 && (adjust.sepia - 0.5).abs() < 1e-4, "{adjust:?}");
    assert_eq!(item.crop_shape, CropShape::Ellipse, "ellipse crop committed");
    assert_eq!(item.kind, Kind::Image);

    // SVG: embedded image is the adjusted one (not the source), clipped by an ellipse.
    let svg = export::build_svg(&core, &[item.clone()]).unwrap();
    assert!(svg.contains("<ellipse"), "svg has the ellipse clip");
    std::fs::write(out.join("adjusted-ellipse.svg"), &svg).unwrap();
    let thumb = export::render_thumbnail_png(&core, &[item.clone()]).expect("thumbnail");
    std::fs::write(out.join("adjusted-ellipse-thumb.png"), &thumb).unwrap();
    let img = image::load_from_memory(&thumb).unwrap().into_rgba8();
    let c = img.get_pixel(img.width() / 2, img.height() / 2).0;
    assert_ne!(c[..3], [120, 128, 90], "thumbnail centre is adjusted, not the raw source");

    // .mir: save, reload in a fresh core; the numeric adjustment is stored, source bytes unchanged.
    let bytes = export::save_board_file(&core).into_iter().find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None }).expect("SaveFile");
    std::fs::write(out.join("adjust-qa.mir"), &bytes).unwrap();
    let mut dst = self::core();
    // A tab-enabled core routes the import as an open intent; a single-window shell executes it.
    let effects = dst.dispatch(Event::File { purpose: "import".into(), name: "Adjust QA.mir".into(), bytes }, &Default::default());
    let routed = effects.into_iter().filter_map(|e| match e {
        Effect::OpenIntent(intent) => Some(intent),
        _ => None,
    }).collect::<Vec<_>>();
    let mut effects = Vec::new();
    for intent in routed {
        effects.extend(dst.execute_open(intent.source));
    }
    assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
    let back = dst.board().unwrap().items().into_iter().find(|n| n.kind == Kind::Image).unwrap().clone();
    assert_eq!(back.adjust, Some(adjust), "ImageAdjust survives save/reload");
    assert_eq!(back.crop_shape, CropShape::Ellipse);
    assert_eq!(back.asset.as_deref(), Some(hash.as_str()));
    assert_eq!(library::blob(&dst, &hash).as_deref(), Some(png.as_slice()), "source bytes unchanged");
    assert_eq!(library::blob(&core, &hash).as_deref(), Some(png.as_slice()), "source bytes unchanged in the origin core");
}
