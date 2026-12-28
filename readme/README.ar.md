<div dir="rtl">

<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>مساحة عمل أصلية لقواعد البيانات، تعمل فيها وكلاء البرمجة على بياناتك، وتنتظر كل عملية كتابة موافقتك.</strong>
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
  <a href="README.uk.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-uk-dark.svg"><img src="../docs/images/readme/lang-uk-light.svg" alt="Українська" height="30"></picture></a>
  <a href="README.tr.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-tr-dark.svg"><img src="../docs/images/readme/lang-tr-light.svg" alt="Türkçe" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-ar-active.svg" alt="العربية" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">العرض</a> · <a href="#features">الميزات</a> · <a href="#install">التثبيت</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">الاختصارات</a> · <a href="#docs">التوثيق</a> · <a href="#build">البناء</a> · <a href="#license">الترخيص</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="فيديو تعريفي بتطبيق Manta: ‏5.4 مليون صف، وذاكرة 35.5 ميغابايت، ووكلاء ذكاء اصطناعي آمنون" width="820" />
  </a>
  <br />
  <sub>
    شاهد العرض على YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

تطبيق Manta عميل سطح مكتب يدعم 24 محرك قواعد بيانات، ومكتوب بلغة Rust باستخدام GPUI. تعمل وكلاء البرمجة في تبويبات بجانب جداولك، وتصل إلى قاعدة البيانات عبر أداة سطر الأوامر `manta` أو الخادم المدمج `manta mcp`. أنت من يقرر ما يمكنها كتابته.

## القراءة تُنفَّذ فورًا، والكتابة تنتظر

| سياسة الاتصال | قراءة الوكيل | كتابة الوكيل |
|---|---|---|
| `read-only` | تُنفَّذ فورًا | محظورة |
| `approval-required` (الافتراضي) | تُنفَّذ فورًا | **تنتظر حتى تقبلها أو ترفضها** |
| `auto-approve` | تُنفَّذ فورًا | تُنفَّذ دون سؤال |

يصنّف Manta كل تعليمة يرسلها الوكيل (SQL أو MongoDB MQL أو أوامر Redis) قبل أن تصل إلى برنامج التشغيل. تُنفَّذ القراءة ضمن حماية للقراءة فقط يفرضها محرك قاعدة البيانات نفسه. التعليمة التي لا يستطيع Manta تصنيفها تُعد كتابة، والتعليمة التي تغيّر الجلسة تُرفض. ولكل اتصال مهلة خاصة لاستعلامات الوكلاء.

<a id="features"></a>

## الميزات

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="تبويب وكيل بجانب جدول payments. يطلب الوكيل إنشاء فهرس في قاعدة بيانات إنتاجية، وتعرض لوحة الموافقة تعليمة SQL ومعاينة وأزرار Reject وEdit وApprove"><br><b>لوحة الموافقة</b>: تنتظر كتابة الوكيل هنا مع سببها ومعاينة اختيارية. اقبلها، أو عدّلها أولًا، أو ارفضها.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="شبكة بيانات تعرض الصفوف الأولى من جدول orders الذي يضم 1,000,000 صف"><br><b>شبكة البيانات</b>: تصفّح الجداول وعدّلها، واطّلع على الصفوف التي تشير إليها المفاتيح الخارجية. تحتفظ ميزة <b>Data Rewind</b> <code>Pro</code> بنسخ مشفّرة من الصفوف التي تغيّرها لمدة 7 أيام لتتمكن من استعادتها.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="محرر SQL فيه استعلام تحليلي طويل وتحته 144 صفًا من النتائج"><br><b>محرر SQL</b>: إكمال تلقائي حسب السياق، وتنسيق يحافظ على التعليقات، و<code>:parameters</code>، ووضع Vim، واستعلامات محفوظة، ومجلدات SQL تدعم Git، وإجراءات ذكاء اصطناعي داخل المحرر.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="استعلام مع خطة تنفيذه على شكل مخطط يبيّن زمن كل خطوة وعدد صفوفها"><br><b>‏EXPLAIN مرئي</b>: اقرأ خطة التنفيذ كمخطط أو شجرة أو نص خام، وقارنها بتنفيذ سابق.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="مخطط ER لثمانية جداول تربط الخطوط بين مفاتيحها الأساسية والخارجية"><br><b>مخططات ER</b>: شاهد كيف ترتبط الجداول، ورتّبها، وصدّر المخطط بصيغة SVG أو PNG أو Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="لوحة الخادم تعرض جلسات PostgreSQL مع زري Cancel وKill"><br><b>لوحة الخادم</b>: تابع الجلسات النشطة ومؤشرات الخادم، وألغِ الاستعلامات أو أنهِ الجلسات.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="لوحة الأوامر مفتوحة فوق مساحة العمل وتعرض الإجراءات ووكلاء البرمجة"><br><b>لوحة الأوامر</b>: ابحث عن الجداول والاستعلامات والوكلاء والإجراءات بالضغط على <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>عشرة وكلاء برمجة مدمجين</b><br>يبدأ كل وكيل بتعليمات تناسب محرك قاعدة بياناتك وإعداد MCP مؤقت، دون المساس بمستودع Git. يعرض Manta الحالة المباشرة (<code>working</code> و<code>needs you</code> و<code>done</code> و<code>idle</code>)، ويستأنف الجلسات بعد إعادة التشغيل، ويفصل بين عدة حسابات للمزوّدين مع عرض الاستهلاك.</td>
<td width="50%" valign="top"><b>اتصالات مشفّرة</b><br>أنفاق SSH مع التحقق من مفاتيح المضيف وخوادم وسيطة، ووكلاء SOCKS5، و‏TLS وشهادات العميل، وأنفاق Cloud SQL وCloudflare، و‏AWS IAM لخدمة RDS، وتسجيل الدخول عبر المتصفح لمستودعات البيانات السحابية. تبقى الأسرار في سلسلة مفاتيح نظام التشغيل. استورد الاتصالات من TablePlus وDBeaver وDataGrip وSequel Ace وNavicat وBeekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>أدوات المخطط</b><br>غيّر بنية الجداول وعاين تعليمات DDL قبل تنفيذها. قارن المخططات أو الصفوف بين قواعد البيانات وزامنها. <code>Pro</code></td>
<td width="50%" valign="top"><b>نقل البيانات</b><br>انسخ الجداول بين محركات مختلفة، واستورد الملفات وصدّرها، وأنشئ نسخًا احتياطية واستعدها. افتح ملفات CSV وTSV وJSON وXLSX دون أي اتصال.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>رسوم بيانية وخرائط وتحليلات</b><br>اعرض نتائج الاستعلام في رسوم بيانية أو على خريطة، واحصل على تحليلات من سجل استعلاماتك المحلي. <code>Pro</code></td>
<td width="50%" valign="top"><b>سريع وخفيف، أصلي بلغة Rust و‏GPUI</b><br>يُرسم بمعالج الرسوميات، ويفتح فورًا، ويستهلك نحو 35.5 ميغابايت من الذاكرة (قيست على Linux مع Vulkan). فيه 14 سمة مدمجة، واستيراد سمات VS Code، وألواح مقسّمة، واختصارات قابلة للتخصيص، وروابط <code>manta://</code>.</td>
</tr>
</table>

