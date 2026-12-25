//! Test doubles for the listener: a UI that records what it was told, and
//! an emitter that records what was emitted. Both are the real traits, so
//! these tests exercise the same call paths the app does.

use std::sync::{Arc, Mutex};

use chrono::NaiveDateTime;
use celeste_core::ui::{ConnectedPlayer, InstanceState, PlayerJoin, CelesteUi};

#[derive(Debug, Default)]
pub struct UiCalls {
    pub joins: Vec<PlayerJoin>,
    pub leaves: Vec<(String, NaiveDateTime)>,
    pub clears: usize,
    pub instance: Option<InstanceState>,
    pub cli: Vec<String>,
    pub notifications: Vec<String>,
    /// Players as the UI would hold them, so updates can be asserted.
    pub players: Vec<ConnectedPlayer>,
    /// Whose row panics when it is updated, for what a crash leaves behind.
    pub crashes_on: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct RecordingUi(pub Arc<Mutex<UiCalls>>);

impl RecordingUi {
    pub fn calls(&self) -> std::sync::MutexGuard<'_, UiCalls> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn player(&self, id: &str) -> Option<ConnectedPlayer> {
        self.calls().players.iter().find(|p| p.id == id).cloned()
    }
}

impl CelesteUi for RecordingUi {
    fn fire_sort(&self) {}

    fn clear_instance(&self) {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        calls.clears += 1;
        calls.players.clear();
    }

    fn player_join(&self, _initial_preamble: bool, player: PlayerJoin) {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut row = ConnectedPlayer::new(player.id.clone(), player.name.clone(), player.joined);
        row.set_base_advisory(player.advisory.clone(), player.text_color, player.priority);
        row.avatar_name = player.avatar_name.clone();
        row.trust_rank = player.trust_rank;
        row.pronouns = player.pronouns.clone();
        row.pronouns_flagged = player.pronouns_flagged;
        row.is_rejoin_from_prev = player.is_rejoin_from_prev;
        row.watched_memberships = player.watched_memberships.clone();
        row.raider = player.raider;
        calls.players.retain(|p| p.id != player.id);
        calls.players.push(row);
        calls.joins.push(player);
    }

    fn player_update(&self, _initial_preamble: bool, id: &str, update: &mut dyn FnMut(&mut ConnectedPlayer)) {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        assert_ne!(calls.crashes_on.as_deref(), Some(id), "the crash this test asked for");
        if let Some(player) = calls.players.iter_mut().find(|p| p.id == id) {
            update(player);
        }
    }

    fn player_leave(&self, _initial_preamble: bool, id: &str, _name: &str, left: NaiveDateTime) {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(player) = calls.players.iter_mut().find(|p| p.id == id) {
            player.left = Some(left);
        }
        calls.leaves.push((id.to_string(), left));
    }

    fn has_active_players(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).players.iter().any(|p| p.left.is_none())
    }

    fn append_cli_output(&self, text: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).cli.push(text.to_string());
    }

    fn desktop_notification(&self, title: &str, body: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).notifications.push(format!("{title}: {body}"));
    }

    fn refresh_vrchat_api_status(&self, _status: &str) {}

    fn set_instance(&self, instance: Option<InstanceState>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).instance = instance;
    }

    fn current_instance(&self) -> Option<InstanceState> {
        self.calls().instance.clone()
    }
}

/// Records every emission, and reports itself as emitting for every type so
/// the gating under test is the listener's own group-instance check rather
/// than "nothing is configured".
#[derive(Debug, Default, Clone)]
pub struct RecordingEmitter(pub Arc<Mutex<Vec<String>>>);

impl RecordingEmitter {
    pub fn events(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn record(&self, what: String) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    }
}

#[async_trait::async_trait]
impl crate::AuditEmitter for RecordingEmitter {
    fn audit_entry_expected(&self) {
        self.record("audit-refresh-requested".to_string());
    }

