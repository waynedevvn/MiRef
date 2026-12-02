//! The Import media and Add media URL dialogs (`36-import-media.html`).
use crate::i18n::{tr, trf};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect, media};
use ref_editor::{Command, Kind};

/// Which step of the Import media flow is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// Two-option picker: Files or URL.
    #[default]
    Choose,
    /// Paste a direct media, YouTube, or Vimeo URL.
    Url,
    /// Select which images discovered on an HTML page to download and add.
    PageImages,
}

/// Media type chosen when adding a direct web URL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    /// Video or embeddable player link (YouTube, Vimeo, MP4, WebM).
    #[default]
    Video,
    /// Animated GIF link.
    Gif,
    /// Static image link.
    Image,
}

impl MediaKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Gif => "gif",
            Self::Image => "image",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "video" => Some(Self::Video),
            "gif" => Some(Self::Gif),
            "image" => Some(Self::Image),
            _ => None,
        }
    }
}

/// Core state for the Import media and Add media URL dialogs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// Currently visible dialog step.
    pub view: View,
    /// Highlighted choice in `View::Choose` (`"files"` or `"url"`).
    pub selected_option: Option<String>,
    /// Draft URL entered in `View::Url`.
    pub url: String,
    /// Selected direct URL media type.
    pub kind: MediaKind,
    /// Validation error shown under the URL input.
    pub error: String,
    /// True when opened directly in `View::Url` so Cancel closes instead of going back.
    pub direct_url: bool,
    /// Active `Effect::Fetch` purpose token while a URL submitted from this dialog is downloading.
    pub fetching: Option<String>,
    /// Source page URL when showing discovered page images (`View::PageImages`).
    pub page_url: String,
    /// Candidate image URLs discovered on `page_url` (`View::PageImages`).
    pub page_images: Vec<String>,
    /// Selection flags aligned with `page_images`.
    pub page_selected: Vec<bool>,
    /// Optional world-space target captured when the page URL was submitted or dropped.
    pub page_target: Option<[f64; 2]>,
    /// True when `View::PageImages` was opened from a canvas drop rather than the URL form.
    pub page_from_drop: bool,
}

fn clear_page_images(state: &mut State) {
    state.page_url.clear();
    state.page_images.clear();
    state.page_selected.clear();
    state.page_target = None;
    state.page_from_drop = false;
}

/// Open the Import media picker dialog.
pub fn open(core: &mut Core) {
    core.sync.import_media.view = View::Choose;
    core.sync.import_media.error.clear();
    core.sync.import_media.direct_url = false;
    core.sync.import_media.fetching = None;
    clear_page_images(&mut core.sync.import_media);
    core.dialog = Some(Panel::ImportMedia);
}

/// Open the Add a reference from the web dialog directly.
pub fn open_url(core: &mut Core) {
    core.sync.import_media.view = View::Url;
    core.sync.import_media.error.clear();
    core.sync.import_media.direct_url = true;
    core.sync.import_media.fetching = None;
    clear_page_images(&mut core.sync.import_media);
    core.dialog = Some(Panel::ImportMedia);
}

/// Open `Panel::ImportMedia` in batch-select mode for images discovered on an HTML page.
pub(crate) fn open_page_images(
    core: &mut Core,
    page_url: &str,
    images: Vec<String>,
    target: Option<[f64; 2]>,
    from_drop: bool,
) -> Vec<Effect> {
    if !core.caps.allows(crate::action::Action::AddMediaUrl)
        && !core.caps.allows(crate::action::Action::ImportMedia)
    {
        return Vec::new();
    }
    let state = &mut core.sync.import_media;
    state.error.clear();
    state.fetching = None;
    state.page_url = page_url.to_owned();
    state.page_selected = vec![true; images.len()];
    state.page_images = images;
    state.page_target = target;
    state.page_from_drop = from_drop;
    state.view = View::PageImages;
    core.dialog = Some(Panel::ImportMedia);
    vec![Effect::View]
}

