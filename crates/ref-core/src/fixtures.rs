//! Deterministic, throwaway screen-comparison fixtures.
use crate::{Core, Effect, Event, library};
use ref_editor::{Kind, Node};

/// Sign in the account used by the approved home and dialog demos.
pub fn sign_in_demo(core: &mut Core) {
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Auth(crate::auth::In::Status {
        user: Some(crate::auth::User { sub: "wayne".into(), email: "mai@example.com".into(), name: "Mai Tran".into(), picture: String::new() }),
        client_id: "demo-client".into(),
    }), &state);
}

fn node(id: &str, kind: Kind, x: f64, y: f64, width: f64, height: f64, name: &str, text: &str, fill: &str) -> Node {
    serde_json::from_value(serde_json::json!({
        "id": id, "kind": kind, "x": x, "y": y, "width": width, "height": height,
        "rotation": 0, "opacity": 1, "z": 0, "locked": false, "name": name,
        "fill": fill, "stroke": "transparent", "strokeWidth": 0, "text": text,
        "fontSize": 24, "points": [], "asset": null, "url": null, "comment": ""
    })).expect("valid screen fixture node")
}

/// The approved board demos show the canvas at 64%; fixture items are laid out in demo pixels.
pub const ZOOM: f64 = 0.64;
fn at(v: f64) -> f64 { v / ZOOM }

/// Art plates of `10-board.html` as (file name, demo-pixel rect). Media imported from these files land on them.
pub const ART: [(&str, [f64; 4]); 9] = [
    ("ghost_captain_silhouette.png", [56., 289.1, 165., 219.3]), ("kraken_spirit_key.png", [233., 289.1, 165., 219.3]),
    ("ghost_ship_moonlight_v04.png", [454., 171.1, 536., 314.]), ("storm_crimson_key.png", [454., 501.1, 261., 136.5]),
    ("submerged_cave_key.png", [729., 501.1, 261., 136.5]), ("kraken_chest_sym.png", [1038., 131.1, 165., 165.]),
    ("ghost_compass_emblem.png", [1217., 131.1, 165., 165.]), ("gems.png", [1038., 310.1, 344., 126.]),
    ("hud.png", [1038., 450.1, 344., 74.]),
];

fn rect(id: &str, kind: Kind, r: [f64; 4], name: &str, text: &str, fill: &str) -> Node {
    node(id, kind, at(r[0]), at(r[1]), at(r[2]), at(r[3]), name, text, fill)
}

fn run(len: usize, size: f64, weight: u16, color: &str) -> ref_editor::TextRun {
    ref_editor::TextRun {
        len: len as u32, size, color: color.into(), bold: weight >= 600, italic: false, underline: false,
        strike: false, font: "Plus Jakarta Sans".into(), weight, spacing: 0., highlight: None,
    }
}

/// CSS line height as a multiple of the font's own line height, the unit text paragraphs use.
fn line(css: f64, weight: u16) -> f64 {
    let style = ref_text::Style { family: "Plus Jakarta Sans".into(), size: 1., weight, italic: false, spacing: 0. };
    css / ref_text::line_metrics(&style).height()
}

/// Build the board used by the approved board screenshots.
pub fn board_items() -> Vec<Node> {
    let scale = 1. / ZOOM;
    let mut items = vec![
        // Pages reach past the window so their names stay off screen, as in the demo.
        node("page-1", Kind::Page, -400., -400., at(1440.) + 800., at(900.) + 800., "Concept BG", "", "transparent"),
        node("page-2", Kind::Page, 5000., -400., 3000., 2200., "Symbols", "", "transparent"),
        node("page-3", Kind::Page, 9000., -400., 3000., 2200., "UI & HUD", "", "transparent"),
        rect("frame-1", Kind::Frame, [56., 121.1, 342., 114.3], "01 Colour palette", "", "transparent"),
        rect("frame-2", Kind::Frame, [56., 289.1, 342., 316.7], "02 Characters & lighting notes", "", "transparent"),
        rect("frame-3", Kind::Frame, [454., 171.1, 536., 466.5], "03 Concept background", "", "transparent"),
        rect("frame-4", Kind::Frame, [1038., 131.1, 344., 393.], "04 High-pay symbols & UI", "", "transparent"),
    ];
    for (n, (hex, name)) in [("#18364a", "Deep sea"), ("#4cc390", "Ghost teal"), ("#e4a145", "Old gold"),
        ("#c94552", "Kraken red"), ("#2d213d", "Abyss")].into_iter().enumerate() {
        let mut swatch = rect(&format!("swatch-{n}"), Kind::Swatch, [56. + 70. * n as f64, 121.1, 62., 82.9], name, hex, hex);
        swatch.font_size = at(9.5);
        swatch.shadow = true;
        items.push(swatch);
    }
    for (n, (x, w, tag)) in [(56., 88.5, "dark-fantasy"), (150.5, 81.6, "cel-shaded"), (238.1, 107.6, "weathered-gold")]
        .into_iter().enumerate() {
        let mut chip = rect(&format!("tag-{n}"), Kind::Chip, [x, 214., w, 21.4], tag, tag, "#f6ebda11");
        chip.font_size = at(11.);
        chip.text_color = Some("#dfd7cb".into());
        items.push(chip);
    }
    let (title, body) = ("Lighting direction", "Keep rim light cool ghost teal against warm amber lantern cores. Avoid oversaturated bloom on gold coins.");
    let mut note = rect("note-1", Kind::Note, [56., 522.4, 342., 83.4], "Lighting direction", &format!("{title}\n{body}"), "#ebd89c");
    note.text_scale = scale;
    note.text_box = Some([342., 83.4]);
    note.shadow = true;
    note.text_format = Some(ref_editor::TextFormat {
        runs: vec![run(title.chars().count() + 1, 12., 700, "#241e12"), run(body.chars().count(), 11.5, 400, "#3d3320")],
        paras: vec![
            ref_editor::TextPara { align: 0, top: 0., bottom: 5., indent: 0., line_height: line(1.4, 700) },
            ref_editor::TextPara { align: 0, top: 0., bottom: 0., indent: 0., line_height: line(1.46, 400) },
        ],
        padding: [16., 14.],
    });
    items.push(note);
    for (n, (name, r)) in ART.iter().enumerate() {
        let mut plate = rect(&format!("plate-{n}"), Kind::Image, *r, name, name, "transparent");
        plate.shadow = true;
        plate.locked = *name == "ghost_captain_silhouette.png";
        if *name == "ghost_ship_moonlight_v04.png" {
            plate.name = "Moonlit ghost galleon keyframe — base game backdrop".into();
        }
        items.push(plate);
    }
    items.push(tracker());
    let mut hud_frame = node("frame-hud", Kind::Frame, 9400., 200., 800., 500., "HUD layout study", "", "transparent");
    hud_frame.locked = true;
    items.push(hud_frame);
    for (z, item) in items.iter_mut().enumerate() {
        if item.kind == Kind::Frame { item.text_scale = scale; }
        // Pages under frames under content, in list order.
        item.z = match item.kind { Kind::Page => -20., Kind::Frame => -10., _ => 0. } + z as f64 * 0.01;
    }
    items
}

/// Zoom and world origin of the delivery tracker table on the Symbols page (`20-table.html`).
const TABLE_ZOOM: f64 = 0.85;
const TABLE_AT: [f64; 2] = [5400., 200.];
/// Screen point of the table card's top-left corner in the demo.
const TABLE_SCREEN: [f64; 2] = [321., 205.];

/// The delivery tracker of `20-table.html`, laid out in demo pixels at 85%.
fn tracker() -> Node {
    let z = |v: f64| v / TABLE_ZOOM;
    let rows = [
        ["Asset", "Artist", "Status", "Review notes"],
        ["Ghost galleon backdrop", "Ana Nguyen", "Approved", "Moonlight sail rim approved in v04"],
        ["Kraken chest symbol", "Minh Le", "In review", "Refining bevel specular on weathered gold"],
        ["Ghost compass wild", "Linh Vo", "Approved", "Exported 2× PNG sprite sheet"],
        ["Free-spin HUD bar", "Mai Tran", "Draft", "Verify readability at 720p portrait scale"],
        ["Crimson storm keyframe", "Ana Nguyen", "Queued", "Match lightning hue with kraken red swatch"],
    ];
    let heights: Vec<f64> = std::iter::once(39.3).chain(std::iter::repeat_n(40.9, 5)).map(z).collect();
    let height = z(36.) + heights.iter().sum::<f64>();
    let mut table = node("table-1", Kind::Table, TABLE_AT[0], TABLE_AT[1], z(822.), height, "Asset delivery tracker", "", "#2b251c");
    table.font_size = 13.;
    table.table = Some(ref_editor::Table {
        columns: [220., 144., 150., 308.].map(z).to_vec(),
        heights,
        rows: rows.iter().map(|row| row.iter().map(|t| ref_editor::Cell { text: (*t).into(), fill: None }).collect()).collect(),
        header_row: true,
        header_col: true,
    });
    table
}

