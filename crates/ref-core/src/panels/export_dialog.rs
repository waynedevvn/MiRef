//! The Export images (`#110`) and Export scene (`#111`) dialogs. Choices live in colon-prefixed drafts so they
//! survive the folder picker round trip and stay for the next export in this session.
use crate::export::{self, FileFormat, ImagesOptions, MAX_SCENE_SIDE, SceneOptions};
use crate::i18n::{tr, trf};
use crate::theme;
use crate::ui::{ButtonKind, Choice, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

/// Which export dialog is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Export each selected (or every) image as a file.
    Images,
    /// Export the whole scene as one image.
    Scene,
}

impl Kind {
    fn panel(self) -> Panel {
        match self {
            Kind::Images => Panel::ExportImages,
            Kind::Scene => Panel::ExportScene,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Kind::Images => "exportImages",
            Kind::Scene => "exportScene",
        }
    }
}

/// `Effect::PickFolder` purpose of the Export images dialog.
pub const IMAGES_FOLDER_PURPOSE: &str = "export-images-dialog";

const FORMAT_KEY: &str = ":exportImages:format";
const CROPPING_KEY: &str = ":exportImages:cropping";
const TEMPLATE_KEY: &str = ":exportImages:template";
const WIDTH_KEY: &str = ":exportScene:width";
const HEIGHT_KEY: &str = ":exportScene:height";
const BACKGROUND_KEY: &str = ":exportScene:background";
const BORDER_KEY: &str = ":exportScene:border";
const CHILDREN_KEY: &str = ":exportScene:children";
/// Largest Export scene border in pixels.
const MAX_BORDER: u32 = 2000;

fn draft<'a>(core: &'a Core, key: &str) -> Option<&'a str> {
    core.setting_drafts.get(key).map(String::as_str)
}

fn flag(core: &Core, key: &str, default: bool) -> bool {
    draft(core, key).map_or(default, |v| v == "1")
}

/// A whole number typed into `key`, if it is valid and inside `min..=max`.
fn number(core: &Core, key: &str, min: u32, max: u32) -> Option<Option<u32>> {
    draft(core, key).map(|raw| raw.trim().parse::<u32>().ok().filter(|n| (min..=max).contains(n)))
}

/// The Export images choices.
pub fn images_options(core: &Core) -> ImagesOptions {
    let defaults = ImagesOptions::default();
    ImagesOptions {
        format: draft(core, FORMAT_KEY).and_then(FileFormat::from_id).unwrap_or(defaults.format),
        include_cropping: flag(core, CROPPING_KEY, defaults.include_cropping),
        template: draft(core, TEMPLATE_KEY).map(str::trim).filter(|t| !t.is_empty()).map_or(defaults.template, str::to_owned),
    }
}

/// The Export scene choices (invalid numbers fall back to the defaults).
pub fn scene_options(core: &Core) -> SceneOptions {
    let defaults = SceneOptions::default();
    SceneOptions {
        width: number(core, WIDTH_KEY, 1, MAX_SCENE_SIDE).flatten().unwrap_or(defaults.width),
        height: number(core, HEIGHT_KEY, 1, MAX_SCENE_SIDE).flatten().unwrap_or(defaults.height),
        background: flag(core, BACKGROUND_KEY, defaults.background),
        border: number(core, BORDER_KEY, 0, MAX_BORDER).flatten().unwrap_or(defaults.border),
        include_children: flag(core, CHILDREN_KEY, defaults.include_children),
    }
}

fn scene_errors(core: &Core) -> [(&'static str, String); 3] {
    let error = |key, min, max| match number(core, key, min, max) {
        Some(None) => trf("Enter a number from {min} to {max}.", &[("min", &min.to_string()), ("max", &max.to_string())]),
        _ => String::new(),
    };
    [
        (WIDTH_KEY, error(WIDTH_KEY, 1, MAX_SCENE_SIDE)),
        (HEIGHT_KEY, error(HEIGHT_KEY, 1, MAX_SCENE_SIDE)),
        (BORDER_KEY, error(BORDER_KEY, 0, MAX_BORDER)),
    ]
}

fn field(id: String, label: String, value: String, placeholder: &str, max_len: usize, error: String) -> Node {
    Node::leaf(id, Widget::Field { label, value, placeholder: placeholder.into(), max_len, error, disabled: false })
}

fn toggle(id: String, label: String, value: bool) -> Node {
    Node::leaf(id, Widget::Toggle { label, value, disabled: false })
}

fn button(id: String, label: String, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label, icon: None, shortcut: None, kind, disabled })
}

