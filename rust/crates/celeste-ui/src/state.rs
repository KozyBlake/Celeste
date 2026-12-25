//! The data model behind [`celeste_core::ui::CelesteUi`] — Java's
//! `ScarletUI`'s player table, status bar, CLI output and announcement
//! state, minus Swing.
//!
//! The player row type itself ([`celeste_core::ui::ConnectedPlayer`]) lives
//! in `celeste-core` alongside the trait, so the ported event listener can
//! drive a UI without depending on this GUI crate — the same split Java has
//! between `IScarletUI` and `ScarletUI`.
//!
//! A fresh instance always starts empty: players only ever appear from real
//! join events, and `clear_instance()` empties it again. There is no seeded
//! or sample data anywhere (guarded by `fresh_state_has_no_seeded_players`).

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::NaiveDateTime;
use celeste_core::ui::{compare_players, ConnectedPlayer, InstanceState, PlayerJoin, CelesteUi};

/// One line of CLI tab output, matching `appendCliOutput`.
#[derive(Debug, Clone)]
pub struct CliLine(pub String);

/// A `player_update` that arrived before its row existed.
///
/// Port of `ScarletUI.pendingUpdates`: an update for an unknown id is queued
/// and replayed when that player's row is created, rather than dropped. The
/// previous Rust version dropped them silently, which loses exactly the
/// updates that matter most — an avatar switch logged in the same catch-up
/// batch as the join it belongs to.
type PendingUpdate = Box<dyn FnMut(&mut ConnectedPlayer) + Send>;

#[derive(Default)]
pub struct UiStateInner {
    pub connection_status: String,
    /// Why the last TTS announcement didn't reach Discord voice, if it
    /// didn't. Shown in the status bar so a misrouted announcement is
    /// visible in the app instead of only in the log.
    pub tts_status: Option<String>,
    /// The configured group's display name, resolved once in the
    /// background. The window title shows it so a second monitor answers
    /// "which group is this watching?" without clicking anything.
    pub group_name: Option<String>,
    pub players: HashMap<String, ConnectedPlayer>,
    /// Display order, kept separate from the map so `fire_sort` can reorder
    /// without touching player data — Java's "resort the table model" step.
    pub player_order: Vec<String>,
    pending_updates: HashMap<String, Vec<PendingUpdate>>,
    /// Bumped whenever a row's contents change or rows come and go, so the
    /// window can skip work that only needs redoing when the roster changed
    /// (looking for characters the loaded fonts cannot draw) instead of
    /// repeating it over every player on every frame.
    roster_revision: u64,
    /// The instance the local VRChat client is currently in, if any.
    pub instance: Option<InstanceState>,
    /// Set when a VRChat session ended without shutting down cleanly, so
    /// the window can put the last avatar load in front of the person.
    pub crash_report: Option<celeste_core::crash_watch::CrashReport>,
    /// What the user asked for that failed, until they have seen it.
    failures: Vec<String>,
    pub ui_scale: f32,
    pub cli_log: Vec<CliLine>,
    pub tts_enabled: bool,
}

/// How many console lines are kept. The console used to keep every line for
/// as long as Celeste ran -- a join, a leave and every video anyone loads --
/// and the tab lays out each of them on every frame it is open, so both the
/// memory held and the cost of drawing grew for the whole session.
pub const CLI_LOG_LIMIT: usize = 2_000;
/// How far past the limit the console may run before it is trimmed back.
const CLI_LOG_TRIM: usize = 200;

/// Cheap to clone (an `Arc` internally) so the render loop, the log-event
/// pipeline and background tasks can all hold a handle.
#[derive(Clone)]
pub struct UiState(std::sync::Arc<Mutex<UiStateInner>>);

impl Default for UiState {
    fn default() -> Self {
        UiState(std::sync::Arc::new(Mutex::new(UiStateInner { tts_enabled: true, ..Default::default() })))
    }
}

