# License

Manta Pro licensing. A user pastes an Ed25519-signed license key (`MANTA1-...`). The app checks it offline, then activates it against the billing server (`/v1/activate`). The server returns a signed, device-bound activation lease (`MANTAA1-...`). Key and lease are stored in the config dir. The lease is re-verified offline at every startup and re-validated online every 24h. Pro features are gated with `license::is_pro(cx)` and the Pro gate UI (badge, inline panel, modal). All HTTP goes through the system `curl`, with the JSON body sent over stdin.

## Key files

- `crates/manta-app/src/license/mod.rs`: token formats, sign/verify, `LicenseStatus`, `ProFeature`, file persistence, the `LicenseState` gpui global, apply-* state transitions, 24h revalidation predicate, manage URL builder. Unit tests.
- `crates/manta-app/src/license/device.rs`: stable hashed device id, device name, OS tag. Unit tests.
- `crates/manta-app/src/license/http.rs`: curl-stdin client for activate/validate/deactivate, maps server responses to typed outcomes, API base resolution. Tests against an in-process mock HTTP server.
- `crates/manta-app/src/views/pro_gate.rs`: `pro_badge`, `pro_gate_panel`, `ProGateModal`, `Shell::show_pro_gate` / `Shell::close_pro_gate`.
- `crates/manta-app/src/views/settings_page.rs`: License settings page. `SettingsPage::activate_license_key`, `SettingsPage::remove_license_key`, `SettingsPage::render_license_page`.
- `crates/manta-app/src/panes/mod.rs`: `Shell::schedule_license_validation` (24h timer), `Shell.pro_gate` field, modal render hook, gate call sites.
- `crates/manta-app/src/main.rs`: calls `manta_app::license::init(cx)` before the main window opens.
- `crates/manta-app/examples/license.rs`: offline CLI. `license keygen <out-dir>` and `license issue --private <path> --email <e> --id <order id> [--issued YYYY-MM-DD] [--years N]`.
- Gate call sites: `panes/explorer_pane.rs`, `panes/database_panel.rs`, `panes/workspace_pane.rs`, `views/history_drawer.rs`, `views/manta_bundle_dialog.rs`, `views/plus_menu.rs`, `views/tabular_grid.rs`.

## Core types & functions

`license/mod.rs`:
- `RELEASE_DATE`: build cut date, `"YYYY-MM-DD"`. `release_date()` parses it.
- `PUBLIC_KEY: Option<[u8; 32]>`: embedded Ed25519 verify key. `None` means the build cannot check keys.
- `BUY_URL`, `RENEW_URL` (Polar checkout links), `MANAGE_URL` (`https://billing.mantadb.dev/manage`).
- `LicensePayload` / `License`: key payload `{v, id, email, issued, updates_until}` and its parsed form.
- `ActivationLeasePayload` / `ActiveLicense`: lease payload `{v, activation_id, email, device_id, updates_until, max_devices, active_devices, checked_at}` and its parsed form.
- `LicenseError { Format, Signature, Version, NoPublicKey }`: its `Display` text is user-facing.
- `LicenseStatus { Free, Pro(ActiveLicense), Lapsed(ActiveLicense), Invalid(String) }`.
- `ProFeature { CompareSync, DataRewind, EncryptedExport, LinkedFolders, QueryInsights }`, with `title()` and `blurb()`.
- `generate_keypair`, `issue`, `verify_with`, `sign_lease`, `verify_lease_with`: token crypto. `issue` and `sign_lease` are server/CLI-side helpers.
- `status_from_local(public_key, key, lease, notice, current_device_id, release)`: pure startup status derivation.
- `license_path` / `activation_path` / `notice_path`, `load_key` / `save_key` / `remove_key`, `load_notice` / `save_notice` / `remove_notice`.
- `LicenseState { key, lease_token, status }`: the gpui `Global`.
- `init(cx)`, `is_pro(cx)`, `current(cx)`, `current_key(cx)`.
- `should_revalidate(status, now_unix_sec)`, with `REVALIDATE_INTERVAL_SECS = 86_400`.
- `manage_url_with_email(base, email)`, `manage_url_for(email)`.
- `apply_activated(key, lease_token, lease, cx)`, `apply_deactivated(cx)`, `apply_revoked(reason, cx)`: the only functions that mutate `LicenseState` and the files.

