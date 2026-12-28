<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>El espacio de trabajo nativo para bases de datos donde los agentes de código trabajan con tus datos y cada escritura espera tu aprobación.</strong>
</p>

<!-- languages:start · scripts/lang-bar.py -->
<p align="center">
  <a href="../README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-en-dark.svg"><img src="../docs/images/readme/lang-en-light.svg" alt="English" height="30"></picture></a>
  <a href="README.vi.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-vi-dark.svg"><img src="../docs/images/readme/lang-vi-light.svg" alt="Tiếng Việt" height="30"></picture></a>
  <a href="README.zh-CN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-CN-dark.svg"><img src="../docs/images/readme/lang-zh-CN-light.svg" alt="简体中文" height="30"></picture></a>
  <a href="README.zh-TW.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-zh-TW-dark.svg"><img src="../docs/images/readme/lang-zh-TW-light.svg" alt="繁體中文" height="30"></picture></a>
  <a href="README.ja.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ja-dark.svg"><img src="../docs/images/readme/lang-ja-light.svg" alt="日本語" height="30"></picture></a>
  <a href="README.ko.md"><picture><source media="(prefers-color-scheme: dark)" srcset="../docs/images/readme/lang-ko-dark.svg"><img src="../docs/images/readme/lang-ko-light.svg" alt="한국어" height="30"></picture></a>
  <a href="#manta"><img src="../docs/images/readme/lang-es-active.svg" alt="Español" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">demo</a> · <a href="#features">funciones</a> · <a href="#install">instalación</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">atajos</a> · <a href="#docs">documentación</a> · <a href="#build">compilación</a> · <a href="#license">licencia</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Vídeo de demostración de Manta: 5,4 millones de filas, 35,5 MB de RAM y agentes de IA seguros" width="820" />
  </a>
  <br />
  <sub>
    Ver la demo en YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta es un cliente de escritorio para 24 motores de bases de datos, hecho en Rust con GPUI. Los agentes de código se ejecutan en pestañas junto a tus tablas y acceden a la base de datos mediante la CLI `manta` o el servidor integrado `manta mcp`. Tú decides qué pueden escribir.

## Las lecturas se ejecutan, las escrituras esperan

| Política de la conexión | Lecturas del agente | Escrituras del agente |
|---|---|---|
| `read-only` | se ejecutan al momento | bloqueadas |
| `approval-required` (predeterminada) | se ejecutan al momento | **esperan a que las aceptes o las rechaces** |
| `auto-approve` | se ejecutan al momento | se ejecutan sin preguntar |

Manta clasifica cada sentencia del agente (SQL, MongoDB MQL o comandos de Redis) antes de que llegue al driver. Las lecturas se ejecutan con protecciones de solo lectura que impone el propio motor. Una sentencia que Manta no puede clasificar cuenta como escritura, y una que cambiaría la sesión se rechaza. Cada conexión tiene además su propio límite de tiempo para las consultas de los agentes.

<a id="features"></a>

