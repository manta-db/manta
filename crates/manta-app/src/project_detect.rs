//! Auto-detect database connections from a local project directory:
//! `.env*`, `prisma/schema.prisma`, `docker-compose*.yml` / `compose*.yml`,
//! Rails `config/database.yml`, and SQLite database files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use manta_core::connection::{
    AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, normalize_group,
};
use manta_core::engine_spec::ConnectionFormKind;

use crate::connection_import::{
    ImportCandidate, ScanReport, deduplicate_candidates, is_sqlite_memory, mark_existing,
    non_empty_trimmed,
};
use crate::connection_org::normalize_path_lexical;
use crate::connection_url::{UrlFill, parse_connection_url};
use crate::form::default_port;

const MAX_WALK_DEPTH: usize = 3;
const MAX_CONFIG_BYTES: usize = 512 * 1024;
const MAX_CANDIDATES: usize = 100;
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".cargo",
    "coverage",
    "out",
];

/// Scans `root` for database configurations, binds `project_repo_path` to the canonicalized
/// folder, deduplicates across sources, and marks entries matching `existing`.
pub fn detect_project_connections(root: &Path, existing: &[ConnectionConfig]) -> ScanReport {
    let mut report = ScanReport::default();
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        report
            .warnings
            .push(format!("Folder not found: {}", root.display()));
        return report;
    };
    if !root_meta.is_dir() {
        report
            .warnings
            .push(format!("Not a directory: {}", root.display()));
        return report;
    }

    let canonical_root =
        std::fs::canonicalize(root).unwrap_or_else(|_| normalize_path_lexical(root));
    let folder_name = canonical_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .and_then(|s| normalize_group(&s));
    let project_label = folder_name.clone().unwrap_or_else(|| "Project".to_string());

    report.scanned_paths.push(canonical_root.clone());

    let mut discovered = DiscoveredFiles::default();
    walk_project(&canonical_root, 0, &mut discovered);
    discovered.sort();

    // 1. Pre-load all `.env*` files so Prisma & Docker Compose can expand variables.
    let mut env_files: Vec<(PathBuf, EnvTag, BTreeMap<String, String>)> = Vec::new();
    for env_path in &discovered.env_files {
        if let Some(text) = read_bounded_utf8(env_path, &mut report.warnings) {
            let vars = parse_dotenv(&text);
            let file_name = env_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let env_tag = infer_dotenv_env_tag(&file_name);
            env_files.push((env_path.clone(), env_tag, vars));
        }
    }

    // Build a root-preferred merged `.env` lookup map (preferring `.env` then `.env.local`).
    let root_env_map = build_root_env_map(&canonical_root, &env_files);

    // Track `(env_path, key)` pairs claimed by Prisma SQLite so `.env` doesn't emit a broken duplicate.
    let mut prisma_claimed_env_keys: HashSet<(PathBuf, String)> = HashSet::new();

    // 2. Prisma (`schema.prisma`).
    for prisma_path in &discovered.prisma_files {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        if let Some(text) = read_bounded_utf8(prisma_path, &mut report.warnings) {
            scan_prisma(
                &canonical_root,
                prisma_path,
                &text,
                &env_files,
                &mut prisma_claimed_env_keys,
                &project_label,
                &mut report,
            );
        }
    }

    // 3. `.env*` files.
    for (env_path, env_tag, vars) in &env_files {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        scan_dotenv_vars(
            &canonical_root,
            env_path,
            *env_tag,
            vars,
            &prisma_claimed_env_keys,
            &project_label,
            &mut report,
        );
    }

    // 4. Docker Compose files.
    for compose_path in &discovered.compose_files {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        if let Some(text) = read_bounded_utf8(compose_path, &mut report.warnings) {
            scan_docker_compose(
                &canonical_root,
                compose_path,
                &text,
                &root_env_map,
                &project_label,
                &mut report,
            );
        }
    }

    // 5. Rails `config/database.yml`.
    for rails_path in &discovered.rails_db_files {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        if let Some(text) = read_bounded_utf8(rails_path, &mut report.warnings) {
            scan_rails_database_yml(&canonical_root, rails_path, &text, &project_label, &mut report);
        }
    }

    // 6. SQLite database files.
    for sq_path in &discovered.sqlite_candidates {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        if has_sqlite_magic(sq_path) {
            let rel = rel_display(&canonical_root, sq_path);
            let stem = sq_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "sqlite".into());
            let mut cfg = ConnectionConfig::new(
                format!("{project_label} ({stem})"),
                EngineKind::Sqlite,
                EnvTag::Local,
            );
            cfg.file_path = Some(sq_path.clone());
            cfg.access_mode = AccessMode::ApprovalRequired;
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets::default(),
                source_label: rel,
                needs_password: false,
                already_exists: false,
            });
        }
    }

    // Bind `project_repo_path` and default `group` on every discovered candidate.
    for cand in &mut report.candidates {
        cand.config.project_repo_path = Some(canonical_root.clone());
        if cand.config.group.is_none() {
            cand.config.group = folder_name.clone();
        }
        cand.config.access_mode = AccessMode::ApprovalRequired;
    }

    report.candidates = deduplicate_candidates(report.candidates);
    mark_existing(&mut report.candidates, existing);
    report
}

// --------------------------------------------------------------------------- Safe directory walk

#[derive(Default)]
struct DiscoveredFiles {
    env_files: Vec<PathBuf>,
    prisma_files: Vec<PathBuf>,
    compose_files: Vec<PathBuf>,
    rails_db_files: Vec<PathBuf>,
    sqlite_candidates: Vec<PathBuf>,
}

impl DiscoveredFiles {
    fn sort(&mut self) {
        self.env_files.sort();
        self.prisma_files.sort();
        self.compose_files.sort();
        self.rails_db_files.sort();
        self.sqlite_candidates.sort();
    }
}

