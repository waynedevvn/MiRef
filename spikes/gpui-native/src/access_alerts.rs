//! Requests to join a board, seen from outside it: one system notification per person and board, the
//! Dock count, and repainting the tab strip's counts. The counting itself is in `ref_core::panels::toasts`.

use crate::window_host::{self, DesktopWorkspace};
use gpui_kit::App;
use ref_core::{Event, notice::OsNote, panels::toasts, ui};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const KEY_PREFIX: &str = "join:";
/// Requests expire after 30 days, so what was told about them can be forgotten then.
const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// The board of a clicked join notification.
pub(crate) fn board_of(key: &str) -> Option<&str> {
    key.strip_prefix(KEY_PREFIX)?.split_once('|').map(|(board, _)| board)
}

/// How a request is remembered on disk: the file outlives a sign-out, so it holds no name or address.
fn saved(key: &str) -> String {
    blake3::hash(key.as_bytes()).to_hex()[..32].to_owned()
}

#[derive(Default)]
pub(crate) struct Tracker {
    path: PathBuf,
    /// Requests already noticed (posted, or seen while MiRef was in front), across restarts.
    told: BTreeMap<String, u64>,
    open: BTreeSet<String>,
    total: usize,
    tabs: Vec<usize>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Step {
    pub post: Vec<OsNote>,
    /// The Dock count, when it changed.
    pub total: Option<usize>,
}

impl Tracker {
    pub(crate) fn load(path: PathBuf, now_ms: u64) -> Self {
        let mut told: BTreeMap<String, u64> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        told.retain(|_, at| now_ms.saturating_sub(*at) < KEEP_MS);
        Self { path, told, ..Default::default() }
    }

