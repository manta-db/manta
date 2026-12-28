<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>Нативная среда для работы с базами данных, где ИИ-агенты работают с вашими данными, а каждая запись ждёт вашего решения.</strong>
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
  <a href="README.de.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-de-dark.svg"><img src="../docs/images/readme/lang-de-light.svg" alt="Deutsch" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-ru-active.svg" alt="Русский" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">демо</a> · <a href="#features">возможности</a> · <a href="#install">установка</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">горячие клавиши</a> · <a href="#docs">документация</a> · <a href="#build">сборка</a> · <a href="#license">лицензия</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Демонстрация Manta: 5,4 млн строк, 35,5 МБ памяти, безопасные ИИ-агенты" width="820" />
  </a>
  <br />
  <sub>
    Смотреть демо на YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta — настольный клиент для 24 СУБД, написанный на Rust с использованием GPUI. ИИ-агенты для программирования работают во вкладках рядом с вашими таблицами и обращаются к базе через CLI `manta` или встроенный сервер `manta mcp`. Что им можно записывать, решаете вы.

## Чтение выполняется сразу, запись ждёт

| Политика подключения | Чтение агентом | Запись агентом |
|---|---|---|
| `read-only` | выполняется сразу | запрещена |
| `approval-required` (по умолчанию) | выполняется сразу | **ждёт, пока вы её примете или отклоните** |
| `auto-approve` | выполняется сразу | выполняется без вопросов |

Manta классифицирует каждую команду агента (SQL, MongoDB MQL или команды Redis) до того, как она попадёт в драйвер. Чтение выполняется под защитой «только чтение», которую обеспечивает сама СУБД. Команда, которую Manta не может классифицировать, считается записью, а команда, меняющая сессию, отклоняется. Для каждого подключения задаётся свой тайм-аут запросов агента.

<a id="features"></a>

## Возможности

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Вкладка агента рядом с таблицей payments. Агент просит создать индекс в рабочей базе, а панель подтверждения показывает SQL, предпросмотр и кнопки Reject, Edit и Approve"><br><b>Панель подтверждения</b>: запись агента ждёт здесь вместе с причиной и необязательным предпросмотром. Её можно принять, сначала изменить или отклонить.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Таблица данных с первыми строками таблицы orders на 1 000 000 строк"><br><b>Таблица данных</b>: просматривайте и редактируйте таблицы, смотрите строки, на которые указывают внешние ключи. <b>Data Rewind</b> <code>Pro</code> 7 дней хранит зашифрованные копии изменённых строк, чтобы их можно было восстановить.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Редактор SQL с длинным аналитическим запросом и 144 строками результата под ним"><br><b>Редактор SQL</b>: автодополнение с учётом контекста, форматирование с сохранением комментариев, <code>:parameters</code>, режим Vim, сохранённые запросы, папки SQL с поддержкой Git и действия ИИ прямо в редакторе.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Запрос и его план выполнения в виде схемы со временем и числом строк для каждого шага"><br><b>Наглядный EXPLAIN</b>: смотрите план в виде схемы, дерева или исходного вывода и сравнивайте его с прошлым запуском.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="ER-диаграмма из восьми таблиц с линиями между первичными и внешними ключами"><br><b>ER-диаграммы</b>: смотрите, как связаны таблицы, располагайте их удобно и экспортируйте диаграмму в SVG, PNG или Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Панель сервера со списком сессий PostgreSQL и кнопками Cancel и Kill"><br><b>Панель сервера</b>: следите за активными сессиями и показателями сервера, отменяйте запросы и завершайте сессии.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Палитра команд поверх рабочей области со списком действий и агентов"><br><b>Палитра команд</b>: находите таблицы, запросы, агентов и действия с помощью <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Десять встроенных агентов</b><br>Каждый агент запускается с инструкциями для вашей СУБД и временной настройкой MCP, не затрагивая ваш Git-репозиторий. Manta показывает текущее состояние (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), возобновляет сессии после перезапуска и разделяет несколько учётных записей провайдеров с показом расхода.</td>
<td width="50%" valign="top"><b>Шифрованные подключения</b><br>SSH-туннели с проверкой ключей хоста и промежуточными узлами, прокси SOCKS5, TLS и клиентские сертификаты, туннели Cloud SQL и Cloudflare, AWS IAM для RDS и вход через браузер для облачных хранилищ данных. Секреты хранятся в системном хранилище ключей. Подключения можно импортировать из TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat и Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Работа со схемой</b><br>Меняйте структуру таблиц и проверяйте DDL до выполнения. Сравнивайте и синхронизируйте схемы или строки между базами. <code>Pro</code></td>
<td width="50%" valign="top"><b>Перенос данных</b><br>Копируйте таблицы между разными СУБД, импортируйте и экспортируйте файлы, создавайте и восстанавливайте резервные копии. Открывайте файлы CSV, TSV, JSON и XLSX без подключения.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Графики, карты и аналитика</b><br>Показывайте результаты запросов на графиках или на карте и анализируйте локальную историю запросов. <code>Pro</code></td>
<td width="50%" valign="top"><b>Быстрое и лёгкое нативное приложение на Rust + GPUI</b><br>Отрисовка на GPU, мгновенный запуск и около 35,5 МБ памяти (измерено на Linux с Vulkan). 14 встроенных тем, импорт тем VS Code, разделение панелей, настраиваемые горячие клавиши и ссылки <code>manta://</code>.</td>
</tr>
</table>

