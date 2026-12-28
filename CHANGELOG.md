# Manta changelog

## [0.3.0] - 2026-12-29

A full workspace for Redis: browse and edit keys of every common type, without overwriting what someone else just changed. And Manta itself now speaks 14 languages.

### New
- **Redis keys open in their own tab.**
  - Browse keys as a tree or a list, search by text or pattern, and filter by type. Keys load page by page, so a large database stays responsive. Expiry times count down as you watch.
  - View and edit strings (as text, JSON or hex), hashes, lists, sets, sorted sets and RedisJSON documents. Add and delete stream entries. Binary keys and values stay exact.
  - Edits are staged, with a preview of the commands. A save writes only what you changed, and it stops with a conflict if someone else changed the same data in the meantime.
  - Create, rename and delete keys, set or remove their expiry, and copy a key as a command.
  - Delete every key that matches a pattern, with progress and a Stop button, or empty a whole database. On production you type the pattern or the database name first.
  - Export the keys that match a pattern to every export format except SQL.
  - Choose what splits key names into folders, such as `/` or `::`, with Key separator in the connection settings.
- **Redis Sentinel.** Choose Sentinel under Topology in the connection settings, and list your Sentinels and the master name. Manta finds the primary, and finds the new one after a failover without a reconnect. Before each change, Manta asks Sentinel for the primary. If another server took over while the old connection was open, the change is not sent, and Manta asks you to refresh and try again. Only saves of edited keys and rows go to the new primary, after their check for conflicts. Redis itself can still lose changes from the last second before a failover, as well as changes that no replica had yet. A restore or a delete by pattern that meets a failover stops and says so.
- **Redis Cluster.** Choose Cluster under Topology in the connection settings, and list one or more nodes. Manta finds the others and sends each command to the node that has the key. Browsing, editing, deleting by pattern, export, backup and restore work across the whole cluster, and the dashboard shows which node a client or slow command belongs to. If slots move while keys are listed, the list starts again by itself. Around a failover, Redis itself can lose changes that the old node had confirmed. A restore or a delete by pattern that meets a failover stops and says so. A change for the whole cluster, such as Flush Database, starts only if every node with keys can be reached. Rows of different slots cannot be saved together, and one client cannot be disconnected from the dashboard. SSH tunnels and proxies do not work with a cluster.
- **Redis in the query editor.** Command, option and key names complete as you type, with a short description of each command, and commands are highlighted. Hashes, scores, stream entries and INFO show as tables.
- **Server dashboard for Redis.** Connected clients, memory and hit rate, the slow log, the memory doctor, background saves, and users with their rights.
- **Backup and restore for Redis** with no extra tools. One file holds every key of a database with its expiry, and it is checked before a restore changes anything.
- **redis-cli in a terminal**, or valkey-cli, signed in and through your SSH tunnel. It is not offered on read-only connections. TLS connections that check certificates need redis-cli 8.12 or later, because older versions do not check the server's name.
- Agents can run more Redis reads, such as XREAD, GEOSEARCH and JSON.GET. Passwords and password hashes in the replies to CONFIG GET and ACL commands are hidden, for agents and in query results.
- **Valkey, KeyDB and Dragonfly.** Each is an engine of its own now, with keys, editing, dashboard, backup and restore, and the CLI. Dragonfly has no memory doctor, AOF rewrite, time of the last save or key encoding, so Manta does not show them there. Valkey also has Sentinel and Cluster, and KeyDB has Sentinel. A Redis connection to one of these servers keeps working as it is. You can paste a `redis://` URL into their forms.
- **Manta in 14 languages.** English, Vietnamese, Chinese (Simplified and Traditional), Japanese, Korean, Spanish, Portuguese (Brazil), French, German, Russian, Ukrainian, Turkish and Arabic. Manta starts in the language of your system. Choose another in Settings → Appearance. SQL, errors from your databases and the `manta` CLI stay in English. Arabic text is translated, but the layout still runs left to right.

### Changed
- An older Manta cannot open its list of connections until you update it, if the list has a Valkey, KeyDB or Dragonfly connection, or a Redis connection with Cluster, Sentinel or its own key separator. It does not change the list.
- An older Manta cannot read your open tabs if one of them is a key tab. It renames `workspace.json` to `workspace.json.bad` and starts without your tabs and query drafts.
- The copied URL of a Redis connection with TLS starts with `rediss://`.
- Redis commands that block or change the session, such as BLPOP, MULTI and SELECT, are now refused in the query editor as well as for agents. Use the database CLI tab for them.

