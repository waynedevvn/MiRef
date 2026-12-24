//! Native macOS system menu bar driven by `ref_core::panels::menu`.

use gpui_kit::component::input;
use gpui_kit::{
    Action as GpuiAction, App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType,
    KeyBindingContextPredicate, actions,
};
use std::rc::Rc;
use ref_core::action::Action as CoreAction;
use ref_core::i18n::tr;
use ref_core::keys::{self, Chord};
use ref_core::panels::menu::{PlatformMenu, PlatformMenuItem, action_for_id, platform_menus};
use ref_core::{Core, Platform};

actions!(miref_gpui, [Quit, Hide, HideOthers, ShowAll, Minimize, Zoom, ToggleFullScreen]);

#[derive(Clone, PartialEq, Debug, GpuiAction)]
#[action(namespace = miref_gpui, no_json)]
pub(crate) struct MenuCommand {
    pub(crate) id: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MenuSnapshot {
    menus: Vec<PlatformMenu>,
    editing_text: bool,
    text_focused: bool,
    fullscreen: bool,
    tabs_enabled: bool,
    capturing_shortcut: bool,
}

pub(crate) fn register_global_actions(cx: &mut App) {
    gpui_macos::set_menu_symbol_lookup(menu_action_symbol);
    cx.on_action(|_: &Quit, cx| cx.defer(crate::window_host::request_quit));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, |window| crate::platform::minimize_window(window)));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, gpui_kit::Window::zoom_window));
    cx.on_action(|_: &ToggleFullScreen, cx| {
        with_active_window(cx, |window| {
            window.toggle_fullscreen();
            crate::platform::sync_canvas_bounds(window);
        });
    });
    cx.on_action(|cmd: &MenuCommand, cx| {
        let id = cmd.id.clone();
        cx.defer(move |cx| crate::window_host::dispatch_focused_menu(&id, cx));
    });
}

fn with_active_window(cx: &mut App, action: impl FnOnce(&gpui_kit::Window) + 'static) {
    if let Some(handle) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| action(window));
        });
    }
}

/// Rebuild the native menu bar. The (relatively costly) core menu tree is only rebuilt when `dirty` (core
/// state the menu reads may have changed) or when one of the shell inputs changed; otherwise this is a few
/// comparisons.
pub(crate) fn sync(
    core: &Core,
    editing_text: bool,
    text_focused: bool,
    fullscreen: bool,
    tabs_enabled: bool,
    capturing_shortcut: bool,
    dirty: bool,
    last: &mut Option<MenuSnapshot>,
    cx: &mut App,
) {
    if !dirty
        && last.as_ref().is_some_and(|l| {
            l.editing_text == editing_text
                && l.text_focused == text_focused
                && l.fullscreen == fullscreen
                && l.tabs_enabled == tabs_enabled
                && l.capturing_shortcut == capturing_shortcut
        })
    {
        return;
    }
    let snapshot = MenuSnapshot {
        menus: platform_menus(core, true, editing_text),
        editing_text,
        text_focused,
        fullscreen,
        tabs_enabled,
        capturing_shortcut,
    };
    if last.as_ref() == Some(&snapshot) {
        return;
    }

    sync_keybindings(core, &snapshot.menus, tabs_enabled, capturing_shortcut, cx);

    let mut out = Vec::with_capacity(snapshot.menus.len() + 2);
    out.push(build_app_menu(core));
    for menu in &snapshot.menus {
        out.push(Menu::new(menu.label.clone()).items(convert_items(&menu.items, text_focused)));
    }
    // The canvas-first Window menu comes from the core (Maximize, Minimize, …): the system one is its fallback.
    if !snapshot.menus.iter().any(|m| m.key == "window") {
        out.push(build_window_menu());
    }

    let mut titles = std::collections::HashMap::new();
    titles.insert(tr("Services").into_owned(), "gearshape.2");
    fn collect_submenus(items: &[PlatformMenuItem], titles: &mut std::collections::HashMap<String, &'static str>) {
        for item in items {
            if let PlatformMenuItem::Submenu { key, label, items, .. } = item {
                let symbol = match key.as_str() {
                    "recent" => "clock", "templates" => "doc.on.doc", "export" => "square.and.arrow.up",
                    "filter" => "line.3.horizontal.decrease.circle", "align" => "align.horizontal.left",
                    "arrange" => "square.grid.2x2", "layout" => "rectangle.3.group", "order" => "square.3.layers.3d", "image" => "photo",
                    "selection" => "cursorarrow.rays", "normalize" => "equal.square", "grid" => "grid",
                    "insert" => "plus.square", "transform" => "rotate.right",
                    _ => "square.grid.2x2",
                };
                titles.insert(label.clone(), symbol);
                collect_submenus(items, titles);
            }
        }
    }
    for menu in &snapshot.menus { collect_submenus(&menu.items, &mut titles); }
    gpui_macos::set_menu_title_symbols(titles);
    cx.set_menus(out);
    *last = Some(snapshot);
}

