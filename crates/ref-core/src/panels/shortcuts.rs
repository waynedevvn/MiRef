//! The Keyboard shortcuts sheet (`04-shortcuts`) with live recording, conflict resolution, and JSON import/export.
use crate::i18n::{tr, tr_str, trf};
use crate::action::{self, Action};
use crate::keys::{self, Chord, KeyToken};
use crate::settings;
use crate::theme;
use crate::tool::Tool;
use crate::nav::{MouseAction, MouseBindings, MOUSE_ACTIONS};
use crate::ui::{ButtonKind, Choice, Node, Panel, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect, Platform};

/// Pending conflict resolution after recording a chord already assigned to another action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    /// Action currently being edited.
    pub target: Action,
    /// Normalized chord spec that conflicted.
    pub spec: String,
    /// Existing action currently bound to that chord.
    pub other: Action,
}

/// Transient editing state for the Keyboard shortcuts dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct State {
    /// Action currently recording a new key chord, if any.
    pub recording: Option<Action>,
    /// Pending conflict awaiting Replace / Cancel confirmation.
    pub conflict: Option<Conflict>,
    /// Inline validation error for the active row (e.g. reserved OS key).
    pub row_error: Option<(Action, String)>,
    /// Inline status message from the latest shortcuts import.
    pub import_notice: Option<(String, bool)>,
    /// Mouse controls tab is showing (Keyboard tab otherwise).
    pub mouse_tab: bool,
    /// Inline error of a mouse binding field (`action`, message).
    pub mouse_error: Option<(MouseAction, String)>,
    /// Mouse action waiting for its next button press (click-to-record, `Core::record_mouse_press`).
    pub mouse_recording: Option<MouseAction>,
}

impl State {
    pub(crate) fn clear(&mut self) {
        self.recording = None;
        self.mouse_recording = None;
        self.conflict = None;
        self.row_error = None;
        self.import_notice = None;
        self.mouse_tab = false;
        self.mouse_error = None;
    }
}

fn text_setting(core: &Core, key: &str) -> String {
    match core.settings.get(key) {
        Some(settings::Value::Text(text)) => text.clone(),
        _ => String::new(),
    }
}

/// User mouse bindings from the `mouseBindings` setting.
pub fn mouse_bindings(core: &Core) -> MouseBindings {
    MouseBindings::from_json(&text_setting(core, "mouseBindings"))
}

/// Actions marked Global (system-wide) in the `globalShortcuts` setting.
pub fn global_actions(core: &Core) -> Vec<Action> {
    cut!();
    serde_json::from_str::<Vec<String>>(&text_setting(core, "globalShortcuts"))
        .unwrap_or_default()
        .iter()
        .filter_map(|id| action::from_id(id))
        .collect()
}

/// System-wide hotkeys to register: each Global action with its primary effective chord.
pub fn global_hotkeys(core: &Core) -> Vec<(Action, String)> {
    cut!();
    global_actions(core)
        .into_iter()
        .filter_map(|a| keys::effective_specs(a, core.settings.shortcuts()).into_iter().next().map(|spec| (a, spec)))
        .collect()
}

/// Persist one JSON text setting.
fn save_text(core: &mut Core, key: &str, json: String) -> Vec<Effect> {
    match settings::save_key(&*core.store, &mut core.settings, key, settings::Value::Text(json)) {
        Ok(()) => vec![Effect::SettingsChanged, Effect::View],
        Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
    }
}

fn save_globals(core: &mut Core, list: &[Action]) -> Vec<Effect> {
    let ids: Vec<&str> = list.iter().map(|a| a.id()).collect();
    let mut effects = save_text(core, "globalShortcuts", serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into()));
    if core.caps.windows {
        effects.push(Effect::SyncGlobalHotkeys(global_hotkeys(core)));
    }
    effects
}

/// Export keyboard overrides, mouse bindings and Global flags as one JSON file (`#159,164`).
pub fn export_all(core: &Core) -> String {
    let doc = serde_json::json!({
        "keys": core.settings.shortcuts(),
        "mouse": mouse_bindings(core).overrides,
        "global": global_actions(core).iter().map(|a| a.id()).collect::<Vec<_>>(),
    });
    serde_json::to_string_pretty(&doc).expect("shortcuts export serializes")
}

#[derive(Clone, Copy)]
enum EntryKind {
    Action(Action),
    Hint(&'static [KeyToken], &'static [KeyToken]),
}

#[derive(Clone, Copy)]
struct DialogEntry {
    label: &'static str,
    kind: EntryKind,
}

#[derive(Clone, Copy)]
struct DialogSection {
    id: &'static str,
    column: usize,
    title: &'static str,
    entries: &'static [DialogEntry],
}

