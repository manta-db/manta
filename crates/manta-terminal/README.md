# manta-terminal

embedded terminal widget used by agent tabs in `manta-app`.

## modules

- `pty` — spawns and resizes child processes over `portable-pty`, feeding bytes into `alacritty_terminal`.
- `view` — GPUI view rendering the terminal grid and forwarding keyboard, IME, and clipboard input.
- `colors` — terminal ANSI color palette mapped to Manta's theme.

## notes

- on Linux X11, Vietnamese (`COMPOUND_TEXT`) IME stability relies on the workspace-patched `vendor/xim-ctext` crate; see [`../../vendor/xim-ctext/PATCHED.md`](../../vendor/xim-ctext/PATCHED.md).

## test

```bash
cargo test -p manta-terminal
```
