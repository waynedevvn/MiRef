//! Properties inspector for single (`17-properties.html`) and multi (`25-arrange.html`) selections.
use crate::action::Action;
use crate::arrange::Layout;
use crate::edit::{self, ColorTarget, Edit};
use crate::i18n::{tr, tr_str, trf};
use crate::panels::context::raw_dims;
use crate::ui::{ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, Event, markup, media, modes, sync, theme, transform};
use ref_editor::{Command, Kind, LineEnd, Node as BoardNode, ShapeKind, StrokeStyle};

const ADV_OPEN_KEY: &str = ":props:adv";
const LAST_ARRANGE_KEY: &str = ":props:arrange";
const LAST_ALIGN_H_KEY: &str = ":props:align-h";
const LAST_ALIGN_V_KEY: &str = ":props:align-v";
const ADJUST_ID: &str = "properties:adjust";

const FRAME_SWATCHES: [&str; 7] = [
    "#18364a", "#4cc390", "#e4a145", "#c94552", "#2d213d", "#24201c", "#f6f1e9",
];

fn single_title(kind: Kind) -> String {
    match kind {
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed => tr("Media properties").into_owned(),
        Kind::Text | Kind::Note => tr("Text properties").into_owned(),
        Kind::Rectangle => tr("Rectangle properties").into_owned(),
        Kind::Ellipse => tr("Ellipse properties").into_owned(),
        Kind::Path => tr("Drawing properties").into_owned(),
        Kind::Connector => tr("Connector properties").into_owned(),
        Kind::Frame => tr("Frame properties").into_owned(),
        Kind::Page => tr("Page properties").into_owned(),
        Kind::Swatch => tr("Swatch properties").into_owned(),
        Kind::Chip => tr("Tag properties").into_owned(),
        Kind::Sticker => tr("Sticker properties").into_owned(),
        Kind::Table => tr("Table properties").into_owned(),
    }
}

fn num_field(id: &str, label: &str, value: String, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::Field {
            label: label.into(),
            value,
            placeholder: String::new(),
            max_len: 16,
            error: String::new(),
            disabled,
        },
    )
}