/// Show the Symbols page with the tracker where `20-table.html` has it, selected.
pub fn table_camera(core: &mut Core) {
    core.camera = crate::camera::Camera {
        x: TABLE_SCREEN[0] - TABLE_AT[0] * TABLE_ZOOM, y: TABLE_SCREEN[1] - TABLE_AT[1] * TABLE_ZOOM, zoom: TABLE_ZOOM, flip_x: false,
    };
    core.selection = vec!["table-1".into()];
}

/// Name of the hero image most board demos select.
pub const HERO: &str = "Moonlit ghost galleon keyframe — base game backdrop";

/// Select the items with these names.
/// Turn on the hero's caption, as `15-selection-image.html` shows it.
pub fn show_hero_label(core: &mut Core) {
    let Some(mut hero) = core.board.as_ref().and_then(|b| b.items().into_iter().find(|n| n.name == HERO).cloned()) else { return };
    hero.show_label = true;
    let _ = core.commit_board(ref_editor::Command::Put { items: vec![hero] });
}

pub fn select_named(core: &mut Core, names: &[&str]) {
    let Some(board) = core.board.as_ref() else { return };
    core.selection = board.items().iter().filter(|n| names.contains(&n.name.as_str())).map(|n| n.id.clone()).collect();
}

/// Select exactly these item IDs (test support for clipboard/export flows).
pub fn select_ids(core: &mut Core, ids: &[String]) {
    core.selection = ids.to_vec();
}

/// Commit one item as an undo step (test support for item edits).
pub fn put_item(core: &mut Core, item: Node) {
    let _ = core.commit_board(ref_editor::Command::Put { items: vec![item] });
}

/// A plain item with core defaults (test support for non-media selections).
pub fn item(id: &str, kind: Kind, x: f64, y: f64) -> Node {
    library::item(id, kind, x, y)
}

/// Move the demo camera by screen pixels.
pub fn pan(core: &mut Core, by: [f64; 2]) { core.camera.x += by[0]; core.camera.y += by[1]; }

/// Mark the last save of the open board as failed, as a full disk would.
pub fn save_failed(core: &mut Core) { core.library.save_failed = true; }

/// Start a screen with nothing selected.
pub fn clear_selection(core: &mut Core) { core.selection.clear(); }

/// Return to the library surface after preparing a board thumbnail fixture.
pub fn close_to_library(core: &mut Core, board_id: &str) {
    // Keep the placed art, so the library thumbnail shows it.
    core.library.dirty = true;
    let _ = library::save_result(core);
    core.board = None;
    core.board_id = Some(board_id.to_owned());
}

/// Library metadata (board times, recents) to put back after the harness reopened boards to place art.
pub fn library_meta(core: &Core) -> Vec<(String, Vec<u8>)> {
    let mut files = vec!["studio-sync.json".to_owned()];
    files.extend(library::list(core).into_iter().map(|b| format!("boards/{}/board.json", b.id)));
    files.into_iter().filter_map(|f| Some((f.clone(), core.store.read(&f)?))).collect()
}

/// Write back what [`library_meta`] read.
pub fn restore_library_meta(core: &mut Core, files: Vec<(String, Vec<u8>)>) {
    for (name, bytes) in files { let _ = core.store.write(&name, &bytes); }
}

/// Show the board at the demo's 64% with the demo's pixel origin.
pub fn demo_camera(core: &mut Core) {
    core.camera = crate::camera::Camera { x: 0., y: 0., zoom: ZOOM, flip_x: false };
}

/// Create and open a board through the normal library path.
pub fn open_board(core: &mut Core) -> Vec<Effect> {
    library::create_fixture(core, "9682 Art direction", board_items())
}

/// Art plates cropped from each board in `01-home.html`, in its own canvas coordinates.
/// Each plate becomes a real imported image item; repeated items retain the demo's total counts.
pub const HOME_ART: &[&[(&str, [f64; 4])]] = &[
    &[
        ("home-0-0.png", [18., 16., 100., 124.]),
        ("home-0-1.png", [130., 16., 184., 122.]),
        ("home-0-2.png", [18., 150., 100., 74.]),
        ("home-0-3.png", [130., 148., 88., 76.]),
        ("home-0-4.png", [226., 148., 88., 76.]),
        ("home-0-5.png", [326., 16., 96., 96.]),
        ("home-0-6.png", [326., 122., 96., 102.]),
    ],
    &[
        ("home-1-0.png", [20., 16., 172., 128.]),
        ("home-1-1.png", [204., 16., 112., 128.]),
        ("home-1-2.png", [328., 16., 92., 58.]),
        ("home-1-3.png", [328., 84., 92., 60.]),
        ("home-1-4.png", [20., 156., 400., 68.]),
    ],
    &[
        ("home-2-0.png", [20., 16., 204., 132.]),
        ("home-2-1.png", [236., 16., 184., 208.]),
        ("home-2-2.png", [20., 160., 204., 64.]),
    ],
    &[
        ("home-3-0.png", [14., 12., 186., 156.]),
        ("home-3-1.png", [208., 12., 98., 74.]),
        ("home-3-2.png", [208., 94., 98., 74.]),
    ],
    &[
        ("home-4-0.png", [14., 12., 144., 156.]),
        ("home-4-1.png", [168., 12., 138., 72.]),
        ("home-4-2.png", [168., 94., 138., 74.]),
    ],
    &[
        ("home-5-0.png", [14., 12., 174., 94.]),
        ("home-5-1.png", [198., 12., 108., 156.]),
        ("home-5-2.png", [14., 114., 174., 54.]),
    ],
    &[
        ("home-6-0.png", [14., 12., 292., 70.]),
        ("home-6-1.png", [14., 92., 292., 76.]),
    ],
];

/// A persisted board with its own art, rather than permutations of the shared board demo.
fn home_items(total: usize, note_count: usize, swatches: usize, variant: usize) -> Vec<Node> {
    let plates = HOME_ART[variant % HOME_ART.len()];
    let image_count = total.saturating_sub(note_count + swatches);
    let mut items = Vec::with_capacity(total);
    for index in 0..image_count {
        let (name, r) = plates[index % plates.len()];
        let mut item = rect(&format!("home-image-{index}"), Kind::Image, r, name, name, "transparent");
        item.z = -(index as f64);
        items.push(item);
    }
    // The extra notes and swatches are stacked under their corresponding art plate.
    for index in 0..note_count + swatches {
        let kind = if index < note_count { Kind::Note } else { Kind::Swatch };
        let mut item = rect(&format!("home-detail-{index}"), kind, plates[0].1, "", "", "#18364a");
        item.z = -(total as f64);
        items.push(item);
    }
    items
}

