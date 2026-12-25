//! Key browser of a key-value connection (`DataModel::KeyValue`), one per `TabKind::KeyValue`
//! tab. It shows its pattern and a loading state; it does not load keys yet.

use gpui_kit::*;
use manta_app::ui::chrome::{TypeStyleExt as _, empty_state, sub_strip_frame};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::keyvalue::KvBytes;

use crate::Services;
use crate::run_history::RunHistory;

/// Events emitted by [`KeyValueView`] to [`crate::panes::Shell`].
#[expect(dead_code, reason = "the shell handles these; the view emits none until it loads keys")]
pub enum KeyValueViewEvent {
    OpenInQuery(String),
    SelectionChanged(Option<String>),
    KeysLoaded(Vec<KvBytes>),
    KeyspaceChanged,
}

pub struct KeyValueView {
    key: WorktreeKey,
    connection_name: String,
    pattern: String,
}

impl EventEmitter<KeyValueViewEvent> for KeyValueView {}

impl KeyValueView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: WorktreeKey,
        conn: &ConnectionConfig,
        pattern: String,
        _selected: Option<String>,
        _history: Entity<RunHistory>,
        _services: &Services,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            key,
            connection_name: conn.name.clone(),
            pattern,
        }
    }

    pub fn set_connection(&mut self, conn: &ConnectionConfig, cx: &mut Context<Self>) {
        self.connection_name = conn.name.clone();
        cx.notify();
    }
}

impl Render for KeyValueView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let place = format!("{} · {}", self.connection_name, self.key.database);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(
                sub_strip_frame(&p)
                    .type_role(TypeRole::Body)
                    .font_family(mono_font(cx))
                    .text_color(rgb(p.text))
                    .child(self.pattern.clone()),
            )
            .child(empty_state(&p, format!("Loading keys of {place}…")))
    }
}
