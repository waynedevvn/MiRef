//! `ui::Node` as JSON: the tag names and field names are the contract with the web viewer.

use ref_core::color::Spectrum;
use ref_core::ui::*;
use serde_json::{json, Value as Json};

fn choice() -> Choice {
    Choice { value: "a".into(), label: "A".into(), icon: Some("a.svg".into()) }
}

/// One of every widget with the tag it must serialise to. The match in `tag_of` has no wildcard,
/// so adding a `Widget` variant fails to compile until it is listed here.
fn every_widget() -> Vec<(&'static str, Widget)> {
    let leaf = || Box::new(Node::leaf("t", Widget::Divider));
    vec![
        ("stack", Widget::Stack { gap: 4.0 }),
        ("row", Widget::Row { gap: 4.0 }),
        ("grid", Widget::Grid { min_width: 120.0, max_rows: None }),
        ("group", Widget::Group { title: "g".into() }),
        ("dialog", Widget::Dialog { title: "d".into() }),
        ("text", Widget::Text { text: "t".into(), tone: Tone::Muted }),
        ("textStyled", Widget::TextStyled { text: "t".into(), tone: Tone::Error, style: TextStyle::CaptionWrap }),
        ("button", Widget::Button {
            label: "b".into(), icon: None, shortcut: None, selected: false, disabled: false, danger: false, swatch: None,
        }),
        ("actionButton", Widget::ActionButton {
            label: "b".into(), icon: None, shortcut: None, kind: ButtonKind::GoldSoft, disabled: false,
        }),
        ("iconButton", Widget::IconButton { icon: "i.svg".into(), tooltip: "t".into(), selected: false, disabled: false }),
        ("strokeRow", Widget::StrokeRow {
            label: "l".into(), text: "Solid".into(), value: "2 pt".into(), width: 2.0, length: 20.0,
            paths: vec![vec![[0.0, 1.0], [2.0, 1.0]]], dots: vec![[1.0, 1.0, 2.0]], height: 8.0,
            color: "#2458d3".into(), selected: true, disabled: false,
        }),
        ("strokeButton", Widget::StrokeButton {
            label: "l".into(), text: "2 pt".into(), width: 2.0, length: 20.0,
            paths: vec![vec![[0.0, 1.0], [2.0, 1.0]]], dots: vec![[1.0, 1.0, 2.0]], height: 32.0,
            color: "#2458d3".into(), arrow: "→".into(), selected: false, disabled: false,
        }),
        ("dragHandle", Widget::DragHandle { tooltip: "t".into() }),
        ("swatchButton", Widget::SwatchButton {
            label: "l".into(), swatch: "#2458d3".into(), style: SwatchStyle::Fill, selected: true, disabled: false,
        }),
        ("toggle", Widget::Toggle { label: "t".into(), value: true, disabled: false }),
        ("field", Widget::Field {
            label: "l".into(), value: "v".into(), placeholder: "p".into(), max_len: 9, error: String::new(), disabled: false,
        }),
        ("tableCell", Widget::TableCell {
            label: "l".into(), value: "v".into(), max_len: 9, disabled: false,
            role: TableCellRole::HeaderRow, status: Some(TableStatusTone::Approved),
        }),
        ("stepper", Widget::Stepper { label: "l".into(), value: "1".into(), can_decrease: true, can_increase: false, options: Vec::new() }),
        ("segmented", Widget::Segmented { label: "l".into(), options: vec![choice()], value: "a".into(), show_label: false }),
        ("select", Widget::Select { label: "l".into(), options: vec![choice()], value: "a".into() }),
        ("colors", Widget::Colors {
            compact: false,
            label: "l".into(), swatches: vec![choice()], value: "#fff".into(), clearable: true, hex_input: true,
            spectrum: Some(Spectrum { hue: 1.0, sat: 0.5, val: 0.5, hue_rgba: 1, current_rgba: 2, rgb: [1, 2, 3], alpha: 255 }),
            error: String::new(),
        }),
        ("popover", Widget::Popover { trigger: leaf(), open: true, width: None }),
        ("menu", Widget::Menu),
        ("spacer", Widget::Spacer),
        ("divider", Widget::Divider),
        ("card", Widget::Card { title: "t".into(), subtitle: "s".into(), selected: false }),
        ("island", Widget::Island { solid: true, gap: 2.0 }),
        ("dock", Widget::Dock { vertical: true }),
        ("avatar", Widget::Avatar { initials: "AB".into(), peer_index: 1, medium: false, online: Some(true), image: None }),
        ("avatarStack", Widget::AvatarStack {
            members: vec![AvatarItem {
                id: "p".into(), initials: "AB".into(), peer_index: 2, name: "Ab".into(), online: None, active: true, image: None,
            }],
        }),
        ("badge", Widget::Badge { label: "b".into(), tone: BadgeTone::Peer(3), icon: None, dot: false }),
        ("slider", Widget::Slider { label: "l".into(), value: 1.0, min: 0.0, max: 2.0, display: "1".into(), disabled: false }),
        ("boardMark", Widget::BoardMark { state: ref_core::ui::BoardMark::Opening }),
        ("kbd", Widget::Kbd { keys: "k".into(), boxed: true }),
        ("thumbnailCard", Widget::ThumbnailCard {
            title: "t".into(), subtitle: "s".into(), badge: None, badge_live: true, preview_color: None,
            pinned: false, selected: false,
        }),
        ("tabs", Widget::Tabs { options: vec![choice()], value: "a".into(), style: TabStyle::Sidebar }),
        ("tooltip", Widget::Tooltip { text: "t".into(), shortcut: None }),
        ("toast", Widget::Toast { title: "t".into(), body: "b".into(), tone: ToastTone::Warn, dismissible: true }),
        ("brand", Widget::Brand { kind: BrandKind::Wordmark }),
        ("custom", Widget::Custom { kind: "k".into(), data: "d".into() }),
    ]
}