fn build_app_menu(core: &Core) -> Menu {
    let mut items = vec![MenuItem::action(
        tr("About MiRef").into_owned(),
        MenuCommand { id: "menu:help:about".into() },
    )];
    if core.capabilities().allows(CoreAction::CheckUpdates) {
        items.push(MenuItem::action(
            tr("Check for updates…").into_owned(),
            MenuCommand { id: "menu:help:updates".into() },
        ));
    }
    items.push(MenuItem::separator());
    if core.capabilities().allows(CoreAction::OpenSettings) {
        items.push(MenuItem::action(
            tr("Settings…").into_owned(),
            MenuCommand { id: "menu:file:settings".into() },
        ));
        items.push(MenuItem::separator());
    }
    items.extend([
        MenuItem::os_submenu(tr("Services").into_owned(), SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(tr("Hide MiRef").into_owned(), Hide),
        MenuItem::action(tr("Hide Others").into_owned(), HideOthers),
        MenuItem::action(tr("Show All").into_owned(), ShowAll),
        MenuItem::separator(),
        MenuItem::action(tr("Quit MiRef").into_owned(), Quit),
    ]);
    Menu::new("MiRef").items(items)
}

fn build_window_menu() -> Menu {
    Menu::new(tr("Window").into_owned()).items([
        MenuItem::action(tr("Minimize").into_owned(), Minimize),
        MenuItem::action(tr("Zoom").into_owned(), Zoom),
    ])
}


// IDs are stable across translations; recent board IDs carry a dynamic suffix.
fn command_symbol(id: &str) -> Option<&'static str> {
    if id.starts_with("menu:recent:open:") { return Some("clock"); }
    Some(match id {
        "menu:align:top" => "align.vertical.top",
        "menu:view:fit-board" => "viewfinder",
        "menu:view:fit-all" => "viewfinder",
        "menu:view:actual" => "1.magnifyingglass",
        "menu:view:reset" => "arrow.counterclockwise",
        "menu:view:focus" => "viewfinder",
        "menu:view:overlay" => "square.on.square",
        "menu:view:slideshow" => "play.rectangle",
        "menu:view:snap" => "grid",
        "menu:view:next-tab" => "arrow.right",
        "menu:view:prev-tab" => "arrow.left",
        "menu:file:new-tab" => "plus.square",
        "menu:file:close-tab" => "xmark",
        "menu:file:move-tab-window" => "macwindow",
        "menu:file:reveal" | "menu:file:location" => "folder",
        "menu:file:most-recent" => "clock.arrow.circlepath",
        "menu:file:rename" | "menu:edit:note" => "pencil",
        "menu:images:manage" => "photo.on.rectangle",
        "menu:images:relink" => "link",
        "menu:edit:copy-image" => "photo",
        "menu:edit:copy-file" => "doc.on.doc",
        "menu:mode:transparent" => "cursorarrow.slash",
        "menu:canvas:pack-optimize" => "arrow.clockwise",
        "menu:window:maximize" => "arrow.up.left.and.arrow.down.right",
        "menu:window:minimize" => "minus",
        "menu:window:resize" => "viewfinder",
        "menu:window:lock" => "lock",
        "menu:window:new" => "macwindow",
        "menu:obj:parent" => "arrow.turn.down.right",
        "menu:grid:none" | "menu:grid:lines" | "menu:grid:dots" | "menu:eq:average" => "circle",
        "menu:file:versions" => "clock.arrow.circlepath",
        "menu:file:lan" => "network",
        "menu:file:clean-media" => "trash",
        "menu:insert:ellipse" => "circle",
        "menu:insert:eyedropper" => "eyedropper",
        "menu:insert:table" => "tablecells",
        "menu:insert:frame" => "viewfinder",
        "menu:insert:page" => "doc",
        "menu:insert:connector" => "line.diagonal",
        "menu:insert:swatch" => "paintpalette",
        "menu:insert:chip" => "tag",
        "menu:insert:sticker" => "face.smiling",
        "menu:obj:properties" => "slider.horizontal.3",
        "menu:obj:edit" => "pencil",
        "menu:obj:front" => "square.3.layers.3d.top.filled",
        "menu:obj:back" => "square.3.layers.3d.bottom.filled",
        "menu:obj:forward" => "arrow.up",
        "menu:obj:backward" => "arrow.down",
        "menu:recent:clear" => "trash",
        "menu:recent:empty" => "clock",
        "menu:img:source" => "link",
        "menu:img:replace" => "photo",
        "menu:img:ratio" => "lock",
        "menu:img:raw" => "1.magnifyingglass",
        "menu:img:reset" => "arrow.counterclockwise",
        "menu:img:reset-crop" => "arrow.counterclockwise",
        "menu:img:reset-rotation" => "arrow.counterclockwise",

        "menu:align:bottom" |
        "menu:align:center-h" |
        "menu:align:center-v" |
        "menu:align:dist-h" |
        "menu:align:dist-v" |
        "menu:align:eq-area" |
        "menu:align:eq-height" |
        "menu:align:eq-scale" |
        "menu:align:eq-from-first" |
        "menu:eq:from-first" |
        "menu:eq:scale" |
        "menu:align:eq-size" |
        "menu:align:eq-width" |
        "menu:align:left" |
        "menu:align:right" |
        "menu:align:stack" |
        "menu:arr:addition" |
        "menu:arr:column" |
        "menu:arr:fit" |
        "menu:arr:grid" |
        "menu:arr:inside" |
        "menu:arr:justify" |
        "menu:arr:name" |
        "menu:arr:order" |
        "menu:arr:pack" |
        "menu:arr:path" |
        "menu:arr:random" |
        "menu:arr:row" |
        "menu:eq:area" |
        "menu:eq:height" |
        "menu:eq:size" |
        "menu:eq:width" |
        "menu:file:library" |
        "menu:sort:addition" |
        "menu:sort:color" |
        "menu:sort:name" |
        "menu:sort:random" |
        "menu:sort:reverse" => "square.grid.2x2",
        "menu:view:top" => "pin",
        "menu:view:bottom" => "pin",
        "menu:view:top-of" => "pin",
        "menu:view:pin-toolbars" => "pin",
        "menu:view:palette" => "command",
        "menu:edit:copy" => "doc.on.doc",
        "menu:edit:cut" => "scissors",
        "menu:edit:delete" => "trash",
        "menu:edit:duplicate" |
        "menu:edit:select-duplicates" => "square.on.square",
        "menu:edit:paste" => "doc.on.clipboard",
        "menu:edit:redo" => "arrow.uturn.forward",
        "menu:edit:select-all" => "checkmark.circle",
        "menu:edit:undo" => "arrow.uturn.backward",
        "menu:export:folder" |
        "menu:export:media" |
        "menu:export:png" |
        "menu:export:pur" |
        "menu:export:pur-legacy" |
        "menu:help:log" |
        "menu:help:overlay" |
        "menu:obj:group-lock" |
        "menu:obj:rename" |
        "menu:export:images" |
        "menu:export:scene" |
        "menu:export:selection" |
        "menu:export:sep" |
        "menu:export:svg" |
        "menu:filter:blue" |
        "menu:filter:contrast" |
        "menu:filter:grayscale" |
        "menu:filter:green" |
        "menu:filter:line-art" |
        "menu:filter:normal" |
        "menu:filter:red" |
        "menu:img:flip-v" |
        "menu:img:grayscale" |
        "menu:img:match-area" |
        "menu:img:match-height" |
        "menu:img:match-width" |
        "menu:img:nearest" |
        "menu:recent:sep" |
        "menu:tpl:demo" |
        "menu:tpl:hyper-casual" |
        "menu:tpl:sep" |
        "menu:tpl:three-pages" |
        "menu:tpl:web" |
        "menu:view:filter" => "circle",
        "menu:file:new" => "plus.square",
        "menu:file:import-page" => "doc.badge.plus",
        "menu:file:open" => "folder",
        "menu:file:save" => "square.and.arrow.down",
        "menu:file:save-as" => "square.and.arrow.down",
        "menu:file:save-copy" => "doc.on.doc",
        "menu:file:settings" => "gearshape",
        "menu:file:share" => "square.and.arrow.up",
        "menu:help:about" => "info.circle",
        "menu:help:shortcuts" => "keyboard",
        "menu:help:updates" |
        "menu:view:optimize" => "arrow.clockwise",
        "menu:img:crop" => "crop",
        "menu:img:flip-h" |
        "menu:view:flip-h" => "arrow.left.and.right.righttriangle.left.righttriangle.right",
        "menu:img:rotate-left" => "rotate.left",
        "menu:img:rotate-right" => "rotate.right",
        "menu:insert:capture" => "camera",
        "menu:insert:draw" => "pencil",
        "menu:insert:import" => "photo",
        "menu:insert:note" => "note.text",
        "menu:insert:rectangle" => "rectangle",
        "menu:insert:text" => "textformat",
        "menu:insert:url" => "link",
        "menu:obj:comments" |
        "menu:view:comments" => "bubble.left",
        "menu:obj:group" |
        "menu:obj:ungroup" => "square.stack.3d.up",
        "menu:obj:detach-ink" => "rectangle.on.rectangle.slash",
        "menu:obj:lock" |
        "menu:view:lock-canvas" => "lock",
        "menu:view:gray" => "circle.lefthalf.filled",
        "menu:view:layers" => "square.3.layers.3d",
        "menu:view:minimap" => "map",
        "menu:view:zoom-in" => "plus.magnifyingglass",
        "menu:view:zoom-out" => "minus.magnifyingglass",
        _ => return None,
    })
}