fn sections() -> &'static [DialogSection] {
    use EntryKind::{Action as A, Hint as H};
    use KeyToken::{Key as K, Sep as S};
    static SECTIONS: &[DialogSection] = &[
        DialogSection {
            id: "canvas",
            column: 0,
            title: "Canvas & navigation",
            entries: &[
                DialogEntry {
                    label: "Move window",
                    kind: H(&[K("Right drag")], &[K("Right drag")]),
                },
                DialogEntry {
                    label: "Open context menu",
                    kind: H(&[K("Right click")], &[K("Right click")]),
                },
                DialogEntry {
                    label: "Select / marquee",
                    kind: H(&[K("Left click / drag")], &[K("Left click / drag")]),
                },
                DialogEntry {
                    label: "Zoom at cursor",
                    kind: H(&[K("Wheel"), S("/"), K("Pinch")], &[K("Wheel"), S("/"), K("Pinch")]),
                },
                DialogEntry {
                    label: "Pan canvas",
                    kind: H(&[K("Middle"), S("/"), K("⌥"), S("+"), K("Drag")], &[K("Middle"), S("/"), K("Alt"), S("+"), K("Drag")]),
                },
                DialogEntry {
                    label: "Pan with wheel",
                    kind: H(&[K("⇧"), S("+"), K("Wheel")], &[K("Shift"), S("+"), K("Wheel")]),
                },
                DialogEntry {
                    label: "Rotate / snapped 15°",
                    kind: H(&[K("LMB+⌘"), S("/"), K("LMB+⇧⌘")], &[K("LMB+Ctrl"), S("/"), K("LMB+Ctrl+Shift")]),
                },
                DialogEntry {
                    label: "Straight line (Draw tool)",
                    kind: H(&[K("⇧"), S("+"), K("Drag")], &[K("Shift"), S("+"), K("Drag")]),
                },
                DialogEntry { label: "Focus image", kind: A(Action::FocusImage) },
                DialogEntry { label: "Focus next image", kind: A(Action::FocusNextImage) },
                DialogEntry { label: "Focus previous image", kind: A(Action::FocusPreviousImage) },
                DialogEntry { label: "Focus canvas / fit all", kind: A(Action::FitAll) },
                DialogEntry { label: "Fit selection or board", kind: A(Action::FitSelection) },
                DialogEntry { label: "Reset camera zoom (100%)", kind: A(Action::ActualSize) },
                DialogEntry { label: "Reset camera", kind: A(Action::ResetCamera) },
                DialogEntry { label: "Zoom in", kind: A(Action::ZoomIn) },
                DialogEntry { label: "Zoom out", kind: A(Action::ZoomOut) },
                DialogEntry { label: "Nudge left", kind: A(Action::Nudge(-1, 0)) },
                DialogEntry { label: "Nudge right", kind: A(Action::Nudge(1, 0)) },
                DialogEntry { label: "Nudge up", kind: A(Action::Nudge(0, -1)) },
                DialogEntry { label: "Nudge down", kind: A(Action::Nudge(0, 1)) },
                DialogEntry { label: "Nudge left 10 px", kind: A(Action::Nudge(-10, 0)) },
                DialogEntry { label: "Nudge right 10 px", kind: A(Action::Nudge(10, 0)) },
                DialogEntry { label: "Nudge up 10 px", kind: A(Action::Nudge(0, -10)) },
                DialogEntry { label: "Nudge down 10 px", kind: A(Action::Nudge(0, 10)) },
            ],
        },
        DialogSection {
            id: "modes",
            column: 0,
            title: "Modes & panels",
            entries: &[
                DialogEntry { label: "Command palette", kind: A(Action::CommandPalette) },
                DialogEntry { label: "Focus mode", kind: A(Action::FocusMode) },
                DialogEntry { label: "Pin UI", kind: A(Action::PinToolbars) },
                DialogEntry { label: "Next tab", kind: A(Action::NextTab) },
                DialogEntry { label: "Previous tab", kind: A(Action::PrevTab) },
                DialogEntry { label: "Overlay mode (assets only)", kind: A(Action::OverlayMode) },
                DialogEntry { label: "Slideshow", kind: A(Action::Slideshow) },
                DialogEntry {
                    label: "Slideshow next / prev / play",
                    kind: H(&[K("→"), S("/"), K("←"), S("/"), K("Space")], &[K("→"), S("/"), K("←"), S("/"), K("Space")]),
                },
                DialogEntry { label: "Toggle grid", kind: A(Action::ToggleGrid) },
                DialogEntry { label: "Grid: none", kind: A(Action::SetGrid(crate::action::GridMode::None)) },
                DialogEntry { label: "Grid: dots", kind: A(Action::SetGrid(crate::action::GridMode::Dots)) },
                DialogEntry { label: "Grid: lines", kind: A(Action::SetGrid(crate::action::GridMode::Lines)) },
                DialogEntry { label: "Layers & pages", kind: A(Action::ToggleLayers) },
                DialogEntry { label: "Show minimap", kind: A(Action::ToggleMinimap) },
                DialogEntry { label: "Canvas grayscale", kind: A(Action::CanvasGrayscale) },
                DialogEntry { label: "Flip view horizontally", kind: A(Action::FlipView) },
                DialogEntry { label: "Lock canvas camera", kind: A(Action::LockCamera) },
                DialogEntry { label: "Snap to grid", kind: A(Action::SnapToGrid) },
                DialogEntry { label: "Transparent to mouse", kind: A(Action::TransparentToMouse) },
                DialogEntry { label: "Always on top", kind: A(Action::AlwaysOnTop) },
                DialogEntry { label: "Always on bottom", kind: A(Action::AlwaysOnBottom) },
                DialogEntry { label: "Always on top of…", kind: A(Action::AlwaysOnTopOf) },
                DialogEntry { label: "Maximize window", kind: A(Action::Maximize) },
                DialogEntry { label: "Minimize window", kind: A(Action::Minimize) },
                DialogEntry { label: "Resize to selection", kind: A(Action::ResizeToSelection) },
                DialogEntry { label: "Lock window", kind: A(Action::LockWindow) },
                DialogEntry {
                    label: "Lock window note",
                    kind: H(&[K("Unbound — ⌘W closes tab")], &[K("Unbound — Ctrl+W closes tab")]),
                },
                DialogEntry { label: "Theme preset: Dark", kind: A(Action::ThemePreset(crate::action::ThemePreset::Dark)) },
                DialogEntry { label: "Theme preset: Light", kind: A(Action::ThemePreset(crate::action::ThemePreset::Light)) },
                DialogEntry { label: "Theme preset: Glass", kind: A(Action::ThemePreset(crate::action::ThemePreset::Glass)) },
                DialogEntry { label: "Decrease application opacity", kind: A(Action::DecreaseAppOpacity) },
                DialogEntry { label: "Increase application opacity", kind: A(Action::IncreaseAppOpacity) },
                DialogEntry { label: "Properties", kind: A(Action::OpenProperties) },
                DialogEntry { label: "Board comments", kind: A(Action::BoardComments) },
                DialogEntry { label: "Keyboard shortcuts", kind: A(Action::OpenShortcuts) },
                DialogEntry { label: "Help overlay", kind: A(Action::OpenHelpOverlay) },
                DialogEntry { label: "Close menu", kind: A(Action::ClosePopover) },
                DialogEntry { label: "Clear selection", kind: A(Action::ClearSelection) },
            ],
        },
        DialogSection {
            id: "files",
            column: 1,
            title: "Files & boards",
            entries: &[
                DialogEntry { label: "New text", kind: A(Action::NewText) },
                DialogEntry { label: "New board", kind: A(Action::NewBoard) },
                DialogEntry { label: "Rename board…", kind: A(Action::RenameBoard) },
                DialogEntry { label: "New tab", kind: A(Action::NewTab) },
                DialogEntry { label: "New window", kind: A(Action::NewWindow) },
                DialogEntry { label: "Close tab", kind: A(Action::CloseTab) },
                DialogEntry {
                    label: "Close / Quit",
                    kind: H(&[K("⌘Q")], &[K("Ctrl+Q")]),
                },
                DialogEntry { label: "Move tab to new window", kind: A(Action::MoveTabToNewWindow) },
                DialogEntry { label: "Open board", kind: A(Action::ImportFile) },
                DialogEntry { label: "Open images", kind: A(Action::ImportMedia) },
                DialogEntry { label: "Add media URL…", kind: A(Action::AddMediaUrl) },
                DialogEntry { label: "Replace media…", kind: A(Action::ReplaceMedia) },
                DialogEntry { label: "Open most recent", kind: A(Action::OpenMostRecent) },
                DialogEntry { label: "Open scene location", kind: A(Action::OpenSceneLocation) },
                DialogEntry { label: "Open source URL", kind: A(Action::OpenSourceUrl) },
                DialogEntry { label: "Your boards", kind: A(Action::OpenLibrary) },
                DialogEntry { label: "Save board file", kind: A(Action::SaveBoardFile) },
                DialogEntry { label: "Save As…", kind: A(Action::SaveBoardAs) },
                DialogEntry { label: "Save a copy (.mir)", kind: A(Action::SaveBoardCopy) },
                DialogEntry { label: "Save image as…", kind: A(Action::SaveImageAs) },
                DialogEntry { label: "Save original…", kind: A(Action::SaveOriginal) },
                DialogEntry { label: "Export PNG", kind: A(Action::ExportPng) },
                DialogEntry { label: "Export SVG…", kind: A(Action::ExportSvg) },
                DialogEntry { label: "Export PureRef (.pur)…", kind: A(Action::ExportPur) },
                DialogEntry { label: "Export PureRef 1.x scene…", kind: A(Action::ExportPurLegacy) },
                DialogEntry { label: "Export board folder…", kind: A(Action::ExportBoardFolder) },
                DialogEntry { label: "Export scene…", kind: A(Action::ExportSceneDialog) },
                DialogEntry { label: "Export images…", kind: A(Action::ExportImagesDialog) },
                DialogEntry { label: "Export selection (.mir)", kind: A(Action::ExportSelection) },
                DialogEntry { label: "Export all original media", kind: A(Action::ExportMedia) },
                DialogEntry { label: "Export selected images", kind: A(Action::ExportEachImage) },
                DialogEntry { label: "Optimize canvas", kind: A(Action::OptimizeCanvas) },
                DialogEntry { label: "Pack all and optimize", kind: A(Action::PackAllAndOptimize) },
                DialogEntry { label: "Release image cache", kind: A(Action::ReleaseImageCache) },
                DialogEntry { label: "Clean up unused media", kind: A(Action::CleanUnusedMedia) },
                DialogEntry { label: "Manage images", kind: A(Action::ManageImages) },
                DialogEntry { label: "Relink missing images", kind: A(Action::RelinkMissingImages) },
                DialogEntry { label: "Capture screen region", kind: A(Action::CaptureRegion) },
                DialogEntry { label: "Version history", kind: A(Action::VersionHistory) },
                DialogEntry { label: "Share", kind: A(Action::Share) },
                DialogEntry { label: "Join a board…", kind: A(Action::LanSync) },
                DialogEntry { label: "Settings", kind: A(Action::OpenSettings) },
            ],
        },
        DialogSection {
            id: "edit",
            column: 1,
            title: "Edit & transform",
            entries: &[
                DialogEntry { label: "Undo", kind: A(Action::Undo) },
                DialogEntry { label: "Redo", kind: A(Action::Redo) },
                DialogEntry { label: "Cut", kind: A(Action::Cut) },
                DialogEntry { label: "Copy", kind: A(Action::Copy) },
                DialogEntry { label: "Copy as image", kind: A(Action::CopyAsImage) },
                DialogEntry { label: "Copy image", kind: A(Action::CopyImage) },
                DialogEntry { label: "Copy as file", kind: A(Action::CopyAsFile) },
                DialogEntry { label: "Paste", kind: A(Action::Paste) },
                DialogEntry { label: "Duplicate", kind: A(Action::Duplicate) },
                DialogEntry { label: "Select all", kind: A(Action::SelectAll) },
                DialogEntry { label: "Select duplicates", kind: A(Action::SelectDuplicates) },
                DialogEntry { label: "Rename…", kind: A(Action::RenameSelection) },
                DialogEntry { label: "Group", kind: A(Action::Group) },
                DialogEntry { label: "Ungroup", kind: A(Action::Ungroup) },
                DialogEntry { label: "Lock group", kind: A(Action::ToggleGroupLock) },
                DialogEntry { label: "Parent items", kind: A(Action::ParentItems) },
                DialogEntry { label: "Attach to image", kind: A(Action::ToggleAttachInk) },
                DialogEntry { label: "Detach from image", kind: A(Action::DetachInk) },
                DialogEntry { label: "Attach note", kind: A(Action::ToggleAttachNote) },
                DialogEntry { label: "Send to front", kind: A(Action::BringToFront) },
                DialogEntry { label: "Bring forward", kind: A(Action::BringForward) },
                DialogEntry { label: "Send backward", kind: A(Action::SendBackward) },
                DialogEntry { label: "Send to back", kind: A(Action::SendToBack) },
                DialogEntry { label: "Comments & highlights", kind: A(Action::OpenComments) },
                DialogEntry { label: "Lock / unlock", kind: A(Action::ToggleLock) },
                DialogEntry { label: "Toggle grayscale", kind: A(Action::ToggleGrayscale) },
                DialogEntry { label: "Pixel-art sharp", kind: A(Action::PixelArtSharp) },
                DialogEntry { label: "Auto Levels", kind: A(Action::AutoLevels) },
                DialogEntry { label: "Reset adjustments", kind: A(Action::ResetAdjust) },
                DialogEntry { label: "White balance eyedropper", kind: A(Action::AdjustEyedropper) },
                DialogEntry { label: "Flip horizontally", kind: A(Action::FlipHorizontal) },
                DialogEntry { label: "Flip vertically", kind: A(Action::FlipVertical) },
                DialogEntry { label: "Rotate 90° left", kind: A(Action::RotateLeft) },
                DialogEntry { label: "Rotate 90° right", kind: A(Action::RotateRight) },
                DialogEntry { label: "Reset rotation", kind: A(Action::ResetRotation) },
                DialogEntry { label: "Reset to raw size", kind: A(Action::RawSize) },
                DialogEntry { label: "Keep aspect ratio", kind: A(Action::ToggleRatio) },
                DialogEntry { label: "Match width", kind: A(Action::MatchWidth) },
                DialogEntry { label: "Match height", kind: A(Action::MatchHeight) },
                DialogEntry { label: "Match area", kind: A(Action::MatchArea) },
                DialogEntry { label: "Crop image", kind: A(Action::Crop) },
                DialogEntry { label: "Reset crop", kind: A(Action::ResetCrop) },
                DialogEntry { label: "Rectangle crop", kind: A(Action::CropShape(ref_editor::CropShape::Rect)) },
                DialogEntry { label: "Ellipse crop", kind: A(Action::CropShape(ref_editor::CropShape::Ellipse)) },
                DialogEntry { label: "Lasso crop", kind: A(Action::CropShape(ref_editor::CropShape::Lasso)) },
                DialogEntry { label: "Reset transform", kind: A(Action::ResetTransform) },
            ],
        },
        DialogSection {
            id: "organize",
            column: 2,
            title: "Organize & arrange",
            entries: &[
                DialogEntry { label: "Smart fit", kind: A(Action::Arrange(crate::arrange::Layout::Fit)) },
                DialogEntry { label: "Justified rows", kind: A(Action::Arrange(crate::arrange::Layout::Justify)) },
                DialogEntry { label: "Pack selection", kind: A(Action::Arrange(crate::arrange::Layout::Pack)) },
                DialogEntry { label: "Stack", kind: A(Action::Arrange(crate::arrange::Layout::Stack)) },
                DialogEntry { label: "Grid", kind: A(Action::Arrange(crate::arrange::Layout::Grid)) },
                DialogEntry { label: "Row", kind: A(Action::Arrange(crate::arrange::Layout::Row)) },
                DialogEntry { label: "Column", kind: A(Action::Arrange(crate::arrange::Layout::Column)) },
                DialogEntry { label: "Inside frame", kind: A(Action::Arrange(crate::arrange::Layout::Inside)) },
                DialogEntry { label: "Sort by colour", kind: A(Action::Arrange(crate::arrange::Layout::Color)) },
                DialogEntry { label: "Sort by name", kind: A(Action::Arrange(crate::arrange::Layout::Name)) },
                DialogEntry { label: "Sort by path", kind: A(Action::Arrange(crate::arrange::Layout::Path)) },
                DialogEntry { label: "Sort by order", kind: A(Action::Arrange(crate::arrange::Layout::Order)) },
                DialogEntry { label: "Sort by date added", kind: A(Action::Arrange(crate::arrange::Layout::Addition)) },
                DialogEntry { label: "Shuffle", kind: A(Action::Arrange(crate::arrange::Layout::Random)) },
                DialogEntry { label: "Reverse order", kind: A(Action::Arrange(crate::arrange::Layout::Reverse)) },
                DialogEntry { label: "Align left", kind: A(Action::Arrange(crate::arrange::Layout::Left)) },
                DialogEntry { label: "Align right", kind: A(Action::Arrange(crate::arrange::Layout::Right)) },
                DialogEntry { label: "Align top", kind: A(Action::Arrange(crate::arrange::Layout::Top)) },
                DialogEntry { label: "Align bottom", kind: A(Action::Arrange(crate::arrange::Layout::Bottom)) },
                DialogEntry { label: "Centre horizontally", kind: A(Action::Arrange(crate::arrange::Layout::CenterH)) },
                DialogEntry { label: "Centre vertically", kind: A(Action::Arrange(crate::arrange::Layout::CenterV)) },
                DialogEntry { label: "Distribute horizontally", kind: A(Action::Arrange(crate::arrange::Layout::DistributeH)) },
                DialogEntry { label: "Distribute vertically", kind: A(Action::Arrange(crate::arrange::Layout::DistributeV)) },
                DialogEntry { label: "Equal height", kind: A(Action::Arrange(crate::arrange::Layout::Height)) },
                DialogEntry { label: "Equal width", kind: A(Action::Arrange(crate::arrange::Layout::Width)) },
                DialogEntry { label: "Equal size", kind: A(Action::Arrange(crate::arrange::Layout::Size)) },
                DialogEntry { label: "Equal area", kind: A(Action::Arrange(crate::arrange::Layout::Area)) },
                DialogEntry { label: "Equal scale", kind: A(Action::Arrange(crate::arrange::Layout::Scale)) },
                DialogEntry { label: "Normalize from first", kind: A(Action::NormalizeFromFirst) },
            ],
        },
        DialogSection {
            id: "tools",
            column: 2,
            title: "Tools",
            entries: &[
                DialogEntry { label: "Select", kind: A(Action::Tool(Tool::Select)) },
                DialogEntry { label: "Rectangle select", kind: A(Action::SelectMode(crate::tool::SelectMode::Rect)) },
                DialogEntry { label: "Ellipse select", kind: A(Action::SelectMode(crate::tool::SelectMode::Ellipse)) },
                DialogEntry { label: "Lasso select", kind: A(Action::SelectMode(crate::tool::SelectMode::Lasso)) },
                DialogEntry { label: "Hand (pan)", kind: A(Action::Tool(Tool::Hand)) },
                DialogEntry { label: "Text", kind: A(Action::Tool(Tool::Text)) },
                DialogEntry { label: "Sticky note", kind: A(Action::Tool(Tool::Note)) },
                DialogEntry { label: "Colour swatch", kind: A(Action::Tool(Tool::Swatch)) },
                DialogEntry { label: "Tag chip", kind: A(Action::Tool(Tool::Chip)) },
                DialogEntry { label: "Table", kind: A(Action::Tool(Tool::Table)) },
                DialogEntry { label: "Reaction sticker", kind: A(Action::Tool(Tool::Sticker)) },
                DialogEntry { label: "Rectangle", kind: A(Action::Tool(Tool::Rectangle)) },
                DialogEntry { label: "Ellipse", kind: A(Action::Tool(Tool::Ellipse)) },
                DialogEntry { label: "Draw", kind: A(Action::Tool(Tool::Draw)) },
                DialogEntry { label: "Pen color", kind: A(Action::PenColor) },
                DialogEntry { label: "Pen", kind: A(Action::DrawMode(crate::tool::DrawMode::Pen)) },
                DialogEntry { label: "Sketch", kind: A(Action::DrawMode(crate::tool::DrawMode::Sketch)) },
                DialogEntry { label: "Highlighter", kind: A(Action::DrawMode(crate::tool::DrawMode::Highlighter)) },
                DialogEntry { label: "Eraser", kind: A(Action::DrawMode(crate::tool::DrawMode::Eraser)) },
                DialogEntry { label: "Line", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Line)) },
                DialogEntry { label: "Arrow", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Arrow)) },
                DialogEntry { label: "Draw rectangle", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Rectangle)) },
                DialogEntry { label: "Rounded rectangle", kind: A(Action::ShapeTool(crate::tool::ShapeTool::RoundedRect)) },
                DialogEntry { label: "Draw ellipse", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Ellipse)) },
                DialogEntry { label: "Speech bubble", kind: A(Action::ShapeTool(crate::tool::ShapeTool::SpeechBubble)) },
                DialogEntry { label: "Star", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Star)) },
                DialogEntry { label: "Polygon", kind: A(Action::ShapeTool(crate::tool::ShapeTool::Polygon)) },
                DialogEntry { label: "Solid pen", kind: A(Action::PenStyle(crate::tool::PenStyle::Solid)) },
                DialogEntry { label: "Dotted pen", kind: A(Action::PenStyle(crate::tool::PenStyle::Dotted)) },
                DialogEntry { label: "Arrow pen", kind: A(Action::PenStyle(crate::tool::PenStyle::Arrow)) },
                DialogEntry { label: "Fine liner", kind: A(Action::PenPreset(crate::ink::PenPreset::FineLiner)) },
                DialogEntry { label: "Brush", kind: A(Action::PenPreset(crate::ink::PenPreset::Brush)) },
                DialogEntry { label: "Marker", kind: A(Action::PenPreset(crate::ink::PenPreset::Marker)) },
                DialogEntry { label: "Small pen", kind: A(Action::PenWidth(crate::tool::PenWidth::Small)) },
                DialogEntry { label: "Medium pen", kind: A(Action::PenWidth(crate::tool::PenWidth::Medium)) },
                DialogEntry { label: "Large pen", kind: A(Action::PenWidth(crate::tool::PenWidth::Large)) },
                DialogEntry { label: "Connector", kind: A(Action::Tool(Tool::Connector)) },
                DialogEntry { label: "Frame", kind: A(Action::Tool(Tool::Frame)) },
                DialogEntry { label: "Page", kind: A(Action::Tool(Tool::Page)) },
                DialogEntry { label: "Eyedropper", kind: A(Action::Tool(Tool::Eyedropper)) },
            ],
        },
        DialogSection {
            id: "components",
            column: 2,
            title: "Components",
            entries: &[
                DialogEntry { label: "Edit component", kind: A(Action::EditText) },
                DialogEntry {
                    label: "Note formatting (B/I/U/S/Link)",
                    kind: H(&[K("⌘B"), K("I"), K("U"), K("⌥⇧S"), K("⌘K")], &[K("Ctrl+B"), K("I"), K("U"), K("Alt+Shift+S"), K("Ctrl+K")]),
                },
                DialogEntry {
                    label: "Note align (L/C/R/J)",
                    kind: H(&[K("⇧⌘L"), K("E"), K("R"), K("J")], &[K("Ctrl+Shift+L"), K("E"), K("R"), K("J")]),
                },
                DialogEntry {
                    label: "Note font size / font",
                    kind: H(&[K("⇧⌘."), K("⇧⌘,"), S("/"), K("⌥⌘."), K("⌥⌘,")], &[K("Ctrl+Shift+."), K("Ctrl+Shift+,"), S("/"), K("Ctrl+Alt+."), K("Ctrl+Alt+,")]),
                },
                DialogEntry {
                    label: "Note indent / outdent / paste plain",
                    kind: H(&[K("⌘⇥"), K("⇧⌘⇥"), S("/"), K("⇧⌘V")], &[K("Ctrl+Tab"), K("Ctrl+Shift+Tab"), S("/"), K("Ctrl+Shift+V")]),
                },
                DialogEntry {
                    label: "Note checklist / bulleted / numbered list",
                    kind: H(&[K("⇧⌘C"), S("/"), K("⇧⌘B"), S("/"), K("⇧⌘N")], &[K("Ctrl+Shift+C"), S("/"), K("Ctrl+Shift+B"), S("/"), K("Ctrl+Shift+N")]),
                },
                DialogEntry {
                    label: "Note highlight / style",
                    kind: H(&[K("⇧⌘H"), S("/"), K("⇧⌘Y")], &[K("Ctrl+Shift+H"), S("/"), K("Ctrl+Shift+Y")]),
                },
                DialogEntry {
                    label: "Note auto-size",
                    kind: H(&[K("⇧⌘A")], &[K("Ctrl+Shift+A")]),
                },
                DialogEntry {
                    label: "Note copy / paste formatting",
                    kind: H(&[K("⌥⇧C"), S("/"), K("⌥⇧V")], &[K("Alt+Shift+C"), S("/"), K("Alt+Shift+V")]),
                },
                DialogEntry {
                    label: "Note clear formatting",
                    kind: H(&[K("⌘\\")], &[K("Ctrl+\\")]),
                },
                DialogEntry { label: "Play / pause media", kind: A(Action::ToggleMediaPlay) },
                DialogEntry { label: "Open media player", kind: A(Action::OpenPlayer) },
                DialogEntry { label: "Previous frame", kind: A(Action::PrevFrame) },
                DialogEntry { label: "Next frame", kind: A(Action::NextFrame) },
                DialogEntry { label: "Copy frame", kind: A(Action::CopyFrame) },
                DialogEntry { label: "Delete selected", kind: A(Action::Delete) },
            ],
        },
    ];
    SECTIONS
}

