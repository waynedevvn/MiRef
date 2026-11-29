//! The About MiRef dialog (`05-about`) with software update status.
use crate::i18n::{tr, trf};
use crate::panels::library::app_version;
use crate::settings::UpdateStatus;
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

pub const WEBSITE_URL: &str = "https://miref.e18.us";
pub const SOURCE_CODE_URL: &str = "https://github.com/waynedevvn/MiRef";
pub const RELEASE_TAG_BASE_URL: &str = "https://github.com/waynedevvn/MiRef/releases/tag/v";
pub const COMMERCIAL_LICENCE_URL: &str = "https://miref.e18.us/licence";
pub const THIRD_PARTY_NOTICES_URL: &str =
    "https://github.com/waynedevvn/MiRef/blob/main/THIRD_PARTY_NOTICES.md";

fn update_head(status: Node, show_whats_new: bool) -> Node {
    let mut children = vec![status];
    if show_whats_new {
        children.push(Node::leaf(
            "about:update:whats-new",
            Widget::ActionButton {
                label: tr("What's new").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: false,
            },
        ));
    }
    Node::with("about:update:head", Widget::Row { gap: theme::SPACE_12 }, children)
}

fn update_actions(primary: Option<Node>, check_disabled: bool) -> Node {
    let mut children = Vec::new();
    if let Some(button) = primary {
        children.push(button);
    }
    children.push(Node::leaf(
        "about:update:check",
        Widget::ActionButton {
            label: tr("Check for updates").into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: check_disabled,
        },
    ));
    Node::with("about:update:actions", Widget::Row { gap: theme::SPACE_8 }, children)
}

fn update_card(core: &Core) -> Node {
    let (head, body, actions) = match &core.settings.update_status {
        UpdateStatus::Ready { version, notes } | UpdateStatus::Restarting { version, notes } => {
            let restarting = matches!(core.settings.update_status, UpdateStatus::Restarting { .. });
            let version = &crate::update::version_label(version);
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: trf("MiRef {version} is ready", &[("version", version)]),
                    tone: BadgeTone::Live,
                    icon: None,
                    dot: true,
                },
            );
            // The release notes summary, then this device's own state of the download.
            let summary = crate::update::summary_line(notes);
            let copy = if summary.is_empty() {
                tr("Downloaded and ready to install.").into_owned()
            } else {
                trf("{summary} Downloaded and ready to install.", &[("summary", &summary)])
            };
            let body = Node::leaf("about:update:copy", Widget::Text { text: copy, tone: Tone::Muted });
            let restart = Node::leaf(
                "about:update:restart",
                Widget::ActionButton {
                    label: if restarting { tr("Restarting…") } else { tr("Restart to update") }.into_owned(),
                    icon: Some("refresh.svg".into()),
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: restarting,
                },
            );
            (update_head(status, true), body, update_actions(Some(restart), restarting))
        }
        UpdateStatus::Checking => {
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Checking for updates…").into_owned(),
                    tone: BadgeTone::Neutral,
                    icon: Some("refresh.svg".into()),
                    dot: false,
                },
            );
            let body = Node::leaf(
                "about:update:copy",
                Widget::Text {
                    text: tr("Looking for the latest MiRef release.").into_owned(),
                    tone: Tone::Muted,
                },
            );
            (update_head(status, false), body, update_actions(None, true))
        }
        UpdateStatus::Available { version, notes, download_url, .. } => {
            let version = &crate::update::version_label(version);
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: trf("MiRef {version} is available", &[("version", version)]),
                    tone: BadgeTone::Gold,
                    icon: None,
                    dot: true,
                },
            );
            let summary = crate::update::summary_line(notes);
            let copy = if summary.is_empty() {
                tr("Signed in-place installation is not available for this build. Open the verified download to update.").into_owned()
            } else {
                trf("{summary} Open the verified download to install this update.", &[("summary", &summary)])
            };
            let body = Node::leaf("about:update:copy", Widget::Text { text: copy, tone: Tone::Muted });
            let download = Node::leaf(
                "about:update:download",
                Widget::ActionButton {
                    label: tr("Download update").into_owned(),
                    icon: Some("download.svg".into()),
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: crate::media::validate_http_url(download_url).is_err(),
                },
            );
            (update_head(status, true), body, update_actions(Some(download), false))
        }
        UpdateStatus::Downloading { version, received, total } => {
            let version = &crate::update::version_label(version);
            let pct = if *total > 0 { (*received * 100 / *total).min(100) } else { 0 };
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Downloading update…").into_owned(),
                    tone: BadgeTone::Gold,
                    icon: Some("spinner.svg".into()),
                    dot: false,
                },
            );
            let progress_text = if *total > 0 {
                let received_s = crate::panels::import_progress::format_size(*received);
                let total_s = crate::panels::import_progress::format_size(*total);
                let pct_s = pct.to_string();
                trf(
                    "{received} of {total} ({pct}%)",
                    &[("received", &received_s), ("total", &total_s), ("pct", &pct_s)],
                )
            } else {
                trf("Downloading MiRef {version}…", &[("version", version)])
            };
            let body = Node::with(
                "about:update:body",
                Widget::Stack { gap: theme::SPACE_4 },
                vec![
                    Node::leaf(
                        "about:update:bar",
                        Widget::Slider {
                            label: String::new(),
                            value: pct as f32,
                            min: 0.0,
                            max: 100.0,
                            display: String::new(),
                            disabled: true,
                        },
                    ),
                    Node::leaf(
                        "about:update:progress-copy",
                        Widget::Text { text: progress_text, tone: Tone::Muted },
                    ),
                ],
            );
            (update_head(status, false), body, update_actions(None, true))
        }
        UpdateStatus::Failed(reason) => {
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Update check failed").into_owned(),
                    tone: BadgeTone::Danger,
                    icon: Some("error-circle.svg".into()),
                    dot: false,
                },
            );
            let body = Node::leaf(
                "about:update:copy",
                Widget::Text { text: reason.clone(), tone: Tone::Error },
            );
            (update_head(status, false), body, update_actions(None, false))
        }
        UpdateStatus::UpToDate => {
            let status = Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: trf("MiRef {version} is up to date", &[("version", &app_version())]),
                    tone: BadgeTone::Live,
                    icon: None,
                    dot: true,
                },
            );
            let body = Node::leaf(
                "about:update:copy",
                Widget::Text {
                    text: tr("You are running the latest version on this device.").into_owned(),
                    tone: Tone::Muted,
                },
            );
            (update_head(status, false), body, update_actions(None, false))
        }
    };
    Node::with("about:update", Widget::Stack { gap: theme::SPACE_10 }, vec![head, body, actions])
}

