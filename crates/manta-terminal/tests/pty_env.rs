//! Kept in its own test binary: it mutates the process environment, which must not race with
//! other tests spawning children.

use manta_core::agent::AgentLaunchSpec;
use manta_terminal::pty::{PtyEvent, PtySession};

#[test]
fn inherited_manta_vars_are_dropped_but_spec_vars_are_set() {
    // SAFETY: the only test in this binary, and set before any child is spawned.
    unsafe { std::env::set_var("MANTA_STALE", "stale-value") };

    // Prints presence only, never values, plus verifies spec PATH wins over inherited PATH.
    let script = r#"for v in MANTA_STALE MANTA_TOKEN; do
        if eval "[ -n \"\${$v+x}\" ]"; then echo "$v=present"; else echo "$v=absent"; fi
    done
    echo "PATH_VAL=$PATH""#;
    let custom_path = format!("/manta-test-bin:{}", std::env::var("PATH").unwrap_or_default());
    let spec = AgentLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: std::env::temp_dir(),
        env: vec![
            ("MANTA_TOKEN".into(), "spec-token".into()),
            ("PATH".into(), custom_path),
        ],
    };
    let session = PtySession::spawn(&spec, 80, 24).unwrap();
    let mut rx = session.events();

    // `Exited` is always the last event and follows the final `Dirty`.
    while !matches!(rx.blocking_recv(), Some(PtyEvent::Exited(_)) | None) {}
    let screen: String = session
        .snapshot()
        .lines
        .iter()
        .map(|l| l.iter().map(|c| c.ch).collect::<String>() + "\n")
        .collect();
    assert!(screen.contains("MANTA_STALE=absent"), "screen:\n{screen}");
    assert!(screen.contains("MANTA_TOKEN=present"), "screen:\n{screen}");
    assert!(screen.contains("PATH_VAL=/manta-test-bin:"), "screen:\n{screen}");
}