impl UiState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Port of `playerJoin`. Unlike Java this does no VRChat lookup of its
    /// own — the caller resolves the profile fields (see
    /// [`celeste_core::ui`]'s module docs) and passes them in.
    pub fn player_join(&self, _initial_preamble: bool, join: PlayerJoin) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let PlayerJoin {
            id,
            name,
            joined,
            advisory,
            text_color,
            priority,
            is_rejoin_from_prev,
            account_age,
            trust_rank,
            pronouns,
            pronouns_flagged,
            age_verification_status,
            avatar_name,
            avatar_info,
            watched_memberships,
            raider,
        } = join;

        match inner.players.get_mut(&id) {
            Some(player) => {
                player.name = name;
                // A rejoin of the same instance keeps the original join
                // time, so the table doesn't reset how long they've been
                // around (Java's `if (!isRejoinFromPrev)`).
                if !is_rejoin_from_prev {
                    player.joined = joined;
                }
                player.account_age = account_age;
                player.left = None;
                player.set_base_advisory(advisory, text_color, priority);
                player.age_verification_status = age_verification_status;
                player.trust_rank = trust_rank;
                player.pronouns = pronouns;
                player.pronouns_flagged = pronouns_flagged;
                player.is_rejoin_from_prev = is_rejoin_from_prev;
                player.raider |= raider;
                player.kicked = false;
                player.set_vote_kick(false);
                if avatar_name.is_some() {
                    player.avatar_name = avatar_name;
                }
                if avatar_info.is_some() {
                    player.avatar_info = avatar_info;
                }
                // An empty list means the check could not look, not that
                // they are in nothing; don't erase a standing we already
                // have (see `watched_groups_of`'s Option).
                if !watched_memberships.is_empty() {
                    player.watched_memberships = watched_memberships;
                }
            }
            None => {
                let mut player = ConnectedPlayer::new(id.clone(), name, joined);
                player.account_age = account_age;
                player.set_base_advisory(advisory, text_color, priority);
                player.age_verification_status = age_verification_status;
                player.trust_rank = trust_rank;
                player.pronouns = pronouns;
                player.pronouns_flagged = pronouns_flagged;
                player.is_rejoin_from_prev = is_rejoin_from_prev;
                player.avatar_name = avatar_name;
                player.avatar_info = avatar_info;
                player.watched_memberships = watched_memberships;
                player.raider = raider;
                inner.player_order.push(id.clone());
                inner.players.insert(id.clone(), player);
            }
        }
        inner.roster_revision = inner.roster_revision.wrapping_add(1);
        Self::apply_pending(&mut inner, &id);
    }

    /// Port of `playerUpdate`, including its pending-update queue for rows
    /// that don't exist yet.
    ///
    /// Port of `ScarletUI.playerUpdate`. Java re-sorts after applying a live
    /// update:
    ///
    /// ```java
    /// update.invoke(player);
    /// if (visible) { propstable.updateEntry(player);
    ///                if (!initialPreamble) this.fireSort(); }
    /// ```
    ///
    /// (`ScarletUI.java:305-312`). Without that, an update that changes a
    /// player's sort priority — switching into a watched avatar being the
    /// one that matters — leaves them sitting wherever they were when they
    /// joined, instead of rising to the top where the advisory is visible.
    /// The preamble is exempt in Java because it sorts once at the end
    /// rather than per catch-up line.
    pub fn player_update(&self, initial_preamble: bool, id: &str, update: impl FnMut(&mut ConnectedPlayer) + Send + 'static) {
        let mut update = update;
        let applied = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            match inner.players.get_mut(id) {
                Some(player) => {
                    update(player);
                    inner.roster_revision = inner.roster_revision.wrapping_add(1);
                    true
                }
                None => {
                    // Still queued for when the player does appear; the
                    // join path sorts after draining these.
                    inner.pending_updates.entry(id.to_string()).or_default().push(Box::new(update));
                    false
                }
            }
        };
        if applied && !initial_preamble {
            self.fire_sort();
        }
    }

    fn apply_pending(inner: &mut UiStateInner, id: &str) {
        let Some(mut queued) = inner.pending_updates.remove(id) else { return };
        if let Some(player) = inner.players.get_mut(id) {
            for update in queued.iter_mut() {
                update(player);
            }
        }
    }

    /// Port of `playerLeave`. A leave for an unknown id still creates the
    /// row, as Java does, so a player who joined before Celeste started is
    /// still accounted for in the session totals.
    pub fn player_leave(&self, _initial_preamble: bool, id: &str, name: &str, left: NaiveDateTime) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match inner.players.get_mut(id) {
            Some(player) => {
                if !name.is_empty() {
                    player.name = name.to_string();
                }
                player.left = Some(left);
            }
            None => {
                let mut player = ConnectedPlayer::new(id, name, left);
                player.left = Some(left);
                inner.player_order.push(id.to_string());
                inner.players.insert(id.to_string(), player);
            }
        }
        inner.roster_revision = inner.roster_revision.wrapping_add(1);
        Self::apply_pending(&mut inner, id);
    }

    /// Like `player_update`, but matches by display name. Some VRChat log
    /// lines (avatar switches) carry only a display name.
    pub fn player_update_by_name(&self, name: &str, update: impl FnOnce(&mut ConnectedPlayer)) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(player) = inner.players.values_mut().find(|p| p.name == name) {
            update(player);
            inner.roster_revision = inner.roster_revision.wrapping_add(1);
        }
    }

    /// Port of `clearInstance`: empties the player table. Does not by itself
    /// clear [`UiState::instance`] — the listener sets that separately, and
    /// Java clears the table on both instance change and instance leave.
    pub fn clear_instance(&self) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.players.clear();
        inner.player_order.clear();
        inner.pending_updates.clear();
        inner.roster_revision = inner.roster_revision.wrapping_add(1);
    }

    /// Port of `fireSort` with Java's real `COMPARE`: present players first,
    /// then highest priority, then earliest join. (The previous version
    /// sorted on priority alone, so departed players stayed interleaved with
    /// present ones.)
    pub fn fire_sort(&self) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Borrow the map and the order separately rather than copying every
        // player first: this runs on every live update, and the copy grew
        // with each person who had passed through the instance.
        let UiStateInner { players, player_order, .. } = &mut *guard;
        player_order.sort_by(|a, b| match (players.get(a), players.get(b)) {
            (Some(a), Some(b)) => compare_players(a, b),
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }

    /// Port of `hasActivePlayers`.
    pub fn has_active_players(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).players.values().any(|p| p.left.is_none())
    }

    /// Snapshot of the live log-derived roster. Departed rows remain in the
    /// table for history but must not keep an otherwise idle instance open.
    pub fn active_player_ids(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .players
            .values()
            .filter(|player| player.left.is_none())
            .map(|player| player.id.clone())
            .collect()
    }

    pub fn refresh_vrchat_api_status(&self, status: impl Into<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).connection_status = status.into();
    }

    /// The instance the client is in, or `None` when no instance is open.
    pub fn instance(&self) -> Option<InstanceState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).instance.clone()
    }

    pub fn set_instance(&self, instance: Option<InstanceState>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).instance = instance;
    }

    pub fn set_crash_report(&self, report: Option<celeste_core::crash_watch::CrashReport>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).crash_report = report;
    }

    pub fn crash_report(&self) -> Option<celeste_core::crash_watch::CrashReport> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).crash_report.clone()
    }

    pub fn set_ui_scale(&self, scale: f32) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).ui_scale = scale;
    }

    /// Changes whenever the roster's rows or their contents change. Compare
    /// two readings to know whether anything about the players is new.
    pub fn roster_revision(&self) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).roster_revision
    }

    /// Snapshot of players in current display order, for rendering.
    pub fn ordered_players(&self) -> Vec<ConnectedPlayer> {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.player_order.iter().filter_map(|id| inner.players.get(id).cloned()).collect()
    }

    pub fn set_group_name(&self, name: Option<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).group_name = name;
    }

    pub fn group_name(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).group_name.clone()
    }

    pub fn set_tts_status(&self, status: Option<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).tts_status = status;
    }

    pub fn tts_status(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).tts_status.clone()
    }

    pub fn connection_status(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).connection_status.clone()
    }

    /// Port of `updateStatusBar`'s counts: (present, left, total).
    pub fn status_counts(&self) -> (usize, usize, usize) {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let total = inner.players.len();
        let present = inner.players.values().filter(|p| p.left.is_none()).count();
        (present, total - present, total)
    }

    /// Something the user asked for that failed, for a message in the
    /// window: the console it is also written to can be hidden.
    pub fn report_failure(&self, text: impl Into<String>) {
        let text = text.into();
        self.append_cli_output(text.clone());
        self.0.lock().unwrap_or_else(|e| e.into_inner()).failures.push(text);
    }

    pub fn failures(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).failures.clone()
    }

    pub fn clear_failures(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).failures.clear();
    }

    /// Port of `appendCliOutput`.
    pub fn append_cli_output(&self, text: impl Into<String>) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.cli_log.push(CliLine(text.into()));
        // Trimmed in blocks rather than a line at a time, so a busy
        // instance is not shifting the whole list on every append.
        if inner.cli_log.len() >= CLI_LOG_LIMIT + CLI_LOG_TRIM {
            let excess = inner.cli_log.len() - CLI_LOG_LIMIT;
            inner.cli_log.drain(..excess);
        }
    }

    /// Reads the console without copying it. The console tab draws from
    /// this on every frame, and handing it a fresh copy of the whole log
    /// each time was thousands of allocations a second on a long session.
    pub fn with_cli_log<R>(&self, read: impl FnOnce(&[CliLine]) -> R) -> R {
        read(&self.0.lock().unwrap_or_else(|e| e.into_inner()).cli_log)
    }

    pub fn clear_cli_log(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).cli_log.clear();
    }

    pub fn tts_enabled(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).tts_enabled
    }

    pub fn set_tts_enabled(&self, enabled: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).tts_enabled = enabled;
    }
}