/// First quiet update check after start (`15 s`), so launch stays fast.
pub const AUTO_CHECK_FIRST_MS: u64 = 15_000;
/// Later quiet update checks while the app stays open (`6 h`).
pub const AUTO_CHECK_EVERY_MS: u64 = 6 * 60 * 60 * 1000;

/// Check for updates without a notice: shortly after start, then every six hours. A ready update
/// shows the update banner; a failed quiet check only shows in About.
///
/// The same deadline also refreshes the signed notice feed, even while an update is pending, so
/// there is no second timer. A notice that starts or expires between checks is redrawn by the
/// core tick (`notice::banner_tick`).
pub fn tick(core: &mut Core) -> Vec<Effect> {
    if !core.caps.updates {
        return Vec::new();
    }
    let now = core.device.now_ms();
    if core.media.update_next_check_ms == 0 {
        core.media.update_next_check_ms = now.saturating_add(AUTO_CHECK_FIRST_MS);
        return Vec::new();
    }
    if now < core.media.update_next_check_ms {
        return Vec::new();
    }
    core.media.update_next_check_ms = now.saturating_add(AUTO_CHECK_EVERY_MS);
    let mut effects = vec![Effect::CheckNotices];
    if !matches!(core.settings.update_status, UpdateStatus::UpToDate | UpdateStatus::Failed(_)) {
        return effects;
    }
    core.settings.update_status = UpdateStatus::Checking;
    effects.push(Effect::CheckUpdates);
    effects.push(Effect::View);
    effects
}

/// The one manual update check: the About button and [`crate::Action::CheckUpdates`] both use it.
pub fn manual_check(core: &mut Core) -> Vec<Effect> {
    if !core.caps.updates || matches!(core.settings.update_status, UpdateStatus::Restarting { .. }) {
        return Vec::new();
    }
    core.settings.set_update_status(UpdateStatus::Checking);
    core.media.update_banner_dismissed = false;
    vec![
        Effect::CheckUpdates,
        Effect::CheckNotices,
        Effect::Notice(tr("Checking for updates…").into_owned()),
        Effect::View,
    ]
}

