//! Right-click context menu for selected items and empty canvas (`18-context-menu.html`).
use crate::action::{self, Action};
use crate::i18n::{tr, tr_key, tr_str};
use crate::select;
use crate::tool::Tool;
use crate::ui::{Node, Tone, Value, Widget};
use crate::{Core, Effect, Event, media, sync, theme};
use ref_editor::{Kind, Node as BoardNode};

/// Return the open context menu's screen position and whether it targets an item (`true`) or canvas (`false`).
pub fn position(core: &Core) -> Option<([f32; 2], bool)> {
    let pop = core.popover.as_deref()?;
    if let Some(coords) = pop.strip_prefix("ctx:item:") {
        Some((parse_coords(coords)?, true))
    } else if let Some(coords) = pop.strip_prefix("ctx:canvas:") {
        Some((parse_coords(coords)?, false))
    } else {
        None
    }
}

/// Build the right-click context menu tree, or `None` when no context menu is open.
pub fn build(core: &Core) -> Option<Node> {
    let (_, is_item) = position(core)?;
    let board = core.board.as_ref()?;
    let state = core.ui_state(false, false);
    if is_item && !core.selection.is_empty() {
        build_item_menu(core, board, &state)
    } else {
        Some(build_canvas_menu(core, &state))
    }
}