fn walk_project(dir: &Path, depth: usize, out: &mut DiscoveredFiles) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        // Never follow symlinks to avoid cycles or reading files outside the workspace.
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if meta.is_dir() {
            if depth < MAX_WALK_DEPTH && !EXCLUDED_DIRS.contains(&name) {
                walk_project(&path, depth + 1, out);
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }

        let lower = name.to_ascii_lowercase();
        if is_env_file(&lower) {
            out.env_files.push(path);
        } else if lower == "schema.prisma" && depth <= 2 {
            out.prisma_files.push(path);
        } else if is_compose_file(&lower) && depth <= 2 {
            out.compose_files.push(path);
        } else if lower == "database.yml"
            && path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .is_some_and(|p| p.eq_ignore_ascii_case("config"))
        {
            out.rails_db_files.push(path);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
            Some("sqlite" | "sqlite3" | "db")
        ) {
            out.sqlite_candidates.push(path);
        }
    }
}

fn is_env_file(lower_name: &str) -> bool {
    if lower_name == ".env" {
        return true;
    }
    let Some(suffix) = lower_name.strip_prefix(".env.") else {
        return false;
    };
    !matches!(
        suffix,
        "example" | "sample" | "template" | "dist" | "defaults"
    ) && !suffix.ends_with(".example")
        && !suffix.ends_with(".sample")
        && !suffix.ends_with(".template")
}

fn is_compose_file(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "docker-compose.yml"
            | "docker-compose.yaml"
            | "docker-compose.override.yml"
            | "docker-compose.override.yaml"
            | "compose.yml"
            | "compose.yaml"
            | "compose.override.yml"
            | "compose.override.yaml"
    )
}

