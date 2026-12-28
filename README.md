<p align="center">
  <a href="https://mantadb.dev">
    <img src="crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>the native database workspace where coding agents work on your data — and every write waits for you.</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="#manta"><img src="docs/images/readme/lang-en-active.svg" alt="English" height="30"></a>
  <a href="readme/README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-vi-dark.svg"><img src="docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="readme/README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-zh-CN-dark.svg"><img src="docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="readme/README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-zh-TW-dark.svg"><img src="docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="readme/README.ja.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-ja-dark.svg"><img src="docs/images/readme/lang-ja-light.svg" alt="日本語" height="30"></picture></a>
  <a href="readme/README.ko.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-ko-dark.svg"><img src="docs/images/readme/lang-ko-light.svg" alt="한국어" height="30"></picture></a>
  <a href="readme/README.es.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-es-dark.svg"><img src="docs/images/readme/lang-es-light.svg" alt="Español" height="30"></picture></a>
  <br>
  <a href="readme/README.pt-BR.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-pt-BR-dark.svg"><img src="docs/images/readme/lang-pt-BR-light.svg" alt="Português (Brasil)" height="30"></picture></a>
  <a href="readme/README.fr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-fr-dark.svg"><img src="docs/images/readme/lang-fr-light.svg" alt="Français" height="30"></picture></a>
  <a href="readme/README.de.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-de-dark.svg"><img src="docs/images/readme/lang-de-light.svg" alt="Deutsch" height="30"></picture></a>
  <a href="readme/README.ru.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-ru-dark.svg"><img src="docs/images/readme/lang-ru-light.svg" alt="Русский" height="30"></picture></a>
  <a href="readme/README.uk.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-uk-dark.svg"><img src="docs/images/readme/lang-uk-light.svg" alt="Українська" height="30"></picture></a>
  <a href="readme/README.tr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-tr-dark.svg"><img src="docs/images/readme/lang-tr-light.svg" alt="Türkçe" height="30"></picture></a>
  <a href="readme/README.ar.md"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/lang-ar-dark.svg"><img src="docs/images/readme/lang-ar-light.svg" alt="العربية" height="30"></picture></a>
</p>
<!-- languages:end -->

<p align="center">
  <a href="https://mantadb.dev"><img src="docs/images/readme/website.svg" alt="mantadb.dev" height="40"></a>
</p>

<p align="center">
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/v/release/manta-db/manta?label=release&color=b4532f" alt="Latest release" /></a>
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/downloads/manta-db/manta/total?label=downloads&color=2ea44f" alt="Total downloads" /></a>
  <a href="https://github.com/manta-db/manta/stargazers"><img src="https://img.shields.io/github/stars/manta-db/manta?color=d4a72c&logo=github" alt="GitHub stars" /></a>
  <img src="https://img.shields.io/badge/platform-linux%20%7C%20macos%20%7C%20windows-0969da" alt="Platforms: Linux, macOS, Windows" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-8250df" alt="AGPL-3.0-or-later license" /></a>
  <a href="https://github.com/manta-db/manta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/manta-db/manta/ci.yml?branch=main&label=ci" alt="CI status" /></a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">demo</a> · <a href="#features">features</a> · <a href="#install">install</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">shortcuts</a> · <a href="#docs">docs</a> · <a href="#build">build</a> · <a href="#license">license</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta — Native Rust Database Workspace Demo (5.4M Rows, 35.5 MB RAM, Safe AI Agents)" width="820" />
  </a>
  <br />
  <sub>
    Watch demo on YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

manta is a desktop client for 24 database engines, built in Rust with GPUI. coding agents run in tabs beside your tables and reach your database through the `manta` cli or the built-in `manta mcp` server. you decide what they may write.

## reads run, writes wait

| connection policy | agent reads | agent writes |
|---|---|---|
| `read-only` | run at once | blocked |
| `approval-required` (default) | run at once | **wait until you accept or reject them** |
| `auto-approve` | run at once | run without asking |

manta classifies every agent statement, in SQL, MongoDB MQL or Redis commands, before it reaches the driver. reads run inside engine-enforced read-only guards. a statement manta cannot classify counts as a write, and one that would change the session is refused. each connection also has its own agent query timeout.

## features

