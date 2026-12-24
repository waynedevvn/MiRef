//! Progress and conversion warnings of a running board import (`37-import-pur.html`).
use crate::i18n::{tr, trf};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, TextStyle, Tone, Value, Widget};
use crate::{Core, Effect};

/// Core progress state for an active or backgrounded `.pur` / `.mir` board import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Background import job identifier (`0` for fixture/synchronous tracking).
    pub job_id: u64,
    /// Reserved board library identifier for the active import.
    pub board_id: String,
    /// Imported file name (e.g. `"9682_art_direction_master.pur"`).
    pub file_name: String,
    /// Total file size in bytes.
    pub total_bytes: u64,
    /// Optional explicit phase string; derived from `media_done`/`media_total` when empty.
    pub phase: String,
    /// Number of media items imported so far.
    pub media_done: usize,
    /// Total number of media items discovered in the file.
    pub media_total: usize,
    /// Number of notes/texts imported.
    pub notes: usize,
    /// Timestamp in milliseconds when the import started.
    pub started_ms: u64,
    /// Elapsed import duration in milliseconds.
    pub elapsed_ms: u64,
    /// Number of images that could not be converted and were dropped.
    pub dropped_images: usize,
    /// Human-readable conversion warnings.
    pub warnings: Vec<String>,
    /// True once the user chose "Continue in background".
    pub backgrounded: bool,
    /// True once the import finished.
    pub finished: bool,
    /// True if the user requested cancellation.
    pub cancelled: bool,
    /// True when the import adds its items to the open board instead of a new board.
    pub page: bool,
}

impl Progress {
    /// Whole percentage complete in `0..=100`.
    pub fn percent(&self) -> u8 {
        if self.finished {
            return 100;
        }
        if self.media_total == 0 {
            return 0;
        }
        ((self.media_done.min(self.media_total) * 100) / self.media_total) as u8
    }

    /// Current phase line shown above the progress bar.
    pub fn phase_text(&self) -> String {
        if self.finished {
            return tr("Import complete").into_owned();
        }
        if !self.phase.is_empty() {
            return self.phase.clone();
        }
        if self.media_total > 0 {
            let done = self.media_done.to_string();
            let total = self.media_total.to_string();
            trf("Importing media {done} of {total}…", &[("done", &done), ("total", &total)])
        } else {
            tr("Reading board file…").into_owned()
        }
    }
}

/// Busy pill copy shown while the shell reads a large `.pur` or `.mir` file from disk.
pub fn reading_label(file_name: &str) -> String {
    if file_name.trim().is_empty() {
        tr("Reading board file…").into_owned()
    } else {
        trf("Reading {name}…", &[("name", file_name.trim())])
    }
}

/// Begin tracking a board import and open the Import progress dialog.
pub fn start(core: &mut Core, file_name: impl Into<String>, total_bytes: u64) {
    cut!();
    start_job(core, 0, "", file_name, total_bytes);
}

/// Begin tracking an asynchronous board import job and open the Import progress dialog.
pub fn start_job(
    core: &mut Core,
    job_id: u64,
    board_id: impl Into<String>,
    file_name: impl Into<String>,
    total_bytes: u64,
) {
    cut!();
    let now = core.device.now_ms();
    core.sync.import_progress = Some(Progress {
        job_id,
        board_id: board_id.into(),
        file_name: file_name.into(),
        total_bytes,
        started_ms: now,
        ..Default::default()
    });
    core.dialog = Some(Panel::ImportProgress);
}

/// Apply an incremental progress step from a running background board import.
pub fn on_step(
    core: &mut Core,
    job_id: u64,
    phase: String,
    media_done: usize,
    media_total: usize,
    notes: usize,
    dropped_images: usize,
    warnings: Vec<String>,
) -> Vec<Effect> {
    cut!();
    let now = core.device.now_ms();
    let Some(progress) = core.sync.import_progress.as_mut() else {
        return Vec::new();
    };
    if progress.job_id != job_id || progress.cancelled || progress.finished {
        return Vec::new();
    }
    progress.phase = phase;
    progress.media_done = media_done;
    progress.media_total = media_total;
    progress.notes = notes;
    progress.dropped_images = dropped_images;
    progress.warnings = warnings;
    progress.elapsed_ms = now.saturating_sub(progress.started_ms);
    let bg_label = progress.backgrounded.then(|| {
        let pct = progress.percent().to_string();
        if progress.media_total > 0 {
            trf("Importing {name} ({pct}%)…", &[("name", &progress.file_name), ("pct", &pct)])
        } else {
            trf("Importing {name}…", &[("name", &progress.file_name)])
        }
    });
    if let Some(label) = bg_label {
        core.media.busy = Some(label);
    }
    vec![Effect::View]
}