fn binding_label(core: &Core, action: Action) -> String {
    let labels = keys::display_all_for(action, core.platform, core.settings.shortcuts());
    if labels.is_empty() {
        "Unbound".into()
    } else {
        labels.join(" / ")
    }
}

fn entry_allowed(core: &Core, entry: &DialogEntry) -> bool {
    match entry.kind {
        EntryKind::Action(action) => core.caps.allows(action),
        EntryKind::Hint(_, _) => match entry.label {
            "Rotate / snapped 15°"
            | "Straight line (Draw tool)"
            | "Note formatting (B/I/U/S/Link)"
            | "Note align (L/C/R/J)"
            | "Note font size / font"
            | "Note indent / outdent / paste plain" => core.caps.edit,
            _ => true,
        },
    }
}

fn entry_matches(core: &Core, section: &DialogSection, entry: &DialogEntry, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if section.title.to_lowercase().contains(query)
        || tr_str(section.title).to_lowercase().contains(query)
        || entry.label.to_lowercase().contains(query)
        || tr_str(entry.label).to_lowercase().contains(query)
    {
        return true;
    }
    match entry.kind {
        EntryKind::Action(action) => {
            action.id().to_ascii_lowercase().contains(query)
                || binding_label(core, action).to_ascii_lowercase().contains(query)
        }
        EntryKind::Hint(mac, win) => {
            let tokens = match core.platform {
                Platform::Mac => mac,
                Platform::Windows | Platform::Linux => win,
            };
            tokens.iter().any(|token| match token {
                KeyToken::Key(k) => k.to_ascii_lowercase().contains(query),
                KeyToken::Sep(_) => false,
            })
        }
    }
}

