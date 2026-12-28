//! Workspace-scoped import progress strip and completion/failure toasts (mirroring
//! `export_status.rs`).

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::tooltip_sized;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::{rows_word, thousands};
use manta_app::import::dialog::{ImportDataModel, ImportSqlModel};
use manta_app::import::failed_writer::{FailedRowsFile, SqlErrorLogFile};
use manta_app::import::run::{ImportFailure, ImportProgress, ImportSuccess, ImportSuccessKind};
use manta_app::ui::chrome::{TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{ghost_button, icon_button};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::TypeRole;

const BAR_WIDTH: f32 = 180.;
const MIN_BAR_WIDTH: f32 = 60.;
const MIN_NAME_WIDTH: f32 = 48.;

/// Snapshot preserved so "Retry" on a failed toast reopens the exact modal with previous choices.
#[derive(Clone)]
pub enum ImportRetry {
    Data(Box<ImportDataModel>),
    Sql(Box<ImportSqlModel>),
}

/// Optional artifact attached to a partial-failure toast for "Save failed rows…" / "Save error log…".
#[derive(Clone)]
pub enum FailedArtifact {
    RowsCsv(Arc<FailedRowsFile>),
    SqlLog(Arc<SqlErrorLogFile>),
}

pub enum ImportWorktreeState {
    Running {
        file_name: String,
        is_sql: bool,
        progress: ImportProgress,
    },
    Done(ImportSuccess),
    Failed {
        failure: ImportFailure,
        retry: Option<ImportRetry>,
    },
    Cancelled,
}

impl ImportWorktreeState {
    pub fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn failed_artifact(&self) -> Option<(String, FailedArtifact)> {
        let Self::Done(success) = self else {
            return None;
        };
        let stem = std::path::Path::new(&success.file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("import");
        match &success.kind {
            ImportSuccessKind::Rows {
                failed_file: Some(f),
                ..
            } => Some((
                format!("{stem}.failed.csv"),
                FailedArtifact::RowsCsv(f.clone()),
            )),
            ImportSuccessKind::Sql {
                error_log: Some(l), ..
            } => Some((
                format!("{stem}.errors.log"),
                FailedArtifact::SqlLog(l.clone()),
            )),
            _ => None,
        }
    }
}

/// Bottom-bar strip shown in the workspace pane while an import is running.
pub fn render_strip(
    state: &ImportWorktreeState,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<Div> {
    let ImportWorktreeState::Running {
        file_name,
        is_sql,
        progress,
    } = state
    else {
        return None;
    };
    let p = palette(cx);
    let share = progress.fraction();
    let pct = (share * 100.0).round() as u32;
    let count = progress.count.load(Ordering::Relaxed);
    let failed = progress.failed.load(Ordering::Relaxed);
    let done = if !*is_sql {
        rows_word(count)
    } else if count == 1 {
        tr("1 statement").to_string()
    } else {
        trf!("{count} statements", count = thousands(count))
    };
    let label = if failed > 0 {
        format!("{done} · {} · {pct}%", trf!("{count} failed", count = thousands(failed)))
    } else {
        format!("{done} · {pct}%")
    };
    let tip = file_name.clone();

    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.tabbar))
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .text_color(rgb(p.text))
                    .child(Icon::new(IconName::Upload).size_3p5())
                    .child(div().flex_none().child(tr("Importing")))
                    .child(
                        div()
                            .id("import-strip-file")
                            .min_w(px(MIN_NAME_WIDTH))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(file_name.clone())
                            .tooltip(move |window, cx| {
                                tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                            }),
                    ),
            )
            .child(
                div()
                    .flex_shrink(1.)
                    .w(px(BAR_WIDTH))
                    .min_w(px(MIN_BAR_WIDTH))
                    .h(px(5.))
                    .corner_lg()
                    .overflow_hidden()
                    .bg(rgb(p.selected))
                    .child(
                        div()
                            .h_full()
                            .w(relative(share))
                            .corner_lg()
                            .bg(rgb(p.accent)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(mono_font(cx))
                    .text_color(rgb(p.muted))
                    .child(label),
            )
            .child(div().flex_1())
            .child(
                ghost_button("import-cancel", tr("Cancel"), None)
                    .flex_none()
                    .on_click(on_cancel),
            ),
    )
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct ImportToastActions {
    pub on_save_failed: ClickHandler,
    pub on_retry: ClickHandler,
    pub on_dismiss: ClickHandler,
}

/// Bottom-right toast rendered over the workspace pane when an import finishes, fails, or cancels.
pub fn render_toast(
    state: &ImportWorktreeState,
    actions: ImportToastActions,
    cx: &App,
) -> Option<Stateful<Div>> {
    let p = palette(cx);
    let detail_el = || div().type_role(TypeRole::Secondary).text_color(rgb(p.muted));

    let (icon, color, title, detail, primary_btn, persistent) = match state {
        ImportWorktreeState::Running { .. } => return None,
        ImportWorktreeState::Done(summary) => match &summary.kind {
            ImportSuccessKind::Rows {
                table,
                inserted,
                failed,
                failed_file,
                first_error,
                ..
            } if *failed > 0 => {
                let title = trf!("Imported {rows} · {failed} failed", rows = rows_word(*inserted), failed = thousands(*failed));
                let hint = first_error
                    .as_deref()
                    .map(|e| trf!("Skipped invalid rows (e.g. {err}).", err = e))
                    .unwrap_or_else(|| tr("Skipped invalid rows.").into());
                let btn = failed_file.is_some().then(|| {
                    ghost_button("import-save-failed", tr("Save failed rows…"), None)
                        .flex_none()
                        .on_click(actions.on_save_failed)
                        .into_any_element()
                });
                (
                    IconName::CircleAlert,
                    p.warning,
                    title,
                    Some(detail_el().child(hint)),
                    btn,
                    true,
                )
            }
            ImportSuccessKind::Rows {
                table, inserted, ..
            } => (
                IconName::CircleCheck,
                p.success,
                trf!("Imported {rows} into {table}", rows = rows_word(*inserted), table = table),
                Some(
                    detail_el()
                        .font_family(mono_font(cx))
                        .child(format!(
                            "{} · {:.1} s",
                            summary.file_name,
                            summary.elapsed.as_secs_f64()
                        )),
                ),
                None,
                false,
            ),
            ImportSuccessKind::Sql {
                executed,
                failed,
                error_log,
                first_error,
            } if *failed > 0 => {
                let title = trf!("Executed {count} statements · {failed} failed", count = thousands(*executed), failed = thousands(*failed));
                let hint = first_error
                    .as_deref()
                    .map(|e| trf!("First error: {err}", err = e))
                    .unwrap_or_else(|| tr("Some statements failed.").into());
                let btn = error_log.is_some().then(|| {
                    ghost_button("import-save-log", tr("Save error log…"), None)
                        .flex_none()
                        .on_click(actions.on_save_failed)
                        .into_any_element()
                });
                (
                    IconName::CircleAlert,
                    p.warning,
                    title,
                    Some(detail_el().child(hint)),
                    btn,
                    true,
                )
            }
            ImportSuccessKind::Sql { executed, .. } => {
                let title = if *executed == 1 {
                    tr("Executed 1 statement").to_string()
                } else {
                    trf!("Executed {count} statements", count = thousands(*executed))
                };
                (
                    IconName::CircleCheck,
                    p.success,
                    title,
                    Some(
                        detail_el()
                            .font_family(mono_font(cx))
                            .child(format!(
                                "{} · {:.1} s",
                                summary.file_name,
                                summary.elapsed.as_secs_f64()
                            )),
                    ),
                    None,
                    false,
                )
            }
        },
        ImportWorktreeState::Failed { failure, retry } => {
            let text = if failure.rolled_back {
                format!("{} {}", failure.reason, tr("All changes were rolled back."))
            } else {
                failure.reason.clone()
            };
            let btn = retry.is_some().then(|| {
                ghost_button("import-retry", tr("Retry"), Some(IconName::RefreshCw))
                    .flex_none()
                    .on_click(actions.on_retry)
                    .into_any_element()
            });
            (
                IconName::CircleAlert,
                p.danger,
                failure.at_label.clone(),
                Some(detail_el().child(text)),
                btn,
                true,
            )
        }
        ImportWorktreeState::Cancelled => (
            IconName::CircleAlert,
            p.muted,
            tr("Import cancelled").to_string(),
            None,
            None,
            false,
        ),
    };

    Some(
        div()
            .id("import-toast")
            .occlude()
            .absolute()
            .right(px(14.))
            .bottom(px(12.))
            .w(ui_rem(340.))
            .min_h(ui_rem(70.))
            .max_w(relative(0.9))
            .flex()
            .items_start()
            .gap(ui_rem(12.))
            .px(ui_rem(18.))
            .py(ui_rem(12.))
            .corner_popover()
            .border_1()
            .border_color(rgb(p.popover_border))
            .bg(rgb(p.popover))
            .shadow_lg()
            .type_role(TypeRole::Body)
            .text_color(rgb(p.text))
            .child(
                Icon::new(icon)
                    .flex_none()
                    .size(ui_rem(18.))
                    .mt_0p5()
                    .text_color(rgb(color)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .children(detail)
                    .when_some(primary_btn, |d, btn| {
                        d.child(div().flex().items_center().gap_1p5().mt_0p5().child(btn))
                    }),
            )
            .when(persistent, |d| {
                d.child(
                    icon_button("import-toast-close", IconName::Close, tr("Dismiss"))
                        .flex_none()
                        .on_click(actions.on_dismiss),
                )
            }),
    )
}
