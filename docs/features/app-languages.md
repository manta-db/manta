# App Languages

The desktop app shows its own text in 14 languages: English, Vietnamese, Chinese (Simplified and Traditional), Japanese, Korean, Spanish, Portuguese (Brazil), French, German, Russian, Ukrainian, Turkish and Arabic. The user picks one in Settings → Appearance → Language; the default follows the operating system.

## Key files
- `crates/manta-app/src/i18n.rs`: `Language`, `tr`, `trf!`, `mark`, `fill` and `set_language`.
- `crates/manta-app/locales/<tag>.json`: one catalog per language, `{"English text": "Translation"}`, embedded in the binary and read on first use.
- `crates/manta-app/src/ui/theme_runtime.rs`: `init_theme` applies the saved language at startup; `set_language_pref` changes and saves it. Both also set the language of the texts built into gpui-component.
- `crates/manta-app/src/ui/prefs.rs`: `UiPrefs.language` (`None` follows the system).
- `crates/manta-app/tests/app_languages.rs`: compares the catalogs with the source.

## Add or change a text
1. Wrap it: `tr("New query")`, or `trf!("Delete {count} rows", count = n)` for values. In a `const`, write `mark("New query")` and call `tr` where the text is shown.
2. Add the text and its translation to every file in `locales/`. Remove texts that are no longer used.
3. Run `cargo test -p manta-app --test app_languages`. It lists missing, unused and mismatched entries.

## Rules
- Texts that `manta-core` declares (connection form fields, agent permission modes) are translated where the app shows them. `core_texts` in the test lists them.
- The English text is the key. Changing it means changing the key in all catalogs.
- Translate whole phrases. Do not build a sentence from pieces, and write the singular and the plural as two texts (`"1 row"` and `"{count} rows"`). The catalogs have one plural form, so languages with several word it neutrally.
- A text without a translation shows in English.
- Compare, save and send ids or the English text, never the result of `tr`.
- These stay English: SQL and command keywords, errors that come from a database or a tool, logs, the `manta` CLI, everything an AI agent reads, theme and product names, and the descriptions of Redis commands and MongoDB operators.
- The library and its tests read English, because only app startup sets a language.

## Limits
- Arabic text is translated, but the layout is not mirrored to right-to-left, and a paragraph that wraps can lose a few pixels at its left edge.
- The command palette and the "+" menu search the translated titles, not the English ones.
- Chinese, Japanese, Korean and Arabic use the fonts of the system. On Linux, `cjk_font_fallbacks` picks the Noto Sans CJK variant of the chosen language. A Linux system without them shows boxes.
- A text that a view has stored, such as the placeholder of an open input, changes when the view is opened again.
