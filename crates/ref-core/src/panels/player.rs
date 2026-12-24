//! Floating media playback bar for active GIF and video items (`23-media-player.html`).
use crate::action::Action;
use crate::i18n::{tr, tr_key, trf};
use crate::ui::{ButtonKind, Node, Tone, Value, Widget};
use crate::{Core, Effect, media, sync, theme};
use ref_editor::Kind;

/// Tooltip shown on the playback speed cycle button (`player:speed`).
pub const SPEED_TOOLTIP: &str = tr_key("Playback speed");

/// Place a measured player beneath its media, or above when it does not fit below.
/// `media_box` and `area` are screen-space `[x, y, width, height]` rectangles.
pub fn place(media_box: [f32; 4], size: [f32; 2], area: [f32; 4]) -> [f32; 2] {
    let gap = theme::SPACE_8;
    let below = media_box[1] + media_box[3] + gap;
    let y = if below + size[1] > area[1] + area[3] {
        media_box[1] - gap - size[1]
    } else {
        below
    };
    let x = media_box[0] + (media_box[2] - size[0]) / 2.;
    let clamp = |v: f32, min: f32, max: f32| v.round().clamp(min, max.max(min));
    [clamp(x, area[0], area[0] + area[2] - size[0]), clamp(y, area[1], area[1] + area[3] - size[1])]
}

/// Position the player for its active media, using the same preview and camera as the canvas.
pub fn position(core: &Core, size: [f32; 2], area: [f32; 4]) -> Option<[f32; 2]> {
    Some(place(media_screen_box(core)?, size, area))
}

/// Active media bounds for shells that measure the player during layout.
pub fn media_screen_box(core: &Core) -> Option<[f32; 4]> {
    if !core.board_visible() {
        return None;
    }
    let item = core.render_item_by_id(core.active_media()?)?;
    if !core.modes().shows(&item) {
        return None;
    }
    Some(crate::panels::selection::screen_box(&item, core.shown_camera()))
}

