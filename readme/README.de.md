<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>Der native Datenbank-Arbeitsbereich, in dem Coding-Agenten mit deinen Daten arbeiten und jeder Schreibzugriff auf dich wartet.</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-TW-dark.svg"><img src="../docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="README.ja.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ja-dark.svg"><img src="../docs/images/readme/lang-ja-light.svg" alt="日本語" height="30"></picture></a>
  <a href="README.ko.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ko-dark.svg"><img src="../docs/images/readme/lang-ko-light.svg" alt="한국어" height="30"></picture></a>
  <a href="README.es.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-es-dark.svg"><img src="../docs/images/readme/lang-es-light.svg" alt="Español" height="30"></picture></a>
  <br>
  <a href="README.pt-BR.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-pt-BR-dark.svg"><img src="../docs/images/readme/lang-pt-BR-light.svg" alt="Português (Brasil)" height="30"></picture></a>
  <a href="README.fr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-fr-dark.svg"><img src="../docs/images/readme/lang-fr-light.svg" alt="Français" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-de-active.svg" alt="Deutsch" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">Demo</a> · <a href="#features">Funktionen</a> · <a href="#install">Installation</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">Tastenkürzel</a> · <a href="#docs">Dokumentation</a> · <a href="#build">Kompilieren</a> · <a href="#license">Lizenz</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Demovideo zu Manta: 5,4 Millionen Zeilen, 35,5 MB RAM, sichere KI-Agenten" width="820" />
  </a>
  <br />
  <sub>
    Demo auf YouTube ansehen: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta ist ein Desktop-Client für 24 Datenbanksysteme, geschrieben in Rust mit GPUI. Coding-Agenten laufen in Tabs neben deinen Tabellen und greifen über die CLI `manta` oder den eingebauten Server `manta mcp` auf die Datenbank zu. Du entscheidest, was sie schreiben dürfen.

## Lesen läuft sofort, Schreiben wartet

| Richtlinie der Verbindung | Agent liest | Agent schreibt |
|---|---|---|
| `read-only` | läuft sofort | gesperrt |
| `approval-required` (Standard) | läuft sofort | **wartet, bis du annimmst oder ablehnst** |
| `auto-approve` | läuft sofort | läuft ohne Rückfrage |

Manta stuft jede Anweisung eines Agenten (SQL, MongoDB MQL oder Redis-Befehle) ein, bevor sie den Treiber erreicht. Lesezugriffe laufen in einem Nur-Lese-Schutz, den das Datenbanksystem selbst durchsetzt. Eine Anweisung, die Manta nicht einstufen kann, gilt als Schreibzugriff. Anweisungen, die die Sitzung verändern würden, werden abgelehnt. Jede Verbindung hat außerdem ein eigenes Zeitlimit für Abfragen von Agenten.

<a id="features"></a>

