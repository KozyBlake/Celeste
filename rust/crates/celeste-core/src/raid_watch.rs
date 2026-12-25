//! Tells a raid from a busy evening: many throwaway accounts arriving
//! together.
//!
//! In December 2026 a raid sent 86 accounts, each a few days old, through
//! one instance in waves of about forty. Every one of them set off its own
//! call-outs, and moderators had to work out from dozens of those that it
//! was one thing. This says it once.
//!
//! It counts accounts, not visits, by the times in VRChat's log. However
//! long the checks take, accounts that joined together are seen together.
//!
//! It reports and never acts. A world can write fake join lines, and real
//! newcomers can arrive with a friend's party, so a person decides.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use crate::trust_rank::TrustRank;

/// How close together the accounts have to join.
const WINDOW_SECONDS: i64 = 30;
/// Everybody already in an instance is logged as joining when you enter it,
/// so joins this soon after the first say nothing about when they came.
const ARRIVAL_SECONDS: i64 = 15;
/// A raid is over when none of its accounts has joined for this long. Timed
/// by a clock that is never put forward or back.
const QUIET: Duration = Duration::from_secs(180);
/// Longer than this is told as another raid, so one can't go on for ever.
const LONGEST: Duration = Duration::from_secs(60 * 60);
/// How long a join is remembered, for others from the same moment whose
/// checks took longer.
const REMEMBERED: Duration = Duration::from_secs(10 * 60);
/// Ids that fit the ban form, which holds 4000 characters.
const IDS_PER_LIST: usize = 90;
const NEW_ACCOUNT_DAYS: i32 = 7;
/// More than any raid; a world writing fake lines can't grow it further.
const MAX_ACCOUNTS: usize = 1000;

/// What the join checks found out about somebody.
#[derive(Debug, Clone, Copy)]
pub struct Arrival {
    pub account_age: Option<(i32, i32, i32)>,
    pub trust_rank: TrustRank,
    /// In a watched group of the malicious or nuisance kind.
    pub in_bad_group: bool,
}

impl Arrival {
    fn is_new(&self) -> bool {
        matches!(self.account_age, Some((0, 0, days)) if days <= NEW_ACCOUNT_DAYS)
    }

