# Coding agents

Manta launches CLI/TUI coding agents inside embedded terminals ("agent tabs"). Each tab is bound to one worktree (`connection_id`, `database`). The launch:
- issues a bridge session token,
- writes a private session bundle (skill text, `mcp.json`, optional Claude settings),
- injects instructions and MCP config through each agent's own flags or env, without touching the user's repo or config,
- spawns the process on a PTY.

Supporting features: binary detection, permission presets, isolated per-provider accounts with background sign-in, provider session resume across restarts, usage/rate-limit telemetry, and a status tracker fed by hooks and terminal titles.

## Key files

- `crates/manta-core/src/agent.rs` — `BuiltInAgent`, `AgentId`, `AgentPermissionMode`, `permission_launch_effect`, `user_overrides_permission`, `builtin_command_preview`, `BuiltInAgentOverride`, `CustomAgentProfile`, `SessionBundle`, `AgentLaunchContext`, `AgentLaunchSpec`, `AgentRegistry`, `build_custom_profile_launch`.
- `crates/manta-core/src/agent_detect.rs` — `AgentSearchEnv` (PATH enrichment, `find_binary`), `parse_command_line`, `wrap_windows_batch_command`, `is_windows_batch_shim`.
- `crates/manta-core/src/agent_resume.rs` — `ProviderSession`, `SessionStart`, `AgentSessionRecord`, `fresh_session`, `session_args`, `codex_thread_id`, `claude_conversation_exists`, `stale_session_files`.
- `crates/manta-core/src/agent_account.rs` — `SYSTEM_ACCOUNT_ID`, `ManagedAccount`, `supports_multi_account`, `isolation_env_for_dir`, `resolve_account_env`, `system_provider_dir`, `resolve_provider_accounts`, `read_local_account_metadata`.
- `crates/manta-core/src/agent_usage.rs` — `UsageWindow`, `UsageStatus`, `AccountUsageSnapshot`, `collect_account_usage`, the agy/Codex/Claude collectors, Claude statusLine cache.
- `crates/manta-core/src/skill.rs` — `MANTA_SKILL_MD`, `render_skill`.
- `crates/manta-core/src/codex_notify.rs` — `UserNotify`, `parse_codex_notify`, `codex_config_path`.
- `crates/manta-app/src/agent.rs` — `AgentBinaryCache`, `AgentLaunchRequest` (`resume`, `session_record`), `launch_agent`, `LaunchedAgent`, `note_reported_session`, `numbered_agent_labels`, `manta_cli_present`.
- `crates/manta-app/src/agent_status.rs` — `AgentState`, `Reported`, `HookCoverage`, `StatusTracker`, `strip_status_mark`, `footer_says_working`.
- `crates/manta-app/src/account_login.rs` — `login_command`, `LoginRun`, `parse_codex_login_url`, `is_claude_local_sign_in_link`.
- `crates/manta-app/src/usage_state.rs` — `UsageStore`, formatting and meter-tone helpers.
- `crates/manta-app/src/views/agent_tab.rs` — `AgentTab`, `AgentStatus`, `hook_coverage`, `style_terminal`.
- `crates/manta-app/src/views/usage_bar.rs` — `render_status_meters`, `render_usage_popover`.
- `crates/manta-app/src/panes/mod.rs` — `Shell::launch_agent`, `open_agent_tab`, `agent_exited`, `revoke`, usage refresh, `sweep_session_files`.
- `crates/manta-app/src/ui/prefs.rs` — `AiAgentPrefs` (in `ui.json`).
- `crates/manta-terminal/src/pty.rs` — `PtySession`, `PtyEvent`, `TerminalSnapshot`.
- `crates/manta-terminal/src/view.rs` — `TerminalView` and events `TerminalTitleChanged`, `TerminalFooterChanged`, `TerminalInput`.
- `crates/manta-terminal/src/colors.rs` — ANSI/256/truecolor palette resolution.

## Core types & functions

