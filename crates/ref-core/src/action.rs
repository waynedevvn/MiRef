//! Action metadata and availability shared by every shell.
use crate::i18n::tr_key;
use crate::tool::{DrawMode, SelectMode, Tool};
use ref_editor::CropShape;

/// A command the shell can perform on the current board.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// Toggle focus mode.
    FocusMode,
    /// Toggle the assets-only overlay window.
    OverlayMode,
    /// Start or stop the slideshow.
    Slideshow,
    /// Advance and wrap to the next slide.
    NextSlide,
    /// Return and wrap to the previous slide.
    PreviousSlide,
    /// Toggle timed slideshow playback.
    SlideshowPlay,
    /// Toggle the whole canvas grayscale shader.
    CanvasGrayscale,
    /// Toggle horizontal mirroring of the whole canvas view (view-only).
    FlipView,
    /// Toggle camera navigation locking.
    LockCamera,
    /// Toggle grid snapping.
    SnapToGrid,
    /// Toggle the board navigator minimap.
    ToggleMinimap,
    /// Toggle nearest sampling on selected media.
    PixelArtSharp,
    /// Toggle the normal window always-on-top preference.
    AlwaysOnTop,
    /// Release shell image textures.
    ReleaseImageCache,
    /// Remove unreferenced media blobs from the current board folder.
    CleanUnusedMedia,
    /// Fit the selection, falling back to the board.
    FitSelection,

    /// Create a new library board.
    NewBoard,
    /// Open the board library.
    OpenLibrary,
    /// Import a PureRef or MiRef board.
    ImportFile,
    /// Open the Import media dialog.
    ImportMedia,
    /// Open the Add a reference from the web dialog.
    AddMediaUrl,
    /// Capture a region of the screen and add it to the board.
    CaptureRegion,
    /// Replace selected unlocked media with another local file.
    ReplaceMedia,
    /// Open the selected item's source URL in the system browser.
    OpenSourceUrl,
    /// Toggle play/pause on the selected GIF or video item.
    ToggleMediaPlay,
    /// Open the floating media player bar for the selected GIF or video item.
    OpenPlayer,
    /// Save the open board as a portable `.mir` file.
    SaveBoardFile,
    /// Export the selection or board as a PNG image.
    ExportPng,
    /// Export the selection or board as an SVG vector graphic.
    ExportSvg,
    /// Export the current board as PureRef.
    ExportPur,
    /// Export the selected items as a `.mir` bundle.
    ExportSelection,
    /// Export the board snapshot, SVG and original media as a folder archive.
    ExportBoardFolder,
    /// Export original local media files as a zip archive.
    ExportMedia,
    /// Save the single selected image or GIF with its crop, mask, flip and adjustments applied.
    SaveImageAs,
    /// Copy the single selected image or GIF to the system clipboard.
    CopyImage,
    /// Export every selected image (two or more) as its own PNG file into a folder.
    ExportEachImage,
    /// Save the single selected image or GIF's untouched source file.
    SaveOriginal,
    /// Populate an open board with Studio's sample items.
    SampleBoard,
    /// Check for application updates.
    CheckUpdates,
    /// Open version history.
    VersionHistory,
    /// Open the Share dialog.
    Share,
    /// Open the LAN sync dialog.
    LanSync,

    /// Open an empty Home tab in the current window (desktop tabs).
    NewTab,
    /// Close the active tab; closing the last tab closes its window (desktop tabs).
    CloseTab,
    /// Activate the next tab of the current window (desktop tabs).
    NextTab,
    /// Activate the previous tab of the current window (desktop tabs).
    PrevTab,
    /// Move the active tab into a new window of its own (desktop tear-off).
    MoveTabToNewWindow,

    /// Select a placement or navigation tool.
    Tool(Tool),
    /// Select a shape sub-tool (`Line`, `Arrow`, `Rectangle`, `RoundedRect`, `Ellipse`, `SpeechBubble`, `Star`, `Polygon`).
    ShapeTool(crate::tool::ShapeTool),
    /// Activate the Draw tool with the given mode.
    DrawMode(DrawMode),
    /// Activate the Select tool with the given marquee mode.
    SelectMode(SelectMode),
    /// Choose the shape of the next crop gesture.
    CropShape(CropShape),
    /// Restore the camera to one hundred percent.
    ActualSize,
    /// Fit all board items in the viewport.
    FitAll,
    /// Reset camera position and zoom to defaults.
    ResetCamera,
    /// Increase the camera zoom.
    ZoomIn,
    /// Decrease the camera zoom.
    ZoomOut,
    /// Copy selection to the system clipboard.
    Copy,
    /// Copy the selection to the clipboard as a PNG (no MiRef item payload).
    CopyAsImage,
    /// Copy and remove unlocked selection.
    Cut,
    /// Request the system clipboard contents.
    Paste,
    /// Group unlocked selected items.
    Group,
    /// Clear selected groups.
    Ungroup,
    /// Apply a selection layout.
    Arrange(crate::arrange::Layout),
    /// Move unlocked selection by integer world pixels.
    Nudge(i8, i8),
    /// Copy the selected item.
    Duplicate,
    /// Move the selection above other items.
    BringToFront,
    /// Move the selection one step forward.
    BringForward,
    /// Move the selection one step backward.
    SendBackward,
    /// Move the selection below other items.
    SendToBack,
    /// Remove the selected item.
    Delete,
    /// Toggle the selection's lock.
    ToggleLock,
    /// Toggle grayscale for selected media.
    ToggleGrayscale,
    /// Compute Auto Levels from the selected image's luminance histogram (one undo step).
    AutoLevels,
    /// Reset every Adjust Color field on the selected images (one undo step).
    ResetAdjust,
    /// Pick a white-point pixel for the selected image's Temperature and Tint (one undo step).
    AdjustEyedropper,
    /// Begin editing selected text.
    EditText,
    /// Dismiss open menus before clearing selection.
    ClosePopover,
    /// Open the Settings dialog.
    OpenSettings,
    /// Open the Keyboard shortcuts sheet.
    OpenShortcuts,
    /// Open the About MiRef dialog.
    OpenAbout,
    /// Deselect the current item.
    ClearSelection,
    /// Undo the last committed board change.
    Undo,
    /// Redo the last undone board change.
    Redo,
    /// Select every item on the board.
    SelectAll,
    /// Select duplicate images on the board (all but the first in each duplicate group).
    SelectDuplicates,
    /// Flip selected items horizontally.
    FlipHorizontal,
    /// Flip selected items vertically.
    FlipVertical,
    /// Rotate selected images 90 degrees counter-clockwise.
    RotateLeft,
    /// Rotate selected images 90 degrees clockwise.
    RotateRight,
    /// Reset rotation to zero on selected images.
    ResetRotation,
    /// Toggle crop mode for the selected image.
    Crop,
    /// Reset the selected image crop.
    ResetCrop,
    /// Reset rotation and mirroring on selected items.
    ResetTransform,
    /// Restore selected media to its raw pixel dimensions.
    RawSize,
    /// Scale selected images proportionally to match the first-selected image's width.
    MatchWidth,
    /// Scale selected images proportionally to match the first-selected image's height.
    MatchHeight,
    /// Scale selected images proportionally to match the first-selected image's area.
    MatchArea,
    /// Toggle proportional resizing for selected media.
    ToggleRatio,
    /// Open the properties inspector.
    OpenProperties,
    /// Toggle the layers and pages panel.
    ToggleLayers,
    /// Open comments and highlights.
    OpenComments,
    /// Open the board comments list.
    BoardComments,
}

