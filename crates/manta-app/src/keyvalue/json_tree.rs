//! The parts of a JSON document, for a tree that is edited in place. An edit replaces only the
//! text of its part: `serde_json::Value` would also change numbers elsewhere in the document.

use crate::i18n::tr;
use crate::trf;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;

use serde::de::IgnoredAny;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonKind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonNode {
    /// Names the node by its path, so that it stays the same when other parts change. Of members
    /// with the same name, the path has the position among them.
    pub id: u64,
    pub depth: usize,
    pub kind: JsonKind,
    /// The key as text or the position. Empty for the document.
    pub label: String,
    /// Direct children.
    pub children: usize,
    /// The text of the value.
    value: Range<usize>,
    /// The text of the key and the value.
    item: Range<usize>,
    /// The node after the last one inside this one.
    end: usize,
}

impl JsonNode {
    pub fn is_container(&self) -> bool {
        matches!(self.kind, JsonKind::Object | JsonKind::Array)
    }
}

/// A valid JSON document and its nodes, in the order of the text.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonTree {
    text: String,
    nodes: Vec<JsonNode>,
    /// What `find` found last: the open node is looked up at every repaint.
    found: Cell<usize>,
}

impl JsonTree {
    pub fn parse(text: String) -> Result<Self, String> {
        check(&text)?;
        let mut tree = Self {
            text,
            nodes: Vec::new(),
            found: Cell::new(0),
        };
        tree.read();
        Ok(tree)
    }

    pub fn nodes(&self) -> &[JsonNode] {
        &self.nodes
    }

    /// The position of the node with this id.
    pub fn find(&self, id: u64) -> Option<usize> {
        let last = self.found.get();
        if self.nodes.get(last).is_some_and(|node| node.id == id) {
            return Some(last);
        }
        let ix = self.nodes.iter().position(|node| node.id == id)?;
        self.found.set(ix);
        Some(ix)
    }

    /// The text of a node as it is in the document.
    pub fn source(&self, ix: usize) -> &str {
        &self.text[self.nodes[ix].value.clone()]
    }