fn option_card(
    id: &str,
    icon: &str,
    title: &str,
    subtitle: &str,
    selected: bool,
) -> Node {
    Node::with(
        id,
        Widget::Card { title: title.into(), subtitle: subtitle.into(), selected },
        vec![Node::with(
            format!("{id}:decor"),
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                Node::leaf(
                    format!("{id}:icon"),
                    Widget::Badge {
                        label: String::new(),
                        tone: if selected { BadgeTone::Gold } else { BadgeTone::Neutral },
                        icon: Some(icon.into()),
                        dot: false,
                    },
                ),
                Node::leaf(
                    format!("{id}:chevron"),
                    Widget::Badge {
                        label: String::new(),
                        tone: BadgeTone::Neutral,
                        icon: Some("chevron-right.svg".into()),
                        dot: false,
                    },
                ),
            ],
        )],
    )
}

fn build_choose(state: &State) -> Node {
    let selected = state.selected_option.as_deref();
    let children = vec![
        Node::leaf(
            "import-media:subtitle",
            Widget::Text { text: tr("Add images, GIFs, videos, or web links.").into_owned(), tone: Tone::Muted },
        ),
        option_card(
            "import-media:files",
            "import-media.svg",
            &tr("Files"),
            &tr("Images, GIFs, and videos from your device"),
            selected == Some("files"),
        ),
        option_card(
            "import-media:url",
            "external-link.svg",
            &tr("URL"),
            &tr("A media link, YouTube, or Vimeo"),
            selected == Some("url"),
        ),
        Node::with(
            "import-media:formats",
            Widget::Stack { gap: theme::SPACE_3 },
            vec![
                Node::leaf(
                    "import-media:formats:title",
                    Widget::Text { text: tr("Supported local formats").into_owned(), tone: Tone::Muted },
                ),
                Node::leaf(
                    "import-media:formats:body",
                    Widget::Text {
                        text: tr("PNG, JPEG, WebP, GIF, AVIF, BMP, TIFF, QOI, MP4, WebM. \
                            You can also drag files directly onto the board.")
                        .into_owned(),
                        tone: Tone::Muted,
                    },
                ),
            ],
        ),
    ];
    Node::with("import-media", Widget::Dialog { title: tr("Import media").into_owned() }, children)
}

fn build_url(state: &State) -> Node {
    let fetching = state.fetching.is_some();
    let url_band = Node::with(
        "import-media:url-band",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![Node::leaf(
            "import-media:url-input",
            Widget::Field {
                label: tr("Media URL").into_owned(),
                value: state.url.clone(),
                placeholder: "https://…".into(),
                max_len: 2048,
                error: state.error.clone(),
                disabled: fetching,
            },
        )],
    );
    let kind_band = Node::with(
        "import-media:kind-band",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "import-media:url-kind",
                Widget::Segmented {
                    label: tr("Direct URL type").into_owned(),
                    options: vec![
                        Choice { value: "video".into(), label: tr("Video").into_owned(), icon: None },
                        Choice { value: "gif".into(), label: "GIF".into(), icon: None },
                        Choice { value: "image".into(), label: tr("Image").into_owned(), icon: None },
                    ],
                    value: state.kind.as_str().into(),
                    show_label: true,
                },
            ),
            Node::leaf(
                "import-media:url-note",
                Widget::Text {
                    text: tr("Playback depends on the source site's embedding policy \
                        and the codecs supported by your device.")
                    .into_owned(),
                    tone: Tone::Muted,
                },
            ),
        ],
    );
    let cancel_btn = Node::leaf(
        "import-media:cancel",
        Widget::ActionButton {
            label: tr("Cancel").into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: false,
        },
    );
    let submit_btn = Node::leaf(
        "import-media:submit",
        Widget::ActionButton {
            label: if fetching { tr("Fetching…") } else { tr("Add to board") }.into_owned(),
            icon: fetching.then(|| "spinner.svg".into()),
            shortcut: None,
            kind: ButtonKind::Gold,
            disabled: fetching || state.url.trim().is_empty(),
        },
    );
    let foot_children = if fetching {
        vec![
            Node::leaf(
                "import-media:loading",
                Widget::Badge {
                    label: tr("Fetching media…").into_owned(),
                    tone: BadgeTone::Gold,
                    icon: Some("spinner.svg".into()),
                    dot: false,
                },
            ),
            Node::with(
                "import-media:foot:actions",
                Widget::Row { gap: theme::SPACE_8 },
                vec![cancel_btn, submit_btn],
            ),
        ]
    } else {
        vec![cancel_btn, submit_btn]
    };
    let footer = Node::with(
        "import-media:foot",
        Widget::Row { gap: theme::SPACE_8 },
        foot_children,
    );
    let children = vec![
        Node::leaf(
            "import-media:subtitle",
            Widget::Text {
                text: tr("Paste a direct media URL, a YouTube video, or a Vimeo link.").into_owned(),
                tone: Tone::Muted,
            },
        ),
        url_band,
        kind_band,
        Node::leaf("import-media:foot-divider", Widget::Divider),
        footer,
    ];
    Node::with("import-media", Widget::Dialog { title: tr("Add a reference from the web").into_owned() }, children)
}

