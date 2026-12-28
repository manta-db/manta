<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>Нативне середовище для роботи з базами даних, де ШІ-агенти працюють з вашими даними, а кожен запис чекає на ваше рішення.</strong>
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
  <a href="README.ru.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ru-dark.svg"><img src="../docs/images/readme/lang-ru-light.svg" alt="Русский" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-uk-active.svg" alt="Українська" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">демо</a> · <a href="#features">можливості</a> · <a href="#install">встановлення</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">гарячі клавіші</a> · <a href="#docs">документація</a> · <a href="#build">збірка</a> · <a href="#license">ліцензія</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Демонстрація Manta: 5,4 млн рядків, 35,5 МБ пам’яті, безпечні ШІ-агенти" width="820" />
  </a>
  <br />
  <sub>
    Дивитися демо на YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta — настільний клієнт для 24 СУБД, написаний на Rust із використанням GPUI. ШІ-агенти для програмування працюють у вкладках поруч із вашими таблицями та звертаються до бази через CLI `manta` або вбудований сервер `manta mcp`. Що їм можна записувати, вирішуєте ви.

## Читання виконується одразу, запис чекає

| Політика підключення | Читання агентом | Запис агентом |
|---|---|---|
| `read-only` | виконується одразу | заборонено |
| `approval-required` (типово) | виконується одразу | **чекає, доки ви його приймете або відхилите** |
| `auto-approve` | виконується одразу | виконується без запитань |

Manta класифікує кожну команду агента (SQL, MongoDB MQL або команди Redis), перш ніж вона потрапить до драйвера. Читання виконується під захистом «лише читання», який забезпечує сама СУБД. Команда, яку Manta не може класифікувати, вважається записом, а команда, що змінює сесію, відхиляється. Для кожного підключення задається власний тайм-аут запитів агента.

<a id="features"></a>

## Можливості

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Вкладка агента поруч із таблицею payments. Агент просить створити індекс у робочій базі, а панель підтвердження показує SQL, попередній перегляд і кнопки Reject, Edit та Approve"><br><b>Панель підтвердження</b>: запис агента чекає тут разом із причиною та необов’язковим попереднім переглядом. Його можна прийняти, спершу змінити або відхилити.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Сітка даних із першими рядками таблиці orders на 1 000 000 рядків"><br><b>Сітка даних</b>: переглядайте й редагуйте таблиці, дивіться рядки, на які вказують зовнішні ключі. <b>Data Rewind</b> <code>Pro</code> 7 днів зберігає зашифровані копії змінених рядків, щоб їх можна було відновити.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Редактор SQL із довгим аналітичним запитом і 144 рядками результату під ним"><br><b>Редактор SQL</b>: автодоповнення з урахуванням контексту, форматування зі збереженням коментарів, <code>:parameters</code>, режим Vim, збережені запити, папки SQL з підтримкою Git і дії ШІ просто в редакторі.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Запит і його план виконання у вигляді схеми з часом і кількістю рядків для кожного кроку"><br><b>Наочний EXPLAIN</b>: переглядайте план як схему, дерево або вихідний текст і порівнюйте його з попереднім запуском.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="ER-діаграма з восьми таблиць із лініями між первинними та зовнішніми ключами"><br><b>ER-діаграми</b>: дивіться, як пов’язані таблиці, розташовуйте їх зручно та експортуйте діаграму в SVG, PNG або Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Панель сервера зі списком сесій PostgreSQL і кнопками Cancel та Kill"><br><b>Панель сервера</b>: стежте за активними сесіями та показниками сервера, скасовуйте запити й завершуйте сесії.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Палітра команд поверх робочої області зі списком дій та агентів"><br><b>Палітра команд</b>: знаходьте таблиці, запити, агентів і дії за допомогою <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Десять вбудованих агентів</b><br>Кожен агент запускається з інструкціями для вашої СУБД і тимчасовим налаштуванням MCP, не торкаючись вашого Git-репозиторію. Manta показує поточний стан (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), відновлює сесії після перезапуску та розділяє кілька облікових записів провайдерів із показом витрат.</td>
<td width="50%" valign="top"><b>Шифровані підключення</b><br>SSH-тунелі з перевіркою ключів хоста та проміжними вузлами, проксі SOCKS5, TLS і клієнтські сертифікати, тунелі Cloud SQL і Cloudflare, AWS IAM для RDS і вхід через браузер для хмарних сховищ даних. Секрети зберігаються в системному сховищі ключів. Підключення можна імпортувати з TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat і Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Робота зі схемою</b><br>Змінюйте структуру таблиць і перевіряйте DDL до виконання. Порівнюйте та синхронізуйте схеми або рядки між базами. <code>Pro</code></td>
<td width="50%" valign="top"><b>Перенесення даних</b><br>Копіюйте таблиці між різними СУБД, імпортуйте та експортуйте файли, створюйте й відновлюйте резервні копії. Відкривайте файли CSV, TSV, JSON і XLSX без підключення.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Графіки, карти та аналітика</b><br>Показуйте результати запитів на графіках або на карті та аналізуйте локальну історію запитів. <code>Pro</code></td>
<td width="50%" valign="top"><b>Швидкий і легкий нативний застосунок на Rust + GPUI</b><br>Малювання на GPU, миттєвий запуск і близько 35,5 МБ пам’яті (виміряно на Linux із Vulkan). 14 вбудованих тем, імпорт тем VS Code, поділ панелей, налаштовувані гарячі клавіші та посилання <code>manta://</code>.</td>
</tr>
</table>