<table>
<tr>
<td colspan="2" valign="top"><img src="docs/images/agent-approval.webp" width="100%" alt="An agent tab beside a payments table. The agent asks to create an index on a production database, and the approval drawer shows the SQL, a preview and the buttons Reject, Edit and Approve"><br><b>approval drawer</b>: an agent's write waits here with its reason and an optional preview. accept it, edit it first, or reject it.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/data-grid.webp" width="100%" alt="The data grid showing the first rows of an orders table with 1,000,000 rows"><br><b>data grid</b>: browse and edit tables and peek at foreign keys. <b>data rewind</b> <code>Pro</code> keeps encrypted snapshots of the rows you change for 7 days, so you can restore them.</td>
<td width="50%" valign="top"><img src="docs/images/sql-editor.webp" width="100%" alt="The SQL editor with a long analytics query and its 144 result rows below"><br><b>sql editor</b>: context-aware autocomplete, a formatter that keeps your comments, <code>:parameters</code>, Vim mode, saved queries, Git-aware SQL folders and inline AI actions.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/explain.webp" width="100%" alt="A query with its execution plan drawn as a diagram, with the time and row count of each step"><br><b>visual explain</b>: read a plan as a diagram, a tree or raw output, and compare it with an earlier run.</td>
<td width="50%" valign="top"><img src="docs/images/er-diagram.webp" width="100%" alt="An ER diagram of eight tables with lines between their primary and foreign keys"><br><b>er diagrams</b>: see how tables connect, arrange them, and export the diagram as SVG, PNG or Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="docs/images/server-dashboard.webp" width="100%" alt="The server dashboard listing PostgreSQL sessions with Cancel and Kill buttons"><br><b>server dashboard</b>: follow live sessions and server metrics, and cancel or kill a session.</td>
<td width="50%" valign="top"><img src="docs/images/command-palette.webp" width="100%" alt="The command palette open over the workspace, listing actions and coding agents"><br><b>command palette</b>: find tables, queries, agents and actions with <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>ten built-in coding agents</b><br>each agent starts with instructions for your engine and a temporary MCP setup, without touching your Git repository. manta shows its live state (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), resumes sessions after a restart, and keeps several provider accounts apart with usage meters.</td>
<td width="50%" valign="top"><b>encrypted connections</b><br>SSH tunnels with host-key checks and jump hosts, SOCKS5 proxies, TLS and client certificates, Cloud SQL and Cloudflare tunnels, AWS IAM for RDS, and browser sign-in for cloud warehouses. secrets stay in the OS keyring. import connections from TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat and Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>schema tools</b><br>change table structure and preview the DDL before it runs. compare and sync schemas or rows between databases. <code>Pro</code></td>
<td width="50%" valign="top"><b>data movement</b><br>copy tables between engines, import and export files, and back up and restore databases. open CSV, TSV, JSON and XLSX files without a connection.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>charts, maps and insights</b><br>show query results as charts or on a map, and get insights from your local query history. <code>Pro</code></td>
<td width="50%" valign="top"><b>fast & lightweight native rust + gpui</b><br>GPU-rendered, with instant startup and ~35.5 MB RAM measured on Linux Vulkan. 14 built-in themes, VS Code theme import, split panes, customizable shortcuts and <code>manta://</code> deep links.</td>
</tr>
</table>

