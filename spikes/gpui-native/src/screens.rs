//! Debug-only screen fixtures selected with `MIREF_SCREEN`.
use crate::Studio;
use gpui_kit::{Context, Window};
use ref_core::action::Action;
use ref_core::auth;
use ref_core::net;
use ref_core::gesture::{Button, Pointer};
use ref_core::settings::UpdateStatus;
use ref_core::{Event, Effect};
use std::io::Write;

const SCREEN_NAMES: &[&str] = &[
    "01-home", "02-home-empty", "03-settings", "04-shortcuts", "05-about", "05-about-checking", "10-board",
    "11-board-working", "12-focus-mode", "13-overlay-mode", "14-slideshow", "15-selection-image",
    "16-selection-text", "17-properties", "18-context-menu", "19-main-menu", "20-table",
    "21-markup", "21-markup-options", "21-markup-line", "21-markup-shapes", "21-comments",
    "22-markup-draw", "22-markup-select-menu", "22-markup-draw-menu", "22-markup-crop", "22-layers",
    "23-markup-adjust", "23-media-player",
    "24-crop-rotate", "24-rotate", "25-arrange", "26-empty-board",
    "27-busy-update", "30-versions", "31-share-signed-out", "32-share-owner", "33-share-guest-waiting",
    "34-access-alerts", "35-lan", "36-import-media", "37-import-pur", "38-toasts", "39-share-guest-link",
    "40-shared-boards",
    "41-trash",
    "42-delete-board",
    "43-share-guest-opening",
    "44-loading-pictures",
];

fn ui_state(studio: &Studio) -> ref_core::action::State { studio.core.ui_state(false, false) }

fn run(studio: &mut Studio, action: Action) {
    let state = ui_state(studio);
    let _ = studio.core.dispatch(Event::Run(action), &state);
}

/// Import the plate art, leaving out the files in `skip` whose plates hold other media.
fn import_board_media(studio: &mut Studio, skip: &[&str]) {
    // Plates cropped from the approved demo, so the canvas compares like for like.
    const BYTES: [&[u8]; 9] = [
        include_bytes!("../../../docs/design/final/fixture-art/ghost_captain_silhouette.png"),
        include_bytes!("../../../docs/design/final/fixture-art/kraken_spirit_key.png"),
        include_bytes!("../../../docs/design/final/fixture-art/ghost_ship_moonlight_v04.png"),
        include_bytes!("../../../docs/design/final/fixture-art/storm_crimson_key.png"),
        include_bytes!("../../../docs/design/final/fixture-art/submerged_cave_key.png"),
        include_bytes!("../../../docs/design/final/fixture-art/kraken_chest_sym.png"),
        include_bytes!("../../../docs/design/final/fixture-art/ghost_compass_emblem.png"),
        include_bytes!("../../../docs/design/final/fixture-art/gems.png"),
        include_bytes!("../../../docs/design/final/fixture-art/hud.png"),
    ];
    for ((name, _), bytes) in ref_core::fixtures::ART.iter().zip(BYTES) {
        if skip.contains(name) { continue }
        let state = ui_state(studio);
        let _ = studio.core.dispatch(Event::File {
            purpose: "add-media".into(), name: (*name).into(), bytes: bytes.to_vec(),
        }, &state);
    }
}