fn tag_of(widget: &Widget) -> &'static str {
    match widget {
        Widget::Stack { .. } => "stack",
        Widget::Row { .. } => "row",
        Widget::Grid { .. } => "grid",
        Widget::Group { .. } => "group",
        Widget::Dialog { .. } => "dialog",
        Widget::Text { .. } => "text",
        Widget::TextStyled { .. } => "textStyled",
        Widget::Button { .. } => "button",
        Widget::ActionButton { .. } => "actionButton",
        Widget::IconButton { .. } => "iconButton",
        Widget::StrokeRow { .. } => "strokeRow",
        Widget::StrokeButton { .. } => "strokeButton",
        Widget::DragHandle { .. } => "dragHandle",
        Widget::SwatchButton { .. } => "swatchButton",
        Widget::Toggle { .. } => "toggle",
        Widget::Field { .. } => "field",
        Widget::TableCell { .. } => "tableCell",
        Widget::Stepper { .. } => "stepper",
        Widget::Segmented { .. } => "segmented",
        Widget::Select { .. } => "select",
        Widget::Colors { .. } => "colors",
        Widget::Popover { .. } => "popover",
        Widget::Menu => "menu",
        Widget::Spacer => "spacer",
        Widget::Divider => "divider",
        Widget::Card { .. } => "card",
        Widget::Island { .. } => "island",
        Widget::Dock { .. } => "dock",
        Widget::Avatar { .. } => "avatar",
        Widget::AvatarStack { .. } => "avatarStack",
        Widget::Badge { .. } => "badge",
        Widget::Slider { .. } => "slider",
        Widget::BoardMark { .. } => "boardMark",
        Widget::Progress { .. } => "progress",
        Widget::Kbd { .. } => "kbd",
        Widget::ThumbnailCard { .. } => "thumbnailCard",
        Widget::Tabs { .. } => "tabs",
        Widget::Tooltip { .. } => "tooltip",
        Widget::Toast { .. } => "toast",
        Widget::Brand { .. } => "brand",
        Widget::Custom { .. } => "custom",
    }
}

#[test]
fn every_widget_variant_serialises_with_a_fixed_tag() {
    let all = every_widget();
    let mut seen = std::collections::HashSet::new();
    for (expected, widget) in all {
        assert_eq!(tag_of(&widget), expected, "table and match disagree");
        assert!(seen.insert(expected), "{expected} listed twice");
        let node = Node::with("id", widget, vec![Node::leaf("child", Widget::Divider)]);
        let json: Json = serde_json::to_value(&node).unwrap();
        assert_eq!(json["id"], "id");
        assert_eq!(json["widget"]["type"], expected);
        assert_eq!(json["children"][0]["widget"]["type"], "divider");
        assert_eq!(json["children"][0]["children"], json!([]));
    }
    assert_eq!(seen.len(), 40);
}

