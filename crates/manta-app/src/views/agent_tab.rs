//! An embedded AI agent: its terminal, the bridge token it was launched with, and the status
//! controls (working directory, access mode, environment) shown in its pane header.

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::tooltip_sized;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::agent_status::{HookCoverage, StatusTracker};
use manta_app::backup::temp_secrets::TempSecretDir;
use manta_app::state::TabId;
use manta_app::ui::chrome::TypeStyleExt as _;
use manta_app::ui::components::{access_pill, env_dot, pill};
use manta_app::ui::theme_runtime::{
    mono_font, mono_font_size, palette, terminal_font, terminal_palette, with_alpha,
};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_resume::AgentSessionRecord;
use manta_core::connection::{AccessMode, ConnectionConfig, EnvTag, WorktreeKey};
use manta_drivers::ssh::ActiveTunnel;
use manta_terminal::view::TerminalView;

/// What the status strip shows; set at launch and, like the token's scope, updated when the
/// connection is edited.
pub struct AgentStatus {
    pub connection_name: String,
    pub cwd: PathBuf,
    /// The agent runs in the connection's bound repository (else a scratch directory).
    pub in_repo: bool,
    pub access_mode: AccessMode,
    pub env_tag: EnvTag,
    /// No `manta` binary next to the app, so the agent cannot reach the bridge.
    pub cli_missing: bool,
    /// Optional isolated account profile label (e.g. `"Team · Clearer"` or `"System"`).
    pub account_label: Option<String>,
}

/// A running (or exited) agent. Owned by the shell, keyed by `agent_session_id`, so switching
/// worktree or hiding the tab never drops the PTY. Deliberately not `Debug`: holds the token.
pub struct AgentTab {
    pub worktree: WorktreeKey,
    pub tab: TabId,
    pub id: AgentId,
    /// What a restart needs to launch it again; saved while the agent runs.
    pub record: AgentSessionRecord,
    pub agent_name: String,
    /// Bridge session token; revoked when the tab closes or the agent exits. Never logged.
    pub token: String,
    /// Private per-session bundle directory (`<data_dir>/sessions/<id>`), cleaned up on exit/close.
    pub session_dir: PathBuf,
    pub terminal: Entity<TerminalView>,
    pub status: AgentStatus,
    /// `Some` once the agent process exited (see [`TerminalView::exit_status`]).
    pub exit: Option<Option<i32>>,
    /// The terminal's last OSC title, copied on [`manta_terminal::view::TerminalTitleChanged`] so readers (the cached
    /// sidebar) never read the per-frame-notifying terminal.
    pub title: Option<String>,
    /// Working / Needs you / Done / Idle / Exited, folded from titles, hooks, approvals and
    /// whether the user is looking at the agent.
    pub tracker: StatusTracker,
    /// The last "looked at" and "approval pending" inputs handed to `tracker`.
    pub looked: bool,
    pub approval_pending: bool,
    /// Watches the terminal for the agent's exit.
    pub _exit_watch: Subscription,
    /// Re-renders the shell when the terminal's OSC title changes.
    pub _title_sub: Subscription,
    /// Clears a hook-reported Needs you when the user types into the terminal.
    pub _input_sub: Subscription,
    /// Reads Working from the footer of agents that set no title (Antigravity).
    pub _footer_sub: Option<Subscription>,
}

/// Gives `terminal` the palette, font family and font size of the active theme. Call when the
/// terminal is created and whenever the theme or mono font size changes.
pub fn style_terminal(terminal: &Entity<TerminalView>, cx: &mut App) {
    let pal = terminal_palette(cx);
    let font = terminal_font(cx);
    let font_size = mono_font_size(cx);
    terminal.update(cx, |view, cx| {
        view.set_palette(pal, cx);
        view.set_font_family(font, cx);
        view.set_font_size(font_size, cx);
    });
}

/// Which states the agent kind's hooks report (the rest come from its terminal title).
/// `status_hooks` is false when the launch did not install them, so the title is all there is.
pub fn hook_coverage(id: &AgentId, status_hooks: bool) -> HookCoverage {
    if !status_hooks {
        return HookCoverage::NONE;
    }
    match id {
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode) => HookCoverage::CLAUDE,
        AgentId::BuiltIn(BuiltInAgent::Codex) => HookCoverage::CODEX,
        _ => HookCoverage::NONE,
    }
}

impl AgentTab {
    /// Shows the edited connection's name, access mode and environment on the status strip.
    pub fn set_connection(&mut self, connection: &ConnectionConfig) {
        self.status.connection_name = connection.name.clone();
        self.status.access_mode = connection.access_mode;
        self.status.env_tag = connection.env_tag;
    }