/// Populate the approved library home with ten real persisted boards and Studio recents/pins.
pub fn home_library(core: &mut Core) {
    let boards = [
        ("9682 Art direction", 300, 4, 2),
        ("Captain Fortune Treasure Chase — symbol and UI direction", 242, 0, 5),
        ("Dragon Vault Hold & Win — character turnarounds and VFX", 184, 0, 5),
        ("Pirate Ghost Ship — lighting and mood", 219, 0, 5),
        ("Mythic Olympus — reel frame and big win", 95, 0, 5),
        ("Neon Drift UI and HUD exploration", 128, 0, 5),
        ("Ancient Aztec Temple — stone and gem symbols", 156, 0, 5),
        ("Studio moodboard", 44, 0, 5),
        ("Web landing direction", 33, 0, 5),
        ("Character exploration", 69, 0, 5),
    ];
    for (variant, (title, total, notes, swatches)) in boards.into_iter().enumerate() {
        let _ = library::create_fixture(core, title, home_items(total, notes, swatches, variant));
    }
    for title in [
        "9682 Art direction",
        "Captain Fortune Treasure Chase — symbol and UI direction",
        "Dragon Vault Hold & Win — character turnarounds and VFX",
    ] {
        if let Some(id) = library::list(core).iter().find(|b| b.title == title).map(|b| b.id.clone()) {
            let _ = library::toggle_pin(core, &id);
        }
    }
    // Opened last, oldest first: the Recent row reads 9682, Pirate Ghost Ship, Mythic Olympus.
    for title in ["Mythic Olympus — reel frame and big win", "Pirate Ghost Ship — lighting and mood"] {
        if let Some(id) = library::list(core).iter().find(|b| b.title == title).map(|b| b.id.clone()) {
            let _ = library::open(core, &id);
        }
    }
    let first = library::list(core).into_iter().find(|b| b.title == "9682 Art direction");
    let first_id = first.as_ref().map(|board| board.id.clone());
    if let Some(board) = first {
        let _ = library::open(core, &board.id);
        peers(core, &[]);
    }
    let now = core.device.now_ms();
    let age = [14 * 60_000, 2 * 3_600_000, 3 * 3_600_000, 26 * 3_600_000, 27 * 3_600_000, 3 * 86_400_000, 4 * 86_400_000];
    let mut recent = core.store.read("studio-sync.json").and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok()).unwrap_or_else(|| serde_json::json!({}));
    for (index, title) in boards.iter().enumerate() {
        if let Some(id) = library::list(core).iter().find(|b| b.title == title.0).map(|b| b.id.clone()) {
            if let Some(bytes) = core.store.read(&format!("boards/{id}/board.json"))
                && let Ok(mut meta) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                meta["updated"] = serde_json::json!(now.saturating_sub(age.get(index).copied().unwrap_or(6 * 86_400_000)));
                let _ = core.store.write(&format!("boards/{id}/board.json"), &serde_json::to_vec(&meta).unwrap_or_default());
            }
            if let Some(entries) = recent.get_mut("recent").and_then(serde_json::Value::as_array_mut)
                && let Some(entry) = entries.iter_mut().find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(id.as_str()))
            {
                // The Recent row's order: 9682, then Pirate Ghost Ship, then Mythic Olympus; the rest opened earlier.
                let ago = match title.0 { "9682 Art direction" => 14 * 60_000, "Pirate Ghost Ship — lighting and mood" => 20 * 60_000,
                    "Mythic Olympus — reel frame and big win" => 25 * 60_000, _ => 2 * 86_400_000 + age.get(index).copied().unwrap_or(0) };
                entry["opened"] = serde_json::json!(now.saturating_sub(ago) / 1000);
            }
        }
    }
    let _ = core.store.write("studio-sync.json", &serde_json::to_vec(&recent).unwrap_or_default());
    core.board = None;
    core.board_id = first_id;
}

/// Seed the URL import dialog at the exact state shown by the approved media demo.
pub fn import_media_url(core: &mut Core) {
    crate::panels::import_media::open_url(core);
    core.sync.import_media.selected_option = Some("url".into());
    core.sync.import_media.url = "https://vimeo.com/948271630/ghost-ship-vfx-turntable".into();
    core.sync.import_media.kind = crate::panels::import_media::MediaKind::Video;
}

/// Seed the PureRef conversion progress dialog at its approved 74% fixture state.
pub fn import_progress(core: &mut Core) {
    crate::panels::import_progress::start(core, "9682_art_direction_master.pur", 184 * 1024 * 1024);
    crate::panels::import_progress::update(core, 218, 294, 16, 0, vec![
        "Note font \"Comic Neue\" is not installed on this device; substituted with Plus Jakarta Sans.".into(),
        "2 nested PureRef groups were flattened to keep item stacking order exact.".into(),
        "Image \"lantern_glow_ref.tiff\" was converted to PNG for GPU rendering.".into(),
        "Canvas background colour (#1e1e1e) was preserved as the board backdrop.".into(),
    ]);
    if let Some(progress) = core.sync.import_progress.as_mut() {
        progress.started_ms = core.device.now_ms().saturating_sub(4_200);
        progress.elapsed_ms = 4_200;
    }
}

/// Seed the downloaded update shown by the approved About dialog.
pub fn about_update(core: &mut Core) {
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::UpdateStatus(crate::settings::UpdateStatus::Ready {
        version: "0.2.0 Beta 4".into(),
        notes: "Faster PureRef import and lower texture memory on multi-page boards.".into(),
    }), &state);
}

/// Import a generated media item through the normal file event path.
pub fn import_media(core: &mut Core, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    core.dispatch(Event::File { purpose: "add-media".into(), name: name.into(), bytes }, &core.ui_state(false, false))
}

/// Move imported media onto the fixture placeholders whose `text` names the file, then drop the placeholders.
pub fn place_imported(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let items = board.items();
    let mut put = Vec::new();
    let mut gone = Vec::new();
    // Every holder takes the media of its file under its own id, so plates sharing a file each keep a copy.
    for holder in items.iter().filter(|n| n.kind == Kind::Image && n.asset.is_none()) {
        let Some(item) = items.iter().find(|n| n.asset.is_some() && n.name == holder.text) else { continue };
        let mut next = (*item).clone();
        next.id = holder.id.clone();
        (next.name, next.show_label, next.locked) = (holder.name.clone(), holder.show_label, holder.locked);
        (next.x, next.y, next.width, next.height) = (holder.x, holder.y, holder.width, holder.height);
        (next.z, next.shadow, next.comment) = (holder.z, holder.shadow, holder.comment.clone());
        (next.crop, next.crop_shape, next.flip_x, next.flip_y) =
            (holder.crop, holder.crop_shape, holder.flip_x, holder.flip_y);
        next.crop_mask.clone_from(&holder.crop_mask);
        put.push(next);
        if !gone.contains(&item.id) { gone.push(item.id.clone()); }
    }
    let mut effects = core.commit_board(ref_editor::Command::Put { items: put });
    effects.extend(core.commit_board(ref_editor::Command::Delete { ids: gone }));
    effects
}

/// The motion board of `23-media-player.html`: the hero plate holds a video, the storm plate a GIF.
pub const MOTION: [(&str, &str); 2] = [("plate-2", "galleon_sail_loop_v03.mp4"), ("plate-3", "storm_crimson_loop.gif")];

/// Point the hero and storm plates at the motion files and rename their frame, before media import.
pub fn motion_plates(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut put = Vec::new();
    for item in board.items() {
        let mut next = item.clone();
        if let Some((_, file)) = MOTION.iter().find(|(id, _)| *id == item.id) {
            (next.text, next.name, next.show_label) = ((*file).into(), (*file).into(), false);
        } else if item.id == "frame-3" {
            next.name = "03 Concept motion & VFX reference".into();
        } else { continue }
        put.push(next);
    }
    core.commit_board(ref_editor::Command::Put { items: put })
}

/// The hero plate as the video `17-properties.html` inspects: its file name, a teal 2 px stroke and its source link.
pub const VIDEO_HERO: &str = "ghost_ship_moonlight_v04.mp4";

pub fn video_hero(core: &mut Core) -> Vec<Effect> {
    let Some(mut hero) = core.board.as_ref().and_then(|b| b.get("plate-2").cloned()) else { return Vec::new() };
    (hero.text, hero.name, hero.show_label) = (VIDEO_HERO.into(), VIDEO_HERO.into(), false);
    (hero.stroke, hero.stroke_width) = ("#4cc390".into(), 2.);
    hero.url = Some("https://vimeo.com/948271630/ghost-ship-vfx-turntable".into());
    core.commit_board(ref_editor::Command::Put { items: vec![hero] })
}

/// A comment thread in the stored format, from (author, priority, time, resolved, text).
fn thread(entries: &[(&str, &str, &str, bool, &str)]) -> String {
    let color = |label: &str| match label {
        "Important" => [224, 169, 82, 255], "Nice to have" => [105, 190, 147, 255], _ => [116, 168, 232, 255],
    };
    let first = entries.first().map_or("Note", |e| e.1);
    let entries: Vec<_> = entries.iter().enumerate().map(|(n, (author, label, when, resolved, text))| serde_json::json!({
        "id": format!("fixture-{n}"), "author": author, "text": text, "color": color(label),
        "label": label, "resolved": resolved, "when": when,
    })).collect();
    // The ring takes the first comment's priority, as when that comment was posted.
    let body = serde_json::json!({ "v": 1, "highlight_on": true, "highlight_color": color(first), "entries": entries });
    format!("miref-comments:v1:{body}")
}

/// The board thread of the approved comments demo.
pub fn board_comments(core: &mut Core) -> Vec<Effect> {
    core.commit_board(ref_editor::Command::Comment { comment: thread(&[
        ("Mai Tran", "Nice to have", "11:05", false,
            "Palette and character silhouettes are locked for Milestone 04 review. Please keep high-pay symbol cards on the Symbols page."),
        ("Linh Vo", "Note", "13:40", false, "Added the updated compass wild export and HUD layout cards to page 3."),
    ]) })
}