- `BuiltInAgent` (10): `ClaudeCode`, `Codex`, `GeminiCli`, `OpenCode`, `Antigravity`, `CursorAgent`, `Aider`, `Goose`, `Devin`, `Pi`. Has `slug()`, `display_name()` and `default_binary()` (`claude`, `codex`, `gemini`, `opencode`, `agy`, `cursor-agent`, `aider`, `goose`, `devin`, `pi`).
- `AgentId::{BuiltIn, CustomProfile(uuid), AdHocCustom}`.
- `AgentPermissionMode::{AgentDefault, Ask, ApproveForMe, FullAccess}` — the agent's own tool-permission preset. It is separate from DB `AccessMode`. `permission_launch_effect(agent, mode)` maps it to args, env, or an OpenCode `permission` JSON.
- `AgentRegistry::detect_builtin(agent, override, search)` — falls back to `antigravity` for Antigravity.
- `AgentRegistry::build_builtin_launch(agent, ctx)`, `build_ad_hoc_launch(ctx)` — each returns `(AgentLaunchSpec, SessionBundle)`. `build_custom_profile_launch(profile, ctx)` does the same for saved profiles.
- `SessionBundle::prepare(ctx)`, `cleanup_dir(dir)`, `sweep_stale(data_dir)`.
- `AgentLaunchSpec { program, args, cwd, env }` — consumed by `PtySession::spawn`.
- `StatusTracker::{new, on_title, on_screen_working, on_hook, on_user_input, on_exit, set_approval_pending, set_looked, tick, state}`.
- `AgentState` rank: `NeedsYou > Done > Working > Idle > Exited`.
- `collect_account_usage(provider, account_id, account_dir, binary, isolation_env, data_dir, now)`.

## How it works

### Detection

- `AgentBinaryCache::from_process_env` (fast, at startup) runs first.
- `AgentBinaryCache::probe_full` runs later on `spawn_blocking`. It merges the Unix login-shell `PATH` (capped at 1500 ms) and well-known install dirs.
- `find_binary` follows the platform rules: on Windows, `PATHEXT` order `.exe > .cmd > .bat > .com`; on Unix, the exec bit.
- `plus_agent_items` builds the "+" menu: enabled built-ins, then enabled custom profiles, with the installed default agent moved to the top.

### Launch

1. `Shell::launch_agent` (panes) builds `AgentLaunchRequest::new(id, conn, db, data_dir, cli_bin_dir)`. For a built-in it fills `builtin_override`, `permission_mode` (per-agent override, else global), `account_env`/`account_id` (the active account), and `session = fresh_session(..)`. The launch runs on the tokio runtime.
2. `manta_app::agent::launch_agent` issues the token, builds `AgentLaunchContext`, and calls the registry builder.
3. `SessionBundle::prepare` creates `<data_dir>/sessions/<sanitized agent_session_id>/` (`0700`). It writes `MANTA_SKILL.md`, `AGENTS.md` and `CLAUDE.md`, all the same `render_skill(engine, db, access_mode)` text. If the CLI exists, it also writes `mcp.json`. Files are `0600`.
4. `launch_env` sets the environment:
   - `MANTA_SOCKET`, `MANTA_TOKEN`, `MANTA_CONNECTION`, `MANTA_DATABASE`, `MANTA_ENGINE`, `MANTA_MODE`, `MANTA_SKILL_FILE`, optionally `MANTA_MCP_CONFIG`.
   - `PATH`: the CLI dir and the agent binary dir in front.
   - On Windows also `ORIGINAL_PATH`, kept equal to `PATH` for Git Bash.
   - Account env vars, except reserved `MANTA_*`, `PATH` and `ORIGINAL_PATH`.
