<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>Kodlama ajanlarının verileriniz üzerinde çalıştığı ve her yazma işleminin sizi beklediği yerel veritabanı çalışma alanı.</strong>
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
  <a href="#manta"><img src="../docs/images/readme/lang-tr-active.svg" alt="Türkçe" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">demo</a> · <a href="#features">özellikler</a> · <a href="#install">kurulum</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">kısayollar</a> · <a href="#docs">belgeler</a> · <a href="#build">derleme</a> · <a href="#license">lisans</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Manta tanıtım videosu: 5,4 milyon satır, 35,5 MB RAM, güvenli yapay zekâ ajanları" width="820" />
  </a>
  <br />
  <sub>
    Demoyu YouTube’da izleyin: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta, 24 veritabanı motorunu destekleyen, Rust ve GPUI ile yazılmış bir masaüstü istemcisidir. Kodlama ajanları tablolarınızın yanındaki sekmelerde çalışır ve veritabanına `manta` CLI’ı ya da yerleşik `manta mcp` sunucusu üzerinden erişir. Neyi yazabileceklerine siz karar verirsiniz.

## Okumalar çalışır, yazmalar bekler

| Bağlantı ilkesi | Ajan okumaları | Ajan yazmaları |
|---|---|---|
| `read-only` | hemen çalışır | engellenir |
| `approval-required` (varsayılan) | hemen çalışır | **siz kabul edene ya da reddedene kadar bekler** |
| `auto-approve` | hemen çalışır | sormadan çalışır |

Manta, ajanın gönderdiği her ifadeyi (SQL, MongoDB MQL veya Redis komutları) sürücüye ulaşmadan önce sınıflandırır. Okumalar, veritabanı motorunun zorunlu kıldığı salt okunur koruma altında çalışır. Manta’nın sınıflandıramadığı ifade yazma sayılır, oturumu değiştirecek ifade ise reddedilir. Her bağlantının ajan sorguları için ayrı bir zaman aşımı vardır.

<a id="features"></a>

## Özellikler

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="payments tablosunun yanındaki ajan sekmesi. Ajan bir üretim veritabanında dizin oluşturmak istiyor; onay paneli SQL’i, önizlemeyi ve Reject, Edit, Approve düğmelerini gösteriyor"><br><b>Onay paneli</b>: ajanın yazma işlemi, gerekçesi ve isteğe bağlı önizlemesiyle burada bekler. Kabul edin, önce düzenleyin ya da reddedin.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="1.000.000 satırlık orders tablosunun ilk satırlarını gösteren veri ızgarası"><br><b>Veri ızgarası</b>: tablolara göz atın, düzenleyin ve yabancı anahtarların gösterdiği satırlara bakın. <b>Data Rewind</b> <code>Pro</code>, değiştirdiğiniz satırların şifreli kopyalarını 7 gün saklar; böylece onları geri yükleyebilirsiniz.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Uzun bir analiz sorgusu ve altında 144 satırlık sonucuyla SQL düzenleyici"><br><b>SQL düzenleyici</b>: bağlama duyarlı tamamlama, yorumları koruyan biçimlendirme, <code>:parameters</code>, Vim modu, kayıtlı sorgular, Git destekli SQL klasörleri ve satır içi yapay zekâ işlemleri.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Bir sorgu ve her adımın süresini ve satır sayısını gösteren yürütme planı şeması"><br><b>Görsel EXPLAIN</b>: planı şema, ağaç veya ham çıktı olarak okuyun ve önceki bir çalıştırmayla karşılaştırın.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="Birincil ve yabancı anahtarları çizgilerle bağlanmış sekiz tablolu ER diyagramı"><br><b>ER diyagramları</b>: tabloların nasıl bağlandığını görün, yerleşimi düzenleyin ve diyagramı SVG, PNG veya Mermaid olarak dışa aktarın.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="PostgreSQL oturumlarını Cancel ve Kill düğmeleriyle listeleyen sunucu panosu"><br><b>Sunucu panosu</b>: canlı oturumları ve sunucu ölçümlerini izleyin, sorguları iptal edin veya oturumları sonlandırın.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Çalışma alanının üzerinde açık, işlemleri ve kodlama ajanlarını listeleyen komut paleti"><br><b>Komut paleti</b>: tabloları, sorguları, ajanları ve işlemleri <kbd>Ctrl</kbd>+<kbd>K</kbd> ile bulun.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>On yerleşik kodlama ajanı</b><br>Her ajan, kullandığınız veritabanı motoruna özel yönergeler ve geçici bir MCP yapılandırmasıyla başlar; Git deponuza dokunmaz. Manta canlı durumu gösterir (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), yeniden başlatmadan sonra oturumları sürdürür ve birden çok sağlayıcı hesabını kullanım göstergeleriyle ayrı tutar.</td>
<td width="50%" valign="top"><b>Şifreli bağlantılar</b><br>Ana makine anahtarı denetimli ve atlama sunuculu SSH tünelleri, SOCKS5 vekilleri, TLS ve istemci sertifikaları, Cloud SQL ve Cloudflare tünelleri, RDS için AWS IAM ve bulut veri ambarları için tarayıcıyla oturum açma. Gizli bilgiler işletim sisteminin anahtarlığında kalır. Bağlantıları TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat ve Beekeeper Studio’dan içe aktarın.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Şema araçları</b><br>Tablo yapısını değiştirin ve DDL’i çalışmadan önce görün. Veritabanları arasında şemaları veya satırları karşılaştırıp eşitleyin. <code>Pro</code></td>
<td width="50%" valign="top"><b>Veri taşıma</b><br>Tabloları farklı motorlar arasında kopyalayın, dosyaları içe ve dışa aktarın, veritabanlarını yedekleyip geri yükleyin. CSV, TSV, JSON ve XLSX dosyalarını bağlantı olmadan açın.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Grafikler, haritalar ve analizler</b><br>Sorgu sonuçlarını grafiklerde veya haritada gösterin ve yerel sorgu geçmişinizden analizler alın. <code>Pro</code></td>
<td width="50%" valign="top"><b>Hızlı ve hafif, yerel Rust + GPUI</b><br>GPU ile çizilir, anında açılır ve yaklaşık 35,5 MB RAM kullanır (Linux Vulkan üzerinde ölçüldü). 14 yerleşik tema, VS Code teması içe aktarma, bölünmüş paneller, özelleştirilebilir kısayollar ve <code>manta://</code> bağlantıları vardır.</td>
</tr>
</table>