/// The hero image's thread of `21-comments`, with a reply being written.
pub fn hero_comments(core: &mut Core) {
    let Some(mut hero) = core.board.as_ref().and_then(|b| b.items().iter().find(|n| n.name == HERO).map(|n| (*n).clone())) else { return };
    hero.comment = thread(&[
        ("Ana Nguyen", "Important", "14:22", false,
            "Push the moonlight bounce on the forward sail slightly cooler so the warm amber lanterns read cleanly against the hull."),
        ("Minh Le", "Note", "14:38", true, "Updated the teal rim gradient on the main mast in v04."),
    ]);
    let id = hero.id.clone();
    let _ = core.commit_board(ref_editor::Command::Put { items: vec![hero] });
    core.setting_drafts.insert(format!(":comments:draft:{id}"), "Will check the lantern falloff on dark mobile displays too.".into());
}

/// Collaborators of the board demos, in avatar order.
pub const PEERS: [&str; 3] = ["Ana Nguyen", "Minh Le", "Linh Vo"];

/// Connect the demo collaborators to the open board; `cursors` places a peer's pointer at a demo-pixel point.
pub fn peers(core: &mut Core, cursors: &[(usize, [f64; 2])]) {
    let Some(board) = core.board_id.clone() else { return };
    // This device owns the board, so the shared session stays editable.
    let nodes = ["1b2e1d7a0c4f8e11", "3c7f5a9d2e1b0a22", "7e4a2c9f1b6d0e33"];
    let editors: Vec<(&str, String)> = PEERS.iter().zip(nodes).map(|(name, node)| (*name, node.into())).collect();
    let _ = crate::access::fixture_owner(core, &board, &editors);
    let session = core.sync.sessions.entry(board.clone()).or_default();
    for (n, name) in PEERS.iter().enumerate() {
        let node = nodes[n].to_owned();
        let email = match *name {
            "Ana Nguyen" => "ana@example.com",
            "Minh Le" => "minh@example.com",
            "Linh Vo" => "linh@example.com",
            _ => "peer@example.com",
        }.into();
        session.peers.insert(node.clone(), crate::net::PeerUser {
            name: (*name).into(), email, picture: String::new(), color: String::new(),
        });
        if let Some((_, at)) = cursors.iter().find(|(peer, _)| *peer == n) {
            session.presence.insert(node.clone(), crate::net::Presence {
                cursor: Some([at[0] / ZOOM, at[1] / ZOOM]), drag_rect: None, selection: Vec::new(), viewport: [0.; 4], live: Vec::new(),
            });
        }
        if let Some(presence) = session.presence.get_mut(&node) {
            presence.selection = match n { 0 => vec!["a".into(), "b".into(), "c".into()], 1 => vec!["d".into()], _ => Vec::new() };
        } else if n < 2 {
            session.presence.insert(node, crate::net::Presence {
                selection: if n == 0 { vec!["a".into(), "b".into(), "c".into()] } else { vec!["d".into()] },
                ..Default::default()
            });
        }
    }
}

/// Seed the signed-in owner state through the normal host path for share demos.
pub fn share_owner(core: &mut Core) {
    core.auth.user = Some(crate::auth::User {
        sub: "demo-wayne".into(), email: "mai@example.com".into(), name: "Mai Tran".into(), picture: String::new(),
    });
    core.auth.busy = false;
    core.access.token = Some("fixture-identity-token".into());
    core.sync.ticket = "4f8a9c1b7e2d6f0a".into();
    let Some(board) = core.board_id.clone() else { return };
    let _ = crate::sync::host(core, &board);
    peers(core, &[]);
    // Demo 32: Linh Vo has viewer access and is offline, so 2 other people are connected.
    let _ = crate::access::set_role(core, &board, "linh@example.com", crate::access::Role::Viewer);
    let state = core.ui_state(false, false);
    let _ = core.dispatch(
        Event::Net(crate::net::In::PeerDown { board: board.clone(), node: "7e4a2c9f1b6d0e33".into() }),
        &state,
    );
    core.access.invite_email = "tuan@example.com".into();
    core.access.request_roles.insert(crate::access::role_key(&board, "kien-node"), crate::access::Role::Editor);
    core.access.request_roles.insert(crate::access::role_key(&board, "sofia-node"), crate::access::Role::Viewer);
    core.access.requests.entry(board).or_default().extend([
        ("kien-node".into(), crate::access::Request { node: "kien-node".into(), link: None, verified: true, user: crate::auth::User {
            sub: "kien".into(), email: "kien@example.com".into(), name: "Kien Pham".into(), picture: String::new(),
        }}),
        ("sofia-node".into(), crate::access::Request { node: "sofia-node".into(), link: None, verified: true, user: crate::auth::User {
            sub: "sofia".into(), email: "sofia@example.com".into(), name: "Sofia Chen".into(), picture: String::new(),
        }}),
    ]);
    core.popover = Some("share:member:linh@example.com:role".into());
}

/// Owner share panel with one approval-required guest link and one waiting guest.
pub fn share_guest_link(core: &mut Core) {
    core.auth.user = Some(crate::auth::User {
        sub: "demo-wayne".into(), email: "mai@example.com".into(), name: "Mai Tran".into(), picture: String::new(),
    });
    core.auth.busy = false;
    core.access.token = Some("fixture-identity-token".into());
    core.sync.ticket = "4f8a9c1b7e2d6f0a".into();
    let Some(board) = core.board_id.clone() else { return };
    let _ = crate::sync::host(core, &board);
    crate::access::fixture_owner(core, &board, &[]).expect("fixture owner");
    crate::access::create_link(core, &board, crate::access::Role::Viewer, true).expect("fixture guest link");
    core.access.local_hd = Some("example.com".into());
    let link = crate::access::record(core, &board).expect("fixture access").body.links[0].id.clone();
    core.access.requests.entry(board).or_default().insert("guest-node".into(), crate::access::Request {
        node: "guest-node".into(), link: Some(link), verified: false,
        user: crate::auth::User { sub: String::new(), email: String::new(), name: "An".into(), picture: String::new() },
    });
    core.popover = None;
}

/// Seed the guest's real waiting state and the owner's announced identity.
pub fn share_guest_waiting(core: &mut Core) {
    core.auth.user = Some(crate::auth::User {
        sub: "demo-kien".into(), email: "kien@example.com".into(), name: "Kien Pham".into(), picture: String::new(),
    });
    core.auth.busy = false;
    core.access.token = Some("fixture-identity-token".into());
    let Some(board) = core.board_id.clone() else { return };
    core.access.pending.insert(board.clone(), crate::access::Pending {
        owner: "4f8a9c1b7e2d6f0a".into(), since: core.device.now_ms(), asked_at: Some(core.device.now_ms()), approval_confirmed: true, retried: false, grant: None,
    });
    core.sync.sessions.entry(board).or_default().peers.insert("4f8a9c1b7e2d6f0a".into(), crate::net::PeerUser {
        name: "Mai Tran".into(), email: "mai@example.com".into(), color: String::new(), picture: String::new(),
    });
}

/// A guest whose board is still opening: the owner's device has not answered yet.
pub fn share_guest_opening(core: &mut Core) {
    share_guest_waiting(core);
    let since = core.device.now_ms().saturating_sub(5_000);
    let Some(board) = core.board_id.clone() else { return };
    let Some(pending) = core.access.pending.get_mut(&board) else { return };
    (pending.since, pending.asked_at, pending.approval_confirmed) = (since, None, false);
}

/// Half of the open board's pictures are still coming in.
pub fn loading_pictures(core: &mut Core) {
    let Some(board) = core.board_id.clone() else { return };
    let all = crate::sync::referenced_blobs(core);
    let now = core.device.now_ms();
    let session = core.sync.sessions.entry(board).or_default();
    session.want = all.iter().take(all.len() / 2).cloned().collect();
    session.arriving = Some((now.saturating_sub(2_000), now));
}

/// The Shared tab of Your boards, over the demo library.
pub fn shared_boards(core: &mut Core) {
    let boards: Vec<String> = crate::library::list(core).into_iter().map(|b| b.id).take(2).collect();
    let [first, second] = boards.as_slice() else { return };
    crate::access::fixture_shared(core, [first, second]).expect("fixture shared boards");
}

/// The trash with two boards in it.
pub fn trash(core: &mut Core) {
    let boards: Vec<String> = crate::library::list(core).into_iter().map(|b| b.id).skip(2).take(2).collect();
    for id in &boards { crate::library::trash(core, id, Default::default()); }
    core.library.show_trash = true;
}