    /// `known`: boards a signed-in core holds a request queue for. A request that leaves one of those
    /// was answered, so the same person asking again is news; a closed tab or sign-out forgets nothing.
    pub(crate) fn step(&mut self, open: &[toasts::OpenRequest], known: &BTreeSet<String>, frontmost: bool, now_ms: u64) -> Step {
        let mut step = Step::default();
        let mut keys = BTreeSet::new();
        let mut dirty = false;
        for request in open {
            let key = format!("{KEY_PREFIX}{}|{}", request.board, request.person);
            if !keys.insert(key.clone()) || self.told.contains_key(&saved(&key)) {
                continue;
            }
            self.told.insert(saved(&key), now_ms);
            dirty = true;
            if !frontmost {
                step.post.push(OsNote { key, title: request.title.clone(), body: request.body.clone() });
            }
        }
        for key in self.open.difference(&keys) {
            if board_of(key).is_some_and(|board| known.contains(board)) {
                dirty |= self.told.remove(&saved(key)).is_some();
            }
        }
        if keys.len() != self.total {
            self.total = keys.len();
            step.total = Some(self.total);
        }
        self.open = keys;
        if dirty
            && let Ok(bytes) = serde_json::to_vec(&self.told)
            && let Err(err) = crate::store::atomic_write_strict(&self.path, &bytes)
        {
            eprintln!("miref: could not save request notices: {err}");
        }
        step
    }
}

/// Read every board's open requests and bring the Dock, the notifications and the tab strip up to date.
pub(crate) fn sync(tracker: &mut Tracker, now_ms: u64, cx: &mut App) {
    let mut open = Vec::new();
    let mut known = BTreeSet::new();
    let mut tabs = Vec::new();
    for view in cx.global::<DesktopWorkspace>().views() {
        let core = &view.read(cx).core;
        open.extend(toasts::open_requests(core));
        known.extend(toasts::request_boards(core));
        tabs.push(core.board_id().map_or(0, |board| toasts::request_count(core, board)));
    }
    let frontmost = crate::os_notify::app_is_frontmost(cx);
    let step = tracker.step(&open, &known, frontmost, now_ms);
    for note in &step.post {
        crate::os_notify::post(cx, note);
    }
    if let Some(total) = step.total {
        set_dock_count(total);
    }
    if tabs != tracker.tabs {
        tracker.tabs = tabs;
        cx.refresh_windows();
    }
}

/// A click on the notification: MiRef forward, on that board, with Share open. A board that is no
/// longer open only brings MiRef forward.
pub(crate) fn show(board: &str, cx: &mut App) {
    let ws = cx.global::<DesktopWorkspace>();
    let holds = |exact: bool| {
        ws.tabs.tabs().find_map(|tab| {
            let view = ws.view(tab.id())?;
            let core = &view.read(cx).core;
            let found = if exact { core.board_id() == Some(board) } else { toasts::request_count(core, board) > 0 };
            found.then(|| (tab.id(), view.clone()))
        })
    };
    let target = holds(true)
        .or_else(|| holds(false))
        .and_then(|(tab, view)| Some((ws.tabs.locate(tab)?.window, tab, view)));
    let Some((window, tab, view)) = target else {
        crate::open_routing::activate_running_instance(cx);
        return;
    };
    cx.global_mut::<DesktopWorkspace>().tabs.focus(window);
    window_host::activate(window, tab, cx);
    let event = Event::Ui(ui::Panel::Toasts, format!("toasts:access-request:open:{board}"), ui::Value::Click);
    let _ = window_host::update_host(window, cx, |_, window, cx| {
        window.activate_window();
        view.update(cx, |studio, cx| {
            studio.dispatch_event(event, window, cx);
        });
    });
    cx.activate(true);
}

/// The count on the app's Dock icon; 0 removes it. Windows has no taskbar badge helper yet.
fn set_dock_count(count: usize) {
    #[cfg(target_os = "macos")]
    {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let label = (count > 0).then(|| objc2_foundation::NSString::from_str(&count.to_string()));
        // SAFETY: called on the main thread (from `cx.update`); `setBadgeLabel:` accepts nil.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let tile: *mut AnyObject = msg_send![app, dockTile];
            let _: () = msg_send![tile, setBadgeLabel: label.as_deref()];
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = count;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(board: &str, person: &str) -> toasts::OpenRequest {
        toasts::OpenRequest { board: board.into(), person: person.into(), title: "An wants to join".into(), body: "Moodboard".into() }
    }

    #[test]
    fn one_notification_per_person_and_board_across_reconnects_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("access-alerts.json");
        let known: BTreeSet<String> = ["b1".to_owned()].into();
        let one = [asks("b1", "an@example.com")];
        let mut tracker = Tracker::load(path.clone(), 1);
        let step = tracker.step(&one, &known, false, 1);
        assert_eq!((step.post.len(), step.total), (1, Some(1)));
        assert_eq!(board_of(&step.post[0].key), Some("b1"));
        assert_eq!(tracker.step(&one, &known, false, 2), Step::default());
        // The tab closes, MiRef restarts, the same request comes back: the count returns, no notification.
        assert_eq!(tracker.step(&[], &BTreeSet::new(), false, 3).total, Some(0));
        let mut restarted = Tracker::load(path, 4);
        let step = restarted.step(&one, &known, false, 4);
        assert_eq!((step.post.len(), step.total), (0, Some(1)));
    }

    #[test]
    fn an_answered_request_is_forgotten_and_one_seen_in_front_is_never_posted() {
        let dir = tempfile::tempdir().unwrap();
        let known: BTreeSet<String> = ["b1".to_owned()].into();
        let one = [asks("b1", "an@example.com")];
        let mut tracker = Tracker::load(dir.path().join("a.json"), 1);
        assert!(tracker.step(&one, &known, true, 1).post.is_empty());
        assert!(tracker.step(&one, &known, false, 2).post.is_empty());
        assert_eq!(tracker.step(&[], &known, false, 3).total, Some(0));
        assert_eq!(tracker.step(&one, &known, false, 4).post.len(), 1, "asking again is a new request");
    }
}