## Funciones

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Pestaña de un agente junto a la tabla payments. El agente pide crear un índice en una base de datos de producción y el panel de aprobación muestra el SQL, una vista previa y los botones Reject, Edit y Approve"><br><b>Panel de aprobación</b>: la escritura de un agente espera aquí con su motivo y una vista previa opcional. Acéptala, edítala antes o recházala.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Cuadrícula de datos con las primeras filas de una tabla orders de 1.000.000 de filas"><br><b>Cuadrícula de datos</b>: explora y edita tablas, y consulta las filas a las que apuntan las claves foráneas. <b>Data Rewind</b> <code>Pro</code> guarda durante 7 días copias cifradas de las filas que cambias para que puedas restaurarlas.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Editor SQL con una consulta analítica larga y sus 144 filas de resultado debajo"><br><b>Editor SQL</b>: autocompletado según el contexto, formateador que conserva los comentarios, <code>:parameters</code>, modo Vim, consultas guardadas, carpetas SQL con integración de Git y acciones de IA en línea.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Consulta con su plan de ejecución en forma de diagrama, con el tiempo y las filas de cada paso"><br><b>EXPLAIN visual</b>: consulta el plan como diagrama, árbol o salida original, y compáralo con una ejecución anterior.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="Diagrama ER de ocho tablas con líneas entre sus claves primarias y foráneas"><br><b>Diagramas ER</b>: mira cómo se relacionan las tablas, ordénalas y exporta el diagrama a SVG, PNG o Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Panel del servidor con las sesiones de PostgreSQL y los botones Cancel y Kill"><br><b>Panel del servidor</b>: sigue las sesiones activas y las métricas del servidor, cancela consultas o termina sesiones.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Paleta de comandos abierta sobre el espacio de trabajo, con acciones y agentes de código"><br><b>Paleta de comandos</b>: encuentra tablas, consultas, agentes y acciones con <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Diez agentes de código integrados</b><br>Cada agente arranca con instrucciones para tu motor y una configuración MCP temporal, sin tocar tu repositorio Git. Manta muestra su estado en vivo (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), retoma las sesiones después de reiniciar y mantiene separadas varias cuentas de proveedor con sus medidores de uso.</td>
<td width="50%" valign="top"><b>Conexiones cifradas</b><br>Túneles SSH con verificación de clave de host y hosts de salto, proxies SOCKS5, TLS y certificados de cliente, túneles de Cloud SQL y Cloudflare, AWS IAM para RDS e inicio de sesión en el navegador para almacenes de datos en la nube. Los secretos se guardan en el llavero del sistema operativo. Importa conexiones de TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat y Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Herramientas de esquema</b><br>Cambia la estructura de las tablas y revisa el DDL antes de ejecutarlo. Compara y sincroniza esquemas o filas entre bases de datos. <code>Pro</code></td>
<td width="50%" valign="top"><b>Movimiento de datos</b><br>Copia tablas entre motores, importa y exporta archivos, y haz copias de seguridad y restauraciones. Abre archivos CSV, TSV, JSON y XLSX sin ninguna conexión.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Gráficos, mapas y análisis</b><br>Muestra los resultados en gráficos o en un mapa, y obtén análisis de tu historial local de consultas. <code>Pro</code></td>
<td width="50%" valign="top"><b>Rápido y ligero, nativo con Rust + GPUI</b><br>Dibujado por GPU, con arranque instantáneo y unos 35,5 MB de RAM medidos en Linux con Vulkan. Incluye 14 temas, importación de temas de VS Code, paneles divididos, atajos personalizables y enlaces <code>manta://</code>.</td>
</tr>
</table>