5. Per-agent injection in `build_builtin_launch`:
   - **Claude Code:**
     - `--append-system-prompt-file <skill>` and `--mcp-config <mcp.json>`.
     - If the CLI exists: `--settings <session>/claude-settings.json`. That file holds a `statusLine` command (`manta claude-statusline --cache <usage_cache>`) and hooks: `UserPromptSubmit`/`PreToolUse`/`PostToolUse` run `manta agent-status working`; `Notification[permission_prompt]` runs `needs-you`; `Stop` runs `idle`.
   - **Codex:**
     - `-c developer_instructions=<skill TOML string>`.
     - If the CLI exists: `-c mcp_servers.manta.{command,args,env.MANTA_SOCKET,env.MANTA_TOKEN}` and `-c notify=[manta, agent-status, idle, --then, <user notify argv>]`.
   - **Gemini CLI:** `GEMINI_SYSTEM_MD=<skill>` and (when the CLI exists) `GEMINI_CLI_SYSTEM_DEFAULTS_PATH=<mcp.json>`.
   - **OpenCode:** `OPENCODE_CONFIG_CONTENT` JSON with `instructions`, `mcp.manta` (local command) and the optional `permission`.
   - **Antigravity:** `--add-dir <session dir>` plus (when the CLI exists) a session-scoped workspace plugin at `<session dir>/.agents/plugins/manta/{plugin.json,mcp_config.json,hooks.json}`. `hooks.json` wires `SessionStart` (`idle`), `PreInvocation` (`working`), and `Stop` (`idle`) to `manta agent-status <state> --stdin-json`, which reads `conversationId` from stdin and writes `{}` on stdout.
   - **Aider:** `--read <skill>`.
   - **Pi:** `--append-system-prompt <skill>`.
   - **Cursor Agent, Goose, Devin:** env only. Users can put `{{skill_file}}`/`{{mcp_config}}` in `extra_args`.
6. Arg order:
   1. Agent-specific args.
   2. Permission args, unless `user_overrides_permission` finds a permission flag in `extra_args`.
   3. Session args (`session_args`). These are skipped for Claude if the user passed `--continue/-c/--resume/-r/--session-id`.
   4. `extra_args`, expanded with `{{skill_file}}`, `{{mcp_config}}`, `{{session_dir}}`, `{{database}}` and `{{engine}}`.
   5. On Windows, `.cmd`/`.bat` shims are wrapped by `wrap_windows_batch_command`: `cmd.exe /d /s /c`, or PowerShell via `MANTA_WIN_BIN`/`MANTA_WIN_ARGS` for multi-line args.
7. Working directory (`working_dir`): first the restored `cwd`; else `connection.project_repo_path`; else `<data_dir>/workspaces/<conn>/<db>` (created on demand).
8. `Shell::open_agent_tab` runs `PtySession::spawn(spec, cols, rows)` and wraps it in a `TerminalView`. It creates the `AgentTab` with `StatusTracker::new(hook_coverage(id, status_hooks))` and `record = request.session_record(cwd)`. On spawn failure it revokes the token and removes the bundle.
9. Exit and close: `agent_exited` sets `exit` and `tracker.on_exit`, revokes the token and deletes the session dir. The tab stays open until the user closes it.

### Resume across restarts

- `AgentSessionRecord { agent, custom_command, account, provider_session, cwd }` is saved in `workspace.json` as `SavedTabKind::Agent`. A restored tab is `Wake::Agent(rec)` until the user opens it.
- `fresh_session`:
  - Claude: Manta picks a UUID and passes `--session-id <id>`.
  - Pi: Manta picks `<data_dir>/agent-sessions/<id>.jsonl` and passes `--session <path>`.
  - Others: `None`.
- `AgentLaunchRequest::resume`:
  - If the saved account no longer exists, start fresh with a notice.
  - Claude: `--resume <id>` only if `claude_conversation_exists(config_dir, id)`. The config dir is the account's `CLAUDE_CONFIG_DIR`, else the app's `CLAUDE_CONFIG_DIR` env, else `~/.claude`. Otherwise start fresh with the same id.
  - Codex: `resume <id>`. The id comes from the `notify` payload `thread-id` via `codex_thread_id` -> `ReportedStatus` hook -> `note_reported_session`; it must be a UUID.
  - Antigravity: `--resume <id>`. The id comes from the plugin hook stdin JSON `conversationId` via `antigravity_conversation_id` -> `ReportedStatus` hook -> `note_reported_session` (UUID only). Skipped (starting fresh with a notice) if `~/.gemini/antigravity-cli/conversations/` exists and `<id>.db` is absent, or if the user passed `--resume`/`-r`/`--conversation`/`--continue`/`-c` in `extra_args`.
  - Custom and ad-hoc agents cannot resume.
