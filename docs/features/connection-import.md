# Connection import

This feature imports saved connections from other database clients: TablePlus, DBeaver, DataGrip (and other JetBrains IDEs), Sequel Ace / Sequel Pro, Beekeeper Studio, and Navicat `.ncx` exports. Each importer is a pure, GPUI-free parser that returns a `ScanReport` of `ImportCandidate`s (config + secrets). Candidates are deduplicated against each other and marked when a matching saved connection already exists. The import dialog lets the user pick rows and saves them with `ConnectionStore::save_batch`. Project-folder auto-detection (`project_detect.rs`) produces the same `ScanReport` type and appears in the same dialog; it is documented in `docs/features/connections.md`.

## Key files
- `crates/manta-app/src/connection_import/mod.rs`: `ClientKind`, `ImportCandidate`, `SkippedEntry`, `ScanReport`, shared helpers, `deduplicate_candidates`, `mark_existing`, `scan_client_default_paths`, `import_from_file`.
- `crates/manta-app/src/connection_import/tableplus.rs`: `Connections.plist`, plus the sibling `ConnectionGroups.plist`.
- `crates/manta-app/src/connection_import/dbeaver.rs`: `data-sources.json`, plus the sibling `credentials-config.json` (AES-128-CBC decrypt).
- `crates/manta-app/src/connection_import/datagrip.rs`: JetBrains `options/dataSources.xml` and `.idea/dataSources.xml`.
- `crates/manta-app/src/connection_import/sequel_ace.rs`: `Favorites.plist` (Sequel Ace and legacy Sequel Pro).
- `crates/manta-app/src/connection_import/beekeeper.rs`: Beekeeper `app.db` (SQLite, opened read-only) or a JSON export.
- `crates/manta-app/src/connection_import/navicat.rs`: Navicat `.ncx` XML export. There is no default path.
- `crates/manta-app/src/connection_import/plist.rs`: XML and binary (`bplist00`) plist parser.
- `crates/manta-app/src/connection_import/xml.rs`: minimal bounded XML DOM (`XmlNode`, `parse_xml`, `unescape_entities`).
- `crates/manta-app/src/connection_org.rs`: `ConnectionFingerprint` / `fingerprint`, the dedup identity.
- `crates/manta-app/src/connection_url.rs`: `parse_connection_url`. DBeaver and DataGrip use it for JDBC URLs, and so does project detection.
- `crates/manta-app/src/views/connection_import_dialog.rs`: the GPUI modal (`ImportTab::{Client, Project}`); scans and saves.
- `crates/manta-drivers/src/store.rs`: `ConnectionStore::save_batch`.

## Core types & functions
- `ClientKind::{TablePlus, DBeaver, DataGrip, SequelAce, Beekeeper, Navicat}`. Also `ClientKind::ALL`, `label`, `file_hint` and `default_paths`.
- `ImportCandidate { config, secrets: ResolvedSecrets, source_label, needs_password, already_exists }`. It deliberately does not implement `Debug`.
- `SkippedEntry { name, reason }`. `ScanReport { candidates, skipped, scanned_paths, warnings }`.
- `scan_client_default_paths(client, existing) -> ScanReport`: parses every existing default file, merges them, dedups, and marks existing matches. A per-file error becomes a warning.
- `import_from_file(client, path, existing) -> Result<ScanReport, String>`: parses one file the user browsed to, then dedups and marks.
- Per-importer entry points:
  - `tableplus::{default_paths, parse_file, parse_bytes, parse_groups_bytes}`
  - `dbeaver::{default_paths, parse_file, parse_bytes, parse_bytes_with_credentials}`
  - `datagrip::{default_paths, parse_file, parse_str}`
  - `sequel_ace::{default_paths, parse_file, parse_bytes}`
  - `beekeeper::{default_paths, parse_file, parse_json_bytes}`
  - `navicat::{parse_file, parse_str}`
- Helpers in `mod.rs`:
  - `expand_tilde`.
  - `infer_env_tag`: `prod` gives Prod; `stag`, `test`, `qa` or `uat` give Staging; anything else gives Local.
  - `map_supported_engine`: mariadb, mysql, postgres/pg/pgsql/cockroach, sqlite. Anything else gives `None`.
  - `is_sqlite_memory`, `push_mtls_warning`, `non_empty_trimmed`, `clean_group`.
- `plist::parse_plist(bytes) -> PlistValue`. `xml::parse_xml(&str) -> XmlNode` (with `attr`, `child`, `attr_or_child` accessors used by the importers).

