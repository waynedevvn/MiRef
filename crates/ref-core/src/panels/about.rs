//! The About MiRef dialog (`05-about`) with software update status.
use crate::i18n::{tr, trf};
use crate::panels::library::app_version;
use crate::settings::UpdateStatus;
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

pub const WEBSITE_URL: &str = "https://miref.e18.us";
pub const SOURCE_CODE_URL: &str = "https://github.com/waynedevvn/MiRef";
pub const COMMERCIAL_LICENCE_URL: &str = "https://miref.e18.us/licence";
pub const THIRD_PARTY_NOTICES_URL: &str =
    "https://github.com/waynedevvn/MiRef/blob/main/THIRD_PARTY_NOTICES.md";

fn platform_label() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macOS (Apple silicon)"
    } else if cfg!(target_os = "macos") {
        "macOS (Intel)"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_arch = "wasm32") {
        "Web (WebAssembly)"
    } else {
        "Desktop"
    }
}

fn meta_row(id: &str, key: &str, value: &str, mono: bool) -> Node {
    let val_node = if mono {
        Node::leaf(format!("about:meta:{id}:val"), Widget::Kbd { keys: value.into(), boxed: false })
    } else {
        Node::leaf(
            format!("about:meta:{id}:val"),
            Widget::Text { text: value.into(), tone: Tone::Normal },
        )
    };
    Node::with(
        format!("about:meta:{id}"),
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                format!("about:meta:{id}:key"),
                Widget::Text { text: key.into(), tone: Tone::Muted },
            ),
            val_node,
        ],
    )
}