fn read_bounded_utf8(path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        warnings.push(format!(
            "Skipped oversized config file (>512 KiB): {}",
            path.display()
        ));
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_CONFIG_BYTES {
        warnings.push(format!(
            "Skipped oversized config file (>512 KiB): {}",
            path.display()
        ));
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

fn has_sqlite_magic(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() < 16 {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    f.read_exact(&mut header).is_ok() && &header == SQLITE_MAGIC
}

fn rel_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// --------------------------------------------------------------------------- .env parser & scanner

fn infer_dotenv_env_tag(file_name: &str) -> EnvTag {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("prod") {
        EnvTag::Prod
    } else if lower.contains("stag") {
        EnvTag::Staging
    } else {
        EnvTag::Local
    }
}

fn parse_dotenv(text: &str) -> BTreeMap<String, String> {
    let mut raw: Vec<(String, String, bool)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim_start();
        let Some((key_raw, val_raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key_raw.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val_trimmed = val_raw.trim();
        let (val, allow_expand) = if let Some(inner) = strip_quoted(val_trimmed, '\'') {
            (inner, false)
        } else if let Some(inner) = strip_quoted(val_trimmed, '"') {
            (unescape_double_quoted(&inner), true)
        } else {
            (strip_unquoted_comment(val_trimmed).trim().to_string(), true)
        };
        raw.push((key.to_string(), val, allow_expand));
    }

    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut expandable: HashSet<String> = HashSet::new();
    for (k, v, exp) in raw {
        if exp {
            expandable.insert(k.clone());
        } else {
            expandable.remove(&k);
        }
        map.insert(k, v);
    }

    // Resolve `${VAR}` / `$VAR` across up to 4 passes for nested compositions.
    for _ in 0..4 {
        let snapshot = map.clone();
        let mut changed = false;
        for (k, v) in &mut map {
            if !expandable.contains(k) || !v.contains('$') {
                continue;
            }
            let next = expand_vars(v, &snapshot);
            if next != *v {
                *v = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    map
}

fn strip_quoted(s: &str, quote: char) -> Option<String> {
    let rest = s.strip_prefix(quote)?;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == '"' && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return Some(rest[..idx].to_string());
        }
    }
    None
}

fn unescape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('$') => out.push('$'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips an inline `#` comment when at index 0 or preceded by ASCII whitespace, so unquoted
/// passwords like `foo#bar` remain intact while `PGPASSWORD= # comment` becomes empty.
fn strip_unquoted_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &s[..i];
        }
    }
    s
}

/// Expands `${VAR}`, `${VAR:-default}`, `${VAR-default}`, and `$VAR` using `env`.
/// Unresolved `${VAR}` without a default stays literal so callers can detect unresolved templates.
fn expand_vars(input: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(close_rel) = input[i + 2..].find('}') {
                    let expr = &input[i + 2..i + 2 + close_rel];
                    let replacement = resolve_braced_expr(expr, env);
                    match replacement {
                        Some(val) => out.push_str(&val),
                        None => out.push_str(&input[i..i + 2 + close_rel + 1]),
                    }
                    i += 2 + close_rel + 1;
                    continue;
                }
            } else if i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
            {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let var = &input[start..end];
                if let Some(val) = env.get(var) {
                    out.push_str(val);
                } else {
                    out.push_str(&input[i..end]);
                }
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn resolve_braced_expr(expr: &str, env: &BTreeMap<String, String>) -> Option<String> {
    if let Some((var, default)) = expr.split_once(":-") {
        match env.get(var) {
            Some(v) if !v.is_empty() => Some(v.clone()),
            _ => Some(default.to_string()),
        }
    } else if let Some((var, default)) = expr.split_once('-') {
        match env.get(var) {
            Some(v) => Some(v.clone()),
            None => Some(default.to_string()),
        }
    } else {
        env.get(expr).cloned()
    }
}

fn has_unresolved_template(s: &str) -> bool {
    s.contains("${") || s.contains("<%")
}

fn starts_with_db_scheme(val: &str) -> bool {
    let lower = val.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("jdbc:").unwrap_or(&lower);
    EngineKind::ALL.iter().any(|&engine| {
        let spec = engine.spec();
        spec.url_schemes.iter().any(|&scheme| {
            rest.strip_prefix(scheme).is_some_and(|after| match spec.form_kind {
                ConnectionFormKind::File => after.starts_with(':'),
                ConnectionFormKind::Server | ConnectionFormKind::Cloud(_) => {
                    after.starts_with("://")
                }
            })
        })
    })
}

fn build_root_env_map(
    root: &Path,
    env_files: &[(PathBuf, EnvTag, BTreeMap<String, String>)],
) -> BTreeMap<String, String> {
    let mut merged = BTreeMap::new();
    // Load `.env` first, then `.env.local` overriding it (only from project root).
    for wanted in [".env", ".env.local"] {
        let p = root.join(wanted);
        if let Some((_, _, vars)) = env_files.iter().find(|(ep, _, _)| ep == &p) {
            for (k, v) in vars {
                merged.insert(k.clone(), v.clone());
            }
        }
    }
    merged
}

fn candidate_from_url_fill(
    name: String,
    env_tag: EnvTag,
    fill: UrlFill,
    base_dir: &Path,
    source_label: String,
) -> Option<ImportCandidate> {
    let mut cfg = ConnectionConfig::new(name, fill.engine, env_tag);
    if fill.engine.spec().form_kind == ConnectionFormKind::File {
        let raw_path = fill.file_path?;
        if is_sqlite_memory(&raw_path) || has_unresolved_template(&raw_path) {
            return None;
        }
        let path = resolve_rel_path(base_dir, &raw_path);
        cfg.file_path = Some(path);
        return Some(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets::default(),
            source_label,
            needs_password: false,
            already_exists: false,
        });
    }

    let host = fill.host.filter(|h| !h.is_empty() && !has_unresolved_template(h))?;
    cfg.host = Some(host);
    cfg.port = fill.port.or_else(|| default_port(fill.engine));
    cfg.username = fill.username.filter(|u| !has_unresolved_template(u));
    cfg.default_database = fill.database.filter(|d| !has_unresolved_template(d));
    cfg.tls.enabled = fill.tls;
    cfg.engine_options = fill.redis_options;

    let password = fill.password.filter(|p| !p.is_empty() && !has_unresolved_template(p));
    let needs_password = password.is_none();
    Some(ImportCandidate {
        config: cfg,
        secrets: ResolvedSecrets {
            password,
            ..Default::default()
        },
        source_label,
        needs_password,
        already_exists: false,
    })
}

fn resolve_rel_path(base_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        normalize_path_lexical(p)
    } else {
        normalize_path_lexical(&base_dir.join(p))
    }
}

fn scan_dotenv_vars(
    root: &Path,
    env_path: &Path,
    env_tag: EnvTag,
    vars: &BTreeMap<String, String>,
    prisma_claimed: &HashSet<(PathBuf, String)>,
    project_label: &str,
    report: &mut ScanReport,
) {
    let source = rel_display(root, env_path);
    let base_dir = env_path.parent().unwrap_or(root);

    // 1. URL-valued keys with explicit DB URL schemes.
    for (key, val) in vars {
        if report.candidates.len() >= MAX_CANDIDATES {
            return;
        }
        if prisma_claimed.contains(&(env_path.to_path_buf(), key.clone())) {
            continue;
        }
        let trimmed = val.trim();
        if has_unresolved_template(trimmed) || !starts_with_db_scheme(trimmed) {
            continue;
        }
        if let Ok(fill) = parse_connection_url(trimmed) {
            let name = format!("{project_label} ({source})");
            if let Some(cand) =
                candidate_from_url_fill(name, env_tag, fill, base_dir, source.clone())
            {
                report.candidates.push(cand);
            }
        }
    }

    // 2. Split env var sets.
    let get = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            vars.get(*k)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty() && !has_unresolved_template(v))
                .map(str::to_string)
        })
    };

    // Laravel / generic `DB_*`
    if let Some(conn) = get(&["DB_CONNECTION"])
        && let Some(engine) = match conn.to_ascii_lowercase().as_str() {
            "pgsql" | "postgres" | "postgresql" => Some(EngineKind::Postgres),
            "mysql" => Some(EngineKind::MySql),
            "mariadb" => Some(EngineKind::MariaDb),
            "sqlite" | "sqlite3" => Some(EngineKind::Sqlite),
            _ => None,
        }
    {
        if engine.spec().form_kind == ConnectionFormKind::File {
            if let Some(db) = get(&["DB_DATABASE"])
                && !is_sqlite_memory(&db)
            {
                let mut cfg =
                    ConnectionConfig::new(format!("{project_label} ({source})"), engine, env_tag);
                cfg.file_path = Some(resolve_rel_path(base_dir, &db));
                report.candidates.push(ImportCandidate {
                    config: cfg,
                    secrets: ResolvedSecrets::default(),
                    source_label: source.clone(),
                    needs_password: false,
                    already_exists: false,
                });
            }
        } else if let Some(host) = get(&["DB_HOST"]) {
            let mut cfg =
                ConnectionConfig::new(format!("{project_label} ({source})"), engine, env_tag);
            cfg.host = Some(host);
            cfg.port = get(&["DB_PORT"])
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|p| *p != 0)
                .or_else(|| default_port(engine));
            cfg.default_database = get(&["DB_DATABASE"]);
            cfg.username = get(&["DB_USERNAME", "DB_USER"]);
            let pw = get(&["DB_PASSWORD", "DB_PASS"]);
            let needs_password = pw.is_none();
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets {
                    password: pw,
                    ..Default::default()
                },
                source_label: source.clone(),
                needs_password,
                already_exists: false,
            });
        }
    }

    // Postgres `PG*` / `POSTGRES_*`
    if let Some(host) = get(&["PGHOST", "POSTGRES_HOST"]) {
        let mut cfg = ConnectionConfig::new(
            format!("{project_label} ({source})"),
            EngineKind::Postgres,
            env_tag,
        );
        cfg.host = Some(host);
        cfg.port = get(&["PGPORT", "POSTGRES_PORT"])
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .or_else(|| default_port(EngineKind::Postgres));
        cfg.username = get(&["PGUSER", "POSTGRES_USER"]);
        cfg.default_database = get(&["PGDATABASE", "POSTGRES_DB"]);
        let pw = get(&["PGPASSWORD", "POSTGRES_PASSWORD"]);
        let needs_password = pw.is_none();
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets {
                password: pw,
                ..Default::default()
            },
            source_label: source.clone(),
            needs_password,
            already_exists: false,
        });
    }

    // MySQL `MYSQL_*`
    if let Some(host) = get(&["MYSQL_HOST"]) {
        let mut cfg = ConnectionConfig::new(
            format!("{project_label} ({source})"),
            EngineKind::MySql,
            env_tag,
        );
        cfg.host = Some(host);
        cfg.port = get(&["MYSQL_PORT"])
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .or_else(|| default_port(EngineKind::MySql));
        cfg.username = get(&["MYSQL_USER", "MYSQL_USERNAME"]);
        cfg.default_database = get(&["MYSQL_DATABASE", "MYSQL_DB"]);
        let pw = get(&["MYSQL_PASSWORD", "MYSQL_ROOT_PASSWORD"]);
        let needs_password = pw.is_none();
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets {
                password: pw,
                ..Default::default()
            },
            source_label: source,
            needs_password,
            already_exists: false,
        });
    }
}