    /// The nodes to show when those with the ids in `closed` are closed.
    pub fn visible(&self, closed: &HashSet<u64>) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(node) = self.nodes.get(at) {
            out.push(at);
            at = match closed.contains(&node.id) {
                true => node.end,
                false => at + 1,
            };
        }
        out
    }

    /// The document with another value for node `ix`.
    pub fn replace(&self, ix: usize, value: &str) -> Result<String, String> {
        check(value)?;
        Ok(self.splice(self.nodes[ix].value.clone(), value.trim()))
    }

    /// The document without node `ix`.
    pub fn remove(&self, ix: usize) -> String {
        let item = &self.nodes[ix].item;
        let bytes = self.text.as_bytes();
        let comma = |at: Option<usize>| at.filter(|at| bytes[*at] == b',');
        let is_token = |byte: &u8| !byte.is_ascii_whitespace();
        let after = bytes[item.end..].iter().position(is_token);
        let before = bytes[..item.start].iter().rposition(is_token);
        let cut = match (comma(before), comma(after.map(|at| item.end + at))) {
            (Some(before), _) => before..item.end,
            (None, Some(after)) => {
                let next = bytes[after + 1..].iter().position(is_token);
                item.start..after + 1 + next.unwrap_or(0)
            }
            (None, None) => item.clone(),
        };
        self.splice(cut, "")
    }

    /// The document with a new last value in the container `ix`. An object needs a `key`.
    pub fn add(&self, ix: usize, key: Option<&str>, value: &str) -> Result<String, String> {
        check(value)?;
        let node = &self.nodes[ix];
        let mut new = String::new();
        if node.kind == JsonKind::Object {
            let key = key.ok_or(tr("A field needs a name."))?;
            if self
                .children(ix)
                .any(|child| self.nodes[child].label == key)
            {
                return Err(tr("This name is already there.").into());
            }
            new = serde_json::Value::from(key).to_string() + ":";
        }
        new.push_str(value.trim());
        let end = match self.children(ix).last() {
            Some(last) => {
                new.insert(0, ',');
                self.nodes[last].item.end
            }
            None => node.value.end - 1,
        };
        Ok(self.splice(end..end, &new))
    }

    fn children(&self, ix: usize) -> impl Iterator<Item = usize> {
        let end = self.nodes[ix].end;
        let within = move |at: &usize| *at < end;
        std::iter::successors(Some(ix + 1).filter(within), move |at| {
            Some(self.nodes[*at].end).filter(within)
        })
    }

    fn splice(&self, range: Range<usize>, new: &str) -> String {
        [&self.text[..range.start], new, &self.text[range.end..]].concat()
    }

    /// Reads the nodes without recursion: a document may be nested deeply.
    fn read(&mut self) {
        let bytes = self.text.as_bytes();
        let mut open: Vec<usize> = Vec::new();
        // The key that waits for its value, and where it starts.
        let mut key: Option<(String, usize)> = None;
        // How many members each open object has per name.
        let mut names: Vec<HashMap<u64, usize>> = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let start = at;
            let kind = match bytes[at] {
                b'}' | b']' => {
                    at += 1;
                    names.pop();
                    if let Some(ix) = open.pop() {
                        let end = self.nodes.len();
                        let node = &mut self.nodes[ix];
                        node.value.end = at;
                        node.item.end = at;
                        node.end = end;
                    }
                    continue;
                }
                b'{' | b'[' => {
                    at += 1;
                    match bytes[start] {
                        b'{' => JsonKind::Object,
                        _ => JsonKind::Array,
                    }
                }
                b'"' => {
                    at += 1;
                    while bytes[at] != b'"' {
                        at += if bytes[at] == b'\\' { 2 } else { 1 };
                    }
                    at += 1;
                    let in_object =
                        open.last().map(|ix| self.nodes[*ix].kind) == Some(JsonKind::Object);
                    if in_object && key.is_none() {
                        let text = &self.text[start..at];
                        let name = serde_json::from_str(text).unwrap_or_else(|_| text.into());
                        key = Some((name, start));
                        continue;
                    }
                    JsonKind::String
                }
                b't' | b'f' | b'n' | b'-' | b'0'..=b'9' => {
                    while bytes.get(at).is_some_and(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.')
                    }) {
                        at += 1;
                    }
                    match bytes[start] {
                        b't' | b'f' => JsonKind::Bool,
                        b'n' => JsonKind::Null,
                        _ => JsonKind::Number,
                    }
                }
                // Whitespace, commas and colons.
                _ => {
                    at += 1;
                    continue;
                }
            };
            let ix = self.nodes.len();
            let (mut label, mut item_start) = (String::new(), start);
            let mut hasher = DefaultHasher::new();
            if let Some(parent) = open.last() {
                let parent = &mut self.nodes[*parent];
                let is_member = key.is_some();
                match key.take() {
                    Some((name, key_start)) => (label, item_start) = (name, key_start),
                    None => label = parent.children.to_string(),
                }
                parent.children += 1;
                (parent.id, &label).hash(&mut hasher);
                if is_member {
                    let earlier = names[open.len() - 1].entry(hasher.finish()).or_default();
                    if *earlier > 0 {
                        earlier.hash(&mut hasher);
                    }
                    *earlier += 1;
                }
            }
            self.nodes.push(JsonNode {
                id: hasher.finish(),
                depth: open.len(),
                kind,
                label,
                children: 0,
                value: start..at,
                item: item_start..at,
                end: ix + 1,
            });
            if matches!(kind, JsonKind::Object | JsonKind::Array) {
                open.push(ix);
                names.push(HashMap::new());
            }
        }
    }
}