/// The question before a shared board is deleted, over the demo library.
pub fn delete_shared_board(core: &mut Core) {
    let Some(first) = crate::library::list(core).into_iter().next().map(|b| b.id) else { return };
    shared_boards(core);
    core.access.list_shared = false;
    crate::panels::devices::ask_delete(core, &first);
}

/// Seed the board and both access alerts while leaving the canvas visible.
pub fn share_access_alerts(core: &mut Core) {
    share_owner(core);
    peers(core, &[]);
    core.popover = None;
    core.access.pending.insert("other-shared-board".into(), crate::access::Pending {
        owner: "4f8a9c1b7e2d6f0a".into(), since: core.device.now_ms(), asked_at: Some(core.device.now_ms()), approval_confirmed: true, retried: false, grant: None,
    });
}

/// Seed the active LAN session used by the approved LAN dialog.
pub fn lan_session(core: &mut Core) {
    core.auth.user = Some(crate::auth::User {
        sub: "demo-wayne".into(), email: "mai@example.com".into(), name: "Mai Tran".into(), picture: String::new(),
    });
    core.access.token = Some("fixture-identity-token".into());
    core.sync.ticket = "4f8a9c1b7e2d6f0a".into();
    let Some(board) = core.board_id.clone() else { return };
    let _ = crate::sync::host(core, &board);
    peers(core, &[]);
    // "Receiving 14 of 18 media": 14 held, 4 still wanted, one of them part way.
    if let Some(session) = core.sync.sessions.get_mut(&board) {
        // The board's own media already count as held.
        let mut i = 0;
        while session.have.len() < 14 { session.have.insert(format!("fixture-have-{i}")); i += 1; }
        for i in 0..4 { session.want.insert(format!("fixture-want-{i}")); }
        session.progress.insert("fixture-want-0".into(), (19_293_798, 24_746_394)); // 18.4 / 23.6 MiB, 78%
    }
}

/// Crop demo source geometry and camera, with the real crop command opening the mode.
pub fn crop_demo(core: &mut Core) {
    let Some(board) = core.board.as_ref() else { return };
    let mut items = Vec::new();
    let mut gone = Vec::new();
    let mut hero = None;
    for n in board.items() {
        if n.name == HERO {
            let mut next = n.clone(); next.x = 196. / 0.75; next.y = 187.1 / 0.75;
            next.width = 536. / 0.75; next.height = 314. / 0.75;
            next.text = "ghost_ship_moonlight_v04.png".into(); next.show_label = false;
            next.crop = Some([72. / 536., 32. / 314., 396. / 536., 244. / 314.]);
            hero = Some(next.id.clone()); items.push(next);
        } else if [ART[3].0, ART[4].0].contains(&n.name.as_str()) {
            let mut next = n.clone();
            next.x = (if n.name == ART[3].0 { 196. } else { 471. }) / 0.75;
            next.y = 527.1 / 0.75; next.width = 261. / 0.75; next.height = 136.5 / 0.75;
            next.opacity = 0.55; next.show_label = false; items.push(next);
        } else if !matches!(n.kind, Kind::Page) { gone.push(n.id.clone()); }
    }
    let mut heading = node("crop-heading", Kind::Frame, 194. / 0.75, 187.1 / 0.75, 536. / 0.75, 314. / 0.75,
        "Crop mode (drag corners or edges)", "", "transparent");
    heading.text_scale = 1. / 0.75; heading.z = -1.; items.push(heading);
    if let Some(asset) = items.iter().find(|n| Some(&n.id) == hero.as_ref()).and_then(|n| n.asset.as_ref()).and_then(|id| core.library.assets.get_mut(id)) {
        // The fixture art is a thumbnail of the original demo source.
        asset.width = 1922.; asset.height = 1125.;
    }
    let _ = core.commit_board(ref_editor::Command::Put { items });
    let _ = core.commit_board(ref_editor::Command::Delete { ids: gone });
    core.camera = crate::camera::Camera { x: 0., y: 0., zoom: 0.75, flip_x: false };
    core.selection = hero.into_iter().collect();
    let _ = core.dispatch(Event::Run(crate::action::Action::Crop), &core.ui_state(false, false));
}

/// Populate the Symbols page with real copies of the four imported image assets.
pub fn arrange_demo(core: &mut Core) {
    let Some(board) = core.board.as_ref() else { return };
    let names = [ART[0].0, ART[1].0, ART[5].0, ART[6].0];
    let mut items = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if let Some(n) = board.items().into_iter().find(|n| n.asset.is_some() && n.name == *name) {
            let mut next = n.clone(); next.id = format!("arrange-{i}"); next.locked = false;
            next.x = 5400. + i as f64 * 250.; next.y = 1000.; next.width = 202. / ZOOM;
            next.height = (if i < 2 { 268. } else { 202. }) / ZOOM; next.show_label = false;
            items.push(next);
        }
    }
    let ids = items.iter().map(|n| n.id.clone()).collect();
    let _ = core.commit_board(ref_editor::Command::Put { items });
    core.selection = ids;
    core.camera = crate::camera::Camera { x: 136. - 5400. * ZOOM, y: 284. - 1000. * ZOOM, zoom: ZOOM, flip_x: false };
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Run(crate::action::Action::OpenProperties), &state);
    let _ = core.dispatch(Event::Ui(crate::ui::Panel::Properties, "properties:row".into(), crate::ui::Value::Click), &state);
    let _ = core.dispatch(Event::Set("snap".into(), crate::settings::Value::Bool(true)), &state);
    let _ = core.dispatch(Event::Ui(crate::ui::Panel::Selection, "sel:arrange:trigger".into(), crate::ui::Value::Click), &state);
}

/// Apply the demo's word highlight through the text editor's range and formatting events.
pub fn text_demo(core: &mut Core) {
    select_named(core, &["Lighting direction"]);
    let Some(mut n) = core.selection.first().and_then(|id| core.board.as_ref()?.get(id)).cloned() else { return };
    n.rounded = true;
    if let Some(f) = &mut n.text_format {
        if let Some(body) = f.runs.get_mut(1) { body.size = crate::theme::NOTE_BODY_SIZE; body.color = crate::theme::NOTE_INK_HEX.into(); }
        if let Some(body) = f.paras.get_mut(1) { body.line_height = line(1.5, 400); }
    }
    let _ = core.commit_board(ref_editor::Command::Put { items: vec![n.clone()] });
    // The text demo shifts and dims the background cluster and leaves the inspector's side clear.
    let mut moved = Vec::new();
    let mut hidden = Vec::new();
    if let Some(board) = core.board.as_ref() {
        for item in board.items() {
            if item.name == HERO || [ART[3].0, ART[4].0].contains(&item.name.as_str()) || item.id == "frame-3" {
                let mut next = item.clone(); next.x -= at(6.); next.y -= at(10.); next.opacity = 0.72; next.show_label = false;
                moved.push(next);
            } else if ART[5..].iter().any(|(name,_)| item.name == *name) || item.id == "frame-4" {
                hidden.push(item.id.clone());
            }
        }
    }
    let _ = core.commit_board(ref_editor::Command::Put { items: moved });
    let _ = core.commit_board(ref_editor::Command::Delete { ids: hidden });
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Run(crate::action::Action::OpenProperties), &state);

    let start = n.text.find("cool ghost teal").unwrap();
    let _ = core.dispatch(Event::TextSelection(start..start + "cool ghost teal".len()), &state);
    let _ = core.dispatch(Event::Ui(crate::ui::Panel::Selection, "sel:highlight".into(), crate::ui::Value::Text("#ffd64f".into())), &state);
    let caret = n.text.find("cores.").unwrap() + "cores.".len();
    let _ = core.dispatch(Event::TextSelection(caret..caret), &state);
    let _ = core.dispatch(Event::Ui(crate::ui::Panel::Selection, "sel:color:text:trigger".into(), crate::ui::Value::Click), &state);
}

/// The item selected on the `21-markup` screen; its yellow handles are the Wave A selection UI.
pub const MARKUP_SELECTED: &str = "markup-selected-rounded";

fn markup_label(id: &str, x: f64, y: f64, text: &str) -> Node {
    let mut label = node(id, Kind::Text, x, y, 360., 20., text, text, "transparent");
    label.font_size = 11.;
    label.text_color = Some("#9aa7b8".into());
    label
}

fn markup_section(id: &str, x: f64, y: f64, text: &str) -> Node {
    let mut label = markup_label(id, x, y, text);
    label.font_size = 13.;
    label.text_color = Some("#f6ebda".into());
    label
}

