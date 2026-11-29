//! Regenerate the tiny, deterministic legacy browser fixtures.
use ref_model::{Item, ItemKind};
use ref_store::Library;
fn main() -> anyhow::Result<()> {
    let root = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../web/tests/fixtures"
    ));
    let temp = tempfile::tempdir()?;
    let library = Library::open(temp.path().join("library"))?;
    let (dir, mut board) = library.create("Legacy compatibility", None)?;
    let mut note = Item::new(ItemKind::Text {
        text: "Xin chào từ MiRef".into(),
        size: 24.,
        color: [32, 41, 54, 255],
        bold: false,
        background: Some([255, 240, 179, 255]),
        box_size: Some([320., 120.]),
        fmt: Default::default(),
    });
    note.tf.x = 40.;
    note.tf.y = 60.;
    board.upsert(&note);
    let mut stroke = Item::new(ItemKind::Stroke {
        points: vec![[0., 0.], [120., 60.]],
        rgba: [36, 88, 211, 255],
        width: 3.,
    });
    stroke.tf.x = 40.;
    stroke.tf.y = 220.;
    board.upsert(&stroke);
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(32, 16, |x, _| {
        if x < 16 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        }
    }))
    .write_to(&mut png, image::ImageFormat::Png)?;
    let path = temp.path().join("colors.png");
    std::fs::write(&path, png.get_ref())?;
    let hash = dir.put_blob_file(&path)?;
    let mut image_item = Item::new(ItemKind::Image {
        hash,
        w: 32,
        h: 16,
        name: "colors.png".into(),
    });
    image_item.tf.x = 400.;
    image_item.tf.y = 60.;
    image_item.tf.scale = 8.;
    image_item.crop = Some([0.5, 0., 0.5, 1.]);
    image_item.tf.flip_x = true;
    board.upsert(&image_item);
    board.commit();
    dir.save(&board)?;
    ref_pur::write(
        &root.join("legacy.pur"),
        &ref_pur::PurBoard {
            version: "2.1".into(),
            images: vec![ref_pur::PurImage {
                source_id: None,
                bytes: png.into_inner(),
                ext: "png".into(),
                name: "colors.png".into(),
                x: 400.,
                y: 60.,
                scale_x: -8.,
                scale_y: 8.,
                rotation: 12.,
                crop: Some([0.5, 0., 0.5, 1.]),
                z: 0.,
                grayscale: false,
                placed: true,
                source: String::new(),
                origin: String::new(),
                source_path: String::new(),
                opacity: 1.,
                locked: false,
                comment: None,
                playback_state: 0,
                playback_frame: 0,
                playback_speed: 1.,
                smooth: true,
            }],
            texts: vec![ref_pur::PurText {
                text: "Xin chào từ PureRef".into(),
                x: 40.,
                y: 60.,
                w: 320.,
                h: 120.,
                size: 24.,
                color: [32, 41, 54, 255],
                background: Some([255, 240, 179, 255]),
                opacity: 1.,
                fixed_size: true,
                ..Default::default()
            }],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        },
    )?;
    Ok(())
}
