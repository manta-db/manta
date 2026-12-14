# manta

<p align="center">
  <a href="https://mantadb.dev">
    <img src="crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<p align="center">
  <strong>the native database workspace where coding agents work on your data — and every write waits for you.</strong>
</p>

<p align="center">
  <a href="https://mantadb.dev">website</a> · <a href="#features">features</a> · <a href="#install">install</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#build">build</a> · <a href="#development">development</a> · <a href="#security">security</a> · <a href="#license">license</a>
</p>

<p align="center">
  <a href="https://mantadb.dev"><img src="https://img.shields.io/badge/web-mantadb.dev-666666?labelColor=333333" alt="mantadb.dev" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-666666?labelColor=333333" alt="AGPL-3.0-or-later license" /></a>
  <a href="https://github.com/manta-db/manta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/manta-db/manta/ci.yml?branch=main&label=ci&labelColor=333333" alt="CI status" /></a>
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/v/release/manta-db/manta?label=release&labelColor=333333&color=666666" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/platform-linux%20%7C%20macos%20%7C%20windows-666666?labelColor=333333" alt="Platforms: Linux, macOS, Windows" />
  <a href="https://github.com/manta-db/manta/stargazers"><img src="https://img.shields.io/github/stars/manta-db/manta?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
</p>

---

## features

- **reads run, writes wait** — agents reach your database only through the `manta` cli or built-in `manta mcp` stdio server over native local IPC (Unix domain sockets on Linux/macOS, owner-restricted Named Pipes on Windows). every statement across SQL, MongoDB MQL, and Redis CLI is classified before it reaches the driver: reads execute immediately inside engine-enforced read-only guards, dangerous functions are blocked, and mutations pause in an approval drawer with a stated reason and optional preview until you accept or reject them.
- **one policy per connection** — configure each connection as `read-only`, `approval-required` (default), or `auto-approve`, with per-connection agent query timeouts and production guards.
- **ten built-in coding agents + external mcp** — launch Claude Code, Codex, Gemini CLI, OpenCode, Antigravity (`agy`), Cursor Agent, Aider, Goose, Devin, Pi, or custom CLI profiles right beside your tables. manta injects engine-tailored instructions and ephemeral MCP configuration without touching your Git repository, tracks live agent state (`working`, `needs you`, `done`, `idle`), resumes sessions across restarts, isolates multiple provider accounts with usage/quota meters, and exposes a workspace-wide `manta mcp` server for external MCP clients.
- **nine engines, encrypted connections** — SQLite (local, optional SQLCipher, and remote SQLite over SSH), PostgreSQL, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Redis, and MongoDB. includes SSH tunnels (host-key checks, jump hosts, SSH agent, custom commands), SOCKS5 proxies, TLS & client certificates, Cloud SQL & Cloudflare tunnels, AWS IAM RDS auth & discovery, OS keyring secrets, credential profiles, encrypted `.manta` connection bundles, and importers for TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat, and Beekeeper Studio.
- **complete database workspace** — split-pane layout with persistent sessions, unified schema tree, SQL editor (context-aware autocomplete, comment-preserving formatter, `:parameters`, Vim mode, multi-statement scripts, Git-aware SQL folders, saved queries, inline AI SQL actions), fast editable data grid with foreign-key peeking and **data rewind** (7-day encrypted pre-commit row snapshots), charts & spatial maps, offline data file analysis (CSV/TSV/JSON/XLSX via DuckDB), visual `EXPLAIN` & plan comparison, local query insights, structure editor with staged DDL preview, ER diagrams (SVG/PNG/Mermaid), schema & row compare/sync, cross-engine data transfer, backup & restore, and a live server dashboard.
- **native rust + gpui, no electron** — GPU-rendered desktop app with 14 built-in themes, VS Code theme import, command palette, customizable keyboard chords, and `manta://` deep links.

### supported engines