/// Licence notice and links (website, source, licence page, third-party notices).
fn licence_block() -> Node {
    let link = |id: &str, label: std::borrow::Cow<'static, str>| {
        Node::leaf(
            format!("about:licence:{id}"),
            Widget::ActionButton { label: label.into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false },
        )
    };
    Node::with(
        "about:licence",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "about:licence:text",
                Widget::Text {
                    text: tr("© 2026 Wayne. Free for personal use, education and internal company use. Selling or distributing MiRef needs a licence.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::with(
                "about:licence:links",
                Widget::Row { gap: theme::SPACE_16 },
                vec![
                    link("website", tr("Website")),
                    link("source", tr("Source")),
                    link("commercial", tr("Licence")),
                    link("third-party", tr("Third-party")),
                ],
            ),
        ],
    )
}

/// Build the About MiRef dialog (`05-about`) when it is open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::About) {
        return None;
    }
    let hero = Node::with(
        "about:hero",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "about:brand",
                Widget::Brand { kind: crate::ui::BrandKind::Wordmark },
            ),
            Node::leaf(
                "about:version",
                Widget::Kbd { keys: trf("Version {version}", &[("version", &app_version())]), boxed: false },
            ),
        ],
    );
    let footer = Node::with(
        "about:footer",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "about:legal",
                Widget::Text { text: "Eighteen Studio".to_owned(), tone: Tone::Muted },
            ),
            Node::leaf(
                "about:done",
                Widget::ActionButton {
                    label: tr("Done").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            ),
        ],
    );
    // The update card sits right under the hero, so an update a notification announced is the
    // first thing visible (the dialog has no scroll-to-node support).
    let mut children = vec![hero, Node::leaf("about:rule:hero", Widget::Divider)];
    if core.caps.updates {
        children.push(update_card(core));
        children.push(Node::leaf("about:rule:update", Widget::Divider));
    }
    children.push(licence_block());
    children.push(Node::leaf("about:footer:divider", Widget::Divider));
    children.push(footer);
    Some(Node::with(
        "about",
        Widget::Dialog { title: tr("About MiRef").into_owned() },
        children,
    ))
}

/// Open the GitHub release tag page for the pending update in the browser.
pub(crate) fn open_whats_new(core: &Core) -> Vec<Effect> {
    let version = match core.settings.update_status() {
        UpdateStatus::Available { version, .. }
        | UpdateStatus::Ready { version, .. }
        | UpdateStatus::Restarting { version, .. } => version.trim(),
        _ => return Vec::new(),
    };
    if version.is_empty() {
        return Vec::new();
    }
    let url = format!("{RELEASE_TAG_BASE_URL}{version}");
    match crate::media::validate_http_url(&url) {
        Ok(valid) => vec![Effect::OpenUrl(valid)],
        Err(msg) => vec![Effect::Error(msg)],
    }
}

