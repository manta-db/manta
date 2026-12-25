//! Edits of one key that are not saved yet.

use manta_core::keyvalue::{KvBytes, KvKeyChange, KvOp, KvType};

/// The part of a value that one staged op changes.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Every `stage` call, so that `undo` can replay all but the last one.
    calls: Vec<KvOp>,
    ops: Vec<KvOp>,
}

impl StagedKey {
    pub fn new(key: KvBytes, kv_type: KvType) -> Self {
        Self {
            key,
            kv_type,
            calls: Vec::new(),
            ops: Vec::new(),
        }
    }

    pub fn stage(&mut self, op: KvOp) {
        self.calls.push(op.clone());
        self.apply(op);
    }

    pub fn undo(&mut self) -> bool {
        if self.calls.pop().is_none() {
            return false;
        }
        self.ops.clear();
        for op in self.calls.clone() {
            self.apply(op);
        }
        true
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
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
fn element_of(op: &KvOp) -> Option<KvElement> {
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

    /// A hash, set or zset: field or member to value or score. Set members have no value.
    type Model = BTreeMap<u8, u8>;

    /// What the server would hold after the save. Also checks what `kv_apply` checks: `old` is
    /// what was loaded, and no element has two ops.
    fn saved(kv_type: &KvType, loaded: &Model, ops: &[KvOp]) -> Model {
        let id = |b: &KvBytes| b.0[0];
        let val = |b: &KvBytes| b.0[0];
        let score = |s: &str| s.parse::<u8>().unwrap();
        let mut out = loaded.clone();
        let mut seen = HashSet::new();
        for op in ops {
            let (element, old, new) = match op {
                KvOp::HashSet { field, old, new } => {
                    (id(field), old.as_ref().map(val), Some(val(new)))
                }
                KvOp::HashDel { field, old } => (id(field), Some(val(old)), None),
                KvOp::SetAdd { member } => (id(member), None, Some(0)),
                KvOp::SetDel { member } => (id(member), Some(0), None),
                KvOp::ZSetAdd {
                    member,
                    old_score,
                    score: new,
                } => (
                    id(member),
                    old_score.as_deref().map(score),
                    Some(score(new)),
                ),
                KvOp::ZSetDel { member, old_score } => (id(member), Some(score(old_score)), None),
                other => panic!("{other:?} in a {kv_type:?}"),
            };
            assert!(seen.insert(element), "two ops on {element}: {ops:?}");
            assert_eq!(loaded.get(&element).copied(), old, "stale old: {ops:?}");
            assert_ne!(old, new, "an op that changes nothing: {ops:?}");
            match new {
                Some(new) => out.insert(element, new),
                None => out.remove(&element),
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
        for kv_type in [KvType::Hash, KvType::Set, KvType::ZSet] {
            let values = if kv_type == KvType::Set { 1 } else { 3 };
            for _ in 0..500 {
                let mut loaded = Model::new();
                for element in 0..4 {
                    if random(2) == 0 {
                        loaded.insert(element, random(values) as u8);
                    }
                }
                let mut key = StagedKey::new(bytes("k"), kv_type.clone());
                let mut seen = loaded.clone();
                let mut history = Vec::new();
                for _ in 0..40 {
                    if random(4) == 0 {
                        assert_eq!(key.undo(), !history.is_empty());
                        seen = history.pop().unwrap_or(seen);
                    } else {
                        let element = random(4) as u8;
                        let old = seen.get(&element).copied();
                        let new = random(values) as u8;
                        let name = KvBytes(vec![element]);
                        let delete = old.is_some() && random(3) == 0;
                        // The screen offers no add for a member that it already shows.
                        if kv_type == KvType::Set && old.is_some() && !delete {
                            continue;
                        }
                        let op = match (&kv_type, delete) {
                            (KvType::Hash, false) => KvOp::HashSet {
                                field: name,
                                old: old.map(|v| KvBytes(vec![v])),
                                new: KvBytes(vec![new]),
                            },
                            (KvType::Hash, true) => KvOp::HashDel {
                                field: name,
                                old: KvBytes(vec![old.unwrap()]),
                            },
                            (KvType::Set, false) => KvOp::SetAdd { member: name },
                            (KvType::Set, true) => KvOp::SetDel { member: name },
                            (_, false) => KvOp::ZSetAdd {
                                member: name,
                                old_score: old.map(|v| v.to_string()),
                                score: new.to_string(),
                            },
                            (_, true) => KvOp::ZSetDel {
                                member: name,
                                old_score: old.unwrap().to_string(),
                            },
                        };
                        history.push(seen.clone());
                        key.stage(op);
                        if delete {
                            seen.remove(&element);
                        } else {
                            seen.insert(element, new);
                        }
                    }
                    assert_eq!(saved(&kv_type, &loaded, &key.change().ops), seen);
                }
            }
        }
    }
}