impl Action {
    /// Stable serialized identifier used in user shortcut overrides and import/export JSON.
    pub fn id(self) -> &'static str {
        use crate::arrange::Layout;
        match self {
            Self::ToggleMinimap => "toggle-minimap",
            Self::FocusMode => "focus-mode",
            Self::OverlayMode => "overlay-mode",
            Self::Slideshow => "slideshow",
            Self::NextSlide => "next-slide",
            Self::PreviousSlide => "previous-slide",
            Self::SlideshowPlay => "slideshow-play",
            Self::CanvasGrayscale => "canvas-grayscale",
            Self::FlipView => "flip-view",
            Self::LockCamera => "lock-camera",
            Self::SnapToGrid => "snap-to-grid",
            Self::PixelArtSharp => "pixel-art-sharp",
            Self::AlwaysOnTop => "always-on-top",
            Self::ReleaseImageCache => "release-image-cache",
            Self::CleanUnusedMedia => "clean-unused-media",
            Self::FitSelection => "fit-selection",
            Self::NewBoard => "new-board",
            Self::OpenLibrary => "open-library",
            Self::ImportFile => "import-file",
            Self::ImportMedia => "import-media",
            Self::AddMediaUrl => "add-media-url",
            Self::CaptureRegion => "capture-region",
            Self::ReplaceMedia => "replace-media",
            Self::OpenSourceUrl => "open-source-url",
            Self::ToggleMediaPlay => "toggle-media-play",
            Self::OpenPlayer => "open-player",
            Self::SaveBoardFile => "save-board-file",
            Self::ExportPng => "export-png",
            Self::ExportSvg => "export-svg",
            Self::ExportPur => "export-pur",
            Self::ExportSelection => "export-selection",
            Self::ExportBoardFolder => "export-board-folder",
            Self::ExportMedia => "export-media",
            Self::SaveImageAs => "save-image-as",
            Self::CopyImage => "copy-image",
            Self::ExportEachImage => "export-each-image",
            Self::SaveOriginal => "save-original",
            Self::SampleBoard => "sample-board",
            Self::CheckUpdates => "check-updates",
            Self::VersionHistory => "version-history",
            Self::Share => "share",
            Self::LanSync => "lan-sync",
            Self::NewTab => "new-tab",
            Self::CloseTab => "close-tab",
            Self::NextTab => "next-tab",
            Self::PrevTab => "prev-tab",
            Self::MoveTabToNewWindow => "move-tab-to-new-window",
            Self::Tool(Tool::Select) => "tool.select",
            Self::Tool(Tool::Hand) => "tool.hand",
            Self::Tool(Tool::Rectangle) => "tool.rectangle",
            Self::Tool(Tool::Ellipse) => "tool.ellipse",
            Self::Tool(Tool::Note) => "tool.note",
            Self::Tool(Tool::Text) => "tool.text",
            Self::Tool(Tool::Frame) => "tool.frame",
            Self::Tool(Tool::Page) => "tool.page",
            Self::Tool(Tool::Swatch) => "tool.swatch",
            Self::Tool(Tool::Chip) => "tool.chip",
            Self::Tool(Tool::Table) => "tool.table",
            Self::Tool(Tool::Draw) => "tool.draw",
            Self::Tool(Tool::Connector) => "tool.connector",
            Self::Tool(Tool::Sticker) => "tool.sticker",
            Self::Tool(Tool::Eyedropper) => "tool.eyedropper",
            Self::ShapeTool(crate::tool::ShapeTool::Line) => "shape-tool.line",
            Self::ShapeTool(crate::tool::ShapeTool::Arrow) => "shape-tool.arrow",
            Self::ShapeTool(crate::tool::ShapeTool::Rectangle) => "shape-tool.rectangle",
            Self::ShapeTool(crate::tool::ShapeTool::RoundedRect) => "shape-tool.rounded-rect",
            Self::ShapeTool(crate::tool::ShapeTool::Ellipse) => "shape-tool.ellipse",
            Self::ShapeTool(crate::tool::ShapeTool::SpeechBubble) => "shape-tool.speech-bubble",
            Self::ShapeTool(crate::tool::ShapeTool::Star) => "shape-tool.star",
            Self::ShapeTool(crate::tool::ShapeTool::Polygon) => "shape-tool.polygon",
            Self::DrawMode(DrawMode::Pen) => "draw-mode.pen",
            Self::DrawMode(DrawMode::Sketch) => "draw-mode.sketch",
            Self::DrawMode(DrawMode::Highlighter) => "draw-mode.highlighter",
            Self::SelectMode(SelectMode::Rect) => "select-mode.rect",
            Self::SelectMode(SelectMode::Ellipse) => "select-mode.ellipse",
            Self::SelectMode(SelectMode::Lasso) => "select-mode.lasso",
            Self::SelectMode(SelectMode::SmartLasso) => "select-mode.smart-lasso",
            Self::CropShape(CropShape::Rect) => "crop-shape.rect",
            Self::CropShape(CropShape::Ellipse) => "crop-shape.ellipse",
            Self::CropShape(CropShape::Lasso) => "crop-shape.lasso",
            Self::ActualSize => "actual-size",
            Self::FitAll => "fit-all",
            Self::ResetCamera => "reset-camera",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
            Self::Copy => "copy",
            Self::CopyAsImage => "copy-as-image",
            Self::Cut => "cut",
            Self::Paste => "paste",
            Self::Group => "group",
            Self::Ungroup => "ungroup",
            Self::Arrange(Layout::Fit) => "arrange.fit",
            Self::Arrange(Layout::Justify) => "arrange.justify",
            Self::Arrange(Layout::Pack) => "arrange.pack",
            Self::Arrange(Layout::Grid) => "arrange.grid",
            Self::Arrange(Layout::Row) => "arrange.row",
            Self::Arrange(Layout::Column) => "arrange.column",
            Self::Arrange(Layout::Name) => "arrange.name",
            Self::Arrange(Layout::Path) => "arrange.path",
            Self::Arrange(Layout::Order) => "arrange.order",
            Self::Arrange(Layout::Addition) => "arrange.addition",
            Self::Arrange(Layout::Random) => "arrange.random",
            Self::Arrange(Layout::Color) => "arrange.color",
            Self::Arrange(Layout::Reverse) => "arrange.reverse",
            Self::Arrange(Layout::Inside) => "arrange.inside",
            Self::Arrange(Layout::Left) => "arrange.left",
            Self::Arrange(Layout::Right) => "arrange.right",
            Self::Arrange(Layout::Top) => "arrange.top",
            Self::Arrange(Layout::Bottom) => "arrange.bottom",
            Self::Arrange(Layout::CenterH) => "arrange.center-h",
            Self::Arrange(Layout::CenterV) => "arrange.center-v",
            Self::Arrange(Layout::Stack) => "arrange.stack",
            Self::Arrange(Layout::DistributeH) => "arrange.distribute-h",
            Self::Arrange(Layout::DistributeV) => "arrange.distribute-v",
            Self::Arrange(Layout::Size) => "arrange.size",
            Self::Arrange(Layout::Width) => "arrange.width",
            Self::Arrange(Layout::Height) => "arrange.height",
            Self::Arrange(Layout::Area) => "arrange.area",
            Self::Nudge(-1, 0) => "nudge.left",
            Self::Nudge(1, 0) => "nudge.right",
            Self::Nudge(0, -1) => "nudge.up",
            Self::Nudge(0, 1) => "nudge.down",
            Self::Nudge(-10, 0) => "nudge.left-10",
            Self::Nudge(10, 0) => "nudge.right-10",
            Self::Nudge(0, -10) => "nudge.up-10",
            Self::Nudge(0, 10) => "nudge.down-10",
            Self::Nudge(..) => "nudge",
            Self::Duplicate => "duplicate",
            Self::BringToFront => "bring-to-front",
            Self::BringForward => "bring-forward",
            Self::SendBackward => "send-backward",
            Self::SendToBack => "send-to-back",
            Self::Delete => "delete",
            Self::ToggleLock => "toggle-lock",
            Self::ToggleGrayscale => "toggle-grayscale",
            Self::AutoLevels => "auto-levels",
            Self::ResetAdjust => "reset-adjust",
            Self::AdjustEyedropper => "adjust-eyedropper",
            Self::EditText => "edit-text",
            Self::ClosePopover => "close-popover",
            Self::OpenSettings => "open-settings",
            Self::OpenShortcuts => "open-shortcuts",
            Self::OpenAbout => "open-about",
            Self::ClearSelection => "clear-selection",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::SelectAll => "select-all",
            Self::SelectDuplicates => "select-duplicates",
            Self::FlipHorizontal => "flip-horizontal",
            Self::FlipVertical => "flip-vertical",
            Self::RotateLeft => "rotate-left",
            Self::RotateRight => "rotate-right",
            Self::ResetRotation => "reset-rotation",
            Self::Crop => "crop",
            Self::ResetCrop => "reset-crop",
            Self::ResetTransform => "reset-transform",
            Self::RawSize => "raw-size",
            Self::MatchWidth => "match-width",
            Self::MatchHeight => "match-height",
            Self::MatchArea => "match-area",
            Self::ToggleRatio => "toggle-ratio",
            Self::OpenProperties => "open-properties",
            Self::ToggleLayers => "toggle-layers",
            Self::OpenComments => "open-comments",
            Self::BoardComments => "board-comments",
        }
    }
}