/// Finalize a background board import, committing the board or reporting failure.
pub fn on_finish(
    core: &mut Core,
    job_id: u64,
    result: Result<crate::library::PreparedBoardImport, String>,
) -> Vec<Effect> {
    cut!();
    let Some(progress) = core.sync.import_progress.clone() else {
        crate::pur_page::sweep(core, job_id);
        return Vec::new();
    };
    if progress.job_id != job_id || progress.cancelled {
        crate::pur_page::sweep(core, job_id);
        return Vec::new();
    }
    if progress.backgrounded {
        core.media.busy = None;
    }
    if progress.page {
        return crate::pur_page::on_finish(core, progress, result);
    }
    match result {
        Ok(prepared) => {
            let media_total = prepared.media_total;
            let notes = prepared.notes;
            let dropped = prepared.dropped_images;
            let warnings = prepared.warnings.clone();
            let title = prepared.title.clone();
            let board_id = progress.board_id.clone();
            match crate::library::commit_prepared_import(core, &board_id, prepared) {
                Ok(mut effects) => {
                    let has_warnings = !warnings.is_empty() || dropped > 0;
                    if progress.backgrounded || !has_warnings {
                        clear(core);
                        let body = summary_body(media_total, notes, warnings.len());
                        crate::panels::toasts::push_notice(core, trf("Imported {title}", &[("title", &title)]), body);
                    } else {
                        update(core, media_total, media_total, notes, dropped, warnings);
                        finish(core);
                        core.dialog = Some(Panel::ImportProgress);
                    }
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                    effects
                }
                Err(err) => {
                    clear(core);
                    let msg = err.to_string();
                    crate::panels::toasts::push_error(core, tr("Could not import board"), msg.clone());
                    vec![Effect::Error(msg), Effect::View]
                }
            }
        }
        Err(message) => {
            clear(core);
            crate::panels::toasts::push_error(core, tr("Could not import board"), message.clone());
            vec![Effect::Error(message), Effect::View]
        }
    }
}

/// Toast body of a finished import: image and note counts plus the warning count.
pub(crate) fn summary_body(media_total: usize, notes: usize, warnings: usize) -> String {
    let imgs = media_total.to_string();
    let nts = notes.to_string();
    match warnings {
        0 => trf("{images} images, {notes} notes", &[("images", &imgs), ("notes", &nts)]),
        1 => trf("{images} images, {notes} notes (1 warning)", &[("images", &imgs), ("notes", &nts)]),
        w => {
            let ws = w.to_string();
            trf(
                "{images} images, {notes} notes ({count} warnings)",
                &[("images", &imgs), ("notes", &nts), ("count", &ws)],
            )
        }
    }
}

/// Update counters and conversion warnings on the running import.
pub fn update(
    core: &mut Core,
    media_done: usize,
    media_total: usize,
    notes: usize,
    dropped_images: usize,
    warnings: Vec<String>,
) {
    cut!();
    let now = core.device.now_ms();
    if let Some(progress) = core.sync.import_progress.as_mut() {
        progress.media_done = media_done;
        progress.media_total = media_total;
        progress.notes = notes;
        progress.dropped_images = dropped_images;
        progress.warnings = warnings;
        progress.elapsed_ms = now.saturating_sub(progress.started_ms);
    }
}

/// Mark the running import as finished.
pub fn finish(core: &mut Core) {
    cut!();
    let now = core.device.now_ms();
    if let Some(progress) = core.sync.import_progress.as_mut() {
        progress.finished = true;
        progress.media_done = progress.media_total;
        progress.elapsed_ms = now.saturating_sub(progress.started_ms);
    }
}