fn muted(id: String, text: String) -> Node {
    Node::leaf(id, Widget::Text { text, tone: Tone::Muted })
}

/// Build the export dialog tree while it is open.
pub fn build(core: &Core, kind: Kind) -> Option<Node> {
    if core.dialog != Some(kind.panel()) {
        return None;
    }
    let board = core.board.as_ref()?;
    let id = kind.id();
    let (title, mut children, ready) = match kind {
        Kind::Images => {
            let opts = images_options(core);
            let targets = export::image_targets(board, &core.selection);
            let names = export::export_names(core, &targets, &opts);
            let mut preview = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            if names.len() > 3 {
                preview.push_str(", …");
            }
            let count = if targets.len() == 1 {
                tr("1 image").into_owned()
            } else {
                trf("{count} images", &[("count", &targets.len().to_string())])
            };
            let formats = FileFormat::ALL
                .into_iter()
                .map(|f| Choice {
                    value: f.id().into(),
                    label: match f {
                        FileFormat::Original => tr("Original file").into_owned(),
                        FileFormat::Png => "PNG".into(),
                        FileFormat::Jpg => "JPG".into(),
                        FileFormat::Bmp => "BMP".into(),
                    },
                    icon: None,
                })
                .collect();
            let children = vec![
                muted(format!("{id}:count"), count),
                Node::leaf(
                    format!("{id}:format"),
                    Widget::Select { label: tr("Format").into_owned(), options: formats, value: opts.format.id().into() },
                ),
                toggle(format!("{id}:cropping"), tr("Include cropping and edits").into_owned(), opts.include_cropping),
                field(format!("{id}:template"), tr("File names").into_owned(), opts.template.clone(), export::DEFAULT_NAME_TEMPLATE, 200, String::new()),
                muted(format!("{id}:tokens"), tr("%0 board title · %1 original name · %2 number · %3 size").into_owned()),
                muted(format!("{id}:preview"), preview),
            ];
            (tr("Export images").into_owned(), children, !targets.is_empty())
        }
        Kind::Scene => {
            let opts = scene_options(core);
            let errors = scene_errors(core);
            let error = |key: &str| errors.iter().find(|(k, _)| *k == key).map(|(_, e)| e.clone()).unwrap_or_default();
            let shown = |key: &str, value: u32| draft(core, key).map_or_else(|| value.to_string(), str::to_owned);
            let scope = if core.selection.is_empty() { tr("Exports the whole board.") } else { tr("Exports the selection.") };
            let children = vec![
                muted(format!("{id}:scope"), scope.into_owned()),
                Node::with(
                    format!("{id}:size"),
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        field(format!("{id}:width"), tr("Width (px)").into_owned(), shown(WIDTH_KEY, opts.width), "1920", 5, error(WIDTH_KEY)),
                        field(format!("{id}:height"), tr("Height (px)").into_owned(), shown(HEIGHT_KEY, opts.height), "1080", 5, error(HEIGHT_KEY)),
                    ],
                ),
                field(format!("{id}:border"), tr("Border (px)").into_owned(), shown(BORDER_KEY, opts.border), "0", 4, error(BORDER_KEY)),
                toggle(format!("{id}:background"), tr("Background").into_owned(), opts.background),
                toggle(format!("{id}:children"), tr("Include children").into_owned(), opts.include_children),
            ];
            let ready = errors.iter().all(|(_, e)| e.is_empty()) && !export::scene_items(board, &core.selection, opts.include_children).is_empty();
            (tr("Export scene").into_owned(), children, ready)
        }
    };
    children.push(Node::with(
        format!("{id}:footer"),
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            button(format!("{id}:cancel"), tr("Cancel").into_owned(), ButtonKind::Surface, false),
            button(format!("{id}:export"), tr("Export").into_owned(), ButtonKind::Gold, !ready),
        ],
    ));
    Some(Node::with(id, Widget::Dialog { title }, children))
}

