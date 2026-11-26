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
                rt.spawn(f(self.reg.clone(), self.key.clone(), self.seq));
            }
            _ => self.reg.end(&self.key, self.seq),
        }
    }
}
