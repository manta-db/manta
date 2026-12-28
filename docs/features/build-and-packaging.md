# Build, Packaging and CI

Manta is a Cargo workspace with seven crates. Two binaries ship together: `manta-app` (GPUI desktop app) and `manta` (agent CLI from `manta-cli`). The app expects `manta` in its own directory. This doc covers local builds, Cargo features, per-OS packaging, the release flow (version bump, signed update manifest), the CI workflows, the vendored crates, and how to run tests.

## Key files

- `Cargo.toml` (root): workspace members, `[workspace.dependencies]`, `[patch.crates-io]` for vendored XIM crates, `[profile.dev]` debug settings.
- `crates/manta-app/Cargo.toml`: app deps (gpui-kit with `tree-sitter-sql`, rusqlite, ring, resvg, ...). It has no features of its own.
- `crates/manta-drivers/Cargo.toml`: engine feature flags (`sqlite`, `sqlcipher`, `postgres`, `redshift`, `questdb`, `mysql`, `doris`, `starrocks`, `duckdb`, `clickhouse`, `trino`, `presto`, `druid`, `pinot`, `snowflake`, `bigquery`, `databricks`, `athena`, `mssql`, `redis`, `mongodb`).
- `crates/manta-e2e/`: test-only crate (`publish = false`, empty `src/lib.rs`). Its test is `tests/sqlite_agent_flow.rs`.
- `crates/manta-app/examples/license.rs`: offline tool to `keygen` and `issue` Pro license keys.
- `.github/workflows/ci.yml`: build, test and clippy on Linux, macOS and Windows. `release.yml` also calls it (`workflow_call`) on tags.
- `.github/workflows/release.yml`: release packaging and GitHub Release publishing.
- `.github/workflows/rerun-no-runner.yml`: reruns CI and Release jobs on pushes and tags that GitHub cancelled because no runner was free (up to 10 attempts). It leaves runs with real failures alone.
- `scripts/release.sh`: version bump, `RELEASE_DATE`, CHANGELOG, commit and tag (never pushes).
- `scripts/update-manifest.sh`: writes `manifest.json` (asset name, sha256 and size per update key).
- `packaging/linux/nfpm.yaml`: `.deb`, `.rpm` and Arch `.pkg.tar.zst` via nFPM.
- `packaging/macos/Info.plist`: bundle template (`__VERSION__` placeholder, id `dev.manta-db.manta`, min macOS 13.0).
- `packaging/windows/manta.iss`: Inno Setup script (per-user by default, optional silent relaunch).
- `packaging/windows/make_ico.py`: builds a multi-size `.ico` from the PNGs.
- `packaging/install.sh` (Linux/macOS) and `packaging/install.ps1` (Windows): one-line installers, attached to each release.
- `crates/manta-app/assets/logo/`: `manta.desktop` and `desktop/manta-{16,24,32,48,64,128,256,512}.png`, used by every package.
- `vendor/xim-ctext`, `vendor/zed-xim`, `vendor/PATCHES.md`: patched crates.io copies and their patch ledger.

## Core types & functions

- Workspace members: `manta-core`, `manta-bridge`, `manta-cli`, `manta-drivers`, `manta-e2e`, `manta-terminal`, `manta-app`. Edition 2024, license `AGPL-3.0-or-later`.
- `manta_app::update::version::VERSION = env!("CARGO_PKG_VERSION")`. The update checker is compiled in only when `option_env!("MANTA_RELEASE") == Some("1")`.
- `manta_app::license::RELEASE_DATE` lives in `crates/manta-app/src/license/mod.rs`.
- Update manifest asset keys (`scripts/update-manifest.sh`): `windows-x86_64-setup`, `windows-x86_64-portable`, `macos-arm64`, `macos-x86_64`, `linux-x86_64-tar`, `linux-x86_64-appimage`, `linux-amd64-deb`, `linux-x86_64-rpm`, `linux-x86_64-arch`, and the aarch64 set `linux-aarch64-tar`, `linux-aarch64-appimage`, `linux-arm64-deb`, `linux-aarch64-rpm`, `linux-aarch64-arch`.
- `manta_cli::run(argv, &vars, &mut out, &mut err)`: called in-process by the e2e test.

## How it works

