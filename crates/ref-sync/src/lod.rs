//! Network level of detail: each peer gets only the motion it can see.
//! Everything here is a send decision. Saved board data is never filtered.
use crate::Presence;
use std::time::Duration;

const LIVE_END: u8 = 3;
/// Motion just outside a peer's view still arrives, so panning never shows a jump.
const VIEW_MARGIN: f64 = 0.25;
/// Below this share of the peer's view a gesture is only a few pixels on its screen.
const TINY_SHARE: f64 = 0.015;
const TINY_EVERY: u16 = 3;
const CURSOR_NEAR: Duration = Duration::from_millis(33);
const CURSOR_CROWD_MID: Duration = Duration::from_millis(66);
const CURSOR_ZOOMED_OUT: Duration = Duration::from_millis(100);
const CURSOR_AWAY: Duration = Duration::from_millis(500);
const ZOOMED_OUT_RATIO: f64 = 8.0;
const VIEW_JUMP: f64 = 0.2;

fn usable(view: &[f64; 4]) -> bool {
    view.iter().all(|v| v.is_finite()) && view[2] > 0.0 && view[3] > 0.0
}

/// Whether one live frame goes to a peer looking at `view`. Unknown or odd input
/// means send: the worst case is a little extra traffic, never a frozen drag.
pub(crate) fn live_wanted(kind: u8, seq: u16, area: Option<[f32; 4]>, view: Option<[f64; 4]>) -> bool {
    let (Some(area), Some(view)) = (area, view) else { return true };
    let area = area.map(f64::from);
    if kind == LIVE_END || !usable(&view) || !area.iter().all(|v| v.is_finite()) || area[2] < 0.0 || area[3] < 0.0 {
        return true;
    }
    let (mx, my) = (view[2] * VIEW_MARGIN, view[3] * VIEW_MARGIN);
    let apart = area[0] + area[2] < view[0] - mx
        || area[0] > view[0] + view[2] + mx
        || area[1] + area[3] < view[1] - my
        || area[1] > view[1] + view[3] + my;
    if apart {
        return false;
    }
    area[2].max(area[3]) >= view[2].max(view[3]) * TINY_SHARE || seq % TINY_EVERY == 0
}

/// How often this person's cursor is worth sending to a peer looking at `view`.
pub(crate) fn presence_gap(mine: &Presence, view: Option<[f64; 4]>) -> Duration {
    if !mine.live.is_empty() {
        return CURSOR_NEAR;
    }
    let Some(view) = view.filter(usable) else { return CURSOR_NEAR };
    let Some([x, y]) = mine.cursor else { return CURSOR_NEAR };
    let (mx, my) = (view[2] * 0.1, view[3] * 0.1);
    if x < view[0] - mx || x > view[0] + view[2] + mx || y < view[1] - my || y > view[1] + view[3] + my {
        return CURSOR_AWAY;
    }
    if usable(&mine.viewport) && view[2] > mine.viewport[2] * ZOOMED_OUT_RATIO {
        return CURSOR_ZOOMED_OUT;
    }
    CURSOR_NEAR
}

/// Minimum cursor interval as a board grows crowded, combined with [`presence_gap`].
pub(crate) fn crowd_gap(peers: usize) -> Duration {
    if peers <= 4 {
        CURSOR_NEAR
    } else if peers <= 8 {
        CURSOR_CROWD_MID
    } else {
        CURSOR_ZOOMED_OUT
    }
}

