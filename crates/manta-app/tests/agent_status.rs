use manta_app::agent_status::*;

fn claude() -> StatusTracker {
    StatusTracker::new(HookCoverage::CLAUDE, 0)
}

#[test]
fn strip_status_mark_drops_claude_star_and_braille() {
    assert_eq!(strip_status_mark("✳ fix search"), "fix search");
    assert_eq!(strip_status_mark("⠋ Thinking"), "Thinking");
    assert_eq!(strip_status_mark("[web] login"), "[web] login");
    assert_eq!(strip_status_mark("✓ build"), "✓ build");
}

#[test]
fn static_star_is_not_working() {
    let mut t = StatusTracker::new(HookCoverage::NONE, 0);
    t.on_title("✳ x", 0);
    t.tick(2000);
    assert_eq!(t.state(), AgentState::Idle);
}

#[test]
fn spinning_title_is_working() {
    let mut t = StatusTracker::new(HookCoverage::NONE, 0);
    t.on_title("✢ x", 0);
    t.on_title("✳ x", 100);
    t.tick(200);
    assert_eq!(t.state(), AgentState::Working);
    t.tick(1599);
    assert_eq!(t.state(), AgentState::Working);
    t.tick(1800);
    assert_eq!(t.state(), AgentState::Done);
}