### Fixed
- **Redis: editing a value could lose data.** Saving a large collection that was only partly loaded removed the items that were not shown, and an edit could drop a key's expiry or replace a key that already existed.
- **Redis: after a cancelled command, the next one could get the wrong answer or write to the wrong database.**
- Editing an engine's own settings, such as the MongoDB replica set or the ClickHouse native port, now reconnects right away. Before, the old connection stayed in use.
- Parquet exports work out column types from all rows, for every engine. Before, an export could fail when a later row did not fit the first 256.
- The database CLI tab uses SSH tunnel profiles, credential profiles and environment variables from the connection, for every engine.

## [0.2.0] - 2026-12-25

Twelve analytics engines, and a full workspace for MongoDB. Manta now connects to 21 database engines.

### New
- **Twelve new engines, all for analytics.**
  - Amazon Redshift, Apache Doris, StarRocks and QuestDB.
  - Trino, Presto, Apache Druid and Apache Pinot, over HTTP with no sign-in, a username and password, or a bearer token.
  - Snowflake, Google BigQuery, Databricks SQL and Amazon Athena, each with its own connection form.
  - Agent statements on every new engine are classified before they run, and functions that write or export data count as writes.
- **Cloud sign-in.**
  - Sign in through your browser for Snowflake, BigQuery and Databricks.
  - Snowflake key pairs and access tokens, BigQuery service accounts and Google application default credentials, Databricks access tokens and service principals.
  - AWS profiles, environment variables, access keys and AWS CLI SSO for Athena. IAM sign-in for Redshift, provisioned and Serverless.
  - Tokens and keys live in your OS keyring.
- **MongoDB collections open in their own tab.**
  - Documents as a table, a tree or JSON. Edits are staged, and a commit changes only the fields you touched.
  - Create and drop indexes, sample a collection to see its schema, and build aggregation pipelines stage by stage.
  - Filter, project and sort, and save filters per collection.
  - Import JSON, NDJSON, CSV and XLSX. Export documents as JSON, NDJSON or CSV.
  - Connect with mongodb+srv, several hosts, a replica set, an auth source and a read preference.
  - Queries accept shell-style syntax such as unquoted keys, and chained calls such as .sort() and .limit().
  - Explain with execution stats, a server dashboard, backup and restore with mongodump and mongorestore, and mongosh in a terminal.
- **More for DuckDB and ClickHouse.**
  - Back up and restore a DuckDB file with no extra tools.
  - Create and alter ClickHouse tables, see its server dashboard, and open clickhouse-client in a terminal.

### Changed
- ClickHouse reads are checked by Manta's classifier in the driver, as well as by the server's read-only mode.

## [0.1.0] - 2026-12-14

The first release of Manta: a desktop database client where AI agents work beside your data, and every write they ask for waits for you.

### New
- **Nine database engines.** SQLite, PostgreSQL, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Redis and MongoDB.
  - Redis has a key and TTL browser and its own CLI. MongoDB edits documents as Extended JSON and runs MQL queries.
  - Edit a remote SQLite file over SSH.
- **Connections.**
  - A New connection dialog: pick the engine first, then connect by host or by URL. Paste a connection URL (JDBC, DuckDB, +ssh tunnel URLs too) to fill the form, and test before you save.
  - Passwords live in your OS keyring. Edit or delete a connection and the change applies at once.
  - SSH tunnels with host key checks, SSH agent sign-in, jump hosts and custom tunnel commands. TLS and client certificates.
  - SOCKS5 proxies, Cloud SQL and Cloudflare tunnels, and AWS IAM sign-in for RDS with RDS discovery.
  - Credential profiles, saved SSH tunnel profiles, and environment variables in connection fields.
  - Import connections from DBeaver, DataGrip, TablePlus, Beekeeper Studio, Sequel Ace and Navicat. Manta also finds connections in your project.
  - Export and import connections as a plain or encrypted .manta bundle, and link connection folders.
  - Groups, tags and favorites. Create, rename and delete groups in the sidebar, drag connections and groups to reorder them, and pick a group in the form.
  - A query timeout per connection for agent queries.
- **AI agents beside your data.**
  - Ten agents built in: Claude Code, Codex, Gemini CLI, Antigravity, Cursor Agent, OpenCode, Aider, Goose, Devin and Pi. Manta finds them on macOS, Linux and Windows, or add your own.
  - Each agent gets a token that reaches only the connections you allow, and prompts made for each engine.
  - **Every write an agent asks for waits for your approval.** Reads stay read-only, and risky SQL functions are blocked.
  - Agents show their state in tabs, pane headers and the sidebar: working, needs you, done or idle. Claude Code hooks and Codex notify report it directly.
  - Tables and queries an agent opens land beside that agent, never on top of its terminal.
  - Peek at an agent without leaving your tab.
  - Several accounts per agent, each kept apart, with usage and quota for each. Sign in to Claude Code and Codex from Settings, with no terminal.
  - Inline AI actions on SQL.
  - The manta command line, for agents and for you, and manta mcp to use Manta as an MCP server with ready-to-paste client config.