Local build:
1. Linux deps: `build-essential pkg-config libxkbcommon-x11-dev libx11-xcb-dev libvulkan-dev libdbus-1-dev libfontconfig-dev libfreetype-dev`. macOS needs the Xcode CLT. Windows needs the VS C++ Build Tools.
2. Run `cargo build -p manta-app -p manta-cli`, then `target/debug/manta-app`. Build both, so `manta` sits beside `manta-app`. Without it, agent tabs warn and agents cannot reach the DB.
3. Source builds on Linux create `~/.local/share/applications/manta.desktop` and a 256px icon on first launch (`ensure_linux_desktop_entry` in `main.rs`), unless a system `manta.desktop` exists.
   To install every icon size by hand, so launchers, docks and Wayland match app id `manta` (`Exec=manta-app` expects the binary on `PATH`):
   ```bash
   for s in 16 24 32 48 64 128 256 512; do
     install -Dm644 crates/manta-app/assets/logo/desktop/manta-$s.png \
       ~/.local/share/icons/hicolor/${s}x${s}/apps/manta.png
   done
   install -Dm644 crates/manta-app/assets/logo/manta.desktop ~/.local/share/applications/manta.desktop
   ```
4. Dev profile: `debug = "line-tables-only"` for workspace crates and `debug = false` for deps, which keeps test binaries small.

Cargo features:
- `manta-drivers` defaults to all engines with `sqlite` (`rusqlite/bundled`).
- `sqlcipher` (`rusqlite/bundled-sqlcipher-vendored-openssl`) cannot be combined with `sqlite`. It needs `perl` for the vendored OpenSSL build. Example: `cargo build -p manta-drivers --no-default-features --features sqlcipher,postgres,mysql`.
- To ship the app with SQLCipher, change the `manta-drivers` dependency features in `crates/manta-app/Cargo.toml`. CI does not build or verify the `sqlcipher` feature.

Release flow:
1. On a clean `main`, run `scripts/release.sh X.Y.Z[-rc.N]`. It bumps the first `version =` in every `crates/*/Cargo.toml`, runs `cargo update --workspace`, sets `RELEASE_DATE`, dates the top `## [..] - Unreleased` CHANGELOG heading (an rc keeps a fresh Unreleased above it), then commits `release: vX` and tags `vX` (annotated).
2. Run `git push origin main`, wait for CI to pass, then run `git push origin vX`. A `v*` tag push starts `release.yml` with `MANTA_RELEASE=1`. Pushes to `main` and `workflow_dispatch` produce dev builds: packages without update checks and no publish. Pushes to `main` skip the macOS packages, because macOS runners are scarce; tags and `workflow_dispatch` build them.
3. The `meta` job runs three guards on tags. The license guard checks for no `PLACEHOLDER` and a `RELEASE_DATE` within 7 days of the tag commit. The version guard checks that the tag equals the `manta-app` version. The update key guard checks for no `UPDATE_KEY_PLACEHOLDER` in `update/manifest.rs`. The job also outputs `version` and `tested`, which is `true` when `ci.yml` already passed on `main` for the tagged commit. The `ci` job is then skipped and `publish` accepts that; if the lookup fails, CI runs.
4. `build-linux` (matrix: `ubuntu-22.04` for `x86_64-unknown-linux-gnu`, `ubuntu-22.04-arm` for `aarch64-unknown-linux-gnu`; 22.04 keeps the glibc floor at 2.35, and a step fails the job if the binaries need newer) does `cargo build --release --locked`. It copies the binaries to `build/linux-bin/` (nFPM does not expand env vars in `contents.src`), then runs nFPM for deb, rpm and archlinux. It builds an AppImage with `appimagetool` (custom `AppRun`, hicolor icons) and a portable `.tar.gz` (binaries, `.desktop`, `icons/`).
5. `build-macos` (one `macos-26` job for arm64 and x86_64, so a release needs one runner; x86_64 is cross-compiled and `lipo -verify_arch` checks both binaries) builds an iconset and `.icns`, then for each architecture assembles `Manta.app` with both binaries in `Contents/MacOS`, and creates a UDZO `.dmg`. On a tag with secret `MACOS_CERT_P12` set, it imports the certificate into a temporary keychain and signs `manta`, then the bundle, with the `Developer ID Application` identity (`--options runtime --timestamp`). It then signs the `.dmg`, notarizes it with `xcrun notarytool submit --wait` (App Store Connect API key) and staples the ticket. A rejected submission prints the notary log and fails the job. Main and dispatch builds, and tag builds without `MACOS_CERT_P12` (a `::warning::`), are ad-hoc signed (`codesign --sign -`) and not notarized.
6. `build-windows` (`windows-2025`) creates the portable zip. It runs `make_ico.py`, then Inno Setup `iscc` with `/DMyAppVersion /DBinDir /DOutputDir /DIconPath`, installing it via choco if missing. There is no Authenticode signing.
7. `ci` (tags only, skipped when `tested` is `true`) runs `ci.yml` on the tagged commit. `publish` (tags only) waits for it and every build, downloads all artifacts, adds `install.sh`/`install.ps1`, and writes `SHA256SUMS.txt`. It runs `update-manifest.sh` (prerelease when the tag contains `-`) and signs `manifest.json` with `openssl pkeyutl -sign -rawin` (Ed25519) using secret `UPDATE_SIGNING_KEY`. It re-verifies the signature against the `k1` public key bytes parsed from `crates/manta-app/src/update/manifest.rs`, appends both files to `SHA256SUMS.txt`, and runs `gh release create` (`--prerelease` for `-rc` tags).

