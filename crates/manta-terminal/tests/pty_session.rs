use std::time::{Duration, Instant};

use manta_core::agent::AgentLaunchSpec;
use manta_terminal::pty::{PtyEvent, PtySession, TerminalSnapshot};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

fn spec(program: &str, args: &[&str]) -> AgentLaunchSpec {
    AgentLaunchSpec {
        program: program.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: std::env::temp_dir(),
        // On Windows portable-pty rebuilds PATH from the registry, which may miss the POSIX
        // tools (sh, seq, stty) these tests rely on; pass the test process PATH through.
        env: vec![("PATH".into(), std::env::var("PATH").unwrap_or_default())],
    }
}

fn text(snap: &TerminalSnapshot) -> String {
    snap.lines
        .iter()
        .map(|line| line.iter().map(|c| c.ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits (driven by `Dirty` events) until the visible screen contains `needle`.
async fn wait_for_text(session: &PtySession, rx: &mut UnboundedReceiver<PtyEvent>, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if text(&session.snapshot()).contains(needle) {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match timeout(left, rx.recv()).await {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => panic!(
                "never saw {needle:?}; screen:\n{}",
                text(&session.snapshot())
            ),
        }
    }
}

async fn wait_for_exit(rx: &mut UnboundedReceiver<PtyEvent>) -> (usize, Option<i32>) {
    let mut dirty = 0;
    loop {
        match timeout(Duration::from_secs(10), rx.recv()).await {
            Ok(Some(PtyEvent::Dirty)) => dirty += 1,
            Ok(Some(PtyEvent::Exited(code))) => return (dirty, code),
            Ok(None) => panic!("event channel closed before Exited"),
            Err(_) => panic!("timed out waiting for Exited"),
        }
    }
}

#[tokio::test]
async fn spawn_captures_output_and_resizes() {
    let session = PtySession::spawn(
        &spec("sh", &["-c", "printf 'hello-manta\\n'; read _; stty size"]),
        80,
        24,
    )
    .unwrap();
    let mut rx = session.events();
    assert!(session.is_alive());
    assert!(session.child_pid().is_some());

    wait_for_text(&session, &mut rx, "hello-manta").await;
    let snap = session.snapshot();
    assert_eq!((snap.cols, snap.rows), (80, 24));
    assert_eq!(snap.lines.len(), 24);
    assert!(snap.lines.iter().all(|l| l.len() == 80));

    session.resize(100, 30).unwrap();
    let snap = session.snapshot();
    assert_eq!((snap.cols, snap.rows), (100, 30));
    assert_eq!(snap.lines.len(), 30);
    assert!(snap.lines.iter().all(|l| l.len() == 100));

    // The child sees the new size through the PTY.
    session.write_input(b"\r");
    wait_for_text(&session, &mut rx, "30 100").await;

    let (_, code) = wait_for_exit(&mut rx).await;
    assert_eq!(code, Some(0));
    assert!(!session.is_alive());
}

#[tokio::test]
async fn burst_is_coalesced_without_losing_tail() {
    let session = PtySession::spawn(&spec("seq", &["1", "5000"]), 80, 24).unwrap();
    let mut rx = session.events();
    let (dirty, code) = wait_for_exit(&mut rx).await;
    assert_eq!(code, Some(0));
    eprintln!("burst: {dirty} Dirty events");
    assert!(dirty >= 1, "expected at least one Dirty event");
    assert!(dirty < 500, "burst produced {dirty} Dirty events");
    let screen = text(&session.snapshot());
    assert!(screen.contains("5000"), "tail lost; screen:\n{screen}");
}

#[tokio::test]
async fn last_line_text_is_the_bottom_non_blank_line() {
    let session = PtySession::spawn(&spec("sh", &["-c", "echo first; echo footer-line"]), 80, 24)
        .unwrap();
    let mut rx = session.events();
    wait_for_exit(&mut rx).await;
    assert_eq!(session.last_line_text(), "footer-line");
}

#[tokio::test]
async fn events_can_be_taken_once() {
    let session = PtySession::spawn(&spec("sh", &["-c", "exit 3"]), 80, 24).unwrap();
    let mut first = session.events();
    let mut second = session.events();
    assert_eq!(second.recv().await, None, "second receiver must be closed");
    let (_, code) = wait_for_exit(&mut first).await;
    assert_eq!(code, Some(3));
}

#[cfg(unix)]
#[test]
fn drop_kills_and_reaps_child() {
    let session = PtySession::spawn(&spec("sleep", &["60"]), 80, 24).unwrap();
    let pid = session.child_pid().expect("child pid") as libc::pid_t;
    assert!(session.is_alive());
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "child should be running");

    drop(session);

    let deadline = Instant::now() + Duration::from_millis(500);
    // `kill(pid, 0)` keeps succeeding for a zombie, so this also proves the child was reaped.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "child {pid} still exists 500ms after drop"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn session_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PtySession>();
}

#[cfg(unix)]
#[test]
fn drop_escalates_to_sigkill_when_sighup_is_ignored() {
    // An ignored signal disposition survives exec, so `sleep` itself ignores SIGHUP.
    let session =
        PtySession::spawn(&spec("sh", &["-c", "trap '' HUP; exec sleep 60"]), 80, 24).unwrap();
    let pid = session.child_pid().expect("child pid") as libc::pid_t;
    std::thread::sleep(Duration::from_millis(100)); // let the trap and exec happen

    let started = Instant::now();
    drop(session);
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "child {pid} survived drop"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn osc_title_is_captured() {
    let session = PtySession::spawn(
        &spec("sh", &["-c", "printf '\\033]0;dedupe emails\\007'; sleep 1"]),
        80,
        24,
    )
    .unwrap();
    let mut rx = session.events();
    let _ = timeout(Duration::from_secs(5), rx.recv()).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.title().as_deref() != Some("dedupe emails") {
        assert!(Instant::now() < deadline, "title: {:?}", session.title());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
