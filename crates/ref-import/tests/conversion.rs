use ref_editor::{Command, Editor};

#[test]
fn pur_fixture_deduplicates_resources_and_retains_image_appearance() {
    if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682_ArtDirection_v1.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682_ArtDirection_v1.pur is not in this checkout"); return; }
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/9682_ArtDirection_v1.pur"
    ))
    .unwrap();
    let converted = ref_import::pur(&bytes).unwrap();
    assert!(converted.items.len() > 200);
    assert_eq!(converted.media.len(), converted.blobs.len());
    assert!(converted.media.len() < converted.items.iter().filter(|n| n.asset.is_some()).count());
    assert!(converted.items.iter().any(|n| n.grayscale));
    assert!(converted.items.iter().any(|n| n.crop.is_some()));
    assert_eq!(converted.groups.len(), 40);
    assert!(converted.groups.values().any(|g| g.name == "Header" && g.parent.is_some()));
    let overview = converted.groups.values().find(|g| g.name == "Overview Sheet").unwrap();
    assert_eq!(overview.parent, None);
    assert_eq!(overview.fill.as_deref(), Some("#171717"));
    assert!(converted.warnings.iter().all(|w| !w.contains("Nested hierarchy")));
    let mut editor = Editor::new("fixture", "Imported").unwrap();
    editor
        .execute(Command::Put {
            items: converted.items,
        })
        .unwrap();
    editor
        .execute(Command::PutGroups {
            groups: converted.groups,
        })
        .unwrap();
    assert_eq!(editor.view().unwrap().groups.len(), 40);
}

#[test]
fn malformed_legacy_inputs_fail() {
    assert!(ref_import::pur(&[1, 2, 3]).is_err());
}

#[test]
fn tiff_and_qoi_normalize_to_browser_png() {
    for format in [image::ImageFormat::Tiff, image::ImageFormat::Qoi] {
        let src = image::RgbaImage::from_pixel(8, 5, image::Rgba([20, 120, 220, 128]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(src.clone())
            .write_to(&mut bytes, format)
            .unwrap();
        let png = ref_import::normalize_image(bytes.get_ref()).unwrap();
        assert_eq!(image::guess_format(&png).unwrap(), image::ImageFormat::Png);
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8(), src);
    }
}

#[test]
fn pur_note_local_font_and_source_center_match_egui_contract() {
    let bytes=std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"),"/../../fixtures/note-styles.pur")).unwrap();
    let converted=ref_import::pur(&bytes).unwrap();
    let title=converted.items.iter().find(|n|n.text=="LOADING").unwrap();
    assert_eq!(title.font_size,22.);
    assert_eq!(title.text_scale,4.75);
    assert!(title.text_format.as_ref().unwrap().runs.iter().all(|r|r.size==22.));
    assert!(title.text_box.is_none());
    assert!((title.x+title.width/2.).abs()<0.01);
    assert!((title.y+title.height/2.).abs()<0.01);
}

#[test]
fn pur_fixed_width_auto_height_retains_wrap_constraint() {
    let path=std::env::temp_dir().join(format!("miref-wrap-{}.pur",std::process::id()));
    let board=ref_pur::PurBoard {
        version:String::new(),images:vec![],groups:vec![],drawings:vec![],scene:Default::default(),warnings:vec![],
        texts:vec![ref_pur::PurText {
            text:"A long line that must wrap inside a fixed width".into(),
            w:640.,h:100.,size:44.,source_scale:Some(2.),fixed_dimensions:Some([320.,-1.]),
            ..Default::default()
        }],
    };
    ref_pur::write(&path,&board).unwrap();
    let result=ref_import::pur(&std::fs::read(&path).unwrap());
    let _=std::fs::remove_file(path);
    let note=&result.unwrap().items[0];
    assert_eq!(note.text_box,Some([320.,0.]));
    assert_eq!(note.text_scale,2.);
}
