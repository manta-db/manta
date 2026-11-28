//! The query history entity, shared by every Query tab: they record their runs here and their
//! History drawers read it. Writes go to `history.db` off the UI thread; observers are notified
//! once a write has landed.

use std::sync::Arc;

use gpui_kit::*;
use manta_app::history::{HistoryStore, NewRun};
use manta_app::state::now_ms;
use manta_app::ui::prefs::UiPrefs;

pub struct RunHistory {
    store: Arc<HistoryStore>,
    /// Runs are not recorded (remembered in `ui.json`).
    paused: bool,
}

impl RunHistory {
    pub fn new(store: HistoryStore, prefs: &UiPrefs) -> Self {
        Self {
            store: Arc::new(store),
            paused: prefs.history_paused,
        }
    }

    /// Records `run` (nothing while paused) and drops runs past the retention limits.
    pub fn record(&mut self, run: NewRun, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        self.write(cx, move |store| {
            store.record(&run)?;
            store.prune(now_ms())
        });
    }

    /// Drops every run of a deleted connection.
    pub fn forget_connection(&mut self, connection_id: String, cx: &mut Context<Self>) {
        self.write(cx, move |store| store.forget_connection(&connection_id));
    }

    /// Runs `change` on the background executor, then notifies observers. A failure is logged:
    /// the history is a convenience and never gets in the way of a run.
    fn write(
        &self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&HistoryStore) -> rusqlite::Result<usize> + Send + 'static,
    ) {
        let store = self.store.clone();
        let job = cx.background_executor().spawn(async move {
            if let Err(e) = change(&store) {
                log::warn!("cannot update the query history: {e}");
            }
        });
        cx.spawn(async move |this, cx| {
            job.await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }
}