| engine | model | highlights |
|---|---|---|
| **PostgreSQL** | relational | schemas, server-side cancel, `EXPLAIN`, `pg_dump`/restore, dashboard, AWS IAM RDS |
| **MySQL / MariaDB** | relational | server-side cancel, `EXPLAIN`, `mysqldump`/restore, dashboard, routines & events |
| **SQLite** | relational | bundled driver, optional SQLCipher build, remote SQLite over SSH, backup/restore |
| **DuckDB** | analytical | bundled driver, offline CSV/JSON/XLSX querying, Parquet export, macros |
| **ClickHouse** | analytical | HTTP/1.1 `JSONCompact` client, `readonly=1` guard, `EXPLAIN`, dashboard |
| **Microsoft SQL Server** | relational | TDS 7.3+ (`tiberius`), `dbo`/custom schemas, `EXPLAIN`, dashboard |
| **MongoDB** | document | Extended JSON document editor, shell-style MQL queries, read-only guard |
| **Redis** | key-value | key & TTL browser, interactive RESP2 CLI, read-only command allowlist |

### supported coding agents

| built-in agent | binary | integration |
|---|---|---|
| **Claude Code** | `claude` | system prompt, ephemeral MCP, status hooks, session resume, multi-account & quota |
| **Codex** | `codex` | developer instructions, ephemeral MCP, notify hook, thread resume, multi-account & quota |
| **Gemini CLI** | `gemini` | system instructions, ephemeral MCP defaults, multi-account |
| **OpenCode** | `opencode` | inline config with instructions, MCP, and permission presets |
| **Antigravity** | `agy` | session-scoped workspace plugin, MCP config, status hooks, conversation resume, usage telemetry |
| **Aider** | `aider` | skill instructions via `--read` |
| **Pi** | `pi` | system prompt & persistent session resume |
| **Cursor Agent · Goose · Devin** | `cursor-agent`, `goose`, `devin` | scoped `MANTA_*` env + customizable `{{skill_file}}` / `{{mcp_config}}` args |
| **Custom CLI profiles** | any | saved profiles in **Settings → Agents** with custom args & templates |

---

## install

### linux and macos

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

linux builds target `x86_64` and require a desktop session with a working Vulkan driver. macOS builds ship for Apple Silicon (`arm64`) and Intel (`x86_64`) on macOS 13.0+.

the installer places `manta-app` and the `manta` cli in `~/.local/bin` (add it to your `PATH` if prompted). on Linux the app installs to `~/.local/share/manta` with a desktop launcher; on macOS to `~/Applications/Manta.app`. run the script again to update.

### windows

run in PowerShell on x64 Windows 10 1803 or newer:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

manta appears in the Start Menu and `%LOCALAPPDATA%\Programs\Manta` is added to your user `PATH` (open a new terminal to pick it up). uninstall from **Settings → Apps → Installed apps**.

prefer to inspect before running? review [`packaging/install.sh`](packaging/install.sh) or [`packaging/install.ps1`](packaging/install.ps1). set `MANTA_VERSION=0.1.0` to pin a specific release.

### packages

