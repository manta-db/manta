//! When the key browser scans, and what a page does to the loaded keys.

use crate::i18n::tr;
use std::time::{Duration, Instant};

use manta_core::keyvalue::{KvBytes, KvScanPage, KvScanRequest, KvType};

use super::Glob;
use super::keys::KeyList;

/// New keys that a scan looks for before it pauses.
const SCAN_KEYS: usize = 500;
/// A click this soon after the end of a scan was meant for Stop.
const LATE_CLICK: Duration = Duration::from_millis(500);
/// How often a scan starts again because another server may have answered, or the
/// slots of the cluster changed.
const MAX_RESTARTS: usize = 5;

/// What a click on the Scan/Stop button does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    Start,
    Stop,
    Nothing,
}

/// What an answer of the server did to the loaded keys.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Loaded {
    Nothing,
    Added,
    Replaced,
    /// The scan starts again. The loaded keys stay until its first page.
    Restarted,
}

/// The loaded keys of one search and the scan that loads them.
pub struct KeyScan {
    pub list: KeyList,
    pub pattern: String,
    pub type_filter: Option<KvType>,
    pub error: Option<String>,
    generation: u64,
    /// Where the next page starts; `None` for the start of the keyspace.
    next_cursor: Option<String>,
    /// How many loaded keys end the scan.
    goal: usize,
    /// The next page starts a new scan. The loaded keys stay until it arrives.
    refresh: bool,
    running: bool,
    /// Names the request whose answer counts.
    ticket: u64,
    ended: Option<Instant>,
    shown: bool,
    /// A scan that starts when the tab is shown.
    waiting: bool,
    /// The last scan was stopped.
    stopped: bool,
    /// How often this scan started again by itself.
    restarts: usize,
}

impl KeyScan {
    pub fn new(separator: String) -> Self {
        Self {
            list: KeyList::new(separator),
            pattern: String::new(),
            type_filter: None,
            error: None,
            generation: 0,
            next_cursor: None,
            goal: 0,
            refresh: false,
            running: false,
            ticket: 0,
            ended: None,
            shown: false,
            waiting: false,
            stopped: false,
            restarts: 0,
        }
    }

    /// Tells that the scan started again by itself.
    pub fn notice(&self) -> Option<&'static str> {
        match self.running {
            _ if self.restarts == 0 => None,
            true => Some(tr("The server may have changed. Scanning again.")),
            // The list is still the one from before.
            false if self.refresh => None,
            false => Some(tr("The server may have changed. The keys were scanned again.")),
        }
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Scans from the start. The keys of the same search stay until the first page arrives. Those
    /// of another search go at once: then this returns `true`.
    pub fn start(&mut self, pattern: String, type_filter: Option<KvType>) -> bool {
        let another = (&pattern, &type_filter) != (&self.pattern, &self.type_filter);
        if another {
            (self.pattern, self.type_filter) = (pattern, type_filter);
            self.clear();
        }
        self.refresh = true;
        self.goal = SCAN_KEYS;
        self.run();
        another
    }

    /// Loads `keys` more keys, also after a refresh that failed or was stopped.
    pub fn load_more(&mut self, keys: usize) {
        self.refresh = false;
        self.goal = self.list.status().loaded + keys;
        self.run();
    }

    /// Asks again for the page that failed.
    pub fn retry(&mut self) {
        self.run();
    }

    pub fn stop(&mut self, now: Instant) {
        if std::mem::take(&mut self.refresh) {
            self.restarts = 0;
        }
        self.stopped = true;
        self.end(now);
    }

    /// Drops the keys, which another server may not have. The next scan needs a `start`.
    pub fn clear(&mut self) {
        self.generation = self.list.begin(&self.pattern);
        self.next_cursor = None;
        self.error = None;
        self.refresh = false;
        (self.running, self.waiting, self.stopped) = (false, false, false);
        self.restarts = 0;
        self.ticket += 1;
    }

    /// Whether a new connection should scan: the list has no keys because no page came, not
    /// because nothing matched or somebody stopped the scan.
    pub fn wants_keys(&self) -> bool {
        let status = self.list.status();
        let answered = self.stopped || status.examined > 0 || status.complete;
        status.loaded == 0 && (self.error.is_some() || !answered)
    }

    /// The tab is shown in a pane, or no longer. Hiding stops the scan. Showing starts one only if
    /// the first page of the search never came. Returns whether a scan started.
    pub fn show(&mut self, shown: bool, now: Instant) -> bool {
        if shown == self.shown {
            return false;
        }
        self.shown = shown;
        if shown {
            if self.waiting {
                self.run();
            }
            return self.running;
        }
        let status = self.list.status();
        if self.running && status.examined == 0 && !status.complete {
            self.waiting = true;
            self.end(now);
        } else if self.running {
            self.stop(now);
        }
        false
    }

