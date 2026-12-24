//! Adapter capabilities declared by the hosting shell.
//!
//! Capabilities describe what the shell's adapter can do (local library, file import/export,
//! software updates, LAN sync, desktop window controls, board tabs and tear-off windows, share
//! management, and editing UI), never which OS or browser is running. All flags default to `true`
//! so desktop behaviour is unchanged; shells that render a single board clear `tabs`.

use crate::action::Action;
use crate::tool::Tool;

/// What the hosting shell's adapter supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Local board library (create, browse, switch, recents, templates, version history, clean unused media).
    pub library: bool,
    /// Importing board files, local media files, media URLs, and screen captures.
    pub import: bool,
    /// Saving board files and exporting PNG, SVG, PureRef, bundles, folders, media, or images.
    pub export: bool,
    /// Saving/copying the selected image(s) as edited PNGs and exporting one file per image.
    pub image_export: bool,
    /// The shell can ask for a destination folder before writing several files (desktop).
    pub folder_picker: bool,
    /// Checking for and applying software updates.
    pub updates: bool,
    /// LAN sync discovery and dialog.
    pub lan: bool,
    /// Desktop window controls (overlay mode, always-on-top).
    pub windows: bool,
    /// Board tabs and tear-off windows: tab chrome, tab menu commands and their shortcuts. The web
    /// viewer and browser editor keep one board and leave this off.
    pub tabs: bool,
    /// Opening and managing board sharing (Share dialog, creating links, managing members).
    pub share_manage: bool,
    /// Showing editing tools and edit entries in menus, toolbars and docks.
    pub edit: bool,
    /// Capturing an interactive screen region (`Action::CaptureRegion`).
    pub capture: bool,
    /// Reading raw media blob bytes synchronously inside the core (colour sort, duplicate detection).
    pub media_bytes: bool,
    /// Item and board comments panels (`Action::OpenComments`, `Action::BoardComments`).
    pub comments: bool,
    /// A menu on a drawn shape that turns it into another shape (rectangle, ellipse, star…).
    pub shape_switch: bool,
    /// Table placement tool and inline table editor (`Action::Tool(Tool::Table)`).
    pub tables: bool,
    /// Keyboard shortcuts and About dialogs (`Action::OpenShortcuts`, `Action::OpenAbout`).
    pub help_dialogs: bool,
    /// Core-handled text navigation keys (`Up`/`Down`/`Home`/`End`/`PageUp`/`PageDown`) and
    /// caret-follow camera panning; enabled for the web editor, off on desktop where the native
    /// text widget owns navigation and scrolling.
    pub core_text_nav: bool,
    /// Native OS menu bar (macOS) replaces the in-app hamburger menu button in the top bar.
    pub system_menu: bool,
    /// The shell supports cascading submenus for selection context menus.
    pub item_menu_submenus: bool,
    /// Canvas-first desktop chrome: no floating object bar for images/groups/shapes, no board chip
    /// in the top bar, cascading canvas context menu, plain docked panels.
    pub canvas_first: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self::all()
    }
}

impl Capabilities {
    /// Every capability enabled (the default for desktop shells).
    pub const fn all() -> Self {
        Self {
            library: true,
            import: true,
            export: true,
            image_export: true,
            folder_picker: true,
            updates: true,
            lan: true,
            windows: true,
            tabs: true,
            share_manage: true,
            edit: true,
            capture: true,
            media_bytes: true,
            comments: true,
            shape_switch: false,
            tables: true,
            help_dialogs: true,
            core_text_nav: false,
            system_menu: false,
            item_menu_submenus: false,
            canvas_first: false,
        }
    }

    /// Desktop macOS profile: full desktop capabilities with a native system menu bar.
    pub const fn macos() -> Self {
        Self {
            system_menu: true,
            canvas_first: false,
            ..Self::all()
        }
    }

    /// These capabilities with canvas-first chrome turned on (desktop shell only).
    pub const fn with_canvas_first(self) -> Self {
        Self { canvas_first: true, ..self }
    }

