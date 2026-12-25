//! Persistent desired-state configuration for long-running VRChat clients.
//!
//! A slot is identified by VRChat's numeric local `--profile`, not by a PID
//! or window title. PIDs change after a crash; the profile and exact desired
//! instance survive it. The supervisor in `celeste` reconciles these records
//! against the group-instance API and the local process table.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "managed_vrchat_clients.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceTemplate {
    pub world_id: String,
    #[serde(default = "default_access")]
    pub group_access_type: String,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub age_gate: bool,
    #[serde(default = "default_true")]
    pub queue_enabled: bool,
    #[serde(default)]
    pub minimum_avatar_performance: String,
}

fn default_access() -> String { "public".to_string() }
fn default_region() -> String { "us".to_string() }
fn default_true() -> bool { true }

impl Default for InstanceTemplate {
    fn default() -> Self {
        Self {
            world_id: String::new(),
            group_access_type: default_access(),
            region: default_region(),
            display_name: String::new(),
            age_gate: false,
            queue_enabled: true,
            minimum_avatar_performance: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedClientSlot {
    pub id: String,
    pub label: String,
    /// VRChat's numeric local profile. This is deliberately not a `usr_` id.
    pub profile: u32,
    #[serde(default)]
    pub expected_user_id: String,
    #[serde(default)]
    pub expected_display_name: String,
    #[serde(default)]
    pub desired_location: String,
    pub template: InstanceTemplate,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_restart: bool,
    #[serde(default)]
    pub auto_recreate_instance: bool,
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub last_error: String,
}

impl Default for ManagedClientSlot {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            label: "VRChat monitor".to_string(),
            profile: 1,
            expected_user_id: String::new(),
            expected_display_name: String::new(),
            desired_location: String::new(),
            template: InstanceTemplate::default(),
            enabled: true,
            auto_restart: true,
            auto_recreate_instance: false,
            last_status: "Not started".to_string(),
            last_error: String::new(),
        }
    }
}

impl ManagedClientSlot {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(!self.label.trim().is_empty(), "enter a slot name");
        // Profile zero is not a free choice. Two separate things already
        // claim it: the legacy single-client instance follow relaunches
        // profile zero by hand (`instance_lifecycle.rs`), and
        // `launch::profile_pids` deliberately treats a lone VRChat started
        // with no `--profile` argument *as* profile zero. A managed slot on
        // zero would therefore fight the follower for the same client, and
        // could stop a client the operator launched themselves.
        anyhow::ensure!(
            self.profile != 0,
            "profile 0 is reserved for a manually launched client and the single-client instance follow; use 1 or higher"
        );
        anyhow::ensure!(
            self.expected_user_id.is_empty() || self.expected_user_id.starts_with("usr_"),
            "the expected account must be blank or a usr_ ID"
        );
        anyhow::ensure!(
            self.desired_location.is_empty() || split_location(&self.desired_location).is_some(),
            "the assigned instance must contain a world and instance ID"
        );
        anyhow::ensure!(
            self.template.world_id.is_empty() || self.template.world_id.starts_with("wrld_"),
            "the replacement world must be blank or a wrld_ ID"
        );
        anyhow::ensure!(
            matches!(self.template.group_access_type.as_str(), "public" | "plus" | "members"),
            "group access must be public, plus, or members"
        );
        anyhow::ensure!(
            matches!(self.template.region.as_str(), "us" | "use" | "eu" | "jp"),
            "region must be us, use, eu, or jp"
        );
        anyhow::ensure!(self.template.display_name.chars().count() <= 32, "instance names may contain at most 32 characters");
        if self.auto_recreate_instance {
            anyhow::ensure!(!self.template.world_id.is_empty(), "automatic replacement needs a world ID");
        }
        Ok(())
    }

    pub fn creation_request(&self, group_id: &str) -> serde_json::Value {
        let mut request = serde_json::json!({
            "worldId": self.template.world_id,
            "ownerId": group_id,
            "type": "group",
            "groupAccessType": self.template.group_access_type,
            "region": self.template.region,
            "queueEnabled": self.template.queue_enabled,
            "hardClose": false,
            "ageGate": self.template.age_gate,
        });
        if !self.template.display_name.trim().is_empty() {
            request["displayName"] = serde_json::json!(self.template.display_name.trim());
        }
        if !self.template.minimum_avatar_performance.is_empty() {
            request["minimumAvatarPerformance"] =
                serde_json::json!(self.template.minimum_avatar_performance);
        }
        request
    }
}