Для функцій із позначкою `Pro` потрібна ліцензія [Manta Pro](https://mantadb.dev/pricing). Повний список: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Усе інше безкоштовне.

Застосунок доступний 14 мовами й запускається мовою системи. Змінити мову можна в розділі **Налаштування → Вигляд**.

### Підтримувані СУБД

| Група | СУБД |
|---|---|
| Реляційні | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Аналітичні | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Документні та «ключ — значення» | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Підтримувані агенти

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · власні профілі CLI

<a id="install"></a>

## Встановлення

| Система | Вимоги |
|---|---|
| Linux | `x86_64` або `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 або новіші), графічний сеанс і робочий драйвер Vulkan |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) або Intel (`x86_64`) |
| Windows | Windows 10 1803 x64 або новіша |

### Linux і macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

Інсталятор розміщує `manta-app` і CLI `manta` у `~/.local/bin` (додайте цей каталог до `PATH`, якщо з’явиться підказка). У Linux застосунок встановлюється в `~/.local/share/manta` з ярликом у меню, у macOS — у `~/Applications/Manta.app`. Щоб оновити, запустіть скрипт ще раз.

### Windows

Виконайте в PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta з’явиться в меню «Пуск», а `%LOCALAPPDATA%\Programs\Manta` додасться до `PATH` користувача (відкрийте новий термінал). Видалити програму можна в **Settings → Apps → Installed apps**.

Хочете спершу прочитати скрипт? Дивіться [`packaging/install.sh`](../packaging/install.sh) або [`packaging/install.ps1`](../packaging/install.ps1). Щоб встановити певну версію, задайте `MANTA_VERSION=0.2.0`.

### Пакети

Інсталятори та портативні версії доступні на [GitHub Releases](https://github.com/manta-db/manta/releases):

| Платформа | Пакет | Встановлення |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (універсальний) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | відкрийте `Manta-*-macos-*.dmg` і перетягніть `Manta.app` до `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | запустіть `manta-*-setup.exe` або розпакуйте `manta-*-portable.zip` |

Кожен пакет містить і `manta-app`, і `manta`. До кожного випуску додано `SHA256SUMS.txt` і підписаний `manifest.json`.

> [!NOTE]
> Збірки `.dmg` для macOS ще не нотаризовано, тому macOS блокує перший запуск: відкрийте **System Settings → Privacy & Security → Open Anyway**. Під час встановлення командою вище цей крок не потрібен. Програми для Windows ще не мають підпису Authenticode.

<a id="agent-cli--mcp"></a>

## CLI для агентів і MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Агенти, запущені з робочої області, отримують `MANTA_TOKEN` з обмеженими правами та CLI `manta`, прив’язану до цього підключення:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` приймає лише команди читання; запис і небезпечні функції відхиляються до звернення до драйвера.
- `manta mutate` надсилає запит на запис до панелі підтвердження та повертає його ідентифікатор; агент чекає на ваше рішення за допомогою `manta wait`.
- `manta mcp` запускає MCP-сервер JSON-RPC 2.0 через stdio (протокол `2025-03-26` / `2024-11-05`) з тим самим підтвердженням запису. Увімкніть MCP робочої області в **Settings → MCP**, щоб підключити зовнішні клієнти за допомогою готових фрагментів налаштувань.
- Усі команди підтримують `--json`. Коди завершення: `0` успішно/виконано, `1` помилка або заборона, `2` відхилено, `3` очікує, `4` прострочено або скасовано.

<a id="shortcuts"></a>

## Гарячі клавіші

| Дія | Linux / Windows | macOS |
|---|---|---|
| Палітра команд | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Новий запит | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Виконати запит | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Показати план запиту | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Форматувати запит | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Відкрити підтвердження | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Поділити праворуч | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Наступна / попередня вкладка | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Показати всі сполучення | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Документація

Технічна документація англійською мовою.

| Документ | Зміст |
|---|---|
| [`docs/README.md`](../docs/README.md) | технічні нотатки щодо кожної функції |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | локальний міст, команди CLI та MCP-сервер |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | як команди класифікуються та підтверджуються |
| [`drivers.md`](../docs/features/drivers.md) | драйвери 24 СУБД і додавання нових |
| [`CHANGELOG.md`](../CHANGELOG.md) | зміни в кожному випуску |

<a id="build"></a>

## Збірка з вихідного коду

У Linux (Ubuntu/Debian) спершу встановіть потрібні системні бібліотеки:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

У macOS встановіть Xcode Command Line Tools (`xcode-select --install`), у Windows — Visual Studio C++ Build Tools.

Збирайте застосунок і CLI разом, щоб `manta` лежала поруч із `manta-app`. Без неї вкладки агентів показують попередження й не можуть звернутися до бази.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Про значки, SQLCipher і крейти з `vendor/` читайте в [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Розробка

Ми раді повідомленням про помилки, покращенням документації та pull request. Прочитайте [`CONTRIBUTING.md`](../CONTRIBUTING.md) і створіть issue, перш ніж починати велику зміну.

Це переклад [англійського README](../README.md). У разі розбіжностей правильною є англійська версія. Виправлення перекладу можна надіслати через pull request.

<a id="security"></a>

## Безпека

Manta розглядає локальний міст (`manta-bridge`) і класифікатор команд як межу безпеки між ШІ-агентами та вашими базами. Як конфіденційно повідомити про вразливість, описано в [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Ліцензія

Manta — вільне програмне забезпечення з відкритим кодом за ліцензією [GNU Affero General Public License v3.0 або новішої версії](../LICENSE) (`AGPL-3.0-or-later`).

Правила щодо назви «Manta» та логотипа окремо описано в [`TRADEMARKS.md`](../TRADEMARKS.md) (розділ 7(e) AGPL). Форки та змінені збірки мають використовувати іншу назву й інший значок.

Відомості про сторонні компоненти є в [англійському README](../README.md#license).
