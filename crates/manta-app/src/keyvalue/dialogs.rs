//! Which dialog of a tab is open, what waits for a save, and what a dialog knows of its key.

use crate::i18n::tr;
use crate::trf;
use manta_core::keyvalue::{KvBytes, KvKeyInfo, KvType};

use super::action::KeyAction;
use super::type_name;
use super::value::length;

/// What waits until the edits of the selected key are saved or dropped.
#[derive(Debug, Clone, PartialEq)]
pub enum Leave {
    Select(Option<KvBytes>),
    Refresh,
    /// Opens the dialog of an action on the selected key.
    Act(KeyAction, KvBytes),
    /// Opens the dialog to delete the keys that match this pattern: the selected key is one.
    DeleteMatching(String),
}

impl Leave {
    fn opens_dialog(&self) -> bool {
        matches!(self, Self::Act(..) | Self::DeleteMatching(_))
    }

    /// Whether the selected key is to be deleted next, so that nobody saves it.
    pub fn deletes(&self) -> bool {
        matches!(
            self,
            Self::Act(KeyAction::Delete, _) | Self::DeleteMatching(_)
        )
    }
}

/// Names one opening of a dialog, so that an answer finds the dialog that asked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DialogId(u64);

/// At most one dialog, and at most one thing that waits. The user never gets a dialog over the one
/// they type in.
pub struct Dialogs<D> {
    last: u64,
    open: Option<(DialogId, D)>,
    waiting: Option<Leave>,
}

impl<D> Default for Dialogs<D> {
    fn default() -> Self {
        Self {
            last: 0,
            open: None,
            waiting: None,
        }
    }
}

impl<D> Dialogs<D> {
    /// Opens a dialog, unless one is open.
    pub fn open(&mut self, dialog: D) -> Option<DialogId> {
        if self.is_open() {
            return None;
        }
        self.drop_waiting_dialog();
        self.last += 1;
        let id = DialogId(self.last);
        self.open = Some((id, dialog));
        Some(id)
    }

    /// An action that waits is dropped when a dialog opens: its own would open over it.
    pub fn drop_waiting_dialog(&mut self) {
        self.waiting.take_if(|leave| leave.opens_dialog());
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn id(&self) -> Option<DialogId> {
        self.open.as_ref().map(|(id, _)| *id)
    }

    pub fn current(&self) -> Option<&D> {
        self.open.as_ref().map(|(_, dialog)| dialog)
    }

    pub fn current_mut(&mut self) -> Option<&mut D> {
        self.open.as_mut().map(|(_, dialog)| dialog)
    }

    /// The dialog with this id, if it is still open.
    pub fn get_mut(&mut self, id: DialogId) -> Option<&mut D> {
        let (_, dialog) = self.open.as_mut().filter(|(open, _)| *open == id)?;
        Some(dialog)
    }

    pub fn close(&mut self, id: DialogId) -> Option<D> {
        let (_, dialog) = self.open.take_if(|(open, _)| *open == id)?;
        Some(dialog)
    }

    /// Keeps `leave` for later. An open dialog refuses an action.
    pub fn wait(&mut self, leave: Leave) {
        if !(self.is_open() && leave.opens_dialog()) {
            self.waiting = Some(leave);
        }
    }

    pub fn waiting(&self) -> Option<&Leave> {
        self.waiting.as_ref()
    }

    pub fn take_waiting(&mut self) -> Option<Leave> {
        self.waiting.take()
    }
}

/// What the server says of the key now, compared with what the user saw.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyNow {
    Same,
    Replaced(KvKeyInfo),
    Gone,
}

/// What a dialog shows of its key.
pub struct KeyFacts {
    /// The type that the user saw. The key must still have it when the action runs.
    pub kv_type: KvType,
    /// Empty if it is not known.
    pub length: String,
    pub now: KeyNow,
}

impl KeyFacts {
    /// Compares with the key on the server; `None` if it is gone. Takes the length only if the type
    /// is the same: a key of another type is not the one that the user saw.
    pub fn check(&mut self, read: Option<(KvKeyInfo, Option<u64>)>) {
        self.now = match read {
            Some((info, total_len)) if info.kv_type == self.kv_type => {
                self.length = total_len.map_or(String::new(), |len| length(&info.kv_type, len));
                KeyNow::Same
            }
            Some((info, _)) => KeyNow::Replaced(info),
            None => KeyNow::Gone,
        };
    }

    /// Why the action makes no sense any more, so that only a refresh helps.
    pub fn changed(&self) -> Option<String> {
        match &self.now {
            KeyNow::Same => None,
            KeyNow::Replaced(info) => Some(trf!("This key was replaced: its type was {old_type} and is now {new_type}.", old_type = type_name(&self.kv_type), new_type = type_name(&info.kv_type))),
            KeyNow::Gone => Some(tr("This key no longer exists.").into()),
        }
    }
}

/// What must be read again when a dialog closes without success.
#[derive(Debug, PartialEq)]
pub struct Refresh {
    pub keys: bool,
    pub value: bool,
}

