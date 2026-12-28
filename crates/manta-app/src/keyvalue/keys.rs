//! The loaded keys of one scan, shown as a tree or a flat list.

use crate::i18n::tr;
use crate::trf;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use manta_core::keyvalue::{KvBytes, KvKeyInfo, KvScanPage};

use super::format_ttl;
use crate::db_tree::NavKey;
use crate::grid::thousands;
use crate::usage_state::format_compact_tokens;

pub const MAX_LOADED_KEYS: usize = 100_000;
/// Building and dropping the tree recurse once per level, and a stack overflow aborts the app.
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum KeyRow {
    Folder {
        path: String,
        label: String,
        depth: usize,
        count: usize,
        partial: bool,
        open: bool,
    },
    Key {
        /// The TTL may be an older one: [`KeyList::ttl_at`] has the newest.
        info: KvKeyInfo,
        label: String,
        depth: usize,
    },
}

/// Names a row across changes of the list.
#[derive(Debug, Clone, PartialEq)]
pub enum RowId {
    Folder(String),
    Key(KvBytes),
}

impl KeyRow {
    pub fn id(&self) -> RowId {
        match self {
            Self::Folder { path, .. } => RowId::Folder(path.clone()),
            Self::Key { info, .. } => RowId::Key(info.key.clone()),
        }
    }

    pub fn is(&self, id: &RowId) -> bool {
        match (self, id) {
            (Self::Folder { path, .. }, RowId::Folder(id)) => path == id,
            (Self::Key { info, .. }, RowId::Key(id)) => info.key == *id,
            (Self::Folder { .. }, RowId::Key(_)) | (Self::Key { .. }, RowId::Folder(_)) => false,
        }
    }

    pub fn depth(&self) -> usize {
        match self {
            Self::Folder { depth, .. } | Self::Key { depth, .. } => *depth,
        }
    }
}

