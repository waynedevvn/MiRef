// Final QA: Export each image with crop / mask / adjust applied; files go to $QA_OUT for a human to look at.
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

fn grad() -> Vec<u8> {
    let img = image::RgbaImage::from_fn(240, 160, |x, y| image::Rgba([(x as f32 / 240. * 255.) as u8, (y as f32 / 160. * 255.) as u8, if (x / 20 + y / 20) % 2 == 0 { 200 } else { 60 }, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[test]
fn export_each_writes_n_edited_files() {
    let mut core = core();
    let mut ids = vec![];
    for _ in 0..3 {
        core.dispatch(Event::File { purpose: "add-media".into(), name: "grad.png".into(), bytes: grad() }, &Default::default());
        ids.push(core.selection()[0].clone());
    }
    // 0: untouched, 1: left-half crop, 2: ellipse mask + exposure/saturation adjust
    let mut n = core.board().unwrap().get(&ids[1]).unwrap().clone();
    n.crop = Some([0.0, 0.0, 0.5, 1.0]);
    fixtures::put_item(&mut core, n);
    let mut n = core.board().unwrap().get(&ids[2]).unwrap().clone();
    n.crop_shape = CropShape::Ellipse;
    n.adjust = Some(ImageAdjust { exposure: 0.5, saturation: -0.6, ..Default::default() });
    fixtures::put_item(&mut core, n);
    fixtures::select_ids(&mut core, &ids);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::ExportEachImage), &state);
    let effects = core.dispatch(Event::Folder { purpose: "export-images".into(), path: "x".into() }, &Default::default());
    let files = effects.iter().find_map(|e| match e { Effect::SaveFiles { files, .. } => Some(files.clone()), _ => None }).unwrap();
    assert_eq!(files.len(), 3);
    let out = std::env::var("QA_OUT").unwrap_or_else(|_| "target/qa-export-each".into());
    std::fs::create_dir_all(&out).unwrap();
    for (name, bytes) in &files { std::fs::write(format!("{out}/{name}"), bytes).unwrap(); }
    let dims: Vec<_> = files.iter().map(|(_, b)| image::load_from_memory(b).unwrap().into_rgba8().dimensions()).collect();
    assert_eq!(dims[0], (240, 160));
    assert_eq!(dims[1], (120, 160));
    let m = image::load_from_memory(&files[2].1).unwrap().into_rgba8();
    assert_eq!(m.get_pixel(0, 0).0[3], 0);
}