fn hint_row(platform: Platform, section_id: &str, idx: usize, label: &str, mac: &[KeyToken], win: &[KeyToken]) -> Node {
    let tokens = match platform {
        Platform::Mac => mac,
        Platform::Windows | Platform::Linux => win,
    };
    let key_nodes: Vec<Node> = tokens
        .iter()
        .enumerate()
        .map(|(k_idx, token)| match token {
            KeyToken::Key(keys) => Node::leaf(
                format!("shortcuts:{section_id}:{idx}:k{k_idx}"),
                Widget::Kbd { keys: (*keys).into(), boxed: true },
            ),
            KeyToken::Sep(sep) => Node::leaf(
                format!("shortcuts:{section_id}:{idx}:s{k_idx}"),
                Widget::Text { text: (*sep).into(), tone: Tone::Muted },
            ),
        })
        .collect();
    Node::with(
        format!("shortcuts:{section_id}:{idx}"),
        Widget::Row { gap: theme::SPACE_10 },
        vec![
            Node::leaf(
                format!("shortcuts:{section_id}:{idx}:label"),
                Widget::Text { text: label.into(), tone: Tone::Normal },
            ),
            Node::with(
                format!("shortcuts:{section_id}:{idx}:keys"),
                Widget::Row { gap: theme::SPACE_4 },
                key_nodes,
            ),
        ],
    )
}

fn action_row(core: &Core, section_id: &str, idx: usize, label: &str, action: Action) -> Node {
    let action_id = action.id();
    let recording = core.shortcuts.recording == Some(action);
    let overridden = keys::is_overridden(action, core.settings.shortcuts());
    let text = if recording { tr("Press keys…").into_owned() } else { binding_label(core, action) };
    let unbound = !recording && keys::effective_specs(action, core.settings.shortcuts()).is_empty();
    let kind = if recording {
        ButtonKind::GoldSoft
    } else if unbound {
        ButtonKind::Ghost
    } else {
        ButtonKind::Surface
    };
    let mut key_controls = vec![Node::leaf(
        format!("shortcuts:bind:{action_id}"),
        Widget::ActionButton { label: text, icon: None, shortcut: None, kind, disabled: false },
    )];
    if core.caps.windows && !unbound {
        key_controls.push(Node::leaf(
            format!("shortcuts:global:{action_id}"),
            Widget::Toggle { label: tr("Global").into_owned(), value: global_actions(core).contains(&action), disabled: false },
        ));
    }
    if overridden {
        key_controls.push(Node::leaf(
            format!("shortcuts:reset:{action_id}"),
            Widget::ActionButton {
                label: "Reset".into(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: false,
            },
        ));
    }
    let main_row = Node::with(
        format!("shortcuts:{section_id}:{idx}"),
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                format!("shortcuts:{section_id}:{idx}:label"),
                Widget::Text { text: label.into(), tone: Tone::Normal },
            ),
            Node::with(
                format!("shortcuts:{section_id}:{idx}:keys"),
                Widget::Row { gap: theme::SPACE_4 },
                key_controls,
            ),
        ],
    );

    let conflict = core.shortcuts.conflict.as_ref().filter(|c| c.target == action);
    let row_err = core.shortcuts.row_error.as_ref().filter(|(a, _)| *a == action);
    if conflict.is_none() && row_err.is_none() {
        return main_row;
    }

    let mut stack = vec![main_row];
    if let Some(conflict) = conflict {
        let other_label = action::label(conflict.other);
        stack.push(Node::with(
            "shortcuts:conflict",
            Widget::Row { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    "shortcuts:conflict:msg",
                    Widget::Text { text: trf("Also used by {other_label}", &[("other_label", &other_label)]), tone: Tone::Error },
                ),
                Node::with(
                    "shortcuts:conflict:actions",
                    Widget::Row { gap: theme::SPACE_4 },
                    vec![
                        Node::leaf(
                            "shortcuts:conflict:replace",
                            Widget::ActionButton {
                                label: "Replace".into(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::GoldSoft,
                                disabled: false,
                            },
                        ),
                        Node::leaf(
                            "shortcuts:conflict:cancel",
                            Widget::ActionButton {
                                label: "Cancel".into(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Ghost,
                                disabled: false,
                            },
                        ),
                    ],
                ),
            ],
        ));
    }
    if let Some((_, msg)) = row_err {
        stack.push(Node::leaf(
            "shortcuts:row-error",
            Widget::Text { text: msg.clone(), tone: Tone::Error },
        ));
    }
    Node::with(format!("shortcuts:{section_id}:{idx}:wrap"), Widget::Stack { gap: theme::SPACE_4 }, stack)
}

