//! GPUI-free models of the key-value screen.

use crate::i18n::{fill, mark, tr};
use crate::trf;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use manta_core::connection::{ConnectionConfig, EnvTag};
use manta_core::driver::{DriverAdapter, QueryResult, Value};
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvScanRequest, KvType, MAYBE_SAVED, deleted_despite,
};
use manta_core::{MantaError, Result};
use manta_drivers::manager::ConnectionManager;

use crate::connection_edit::classify_change;
use crate::grid::thousands;
use crate::history::Outcome;

pub mod action;
pub mod backup;
pub mod dialogs;
pub mod json_tree;
pub mod keys;
pub mod scan;
pub mod staged;
pub mod value;

/// The driver for what the user asked for on `edited`. One that was opened with other settings
/// leads to another server: something changed the saved connection and the app did not notice.
pub async fn driver_for(
    manager: &ConnectionManager,
    edited: &ConnectionConfig,
) -> std::result::Result<Arc<dyn DriverAdapter>, String> {
    let opened = manager.driver_and_settings(&edited.id).await;
    let (driver, settings) = opened.map_err(|e| e.to_string())?;
    if classify_change(&settings, edited, false).details {
        manager.retire(&edited.id);
        return Err(tr("The connection was open with other settings, so nothing was sent. It is \
                    closed now. Refresh, then try again.")
            .into());
    }
    Ok(driver)
}

/// The type as the user reads it.
pub fn type_name(kv_type: &KvType) -> &str {
    match kv_type {
        KvType::Json => "json",
        other => other.as_redis(),
    }
}

/// What a box with one line drops from its text.
pub(crate) const DROPPED_BY_INPUT: [char; 3] = ['\n', '\r', '\t'];

/// `pattern` as the search box and the tab title show it: quoted like a key in the list if it has
/// a character that the box drops.
pub fn shown_pattern(pattern: &str) -> String {
    if pattern.contains(DROPPED_BY_INPUT) {
        KvBytes(pattern.into()).display()
    } else {
        pattern.into()
    }
}

/// The pattern that [`shown_pattern`] had to quote to get `text`. Other text in quotes is `None`.
fn quoted_pattern(text: &str) -> Option<String> {
    let pattern = String::from_utf8(KvBytes::parse_display(text).ok()?.0).ok()?;
    (pattern.contains(DROPPED_BY_INPUT) && shown_pattern(&pattern) == text).then_some(pattern)
}

/// The text of the search box for `pattern`, which [`search_pattern`] reads back. An empty box
/// searches `*`, so typing into it does not add to the `*`.
pub fn search_text(pattern: &str) -> String {
    if pattern == "*" {
        String::new()
    } else {
        shown_pattern(pattern)
    }
}

/// The `SCAN` pattern for what the user typed. Text without a glob matches anywhere in a name.
pub fn search_pattern(input: &str) -> String {
    if let Some(pattern) = quoted_pattern(input) {
        pattern
    } else if input.is_empty() {
        "*".into()
    } else if input.contains(['*', '?', '[']) {
        input.into()
    } else {
        format!("*{}*", input.replace('\\', r"\\"))
    }
}

/// The pattern of every key in a folder of the tree.
pub fn folder_pattern(path: &str, separator: &str) -> String {
    let mut pattern = String::new();
    for c in path.chars().chain(separator.chars()) {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern + "*"
}

/// Whether `pattern` is another way to write `*`. To delete all keys is a flush.
pub fn matches_all(pattern: &str) -> bool {
    pattern.bytes().all(|byte| byte == b'*')
}

/// A delete of every key that matches `pattern`, as its dialog shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternDelete {
    pub pattern: String,
    pub database: String,
    pub env: EnvTag,
}

impl PatternDelete {
    /// What the user must type first, as [`KvBytes::display`] writes it: a box with one line has
    /// no place for a line break.
    pub fn confirm_text(&self) -> Option<&str> {
        (self.env == EnvTag::Prod).then_some(&*self.pattern)
    }

    pub fn can_confirm(&self, typed: &str) -> bool {
        self.confirm_text()
            .is_none_or(|text| typed == KvBytes(text.into()).display())
    }

    pub fn matches(&self, key: &KvBytes) -> bool {
        Glob::new(&self.pattern).matches(&key.0)
    }
}

/// Fails if the server that changes go to is no longer `before`, a reply of `kv_primary`. The new
/// primary may lack the last changes, although the old one confirmed them.
pub(crate) async fn check_primary(
    driver: &dyn DriverAdapter,
    database: &str,
    before: &Option<String>,
) -> Result<()> {
    Err(MantaError::Connection(match driver.kv_primary(database).await {
        Ok(now) if now == *before => return Ok(()),
        Ok(_) => tr(
            "another server has become the primary, so changes from the seconds before may be \
             lost. Refresh, then try again",
        )
        .into(),
        Err(e) => trf!(
            "it is not known which server is the primary now ({err}), so changes from the seconds before may be lost. Refresh, then try again",
            err = e,
        ),
    }))
}