`license/device.rs`:
- `device_id() -> &'static str`: cached in a `OnceLock`.
- `hash_device_id(raw)`, `device_name()`, `device_os()` (`"macos"|"windows"|"linux"`).
- `load_or_create_fallback_id`, `sanitize_device_name`, `parse_reg_machine_guid`, `parse_ioreg_uuid`.

`license/http.rs`:
- `api_base()`, `resolve_api_base(runtime_env, compile_env)`.
- `request_activate(...) -> Result<(String, ActiveLicense), ActivateError>`.
- `ActivateError { LimitReached { message, active_devices, max_devices, manage_url }, Rejected(String), Network(String) }`.
- `request_validate(...) -> ValidateOutcome { Active { lease_token, lease }, RevokedOrDeactivated(String), TransientError(String) }`.
- `request_deactivate(base_url, key, activation_id, device_id) -> Result<(), String>`.
- Private helpers: `post_json`, `parse_verified_lease`.

## How it works

Token format (both kinds): `PREFIX + base64url_nopad(json) + "." + base64url_nopad(ed25519_sig(json))`. The key prefix is `MANTA1-`. The lease prefix is `MANTAA1-`. `decode_and_verify` strips all whitespace first, then verifies the signature, then parses the JSON. Dates must be exactly `YYYY-MM-DD` (10 ASCII chars). `v` must be `1`.

1. **Startup**: `main.rs` calls `license::init`. It reads `license.key`, `activation.token` and `license.notice`. It calls `device::device_id()` only when a lease exists and `PUBLIC_KEY` is `Some`. Then `status_from_local` decides the status:
   - No lease: key present gives `Invalid("Please re-activate ...")`. Only a notice gives `Invalid(notice)`. Nothing gives `Free`.
   - Lease present but no public key: `Invalid(NoPublicKey)`.
   - Lease `device_id` differs from the current device: `Invalid("This license file belongs to another device...")`.
   - Valid lease: `Pro` if `release_date() <= lease.updates_until`, else `Lapsed` (perpetual fallback: older builds stay Pro).
2. **Activate** (`SettingsPage::activate_license_key`): strip whitespace from the input. Verify the key offline with `verify_with`, which catches bad keys before any network call. Then call `request_activate` on the background executor with `device_id()`, `device_name()` and `device_os()`. On `Ok`, `apply_activated` writes both files, removes the notice, sets the global and calls `refresh_windows`. On `LimitReached`, the page shows the message and a manage link from `manage_url_with_email(manage_url, key_email)`. If the settings view is gone when the request finishes, the result is still applied, but only if `current_key` is unchanged from `prev_key`.
3. **Activate response handling** (`http.rs`): HTTP 200 needs JSON `{status:"active", lease}`. The lease must verify, and `lease.device_id` must equal the requested device id. For error codes:
   - 403 `device_limit_reached` gives `LimitReached`.
   - 403 `revoked`, 400 `invalid_key` and 400 `invalid_request` give `Rejected`.
   - Anything else, non-JSON bodies, and curl failures give `Network`.
   - A bad lease signature or wrong device gives `Rejected`. A malformed 200 body gives `Network`.
4. **24h validation** (`Shell::schedule_license_validation`, started from `Shell::new`): wait 5s, then loop. Each iteration checks `should_revalidate`: true for `Lapsed`; true for `Pro` when `now - checked_at >= 86_400`; false otherwise. If true, it calls `request_validate` with the key, lease `activation_id`, lease `device_id` and `device_name()`. Back on the main thread, it applies the result only if the current key and `activation_id` still match (`still_same`):
   - `Active`: `apply_activated` with the fresh lease. This updates `checked_at`, and it can move `Lapsed` to `Pro` if `updates_until` was extended.
   - `RevokedOrDeactivated(msg)`: `apply_revoked(msg)` deletes the key and lease and writes `license.notice`. Status becomes `Invalid(msg)`.
   - `TransientError`: log only, status unchanged.
   Then the loop sleeps 86_400s. The loop stops when the Shell entity is dropped.