/// Look up an action by its stable serialized identifier.
pub fn from_id(id: &str) -> Option<Action> {
    if id == "slideshow-play" {
        return Some(Action::SlideshowPlay);
    }
    if id == "auto-levels" {
        return Some(Action::AutoLevels);
    }
    if id == "reset-adjust" {
        return Some(Action::ResetAdjust);
    }
    if id == "adjust-eyedropper" {
        return Some(Action::AdjustEyedropper);
    }
    if let Some(key) = id.strip_prefix("shape-tool.") {
        return crate::tool::ShapeTool::from_key(key).map(Action::ShapeTool);
    }
    match id {
        "draw-mode.pen" => Some(Action::DrawMode(DrawMode::Pen)),
        "draw-mode.sketch" => Some(Action::DrawMode(DrawMode::Sketch)),
        "draw-mode.highlighter" => Some(Action::DrawMode(DrawMode::Highlighter)),
        "select-mode.rect" => Some(Action::SelectMode(SelectMode::Rect)),
        "select-mode.ellipse" => Some(Action::SelectMode(SelectMode::Ellipse)),
        "select-mode.lasso" => Some(Action::SelectMode(SelectMode::Lasso)),
        "select-mode.smart-lasso" => Some(Action::SelectMode(SelectMode::SmartLasso)),
        "crop-shape.rect" => Some(Action::CropShape(CropShape::Rect)),
        "crop-shape.ellipse" => Some(Action::CropShape(CropShape::Ellipse)),
        "crop-shape.lasso" => Some(Action::CropShape(CropShape::Lasso)),
        _ => specs().into_iter().find(|spec| spec.action.id() == id).map(|spec| spec.action),
    }
}