fn markup_path(
    id: &str,
    name: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    points: Vec<[f64; 2]>,
    style: ref_editor::StrokeStyle,
    start: ref_editor::LineEnd,
    end: ref_editor::LineEnd,
) -> Node {
    let mut path = node(id, Kind::Path, x, y, width, height, name, "", "transparent");
    path.stroke = "#e4a145".into();
    path.stroke_width = 3.;
    path.stroke_style = style;
    path.points = points;
    path.start_head = Some(start);
    path.end_head = Some(end);
    path
}

fn markup_shape(id: &str, name: &str, shape: ref_editor::ShapeKind, r: [f64; 4], fill: &str) -> Node {
    let kind = if shape == ref_editor::ShapeKind::Ellipse { Kind::Ellipse } else { Kind::Rectangle };
    let mut item = node(id, kind, r[0], r[1], r[2], r[3], name, "", fill);
    item.shape = Some(shape);
    item.stroke = "#dfd7cb".into();
    item.stroke_width = 2.;
    item
}

/// The `markup-demo` fixture: one of every Wave A item, in a 3-column QA board at 100%.
pub fn markup_demo_items() -> Vec<Node> {
    let mut items = vec![
        node("markup-page", Kind::Page, -40., -40., 1480., 940., "Markup demo", "", "transparent"),
        markup_section("markup-line-title", 60., 104., "Open paths · line ends"),
        markup_section("markup-shape-title", 480., 76., "Bounded shapes"),
        markup_section("markup-stroke-title", 480., 478., "Stroke styles · 6 pt"),
    ];

    // Open paths: the four head presets, then dot and bar heads on connectors.
    let line_rows = [
        ("markup-line-none", "Line · no ends", ref_editor::LineEnd::None, ref_editor::LineEnd::None, "none"),
        ("markup-line-start", "Line · start arrow", ref_editor::LineEnd::Arrow, ref_editor::LineEnd::None, "start arrow"),
        ("markup-line-end", "Line · end arrow", ref_editor::LineEnd::None, ref_editor::LineEnd::Arrow, "end arrow"),
        ("markup-line-both", "Line · both arrows", ref_editor::LineEnd::Arrow, ref_editor::LineEnd::Arrow, "both arrows"),
    ];
    for (n, (id, name, start, end, label)) in line_rows.into_iter().enumerate() {
        let y = 140. + n as f64 * 44.;
        items.push(markup_path(id, name, 60., y, 260., 1., vec![[0., 0.], [260., 0.]],
            ref_editor::StrokeStyle::Solid, start, end));
        items.push(markup_label(&format!("{id}-label"), 340., y - 9., label));
    }
    items.push(markup_section("markup-connector-title", 60., 340., "Connectors · dot / bar"));
    for (n, (id, name, end, label)) in [
        ("markup-connector-dot", "Connector · dot ends", ref_editor::LineEnd::Dot, "dot"),
        ("markup-connector-bar", "Connector · bar ends", ref_editor::LineEnd::Bar, "bar"),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 374. + n as f64 * 44.;
        let mut connector = markup_path(id, name, 60., y, 260., 1., vec![[0., 0.], [260., 0.]],
            ref_editor::StrokeStyle::Solid, end, end);
        connector.kind = Kind::Connector;
        items.push(connector);
        items.push(markup_label(&format!("{id}-label"), 340., y - 9., label));
    }

    // Bounded shapes: all six parametric kinds, fill none/colour, shadow on/off, text inside a shape.
    let mut rect = markup_shape("markup-rect", "Rectangle · solid · filled", ref_editor::ShapeKind::Rectangle,
        [480., 120., 180., 120.], "#18364a");
    rect.stroke = "#4cc390".into();
    items.push(rect);
    items.push(markup_label("markup-rect-label", 480., 246., "Rectangle · solid · fill"));

    let mut rounded = markup_shape("markup-rounded", "Rounded rectangle · dashed", ref_editor::ShapeKind::RoundedRect,
        [690., 120., 180., 120.], "#2d213d");
    rounded.corner_radius = Some(26.);
    rounded.stroke_style = ref_editor::StrokeStyle::Dashed;
    rounded.stroke = "#e4a145".into();
    items.push(rounded);
    items.push(markup_label("markup-rounded-label", 690., 246., "Rounded rect · dashed"));

    let mut ellipse = markup_shape("markup-ellipse", "Ellipse · dotted · no fill", ref_editor::ShapeKind::Ellipse,
        [900., 120., 180., 120.], "transparent");
    ellipse.stroke_style = ref_editor::StrokeStyle::Dotted;
    ellipse.stroke = "#c94552".into();
    items.push(ellipse);
    items.push(markup_label("markup-ellipse-label", 900., 246., "Ellipse · dotted · no fill"));

    let mut bubble = markup_shape("markup-bubble", "Speech bubble · sketchy", ref_editor::ShapeKind::SpeechBubble,
        [1110., 120., 210., 130.], "#4cc390");
    bubble.stroke_style = ref_editor::StrokeStyle::Sketchy;
    bubble.tail = Some([0.3, 1.3]);
    items.push(bubble);
    items.push(markup_label("markup-bubble-label", 1110., 76., "Speech bubble · sketchy"));

    let mut star = markup_shape("markup-star", "Star · shadow", ref_editor::ShapeKind::Star,
        [480., 300., 180., 150.], "#e4a145");
    star.shape_points = Some(5);
    star.shape_ratio = Some(0.45);
    star.shadow = true;
    items.push(star);
    items.push(markup_label("markup-star-label", 480., 456., "Star · shadow on"));

    let mut polygon = markup_shape("markup-polygon", "Polygon · no fill", ref_editor::ShapeKind::Polygon,
        [690., 300., 180., 150.], "transparent");
    polygon.shape_points = Some(7);
    polygon.stroke = "#4cc390".into();
    items.push(polygon);
    items.push(markup_label("markup-polygon-label", 690., 456., "Polygon 7 · no fill"));

    let mut text_shape = markup_shape("markup-text-shape", "Rectangle with text", ref_editor::ShapeKind::Rectangle,
        [900., 300., 180., 150.], "#2d213d");
    text_shape.text = "Text in shape".into();
    text_shape.font_size = 16.;
    text_shape.text_color = Some("#f6ebda".into());
    text_shape.stroke = "#f6ebda".into();
    items.push(text_shape);
    items.push(markup_label("markup-text-shape-label", 900., 456., "Text inside a shape"));

    let mut selected = markup_shape(MARKUP_SELECTED, "Selected rounded rectangle", ref_editor::ShapeKind::RoundedRect,
        [1110., 300., 210., 150.], "#4cc390");
    selected.corner_radius = Some(30.);
    selected.shadow = true;
    selected.text = "Selected".into();
    selected.font_size = 16.;
    selected.text_color = Some("#0f1c26".into());
    selected.stroke = "#f6ebda".into();
    items.push(selected);
    items.push(markup_label("markup-selected-label", 1110., 456., "Selected · yellow handles"));

    // Four stroke samples side by side, so solid/dashed/dotted/sketchy compare at one width.
    for (n, (style, label)) in [
        (ref_editor::StrokeStyle::Solid, "Solid"),
        (ref_editor::StrokeStyle::Dashed, "Dashed"),
        (ref_editor::StrokeStyle::Dotted, "Dotted"),
        (ref_editor::StrokeStyle::Sketchy, "Sketchy"),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 480. + n as f64 * 190.;
        let id = format!("markup-stroke-{}", label.to_lowercase());
        let mut sample = markup_shape(&id, &format!("{label} stroke"), ref_editor::ShapeKind::Rectangle,
            [x, 520., 170., 110.], "transparent");
        sample.stroke = "#dfd7cb".into();
        sample.stroke_width = 6.;
        sample.stroke_style = style;
        items.push(sample);
        items.push(markup_label(&format!("{id}-label"), x, 636., &format!("{label} · 6 pt")));
    }

    let mut note = markup_label("markup-fill-shadow-note", 480., 690.,
        "Fill none: ellipse · Fill colour: rectangle · Shadow on: star + selected · Shadow off: polygon");
    note.width = 1000.;
    items.push(note);

    for (i, item) in items.iter_mut().enumerate() {
        item.z = if item.kind == Kind::Page { -10. } else { i as f64 * 0.01 };
    }
    items
}

