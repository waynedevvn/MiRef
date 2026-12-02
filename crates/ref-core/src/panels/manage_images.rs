//! The Manage images dialog (`#31`, `#32`): the board's media table, `%0–%3` export naming, relink from a
//! folder, and user-confirmed resize / format conversion / discard-cropped-data. Every change previews the
//! affected count and byte delta first and applies in one undo step.
use crate::export::{self, FileFormat, ImagesOptions};
use crate::i18n::{tr, trf};
use crate::library::{self, ManageOp};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

/// `Effect::PickFolder` purpose of the dialog's Export… button.
pub const EXPORT_FOLDER_PURPOSE: &str = "manage-images-export";

const TEMPLATE_KEY: &str = ":manageImages:template";
const SIZE_KEY: &str = ":manageImages:size";
const FORMAT_KEY: &str = ":manageImages:format";
/// Pending change awaiting Apply: `resize:<px>`, `convert:<format>` or `discard`.
const PENDING_KEY: &str = ":manageImages:pending";
const PREVIEW_KEY: &str = ":manageImages:preview";
/// Rows listed in the media table.
const MAX_ROWS: usize = 200;
const DEFAULT_SIZE: u32 = 2048;

fn draft<'a>(core: &'a Core, key: &str) -> Option<&'a str> {
    core.setting_drafts.get(key).map(String::as_str)
}

/// Options the dialog's Export… writes with: the originals, named by the dialog's template.
pub fn export_options(core: &Core) -> ImagesOptions {
    ImagesOptions {
        format: FileFormat::Original,
        include_cropping: false,
        template: draft(core, TEMPLATE_KEY).map(str::trim).filter(|t| !t.is_empty()).unwrap_or(export::DEFAULT_NAME_TEMPLATE).into(),
    }
}

fn size_limit(core: &Core) -> Option<u32> {
    match draft(core, SIZE_KEY) {
        None => Some(DEFAULT_SIZE),
        Some(raw) => raw.trim().parse::<u32>().ok().filter(|n| (16..=65_535).contains(n)),
    }
}

fn convert_format(core: &Core) -> FileFormat {
    draft(core, FORMAT_KEY).and_then(FileFormat::from_id).filter(|f| *f != FileFormat::Original).unwrap_or(FileFormat::Png)
}

fn pending(core: &Core) -> Option<ManageOp> {
    match draft(core, PENDING_KEY)?.split_once(':') {
        Some(("resize", px)) => px.parse().ok().map(ManageOp::Resize),
        Some(("convert", f)) => FileFormat::from_id(f).map(ManageOp::Convert),
        None if draft(core, PENDING_KEY) == Some("discard") => Some(ManageOp::DiscardCrop),
        _ => None,
    }
}

fn op_key(op: ManageOp) -> String {
    match op {
        ManageOp::Resize(px) => format!("resize:{px}"),
        ManageOp::Convert(f) => format!("convert:{}", f.id()),
        ManageOp::DiscardCrop => "discard".into(),
    }
}

/// Image ids the dialog works on: the selected images, else every image on the board.
fn target_ids(core: &Core) -> Vec<String> {
    core.board.as_ref().map_or_else(Vec::new, |board| {
        export::image_targets(board, &core.selection).into_iter().map(|n| n.id.clone()).collect()
    })
}

fn clear_pending(core: &mut Core) {
    core.setting_drafts.remove(PENDING_KEY);
    core.setting_drafts.remove(PREVIEW_KEY);
}

fn text(id: impl Into<String>, text: String, tone: Tone) -> Node {
    Node::leaf(id, Widget::Text { text, tone })
}

fn button(id: &str, label: String, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label, icon: None, shortcut: None, kind, disabled })
}

fn row(id: &str, children: Vec<Node>) -> Node {
    Node::with(id, Widget::Row { gap: theme::SPACE_8 }, children)
}