// --------------------------------------------------------------------------- Prisma scanner

/// Strips `//` comments outside single/double-quoted strings so literal URLs like
/// `"postgresql://..."` are preserved.
fn strip_prisma_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && in_double {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if !in_single && !in_double && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/'
        {
            return &s[..i];
        }
        i += 1;
    }
    s
}

fn scan_prisma(
    root: &Path,
    prisma_path: &Path,
    text: &str,
    env_files: &[(PathBuf, EnvTag, BTreeMap<String, String>)],
    prisma_claimed: &mut HashSet<(PathBuf, String)>,
    project_label: &str,
    report: &mut ScanReport,
) {
    let source = rel_display(root, prisma_path);
    let prisma_dir = prisma_path.parent().unwrap_or(root);

    let mut in_datasource = false;
    let mut provider: Option<String> = None;
    let mut url_expr: Option<String> = None;

    for raw_line in text.lines() {
        let line = strip_prisma_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !in_datasource {
            if line.starts_with("datasource ") && line.contains('{') {
                in_datasource = true;
                provider = None;
                url_expr = None;
            }
            continue;
        }
        if line.starts_with('}') {
            if let Some(url_val) = url_expr.take() {
                emit_prisma_datasource(
                    root,
                    prisma_dir,
                    &source,
                    provider.as_deref(),
                    &url_val,
                    env_files,
                    prisma_claimed,
                    project_label,
                    report,
                );
            }
            in_datasource = false;
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if k == "provider" {
                provider = strip_quoted(v, '"').or_else(|| strip_quoted(v, '\''));
            } else if k == "url" {
                url_expr = Some(v.to_string());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_prisma_datasource(
    root: &Path,
    prisma_dir: &Path,
    source: &str,
    provider: Option<&str>,
    url_expr: &str,
    env_files: &[(PathBuf, EnvTag, BTreeMap<String, String>)],
    prisma_claimed: &mut HashSet<(PathBuf, String)>,
    project_label: &str,
    report: &mut ScanReport,
) {
    let is_sqlite_provider = provider
        .map(|p| p.eq_ignore_ascii_case("sqlite"))
        .unwrap_or(false);

    let (resolved_url, env_tag, claimed_env_path, claimed_var) =
        if let Some(inner) = url_expr
            .strip_prefix("env(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let Some(var) = strip_quoted(inner.trim(), '"')
                .or_else(|| strip_quoted(inner.trim(), '\''))
            else {
                return;
            };
            // Prefer `<root>/.env.local` over `<root>/.env` (matching build_root_env_map),
            // then any other `.env*` file defining `var`.
            let preferred = [root.join(".env.local"), root.join(".env")];
            let found = preferred
                .iter()
                .find_map(|p| {
                    env_files
                        .iter()
                        .find(|(ep, _, vars)| ep == p && vars.contains_key(&var))
                })
                .or_else(|| env_files.iter().find(|(_, _, vars)| vars.contains_key(&var)));
            let Some((ep, tag, vars)) = found else {
                return;
            };
            let val = vars.get(&var).cloned().unwrap_or_default();
            (val, *tag, Some(ep.clone()), Some(var))
        } else if let Some(lit) =
            strip_quoted(url_expr, '"').or_else(|| strip_quoted(url_expr, '\''))
        {
            (lit, EnvTag::Local, None, None)
        } else {
            return;
        };

    if has_unresolved_template(&resolved_url) || !starts_with_db_scheme(&resolved_url) {
        return;
    }
    let Ok(fill) = parse_connection_url(&resolved_url) else {
        return;
    };
    if (is_sqlite_provider || fill.engine.spec().form_kind == ConnectionFormKind::File)
        && let Some(var) = claimed_var
    {
        if let Some(ep) = claimed_env_path {
            prisma_claimed.insert((ep, var.clone()));
        }
        // Also claim any sibling root `.env` / `.env.local` definitions of the same SQLite var
        // so neither emits a broken root-relative duplicate alongside Prisma's path.
        for candidate_env in [root.join(".env"), root.join(".env.local")] {
            if env_files
                .iter()
                .any(|(ep, _, vars)| ep == &candidate_env && vars.contains_key(&var))
            {
                prisma_claimed.insert((candidate_env, var.clone()));
            }
        }
    }

    // Prisma resolves relative SQLite paths relative to `schema.prisma`'s directory!
    let name = format!("{project_label} (Prisma)");
    if let Some(cand) =
        candidate_from_url_fill(name, env_tag, fill, prisma_dir, source.to_string())
    {
        report.candidates.push(cand);
    }
}

// --------------------------------------------------------------------------- Docker Compose scanner

fn compose_engine_from_image(image: &str) -> Option<EngineKind> {
    let trimmed = image.trim();
    if trimmed.is_empty() || has_unresolved_template(trimmed) {
        return None;
    }
    // Strip digest `@sha256:...` and tag `:16-alpine`.
    let no_digest = trimmed.split('@').next().unwrap_or(trimmed);
    let no_tag = match no_digest.rfind(':') {
        Some(idx) if !no_digest[idx..].contains('/') => &no_digest[..idx],
        _ => no_digest,
    };
    let repo_leaf = no_tag.rsplit('/').next().unwrap_or(no_tag).to_ascii_lowercase();
    match repo_leaf.as_str() {
        "postgres" | "postgresql" | "postgis" | "timescaledb" | "timescaledb-ha" | "pgvector" => {
            Some(EngineKind::Postgres)
        }
        "mysql" | "mysql-server" => Some(EngineKind::MySql),
        "mariadb" => Some(EngineKind::MariaDb),
        _ => None,
    }
}

#[derive(Default)]
struct ComposeService {
    name: String,
    image: Option<String>,
    ports: Vec<(Option<String>, u16, Option<u16>)>, // (host, published, target)
    env: BTreeMap<String, String>,
}

fn scan_docker_compose(
    root: &Path,
    compose_path: &Path,
    text: &str,
    root_env: &BTreeMap<String, String>,
    project_label: &str,
    report: &mut ScanReport,
) {
    let source = rel_display(root, compose_path);
    let services = parse_compose_services(text, root_env);

    for svc in services {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        let Some(image) = svc.image.as_deref() else {
            continue;
        };
        let Some(engine) = compose_engine_from_image(image) else {
            continue;
        };

        let container_default = default_port(engine);
        let chosen_port = svc
            .ports
            .iter()
            .find(|(_, _, target)| *target == container_default)
            .or_else(|| svc.ports.first());

        let (host, port) = match chosen_port {
            Some((h, pub_port, _)) => (
                normalize_compose_host(h.as_deref()),
                Some(*pub_port),
            ),
            None => ("127.0.0.1".to_string(), container_default),
        };

        let env_get = |keys: &[&str]| -> Option<String> {
            keys.iter().find_map(|k| {
                svc.env
                    .get(*k)
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty() && !has_unresolved_template(v))
                    .map(str::to_string)
            })
        };

        let (username, password, database) = match engine {
            EngineKind::Postgres => {
                let user = env_get(&["POSTGRES_USER", "POSTGRESQL_USERNAME", "POSTGRESQL_USER"])
                    .or_else(|| Some("postgres".to_string()));
                let pw = env_get(&["POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"]);
                let db = env_get(&["POSTGRES_DB", "POSTGRESQL_DATABASE"]).or_else(|| user.clone());
                (user, pw, db)
            }
            EngineKind::MySql => {
                let user = env_get(&["MYSQL_USER", "MYSQL_USERNAME"]);
                let (user, pw) = if let Some(u) = user {
                    (Some(u), env_get(&["MYSQL_PASSWORD"]))
                } else {
                    (
                        Some("root".to_string()),
                        env_get(&["MYSQL_ROOT_PASSWORD", "MYSQL_PASSWORD"]),
                    )
                };
                let db = env_get(&["MYSQL_DATABASE"]);
                (user, pw, db)
            }
            EngineKind::MariaDb => {
                let user = env_get(&["MARIADB_USER", "MYSQL_USER"]);
                let (user, pw) = if let Some(u) = user {
                    (Some(u), env_get(&["MARIADB_PASSWORD", "MYSQL_PASSWORD"]))
                } else {
                    (
                        Some("root".to_string()),
                        env_get(&[
                            "MARIADB_ROOT_PASSWORD",
                            "MYSQL_ROOT_PASSWORD",
                            "MARIADB_PASSWORD",
                            "MYSQL_PASSWORD",
                        ]),
                    )
                };
                let db = env_get(&["MARIADB_DATABASE", "MYSQL_DATABASE"]);
                (user, pw, db)
            }
            _ => continue,
        };

        let mut cfg = ConnectionConfig::new(
            format!("{project_label} ({})", svc.name),
            engine,
            EnvTag::Local,
        );
        cfg.host = Some(host);
        cfg.port = port;
        cfg.username = username;
        cfg.default_database = database;
        let needs_password = password.is_none();
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets {
                password,
                ..Default::default()
            },
            source_label: source.clone(),
            needs_password,
            already_exists: false,
        });
    }
}

fn normalize_compose_host(raw: Option<&str>) -> String {
    let h = raw
        .unwrap_or("127.0.0.1")
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    match h {
        "" | "0.0.0.0" | "::" | "*" => "127.0.0.1".to_string(),
        other => other.to_string(),
    }
}

fn yaml_indent(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn strip_yaml_comment(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &s[..i];
            }
            _ => {}
        }
    }
    s
}