/// Open the `markup-demo` board with its selected rounded rectangle, at 100%.
pub fn markup_demo(core: &mut Core) -> Vec<Effect> {
    let effects = library::create_fixture(core, "Markup demo", markup_demo_items());
    core.camera = crate::camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false };
    core.selection = vec![MARKUP_SELECTED.into()];
    effects
}

/// The two images of the `markup-draw` board, in order; their placeholders take these file names.
pub const MARKUP_DRAW_MEDIA: [&str; 2] = ["ghost_ship_moonlight_v04.png", "submerged_cave_key.png"];
/// Names of the cropped images, as the `22-markup-crop` screen selects them.
pub const MARKUP_DRAW_ELLIPSE_CROP: &str = "Ellipse crop · ghost ship";
pub const MARKUP_DRAW_LASSO_CROP: &str = "Lasso crop · cave · flipped";

/// The `markup-draw` fixture: Wave B drawing, sketch recognition and shaped image crops at 100%.
pub fn markup_draw_items() -> Vec<Node> {
    let mut items = vec![
        node("markup-draw-page", Kind::Page, -40., -40., 1480., 940., "Markup draw", "", "transparent"),
        markup_section("markup-draw-draw-title", 60., 112., "Draw · highlighter and pressure"),
        markup_section("markup-draw-sketch-title", 460., 112., "Sketch · recognised shapes"),
        markup_section("markup-draw-crop-title", 860., 112., "Crop · ellipse and lasso"),
    ];

    // A highlighter stroke laid across a one-line note.
    let mut note = node("markup-draw-note", Kind::Text, 60., 164., 340., 28., "Rim light note",
        "Rim light cool ghost teal", "transparent");
    note.font_size = 20.;
    note.text_color = Some("#f6ebda".into());
    items.push(note);
    let mut highlighter = markup_path("markup-draw-highlighter", "Highlighter stroke", 60., 164., 340., 40.,
        vec![[4., 26.], [100., 21.], [210., 27.], [336., 22.]],
        ref_editor::StrokeStyle::Solid, ref_editor::LineEnd::None, ref_editor::LineEnd::None);
    highlighter.highlighter = true;
    highlighter.stroke = "#ffd64f".into();
    highlighter.stroke_width = 24.;
    items.push(highlighter);
    items.push(markup_label("markup-draw-highlighter-label", 60., 214., "Highlighter · 24 pt over text"));

    // A pen stroke whose stored pressures widen and taper the ribbon.
    let mut pen = markup_path("markup-draw-pen", "Pen stroke · pressure", 60., 322., 340., 140.,
        vec![[0., 70.], [40., 36.], [80., 96.], [120., 24.], [160., 112.], [200., 48.], [240., 120.],
            [280., 40.], [320., 86.], [340., 58.]],
        ref_editor::StrokeStyle::Solid, ref_editor::LineEnd::None, ref_editor::LineEnd::None);
    pen.stroke = "#8fe3c0".into();
    pen.stroke_width = 18.;
    pen.pressures = Some(vec![28, 62, 106, 154, 208, 246, 196, 148, 86, 34]);
    items.push(pen);
    items.push(markup_label("markup-draw-pen-label", 60., 472., "Pen · pressure ribbon, 28–246 / 255"));

    // The four shapes Sketch recognition turns a rough stroke into.
    let mut rect = markup_shape("markup-draw-sketch-rect", "Sketch · rectangle", ref_editor::ShapeKind::Rectangle,
        [460., 160., 160., 110.], "#18364a");
    rect.stroke = "#4cc390".into();
    items.push(rect);
    let mut ellipse = markup_shape("markup-draw-sketch-ellipse", "Sketch · ellipse", ref_editor::ShapeKind::Ellipse,
        [640., 160., 160., 110.], "transparent");
    ellipse.stroke = "#e4a145".into();
    items.push(ellipse);
    let mut star = markup_shape("markup-draw-sketch-star", "Sketch · 5-point star", ref_editor::ShapeKind::Star,
        [460., 316., 170., 160.], "#e4a145");
    star.shape_points = Some(5);
    star.shape_ratio = Some(0.45);
    items.push(star);
    let mut arrow = markup_path("markup-draw-sketch-arrow", "Sketch · arrow", 640., 312., 160., 1.,
        vec![[0., 0.], [160., 0.]], ref_editor::StrokeStyle::Solid,
        ref_editor::LineEnd::None, ref_editor::LineEnd::Arrow);
    arrow.stroke_width = 4.;
    items.push(arrow);
    items.push(markup_label("markup-draw-sketch-rect-label", 460., 274., "Sketch · rectangle"));
    items.push(markup_label("markup-draw-sketch-ellipse-label", 640., 274., "Sketch · ellipse"));
    items.push(markup_label("markup-draw-sketch-star-label", 460., 480., "Sketch · star, 5 points"));
    items.push(markup_label("markup-draw-sketch-arrow-label", 640., 328., "Sketch · arrow"));

    // The media import fills these placeholders; the fixture owns their crop and flip.
    let mut ellipse_image = node("markup-draw-ellipse-image", Kind::Image, 860., 156., 500., 293.,
        MARKUP_DRAW_ELLIPSE_CROP, MARKUP_DRAW_MEDIA[0], "transparent");
    ellipse_image.crop = Some([0.06, 0.05, 0.88, 0.90]);
    ellipse_image.crop_shape = ref_editor::CropShape::Ellipse;
    items.push(ellipse_image);

    let mut lasso_image = node("markup-draw-lasso-image", Kind::Image, 860., 492., 500., 262.,
        MARKUP_DRAW_LASSO_CROP, MARKUP_DRAW_MEDIA[1], "transparent");
    lasso_image.crop = Some([0.04, 0.05, 0.92, 0.90]);
    lasso_image.crop_shape = ref_editor::CropShape::Lasso;
    lasso_image.crop_mask = Some(vec![
        [0.06, 0.50], [0.18, 0.10], [0.50, 0.02], [0.84, 0.10],
        [0.98, 0.46], [0.86, 0.86], [0.55, 0.98], [0.18, 0.84],
    ]);
    lasso_image.flip_x = true;
    items.push(lasso_image);
    items.push(markup_label("markup-draw-ellipse-label", 860., 455., "Image · ellipse crop"));
    items.push(markup_label("markup-draw-lasso-label", 1040., 760., "Image · lasso crop · flipped"));

    for (i, item) in items.iter_mut().enumerate() {
        item.z = if item.kind == Kind::Page { -10. } else { i as f64 * 0.01 };
    }
    items
}

