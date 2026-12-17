//! Skill text handed to coding agents so they know how to use the `manta` CLI.

use crate::connection::{AccessMode, EngineKind};

/// Bundled instructions injected into agent sessions (system prompt / developer instructions).
pub const MANTA_SKILL_MD: &str = r#"# Manta database access

You are connected to a database through Manta (`manta` MCP tools when available, or the `manta` CLI). It is the only way to reach the database; never look for credentials or connect directly.

## MCP tools (preferred when available or when shell commands are sandboxed)

If the `manta` MCP server is available in your tool list—or if running `manta` in the shell fails with a sandbox error such as `Operation not permitted`—use the `manta` MCP tools directly (they run outside the shell sandbox):

- `status`: connection, engine, database and access mode.
- `get_schema`: tables, views, columns, indexes, foreign keys, routines, triggers and DDL (`object` optional).
- `query`: read-only queries (`sql`, optional `limit`, optional `open_tab: true` to show the result in Manta).
- `mutate`: write/DDL statements (`statement`, `reason`, optional `preview`, optional `wait_secs`).
- `wait_approval`: continue waiting when `mutate` returns `status: "pending"` or `"executing"` (`approval_id`).
- `open_object`: open a table or view tab in Manta (`object`).

## `manta` CLI

1. Run `manta status` first to see the connection, engine, database and access mode.
2. Run `manta schema [object]` before writing queries; do not guess table or column names. `manta schema` also lists functions, procedures, triggers, sequences, events and macros; before writing migrations or bulk writes, check the triggers and functions on the affected tables (`manta schema <name>` shows the DDL).
3. Read with `manta query "<SELECT ...>"`. Add `--open-tab` to show the result to the user in the app. Use `--limit N` to cap rows. `manta open <table>` opens an object tab for the user. Reads time out after the connection's agent query timeout (30s unless changed); on a timeout, narrow the query (add filters or a LIMIT) instead of re-running it unchanged.
4. Every write goes through `manta mutate "<statement>" --reason "<why>" --preview "<read query>"`. The reason is shown to a human reviewer; the preview is a read-only query showing the rows affected. `manta query` refuses writes.
5. A write needs human approval. `manta mutate` waits a limited time for the decision.

## Exit codes (CLI)

- 0: succeeded (the write was executed).
- 1: error, blocked by policy, or the statement failed. Read stderr.
- 2: rejected by the reviewer. Read the note, then adjust your approach or ask the user.
- 3: still waiting for the human. This is exit code 3, not a failure. Run `manta wait <id>` (the id is printed on stdout). In Claude Code, run `manta wait <id>` as a background command so you are woken when it finishes. Repeat `manta wait <id>` if it exits 3 again.
- 4: the approval expired or was cancelled. Ask the user before submitting again.

Important: do not re-send the same `manta mutate` after exit code 3 (or after `mutate` returns `pending`); that would create a duplicate approval. Only `manta wait <id>` / `wait_approval`.

Add `--json` to any CLI command for machine-readable output.
"#;