fn unquote_yaml(s: &str) -> String {
    let t = strip_yaml_comment(s).trim();
    if let Some(inner) = strip_quoted(t, '"') {
        unescape_double_quoted(&inner)
    } else if let Some(inner) = strip_quoted(t, '\'') {
        inner
    } else {
        t.to_string()
    }
}

fn parse_compose_port_short(raw: &str) -> Option<(Option<String>, u16, Option<u16>)> {
    // Strip optional `/tcp` or `/udp` suffix.
    let s = raw.split('/').next().unwrap_or(raw).trim();
    if s.is_empty() || has_unresolved_template(s) {
        return None;
    }
    // IPv6 `[::1]:5433:5432`
    if let Some(rest) = s.strip_prefix('[')
        && let Some((host, after)) = rest.split_once("]:")
    {
        let parts: Vec<&str> = after.split(':').collect();
        if parts.len() == 2 {
            let published = parts[0].parse::<u16>().ok().filter(|p| *p != 0)?;
            let target = parts[1].parse::<u16>().ok().filter(|p| *p != 0);
            return Some((Some(host.to_string()), published, target));
        }
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        1 => {
            let port = parts[0].parse::<u16>().ok().filter(|p| *p != 0)?;
            Some((None, port, Some(port)))
        }
        2 => {
            let published = parts[0].parse::<u16>().ok().filter(|p| *p != 0)?;
            let target = parts[1].parse::<u16>().ok().filter(|p| *p != 0);
            Some((None, published, target))
        }
        3 => {
            let host = non_empty_trimmed(parts[0]);
            let published = parts[1].parse::<u16>().ok().filter(|p| *p != 0)?;
            let target = parts[2].parse::<u16>().ok().filter(|p| *p != 0);
            Some((host, published, target))
        }
        _ => None,
    }
}

