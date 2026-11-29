//! Windows IME text hygiene (mirroring `gpui-fast-macos/src/typed_text.rs`).
//!
//! Vietnamese Telex/VNI and other input methods can occasionally emit C0 control characters
//! or DEL in `GCS_RESULTSTR` / `GCS_COMPSTR` when committing on a navigation key. Those
//! characters must never reach a text field as tofu/control boxes.
//!
//! Standalone test command:
//! `rustc --edition 2024 --test spikes/gpui-native/vendor/gpui-fast-windows/src/typed_text.rs -o /tmp/win_typed_text && /tmp/win_typed_text`

use std::borrow::Cow;

/// Whether `c` is a non-text control/key character that must be stripped from IME text.
pub fn is_key_char(c: char) -> bool {
    let u = c as u32;
    (u < 0x20 && !matches!(c, '\t' | '\n' | '\r')) || u == 0x7F
}

/// Return `text` without non-text control/key characters, and whether any were removed.
pub fn clean(text: &str) -> (Cow<'_, str>, bool) {
    if !text.chars().any(is_key_char) {
        return (Cow::Borrowed(text), false);
    }
    (
        Cow::Owned(text.chars().filter(|c| !is_key_char(*c)).collect()),
        true,
    )
}

/// Win32 virtual key codes for caret navigation keys that should commit an active
/// Vietnamese/IME composition cleanly before moving the caret.
pub fn is_navigation_vkey(vkey: u16) -> bool {
    matches!(
        vkey,
        0x21 // VK_PRIOR (PageUp)
            | 0x22 // VK_NEXT (PageDown)
            | 0x23 // VK_END
            | 0x24 // VK_HOME
            | 0x25 // VK_LEFT
            | 0x26 // VK_UP
            | 0x27 // VK_RIGHT
            | 0x28 // VK_DOWN
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_control_key_chars_and_keeps_vietnamese_text() {
        for ctrl in ['\u{0000}', '\u{0008}', '\u{001B}', '\u{001C}', '\u{001F}', '\u{007F}'] {
            let s = format!("tiếng Việt{ctrl}");
            assert_eq!(clean(&s), (Cow::Owned("tiếng Việt".to_owned()), true));
        }
        assert_eq!(clean("được\tnhé\n\r"), (Cow::Borrowed("được\tnhé\n\r"), false));
        assert!(is_navigation_vkey(0x25));
        assert!(is_navigation_vkey(0x27));
        assert!(!is_navigation_vkey(0x41));
    }
}
