# manta-drivers

database drivers, connection manager, SSH/SOCKS5 tunnels, TLS, cloud authentication, and OS keyring secret storage for Manta.

## features

default features: `sqlite`, `postgres`, `redshift`, `questdb`, `mysql`, `doris`, `starrocks`, `duckdb`, `clickhouse`, `trino`, `presto`, `druid`, `pinot`, `snowflake`, `bigquery`, `databricks`, `athena`, `mssql`, `redis`, `mongodb` (covering all 24 engines; `mysql` serves both MySQL and MariaDB, and `redis` serves Redis, Valkey, KeyDB and Dragonfly).

| feature | notes |
|---|---|
| `sqlite` | bundled `rusqlite`, local files + remote SQLite over SSH (default) |
| `sqlcipher` | bundled SQLCipher + vendored OpenSSL (needs `perl`); **mutually exclusive with `sqlite`** |
| `postgres` | `tokio-postgres` + `deadpool-postgres` + `rustls` |
| `mysql` | `mysql_async` + `rustls` (MySQL and MariaDB) |
| `duckdb` | bundled `duckdb` (also powers offline CSV/JSON/XLSX querying and Parquet export) |
| `clickhouse` | HTTP/1.1 `JSONCompact` client over TCP/TLS |
| `mssql` | `tiberius` (TDS 7.3+) + `rustls` |
| `redis` | RESP2 client over TCP/TLS |
| `mongodb` | official `mongodb` driver + shell-style MQL parser |

build with SQLCipher instead of plain SQLite:

```bash
cargo build -p manta-drivers --no-default-features \
  --features sqlcipher,postgres,mysql,duckdb,clickhouse,mssql,redis,mongodb
```

## modules

- `sqlite`, `postgres`, `mysql`, `duckdb`, `clickhouse`, `mssql`, `redis`, `mongodb` — `DriverAdapter` implementations registered via `register_builtin_drivers`.
- `manager` — active connection cache, test-connect, retire, and maintenance mode (e.g. SQLite restore).
- `cancel` — server-side query cancellation on future drop (PostgreSQL `cancel_query_raw`, MySQL/MariaDB `KILL QUERY`).
- `store` — connection metadata persistence and OS keyring secret storage (`keyring`).
- `profiles` — reusable credential and SSH tunnel profile resolution plus env-var interpolation.
- `ssh` — shared `SshTunnelManager` (`russh`) with host-key checks, jump hosts, agent auth, SOCKS5 proxies, and custom tunnel commands.
- `tls` — `rustls` config with native root certificates and custom PEM / client certificate support.
- `cloud_auth` — AWS IAM RDS token auth and RDS instance discovery.
- `sql_util` — `EngineSpec`-driven SQL builders for paged grid reads, inline edits, inserts, deletes, and batch imports.

## test

unit and embedded-engine tests run offline:

```bash
cargo test -p manta-drivers
```

live PostgreSQL and MySQL tests in `tests/pg_mysql.rs` are `#[ignore]` and read env vars:

```bash
MANTA_TEST_PG_URL="postgres://user:pass@localhost:5432/db" \
MANTA_TEST_MYSQL_URL="mysql://user:pass@localhost:3306/db" \
cargo test -p manta-drivers --test pg_mysql -- --ignored
```
