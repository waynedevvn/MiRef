//! The Manage images dialog (`#31`, `#32`): the board's media table, `%0–%3` export naming, relink from a
//! folder, and user-confirmed resize / format conversion / discard-cropped-data. Every change previews the
//! affected count and byte delta first and applies in one undo step.
use crate::export::{self, FileFormat, ImagesOptions};
use crate::i18n::{tr, trf};
use crate::library::{self, ManageOp};
use crate::linked_images::{self, ItemStorage, LinkStatus, manage};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, sync};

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
    let wanted_links = manage::wanted_links(core);
    let total_missing = missing.len() + wanted_links.len();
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
    if total_missing > 0 {
        summary.push_str(" · ");
        summary.push_str(&trf("{count} missing", &[("count", &total_missing.to_string())]));
    }

    let rows: Vec<Node> = targets
        .iter()
        .take(MAX_ROWS)
        .map(|node| {
            let hash = node.asset.clone().unwrap_or_default();
            let asset = core.library.assets.get(&hash);
            let name = asset.map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| node.name.clone());
            let detail = asset.map_or_else(String::new, |a| {
                let kind = library::file_mime(&a.mime).rsplit('/').next().unwrap_or_default().to_uppercase();
                format!("{kind} · {}×{} · {}", a.width.round(), a.height.round(), library::format_bytes(a.size))
            });
            let storage = linked_images::storage_of(core, node);
            let location = match storage {
                ItemStorage::Embedded => tr(linked_images::text::ROW_EMBEDDED).into_owned(),
                ItemStorage::Linked(_) => tr(linked_images::text::ROW_LINKED).into_owned(),
                ItemStorage::PreviewOnly => tr(linked_images::text::ROW_PREVIEW_ONLY).into_owned(),
            };
            let mut cells = vec![
                text(format!("manageImages:row:{}:name", node.id), name, Tone::Normal),
                text(format!("manageImages:row:{}:detail", node.id), detail, Tone::Muted),
                text(format!("manageImages:row:{}:location", node.id), location, Tone::Muted),
            ];
            match storage {
                ItemStorage::Linked(LinkStatus::Missing) => {
                    cells.push(Node::leaf(
                        format!("manageImages:row:{}:missing", node.id),
                        Widget::Badge { label: tr(linked_images::text::STATUS_MISSING).into_owned(), tone: BadgeTone::Warn, icon: None, dot: true },
                    ));
                }
                ItemStorage::Linked(LinkStatus::Changed) => {
                    cells.push(Node::leaf(
                        format!("manageImages:row:{}:changed", node.id),
                        Widget::Badge { label: tr(linked_images::text::STATUS_CHANGED).into_owned(), tone: BadgeTone::Warn, icon: None, dot: true },
                    ));
                }
                ItemStorage::Linked(LinkStatus::Checking) => {
                    cells.push(Node::leaf(
                        format!("manageImages:row:{}:checking", node.id),
                        Widget::Badge { label: tr(linked_images::text::STATUS_CHECKING).into_owned(), tone: BadgeTone::Neutral, icon: None, dot: false },
                    ));
                }
                _ if missing.contains(&hash) => {
                    cells.push(Node::leaf(
                        format!("manageImages:row:{}:missing", node.id),
                        Widget::Badge { label: tr(linked_images::text::STATUS_MISSING).into_owned(), tone: BadgeTone::Warn, icon: None, dot: true },
                    ));
                }
                _ => {}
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
                text("manageImages:tokens", tr("Use %0 for board, %1 for name, %2 for number or %3 for size.").into_owned(), Tone::Muted),
                text("manageImages:preview", preview, Tone::Muted),
                row(
                    "manageImages:files",
                    vec![
                        button("manageImages:export", tr("Export…").into_owned(), ButtonKind::Surface, targets.is_empty()),
                        button("manageImages:relink", tr("Find…").into_owned(), ButtonKind::Surface, total_missing == 0 || !core.caps.edit || sync::read_only(core)),
                    ],
                ),
            ],
        ),
    ];

    if core.caps.edit && !sync::read_only(core) {
        let (sel_embedded, sel_linked) = manage::explicit_linkable_ids(core, &core.selection);
        let can_link = core.board_id.as_deref().is_some_and(|b| linked_images::link_allowed(core, b));
        let link_busy = manage::has_pending_prompt(core);
        let mut storage_children = Vec::new();
        let mut buttons = Vec::new();
        if linked_images::native_supported(core) {
            buttons.push(button(
                "manageImages:linkSelected",
                tr(linked_images::text::CHOICE_LINK).into_owned(),
                ButtonKind::Surface,
                link_busy || !can_link || sel_embedded.is_empty(),
            ));
        }
        buttons.push(button(
            "manageImages:embedSelected",
            tr(linked_images::text::CHOICE_COPY).into_owned(),
            ButtonKind::Surface,
            link_busy || sel_linked.is_empty(),
        ));
        storage_children.push(row("manageImages:storageActions", buttons));
        if let Some(prompt) = manage::pending_confirm(core) {
            let msg = match prompt {
                manage::ConfirmKind::Link(msg) | manage::ConfirmKind::Embed(msg) => msg,
            };
            storage_children.push(text("manageImages:linkPendingText", msg, Tone::Normal));
            storage_children.push(row(
                "manageImages:linkConfirmRow",
                vec![
                    button("manageImages:linkCancel", tr("Cancel").into_owned(), ButtonKind::Surface, false),
                    button("manageImages:linkApply", tr("Apply").into_owned(), ButtonKind::Gold, false),
                ],
            ));
        } else if let Some(changed) = manage::pending_changed(core) {
            storage_children.push(text("manageImages:changedText", changed.message, Tone::Normal));
            storage_children.push(row(
                "manageImages:changedConfirmRow",
                vec![
                    button("manageImages:changedSkip", tr("Keep preview").into_owned(), ButtonKind::Surface, false),
                    button("manageImages:changedAccept", tr("Use file").into_owned(), ButtonKind::Gold, false),
                ],
            ));
        }
        children.push(Node::with(
            "manageImages:storage",
            Widget::Group { title: tr("Images").into_owned() },
            storage_children,
        ));
    }

    if cfg!(feature = "cpu-export") && core.caps.media_bytes {
        let formats = [FileFormat::Png, FileFormat::Jpg, FileFormat::Bmp]
            .into_iter()
            .map(|f| Choice { value: f.id().into(), label: f.id().to_uppercase(), icon: None })
            .collect();
        let size_error = if size_limit(core).is_none() { tr("Enter a number from 16 to 65535.").into_owned() } else { String::new() };
        let has_embedded_target = targets.iter().any(|n| n.linked_image.is_none());
        let busy = draft(core, PENDING_KEY).is_some();
        let disable_change = busy || !has_embedded_target;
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
                            disabled: disable_change,
                        },
                    ),
                    button("manageImages:resize", tr("Resize…").into_owned(), ButtonKind::Surface, disable_change || size_limit(core).is_none()),
                ],
            ),
            row(
                "manageImages:convertRow",
                vec![
                    Node::leaf(
                        "manageImages:format",
                        Widget::Select { label: tr("Convert to").into_owned(), options: formats, value: convert_format(core).id().into() },
                    ),
                    button("manageImages:convert", tr("Convert…").into_owned(), ButtonKind::Surface, disable_change),
                ],
            ),
            button("manageImages:discard", tr("Discard cropped data…").into_owned(), ButtonKind::Surface, disable_change),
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
            vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View]
        }
        Ok(plan) => {
            let preview = trf(
                "{count} images: {before} → {after}",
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
            let mut effects = manage::cancel_pending(core);
            core.dialog = None;
            effects.push(Effect::View);
            effects
        }
        "manageImages:export" => {
            let opts = export_options(core);
            export::start_export_images(core, EXPORT_FOLDER_PURPOSE, &opts)
        }
        "manageImages:relink" => library::start_relink_folder(core),
        "manageImages:linkSelected" => {
            let selection = core.selection.clone();
            manage::start_link_selected(core, &selection)
        }
        "manageImages:embedSelected" => {
            let selection = core.selection.clone();
            manage::stage_embed_selected(core, &selection)
        }
        "manageImages:linkApply" => manage::confirm_apply(core),
        "manageImages:linkCancel" => {
            let mut effects = manage::cancel_pending(core);
            effects.push(Effect::View);
            effects
        }
        "manageImages:changedAccept" => manage::resolve_changed_candidate(core, true),
        "manageImages:changedSkip" => manage::resolve_changed_candidate(core, false),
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
        assert!(matches!(&tree.find("manageImages:pendingText").unwrap().widget, Widget::Text { text, .. } if text.starts_with("1 images")));

        handle(&mut core, "manageImages:apply", Value::Click);
        assert_ne!(core.board().unwrap().get(&id).unwrap().asset, before);
        assert!(build(&core).unwrap().find("manageImages:apply").is_none(), "the confirmation closes");
    }

    #[test]
    fn rows_show_location_status_and_explicit_link_controls_gate_by_selection_and_caps() {
        let (mut core, _, _) = setup();
        core.caps.media_bytes = true;
        core.caps.folder_picker = true;
        successful(library::create(&mut core, "Locations", ""));
        let bytes = png(16, 16);
        successful(library::file(&mut core, "add-media", "emb.png", bytes.clone()));
        let emb_id = core.selection()[0].clone();

        // Add a linked image via import worker.
        core.settings.set(linked_images::SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();
        let dir = std::env::temp_dir().join(format!("miref-mi-panel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("lnk.png");
        std::fs::write(&src_path, &bytes).unwrap();
        let job = linked_images::import::start_import(
            &mut core,
            vec![linked_images::ImportInput { index: 0, path: src_path.clone(), name: "lnk.png".into() }],
            None,
        ).unwrap().into_iter().find_map(|e| match e { Effect::ImportLinkedImages(j) => Some(j), _ => None }).unwrap();
        let done = linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        successful(linked_images::on_event_imported(&mut core, done));
        let lnk_id = core.selection()[0].clone();

        // Empty selection keeps Link and Embed disabled (never expands to all).
        core.selection.clear();
        core.dialog = Some(Panel::ManageImages);
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find(&format!("manageImages:row:{emb_id}:location")).unwrap().widget,
            Widget::Text { text, .. } if text == "In board"
        ));
        assert!(matches!(
            &tree.find(&format!("manageImages:row:{lnk_id}:location")).unwrap().widget,
            Widget::Text { text, .. } if text == "On disk"
        ));
        assert!(matches!(
            &tree.find("manageImages:linkSelected").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        assert!(matches!(
            &tree.find("manageImages:embedSelected").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));

        // Selecting only the linked item disables Resize/Convert/DiscardCrop and enables Embed.
        core.selection = vec![lnk_id.clone()];
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.find("manageImages:embedSelected").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        assert!(matches!(&tree.find("manageImages:resize").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        assert!(matches!(&tree.find("manageImages:convert").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        assert!(matches!(&tree.find("manageImages:discard").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        assert!(tree.find("manageImages:linkConfirmRow").is_none());

        // Clicking Embed stages confirmation; Cancel clears it.
        handle(&mut core, "manageImages:embedSelected", Value::Click);
        assert!(build(&core).unwrap().find("manageImages:linkConfirmRow").is_some());
        handle(&mut core, "manageImages:linkCancel", Value::Click);
        assert!(build(&core).unwrap().find("manageImages:linkConfirmRow").is_none());

        // Web hides the Link button and refuses the handler.
        core.selection = vec![emb_id];
        core.caps = crate::Capabilities::web_editor();
        let tree = build(&core).unwrap();
        assert!(tree.find("manageImages:linkSelected").is_none());
        let fx = handle(&mut core, "manageImages:linkSelected", Value::Click);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