5. **Offline behaviour**: there is no time-based grace expiry. The lease is verified offline from disk. Network failures, timeouts, 5xx, HTML captive portals and bad 200 bodies on validate all map to `TransientError`, which keeps Pro indefinitely. Only an explicit JSON 403/410 with `error` = `revoked` or `deactivated` downgrades Pro.
6. **Remove/deactivate** (`SettingsPage::remove_license_key`): for `Pro` or `Lapsed` with a key, call `request_deactivate` first. Then local state is cleared through `apply_deactivated`, gated by `should_clear` (same key and `activation_id`, or status `Invalid`). It is cleared whether or not the network call succeeded. If the network call failed, the page shows "couldn't reach billing.mantadb.dev" and a manage URL so the user can free the slot. For other statuses, `apply_deactivated` runs immediately without a network call.
7. **Gating**: code checks `license::is_pro(cx)`. Only `Pro` counts; `Lapsed` and `Invalid` are not Pro. Menu labels get a `· Pro` suffix or a `pro_badge`. Actions call `Shell::show_pro_gate(ProFeature::X, window, cx)` (modal). Tabs and dialogs render `pro_gate_panel(feature, on_enter_key, cx)` in place of the feature. `gate_body` shows "Renew" + `RENEW_URL` when status is `Lapsed`, otherwise "Buy Pro" + `BUY_URL`. It shows the `Invalid` message in danger color. "Enter license key" dispatches `OpenLicenseSettings`, unless the host passes `on_enter_key` (modal hosts that swallow that action, e.g. `manta_bundle_dialog.rs`).

## Persistence & config

- Files live under `dirs::config_dir()/manta/`:
  - `license.key`: raw `MANTA1-` key text.
  - `activation.token`: raw `MANTAA1-` lease.
  - `license.notice`: plain-text revocation reason. It keeps `Invalid` across restarts after `apply_revoked`.
  - `device.id`: fallback UUIDv4, used only when the OS machine id is unavailable.
- Readers trim the file contents; an empty file counts as absent.
- Write order: `apply_activated` writes the key first, then the lease. If the lease write fails, it rolls the key back. `apply_deactivated` removes the lease, then the key, then the notice, and fails on the first real I/O error. `NotFound` counts as success.
- Device id: `sha256("manta-device-v1:" + raw)` as 64 lowercase hex chars. Raw source by OS:
  - Windows: `reg query HKLM\SOFTWARE\Microsoft\Cryptography /v MachineGuid`.
  - macOS: `ioreg -rd1 -c IOPlatformExpertDevice` (`IOPlatformUUID`).
  - Linux: `/etc/machine-id`, then `/var/lib/dbus/machine-id`.
  - Fallback: `device.id`.
- Device name: control chars stripped, at most 64 chars, falls back to "<OS> device".
- Endpoints: POST `{api_base}/v1/activate`, `/v1/validate`, `/v1/deactivate`.
  - Default base: `https://billing.mantadb.dev`.
  - Timeouts: activate and deactivate 15s, validate 10s.
  - User-Agent: `Manta/{VERSION}`.
  - Request bodies: activate `{key, device_id, device_name, os, app_version}`; validate `{key, activation_id, device_id, device_name, app_version}`; deactivate `{key, activation_id, device_id}`.
  - Successful deactivate returns `{status:"deactivated"}`.
- Env var `MANTA_LICENSE_API_URL`:
  - Read at compile time through `option_env!` in all builds.
  - Read at runtime only in `debug_assertions` builds, where it takes precedence.
  - Values are trimmed, trailing `/` removed, and empty values ignored.

## Invariants & gotchas