fn menu_action_symbol(action: &dyn gpui_kit::Action) -> Option<&'static str> {
    let any = action.as_any();
    if let Some(command) = any.downcast_ref::<MenuCommand>() { return command_symbol(&command.id); }
    if any.is::<input::Undo>() { return Some("arrow.uturn.backward"); }
    if any.is::<input::Redo>() { return Some("arrow.uturn.forward"); }
    if any.is::<Hide>() || any.is::<HideOthers>() { return Some("eye.slash"); }
    if any.is::<ShowAll>() { return Some("eye"); }
    if any.is::<Quit>() { return Some("power"); }
    if any.is::<Minimize>() { return Some("minus"); }
    if any.is::<Zoom>() { return Some("plus"); }
    None // AppKit supplies the standard editing selectors' images.
}

fn convert_items(items: &[PlatformMenuItem], text_focused: bool) -> Vec<MenuItem> {
    items
        .iter()
        .map(|item| match item {
            PlatformMenuItem::Separator => MenuItem::separator(),
            PlatformMenuItem::Submenu { label, disabled, items, .. } => MenuItem::submenu(
                Menu::new(label.clone())
                    .disabled(*disabled)
                    .items(convert_items(items, text_focused)),
            ),
            PlatformMenuItem::Command { id, label, checked, disabled, .. } => {
                let edit_disabled = *disabled && !text_focused;
                match id.as_str() {
                    "menu:edit:undo" => {
                        MenuItem::os_action(label.clone(), input::Undo, OsAction::Undo)
                            .disabled(edit_disabled)
                    }
                    "menu:edit:redo" => {
                        MenuItem::os_action(label.clone(), input::Redo, OsAction::Redo)
                            .disabled(edit_disabled)
                    }
                    "menu:edit:cut" => {
                        MenuItem::os_action(label.clone(), input::Cut, OsAction::Cut)
                            .disabled(edit_disabled)
                    }
                    "menu:edit:copy" => {
                        MenuItem::os_action(label.clone(), input::Copy, OsAction::Copy)
                            .disabled(edit_disabled)
                    }
                    "menu:edit:paste" => {
                        MenuItem::os_action(label.clone(), input::Paste, OsAction::Paste)
                            .disabled(edit_disabled)
                    }
                    "menu:edit:select-all" => {
                        MenuItem::os_action(label.clone(), input::SelectAll, OsAction::SelectAll)
                            .disabled(edit_disabled)
                    }
                    _ => MenuItem::action(label.clone(), MenuCommand { id: id.clone() })
                        .checked(*checked)
                        .disabled(*disabled),
                }
            }
        })
        .collect()
}