#[test]
fn gemini_and_codex_words_count_as_working() {
    assert!(title_says_working_word("✦ Working on it"));
    assert!(title_says_working_word("[ ! ] task"));
    assert!(title_says_working_word("[ . ] task"));
    assert!(!title_says_working_word("✦ Ready"));
    let mut t = StatusTracker::new(HookCoverage::NONE, 0);
    t.on_title("[ ! ] task", 0);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn hook_wins_for_covered_states() {
    let mut t = claude();
    t.on_title("✳ x", 0);
    t.on_hook(Reported::Working, 10);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn codex_working_comes_from_title_idle_from_hook() {
    let mut t = StatusTracker::new(HookCoverage::CODEX, 0);
    t.on_title("⠋ x", 0);
    t.on_title("⠙ x", 100);
    assert_eq!(t.state(), AgentState::Working);
    t.on_hook(Reported::Idle, 200);
    assert_eq!(t.state(), AgentState::Done);
}

#[test]
fn finish_while_looked_goes_idle() {
    let mut t = claude();
    t.set_looked(true, 0);
    t.on_hook(Reported::Working, 10);
    t.on_hook(Reported::Idle, 20);
    assert_eq!(t.state(), AgentState::Idle);
}

#[test]
fn done_turns_idle_after_looking_1500ms() {
    let mut t = claude();
    t.on_hook(Reported::Working, 0);
    t.on_hook(Reported::Idle, 10);
    assert_eq!(t.state(), AgentState::Done);
    t.set_looked(true, 100);
    assert!(!t.tick(1599));
    assert_eq!(t.state(), AgentState::Done);
    assert!(t.tick(1600));
    assert_eq!(t.state(), AgentState::Idle);
}

#[test]
fn approval_pending_overrides_everything() {
    let mut t = claude();
    t.on_hook(Reported::Working, 0);
    t.set_approval_pending(true, 50);
    assert_eq!(t.state(), AgentState::NeedsYou);
    assert_eq!(t.changed_at(), 50);
    t.set_approval_pending(false, 80);
    assert_eq!(t.state(), AgentState::Working);
    assert_eq!(t.changed_at(), 80);
}

#[test]
fn post_tool_use_clears_needs_you() {
    let mut t = claude();
    t.on_hook(Reported::NeedsYou, 0);
    assert_eq!(t.state(), AgentState::NeedsYou);
    t.on_hook(Reported::Working, 1);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn hook_working_goes_idle_when_title_stops_spinning() {
    let mut t = claude();
    t.on_title("✢ x", 0);
    t.on_title("✳ x", 1000);
    t.on_hook(Reported::Working, 1000);
    t.tick(5999);
    assert_eq!(t.state(), AgentState::Working);
    t.tick(6000);
    assert_eq!(t.state(), AgentState::Done);
}

#[test]
fn stale_guard_needs_a_spinner_seen() {
    let mut t = claude();
    t.on_title("✳ x", 0);
    t.on_hook(Reported::Working, 0);
    t.tick(60_000);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn exited_is_final() {
    let mut t = claude();
    t.on_exit(0);
    t.on_hook(Reported::Working, 1);
    assert_eq!(t.state(), AgentState::Exited);
}

#[test]
fn ranks_and_labels() {
    assert_eq!(AgentState::NeedsYou.rank(), 5);
    assert_eq!(AgentState::Exited.rank(), 1);
    assert_eq!(AgentState::NeedsYou.label(), "Needs you");
}

#[test]
fn approval_pending_beats_exited() {
    let mut t = claude();
    t.on_exit(0);
    t.set_approval_pending(true, 5);
    assert_eq!(t.state(), AgentState::NeedsYou);
    t.set_approval_pending(false, 6);
    assert_eq!(t.state(), AgentState::Exited);
}

#[test]
fn codex_word_title_restarts_working_after_idle_hook() {
    let mut t = StatusTracker::new(HookCoverage::CODEX, 0);
    t.on_title("[ ! ] a", 0);
    assert_eq!(t.state(), AgentState::Working);
    t.on_hook(Reported::Idle, 10);
    assert_eq!(t.state(), AgentState::Done);
    t.on_title("b", 20);
    t.on_title("[ ! ] c", 30);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn turned_needs_you_only_on_the_transition() {
    use AgentState::*;
    assert!(turned_needs_you(Working, NeedsYou));
    assert!(turned_needs_you(Idle, NeedsYou));
    assert!(!turned_needs_you(NeedsYou, NeedsYou));
    assert!(!turned_needs_you(NeedsYou, Working));
    assert!(!turned_needs_you(Working, Done));
}

#[test]
fn user_input_clears_hook_needs_you() {
    let mut t = claude();
    t.on_hook(Reported::Working, 0);
    t.on_hook(Reported::NeedsYou, 10);
    assert_eq!(t.state(), AgentState::NeedsYou);
    t.on_user_input(30);
    assert_eq!(t.state(), AgentState::Done);
    t.on_hook(Reported::NeedsYou, 40);
    t.set_looked(true, 50);
    t.on_user_input(60);
    t.tick(1550);
    assert_eq!(t.state(), AgentState::Idle);
}

#[test]
fn user_input_keeps_approval_needs_you() {
    let mut t = claude();
    t.set_approval_pending(true, 0);
    t.on_user_input(10);
    assert_eq!(t.state(), AgentState::NeedsYou);
}

#[test]
fn spin_after_hook_needs_you_clears_it() {
    let mut t = claude();
    t.on_title("✳ x", 0);
    t.on_hook(Reported::NeedsYou, 10);
    assert_eq!(t.state(), AgentState::NeedsYou);
    t.on_title("✢ x", 20);
    assert_eq!(t.state(), AgentState::Working);
    t.on_hook(Reported::NeedsYou, 30);
    t.on_user_input(40);
    assert_eq!(t.state(), AgentState::Done);
    t.on_title("✳ x", 50);
    assert_eq!(t.state(), AgentState::Working);
}

#[test]
fn claude_uses_title_until_first_hook() {
    let mut t = claude();
    t.on_title("✢ x", 0);
    t.on_title("✳ x", 100);
    assert_eq!(t.state(), AgentState::Working);
    t.on_hook(Reported::Idle, 200);
    assert_eq!(t.state(), AgentState::Done);
    t.on_title("✢ x", 300);
    assert_eq!(t.state(), AgentState::Done);
}

#[test]
fn fresh_working_hook_not_stale_immediately() {
    let mut t = claude();
    t.on_hook(Reported::Idle, 0);
    t.on_title("✢ x", 0);
    t.on_title("✳ x", 100);
    t.on_hook(Reported::Working, 100);
    t.tick(5100);
    assert_eq!(t.state(), AgentState::Done);
    t.on_hook(Reported::Working, 9000);
    assert_eq!(t.state(), AgentState::Working);
    t.tick(13_999);
    assert_eq!(t.state(), AgentState::Working);
    t.tick(14_000);
    assert_eq!(t.state(), AgentState::Done);
}

#[test]
fn strip_status_mark_drops_gemini_and_codex_marks() {
    assert_eq!(strip_status_mark("✦ Working (repo)"), "Working (repo)");
    assert_eq!(strip_status_mark("[ ! ] fix tests"), "fix tests");
    assert_eq!(strip_status_mark("[ . ] fix tests"), "fix tests");
    assert_eq!(strip_status_mark("[ ! ] "), "[ ! ] ");
    assert_eq!(strip_status_mark("[web] login"), "[web] login");
}

#[test]
fn antigravity_footer_marks_working() {
    // agy sets no terminal title; its footer reads "esc to cancel" only while generating.
    assert!(footer_says_working("esc to cancel                     Gemini 4 Hydrogen · high"));
    assert!(!footer_says_working("? for shortcuts                   Gemini 4 Hydrogen · high"));
    assert!(!footer_says_working(""));
}

#[test]
fn screen_working_drives_state_for_title_less_agents() {
    let mut t = StatusTracker::new(HookCoverage::NONE, 0);
    t.on_screen_working(true, 0);
    assert_eq!(t.state(), AgentState::Working);
    t.on_screen_working(false, 3000);
    assert_eq!(t.state(), AgentState::Done);
}
