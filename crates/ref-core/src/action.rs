//! Action metadata and availability shared by every shell.
use crate::i18n::tr_key;
use crate::tool::{DrawMode, PenStyle, PenWidth, SelectMode, Tool};
use ref_editor::CropShape;

/// PureRef appearance preset switched with `⌥1`–`⌥7` / `Alt+1`–`Alt+7`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ThemePreset {
    Dark,
    Light,
    Glass,
    Custom1,
    Custom2,
    Custom3,
    Custom4,
}

impl ThemePreset {
    /// Ordered presets matching PureRef's `Alt+1` through `Alt+7` bindings.
    pub const ALL: [Self; 7] = [
        Self::Dark,
        Self::Light,
        Self::Glass,
        Self::Custom1,
        Self::Custom2,
        Self::Custom3,
        Self::Custom4,
    ];

    /// Serialized suffix and display label for this preset.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Glass => "glass",
            Self::Custom1 => "custom1",
            Self::Custom2 => "custom2",
            Self::Custom3 => "custom3",
            Self::Custom4 => "custom4",
        }
    }

    /// UI label for this preset.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Theme preset: Dark",
            Self::Light => "Theme preset: Light",
            Self::Glass => "Theme preset: Glass",
            Self::Custom1 => "Theme preset: Custom 1",
            Self::Custom2 => "Theme preset: Custom 2",
            Self::Custom3 => "Theme preset: Custom 3",
            Self::Custom4 => "Theme preset: Custom 4",
        }
    }
}

/// A command the shell can perform on the current board.
/// Canvas grid style set by [`Action::SetGrid`]; the `grid` setting's choice values.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GridMode {
    None,
    Dots,
    Lines,
}

impl GridMode {
    pub const ALL: [Self; 3] = [Self::None, Self::Dots, Self::Lines];

    /// The `grid` setting value.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Dots => "dots",
            Self::Lines => "lines",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Grid: none",
            Self::Dots => "Grid: dots",
            Self::Lines => "Grid: lines",
        }
    }
}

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
    /// Keep toolbars, title bar, and panels visible instead of auto-hiding (`uiPinned`).
    PinToolbars,
    /// Rename the open board inline in its desktop tab (`canvas_first`, where the top-bar title field is gone).
    RenameBoard,
    /// Toggle nearest sampling on selected media.
    PixelArtSharp,
    /// Toggle the normal window always-on-top preference.
    AlwaysOnTop,
    /// Toggle the normal window always-on-bottom preference.
    AlwaysOnBottom,
    /// Float above one chosen application or window, or return to normal when active.
    AlwaysOnTopOf,
    /// Open or close the command palette.
    CommandPalette,
    /// Release shell image textures.
    ReleaseImageCache,
    /// Remove unreferenced media blobs from the current board folder.
    CleanUnusedMedia,
    /// Fit the selection, falling back to the board.
    FitSelection,

    /// Create a new library board.
    NewBoard,
    /// Drop a new text at the pointer and start typing.
    NewText,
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
    /// Save a portable copy (`<title> copy.mir`) of the open board (`⇧⌘S`).
    ///
    /// MiRef boards live in the auto-saved local CRDT library and have no persistent file path
    /// (except desktop `.pur` origins), so `⇧⌘S` exports a copy with a distinct filename while
    /// leaving the open board unchanged.
    SaveBoardCopy,
    SaveBoardAs,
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
    /// Open the Join a board dialog.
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
    PenPreset(crate::ink::PenPreset),
    /// Set the draw pen stroke style (Solid / Dotted / Arrow).
    PenStyle(PenStyle),
    /// Set the draw pen stroke width preset (Small / Medium / Large).
    PenWidth(PenWidth),
    ToggleAttachInk,
    DetachInk,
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
    /// Toggle whether Normalize commands match the first selected item instead of averaging.
    NormalizeFromFirst,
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

    // PureRef 2.1 parity actions (notice stubs until each implementation cluster lands).
    /// Focus the selected item (or restore the previous view).
    FocusImage,
    /// Focus the next item in canvas order.
    FocusNextImage,
    /// Focus the previous item in canvas order.
    FocusPreviousImage,
    /// Toggle the canvas background grid visibility.
    ToggleGrid,
    /// Parent selected items to the last selected item.
    ParentItems,
    /// Downscale oversized embedded images in the open scene.
    OptimizeCanvas,
    /// Pack items and optimize images in one pass.
    PackAllAndOptimize,
    /// Open the most recently edited scene.
    OpenMostRecent,
    /// Reveal the active scene file on disk.
    OpenSceneLocation,
    /// Open the scene's image manager.
    ManageImages,
    /// Relink missing local image files in the open scene.
    RelinkMissingImages,
    /// Toggle click-through transparency to mouse input.
    TransparentToMouse,
    /// Toggle maximizing the desktop window.
    Maximize,
    /// Minimize the desktop window.
    Minimize,
    /// Resize the desktop window tightly around the current selection.
    ResizeToSelection,
    /// Lock desktop window geometry and chrome.
    LockWindow,
    /// Open a new desktop window.
    NewWindow,
    /// Decrease application window opacity.
    DecreaseAppOpacity,
    /// Increase application window opacity.
    IncreaseAppOpacity,
    /// Switch to one of PureRef's named theme presets (`Alt+1`..`Alt+7`).
    ThemePreset(ThemePreset),
    /// Open the draw pen colour picker while drawing (`Ctrl+T` / `⌘T`).
    PenColor,

    // v2 PureRef parity actions (docs/plans/2026-12-02-v2.md §2.1); stubs until their Wave 2/3 task lands.
    /// Set the canvas grid style directly.
    SetGrid(GridMode),
    /// Rename the selected item or group (`F2`).
    RenameSelection,
    /// Step the selected GIF or video one frame back.
    PrevFrame,
    /// Step the selected GIF or video one frame forward.
    NextFrame,
    /// Copy the current frame of the selected GIF or video as an image.
    CopyFrame,
    /// Turn the selected note's lines into a checklist (or back).
    ToggleChecklist,
    /// Turn the selected note's lines into a numbered list (or back).
    ToggleNumberedList,
    /// Copy the selected note's text formatting.
    CopyTextFormatting,
    /// Apply the copied text formatting to the selected notes.
    PasteTextFormatting,
    /// Toggle whether the selected note grows with its text.
    ToggleNoteAutoSize,
    /// Switch the selected note between PureRef's plain and boxed styles.
    ToggleNoteStyle,
    /// Attach the selected note to the image under it (or detach it).
    ToggleAttachNote,
    /// Lock or unlock the selected group.
    ToggleGroupLock,
    /// Export the board as a PureRef 1.x `.pur` file.
    ExportPurLegacy,
    /// Copy the selected images to the clipboard as files.
    CopyAsFile,
    /// Show the help overlay of mouse and key controls.
    OpenHelpOverlay,
    /// Open the application log viewer.
    OpenLogViewer,
    /// Open the Export images dialog.
    ExportImagesDialog,
    /// Open the Export scene dialog.
    ExportSceneDialog,
}

