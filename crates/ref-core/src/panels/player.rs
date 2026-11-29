//! Floating media playback bar for active GIF and video items (`23-media-player.html`).
use crate::i18n::{tr, tr_key, trf};
use crate::ui::{ButtonKind, Node, Tone, Value, Widget};
use crate::{Core, Effect, media, theme};
use ref_editor::Kind;

/// Tooltip shown on the playback speed cycle button (`player:speed`).
pub const SPEED_TOOLTIP: &str = tr_key("Playback speed");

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

    let mut children = vec![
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
        ("player:toggle", Value::Click) => media::toggle(core, &active_id),
        ("player:restart", Value::Click) => media::restart(core, &active_id),
        ("player:seek", Value::Number(time)) => media::seek(core, &active_id, time),
        ("player:loop", Value::Click) => media::toggle_loop(core, &active_id),
        ("player:mute", Value::Click) => media::toggle_mute(core, &active_id),
        ("player:volume", Value::Number(vol)) => media::set_volume(core, &active_id, vol),
        ("player:speed", Value::Click) => media::cycle_speed(core, &active_id),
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
}
