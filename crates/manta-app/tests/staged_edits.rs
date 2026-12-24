use manta_app::grid::check_filter;
use manta_app::state::StagedEdits;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{CellEdit, Value};

fn pk(id: i64) -> Vec<(String, Value)> {
    vec![("id".into(), Value::Int(id))]
}

#[test]
fn stage_two_cells_preview_discard_commit() {
    let mut staged = StagedEdits::default();
    staged.stage(pk(1), "kind", Value::Text("signup".into()));
    staged.stage(pk(2), "amount", Value::Float(9.5));
    assert_eq!(staged.len(), 2);
    assert_eq!(
        staged.get(&pk(1), "kind"),
        Some(&Value::Text("signup".into()))
    );

    let preview = staged.preview_sql(EngineKind::Sqlite, "events");
    assert_eq!(preview.len(), 2);
    assert!(
        preview[0].starts_with(r#"UPDATE "events" SET "kind" = ? WHERE "id" = ?"#),
        "{preview:?}"
    );
    assert!(preview[0].contains("'signup', 1"), "{preview:?}");
    assert!(
        preview[1].starts_with(r#"UPDATE "events" SET "amount" = ? WHERE "id" = ?"#),
        "{preview:?}"
    );

    // Discard restores: nothing is staged any more.
    staged.discard();
    assert!(staged.is_empty());
    assert_eq!(staged.get(&pk(1), "kind"), None);
    assert!(staged.preview_sql(EngineKind::Sqlite, "events").is_empty());

    // Commit path: take hands over every edit in staging order and empties the set.
    staged.stage(pk(1), "kind", Value::Text("a".into()));
    staged.stage(pk(2), "kind", Value::Text("b".into()));
    let edits = staged.take();
    assert_eq!(
        edits,
        vec![
            CellEdit {
                primary_key: pk(1),
                column: "kind".into(),
                new_value: Value::Text("a".into()),
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
            },
            CellEdit {
                primary_key: pk(2),
                column: "kind".into(),
                new_value: Value::Text("b".into()),
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
            },
        ]
    );
    assert!(staged.is_empty());
}

#[test]
fn restaging_a_cell_replaces_and_original_value_unstages() {
    let mut staged = StagedEdits::default();
    staged.stage(pk(1), "kind", Value::Text("a".into()));
    staged.stage(pk(1), "kind", Value::Text("b".into()));
    assert_eq!(staged.len(), 1);
    assert_eq!(staged.get(&pk(1), "kind"), Some(&Value::Text("b".into())));

    let original = Value::Text("orig".into());
    staged.stage_against_original(pk(1), "kind", Value::Text("orig".into()), &original);
    assert!(staged.is_empty());
    staged.stage_against_original(pk(1), "kind", Value::Null, &original);
    assert_eq!(staged.get(&pk(1), "kind"), Some(&Value::Null));
}

#[test]
fn postgres_preview_qualifies_the_schema() {
    let mut staged = StagedEdits::default();
    staged.stage(pk(7), "name", Value::Null);
    let preview = staged.preview_sql(EngineKind::Postgres, "public.users");
    assert!(
        preview[0].starts_with(r#"UPDATE "public"."users" SET "name" = $1 WHERE "id" = $2"#),
        "{preview:?}"
    );
    assert!(preview[0].contains("NULL, 7"), "{preview:?}");
}

#[test]
fn grid_filter_goes_through_policy() {
    let check = |filter: &str| {
        check_filter(
            EngineKind::Sqlite,
            AccessMode::AutoApprove,
            "events",
            filter,
        )
    };
    let err = check("id = 1; DELETE FROM users").expect_err("must be rejected");
    assert!(err.contains("not read-only"), "{err}");
    assert!(check("1 = 1; SET x = 1").is_err());
    assert_eq!(check("  "), Ok(None));
    assert_eq!(check(" amount > 10 "), Ok(Some("amount > 10".into())));
}