    fn is_suspect(&self) -> bool {
        self.is_new() || self.in_bad_group || matches!(self.trust_rank, TrustRank::Visitor | TrustRank::Nuisance)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raider {
    pub user_id: String,
    pub display_name: String,
    pub first_joined: NaiveDateTime,
    pub joins: usize,
    pub account_age: Option<(i32, i32, i32)>,
    pub trust_rank: TrustRank,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaidStart {
    pub accounts: usize,
    /// Between the first and the last of them, or `None` when they were in
    /// the instance before you were.
    pub seconds: Option<i64>,
}

impl RaidStart {
    fn within(seconds: i64) -> String {
        if seconds <= 1 { "a second".to_string() } else { format!("{seconds} seconds") }
    }

    /// For reading: `Possible raid: 10 new or low-rank accounts joined
    /// within 2 seconds.`
    pub fn written(&self) -> String {
        let accounts = self.accounts;
        match self.seconds {
            Some(seconds) => {
                format!("Possible raid: {accounts} new or low-rank accounts joined within {}.", Self::within(seconds))
            }
            None => format!("Possible raid: {accounts} accounts made in the last week are already in this instance."),
        }
    }

    /// The call-out, which stands in for one per account. Short, since the
    /// siren before it already says something is wrong.
    pub fn spoken(&self) -> String {
        let accounts = self.accounts;
        match self.seconds {
            Some(seconds) => format!("{accounts} new accounts joined within {}.", Self::within(seconds)),
            None => format!("{accounts} new accounts are already in this instance."),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RaidWatch {
    /// When the first join of this instance was logged.
    entered: Option<NaiveDateTime>,
    recent: VecDeque<Recent>,
    raid: Option<Raid>,
}

#[derive(Debug, Clone)]
struct Recent {
    raider: Raider,
    heard: Instant,
    /// In the raid's list already.
    listed: bool,
}

#[derive(Debug, Clone)]
struct Raid {
    accounts: Vec<Raider>,
    places: HashMap<String, usize>,
    began: Instant,
    last_join: Instant,
}

impl Raid {
    fn add(&mut self, raider: Raider) {
        match self.places.get(&raider.user_id) {
            Some(&place) => self.accounts[place].joins += raider.joins,
            None if self.accounts.len() < MAX_ACCOUNTS => {
                self.places.insert(raider.user_id.clone(), self.accounts.len());
                self.accounts.push(raider);
            }
            None => {}
        }
    }
}

impl RaidWatch {
    /// Notes anybody's join, whoever they are. The first one says when you
    /// entered.
    pub fn saw_join(&mut self, at: NaiveDateTime) {
        self.entered.get_or_insert(at);
    }

    /// Records a live join, `at` being its time in the log and `now` the
    /// time Celeste heard of it. Returns a raid when this is the join that
    /// makes it one, `threshold` accounts being enough.
    pub fn record_join(
        &mut self,
        user_id: &str,
        display_name: &str,
        at: NaiveDateTime,
        now: Instant,
        who: Arrival,
        threshold: usize,
    ) -> Option<RaidStart> {
        let entered = *self.entered.get_or_insert(at);
        // Before `entered` only when the clocks went back.
        let was_here = (0..ARRIVAL_SECONDS).contains(&(at - entered).num_seconds());
        // Low ranks are ordinary among people already in a busy instance;
        // this many accounts from the same week are not.
        if !(if was_here { who.is_new() } else { who.is_suspect() }) {
            return None;
        }
        self.recent.retain(|earlier| now.saturating_duration_since(earlier.heard) <= REMEMBERED);
        // The same join again, now that more is known about them.
        if self.recent.iter().any(|earlier| earlier.raider.user_id == user_id && earlier.raider.first_joined == at) {
            return None;
        }
        let raider = Raider {
            user_id: user_id.to_string(),
            display_name: display_name.to_string(),
            first_joined: at,
            joins: 1,
            account_age: who.account_age,
            trust_rank: who.trust_rank,
        };
        self.recent.push_back(Recent { raider, heard: now, listed: false });
        while self.recent.len() > MAX_ACCOUNTS {
            self.recent.pop_front();
        }

        if let Some(raid) = &mut self.raid {
            // Visitors come by on any evening. During a raid somebody new
            // only counts when others joined with them.
            let enough = (threshold / 2).max(3);
            if raid.places.contains_key(user_id) || joined_together(&self.recent, at, enough).is_some() {
                raid.last_join = now;
                take_burst(&mut self.recent, at, user_id, raid);
            }
            return None;
        }

        let (accounts, first) = joined_together(&self.recent, at, threshold.max(2))?;
        let mut raid = Raid { accounts: Vec::new(), places: HashMap::new(), began: now, last_join: now };
        take_burst(&mut self.recent, at, user_id, &mut raid);
        self.raid = Some(raid);
        Some(RaidStart { accounts, seconds: (!was_here).then_some((at - first).num_seconds().max(0)) })
    }

    pub fn is_active(&self) -> bool {
        self.raid.is_some()
    }

    /// Whether this account is part of the raid going on now.
    pub fn is_raider(&self, user_id: &str) -> bool {
        self.raid.as_ref().is_some_and(|raid| raid.places.contains_key(user_id))
    }

    /// The accounts so far, in the order they came.
    pub fn accounts(&self) -> &[Raider] {
        self.raid.as_ref().map_or(&[], |raid| &raid.accounts)
    }

    /// Ends the raid if it has been quiet for long enough, or has gone on
    /// for too long to be one raid.
    pub fn end_if_over(&mut self, now: Instant) -> Option<Vec<Raider>> {
        let raid = self.raid.as_ref()?;
        let over = now.saturating_duration_since(raid.last_join) >= QUIET
            || now.saturating_duration_since(raid.began) >= LONGEST;
        over.then(|| self.end()).flatten()
    }

    /// Ends the raid now. Another one has to be new joins again.
    pub fn end(&mut self) -> Option<Vec<Raider>> {
        self.raid.take().map(|raid| {
            self.recent.clear();
            raid.accounts
        })
    }
}

/// How many accounts joined within one window that `at` is part of, and
/// when the first of them did, if they are at least `enough`.
fn joined_together(recent: &VecDeque<Recent>, at: NaiveDateTime, enough: usize) -> Option<(usize, NaiveDateTime)> {
    let near = |other: NaiveDateTime| (at - other).num_seconds().abs() <= WINDOW_SECONDS;
    let times: BTreeSet<_> = recent.iter().map(|join| join.raider.first_joined).filter(|time| near(*time)).collect();
    times.into_iter().take_while(|first| *first <= at).find_map(|first| {
        let accounts: HashSet<_> = recent
            .iter()
            .filter(|join| (0..=WINDOW_SECONDS).contains(&(join.raider.first_joined - first).num_seconds()))
            .map(|join| join.raider.user_id.as_str())
            .collect();
        (accounts.len() >= enough).then_some((accounts.len(), first))
    })
}

/// Puts this account, and everybody who joined around the same time, on the
/// raid's list.
fn take_burst(recent: &mut VecDeque<Recent>, at: NaiveDateTime, user_id: &str, raid: &mut Raid) {
    let returning = raid.places.contains_key(user_id);
    for join in recent.iter_mut().filter(|join| !join.listed) {
        let together = (at - join.raider.first_joined).num_seconds().abs() <= WINDOW_SECONDS;
        // One of them coming back says nothing about who else is here.
        if join.raider.user_id == user_id || (together && !returning) {
            join.listed = true;
            raid.add(join.raider.clone());
        }
    }
}

/// Every account's id, one to a line, for `/vrchat-user-ban-multi`, as many
/// lists as its form needs. Names are left out: one could be read as an id
/// there.
pub fn id_lists(accounts: &[Raider]) -> Vec<String> {
    accounts
        .chunks(IDS_PER_LIST)
        .map(|chunk| chunk.iter().map(|raider| format!("{}\n", raider.user_id)).collect())
        .collect()
}

/// Deletes the lists of all but the last raids, which are the ones anybody
/// goes back to.
pub fn forget_old_lists(folder: &std::path::Path) {
    const FILES_KEPT: usize = 200;
    let mut lists: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("raid-")))
        .collect();
    // Named by when they began.
    lists.sort();
    for old in lists.iter().rev().skip(FILES_KEPT) {
        if let Err(error) = std::fs::remove_file(old) {
            tracing::debug!(%error, "Could not delete the list of an old raid");
        }
    }
}

/// A name as one cell. Spreadsheet programs run a cell that starts like a
/// formula, and people choose their own names.
fn cell(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if name.trim_start().starts_with(['=', '+', '-', '@']) { format!("'{name}") } else { name }
}

/// The same accounts with what is known about them, as tab-separated text.
pub fn details(accounts: &[Raider]) -> String {
    let mut text = String::from("user id\tname\tfirst joined\tjoins\taccount age\trank\n");
    for raider in accounts {
        let name = cell(&raider.display_name);
        let age = raider.account_age.map_or_else(|| "unknown".to_string(), |(y, m, d)| format!("{y}y {m}m {d}d"));
        text.push_str(&format!(
            "{}\t{name}\t{}\t{}\t{age}\t{}\n",
            raider.user_id,
            raider.first_joined.format("%Y-%m-%d %H:%M:%S"),
            raider.joins,
            raider.trust_rank.label(),
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap().naive_utc()
    }

    /// The same moment on the clock that is never changed.
    fn heard(seconds: i64) -> Instant {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *START.get_or_init(Instant::now) + Duration::from_secs(seconds as u64)
    }

    const NEW: Arrival = Arrival { account_age: Some((0, 0, 2)), trust_rank: TrustRank::Visitor, in_bad_group: false };
    const OLD_VISITOR: Arrival = Arrival { account_age: Some((1, 0, 0)), ..NEW };
    const KNOWN: Arrival = Arrival { account_age: Some((3, 0, 0)), trust_rank: TrustRank::Known, in_bad_group: false };

    /// An instance entered long enough ago that joins are really joins.
    fn settled() -> RaidWatch {
        let mut watch = RaidWatch::default();
        watch.saw_join(at(0));
        watch
    }

    fn join(watch: &mut RaidWatch, number: usize, seconds: i64, who: Arrival) -> Option<RaidStart> {
        watch.record_join(&format!("usr_{number}"), &format!("bot{number}"), at(seconds), heard(seconds), who, 10)
    }

    #[test]
    fn many_throwaway_accounts_together_are_a_raid_said_once() {
        let mut watch = settled();
        let started: Vec<_> = (0..86).filter_map(|n| join(&mut watch, n, 1000 + n as i64 / 40, NEW)).collect();
        assert_eq!(started, [RaidStart { accounts: 10, seconds: Some(0) }]);
        assert_eq!(watch.accounts().len(), 86);
        assert!(watch.is_raider("usr_0") && watch.is_raider("usr_85") && !watch.is_raider("me"));
        assert_eq!(
            started[0].spoken(),
            "10 new accounts joined within a second."
        );
    }

    #[test]
    fn waves_count_the_same_accounts_once() {
        let mut watch = settled();
        for wave in 0..5 {
            for n in 0..9 {
                assert_eq!(join(&mut watch, n, 1000 + wave, NEW), None, "nine accounts, however often");
            }
        }
        assert!(join(&mut watch, 9, 1005, NEW).is_some());
        assert_eq!(watch.accounts().len(), 10);
        assert_eq!(watch.accounts()[0].joins, 5);
    }

    #[test]
    fn a_busy_evening_is_not_a_raid() {
        let mut watch = settled();
        assert!((0..60).all(|n| join(&mut watch, n, 1000, KNOWN).is_none()), "a crowd of regulars");
        assert!((100..160).all(|n| join(&mut watch, n, 2000 + 10 * n as i64, NEW).is_none()), "one every ten seconds");
    }

    /// Everyone already there is logged as joining when you enter.
    #[test]
    fn entering_a_full_instance_is_not_a_raid_unless_the_accounts_are_new() {
        let mut watch = RaidWatch::default();
        assert!((0..40).all(|n| join(&mut watch, n, 1, OLD_VISITOR).is_none()));
        let started = (100..140).find_map(|n| join(&mut watch, n, 2, NEW)).unwrap();
        assert_eq!(started.seconds, None);
        assert_eq!(started.spoken(), "10 new accounts are already in this instance.");
        assert_eq!(started.written(), "Possible raid: 10 accounts made in the last week are already in this instance.");
    }

    #[test]
    fn a_raid_ends_when_its_accounts_stop_coming() {
        let mut watch = settled();
        for n in 0..20 {
            join(&mut watch, n, 1000, NEW);
        }
        assert_eq!(watch.end_if_over(heard(1100)), None);
        join(&mut watch, 3, 1150, NEW);
        assert_eq!(watch.end_if_over(heard(1300)), None, "one of them came back");
        assert_eq!(watch.end_if_over(heard(1330)).unwrap().len(), 20);
        assert!(!watch.is_active());
        assert_eq!(watch.end(), None);
    }

    /// One ordinary Visitor every couple of minutes used to keep a raid open
    /// all evening, and put each of them on its list.
    #[test]
    fn people_passing_by_neither_join_a_raid_nor_keep_it_going() {
        let mut watch = settled();
        for n in 0..10 {
            join(&mut watch, n, 1000, NEW);
        }
        assert!(watch.is_active());
        for n in 0..2 {
            join(&mut watch, 100 + n, 1100 + 60 * n as i64, OLD_VISITOR);
        }
        assert_eq!(watch.accounts().len(), 10);
        assert_eq!(watch.end_if_over(heard(1185)).unwrap().len(), 10);
    }

    #[test]
    fn the_next_wave_counts_even_when_the_accounts_are_new_ones() {
        let mut watch = settled();
        for n in 0..10 {
            join(&mut watch, n, 1000, NEW);
        }
        for n in 20..26 {
            join(&mut watch, n, 1150, NEW);
        }
        assert_eq!(watch.accounts().len(), 16, "all six, once five had come together");
        assert_eq!(watch.end_if_over(heard(1200)), None);
        assert!(watch.end_if_over(heard(1330)).is_some());
    }

    #[test]
    fn a_raid_that_never_stops_is_closed_and_told_again() {
        let mut watch = settled();
        for minute in 0..60 {
            for n in 0..12 {
                join(&mut watch, n, 1000 + 60 * minute, NEW);
            }
            assert_eq!(watch.end_if_over(heard(1000 + 60 * minute)), None);
        }
        assert_eq!(watch.end_if_over(heard(1000 + 60 * 60)).unwrap().len(), 12);
        assert_eq!(join(&mut watch, 0, 4700, NEW), None, "not from the joins already told");
        assert!((1..12).any(|n| join(&mut watch, n, 4700, NEW).is_some()));
    }

    /// Clocks going forward ended a raid on the spot, and going back kept it
    /// open for an hour more.
    #[test]
    fn changing_the_clocks_does_not_change_how_long_a_raid_lasts() {
        for shift in [3600, -3600] {
            let mut watch = settled();
            for n in 0..10 {
                join(&mut watch, n, 5000, NEW);
            }
            watch.record_join("usr_3", "bot3", at(5060 + shift), heard(5060), NEW, 10);
            assert_eq!(watch.end_if_over(heard(5200)), None);
            assert!(watch.end_if_over(heard(5240)).is_some());
            // Low ranks count again at once, whatever the clock now says.
            let started = (20..30).any(|n| {
                watch.record_join(&format!("usr_{n}"), "bot", at(5300 + shift), heard(5300), OLD_VISITOR, 10).is_some()
            });
            assert!(started);
        }
    }

    /// Some answers come a minute later than others.
    #[test]
    fn late_answers_count_from_when_they_joined_and_only_once() {
        let mut watch = settled();
        for n in 0..9 {
            join(&mut watch, n, 1000, NEW);
        }
        assert_eq!(watch.record_join("usr_3", "bot3", at(1000), heard(1070), NEW, 10), None);
        assert_eq!(watch.record_join("usr_50", "x", at(1071), heard(1071), NEW, 10), None, "a minute later is not together");
        assert!(watch.record_join("usr_9", "bot9", at(1000), heard(1080), NEW, 10).is_some());
        assert_eq!(watch.accounts().len(), 10);
        assert!(watch.accounts().iter().all(|raider| raider.joins == 1));
    }

    #[test]
    fn every_id_list_fits_the_ban_form() {
        let accounts: Vec<_> = (0..200)
            .map(|n| Raider {
                user_id: format!("usr_{n:08}-aaaa-bbbb-cccc-dddddddddddd"),
                display_name: String::new(),
                first_joined: at(0),
                joins: 1,
                account_age: None,
                trust_rank: TrustRank::Unknown,
            })
            .collect();
        let lists = id_lists(&accounts);
        assert_eq!(lists.iter().map(|list| list.lines().count()).collect::<Vec<_>>(), [90, 90, 20]);
        assert!(lists.iter().all(|list| list.len() <= 4000));
    }

    #[test]
    fn the_lists_hold_one_account_to_a_line() {
        let mut watch = settled();
        for n in 0..10 {
            watch.record_join(&format!("usr_{n}"), "a\tb\nc", at(1000), heard(1000), NEW, 10);
        }
        assert_eq!(id_lists(watch.accounts())[0].lines().count(), 10);
        let details = details(watch.accounts());
        assert_eq!(details.lines().count(), 11);
        assert!(details.lines().all(|line| line.split('\t').count() == 6));
    }

    #[test]
    fn only_the_last_hundred_raids_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for number in 0..110 {
            for kind in ["ids.txt", "details.tsv"] {
                std::fs::write(dir.path().join(format!("raid-2026-01-01-{number:06}-{kind}")), "x").unwrap();
            }
        }
        std::fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        forget_old_lists(dir.path());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 201);
        assert!(!dir.path().join("raid-2026-01-01-000009-ids.txt").exists());
        assert!(dir.path().join("raid-2026-01-01-000010-ids.txt").exists());
    }

    #[test]
    fn a_name_is_never_a_formula() {
        assert_eq!(cell("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(cell(" @x"), "' @x");
        assert_eq!(cell("Blake-B"), "Blake-B");
    }
}