## Funktionen

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Agenten-Tab neben der Tabelle payments. Der Agent möchte einen Index in einer Produktionsdatenbank anlegen, und der Freigabebereich zeigt das SQL, eine Vorschau und die Schaltflächen Reject, Edit und Approve"><br><b>Freigabebereich</b>: Hier wartet der Schreibzugriff eines Agenten mit Begründung und optionaler Vorschau. Du nimmst ihn an, bearbeitest ihn vorher oder lehnst ihn ab.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Datenraster mit den ersten Zeilen einer Tabelle orders mit 1.000.000 Zeilen"><br><b>Datenraster</b>: Tabellen ansehen und bearbeiten und die Ziele von Fremdschlüsseln einblenden. <b>Data Rewind</b> <code>Pro</code> bewahrt verschlüsselte Kopien geänderter Zeilen 7 Tage lang auf, damit du sie wiederherstellen kannst.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="SQL-Editor mit einer langen Analyseabfrage und 144 Ergebniszeilen darunter"><br><b>SQL-Editor</b>: Vervollständigung nach Kontext, Formatierung mit Erhalt der Kommentare, <code>:parameters</code>, Vim-Modus, gespeicherte Abfragen, SQL-Ordner mit Git-Anbindung und KI-Aktionen direkt im Editor.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Abfrage mit ihrem Ausführungsplan als Diagramm, mit Zeit und Zeilenzahl für jeden Schritt"><br><b>Visuelles EXPLAIN</b>: Lies den Plan als Diagramm, Baum oder Rohausgabe und vergleiche ihn mit einem früheren Lauf.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="ER-Diagramm mit acht Tabellen und Linien zwischen Primär- und Fremdschlüsseln"><br><b>ER-Diagramme</b>: Sieh, wie Tabellen zusammenhängen, ordne sie an und exportiere das Diagramm als SVG, PNG oder Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Server-Dashboard mit PostgreSQL-Sitzungen und den Schaltflächen Cancel und Kill"><br><b>Server-Dashboard</b>: Verfolge laufende Sitzungen und Serverwerte, brich Abfragen ab oder beende Sitzungen.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Befehlspalette über dem Arbeitsbereich mit Aktionen und Coding-Agenten"><br><b>Befehlspalette</b>: Finde Tabellen, Abfragen, Agenten und Aktionen mit <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Zehn eingebaute Coding-Agenten</b><br>Jeder Agent startet mit Anweisungen für dein Datenbanksystem und einer temporären MCP-Konfiguration, ohne dein Git-Repository anzufassen. Manta zeigt den aktuellen Status (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), setzt Sitzungen nach einem Neustart fort und trennt mehrere Anbieterkonten samt Verbrauchsanzeige.</td>
<td width="50%" valign="top"><b>Verschlüsselte Verbindungen</b><br>SSH-Tunnel mit Prüfung der Host-Schlüssel und Jump-Hosts, SOCKS5-Proxys, TLS und Client-Zertifikate, Tunnel für Cloud SQL und Cloudflare, AWS IAM für RDS und Browser-Anmeldung für Cloud-Data-Warehouses. Geheimnisse bleiben im Schlüsselbund des Betriebssystems. Importiere Verbindungen aus TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat und Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Schema-Werkzeuge</b><br>Ändere Tabellenstrukturen und prüfe die DDL vor der Ausführung. Vergleiche und synchronisiere Schemas oder Zeilen zwischen Datenbanken. <code>Pro</code></td>
<td width="50%" valign="top"><b>Daten bewegen</b><br>Kopiere Tabellen zwischen Datenbanksystemen, importiere und exportiere Dateien, sichere Datenbanken und stelle sie wieder her. Öffne CSV-, TSV-, JSON- und XLSX-Dateien ohne Verbindung.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Diagramme, Karten und Auswertungen</b><br>Zeige Ergebnisse als Diagramm oder auf einer Karte und werte deinen lokalen Abfrageverlauf aus. <code>Pro</code></td>
<td width="50%" valign="top"><b>Schnell und schlank, nativ mit Rust + GPUI</b><br>GPU-gerendert, startet sofort und belegt rund 35,5 MB RAM (gemessen unter Linux mit Vulkan). 14 eingebaute Themes, Import von VS-Code-Themes, geteilte Bereiche, anpassbare Tastenkürzel und <code>manta://</code>-Links.</td>
</tr>
</table>