Artifact names: `manta-<v>-linux-{amd64,arm64}.deb`, `manta-<v>-linux-{x86_64,aarch64}.{rpm,pkg.tar.zst,AppImage,tar.gz}`, `Manta-<v>-macos-{arm64,x86_64}.dmg`, `manta-<v>-windows-x86_64-{setup.exe,portable.zip}`.

Installers:
- `install.sh` resolves the version from the `/releases/latest` redirect (or `MANTA_VERSION`). It verifies sha256 against `SHA256SUMS.txt`. On Linux (x86_64 or aarch64) it installs into `${XDG_DATA_HOME:-~/.local/share}/manta`, symlinks into `~/.local/bin`, and writes a `.desktop` with an absolute `Exec`. On macOS it copies `Manta.app` into `~/Applications` from the dmg (copying out first so a failure never removes the old app). Under Rosetta it prefers arm64.
- `install.ps1` runs inside `& { }` and throws rather than exits (it runs under `irm | iex`). It verifies the sha256 with .NET and runs setup with `/VERYSILENT /CURRENTUSER /DIR=%LOCALAPPDATA%\Programs\Manta`. It appends that dir to the raw user `Path`, keeping the `REG_EXPAND_SZ` kind, then broadcasts an env change.
- `manta.iss`: `PrivilegesRequired=lowest`. The `[Run]` entry relaunches the app after a silent install when `/RELAUNCH=1` (`ShouldRelaunch`); the in-app updater uses this.

## Persistence & config

- Build-time env: `MANTA_RELEASE=1` enables update checks (set only for tag builds). `MANTA_UPDATE_REPO` overrides `manta-db/manta` in `update/fetch.rs`. `MANTA_LICENSE_API_URL` (compile-time `option_env!`, or runtime env) sets the license API base.
- CI env: `RUST_TOOLCHAIN` (pinned, e.g. `1.100.1`; keep ci.yml and release.yml in step), `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_{DEV,TEST}_DEBUG=0` (ci.yml), `CARGO_PROFILE_RELEASE_STRIP=symbols` (release.yml), `NFPM_VERSION=2.49.0`, `APPIMAGETOOL_VERSION=1.9.1`.
- Installer env: `MANTA_VERSION`, `MANTA_RELEASES_URL`.
- Secrets: `UPDATE_SIGNING_KEY` (the `k1` Ed25519 private key PEM) is in repo secrets. The spare `k2` key stays offline. Never commit a private key.
- macOS signing secrets (optional; without `MACOS_CERT_P12` tag builds stay ad-hoc): `MACOS_CERT_P12` (base64 of the Developer ID Application `.p12`), `MACOS_CERT_PASSWORD`, and for notarization `APPLE_API_KEY_P8` (the `AuthKey_*.p8` text), `APPLE_API_KEY_ID`, `APPLE_API_ISSUER_ID`. With the certificate set, a missing API key fails the job.
- Test env: `MANTA_TEST_PG_URL`, `MANTA_TEST_MYSQL_URL` (and `MANTA_TEST_MYSQL_ENGINE` in drivers) enable `#[ignore]`d live-DB tests.

## Invariants & gotchas