    /// Read-only viewer profile: all adapter capabilities disabled.
    pub const fn viewer() -> Self {
        Self {
            library: false,
            import: false,
            export: false,
            image_export: false,
            folder_picker: false,
            updates: false,
            lan: false,
            windows: false,
            tabs: false,
            share_manage: false,
            edit: false,
            capture: false,
            media_bytes: false,
            comments: false,
            shape_switch: false,
            tables: false,
            help_dialogs: false,
            core_text_nav: false,
            system_menu: false,
            item_menu_submenus: false,
            canvas_first: false,
        }
    }

    /// Browser editor profile (spec 6.2): editing and media import enabled, desktop-only adapters disabled.
    pub const fn web_editor() -> Self {
        Self {
            library: false,
            import: true,
            export: false,
            image_export: true,
            folder_picker: false,
            updates: false,
            lan: false,
            windows: false,
            tabs: false,
            share_manage: false,
            edit: true,
            capture: false,
            media_bytes: false,
            comments: false,
            shape_switch: false,
            tables: false,
            help_dialogs: false,
            core_text_nav: true,
            system_menu: false,
            item_menu_submenus: true,
            canvas_first: false,
        }
    }

    /// A board inside another app's page: the browser editor without the menus of a board of its own.
    pub const fn embed_editor() -> Self {
        Self { comments: false, shape_switch: true, ..Self::web_editor() }
    }

    /// Browser commenter profile: read-only canvas with item and board comments enabled.
    pub const fn web_commenter() -> Self {
        Self {
            comments: true,
            ..Self::viewer()
        }
    }