/// Clear any active import progress state.
pub fn clear(core: &mut Core) {
    cut!();
    core.sync.import_progress = None;
    if core.dialog == Some(Panel::ImportProgress) {
        core.dialog = None;
    }
}

/// Update elapsed time on `Event::Tick` while an import is running.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    let now = core.device.now_ms();
    let Some(progress) = core.sync.import_progress.as_mut() else {
        return Vec::new();
    };
    if progress.finished || progress.cancelled {
        return Vec::new();
    }
    let elapsed = now.saturating_sub(progress.started_ms);
    if elapsed == progress.elapsed_ms {
        return Vec::new();
    }
    progress.elapsed_ms = elapsed;
    if core.dialog == Some(Panel::ImportProgress) {
        vec![Effect::View]
    } else {
        Vec::new()
    }
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        let mib = b / MIB;
        if (mib - mib.round()).abs() < 0.05 {
            format!("{} MiB", mib.round() as u64)
        } else {
            format!("{mib:.1} MiB")
        }
    } else if b >= KIB {
        format!("{} KiB", (b / KIB).round() as u64)
    } else {
        format!("{bytes} B")
    }
}

fn format_elapsed(ms: u64) -> String {
    if ms >= 60_000 {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

fn stat_box(id: &str, label: &str, value: String) -> Node {
    let value_widget = if id == "import-progress:stat:elapsed" {
        Widget::TextStyled { text: value, tone: Tone::Normal, style: TextStyle::TabularValue }
    } else {
        Widget::Text { text: value, tone: Tone::Normal }
    };
    Node::with(
        id,
        Widget::Stack { gap: theme::SPACE_2 },
        vec![
            Node::leaf(format!("{id}:label"), Widget::Text { text: label.into(), tone: Tone::Muted }),
            Node::leaf(format!("{id}:value"), value_widget),
        ],
    )
}

/// Build the Import progress dialog tree when open and an import is tracked.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::ImportProgress) {
        return None;
    }
    let progress = core.sync.import_progress.as_ref()?;
    let pct = progress.percent();
    let ext = progress.file_name.rsplit('.').next().unwrap_or("");
    let is_miref = ext.eq_ignore_ascii_case("mir");
    let title = if is_miref { tr("Importing MiRef board") } else { tr("Importing PureRef board") };

    let meta = Node::with(
        "import-progress:meta",
        Widget::Row { gap: theme::SPACE_10 },
        vec![
            Node::leaf(
                "import-progress:file",
                Widget::Text { text: progress.file_name.clone(), tone: Tone::Muted },
            ),
            Node::leaf(
                "import-progress:size",
                Widget::Badge {
                    label: format_size(progress.total_bytes),
                    tone: BadgeTone::Neutral,
                    icon: None,
                    dot: false,
                },
            ),
        ],
    );

    let progress_band = Node::with(
        "import-progress:progress",
        Widget::Stack { gap: theme::SPACE_11 },
        vec![
            Node::with(
                "import-progress:head",
                Widget::Row { gap: theme::SPACE_12 },
                vec![
                    Node::leaf(
                        "import-progress:phase",
                        Widget::Text { text: progress.phase_text(), tone: Tone::Normal },
                    ),
                    if !progress.finished && progress.media_total == 0 {
                        Node::leaf(
                            "import-progress:parsing",
                            Widget::Badge {
                                label: tr("Parsing…").into_owned(),
                                tone: BadgeTone::Gold,
                                icon: Some("spinner.svg".into()),
                                dot: false,
                            },
                        )
                    } else {
                        Node::leaf(
                            "import-progress:pct",
                            Widget::Text { text: format!("{pct}%"), tone: Tone::Normal },
                        )
                    },
                ],
            ),
            Node::leaf(
                "import-progress:bar",
                Widget::Slider {
                    label: String::new(),
                    value: f32::from(pct),
                    min: 0.0,
                    max: 100.0,
                    display: String::new(),
                    disabled: true,
                },
            ),
            Node::with(
                "import-progress:stats",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    stat_box(
                        "import-progress:stat:images",
                        &tr("Images"),
                        format!("{} / {}", progress.media_done, progress.media_total),
                    ),
                    stat_box("import-progress:stat:notes", &tr("Notes"), progress.notes.to_string()),
                    stat_box(
                        "import-progress:stat:elapsed",
                        &tr("Elapsed"),
                        format_elapsed(progress.elapsed_ms),
                    ),
                ],
            ),
        ],
    );

    let mut children = vec![meta, progress_band];

    if !progress.warnings.is_empty() || progress.dropped_images > 0 {
        let dropped_label = if progress.dropped_images == 1 {
            tr("1 dropped image").into_owned()
        } else {
            let count = progress.dropped_images.to_string();
            trf("{count} dropped images", &[("count", &count)])
        };
        let warn_count_label = if progress.warnings.len() == 1 {
            tr("1 warning").into_owned()
        } else {
            let count = progress.warnings.len().to_string();
            trf("{count} warnings", &[("count", &count)])
        };
        let mut warn_children = vec![Node::with(
            "import-progress:warn-head",
            Widget::Row { gap: theme::SPACE_12 },
            vec![
                Node::leaf(
                    "import-progress:warn-title",
                    Widget::Badge {
                        label: tr("Conversion warnings").into_owned(),
                        tone: BadgeTone::Warn,
                        icon: Some("alert-triangle.svg".into()),
                        dot: false,
                    },
                ),
                Node::with(
                    "import-progress:warn-summary",
                    Widget::Row { gap: theme::SPACE_10 },
                    vec![
                        Node::leaf(
                            "import-progress:warn-dropped",
                            Widget::Badge {
                                label: dropped_label,
                                tone: if progress.dropped_images == 0 {
                                    BadgeTone::Live
                                } else {
                                    BadgeTone::Danger
                                },
                                icon: None,
                                dot: false,
                            },
                        ),
                        Node::leaf(
                            "import-progress:warn-count",
                            Widget::Text { text: warn_count_label, tone: Tone::Muted },
                        ),
                    ],
                ),
            ],
        )];

        let items: Vec<Node> = progress
            .warnings
            .iter()
            .enumerate()
            .map(|(idx, warning)| {
                Node::with(
                    format!("import-progress:warning:{idx}"),
                    Widget::Row { gap: theme::SPACE_9 },
                    vec![
                        Node::leaf(
                            format!("import-progress:warning:{idx}:icon"),
                            Widget::Badge {
                                label: String::new(),
                                tone: BadgeTone::Warn,
                                icon: Some("info-circle.svg".into()),
                                dot: false,
                            },
                        ),
                        Node::leaf(
                            format!("import-progress:warning:{idx}:text"),
                            Widget::Text { text: warning.clone(), tone: Tone::Normal },
                        ),
                    ],
                )
            })
            .collect();
        warn_children.push(Node::with(
            "import-progress:warn-list",
            Widget::Stack { gap: theme::SPACE_6 },
            items,
        ));
        children.push(Node::with(
            "import-progress:warnings",
            Widget::Stack { gap: theme::SPACE_11 },
            warn_children,
        ));
    }

    let primary_label = if progress.finished { tr("Done") } else { tr("Continue in background") };
    let mut foot_actions = Vec::new();
    if !progress.finished {
        foot_actions.push(Node::leaf(
            "import-progress:cancel",
            Widget::ActionButton {
                label: tr("Cancel").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
    }
    foot_actions.push(Node::leaf(
        "import-progress:background",
        Widget::ActionButton {
            label: primary_label.into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Gold,
            disabled: false,
        },
    ));

    children.push(Node::leaf("import-progress:foot-divider", Widget::Divider));
    children.push(Node::with(
        "import-progress:foot",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "import-progress:foot-note",
                Widget::TextStyled {
                    text: if progress.finished {
                        tr("The board is ready. Review the warnings, then press Done.")
                    } else {
                        tr("Your current board stays unchanged until import completes.")
                    }
                    .into_owned(),
                    tone: Tone::Muted,
                    style: TextStyle::CaptionWrap,
                },
            ),
            Node::with("import-progress:foot-actions", Widget::Row { gap: theme::SPACE_8 }, foot_actions),
        ],
    ));

    Some(Node::with("import-progress", Widget::Dialog { title: title.into_owned() }, children))
}

