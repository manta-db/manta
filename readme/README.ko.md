<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>코딩 에이전트가 내 데이터로 작업하고, 모든 쓰기는 내 승인을 기다리는 네이티브 데이터베이스 작업 공간.</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-TW-dark.svg"><img src="../docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="README.ja.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ja-dark.svg"><img src="../docs/images/readme/lang-ja-light.svg" alt="日本語" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-ko-active.svg" alt="한국어" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">데모</a> · <a href="#features">기능</a> · <a href="#install">설치</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">단축키</a> · <a href="#docs">문서</a> · <a href="#build">빌드</a> · <a href="#license">라이선스</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta 데모 영상: 540만 행, 메모리 35.5 MB, 안전한 AI 에이전트" width="820" />
  </a>
  <br />
  <sub>
    YouTube에서 데모 보기: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta는 데이터베이스 엔진 24종을 지원하는 데스크톱 클라이언트로, Rust와 GPUI로 만들었습니다. 코딩 에이전트는 테이블 옆 탭에서 실행되며 `manta` CLI나 내장 `manta mcp` 서버를 통해 데이터베이스에 접근합니다. 무엇을 쓸 수 있는지는 사용자가 정합니다.

## 읽기는 바로 실행, 쓰기는 승인 대기

| 연결 정책 | 에이전트 읽기 | 에이전트 쓰기 |
|---|---|---|
| `read-only` | 바로 실행 | 차단 |
| `approval-required` (기본값) | 바로 실행 | **승인하거나 거부할 때까지 대기** |
| `auto-approve` | 바로 실행 | 묻지 않고 실행 |

에이전트가 보내는 모든 구문(SQL, MongoDB MQL, Redis 명령)은 드라이버에 닿기 전에 분류됩니다. 읽기는 엔진이 강제하는 읽기 전용 보호 안에서 실행됩니다. 분류할 수 없는 구문은 쓰기로 처리하고, 세션 상태를 바꾸는 구문은 거부합니다. 에이전트 쿼리 제한 시간은 연결마다 따로 정할 수 있습니다.

<a id="features"></a>

## 기능

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="payments 테이블 옆의 에이전트 탭. 에이전트가 운영 데이터베이스에 인덱스 생성을 요청했고, 승인 패널에 SQL, 미리보기, Reject·Edit·Approve 버튼이 보인다"><br><b>승인 패널</b>: 에이전트의 쓰기는 이유와 선택적 미리보기와 함께 여기서 기다립니다. 승인하거나, 고친 뒤 실행하거나, 거부할 수 있습니다.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="1,000,000행이 있는 orders 테이블의 첫 행들을 보여 주는 데이터 그리드"><br><b>데이터 그리드</b>: 테이블을 살펴보고 편집하며, 외래 키가 가리키는 행을 바로 확인합니다. <b>Data Rewind</b> <code>Pro</code>는 변경한 행의 암호화된 스냅샷을 7일간 보관해 복원할 수 있게 합니다.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="긴 분석 쿼리와 그 아래 144행의 결과가 있는 SQL 편집기"><br><b>SQL 편집기</b>: 문맥에 맞는 자동 완성, 주석을 보존하는 서식 정리, <code>:parameters</code>, Vim 모드, 저장된 쿼리, Git을 인식하는 SQL 폴더, 인라인 AI 작업.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="쿼리와 단계별 시간 및 행 수를 표시한 실행 계획 다이어그램"><br><b>시각적 EXPLAIN</b>: 실행 계획을 다이어그램, 트리, 원본 출력으로 보고 이전 실행과 비교합니다.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="기본 키와 외래 키가 선으로 연결된 테이블 8개의 ER 다이어그램"><br><b>ER 다이어그램</b>: 테이블이 어떻게 연결되는지 보고, 배치를 바꾸고, SVG, PNG, Mermaid로 내보냅니다.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="PostgreSQL 세션 목록과 Cancel, Kill 버튼이 있는 서버 대시보드"><br><b>서버 대시보드</b>: 실시간 세션과 서버 지표를 확인하고, 쿼리를 취소하거나 세션을 종료합니다.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="작업 공간 위에 열린 명령 팔레트. 작업과 코딩 에이전트가 나열되어 있다"><br><b>명령 팔레트</b>: <kbd>Ctrl</kbd>+<kbd>K</kbd>로 테이블, 쿼리, 에이전트, 작업을 찾습니다.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>코딩 에이전트 10종 내장</b><br>각 에이전트는 사용 중인 엔진에 맞는 지침과 임시 MCP 설정으로 시작하며 Git 저장소는 건드리지 않습니다. Manta는 실시간 상태(<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>)를 보여 주고, 재시작 후 세션을 이어 가며, 여러 제공업체 계정을 분리하고 사용량을 표시합니다.</td>
<td width="50%" valign="top"><b>암호화된 연결</b><br>호스트 키 확인과 점프 호스트를 지원하는 SSH 터널, SOCKS5 프록시, TLS와 클라이언트 인증서, Cloud SQL 및 Cloudflare 터널, RDS용 AWS IAM, 클라우드 웨어하우스 브라우저 로그인. 비밀 정보는 운영체제 키링에 보관됩니다. TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat, Beekeeper Studio에서 연결을 가져올 수 있습니다.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>스키마 도구</b><br>테이블 구조를 바꾸고 실행 전에 DDL을 미리 봅니다. 데이터베이스 간 스키마나 행을 비교하고 동기화합니다. <code>Pro</code></td>
<td width="50%" valign="top"><b>데이터 이동</b><br>서로 다른 엔진 간에 테이블을 복사하고, 파일을 가져오고 내보내며, 데이터베이스를 백업하고 복원합니다. CSV, TSV, JSON, XLSX 파일은 연결 없이 엽니다.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>차트, 지도, 쿼리 분석</b><br>쿼리 결과를 차트나 지도로 표시하고, 로컬 쿼리 기록에서 분석 정보를 얻습니다. <code>Pro</code></td>
<td width="50%" valign="top"><b>빠르고 가벼운 네이티브 Rust + GPUI</b><br>GPU로 렌더링하고 즉시 시작하며, 메모리는 약 35.5 MB를 사용합니다(Linux Vulkan에서 측정). 내장 테마 14종, VS Code 테마 가져오기, 분할 창, 사용자 지정 단축키, <code>manta://</code> 딥 링크를 지원합니다.</td>
</tr>
</table>

