//! Middle pane: the worktrees (databases) of the selected connection.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_core::connection::{ConnectionConfig, EngineKind, WorktreeKey};

use super::Shell;
use crate::theme::{BORDER, ROW_HOVER, ROW_SELECTED, SIDEBAR, empty_state, pane_header};

/// Placeholder until Task 14 lists databases from the server: the connection's default
/// database, `main` for SQLite, otherwise `(no database)`.
fn databases(conn: &ConnectionConfig) -> Vec<String> {
    let db = match (&conn.default_database, conn.engine) {
        (Some(db), _) => db.clone(),
        (None, EngineKind::Sqlite) => "main".into(),
        (None, _) => "(no database)".into(),
    };
    vec![db]
}

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> impl IntoElement {
    let conn = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id));
    let pane = div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(SIDEBAR))
        .border_r_1()
        .border_color(rgb(BORDER));
    let Some(conn) = conn else {
        return pane
            .child(pane_header("DATABASES"))
            .child(empty_state("Select a connection"));
    };
    let active = shell.state.active_worktree_key();
    pane.child(pane_header(conn.name.to_uppercase())).child(
        div()
            .id("worktree-list")
            .flex_1()
            .overflow_y_scroll()
            .children(databases(conn).into_iter().map(|db| {
                let key = WorktreeKey::new(conn.id.clone(), db.clone());
                let selected = active == Some(&key);
                div()
                    .id(SharedString::from(format!("worktree-{}", key.as_slug())))
                    .px_3()
                    .py_1p5()
                    .text_sm()
                    .truncate()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(rgb(ROW_SELECTED)))
                    .when(!selected, |d| d.hover(|s| s.bg(rgb(ROW_HOVER))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.state.select_worktree(key.clone());
                        cx.notify();
                    }))
                    .child(db)
            })),
    )
}
