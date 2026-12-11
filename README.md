# manta

<p align="center">
  <img src="crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
</p>

<p align="center">
  <a href="#install">install</a> · <a href="#agent-cli">agent cli</a> · <a href="#build">build</a> · <a href="#development">development</a> · <a href="#license">license</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-666666?labelColor=333333" alt="AGPL-3.0-or-later license" /></a>
  <a href="https://github.com/manta-db/manta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/manta-db/manta/ci.yml?branch=main&label=ci&labelColor=333333" alt="CI status" /></a>
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/v/release/manta-db/manta?label=release&labelColor=333333&color=666666" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/platform-linux%20%7C%20macos%20%7C%20windows-666666?labelColor=333333" alt="Platforms: Linux, macOS, Windows" />
  <a href="https://github.com/manta-db/manta/stargazers"><img src="https://img.shields.io/github/stars/manta-db/manta?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
</p>

---

**the native database workspace where coding agents work on your data — and every write waits for you.**

- **reads run, writes wait** — agents reach your database only through the `manta` cli (or built-in `manta mcp` stdio server) over native local IPC (Unix domain sockets on Linux/macOS, owner-restricted Named Pipes on Windows). every statement across all 9 engines (SQL, MongoDB MQL, Redis CLI) is classified before it reaches the driver: reads execute immediately, mutations pause in an approval drawer with a stated reason and optional preview until you accept or reject them.
- **one policy per connection** — set each connection to read-only, approval required (the default), or auto-approve.
- **runs what you already run** — Claude Code, Codex, Gemini CLI, OpenCode, Antigravity (`agy`), Cursor Agent, Aider, Goose, Devin, Pi, or saved Custom CLI profiles in Settings → AI Agents. manta puts your agent's terminal beside your tables and wires engine-tailored instructions and ephemeral MCP cleanly without touching your Git repository.
- **one workspace per database** — schema explorer, sql editor (highlighting, parameters, run history, saved queries), editable data grid with foreign-key peeking, structure editor with staged ddl preview, tree-based `EXPLAIN` viewer, and csv/json/sql export.
- **four engines, encrypted connections** — sqlite (optional sqlcipher build), postgresql, mysql, and mariadb, with ssh tunnels, tls, and secrets stored in the system keyring.
- **native rust + gpui, no electron** — gpu-rendered desktop app with a command palette and keyboard shortcuts throughout.

---

## install

### linux and macos

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

linux builds are x86_64 and need a desktop session with a working vulkan driver. macos builds are apple silicon and intel.

the installer puts `manta-app` and the `manta` cli in `~/.local/bin`; add that folder to your `PATH` if it asks. on linux the app lives in `~/.local/share/manta` with a launcher entry; on macos in `~/Applications/Manta.app`. run it again to update.

### windows

run in powershell on x64 windows 10 1803 or newer:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

manta appears in the start menu, and `%LOCALAPPDATA%\Programs\Manta` is added to your user `PATH`; open a new terminal to pick it up. uninstall from **settings → apps → installed apps**.

the installers download and run code; read [install.sh](packaging/install.sh) or [install.ps1](packaging/install.ps1) first if you prefer. set `MANTA_VERSION=0.1.0` to install a given version.

### packages

