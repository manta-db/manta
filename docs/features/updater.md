# Updater

In-app self-update for release builds. The app fetches an Ed25519-signed `manifest.json` from GitHub Releases (Stable or Beta channel), compares versions, detects how this copy was installed, downloads the matching asset with size and SHA-256 checks, then either stages it beside the install and swaps it in on restart or quit, runs the Windows Inno Setup installer silently after exit, or hands a Linux package or a non-writable macOS dmg to the user. All network and archive work shells out to system tools (`curl`, `tar`, `hdiutil`/`ditto`, PowerShell, `sh`). No HTTP crate is used.

## Key files
- `crates/manta-app/src/update/mod.rs`: declares submodules `apply`, `fetch`, `install`, `manifest`, `model`, `stage`, `version`.
- `crates/manta-app/src/update/version.rs`: `VERSION`, release-build gate, semver-lite compare.
- `crates/manta-app/src/update/manifest.rs`: manifest types, built-in public keys, signature verify, `sha256_hex`.
- `crates/manta-app/src/update/fetch.rs`: `Channel`, repo, curl wrappers, beta release picking, `find_offer`. `command` and `system_tool` are also used by `license/http.rs` and `license/device.rs`.
- `crates/manta-app/src/update/install.rs`: `InstallKind`/`PackageManager` detection, asset key mapping, package-manager command text.
- `crates/manta-app/src/update/stage.rs`: download, unpack into `<root>.new`, receipt, `swap`, cleanup.
- `crates/manta-app/src/update/apply.rs`: `Prepared`, `prepare`, `install_now`, `install_on_quit`, relaunch and installer scripts, relaunch guard.
- `crates/manta-app/src/update/model.rs`: pure UI state (`UpdateModel`, `Phase`), `effective_channel`.
- `crates/manta-app/src/views/update_card.rs`: bottom-right card (`card_copy`, `render`). Lives in the bin crate and uses `crate::panes::Shell`.
- `crates/manta-app/src/panes/mod.rs`: orchestration on `Shell`. Covers `start_update_checks`, `check_for_updates`, `start_update_download`, `update_card_primary`, `restart_to_update`, `do_restart_to_update`, `install_update_on_quit`, `sync_update_status_to_settings`, `update_stage_root`, `fake_updates`, and `SettingsEvent::Update*` handling.
- `crates/manta-app/src/main.rs`: `--version` output (`manta-app <VERSION>`) and `after_update_relaunch`.
- `crates/manta-app/src/ui/prefs.rs`: `UpdatePrefs { auto_check, channel }` in `ui.json`.
- `crates/manta-app/src/settings_state.rs`: `UpdateStatusLine`, `status_text` for Settings > Updates.
- `crates/manta-app/src/views/settings_page.rs`: channel and auto-check controls. Uses `effective_channel` and `Channel`.
- `scripts/update-manifest.sh`: builds `manifest.json` from release assets.
- `.github/workflows/release.yml`: sets `MANTA_RELEASE`, runs the key placeholder guard, signs the manifest, verifies it against `k1`.
- `crates/manta-app/tests/fixtures/update/manifest.json` and `manifest.json.sig`: signed by a throwaway test key.