fn build_single(core: &Core, node: &BoardNode, read_only: bool) -> Node {
    let locked = node.locked || read_only;
    if matches!(node.kind, Kind::Text | Kind::Note) { return build_text(core, node, locked); }
    let is_media = matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video);
    let is_playable = matches!(node.kind, Kind::Video | Kind::Gif | Kind::Embed);
    let mut children = vec![Node::leaf(
        "properties:title",
        Widget::Text { text: single_title(node.kind), tone: Tone::Normal },
    )];

    if matches!(
        node.kind,
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed | Kind::Frame | Kind::Page | Kind::Table | Kind::Swatch
    ) {
        let label = if matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed) {
            tr("Name and alt text")
        } else {
            tr("Label")
        };
        children.push(Node::leaf(
            "properties:name",
            Widget::Field {
                label: label.into_owned(),
                value: node.name.clone(),
                placeholder: String::new(),
                max_len: 120,
                error: String::new(),
                disabled: locked,
            },
        ));
    }

    children.push(Node::with(
        "properties:geometry",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            num_field("properties:x", "X", node.x.round().to_string(), locked),
            num_field("properties:y", "Y", node.y.round().to_string(), locked),
            // A connector's box follows its endpoints: no handles on the canvas, no W/H here.
            num_field("properties:width", "W", node.width.round().to_string(), locked || node.kind == Kind::Connector),
            num_field("properties:height", "H", node.height.round().to_string(), locked || node.kind == Kind::Connector),
        ],
    ));

    let is_markup = matches!(node.kind, Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Connector);
    if node.kind == Kind::Rectangle {
        match markup::resolved_shape(node) {
            ShapeKind::RoundedRect => {
                let r = node.corner_radius.unwrap_or(markup::DEFAULT_CORNER_RADIUS);
                children.push(Node::leaf(
                    "properties:corner-radius",
                    Widget::Stepper {
                        label: tr("Corner radius").into_owned(),
                        value: format_num(r),
                        can_decrease: !locked && r > 0.,
                        can_increase: !locked && r < 2048.,
                        options: Vec::new(),
                    },
                ));
            }
            ShapeKind::Star => {
                let pts = node.shape_points.unwrap_or(markup::DEFAULT_STAR_POINTS).clamp(3, 24);
                let ratio = node.shape_ratio.unwrap_or(markup::DEFAULT_STAR_RATIO).clamp(0.1, 0.9);
                children.push(Node::leaf(
                    "properties:shape-points",
                    Widget::Stepper {
                        label: tr("Points").into_owned(),
                        value: pts.to_string(),
                        can_decrease: !locked && pts > 3,
                        can_increase: !locked && pts < 24,
                        options: Vec::new(),
                    },
                ));
                children.push(Node::leaf(
                    "properties:shape-ratio",
                    Widget::Slider {
                        label: tr("Inner radius").into_owned(),
                        value: (ratio * 100.) as f32,
                        min: 10.,
                        max: 90.,
                        display: format!("{}%", (ratio * 100.).round()),
                        disabled: locked,
                    },
                ));
            }
            ShapeKind::Polygon => {
                let pts = node.shape_points.unwrap_or(markup::DEFAULT_POLYGON_POINTS).clamp(3, 24);
                children.push(Node::leaf(
                    "properties:shape-points",
                    Widget::Stepper {
                        label: tr("Points").into_owned(),
                        value: pts.to_string(),
                        can_decrease: !locked && pts > 3,
                        can_increase: !locked && pts < 24,
                        options: Vec::new(),
                    },
                ));
            }
            _ => {}
        }
    }

    if is_markup {
        children.push(Node::leaf(
            "properties:stroke-style",
            Widget::Select {
                label: tr("Line style").into_owned(),
                options: stroke_style_choices(),
                value: crate::panels::selection::stroke_style_key(node.stroke_style).into(),
            },
        ));
        children.push(Node::with(
            "properties:stroke-row",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    "properties:stroke",
                    Widget::Colors {
                        compact: false,
                        label: tr("Stroke colour").into_owned(),
                        swatches: palette(),
                        value: node.stroke.clone(),
                        clearable: false,
                        hex_input: true,
                        spectrum: Some(core.color_pickers.spectrum("properties:stroke", &node.stroke)),
                        error: String::new(),
                    },
                ),
                num_field("properties:stroke-width", &tr("Width"), format_num(node.stroke_width), locked),
            ],
        ));
        if matches!(node.kind, Kind::Rectangle | Kind::Ellipse) {
            let fill_val = if node.fill == "transparent" { String::new() } else { node.fill.clone() };
            children.push(Node::leaf(
                "properties:fill",
                Widget::Colors {
                    compact: false,
                    label: tr("Shape fill").into_owned(),
                    swatches: palette(),
                    value: fill_val.clone(),
                    clearable: true,
                    hex_input: true,
                    spectrum: Some(core.color_pickers.spectrum("properties:fill", &fill_val)),
                    error: String::new(),
                },
            ));
        }
        children.push(Node::leaf(
            "properties:shadow",
            Widget::Toggle {
                label: tr("Shadow").into_owned(),
                value: node.shadow,
                disabled: locked,
            },
        ));
    }

    if node.has_heads() {
        let heads = node.heads();
        children.push(Node::with(
            "properties:heads",
            Widget::Row { gap: theme::SPACE_8 },
            [("properties:start-head", tr("Line start"), heads[0]), ("properties:end-head", tr("Line end"), heads[1])]
                .into_iter()
                .map(|(id, label, value)| Node::leaf(id, Widget::Select { label: label.into_owned(), options: line_end_choices(), value: value.key().into() }))
                .collect(),
        ));
    }

    if is_media || is_playable {
        children.push(Node::leaf(
            "properties:ratio",
            Widget::Toggle {
                label: tr("Keep aspect ratio").into_owned(),
                value: !node.free_ratio,
                disabled: locked,
            },
        ));
    }

    if is_media
        && let Some((aw, ah)) = raw_dims(core, node)
        && aw > 0.
        && ah > 0.
    {
        let crop = node.crop.unwrap_or([0., 0., 1., 1.]);
        let sx = (node.width / (aw * crop[2].max(0.001)) * 100.).round();
        let sy = (node.height / (ah * crop[3].max(0.001)) * 100.).round();
        children.push(Node::with(
            "properties:metrics",
            Widget::Stack { gap: theme::SPACE_4 },
            vec![
                Node::with(
                    "properties:metrics:pixels",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        Node::leaf("properties:metrics:pixels:k", Widget::Text {
                            text: tr("Source pixels").into_owned(),
                            tone: Tone::Muted,
                        }),
                        Node::leaf("properties:metrics:pixels:v", Widget::Text {
                            text: format!("{} × {}", aw.round(), ah.round()),
                            tone: Tone::Normal,
                        }),
                    ],
                ),
                Node::with(
                    "properties:metrics:scale",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        Node::leaf("properties:metrics:scale:k", Widget::Text {
                            text: tr("Placed scale").into_owned(),
                            tone: Tone::Muted,
                        }),
                        Node::leaf("properties:metrics:scale:v", Widget::Text {
                            text: format!("{sx}% × {sy}%"),
                            tone: Tone::Normal,
                        }),
                    ],
                ),
            ],
        ));
    }

    children.push(Node::leaf("properties:sep-adv", Widget::Divider));
    let adv_open = core.setting_drafts.get(ADV_OPEN_KEY).map(String::as_str) != Some("closed");
    children.push(Node::leaf(
        "properties:advanced:toggle",
        Widget::ActionButton {
            label: tr("Advanced").into_owned(),
            icon: Some(if adv_open { "chevron-down.svg" } else { "chevron-right.svg" }.into()),
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled: false,
        },
    ));

    if adv_open {
        children.push(Node::leaf(
            "properties:angle",
            Widget::Slider {
                label: tr("Angle").into_owned(),
                value: node.rotation as f32,
                min: -180.,
                max: 180.,
                display: format!("{}°", node.rotation.round()),
                disabled: locked,
            },
        ));
        children.push(Node::leaf(
            "properties:opacity",
            Widget::Slider {
                label: tr("Opacity").into_owned(),
                value: (node.opacity * 100.) as f32,
                min: 0.,
                max: 100.,
                display: format!("{}%", (node.opacity * 100.).round()),
                disabled: locked,
            },
        ));
        if !is_markup {
            children.push(Node::leaf(
                "properties:fill",
                Widget::Colors {
                    compact: false,
                    label: tr("Frame fill swatches").into_owned(),
                    swatches: frame_swatches(),
                    value: node.fill.clone(),
                    clearable: false,
                    hex_input: false,
                    spectrum: None,
                    error: String::new(),
                },
            ));
            children.push(Node::with(
                "properties:stroke-row",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "properties:stroke",
                        Widget::Colors {
                            compact: false,
                            label: tr("Stroke colour").into_owned(),
                            swatches: palette(),
                            value: node.stroke.clone(),
                            clearable: false,
                            hex_input: true,
                            spectrum: Some(core.color_pickers.spectrum("properties:stroke", &node.stroke)),
                            error: String::new(),
                        },
                    ),
                    num_field("properties:stroke-width", &tr("Width"), format_num(node.stroke_width), locked),
                ],
            ));
        }
    }

    if is_media || is_playable {
        children.push(Node::leaf("properties:sep-media", Widget::Divider));
    }
    if is_playable {
        let playing = core.media.playback.get(&node.id).is_some_and(|p| p.playing);
        children.push(Node::with(
            "properties:media-play",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    "properties:play",
                    Widget::ActionButton {
                        label: if playing { tr("Pause video") } else { tr("Play video") }.into_owned(),
                        icon: Some(if playing { "pause.svg" } else { "play-filled.svg" }.into()),
                        shortcut: None,
                        kind: ButtonKind::Gold,
                        disabled: false,
                    },
                ),
                Node::leaf(
                    "properties:open-player",
                    Widget::ActionButton {
                        label: tr("Open player").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: false,
                    },
                ),
            ],
        ));
    }
    if is_media {
        children.push(Node::with(
            "properties:media-actions",
            Widget::Row { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    "properties:flip-h",
                    Widget::IconButton {
                        icon: "flip-horizontal.svg".into(),
                        tooltip: tr("Flip horizontally").into_owned(),
                        selected: node.flip_x,
                        disabled: locked,
                    },
                ),
                Node::leaf(
                    "properties:flip-v",
                    Widget::IconButton {
                        icon: "flip-vertical.svg".into(),
                        tooltip: tr("Flip vertically").into_owned(),
                        selected: node.flip_y,
                        disabled: locked,
                    },
                ),
                Node::leaf(
                    "properties:grayscale",
                    Widget::ActionButton {
                        label: tr("Grayscale").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: if node.grayscale { ButtonKind::GoldSoft } else { ButtonKind::Surface },
                        disabled: locked,
                    },
                ),
                Node::leaf(
                    "properties:pixel-sharp",
                    Widget::IconButton {
                        icon: "pixel-sharp.svg".into(),
                        tooltip: tr("Pixel-art sharp").into_owned(),
                        selected: node.nearest,
                        disabled: locked,
                    },
                ),
            ],
        ));

        children.push(Node::leaf("properties:sep-crop", Widget::Divider));
        let crop = node.crop.unwrap_or([0., 0., 1., 1.]);
        children.push(Node::with(
            "properties:crop:head",
            Widget::Row { gap: theme::SPACE_6 },
            vec![
                Node::leaf("properties:crop:title", Widget::Text { text: tr("Crop image").into_owned(), tone: Tone::Normal }),
                Node::leaf(
                    "properties:reset-crop",
                    Widget::ActionButton {
                        label: tr("Reset crop").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: locked,
                    },
                ),
            ],
        ));
        children.push(Node::with(
            "properties:crop:grid",
            Widget::Row { gap: theme::SPACE_6 },
            ["L", "T", "W", "H"]
                .into_iter()
                .enumerate()
                .map(|(i, lbl)| {
                    num_field(
                        &format!("properties:crop:{i}"),
                        lbl,
                        format!("{}%", (crop[i] * 100.).round()),
                        locked,
                    )
                })
                .collect(),
        ));
    }

    if node.kind == Kind::Image && core.caps.edit {
        children.push(super::selection::adjust_control(core, node, ADJUST_ID));
    }

    if (is_media || is_playable) && core.caps.allows(Action::ReplaceMedia) {
        children.push(Node::leaf(
            "properties:replace",
            Widget::ActionButton {
                label: tr("Replace media").into_owned(),
                icon: Some("replace-media.svg".into()),
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: locked,
            },
        ));
    }

    if core.canvas_first() {
        children.extend(table_chip_section(node, locked));
    }
    // Canvas-first has no floating bar: the source link and Annotate it carried live here.
    if core.canvas_first() && matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed) {
        children.push(Node::leaf(
            "properties:link",
            Widget::Field {
                label: tr("Source link").into_owned(),
                value: node.url.clone().unwrap_or_default(),
                placeholder: "https://example.com".into(),
                max_len: 2048,
                error: core.setting_errors.get(":sel:link").cloned().unwrap_or_default(),
                disabled: locked,
            },
        ));
        if transform::is_image(node) {
            children.push(Node::leaf(
                "properties:annotate",
                Widget::Button {
                    label: tr("Annotate image").into_owned(),
                    icon: Some("tool-draw.svg".into()),
                    shortcut: None,
                    selected: core.tool == crate::tool::Tool::Draw,
                    disabled: locked,
                    danger: false,
                    swatch: None,
                },
            ));
        }
    }

    if let Some(url) = &node.url
        && crate::text::validate_link_target(url).is_ok()
    {
        children.push(Node::leaf(
            "properties:source",
            Widget::Button {
                label: tr("Open source URL").into_owned(),
                icon: Some("external-link.svg".into()),
                shortcut: None,
                selected: false,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
    }

    Node::with("properties", Widget::Stack { gap: theme::SPACE_11 }, children)
}

fn build_multi(core: &Core, items: &[&BoardNode], read_only: bool) -> Node {
    let all_locked = read_only || items.iter().all(|n| n.locked);
    let active_arrange = core.setting_drafts.get(LAST_ARRANGE_KEY).map(String::as_str);
    let active_h = core.setting_drafts.get(LAST_ALIGN_H_KEY).map(String::as_str);
    let active_v = core.setting_drafts.get(LAST_ALIGN_V_KEY).map(String::as_str);

    let align_buttons = [
        ("properties:align:left", "align-left.svg", tr("Align left"), active_h == Some("left")),
        ("properties:align:center-h", "align-center-h.svg", tr("Centre horizontally"), active_h == Some("center-h")),
        ("properties:align:right", "align-right.svg", tr("Align right"), active_h == Some("right")),
        ("properties:align:dist-h", "distribute-h.svg", tr("Distribute horizontally"), active_h == Some("dist-h")),
        ("properties:align:top", "align-top.svg", tr("Align top"), active_v == Some("top")),
        ("properties:align:center-v", "align-center-v.svg", tr("Centre vertically"), active_v == Some("center-v")),
        ("properties:align:bottom", "align-bottom.svg", tr("Align bottom"), active_v == Some("bottom")),
        ("properties:align:dist-v", "distribute-v.svg", tr("Distribute vertically"), active_v == Some("dist-v")),
    ]
    .into_iter()
    .map(|(id, icon, tooltip, selected)| {
        Node::leaf(
            id,
            Widget::IconButton {
                icon: icon.into(),
                tooltip: tooltip.into_owned(),
                selected,
                disabled: all_locked,
            },
        )
    })
    .collect();

    let arrange_buttons = [
        ("properties:pack", "arrange-pack.svg", tr("Pack"), "pack"),
        ("properties:grid", "arrange-grid.svg", tr("Grid"), "grid"),
        ("properties:row", "arrange-row.svg", tr("Row"), "row"),
        ("properties:column", "arrange-column.svg", tr("Column"), "column"),
    ]
    .into_iter()
    .map(|(id, icon, label, key)| {
        Node::leaf(
            id,
            Widget::ActionButton {
                label: label.into_owned(),
                icon: Some(icon.into()),
                shortcut: None,
                kind: if active_arrange == Some(key) { ButtonKind::GoldSoft } else { ButtonKind::Surface },
                disabled: all_locked,
            },
        )
    })
    .collect();

    Node::with(
        "properties",
        Widget::Stack { gap: 0. },
        vec![
            Node::leaf(
                "properties:title",
                Widget::Text { text: trf("{count} selected", &[("count", &items.len().to_string())]), tone: Tone::Normal },
            ),
            Node::with(
                "properties:sec:align",
                Widget::Group { title: tr("Align & distribute").into_owned() },
                vec![Node::with("properties:align-grid", Widget::Row { gap: theme::SPACE_4 }, align_buttons)],
            ),
            Node::with(
                "properties:sec:arrange",
                Widget::Group { title: tr("Arrange").into_owned() },
                vec![
                    Node::with("properties:arrange-grid", Widget::Row { gap: theme::SPACE_6 }, arrange_buttons),
                    Node::leaf(
                        "properties:fit",
                        Widget::ActionButton {
                            label: tr("Smart fit").into_owned(),
                            icon: Some("arrange-fit.svg".into()),
                            shortcut: None,
                            kind: if active_arrange == Some("fit") { ButtonKind::GoldSoft } else { ButtonKind::Surface },
                            disabled: all_locked,
                        },
                    ),
                    Node::leaf(
                        "properties:justify",
                        Widget::ActionButton {
                            label: tr("Justified rows").into_owned(),
                            icon: Some("arrange-justify.svg".into()),
                            shortcut: None,
                            kind: if active_arrange == Some("justify") { ButtonKind::GoldSoft } else { ButtonKind::Surface },
                            disabled: all_locked,
                        },
                    ),
                    Node::leaf(
                        "properties:reset-transform",
                        Widget::ActionButton {
                            label: tr("Reset transform").into_owned(),
                            icon: Some("reset.svg".into()),
                            shortcut: None,
                            kind: ButtonKind::Surface,
                            disabled: all_locked,
                        },
                    ),
                ],
            ),
            Node::with(
                "properties:sec:modes",
                Widget::Group { title: tr("Canvas view modes").into_owned() },
                vec![
                    Node::leaf(
                        "properties:mode:snap",
                        Widget::Toggle {
                            label: tr("Snap to grid").into_owned(),
                            value: modes::setting(core, "snap"),
                            disabled: false,
                        },
                    ),
                    Node::leaf(
                        "properties:mode:gray",
                        Widget::Toggle {
                            label: tr("Canvas grayscale").into_owned(),
                            value: modes::setting(core, "canvasGray"),
                            disabled: false,
                        },
                    ),
                    Node::leaf(
                        "properties:mode:lock-cam",
                        Widget::Toggle {
                            label: tr("Lock canvas camera").into_owned(),
                            value: modes::setting(core, "canvasLocked"),
                            disabled: false,
                        },
                    ),
                ],
            ),
        ],
    )
}

/// Build the properties inspector when at least one item is selected.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::Properties) || !core.caps.allows(Action::OpenProperties) {
        return None;
    }
    let board = core.board.as_ref()?;
    let items: Vec<_> = core.selection.iter().filter_map(|id| board.get(id)).collect();
    if items.is_empty() {
        return None;
    }
    let read_only = sync::read_only(core);
    let mut tree = if items.len() == 1 {
        build_single(core, items[0], read_only)
    } else {
        build_multi(core, &items, read_only)
    };
    if core.canvas_first() {
        tree.children.extend(group_section(core, read_only));
    }
    Some(tree)
}

