//! Human-readable rendering of bridge payloads.

use manta_core::driver::{QueryResult, SchemaSummary};
use manta_core::ipc::StatusPayload;
/// Aligned text table followed by a row-count footer.
pub fn table(result: &QueryResult) -> String {
    let headers: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
    let rows: Vec<Vec<String>> = result
        .rows
        .iter()
        .map(|r| r.iter().map(ToString::to_string).collect())
        .collect();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (i, c) in row.iter().enumerate() {
            if i >= widths.len() {
                widths.push(0);
            }
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let parts: Vec<String> = widths
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let c = cells.get(i).copied().unwrap_or("");
                format!("{c:<w$}")
            })
            .collect();
        format!("{}\n", parts.join("  ").trim_end())
    };
    let mut out = String::new();
    if !headers.is_empty() {
        out.push_str(&line(headers));
        let rule: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
        out.push_str(&line(rule.iter().map(String::as_str).collect()));
    }
    for row in &rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
    }
    out.push_str(&format!(
        "({} row{}{}, {} ms)\n",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" },
        if result.truncated { ", truncated" } else { "" },
        result.execution_time_ms
    ));
    out
}

/// `key: value` lines.
pub fn status(s: &StatusPayload) -> String {
    format!(
        "connection: {}\nengine: {:?}\ndatabase: {}\naccess_mode: {:?}\nenv: {:?}\n",
        s.connection_name, s.engine, s.database, s.access_mode, s.env_tag
    )
}

/// One block per object with its columns.
pub fn schema(s: &SchemaSummary) -> String {
    let mut out = format!("database: {}\n", s.database);
    for o in &s.objects {
        let name = match &o.schema {
            Some(schema) => format!("{schema}.{}", o.name),
            None => o.name.clone(),
        };
        out.push_str(&format!("{} {}\n", o.kind, name));
        for c in &o.columns {
            out.push_str(&format!(
                "  {} {}{}{}\n",
                c.name,
                c.data_type,
                if c.is_primary_key { " PK" } else { "" },
                if c.nullable { "" } else { " NOT NULL" }
            ));
        }
    }
    out
}