`Pro` işaretli özellikler için [Manta Pro](https://mantadb.dev/pricing) lisansı gerekir. Tam liste: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Diğer her şey ücretsizdir.

Uygulama 14 dilde kullanılabilir ve sisteminizin diliyle açılır. Değiştirmek için **Ayarlar → Görünüm** bölümünü açın.

### Desteklenen veritabanı motorları

| Grup | Motorlar |
|---|---|
| İlişkisel | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Analitik | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Belge ve anahtar-değer | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Desteklenen kodlama ajanları

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · özel CLI profilleri

<a id="install"></a>

## Kurulum

| Sistem | Gereksinimler |
|---|---|
| Linux | `x86_64` veya `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 veya üzeri), masaüstü oturumu ve çalışan bir Vulkan sürücüsü |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) veya Intel (`x86_64`) |
| Windows | x64 Windows 10 1803 veya üzeri |

### Linux ve macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

Kurulum betiği `manta-app` ve `manta` CLI’ını `~/.local/bin` içine yerleştirir (istenirse bu klasörü `PATH`’e ekleyin). Uygulama Linux’ta masaüstü başlatıcısıyla `~/.local/share/manta` içine, macOS’te `~/Applications/Manta.app` olarak kurulur. Güncellemek için betiği yeniden çalıştırın.

### Windows

PowerShell’de çalıştırın:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta Başlat menüsünde görünür ve `%LOCALAPPDATA%\Programs\Manta` kullanıcı `PATH`’inize eklenir (etkili olması için yeni bir terminal açın). Kaldırmak için: **Settings → Apps → Installed apps**.

Çalıştırmadan önce incelemek ister misiniz? [`packaging/install.sh`](../packaging/install.sh) veya [`packaging/install.ps1`](../packaging/install.ps1) dosyasına bakın. Belirli bir sürümü kurmak için `MANTA_VERSION=0.2.0` ayarlayın.

### Paketler

Kurulum dosyalarını ve taşınabilir sürümleri [GitHub Releases](https://github.com/manta-db/manta/releases) sayfasından indirin:

| Platform | Paket | Kurulum |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (evrensel) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | `Manta-*-macos-*.dmg` dosyasını açın ve `Manta.app`’i `Applications` klasörüne sürükleyin |
| Windows (x86_64) | `setup.exe` · `portable.zip` | `manta-*-setup.exe` dosyasını çalıştırın veya `manta-*-portable.zip` arşivini açın |

Her pakette `manta-app` ve `manta` birlikte gelir. Her sürüme `SHA256SUMS.txt` ve imzalı bir `manifest.json` eklenir.

> [!NOTE]
> macOS `.dmg` dosyaları henüz noter onaylı değildir, bu yüzden macOS ilk açılışı engeller: **System Settings → Privacy & Security → Open Anyway** yolunu izleyin. Yukarıdaki kurulum komutunda bu adım gerekmez. Windows dosyalarında henüz Authenticode imzası yoktur.

<a id="agent-cli--mcp"></a>

## Ajan CLI’ı ve MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Çalışma alanından başlatılan ajanlar, kapsamı sınırlı bir `MANTA_TOKEN` ve o bağlantıya bağlı bir `manta` CLI’ı alır:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` yalnızca okuma ifadelerini kabul eder; yazmalar ve tehlikeli işlevler sürücüye ulaşmadan reddedilir.
- `manta mutate` onay paneline bir yazma isteği gönderir ve bir onay kimliği döndürür; ajan kararınızı `manta wait` ile bekler.
- `manta mcp`, aynı onay denetimiyle stdio üzerinden bir JSON-RPC 2.0 MCP sunucusu çalıştırır (protokol `2025-03-26` / `2024-11-05`). Harici istemcileri yapıştırmaya hazır yapılandırmalarla bağlamak için **Settings → MCP** altında çalışma alanı MCP’sini açın.
- Tüm komutlar `--json` kabul eder. Çıkış kodları: `0` tamam/çalıştırıldı, `1` hata veya engellendi, `2` reddedildi, `3` bekliyor, `4` süresi doldu veya iptal edildi.

<a id="shortcuts"></a>

## Kısayollar

| İşlem | Linux / Windows | macOS |
|---|---|---|
| Komut paleti | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Yeni sorgu | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Sorguyu çalıştır | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Sorgu planını göster | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Sorguyu biçimlendir | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Onayları aç | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Sağa böl | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Sonraki / önceki sekme | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Tüm kısayolları göster | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Belgeler

Teknik belgeler İngilizcedir.

| Belge | İçerik |
|---|---|
| [`docs/README.md`](../docs/README.md) | her özellik için teknik notlar |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | yerel köprü, CLI komutları ve MCP sunucusu |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | ifadelerin nasıl sınıflandırıldığı ve onaylandığı |
| [`drivers.md`](../docs/features/drivers.md) | 24 motorun sürücüleri ve yeni motor ekleme |
| [`CHANGELOG.md`](../CHANGELOG.md) | her sürümdeki değişiklikler |

<a id="build"></a>

## Kaynaktan derleme

Linux’ta (Ubuntu/Debian) önce gerekli sistem kitaplıklarını kurun:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

macOS’te Xcode Command Line Tools’u (`xcode-select --install`), Windows’ta Visual Studio C++ Build Tools’u kurun.

`manta`, `manta-app` ile aynı yerde olsun diye masaüstü uygulamasını ve CLI’ı birlikte derleyin. `manta` yoksa ajan sekmeleri uyarı gösterir ve veritabanına erişemez.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Masaüstü simgeleri, SQLCipher ve `vendor/` içindeki crate’ler için bkz. [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Geliştirme

Hata bildirimleri, belge iyileştirmeleri ve pull request’ler memnuniyetle karşılanır. [`CONTRIBUTING.md`](../CONTRIBUTING.md) dosyasını okuyun ve büyük bir değişikliğe başlamadan önce issue açın.

Bu sayfa [İngilizce README](../README.md) dosyasının çevirisidir. Fark varsa İngilizce sürüm geçerlidir. Çeviri düzeltmelerini pull request ile gönderebilirsiniz.

<a id="security"></a>

## Güvenlik

Manta, yerel köprüyü (`manta-bridge`) ve ifade sınıflandırıcısını yapay zekâ ajanlarıyla veritabanlarınız arasındaki güvenlik sınırı olarak ele alır. Bir güvenlik açığını özel olarak bildirmek için [`SECURITY.md`](../SECURITY.md) dosyasına bakın.

<a id="license"></a>

## Lisans

Manta, [GNU Affero General Public License v3.0 veya sonrası](../LICENSE) (`AGPL-3.0-or-later`) ile lisanslanmış özgür ve açık kaynaklı bir yazılımdır.

"Manta" adı ve logosu ayrıca [`TRADEMARKS.md`](../TRADEMARKS.md) kapsamındadır (AGPL bölüm 7(e)). Çatallar ve değiştirilmiş sürümler farklı bir ad ve simge kullanmalıdır.

Üçüncü taraf bildirimleri [İngilizce README](../README.md#license) içindedir.
