//! Panel builders and their event handlers. One file per panel.
use crate::ui::{Node, Panel, Value, Widget};
use crate::{Core, Effect};

/// The app menu.
pub mod menu;
/// Overlay HUD and focus exit hint.
pub mod overlay;
/// Slideshow navigation and status HUD.
pub mod slideshow;
/// The floating selection toolbar and Tool Options Bar.
pub mod selection;
/// The Settings dialog.
pub mod settings;
/// The home screen with the board library.
pub mod library;
/// The Version history dialog.
pub mod versions;
/// The Share dialog.
pub mod share;
/// The account-key dialogs: add this device, approve another device, the recovery code.
pub mod devices;
/// The Join a board dialog (paste a link).
pub mod lan;
/// The debug widget gallery.
pub mod gallery;
/// The floating top-left and top-right islands over the board (title, menu, peers, mode buttons, Share).
pub mod topbar;
/// The bottom tool dock.
pub mod dock;
/// The bottom-right undo, redo and zoom island.
pub mod camera;
/// The bottom-right board navigator minimap.
pub mod minimap;
/// The bottom-left page bar.
pub mod pages;
/// The right-click menu for the canvas or the selection.
pub mod context;
/// The Keyboard shortcuts sheet.
pub mod shortcuts;
/// The About MiRef dialog with update status.
pub mod about;
/// Toasts and alerts stacked over the board (notices, errors, version and access alerts).
pub mod toasts;
/// The Import media and Add media URL dialogs.
pub mod import_media;
/// Progress and warnings of a running board import.
pub mod import_progress;
/// Properties inspector.
pub mod properties;
/// Layers and pages hierarchy.
pub mod layers;
/// Item and board comments.
pub mod comments;
/// Inline table editor.
pub mod table;
/// Floating media playback bar for GIFs and videos (`23-media-player.html`).
pub mod player;
/// Empty board stage and drag-over drop hint (`26-empty-board.html`).
pub mod empty;
/// Command palette and app/window picker dialog.
pub mod palette;
/// Manage images dialog.
pub mod manage_images;
/// Export images and Export scene dialogs.
pub mod export_dialog;
/// Help overlay of mouse and key controls.
pub mod help_overlay;
/// Application log viewer.
pub mod log_viewer;
/// Unsaved scene prompt.
pub mod unsaved_prompt;


/// Build the tree for one panel.
pub fn build(core: &Core, panel: Panel) -> Option<Node> {
    if cut_in_embed(panel) {
        return None;
    }
    if core.waiting_for_access() {
        return match panel {
            Panel::Share => share::build(core),
            Panel::TopBar => topbar::build(core),
            Panel::Toasts => toasts::build(core),
            _ => None,
        };
    }
    match panel {
        Panel::Overlay => return overlay::build(core),
        Panel::Slideshow => return slideshow::build(core),
        Panel::Player => return player::build(core),
        _ if core.modes.hides_chrome() => return None,
        _ => {}
    }
    let tree = match panel {
        Panel::MainMenu => menu::build(core),
        Panel::Settings => settings::build(core),
        Panel::Selection => selection::build(core),
        Panel::Library => library::build(core),
        Panel::Versions => versions::build(core),
        Panel::Share => share::build(core),
        Panel::Lan => lan::build(core),
        Panel::Gallery => gallery::build(core),
        Panel::TopBar => topbar::build(core),
        Panel::Dock => dock::build(core),
        Panel::Camera => camera::build(core),
        Panel::Minimap => minimap::build(core),
        Panel::Pages => pages::build(core),
        Panel::ContextMenu => context::build(core),
        Panel::Shortcuts => shortcuts::build(core),
        Panel::About => about::build(core),
        Panel::Toasts => toasts::build(core),
        Panel::Empty => empty::build(core),
        Panel::ImportMedia => import_media::build(core),
        Panel::ImportProgress => import_progress::build(core),
        Panel::ImportChoice => crate::pur_page::build(core),
        Panel::Properties => properties::build(core),
        Panel::Layers => layers::build(core),
        Panel::Comments => comments::build(core),
        Panel::ItemComments => comments::build_item(core),
        Panel::Table => table::build(core),
        Panel::Palette => palette::build(core),
        Panel::ManageImages => manage_images::build(core),
        Panel::ExportImages => export_dialog::build(core, export_dialog::Kind::Images),
        Panel::ExportScene => export_dialog::build(core, export_dialog::Kind::Scene),
        Panel::HelpOverlay => help_overlay::build(core),
        Panel::LogViewer => log_viewer::build(core),
        Panel::UnsavedPrompt => unsaved_prompt::build(core),
        Panel::Devices => devices::build(core),
        Panel::Overlay | Panel::Slideshow | Panel::Player => None,
    };
    tree.map(|tree| {
        if matches!(panel, Panel::Settings | Panel::Properties | Panel::Selection) {
            let disabled = panel != Panel::Settings && (!core.caps.edit || crate::sync::read_only(core)
                || core.selection.iter().any(|id| core.board.as_ref().and_then(|board| board.get(id)).is_none_or(|item| item.locked)));
            add_color_sampling(tree, disabled, false)
        } else {
            tree
        }
    })
}

