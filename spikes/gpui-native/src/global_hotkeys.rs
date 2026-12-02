//! System-wide hotkeys over `global-hotkey` (`#161`).
//!
//! `sync` runs on the main thread (it is called from effect handling): the crate needs the manager
//! created there on macOS (Carbon) and on the thread that pumps Win32 messages on Windows. A chord
//! another app or the OS already holds is reported per chord through [`failures`] and never panics.
//! Fired hotkeys reach the app as `Event::GlobalShortcut` through the handler given to [`listen`].
#![allow(dead_code)]

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use ref_core::Platform;
use ref_core::action::Action;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

/// Shown inline in the Shortcuts panel when the OS or another app owns the chord.
pub(crate) const IN_USE: &str = "In use by system";
/// The chord's key has no system-wide equivalent (e.g. a non-Latin letter).
pub(crate) const UNSUPPORTED: &str = "Unsupported key";
/// A bare key would be swallowed in every other app.
pub(crate) const NEEDS_MODIFIER: &str = "Needs a modifier";
/// Two Global actions share the chord; the first one keeps it.
pub(crate) const DUPLICATE: &str = "Used by another Global shortcut";

/// Registered hotkey id → action; read from whatever thread the crate delivers events on.
static ACTIONS: Mutex<Option<HashMap<u32, Action>>> = Mutex::new(None);
static FAILURES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

thread_local! {
    /// The manager and the hotkeys it holds; lives on the main thread only.
    static MANAGER: RefCell<Option<(GlobalHotKeyManager, Vec<HotKey>)>> = const { RefCell::new(None) };
}

/// Convert a MiRef chord spec (`"mod+shift+k"`) to a system hotkey for `platform`.
pub(crate) fn to_hotkey(spec: &str, platform: Platform) -> Result<HotKey, &'static str> {
    let chord = ref_core::keys::parse_for(spec, platform).ok_or(UNSUPPORTED)?;
    let key = match chord.key.as_str() {
        "+" => "=",
        "arrowup" => "up",
        "arrowdown" => "down",
        "arrowleft" => "left",
        "arrowright" => "right",
        other => other,
    };
    // `HotKey` parses `Code` names and single printable characters; feed it the key alone.
    let code = if key.chars().all(|c| c.is_ascii_graphic()) {
        key.parse::<HotKey>().map(|h| h.key).map_err(|_| UNSUPPORTED)?
    } else {
        return Err(UNSUPPORTED);
    };
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::META, chord.cmd);
    mods.set(Modifiers::CONTROL, chord.ctrl);
    mods.set(Modifiers::ALT, chord.alt);
    mods.set(Modifiers::SHIFT, chord.shift);
    let function_key = matches!(code, Code::F1 | Code::F2 | Code::F3 | Code::F4 | Code::F5 | Code::F6 | Code::F7
        | Code::F8 | Code::F9 | Code::F10 | Code::F11 | Code::F12 | Code::F13 | Code::F14 | Code::F15
        | Code::F16 | Code::F17 | Code::F18 | Code::F19 | Code::F20 | Code::F21 | Code::F22 | Code::F23 | Code::F24);
    if !function_key && !(chord.cmd || chord.ctrl || chord.alt) {
        return Err(NEEDS_MODIFIER);
    }
    Ok(HotKey::new(Some(mods), code))
}

/// The hotkeys to register and the chords that cannot be (chord spec, reason).
fn plan(bindings: &[(Action, String)], platform: Platform) -> (Vec<(HotKey, Action)>, Vec<(String, String)>) {
    let mut keep: Vec<(HotKey, Action)> = Vec::new();
    let mut failed = Vec::new();
    for (action, spec) in bindings {
        match to_hotkey(spec, platform) {
            Ok(hotkey) if keep.iter().any(|(h, _)| h.id() == hotkey.id()) => failed.push((spec.clone(), DUPLICATE.into())),
            Ok(hotkey) => keep.push((hotkey, *action)),
            Err(reason) => failed.push((spec.clone(), reason.into())),
        }
    }
    (keep, failed)
}