/// Table row/column/header edits and the chip tag, which only the floating bar offered.
fn table_chip_section(node: &BoardNode, locked: bool) -> Option<Node> {
    let button = |id: &str, label: String, icon: &str, selected: bool, disabled: bool| {
        Node::leaf(id, Widget::Button {
            label, icon: Some(icon.into()), shortcut: None, selected, disabled, danger: false, swatch: None,
        })
    };
    match node.kind {
        Kind::Table => {
            let (hdr_row, hdr_col, rows, cols) = node.table.as_ref()
                .map_or((false, false, 0, 0), |t| (t.header_row, t.header_col, t.rows.len(), t.columns.len()));
            Some(Node::with("properties:table", Widget::Stack { gap: theme::SPACE_6 }, vec![
                button("properties:table:header-row", tr("Header row").into_owned(), "table-header-row.svg", hdr_row, locked),
                button("properties:table:header-col", tr("Header column").into_owned(), "table-header-col.svg", hdr_col, locked),
                button("properties:table:add-row", tr("Add row below").into_owned(), "table-add-row.svg", false, locked),
                button("properties:table:del-row", tr("Remove row").into_owned(), "table-del-row.svg", false, locked || rows < 2),
                button("properties:table:add-col", tr("Add column right").into_owned(), "table-add-col.svg", false, locked),
                button("properties:table:del-col", tr("Remove column").into_owned(), "table-del-col.svg", false, locked || cols < 2),
            ]))
        }
        Kind::Chip => Some(Node::with("properties:chip", Widget::Stack { gap: theme::SPACE_6 }, vec![
            Node::leaf("properties:chip-text", Widget::Field {
                label: tr("Tag").into_owned(), value: node.text.clone(), placeholder: tr("#tag").into_owned(),
                max_len: 120, error: String::new(), disabled: locked,
            }),
            button("properties:chip-highlight", tr("Highlight").into_owned(), "sliders.svg", node.fill.eq_ignore_ascii_case(super::selection::CHIP_HIGHLIGHT), locked),
        ])),
        _ => None,
    }
}

/// Canvas-first chrome has no floating bar, so the group controls it used to carry live here: background
/// fill, lock and zoom into the group.
fn group_section(core: &Core, read_only: bool) -> Option<Node> {
    let group = core.fill_picker_group()?;
    let locked = core.selection.iter().filter_map(|id| core.board.as_ref()?.get(id)).any(|n| n.locked);
    let lock_label = if locked { tr("Unlock") } else { tr("Lock") };
    Some(Node::with(
        "properties:group",
        Widget::Stack { gap: theme::SPACE_6 },
        vec![
            Node::leaf("properties:group:title", Widget::Text { text: tr("Group").into_owned(), tone: Tone::Muted }),
            crate::panels::selection::group_fill_control(core, &group),
            Node::leaf("properties:group:lock", Widget::Button {
                label: lock_label.into_owned(),
                icon: Some(if locked { "unlock.svg" } else { "lock.svg" }.into()),
                shortcut: None,
                selected: locked,
                disabled: read_only,
                danger: false,
                swatch: None,
            }),
            Node::leaf("properties:group:zoom", Widget::Button {
                label: tr("Zoom into group").into_owned(),
                icon: Some("fit-all.svg".into()),
                shortcut: None,
                selected: false,
                disabled: false,
                danger: false,
                swatch: None,
            }),
        ],
    ))
}

fn line_end_choices() -> Vec<Choice> {
    LineEnd::ALL.into_iter().map(|e| {
        let label = match e { LineEnd::None => tr("None"), LineEnd::Arrow => tr("Arrow"), LineEnd::Dot => tr("Dot"), LineEnd::Bar => tr("Bar") };
        Choice { value: e.key().into(), label: label.into_owned(), icon: None }
    }).collect()
}

fn stroke_style_choices() -> Vec<Choice> {
    [
        (StrokeStyle::Solid, tr("Solid")),
        (StrokeStyle::Dashed, tr("Dashed")),
        (StrokeStyle::Dotted, tr("Dotted")),
        (StrokeStyle::Sketchy, tr("Sketchy")),
    ]
    .into_iter()
    .map(|(s, label)| Choice {
        value: crate::panels::selection::stroke_style_key(s).into(),
        label: label.into_owned(),
        icon: None,
    })
    .collect()
}

fn format_num(value: f64) -> String {
    let rounded = (value * 100.).round() / 100.;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{rounded}")
    }
}

fn frame_swatches() -> Vec<Choice> {
    FRAME_SWATCHES
        .into_iter()
        .map(|c| Choice { value: c.into(), label: trf("Fill {color}", &[("color", c)]), icon: None })
        .collect()
}

fn palette() -> Vec<Choice> {
    crate::panels::selection::PALETTE
        .into_iter()
        .map(|c| Choice { value: c.into(), label: c.into(), icon: None })
        .collect()
}