/// Return the sentence-case UI label for `action`.
pub fn label(action: Action) -> &'static str {
    if action == Action::SlideshowPlay {
        return "Play / pause slideshow";
    }
    if let Action::ShapeTool(shape) = action {
        return shape.label();
    }
    specs().into_iter().find(|spec| spec.action == action).map_or("", |spec| spec.label)
}

/// The UI facts needed to decide action availability.
#[derive(Clone, Copy, Default)]
pub struct State {
    /// Whether an item is selected.
    pub has_selection: bool,
    /// Whether the selected item is locked.
    pub locked: bool,
    /// Whether a complete selected group has a locked member, when a group is selected.
    pub group_locked: Option<bool>,
    /// Whether the selection is an image, GIF, or video.
    pub is_media: bool,
    /// Whether the selected item supports text editing.
    pub is_text: bool,
    /// Whether any shell or selection menu is open.
    pub popover_open: bool,
    /// Whether a text editor is receiving input.
    pub editing_text: bool,
    /// Whether an undo step is available.
    pub can_undo: bool,
    /// Whether a redo step is available.
    pub can_redo: bool,
    /// Whether the board contains at least one item.
    pub has_items: bool,
    /// Whether a canvas tool other than Select is active (Esc leaves it).
    pub tool_active: bool,
    /// Number of selected image/GIF items (Export each image needs two or more).
    pub image_count: usize,
}

/// The presentation and default shortcuts for an action.
pub struct Spec {
    /// The command described by this row.
    pub action: Action,
    /// Sentence case UI label.
    pub label: &'static str,
    /// Optional shell asset path.
    pub icon: Option<&'static str>,
    /// Shortcut strings in preferred display order.
    pub keys: &'static [&'static str],
}