/// Register exactly `bindings` (action, chord spec), unregistering the rest.
pub(crate) fn sync(bindings: Vec<(Action, String)>) {
    let (wanted, mut failed) = plan(&bindings, Platform::current());
    let specs: HashMap<u32, String> = bindings
        .iter()
        .filter_map(|(_, spec)| Some((to_hotkey(spec, Platform::current()).ok()?.id(), spec.clone())))
        .collect();
    let mut actions = HashMap::new();
    MANAGER.with_borrow_mut(|slot| {
        if slot.is_none() {
            if wanted.is_empty() {
                return;
            }
            match GlobalHotKeyManager::new() {
                Ok(manager) => *slot = Some((manager, Vec::new())),
                Err(error) => {
                    let reason = error.to_string();
                    failed.extend(wanted.iter().map(|(h, _)| (specs.get(&h.id()).cloned().unwrap_or_default(), reason.clone())));
                    return;
                }
            }
        }
        let Some((manager, registered)) = slot.as_mut() else { return };
        // Unregister everything first: a chord can move from one action to another.
        for hotkey in registered.drain(..) {
            let _ = manager.unregister(hotkey);
        }
        for (hotkey, action) in &wanted {
            match manager.register(*hotkey) {
                Ok(()) => {
                    registered.push(*hotkey);
                    actions.insert(hotkey.id(), *action);
                }
                Err(_) => failed.push((specs.get(&hotkey.id()).cloned().unwrap_or_default(), IN_USE.into())),
            }
        }
    });
    *ACTIONS.lock().unwrap_or_else(|e| e.into_inner()) = Some(actions);
    *FAILURES.lock().unwrap_or_else(|e| e.into_inner()) = failed;
}

/// Chords that failed to register (chord spec, reason) since the last `sync`.
pub(crate) fn failures() -> Vec<(String, String)> {
    FAILURES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The action a fired hotkey stands for (presses only; releases are ignored).
fn action_for(event: &GlobalHotKeyEvent) -> Option<Action> {
    if event.state() != HotKeyState::Pressed {
        return None;
    }
    ACTIONS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&event.id()).copied()
}

/// Deliver every fired Global shortcut to `on_event` as `Event::GlobalShortcut`. Call once at startup,
/// before the first `sync`; `on_event` may run on a background thread (X11) or the main thread.
pub(crate) fn listen(on_event: impl Fn(ref_core::Event) + Send + Sync + 'static) {
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if let Some(action) = action_for(&event) {
            on_event(ref_core::Event::GlobalShortcut(action));
        }
    }));
}

/// macOS: whether MiRef is trusted for Accessibility; `prompt` opens the system "Grant access" dialog
/// when it is not (only ever on the user's "Grant Accessibility…" click). Other platforms need no grant.
pub(crate) fn accessibility_trusted(prompt: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::ax_trusted(prompt)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = prompt;
        true
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFIndex = isize;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        static kAXTrustedCheckOptionPrompt: CFTypeRef;
        fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFBooleanFalse: CFTypeRef;
        // Declared as in `platform/macos.rs` so the two extern blocks agree.
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFDictionaryCreate(
            allocator: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            count: CFIndex,
            key_callbacks: *const u8,
            value_callbacks: *const u8,
        ) -> CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
    }

    pub(super) fn ax_trusted(prompt: bool) -> bool {
        // SAFETY: the statics are framework constants; the dictionary is created, passed and released here.
        unsafe {
            let keys = [kAXTrustedCheckOptionPrompt];
            let values = [if prompt { kCFBooleanTrue } else { kCFBooleanFalse }];
            let options = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            let trusted = AXIsProcessTrustedWithOptions(options) != 0;
            if !options.is_null() {
                CFRelease(options);
            }
            trusted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_specs_map_to_system_hotkeys() {
        let mac = |spec| to_hotkey(spec, Platform::Mac);
        let win = |spec| to_hotkey(spec, Platform::Windows);
        let hk = |mods, code| Ok(HotKey::new(Some(mods), code));
        assert_eq!(mac("mod+shift+k"), hk(Modifiers::META | Modifiers::SHIFT, Code::KeyK));
        assert_eq!(win("mod+shift+k"), hk(Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyK));
        assert_eq!(mac("alt+arrowup"), hk(Modifiers::ALT, Code::ArrowUp));
        assert_eq!(mac("ctrl+alt+space"), hk(Modifiers::CONTROL | Modifiers::ALT, Code::Space));
        assert_eq!(mac("mod++"), hk(Modifiers::META, Code::Equal));
        assert_eq!(mac("f5"), hk(Modifiers::empty(), Code::F5), "function keys may stand alone");
        assert_eq!(mac("k"), Err(NEEDS_MODIFIER));
        assert_eq!(mac("shift+k"), Err(NEEDS_MODIFIER));
        assert_eq!(mac("mod+ж"), Err(UNSUPPORTED));
    }

    #[test]
    fn plan_reports_each_failed_chord_once() {
        use ref_core::action::Action;
        let bindings = vec![
            (Action::Undo, "mod+shift+u".to_string()),
            (Action::Redo, "mod+shift+u".to_string()),
            (Action::Copy, "c".to_string()),
        ];
        let (keep, failed) = plan(&bindings, Platform::Mac);
        assert_eq!(keep.len(), 1);
        assert_eq!(keep[0].1, Action::Undo, "the first Global action keeps a shared chord");
        assert_eq!(failed, vec![("mod+shift+u".into(), DUPLICATE.into()), ("c".into(), NEEDS_MODIFIER.into())]);
    }
}