fn is_menu_managed_binding(binding: &KeyBinding) -> bool {
    let any = binding.action().as_any();
    any.is::<MenuCommand>()
        || any.is::<Quit>()
        || any.is::<Hide>()
        || any.is::<HideOthers>()
        || any.is::<ShowAll>()
        || any.is::<Minimize>()
        || any.is::<ToggleFullScreen>()
        || (binding.predicate().is_none()
            && (any.is::<input::Undo>()
                || any.is::<input::Redo>()
                || any.is::<input::Cut>()
                || any.is::<input::Copy>()
                || any.is::<input::Paste>()
                || any.is::<input::SelectAll>()))
}

fn sync_keybindings(
    core: &Core,
    menus: &[PlatformMenu],
    tabs_enabled: bool,
    capturing_shortcut: bool,
    cx: &mut App,
) {
    let mut bindings = vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("cmd-z", input::Undo, None),
        KeyBinding::new("shift-cmd-z", input::Redo, None),
        KeyBinding::new("cmd-x", input::Cut, None),
        KeyBinding::new("cmd-c", input::Copy, None),
        KeyBinding::new("cmd-v", input::Paste, None),
        KeyBinding::new("cmd-a", input::SelectAll, None),
    ];

    let overrides = core.settings().shortcuts();
    for id in ["menu:file:settings", "menu:help:updates", "menu:help:about"] {
        bindings.extend(menu_command_bindings(id, overrides, tabs_enabled, capturing_shortcut, cx));
    }
    collect_command_bindings(menus, overrides, tabs_enabled, capturing_shortcut, cx, &mut bindings);

    let keymap_rc = cx.key_bindings();
    let mut keymap = keymap_rc.borrow_mut();
    let kept: Vec<KeyBinding> = keymap
        .bindings()
        .filter(|b| !is_menu_managed_binding(b))
        .cloned()
        .collect();
    keymap.clear();
    keymap.add_bindings(kept);
    keymap.add_bindings(bindings);
}