/// Apply an open request or command click on the context menu.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    if let Some(coords) = id.strip_prefix("ctx:open:") {
        return open_at(core, coords);
    }
    let click_pos = position(core).map(|(pos, _)| pos);
    core.popover = None;
    let state = core.ui_state(false, false);
    let mut effects = match id {
        "ctx:paste" => {
            let at = click_pos.map(|[x, y]| core.camera.to_world([f64::from(x), f64::from(y)]));
            core.request_paste(at)
        }
        "ctx:duplicate" => run(core, Action::Duplicate, &state),
        "ctx:edit" if !state.is_text => run(core, Action::OpenProperties, &state),
        "ctx:edit" => run(core, Action::EditText, &state),
        "ctx:item-settings" => run(core, Action::OpenProperties, &state),
        "ctx:comment" => run(core, Action::OpenComments, &state),
        "ctx:raw-size" => run(core, Action::RawSize, &state),
        "ctx:ratio" => run(core, Action::ToggleRatio, &state),
        "ctx:crop" => run(core, Action::Crop, &state),
        "ctx:reset-crop" => run(core, Action::ResetCrop, &state),
        "ctx:grayscale" => run(core, Action::ToggleGrayscale, &state),
        "ctx:pixel-sharp" => run(core, Action::PixelArtSharp, &state),
        "ctx:play" => run(core, Action::ToggleMediaPlay, &state),
        "ctx:flip-h" => run(core, Action::FlipHorizontal, &state),
        "ctx:flip-v" => run(core, Action::FlipVertical, &state),
        "ctx:rotate-left" => run(core, Action::RotateLeft, &state),
        "ctx:rotate-right" => run(core, Action::RotateRight, &state),
        "ctx:reset-rotation" => run(core, Action::ResetRotation, &state),
        "ctx:reset-transform" => run(core, Action::ResetTransform, &state),
        "ctx:save-image" => run(core, Action::SaveImageAs, &state),
        "ctx:save-original" => run(core, Action::SaveOriginal, &state),
        "ctx:copy-image" => run(core, Action::CopyImage, &state),
        "ctx:copy-as-image" => run(core, Action::CopyAsImage, &state),
        "ctx:export-each" => run(core, Action::ExportEachImage, &state),
        "ctx:export-png" => run(core, Action::ExportPng, &state),
        "ctx:match-width" => run(core, Action::MatchWidth, &state),
        "ctx:match-height" => run(core, Action::MatchHeight, &state),
        "ctx:match-area" => run(core, Action::MatchArea, &state),
        "ctx:arr:fit" => run(core, Action::Arrange(crate::arrange::Layout::Fit), &state),
        "ctx:justify" => run(core, Action::Arrange(crate::arrange::Layout::Justify), &state),
        "ctx:pack" => run(core, Action::Arrange(crate::arrange::Layout::Pack), &state),
        "ctx:stack" => run(core, Action::Arrange(crate::arrange::Layout::Stack), &state),
        "ctx:sort:color" => run(core, Action::Arrange(crate::arrange::Layout::Color), &state),
        "ctx:sort:name" => run(core, Action::Arrange(crate::arrange::Layout::Name), &state),
        "ctx:sort:addition" => run(core, Action::Arrange(crate::arrange::Layout::Addition), &state),
        "ctx:sort:random" => run(core, Action::Arrange(crate::arrange::Layout::Random), &state),
        "ctx:sort:reverse" => run(core, Action::Arrange(crate::arrange::Layout::Reverse), &state),
        "ctx:front" => run(core, Action::BringToFront, &state),
        "ctx:back" => run(core, Action::SendToBack, &state),
        "ctx:lock" => run(core, Action::ToggleLock, &state),
        "ctx:delete" => run(core, Action::Delete, &state),
        "ctx:import" => {
            if !core.caps.allows(Action::ImportMedia) || sync::read_only(core) {
                Vec::new()
            } else {
                vec![Effect::PickFile {
                    purpose: "add-media".into(),
                    extensions: media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).to_owned()).collect(),
                }]
            }
        }
        "ctx:add-url" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run(core, Action::AddMediaUrl, &state)
            }
        }
        "ctx:capture" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run(core, Action::CaptureRegion, &state)
            }
        }
        "ctx:add:text" => place_at(core, Tool::Text, click_pos),
        "ctx:add:note" => place_at(core, Tool::Note, click_pos),
        "ctx:add:swatch" => place_at(core, Tool::Swatch, click_pos),
        "ctx:add:chip" => place_at(core, Tool::Chip, click_pos),
        "ctx:add:table" => place_at(core, Tool::Table, click_pos),
        "ctx:add:frame" => place_at(core, Tool::Frame, click_pos),
        "ctx:add:page" => place_at(core, Tool::Page, click_pos),
        "ctx:add:sticker" => place_at(core, Tool::Sticker, click_pos),
        react if react.starts_with("ctx:react:") => react_at(core, &react["ctx:react:".len()..], click_pos),
        "ctx:add:eyedropper" => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &state)
        }
        "ctx:comments" => run(core, Action::BoardComments, &state),
        "ctx:fit" => run(core, Action::FitAll, &state),
        "ctx:settings" => run(core, Action::OpenSettings, &state),
        "ctx:shortcuts" => run(core, Action::OpenShortcuts, &state),
        _ => Vec::new(),
    };
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn open_at(core: &mut Core, coords: &str) -> Vec<Effect> {
    let Some([sx, sy]) = parse_coords(coords) else { return Vec::new() };
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let world = core.camera.to_world([f64::from(sx), f64::from(sy)]);
    let shown: Vec<_> = board.items().into_iter().map(|n| crate::text::on_screen(n, core.camera.zoom)).collect();
    let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
    let mut effects = Vec::new();
    if let Some(idx) = select::hit_at(&items, world, core.camera.zoom) {
        let hit_id = items[idx].id.clone();
        if !core.selection.iter().any(|id| id == &hit_id) {
            core.selection = board.outermost_group_members(&items, items[idx]);
            effects.push(Effect::Selection);
        }
        core.popover = Some(format!("ctx:item:{sx:.0},{sy:.0}"));
    } else {
        core.popover = Some(format!("ctx:canvas:{sx:.0},{sy:.0}"));
    }
    effects.push(Effect::View);
    effects
}