## Core types & functions
- `version::VERSION`: `env!("CARGO_PKG_VERSION")`.
- `version::is_release_build()`: true only if compiled with `MANTA_RELEASE=1`.
- `version::display_version()`: returns `VERSION`, or `VERSION-dev` outside release builds.
- `version::newer(a, b)`: strict `a > b` on `MAJOR.MINOR.PATCH[-rc.N]`. Strips a leading `v`. A release sorts after all its rcs. An unknown pre-release tag ranks as rc.0.
- `manifest::Manifest { version, prerelease, released, key, assets: BTreeMap<String, Asset> }`, `Asset { name, sha256, size }`.
- `manifest::UPDATE_KEYS`: `[("k1", ..), ("k2", ..)]`. `k1` is active. `k2` is an offline spare.
- `manifest::verify(bytes, sig, keys)`: reads `key` from the JSON, finds the public key, verifies raw Ed25519 (`ring`) over the exact bytes, then parses. Errors: `"unknown signing key"`, `"bad signature"`, `"bad manifest: .."`.
- `fetch::Channel { Stable, Beta }`: serde-serialized into prefs.
- `fetch::repo()`: compile-time `MANTA_UPDATE_REPO`, default `manta-db/manta`.
- `fetch::system_tool(name)`: on Windows, an absolute `%SystemRoot%\System32\<name>.exe`. Elsewhere, the bare name.
- `fetch::command(program)`: null stdin, `CREATE_NO_WINDOW` on Windows.
- `fetch::curl_args(url, out, max_time)`: `-fsSL --max-time N -A Manta/<VERSION> [-o out] url`.
- `fetch::fetch_text(url)`: curl with 30 s timeout. Adds the GitHub JSON Accept header for `api.github.com`.
- `fetch::pick_beta(json)`: highest-version release, rc or final, that has both `manifest.json` and `manifest.json.sig` assets.
- `fetch::find_offer(channel, running)`: blocking. Fetch, verify, return `Some` only if strictly newer.
- `install::InstallKind`: `WindowsInstaller{dir}`, `WindowsPortable{dir}`, `MacBundle{bundle}`, `LinuxTarball{dir}`, `AppImage{file}`, `LinuxPackage{manager}`, `Source`.
- `install::PackageManager`: `Apt`, `Dnf`, `Zypper`, `Pacman`.
- `install::classify(&Probe, os)`: pure classifier. `install::detect()` builds a `Probe` from the environment, then fills `LinuxPackage.manager` via `detect_manager`.
- `install::asset_key(os, arch, kind)`: manifest asset key, or `None` (`Source`, unknown package manager, OS mismatch).
- `install::package_command(mgr, file)`: `sudo apt install` / `sudo dnf install` / `sudo zypper install` / `sudo pacman -U`. Single-quotes a path that contains spaces.
- `stage::updates_dir()`: `dirs::cache_dir()/manta/updates`, falling back to the temp dir.
- `stage::asset_url(version, asset)`: `https://github.com/<repo>/releases/download/v<version>/<name>`.
- `stage::download(url, asset, dest, received)`: curl with 1800 s timeout. Polls the file size into `received` every 250 ms. Checks size and SHA-256 and deletes the file on mismatch (`"the download is damaged (checksum mismatch)"`).
- `stage::beside(root, suffix)`: `<root>.<suffix>`. Adds `.noindex` on macOS.
- `stage::exe_in(root, kind)`: the executable inside a root (bundle `Contents/MacOS/manta-app`, AppImage file, else `manta-app[.exe]`).
- `stage::version_of(exe)`: runs `<exe> --version` and strips `manta-app `.
- `stage::stage_archive` / `stage_archive_with`: unpack into `<root>.new`, check the version, then write the receipt `<root>.new.json`.
- `stage::staged_version` / `staged_version_with`: returns the verified staged version. Deletes an invalid stage.
- `stage::swap(root)`: `root` becomes `<root>.old`, then `<root>.new` becomes `root`. Rolls back on failure. Removes the receipt.
- `stage::cleanup_after_update(root)` deletes `<root>.old` and the downloads. `stage::cleanup_downloads()` deletes `updates_dir()`.
- `apply::Prepared`: `Swap{root, relaunch, bundle}`, `Installer{setup, dir}`, `Manual{file, command}`.
- `apply::prepare(kind, m, received)` / `prepare_with(.., os, arch, version_of)`: blocking. Downloads and stages per kind.
- `apply::install_now(p, version)`: swap then relaunch, or start the installer. `Err("in use")` when the swap fails. `Manual` returns `Err`.
- `apply::install_on_quit(p)`: swap only, no relaunch, for `Swap`.
- `apply::spawn_relaunch`, `relaunch_script`, `run_installer_after_exit`, `installer_args`, `folder_writable`.
- `apply::EXPECTED_ENV` (`MANTA_UPDATE_EXPECTED`), `apply::SKIP_THIS_SESSION`, `apply::skip_after_relaunch(expected, running)`.
- `model::effective_channel(saved, running)`: returns `(Channel, save?)`. With nothing saved, an rc build (version contains `-`) gets Beta, which is then saved. Otherwise Stable.
- `model::Phase`: `Idle`, `Checking`, `UpToDate`, `Available`, `Downloading`, `Ready`, `Manual`, `Blocked`, `Error{message, m}`.
- `model::UpdateModel { phase, hidden, last_checked, last_error, disabled }`. Methods: `checked`, `dismiss`, `percent`, `card_visible`, `chip_label`.

