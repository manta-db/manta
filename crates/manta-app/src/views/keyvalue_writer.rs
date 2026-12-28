//! What the app sends to change the keys of a database, and its entries in the run history.

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use gpui_kit::*;
use manta_app::history::{NewRun, Outcome, Source};
use manta_app::keyvalue::staged::refusal;
use manta_app::keyvalue::{
    DeleteEnd, DeleteJob, DeleteResult, driver_for, flush_history, run_delete,
};
use manta_app::state::now_ms;
use manta_core::connection::ConnectionConfig;
use manta_core::keyvalue::{KvApplyOutcome, KvKeyChange, MAYBE_SAVED};
use manta_drivers::manager::ConnectionManager;
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::JoinError;

use crate::Services;
use crate::run_history::RunHistory;

/// The one way in which the app changes the keys of a database. What it sends goes on, and is
/// recorded, also when the tab or the dialog is closed.
#[derive(Clone)]
pub(crate) struct Writer {
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    store: Arc<ConnectionStore>,
    history: Entity<RunHistory>,
    database: String,
}

impl Writer {
    pub(crate) fn new(services: &Services, history: Entity<RunHistory>, database: String) -> Self {
        Self {
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            store: services.store.clone(),
            history,
            database,
        }
    }

    /// `connection` with the environment tag that is in the store now, for a dialog that asks for
    /// typing on Prod: an open tab can have an old one. Only the tag, because [`refusal`] compares
    /// the other settings.
    pub(crate) fn with_current_tag(&self, mut connection: ConnectionConfig) -> ConnectionConfig {
        if let Ok(Some(now)) = self.store.get(&connection.id) {
            connection.env_tag = now.env_tag;
        }
        connection
    }

    /// Sends `change` once. `edited` is the connection that the user made it on.
    pub(super) fn apply(
        &self,
        edited: ConnectionConfig,
        change: KvKeyChange,
        cx: &mut App,
    ) -> oneshot::Receiver<Result<KvApplyOutcome, String>> {
        let summary = Arc::new(OnceLock::new());
        let count = change.ops.len() as u64;
        let job = send(
            self.manager.clone(),
            self.store.clone(),
            edited.clone(),
            self.database.clone(),
            change,
            summary.clone(),
        );
        self.run(
            &edited,
            job,
            |e| {
                Err(format!(
                    "Background save failed: {e}. The change {MAYBE_SAVED}"
                ))
            },
            move |outcome| {
                let result = match outcome {
                    Ok(KvApplyOutcome::Applied) => Outcome::Affected(count),
                    Err(error) if error.contains(MAYBE_SAVED) => {
                        Outcome::Error("The result is unknown.".into())
                    }
                    _ => return None,
                };
                Some((summary.get()?.clone(), result))
            },
            cx,
        )
    }

    /// Deletes every key that matches `pattern`, until `job.stop` is set or `edited` may not be
    /// used any more.
    pub(super) fn delete_matching(
        &self,
        edited: ConnectionConfig,
        pattern: String,
        job: Arc<DeleteJob>,
        cx: &mut App,
    ) -> oneshot::Receiver<DeleteResult> {
        let (manager, store) = (self.manager.clone(), self.store.clone());
        let (connection, database) = (edited.clone(), self.database.clone());
        let (matching, shared) = (pattern.clone(), job.clone());
        let delete = async move {
            match driver_for(&manager, &connection).await {
                Ok(driver) => {
                    let check = || check(&store, &connection, true);
                    run_delete(&*driver, &database, &matching, &shared, check).await
                }
                Err(error) => DeleteResult {
                    deleted: 0,
                    end: DeleteEnd::Failed(error),
                },
            }
        };
        self.run(
            &edited,
            delete,
            move |e| DeleteResult {
                deleted: job.deleted.load(Ordering::SeqCst),
                end: DeleteEnd::Failed(format!(
                    "Background delete failed: {e}. The change {MAYBE_SAVED}"
                )),
            },
            move |result| {
                // The error can name a key.
                let outcome = match result.error() {
                    Some(_) => Outcome::Error("The delete did not finish.".into()),
                    None => Outcome::Affected(result.deleted),
                };
                Some((result.history(&pattern), outcome))
            },
            cx,
        )
    }

