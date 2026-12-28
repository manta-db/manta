<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>O espaço de trabalho nativo para bancos de dados em que agentes de código trabalham com os seus dados e toda escrita espera a sua aprovação.</strong>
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
  <a href="#manta"><img src="../docs/images/readme/lang-pt-BR-active.svg" alt="Português (Brasil)" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">demo</a> · <a href="#features">recursos</a> · <a href="#install">instalação</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">atalhos</a> · <a href="#docs">documentação</a> · <a href="#build">compilação</a> · <a href="#license">licença</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Vídeo de demonstração do Manta: 5,4 milhões de linhas, 35,5 MB de RAM e agentes de IA seguros" width="820" />
  </a>
  <br />
  <sub>
    Veja a demo no YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

O Manta é um cliente desktop para 24 bancos de dados, feito em Rust com GPUI. Os agentes de código rodam em abas ao lado das suas tabelas e acessam o banco pela CLI `manta` ou pelo servidor embutido `manta mcp`. Você decide o que eles podem escrever.

## Leituras rodam, escritas esperam

| Política da conexão | Leituras do agente | Escritas do agente |
|---|---|---|
| `read-only` | rodam na hora | bloqueadas |
| `approval-required` (padrão) | rodam na hora | **esperam você aceitar ou rejeitar** |
| `auto-approve` | rodam na hora | rodam sem perguntar |

O Manta classifica cada instrução do agente (SQL, MongoDB MQL ou comandos Redis) antes que ela chegue ao driver. As leituras rodam sob proteções de somente leitura impostas pelo próprio banco. Uma instrução que o Manta não consegue classificar conta como escrita, e uma que mudaria a sessão é recusada. Cada conexão também tem seu próprio tempo limite para consultas de agentes.

<a id="features"></a>

## Recursos

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Aba de um agente ao lado da tabela payments. O agente pede para criar um índice em um banco de produção, e o painel de aprovação mostra o SQL, uma prévia e os botões Reject, Edit e Approve"><br><b>Painel de aprovação</b>: a escrita de um agente espera aqui com o motivo e uma prévia opcional. Aceite, edite antes ou rejeite.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Grade de dados com as primeiras linhas de uma tabela orders de 1.000.000 de linhas"><br><b>Grade de dados</b>: navegue e edite tabelas, e espie as linhas para onde as chaves estrangeiras apontam. O <b>Data Rewind</b> <code>Pro</code> guarda por 7 dias cópias criptografadas das linhas que você altera, para que você possa restaurá-las.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Editor SQL com uma consulta analítica longa e as 144 linhas de resultado abaixo"><br><b>Editor SQL</b>: autocompletar conforme o contexto, formatador que preserva comentários, <code>:parameters</code>, modo Vim, consultas salvas, pastas SQL integradas ao Git e ações de IA no próprio editor.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Consulta com o plano de execução em diagrama, com o tempo e o número de linhas de cada etapa"><br><b>EXPLAIN visual</b>: veja o plano como diagrama, árvore ou saída original, e compare com uma execução anterior.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="Diagrama ER de oito tabelas com linhas entre as chaves primárias e estrangeiras"><br><b>Diagramas ER</b>: veja como as tabelas se conectam, organize-as e exporte o diagrama em SVG, PNG ou Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Painel do servidor com as sessões do PostgreSQL e os botões Cancel e Kill"><br><b>Painel do servidor</b>: acompanhe as sessões ativas e as métricas do servidor, cancele consultas ou encerre sessões.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Paleta de comandos aberta sobre o espaço de trabalho, com ações e agentes de código"><br><b>Paleta de comandos</b>: encontre tabelas, consultas, agentes e ações com <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Dez agentes de código integrados</b><br>Cada agente começa com instruções para o seu banco e uma configuração MCP temporária, sem tocar no seu repositório Git. O Manta mostra o estado ao vivo (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), retoma sessões depois de reiniciar e mantém várias contas de provedores separadas, com medidores de uso.</td>
<td width="50%" valign="top"><b>Conexões criptografadas</b><br>Túneis SSH com verificação de chave de host e jump hosts, proxies SOCKS5, TLS e certificados de cliente, túneis do Cloud SQL e da Cloudflare, AWS IAM para RDS e login pelo navegador para data warehouses na nuvem. Os segredos ficam no chaveiro do sistema operacional. Importe conexões do TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat e Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Ferramentas de esquema</b><br>Altere a estrutura das tabelas e confira o DDL antes de executar. Compare e sincronize esquemas ou linhas entre bancos. <code>Pro</code></td>
<td width="50%" valign="top"><b>Movimentação de dados</b><br>Copie tabelas entre bancos diferentes, importe e exporte arquivos, faça backup e restaure. Abra arquivos CSV, TSV, JSON e XLSX sem nenhuma conexão.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Gráficos, mapas e análises</b><br>Mostre os resultados em gráficos ou em um mapa, e veja análises do seu histórico local de consultas. <code>Pro</code></td>
<td width="50%" valign="top"><b>Rápido e leve, nativo em Rust + GPUI</b><br>Renderizado pela GPU, com abertura instantânea e cerca de 35,5 MB de RAM medidos no Linux com Vulkan. Traz 14 temas, importação de temas do VS Code, painéis divididos, atalhos personalizáveis e links <code>manta://</code>.</td>
</tr>
</table>