fn mouse_label(bindings: &MouseBindings, action: MouseAction, platform: Platform) -> String {
    let labels: Vec<String> = bindings
        .effective(action)
        .iter()
        .filter_map(|s| crate::nav::MouseBinding::parse(s))
        .map(|b| b.display(platform))
        .collect();
    if labels.is_empty() { tr("Unbound").into_owned() } else { labels.join(" / ") }
}

/// Mouse controls tab: one row per mouse action with an editable binding list (`#37,160`).
fn mouse_body(core: &Core, query: &str) -> Node {
    let bindings = mouse_bindings(core);
    let rows: Vec<Node> = MOUSE_ACTIONS
        .iter()
        .filter(|(action, id, label, _)| {
            query.is_empty()
                || label.to_lowercase().contains(query)
                || tr_str(label).to_lowercase().contains(query)
                || id.contains(query)
                || mouse_label(&bindings, *action, core.platform).to_lowercase().contains(query)
        })
        .map(|(action, id, label, _)| {
            let error = core.shortcuts.mouse_error.as_ref().filter(|(a, _)| a == action).map(|(_, m)| m.clone());
            let mut controls = vec![Node::leaf(
                format!("shortcuts:mouse:{id}"),
                Widget::Field {
                    label: String::new(),
                    value: bindings.effective(*action).join(", "),
                    placeholder: tr("e.g. alt+lmb, mouse4, ctrl+shift+none").into_owned(),
                    max_len: 200,
                    error: error.unwrap_or_default(),
                    disabled: false,
                },
            )];
            let recording = core.shortcuts.mouse_recording == Some(*action);
            controls.push(Node::leaf(
                format!("shortcuts:mouse-record:{id}"),
                Widget::ActionButton {
                    label: if recording { tr("Press a button…").into_owned() } else { tr("Record").into_owned() },
                    icon: None,
                    shortcut: None,
                    kind: if recording { ButtonKind::GoldSoft } else { ButtonKind::Ghost },
                    disabled: false,
                },
            ));
            if bindings.overrides.contains_key(*id) {
                controls.push(Node::leaf(
                    format!("shortcuts:mouse-reset:{id}"),
                    Widget::ActionButton { label: "Reset".into(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false },
                ));
            }
            Node::with(
                format!("shortcuts:mouse-row:{id}"),
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        format!("shortcuts:mouse-row:{id}:label"),
                        Widget::Text { text: tr_str(label).into_owned(), tone: Tone::Normal },
                    ),
                    Node::leaf(
                        format!("shortcuts:mouse-row:{id}:keys"),
                        Widget::Kbd { keys: mouse_label(&bindings, *action, core.platform), boxed: true },
                    ),
                    Node::with(format!("shortcuts:mouse-row:{id}:edit"), Widget::Row { gap: theme::SPACE_4 }, controls),
                ],
            )
        })
        .collect();
    if rows.is_empty() {
        return Node::leaf("shortcuts:empty", Widget::Text { text: tr("No matching shortcuts").into_owned(), tone: Tone::Muted });
    }
    let hint = Node::leaf(
        "shortcuts:mouse:hint",
        Widget::Text {
            text: tr("Buttons: lmb, mmb, rmb, mouse4, mouse5, or none (modifiers held while moving). Separate bindings with commas.")
                .into_owned(),
            tone: Tone::Muted,
        },
    );
    Node::with(
        "shortcuts:body",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![hint, Node::with("shortcuts:group:mouse", Widget::Group { title: tr("Mouse controls").into_owned() }, rows)],
    )
}

