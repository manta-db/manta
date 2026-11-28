//! The query library entity, shared by the shell (saved queries in the worktree column) and
//! every Query tab (Save). Each change notifies observers and is written to disk on a
//! background thread.

use std::path::PathBuf;

use gpui_kit::*;
use manta_app::query_library::{LibraryWriter, QueryLibrary};

pub struct Library {
    data: QueryLibrary,
    writer: LibraryWriter,
    path: PathBuf,
}

impl Library {
    /// The library `data`, saved to `path` on every change.
    pub fn new(data: QueryLibrary, path: PathBuf) -> Self {
        Self {
            data,
            writer: LibraryWriter::default(),
            path,
        }
    }

    pub fn data(&self) -> &QueryLibrary {
        &self.data
    }

    /// Applies `change`, notifies observers and saves off the UI thread.
    pub fn change<R>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut QueryLibrary) -> R,
    ) -> R {
        let out = change(&mut self.data);
        self.writer.stage(self.data.clone());
        let (writer, path) = (self.writer.clone(), self.path.clone());
        cx.background_executor()
            .spawn(async move { writer.flush(&path) })
            .detach();
        cx.notify();
        out
    }
}
