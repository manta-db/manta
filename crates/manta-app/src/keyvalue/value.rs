//! The loaded pages of one key, the edits on top of them, and the rows that show both.

use crate::i18n::tr;
use crate::trf;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use manta_core::connection::AccessMode;
use manta_core::keyvalue::{
    KvBytes, KvItems, KvKeyChange, KvOp, KvReadRequest, KvStreamEntry, KvStreamGroup, KvType,
    KvValuePage, LIST_DELETE_MARKER, MAYBE_SAVED,
};

use super::json_tree::JsonTree;
use super::keys::{KeyTtl, ttl_left};
use super::staged::{
    KvElement, MAX_EDIT_BYTES, SaveBlock, StagedKey, TextFormat, edited_bytes, element_of,
    parse_text, save_block,
};
use super::{Glob, search_pattern};
use crate::backup::format_bytes;
use crate::grid::thousands;

/// Items per "load more".
const MORE_ITEMS: usize = 1_000;
const MORE_ENTRIES: usize = 500;
/// The longest line of a preview.
const MAX_LINE_CHARS: usize = 500;

/// What the newest page says about the key.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueMeta {
    pub kv_type: KvType,
    pub total_len: u64,
    pub encoding: Option<String>,
    pub memory_bytes: Option<u64>,
    ttl_ms: Option<u64>,
    loaded: Instant,
}

impl ValueMeta {
    /// The length with its unit. Empty for a type whose length is not known.
    pub fn length(&self) -> String {
        length(&self.kv_type, self.total_len)
    }
}

/// See [`ValueMeta::length`].
pub fn length(kv_type: &KvType, total_len: u64) -> String {
    let count = thousands(total_len);
    match (kv_type, total_len) {
        (KvType::String | KvType::Json, 1024..) => format_bytes(total_len),
        (KvType::String | KvType::Json, 1) => tr("1 byte").into(),
        (KvType::String | KvType::Json, _) => trf!("{count} bytes", count = count),
        (KvType::Hash, 1) => tr("1 field").into(),
        (KvType::Hash, _) => trf!("{count} fields", count = count),
        (KvType::List, 1) => tr("1 item").into(),
        (KvType::List, _) => trf!("{count} items", count = count),
        (KvType::Set | KvType::ZSet, 1) => tr("1 member").into(),
        (KvType::Set | KvType::ZSet, _) => trf!("{count} members", count = count),
        (KvType::Stream, 1) => tr("1 entry").into(),
        (KvType::Stream, _) => trf!("{count} entries", count = count),
        (KvType::Other(_), _) => String::new(),
    }
}

/// What a filter looks at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterScope {
    /// The names of all fields or members.
    Server,
    /// The list items that are loaded.
    LoadedItems,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowState {
    Unchanged,
    Changed,
    Deleted,
    Added,
}

/// What a row shows next to its name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowValue<'a> {
    /// A set member is only a name.
    Nothing,
    Bytes(&'a KvBytes),
    Score(&'a str),
    Fields(&'a [(KvBytes, KvBytes)]),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueRow<'a> {
    /// Names the row for the edit functions. `None` for a list item or a stream entry that is not
    /// saved: it can only be undone.
    pub element: Option<&'a KvElement>,
    pub state: RowState,
    /// With the staged edit. A deleted row shows what was loaded.
    pub value: RowValue<'a>,
    /// What the server has, or `None` if this is not known to exist there.
    pub loaded: Option<RowValue<'a>>,
    ttl: Option<(u64, Instant)>,
    ttl_known: bool,
}

impl ValueRow<'_> {
    /// The TTL of a hash field. `None` if it is not known, because the filter hides the field.
    pub fn ttl_at(&self, now: Instant) -> Option<KeyTtl> {
        self.ttl_known.then(|| match self.ttl {
            Some((ttl_ms, loaded)) => ttl_left(Some(ttl_ms), loaded, now),
            None => KeyTtl::Persistent,
        })
    }
}

/// One loaded element of a collection.
struct Item {
    element: KvElement,
    data: ItemData,
    ttl: Option<(u64, Instant)>,
}

enum ItemData {
    Nothing,
    Bytes(KvBytes),
    Score(String),
    Fields(Vec<(KvBytes, KvBytes)>),
}

impl Item {
    fn value(&self) -> RowValue<'_> {
        match &self.data {
            ItemData::Nothing => RowValue::Nothing,
            ItemData::Bytes(value) => RowValue::Bytes(value),
            ItemData::Score(score) => RowValue::Score(score),
            ItemData::Fields(fields) => RowValue::Fields(fields),
        }
    }
}

/// Where a row comes from: positions in the loaded items and in the staged ops.
enum Slot {
    Loaded {
        item: usize,
        op: Option<usize>,
    },
    /// An added row, or an edited one that is not among the loaded items: the filter hides it.
    Staged {
        op: usize,
        element: Option<KvElement>,
    },
}

/// What is typed in the form for a new field, item, member or entry.
pub struct NewElement<'a> {
    /// Of a hash field or a stream field.
    pub name: &'a str,
    pub score: &'a str,
    /// Of a stream entry.
    pub id: &'a str,
    /// The fields of a stream entry before the one in `name` and `text`.
    pub fields: Vec<(KvBytes, KvBytes)>,
    /// A list item goes to the front.
    pub front: bool,
    pub format: TextFormat,
    pub text: &'a str,
}

/// The value of one key as far as it is loaded, with its staged edits.
pub struct KeyValue {
    key: KvBytes,
    /// Why the last read failed.
    pub error: Option<String>,
    meta: Option<ValueMeta>,
    /// The loaded part of a string, or a JSON document.
    text: KvBytes,
    items: Vec<Item>,
    /// Where each element is in `items`.
    index: HashMap<KvElement, usize>,
    groups: Vec<KvStreamGroup>,
    /// Where the next page starts; `None` after the last one.
    next_cursor: Option<String>,
    /// The next page is a first page, which replaces what is loaded.
    restart: bool,
    /// Names the read whose answer counts.
    ticket: Option<u64>,
    filter: String,
    /// `None` until the type of the key is known.
    staged: Option<StagedKey>,
    saving: bool,
    /// An earlier save of the staged edits may have worked.
    maybe_saved: bool,
    /// The connection settings changed after the value was loaded.
    detached: bool,
    /// The rows. Built when the pages, the filter or the edits change, not when they are shown.
    slots: Vec<Slot>,
}

/// Reading.
impl KeyValue {
    /// Loads nothing before [`Self::reload`].
    pub fn new(key: KvBytes) -> Self {
        Self {
            key,
            error: None,
            meta: None,
            text: KvBytes(Vec::new()),
            items: Vec::new(),
            index: HashMap::new(),
            groups: Vec::new(),
            next_cursor: None,
            restart: true,
            ticket: None,
            filter: String::new(),
            staged: None,
            saving: false,
            maybe_saved: false,
            detached: false,
            slots: Vec::new(),
        }
    }

    /// Reads the value from the start. This drops the staged edits, so ask the user first. What is
    /// loaded stays until the answer arrives, but cannot be edited.
    pub fn reload(&mut self) -> (u64, KvReadRequest) {
        self.staged = None;
        self.restart = true;
        self.detached = false;
        self.maybe_saved = false;
        self.build_rows();
        self.request()
    }

    /// The connection may now point to another server. What is loaded and the edits stay to be
    /// seen, but until [`Self::reload`] nothing is read into them and nothing is saved.
    pub fn connection_changed(&mut self) {
        self.detached = true;
        self.ticket = None;
    }

    /// Reads the next page, or again the page that failed. `None` while a read runs, and if there
    /// is no next page.
    pub fn load_more(&mut self) -> Option<(u64, KvReadRequest)> {
        (!self.loading() && self.can_load_more()).then(|| self.request())
    }

    /// Whether there is a next page. A string is loaded up to the size that can be edited.
    pub fn can_load_more(&self) -> bool {
        !self.detached
            && (self.restart || (self.next_cursor.is_some() && self.text.0.len() < MAX_EDIT_BYTES))
    }

    /// Whether the answer to a request is missing.
    pub fn loading(&self) -> bool {
        self.ticket.is_some()
    }

    /// `None` if the key cannot be filtered.
    pub fn filter_scope(&self) -> Option<FilterScope> {
        match self.meta.as_ref()?.kv_type {
            KvType::Hash | KvType::Set | KvType::ZSet => Some(FilterScope::Server),
            KvType::List => Some(FilterScope::LoadedItems),
            // The server cannot filter stream entries, and they have many fields.
            KvType::Stream | KvType::String | KvType::Json | KvType::Other(_) => None,
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Shows only what matches `input`, a glob or a part of the text. Returns the read that this
    /// needs. The staged edits stay.
    pub fn set_filter(&mut self, input: &str) -> Option<(u64, KvReadRequest)> {
        let scope = self.filter_scope()?;
        if input == self.filter || self.detached {
            return None;
        }
        self.filter = input.into();
        if scope == FilterScope::Server {
            self.clear();
            self.restart = true;
        }
        self.build_rows();
        (scope == FilterScope::Server).then(|| self.request())
    }

    /// Takes the answer to the request with this ticket. Returns `false` for any other answer,
    /// which is too late.
    pub fn finish(&mut self, ticket: u64, page: Result<KvValuePage, String>, now: Instant) -> bool {
        if self.ticket != Some(ticket) {
            return false;
        }
        self.ticket = None;
        match page {
            Ok(page) => self.push(page, now),
            Err(error) => self.error = Some(error),
        }
        true
    }

    fn request(&mut self) -> (u64, KvReadRequest) {
        // Shared by all keys, so that the answer for one key never counts for another.
        static TICKETS: AtomicU64 = AtomicU64::new(0);
        let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
        self.ticket = Some(ticket);
        self.error = None;
        let (cursor, count) = match self.kv_type() {
            // 0 is the usual size of the driver.
            _ if self.restart => (None, 0),
            Some(KvType::String) => (self.next_cursor.clone(), MAX_EDIT_BYTES - self.text.0.len()),
            Some(KvType::Stream) => (self.next_cursor.clone(), MORE_ENTRIES),
            _ => (self.next_cursor.clone(), MORE_ITEMS),
        };
        let on_server = self.filter_scope() == Some(FilterScope::Server);
        let request = KvReadRequest {
            key: self.key.clone(),
            cursor,
            filter: (on_server && !self.filter.is_empty()).then(|| search_pattern(&self.filter)),
            count,
        };
        (ticket, request)
    }

    fn push(&mut self, page: KvValuePage, now: Instant) {
        if self.staged.is_some() && self.kv_type() != Some(&page.kv_type) {
            self.error = Some(tr("The key now has another type. Refresh it.").into());
            return;
        }
        if std::mem::take(&mut self.restart) {
            self.clear();
        }
        let scope = self.filter_scope();
        self.staged
            .get_or_insert_with(|| StagedKey::new(self.key.clone(), page.kv_type.clone()));
        self.meta = Some(ValueMeta {
            kv_type: page.kv_type,
            total_len: page.total_len,
            encoding: page.encoding,
            memory_bytes: page.memory_bytes,
            ttl_ms: page.ttl_ms,
            loaded: now,
        });
        if self.filter_scope() != scope {
            // The page was read as if there were no filter.
            self.filter.clear();
        }
        self.next_cursor = page.next_cursor;
        match page.items {
            KvItems::String(part) => self.text.0.extend(part.0),
            KvItems::Json(document) => self.text = KvBytes(document.into()),
            KvItems::Hash(fields) => {
                for field in fields {
                    let ttl = field.ttl_ms.map(|ttl_ms| (ttl_ms, now));
                    self.put(
                        KvElement::Field(field.field),
                        ItemData::Bytes(field.value),
                        ttl,
                    );
                }
            }
            KvItems::List { start, items } => {
                for (index, item) in (start..).zip(items) {
                    self.put(KvElement::Index(index), ItemData::Bytes(item), None);
                }
            }
            KvItems::Set(members) => {
                for member in members {
                    self.put(KvElement::Member(member), ItemData::Nothing, None);
                }
            }
            KvItems::ZSet(members) => {
                for (member, score) in members {
                    self.put(KvElement::Member(member), ItemData::Score(score), None);
                }
            }
            KvItems::Stream { entries, groups } => {
                self.groups = groups;
                for KvStreamEntry { id, fields } in entries {
                    self.put(KvElement::EntryId(id), ItemData::Fields(fields), None);
                }
            }
            KvItems::Unsupported => {}
        }
        self.build_rows();
    }

    /// Adds an element, or replaces it: a scan can return one twice.
    fn put(&mut self, element: KvElement, data: ItemData, ttl: Option<(u64, Instant)>) {
        let next = self.items.len();
        let at = *self.index.entry(element.clone()).or_insert(next);
        let item = Item { element, data, ttl };
        match self.items.get_mut(at) {
            Some(earlier) => *earlier = item,
            None => self.items.push(item),
        }
    }

    fn clear(&mut self) {
        self.text.0.clear();
        self.items.clear();
        self.index.clear();
        self.groups.clear();
        self.next_cursor = None;
    }
}

/// What the screen shows.
impl KeyValue {
    /// `None` until the first page arrives.
    pub fn meta(&self) -> Option<&ValueMeta> {
        self.meta.as_ref()
    }

    /// The TTL of the key.
    pub fn ttl_at(&self, now: Instant) -> KeyTtl {
        match &self.meta {
            Some(meta) => ttl_left(meta.ttl_ms, meta.loaded, now),
            None => KeyTtl::Persistent,
        }
    }

    /// The consumer groups of a stream.
    pub fn groups(&self) -> &[KvStreamGroup] {
        &self.groups
    }

    /// Whether the whole value is loaded, or everything that matches the filter.
    pub fn fully_loaded(&self) -> bool {
        let Some(meta) = self.meta.as_ref().filter(|_| !self.restart) else {
            return false;
        };
        self.next_cursor.is_none()
            && (meta.kv_type != KvType::String || self.text.0.len() as u64 == meta.total_len)
    }

    /// The string or JSON document with its staged edit. Of a partly loaded string, the loaded part
    /// without the character that the cut falls into. Copies a large value in some cases, so do not
    /// call this for every repaint.
    pub fn whole(&self) -> Option<Cow<'_, KvBytes>> {
        if !matches!(self.kv_type()?, KvType::String | KvType::Json) {
            return None;
        }
        match self.op_for(&KvElement::Whole) {
            Some(KvOp::SetString { new, .. }) => return Some(Cow::Borrowed(new)),
            Some(KvOp::SetJson { new, .. }) => {
                return Some(Cow::Owned(KvBytes(new.as_str().into())));
            }
            _ => {}
        }
        let loaded = &self.text.0;
        Some(match std::str::from_utf8(loaded) {
            Err(e) if e.error_len().is_none() && self.next_cursor.is_some() => {
                Cow::Owned(KvBytes(loaded[..e.valid_up_to()].into()))
            }
            _ => Cow::Borrowed(&self.text),
        })
    }

    /// What the row of `element` shows, or what a deleted one showed. `None` if it is not loaded.
    pub fn current(&self, element: &KvElement) -> Option<RowValue<'_>> {
        self.find(element).ok().map(|(_, current)| current)
    }

