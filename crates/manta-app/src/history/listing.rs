//! The History list: loaded runs under day headers, the selected run and paging.

use std::fmt::Display;

use chrono::TimeZone;

use super::format::day_label;
use super::{PAGE, Run};

/// The list asks for the next page once it shows an item this close to its end.
pub const LOAD_MORE_MARGIN: usize = 20;

/// A row of the History list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A day header (`TODAY`, `YESTERDAY`, a date).
    Day(String),
    /// The run at this index of [`Listing::runs`].
    Run(usize),
}

/// The runs loaded so far (newest first), their rows and the selected run.
#[derive(Debug, Default)]
pub struct Listing {
    runs: Vec<Run>,
    items: Vec<Item>,
    selected: Option<i64>,
    exhausted: bool,
}

impl Listing {
    /// Shows `runs` (the first page of a query that asked for `requested`). The selected run
    /// stays selected when it is still there; otherwise the first run is.
    pub fn replace<Tz: TimeZone>(&mut self, runs: Vec<Run>, requested: usize, now_ms: u64, tz: &Tz)
    where
        Tz::Offset: Display,
    {
        self.exhausted = runs.len() < requested;
        self.runs = runs;
        self.rebuild(now_ms, tz);
        let kept = self
            .selected
            .is_some_and(|id| self.runs.iter().any(|r| r.id == id));
        if !kept {
            self.selected = self.runs.first().map(|r| r.id);
        }
    }

    /// Adds the next page (a query that asked for `requested`).
    pub fn append<Tz: TimeZone>(&mut self, runs: Vec<Run>, requested: usize, now_ms: u64, tz: &Tz)
    where
        Tz::Offset: Display,
    {
        self.exhausted = runs.len() < requested;
        self.runs.extend(runs);
        self.rebuild(now_ms, tz);
        if self.selected.is_none() {
            self.selected = self.runs.first().map(|r| r.id);
        }
    }

    fn rebuild<Tz: TimeZone>(&mut self, now_ms: u64, tz: &Tz)
    where
        Tz::Offset: Display,
    {
        self.items.clear();
        let mut day = None;
        for (i, run) in self.runs.iter().enumerate() {
            let label = day_label(run.at_ms, now_ms, tz);
            if day.as_ref() != Some(&label) {
                self.items.push(Item::Day(label.clone()));
                day = Some(label);
            }
            self.items.push(Item::Run(i));
        }
    }

    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    fn selected_index(&self) -> Option<usize> {
        let id = self.selected?;
        self.runs.iter().position(|r| r.id == id)
    }

    pub fn selected(&self) -> Option<&Run> {
        self.selected_index().map(|i| &self.runs[i])
    }

    /// The row of the selected run.
    pub fn selected_item(&self) -> Option<usize> {
        let index = self.selected_index()?;
        self.items.iter().position(|item| *item == Item::Run(index))
    }

    pub fn select(&mut self, id: i64) {
        if self.runs.iter().any(|r| r.id == id) {
            self.selected = Some(id);
        }
    }

    /// Moves the selection by `delta` runs (day headers are not selectable), stopping at the
    /// first and last run.
    pub fn move_selection(&mut self, delta: isize) {
        let Some(last) = self.runs.len().checked_sub(1) else {
            return;
        };
        let target = match self.selected_index() {
            Some(i) => i.saturating_add_signed(delta).min(last),
            None => 0,
        };
        self.selected = Some(self.runs[target].id);
    }

    /// The row showing run `id`.
    pub fn item_of_run(&self, id: i64) -> Option<usize> {
        let index = self.runs.iter().position(|r| r.id == id)?;
        self.items.iter().position(|item| *item == Item::Run(index))
    }

    /// The run a row stands for: its own, or for a day header the first run under it.
    pub fn run_at_item(&self, ix: usize) -> Option<i64> {
        self.items[ix.min(self.items.len())..]
            .iter()
            .find_map(|item| match item {
                Item::Run(i) => Some(self.runs[*i].id),
                Item::Day(_) => None,
            })
            .filter(|_| ix < self.items.len())
    }