fn build_item_menu(core: &Core, board: &crate::doc::Board, state: &action::State) -> Option<Node> {
    let caps = core.caps;
    let selected: Vec<&BoardNode> = core
        .selection
        .iter()
        .filter_map(|id| board.get(id))
        .collect();
    let single = if selected.len() == 1 { Some(selected[0]) } else { None };
    let head = match single {
        Some(item) => tr_str(kind_label(item.kind)),
        None => tr("Selection"),
    };
    let locked = state.locked;
    let is_media = single.is_some_and(|i| matches!(i.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed));
    let edit_label = if is_media { tr("Edit filename") } else { tr("Edit text") };
    let settings_label = if is_media { tr("Image settings") } else { tr("Properties") };

    let sc = |action: Action| core.shortcut_display(action);
    let mut rows = vec![
        Node::leaf("ctx:head", Widget::Text { text: head.into_owned(), tone: Tone::Muted }),
    ];
    if caps.edit {
        let reactions = Node::with(
            "ctx:reactions",
            Widget::Row { gap: theme::SPACE_4 },
            vec![
                react_btn("ctx:react:approve", "check.svg", &tr("Approve")),
                react_btn("ctx:react:love", "reaction-heart.svg", &tr("Love")),
                react_btn("ctx:react:star", "reaction-star.svg", &tr("Star")),
                react_btn("ctx:react:flame", "reaction-flame.svg", &tr("Flame")),
                react_btn("ctx:react:question", "reaction-question.svg", &tr("Question")),
                react_btn("ctx:react:pin", "pin.svg", &tr("Pin")),
            ],
        );
        rows.push(reactions);
        rows.push(Node::leaf("ctx:sep-1", Widget::Divider));
        if caps.allows(Action::OpenComments) {
            rows.push(row("ctx:comment", &tr("Comment & highlight"), "comment.svg", sc(Action::OpenComments).as_deref(), false,
                !state.has_selection || !action::enabled(Action::OpenComments, state), false));
        }
        rows.extend([
            row(
                "ctx:duplicate",
                &tr("Duplicate"),
                "duplicate.svg",
                sc(Action::Duplicate).as_deref(),
                false,
                locked || !action::enabled(Action::Duplicate, state),
                false,
            ),
            row(
                "ctx:edit",
                &edit_label,
                "tool-text.svg",
                sc(Action::EditText).as_deref(),
                false,
                // A media item's name is edited in its properties.
                locked || !(state.is_text || is_media),
                false,
            ),
            row("ctx:item-settings", &settings_label, "sliders.svg", sc(Action::OpenProperties).as_deref(), false,
                !state.has_selection || !action::enabled(Action::OpenProperties, state), false),
            Node::leaf("ctx:sep-2", Widget::Divider),
        ]);
    }

    if let Some(item) = single && is_media {
        let can_raw = !locked && raw_dims(core, item).is_some();
        let is_raster = crate::transform::is_image(item);
        let is_embed = matches!(item.kind, Kind::Embed);
        if matches!(item.kind, Kind::Gif | Kind::Video) {
            let playing = core.media.playback.get(&item.id).is_some_and(|p| p.playing);
            let play_label = if playing { tr("Pause") } else { tr("Play") };
            rows.push(row(
                "ctx:play",
                &play_label,
                if playing { "pause.svg" } else { "play.svg" },
                None,
                playing,
                false,
                false,
            ));
        }
        if caps.edit {
            rows.extend([
                row("ctx:raw-size", &tr("Reset to raw size"), "fit-all.svg", sc(Action::RawSize).as_deref().or(Some("1:1")), false, !can_raw, false),
                row("ctx:ratio", &tr("Keep aspect ratio"), "aspect-ratio.svg", None, !item.free_ratio, locked, false),
                row(
                    "ctx:crop",
                    &tr("Crop image"),
                    "crop.svg",
                    sc(Action::Crop).as_deref(),
                    core.crop_mode,
                    locked || !crate::transform::crop_capable(item),
                    false,
                ),
                row(
                    "ctx:reset-crop",
                    &tr("Reset crop"),
                    "crop.svg",
                    sc(Action::ResetCrop).as_deref(),
                    false,
                    locked || !crate::transform::crop_capable(item) || !crate::transform::has_crop(item),
                    false,
                ),
                row(
                    "ctx:grayscale",
                    &tr("Grayscale"),
                    "grayscale.svg",
                    sc(Action::ToggleGrayscale).as_deref(),
                    item.grayscale,
                    locked || is_embed,
                    false,
                ),
                row(
                    "ctx:pixel-sharp",
                    &tr("Pixel-art sharp"),
                    "pixel-sharp.svg",
                    sc(Action::PixelArtSharp).as_deref(),
                    item.nearest,
                    locked || is_embed,
                    false,
                ),
                row("ctx:flip-h", &tr("Flip horizontally"), "flip-horizontal.svg", sc(Action::FlipHorizontal).as_deref(), item.flip_x, locked, false),
                row("ctx:flip-v", &tr("Flip vertically"), "flip-vertical.svg", sc(Action::FlipVertical).as_deref(), item.flip_y, locked, false),
            ]);
        }
        if is_raster {
            let has_blob = item
                .asset
                .as_deref()
                .is_some_and(|aid| crate::library::has_blob(core, core.board_id.as_deref(), aid));
            if caps.edit {
                rows.extend([
                    row("ctx:rotate-left", &tr("Rotate 90° left"), "rotate-left.svg", sc(Action::RotateLeft).as_deref(), false, locked, false),
                    row("ctx:rotate-right", &tr("Rotate 90° right"), "rotate-right.svg", sc(Action::RotateRight).as_deref(), false, locked, false),
                    row("ctx:reset-rotation", &tr("Reset rotation"), "reset.svg", None, false, locked || item.rotation == 0.0, false),
                ]);
            }
            if caps.allows(Action::SaveImageAs) {
                rows.push(row("ctx:save-image", &tr("Save image as…"), "download.svg", None, false, !has_blob, false));
            }
            if caps.allows(Action::CopyImage) {
                rows.push(row("ctx:copy-image", &tr("Copy image"), "duplicate.svg", None, false, !has_blob, false));
            }
            if caps.allows(Action::SaveOriginal) {
                rows.push(row("ctx:save-original", &tr("Save original…"), "save.svg", None, false, !has_blob, false));
            }
        }
        rows.push(Node::leaf("ctx:sep-3", Widget::Divider));
    } else if single.is_none() && caps.edit {
        let read_only = sync::read_only(core);
        let images: Vec<&BoardNode> = selected.iter().copied().filter(|n| crate::transform::is_image(n)).collect();
        let media_items: Vec<&BoardNode> = selected.iter().copied()
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
            .collect();
        if state.group_locked.is_some() || !media_items.is_empty() {
            let transform_locked = read_only || state.group_locked.unwrap_or(locked);
            rows.extend([
                Node::leaf("ctx:sec:transform", Widget::Text { text: tr("Transform").into(), tone: Tone::Muted }),
                row("ctx:flip-h", &tr("Flip horizontally"), "flip-horizontal.svg", sc(Action::FlipHorizontal).as_deref(), false, transform_locked, false),
                row("ctx:flip-v", &tr("Flip vertically"), "flip-vertical.svg", sc(Action::FlipVertical).as_deref(), false, transform_locked, false),
            ]);
            if state.group_locked.is_some() || !images.is_empty() {
                let can_rotate = !read_only && state.group_locked.map_or_else(
                    || images.iter().any(|n| !n.locked), |locked| !locked,
                );
                let any_rotated = if state.group_locked.is_some() {
                    selected.iter().any(|n| n.rotation != 0.)
                } else {
                    images.iter().any(|n| !n.locked && n.rotation != 0.)
                };
                rows.extend([
                    row("ctx:rotate-left", &tr("Rotate 90° left"), "rotate-left.svg", sc(Action::RotateLeft).as_deref(), false, !can_rotate, false),
                    row("ctx:rotate-right", &tr("Rotate 90° right"), "rotate-right.svg", sc(Action::RotateRight).as_deref(), false, !can_rotate, false),
                    row("ctx:reset-rotation", &tr("Reset rotation"), "reset.svg", None, false, !can_rotate || !any_rotated, false),
                ]);
            }
            if let Some(group_locked) = state.group_locked {
                rows.push(row("ctx:reset-transform", &tr("Reset transform"), "reset.svg", sc(Action::ResetTransform).as_deref(), false, read_only || group_locked, false));
            }
        }
        if !media_items.is_empty() {
            let unlocked_media: Vec<&BoardNode> = media_items.iter().copied().filter(|n| !n.locked).collect();
            let media_locked = unlocked_media.is_empty();
            let all_gray = !media_locked && unlocked_media.iter().all(|n| n.grayscale);
            let all_nearest = !media_locked && unlocked_media.iter().all(|n| n.nearest);
            let any_cropped = unlocked_media.iter().any(|n| crate::transform::has_crop(n));
            let any_raw = unlocked_media.iter().any(|n| raw_dims(core, n).is_some());
            rows.extend([
                Node::leaf("ctx:sep-img", Widget::Divider),
                Node::leaf("ctx:sec:image", Widget::Text { text: tr("Image").into(), tone: Tone::Muted }),
                row("ctx:grayscale", &tr("Grayscale"), "grayscale.svg", sc(Action::ToggleGrayscale).as_deref(), all_gray, media_locked, false),
                row("ctx:pixel-sharp", &tr("Pixel-art sharp"), "pixel-sharp.svg", sc(Action::PixelArtSharp).as_deref(), all_nearest, media_locked, false),
                row("ctx:reset-crop", &tr("Reset crop"), "crop.svg", sc(Action::ResetCrop).as_deref(), false, media_locked || !any_cropped, false),
                row("ctx:raw-size", &tr("Reset to raw size"), "fit-all.svg", sc(Action::RawSize).as_deref().or(Some("1:1")), false, media_locked || !any_raw, false),
            ]);
            if images.len() >= 2 {
                let can_match = images[1..].iter().any(|n| !n.locked);
                rows.extend([
                    Node::leaf("ctx:sep-match", Widget::Divider),
                    Node::leaf("ctx:sec:match", Widget::Text { text: tr("Normalize size").into_owned(), tone: Tone::Muted }),
                    row("ctx:match-width", &tr("Match width"), "arrange-row.svg", None, false, !can_match, false),
                    row("ctx:match-height", &tr("Match height"), "arrange-column.svg", None, false, !can_match, false),
                    row("ctx:match-area", &tr("Match area"), "equal-size.svg", None, false, !can_match, false),
                    Node::leaf("ctx:sep-arr", Widget::Divider),
                    Node::leaf("ctx:sec:arrange", Widget::Text { text: tr("Arrange").into_owned(), tone: Tone::Muted }),
                    row("ctx:arr:fit", &tr("Smart fit"), "arrange-fit.svg", None, false, locked, false),
                    row("ctx:justify", &tr("Justified rows"), "arrange-justify.svg", None, false, locked, false),
                    row("ctx:pack", &tr("Pack selection"), "arrange-pack.svg", None, false, locked, false),
                    row("ctx:stack", &tr("Stack"), "layers.svg", None, false, locked, false),
                ]);
            }
        }
        let sort_disabled = locked || sync::read_only(core);
        rows.push(Node::leaf("ctx:sep-sort", Widget::Divider));
        rows.push(Node::leaf("ctx:sec:sort", Widget::Text { text: "Sort".into(), tone: Tone::Muted }));
        if caps.allows(Action::Arrange(crate::arrange::Layout::Color)) {
            rows.push(row("ctx:sort:color", "Sort by colour", "tool-swatch.svg", None, false, sort_disabled, false));
        }
        rows.extend([
            row("ctx:sort:name", "Sort by name", "tool-text.svg", None, false, sort_disabled, false),
            row("ctx:sort:addition", "Sort by date added", "history.svg", None, false, sort_disabled, false),
            row("ctx:sort:random", "Shuffle", "refresh.svg", None, false, sort_disabled, false),
            row("ctx:sort:reverse", "Reverse order", "switch-type.svg", None, false, sort_disabled, false),
            Node::leaf("ctx:sep-3", Widget::Divider),
        ]);
    }

    if caps.edit {
        let lock_label = if locked { tr("Unlock") } else { tr("Lock") };
        let lock_icon = if locked { "unlock.svg" } else { "lock.svg" };
        rows.extend([
            row("ctx:front", &tr("Bring to front"), "bring-front.svg", sc(Action::BringToFront).as_deref(), false, locked, false),
            row("ctx:back", &tr("Send to back"), "send-back.svg", sc(Action::SendToBack).as_deref(), false, locked, false),
            row("ctx:lock", &lock_label, lock_icon, sc(Action::ToggleLock).as_deref(), false, false, false),
        ]);
    }
    if caps.allows(Action::CopyAsImage) {
        rows.push(row(
            "ctx:copy-as-image",
            &tr("Copy as image"),
            "duplicate.svg",
            sc(Action::CopyAsImage).as_deref(),
            false,
            !action::enabled(Action::CopyAsImage, state),
            false,
        ));
    }
    if caps.allows(Action::ExportEachImage) && action::enabled(Action::ExportEachImage, state) {
        rows.push(row(
            "ctx:export-each",
            &tr("Export each image…"),
            "download.svg",
            None,
            false,
            false,
            false,
        ));
    }
    if caps.allows(Action::ExportPng) {
        rows.push(row(
            "ctx:export-png",
            &tr("Export selection as PNG…"),
            "download.svg",
            sc(Action::ExportPng).as_deref(),
            false,
            !action::enabled(Action::ExportPng, state),
            false,
        ));
    }
    if caps.allows(Action::Delete) {
        rows.push(Node::leaf("ctx:sep-4", Widget::Divider));
        rows.push(row(
            "ctx:delete",
            &tr("Delete"),
            "trash.svg",
            sc(Action::Delete).as_deref(),
            false,
            !action::enabled(Action::Delete, state),
            true,
        ));
    }

    let rows = trim_dividers(rows);
    if rows.len() <= 1 {
        return None;
    }
    Some(Node::with("ctx:item", Widget::Menu, rows))
}