/// Handle a change made inside the export dialog.
pub fn handle(core: &mut Core, kind: Kind, id: &str, value: Value) -> Vec<Effect> {
    let prefix = kind.id();
    let Some(part) = (if id == prefix { Some("cancel") } else { id.strip_prefix(prefix).and_then(|rest| rest.strip_prefix(':')) }) else {
        return Vec::new();
    };
    let key = match (kind, part) {
        (Kind::Images, "format") => Some(FORMAT_KEY),
        (Kind::Images, "cropping") => Some(CROPPING_KEY),
        (Kind::Images, "template") => Some(TEMPLATE_KEY),
        (Kind::Scene, "width") => Some(WIDTH_KEY),
        (Kind::Scene, "height") => Some(HEIGHT_KEY),
        (Kind::Scene, "border") => Some(BORDER_KEY),
        (Kind::Scene, "background") => Some(BACKGROUND_KEY),
        (Kind::Scene, "children") => Some(CHILDREN_KEY),
        _ => None,
    };
    if let Some(key) = key {
        let stored = match value {
            Value::Text(text) => text.chars().take(200).collect(),
            Value::Bool(on) => if on { "1" } else { "0" }.to_owned(),
            _ => return Vec::new(),
        };
        core.setting_drafts.insert(key.into(), stored);
        return vec![Effect::View];
    }
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    match part {
        "cancel" => {
            core.dialog = None;
            vec![Effect::View]
        }
        "export" => match kind {
            Kind::Images => {
                let opts = images_options(core);
                core.dialog = None;
                let mut effects = export::start_export_images(core, IMAGES_FOLDER_PURPOSE, &opts);
                effects.push(Effect::View);
                effects
            }
            Kind::Scene => {
                if scene_errors(core).iter().any(|(_, e)| !e.is_empty()) {
                    return vec![Effect::View];
                }
                let opts = scene_options(core);
                core.dialog = None;
                export::export_scene(core, &opts)
            }
        },
        _ => Vec::new(),
    }
}

#[cfg(all(test, feature = "cpu-export"))]
mod tests {
    use super::*;
    use crate::library::{self, tests::{setup, successful}};

    fn open(kind: Kind) -> Core {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Shots", ""));
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        successful(library::file(&mut core, "add-media", "a.png", png.into_inner()));
        core.selection.clear();
        core.dialog = Some(kind.panel());
        core
    }

    #[test]
    fn images_dialog_previews_names_and_asks_for_a_folder() {
        let mut core = open(Kind::Images);
        handle(&mut core, Kind::Images, "exportImages:template", Value::Text("%0-%2".into()));
        handle(&mut core, Kind::Images, "exportImages:format", Value::Text("jpg".into()));
        let tree = build(&core, Kind::Images).unwrap();
        assert!(matches!(&tree.find("exportImages:preview").unwrap().widget, Widget::Text { text, .. } if text == "Shots-01.jpg"));
        core.caps.folder_picker = true;
        let effects = handle(&mut core, Kind::Images, "exportImages:export", Value::Click);
        assert!(matches!(effects.first(), Some(Effect::PickFolder { purpose }) if purpose == IMAGES_FOLDER_PURPOSE), "{effects:?}");
        assert_eq!(core.dialog, None);
        let effects = library::on_folder_picked(&mut core, IMAGES_FOLDER_PURPOSE, "/out".into());
        assert!(
            effects.iter().any(|e| matches!(e, Effect::SaveFiles { folder, files } if folder == "/out" && files[0].0 == "Shots-01.jpg")),
            "{effects:?}"
        );
    }

    #[test]
    fn scene_dialog_validates_sizes_before_exporting() {
        let mut core = open(Kind::Scene);
        handle(&mut core, Kind::Scene, "exportScene:width", Value::Text("0".into()));
        let tree = build(&core, Kind::Scene).unwrap();
        assert!(matches!(&tree.find("exportScene:width").unwrap().widget, Widget::Field { error, .. } if !error.is_empty()));
        assert!(matches!(&tree.find("exportScene:export").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        assert_eq!(handle(&mut core, Kind::Scene, "exportScene:export", Value::Click), vec![Effect::View]);

        handle(&mut core, Kind::Scene, "exportScene:width", Value::Text("64".into()));
        handle(&mut core, Kind::Scene, "exportScene:height", Value::Text("32".into()));
        let effects = handle(&mut core, Kind::Scene, "exportScene:export", Value::Click);
        let Some(Effect::SaveFile { name, bytes }) = effects.first() else { panic!("{effects:?}") };
        assert_eq!(name, "Shots.png");
        assert_eq!(image::load_from_memory(bytes).unwrap().into_rgba8().dimensions(), (64, 32));
    }
}
