# Manta

Manta is a native desktop database manager (Rust + GPUI) for SQLite, PostgreSQL, MySQL and
MariaDB. Each database gets its own workspace with embedded AI agent terminals; agents reach the
database only through the `manta` CLI, and their writes wait for your approval unless the
connection is set to auto-approve.

## Build (Ubuntu)

System packages:

```sh
sudo apt install build-essential pkg-config \
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev \
  libfontconfig-dev libfreetype-dev
```

Build the app and the CLI together:

```sh
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

The `manta` CLI must sit next to the `manta-app` binary (building both as above puts them both
in `target/debug/`). Agents launched from the app find it there; without it the agent tab shows
a warning and agents cannot reach the database.

## Notes

- **Vendored `xim-ctext`:** `vendor/xim-ctext` is a patched copy of the `xim-ctext` crate, wired
  in through `[patch.crates-io]`. It fixes a crash on Vietnamese (Latin-1 COMPOUND_TEXT) IME
  input under X11; see `vendor/xim-ctext/PATCHED.md`.
- **SQLCipher:** encrypted SQLite databases need the `sqlcipher` feature of `manta-drivers`
  instead of the default `sqlite` one (the two are mutually exclusive; `sqlcipher` builds a
  vendored OpenSSL, which needs `perl`), e.g.
  `cargo build -p manta-drivers --no-default-features --features sqlcipher,postgres,mysql`.
  The app uses `manta-drivers` with its default features, so an SQLCipher build of the app means
  changing that dependency in `crates/manta-app/Cargo.toml`.

## Trademarks and licences

- PostgreSQL, SQLite, MariaDB, MySQL, Claude and Codex are trademarks of their respective
  owners. Manta is not affiliated with or endorsed by them.
- The bundled PostgreSQL and MariaDB logos (`crates/manta-app/assets/brand`) are used unmodified,
  only to identify the database engines; see the `NOTICE.md` there.
- The embedded fonts Inter and JetBrains Mono are licensed under the SIL Open Font License 1.1;
  the licence texts are next to them in `crates/manta-app/assets/fonts`.