- **Pinned runners.** Release jobs name exact images (`ubuntu-22.04`, `ubuntu-22.04-arm`, `macos-26`, `windows-2025`), never `*-latest`. Linux binaries run only on glibc >= the build host's; `ubuntu-latest` moving to 26.04 (glibc 2.43) shipped a v0.1.0 that would not start on Ubuntu 24.04. The `Check glibc floor` step (`max=2.35`) fails the job if that happens again. Raise `max` only on purpose, and update the glibc line in `README.md` and every `readme/README.*.md` with it.
- **Pinned actions.** Third-party actions are pinned by commit SHA with the tag in a comment. Bump the SHA and the comment together.
- **Hard-coded path.** `scripts/release.sh` and the `license guard` step in `release.yml` both point at `crates/manta-app/src/license/mod.rs` (`RELEASE_DATE`). If that file moves, `perl -i` on a missing file only warns (exit 0), so `release.sh` silently skips the bump, and the guard's `grep -oP ... "$f"` exits 2 under `set -euo pipefail`, failing tag builds. `CONTRIBUTING.md` cites the path too.
- The tag must equal the `manta-app` crate version, and `RELEASE_DATE` must be within ±7 days of the tag commit date.
- The `k1` public key in `update/manifest.rs` must match `UPDATE_SIGNING_KEY`. The publish step parses the first 32 `0x..` bytes after the `"k1"` literal, so keep that layout.
- `update-manifest.sh` requires exactly one file per asset pattern. A renamed artifact breaks publishing and the in-app updater's asset lookup. Change both together.
- Always pass `--locked` in CI. Commit `Cargo.lock` changes.
- Do not run a workspace-wide `cargo test` locally. It needs a lot of disk; test per crate.
- ci.yml ignores `**/*.md`, `docs/**`, `packaging/**` and `release.yml` changes. Packaging changes are only exercised by `release.yml` (main push or dispatch; macOS packaging on dispatch only).
- The release concurrency group cancels superseded main and dispatch dev builds, but never tag builds.
- Vendored crates are excluded from the workspace and tested separately. Every patch carries a `// MANTA:` comment and a row in `vendor/PATCHES.md`.
- The Windows binaries are unsigned. The macOS app is signed and notarized only on tag builds with the signing secrets set; otherwise it is ad-hoc signed and Gatekeeper blocks its first open from a browser download. The Linux AppImage needs `APPIMAGE_EXTRACT_AND_RUN=1` in CI (no FUSE).
- `nfpm.yaml` reads `ARCH` and `VERSION` from env. `contents.src` paths must be literal.

## Tests

- Per crate: `cargo test -p manta-core`, `-p manta-cli`, `-p manta-app`, `-p manta-drivers`, `-p manta-bridge`, `-p manta-terminal`.
- CI-equivalent: `cargo test --locked --lib --bins --tests -p manta-core -p manta-bridge -p manta-cli -p manta-drivers -p manta-terminal -p manta-app`, then `cargo test --locked --tests -p manta-e2e`.
- E2E: `crates/manta-e2e/tests/sqlite_agent_flow.rs` (`agent_flow_with_resumable_approval`). It starts a real `BridgeServer` with in-memory secrets and a SQLite DB, runs the CLI in-process via `manta_cli::run` on a blocking thread, and covers the approval and wait flow. It uses SQLite only (`default-features = false, features = ["sqlite"]`).
- Vendored (Linux): `cargo test --manifest-path vendor/xim-ctext/Cargo.toml` and `cargo test --manifest-path vendor/zed-xim/Cargo.toml --lib --features x11rb-client`.
- Lint (Linux in CI): `cargo clippy --locked -p manta-core -p manta-bridge -p manta-cli -p manta-drivers -p manta-terminal -p manta-app --all-targets`.
- Live DB tests: set `MANTA_TEST_PG_URL` / `MANTA_TEST_MYSQL_URL` and run with `-- --ignored`, e.g. `cargo test -p manta-app --test server_dashboard -- --ignored`.

## Common changes

- **New release artifact**: add the build step in `release.yml`, upload it in that job's `upload-artifact` paths, and add a key pattern in `update-manifest.sh` if the updater should offer it. Then teach `update/install.rs`/`stage.rs` the key (see `updater.md`).
- **New Linux runtime dependency**: add it to all three `overrides` blocks in `nfpm.yaml` (deb package name, rpm soname, arch package). Add any build dep to the apt lists in both workflows, to `README.md` and to every `readme/README.*.md`.
- **New engine feature**: add the feature to `manta-drivers/Cargo.toml` and include it in `default` if it should ship. CI builds the default features only.
- **Bump vendored crate**: follow the replay rule in `vendor/PATCHES.md`.
- **Cut a release candidate**: `scripts/release.sh 0.2.0-rc.1`, then push `main`, wait for CI, and push `v0.2.0-rc.1`. It publishes as a GitHub pre-release, which only the Beta update channel sees.
- **Dry-run packaging**: Actions, then Release, then Run workflow (`workflow_dispatch`). It builds all packages without publishing.