fn collect_command_bindings(
    items: &[PlatformMenu],
    overrides: &std::collections::BTreeMap<String, Vec<String>>,
    tabs_enabled: bool,
    capturing_shortcut: bool,
    cx: &App,
    out: &mut Vec<KeyBinding>,
) {
    for menu in items {
        collect_item_bindings(&menu.items, overrides, tabs_enabled, capturing_shortcut, cx, out);
    }
}

fn collect_item_bindings(
    items: &[PlatformMenuItem],
    overrides: &std::collections::BTreeMap<String, Vec<String>>,
    tabs_enabled: bool,
    capturing_shortcut: bool,
    cx: &App,
    out: &mut Vec<KeyBinding>,
) {
    for item in items {
        match item {
            PlatformMenuItem::Separator => {}
            PlatformMenuItem::Submenu { items, .. } => {
                collect_item_bindings(items, overrides, tabs_enabled, capturing_shortcut, cx, out);
            }
            PlatformMenuItem::Command { id, .. } => {
                if matches!(
                    id.as_str(),
                    "menu:edit:undo"
                        | "menu:edit:redo"
                        | "menu:edit:cut"
                        | "menu:edit:copy"
                        | "menu:edit:paste"
                        | "menu:edit:select-all"
                ) {
                    continue;
                }
                out.extend(menu_command_bindings(id, overrides, tabs_enabled, capturing_shortcut, cx));
            }
        }
    }
}