fn build_canvas_menu(core: &Core, state: &action::State) -> Node {
    let caps = core.caps;
    let ro = sync::read_only(core);
    let sc = |action: Action| core.shortcut_display(action);
    let mut rows = Vec::new();
    if caps.edit {
        rows.push(Node::leaf("ctx:head", Widget::Text { text: tr("Add component").into(), tone: Tone::Muted }));
        if caps.allows(Action::ImportMedia) {
            rows.push(row("ctx:import", &tr("Import media…"), "import-media.svg", sc(Action::ImportMedia).as_deref(), false, ro, false));
        }
        if caps.allows(Action::AddMediaUrl) {
            rows.push(row("ctx:add-url", &tr("Add media URL…"), "external-link.svg", sc(Action::AddMediaUrl).as_deref(), false, ro, false));
        }
        if caps.allows(Action::CaptureRegion) {
            rows.push(row("ctx:capture", &tr("Capture screen region"), "crop.svg", sc(Action::CaptureRegion).as_deref(), false, ro, false));
        }
        let push_tool = |rows: &mut Vec<Node>, id: &str, label: &str, icon: &str, tool: Tool| {
            if caps.allows(Action::Tool(tool)) {
                rows.push(row(id, label, icon, sc(Action::Tool(tool)).as_deref(), false, ro, false));
            }
        };
        push_tool(&mut rows, "ctx:add:text", &tr("Text"), "tool-text.svg", Tool::Text);
        push_tool(&mut rows, "ctx:add:note", &tr("Sticky note"), "tool-note.svg", Tool::Note);
        push_tool(&mut rows, "ctx:add:swatch", &tr("Colour swatch"), "tool-swatch.svg", Tool::Swatch);
        push_tool(&mut rows, "ctx:add:chip", &tr("Tag chip"), "tool-chip.svg", Tool::Chip);
        push_tool(&mut rows, "ctx:add:table", &tr("Table"), "tool-table.svg", Tool::Table);
        push_tool(&mut rows, "ctx:add:sticker", &tr("Reaction sticker…"), "tool-sticker.svg", Tool::Sticker);
        push_tool(&mut rows, "ctx:add:eyedropper", &tr("Eyedropper"), "tool-eyedropper.svg", Tool::Eyedropper);
        rows.push(Node::leaf("ctx:sep-1", Widget::Divider));
        push_tool(&mut rows, "ctx:add:frame", &tr("Frame"), "tool-frame.svg", Tool::Frame);
        push_tool(&mut rows, "ctx:add:page", &tr("Page"), "tool-page.svg", Tool::Page);
        rows.push(Node::leaf("ctx:sep-2", Widget::Divider));
        if caps.allows(Action::Paste) {
            rows.push(row("ctx:paste", &tr("Paste"), "duplicate.svg", sc(Action::Paste).as_deref(), false, ro, false));
        }
        if caps.allows(Action::BoardComments) {
            rows.push(row("ctx:comments", &tr("Board comments"), "comment.svg", sc(Action::BoardComments).as_deref(), false, !action::enabled(Action::BoardComments, state), false));
        }
    }
    if caps.allows(Action::FitAll) {
        rows.push(row("ctx:fit", &tr("Fit all"), "fit-all.svg", sc(Action::FitAll).as_deref(), false, !state.has_items, false));
    }
    if caps.allows(Action::OpenSettings) {
        rows.push(row("ctx:settings", &tr("Settings…"), "sliders.svg", sc(Action::OpenSettings).as_deref(), false, false, false));
    }
    if caps.allows(Action::OpenShortcuts) {
        rows.push(row("ctx:shortcuts", &tr("Keyboard shortcuts"), "tool-text.svg", sc(Action::OpenShortcuts).as_deref(), false, false, false));
    }
    Node::with("ctx:canvas", Widget::Menu, trim_dividers(rows))
}

