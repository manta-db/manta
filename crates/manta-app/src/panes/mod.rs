//! Root view: connections | worktrees | workspace, in resizable panes.

mod connections_pane;
mod workspace_pane;
mod worktree_pane;

use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::WorkspaceState;
use manta_core::connection::ConnectionConfig;

use crate::Services;
use crate::theme::{BORDER, CANVAS, ERROR, TEXT};

pub struct Shell {
    state: WorkspaceState,
    /// Saved connections, or the error from reading the connection list.
    connections: Result<Vec<ConnectionConfig>, String>,
    services: Services,
}

impl Shell {
    pub fn new(services: Services) -> Self {
        let connections = services.store.list().map_err(|e| e.to_string());
        Self {
            state: WorkspaceState::default(),
            connections,
            services,
        }
    }

    fn connection(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.as_ref().ok()?.iter().find(|c| c.id == id)
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bridge_error = self.services.bridge.as_ref().err().cloned();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS))
            .text_color(rgb(TEXT))
            .when_some(bridge_error, |d, err| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(ERROR))
                        .child(format!("Agent bridge unavailable: {err}")),
                )
            })
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("manta-panes")
                        .child(
                            resizable_panel()
                                .size(px(220.))
                                .size_range(px(160.)..px(420.))
                                .child(connections_pane::render(self, cx)),
                        )
                        .child(
                            resizable_panel()
                                .size(px(240.))
                                .size_range(px(160.)..px(420.))
                                .child(worktree_pane::render(self, cx)),
                        )
                        .child(resizable_panel().child(workspace_pane::render(self, cx))),
                ),
            )
    }
}
