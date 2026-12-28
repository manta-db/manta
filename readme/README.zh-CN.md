<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>原生数据库工作台：编程智能体处理你的数据，每一次写入都等你批准。</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-zh-CN-active.svg" alt="简体中文" height="30"></a>
  <a href="README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-TW-dark.svg"><img src="../docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="README.ja.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ja-dark.svg"><img src="../docs/images/readme/lang-ja-light.svg" alt="日本語" height="30"></picture></a>
  <a href="README.ko.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ko-dark.svg"><img src="../docs/images/readme/lang-ko-light.svg" alt="한국어" height="30"></picture></a>
  <a href="README.es.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-es-dark.svg"><img src="../docs/images/readme/lang-es-light.svg" alt="Español" height="30"></picture></a>
  <br>
  <a href="README.pt-BR.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-pt-BR-dark.svg"><img src="../docs/images/readme/lang-pt-BR-light.svg" alt="Português (Brasil)" height="30"></picture></a>
  <a href="README.fr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-fr-dark.svg"><img src="../docs/images/readme/lang-fr-light.svg" alt="Français" height="30"></picture></a>
  <a href="README.de.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-de-dark.svg"><img src="../docs/images/readme/lang-de-light.svg" alt="Deutsch" height="30"></picture></a>
  <a href="README.ru.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ru-dark.svg"><img src="../docs/images/readme/lang-ru-light.svg" alt="Русский" height="30"></picture></a>
  <a href="README.uk.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-uk-dark.svg"><img src="../docs/images/readme/lang-uk-light.svg" alt="Українська" height="30"></picture></a>
  <a href="README.tr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-tr-dark.svg"><img src="../docs/images/readme/lang-tr-light.svg" alt="Türkçe" height="30"></picture></a>
  <a href="README.ar.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ar-dark.svg"><img src="../docs/images/readme/lang-ar-light.svg" alt="العربية" height="30"></picture></a>
</p>
<!-- languages:end -->

<p align="center">
  <a href="https://mantadb.dev"><img src="../docs/images/readme/website.svg" alt="mantadb.dev" height="40"></a>
</p>

<p align="center">
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/v/release/manta-db/manta?label=release&color=b4532f" alt="Latest release" /></a>
  <a href="https://github.com/manta-db/manta/releases"><img src="https://img.shields.io/github/downloads/manta-db/manta/total?label=downloads&color=2ea44f" alt="Total downloads" /></a>
  <a href="https://github.com/manta-db/manta/stargazers"><img src="https://img.shields.io/github/stars/manta-db/manta?color=d4a72c&logo=github" alt="GitHub stars" /></a>
  <img src="https://img.shields.io/badge/platform-linux%20%7C%20macos%20%7C%20windows-0969da" alt="Platforms: Linux, macOS, Windows" />
  <a href="../LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-8250df" alt="AGPL-3.0-or-later license" /></a>
  <a href="https://github.com/manta-db/manta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/manta-db/manta/ci.yml?branch=main&label=ci" alt="CI status" /></a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">演示</a> · <a href="#features">功能</a> · <a href="#install">安装</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">快捷键</a> · <a href="#docs">文档</a> · <a href="#build">构建</a> · <a href="#license">许可证</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta 演示视频：540 万行数据，35.5 MB 内存，安全的 AI 智能体" width="820" />
  </a>
  <br />
  <sub>
    在 YouTube 观看演示: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta 是支持 24 种数据库引擎的桌面客户端，使用 Rust 和 GPUI 构建。编程智能体在表格旁边的标签页中运行，通过 `manta` CLI 或内置的 `manta mcp` 服务器访问数据库。它们能写入什么，由你决定。

## 读取直接执行，写入等待批准

| 连接策略 | 智能体读取 | 智能体写入 |
|---|---|---|
| `read-only` | 立即执行 | 阻止 |
| `approval-required` (默认) | 立即执行 | **等待你批准或拒绝** |
| `auto-approve` | 立即执行 | 不询问，直接执行 |

智能体发出的每条语句（SQL、MongoDB MQL 或 Redis 命令）在到达驱动之前都会先分类。读取在数据库引擎强制的只读保护下执行。无法分类的语句按写入处理，会改变会话状态的语句会被拒绝。每个连接还可以单独设置智能体的查询超时时间。

<a id="features"></a>

