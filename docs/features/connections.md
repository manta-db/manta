# Connections

A connection is a persisted `ConnectionConfig`: JSON with no secrets, plus one secret blob in the OS keyring that `secret_ref` points to. This doc covers the whole lifecycle: the engine picker, the form, "paste URL" parsing, test and save, organization (groups, tags, favorites), and the connect-time resolution of tunnels (SSH, jump host, custom command, SOCKS5), TLS, reusable profiles, `$ENV` expansion, and AWS RDS IAM tokens. It also covers cloud discovery, project auto-detection, and `manta://` deep links. Importing from other clients is in `docs/features/connection-import.md`. Driver internals are in `docs/features/drivers.md`.

## Key files
- `crates/manta-core/src/connection.rs`: `ConnectionConfig`, `EngineKind`, `EnvTag`, `AccessMode`, `TlsConfig`, `SshConfig`, `SshJumpConfig`, `TunnelCommandConfig`, `Socks5ProxyConfig`, `AwsIamAuthConfig`, `CredentialSource`, `CredentialProfile`, `SshTunnelProfile`, `ResolvedSecrets`, `WorktreeKey`, `normalize_group`, `normalize_tags`.
- `crates/manta-drivers/src/store.rs`: `ConnectionStore` (JSON plus `SecretStore`), `KeyringSecretStore`, `InMemorySecretStore`, `SecretEdit(s)`, `applicable_secrets`, `reconcile_groups`.
- `crates/manta-drivers/src/ssh.rs`: `SshTunnelManager`, `ActiveTunnel` (`Ssh` / `Command` / `Socks5`), host-key verification, `open_command_tunnel`, `render_tunnel_command`, and SSH file download/upload for remote SQLite.
- `crates/manta-drivers/src/tls.rs`: `build_rustls_config`.
- `crates/manta-drivers/src/profiles.rs`: `ProfilesData`, `expand_env_vars`, `expand_connection_env`, `resolve_credential_source`, `resolve_effective_connection`.
- `crates/manta-drivers/src/cloud_auth.rs`: RDS IAM SigV4 tokens, RDS discovery through the `aws` CLI, Cloud SQL Proxy and Cloudflare Access tunnel presets.
- `crates/manta-drivers/src/manager.rs`: `ConnectionManager::test` / `driver` / `retire`. See drivers.md.
- `crates/manta-app/src/form.rs`: GPUI-free `ConnectionForm`, `PROFILES`, `form_kind`, `default_port`, `engine_label`, `validate`, `to_config_and_secrets`, `to_config_and_edits`.
- `crates/manta-app/src/connection_dialog.rs`: picker state (`Picker`), `FormTab` / `tabs_for_engine`, `tab_marker`, `TestState`, `test_result`.
- `crates/manta-app/src/connection_edit.rs`: `classify_change`, `apply_steps`, `DeleteImpact`, `delete_outcome`.
- `crates/manta-app/src/connection_url.rs`: `parse_connection_url`, `parse_for_engine`, `connection_url`, `copy_text`, `ConnectionForm::apply_url`.
- `crates/manta-app/src/connection_org.rs`: filter, sections and grouping, group CRUD, drag-drop ordering, `fingerprint`.
- `crates/manta-app/src/project_detect.rs`: `detect_project_connections`.
- `crates/manta-app/src/deep_link.rs`: `parse_launch_arg(s)`, `LaunchTarget`.
- `crates/manta-app/src/workspace_folders.rs`: linked `.sql` folders and virtual table folders, scoped per connection and database (`worktree_folder_key`).
- `crates/manta-app/src/views/connection_form.rs`: GPUI form view; saves and tests off the UI thread.
- `crates/manta-app/src/views/engine_picker.rs`: step 1 tile grid.
- `crates/manta-app/src/views/connection_hub.rs`: welcome screen with Favorites and Saved cards.
- `crates/manta-app/src/views/cloud_discovery_dialog.rs`: RDS discovery and tunnel quick setup.
- `crates/manta-app/src/views/profiles_dialog.rs`: CRUD for credential and SSH profiles.

