//! The query history entity, shared by every Query tab: they record their runs here and their
//! History drawers read it. Writes go to `history.db` off the UI thread; observers are notified
//! once a write has landed.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use manta_app::history::{Filter, HistoryStore, NewRun, Run};
use manta_app::state::now_ms;
use manta_app::ui::prefs::{HistoryRetentionDays, UiPrefs};
use manta_app::ui::theme_runtime::save_ui_prefs;

pub struct RunHistory {
    store: Arc<HistoryStore>,
    /// Runs are not recorded (remembered in `ui.json`).
    paused: bool,
    /// Bumped once each write has landed, so drawers know to reload.
    revision: u64,
    /// New Query tabs open with the drawer shown (remembered in `ui.json`).
    open: bool,
    /// Query history retention window (remembered in `ui.json`).
    retention_days: HistoryRetentionDays,
    /// Live connection names by id (a run keeps the name it had when it ran).
    names: HashMap<String, String>,
}

impl RunHistory {
    pub fn new(store: HistoryStore, prefs: &UiPrefs) -> Self {
        Self {
            store: Arc::new(store),
            paused: prefs.history_paused,
            revision: 0,
            open: prefs.history_open,
            retention_days: prefs.history_retention_days,
            names: HashMap::new(),
        }
    }

    /// Takes the current connection names (after a load or an edit).
    pub fn set_connection_names(&mut self, names: HashMap<String, String>, cx: &mut Context<Self>) {
        self.names = names;
        cx.notify();
    }

    /// The name to show for a run's connection: its live name, else the one it had when it ran,
    /// else its id.
    pub fn connection_name(&self, run: &Run) -> String {
        self.names
            .get(&run.connection_id)
            .cloned()
            .filter(|name| !name.is_empty())
            .or_else(|| Some(run.connection_name.clone()).filter(|name| !name.is_empty()))
            .unwrap_or_else(|| run.connection_id.clone())
    }

    pub fn store(&self) -> Arc<HistoryStore> {
        self.store.clone()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn open_by_default(&self) -> bool {
        self.open
    }

    /// Remembers whether the user last opened or closed the drawer.
    pub fn remember_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = open;
        save_ui_prefs(cx, |prefs| prefs.history_open = open);
    }

    /// Updates the history retention window and prunes runs outside it in the background.
    pub fn set_retention_days(&mut self, days: HistoryRetentionDays, cx: &mut Context<Self>) {
        self.retention_days = days;
        let retention_ms = days.retention_ms();
        self.write(cx, move |store| {
            store.prune_with_retention(now_ms(), retention_ms)
        });
    }

    /// Records `run` (nothing while paused) and drops runs past the retention limits.
    pub fn record(&mut self, run: NewRun, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        let retention_ms = self.retention_days.retention_ms();
        self.write(cx, move |store| {
            store.record(&run)?;
            store.prune_with_retention(now_ms(), retention_ms)
        });
    }

    /// Deletes run `id`.
    pub fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        self.write(cx, move |store| store.delete(id).map(usize::from));
    }

    /// Deletes every run matching `filter` (Clear shown).
    pub fn delete_matching(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.write(cx, move |store| store.delete_matching(&filter));
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Pauses or resumes recording (remembered in `ui.json`).
    pub fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        self.paused = paused;
        save_ui_prefs(cx, |prefs| prefs.history_paused = paused);
        cx.notify();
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
            this.update(cx, |history, cx| {
                history.revision += 1;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
