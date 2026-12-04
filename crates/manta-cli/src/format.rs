//! Human-readable rendering of bridge payloads.

use manta_core::driver::{QueryResult, SchemaResponse};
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
pub fn schema(r: &SchemaResponse) -> String {
    let s = &r.summary;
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
    if !r.routines.is_empty() {
        out.push_str("routines:\n");
    }
    for d in &r.routines {
        let i = &d.info;
        let schema = i
            .schema
            .as_deref()
            .map(|s| format!("{s}."))
            .unwrap_or_default();
        let on = i
            .table
            .as_deref()
            .map(|t| format!(" on {t}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} {schema}{}{on}\n",
            i.kind.as_str(),
            i.display_name()
        ));
        if let Some(def) = &d.definition {
            match &def.ddl {
                Some(ddl) => ddl
                    .lines()
                    .for_each(|l| out.push_str(&format!("    {l}\n"))),
                None => out.push_str("    (definition hidden: needs SHOW_ROUTINE or ownership)\n"),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{
        RoutineDefinition, RoutineDetail, RoutineInfo, RoutineKind, SchemaSummary,
    };

    #[test]
    fn format_schema_prints_routines() {
        let r = SchemaResponse {
            summary: SchemaSummary {
                database: "db".into(),
                objects: vec![],
            },
            routines: vec![RoutineDetail {
                info: RoutineInfo {
                    kind: RoutineKind::Trigger,
                    schema: Some("public".into()),
                    name: "audit".into(),
                    signature: None,
                    table: Some("public.orders".into()),
                },
                definition: Some(RoutineDefinition {
                    ddl: Some("CREATE TRIGGER audit ...".into()),
                    properties: vec![],
                }),
            }],
        };
        assert!(schema(&r).contains(
            "routines:\n  trigger public.audit on public.orders\n    CREATE TRIGGER audit ..."
        ));
    }
}
