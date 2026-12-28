<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>Ứng dụng làm việc với cơ sở dữ liệu chạy native, nơi coding agent làm việc trên dữ liệu của bạn, và mọi lệnh ghi đều chờ bạn duyệt.</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-vi-active.svg" alt="Tiếng Việt" height="30"></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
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
  <a href="https://youtu.be/Ch4ezbQFWNo">demo</a> · <a href="#features">tính năng</a> · <a href="#install">cài đặt</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">phím tắt</a> · <a href="#docs">tài liệu</a> · <a href="#build">build</a> · <a href="#license">giấy phép</a>
</p>

<p align="center">
  <a href="https://youtu.be/Ch4ezbQFWNo">
    <img src="https://img.youtube.com/vi/Ch4ezbQFWNo/maxresdefault.jpg" alt="Video giới thiệu Manta: 5,4 triệu dòng, 35,5 MB RAM, AI agent an toàn" width="820" />
  </a>
  <br />
  <sub>
    Xem demo trên YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta là ứng dụng desktop cho 24 hệ cơ sở dữ liệu, viết bằng Rust và GPUI. Coding agent chạy trong tab ngay cạnh bảng dữ liệu và truy cập database qua CLI `manta` hoặc MCP server tích hợp `manta mcp`. Bạn quyết định agent được ghi những gì.

## Đọc thì chạy ngay, ghi thì chờ duyệt

| Chính sách của kết nối | Agent đọc | Agent ghi |
|---|---|---|
| `read-only` | chạy ngay | bị chặn |
| `approval-required` (mặc định) | chạy ngay | **chờ bạn chấp nhận hoặc từ chối** |
| `auto-approve` | chạy ngay | chạy mà không hỏi |

Manta phân loại mọi câu lệnh của agent (SQL, MongoDB MQL hay lệnh Redis) trước khi gửi tới driver. Lệnh đọc chạy trong chế độ chỉ đọc do chính database áp đặt. Câu lệnh mà Manta không phân loại được bị coi là lệnh ghi, còn câu lệnh làm thay đổi session thì bị từ chối. Mỗi kết nối có giới hạn thời gian truy vấn riêng cho agent.

<a id="features"></a>

## Tính năng

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Tab agent nằm cạnh bảng payments. Agent xin tạo index trên database production, khung duyệt hiện câu SQL, bản xem trước và các nút Reject, Edit, Approve"><br><b>Khung duyệt lệnh</b>: lệnh ghi của agent chờ ở đây, kèm lý do và bản xem trước nếu có. Bạn chấp nhận, sửa lại trước khi chạy, hoặc từ chối.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Lưới dữ liệu hiển thị những dòng đầu của bảng orders có 1.000.000 dòng"><br><b>Lưới dữ liệu</b>: xem và sửa bảng, xem nhanh dòng mà khóa ngoại trỏ tới. <b>Data Rewind</b> <code>Pro</code> giữ bản chụp mã hóa của các dòng bạn sửa trong 7 ngày để bạn khôi phục.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Trình soạn SQL với một truy vấn phân tích dài và 144 dòng kết quả bên dưới"><br><b>Trình soạn SQL</b>: gợi ý theo ngữ cảnh, định dạng giữ nguyên comment, <code>:parameters</code>, chế độ Vim, truy vấn đã lưu, thư mục SQL nhận biết Git và thao tác AI ngay trong trình soạn.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Một truy vấn cùng kế hoạch thực thi vẽ thành sơ đồ, mỗi bước có thời gian và số dòng"><br><b>EXPLAIN trực quan</b>: xem kế hoạch dưới dạng sơ đồ, cây hoặc văn bản gốc, và so sánh với lần chạy trước.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="Sơ đồ ER gồm tám bảng, có đường nối giữa khóa chính và khóa ngoại"><br><b>Sơ đồ ER</b>: xem các bảng liên kết với nhau ra sao, sắp xếp lại, rồi xuất ra SVG, PNG hoặc Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Bảng điều khiển máy chủ liệt kê các session PostgreSQL cùng nút Cancel và Kill"><br><b>Bảng điều khiển máy chủ</b>: theo dõi session đang chạy và chỉ số máy chủ, hủy truy vấn hoặc ngắt session.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Bảng lệnh mở trên màn hình làm việc, liệt kê thao tác và coding agent"><br><b>Bảng lệnh</b>: tìm bảng, truy vấn, agent và thao tác bằng <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Tích hợp sẵn mười coding agent</b><br>Mỗi agent khởi động với hướng dẫn riêng cho hệ cơ sở dữ liệu của bạn và cấu hình MCP tạm thời, không đụng tới Git repository. Manta hiện trạng thái trực tiếp (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), tiếp tục phiên cũ sau khi mở lại, và tách riêng nhiều tài khoản nhà cung cấp kèm mức sử dụng.</td>
<td width="50%" valign="top"><b>Kết nối mã hóa</b><br>SSH tunnel có kiểm tra host key và jump host, proxy SOCKS5, TLS và chứng chỉ client, tunnel Cloud SQL và Cloudflare, AWS IAM cho RDS, đăng nhập qua trình duyệt cho kho dữ liệu đám mây. Mật khẩu nằm trong keyring của hệ điều hành. Nhập kết nối từ TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat và Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Công cụ schema</b><br>Sửa cấu trúc bảng và xem trước DDL trước khi chạy. So sánh và đồng bộ schema hoặc dữ liệu giữa các database. <code>Pro</code></td>
<td width="50%" valign="top"><b>Di chuyển dữ liệu</b><br>Chép bảng giữa các hệ cơ sở dữ liệu, nhập và xuất file, sao lưu và khôi phục database. Mở file CSV, TSV, JSON và XLSX mà không cần kết nối.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Biểu đồ, bản đồ và thống kê</b><br>Hiển thị kết quả truy vấn dưới dạng biểu đồ hoặc trên bản đồ, và xem thống kê từ lịch sử truy vấn lưu trên máy. <code>Pro</code></td>
<td width="50%" valign="top"><b>Nhanh và nhẹ, native với Rust và GPUI</b><br>Vẽ bằng GPU, khởi động tức thì, dùng khoảng 35,5 MB RAM (đo trên Linux Vulkan). Có 14 theme, nhập theme VS Code, chia khung, phím tắt tùy chỉnh và deep link <code>manta://</code>.</td>
</tr>
</table>