    /// Drops run `id` from the list and returns the rows that went (its own, and its day's
    /// header when it was the last run of that day); when it was selected, the next run (else
    /// the previous one) is selected instead.
    pub fn remove(&mut self, id: i64) -> Option<std::ops::Range<usize>> {
        let pos = self.runs.iter().position(|r| r.id == id)?;
        let row = self.items.iter().position(|item| *item == Item::Run(pos))?;
        self.runs.remove(pos);
        let before = self.items.len();
        let mut items = Vec::with_capacity(before);
        for item in self.items.drain(..) {
            match item {
                Item::Run(i) if i == pos => {}
                Item::Run(i) if i > pos => items.push(Item::Run(i - 1)),
                item => items.push(item),
            }
        }
        // A day left without runs loses its header.
        let empty_day = |i: usize, items: &[Item]| {
            matches!(items[i], Item::Day(_)) && !matches!(items.get(i + 1), Some(Item::Run(_)))
        };
        let kept: Vec<Item> = (0..items.len())
            .filter(|&i| !empty_day(i, &items))
            .map(|i| items[i].clone())
            .collect();
        let dropped = before - kept.len();
        self.items = kept;
        if self.selected == Some(id) {
            self.selected = self
                .runs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| self.runs.get(p)))
                .map(|r| r.id);
        }
        // The run's row and, when it emptied its day, the header just above it.
        Some(row + 1 - dropped..row + 1)
    }

    /// How many runs a reload asks for: one page for a fresh list (just opened, or a new
    /// filter), else as many as are loaded now so the list keeps its length.
    pub fn reload_limit(&self, fresh: bool) -> usize {
        if fresh {
            PAGE
        } else {
            PAGE.max(self.runs.len())
        }
    }

    /// Whether every matching run is loaded.
    pub fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    /// Whether the next page should load, given the last row on screen.
    pub fn needs_more(&self, last_visible_item: usize) -> bool {
        !self.exhausted && last_visible_item + LOAD_MORE_MARGIN >= self.items.len()
    }
}

/// The loads in flight for a list: a reload, or the next page. A result lands only while it
/// is still the latest, and a page never starts while a reload is pending (it would be cut from
/// the old list and land on the new one).
#[derive(Debug, Default)]
pub struct Loads {
    generation: u64,
    reloading: bool,
    paging: bool,
}

impl Loads {
    /// Starts a reload; anything in flight becomes stale. Returns its generation.
    pub fn begin_reload(&mut self) -> u64 {
        self.generation += 1;
        self.reloading = true;
        self.paging = false;
        self.generation
    }

    /// Whether the reload of `generation` is still the latest (if so, it is over).
    pub fn finish_reload(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.reloading = false;
        true
    }

    /// Starts loading the next page, unless a reload or another page is in flight.
    pub fn begin_more(&mut self) -> Option<u64> {
        if self.reloading || self.paging {
            return None;
        }
        self.paging = true;
        Some(self.generation)
    }

    /// Whether the page of `generation` is still wanted (if so, it is over).
    pub fn finish_more(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.paging = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Outcome, PAGE, Run, Source};
    use chrono::FixedOffset;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn at(d: u32, h: u32) -> u64 {
        tz().with_ymd_and_hms(2026, 11, d, h, 0, 0)
            .unwrap()
            .timestamp_millis() as u64
    }

    fn r(id: i64, at_ms: u64) -> Run {
        Run {
            id,
            connection_id: "c1".into(),
            connection_name: String::new(),
            database: "a".into(),
            source: Source::Query,
            sql: format!("q{id}"),
            at_ms,
            duration_ms: 1,
            outcome: Outcome::Rows(1),
        }
    }

    fn ids(l: &Listing) -> Vec<i64> {
        l.runs().iter().map(|r| r.id).collect()
    }