/// Apply an inspector edit as one board command.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if id.starts_with("sel:color:group") {
        return crate::panels::selection::handle_group_fill(core, id, value);
    }
    if matches!(id, "properties:group:lock" | "properties:group:zoom") && matches!(value, Value::Click) {
        let action = if id.ends_with("lock") { Action::ToggleLock } else { Action::EditText };
        let state = core.ui_state(false, false);
        return core.dispatch(crate::Event::Run(action), &state);
    }
    if matches!(id, "properties" | "properties:close") && matches!(value, Value::Click) {
        if core.dialog == Some(Panel::Properties) {
            core.dialog = None;
            if core.popover_id() == Some("properties:adjust:popover") {
                core.popover = None;
            }
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if id == "properties:advanced:toggle" && matches!(value, Value::Click) {
        let is_closed = core.setting_drafts.get(ADV_OPEN_KEY).map(String::as_str) == Some("closed");
        if is_closed {
            core.setting_drafts.remove(ADV_OPEN_KEY);
        } else {
            core.setting_drafts.insert(ADV_OPEN_KEY.into(), "closed".into());
        }
        return vec![Effect::View];
    }
    if matches!(id, "properties:mode:snap" | "properties:mode:gray" | "properties:mode:lock-cam")
        && matches!(value, Value::Bool(_) | Value::Click)
    {
        let action = match id {
            "properties:mode:snap" => Action::SnapToGrid,
            "properties:mode:gray" => Action::CanvasGrayscale,
            _ => Action::LockCamera,
        };
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(action), &state);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    let ids = core.selection.clone();
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let Some(first) = ids.first().and_then(|id| board.get(id)).cloned() else { return Vec::new() };
    if id == ADJUST_ID || id.starts_with("properties:adjust:") {
        // A slider/handle release may arrive after the inspector sheet closed mid-drag; it still has to
        // settle the Adjust Color preview instead of being dropped with the closed dialog.
        let stale_control = matches!(value, Value::Click)
            && id.starts_with("properties:adjust:")
            && id != "properties:adjust:popover";
        if ids.len() == 1 && (core.dialog == Some(Panel::Properties) || stale_control) {
            return super::selection::handle_adjust(core, &first, ADJUST_ID, id, value);
        }
        return Vec::new();
    }
    if core.canvas_first() && id == "properties:chip-highlight" && matches!(value, Value::Click)
        && ids.len() == 1 && first.kind == Kind::Chip && !first.locked && !sync::read_only(core)
    {
        let next = if first.fill.eq_ignore_ascii_case(super::selection::CHIP_HIGHLIGHT) {
            "#e2eaff"
        } else {
            super::selection::CHIP_HIGHLIGHT
        };
        return super::selection::handle(core, "sel:color:tag", Value::Text(next.into()));
    }
    if core.canvas_first() && !sync::read_only(core) && !first.locked && ids.len() == 1
        && (id.starts_with("properties:table:") || id.starts_with("properties:chip-"))
    {
        // The floating bar's own handlers do the edit; same item, same command.
        return super::selection::handle(core, &id.replacen("properties:", "sel:", 1), value);
    }
    match (id, value) {
        ("properties:link", Value::Text(raw)) if core.canvas_first() && !sync::read_only(core) && !first.locked => {
            super::selection::save_attach_link(core, &first, &raw)
        }
        ("properties:annotate", Value::Click) if core.canvas_first() && !sync::read_only(core) && !first.locked => {
            let next = if core.tool == crate::tool::Tool::Draw { crate::tool::Tool::Select } else { crate::tool::Tool::Draw };
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Tool(next)), &state)
        }
        ("properties:text:align", Value::Text(v)) => v.parse::<u8>().ok().map_or_else(Vec::new, |a| edit_all(core, &ids, Edit::Align(a))),
        ("properties:text:clear-highlight", Value::Click) => {
            core.color_pickers.sync_external("properties:text:highlight", "");
            edit_all(core, &ids, Edit::Highlight(None))
        }
        ("properties:text:highlight", Value::Text(v)) => {
            core.color_pickers.sync_external("properties:text:highlight", &v);
            edit_all(core, &ids, Edit::Highlight(if v.is_empty() { None } else { Some(v) }))
        }
        (other, val) if other.starts_with("properties:text:highlight:") => {
            let current = first.text_format.as_ref().and_then(|f| f.runs.iter().find_map(|r| r.highlight.clone())).unwrap_or_default();
            match core.color_pickers.handle_event("properties:text:highlight", other, &val, &current, true) {
                Some(crate::color::PickerAction::Preview(hex)) => {
                    let mut effects = preview(core, &ids, |n| {
                        let mut x = n.clone();
                        edit::apply(&mut x, &Edit::Highlight(Some(hex.clone())));
                        x
                    });
                    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
                    effects
                }
                Some(crate::color::PickerAction::Commit(hex)) => {
                    edit_all(core, &ids, Edit::Highlight(if hex.is_empty() { None } else { Some(hex) }))
                }
                Some(crate::color::PickerAction::EndDrag) => commit_preview_highlight(core, &ids),
                Some(crate::color::PickerAction::InvalidHex(_)) | None => Vec::new(),
            }
        }
        ("properties:text:paper", Value::Text(v)) => edit_all(core, &ids, Edit::BoxFill(v)),
        ("properties:text:font", Value::Text(v)) => put_field(core, &ids, |n| {
            let mut next = n.clone();
            edit::map_runs(&mut next, |r| r.font = v.clone());
            crate::text::fit(&mut next);
            next
        }),
        ("properties:text:line-height", Value::Text(v)) => {
            let cleaned = v.trim().trim_end_matches(['x', 'X']).trim();
            let Ok(lh) = cleaned.parse::<f64>() else { return Vec::new() };
            if !lh.is_finite() || lh <= 0. {
                return Vec::new();
            }
            edit_all(core, &ids, Edit::LineHeight(lh))
        }
        ("properties:text:para-top" | "properties:text:para-bottom", Value::Text(v)) => {
            let cleaned = v.trim().trim_end_matches("px").trim();
            let Ok(px) = cleaned.parse::<f64>() else { return Vec::new() };
            if !px.is_finite() || px < 0. {
                return Vec::new();
            }
            let edit = if id.ends_with("para-top") {
                Edit::ParaSpacing { top: Some(px), bottom: None }
            } else {
                Edit::ParaSpacing { top: None, bottom: Some(px) }
            };
            edit_all(core, &ids, edit)
        }
        ("properties:text:compact", Value::Text(v)) => {
            let compact = match v.as_str() {
                "compact" => true,
                "comfortable" => false,
                _ => return Vec::new(),
            };
            edit_all(core, &ids, Edit::Compact(compact))
        }
        ("properties:text:pad-x" | "properties:text:pad-y", Value::Text(v)) => {
            let cleaned = v.trim().trim_end_matches("px").trim();
            let Ok(amount) = cleaned.parse::<f64>() else { return Vec::new() };
            if !amount.is_finite() || amount < 0. { return Vec::new() }
            put_field(core, &ids, |n| {
                let mut next = n.clone();
                let format = edit::ensure_format(&mut next);
                format.padding[usize::from(id.ends_with("pad-y"))] = amount;
                crate::text::fit(&mut next);
                next
            })
        }
        ("properties:text:screen-size", Value::Bool(v)) => {
            // Switching keeps the note exactly where and how big it is on screen right now.
            let zoom = core.camera.zoom;
            put_field(core, &ids, |n| {
                if v { let mut next = n.clone(); next.keep_screen_size = true; crate::text::from_screen(next, zoom) }
                else { let mut next = crate::text::on_screen(n, zoom).into_owned(); next.keep_screen_size = false; next }
            })
        }
        ("properties:text:rounded", Value::Bool(v)) => put_field(core, &ids, |n| { let mut next = n.clone(); next.rounded = v; next }),
        ("properties:text:outline", Value::Bool(v)) => put_field(core, &ids, |n| { let mut next = n.clone(); next.stroke_width = if v { theme::NOTE_OUTLINE_W } else { 0. }; next.stroke = theme::NOTE_INK_HEX.into(); next }),
        ("properties:text:background", Value::Bool(v)) => edit_all(core, &ids, Edit::BoxFill(if v { theme::NOTE_PAPERS[0].0 } else { "transparent" }.into())),
        ("properties:text:style", Value::Text(v)) => put_field(core, &ids, |n| { let mut next = n.clone(); next.kind = if v == "sticky" { Kind::Note } else { Kind::Text }; next }),
        ("properties:text:wrap", Value::Text(v)) => put_field(core, &ids, |n| { let mut next = n.clone(); next.text_box = if v == "wrap" { Some([n.width / n.text_scale, n.height / n.text_scale]) } else { None }; crate::text::fit(&mut next); next }),
        ("properties:start-head" | "properties:end-head", Value::Text(v)) => {
            let Some(end) = LineEnd::from_key(&v) else { return Vec::new() };
            let start = id == "properties:start-head";
            let lines: Vec<String> = ids.iter().filter(|i| board.get(i).is_some_and(BoardNode::has_heads)).cloned().collect();
            if lines.is_empty() {
                return Vec::new();
            }
            let [cur_start, cur_end] = first.heads();
            let (next_start, next_end) = if start { (end, cur_end) } else { (cur_start, end) };
            edit_all(core, &lines, Edit::LineHeads(next_start, next_end))
        }
        ("properties:name", Value::Text(v)) => edit_all(core, &ids, Edit::Name(v)),
        ("properties:x", Value::Text(v)) => numeric(core, &ids, "x", v),
        ("properties:y", Value::Text(v)) => numeric(core, &ids, "y", v),
        ("properties:width", Value::Text(v)) => numeric(core, &ids, "width", v),
        ("properties:height", Value::Text(v)) => numeric(core, &ids, "height", v),
        ("properties:ratio", Value::Bool(v)) => edit_all(core, &ids, Edit::FreeRatio(!v)),
        ("properties:ratio", Value::Click) => edit_all(core, &ids, Edit::FreeRatio(!first.free_ratio)),
        ("properties:replace", Value::Click)
            if core.caps.allows(Action::ReplaceMedia) && !sync::read_only(core) && !first.locked =>
        {
            media::start_replace(core)
        }
        ("properties:angle", Value::Number(v)) => preview(core, &ids, |n| transform::rotate(n, v - n.rotation, false)),
        ("properties:opacity", Value::Number(v)) => preview(core, &ids, |n| {
            let mut x = n.clone();
            x.opacity = (v / 100.).clamp(0., 1.);
            x
        }),
        ("properties:angle" | "properties:opacity", Value::Click) => commit_preview(core, &ids),
        ("properties:fill", Value::Text(v)) => {
            let trimmed = v.trim();
            let next = if trimmed.is_empty() { "transparent".into() } else { trimmed.to_owned() };
            core.color_pickers.sync_external("properties:fill", if next == "transparent" { "" } else { &next });
            edit_all(core, &ids, Edit::Color(ColorTarget::ShapeFill, next))
        }
        (other, val) if other.starts_with("properties:fill:") => {
            let current = if first.fill == "transparent" { "" } else { first.fill.as_str() };
            match core.color_pickers.handle_event("properties:fill", other, &val, current, true) {
                Some(crate::color::PickerAction::Preview(hex)) => {
                    let next = if hex.is_empty() { "transparent".into() } else { hex };
                    let mut effects = preview(core, &ids, |n| {
                        let mut x = n.clone();
                        edit::apply(&mut x, &Edit::Color(ColorTarget::ShapeFill, next.clone()));
                        x
                    });
                    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
                    effects
                }
                Some(crate::color::PickerAction::Commit(hex)) => {
                    let next = if hex.is_empty() { "transparent".into() } else { hex };
                    edit_all(core, &ids, Edit::Color(ColorTarget::ShapeFill, next))
                }
                Some(crate::color::PickerAction::EndDrag) => {
                    commit_preview_color(core, &ids, ColorTarget::ShapeFill)
                }
                Some(crate::color::PickerAction::InvalidHex(_)) | None => Vec::new(),
            }
        }
        ("properties:stroke", Value::Text(v)) => {
            core.color_pickers.sync_external("properties:stroke", &v);
            edit_all(core, &ids, Edit::Color(ColorTarget::StrokeColor, v))
        }
        (other, val) if other.starts_with("properties:stroke:") => {
            let current = if first.stroke == "transparent" { "" } else { first.stroke.as_str() };
            match core.color_pickers.handle_event("properties:stroke", other, &val, current, false) {
                Some(crate::color::PickerAction::Preview(hex)) => {
                    let mut effects = preview(core, &ids, |n| {
                        let mut x = n.clone();
                        edit::apply(&mut x, &Edit::Color(ColorTarget::StrokeColor, hex.clone()));
                        x
                    });
                    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
                    effects
                }
                Some(crate::color::PickerAction::Commit(hex)) => {
                    edit_all(core, &ids, Edit::Color(ColorTarget::StrokeColor, hex))
                }
                Some(crate::color::PickerAction::EndDrag) => {
                    commit_preview_color(core, &ids, ColorTarget::StrokeColor)
                }
                Some(crate::color::PickerAction::InvalidHex(_)) | None => Vec::new(),
            }
        }
        ("properties:stroke-width", Value::Text(v)) => {
            let cleaned = v.trim().trim_end_matches("px").trim_end_matches("pt").trim();
            let Ok(parsed) = cleaned.parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            let clamped = ((parsed * 100.).round() / 100.).clamp(0., 256.);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::StrokeWidth(clamped)), &state)
        }
        ("properties:stroke-style", Value::Text(v)) => {
            let Some(style) = crate::panels::selection::stroke_style_from_key(v.trim()) else {
                return Vec::new();
            };
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::StrokeStyle(style)), &state)
        }
        ("properties:shadow", Value::Bool(v)) => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::Shadow(v)), &state)
        }
        ("properties:shadow", Value::Click) => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::Shadow(!first.shadow)), &state)
        }
        ("properties:corner-radius", Value::Number(delta)) => {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let current = first.corner_radius.unwrap_or(markup::DEFAULT_CORNER_RADIUS);
            let next = (current + delta.signum() * 4.).clamp(0., 2048.);
            if (next - current).abs() < 1e-6 {
                return Vec::new();
            }
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::CornerRadius(next)), &state)
        }
        ("properties:corner-radius", Value::Text(v)) => {
            let cleaned = v.trim().trim_end_matches("px").trim();
            let Ok(parsed) = cleaned.parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::CornerRadius(parsed.clamp(0., 2048.))), &state)
        }
        ("properties:shape-points", Value::Number(delta)) => {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let default_pts = if markup::resolved_shape(&first) == ShapeKind::Polygon {
                markup::DEFAULT_POLYGON_POINTS
            } else {
                markup::DEFAULT_STAR_POINTS
            };
            let current = first.shape_points.unwrap_or(default_pts);
            let next = (i16::from(current) + if delta < 0. { -1 } else { 1 }).clamp(3, 24) as u8;
            if next == current {
                return Vec::new();
            }
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::ShapePoints(next)), &state)
        }
        ("properties:shape-points", Value::Text(v)) => {
            let Ok(parsed) = v.trim().parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            let next = parsed.round().clamp(3., 24.) as u8;
            let state = core.ui_state(false, false);
            core.dispatch(Event::Edit(ids, Edit::ShapePoints(next)), &state)
        }
        ("properties:shape-ratio", Value::Number(v)) => {
            if !v.is_finite() {
                return Vec::new();
            }
            let ratio = (v / 100.).clamp(0.1, 0.9);
            preview(core, &ids, |n| {
                let mut x = n.clone();
                if edit::is_compatible(&x, &Edit::ShapeRatio(ratio)) {
                    x.shape_ratio = Some(ratio);
                }
                x
            })
        }
        ("properties:shape-ratio", Value::Click) => commit_preview(core, &ids),
        ("properties:play", Value::Click) => media::toggle(core, &first.id),
        ("properties:open-player", Value::Click) => media::open(core, &first.id),
        ("properties:flip-h", Value::Click) => put_field(core, &ids, |n| transform::flip(n, true)),
        ("properties:flip-v", Value::Click) => put_field(core, &ids, |n| transform::flip(n, false)),
        ("properties:grayscale", Value::Click) => edit_all(core, &ids, Edit::Grayscale(!first.grayscale)),
        ("properties:pixel-sharp", Value::Click) => put_field(core, &ids, |n| {
            let mut x = n.clone();
            x.nearest = !first.nearest;
            x
        }),
        ("properties:reset-crop", Value::Click) => core.run_action(Action::ResetCrop),
        ("properties:reset-transform", Value::Click) => put_field(core, &ids, transform::reset_transform),
        (id, Value::Text(v)) if id.starts_with("properties:crop:") => {
            const MIN_CROP: f64 = 0.01;
            let i = id.as_bytes().last().copied().unwrap_or(b'0') as usize - b'0' as usize;
            if i >= 4 {
                return Vec::new();
            }
            let cleaned = v.trim().trim_end_matches('%').trim();
            let Ok(value) = cleaned.parse::<f64>() else { return Vec::new() };
            if !value.is_finite() {
                return Vec::new();
            }
            let frac = value / 100.;
            put_field(core, &ids, |n| {
                let mut c = n.crop.unwrap_or([0., 0., 1., 1.]);
                match i {
                    0 => {
                        let l = frac.clamp(0., 1. - MIN_CROP);
                        let w = c[2].clamp(MIN_CROP, 1. - l);
                        c[0] = l;
                        c[2] = w;
                    }
                    1 => {
                        let t = frac.clamp(0., 1. - MIN_CROP);
                        let h = c[3].clamp(MIN_CROP, 1. - t);
                        c[1] = t;
                        c[3] = h;
                    }
                    2 => {
                        let l = c[0].clamp(0., 1. - MIN_CROP);
                        let w = frac.clamp(MIN_CROP, 1. - l);
                        c[0] = l;
                        c[2] = w;
                    }
                    3 => {
                        let t = c[1].clamp(0., 1. - MIN_CROP);
                        let h = frac.clamp(MIN_CROP, 1. - t);
                        c[1] = t;
                        c[3] = h;
                    }
                    _ => {}
                }
                transform::set_crop_box(n, c)
            })
        }
        ("properties:align:left", Value::Click) => run_align(core, LAST_ALIGN_H_KEY, "left", Layout::Left),
        ("properties:align:center-h", Value::Click) => run_align(core, LAST_ALIGN_H_KEY, "center-h", Layout::CenterH),
        ("properties:align:right", Value::Click) => run_align(core, LAST_ALIGN_H_KEY, "right", Layout::Right),
        ("properties:align:dist-h", Value::Click) => run_align(core, LAST_ALIGN_H_KEY, "dist-h", Layout::DistributeH),
        ("properties:align:top", Value::Click) => run_align(core, LAST_ALIGN_V_KEY, "top", Layout::Top),
        ("properties:align:center-v", Value::Click) => run_align(core, LAST_ALIGN_V_KEY, "center-v", Layout::CenterV),
        ("properties:align:bottom", Value::Click) => run_align(core, LAST_ALIGN_V_KEY, "bottom", Layout::Bottom),
        ("properties:align:dist-v", Value::Click) => run_align(core, LAST_ALIGN_V_KEY, "dist-v", Layout::DistributeV),
        ("properties:fit", Value::Click) => run_arrange(core, "fit", Layout::Fit),
        ("properties:justify", Value::Click) => run_arrange(core, "justify", Layout::Justify),
        ("properties:pack", Value::Click) => run_arrange(core, "pack", Layout::Pack),
        ("properties:grid", Value::Click) => run_arrange(core, "grid", Layout::Grid),
        ("properties:equal:size", Value::Click) => run_arrange(core, "equal:size", Layout::Size),
        ("properties:equal:width", Value::Click) => run_arrange(core, "equal:width", Layout::Width),
        ("properties:equal:height", Value::Click) => run_arrange(core, "equal:height", Layout::Height),
        ("properties:row", Value::Click) => run_arrange(core, "row", Layout::Row),
        ("properties:column", Value::Click) => run_arrange(core, "column", Layout::Column),
        ("properties:source", Value::Click) => crate::text::open_item_link(core, &first),
        _ => Vec::new(),
    }
}