Mit `Pro` markierte Funktionen brauchen eine Lizenz für [Manta Pro](https://mantadb.dev/pricing). Vollständige Liste: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Alles andere ist kostenlos.

Die App gibt es in 14 Sprachen, und sie startet in der Sprache deines Systems. Ändern kannst du sie unter **Einstellungen → Darstellung**.

### Unterstützte Datenbanksysteme

| Gruppe | Systeme |
|---|---|
| Relational | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Analytisch | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Dokumente und Key-Value | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Unterstützte Coding-Agenten

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · eigene CLI-Profile

<a id="install"></a>

## Installation

| System | Voraussetzungen |
|---|---|
| Linux | `x86_64` oder `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 oder neuer), eine Desktop-Sitzung und ein funktionierender Vulkan-Treiber |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) oder Intel (`x86_64`) |
| Windows | Windows 10 1803 (x64) oder neuer |

### Linux und macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

Das Installationsskript legt `manta-app` und die CLI `manta` in `~/.local/bin` ab (nimm den Ordner in deinen `PATH` auf, falls du dazu aufgefordert wirst). Unter Linux landet die App in `~/.local/share/manta` und bekommt einen Desktop-Starter, unter macOS in `~/Applications/Manta.app`. Zum Aktualisieren führst du das Skript erneut aus.

### Windows

In PowerShell ausführen:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta erscheint im Startmenü, und `%LOCALAPPDATA%\Programs\Manta` wird in deinen Benutzer-`PATH` aufgenommen (wirksam in einem neuen Terminal). Deinstallieren kannst du es unter **Settings → Apps → Installed apps**.

Lieber vorher prüfen? Sieh dir [`packaging/install.sh`](../packaging/install.sh) oder [`packaging/install.ps1`](../packaging/install.ps1) an. Mit `MANTA_VERSION=0.2.0` installierst du eine bestimmte Version.

### Pakete

Installationsprogramme und portable Versionen gibt es bei [GitHub Releases](https://github.com/manta-db/manta/releases):

| Plattform | Paket | Installation |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (universell) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | `Manta-*-macos-*.dmg` öffnen und `Manta.app` nach `Applications` ziehen |
| Windows (x86_64) | `setup.exe` · `portable.zip` | `manta-*-setup.exe` ausführen oder `manta-*-portable.zip` entpacken |

Jedes Paket enthält `manta-app` und `manta`. Jeder Version liegen `SHA256SUMS.txt` und eine signierte `manifest.json` bei.

> [!NOTE]
> Die `.dmg`-Dateien für macOS sind noch nicht notarisiert, deshalb blockiert macOS das erste Öffnen: Gehe zu **System Settings → Privacy & Security → Open Anyway**. Mit dem Installationsbefehl oben entfällt dieser Schritt. Die Windows-Programme haben noch keine Authenticode-Signatur.

<a id="agent-cli--mcp"></a>

## Agenten-CLI und MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Agenten, die du aus einem Arbeitsbereich startest, erhalten ein begrenztes `MANTA_TOKEN` und eine CLI `manta`, die an diese Verbindung gebunden ist:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` nimmt nur lesende Anweisungen an. Schreibzugriffe und gefährliche Funktionen werden abgelehnt, bevor sie den Treiber erreichen.
- `manta mutate` schickt eine Schreibanfrage an den Freigabebereich und gibt eine Freigabe-ID zurück. Mit `manta wait` wartet der Agent auf deine Entscheidung.
- `manta mcp` startet einen MCP-Server über stdio mit JSON-RPC 2.0 (Protokoll `2025-03-26` / `2024-11-05`) und derselben Freigabe. Aktiviere MCP für den Arbeitsbereich unter **Settings → MCP**, um externe Clients mit fertigen Konfigurationsblöcken zu verbinden.
- Alle Befehle unterstützen `--json`. Exit-Codes: `0` ok/ausgeführt, `1` Fehler oder gesperrt, `2` abgelehnt, `3` ausstehend, `4` abgelaufen oder abgebrochen.

<a id="shortcuts"></a>

## Tastenkürzel

| Aktion | Linux / Windows | macOS |
|---|---|---|
| Befehlspalette | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Neue Abfrage | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Abfrage ausführen | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Ausführungsplan anzeigen | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Abfrage formatieren | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Freigaben öffnen | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Nach rechts teilen | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Nächster / vorheriger Tab | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Alle Tastenkürzel anzeigen | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Dokumentation

Die technische Dokumentation ist auf Englisch.

| Dokument | Inhalt |
|---|---|
| [`docs/README.md`](../docs/README.md) | technische Notizen zu jeder Funktion |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | die lokale Bridge, die CLI-Befehle und der MCP-Server |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | wie Anweisungen eingestuft und freigegeben werden |
| [`drivers.md`](../docs/features/drivers.md) | die Treiber der 24 Datenbanksysteme und wie man weitere ergänzt |
| [`CHANGELOG.md`](../CHANGELOG.md) | Änderungen in jeder Version |

<a id="build"></a>

## Aus dem Quellcode kompilieren

Installiere unter Linux (Ubuntu/Debian) zuerst die nötigen Systembibliotheken:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

Installiere unter macOS die Xcode Command Line Tools (`xcode-select --install`) und unter Windows die Visual Studio C++ Build Tools.

Kompiliere Desktop-App und CLI zusammen, damit `manta` neben `manta-app` liegt. Fehlt sie, zeigen Agenten-Tabs eine Warnung und erreichen die Datenbank nicht.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Hinweise zu Desktop-Symbolen, SQLCipher und den Crates in `vendor/` stehen in [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Mitentwickeln

Fehlerberichte, Verbesserungen der Dokumentation und Pull Requests sind willkommen. Lies [`CONTRIBUTING.md`](../CONTRIBUTING.md) und eröffne ein Issue, bevor du eine größere Änderung beginnst.

Diese Seite ist eine Übersetzung der [englischen README](../README.md). Bei Abweichungen gilt die englische Fassung. Korrekturen kannst du als Pull Request einreichen.

<a id="security"></a>

## Sicherheit

Manta behandelt die lokale Bridge (`manta-bridge`) und die Einstufung der Anweisungen als Sicherheitsgrenze zwischen KI-Agenten und deinen Datenbanken. Wie du eine Sicherheitslücke vertraulich meldest, steht in [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Lizenz

Manta ist freie Open-Source-Software unter der [GNU Affero General Public License v3.0 oder neuer](../LICENSE) (`AGPL-3.0-or-later`).

Für den Namen „Manta“ und das Logo gilt gesondert [`TRADEMARKS.md`](../TRADEMARKS.md) (AGPL, Abschnitt 7(e)). Forks und geänderte Versionen müssen einen anderen Namen und ein anderes Symbol verwenden.

Hinweise zu Drittanbietern stehen in der [englischen README](../README.md#license).
