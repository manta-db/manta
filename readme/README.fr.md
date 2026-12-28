<p align="center">
  <a href="https://mantadb.dev">
    <img src="../crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
  </a>
</p>

<h1 align="center">manta</h1>

<p align="center">
  <strong>L’espace de travail natif pour bases de données où les agents de code travaillent sur vos données, et où chaque écriture attend votre accord.</strong>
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
  <a href="#manta"><img src="../docs/images/readme/lang-fr-active.svg" alt="Français" height="30"></a>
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
  <a href="https://youtu.be/uKCyaUEapDQ">démo</a> · <a href="#features">fonctionnalités</a> · <a href="#install">installation</a> · <a href="#agent-cli--mcp">cli &amp; mcp</a> · <a href="#shortcuts">raccourcis</a> · <a href="#docs">documentation</a> · <a href="#build">compilation</a> · <a href="#license">licence</a>
</p>

<p align="center">
  <a href="https://youtu.be/uKCyaUEapDQ">
    <img src="https://img.youtube.com/vi/uKCyaUEapDQ/maxresdefault.jpg" alt="Vidéo de démonstration de Manta : 5,4 millions de lignes, 35,5 Mo de RAM, des agents IA sûrs" width="820" />
  </a>
  <br />
  <sub>
    Voir la démo sur YouTube: <a href="https://youtu.be/uKCyaUEapDQ">English (38s)</a> · <a href="https://youtu.be/Ch4ezbQFWNo">Tiếng Việt (38s)</a> · <a href="https://youtube.com/shorts/FH8NaqZt39U">Shorts EN</a> · <a href="https://youtube.com/shorts/MYWlu8-_YF4">Shorts VI</a>
  </sub>
</p>

Manta est un client de bureau pour 24 moteurs de bases de données, écrit en Rust avec GPUI. Les agents de code s’exécutent dans des onglets à côté de vos tables et accèdent à la base par la CLI `manta` ou le serveur intégré `manta mcp`. Vous décidez de ce qu’ils peuvent écrire.

## Les lectures s’exécutent, les écritures attendent

| Politique de la connexion | Lectures de l’agent | Écritures de l’agent |
|---|---|---|
| `read-only` | exécutées aussitôt | bloquées |
| `approval-required` (par défaut) | exécutées aussitôt | **attendent que vous les acceptiez ou les refusiez** |
| `auto-approve` | exécutées aussitôt | exécutées sans demander |

Manta classe chaque instruction d’un agent (SQL, MongoDB MQL ou commandes Redis) avant qu’elle n’atteigne le pilote. Les lectures s’exécutent sous une protection en lecture seule imposée par le moteur. Une instruction que Manta ne sait pas classer compte comme une écriture, et une instruction qui modifierait la session est refusée. Chaque connexion a aussi son propre délai maximal pour les requêtes des agents.

<a id="features"></a>

## Fonctionnalités

