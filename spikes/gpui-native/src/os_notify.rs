//! Thin wrapper over GPUI's system notifications, delivery receipts and click routing.

use gpui_kit::{App, SystemNotificationResponse};
use ref_core::{Event, notice::OsNote, settings::UpdateStatus};

#[cfg(any(target_os = "macos", target_os = "windows"))]
use gpui_kit::SystemNotification;

const DELIVERY_OK: &str = "gpui.delivery:ok";
const DELIVERY_DENIED: &str = "gpui.delivery:denied";
const DELIVERY_FAILED: &str = "gpui.delivery:failed";

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const WINDOWS_AUMID: &str = "MiRef.Studio";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OsNoteEvent {
    Delivered(String),
    Denied(String),
    Failed(String),
    Clicked(String),
}

pub(crate) enum ClickAction {
    ActivateOnly,
    ActivateAndShowUpdate(Event),
    /// A join request's notification: the board it is about.
    ShowRequest(String),
}

pub(crate) fn init(cx: &mut App, mut on_event: impl FnMut(OsNoteEvent, &mut App) + 'static) {
    #[cfg(target_os = "windows")]
    cx.set_app_identity(WINDOWS_AUMID, "MiRef");
    cx.on_system_notification_response(move |response, cx| {
        on_event(event_from(response), cx);
    });
}

pub(crate) fn post(cx: &App, note: &OsNote) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    cx.show_system_notification(SystemNotification {
        tag: note.key.clone().into(),
        title: note.title.clone().into(),
        body: note.body.clone().into(),
        actions: Vec::new(),
    });
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = (cx, note);
}

pub(crate) fn app_is_frontmost(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|handle| {
        handle
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false)
    })
}

pub(crate) fn event_from(response: SystemNotificationResponse) -> OsNoteEvent {
    let tag = response.tag.to_string();
    match response.action_id.as_deref() {
        Some(DELIVERY_OK) => OsNoteEvent::Delivered(tag),
        Some(DELIVERY_DENIED) => OsNoteEvent::Denied(tag),
        Some(DELIVERY_FAILED) => OsNoteEvent::Failed(tag),
        None | Some(_) => OsNoteEvent::Clicked(tag),
    }
}

pub(crate) fn handle_event(
    event: OsNoteEvent,
    center: &crate::notices::NoticeCenter,
) -> Option<ClickAction> {
    match event {
        OsNoteEvent::Delivered(key) => {
            center.delivered(&key);
            None
        }
        OsNoteEvent::Denied(key) | OsNoteEvent::Failed(key) => {
            center.released(&key);
            None
        }
        OsNoteEvent::Clicked(key) => {
            let action = match center.last_update() {
                Some(status @ (UpdateStatus::Available { .. } | UpdateStatus::Ready { .. }))
                    if key.starts_with("update:") =>
                {
                    ClickAction::ActivateAndShowUpdate(Event::ShowUpdate(status))
                }
                _ => match crate::access_alerts::board_of(&key) {
                    Some(board) => ClickAction::ShowRequest(board.to_owned()),
                    None => ClickAction::ActivateOnly,
                },
            };
            Some(action)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notices::tests::{KEY, center};

    #[test]
    fn event_from_maps_receipts_and_body_click() {
        let cases = [
            (Some(DELIVERY_OK), OsNoteEvent::Delivered("update:0.3.0".into())),
            (Some(DELIVERY_DENIED), OsNoteEvent::Denied("update:0.3.0".into())),
            (Some(DELIVERY_FAILED), OsNoteEvent::Failed("update:0.3.0".into())),
            (None, OsNoteEvent::Clicked("update:0.3.0".into())),
        ];
        for (action_id, expected) in cases {
            let response = SystemNotificationResponse {
                tag: "update:0.3.0".into(),
                action_id: action_id.map(Into::into),
            };
            assert_eq!(event_from(response), expected);
        }
    }

    #[test]
    fn click_routes_show_update_only_for_update_key_with_ready_or_available_status() {
        let dir = tempfile::tempdir().unwrap();
        let c = center(dir.path(), None, KEY);

        // No stored update: only activate.
        assert!(matches!(
            handle_event(OsNoteEvent::Clicked("update:0.3.0".into()), &c),
            Some(ClickAction::ActivateOnly)
        ));

        let ready = UpdateStatus::Ready {
            version: "0.3.0".into(),
            notes: "Bug fixes".into(),
        };
        c.set_update(&ready);

        // Update key with Ready status produces Event::ShowUpdate(status).
        assert!(matches!(
            handle_event(OsNoteEvent::Clicked("update:0.3.0".into()), &c),
            Some(ClickAction::ActivateAndShowUpdate(Event::ShowUpdate(status))) if status == ready
        ));

        // Notice key only activates even when an update is stored.
        assert!(matches!(
            handle_event(OsNoteEvent::Clicked("notice:test".into()), &c),
            Some(ClickAction::ActivateOnly)
        ));

        // A join request names its board.
        assert!(matches!(
            handle_event(OsNoteEvent::Clicked("join:board-1|an@example.com".into()), &c),
            Some(ClickAction::ShowRequest(board)) if board == "board-1"
        ));

        // Non-actionable update status only activates.
        c.set_update(&UpdateStatus::UpToDate);
        assert!(matches!(
            handle_event(OsNoteEvent::Clicked("update:0.3.0".into()), &c),
            Some(ClickAction::ActivateOnly)
        ));
    }
}
