//! Slideshow exit, edge navigation and bottom status island (`14-slideshow.html`).
/// Tooltip on the slideshow autoplay interval button.
pub const INTERVAL_TOOLTIP: &str = crate::i18n::tr_key("Change autoplay interval");

use crate::action::Action;
use crate::i18n::{tr, trf};
use crate::ui::{ButtonKind, Node, Tone, Value, Widget};
use crate::{Core, Effect, modes, theme};
use super::overlay::button;

/// `30s`, `1m`, `1m 30s`, `5m`: a timer length for the HUD.
fn timer_label(ms: u64) -> String {
    let secs = (ms / 1000).max(1);
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

/// Build the slideshow controls; the shell anchors the named exit, navigation and HUD nodes.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    let slide = core.modes.slideshow.as_ref()?;
    // The slide shows its file name (`14-slideshow.html` `.slide-name`), falling back to the item name.
    let name = slide.ids.get(slide.index).and_then(|id| core.board.as_ref()?.get(id))
        .map(|node| node.asset.as_deref().and_then(|hash| core.library.assets.get(hash))
            .map(|asset| asset.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| node.name.clone()))
        .unwrap_or_default();
    let dots = slide.ids.iter().enumerate().map(|(index, _)| Node::leaf(
        format!("slideshow:dot:{index}"),
        Widget::Custom { kind: "slide-dot".into(), data: (index == slide.index).to_string() },
    )).collect();
    let mut hud_children = vec![
        Node::leaf("slideshow:play", Widget::IconButton {
            icon: if slide.playing { "pause.svg" } else { "play.svg" }.into(),
            tooltip: if slide.playing { tr("Pause autoplay") } else { tr("Play slideshow") }.into_owned(),
            selected: slide.playing,
            disabled: slide.ids.len() <= 1,
        }),
        Node::leaf("slideshow:shuffle", Widget::IconButton {
            icon: "shuffle.svg".into(),
            tooltip: tr("Shuffle (no repeats until every image was shown)").into_owned(),
            selected: slide.shuffle || slide.random,
            disabled: slide.ids.len() <= 2,
        }),
        Node::leaf("slideshow:order", Widget::ActionButton {
            label: if slide.random { tr("Random") } else if slide.shuffle { tr("Shuffle") } else { tr("Ordered") }.into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled: slide.ids.len() <= 2,
        }),
        Node::leaf("slideshow:fade", Widget::ActionButton {
            label: match modes::slideshow_fade_mode(core) { "always" => tr("Always"), "all" => tr("Everything"), _ => tr("Controls only") }.into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled: false,
        }),
        Node::leaf("slideshow:interval-cycle", Widget::ActionButton {
            label: if slide.timer_on() { timer_label(slide.interval_ms) } else { tr("Timer off").into_owned() },
            icon: None,
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled: false,
        }),
    ];
    if slide.custom && slide.timer_on() {
        hud_children.push(Node::leaf("slideshow:custom", Widget::Stepper {
            label: tr("Custom timer").into_owned(),
            value: timer_label(slide.interval_ms),
            can_decrease: slide.custom_ms > 5_000,
            can_increase: slide.custom_ms < 3_600_000,
            options: Vec::new(),
        }));
    }
    let current = (slide.index + 1).to_string();
    let total = slide.ids.len().to_string();
    hud_children.extend([
        Node::leaf("slideshow:sep-0", Widget::Divider),
        Node::leaf("slideshow:counter", Widget::Text {
            text: trf("{current} of {total}", &[("current", &current), ("total", &total)]), tone: Tone::Muted,
        }),
        Node::leaf("slideshow:sep-1", Widget::Divider),
        Node::leaf("slideshow:name", Widget::Text { text: name, tone: Tone::Muted }),
        Node::leaf("slideshow:sep-2", Widget::Divider),
        Node::with("slideshow:dots", Widget::Row { gap: theme::SPACE_4 }, dots),
        Node::leaf("slideshow:sep-3", Widget::Divider),
        Node::leaf("slideshow:left-key", Widget::Kbd { keys: "←".into(), boxed: true }),
        Node::leaf("slideshow:right-key", Widget::Kbd { keys: "→".into(), boxed: true }),
        Node::leaf("slideshow:move", Widget::Text { text: tr("Move").into_owned(), tone: Tone::Muted }),
    ]);
    let mut children = vec![
        button("slideshow:exit", &tr("Exit slideshow"), "close.svg", Some("Esc"), ButtonKind::Ghost),
        Node::leaf("slideshow:prev", Widget::IconButton {
            icon: "chevron-left.svg".into(), tooltip: tr("Previous (Left arrow)").into_owned(),
            selected: false, disabled: false,
        }),
        Node::leaf("slideshow:next", Widget::IconButton {
            icon: "chevron-right.svg".into(), tooltip: tr("Next (Right arrow)").into_owned(),
            selected: false, disabled: false,
        }),
        Node::with("slideshow:hud", Widget::Island { solid: false, gap: theme::SPACE_10 }, hud_children),
    ];
    if slide.timer_on() {
        // Thin countdown along the bottom edge; the shell draws it from the remaining fraction.
        let left = slide.remaining(core.device.now_ms());
        children.push(Node::leaf("slideshow:countdown", Widget::Custom {
            kind: "slide-countdown".into(), data: format!("{left:.3}"),
        }));
    }
    Some(Node::with("slideshow", Widget::Stack { gap: 0. }, children))
}

/// Apply slideshow navigation, clickable dots, or timed playback configuration.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.modes.slideshow.is_none() { return Vec::new(); }
    if let ("slideshow:interval", Value::Number(ms)) = (id, &value) {
        if !ms.is_finite() { return Vec::new(); }
        let playing = core.modes.slideshow.as_ref().is_some_and(|slide| slide.playing);
        return modes::configure_slideshow(core, playing, ms.max(0.) as u64);
    }
    if let ("slideshow:custom", Value::Number(steps)) = (id, &value) { return modes::step_custom(core, *steps); }
    if !matches!(value, Value::Click) { return Vec::new(); }
    if let Some(rest) = id.strip_prefix("slideshow:dot:")
        && let Ok(index) = rest.parse::<usize>()
    {
        return modes::jump_to(core, index);
    }
    if id == "slideshow:interval-cycle" { return modes::cycle_timer(core); }
    if id == "slideshow:shuffle" { return modes::toggle_shuffle(core); }
    if id == "slideshow:order" { return modes::cycle_order(core); }
    if id == "slideshow:fade" { return modes::cycle_fade(core); }
    let action = match id {
        "slideshow:prev" => Action::PreviousSlide,
        "slideshow:next" => Action::NextSlide,
        "slideshow:exit" => Action::Slideshow,
        "slideshow:play" => Action::SlideshowPlay,
        _ => return Vec::new(),
    };
    modes::run(core, action)
}