pub(crate) fn command_binding_specs(
    id: &str,
    overrides: &std::collections::BTreeMap<String, Vec<String>>,
    tabs_enabled: bool,
    capturing_shortcut: bool,
) -> Vec<(String, &'static str)> {
    let Some(action) = action_for_id(id) else {
        return Vec::new();
    };
    let is_tab = crate::window_host::is_tab_action(action);
    if is_tab && (!tabs_enabled || capturing_shortcut) {
        return Vec::new();
    }
    // Shortcuts belong to the field while a text input (UI field or canvas text editor) has focus.
    // Tab shortcuts also stay active while a popover is open in `Root` or focus is blurred.
    let context = if is_tab {
        "!Input && !NumberInput"
    } else {
        "Studio && !Input && !NumberInput"
    };
    // Emit secondary chords before the primary chord so GPUI's last-added-wins precedence keeps
    // the primary shortcut displayed in the macOS menu bar.
    keys::effective_specs(action, overrides)
        .into_iter()
        .rev()
        .filter_map(|spec| keys::parse_for(&spec, Platform::Mac))
        .filter_map(|chord| chord_to_gpui_menu_spec(&chord))
        .map(|gpui_spec| (gpui_spec, context))
        .collect()
}

fn menu_command_bindings(
    id: &str,
    overrides: &std::collections::BTreeMap<String, Vec<String>>,
    tabs_enabled: bool,
    capturing_shortcut: bool,
    cx: &App,
) -> Vec<KeyBinding> {
    command_binding_specs(id, overrides, tabs_enabled, capturing_shortcut)
        .into_iter()
        .filter_map(|(gpui_spec, context)| {
            let predicate = KeyBindingContextPredicate::parse(context).ok().map(Rc::new);
            KeyBinding::load(
                &gpui_spec,
                Box::new(MenuCommand { id: id.to_owned() }),
                predicate,
                false,
                None,
                cx,
            )
            .ok()
        })
        .collect()
}