download installers and portable archives from [GitHub Releases](https://github.com/manta-db/manta/releases):

| platform | package | install |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` |
| Linux (universal) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` |
| macOS (Apple Silicon / Intel) | `.dmg` | open `Manta-*-macos-*.dmg` and drag `Manta.app` to `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | run `manta-*-setup.exe`, or unzip `manta-*-portable.zip` |

every package bundles `manta-app` and `manta` side by side, with `SHA256SUMS.txt` and a signed `manifest.json` attached to each release.

> **note:** official macOS release `.dmg` builds are Developer ID signed and notarized. Windows binaries are not yet Authenticode-signed.

---

## agent cli & mcp

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

agents launched from a workspace receive a scoped `MANTA_TOKEN` and a `manta` cli bound to that connection:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` accepts read statements only; writes and dangerous functions are rejected before hitting the driver.
- `manta mutate` submits a write request to the approval drawer and returns an approval id; the agent waits with `manta wait` for the user's decision.
- `manta mcp` runs a stdio JSON-RPC 2.0 MCP server (protocol `2025-03-26` / `2024-11-05`) backed by the same bridge and approval gate. enable workspace MCP in **Settings → MCP** to connect external clients with ready-to-paste config snippets.
- every command accepts `--json`. exit codes: `0` ok/executed, `1` error or blocked, `2` rejected, `3` pending, `4` expired or cancelled.

---

## build

on Linux (Ubuntu/Debian), install the required system libraries first:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

on macOS install Xcode Command Line Tools (`xcode-select --install`); on Windows install the Visual Studio C++ Build Tools.

build the desktop app and cli together so `manta` sits next to `manta-app`:

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

agents launched from the app look for `manta` beside `manta-app`; without it, agent tabs show a warning and cannot reach the database.

<details>
<summary>linux desktop entry &amp; build notes</summary>

### desktop entry

packaged Linux builds (`.deb`, `.rpm`, `.pkg.tar.zst`) install the desktop entry and icons automatically. source builds create `~/.local/share/applications/manta.desktop` and a 256px icon on first launch pointing `Exec=` at the binary you ran, unless a system-wide `manta.desktop` already exists. to install every icon size manually so launchers, docks, and Wayland match app id `manta`:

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
- **sqlcipher** — encrypted SQLite databases use the `sqlcipher` feature of `manta-drivers` instead of the default `sqlite` feature (mutually exclusive; builds vendored OpenSSL, which requires `perl`):
  ```bash
  cargo build -p manta-drivers --no-default-features \
    --features sqlcipher,postgres,mysql,duckdb,clickhouse,mssql,redis,mongodb
  ```
  to build the app with SQLCipher, switch that dependency feature in `crates/manta-app/Cargo.toml`.

</details>

---

## development

bug reports, docs improvements, and pull requests are welcome — read [`CONTRIBUTING.md`](CONTRIBUTING.md) and open an issue before starting a large change.

- **technical docs** — per-feature architecture and module notes live in [`docs/README.md`](docs/README.md).
- **release history** — see [`CHANGELOG.md`](CHANGELOG.md).
- **ai coding agents** — if you are an AI agent working on this repository, read [`CLAUDE.md`](CLAUDE.md) and [`.agents/rules/engines.md`](.agents/rules/engines.md) before making changes.

test one crate at a time (a workspace-wide `cargo test` requires significant disk space):

```bash
cargo test -p manta-core
cargo test -p manta-bridge
cargo test -p manta-cli
cargo test -p manta-drivers
cargo test -p manta-app
```

---

## security

manta treats the local bridge (`manta-bridge`) and statement classifier as a security boundary between AI agents and your databases. to report a security vulnerability privately, see [`SECURITY.md`](SECURITY.md).

---

## license

Manta is free and open-source software, licensed under the [GNU Affero General Public License v3.0 or later](LICENSE) (`AGPL-3.0-or-later`).

the name "Manta" and the Manta logo are covered separately by [`TRADEMARKS.md`](TRADEMARKS.md) (AGPL section 7(e)). forks and modified builds must use a different name and icon.

<details>
<summary>third-party notices</summary>

- PostgreSQL, SQLite, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Redis, MongoDB, Claude, Codex, Gemini, OpenCode, Antigravity, Cursor, Aider, Goose, Devin, and Pi are trademarks of their respective owners. Manta is not affiliated with or endorsed by them.
- bundled database engine and coding agent logos (`crates/manta-app/assets/brand`, Simple Icons CC0 and LobeHub MIT) are used solely to identify engines and agents; see [`NOTICE.md`](crates/manta-app/assets/brand/NOTICE.md).
- embedded fonts Geist and JetBrains Mono are licensed under the SIL Open Font License 1.1 (license texts live in `crates/manta-app/assets/fonts`).
- `vendor/xim-ctext` and `vendor/zed-xim` are upstream MIT crates; manta's patches (the `COMPOUND_TEXT` decoder and `decode_text`) are adapted from [herdr-app](https://github.com/herdrdev/herdr-app), licensed under Apache-2.0; see [`vendor/PATCHES.md`](vendor/PATCHES.md).
- `crates/manta-app/src/ui/button.rs` and `crates/manta-app/src/ui/switch.rs` are ported from [gpui-component](https://github.com/longbridge/gpui-component) 0.11.0, licensed under Apache-2.0.

</details>