fn parse_compose_services(text: &str, root_env: &BTreeMap<String, String>) -> Vec<ComposeService> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SubSection {
        None,
        Ports,
        Environment,
    }

    let mut services: Vec<ComposeService> = Vec::new();
    let mut in_services = false;
    let mut services_indent: usize = 0;
    let mut service_indent: Option<usize> = None;
    let mut prop_indent: Option<usize> = None;
    let mut sub = SubSection::None;

    // Long-syntax port entry accumulator inside `ports:`.
    let mut long_port_host: Option<String> = None;
    let mut long_port_pub: Option<u16> = None;
    let mut long_port_target: Option<u16> = None;
    let flush_long_port = |services: &mut Vec<ComposeService>,
                           host: &mut Option<String>,
                           published: &mut Option<u16>,
                           target: &mut Option<u16>| {
        if let Some(p) = published.take()
            && let Some(svc) = services.last_mut()
        {
            svc.ports.push((host.take(), p, target.take()));
        } else {
            *host = None;
            *target = None;
        }
    };

    for raw_line in text.lines() {
        let stripped = strip_yaml_comment(raw_line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = yaml_indent(raw_line);

        if !in_services {
            if trimmed == "services:" {
                in_services = true;
                services_indent = indent;
            }
            continue;
        }

        if indent <= services_indent {
            flush_long_port(
                &mut services,
                &mut long_port_host,
                &mut long_port_pub,
                &mut long_port_target,
            );
            in_services = false;
            continue;
        }

        // Start of a service stanza.
        if service_indent.is_none() || indent == service_indent.unwrap() {
            flush_long_port(
                &mut services,
                &mut long_port_host,
                &mut long_port_pub,
                &mut long_port_target,
            );
            if let Some(name) = trimmed.strip_suffix(':') {
                let clean = unquote_yaml(name);
                service_indent = Some(indent);
                prop_indent = None;
                sub = SubSection::None;
                services.push(ComposeService {
                    name: clean,
                    ..Default::default()
                });
            }
            continue;
        }

        let Some(svc_indent) = service_indent else {
            continue;
        };
        if indent <= svc_indent {
            continue;
        }

        // Service-level property (`image:`, `ports:`, `environment:`).
        // Valid YAML allows sequence items (`- ...`) aligned at the same indent as `ports:` /
        // `environment:`, so keep the active subsection when encountering a `-` item.
        if prop_indent.is_none()
            || (indent == prop_indent.unwrap()
                && !(sub != SubSection::None && trimmed.starts_with('-')))
        {
            flush_long_port(
                &mut services,
                &mut long_port_host,
                &mut long_port_pub,
                &mut long_port_target,
            );
            prop_indent = Some(indent);
            sub = SubSection::None;
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                if key == "image" {
                    let expanded = expand_vars(&unquote_yaml(val), root_env);
                    if let Some(svc) = services.last_mut() {
                        svc.image = non_empty_trimmed(&expanded);
                    }
                } else if key == "ports" {
                    sub = SubSection::Ports;
                } else if key == "environment" {
                    sub = SubSection::Environment;
                }
            }
            continue;
        }

        // Nested under `ports:` or `environment:`.
        match sub {
            SubSection::Ports => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    flush_long_port(
                        &mut services,
                        &mut long_port_host,
                        &mut long_port_pub,
                        &mut long_port_target,
                    );
                    let item = item.trim();
                    if let Some((k, v)) = item.split_once(':')
                        && matches!(k.trim(), "target" | "published" | "host_ip")
                    {
                        apply_long_port_kv(
                            k.trim(),
                            &expand_vars(&unquote_yaml(v), root_env),
                            &mut long_port_host,
                            &mut long_port_pub,
                            &mut long_port_target,
                        );
                    } else {
                        let expanded = expand_vars(&unquote_yaml(item), root_env);
                        if let Some(parsed) = parse_compose_port_short(&expanded)
                            && let Some(svc) = services.last_mut()
                        {
                            svc.ports.push(parsed);
                        }
                    }
                } else if let Some((k, v)) = trimmed.split_once(':') {
                    apply_long_port_kv(
                        k.trim(),
                        &expand_vars(&unquote_yaml(v), root_env),
                        &mut long_port_host,
                        &mut long_port_pub,
                        &mut long_port_target,
                    );
                }
            }
            SubSection::Environment => {
                let Some(svc) = services.last_mut() else {
                    continue;
                };
                if let Some(item) = trimmed.strip_prefix('-') {
                    let item = unquote_yaml(item.trim());
                    if let Some((k, v)) = item.split_once('=') {
                        let expanded = expand_vars(v.trim(), root_env);
                        svc.env.insert(k.trim().to_string(), expanded);
                    } else if let Some(val) = root_env.get(item.trim()) {
                        svc.env.insert(item.trim().to_string(), val.clone());
                    }
                } else if let Some((k, v)) = trimmed.split_once(':') {
                    let expanded = expand_vars(&unquote_yaml(v), root_env);
                    svc.env.insert(k.trim().to_string(), expanded);
                }
            }
            SubSection::None => {}
        }
    }

    flush_long_port(
        &mut services,
        &mut long_port_host,
        &mut long_port_pub,
        &mut long_port_target,
    );
    services
}

fn apply_long_port_kv(
    key: &str,
    val: &str,
    host: &mut Option<String>,
    published: &mut Option<u16>,
    target: &mut Option<u16>,
) {
    match key {
        "host_ip" => *host = non_empty_trimmed(val),
        "published" => *published = val.trim().parse::<u16>().ok().filter(|p| *p != 0),
        "target" => *target = val.trim().parse::<u16>().ok().filter(|p| *p != 0),
        _ => {}
    }
}

// --------------------------------------------------------------------------- Rails config/database.yml