fn run_align(core: &mut Core, key: &str, name: &str, layout: Layout) -> Vec<Effect> {
    core.setting_drafts.insert(key.into(), name.into());
    let mut effects = crate::arrange::run(core, layout);
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn run_arrange(core: &mut Core, name: &str, layout: Layout) -> Vec<Effect> {
    core.setting_drafts.insert(LAST_ARRANGE_KEY.into(), name.into());
    let mut effects = crate::arrange::run(core, layout);
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn edit_all(core: &mut Core, ids: &[String], edit: Edit) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Edit(ids.to_vec(), edit), &state)
}

fn numeric(core: &mut Core, ids: &[String], field: &str, raw: String) -> Vec<Effect> {
    let cleaned = raw.trim().trim_end_matches("px").trim();
    let Ok(v) = cleaned.parse::<f64>() else { return Vec::new() };
    if !v.is_finite() {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut items: Vec<BoardNode> = ids
        .iter()
        .filter_map(|id| board.get(id))
        .filter(|n| !n.locked)
        .map(|n| {
            let mut x = n.clone();
            match field {
                "x" => x.x = v,
                "y" => x.y = v,
                // Same rule as the side handles: only a locked ratio moves the other dimension.
                "width" => x = crate::resize::set_size(n, crate::resize::Dim::Width(v)),
                "height" => x = crate::resize::set_size(n, crate::resize::Dim::Height(v)),
                "stroke_width" => x.stroke_width = v.clamp(0., 4096.),
                _ => {}
            }
            x
        })
        .collect();
    ops_put(core, items)
}

fn put_field<F: Fn(&BoardNode) -> BoardNode>(core: &mut Core, ids: &[String], f: F) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    ops_put(core, ids.iter().filter_map(|id| board.get(id)).filter(|n| !n.locked).map(f).collect())
}

/// Slider drags show a preview; the shell sends `Value::Click` on release to commit it as one undo step.
fn preview<F: Fn(&BoardNode) -> BoardNode>(core: &mut Core, ids: &[String], f: F) -> Vec<Effect> {
    let zoom = core.camera.zoom;
    let is_draft = ids.len() == 1 && core.is_draft(&ids[0]);
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let mut nodes: Vec<_> = ids.iter().filter_map(|id| board.get(id)).filter(|n| !n.locked).map(f).collect();
    if nodes.is_empty() {
        return Vec::new();
    }
    if is_draft && nodes.len() == 1 {
        let id = nodes[0].id.clone();
        board.set_draft(nodes.remove(0));
        return vec![Effect::Items { changed: vec![id], deleted: Vec::new() }];
    }
    crate::follow_connectors_at(board, &mut nodes, zoom);
    let changed = nodes.iter().map(|n| n.id.clone()).collect();
    board.preview(nodes);
    vec![Effect::Items { changed, deleted: Vec::new() }]
}

fn commit_preview(core: &mut Core, ids: &[String]) -> Vec<Effect> {
    let zoom = core.camera.zoom;
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let mut nodes: Vec<_> = ids.iter().filter_map(|id| board.get(id)).cloned().collect();
    let changed = nodes.iter().zip(ids).any(|(n, id)| board.committed(id) != Some(n));
    board.clear_preview();
    if changed {
        crate::follow_connectors_at(board, &mut nodes, zoom);
        ops_put(core, nodes)
    } else {
        Vec::new()
    }
}

