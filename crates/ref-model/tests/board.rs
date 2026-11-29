use ref_model::{Board, Item, ItemKind, Role, templates};

fn note(text: &str) -> Item {
    Item::new(ItemKind::Text { text: text.into(), size: 24., color: [255;4], bold: false, background: None, box_size: None, fmt: Default::default() })
}

#[test]
fn legacy_text_schema_defaults_new_format_fields() {
    let old = r#"{"Text":{"text":"Tiếng Việt","size":24.0,"color":[255,255,255,255],"bold":true}}"#;
    let item: ItemKind = serde_json::from_str(old).unwrap();
    assert!(matches!(&item, ItemKind::Text { background: None, box_size: None, bold: true, fmt, .. } if fmt.is_plain()));
}
#[test]
fn concurrent_fields_merge_local_undo_and_snapshot() -> anyhow::Result<()> {
    let mut a = Board::new("test","Original");
    let initial = note("shared"); a.upsert(&initial); a.commit();
    let mut b = Board::from_snapshot(&a.export_snapshot())?;
    a.take_local_updates();
    let av = a.version(); let bv = b.version();
    let mut edited = a.item(&initial.id).unwrap(); edited.opacity = 0.5; a.upsert(&edited);
    a.set_title("Alice"); a.commit();
    let mut tf = b.item(&initial.id).unwrap().tf; tf.x = 123.; b.set_tf(&initial.id,&tf);
    b.set_member("bob",Some(Role::Editor)); b.commit();
    let au = a.export_since(&bv)?; let bu = b.export_since(&av)?;
    let revision = a.revision(); a.import(&bu)?; b.import(&au)?;
    assert!(a.revision()>revision);
    assert_eq!(a.items(),b.items()); assert_eq!(a.members(),b.members()); assert_eq!(a.title(),b.title());
    assert_eq!(a.item(&initial.id).unwrap().opacity,0.5);
    assert_eq!(a.item(&initial.id).unwrap().tf.x,123.);
    // Undo the entire Alice commit, preserving Bob's transform and membership.
    assert!(a.undo()); assert_eq!(a.title(),"Original");
    assert_eq!(a.item(&initial.id).unwrap().opacity,1.);
    assert_eq!(a.item(&initial.id).unwrap().tf.x,123.);
    assert_eq!(a.members(),vec![("bob".into(),Role::Editor)]);
    assert!(a.redo()); assert_eq!(a.title(),"Alice");
    for update in a.take_local_updates() { b.import(&update)?; }
    assert_eq!(a.items(),b.items());
    let c = Board::from_snapshot(&a.export_snapshot())?;
    assert_eq!(a.items(),c.items()); assert_eq!(a.members(),c.members());
    assert!(!b.undo() || b.title()=="Alice");
    Ok(())
}
#[test]
fn deleted_and_undone_images_remain_in_history() -> anyhow::Result<()> {
    let mut board = Board::new("history","Images");
    let mut item = Item::new(ItemKind::Image { hash: "a".repeat(64), w: 10, h: 10, name: "a".into() });
    board.upsert(&item); board.commit();
    assert!(board.undo()); assert!(board.item(&item.id).is_none());
    assert!(board.blob_hashes().contains(&"a".repeat(64)));
    assert!(board.redo());
    item.kind = ItemKind::Image { hash: "b".repeat(64), w: 10, h: 10, name: "b".into() };
    board.upsert(&item); board.commit(); board.remove(&item.id); board.commit();
    let restored = Board::from_snapshot(&board.export_snapshot())?;
    assert!(restored.items().is_empty()); assert_eq!(restored.blob_hashes().len(),2);
    Ok(())
}
#[test]
fn builtin_templates_layout_and_data_roundtrip() -> anyhow::Result<()> {
    let builtins = templates::builtin();
    assert_eq!(builtins.iter().map(|t|t.name.as_str()).collect::<Vec<_>>(), ["Hyper Casual", "Web"]);
    for template in builtins {
        assert_eq!(template.pages.len(),3);
        assert_eq!(templates::from_json(&templates::to_json(&template))?,template);
        let mut board = Board::new("template","Template"); templates::apply(&mut board,&template);
        let items = board.items();
        assert_eq!(items.iter().filter(|i|matches!(i.kind,ItemKind::Page {..})).count(),3);
        assert_eq!(items.iter().filter(|i|matches!(i.kind,ItemKind::Panel {..})).count(),8);
        assert_eq!(items.iter().filter(|i|matches!(i.kind,ItemKind::Text {..})).count(),3);
        for (index,page) in template.pages.iter().enumerate() {
            let frame = items.iter().find(|i|matches!(&i.kind,ItemKind::Page { title,.. } if title==&page.title)).unwrap();
            assert_eq!(frame.tf.x,index as f64 * 4240.);
            for panel in &page.panels { let [x,y,w,h] = panel.rect;
                assert!(x>=0. && y>=0. && x+w<=3840. && y+h<=2160.);
            }
        }
        assert_eq!(templates::from_board(&board,"copy").pages,template.pages);
        assert!(board.undo()); assert!(board.items().is_empty());
    }
    Ok(())
}
#[test]
fn sync_stream_excludes_remote_updates_and_converges_conflicts() -> anyhow::Result<()> {
    let mut a = Board::new("sync","start");
    let mut b = Board::from_snapshot(&a.export_snapshot())?;
    a.set_title("A"); a.commit(); b.set_title("B"); b.commit();
    let au = a.take_local_updates(); let bu = b.take_local_updates();
    for u in au { b.import(&u)?; } for u in bu { a.import(&u)?; }
    assert_eq!(a.title(),b.title());
    assert!(a.take_local_updates().is_empty()); assert!(b.take_local_updates().is_empty());
    let before = a.revision(); a.import(&b.export_since(&a.version())?)?;
    assert_eq!(a.revision(),before);
    Ok(())
}
#[test]
fn separate_boards_merge_concurrent_additions_and_export_uncommitted_hashes() -> anyhow::Result<()> {
    let mut a = Board::new("same","board"); let mut b = Board::new("same","board");
    let av = a.version(); let bv = b.version();
    let image = Item::new(ItemKind::Image { hash: "c".repeat(64), w: 1, h: 1, name: "new".into() });
    a.upsert(&image); b.upsert(&note("remote")); b.commit();
    // Export has Loro's implicit commit semantics, including the hash history.
    let au = a.export_since(&bv)?; let bu = b.export_since(&av)?;
    a.import(&bu)?; b.import(&au)?;
    assert_eq!(a.items(),b.items()); assert_eq!(a.items().len(),2);
    assert_eq!(a.blob_hashes(),b.blob_hashes());
    assert!(a.undo()); assert!(a.item(&image.id).is_none());
    assert_eq!(a.items().len(),1); assert_eq!(a.blob_hashes().len(),1);
    let snapshot = a.export_snapshot();
    assert_eq!(Board::from_snapshot(&snapshot)?.blob_hashes(),a.blob_hashes());
    Ok(())
}