fn trim_dividers(rows: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(rows.len());
    for row in rows {
        let is_div = matches!(row.widget, Widget::Divider);
        if is_div && (out.is_empty() || matches!(out.last().map(|n| &n.widget), Some(Widget::Divider))) {
            continue;
        }
        out.push(row);
    }
    while matches!(out.last().map(|n| &n.widget), Some(Widget::Divider)) {
        out.pop();
    }
    out
}

fn place_at(core: &mut Core, tool: Tool, pos: Option<[f32; 2]>) -> Vec<Effect> {
    if !core.caps.allows(Action::Tool(tool)) || sync::read_only(core) {
        return Vec::new();
    }
    let screen = pos.map_or_else(|| core.viewport_center(), |[x, y]| [f64::from(x), f64::from(y)]);
    let world = core.camera.to_world(screen);
    core.place_tool_at(tool, world)
}

/// A reaction drops its sticker where the menu was opened, as in Studio.
fn react_at(core: &mut Core, reaction: &str, pos: Option<[f32; 2]>) -> Vec<Effect> {
    let key = match reaction {
        "approve" => "check",
        "love" => "heart",
        "star" => "star",
        "flame" => "fire",
        "question" => "question",
        "pin" => "pin",
        _ => "check",
    };
    if !core.caps.edit || sync::read_only(core) {
        return Vec::new();
    }
    let screen = pos.map_or_else(|| core.viewport_center(), |[x, y]| [f64::from(x), f64::from(y)]);
    let world = core.camera.to_world(screen);
    core.place_at_with(Tool::Sticker, world, Some(key))
}