    /// The number of rows of a hash, list, set, sorted set or stream.
    pub fn row_count(&self) -> usize {
        self.slots.len()
    }

    pub fn row(&self, ix: usize) -> Option<ValueRow<'_>> {
        Some(match self.slots.get(ix)? {
            Slot::Loaded { item, op } => {
                let item = &self.items[*item];
                let op = op.map(|op| &self.ops()[op]);
                ValueRow {
                    element: Some(&item.element),
                    state: op.and_then(state_of).unwrap_or(RowState::Unchanged),
                    value: op.and_then(new_value).unwrap_or(item.value()),
                    loaded: Some(item.value()),
                    ttl: item.ttl,
                    ttl_known: true,
                }
            }
            Slot::Staged { op, element } => {
                let op = &self.ops()[*op];
                let state = state_of(op).unwrap_or(RowState::Added);
                ValueRow {
                    element: element.as_ref(),
                    state,
                    value: new_value(op).unwrap_or(RowValue::Nothing),
                    loaded: old_value(op),
                    ttl: None,
                    ttl_known: state == RowState::Added,
                }
            }
        })
    }

    /// New rows come first, where they are visible also when the value is partly loaded. New items
    /// at the end of a list come last.
    fn build_rows(&mut self) {
        let is_list = self.kv_type() == Some(&KvType::List);
        let glob =
            (is_list && !self.filter.is_empty()).then(|| Glob::new(&search_pattern(&self.filter)));
        let (mut first, mut last) = (Vec::new(), Vec::new());
        let mut edits = HashMap::new();
        for (op, staged) in self.ops().iter().enumerate() {
            let element = element_of(staged);
            let item = element.as_ref().and_then(|element| self.index.get(element));
            if let Some(item) = item {
                edits.insert(*item, op);
            } else if new_value(staged).is_some() {
                let at_end = matches!(staged, KvOp::ListPush { front: false, .. });
                let rows = if at_end { &mut last } else { &mut first };
                rows.push(Slot::Staged { op, element });
            }
        }
        if matches!(self.kv_type(), Some(KvType::List | KvType::Stream)) {
            // The last `LPUSH` ends up first, and so does the newest entry.
            first.reverse();
        }
        let matches = |value: RowValue| match (&glob, value) {
            (Some(glob), RowValue::Bytes(value)) => glob.matches(&value.0),
            _ => true,
        };
        let mut slots = first;
        for (at, item) in self.items.iter().enumerate() {
            let op = edits.get(&at).copied();
            let new = op.and_then(|op| new_value(&self.ops()[op]));
            if matches(item.value()) || new.is_some_and(matches) {
                slots.push(Slot::Loaded { item: at, op });
            }
        }
        slots.extend(last);
        self.slots = slots;
    }

    fn kv_type(&self) -> Option<&KvType> {
        self.meta.as_ref().map(|meta| &meta.kv_type)
    }

    fn ops(&self) -> &[KvOp] {
        self.staged.as_ref().map_or(&[], StagedKey::ops)
    }

    fn op_for(&self, element: &KvElement) -> Option<&KvOp> {
        self.staged.as_ref()?.op_for(element)
    }
}

/// Editing. Each function stages one edit, or returns what to tell the user.
impl KeyValue {
    /// The staged edits; `None` until the first page arrives.
    pub fn staged(&self) -> Option<&StagedKey> {
        self.staged.as_ref()
    }

    pub fn undo(&mut self) -> bool {
        if self.saving {
            return false;
        }
        let undone = self.staged.as_mut().is_some_and(StagedKey::undo);
        self.build_rows();
        undone
    }

    /// Drops all staged edits, unless they are being saved.
    pub fn discard(&mut self) {
        if self.saving {
            return;
        }
        if let (Some(staged), Some(meta)) = (&mut self.staged, &self.meta) {
            *staged = StagedKey::new(self.key.clone(), meta.kv_type.clone());
        }
        self.build_rows();
    }

    /// Why the staged edits cannot be saved now.
    pub fn save_block(&self, access: AccessMode) -> Option<SaveBlock> {
        if self.saving {
            return Some(SaveBlock::Saving);
        }
        if self.detached {
            return Some(SaveBlock::ConnectionChanged);
        }
        let nothing = StagedKey::new(self.key.clone(), KvType::String);
        let largest = self.ops().iter().map(new_bytes).max().unwrap_or(0);
        save_block(
            access,
            self.staged.as_ref().unwrap_or(&nothing),
            self.fully_loaded(),
            largest,
        )
    }

    /// The change to send. Nothing can be edited until [`Self::end_save`].
    pub fn start_save(&mut self, access: AccessMode) -> Result<KvKeyChange, SaveBlock> {
        if self.ops().is_empty() {
            return Err(SaveBlock::NothingStaged);
        }
        if let Some(block) = self.save_block(access) {
            return Err(block);
        }
        let staged = self.staged.as_ref().ok_or(SaveBlock::NothingStaged)?;
        self.saving = true;
        Ok(staged.change())
    }

    /// Drops the edits if they were `applied`.
    pub fn end_save(&mut self, applied: bool) {
        self.saving = false;
        if applied {
            self.maybe_saved = false;
            self.discard();
        }
    }

    /// What to tell the user about a save that ended with `error`. After one that may have worked,
    /// every later failure says so too.
    pub fn save_failure(&mut self, error: String) -> String {
        let unknown = error.contains(MAYBE_SAVED);
        let earlier = self.maybe_saved && !unknown;
        self.maybe_saved |= unknown;
        if !self.maybe_saved {
            return error;
        }
        // The other ops depend on an old value or a name, so a second save of them is refused. An
        // item that moves to the index of a deleted one can have the same value.
        let adds =
            |op: &KvOp| matches!(op, KvOp::ListPush { .. } | KvOp::StreamAdd { id: None, .. });
        let deletes = |op: &KvOp| matches!(op, KvOp::ListDel { .. });
        let again = match (self.ops().iter().any(adds), self.ops().iter().any(deletes)) {
            (false, false) if !earlier => return error,
            (false, false) => None,
            (true, false) if self.kv_type() == Some(&KvType::Stream) => {
                Some(tr("If it was saved, saving again adds the new entries a second time."))
            }
            (true, false) => {
                Some(tr("If it was saved, saving again adds the new items a second time."))
            }
            (false, true) => Some(tr(
                "If it was saved, saving again can delete other items with the same value.",
            )),
            (true, true) => Some(tr(
                "If it was saved, saving again adds the new items a second time and can delete \
                 other items with the same value.",
            )),
        };
        let earlier = earlier.then(|| tr("An earlier save of these edits may have worked."));
        let mut text = format!("{}.", error.trim_end_matches('.'));
        for sentence in earlier.into_iter().chain(again) {
            text.push(' ');
            text += sentence;
        }
        text
    }

    /// Whether the connection settings changed since [`Self::reload`].
    pub fn detached(&self) -> bool {
        self.detached
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    /// Why nothing can be edited now.
    pub fn edit_block(&self, access: AccessMode) -> Option<&'static str> {
        if access == AccessMode::ReadOnly {
            return Some(SaveBlock::ReadOnly.message());
        }
        if self.saving {
            return Some(SaveBlock::Saving.message());
        }
        if self.detached {
            return Some(tr("The connection settings have changed. Refresh the value."));
        }
        let Some(meta) = self.meta.as_ref().filter(|_| !self.restart) else {
            return Some(tr("The value is not loaded."));
        };
        match meta.kv_type {
            KvType::Other(_) => Some(tr("Values of this type cannot be edited.")),
            KvType::String if meta.total_len > MAX_EDIT_BYTES as u64 => {
                Some(tr("Values above 10 MiB cannot be edited."))
            }
            KvType::String if self.next_cursor.is_some() => {
                Some(tr("Load the whole value to edit it."))
            }
            KvType::String if !self.fully_loaded() => {
                Some(tr("The value changed while it was loading. Refresh it."))
            }
            _ => None,
        }
    }

    /// Changes a string or a JSON document to what `input` stands for.
    pub fn edit_whole(
        &mut self,
        access: AccessMode,
        format: TextFormat,
        input: &str,
    ) -> Result<(), String> {
        self.check_editable(access)?;
        let current = self.whole().ok_or(tr("This value is edited item by item."))?;
        let new = edited_bytes(format, input, Some(&self.text), Some(&current))?;
        if new == *current {
            return Ok(());
        }
        let op = if self.kv_type() == Some(&KvType::Json) {
            let text = |value: &KvBytes| value.as_utf8().map(String::from);
            let new = text(&new).ok_or(tr("A JSON document must be UTF-8 text."))?;
            // As `kv_apply` checks it, which is stricter than the check of the format.
            serde_json::from_str::<serde_json::Value>(&new)
                .map_err(|e| trf!("This is not valid JSON: {err}.", err = e))?;
            KvOp::SetJson {
                old: text(&self.text),
                new,
            }
        } else {
            KvOp::SetString {
                old: Some(self.text.clone()),
                new,
            }
        };
        self.stage(op)
    }

    /// Changes node `ix` of the JSON document, which `tree` shows with its staged edit.
    pub fn edit_node(
        &mut self,
        access: AccessMode,
        tree: &JsonTree,
        ix: usize,
        format: TextFormat,
        input: &str,
    ) -> Result<(), String> {
        let old = KvBytes(tree.source(ix).into());
        let new = edited_bytes(format, input, Some(&old), None)?;
        let new = new.as_utf8().ok_or(tr("A JSON document must be UTF-8 text."))?;
        self.edit_whole(access, TextFormat::Text, &tree.replace(ix, new)?)
    }