## Core types & functions
- `ConnectionConfig::new(name, engine, env_tag)`: uuid `id`, `AccessMode::ApprovalRequired`, `agent_query_timeout_secs = 30`.
- `ConnectionConfig::requires_prod_auto_approve_warning`: `Prod` combined with `AutoApprove`.
- `EnvTag`: `Local` / `Staging` / `Prod`. `AccessMode`: `ReadOnly` / `ApprovalRequired` (default) / `AutoApprove`.
- `SshConfig::auth_method` / `SshJumpConfig::auth_method`: `use_agent` gives `Agent`, else a key path gives `PrivateKey`, else `Password`.
- `ResolvedSecrets`: `password`, `ssh_password`, `ssh_passphrase`, `jump_ssh_password`, `jump_ssh_passphrase`, `tls_client_key_pem`, `sqlcipher_key`. `Debug` is redacted.
- `ConnectionStore`:
  - `list`, `get`, `save`, `update`, `merged_secrets`, `update_metadata`, `save_batch`, `duplicate`, `delete`, `resolve_secrets`, `list_groups`.
  - `rewrite(edit)`: reorders or regroups only.
- `SecretEdit`: `Keep` / `Clear` / `Set(String)`. `SecretEdits::any_change`.
- `applicable_secrets(cfg, s)`: keeps only the secrets the config uses.
- `SshTunnelManager::{new, with_default_paths, with_agent_socket, trust_host_key, open_for_connection, download_file, upload_file}`.
- `open_command_tunnel(cmd_cfg, remote_host, remote_port)`, `render_tunnel_command(template, local_port, remote_host, remote_port)`.
- `resolve_effective_connection(cfg, secrets, profiles_path)`: the connect-time transform (see How it works).
- `generate_rds_iam_auth_token`, `sign_rds_iam_token`, `discover_aws_rds_instances`, `parse_aws_rds_describe_json`, `DiscoveredRdsInstance::to_connection_config`, `cloud_sql_proxy_tunnel`, `cloudflare_access_tunnel`.
- `TestOutcome::{Connected{elapsed_ms}, FileMissing}`. `TestResult::{Line, HostKey}`.
- `ConnectionChange { scope, details, became_read_only, repo_path }` and `ApplyStep::{UpdateScopes, RejectPending, RetireDriver, ReloadTrees}`.
- `UrlFill`, `UrlSshFill`, `UrlError`. `UrlFill` and `UrlSshFill` deliberately do not implement `Debug`.
- `ConnectionFilter`, `GroupBy`, `SortBy`, `GroupOrder`, `build_sections`, `create_group`, `rename_group`, `delete_group`, `move_group`, `apply_connection_drop`, `set_connection_group`, `duplicate_name`, `all_tags`.
- `ConnectionFingerprint::{File{engine,path}, Server{engine,host,port,database,username}}`. `fingerprint(cfg)`.
- `LaunchTarget::{OpenConnection, OpenDatabaseFile, OpenDataFile, OpenSqlFile}`.

## How it works

### New connection
1. `views/engine_picker.rs` drives `Picker`:
   - The search filters `form::PROFILES` through `filter_profiles` (label or aliases), sorted by `Category`.
   - Choosing a tile creates `ConnectionForm::new(engine)`, with the port prefilled by `default_port`.