- `session_args` returns nothing if the id or value starts with `-` (flag injection guard).
- `sweep_session_files` deletes Pi session files not referenced by a restored tab and older than 7 days.

### Status

- `manta agent-status` hook -> bridge `AgentStatus` -> `UiEvent::AgentStatus` -> `StatusTracker::on_hook`.
- `HookCoverage`:
  - `CLAUDE`: all three statuses.
  - `CODEX`: idle only.
  - `ANTIGRAVITY`: working and idle (falls back to `footer_says_working` before hooks report).
  - `NONE` for other agents. The title spinner/marks (`on_title`) and Antigravity's footer (`footer_says_working`, "esc to cancel") fill the gaps.
- Typing into the terminal (`TerminalInput` -> `on_user_input`) clears a hook-reported NeedsYou.
- A pending Manta approval (`set_approval_pending`) forces NeedsYou.

### Accounts and sign-in

- Account ids:
  - `"system"` = the user's native profile (`system_provider_dir`, e.g. `~/.claude`, `~/.codex`). Never modified.
  - Managed accounts live in `<data_dir>/accounts/<provider>/<id>/`.
- Isolation env per provider (`isolation_env_for_dir`):
  - Claude: `CLAUDE_CONFIG_DIR`.
  - Codex: `CODEX_HOME`.
  - Gemini: `GEMINI_CLI_HOME`.
  - Goose: `GOOSE_PATH_ROOT`.
  - OpenCode/Antigravity: `XDG_CONFIG_HOME` + `XDG_DATA_HOME`.
  - Devin: `XDG_CONFIG_HOME`.
- `supports_multi_account` excludes Antigravity (its login is in the OS keyring), Cursor, Aider and Pi.
- `login_command`:
  - Claude: `claude auth login --claudeai`. On Unix, `BROWSER` is set to the `.manta-sign-in-browser` helper, which writes the link to a `.link` file.
  - Codex: `codex login`. The URL is parsed from stderr by `parse_codex_login_url` (only `auth.openai.com`).
  - `LoginRun` runs it on a thread with a 600 s timeout, polled every 250 ms, and can be cancelled.

### Usage telemetry

- `Shell` refresh runs on `spawn_blocking` for each tracked provider and resolved account, calling `collect_account_usage`.
- Antigravity: `agy usage --json` with a timeout.
- Codex:
  1. Rate limits from `<codex_home>/sessions/**/*.jsonl`.
  2. Fallback: `orca account list --json` if installed.
  3. Else local activity.
- Claude:
  1. The cache `<data_dir>/usage_cache/claude/<account>.json`, written by `manta claude-statusline` from Claude's statusLine payload.
  2. Then `orca`.
  3. Then local 5h/7d activity from `<claude_dir>/projects/**/*.jsonl`.
- Other providers: `Unavailable`.
- `UsageStore` caches the snapshots. `usage_bar.rs` renders the meters: tones from `meter_tone` (<60 / 60-85 / >=85 %), display in Used or Remaining mode (`UsageDisplayMode`).

### Terminal (`manta-terminal`)

- `PtySession::spawn` uses `portable-pty` and an `alacritty_terminal` parser. The child env is the app env minus all `MANTA_*`, plus `TERM=xterm-256color`, `COLORTERM=truecolor`, then `spec.env`.
- Threads:
  - reader: parses output under the `Term` lock and writes DA/DSR/OSC replies.
  - events: coalesces output into at most one `PtyEvent::Dirty` per 4 ms, then a final `Exited`.
  - waiter: reaps the child.
- `Drop` sends SIGHUP, then SIGKILL after 250 ms on Unix.
- `TerminalView` handles special keys in `on_key_down`. Printable text and IME go through `EntityInputHandler`. It emits title, footer and input events.

## Persistence & config

