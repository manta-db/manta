//! What a tab shows about its export: the progress strip above the bottom bar while it runs,
//! then a toast in the tab body's bottom-right corner (Done and Cancelled hide themselves
//! after 6 s, Failed stays until dismissed or retried).

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::tooltip_sized;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::{
    ExportDialogModel, failure_text, progress_label, rows_word, size_label,
};
use manta_app::export::run::{ExportProgress, ExportSummary};
use manta_app::ui::chrome::{TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{ghost_button, icon_button};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::TypeRole;

const BAR_WIDTH: f32 = 180.;
/// What the bar and the file name keep in a narrow pane.
const MIN_BAR_WIDTH: f32 = 60.;
const MIN_NAME_WIDTH: f32 = 48.;

pub enum ExportState {
    Idle,
    Running {
        file_name: String,
        progress: ExportProgress,
        /// Rows to write, when known.
        total: Option<u64>,
    },
    Done(ExportSummary),
    Failed {
        /// Rows written before the export failed; `None` when it never started (no file
        /// was created).
        rows: Option<u64>,
        reason: String,
        retry: ExportDialogModel,
    },
    Cancelled,
}

impl ExportState {
    pub fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }
}

/// `⤓ Exporting <b>file</b>`, the 180 px bar, `written / total` and Cancel; `None` unless
/// Running.
pub fn render_strip(
    state: &ExportState,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<Div> {
    let ExportState::Running {
        file_name,
        progress,
        total,
    } = state
    else {
        return None;
    };
    let p = palette(cx);
    let rows = progress.rows.load(Ordering::Relaxed);
    // Shares of the bar, which narrows in a narrow pane.
    let fill = match total {
        // Determinate: the share written so far.
        Some(total) if *total > 0 => {
            let share = (rows as f32 / *total as f32).min(1.0);
            div().h_full().w(relative(share))
        }
        Some(_) => div().h_full().w_full(),
        // Indeterminate: a quarter-width segment sweeping across every 1.5 s.
        None => {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            let phase = (ms % 1500) as f32 / 1500.;
            div().h_full().w(relative(0.25)).ml(relative(0.75 * phase))
        }
    };
    let name = file_name.clone();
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
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .text_color(rgb(p.text))
                    .child(Icon::new(IconName::Download).size_3p5())
                    .child(div().flex_none().child(tr("Exporting")))
                    .child(
                        // A long name keeps its start and extension; hover shows it whole.
                        div()
                            .id("export-strip-file")
                            .min_w(px(MIN_NAME_WIDTH))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(file_name.clone())
                            .tooltip(move |window, cx| {
                                tooltip_sized(Tooltip::new(name.clone())).build(window, cx)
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
                    .child(fill.corner_lg().bg(rgb(p.accent))),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(mono_font(cx))
                    .text_color(rgb(p.muted))
                    .child(progress_label(rows, *total)),
            )
            .child(div().flex_1())
            .child(
                ghost_button("export-cancel", tr("Cancel"), None)
                    .flex_none()
                    .on_click(on_cancel),
            ),
    )
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Callbacks of the toast's buttons.
pub struct ToastActions {
    pub on_retry: ClickHandler,
    pub on_dismiss: ClickHandler,
}

/// The Done, Failed or Cancelled toast, absolutely positioned bottom-right in the tab body
/// (whose element must be `relative`); `None` while Idle or Running.
pub fn render_toast(state: &ExportState, actions: ToastActions, cx: &App) -> Option<Stateful<Div>> {
    let p = palette(cx);
    let detail = || div().type_role(TypeRole::Secondary).text_color(rgb(p.muted));
    let (icon, color, title, detail) = match state {
        ExportState::Idle | ExportState::Running { .. } => return None,
        ExportState::Done(summary) => (
            IconName::CircleCheck,
            p.success,
            trf!("Exported {rows}", rows = rows_word(summary.rows)),
            // The path has a line of its own: a long one keeps its end (the file name), and
            // hover shows it whole.
            Some({
                let path = tilde(&summary.path);
                let tip = path.clone();
                detail()
                    .flex()
                    .flex_col()
                    .font_family(mono_font(cx))
                    .child(
                        div()
                            .id("export-toast-path")
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .child(path)
                            .tooltip(move |window, cx| {
                                tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                            }),
                    )
                    .child(format!(
                        "{} · {:.1} s",
                        size_label(summary.bytes),
                        summary.elapsed.as_secs_f64()
                    ))
            }),
        ),
        ExportState::Failed { rows, reason, .. } => {
            let (title, text) = failure_text(*rows, reason);
            (
                IconName::CircleAlert,
                p.danger,
                title,
                Some(detail().child(text)),
            )
        }
        ExportState::Cancelled => (
            IconName::CircleAlert,
            p.muted,
            tr("Export cancelled").to_string(),
            None,
        ),
    };
    let button = match state {
        ExportState::Done(summary) => {
            let path = summary.path.clone();
            Some(
                ghost_button("export-show-in-folder", tr("Show in folder"), None)
                    .flex_none()
                    .on_click(move |_, _, cx| cx.reveal_path(&path))
                    .into_any_element(),
            )
        }
        ExportState::Failed { .. } => Some(
            ghost_button("export-retry", tr("Retry"), Some(IconName::RefreshCw))
                .flex_none()
                .on_click(actions.on_retry)
                .into_any_element(),
        ),
        _ => None,
    };
    let failed = matches!(state, ExportState::Failed { .. });
    Some(
        div()
            .id("export-toast")
            .occlude()
            .absolute()
            .right(px(14.))
            .bottom(px(10.))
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
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                    .children(detail),
            )
            .children(button)
            .when(failed, |d| {
                d.child(
                    icon_button("export-toast-close", IconName::Close, tr("Dismiss"))
                        .flex_none()
                        .on_click(actions.on_dismiss),
                )
            }),
    )
}

/// The path with the home folder shown as `~`.
fn tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