fn build_page_images(state: &State) -> Node {
    let total = state.page_images.len();
    let selected_count = state
        .page_images
        .iter()
        .enumerate()
        .filter(|(i, _)| state.page_selected.get(*i).copied().unwrap_or(false))
        .count();
    let host = media::url_host(&state.page_url).unwrap_or_else(|| state.page_url.as_str());
    let total_s = total.to_string();
    let count_s = selected_count.to_string();
    let subtitle = trf(
        "{count} images found on {host}",
        &[("count", &total_s), ("host", host)],
    );
    let controls = Node::with(
        "import-media:page-controls",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "import-media:select-all",
                Widget::ActionButton {
                    label: tr("Select all").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: selected_count == total,
                },
            ),
            Node::leaf(
                "import-media:select-none",
                Widget::ActionButton {
                    label: tr("Deselect all").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: selected_count == 0,
                },
            ),
        ],
    );
    let item_nodes: Vec<Node> = state
        .page_images
        .iter()
        .enumerate()
        .map(|(i, url)| {
            let selected = state.page_selected.get(i).copied().unwrap_or(false);
            let label = match media::url_host(url) {
                Some(img_host) if img_host != host => format!("{} ({img_host})", url_label(url)),
                _ => url_label(url),
            };
            Node::leaf(
                format!("import-media:page-item:{i}"),
                Widget::Toggle { label, value: selected, disabled: false },
            )
        })
        .collect();
    let list = Node::with(
        "import-media:page-list",
        Widget::Stack { gap: theme::SPACE_4 },
        item_nodes,
    );
    let footer = Node::with(
        "import-media:foot",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "import-media:cancel",
                Widget::ActionButton {
                    label: tr("Cancel").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            ),
            Node::leaf(
                "import-media:import-selected",
                Widget::ActionButton {
                    label: trf("Import ({count})", &[("count", &count_s)]),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: selected_count == 0,
                },
            ),
        ],
    );
    let children = vec![
        Node::leaf(
            "import-media:page-summary",
            Widget::Text { text: subtitle, tone: Tone::Muted },
        ),
        controls,
        list,
        Node::leaf("import-media:foot-divider", Widget::Divider),
        footer,
    ];
    Node::with("import-media", Widget::Dialog { title: tr("Import images from page").into_owned() }, children)
}

/// Build the Import media or Add media URL dialog tree when open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::ImportMedia)
        || (!core.caps.allows(crate::action::Action::ImportMedia)
            && !core.caps.allows(crate::action::Action::AddMediaUrl))
    {
        return None;
    }
    let state = &core.sync.import_media;
    Some(match state.view {
        View::Choose => build_choose(state),
        View::Url => build_url(state),
        View::PageImages => build_page_images(state),
    })
}

fn url_label(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(trimmed)
        .chars()
        .take(120)
        .collect()
}