- **Secrets never on argv.** `post_json` sends the JSON through `curl --data-binary @-` on stdin. Do not move the key into args, URL or headers; other processes can read argv. Errors show only `host(url)`, never the full request.
- curl is resolved with `system_tool("curl")` and spawned with `update::fetch::command` (shared with the updater). The HTTP status is parsed from the `-w "\n%{http_code}"` trailer and must be in 100..=599.
- Signature verification must happen before JSON parsing, so untrusted JSON never reaches serde. A test asserts this.
- Every server lease is re-verified client-side with `PUBLIC_KEY`, and its `device_id` must match. Never trust the server's `status` field alone.
- **manage_url scheme hardening**: the server-provided `manage_url` in `LimitReached` is accepted only if it starts with `https://` (or `http://` in debug builds). Otherwise it falls back to `MANAGE_URL`. It is passed to `cx.open_url`, so never relax this: it blocks `file:`, `javascript:` and custom schemes. `manage_url_with_email` does not append `email` if the query already has an `email` param. It percent-encodes the email with `NON_ALPHANUMERIC`.
- Only JSON 403/410 with `error` in {`revoked`, `deactivated`} may downgrade Pro during validation. Do not map 5xx, HTML or parse failures to revocation.
- Async results must re-check that the key and `activation_id` are unchanged before applying (`still_same`, `should_clear`, `prev_key`). The user may have changed the license mid-request.
- `apply_activated` re-checks `lease.device_id == device::device_id()`. `device_id()` is cached for the process lifetime, and on first call it may spawn `reg` or `ioreg`. Keep the call off the UI thread where possible: `init` only calls it when a lease exists.
- `is_pro` returns false when the `LicenseState` global is missing (before `init`). `current()` returns `Free` in that case.
- `scripts/release.sh` (perl bump of `RELEASE_DATE`) and the `license guard` in `.github/workflows/release.yml` hard-code the path `crates/manta-app/src/license/mod.rs`. Moving or renaming that file breaks releases: `perl -i` only warns on a missing file, and the guard fails. Update both, plus `CONTRIBUTING.md`.
- `RELEASE_DATE` must be bumped per release. It decides `Pro` vs `Lapsed` against `updates_until`. `embedded_release_date_parses` guards the format.
- Lease/key JSON field order and encoding must match the TypeScript server. `cross_repo_vector_matches_ts_format` pins exact tokens. Do not reorder struct fields in `LicensePayload` or `ActivationLeasePayload`.
- `LicenseError` `Display` strings and the `Invalid(...)` messages are shown verbatim in the UI and asserted in tests.
- State changes must go through `apply_*`. They call `cx.refresh_windows()` so gated UI re-renders.
- `show_pro_gate` is a no-op if another modal is open (`has_modal_open`). It restores the previous focus on close.

## Tests

- Unit tests in `#[cfg(test)] mod tests` in `license/mod.rs`, `license/device.rs` and `license/http.rs`.
- The `http.rs` tests start a tokio mock HTTP/1.1 server on `127.0.0.1:0`. They need a real `curl` on PATH. They cover stdin JSON body capture, bad-signature and wrong-device leases, device limit, unsafe manage_url schemes, revoked/invalid, HTML 500 and connection-refused errors, validate active/deactivated/revoked, captive portal, and deactivate.
- Run: `cargo test -p manta-app license::` (all), or `cargo test -p manta-app license::http`, `license::device`.

## Common changes

- **Gate a new feature behind Pro**:
  1. Add a variant to `ProFeature`, with `title()` and `blurb()` arms.
  2. At the action entry, use `if !manta_app::license::is_pro(cx) { self.show_pro_gate(ProFeature::X, window, cx); return; }` (in `Shell`).
  3. In a tab or panel, render `pro_gate_panel(ProFeature::X, None, cx)` instead of the feature.
  4. In menus, add `pro_badge(cx)` or a `· Pro` label suffix.
  5. If the feature runs at startup, also guard it with `is_pro` (see `sync_linked_connection_folders_on_startup`).
- **New server error code on activate**: add a `(status, Some("code"))` arm in `request_activate`. Pick `Rejected` (user must act) or `Network` (retryable). Add a mock-server test.
- **Change the validation interval**: `REVALIDATE_INTERVAL_SECS` in `mod.rs`. Also change the `86_400` sleep in `Shell::schedule_license_validation`; it is a separate literal.
- **Point at a staging server**: set `MANTA_LICENSE_API_URL` at build time, or at runtime in a debug build.
- **Rotate the signing key**: run `cargo run -p manta-app --example license -- keygen <dir>`, then replace `PUBLIC_KEY`. Existing keys and leases stop verifying and become `Invalid`.
- **New release**: bump `RELEASE_DATE`.