impl Core {
    /// Pixel size of a media item's own file, when the board knows it.
    pub fn source_size(&self, item: &BoardNode) -> Option<(f64, f64)> { raw_dims(self, item) }
    /// File name a media item was imported from.
    pub fn source_name(&self, item: &BoardNode) -> Option<&str> {
        let name = self.library.assets.get(item.asset.as_deref()?)?.name.trim();
        (!name.is_empty()).then_some(name)
    }
}

pub(crate) fn raw_dims(core: &Core, item: &BoardNode) -> Option<(f64, f64)> {
    let hash = item.asset.as_deref()?;
    let asset = core.library.assets.get(hash)?;
    (asset.width > 0. && asset.height > 0.).then_some((asset.width, asset.height))
}

fn run(core: &mut Core, action: Action, state: &action::State) -> Vec<Effect> {
    core.dispatch(Event::Run(action), state)
}

fn parse_coords(raw: &str) -> Option<[f32; 2]> {
    let (x, y) = raw.split_once(',')?;
    let x = x.trim().parse::<f32>().ok()?;
    let y = y.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Image => tr_key("Image"),
        Kind::Gif => "GIF",
        Kind::Video => tr_key("Video"),
        Kind::Embed => tr_key("Embed"),
        Kind::Note => tr_key("Sticky note"),
        Kind::Text => tr_key("Text"),
        Kind::Table => tr_key("Table"),
        Kind::Rectangle => tr_key("Rectangle"),
        Kind::Ellipse => tr_key("Ellipse"),
        Kind::Frame => tr_key("Frame"),
        Kind::Page => tr_key("Page"),
        Kind::Swatch => tr_key("Colour swatch"),
        Kind::Chip => tr_key("Tag chip"),
        Kind::Sticker => tr_key("Reaction sticker"),
        Kind::Path => tr_key("Drawing"),
        Kind::Connector => tr_key("Connector"),
    }
}