    /// Whether `action` is supported under these capabilities.
    pub const fn allows(self, action: Action) -> bool {
        match action {
            // Canvas-first desktop chrome
            Action::RenameBoard => self.canvas_first && self.edit,

            // Library
            Action::NewBoard
            | Action::OpenLibrary
            | Action::VersionHistory
            | Action::CleanUnusedMedia => self.library,

            // Import
            Action::ImportFile
            | Action::OpenMostRecent
            | Action::OpenSceneLocation => self.import && self.library,
            Action::CaptureRegion => self.capture && self.import && self.edit,
            Action::ImportMedia
            | Action::AddMediaUrl
            | Action::ReplaceMedia => self.import && self.edit,

            // Export
            Action::SaveBoardFile
            | Action::SaveBoardCopy
            | Action::SaveBoardAs
            | Action::ExportPng
            | Action::ExportSvg
            | Action::ExportPur
            | Action::ExportSelection
            | Action::ExportBoardFolder
            | Action::ExportMedia => self.export,

            // Edited image PNGs stay available in the browser (downloads), unlike board/vector export.
            Action::SaveImageAs
            | Action::CopyImage
            | Action::SaveOriginal
            | Action::ExportEachImage => self.image_export,

            // Updates
            Action::CheckUpdates => self.updates,

            // LAN sync
            Action::LanSync => self.lan,

            // Desktop window modes
            Action::OverlayMode
            | Action::AlwaysOnTop
            | Action::AlwaysOnBottom
            | Action::AlwaysOnTopOf
            | Action::TransparentToMouse
            | Action::Maximize
            | Action::Minimize
            | Action::ResizeToSelection
            | Action::LockWindow
            | Action::NewWindow
            | Action::DecreaseAppOpacity
            | Action::IncreaseAppOpacity => self.windows,

            // Board tabs and tear-off windows
            Action::NewTab
            | Action::CloseTab
            | Action::NextTab
            | Action::PrevTab
            | Action::MoveTabToNewWindow => self.tabs,

            // Share management
            Action::Share => self.share_manage,

            // Navigation tools stay available; placement/editing tools require `edit` (with an extra gate for table).
            Action::Tool(Tool::Select | Tool::Hand) => true,
            Action::Tool(Tool::Table) => self.edit && self.tables,
            Action::NewText | Action::Tool(_) | Action::ShapeTool(_) | Action::DrawMode(_)
            | Action::PenPreset(_) | Action::PenStyle(_) | Action::PenWidth(_) | Action::PenColor
            | Action::ToggleAttachInk | Action::DetachInk => self.edit,
            // Image adjustment can obtain pixel data through the shell when needed.
            Action::AutoLevels | Action::AdjustEyedropper | Action::ResetAdjust => self.edit,
            // Choosing a marquee is a non-mutating view action; Smart Lasso stays disabled by `action::enabled`.
            Action::SelectMode(_) => true,

            // Actions that require synchronous blob byte access in the core.
            Action::Arrange(crate::arrange::Layout::Color)
            | Action::SelectDuplicates => self.edit && self.media_bytes,

            // Sample board populates a local starter board.
            Action::SampleBoard => self.edit && self.library,

            // Comments panels.
            Action::OpenComments | Action::BoardComments => self.comments,

            // Help dialogs (Shortcuts, About).
            Action::OpenShortcuts | Action::OpenAbout => self.help_dialogs,

            // Editing actions
            Action::SnapToGrid
            | Action::PixelArtSharp
            | Action::Copy
            | Action::CopyAsImage
            | Action::Cut
            | Action::Paste
            | Action::Group
            | Action::Ungroup
            | Action::Arrange(_)
            | Action::NormalizeFromFirst
            | Action::Nudge(_, _)
            | Action::Duplicate
            | Action::BringToFront
            | Action::BringForward
            | Action::SendBackward
            | Action::SendToBack
            | Action::Delete
            | Action::ToggleLock
            | Action::ToggleGrayscale
            | Action::EditText
            | Action::Undo
            | Action::Redo
            | Action::SelectAll
            | Action::FlipHorizontal
            | Action::FlipVertical
            | Action::RotateLeft
            | Action::RotateRight
            | Action::ResetRotation
            | Action::Crop
            | Action::ResetCrop
            | Action::CropShape(_)
            | Action::ResetTransform
            | Action::RawSize
            | Action::MatchWidth
            | Action::MatchHeight
            | Action::MatchArea
            | Action::ToggleRatio
            | Action::OpenProperties
            | Action::ToggleLayers
            | Action::ParentItems
            | Action::OptimizeCanvas
            | Action::PackAllAndOptimize
            | Action::ManageImages
            | Action::RelinkMissingImages
            | Action::RenameSelection
            | Action::ToggleChecklist
            | Action::ToggleNumberedList
            | Action::CopyTextFormatting
            | Action::PasteTextFormatting
            | Action::ToggleNoteAutoSize
            | Action::ToggleNoteStyle
            | Action::ToggleAttachNote
            | Action::ToggleGroupLock => self.edit,

            // v2 export dialogs: images export as browser downloads too; scene/1.x files and file clipboards are desktop.
            Action::ExportImagesDialog | Action::CopyFrame => self.image_export,
            Action::ExportSceneDialog | Action::ExportPurLegacy | Action::CopyAsFile => self.export,
            Action::OpenLogViewer => self.help_dialogs && self.library,

            // View, navigation, playback and settings actions are always available.
            Action::FocusMode
            | Action::Slideshow
            | Action::NextSlide
            | Action::PreviousSlide
            | Action::SlideshowPlay
            | Action::CanvasGrayscale
            | Action::FlipView
            | Action::LockCamera
            | Action::ToggleMinimap
            | Action::PinToolbars
            | Action::ReleaseImageCache
            | Action::FitSelection
            | Action::FocusImage
            | Action::FocusNextImage
            | Action::FocusPreviousImage
            | Action::ToggleGrid
            | Action::SetGrid(_)
            | Action::PrevFrame
            | Action::NextFrame
            | Action::OpenHelpOverlay
            | Action::ThemePreset(_)
            | Action::ActualSize
            | Action::FitAll
            | Action::ResetCamera
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::OpenSourceUrl
            | Action::ToggleMediaPlay
            | Action::OpenPlayer
            | Action::ClosePopover
            | Action::ClearSelection
            | Action::OpenSettings
            | Action::CommandPalette => true,
        }
    }
}