/// Build the floating media playback bar when a GIF or video item is active, or `None` otherwise.
pub fn build(core: &Core) -> Option<Node> {
    let active_id = core.media.active.as_deref()?;
    let item = core.board.as_ref()?.get(active_id)?;
    if !matches!(item.kind, Kind::Gif | Kind::Video) {
        return None;
    }
    let pb = core.media.playback.get(active_id).cloned().unwrap_or_default();
    let name = if item.name.trim().is_empty() {
        if item.kind == Kind::Gif { "GIF".to_owned() } else { tr("Video").into_owned() }
    } else {
        item.name.clone()
    };
    let has_asset = item.asset.is_some();

    let mut children = vec![
        Node::leaf(
            "player:prev-frame",
            Widget::IconButton {
                icon: "chevron-left.svg".into(),
                tooltip: tr("Previous frame").into_owned(),
                selected: false,
                disabled: false,
            },
        ),
        Node::leaf(
            "player:toggle",
            Widget::IconButton {
                icon: if pb.playing { "pause.svg" } else { "play.svg" }.into(),
                tooltip: if pb.playing { tr("Pause") } else { tr("Play") }.into_owned(),
                selected: pb.playing,
                disabled: false,
            },
        ),
        Node::leaf(
            "player:next-frame",
            Widget::IconButton {
                icon: "chevron-right.svg".into(),
                tooltip: tr("Next frame").into_owned(),
                selected: false,
                disabled: false,
            },
        ),
        Node::leaf(
            "player:restart",
            Widget::IconButton {
                icon: "reset.svg".into(),
                tooltip: tr("Restart").into_owned(),
                selected: false,
                disabled: false,
            },
        ),
        Node::leaf("player:sep-1", Widget::Divider),
        Node::leaf("player:name", Widget::Text { text: name, tone: Tone::Normal }),
    ];

    if item.kind == Kind::Video {
        let max_dur = if pb.duration > 0.0 { pb.duration } else { 1.0 };
        children.push(Node::leaf(
            "player:current",
            Widget::Kbd { keys: media::format_time(pb.time), boxed: false },
        ));
        children.push(Node::leaf(
            "player:seek",
            Widget::Slider {
                label: tr("Video position").into_owned(),
                value: pb.time.clamp(0.0, max_dur) as f32,
                min: 0.0,
                max: max_dur as f32,
                display: String::new(),
                disabled: false,
            },
        ));
        children.push(Node::leaf(
            "player:duration",
            Widget::Kbd { keys: media::format_time(pb.duration), boxed: false },
        ));
    } else {
        let total = pb.duration.round().max(1.0) as u64;
        let frame = (pb.time.floor().max(0.0) as u64 + 1).min(total);
        let frame_s = frame.to_string();
        let total_s = total.to_string();
        children.push(Node::leaf(
            "player:frames",
            Widget::Kbd { keys: trf("Frame {frame}/{total}", &[("frame", &frame_s), ("total", &total_s)]), boxed: false },
        ));
        if total > 1 {
            children.push(Node::leaf(
                "player:seek",
                Widget::Slider {
                    label: tr("Frame position").into_owned(),
                    value: pb.time.clamp(0.0, (total - 1) as f64) as f32,
                    min: 0.0,
                    max: (total - 1) as f32,
                    display: String::new(),
                    disabled: false,
                },
            ));
        }
    }

    children.push(Node::leaf("player:sep-2", Widget::Divider));
    children.push(Node::leaf(
        "player:loop",
        Widget::IconButton {
            icon: "loop.svg".into(),
            tooltip: tr("Loop playback").into_owned(),
            selected: pb.looping,
            disabled: false,
        },
    ));

    if item.kind == Kind::Video {
        children.push(Node::leaf(
            "player:mute",
            Widget::IconButton {
                icon: "volume.svg".into(),
                tooltip: if pb.muted { tr("Unmute audio") } else { tr("Mute") }.into_owned(),
                selected: pb.muted,
                disabled: false,
            },
        ));
        children.push(Node::leaf(
            "player:volume",
            Widget::Slider {
                label: tr("Volume").into_owned(),
                value: if pb.muted { 0.0 } else { pb.volume.clamp(0.0, 1.0) as f32 },
                min: 0.0,
                max: 1.0,
                display: String::new(),
                disabled: false,
            },
        ));
    }

    children.push(Node::leaf(
        "player:speed",
        Widget::ActionButton {
            label: media::format_speed(pb.speed),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: false,
        },
    ));
    children.push(Node::leaf(
        "player:copy-frame",
        Widget::IconButton {
            icon: "duplicate.svg".into(),
            tooltip: tr("Copy frame").into_owned(),
            selected: false,
            disabled: !has_asset || !core.caps.allows(Action::CopyFrame),
        },
    ));
    children.push(Node::leaf(
        "player:extract-frame",
        Widget::IconButton {
            icon: "attach-image.svg".into(),
            tooltip: tr("Extract frame to board").into_owned(),
            selected: false,
            disabled: !has_asset || !core.caps.edit || sync::read_only(core),
        },
    ));
    children.push(Node::leaf("player:sep-3", Widget::Divider));
    children.push(Node::leaf(
        "player:stop",
        Widget::IconButton {
            icon: "close.svg".into(),
            tooltip: tr("Stop media").into_owned(),
            selected: false,
            disabled: false,
        },
    ));

    Some(Node::with("player", Widget::Island { solid: true, gap: theme::SPACE_6 }, children))
}