## 功能

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="智能体标签页位于 payments 表旁边。智能体请求在生产数据库上创建索引，审批面板显示 SQL、预览以及 Reject、Edit 和 Approve 按钮"><br><b>审批面板</b>: 智能体的写入在此等待，并附上原因和可选的预览。你可以批准、修改后再执行，或者拒绝。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="数据表格显示 orders 表的前几行，该表共有 1,000,000 行"><br><b>数据表格</b>: 浏览和编辑表，快速查看外键指向的行。<b>Data Rewind</b> <code>Pro</code> 会将你修改过的行加密保存 7 天，方便恢复。</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="SQL 编辑器中有一条较长的分析查询，下方是 144 行结果"><br><b>SQL 编辑器</b>: 上下文感知的自动补全、保留注释的格式化、<code>:parameters</code>、Vim 模式、已保存的查询、可识别 Git 的 SQL 文件夹，以及内联 AI 操作。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="一条查询及其执行计划图，每个步骤标有耗时和行数"><br><b>可视化 EXPLAIN</b>: 以图、树或原始输出查看执行计划，并与之前的一次运行对比。</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="包含八张表的 ER 图，主键与外键之间有连线"><br><b>ER 图</b>: 查看表之间的关系，调整布局，并导出为 SVG、PNG 或 Mermaid。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="服务器仪表盘列出 PostgreSQL 会话，并提供 Cancel 和 Kill 按钮"><br><b>服务器仪表盘</b>: 查看实时会话和服务器指标，取消查询或终止会话。</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="工作区上方打开的命令面板，列出操作和编程智能体"><br><b>命令面板</b>: 按 <kbd>Ctrl</kbd>+<kbd>K</kbd> 查找表、查询、智能体和操作。</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>内置十种编程智能体</b><br>每个智能体启动时都带有针对当前引擎的说明和临时 MCP 配置，不会改动你的 Git 仓库。Manta 显示实时状态（<code>working</code>、<code>needs you</code>、<code>done</code>、<code>idle</code>），重启后可恢复会话，并将多个服务商账号相互隔离，附带用量显示。</td>
<td width="50%" valign="top"><b>加密连接</b><br>SSH 隧道（支持主机密钥校验和跳板机）、SOCKS5 代理、TLS 与客户端证书、Cloud SQL 和 Cloudflare 隧道、RDS 的 AWS IAM 认证，以及云数据仓库的浏览器登录。密钥保存在操作系统的密钥环中。可从 TablePlus、DBeaver、DataGrip、Sequel Ace、Navicat 和 Beekeeper Studio 导入连接。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>结构工具</b><br>修改表结构，并在执行前预览 DDL。比较并同步不同数据库的结构或数据行。 <code>Pro</code></td>
<td width="50%" valign="top"><b>数据迁移</b><br>在不同引擎之间复制表，导入和导出文件，备份和恢复数据库。无需连接即可打开 CSV、TSV、JSON 和 XLSX 文件。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>图表、地图与查询分析</b><br>将查询结果显示为图表或地图，并根据本地查询历史查看分析。 <code>Pro</code></td>
<td width="50%" valign="top"><b>快速轻量，原生 Rust + GPUI</b><br>GPU 渲染，即时启动，内存占用约 35.5 MB（在 Linux Vulkan 上测得）。内置 14 款主题，支持导入 VS Code 主题、分屏、自定义快捷键和 <code>manta://</code> 深度链接。</td>
</tr>
</table>