fn update_card(core: &Core) -> Node {
    let mut rows = Vec::new();
    match &core.settings.update_status {
        UpdateStatus::Ready { version, notes } => {
            let version = &crate::update::version_label(version);
            rows.push(Node::with(
                "about:update:head",
                Widget::Row { gap: theme::SPACE_12 },
                vec![
                    Node::leaf(
                        "about:update:status",
                        Widget::Badge {
                            label: trf("MiRef {version} is ready", &[("version", version)]),
                            tone: BadgeTone::Live,
                            icon: None,
                            dot: true,
                        },
                    ),
                    Node::leaf(
                        "about:update:whats-new",
                        Widget::ActionButton {
                            label: tr("What's new").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Ghost,
                            disabled: false,
                        },
                    ),
                ],
            ));
            // The release notes summary, then this device's own state of the download.
            let summary = crate::update::summary_line(notes);
            let copy = if summary.is_empty() {
                tr("Downloaded and ready to install.").into_owned()
            } else {
                trf("{summary} Downloaded and ready to install.", &[("summary", &summary)])
            };
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text { text: copy, tone: Tone::Muted },
            ));
            if core.settings.update_notes_open {
                let cleaned = crate::update::clean_notes(notes);
                let body = if cleaned.is_empty() {
                    tr("No release notes were included with this update.").into_owned()
                } else {
                    cleaned
                };
                rows.push(Node::leaf(
                    "about:update:notes",
                    Widget::Text {
                        text: body,
                        tone: Tone::Muted,
                    },
                ));
            }
            rows.push(Node::with(
                "about:update:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "about:update:restart",
                        Widget::ActionButton {
                            label: tr("Restart to update").into_owned(),
                            icon: Some("refresh.svg".into()),
                            shortcut: None,
                            kind: ButtonKind::Gold,
                            disabled: false,
                        },
                    ),
                    Node::leaf(
                        "about:update:check",
                        Widget::ActionButton {
                            label: tr("Check for updates").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Surface,
                            disabled: false,
                        },
                    ),
                ],
            ));
        }
        UpdateStatus::Checking => {
            rows.push(Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Checking for updates…").into_owned(),
                    tone: BadgeTone::Neutral,
                    icon: Some("refresh.svg".into()),
                    dot: false,
                },
            ));
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text {
                    text: tr("Looking for the latest MiRef release.").into_owned(),
                    tone: Tone::Muted,
                },
            ));
            rows.push(Node::with(
                "about:update:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![Node::leaf(
                    "about:update:check",
                    Widget::ActionButton {
                        label: tr("Check for updates").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: true,
                    },
                )],
            ));
        }
        UpdateStatus::Available { version, notes, download_url, .. } => {
            let version = &crate::update::version_label(version);
            rows.push(Node::with(
                "about:update:head",
                Widget::Row { gap: theme::SPACE_12 },
                vec![
                    Node::leaf(
                        "about:update:status",
                        Widget::Badge {
                            label: trf("MiRef {version} is available", &[("version", version)]),
                            tone: BadgeTone::Gold,
                            icon: None,
                            dot: true,
                        },
                    ),
                    Node::leaf(
                        "about:update:whats-new",
                        Widget::ActionButton {
                            label: tr("What's new").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Ghost,
                            disabled: false,
                        },
                    ),
                ],
            ));
            let summary = crate::update::summary_line(notes);
            let copy = if summary.is_empty() {
                tr("Signed in-place installation is not available for this build. Open the verified download to update.").into_owned()
            } else {
                trf("{summary} Open the verified download to install this update.", &[("summary", &summary)])
            };
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text { text: copy, tone: Tone::Muted },
            ));
            if core.settings.update_notes_open {
                let cleaned = crate::update::clean_notes(notes);
                let body = if cleaned.is_empty() {
                    tr("No release notes were included with this update.").into_owned()
                } else {
                    cleaned
                };
                rows.push(Node::leaf(
                    "about:update:notes",
                    Widget::Text { text: body, tone: Tone::Muted },
                ));
            }
            rows.push(Node::with(
                "about:update:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "about:update:download",
                        Widget::ActionButton {
                            label: tr("Download update").into_owned(),
                            icon: Some("download.svg".into()),
                            shortcut: None,
                            kind: ButtonKind::Gold,
                            disabled: crate::media::validate_http_url(download_url).is_err(),
                        },
                    ),
                    Node::leaf(
                        "about:update:check",
                        Widget::ActionButton {
                            label: tr("Check for updates").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Surface,
                            disabled: false,
                        },
                    ),
                ],
            ));
        }
        UpdateStatus::Downloading { version, received, total } => {
            let version = &crate::update::version_label(version);
            let pct = if *total > 0 { (*received * 100 / *total).min(100) } else { 0 };
            rows.push(Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Downloading update…").into_owned(),
                    tone: BadgeTone::Gold,
                    icon: Some("spinner.svg".into()),
                    dot: false,
                },
            ));
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text {
                    text: if *total > 0 {
                        let pct_s = pct.to_string();
                        trf("Downloading MiRef {version} ({pct}%).", &[("version", version), ("pct", &pct_s)])
                    } else {
                        trf("Downloading MiRef {version}…", &[("version", version)])
                    },
                    tone: Tone::Muted,
                },
            ));
        }
        UpdateStatus::Failed(reason) => {
            rows.push(Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: tr("Update check failed").into_owned(),
                    tone: BadgeTone::Danger,
                    icon: Some("error-circle.svg".into()),
                    dot: false,
                },
            ));
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text { text: reason.clone(), tone: Tone::Error },
            ));
            rows.push(Node::with(
                "about:update:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![Node::leaf(
                    "about:update:check",
                    Widget::ActionButton {
                        label: tr("Check for updates").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: false,
                    },
                )],
            ));
        }
        UpdateStatus::UpToDate => {
            rows.push(Node::leaf(
                "about:update:status",
                Widget::Badge {
                    label: trf("MiRef {version} is up to date", &[("version", &app_version())]),
                    tone: BadgeTone::Live,
                    icon: None,
                    dot: true,
                },
            ));
            rows.push(Node::leaf(
                "about:update:copy",
                Widget::Text {
                    text: tr("You are running the latest version on this device.").into_owned(),
                    tone: Tone::Muted,
                },
            ));
            rows.push(Node::with(
                "about:update:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![Node::leaf(
                    "about:update:check",
                    Widget::ActionButton {
                        label: tr("Check for updates").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: false,
                    },
                )],
            ));
        }
    }
    Node::with("about:update", Widget::Stack { gap: theme::SPACE_10 }, rows)
}