/// `sent` if a try was sent, `maybe_done` if one may have worked. A try that was refused changed no
/// key, but it can mean that the value on the screen is old.
pub fn refresh_after(action: KeyAction, sent: bool, maybe_done: bool) -> Refresh {
    Refresh {
        keys: maybe_done,
        value: sent && action != KeyAction::New,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> KvBytes {
        KvBytes(name.into())
    }

    fn rename(name: &str) -> Leave {
        Leave::Act(KeyAction::Rename, key(name))
    }

    #[test]
    fn a_newly_opened_dialog_drops_a_waiting_action() {
        let mut dialogs = Dialogs::default();
        // Rename A, answered with Save. Before the save ends, the user opens Rename for B.
        dialogs.wait(rename("a"));
        assert!(dialogs.open("b").is_some());
        assert_eq!(dialogs.take_waiting(), None);
        assert_eq!(dialogs.current(), Some(&"b"));

        let mut dialogs = Dialogs::default();
        dialogs.wait(Leave::DeleteMatching("a:*".into()));
        dialogs.open("b");
        assert_eq!(dialogs.take_waiting(), None);

        // Another key or a refresh opens nothing, so it goes on after the save.
        for leave in [Leave::Select(Some(key("c"))), Leave::Refresh] {
            let mut dialogs = Dialogs::default();
            dialogs.wait(leave.clone());
            dialogs.open("b");
            assert_eq!(dialogs.take_waiting(), Some(leave));
        }
    }

    #[test]
    fn nothing_opens_over_an_open_dialog() {
        let mut dialogs = Dialogs::default();
        let first = dialogs.open("b").unwrap();
        for leave in [rename("a"), Leave::DeleteMatching("a:*".into())] {
            dialogs.wait(leave);
            assert_eq!(dialogs.waiting(), None, "it would open over this one");
        }
        assert_eq!(dialogs.open("a"), None);
        assert_eq!((dialogs.id(), dialogs.current()), (Some(first), Some(&"b")));
        assert_eq!(dialogs.close(first), Some("b"));
        assert!(dialogs.open("a").is_some());
    }

    #[test]
    fn edits_of_a_key_that_is_deleted_next_are_not_saved() {
        assert!(Leave::Act(KeyAction::Delete, key("a")).deletes());
        assert!(Leave::DeleteMatching("a:*".into()).deletes());
        assert!(![rename("a"), Leave::Refresh].iter().any(Leave::deletes));
    }

    #[test]
    fn a_waiting_action_opens_after_the_save() {
        let mut dialogs = Dialogs::<()>::default();
        dialogs.wait(rename("a"));
        assert_eq!(dialogs.waiting(), Some(&rename("a")));
        assert_eq!(dialogs.take_waiting(), Some(rename("a")));
        assert_eq!(dialogs.take_waiting(), None);
        // The last wish counts.
        dialogs.wait(rename("a"));
        dialogs.wait(Leave::Select(Some(key("c"))));
        assert_eq!(dialogs.take_waiting(), Some(Leave::Select(Some(key("c")))));
    }

    #[test]
    fn an_answer_is_only_for_the_dialog_that_asked() {
        let mut dialogs = Dialogs::default();
        // Twice the same action on the same key.
        let first = dialogs.open("rename").unwrap();
        assert_eq!(dialogs.close(first), Some("rename"));
        let second = dialogs.open("rename").unwrap();
        assert_eq!(dialogs.get_mut(first), None);
        assert_eq!(dialogs.close(first), None);
        assert_eq!(dialogs.get_mut(second), Some(&mut "rename"));
        assert_eq!(dialogs.close(second), Some("rename"));
        assert!(!dialogs.is_open());
    }

    fn facts(length: &str) -> KeyFacts {
        KeyFacts {
            kv_type: KvType::String,
            length: length.into(),
            now: KeyNow::Same,
        }
    }

    fn info(kv_type: KvType) -> KvKeyInfo {
        KvKeyInfo {
            key: key("k"),
            kv_type,
            ttl_ms: Some(5),
        }
    }

    #[test]
    fn a_replaced_key_keeps_the_type_that_the_user_saw() {
        for shown in ["", "5 bytes"] {
            let mut facts = facts(shown);
            facts.check(Some((info(KvType::Set), Some(3))));
            assert_eq!(facts.kv_type, KvType::String);
            assert_eq!(facts.length, shown, "no fact of the other key");
            assert_eq!(facts.now, KeyNow::Replaced(info(KvType::Set)));
            assert_eq!(
                facts.changed().unwrap(),
                "This key was replaced: its type was string and is now set."
            );
        }
    }

    #[test]
    fn a_missing_key_leaves_only_the_refresh() {
        let mut facts = facts("5 bytes");
        facts.check(None);
        assert_eq!(
            (&facts.kv_type, &*facts.length),
            (&KvType::String, "5 bytes")
        );
        assert!(facts.changed().unwrap().contains("no longer exists"));
    }

    #[test]
    fn the_same_key_gets_its_length() {
        let mut facts = facts("");
        facts.check(Some((info(KvType::String), Some(5))));
        assert_eq!((&*facts.length, facts.changed()), ("5 bytes", None));
        // The length of a JSON document takes the whole document.
        let mut facts = KeyFacts {
            kv_type: KvType::Json,
            ..self::facts("")
        };
        facts.check(Some((info(KvType::Json), None)));
        assert_eq!((&*facts.length, facts.changed()), ("", None));
    }

    #[test]
    fn a_dialog_that_may_have_worked_refreshes_the_keys() {
        for action in [
            KeyAction::New,
            KeyAction::Rename,
            KeyAction::Ttl,
            KeyAction::Delete,
        ] {
            assert!(refresh_after(action, true, true).keys);
            assert!(!refresh_after(action, true, false).keys);
            assert!(!refresh_after(action, false, false).keys);
        }
        assert!(refresh_after(KeyAction::Rename, true, false).value);
        assert!(!refresh_after(KeyAction::Rename, false, false).value);
        assert!(!refresh_after(KeyAction::New, true, true).value);
    }
}
