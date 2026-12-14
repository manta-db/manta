# manta-terminal

embedded PTY terminal widget used by coding agent tabs and interactive database CLI tabs in `manta-app`.

## modules

- `pty` — spawns and resizes child processes over `portable-pty`, strips inherited `MANTA_*` env vars before applying launch specs, and feeds output into `alacritty_terminal`.
- `view` — GPUI view rendering the terminal grid and forwarding keyboard, IME, clipboard, title, and footer events.
- `colors` — ANSI, 256-color, and truecolor palette resolution mapped to Manta's active theme.

## notes

- on Linux X11, IME input (Vietnamese, accents, CJK) relies on the workspace-patched `vendor/xim-ctext` and `vendor/zed-xim` crates; see [`../../vendor/PATCHES.md`](../../vendor/PATCHES.md).

## test

```bash
cargo test -p manta-terminal
```
