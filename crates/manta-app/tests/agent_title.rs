use manta_app::agent::display_title;

#[test]
fn osc_title_wins_when_present() {
    assert_eq!(display_title(Some("dedupe emails"), "Claude Code"), "dedupe emails");
}

#[test]
fn empty_osc_title_falls_back_to_agent_label() {
    assert_eq!(display_title(Some("  "), "Claude Code"), "Claude Code");
    assert_eq!(display_title(None, "Claude Code 2"), "Claude Code 2");
}