    async fn is_emitting(&self, _event_type: &str) -> bool {
        true
    }
    async fn emit_action_failure(&self, what: &str, user: Option<(&str, &str)>, _why: &str) {
        self.record(format!("failed:{what}:{}", user.map_or("", |(id, _)| id)));
    }
    async fn emit_auto_ban_request(&self, _l: &str, u: &str, _d: &str, m: &str) -> bool {
        self.record(format!("auto_ban_request:{u}:{m}"));
        true
    }
    async fn emit_players_present(&self, _l: &str, players: &[crate::PresentPlayer]) {
        for player in players {
            self.record(format!("present:{}", player.user_id));
        }
    }
    async fn emit_user_join(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str) {
        self.record(format!("user_join:{u}"));
    }
    async fn emit_user_leave(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str) {
        self.record(format!("user_leave:{u}"));
    }
    async fn emit_user_brief_visit(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, s: &str) {
        self.record(format!("brief_visit:{u}:{s}"));
    }
    async fn emit_raid(&self, _l: &str, raid: &crate::RaidPost) -> Option<bool> {
        let ids = raid.files.iter().filter(|(name, _)| name.starts_with("raid-ids"));
        let listed: usize = ids.map(|(_, ids)| ids.lines().count()).sum();
        self.record(format!("raid:{}:{listed}", raid.title));
        Some(true)
    }
    async fn emit_staff_join(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str) {
        self.record(format!("staff_join:{u}"));
    }
    async fn emit_staff_leave(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str) {
        self.record(format!("staff_leave:{u}"));
    }
    async fn emit_user_avatar(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, a: &str, _p: &[String]) {
        self.record(format!("user_avatar:{u}:{a}"));
    }
    async fn emit_vtk_initiated(
        &self,
        _t: NaiveDateTime,
        _l: &str,
        _ti: Option<&str>,
        td: &str,
        _ai: Option<&str>,
        _ad: Option<&str>,
    ) {
        self.record(format!("vtk:{td}"));
    }
    async fn emit_user_spawn_pedestal(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, _c: &str, i: &str) {
        self.record(format!("pedestal:{u}:{i}"));
    }
    async fn emit_user_spawn_sticker(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, s: &str, _f: Option<&str>) {
        self.record(format!("sticker:{u}:{s}"));
    }
    async fn emit_user_spawn_print(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, p: crate::emitter::SpawnedFile<'_>) {
        self.record(format!("print:{u}:{}", p.id));
    }
    async fn emit_user_spawn_emoji(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, e: crate::emitter::SpawnedFile<'_>) {
        self.record(format!("emoji:{u}:{}", e.id));
    }
    async fn emit_user_spawn_prop(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, p: crate::emitter::SpawnedProp<'_>) {
        self.record(format!("prop:{u}:{}", p.id));
    }
    async fn emit_user_video(&self, _t: NaiveDateTime, _l: &str, u: &str, _d: &str, url: &str, _title: &str) {
        self.record(format!("video:{u}:{url}"));
    }
}

/// Records what would have been spoken.
///
/// Nothing is ever played, so everything submitted is still waiting and
/// can be withdrawn.
#[derive(Debug, Default, Clone)]
pub struct RecordingTts(pub Arc<Mutex<Vec<(String, String)>>>);

impl RecordingTts {
    pub fn spoken(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(_, text)| text.clone()).collect()
    }
    fn record(&self, marker: &str, text: String) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push((marker.to_string(), text));
    }
}

impl crate::TtsSink for RecordingTts {
    fn withdraw(&self, markers: &[String]) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|(marker, _)| !markers.contains(marker));
    }
    fn speak(&self, marker: &str, text: &str) {
        self.record(marker, text.to_string());
    }
    fn speak_after_nuisance_alert(&self, marker: &str, text: &str) {
        self.record(marker, format!("[nuisance chime] {text}"));
    }
    fn speak_mixed_character_name_alert(&self, marker: &str, text: &str) {
        self.record(marker, format!("[mixed-name alert] {text}"));
    }
}