pub fn split_location(location: &str) -> Option<(&str, &str)> {
    let (world, instance) = location.trim().split_once(':')?;
    (world.starts_with("wrld_") && !instance.is_empty()).then_some((world, instance))
}

pub fn location_from_instance(
    instance: &crate::models::Instance,
    fallback_world: &str,
) -> Option<String> {
    let world = instance.world_id.as_deref().unwrap_or(fallback_world);
    let id = instance.instance_id.as_deref().or(instance.id.as_deref())?;
    if id.contains(':') {
        Some(id.to_string())
    } else {
        Some(format!("{world}:{id}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientLogSession {
    pub file: PathBuf,
    pub user_id: String,
    pub display_name: String,
    pub location: Option<String>,
    pub clean_quit: bool,
}

/// Inventory recent VRChat output logs independently. The original Celeste
/// tailer follows only the newest file; managed clients need to identify all
/// simultaneous sessions by the `User Authenticated` record in each file.
pub fn discover_log_sessions(directory: &Path) -> Vec<ClientLogSession> {
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("output_log_") && name.ends_with(".txt"))
        })
        .collect::<Vec<_>>();
    files.sort();
    files.reverse();
    // A running client writes to its log all the time, so one untouched for
    // two minutes belongs to a client that is gone.
    files.retain(|file| {
        std::fs::metadata(file)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age <= std::time::Duration::from_secs(120)))
    });
    files.truncate(64);
    files.into_iter().filter_map(|file| inspect_log(&file)).collect()
}

fn inspect_log(path: &Path) -> Option<ClientLogSession> {
    const HEAD_BYTES: u64 = 4 * 1024 * 1024;
    const WINDOW_BYTES: u64 = 8 * 1024 * 1024;
    const MAX_WINDOWS: usize = 16;
    // Who signed in is near the start. Where they are now is wherever the
    // last join or leave is, which verbose logging can push far back.
    let mut signed_in = LogFacts::default();
    let file = std::fs::File::open(path).ok()?;
    for line in BufReader::new(file.take(HEAD_BYTES)).lines().map_while(Result::ok) {
        signed_in.read(&line);
        if signed_in.user.is_some() {
            break;
        }
    }
    let mut end = std::fs::metadata(path).ok()?.len();
    let mut facts = LogFacts::default();
    for _ in 0..MAX_WINDOWS {
        let start = end.saturating_sub(WINDOW_BYTES);
        let mut file = std::fs::File::open(path).ok()?;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut lines = BufReader::new(file.take(end - start)).lines();
        if start > 0 {
            let _ = lines.next(); // most likely part of a line
        }
        let mut window = LogFacts::default();
        for line in lines.map_while(Result::ok) {
            window.read(&line);
        }
        facts.clean_quit |= window.clean_quit;
        facts.user = facts.user.or(window.user);
        facts.location = window.location;
        if facts.location.is_some() || start == 0 {
            break;
        }
        // Overlapped, so the line split here is whole in the next window.
        end = start + 64 * 1024;
    }
    let (display_name, user_id) = signed_in.user.or(facts.user)?;
    Some(ClientLogSession {
        file: path.to_path_buf(),
        user_id,
        display_name,
        // Not found within the limit means not known, never a guess.
        location: facts.location.flatten(),
        clean_quit: facts.clean_quit,
    })
}

#[derive(Default)]
struct LogFacts {
    user: Option<(String, String)>,
    /// The last join or leave seen: `Some(None)` is "left, not in one".
    location: Option<Option<String>>,
    clean_quit: bool,
}