/// Changes a peer must not wait for, whatever its cursor rate. A large viewport
/// change counts because peers use it to decide what motion to send here.
pub(crate) fn presence_urgent(last: &Presence, now: &Presence) -> bool {
    if last.user != now.user
        || last.selection != now.selection
        || last.drag_rect != now.drag_rect
        || last.cursor.is_some() != now.cursor.is_some()
        || last.live.is_empty() != now.live.is_empty()
    {
        return true;
    }
    let (a, b) = (last.viewport, now.viewport);
    if !usable(&a) || !usable(&b) {
        return a != b;
    }
    (a[0] - b[0]).abs() > a[2] * VIEW_JUMP
        || (a[1] - b[1]).abs() > a[3] * VIEW_JUMP
        || (a[2] - b[2]).abs() > a[2] * VIEW_JUMP
        || (a[3] - b[3]).abs() > a[3] * VIEW_JUMP
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserInfo;

    const VIEW: [f64; 4] = [0.0, 0.0, 1000.0, 1000.0];

    fn presence(cursor: Option<[f64; 2]>, viewport: [f64; 4]) -> Presence {
        Presence {
            user: UserInfo { user_id: "u".into(), name: "U".into(), color: [0, 0, 0] },
            cursor,
            drag_rect: None,
            selection: vec![],
            viewport,
            live: vec![],
        }
    }

    #[test]
    fn motion_follows_what_the_peer_can_see() {
        let near = Some([100.0, 100.0, 200.0, 200.0]);
        let edge = Some([1200.0, 0.0, 20.0, 200.0]);
        let away = Some([5000.0, 5000.0, 200.0, 200.0]);
        assert!((0..9).all(|seq| live_wanted(1, seq, near, Some(VIEW))));
        assert!(live_wanted(1, 1, edge, Some(VIEW)));
        assert!(!live_wanted(1, 1, away, Some(VIEW)));
        let tiny = Some([10.0, 10.0, 5.0, 5.0]);
        assert_eq!((0..9).filter(|seq| live_wanted(1, *seq, tiny, Some(VIEW))).count(), 3);
    }

    #[test]
    fn the_end_of_a_gesture_and_unknown_views_always_go_out() {
        let away = Some([5000.0, 5000.0, 200.0, 200.0]);
        assert!(live_wanted(LIVE_END, 1, away, Some(VIEW)));
        assert!(live_wanted(1, 1, away, None));
        assert!(live_wanted(1, 1, None, Some(VIEW)));
        assert!(live_wanted(1, 1, away, Some([f64::NAN, 0.0, 10.0, 10.0])));
        assert!(live_wanted(1, 1, away, Some([0.0, 0.0, 0.0, 10.0])));
        assert!(live_wanted(1, 1, Some([f32::NAN, 0.0, 1.0, 1.0]), Some(VIEW)));
    }

    #[test]
    fn cursors_slow_down_only_when_they_matter_less() {
        let mine = [0.0, 0.0, 100.0, 100.0];
        assert_eq!(presence_gap(&presence(Some([50.0, 50.0]), VIEW), Some(VIEW)), CURSOR_NEAR);
        assert_eq!(presence_gap(&presence(Some([5000.0, 0.0]), VIEW), Some(VIEW)), CURSOR_AWAY);
        assert_eq!(presence_gap(&presence(Some([50.0, 50.0]), mine), Some(VIEW)), CURSOR_ZOOMED_OUT);
        assert_eq!(presence_gap(&presence(Some([5000.0, 0.0]), VIEW), None), CURSOR_NEAR);
    }

    #[test]
    fn selection_and_view_jumps_do_not_wait() {
        let base = presence(Some([1.0, 1.0]), VIEW);
        let mut moved = base.clone();
        moved.cursor = Some([500.0, 500.0]);
        assert!(!presence_urgent(&base, &moved));
        let mut selected = base.clone();
        selected.selection = vec!["a".into()];
        assert!(presence_urgent(&base, &selected));
        assert!(presence_urgent(&base, &presence(Some([1.0, 1.0]), [300.0, 0.0, 1000.0, 1000.0])));
        assert!(!presence_urgent(&base, &presence(Some([1.0, 1.0]), [100.0, 0.0, 1000.0, 1000.0])));
        let mut live = base.clone();
        live.live = vec![1, 2];
        assert!(presence_urgent(&base, &live));
        assert!(presence_urgent(&live, &base));
        let mut live2 = live.clone();
        live2.live = vec![1, 3];
        assert!(!presence_urgent(&live, &live2));
        let mut far_live = presence(Some([5000.0, 0.0]), VIEW);
        far_live.live = vec![1, 2];
        assert_eq!(presence_gap(&far_live, Some(VIEW)), CURSOR_NEAR);
    }

    #[test]
    fn crowd_slows_cursors() {
        assert_eq!(crowd_gap(1), Duration::from_millis(33));
        assert_eq!(crowd_gap(4), Duration::from_millis(33));
        assert_eq!(crowd_gap(5), Duration::from_millis(66));
        assert_eq!(crowd_gap(8), Duration::from_millis(66));
        assert_eq!(crowd_gap(9), Duration::from_millis(100));
        assert_eq!(crowd_gap(40), Duration::from_millis(100));
    }
}
