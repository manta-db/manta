# manta-drivers

database drivers, connection manager, SSH tunnels, TLS, and OS keyring secret storage for Manta.

## features

default features: `sqlite`, `postgres`, `mysql` (handles both MySQL and MariaDB).

| feature | notes |
|---|---|
| `sqlite` | bundled `rusqlite` (default) |
| `sqlcipher` | bundled SQLCipher + vendored OpenSSL (needs `perl`); **mutually exclusive with `sqlite`** |
| `postgres` | `tokio-postgres` + `deadpool-postgres` + `rustls` |
| `mysql` | `mysql_async` + `rustls` |

build with SQLCipher instead of plain SQLite:

```bash
cargo build -p manta-drivers --no-default-features --features sqlcipher,postgres,mysql
```

## modules

- `sqlite`, `postgres`, `mysql` — `DriverAdapter` implementations registered via `register_builtin_drivers`.
- `manager` — active connection lifecycle and cancellation.
- `store` — connection metadata persistence and OS keyring secret storage (`keyring`).
- `ssh` — shared `SshTunnelManager` (`russh`) owned per tunneling driver.
- `tls` — `rustls` config with native root certificates and custom PEM support.
- `sql_util` — dialect-aware SQL builders for paged grid reads and inline row mutations.

## test

unit and SQLite tests run offline:

```bash
cargo test -p manta-drivers
```

live PostgreSQL and MySQL tests in `tests/pg_mysql.rs` are `#[ignore]` and read env vars:

```bash
MANTA_TEST_PG_URL="postgres://user:pass@localhost:5432/db" \
MANTA_TEST_MYSQL_URL="mysql://user:pass@localhost:3306/db" \
cargo test -p manta-drivers --test pg_mysql -- --ignored
```