## How it works
1. Startup (`main.rs`). `--version` prints `manta-app <VERSION>` and exits. `stage::version_of` depends on this output. Next, `after_update_relaunch` reads and removes `MANTA_UPDATE_EXPECTED`. If that value differs from `VERSION`, it sets `SKIP_THIS_SESSION`. On Windows it also `chdir`s to home when the cwd is inside the install folder, because a cwd folder cannot be renamed.
2. `Shell::start_update_checks`. Updates are disabled unless `is_release_build()`, `!SKIP_THIS_SESSION`, and this window holds the workspace lock (`services.workspace.is_ok()`). Then `install::detect()` runs on a background thread. For swap kinds it runs `cleanup_after_update(stage_root)`. For `WindowsInstaller` it runs `cleanup_downloads()`. If `asset_key` is `None`, updates are disabled. `effective_channel` may persist Beta. The first check runs after 5 s, then every 6 h if `prefs.updates.auto_check`.
3. `check_for_updates(manual)` runs `find_offer` off the UI thread. Stable fetches `https://github.com/<repo>/releases/latest/download/manifest.json` and `.sig`. Beta fetches `https://api.github.com/repos/<repo>/releases?per_page=10`, then `pick_beta`. If the phase was `Idle` (first check) and a verified stage on disk matches the offered version, `prepare` reuses the stage and the phase becomes `Ready` without a download. `UpdateModel::checked` applies the result.
4. The user clicks the card's primary button (`update_card_primary`), which calls `start_update_download`. The phase becomes `Downloading`. `prepare` runs in the background, and an `AtomicU64` is copied into the phase every 250 ms (guarded by `update_download_gen`). `prepare_with` resolves `asset_key` and the manifest asset, then branches:
   - `WindowsInstaller`: the setup goes to `updates_dir()`, giving `Prepared::Installer`.
   - `LinuxPackage`: the file goes to the Downloads dir (else home, else temp), giving `Prepared::Manual` with a `package_command` when the manager is known.
   - `MacBundle` whose parent folder is not writable: the dmg goes to `updates_dir()`, giving `Manual{command: None}`.
   - `WindowsPortable`, `LinuxTarball`, writable `MacBundle`, `AppImage`: the stage is reused if `staged_version` matches. Otherwise the asset is downloaded to `updates_dir()` and `stage_archive` runs. Result: `Prepared::Swap`.
   - `fetch_asset` skips the download if `dest` already has the right size and SHA-256.
