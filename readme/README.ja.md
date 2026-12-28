<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>コーディングエージェントがあなたのデータを扱い、書き込みはすべてあなたの承認を待つ、ネイティブなデータベースワークスペース。</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-TW-dark.svg"><img src="../docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-ja-active.svg" alt="日本語" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">デモ</a> · <a href="#features">機能</a> · <a href="#install">インストール</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">ショートカット</a> · <a href="#docs">ドキュメント</a> · <a href="#build">ビルド</a> · <a href="#license">ライセンス</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta のデモ動画：540 万行、メモリ 35.5 MB、安全な AI エージェント" width="820" />
  </a>
  <br />
  <sub>
    YouTube でデモを見る: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta は 24 種類のデータベースエンジンに対応したデスクトップクライアントで、Rust と GPUI で作られています。コーディングエージェントはテーブルの横のタブで動作し、`manta` CLI または内蔵の `manta mcp` サーバーを通じてデータベースにアクセスします。何を書き込めるかはあなたが決めます。

## 読み取りはすぐ実行、書き込みは承認待ち

| 接続のポリシー | エージェントの読み取り | エージェントの書き込み |
|---|---|---|
| `read-only` | すぐに実行 | ブロック |
| `approval-required` (既定) | すぐに実行 | **承認または却下されるまで待機** |
| `auto-approve` | すぐに実行 | 確認なしで実行 |

エージェントが送るすべての文（SQL、MongoDB MQL、Redis コマンド）は、ドライバーに届く前に分類されます。読み取りは、エンジン側で強制される読み取り専用の保護の中で実行されます。分類できない文は書き込みとして扱われ、セッションの状態を変える文は拒否されます。エージェントのクエリのタイムアウトは接続ごとに設定できます。

<a id="features"></a>

## 機能

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="payments テーブルの横にあるエージェントのタブ。エージェントが本番データベースへのインデックス作成を求め、承認パネルに SQL、プレビュー、Reject・Edit・Approve ボタンが表示されている"><br><b>承認パネル</b>: エージェントの書き込みは、理由と任意のプレビューを添えてここで待機します。承認、編集してから実行、却下のいずれかを選べます。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="1,000,000 行ある orders テーブルの先頭を表示したデータグリッド"><br><b>データグリッド</b>: テーブルの閲覧と編集、外部キーの参照先の確認ができます。<b>Data Rewind</b> <code>Pro</code> は変更した行の暗号化スナップショットを 7 日間保存し、後から復元できます。</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="長い分析クエリと、その下に 144 行の結果を表示した SQL エディター"><br><b>SQL エディター</b>: 文脈に応じた補完、コメントを保つ整形、<code>:parameters</code>、Vim モード、保存済みクエリ、Git に対応した SQL フォルダー、インラインの AI アクション。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="クエリと、各ステップの時間と行数を示す実行計画の図"><br><b>ビジュアル EXPLAIN</b>: 実行計画を図、ツリー、生の出力で確認し、以前の実行と比較できます。</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="主キーと外部キーが線で結ばれた 8 テーブルの ER 図"><br><b>ER 図</b>: テーブルのつながりを確認し、配置を整え、SVG、PNG、Mermaid で書き出せます。</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="PostgreSQL のセッション一覧と Cancel・Kill ボタンを表示したサーバーダッシュボード"><br><b>サーバーダッシュボード</b>: 実行中のセッションとサーバーの指標を確認し、クエリのキャンセルやセッションの強制終了ができます。</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="ワークスペースの上に開いたコマンドパレット。操作とコーディングエージェントが並んでいる"><br><b>コマンドパレット</b>: <kbd>Ctrl</kbd>+<kbd>K</kbd> でテーブル、クエリ、エージェント、操作を検索できます。</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>10 種類のコーディングエージェントを内蔵</b><br>各エージェントは、使用中のエンジン向けの指示と一時的な MCP 設定付きで起動し、Git リポジトリには触れません。Manta は現在の状態（<code>working</code>、<code>needs you</code>、<code>done</code>、<code>idle</code>）を表示し、再起動後にセッションを再開します。複数のプロバイダーアカウントを分離し、使用量も表示します。</td>
<td width="50%" valign="top"><b>暗号化された接続</b><br>ホスト鍵の検証と踏み台に対応した SSH トンネル、SOCKS5 プロキシ、TLS とクライアント証明書、Cloud SQL と Cloudflare のトンネル、RDS 向けの AWS IAM、クラウドデータウェアハウスへのブラウザーサインイン。秘密情報は OS のキーリングに保存されます。TablePlus、DBeaver、DataGrip、Sequel Ace、Navicat、Beekeeper Studio から接続をインポートできます。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>スキーマツール</b><br>テーブル構造を変更し、実行前に DDL を確認できます。データベース間でスキーマや行を比較し、同期できます。 <code>Pro</code></td>
<td width="50%" valign="top"><b>データの移動</b><br>異なるエンジン間でのテーブルのコピー、ファイルのインポートとエクスポート、データベースのバックアップと復元。CSV、TSV、JSON、XLSX ファイルは接続なしで開けます。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>グラフ、地図、クエリの分析</b><br>クエリの結果をグラフや地図で表示し、ローカルのクエリ履歴から傾向を確認できます。 <code>Pro</code></td>
<td width="50%" valign="top"><b>高速で軽量、ネイティブな Rust + GPUI</b><br>GPU で描画し、すぐに起動します。メモリ使用量は約 35.5 MB（Linux Vulkan で計測）。14 種類のテーマ、VS Code テーマのインポート、分割ペイン、変更可能なショートカット、<code>manta://</code> ディープリンクに対応しています。</td>
</tr>
</table>

