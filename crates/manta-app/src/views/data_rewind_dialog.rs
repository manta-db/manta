//! Two-column Data Rewind modal (`Option B`):
//! - Left column: 7-day local encrypted timeline of saved commits for this table.
//! - Right column: live drift verification against the database (`Clean` / `Drifted` /
//!   `Missing` / `PK exists`), per-row restore checkboxes, highlighted SQL preview,
//!   Read-Only guard, and atomic single-transaction Restore.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::Escape;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::rewind::store::RewindStore;
use manta_app::rewind::{
    DriftState, ReviewKind, RewindSnapshotMeta, RowReview, build_lookup_queries,
    build_restore_mutations, build_restore_preview_sql, build_reverse_payload, evaluate_drift,
    format_snapshot_time, format_value_short,
};
use manta_app::state::now_ms;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{
    COUNT_CHIP_ALPHA, composite, error_state, ghost_button, icon_button, pill, primary_button,
};
use manta_app::ui::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;

use crate::Services;
use crate::views::data_grid::MONO_SIZE;
use crate::views::schema_inspector::highlighted_sql;

const WIDTH: f32 = 820.;
const BODY_HEIGHT: f32 = 440.;

/// Events emitted by [`DataRewindDialog`] to its host (`Shell`).
pub enum DataRewindEvent {
    /// Restore succeeded; Shell refreshes open Table tabs for `(worktree, object)`.
    Restored {
        worktree: WorktreeKey,
        object: String,
    },
    Closed,
}

pub struct DataRewindDialog {
    worktree: WorktreeKey,
    object: String,
    engine: EngineKind,
    access: AccessMode,
    connection_name: String,
    manager: Arc<ConnectionManager>,
    rewind: Arc<RewindStore>,
    runtime: Handle,
    focus: FocusHandle,

    snapshots: Loadable<Vec<RewindSnapshotMeta>>,
    selected_id: Option<i64>,
    reviews: Loadable<Vec<RowReview>>,
    restoring: bool,
    status_error: Option<String>,
    list_task: Task<()>,
    review_task: Task<()>,
    restore_task: Task<()>,
}

impl EventEmitter<DataRewindEvent> for DataRewindDialog {}

