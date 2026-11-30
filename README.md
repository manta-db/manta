# manta

<p align="center">
  <img src="crates/manta-app/assets/logo/desktop/manta-128.png" alt="manta" width="100" />
</p>

<p align="center">
  <a href="#agent-cli">agent cli</a> · <a href="#build">build</a> · <a href="#development">development</a> · <a href="#license">license</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-666666?labelColor=333333" alt="AGPL-3.0-or-later license" /></a>
  <img src="https://img.shields.io/badge/platform-linux-666666?labelColor=333333" alt="Platform: Linux" />
  <img src="https://img.shields.io/badge/built%20with-rust%20%2B%20gpui-666666?labelColor=333333" alt="Built with Rust and GPUI" />
  <a href="https://github.com/manta-db/manta/stargazers"><img src="https://img.shields.io/github/stars/manta-db/manta?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
</p>

---

**the native database workspace where coding agents work on your data — and every write waits for you.**

- **reads run, writes wait** — agents reach your database only through the `manta` cli over a local unix socket. every statement is parsed and classified before it reaches the driver: reads execute immediately, mutations pause in an approval drawer with a stated reason and optional preview until you accept or reject them.
- **one policy per connection** — set each connection to read-only, approval required (the default), or auto-approve.
- **runs what you already run** — claude code, codex, or any custom cli agent. manta doesn't replace your agent with a chat sidebar; it puts its terminal beside your tables and wires it to the `manta` cli.
- **one workspace per database** — schema explorer, sql editor (highlighting, parameters, run history, saved queries), editable data grid with foreign-key peeking, structure editor with staged ddl preview, tree-based `EXPLAIN` viewer, and csv/json/sql export.
- **four engines, encrypted connections** — sqlite (optional sqlcipher build), postgresql, mysql, and mariadb, with ssh tunnels, tls, and secrets stored in the system keyring.
- **native rust + gpui, no electron** — gpu-rendered desktop app with a command palette and keyboard shortcuts throughout.

---

## agent cli

agents launched from a workspace get a `manta` cli wired to that connection:

```text
manta status
manta schema [object]
manta query <sql> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
```

`manta query` accepts read statements only. `manta mutate` files a write request in the approval drawer and returns an approval id; the agent then calls `manta wait` for the outcome. every command accepts `--json`. exit codes: `0` ok, `1` error or blocked, `2` rejected, `3` pending, `4` expired or cancelled.

## build

no packaged release yet. builds and runs on linux (tested on ubuntu).

install system libraries:

```bash
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

build the app and cli together so `manta` sits next to `manta-app`:

```bash
git clone https://github.com/manta-db/manta
cd manta
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

agents launched from the app look for the `manta` binary beside `manta-app`; without it, the agent tab shows a warning and agents cannot reach the database.

<details>
<summary>linux desktop entry & build notes</summary>

### desktop entry

the window sets its own X11 icon; launchers, docks, and Wayland read it from a desktop entry matching the app id `manta`:

```bash
for s in 16 24 32 48 64 128 256 512; do
  install -Dm644 crates/manta-app/assets/logo/desktop/manta-$s.png \
    ~/.local/share/icons/hicolor/${s}x${s}/apps/manta.png
done
install -Dm644 crates/manta-app/assets/logo/manta.desktop ~/.local/share/applications/manta.desktop
```

`Exec=manta-app` expects the binary on `PATH`; edit the entry otherwise.

### notes

- **vendored `xim-ctext`** — `vendor/xim-ctext` is a patched copy wired via `[patch.crates-io]`. it fixes a crash on Vietnamese (Latin-1 `COMPOUND_TEXT`) IME input under X11; see [`vendor/xim-ctext/PATCHED.md`](vendor/xim-ctext/PATCHED.md).
- **sqlcipher** — encrypted SQLite databases require the `sqlcipher` feature of `manta-drivers` instead of the default `sqlite` feature (mutually exclusive; builds vendored OpenSSL, which needs `perl`):
  `cargo build -p manta-drivers --no-default-features --features sqlcipher,postgres,mysql`.
  to build the app with SQLCipher, switch that dependency feature in `crates/manta-app/Cargo.toml`.

</details>

## agent instructions

if you are an ai agent helping with this repository, read [`CLAUDE.md`](./CLAUDE.md) before making changes and [`CONTRIBUTING.md`](./CONTRIBUTING.md) before opening issues or PRs.

## development

bug reports and pull requests are welcome — read [`CONTRIBUTING.md`](./CONTRIBUTING.md) and open an issue before starting a large change.

test one crate at a time (a workspace-wide `cargo test` needs a lot of disk space):

```bash
cargo test -p manta-app
```

## license

Manta is free and open-source software, licensed under the [GNU Affero General Public License v3.0 or later](LICENSE) (`AGPL-3.0-or-later`).

the name "Manta" and the Manta logo are covered separately by [`TRADEMARKS.md`](TRADEMARKS.md) (AGPL section 7(e)). forks and modified builds must use a different name and icon.

<details>
<summary>third-party notices</summary>

- PostgreSQL, SQLite, MariaDB, MySQL, Claude, and Codex are trademarks of their respective owners. Manta is not affiliated with or endorsed by them.
- bundled PostgreSQL and MariaDB logos (`crates/manta-app/assets/brand`) are used unmodified only to identify database engines; see [`NOTICE.md`](crates/manta-app/assets/brand/NOTICE.md).
- embedded fonts Inter and JetBrains Mono are licensed under the SIL Open Font License 1.1 (license texts live in `crates/manta-app/assets/fonts`).
- `vendor/xim-ctext` is MIT-licensed, matching the upstream crate.

</details>