impl Action {
    /// Stable serialized identifier used in user shortcut overrides and import/export JSON.
    pub fn id(self) -> &'static str {
        use crate::arrange::Layout;
        match self {
            Self::ToggleMinimap => "toggle-minimap",
            Self::PinToolbars => "pin-toolbars",
            Self::RenameBoard => "rename-board",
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
            Self::AlwaysOnBottom => "always-on-bottom",
            Self::AlwaysOnTopOf => "always-on-top-of",
            Self::CommandPalette => "command-palette",
            Self::ReleaseImageCache => "release-image-cache",
            Self::CleanUnusedMedia => "clean-unused-media",
            Self::FitSelection => "fit-selection",
            Self::NewBoard => "new-board",
            Self::NewText => "new-text",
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
            Self::SaveBoardCopy => "save-board-copy",
            Self::SaveBoardAs => "save-board-as",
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
            Self::DrawMode(DrawMode::Eraser) => "draw-mode.eraser",
            Self::PenPreset(crate::ink::PenPreset::FineLiner) => "pen-preset.fine-liner",
            Self::PenPreset(crate::ink::PenPreset::Brush) => "pen-preset.brush",
            Self::PenPreset(crate::ink::PenPreset::Marker) => "pen-preset.marker",
            Self::PenStyle(PenStyle::Solid) => "pen-style.solid",
            Self::PenStyle(PenStyle::Dotted) => "pen-style.dotted",
            Self::PenStyle(PenStyle::Arrow) => "pen-style.arrow",
            Self::PenWidth(PenWidth::Small) => "pen-width.small",
            Self::PenWidth(PenWidth::Medium) => "pen-width.medium",
            Self::PenWidth(PenWidth::Large) => "pen-width.large",
            Self::ToggleAttachInk => "draw.attach-to-image",
            Self::DetachInk => "detach-ink",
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
            Self::Arrange(Layout::Scale) => "arrange.scale",
            Self::NormalizeFromFirst => "normalize-from-first",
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
            Self::FocusImage => "focus-image",
            Self::FocusNextImage => "focus-next-image",
            Self::FocusPreviousImage => "focus-previous-image",
            Self::ToggleGrid => "toggle-grid",
            Self::ParentItems => "parent-items",
            Self::OptimizeCanvas => "optimize-canvas",
            Self::PackAllAndOptimize => "pack-all-and-optimize",
            Self::OpenMostRecent => "open-most-recent",
            Self::OpenSceneLocation => "open-scene-location",
            Self::ManageImages => "manage-images",
            Self::RelinkMissingImages => "relink-missing-images",
            Self::TransparentToMouse => "transparent-to-mouse",
            Self::Maximize => "maximize",
            Self::Minimize => "minimize",
            Self::ResizeToSelection => "resize-to-selection",
            Self::LockWindow => "lock-window",
            Self::NewWindow => "new-window",
            Self::DecreaseAppOpacity => "decrease-app-opacity",
            Self::IncreaseAppOpacity => "increase-app-opacity",
            Self::ThemePreset(ThemePreset::Dark) => "theme-preset.dark",
            Self::ThemePreset(ThemePreset::Light) => "theme-preset.light",
            Self::ThemePreset(ThemePreset::Glass) => "theme-preset.glass",
            Self::ThemePreset(ThemePreset::Custom1) => "theme-preset.custom1",
            Self::ThemePreset(ThemePreset::Custom2) => "theme-preset.custom2",
            Self::ThemePreset(ThemePreset::Custom3) => "theme-preset.custom3",
            Self::ThemePreset(ThemePreset::Custom4) => "theme-preset.custom4",
            Self::PenColor => "pen-color",
            Self::SetGrid(GridMode::None) => "set-grid.none",
            Self::SetGrid(GridMode::Dots) => "set-grid.dots",
            Self::SetGrid(GridMode::Lines) => "set-grid.lines",
            Self::RenameSelection => "rename-selection",
            Self::PrevFrame => "prev-frame",
            Self::NextFrame => "next-frame",
            Self::CopyFrame => "copy-frame",
            Self::ToggleChecklist => "toggle-checklist",
            Self::ToggleNumberedList => "toggle-numbered-list",
            Self::CopyTextFormatting => "copy-text-formatting",
            Self::PasteTextFormatting => "paste-text-formatting",
            Self::ToggleNoteAutoSize => "toggle-note-auto-size",
            Self::ToggleNoteStyle => "toggle-note-style",
            Self::ToggleAttachNote => "toggle-attach-note",
            Self::ToggleGroupLock => "toggle-group-lock",
            Self::ExportPurLegacy => "export-pur-legacy",
            Self::CopyAsFile => "copy-as-file",
            Self::OpenHelpOverlay => "open-help-overlay",
            Self::OpenLogViewer => "open-log-viewer",
            Self::ExportImagesDialog => "export-images-dialog",
            Self::ExportSceneDialog => "export-scene-dialog",
        }
    }
}

/// Context in which an action's keyboard shortcuts are resolved.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum KeyScope {
    /// Active on the canvas whenever not editing text.
    Canvas,
    /// Active only while a draw session is active (`Tool::Draw` and shapes picked in it).
    Draw,
}

/// Return the shortcut scope for `action`.
pub const fn key_scope(action: Action) -> KeyScope {
    match action {
        Action::PenStyle(_)
        | Action::PenPreset(_)
        | Action::PenWidth(_)
        | Action::PenColor
        | Action::DrawMode(_)
        | Action::ShapeTool(_) => KeyScope::Draw,
        _ => KeyScope::Canvas,
    }
}

/// Look up an action by its stable serialized identifier.
pub fn from_id(id: &str) -> Option<Action> {
    specs().into_iter().find(|spec| spec.action.id() == id).map(|spec| spec.action)
}