/// First quiet update check after start (`15 s`), so launch stays fast.
pub const AUTO_CHECK_FIRST_MS: u64 = 15_000;
/// Later quiet update checks while the app stays open (`6 h`).
pub const AUTO_CHECK_EVERY_MS: u64 = 6 * 60 * 60 * 1000;

/// Check for updates without a notice: shortly after start, then every six hours. A ready update
/// shows the update banner; a failed quiet check only shows in About.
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
    if !matches!(core.settings.update_status, UpdateStatus::UpToDate | UpdateStatus::Failed(_)) {
        return Vec::new();
    }
    core.settings.update_status = UpdateStatus::Checking;
    vec![Effect::CheckUpdates, Effect::View]
}

/// Licence notice and links (website, source, commercial licence).
fn licence_block() -> Node {
    Node::with(
        "about:licence",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "about:licence:text",
                Widget::Text {
                    text: tr("MiRef is free for personal use, study and education under the PolyForm Noncommercial License 1.0.0. Other commercial use needs a paid licence.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf(
                "about:licence:copyright",
                Widget::Text {
                    text: tr("© 2026 Wayne. MiRef and the MiRef logo are trademarks of Wayne.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::with(
                "about:licence:links",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf("about:licence:website", Widget::ActionButton { label: tr("Website").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false }),
                    Node::leaf("about:licence:source", Widget::ActionButton { label: tr("Source code").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false }),
                    Node::leaf("about:licence:commercial", Widget::ActionButton { label: tr("Commercial licence").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false }),
                    Node::leaf("about:licence:third-party", Widget::ActionButton { label: tr("Third-party licences").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false }),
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
            Node::leaf(
                "about:tagline",
                Widget::Text {
                    text: tr("A workspace for references, sketches, and visual thinking.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
        ],
    );
    let meta = Node::with(
        "about:meta",
        Widget::Stack { gap: theme::SPACE_6 },
        vec![
            meta_row("formats", &tr("Board formats"), ".mir, .pur", true),
            meta_row("platform", &tr("Platform"), platform_label(), false),
            meta_row("storage", &tr("Storage"), &tr("Saved locally on this device"), false),
            meta_row("sync", &tr("Peer sync"), &tr("Direct LAN & relay optional"), false),
        ],
    );
    let footer = Node::with(
        "about:footer",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "about:legal",
                Widget::Text { text: tr("Studio 18 art tools").into_owned(), tone: Tone::Muted },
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
    let mut children = vec![hero, meta, licence_block()];
    if core.caps.updates {
        children.push(update_card(core));
    }
    children.push(Node::leaf("about:footer:divider", Widget::Divider));
    children.push(footer);
    Some(Node::with(
        "about",
        Widget::Dialog { title: tr("About MiRef").into_owned() },
        children,
    ))
}

/// Handle update checks, release notes toggle, and dismiss actions in the About dialog.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !core.caps.updates && id.starts_with("about:update:") {
        return Vec::new();
    }
    match (id, value) {
        ("about" | "about:done", Value::Click) => {
            core.dialog = None;
            vec![Effect::View]
        }
        ("about:update:whats-new", Value::Click) => {
            if let UpdateStatus::Available { notes, changelog_url, .. } = &core.settings.update_status
                && notes.trim().is_empty()
                && let Ok(valid) = crate::media::validate_http_url(changelog_url)
            {
                return vec![Effect::OpenUrl(valid)];
            }
            core.settings.update_notes_open = !core.settings.update_notes_open;
            vec![Effect::View]
        }
        ("about:update:download", Value::Click) => {
            if let UpdateStatus::Available { download_url, .. } = &core.settings.update_status {
                return match crate::media::validate_http_url(download_url) {
                    Ok(valid) => vec![Effect::OpenUrl(valid)],
                    Err(msg) => vec![Effect::Error(msg)],
                };
            }
            Vec::new()
        }
        ("about:update:check", Value::Click) => {
            core.settings.update_status = UpdateStatus::Checking;
            core.media.update_banner_dismissed = false;
            vec![Effect::CheckUpdates, Effect::Notice(tr("Checking for updates…").into_owned()), Effect::View]
        }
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
        assert_eq!(tick(&mut core), vec![Effect::CheckUpdates, Effect::View]);
        assert_eq!(*core.settings.update_status(), UpdateStatus::Checking);
        core.settings.set_update_status(UpdateStatus::UpToDate);
        now.set(now.get() + AUTO_CHECK_EVERY_MS - 1);
        assert!(tick(&mut core).is_empty());
        core.settings.set_update_status(UpdateStatus::Ready { version: "0.2.0 Beta 6".into(), notes: String::new() });
        now.set(now.get() + 1);
        assert!(tick(&mut core).is_empty(), "a ready update is not checked again");
    }

    #[test]
    fn about_dialog_renders_ready_update_and_handles_actions() {
        let (mut core, _, _) = setup();
        assert!(build(&core).is_none());
        core.dialog = Some(Panel::About);
        core.settings.set_update_status(UpdateStatus::Ready {
            version: "0.2.0 Beta 4".into(),
            notes: "Faster PureRef import and lower texture memory on multi-page boards.".into(),
        });
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "About MiRef"));
        assert!(matches!(
            &tree.find("about:update:status").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Live, dot: true, .. }
                if label == "MiRef 0.2.0 Beta 4 is ready"
        ));
        assert!(tree.find("about:update:restart").is_some());
        assert!(tree.find("about:meta:formats").is_some());
        assert!(matches!(
            &tree.find("about:licence:text").unwrap().widget,
            Widget::Text { text, tone: Tone::Muted } if text.contains("PolyForm Noncommercial License 1.0.0")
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
        assert!(core.set_busy(None).contains(&Effect::ApplyUpdate));

        handle(&mut core, "about:update:whats-new", Value::Click);
        assert!(matches!(
            &build(&core).unwrap().find("about:update:notes").unwrap().widget,
            Widget::Text { text, .. }
                if text == "Faster PureRef import and lower texture memory on multi-page boards."
        ));

        // Available update shows real notes inline and opens the verified download URL.
        core.settings.set_update_status(UpdateStatus::Available {
            version: "0.2.0-beta.5".into(),
            notes: "# MiRef 0.2.0 Beta 5\n- Verified LAN sync fix.\n- Signed updater download.".into(),
            download_url: "https://miref.e18.us/releases/MiRef-0.2.0-build5-macos.dmg".into(),
            changelog_url: "https://miref.e18.us/releases/0.2.0-build5/changelog.md".into(),
        });
        assert!(matches!(
            &build(&core).unwrap().find("about:update:notes").unwrap().widget,
            Widget::Text { text, .. } if text.contains("Verified LAN sync fix.")
        ));
        assert_eq!(
            handle(&mut core, "about:update:download", Value::Click),
            vec![Effect::OpenUrl("https://miref.e18.us/releases/MiRef-0.2.0-build5-macos.dmg".into())]
        );

        handle(&mut core, "about:update:check", Value::Click);
        assert_eq!(*core.settings.update_status(), UpdateStatus::Checking);

        handle(&mut core, "about:done", Value::Click);
        assert!(core.dialog.is_none());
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
        assert!(tree.find("about:meta").is_some());

        assert!(handle(&mut core, "about:update:check", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:restart", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:download", Value::Click).is_empty());
        assert!(handle(&mut core, "about:update:whats-new", Value::Click).is_empty());
        assert_eq!(*core.settings.update_status(), UpdateStatus::UpToDate);
    }
}