<table>
<tr>
<td colspan="2" valign="top"><img src="../docs/images/agent-approval.webp" width="100%" alt="Onglet d’un agent à côté de la table payments. L’agent demande à créer un index sur une base de production, et le panneau d’approbation affiche le SQL, un aperçu et les boutons Reject, Edit et Approve"><br><b>Panneau d’approbation</b>: l’écriture d’un agent attend ici, avec son motif et un aperçu facultatif. Acceptez-la, modifiez-la d’abord ou refusez-la.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/data-grid.webp" width="100%" alt="Grille de données affichant les premières lignes d’une table orders de 1 000 000 de lignes"><br><b>Grille de données</b>: parcourez et modifiez les tables, et consultez les lignes visées par les clés étrangères. <b>Data Rewind</b> <code>Pro</code> conserve pendant 7 jours des copies chiffrées des lignes modifiées, pour que vous puissiez les restaurer.</td>
<td width="50%" valign="top"><img src="../docs/images/sql-editor.webp" width="100%" alt="Éditeur SQL avec une longue requête analytique et ses 144 lignes de résultat en dessous"><br><b>Éditeur SQL</b>: complétion selon le contexte, mise en forme qui garde les commentaires, <code>:parameters</code>, mode Vim, requêtes enregistrées, dossiers SQL reliés à Git et actions IA dans l’éditeur.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/explain.webp" width="100%" alt="Requête et son plan d’exécution sous forme de diagramme, avec le temps et le nombre de lignes de chaque étape"><br><b>EXPLAIN visuel</b>: lisez le plan sous forme de diagramme, d’arbre ou de sortie brute, et comparez-le à une exécution précédente.</td>
<td width="50%" valign="top"><img src="../docs/images/er-diagram.webp" width="100%" alt="Diagramme ER de huit tables, avec des lignes entre clés primaires et clés étrangères"><br><b>Diagrammes ER</b>: voyez comment les tables sont liées, organisez-les et exportez le diagramme en SVG, PNG ou Mermaid.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="../docs/images/server-dashboard.webp" width="100%" alt="Tableau de bord du serveur listant les sessions PostgreSQL, avec les boutons Cancel et Kill"><br><b>Tableau de bord du serveur</b>: suivez les sessions en cours et les mesures du serveur, annulez une requête ou fermez une session.</td>
<td width="50%" valign="top"><img src="../docs/images/command-palette.webp" width="100%" alt="Palette de commandes ouverte sur l’espace de travail, avec des actions et des agents de code"><br><b>Palette de commandes</b>: trouvez tables, requêtes, agents et actions avec <kbd>Ctrl</kbd>+<kbd>K</kbd>.</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Dix agents de code intégrés</b><br>Chaque agent démarre avec des instructions pour votre moteur et une configuration MCP temporaire, sans toucher à votre dépôt Git. Manta affiche son état en direct (<code>working</code>, <code>needs you</code>, <code>done</code>, <code>idle</code>), reprend les sessions après un redémarrage et sépare plusieurs comptes de fournisseurs, avec leur consommation.</td>
<td width="50%" valign="top"><b>Connexions chiffrées</b><br>Tunnels SSH avec vérification des clés d’hôte et hôtes de rebond, proxys SOCKS5, TLS et certificats clients, tunnels Cloud SQL et Cloudflare, AWS IAM pour RDS, et connexion par navigateur pour les entrepôts de données cloud. Les secrets restent dans le trousseau du système. Importez vos connexions depuis TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat et Beekeeper Studio.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Outils de schéma</b><br>Modifiez la structure des tables et vérifiez le DDL avant son exécution. Comparez et synchronisez des schémas ou des lignes entre bases. <code>Pro</code></td>
<td width="50%" valign="top"><b>Déplacement des données</b><br>Copiez des tables d’un moteur à l’autre, importez et exportez des fichiers, sauvegardez et restaurez des bases. Ouvrez des fichiers CSV, TSV, JSON et XLSX sans connexion.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Graphiques, cartes et analyses</b><br>Affichez les résultats en graphiques ou sur une carte, et tirez des analyses de votre historique local de requêtes. <code>Pro</code></td>
<td width="50%" valign="top"><b>Rapide et léger, natif en Rust + GPUI</b><br>Rendu par le GPU, démarrage instantané et environ 35,5 Mo de RAM mesurés sous Linux avec Vulkan. 14 thèmes intégrés, import de thèmes VS Code, panneaux divisés, raccourcis personnalisables et liens <code>manta://</code>.</td>
</tr>
</table>

Les fonctionnalités marquées `Pro` nécessitent une licence [Manta Pro](https://mantadb.dev/pricing). Liste complète : Data Rewind, Compare & Sync, Query Insights, Encrypted export, Linked Connection Folders. Tout le reste est gratuit.

L’application existe en 14 langues et s’ouvre dans celle du système. Pour en changer, ouvrez **Paramètres → Apparence**.

### Moteurs pris en charge

| Groupe | Moteurs |
|---|---|
| Relationnels | SQLite · PostgreSQL · MySQL · MariaDB · Microsoft SQL Server |
| Analytiques | DuckDB · ClickHouse · Amazon Redshift · Apache Doris · StarRocks · QuestDB · Trino · Presto · Apache Druid · Apache Pinot · Snowflake · Google BigQuery · Databricks SQL · Amazon Athena |
| Documents et clé-valeur | MongoDB · Redis · Valkey · KeyDB · Dragonfly |

### Agents de code pris en charge

Claude Code · Codex · Gemini CLI · OpenCode · Antigravity · Cursor Agent · Aider · Goose · Devin · Pi · profils CLI personnalisés

<a id="install"></a>

## Installation

| Système | Configuration requise |
|---|---|
| Linux | `x86_64` ou `aarch64`, glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 ou plus récent), une session de bureau et un pilote Vulkan fonctionnel |
| macOS | macOS 13.0+, Apple Silicon (`arm64`) ou Intel (`x86_64`) |
| Windows | Windows 10 1803 x64 ou plus récent |