fn commit_preview_color(core: &mut Core, ids: &[String], target: ColorTarget) -> Vec<Effect> {
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let nodes: Vec<_> = ids.iter().filter_map(|id| board.get(id)).cloned().collect();
    let changed = nodes.iter().zip(ids).any(|(n, id)| board.committed(id) != Some(n));
    board.clear_preview();
    if !changed {
        return Vec::new();
    }
    let committed = nodes.clone();
    let mut effects = ops_put(core, nodes);
    if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
        let compatible: Vec<BoardNode> = committed
            .into_iter()
            .filter(|n| !n.locked && edit::is_compatible(n, &Edit::Color(target, String::new())))
            .collect();
        if let Some(sample) = compatible.first() {
            let color = edit::color_for_target(sample, target);
            effects.extend(core.record_item_defaults(&compatible, &Edit::Color(target, color)));
        }
    }
    effects
}

fn commit_preview_highlight(core: &mut Core, ids: &[String]) -> Vec<Effect> {
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let nodes: Vec<_> = ids.iter().filter_map(|id| board.get(id)).cloned().collect();
    let changed = nodes.iter().zip(ids).any(|(n, id)| board.committed(id) != Some(n));
    board.clear_preview();
    if !changed {
        return Vec::new();
    }
    let committed = nodes.clone();
    let mut effects = ops_put(core, nodes);
    if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
        let compatible: Vec<BoardNode> = committed
            .into_iter()
            .filter(|n| !n.locked && edit::is_compatible(n, &Edit::Highlight(None)))
            .collect();
        if let Some(sample) = compatible.first() {
            let hi = edit::summarize_text(sample).highlight;
            effects.extend(core.record_item_defaults(&compatible, &Edit::Highlight(hi)));
        }
    }
    effects
}