## How it works
1. The dialog opens on the Client tab. `start_initial_client_scan` runs `scan_client_default_paths` for every `ClientKind::ALL` inside `runtime.spawn_blocking`. Results are cached per client (`ClientScanCache`). A `scan_gen` counter prevents a late initial scan from overwriting a report the user browsed manually.
2. Browse: `import_from_file(client, path, existing)`, also in `spawn_blocking`. The Project tab instead runs `project_detect::detect_project_connections(root, existing)`.
3. Each parser maps entries to `ConnectionConfig::new(name, engine, env_tag)` and fills host, port (falling back to `form::default_port`), username, `default_database`, `file_path`, `group`, `TlsConfig { enabled, ca_cert_path }` and `SshConfig`. Entries that cannot be used become `SkippedEntry`: unsupported engine, missing host, in-memory SQLite, Unix socket.
4. `deduplicate_candidates` merges candidates with the same `fingerprint`. File engines match on the canonical path. Server engines match on normalized host, port, database and username.
   - Source labels are joined with `", "`.
   - Password, SSH password and SSH passphrase are filled from whichever candidate has them.
   - The higher-severity `env_tag` wins (Prod > Staging > Local).
   - Missing group, `project_repo_path`, TLS and SSH are filled in.
   - Duplicate names get a ` (n)` suffix.
5. `mark_existing` sets `already_exists` for fingerprints already in the store. It also forces `needs_password = false` for file engines.
6. Import (`import_selected`):
   - Selected rows become `(cfg, secrets)` pairs, with an optional group override. On the Project tab the override always replaces the group, even when blank.
   - `store.save_batch(batch)` runs in `spawn_blocking`.
   - `ConnectionImportEvent::Imported(saved)` is emitted.
   - `save_batch` applies `applicable_secrets` and gives each connection a fresh `secret_ref`. The keyring-write rollback rules are in connections.md.

### Per-client notes
| Client | Default paths (from `default_paths`) | Secrets | Notes |
|---|---|---|---|
| TablePlus | macOS: `~/Library/Application Support/com.tinyapp.TablePlus/Data/Connections.plist` and `...TablePlus-setapp/...`. Linux: `<data_dir>/tableplus/config/Connections.plist`, `<config_dir>/tableplus/Connections.plist`. Windows: `<config_dir>/TablePlus/Data/Connections.plist` | none (`needs_password: true` for servers) | Groups from the sibling `ConnectionGroups.plist`. TLS from `UseTLS`/`TlsKeyName`. SSH from `OverSSH`/`SSHServer`/`SSHPort`/`SSHUser`/`SSHKeyFile` |
| DBeaver | `<DBeaverData>/workspace6/General/.dbeaver/data-sources.json`, under `~/Library` (macOS), `<data_dir>` (Linux) or `<config_dir>` (Windows) | `credentials-config.json` decrypted with DBeaver CE's public default key (`DBEAVER_LOCAL_KEY`, AES-128-CBC, first 16 bytes = IV); plaintext JSON is also accepted | Engine from `driver`, then `provider`, then the parsed `configuration.url`. In URL mode (`configurationType: "URL"`) the stale host/port/db fields are ignored. SSH from `handlers.ssh_tunnel`. A custom master password gives a warning and no creds |
| DataGrip / JetBrains | `<root>/<IDE>*/options/dataSources.xml` for IDE prefixes DataGrip, IntelliJIdea, PyCharm, WebStorm, GoLand, RustRover, PhpStorm, RubyMine. Roots: `~/Library/Application Support/JetBrains` (macOS) and `<config_dir>/JetBrains`. Newest version first | only a password embedded in the JDBC URL | `jdbc-url` is parsed with `parse_connection_url` after stripping a nested `jdbc:sqlite:file:` scheme. Engine from `map_supported_engine(jdbc-driver)`, else from the URL. `$USER_HOME$` and `$PROJECT_DIR$` are expanded (`expand_jb_vars`). `ssl-properties` and `ssh-properties` are read |
| Sequel Ace / Pro | macOS only: `~/Library/Containers/com.sequel-ace.sequel-ace/Data/Library/Application Support/Sequel Ace/Data/Favorites.plist`, `~/Library/Application Support/Sequel Pro/Data/Favorites.plist` | none (`needs_password: true`) | Always `EngineKind::MySql`. Nested `Children` folders become the group. `type` 1 (socket) is skipped; type 2 is SSH. Reads `useSSL` and the CA path |
| Beekeeper | macOS: `~/Library/Application Support/beekeeper-studio/app.db`. Other: `<config_dir>/beekeeper-studio/app.db` | `app.db`: never (passwords are encrypted there). JSON export: plaintext `password` if present | The SQLite magic header picks the DB path or the JSON path. Opened with `SQLITE_OPEN_READ_ONLY`, and only the `SAFE_COLUMNS` allowlist is queried |
| Navicat | none (user picks the `.ncx`) | never: `Password` is Navicat-encrypted and not decrypted | `ConnType` goes through `map_supported_engine`. Attributes read: `Host`, `Port`, `UserName`, `Database`, `DatabaseFileName`, `SSL`, `SSL_CA`, `SSH`, `SSH_Host`, `SSH_Port`, `SSH_UserName`, `SSH_PublicKey` |