/// Deletes every key that matches `pattern`, page by page, and returns how many. Calls `progress`
/// with the number so far before each request to the server and at the end, also before an error.
/// `progress` may set `stop`, so the caller can check there whether the job may go on.
pub async fn delete_matching(
    driver: &dyn DriverAdapter,
    database: &str,
    pattern: &str,
    stop: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<u64> {
    let mut deleted = 0;
    let mut cursor = None;
    let mut restarts = Restarts::default();
    // Before the first scan, and before each that starts again.
    let mut server = driver.kv_server_changes(database);
    let mut stopped = move |deleted| {
        progress(deleted);
        stop.load(Ordering::SeqCst)
    };
    let primary = driver.kv_primary(database).await.map_err(|e| match e {
        MantaError::Connection(why) => {
            MantaError::Connection(trf!("nothing was written, because {why}", why = why))
        }
        e => e,
    })?;
    loop {
        if stopped(deleted) {
            return Ok(deleted);
        }
        let request = KvScanRequest {
            pattern: KvBytes(pattern.into()),
            type_filter: None,
            cursor,
            target: DELETE_BATCH,
        };
        let page = driver.kv_scan(database, request).await?;
        if stopped(deleted) {
            return Ok(deleted);
        }
        let keys: Vec<KvBytes> = page.keys.into_iter().map(|info| info.key).collect();
        if !keys.is_empty() {
            match driver.kv_delete(database, &keys).await {
                Ok(count) => deleted += count,
                Err(error) => {
                    stopped(deleted + deleted_despite(&error));
                    return Err(error);
                }
            }
            if let Err(error) = check_primary(driver, database, &primary).await {
                stopped(deleted);
                return Err(error);
            }
        }
        cursor = page.next_cursor;
        // Another process may have got the last deletes, and can still have keys that match.
        let ended = cursor.is_none() && !page.restart;
        if ended && driver.kv_server_changes(database) == server {
            stopped(deleted);
            return Ok(deleted);
        }
        if let Err(error) = restarts.after_page(page.restart || ended, || stopped(deleted)).await {
            stopped(deleted);
            return Err(error);
        }
        if cursor.is_none() {
            server = driver.kv_server_changes(database);
        }
    }
}

/// How often the scan of a job had to start again.
#[derive(Default)]
pub(crate) struct Restarts {
    in_a_row: u32,
    all: u32,
}

impl Restarts {
    /// An address can spread its connections over servers with other keys, so that no scan ever ends.
    const MOST: u32 = 200;

    /// Call it after each page. If the scan must start again, it waits, longer each time in a row,
    /// because a slot of a cluster can move for minutes. Ends when `stopped`. Fails after too many.
    pub(crate) async fn after_page(
        &mut self,
        restart: bool,
        mut stopped: impl FnMut() -> bool,
    ) -> Result<()> {
        const STEP: Duration = Duration::from_millis(50);
        if !restart {
            self.in_a_row = 0;
            return Ok(());
        }
        (self.in_a_row, self.all) = (self.in_a_row + 1, self.all + 1);
        if self.all > Self::MOST {
            return Err(MantaError::Connection(
                tr("the scan had to start again too often, because the server restarts or changes, or \
                 its cluster moves slots between the nodes. Try again when that has ended")
                    .into(),
            ));
        }
        for _ in 0..(1 << self.in_a_row.min(5)).min(20) {
            if stopped() {
                break;
            }
            tokio::time::sleep(STEP).await;
        }
        Ok(())
    }
}

/// Keys that one scan looks for.
const DELETE_BATCH: usize = 500;

/// What a running delete shares with its dialog.
#[derive(Debug, Default)]
pub struct DeleteJob {
    pub stop: AtomicBool,
    pub deleted: AtomicU64,
}

/// How a delete by pattern ended.
#[derive(Debug, Clone, PartialEq)]
pub enum DeleteEnd {
    Finished,
    /// By the user.
    Stopped,
    /// The connection may not be used any more, with the reason.
    Refused(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeleteResult {
    pub deleted: u64,
    pub end: DeleteEnd,
}

/// Runs [`delete_matching`] to its end. `check` says before each request why the connection may not
/// be used any more.
pub async fn run_delete(
    driver: &dyn DriverAdapter,
    database: &str,
    pattern: &str,
    job: &DeleteJob,
    check: impl Fn() -> std::result::Result<(), String>,
) -> DeleteResult {
    let mut refused = None;
    let result = delete_matching(driver, database, pattern, &job.stop, |deleted| {
        job.deleted.store(deleted, Ordering::SeqCst);
        if refused.is_none()
            && let Err(why) = check()
        {
            refused = Some(why);
            job.stop.store(true, Ordering::SeqCst);
        }
    })
    .await;
    let end = match (result, refused) {
        (Err(error), _) => DeleteEnd::Failed(error.to_string()),
        (Ok(_), Some(why)) => DeleteEnd::Refused(why),
        (Ok(_), None) if job.stop.load(Ordering::SeqCst) => DeleteEnd::Stopped,
        (Ok(_), None) => DeleteEnd::Finished,
    };
    DeleteResult {
        deleted: job.deleted.load(Ordering::SeqCst),
        end,
    }
}

/// `at least 1,200 keys`: the lost answer to a batch hides how many keys it deleted. Only for the
/// run history, which stays English.
fn key_count(count: u64, at_least: bool) -> String {
    let at_least = if at_least { "at least " } else { "" };
    let keys = if count == 1 { "key" } else { "keys" };
    format!("{at_least}{} {keys}", thousands(count))
}

pub fn progress_text(deleted: u64) -> String {
    match deleted {
        1 => tr("Deleted 1 key so far.").into(),
        _ => trf!("Deleted {count} keys so far.", count = thousands(deleted)),
    }
}

impl DeleteResult {
    /// Whether an answer was lost, so that more keys can be gone than were counted.
    fn lost(&self) -> bool {
        matches!(&self.end, DeleteEnd::Failed(error) if error.contains(MAYBE_SAVED))
    }

    /// The number, and what it means that the job did not finish.
    pub fn text(&self) -> String {
        let count = thousands(self.deleted);
        let deleted = match (self.lost(), self.deleted) {
            (false, 1) => tr("Deleted 1 key.").into(),
            (false, _) => trf!("Deleted {count} keys.", count = count),
            (true, 1) => tr("Deleted at least 1 key.").into(),
            (true, _) => trf!("Deleted at least {count} keys.", count = count),
        };
        let end = match &self.end {
            DeleteEnd::Finished => return deleted,
            DeleteEnd::Stopped => tr("Stopped."),
            DeleteEnd::Refused(_) | DeleteEnd::Failed(_) => tr("The delete did not finish."),
        };
        let kept = tr("Deleted keys stay deleted. Other matching keys can be left.");
        format!("{end} {deleted} {kept}")
    }

    pub fn error(&self) -> Option<&str> {
        match &self.end {
            DeleteEnd::Finished | DeleteEnd::Stopped => None,
            DeleteEnd::Refused(error) | DeleteEnd::Failed(error) => Some(error),
        }
    }

    /// The entry in the run history. No server has a command `#`, so running it changes nothing.
    /// An error is not part of it, because it can name a key.
    pub fn history(&self, pattern: &str) -> String {
        let end = match &self.end {
            DeleteEnd::Finished => "",
            DeleteEnd::Stopped => " (stopped)",
            DeleteEnd::Refused(_) | DeleteEnd::Failed(_) => " (not finished)",
        };
        let pattern = KvBytes(pattern.into()).to_token();
        format!(
            "# Deleted {} matching {pattern}{end}",
            key_count(self.deleted, self.lost())
        )
    }
}

/// Whether a flush of `database` may start after the user typed `typed`.
pub fn can_flush(database: &str, env: EnvTag, typed: &str) -> bool {
    env != EnvTag::Prod || typed == database
}

/// The entry of a flush in the run history, which does nothing when it runs again. `keys`: how
/// many keys the database had before. `lost`: the answer of the server never came.
pub fn flush_history(database: &str, keys: Option<u64>, lost: bool) -> String {
    match (lost, keys) {
        (false, Some(keys)) => format!("# Flushed {database}, which had {}", key_count(keys, false)),
        (false, None) => format!("# Flushed {database}"),
        (true, _) => {
            let unknown = fill(flush_unknown_text(keys), &[("count", &thousands(keys.unwrap_or(0)))]);
            format!("# Flush of {database}, result unknown. {unknown}")
        }
    }
}

/// The result of a save of `count` changes for the history. `None` if nothing was saved.
pub fn save_history(
    saved: &std::result::Result<KvApplyOutcome, String>,
    count: u64,
) -> Option<Outcome> {
    match saved {
        Ok(KvApplyOutcome::Applied) => Some(Outcome::Affected(count)),
        Err(error) if error.contains(MAYBE_SAVED) => {
            Some(Outcome::Error("The result is unknown.".into()))
        }
        Ok(KvApplyOutcome::Conflict { .. }) | Err(_) => None,
    }
}

/// What a flush that did not end well can have done. A single server deletes all or none, but
/// the nodes of a cluster can differ.
pub fn flush_unknown(keys: Option<u64>) -> String {
    fill(tr(flush_unknown_text(keys)), &[("count", &thousands(keys.unwrap_or(0)))])
}

/// The English text of [`flush_unknown`], which the run history keeps.
fn flush_unknown_text(keys: Option<u64>) -> &'static str {
    match keys {
        Some(1) => mark("The key may be deleted."),
        Some(_) => mark("Some or all of the {count} keys may be deleted."),
        None => mark("Some or all keys may be deleted."),
    }
}

/// A pattern that matches like `MATCH` on the server, byte by byte.
struct Glob(Vec<GlobPart>);

enum GlobPart {
    Star,
    /// One of the bytes that are set.
    OneOf(Box<[bool; 256]>),
}

impl Glob {
    fn new(pattern: &str) -> Self {
        let mut parts = Vec::new();
        let mut rest = pattern.as_bytes();
        while let Some((&first, after)) = rest.split_first() {
            rest = after;
            let mut set = Box::new([false; 256]);
            match first {
                b'*' => {
                    parts.push(GlobPart::Star);
                    continue;
                }
                b'?' => set.fill(true),
                b'[' => {
                    let negated = rest.first() == Some(&b'^');
                    rest = &rest[usize::from(negated)..];
                    loop {
                        rest = match *rest {
                            [b'\\', byte, ref after @ ..] => {
                                set[usize::from(byte)] = true;
                                after
                            }
                            [b']', ref after @ ..] => {
                                rest = after;
                                break;
                            }
                            [from, b'-', to, ref after @ ..] => {
                                set[usize::from(from.min(to))..=usize::from(from.max(to))]
                                    .fill(true);
                                after
                            }
                            [byte, ref after @ ..] => {
                                set[usize::from(byte)] = true;
                                after
                            }
                            [] => break,
                        };
                    }
                    set.iter_mut().for_each(|byte| *byte ^= negated);
                }
                b'\\' if !rest.is_empty() => {
                    set[usize::from(rest[0])] = true;
                    rest = &rest[1..];
                }
                byte => set[usize::from(byte)] = true,
            }
            parts.push(GlobPart::OneOf(set));
        }
        Self(parts)
    }

    fn matches(&self, text: &[u8]) -> bool {
        let (mut part, mut at) = (0, 0);
        // The part after the last star, and the first byte that this star does not cover.
        let mut star = None;
        loop {
            match (self.0.get(part), text.get(at)) {
                (Some(GlobPart::Star), _) => {
                    part += 1;
                    star = Some((part, at));
                }
                (Some(GlobPart::OneOf(set)), Some(&byte)) if set[usize::from(byte)] => {
                    part += 1;
                    at += 1;
                }
                (None, None) => return true,
                (_, None) => return false,
                (_, Some(_)) => {
                    let Some((after_star, end)) = star else {
                        return false;
                    };
                    (part, at) = (after_star, end + 1);
                    star = Some((after_star, at));
                }
            }
        }
    }
}

pub fn format_ttl(ttl_ms: Option<u64>) -> String {
    let Some(ms) = ttl_ms else {
        return "∞".into();
    };
    match ms / 1000 {
        0 => "<1s".into(),
        s @ 1..60 => format!("{s}s"),
        s @ 60..3_600 => format!("{}m", s / 60),
        s @ 3_600..86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// The choices of the type filter. `json`: the server may have RedisJSON.
pub fn type_filters(json: bool) -> impl Iterator<Item = (&'static str, KvType)> {
    [
        ("String", KvType::String),
        ("Hash", KvType::Hash),
        ("List", KvType::List),
        ("Set", KvType::Set),
        ("Sorted set", KvType::ZSet),
        ("Stream", KvType::Stream),
        ("JSON", KvType::Json),
    ]
    .into_iter()
    .filter(move |(_, kv_type)| json || *kv_type != KvType::Json)
}

/// The number of keys per database in the reply to `INFO keyspace`, which leaves out databases
/// without keys. Each node of a cluster has rows of its own.
pub fn keyspace_counts(info: &QueryResult) -> HashMap<String, u64> {
    let count = |row: &Vec<Value>| {
        let [_, Value::Text(database), Value::Text(stats), ..] = row.as_slice() else {
            return None;
        };
        let keys = stats
            .split(',')
            .find_map(|stat| stat.strip_prefix("keys="))?;
        Some((database.clone(), keys.parse::<u64>().ok()?))
    };
    let mut counts = HashMap::new();
    for (database, keys) in info.rows.iter().filter_map(count) {
        *counts.entry(database).or_default() += keys;
    }
    counts
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::time::Instant;

    use manta_core::MantaError;
    use manta_core::classifier::redis::parse_cli_tokens;
    use manta_core::connection::EngineKind;
    use manta_core::driver::{
        CellEdit, DriverCapabilities, DriverRegistry, PageRequest, SchemaSummary,
    };
    use manta_core::keyvalue::{KvKeyChange, KvKeyInfo, KvOp, KvScanPage, partly_deleted};
    use manta_drivers::ssh::SshTunnelManager;
    use manta_drivers::store::{ConnectionStore, InMemorySecretStore};

    use super::keys::{KeyList, KeyRow};
    use super::*;
    use crate::history::{Source, rerun_start};

    #[test]
    fn search_pattern_examples() {
        for (input, pattern) in [
            ("", "*"),
            ("user", "*user*"),
            ("user:*", "user:*"),
            ("user:?", "user:?"),
            ("user:[12]", "user:[12]"),
            (" a ", "* a *"),
            (r"a\b", r"*a\\b*"),
        ] {
            assert_eq!(search_pattern(input), pattern, "{input:?}");
        }
    }

    #[test]
    fn the_search_box_keeps_a_pattern_exactly() {
        let names = [
            "tab\there", "line\nbreak", "a\rb", "a\r\nb", r"a\b", "a*b", "a[1]", "a\"b", "\"a", "tên",
            "\"a\tb\"", "\t", "a\\\tb*c", "tên\n\"người\"\t\\x09", r"a\x09b", "bell\x07\t",
        ];
        for name in names {
            let pattern = folder_pattern(name, ":");
            let text = search_text(&pattern);
            assert!(!text.contains(['\n', '\r', '\t']), "the box drops it: {text:?}");
            assert_eq!(search_pattern(&text), pattern, "{text:?}");
        }
        for (pattern, text) in [
            ("*", ""),
            ("tab\there:*", r#""tab\x09here:*""#),
            ("tab here:*", "tab here:*"),
            (r"a\*b:*", r"a\*b:*"),
            ("\"a:*", "\"a:*"),
        ] {
            assert_eq!(search_text(pattern), text);
        }
        assert_eq!(search_pattern(r#""a\x09b""#), "a\tb", "also without a glob");
    }

    #[test]
    fn other_text_with_quotes_is_searched_as_it_is() {
        for (input, pattern) in [
            (r#""foo""#, r#"*"foo"*"#),
            (r#""foo"#, r#"*"foo*"#),
            (r#""a\x41""#, r#"*"a\\x41"*"#),
            (r#""\x09"x"#, r#"*"\\x09"x*"#),
            (r#""\x09"#, r#"*"\\x09*"#),
            (r#""\t""#, r#"*"\\t"*"#),
            (r#""a\x07:*""#, r#""a\x07:*""#),
            (r#""\xff\x09:*""#, r#""\xff\x09:*""#),
        ] {
            assert_eq!(search_pattern(input), pattern, "{input}");
        }
    }

    fn bytes(s: &str) -> KvBytes {
        KvBytes(s.into())
    }

    fn delete(pattern: &str, env: EnvTag) -> PatternDelete {
        PatternDelete {
            pattern: pattern.into(),
            database: "db1".into(),
            env,
        }
    }

    #[test]
    fn a_folder_pattern_matches_only_its_folder() {
        for (path, separator, pattern) in [
            ("user", ":", "user:*"),
            ("a*b", ":", r"a\*b:*"),
            (r"a?[b]\", ":", r"a\?\[b\]\\:*"),
            ("a:b", ":", "a:b:*"),
            ("", ":", ":*"),
            ("a", "*", r"a\**"),
        ] {
            assert_eq!(folder_pattern(path, separator), pattern);
        }
        let names = [
            "a*b", "axb", "a[1]", "a1", r"a\b", r"a\\b", "a?", "ab", "a\nb", "a\tb", "a b", "tên",
            "A*B", "^a", "a-b", "",
        ];
        for folder in names {
            let delete = delete(&folder_pattern(folder, ":"), EnvTag::Local);
            for other in names {
                for rest in ["1", "x:y", "*", ""] {
                    let key = bytes(&format!("{other}:{rest}"));
                    assert_eq!(delete.matches(&key), folder == other, "{folder:?} {key:?}");
                }
                assert!(!delete.matches(&bytes(other)), "a key next to the folder");
                assert!(!delete.matches(&bytes(&format!("x{folder}:1"))));
            }
            // Never in a folder of the tree, but the server deletes it.
            let mut not_text = bytes(&format!("{folder}:"));
            not_text.0.push(0xff);
            assert!(delete.matches(&not_text));
        }
    }

    #[test]
    fn a_folder_pattern_matches_what_the_tree_counts() {
        let names = [
            "a*b:1", "axb:1", "a[1]:x", "a1:x", "a:b:1", "a:b:2", "a:b", "a::1", ":x", "::",
            r"a:1", "a\nb:1", "a\tb:1", "tên:1", " :1", "a :1", "\"q\":1",
        ];
        let mut list = KeyList::new(":".into());
        for name in names {
            list.add(info(name), Instant::now());
        }
        let mut folders = 0;
        loop {
            let closed = list.rows(true).iter().find_map(|row| match row {
                KeyRow::Folder { path, open: false, .. } => Some(path.clone()),
                _ => None,
            });
            match closed {
                Some(path) => list.toggle(&path),
                None => break,
            }
        }
        for row in list.rows(true).iter() {
            if let KeyRow::Folder { path, count, .. } = row {
                let delete = delete(&folder_pattern(path, ":"), EnvTag::Local);
                let matching = names.iter().filter(|name| delete.matches(&bytes(name)));
                assert_eq!(matching.count(), *count, "{path:?}");
                folders += 1;
            }
        }
        assert!(folders > 10, "{folders}");
    }

    #[test]
    fn a_folder_delete_with_any_separator_stays_in_its_folder() {
        let separators = [
            "/", "::", "*", "**", "?", "[", "]", "[a-z]", "[^x]", r"\", r"\*", " ", "é", ".*", "aa",
        ];
        for separator in separators {
            let parts = ["a", "b", "", "*", "[a", "x]", r"\", "é", ":", "aab"];
            let mut names = Vec::new();
            for first in parts {
                for between in [separator, "", ":", "x", "-", r"\", "a"] {
                    for second in parts {
                        names.push(format!("{first}{between}{second}"));
                        names.push(format!("{first}{between}{second}{separator}1"));
                    }
                }
            }
            names.sort();
            names.dedup();
            let mut list = KeyList::new(separator.into());
            for name in &names {
                list.add(info(name), Instant::now());
            }
            while let Some(path) = list.rows(true).iter().find_map(|row| match row {
                KeyRow::Folder { path, open: false, .. } => Some(path.clone()),
                _ => None,
            }) {
                list.toggle(&path);
            }
            let mut folders = 0;
            for row in list.rows(true).iter() {
                if let KeyRow::Folder { path, count, .. } = row {
                    let pattern = folder_pattern(path, separator);
                    assert!(!matches_all(&pattern), "{separator} {path}");
                    let delete = delete(&pattern, EnvTag::Local);
                    let start = format!("{path}{separator}");
                    let gone: Vec<_> = names.iter().filter(|n| delete.matches(&bytes(n))).collect();
                    let inside = gone.iter().all(|name| name.starts_with(&start));
                    assert!(inside, "{pattern}: {gone:?}");
                    assert_eq!(gone.len(), *count, "{pattern}: {gone:?}");
                    folders += 1;
                }
            }
            assert!(folders > 10, "{separator}: {folders}");
        }
    }

    #[test]
    fn all_keys_are_a_flush() {
        assert!(["*", "**", ""].into_iter().all(matches_all));
        assert!(!["a*", r"\*", "?*", " *"].into_iter().any(matches_all));
    }

    #[test]
    fn prod_requires_typing_the_pattern() {
        let prod = delete("a:*", EnvTag::Prod);
        assert_eq!(prod.confirm_text(), Some("a:*"));
        assert!(prod.can_confirm("a:*"));
        for typed in ["", "a:* ", " a:*", "a:", "A:*", "a:**", r#""a:*""#] {
            assert!(!prod.can_confirm(typed), "{typed:?}");
        }
        for env in [EnvTag::Local, EnvTag::Staging] {
            let delete = delete("a:*", env);
            assert_eq!(delete.confirm_text(), None);
            assert!(delete.can_confirm(""));
        }
        // As the dialog shows it.
        let prod = delete("a\nb:*", EnvTag::Prod);
        assert!(prod.can_confirm(r#""a\x0ab:*""#));
        assert!(!prod.can_confirm("ab:*"));
        assert!(delete(r"a\*b:*", EnvTag::Prod).can_confirm(r"a\*b:*"));
        assert!(delete("a:* ", EnvTag::Prod).can_confirm("a:* "));
    }

    #[test]
    fn prod_requires_typing_the_database() {
        assert!(can_flush("db1", EnvTag::Prod, "db1"));
        for typed in ["", "db", "db1 ", "DB1", "db10"] {
            assert!(!can_flush("db1", EnvTag::Prod, typed), "{typed:?}");
            assert!(can_flush("db1", EnvTag::Staging, typed));
        }
    }

    fn info(name: &str) -> KvKeyInfo {
        KvKeyInfo {
            key: bytes(name),
            kv_type: KvType::String,
            ttl_ms: None,
        }
    }

    #[tokio::test]
    async fn a_driver_that_was_opened_with_other_settings_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ConnectionStore::new(
            dir.path().join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        ));
        let mut first = ConnectionConfig::new("c", EngineKind::Sqlite, EnvTag::Local);
        first.file_path = Some(dir.path().join("a.db"));
        store.save(first.clone(), Default::default()).unwrap();
        let mut registry = DriverRegistry::new();
        let ssh = Arc::new(SshTunnelManager::with_default_paths(dir.path()));
        manta_drivers::register_builtin_drivers(&mut registry, ssh);
        let manager = ConnectionManager::new(registry, store.clone());
        let old = driver_for(&manager, &first).await.unwrap();

        // The file of the store changes, and nothing tells the manager.
        let mut second = first.clone();
        second.file_path = Some(dir.path().join("b.db"));
        second.name = "renamed".into();
        store.save(second.clone(), Default::default()).unwrap();
        // The caller compares with the store.
        assert!(Arc::ptr_eq(&driver_for(&manager, &first).await.unwrap(), &old));
        let error = driver_for(&manager, &second).await.err().unwrap();
        assert!(error.contains("nothing was sent"), "{error}");
        let new = driver_for(&manager, &second).await.unwrap();
        assert!(!Arc::ptr_eq(&new, &old));
        // A new name leads to the same server.
        assert!(driver_for(&manager, &ConnectionConfig { name: "x".into(), ..second }).await.is_ok());
        assert!(driver_for(&manager, &first).await.is_err());
    }

    /// Answers each scan with the next page, and remembers what was asked and deleted.
    struct Pages {
        pages: Vec<KvScanPage>,
        cursors: Mutex<Vec<Option<String>>>,
        deleted: Mutex<Vec<Vec<KvBytes>>>,
        /// The answer to the last delete.
        fails: Option<fn() -> MantaError>,
        /// After how many deletes another server is the primary.
        moves_after: Option<usize>,
        /// Whether no Sentinel answers.
        no_primary: bool,
        /// After how many scans another process answers.
        restarts_after: Option<usize>,
    }

    type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

    impl Pages {
        fn new(pages: &[&[&str]]) -> Self {
            let page = |(ix, keys): (usize, &&[&str])| KvScanPage {
                keys: keys
                    .iter()
                    .map(|key| info(key))
                    .collect(),
                next_cursor: (ix + 1 < pages.len()).then(|| format!("c{}", ix + 1)),
                examined: 0,
                total_keys: 0,
                restart: false,
            };
            Self {
                pages: pages.iter().enumerate().map(page).collect(),
                cursors: Mutex::default(),
                deleted: Mutex::default(),
                fails: None,
                moves_after: None,
                no_primary: false,
                restarts_after: None,
            }
        }

        fn deleted(&self) -> Vec<String> {
            let deleted = self.deleted.lock().unwrap();
            deleted.iter().flatten().map(KvBytes::display).collect()
        }

        /// Runs the job. `check` gets each number and may stop it.
        async fn run(&self, check: impl Fn(u64) -> bool) -> (Result<u64>, Vec<u64>) {
            let (stop, mut numbers) = (AtomicBool::new(false), Vec::new());
            let result = delete_matching(self, "db1", "k*", &stop, |deleted| {
                numbers.push(deleted);
                stop.fetch_or(check(deleted), Ordering::SeqCst);
            })
            .await;
            numbers.dedup();
            (result, numbers)
        }
    }

    impl DriverAdapter for Pages {
        fn engine(&self) -> EngineKind {
            EngineKind::Redis
        }
        fn capabilities(&self) -> DriverCapabilities {
            unimplemented!()
        }
        fn kv_primary<'a, 'b, 'c>(&'a self, _: &'b str) -> Answer<'c, Option<String>>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            let deletes = self.deleted.lock().unwrap().len();
            let now = self.moves_after.map(|after| match deletes >= after {
                true => "new".to_string(),
                false => "old".to_string(),
            });
            let answer = match self.no_primary {
                true => Err(MantaError::Connection("no Sentinel answered".into())),
                false => Ok(now),
            };
            Box::pin(async { answer })
        }
        fn kv_server_changes(&self, _: &str) -> u64 {
            let scans = self.cursors.lock().unwrap().len();
            self.restarts_after.is_some_and(|after| scans >= after).into()
        }
        fn kv_scan<'a, 'b, 'c>(&'a self, database: &'b str, req: KvScanRequest) -> Answer<'c, KvScanPage>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            assert_eq!((database, &req.pattern), ("db1", &bytes("k*")));
            assert_eq!(req.type_filter, None);
            let mut cursors = self.cursors.lock().unwrap();
            let page = self.pages[cursors.len()].clone();
            cursors.push(req.cursor);
            Box::pin(async { Ok(page) })
        }
        fn kv_delete<'a, 'b, 'k, 'c>(
            &'a self,
            database: &'b str,
            keys: &'k [KvBytes],
        ) -> Answer<'c, u64>
        where
            'a: 'c,
            'b: 'c,
            'k: 'c,
            Self: 'c,
        {
            assert_eq!(database, "db1");
            let mut deleted = self.deleted.lock().unwrap();
            let scans = self.cursors.lock().unwrap().len();
            let page = &self.pages[scans - 1].keys;
            assert!(page.iter().map(|info| &info.key).eq(keys), "before the next scan");
            deleted.push(keys.to_vec());
            let answer = match self.fails {
                Some(error) if scans == self.pages.len() => Err(error()),
                _ => Ok(keys.len() as u64),
            };
            Box::pin(async { answer })
        }
        fn list_databases<'a, 'c>(&'a self) -> Answer<'c, Vec<String>>
        where
            'a: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn get_schema<'a, 'b, 'd, 'c>(
            &'a self,
            _: &'b str,
            _: Option<&'d str>,
        ) -> Answer<'c, SchemaSummary>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn fetch_page<'a, 'b, 'c>(&'a self, _: &'b str, _: PageRequest) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn execute_read<'a, 'b, 'd, 'c>(
            &'a self,
            _: &'b str,
            _: &'d str,
            _: Option<usize>,
        ) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn execute_write<'a, 'b, 'd, 'c>(&'a self, _: &'b str, _: &'d str) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn apply_edits<'a, 'b, 'd, 'e, 'c>(
            &'a self,
            _: &'b str,
            _: &'d str,
            _: &'e [CellEdit],
        ) -> Answer<'c, u64>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            'e: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn close<'a, 'c>(&'a self) -> Answer<'c, ()>
        where
            'a: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn delete_matching_goes_on_after_a_page_without_keys() {
        let driver = Pages::new(&[&["k1", "k2"], &[], &["k3"]]);
        let (result, numbers) = driver.run(|_| false).await;
        assert_eq!((result.unwrap(), numbers), (3, vec![0, 2, 3]));
        assert_eq!(driver.deleted(), ["k1", "k2", "k3"]);
        let cursors = [None, Some("c1".into()), Some("c2".into())];
        assert_eq!(*driver.cursors.lock().unwrap(), cursors);
    }

    #[tokio::test]
    async fn delete_matching_starts_again_when_the_scan_must() {
        let mut driver = Pages::new(&[&["k1"], &["k2"]]);
        (driver.pages[0].next_cursor, driver.pages[0].restart) = (None, true);
        assert_eq!(driver.run(|_| false).await.0.unwrap(), 2);
        assert_eq!(*driver.cursors.lock().unwrap(), [None, None]);
    }

    /// The names came from one process, and the delete went to another, which can have more keys.
    #[tokio::test]
    async fn delete_matching_looks_again_if_another_process_got_the_last_delete() {
        let mut driver = Pages::new(&[&["k1"], &["k2"]]);
        driver.pages[0].next_cursor = None;
        driver.restarts_after = Some(1);
        assert_eq!(driver.run(|_| false).await.0.unwrap(), 2);
        assert_eq!(*driver.cursors.lock().unwrap(), [None, None]);
    }

    #[tokio::test]
    async fn a_scan_that_starts_again_waits_longer_each_time() {
        let waits = async |before, restart, stopped| {
            let started = std::time::Instant::now();
            let mut restarts = Restarts { in_a_row: before, all: before };
            restarts.after_page(restart, || stopped).await.unwrap();
            started.elapsed()
        };
        let short = Duration::from_millis(40);
        assert!(waits(1, false, false).await < short);
        let (first, second) = (waits(0, true, false).await, waits(1, true, false).await);
        assert!(first >= 2 * short && second >= first + short, "{first:?} {second:?}");
        assert!(waits(29, true, false).await >= Duration::from_secs(1));
        assert!(waits(29, true, true).await < short);
        // Good pages in between do not count as an end.
        let mut restarts = Restarts::default();
        for _ in 0..Restarts::MOST {
            restarts.after_page(true, || true).await.unwrap();
            restarts.after_page(false, || true).await.unwrap();
        }
        let error = restarts.after_page(true, || true).await.unwrap_err().to_string();
        assert!(error.contains("too often"), "{error}");
    }

    #[tokio::test]
    async fn delete_matching_stops_between_batches() {
        let driver = Pages::new(&[&["k1", "k2"], &["k3"], &["k4"]]);
        let (result, numbers) = driver.run(|deleted| deleted >= 2).await;
        assert_eq!((result.unwrap(), numbers), (2, vec![0, 2]));
        assert_eq!(driver.deleted(), ["k1", "k2"]);
    }

    #[tokio::test]
    async fn delete_matching_checks_again_after_each_scan() {
        // The connection changes while the first or the second scan runs.
        for (scans, deleted) in [(1, vec![]), (2, vec!["k1"])] {
            let driver = Pages::new(&[&["k1"], &["k2"]]);
            let (result, _) = driver
                .run(|_| driver.cursors.lock().unwrap().len() == scans)
                .await;
            assert_eq!(result.unwrap(), deleted.len() as u64);
            assert_eq!(driver.deleted(), deleted);
        }
    }

    #[tokio::test]
    async fn delete_matching_ends_with_the_number_before_a_failure() {
        let mut driver = Pages::new(&[&["k1", "k2"], &["k3", "k4"]]);
        driver.fails = Some(|| partly_deleted(1, 2, &KvBytes("k4".into()), "NOPERM"));
        let (result, numbers) = driver.run(|_| false).await;
        assert!(result.unwrap_err().to_string().contains("NOPERM"));
        assert_eq!(numbers, [0, 2, 3]);
        let mut driver = Pages::new(&[&["k1", "k2"], &["k3", "k4"]]);
        driver.fails = Some(|| MantaError::Connection("lost".into()));
        assert_eq!(driver.run(|_| false).await.1, [0, 2]);
    }

    #[tokio::test]
    async fn delete_matching_ends_when_another_server_becomes_the_primary() {
        for (after, deleted) in [(1, 2), (2, 3)] {
            let mut driver = Pages::new(&[&["k1", "k2"], &["k3"]]);
            driver.moves_after = Some(after);
            let (result, numbers) = driver.run(|_| false).await;
            let error = result.unwrap_err().to_string();
            assert!(error.contains("may be lost"), "{error}");
            assert_eq!(numbers.last(), Some(&deleted));
            assert_eq!(driver.deleted().len() as u64, deleted);
        }
        let mut driver = Pages::new(&[&["k1", "k2"], &["k3"]]);
        driver.moves_after = Some(9);
        assert_eq!(driver.run(|_| false).await.0.unwrap(), 3);
    }

    #[tokio::test]
    async fn a_delete_that_finds_no_primary_says_that_nothing_was_written() {
        let mut driver = Pages::new(&[&["k1"]]);
        driver.no_primary = true;
        let error = driver.run(|_| false).await.0.unwrap_err().to_string();
        for text in ["nothing was written", "no Sentinel answered"] {
            assert!(error.contains(text), "{error}");
        }
        assert!(driver.deleted().is_empty());
    }

    #[tokio::test]
    async fn a_delete_ends_when_the_connection_may_not_be_used() {
        // One check before each request and one at the end.
        for (allowed, deleted) in [(0, 0), (1, 0), (2, 1), (3, 1), (4, 2)] {
            let driver = Pages::new(&[&["k1"], &["k2"], &["k3"]]);
            let (job, checks) = (DeleteJob::default(), AtomicU64::new(0));
            let check = || match checks.fetch_add(1, Ordering::SeqCst) < allowed {
                true => Ok(()),
                false => Err("The connection is now read-only.".to_string()),
            };
            let result = run_delete(&driver, "db1", "k*", &job, check).await;
            let end = DeleteEnd::Refused("The connection is now read-only.".into());
            assert_eq!(result, DeleteResult { deleted, end });
            assert_eq!(driver.deleted().len() as u64, deleted);
        }
    }

    #[tokio::test]
    async fn a_delete_says_how_it_ended() {
        let mut driver = Pages::new(&[&["k1"], &["k2", "k3"]]);
        let job = DeleteJob::default();
        let result = run_delete(&driver, "db1", "k*", &job, || Ok(())).await;
        assert_eq!((result.deleted, result.end), (3, DeleteEnd::Finished));

        job.stop.store(true, Ordering::SeqCst);
        let result = run_delete(&driver, "db1", "k*", &job, || Ok(())).await;
        assert_eq!((result.deleted, result.end), (0, DeleteEnd::Stopped));

        driver = Pages::new(&[&["k1"], &["k2", "k3"]]);
        driver.fails = Some(|| MantaError::Connection(format!("Lost. It {MAYBE_SAVED}")));
        let result = run_delete(&driver, "db1", "k*", &DeleteJob::default(), || Ok(())).await;
        assert!(result.text().contains("at least 1 key"), "{result:?}");
        assert!(result.error().is_some());
    }

    #[test]
    fn every_end_shows_the_true_number() {
        let lost = format!("The change {MAYBE_SAVED}");
        for (end, count, history_end) in [
            (DeleteEnd::Finished, "Deleted 8,000 keys.", ""),
            (DeleteEnd::Stopped, "Deleted 8,000 keys.", " (stopped)"),
            (
                DeleteEnd::Refused("Read-only.".into()),
                "Deleted 8,000 keys.",
                " (not finished)",
            ),
            (
                DeleteEnd::Failed("'secret' NOPERM".into()),
                "Deleted 8,000 keys.",
                " (not finished)",
            ),
            (
                DeleteEnd::Failed(lost),
                "Deleted at least 8,000 keys.",
                " (not finished)",
            ),
        ] {
            let result = DeleteResult { deleted: 8_000, end };
            let text = result.text();
            assert!(text.contains(count), "{text}");
            let finished = result.end == DeleteEnd::Finished;
            assert_eq!(text.contains("stay deleted"), !finished, "{text}");
            let count = count.trim_end_matches('.');
            assert_eq!(
                result.history("a b:*"),
                format!(r#"# {count} matching "a b:*"{history_end}"#)
            );
        }
        assert_eq!(progress_text(1), "Deleted 1 key so far.");
    }

    #[test]
    fn a_save_with_an_unknown_result_is_in_the_history() {
        let applied = Ok(KvApplyOutcome::Applied);
        assert_eq!(save_history(&applied, 2), Some(Outcome::Affected(2)));
        let unknown = Err(format!("connection error: closed. {MAYBE_SAVED}"));
        let outcome = Some(Outcome::Error("The result is unknown.".into()));
        assert_eq!(save_history(&unknown, 2), outcome);
        let conflict = Ok(KvApplyOutcome::Conflict { reason: "gone".into() });
        for nothing in [conflict, Err("NOPERM".into())] {
            assert_eq!(save_history(&nothing, 2), None, "nothing was changed");
        }
    }

    #[test]
    fn a_history_entry_never_runs_again_by_itself() {
        let result = DeleteResult { deleted: 3, end: DeleteEnd::Finished };
        for entry in [
            result.history("user:*"),
            result.history("a\nFLUSHALL\n*"),
            result.history("'"),
            flush_history("db1", Some(1_234), false),
            flush_history("db1", None, false),
            flush_history("db1", Some(1_234), true),
        ] {
            assert_eq!(entry.lines().count(), 1, "{entry}");
            assert_eq!(parse_cli_tokens(&entry).unwrap()[0], "#", "no server has this command");
            assert_eq!(rerun_start(Source::Query, EngineKind::Redis, &entry), None, "{entry}");
        }
        // A save is many commands, and one with `<6 bytes>` could run and write that.
        let ops = ["a", "b\nFLUSHALL"].map(|text| KvOp::ListPush { value: bytes(text), front: false });
        let change = KvKeyChange { key: bytes("k\nx"), expected: None, ops: ops.into() };
        let entry = change.summary_lines("UNLINK").join("\n");
        assert_eq!(entry.lines().count(), 2, "{entry}");
        for line in entry.lines() {
            assert_eq!(parse_cli_tokens(line).unwrap()[0], "#", "{line}");
        }
        assert_eq!(rerun_start(Source::Query, EngineKind::Redis, &entry), None, "{entry}");
        assert_eq!(
            flush_history("db1", Some(1_234), true),
            "# Flush of db1, result unknown. Some or all of the 1,234 keys may be deleted."
        );
        assert_eq!(flush_unknown(None), "Some or all keys may be deleted.");
        assert_eq!(flush_unknown(Some(1)), "The key may be deleted.");
    }

    #[test]
    fn glob_matches_like_redis() {
        for (pattern, text, matches) in [
            ("*", "", true),
            ("*a*", "bab", true),
            ("*a*", "bbb", false),
            ("a*b*c", "a__b_b_c", true),
            ("a*b*c", "a__b_b_", false),
            ("**", "x", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            // One byte, not one character.
            ("?", "é", false),
            ("??", "é", true),
            ("abc", "abcd", false),
            ("ABC", "abc", false),
            ("[ab]c", "bc", true),
            ("[^ab]c", "bc", false),
            ("[^ab]c", "xc", true),
            ("[a-c]", "b", true),
            ("[c-a]", "b", true),
            ("[a-c]", "d", false),
            (r"[\]]", "]", true),
            (r"[a\-c]", "b", false),
            ("[]", "a", false),
            ("[ab", "b", true),
            (r"a\*", "a*", true),
            (r"a\*", "ab", false),
            (r"a\", r"a\", true),
            (r"*a\\b*", r"xa\bx", true),
            ("*\n*", "a\nb", true),
        ] {
            assert_eq!(
                Glob::new(pattern).matches(text.as_bytes()),
                matches,
                "{pattern:?} {text:?}"
            );
        }
        // Must not try every way to split the text between the stars.
        let text = "a".repeat(100_000);
        assert!(!Glob::new("*a*a*a*a*a*a*a*b").matches(text.as_bytes()));
    }

    #[test]
    fn keyspace_counts_reads_the_info_table() {
        let row = |section: &str, name: &str, value: &str| {
            [section, name, value]
                .map(|s| Value::Text(s.into()))
                .to_vec()
        };
        let table = |rows| QueryResult {
            rows,
            ..Default::default()
        };
        let counts = keyspace_counts(&table(vec![
            row(
                "Keyspace",
                "db0",
                "keys=1003421,expires=1212,avg_ttl=4280157,subexpiry=0",
            ),
            row("Keyspace", "db12", "keys=2,expires=0,avg_ttl=0"),
            // Not a count: ignored.
            row("Keyspace", "db3", "expires=0"),
            row("Keyspace", "db4", "keys=many"),
        ]));
        assert_eq!(
            counts,
            HashMap::from([("db0".into(), 1_003_421), ("db12".into(), 2)])
        );
        let of_node = |keys: &str, node: &str| {
            [row("Keyspace", "db0", keys), vec![Value::Text(node.into())]].concat()
        };
        let cluster = table(vec![of_node("keys=2", "h1:7000"), of_node("keys=3", "h2:7000")]);
        assert_eq!(keyspace_counts(&cluster), HashMap::from([("db0".into(), 5)]));
        assert!(keyspace_counts(&table(Vec::new())).is_empty());
    }

    #[test]
    fn type_filters_leave_out_json_without_the_module() {
        let labels = |json| {
            type_filters(json)
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        };
        let mut all = vec![
            "String",
            "Hash",
            "List",
            "Set",
            "Sorted set",
            "Stream",
            "JSON",
        ];
        assert_eq!(labels(true), all);
        all.pop();
        assert_eq!(labels(false), all);
    }

    #[test]
    fn format_ttl_examples() {
        for (ttl_ms, text) in [
            (None, "∞"),
            (Some(0), "<1s"),
            (Some(999), "<1s"),
            (Some(1_999), "1s"),
            (Some(59_000), "59s"),
            (Some(60_000), "1m"),
            (Some(3_540_000), "59m"),
            (Some(3_600_000), "1h"),
            (Some(86_399_999), "23h"),
            (Some(172_800_000), "2d"),
        ] {
            assert_eq!(format_ttl(ttl_ms), text, "{ttl_ms:?}");
        }
    }
}