/// Build the Manage images dialog tree while it is open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::ManageImages) {
        return None;
    }
    let board = core.board.as_ref()?;
    let targets = export::image_targets(board, &core.selection);
    let missing: std::collections::BTreeSet<String> = library::missing_media(core).into_iter().map(|m| m.hash).collect();
    let mut hashes = std::collections::BTreeSet::new();
    let total: u64 = targets
        .iter()
        .filter_map(|n| n.asset.as_ref())
        .filter(|h| hashes.insert((*h).clone()))
        .filter_map(|h| core.library.assets.get(h))
        .map(|a| a.size)
        .sum();
    let count = if targets.len() == 1 {
        tr("1 image").into_owned()
    } else {
        trf("{count} images", &[("count", &targets.len().to_string())])
    };
    let mut summary = format!("{count} · {}", library::format_bytes(total));
    if !missing.is_empty() {
        summary.push_str(" · ");
        summary.push_str(&trf("{count} missing", &[("count", &missing.len().to_string())]));
    }

    let rows: Vec<Node> = targets
        .iter()
        .take(MAX_ROWS)
        .map(|node| {
            let hash = node.asset.clone().unwrap_or_default();
            let asset = core.library.assets.get(&hash);
            let name = asset.map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| node.name.clone());
            let detail = asset.map_or_else(String::new, |a| {
                let kind = a.mime.rsplit('/').next().unwrap_or_default().to_uppercase();
                format!("{kind} · {}×{} · {}", a.width.round(), a.height.round(), library::format_bytes(a.size))
            });
            let mut cells = vec![
                text(format!("manageImages:row:{}:name", node.id), name, Tone::Normal),
                text(format!("manageImages:row:{}:detail", node.id), detail, Tone::Muted),
            ];
            if missing.contains(&hash) {
                cells.push(Node::leaf(
                    format!("manageImages:row:{}:missing", node.id),
                    Widget::Badge { label: tr("Missing").into_owned(), tone: BadgeTone::Warn, icon: None, dot: true },
                ));
            }
            Node::with(format!("manageImages:row:{}", node.id), Widget::Row { gap: theme::SPACE_8 }, cells)
        })
        .collect();
    let mut list = rows;
    if targets.len() > MAX_ROWS {
        list.push(text("manageImages:more", trf("+{count} more", &[("count", &(targets.len() - MAX_ROWS).to_string())]), Tone::Muted));
    }

    let opts = export_options(core);
    let names = export::export_names(core, &targets, &opts);
    let mut preview = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 3 {
        preview.push_str(", …");
    }
    let mut children = vec![
        text("manageImages:summary", summary, Tone::Muted),
        Node::with("manageImages:list", Widget::Stack { gap: theme::SPACE_4 }, list),
        Node::with(
            "manageImages:naming",
            Widget::Group { title: tr("Export originals").into_owned() },
            vec![
                Node::leaf(
                    "manageImages:template",
                    Widget::Field {
                        label: tr("File names").into_owned(),
                        value: opts.template.clone(),
                        placeholder: export::DEFAULT_NAME_TEMPLATE.into(),
                        max_len: 200,
                        error: String::new(),
                        disabled: false,
                    },
                ),
                text("manageImages:tokens", tr("%0 board title · %1 original name · %2 number · %3 size").into_owned(), Tone::Muted),
                text("manageImages:preview", preview, Tone::Muted),
                row(
                    "manageImages:files",
                    vec![
                        button("manageImages:export", tr("Export…").into_owned(), ButtonKind::Surface, targets.is_empty()),
                        button("manageImages:relink", tr("Relink missing…").into_owned(), ButtonKind::Surface, missing.is_empty()),
                    ],
                ),
            ],
        ),
    ];

    if cfg!(feature = "cpu-export") && core.caps.media_bytes {
        let formats = [FileFormat::Png, FileFormat::Jpg, FileFormat::Bmp]
            .into_iter()
            .map(|f| Choice { value: f.id().into(), label: f.id().to_uppercase(), icon: None })
            .collect();
        let size_error = if size_limit(core).is_none() { tr("Enter a number from 16 to 65535.").into_owned() } else { String::new() };
        let busy = draft(core, PENDING_KEY).is_some();
        let mut change = vec![
            row(
                "manageImages:resizeRow",
                vec![
                    Node::leaf(
                        "manageImages:size",
                        Widget::Field {
                            label: tr("Longest side (px)").into_owned(),
                            value: draft(core, SIZE_KEY).map_or_else(|| DEFAULT_SIZE.to_string(), str::to_owned),
                            placeholder: DEFAULT_SIZE.to_string(),
                            max_len: 5,
                            error: size_error,
                            disabled: busy,
                        },
                    ),
                    button("manageImages:resize", tr("Resize…").into_owned(), ButtonKind::Surface, busy || size_limit(core).is_none()),
                ],
            ),
            row(
                "manageImages:convertRow",
                vec![
                    Node::leaf(
                        "manageImages:format",
                        Widget::Select { label: tr("Convert to").into_owned(), options: formats, value: convert_format(core).id().into() },
                    ),
                    button("manageImages:convert", tr("Convert…").into_owned(), ButtonKind::Surface, busy),
                ],
            ),
            button("manageImages:discard", tr("Discard cropped data…").into_owned(), ButtonKind::Surface, busy),
        ];
        if busy {
            change.push(text("manageImages:pendingText", draft(core, PREVIEW_KEY).unwrap_or_default().to_owned(), Tone::Normal));
            change.push(row(
                "manageImages:confirm",
                vec![
                    button("manageImages:cancelChange", tr("Cancel").into_owned(), ButtonKind::Surface, false),
                    button("manageImages:apply", tr("Apply").into_owned(), ButtonKind::Gold, false),
                ],
            ));
        }
        children.push(Node::with("manageImages:change", Widget::Group { title: tr("Change image files").into_owned() }, change));
    }
    children.push(row("manageImages:footer", vec![button("manageImages:close", tr("Close").into_owned(), ButtonKind::Gold, false)]));
    Some(Node::with("manageImages", Widget::Dialog { title: tr("Manage images").into_owned() }, children))
}

