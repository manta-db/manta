//! Pure agent status reducer: hooks, terminal titles, approvals and "being looked at" fold into one state.

const SPIN_WINDOW_MS: u64 = 1500;
const STALE_MS: u64 = 5000;
const LOOKED_MS: u64 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    NeedsYou,
    Done,
    Working,
    Idle,
    Exited,
}

impl AgentState {
    pub fn rank(self) -> u8 {
        match self {
            Self::NeedsYou => 5,
            Self::Done => 4,
            Self::Working => 3,
            Self::Idle => 2,
            Self::Exited => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Done => "Done",
            Self::Working => "Working",
            Self::Idle => "Idle",
            Self::Exited => "Exited",
        }
    }
}

/// A change from `before` to `after` that puts the agent in front of the user: a settled tab
/// must return to the row.
pub fn turned_needs_you(before: AgentState, after: AgentState) -> bool {
    before != AgentState::NeedsYou && after == AgentState::NeedsYou
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported {
    Working,
    NeedsYou,
    Idle,
}

impl From<manta_core::ipc::ReportedStatus> for Reported {
    fn from(s: manta_core::ipc::ReportedStatus) -> Self {
        use manta_core::ipc::ReportedStatus as R;
        match s {
            R::Working => Self::Working,
            R::NeedsYou => Self::NeedsYou,
            R::Idle => Self::Idle,
        }
    }
}

/// Which states an agent kind's hooks report; the rest come from the title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookCoverage {
    pub working: bool,
    pub needs_you: bool,
    pub idle: bool,
}

impl HookCoverage {
    pub const CLAUDE: Self = Self {
        working: true,
        needs_you: true,
        idle: true,
    };
    pub const CODEX: Self = Self {
        working: false,
        needs_you: false,
        idle: true,
    };
    pub const NONE: Self = Self {
        working: false,
        needs_you: false,
        idle: false,
    };
}

/// Splits a leading spinner mark (followed by whitespace, with text after it) off a title.
fn split_mark(title: &str) -> Option<(char, &str)> {
    let mut chars = title.chars();
    let c = chars.next()?;
    let spinner = matches!(c,
        '\u{2800}'..='\u{28ff}' | '\u{00b7}' | '\u{2722}' | '\u{2733}' | '\u{2736}' | '\u{273b}'
        | '\u{273d}' | '\u{25d0}'..='\u{25d3}');
    let rest = chars.as_str();
    let trimmed = rest.trim_start();
    (spinner && trimmed.len() < rest.len() && !trimmed.is_empty()).then_some((c, trimmed))
}

pub fn strip_status_mark(title: &str) -> &str {
    split_mark(title).map_or(title, |(_, rest)| rest)
}

pub fn title_says_working_word(title: &str) -> bool {
    title.starts_with("✦ Working") || title.starts_with("[ ! ]") || title.starts_with("[ . ]")
}

pub struct StatusTracker {
    coverage: HookCoverage,
    hook: Option<Reported>,
    have_title: bool,
    mark: Option<char>,
    last_spin: Option<u64>,
    word_working: bool,
    // Set by an Idle hook so a still-animating title does not re-enter Working until it spins again.
    title_muted: bool,
    approval: bool,
    exited: bool,
    looked: bool,
    looked_since: Option<u64>,
    was_working: bool,
    done: bool,
    state: AgentState,
    changed_at: u64,
}

impl StatusTracker {
    pub fn new(coverage: HookCoverage, now: u64) -> Self {
        Self {
            coverage,
            hook: None,
            have_title: false,
            mark: None,
            last_spin: None,
            word_working: false,
            title_muted: false,
            approval: false,
            exited: false,
            looked: false,
            looked_since: None,
            was_working: false,
            done: false,
            state: AgentState::Idle,
            changed_at: now,
        }
    }

    pub fn on_title(&mut self, title: &str, now: u64) {
        let mark = split_mark(title).map(|(c, _)| c);
        if self.have_title && mark.is_some() && mark != self.mark {
            self.last_spin = Some(now);
            self.title_muted = false;
        }
        self.have_title = true;
        self.mark = mark;
        let word = title_says_working_word(title);
        if word && !self.word_working {
            self.title_muted = false;
        }
        self.word_working = word;
        self.update(now);
    }

    pub fn on_hook(&mut self, r: Reported, now: u64) {
        let covered = match r {
            Reported::Working => self.coverage.working,
            Reported::NeedsYou => self.coverage.needs_you,
            Reported::Idle => self.coverage.idle,
        };
        if covered && !self.exited {
            self.hook = Some(r);
            self.title_muted = r == Reported::Idle;
            self.update(now);
        }
    }

    pub fn on_exit(&mut self, now: u64) {
        self.exited = true;
        self.update(now);
    }

    pub fn set_approval_pending(&mut self, pending: bool, now: u64) {
        self.approval = pending;
        self.update(now);
    }

    pub fn set_looked(&mut self, looked: bool, now: u64) {
        if looked != self.looked {
            self.looked = looked;
            self.looked_since = looked.then_some(now);
        }
        self.update(now);
    }

    pub fn tick(&mut self, now: u64) -> bool {
        self.update(now)
    }

    pub fn state(&self) -> AgentState {
        self.state
    }

    pub fn changed_at(&self) -> u64 {
        self.changed_at
    }

    fn spinning(&self, now: u64) -> bool {
        self.last_spin
            .is_some_and(|t| now.saturating_sub(t) < SPIN_WINDOW_MS)
    }

    fn base_working(&self, now: u64) -> bool {
        if self.coverage.working {
            // Stale guard: Esc-interrupted Claude fires no Stop, so trust the hook only while the title is alive.
            let stale = self
                .last_spin
                .is_some_and(|t| now.saturating_sub(t) >= STALE_MS);
            self.hook == Some(Reported::Working) && !stale
        } else {
            !self.title_muted && (self.spinning(now) || self.word_working)
        }
    }

    fn update(&mut self, now: u64) -> bool {
        let working = self.base_working(now);
        if working {
            self.was_working = true;
            self.done = false;
        } else if self.was_working {
            self.was_working = false;
            self.done = !self.looked;
        }
        if self.done
            && self
                .looked_since
                .is_some_and(|t| now.saturating_sub(t) >= LOOKED_MS)
        {
            self.done = false;
        }
        let state = if self.approval {
            AgentState::NeedsYou
        } else if self.exited {
            AgentState::Exited
        } else if self.coverage.needs_you && self.hook == Some(Reported::NeedsYou) {
            AgentState::NeedsYou
        } else if working {
            AgentState::Working
        } else if self.done {
            AgentState::Done
        } else {
            AgentState::Idle
        };
        let changed = state != self.state;
        if changed {
            self.state = state;
            self.changed_at = now;
        }
        changed
    }
}