- **Workspace.**
  - Each tab holds its own layout of panes. Split, zoom and close panes from their header, drag panes between tabs, and resize them by dragging dividers. The focused pane has an outline.
  - Tabs join the content sheet with soft rounded corners. Rename them, reorder them by drag, switch them with the mouse wheel, or settle a tab to put it away and bring it back later.
  - Every pane keeps its toolbar in its header. In narrow panes, extra actions fold into a menu.
  - A sidebar with one tree of connections, databases and objects, one filter across every loaded database, and arrow keys to move through it. Group connections by tag, see status and chips on each row, and choose what it shows.
  - A right panel for approvals, history and usage, and a status bar.
  - Manta remembers your tabs and drafts across restarts. Agent and CLI tabs resume their sessions.
  - A command palette, keyboard chords for tabs and panes, your own shortcuts, and manta:// links. Open a database, data file or .sql file from the command line.
- **Browse and edit data.**
  - A fast data grid: smooth scrolling, pinned columns, resize and auto-fit, reorder and hide columns, a row number column, and sort by several columns with Shift-click.
  - Edit cells, then insert, duplicate or delete rows and commit them all in one transaction. Undo staged edits with Ctrl+Z. Tables without a primary key are edited safely.
  - A cell inspector for JSON, arrays, binary and dates, and quick pickers for booleans, enums, sets and dates.
  - Filter and highlight rows with a visual builder, and save filters per table. Find and replace in the loaded page.
  - Follow foreign keys: open the referenced row in a new tab, peek at it in a popover, and see what refers to a row.
  - Select cells or rows and see quick stats. Copy as TSV, CSV, JSON, Markdown, an IN (…) list, SQL INSERT or SQL UPDATE.
  - **Data Rewind.** Manta keeps an encrypted local copy of rows before each commit for 7 days, shows what changed since, and restores the rows you pick.
- **Write and run SQL.**
  - A query editor with autocomplete that knows where you are, a formatter that keeps comments and parameters, named :parameters and Vim mode.
  - Run the statement at the cursor, or run a whole script in one transaction with one result tab per statement and a summary.
  - Open and save .sql files, link SQL folders with Git status, and keep saved queries per database.
  - A History drawer to search, filter, re-run, pause and clear past queries.
  - Results as charts (bar, line, area, scatter) with PNG export, or on a map for spatial columns. Row limit up to 500,000.
  - Open a database's own CLI in a terminal, through your SSH tunnel.
- **Understand queries.**
  - Explain and Explain Analyze, with a plan diagram, a tree and raw output. Zoom, pan and fit the plan, and see where estimates were wrong.
  - Compare two plans, with a pinned baseline and a 15% noise band.
  - Query Insights groups your past queries by shape and compares periods. It stays on your machine.
- **Schema.**
  - Edit table structure: columns, indexes, keys and checks, with a DDL preview before you commit. Create, rename, truncate and drop tables, with a guard on production.
  - Routines, triggers, sequences, events and macros in the sidebar, with their DDL.
  - ER diagrams with crow's foot lines between columns and a layout you can drag. Export to SVG, PNG or Mermaid.
  - Compare and sync two databases: tables, rows, views, routines and triggers. Sync SQL runs in dependency order, with checks before it writes. Save compare presets.
- **Move data.**
  - Export tables and results to CSV, JSON, SQL INSERT, XLSX, Markdown, HTML, XML and Parquet, with a preview and progress.
  - Import CSV and other text files with type detection, Excel .xlsx files and .sql files. Failed rows go to a file of their own, and column mappings are remembered.
  - Copy a table, several tables or a whole database across databases and engines.
  - Backup and restore for PostgreSQL, MySQL/MariaDB and SQLite.
  - Work with data files without a connection: filter, replace, remove duplicates, see stats, run DuckDB SQL over them, then save or import them.
- **Server dashboard.** Live sessions with cancel and kill, users and roles with a GRANT/REVOKE builder, and maintenance commands (VACUUM, ANALYZE, REINDEX, OPTIMIZE and CHECK TABLE, integrity_check, CHECKPOINT) that show their SQL first.
- **Look and feel.**
  - 14 built-in themes, your own themes, and import from VS Code themes. Pick one dark and one light theme, and edit a theme live.
  - Zoom the whole interface, and set the editor font size. Geist for the interface, with embedded mono fonts.
  - Settings in six pages: Appearance, Agents, Accounts, MCP, Data and Updates.
- **Platforms.** Installers for macOS, Linux (x86_64 and ARM, glibc 2.35+) and Windows. Typing Vietnamese and other non-Latin text works with XIM input methods on Linux.