5. Unpacking (`stage::unpack`). AppImage is copied to `<root>.new` with mode 0755. `.dmg` is attached with `hdiutil` (`-nobrowse -readonly`), `Manta.app` is copied with `ditto`, then the image is detached. `.tar.gz`/`.zip` are extracted with `tar -xf` into `<root>.staging`, which must contain exactly one top-level dir; that dir is renamed to `<root>.new`. Then `version_of(exe_in(new))` must equal the manifest version before the receipt is written.
6. Restart (`restart_to_update`). If agents are working, a query is running, or approvals are pending, a confirm dialog shows first. `do_restart_to_update` saves the workspace, stops agents and CLI tabs (they go to `asleep`), and calls `install_now` on the next tick:
   - `Swap`: `swap(root)`, then a detached waiter waits for the PID to exit and reopens the app. Windows uses PowerShell `Wait-Process; Start-Process`. Unix uses `sh -c 'while kill -0 ..; exec "$1"'`. A mac bundle uses `open --env MANTA_UPDATE_EXPECTED=<v> <bundle>`. `EXPECTED_ENV` is set on the waiter. A relaunch failure is only logged.
   - `Installer`: PowerShell waits for the PID, then `Start-Process setup -ArgumentList /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH=1 /DIR="<dir>"`.
   - On `Ok` the app quits. `"in use"` gives `Phase::Blocked` (Try Again). Any other error gives `Phase::Error{m: Some}`.
7. Quit with `Phase::Ready(Swap)`: `install_update_on_quit` swaps without relaunching and sets the phase to `Idle`.
8. The next start removes `<root>.old` and the downloads (step 2), unless `SKIP_THIS_SESSION` is set.

## Persistence & config
- Prefs: `dirs::config_dir()/manta/ui.json`, key `updates`: `{ "auto_check": bool (default true), "channel": "Stable" | "Beta" | null }`.
- Staged files sit beside the install root: `<root>.new`, `<root>.new.json` (`{"version":"x.y.z"}`), `<root>.staging` (temporary), `<root>.old`. All get a `.noindex` suffix on macOS. Roots per kind come from `update_stage_root`: the dir, the bundle, or the AppImage file.
- Downloads: `dirs::cache_dir()/manta/updates/<asset.name>`. Linux packages go to the Downloads dir instead.
- Compile-time env: `MANTA_RELEASE=1` (set by `release.yml` on `refs/tags/v*`), `MANTA_UPDATE_REPO`.
- Runtime env: `MANTA_UPDATE_EXPECTED` (set by the relaunch waiter and the installer, removed at startup), `MANTA_UPDATE_FAKE=1` (debug builds only: offers v9.9.9 offline, and the download fails with "fake update"), `APPIMAGE`, `XDG_DATA_HOME`, `SystemRoot`.
- Manifest asset keys (`scripts/update-manifest.sh` must match `install::asset_key`): `windows-x86_64-setup`, `windows-x86_64-portable`, `macos-arm64`, `macos-x86_64`, `linux-x86_64-tar`, `linux-x86_64-appimage`, `linux-amd64-deb`, `linux-x86_64-rpm`, `linux-x86_64-arch`, and the aarch64 set `linux-aarch64-tar`, `linux-aarch64-appimage`, `linux-arm64-deb`, `linux-aarch64-rpm`, `linux-aarch64-arch`.
- Signing (`release.yml`, step "Sign update manifest"): secret `UPDATE_SIGNING_KEY` (PEM private key) is used with `openssl pkeyutl -sign -rawin` and produces `manifest.json.sig` (raw 64-byte Ed25519). The workflow extracts `k1` bytes from `manifest.rs` with a regex and verifies the signature, failing the release on a mismatch. A tag containing `-` gives `prerelease: true` and a GitHub prerelease. The "update key guard" step fails if `UPDATE_KEY_PLACEHOLDER` appears in `manifest.rs`.

