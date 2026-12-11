# Vendored crate patches

Every crate under `vendor/` is a crates.io release carrying a few fixes manta needs before
upstream ships them. Each crate is wired in through `[patch.crates-io]` in the root
`Cargo.toml` and listed in its `exclude`. This file is the one record of what we changed.

## Replay rule

1. One pristine import commit with the exact crates.io tarball contents (minus `.cargo-ok`,
   `.cargo_vcs_info.json`, `.github/`, `.vscode/`, `Cargo.lock`):
   `chore(vendor): import <crate> <version>`.
2. One commit per patch: `fix(vendor): <what it does>`. Every patched spot carries a
   `// MANTA: <why>` comment (`# MANTA:` in TOML), so `grep -rn MANTA: vendor` lists them all.
3. To upgrade: import the new pristine tarball, replay the `fix(vendor):` commits, and drop
   any patch upstream now has. Record dropped patches below with proof.

## Summary

| Crate | Path | Base version | Patches |
| --- | --- | --- | ---: |
| `xim-ctext` | `vendor/xim-ctext` | `0.3.0` | 1 |
| `zed-xim` | `vendor/zed-xim` | `0.4.0-zed` | 1 |

## `xim-ctext` (`vendor/xim-ctext`, base `0.3.0`)

Pristine import: `chore(vendor): import xim-ctext 0.3.0`. The tarball ships no license
file; `LICENSE` is the upstream MIT text.

| ID | Commit | What | Why | Upstream status | Test | Delete when |
| --- | --- | --- | --- | --- | --- | --- |
| XC1 | `fix(vendor): decode every COMPOUND_TEXT charset so đ no longer shows as ð` | Replaces the UTF-8-only `compound_text_to_utf8` with a full COMPOUND_TEXT decoder: ASCII + ISO-8859-1 by default, ISO-8859-2..16 via `ESC -`, UTF-8 via `ESC % G` .. `ESC % @`, CJK `ESC $` in GL/GR, `ESC ( B` reset; malformed or truncated input returns an error, never panics. | ibus over XIM sends `đ` as Latin-2 (`ESC - B`, `0xF0`); it showed as `ð`. Accents and CJK commits failed to decode. | Missing in `0.3.0`. | `cargo test --manifest-path vendor/xim-ctext/Cargo.toml` (`vietnamese_d_with_stroke_is_latin2`, `malformed_and_truncated_input_never_panics`, …) | Upstream `xim-ctext` ships an equivalent decoder and the `zed-xim` we use depends on that release. |

Source: adapted from herdr-app's vendored `xim-ctext` (Apache-2.0).

## `zed-xim` (`vendor/zed-xim`, base `0.4.0-zed`)

Pristine import: `chore(vendor): import zed-xim 0.4.0-zed`. `Cargo.toml` also patches
`xim-ctext` to `../xim-ctext`, so a standalone `cargo test` here uses XC1; manta's own
build ignores it and uses the root patch.

| ID | Commit | What | Why | Upstream status | Test | Delete when |
| --- | --- | --- | --- | --- | --- | --- |
| X1 | `fix(vendor): log malformed XIM text instead of crashing` | Adds `decode_text` in `src/client.rs`: logs a warning and drops the text (empty string) instead of `.expect("Encoding error")` at the three COMPOUND_TEXT call sites, so raw escape bytes never reach a terminal as keystrokes; also `AttributeBuilder<'_>` elided lifetimes and `let _ =` on `handle_reset_ic`. | Any byte sequence the decoder rejects crashed manta on X11. | Missing in `0.4.0-zed`. | `cargo test --manifest-path vendor/zed-xim/Cargo.toml --lib --features x11rb-client` (`malformed_server_text_is_dropped_not_fatal`) | A newer `zed-xim` used by `gpui-pre-linux` stops panicking on decode errors. |

Source: adapted from herdr-app's vendored `zed-xim` (Apache-2.0); herdr falls back to `from_utf8_lossy`, manta drops the text instead.

## Dropped patches

| Crate | Patch | Why dropped | Proof |
| --- | --- | --- | --- |
