<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>原生資料庫工作台：程式設計代理處理你的資料，每一次寫入都等你核准。</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-zh-TW-active.svg" alt="繁體中文" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">示範</a> · <a href="#features">功能</a> · <a href="#install">安裝</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">快速鍵</a> · <a href="#docs">文件</a> · <a href="#build">建置</a> · <a href="#license">授權</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta 示範影片：540 萬列資料，35.5 MB 記憶體，安全的 AI 代理" width="820" />
  </a>
  <br />
  <sub>
    在 YouTube 觀看示範: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta 是支援 24 種資料庫引擎的桌面用戶端，以 Rust 和 GPUI 打造。程式設計代理在資料表旁的分頁中執行，透過 `manta` CLI 或內建的 `manta mcp` 伺服器存取資料庫。它們能寫入什麼，由你決定。

## 讀取直接執行，寫入等待核准

| 連線原則 | 代理讀取 | 代理寫入 |
|---|---|---|
| `read-only` | 立即執行 | 封鎖 |
| `approval-required` (預設) | 立即執行 | **等待你核准或拒絕** |
| `auto-approve` | 立即執行 | 不詢問，直接執行 |

代理送出的每個陳述式（SQL、MongoDB MQL 或 Redis 指令）在到達驅動程式之前都會先分類。讀取在資料庫引擎強制的唯讀保護下執行。無法分類的陳述式視為寫入，會改變工作階段狀態的陳述式則會被拒絕。每個連線還可個別設定代理的查詢逾時時間。

<a id="features"></a>

## 功能

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="代理分頁位於 payments 資料表旁。代理要求在正式環境資料庫建立索引，核准面板顯示 SQL、預覽以及 Reject、Edit 和 Approve 按鈕"><br><b>核准面板</b>: 代理的寫入在此等待，並附上原因和選用的預覽。你可以核准、修改後再執行，或拒絕。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="資料格顯示 orders 資料表的前幾列，該表共有 1,000,000 列"><br><b>資料格</b>: 瀏覽和編輯資料表，快速查看外部索引鍵指向的資料列。<b>Data Rewind</b> <code>Pro</code> 會將你修改過的資料列加密保存 7 天，方便還原。</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="SQL 編輯器中有一段較長的分析查詢，下方是 144 列結果"><br><b>SQL 編輯器</b>: 依上下文自動完成、保留註解的格式化、<code>:parameters</code>、Vim 模式、已儲存的查詢、可辨識 Git 的 SQL 資料夾，以及行內 AI 動作。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="一個查詢及其執行計畫圖，每個步驟標有耗時和列數"><br><b>視覺化 EXPLAIN</b>: 以圖、樹狀或原始輸出檢視執行計畫，並與先前的一次執行比較。</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="包含八張資料表的 ER 圖，主鍵與外部索引鍵之間有連線"><br><b>ER 圖</b>: 檢視資料表之間的關聯，調整版面，並匯出為 SVG、PNG 或 Mermaid。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="伺服器儀表板列出 PostgreSQL 工作階段，並提供 Cancel 和 Kill 按鈕"><br><b>伺服器儀表板</b>: 查看即時工作階段和伺服器指標，取消查詢或終止工作階段。</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="工作區上方開啟的命令面板，列出動作和程式設計代理"><br><b>命令面板</b>: 按 <kbd>Ctrl</kbd>+<kbd>K</kbd> 尋找資料表、查詢、代理和動作。</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>內建十種程式設計代理</b><br>每個代理啟動時都帶有針對目前引擎的說明和暫時的 MCP 設定，不會更動你的 Git 儲存庫。Manta 顯示即時狀態（<code>working</code>、<code>needs you</code>、<code>done</code>、<code>idle</code>），重新啟動後可恢復工作階段，並將多個供應商帳號互相隔離，附上用量顯示。</td>
<td width="50%" valign="top"><b>加密連線</b><br>SSH 通道（支援主機金鑰檢查和跳板主機）、SOCKS5 代理伺服器、TLS 與用戶端憑證、Cloud SQL 和 Cloudflare 通道、RDS 的 AWS IAM 驗證，以及雲端資料倉儲的瀏覽器登入。機密資料保存在作業系統的金鑰圈中。可從 TablePlus、DBeaver、DataGrip、Sequel Ace、Navicat 和 Beekeeper Studio 匯入連線。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>結構描述工具</b><br>修改資料表結構，並在執行前預覽 DDL。比較並同步不同資料庫的結構描述或資料列。 <code>Pro</code></td>
<td width="50%" valign="top"><b>資料搬移</b><br>在不同引擎之間複製資料表，匯入和匯出檔案，備份和還原資料庫。不需連線即可開啟 CSV、TSV、JSON 和 XLSX 檔案。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>圖表、地圖與查詢分析</b><br>將查詢結果顯示為圖表或地圖，並從本機查詢記錄取得分析。 <code>Pro</code></td>
<td width="50%" valign="top"><b>快速輕巧，原生 Rust + GPUI</b><br>GPU 繪製，即時啟動，記憶體用量約 35.5 MB（在 Linux Vulkan 上測得）。內建 14 款佈景主題，支援匯入 VS Code 佈景主題、分割窗格、自訂快速鍵和 <code>manta://</code> 深層連結。</td>
</tr>
</table>

