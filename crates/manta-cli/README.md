# manta-cli

builds the `manta` binary — the only door through which coding agents reach a database.

talks NDJSON over a Unix domain socket to `manta-bridge` (Unix-only).

## commands

```text
manta status
manta schema [object]
manta query <sql> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
```

every command accepts `--json`.

## environment variables

injected automatically when an agent terminal is launched from `manta-app`:

- `MANTA_SOCKET` — path to the bridge Unix domain socket.
- `MANTA_TOKEN` — per-agent session token.
- `MANTA_WAIT_SECS` — optional wait timeout override for `mutate` / `wait`.

## exit codes

| code | meaning |
|---|---|
| `0` | ok / executed |
| `1` | error, blocked by policy, or execution failed |
| `2` | mutation rejected by user |
| `3` | still pending approval (prints `manta wait <id>`) |
| `4` | approval expired or cancelled |

## build & test

```bash
cargo build -p manta-cli
cargo test -p manta-cli
```