fn react_btn(id: &str, icon: &str, tooltip: &str) -> Node {
    Node::leaf(
        id,
        Widget::IconButton {
            icon: icon.into(),
            tooltip: tooltip.into(),
            selected: false,
            disabled: false,
        },
    )
}

fn row(
    id: &str,
    label: &str,
    icon: &str,
    shortcut: Option<&str>,
    selected: bool,
    disabled: bool,
    danger: bool,
) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: Some(icon.into()),
            shortcut: shortcut.map(str::to_owned),
            selected,
            disabled,
            danger,
            swatch: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::ui::Panel;
    use crate::Store;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn image_item(id: &str) -> BoardNode {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "image", "x": 100, "y": 100, "width": 200, "height": 150,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "ship.png",
            "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    #[test]
    fn reaction_drops_its_sticker_in_one_undo_step() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![image_item("img1")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:react:love".into(), Value::Click), &state);
        let items = core.board().unwrap().items();
        let sticker = items.iter().find(|i| i.kind == Kind::Sticker).expect("a sticker was placed");
        assert_eq!(sticker.sticker.as_deref(), Some("heart"));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().items().iter().all(|i| i.kind != Kind::Sticker));

        for (reaction, expected) in [("star", "star"), ("question", "question"), ("pin", "pin")] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::ContextMenu, format!("ctx:react:{reaction}"), Value::Click), &state);
            let id = core.selection().first().unwrap().clone();
            let placed = core.board().unwrap().get(&id).unwrap();
            assert_eq!(placed.sticker.as_deref(), Some(expected), "{reaction}");
        }
    }

    #[test]
    fn right_click_opens_item_or_canvas_context_menu() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![image_item("img1")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        assert!(core.panel(Panel::ContextMenu).is_none());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        assert_eq!(core.selection(), &["img1".to_string()]);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert_eq!(tree.id, "ctx:item");
        assert!(matches!(
            &tree.find("ctx:head").unwrap().widget,
            Widget::Text { text, .. } if text == "Image"
        ));
        assert!(tree.find("ctx:flip-h").is_some());

        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:flip-h".into(), Value::Click), &state);
        assert!(core.board().unwrap().get("img1").unwrap().flip_x);
        assert!(core.panel(Panel::ContextMenu).is_none());

        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,600".into(), Value::Click), &state);
        let canvas_tree = core.panel(Panel::ContextMenu).unwrap();
        assert_eq!(canvas_tree.id, "ctx:canvas");
        assert!(matches!(
            &canvas_tree.find("ctx:head").unwrap().widget,
            Widget::Text { text, .. } if text == "Add component"
        ));
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:add:note".into(), Value::Click), &state);
        assert_eq!(core.board().unwrap().items().len(), 2);
    }
}