/// Build the Keyboard shortcuts dialog (`04-shortcuts`) when it is open.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::Shortcuts) {
        return None;
    }
    let query = core.settings.shortcuts_filter.trim().to_lowercase();
    let header = Node::with(
        "shortcuts:header",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "shortcuts:subtitle",
                Widget::Text {
                    text: tr("Click any shortcut to rebind. Press Esc to cancel or Backspace to clear.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf(
                "shortcuts:filter",
                Widget::Field {
                    label: String::new(),
                    value: core.settings.shortcuts_filter.clone(),
                    placeholder: tr("Filter shortcuts").into_owned(),
                    max_len: 80,
                    error: String::new(),
                    disabled: false,
                },
            ),
        ],
    );

    let tabs = Node::leaf(
        "shortcuts:tabs",
        Widget::Tabs {
            options: vec![
                Choice { value: "keyboard".into(), label: tr("Keyboard").into_owned(), icon: None },
                Choice { value: "mouse".into(), label: tr("Mouse controls").into_owned(), icon: None },
            ],
            value: if core.shortcuts.mouse_tab { "mouse" } else { "keyboard" }.into(),
            style: TabStyle::Panel,
        },
    );

    let mut columns: [Vec<Node>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for section in sections().iter().filter(|_| !core.shortcuts.mouse_tab) {
        let rows: Vec<Node> = section
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry_allowed(core, entry) && entry_matches(core, section, entry, &query))
            .map(|(idx, entry)| match entry.kind {
                EntryKind::Action(action) => action_row(core, section.id, idx, entry.label, action),
                EntryKind::Hint(mac, win) => hint_row(core.platform, section.id, idx, entry.label, mac, win),
            })
            .collect();
        if !rows.is_empty() {
            let col_idx = section.column.min(2);
            columns[col_idx].push(Node::with(
                format!("shortcuts:group:{}", section.id),
                Widget::Group { title: tr_str(section.title).into_owned() },
                rows,
            ));
        }
    }

    let col_nodes: Vec<Node> = columns
        .into_iter()
        .enumerate()
        .filter(|(_, groups)| !groups.is_empty())
        .map(|(idx, groups)| {
            Node::with(format!("shortcuts:col:{idx}"), Widget::Stack { gap: theme::SPACE_12 }, groups)
        })
        .collect();

    let body = if core.shortcuts.mouse_tab {
        mouse_body(core, &query)
    } else if col_nodes.is_empty() {
        Node::leaf(
            "shortcuts:empty",
            Widget::Text { text: tr("No matching shortcuts").into_owned(), tone: Tone::Muted },
        )
    } else {
        Node::with(
            "shortcuts:body",
            Widget::Grid { min_width: theme::SWATCH_GRID_W, max_rows: None },
            col_nodes,
        )
    };

    let mut footer_buttons = Vec::new();
    if core.caps.import {
        footer_buttons.push(Node::leaf(
            "shortcuts:import",
            Widget::ActionButton {
                label: tr("Import shortcuts…").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
    }
    if core.caps.export {
        footer_buttons.push(Node::leaf(
            "shortcuts:export",
            Widget::ActionButton {
                label: tr("Export shortcuts…").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
    }
    footer_buttons.push(Node::leaf(
        "shortcuts:reset-all",
        Widget::ActionButton {
            label: tr("Reset all shortcuts").into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Ghost,
            disabled: core.settings.shortcuts().is_empty()
                && mouse_bindings(core).overrides.is_empty()
                && global_actions(core).is_empty(),
        },
    ));
    let footer_actions = Node::with(
        "shortcuts:footer:actions",
        Widget::Row { gap: theme::SPACE_8 },
        footer_buttons,
    );

    let footer = Node::with(
        "shortcuts:footer",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            footer_actions,
            Node::leaf(
                "shortcuts:done",
                Widget::ActionButton {
                    label: tr("Done").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: false,
                },
            ),
        ],
    );

    let mut children = vec![header, tabs];
    if let Some((msg, is_err)) = &core.shortcuts.import_notice {
        children.push(Node::leaf(
            "shortcuts:notice",
            Widget::Text { text: msg.clone(), tone: if *is_err { Tone::Error } else { Tone::Muted } },
        ));
    }
    children.push(body);
    children.push(Node::leaf("shortcuts:footer:divider", Widget::Divider));
    children.push(footer);

    Some(Node::with(
        "shortcuts",
        Widget::Dialog { title: tr("Keyboard shortcuts").into() },
        children,
    ))
}

fn persist_overrides(core: &mut Core, overrides: std::collections::BTreeMap<String, Vec<String>>) -> Vec<Effect> {
    match settings::save_key(
        &*core.store, &mut core.settings, "shortcuts", settings::Value::Shortcuts(overrides),
    ) {
        Ok(()) => vec![Effect::SettingsChanged, Effect::View],
        Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
    }
}

fn apply_binding(core: &mut Core, target: Action, specs: Vec<String>, unbind: &[Action]) -> Vec<Effect> {
    let mut map = core.settings.shortcuts().clone();
    for &other in unbind {
        map.insert(other.id().into(), Vec::new());
    }
    if keys::matches_default(target, &specs) {
        map.remove(target.id());
    } else {
        map.insert(target.id().into(), specs);
    }
    persist_overrides(core, map)
}

/// Intercept raw key events while recording a shortcut, before normal dispatch.
pub(crate) fn capture_key(core: &mut Core, chord: &Chord) -> Option<Vec<Effect>> {
    cut!();
    // Not a recording, but the earliest key hook: typing in the context menu hands off to the palette.
    if let Some(effects) = super::palette::type_from_context_menu(core, chord) {
        return Some(effects);
    }
    let target = core.shortcuts.recording?;
    if core.dialog != Some(Panel::Shortcuts) {
        core.shortcuts.clear();
        return None;
    }
    if keys::is_modifier_key(&chord.key) {
        return Some(Vec::new());
    }
    if keys::is_cancel_chord(chord) {
        core.shortcuts.recording = None;
        core.shortcuts.row_error = None;
        return Some(vec![Effect::View]);
    }
    if matches!(chord.key.as_str(), "backspace" | "delete")
        && !chord.cmd
        && !chord.ctrl
        && !chord.alt
        && !chord.shift
    {
        core.shortcuts.recording = None;
        core.shortcuts.conflict = None;
        core.shortcuts.row_error = None;
        return Some(apply_binding(core, target, Vec::new(), &[]));
    }
    if keys::is_reserved_chord(chord) {
        core.shortcuts.row_error = Some((target, tr("Reserved by the operating system.").into_owned()));
        return Some(vec![Effect::View]);
    }
    let Some(spec) = keys::chord_to_spec(chord, core.platform) else {
        return Some(Vec::new());
    };
    if keys::is_reserved_spec(&spec) {
        core.shortcuts.row_error = Some((target, tr("Reserved by the operating system.").into_owned()));
        return Some(vec![Effect::View]);
    }
    if let Some(other) = keys::find_conflict(target, &spec, core.platform, core.settings.shortcuts()) {
        core.shortcuts.recording = None;
        core.shortcuts.row_error = None;
        core.shortcuts.conflict = Some(Conflict { target, spec, other });
        return Some(vec![Effect::View]);
    }
    core.shortcuts.recording = None;
    core.shortcuts.conflict = None;
    let shadowed = keys::find_shadowed(target, &spec, core.platform, core.settings.shortcuts());
    let effects = apply_binding(core, target, vec![spec], &[]);
    // Applied, but warn: in a draw session the Draw-scope binding hides the Canvas one.
    core.shortcuts.row_error = shadowed.first().map(|&other| {
        let other_label = action::label(other);
        (target, trf("Also used by {other_label} — in draw mode the draw key wins.", &[("other_label", &other_label)]))
    });
    Some(effects)
}

/// Validate and apply a JSON shortcuts file chosen by the user.
pub(crate) fn import_file(core: &mut Core, bytes: Vec<u8>) -> Vec<Effect> {
    cut!();
    let Ok(text) = String::from_utf8(bytes) else {
        let msg = tr("Could not read shortcuts file: expected UTF-8 JSON.").into_owned();
        core.shortcuts.import_notice = Some((msg.clone(), true));
        return vec![Effect::Error(msg), Effect::View];
    };
    // v2 files hold `{keys, mouse, global}`; older files are the bare keyboard map.
    let value: Option<serde_json::Value> = serde_json::from_str(&text).ok();
    let bundle = value.as_ref().filter(|v| v.get("keys").is_some_and(serde_json::Value::is_object));
    let parsed = match bundle {
        Some(v) => keys::import_json_value(&v["keys"]),
        None => keys::import_json(&text),
    };
    let mut report = match parsed {
        Ok(report) => report,
        Err(msg) => {
            core.shortcuts.import_notice = Some((msg.clone(), true));
            return vec![Effect::Error(msg), Effect::View];
        }
    };
    let mut extra = Vec::new();
    if let Some(v) = bundle {
        let (mouse, unknown, invalid) = MouseBindings::from_value(&v["mouse"]);
        report.unknown_actions.extend(unknown.into_iter().map(|id| format!("mouse:{id}")));
        report.invalid_entries.extend(invalid.into_iter().map(|id| format!("mouse:{id}")));
        extra.extend(save_text(core, "mouseBindings", mouse.to_json()));
        let globals: Vec<Action> = v["global"]
            .as_array()
            .map(|ids| ids.iter().filter_map(|id| id.as_str().and_then(action::from_id)).collect())
            .unwrap_or_default();
        extra.extend(save_globals(core, &globals));
    }
    core.shortcuts.recording = None;
    core.shortcuts.conflict = None;
    core.shortcuts.row_error = None;

    let count = report.overrides.len();
    let mut parts = vec![if count == 1 { tr("Imported 1 shortcut.").into_owned() } else { trf("Imported {count} shortcuts.", &[("count", &count.to_string())]) }];
    if !report.unknown_actions.is_empty() {
        parts.push(trf("Unknown actions: {list}.", &[("list", &report.unknown_actions.join(", "))]));
    }
    if !report.invalid_entries.is_empty() {
        parts.push(trf("Skipped invalid entries: {list}.", &[("list", &report.invalid_entries.join(", "))]));
    }
    let summary = parts.join(" ");
    let has_warnings = !report.unknown_actions.is_empty() || !report.invalid_entries.is_empty();
    core.shortcuts.import_notice = Some((summary.clone(), has_warnings));

    let mut effects = persist_overrides(core, report.overrides);
    effects.extend(extra);
    if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
        effects.push(Effect::Notice(summary));
    }
    effects
}

/// Handle filter input, shortcut recording, conflict resolution, resets, import/export, and dismiss.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if let Some(action_id) = id.strip_prefix("shortcuts:bind:")
        && matches!(value, Value::Click)
    {
        let Some(action) = action::from_id(action_id) else {
            return Vec::new();
        };
        if !core.caps.allows(action) {
            return Vec::new();
        }
        core.shortcuts.conflict = None;
        core.shortcuts.row_error = None;
        core.shortcuts.import_notice = None;
        if core.shortcuts.recording == Some(action) {
            core.shortcuts.recording = None;
            return vec![Effect::View];
        }
        core.shortcuts.recording = Some(action);
        return vec![Effect::FocusUi(None), Effect::View];
    }
    if let Some(action_id) = id.strip_prefix("shortcuts:reset:")
        && matches!(value, Value::Click)
    {
        let Some(action) = action::from_id(action_id) else {
            return Vec::new();
        };
        if !core.caps.allows(action) {
            return Vec::new();
        }
        if core.shortcuts.recording == Some(action) {
            core.shortcuts.recording = None;
        }
        if core.shortcuts.conflict.as_ref().is_some_and(|c| c.target == action) {
            core.shortcuts.conflict = None;
        }
        if core.shortcuts.row_error.as_ref().is_some_and(|(a, _)| *a == action) {
            core.shortcuts.row_error = None;
        }
        let mut map = core.settings.shortcuts().clone();
        map.remove(action.id());
        return persist_overrides(core, map);
    }
    if let Some(action_id) = id.strip_prefix("shortcuts:global:")
        && let Value::Bool(on) = value
    {
        let Some(action) = action::from_id(action_id).filter(|a| core.caps.windows && core.caps.allows(*a)) else {
            return Vec::new();
        };
        let mut list = global_actions(core);
        list.retain(|a| *a != action);
        if on {
            list.push(action);
        }
        return save_globals(core, &list);
    }
    if let Some(mouse_id) = id.strip_prefix("shortcuts:mouse:")
        && let Value::Text(ref text) = value
    {
        let Some(action) = MouseAction::from_id(mouse_id) else { return Vec::new() };
        let mut specs = Vec::new();
        for raw in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let Some(spec) = crate::nav::normalize_mouse_spec(raw) else {
                core.shortcuts.mouse_error = Some((action, trf("Not a mouse binding: {spec}", &[("spec", raw)])));
                return vec![Effect::View];
            };
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
        let mut bindings = mouse_bindings(core);
        // A binding used by another action moves here (the other action loses it).
        for spec in &specs {
            for other in bindings.conflicts(action, spec) {
                let rest: Vec<String> = bindings.effective(other).into_iter().filter(|s| s != spec).collect();
                bindings.set(other, rest);
            }
        }
        bindings.set(action, specs);
        core.shortcuts.mouse_error = None;
        return save_text(core, "mouseBindings", bindings.to_json());
    }
    if let Some(mouse_id) = id.strip_prefix("shortcuts:mouse-record:")
        && matches!(value, Value::Click)
    {
        let action = MouseAction::from_id(mouse_id);
        core.shortcuts.mouse_recording = if core.shortcuts.mouse_recording == action { None } else { action };
        return vec![Effect::View];
    }
    if let Some(mouse_id) = id.strip_prefix("shortcuts:mouse-reset:")
        && matches!(value, Value::Click)
    {
        let mut bindings = mouse_bindings(core);
        bindings.overrides.remove(mouse_id);
        core.shortcuts.mouse_error = None;
        return save_text(core, "mouseBindings", bindings.to_json());
    }
    match (id, value) {
        ("shortcuts:tabs", Value::Text(tab)) => {
            core.shortcuts.mouse_tab = tab == "mouse";
            core.shortcuts.recording = None;
            core.shortcuts.conflict = None;
            vec![Effect::View]
        }
        ("shortcuts" | "shortcuts:done", Value::Click) => {
            core.dialog = None;
            core.settings.shortcuts_filter.clear();
            core.shortcuts.clear();
            vec![Effect::View]
        }
        ("shortcuts:filter", Value::Text(query)) => {
            core.settings.shortcuts_filter = query.chars().take(80).collect();
            vec![Effect::View]
        }
        ("shortcuts:conflict:replace", Value::Click) => {
            let Some(conflict) = core.shortcuts.conflict.take() else {
                return Vec::new();
            };
            let conflicts = keys::find_conflicts(
                conflict.target,
                &conflict.spec,
                core.platform,
                core.settings.shortcuts(),
            );
            apply_binding(core, conflict.target, vec![conflict.spec], &conflicts)
        }
        ("shortcuts:conflict:cancel", Value::Click) => {
            core.shortcuts.conflict = None;
            vec![Effect::View]
        }
        ("shortcuts:reset-all", Value::Click) => {
            let mouse_tab = core.shortcuts.mouse_tab;
            core.shortcuts.clear();
            core.shortcuts.mouse_tab = mouse_tab;
            let mut effects = persist_overrides(core, std::collections::BTreeMap::new());
            effects.extend(save_text(core, "mouseBindings", "{}".into()));
            effects.extend(save_globals(core, &[]));
            if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                effects.push(Effect::Notice(tr("Reset all shortcuts to defaults.").into_owned()));
            }
            effects
        }
        ("shortcuts:export", Value::Click) => {
            if !core.caps.export {
                return Vec::new();
            }
            core.shortcuts.recording = None;
            core.shortcuts.conflict = None;
            let json = export_all(core);
            vec![Effect::SaveFile { name: "miref-shortcuts.json".into(), bytes: json.into_bytes() }]
        }
        ("shortcuts:import", Value::Click) => {
            if !core.caps.import {
                return Vec::new();
            }
            core.shortcuts.recording = None;
            core.shortcuts.conflict = None;
            vec![Effect::PickFile { purpose: "import-shortcuts".into(), extensions: vec!["json".into()] }]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;
    use crate::library::tests::setup;

    #[test]
    fn shortcuts_dialog_lists_all_groups_and_filters() {
        let (mut core, _, _) = setup();
        assert!(build(&core).is_none());
        core.dialog = Some(Panel::Shortcuts);
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "Keyboard shortcuts"));
        for group in ["canvas", "modes", "files", "edit", "tools", "components"] {
            assert!(tree.find(&format!("shortcuts:group:{group}")).is_some());
        }
        assert!(tree.find("shortcuts:done").is_some());
        assert!(tree.find("shortcuts:export").is_some());
        assert!(tree.find("shortcuts:import").is_some());
        assert!(tree.find("shortcuts:reset-all").is_some());

        handle(&mut core, "shortcuts:filter", Value::Text("Eyedropper".into()));
        let filtered = build(&core).unwrap();
        assert!(filtered.find("shortcuts:group:tools").is_some());
        assert!(filtered.find("shortcuts:group:canvas").is_none());

        handle(&mut core, "shortcuts:done", Value::Click);
        assert!(core.dialog.is_none());
        assert!(core.settings.shortcuts_filter.is_empty());
    }

    #[test]
    fn recording_captures_keys_handles_conflicts_reserved_and_reset() {
        let (mut core, _, _) = setup();
        core.set_platform(Platform::Mac);
        core.dialog = Some(Panel::Shortcuts);
        let state = core.ui_state(false, false);

        // Start recording for NewBoard; Esc cancels recording without closing the dialog.
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        assert!(core.is_capturing_shortcut());
        core.dispatch(Event::Key(keys::parse_for("escape", Platform::Mac).unwrap()), &state);
        assert!(!core.is_capturing_shortcut());
        assert_eq!(core.dialog, Some(Panel::Shortcuts));

        // Reserved OS keys cannot be recorded.
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        for spec in ["cmd+q", "cmd+tab", "alt+f4", "ctrl+alt+delete"] {
            let chord = keys::parse_for(spec, Platform::Mac).unwrap();
            core.dispatch(Event::Key(chord), &state);
            assert!(core.is_capturing_shortcut(), "{spec} should be rejected");
            assert!(core.settings.shortcuts().is_empty(), "{spec} must not persist");
        }

        // Conflict with Copy (`mod+c`) shows inline prompt; Replace unbinds Copy and binds NewBoard.
        core.dispatch(Event::Key(keys::parse_for("mod+c", Platform::Mac).unwrap()), &state);
        assert!(!core.is_capturing_shortcut());
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("shortcuts:conflict:msg").unwrap().widget,
            Widget::Text { text, .. } if text == "Also used by Copy"
        ));
        handle(&mut core, "shortcuts:conflict:replace", Value::Click);
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["mod+c".to_owned()]));
        assert_eq!(core.settings.shortcuts().get("copy"), Some(&Vec::new()));

        // Backspace while recording clears to unbound.
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        core.dispatch(Event::Key(keys::parse_for("backspace", Platform::Mac).unwrap()), &state);
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&Vec::new()));

        // A key a Draw-scope action uses is bound, with a warning that draw mode hides it.
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        core.dispatch(Event::Key(keys::parse_for("2", Platform::Mac).unwrap()), &state);
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["2".to_owned()]));
        assert!(matches!(
            &build(&core).unwrap().find("shortcuts:row-error").unwrap().widget,
            Widget::Text { text, .. } if text.starts_with("Also used by Dotted pen")
        ));

        // Per-row reset restores default; Reset all clears remaining overrides.
        handle(&mut core, "shortcuts:reset:new-board", Value::Click);
        assert!(!core.settings.shortcuts().contains_key("new-board"));
        assert!(core.settings.shortcuts().contains_key("copy"));
        handle(&mut core, "shortcuts:reset-all", Value::Click);
        assert!(core.settings.shortcuts().is_empty());
    }

    #[test]
    fn export_and_import_roundtrip_and_report_unknown_actions() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Shortcuts);
        let state = core.ui_state(false, false);

        // Bind a shortcut and export it.
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        core.dispatch(Event::Key(keys::parse_for("alt+mod+z", core.platform).unwrap()), &state);
        let exported = handle(&mut core, "shortcuts:export", Value::Click);
        let bytes = exported
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
            .expect("SaveFile effect");

        // Reset and re-import via Event::File.
        handle(&mut core, "shortcuts:reset-all", Value::Click);
        assert!(core.settings.shortcuts().is_empty());
        core.dispatch(
            Event::File { purpose: "import-shortcuts".into(), name: "keys.json".into(), bytes },
            &state,
        );
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["alt+mod+z".to_owned()]));

        // Import with unknown action keeps valid entries and reports unknown action.
        let mixed = br#"{"new-board":["mod+u"],"future-action":["mod+9"],"copy":[]}"#.to_vec();
        let fx = core.dispatch(
            Event::File { purpose: "import-shortcuts".into(), name: "mixed.json".into(), bytes: mixed },
            &state,
        );
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["mod+u".to_owned()]));
        assert_eq!(core.settings.shortcuts().get("copy"), Some(&Vec::new()));
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("future-action"))));

        // Malformed JSON is rejected without clobbering existing shortcuts.
        let bad = core.dispatch(
            Event::File { purpose: "import-shortcuts".into(), name: "bad.json".into(), bytes: b"{not json".to_vec() },
            &state,
        );
        assert!(bad.iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["mod+u".to_owned()]));

        // Effective bindings propagate to menus, tooltips, and the dialog.
        core.set_platform(Platform::Mac);
        let board = crate::doc::Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.popover = Some("menu:file".into());
        let menu_tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(
            &menu_tree.find("menu:file:new").unwrap().widget,
            Widget::Button { shortcut: Some(s), .. } if s == "⌘U"
        ));
        core.popover = Some("menu:edit".into());
        let edit_menu = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(
            &edit_menu.find("menu:edit:copy").unwrap().widget,
            Widget::Button { shortcut: None, .. }
        ));
        // Rebind Note tool and check dock tooltip reflects it.
        core.dialog = Some(Panel::Shortcuts);
        handle(&mut core, "shortcuts:bind:tool.note", Value::Click);
        core.dispatch(Event::Key(keys::parse_for("alt+n", Platform::Mac).unwrap()), &state);
        let dock_tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(
            &dock_tree.find("dock:note").unwrap().widget,
            Widget::IconButton { tooltip, .. } if tooltip == "Sticky note (⌥N)"
        ));
    }

    #[test]
    fn sheet_lists_grid_rename_and_note_chords() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Shortcuts);
        let tree = build(&core).unwrap();
        for id in ["set-grid.none", "set-grid.dots", "set-grid.lines", "rename-selection"] {
            assert!(tree.find(&format!("shortcuts:bind:{id}")).is_some(), "{id}");
        }
        handle(&mut core, "shortcuts:filter", Value::Text("indent".into()));
        assert!(build(&core).unwrap().find("shortcuts:group:components").is_some());
    }

    #[test]
    fn sheet_lists_every_organize_action_with_a_key() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Shortcuts);
        let tree = build(&core).unwrap();
        assert!(tree.find("shortcuts:group:organize").is_some());
        for spec in crate::arrange::specs() {
            let id = format!("shortcuts:bind:{}", spec.action.id());
            let node = tree.find(&id).unwrap_or_else(|| panic!("missing {id} in shortcuts sheet"));
            assert!(
                matches!(&node.widget, Widget::ActionButton { label, .. } if !label.is_empty() && label != "Unbound"),
                "{id} is unbound in shortcuts sheet: {:?}",
                node.widget
            );
        }
    }

    #[test]
    fn sheet_lists_every_keyed_action_with_a_key() {
        let (mut core, _, _) = setup();
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        core.dialog = Some(Panel::Shortcuts);
        let tree = build(&core).unwrap();
        for spec in action::specs() {
            if spec.keys.is_empty() {
                continue;
            }
            if matches!(spec.action, Action::ThemePreset(
                crate::action::ThemePreset::Custom1
                | crate::action::ThemePreset::Custom2
                | crate::action::ThemePreset::Custom3
                | crate::action::ThemePreset::Custom4
            )) {
                continue;
            }
            let id = format!("shortcuts:bind:{}", spec.action.id());
            let node = tree.find(&id).unwrap_or_else(|| panic!("missing {id} in shortcuts sheet"));
            assert!(
                matches!(&node.widget, Widget::ActionButton { label, .. } if !label.is_empty() && label != "Unbound"),
                "{id} is unbound in shortcuts sheet: {:?}",
                node.widget
            );
        }
    }

    #[test]
    fn mouse_tab_edits_moves_conflicts_and_resets() {
        let (mut core, _, _) = setup();
        core.set_platform(Platform::Mac);
        core.dialog = Some(Panel::Shortcuts);
        handle(&mut core, "shortcuts:tabs", Value::Text("mouse".into()));
        let tree = build(&core).unwrap();
        assert!(tree.find("shortcuts:group:canvas").is_none(), "keyboard rows hidden on the mouse tab");
        assert!(matches!(
            &tree.find("shortcuts:mouse-row:pan:keys").unwrap().widget,
            Widget::Kbd { keys, .. } if keys == "MMB + ⌥ + LMB" || keys.starts_with("MMB / ⌥ + LMB")
        ));
        assert!(tree.find("shortcuts:mouse:continuous-deselect").is_some());

        // Buttonless continuous deselect + a side button stolen from Pan.
        handle(&mut core, "shortcuts:mouse:continuous-deselect", Value::Text("Shift+Ctrl+none, mouse4".into()));
        let b = mouse_bindings(&core);
        assert_eq!(b.effective(MouseAction::ContinuousDeselect), vec!["ctrl+shift+none", "mouse4"]);
        assert!(!b.effective(MouseAction::Pan).contains(&"mouse4".to_string()), "mouse4 moved off Pan");
        assert_eq!(b.continuous(crate::nav::CTRL | crate::nav::SHIFT, Platform::Mac), Some(MouseAction::ContinuousDeselect));

        // Invalid text shows an inline error and keeps the stored bindings.
        handle(&mut core, "shortcuts:mouse:zoom", Value::Text("wheel".into()));
        assert!(matches!(
            &build(&core).unwrap().find("shortcuts:mouse:zoom").unwrap().widget,
            Widget::Field { error, .. } if error.contains("wheel")
        ));
        assert!(!mouse_bindings(&core).overrides.contains_key("zoom"));

        handle(&mut core, "shortcuts:mouse-reset:continuous-deselect", Value::Click);
        assert!(!mouse_bindings(&core).overrides.contains_key("continuous-deselect"));
        handle(&mut core, "shortcuts:reset-all", Value::Click);
        assert!(mouse_bindings(&core).overrides.is_empty());
        assert!(core.shortcuts.mouse_tab, "reset all keeps the tab");
    }

    #[test]
    fn global_toggle_syncs_hotkeys_and_bundle_roundtrips() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Shortcuts);
        assert!(build(&core).unwrap().find("shortcuts:global:command-palette").is_some());
        let fx = handle(&mut core, "shortcuts:global:command-palette", Value::Bool(true));
        let synced = fx.iter().find_map(|e| match e { Effect::SyncGlobalHotkeys(list) => Some(list.clone()), _ => None }).unwrap();
        assert_eq!(synced.first().map(|(a, _)| *a), Some(Action::CommandPalette));
        assert_eq!(global_actions(&core), vec![Action::CommandPalette]);
        handle(&mut core, "shortcuts:mouse:zoom", Value::Text("mouse5".into()));
        handle(&mut core, "shortcuts:bind:new-board", Value::Click);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse_for("alt+mod+z", core.platform).unwrap()), &state);

        let bytes = handle(&mut core, "shortcuts:export", Value::Click)
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
            .unwrap();
        handle(&mut core, "shortcuts:reset-all", Value::Click);
        assert!(global_actions(&core).is_empty() && mouse_bindings(&core).overrides.is_empty() && core.settings.shortcuts().is_empty());

        let fx = import_file(&mut core, bytes);
        assert!(fx.iter().any(|e| matches!(e, Effect::SyncGlobalHotkeys(l) if l.len() == 1)));
        assert_eq!(global_actions(&core), vec![Action::CommandPalette]);
        assert_eq!(mouse_bindings(&core).effective(MouseAction::Zoom), vec!["mouse5"]);
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["alt+mod+z".to_owned()]));

        // Unknown mouse actions are reported; legacy flat files still import.
        let fx = import_file(&mut core, br#"{"keys":{},"mouse":{"spin":["lmb"]},"global":[]}"#.to_vec());
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("mouse:spin"))));
        import_file(&mut core, br#"{"new-board":["mod+u"]}"#.to_vec());
        assert_eq!(core.settings.shortcuts().get("new-board"), Some(&vec!["mod+u".to_owned()]));
    }

    fn saved_global_core() -> Core {
        use crate::Store as _;
        let (_, store, _) = setup();
        store.write("settings.json", br#"{"globalShortcuts":"[\"always-on-top\"]"}"#).unwrap();
        Core::new(Box::new(store), 42)
    }

    fn synced(fx: &[Effect]) -> Option<Vec<(Action, String)>> {
        fx.iter().find_map(|e| match e { Effect::SyncGlobalHotkeys(l) => Some(l.clone()), _ => None })
    }

    #[test]
    fn saved_globals_register_at_startup_and_follow_settings_changes() {
        let mut core = saved_global_core();
        let list = synced(&core.startup_global_hotkeys()).expect("start-up sync");
        assert_eq!(list.first().map(|(a, _)| *a), Some(Action::AlwaysOnTop));

        // A chord override of the Global action re-syncs with the new chord.
        core.dialog = Some(Panel::Shortcuts);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:bind:always-on-top".into(), Value::Click), &state);
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Key(keys::parse_for("alt+mod+z", core.platform).unwrap()), &state);
        let list = synced(&fx).expect("override re-syncs");
        assert_eq!(list, vec![(Action::AlwaysOnTop, "alt+mod+z".to_owned())]);

        // Reset (and so import/restore) clears the registration.
        let fx = core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:reset-all".into(), Value::Click), &state);
        assert_eq!(synced(&fx), Some(Vec::new()));
    }
}