fn add_color_sampling(mut node: Node, disabled: bool, in_color_panel: bool) -> Node {
    let in_color_panel = in_color_panel || ((node.id.starts_with("sel:color:") || node.id == "sel:highlight:panel")
        && node.id.ends_with(":panel"));
    node.children = node.children.into_iter().map(|child| add_color_sampling(child, disabled, in_color_panel)).collect();
    if in_color_panel || !matches!(&node.widget, Widget::Colors { compact: false, .. }) {
        return node;
    }
    let id = node.id.clone();
    let button = Node::leaf(format!("{id}:sample-inline"), Widget::IconButton {
        icon: "tool-eyedropper.svg".into(),
        tooltip: crate::i18n::tr("Pick colour").into_owned(),
        selected: false,
        disabled,
    });
    Node::with(format!("{id}:sample-row"), Widget::Row { gap: crate::theme::SPACE_6 }, vec![node, button])
}

/// Whether a panel's capability gate allows handling its events.
/// The panels a board inside another app's page never shows.
const fn cut_in_embed(panel: Panel) -> bool {
    crate::EMBED && matches!(panel, Panel::TopBar | Panel::MainMenu | Panel::Library | Panel::Versions | Panel::Share
        | Panel::Lan | Panel::Gallery | Panel::Pages | Panel::Shortcuts | Panel::About | Panel::Empty
        | Panel::ImportProgress | Panel::ImportChoice | Panel::Comments | Panel::ItemComments | Panel::Slideshow
        | Panel::ExportScene | Panel::LogViewer | Panel::UnsavedPrompt | Panel::Devices)
}

fn panel_allowed(core: &Core, panel: Panel) -> bool {
    match panel {
        Panel::Library | Panel::Versions | Panel::Devices => core.caps.library,
        Panel::Lan => core.caps.lan,
        Panel::Shortcuts | Panel::About => core.caps.help_dialogs,
        Panel::Comments | Panel::ItemComments => core.caps.comments,
        Panel::Table => core.caps.tables,
        Panel::ManageImages => core.caps.edit,
        Panel::ExportImages => core.caps.image_export,
        Panel::ExportScene => core.caps.export,
        Panel::LogViewer => core.caps.help_dialogs && core.caps.library,
        _ => true,
    }
}