标有 `Pro` 的功能需要 [Manta Pro](https://mantadb.dev/pricing) 许可证。完整列表：Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders。其他功能均免费。

应用支持 14 种语言，默认使用系统语言。如需更改，请打开 **设置 → 外观**。

### 支持的数据库引擎

| 类别 | 引擎 |
|---|---|
| 关系型 | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| 分析型 | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| 文档与键值 | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### 支持的编程智能体

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · 自定义 CLI 配置

<a id="install"></a>

## 安装

| 系统 | 要求 |
|---|---|
| Linux | `x86_64` 或 `aarch64`，glibc 2.35+（Ubuntu 22.04、Debian 12、Fedora 36、RHEL 10 或更高版本），需要桌面会话和可用的 Vulkan 驱动 |
| macOS | macOS 13.0+，Apple Silicon（`arm64`）或 Intel（`x86_64`） |
| Windows | x64 版 Windows 10 1803 或更高版本 |

### Linux 和 macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

安装程序会将 `manta-app` 和 `manta` CLI 放入 `~/.local/bin`（如有提示，请将其加入 `PATH`）。在 Linux 上，应用安装到 `~/.local/share/manta` 并创建桌面启动项；在 macOS 上安装到 `~/Applications/Manta.app`。再次运行脚本即可更新。

### Windows

在 PowerShell 中运行：

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta 会出现在开始菜单中，`%LOCALAPPDATA%\Programs\Manta` 会加入用户 `PATH`（打开新终端后生效）。卸载请前往 **Settings → Apps → Installed apps**。

想先查看脚本内容？请看 [`packaging/install.sh`](../packaging/install.sh) 或 [`packaging/install.ps1`](../packaging/install.ps1)。设置 `MANTA_VERSION=0.2.0` 可安装指定版本。

### 安装包

从 [GitHub Releases](https://github.com/manta-db/manta/releases) 下载安装程序和便携版：

| 平台 | 安装包 | 安装方法 |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux（通用） | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | 打开 `Manta-*-macos-*.dmg`，将 `Manta.app` 拖入 `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | 运行 `manta-*-setup.exe`，或解压 `manta-*-portable.zip` |

每个安装包都同时包含 `manta-app` 和 `manta`。每个版本都附有 `SHA256SUMS.txt` 和已签名的 `manifest.json`。

> [!NOTE]
> macOS 的 `.dmg` 尚未经过公证，因此 macOS 会阻止首次打开：请前往 **System Settings → Privacy & Security → Open Anyway**。使用上面的安装命令则无需此步骤。Windows 程序尚无 Authenticode 签名。

<a id="agent-cli--mcp"></a>

## 智能体 CLI 与 MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

从工作区启动的智能体会获得限定范围的 `MANTA_TOKEN`，以及绑定到该连接的 `manta` CLI：

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` 只接受读取语句；写入和危险函数在到达驱动之前就会被拒绝。
- `manta mutate` 向审批面板提交写入请求并返回审批 ID；智能体通过 `manta wait` 等待你的决定。
- `manta mcp` 运行基于 stdio 的 JSON-RPC 2.0 MCP 服务器（协议 `2025-03-26` / `2024-11-05`），使用同样的审批机制。在 **Settings → MCP** 中开启工作区 MCP，即可用现成的配置片段连接外部客户端。
- 所有命令都支持 `--json`。退出码：`0` 成功/已执行，`1` 出错或被阻止，`2` 被拒绝，`3` 待处理，`4` 已过期或已取消。

<a id="shortcuts"></a>

## 快捷键

| 操作 | Linux / Windows | macOS |
|---|---|---|
| 命令面板 | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| 新建查询 | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| 运行查询 | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| 查看执行计划 | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| 格式化查询 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| 打开审批 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| 向右分屏 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| 下一个 / 上一个标签页 | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| 显示所有快捷键 | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## 文档

技术文档为英文。

| 文档 | 内容 |
|---|---|
| [`docs/README.md`](../docs/README.md) | 各项功能的技术说明 |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | 本地桥接、CLI 命令和 MCP 服务器 |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | 语句如何分类和审批 |
| [`drivers.md`](../docs/features/drivers.md) | 24 种引擎的驱动，以及如何添加新引擎 |
| [`CHANGELOG.md`](../CHANGELOG.md) | 各版本的变更 |

<a id="build"></a>

## 从源码构建

在 Linux（Ubuntu/Debian）上，先安装所需的系统库：

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

在 macOS 上安装 Xcode Command Line Tools（`xcode-select --install`）；在 Windows 上安装 Visual Studio C++ Build Tools。

请同时构建桌面应用和 CLI，使 `manta` 与 `manta-app` 位于同一目录。否则智能体标签页会显示警告，且无法访问数据库。

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

关于桌面图标、SQLCipher 和 vendored crate，请参阅 [build and packaging](../docs/features/build-and-packaging.md)。

<a id="development"></a>

## 参与开发

欢迎提交错误报告、文档改进和 pull request。请先阅读 [`CONTRIBUTING.md`](../CONTRIBUTING.md)，较大的改动请先创建 issue。

本文译自[英文 README](../README.md)。如有出入，以英文版为准。欢迎提交 pull request 改进译文。

<a id="security"></a>

## 安全

Manta 将本地桥接（`manta-bridge`）和语句分类器视为 AI 智能体与数据库之间的安全边界。如需私下报告安全漏洞，请参阅 [`SECURITY.md`](../SECURITY.md)。

<a id="license"></a>

## 许可证

Manta 是自由开源软件，采用 [GNU Affero General Public License v3.0 或更高版本](../LICENSE)（`AGPL-3.0-or-later`）授权。

“Manta” 名称和 Manta 标志由 [`TRADEMARKS.md`](../TRADEMARKS.md) 单独规定（AGPL 第 7(e) 条）。分支和修改版必须使用不同的名称和图标。

第三方声明见[英文 README](../README.md#license)。
