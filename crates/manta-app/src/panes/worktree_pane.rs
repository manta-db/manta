//! Middle pane: the databases (worktrees) of the selected connection and, under the active
//! one, its `Schemas -> Tables/Views` tree; clicking an object opens its Table tab.
//! Everything is loaded off the UI thread.

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable, SchemaGroup, kind_heading, shows_schema_level};
use manta_app::grid::object_ref;
use manta_app::ui::chrome::{empty_state, pane_header};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::Palette;
use manta_core::connection::{EngineKind, WorktreeKey};

use super::Shell;

const INDENT: f32 = 12.;

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> impl IntoElement {
    let p = palette(cx);
    let conn = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id));
    let pane = div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.sidebar2))
        .border_r_1()
        .border_color(rgb(p.border));
    let Some(conn) = conn else {
        return pane
            .child(pane_header(p, "DATABASES"))
            .child(empty_state(p, "Select a connection"));
    };
    let id = conn.id.clone();
    let body = match shell.databases.get(&id) {
        None | Some(Loadable::Loading) => empty_state(p, "Loading databases…").into_any_element(),
        Some(Loadable::Failed(err)) => database_error(&id, err, cx).into_any_element(),
        Some(Loadable::Ready(dbs)) if dbs.is_empty() => {
            empty_state(p, "No databases").into_any_element()
        }
        Some(Loadable::Ready(dbs)) => {
            let active = shell.state.active_worktree_key();
            div()
                .id("worktree-list")
                .flex_1()
                .overflow_y_scroll()
                .children(dbs.iter().map(|db| {
                    let key = WorktreeKey::new(id.clone(), db.clone());
                    let selected = active == Some(&key);
                    let expanded = selected && !shell.collapsed.contains(&key);
                    let badge = shell.state.badge_count(&key);
                    div()
                        .child(database_row(&key, selected, expanded, badge, cx))
                        .child(live_agents(shell, &key, cx))
                        .when(expanded, |d| d.child(object_tree(shell, &key, cx)))
                }))
                .into_any_element()
        }
    };
    pane.child(header(shell, &id, conn.name.to_uppercase(), cx))
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

/// The connection's name with `Refresh` (re-reads the active database's object tree) and
/// `Reconnect` (drops the cached connection, including its SSH tunnel, and connects afresh).
fn header(shell: &Shell, id: &str, title: String, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let active = shell
        .state
        .active_worktree_key()
        .filter(|k| k.connection_id == id)
        .cloned();
    let reconnect = {
        let id = id.to_string();
        cx.listener(move |this, _: &ClickEvent, _, cx| this.reconnect(id.clone(), cx))
    };
    pane_header(p, title)
        .flex()
        .items_center()
        .gap_1()
        .child(div().flex_1())
        .when_some(active, |d, key| {
            d.child(
                Button::new("refresh-objects")
                    .label("Refresh")
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.load_objects(key.clone(), cx);
                        cx.notify();
                    })),
            )
        })
        .child(
            Button::new(SharedString::from(format!("reconnect-{id}")))
                .label("Reconnect")
                .xsmall()
                .ghost()
                .on_click(reconnect),
        )
}

fn database_row(
    key: &WorktreeKey,
    selected: bool,
    expanded: bool,
    pending_approvals: usize,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let p = palette(cx);
    let target = key.clone();
    div()
        .id(SharedString::from(format!("worktree-{}", key.as_slug())))
        .flex()
        .gap_1()
        .px_3()
        .py_1p5()
        .text_sm()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.select_worktree(target.clone(), cx);
        }))
        .child(
            div()
                .flex_none()
                .text_color(rgb(p.muted))
                .child(if expanded { "▾" } else { "▸" }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(key.database.clone()),
        )
        .when(pending_approvals > 0, |d| {
            d.child(approval_badge(p, pending_approvals))
        })
}

/// `⚠ N`: approvals waiting in a database (or connection) that is not on screen.
pub fn approval_badge(p: &Palette, count: usize) -> Div {
    div()
        .flex_none()
        .text_xs()
        .text_color(rgb(p.warning))
        .child(format!("⚠ {count}"))
}

/// The database's running agents; clicking one selects the database, shows its tab and
/// focuses its terminal.
fn live_agents(shell: &Shell, key: &WorktreeKey, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let sessions = shell
        .state
        .worktree(key)
        .map(|wt| wt.live_agents.as_slice())
        .unwrap_or_default();
    div().children(sessions.iter().filter_map(|session_id| {
        let agent = shell.agents.get(session_id)?;
        let label = shell.agent_label(session_id)?;
        let target = session_id.clone();
        let running = agent.exit.is_none();
        Some(
            div()
                .id(SharedString::from(format!("live-agent-{session_id}")))
                .flex()
                .items_center()
                .gap_1p5()
                .pl(px(12. + INDENT))
                .pr_3()
                .py_0p5()
                .text_sm()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.focus_agent(&target, window, cx);
                }))
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(if running { p.success } else { p.muted }))
                        .child("●"),
                )
                .child(div().truncate().child(label)),
        )
    }))
}

