//! Safe decoding of JS input values (pointer, wheel, keyboard, platform, `ui::Value`).
//! Never panics on malformed or unexpected JS input.
use ref_core::gesture::Button;
use ref_core::{Platform, nav};

/// Decode `StartOptions.platform` (`"mac" | "windows" | "linux"`).
pub fn decode_platform(raw: &str) -> Platform {
    match raw.trim().to_ascii_lowercase().as_str() {
        "windows" | "win" => Platform::Windows,
        "linux" => Platform::Linux,
        _ => Platform::Mac,
    }
}

/// Decode DOM `PointerEvent.button` (`0` = primary, `1` = middle, `2` = secondary, `3` = back,
/// `4` = forward, `5` = pen eraser tip (acts as the primary button; see [`is_pen_eraser`]), others = aux).
/// Back is the core's `Mouse4` (`Aux`), forward its `Mouse5` (`Aux2`).
pub fn decode_button(button: i32) -> Button {
    match button {
        0 | 5 => Button::Left,
        1 => Button::Middle,
        2 => Button::Right,
        4 => Button::Aux2,
        _ => Button::Aux,
    }
}

/// Whether a pointer event is the stylus's eraser end (`PointerEvent.button == 5` on a pen).
pub fn is_pen_eraser(device: &str, button: i32) -> bool {
    device == "pen" && button == 5
}

/// Decode DOM `PointerEvent.pressure` into the core's normalized `0.0..=1.0` reading.
/// A missing/zero reading (mouse or a lifted pen) becomes `None`, so the core uses its `0.5` default.
pub fn decode_pressure(pressure: f64) -> Option<f32> {
    (pressure.is_finite() && pressure > 0.0).then(|| pressure.clamp(0.0, 1.0) as f32)
}

/// Decode modifier bitmask matching `ref_core::nav::{SHIFT, ALT, CTRL, CMD}`.
pub fn decode_mods(mods: u32) -> (bool, bool, bool, bool) {
    let bits = mods as u8;
    (
        bits & nav::SHIFT != 0,
        bits & nav::ALT != 0,
        bits & nav::CTRL != 0,
        bits & nav::CMD != 0,
    )
}

/// Character (Unicode scalar) offset of a UTF-16 offset into `text`, as the core counts text
/// positions. An offset inside a surrogate pair or past the end rounds to the next character.
pub fn utf16_to_chars(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (chars, c) in text.chars().enumerate() {
        if units >= utf16 {
            return chars;
        }
        units += c.len_utf16();
    }
    text.chars().count()
}

/// UTF-16 offset (a DOM text area's selection) of a character offset into `text`, clamped to the end.
pub fn chars_to_utf16(text: &str, chars: usize) -> usize {
    text.chars().take(chars).map(char::len_utf16).sum()
}

/// Normalize DOM `KeyboardEvent.key` (with `code` fallback for dead/Alt-mangled keys)
/// into the lowercase names expected by `ref_core::keys` and `ref_core::modes`.
pub fn normalize_key(key: &str, code: &str) -> String {
    match key {
        " " => return "space".into(),
        "Esc" | "Escape" => return "escape".into(),
        "Return" | "Enter" => return "enter".into(),
        "Del" | "Delete" => return "delete".into(),
        _ => {}
    }
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "space"
            | "escape"
            | "enter"
            | "backspace"
            | "delete"
            | "tab"
            | "arrowleft"
            | "arrowright"
            | "arrowup"
            | "arrowdown"
            | "pageup"
            | "pagedown"
            | "home"
            | "end"
            | "+"
            | "-"
            | "="
            | "?"
            | "/"
            | "["
            | "]"
    ) {
        return lower;
    }
    // Single ASCII alphanumeric character (e.g. "0", "f", "F" -> "f").
    if lower.len() == 1 && lower.is_ascii() {
        return lower;
    }
    // A single non-ASCII letter is its own lowercase key (`#162`): Cyrillic, Greek, Vietnamese, German ß …
    // `ref_core::keys` matches Unicode alphabetic chords. A Latin-range letter on a physical letter or digit
    // key may be an Option-mangled symbol (ƒ, å on macOS), so that one still falls back to the `code` below.
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_alphabetic()
    {
        let latin = ('\u{00C0}'..='\u{024F}').contains(&c) || ('\u{1E00}'..='\u{1EFF}').contains(&c);
        if !(latin && (code.starts_with("Key") || code.starts_with("Digit"))) {
            return c.to_lowercase().collect();
        }
    }
    // Fallback to physical `code` (useful when Option/Alt produces non-ASCII characters on macOS).
    if let Some(letter) = code.strip_prefix("Key")
        && letter.len() == 1
    {
        return letter.to_ascii_lowercase();
    }
    if let Some(digit) = code.strip_prefix("Digit")
        && digit.len() == 1
    {
        return digit.to_owned();
    }
    match code {
        "Space" => "space".into(),
        "Equal" => "=".into(),
        "Minus" => "-".into(),
        "BracketLeft" => "[".into(),
        "BracketRight" => "]".into(),
        _ => lower,
    }
}