/// Handle update checks, release page links, and dismiss actions in the About dialog.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !core.caps.updates && id.starts_with("about:update:") {
        return Vec::new();
    }
    match (id, value) {
        ("about" | "about:done", Value::Click) => {
            core.dialog = None;
            core.media.about_update_first = false;
            vec![Effect::View]
        }
        ("about:update:whats-new", Value::Click) => open_whats_new(core),
        ("about:update:download", Value::Click) => {
            if let UpdateStatus::Available { download_url, .. } = &core.settings.update_status {
                return match crate::media::validate_http_url(download_url) {
                    Ok(valid) => vec![Effect::OpenUrl(valid)],
                    Err(msg) => vec![Effect::Error(msg)],
                };
            }
            Vec::new()
        }
        ("about:update:check", Value::Click) => manual_check(core),
        ("about:update:restart", Value::Click) => {
            crate::media::apply_update(core)
        }
        ("about:licence:website", Value::Click) => vec![Effect::OpenUrl(WEBSITE_URL.into())],
        ("about:licence:source", Value::Click) => vec![Effect::OpenUrl(SOURCE_CODE_URL.into())],
        ("about:licence:commercial", Value::Click) => vec![Effect::OpenUrl(COMMERCIAL_LICENCE_URL.into())],
        ("about:licence:third-party", Value::Click) => vec![Effect::OpenUrl(THIRD_PARTY_NOTICES_URL.into())],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::setup;

    #[test]
    fn updates_are_checked_quietly_after_start_then_every_six_hours() {
        let (mut core, _, now) = setup();
        assert!(tick(&mut core).is_empty());
        now.set(now.get() + AUTO_CHECK_FIRST_MS);
        assert_eq!(tick(&mut core), vec![Effect::CheckNotices, Effect::CheckUpdates, Effect::View]);
        assert_eq!(*core.settings.update_status(), UpdateStatus::Checking);
        core.settings.set_update_status(UpdateStatus::UpToDate);
        now.set(now.get() + AUTO_CHECK_EVERY_MS - 1);
        assert!(tick(&mut core).is_empty());
        core.settings.set_update_status(UpdateStatus::Ready { version: "0.2.0 Beta 6".into(), notes: String::new() });
        now.set(now.get() + 1);
        // A pending update is not checked again, but the notice feed still refreshes on the deadline.
        assert_eq!(tick(&mut core), vec![Effect::CheckNotices]);
        core.settings.set_update_status(UpdateStatus::UpToDate);
        now.set(now.get() + AUTO_CHECK_EVERY_MS);
        assert_eq!(tick(&mut core), vec![Effect::CheckNotices, Effect::CheckUpdates, Effect::View]);
    }

    #[test]
    fn one_manual_check_path_serves_the_button_and_the_action() {
        let (mut core, _, _) = setup();
        let button = handle(&mut core, "about:update:check", Value::Click);
        let (mut action_core, _, _) = setup();
        let action = action_core.dispatch(crate::Event::Run(crate::action::Action::CheckUpdates), &Default::default());
        assert_eq!(button, action, "the About button and the menu action share manual_check");
        assert_eq!(
            button,
            vec![
                Effect::CheckUpdates,
                Effect::CheckNotices,
                Effect::Notice("Checking for updates…".into()),
                Effect::View,
            ]
        );
        assert_eq!(*core.settings.update_status(), UpdateStatus::Checking);
        assert_eq!(*action_core.settings.update_status(), UpdateStatus::Checking);

        // Both paths stay inert in a build without software updates.
        let (mut viewer, _, _) = setup();
        viewer.set_capabilities(crate::Capabilities::viewer());
        assert!(handle(&mut viewer, "about:update:check", Value::Click).is_empty());
        assert!(manual_check(&mut viewer).is_empty());
    }

    #[test]
    fn about_dialog_renders_ready_update_and_handles_actions() {
        let (mut core, _, _) = setup();
        assert!(build(&core).is_none());
        core.dialog = Some(Panel::About);
        core.settings.set_update_status(UpdateStatus::Ready {
            version: "0.2.0-beta.21".into(),
            notes: "Faster PureRef import and lower texture memory on multi-page boards.".into(),
        });
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "About MiRef"));
        assert!(matches!(
            &tree.find("about:update:status").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Live, dot: true, .. }
                if label == "MiRef 0.2.0 Beta 21 is ready"
        ));
        assert!(tree.find("about:update:restart").is_some());
        assert!(matches!(
            &tree.find("about:licence:text").unwrap().widget,
            Widget::Text { text, tone: Tone::Muted } if text.contains("internal company use")
        ));
        assert!(tree.find("about:licence:website").is_some());
        assert!(tree.find("about:licence:source").is_some());
        assert!(tree.find("about:licence:commercial").is_some());
        assert!(tree.find("about:licence:third-party").is_some());
        assert_eq!(handle(&mut core, "about:licence:website", Value::Click), vec![Effect::OpenUrl(WEBSITE_URL.into())]);
        assert_eq!(handle(&mut core, "about:licence:source", Value::Click), vec![Effect::OpenUrl(SOURCE_CODE_URL.into())]);
        assert_eq!(handle(&mut core, "about:licence:commercial", Value::Click), vec![Effect::OpenUrl(COMMERCIAL_LICENCE_URL.into())]);
        assert_eq!(
            handle(&mut core, "about:licence:third-party", Value::Click),
            vec![Effect::OpenUrl(THIRD_PARTY_NOTICES_URL.into())]
        );
        core.set_busy(Some("Saving board file…".into()));
        // Pressed while busy: queued, then run once the work finishes.
        assert!(!handle(&mut core, "about:update:restart", Value::Click).contains(&Effect::ApplyUpdate));
        assert!(matches!(
            &build(&core).unwrap().find("about:update:restart").unwrap().widget,
            Widget::ActionButton { label, disabled: true, .. } if label == "Restarting…"
        ));
        assert!(core.set_busy(None).contains(&Effect::ApplyUpdate));
        assert!(handle(&mut core, "about:update:restart", Value::Click).is_empty());
        assert!(manual_check(&mut core).is_empty());

        assert_eq!(
            handle(&mut core, "about:update:whats-new", Value::Click),
            vec![Effect::OpenUrl("https://github.com/waynedevvn/MiRef/releases/tag/v0.2.0-beta.21".into())]
        );
        assert!(build(&core).unwrap().find("about:update:notes").is_none());

        // Available update opens the release tag page and the verified download URL.
        core.settings.set_update_status(UpdateStatus::Available {
            version: "0.2.0-beta.5".into(),
            notes: "# MiRef 0.2.0 Beta 5\n- Verified LAN sync fix.\n- Signed updater download.".into(),
            download_url: "https://miref.e18.us/releases/MiRef-0.2.0-build5-macos.dmg".into(),
            changelog_url: "https://miref.e18.us/releases/0.2.0-build5/changelog.md".into(),
        });
        assert_eq!(
            handle(&mut core, "about:update:whats-new", Value::Click),
            vec![Effect::OpenUrl("https://github.com/waynedevvn/MiRef/releases/tag/v0.2.0-beta.5".into())]
        );
        assert_eq!(
            handle(&mut core, "about:update:download", Value::Click),
            vec![Effect::OpenUrl("https://miref.e18.us/releases/MiRef-0.2.0-build5-macos.dmg".into())]
        );

        // Invalid semver with whitespace is rejected by validate_http_url.
        core.settings.set_update_status(UpdateStatus::Ready {
            version: "0.2.0 Beta 4".into(),
            notes: String::new(),
        });
        assert!(matches!(
            handle(&mut core, "about:update:whats-new", Value::Click).as_slice(),
            [Effect::Error(_)]
        ));

        handle(&mut core, "about:update:check", Value::Click);
        assert_eq!(*core.settings.update_status(), UpdateStatus::Checking);

        handle(&mut core, "about:done", Value::Click);
        assert!(core.dialog.is_none());
    }

    #[test]
    fn update_section_keeps_three_slots_in_every_state() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::About);
        let states = [
            UpdateStatus::Checking,
            UpdateStatus::UpToDate,
            UpdateStatus::Available {
                version: "0.2.0-beta.21".into(),
                notes: "Release summary".into(),
                download_url: "https://miref.e18.us/releases/MiRef.dmg".into(),
                changelog_url: String::new(),
            },
            UpdateStatus::Downloading {
                version: "0.2.0-beta.21".into(),
                received: 12 * 1024 * 1024,
                total: 48 * 1024 * 1024,
            },
            UpdateStatus::Ready {
                version: "0.2.0-beta.21".into(),
                notes: "Release summary".into(),
            },
            UpdateStatus::Restarting {
                version: "0.2.0-beta.21".into(),
                notes: "Release summary".into(),
            },
            UpdateStatus::Failed("Connection timed out".into()),
        ];

        for status in states {
            let is_downloading = matches!(status, UpdateStatus::Downloading { .. });
            core.settings.set_update_status(status);
            let tree = build(&core).unwrap();
            let update = tree.find("about:update").unwrap();
            assert_eq!(update.children.len(), 3, "every state must have head, body, actions");
            assert_eq!(update.children[0].id, "about:update:head");
            assert!(matches!(update.children[0].widget, Widget::Row { .. }));
            assert_eq!(update.children[2].id, "about:update:actions");
            assert!(matches!(update.children[2].widget, Widget::Row { .. }));

            if is_downloading {
                assert_eq!(update.children[1].id, "about:update:body");
                assert!(matches!(update.children[1].widget, Widget::Stack { .. }));
                assert_eq!(update.children[1].children.len(), 2);
                assert_eq!(update.children[1].children[0].id, "about:update:bar");
                assert!(matches!(update.children[1].children[0].widget, Widget::Slider { value, .. } if value == 25.0));
                assert_eq!(update.children[1].children[1].id, "about:update:progress-copy");
                assert!(matches!(
                    &update.children[1].children[1].widget,
                    Widget::Text { text, tone: Tone::Muted } if text == "12 MiB of 48 MiB (25%)"
                ));
            } else {
                assert_eq!(update.children[1].id, "about:update:copy");
                assert!(matches!(update.children[1].widget, Widget::Text { .. }));
            }
        }
    }

    #[test]
    fn updates_disabled_skips_auto_check_and_hides_update_card() {
        let (mut core, _, now) = setup();
        core.set_capabilities(crate::Capabilities::viewer());

        assert!(tick(&mut core).is_empty());
        now.set(now.get() + AUTO_CHECK_FIRST_MS + 1_000);
        assert!(tick(&mut core).is_empty());
        assert_eq!(*core.settings.update_status(), UpdateStatus::UpToDate);

        core.dialog = Some(Panel::About);
        let tree = build(&core).unwrap();
        assert!(tree.find("about:update").is_none());
        assert!(tree.find("about:hero").is_some());
        assert!(tree.find("about:licence").is_some());

        assert!(handle(&mut core, "about:update:check", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:restart", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:download", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:whats-new", Value::Click).is_empty());
        assert_eq!(*core.settings.update_status(), UpdateStatus::UpToDate);
    }
}
