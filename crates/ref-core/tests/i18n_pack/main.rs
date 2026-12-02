//! Drop-in language packs: `register_pack` overrides built-in strings per key (own binary: it mutates process state).
use ref_core::i18n::{register_pack, set_lang, tr, Lang};

#[test]
fn registered_pack_overrides_only_its_language_and_keys() {
    assert_eq!(register_pack("../vi", "{}"), None, "unsafe code");
    assert_eq!(register_pack("xx", "{}"), None, "unshipped language");
    assert_eq!(register_pack("vi", "[]"), None, "not an object");
    assert_eq!(register_pack("vi-VN", r#"{"Apply": "Dùng thử"}"#), Some(Lang::Vi));

    set_lang(Lang::Vi);
    assert_eq!(tr("Apply"), "Dùng thử");
    assert_eq!(tr("Dark"), "Tối", "keys outside the pack keep the built-in text");
    set_lang(Lang::De);
    assert_eq!(tr("Apply"), "Anwenden");
}