fn tree_row(depth: usize, text: impl Into<SharedString>) -> Div {
    div()
        .pl(px(12. + INDENT * depth as f32))
        .pr_3()
        .py_0p5()
        .text_sm()
        .truncate()
        .child(text.into())
}

fn object_tree(shell: &Shell, key: &WorktreeKey, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    match shell.objects.get(key) {
        None | Some(Loadable::Loading) => tree_row(1, "Loading objects…").text_color(rgb(p.muted)),
        Some(Loadable::Failed(err)) => {
            let target = key.clone();
            div()
                .pl(px(12. + INDENT))
                .pr_3()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.danger))
                        .child(err.to_string()),
                )
                .child(retry_button(
                    format!("retry-objects-{}", key.as_slug()),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.reconnect(target.connection_id.clone(), cx);
                    }),
                ))
        }
        Some(Loadable::Ready(groups)) if groups.is_empty() => {
            tree_row(1, "No tables or views").text_color(rgb(p.muted))
        }
        Some(Loadable::Ready(groups)) => {
            let engine = shell.connection(&key.connection_id).map(|c| c.engine);
            let with_schema = shows_schema_level(&key.database, groups);
            div().children(
                groups
                    .iter()
                    .map(|g| schema_group(key, engine, g, with_schema, cx)),
            )
        }
    }
}

/// One schema's objects (under a schema row when `with_schema`); clicking an object opens
/// (or shows) its Table tab.
fn schema_group(
    key: &WorktreeKey,
    engine: Option<EngineKind>,
    group: &SchemaGroup,
    with_schema: bool,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let (header, depth) = match &group.schema {
        Some(schema) if with_schema => (Some(tree_row(1, schema.clone())), 2),
        _ => (None, 1),
    };
    div()
        .children(header)
        .children(group.kinds.iter().map(|kind| {
            div()
                .child(
                    tree_row(
                        depth,
                        format!("{} ({})", kind_heading(&kind.kind), kind.objects.len()),
                    )
                    .text_xs()
                    .text_color(rgb(p.muted)),
                )
                .children(kind.objects.iter().map(|name| {
                    let row = tree_row(depth + 1, name.clone());
                    let Some(engine) = engine else {
                        return row.into_any_element();
                    };
                    let object = object_ref(engine, group.schema.as_deref(), name);
                    let target = key.clone();
                    row.id(SharedString::from(format!(
                        "object-{}-{object}",
                        key.as_slug()
                    )))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.open_object(&target, object.clone(), cx);
                    }))
                    .into_any_element()
                }))
        }))
}

fn retry_button(
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(SharedString::from(id))
        .label("Retry")
        .small()
        .outline()
        .on_click(on_click)
}

/// Inline error for a failed database list, with the SSH host-key prompt when applicable.
fn database_error(id: &str, err: &LoadError, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let box_ = div().px_3().py_3().flex().flex_col().gap_2().text_xs();
    let retry = {
        let id = id.to_string();
        retry_button(
            format!("retry-databases-{id}"),
            cx.listener(move |this, _: &ClickEvent, _, cx| this.reconnect(id.clone(), cx)),
        )
    };
    match err {
        LoadError::HostKeyUnknown {
            host,
            port,
            fingerprint,
            public_key_openssh,
        } => {
            let trust = {
                let (id, host, key) = (id.to_string(), host.clone(), public_key_openssh.clone());
                let port = *port;
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.trust_host_key(id.clone(), host.clone(), port, key.clone(), cx)
                })
            };
            let cancel = {
                let id = id.to_string();
                cx.listener(move |this, _: &ClickEvent, _, cx| this.cancel_host_key(id.clone(), cx))
            };
            box_.child(
                div()
                    .text_sm()
                    .child(format!("First connection to SSH host {host}:{port}")),
            )
            .child(
                div()
                    .text_color(rgb(p.muted))
                    .child("Its host key is not known yet. Check that this fingerprint matches the server before trusting it:"),
            )
            .child(div().font_family("monospace").child(fingerprint.clone()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("trust-host-key")
                            .label("Trust and connect")
                            .small()
                            .primary()
                            .on_click(trust),
                    )
                    .child(
                        Button::new("cancel-host-key")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(cancel),
                    ),
            )
        }
        LoadError::HostKeyMismatch {
            host,
            port,
            fingerprint,
        } => box_
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.warning))
                    .child(format!("SSH host key changed for {host}:{port}")),
            )
            .child(div().text_color(rgb(p.muted)).child(
                "The server's host key does not match the one on record. This can happen after \
                 a server reinstall or when a host has several keys — verify the fingerprint \
                 with your administrator.",
            ))
            .child(div().font_family("monospace").child(fingerprint.clone()))
            .child(retry),
        LoadError::Other(msg) => box_
            .child(div().text_color(rgb(p.danger)).child(msg.clone()))
            .child(retry),
    }
}