impl LogFacts {
    fn read(&mut self, line: &str) {
        use crate::log_tail::LogEventKind;
        let Some((_timestamp, _level, text)) = crate::log_tail::parse_log_line(line) else { return };
        match crate::log_tail::parse_entry_text(text) {
            // The first only. A world can write such a line too, but not
            // before the client has signed in.
            Some(LogEventKind::UserAuthenticated { display_name, user_id }) => {
                self.user.get_or_insert((display_name, user_id));
            }
            Some(LogEventKind::UserJoined { location }) => {
                self.location = Some(Some(location));
                // Nobody joins anything after quitting, so that line was a
                // world's.
                self.clean_quit = false;
            }
            Some(LogEventKind::UserLeft) => self.location = Some(None),
            Some(LogEventKind::UserQuit { .. }) => self.clean_quit = true,
            _ => {}
        }
    }
}

pub struct ManagedClientStore {
    path: PathBuf,
    slots: Mutex<Vec<ManagedClientSlot>>,
}

impl ManagedClientStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let slots = celeste_core::file_backups::read_or_recover(&path, |text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        Self { path, slots: Mutex::new(slots) }
    }

    pub fn list(&self) -> Vec<ManagedClientSlot> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn upsert(&self, slot: ManagedClientSlot) -> Result<()> {
        slot.validate()?;
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(
            !slots.iter().any(|existing| existing.id != slot.id && existing.profile == slot.profile),
            "profile {} is already assigned to another managed client",
            slot.profile
        );
        if let Some(existing) = slots.iter_mut().find(|existing| existing.id == slot.id) {
            *existing = slot;
        } else {
            slots.push(slot);
        }
        save(&self.path, &slots, celeste_core::file_backups::DEFAULT_KEEP)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|slot| slot.id != id);
        save(&self.path, &slots, celeste_core::file_backups::DEFAULT_KEEP)
    }

    pub fn update_runtime(
        &self,
        id: &str,
        desired_location: Option<String>,
        status: impl Into<String>,
        error: impl Into<String>,
    ) -> Result<()> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.iter_mut().find(|slot| slot.id == id).context("managed client no longer exists")?;
        let mut changed = false;
        if let Some(location) = desired_location {
            if slot.desired_location != location {
                slot.desired_location = location;
                changed = true;
            }
        }
        let status = status.into();
        let error = error.into();
        if slot.last_status != status {
            slot.last_status = status;
            changed = true;
        }
        if slot.last_error != error {
            slot.last_error = error;
            changed = true;
        }
        if !changed {
            return Ok(());
        }
        save(&self.path, &slots, 0)
    }
}