fn ops_put(core: &mut Core, mut items: Vec<BoardNode>) -> Vec<Effect> {
    if items.is_empty() {
        return Vec::new();
    }
    if let Some(board) = core.board.as_ref() {
        crate::follow_connectors_at(board, &mut items, core.camera.zoom);
    }
    core.commit_board(Command::Put { items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::doc::Board;
    use crate::tool::Tool;
    use crate::ui::Panel;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn properties_slider_is_one_undo() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        item.id = "item".into();
        let mut item2 = crate::tool::place(Tool::Rectangle, [200., 0.], 1., 0).unwrap();
        item2.id = "item2".into();
        core.dispatch(
            Event::Open(Board::from_items("Board", vec![item, item2], 1).unwrap()),
            &Default::default(),
        );
        core.dialog = Some(Panel::Properties);
        core.selection = vec!["item".into()];
        let single = core.panel(Panel::Properties).unwrap();
        assert!(single.find("properties:x").is_some());
        assert!(single.find("properties:advanced:toggle").is_some());
        assert!(single.find("properties:fill").is_some());
        assert!(single.find("properties:stroke").is_some());

        for v in [80., 65., 50.] {
            core.dispatch(
                Event::Ui(Panel::Properties, "properties:opacity".into(), Value::Number(v)),
                &Default::default(),
            );
            assert!(!core.board.as_ref().is_some_and(|b| b.can_undo()));
        }
        core.dispatch(Event::Ui(Panel::Properties, "properties:opacity".into(), Value::Click), &Default::default());
        assert_eq!(core.board.as_ref().and_then(|b| b.get("item")).map(|n| n.opacity), Some(0.5));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(!core.board.as_ref().is_some_and(|b| b.can_undo()));
        assert_eq!(core.board.as_ref().and_then(|b| b.get("item")).map(|n| n.opacity), Some(1.));

        core.selection = vec!["item".into(), "item2".into()];
        let multi = core.panel(Panel::Properties).unwrap();
        assert!(multi.find("properties:align:left").is_some());
        assert!(multi.find("properties:pack").is_some());
        assert!(multi.find("properties:mode:snap").is_some());
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:mode:snap".into(), Value::Bool(true)),
            &Default::default(),
        );
        assert!(modes::setting(&core, "snap"));
    }

    #[test]
    fn line_ends_shift_line_and_one_undo_step() {
        use crate::gesture::{Button, Pointer};
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let drag = |core: &mut Core, tool: Tool, shift: bool, path: &[[f64; 2]]| {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Tool(tool)), &state);
            let p = |at| Pointer { at, button: Button::Left, shift, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None };
            core.dispatch(Event::PointerDown(p(path[0])), &core.ui_state(false, false));
            for at in &path[1..] { core.dispatch(Event::PointerMove(p(*at)), &core.ui_state(false, false)); }
            core.dispatch(Event::PointerUp(p(*path.last().unwrap())), &core.ui_state(false, false));
        };
        let find = |core: &Core, kind: Kind| core.board.as_ref().unwrap().items().into_iter().find(|n| n.kind == kind).cloned().unwrap();
        // Shift+drag with the Draw tool makes a straight two-point line that can carry heads.
        drag(&mut core, Tool::Draw, true, &[[10., 10.], [40., 80.], [90., 20.], [200., 50.]]);
        let line = find(&core, Kind::Path);
        assert_eq!(line.points.len(), 2);
        assert!(line.has_heads() && line.heads() == [LineEnd::None; 2]);
        // New connectors connect two distinct items and end in an arrow.
        let mut from = crate::tool::place(Tool::Rectangle, [300., 300.], 1., 0).unwrap();
        from.id = "c_from".into();
        let mut to = crate::tool::place(Tool::Rectangle, [700., 300.], 1., 0).unwrap();
        to.id = "c_to".into();
        core.commit_board(Command::Put { items: vec![from, to] });
        drag(&mut core, Tool::Connector, false, &[[300., 300.], [700., 300.]]);
        let conn = find(&core, Kind::Connector);
        assert_eq!(conn.heads(), [LineEnd::None, LineEnd::Arrow]);

        core.dialog = Some(Panel::Properties);
        core.selection = vec![conn.id.clone()];
        let panel = core.panel(Panel::Properties).unwrap();
        assert!(matches!(&panel.find("properties:end-head").unwrap().widget, Widget::Select { value, .. } if value == "arrow"));
        core.dispatch(Event::Ui(Panel::Properties, "properties:start-head".into(), Value::Text("dot".into())), &Default::default());
        assert_eq!(core.board.as_ref().unwrap().get(&conn.id).unwrap().heads(), [LineEnd::Dot, LineEnd::Arrow]);
        // One undo reverts the head change; the next one removes the connector it was made on.
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board.as_ref().unwrap().get(&conn.id).unwrap().heads(), [LineEnd::None, LineEnd::Arrow]);
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!(core.board.as_ref().unwrap().get(&conn.id).is_none());
        // Straight and open multi-point paths offer head controls; a closed loop path does not.
        core.dialog = Some(Panel::Properties);
        core.selection = vec![line.id.clone()];
        assert!(core.panel(Panel::Properties).unwrap().find("properties:end-head").is_some());
        drag(&mut core, Tool::Draw, false, &[[10., 400.], [40., 480.], [90., 420.]]);
        let mut open_free = core.board.as_ref().unwrap().items().into_iter().filter(|n| n.kind == Kind::Path).find(|n| n.points.len() > 2 && !n.is_closed_path()).cloned().unwrap();
        // A plain Pen stroke is variable-width ink: Properties offers no heads for it (D10).
        assert!(open_free.ink.is_some());
        core.dialog = Some(Panel::Properties);
        core.selection = vec![open_free.id.clone()];
        assert!(core.panel(Panel::Properties).unwrap().find("properties:end-head").is_none());
        // The same stroke as a constant-width (styled) path offers them.
        open_free.ink = None;
        open_free.pressures = None;
        core.commit_board(Command::Put { items: vec![open_free.clone()] });
        assert!(core.panel(Panel::Properties).unwrap().find("properties:end-head").is_some());
        drag(&mut core, Tool::Draw, false, &[[10., 400.], [40., 480.], [90., 420.], [10., 400.]]);
        // Ink is never a closed path (D10): restyle the loop as a constant-width path first.
        let mut closed_free = core.board.as_ref().unwrap().items().into_iter().filter(|n| n.kind == Kind::Path && n.ink.is_some() && n.id != open_free.id).next().cloned().unwrap();
        closed_free.ink = None;
        closed_free.pressures = None;
        core.commit_board(Command::Put { items: vec![closed_free.clone()] });
        assert!(core.board.as_ref().unwrap().get(&closed_free.id).unwrap().is_closed_path());
        core.dialog = Some(Panel::Properties);
        core.selection = vec![closed_free.id];
        assert!(core.panel(Panel::Properties).unwrap().find("properties:end-head").is_none());
    }

    #[test]
    fn properties_closes_on_clear_clamps_crop_locks_ratio_and_validates_source() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut img = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.width = 200.;
        img.height = 100.;
        img.url = Some("https://example.com/art".into());
        core.dispatch(Event::Open(Board::from_items("Board", vec![img], 1).unwrap()), &Default::default());
        core.selection = vec!["img".into()];
        core.dialog = Some(Panel::Properties);

        // Ratio, replace, and validated http/https source controls are present.
        let tree = core.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:ratio").is_some());
        assert!(tree.find("properties:replace").is_some());
        assert!(tree.find("properties:source").is_some());
        let fx = core.dispatch(
            Event::Ui(Panel::Properties, "properties:source".into(), Value::Click),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::OpenUrl(u) if u == "https://example.com/art")));

        // A non-HTTP(S) URL in preview/corrupt state is hidden and never opened.
        let mut bad = core.board().unwrap().get("img").unwrap().clone();
        bad.url = Some("javascript:alert(1)".into());
        core.board.as_mut().unwrap().preview(vec![bad]);
        assert!(core.panel(Panel::Properties).unwrap().find("properties:source").is_none());
        let fx = core.dispatch(
            Event::Ui(Panel::Properties, "properties:source".into(), Value::Click),
            &Default::default(),
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::OpenUrl(_))));
        core.board.as_mut().unwrap().clear_preview();

        // Replace media starts file picker flow.
        let fx = core.dispatch(
            Event::Ui(Panel::Properties, "properties:replace".into(), Value::Click),
            &Default::default(),
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::PickFile { .. })));

        // W/H keeps aspect ratio when ratio is locked, and unlocks when toggled off.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:width".into(), Value::Text("400".into())),
            &Default::default(),
        );
        let n = core.board().unwrap().get("img").unwrap();
        assert_eq!((n.width, n.height), (400., 200.));
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:ratio".into(), Value::Bool(false)),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:width".into(), Value::Text("500".into())),
            &Default::default(),
        );
        let n = core.board().unwrap().get("img").unwrap();
        assert_eq!((n.width, n.height), (500., 200.));

        // Crop clamps L+W <= 1, T+H <= 1, and W/H > 0.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:crop:0".into(), Value::Text("80".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:crop:2".into(), Value::Text("50".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:crop:3".into(), Value::Text("0".into())),
            &Default::default(),
        );
        let c = core.board().unwrap().get("img").unwrap().crop.unwrap();
        assert!(c[0] + c[2] <= 1.0 + 1e-9 && c[2] > 0.);
        assert!(c[1] + c[3] <= 1.0 + 1e-9 && c[3] > 0.);

        // Clearing selection closes Properties so no hidden dialog eats the next Escape.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClearSelection), &state);
        assert_eq!(core.dialog, None);
    }

    #[test]
    fn properties_crop_field_shrinks_the_box_and_one_undo_restores_both() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut img = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.x = 0.;
        img.y = 0.;
        img.width = 200.;
        img.height = 100.;
        core.dispatch(Event::Open(Board::from_items("Board", vec![img], 1).unwrap()), &Default::default());
        core.selection = vec!["img".into()];
        core.dialog = Some(Panel::Properties);

        // Crop L = 25 % (the QA path): the box shrinks with the crop rect, so the visible source
        // pixels keep their scale instead of stretching (12 % x 9 % in the report).
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:crop:0".into(), Value::Text("25".into())),
            &Default::default(),
        );
        let n = core.board().unwrap().get("img").unwrap();
        assert_eq!((n.x, n.width), (50., 150.));
        assert_eq!(n.crop, Some([0.25, 0.0, 0.75, 1.0]));

        // One undo restores the crop rect and the item box together.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let n = core.board().unwrap().get("img").unwrap();
        assert_eq!((n.x, n.width), (0., 200.));
        assert_eq!(n.crop, None);
    }

    #[test]
    fn properties_markup_controls_edit_stroke_width_style_shadow_and_shape_params() {
        let mut rr = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        rr.id = "rr".into();
        rr.shape = Some(ShapeKind::RoundedRect);
        rr.corner_radius = Some(16.);
        let mut star = crate::tool::place(Tool::Rectangle, [200., 0.], 1., 0).unwrap();
        star.id = "star".into();
        star.shape = Some(ShapeKind::Star);
        star.shape_points = Some(5);
        star.shape_ratio = Some(0.45);

        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(
            Event::Open(Board::from_items("Board", vec![rr, star], 1).unwrap()),
            &Default::default(),
        );
        core.dialog = Some(Panel::Properties);

        // RoundedRect exposes corner-radius, stroke-style, shadow, and exact fractional stroke-width.
        core.selection = vec!["rr".into()];
        let tree = core.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:corner-radius").is_some());
        assert!(tree.find("properties:shape-points").is_none());
        assert!(tree.find("properties:stroke-style").is_some());
        assert!(tree.find("properties:shadow").is_some());

        core.dispatch(Event::Ui(Panel::Properties, "properties:stroke-width".into(), Value::Text("0.5".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:stroke-style".into(), Value::Text("dashed".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:shadow".into(), Value::Bool(true)), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:corner-radius".into(), Value::Number(1.)), &Default::default());
        let updated_rr = core.board().unwrap().get("rr").unwrap();
        assert_eq!(updated_rr.stroke_width, 0.5);
        assert_eq!(updated_rr.stroke_style, StrokeStyle::Dashed);
        assert!(updated_rr.shadow);
        assert_eq!(updated_rr.corner_radius, Some(20.));
        let tree = core.panel(Panel::Properties).unwrap();
        assert!(matches!(&tree.find("properties:stroke-width").unwrap().widget, Widget::Field { value, .. } if value == "0.5"));

        // Over-limit stroke width clamps to 256.
        core.dispatch(Event::Ui(Panel::Properties, "properties:stroke-width".into(), Value::Text("999".into())), &Default::default());
        assert_eq!(core.board().unwrap().get("rr").unwrap().stroke_width, 256.);

        // Star exposes shape-points stepper and shape-ratio slider.
        core.selection = vec!["star".into()];
        let star_tree = core.panel(Panel::Properties).unwrap();
        assert!(star_tree.find("properties:shape-points").is_some());
        assert!(star_tree.find("properties:shape-ratio").is_some());
        core.dispatch(Event::Ui(Panel::Properties, "properties:shape-points".into(), Value::Number(1.)), &Default::default());
        assert_eq!(core.board().unwrap().get("star").unwrap().shape_points, Some(6));
        core.dispatch(Event::Ui(Panel::Properties, "properties:shape-ratio".into(), Value::Number(60.)), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:shape-ratio".into(), Value::Click), &Default::default());
        assert!((core.board().unwrap().get("star").unwrap().shape_ratio.unwrap() - 0.6).abs() < 1e-6);
    }

    #[test]
    fn properties_fill_respects_compatibility_and_stroke_drag_records_defaults() {
        let mut rect = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        rect.id = "r1".into();
        rect.shape = Some(ShapeKind::Rectangle);
        let mut img = crate::tool::place(Tool::Rectangle, [200., 0.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.fill = "transparent".into();

        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(
            Event::Open(Board::from_items("Board", vec![rect, img], 1).unwrap()),
            &Default::default(),
        );
        core.dialog = Some(Panel::Properties);
        core.selection = vec!["r1".into(), "img".into()];

        // properties:fill on [Rectangle, Image] updates Rectangle and leaves Image untouched,
        // while persisting tool defaults for shape:rectangle.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:fill".into(), Value::Text("#ff5500".into())),
            &Default::default(),
        );
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#ff5500");
        assert_eq!(core.board().unwrap().get("img").unwrap().fill, "transparent");
        assert_eq!(core.defaults_for_slot("shape:rectangle").fill_color.as_deref(), Some("#ff5500"));

        // Dragging properties:stroke spectrum and releasing updates shape:rectangle stroke default.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:stroke:sv".into(), Value::Point(0.9, 0.1)),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:stroke:commit".into(), Value::Click),
            &Default::default(),
        );
        let committed_stroke = core.board().unwrap().get("r1").unwrap().stroke.clone();
        assert_eq!(
            core.defaults_for_slot("shape:rectangle").stroke_color.as_deref(),
            Some(committed_stroke.as_str())
        );
    }

    #[test]
    fn properties_markup_fill_and_stroke_stay_visible_when_advanced_collapsed_and_heads_record_defaults() {
        let mut rr = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        rr.id = "rr".into();
        rr.shape = Some(ShapeKind::RoundedRect);
        rr.fill = "#4aa3ff".into();
        let mut conn = crate::tool::place(Tool::Connector, [0., 0.], 1., 0).unwrap();
        conn.id = "conn".into();
        conn.points = vec![[0., 0.], [120., 0.]];

        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(
            Event::Open(Board::from_items("Board", vec![rr, conn], 1).unwrap()),
            &Default::default(),
        );
        core.dialog = Some(Panel::Properties);
        core.selection = vec!["rr".into()];

        // Collapse Advanced: stroke-row and 16-swatch clearable shape fill must remain visible.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:advanced:toggle".into(), Value::Click),
            &Default::default(),
        );
        let tree = core.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:angle").is_none(), "Advanced should be collapsed");
        assert!(tree.find("properties:stroke-row").is_some());
        assert!(tree.find("properties:stroke-width").is_some());
        let fill_node = tree.find("properties:fill").expect("shape fill visible outside Advanced");
        assert!(matches!(
            &fill_node.widget,
            Widget::Colors { swatches, clearable: true, hex_input: true, spectrum: Some(_), .. }
            if swatches.len() == 16
        ));

        // Clearing shape fill via properties:fill:swatch sets transparent and records tool default.
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:fill:swatch".into(), Value::Text(String::new())),
            &Default::default(),
        );
        assert_eq!(core.board().unwrap().get("rr").unwrap().fill, "transparent");
        assert_eq!(core.defaults_for_slot("shape:rounded-rect").fill_color, None);

        // Connector hides bogus fill picker and records head defaults via Event::Edit.
        core.selection = vec!["conn".into()];
        let conn_tree = core.panel(Panel::Properties).unwrap();
        assert!(conn_tree.find("properties:stroke-row").is_some());
        assert!(conn_tree.find("properties:fill").is_none(), "paths/connectors have no fill picker");
        core.dispatch(
            Event::Ui(Panel::Properties, "properties:start-head".into(), Value::Text("bar".into())),
            &Default::default(),
        );
        assert_eq!(core.board().unwrap().get("conn").unwrap().heads(), [LineEnd::Bar, LineEnd::Arrow]);
        assert_eq!(core.defaults_for_slot("connector").start_head, LineEnd::Bar);
        assert_eq!(core.defaults_for_slot("connector").end_head, LineEnd::Arrow);
    }

    #[test]
    fn text_spacing_compact_style_and_source_link() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut note = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "note".into();
        note.text = "Hello".into();
        note.url = Some("https://example.com/ref".into());
        core.dispatch(Event::Open(Board::from_items("Board", vec![note], 1).unwrap()), &Default::default());
        core.selection = vec!["note".into()];
        core.dialog = Some(Panel::Properties);

        let tree = core.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:text:line-height").is_some());
        assert!(tree.find("properties:text:para-top").is_some());
        assert!(tree.find("properties:text:para-bottom").is_some());
        assert!(tree.find("properties:text:compact").is_some());
        assert!(tree.find("properties:source").is_some());

        core.dispatch(Event::Ui(Panel::Properties, "properties:text:line-height".into(), Value::Text("1.75x".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:text:para-top".into(), Value::Text("5px".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:text:para-bottom".into(), Value::Text("12px".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:text:compact".into(), Value::Text("compact".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Properties, "properties:text:font".into(), Value::Text("IBM Plex Mono".into())), &Default::default());

        let updated = core.board().unwrap().get("note").unwrap();
        let tf = updated.text_format.as_ref().unwrap();
        assert_eq!(tf.paras[0].line_height, 1.75);
        assert_eq!(tf.paras[0].top, 5.);
        assert_eq!(tf.paras[0].bottom, 12.);
        assert!(updated.compact);
        assert_eq!(tf.runs[0].font, "IBM Plex Mono");

        let fx = core.dispatch(Event::Ui(Panel::Properties, "properties:source".into(), Value::Click), &Default::default());
        assert!(fx.iter().any(|e| matches!(e, Effect::OpenUrl(u) if u == "https://example.com/ref")));
    }

    #[test]
    fn canvas_first_chip_and_table_edits_run_from_properties() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let mut chip = crate::tool::place(Tool::Chip, [0., 0.], 1., 0).unwrap();
        chip.id = "c".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![chip], 1).unwrap()), &Default::default());
        core.dialog = Some(Panel::Properties);
        core.selection = vec!["c".into()];
        assert!(core.panel(Panel::Properties).unwrap().find("properties:chip-text").is_some());
        core.dispatch(Event::Ui(Panel::Properties, "properties:chip-text".into(), Value::Text("#new".into())), &Default::default());
        assert!(core.board.as_ref().unwrap().get("c").unwrap().text.contains("new"));
        core.dispatch(Event::Ui(Panel::Properties, "properties:chip-highlight".into(), Value::Click), &Default::default());
        assert!(core.board.as_ref().unwrap().get("c").unwrap().fill.eq_ignore_ascii_case(super::super::selection::CHIP_HIGHLIGHT));
    }

    #[test]
    fn canvas_first_properties_carry_source_link_and_annotate() {
        let open = |canvas_first: bool| {
            let mut core = Core::new(Box::new(NullStore), 1);
            if canvas_first {
                core.set_capabilities(crate::Capabilities::all().with_canvas_first());
            }
            let mut item = crate::tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
            item.id = "a".into();
            item.kind = Kind::Image;
            core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
            core.dialog = Some(Panel::Properties);
            core.selection = vec!["a".into()];
            core
        };
        let web = open(false);
        let tree = web.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:link").is_none() && tree.find("properties:annotate").is_none());

        let mut core = open(true);
        let tree = core.panel(Panel::Properties).unwrap();
        assert!(tree.find("properties:link").is_some() && tree.find("properties:annotate").is_some());
        core.dispatch(Event::Ui(Panel::Properties, "properties:link".into(), Value::Text("https://example.com/x".into())), &Default::default());
        assert_eq!(core.board.as_ref().unwrap().get("a").unwrap().url.as_deref(), Some("https://example.com/x"));
        core.dispatch(Event::Ui(Panel::Properties, "properties:annotate".into(), Value::Click), &Default::default());
        assert_eq!(core.tool, Tool::Draw);
        core.dispatch(Event::Ui(Panel::Properties, "properties:link".into(), Value::Text(String::new())), &Default::default());
        assert!(core.board.as_ref().unwrap().get("a").unwrap().url.is_none());
    }
}