fn scan_rails_database_yml(
    root: &Path,
    path: &Path,
    text: &str,
    project_label: &str,
    report: &mut ScanReport,
) {
    let source = rel_display(root, path);
    // Resolve relative SQLite paths against the Rails app dir (`<app>/config/database.yml` -> `<app>`).
    let app_dir = path.parent().and_then(Path::parent).unwrap_or(root);
    let mut anchors: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    let mut sections: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_anchor: Option<String> = None;
    let mut current_map: BTreeMap<String, String> = BTreeMap::new();

    let flush = |name: &mut Option<String>,
                 anchor: &mut Option<String>,
                 map: &mut BTreeMap<String, String>,
                 anchors: &mut HashMap<String, BTreeMap<String, String>>,
                 sections: &mut Vec<(String, BTreeMap<String, String>)>| {
        if let Some(a) = anchor.take() {
            anchors.insert(a, map.clone());
        }
        if let Some(n) = name.take() {
            sections.push((n, std::mem::take(map)));
        } else {
            map.clear();
        }
    };

    for raw_line in text.lines() {
        let stripped = strip_yaml_comment(raw_line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = yaml_indent(raw_line);
        if indent == 0 {
            if let Some((k, rest)) = trimmed.split_once(':') {
                flush(
                    &mut current_name,
                    &mut current_anchor,
                    &mut current_map,
                    &mut anchors,
                    &mut sections,
                );
                current_name = Some(k.trim().to_string());
                let rest = rest.trim();
                if let Some(a) = rest.strip_prefix('&') {
                    current_anchor = non_empty_trimmed(a);
                }
            }
            continue;
        }

        if current_name.is_none() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key == "<<" {
                if let Some(alias) = val.strip_prefix('*')
                    && let Some(base) = anchors.get(alias.trim())
                {
                    for (bk, bv) in base {
                        current_map.entry(bk.clone()).or_insert_with(|| bv.clone());
                    }
                }
                continue;
            }
            let clean = unquote_yaml(val);
            if !clean.is_empty() && !has_unresolved_template(&clean) {
                current_map.insert(key.to_string(), clean);
            }
        }
    }
    flush(
        &mut current_name,
        &mut current_anchor,
        &mut current_map,
        &mut anchors,
        &mut sections,
    );

    for (sec_name, map) in sections {
        if report.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        let env_tag = match sec_name.to_ascii_lowercase().as_str() {
            "production" | "prod" => EnvTag::Prod,
            "staging" => EnvTag::Staging,
            "development" | "dev" | "test" => EnvTag::Local,
            _ => continue,
        };

        if let Some(url) = map.get("url")
            && starts_with_db_scheme(url)
            && let Ok(fill) = parse_connection_url(url)
            && let Some(cand) = candidate_from_url_fill(
                format!("{project_label} ({sec_name})"),
                env_tag,
                fill,
                app_dir,
                source.clone(),
            )
        {
            report.candidates.push(cand);
            continue;
        }

        let Some(adapter) = map.get("adapter") else {
            continue;
        };
        let Some(engine) = (match adapter.to_ascii_lowercase().as_str() {
            "postgresql" | "postgres" | "postgis" => Some(EngineKind::Postgres),
            "mysql2" | "mysql" | "trilogy" => Some(EngineKind::MySql),
            "mariadb" => Some(EngineKind::MariaDb),
            "sqlite3" | "sqlite" => Some(EngineKind::Sqlite),
            _ => None,
        }) else {
            continue;
        };

        let mut cfg =
            ConnectionConfig::new(format!("{project_label} ({sec_name})"), engine, env_tag);
        if engine.spec().form_kind == ConnectionFormKind::File {
            let Some(db) = map.get("database") else {
                continue;
            };
            if is_sqlite_memory(db) {
                continue;
            }
            cfg.file_path = Some(resolve_rel_path(app_dir, db));
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets::default(),
                source_label: source.clone(),
                needs_password: false,
                already_exists: false,
            });
            continue;
        }

        let host = map
            .get("host")
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        cfg.host = Some(host);
        cfg.port = map
            .get("port")
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .or_else(|| default_port(engine));
        cfg.default_database = map.get("database").cloned();
        cfg.username = map.get("username").cloned();
        let password = map.get("password").cloned();
        let needs_password = password.is_none();
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets {
                password,
                ..Default::default()
            },
            source_label: source.clone(),
            needs_password,
            already_exists: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::keyvalue::KvTopology;

    #[test]
    fn detects_dotenv_interpolation_comments_skips_templates_and_https_urls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        std::fs::write(
            root.join(".env"),
            r#"
# Comment
API_URL=https://api.example.com/v1
PG_USER=app
PG_PASS=mysecret # trailing comment
DATABASE_URL="postgres://${PG_USER}:${PG_PASS}@localhost:5432/shop"
UNRESOLVED_URL=postgres://user:${MISSING}@localhost:5432/bad
"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".env.local"),
            r#"
PGHOST=127.0.0.1
PGPORT=5433
PGUSER=splituser
PGPASSWORD=hash#pass # inline comment
PGDATABASE=splitdb
"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".env.production"),
            "DATABASE_URL=mysql://produser:pw@db.prod.internal:3306/orders\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".env.example"),
            "DATABASE_URL=postgres://example:example@localhost:5432/example\n",
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        assert_eq!(report.candidates.len(), 3, "got: {}", report.candidates.len());

        let local = report
            .candidates
            .iter()
            .find(|c| c.config.default_database.as_deref() == Some("shop"))
            .unwrap();
        assert_eq!(local.config.env_tag, EnvTag::Local);
        assert_eq!(local.config.username.as_deref(), Some("app"));
        assert_eq!(local.secrets.password.as_deref(), Some("mysecret"));
        assert!(!local.needs_password);
        assert!(local.config.project_repo_path.is_some());

        let split = report
            .candidates
            .iter()
            .find(|c| c.config.default_database.as_deref() == Some("splitdb"))
            .unwrap();
        assert_eq!(split.secrets.password.as_deref(), Some("hash#pass"));

        let prod = report
            .candidates
            .iter()
            .find(|c| c.config.engine == EngineKind::MySql)
            .unwrap();
        assert_eq!(prod.config.env_tag, EnvTag::Prod);
        assert_eq!(prod.config.host.as_deref(), Some("db.prod.internal"));
    }

    #[test]
    fn a_redis_cluster_url_is_not_taken_for_one_server() {
        let dir = tempfile::tempdir().unwrap();
        let url = "redis://h1:6379/0?topology=cluster&nodes=h2:6379";
        std::fs::write(dir.path().join(".env"), format!("REDIS_URL={url}\n")).unwrap();
        let report = detect_project_connections(dir.path(), &[]);
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.candidates[0].config.kv_topology(), KvTopology::Cluster);
    }

    #[test]
    fn detects_docker_compose_filters_exporters_and_expands_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".env"), "DB_PORT=5439\n").unwrap();
        std::fs::write(
            root.join("docker-compose.yml"),
            r#"
services:
  db:
    image: postgis/postgis:16-3.4
    ports:
      - "0.0.0.0:${DB_PORT:-5432}:5432"
    environment:
      POSTGRES_USER: ${PG_U:-devuser}
      POSTGRES_PASSWORD: ${PG_P:-devpass}
      POSTGRES_DB: appdb
  metrics:
    image: prometheuscommunity/postgres_exporter:latest
    ports:
      - "9187:9187"
  cache:
    image: redis:7
"#,
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        assert_eq!(report.candidates.len(), 1);
        let db = &report.candidates[0];
        assert_eq!(db.config.engine, EngineKind::Postgres);
        assert_eq!(db.config.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(db.config.port, Some(5439));
        assert_eq!(db.config.username.as_deref(), Some("devuser"));
        assert_eq!(db.secrets.password.as_deref(), Some("devpass"));
        assert_eq!(db.config.default_database.as_deref(), Some("appdb"));
    }

    #[test]
    fn detects_prisma_sqlite_relative_without_duplicate_dotenv_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("prisma")).unwrap();
        std::fs::write(root.join(".env"), "DATABASE_URL=\"file:./dev.db\"\n").unwrap();
        std::fs::write(
            root.join("prisma/schema.prisma"),
            r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}
