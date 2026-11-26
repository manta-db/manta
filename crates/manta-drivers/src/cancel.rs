//! Cancellation by dropping a future (PostgreSQL / MySQL drivers).
//!
//! Every execution on a pooled connection registers `(connection key -> sequence number)`.
//! If the execution's future is dropped before it finished, [`ExecGuard`]'s drop spawns a
//! task that first opens the side channel (cancel connection), then re-checks that the
//! connection is still on *this* execution's sequence number, and only then sends the
//! cancel. A connection that has meanwhile moved on to another execution is left alone.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(crate) struct Executions {
    next: AtomicU64,
    fired: AtomicU64,
    current: Mutex<HashMap<String, u64>>,
}

impl Executions {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks `key` (a backend/connection id) as running a new execution.
    pub(crate) fn begin(&self, key: &str) -> u64 {
        let seq = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.map().insert(key.to_string(), seq);
        seq
    }

    pub(crate) fn is_current(&self, key: &str, seq: u64) -> bool {
        self.map().get(key) == Some(&seq)
    }

    pub(crate) fn end(&self, key: &str, seq: u64) {
        let mut m = self.map();
        if m.get(key) == Some(&seq) {
            m.remove(key);
        }
    }

    /// How many cancels were launched by dropped (unfinished) guards.
    pub(crate) fn cancels_fired(&self) -> u64 {
        self.fired.load(Ordering::SeqCst)
    }

    pub(crate) fn clear(&self) {
        self.map().clear();
    }
}

type CancelFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
type CancelFn = Box<dyn FnOnce(Arc<Executions>, String, u64) -> CancelFuture + Send>;

/// Registered for the duration of one execution; see the module docs.
pub(crate) struct ExecGuard {
    reg: Arc<Executions>,
    key: String,
    seq: u64,
    done: bool,
    on_cancel: Option<CancelFn>,
}

impl ExecGuard {
    /// `on_cancel(reg, key, seq)` must open its side channel, check
    /// `reg.is_current(key, seq)`, send the cancel, and finally call `reg.end(key, seq)`.
    pub(crate) fn begin(
        reg: &Arc<Executions>,
        key: String,
        on_cancel: impl FnOnce(Arc<Executions>, String, u64) -> CancelFuture + Send + 'static,
    ) -> Self {
        let seq = reg.begin(&key);
        Self {
            reg: reg.clone(),
            key,
            seq,
            done: false,
            on_cancel: Some(Box::new(on_cancel)),
        }
    }

    /// The user statement completed: nothing left to cancel.
    pub(crate) fn finish(&mut self) {
        self.done = true;
        self.reg.end(&self.key, self.seq);
    }
}

impl Drop for ExecGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        match (self.on_cancel.take(), tokio::runtime::Handle::try_current()) {
            (Some(f), Ok(rt)) => {
                self.reg.fired.fetch_add(1, Ordering::SeqCst);
                rt.spawn(f(self.reg.clone(), self.key.clone(), self.seq));
            }
            _ => self.reg.end(&self.key, self.seq),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(reg: &Arc<Executions>, key: &str) -> ExecGuard {
        ExecGuard::begin(reg, key.to_string(), |reg, key, seq| {
            Box::pin(async move { reg.end(&key, seq) })
        })
    }

    /// Mirrors a driver method: the body may fail with `?`, `finish()` runs regardless.
    async fn run(reg: &Arc<Executions>, body: Result<(), ()>) -> Result<(), ()> {
        let mut g = guard(reg, "7");
        let out = async { body }.await;
        g.finish();
        out
    }

    #[tokio::test]
    async fn finish_after_an_error_disarms_the_guard() {
        let reg = Arc::new(Executions::default());
        assert!(run(&reg, Err(())).await.is_err());
        assert!(run(&reg, Ok(())).await.is_ok());
        assert_eq!(reg.cancels_fired(), 0);
        assert!(!reg.is_current("7", 1) && !reg.is_current("7", 2));
    }

    #[tokio::test]
    async fn dropping_an_unfinished_guard_fires_the_cancel_once() {
        let reg = Arc::new(Executions::default());
        drop(guard(&reg, "7"));
        assert_eq!(reg.cancels_fired(), 1);
    }
}