/// Lets the ported event listener drive this state through the same
/// interface Java's listener uses, with no dependency on egui.
impl CelesteUi for UiState {
    fn fire_sort(&self) {
        UiState::fire_sort(self)
    }

    fn report_vrchat_crash(&self, report: celeste_core::crash_watch::CrashReport) {
        UiState::set_crash_report(self, Some(report));
    }

    fn withdraw_vrchat_crash(&self) {
        UiState::set_crash_report(self, None);
    }

    fn desktop_notification(&self, title: &str, body: &str) {
        crate::platform::desktop_notification(title, body);
    }

    fn clear_instance(&self) {
        UiState::clear_instance(self)
    }

    fn player_join(&self, initial_preamble: bool, player: PlayerJoin) {
        UiState::player_join(self, initial_preamble, player)
    }

    fn player_update(&self, initial_preamble: bool, id: &str, update: &mut dyn FnMut(&mut ConnectedPlayer)) {
        // The trait hands over a borrowed closure (so it stays object-safe);
        // apply it inline rather than queueing a boxed copy.
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match inner.players.get_mut(id) {
            Some(player) => {
                update(player);
                inner.roster_revision = inner.roster_revision.wrapping_add(1);
                drop(inner);
                // The update may have been an advisory, which moves the row.
                if !initial_preamble {
                    UiState::fire_sort(self);
                }
            }
            None => {
                // Nothing to apply yet. Java queues the update; queueing a
                // borrowed closure isn't possible, so the caller (the event
                // listener) re-applies after the join instead — see
                // `player_join`'s pending replay for updates that arrive
                // through the owned `UiState::player_update` path.
                tracing::debug!(
                    "Ignored an update about {id} — they are not in the instance list, so they had already left"
                );
            }
        }
    }