fn check(text: &str) -> Result<(), String> {
    serde_json::from_str::<IgnoredAny>(text)
        .map(drop)
        .map_err(|e| trf!("This is not valid JSON: {err}.", err = e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(text: &str) -> JsonTree {
        JsonTree::parse(text.into()).unwrap()
    }

    fn at(tree: &JsonTree, label: &str) -> usize {
        let found = tree.nodes.iter().position(|node| node.label == label);
        found.unwrap()
    }

    /// One line per node: depth, label and text.
    fn lines(tree: &JsonTree, closed: &HashSet<u64>) -> Vec<String> {
        let rows = tree.visible(closed).into_iter();
        rows.map(|ix| {
            let node = &tree.nodes[ix];
            format!("{} {} {}", node.depth, node.label, tree.source(ix))
        })
        .collect()
    }

    const DOC: &str = r#"{"a\"b": 1.10, "list":[true,{"x":null}, "}"] , "e":{}}"#;

    #[test]
    fn the_nodes_follow_the_text() {
        let tree = tree(DOC);
        assert_eq!(
            lines(&tree, &HashSet::new()),
            [
                format!("0  {DOC}"),
                "1 a\"b 1.10".into(),
                r#"1 list [true,{"x":null}, "}"]"#.into(),
                "2 0 true".into(),
                r#"2 1 {"x":null}"#.into(),
                "3 x null".into(),
                r#"2 2 "}""#.into(),
                "1 e {}".into(),
            ]
        );
        assert_eq!((tree.nodes[0].children, tree.nodes[2].children), (3, 3));
        for bad in ["", "{", "[1,]", "{\"a\":01}", "1 2"] {
            assert!(JsonTree::parse(bad.into()).is_err(), "{bad}");
        }
        assert_eq!(lines(&self::tree(" 7 "), &HashSet::new()), ["0  7"]);
    }

    #[test]
    fn closed_nodes_hide_what_is_inside_and_stay_closed_after_an_edit() {
        let before = tree(DOC);
        let closed = HashSet::from([before.nodes[at(&before, "list")].id]);
        assert_eq!(before.visible(&closed), [0, 1, 2, 7]);
        let after = tree(&before.remove(at(&before, "a\"b")));
        assert_eq!(after.visible(&closed), [0, 1, 6]);
    }

    #[test]
    fn members_with_the_same_name_are_different_nodes() {
        let doc = r#"{"a":{"x":1},"b":0,"a":{"x":2},"a":3}"#;
        let tree = tree(doc);
        let ids: HashSet<u64> = tree.nodes.iter().map(|node| node.id).collect();
        assert_eq!(ids.len(), tree.nodes.len());
        let (second, inside) = (4, 5);
        assert_eq!(tree.source(second), r#"{"x":2}"#);
        for ix in [second, inside, 1] {
            assert_eq!(tree.find(tree.nodes[ix].id), Some(ix));
        }
        assert_eq!(
            tree.visible(&HashSet::from([tree.nodes[second].id])),
            [0, 1, 2, 3, 4, 6]
        );
        // Its id does not count the members with other names.
        let after = self::tree(&tree.remove(3));
        assert_eq!(after.find(tree.nodes[second].id), Some(3));
        assert_eq!(after.find(tree.nodes[3].id), None);
    }

    #[test]
    fn the_open_node_is_not_searched_again() {
        let text = format!("[{}1]", r#"{"id":1,"name":"x"},"#.repeat(200_000));
        let tree = tree(&text);
        let last = tree.nodes.len() - 1;
        let start = std::time::Instant::now();
        for _ in 0..10_000 {
            assert_eq!(tree.find(tree.nodes[last].id), Some(last));
        }
        let time = start.elapsed();
        assert!(time < std::time::Duration::from_millis(500), "{time:?}");
    }

    #[test]
    fn an_edit_changes_only_its_part() {
        let tree = tree(DOC);
        assert_eq!(
            tree.replace(at(&tree, "x"), " 12345678901234567890123 ")
                .unwrap(),
            r#"{"a\"b": 1.10, "list":[true,{"x":12345678901234567890123}, "}"] , "e":{}}"#
        );
        assert!(tree.replace(1, "tru").is_err());
        assert_eq!(tree.replace(0, "[]").unwrap(), "[]");
    }

    #[test]
    fn a_removed_part_takes_one_comma_with_it() {
        let cases = [
            ("a\"b", r#"{"list":[true,{"x":null}, "}"] , "e":{}}"#),
            ("list", r#"{"a\"b": 1.10 , "e":{}}"#),
            ("e", r#"{"a\"b": 1.10, "list":[true,{"x":null}, "}"] }"#),
            ("x", r#"{"a\"b": 1.10, "list":[true,{}, "}"] , "e":{}}"#),
            ("0", r#"{"a\"b": 1.10, "list":[{"x":null}, "}"] , "e":{}}"#),
            ("2", r#"{"a\"b": 1.10, "list":[true,{"x":null}] , "e":{}}"#),
        ];
        let tree = tree(DOC);
        for (label, left) in cases {
            let removed = tree.remove(at(&tree, label));
            assert_eq!(removed, left, "{label}");
            assert!(JsonTree::parse(removed).is_ok());
        }
    }

    #[test]
    fn a_new_part_goes_last() {
        let tree = tree(DOC);
        let (list, empty) = (at(&tree, "list"), at(&tree, "e"));
        assert_eq!(
            tree.add(list, None, "2").unwrap(),
            r#"{"a\"b": 1.10, "list":[true,{"x":null}, "}",2] , "e":{}}"#
        );
        assert_eq!(
            tree.add(empty, Some("q\""), "[]").unwrap(),
            r#"{"a\"b": 1.10, "list":[true,{"x":null}, "}"] , "e":{"q\"":[]}}"#
        );
        assert!(tree.add(0, Some("list"), "1").is_err(), "the name exists");
        assert!(tree.add(0, None, "1").is_err(), "no name");
        assert!(tree.add(list, None, "x").is_err(), "not JSON");
    }

    #[test]
    fn a_large_document_is_read_at_once() {
        let text = format!("[{}1]", r#"{"id":1,"name":"x"},"#.repeat(200_000));
        assert_eq!(tree(&text).nodes.len(), 600_002);
        let same = format!("{{{}\"a\":1}}", r#""a":1,"#.repeat(200_000));
        assert_eq!(tree(&same).nodes.len(), 200_002);
        // `serde_json` stops at 128 levels.
        let deep = "[".repeat(127) + &"]".repeat(127);
        assert_eq!(tree(&deep).nodes.len(), 127);
    }
}