/// Renders engine-tailored Manta database access instructions for a worktree session.
pub fn render_skill(engine: EngineKind, database: &str, access_mode: AccessMode) -> String {
    let notes = match engine {
        EngineKind::Postgres => {
            "- Quote mixed-case or reserved identifiers with double quotes (`\"table\"`). Use `ILIKE` for case-insensitive matching.\n\
             - Pass literal values inline in `manta query` (no `$1` placeholders). Check triggers/functions via `manta schema <name>` before bulk writes.\n\
             - Use `EXPLAIN` (without `ANALYZE`) for write statements; `EXPLAIN ANALYZE` on writes is treated as a mutation."
        }
        EngineKind::MySql | EngineKind::MariaDb => {
            "- Quote identifiers with backticks (`` `table` ``) and use `LIMIT N`.\n\
             - `SHOW CREATE TABLE` and `manta schema <name>` return full DDL including triggers and routines."
        }
        EngineKind::Sqlite => {
            "- Quote identifiers with double quotes. Read-only introspection pragmas (`PRAGMA table_info(...)`, `PRAGMA foreign_key_list(...)`) are permitted in `manta query`.\n\
             - SQLite has limited `ALTER TABLE` support; check `manta schema <table>` before planning schema migrations."
        }
        EngineKind::DuckDb => {
            "- The active `database` corresponds to a DuckDB schema (`main` by default).\n\
             - Supports `DESCRIBE <table>`, `SUMMARIZE <table>`, and `LIMIT N`. Nested `STRUCT`/`LIST`/`MAP` values are returned as JSON."
        }
        EngineKind::ClickHouse => {
            "- Columnar analytics engine: always filter on partition/`ORDER BY` keys and include `LIMIT N`.\n\
             - Mutations (`ALTER TABLE ... UPDATE/DELETE`) are heavy async operations; avoid `SELECT *` without `LIMIT`."
        }
        EngineKind::Redshift => {
            "- PostgreSQL-wire MPP data warehouse: quote identifiers with double quotes (`\"schema\".\"table\"`, default schema `public`), use `ILIKE` for case-insensitive matching, and always include `LIMIT N` on exploratory reads.\n\
             - Pass literal values inline in `manta query` (no `$1` placeholders); `UNLOAD` and `COPY` are write operations requiring `manta mutate`."
        }
        EngineKind::Doris | EngineKind::StarRocks => {
            "- MySQL-wire columnar MPP OLAP engine: quote identifiers with backticks (`` `table` ``) and always include `LIMIT N`.\n\
             - Filter on partition and distribution/key columns. `SHOW CREATE TABLE <table>`, `SHOW TABLES`, `DESCRIBE <table>`, and `SELECT ... FROM information_schema.partitions` inspect table layout; `EXPORT` / `INTO OUTFILE` / `s3()` / `hdfs()` require `manta mutate`."
        }
        EngineKind::QuestDb => {
            "- Time-series SQL over PostgreSQL wire: quote identifiers with double quotes (`\"table\"`) and use `LIMIT N` (negative limits return tail rows).\n\
             - Use `SHOW TABLES` and `SELECT * FROM table_columns('<table>')` for schema inspection; `manta query` enforces single read-only statements (avoid transaction blocks like `BEGIN`/`COMMIT`)."
        }
        EngineKind::MsSql => {
            "- T-SQL dialect: use `SELECT TOP (N) ...` (not `LIMIT`), bracket quoting `[schema].[table]` (`dbo` default schema), and `OFFSET ... ROWS FETCH NEXT ... ROWS ONLY` for paging."
        }
        EngineKind::MongoDb => {
            "- **Not SQL!** Pass MongoDB shell-style MQL commands with strict JSON / Extended JSON (`{\"$oid\": \"...\"}`, `{\"$date\": \"...\"}`; always double-quote object keys).\n\
             - Read (`manta query`): `db.<collection>.find({\"field\": \"val\"}, {\"proj\": 1})`, `db.<collection>.findOne({...})`, `db.<collection>.countDocuments({...})`, `db.<collection>.distinct(\"field\", {...})`, `db.<collection>.aggregate([{...}])`.\n\
             - Write (`manta mutate`): `db.<collection>.insertOne({...})`, `insertMany([...])`, `updateOne({filter}, {\"$set\": {...}})`, `updateMany(...)`, `replaceOne(...)`, `deleteOne(...)`, `deleteMany(...)`, or `db.runCommand({\"createIndexes\": ...})`. Pair writes with `--preview 'db.<collection>.find({filter})'`."
        }
        EngineKind::Redis => {
            "- **Not SQL!** Pass single Redis CLI commands (one command per call; never send `SELECT <db>` — the session is already bound to the target database).\n\
             - `manta schema` summarizes key prefixes (`prefix:*`) and key counts.\n\
             - Read (`manta query`): `SCAN 0 MATCH prefix:* COUNT 100`, `TYPE key`, `TTL key`, `GET key`, `HGETALL key`, `LRANGE key 0 50`, `SMEMBERS key`, `ZRANGE key 0 50 WITHSCORES`.\n\
             - Write (`manta mutate`): `SET key \"val\" EX 3600`, `HSET key field \"val\"`, `DEL key`, `EXPIRE key 60` — paired with `--preview \"GET key\"` or `--preview \"TTL key\"`."
        }
    };

    format!(
        "{MANTA_SKILL_MD}\n## Active session\n\n- Engine: `{engine:?}`\n- Database: `{database}`\n- Access mode: `{access_mode:?}`\n\n## Engine dialect notes ({engine:?})\n\n{notes}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{AccessMode, EngineKind};

    #[test]
    fn render_skill_includes_engine_specific_guidance_for_all_nine_engines() {
        let mongo = render_skill(EngineKind::MongoDb, "app", AccessMode::ApprovalRequired);
        assert!(mongo.contains("db.<collection>.find"), "{mongo}");
        assert!(mongo.contains("Extended JSON"), "{mongo}");
        assert!(mongo.contains("Not SQL"), "{mongo}");

        let redis = render_skill(EngineKind::Redis, "db0", AccessMode::ApprovalRequired);
        assert!(redis.contains("SCAN 0 MATCH"), "{redis}");
        assert!(redis.contains("HGETALL"), "{redis}");

        let mssql = render_skill(EngineKind::MsSql, "master", AccessMode::ReadOnly);
        assert!(mssql.contains("SELECT TOP"), "{mssql}");

        for (engine, db) in [
            (EngineKind::ClickHouse, "default"),
            (EngineKind::DuckDb, "main"),
            (EngineKind::Postgres, "postgres"),
            (EngineKind::MySql, "shop"),
            (EngineKind::MariaDb, "shop"),
            (EngineKind::Sqlite, "main"),
        ] {
            let rendered = render_skill(engine, db, AccessMode::ApprovalRequired);
            assert!(rendered.contains("## Engine dialect notes"), "{engine:?}: {rendered}");
            assert!(rendered.contains(db), "{engine:?}: {rendered}");
            assert!(rendered.contains("ApprovalRequired"), "{engine:?}: {rendered}");
        }
    }

    #[test]
    fn wave1_render_skill_covers_redshift_doris_starrocks_and_questdb() {
        let rs = render_skill(EngineKind::Redshift, "dev", AccessMode::ApprovalRequired);
        assert!(rs.contains("Redshift"), "{rs}");
        assert!(rs.contains("dev"), "{rs}");
        assert!(rs.contains("## Engine dialect notes"), "{rs}");
        assert!(rs.contains("LIMIT"), "{rs}");

        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let rendered = render_skill(engine, "analytics", AccessMode::ReadOnly);
            assert!(rendered.contains(&format!("{engine:?}")), "{rendered}");
            assert!(rendered.contains("analytics"), "{rendered}");
            assert!(rendered.contains("backtick"), "{rendered}");
            assert!(rendered.contains("LIMIT"), "{rendered}");
            assert!(rendered.contains("SHOW CREATE TABLE"), "{rendered}");
            assert!(rendered.contains("information_schema.partitions"), "{rendered}");
            assert!(!rendered.contains("SHOW PARTITIONS"), "{rendered}");
        }

        let qd = render_skill(EngineKind::QuestDb, "qdb", AccessMode::ApprovalRequired);
        assert!(qd.contains("QuestDb"), "{qd}");
        assert!(qd.contains("qdb"), "{qd}");
        assert!(qd.contains("table_columns"), "{qd}");
    }
}