const PAPERS: [(&str, &str); 5] = theme::NOTE_PAPERS;
fn build_text(core: &Core, node: &BoardNode, locked: bool) -> Node {
    let summary = edit::summarize_text(node);
    let para_summary = edit::summarize_para(node);
    let tr_choices = |options: &[(&str, &str)]| options.iter().map(|(value, label)| Choice { value: (*value).into(), label: tr_str(label).into_owned(), icon: None }).collect();
    let hi = node.text_format.as_ref().and_then(|f| f.runs.iter().find_map(|r| r.highlight.clone())).unwrap_or_default();
    let padding = crate::text::padding(node);
    let default_font = crate::text::base_run(node).font;
    let current_font = node
        .text_format
        .as_ref()
        .and_then(|f| f.runs.first())
        .map_or(default_font.as_str(), |r| r.font.as_str());
    let has_background = summary.box_fill != "transparent";
    let line_height_text = format!("{:.2}", para_summary.line_height)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
        + "x";
    let mut sections = vec![
        Node::leaf("properties:title", Widget::Text { text: tr("Text properties").into_owned(), tone: Tone::Normal }),
        Node::with("properties:sec:typography", Widget::Group { title: tr("Typography").into_owned() }, vec![
            Node::leaf("properties:text:font", Widget::Select { label: tr("Font").into_owned(), options: crate::panels::selection::font_family_choices(current_font),
                value: current_font.into() }),
            Node::leaf("properties:text:align", Widget::Segmented { label: tr("Alignment").into_owned(), options: [("0", tr("Align left"), "text-align-left.svg"), ("1", tr("Align centre"), "text-align-center.svg"), ("2", tr("Align right"), "text-align-right.svg"), ("3", tr("Justify"), "text-align-justify.svg")].into_iter().map(|(v,l,i)| Choice { value: v.into(), label: l.into_owned(), icon: Some(i.into()) }).collect(), value: summary.align.to_string(), show_label: true }),
            Node::with("properties:text:spacing", Widget::Row { gap: theme::SPACE_6 }, vec![
                num_field("properties:text:line-height", &tr("Line height"), line_height_text, locked),
                num_field("properties:text:para-top", &tr("Before"), format!("{}px", para_summary.top.round() as i32), locked),
                num_field("properties:text:para-bottom", &tr("After"), format!("{}px", para_summary.bottom.round() as i32), locked),
            ]),
            Node::with("properties:text:highlight-row", Widget::Row { gap: theme::SPACE_6 }, vec![
                Node::leaf("properties:text:highlight", Widget::Colors { compact: false, label: tr("Highlight").into_owned(), swatches: crate::panels::selection::HIGHLIGHTS.iter().map(|(v,l)| Choice { value: (*v).into(), label: tr_str(l).into_owned(), icon: None }).collect(), value: hi.clone(), clearable: true, hex_input: true, spectrum: Some(core.color_pickers.spectrum("properties:text:highlight", &hi)), error: String::new() }),
                Node::leaf("properties:text:clear-highlight", Widget::ActionButton { label: tr("Clear").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Surface, disabled: locked }),
            ]),
        ]),
        Node::with("properties:sec:note", Widget::Group { title: tr("Note appearance").into_owned() }, vec![
            Node::with("properties:text:paper-name", Widget::Row { gap: theme::SPACE_8 }, vec![
                Node::leaf("properties:text:paper-label", Widget::Text { text: tr("Paper colour").into_owned(), tone: Tone::Muted }),
                Node::leaf("properties:text:paper-value", Widget::Text { text: PAPERS.iter().find(|(v,_)| summary.box_fill.eq_ignore_ascii_case(v)).map_or(String::new(), |(_,l)| tr_str(l).into_owned()), tone: Tone::Muted }),
            ]),
            Node::leaf("properties:text:paper", Widget::Colors { compact: false, label: String::new(), swatches: tr_choices(&PAPERS), value: if has_background { summary.box_fill.clone() } else { String::new() }, clearable: false, hex_input: false, spectrum: None, error: String::new() }),
            Node::leaf("properties:text:background", Widget::Toggle { label: tr("Show background").into_owned(), value: has_background, disabled: locked }),
            Node::leaf("properties:text:style", Widget::Select { label: tr("Note style").into_owned(), options: vec![Choice { value: "sticky".into(), label: tr("Sticky card").into_owned(), icon: None }, Choice { value: "plain".into(), label: tr("Plain text").into_owned(), icon: None }], value: if node.kind == Kind::Note { "sticky" } else { "plain" }.into() }),
            Node::leaf("properties:text:compact", Widget::Select { label: tr("Note layout").into_owned(), options: vec![Choice { value: "comfortable".into(), label: tr("Comfortable").into_owned(), icon: None }, Choice { value: "compact".into(), label: tr("Compact").into_owned(), icon: None }], value: if node.compact { "compact" } else { "comfortable" }.into() }),
            Node::leaf("properties:text:wrap", Widget::Select { label: tr("Text box").into_owned(), options: vec![Choice { value: "wrap".into(), label: tr("Wrap to width").into_owned(), icon: None }, Choice { value: "auto".into(), label: tr("Auto width").into_owned(), icon: None }], value: if node.text_box.is_some() { "wrap" } else { "auto" }.into() }),
            Node::leaf("properties:text:screen-size", Widget::Toggle { label: tr("Keep size on screen").into_owned(), value: node.keep_screen_size, disabled: locked }),
        ]),
        Node::with("properties:sec:padding", Widget::Group { title: tr("Padding & outline").into_owned() }, vec![
            Node::with("properties:text:padding", Widget::Row { gap: theme::SPACE_8 }, vec![
                num_field("properties:text:pad-x", &tr("Horizontal"), padding[0].to_string(), locked),
                num_field("properties:text:pad-y", &tr("Vertical"), padding[1].to_string(), locked),
            ]),
            Node::leaf("properties:text:rounded", Widget::Toggle { label: tr("Rounded background").into_owned(), value: node.rounded, disabled: locked }),
            Node::leaf("properties:text:outline", Widget::Toggle { label: tr("Outline").into_owned(), value: node.stroke_width > 0., disabled: locked }),
        ]),
    ];
    if let Some(url) = &node.url
        && crate::text::validate_link_target(url).is_ok()
    {
        sections.push(Node::leaf(
            "properties:source",
            Widget::Button {
                label: tr("Open source URL").into_owned(),
                icon: Some("external-link.svg".into()),
                shortcut: None,
                selected: false,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
    }
    Node::with("properties", Widget::Stack { gap: 0. }, sections)
}