    /// Deletes all keys of the database: `keys`, if the number is known.
    pub(crate) fn flush(
        &self,
        edited: ConnectionConfig,
        keys: Option<u64>,
        cx: &mut App,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (manager, store) = (self.manager.clone(), self.store.clone());
        let (connection, database) = (edited.clone(), self.database.clone());
        let name = database.clone();
        let flush = async move {
            let driver = driver_for(&manager, &connection).await?;
            check(&store, &connection, true).map_err(|why| format!("{why} No key was deleted."))?;
            let result = driver.execute_write(&database, "FLUSHDB ASYNC").await;
            result.map(|_| ()).map_err(|e| e.to_string())
        };
        self.run(
            &edited,
            flush,
            |e| {
                Err(format!(
                    "Background flush failed: {e}. The change {MAYBE_SAVED}"
                ))
            },
            move |result| match result {
                Ok(()) => Some((
                    flush_history(&name, keys, false),
                    keys.map_or(Outcome::Done, Outcome::Affected),
                )),
                Err(error) if error.contains(MAYBE_SAVED) => Some((
                    flush_history(&name, keys, true),
                    Outcome::Error("The result is unknown.".into()),
                )),
                Err(_) => None,
            },
            cx,
        )
    }

    /// Runs `job` in the background. `lost` makes the outcome if it panics, and `entry` the text
    /// and the outcome for the run history, if it belongs there.
    fn run<T: Send + 'static>(
        &self,
        edited: &ConnectionConfig,
        job: impl Future<Output = T> + Send + 'static,
        lost: impl FnOnce(JoinError) -> T + 'static,
        entry: impl FnOnce(&T) -> Option<(String, Outcome)> + 'static,
        cx: &mut App,
    ) -> oneshot::Receiver<T> {
        let (connection_id, connection_name) = (edited.id.clone(), edited.name.clone());
        let (database, at_ms) = (self.database.clone(), now_ms());
        let started = Instant::now();
        let job = self.runtime.spawn(job);
        let history = self.history.clone();
        let (answer, receiver) = oneshot::channel();
        cx.spawn(async move |cx| {
            let outcome = job.await.unwrap_or_else(lost);
            if let Some((sql, result)) = entry(&outcome) {
                let run = NewRun {
                    connection_id,
                    connection_name,
                    database,
                    source: Source::Query,
                    sql,
                    at_ms,
                    duration_ms: started.elapsed().as_millis() as u64,
                    outcome: result,
                };
                history.update(cx, |history, cx| history.record(run, cx));
            }
            // Nobody waits for it when the tab is closed.
            answer.send(outcome).ok();
        })
        .detach();
        receiver
    }
}

/// Whether what the user asked for on `edited` may still be sent. `typed_on_prod`: as for
/// [`refusal`].
fn check(
    store: &ConnectionStore,
    edited: &ConnectionConfig,
    typed_on_prod: bool,
) -> Result<(), String> {
    let now = store.get(&edited.id).map_err(|e| e.to_string())?;
    match refusal(edited, now.as_ref(), typed_on_prod) {
        Some(why) => Err(why.into()),
        None => Ok(()),
    }
}

/// Sends a save. `edited` is the connection that the edits were made on: connecting can take so
/// long that its settings change meanwhile. `summary` gets the text for the run history.
async fn send(
    manager: Arc<ConnectionManager>,
    store: Arc<ConnectionStore>,
    edited: ConnectionConfig,
    database: String,
    change: KvKeyChange,
    summary: Arc<OnceLock<String>>,
) -> Result<KvApplyOutcome, String> {
    let driver = driver_for(&manager, &edited).await?;
    // Before the write: afterwards a lost connection would delay the answer.
    let delete_command = driver.kv_capabilities().await.map_or("UNLINK", |c| c.delete_command());
    summary.set(change.summary_lines(delete_command).join("\n")).ok();
    check(&store, &edited, false).map_err(|why| format!("{why} Nothing was saved."))?;
    driver.kv_apply(&database, change).await.map_err(|e| e.to_string())
}