/// Return the sentence-case UI label for `action`.
pub fn label(action: Action) -> &'static str {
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
    /// Whether a draw session is currently active (enables Draw-scope shortcuts).
    pub draw_active: bool,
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
    for shape in crate::tool::ShapeTool::ALL {
        let keys: &'static [&'static str] = match shape {
            crate::tool::ShapeTool::Line => &["l"],
            crate::tool::ShapeTool::Arrow => &["a"],
            crate::tool::ShapeTool::Rectangle => &["r"],
            crate::tool::ShapeTool::RoundedRect => &["u"],
            crate::tool::ShapeTool::Ellipse => &["c"],
            crate::tool::ShapeTool::SpeechBubble => &["b"],
            crate::tool::ShapeTool::Star => &["t"],
            crate::tool::ShapeTool::Polygon => &["p"],
        };
        specs.push(Spec { action: Action::ShapeTool(shape), label: shape.label(), icon: None, keys });
    }
    for (action, label, keys) in [
        (Action::DrawMode(DrawMode::Pen), tr_key("Pen"), &["d"][..]),
        (Action::DrawMode(DrawMode::Sketch), tr_key("Sketch"), &["s"][..]),
        (Action::DrawMode(DrawMode::Highlighter), tr_key("Highlighter"), &["y"][..]),
        (Action::DrawMode(DrawMode::Eraser), tr_key("Eraser"), &["e"][..]),
        (Action::PenPreset(crate::ink::PenPreset::FineLiner), tr_key("Fine liner"), &["4"][..]),
        (Action::PenPreset(crate::ink::PenPreset::Brush), tr_key("Brush"), &["5"][..]),
        (Action::PenPreset(crate::ink::PenPreset::Marker), tr_key("Marker"), &["6"][..]),
        (Action::PenStyle(PenStyle::Solid), PenStyle::Solid.label(), &["1"][..]),
        (Action::PenStyle(PenStyle::Dotted), PenStyle::Dotted.label(), &["2"][..]),
        (Action::PenStyle(PenStyle::Arrow), PenStyle::Arrow.label(), &["3"][..]),
        (Action::PenWidth(PenWidth::Small), PenWidth::Small.label(), &["7"][..]),
        (Action::PenWidth(PenWidth::Medium), PenWidth::Medium.label(), &["8"][..]),
        (Action::PenWidth(PenWidth::Large), PenWidth::Large.label(), &["9"][..]),
        (Action::SelectMode(SelectMode::Rect), tr_key("Rectangle select"), &["shift+1"][..]),
        (Action::SelectMode(SelectMode::Ellipse), tr_key("Ellipse select"), &["shift+2"][..]),
        (Action::SelectMode(SelectMode::Lasso), tr_key("Lasso select"), &["shift+3"][..]),
        (Action::SelectMode(SelectMode::SmartLasso), tr_key("Smart Lasso"), &[][..]),
        (Action::CropShape(CropShape::Rect), tr_key("Rectangle crop"), &["shift+alt+mod+1"][..]),
        (Action::CropShape(CropShape::Ellipse), tr_key("Ellipse crop"), &["shift+alt+mod+2"][..]),
        (Action::CropShape(CropShape::Lasso), tr_key("Lasso crop"), &["shift+alt+mod+3"][..]),
        (Action::ToggleAttachInk, tr_key("Attach to image"), &["alt+shift+p"][..]),
        (Action::NormalizeFromFirst, tr_key("Normalize from first"), &["alt+mod+t"][..]),
        (Action::Copy, tr_key("Copy"), &["mod+c"][..]),
        (Action::CopyAsImage, tr_key("Copy as image"), &["shift+alt+mod+m"][..]),
        (Action::Cut, tr_key("Cut"), &["mod+x"][..]),
        (Action::Paste, tr_key("Paste"), &["mod+v"][..]),
        (Action::Group, tr_key("Group"), &["mod+g"][..]),
        (Action::Ungroup, tr_key("Ungroup"), &["shift+mod+g"][..]),
        (Action::DetachInk, tr_key("Detach from image"), &["alt+shift+d"][..]),
        // Plain arrows belong to PureRef (Up/Down = front/back); nudging moves to Alt+arrows.
        (Action::Nudge(-1, 0), tr_key("Nudge left"), &["alt+arrowleft", "alt+left"][..]),
        (Action::Nudge(1, 0), tr_key("Nudge right"), &["alt+arrowright", "alt+right"][..]),
        (Action::Nudge(0, -1), tr_key("Nudge up"), &["alt+arrowup", "alt+up"][..]),
        (Action::Nudge(0, 1), tr_key("Nudge down"), &["alt+arrowdown", "alt+down"][..]),
        (Action::Nudge(-10, 0), tr_key("Nudge left 10 px"), &["shift+alt+arrowleft", "shift+alt+left"][..]),
        (Action::Nudge(10, 0), tr_key("Nudge right 10 px"), &["shift+alt+arrowright", "shift+alt+right"][..]),
        (Action::Nudge(0, -10), tr_key("Nudge up 10 px"), &["shift+alt+arrowup", "shift+alt+up"][..]),
        (Action::Nudge(0, 10), tr_key("Nudge down 10 px"), &["shift+alt+arrowdown", "shift+alt+down"][..]),
    ] {
        specs.push(Spec { action, label, icon: None, keys });
    }
    specs.extend([
        Spec { action: Action::FocusMode, label: tr_key("Focus mode"), icon: Some("focus-mode.svg"), keys: &["tab"] },
        Spec { action: Action::OverlayMode, label: tr_key("Overlay mode (assets only)"),
            icon: Some("overlay-mode.svg"), keys: &["mod+y"] },
        Spec { action: Action::Slideshow, label: "Slideshow", icon: None, keys: &["alt+s"] },
        Spec { action: Action::CanvasGrayscale, label: "Canvas grayscale", icon: None, keys: &["alt+mod+g"] },
        Spec { action: Action::FlipView, label: tr_key("Flip view horizontally"), icon: Some("flip-horizontal.svg"), keys: &["alt+h"] },
        Spec { action: Action::LockCamera, label: "Lock canvas camera", icon: None, keys: &["mod+r"] },
        Spec { action: Action::SnapToGrid, label: "Snap to grid", icon: None, keys: &["shift+g"] },
        Spec { action: Action::ToggleMinimap, label: tr_key("Show minimap"), icon: None, keys: &["m"] },
        Spec { action: Action::PinToolbars, label: tr_key("Pin UI"), icon: Some("pin.svg"), keys: &["mod+\\"] },
        Spec { action: Action::RenameBoard, label: tr_key("Rename board…"), icon: None, keys: &["shift+f2"] },
        Spec { action: Action::PixelArtSharp, label: "Pixel-art sharp",
            icon: Some("pixel-sharp.svg"), keys: &["alt+t"] },
        Spec { action: Action::AlwaysOnTop, label: tr_key("Always on top"), icon: Some("pin.svg"), keys: &["shift+mod+a"] },
        Spec { action: Action::AlwaysOnBottom, label: tr_key("Always on bottom"), icon: None, keys: &["shift+mod+b"] },
        Spec { action: Action::AlwaysOnTopOf, label: tr_key("Always on top of…"), icon: None, keys: &["shift+alt+mod+a"] },
        Spec { action: Action::CommandPalette, label: tr_key("Command palette"), icon: None, keys: &["shift+mod+p", "f3"] },
        Spec { action: Action::ReleaseImageCache, label: tr_key("Release image cache"), icon: None, keys: &["shift+mod+k"] },
        Spec { action: Action::CleanUnusedMedia, label: tr_key("Clean up unused media"), icon: None, keys: &["shift+alt+mod+u"] },
        Spec { action: Action::FitSelection, label: tr_key("Fit selection / board"), icon: None, keys: &["0"] },
        Spec { action: Action::NextSlide, label: tr_key("Next slide"), icon: Some("chevron-right.svg"), keys: &[] },
        Spec { action: Action::PreviousSlide, label: tr_key("Previous slide"), icon: Some("chevron-left.svg"), keys: &[] },
        Spec { action: Action::SlideshowPlay, label: tr_key("Play / pause slideshow"), icon: Some("play.svg"), keys: &[] },

        Spec {
            action: Action::NewBoard,
            label: tr_key("New board"),
            icon: Some("plus.svg"),
            keys: &["mod+k"],
        },
        Spec {
            action: Action::NewText,
            label: tr_key("New text"),
            icon: Some("tool-text.svg"),
            keys: &["mod+n"],
        },
        Spec {
            action: Action::OpenLibrary,
            label: tr_key("Your boards…"),
            icon: Some("boards-grid.svg"),
            keys: &["alt+mod+b"],
        },
        Spec {
            action: Action::ImportFile,
            label: tr_key("Open board…"),
            icon: Some("import-media.svg"),
            keys: &["mod+l"],
        },
        Spec {
            action: Action::ImportMedia,
            label: tr_key("Import media…"),
            icon: Some("import-media.svg"),
            keys: &["mod+i"],
        },
        Spec {
            action: Action::AddMediaUrl,
            label: tr_key("Add media URL…"),
            icon: Some("external-link.svg"),
            keys: &["shift+mod+u"],
        },
        Spec {
            action: Action::CaptureRegion,
            label: tr_key("Capture screen region"),
            icon: Some("crop.svg"),
            // Shift+mod+A is PureRef's Always on top.
            keys: &["shift+mod+x"],
        },
        Spec {
            action: Action::ReplaceMedia,
            label: tr_key("Replace media…"),
            icon: Some("replace-media.svg"),
            keys: &["shift+alt+mod+i"],
        },
        Spec {
            action: Action::OpenSourceUrl,
            label: tr_key("Open source URL"),
            icon: Some("external-link.svg"),
            keys: &["shift+mod+o"],
        },
        Spec {
            action: Action::ToggleMediaPlay,
            label: tr_key("Play"),
            icon: Some("play.svg"),
            keys: &["shift+space"],
        },
        Spec {
            action: Action::OpenPlayer,
            label: tr_key("Open player"),
            icon: Some("play.svg"),
            keys: &["shift+p"],
        },
        Spec {
            action: Action::SaveBoardFile,
            label: tr_key("Save board file…"),
            icon: Some("save.svg"),
            keys: &["mod+s"],
        },
        Spec {
            action: Action::SaveBoardCopy,
            label: tr_key("Save a copy…"),
            icon: Some("save.svg"),
            keys: &["shift+alt+mod+b"],
        },
        Spec {
            action: Action::SaveBoardAs,
            label: tr_key("Save As…"),
            icon: Some("save.svg"),
            keys: &["shift+mod+s"],
        },
        Spec {
            action: Action::ExportPng,
            label: tr_key("Export PNG…"),
            icon: Some("download.svg"),
            keys: &["mod+e"],
        },
        Spec {
            action: Action::ExportSvg,
            label: tr_key("Export SVG…"),
            icon: Some("download.svg"),
            keys: &["shift+alt+mod+e"],
        },
        Spec {
            action: Action::ExportPur,
            label: tr_key("Export PureRef (.pur)…"),
            icon: Some("download.svg"),
            keys: &["shift+alt+mod+p"],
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
            keys: &["shift+alt+mod+f"],
        },
        Spec {
            action: Action::ExportMedia,
            label: tr_key("Export original media…"),
            icon: Some("download.svg"),
            keys: &["alt+mod+i"],
        },
        Spec {
            action: Action::SaveImageAs,
            label: tr_key("Save image as…"),
            icon: Some("download.svg"),
            keys: &["shift+alt+mod+z"],
        },
        Spec {
            action: Action::CopyImage,
            label: tr_key("Copy image"),
            icon: Some("duplicate.svg"),
            keys: &["shift+alt+mod+k"],
        },
        Spec {
            action: Action::ExportEachImage,
            label: tr_key("Export each image…"),
            icon: Some("download.svg"),
            keys: &["shift+mod+i"],
        },
        Spec {
            action: Action::SaveOriginal,
            label: tr_key("Save original…"),
            icon: Some("save.svg"),
            keys: &["shift+alt+mod+o"],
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
            // Shift+mod+S is PureRef's Save as.
            keys: &["shift+alt+mod+s"],
        },
        Spec {
            action: Action::LanSync,
            label: tr_key("Join a board…"),
            icon: Some("lan-wifi.svg"),
            keys: &["shift+alt+mod+j"],
        },

        // Desktop tab chrome. The web profiles clear `Capabilities::tabs`, so they never list these.
        // `ctrl+tab`/`ctrl+shift+tab` (plus `ctrl+pagedown`/`ctrl+pageup`) keep Chromium's pairs and
        // avoid the existing `shift+mod+]`/`shift+mod+[` Bring to front / Send to back bindings.
        Spec {
            action: Action::NewTab,
            label: tr_key("New tab"),
            icon: Some("plus.svg"),
            keys: &["shift+mod+n"],
        },
        Spec {
            action: Action::CloseTab,
            label: tr_key("Close tab"),
            icon: Some("close.svg"),
            // Owner: mod+W stays Close tab (PureRef Lock window). mod+Q is Quit on macOS, never an alias.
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
            keys: &["shift+alt+mod+t"],
        },

        Spec {
            action: Action::ActualSize,
            label: tr_key("Actual size"),
            icon: None,
            keys: &["mod+0"],
        },
        Spec {
            action: Action::FitAll,
            label: tr_key("Fit all"),
            icon: Some("fit-all.svg"),
            keys: &["mod+space", "home"],
        },
        Spec {
            action: Action::ResetCamera,
            label: tr_key("Reset camera"),
            icon: None,
            keys: &["shift+mod+0"],
        },
        Spec {
            action: Action::ZoomIn,
            label: tr_key("Zoom in"),
            icon: None,
            keys: &["mod++", "mod+=", "+", "=", "shift+="],
        },
        Spec {
            action: Action::ZoomOut,
            label: tr_key("Zoom out"),
            icon: None,
            keys: &["mod+-", "-"],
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
            keys: &["arrowup", "up", "shift+mod+]"],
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
            keys: &["arrowdown", "down", "shift+mod+["],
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
            action: Action::AutoLevels,
            label: tr_key("Auto Levels"),
            icon: None,
            keys: &["alt+shift+a"],
        },
        Spec {
            action: Action::ResetAdjust,
            label: tr_key("Reset adjustments"),
            icon: None,
            keys: &["alt+shift+r"],
        },
        Spec {
            action: Action::AdjustEyedropper,
            label: tr_key("White balance eyedropper"),
            icon: None,
            keys: &["alt+shift+w"],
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
            keys: &["mod+u", "mod+,"],
        },
        Spec {
            action: Action::OpenShortcuts,
            label: tr_key("Keyboard shortcuts"),
            icon: Some("help-circle.svg"),
            // PureRef Help (Control+H on every platform) is the in-canvas Help overlay; the
            // shortcuts sheet keeps `?` and F1.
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
            // mod+Y is PureRef's Overlay selection.
            keys: &["shift+mod+z"],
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
            keys: &["shift+alt+mod+d"],
        },
        Spec { action: Action::FlipHorizontal, label: tr_key("Flip horizontally"), icon: Some("flip-horizontal.svg"),
            keys: &["alt+shift+h"] },
        Spec { action: Action::FlipVertical, label: tr_key("Flip vertically"), icon: Some("flip-vertical.svg"),
            keys: &["alt+shift+v"] },
        Spec { action: Action::RotateLeft, label: tr_key("Rotate 90° left"), icon: Some("rotate-left.svg"), keys: &["alt+["] },
        Spec { action: Action::RotateRight, label: tr_key("Rotate 90° right"), icon: Some("rotate-right.svg"), keys: &["alt+]"] },
        Spec { action: Action::ResetRotation, label: tr_key("Reset rotation"), icon: Some("reset.svg"), keys: &["alt+r"] },
        Spec { action: Action::Crop, label: tr_key("Crop image"), icon: Some("crop.svg"), keys: &["shift+alt+mod+c"] },
        Spec { action: Action::ResetCrop, label: tr_key("Reset crop"), icon: Some("crop.svg"), keys: &["shift+mod+c"] },
        Spec { action: Action::ResetTransform, label: tr_key("Reset transform"), icon: None, keys: &["shift+mod+t"] },
        Spec { action: Action::RawSize, label: tr_key("Reset to raw size"), icon: Some("fit-all.svg"),
            keys: &["alt+0"] },
        Spec { action: Action::MatchWidth, label: tr_key("Match width"), icon: Some("arrange-row.svg"), keys: &["shift+alt+mod+arrowright", "shift+alt+mod+right"] },
        Spec { action: Action::MatchHeight, label: tr_key("Match height"), icon: Some("arrange-column.svg"), keys: &["shift+alt+mod+arrowleft", "shift+alt+mod+left"] },
        Spec { action: Action::MatchArea, label: tr_key("Match area"), icon: Some("equal-size.svg"), keys: &["shift+alt+mod+h"] },
        Spec { action: Action::ToggleRatio, label: tr_key("Keep aspect ratio"), icon: Some("aspect-ratio.svg"), keys: &["alt+a"] },
        Spec { action: Action::OpenProperties, label: tr_key("Properties"), icon: Some("sliders.svg"), keys: &["alt+i"] },
        Spec { action: Action::ToggleLayers, label: tr_key("Layers & pages"), icon: Some("layers.svg"), keys: &["mod+j"] },
        Spec { action: Action::OpenComments, label: tr_key("Comments & highlights"), icon: Some("comment.svg"), keys: &["alt+c"] },
        Spec { action: Action::BoardComments, label: tr_key("Board comments"), icon: Some("comment.svg"), keys: &["alt+shift+b"] },
        Spec { action: Action::FocusImage, label: "Focus image", icon: None, keys: &["space"] },
        Spec { action: Action::FocusNextImage, label: "Focus next image", icon: None, keys: &["arrowright", "right"] },
        Spec { action: Action::FocusPreviousImage, label: "Focus previous image", icon: None, keys: &["arrowleft", "left"] },
        Spec { action: Action::ToggleGrid, label: "Toggle grid", icon: None, keys: &["g"] },
        Spec { action: Action::ParentItems, label: "Parent items", icon: None, keys: &["p"] },
        Spec { action: Action::OptimizeCanvas, label: "Optimize canvas", icon: None, keys: &["mod+o"] },
        Spec { action: Action::PackAllAndOptimize, label: "Pack all and optimize", icon: None, keys: &["alt+mod+p"] },
        Spec { action: Action::OpenMostRecent, label: "Open most recent", icon: None, keys: &["shift+mod+l"] },
        Spec { action: Action::OpenSceneLocation, label: "Open scene location", icon: None, keys: &["alt+mod+l"] },
        Spec { action: Action::ManageImages, label: "Manage images…", icon: None, keys: &["shift+mod+j"] },
        Spec { action: Action::RelinkMissingImages, label: "Relink missing images…", icon: None, keys: &["shift+alt+mod+r"] },
        Spec { action: Action::TransparentToMouse, label: "Transparent to mouse", icon: None, keys: &["mod+t"] },
        Spec { action: Action::Maximize, label: "Maximize window", icon: None, keys: &["mod+f"] },
        Spec { action: Action::Minimize, label: "Minimize window", icon: None, keys: &["mod+m"] },
        Spec { action: Action::ResizeToSelection, label: "Resize to selection", icon: None, keys: &["shift+mod+r"] },
        Spec { action: Action::LockWindow, label: "Lock window", icon: None, keys: &[] },
        Spec { action: Action::NewWindow, label: "New window", icon: None, keys: &["shift+alt+mod+n"] },
        Spec { action: Action::DecreaseAppOpacity, label: "Decrease application opacity", icon: None, keys: &["shift+mod+-"] },
        Spec { action: Action::IncreaseAppOpacity, label: "Increase application opacity", icon: None, keys: &["shift+mod++", "shift+mod+="] },
        Spec { action: Action::PenColor, label: "Pen color", icon: None, keys: &["mod+t"] },
        Spec { action: Action::RenameSelection, label: "Rename…", icon: None, keys: &["f2"] },
        Spec { action: Action::PrevFrame, label: "Previous frame", icon: None, keys: &["shift+arrowleft", "shift+left"] },
        Spec { action: Action::NextFrame, label: "Next frame", icon: None, keys: &["shift+arrowright", "shift+right"] },
        Spec { action: Action::CopyFrame, label: "Copy frame", icon: None, keys: &["shift+alt+mod+y"] },
        Spec { action: Action::ToggleChecklist, label: "Checklist", icon: None, keys: &[] },
        Spec { action: Action::ToggleNumberedList, label: "Numbered list", icon: None, keys: &[] },
        Spec { action: Action::CopyTextFormatting, label: "Copy text formatting", icon: None, keys: &[] },
        Spec { action: Action::PasteTextFormatting, label: "Paste text formatting", icon: None, keys: &[] },
        Spec { action: Action::ToggleNoteAutoSize, label: "Auto-size note", icon: None, keys: &[] },
        Spec { action: Action::ToggleNoteStyle, label: "Toggle note style", icon: None, keys: &[] },
        Spec { action: Action::ToggleAttachNote, label: "Attach note", icon: None, keys: &["alt+shift+j"] },
        Spec { action: Action::ToggleGroupLock, label: "Lock group", icon: None, keys: &["alt+shift+l"] },
        Spec { action: Action::ExportPurLegacy, label: "Export PureRef 1.x scene…", icon: None, keys: &["shift+alt+mod+l"] },
        Spec { action: Action::CopyAsFile, label: "Copy as file", icon: None, keys: &["shift+alt+mod+x"] },
        Spec { action: Action::OpenHelpOverlay, label: "Help overlay", icon: None, keys: &["ctrl+h"] },
        Spec { action: Action::OpenLogViewer, label: "Show log", icon: None, keys: &[] },
        Spec { action: Action::ExportImagesDialog, label: "Export images…", icon: None, keys: &["shift+alt+mod+g"] },
        Spec { action: Action::ExportSceneDialog, label: "Export scene…", icon: None, keys: &["shift+alt+mod+w"] },
    ]);
    for mode in GridMode::ALL {
        let keys: &'static [&'static str] = match mode {
            GridMode::None => &["mod+1"],
            GridMode::Dots => &["mod+2"],
            GridMode::Lines => &["mod+3"],
        };
        specs.push(Spec { action: Action::SetGrid(mode), label: mode.label(), icon: None, keys });
    }
    for preset in ThemePreset::ALL {
        let keys: &'static [&'static str] = match preset {
            ThemePreset::Dark => &["alt+1"],
            ThemePreset::Light => &["alt+2"],
            ThemePreset::Glass => &["alt+3"],
            ThemePreset::Custom1 => &["alt+4"],
            ThemePreset::Custom2 => &["alt+5"],
            ThemePreset::Custom3 => &["alt+6"],
            ThemePreset::Custom4 => &["alt+7"],
        };
        specs.push(Spec { action: Action::ThemePreset(preset), label: preset.label(), icon: None, keys });
    }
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
        | Action::PinToolbars
        | Action::RenameBoard
        | Action::AlwaysOnTop
        | Action::AlwaysOnBottom
        | Action::AlwaysOnTopOf
        | Action::CommandPalette
        | Action::NormalizeFromFirst
        | Action::ReleaseImageCache
        | Action::CleanUnusedMedia
        | Action::FitSelection
            => !state.editing_text,
        Action::Copy | Action::CopyAsImage => state.has_selection && !state.editing_text,
        Action::Paste => !state.editing_text,
        Action::Cut | Action::Group | Action::Ungroup | Action::DetachInk | Action::Nudge(..) => {
            state.has_selection && !state.locked && !state.editing_text
        }
        Action::Arrange(layout) => !state.editing_text && if layout.fallback() || layout.all_when_empty() {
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
        | Action::SaveBoardCopy
        | Action::SaveBoardAs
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
        Action::NewText => !state.editing_text,
        Action::Tool(_)
        | Action::ShapeTool(_)
        | Action::DrawMode(_)
        | Action::PenPreset(_)
        | Action::PenStyle(_)
        | Action::PenWidth(_)
        | Action::ToggleAttachInk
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
        // Enter on a selected group zooms to it (view-only), like double-clicking it.
        Action::EditText => state.has_selection && (state.is_text || state.group_locked.is_some()),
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
        Action::FocusImage | Action::FocusNextImage | Action::FocusPreviousImage => {
            state.has_items && !state.editing_text
        }
        Action::ParentItems => state.has_selection && !state.locked && !state.editing_text,
        Action::ResizeToSelection => state.has_selection && !state.editing_text,
        Action::ToggleGrid
        | Action::OptimizeCanvas
        | Action::PackAllAndOptimize
        | Action::OpenMostRecent
        | Action::OpenSceneLocation
        | Action::ManageImages
        | Action::RelinkMissingImages
        | Action::TransparentToMouse
        | Action::Maximize
        | Action::Minimize
        | Action::LockWindow
        | Action::NewWindow
        | Action::DecreaseAppOpacity
        | Action::IncreaseAppOpacity
        | Action::ThemePreset(_)
        | Action::PenColor => !state.editing_text,
        Action::SetGrid(_) | Action::OpenHelpOverlay | Action::OpenLogViewer => !state.editing_text,
        Action::RenameSelection => state.has_selection && !state.editing_text,
        Action::ToggleChecklist
        | Action::ToggleNumberedList
        | Action::PasteTextFormatting
        | Action::ToggleNoteAutoSize
        | Action::ToggleNoteStyle
        | Action::ToggleAttachNote => state.has_selection && state.is_text && !state.locked && !state.editing_text,
        Action::CopyTextFormatting => state.has_selection && state.is_text && !state.editing_text,
        Action::ToggleGroupLock => state.has_selection && state.group_locked.is_some() && !state.editing_text,
        Action::PrevFrame | Action::NextFrame | Action::CopyFrame | Action::CopyAsFile => {
            state.has_selection && state.is_media && !state.editing_text
        }
        Action::ExportPurLegacy | Action::ExportImagesDialog | Action::ExportSceneDialog => {
            state.has_items && !state.editing_text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arrange::Layout;
    use crate::ink::PenPreset;
    use crate::tool::ShapeTool;
    use std::collections::HashSet;

    fn all_actions() -> Vec<Action> {
        let mut actions = vec![
            Action::FocusMode,
            Action::OverlayMode,
            Action::Slideshow,
            Action::NextSlide,
            Action::PreviousSlide,
            Action::SlideshowPlay,
            Action::CanvasGrayscale,
            Action::FlipView,
            Action::LockCamera,
            Action::SnapToGrid,
            Action::ToggleMinimap,
            Action::PinToolbars,
            Action::RenameBoard,
            Action::PixelArtSharp,
            Action::AlwaysOnTop,
            Action::AlwaysOnBottom,
            Action::AlwaysOnTopOf,
            Action::CommandPalette,
            Action::ReleaseImageCache,
            Action::CleanUnusedMedia,
            Action::FitSelection,
            Action::NewBoard,
            Action::NewText,
            Action::OpenLibrary,
            Action::ImportFile,
            Action::ImportMedia,
            Action::AddMediaUrl,
            Action::CaptureRegion,
            Action::ReplaceMedia,
            Action::OpenSourceUrl,
            Action::ToggleMediaPlay,
            Action::OpenPlayer,
            Action::SaveBoardFile,
            Action::SaveBoardCopy,
            Action::SaveBoardAs,
            Action::ExportPng,
            Action::ExportSvg,
            Action::ExportPur,
            Action::ExportSelection,
            Action::ExportBoardFolder,
            Action::ExportMedia,
            Action::SaveImageAs,
            Action::CopyImage,
            Action::ExportEachImage,
            Action::SaveOriginal,
            Action::SampleBoard,
            Action::CheckUpdates,
            Action::VersionHistory,
            Action::Share,
            Action::LanSync,
            Action::NewTab,
            Action::CloseTab,
            Action::NextTab,
            Action::PrevTab,
            Action::MoveTabToNewWindow,
            Action::ToggleAttachInk,
            Action::DetachInk,
            Action::ActualSize,
            Action::FitAll,
            Action::ResetCamera,
            Action::ZoomIn,
            Action::ZoomOut,
            Action::Copy,
            Action::CopyAsImage,
            Action::Cut,
            Action::Paste,
            Action::Group,
            Action::Ungroup,
            Action::NormalizeFromFirst,
            Action::Duplicate,
            Action::BringToFront,
            Action::BringForward,
            Action::SendBackward,
            Action::SendToBack,
            Action::Delete,
            Action::ToggleLock,
            Action::ToggleGrayscale,
            Action::AutoLevels,
            Action::ResetAdjust,
            Action::AdjustEyedropper,
            Action::EditText,
            Action::ClosePopover,
            Action::OpenSettings,
            Action::OpenShortcuts,
            Action::OpenAbout,
            Action::ClearSelection,
            Action::Undo,
            Action::Redo,
            Action::SelectAll,
            Action::SelectDuplicates,
            Action::FlipHorizontal,
            Action::FlipVertical,
            Action::RotateLeft,
            Action::RotateRight,
            Action::ResetRotation,
            Action::Crop,
            Action::ResetCrop,
            Action::ResetTransform,
            Action::RawSize,
            Action::MatchWidth,
            Action::MatchHeight,
            Action::MatchArea,
            Action::ToggleRatio,
            Action::OpenProperties,
            Action::ToggleLayers,
            Action::OpenComments,
            Action::BoardComments,
            Action::FocusImage,
            Action::FocusNextImage,
            Action::FocusPreviousImage,
            Action::ToggleGrid,
            Action::ParentItems,
            Action::OptimizeCanvas,
            Action::PackAllAndOptimize,
            Action::OpenMostRecent,
            Action::OpenSceneLocation,
            Action::ManageImages,
            Action::RelinkMissingImages,
            Action::TransparentToMouse,
            Action::Maximize,
            Action::Minimize,
            Action::ResizeToSelection,
            Action::LockWindow,
            Action::NewWindow,
            Action::DecreaseAppOpacity,
            Action::IncreaseAppOpacity,
            Action::PenColor,
            Action::RenameSelection,
            Action::PrevFrame,
            Action::NextFrame,
            Action::CopyFrame,
            Action::ToggleChecklist,
            Action::ToggleNumberedList,
            Action::CopyTextFormatting,
            Action::PasteTextFormatting,
            Action::ToggleNoteAutoSize,
            Action::ToggleNoteStyle,
            Action::ToggleAttachNote,
            Action::ToggleGroupLock,
            Action::ExportPurLegacy,
            Action::CopyAsFile,
            Action::OpenHelpOverlay,
            Action::OpenLogViewer,
            Action::ExportImagesDialog,
            Action::ExportSceneDialog,
        ];
        actions.extend(ThemePreset::ALL.into_iter().map(Action::ThemePreset));
        actions.extend(GridMode::ALL.into_iter().map(Action::SetGrid));
        actions.extend(crate::tool::ALL.into_iter().map(Action::Tool));
        actions.extend(ShapeTool::ALL.into_iter().map(Action::ShapeTool));
        actions.extend([DrawMode::Pen, DrawMode::Sketch, DrawMode::Highlighter, DrawMode::Eraser].into_iter().map(Action::DrawMode));
        actions.extend([PenPreset::FineLiner, PenPreset::Brush, PenPreset::Marker].into_iter().map(Action::PenPreset));
        actions.extend(PenStyle::ALL.into_iter().map(Action::PenStyle));
        actions.extend(PenWidth::ALL.into_iter().map(Action::PenWidth));
        actions.extend([SelectMode::Rect, SelectMode::Ellipse, SelectMode::Lasso, SelectMode::SmartLasso].into_iter().map(Action::SelectMode));
        actions.extend([CropShape::Rect, CropShape::Ellipse, CropShape::Lasso].into_iter().map(Action::CropShape));
        actions.extend([
            Layout::Fit, Layout::Justify, Layout::Pack, Layout::Grid, Layout::Row, Layout::Column,
            Layout::Color, Layout::Name, Layout::Path, Layout::Order, Layout::Addition, Layout::Random,
            Layout::Reverse, Layout::Inside, Layout::Left, Layout::Right, Layout::Top, Layout::Bottom,
            Layout::CenterH, Layout::CenterV, Layout::Stack, Layout::DistributeH, Layout::DistributeV,
            Layout::Size, Layout::Width, Layout::Height, Layout::Area, Layout::Scale,
        ].into_iter().map(Action::Arrange));
        actions.extend([
            (-1, 0), (1, 0), (0, -1), (0, 1), (-10, 0), (10, 0), (0, -10), (0, 10),
        ].into_iter().map(|(x, y)| Action::Nudge(x, y)));
        actions
    }

    #[test]
    fn every_action_variant_has_spec_label_and_roundtrip_id() {
        let all = all_actions();
        // Exhaustiveness guard: the compiler forces a new `Action` variant into `variant_index`, and the
        // count below then fails until `all_actions()` holds at least one value of that variant.
        const VARIANTS: usize = 157;
        let variant_index = |a: Action| -> usize {
            match a {
                Action::FocusMode => 0,
                Action::OverlayMode => 1,
                Action::Slideshow => 2,
                Action::NextSlide => 3,
                Action::PreviousSlide => 4,
                Action::SlideshowPlay => 5,
                Action::CanvasGrayscale => 6,
                Action::FlipView => 7,
                Action::LockCamera => 8,
                Action::SnapToGrid => 9,
                Action::ToggleMinimap => 10,
                Action::PixelArtSharp => 11,
                Action::AlwaysOnTop => 12,
                Action::AlwaysOnBottom => 13,
                Action::AlwaysOnTopOf => 14,
                Action::CommandPalette => 15,
                Action::ReleaseImageCache => 16,
                Action::CleanUnusedMedia => 17,
                Action::FitSelection => 18,
                Action::NewBoard => 19,
                Action::NewText => 20,
                Action::OpenLibrary => 21,
                Action::ImportFile => 22,
                Action::ImportMedia => 23,
                Action::AddMediaUrl => 24,
                Action::CaptureRegion => 25,
                Action::ReplaceMedia => 26,
                Action::OpenSourceUrl => 27,
                Action::ToggleMediaPlay => 28,
                Action::OpenPlayer => 29,
                Action::SaveBoardFile => 30,
                Action::ExportPng => 31,
                Action::ExportSvg => 32,
                Action::ExportPur => 33,
                Action::ExportSelection => 34,
                Action::ExportBoardFolder => 35,
                Action::ExportMedia => 36,
                Action::SaveImageAs => 37,
                Action::CopyImage => 38,
                Action::ExportEachImage => 39,
                Action::SaveOriginal => 40,
                Action::SampleBoard => 41,
                Action::CheckUpdates => 42,
                Action::VersionHistory => 43,
                Action::Share => 44,
                Action::LanSync => 45,
                Action::NewTab => 46,
                Action::CloseTab => 47,
                Action::NextTab => 48,
                Action::PrevTab => 49,
                Action::MoveTabToNewWindow => 50,
                Action::Tool(_) => 51,
                Action::ShapeTool(_) => 52,
                Action::DrawMode(_) => 53,
                Action::PenPreset(_) => 54,
                Action::PenStyle(_) => 55,
                Action::PenWidth(_) => 56,
                Action::ToggleAttachInk => 57,
                Action::DetachInk => 58,
                Action::SelectMode(_) => 59,
                Action::CropShape(_) => 60,
                Action::ActualSize => 61,
                Action::FitAll => 62,
                Action::ResetCamera => 63,
                Action::ZoomIn => 64,
                Action::ZoomOut => 65,
                Action::Copy => 66,
                Action::CopyAsImage => 67,
                Action::Cut => 68,
                Action::Paste => 69,
                Action::Group => 70,
                Action::Ungroup => 71,
                Action::Arrange(_) => 72,
                Action::NormalizeFromFirst => 73,
                Action::Nudge(_, _) => 74,
                Action::Duplicate => 75,
                Action::BringToFront => 76,
                Action::BringForward => 77,
                Action::SendBackward => 78,
                Action::SendToBack => 79,
                Action::Delete => 80,
                Action::ToggleLock => 81,
                Action::ToggleGrayscale => 82,
                Action::AutoLevels => 83,
                Action::ResetAdjust => 84,
                Action::AdjustEyedropper => 85,
                Action::EditText => 86,
                Action::ClosePopover => 87,
                Action::OpenSettings => 88,
                Action::OpenShortcuts => 89,
                Action::OpenAbout => 90,
                Action::ClearSelection => 91,
                Action::Undo => 92,
                Action::Redo => 93,
                Action::SelectAll => 94,
                Action::SelectDuplicates => 95,
                Action::FlipHorizontal => 96,
                Action::FlipVertical => 97,
                Action::RotateLeft => 98,
                Action::RotateRight => 99,
                Action::ResetRotation => 100,
                Action::Crop => 101,
                Action::ResetCrop => 102,
                Action::ResetTransform => 103,
                Action::RawSize => 104,
                Action::MatchWidth => 105,
                Action::MatchHeight => 106,
                Action::MatchArea => 107,
                Action::ToggleRatio => 108,
                Action::OpenProperties => 109,
                Action::ToggleLayers => 110,
                Action::OpenComments => 111,
                Action::BoardComments => 112,
                Action::FocusImage => 113,
                Action::FocusNextImage => 114,
                Action::FocusPreviousImage => 115,
                Action::ToggleGrid => 116,
                Action::ParentItems => 117,
                Action::OptimizeCanvas => 118,
                Action::PackAllAndOptimize => 119,
                Action::OpenMostRecent => 120,
                Action::OpenSceneLocation => 121,
                Action::ManageImages => 122,
                Action::RelinkMissingImages => 123,
                Action::TransparentToMouse => 124,
                Action::Maximize => 125,
                Action::Minimize => 126,
                Action::ResizeToSelection => 127,
                Action::LockWindow => 128,
                Action::NewWindow => 129,
                Action::DecreaseAppOpacity => 130,
                Action::IncreaseAppOpacity => 131,
                Action::ThemePreset(_) => 132,
                Action::PenColor => 133,
                Action::SetGrid(_) => 134,
                Action::RenameSelection => 135,
                Action::PrevFrame => 136,
                Action::NextFrame => 137,
                Action::CopyFrame => 138,
                Action::ToggleChecklist => 139,
                Action::CopyTextFormatting => 140,
                Action::PasteTextFormatting => 141,
                Action::ToggleNoteAutoSize => 142,
                Action::ToggleNoteStyle => 143,
                Action::ToggleAttachNote => 144,
                Action::ToggleGroupLock => 145,
                Action::ExportPurLegacy => 146,
                Action::CopyAsFile => 147,
                Action::OpenHelpOverlay => 148,
                Action::OpenLogViewer => 149,
                Action::ExportImagesDialog => 150,
                Action::ExportSceneDialog => 151,
                Action::PinToolbars => 152,
                Action::RenameBoard => 153,
                Action::SaveBoardCopy => 154,
                Action::SaveBoardAs => 155,
                Action::ToggleNumberedList => 156,
            }
        };
        let covered: HashSet<usize> = all.iter().map(|&a| variant_index(a)).collect();
        assert_eq!(covered.len(), VARIANTS, "all_actions() misses an Action variant");
        assert!(covered.iter().all(|&i| i < VARIANTS), "variant_index out of range");
        let all_specs = specs();
        let mut seen_ids = HashSet::new();
        for spec in &all_specs {
            assert!(seen_ids.insert(spec.action.id()), "duplicate spec id: {}", spec.action.id());
        }
        for action in all {
            assert!(
                all_specs.iter().any(|s| s.action == action),
                "{action:?} missing from action::specs()",
            );
            assert!(!label(action).is_empty(), "{action:?} has empty label");
            assert_eq!(from_id(action.id()), Some(action), "from_id roundtrip failed for {action:?}");
        }
    }
}
