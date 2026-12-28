# Contributing to Manta

Bug reports, documentation fixes, and pull requests are welcome. Open an issue before starting a large change so we can align on design and scope.

By participating in this project, you agree to abide by the [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md). For security vulnerabilities, please follow [`SECURITY.md`](SECURITY.md) instead of opening a public issue.

## Workspace layout

See [`docs/README.md`](docs/README.md) for per-feature technical architecture and module docs.

- [`crates/manta-core`](crates/manta-core/README.md) — shared domain types, declarative `EngineSpec`, SQL/Mongo/Redis statement classification, approval state, and coding agent launch providers.
- [`crates/manta-drivers`](crates/manta-drivers/README.md) — database engine drivers (SQLite / SQLCipher, PostgreSQL, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Redis, Valkey, KeyDB, Dragonfly, MongoDB), SSH/SOCKS5 tunnels, TLS, cloud auth, and OS keyring secrets.
- [`crates/manta-bridge`](crates/manta-bridge/README.md) — local IPC bridge (Unix domain sockets on Linux/macOS, owner-restricted Named Pipes on Windows) authenticating and routing agent CLI and MCP requests.
- [`crates/manta-cli`](crates/manta-cli/README.md) — the `manta` CLI binary and built-in `manta mcp` stdio server used by coding agents and external MCP clients.
- [`crates/manta-terminal`](crates/manta-terminal/README.md) — embedded PTY terminal view.
- [`crates/manta-app`](crates/manta-app/README.md) — GPUI desktop application.
- `crates/manta-e2e` — SQLite end-to-end agent flow tests.
- `packaging/` — Linux (`nFPM`), macOS (`Info.plist`), Windows (Inno Setup + `.ico` generator), and one-line installer scripts.

## Building and testing

Install the Linux system dependencies listed in [`README.md`](README.md#build), then build the desktop app and agent CLI together:

```bash
cargo build -p manta-app -p manta-cli
```

Run tests one crate at a time (a workspace-wide `cargo test` requires a large amount of disk space):

```bash
cargo test -p manta-core
cargo test -p manta-bridge
cargo test -p manta-cli
cargo test -p manta-drivers
cargo test -p manta-terminal
cargo test -p manta-app
cargo test -p manta-e2e
```

If you add a database engine or touch dialect behavior, read [`docs/features/drivers.md`](docs/features/drivers.md) and [`.agents/rules/engines.md`](.agents/rules/engines.md) first, and verify the engine contract suite passes:

```bash
cargo test -p manta-app --test engine_registry_contract
```

## CI and releases

- **CI** ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) builds `manta-app` + `manta-cli`, runs `clippy`, and executes per-crate tests on Linux, macOS, and Windows on every push to `main` and every pull request.
- **Releases** ([`.github/workflows/release.yml`](.github/workflows/release.yml)) package `.deb`, `.rpm`, `.pkg.tar.zst`, `.AppImage`, `.tar.gz` (Linux), signed and notarized `.dmg` (macOS Apple Silicon & Intel), and `setup.exe` + `portable.zip` (Windows) with `SHA256SUMS.txt` and signed `manifest.json`.
  - Dry-run packaging without publishing: trigger **Actions → Release → Run workflow** (`workflow_dispatch`).
  - Publish a GitHub Release: see [Releasing](#releasing).

## Releasing

On a clean `main` (no tracked changes), run:

```sh
scripts/release.sh 0.2.0-rc.1   # or 0.2.0 for a stable release
git push origin main            # wait for CI to pass
git push origin v0.2.0-rc.1
```

The script bumps the seven crate versions and `Cargo.lock`, sets `RELEASE_DATE` in `crates/manta-app/src/license/mod.rs`, dates the top `Unreleased` heading in `CHANGELOG.md`, then commits `release: vX` and tags `vX`. It never pushes. Pushing the tag starts the release workflow. If CI already passed on `main` for that commit, the release does not run it again; otherwise it runs CI before publishing.

- **Beta to Stable.** `X.Y.Z-rc.N` tags publish as GitHub pre-releases, which only users on the Beta update channel see. Cut `-rc.1`, `-rc.2`, ... until it is good, then run `scripts/release.sh X.Y.Z`. That publishes the stable release the Stable channel offers.
- **CI guards.** The tag must equal the `manta-app` version, `RELEASE_DATE` must be within 7 days of the tag commit, and the update public keys must not be the placeholder.
- **Signing keys.** CI signs `manifest.json` with `UPDATE_SIGNING_KEY`, the `k1` private key, stored in the repository secrets. The spare `k2` private key is kept offline by the maintainer and is never put in CI. Never commit a private key.

## Pull requests

- Keep each PR focused on one logical change.
- Run the tests for every crate you touch before opening a PR.
- Update the relevant doc under `docs/features/` when changing behavior or invariants.
- Text that the app shows is translated. Wrap it in `tr` or `trf!` and add it to every catalog in `crates/manta-app/locales/`, as [app-languages.md](docs/features/app-languages.md) explains.
- `README.md` is the source for the translations in `readme/`. When you change a command, a requirement or a feature there, update the translations too.
- If you are an AI agent working in this repository, read [`CLAUDE.md`](CLAUDE.md) before making changes.

## Reporting bugs

Open a [GitHub issue](https://github.com/manta-db/manta/issues) using the issue templates and include:

- Your OS / Linux distribution and desktop environment (X11 or Wayland).
- The database engine and version (when relevant).
- Clear steps to reproduce and any error output.

## License and contributor grant

By submitting a contribution to Manta, you agree that:

1. Your contribution is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE) (`AGPL-3.0-or-later`).
2. You grant the Manta maintainers a perpetual, worldwide, non-exclusive, royalty-free, irrevocable license to also distribute and sublicense your contribution under other license terms, including commercial licenses.

The Manta name and logo are governed separately by [`TRADEMARKS.md`](TRADEMARKS.md).
