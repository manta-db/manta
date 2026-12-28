//! Edits of one key that are not saved yet, and the text forms in which values are edited.

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::{AccessMode, ConnectionConfig, EnvTag};
use manta_core::keyvalue::{KvBytes, KvKeyChange, KvOp, KvType};
use serde::de::IgnoredAny;

use crate::connection_edit::classify_change;

/// The largest value that can be edited.
pub const MAX_EDIT_BYTES: usize = 10 * 1024 * 1024;
/// The longest indented JSON that is shown.
const MAX_INDENTED_BYTES: usize = 10 * MAX_EDIT_BYTES;

/// Why the staged edits cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SaveBlock {
    ReadOnly,
    NothingStaged,
    PartlyLoaded,
    TooLarge,
    /// An earlier save runs.
    Saving,
    /// The connection may now point to another server than the one the edits were made for.
    ConnectionChanged,
}

impl SaveBlock {
    pub fn message(self) -> &'static str {
        match self {
            Self::ReadOnly => tr("The connection is read-only."),
            Self::NothingStaged => tr("There is nothing to save."),
            Self::PartlyLoaded => tr("Load the whole value to save it."),
            Self::TooLarge => tr("Values above 10 MiB cannot be saved."),
            Self::Saving => tr("The changes are being saved."),
            Self::ConnectionChanged => {
                tr("The connection settings have changed, so these edits cannot be saved.")
            }
        }
    }
}

/// `loaded_fully` is about a value that is saved whole. `bytes` is the size of the largest new
/// value.
pub fn save_block(
    access: AccessMode,
    staged: &StagedKey,
    loaded_fully: bool,
    bytes: usize,
) -> Option<SaveBlock> {
    if access == AccessMode::ReadOnly {
        Some(SaveBlock::ReadOnly)
    } else if staged.is_empty() {
        Some(SaveBlock::NothingStaged)
    } else if !loaded_fully && staged.op_for(&KvElement::Whole).is_some() {
        Some(SaveBlock::PartlyLoaded)
    } else if bytes > MAX_EDIT_BYTES {
        Some(SaveBlock::TooLarge)
    } else {
        None
    }
}

/// Why nothing that the user asked for on `edited` may be sent, when its settings are `now`.
/// `None` for `now` means that the connection was deleted. `typed_on_prod`: the dialog of this
/// change asks the user to type a confirmation on Prod.
pub fn refusal(
    edited: &ConnectionConfig,
    now: Option<&ConnectionConfig>,
    typed_on_prod: bool,
) -> Option<&'static str> {
    let Some(now) = now else {
        return Some(tr("The connection was deleted."));
    };
    let change = classify_change(edited, now, false);
    if now.access_mode == AccessMode::ReadOnly {
        Some(tr("The connection is now read-only."))
    } else if change.details {
        Some(tr("The connection settings have changed."))
    } else if typed_on_prod && now.env_tag == EnvTag::Prod && edited.env_tag != EnvTag::Prod {
        // The dialog opened before that, so it did not ask.
        Some(tr("The connection is now Prod. Close this dialog and start again."))
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextFormat {
    Text,
    Json,
    Hex,
}

/// The value that `input` stands for.
pub fn parse_text(format: TextFormat, input: &str) -> Result<KvBytes, String> {
    match format {
        TextFormat::Text => Ok(KvBytes(input.into())),
        TextFormat::Json => check_json(input).map(|()| KvBytes(input.into())),
        TextFormat::Hex => parse_hex(input),
    }
}

/// The text to edit `value` in. [`TextFormat::Text`] and [`TextFormat::Hex`] read back to the same
/// bytes, and [`TextFormat::Json`] to the same tokens. JSON on one line is indented.
pub fn show_text(format: TextFormat, value: &KvBytes) -> Result<String, String> {
    let text = || value.as_utf8().ok_or(tr("The value is not UTF-8 text."));
    match format {
        TextFormat::Text => Ok(text()?.into()),
        TextFormat::Json => match text()? {
            text if is_one_line(text) => respace(text, Layout::Indented),
            text => check_json(text).map(|()| text.into()),
        },
        TextFormat::Hex => Ok(show_hex(&value.0)),
    }
}

/// The format in which a value opens. [`show_text`] works for it.
pub fn open_format(value: &KvBytes) -> TextFormat {
    let is_binary = |c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r');
    match value.as_utf8() {
        None => TextFormat::Hex,
        Some(text) if text.contains(is_binary) => TextFormat::Hex,
        Some(text)
            if text.trim_start().starts_with(['{', '['])
                && show_text(TextFormat::Json, value).is_ok() =>
        {
            TextFormat::Json
        }
        Some(_) => TextFormat::Text,
    }
}

/// The value to stage for `input`, which the user typed over `current`. JSON that was on one line
/// is put on one line again, in the layout of the loaded value or else of the current one.
pub(super) fn edited_bytes(
    format: TextFormat,
    input: &str,
    loaded: Option<&KvBytes>,
    current: Option<&KvBytes>,
) -> Result<KvBytes, String> {
    if format == TextFormat::Json {
        for value in [current, loaded].into_iter().flatten() {
            if show_text(format, value).is_ok_and(|shown| shown == input) {
                return Ok(value.clone());
            }
        }
        let stored = [loaded, current].into_iter().flatten();
        let mut json = stored.filter_map(KvBytes::as_utf8);
        if let Some(like) = json.find(|text| check_json(text).is_ok())
            && is_one_line(like)
        {
            let mut new = respace(input, spacing(like))?;
            new.push_str(&like[like.trim_end().len()..]);
            return Ok(KvBytes(new.into()));
        }
    }
    parse_text(format, input)
}

/// Whether JSON has no line break, except at its end.
fn is_one_line(json: &str) -> bool {
    !json.trim_end().contains(['\n', '\r'])
}

fn check_json(text: &str) -> Result<(), String> {
    serde_json::from_str::<IgnoredAny>(text)
        .map(drop)
        .map_err(|e| trf!("This is not valid JSON: {err}.", err = e))
}

/// The whitespace outside strings.
#[derive(Clone, Copy)]
enum Layout {
    Indented,
    /// Whether a space follows each comma and each colon.
    OneLine {
        comma: bool,
        colon: bool,
    },
}

/// The layout of valid JSON on one line, read from its first comma and its first colon.
fn spacing(json: &str) -> Layout {
    let (mut comma, mut colon) = (None, None);
    let (mut in_string, mut escaped) = (false, false);
    for pair in json.as_bytes().windows(2) {
        let has_space = pair[1] == b' ';
        match pair[0] {
            c if in_string => {
                in_string = escaped || c != b'"';
                escaped = !escaped && c == b'\\';
            }
            b'"' => in_string = true,
            b',' => _ = comma.get_or_insert(has_space),
            b':' => _ = colon.get_or_insert(has_space),
            _ => {}
        }
    }
    Layout::OneLine {
        comma: comma.or(colon).unwrap_or(false),
        colon: colon.or(comma).unwrap_or(false),
    }
}

/// Changes only the whitespace outside strings. `serde_json::Value` would change numbers and drop
/// duplicate keys.
fn respace(json: &str, layout: Layout) -> Result<String, String> {
    check_json(json)?;
    // Every level of nesting makes the lines longer, so a small text can become a huge one.
    let limit = (16 * json.len() + 4096).min(MAX_INDENTED_BYTES);
    let is_space = |c: &char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let new_line = |out: &mut String, depth: usize| {
        if matches!(layout, Layout::Indented) {
            out.push('\n');
            out.extend(std::iter::repeat_n("  ", depth));
        }
    };
    let mut out = String::with_capacity(json.len());
    let (mut depth, mut in_string, mut escaped) = (0, false, false);
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
            continue;
        }
        match c {
            c if is_space(&c) => {}
            '{' | '[' => {
                out.push(c);
                while chars.next_if(is_space).is_some() {}
                if let Some(end) = chars.next_if(|c| matches!(c, '}' | ']')) {
                    out.push(end);
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                new_line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                match layout {
                    Layout::Indented => new_line(&mut out, depth),
                    Layout::OneLine { comma, .. } => out.extend(comma.then_some(' ')),
                }
            }
            ':' => {
                out.push(c);
                let space = !matches!(layout, Layout::OneLine { colon: false, .. });
                out.extend(space.then_some(' '));
            }
            c => {
                in_string = c == '"';
                out.push(c);
            }
        }
        if out.len() > limit {
            return Err(
                tr("This JSON is too large or too deeply nested to show with indentation.").into(),
            );
        }
    }
    Ok(out)
}

