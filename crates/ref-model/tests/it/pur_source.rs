use ref_model::{Board, Item, ItemKind};

fn image() -> Item {
    Item::new(ItemKind::Image {
        hash: "original-pixels".into(),
        w: 400,
        h: 200,
        name: "source".into(),
    })
}

#[test]
fn stretch_defaults_for_legacy_json_and_loro() {
    let original = image();
    let mut json = serde_json::to_value(&original).unwrap();
    json.as_object_mut().unwrap().remove("stretch");
    let old: Item = serde_json::from_value(json).unwrap();
    assert_eq!(old.stretch, [1.0, 1.0]);
    let mut board = Board::new("legacy", "legacy");
    board.upsert(&old);
    assert_eq!(board.item(&old.id).unwrap().stretch, [1.0, 1.0]);
}

#[test]
fn immutable_pur_baseline_and_stretch_survive_snapshot_and_sync() -> anyhow::Result<()> {
    let mut a = Board::new("pur", "source");
    let mut b = Board::from_snapshot(&a.export_snapshot())?;
    let version = b.version();
    let mut baseline = image();
    baseline.stretch = [2.5, 0.75];
    baseline.tf.rotation = 37.0;
    baseline.tf.flip_x = true;
    baseline.crop = Some([0.1, 0.2, 0.7, 0.6]);
    a.set_pur_source("original-pur-with-arbitrary-affines");
    a.set_pur_item(&baseline.id, 9123, &baseline);
    let mut edited = baseline.clone();
    edited.stretch = [1.2, 3.0];
    edited.opacity = 0.4;
    a.upsert(&edited);
    a.set_pur_item(&baseline.id, 42, &edited);
    a.commit();
    b.import(&a.export_since(&version)?)?;
    for board in [&b, &Board::from_snapshot(&a.export_snapshot())?] {
        assert_eq!(
            board.pur_source().as_deref(),
            Some("original-pur-with-arbitrary-affines")
        );
        assert_eq!(board.pur_item(&baseline.id), Some((9123, baseline.clone())));
        assert_eq!(board.item(&baseline.id), Some(edited.clone()));
        assert!(
            board
                .blob_hashes()
                .contains("original-pur-with-arbitrary-affines")
        );
        assert!(board.blob_hashes().contains("original-pixels"));
    }
    Ok(())
}

#[test]
fn source_and_baseline_blobs_are_retained_without_live_items_and_after_undo() -> anyhow::Result<()>
{
    let mut a = Board::new("pur-history", "source");
    let baseline = image();
    a.set_pur_source("first-pur");
    a.set_pur_item(&baseline.id, 1, &baseline);
    // Export before commit must still persist blob history.
    let restored = Board::from_snapshot(&a.export_snapshot())?;
    assert!(restored.items().is_empty());
    assert!(restored.blob_hashes().contains("first-pur"));
    assert!(restored.blob_hashes().contains("original-pixels"));
    a.commit();
    a.set_pur_source("second-pur");
    a.commit();
    assert!(a.undo());
    assert_eq!(a.pur_source().as_deref(), Some("first-pur"));
    assert!(a.blob_hashes().contains("second-pur"));
    Ok(())
}