標有 `Pro` 的功能需要 [Manta Pro](https://mantadb.dev/pricing) 授權。完整清單：Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders。其他功能皆免費。

應用程式支援 14 種語言，預設使用系統語言。如需變更，請開啟 **設定 → 外觀**。

### 支援的資料庫引擎

| 類別 | 引擎 |
|---|---|
| 關聯式 | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| 分析型 | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| 文件與鍵值 | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### 支援的程式設計代理

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · 自訂 CLI 設定檔

<a id="install"></a>

## 安裝

| 系統 | 需求 |
|---|---|
| Linux | `x86_64` 或 `aarch64`，glibc 2.35+（Ubuntu 22.04、Debian 12、Fedora 36、RHEL 10 或更新版本），需要桌面工作階段和可用的 Vulkan 驅動程式 |
| macOS | macOS 13.0+，Apple Silicon（`arm64`）或 Intel（`x86_64`） |
| Windows | x64 版 Windows 10 1803 或更新版本 |

### Linux 和 macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

安裝程式會將 `manta-app` 和 `manta` CLI 放入 `~/.local/bin`（如有提示，請將其加入 `PATH`）。在 Linux 上，應用程式安裝到 `~/.local/share/manta` 並建立桌面啟動項目；在 macOS 上安裝到 `~/Applications/Manta.app`。再次執行指令碼即可更新。

### Windows

在 PowerShell 中執行：

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta 會出現在「開始」功能表中，`%LOCALAPPDATA%\Programs\Manta` 會加入使用者 `PATH`（開啟新的終端機後生效）。解除安裝請前往 **Settings → Apps → Installed apps**。

想先檢視指令碼內容？請看 [`packaging/install.sh`](../packaging/install.sh) 或 [`packaging/install.ps1`](../packaging/install.ps1)。設定 `MANTA_VERSION=0.2.0` 可安裝指定版本。

### 安裝套件

從 [GitHub Releases](https://github.com/manta-db/manta/releases) 下載安裝程式和可攜版：

| 平台 | 套件 | 安裝方式 |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux（通用） | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | 開啟 `Manta-*-macos-*.dmg`，將 `Manta.app` 拖入 `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | 執行 `manta-*-setup.exe`，或解壓縮 `manta-*-portable.zip` |

每個套件都同時包含 `manta-app` 和 `manta`。每個版本都附有 `SHA256SUMS.txt` 和已簽署的 `manifest.json`。

> [!NOTE]
> macOS 的 `.dmg` 尚未經過公證，因此 macOS 會阻擋首次開啟：請前往 **System Settings → Privacy & Security → Open Anyway**。使用上方的安裝指令則不需此步驟。Windows 執行檔尚無 Authenticode 簽章。

<a id="agent-cli--mcp"></a>

## 代理 CLI 與 MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

從工作區啟動的代理會取得限定範圍的 `MANTA_TOKEN`，以及綁定該連線的 `manta` CLI：

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` 只接受讀取陳述式；寫入和危險函式在到達驅動程式之前就會被拒絕。
- `manta mutate` 向核准面板送出寫入要求並傳回核准 ID；代理透過 `manta wait` 等待你的決定。
- `manta mcp` 執行以 stdio 通訊的 JSON-RPC 2.0 MCP 伺服器（通訊協定 `2025-03-26` / `2024-11-05`），使用相同的核准機制。在 **Settings → MCP** 開啟工作區 MCP，即可用現成的設定片段連接外部用戶端。
- 所有指令都支援 `--json`。結束代碼：`0` 成功/已執行，`1` 錯誤或被封鎖，`2` 被拒絕，`3` 等待中，`4` 已過期或已取消。

<a id="shortcuts"></a>

## 快速鍵

| 動作 | Linux / Windows | macOS |
|---|---|---|
| 命令面板 | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| 新增查詢 | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| 執行查詢 | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| 檢視執行計畫 | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| 格式化查詢 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| 開啟核准清單 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| 向右分割 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| 下一個 / 上一個分頁 | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| 顯示所有快速鍵 | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## 文件

技術文件為英文。

| 文件 | 內容 |
|---|---|
| [`docs/README.md`](../docs/README.md) | 各項功能的技術說明 |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | 本機橋接、CLI 指令和 MCP 伺服器 |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | 陳述式如何分類和核准 |
| [`drivers.md`](../docs/features/drivers.md) | 24 種引擎的驅動程式，以及如何新增引擎 |
| [`CHANGELOG.md`](../CHANGELOG.md) | 各版本的變更 |

<a id="build"></a>

## 從原始碼建置

在 Linux（Ubuntu/Debian）上，先安裝所需的系統程式庫：

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

在 macOS 上安裝 Xcode Command Line Tools（`xcode-select --install`）；在 Windows 上安裝 Visual Studio C++ Build Tools。

請同時建置桌面應用程式和 CLI，讓 `manta` 與 `manta-app` 位於同一目錄。否則代理分頁會顯示警告，且無法存取資料庫。

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

關於桌面圖示、SQLCipher 和 vendored crate，請參閱 [build and packaging](../docs/features/build-and-packaging.md)。

<a id="development"></a>

## 參與開發

歡迎回報錯誤、改進文件和提交 pull request。請先閱讀 [`CONTRIBUTING.md`](../CONTRIBUTING.md)，較大的變更請先建立 issue。

本文譯自[英文 README](../README.md)。如有出入，以英文版為準。歡迎提交 pull request 改進譯文。

<a id="security"></a>

## 安全性

Manta 將本機橋接（`manta-bridge`）和陳述式分類器視為 AI 代理與資料庫之間的安全邊界。如需私下回報安全漏洞，請參閱 [`SECURITY.md`](../SECURITY.md)。

<a id="license"></a>

## 授權

Manta 是自由開源軟體，採用 [GNU Affero General Public License v3.0 或更新版本](../LICENSE)（`AGPL-3.0-or-later`）授權。

「Manta」名稱和 Manta 標誌由 [`TRADEMARKS.md`](../TRADEMARKS.md) 另行規定（AGPL 第 7(e) 條）。分支和修改版必須使用不同的名稱和圖示。

第三方聲明請見[英文 README](../README.md#license)。