/// Preview a change: how many images it rewrites and the byte delta. The change waits for Apply.
#[cfg(feature = "cpu-export")]
fn propose(core: &mut Core, op: ManageOp) -> Vec<Effect> {
    let ids = target_ids(core);
    match library::plan_manage(core, op, &ids) {
        Ok(plan) if plan.changes.is_empty() => {
            clear_pending(core);
            vec![Effect::Notice(tr("No images need this change.").into_owned()), Effect::View]
        }
        Ok(plan) => {
            let preview = trf(
                "Rewrites {count} images: {before} → {after}. Their world size stays the same; the old files stay in history until Clean up unused media.",
                &[
                    ("count", &plan.changes.len().to_string()),
                    ("before", &library::format_bytes(plan.old_bytes)),
                    ("after", &library::format_bytes(plan.new_bytes)),
                ],
            );
            core.setting_drafts.insert(PENDING_KEY.into(), op_key(op));
            core.setting_drafts.insert(PREVIEW_KEY.into(), preview);
            vec![Effect::View]
        }
        Err(err) => vec![Effect::Error(err.to_string()), Effect::View],
    }
}

#[cfg(not(feature = "cpu-export"))]
fn propose(_core: &mut Core, _op: ManageOp) -> Vec<Effect> {
    Vec::new()
}

/// Handle a change made inside the Manage images dialog.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    let key = match id {
        "manageImages:template" => Some(TEMPLATE_KEY),
        "manageImages:size" => Some(SIZE_KEY),
        "manageImages:format" => Some(FORMAT_KEY),
        _ => None,
    };
    if let Some(key) = key {
        let Value::Text(text) = value else { return Vec::new() };
        core.setting_drafts.insert(key.into(), text.chars().take(200).collect());
        return vec![Effect::View];
    }
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    match id {
        "manageImages" | "manageImages:close" => {
            clear_pending(core);
            core.dialog = None;
            vec![Effect::View]
        }
        "manageImages:export" => {
            let opts = export_options(core);
            export::start_export_images(core, EXPORT_FOLDER_PURPOSE, &opts)
        }
        "manageImages:relink" => library::start_relink_folder(core),
        "manageImages:resize" => match size_limit(core) {
            Some(px) => propose(core, ManageOp::Resize(px)),
            None => vec![Effect::View],
        },
        "manageImages:convert" => {
            let format = convert_format(core);
            propose(core, ManageOp::Convert(format))
        }
        "manageImages:discard" => propose(core, ManageOp::DiscardCrop),
        "manageImages:cancelChange" => {
            clear_pending(core);
            vec![Effect::View]
        }
        "manageImages:apply" => {
            let Some(op) = pending(core) else { return vec![Effect::View] };
            clear_pending(core);
            #[cfg(feature = "cpu-export")]
            {
                let ids = target_ids(core);
                library::apply_manage(core, op, &ids)
            }
            #[cfg(not(feature = "cpu-export"))]
            {
                let _ = op;
                vec![Effect::View]
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(all(test, feature = "cpu-export"))]
mod tests {
    use super::*;
    use crate::library::tests::{setup, successful};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([90, 10, 10, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_change_previews_first_and_applies_only_after_confirm() {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Manage", ""));
        successful(library::file(&mut core, "add-media", "big.png", png(64, 32)));
        let id = core.selection[0].clone();
        let before = core.board().unwrap().get(&id).unwrap().asset.clone();
        core.caps.media_bytes = true;
        core.dialog = Some(Panel::ManageImages);
        let tree = build(&core).unwrap();
        assert!(tree.find(&format!("manageImages:row:{id}")).is_some(), "the media table lists the image");

        handle(&mut core, "manageImages:size", Value::Text("16".into()));
        assert_eq!(handle(&mut core, "manageImages:resize", Value::Click), vec![Effect::View]);
        assert_eq!(core.board().unwrap().get(&id).unwrap().asset, before, "nothing changes before Apply");
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.find("manageImages:pendingText").unwrap().widget, Widget::Text { text, .. } if text.starts_with("Rewrites 1 images")));

        handle(&mut core, "manageImages:apply", Value::Click);
        assert_ne!(core.board().unwrap().get(&id).unwrap().asset, before);
        assert!(build(&core).unwrap().find("manageImages:apply").is_none(), "the confirmation closes");
    }
}