fn parse_hex(input: &str) -> Result<KvBytes, String> {
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut high = None;
    // A space ends the last byte.
    for (at, c) in input.chars().chain([' ']).enumerate() {
        match (c.to_digit(16), high) {
            (Some(digit), None) => high = Some(digit),
            (Some(low), Some(digit)) => {
                out.push((digit * 16 + low) as u8);
                high = None;
            }
            (None, None) if c.is_whitespace() => {}
            (None, Some(_)) if c.is_whitespace() => {
                return Err(trf!("There is an odd number of digits before character {position}: each byte needs two.", position = at + 1));
            }
            (None, _) => {
                return Err(trf!("'{character}' at character {position} is not a hexadecimal digit.", character = c.escape_debug(), position = at + 1));
            }
        }
    }
    Ok(KvBytes(out))
}

fn show_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (at, byte) in bytes.iter().enumerate() {
        if at > 0 {
            out.push(if at % 16 == 0 { '\n' } else { ' ' });
        }
        for digit in [byte >> 4, byte & 15] {
            out.extend(char::from_digit(digit.into(), 16));
        }
    }
    out
}

/// The part of a value that one staged op changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KvElement {
    Whole,
    Field(KvBytes),
    Index(u64),
    Member(KvBytes),
    EntryId(String),
}

pub struct StagedKey {
    key: KvBytes,
    kv_type: KvType,
    /// Every `stage` call, so that `undo` can replay all but the last one. An edit of the whole
    /// value lacks its old text if that is `loaded`.
    calls: Vec<Call>,
    /// The old text of the first edit of the whole value. It can be large, so it is kept once.
    loaded: Option<Vec<u8>>,
    ops: Vec<KvOp>,
}

#[derive(Debug)]
struct Call {
    op: KvOp,
    replaces_loaded: bool,
}

/// Takes the old text out of an edit of the whole value.
fn take_old(op: &mut KvOp) -> Option<Vec<u8>> {
    match op {
        KvOp::SetString { old, .. } => old.take().map(|old| old.0),
        KvOp::SetJson { old, .. } => old.take().map(String::into_bytes),
        _ => None,
    }
}

/// The opposite of [`take_old`].
fn put_old(op: &mut KvOp, text: Vec<u8>) {
    match op {
        KvOp::SetString { old, .. } => *old = Some(KvBytes(text)),
        KvOp::SetJson { old, .. } => *old = String::from_utf8(text).ok(),
        _ => {}
    }
}

impl StagedKey {
    pub fn new(key: KvBytes, kv_type: KvType) -> Self {
        Self {
            key,
            kv_type,
            calls: Vec::new(),
            loaded: None,
            ops: Vec::new(),
        }
    }

    pub fn stage(&mut self, mut op: KvOp) {
        let old = take_old(&mut op);
        if self.loaded.is_none() {
            self.loaded.clone_from(&old);
        }
        let replaces_loaded = old.is_some() && old == self.loaded;
        let mut call = Call {
            op: op.clone(),
            replaces_loaded,
        };
        if let Some(old) = old {
            if !replaces_loaded {
                put_old(&mut call.op, old.clone());
            }
            put_old(&mut op, old);
        }
        self.calls.push(call);
        self.apply(op);
    }

