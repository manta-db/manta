# Patched xim-ctext 0.3.0

Vendored copy of [xim-ctext](https://crates.io/crates/xim-ctext) 0.3.0 (MIT, Riey,
https://github.com/Riey/xim-rs), wired in through `[patch.crates-io]` in the root `Cargo.toml`.

## What changed

`compound_text_to_utf8` in `src/lib.rs`:

- Unescaped bytes are decoded as ISO-8859-1 (Latin-1), the X11 COMPOUND_TEXT default.
- `ESC % G` .. `ESC % @` segments are decoded as UTF-8.
- Input starting with `ESC $` (legacy CJK designations) still goes through the original
  decoder; nothing else returns an error.
- Unit tests `latin1_default` and `mixed_latin1_then_utf8` cover the new behaviour.

## Why

ibus (via XIM) sends preedit/commit strings as COMPOUND_TEXT with unescaped Latin-1 bytes,
e.g. the Vietnamese preedit "gê" arrives as `[0x67, 0xEA]`. Upstream decodes unescaped text as
UTF-8, returns an error, and `zed-xim` then panics with `.expect("Encoding Error")`, so GPUI
apps crash on the first Vietnamese keystroke under X11. Worth upstreaming to Riey/xim-rs.

The `[workspace]` table at the end of `Cargo.toml` keeps this crate standalone, so
`cargo test` works inside this directory; the root workspace also lists it in `exclude`.
