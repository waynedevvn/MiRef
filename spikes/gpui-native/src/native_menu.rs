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
    cx.on_action(|_: &Quit, cx| cx.defer(crate::window_host::request_quit));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, gpui_kit::Window::minimize_window));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, gpui_kit::Window::zoom_window));
    cx.on_action(|_: &ToggleFullScreen, cx| with_active_window(cx, gpui_kit::Window::toggle_fullscreen));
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
    out.push(build_window_menu(fullscreen));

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

fn build_window_menu(fullscreen: bool) -> Menu {
    let fs_label = if fullscreen {
        tr("Exit full screen")
    } else {
        tr("Enter full screen")
    };
    Menu::new(tr("Window").into_owned()).items([
        MenuItem::action(tr("Minimize").into_owned(), Minimize),
        MenuItem::action(tr("Zoom").into_owned(), Zoom),
        MenuItem::separator(),
        MenuItem::action(fs_label.into_owned(), ToggleFullScreen),
    ])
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
            vec![("cmd-t".to_owned(), "!Input && !NumberInput")]
        );
        assert_eq!(
            command_binding_specs("menu:file:close-tab", &defaults, true, false),
            vec![("cmd-w".to_owned(), "!Input && !NumberInput")]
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