### Linux et macOS

```sh
curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
```

L’installateur place `manta-app` et la CLI `manta` dans `~/.local/bin` (ajoutez ce dossier à votre `PATH` si on vous le demande). Sous Linux, l’application s’installe dans `~/.local/share/manta` avec un lanceur de bureau ; sous macOS, dans `~/Applications/Manta.app`. Relancez le script pour mettre à jour.

### Windows

Exécutez dans PowerShell :

```powershell
irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex
```

Manta apparaît dans le menu Démarrer et `%LOCALAPPDATA%\Programs\Manta` est ajouté au `PATH` de votre utilisateur (ouvrez un nouveau terminal pour en profiter). Désinstallez-le depuis **Settings → Apps → Installed apps**.

Vous préférez vérifier avant d’exécuter ? Consultez [`packaging/install.sh`](../packaging/install.sh) ou [`packaging/install.ps1`](../packaging/install.ps1). Définissez `MANTA_VERSION=0.2.0` pour installer une version précise.

### Paquets

Téléchargez les installateurs et les versions portables depuis [GitHub Releases](https://github.com/manta-db/manta/releases) :

| Plateforme | Paquet | Installation |
|---|---|---|
| Debian / Ubuntu | `.deb` | `sudo apt install ./manta-*-linux-amd64.deb` (ARM: `arm64`) |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo dnf install ./manta-*-linux-x86_64.rpm` (ARM: `aarch64`) |
| Arch Linux / Manjaro | `.pkg.tar.zst` | `sudo pacman -U manta-*-linux-x86_64.pkg.tar.zst` (ARM: `aarch64`) |
| Linux (universel) | `.AppImage` · `.tar.gz` | `chmod +x manta-*-linux-x86_64.AppImage && ./manta-*-linux-x86_64.AppImage` (ARM: `aarch64`) |
| macOS (Apple Silicon / Intel) | `.dmg` | ouvrez `Manta-*-macos-*.dmg` et glissez `Manta.app` dans `Applications` |
| Windows (x86_64) | `setup.exe` · `portable.zip` | lancez `manta-*-setup.exe` ou décompressez `manta-*-portable.zip` |

Chaque paquet contient `manta-app` et `manta`. Chaque version est accompagnée de `SHA256SUMS.txt` et d’un `manifest.json` signé.

> [!NOTE]
> Les `.dmg` pour macOS ne sont pas encore notarisés, donc macOS bloque la première ouverture : allez dans **System Settings → Privacy & Security → Open Anyway**. La commande d’installation ci-dessus évite cette étape. Les binaires Windows n’ont pas encore de signature Authenticode.

<a id="agent-cli--mcp"></a>

## CLI pour agents et MCP

```text
agent / mcp client ──▶ manta cli / manta mcp ──▶ local IPC (socket / named pipe)
                                                       │
                                                       ▼
                     driver ◀── approval drawer ◀── classifier & policy (manta-bridge)
```

Les agents lancés depuis un espace de travail reçoivent un `MANTA_TOKEN` à portée limitée et une CLI `manta` liée à cette connexion :

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

- `manta query` n’accepte que les lectures ; les écritures et les fonctions dangereuses sont refusées avant d’atteindre le pilote.
- `manta mutate` envoie une demande d’écriture au panneau d’approbation et renvoie un identifiant ; l’agent attend votre décision avec `manta wait`.
- `manta mcp` lance un serveur MCP JSON-RPC 2.0 sur stdio (protocole `2025-03-26` / `2024-11-05`) avec le même contrôle d’approbation. Activez le MCP de l’espace de travail dans **Settings → MCP** pour connecter des clients externes avec des extraits de configuration prêts à coller.
- Toutes les commandes acceptent `--json`. Codes de sortie : `0` succès/exécuté, `1` erreur ou bloqué, `2` refusé, `3` en attente, `4` expiré ou annulé.

<a id="shortcuts"></a>

## Raccourcis

| Action | Linux / Windows | macOS |
|---|---|---|
| Palette de commandes | <kbd>Ctrl</kbd>+<kbd>K</kbd> | <kbd>Ctrl</kbd>+<kbd>K</kbd> |
| Nouvelle requête | <kbd>Ctrl</kbd>+<kbd>N</kbd> | <kbd>Ctrl</kbd>+<kbd>N</kbd> |
| Exécuter la requête | <kbd>Ctrl</kbd>+<kbd>Enter</kbd> | <kbd>Cmd</kbd>+<kbd>Enter</kbd> |
| Afficher le plan de la requête | <kbd>Ctrl</kbd>+<kbd>E</kbd> | <kbd>Cmd</kbd>+<kbd>E</kbd> |
| Mettre en forme la requête | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> | <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> |
| Ouvrir les approbations | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> |
| Diviser à droite | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | <kbd>Cmd</kbd>+<kbd>D</kbd> |
| Onglet suivant / précédent | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | <kbd>Ctrl</kbd>+<kbd>Tab</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> |
| Afficher tous les raccourcis | <kbd>Ctrl</kbd>+<kbd>/</kbd> | <kbd>Cmd</kbd>+<kbd>/</kbd> |

<a id="docs"></a>

## Documentation

La documentation technique est en anglais.

| Document | Contenu |
|---|---|
| [`docs/README.md`](../docs/README.md) | notes techniques pour chaque fonctionnalité |
| [`agent-bridge-cli-mcp.md`](../docs/features/agent-bridge-cli-mcp.md) | le pont local, les commandes de la CLI et le serveur MCP |
| [`approval-and-classifier.md`](../docs/features/approval-and-classifier.md) | comment les instructions sont classées et approuvées |
| [`drivers.md`](../docs/features/drivers.md) | les pilotes des 24 moteurs et comment en ajouter un |
| [`CHANGELOG.md`](../CHANGELOG.md) | les changements de chaque version |

<a id="build"></a>

## Compiler depuis les sources

Sous Linux (Ubuntu/Debian), installez d’abord les bibliothèques système nécessaires :

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

Sous macOS, installez Xcode Command Line Tools (`xcode-select --install`). Sous Windows, installez Visual Studio C++ Build Tools.

Compilez l’application et la CLI ensemble pour que `manta` se trouve à côté de `manta-app`. Sans elle, les onglets d’agents affichent un avertissement et ne peuvent pas accéder à la base.

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

Pour les icônes de bureau, SQLCipher et les crates du dossier `vendor/`, voir [build and packaging](../docs/features/build-and-packaging.md).

<a id="development"></a>

## Développement

Les rapports de bugs, les améliorations de la documentation et les pull requests sont les bienvenus. Lisez [`CONTRIBUTING.md`](../CONTRIBUTING.md) et ouvrez une issue avant de commencer un changement important.

Cette page est une traduction du [README en anglais](../README.md). En cas de différence, la version anglaise fait foi. Vous pouvez proposer des corrections par pull request.

<a id="security"></a>

## Sécurité

Manta traite le pont local (`manta-bridge`) et le classificateur d’instructions comme la frontière de sécurité entre les agents IA et vos bases. Pour signaler une faille en privé, consultez [`SECURITY.md`](../SECURITY.md).

<a id="license"></a>

## Licence

Manta est un logiciel libre et open source, sous [GNU Affero General Public License v3.0 ou ultérieure](../LICENSE) (`AGPL-3.0-or-later`).

Le nom « Manta » et son logo relèvent séparément de [`TRADEMARKS.md`](../TRADEMARKS.md) (section 7(e) de l’AGPL). Les forks et les versions modifiées doivent utiliser un autre nom et une autre icône.

Les mentions relatives aux tiers figurent dans le [README en anglais](../README.md#license).