Tính năng có nhãn `Pro` cần giấy phép [Manta Pro](https://mantadb.dev/pricing). Danh sách đầy đủ: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Mọi tính năng khác đều miễn phí.

Ứng dụng có 14 ngôn ngữ và mở bằng ngôn ngữ của hệ thống. Để đổi, vào **Cài đặt → Giao diện**.

### Hệ cơ sở dữ liệu được hỗ trợ

| Nhóm | Hệ cơ sở dữ liệu |
|---|---|
| Quan hệ | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Phân tích | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Tài liệu và key-value | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Coding agent được hỗ trợ

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · profile CLI tùy chỉnh

<a id="install"></a>

## Cài đặt

| Hệ điều hành | Yêu cầu |
|---|---|
| Linux | `x86_64` hoặc `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 trở lên), có phiên desktop và driver Vulkan hoạt động |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) hoặc Intel (`x86_64`) |
| Windows | Windows 10 1803 trở lên, bản x64 |

### Linux và macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

Script cài đặt đưa `manta-app` và CLI `manta` vào `~/.local/bin` (thêm thư mục này vào `PATH` nếu được nhắc). Trên Linux, ứng dụng nằm ở `~/.local/share/manta` và có launcher trên desktop; trên macOS là `~/Applications/Manta.app`. Chạy lại script để cập nhật.

### Windows

Chạy trong PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta xuất hiện trong Start Menu, và `%LOCALAPPDATA%\Programs\Manta` được thêm vào `PATH` của người dùng (mở terminal mới để nhận). Gỡ cài đặt tại **Settings → Apps → Installed apps**.

Muốn đọc script trước khi chạy? Xem [`packaging/install.sh`](../packaging/install.sh) hoặc [`packaging/install.ps1`](../packaging/install.ps1). Đặt `MANTA_VERSION=0.2.0` để cài đúng một phiên bản.

### Gói cài đặt

Tải bộ cài và bản portable từ [GitHub Releases](https://github.com/manta-db/manta/releases):

| Nền tảng | Gói | Cách cài |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (mọi bản phân phối) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | mở `Manta-*-macos-*.dmg` rồi kéo `Manta.app` vào `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | chạy `manta-*-setup.exe`, hoặc giải nén `manta-*-portable.zip` |

Mọi gói đều có sẵn cả `manta-app` và `manta`. Mỗi bản phát hành kèm `SHA256SUMS.txt` và `manifest.json` đã ký.

> [!NOTE]
> Bản `.dmg` cho macOS chưa được notarize nên macOS sẽ chặn lần mở đầu tiên: vào **System Settings → Privacy & Security → Open Anyway**. Lệnh cài đặt ở trên không cần bước này. File chạy cho Windows chưa có chữ ký Authenticode.

<a id="agent-cli--mcp"></a>

## CLI cho agent và MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Agent mở từ workspace nhận một `MANTA_TOKEN` có phạm vi giới hạn và CLI `manta` gắn với đúng kết nối đó:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` chỉ nhận lệnh đọc; lệnh ghi và hàm nguy hiểm bị từ chối trước khi tới driver.
- `manta mutate` gửi yêu cầu ghi tới khung duyệt và trả về mã duyệt; agent dùng `manta wait` để chờ quyết định của bạn.
- `manta mcp` chạy MCP server qua stdio, chuẩn JSON-RPC 2.0 (giao thức `2025-03-26` / `2024-11-05`), với cùng cơ chế duyệt. Bật MCP cho workspace trong **Settings → MCP** để kết nối client bên ngoài bằng đoạn cấu hình có sẵn.
- Mọi lệnh đều nhận `--json`. Mã thoát: `0` thành công/đã chạy, `1` lỗi hoặc bị chặn, `2` bị từ chối, `3` đang chờ, `4` hết hạn hoặc đã hủy.

<a id="shortcuts"></a>

## Phím tắt

| Thao tác | Linux / Windows | macOS |
|---|---|---|
| Bảng lệnh | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Truy vấn mới | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Chạy truy vấn | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Explain truy vấn | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Định dạng truy vấn | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Mở danh sách chờ duyệt | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Chia khung sang phải | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Tab sau / tab trước | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Xem mọi phím tắt | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Tài liệu

Tài liệu kỹ thuật viết bằng tiếng Anh.

| Tài liệu | Nội dung |
|---|---|
| [`docs/README.md`](../docs/README.md) | ghi chú kỹ thuật cho từng tính năng |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | bridge cục bộ, các lệnh CLI và MCP server |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | cách phân loại và duyệt câu lệnh |
| [`drivers.md`](../docs/features/drivers.md) | driver của 24 hệ cơ sở dữ liệu và cách thêm hệ mới |
| [`CHANGELOG.md`](../CHANGELOG.md) | thay đổi trong từng bản phát hành |

<a id="build"></a>

## Build từ mã nguồn

Trên Linux (Ubuntu/Debian), cài các thư viện hệ thống trước:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

Trên macOS, cài Xcode Command Line Tools (`xcode-select --install`). Trên Windows, cài Visual Studio C++ Build Tools.

Build ứng dụng desktop và CLI cùng lúc để `manta` nằm cạnh `manta-app`. Thiếu nó, tab agent sẽ cảnh báo và không truy cập được database.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Về icon desktop, SQLCipher và các crate vendored, xem [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Đóng góp

Rất hoan nghênh báo lỗi, cải thiện tài liệu và pull request. Hãy đọc [`CONTRIBUTING.md`](../CONTRIBUTING.md) và mở issue trước khi làm thay đổi lớn.

Đây là bản dịch của [README tiếng Anh](../README.md). Nếu hai bản khác nhau, bản tiếng Anh là bản đúng. Bạn có thể mở pull request để sửa bản dịch.

<a id="security"></a>

## Bảo mật

Manta coi bridge cục bộ (`manta-bridge`) và bộ phân loại câu lệnh là ranh giới bảo mật giữa AI agent và database của bạn. Để báo riêng một lỗ hổng bảo mật, xem [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Giấy phép

Manta là phần mềm tự do nguồn mở, phát hành theo [GNU Affero General Public License v3.0 trở lên](../LICENSE) (`AGPL-3.0-or-later`).

Tên "Manta" và logo Manta được quy định riêng trong [`TRADEMARKS.md`](../TRADEMARKS.md) (AGPL mục 7(e)). Bản fork và bản build đã chỉnh sửa phải dùng tên và icon khác.

Thông báo về phần mềm bên thứ ba nằm trong [README tiếng Anh](../README.md#license).