download installers and portable builds from [GitHub Releases](https://github.com/manta-db/manta/releases):

| platform | package | install |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` |
| Linux (universal) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` |
| macOS (Apple Silicon / Intel) | `.dmg` | open `Manta-*-macos-*.dmg` and drag `Manta.app` to `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | run `manta-*-setup.exe`, or unzip `manta-*-portable.zip` |

every package bundles `manta-app` and the `manta` cli side by side, with `SHA256SUMS.txt` attached to each release.

> **note:** the `manta` agent bridge, CLI, and built-in MCP server work natively across Linux, macOS (Unix domain sockets) and Windows (owner-restricted Named Pipes). macOS and Windows release binaries are not yet notarized / Authenticode-signed.

## agent cli

agents launched from a workspace get a `manta` cli wired to that connection:

```text
manta status
manta schema [object]
manta query <sql> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
```

`manta query` accepts read statements only. `manta mutate` files a write request in the approval drawer and returns an approval id; the agent then calls `manta wait` for the outcome. every command accepts `--json`. exit codes: `0` ok, `1` error or blocked, `2` rejected, `3` pending, `4` expired or cancelled.

## build

on Linux (Ubuntu/Debian), install the system libraries first:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

on macOS install Xcode Command Line Tools (`xcode-select --install`); on Windows install the Visual Studio C++ Build Tools.

build the app and cli together so `manta` sits next to `manta-app`:

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

agents launched from the app look for the `manta` binary beside `manta-app`; without it, the agent tab shows a warning and agents cannot reach the database.

<details>
<summary>linux desktop entry & build notes</summary>

### desktop entry

packaged Linux builds (`.deb`, `.rpm`, `.pkg.tar.zst`) install the desktop entry and icons automatically. source builds create `~/.local/share/applications/manta.desktop` and a 256px icon on first launch, pointing `Exec=` at the binary you ran, unless a system-wide `manta.desktop` already exists. to install every icon size instead, so launchers, docks, and Wayland match the app id `manta`:

```bash
for s in 16 24 32 48 64 128 256 512; do
  install -Dm644 crates/manta-app/assets/logo/desktop/manta-$s.png \
    ~/.local/share/icons/hicolor/${s}x${s}/apps/manta.png
done
install -Dm644 crates/manta-app/assets/logo/manta.desktop ~/.local/share/applications/manta.desktop
```

`Exec=manta-app` expects the binary on `PATH`; edit the entry otherwise.

### notes

- **vendored XIM crates** — `vendor/xim-ctext` and `vendor/zed-xim` are patched copies wired via `[patch.crates-io]`. they fix Vietnamese `đ` showing as `ð`, accent and CJK decoding, and a crash on malformed IME input under X11; see [`vendor/PATCHES.md`](vendor/PATCHES.md).
- **sqlcipher** — encrypted SQLite databases require the `sqlcipher` feature of `manta-drivers` instead of the default `sqlite` feature (mutually exclusive; builds vendored OpenSSL, which needs `perl`):
  `cargo build -p manta-drivers --no-default-features --features sqlcipher,postgres,mysql`.
  to build the app with SQLCipher, switch that dependency feature in `crates/manta-app/Cargo.toml`.

</details>

## agent instructions

if you are an ai agent helping with this repository, read [`CLAUDE.md`](./CLAUDE.md) before making changes and [`CONTRIBUTING.md`](./CONTRIBUTING.md) before opening issues or PRs.

## development

bug reports and pull requests are welcome — read [`CONTRIBUTING.md`](./CONTRIBUTING.md) and open an issue before starting a large change.

test one crate at a time (a workspace-wide `cargo test` needs a lot of disk space):

```bash
cargo test -p manta-app
```

## license

Manta is free and open-source software, licensed under the [GNU Affero General Public License v3.0 or later](LICENSE) (`AGPL-3.0-or-later`).

the name "Manta" and the Manta logo are covered separately by [`TRADEMARKS.md`](TRADEMARKS.md) (AGPL section 7(e)). forks and modified builds must use a different name and icon.

<details>
<summary>third-party notices</summary>

- PostgreSQL, SQLite, MariaDB, MySQL, Claude, and Codex are trademarks of their respective owners. Manta is not affiliated with or endorsed by them.
- bundled database engine and coding agent logos (`crates/manta-app/assets/brand`, Simple Icons CC0 and LobeHub MIT) are used only to identify engines and agents; see [`NOTICE.md`](crates/manta-app/assets/brand/NOTICE.md).
- embedded fonts Geist and JetBrains Mono are licensed under the SIL Open Font License 1.1 (license texts live in `crates/manta-app/assets/fonts`).
- `vendor/xim-ctext` and `vendor/zed-xim` are upstream MIT crates; manta's patches to them (the COMPOUND_TEXT decoder and `decode_text`) are adapted from [herdr-app](https://github.com/herdrdev/herdr-app), licensed under Apache-2.0. see [`vendor/PATCHES.md`](vendor/PATCHES.md).
- `crates/manta-app/src/ui/button.rs` is ported from [gpui-component](https://github.com/longbridge/gpui-component) 0.11.0, licensed under Apache-2.0.
- `crates/manta-app/src/ui/switch.rs` is ported from [gpui-component](https://github.com/longbridge/gpui-component) 0.11.0, licensed under Apache-2.0.

</details>