/// Return tools first, then board actions in dispatch priority order.
pub fn specs() -> Vec<Spec> {
    let mut specs: Vec<_> = crate::tool::ALL.into_iter().map(|tool| Spec {
        action: Action::Tool(tool),
        label: tool.label(),
        icon: Some(tool.icon()),
        keys: tool.keys(),
    }).collect();
    specs.extend(crate::arrange::specs());
    for (action, label, keys) in [
        (Action::Copy, tr_key("Copy"), &["mod+c"][..]),
        (Action::Cut, tr_key("Cut"), &["mod+x"][..]),
        (Action::Paste, tr_key("Paste"), &["mod+v"][..]),
        (Action::Group, tr_key("Group"), &["mod+g"][..]),
        (Action::Ungroup, tr_key("Ungroup"), &["shift+mod+g"][..]),
        (Action::Nudge(-1, 0), tr_key("Nudge left"), &["arrowleft", "left"][..]),
        (Action::Nudge(1, 0), tr_key("Nudge right"), &["arrowright", "right"][..]),
        (Action::Nudge(0, -1), tr_key("Nudge up"), &["arrowup", "up"][..]),
        (Action::Nudge(0, 1), tr_key("Nudge down"), &["arrowdown", "down"][..]),
        (Action::Nudge(-10, 0), tr_key("Nudge left 10 px"), &["shift+arrowleft", "shift+left"][..]),
        (Action::Nudge(10, 0), tr_key("Nudge right 10 px"), &["shift+arrowright", "shift+right"][..]),
        (Action::Nudge(0, -10), tr_key("Nudge up 10 px"), &["shift+arrowup", "shift+up"][..]),
        (Action::Nudge(0, 10), tr_key("Nudge down 10 px"), &["shift+arrowdown", "shift+down"][..]),
    ] {
        specs.push(Spec { action, label, icon: None, keys });
    }
    specs.extend([
        Spec { action: Action::FocusMode, label: tr_key("Focus mode"), icon: Some("focus-mode.svg"), keys: &["tab"] },
        Spec { action: Action::OverlayMode, label: tr_key("Overlay mode (assets only)"),
            icon: Some("overlay-mode.svg"), keys: &["alt+o"] },
        Spec { action: Action::Slideshow, label: "Slideshow", icon: None, keys: &["alt+s"] },
        Spec { action: Action::CanvasGrayscale, label: "Canvas grayscale", icon: None, keys: &["alt+mod+g"] },
        Spec { action: Action::FlipView, label: tr_key("Flip view horizontally"), icon: Some("flip-horizontal.svg"), keys: &["alt+h"] },
        Spec { action: Action::LockCamera, label: "Lock canvas camera", icon: None, keys: &[] },
        Spec { action: Action::SnapToGrid, label: "Snap to grid", icon: None, keys: &[] },
        Spec { action: Action::ToggleMinimap, label: tr_key("Show minimap"), icon: None, keys: &["m"] },
        Spec { action: Action::PixelArtSharp, label: "Pixel-art sharp",
            icon: Some("pixel-sharp.svg"), keys: &["alt+t"] },
        Spec { action: Action::AlwaysOnTop, label: tr_key("Always on top"), icon: Some("pin.svg"), keys: &[] },
        Spec { action: Action::ReleaseImageCache, label: tr_key("Release image cache"), icon: None, keys: &[] },
        Spec { action: Action::CleanUnusedMedia, label: tr_key("Clean up unused media"), icon: None, keys: &[] },
        Spec { action: Action::FitSelection, label: tr_key("Fit selection / board"), icon: None, keys: &["0"] },
        Spec { action: Action::NextSlide, label: tr_key("Next slide"), icon: Some("chevron-right.svg"), keys: &[] },
        Spec { action: Action::PreviousSlide, label: tr_key("Previous slide"), icon: Some("chevron-left.svg"), keys: &[] },

        Spec {
            action: Action::NewBoard,
            label: tr_key("New board"),
            icon: Some("plus.svg"),
            keys: &["mod+n"],
        },
        Spec {
            action: Action::OpenLibrary,
            label: tr_key("Your boards…"),
            icon: Some("boards-grid.svg"),
            keys: &["shift+mod+b"],
        },
        Spec {
            action: Action::ImportFile,
            label: tr_key("Open board…"),
            icon: Some("import-media.svg"),
            keys: &["mod+o", "mod+l"],
        },
        Spec {
            action: Action::ImportMedia,
            label: tr_key("Import media…"),
            icon: Some("import-media.svg"),
            keys: &[],
        },
        Spec {
            action: Action::AddMediaUrl,
            label: tr_key("Add media URL…"),
            icon: Some("external-link.svg"),
            keys: &[],
        },
        Spec {
            action: Action::CaptureRegion,
            label: tr_key("Capture screen region"),
            icon: Some("crop.svg"),
            keys: &["shift+mod+a"],
        },
        Spec {
            action: Action::ReplaceMedia,
            label: tr_key("Replace media…"),
            icon: Some("replace-media.svg"),
            keys: &[],
        },
        Spec {
            action: Action::OpenSourceUrl,
            label: tr_key("Open source URL"),
            icon: Some("external-link.svg"),
            keys: &[],
        },
        Spec {
            action: Action::ToggleMediaPlay,
            label: tr_key("Play"),
            icon: Some("play.svg"),
            keys: &[],
        },
        Spec {
            action: Action::OpenPlayer,
            label: tr_key("Open player"),
            icon: Some("play.svg"),
            keys: &[],
        },
        Spec {
            action: Action::SaveBoardFile,
            label: tr_key("Save board file…"),
            icon: Some("save.svg"),
            keys: &["mod+s"],
        },
        Spec {
            action: Action::ExportPng,
            label: tr_key("Export PNG…"),
            icon: Some("download.svg"),
            keys: &[],
        },
        Spec {
            action: Action::ExportSvg,
            label: tr_key("Export SVG…"),
            icon: Some("download.svg"),
            keys: &[],
        },
        Spec {
            action: Action::ExportPur,
            label: tr_key("Export PureRef (.pur)…"),
            icon: Some("download.svg"),
            keys: &[],
        },
        Spec {
            action: Action::ExportSelection,
            label: tr_key("Export selection (.mir)…"),
            icon: Some("download.svg"),
            keys: &["shift+mod+e"],
        },
        Spec {
            action: Action::ExportBoardFolder,
            label: tr_key("Export board folder…"),
            icon: Some("folder-open.svg"),
            keys: &[],
        },
        Spec {
            action: Action::ExportMedia,
            label: tr_key("Export original media…"),
            icon: Some("download.svg"),
            keys: &[],
        },
        Spec {
            action: Action::SaveImageAs,
            label: tr_key("Save image as…"),
            icon: Some("download.svg"),
            keys: &[],
        },
        Spec {
            action: Action::CopyImage,
            label: tr_key("Copy image"),
            icon: Some("duplicate.svg"),
            keys: &[],
        },
        Spec {
            action: Action::SampleBoard,
            label: tr_key("Try a sample board"),
            icon: Some("sparkle.svg"),
            keys: &[],
        },
        Spec {
            action: Action::CheckUpdates,
            label: tr_key("Check for updates…"),
            icon: Some("refresh.svg"),
            keys: &[],
        },
        Spec {
            action: Action::VersionHistory,
            label: tr_key("Version history…"),
            icon: Some("history.svg"),
            keys: &["mod+alt+h"],
        },
        Spec {
            action: Action::Share,
            label: tr_key("Share…"),
            icon: Some("user-plus.svg"),
            keys: &["shift+mod+s"],
        },
        Spec {
            action: Action::LanSync,
            label: tr_key("LAN sync…"),
            icon: Some("lan-wifi.svg"),
            keys: &[],
        },

        // Desktop tab chrome. The web profiles clear `Capabilities::tabs`, so they never list these.
        // `ctrl+tab`/`ctrl+shift+tab` (plus `ctrl+pagedown`/`ctrl+pageup`) keep Chromium's pairs and
        // avoid the existing `shift+mod+]`/`shift+mod+[` Bring to front / Send to back bindings.
        Spec {
            action: Action::NewTab,
            label: tr_key("New tab"),
            icon: Some("plus.svg"),
            keys: &["mod+t"],
        },
        Spec {
            action: Action::CloseTab,
            label: tr_key("Close tab"),
            icon: Some("close.svg"),
            keys: &["mod+w"],
        },
        Spec {
            action: Action::NextTab,
            label: tr_key("Next tab"),
            icon: Some("chevron-right.svg"),
            keys: &["ctrl+tab", "ctrl+pagedown"],
        },
        Spec {
            action: Action::PrevTab,
            label: tr_key("Previous tab"),
            icon: Some("chevron-left.svg"),
            keys: &["ctrl+shift+tab", "ctrl+pageup"],
        },
        Spec {
            action: Action::MoveTabToNewWindow,
            label: tr_key("Move tab to new window"),
            icon: Some("external-link.svg"),
            keys: &[],
        },

        Spec {
            action: Action::ActualSize,
            label: tr_key("Actual size"),
            icon: None,
            keys: &["1", "mod+0"],
        },
        Spec {
            action: Action::FitAll,
            label: tr_key("Fit all"),
            icon: Some("fit-all.svg"),
            keys: &["home"],
        },
        Spec {
            action: Action::ResetCamera,
            label: tr_key("Reset camera"),
            icon: None,
            keys: &[],
        },
        Spec {
            action: Action::ZoomIn,
            label: tr_key("Zoom in"),
            icon: None,
            keys: &["+", "=", "shift+="],
        },
        Spec {
            action: Action::ZoomOut,
            label: tr_key("Zoom out"),
            icon: None,
            keys: &["-"],
        },
        Spec {
            action: Action::Duplicate,
            label: tr_key("Duplicate"),
            icon: Some("duplicate.svg"),
            keys: &["mod+d"],
        },
        Spec {
            action: Action::BringToFront,
            label: tr_key("Bring to front"),
            icon: Some("bring-front.svg"),
            keys: &["shift+mod+]"],
        },
        Spec {
            action: Action::BringForward,
            label: tr_key("Bring forward"),
            icon: None,
            keys: &["mod+]"],
        },
        Spec {
            action: Action::SendBackward,
            label: tr_key("Send backward"),
            icon: None,
            keys: &["mod+["],
        },
        Spec {
            action: Action::SendToBack,
            label: tr_key("Send to back"),
            icon: Some("send-back.svg"),
            keys: &["shift+mod+["],
        },
        Spec {
            action: Action::Delete,
            label: tr_key("Delete"),
            icon: Some("trash.svg"),
            keys: &["backspace", "delete"],
        },
        Spec {
            action: Action::ToggleLock,
            label: tr_key("Lock / unlock"),
            icon: None,
            keys: &["alt+l"],
        },
        Spec {
            action: Action::ToggleGrayscale,
            label: tr_key("Toggle grayscale"),
            icon: None,
            keys: &["alt+g"],
        },
        Spec {
            action: Action::EditText,
            label: tr_key("Edit text"),
            icon: None,
            keys: &["enter"],
        },
        Spec {
            action: Action::ClosePopover,
            label: tr_key("Close menu"),
            icon: None,
            keys: &["escape"],
        },
        Spec {
            action: Action::OpenSettings,
            label: tr_key("Settings…"),
            icon: Some("sliders.svg"),
            keys: &["mod+,"],
        },
        Spec {
            action: Action::OpenShortcuts,
            label: tr_key("Keyboard shortcuts"),
            icon: Some("help-circle.svg"),
            keys: &["?", "shift+/", "f1"],
        },
        Spec {
            action: Action::OpenAbout,
            label: tr_key("About MiRef"),
            icon: None,
            keys: &[],
        },
        Spec {
            action: Action::ClearSelection,
            label: tr_key("Clear selection"),
            icon: None,
            keys: &["escape"],
        },
        Spec {
            action: Action::Undo,
            label: tr_key("Undo"),
            icon: None,
            keys: &["mod+z"],
        },
        Spec {
            action: Action::Redo,
            label: tr_key("Redo"),
            icon: None,
            keys: &["shift+mod+z", "mod+y"],
        },
        Spec {
            action: Action::SelectAll,
            label: tr_key("Select all"),
            icon: None,
            keys: &["mod+a"],
        },
        Spec {
            action: Action::SelectDuplicates,
            label: tr_key("Select duplicates"),
            icon: None,
            keys: &[],
        },
        Spec { action: Action::FlipHorizontal, label: tr_key("Flip horizontally"), icon: Some("flip-horizontal.svg"),
            keys: &["alt+shift+h"] },
        Spec { action: Action::FlipVertical, label: tr_key("Flip vertically"), icon: Some("flip-vertical.svg"),
            keys: &["alt+shift+v"] },
        Spec { action: Action::RotateLeft, label: tr_key("Rotate 90° left"), icon: Some("rotate-left.svg"), keys: &["alt+["] },
        Spec { action: Action::RotateRight, label: tr_key("Rotate 90° right"), icon: Some("rotate-right.svg"), keys: &["alt+]"] },
        Spec { action: Action::ResetRotation, label: tr_key("Reset rotation"), icon: Some("reset.svg"), keys: &[] },
        Spec { action: Action::Crop, label: tr_key("Crop image"), icon: Some("crop.svg"), keys: &["shift+alt+mod+c"] },
        Spec { action: Action::ResetCrop, label: tr_key("Reset crop"), icon: Some("crop.svg"), keys: &["shift+mod+c"] },
        Spec { action: Action::ResetTransform, label: tr_key("Reset transform"), icon: None, keys: &["shift+mod+t"] },
        Spec { action: Action::RawSize, label: tr_key("Reset to raw size"), icon: Some("fit-all.svg"), keys: &[] },
        Spec { action: Action::MatchWidth, label: tr_key("Match width"), icon: Some("arrange-row.svg"), keys: &[] },
        Spec { action: Action::MatchHeight, label: tr_key("Match height"), icon: Some("arrange-column.svg"), keys: &[] },
        Spec { action: Action::MatchArea, label: tr_key("Match area"), icon: Some("equal-size.svg"), keys: &[] },
        Spec { action: Action::ToggleRatio, label: tr_key("Keep aspect ratio"), icon: Some("aspect-ratio.svg"), keys: &[] },
        Spec { action: Action::OpenProperties, label: tr_key("Properties"), icon: Some("sliders.svg"), keys: &[] },
        Spec { action: Action::ToggleLayers, label: tr_key("Layers & pages"), icon: Some("layers.svg"), keys: &["mod+j"] },
        Spec { action: Action::OpenComments, label: tr_key("Comments & highlights"), icon: Some("comment.svg"), keys: &["alt+c"] },
        Spec { action: Action::BoardComments, label: tr_key("Board comments"), icon: Some("comment.svg"), keys: &[] },
    ]);
    specs
}

