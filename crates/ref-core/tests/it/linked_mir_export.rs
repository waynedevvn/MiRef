//! Integration test: whole-board `.mir` export from a linked board carries full-resolution H.

use ref_core::{Capabilities, Core, Effect, Event, Store, export, library, linked_images};
use ref_core::linked_images::{ImportInput, ItemStorage, LinkStatus};
use ref_editor::Kind;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Default)]
struct Mem(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);

impl Store for Mem {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(name).cloned()
    }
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
        let mut names = BTreeSet::new();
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

fn new_core() -> Core {
    let mut core = Core::new(Box::new(Mem::default()), 11);
    core.set_capabilities(Capabilities::all());
    core
}

fn full_res_png() -> Vec<u8> {
    // Larger than the 512 px preview cap so H and P are guaranteed distinct.
    let img = image::RgbaImage::from_fn(800, 600, |x, y| {
        image::Rgba([(x * 255 / 799) as u8, (y * 255 / 599) as u8, 128, 255])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn whole_board_mir_export_from_linked_board_imports_at_full_resolution_after_source_deleted() {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "miref-linked-mir-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("fullres.png");
    let png = full_res_png();
    std::fs::write(&src_path, &png).unwrap();

    let mut src = new_core();
    library::create(&mut src, "Linked Pack", "");
    src.dispatch(
        Event::Set(linked_images::SETTING_KEY.into(), ref_core::settings::Value::Text("link".into())),
        &Default::default(),
    );
    let fx = linked_images::import::start_import(
        &mut src,
        vec![ImportInput { index: 0, path: src_path.clone(), name: "fullres.png".into() }],
        None,
    )
    .expect("expected link import job");
    let job = fx.into_iter().find_map(|e| match e {
        Effect::ImportLinkedImages(job) => Some(job),
        _ => None,
    }).expect("expected ImportLinkedImages");
    let done = linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
    let fx = linked_images::on_event_imported(&mut src, done);
    assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");

    let item = src.board().unwrap().items().into_iter().find(|n| n.kind == Kind::Image).unwrap().clone();
    let link = item.linked_image.clone().expect("item must be linked");
    let hash = link.for_asset.clone();
    assert_ne!(hash, link.preview, "full-res H must differ from 512px preview P");
    assert_eq!(linked_images::storage_of(&src, &item), ItemStorage::Linked(LinkStatus::Ok));
    assert!(library::blob(&src, &hash).is_none(), "linked H must not be stored locally");
    assert!(library::blob(&src, &link.preview).is_some(), "preview P must be stored locally");

    // Export whole board to .mir, then delete the source file before importing into a fresh library.
    let mir_bytes = export::save_board_file(&src)
        .into_iter()
        .find_map(|e| match e {
            Effect::SaveFile { name, bytes } if name.ends_with(".mir") => Some(bytes),
            _ => None,
        })
        .expect("expected .mir SaveFile");
    std::fs::remove_file(&src_path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let mut dst = new_core();
    let effects = dst.dispatch(
        Event::File { purpose: "import".into(), name: "Linked Pack.mir".into(), bytes: mir_bytes },
        &Default::default(),
    );
    let mut all_effects = Vec::new();
    for effect in effects {
        match effect {
            Effect::OpenIntent(intent) => all_effects.extend(dst.execute_open(intent.source)),
            other => all_effects.push(other),
        }
    }
    assert!(!all_effects.iter().any(|e| matches!(e, Effect::Error(_))), "{all_effects:?}");

    let imported = dst.board().unwrap().items().into_iter().find(|n| n.kind == Kind::Image).unwrap().clone();
    assert_eq!(imported.asset.as_deref(), Some(hash.as_str()));
    assert_eq!(linked_images::storage_of(&dst, &imported), ItemStorage::Embedded);
    let blob = library::blob(&dst, &hash).expect("full-res H blob must exist in imported library");
    assert_eq!(blob, png, "imported blob must match original full-resolution bytes");
    let (_, w, h) = library::sniff_mime_and_dims(&blob);
    assert_eq!((w, h), (800.0, 600.0));
}