    fn player_leave(&self, initial_preamble: bool, id: &str, name: &str, left: NaiveDateTime) {
        UiState::player_leave(self, initial_preamble, id, name, left)
    }

    fn has_active_players(&self) -> bool {
        UiState::has_active_players(self)
    }

    fn append_cli_output(&self, text: &str) {
        UiState::append_cli_output(self, text)
    }

    fn refresh_vrchat_api_status(&self, status: &str) {
        UiState::refresh_vrchat_api_status(self, status)
    }

    fn set_instance(&self, instance: Option<InstanceState>) {
        UiState::set_instance(self, instance)
    }

    fn current_instance(&self) -> Option<InstanceState> {
        UiState::instance(self)
    }

    fn active_player_ids(&self) -> Vec<String> {
        UiState::active_player_ids(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celeste_core::ui::NO_PRIORITY;

    fn at(secs: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(secs, 0).unwrap().naive_utc()
    }

    fn join(id: &str, priority: i32) -> PlayerJoin {
        let mut j = PlayerJoin::new(id, id, at(1_000));
        j.priority = priority;
        j
    }

    /// Java re-sorts after every live `playerUpdate`. Without it, a
    /// player who switches into a watched avatar mid-session keeps the row
    /// position they joined at, so the advisory they just triggered stays
    /// buried down the list.
    #[test]
    fn a_live_update_that_changes_priority_re_sorts_the_table() {
        let state = UiState::new();
        state.player_join(false, join("usr_plain", 0));
        state.player_join(false, join("usr_switcher", 0));
        let before: Vec<String> =
            state.ordered_players().into_iter().map(|p| p.id).collect();

        // The switcher picks up a watched-avatar advisory.
        state.player_update(false, "usr_switcher", |p| {
            p.set_avatar_advisory(Some("watched avatar".to_string()), Some((255, 0, 0)), 100);
        });

        let after: Vec<String> = state.ordered_players().into_iter().map(|p| p.id).collect();
        assert_eq!(after.first().map(String::as_str), Some("usr_switcher"));
        assert_ne!(before, after, "the table should have re-sorted");
    }

    #[test]
    fn coming_back_clears_a_kick_but_not_a_raid() {
        let state = UiState::new();
        let mut raider = join("usr_raider", 0);
        raider.raider = true;
        state.player_join(false, raider);
        state.player_update(false, "usr_raider", |player| player.kicked = true);
        state.player_leave(false, "usr_raider", "usr_raider", at(1_100));
        assert!(state.ordered_players()[0].kicked);
        state.player_join(false, join("usr_raider", 0));
        let row = &state.ordered_players()[0];
        assert!(row.raider && !row.kicked && row.left.is_none());
    }

    /// The preamble is exempt in Java: it sorts once at the end rather than
    /// per caught-up line.
    #[test]
    fn a_preamble_update_does_not_re_sort() {
        let state = UiState::new();
        state.player_join(true, join("usr_a", 0));
        state.player_join(true, join("usr_b", 0));
        let before: Vec<String> = state.ordered_players().into_iter().map(|p| p.id).collect();
        state.player_update(true, "usr_b", |p| {
            p.set_avatar_advisory(Some("watched".to_string()), None, 100);
        });
        let after: Vec<String> = state.ordered_players().into_iter().map(|p| p.id).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn join_update_leave_round_trip() {
        let state = UiState::new();
        let mut j = PlayerJoin::new("usr_1", "One", at(1_000));
        j.advisory = Some("nsfw".to_string());
        state.player_join(false, j);
        assert!(state.has_active_players());

        state.player_update(false, "usr_1", |p| p.avatar_name = Some("Av".to_string()));
        let players = state.ordered_players();
        assert_eq!(players[0].advisory.as_deref(), Some("nsfw"));
        assert_eq!(players[0].avatar_name.as_deref(), Some("Av"));

        state.player_leave(false, "usr_1", "One", at(2_000));
        assert!(!state.has_active_players());
        assert_eq!(state.status_counts(), (0, 1, 1));
    }

    /// The pending-update queue: an update that arrives before the join is
    /// replayed once the row exists, instead of being dropped.
    #[test]
    fn updates_arriving_before_the_join_are_replayed() {
        let state = UiState::new();
        state.player_update(true, "usr_late", |p| p.avatar_name = Some("Early Avatar".to_string()));
        assert!(state.ordered_players().is_empty());

        state.player_join(true, PlayerJoin::new("usr_late", "Late", at(1_000)));
        assert_eq!(state.ordered_players()[0].avatar_name.as_deref(), Some("Early Avatar"));
    }

    #[test]
    fn a_rejoin_keeps_the_original_join_time() {
        let state = UiState::new();
        state.player_join(false, PlayerJoin::new("usr_1", "One", at(1_000)));
        let mut rejoin = PlayerJoin::new("usr_1", "One", at(5_000));
        rejoin.is_rejoin_from_prev = true;
        state.player_join(false, rejoin);
        assert_eq!(state.ordered_players()[0].joined, at(1_000));

        // A plain rejoin (not carried over from the previous instance) does
        // update it, matching Java's `if (!isRejoinFromPrev)`.
        state.player_join(false, PlayerJoin::new("usr_1", "One", at(9_000)));
        assert_eq!(state.ordered_players()[0].joined, at(9_000));
    }

    #[test]
    fn player_update_by_name_finds_matching_player() {
        let state = UiState::new();
        state.player_join(false, PlayerJoin::new("usr_1", "Named", at(1_000)));
        state.player_update_by_name("Named", |p| p.avatar_name = Some("New Avatar".to_string()));
        assert_eq!(state.ordered_players()[0].avatar_name.as_deref(), Some("New Avatar"));
    }

    #[test]
    fn fire_sort_puts_present_players_first_then_priority() {
        let state = UiState::new();
        state.player_join(false, join("low", 0));
        state.player_join(false, join("high", 10));
        state.player_join(false, join("mid", 5));
        state.player_join(false, join("departed", 99));
        state.player_leave(false, "departed", "departed", at(2_000));

        state.fire_sort();
        let ids: Vec<String> = state.ordered_players().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["high".to_string(), "mid".to_string(), "low".to_string(), "departed".to_string()]);
    }

    #[test]
    fn clear_instance_removes_all_players() {
        let state = UiState::new();
        state.player_join(false, join("usr_1", 0));
        state.clear_instance();
        assert!(state.ordered_players().is_empty());
        assert!(!state.has_active_players());
    }

    #[test]
    fn instance_state_round_trips_and_starts_empty() {
        let state = UiState::new();
        assert!(state.instance().is_none(), "a fresh run is not in an instance");
        state.set_instance(Some(InstanceState {
            location: "wrld_1:123~group(grp_1)".to_string(),
            world_name: Some("Some World".to_string()),
            joined: at(1_000),
            is_group_instance: true,
        }));
        assert_eq!(state.instance().unwrap().world_name.as_deref(), Some("Some World"));
        state.set_instance(None);
        assert!(state.instance().is_none());
    }

    #[test]
    fn fresh_state_has_no_seeded_players() {
        let state = UiState::new();
        assert!(state.ordered_players().is_empty());
        assert_eq!(state.status_counts(), (0, 0, 0));
        assert!(state.instance().is_none());
    }

    #[test]
    fn connection_status_round_trip() {
        let state = UiState::new();
        assert_eq!(state.connection_status(), "");
        state.refresh_vrchat_api_status("Connected");
        assert_eq!(state.connection_status(), "Connected");
    }

    #[test]
    fn cli_log_accumulates_lines() {
        let state = UiState::new();
        state.append_cli_output("hello");
        state.append_cli_output("world");
        state.with_cli_log(|log| {
            assert_eq!(log.len(), 2);
            assert_eq!(log[0].0, "hello");
        });
        state.clear_cli_log();
        assert!(state.with_cli_log(|log| log.is_empty()));
    }

    #[test]
    fn the_console_keeps_the_newest_lines_and_stops_growing() {
        let state = UiState::new();
        for line in 0..(CLI_LOG_LIMIT * 3) {
            state.append_cli_output(format!("line {line}"));
        }
        state.with_cli_log(|log| {
            assert!(log.len() >= CLI_LOG_LIMIT, "a full console's worth is always kept");
            assert!(log.len() < CLI_LOG_LIMIT + CLI_LOG_TRIM);
            assert_eq!(log.last().unwrap().0, format!("line {}", CLI_LOG_LIMIT * 3 - 1));
        });
    }

    #[test]
    fn tts_defaults_on_and_toggles() {
        let state = UiState::new();
        assert!(state.tts_enabled());
        state.set_tts_enabled(false);
        assert!(!state.tts_enabled());
    }

    /// Checks finish after the rows are on screen (the sign-in can take a
    /// while), and everyone with an advisory has to move up when they do.
    #[test]
    fn advisories_that_arrive_late_move_to_the_top() {
        let state = UiState::new();
        for (index, id) in ["usr_plain", "usr_new", "usr_silent", "usr_group", "usr_watched"].iter().enumerate() {
            state.player_join(false, join(id, index as i32));
            // The helper's own priority is not what is being tested.
            state.player_update(true, id, |p| p.set_base_advisory(None, None, NO_PRIORITY));
        }
        let ui: &dyn CelesteUi = &state;
        let green = Some((95, 200, 120));
        let advise = |id: &str, text: &str, color, priority| {
            ui.player_update(false, id, &mut |p| p.set_base_advisory(Some(text.to_string()), color, priority));
        };
        advise("usr_new", "New account: 2 days", None, NO_PRIORITY);
        advise("usr_silent", "Quiet group", green, NO_PRIORITY);
        advise("usr_group", "Moderator", green, 0);
        advise("usr_watched", "Known ban evader", None, 500);
        let order: Vec<String> = state.ordered_players().into_iter().map(|p| p.id).collect();
        assert_eq!(order, ["usr_watched", "usr_group", "usr_silent", "usr_new", "usr_plain"]);
    }

    /// The window skips its per-player font scan while this reading stays
    /// the same, so every change to what a row shows has to move it --
    /// otherwise a new name in a script the fonts cannot draw would show as
    /// boxes until something else happened to change the roster.
    #[test]
    fn roster_revision_moves_on_every_row_change_and_not_on_a_sort() {
        let state = UiState::new();
        let mut last = state.roster_revision();
        let mut moved = |state: &UiState, what: &str| {
            let now = state.roster_revision();
            assert_ne!(now, last, "{what} should change the roster revision");
            last = now;
        };

        state.player_join(false, join("usr_a", 0));
        moved(&state, "a join");
        state.player_update(false, "usr_a", |p| p.avatar_name = Some("Avatar".to_string()));
        moved(&state, "an update");
        state.player_update_by_name("usr_a", |p| p.pronouns = Some("they/them".to_string()));
        moved(&state, "an update by name");
        let ui: &dyn CelesteUi = &state;
        ui.player_update(false, "usr_a", &mut |p| p.avatar_name = None);
        moved(&state, "an update through the trait");
        state.player_leave(false, "usr_a", "usr_a", at(2_000));
        moved(&state, "a leave");
        state.clear_instance();
        moved(&state, "clearing the instance");

        state.player_join(false, join("usr_b", 0));
        state.player_join(false, join("usr_c", 5));
        let before_sort = state.roster_revision();
        state.fire_sort();
        assert_eq!(state.roster_revision(), before_sort, "sorting changes no row's contents");
        assert_eq!(state.ordered_players()[0].id, "usr_c", "the sort itself still works");
    }

    #[test]
    fn state_handle_is_shareable_across_threads() {
        let state = UiState::new();
        let other = state.clone();
        std::thread::spawn(move || other.player_join(false, join("usr_thread", 0))).join().unwrap();
        assert_eq!(state.ordered_players().len(), 1);
    }

    /// The trait implementation and the inherent methods must stay in sync;
    /// the listener only ever sees the trait.
    #[test]
    fn the_celeste_ui_trait_drives_the_same_state() {
        let state = UiState::new();
        let ui: &dyn CelesteUi = &state;
        ui.player_join(false, PlayerJoin::new("usr_t", "Trait", at(1_000)));
        ui.player_update(false, "usr_t", &mut |p| p.avatar_name = Some("Via Trait".to_string()));
        assert_eq!(state.ordered_players()[0].avatar_name.as_deref(), Some("Via Trait"));
        ui.set_instance(Some(InstanceState {
            location: "wrld_2:1".to_string(),
            world_name: None,
            joined: at(1_000),
            is_group_instance: false,
        }));
        assert!(state.instance().is_some());
        ui.clear_instance();
        assert!(state.ordered_players().is_empty());
    }
}