/// Decode W8's `UiValue` encoding from a `JsValue`:
/// - `null` / `undefined` -> `Value::Click`
/// - `{ type: "doubleClick" }` -> `Value::DoubleClick`
/// - `boolean` -> `Value::Bool(b)`
/// - `string` -> `Value::Text(s)`
/// - `number` (finite) -> `Value::Number(n)`
/// - `[x, y]` (2 finite numbers) -> `Value::Point(x, y)`
#[cfg(target_arch = "wasm32")]
pub fn decode_ui_value(value: &wasm_bindgen::JsValue) -> Option<ref_core::ui::Value> {
    use js_sys::{Array, Reflect};
    use ref_core::ui::Value;
    use wasm_bindgen::{JsCast, JsValue};

    if value.is_null() || value.is_undefined() {
        return Some(Value::Click);
    }
    if let Some(b) = value.as_bool() {
        return Some(Value::Bool(b));
    }
    if let Some(s) = value.as_string() {
        return Some(Value::Text(s));
    }
    if let Some(n) = value.as_f64() {
        return n.is_finite().then_some(Value::Number(n));
    }
    if Array::is_array(value) {
        let arr: &Array = value.unchecked_ref();
        if arr.length() == 2 {
            let x = arr.get(0).as_f64()?;
            let y = arr.get(1).as_f64()?;
            if x.is_finite() && y.is_finite() {
                return Some(Value::Point(x as f32, y as f32));
            }
        }
        return None;
    }
    if value.is_object() {
        let kind = Reflect::get(value, &JsValue::from_str("type"))
            .ok()
            .and_then(|v| v.as_string());
        if kind.as_deref() == Some("doubleClick") {
            return Some(Value::DoubleClick);
        }
    }
    None
}

/// Pure JSON mirror of `decode_ui_value` for native tests.
#[cfg(test)]
pub(crate) fn decode_ui_json(value: &serde_json::Value) -> Option<ref_core::ui::Value> {
    use ref_core::ui::Value;
    match value {
        serde_json::Value::Null => Some(Value::Click),
        serde_json::Value::Bool(b) => Some(Value::Bool(*b)),
        serde_json::Value::String(s) => Some(Value::Text(s.clone())),
        serde_json::Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).map(Value::Number),
        serde_json::Value::Array(arr) if arr.len() == 2 => {
            let x = arr[0].as_f64()?;
            let y = arr[1].as_f64()?;
            (x.is_finite() && y.is_finite()).then_some(Value::Point(x as f32, y as f32))
        }
        serde_json::Value::Object(map)
            if map.get("type").and_then(|v| v.as_str()) == Some("doubleClick") =>
        {
            Some(Value::DoubleClick)
        }
        _ => None,
    }
}

/// Read the callback's state and token. Both fields use URL-safe alphabets.
pub(crate) fn auth_response<'a>(hash: &'a str, expected: &str) -> Option<Result<&'a str, ()>> {
    if hash.len() > 40 * 1024 {
        return None;
    }
    let mut state = None;
    let mut token = None;
    let mut error = None;
    for (name, value) in hash.strip_prefix('#')?.split('&').filter_map(|part| part.split_once('=')) {
        let slot = match name {
            "state" => &mut state,
            "id_token" => &mut token,
            "error" => &mut error,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    if state != Some(expected) {
        return None;
    }
    match (token, error) {
        (Some(token), None) => Some(Ok(token)),
        (None, Some(_)) => Some(Err(())),
        _ => None,
    }
}

/// Pick a thread target through the same visible-item hit test the canvas uses.
pub(crate) fn comment_selection(core: &ref_core::Core, at: [f64; 2]) -> Vec<String> {
    let Some(board) = core.board().filter(|_| core.board_visible()) else { return Vec::new(); };
    let camera = core.shown_camera();
    let visible: Vec<_> = board.items().into_iter().filter(|item| core.modes().shows(item))
        .map(|item| core.render_item(item)).collect();
    let items: Vec<_> = visible.iter().map(|item| item.as_ref()).collect();
    ref_core::select::hit_any_at(&items, camera.to_world(at), camera.zoom)
        .map(|index| items[index].id.clone()).into_iter().collect()
}

/// The core verifies the JWT. Here the expiry claim is used only to decide cache freshness.
pub(crate) fn auth_expiry_ms(token: &str) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Claims { exp: u64 }

    let payload = token.split('.').nth(1)?;
    let mut bytes = Vec::with_capacity(payload.len() * 3 / 4);
    let mut acc = 0u16;
    let mut bits = 0;
    for byte in payload.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
    }
    serde_json::from_slice::<Claims>(&bytes).ok()?.exp.checked_mul(1000)
}