2. Form tabs come from `tabs_for_engine`:
   - Server engines: General, Ssh, Tls, Safety.
   - File engines: General, Safety (SQLite also has Ssh).
   - Cloud engines (Snowflake, BigQuery, Databricks, Athena): fields and auth modes come from the engine's declarative `CloudFormSpec`; there is no Ssh tab. Interactive auth modes use the PKCE browser flow in `manta-drivers` and store tokens in the keyring.
   - Engine-specific settings (`EngineSpec::server_extra_fields`, for example MongoDB's replica set) are saved in `ConnectionConfig::engine_options` (`EngineOptions`). A field can be a `CloudFieldKind::Select` or `Toggle`. `ConnectionForm::shows_extra_field` hides fields that do not apply now. A hidden field keeps its value, and its error shows under the name.
   - SQLite additionally gets Ssh, for remote SQLite over SSH.
   - The Ssh tab carries a `TunnelMode` (Off / Ssh / Command). SSH-profile, SOCKS5 and IAM fields are also on the form.
3. Paste URL: `parse_for_engine` → `apply_url`.
   - Supported input: `jdbc:` prefix, the `+ssh` scheme suffix, and the SSH query params `ssh=user@host:port`, `sshHost`, `sshPort`, `sshUser`, `sshPassword`, `sshKey` and `sshPassphrase`.
   - TLS flags: `sslmode=require|verify-*`, `ssl`, `useSSL` or `tls` set to `true` or `1`. The schemes `clickhouses`, `rediss`, `valkeys`, `keydbs`, `dragonflys` and `mongodb+srv` also imply TLS.
   - File engines accept `sqlite:`, `file:` and `duckdb:` paths.
   - Engines of one family accept each other's schemes (MySQL and MariaDB; Redis, Valkey, KeyDB and Dragonfly), and the form keeps its engine. The copied URL has the scheme of the engine.
   - `apply_url` only overwrites the fields the URL gave. It can switch TLS and SSH on, never off.
   - Redis: `?topology=cluster|sentinel&master=…&nodes=h2:6379,h3`. `connection_url` writes them only for Cluster and Sentinel. A URL without `topology` resets `REDIS_URL_FIELDS` to Standalone, so no old node stays. The key separator and `sentinel_uses_auth` are not in the URL. Settings that cannot work, and an unknown topology, are `UrlError::Invalid`.
4. Test (`ConnectionFormView::test_connection`):
   - In `spawn_blocking`: `to_config_and_secrets` (new connection), or `to_config_and_edits` + `store.merged_secrets` (edit). The work is off the UI thread because reading the mTLS key file and the keyring blocks.
   - Then `ConnectionManager::test`.
   - `TestState` sequence numbers drop stale results whenever the form changes.
   - `MantaError::SshHostKeyUnknown` becomes `TestResult::HostKey`. Trust & retry calls `SshTunnelManager::trust_host_key`, then tests again.
5. Save:
   - New: `store.save(cfg, secrets)`.
   - Edit: `store.update(cfg, SecretEdits)`. `to_config_and_edits` keeps the original's `id`, `secret_ref`, `engine` and `credential_source`.
   - The view emits `FormEvent::Saved` / `Updated{old,new,secrets_edited}`.
   - The shell runs `classify_change`, then `apply_steps`. A `details` change (also in `engine_options`) rejects pending approvals and runs `ConnectionManager::retire` and a tree reload. Another Redis key separator alone only retires the driver: staged saves and a running restore go on, the open key tabs use it at once, and the sidebar after a refresh. A downgrade to read-only rejects pending approvals with `READ_ONLY_NOTE`.
   - An import or a folder sync also overwrites connections. `reload_overwritten` compares the new list with the old one (`changed_connections`) and does the same for each that differs. An import that changes only a secret shows no difference, so the import dialog passes the ids that it wrote. A folder sync never changes secrets.
6. Delete: `store.delete(id)` removes the keyring blob first, then the JSON row. `delete_message(DeleteImpact)` gives the confirm text.

### Connect-time resolution
`ConnectionManager::driver` and `test`, and `Shell::launch_db_cli` for the DB CLI tab, call `profiles::resolve_effective_connection` in `spawn_blocking`, in this order:
1. If `cfg.ssh` is `None` and `ssh_profile_id` is set, copy the `SshConfig` from `profiles.json`. A missing profile is an error.
2. `expand_connection_env` substitutes `$VAR`, `${VAR}` and `${VAR:-fallback}` (`$$` is a literal `$`). It applies to host, username, default_database, file_path, SSH and jump host/user/key, the tunnel command, and SOCKS5 host/user. An unset variable without a fallback stays verbatim.
3. If `aws_iam` is set: `secrets.password = generate_rds_iam_auth_token(...)`, then return. Credential sources are skipped.
   - The token signer first tries the `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` env vars, which are used only when no profile is named. Next it tries `AWS_SHARED_CREDENTIALS_FILE` or `~/.aws/credentials` (section = profile or `default`).
   - The fallback is `aws [--profile p] rds generate-db-auth-token`. The token lives for 900 s and is generated on every connect.
4. Otherwise `credential_source` (inline) or `credential_profile_id` (from `profiles.json`) sets `secrets.password`. Sources:
   - `Env` reads the variable.
   - `File` reads the file, trimming trailing CR/LF.
   - `Command` runs `sh -c` (`cmd /C` on Windows).
   - `OnePassword` runs `op read <ref>`.
   - `Vault` runs `vault kv get -field=<f> <path>`.

Then the driver factory calls `SshTunnelManager::open_for_connection`:
- At most one of `ssh`, `tunnel_command` and `socks5_proxy` may be set; more than one is an error.
- SSH: `russh` with a 15 s connect timeout and a loopback listener. Auth is password, private key (+ passphrase), or agent (`SSH_AUTH_SOCK`, or the `with_agent_socket` override). An optional single jump host is reached first through `direct-tcpip`, and both hops are host-key-verified.
- Custom command: the `{local_port}`, `{remote_host}` and `{remote_port}` placeholders, plus the env vars `MANTA_LOCAL_PORT`, `MANTA_REMOTE_HOST` and `MANTA_REMOTE_PORT`.
  - It runs via `sh -c` (with its own process group) or `cmd /C` (in a kill-on-close Job Object on Windows).
  - It waits up to `ready_timeout_secs` (default 15) for the loopback port to accept connections.
  - Dropping `CommandTunnel` kills the whole process tree.
- SOCKS5: a loopback relay through the proxy. RFC 1929 auth uses `socks5_proxy.username` plus `secrets.ssh_password`.
- TLS: `build_rustls_config(&cfg.tls, secrets.tls_client_key_pem)` builds on system roots plus `ca_cert_path`. mTLS needs both `client_cert_path` (config) and the key PEM (keyring); having only one is an `Auth` error. `danger_accept_invalid_certs` skips certificate validation but still checks handshake signatures.
  - Postgres keeps the real host for the TLS server name when tunnelled.
  - MySQL uses `mysql::build_ssl_opts`.
  - Redis keeps the real host for the TLS server name when tunnelled. The CLI tab does the same (`append_redis_connection`, see backup-restore.md).
  - MSSQL and Mongo use their crates' own TLS options (see drivers.md).

### Cloud discovery (`views/cloud_discovery_dialog.rs`)
- RDS tab:
  - `discover_aws_rds_instances(profile, region)` runs `aws rds describe-db-instances --output json`.
  - `map_rds_engine` accepts postgres, mariadb, mysql and sqlserver; other engines are dropped.
  - `to_connection_config(use_iam, profile)` sets TLS on, `group = "AWS RDS"` and `tags = ["aws", region]`. `env_tag` comes from the identifier: containing `prod` gives Prod, containing `stag` gives Staging.
  - The result is saved with `ResolvedSecrets::default()`.
- Tunnel tab:
  - `cloud_sql_proxy_tunnel` builds `cloud-sql-proxy <inst> --port N [--credentials-file "..."]`.
  - `cloudflare_access_tunnel` builds `cloudflared access tcp --hostname H --url 127.0.0.1:N`.
  - It can also create a SOCKS5 config.
  - The result is saved with empty secrets.

### Organization (`connection_org.rs`)
- `matches_filter`: every whitespace token must match, case-insensitively, one of: name, group, host, default database, file path, engine label, badge, env label or a tag. `favorites_only` narrows further.
- `build_sections` produces sections for Favorites, groups, tags or engine. The keys are `FAVORITES_SECTION_KEY`, `UNGROUPED_SECTION_KEY`, `UNTAGGED_SECTION_KEY`, `group_section_key` and `tag_section_key`.
- Group operations edit `Vec<ConnectionConfig>` and `Vec<String>` in memory. Persistence goes through `ConnectionStore::rewrite(|conns, groups| ...)`.
- Group names compare case-insensitively. `rename_group` into an existing group merges the two.

### Project auto-detection (`project_detect.rs`)
- Walk depth is 3. Directories such as `.git`, `node_modules`, `target`, `vendor` and `.venv` are skipped. Config reads are capped at 512 KiB, and at most 100 candidates are produced.
- Sources are scanned in this order:
  1. `.env*`: parsed and used for variable expansion.
  2. `prisma/schema.prisma`.
  3. `.env` URL values (schemes in `DB_URL_SCHEMES`), parsed with `parse_connection_url`.
  4. `docker-compose*.yml` / `compose*.yml`: images postgres/postgis/timescaledb/pgvector, mysql and mariadb.
  5. Rails `config/database.yml`.
  6. Files that start with the SQLite magic header.
- Every candidate gets `project_repo_path = canonical root`, `group` = the folder name (unless already set) and `AccessMode::ApprovalRequired`. Candidates then go through `deduplicate_candidates` and `mark_existing`.
- The Project tab of the import dialog shows the results.

### Deep links (`deep_link.rs`)
- `main.rs` calls `parse_launch_args(std::env::args().skip(1))`.
- Arguments starting with `-` are ignored.
- `manta://connection/<id-or-name>?db=&table=&query=` (also `conn`, with query keys `connection|conn|id|name`, `database|db`, `table|object`, `query|sql`) gives `OpenConnection`.
- `manta://file?path=...` and bare paths are classified by extension:
  - `db`/`sqlite`/`sqlite3` and `duckdb`/`ddb` give `OpenDatabaseFile`.
  - `csv`/`tsv`/`json`/`jsonl`/`ndjson`/`xlsx` give `OpenDataFile`.
  - `.sql` gives `OpenSqlFile`.

## Persistence & config
- `<config_dir>/manta/connections.json` (`store::default_config_path`): a pretty JSON array of `ConnectionConfig`. `write_atomic` writes a temp file (`.connections.<uuid>.tmp`, 0600 on unix), fsyncs it, then renames it into place.
- `<config_dir>/manta/connection_groups.json`: `{"version":1,"groups":[...]}`, the group order. `list_groups`/`reconcile_groups` merge it with groups that connections use.
- OS keyring: service `manta`, account = `secret_ref` (a uuid). The value is the JSON of `SecretBlob`, one blob per connection holding all secret kinds.
- `<config_dir>/manta/profiles.json` (`profiles::default_profiles_path`): `ProfilesData { credential_profiles, ssh_profiles }`. Writes are atomic (`.json.tmp` + rename, 0600 on unix). Loads are tolerant: a missing or invalid file gives empty lists. `profiles.json` holds no secret values, only references (env var name, file path, command, `op` ref, vault path).
- `<data_dir>/manta/known_hosts`: the Manta SSH trust store, 0600. `~/.ssh/known_hosts` is read only and never written.
- Env vars: `SSH_AUTH_SOCK`, `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`, `AWS_SHARED_CREDENTIALS_FILE`, `$VAR`s referenced in configs, and `MANTA_*` passed to tunnel commands.
- Sidebar view options (`GroupBy`/`SortBy`/`GroupOrder`) and the virtual table folders in `workspace_folders.rs` are serde types kept in UI prefs (`ui/prefs.rs`), not in `connections.json`.

## Invariants & gotchas
- Secrets never go into `ConnectionConfig` or `connections.json`. The form puts typed secrets only in `ResolvedSecrets` / `SecretEdits`. `UrlFill`, `ImportCandidate` and `SecretEdit::Set` must not gain a plain `Debug`.
- Secret write order:
  - `save` writes the keyring blob before the JSON. An empty `ResolvedSecrets` deletes the existing blob.
  - `delete` deletes the keyring entry first, so a failure leaves a retryable state.
  - `save_batch` writes new refs, writes the JSON, and on failure rolls back only the new refs. Old refs are deleted only after a durable write, and only when no other connection still uses them.
  - `duplicate` copies the blob under a fresh ref.
- `applicable_secrets` drops secrets that are inactive for the config. File engines keep only `sqlcipher_key`. SSH secrets are kept only when `cfg.ssh` is set and only for the active auth method. The TLS key is kept only when `tls.enabled && client_cert_path.is_some()`.
- SOCKS5 gotcha: SOCKS5 reads its password from `secrets.ssh_password`, but `applicable_secrets` drops `ssh_password` when `cfg.ssh` is `None`, so a SOCKS5 password is lost through `update`/`save_batch`. The form also only fills `ssh_password` in SSH password mode. Check this before relying on SOCKS5 auth.
- `ConnectionStore::rewrite` must not add or remove connections (it compares sorted ids), and it rejects case-insensitive duplicate group names. Writes take `write_lock`, so do not call store methods from inside the `rewrite` closure, or it will deadlock.
- Host keys:
  - A key that matches no file is `SshHostKeyUnknown`, which carries the fingerprint and the OpenSSH key for the trust prompt.
  - If any recorded key exists for the host:port and none matches, even one of another algorithm, the result is `SshHostKeyMismatch`. This blocks algorithm-downgrade MITM.
  - Host certificates, `@cert-authority`, `@revoked` and wildcard patterns are unsupported.
  - Unparsable lines never cause an accept.
- `ConnectionManager::test` and `driver` load and resolve config in `spawn_blocking`. The keyring and the credential CLIs block, so never call them on the UI thread.
- `credential_source` has no form UI: it is preserved from the original on edit (`to_config_and_edits`).
- Serde backward compatibility: every newer `ConnectionConfig` field uses `#[serde(default, skip_serializing_if)]`. `connection_config_deserializes_legacy_json_without_org_fields` guards this. Keep new fields optional.
- An older Manta cannot read `connections.json` when it holds an engine or a kind of `EngineOptions` that it does not know. It then shows an error and no connection, and never writes the file, so nothing is lost (checked with 0.2.0 and a Valkey connection; a test keeps it so). So Redis options that are all the default are saved as `None` (`EngineOptions::unless_default`). `classify_change` uses it for every engine: missing options and explicit defaults are the same connection.
- Redis Cluster and Sentinel: `EngineSpec::kv_topologies` lists what works for an engine: Standalone, Cluster and Sentinel for Redis and Valkey, Standalone and Sentinel for KeyDB, Standalone for Dragonfly. The form offers these. For one that is not in the list, such as a pasted URL can bring, it shows a notice and keeps the settings, and the driver and the CLI tab refuse to connect (`KvTopology::unsupported`), so they are never used as one server. `ConnectionConfig::topology_problems` has the rules that the form, the URL and the driver share: no tunnel or proxy, only database 0 for Cluster, a master name for Sentinel, valid nodes.
- Read the key separator with `ConnectionConfig::key_separator`: blank means `:`, anything else is used exactly. It can hold `*` or `[`, so escape it in every glob, above all in the pattern of a delete.
- Tags: `normalize_tags` splits commas, trims, truncates to `MAX_TAG_CHARS` (48 chars), dedups case-insensitively, and caps at `MAX_CONNECTION_TAGS` (16).
- Redis Sentinel: Host and Port are the first Sentinel, and the form labels them so. `ConnectionForm::choose` moves the port to the default of the new topology only if it still holds the default of the old one.
- Redis Sentinel and Cluster in the CLI tab: `launch_db_cli` calls `redis::resolve_primary` with the effective connection. For a cluster, it gives the first node of the settings that answers. The address is for this start only and is not saved. A new tab shows a banner while the servers are asked (`Shell::finding_primary`), a restored one "Starting…".
- DBeaver import: a URL that Manta understands but refuses (`UrlError::Invalid`, so far only Redis) is reported as skipped. Without its topology it would become a connection to one server.
- `fingerprint`: Redis includes the topology and the Sentinel master, not the nodes and not the separator. Hosts `localhost`, `::1`, `0.0.0.0` and `::` normalize to `127.0.0.1`. A missing port uses `default_port`. File paths are canonicalized, with a lexical fallback. The fingerprint is used by import dedup and by project detection.
- `UrlError` text never includes the URL, because the URL may hold a password. Errors that the view shows from secret reads are replaced with a generic message.
- Remote SQLite over SSH works on a downloaded temp copy. Writes upload the whole file back after a `wal_checkpoint(TRUNCATE)`, via `cat > tmp && mv`. Concurrent remote edits are overwritten.

## Tests
- Commands:
  - `cargo test -p manta-core connection`
  - `cargo test -p manta-drivers` (store/manager: `tests/sqlite_store_manager.rs`, `tests/connection_groups.rs`; SSH/TLS in-process: `tests/ssh_tls.rs`; inline tests in `profiles.rs`, `cloud_auth.rs`, `store.rs`)
  - `cargo test -p manta-app --lib connection_url`. The same pattern works for `connection_dialog`, `connection_edit`, `connection_org`, `project_detect`, `deep_link` and `workspace_folders`; their tests are inline `#[cfg(test)]`.
- None of these need docker. A live connect against real servers is covered only by `pg_mysql` (see the Tests section of drivers.md).
- Store tests use `InMemorySecretStore` plus a tempdir path. Never use `KeyringSecretStore` in tests.

## Common changes
- **New `ConnectionConfig` field:**
  - Add it with `#[serde(default, skip_serializing_if = ...)]` and initialize it in `ConnectionConfig::new`.
  - Add it to `ConnectionForm` (`from_config`, `build`) and to `classify_change` (`details` if it affects connecting).
  - Add it to `expand_connection_env_with` if it is a string endpoint.
  - Add it to import dedup merging if relevant.
- **New secret kind:**
  - Add it to `ResolvedSecrets` and its redacted `Debug`.
  - Add it to `SecretBlob` (`#[serde(default)]`), the `From` impls, `is_empty`, `SecretEdits` (+ `any_change`), `merged_secrets` and `applicable_secrets`.
  - Add it to the form's `StoredSecrets` and to `to_config_and_edits`.
- **New credential source:** add a `CredentialSource` variant (serde tag `kind`, snake_case), a `resolve_credential_source` arm, and support in the profiles dialog `label` / `arg_label` / `arg_placeholder`.
- **New URL scheme:** extend the match in `parse_connection_url`, `url_scheme`, and the `UrlError::Unsupported` message. Add a test.
- **New tunnel type:** add a variant to `ActiveTunnel`. Extend the exclusivity match in `open_for_connection`, and add a `connection_dialog` tab marker.
- **New deep-link param:** extend the key match in `parse_manta_uri` and the `LaunchTarget` variants. Handle it in `main.rs`.
