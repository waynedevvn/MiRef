//! MiRef patch (2026-11-12): text that an input method sends for a key that is not text.
//!
//! Some input methods (Vietnamese Telex / VNI tools among them) commit an arrow key as its old Mac character
//! (U+001C–U+001F) or its AppKit function-key character (U+F700…) through `insertText:`. Inserted as typed, the
//! field shows "GS"-like boxes and the caret does not move. Those characters never reach a field: C0 controls other
//! than tab, newline and return, DEL, and the function-key range go; the key itself is then run as a key (it moves
//! the caret).
//!
//! The file stands alone, so its tests run without the crate's test features:
//! `rustc --edition 2024 --test vendor/gpui-fast-macos/src/typed_text.rs -o /tmp/typed_text && /tmp/typed_text`.

/// Whether `c` is a key, not text.
pub fn is_key_char(c: char) -> bool {
    let u = c as u32;
    // U+F8FF is the Apple logo (⌥⇧K), a real character: only U+F700–U+F7FF are AppKit's function keys.
    (u < 0x20 && !matches!(c, '\t' | '\n' | '\r')) || u == 0x7F || (0xF700..=0xF7FF).contains(&u)
}

/// `text` without its key characters, and whether it had any.
pub fn clean(text: &str) -> (std::borrow::Cow<'_, str>, bool) {
    if !text.chars().any(is_key_char) {
        return (std::borrow::Cow::Borrowed(text), false);
    }
    (std::borrow::Cow::Owned(text.chars().filter(|c| !is_key_char(*c)).collect()), true)
}

/// The keys an input method may have sent as text, which then run as keys.
pub fn is_navigation_key(key: &str) -> bool {
    matches!(key, "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "backspace" | "delete")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_characters_from_an_input_method_are_dropped_and_text_kept() {
        for arrow in ['\u{1C}', '\u{1D}', '\u{1E}', '\u{1F}', '\u{F700}', '\u{F703}', '\u{F729}', '\u{7F}', '\u{8}'] {
            let typed = format!("đ{arrow}");
            assert_eq!(clean(&typed), (std::borrow::Cow::Owned::<str>("đ".into()), true), "{arrow:?}");
        }
        assert_eq!(clean("a\tb\nc\r"), (std::borrow::Cow::Borrowed("a\tb\nc\r"), false));
        // The Apple logo and other private-use text stay.
        assert_eq!(clean("\u{F8FF}\u{E000}"), (std::borrow::Cow::Borrowed("\u{F8FF}\u{E000}"), false));
    }
}