/// What an arrow key does.
#[derive(Debug, Clone, PartialEq)]
pub enum RowNav {
    /// Go to this row.
    Select(usize),
    /// Open or close this folder.
    Toggle(String),
    Stay,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyTtl {
    Persistent,
    /// Milliseconds.
    Remaining(u64),
    Expired,
}

impl KeyTtl {
    pub fn text(self) -> String {
        match self {
            Self::Persistent => format_ttl(None),
            Self::Remaining(ms) => format_ttl(Some(ms)),
            Self::Expired => tr("expired").into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScanStatus {
    pub loaded: usize,
    pub examined: u64,
    pub total: u64,
    pub complete: bool,
    pub at_cap: bool,
}

impl ScanStatus {
    /// How many keys the next page should bring, or `None` when `goal` keys are loaded or no more
    /// can be.
    pub fn next_target(&self, goal: usize) -> Option<usize> {
        let missing = goal.min(MAX_LOADED_KEYS).saturating_sub(self.loaded);
        (missing > 0 && !self.complete && !self.at_cap).then_some(missing)
    }

    pub fn footer(&self) -> String {
        let examined = format_compact_tokens(self.examined.max(self.loaded as u64));
        let scanned = match (self.complete, self.total) {
            // The server may refuse to say how many keys it has.
            (_, 0) => examined,
            (true, total) => format_compact_tokens(total),
            (false, total) => format!("{examined}/{}", format_compact_tokens(total)),
        };
        match self.loaded {
            1 => trf!("1 key · {scanned} scanned", scanned = scanned),
            loaded => trf!(
                "{count} keys · {scanned} scanned",
                count = thousands(loaded as u64),
                scanned = scanned,
            ),
        }
    }
}

/// What is left of a TTL that was `ttl_ms` at the time `loaded`.
pub(super) fn ttl_left(ttl_ms: Option<u64>, loaded: Instant, now: Instant) -> KeyTtl {
    let Some(ttl) = ttl_ms else {
        return KeyTtl::Persistent;
    };
    let elapsed = now.saturating_duration_since(loaded).as_millis();
    match ttl.saturating_sub(u64::try_from(elapsed).unwrap_or(u64::MAX)) {
        0 => KeyTtl::Expired,
        left => KeyTtl::Remaining(left),
    }
}

/// A folder while the tree is built.
#[derive(Default)]
struct Node<'a> {
    folders: BTreeMap<&'a str, Node<'a>>,
    /// Each key with its last segment, or `None` to label it with its whole name.
    keys: Vec<(&'a KvKeyInfo, Option<&'a str>)>,
    count: usize,
}

fn text_label(text: &str) -> String {
    KvBytes(text.into()).display()
}

pub struct KeyList {
    separator: String,
    pattern: String,
    generation: u64,
    /// Each key with the time its TTL counts from.
    keys: BTreeMap<KvBytes, (KvKeyInfo, Instant)>,
    /// Folders that differ from how the pattern starts them.
    toggled: HashSet<String>,
    examined: u64,
    total: u64,
    last_page: bool,
    cut: bool,
    /// The rows of the last `rows` call, with its `tree` argument.
    cache: Option<(bool, Arc<Vec<KeyRow>>)>,
}

impl KeyList {
    pub fn new(separator: String) -> Self {
        Self {
            separator,
            pattern: String::new(),
            generation: 0,
            keys: BTreeMap::new(),
            toggled: HashSet::new(),
            examined: 0,
            total: 0,
            last_page: false,
            cut: false,
            cache: None,
        }
    }

    pub fn separator(&self) -> &str {
        &self.separator
    }

    /// Splits the loaded keys into other folders.
    pub fn set_separator(&mut self, separator: &str) {
        if separator != self.separator {
            self.separator = separator.into();
            self.toggled.clear();
            self.cache = None;
        }
    }

    /// Starts a scan. The same pattern again is a refresh, which keeps the toggled folders.
    pub fn begin(&mut self, pattern: &str) -> u64 {
        if pattern != self.pattern {
            self.pattern = pattern.into();
            self.toggled.clear();
        }
        self.keys.clear();
        (self.examined, self.total) = (0, 0);
        (self.last_page, self.cut) = (false, false);
        self.cache = None;
        self.generation += 1;
        self.generation
    }

    /// Returns `false` for a page of an earlier scan.
    pub fn push(&mut self, generation: u64, page: KvScanPage, now: Instant) -> bool {
        if generation != self.generation {
            return false;
        }
        for info in page.keys {
            if self.keys.len() >= MAX_LOADED_KEYS && !self.keys.contains_key(&info.key) {
                self.cut = true;
                continue;
            }
            self.keys.insert(info.key.clone(), (info, now));
        }
        self.examined = self.examined.saturating_add(page.examined);
        self.total = page.total_keys;
        self.last_page = page.next_cursor.is_none();
        self.cache = None;
        true
    }

    pub fn rows(&mut self, tree: bool) -> Arc<Vec<KeyRow>> {
        if let Some((cached, rows)) = &self.cache
            && *cached == tree
        {
            return rows.clone();
        }
        let mut root = Node::default();
        for (info, _) in self.keys.values() {
            match info.key.as_utf8() {
                Some(name) if tree && !self.separator.is_empty() => {
                    let mut node = &mut root;
                    let mut rest = name;
                    for _ in 0..MAX_DEPTH {
                        let Some((folder, after)) = rest.split_once(&self.separator) else {
                            break;
                        };
                        node = node.folders.entry(folder).or_default();
                        node.count += 1;
                        rest = after;
                    }
                    node.keys.push((info, (!rest.is_empty()).then_some(rest)));
                }
                _ => root.keys.push((info, None)),
            }
        }
        let mut rows = Vec::new();
        self.emit(&root, "", 0, &mut rows);
        let rows = Arc::new(rows);
        self.cache = Some((tree, rows.clone()));
        rows
    }

    fn emit(&self, node: &Node, parent: &str, depth: usize, rows: &mut Vec<KeyRow>) {
        for (name, folder) in &node.folders {
            let path = match depth {
                0 => name.to_string(),
                _ => format!("{parent}{}{name}", self.separator),
            };
            // Search results start open, so that they are visible.
            let open = (self.pattern != "*") != self.toggled.contains(&path);
            rows.push(KeyRow::Folder {
                path: path.clone(),
                label: text_label(name),
                depth,
                count: folder.count,
                partial: !self.status().complete,
                open,
            });
            if open {
                self.emit(folder, &path, depth + 1, rows);
            }
        }
        rows.extend(node.keys.iter().map(|&(info, name)| KeyRow::Key {
            info: info.clone(),
            label: name.map_or_else(|| info.key.display(), text_label),
            depth,
        }));
    }

    pub fn toggle(&mut self, folder: &str) {
        if !self.toggled.remove(folder) {
            self.toggled.insert(folder.into());
        }
        self.cache = None;
    }

    /// What `key` does with the cursor on the row `cursor`, in the `rows` that this list gave.
    /// A cursor in a closed folder, or on a key that is not loaded, starts at its folder.
    pub fn navigate(&self, rows: &[KeyRow], cursor: Option<&RowId>, key: NavKey) -> RowNav {
        let shown = cursor.and_then(|id| rows.iter().position(|row| row.is(id)));
        let Some(at) = shown.or_else(|| self.folder_around(rows, cursor?)) else {
            return match key {
                NavKey::Down if !rows.is_empty() => RowNav::Select(0),
                _ => RowNav::Stay,
            };
        };
        if shown.is_none() && matches!(key, NavKey::Up | NavKey::Left) {
            return RowNav::Select(at);
        }
        let row = &rows[at];
        match (key, row) {
            (NavKey::Up, _) if at > 0 => RowNav::Select(at - 1),
            (NavKey::Down, _) if at + 1 < rows.len() => RowNav::Select(at + 1),
            (
                NavKey::Left,
                KeyRow::Folder {
                    path, open: true, ..
                },
            )
            | (
                NavKey::Right,
                KeyRow::Folder {
                    path, open: false, ..
                },
            ) => RowNav::Toggle(path.clone()),
            (NavKey::Right, KeyRow::Folder { .. }) => RowNav::Select(at + 1),
            (NavKey::Left, _) => rows[..at]
                .iter()
                .rposition(|above| above.depth() < row.depth())
                .map_or(RowNav::Stay, RowNav::Select),
            (NavKey::Up | NavKey::Down | NavKey::Right, _) => RowNav::Stay,
        }
    }

    /// The deepest folder in `rows` that `id` belongs to.
    fn folder_around(&self, rows: &[KeyRow], id: &RowId) -> Option<usize> {
        let name = match id {
            RowId::Folder(path) => path.as_str(),
            RowId::Key(key) => key.as_utf8()?,
        };
        let in_folder = |path: &str| {
            name.strip_prefix(path)
                .is_some_and(|rest| rest.starts_with(&self.separator))
        };
        rows.iter()
            .rposition(|row| matches!(row, KeyRow::Folder { path, .. } if in_folder(path)))
    }

    pub fn names(&self) -> impl Iterator<Item = &KvBytes> {
        self.keys.keys()
    }

    pub fn get(&self, key: &KvBytes) -> Option<&KvKeyInfo> {
        self.keys.get(key).map(|(info, _)| info)
    }

    /// Takes the newer type and TTL of a key. A key that is not in the list is not added. Returns
    /// whether `rows` changed.
    pub fn update(&mut self, info: KvKeyInfo, now: Instant) -> bool {
        let Some(loaded) = self.keys.get_mut(&info.key) else {
            return false;
        };
        let same_type = loaded.0.kv_type == info.kv_type;
        *loaded = (info, now);
        if !same_type {
            self.cache = None;
        }
        !same_type
    }

    /// Adds a key that the user has made, also one that the pattern does not match, and opens its
    /// folders.
    pub fn add(&mut self, info: KvKeyInfo, now: Instant) {
        if let Some(name) = info.key.as_utf8().filter(|_| !self.separator.is_empty()) {
            for (end, _) in name.match_indices(&self.separator).take(MAX_DEPTH) {
                let folder = &name[..end];
                if self.pattern != "*" {
                    self.toggled.remove(folder);
                } else if !self.toggled.contains(folder) {
                    self.toggled.insert(folder.into());
                }
            }
        }
        self.keys.insert(info.key.clone(), (info, now));
        if self.total > 0 {
            self.total = self.total.max(self.keys.len() as u64);
        }
        self.cache = None;
    }

    /// A key that is not in the list counts as persistent.
    pub fn ttl_at(&self, key: &KvBytes, now: Instant) -> KeyTtl {
        match self.keys.get(key) {
            Some((info, loaded)) => ttl_left(info.ttl_ms, *loaded, now),
            None => KeyTtl::Persistent,
        }
    }

    pub fn remove(&mut self, key: &KvBytes) {
        if self.keys.remove(key).is_some() {
            self.cache = None;
        }
    }

    pub fn status(&self) -> ScanStatus {
        ScanStatus {
            loaded: self.keys.len(),
            // `SCAN` counts are estimates, so their sum can pass the number of keys.
            examined: match self.total {
                0 => self.examined,
                total => self.examined.min(total),
            },
            total: self.total,
            complete: self.last_page && !self.cut,
            at_cap: self.cut || self.keys.len() >= MAX_LOADED_KEYS,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use manta_core::keyvalue::{KvBytes, KvKeyInfo, KvScanPage, KvType};

    use super::*;

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.as_bytes().to_vec())
    }

    fn info(key: KvBytes, ttl_ms: Option<u64>) -> KvKeyInfo {
        KvKeyInfo {
            key,
            kv_type: KvType::String,
            ttl_ms,
        }
    }

    fn page(names: &[&str], next: Option<&str>) -> KvScanPage {
        KvScanPage {
            keys: names.iter().map(|n| info(bytes(n), None)).collect(),
            next_cursor: next.map(String::from),
            examined: names.len() as u64,
            total_keys: 1_000_000,
            restart: false,
        }
    }

    fn loaded(pattern: &str, names: &[&str]) -> KeyList {
        let mut list = KeyList::new(":".into());
        let generation = list.begin(pattern);
        assert!(list.push(generation, page(names, None), Instant::now()));
        list
    }

    /// One line per row, indented by depth. A folder is `+label count` or `-label count`.
    fn shown(list: &mut KeyList, tree: bool) -> Vec<String> {
        list.rows(tree)
            .iter()
            .map(|row| match row {
                KeyRow::Folder {
                    label,
                    depth,
                    count,
                    open,
                    ..
                } => {
                    let mark = if *open { '-' } else { '+' };
                    format!("{}{mark}{label} {count}", "  ".repeat(*depth))
                }
                KeyRow::Key { label, depth, .. } => format!("{}{label}", "  ".repeat(*depth)),
            })
            .collect()
    }

    fn partial(list: &mut KeyList) -> bool {
        list.rows(true)
            .iter()
            .any(|row| matches!(row, KeyRow::Folder { partial: true, .. }))
    }

    #[test]
    fn stale_page_is_dropped() {
        let mut list = KeyList::new(":".into());
        let first = list.begin("a*");
        let second = list.begin("b*");
        assert_ne!(first, second);
        assert!(!list.push(first, page(&["a"], None), Instant::now()));
        assert!(list.rows(true).is_empty());
        assert_eq!(list.status(), ScanStatus::default());
    }

    #[test]
    fn keys_are_deduplicated_across_pages() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        list.push(
            generation,
            page(&["a", "b", "a"], Some("1")),
            Instant::now(),
        );
        list.push(generation, page(&["b", "c"], None), Instant::now());
        assert_eq!(shown(&mut list, false), ["a", "b", "c"]);
        let status = ScanStatus {
            loaded: 3,
            examined: 5,
            total: 1_000_000,
            complete: true,
            at_cap: false,
        };
        assert_eq!(list.status(), status);
    }

    #[test]
    fn examined_never_passes_the_total() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let mut small = page(&["a", "b"], Some("1"));
        small.total_keys = 3;
        list.push(generation, small.clone(), Instant::now());
        list.push(generation, small, Instant::now());
        assert_eq!(list.status().examined, 3);
    }

