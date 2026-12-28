//! One tab's export, from the dialog to the toast: the Export dialog, the save prompt, the
//! background job and its progress strip and toast. A host view `V` (the Table tab, the
//! Query tab) owns one [`ExportController<V>`], describes what it exports with an
//! [`ExportSource`], and renders the strip, toast and dialog where it wants them.

use manta_app::trf;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::*;
use manta_app::export::dialog::{ExportDialogModel, ExportOrigin};
use manta_app::export::run::{ExportError, ExportProgress, run_export, write_loaded};
use manta_app::ui::theme_runtime::{current_ui_prefs, save_ui_prefs};
use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, DriverProvider as _, ObjectSchema, Value};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::views::HoistedModalChanged;
use crate::views::export_dialog::{ExportDialog, ExportDialogEvent};
use crate::views::export_status::{self, ExportState, ToastActions};

/// How long the Done and Cancelled toasts stay.
const TOAST_FOR: Duration = Duration::from_secs(6);
/// Repaint interval of the progress strip.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// What a host exports, taken when the dialog opens.
pub struct ExportSource {
    pub origin: ExportOrigin,
    pub engine: EngineKind,
    /// `<qualified object> · <connection> (<engine>)`.
    pub subtitle: String,
    /// The loaded result: the preview's first rows, and all of it for `RowsChoice::Loaded`.
    pub columns: Vec<ColumnInfo>,
    pub rows: Vec<Vec<Value>>,
    /// The source table's structure, for CREATE TABLE (Table tab only).
    pub structure: Option<ObjectSchema>,
    pub manager: Arc<ConnectionManager>,
    pub connection_id: String,
    pub database: String,
    pub runtime: Handle,
}

pub struct ExportController<V: 'static> {
    /// Finds this controller on its host.
    slot: fn(&mut V) -> &mut ExportController<V>,
    /// The host's current [`ExportSource`]; `None` when there is nothing to export.
    source: fn(&V) -> Option<ExportSource>,
    state: ExportState,
    dialog: Option<(Entity<ExportDialog>, Subscription)>,
    /// What the open dialog exports from.
    pending: Option<ExportSource>,
    /// Focus to give back when the dialog closes.
    restore_focus: Option<FocusHandle>,
    /// The open save prompt; dropping it ignores its answer.
    prompt: Option<Task<()>>,
    /// Repaint (Running) or hide (Done, Cancelled) timer; replaced on every state change.
    timer: Option<Task<()>>,
    job: Option<AbortHandle>,
}

impl<V: 'static> Drop for ExportController<V> {
    fn drop(&mut self) {
        // The export stops with its tab; its temp file is removed either way.
        self.stop_job();
    }
}

impl<V: 'static> ExportController<V> {
    /// Stops the running job: the flag stops a write that can no longer be aborted before
    /// its rename, and the abort drops the read, which cancels it server-side and frees the
    /// connection at once (SQLite).
    fn stop_job(&mut self) {
        if let ExportState::Running { progress, .. } = &self.state {
            progress.cancel.store(true, Ordering::SeqCst);
        }
        if let Some(job) = self.job.take() {
            job.abort();
        }
    }
}