/// Handle Cancel, Continue in background, or dialog close on the Import progress dialog.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::ImportProgress) || value != Value::Click {
        return Vec::new();
    }
    match id {
        "import-progress" | "import-progress:background" => {
            let mut bg_label = None;
            if let Some(progress) = core.sync.import_progress.as_mut() {
                if progress.finished {
                    core.sync.import_progress = None;
                } else {
                    progress.backgrounded = true;
                    let pct = progress.percent().to_string();
                    bg_label = Some(if progress.media_total > 0 {
                        trf("Importing {name} ({pct}%)…", &[("name", &progress.file_name), ("pct", &pct)])
                    } else {
                        trf("Importing {name}…", &[("name", &progress.file_name)])
                    });
                }
            }
            if let Some(label) = bg_label {
                core.media.busy = Some(label);
            }
            core.dialog = None;
            vec![Effect::View]
        }
        "import-progress:cancel" => {
            let job_id = core.sync.import_progress.as_ref().map(|p| p.job_id).unwrap_or(0);
            if let Some(progress) = core.sync.import_progress.as_mut() {
                progress.cancelled = true;
            }
            core.sync.import_progress = None;
            crate::pur_page::cancel(core);
            core.media.busy = None;
            core.dialog = None;
            let mut effects = vec![Effect::View];
            if job_id != 0 {
                effects.push(Effect::CancelBoardImport(job_id));
            }
            effects
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::dispatch_open;
    use crate::{Device, Event, Store};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct Mem(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
    impl Store for Mem {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
    }

    struct ClockDevice(Rc<Cell<u64>>);
    impl Device for ClockDevice {
        fn now_ms(&self) -> u64 { self.0.get() }
        fn node_id(&self) -> String { String::new() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    #[test]
    fn finished_import_says_complete_over_the_last_step_phase() {
        let p = Progress { phase: "Saving imported media…".into(), finished: true, ..Default::default() };
        assert_eq!(p.phase_text(), "Import complete");
    }

    #[test]
    fn import_progress_matches_demo_and_handles_tick_and_background() {
        let now = Rc::new(Cell::new(100_000));
        let mut core = Core::new(Box::new(Mem::default()), 1);
        core.set_device(Box::new(ClockDevice(now.clone())));

        start(&mut core, "9682_art_direction_master.pur", 184 * 1024 * 1024);
        now.set(104_200);
        update(
            &mut core,
            218,
            294,
            16,
            0,
            vec![
                "Note font \"Comic Neue\" is not installed on this device; substituted with Plus Jakarta Sans.".into(),
                "2 nested PureRef groups were flattened to keep item stacking order exact.".into(),
                "Image \"lantern_glow_ref.tiff\" was converted to PNG for GPU rendering.".into(),
                "Canvas background colour (#1e1e1e) was preserved as the board backdrop.".into(),
            ],
        );

        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "Importing PureRef board"));
        assert!(matches!(
            &tree.find("import-progress:size").unwrap().widget,
            Widget::Badge { label, .. } if label == "184 MiB"
        ));
        assert!(matches!(
            &tree.find("import-progress:phase").unwrap().widget,
            Widget::Text { text, .. } if text == "Importing media 218 of 294…"
        ));
        assert!(matches!(
            &tree.find("import-progress:pct").unwrap().widget,
            Widget::Text { text, .. } if text == "74%"
        ));
        assert!(matches!(
            &tree.find("import-progress:stat:elapsed:value").unwrap().widget,
            Widget::TextStyled { text, style: TextStyle::TabularValue, .. } if text == "4.2 s"
        ));
        assert!(matches!(
            &tree.find("import-progress:warn-dropped").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Live, .. } if label == "0 dropped images"
        ));
        assert!(matches!(
            &tree.find("import-progress:warn-count").unwrap().widget,
            Widget::Text { text, .. } if text == "4 warnings"
        ));

        now.set(105_000);
        let tick_effects = core.dispatch(Event::Tick, &Default::default());
        assert!(tick_effects.contains(&Effect::View));
        assert_eq!(core.sync.import_progress.as_ref().unwrap().elapsed_ms, 5_000);

        handle(&mut core, "import-progress:background", Value::Click);
        assert!(core.dialog.is_none());
        assert!(core.sync.import_progress.as_ref().unwrap().backgrounded);
    }

    #[test]
    fn async_board_import_drives_steps_background_cancel_and_finish() {
        let now = Rc::new(Cell::new(10_000));
        let mut core = Core::new(Box::new(Mem::default()), 1);
        core.set_device(Box::new(ClockDevice(now.clone())));
        core.set_async_import(true);

        let snap = ref_editor::Editor::new("src", "Imported Study").unwrap().snapshot().unwrap();
        let start_fx = dispatch_open(
            &mut core,
            Event::File { purpose: "import".into(), name: "study.mir".into(), bytes: snap.clone() },
        );
        let (job_id, board_id) = start_fx.iter().find_map(|e| match e {
            Effect::RunBoardImport { job_id, board_id, .. } => Some((*job_id, board_id.clone())),
            _ => None,
        }).expect("async import emits RunBoardImport");
        assert_eq!(core.dialog, Some(Panel::ImportProgress));
        let initial_tree = build(&core).unwrap();
        assert!(matches!(
            &initial_tree.find("import-progress:parsing").unwrap().widget,
            Widget::Badge { label, icon, .. } if label == "Parsing…" && icon.as_deref() == Some("spinner.svg")
        ));

        // Step updates counts and elapsed time; backgrounding exposes busy pill.
        now.set(11_500);
        let step_fx = core.dispatch(
            Event::ImportStep {
                job_id,
                phase: String::new(),
                media_done: 3,
                media_total: 10,
                notes: 2,
                dropped_images: 0,
                warnings: vec!["Minor warning".into()],
            },
            &Default::default(),
        );
        assert!(step_fx.contains(&Effect::View));
        assert_eq!(core.sync.import_progress.as_ref().unwrap().elapsed_ms, 1_500);
        let step_tree = build(&core).unwrap();
        assert!(step_tree.find("import-progress:parsing").is_none());
        assert!(matches!(
            &step_tree.find("import-progress:pct").unwrap().widget,
            Widget::Text { text, .. } if text == "30%"
        ));

        handle(&mut core, "import-progress:background", Value::Click);
        assert!(core.dialog.is_none());
        assert!(core.media.busy.as_deref().is_some_and(|s| s.contains("30%")));

        // Finishing commits the prepared import, opens the board, and clears busy state.
        let prepared = crate::library::prepare_board_import(&board_id, "study.mir", snap.clone(), |_| true).unwrap();
        let fin_fx = core.dispatch(Event::ImportFinish { job_id, result: Ok(prepared) }, &Default::default());
        assert!(fin_fx.contains(&Effect::BoardChanged));
        assert_eq!(core.board_id(), Some(board_id.as_str()));
        assert!(core.media.busy.is_none());
        assert!(core.sync.import_progress.is_none());

        // Cancelling emits CancelBoardImport and ignores late completion events.
        let fx2 = dispatch_open(
            &mut core,
            Event::File { purpose: "import".into(), name: "cancel.mir".into(), bytes: snap.clone() },
        );
        let (job2, board2) = fx2.iter().find_map(|e| match e {
            Effect::RunBoardImport { job_id, board_id, .. } => Some((*job_id, board_id.clone())),
            _ => None,
        }).unwrap();
        let cancel_fx = handle(&mut core, "import-progress:cancel", Value::Click);
        assert!(cancel_fx.contains(&Effect::CancelBoardImport(job2)));
        assert!(core.dialog.is_none());
        assert!(core.sync.import_progress.is_none());

        let prepared2 = crate::library::prepare_board_import(&board2, "cancel.mir", snap.clone(), |_| true).unwrap();
        let late_fx = core.dispatch(Event::ImportFinish { job_id: job2, result: Ok(prepared2) }, &Default::default());
        assert!(late_fx.is_empty());
        assert_eq!(core.board_id(), Some(board_id.as_str()));

        // Callback returning false aborts prepare_board_import immediately.
        assert!(crate::library::prepare_board_import("aborted", "cancel.mir", snap, |_| false).is_err());
    }
}