    #[test]
    fn tree_groups_by_separator() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("user*");
        list.push(
            generation,
            page(&["user:2", "a", "user:1", "user:"], Some("7")),
            Instant::now(),
        );
        assert_eq!(
            shown(&mut list, true),
            ["-user 3", "  user:", "  1", "  2", "a"]
        );
        assert!(partial(&mut list));
        list.push(generation, page(&[], None), Instant::now());
        assert!(!partial(&mut list));
        assert_eq!(shown(&mut list, false), ["a", "user:", "user:1", "user:2"]);
    }

    #[test]
    fn folders_come_first_and_sort_by_their_name() {
        // As whole keys, `a-b:x` sorts before `a:x`.
        let mut list = loaded("*", &["a-b:x", "a:x", "0"]);
        assert_eq!(shown(&mut list, true), ["+a 1", "+a-b 1", "0"]);
    }

    #[test]
    fn an_added_key_is_visible_in_its_folders() {
        for (pattern, open) in [("*", false), ("a*", true)] {
            let mut list = loaded(pattern, &["a:b:1", "x:1"]);
            if open {
                list.toggle("a");
                list.toggle("a:b");
            }
            assert_eq!(shown(&mut list, true)[0], "+a 1");
            list.add(info(bytes("a:b:2"), None), Instant::now());
            let rows = shown(&mut list, true);
            assert_eq!(rows[..4], ["-a 2", "  -b 2", "    1", "    2"]);
            // Again, for a folder that is open.
            list.add(info(bytes("a:b:3"), None), Instant::now());
            assert_eq!(shown(&mut list, true)[..2], ["-a 3", "  -b 3"]);
        }
        // Also names that have no folder, or an empty one.
        let mut list = loaded("*", &[]);
        for name in ["plain", ":x"] {
            list.add(info(bytes(name), None), Instant::now());
        }
        list.add(info(KvBytes(vec![0xff]), None), Instant::now());
        assert_eq!(shown(&mut list, true), ["- 1", "  x", "plain", r#""\xff""#]);
    }

    #[test]
    fn the_footer_never_shows_more_keys_than_were_scanned() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let mut all = page(&["a", "b"], None);
        all.total_keys = 2;
        list.push(generation, all, Instant::now());
        list.add(info(bytes("c"), None), Instant::now());
        assert_eq!(list.status().footer(), "3 keys · 3 scanned");
        assert!(list.status().complete);
    }

    #[test]
    fn a_key_and_a_folder_can_share_a_name() {
        let mut list = loaded("*", &["user", "user:1"]);
        assert_eq!(shown(&mut list, true), ["+user 1", "user"]);
    }

    #[test]
    fn folders_nest() {
        let mut list = loaded("user*", &["user:1:name", "user:1:mail"]);
        assert_eq!(
            shown(&mut list, true),
            ["-user 2", "  -1 2", "    mail", "    name"]
        );
        list.toggle("user:1");
        assert_eq!(shown(&mut list, true), ["-user 2", "  +1 2"]);
    }

    #[test]
    fn the_folders_follow_a_new_separator() {
        let mut list = loaded("*", &["a:b/c", "a:d"]);
        list.toggle("a");
        assert_eq!(shown(&mut list, true), ["-a 2", "  b/c", "  d"]);
        list.set_separator(":");
        assert_eq!(shown(&mut list, true), ["-a 2", "  b/c", "  d"], "the same one");
        list.set_separator("/");
        assert_eq!(shown(&mut list, true), ["+a:b 1", "a:d"]);
        list.set_separator("");
        assert_eq!(shown(&mut list, true), ["a:b/c", "a:d"]);
    }

    #[test]
    fn a_longer_separator_and_no_separator() {
        let mut list = KeyList::new("::".into());
        let generation = list.begin("a*");
        list.push(generation, page(&["a::b:c"], None), Instant::now());
        assert_eq!(shown(&mut list, true), ["-a 1", "  b:c"]);
        let mut list = KeyList::new(String::new());
        let generation = list.begin("a*");
        list.push(generation, page(&["a:b"], None), Instant::now());
        assert_eq!(shown(&mut list, true), ["a:b"]);
    }

    #[test]
    fn the_tree_stops_splitting_at_the_depth_limit() {
        let at = format!("{}leaf", "a:".repeat(MAX_DEPTH));
        let past = format!("{}b:leaf", "a:".repeat(MAX_DEPTH));
        let rows = loaded("a*", &[&at, &past]).rows(true);
        assert_eq!(rows.len(), MAX_DEPTH + 2);
        let labels: Vec<(&str, usize)> = rows[MAX_DEPTH..]
            .iter()
            .map(|row| match row {
                KeyRow::Key { label, depth, .. } => (label.as_str(), *depth),
                KeyRow::Folder { path, .. } => panic!("folder {path}"),
            })
            .collect();
        assert_eq!(labels, [("b:leaf", MAX_DEPTH), ("leaf", MAX_DEPTH)]);
    }

    #[test]
    fn a_key_with_very_many_separators_does_not_overflow_the_stack() {
        let deep = "a:".repeat(100_000);
        let names = [deep.as_str(), "a:b", "c"];
        assert_eq!(shown(&mut loaded("*", &names), true), ["+a 2", "c"]);
        let rows = loaded("a*", &names).rows(true);
        // The folders, the three keys.
        assert_eq!(rows.len(), MAX_DEPTH + 3);
    }

    #[test]
    fn a_repeated_key_takes_the_newer_ttl() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let now = Instant::now();
        for (ttl, at) in [(5_000, now), (9_000, now + Duration::from_millis(1_000))] {
            let mut repeated = page(&[], Some("1"));
            repeated.keys.push(info(bytes("k"), Some(ttl)));
            list.push(generation, repeated, at);
        }
        let later = now + Duration::from_millis(2_000);
        assert_eq!(list.ttl_at(&bytes("k"), later), KeyTtl::Remaining(8_000));
    }