## Invariants & gotchas
- The signature covers the exact downloaded bytes. Never re-serialize the manifest before verifying. `verify` reads `key` from the unverified JSON only to choose among built-in keys.
- Only keys compiled into `UPDATE_KEYS` are trusted. Rotation: ship a build that has the new key first. The CI check reads the bytes after the literal `"k1"`, so keep that layout (`0x..` hex bytes).
- Asset integrity comes from the size and SHA-256 in the signed manifest. Download URLs are built from `repo()` and `asset.name`, and the manifest URL is not trusted for them.
- `--version` output format `manta-app <ver>` is a contract. `version_of` uses it to validate stages, so changing `main.rs` output breaks every stage.
- The receipt is written only after the version check. A stage without a receipt or with a version mismatch is deleted by `staged_version_with`.
- `swap` must keep the rollback: if the second rename fails, the old copy is put back.
- Windows paths: `classify` strips `\\?\` because Inno `/DIR=` and `Start-Process` reject it. `installer_args` deliberately omits `/ALLUSERS` and `/CURRENTUSER`, so Inno reuses the previous mode. PowerShell strings go through `ps_quote` (doubled `'`).
- Any exe path containing a `target` component is classified `Source`, which never updates. On Linux `/usr/bin/manta-app` means `LinuxPackage`. Detection uses `dpkg -S`, `rpm -qf` (Zypper if `/etc/os-release` mentions opensuse), and `pacman -Qo`. Tarball detection requires `$XDG_DATA_HOME/manta`, which matches `packaging/install.sh`. `WindowsInstaller` requires `unins000.exe` next to the exe. `install.ps1` runs the Inno setup into `%LOCALAPPDATA%\Programs\Manta`.
- macOS needs a writable bundle parent for a swap. Otherwise the user opens the dmg manually.
- Background check errors are silent. Only a manual check sets `last_error` or an `Error` card. `checked` never replaces `Downloading`/`Ready`/`Manual`/`Blocked`/`Error{m: Some}`. Re-offering the same version keeps a hidden card hidden.
- A relaunch that comes up as another version sets `SKIP_THIS_SESSION`. That session does no checks and skips cleanup, so `<root>.old` survives for recovery. Remove `EXPECTED_ENV` before threads start, so child terminals and agents do not inherit it.
- `find_offer`, `prepare`, `detect`, `version_of` block. Call them only from the background executor.
- A second window (no workspace lock) never checks or restarts.
- The test fixture manifest uses old asset keys (`windows-x86_64-installer`, `linux-x86_64-tarball`). It only exercises signature checks, not `asset_key`.

## Tests
- Unit tests sit in each `update/*.rs` (`#[cfg(test)]`). Other tests: `views/update_card.rs` (`card_copy_matches_spec` etc.), `settings_state.rs` (`status_text`), `ui/prefs.rs` (channel serde).
- Run: `cargo test -p manta-app update::`. For the card and status text: `cargo test -p manta-app update_card` and `cargo test -p manta-app status_text`.
- Some `install.rs` tests are `#[cfg(windows)]`. Stage tests need a system `tar`. Download tests use `file://` URLs through curl.
- The fixture signature was made with a throwaway key whose private half was discarded. Changing `fixtures/update/manifest.json` breaks `good_signature_parses` unless it is re-signed with a new test key and `TEST_KEY` is updated.
- Manual UI test: a debug build with `MANTA_UPDATE_FAKE=1`.

## Common changes
- New platform or asset: add the pattern in `scripts/update-manifest.sh`, the arm in `install::asset_key` plus its test case, and if needed `InstallKind`/`classify`, `stage::exe_in`, `update_stage_root`, and the `prepare_with` branch.
- New package manager: add a `PackageManager` variant, the `detect_manager` probe, `asset_key`, `package_command`, and tests.
- Rotate the signing key: put the new public key in `UPDATE_KEYS` (spare `k2`) and release that build. Then switch `"key"` in `update-manifest.sh`, the `UPDATE_SIGNING_KEY` secret, and the CI verify step (it currently hard-codes `k1`).
- Change the check cadence: edit the `Duration`s in `Shell::start_update_checks` (5 s initial, 6 h loop).
- Change card text or buttons: `update_card::card_copy` and its spec test. Change button actions: `Shell::update_card_primary`.
- New phase: add it to `model::Phase`, then update `offer_showing`, `chip_label`, `card_copy`, `update_card_primary`, and `sync_update_status_to_settings`.