    /// Changes the value of a hash field or a list item to what `input` stands for.
    pub fn edit_value(
        &mut self,
        access: AccessMode,
        element: &KvElement,
        format: TextFormat,
        input: &str,
    ) -> Result<(), String> {
        self.check_editable(access)?;
        let (loaded, current) = self.find(element)?;
        let bytes = |value| match value {
            RowValue::Bytes(value) => Some(value),
            RowValue::Nothing | RowValue::Score(_) | RowValue::Fields(_) => None,
        };
        let old = loaded.and_then(bytes).cloned();
        let new = edited_bytes(format, input, old.as_ref(), bytes(current))?;
        if current == RowValue::Bytes(&new) && !self.is_deleted(element) {
            return Ok(());
        }
        let op = match (element, old) {
            (KvElement::Field(field), old) => KvOp::HashSet {
                field: field.clone(),
                old,
                new,
            },
            (KvElement::Index(index), Some(old)) => KvOp::ListSet {
                index: *index,
                old,
                new,
            },
            _ => return Err(tr("This cannot be changed, only deleted.").into()),
        };
        self.stage(op)
    }

    /// Changes the score of a member of a sorted set.
    pub fn edit_score(
        &mut self,
        access: AccessMode,
        element: &KvElement,
        score: &str,
    ) -> Result<(), String> {
        self.check_editable(access)?;
        check_score(score)?;
        let (loaded, current) = self.find(element)?;
        let (KvElement::Member(member), RowValue::Score(now)) = (element, current) else {
            return Err(tr("This has no score.").into());
        };
        if now == score && !self.is_deleted(element) {
            return Ok(());
        }
        let old_score = match loaded {
            Some(RowValue::Score(old)) => Some(old.to_string()),
            _ => None,
        };
        self.stage(KvOp::ZSetAdd {
            member: member.clone(),
            old_score,
            score: score.into(),
        })
    }

    /// Deletes a row. A row that is not saved yet goes at once.
    pub fn delete(&mut self, access: AccessMode, element: &KvElement) -> Result<(), String> {
        self.check_editable(access)?;
        let (loaded, current) = self.find(element)?;
        if self.is_deleted(element) {
            return Ok(());
        }
        let op = match (element, loaded.unwrap_or(current)) {
            (KvElement::Field(field), RowValue::Bytes(old)) => KvOp::HashDel {
                field: field.clone(),
                old: old.clone(),
            },
            (KvElement::Index(index), RowValue::Bytes(old)) => KvOp::ListDel {
                index: *index,
                old: old.clone(),
            },
            (KvElement::Member(member), RowValue::Score(old)) => KvOp::ZSetDel {
                member: member.clone(),
                old_score: old.into(),
            },
            (KvElement::Member(member), _) => KvOp::SetDel {
                member: member.clone(),
            },
            (KvElement::EntryId(id), _) => KvOp::StreamDel { id: id.clone() },
            _ => return Err(tr("This cannot be deleted.").into()),
        };
        self.stage(op)
    }

    /// Stages the element in the form. Without `pressed_add`, as for Save, only what is complete:
    /// an empty text may be one that is not typed yet.
    pub fn add_new(
        &mut self,
        access: AccessMode,
        new: NewElement,
        pressed_add: bool,
    ) -> Result<(), String> {
        let value = parse_text(new.format, new.text)?;
        let name = KvBytes(new.name.into());
        // The last field of a stream entry may stay empty: the others are the entry.
        let no_field = new.name.is_empty() && value.0.is_empty();
        let is_stream = self.kv_type() == Some(&KvType::Stream);
        if value.0.is_empty() && !pressed_add && !(is_stream && no_field) {
            return Err(tr("The value is empty. Press Add if it is meant to be.").into());
        }
        match self.kv_type() {
            Some(KvType::Hash) if new.name.is_empty() => Err(tr("A field needs a name.").into()),
            Some(KvType::Hash) => self.add_field(access, name, value),
            Some(KvType::List) => self.push_item(access, value, new.front),
            Some(KvType::Set) => self.add_member(access, value),
            Some(KvType::ZSet) => self.add_scored(access, value, new.score.trim()),
            Some(KvType::Stream) => {
                let mut fields = new.fields;
                if !no_field {
                    if new.name.is_empty() {
                        return Err(tr("A field needs a name.").into());
                    }
                    fields.push((name, value));
                }
                self.add_entry(access, new.id.trim(), fields)
            }
            Some(KvType::String | KvType::Json | KvType::Other(_)) | None => {
                Err(tr("Nothing can be added to this value.").into())
            }
        }
    }

    pub fn add_field(
        &mut self,
        access: AccessMode,
        field: KvBytes,
        value: KvBytes,
    ) -> Result<(), String> {
        self.check_type(access, KvType::Hash)?;
        self.check_new(&KvElement::Field(field.clone()))?;
        self.stage(KvOp::HashSet {
            field,
            old: None,
            new: value,
        })
    }

    /// Adds a member to a set.
    pub fn add_member(&mut self, access: AccessMode, member: KvBytes) -> Result<(), String> {
        self.check_type(access, KvType::Set)?;
        self.check_new(&KvElement::Member(member.clone()))?;
        self.stage(KvOp::SetAdd { member })
    }

    /// Adds a member to a sorted set.
    pub fn add_scored(
        &mut self,
        access: AccessMode,
        member: KvBytes,
        score: &str,
    ) -> Result<(), String> {
        self.check_type(access, KvType::ZSet)?;
        check_score(score)?;
        self.check_new(&KvElement::Member(member.clone()))?;
        self.stage(KvOp::ZSetAdd {
            member,
            old_score: None,
            score: score.into(),
        })
    }

    /// Adds an item at the front or the end of a list.
    pub fn push_item(
        &mut self,
        access: AccessMode,
        value: KvBytes,
        front: bool,
    ) -> Result<(), String> {
        self.check_type(access, KvType::List)?;
        self.stage(KvOp::ListPush { value, front })
    }

    /// Adds an entry to a stream. The server chooses the ID if `id` is empty or `*`.
    pub fn add_entry(
        &mut self,
        access: AccessMode,
        id: &str,
        fields: Vec<(KvBytes, KvBytes)>,
    ) -> Result<(), String> {
        self.check_type(access, KvType::Stream)?;
        if fields.is_empty() {
            return Err(tr("An entry needs at least one field.").into());
        }
        let id = Some(id).filter(|id| !matches!(*id, "" | "*"));
        if let Some(id) = id {
            self.check_new_id(id)?;
        }
        self.stage(KvOp::StreamAdd {
            id: id.map(String::from),
            fields,
        })
    }

    fn stage(&mut self, op: KvOp) -> Result<(), String> {
        // Going back to the first `old` would drop the edit and show what a later page brought.
        if let Some(new) = new_value(&op)
            && let Some(element) = element_of(&op)
            && self.op_for(&element).and_then(old_value) == Some(new)
            && let Some(at) = self.index.get(&element)
            && self.items[*at].value() != new
        {
            return Err(
                tr("Another client has changed this value. Undo or discard your edits to \
                        see it.")
                    .into(),
            );
        }
        let staged = self.staged.as_mut().ok_or(tr("The value is not loaded."))?;
        staged.stage(op);
        self.build_rows();
        Ok(())
    }

    fn check_editable(&self, access: AccessMode) -> Result<(), String> {
        self.edit_block(access)
            .map_or(Ok(()), |why| Err(why.into()))
    }

    fn check_type(&self, access: AccessMode, kv_type: KvType) -> Result<(), String> {
        self.check_editable(access)?;
        if self.kv_type() != Some(&kv_type) {
            return Err(tr("The key has another type.").into());
        }
        Ok(())
    }

    /// Refuses a name that is there already. The name of a deleted row can be added again.
    fn check_new(&self, element: &KvElement) -> Result<(), String> {
        let exists = match self.op_for(element) {
            Some(op) => state_of(op) != Some(RowState::Deleted),
            None => self.index.contains_key(element),
        };
        if exists {
            return Err(tr("This name is already there.").into());
        }
        Ok(())
    }

    /// Refuses an ID that the server would refuse because of an entry that is shown.
    fn check_new_id(&self, id: &str) -> Result<(), String> {
        let new = new_entry_id(id)?;
        // The last one that is added has the largest ID, and before that the newest entry, which
        // comes first.
        let added = self.ops().iter().rev().find_map(|op| match op {
            KvOp::StreamAdd { id, .. } => Some(id.as_deref()),
            _ => None,
        });
        let newest = self.items.first().and_then(|item| match &item.element {
            KvElement::EntryId(id) => Some(id.as_str()),
            _ => None,
        });
        let Some(last) = added.unwrap_or(newest) else {
            return match added {
                Some(_) => Err(tr("Add this entry before those with an automatic ID.").into()),
                None => Ok(()),
            };
        };
        if entry_id(last).is_some_and(|last| new <= last) {
            return Err(trf!("The ID must be larger than {last}.", last = last));
        }
        Ok(())
    }

    /// What is loaded for an element, and what its row shows.
    fn find(&self, element: &KvElement) -> Result<(Option<RowValue<'_>>, RowValue<'_>), String> {
        let op = self.op_for(element);
        let new = op.and_then(new_value);
        let item = self.index.get(element).map(|at| self.items[*at].value());
        // An edited row that the filter hides is shown, a deleted one is not.
        let loaded = item.or(op.filter(|_| new.is_some()).and_then(old_value));
        let current = new.or(loaded).ok_or(tr("This is not loaded."))?;
        Ok((loaded, current))
    }

    fn is_deleted(&self, element: &KvElement) -> bool {
        self.op_for(element).and_then(state_of) == Some(RowState::Deleted)
    }
}

/// The row that an arrow key goes to from row `now` of `count`. `opens` tells whether a row can be
/// opened.
pub fn next_row(
    now: Option<usize>,
    down: bool,
    count: usize,
    opens: impl Fn(&usize) -> bool,
) -> Option<usize> {
    match down {
        true => (now.map_or(0, |ix| ix + 1)..count).find(opens),
        false => (0..now?).rfind(opens),
    }
}