fn submit_url(core: &mut Core) -> Vec<Effect> {
    let raw = core.sync.import_media.url.trim().to_owned();
    let url = match crate::media::validate_http_url(&raw) {
        Ok(valid) => valid,
        Err(msg) => {
            core.sync.import_media.error = msg;
            return vec![Effect::View];
        }
    };
    if crate::sync::read_only(core) {
        core.sync.import_media.error = tr("You have view access to this board.").into_owned();
        return vec![Effect::View];
    }
    if core.board.is_none() {
        core.sync.import_media.error = tr("Open a board before adding media.").into_owned();
        return vec![Effect::View];
    }
    let kind = match core.sync.import_media.kind {
        MediaKind::Video => Kind::Video,
        MediaKind::Gif => Kind::Gif,
        MediaKind::Image => Kind::Image,
    };
    if !crate::media::is_video_provider(&url) {
        if core.sync.import_media.fetching.is_some() {
            return Vec::new();
        }
        let req = if crate::drop::names_media_file(&url) {
            crate::media::request_url(core, &url, kind)
        } else {
            crate::media::request_page_url(core, &url, kind)
        };
        return match req {
            Ok(effects) => {
                let purpose = effects.iter().find_map(|e| match e {
                    Effect::Fetch { purpose, .. } => Some(purpose.clone()),
                    _ => None,
                });
                core.sync.import_media.error.clear();
                core.sync.import_media.fetching = purpose;
                effects
            }
            Err(msg) => {
                core.sync.import_media.error = msg;
                vec![Effect::View]
            }
        };
    }
    let url = match crate::media::provider_embed_url(&url) {
        Ok(Some(embed)) => embed,
        Ok(None) => url,
        Err(message) => {
            core.sync.import_media.error = message;
            return vec![Effect::View];
        }
    };
    let width = 480.0;
    let height = 270.0;
    let center = core.camera.to_world(core.viewport_center());
    let board = core.board.as_mut().unwrap();
    let mut node = crate::library::item(
        &board.new_id(), Kind::Embed, center[0] - width / 2.0, center[1] - height / 2.0,
    );
    node.width = width;
    node.height = height;
    node.name = url_label(&url);
    node.url = Some(url);
    node.z = board.items().iter().map(|item| item.z).fold(0.0f64, f64::max) + 1.0;
    match board.commit(Command::Put { items: vec![node] }) {
        Ok(change) => {
            core.library.dirty = true;
            core.selection = change.changed.clone();
            core.sync.import_media.url.clear();
            core.sync.import_media.error.clear();
            core.sync.import_media.view = View::Choose;
            core.dialog = None;
            vec![
                Effect::Items { changed: change.changed, deleted: change.deleted },
                Effect::Selection,
                Effect::View,
            ]
        }
        Err(error) => {
            core.sync.import_media.error = error.to_string();
            vec![Effect::Error(error.to_string()), Effect::View]
        }
    }
}

fn cancel_pending_fetch(core: &mut Core) {
    if let Some(purpose) = core.sync.import_media.fetching.take() {
        core.media.pending_fetches.remove(&purpose);
        if core.media.pending_fetches.is_empty() && crate::media::is_fetching_busy(core) {
            core.media.busy = None;
        }
    }
}