/// Import only the files referenced by this board's persisted image placeholders.
fn import_home_media(studio: &mut Studio) {
    const ART: &[(&str, &[u8])] = &[
        ("home-0-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-0.png")),
        ("home-0-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-1.png")),
        ("home-0-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-2.png")),
        ("home-0-3.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-3.png")),
        ("home-0-4.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-4.png")),
        ("home-0-5.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-5.png")),
        ("home-0-6.png", include_bytes!("../../../docs/design/final/fixture-art/home-0-6.png")),
        ("home-1-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-1-0.png")),
        ("home-1-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-1-1.png")),
        ("home-1-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-1-2.png")),
        ("home-1-3.png", include_bytes!("../../../docs/design/final/fixture-art/home-1-3.png")),
        ("home-1-4.png", include_bytes!("../../../docs/design/final/fixture-art/home-1-4.png")),
        ("home-2-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-2-0.png")),
        ("home-2-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-2-1.png")),
        ("home-2-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-2-2.png")),
        ("home-3-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-3-0.png")),
        ("home-3-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-3-1.png")),
        ("home-3-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-3-2.png")),
        ("home-4-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-4-0.png")),
        ("home-4-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-4-1.png")),
        ("home-4-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-4-2.png")),
        ("home-5-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-5-0.png")),
        ("home-5-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-5-1.png")),
        ("home-5-2.png", include_bytes!("../../../docs/design/final/fixture-art/home-5-2.png")),
        ("home-6-0.png", include_bytes!("../../../docs/design/final/fixture-art/home-6-0.png")),
        ("home-6-1.png", include_bytes!("../../../docs/design/final/fixture-art/home-6-1.png")),
    ];
    for &(name, bytes) in ART {
        let needed = studio.core.board().is_some_and(|b| b.items().iter().any(|n| n.asset.is_none() && n.text == name));
        if needed { let _ = ref_core::fixtures::import_media(&mut studio.core, name, bytes.to_vec()); }
    }
}

fn import_home_thumbnails(studio: &mut Studio) {
    let meta = ref_core::fixtures::library_meta(&studio.core);
    let ids: Vec<String> = ref_core::library::list(&studio.core).into_iter().map(|b| b.id).collect();
    let first = studio.core.board_id().map(str::to_owned);
    for id in ids {
        let _ = ref_core::library::open(&mut studio.core, &id);
        import_home_media(studio);
        let _ = ref_core::fixtures::place_imported(&mut studio.core);
        ref_core::fixtures::close_to_library(&mut studio.core, &id);
    }
    if let Some(first) = first { ref_core::fixtures::close_to_library(&mut studio.core, &first); }
    ref_core::fixtures::restore_library_meta(&mut studio.core, meta);
}

fn remote(studio: &mut Studio, screen: &str) {
    let board = studio.core.board_id().unwrap_or("fixture").to_owned();
    if matches!(screen, "32-share-owner" | "33-share-guest-waiting" | "34-access-alerts") {
        let state = ui_state(studio);
        let _ = studio.core.dispatch(Event::Net(net::In::PeerSeen {
            board, node: "guest-node".into(),
        }), &state);
    }
}

/// The harness clock: 2026-11-19 20:00 UTC, shown as local time with no offset.
pub(crate) const SCREEN_NOW_MS: u64 = 1_795_118_400_000;

fn open_markup_adjust(core: &mut ref_core::Core) {
    use ref_core::ui::{Panel, Value};
    for (id, value) in [
        ("sel:adjust", Value::Click),
        ("sel:adjust:exposure", Value::Number(0.35)),
        ("sel:adjust:exposure", Value::Click),
        ("sel:adjust:saturation", Value::Number(0.35)),
        ("sel:adjust:saturation", Value::Click),
    ] {
        let _ = core.dispatch(Event::Ui(Panel::Selection, id.into(), value), &core.ui_state(false, false));
    }
}