/// `None` for an op that is not about one row.
fn state_of(op: &KvOp) -> Option<RowState> {
    match op {
        KvOp::HashSet { old: None, .. }
        | KvOp::ZSetAdd {
            old_score: None, ..
        }
        | KvOp::SetAdd { .. }
        | KvOp::ListPush { .. }
        | KvOp::StreamAdd { .. } => Some(RowState::Added),
        KvOp::HashSet { .. } | KvOp::ZSetAdd { .. } | KvOp::ListSet { .. } => {
            Some(RowState::Changed)
        }
        KvOp::HashDel { .. }
        | KvOp::ListDel { .. }
        | KvOp::SetDel { .. }
        | KvOp::ZSetDel { .. }
        | KvOp::StreamDel { .. } => Some(RowState::Deleted),
        KvOp::SetString { .. }
        | KvOp::SetJson { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => None,
    }
}

/// What a row shows after `op`, or `None` if `op` gives it no new value.
fn new_value(op: &KvOp) -> Option<RowValue<'_>> {
    match op {
        KvOp::HashSet { new, .. } | KvOp::ListSet { new, .. } => Some(RowValue::Bytes(new)),
        KvOp::ListPush { value, .. } => Some(RowValue::Bytes(value)),
        KvOp::ZSetAdd { score, .. } => Some(RowValue::Score(score)),
        KvOp::StreamAdd { fields, .. } => Some(RowValue::Fields(fields)),
        KvOp::SetAdd { .. } => Some(RowValue::Nothing),
        KvOp::SetString { .. }
        | KvOp::HashDel { .. }
        | KvOp::ListDel { .. }
        | KvOp::SetDel { .. }
        | KvOp::ZSetDel { .. }
        | KvOp::StreamDel { .. }
        | KvOp::SetJson { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => None,
    }
}

/// The value or score that `op` relies on.
fn old_value(op: &KvOp) -> Option<RowValue<'_>> {
    match op {
        KvOp::HashSet { old, .. } => old.as_ref().map(RowValue::Bytes),
        KvOp::HashDel { old, .. } | KvOp::ListSet { old, .. } | KvOp::ListDel { old, .. } => {
            Some(RowValue::Bytes(old))
        }
        KvOp::ZSetAdd { old_score, .. } => old_score.as_deref().map(RowValue::Score),
        KvOp::ZSetDel { old_score, .. } => Some(RowValue::Score(old_score)),
        KvOp::ListPush { .. }
        | KvOp::SetAdd { .. }
        | KvOp::SetDel { .. }
        | KvOp::StreamAdd { .. }
        | KvOp::StreamDel { .. }
        | KvOp::SetString { .. }
        | KvOp::SetJson { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => None,
    }
}

/// The size of the value that `op` writes.
fn new_bytes(op: &KvOp) -> usize {
    match op {
        KvOp::SetString { new, .. } | KvOp::HashSet { new, .. } | KvOp::ListSet { new, .. } => {
            new.0.len()
        }
        KvOp::ListPush { value, .. } => value.0.len(),
        KvOp::SetAdd { member } | KvOp::ZSetAdd { member, .. } => member.0.len(),
        KvOp::StreamAdd { fields, .. } => fields.iter().map(|(f, v)| f.0.len() + v.0.len()).sum(),
        KvOp::SetJson { new, .. } => new.len(),
        KvOp::HashDel { .. }
        | KvOp::ListDel { .. }
        | KvOp::SetDel { .. }
        | KvOp::ZSetDel { .. }
        | KvOp::StreamDel { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => 0,
    }
}

/// The same rule as `is_score` of the Redis driver, which refuses the whole save.
pub(super) fn check_score(text: &str) -> Result<(), String> {
    let digits = text.split(['e', 'E']).next().unwrap_or_default();
    let fits = text.parse::<f64>().is_ok_and(|number| {
        if number.is_infinite() {
            text.to_ascii_lowercase().contains("inf")
        } else if number == 0.0 {
            !digits.contains(|c| ('1'..='9').contains(&c))
        } else {
            !number.is_nan()
        }
    });
    fits.then_some(())
        .ok_or(tr("A score must be a number, inf or -inf.").into())
}

/// Reads an ID like the driver: `ms-seq`, or `ms` for `ms-0`.
fn entry_id(id: &str) -> Option<(u64, u64)> {
    let (ms, seq) = id.split_once('-').unwrap_or((id, "0"));
    let number = |s: &str| {
        let digits = s.starts_with(|c: char| c.is_ascii_digit());
        digits.then(|| s.parse().ok()).flatten()
    };
    number(ms).zip(number(seq))
}

/// The ID of a new entry.
pub(super) fn new_entry_id(id: &str) -> Result<(u64, u64), &'static str> {
    entry_id(id)
        .filter(|new| *new > (0, 0))
        .ok_or(tr("An ID has the form 1700000000000-0 and is larger than 0-0."))
}

/// What the user sees before a save.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub lines: Vec<String>,
    /// What the save does besides these commands.
    pub note: String,
}

/// The start of `value`, not cut inside a character.
fn start(value: &KvBytes, max_bytes: usize) -> KvBytes {
    let starts_one = |at: &usize| value.0[*at] & 0xc0 != 0x80;
    let end = (max_bytes - 3..=max_bytes).rev().find(starts_one);
    KvBytes(value.0[..end.unwrap_or(max_bytes)].into())
}

/// One line that shows `value` in a table.
pub fn cell_text(value: &KvBytes) -> String {
    const MAX_BYTES: usize = 400;
    if value.0.len() <= MAX_BYTES {
        value.display()
    } else {
        start(value, MAX_BYTES).display() + "…"
    }
}

/// The start of a preview line, with the size of the command if the line is cut. Long values are
/// cut before they are rendered, which is slow for megabytes. So a value may stand without quotes
/// if only the part that is not shown needs them.
fn preview_line(command: &[KvBytes]) -> String {
    // No character has more than 4 bytes.
    const MAX_BYTES: usize = 4 * MAX_LINE_CHARS;
    let mut line = String::new();
    for arg in command {
        if !line.is_empty() {
            line.push(' ');
        }
        if arg.0.len() <= MAX_BYTES {
            line += &arg.to_token();
        } else {
            line += &start(arg, MAX_BYTES).to_token();
        }
        if let Some((at, _)) = line.char_indices().nth(MAX_LINE_CHARS) {
            line.truncate(at);
            let size: usize = command.iter().map(|arg| arg.0.len()).sum();
            line += &trf!("… ({count} bytes in all)", count = thousands(size as u64));
            break;
        }
    }
    line
}

