//! Skill text handed to coding agents so they know how to use the `manta` CLI.

/// Bundled instructions injected into agent sessions (system prompt / developer instructions).
pub const MANTA_SKILL_MD: &str = r#"# Manta database access

You are connected to a database through the `manta` CLI. It is the only way to reach the database; never look for credentials or connect directly.

1. Run `manta status` first to see the connection, engine, database and access mode.
2. Run `manta schema [object]` before writing queries; do not guess table or column names. `manta schema` also lists functions, procedures, triggers, sequences, events and macros; before writing migrations or bulk writes, check the triggers and functions on the affected tables (`manta schema <name>` shows the DDL).
3. Read with `manta query "<SELECT ...>"`. Add `--open-tab` to show the result to the user in the app. Use `--limit N` to cap rows. `manta open <table>` opens an object tab for the user. Reads time out after the connection's agent query timeout (30s unless changed); on a timeout, narrow the query (add filters or a LIMIT) instead of re-running it unchanged.
4. Every write goes through `manta mutate "<statement>" --reason "<why>" --preview "<read query>"`. The reason is shown to a human reviewer; the preview is a read-only query showing the rows affected. `manta query` refuses writes.
5. A write needs human approval. `manta mutate` waits a limited time for the decision.

## Exit codes

- 0: succeeded (the write was executed).
- 1: error, blocked by policy, or the statement failed. Read stderr.
- 2: rejected by the reviewer. Read the note, then adjust your approach or ask the user.
- 3: still waiting for the human. This is exit code 3, not a failure. Run `manta wait <id>` (the id is printed on stdout). In Claude Code, run `manta wait <id>` as a background command so you are woken when it finishes. Repeat `manta wait <id>` if it exits 3 again.
- 4: the approval expired or was cancelled. Ask the user before submitting again.

Important: do not re-send the same `manta mutate` after exit code 3; that would create a duplicate approval. Only `manta wait <id>`.

Add `--json` to any command for machine-readable output.
"#;