`Pro` 표시가 있는 기능은 [Manta Pro](https://mantadb.dev/pricing) 라이선스가 필요합니다. 전체 목록: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. 나머지 기능은 모두 무료입니다.

앱은 14개 언어를 지원하며 시스템 언어로 시작합니다. 바꾸려면 **설정 → 모양**에서 설정하세요.

### 지원하는 데이터베이스 엔진

| 분류 | 엔진 |
|---|---|
| 관계형 | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| 분석 | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| 문서 및 키-값 | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### 지원하는 코딩 에이전트

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · 사용자 지정 CLI 프로필

<a id="install"></a>

## 설치

| 운영체제 | 요구 사항 |
|---|---|
| Linux | `x86_64` 또는 `aarch64`, glibc 2.35 이상(Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 이상), 데스크톱 세션과 작동하는 Vulkan 드라이버 |
| macOS | macOS 13.0 이상, Apple Silicon(`arm64`) 또는 Intel(`x86_64`) |
| Windows | x64 Windows 10 1803 이상 |

### Linux 및 macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

설치 프로그램은 `manta-app`과 `manta` CLI를 `~/.local/bin`에 넣습니다(안내가 나오면 `PATH`에 추가하세요). Linux에서는 앱을 `~/.local/share/manta`에 설치하고 데스크톱 실행 항목을 만들며, macOS에서는 `~/Applications/Manta.app`에 설치합니다. 업데이트하려면 스크립트를 다시 실행하세요.

### Windows

PowerShell에서 실행하세요:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta가 시작 메뉴에 나타나고 `%LOCALAPPDATA%\Programs\Manta`가 사용자 `PATH`에 추가됩니다(새 터미널을 열면 적용됩니다). 제거는 **Settings → Apps → Installed apps**에서 합니다.

실행 전에 내용을 확인하려면 [`packaging/install.sh`](../packaging/install.sh) 또는 [`packaging/install.ps1`](../packaging/install.ps1)을 보세요. 특정 버전을 설치하려면 `MANTA_VERSION=0.2.0`을 설정하세요.

### 패키지

설치 프로그램과 포터블 버전은 [GitHub Releases](https://github.com/manta-db/manta/releases)에서 받으세요:

| 플랫폼 | 패키지 | 설치 방법 |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux(공용) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | `Manta-*-macos-*.dmg`를 열고 `Manta.app`을 `Applications`로 드래그 |
| Windows (x86_64) | `setup.exe` · `portable.zip` | `manta-*-setup.exe`를 실행하거나 `manta-*-portable.zip`의 압축을 풀기 |

모든 패키지에는 `manta-app`과 `manta`가 함께 들어 있습니다. 각 릴리스에는 `SHA256SUMS.txt`와 서명된 `manifest.json`이 첨부됩니다.

> [!NOTE]
> macOS `.dmg` 빌드는 아직 공증을 받지 않아 처음 열 때 macOS가 차단합니다. **System Settings → Privacy & Security → Open Anyway**로 이동하세요. 위의 설치 명령을 쓰면 이 단계가 필요 없습니다. Windows 바이너리에는 아직 Authenticode 서명이 없습니다.

<a id="agent-cli--mcp"></a>

## 에이전트 CLI와 MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

작업 공간에서 실행한 에이전트는 범위가 제한된 `MANTA_TOKEN`과 해당 연결에 묶인 `manta` CLI를 받습니다:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query`는 읽기 구문만 받습니다. 쓰기와 위험한 함수는 드라이버에 닿기 전에 거부됩니다.
- `manta mutate`는 쓰기 요청을 승인 패널에 보내고 승인 ID를 돌려줍니다. 에이전트는 `manta wait`로 사용자의 결정을 기다립니다.
- `manta mcp`는 stdio 방식의 JSON-RPC 2.0 MCP 서버(프로토콜 `2025-03-26` / `2024-11-05`)를 실행하며 같은 승인 절차를 거칩니다. **Settings → MCP**에서 작업 공간 MCP를 켜면 바로 붙여 넣을 수 있는 설정으로 외부 클라이언트를 연결할 수 있습니다.
- 모든 명령은 `--json`을 지원합니다. 종료 코드: `0` 성공/실행됨, `1` 오류 또는 차단, `2` 거부됨, `3` 대기 중, `4` 만료 또는 취소됨.

<a id="shortcuts"></a>

## 단축키

| 작업 | Linux / Windows | macOS |
|---|---|---|
| 명령 팔레트 | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| 새 쿼리 | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| 쿼리 실행 | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| 실행 계획 보기 | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| 쿼리 서식 정리 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| 승인 목록 열기 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| 오른쪽으로 분할 | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| 다음 / 이전 탭 | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| 모든 단축키 보기 | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## 문서

기술 문서는 영어로 제공됩니다.

| 문서 | 내용 |
|---|---|
| [`docs/README.md`](../docs/README.md) | 기능별 기술 노트 |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | 로컬 브리지, CLI 명령, MCP 서버 |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | 구문을 분류하고 승인하는 방식 |
| [`drivers.md`](../docs/features/drivers.md) | 엔진 24종의 드라이버와 새 엔진 추가 방법 |
| [`CHANGELOG.md`](../CHANGELOG.md) | 릴리스별 변경 사항 |

<a id="build"></a>

## 소스에서 빌드

Linux(Ubuntu/Debian)에서는 필요한 시스템 라이브러리를 먼저 설치하세요:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

macOS에서는 Xcode Command Line Tools(`xcode-select --install`)를, Windows에서는 Visual Studio C++ Build Tools를 설치하세요.

`manta`가 `manta-app` 옆에 놓이도록 데스크톱 앱과 CLI를 함께 빌드하세요. `manta`가 없으면 에이전트 탭에 경고가 표시되고 데이터베이스에 접근할 수 없습니다.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

데스크톱 아이콘, SQLCipher, vendored crate에 관한 내용은 [build and packaging](../docs/features/build-and-packaging.md)에 있습니다.

<a id="development"></a>

## 개발 참여

버그 신고, 문서 개선, pull request를 환영합니다. [`CONTRIBUTING.md`](../CONTRIBUTING.md)를 읽고, 큰 변경은 먼저 issue를 열어 주세요.

이 문서는 [영어 README](../README.md)의 번역입니다. 내용이 다르면 영어판이 우선합니다. 번역 수정 pull request도 환영합니다.

<a id="security"></a>

## 보안

Manta는 로컬 브리지(`manta-bridge`)와 구문 분류기를 AI 에이전트와 데이터베이스 사이의 보안 경계로 다룹니다. 보안 취약점을 비공개로 신고하려면 [`SECURITY.md`](../SECURITY.md)를 보세요.

<a id="license"></a>

## 라이선스

Manta는 자유 오픈 소스 소프트웨어이며 [GNU Affero General Public License v3.0 이상](../LICENSE)(`AGPL-3.0-or-later`)으로 배포됩니다.

"Manta" 이름과 로고는 [`TRADEMARKS.md`](../TRADEMARKS.md)에서 별도로 다룹니다(AGPL 7(e)항). 포크와 수정 빌드는 다른 이름과 아이콘을 써야 합니다.

서드파티 고지는 [영어 README](../README.md#license)에 있습니다.