    #[test]
    fn groups_by_day_and_selects_the_first_run() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(
            vec![r(5, at(28, 9)), r(4, at(28, 8)), r(3, at(27, 20))],
            10,
            now,
            &tz(),
        );
        assert_eq!(
            l.items(),
            [
                Item::Day("TODAY".into()),
                Item::Run(0),
                Item::Run(1),
                Item::Day("YESTERDAY".into()),
                Item::Run(2),
            ]
        );
        assert_eq!(
            (l.selected().map(|r| r.id), l.selected_item()),
            (Some(5), Some(1))
        );
        assert!(l.is_exhausted());
    }

    #[test]
    fn moving_skips_headers_and_clamps() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(
            vec![r(5, at(28, 9)), r(4, at(28, 8)), r(3, at(27, 20))],
            10,
            now,
            &tz(),
        );
        l.move_selection(1);
        l.move_selection(1);
        assert_eq!((l.selected().unwrap().id, l.selected_item()), (3, Some(4)));
        l.move_selection(1);
        assert_eq!(l.selected().unwrap().id, 3);
        l.move_selection(-5);
        assert_eq!(l.selected().unwrap().id, 5);
    }

    #[test]
    fn replace_keeps_the_selection() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(vec![r(5, at(28, 9)), r(4, at(28, 8))], 10, now, &tz());
        l.select(4);
        l.replace(
            vec![r(6, at(28, 9)), r(5, at(28, 9)), r(4, at(28, 8))],
            10,
            now,
            &tz(),
        );
        assert_eq!(l.selected().unwrap().id, 4);
        l.replace(vec![r(6, at(28, 9))], 10, now, &tz());
        assert_eq!(l.selected().unwrap().id, 6);
        l.replace(Vec::new(), 10, now, &tz());
        assert_eq!((l.selected(), l.items().len()), (None, 0));
        l.move_selection(1);
    }

    #[test]
    fn remove_moves_the_selection_to_a_neighbour() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(
            vec![r(5, at(28, 9)), r(4, at(28, 8)), r(3, at(28, 7))],
            10,
            now,
            &tz(),
        );
        l.select(4);
        l.remove(4);
        assert_eq!((ids(&l), l.selected().unwrap().id), (vec![5, 3], 3));
        l.remove(3);
        assert_eq!(l.selected().unwrap().id, 5);
    }

    #[test]
    fn remove_reports_the_rows_it_dropped() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(
            vec![r(5, at(28, 9)), r(4, at(28, 8)), r(3, at(27, 20))],
            10,
            now,
            &tz(),
        );
        // TODAY, 5, 4, YESTERDAY, 3: a run of a day with others is one row...
        assert_eq!(l.remove(4), Some(2..3));
        // ...the last run of a day takes its header with it.
        assert_eq!(l.remove(3), Some(2..4));
        assert_eq!(l.items(), [Item::Day("TODAY".into()), Item::Run(0)]);
        assert_eq!(l.remove(99), None);
    }

    #[test]
    fn rows_map_to_runs_and_back() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(
            vec![r(5, at(28, 9)), r(4, at(28, 8)), r(3, at(27, 20))],
            10,
            now,
            &tz(),
        );
        assert_eq!(l.item_of_run(3), Some(4));
        assert_eq!(l.item_of_run(99), None);
        // A day header stands for the first run under it.
        assert_eq!(l.run_at_item(0), Some(5));
        assert_eq!(l.run_at_item(3), Some(3));
        assert_eq!(l.run_at_item(2), Some(4));
        assert_eq!(l.run_at_item(9), None);
    }

    #[test]
    fn a_page_waits_for_a_pending_reload() {
        let mut loads = Loads::default();
        let first = loads.begin_reload();
        // The reload is still in flight: a page from the old list would land on the new one.
        assert_eq!(loads.begin_more(), None);
        assert!(loads.finish_reload(first));
        let page = loads.begin_more().unwrap();
        assert_eq!(loads.begin_more(), None, "one page at a time");
        let second = loads.begin_reload();
        assert!(!loads.finish_more(page), "a reload makes the page stale");
        assert!(!loads.finish_reload(first));
        assert!(loads.finish_reload(second));
        assert!(loads.begin_more().is_some());
    }

    #[test]
    fn a_fresh_list_reloads_one_page() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace((0..250).map(|i| r(i, at(28, 9))).collect(), 300, now, &tz());
        assert_eq!(l.reload_limit(false), 250);
        assert_eq!(l.reload_limit(true), PAGE);
        assert_eq!(Listing::default().reload_limit(false), PAGE);
    }

    #[test]
    fn pages_append_without_repeating_the_day() {
        let now = at(28, 10);
        let mut l = Listing::default();
        l.replace(vec![r(5, at(28, 9)), r(4, at(28, 8))], 2, now, &tz());
        assert!(!l.is_exhausted());
        assert!(l.needs_more(l.items().len() - 1));
        l.append(vec![r(3, at(28, 7))], 2, now, &tz());
        assert_eq!(
            l.items()
                .iter()
                .filter(|i| matches!(i, Item::Day(_)))
                .count(),
            1
        );
        assert!(l.is_exhausted());
        assert!(!l.needs_more(l.items().len() - 1));
    }
}