Os recursos marcados com `Pro` exigem uma licença do [Manta Pro](https://mantadb.dev/pricing). Lista completa: Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Todo o resto é gratuito.

O aplicativo tem 14 idiomas e abre no idioma do sistema. Para mudar, abra **Configurações → Aparência**.

### Bancos de dados compatíveis

| Grupo | Bancos de dados |
|---|---|
| Relacionais | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Analíticos | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Documentos e chave-valor | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Agentes de código compatíveis

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · perfis de CLI personalizados

<a id="install"></a>

## Instalação

| Sistema | Requisitos |
|---|---|
| Linux | `x86_64` ou `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 ou mais recente), uma sessão de desktop e um driver Vulkan funcionando |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) ou Intel (`x86_64`) |
| Windows | Windows 10 1803 x64 ou mais recente |

### Linux e macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

O instalador coloca o `manta-app` e a CLI `manta` em `~/.local/bin` (adicione ao seu `PATH` se for solicitado). No Linux, o aplicativo fica em `~/.local/share/manta`, com um atalho no menu do desktop; no macOS, em `~/Applications/Manta.app`. Rode o script de novo para atualizar.

### Windows

Rode no PowerShell:

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

O Manta aparece no menu Iniciar, e `%LOCALAPPDATA%\Programs\Manta` é adicionado ao `PATH` do seu usuário (abra um novo terminal para valer). Desinstale em **Settings → Apps → Installed apps**.

Prefere conferir antes de rodar? Veja [`packaging/install.sh`](../packaging/install.sh) ou [`packaging/install.ps1`](../packaging/install.ps1). Defina `MANTA_VERSION=0.2.0` para instalar uma versão específica.

### Pacotes

Baixe instaladores e versões portáteis em [GitHub Releases](https://github.com/manta-db/manta/releases):

| Plataforma | Pacote | Instalação |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (universal) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | abra `Manta-*-macos-*.dmg` e arraste `Manta.app` para `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | execute `manta-*-setup.exe` ou descompacte `manta-*-portable.zip` |

Todos os pacotes trazem `manta-app` e `manta` juntos. Cada versão inclui `SHA256SUMS.txt` e um `manifest.json` assinado.

> [!NOTE]
> Os `.dmg` para macOS ainda não são notarizados, então o macOS bloqueia a primeira abertura: vá em **System Settings → Privacy & Security → Open Anyway**. O comando de instalação acima dispensa esse passo. Os binários do Windows ainda não têm assinatura Authenticode.

<a id="agent-cli--mcp"></a>

## CLI para agentes e MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Agentes abertos em um espaço de trabalho recebem um `MANTA_TOKEN` de escopo limitado e uma CLI `manta` ligada àquela conexão:

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` aceita apenas instruções de leitura; escritas e funções perigosas são rejeitadas antes de chegar ao driver.
- `manta mutate` envia um pedido de escrita ao painel de aprovação e devolve um identificador; o agente espera a sua decisão com `manta wait`.
- `manta mcp` roda um servidor MCP JSON-RPC 2.0 via stdio (protocolo `2025-03-26` / `2024-11-05`) com o mesmo controle de aprovação. Ative o MCP do espaço de trabalho em **Settings → MCP** para conectar clientes externos com trechos de configuração prontos para colar.
- Todos os comandos aceitam `--json`. Códigos de saída: `0` ok/executado, `1` erro ou bloqueado, `2` rejeitado, `3` pendente, `4` expirado ou cancelado.

<a id="shortcuts"></a>

## Atalhos

| Ação | Linux / Windows | macOS |
|---|---|---|
| Paleta de comandos | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Nova consulta | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Executar consulta | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Ver o plano da consulta | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Formatar consulta | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Abrir aprovações | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Dividir à direita | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Próxima aba / aba anterior | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Ver todos os atalhos | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Documentação

A documentação técnica está em inglês.

| Documento | Conteúdo |
|---|---|
| [`docs/README.md`](../docs/README.md) | notas técnicas de cada recurso |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | a ponte local, os comandos da CLI e o servidor MCP |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | como as instruções são classificadas e aprovadas |
| [`drivers.md`](../docs/features/drivers.md) | os drivers dos 24 bancos e como adicionar outro |
| [`CHANGELOG.md`](../CHANGELOG.md) | mudanças de cada versão |

<a id="build"></a>

## Compilar do código-fonte

No Linux (Ubuntu/Debian), instale antes as bibliotecas de sistema necessárias:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

No macOS, instale o Xcode Command Line Tools (`xcode-select --install`). No Windows, instale o Visual Studio C++ Build Tools.

Compile o aplicativo desktop e a CLI juntos para que `manta` fique ao lado de `manta-app`. Sem ela, as abas de agentes mostram um aviso e não conseguem acessar o banco.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Sobre ícones de desktop, SQLCipher e os crates em `vendor/`, veja [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Desenvolvimento

Relatos de bugs, melhorias na documentação e pull requests são bem-vindos. Leia [`CONTRIBUTING.md`](../CONTRIBUTING.md) e abra uma issue antes de começar uma mudança grande.

Esta página é uma tradução do [README em inglês](../README.md). Se houver diferenças, vale a versão em inglês. Correções são bem-vindas por pull request.

<a id="security"></a>

## Segurança

O Manta trata a ponte local (`manta-bridge`) e o classificador de instruções como a fronteira de segurança entre os agentes de IA e os seus bancos. Para relatar uma vulnerabilidade em particular, veja [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Licença

O Manta é software livre e de código aberto, sob a [GNU Affero General Public License v3.0 ou posterior](../LICENSE) (`AGPL-3.0-or-later`).

O nome "Manta" e o logotipo são tratados à parte em [`TRADEMARKS.md`](../TRADEMARKS.md) (seção 7(e) da AGPL). Forks e versões modificadas devem usar outro nome e outro ícone.

Os avisos de terceiros estão no [README em inglês](../README.md#license).