features marked `Pro` need a [Manta Pro](https://mantadb.dev/pricing) license. the full list: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. everything else is free.

the app speaks 14 languages and starts in the one your system uses. to change it, open **Settings → Appearance**.

### supported engines

| group | engines |
|---|---|
| relational | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| analytics | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| document & key-value | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### supported coding agents

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · custom CLI profiles

## install

| system | requirements |
|---|---|
| Linux | `x86_64` or `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 or newer), a desktop session and a working Vulkan driver |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) or Intel (`x86_64`) |
| Windows | x64 Windows 10 1803 or newer |

### linux and macos

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

the installer places `manta-app` and the `manta` cli in `~/.local/bin` (add it to your `PATH` if prompted). on Linux the app installs to `~/.local/share/manta` with a desktop launcher; on macOS to `~/Applications/Manta.app`. run the script again to update.

### windows

run in PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

manta appears in the Start Menu and `%LOCALAPPDATA%\Programs\Manta` is added to your user `PATH` (open a new terminal to pick it up). uninstall from **Settings → Apps → Installed apps**.

prefer to inspect before running? review [`packaging/install.sh`](packaging/install.sh) or [`packaging/install.ps1`](packaging/install.ps1). set `MANTA_VERSION=0.2.0` to pin a specific release.

### packages

download installers and portable archives from [GitHub Releases](https://github.com/manta-db/manta/releases):

| platform | package | install |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (universal) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | open `Manta-*-macos-*.dmg` and drag `Manta.app` to `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | run `manta-*-setup.exe`, or unzip `manta-*-portable.zip` |

every package bundles `manta-app` and `manta` side by side, with `SHA256SUMS.txt` and a signed `manifest.json` attached to each release.

> [!NOTE]
> macOS `.dmg` builds are not notarized yet, so macOS blocks the first open: go to **System Settings → Privacy & Security → Open Anyway**. The install command above skips this step. Windows binaries are not yet Authenticode-signed.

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
- `manta mutate` submits a write request to the approval drawer and returns an approval id; the agent waits with `manta wait` for your decision.
- `manta mcp` runs a stdio JSON-RPC 2.0 MCP server (protocol `2025-03-26` / `2024-11-05`) with the same approval gate. turn on workspace MCP in **Settings → MCP** to connect external clients with ready-to-paste config snippets.
- every command accepts `--json`. exit codes: `0` ok/executed, `1` error or blocked, `2` rejected, `3` pending, `4` expired or cancelled.

## shortcuts

| action | Linux / Windows | macOS |
|---|---|---|
| command palette | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| new query | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| run query | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| explain query | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| format query | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| open approvals | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| split right | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| next / previous tab | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| show all shortcuts | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

## docs

| document | what it covers |
|---|---|
| [`docs/README.md`](docs/README.md) | technical notes for every feature |
| [`agent-bridge-cli-mcp.md`](docs/features/agent-bridge-cli-mcp.md) | the local bridge, cli commands and MCP server |
| [`approval-and-classifier.md`](docs/features/approval-and-classifier.md) | how statements are classified and approved |
| [`drivers.md`](docs/features/drivers.md) | the 24 engine drivers and how to add one |
| [`CHANGELOG.md`](CHANGELOG.md) | what changed in each release |

## build

on Linux (Ubuntu/Debian), install the required system libraries first:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

on macOS install Xcode Command Line Tools (`xcode-select --install`); on Windows install the Visual Studio C++ Build Tools.

build the desktop app and cli together so `manta` sits next to `manta-app`. without it, agent tabs show a warning and cannot reach the database.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

for desktop icons, SQLCipher and the vendored crates, see [build and packaging](docs/features/build-and-packaging.md).

## development

bug reports, docs improvements, and pull requests are welcome — read [`CONTRIBUTING.md`](CONTRIBUTING.md) and open an issue before starting a large change.

if you are an AI agent working on this repository, read [`CLAUDE.md`](CLAUDE.md) and [`.agents/rules/engines.md`](.agents/rules/engines.md) before making changes.

## security

manta treats the local bridge (`manta-bridge`) and statement classifier as a security boundary between AI agents and your databases. to report a security vulnerability privately, see [`SECURITY.md`](SECURITY.md).

## Code signing policy

the Windows binaries are not signed yet. manta is applying to the SignPath Foundation program for open-source projects. once accepted, this applies to every signed release:

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- committers and reviewers: [hashcott](https://github.com/hashcott)
- approvers: [hashcott](https://github.com/hashcott)

### privacy

manta connects to the databases, tunnels and sign-in services you configure. it also makes these requests itself:

- **updates**: release builds ask GitHub for new versions at startup and every 6 hours. turn this off in **Settings → Updates**. GitHub's [privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement) applies.
- **Manta Pro**: only if you activate a license key, manta sends the key, a hashed device id, the device name, the operating system and the app version to `billing.mantadb.dev`. it checks the license again about every 24 hours.

coding agents you start in manta are separate programs. they send data to their own providers under those providers' privacy policies.

## license

Manta is free and open-source software, licensed under the [GNU Affero General Public License v3.0 or later](LICENSE) (`AGPL-3.0-or-later`).

the name "Manta" and the Manta logo are covered separately by [`TRADEMARKS.md`](TRADEMARKS.md) (AGPL section 7(e)). forks and modified builds must use a different name and icon.

<details>
<summary>third-party notices</summary>

- PostgreSQL, SQLite, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Amazon Redshift, Apache Doris, StarRocks, QuestDB, Trino, Presto, Apache Druid, Apache Pinot, Snowflake, Google BigQuery, Databricks, Amazon Athena, Redis, Valkey, KeyDB, Dragonfly, MongoDB, Claude, Codex, Gemini, OpenCode, Antigravity, Cursor, Aider, Goose, Devin, and Pi are trademarks of their respective owners. Manta is not affiliated with or endorsed by them.
- bundled database engine and coding agent logos (`crates/manta-app/assets/brand`, Simple Icons CC0 and LobeHub MIT) are used solely to identify engines and agents; see [`NOTICE.md`](crates/manta-app/assets/brand/NOTICE.md).
- embedded fonts Geist and JetBrains Mono are licensed under the SIL Open Font License 1.1 (license texts live in `crates/manta-app/assets/fonts`).
- `vendor/xim-ctext` and `vendor/zed-xim` are upstream MIT crates; manta's patches (the `COMPOUND_TEXT` decoder and `decode_text`) are adapted from [herdr-app](https://github.com/herdrdev/herdr-app), licensed under Apache-2.0; see [`vendor/PATCHES.md`](vendor/PATCHES.md).
- `crates/manta-app/src/ui/button.rs` and `crates/manta-app/src/ui/switch.rs` are ported from [gpui-component](https://github.com/longbridge/gpui-component) 0.11.0, licensed under Apache-2.0.

</details>