#[cfg(test)]
#[test]
fn markup_adjust_screen_commits_both_controls_and_leaves_the_panel_open() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::FileStore::with_root(dir.path().to_owned());
    let mut core = ref_core::Core::new(Box::new(store), 1);
    ref_core::fixtures::open_board(&mut core);
    ref_core::fixtures::select_named(&mut core, &[ref_core::fixtures::HERO]);
    open_markup_adjust(&mut core);

    assert!(SCREEN_NAMES.contains(&"23-markup-adjust"));
    assert_eq!(core.open_popover(), Some("sel:adjust:popover"));
    let hero = core.board().unwrap().committed(&core.selection()[0]).unwrap();
    let adjust = hero.adjust.unwrap();
    assert_eq!((adjust.exposure, adjust.saturation), (0.35, 0.35));

    // Verify 23-markup-adjust geometry (1440x900 + demo_camera): Adjust Color opens beside hero
    // with full height instead of collapsing into the narrow gap between the bar and the image.
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &state);
    ref_core::fixtures::demo_camera(&mut core);
    let window = [1440., 900.];
    let bar_size = [780., 40.];
    let (item_box, _) = ref_core::panels::selection::selection_anchor(&core).expect("hero anchor");
    let (bar_pos, _) = ref_core::panels::selection::toolbar_position(&core, bar_size, window).expect("bar pos");
    let bar = [bar_pos[0], bar_pos[1], bar_size[0], bar_size[1]];
    let width = ref_core::panels::selection::ADJUST_POPOVER_WIDTH + 2. * ref_core::theme::BORDER_W;
    let layout = ref_core::panels::selection::adjust_popover_layout(
        bar,
        bar[0] + 500.,
        item_box,
        width,
        ref_core::panels::selection::ADJUST_POPOVER_PREFERRED_HEIGHT,
        window,
        ref_core::theme::SPACE_6,
    );
    assert_eq!(layout.side, None, "23-markup-adjust must place popover beside hero: item={item_box:?} bar={bar:?} layout={layout:?}");
    assert!(layout.max_height >= ref_core::panels::selection::ADJUST_POPOVER_PREFERRED_HEIGHT);
    let pop = [layout.pos[0], layout.pos[1], width, ref_core::panels::selection::ADJUST_POPOVER_PREFERRED_HEIGHT];
    let overlaps = |a: [f32; 4], b: [f32; 4]| {
        (a[0] + a[2]).min(b[0] + b[2]) > a[0].max(b[0])
            && (a[1] + a[3]).min(b[1] + b[3]) > a[1].max(b[1])
    };
    assert!(!overlaps(pop, item_box), "popover {pop:?} must not cover hero {item_box:?}");
    assert!(!overlaps(pop, bar), "popover {pop:?} must not cover bar {bar:?}");
}