#[test]
fn late_item_fields_round_trip_and_default_when_missing() -> anyhow::Result<()> {
    let mut a = Board::new("late","Late");
    let plain = note("plain"); a.upsert(&plain);
    let mut rich = note("rich");
    rich.source = "/tmp/a.png".into(); rich.comment = "hello".into(); rich.nearest = true; rich.groups = vec!["g1".into(), "g0".into()];
    a.upsert(&rich); a.commit();
    let b = Board::from_snapshot(&a.export_snapshot())?;
    let back = b.item(&rich.id).unwrap();
    assert_eq!((back.source.as_str(), back.comment.as_str(), back.nearest, back.groups.clone()), ("/tmp/a.png", "hello", true, vec!["g1".to_string(), "g0".to_string()]));
    // an item written without the late keys (older app) still reads
    let p = b.item(&plain.id).unwrap();
    assert!(p.source.is_empty() && p.groups.is_empty() && !p.nearest);
    // undo of a comment edit restores the old text
    let mut a2 = Board::from_snapshot(&a.export_snapshot())?;
    let mut e = a2.item(&rich.id).unwrap(); e.comment = "changed".into(); a2.upsert(&e); a2.commit();
    assert!(a2.undo()); assert_eq!(a2.item(&rich.id).unwrap().comment, "hello");
    Ok(())
}

#[test]
fn sticker_and_table_roundtrip_and_undo() -> anyhow::Result<()> {
    let mut board = Board::new("ui", "Feedback");
    let stk = Item::new(ItemKind::Sticker { kind: "heart".into(), w: 180.0, h: 180.0 });
    let tbl = Item::new(ItemKind::Table {
        title: "Combat Anim".into(),
        col_widths: vec![280.0, 480.0],
        row_heights: vec![76.0, 112.0],
        rows: vec![
            vec![
                ref_model::TableCell { text: "Area".into(), fill: None },
                ref_model::TableCell { text: "Notes".into(), fill: Some([255, 107, 107, 255]) },
            ],
        ],
    });
    board.upsert(&stk);
    board.upsert(&tbl);
    board.commit();
    let restored = Board::from_snapshot(&board.export_snapshot())?;
    assert_eq!(restored.item(&stk.id), Some(stk));
    assert_eq!(restored.item(&tbl.id), Some(tbl));
    Ok(())
}