/// Handle interactions for the Import media and Add media URL dialogs.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if core.dialog != Some(Panel::ImportMedia) {
        return Vec::new();
    }
    match (id, value) {
        ("import-media", Value::Click) => {
            cancel_pending_fetch(core);
            core.dialog = None;
            core.sync.import_media.error.clear();
            clear_page_images(&mut core.sync.import_media);
            vec![Effect::View]
        }
        ("import-media:files", Value::Click) => {
            if !core.caps.allows(crate::action::Action::ImportMedia) {
                return Vec::new();
            }
            core.sync.import_media.selected_option = Some("files".into());
            core.dialog = None;
            vec![
                Effect::PickFile {
                    purpose: "add-media".into(),
                    extensions: media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).into()).collect(),
                },
                Effect::View,
            ]
        }
        ("import-media:url", Value::Click) => {
            if !core.caps.allows(crate::action::Action::AddMediaUrl) {
                return Vec::new();
            }
            core.sync.import_media.selected_option = Some("url".into());
            core.sync.import_media.view = View::Url;
            core.sync.import_media.error.clear();
            vec![Effect::View]
        }
        ("import-media:url-input", Value::Text(url)) => {
            if core.sync.import_media.fetching.is_none() {
                core.sync.import_media.url = url.chars().take(2048).collect();
                core.sync.import_media.error.clear();
            }
            vec![Effect::View]
        }
        ("import-media:url-kind", Value::Text(raw)) => {
            if core.sync.import_media.fetching.is_none()
                && let Some(kind) = MediaKind::parse(&raw)
            {
                core.sync.import_media.kind = kind;
            }
            vec![Effect::View]
        }
        ("import-media:select-all", Value::Click) => {
            core.sync.import_media.page_selected.fill(true);
            vec![Effect::View]
        }
        ("import-media:select-none", Value::Click) => {
            core.sync.import_media.page_selected.fill(false);
            vec![Effect::View]
        }
        ("import-media:import-selected", Value::Click) => {
            if !core.caps.allows(crate::action::Action::AddMediaUrl)
                && !core.caps.allows(crate::action::Action::ImportMedia)
            {
                return Vec::new();
            }
            let state = &mut core.sync.import_media;
            let chosen: Vec<String> = state
                .page_images
                .iter()
                .enumerate()
                .filter_map(|(i, url)| state.page_selected.get(i).copied().unwrap_or(false).then(|| url.clone()))
                .collect();
            if chosen.is_empty() {
                return Vec::new();
            }
            let target = state.page_target;
            clear_page_images(state);
            state.url.clear();
            state.error.clear();
            state.view = View::Choose;
            core.dialog = None;
            let mut fx = media::request_page_batch(core, chosen, target);
            if !fx.contains(&Effect::View) {
                fx.push(Effect::View);
            }
            fx
        }
        ("import-media:cancel", Value::Click) => {
            cancel_pending_fetch(core);
            core.sync.import_media.error.clear();
            if core.sync.import_media.view == View::PageImages {
                let from_drop = core.sync.import_media.page_from_drop;
                clear_page_images(&mut core.sync.import_media);
                if from_drop {
                    core.dialog = None;
                } else {
                    core.sync.import_media.view = View::Url;
                }
            } else if core.sync.import_media.direct_url {
                core.dialog = None;
            } else {
                core.sync.import_media.view = View::Choose;
            }
            vec![Effect::View]
        }
        ("import-media:submit", Value::Click) => {
            if !core.caps.allows(crate::action::Action::AddMediaUrl) {
                return Vec::new();
            }
            submit_url(core)
        }
        (other, val) if other.starts_with("import-media:page-item:") => {
            let Ok(idx) = other["import-media:page-item:".len()..].parse::<usize>() else {
                return Vec::new();
            };
            let Some(slot) = core.sync.import_media.page_selected.get_mut(idx) else {
                return Vec::new();
            };
            match val {
                Value::Bool(v) => *slot = v,
                Value::Click => *slot = !*slot,
                _ => return Vec::new(),
            }
            vec![Effect::View]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::Store;
    use std::cell::RefCell;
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

    #[test]
    fn choose_and_url_flow_match_demo_and_add_item() {
        let mut core = Core::new(Box::new(Mem::default()), 1);
        core.board = Some(Board::from_items("9682 Art direction", vec![], 1).unwrap());
        open(&mut core);

        let choose = build(&core).unwrap();
        assert!(matches!(&choose.widget, Widget::Dialog { title } if title == "Import media"));
        assert!(matches!(
            &choose.find("import-media:files").unwrap().widget,
            Widget::Card { title, subtitle, .. }
                if title == "Files" && subtitle == "Images, GIFs, and videos from your device"
        ));
        assert!(matches!(
            &choose.find("import-media:url").unwrap().widget,
            Widget::Card { title, subtitle, .. }
                if title == "URL" && subtitle == "A media link, YouTube, or Vimeo"
        ));

        let pick = handle(&mut core, "import-media:files", Value::Click);
        assert!(pick.iter().any(|e| matches!(e, Effect::PickFile { purpose, .. } if purpose == "add-media")));
        assert!(core.dialog.is_none());

        open(&mut core);
        handle(&mut core, "import-media:url", Value::Click);
        let url_tree = build(&core).unwrap();
        assert!(matches!(&url_tree.widget, Widget::Dialog { title } if title == "Add a reference from the web"));

        handle(
            &mut core,
            "import-media:url-input",
            Value::Text("https://vimeo.com/948271630".into()),
        );
        handle(&mut core, "import-media:url-kind", Value::Text("video".into()));
        let effects = handle(&mut core, "import-media:submit", Value::Click);
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)));
        assert!(core.dialog.is_none());
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Embed);
        assert_eq!(items[0].url.as_deref(), Some("https://player.vimeo.com/video/948271630"));

        // Direct media URL keeps the picker open with a loading indicator until fetch finishes or fails.
        open_url(&mut core);
        handle(&mut core, "import-media:url-input", Value::Text("https://example.com/ref.png".into()));
        let req = handle(&mut core, "import-media:submit", Value::Click);
        let purpose = req
            .iter()
            .find_map(|e| match e {
                Effect::Fetch { purpose, .. } => Some(purpose.clone()),
                _ => None,
            })
            .expect("expected Effect::Fetch");
        assert_eq!(core.dialog, Some(Panel::ImportMedia));
        let loading_tree = build(&core).unwrap();
        assert!(loading_tree.find("import-media:loading").is_some());
        assert!(matches!(
            &loading_tree.find("import-media:submit").unwrap().widget,
            Widget::ActionButton { label, disabled: true, .. } if label == "Fetching…"
        ));

        let _ = crate::media::fail_fetch(&mut core, &purpose, "File not found (404).");
        assert_eq!(core.dialog, Some(Panel::ImportMedia));
        let err_tree = build(&core).unwrap();
        assert!(err_tree.find("import-media:loading").is_none());
        assert!(matches!(
            &err_tree.find("import-media:url-input").unwrap().widget,
            Widget::Field { value, error, disabled: false, .. }
                if value == "https://example.com/ref.png" && error == "File not found (404)."
        ));
    }

    #[test]
    fn page_url_discovery_uses_pureref_prefix_and_batch_select_ui() {
        let mut core = Core::new(Box::new(Mem::default()), 1);
        core.board = Some(Board::from_items("Page scrape", vec![], 1).unwrap());
        open_url(&mut core);
        handle(&mut core, "import-media:url-input", Value::Text("https://example.com/gallery".into()));
        let req = handle(&mut core, "import-media:submit", Value::Click);
        let page_purpose = req
            .iter()
            .find_map(|e| match e {
                Effect::Fetch { url, purpose } if url == "https://example.com/gallery" => Some(purpose.clone()),
                _ => None,
            })
            .expect("expected page Effect::Fetch");
        assert!(media::is_public_fetch(&page_purpose), "page scrape must enforce fetch_public_url: {page_purpose}");

        let html = br#"<html><head>
            <meta property="og:image" content="https://cdn.example.com/cover.png">
        </head><body>
            <a href="/art/one.jpg">One</a>
            <img src="https://cdn.example.com/two.webp">
        </body></html>"#;
        let _ = crate::media::finish_fetch(&mut core, &page_purpose, "gallery", html.to_vec());
        assert_eq!(core.dialog, Some(Panel::ImportMedia));
        assert_eq!(core.sync.import_media.view, View::PageImages);

        let tree = build(&core).unwrap();
        assert!(tree.find("import-media:page-item:0").is_some());
        assert!(tree.find("import-media:page-item:1").is_some());
        assert!(tree.find("import-media:page-item:2").is_some());

        // Deselect all disables Import, then re-select 2 items and import them.
        handle(&mut core, "import-media:select-none", Value::Click);
        let none_tree = build(&core).unwrap();
        assert!(matches!(
            &none_tree.find("import-media:import-selected").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        handle(&mut core, "import-media:page-item:0", Value::Bool(true));
        handle(&mut core, "import-media:page-item:2", Value::Bool(true));
        let batch_fx = handle(&mut core, "import-media:import-selected", Value::Click);
        assert!(core.dialog.is_none());

        let fetches: Vec<(String, String)> = batch_fx
            .into_iter()
            .filter_map(|e| match e {
                Effect::Fetch { url, purpose } => Some((url, purpose)),
                _ => None,
            })
            .collect();
        assert_eq!(fetches.len(), 2);
        assert_eq!(fetches[0].0, "https://cdn.example.com/cover.png");
        assert_eq!(fetches[1].0, "https://cdn.example.com/two.webp");
        assert!(fetches.iter().all(|(_, p)| media::is_public_fetch(p)));

        let img = image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 255, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png_bytes = png.into_inner();
        let _ = crate::media::finish_fetch(&mut core, &fetches[0].1, "cover.png", png_bytes.clone());
        let _ = crate::media::finish_fetch(&mut core, &fetches[1].1, "two.webp", png_bytes);
        assert_eq!(core.board().unwrap().items().len(), 2);
    }
}