impl<V: EventEmitter<HoistedModalChanged> + 'static> ExportController<V> {
    pub fn new(
        slot: fn(&mut V) -> &mut ExportController<V>,
        source: fn(&V) -> Option<ExportSource>,
    ) -> Self {
        Self {
            slot,
            source,
            state: ExportState::Idle,
            dialog: None,
            pending: None,
            restore_focus: None,
            prompt: None,
            timer: None,
            job: None,
        }
    }

    pub fn running(&self) -> bool {
        self.state.running()
    }

    /// Opens the dialog with the remembered format and options.
    pub fn open(&mut self, source: Option<ExportSource>, window: &mut Window, cx: &mut Context<V>) {
        let Some(source) = source else {
            return;
        };
        let model = ExportDialogModel::new(
            source.origin.clone(),
            source.engine,
            current_ui_prefs(cx).export,
        );
        self.show_dialog(model, source, window, cx);
    }

    fn show_dialog(
        &mut self,
        model: ExportDialogModel,
        source: ExportSource,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        if self.running() || self.dialog.is_some() {
            return;
        }
        let dialog = cx.new(|cx| {
            ExportDialog::new(
                model,
                source.subtitle.clone(),
                source.columns.clone(),
                &source.rows,
                source.structure.clone(),
                window,
                cx,
            )
        });
        let slot = self.slot;
        let events = cx.subscribe_in(
            &dialog,
            window,
            move |host, _, event: &ExportDialogEvent, window, cx| {
                let this = slot(host);
                match event {
                    ExportDialogEvent::Confirmed(model) => {
                        this.choose_path(model.clone(), window, cx)
                    }
                    ExportDialogEvent::Cancelled => {
                        // A save prompt still open is answered into the void.
                        this.prompt = None;
                        this.pending = None;
                        this.close_dialog(window, cx);
                    }
                }
            },
        );
        self.restore_focus = window.focused(cx);
        dialog.read(cx).first_focus().focus(window, cx);
        self.dialog = Some((dialog, events));
        self.pending = Some(source);
        cx.emit(HoistedModalChanged);
        cx.notify();
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<V>) {
        self.dialog = None;
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.emit(HoistedModalChanged);
        cx.notify();
    }

    /// The save prompt. A chosen path closes the dialog and starts the export; a cancelled
    /// prompt leaves the dialog open.
    fn choose_path(&mut self, model: ExportDialogModel, window: &mut Window, cx: &mut Context<V>) {
        if self.prompt.is_some() {
            return;
        }
        // The last export's folder, unless it is gone since.
        let dir = current_ui_prefs(cx)
            .export_dir
            .filter(|dir| dir.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&model.suggested_file_name()));
        let slot = self.slot;
        self.prompt = Some(cx.spawn_in(window, async move |host, cx| {
            let picked = rx.await;
            host.update_in(cx, |host, window, cx| {
                let this = slot(host);
                this.prompt = None;
                match picked {
                    Ok(Ok(Some(path))) => {
                        let source = this.pending.take();
                        this.close_dialog(window, cx);
                        if let Some(source) = source {
                            this.start(model, path, source, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.pending = None;
                        this.close_dialog(window, cx);
                        let reason = trf!("The save dialog could not open: {err}", err = err);
                        this.set_state(
                            ExportState::Failed {
                                rows: None,
                                reason,
                                retry: model,
                            },
                            cx,
                        );
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
            })
            .ok();
        }));
    }

    fn start(
        &mut self,
        model: ExportDialogModel,
        path: PathBuf,
        source: ExportSource,
        cx: &mut Context<V>,
    ) {
        if self.running() {
            return;
        }
        save_ui_prefs(cx, |p| p.export_dir = path.parent().map(Path::to_path_buf));
        let ddl = source
            .structure
            .as_ref()
            .map(|structure| model.create_table_ddl(structure));
        let writer = model.writer(ddl);
        let progress = ExportProgress::default();
        let file_name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let (job, total) = match model.source() {
            Some(read) => {
                let (manager, conn, db) = (source.manager, source.connection_id, source.database);
                let progress = progress.clone();
                let job = source.runtime.spawn(async move {
                    let driver = manager
                        .driver(&conn)
                        .await
                        .map_err(|e| ExportError::Failed {
                            rows: 0,
                            reason: e.to_string(),
                        })?;
                    run_export(driver, db, read, writer, path, progress).await
                });
                let total = match &model.origin {
                    ExportOrigin::Table { total, .. } => *total,
                    ExportOrigin::Query { .. } | ExportOrigin::Keys { .. } => None,
                };
                (job, total)
            }
            None => {
                let (columns, rows) = (source.columns, source.rows);
                let cancel = progress.cancel.clone();
                let job = source
                    .runtime
                    .spawn_blocking(move || write_loaded(&columns, &rows, writer, &path, &cancel));
                // `write_loaded` reports no progress: the bar is indeterminate.
                (job, None)
            }
        };
        let id = job.id();
        self.job = Some(job.abort_handle());
        let slot = self.slot;
        cx.spawn(async move |host, cx| {
            let result = match job.await {
                Ok(result) => result,
                // Aborted by Cancel, which already showed Cancelled.
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(ExportError::Failed {
                    rows: 0,
                    reason: trf!("background task failed: {err}", err = e),
                }),
            };
            host.update(cx, |host, cx| {
                let this = slot(host);
                if this.job.as_ref().map(AbortHandle::id) == Some(id) {
                    this.job = None;
                } else if !(result.is_ok() && matches!(this.state, ExportState::Cancelled)) {
                    // Cancelled while the job was ending. Only a file renamed into place
                    // before the click is worth correcting the Cancelled toast for.
                    return;
                }
                let state = match result {
                    Ok(summary) => ExportState::Done(summary),
                    Err(ExportError::Cancelled) => ExportState::Cancelled,
                    Err(ExportError::Failed { rows, reason }) => ExportState::Failed {
                        rows: Some(rows),
                        reason,
                        retry: model,
                    },
                };
                this.set_state(state, cx);
            })
            .ok();
        })
        .detach();
        let running = ExportState::Running {
            file_name,
            progress,
            total,
        };
        self.set_state(running, cx);
    }

    fn set_state(&mut self, state: ExportState, cx: &mut Context<V>) {
        let slot = self.slot;
        self.timer = match state {
            ExportState::Running { .. } => Some(cx.spawn(async move |host, cx| {
                loop {
                    cx.background_executor().timer(PROGRESS_TICK).await;
                    let running = host.update(cx, |host, cx| {
                        cx.notify();
                        slot(host).running()
                    });
                    if !matches!(running, Ok(true)) {
                        break;
                    }
                }
            })),
            ExportState::Done(_) | ExportState::Cancelled => {
                Some(cx.spawn(async move |host, cx| {
                    cx.background_executor().timer(TOAST_FOR).await;
                    host.update(cx, |host, cx| {
                        let this = slot(host);
                        this.state = ExportState::Idle;
                        this.timer = None;
                        cx.notify();
                    })
                    .ok();
                }))
            }
            ExportState::Idle | ExportState::Failed { .. } => None,
        };
        self.state = state;
        cx.notify();
    }

    /// Cancel on the strip: Cancelled at once, without waiting for the job to notice.
    fn cancel(&mut self, cx: &mut Context<V>) {
        if !self.running() {
            return;
        }
        self.stop_job();
        self.set_state(ExportState::Cancelled, cx);
    }

    /// Retry on the Failed toast: the dialog again with the same choices, for what the tab
    /// shows now (a fixed filter or query). With nothing to export right now (no page
    /// loaded, a run under way) the toast stays.
    fn retry(&mut self, source: Option<ExportSource>, window: &mut Window, cx: &mut Context<V>) {
        if source.is_none() {
            return;
        }
        let state = std::mem::replace(&mut self.state, ExportState::Idle);
        self.timer = None;
        if let (ExportState::Failed { retry, .. }, Some(source)) = (state, source) {
            let model = ExportDialogModel::retry_from(&retry, source.origin.clone());
            self.show_dialog(model, source, window, cx);
        }
        cx.notify();
    }

    /// The running strip, for the host's bottom area.
    pub fn render_strip(&self, cx: &mut Context<V>) -> Option<Div> {
        let slot = self.slot;
        export_status::render_strip(
            &self.state,
            cx.listener(move |host, _: &ClickEvent, _, cx| slot(host).cancel(cx)),
            cx,
        )
    }

    /// The toast, for a `relative` host body.
    pub fn render_toast(&self, cx: &mut Context<V>) -> Option<Stateful<Div>> {
        let (slot, source) = (self.slot, self.source);
        let actions = ToastActions {
            on_retry: Box::new(cx.listener(move |host, _: &ClickEvent, window, cx| {
                let current = source(host);
                slot(host).retry(current, window, cx)
            })),
            on_dismiss: Box::new(cx.listener(move |host, _: &ClickEvent, _, cx| {
                slot(host).set_state(ExportState::Idle, cx)
            })),
        };
        export_status::render_toast(&self.state, actions, cx)
    }

    /// The open [`ExportDialog`] entity, hoisted by `Shell::render`.
    pub fn dialog(&self) -> Option<Entity<ExportDialog>> {
        self.dialog.as_ref().map(|(d, _)| d.clone())
    }
}
