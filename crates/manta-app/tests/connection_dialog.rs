use manta_app::connection_dialog::{
    FormTab, Picker, ResultTone, TabMarker, TestResult, TestState, first_error_tab, tab_marker,
    tabs_for, test_result,
};
use manta_app::form::{ConnectionForm, Field, FieldError, FormKind, TunnelMode};
use manta_core::MantaError;
use manta_core::connection::{AccessMode, EngineKind};
use manta_drivers::manager::TestOutcome;

fn error(field: Field) -> FieldError {
    FieldError {
        field,
        message: "x".into(),
    }
}

#[test]
fn typing_makes_first_match_current() {
    let mut p = Picker::default();
    p.set_query("pg");
    assert_eq!(p.current(), Some(EngineKind::Postgres));
    p.set_query("zzz");
    assert_eq!(p.current(), None);
    p.select(EngineKind::MySql);
    p.set_query("");
    assert_eq!(p.current(), Some(EngineKind::MySql));
}

#[test]
fn step_clamps_in_list_order() {
    let mut p = Picker::default();
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Sqlite));
    p.step(-1);
    assert_eq!(p.current(), Some(EngineKind::Sqlite));
    p.step(1);
    p.step(1);
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::MariaDb));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::MsSql));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::DuckDb));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::ClickHouse));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Redshift));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Doris));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::StarRocks));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::QuestDb));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Trino));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Presto));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Druid));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Pinot));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Snowflake));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::BigQuery));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Databricks));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Athena));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::MongoDb));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Redis));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Valkey));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::KeyDb));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Dragonfly));
    p.step(1);
    assert_eq!(p.current(), Some(EngineKind::Dragonfly));
}

#[test]
fn step_from_nothing_backwards_picks_last() {
    let mut p = Picker::default();
    p.step(-1);
    assert_eq!(p.current(), Some(EngineKind::Dragonfly));
}

#[test]
fn headings_only_when_categories_mix() {
    // DuckDB (Analytics) joins the relational engines.
    assert!(Picker::default().show_headings());
    let mut p = Picker::default();
    p.set_query("mysql");
    assert!(!p.show_headings());
}

#[test]
fn tabs_per_kind() {
    assert_eq!(
        tabs_for(FormKind::Server),
        [
            FormTab::General,
            FormTab::Ssh,
            FormTab::Tls,
            FormTab::Safety
        ]
    );
    assert_eq!(
        tabs_for(FormKind::File),
        [FormTab::General, FormTab::Safety]
    );
    assert_eq!(
        manta_app::connection_dialog::tabs_for_engine(EngineKind::Sqlite),
        [FormTab::General, FormTab::Ssh, FormTab::Safety]
    );
    assert_eq!(
        manta_app::connection_dialog::tabs_for_engine(EngineKind::DuckDb),
        [FormTab::General, FormTab::Safety]
    );
    assert_eq!(
        manta_app::connection_dialog::tabs_for_engine(EngineKind::Snowflake),
        [FormTab::General, FormTab::Tls, FormTab::Safety]
    );
}

#[test]
fn error_marker_beats_on() {
    let mut form = ConnectionForm::new(EngineKind::Postgres);
    form.tunnel_mode = TunnelMode::Ssh;
    assert_eq!(
        tab_marker(&form, &[error(Field::SshHost)], FormTab::Ssh),
        TabMarker::Error
    );
    assert_eq!(tab_marker(&form, &[], FormTab::Ssh), TabMarker::On);
    form.tunnel_mode = TunnelMode::Command;
    assert_eq!(tab_marker(&form, &[], FormTab::Ssh), TabMarker::On);
    assert_eq!(
        tab_marker(&form, &[error(Field::TunnelCommand)], FormTab::Ssh),
        TabMarker::Error
    );
    assert_eq!(FormTab::Ssh.label(), "Tunnel");
    assert_eq!(tab_marker(&form, &[], FormTab::Tls), TabMarker::None);
    assert_eq!(tab_marker(&form, &[], FormTab::Safety), TabMarker::None);
    form.access_mode = AccessMode::ReadOnly;
    assert_eq!(tab_marker(&form, &[], FormTab::Safety), TabMarker::On);
    assert_eq!(tab_marker(&form, &[], FormTab::General), TabMarker::None);
}

#[test]
fn first_error_tab_follows_tab_order() {
    assert_eq!(
        first_error_tab(
            FormKind::Server,
            &[error(Field::TlsClientKey), error(Field::Name)]
        ),
        Some(FormTab::General)
    );
    assert_eq!(
        first_error_tab(FormKind::Server, &[error(Field::TlsClientKey)]),
        Some(FormTab::Tls)
    );
    assert_eq!(first_error_tab(FormKind::Server, &[]), None);
}

#[test]
fn stale_test_result_is_dropped() {
    let mut s = TestState::default();
    let a = s.start();
    let b = s.start();
    assert!(s.running());
    assert!(!s.finish(a));
    assert!(s.running());
    assert!(s.finish(b));
    assert!(!s.running());
}

#[test]
fn edit_invalidates_running_test() {
    let mut s = TestState::default();
    let a = s.start();
    s.invalidate();
    assert!(!s.finish(a));
    assert!(!s.running());
}

#[test]
fn test_result_texts() {
    assert_eq!(
        test_result(&Ok(TestOutcome::Connected { elapsed_ms: 38 })),
        TestResult::Line(ResultTone::Success, "✓ Connected · 38 ms".into())
    );
    assert_eq!(
        test_result(&Ok(TestOutcome::FileMissing)),
        TestResult::Line(
            ResultTone::Warning,
            "File not found — it will be created when you first connect".into()
        )
    );
    assert_eq!(
        test_result(&Err(MantaError::Connection("refused\nmore".into()))),
        TestResult::Line(ResultTone::Danger, "connection error: refused\nmore".into())
    );
    let host_key = test_result(&Err(MantaError::SshHostKeyUnknown {
        host: "h".into(),
        port: 22,
        fingerprint: "SHA256:x".into(),
        public_key_openssh: "ssh-ed25519 AAAA".into(),
    }));
    assert!(matches!(host_key, TestResult::HostKey { port: 22, .. }));
}

#[test]
fn sub_millisecond_test_reads_under_one() {
    assert_eq!(
        test_result(&Ok(TestOutcome::Connected { elapsed_ms: 0 })),
        TestResult::Line(ResultTone::Success, "✓ Connected · <1 ms".into())
    );
}

#[test]
fn agent_query_timeout_error_lives_on_the_safety_tab() {
    for kind in [FormKind::Server, FormKind::File] {
        assert_eq!(
            first_error_tab(kind, &[error(Field::AgentQueryTimeout)]),
            Some(FormTab::Safety)
        );
    }
}

#[test]
fn jump_and_command_tunnel_errors_live_on_tunnel_tab() {
    for field in [
        Field::JumpHost,
        Field::JumpPort,
        Field::JumpUsername,
        Field::JumpKeyPath,
        Field::TunnelCommand,
        Field::TunnelLocalPort,
        Field::TunnelReadyTimeout,
    ] {
        assert_eq!(
            first_error_tab(FormKind::Server, &[error(field)]),
            Some(FormTab::Ssh),
            "{field:?}"
        );
    }
}
