# manta-terminal

embedded terminal widget used by agent tabs in `manta-app`.

## modules

- `pty` — spawns and resizes child processes over `portable-pty`, feeding bytes into `alacritty_terminal`.
- `view` — GPUI view rendering the terminal grid and forwarding keyboard, IME, and clipboard input.
- `colors` — terminal ANSI color palette mapped to Manta's theme.

## notes

- on Linux X11, IME input (Vietnamese, accents, CJK) relies on the workspace-patched `vendor/xim-ctext` and `vendor/zed-xim` crates; see [`../../vendor/PATCHES.md`](../../vendor/PATCHES.md).

## test

```bash
cargo test -p manta-terminal
```