/// Open the `markup-draw` board with nothing selected, at 100%.
pub fn markup_draw(core: &mut Core) -> Vec<Effect> {
    let effects = library::create_fixture(core, "Markup draw", markup_draw_items());
    core.camera = crate::camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false };
    core.selection.clear();
    effects
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn home_art_survives_import_save_and_preview() {
        let (mut core, _, _) = library::tests::setup();
        let mut previews = Vec::new();
        for (variant, plates) in HOME_ART.iter().enumerate() {
            let items = home_items(30, 2, 3, variant);
            let geometry: Vec<_> = items.iter().filter(|n| n.kind == Kind::Image)
                .map(|n| (n.id.clone(), [n.x, n.y, n.width, n.height], n.text.clone())).collect();
            let _ = library::create_fixture(&mut core, "Board", items);
            let id = core.board_id().unwrap().to_owned();
            for (name, _) in *plates {
                let bytes = std::fs::read(format!("{}/../../docs/design/final/fixture-art/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
                library::tests::successful(import_media(&mut core, name, bytes));
            }
            let _ = place_imported(&mut core);
            for (id, rect, file) in &geometry {
                let item = core.board().unwrap().get(id).unwrap();
                assert_eq!([item.x, item.y, item.width, item.height], *rect);
                let asset = core.library.assets.get(item.asset.as_ref().unwrap()).unwrap();
                assert_eq!(&asset.name, file);
            }
            close_to_library(&mut core, &id);
            let summary = library::list(&core).into_iter().find(|b| b.id == id).unwrap();
            assert_eq!(summary.item_count, 30);
            assert_eq!(summary.preview.tiles.len(), plates.len());
            assert!(summary.preview.tiles.iter().all(|t| t.blob.is_some()));
            let serialized = serde_json::to_string(&summary.preview.tiles).unwrap();
            assert!(!previews.contains(&serialized));
            previews.push(serialized);
        }
    }
}

#[cfg(test)]
mod markup_tests {
    use super::*;

    #[test]
    fn markup_demo_covers_every_wave_a_item() {
        let items = markup_demo_items();
        let shapes: Vec<ref_editor::ShapeKind> = items.iter().filter_map(|n| n.shape).collect();
        for kind in [
            ref_editor::ShapeKind::Rectangle,
            ref_editor::ShapeKind::RoundedRect,
            ref_editor::ShapeKind::Ellipse,
            ref_editor::ShapeKind::SpeechBubble,
            ref_editor::ShapeKind::Star,
            ref_editor::ShapeKind::Polygon,
        ] {
            assert!(shapes.contains(&kind), "missing {kind:?}");
        }

        let styles: Vec<ref_editor::StrokeStyle> = items.iter().map(|n| n.stroke_style).collect();
        for style in [
            ref_editor::StrokeStyle::Solid,
            ref_editor::StrokeStyle::Dashed,
            ref_editor::StrokeStyle::Dotted,
            ref_editor::StrokeStyle::Sketchy,
        ] {
            assert!(styles.contains(&style), "missing {style:?}");
        }

        let heads: Vec<[ref_editor::LineEnd; 2]> = items.iter().filter(|n| n.has_heads()).map(|n| n.heads()).collect();
        for pair in [
            [ref_editor::LineEnd::None, ref_editor::LineEnd::None],
            [ref_editor::LineEnd::Arrow, ref_editor::LineEnd::None],
            [ref_editor::LineEnd::None, ref_editor::LineEnd::Arrow],
            [ref_editor::LineEnd::Arrow, ref_editor::LineEnd::Arrow],
            [ref_editor::LineEnd::Dot, ref_editor::LineEnd::Dot],
            [ref_editor::LineEnd::Bar, ref_editor::LineEnd::Bar],
        ] {
            assert!(heads.contains(&pair), "missing heads {pair:?}");
        }

        let shapes = || items.iter().filter(|n| n.shape.is_some());
        assert!(shapes().any(|n| n.shadow), "no shadowed shape");
        assert!(shapes().any(|n| !n.shadow), "no unshadowed shape");
        assert!(shapes().any(|n| n.fill == "transparent"), "no unfilled shape");
        assert!(shapes().any(|n| n.fill != "transparent"), "no filled shape");
        assert!(shapes().any(|n| !n.text.is_empty()), "no text inside a shape");

        let selected = items.iter().find(|n| n.id == MARKUP_SELECTED).expect("selected rounded rect");
        assert_eq!(selected.shape, Some(ref_editor::ShapeKind::RoundedRect));
    }

    #[test]
    fn markup_demo_labels_sit_clear_above_the_shapes_and_lines() {
        let items = markup_demo_items();
        let at = |id: &str| items.iter().find(|n| n.id == id).unwrap_or_else(|| panic!("missing {id}"));
        // The section title is a 20 pt text box whose glyphs draw 17 pt below its top: leave a real gap.
        assert!(at("markup-shape-title").y + 40. <= 120., "Bounded shapes overlaps the rectangles");
        assert!(at("markup-stroke-title").y + 40. <= 520., "Stroke styles overlaps the samples");
        assert!(at("markup-bubble-label").y + 40. <= 120., "Speech bubble label overlaps its shape");

        // Every line-end label is on the board, in fixture order (none/start/end/both/dot/bar).
        let labels: Vec<&str> = [
            "markup-line-none-label", "markup-line-start-label", "markup-line-end-label",
            "markup-line-both-label", "markup-connector-dot-label", "markup-connector-bar-label",
        ].into_iter().map(|id| at(id).text.as_str()).collect();
        assert_eq!(labels, ["none", "start arrow", "end arrow", "both arrows", "dot", "bar"]);
    }

    #[test]
    fn markup_demo_opens_at_100_percent_with_the_rounded_rect_selected() {
        let (mut core, _, _) = library::tests::setup();
        let effects = markup_demo(&mut core);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert!(core.board().is_some(), "board did not open");
        assert_eq!(core.selection, vec![MARKUP_SELECTED.to_owned()]);
        assert_eq!(core.camera.zoom, 1.);
    }
}

#[cfg(test)]
mod markup_draw_tests {
    use super::*;

    #[test]
    fn markup_draw_covers_every_wave_b_item() {
        let items = markup_draw_items();
        let at = |id: &str| items.iter().find(|n| n.id == id).unwrap_or_else(|| panic!("missing {id}"));

        let highlighter = at("markup-draw-highlighter");
        assert_eq!(highlighter.kind, Kind::Path);
        assert!(highlighter.highlighter, "highlighter is not marked");
        assert_eq!(highlighter.stroke_width, 24.);
        assert!(!highlighter.has_heads(), "a highlighter must not carry line ends");
        assert!(highlighter.points.len() >= 2);

        let pen = at("markup-draw-pen");
        let pressures = pen.pressures.as_ref().expect("pen stroke has pressure samples");
        assert_eq!(pressures.len(), pen.points.len(), "one pressure per point");
        assert!(pressures.iter().max().unwrap() - pressures.iter().min().unwrap() > 100, "pressure is uniform");
        assert!(!pen.has_heads(), "a pressure ribbon must not carry line ends");

        let rect = at("markup-draw-sketch-rect");
        assert_eq!((rect.kind, rect.shape), (Kind::Rectangle, Some(ref_editor::ShapeKind::Rectangle)));
        let ellipse = at("markup-draw-sketch-ellipse");
        assert_eq!((ellipse.kind, ellipse.shape), (Kind::Ellipse, Some(ref_editor::ShapeKind::Ellipse)));
        let arrow = at("markup-draw-sketch-arrow");
        assert_eq!(arrow.kind, Kind::Path);
        assert_eq!(arrow.points.len(), 2);
        assert_eq!(arrow.heads(), [ref_editor::LineEnd::None, ref_editor::LineEnd::Arrow]);
        let star = at("markup-draw-sketch-star");
        assert_eq!((star.kind, star.shape), (Kind::Rectangle, Some(ref_editor::ShapeKind::Star)));
        assert_eq!(star.shape_points, Some(5));

        let ellipse_image = at("markup-draw-ellipse-image");
        assert!(ellipse_image.crop.is_some());
        assert_eq!(ellipse_image.crop_shape, ref_editor::CropShape::Ellipse);
        assert!(ellipse_image.crop_mask.is_none());
        assert!(!ellipse_image.flip_x);

        let lasso_image = at("markup-draw-lasso-image");
        let lasso_label = at("markup-draw-lasso-label");
        assert!(lasso_label.x >= lasso_image.x + lasso_image.width / 3.0);
        assert!(lasso_image.crop.is_some());
        assert_eq!(lasso_image.crop_shape, ref_editor::CropShape::Lasso);
        let mask = lasso_image.crop_mask.as_ref().expect("lasso crop outline");
        assert!(mask.len() >= 3 && mask.iter().flatten().all(|v| (0. ..=1.).contains(v)));
        assert!(lasso_image.flip_x, "one cropped image is flipped");
    }

    #[test]
    fn markup_draw_opens_at_100_percent_with_nothing_selected() {
        let (mut core, _, _) = library::tests::setup();
        let effects = markup_draw(&mut core);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert!(core.board().is_some(), "board did not open");
        assert_eq!(core.board().unwrap().items().len(), markup_draw_items().len());
        assert!(core.selection.is_empty());
        assert_eq!(core.camera.zoom, 1.);
    }

    #[test]
    fn markup_draw_media_keeps_the_crops_and_flip() {
        let (mut core, _, _) = library::tests::setup();
        let effects = markup_draw(&mut core);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        for name in MARKUP_DRAW_MEDIA {
            let bytes = std::fs::read(format!(
                "{}/../../docs/design/final/fixture-art/{name}", env!("CARGO_MANIFEST_DIR")
            )).unwrap();
            library::tests::successful(import_media(&mut core, name, bytes));
        }
        library::tests::successful(place_imported(&mut core));

        let board = core.board().unwrap();
        let by_name = |name: &str| board.items().into_iter().find(|n| n.name == name)
            .unwrap_or_else(|| panic!("missing {name}"));
        let ellipse = by_name(MARKUP_DRAW_ELLIPSE_CROP);
        assert!(ellipse.asset.is_some(), "media did not reach the ellipse placeholder");
        assert_eq!(ellipse.crop_shape, ref_editor::CropShape::Ellipse);
        assert!(ellipse.crop.is_some() && ellipse.crop_mask.is_none());
        let lasso = by_name(MARKUP_DRAW_LASSO_CROP);
        assert!(lasso.asset.is_some(), "media did not reach the lasso placeholder");
        assert_eq!(lasso.crop_shape, ref_editor::CropShape::Lasso);
        assert!(lasso.crop_mask.is_some() && lasso.flip_x);
    }
}