"#,
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        assert_eq!(report.candidates.len(), 1);
        let sq = &report.candidates[0];
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert!(
            sq.config
                .file_path
                .as_ref()
                .unwrap()
                .ends_with(Path::new("prisma/dev.db")),
            "got {:?}",
            sq.config.file_path
        );
    }

    #[test]
    fn detects_rails_database_yml_with_anchors_and_skips_erb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/database.yml"),
            r#"
default: &default
  adapter: postgresql
  host: 127.0.0.1
  port: 5432
  username: rails

development:
  <<: *default
  database: app_dev

production:
  <<: *default
  database: app_prod
  password: <%= ENV["DB_PASSWORD"] %>
"#,
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        assert_eq!(report.candidates.len(), 2);
        let prod = report
            .candidates
            .iter()
            .find(|c| c.config.env_tag == EnvTag::Prod)
            .unwrap();
        assert_eq!(prod.config.default_database.as_deref(), Some("app_prod"));
        assert_eq!(prod.config.username.as_deref(), Some("rails"));
        assert!(prod.secrets.password.is_none());
        assert!(prod.needs_password);
    }

    #[test]
    fn detects_real_sqlite_file_ignores_bogus_db_and_node_modules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("real.sqlite"), b"SQLite format 3\0extra bytes").unwrap();
        std::fs::write(root.join("Thumbs.db"), b"not a sqlite file at all!").unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("node_modules/pkg/ignored.db"),
            b"SQLite format 3\0ignored",
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        assert_eq!(report.candidates.len(), 1);
        assert!(
            report.candidates[0]
                .config
                .file_path
                .as_ref()
                .unwrap()
                .ends_with("real.sqlite")
        );
    }

    #[test]
    fn regression_prisma_literal_url_compose_aligned_lists_and_bom_empty_comment() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // 1. Prisma literal URL must not be truncated at `://`.
        std::fs::create_dir_all(root.join("prisma")).unwrap();
        std::fs::write(
            root.join("prisma/schema.prisma"),
            r#"
datasource db {
  provider = "postgresql"
  url      = "postgresql://lituser:litpw@127.0.0.1:5434/litdb" // trailing comment
}
"#,
        )
        .unwrap();

        // 2. Docker Compose with indent-aligned `-` lists under `ports:` / `environment:`.
        std::fs::write(
            root.join("docker-compose.yml"),
            "\u{feff}services:\n  db:\n    image: postgres:16\n    ports:\n    - \"5433:5432\"\n    environment:\n    - POSTGRES_USER=aligned\n    - POSTGRES_PASSWORD=alignedpw\n    - POSTGRES_DB=aligneddb\n",
        )
        .unwrap();

        // 3. UTF-8 BOM + empty password followed by `# comment` must NOT treat `# comment` as password.
        std::fs::write(
            root.join(".env"),
            "\u{feff}PGHOST=10.0.0.9\nPGUSER=bomuser\nPGPASSWORD= # comment only\nPGDATABASE=bomdb\n",
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        let prisma = report
            .candidates
            .iter()
            .find(|c| c.config.default_database.as_deref() == Some("litdb"))
            .expect("Prisma literal URL should be detected");
        assert_eq!(prisma.config.port, Some(5434));
        assert_eq!(prisma.secrets.password.as_deref(), Some("litpw"));

        let compose = report
            .candidates
            .iter()
            .find(|c| c.config.default_database.as_deref() == Some("aligneddb"))
            .expect("Compose indent-aligned lists should be detected");
        assert_eq!(compose.config.port, Some(5433));
        assert_eq!(compose.config.username.as_deref(), Some("aligned"));
        assert_eq!(compose.secrets.password.as_deref(), Some("alignedpw"));

        let bom = report
            .candidates
            .iter()
            .find(|c| c.config.default_database.as_deref() == Some("bomdb"))
            .expect("BOM-prefixed .env should be detected");
        assert!(bom.secrets.password.is_none());
        assert!(bom.needs_password);
    }

    #[test]
    fn detects_env_urls_from_engine_spec_schemes_and_default_ports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(".env"),
            "MSSQL_URL=mssql://sa:pw@db.internal/app\n\
             CH_URL=clickhouse://ch@analytics.internal/events\n\
             DUCK_URL=duckdb:./warehouse.duckdb\n\
             CACHE_URL=valkey://cache.internal/0\n\
             QUEUE_URL=keydb://queue.internal/0\n\
             FLY_URL=dragonfly://fly.internal/0\n",
        )
        .unwrap();

        let report = detect_project_connections(root, &[]);
        let ms = report
            .candidates
            .iter()
            .find(|c| c.config.engine == EngineKind::MsSql)
            .expect("MSSQL URL detected");
        assert_eq!(ms.config.port, Some(1433));

        let ch = report
            .candidates
            .iter()
            .find(|c| c.config.engine == EngineKind::ClickHouse)
            .expect("ClickHouse URL detected");
        assert_eq!(ch.config.port, Some(8123));

        for engine in [EngineKind::Valkey, EngineKind::KeyDb, EngineKind::Dragonfly] {
            let found = report.candidates.iter().find(|c| c.config.engine == engine);
            assert_eq!(found.and_then(|c| c.config.port), Some(6379), "{engine:?}");
        }

        let dk = report
            .candidates
            .iter()
            .find(|c| c.config.engine == EngineKind::DuckDb)
            .expect("DuckDB URL detected");
        assert!(
            dk.config
                .file_path
                .as_ref()
                .unwrap()
                .ends_with("warehouse.duckdb")
        );
    }
}