    pub fn undo(&mut self) -> bool {
        if self.calls.pop().is_none() {
            return false;
        }
        self.ops.clear();
        let calls = std::mem::take(&mut self.calls);
        for call in &calls {
            let mut op = call.op.clone();
            // `merge` takes the old text from the op that is there already.
            if call.replaces_loaded
                && self.op_for(&KvElement::Whole).is_none()
                && let Some(old) = &self.loaded
            {
                put_old(&mut op, old.clone());
            }
            self.apply(op);
        }
        self.calls = calls;
        true
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn ops(&self) -> &[KvOp] {
        &self.ops
    }

    pub fn change(&self) -> KvKeyChange {
        KvKeyChange {
            key: self.key.clone(),
            expected: Some(self.kv_type.clone()),
            ops: self.ops.clone(),
        }
    }

    pub fn op_for(&self, element: &KvElement) -> Option<&KvOp> {
        self.ops
            .iter()
            .find(|op| element_of(op).as_ref() == Some(element))
    }

    fn apply(&mut self, op: KvOp) {
        // `kv_apply` accepts `DeleteKey` only alone.
        if op == KvOp::DeleteKey {
            self.ops.clear();
        }
        self.ops.retain(|staged| *staged != KvOp::DeleteKey);
        let element = element_of(&op);
        let earlier = self.ops.iter().position(|staged| match (staged, &op) {
            (KvOp::SetTtl { .. }, KvOp::SetTtl { .. })
            | (KvOp::Rename { .. }, KvOp::Rename { .. }) => true,
            _ => element.is_some() && element_of(staged) == element,
        });
        match earlier {
            Some(at) => match merge(self.ops.remove(at), op) {
                Some(op) if !self.changes_nothing(&op) => self.ops.insert(at, op),
                _ => {}
            },
            None if !self.changes_nothing(&op) => self.ops.push(op),
            None => {}
        }
    }

    /// Whether `op` sets something back to what was loaded.
    fn changes_nothing(&self, op: &KvOp) -> bool {
        match op {
            KvOp::SetString { old, new } | KvOp::HashSet { old, new, .. } => {
                old.as_ref() == Some(new)
            }
            KvOp::ListSet { old, new, .. } => old == new,
            KvOp::ZSetAdd {
                old_score, score, ..
            } => old_score.as_ref() == Some(score),
            KvOp::SetJson { old, new } => old.as_ref() == Some(new),
            KvOp::Rename { to } => *to == self.key,
            KvOp::HashDel { .. }
            | KvOp::ListDel { .. }
            | KvOp::ListPush { .. }
            | KvOp::SetAdd { .. }
            | KvOp::SetDel { .. }
            | KvOp::ZSetDel { .. }
            | KvOp::StreamAdd { .. }
            | KvOp::StreamDel { .. }
            | KvOp::SetTtl { .. }
            | KvOp::DeleteKey => false,
        }
    }
}

/// `None` for the ops that are not about one part of the value, and for those that never merge.
pub(super) fn element_of(op: &KvOp) -> Option<KvElement> {
    Some(match op {
        KvOp::SetString { .. } | KvOp::SetJson { .. } => KvElement::Whole,
        KvOp::HashSet { field, .. } | KvOp::HashDel { field, .. } => {
            KvElement::Field(field.clone())
        }
        KvOp::ListSet { index, .. } | KvOp::ListDel { index, .. } => KvElement::Index(*index),
        KvOp::SetAdd { member }
        | KvOp::SetDel { member }
        | KvOp::ZSetAdd { member, .. }
        | KvOp::ZSetDel { member, .. } => KvElement::Member(member.clone()),
        KvOp::StreamDel { id } => KvElement::EntryId(id.clone()),
        KvOp::ListPush { .. }
        | KvOp::StreamAdd { .. }
        | KvOp::SetTtl { .. }
        | KvOp::Rename { .. }
        | KvOp::DeleteKey => return None,
    })
}

/// One op for `first` and then `next` on the same element, keeping the `old` of `first`.
/// `None` when they cancel out.
fn merge(first: KvOp, next: KvOp) -> Option<KvOp> {
    use KvOp::*;
    Some(match (first, next) {
        (SetString { old, .. }, SetString { new, .. }) => SetString { old, new },
        (SetJson { old, .. }, SetJson { new, .. }) => SetJson { old, new },
        (HashSet { old, .. }, HashSet { field, new, .. }) => HashSet { field, old, new },
        (HashSet { old, .. }, HashDel { field, .. }) => HashDel { field, old: old? },
        (HashDel { old, .. }, HashSet { field, new, .. }) => HashSet {
            field,
            old: Some(old),
            new,
        },
        (ListSet { old, .. } | ListDel { old, .. }, ListSet { index, new, .. }) => {
            ListSet { index, old, new }
        }
        (ListSet { old, .. } | ListDel { old, .. }, ListDel { index, .. }) => {
            ListDel { index, old }
        }
        (ZSetAdd { old_score, .. }, ZSetAdd { member, score, .. }) => ZSetAdd {
            member,
            old_score,
            score,
        },
        (ZSetAdd { old_score, .. }, ZSetDel { member, .. }) => ZSetDel {
            member,
            old_score: old_score?,
        },
        (ZSetDel { old_score, .. }, ZSetAdd { member, score, .. }) => ZSetAdd {
            member,
            old_score: Some(old_score),
            score,
        },
        (SetAdd { .. }, SetDel { .. }) | (SetDel { .. }, SetAdd { .. }) => return None,
        (first @ (HashDel { .. } | ZSetDel { .. }), HashDel { .. } | ZSetDel { .. }) => first,
        (_, next) => next,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use manta_core::keyvalue::{KvBytes, KvOp, KvType};

    use manta_core::connection::{EngineKind, EngineOptions};

    use super::*;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.as_bytes().to_vec())
    }

    fn staged(ops: &[KvOp]) -> Vec<KvOp> {
        let mut key = StagedKey::new(bytes("k"), KvType::Hash);
        for op in ops {
            key.stage(op.clone());
        }
        key.change().ops
    }

    fn set(old: Option<&str>, new: &str) -> KvOp {
        KvOp::HashSet {
            field: bytes("f"),
            old: old.map(bytes),
            new: bytes(new),
        }
    }

    fn del(old: &str) -> KvOp {
        KvOp::HashDel {
            field: bytes("f"),
            old: bytes(old),
        }
    }

    fn string(old: &str, new: &str) -> KvOp {
        KvOp::SetString {
            old: Some(bytes(old)),
            new: bytes(new),
        }
    }

    fn json(old: &str, new: &str) -> KvOp {
        KvOp::SetJson {
            old: Some(old.into()),
            new: new.into(),
        }
    }

    fn list_set(old: &str, new: &str) -> KvOp {
        KvOp::ListSet {
            index: 2,
            old: bytes(old),
            new: bytes(new),
        }
    }

    fn list_del(old: &str) -> KvOp {
        KvOp::ListDel {
            index: 2,
            old: bytes(old),
        }
    }

    fn z_add(old_score: Option<&str>, score: &str) -> KvOp {
        KvOp::ZSetAdd {
            member: bytes("m"),
            old_score: old_score.map(String::from),
            score: score.into(),
        }
    }

    fn z_del(old_score: &str) -> KvOp {
        KvOp::ZSetDel {
            member: bytes("m"),
            old_score: old_score.into(),
        }
    }

    fn s_add() -> KvOp {
        KvOp::SetAdd { member: bytes("m") }
    }

    fn s_del() -> KvOp {
        KvOp::SetDel { member: bytes("m") }
    }

    #[test]
    fn staging_twice_keeps_the_first_old_value() {
        assert_eq!(
            staged(&[set(Some("a"), "b"), set(Some("b"), "c")]),
            [set(Some("a"), "c")]
        );
        assert_eq!(staged(&[set(Some("a"), "b"), set(Some("b"), "a")]), []);
        assert_eq!(staged(&[set(Some("a"), "a")]), []);
        assert_eq!(
            staged(&[set(None, "b"), set(Some("b"), "c")]),
            [set(None, "c")]
        );
        assert_eq!(
            staged(&[string("a", "b"), string("b", "c")]),
            [string("a", "c")]
        );
        assert_eq!(staged(&[string("a", "b"), string("b", "a")]), []);
    }

    #[test]
    fn json_and_scores_compare_as_text() {
        assert_eq!(staged(&[json("1", "2"), json("2", "1")]), []);
        assert_eq!(
            staged(&[json("1", "2"), json("2", "1.0")]),
            [json("1", "1.0")]
        );
        assert_eq!(staged(&[z_add(Some("1"), "2"), z_add(Some("2"), "1")]), []);
        assert_eq!(
            staged(&[z_add(Some("1"), "2"), z_add(Some("2"), "1.0")]),
            [z_add(Some("1"), "1.0")]
        );
    }

    #[test]
    fn delete_after_an_edit_is_a_delete_with_the_first_old_value() {
        assert_eq!(staged(&[set(Some("a"), "b"), del("b")]), [del("a")]);
        assert_eq!(
            staged(&[list_set("a", "b"), list_del("b")]),
            [list_del("a")]
        );
        assert_eq!(staged(&[z_add(Some("1"), "2"), z_del("2")]), [z_del("1")]);
    }

    #[test]
    fn delete_then_add_is_an_edit_or_nothing() {
        assert_eq!(staged(&[del("a"), set(None, "b")]), [set(Some("a"), "b")]);
        assert_eq!(staged(&[del("a"), set(None, "a")]), []);
        assert_eq!(
            staged(&[z_del("1"), z_add(None, "2")]),
            [z_add(Some("1"), "2")]
        );
        assert_eq!(staged(&[z_del("1"), z_add(None, "1")]), []);
        assert_eq!(staged(&[s_del(), s_add()]), []);
    }

    #[test]
    fn deleting_a_new_field_removes_the_op() {
        assert_eq!(staged(&[set(None, "a"), del("a")]), []);
        assert_eq!(staged(&[z_add(None, "1"), z_del("1")]), []);
        assert_eq!(staged(&[s_add(), s_del()]), []);
    }

    #[test]
    fn a_list_item_has_one_op() {
        assert_eq!(
            staged(&[list_set("a", "b"), list_set("b", "c")]),
            [list_set("a", "c")]
        );
        assert_eq!(staged(&[list_set("a", "b"), list_set("b", "a")]), []);
        assert_eq!(
            staged(&[list_del("a"), list_set("a", "b")]),
            [list_set("a", "b")]
        );
        assert_eq!(staged(&[list_del("a"), list_set("a", "a")]), []);
        assert_eq!(staged(&[list_del("a"), list_del("a")]), [list_del("a")]);
    }

    #[test]
    fn the_same_delete_or_add_twice_is_one_op() {
        let stream_del = || KvOp::StreamDel { id: "1-0".into() };
        for op in [del("a"), z_del("1"), s_add(), s_del(), stream_del()] {
            assert_eq!(staged(&[op.clone(), op.clone()]), [op]);
        }
    }

    #[test]
    fn a_second_delete_keeps_the_first_old_value() {
        assert_eq!(staged(&[del("a"), del("b")]), [del("a")]);
        assert_eq!(staged(&[z_del("1"), z_del("2")]), [z_del("1")]);
    }

    #[test]
    fn pushes_and_stream_entries_never_merge() {
        let push = KvOp::ListPush {
            value: bytes("v"),
            front: false,
        };
        let add = KvOp::StreamAdd {
            id: None,
            fields: vec![(bytes("f"), bytes("v"))],
        };
        for op in [push, add] {
            assert_eq!(staged(&[op.clone(), op.clone()]), [op.clone(), op]);
        }
    }

    #[test]
    fn a_second_ttl_or_name_replaces_the_first() {
        let ttl = |ms| KvOp::SetTtl { ttl_ms: ms };
        let rename = |to: &str| KvOp::Rename { to: bytes(to) };
        assert_eq!(
            staged(&[ttl(Some(1)), rename("a"), ttl(None), rename("b")]),
            [ttl(None), rename("b")]
        );
        assert_eq!(staged(&[rename("a"), rename("k")]), []);
    }

    #[test]
    fn delete_key_is_staged_alone() {
        let gone = KvOp::DeleteKey;
        assert_eq!(
            staged(&[set(None, "a"), s_add(), gone.clone()]),
            std::slice::from_ref(&gone)
        );
        assert_eq!(
            staged(&[gone.clone(), gone.clone()]),
            std::slice::from_ref(&gone)
        );
        assert_eq!(staged(&[gone.clone(), set(None, "a")]), [set(None, "a")]);
        let push = KvOp::ListPush {
            value: bytes("v"),
            front: true,
        };
        assert_eq!(staged(&[gone, push.clone()]), [push]);
    }

    #[test]
    fn the_old_text_of_a_large_value_is_kept_once() {
        let old = "x".repeat(1_000);
        let json = |old: Option<&str>, new: usize| KvOp::SetJson {
            old: old.map(String::from),
            new: new.to_string(),
        };
        let string = |old: Option<&str>, new: usize| KvOp::SetString {
            old: old.map(bytes),
            new: bytes(&new.to_string()),
        };
        let run = |kv_type: KvType, op: &dyn Fn(Option<&str>, usize) -> KvOp| {
            let mut key = StagedKey::new(bytes("k"), kv_type);
            for new in 0..50 {
                key.stage(op(Some(&old), new));
            }
            let kept: usize = key.calls.iter().map(|call| format!("{call:?}").len()).sum();
            assert!(kept < 50 * 200, "{kept}");
            // Back to the loaded text and away again: the next edit needs the old text itself.
            key.stage(KvOp::DeleteKey);
            key.stage(op(Some(&old), 99));
            assert_eq!(key.ops(), [op(Some(&old), 99)]);
            assert!(key.undo() && key.undo() && key.undo());
            assert_eq!(key.ops(), [op(Some(&old), 48)]);
            // Another old text, or none, is not taken for the first one.
            for other in [Some("y"), None] {
                key.stage(KvOp::DeleteKey);
                key.stage(op(other, 7));
                key.stage(KvOp::SetTtl { ttl_ms: None });
                assert!(key.undo());
                assert_eq!(key.ops(), [op(other, 7)]);
            }
        };
        run(KvType::Json, &json);
        run(KvType::String, &string);
    }

    #[test]
    fn undo_restores_the_state_before_a_merge() {
        let mut key = StagedKey::new(bytes("k"), KvType::Hash);
        assert!(!key.undo());
        let calls = [
            set(Some("a"), "b"),
            set(Some("b"), "c"),
            set(Some("c"), "a"),
            KvOp::SetTtl { ttl_ms: None },
            KvOp::DeleteKey,
            s_add(),
        ];
        let mut before = Vec::new();
        for op in calls {
            before.push(key.change().ops);
            key.stage(op);
        }
        while let Some(ops) = before.pop() {
            assert!(key.undo());
            assert_eq!(key.change().ops, ops);
        }
        assert!(!key.undo());
        assert_eq!(key.len(), 0);
    }

    #[test]
    fn change_and_op_for_describe_the_staged_ops() {
        let mut key = StagedKey::new(bytes("k"), KvType::Json);
        key.stage(json("1", "2"));
        let change = key.change();
        assert_eq!(change.key, bytes("k"));
        assert_eq!(change.expected, Some(KvType::Json));
        assert_eq!(key.len(), 1);
        assert_eq!(key.op_for(&KvElement::Whole), Some(&json("1", "2")));
        assert_eq!(key.op_for(&KvElement::Field(bytes("f"))), None);

        let mut key = StagedKey::new(bytes("k"), KvType::Hash);
        let entry = KvOp::StreamDel { id: "1-0".into() };
        for op in [
            string("a", "b"),
            set(None, "v"),
            list_del("a"),
            s_del(),
            entry.clone(),
        ] {
            key.stage(op);
        }
        for (element, op) in [
            (KvElement::Whole, string("a", "b")),
            (KvElement::Field(bytes("f")), set(None, "v")),
            (KvElement::Index(2), list_del("a")),
            (KvElement::Member(bytes("m")), s_del()),
            (KvElement::EntryId("1-0".into()), entry),
        ] {
            assert_eq!(key.op_for(&element), Some(&op), "{element:?}");
        }
    }

    #[test]
    fn save_block_order() {
        const MIB: usize = 1024 * 1024;
        let empty = StagedKey::new(bytes("k"), KvType::String);
        let mut whole = StagedKey::new(bytes("k"), KvType::String);
        whole.stage(string("a", "b"));
        let mut field = StagedKey::new(bytes("k"), KvType::Hash);
        field.stage(set(Some("a"), "b"));
        let (read_only, write) = (AccessMode::ReadOnly, AccessMode::ApprovalRequired);
        let huge = 10 * MIB + 1;
        for (access, staged, loaded_fully, bytes, block) in [
            (read_only, &empty, false, huge, Some(SaveBlock::ReadOnly)),
            (read_only, &whole, true, 1, Some(SaveBlock::ReadOnly)),
            (write, &empty, false, huge, Some(SaveBlock::NothingStaged)),
            (write, &whole, false, huge, Some(SaveBlock::PartlyLoaded)),
            (write, &whole, true, huge, Some(SaveBlock::TooLarge)),
            (write, &whole, true, 10 * MIB, None),
            // The items of a collection are checked one by one.
            (write, &field, false, huge, Some(SaveBlock::TooLarge)),
            (write, &field, false, 1, None),
            (AccessMode::AutoApprove, &field, false, 1, None),
        ] {
            assert_eq!(save_block(access, staged, loaded_fully, bytes), block);
        }
    }

    #[test]
    fn hex_round_trip() {
        let value = KvBytes(vec![0xff, 0x00, 0x41]);
        assert_eq!(show_text(TextFormat::Hex, &value).unwrap(), "ff 00 41");
        for input in ["ff 00 41", "FF0041", " fF\n00\t41\r\n"] {
            assert_eq!(
                parse_text(TextFormat::Hex, input).unwrap(),
                value,
                "{input:?}"
            );
        }
        let all = KvBytes((0..=255).collect());
        let shown = show_text(TextFormat::Hex, &all).unwrap();
        assert_eq!(shown.lines().count(), 16);
        assert!(shown.starts_with("00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f\n10 "));
        assert_eq!(parse_text(TextFormat::Hex, &shown).unwrap(), all);
        assert_eq!(parse_text(TextFormat::Hex, "").unwrap(), bytes(""));
        assert_eq!(show_text(TextFormat::Hex, &bytes("")).unwrap(), "");

        // `f ff` has no single meaning, so a space inside a byte is refused too.
        for input in ["f", "ff 0", "f ff", "f f"] {
            let error = parse_text(TextFormat::Hex, input).unwrap_err();
            assert!(error.contains("odd number of digits"), "{input:?}: {error}");
        }
        for (input, wrong) in [
            ("fg", "'g'"),
            ("0x41", "'x'"),
            ("ff,00", "','"),
            ("é", "'é'"),
        ] {
            let error = parse_text(TextFormat::Hex, input).unwrap_err();
            assert!(error.contains(wrong), "{input:?}: {error}");
        }
    }

    #[test]
    fn json_must_parse() {
        for text in ["", "{", "{'a':1}", "1 2", "[1,]", "NaN", "\"a\nb\"", "[1]]"] {
            assert!(parse_text(TextFormat::Json, text).is_err(), "{text:?}");
            assert!(
                show_text(TextFormat::Json, &bytes(text)).is_err(),
                "{text:?}"
            );
        }
        assert!(show_text(TextFormat::Json, &KvBytes(vec![b'"', 0xff, b'"'])).is_err());
        let typed = "{ \"a\" : 1 }\r\n";
        assert_eq!(parse_text(TextFormat::Json, typed).unwrap(), bytes(typed));
    }

    #[test]
    fn json_formatting_changes_no_token() {
        let compact = concat!(
            r#"{"n":12345678901234567890123,"b":1.10,"a":1e5,"a":-0.0,"#,
            r#""s":"\u00e9\ud800 \"{[ , :]}\\","e":[],"o":{},"l":[true,null,[1E+400]]}"#
        );
        let pretty = concat!(
            "{\n  \"n\": 12345678901234567890123,\n  \"b\": 1.10,\n  \"a\": 1e5,\n  \"a\": -0.0,\n",
            r#"  "s": "\u00e9\ud800 \"{[ , :]}\\","#,
            "\n  \"e\": [],\n  \"o\": {},\n  \"l\": [\n    true,\n    null,\n    [\n      1E+400\n    ]\n  ]\n}"
        );
        assert_eq!(
            show_text(TextFormat::Json, &bytes(compact)).unwrap(),
            pretty
        );
        assert_eq!(show_text(TextFormat::Json, &bytes(pretty)).unwrap(), pretty);
        let changed = pretty.replace("1.10", "1.20");
        let saved = edited_bytes(TextFormat::Json, &changed, Some(&bytes(compact)), None);
        assert_eq!(saved.unwrap(), bytes(&compact.replace("1.10", "1.20")));
        assert_eq!(show_text(TextFormat::Json, &bytes("[  ]")).unwrap(), "[]");
    }

    #[test]
    fn json_nested_too_deeply_to_indent_is_shown_as_text() {
        let deep = |levels: usize| bytes(&("[".repeat(levels) + &"]".repeat(levels)));
        assert_eq!(open_format(&deep(40)), TextFormat::Json);
        // Every level is a line, and the lines get longer: 14 KB would become 93 MiB.
        for levels in [7_000, 1_000_000] {
            assert!(show_text(TextFormat::Json, &deep(levels)).is_err());
            assert_eq!(open_format(&deep(levels)), TextFormat::Text);
        }
        // Deep, but with content.
        let point = format!(
            "{0}{1}{2}",
            "[".repeat(8),
            "[1,2],".repeat(1_000) + "[1,2]",
            "]".repeat(8)
        );
        assert_eq!(open_format(&bytes(&point)), TextFormat::Json);
    }

    #[test]
    fn text_keeps_every_byte() {
        for text in [
            "a\r\nb\r\n",
            "\ta\t",
            "\r",
            "\"quoted",
            " a ",
            "\n",
            "",
            "tên",
        ] {
            assert_eq!(parse_text(TextFormat::Text, text).unwrap(), bytes(text));
            assert_eq!(show_text(TextFormat::Text, &bytes(text)).unwrap(), text);
        }
        assert!(show_text(TextFormat::Text, &KvBytes(vec![0xff])).is_err());
    }

    #[test]
    fn binary_value_opens_as_hex() {
        for value in [
            &b"\xff\x00A"[..],
            b"a\0",
            b"\x1b[0m",
            b"\x7f",
            b"[\"a\"]\xc3",
        ] {
            assert_eq!(
                open_format(&KvBytes(value.into())),
                TextFormat::Hex,
                "{value:?}"
            );
        }
        for (text, format) in [
            ("a\tb\r\n", TextFormat::Text),
            ("", TextFormat::Text),
            ("12", TextFormat::Text),
            ("\"a\"", TextFormat::Text),
            ("{a}", TextFormat::Text),
            ("[1", TextFormat::Text),
            ("[1]", TextFormat::Json),
            (" {\"a\": 1}\n", TextFormat::Json),
        ] {
            assert_eq!(open_format(&bytes(text)), format, "{text:?}");
        }
    }

    /// What is staged when the user edits `input` over `current` as JSON.
    fn edit_json(input: &str, loaded: Option<&str>, current: Option<&str>) -> String {
        let (loaded, current) = (loaded.map(bytes), current.map(bytes));
        let new = edited_bytes(TextFormat::Json, input, loaded.as_ref(), current.as_ref());
        new.unwrap().as_utf8().unwrap().into()
    }

    #[test]
    fn an_edit_of_one_token_changes_only_that_token() {
        for loaded in [
            // Compact, as most programs write it, and the default of Python.
            r#"{"a":1,"b":[1,2,{"c":", : "}],"d":[],"e":{}}"#,
            r#"{"a": 1, "b": [1, 2, {"c": ",:\\"}], "d": [], "e": {}}"#,
            r#"{"a":1}"#,
            r#"{"a": 1}"#,
            "[1,2]",
            "[1, 2]",
            // Mixed.
            r#"{"a": 1,"b": 2}"#,
            r#"{"a":1, "b":2}"#,
            "1",
        ] {
            for end in ["", "\n", "\r\n", " "] {
                let loaded = format!("{loaded}{end}");
                let shown = show_text(TextFormat::Json, &bytes(&loaded)).unwrap();
                assert!(!loaded.contains('{') || shown.contains("\n  "), "{shown}");
                assert_eq!(edit_json(&shown, Some(&loaded), Some(&loaded)), loaded);
                let changed =
                    edit_json(&shown.replacen('1', "77", 1), Some(&loaded), Some(&loaded));
                assert_eq!(changed, loaded.replacen('1', "77", 1));
            }
        }
        // The other separator follows the one that is there.
        let two = "{\n  \"a\": 1,\n  \"b\": 2\n}\n\n";
        assert_eq!(
            edit_json(two, Some(r#"{"a": 1}"#), None),
            r#"{"a": 1, "b": 2}"#
        );
        assert_eq!(edit_json(two, Some("[1, 2]"), None), r#"{"a": 1, "b": 2}"#);
    }

    #[test]
    fn json_with_line_breaks_is_shown_and_saved_as_it_is() {
        for loaded in ["{\n\t\"a\":1 }\n", "[1,\r\n 1]", "\n[1]"] {
            assert_eq!(show_text(TextFormat::Json, &bytes(loaded)).unwrap(), loaded);
            let changed = loaded.replacen('1', "77", 1);
            assert_eq!(edit_json(&changed, Some(loaded), Some(loaded)), changed);
        }
        assert!(show_text(TextFormat::Json, &bytes("{\n")).is_err());
    }

    #[test]
    fn the_layout_comes_from_the_loaded_value_or_else_from_the_current_one() {
        let changed = "{\n  \"a\": 2\n}";
        let compact = Some(r#"{"a":1}"#);
        assert_eq!(edit_json(changed, compact, Some("[\n]")), r#"{"a":2}"#);
        assert_eq!(edit_json(changed, None, compact), r#"{"a":2}"#);
        assert_eq!(edit_json(changed, Some("text"), compact), r#"{"a":2}"#);
        for no_json in [None, Some("text"), Some("")] {
            assert_eq!(edit_json(changed, no_json, no_json), changed);
        }
        // What was shown and not changed is what was there.
        let current = Some(r#"{ "a":2}"#);
        assert_eq!(edit_json(changed, compact, current), r#"{ "a":2}"#);
        assert!(edited_bytes(TextFormat::Json, "{", None, None).is_err());
        let text = edited_bytes(TextFormat::Text, changed, compact.map(bytes).as_ref(), None);
        assert_eq!(text, Ok(bytes(changed)));
    }

    /// Field, member or list index to value or score. Set members have no value. A string or a
    /// JSON document is element 0.
    type Items = BTreeMap<u8, u8>;

    /// What the user sees of one key.
    #[derive(Debug, Clone, PartialEq)]
    struct Model {
        items: Items,
        pushed: Vec<(u8, bool)>,
        ttl: Option<Option<u64>>,
        name: u8,
        deleted: bool,
    }

    /// What the server would hold after the save. Also checks what `kv_apply` checks: `old` is
    /// what was loaded, no element has two ops, and `DeleteKey` is alone.
    fn saved(loaded: &Model, ops: &[KvOp]) -> Model {
        let byte = |b: &KvBytes| b.0[0];
        let number = |s: &str| s.parse::<u8>().unwrap();
        let mut out = loaded.clone();
        let mut seen = HashSet::new();
        for op in ops {
            let (element, old, new) = match op {
                KvOp::HashSet { field, old, new } => {
                    (byte(field), old.as_ref().map(byte), Some(byte(new)))
                }
                KvOp::HashDel { field, old } => (byte(field), Some(byte(old)), None),
                KvOp::SetAdd { member } => (byte(member), None, Some(0)),
                KvOp::SetDel { member } => (byte(member), Some(0), None),
                KvOp::ZSetAdd {
                    member,
                    old_score,
                    score,
                } => (
                    byte(member),
                    old_score.as_deref().map(number),
                    Some(number(score)),
                ),
                KvOp::ZSetDel { member, old_score } => {
                    (byte(member), Some(number(old_score)), None)
                }
                KvOp::ListSet { index, old, new } => {
                    (*index as u8, Some(byte(old)), Some(byte(new)))
                }
                KvOp::ListDel { index, old } => (*index as u8, Some(byte(old)), None),
                KvOp::SetString { old, new } => (0, old.as_ref().map(byte), Some(byte(new))),
                KvOp::SetJson { old, new } => (0, old.as_deref().map(number), Some(number(new))),
                KvOp::ListPush { value, front } => {
                    out.pushed.push((byte(value), *front));
                    continue;
                }
                KvOp::SetTtl { ttl_ms } => {
                    assert!(out.ttl.replace(*ttl_ms).is_none(), "two TTLs: {ops:?}");
                    continue;
                }
                KvOp::Rename { to } => {
                    assert_eq!(out.name, loaded.name, "two names: {ops:?}");
                    assert_ne!(byte(to), loaded.name, "renamed to itself: {ops:?}");
                    out.name = byte(to);
                    continue;
                }
                KvOp::DeleteKey => {
                    assert_eq!(ops.len(), 1, "{ops:?}");
                    out.deleted = true;
                    continue;
                }
                other => panic!("{other:?}"),
            };
            assert!(seen.insert(element), "two ops on {element}: {ops:?}");
            assert_eq!(
                loaded.items.get(&element).copied(),
                old,
                "stale old: {ops:?}"
            );
            assert_ne!(old, new, "an op that changes nothing: {ops:?}");
            match new {
                Some(new) => out.items.insert(element, new),
                None => out.items.remove(&element),
            };
        }
        out
    }

    #[test]
    fn random_edits_save_what_the_user_sees() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let types = [
            KvType::Hash,
            KvType::Set,
            KvType::ZSet,
            KvType::List,
            KvType::String,
            KvType::Json,
        ];
        for kv_type in types {
            let values = if kv_type == KvType::Set { 1 } else { 3 };
            let single = matches!(kv_type, KvType::String | KvType::Json);
            for _ in 0..300 {
                let mut loaded = Model {
                    items: Items::new(),
                    pushed: Vec::new(),
                    ttl: None,
                    name: b'k',
                    deleted: false,
                };
                for element in 0..if single { 1 } else { 4 } {
                    // A list has no holes, and a string always has a value.
                    if single || kv_type == KvType::List || random(2) == 0 {
                        loaded.items.insert(element, random(values) as u8);
                    }
                }
                let mut key = StagedKey::new(bytes("k"), kv_type.clone());
                let mut seen = loaded.clone();
                let mut history = Vec::new();
                for _ in 0..30 {
                    if random(5) == 0 {
                        assert_eq!(key.undo(), !history.is_empty());
                        seen = history.pop().unwrap_or(seen);
                    } else {
                        let before = seen.clone();
                        // A staged delete of the key is dropped by the next edit.
                        if seen.deleted {
                            seen = loaded.clone();
                        }
                        let element = if single { 0 } else { random(4) as u8 };
                        let old = seen.items.get(&element).copied();
                        let new = random(values) as u8;
                        let one = |v: u8| KvBytes(vec![v]);
                        let delete = !single && old.is_some() && random(3) == 0;
                        let op = match random(10) {
                            0 => {
                                let ttl_ms = (random(2) == 0).then(|| random(9) + 1);
                                seen.ttl = Some(ttl_ms);
                                KvOp::SetTtl { ttl_ms }
                            }
                            1 => {
                                seen.name = b"kxy"[random(3) as usize];
                                KvOp::Rename { to: one(seen.name) }
                            }
                            2 => {
                                seen = loaded.clone();
                                seen.deleted = true;
                                KvOp::DeleteKey
                            }
                            3 | 4 if kv_type == KvType::List => {
                                let front = random(2) == 0;
                                seen.pushed.push((new, front));
                                KvOp::ListPush {
                                    value: one(new),
                                    front,
                                }
                            }
                            // The screen offers no add for a member that it already shows.
                            _ if kv_type == KvType::Set && old.is_some() && !delete => {
                                seen = before;
                                continue;
                            }
                            _ => {
                                if delete {
                                    seen.items.remove(&element);
                                } else {
                                    seen.items.insert(element, new);
                                }
                                let index = u64::from(element);
                                // A deleted list item still has the value that was loaded.
                                let item = old.or(loaded.items.get(&element).copied());
                                match (&kv_type, delete) {
                                    (KvType::Hash, false) => KvOp::HashSet {
                                        field: one(element),
                                        old: old.map(one),
                                        new: one(new),
                                    },
                                    (KvType::Hash, true) => KvOp::HashDel {
                                        field: one(element),
                                        old: one(old.unwrap()),
                                    },
                                    (KvType::Set, false) => KvOp::SetAdd {
                                        member: one(element),
                                    },
                                    (KvType::Set, true) => KvOp::SetDel {
                                        member: one(element),
                                    },
                                    (KvType::ZSet, false) => KvOp::ZSetAdd {
                                        member: one(element),
                                        old_score: old.map(|v| v.to_string()),
                                        score: new.to_string(),
                                    },
                                    (KvType::ZSet, true) => KvOp::ZSetDel {
                                        member: one(element),
                                        old_score: old.unwrap().to_string(),
                                    },
                                    (KvType::List, false) => KvOp::ListSet {
                                        index,
                                        old: one(item.unwrap()),
                                        new: one(new),
                                    },
                                    (KvType::List, true) => KvOp::ListDel {
                                        index,
                                        old: one(item.unwrap()),
                                    },
                                    (KvType::String, _) => KvOp::SetString {
                                        old: old.map(one),
                                        new: one(new),
                                    },
                                    (KvType::Json, _) => KvOp::SetJson {
                                        old: old.map(|v| v.to_string()),
                                        new: new.to_string(),
                                    },
                                    other => panic!("{other:?}"),
                                }
                            }
                        };
                        history.push(before);
                        key.stage(op);
                    }
                    assert_eq!(saved(&loaded, &key.change().ops), seen, "{kv_type:?}");
                }
            }
        }
    }

    #[test]
    fn a_connection_that_changed_meanwhile_gets_no_save() {
        let edited = ConnectionConfig::new("cache", EngineKind::Redis, EnvTag::Local);
        let with = |change: &dyn Fn(&mut ConnectionConfig)| {
            let mut now = edited.clone();
            change(&mut now);
            let [save, delete] = [false, true].map(|typed| refusal(&edited, Some(&now), typed));
            assert_eq!(save, delete);
            save.is_some()
        };
        assert!(!with(&|_| {}));
        assert!(!with(&|now| now.name = "sessions".into()));
        assert!(with(&|now| now.access_mode = AccessMode::ReadOnly));
        assert!(with(&|now| now.host = Some("other".into())));
        let options = |json: &str| {
            let options: EngineOptions = serde_json::from_str(json).unwrap();
            with(&move |now| now.engine_options = Some(options.clone()))
        };
        assert!(options(r#"{"kind":"redis","topology":"cluster"}"#));
        assert!(options(r#"{"kind":"redis","extra_nodes":["h2"]}"#));
        assert!(!options(r#"{"kind":"redis","key_separator":"/"}"#));
        assert!(refusal(&edited, None, false).is_some(), "it was deleted");
        let mut read_only = edited.clone();
        read_only.access_mode = AccessMode::ReadOnly;
        assert!(refusal(&read_only, Some(&read_only), false).is_some());
    }

    #[test]
    fn a_connection_that_became_prod_refuses_only_what_asks_for_typing_there() {
        let tagged = |env| {
            let mut connection = ConnectionConfig::new("cache", EngineKind::Redis, EnvTag::Local);
            connection.env_tag = env;
            connection
        };
        let [local, staging, prod] = [EnvTag::Local, EnvTag::Staging, EnvTag::Prod].map(tagged);
        for edited in [&local, &staging] {
            assert_eq!(refusal(edited, Some(&prod), false), None, "a save");
            let delete = refusal(edited, Some(&prod), true);
            assert!(
                delete.is_some_and(|why| why.contains("start again")),
                "{delete:?}"
            );
        }
        for (edited, now) in [(&prod, &prod), (&prod, &local), (&local, &staging)] {
            assert_eq!(refusal(edited, Some(now), true), None);
        }
    }
}