    #[test]
    fn binary_keys_get_a_flat_row() {
        let binary = KvBytes(b"user:\xff".to_vec());
        let mut list = loaded("user*", &["user:1", "z\n:1"]);
        let generation = list.begin("user*");
        let mut with_binary = page(&["user:1", "z\n:1"], None);
        with_binary.keys.push(info(binary.clone(), None));
        list.push(generation, with_binary, Instant::now());
        assert_eq!(
            shown(&mut list, true),
            ["-user 1", "  1", r#"-"z\x0a" 1"#, "  1", r#""user:\xff""#]
        );
    }

    #[test]
    fn list_stops_at_the_cap() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let names: Vec<String> = (0..MAX_LOADED_KEYS - 1).map(|i| format!("k{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        list.push(generation, page(&names, Some("1")), Instant::now());
        assert!(!list.status().at_cap);
        list.push(generation, page(&["k0", "x", "y"], None), Instant::now());
        let status = list.status();
        assert_eq!(status.loaded, MAX_LOADED_KEYS);
        assert!(status.at_cap && !status.complete);
        // A later last page does not bring back what was cut.
        list.push(generation, page(&["k1"], None), Instant::now());
        assert!(!list.status().complete);
        // Keys are still missing after one is removed.
        list.remove(&bytes("k1"));
        assert!(list.status().at_cap && !list.status().complete);
        let generation = list.begin("*");
        assert_eq!(list.status(), ScanStatus::default());
        list.push(generation, page(&["a"], None), Instant::now());
        assert!(list.status().complete && !list.status().at_cap);
    }

    #[test]
    fn exactly_the_cap_is_complete() {
        let names: Vec<String> = (0..MAX_LOADED_KEYS).map(|i| format!("k{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let list = loaded("*", &names);
        assert!(list.status().at_cap && list.status().complete);
    }

    #[test]
    fn folders_start_open_for_a_search() {
        assert_eq!(shown(&mut loaded("*", &["a:1"]), true), ["+a 1"]);
        assert_eq!(shown(&mut loaded("a*", &["a:1"]), true), ["-a 1", "  1"]);
    }

    #[test]
    fn refresh_keeps_toggled_folders() {
        let mut list = loaded("*", &["a:1"]);
        list.toggle("a");
        let generation = list.begin("*");
        list.push(generation, page(&["a:1"], None), Instant::now());
        assert_eq!(shown(&mut list, true), ["-a 1", "  1"]);
        list.toggle("a");
        assert_eq!(shown(&mut list, true), ["+a 1"]);
        list.toggle("a");
        let generation = list.begin("a*");
        list.push(generation, page(&["a:1"], None), Instant::now());
        assert_eq!(shown(&mut list, true), ["-a 1", "  1"]);
    }

    #[test]
    fn rows_are_shared_until_something_changes() {
        let mut list = loaded("a*", &["a:1", "a:2"]);
        let mut last = list.rows(true);
        assert!(Arc::ptr_eq(&last, &list.rows(true)));
        let mut changed = |list: &mut KeyList, tree: bool| {
            let next = list.rows(tree);
            assert!(!Arc::ptr_eq(&last, &next));
            last = next;
        };
        changed(&mut list, false);
        changed(&mut list, true);
        list.toggle("a");
        changed(&mut list, true);
        list.remove(&bytes("a:1"));
        changed(&mut list, true);
        assert_eq!(list.status().loaded, 1);
        let generation = list.begin("a*");
        changed(&mut list, true);
        list.push(generation, page(&["a:3"], None), Instant::now());
        changed(&mut list, true);
    }

    #[test]
    fn ttl_counts_down_from_the_push() {
        let mut list = KeyList::new(":".into());
        let generation = list.begin("*");
        let now = Instant::now();
        let mut ttls = page(&["forever"], None);
        ttls.keys.push(info(bytes("short"), Some(5_000)));
        list.push(generation, ttls, now);
        let later = |ms| now + Duration::from_millis(ms);
        assert_eq!(
            list.ttl_at(&bytes("forever"), later(9_000)),
            KeyTtl::Persistent
        );
        assert_eq!(
            list.ttl_at(&bytes("short"), later(2_000)),
            KeyTtl::Remaining(3_000)
        );
        assert_eq!(list.ttl_at(&bytes("short"), later(5_000)), KeyTtl::Expired);
        assert_eq!(list.ttl_at(&bytes("short"), later(9_000)), KeyTtl::Expired);
        assert_eq!(list.rows(false).len(), 2);
    }

    #[test]
    fn a_scan_goes_on_until_its_goal_the_end_or_the_cap() {
        let status = ScanStatus {
            loaded: 120,
            ..Default::default()
        };
        let cases = [
            (ScanStatus::default(), 500, Some(500)),
            (status, 500, Some(380)),
            (status, 120, None),
            (status, usize::MAX, Some(MAX_LOADED_KEYS - 120)),
            (
                ScanStatus {
                    complete: true,
                    ..status
                },
                500,
                None,
            ),
            (
                ScanStatus {
                    at_cap: true,
                    ..status
                },
                500,
                None,
            ),
        ];
        for (status, goal, target) in cases {
            assert_eq!(status.next_target(goal), target, "{status:?} to {goal}");
        }
    }

    #[test]
    fn footer_examples() {
        let status = |loaded, examined, total, complete| ScanStatus {
            loaded,
            examined,
            total,
            complete,
            at_cap: false,
        };
        for (status, text) in [
            (
                status(1_504, 40_000, 1_200_000, false),
                "1,504 keys · 40k/1.2M scanned",
            ),
            (status(1, 500, 0, false), "1 key · 500 scanned"),
            // `SCAN` may return a few more keys than it was asked to look at.
            (
                status(501, 500, 9_000, false),
                "501 keys · 501/9.0k scanned",
            ),
            // The counts of `SCAN` are estimates: a complete scan saw every key.
            (
                status(2_000, 990_000, 1_000_000, true),
                "2,000 keys · 1.0M scanned",
            ),
            (status(7, 500, 0, true), "7 keys · 500 scanned"),
            (status(0, 0, 0, true), "0 keys · 0 scanned"),
        ] {
            assert_eq!(status.footer(), text);
        }
    }

    /// Walks from `cursor` with `keys` and returns the label of each row it selects, `+label` or
    /// `-label` for each folder it opens or closes, and `.` where nothing happens.
    fn walk(list: &mut KeyList, mut cursor: Option<RowId>, keys: &[NavKey]) -> Vec<String> {
        let mut steps = Vec::new();
        for &key in keys {
            let rows = list.rows(true);
            steps.push(match list.navigate(&rows, cursor.as_ref(), key) {
                RowNav::Select(ix) => {
                    cursor = Some(rows[ix].id());
                    match &rows[ix] {
                        KeyRow::Folder { label, .. } | KeyRow::Key { label, .. } => label.clone(),
                    }
                }
                RowNav::Toggle(path) => {
                    let open = rows.iter().any(
                        |r| matches!(r, KeyRow::Folder { path: p, open: true, .. } if *p == path),
                    );
                    list.toggle(&path);
                    format!("{}{path}", if open { '-' } else { '+' })
                }
                RowNav::Stay => ".".into(),
            });
        }
        steps
    }

    #[test]
    fn arrows_walk_the_tree() {
        use NavKey::*;
        let mut list = loaded("*", &["a:b:1", "a:2", "c"]);
        assert_eq!(
            walk(
                &mut list,
                None,
                &[Up, Down, Right, Right, Right, Right, Down, Down, Down]
            ),
            [".", "a", "+a", "b", "+a:b", "1", "2", "c", "."]
        );
        let c = Some(RowId::Key(bytes("c")));
        assert_eq!(
            walk(
                &mut list,
                c,
                &[Right, Left, Up, Up, Left, Left, Left, Left, Left, Up]
            ),
            [".", ".", "2", "1", "b", "-a:b", "a", "-a", ".", "."]
        );
    }

    #[test]
    fn arrows_start_at_the_folder_of_a_hidden_key() {
        use NavKey::*;
        let mut list = loaded("*", &["a:b:1", "a:b:2", "ab:3", "c"]);
        // `a:b:9` is not loaded, but its folder is there.
        for key in ["a:b:1", "a:b:9"] {
            let hidden = || Some(RowId::Key(bytes(key)));
            for (press, step) in [(Up, "a"), (Left, "a"), (Down, "ab"), (Right, "+a")] {
                assert_eq!(
                    walk(&mut list, hidden(), &[press]),
                    [step],
                    "{key} {press:?}"
                );
            }
            // One level of its folders is open now.
            assert_eq!(walk(&mut list, hidden(), &[Up]), ["b"]);
            list.toggle("a");
        }
        let folder = Some(RowId::Folder("a:b".into()));
        assert_eq!(walk(&mut list, folder, &[Down]), ["ab"]);
        for missing in [bytes("x"), KvBytes(b"a:\xff".to_vec())] {
            let missing = || Some(RowId::Key(missing.clone()));
            assert_eq!(walk(&mut list, missing(), &[Up]), ["."]);
            assert_eq!(walk(&mut list, missing(), &[Down]), ["a"]);
        }
    }

    #[test]
    fn a_folder_and_a_key_with_one_name_are_two_rows() {
        let mut list = loaded("*", &["user", "user:1"]);
        let key = Some(RowId::Key(bytes("user")));
        assert_eq!(
            walk(&mut list, key, &[NavKey::Up, NavKey::Up]),
            ["user", "."]
        );
    }

    #[test]
    fn get_finds_loaded_keys() {
        let list = loaded("*", &["a"]);
        assert_eq!(list.get(&bytes("a")), Some(&info(bytes("a"), None)));
        assert_eq!(list.get(&bytes("b")), None);
    }

    #[test]
    #[ignore = "timing: run with cargo test --release"]
    fn rows_for_100k_keys_is_fast() {
        type Name = fn(usize) -> String;
        let shapes: [(&str, Name); 2] = [
            ("50 folders", |i| format!("ns{}:user:{i}", i % 50)),
            // The worst case: one folder for every key.
            ("100k folders", |i| format!("app:user:{i}:profile")),
        ];
        for (shape, name) in shapes {
            let pages: Vec<KvScanPage> = (0..MAX_LOADED_KEYS)
                .collect::<Vec<_>>()
                .chunks(500)
                .map(|chunk| {
                    let names: Vec<String> = chunk.iter().map(|&i| name(i)).collect();
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    page(&names, Some("1"))
                })
                .collect();
            let mut list = KeyList::new(":".into());
            let generation = list.begin("a*");
            let (last, first) = pages.split_last().unwrap();
            for page in first {
                list.push(generation, page.clone(), Instant::now());
            }
            list.rows(true);
            let start = Instant::now();
            list.push(generation, last.clone(), Instant::now());
            let pushed = start.elapsed();
            let rows = list.rows(true).len();
            let both = start.elapsed();
            // The fastest of five: a busy machine only makes a run slower.
            let build = (0..5)
                .map(|_| {
                    list.toggle("app");
                    list.toggle("app");
                    let start = Instant::now();
                    list.rows(true);
                    start.elapsed()
                })
                .min()
                .unwrap();
            println!(
                "{shape}: {rows} rows, push {pushed:?}, push + rows {both:?}, build {build:?}"
            );
            assert!(build < Duration::from_millis(100), "{shape}: {build:?}");
        }
    }

    #[test]
    fn one_key_is_brought_up_to_date() {
        let start = Instant::now();
        let mut list = loaded("*", &["a", "b"]);
        let changed = KvKeyInfo {
            kv_type: KvType::Hash,
            ..info(bytes("a"), Some(5_000))
        };
        list.update(changed.clone(), start);
        assert_eq!(list.get(&bytes("a")), Some(&changed));
        assert_eq!(list.ttl_at(&bytes("a"), start), KeyTtl::Remaining(5_000));
        assert!(
            list.rows(true)
                .iter()
                .any(|row| matches!(row, KeyRow::Key { info, .. } if *info == changed))
        );
        // A key that the search did not find is not added.
        assert!(!list.update(info(bytes("c"), None), start));
        assert_eq!(shown(&mut list, true), ["a", "b"]);
    }

    #[test]
    fn a_newer_ttl_does_not_rebuild_the_rows() {
        let start = Instant::now();
        let mut list = loaded("*", &["a", "b"]);
        let rows = list.rows(true);
        for ttl_ms in [None, Some(5_000), Some(4_000)] {
            assert!(!list.update(info(bytes("a"), ttl_ms), start));
            assert!(Arc::ptr_eq(&list.rows(true), &rows));
        }
        assert_eq!(list.ttl_at(&bytes("a"), start), KeyTtl::Remaining(4_000));
        let hash = KvKeyInfo {
            kv_type: KvType::Hash,
            ..info(bytes("a"), None)
        };
        assert!(list.update(hash, start));
        assert!(!Arc::ptr_eq(&list.rows(true), &rows));
    }
}