/// The lines of [`KvKeyChange::preview_lines`], each cut to a length that the dialog can show.
pub fn preview(change: &KvKeyChange) -> Preview {
    let commands = change.commands(&KvBytes(LIST_DELETE_MARKER.into()));
    let mut note = tr(
        "Before it saves, Manta checks that the key and every edited or deleted item are still as \
         loaded. If not, it saves nothing.",
    )
    .to_string();
    if change
        .ops
        .iter()
        .any(|op| matches!(op, KvOp::ListDel { .. }))
    {
        note.push(' ');
        note += &trf!(
            "Deleted list items are first replaced by a random marker, shown here as {marker}, and then removed.",
            marker = LIST_DELETE_MARKER,
        );
    }
    Preview {
        lines: commands
            .iter()
            .map(|command| preview_line(command))
            .collect(),
        note,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use manta_core::keyvalue::KvHashField;

    use super::super::staged::{open_format, show_text};
    use super::*;

    const WRITE: AccessMode = AccessMode::ApprovalRequired;
    const MIB: usize = 1024 * 1024;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.as_bytes().to_vec())
    }

    fn field(name: &str) -> KvElement {
        KvElement::Field(bytes(name))
    }

    fn member(name: &str) -> KvElement {
        KvElement::Member(bytes(name))
    }

    fn entry(id: &str) -> KvElement {
        KvElement::EntryId(id.into())
    }

    fn page(kv_type: KvType, items: KvItems, next: Option<&str>) -> KvValuePage {
        KvValuePage {
            kv_type,
            ttl_ms: None,
            total_len: 1_000,
            encoding: None,
            memory_bytes: None,
            items,
            next_cursor: next.map(String::from),
        }
    }

    fn text(part: &[u8], total_len: usize, next: Option<&str>) -> KvValuePage {
        let part = KvItems::String(KvBytes(part.to_vec()));
        KvValuePage {
            total_len: total_len as u64,
            ..page(KvType::String, part, next)
        }
    }

    fn json(document: &str) -> KvValuePage {
        page(KvType::Json, KvItems::Json(document.into()), None)
    }

    fn hash(fields: &[(&str, &str)], next: Option<&str>) -> KvValuePage {
        let fields = fields.iter().map(|(field, value)| KvHashField {
            field: bytes(field),
            value: bytes(value),
            ttl_ms: None,
        });
        page(KvType::Hash, KvItems::Hash(fields.collect()), next)
    }

    fn list(start: u64, items: &[&str], next: Option<&str>) -> KvValuePage {
        let items = items.iter().map(|item| bytes(item)).collect();
        page(KvType::List, KvItems::List { start, items }, next)
    }

    fn set(members: &[&str], next: Option<&str>) -> KvValuePage {
        let members = members.iter().map(|m| bytes(m)).collect();
        page(KvType::Set, KvItems::Set(members), next)
    }

    fn zset(members: &[(&str, &str)], next: Option<&str>) -> KvValuePage {
        let members = members.iter().map(|(m, s)| (bytes(m), s.to_string()));
        page(KvType::ZSet, KvItems::ZSet(members.collect()), next)
    }

    fn stream(ids: &[&str], next: Option<&str>) -> KvValuePage {
        let entries = ids.iter().map(|id| KvStreamEntry {
            id: id.to_string(),
            fields: vec![(bytes("f"), bytes(id))],
        });
        let groups = vec![KvStreamGroup {
            name: bytes("g"),
            consumers: 1,
            pending: ids.len() as u64,
            last_id: "0-0".into(),
        }];
        let entries = entries.collect();
        page(KvType::Stream, KvItems::Stream { entries, groups }, next)
    }

    fn other() -> KvValuePage {
        page(
            KvType::Other("MBbloom--".into()),
            KvItems::Unsupported,
            None,
        )
    }

    fn loaded(page: KvValuePage) -> KeyValue {
        let mut value = KeyValue::new(bytes("k"));
        let (ticket, _) = value.reload();
        assert!(value.finish(ticket, Ok(page), Instant::now()));
        assert_eq!(value.error, None);
        value
    }

    fn more(value: &mut KeyValue, page: KvValuePage) {
        let (ticket, _) = value.load_more().expect("a next page");
        assert!(value.finish(ticket, Ok(page), Instant::now()));
    }

    fn ops(value: &KeyValue) -> Vec<KvOp> {
        value.staged().unwrap().change().ops
    }

    /// One line per row: a mark for its state, its name, and its value.
    fn shown(value: &KeyValue) -> Vec<String> {
        let cell = |value: RowValue| match value {
            RowValue::Nothing => String::new(),
            RowValue::Bytes(v) => format!("={}", v.display()),
            RowValue::Score(score) => format!("={score}"),
            RowValue::Fields(fields) => {
                let field =
                    |(f, v): &(KvBytes, KvBytes)| format!("={}:{}", f.display(), v.display());
                fields.iter().map(field).collect()
            }
        };
        let rows = (0..value.row_count()).map(|ix| value.row(ix).unwrap());
        rows.map(|row| {
            let mark = match row.state {
                RowState::Unchanged => "",
                RowState::Changed => "~",
                RowState::Deleted => "-",
                RowState::Added => "+",
            };
            let name = match row.element {
                Some(KvElement::Field(name) | KvElement::Member(name)) => name.display(),
                Some(KvElement::Index(index)) => index.to_string(),
                Some(KvElement::EntryId(id)) => id.clone(),
                Some(KvElement::Whole) => panic!("a row for the whole value"),
                None => "?".into(),
            };
            format!("{mark}{name}{}", cell(row.value))
        })
        .collect()
    }

    fn edit(value: &mut KeyValue, element: &KvElement, new: &str) {
        value
            .edit_value(WRITE, element, TextFormat::Text, new)
            .unwrap();
    }

    #[test]
    fn requests_name_the_page_and_its_size() {
        let mut value = KeyValue::new(bytes("k"));
        let (_, first) = value.reload();
        assert_eq!(
            first,
            KvReadRequest {
                key: bytes("k"),
                cursor: None,
                filter: None,
                count: 0
            }
        );
        for (page, count) in [
            (hash(&[("a", "1")], Some("7")), 1_000),
            (list(0, &["a"], Some("7")), 1_000),
            (set(&["a"], Some("7")), 1_000),
            (zset(&[("a", "1")], Some("7")), 1_000),
            (stream(&["9-0"], Some("7")), 500),
            // The rest of what can be edited, in one step.
            (text(&[b'x'; 100], 200, Some("7")), 10 * MIB - 100),
        ] {
            let mut value = loaded(page);
            let (_, next) = value.load_more().unwrap();
            assert_eq!((next.cursor.as_deref(), next.count), (Some("7"), count));
            assert!(value.load_more().is_none(), "one read at a time");
        }
        let mut complete = loaded(hash(&[("a", "1")], None));
        assert!(complete.fully_loaded() && !complete.can_load_more());
        assert!(complete.load_more().is_none());
    }

    #[test]
    fn a_page_with_an_old_ticket_is_dropped() {
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        let (old, _) = value.load_more().unwrap();
        let (new, _) = value.set_filter("b").unwrap();
        assert!(!value.finish(old, Ok(hash(&[("late", "1")], None)), Instant::now()));
        assert!(!value.finish(old, Err("late".into()), Instant::now()));
        assert_eq!((value.row_count(), &value.error), (0, &None));
        assert!(value.loading());
        assert!(value.finish(new, Ok(hash(&[("b", "2")], None)), Instant::now()));
        assert!(!value.finish(new, Ok(hash(&[("again", "1")], None)), Instant::now()));
        assert_eq!(shown(&value), ["b=2"]);

        // The answer for another key is never taken for this one.
        let (first, _) = KeyValue::new(bytes("k1")).reload();
        let mut second = KeyValue::new(bytes("k2"));
        second.reload();
        assert!(!second.finish(first, Ok(hash(&[("a", "1")], None)), Instant::now()));
        assert!(second.meta().is_none());
    }

    #[test]
    fn a_failed_page_keeps_what_is_loaded_and_can_be_tried_again() {
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        let (ticket, request) = value.load_more().unwrap();
        value.finish(ticket, Err("gone".into()), Instant::now());
        assert_eq!(value.error.as_deref(), Some("gone"));
        assert!(!value.loading() && value.can_load_more());
        assert_eq!(shown(&value), ["a=1"]);
        edit(&mut value, &field("a"), "2");
        assert_eq!(value.load_more().unwrap().1, request);
        assert_eq!(value.error, None);

        // A first page that failed is asked for again too.
        let mut value = KeyValue::new(bytes("k"));
        let (ticket, first) = value.reload();
        value.finish(ticket, Err("gone".into()), Instant::now());
        assert_eq!(value.load_more().unwrap().1, first);
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        let (ticket, filtered) = value.set_filter("x").unwrap();
        value.finish(ticket, Err("gone".into()), Instant::now());
        assert_eq!(value.load_more().unwrap().1, filtered);
    }

    #[test]
    fn a_reload_drops_the_edits_and_keeps_the_rows_until_its_first_page() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "1")], Some("7")));
        edit(&mut value, &field("a"), "2");
        value.add_field(WRITE, bytes("c"), bytes("3")).unwrap();
        let (ticket, request) = value.reload();
        assert_eq!(request.cursor, None);
        assert!(value.staged().is_none() && !value.undo());
        assert_eq!(shown(&value), ["a=1", "b=1"]);
        assert!(!value.fully_loaded());
        assert!(
            value.edit_block(WRITE).is_some(),
            "these rows are about to go"
        );
        value.finish(ticket, Ok(hash(&[("a", "5")], None)), Instant::now());
        assert_eq!(shown(&value), ["a=5"]);
        assert_eq!(value.edit_block(WRITE), None);

        // The key may have another type now.
        let (ticket, _) = value.reload();
        value.finish(ticket, Ok(list(0, &["x"], None)), Instant::now());
        assert_eq!(
            (shown(&value), &value.error),
            (vec!["0=x".to_string()], &None)
        );
        value.push_item(WRITE, bytes("y"), false).unwrap();
        assert_eq!(
            value.staged().unwrap().change().expected,
            Some(KvType::List)
        );
    }

    #[test]
    fn a_later_page_of_another_type_is_an_error() {
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        edit(&mut value, &field("a"), "2");
        let (ticket, _) = value.load_more().unwrap();
        value.finish(ticket, Ok(list(7, &["x"], None)), Instant::now());
        assert!(value.error.as_ref().unwrap().contains("type"));
        assert_eq!(shown(&value), ["~a=2"]);
        assert_eq!(value.meta().unwrap().kv_type, KvType::Hash);
        let (ticket, _) = value.set_filter("x").unwrap();
        value.finish(ticket, Ok(list(0, &["x"], None)), Instant::now());
        assert!(value.error.is_some());
        assert_eq!(shown(&value), ["~a=2"], "only the edit is left");
    }

    #[test]
    fn metadata_and_ttls_count_from_their_page() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let with_ttl = |name: &str, ttl_ms| {
            let field = KvHashField {
                field: bytes(name),
                value: bytes("1"),
                ttl_ms,
            };
            page(KvType::Hash, KvItems::Hash(vec![field]), Some("7"))
        };
        let mut value = KeyValue::new(bytes("k"));
        assert_eq!(value.ttl_at(start), KeyTtl::Persistent);
        let (ticket, _) = value.reload();
        let first = KvValuePage {
            ttl_ms: Some(5_000),
            encoding: Some("hashtable".into()),
            memory_bytes: Some(64),
            ..with_ttl("a", Some(3_000))
        };
        value.finish(ticket, Ok(first), start);
        let meta = value.meta().unwrap();
        assert_eq!((&meta.kv_type, meta.total_len), (&KvType::Hash, 1_000));
        assert_eq!(
            (meta.encoding.as_deref(), meta.memory_bytes),
            (Some("hashtable"), Some(64))
        );
        assert_eq!(value.ttl_at(after(1_000)), KeyTtl::Remaining(4_000));
        assert_eq!(value.ttl_at(after(5_000)), KeyTtl::Expired);

        let (ticket, _) = value.load_more().unwrap();
        let second = KvValuePage {
            ttl_ms: Some(9_000),
            ..with_ttl("b", Some(3_000))
        };
        value.finish(ticket, Ok(second), after(2_000));
        assert_eq!(value.ttl_at(after(3_000)), KeyTtl::Remaining(8_000));
        let ttl = |ix: usize, now| value.row(ix).unwrap().ttl_at(now);
        assert_eq!(ttl(0, after(2_500)), Some(KeyTtl::Remaining(500)));
        assert_eq!(ttl(0, after(3_000)), Some(KeyTtl::Expired));
        assert_eq!(ttl(1, after(3_000)), Some(KeyTtl::Remaining(2_000)));
        value.add_field(WRITE, bytes("c"), bytes("1")).unwrap();
        assert_eq!(
            value.row(0).unwrap().ttl_at(after(9_000)),
            Some(KeyTtl::Persistent)
        );
    }

    #[test]
    fn the_ttl_of_an_edited_field_that_the_filter_hides_is_unknown() {
        let mut value = loaded(hash(&[("a", "1")], None));
        edit(&mut value, &field("a"), "x");
        value.add_field(WRITE, bytes("new"), bytes("3")).unwrap();
        let (ticket, _) = value.set_filter("c").unwrap();
        value.finish(ticket, Ok(hash(&[], None)), Instant::now());
        assert_eq!(shown(&value), ["~a=x", "+new=3"]);
        let ttl = |ix: usize| value.row(ix).unwrap().ttl_at(Instant::now());
        assert_eq!((ttl(0), ttl(1)), (None, Some(KeyTtl::Persistent)));
    }

    #[test]
    fn nothing_changes_while_a_save_runs() {
        let mut value = loaded(hash(&[("a", "1")], None));
        assert_eq!(value.start_save(WRITE), Err(SaveBlock::NothingStaged));
        edit(&mut value, &field("a"), "x");
        assert_eq!(
            value.start_save(AccessMode::ReadOnly),
            Err(SaveBlock::ReadOnly)
        );
        let change = value.start_save(WRITE).unwrap();
        assert_eq!(change.ops, ops(&value));

        assert_eq!(value.start_save(WRITE), Err(SaveBlock::Saving));
        assert!(value.add_field(WRITE, bytes("b"), bytes("2")).is_err());
        assert!(!value.undo());
        value.discard();
        assert_eq!(shown(&value), ["~a=x"]);

        value.end_save(false);
        assert_eq!(shown(&value), ["~a=x"]);
        assert_eq!(value.start_save(WRITE), Ok(change));
        value.end_save(true);
        assert_eq!(shown(&value), ["a=1"]);
        assert_eq!(value.save_block(WRITE), Some(SaveBlock::NothingStaged));
    }

    #[test]
    fn a_save_without_edits_has_no_error_to_show() {
        let mut value = loaded(hash(&[("a", "1")], None));
        assert_eq!(
            value.start_save(AccessMode::ReadOnly),
            Err(SaveBlock::NothingStaged)
        );
        value.connection_changed();
        assert_eq!(value.start_save(WRITE), Err(SaveBlock::NothingStaged));
    }

    #[test]
    fn a_save_that_may_have_worked_warns_about_what_it_would_add_twice() {
        let lost = format!("The result is unknown: the change {MAYBE_SAVED}");
        let fields = || vec![(bytes("f"), bytes("v"))];

        let mut items = loaded(list(0, &["a"], None));
        edit(&mut items, &KvElement::Index(0), "b");
        assert_eq!(items.save_failure(lost.clone()), lost);
        items.push_item(WRITE, bytes("c"), false).unwrap();
        let text = items.save_failure(lost.clone());
        assert!(
            text.starts_with(&lost) && text.contains("a second time"),
            "{text}"
        );

        // The server refuses the same ID a second time.
        let mut entries = loaded(stream(&["1-0"], None));
        entries.add_entry(WRITE, "2-0", fields()).unwrap();
        assert_eq!(entries.save_failure(lost.clone()), lost);
        entries.add_entry(WRITE, "", fields()).unwrap();
        assert!(entries.save_failure(lost).contains("a second time"));
    }

    #[test]
    fn a_second_save_can_delete_an_equal_item() {
        let lost = format!("The result is unknown: the change {MAYBE_SAVED}");
        let mut items = loaded(list(0, &["a", "a", "b"], None));
        items.delete(WRITE, &KvElement::Index(0)).unwrap();
        let text = items.save_failure(lost.clone());
        assert!(text.contains("can delete other items"), "{text}");
        assert!(!text.contains("a second time"), "{text}");
        items.push_item(WRITE, bytes("c"), false).unwrap();
        let text = items.save_failure(lost);
        assert!(text.contains("can delete other items"), "{text}");
        assert!(text.contains("a second time"), "{text}");
    }

    #[test]
    fn the_warning_stays_until_the_edits_are_saved_or_dropped() {
        let lost = || format!("The result is unknown: the change {MAYBE_SAVED}");
        let failed = |items: &mut KeyValue| items.save_failure("Refused.".into());
        let edited = || {
            let mut items = loaded(list(0, &["a"], None));
            items.push_item(WRITE, bytes("c"), false).unwrap();
            assert_eq!(failed(&mut items), "Refused.");
            items.save_failure(lost());
            items
        };
        let mut items = edited();
        for _ in 0..2 {
            let text = failed(&mut items);
            assert!(text.starts_with("Refused. An earlier save"), "{text}");
            assert!(text.contains("a second time"), "{text}");
        }
        // The rows are still from before the save.
        items.undo();
        items.delete(WRITE, &KvElement::Index(0)).unwrap();
        assert!(failed(&mut items).contains("An earlier save"));

        let mut dropped = edited();
        let (ticket, _) = dropped.reload();
        assert!(dropped.finish(ticket, Ok(list(0, &["a"], None)), Instant::now()));
        assert_eq!(failed(&mut dropped), "Refused.");
        let mut saved = edited();
        saved.end_save(true);
        assert_eq!(failed(&mut saved), "Refused.");
    }

    /// Name, score, ID and text.
    fn form<'a>([name, score, id, text]: [&'a str; 4]) -> NewElement<'a> {
        NewElement {
            name,
            score,
            id,
            fields: Vec::new(),
            front: false,
            format: TextFormat::Text,
            text,
        }
    }

    #[test]
    fn save_adds_only_a_complete_form() {
        // Whether Save adds it, and whether Add does.
        for (page, typed, save, add) in [
            (hash(&[], None), ["n", "", "", "v"], true, true),
            (hash(&[], None), ["n", "", "", ""], false, true),
            (hash(&[], None), ["", "", "", "v"], false, false),
            (list(0, &[], None), ["", "", "", "v"], true, true),
            (list(0, &[], None), ["", "", "", ""], false, true),
            (set(&[], None), ["", "", "", "v"], true, true),
            (set(&[], None), ["", "", "", ""], false, true),
            (zset(&[], None), ["", "1", "", "v"], true, true),
            (zset(&[], None), ["", "1", "", ""], false, true),
            (zset(&[], None), ["", "", "", "v"], false, false),
            (stream(&[], None), ["n", "", "", "v"], true, true),
            (stream(&[], None), ["n", "", "", ""], false, true),
            (stream(&[], None), ["", "", "", "v"], false, false),
            (stream(&[], None), ["", "", "5-0", ""], false, false),
        ] {
            for (pressed_add, added) in [(false, save), (true, add)] {
                let mut value = loaded(page.clone());
                let result = value.add_new(WRITE, form(typed), pressed_add);
                let case = format!("{:?} {typed:?} {pressed_add}", page.kv_type);
                assert_eq!(result.is_ok(), added, "{case}: {result:?}");
                assert_eq!(ops(&value).len(), usize::from(added), "{case}");
            }
        }
    }

    #[test]
    fn save_adds_an_entry_whose_last_field_is_not_begun() {
        let mut value = loaded(stream(&[], None));
        let entry = |last| NewElement {
            fields: vec![(bytes("f"), bytes("v"))],
            ..form([last, "", "", ""])
        };
        assert!(value.add_new(WRITE, entry("n"), false).is_err());
        value.add_new(WRITE, entry(""), false).unwrap();
        assert_eq!(ops(&value).len(), 1);
        // Digits are missing in this text, although it has characters.
        let mut value = loaded(list(0, &[], None));
        let blank = NewElement {
            format: TextFormat::Hex,
            ..form(["", "", "", "\n"])
        };
        assert!(value.add_new(WRITE, blank, false).is_err());
    }

    #[test]
    fn the_arrow_keys_pass_over_rows_that_cannot_be_opened() {
        let mut value = loaded(list(0, &["a", "b"], None));
        value.push_item(WRITE, bytes("first"), true).unwrap();
        value.push_item(WRITE, bytes("last"), false).unwrap();
        let count = value.row_count();
        assert_eq!(count, 4);
        let opens = |ix: &usize| value.row(*ix).is_some_and(|row| row.element.is_some());
        for (now, down, next) in [
            (None, true, Some(1)),
            (None, false, None),
            (Some(1), true, Some(2)),
            (Some(2), true, None),
            (Some(2), false, Some(1)),
            (Some(1), false, None),
        ] {
            assert_eq!(next_row(now, down, count, opens), next, "{now:?} {down}");
        }
    }

    #[test]
    fn edits_are_not_saved_to_another_server() {
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        edit(&mut value, &field("a"), "x");
        let (late, _) = value.load_more().unwrap();
        value.connection_changed();
        assert!(!value.finish(late, Ok(hash(&[("b", "2")], None)), Instant::now()));
        assert_eq!(shown(&value), ["~a=x"], "the edits stay");
        assert_eq!(value.start_save(WRITE), Err(SaveBlock::ConnectionChanged));
        assert!(value.edit_block(WRITE).is_some());
        assert!(value.load_more().is_none() && value.set_filter("c").is_none());
        assert_eq!(value.filter(), "");

        let (ticket, _) = value.reload();
        value.finish(ticket, Ok(hash(&[("a", "9")], None)), Instant::now());
        assert_eq!(shown(&value), ["a=9"]);
        assert_eq!(value.edit_block(WRITE), None);
    }

    #[test]
    fn a_part_of_a_document_is_edited_in_place() {
        let document = r#"{"id": 12345678901234567890, "tags": ["a", "b"]}"#;
        let mut value = loaded(json(document));
        let tree = JsonTree::parse(document.into()).unwrap();
        let tags = tree.nodes().iter().position(|n| n.label == "tags").unwrap();
        let shown = show_text(TextFormat::Json, &bytes(tree.source(tags))).unwrap();
        value
            .edit_node(WRITE, &tree, tags, TextFormat::Json, &shown)
            .unwrap();
        assert!(value.staged().unwrap().is_empty(), "nothing was changed");
        value
            .edit_node(WRITE, &tree, tags, TextFormat::Json, "[\n  \"a\",\n  1\n]")
            .unwrap();
        let new = r#"{"id": 12345678901234567890, "tags": ["a", 1]}"#;
        assert_eq!(*value.whole().unwrap(), bytes(new));
        assert!(
            value
                .edit_node(WRITE, &tree, tags, TextFormat::Text, "[")
                .is_err()
        );
    }

    #[test]
    fn a_cell_shows_the_start_of_a_long_value() {
        assert_eq!(cell_text(&bytes("a\nb")), r#""a\x0ab""#);
        assert_eq!(cell_text(&bytes("ü".repeat(10).as_str())), "ü".repeat(10));
        let long = cell_text(&bytes(&"ü".repeat(5 * MIB)));
        assert!(long.len() < 1_000 && long.ends_with("ü…"), "{long}");
        let binary = cell_text(&KvBytes(vec![0xff; MIB]));
        assert!(binary.len() < 2_000 && binary.ends_with(r#"\xff"…"#));
    }

    #[test]
    fn a_string_is_editable_when_all_its_pages_are_there() {
        let mut value = loaded(text(b"ab", 4, Some("2")));
        assert!(!value.fully_loaded());
        assert!(value.edit_whole(WRITE, TextFormat::Text, "x").is_err());
        more(&mut value, text(b"cd", 4, None));
        assert!(value.fully_loaded() && !value.can_load_more());
        assert_eq!(value.whole().as_deref(), Some(&bytes("abcd")));
        value.edit_whole(WRITE, TextFormat::Text, "x").unwrap();
        value.edit_whole(WRITE, TextFormat::Text, "y").unwrap();
        assert_eq!(value.whole().as_deref(), Some(&bytes("y")));
        assert_eq!(
            ops(&value),
            [KvOp::SetString {
                old: Some(bytes("abcd")),
                new: bytes("y")
            }]
        );
        assert_eq!(value.save_block(WRITE), None);
        value.edit_whole(WRITE, TextFormat::Text, "abcd").unwrap();
        assert_eq!(value.save_block(WRITE), Some(SaveBlock::NothingStaged));

        // The empty string is a value too.
        let empty = loaded(text(b"", 0, None));
        assert!(empty.fully_loaded());
        assert_eq!(empty.edit_block(WRITE), None);
    }

    #[test]
    fn a_string_that_changes_while_it_loads_is_not_complete() {
        for (part, total_len) in [("c", 3 + 1), ("cdef", 5), ("", 1)] {
            let mut value = loaded(text(b"ab", 4, Some("2")));
            more(&mut value, text(part.as_bytes(), total_len, None));
            assert!(!value.fully_loaded(), "{part:?}");
            assert!(value.edit_block(WRITE).unwrap().contains("changed"));
        }
    }

    #[test]
    fn a_string_above_10_mib_never_becomes_editable() {
        let limit = 10 * MIB;
        let mut value = loaded(text(&vec![b'x'; MIB], limit + 1, Some("1048576")));
        let (_, next) = value.load_more().unwrap();
        assert_eq!(next.count, 9 * MIB);
        let mut value = loaded(text(&vec![b'x'; MIB], limit + 1, Some("1048576")));
        more(
            &mut value,
            text(&vec![b'x'; 9 * MIB], limit + 1, Some("10485760")),
        );
        assert!(!value.can_load_more() && !value.fully_loaded());
        assert_eq!(value.whole().unwrap().0.len(), limit);
        assert!(value.edit_block(WRITE).unwrap().contains("10 MiB"));
        assert!(value.edit_whole(WRITE, TextFormat::Text, "x").is_err());

        let mut value = loaded(text(&vec![b'x'; limit], limit, None));
        assert_eq!(value.edit_block(WRITE), None);
        value
            .edit_whole(WRITE, TextFormat::Text, &"y".repeat(limit))
            .unwrap();
        assert_eq!(value.save_block(WRITE), None);
        value
            .edit_whole(WRITE, TextFormat::Text, &"y".repeat(limit + 1))
            .unwrap();
        assert_eq!(value.save_block(WRITE), Some(SaveBlock::TooLarge));
    }

    #[test]
    fn a_cut_inside_a_character_is_not_binary() {
        let name = "aên".as_bytes();
        let mut value = loaded(text(&name[..2], 4, Some("2")));
        assert_eq!(value.whole().as_deref(), Some(&bytes("a")));
        more(&mut value, text(&name[2..], 4, None));
        assert_eq!(value.whole().as_deref(), Some(&bytes("aên")));
        // Nothing follows: the value really ends in half a character.
        let binary = loaded(text(&name[..2], 2, None));
        assert_eq!(open_format(&binary.whole().unwrap()), TextFormat::Hex);
        let binary = loaded(text(b"\xff\xc3", 4, Some("2")));
        assert_eq!(binary.whole().as_deref(), Some(&KvBytes(vec![0xff, 0xc3])));
    }

    #[test]
    fn a_document_is_saved_whole() {
        let mut value = loaded(json(r#"{"a":1}"#));
        assert!(value.fully_loaded());
        assert_eq!(value.whole().as_deref(), Some(&bytes(r#"{"a":1}"#)));
        value
            .edit_whole(WRITE, TextFormat::Json, "{\n  \"a\": 2\n}")
            .unwrap();
        assert_eq!(value.whole().as_deref(), Some(&bytes(r#"{"a":2}"#)));
        let new = r#"{"a":2}"#.to_string();
        assert_eq!(
            ops(&value),
            [KvOp::SetJson {
                old: Some(r#"{"a":1}"#.into()),
                new
            }]
        );
        // What `kv_apply` refuses, in any format.
        for text in ["{", "", "1e400", r#""\ud800""#] {
            for format in [TextFormat::Json, TextFormat::Text] {
                assert!(value.edit_whole(WRITE, format, text).is_err(), "{text:?}");
            }
        }
        assert!(value.edit_whole(WRITE, TextFormat::Hex, "ff").is_err());
        assert_eq!(ops(&value).len(), 1);
    }

    #[test]
    fn hash_rows_show_the_edits() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "2"), ("c", "3")], None));
        edit(&mut value, &field("a"), "x");
        value.delete(WRITE, &field("b")).unwrap();
        value.add_field(WRITE, bytes("d"), bytes("4")).unwrap();
        assert_eq!(shown(&value), ["+d=4", "~a=x", "-b=2", "c=3"]);
        let row = value.row(1).unwrap();
        assert!(matches!(row.loaded, Some(RowValue::Bytes(v)) if *v == bytes("1")));
        assert!(value.row(0).unwrap().loaded.is_none() && value.row(4).is_none());
        edit(&mut value, &field("a"), "y");
        edit(&mut value, &field("d"), "5");
        assert_eq!(
            ops(&value),
            [
                KvOp::HashSet {
                    field: bytes("a"),
                    old: Some(bytes("1")),
                    new: bytes("y")
                },
                KvOp::HashDel {
                    field: bytes("b"),
                    old: bytes("2")
                },
                KvOp::HashSet {
                    field: bytes("d"),
                    old: None,
                    new: bytes("5")
                },
            ]
        );
        // An added row goes when it is deleted, and an edit back to the loaded value is no edit.
        value.delete(WRITE, &field("d")).unwrap();
        edit(&mut value, &field("a"), "1");
        assert_eq!(shown(&value), ["a=1", "-b=2", "c=3"]);
        value.discard();
        assert_eq!(shown(&value), ["a=1", "b=2", "c=3"]);
        assert!(!value.undo());
    }

    #[test]
    fn a_field_changed_deleted_and_added_again_is_one_edit() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "2")], None));
        edit(&mut value, &field("a"), "x");
        value.delete(WRITE, &field("a")).unwrap();
        assert_eq!(shown(&value), ["-a=1", "b=2"]);
        value.add_field(WRITE, bytes("a"), bytes("y")).unwrap();
        assert_eq!(shown(&value), ["~a=y", "b=2"]);
        let op = KvOp::HashSet {
            field: bytes("a"),
            old: Some(bytes("1")),
            new: bytes("y"),
        };
        assert_eq!(ops(&value), [op]);
        for rows in [["-a=1", "b=2"], ["~a=x", "b=2"], ["a=1", "b=2"]] {
            assert!(value.undo());
            assert_eq!(shown(&value), rows);
        }
        assert!(!value.undo());
    }

    #[test]
    fn a_row_that_comes_again_is_shown_once_with_the_newest_data() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "2")], Some("7")));
        more(&mut value, hash(&[("a", "9"), ("c", "3")], None));
        assert_eq!(shown(&value), ["a=9", "b=2", "c=3"]);
        let mut value = loaded(set(&["a", "b"], Some("7")));
        more(&mut value, set(&["b", "c"], None));
        assert_eq!(shown(&value), ["a", "b", "c"]);
        let mut value = loaded(zset(&[("a", "1"), ("b", "2")], Some("7")));
        more(&mut value, zset(&[("a", "5")], None));
        assert_eq!(shown(&value), ["a=5", "b=2"]);
    }

    #[test]
    fn an_edit_keeps_the_old_value_that_the_user_saw() {
        let mut value = loaded(hash(&[("a", "1")], Some("7")));
        edit(&mut value, &field("a"), "x");
        value.add_field(WRITE, bytes("b"), bytes("mine")).unwrap();
        more(&mut value, hash(&[("a", "9"), ("b", "theirs")], None));
        assert_eq!(shown(&value), ["~a=x", "+b=mine"]);
        let row = value.row(1).unwrap();
        assert!(matches!(row.loaded, Some(RowValue::Bytes(v)) if *v == bytes("theirs")));
        // Both are conflicts for `kv_apply`, also after one more edit.
        edit(&mut value, &field("a"), "y");
        edit(&mut value, &field("b"), "mine too");
        let set = |name: &str, old: Option<&str>, new: &str| KvOp::HashSet {
            field: bytes(name),
            old: old.map(bytes),
            new: bytes(new),
        };
        assert_eq!(
            ops(&value),
            [set("a", Some("1"), "y"), set("b", None, "mine too")]
        );
        // Without the edits, the newest data is what the next edit relies on.
        value.discard();
        assert_eq!(shown(&value), ["a=9", "b=theirs"]);
        edit(&mut value, &field("a"), "z");
        assert_eq!(ops(&value), [set("a", Some("9"), "z")]);
    }

    #[test]
    fn typing_the_first_value_back_does_not_hide_a_newer_one() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "1")], Some("7")));
        edit(&mut value, &field("a"), "x");
        value.delete(WRITE, &field("b")).unwrap();
        more(&mut value, hash(&[("a", "9"), ("b", "9")], None));
        let staged = ops(&value);
        // As one edit this would be no change, and the row would show 9.
        let back = value.edit_value(WRITE, &field("a"), TextFormat::Text, "1");
        assert!(back.unwrap_err().contains("changed"));
        assert!(value.add_field(WRITE, bytes("b"), bytes("1")).is_err());
        assert_eq!(ops(&value), staged);
        assert_eq!(shown(&value), ["~a=x", "-b=9"]);

        let mut value = loaded(zset(&[("a", "1")], Some("7")));
        value.edit_score(WRITE, &member("a"), "2").unwrap();
        more(&mut value, zset(&[("a", "9")], None));
        assert!(value.edit_score(WRITE, &member("a"), "1").is_err());
        assert_eq!(shown(&value), ["~a=2"]);
    }

    #[test]
    fn json_in_an_added_value_keeps_its_layout() {
        let mut value = loaded(hash(&[], None));
        value
            .add_field(WRITE, bytes("a"), bytes(r#"{"n": 1}"#))
            .unwrap();
        value
            .edit_value(WRITE, &field("a"), TextFormat::Json, "{\n  \"n\": 2\n}")
            .unwrap();
        assert!(matches!(
            value.row(0).unwrap().value,
            RowValue::Bytes(v) if *v == bytes(r#"{"n": 2}"#)
        ));
    }

    #[test]
    fn list_rows_have_the_real_index() {
        let mut value = loaded(list(0, &["a", "b"], Some("2")));
        more(&mut value, list(2, &["a", "d"], None));
        edit(&mut value, &KvElement::Index(2), "x");
        value.delete(WRITE, &KvElement::Index(1)).unwrap();
        for (item, front) in [("f1", true), ("b1", false), ("f2", true), ("b2", false)] {
            value.push_item(WRITE, bytes(item), front).unwrap();
        }
        // `LPUSH` runs once per item, so the last one ends up first.
        assert_eq!(
            shown(&value),
            [
                "+?=f2", "+?=f1", "0=a", "-1=b", "~2=x", "3=d", "+?=b1", "+?=b2"
            ]
        );
        let changes = ops(&value);
        assert_eq!(
            changes[..2],
            [
                KvOp::ListSet {
                    index: 2,
                    old: bytes("a"),
                    new: bytes("x")
                },
                KvOp::ListDel {
                    index: 1,
                    old: bytes("b")
                },
            ]
        );
        // The same item may be added twice.
        value.push_item(WRITE, bytes("b2"), false).unwrap();
        assert_eq!(ops(&value).len(), 7);
        for _ in 0..5 {
            assert!(value.undo());
        }
        assert_eq!(shown(&value), ["0=a", "-1=b", "~2=x", "3=d"]);
    }

    #[test]
    fn set_members_are_added_and_deleted_but_not_changed() {
        let mut value = loaded(set(&["a", "b"], None));
        assert!(
            value
                .edit_value(WRITE, &member("a"), TextFormat::Text, "x")
                .is_err()
        );
        assert!(value.edit_score(WRITE, &member("a"), "1").is_err());
        value.add_member(WRITE, bytes("c")).unwrap();
        value.delete(WRITE, &member("a")).unwrap();
        assert_eq!(shown(&value), ["+c", "-a", "b"]);
        assert_eq!(
            ops(&value),
            [
                KvOp::SetAdd { member: bytes("c") },
                KvOp::SetDel { member: bytes("a") }
            ]
        );
        value.add_member(WRITE, bytes("a")).unwrap();
        value.delete(WRITE, &member("c")).unwrap();
        assert_eq!(shown(&value), ["a", "b"]);
        assert_eq!(ops(&value), []);
    }

    #[test]
    fn a_name_that_is_shown_cannot_be_added() {
        let mut value = loaded(set(&["a"], None));
        value.add_member(WRITE, bytes("b")).unwrap();
        for name in ["a", "b"] {
            assert!(
                value
                    .add_member(WRITE, bytes(name))
                    .unwrap_err()
                    .contains("already")
            );
        }
        let mut value = loaded(hash(&[("a", "1"), ("c", "3")], None));
        value.add_field(WRITE, bytes("b"), bytes("2")).unwrap();
        edit(&mut value, &field("c"), "x");
        for name in ["a", "b", "c"] {
            assert!(value.add_field(WRITE, bytes(name), bytes("z")).is_err());
        }
        let mut value = loaded(zset(&[("a", "1")], None));
        value.add_scored(WRITE, bytes("b"), "2").unwrap();
        for name in ["a", "b"] {
            assert!(value.add_scored(WRITE, bytes(name), "3").is_err());
        }
        assert_eq!(ops(&value).len(), 1);
    }

    #[test]
    fn scores_are_sent_as_typed() {
        let mut value = loaded(zset(&[("a", "1"), ("b", "2")], None));
        value.edit_score(WRITE, &member("a"), "1.50").unwrap();
        value.edit_score(WRITE, &member("a"), "+inf").unwrap();
        value.add_scored(WRITE, bytes("c"), "1e3").unwrap();
        value.delete(WRITE, &member("b")).unwrap();
        assert_eq!(shown(&value), ["+c=1e3", "~a=+inf", "-b=2"]);
        let add = |name: &str, old: Option<&str>, score: &str| KvOp::ZSetAdd {
            member: bytes(name),
            old_score: old.map(String::from),
            score: score.into(),
        };
        let delete = KvOp::ZSetDel {
            member: bytes("b"),
            old_score: "2".into(),
        };
        assert_eq!(
            ops(&value),
            [add("a", Some("1"), "+inf"), add("c", None, "1e3"), delete]
        );
        // The cases of `kv_apply`.
        for text in [
            "", "abc", "nan", "NaN", "1e400", "-1e400", "1e-400", " 1", "1 ", "0x10",
        ] {
            assert!(
                value.edit_score(WRITE, &member("a"), text).is_err(),
                "{text:?}"
            );
            assert!(
                value.add_scored(WRITE, bytes("d"), text).is_err(),
                "{text:?}"
            );
        }
        for text in [
            "inf", "-inf", "Infinity", "0", "-0.0", "0e5", ".5", "1e-300",
        ] {
            value.edit_score(WRITE, &member("a"), text).unwrap();
        }
        assert!(
            value
                .edit_value(WRITE, &member("a"), TextFormat::Text, "1")
                .is_err()
        );
    }

    #[test]
    fn stream_entries_are_added_and_deleted_but_not_changed() {
        let mut value = loaded(stream(&["5-0", "4-0"], Some("4-0")));
        more(&mut value, stream(&["3-0"], None));
        assert_eq!(value.groups()[0].pending, 1, "the newest page counts");
        let fields = |v: &str| vec![(bytes("f"), bytes(v))];
        value.add_entry(WRITE, "6-1", fields("x")).unwrap();
        value.add_entry(WRITE, "", fields("y")).unwrap();
        value.add_entry(WRITE, "*", fields("z")).unwrap();
        value.delete(WRITE, &entry("4-0")).unwrap();
        assert_eq!(
            shown(&value),
            [
                "+?=f:z",
                "+?=f:y",
                "+?=f:x",
                "5-0=f:5-0",
                "-4-0=f:4-0",
                "3-0=f:3-0"
            ]
        );
        let ids: Vec<Option<String>> = ops(&value)
            .into_iter()
            .filter_map(|op| match op {
                KvOp::StreamAdd { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, [Some("6-1".into()), None, None]);
        assert!(
            value
                .edit_value(WRITE, &entry("5-0"), TextFormat::Text, "x")
                .is_err()
        );
        assert!(value.add_entry(WRITE, "", Vec::new()).is_err());
        for id in ["x", "1-*", "+1-1", "-", "1-", "0-0", "0"] {
            assert!(value.add_entry(WRITE, id, fields("x")).is_err(), "{id:?}");
        }
        assert_eq!(ops(&value).len(), 4);
    }

    #[test]
    fn an_entry_id_must_be_larger_than_all_that_are_shown() {
        let mut value = loaded(stream(&["5-3", "4-0"], None));
        value.delete(WRITE, &entry("5-3")).unwrap();
        let mut add = |id: &str| value.add_entry(WRITE, id, vec![(bytes("f"), bytes("v"))]);
        // Redis never takes an old ID again, also not that of a deleted entry.
        for id in ["5-3", "5-2", "5", "4-0", "4-9"] {
            assert!(add(id).unwrap_err().contains("5-3"), "{id}");
        }
        add("5-4").unwrap();
        assert!(add("5-4").unwrap_err().contains("5-4"));
        add("6").unwrap();
        assert!(add("6-0").is_err());
        add("").unwrap();
        // The server may choose a larger ID for the entry before this one.
        assert!(add("99-0").unwrap_err().contains("automatic"));
        add("*").unwrap();
    }

    #[test]
    fn an_edit_that_changes_nothing_leaves_nothing_to_undo() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "2")], None));
        edit(&mut value, &field("a"), "x");
        edit(&mut value, &field("a"), "x");
        edit(&mut value, &field("b"), "2");
        value.delete(WRITE, &field("b")).unwrap();
        value.delete(WRITE, &field("b")).unwrap();
        assert!(value.undo() && value.undo() && !value.undo());
        // A deleted row that gets its loaded value again is back.
        value.delete(WRITE, &field("b")).unwrap();
        edit(&mut value, &field("b"), "2");
        assert_eq!(shown(&value), ["a=1", "b=2"]);
    }

    #[test]
    fn an_element_that_is_not_loaded_cannot_be_edited() {
        let mut value = loaded(hash(&[("a", "1")], None));
        assert!(
            value
                .edit_value(WRITE, &field("x"), TextFormat::Text, "1")
                .is_err()
        );
        assert!(value.delete(WRITE, &field("x")).is_err());
        assert!(value.delete(WRITE, &KvElement::Whole).is_err());
        assert!(value.edit_whole(WRITE, TextFormat::Text, "x").is_err());
        assert!(
            value
                .edit_value(WRITE, &field("a"), TextFormat::Hex, "f")
                .is_err()
        );
        assert_eq!(ops(&value), []);
    }

    #[test]
    fn nothing_can_be_staged_where_nothing_can_be_saved() {
        let try_all = |value: &mut KeyValue, access| {
            let element = value.row(0).and_then(|row| row.element.cloned());
            let element = element.unwrap_or(KvElement::Whole);
            let fields = vec![(bytes("f"), bytes("v"))];
            [
                value.edit_whole(access, TextFormat::Text, "9"),
                value.edit_value(access, &element, TextFormat::Text, "9"),
                value.edit_score(access, &element, "9"),
                value.delete(access, &element),
                value.add_field(access, bytes("new"), bytes("9")),
                value.push_item(access, bytes("9"), true),
                value.add_member(access, bytes("new")),
                value.add_scored(access, bytes("new"), "9"),
                value.add_entry(access, "", fields),
            ]
            .iter()
            .filter(|result| result.is_ok())
            .count()
        };
        // How many of these actions each type has.
        for (page, actions) in [
            (text(b"a", 1, None), 1),
            (json("1"), 1),
            (hash(&[("a", "1")], None), 3),
            (list(0, &["a"], None), 3),
            (set(&["a"], None), 2),
            (zset(&[("a", "1")], None), 3),
            (stream(&["1-0"], None), 2),
            (other(), 0),
        ] {
            let kv_type = page.kv_type.clone();
            let mut value = loaded(page);
            assert_eq!(try_all(&mut value, AccessMode::ReadOnly), 0, "{kv_type:?}");
            assert_eq!(
                value.save_block(AccessMode::ReadOnly),
                Some(SaveBlock::ReadOnly)
            );
            assert_eq!(value.save_block(WRITE), Some(SaveBlock::NothingStaged));
            assert_eq!(try_all(&mut value, WRITE), actions, "{kv_type:?}");
            // The setting may change while edits are staged.
            assert_eq!(
                value.save_block(AccessMode::ReadOnly),
                Some(SaveBlock::ReadOnly)
            );
        }
        assert_eq!(try_all(&mut loaded(text(b"a", 2, Some("1"))), WRITE), 0);
        assert_eq!(try_all(&mut KeyValue::new(bytes("k")), WRITE), 0);
    }

    #[test]
    fn a_name_filter_goes_to_the_server() {
        for page in [
            hash(&[("a", "1")], Some("7")),
            set(&["a"], Some("7")),
            zset(&[("a", "1")], Some("7")),
        ] {
            let again = page.clone();
            let mut value = loaded(page);
            assert_eq!(value.filter_scope(), Some(FilterScope::Server));
            let (ticket, request) = value.set_filter("us").unwrap();
            assert_eq!(
                (request.filter.as_deref(), request.cursor),
                (Some("*us*"), None)
            );
            assert_eq!(request.count, 0);
            assert!(value.set_filter("us").is_none(), "the same filter again");
            assert_eq!(
                value.row_count(),
                0,
                "the rows of another filter go at once"
            );
            value.finish(ticket, Ok(again), Instant::now());
            let (_, next) = value.load_more().unwrap();
            assert_eq!(
                (next.filter.as_deref(), next.cursor.as_deref()),
                (Some("*us*"), Some("7"))
            );
            assert_eq!(value.reload().1.filter.as_deref(), Some("*us*"));
            assert_eq!(
                value.set_filter("a?").unwrap().1.filter.as_deref(),
                Some("a?")
            );
            assert_eq!(value.set_filter("").unwrap().1.filter, None);
        }
    }

    #[test]
    fn a_filter_keeps_the_edits_and_shows_added_rows() {
        let mut value = loaded(hash(&[("a", "1"), ("b", "2")], None));
        edit(&mut value, &field("a"), "x");
        value.delete(WRITE, &field("b")).unwrap();
        value.add_field(WRITE, bytes("new"), bytes("3")).unwrap();
        let (ticket, _) = value.set_filter("c").unwrap();
        assert_eq!(shown(&value), ["~a=x", "+new=3"]);
        value.finish(ticket, Ok(hash(&[("c", "4")], None)), Instant::now());
        assert_eq!(shown(&value), ["~a=x", "+new=3", "c=4"]);
        assert_eq!(ops(&value).len(), 3);
        // The filter does not match `a`, but its edit is shown. `b` is staged as deleted.
        assert!(value.add_field(WRITE, bytes("a"), bytes("y")).is_err());
        value.add_field(WRITE, bytes("b"), bytes("y")).unwrap();
        assert_eq!(shown(&value), ["~a=x", "~b=y", "+new=3", "c=4"]);
        // Such a row can be used like any other, and `old` is still what was loaded.
        let row = value.row(1).unwrap();
        assert!(matches!(row.loaded, Some(RowValue::Bytes(v)) if *v == bytes("2")));
        edit(&mut value, &field("b"), "z");
        value.delete(WRITE, &field("a")).unwrap();
        assert_eq!(shown(&value), ["~b=z", "+new=3", "c=4"]);
        assert_eq!(
            ops(&value)[..2],
            [
                KvOp::HashDel {
                    field: bytes("a"),
                    old: bytes("1"),
                },
                KvOp::HashSet {
                    field: bytes("b"),
                    old: Some(bytes("2")),
                    new: bytes("z"),
                },
            ]
        );
        assert!(value.undo() && value.undo());
        let (ticket, _) = value.set_filter("").unwrap();
        value.finish(
            ticket,
            Ok(hash(&[("a", "1"), ("b", "2")], None)),
            Instant::now(),
        );
        assert_eq!(shown(&value), ["+new=3", "~a=x", "~b=y"]);
    }

    #[test]
    fn a_member_added_again_under_a_filter_has_a_row() {
        let mut value = loaded(zset(&[("a", "1")], None));
        value.delete(WRITE, &member("a")).unwrap();
        let (ticket, _) = value.set_filter("c").unwrap();
        value.finish(ticket, Ok(zset(&[("c", "4")], None)), Instant::now());
        assert_eq!(shown(&value), ["c=4"]);
        value.add_scored(WRITE, bytes("a"), "2").unwrap();
        assert_eq!(shown(&value), ["~a=2", "c=4"]);
        value.edit_score(WRITE, &member("a"), "3").unwrap();
        assert_eq!(shown(&value), ["~a=3", "c=4"]);
        let op = KvOp::ZSetAdd {
            member: bytes("a"),
            old_score: Some("1".into()),
            score: "3".into(),
        };
        assert_eq!(ops(&value), [op]);
    }

    #[test]
    fn a_list_filter_looks_at_loaded_items_only() {
        let mut value = loaded(list(0, &["red", "blue", "dark red"], Some("3")));
        assert_eq!(value.filter_scope(), Some(FilterScope::LoadedItems));
        assert!(value.set_filter("red").is_none());
        assert!(!value.loading());
        assert_eq!(shown(&value), ["0=red", "2=dark red"]);
        value.push_item(WRITE, bytes("green"), false).unwrap();
        // An item stays visible while it is edited.
        edit(&mut value, &KvElement::Index(0), "pink");
        edit(&mut value, &KvElement::Index(2), "dark");
        assert_eq!(shown(&value), ["~0=pink", "~2=dark", "+?=green"]);
        let (ticket, request) = value.load_more().unwrap();
        assert_eq!(request.filter, None);
        value.finish(ticket, Ok(list(3, &["x", "reddish"], None)), Instant::now());
        assert_eq!(
            shown(&value),
            ["~0=pink", "~2=dark", "4=reddish", "+?=green"]
        );
        value.discard();
        value.set_filter("*red");
        assert_eq!(shown(&value), ["0=red", "2=dark red"]);
        edit(&mut value, &KvElement::Index(1), "infrared");
        assert_eq!(shown(&value), ["0=red", "~1=infrared", "2=dark red"]);
        value.set_filter("");
        assert_eq!(value.row_count(), 5);
    }

    #[test]
    fn other_types_have_no_filter() {
        for page in [
            stream(&["1-0"], None),
            text(b"a", 1, None),
            json("1"),
            other(),
        ] {
            let mut value = loaded(page);
            assert_eq!(value.filter_scope(), None);
            assert!(value.set_filter("x").is_none());
            assert_eq!(value.filter(), "");
        }
        assert_eq!(KeyValue::new(bytes("k")).filter_scope(), None);
    }

    #[test]
    fn a_filter_ends_when_a_reload_finds_a_type_that_filters_differently() {
        let reload = |value: &mut KeyValue, page| {
            let (ticket, request) = value.reload();
            value.finish(ticket, Ok(page), Instant::now());
            request.filter
        };
        // The page was read without the filter, so the next one must be too.
        let mut value = loaded(list(0, &["a", "b"], None));
        value.set_filter("a");
        assert_eq!(reload(&mut value, zset(&[("b", "1")], Some("200"))), None);
        assert_eq!(
            (value.filter(), shown(&value)),
            ("", vec!["b=1".to_string()])
        );
        assert_eq!(value.load_more().unwrap().1.filter, None);
        // A cursor of `ZSCAN` is no index for `ZRANGE`.
        let mut value = loaded(hash(&[("a", "1")], None));
        let (ticket, _) = value.set_filter("a").unwrap();
        value.finish(ticket, Ok(hash(&[("a", "1")], None)), Instant::now());
        reload(&mut value, zset(&[("a", "1")], Some("200")));
        assert_eq!(value.load_more().unwrap().1.filter.as_deref(), Some("*a*"));
    }

    #[test]
    fn a_hundred_thousand_rows() {
        let names: Vec<String> = (0..100_000).map(|i| format!("f{i}")).collect();
        let fields: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "v")).collect();
        let mut value = loaded(hash(&fields, None));
        value.delete(WRITE, &field("f99999")).unwrap();
        value.add_field(WRITE, bytes("new"), bytes("v")).unwrap();
        assert_eq!(value.row_count(), 100_001);
        assert_eq!(value.row(0).unwrap().state, RowState::Added);
        assert_eq!(value.row(100_000).unwrap().state, RowState::Deleted);
        assert_eq!(value.row(50_000).unwrap().element, Some(&field("f49999")));
    }

    #[test]
    fn only_new_values_count_for_the_size_limit() {
        let large = KvBytes(vec![b'x'; 10 * MIB + 1]);
        let mut value = loaded(page(
            KvType::List,
            KvItems::List {
                start: 0,
                items: vec![large.clone()],
            },
            None,
        ));
        value.delete(WRITE, &KvElement::Index(0)).unwrap();
        assert_eq!(value.save_block(WRITE), None);
        value.push_item(WRITE, large.clone(), false).unwrap();
        assert_eq!(value.save_block(WRITE), Some(SaveBlock::TooLarge));
        let mut value = loaded(stream(&["1-0"], None));
        value
            .add_entry(WRITE, "", vec![(bytes("f"), large)])
            .unwrap();
        assert_eq!(value.save_block(WRITE), Some(SaveBlock::TooLarge));
    }

    #[test]
    fn the_preview_cuts_long_lines() {
        let push = |value: String| KvOp::ListPush {
            value: KvBytes(value.into()),
            front: false,
        };
        let change = |ops| KvKeyChange {
            key: bytes("k"),
            expected: None,
            ops,
        };
        // `RPUSH k ` has 8 characters.
        let fits = "ê".repeat(492);
        let lines = |ops| preview(&change(ops)).lines;
        assert_eq!(lines(vec![push(fits.clone())]), [format!("RPUSH k {fits}")]);
        // Whatever the offset of the cut in a character, and also right after the limit.
        for (first, more) in [
            ("", 1),
            ("", 10_240),
            ("a", 10_240),
            ("ab", 10_240),
            ("abc", 10_240),
        ] {
            for c in ["ê", "ệ", "😀"] {
                let long = format!("{first}{}", c.repeat(492 + more));
                let start: String = long.chars().take(492).collect();
                let size = thousands((5 + 1 + long.len()) as u64);
                assert_eq!(
                    lines(vec![push(long)]),
                    [format!("RPUSH k {start}… ({size} bytes in all)")]
                );
            }
        }
        let binary = KvOp::ListPush {
            value: KvBytes(vec![0x80; 10 * MIB]),
            front: false,
        };
        let line = lines(vec![binary]).remove(0);
        assert!(line.starts_with(r#"RPUSH k "\x80\x80"#), "{line}");
        assert!(line.ends_with("… (10,485,766 bytes in all)"), "{line}");
        let fields = vec![(bytes("f"), bytes("v")); 1_000];
        let entry = lines(vec![KvOp::StreamAdd { id: None, fields }]).remove(0);
        assert!(entry.starts_with("XADD k * f v f v "), "{entry}");
        assert_eq!(entry.chars().filter(|c| *c == 'v').count(), 123, "{entry}");
        let shown = preview(&change(vec![push("a b".into())]));
        assert_eq!(shown.lines, [r#"RPUSH k "a b""#]);
        assert!(shown.note.contains("still"));
        assert!(!shown.note.contains(LIST_DELETE_MARKER));
        let delete = KvOp::ListDel {
            index: 0,
            old: bytes("a"),
        };
        let shown = preview(&change(vec![delete]));
        assert!(shown.note.contains("still") && shown.note.contains(LIST_DELETE_MARKER));
    }

    #[test]
    fn the_length_names_what_it_counts() {
        let length = |page| loaded(page).meta().unwrap().length();
        assert_eq!(length(hash(&[], None)), "1,000 fields");
        assert_eq!(length(text(b"a", 1, None)), "1 byte");
        assert_eq!(length(text(b"", 2_097_152, Some("0"))), "2.0 MiB");
        let one = KvValuePage {
            total_len: 1,
            ..stream(&["1-0"], None)
        };
        assert_eq!(length(one), "1 entry");
        assert_eq!(length(other()), "");
    }

    #[test]
    fn an_element_is_found_without_its_row_number() {
        let mut value = loaded(hash(&[("a", "1")], None));
        assert_eq!(
            value.current(&field("a")),
            Some(RowValue::Bytes(&bytes("1")))
        );
        edit(&mut value, &field("a"), "2");
        assert_eq!(
            value.current(&field("a")),
            Some(RowValue::Bytes(&bytes("2")))
        );
        assert_eq!(value.current(&field("b")), None);
    }
}
