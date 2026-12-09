//! A sidebar pane of the [`Shell`] as a view of its own, so the window can cache it.
//!
//! Notifying any view also marks its ancestors dirty, so every grid scroll frame re-renders
//! `Shell`. A slot rendered with `.cached(..)` is skipped then: it re-renders only when it is
//! dirty itself, which it makes so whenever `Shell` notifies (the panes read only `Shell`'s
//! state), or when its bounds change or the window refreshes.

use gpui_kit::*;
use manta_app::ui::shortcuts::ClosePane;

use crate::panes::Shell;

pub struct ShellSlot {
    shell: WeakEntity<Shell>,
    render: fn(&mut Shell, &mut Window, &mut Context<Shell>) -> Div,
    /// The pane's bottom-left rounding (it follows the window corner when it is the first
    /// column).
    pub rounded_bl: Pixels,
    _observe: Subscription,
}

impl ShellSlot {
    pub fn new(
        shell: &Entity<Shell>,
        render: fn(&mut Shell, &mut Window, &mut Context<Shell>) -> Div,
        shows_status: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            shell: shell.downgrade(),
            render,
            rounded_bl: px(0.),
            // shortcut: the panes refresh only when `Shell` notifies, so any change to state they
            // read must call `cx.notify()`; observe finer-grained state if a stale sidebar shows up.
            // The agent status tick re-renders only the panes that show status.
            _observe: cx.observe(shell, move |_, shell, cx| {
                if shows_status || !shell.read(cx).status_tick {
                    cx.notify()
                }
            }),
        }
    }
}

impl Render for ShellSlot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div();
        };
        let render = self.render;
        shell
            .update(cx, |shell, cx| render(shell, window, cx))
            .rounded_bl(self.rounded_bl)
            // Ctrl+W typed in a sidebar field (connection filter, tree inputs) never closes the pane.
            .on_action(|_: &ClosePane, _, _| {})
    }
}
