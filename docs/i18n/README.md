# Translating MiRef

MiRef ships nine translations in `crates/ref-core/locales/<code>.json`: `vi`, `ja`, `zh-CN`, `zh-TW`, `ko`, `es`, `de`, `fr`, `pt-BR`. English is the source text and the built-in fallback.

## Catalog format

Each catalog is one JSON object. The key is the English source string exactly as it appears in the code. The value is the translation.

```json
{
  "Apply": "Anwenden",
  "Updated {count} images ({before} → {after}).": "{count} Bilder aktualisiert ({before} → {after})."
}
```

- Keep every `{placeholder}` (and `%0`–`%3` marker) exactly as written. The set must match the key.
- Keep UI labels short and reuse the wording the catalog already uses for the same concept (`vi-glossary.md` lists the Vietnamese terms).
- A key that is missing or has an empty value shows the English text.

## Make your own language pack (no rebuild)

1. In MiRef open **Settings → System → Export language template…**. It writes `{ "<English>": "<English>" }` for every string. (Developers: `ref_core::i18n::english_template_json()`.)
2. Translate the values and save the file as `lang/<code>.json`, for example `lang/de.json`. `<code>` is a language tag such as `de` or `pt-BR`.
3. Put the `lang/` folder next to the MiRef executable or in the MiRef config folder, then restart MiRef.

A pack overrides the built-in text of the language its code names, key by key, so it can hold just the strings you want to change. Codes must match `^[a-zA-Z]{2,3}(-[a-zA-Z0-9]{2,8})*$`; files over 2 MiB, files that are not a JSON object, and codes for languages MiRef does not ship are ignored. A later folder wins over an earlier one.

Traditional Chinese (`zh-TW`) is chosen for system locales `zh-Hant`, `zh-TW`, `zh-HK` and `zh-MO`; other `zh` locales use `zh-CN`.

## Contributing a built-in translation

Edit `crates/ref-core/locales/<code>.json`, then run:

```sh
python3 scripts/i18n_missing.py          # lists missing, stale, empty and mismatched-placeholder keys
cargo test -p ref-core --lib i18n        # catalogs_match_source_keys_and_placeholders
```

Both must be clean before a change is merged. Do not edit English strings in the code to fix a translation.