/// Return tools first, then board actions in dispatch priority order, omitting any
/// action that requires a capability not enabled in `caps`.
pub fn specs_for(caps: crate::caps::Capabilities) -> Vec<Spec> {
    specs().into_iter().filter(|spec| caps.allows(spec.action)).collect()
}

/// Whether `action` is supported under the adapter `caps`.
pub const fn allowed(action: Action, caps: crate::caps::Capabilities) -> bool {
    caps.allows(action)
}

/// Check whether an action is both allowed by `caps` and available for the current UI state.
pub fn enabled_for(action: Action, state: &State, caps: crate::caps::Capabilities) -> bool {
    caps.allows(action) && enabled(action, state)
}

/// Check whether an action is available for the current UI state.
pub fn enabled(action: Action, state: &State) -> bool {
    match action {
        Action::PixelArtSharp => state.has_selection && state.is_media && !state.locked,
        Action::FocusMode
        | Action::OverlayMode
        | Action::Slideshow
        | Action::NextSlide
        | Action::PreviousSlide
        | Action::SlideshowPlay
        | Action::CanvasGrayscale
        | Action::FlipView
        | Action::LockCamera
        | Action::SnapToGrid
        | Action::ToggleMinimap
        | Action::AlwaysOnTop
        | Action::ReleaseImageCache
        | Action::CleanUnusedMedia
        | Action::FitSelection
            => !state.editing_text,
        Action::Copy | Action::CopyAsImage => state.has_selection && !state.editing_text,
        Action::Paste => !state.editing_text,
        Action::Cut | Action::Group | Action::Ungroup | Action::Nudge(..) => {
            state.has_selection && !state.locked && !state.editing_text
        }
        Action::Arrange(layout) => !state.editing_text && if layout.fallback() {
            state.has_items
        } else {
            state.has_selection && !state.locked
        },
        Action::NewBoard
        | Action::OpenLibrary
        | Action::ImportFile
        | Action::ImportMedia
        | Action::AddMediaUrl
        | Action::CaptureRegion
        | Action::SaveBoardFile
        | Action::SampleBoard => !state.editing_text,
        Action::ExportPur
        | Action::ExportPng
        | Action::ExportSvg
        | Action::ExportBoardFolder
        | Action::ExportMedia => state.has_items && !state.editing_text,
        Action::ExportSelection => state.has_selection && !state.editing_text,
        Action::SaveImageAs | Action::CopyImage | Action::SaveOriginal => {
            state.has_selection && state.is_media && !state.editing_text
        }
        Action::ExportEachImage => state.image_count >= 2 && !state.editing_text,
        Action::ReplaceMedia => state.has_selection && state.is_media && !state.locked && !state.editing_text,
        Action::OpenSourceUrl => state.has_selection && !state.editing_text,
        Action::ToggleMediaPlay | Action::OpenPlayer => {
            state.has_selection && state.is_media && !state.editing_text
        }
        Action::CheckUpdates => true,
        Action::VersionHistory | Action::Share | Action::LanSync => !state.editing_text,
        // Tab commands are window chrome: a focused text input keeps its own chords.
        Action::NewTab | Action::CloseTab | Action::NextTab | Action::PrevTab | Action::MoveTabToNewWindow => {
            !state.editing_text
        }
        Action::SelectMode(SelectMode::SmartLasso) => false,
        Action::Tool(_)
        | Action::ShapeTool(_)
        | Action::DrawMode(_)
        | Action::SelectMode(_)
        | Action::ActualSize
        | Action::FitAll
        | Action::ResetCamera
        | Action::ZoomIn
        | Action::ZoomOut => true,
        Action::Duplicate
        | Action::BringToFront
        | Action::BringForward
        | Action::SendBackward
        | Action::SendToBack
        | Action::ToggleLock => state.has_selection,
        Action::Delete => state.has_selection && !state.locked,
        Action::ToggleGrayscale => state.has_selection && state.is_media && !state.locked,
        Action::AutoLevels | Action::ResetAdjust | Action::AdjustEyedropper => {
            state.has_selection && state.is_media && !state.locked
        }
        Action::EditText => state.has_selection && state.is_text,
        Action::ClosePopover => state.popover_open,
        Action::OpenSettings | Action::OpenShortcuts | Action::OpenAbout => true,
        Action::ClearSelection => state.has_selection || state.tool_active,
        Action::OpenProperties | Action::ToggleLayers | Action::OpenComments | Action::BoardComments => !state.editing_text,
        Action::Undo => state.can_undo,
        Action::Redo => state.can_redo,
        Action::SelectAll => state.has_items,
        Action::SelectDuplicates => state.has_items && !state.editing_text,
        Action::FlipHorizontal | Action::FlipVertical | Action::ResetTransform => {
            state.has_selection && !state.group_locked.unwrap_or(state.locked)
        }
        Action::Crop | Action::ResetCrop | Action::CropShape(_) | Action::RawSize | Action::ToggleRatio => {
            state.has_selection && !state.locked
        }
        Action::RotateLeft | Action::RotateRight | Action::ResetRotation => {
            state.has_selection && state.group_locked.map_or(state.is_media && !state.locked, |locked| !locked)
                && !state.editing_text
        }
        Action::MatchWidth | Action::MatchHeight | Action::MatchArea => {
            state.has_selection && state.is_media && !state.locked && !state.editing_text
        }
    }
}