تتطلب الميزات التي تحمل علامة `Pro` ترخيص [Manta Pro](https://mantadb.dev/pricing). القائمة الكاملة: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. وكل ما عدا ذلك مجاني.

يتوفر التطبيق بـ 14 لغة ويبدأ بلغة نظامك. لتغييرها، افتح **الإعدادات ← المظهر**.

### محركات قواعد البيانات المدعومة

| الفئة | المحركات |
|---|---|
| علائقية | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| تحليلية | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| مستندات ومفتاح-قيمة | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### وكلاء البرمجة المدعومون

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · ملفات تعريف CLI مخصصة

<a id="install"></a>

## التثبيت

| النظام | المتطلبات |
|---|---|
| Linux | ‏`x86_64` أو `aarch64`، و‏glibc 2.35 أو أحدث (Ubuntu 22.04 أو Debian 12 أو Fedora 36 أو RHEL 10 أو أحدث)، وجلسة سطح مكتب، وبرنامج تشغيل Vulkan يعمل |
| macOS | ‏macOS 13.0 أو أحدث، على Apple Silicon ‏(`arm64`) أو Intel ‏(`x86_64`) |
| Windows | ‏Windows 10 1803 أو أحدث بمعمارية x64 |

### ‏Linux و‏macOS

<div dir="ltr">

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

</div>

يضع المثبّت `manta-app` وأداة `manta` في `~/.local/bin` (أضف المجلد إلى `PATH` إذا طُلب منك ذلك). على Linux يُثبَّت التطبيق في `~/.local/share/manta` مع مشغّل لسطح المكتب، وعلى macOS في `~/Applications/Manta.app`. شغّل السكربت مرة أخرى للتحديث.

### Windows

شغّل في PowerShell:

<div dir="ltr">

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

</div>

يظهر Manta في قائمة ابدأ، ويُضاف `%LOCALAPPDATA%\Programs\Manta` إلى `PATH` الخاص بالمستخدم (افتح طرفية جديدة ليسري التغيير). لإلغاء التثبيت انتقل إلى **Settings → Apps → Installed apps**.

تفضّل المراجعة قبل التشغيل؟ اطّلع على [`packaging/install.sh`](../packaging/install.sh) أو [`packaging/install.ps1`](../packaging/install.ps1). اضبط `MANTA_VERSION=0.2.0` لتثبيت إصدار محدد.

### الحزم

نزّل المثبّتات والنسخ المحمولة من [GitHub Releases](https://github.com/manta-db/manta/releases):

| المنصة | الحزمة | التثبيت |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| ‏Linux (عام) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | افتح `Manta-*-macos-*.dmg` واسحب `Manta.app` إلى `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | شغّل `manta-*-setup.exe`، أو فك ضغط `manta-*-portable.zip` |

تحتوي كل حزمة على `manta-app` و`manta` معًا. ويُرفق بكل إصدار `SHA256SUMS.txt` وملف `manifest.json` موقّع.

> [!NOTE]
> ملفات `.dmg` لنظام macOS غير موثّقة من Apple بعد، لذلك يمنع macOS فتح التطبيق أول مرة: انتقل إلى **System Settings → Privacy & Security → Open Anyway**. أمر التثبيت أعلاه يغني عن هذه الخطوة. ملفات Windows لا تحمل توقيع Authenticode بعد.

<a id="agent-cli--mcp"></a>

## أداة الوكلاء و‏MCP

<div dir="ltr">

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

</div>

يحصل الوكيل الذي يبدأ من مساحة العمل على `MANTA_TOKEN` محدود النطاق وأداة `manta` مرتبطة بذلك الاتصال:

<div dir="ltr">

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

</div>

- يقبل `manta query` تعليمات القراءة فقط، وتُرفض الكتابة والدوال الخطرة قبل وصولها إلى برنامج التشغيل.
- يرسل `manta mutate` طلب كتابة إلى لوحة الموافقة ويعيد معرّفًا، وينتظر الوكيل قرارك باستخدام `manta wait`.
- يشغّل `manta mcp` خادم MCP عبر stdio بمعيار JSON-RPC 2.0 (البروتوكول `2025-03-26` / `2024-11-05`) مع آلية الموافقة نفسها. فعّل MCP لمساحة العمل من **Settings → MCP** لربط عملاء خارجيين بمقاطع إعداد جاهزة للصق.
- تقبل كل الأوامر `--json`. رموز الخروج: `0` نجاح/نُفّذ، `1` خطأ أو حظر، `2` مرفوض، `3` قيد الانتظار، `4` منتهي الصلاحية أو ملغى.

<a id="shortcuts"></a>

## الاختصارات

| الإجراء | Linux / Windows | macOS |
|---|---|---|
| لوحة الأوامر | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| استعلام جديد | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| تنفيذ الاستعلام | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| عرض خطة الاستعلام | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| تنسيق الاستعلام | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| فتح الموافقات | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| تقسيم إلى اليمين | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| التبويب التالي / السابق | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| عرض كل الاختصارات | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## التوثيق

التوثيق التقني باللغة الإنجليزية.

| المستند | المحتوى |
|---|---|
| [`docs/README.md`](../docs/README.md) | ملاحظات تقنية لكل ميزة |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | الجسر المحلي وأوامر CLI وخادم MCP |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | كيف تُصنَّف التعليمات وتتم الموافقة عليها |
| [`drivers.md`](../docs/features/drivers.md) | برامج تشغيل المحركات الـ24 وكيفية إضافة محرك |
| [`CHANGELOG.md`](../CHANGELOG.md) | التغييرات في كل إصدار |

<a id="build"></a>

## البناء من المصدر

على Linux ‏(Ubuntu/Debian)، ثبّت مكتبات النظام المطلوبة أولًا:

<div dir="ltr">

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

</div>

على macOS ثبّت Xcode Command Line Tools ‏(`xcode-select --install`)، وعلى Windows ثبّت Visual Studio C++ Build Tools.

ابنِ تطبيق سطح المكتب وأداة CLI معًا ليكون `manta` بجانب `manta-app`. من دونه تعرض تبويبات الوكلاء تحذيرًا ولا يمكنها الوصول إلى قاعدة البيانات.

<div dir="ltr">

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

</div>

لمعرفة المزيد عن أيقونات سطح المكتب و‏SQLCipher والحزم الموجودة في `vendor/`، راجع [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## التطوير

نرحّب ببلاغات الأخطاء وتحسينات التوثيق وطلبات السحب. اقرأ [`CONTRIBUTING.md`](../CONTRIBUTING.md) وافتح issue قبل البدء بتغيير كبير.

هذه الصفحة ترجمة لملف [README الإنجليزي](../README.md). عند الاختلاف، تُعتمد النسخة الإنجليزية. يمكنك إرسال تصحيحات الترجمة عبر طلب سحب.

<a id="security"></a>

## الأمان

يتعامل Manta مع الجسر المحلي (`manta-bridge`) ومصنّف التعليمات على أنهما الحد الأمني بين وكلاء الذكاء الاصطناعي وقواعد بياناتك. للإبلاغ عن ثغرة أمنية بشكل خاص، راجع [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## الترخيص

‏Manta برنامج حر ومفتوح المصدر، مرخّص بموجب [GNU Affero General Public License v3.0 أو أي إصدار لاحق](../LICENSE) ‏(`AGPL-3.0-or-later`).

يخضع اسم "Manta" وشعاره بشكل منفصل لملف [`TRADEMARKS.md`](../TRADEMARKS.md) (القسم 7(e) من AGPL). يجب أن تستخدم النسخ المتفرعة والمعدّلة اسمًا وأيقونة مختلفين.

إشعارات الأطراف الخارجية موجودة في [README الإنجليزي](../README.md#license).

</div>