- `ui.json` (`AiAgentPrefs`): `default_agent`, global `permission_mode`, `builtin_overrides` (`enabled`, `binary_path`, `extra_args`, `permission_mode`), `custom_profiles`, `active_accounts`, `managed_accounts`. Permission fields deserialize tolerantly (`deserialize_*permission_mode_tolerant`).
- `<data_dir>` = `<dirs::data_dir()>/manta`:
  - `sessions/<id>/` — removed on exit and swept at startup.
  - `workspaces/<conn>/<db>/` — scratch cwd.
  - `accounts/<provider>/<id>/`.
  - `agent-sessions/*.jsonl` — Pi.
  - `usage_cache/claude/*.json`.
- `workspace.json` holds `AgentSessionRecord` per restored tab.
- The user's Codex `config.toml` (`$CODEX_HOME` from the account env, else the process env, else `~/.codex`) is read only, never written.

## Invariants & gotchas

- Never write into the user's repo or the provider's own config. All injected files go in the session dir; everything else goes through flags and env.
- Session bundle files contain the bridge token: keep `0600`/`0700`, never log them. `AgentTab` deliberately does not implement `Debug`.
- `parse_codex_notify` is fail-safe:
  - It returns `Set` only for a single top-level one-line array.
  - Anything ambiguous is `Unreadable`, and Manta then adds no notify hook, so the user's notifier is not overridden.
  - It is a hand parser (`shortcut:` comment, no `toml` crate).
- The Codex thread id reported by a hook is accepted only if it is a UUID: any token holder can report one, and it reaches `codex resume`.
- `fresh_session` ids for Claude are chosen before launch. A user-supplied Claude session flag in `extra_args` disables Manta's.
- Hooks are installed only when the `manta` binary sits next to the app (`manta_cli_present`). Otherwise `AgentStatus.cli_missing` is shown and status is title-only.
- Status hooks for Gemini, OpenCode and Pi are intentionally absent. The comment in `build_builtin_launch` says no per-launch hook mechanism was verified for them.
- `numbered_agent_labels` numbers duplicate agent names per worktree ("Claude Code 2").

## Tests

- `crates/manta-core/tests/agent_provider.rs` plus inline tests in `agent.rs`, `agent_detect.rs`, `agent_resume.rs`, `agent_account.rs`, `agent_usage.rs`, `codex_notify.rs`, `skill.rs`: `cargo test -p manta-core`.
- `crates/manta-app/tests/agent_launch.rs`, `agent_status.rs`, `agent_title.rs`, `plus_menu.rs`, `ui_prefs.rs`; inline tests in `account_login.rs` and `usage_state.rs`: `cargo test -p manta-app --test agent_launch` (etc.).
- `crates/manta-terminal/tests/pty_session.rs` (partly Unix-only), `pty_env.rs`, `palette.rs`: `cargo test -p manta-terminal`.

## Common changes

- **Add a built-in agent:**
  1. Add a `BuiltInAgent` variant and update `ALL` (array length), `slug`, `display_name` and `default_binary`.
  2. Add arms in `permission_launch_effect`, `user_overrides_permission`, `build_builtin_launch`, `supports_multi_account`/`isolation_env_label`/`isolation_env_for_dir`/`system_provider_dir`, `collect_account_usage`, and `hook_coverage` (app).
  3. Add brand assets in `ui::brand`.
  4. Add tests in `agent_provider.rs`.
- **Add resume support for an agent:** extend `fresh_session` (if Manta picks the id) and `session_args`. Adjust the "not resumed" logic in `AgentLaunchRequest::resume`.
- **Add a status hook for an agent:** have the launch call `manta agent-status <word>`, set `bundle.status_hooks = true`, and add a `HookCoverage` constant used by `hook_coverage`.
- **Change agent instructions:** edit `MANTA_SKILL_MD` or the engine notes in `render_skill`. Keep the exit-code section consistent with `manta-cli/src/lib.rs::outcome_exit`.
- **Add a usage source:** add a collector in `agent_usage.rs` (never panic on bad files; no undocumented network calls), wire it in `collect_account_usage`, and render it through the existing `UsageWindow` fields.