/// `keep` is how many backups to hold; status updates keep none, or they
/// would push out the backups of what the user actually set up.
fn save(path: &Path, slots: &[ManagedClientSlot], keep: usize) -> Result<()> {
    celeste_core::file_backups::write_keep(path, &serde_json::to_string_pretty(slots)?, keep)
        .with_context(|| format!("saving managed clients to {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_world_cannot_say_who_a_client_is_or_that_it_has_quit() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("output_log_1.txt");
        let line = |text: &str| format!("2026.12.24 12:00:00 Debug      -  {text}\n\n");
        let mut text = line("User Authenticated: Bot (usr_00000000-0000-0000-0000-000000000001)");
        text += &line("[Behaviour] Joining wrld_1:1~group(grp_1)");
        text += &line("User Authenticated: Other (usr_00000000-0000-0000-0000-000000000002)");
        text += &line("VRCApplication: HandleApplicationQuit at 1.0");
        std::fs::write(&log, &text).unwrap();
        let read = inspect_log(&log).unwrap();
        assert_eq!((read.display_name.as_str(), read.clean_quit), ("Bot", true));
        std::fs::write(&log, text + &line("[Behaviour] Joining wrld_1:2~group(grp_1)")).unwrap();
        let read = inspect_log(&log).unwrap();
        assert_eq!((read.display_name.as_str(), read.clean_quit), ("Bot", false));
        assert_eq!(read.location.as_deref(), Some("wrld_1:2~group(grp_1)"));
    }

    #[test]
    fn profiles_are_unique_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = ManagedClientStore::open(dir.path());
        let first = ManagedClientSlot {
            profile: 2,
            ..Default::default()
        };
        store.upsert(first.clone()).unwrap();
        let duplicate = ManagedClientSlot {
            profile: 2,
            ..Default::default()
        };
        assert!(store.upsert(duplicate).is_err());
        assert_eq!(ManagedClientStore::open(dir.path()).list(), [first]);
    }

    #[test]
    fn replacement_request_is_group_owned() {
        let mut slot = ManagedClientSlot::default();
        slot.template.world_id = "wrld_1".into();
        slot.template.group_access_type = "plus".into();
        slot.template.age_gate = true;
        let request = slot.creation_request("grp_1");
        assert_eq!(request["ownerId"], "grp_1");
        assert_eq!(request["groupAccessType"], "plus");
        assert_eq!(request["ageGate"], true);
    }

    #[test]
    fn instance_response_becomes_an_exact_location() {
        let instance = crate::models::Instance {
            instance_id: Some("123~group(grp_1)~region(us)".into()),
            ..Default::default()
        };
        assert_eq!(
            location_from_instance(&instance, "wrld_1").as_deref(),
            Some("wrld_1:123~group(grp_1)~region(us)")
        );
    }

    #[test]
    fn discovers_each_authenticated_live_log_independently() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("output_log_2026-10-06_12-00-00.txt");
        let second = dir.path().join("output_log_2026-10-06_12-00-01.txt");
        std::fs::write(
            &first,
            "2026.10.06 12:00:00 Debug      -  User Authenticated: First (usr_first)\n\
             2026.10.06 12:00:01 Debug      -  [Behaviour] Joining wrld_one:1~group(grp_1)\n",
        )
        .unwrap();
        std::fs::write(
            &second,
            "2026.10.06 12:00:00 Debug      -  User Authenticated: Second (usr_second)\n\
             2026.10.06 12:00:01 Debug      -  [Behaviour] Joining wrld_two:2~group(grp_1)\n",
        )
        .unwrap();
        let sessions = discover_log_sessions(dir.path());
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().any(|session| {
            session.user_id == "usr_first"
                && session.location.as_deref() == Some("wrld_one:1~group(grp_1)")
        }));
        assert!(sessions.iter().any(|session| {
            session.user_id == "usr_second"
                && session.location.as_deref() == Some("wrld_two:2~group(grp_1)")
        }));
    }

    #[test]
    fn a_long_quiet_stay_is_not_mistaken_for_the_first_instance() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = "2026.12.21 20:00:00 Debug      -  ";
        let mut log = format!(
            "{stamp}User Authenticated: M (usr_m)\n{stamp}[Behaviour] Joining wrld_a:1\n{stamp}[Behaviour] OnLeftRoom\n{stamp}[Behaviour] Joining wrld_b:2\n"
        );
        while log.len() < 20 * 1024 * 1024 {
            log.push_str(stamp);
            log.push_str("[UdonBehaviour] something a world prints over and over again\n");
        }
        std::fs::write(dir.path().join("output_log_2026-12-21_20-00-00.txt"), log).unwrap();
        let sessions = discover_log_sessions(dir.path());
        assert_eq!(sessions[0].user_id, "usr_m");
        assert_eq!(sessions[0].location.as_deref(), Some("wrld_b:2"));
    }

    /// Profile zero is contested ground: the legacy instance follow
    /// relaunches it directly, and `launch::profile_pids` maps a VRChat
    /// started with no `--profile` argument onto it. A managed slot there
    /// would fight the follower, or stop a client the operator started by
    /// hand. The UI picks from 1 upward for the same reason, but the
    /// validator is what actually guarantees it.
    #[test]
    fn a_slot_cannot_claim_the_reserved_profile() {
        let mut slot = ManagedClientSlot { profile: 0, ..Default::default() };
        let error = slot.validate().expect_err("profile 0 must be rejected");
        assert!(error.to_string().contains("reserved"), "the reason is stated: {error}");

        slot.profile = 1;
        slot.validate().expect("profile 1 is allowed");
    }

    /// The default must itself be valid, or the UI's "add client" button
    /// would hand the operator a slot that cannot be saved.
    #[test]
    fn the_default_slot_is_valid() {
        ManagedClientSlot::default().validate().expect("default slot validates");
    }
}