Las funciones marcadas con `Pro` necesitan una licencia de [Manta Pro](https://mantadb.dev/pricing). Lista completa: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Todo lo demás es gratis.

La aplicación está en 14 idiomas y se abre en el de tu sistema. Para cambiarlo, ve a **Configuración → Apariencia**.

### Motores compatibles

| Grupo | Motores |
|---|---|
| Relacionales | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Analíticos | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Documentos y clave-valor | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Agentes de código compatibles

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · perfiles CLI personalizados

<a id="install"></a>

## Instalación

| Sistema | Requisitos |
|---|---|
| Linux | `x86_64` o `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 o posterior), una sesión de escritorio y un driver Vulkan que funcione |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) o Intel (`x86_64`) |
| Windows | Windows 10 1803 x64 o posterior |

### Linux y macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

El instalador coloca `manta-app` y la CLI `manta` en `~/.local/bin` (añádelo a tu `PATH` si te lo pide). En Linux la aplicación se instala en `~/.local/share/manta` con un lanzador de escritorio; en macOS, en `~/Applications/Manta.app`. Ejecuta el script de nuevo para actualizar.

### Windows

Ejecuta en PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta aparece en el menú Inicio y `%LOCALAPPDATA%\Programs\Manta` se añade al `PATH` de tu usuario (abre una terminal nueva para que surta efecto). Desinstálalo desde **Settings → Apps → Installed apps**.

¿Prefieres revisarlo antes de ejecutarlo? Consulta [`packaging/install.sh`](../packaging/install.sh) o [`packaging/install.ps1`](../packaging/install.ps1). Define `MANTA_VERSION=0.2.0` para instalar una versión concreta.

### Paquetes

Descarga los instaladores y las versiones portátiles desde [GitHub Releases](https://github.com/manta-db/manta/releases):

| Plataforma | Paquete | Instalación |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (universal) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | abre `Manta-*-macos-*.dmg` y arrastra `Manta.app` a `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | ejecuta `manta-*-setup.exe` o descomprime `manta-*-portable.zip` |

Todos los paquetes incluyen `manta-app` y `manta`. Cada versión lleva adjuntos `SHA256SUMS.txt` y un `manifest.json` firmado.

> [!NOTE]
> Los `.dmg` de macOS aún no están notarizados, así que macOS bloquea la primera apertura: ve a **System Settings → Privacy & Security → Open Anyway**. Con el comando de instalación de arriba no hace falta este paso. Los binarios de Windows aún no tienen firma Authenticode.

<a id="agent-cli--mcp"></a>

## CLI para agentes y MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Los agentes que se abren desde un espacio de trabajo reciben un `MANTA_TOKEN` de alcance limitado y una CLI `manta` vinculada a esa conexión:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` solo acepta sentencias de lectura; las escrituras y las funciones peligrosas se rechazan antes de llegar al driver.
- `manta mutate` envía una solicitud de escritura al panel de aprobación y devuelve un identificador; el agente espera tu decisión con `manta wait`.
- `manta mcp` ejecuta un servidor MCP JSON-RPC 2.0 por stdio (protocolo `2025-03-26` / `2024-11-05`) con el mismo control de aprobación. Activa el MCP del espacio de trabajo en **Settings → MCP** para conectar clientes externos con fragmentos de configuración listos para pegar.
- Todos los comandos aceptan `--json`. Códigos de salida: `0` correcto/ejecutado, `1` error o bloqueado, `2` rechazado, `3` pendiente, `4` caducado o cancelado.

<a id="shortcuts"></a>

## Atajos

| Acción | Linux / Windows | macOS |
|---|---|---|
| Paleta de comandos | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Nueva consulta | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Ejecutar consulta | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Ver el plan de la consulta | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Formatear consulta | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Abrir aprobaciones | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Dividir a la derecha | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Pestaña siguiente / anterior | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Ver todos los atajos | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Documentación

La documentación técnica está en inglés.

| Documento | Contenido |
|---|---|
| [`docs/README.md`](../docs/README.md) | notas técnicas de cada función |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | el puente local, los comandos de la CLI y el servidor MCP |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | cómo se clasifican y aprueban las sentencias |
| [`drivers.md`](../docs/features/drivers.md) | los drivers de los 24 motores y cómo añadir otro |
| [`CHANGELOG.md`](../CHANGELOG.md) | cambios de cada versión |

<a id="build"></a>

## Compilar desde el código

En Linux (Ubuntu/Debian), instala primero las bibliotecas del sistema necesarias:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

En macOS, instala Xcode Command Line Tools (`xcode-select --install`). En Windows, instala Visual Studio C++ Build Tools.

Compila juntas la aplicación de escritorio y la CLI para que `manta` quede al lado de `manta-app`. Sin ella, las pestañas de los agentes muestran un aviso y no pueden acceder a la base de datos.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Para los iconos de escritorio, SQLCipher y los crates incluidos en `vendor/`, consulta [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Desarrollo

Se agradecen los informes de errores, las mejoras de la documentación y los pull requests. Lee [`CONTRIBUTING.md`](../CONTRIBUTING.md) y abre un issue antes de empezar un cambio grande.

Esta página es una traducción del [README en inglés](../README.md). Si hay diferencias, vale la versión en inglés. Puedes enviar correcciones con un pull request.

<a id="security"></a>

## Seguridad

Manta trata el puente local (`manta-bridge`) y el clasificador de sentencias como la frontera de seguridad entre los agentes de IA y tus bases de datos. Para informar de una vulnerabilidad en privado, consulta [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Licencia

Manta es software libre y de código abierto, con licencia [GNU Affero General Public License v3.0 o posterior](../LICENSE) (`AGPL-3.0-or-later`).

El nombre «Manta» y su logotipo se rigen aparte por [`TRADEMARKS.md`](../TRADEMARKS.md) (sección 7(e) de la AGPL). Los forks y las versiones modificadas deben usar otro nombre y otro icono.

Los avisos de terceros están en el [README en inglés](../README.md#license).