/// Format a `Chord` as a GPUI keystroke string if it uses a modifier or function key.
/// Bare letter/symbol shortcuts (like `m`, `t`, `+`, `-`) are left to the canvas key handler
/// so they never intercept typing in text fields.
fn chord_to_gpui_menu_spec(chord: &Chord) -> Option<String> {
    let is_fn_key = chord.key.starts_with('f')
        && chord.key[1..].parse::<u8>().is_ok_and(|n| (1..=35).contains(&n));
    if !chord.cmd && !chord.ctrl && !chord.alt && !is_fn_key {
        return None;
    }
    let mut parts = Vec::with_capacity(5);
    if chord.ctrl {
        parts.push("ctrl");
    }
    if chord.alt {
        parts.push("alt");
    }
    if chord.shift {
        parts.push("shift");
    }
    if chord.cmd {
        parts.push("cmd");
    }
    parts.push(chord.key.as_str());
    Some(parts.join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn native_menu_commands_have_symbols_or_system_selectors() {
        struct NullStore;
        impl ref_core::Store for NullStore {
            fn read(&self, _: &str) -> Option<Vec<u8>> { None }
            fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
        }
        fn check(items: &[PlatformMenuItem]) {
            for item in items {
                match item {
                    PlatformMenuItem::Submenu { items, .. } => check(items),
                    PlatformMenuItem::Command { id, .. } => assert!(command_symbol(id).is_some(), "missing symbol for {id}"),
                    PlatformMenuItem::Separator => {}
                }
            }
        }
        let mut core = Core::new(Box::new(NullStore), 1);
        for caps in [
            ref_core::Capabilities::all(),
            ref_core::Capabilities::macos(),
            ref_core::Capabilities::viewer(),
            ref_core::Capabilities::macos().with_canvas_first(),
        ] {
            core.set_capabilities(caps);
            for editing in [false, true] {
                for menu in platform_menus(&core, true, editing) { check(&menu.items); }
            }
        }
        let root = tempfile::tempdir().unwrap();
        let mut open = Core::new(Box::new(crate::store::FileStore::with_root(root.path().into())), 2);
        open.set_capabilities(ref_core::Capabilities::all().with_canvas_first());
        let created = ref_core::library::create(&mut open, "Menu", "");
        assert!(open.board().is_some(), "a board is open: {created:?}");
        let mut ids = Vec::new();
        fn collect(items: &[PlatformMenuItem], ids: &mut Vec<String>) {
            for item in items {
                match item {
                    PlatformMenuItem::Submenu { items, .. } => collect(items, ids),
                    PlatformMenuItem::Command { id, .. } => ids.push(id.to_string()),
                    PlatformMenuItem::Separator => {}
                }
            }
        }
        for editing in [false, true] {
            for menu in platform_menus(&open, true, editing) {
                check(&menu.items);
                collect(&menu.items, &mut ids);
            }
        }
        assert!(ids.iter().any(|id| id == "menu:insert:page"), "open-board item listed: {ids:?}");
        assert!(ids.iter().any(|id| id == "menu:file:open"), "open-board item listed: {ids:?}");
        for id in ["menu:file:import-page", "menu:file:settings", "menu:help:updates", "menu:help:about", "menu:recent:open:dynamic"] {
            assert!(command_symbol(id).is_some(), "missing symbol for {id}");
        }
    }

    #[test]
    fn tab_menu_bindings_include_secondary_chords_and_do_not_require_studio_focus() {
        let defaults = BTreeMap::new();
        assert_eq!(
            command_binding_specs("menu:view:next-tab", &defaults, true, false),
            vec![
                ("ctrl-pagedown".to_owned(), "!Input && !NumberInput"),
                ("ctrl-tab".to_owned(), "!Input && !NumberInput"),
            ]
        );
        assert_eq!(
            command_binding_specs("menu:view:prev-tab", &defaults, true, false),
            vec![
                ("ctrl-pageup".to_owned(), "!Input && !NumberInput"),
                ("ctrl-shift-tab".to_owned(), "!Input && !NumberInput"),
            ]
        );
        assert_eq!(
            command_binding_specs("menu:file:new-tab", &defaults, true, false),
            vec![("shift-cmd-n".to_owned(), "!Input && !NumberInput")]
        );
        assert_eq!(
            command_binding_specs("menu:file:close-tab", &defaults, true, false),
            // Cmd+Q stays macOS Quit: Close tab only has the primary Ctrl/Cmd+W.
            vec![
                ("cmd-w".to_owned(), "!Input && !NumberInput"),
            ]
        );

        let mut custom = BTreeMap::new();
        custom.insert(
            "move-tab-to-new-window".to_owned(),
            vec!["cmd+alt+n".to_owned(), "ctrl+alt+n".to_owned()],
        );
        assert_eq!(
            command_binding_specs("menu:file:move-tab-window", &custom, true, false),
            vec![
                ("ctrl-alt-n".to_owned(), "!Input && !NumberInput"),
                ("alt-cmd-n".to_owned(), "!Input && !NumberInput"),
            ]
        );
        // Suppressed when tabs are disabled or while capturing a shortcut.
        assert!(command_binding_specs("menu:file:new-tab", &defaults, false, false).is_empty());
        assert!(command_binding_specs("menu:file:new-tab", &defaults, true, true).is_empty());
    }
}