## Persistence & config
- Importers only read files. They never write to another client's files, and they never touch `~/.ssh`.
- Imported connections are persisted only via `ConnectionStore::save_batch`: `<config_dir>/manta/connections.json` plus keyring service `manta` (see connections.md).
- Parser limits:
  - `plist.rs`: `MAX_PLIST_BYTES` 16 MiB, `MAX_PLIST_DEPTH` 64, `MAX_PLIST_NODES` 65 536. The binary plist parser also detects cycles.
  - `xml.rs`: `MAX_XML_BYTES` 16 MiB, `MAX_XML_DEPTH` 128, `MAX_XML_NODES` 65 536.
- No env vars or settings affect import. Paths come from `dirs::{home_dir, data_dir, config_dir}`.

## Invariants & gotchas
- Treat imported files as untrusted input. Keep the size, depth and node budgets in `plist.rs` and `xml.rs`, and never panic on malformed input; return `Err(String)` or a warning.
- Never decrypt other apps' ciphers beyond DBeaver's documented default local key. Navicat and Beekeeper `app.db` passwords are intentionally not imported, and the Beekeeper SQL must stay restricted to `SAFE_COLUMNS`.
- Only Postgres, MySQL, MariaDB and SQLite come out of `map_supported_engine`. DBeaver and DataGrip can also yield another engine through the URL-parse fallback. Everything else is skipped with a reason; do not silently drop entries.
- mTLS client certs are never imported. `push_mtls_warning` tells the user to select the cert and key in Edit, because the key must go into the keyring through the form.
- Candidate secrets are plaintext in memory. `ImportCandidate` and `UrlFill` must not get `Debug`, and warnings and skip reasons must not include passwords.
- `needs_password` drives the UI hint only. Saving a candidate without a password is allowed.
- Dedup and "already exists" depend on `connection_org::fingerprint`. Changing host normalization (`localhost`, `::1`, `0.0.0.0` and `::` all become `127.0.0.1`) or default-port logic changes import behavior and project detection together.
- `scan_client_default_paths` silently skips paths that are not files. Only parse errors become warnings.
- Error text is `String`, not `MantaError`.

## Tests
- All tests are inline `#[cfg(test)]` unit tests with byte or string fixtures; none need docker or real client installs:
  - `cargo test -p manta-app --lib connection_import`
  - `cargo test -p manta-app --lib project_detect`
- Each importer has parse tests, for example `parses_tableplus_connections_groups_ssh_tls_sqlite_and_skips_redis`, `parses_navicat_ncx_ignores_encrypted_password_and_warns_on_mtls`, and `reads_beekeeper_sqlite_read_only_without_encrypted_passwords_and_handles_missing_table`. `mod.rs` tests dedup (`dedup_merges_sources_and_keeps_password_and_prod_env`).
- `save_batch` rollback behavior is tested in `crates/manta-drivers` (`cargo test -p manta-drivers`, store tests).

## Common changes
- **Add a client:**
  1. Create `connection_import/<client>.rs` with `default_paths()`, `parse_file(&Path) -> Result<ScanReport, String>`, and a byte/str parser for tests.
  2. Add a `ClientKind` variant, and update `ALL` (array length), `label`, `file_hint`, `default_paths` and the `import_from_file` match.
  3. Reuse `plist`/`xml`/`serde_json`, and the helpers `map_supported_engine`, `infer_env_tag`, `clean_group`, `expand_tilde` and `push_mtls_warning`.
  4. Add a fixture test.
- **Support another engine from imports:** extend `map_supported_engine`. Check every importer's host and file branches, since they assume file vs server through `is_file_engine`.
- **New field carried over:** set it in the parser and decide the merge rule in `deduplicate_candidates`.
- **New default path:** add it per-OS with `#[cfg(target_os = ...)]` in that importer's `default_paths`.