/// Apply a named approved-demo state after the Studio has been constructed.
pub(crate) fn apply(studio: &mut Studio, screen: &str, window: &mut Window, cx: &mut Context<Studio>) {
    if !SCREEN_NAMES.contains(&screen) {
        studio.core.push_error(format!("Unknown MIREF_SCREEN {screen}"), "");
        return;
    }
    let state = ui_state(studio);
    let _ = studio.core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &state);
    match screen {
        "01-home" => {
            ref_core::fixtures::sign_in_demo(&mut studio.core);
            ref_core::fixtures::home_library(&mut studio.core);
            import_home_thumbnails(studio);
        }
        "40-shared-boards" => {
            ref_core::fixtures::sign_in_demo(&mut studio.core);
            ref_core::fixtures::home_library(&mut studio.core);
            import_home_thumbnails(studio);
            ref_core::fixtures::shared_boards(&mut studio.core);
        }
        "41-trash" | "42-delete-board" => {
            ref_core::fixtures::sign_in_demo(&mut studio.core);
            ref_core::fixtures::home_library(&mut studio.core);
            import_home_thumbnails(studio);
            if screen == "41-trash" { ref_core::fixtures::trash(&mut studio.core); }
            else { ref_core::fixtures::delete_shared_board(&mut studio.core); }
        }
        "02-home-empty" => {
            ref_core::fixtures::sign_in_demo(&mut studio.core);
        }
        "03-settings" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            let state = ui_state(studio);
            let _ = studio.core.dispatch(Event::Set("selectAllOnEdit".into(), ref_core::settings::Value::Bool(true)), &state);
            let state = ui_state(studio);
            let _ = studio.core.dispatch(Event::Set("textureBudget".into(), ref_core::settings::Value::Int(192)), &state);
            run(studio, Action::OpenSettings);
        }
        "04-shortcuts" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            run(studio, Action::OpenShortcuts);
        }
        "05-about" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            run(studio, Action::OpenAbout);
            ref_core::fixtures::about_update(&mut studio.core);
        }
        "05-about-checking" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            run(studio, Action::OpenAbout);
            let state = ui_state(studio);
            let _ = studio.core.dispatch(Event::UpdateStatus(UpdateStatus::Checking), &state);
        }
        "36-import-media" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            ref_core::fixtures::import_media_url(&mut studio.core);
        }
        "37-import-pur" => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            ref_core::fixtures::import_progress(&mut studio.core);
        }
        "21-markup" | "21-markup-options" | "21-markup-line" | "21-markup-shapes" => {
            let _ = ref_core::fixtures::markup_demo(&mut studio.core);
            if matches!(screen, "21-markup-options" | "21-markup-line") {
                // Nothing selected: the Tool Options Bar shows the next-draw defaults.
                ref_core::fixtures::clear_selection(&mut studio.core);
                if screen == "21-markup-options" {
                    // Star exercises both the shared stroke/fill/Aa controls and the Points stepper the web bar shows.
                    run(studio, Action::ShapeTool(ref_core::tool::ShapeTool::Star));
                } else {
                    // A line tool supports arrowheads, so the popover shows all Preview-style sections.
                    run(studio, Action::Tool(ref_core::tool::Tool::Connector));
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(
                        ref_core::ui::Panel::Selection,
                        "sel:line:trigger".into(),
                        ref_core::ui::Value::Click,
                    ), &state);
                }
            }
            if screen == "21-markup-shapes" {
                let state = ui_state(studio);
                let _ = studio.core.dispatch(Event::Ui(
                    ref_core::ui::Panel::Dock,
                    "dock:shapes:trigger".into(),
                    ref_core::ui::Value::Click,
                ), &state);
            }
        }
        "22-markup-draw" | "22-markup-select-menu" | "22-markup-draw-menu" | "22-markup-crop" => {
            let _ = ref_core::fixtures::markup_draw(&mut studio.core);
            const MEDIA: [&[u8]; 2] = [
                include_bytes!("../../../docs/design/final/fixture-art/ghost_ship_moonlight_v04.png"),
                include_bytes!("../../../docs/design/final/fixture-art/submerged_cave_key.png"),
            ];
            for (name, bytes) in ref_core::fixtures::MARKUP_DRAW_MEDIA.into_iter().zip(MEDIA) {
                let _ = ref_core::fixtures::import_media(&mut studio.core, name, bytes.to_vec());
            }
            let _ = ref_core::fixtures::place_imported(&mut studio.core);
            ref_core::fixtures::clear_selection(&mut studio.core);
            match screen {
                "22-markup-select-menu" => {
                    // Elliptical is the row's active state, so Select must be the active tool too.
                    run(studio, Action::Tool(ref_core::tool::Tool::Select));
                    run(studio, Action::SelectMode(ref_core::tool::SelectMode::Ellipse));
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(
                        ref_core::ui::Panel::Dock,
                        "dock:select:trigger".into(),
                        ref_core::ui::Value::Click,
                    ), &state);
                }
                "22-markup-draw-menu" => {
                    run(studio, Action::Tool(ref_core::tool::Tool::Draw));
                    run(studio, Action::DrawMode(ref_core::tool::DrawMode::Pen));
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(
                        ref_core::ui::Panel::Dock,
                        "dock:draw:trigger".into(),
                        ref_core::ui::Value::Click,
                    ), &state);
                }
                "22-markup-crop" => {
                    ref_core::fixtures::select_named(
                        &mut studio.core, &[ref_core::fixtures::MARKUP_DRAW_ELLIPSE_CROP],
                    );
                    run(studio, Action::Crop);
                    run(studio, Action::CropShape(ref_editor::CropShape::Ellipse));
                }
                _ => {}
            }
        }
        _ => {
            let _ = ref_core::fixtures::open_board(&mut studio.core);
            if screen == "23-media-player" {
                let _ = ref_core::fixtures::motion_plates(&mut studio.core);
                const MOTION: [&[u8]; 2] = [
                    include_bytes!("../../../docs/design/final/fixture-art/galleon_sail_loop_v03.mp4"),
                    include_bytes!("../../../docs/design/final/fixture-art/storm_crimson_loop.gif"),
                ];
                for ((_, name), bytes) in ref_core::fixtures::MOTION.iter().zip(MOTION) {
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::File {
                        purpose: "add-media".into(), name: (*name).into(), bytes: bytes.to_vec(),
                    }, &state);
                }
            }
            if screen == "17-properties" {
                let _ = ref_core::fixtures::video_hero(&mut studio.core);
                let state = ui_state(studio);
                let _ = studio.core.dispatch(Event::File {
                    purpose: "add-media".into(), name: ref_core::fixtures::VIDEO_HERO.into(),
                    bytes: include_bytes!("../../../docs/design/final/fixture-art/galleon_sail_loop_v03.mp4").to_vec(),
                }, &state);
            }
            let skip: &[&str] = match screen {
                "23-media-player" => &["ghost_ship_moonlight_v04.png", "storm_crimson_key.png"],
                "17-properties" => &["ghost_ship_moonlight_v04.png"],
                _ => &[],
            };
            import_board_media(studio, skip);
            let _ = ref_core::fixtures::place_imported(&mut studio.core);
            ref_core::fixtures::clear_selection(&mut studio.core);
            ref_core::fixtures::demo_camera(&mut studio.core);
            let _ = ref_core::fixtures::board_comments(&mut studio.core);
            // Demo pointers in demo pixels: 0 Ana Nguyen, 1 Minh Le.
            let cursors: &[(usize, [f64; 2])] = match screen {
                "10-board" => &[(0, [1134., 232.]), (1, [244., 430.])],
                "11-board-working" => &[(0, [1140., 232.])],
                "20-table" => &[(1, [1172., 318.])],
                _ => &[],
            };
            if !matches!(screen, "26-empty-board" | "30-versions" | "31-share-signed-out" | "33-share-guest-waiting" | "43-share-guest-opening") {
                ref_core::fixtures::peers(&mut studio.core, cursors);
            }
            if matches!(screen, "14-slideshow" | "15-selection-image" | "17-properties" | "18-context-menu" | "19-main-menu"
                | "21-comments" | "22-layers" | "23-markup-adjust" | "24-crop-rotate") {
                ref_core::fixtures::select_named(&mut studio.core, &[ref_core::fixtures::HERO]);
            }
            match screen {
                "11-board-working" => {
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Set("snap".into(), ref_core::settings::Value::Bool(true)), &state);
                    let _ = studio.core.dispatch(Event::Set("gridSize".into(), ref_core::settings::Value::Int(8)), &state);
                    ref_core::fixtures::select_named(&mut studio.core, &[ref_core::fixtures::HERO]);
                    let hero = studio.core.board().unwrap().items().into_iter()
                        .find(|n| n.name == ref_core::fixtures::HERO).unwrap();
                    let at = studio.core.camera().to_screen([hero.x + hero.width / 2., hero.y + hero.height / 2.]);
                    let pointer = |at| Pointer { at, button: Button::Left, shift: false, alt: false,
                        cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None };
                    let _ = studio.core.dispatch(Event::PointerDown(pointer(at)), &state);
                    let _ = studio.core.dispatch(Event::PointerMove(pointer([at[0] + 32., at[1] + 15.])), &state);
                }
                "12-focus-mode" => {
                    // Without the top islands the demo sits 12px higher.
                    ref_core::fixtures::pan(&mut studio.core, [0., -12.]);
                    run(studio, Action::FocusMode);
                }
                "13-overlay-mode" => {
                    let state = ui_state(studio);
                    for effect in studio.core.dispatch(Event::Run(Action::OverlayMode), &state) {
                        if let Effect::Window { level, transparent, click_through, opacity } = effect {
                            crate::platform::set_window_flags(window, level, transparent, click_through, opacity);
                        }
                    }
                }
                "14-slideshow" => run(studio, Action::Slideshow),
                "15-selection-image" => ref_core::fixtures::show_hero_label(&mut studio.core),
                "23-markup-adjust" => open_markup_adjust(&mut studio.core),
                "16-selection-text" => { ref_core::fixtures::text_demo(&mut studio.core); },
                "17-properties" => {
                    // The video is selected and paused, so the panel offers Play video.
                    ref_core::fixtures::select_named(&mut studio.core, &[ref_core::fixtures::VIDEO_HERO]);
                    let id = studio.core.selection().first().cloned().unwrap_or_default();
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::MediaProgress { id, playing: false, time: 0., duration: 18. }, &state);
                    run(studio, Action::OpenProperties);
                }
                "18-context-menu" => {
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(
                        ref_core::ui::Panel::ContextMenu, "ctx:open:740,212".into(), ref_core::ui::Value::Click,
                    ), &state);
                }
                "19-main-menu" => {
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(ref_core::ui::Panel::MainMenu,
                        "menu:top:object".into(), ref_core::ui::Value::Click), &state);
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(ref_core::ui::Panel::MainMenu,
                        "menu:sub:object:align".into(), ref_core::ui::Value::Click), &state);
                }
                "20-table" => {
                    ref_core::fixtures::table_camera(&mut studio.core);
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Ui(
                        ref_core::ui::Panel::Table, "table:row-handle:2".into(), ref_core::ui::Value::Click,
                    ), &state);
                }
                "21-comments" => {
                    // The demo pans the hero cluster to the left to make room for both comment panels.
                    ref_core::fixtures::pan(&mut studio.core, [-264., 6.]);
                    run(studio, Action::OpenComments);
                    ref_core::fixtures::hero_comments(&mut studio.core);
                }
                "22-layers" => run(studio, Action::ToggleLayers),
                "24-crop-rotate" => ref_core::fixtures::crop_demo(&mut studio.core),
                "24-rotate" => {
                    // The demo's companion state: the chest turned to -15 degrees with Shift held from its top rotate zone.
                    let state = ui_state(studio);
                    let chest = studio.core.board().unwrap().items().into_iter()
                        .find(|n| n.name == "kraken_chest_sym.png").unwrap().clone();
                    let cam = studio.core.camera();
                    let center = cam.to_screen([chest.x + chest.width / 2., chest.y + chest.height / 2.]);
                    let pointer = |at, shift| Pointer { at, button: Button::Left, shift, alt: false,
                        cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None };
                    let _ = studio.core.dispatch(Event::PointerDown(pointer(center, false)), &state);
                    let _ = studio.core.dispatch(Event::PointerUp(pointer(center, false)), &state);
                    let zone = ref_core::select::overlay(&chest, &cam, studio.core.source_size(&chest))
                        .rotate_zones
                        .into_iter()
                        .find(|z| z.edge == ref_core::select::RotateEdge::Top)
                        .unwrap()
                        .center;
                    let (s, c) = (-15f64).to_radians().sin_cos();
                    let [dx, dy] = [zone[0] - center[0], zone[1] - center[1]];
                    let turned = [center[0] + dx * c - dy * s, center[1] + dx * s + dy * c];
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::PointerDown(pointer(zone, true)), &state);
                    let _ = studio.core.dispatch(Event::PointerMove(pointer(turned, true)), &state);
                }
                "25-arrange" => ref_core::fixtures::arrange_demo(&mut studio.core),
                "26-empty-board" => {
                    let empty = ref_core::doc::Board::from_items("Untitled board", Vec::new(), 8).unwrap();
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::Open(empty), &state);
                    let _ = studio.core.set_dragging_files(true, Some(("concept_lighting_v02.png".into(), 3)));
                    studio.held_file_drag = true;
                }
                "27-busy-update" => {
                    let _ = studio.core.set_busy(Some("Importing 3 of 8: ghost_ship_lighting_v05.png".into()));
                    let _ = studio.core.set_startup_error(Some((
                        "Could not open local workspace storage".into(),
                        "Another studio window held a lock on the board cache. Retry to reconnect.".into(),
                    )));
                    let state = ui_state(studio);
                    let _ = studio.core.dispatch(Event::UpdateStatus(UpdateStatus::Ready {
                        version: "2.4.1".into(), notes: String::new(),
                    }), &state);
                }
                "30-versions" => {
                    ref_core::versions::seed_fixture(&mut studio.core);
                    run(studio, Action::VersionHistory);
                }
                "31-share-signed-out" | "32-share-owner" | "33-share-guest-waiting" => {
                    run(studio, Action::Share);
                    if screen == "32-share-owner" {
                        let state = ui_state(studio);
                        let _ = studio.core.dispatch(Event::Auth(auth::In::Status {
                            user: Some(auth::User {
                                sub: "demo-wayne".into(), email: "mai@example.com".into(), name: "Mai Tran".into(),
                                picture: String::new(),
                            }), client_id: "demo-client".into(),
                        }), &state);
                        ref_core::fixtures::share_owner(&mut studio.core);
                    } else if screen == "33-share-guest-waiting" {
                        ref_core::fixtures::share_guest_waiting(&mut studio.core);
                    }
                    remote(studio, screen);
                }
                "39-share-guest-link" => { run(studio, Action::Share); ref_core::fixtures::share_guest_link(&mut studio.core); }
                "43-share-guest-opening" => { run(studio, Action::Share); ref_core::fixtures::share_guest_opening(&mut studio.core); }
                "44-loading-pictures" => ref_core::fixtures::loading_pictures(&mut studio.core),
                "34-access-alerts" => { ref_core::fixtures::share_access_alerts(&mut studio.core); remote(studio, screen); }
                "35-lan" => { run(studio, Action::LanSync); ref_core::fixtures::lan_session(&mut studio.core); remote(studio, screen); }
                "38-toasts" => {
                    use ref_core::panels::toasts;
                    toasts::set_version_alert(&mut studio.core, "Ana Nguyen", 12);
                    toasts::push_notice(&mut studio.core, "Link copied", "Send the link to the people you want to invite.");
                    toasts::push_error(&mut studio.core, "Could not export PureRef file",
                        "Not enough free disk space on Macintosh HD (142 MiB required).");
                }
                _ => {}
            }
            if screen == "23-media-player" {
                ref_core::fixtures::select_named(&mut studio.core, &[ref_core::fixtures::MOTION[0].1]);
                run(studio, Action::OpenPlayer);
                let id = studio.core.selection().first().cloned().unwrap_or_default();
                let state = ui_state(studio);
                let _ = studio.core.dispatch(Event::MediaProgress {
                    id, playing: true, time: 8., duration: 18.,
                }, &state);
                let gif = studio.core.board().and_then(|b| b.items().into_iter()
                    .find(|n| n.name == ref_core::fixtures::MOTION[1].1).map(|n| n.id.clone())).unwrap_or_default();
                let state = ui_state(studio);
                let _ = studio.core.dispatch(Event::MediaProgress { id: gif, playing: true, time: 13., duration: 24. }, &state);
            }
        }
    }
    let state = ui_state(studio);
    let effects = studio.core.dispatch(Event::Tick, &state);
    if effects.iter().any(|effect| matches!(effect, Effect::Error(_))) {
        studio.core.push_error(ref_core::i18n::tr("Save failed"), "");
    }
    // After the autosave above, so the title island keeps the failed save.
    if screen == "27-busy-update" { ref_core::fixtures::save_failed(&mut studio.core); }
    // The renderer reads media from the open board's folder.
    if studio.core.board().is_some() { studio.on_board_changed(window, cx); }
    // An occluded window stops presenting Metal frames, so the capture needs it in front.
    cx.activate(true);
    window.activate_window();
    studio.fitted = true;
    if screen == "16-selection-text" {
        studio.dispatch_event(Event::Run(Action::EditText), window, cx);
    }
    // Fixture edits skip the effect loop, so the canvas is rebuilt from the board as a whole.
    studio.send_all();
    studio.send_view();
    if screen == "20-table" {
        // The demo edits the "In review" cell; its input exists only after the first frame.
        let timer = cx.background_executor().timer(std::time::Duration::from_millis(300));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |studio, window, cx| {
                let cell_key = studio
                    .core
                    .editing_table()
                    .or_else(|| studio.core.selection().first().map(String::as_str))
                    .map(|tid| ref_core::panels::table::cell_id(tid, 2, 2));
                if let Some(key) = cell_key
                    && let Some(input) = studio.ui_inputs.get(&key).cloned()
                {
                    input.update(cx, |s, cx| s.focus(window, cx));
                }
            });
        }).detach();
    }
    println!("MIREF_SCREEN_READY");
    let _ = std::io::stdout().flush();
    cx.notify();
    // Canvas text rasters under a per-frame budget and an idle screen fixture does not request more
    // frames, so labels late in the board would be missing from captures. Re-send the scene for a
    // 1.5 s while the capture script settles.
    cx.spawn(async move |this, cx| {
        for _ in 0..25 {
            cx.background_executor().timer(std::time::Duration::from_millis(60)).await;
            if this.update(cx, |studio, cx| {
                studio.send_all();
                cx.notify();
            }).is_err() {
                break;
            }
        }
    })
    .detach();
}