    /// Tab label: `name` (the agent name, numbered within its worktree), plus how it exited
    /// once it has.
    pub fn label(&self, name: &str) -> String {
        match self.exit {
            None => name.to_string(),
            Some(Some(code)) => format!("{name} — exited (code {code})"),
            Some(None) => format!("{name} — exited"),
        }
    }

    /// The terminal on `terminal_bg`; its status lives in the pane header.
    pub fn render(&self, cx: &App) -> Div {
        let p = palette(cx);
        div()
            .size_full()
            .bg(rgb(p.terminal_bg))
            .child(self.terminal.clone())
    }

    /// Header controls: the working-directory chip (full path in its tooltip), the account
    /// label, the access pill, the environment dot and the missing-CLI warning.
    pub fn header_controls(&self, cx: &App) -> Div {
        let p = palette(cx);
        let s = &self.status;
        let path: SharedString = s.cwd.display().to_string().into();
        let tip = path.clone();
        let cwd = div()
            .id(SharedString::from(format!("agent-cwd-{}", self.tab.0)))
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .overflow_hidden()
            .px_1p5()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip.clone())).build(window, cx))
            .child(
                Icon::new(if s.in_repo {
                    IconName::FolderGit2
                } else {
                    IconName::Folder
                })
                .size_3()
                .flex_none(),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(p.text))
                    .child(if s.in_repo { "repo" } else { "scratch" }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font(cx))
                    .child(path),
            );
        controls_row(&p)
            .when(s.cli_missing, |d| {
                d.child(
                    div()
                        .truncate()
                        .text_color(rgb(p.warning))
                        .child("`manta` CLI not found — build it with `cargo build -p manta-cli`"),
                )
            })
            .child(cwd)
            .when_some(s.account_label.clone(), |d, acct| {
                // Short label: let the cwd chip (which ellipsizes) give up the space instead.
                d.child(pill(acct, None, p.muted, with_alpha(p.muted, 0.16)).flex_none())
            })
            .child(access_pill(s.access_mode, cx))
            .child(env_dot(s.env_tag, cx).flex_none())
    }
}

/// A pane header's controls row: muted secondary text, items spaced out.
fn controls_row(p: &Palette) -> Div {
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_2()
        .text_color(rgb(p.muted))
        .type_role(TypeRole::Secondary)
}

/// Status strip metadata for an interactive native database CLI terminal (`psql`, `mysql`,
/// `sqlite3`, `duckdb`).
pub struct CliStatus {
    pub connection_name: String,
    pub tool_name: String,
    pub tunneled: bool,
    pub access_mode: AccessMode,
    pub env_tag: EnvTag,
}

/// An interactive native database CLI running on a PTY, owning its optional SSH tunnel and
/// temporary credential directory so both are cleaned up on exit or tab close.
pub struct CliTab {
    pub terminal: Entity<TerminalView>,
    pub status: CliStatus,
    pub exit: Option<Option<i32>>,
    pub _exit_watch: Subscription,
    pub tunnel: Option<ActiveTunnel>,
    pub temp_secrets: Option<TempSecretDir>,
}

impl CliTab {
    pub fn set_connection(&mut self, connection: &ConnectionConfig) {
        self.status.connection_name = connection.name.clone();
        self.status.access_mode = connection.access_mode;
        self.status.env_tag = connection.env_tag;
    }

    pub fn label(&self) -> String {
        let name = &self.status.tool_name;
        match self.exit {
            None => name.clone(),
            Some(Some(code)) => format!("{name} — exited (code {code})"),
            Some(None) => format!("{name} — exited"),
        }
    }

    /// The terminal on `terminal_bg`; its status lives in the pane header.
    pub fn render(&self, cx: &App) -> Div {
        let p = palette(cx);
        div()
            .size_full()
            .bg(rgb(p.terminal_bg))
            .child(self.terminal.clone())
    }

    /// Header controls: the tool chip, an SSH-tunnel tag, the access pill and the environment dot.
    pub fn header_controls(&self, cx: &App) -> Div {
        let p = palette(cx);
        let s = &self.status;
        controls_row(&p)
            .child(
                div()
                    .px_1p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .font_family(mono_font(cx))
                    .text_color(rgb(p.text))
                    .child(s.tool_name.clone()),
            )
            .when(s.tunneled, |d| {
                d.child(
                    div()
                        .px_1p5()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .text_color(rgb(p.accent))
                        .child("SSH tunnel"),
                )
            })
            .child(access_pill(s.access_mode, cx))
            .child(env_dot(s.env_tag, cx).flex_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test] // `use super::*` pulls in gpui::test
    fn coverage_needs_installed_hooks() {
        let claude = AgentId::BuiltIn(BuiltInAgent::ClaudeCode);
        assert_eq!(hook_coverage(&claude, true), HookCoverage::CLAUDE);
        assert_eq!(hook_coverage(&claude, false), HookCoverage::NONE);
    }
}