/// Apply a user interaction on the floating media playback bar.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    let Some(active_id) = core.media.active.clone() else {
        return Vec::new();
    };
    match (id, value) {
        ("player:prev-frame", Value::Click) => media::step_frame_id(core, &active_id, -1),
        ("player:toggle", Value::Click) => media::toggle(core, &active_id),
        ("player:next-frame", Value::Click) => media::step_frame_id(core, &active_id, 1),
        ("player:restart", Value::Click) => media::restart(core, &active_id),
        ("player:seek", Value::Number(time)) => media::seek(core, &active_id, time),
        ("player:loop", Value::Click) => media::toggle_loop(core, &active_id),
        ("player:mute", Value::Click) => media::toggle_mute(core, &active_id),
        ("player:volume", Value::Number(vol)) => media::set_volume(core, &active_id, vol),
        ("player:speed", Value::Click) => media::cycle_speed(core, &active_id),
        ("player:copy-frame", Value::Click) => media::copy_frame_id(core, &active_id),
        ("player:extract-frame", Value::Click) => media::extract_frame_id(core, &active_id, true),
        ("player:extract-frame", Value::Point(x, y)) => {
            core.paste_at = Some(core.shown_camera().to_world([f64::from(x), f64::from(y)]));
            media::extract_frame_id(core, &active_id, true)
        }
        ("player:stop", Value::Click) => media::stop(core),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::library;
    use crate::library::tests::setup;
    use crate::Event;

    #[test]
    fn player_anchor_is_below_flips_and_clamps_to_the_window() {
        let area = [8., 8., 784., 584.];
        let size = [160., 40.];
        for (label, media_box, expected) in [
            ("below", [300., 200., 200., 100.], [320., 308.]),
            ("flip", [300., 500., 200., 70.], [320., 452.]),
            ("off left", [-300., 200., 50., 100.], [8., 308.]),
            ("off right", [900., 200., 50., 100.], [632., 308.]),
            ("off top", [300., -300., 200., 70.], [320., 8.]),
            ("off bottom", [300., 900., 200., 70.], [320., 552.]),
        ] {
            assert_eq!(place(media_box, size, area), expected, "{label}");
        }
        let fractional_area = [8.25, 8.25, 783.5, 583.5];
        let fractional_size = [160.2, 40.2];
        let at = place([2000., 2000., 50., 50.], fractional_size, fractional_area);
        assert!(at[0] <= fractional_area[0] + fractional_area[2] - fractional_size[0]);
        assert!(at[1] <= fractional_area[1] + fractional_area[3] - fractional_size[1]);
    }

    #[test]
    fn player_anchor_tracks_active_media_camera_and_move_preview() {
        let (mut core, _, _) = setup();
        let video = library::item("video", Kind::Video, 200., 150.);
        let other = library::item("other", Kind::Image, 600., 200.);
        core.dispatch(Event::Open(Board::from_items("Board", vec![video.clone(), other], 1).unwrap()), &Default::default());
        media::open(&mut core, "video");
        core.selection = vec!["other".into()];
        let area = [8., 8., 1184., 984.];
        let size = [100., 40.];
        core.set_camera(crate::camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false });
        assert_eq!(position(&core, size, area), Some([270., 318.]));
        core.set_camera(crate::camera::Camera { x: 40., y: 20., zoom: 2., flip_x: false });
        assert_eq!(position(&core, size, area), Some([630., 648.]));
        let mut moved = video;
        moved.x += 25.;
        moved.y += 30.;
        core.board.as_mut().unwrap().preview(vec![moved]);
        assert_eq!(position(&core, size, area), Some([680., 708.]));
    }

    #[test]
    fn player_state_roundtrip() {
        let (mut core, _, _) = setup();
        let mut vid = library::item("v1", Kind::Video, 0.0, 0.0);
        vid.name = "galleon_sail_loop_v03.mp4".into();
        let board = Board::from_items("Board", vec![vid], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        assert!(build(&core).is_none());

        let opened = media::open(&mut core, "v1");
        assert!(opened.iter().any(|e| matches!(
            e,
            Effect::Media { id, playing: true, looping: true, muted: false, speed, .. }
                if id == "v1" && (*speed - 1.0).abs() < 1e-6
        )));
        core.dispatch(
            Event::MediaProgress { id: "v1".into(), playing: true, time: 8.0, duration: 18.0 },
            &Default::default(),
        );
        let tree = build(&core).unwrap();
        assert!(core.panel(crate::ui::Panel::Player).unwrap().find("player:seek").is_some());
        assert!(matches!(
            &tree.find("player:current").unwrap().widget,
            Widget::Kbd { keys, .. } if keys == "0:08"
        ));
        assert!(matches!(
            &tree.find("player:duration").unwrap().widget,
            Widget::Kbd { keys, .. } if keys == "0:18"
        ));
        assert!(matches!(
            &tree.find("player:speed").unwrap().widget,
            Widget::ActionButton { label, .. } if label == "1×"
        ));

        let sought = core.dispatch(
            Event::Ui(crate::ui::Panel::Player, "player:seek".into(), Value::Number(12.5)),
            &Default::default(),
        );
        assert!(sought.iter().any(|e| matches!(e, Effect::Media { seek: Some(t), .. } if (*t - 12.5).abs() < 1e-6)));
        let paused = handle(&mut core, "player:toggle", Value::Click);
        assert!(paused.iter().any(|e| matches!(e, Effect::Media { playing: false, seek: None, .. })));
        assert!(!media::playback(&core, "v1").unwrap().playing);
        // Changing loop, mute, volume or speed while paused must stay paused and never trigger a seek.
        let looped = handle(&mut core, "player:loop", Value::Click);
        assert!(looped.iter().any(|e| matches!(e, Effect::Media { playing: false, looping: false, seek: None, .. })));
        assert!(!media::playback(&core, "v1").unwrap().looping);
        let muted = handle(&mut core, "player:mute", Value::Click);
        assert!(muted.iter().any(|e| matches!(e, Effect::Media { playing: false, muted: true, seek: None, .. })));
        assert!(media::playback(&core, "v1").unwrap().muted);
        let vol = handle(&mut core, "player:volume", Value::Number(0.74));
        assert!(vol.iter().any(|e| matches!(e, Effect::Media { playing: false, muted: false, seek: None, .. })));
        let pb = media::playback(&core, "v1").unwrap();
        assert!(!pb.muted && (pb.volume - 0.74).abs() < 1e-6);
        let spd = handle(&mut core, "player:speed", Value::Click);
        assert!(spd.iter().any(|e| matches!(e, Effect::Media { playing: false, speed, seek: None, .. } if (*speed - 1.5).abs() < 1e-6)));
        assert_eq!(media::format_speed(media::playback(&core, "v1").unwrap().speed), "1.5×");
        let restarted = handle(&mut core, "player:restart", Value::Click);
        assert!(restarted.iter().any(|e| matches!(e, Effect::Media { playing: false, seek: Some(t), .. } if t.abs() < 1e-6)));
        assert_eq!(media::playback(&core, "v1").unwrap().time, 0.0);

        // Zero-duration progress before decoder loads must not clobber a known duration.
        core.dispatch(
            Event::MediaProgress { id: "v1".into(), playing: false, time: 0.0, duration: 0.0 },
            &Default::default(),
        );
        assert_eq!(media::playback(&core, "v1").unwrap().duration, 18.0);

        // Resuming from the end of a non-looping clip seeks back to 0.0 automatically.
        core.dispatch(
            Event::MediaProgress { id: "v1".into(), playing: false, time: 18.0, duration: 18.0 },
            &Default::default(),
        );
        let resumed = handle(&mut core, "player:toggle", Value::Click);
        assert!(resumed.iter().any(|e| matches!(e, Effect::Media { playing: true, seek: Some(t), .. } if t.abs() < 1e-6)));

        let stopped = handle(&mut core, "player:stop", Value::Click);
        assert!(stopped.iter().any(|e| matches!(e, Effect::Media { id, playing: false, seek: None, .. } if id == "v1")));
        assert!(build(&core).is_none());

        // Non-looping GIF at its last frame index (duration - 1) restarts to frame 0 on play.
        let mut gif = library::item("g1", Kind::Gif, 0.0, 0.0);
        gif.name = "loop.gif".into();
        let board = Board::from_items("Board", vec![gif], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let _ = media::open(&mut core, "g1");
        core.dispatch(
            Event::MediaProgress { id: "g1".into(), playing: false, time: 23.0, duration: 24.0 },
            &Default::default(),
        );
        let gif_resumed = handle(&mut core, "player:toggle", Value::Click);
        assert!(gif_resumed.iter().any(|e| matches!(e, Effect::Media { playing: true, seek: Some(t), .. } if t.abs() < 1e-6)));
    }

    #[test]
    fn selecting_a_gif_shows_a_scrubbable_player_until_deselected() {
        let (mut core, _, _) = setup();
        let gif = library::item("g1", Kind::Gif, 0.0, 0.0);
        let center = [gif.width / 2.0, gif.height / 2.0];
        let state = Default::default();
        core.dispatch(Event::Open(Board::from_items("Board", vec![gif], 1).unwrap()), &state);
        core.dispatch(Event::Viewport([0.0, 0.0, 800.0, 600.0]), &state);
        core.set_camera(crate::camera::Camera { x: 0.0, y: 0.0, zoom: 1.0, flip_x: false });
        let click = crate::gesture::Pointer {
            at: center,
            button: crate::gesture::Button::Left,
            clicks: 1,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            space: false,
            held: None,
            pressure: None,
        };
        let mut effects = core.dispatch(Event::PointerDown(click), &state);
        effects.extend(core.dispatch(Event::PointerUp(click), &state));
        assert!(effects.iter().any(|e| matches!(e, Effect::Media { id, playing: false, .. } if id == "g1")));
        core.dispatch(Event::MediaProgress { id: "g1".into(), playing: true, time: 0.0, duration: 4.0 }, &state);

        assert!(matches!(
            build(&core).unwrap().find("player:seek").unwrap().widget,
            Widget::Slider { min: 0.0, max: 3.0, .. }
        ));
        let effects = handle(&mut core, "player:seek", Value::Number(1.8));
        assert!(effects.iter().any(|e| matches!(e, Effect::Media { playing: false, seek: Some(2.0), .. })));

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClearSelection), &state);
        assert!(build(&core).is_none());
    }

    #[test]
    fn frame_step_wrap_copy_and_extract_for_gif_webp_and_video() {
        let (mut core, _, _) = setup();
        let img = image::RgbaImage::from_pixel(12, 8, image::Rgba([255, 0, 0, 255]));
        let mut png_buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_buf, image::ImageFormat::Png).unwrap();
        let png_bytes = png_buf.into_inner();

        let mut gif = library::item("g1", Kind::Gif, 10.0, 20.0);
        gif.name = "walk_cycle.webp".into();
        gif.asset = Some("blob-g1".into());
        let mut vid = library::item("v1", Kind::Video, 200.0, 20.0);
        vid.name = "turntable.mp4".into();
        vid.asset = Some("blob-v1".into());
        let board = Board::from_items("Frames", vec![gif, vid], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        // GIF / animated WebP frame step wrapping + pausing + player buttons.
        let _ = media::open(&mut core, "g1");
        core.dispatch(
            Event::MediaProgress { id: "g1".into(), playing: true, time: 0.0, duration: 24.0 },
            &Default::default(),
        );
        let tree = build(&core).unwrap();
        assert!(tree.find("player:prev-frame").is_some());
        assert!(tree.find("player:next-frame").is_some());
        assert!(tree.find("player:copy-frame").is_some());
        assert!(tree.find("player:extract-frame").is_some());

        let prev = handle(&mut core, "player:prev-frame", Value::Click);
        assert!(prev.iter().any(|e| matches!(
            e,
            Effect::Media { id, playing: false, seek: Some(t), .. } if id == "g1" && (*t - 23.0).abs() < 1e-6
        )));
        let next = handle(&mut core, "player:next-frame", Value::Click);
        assert!(next.iter().any(|e| matches!(
            e,
            Effect::Media { id, playing: false, seek: Some(t), .. } if id == "g1" && t.abs() < 1e-6
        )));

        // Video frame step wrapping via Action::PrevFrame / Action::NextFrame.
        core.selection = vec!["v1".into()];
        core.dispatch(
            Event::MediaProgress { id: "v1".into(), playing: true, time: 0.0, duration: 10.0 },
            &Default::default(),
        );
        let v_prev = core.dispatch(Event::Run(Action::PrevFrame), &core.ui_state(false, false));
        assert!(v_prev.iter().any(|e| matches!(
            e,
            Effect::Media { id, playing: false, seek: Some(t), .. } if id == "v1" && *t > 9.9 && *t < 10.0
        )));
        let v_next = core.dispatch(Event::Run(Action::NextFrame), &core.ui_state(false, false));
        assert!(v_next.iter().any(|e| matches!(
            e,
            Effect::Media { id, playing: false, seek: Some(t), .. } if id == "v1" && t.abs() < 1e-6
        )));

        // CopyFrame -> ExtractMediaFrame { drag_out: false } -> Event::FramePng -> CopyImage.
        let copy_req = core.dispatch(Event::Run(Action::CopyFrame), &core.ui_state(false, false));
        assert!(copy_req.iter().any(|e| matches!(
            e,
            Effect::ExtractMediaFrame { id, drag_out: false } if id == "v1"
        )));
        let copied = core.dispatch(
            Event::FramePng { id: "v1".into(), bytes: png_bytes.clone(), drag_out: false },
            &core.ui_state(false, false),
        );
        assert!(copied.iter().any(|e| matches!(
            e,
            Effect::CopyImage { bytes, mime, .. } if *bytes == png_bytes && mime == "image/png"
        )));

        // Drag-frame-out -> ExtractMediaFrame { drag_out: true } -> Event::FramePng -> static PNG item.
        let extract_req = handle(&mut core, "player:extract-frame", Value::Click);
        assert!(extract_req.iter().any(|e| matches!(
            e,
            Effect::ExtractMediaFrame { id, drag_out: true } if id == "g1"
        )));
        let extracted = core.dispatch(
            Event::FramePng { id: "g1".into(), bytes: png_bytes, drag_out: true },
            &core.ui_state(false, false),
        );
        assert!(extracted.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        let items = core.board().unwrap().items();
        let frame_node = items.iter().find(|n| n.kind == Kind::Image).expect("static PNG item added");
        assert_eq!(frame_node.name, "walk_cycle-frame.png");
        assert_eq!((frame_node.width, frame_node.height), (12.0, 8.0));
    }
}