    pub fn press(&self, now: Instant) -> Press {
        match self.ended {
            _ if self.running => Press::Stop,
            Some(ended) if now.duration_since(ended) < LATE_CLICK => Press::Nothing,
            _ => Press::Start,
        }
    }

    /// The page to ask the server for, and the ticket for [`Self::finish`].
    pub fn request(&mut self) -> Option<(u64, KvScanRequest)> {
        if !self.running {
            return None;
        }
        let (cursor, target) = match self.refresh {
            true => (None, SCAN_KEYS),
            false => (
                self.next_cursor.clone(),
                self.list.status().next_target(self.goal)?,
            ),
        };
        self.ticket += 1;
        let request = KvScanRequest {
            pattern: KvBytes(self.pattern.clone().into_bytes()),
            type_filter: self.type_filter.clone(),
            cursor,
            target,
        };
        Some((self.ticket, request))
    }

    /// Takes the answer to the request with this ticket. Any other answer is too late.
    pub fn finish(
        &mut self,
        ticket: u64,
        page: Result<KvScanPage, String>,
        now: Instant,
    ) -> Loaded {
        if ticket != self.ticket || !self.running {
            return Loaded::Nothing;
        }
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                self.error = Some(error);
                self.end(now);
                return Loaded::Nothing;
            }
        };
        if page.restart {
            self.refresh = true;
            if self.restarts == MAX_RESTARTS {
                self.restarts = 0;
                self.error = Some(
                    tr("The scan had to start again too often, because the server restarts or \
                     changes, or its cluster moves slots between the nodes. Try again when that \
                     has ended.")
                        .into(),
                );
                self.end(now);
                return Loaded::Nothing;
            }
            self.restarts += 1;
            self.goal = self.goal.max(self.list.status().loaded);
            return Loaded::Restarted;
        }
        let replaced = std::mem::take(&mut self.refresh);
        if replaced {
            self.generation = self.list.begin(&self.pattern);
        }
        self.next_cursor = page.next_cursor.clone();
        self.list.push(self.generation, page, now);
        if self.list.status().next_target(self.goal).is_none() {
            self.end(now);
        }
        // After a restart, the list stays where the user scrolled it.
        match replaced && self.restarts == 0 {
            true => Loaded::Replaced,
            false => Loaded::Added,
        }
    }

    /// Whether the list has, or could have, one of `keys`.
    pub fn searches(&self, keys: &[KvBytes]) -> bool {
        let glob = Glob::new(&self.pattern);
        keys.iter().any(|key| glob.matches(&key.0))
    }

    /// The user has changed a key of the list. The page that is on its way may be older, so it does
    /// not count: a [`Self::request`] must follow.
    pub fn key_changed(&mut self, now: Instant) {
        self.ticket += 1;
        if !self.refresh && self.list.status().next_target(self.goal).is_none() && self.running {
            self.end(now);
        }
    }

    fn run(&mut self) {
        self.error = None;
        self.stopped = false;
        self.restarts = 0;
        let more = self.refresh || self.list.status().next_target(self.goal).is_some();
        self.running = more && self.shown;
        self.waiting = more && !self.shown;
    }

    fn end(&mut self, now: Instant) {
        self.running = false;
        self.ended = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use manta_core::keyvalue::KvKeyInfo;

    use super::*;

    fn page(names: std::ops::Range<usize>, next_cursor: Option<&str>) -> KvScanPage {
        KvScanPage {
            examined: 10_000,
            total_keys: 1_000_000,
            next_cursor: next_cursor.map(String::from),
            keys: names
                .map(|i| KvKeyInfo {
                    key: KvBytes(format!("key:{i}").into_bytes()),
                    kv_type: KvType::String,
                    ttl_ms: None,
                })
                .collect(),
            restart: false,
        }
    }

    /// Answers the request that `scan` has to make now.
    fn answer(scan: &mut KeyScan, page: Result<KvScanPage, String>) -> Loaded {
        let (ticket, _) = scan.request().expect("a request");
        scan.finish(ticket, page, Instant::now())
    }

    /// The cursor and the number of keys that `scan` asks for now.
    fn asks(scan: &mut KeyScan) -> Option<(Option<String>, usize)> {
        let (_, request) = scan.request()?;
        Some((request.cursor, request.target))
    }

    /// A shown tab that searched `*` and loaded 500 keys. The next page starts at `c1`.
    fn loaded() -> KeyScan {
        let mut scan = KeyScan::new(":".into());
        scan.show(true, Instant::now());
        scan.start("*".into(), None);
        answer(&mut scan, Ok(page(0..500, Some("c1"))));
        assert!(!scan.running());
        scan
    }

    fn c1(target: usize) -> Option<(Option<String>, usize)> {
        Some((Some("c1".into()), target))
    }

    const FROM_THE_START: Option<(Option<String>, usize)> = Some((None, 500));

    #[test]
    fn a_change_of_other_keys_needs_no_new_scan() {
        let mut scan = KeyScan::new(":".into());
        scan.start("user:*".into(), None);
        let key = |name: &str| KvBytes(name.into());
        assert!(!scan.searches(&[]));
        assert!(!scan.searches(&[key("job:1"), key("a:user:1")]));
        assert!(scan.searches(&[key("job:1"), key("user:1")]), "the new name");
    }

    #[test]
    fn a_refresh_keeps_the_keys_until_its_first_page() {
        let mut scan = loaded();
        scan.load_more(5_000);
        answer(&mut scan, Ok(page(500..5_500, Some("c2"))));
        let before = scan.list.status();

        assert!(!scan.start("*".into(), None), "nothing is cleared");
        assert_eq!(scan.list.status(), before);
        assert_eq!(asks(&mut scan), FROM_THE_START);
        let first = answer(&mut scan, Ok(page(7_000..7_200, Some("n1"))));
        assert_eq!((first, scan.list.status().loaded), (Loaded::Replaced, 200));
        assert_eq!(asks(&mut scan), Some((Some("n1".into()), 300)));
        let second = answer(&mut scan, Ok(page(7_200..7_500, Some("n2"))));
        assert_eq!((second, scan.list.status().loaded), (Loaded::Added, 500));
        assert_eq!(asks(&mut scan), None);
    }

    #[test]
    fn a_changed_cluster_is_scanned_again() {
        let changed = || KvScanPage { restart: true, ..page(0..0, None) };
        let mut scan = loaded();
        scan.start("key:*".into(), Some(KvType::String));
        answer(&mut scan, Ok(page(0..500, Some("c1"))));
        scan.load_more(5_000);
        answer(&mut scan, Ok(page(500..3_000, Some("c2"))));
        assert_eq!(scan.notice(), None);

        assert_eq!(answer(&mut scan, Ok(changed())), Loaded::Restarted);
        assert_eq!(scan.notice(), Some("The server may have changed. Scanning again."));
        assert_eq!(scan.list.status().loaded, 3_000, "the keys stay until the first page");
        let (ticket, request) = scan.request().unwrap();
        assert_eq!((request.cursor, request.type_filter), (None, Some(KvType::String)));
        assert_eq!(request.pattern, KvBytes("key:*".into()));
        // The scroll position stays, and as many keys come back.
        let first = scan.finish(ticket, Ok(page(0..500, Some("n1"))), Instant::now());
        assert_eq!((first, scan.list.status().loaded), (Loaded::Added, 500));
        assert_eq!(asks(&mut scan), Some((Some("n1".into()), 5_000)));
        answer(&mut scan, Ok(page(500..5_500, None)));
        assert!(!scan.running() && scan.notice().unwrap().ends_with("scanned again."));

        scan.start("key:*".into(), Some(KvType::String));
        assert_eq!(scan.notice(), None);
        for _ in 0..MAX_RESTARTS {
            assert_eq!(answer(&mut scan, Ok(changed())), Loaded::Restarted);
        }
        assert_eq!(answer(&mut scan, Ok(changed())), Loaded::Nothing);
        assert!(!scan.running() && scan.error.as_ref().unwrap().contains("start again too often"));
        assert_eq!(scan.list.status().loaded, 5_500);
        scan.retry();
        assert_eq!(asks(&mut scan), FROM_THE_START);
    }

    #[test]
    fn a_restart_that_brought_no_page_is_not_called_done() {
        let ends: [fn(&mut KeyScan); 3] = [
            |scan| scan.stop(Instant::now()),
            |scan| assert!(!scan.show(false, Instant::now())),
            |scan| assert_eq!(answer(scan, Err("gone".into())), Loaded::Nothing),
        ];
        for end in ends {
            let mut scan = loaded();
            scan.load_more(500);
            answer(&mut scan, Ok(KvScanPage { restart: true, ..page(0..0, None) }));
            assert!(scan.notice().is_some());
            end(&mut scan);
            assert_eq!((scan.running(), scan.notice()), (false, None));
        }
    }

    #[test]
    fn a_stopped_restart_goes_on_from_the_old_position() {
        let mut scan = loaded();
        scan.load_more(500);
        answer(&mut scan, Ok(KvScanPage { restart: true, ..page(0..0, None) }));
        scan.stop(Instant::now());
        scan.load_more(500);
        // The driver sees that the cluster is another one and asks for the restart again.
        assert_eq!(asks(&mut scan), c1(500));
    }

    #[test]
    fn a_complete_or_full_list_can_be_refreshed() {
        let mut scan = loaded();
        scan.load_more(5_000);
        answer(&mut scan, Ok(page(500..600, None)));
        scan.start("*".into(), None);
        assert_eq!(asks(&mut scan), FROM_THE_START);
    }

    #[test]
    fn another_search_clears_at_once() {
        for (pattern, kv_type) in [("user:*", None), ("*", Some(KvType::Hash))] {
            let mut scan = loaded();
            assert!(scan.start(pattern.into(), kv_type.clone()));
            assert_eq!(scan.list.status().loaded, 0);
            let (_, request) = scan.request().unwrap();
            assert_eq!(request.pattern, KvBytes(pattern.into()));
            assert_eq!((request.type_filter, request.cursor), (kv_type, None));
        }
    }

    #[test]
    fn retry_repeats_what_failed() {
        let mut scan = loaded();
        scan.start("*".into(), None);
        assert_eq!(answer(&mut scan, Err("gone".into())), Loaded::Nothing);
        assert_eq!(scan.error.as_deref(), Some("gone"));
        assert_eq!((scan.running(), scan.list.status().loaded), (false, 500));
        scan.retry();
        assert_eq!(scan.error, None);
        assert_eq!(asks(&mut scan), FROM_THE_START);

        let mut scan = loaded();
        scan.load_more(5_000);
        answer(&mut scan, Err("gone".into()));
        scan.retry();
        assert_eq!(asks(&mut scan), c1(5_000));
    }

    #[test]
    fn load_more_after_a_failed_or_stopped_refresh_continues_the_old_scan() {
        let mut failed = loaded();
        failed.start("*".into(), None);
        answer(&mut failed, Err("gone".into()));
        let mut stopped = loaded();
        stopped.start("*".into(), None);
        stopped.stop(Instant::now());
        for mut scan in [failed, stopped] {
            assert_eq!((scan.list.status().loaded, asks(&mut scan)), (500, None));
            scan.load_more(5_000);
            assert_eq!(asks(&mut scan), c1(5_000));
        }
    }

    #[test]
    fn the_answer_to_an_older_request_is_dropped() {
        let mut scan = loaded();
        scan.load_more(5_000);
        let (old, _) = scan.request().unwrap();
        scan.start("*".into(), None);
        let (new, _) = scan.request().unwrap();
        let late = scan.finish(old, Ok(page(500..600, None)), Instant::now());
        assert_eq!((late, scan.list.status().loaded), (Loaded::Nothing, 500));
        scan.stop(Instant::now());
        let late = scan.finish(new, Ok(page(500..600, None)), Instant::now());
        assert_eq!((late, scan.list.status().loaded), (Loaded::Nothing, 500));
    }

    #[test]
    fn the_first_scan_waits_until_the_tab_is_shown() {
        let mut scan = KeyScan::new(":".into());
        scan.start("*".into(), None);
        assert_eq!((scan.running(), asks(&mut scan)), (false, None));
        assert!(scan.show(true, Instant::now()));
        assert_eq!(asks(&mut scan), FROM_THE_START);
        // Hidden before the first page: the next time it starts again.
        assert!(!scan.show(false, Instant::now()));
        assert_eq!((scan.running(), asks(&mut scan)), (false, None));
        assert!(scan.show(true, Instant::now()));
        assert_eq!(asks(&mut scan), FROM_THE_START);
    }

    #[test]
    fn a_hidden_tab_stops_and_does_not_resume() {
        let mut more = loaded();
        more.load_more(5_000);
        let mut refresh = loaded();
        refresh.start("*".into(), None);
        for mut scan in [more, refresh] {
            assert!(!scan.show(false, Instant::now()));
            assert_eq!((scan.running(), asks(&mut scan)), (false, None));
            assert!(!scan.show(true, Instant::now()));
            assert_eq!((scan.running(), asks(&mut scan)), (false, None));
            assert_eq!(scan.list.status().loaded, 500);
            scan.load_more(5_000);
            assert_eq!(asks(&mut scan), c1(5_000));
        }
        // A page without a match is also a first page.
        let mut scan = loaded();
        scan.start("nothing*".into(), None);
        answer(&mut scan, Ok(page(0..0, Some("c1"))));
        assert!(scan.running());
        scan.show(false, Instant::now());
        assert!(!scan.show(true, Instant::now()));
        scan.load_more(5_000);
        assert_eq!(asks(&mut scan), c1(5_000));
    }

    #[test]
    fn a_stopped_first_scan_stays_stopped() {
        let mut scan = KeyScan::new(":".into());
        scan.show(true, Instant::now());
        scan.start("*".into(), None);
        scan.stop(Instant::now());
        scan.show(false, Instant::now());
        assert!(!scan.show(true, Instant::now()));
    }

    #[test]
    fn a_cleared_list_waits_for_the_new_connection() {
        let mut scan = loaded();
        scan.load_more(5_000);
        scan.show(false, Instant::now());
        scan.clear();
        assert_eq!(scan.list.status().loaded, 0);
        assert!(
            !scan.show(true, Instant::now()),
            "the old driver may still be there"
        );
        scan.start("*".into(), None);
        assert_eq!(asks(&mut scan), FROM_THE_START);
    }

    #[test]
    fn a_late_click_on_stop_does_nothing() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut ended = loaded();
        ended.load_more(5_000);
        assert_eq!(ended.press(start), Press::Stop);
        let (ticket, _) = ended.request().unwrap();
        ended.finish(ticket, Ok(page(500..600, None)), start);
        let mut failed = loaded();
        failed.load_more(5_000);
        let (ticket, _) = failed.request().unwrap();
        failed.finish(ticket, Err("gone".into()), start);
        // The second click of a double click.
        let mut stopped = loaded();
        stopped.load_more(5_000);
        stopped.stop(start);
        for scan in [ended, failed, stopped] {
            assert_eq!(scan.press(after(300)), Press::Nothing);
            assert_eq!(scan.press(after(600)), Press::Start);
        }
    }

    #[test]
    fn a_new_driver_loads_only_a_list_that_was_never_read() {
        let now = Instant::now();
        assert!(!loaded().wants_keys(), "it has keys");

        // Stopped, or hidden, before a key matched.
        for hide in [false, true] {
            let mut scan = KeyScan::new(":".into());
            scan.show(true, now);
            scan.start("*x*".into(), None);
            answer(&mut scan, Ok(page(0..0, Some("c1"))));
            assert!(scan.running());
            match hide {
                true => _ = scan.show(false, now),
                false => scan.stop(now),
            }
            assert!(!scan.wants_keys());
            // Its keys may be on the server that the new settings name.
            scan.clear();
            assert!(scan.wants_keys());
        }

        // Stopped before the first page.
        let mut scan = KeyScan::new(":".into());
        scan.show(true, now);
        scan.start("*".into(), None);
        assert!(scan.wants_keys(), "the old driver may never answer");
        scan.stop(now);
        assert!(!scan.wants_keys());

        // The server was away.
        scan.start("*".into(), None);
        answer(&mut scan, Err("refused".into()));
        assert!(scan.wants_keys());

        // There is nothing to find.
        scan.start("*".into(), None);
        answer(&mut scan, Ok(page(0..0, None)));
        assert!(!scan.wants_keys());
    }

    #[test]
    fn a_page_from_before_a_change_does_not_count() {
        let now = Instant::now();
        let mut scan = KeyScan::new(":".into());
        scan.show(true, now);
        scan.start("*".into(), None);
        let (first, _) = scan.request().unwrap();
        scan.finish(first, Ok(page(0..499, Some("7"))), now);
        let (stale, request) = scan.request().unwrap();
        // One key is missing, and the user adds it.
        assert_eq!(request.target, 1);
        scan.list.add(page(900..901, None).keys.remove(0), now);
        scan.key_changed(now);
        assert!(!scan.running());
        assert_eq!(
            scan.finish(stale, Ok(page(499..500, None)), now),
            Loaded::Nothing
        );

        // A page that is still needed is asked for again, from the same place.
        scan.load_more(10);
        let (stale, before) = scan.request().unwrap();
        scan.key_changed(now);
        let (again, after) = scan.request().unwrap();
        assert_eq!(before, after);
        assert_eq!(
            scan.finish(stale, Ok(page(0..1, None)), now),
            Loaded::Nothing
        );
        assert_eq!(
            scan.finish(again, Ok(page(499..500, None)), now),
            Loaded::Added
        );
    }
}