Для функций с пометкой `Pro` нужна лицензия [Manta Pro](https://mantadb.dev/pricing). Полный список: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Всё остальное бесплатно.

Приложение доступно на 14 языках и запускается на языке системы. Изменить язык можно в разделе **Настройки → Оформление**.

### Поддерживаемые СУБД

| Группа | СУБД |
|---|---|
| Реляционные | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Аналитические | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Документные и «ключ — значение» | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Поддерживаемые агенты

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · собственные профили CLI

<a id="install"></a>

## Установка

| Система | Требования |
|---|---|
| Linux | `x86_64` или `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 или новее), графический сеанс и рабочий драйвер Vulkan |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) или Intel (`x86_64`) |
| Windows | Windows 10 1803 x64 или новее |

### Linux и macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

Установщик помещает `manta-app` и CLI `manta` в `~/.local/bin` (добавьте этот каталог в `PATH`, если появится подсказка). В Linux приложение устанавливается в `~/.local/share/manta` с ярлыком в меню, в macOS — в `~/Applications/Manta.app`. Чтобы обновить, запустите скрипт ещё раз.

### Windows

Выполните в PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta появится в меню «Пуск», а `%LOCALAPPDATA%\Programs\Manta` добавится в пользовательский `PATH` (откройте новый терминал). Удалить программу можно в **Settings → Apps → Installed apps**.

Хотите сначала прочитать скрипт? Смотрите [`packaging/install.sh`](../packaging/install.sh) или [`packaging/install.ps1`](../packaging/install.ps1). Чтобы установить определённую версию, задайте `MANTA_VERSION=0.2.0`.

### Пакеты

Установщики и портативные версии доступны на [GitHub Releases](https://github.com/manta-db/manta/releases):

| Платформа | Пакет | Установка |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (универсальный) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | откройте `Manta-*-macos-*.dmg` и перетащите `Manta.app` в `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | запустите `manta-*-setup.exe` или распакуйте `manta-*-portable.zip` |

В каждом пакете есть и `manta-app`, и `manta`. К каждому выпуску приложены `SHA256SUMS.txt` и подписанный `manifest.json`.

> [!NOTE]
> Сборки `.dmg` для macOS пока не нотаризованы, поэтому macOS блокирует первый запуск: откройте **System Settings → Privacy & Security → Open Anyway**. При установке командой выше этот шаг не нужен. У программ для Windows пока нет подписи Authenticode.

<a id="agent-cli--mcp"></a>

## CLI для агентов и MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Агенты, запущенные из рабочей области, получают `MANTA_TOKEN` с ограниченными правами и CLI `manta`, привязанную к этому подключению:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` принимает только команды чтения; запись и опасные функции отклоняются до обращения к драйверу.
- `manta mutate` отправляет запрос на запись в панель подтверждения и возвращает его идентификатор; агент ждёт вашего решения с помощью `manta wait`.
- `manta mcp` запускает MCP-сервер JSON-RPC 2.0 через stdio (протокол `2025-03-26` / `2024-11-05`) с тем же подтверждением записи. Включите MCP рабочей области в **Settings → MCP**, чтобы подключить внешние клиенты с помощью готовых фрагментов настроек.
- Все команды поддерживают `--json`. Коды завершения: `0` успешно/выполнено, `1` ошибка или запрет, `2` отклонено, `3` ожидает, `4` истекло или отменено.

<a id="shortcuts"></a>

## Горячие клавиши

| Действие | Linux / Windows | macOS |
|---|---|---|
| Палитра команд | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Новый запрос | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Выполнить запрос | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Показать план запроса | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Форматировать запрос | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Открыть подтверждения | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Разделить вправо | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Следующая / предыдущая вкладка | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Показать все сочетания | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Документация

Техническая документация на английском языке.

| Документ | Содержание |
|---|---|
| [`docs/README.md`](../docs/README.md) | технические заметки по каждой функции |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | локальный мост, команды CLI и MCP-сервер |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | как команды классифицируются и подтверждаются |
| [`drivers.md`](../docs/features/drivers.md) | драйверы 24 СУБД и добавление новых |
| [`CHANGELOG.md`](../CHANGELOG.md) | изменения в каждом выпуске |

<a id="build"></a>

## Сборка из исходного кода

В Linux (Ubuntu/Debian) сначала установите нужные системные библиотеки:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

В macOS установите Xcode Command Line Tools (`xcode-select --install`), в Windows — Visual Studio C++ Build Tools.

Собирайте приложение и CLI вместе, чтобы `manta` лежала рядом с `manta-app`. Без неё вкладки агентов показывают предупреждение и не могут обратиться к базе.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

О значках, SQLCipher и крейтах из `vendor/` читайте в [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Разработка

Мы рады сообщениям об ошибках, улучшениям документации и pull request. Прочитайте [`CONTRIBUTING.md`](../CONTRIBUTING.md) и создайте issue, прежде чем начинать большое изменение.

Это перевод [английского README](../README.md). При расхождениях верна английская версия. Исправления перевода можно прислать через pull request.

<a id="security"></a>

## Безопасность

Manta рассматривает локальный мост (`manta-bridge`) и классификатор команд как границу безопасности между ИИ-агентами и вашими базами. О том, как сообщить об уязвимости конфиденциально, написано в [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Лицензия

Manta — свободное ПО с открытым исходным кодом под лицензией [GNU Affero General Public License v3.0 или более поздней версии](../LICENSE) (`AGPL-3.0-or-later`).

Правила для названия «Manta» и логотипа отдельно описаны в [`TRADEMARKS.md`](../TRADEMARKS.md) (раздел 7(e) AGPL). Форки и изменённые сборки должны использовать другое название и другой значок.

Сведения о сторонних компонентах есть в [английском README](../README.md#license).
