//! What a tab shows about its export: the progress strip above the bottom bar while it runs,
//! then a toast in the tab body's bottom-right corner (Done and Cancelled hide themselves
//! after 6 s, Failed stays until dismissed or retried).

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::{ExportDialogModel, progress_label, size_label};
use manta_app::export::run::{ExportProgress, ExportSummary};
use manta_app::ui::components::{ghost_button, icon_button};
use manta_app::ui::theme_runtime::{mono_font, palette};

/// How long the Done and Cancelled toasts stay.
const TOAST_FOR: Duration = Duration::from_secs(6);
/// Repaint interval of the progress strip.
const PROGRESS_TICK: Duration = Duration::from_millis(100);
const BAR_WIDTH: f32 = 180.;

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
        rows: u64,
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

/// The timer `state` needs on view `V`: a repaint every 100 ms while Running, a hide after
/// 6 s for Done and Cancelled. `slot` finds the state on the view. The view keeps the task
/// and replaces it on the next state change, which drops (stops) the old one.
pub fn timer<V: 'static>(
    state: &ExportState,
    slot: fn(&mut V) -> &mut ExportState,
    cx: &mut Context<V>,
) -> Option<Task<()>> {
    match state {
        ExportState::Running { .. } => Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_TICK).await;
                let running = this.update(cx, |view, cx| {
                    cx.notify();
                    slot(view).running()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })),
        ExportState::Done(_) | ExportState::Cancelled => Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_FOR).await;
            this.update(cx, |view, cx| {
                *slot(view) = ExportState::Idle;
                cx.notify();
            })
            .ok();
        })),
        ExportState::Idle | ExportState::Failed { .. } => None,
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
    let fill = match total {
        // Determinate: the share written so far.
        Some(total) if *total > 0 => {
            let share = (rows as f32 / *total as f32).min(1.0);
            div().h_full().w(px(BAR_WIDTH * share))
        }
        Some(_) => div().h_full().w_full(),
        // Indeterminate: a quarter-width segment sweeping across every 1.5 s.
        None => {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            let phase = (ms % 1500) as f32 / 1500.;
            let width = BAR_WIDTH / 4.;
            div()
                .h_full()
                .w(px(width))
                .ml(px((BAR_WIDTH - width) * phase))
        }
    };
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
            .text_size(px(11.))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .text_color(rgb(p.text))
                    .child(Icon::new(IconName::Download).size_3p5())
                    .child(div().flex_none().child("Exporting"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(file_name.clone()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(BAR_WIDTH))
                    .h(px(5.))
                    .rounded(px(9.))
                    .overflow_hidden()
                    .bg(rgb(p.selected))
                    .child(fill.rounded(px(9.)).bg(rgb(p.accent))),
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
                ghost_button("export-cancel", "Cancel", None)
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
    let detail = || div().text_size(px(11.)).text_color(rgb(p.muted));
    let (icon, color, title, detail) = match state {
        ExportState::Idle | ExportState::Running { .. } => return None,
        ExportState::Done(summary) => (
            IconName::CircleCheck,
            p.success,
            format!("Exported {}", rows_word(summary.rows)),
            // A long path truncates; size and time stay visible.
            Some(
                detail()
                    .flex()
                    .font_family(mono_font(cx))
                    .child(div().min_w_0().truncate().child(tilde(&summary.path)))
                    .child(div().flex_none().child(format!(
                        " · {} · {:.1} s",
                        size_label(summary.bytes),
                        summary.elapsed.as_secs_f64()
                    ))),
            ),
        ),
        ExportState::Failed { rows, reason, .. } => (
            IconName::CircleAlert,
            p.danger,
            format!("Export failed after {}", rows_word(*rows)),
            Some(detail().child(format!(
                "{}. The partial file was removed.",
                reason.trim_end_matches('.')
            ))),
        ),
        ExportState::Cancelled => (
            IconName::CircleAlert,
            p.muted,
            "Export cancelled".to_string(),
            None,
        ),
    };
    let button = match state {
        ExportState::Done(summary) => {
            let path = summary.path.clone();
            Some(
                ghost_button("export-show-in-folder", "Show in folder", None)
                    .flex_none()
                    .on_click(move |_, _, cx| cx.reveal_path(&path))
                    .into_any_element(),
            )
        }
        ExportState::Failed { .. } => Some(
            ghost_button("export-retry", "Retry", Some(IconName::RefreshCw))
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
            .w(px(340.))
            .max_w(relative(0.9))
            .flex()
            .items_start()
            .gap_2p5()
            .px_3()
            .py_2p5()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(p.popover_border))
            .bg(rgb(p.popover))
            .shadow_lg()
            .text_size(px(12.))
            .text_color(rgb(p.text))
            .child(
                Icon::new(icon)
                    .flex_none()
                    .size_4()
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
                    .child(div().truncate().child(title))
                    .children(detail),
            )
            .children(button)
            .when(failed, |d| {
                d.child(
                    icon_button("export-toast-close", IconName::Close, "Dismiss")
                        .flex_none()
                        .on_click(actions.on_dismiss),
                )
            }),
    )
}

/// `1 row`, `48,213 rows`.
fn rows_word(n: u64) -> String {
    if n == 1 {
        "1 row".into()
    } else {
        progress_label(n, None)
    }
}

/// The path with the home folder shown as `~`.
fn tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