impl Focusable for DataRewindDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DataRewindDialog {
    pub fn new(
        worktree: WorktreeKey,
        object: String,
        conn: &ConnectionConfig,
        services: &Services,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut dialog = Self {
            worktree,
            object,
            engine: conn.engine,
            access: conn.access_mode,
            connection_name: conn.name.clone(),
            manager: services.manager.clone(),
            rewind: services.rewind.clone(),
            runtime: services.runtime.clone(),
            focus: cx.focus_handle(),
            snapshots: Loadable::Loading,
            selected_id: None,
            reviews: Loadable::Ready(Vec::new()),
            restoring: false,
            status_error: None,
            list_task: Task::ready(()),
            review_task: Task::ready(()),
            restore_task: Task::ready(()),
        };
        dialog.load_snapshots(cx);
        dialog
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn is_restoring(&self) -> bool {
        self.restoring
    }

    pub fn targets_connection(&self, id: &str) -> bool {
        self.worktree.connection_id == id
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        cx.emit(DataRewindEvent::Closed);
    }

    fn load_snapshots(&mut self, cx: &mut Context<Self>) {
        self.snapshots = Loadable::Loading;
        let rewind = self.rewind.clone();
        let wk = self.worktree.clone();
        let obj = self.object.clone();
        let job = self
            .runtime
            .spawn_blocking(move || rewind.list_for_table(&wk, &obj, now_ms()));
        self.list_task = cx.spawn(async move |this, cx| {
            let list = job.await.unwrap_or_default();
            this.update(cx, |view, cx| {
                let first_id = list.first().map(|m| m.id);
                view.snapshots = Loadable::Ready(list);
                if let Some(id) = first_id {
                    view.select_snapshot(id, cx);
                } else {
                    view.selected_id = None;
                    view.reviews = Loadable::Ready(Vec::new());
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn select_snapshot(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        self.selected_id = Some(id);
        self.reviews = Loadable::Loading;
        self.status_error = None;

        let rewind = self.rewind.clone();
        let manager = self.manager.clone();
        let engine = self.engine;
        let (conn, db, object) = (
            self.worktree.connection_id.clone(),
            self.worktree.database.clone(),
            self.object.clone(),
        );
        let job = self.runtime.spawn(async move {
            let payload = tokio::task::spawn_blocking(move || rewind.load_payload(id))
                .await
                .map_err(|e| LoadError::Other(format!("background task failed: {e}")))?
                .map_err(LoadError::Other)?;
            let queries = build_lookup_queries(engine, &object, &payload);
            let driver = manager.driver(&conn).await?;
            let mut batches = Vec::with_capacity(queries.len());
            for sql in queries {
                let res = driver.execute_read(&db, &sql, None).await?;
                batches.push(res);
            }
            Ok::<_, LoadError>(evaluate_drift(engine, &payload, &batches))
        });
        self.review_task = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(format!("background task failed: {e}"))));
            this.update(cx, |view, cx| {
                if view.selected_id == Some(id) {
                    view.reviews = result.into();
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
    }

    fn toggle_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        if let Loadable::Ready(rows) = &mut self.reviews
            && let Some(row) = rows.get_mut(index)
            && row.drift.can_select()
        {
            row.selected = !row.selected;
            self.status_error = None;
            cx.notify();
        }
    }

    fn restore_selected(&mut self, cx: &mut Context<Self>) {
        if self.restoring || self.access == AccessMode::ReadOnly {
            return;
        }
        let Loadable::Ready(rows) = &self.reviews else {
            return;
        };
        let mutations = build_restore_mutations(rows);
        if mutations.is_empty() {
            return;
        }
        let reverse_payload = build_reverse_payload(rows);
        self.restoring = true;
        self.status_error = None;

        let manager = self.manager.clone();
        let rewind = self.rewind.clone();
        let wk = self.worktree.clone();
        let object = self.object.clone();
        let engine = self.engine;
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&wk.connection_id).await?;
            driver
                .apply_mutations(&wk.database, &object, &mutations)
                .await?;
            if let Some(rev) = reverse_payload {
                let rewind_bg = rewind.clone();
                let wk_bg = wk.clone();
                let obj_bg = object.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = rewind_bg.record(&wk_bg, &obj_bg, engine, &rev, now_ms());
                })
                .await;
            }
            Ok::<_, LoadError>(())
        });
        self.restore_task = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(format!("background task failed: {e}"))));
            this.update(cx, |view, cx| {
                view.restoring = false;
                match result {
                    Ok(()) => {
                        cx.emit(DataRewindEvent::Restored {
                            worktree: view.worktree.clone(),
                            object: view.object.clone(),
                        });
                        cx.emit(DataRewindEvent::Closed);
                    }
                    Err(e) => {
                        view.status_error = Some(format!("Restore failed: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }
}

impl Render for DataRewindDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let scrim = with_alpha(0x000000, 0.50);
        let now = now_ms();
        let read_only = self.access == AccessMode::ReadOnly;

        let (selected_count, drifted_count, preview_sql) = match &self.reviews {
            Loadable::Ready(rows) => {
                let muts = build_restore_mutations(rows);
                let drifted = rows
                    .iter()
                    .filter(|r| matches!(r.drift, DriftState::Drifted { .. }))
                    .count();
                let sql = build_restore_preview_sql(self.engine, &self.object, &muts);
                (muts.len(), drifted, sql)
            }
            _ => (0, 0, String::new()),
        };

        // Left sidebar: 7-day timeline
        let left_col = {
            let mut list = div()
                .id("rewind-snapshot-list")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_1();
            match &self.snapshots {
                Loadable::Loading => {
                    list = list.child(empty_state(p, "Loading snapshots…"));
                }
                Loadable::Failed(e) => {
                    list = list.child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.danger))
                            .p_2()
                            .child(e.to_string()),
                    );
                }
                Loadable::Ready(items) if items.is_empty() => {
                    list = list.child(empty_state(
                        p,
                        "No saved snapshots in the last 7 days for this table.",
                    ));
                }
                Loadable::Ready(items) => {
                    for meta in items {
                        let id = meta.id;
                        let active = self.selected_id == Some(id);
                        let when = format_snapshot_time(meta.created_at_ms, now);
                        let summary = meta.summary();
                        let skipped = meta.skipped_oversized;
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("rewind-snap-{id}")))
                                .px_2p5()
                                .py_2()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .border_1()
                                .when(active, |d| {
                                    d.bg(rgb(composite(p.accent, COUNT_CHIP_ALPHA, p.sidebar)))
                                        .border_color(rgb(p.accent))
                                })
                                .when(!active, |d| {
                                    d.border_color(rgb(p.sidebar))
                                        .hover(|s| s.bg(rgb(p.hover)))
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.select_snapshot(id, cx);
                                }))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(rgb(p.text))
                                        .child(when),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .child(summary),
                                )
                                .when(skipped > 0, |d| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.warning))
                                            .child(format!("{skipped} value(s) >1 MiB skipped")),
                                    )
                                }),
                        );
                    }
                }
            }

            div()
                .w(px(228.))
                .flex_none()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .bg(rgb(p.sidebar))
                .border_r_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.muted))
                        .child("SAVES (LAST 7 DAYS)"),
                )
                .child(list)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("* Inserts are not auto-rewound."),
                )
        };

        // Right pane: diff review table + live SQL preview
        let right_col = match &self.reviews {
            Loadable::Loading => div()
                .flex_1()
                .min_w_0()
                .flex()
                .child(empty_state(p, "Checking current database rows for drift…")),
            Loadable::Failed(err) => {
                let retry_id = self.selected_id;
                div().flex_1().min_w_0().flex().child(error_state(
                    format!("Could not verify rows: {err}"),
                    "rewind-retry-drift",
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(id) = retry_id {
                            this.select_snapshot(id, cx);
                        }
                    }),
                    cx,
                ))
            }
            Loadable::Ready(rows) if rows.is_empty() => div().flex_1().min_w_0().flex().child(
                empty_state(
                    p,
                    "Select a saved commit on the left to review previous values.",
                ),
            ),
            Loadable::Ready(rows) => {
                let header = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(rgb(p.panel))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child(div().w(px(22.)).child(""))
                    .child(div().w(px(96.)).child("PK"))
                    .child(div().w(px(96.)).child("Column"))
                    .child(div().flex_1().min_w_0().child("Current in DB"))
                    .child(div().flex_1().min_w_0().child("Restore to"))
                    .child(div().w(px(82.)).text_right().child("Status"));

                let mut rows_list = div()
                    .id("rewind-review-rows")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll();

                for (idx, row) in rows.iter().enumerate() {
                    let pk_label = row.pk_label();
                    let can_select = row.drift.can_select();
                    let checked = row.selected && can_select;
                    let is_drifted = matches!(row.drift, DriftState::Drifted { .. });
                    let (badge_fg, badge_bg) = match row.drift {
                        DriftState::Clean => (p.success, with_alpha(p.success, 0.14)),
                        DriftState::Drifted { .. } => (p.warning, with_alpha(p.warning, 0.16)),
                        DriftState::AlreadyRestored => (p.muted, with_alpha(p.muted, 0.16)),
                        DriftState::RowMissing | DriftState::PkConflict => {
                            (p.danger, with_alpha(p.danger, 0.14))
                        }
                    };

                    let (col_text, cur_text, restore_text) = match &row.kind {
                        ReviewKind::Update(u) => {
                            let cols = u
                                .changes
                                .iter()
                                .map(|c| c.column.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            let cur = match &row.drift {
                                DriftState::Drifted { current } => current
                                    .iter()
                                    .map(|(_, v)| format_value_short(v, 28))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                DriftState::RowMissing => "(row deleted)".into(),
                                DriftState::AlreadyRestored => u
                                    .changes
                                    .iter()
                                    .map(|c| format_value_short(&c.before, 28))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                _ => u
                                    .changes
                                    .iter()
                                    .map(|c| format_value_short(&c.after, 28))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            };
                            let before = u
                                .changes
                                .iter()
                                .map(|c| format_value_short(&c.before, 28))
                                .collect::<Vec<_>>()
                                .join(", ");
                            (cols, cur, before)
                        }
                        ReviewKind::Delete(d) => (
                            "(row)".into(),
                            if matches!(row.drift, DriftState::PkConflict) {
                                "(PK exists)".into()
                            } else {
                                "(deleted)".into()
                            },
                            format!("RE-INSERT ({} cols)", d.values.len()),
                        ),
                    };

                    rows_list = rows_list.child(
                        div()
                            .id(SharedString::from(format!("rewind-row-{idx}")))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .when(is_drifted, |d| {
                                d.bg(rgb(composite(p.warning, 0.08, p.popover)))
                            })
                            .when(can_select, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(rgb(p.hover)))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.toggle_row(idx, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .w(px(22.))
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .text_color(rgb(if checked { p.accent } else { p.muted }))
                                    .child(if !can_select {
                                        "—"
                                    } else if checked {
                                        "[x]"
                                    } else {
                                        "[ ]"
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(96.))
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .text_color(rgb(p.text))
                                    .truncate()
                                    .child(pk_label),
                            )
                            .child(
                                div()
                                    .w(px(96.))
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .truncate()
                                    .child(col_text),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .text_color(rgb(if is_drifted { p.warning } else { p.muted }))
                                    .truncate()
                                    .child(cur_text),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .text_color(rgb(p.success))
                                    .truncate()
                                    .child(restore_text),
                            )
                            .child(
                                div().w(px(82.)).flex().justify_end().child(pill(
                                    row.drift.badge(),
                                    None,
                                    badge_fg,
                                    badge_bg,
                                )),
                            ),
                    );
                }

                let sql_box = div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.panel))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.muted))
                                    .child("SQL PREVIEW"),
                            )
                            .when(drifted_count > 0, |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.warning))
                                        .child(format!(
                                            "{drifted_count} drifted row(s) unchecked by default"
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("rewind-sql-preview")
                            .max_h(px(110.))
                            .overflow_y_scroll()
                            .font_family(mono_font(cx))
                            .text_size(px(MONO_SIZE))
                            .child(if preview_sql.is_empty() {
                                div()
                                    .text_color(rgb(p.muted))
                                    .child("(select at least one row to preview restore SQL)")
                                    .into_any_element()
                            } else {
                                highlighted_sql(preview_sql, cx).into_any_element()
                            }),
                    );

                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(rows_list)
                    .child(sql_box)
            }
        };

        let footer_note = if let Some(err) = &self.status_error {
            div().text_xs().text_color(rgb(p.danger)).child(err.clone())
        } else if read_only {
            div()
                .text_xs()
                .text_color(rgb(p.warning))
                .child("Connection is read-only; restore is disabled.")
        } else {
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child("Runs in 1 transaction · does not undo triggers or cascades.")
        };

        let restore_label = if selected_count == 1 {
            "Restore 1 row".to_string()
        } else {
            format!("Restore {selected_count} rows")
        };

        swallow_app_shortcuts(
            div()
                .id("data-rewind-backdrop")
                .track_focus(&self.focus)
                .focus_trap("data-rewind-dialog", &self.focus)
                .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.close(cx)))
                .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .bg(scrim)
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| this.close(cx)),
                ),
        )
        .child(
            div()
                .id("data-rewind-panel")
                .w(px(WIDTH))
                .max_w(relative(0.92))
                .rounded(px(12.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.popover))
                .shadow_lg()
                .text_color(rgb(p.text))
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                // Header
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .h(px(42.))
                        .pl_4()
                        .pr_2()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            Icon::new(IconName::Clock)
                                .size(px(15.))
                                .text_color(rgb(p.accent)),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Data Rewind · {}", self.object)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(format!(
                                    "{} · {} · local encrypted",
                                    self.connection_name, self.worktree.database
                                )),
                        )
                        .when(read_only, |d| {
                            d.child(pill(
                                "Read-only",
                                None,
                                p.warning,
                                with_alpha(p.warning, 0.14),
                            ))
                        })
                        .child(
                            icon_button("close-data-rewind", IconName::Close, "Close")
                                .disabled(self.restoring)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)),
                                ),
                        ),
                )
                // Two-column body
                .child(
                    div()
                        .h(px(BODY_HEIGHT))
                        .flex()
                        .min_h_0()
                        .child(left_col)
                        .child(right_col),
                )
                // Footer
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(div().flex_1().min_w_0().child(footer_note))
                        .child(
                            ghost_button("rewind-cancel", "Cancel", None)
                                .disabled(self.restoring)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)),
                                ),
                        )
                        .child(
                            primary_button("rewind-restore", restore_label, Some(IconName::Clock))
                                .disabled(read_only || selected_count == 0 || self.restoring)
                                .loading(self.restoring)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.restore_selected(cx);
                                })),
                        ),
                ),
        )
    }
}