/// Apply a change the user made to a node of a panel.
pub fn handle(core: &mut Core, panel: Panel, id: &str, value: Value) -> Vec<Effect> {
    if cut_in_embed(panel) || !panel_allowed(core, panel) {
        return Vec::new();
    }
    if matches!(panel, Panel::Settings | Panel::Properties | Panel::Selection) && matches!(value, Value::Click)
        && let Some(base) = id.strip_suffix(":sample-inline")
        && build(core, panel).and_then(|tree| tree.find(id).cloned()).is_some_and(|node|
            matches!(node.widget, Widget::IconButton { disabled: false, .. }))
    {
        return core.pick_screen_color_for_ui(panel, base);
    }
    match panel {
        Panel::MainMenu => menu::handle(core, id, value),
        Panel::Settings => settings::handle(core, id, value),
        Panel::Selection => selection::handle(core, id, value),
        Panel::Library => library::handle(core, id, value),
        Panel::Versions => versions::handle(core, id, value),
        Panel::Share => share::handle(core, id, value),
        Panel::Lan => lan::handle(core, id, value),
        Panel::Gallery => gallery::handle(core, id, value),
        Panel::TopBar => topbar::handle(core, id, value),
        Panel::Dock => dock::handle(core, id, value),
        Panel::Camera => camera::handle(core, id, value),
        Panel::Minimap => minimap::handle(core, id, value),
        Panel::Pages => pages::handle(core, id, value),
        Panel::ContextMenu => context::handle(core, id, value),
        Panel::Shortcuts => shortcuts::handle(core, id, value),
        Panel::About => about::handle(core, id, value),
        Panel::Player => player::handle(core, id, value),
        Panel::Empty => empty::handle(core, id, value),
        Panel::Toasts => toasts::handle(core, id, value),
        Panel::ImportMedia => import_media::handle(core, id, value),
        Panel::ImportProgress => import_progress::handle(core, id, value),
        Panel::ImportChoice => crate::pur_page::handle(core, id, value),
        Panel::Properties => properties::handle(core, id, value),
        Panel::Layers => layers::handle(core, id, value),
        Panel::Comments | Panel::ItemComments => comments::handle(core, id, value),
        Panel::Table => table::handle(core, id, value),
        Panel::Overlay => overlay::handle(core, id, value),
        Panel::Slideshow => slideshow::handle(core, id, value),
        Panel::Palette => palette::handle(core, id, value),
        Panel::ManageImages => manage_images::handle(core, id, value),
        Panel::ExportImages => export_dialog::handle(core, export_dialog::Kind::Images, id, value),
        Panel::ExportScene => export_dialog::handle(core, export_dialog::Kind::Scene, id, value),
        Panel::HelpOverlay => help_overlay::handle(core, id, value),
        Panel::LogViewer => log_viewer::handle(core, id, value),
        Panel::UnsavedPrompt => unsaved_prompt::handle(core, id, value),
        Panel::Devices => devices::handle(core, id, value).unwrap_or_default(),
    }
}

/// Handle a key press inside a panel widget using the shared core keymap.
pub fn handle_key(
    core: &mut Core,
    panel: Panel,
    id: &str,
    chord: &crate::keys::Chord,
    text: String,
) -> Vec<Effect> {
    if cut_in_embed(panel) || !panel_allowed(core, panel) {
        return Vec::new();
    }
    let effects = match panel {
        Panel::Settings
            if core.dialog == Some(Panel::Settings)
                && core.settings_sub_page.is_some()
                && !id.ends_with(":hex")
                && crate::keys::is_cancel_chord(chord) =>
        {
            settings::escape(core)
        }
        Panel::Table => table::handle_key(core, id, chord, text),
        Panel::Layers => layers::handle_key(core, id, chord, text),
        Panel::Library => library::handle_key(core, id, chord),
        Panel::Selection => selection::handle_key(core, id, chord, text),
        Panel::Comments | Panel::ItemComments => comments::handle_key(core, id, chord, text),
        Panel::Palette => palette::handle_key(core, id, chord, text),
        // Enter on the import choice dialog itself takes its default (into this board).
        Panel::ImportChoice if id == "import-choice" && Some(chord) == crate::keys::parse("enter").as_ref() => {
            crate::pur_page::handle(core, "import-choice:current", crate::ui::Value::Click)
        }
        _ => Vec::new(),
    };
    // Escape on a menu or popover control the panel left alone closes the open popover (phone menus and sheets,
    // where focus sits on the trigger or inside the sheet; Android back arrives here too).
    if effects.is_empty() && crate::keys::is_cancel_chord(chord) && core.popover.take().is_some() {
        return vec![Effect::View];
    }
    effects
}