pub(crate) fn oauth_query(value: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn random_auth_state() -> Option<String> {
    use js_sys::{Function, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};

    let crypto = Reflect::get(&js_sys::global(), &JsValue::from_str("crypto")).ok()?;
    let random: Function = Reflect::get(&crypto, &JsValue::from_str("getRandomValues")).ok()?.dyn_into().ok()?;
    let bytes = Uint8Array::new_with_length(32);
    random.call1(&crypto, &bytes).ok()?;
    Some(ref_keep::encode_hex(&bytes.to_vec()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn random_auth_state() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::ui::Value;
    use serde_json::json;

    #[test]
    fn decodes_all_w8_ui_values() {
        assert_eq!(decode_ui_json(&json!(null)), Some(Value::Click));
        assert_eq!(decode_ui_json(&json!({"type": "doubleClick"})), Some(Value::DoubleClick));
        assert_eq!(decode_ui_json(&json!(true)), Some(Value::Bool(true)));
        assert_eq!(decode_ui_json(&json!("hello")), Some(Value::Text("hello".into())));
        assert_eq!(decode_ui_json(&json!(42.5)), Some(Value::Number(42.5)));
        assert_eq!(decode_ui_json(&json!([0.25, 0.75])), Some(Value::Point(0.25, 0.75)));
        assert_eq!(decode_ui_json(&json!({"type": "unknown"})), None);
        assert_eq!(decode_ui_json(&json!([1.0])), None);
    }

    #[test]
    fn decodes_mouse_buttons_and_the_pen_eraser() {
        assert_eq!(decode_button(3), Button::Aux, "back is Mouse4");
        assert_eq!(decode_button(4), Button::Aux2, "forward is Mouse5");
        assert_eq!(decode_button(5), Button::Left, "the eraser end presses like the primary button");
        assert!(is_pen_eraser("pen", 5));
        assert!(!is_pen_eraser("mouse", 5) && !is_pen_eraser("pen", 0));
    }

    #[test]
    fn decodes_pen_pressure_and_falls_back_for_missing_readings() {
        assert!((decode_pressure(0.72).unwrap() - 0.72).abs() < 1e-6);
        assert_eq!(decode_pressure(2.0), Some(1.0));
        assert_eq!(decode_pressure(0.0), None);
        assert_eq!(decode_pressure(-1.0), None);
        assert_eq!(decode_pressure(f64::NAN), None);
    }

    #[test]
    fn normalizes_dom_keys_and_mods() {
        assert_eq!(normalize_key(" ", "Space"), "space");
        assert_eq!(normalize_key("Escape", "Escape"), "escape");
        assert_eq!(normalize_key("Return", "Enter"), "enter");
        assert_eq!(normalize_key("Del", "Delete"), "delete");
        assert_eq!(normalize_key("ArrowLeft", "ArrowLeft"), "arrowleft");
        assert_eq!(normalize_key("ArrowRight", "ArrowRight"), "arrowright");
        assert_eq!(normalize_key("+", "Equal"), "+");
        assert_eq!(normalize_key("=", "Equal"), "=");
        assert_eq!(normalize_key("-", "Minus"), "-");
        assert_eq!(normalize_key("F", "KeyF"), "f");
        assert_eq!(normalize_key("ƒ", "KeyF"), "f");
        assert_eq!(normalize_key("0", "Digit0"), "0");
        // Unicode letter chords (`#162`): non-Latin layouts keep their own letter, Option-mangled Latin falls back.
        assert_eq!(normalize_key("Ф", "KeyA"), "ф");
        assert_eq!(normalize_key("ß", "Minus"), "ß");
        assert_eq!(normalize_key("ế", "Digit1"), "1");
        assert_eq!(normalize_key("ế", "KeyE"), "e");
        assert_eq!(decode_mods(nav::SHIFT as u32 | nav::CMD as u32), (true, false, false, true));
    }

    #[test]
    fn utf16_offsets_map_to_core_characters_and_back() {
        let text = "a😀é\nb";
        // a(1) 😀(2 units) é(1) \n(1) b(1)
        assert_eq!(utf16_to_chars(text, 0), 0);
        assert_eq!(utf16_to_chars(text, 1), 1);
        assert_eq!(utf16_to_chars(text, 3), 2);
        assert_eq!(utf16_to_chars(text, 2), 2, "inside a surrogate pair rounds up");
        assert_eq!(utf16_to_chars(text, 6), 5);
        assert_eq!(utf16_to_chars(text, 99), 5);
        for chars in 0..=5 {
            assert_eq!(utf16_to_chars(text, chars_to_utf16(text, chars)), chars);
        }
        assert_eq!(chars_to_utf16(text, 2), 3);
        assert_eq!(chars_to_utf16(text, 99), 6);
    }
}