`Pro` と表示された機能には [Manta Pro](https://mantadb.dev/pricing) ライセンスが必要です。対象の機能：Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders。その他の機能はすべて無料です。

アプリは 14 の言語に対応し、システムの言語で起動します。変更するには **設定 → 外観** を開きます。

### 対応データベースエンジン

| 種類 | エンジン |
|---|---|
| リレーショナル | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| 分析 | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| ドキュメント / キーバリュー | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### 対応コーディングエージェント

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · カスタム CLI プロファイル

<a id="install"></a>

## インストール

| OS | 必要な環境 |
|---|---|
| Linux | `x86_64` または `aarch64`、glibc 2.35 以降（Ubuntu 22.04、Debian 12、Fedora 36、RHEL 10 以降）、デスクトップセッションと動作する Vulkan ドライバー |
| macOS | macOS 13.0 以降、Apple Silicon（`arm64`）または Intel（`x86_64`） |
| Windows | x64 版 Windows 10 1803 以降 |

### Linux と macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

インストーラーは `manta-app` と `manta` CLI を `~/.local/bin` に配置します（案内が出たら `PATH` に追加してください）。Linux ではアプリを `~/.local/share/manta` に置いてデスクトップランチャーを作成し、macOS では `~/Applications/Manta.app` に置きます。更新するにはスクリプトをもう一度実行します。

### Windows

PowerShell で実行します：

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta がスタートメニューに表示され、`%LOCALAPPDATA%\Programs\Manta` がユーザーの `PATH` に追加されます（新しいターミナルを開くと反映されます）。アンインストールは **Settings → Apps → Installed apps** から行います。

実行前に内容を確認したい場合は [`packaging/install.sh`](../packaging/install.sh) または [`packaging/install.ps1`](../packaging/install.ps1) をご覧ください。`MANTA_VERSION=0.2.0` を設定すると、特定のバージョンをインストールできます。

### パッケージ

インストーラーとポータブル版は [GitHub Releases](https://github.com/manta-db/manta/releases) からダウンロードできます：

| プラットフォーム | パッケージ | インストール方法 |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux（共通） | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | `Manta-*-macos-*.dmg` を開き、`Manta.app` を `Applications` にドラッグ |
| Windows (x86_64) | `setup.exe` · `portable.zip` | `manta-*-setup.exe` を実行、または `manta-*-portable.zip` を展開 |

どのパッケージにも `manta-app` と `manta` の両方が入っています。各リリースには `SHA256SUMS.txt` と署名済みの `manifest.json` が付属します。

> [!NOTE]
> macOS の `.dmg` はまだ公証を受けていないため、初回の起動は macOS にブロックされます。**System Settings → Privacy & Security → Open Anyway** を選んでください。上のインストールコマンドを使う場合、この手順は不要です。Windows のバイナリには、まだ Authenticode 署名がありません。

<a id="agent-cli--mcp"></a>

## エージェント CLI と MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

ワークスペースから起動したエージェントには、範囲を限定した `MANTA_TOKEN` と、その接続に紐づく `manta` CLI が渡されます：

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` は読み取り文だけを受け付けます。書き込みと危険な関数は、ドライバーに届く前に拒否されます。
- `manta mutate` は書き込みの要求を承認パネルに送り、承認 ID を返します。エージェントは `manta wait` であなたの判断を待ちます。
- `manta mcp` は stdio で動く JSON-RPC 2.0 の MCP サーバー（プロトコル `2025-03-26` / `2024-11-05`）で、同じ承認の仕組みを使います。**Settings → MCP** でワークスペースの MCP を有効にすると、そのまま貼り付けられる設定で外部クライアントを接続できます。
- すべてのコマンドで `--json` を使えます。終了コード：`0` 成功/実行済み、`1` エラーまたはブロック、`2` 却下、`3` 保留中、`4` 期限切れまたはキャンセル。

<a id="shortcuts"></a>

## ショートカット

| 操作 | Linux / Windows | macOS |
|---|---|---|
| コマンドパレット | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| 新しいクエリ | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| クエリを実行 | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| 実行計画を表示 | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| クエリを整形 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| 承認一覧を開く | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| 右に分割 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| 次 / 前のタブ | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| すべてのショートカットを表示 | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## ドキュメント

技術ドキュメントは英語です。

| ドキュメント | 内容 |
|---|---|
| [`docs/README.md`](../docs/README.md) | 機能ごとの技術ノート |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | ローカルブリッジ、CLI コマンド、MCP サーバー |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | 文の分類と承認の仕組み |
| [`drivers.md`](../docs/features/drivers.md) | 24 エンジンのドライバーと、エンジンの追加方法 |
| [`CHANGELOG.md`](../CHANGELOG.md) | 各リリースの変更点 |

<a id="build"></a>

## ソースからビルド

Linux（Ubuntu/Debian）では、先に必要なシステムライブラリをインストールします：

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

macOS では Xcode Command Line Tools（`xcode-select --install`）を、Windows では Visual Studio C++ Build Tools をインストールします。

`manta` が `manta-app` と同じ場所に置かれるよう、デスクトップアプリと CLI を一緒にビルドします。`manta` がないと、エージェントのタブに警告が表示され、データベースにアクセスできません。

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

デスクトップアイコン、SQLCipher、vendored crate については [build and packaging](../docs/features/build-and-packaging.md) をご覧ください。

<a id="development"></a>

## 開発

バグ報告、ドキュメントの改善、pull request を歓迎します。[`CONTRIBUTING.md`](../CONTRIBUTING.md) をお読みのうえ、大きな変更は先に issue を作成してください。

このページは[英語版 README](../README.md) の翻訳です。内容が異なる場合は英語版が優先されます。翻訳の修正も pull request でお寄せください。

<a id="security"></a>

## セキュリティ

Manta は、ローカルブリッジ（`manta-bridge`）と文の分類器を、AI エージェントとデータベースの間のセキュリティ境界として扱います。脆弱性を非公開で報告する方法は [`SECURITY.md`](../SECURITY.md) をご覧ください。

<a id="license"></a>

## ライセンス

Manta は自由なオープンソースソフトウェアで、[GNU Affero General Public License v3.0 またはそれ以降](../LICENSE)（`AGPL-3.0-or-later`）で提供されます。

「Manta」の名称とロゴの扱いは [`TRADEMARKS.md`](../TRADEMARKS.md) で別途定めています（AGPL 第 7 条 (e)）。フォークや改変版では、別の名称とアイコンを使う必要があります。

サードパーティに関する表示は[英語版 README](../README.md#license) にあります。
