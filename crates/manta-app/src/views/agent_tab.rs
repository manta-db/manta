//! An embedded AI agent: its terminal, the bridge token it was launched with, and the status
//! strip (connection/database, working directory, access mode, environment) shown above it.

use std::path::PathBuf;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::TabId;
use manta_app::ui::chrome::env_label;
use manta_app::ui::tokens::{Palette, env_color};
use manta_core::agent::AgentKind;
use manta_core::connection::{AccessMode, EnvTag, WorktreeKey};
use manta_terminal::view::TerminalView;

/// What the status strip shows; fixed at launch, like the token's scope.
pub struct AgentStatus {
    pub connection_name: String,
    pub database: String,
    pub cwd: PathBuf,
    /// The agent runs in the connection's bound repository (else a scratch directory).
    pub in_repo: bool,
    pub access_mode: AccessMode,
    pub env_tag: EnvTag,
    /// No `manta` binary next to the app, so the agent cannot reach the bridge.
    pub cli_missing: bool,
}

/// A running (or exited) agent. Owned by the shell, keyed by `agent_session_id`, so switching
/// worktree or hiding the tab never drops the PTY. Deliberately not `Debug`: holds the token.
pub struct AgentTab {
    pub worktree: WorktreeKey,
    pub tab: TabId,
    pub kind: AgentKind,
    pub agent_name: &'static str,
    /// Bridge session token; revoked when the tab closes or the agent exits. Never logged.
    pub token: String,
    pub terminal: Entity<TerminalView>,
    pub status: AgentStatus,
    /// `Some` once the agent process exited (see [`TerminalView::exit_status`]).
    pub exit: Option<Option<i32>>,
    /// Watches the terminal for the agent's exit.
    pub _exit_watch: Subscription,
}

impl AgentTab {
    /// Tab label: `name` (the agent name, numbered within its worktree), plus how it exited
    /// once it has.
    pub fn label(&self, name: &str) -> String {
        match self.exit {
            None => name.to_string(),
            Some(Some(code)) => format!("{name} — exited (code {code})"),
            Some(None) => format!("{name} — exited"),
        }
    }

    /// Status strip above the terminal, then the terminal itself.
    pub fn render(&self, p: &Palette) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.status_strip(p))
            .when(self.status.cli_missing, |d| {
                d.child(
                    strip(p)
                        .text_color(rgb(p.warning))
                        .child("`manta` CLI not found next to the app — build it with `cargo build -p manta-cli`"),
                )
            })
            .child(div().flex_1().min_h_0().child(self.terminal.clone()))
    }

    fn status_strip(&self, p: &Palette) -> Div {
        let s = &self.status;
        let place = if s.in_repo { "repo" } else { "scratch" };
        strip(p)
            .text_color(rgb(p.muted))
            .child(
                div()
                    .flex_none()
                    .child(format!("{} / {}", s.connection_name, s.database)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{place}: {}", s.cwd.display())),
            )
            .child(div().flex_none().child(access_mode_label(s.access_mode)))
            .child(
                div()
                    .flex_none()
                    .px_1p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(env_color(s.env_tag)))
                    // Environment colours are not AA as text; the border carries the hue.
                    .text_color(rgb(p.text))
                    .child(env_label(s.env_tag)),
            )
    }
}

fn strip(p: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .px_3()
        .py_1()
        .bg(rgb(p.tabbar))
        .border_b_1()
        .border_color(rgb(p.border))
        .text_xs()
}

fn access_mode_label(mode: AccessMode) -> &'static str {
    match mode {
        AccessMode::ReadOnly => "read-only",
        AccessMode::ApprovalRequired => "approval required",
        AccessMode::AutoApprove => "auto-approve",
    }
}