#[test]
fn fields_are_camel_case_and_enums_are_camel_case_strings() {
    let json = serde_json::to_value(Node::leaf("s", Widget::Stepper {
        label: "l".into(), value: "1".into(), can_decrease: true, can_increase: false, options: Vec::new(),
    }))
    .unwrap();
    assert_eq!(json["widget"], json!({"type": "stepper", "label": "l", "value": "1", "canDecrease": true, "canIncrease": false, "options": []}));

    let json = serde_json::to_value(Node::leaf("c", Widget::Colors {
        compact: false,
        label: String::new(), swatches: Vec::new(), value: String::new(), clearable: false, hex_input: true,
        spectrum: Some(Spectrum { hue: 1.0, sat: 0.5, val: 0.5, hue_rgba: 1, current_rgba: 2, rgb: [1, 2, 3], alpha: 255 }),
        error: String::new(),
    }))
    .unwrap();
    assert_eq!(json["widget"]["hexInput"], true);
    assert_eq!(json["widget"]["spectrum"]["hueRgba"], 1);
    assert_eq!(json["widget"]["spectrum"]["currentRgba"], 2);

    let json = serde_json::to_value(Node::leaf("t", Widget::ActionButton {
        label: "b".into(), icon: None, shortcut: None, kind: ButtonKind::DangerQuiet, disabled: false,
    }))
    .unwrap();
    assert_eq!(json["widget"]["kind"], "dangerQuiet");
    assert_eq!(json["widget"]["icon"], Json::Null);

    let json = serde_json::to_value(Node::leaf("p", Widget::Badge { label: "b".into(), tone: BadgeTone::Peer(3), icon: None, dot: true }))
        .unwrap();
    assert_eq!(json["widget"]["tone"], json!({"peer": 3}));

    let json = serde_json::to_value(Node::leaf("t", Widget::Popover { trigger: Box::new(Node::leaf("x", Widget::Menu)), open: false, width: None }))
        .unwrap();
    assert_eq!(json["widget"]["trigger"]["widget"]["type"], "menu");

    let json = serde_json::to_value(Node::leaf("sw", Widget::SwatchButton {
        label: "Text color".into(), swatch: "#2458d3".into(), style: SwatchStyle::Text, selected: false, disabled: false,
    }))
    .unwrap();
    assert_eq!(json["widget"]["style"], "text");
}

#[test]
fn panel_names_are_fixed_and_round_trip() {
    assert_eq!(Panel::TopBar.name(), "topBar");
    assert_eq!(Panel::MainMenu.name(), "mainMenu");
    assert_eq!(Panel::ItemComments.name(), "itemComments");
    assert_eq!(Panel::from_name("topBar"), Some(Panel::TopBar));
    assert_eq!(Panel::from_name("TopBar"), None);
    assert_eq!(Panel::from_name("nope"), None);
    let mut names = std::collections::HashSet::new();
    for (panel, name) in Panel::NAMES {
        assert_eq!(panel.name(), *name);
        assert_eq!(Panel::from_name(name), Some(*panel));
        assert_eq!(serde_json::to_value(panel).unwrap(), json!(name), "serde name differs for {name}");
        assert!(names.insert(*name));
    }
    // Compile-time guard: every variant is in NAMES (no wildcard).
    for (panel, _) in Panel::NAMES {
        match panel {
            Panel::MainMenu | Panel::Settings | Panel::Selection | Panel::Library | Panel::Versions | Panel::Share
            | Panel::Lan | Panel::Gallery | Panel::TopBar | Panel::Dock | Panel::Camera | Panel::Minimap
            | Panel::Pages | Panel::ContextMenu | Panel::Shortcuts | Panel::About | Panel::Toasts
            | Panel::ImportMedia | Panel::ImportProgress | Panel::ImportChoice | Panel::Properties | Panel::Layers | Panel::Comments
            | Panel::ItemComments | Panel::Table | Panel::Overlay | Panel::Slideshow | Panel::Player
            | Panel::Empty | Panel::Palette | Panel::ManageImages | Panel::ExportImages | Panel::ExportScene
            | Panel::HelpOverlay | Panel::LogViewer | Panel::UnsavedPrompt | Panel::Devices => {}
        }
    }
    assert_eq!(Panel::NAMES.len(), 37);
}
