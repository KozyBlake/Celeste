//! Java-compatible immediate-ban metadata from `pending_moderation_actions.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBanInfo {
    pub owner_snowflake: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    /// When the dialog that owns this record was opened, in epoch
    /// milliseconds. Absent on records written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
}

/// How long a pending ban-with-tags record keeps its target to itself. The
/// record is written when the dialog opens and only removed by Cancel, by
/// Ban, or by the ban's audit entry. A moderator who simply closed the
/// dialog left it behind for good, and every later attempt on that user was
/// told moderation was already pending.
const BAN_DIALOG_FRESH_MS: i64 = 15 * 60 * 1000;

/// How long a "this action is on its way" marker blocks another action on
/// the same user. A real one lives for the length of one VRChat request. One
/// that outlived its attempt -- Celeste closing between writing it and
/// calling VRChat -- used to block that user's ban or unban for ever.
const ACTION_MARKER_FRESH_MS: i64 = 10 * 60 * 1000;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimedBan {
    pub expires_at: i64,
    pub actor_user_id: String,
    /// When this timer was set or last changed (epoch ms). Lets the expiry
    /// check tell the ban this timer belongs to from a newer one. Absent on
    /// timers written by older builds, which keep the old behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at: Option<i64>,
}

/// How far a ban's recorded start may fall after its timer was set and
/// still be the same ban: the ban request and the timer are written a
/// moment apart. Both times are VRChat's (`VrChatClient::now`): on a computer
/// whose clock was slow, every timed ban looked like a later one, and was
/// never lifted.
const BAN_TIMER_SLACK_MS: i64 = 2 * 60 * 1000;

/// Whether the ban VRChat reports now is the one `timed` was set for.
///
/// A timer stores only who and when, so on its own it would lift whatever
/// ban exists at expiry -- including a permanent ban made after the person
/// had been unbanned and banned again. A ban that started clearly after the
/// timer was set is a different ban, and is left alone. When either time is
/// unknown, the old behaviour stands.
pub fn ban_belongs_to_timer(banned_at: Option<&str>, timed: &TimedBan) -> bool {
    let (Some(banned_at), Some(set_at)) = (banned_at, timed.set_at) else {
        return true;
    };
    match chrono::DateTime::parse_from_rfc3339(banned_at) {
        Ok(banned_at) => banned_at.timestamp_millis() <= set_at + BAN_TIMER_SLACK_MS,
        Err(_) => true,
    }
}

/// The entries of one map that can be read. A damaged one used to make the
/// whole map look empty, and the next change then wrote it out that way: every
/// timed ban lost its timer and became permanent.
fn read_map<T: serde::de::DeserializeOwned>(value: &serde_json::Value, name: &str) -> HashMap<String, T> {
    let entries = value.get(name).and_then(serde_json::Value::as_object).into_iter().flatten();
    entries
        .filter_map(|(key, entry)| match T::deserialize(entry) {
            Ok(entry) => Some((key.clone(), entry)),
            Err(error) => {
                tracing::warn!("Leaving alone the {name} entry for {key}, which can't be read: {error}");
                None
            }
        })
        .collect()
}

/// Puts a map back, with the entries that couldn't be read as they were.
fn write_map<T>(value: &mut serde_json::Value, name: &str, entries: HashMap<String, T>) -> anyhow::Result<()>
where
    T: Serialize + serde::de::DeserializeOwned,
{
    let object = value.as_object_mut().ok_or_else(|| anyhow::anyhow!("the file does not hold an object"))?;
    let unread = object.get(name).and_then(serde_json::Value::as_object).cloned().unwrap_or_default();
    let mut map: serde_json::Map<_, _> =
        unread.into_iter().filter(|(_, entry)| T::deserialize(entry).is_err()).collect();
    for (key, entry) in entries {
        map.insert(key, serde_json::to_value(entry)?);
    }
    object.insert(name.to_string(), serde_json::Value::Object(map));
    Ok(())
}

#[derive(Debug)]
pub struct PendingModeration {
    file: PathBuf,
    value: Mutex<serde_json::Value>,
}

impl PendingModeration {
    pub fn open(data_dir: &Path) -> Self {
        let file = data_dir.join("pending_moderation_actions.json");
        let value = celeste_core::file_backups::read_or_recover(&file, |text| {
            serde_json::from_str(text).ok().filter(serde_json::Value::is_object)
        })
            .unwrap_or_else(|| serde_json::json!({}));
        Self { file, value: Mutex::new(value) }
    }

    pub fn add_ban_info(&self, target: &str, owner: &str) -> anyhow::Result<bool> {
        self.add_ban_info_at(target, owner, now_ms())
    }

    fn add_ban_info_at(&self, target: &str, owner: &str, now: i64) -> anyhow::Result<bool> {
        let added = self.edit_bans(|bans| {
            let in_use = bans.get(target).is_some_and(|info| {
                info.created_at.is_some_and(|at| now - at < BAN_DIALOG_FRESH_MS)
            });
            if in_use { return false; }
            bans.insert(target.to_string(), PendingBanInfo {
                owner_snowflake: Some(owner.to_string()),
                created_at: Some(now),
                ..PendingBanInfo::default()
            });
            true
        })?;
        Ok(added)
    }

    pub fn add_pending(&self, event_type: &str, target: &str, actor: &str) -> anyhow::Result<bool> {
        self.add_pending_at(event_type, target, actor, now_ms())
    }

    fn add_pending_at(&self, event_type: &str, target: &str, actor: &str, now: i64) -> anyhow::Result<bool> {
        let key = format!("{event_type}:{target}");
        self.edit_pending(|pending, written| {
            let in_flight = pending.contains_key(&key)
                && written.get(&key).is_some_and(|at| now - at < ACTION_MARKER_FRESH_MS);
            if in_flight {
                return false;
            }
            pending.insert(key.clone(), actor.to_string());
            written.insert(key, now);
            true
        })
    }

    pub fn take_pending(&self, event_type: &str, target: &str) -> anyhow::Result<Option<String>> {
        let key = format!("{event_type}:{target}");
        self.edit_pending(|pending, written| {
            written.remove(&key);
            pending.remove(&key)
        })
    }

    pub fn take_pending_from_dir(
        data_dir: &Path,
        event_type: &str,
        target: &str,
    ) -> anyhow::Result<Option<String>> {
        Self::open(data_dir).take_pending(event_type, target)
    }

    pub fn set_timed_ban(&self, target: &str, timed_ban: TimedBan) -> anyhow::Result<()> {
        self.edit_timed_bans(|timed| { timed.insert(target.to_string(), timed_ban); })
    }

    pub fn remove_timed_ban(&self, target: &str) -> anyhow::Result<bool> {
        self.edit_timed_bans(|timed| timed.remove(target).is_some())
    }

    pub fn timed_bans(&self) -> HashMap<String, TimedBan> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = self.read_disk() { *value = fresh; }
        read_map(&value, "timedBans")
    }

    pub fn is_ban_info_owner(&self, target: &str, owner: &str) -> bool {
        self.bans().get(target).is_some_and(|info| {
            info.owner_snowflake.as_deref().is_none_or(|stored| stored == owner)
        })
    }

    pub fn set_ban_info_tags(&self, target: &str, tags: Vec<String>) -> anyhow::Result<bool> {
        self.edit_bans(|bans| match bans.get_mut(target) {
            Some(info) => { info.tags = Some(tags); true }
            None => false,
        })
    }

    pub fn set_ban_info_description(&self, target: &str, description: String) -> anyhow::Result<bool> {
        self.edit_bans(|bans| match bans.get_mut(target) {
            Some(info) => { info.description = Some(description); true }
            None => false,
        })
    }

    pub fn take_ban_info(&self, target: &str) -> anyhow::Result<Option<PendingBanInfo>> {
        self.edit_bans(|bans| bans.remove(target))
    }

    /// Puts back a record [`Self::take_ban_info`] removed, for an audit entry
    /// that could not be delivered and will be met again. A record written
    /// for the same target in the meantime is newer and is left alone.
    pub fn restore_ban_info(&self, target: &str, info: PendingBanInfo) -> anyhow::Result<()> {
        self.edit_bans(|bans| {
            bans.entry(target.to_string()).or_insert(info);
        })
    }

    /// The audit poller does not run inside Serenity's type map, so it opens
    /// the same Java-compatible file at the moment a ban audit arrives.
    pub fn take_from_dir(data_dir: &Path, target: &str) -> anyhow::Result<Option<PendingBanInfo>> {
        Self::open(data_dir).take_ban_info(target)
    }

    fn bans(&self) -> HashMap<String, PendingBanInfo> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = self.read_disk() {
            *value = fresh;
        }
        read_map(&value, "pendingBanInfo")
    }

    fn edit_bans<T>(&self, edit: impl FnOnce(&mut HashMap<String, PendingBanInfo>) -> T) -> anyhow::Result<T> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = self.read_disk() {
            *value = fresh;
        }
        let mut bans: HashMap<String, PendingBanInfo> = read_map(&value, "pendingBanInfo");
        let output = edit(&mut bans);
        write_map(&mut value, "pendingBanInfo", bans)?;
        let text = serde_json::to_string_pretty(&*value)?;
        celeste_core::file_backups::write(&self.file, &text)?;
        Ok(output)
    }

    /// Edits the action markers together with the time each was written.
    /// The times live in a map of their own so `pendingModActions` keeps the
    /// shape Java reads.
    fn edit_pending<T>(
        &self,
        edit: impl FnOnce(&mut HashMap<String, String>, &mut HashMap<String, i64>) -> T,
    ) -> anyhow::Result<T> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = self.read_disk() {
            *value = fresh;
        }
        let mut pending: HashMap<String, String> = read_map(&value, "pendingModActions");
        let mut written: HashMap<String, i64> = read_map(&value, "pendingModActionTimes");
        let output = edit(&mut pending, &mut written);
        // A time with no marker is left over from a marker Java removed.
        written.retain(|key, _| pending.contains_key(key));
        write_map(&mut value, "pendingModActionTimes", written)?;
        write_map(&mut value, "pendingModActions", pending)?;
        let text = serde_json::to_string_pretty(&*value)?;
        celeste_core::file_backups::write(&self.file, &text)?;
        Ok(output)
    }

    fn edit_timed_bans<T>(&self, edit: impl FnOnce(&mut HashMap<String, TimedBan>) -> T) -> anyhow::Result<T> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = self.read_disk() { *value = fresh; }
        let mut timed: HashMap<String, TimedBan> = read_map(&value, "timedBans");
        let output = edit(&mut timed);
        write_map(&mut value, "timedBans", timed)?;
        let text = serde_json::to_string_pretty(&*value)?;
        celeste_core::file_backups::write(&self.file, &text)?;
        Ok(output)
    }

    fn read_disk(&self) -> Option<serde_json::Value> {
        std::fs::read_to_string(&self.file).ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .filter(serde_json::Value::is_object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_bans_record_goes_back_without_replacing_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let pending = PendingModeration::open(dir.path());
        pending.add_ban_info("usr_x", "111").unwrap();
        pending.set_ban_info_description("usr_x", "first".to_string()).unwrap();
        let taken = pending.take_ban_info("usr_x").unwrap().expect("the record just written");
        assert!(pending.take_ban_info("usr_x").unwrap().is_none());

        pending.restore_ban_info("usr_x", taken.clone()).unwrap();
        let again = pending.take_ban_info("usr_x").unwrap().expect("restored");
        assert_eq!(again.description.as_deref(), Some("first"));
        assert_eq!(again.owner_snowflake.as_deref(), Some("111"));

        pending.add_ban_info("usr_x", "222").unwrap();
        pending.restore_ban_info("usr_x", taken).unwrap();
        let newer = pending.take_ban_info("usr_x").unwrap().expect("the newer record");
        assert_eq!(newer.owner_snowflake.as_deref(), Some("222"));
    }

    #[test]
    fn a_marker_left_behind_stops_blocking_once_it_is_old() {
        let dir = tempfile::tempdir().unwrap();
        let store = PendingModeration::open(dir.path());
        let start = 1_000_000_000_000;
        assert!(store.add_pending_at("group.user.ban", "usr_x", "usr_first", start).unwrap());
        // Seconds later it is a real action in flight.
        assert!(!store.add_pending_at("group.user.ban", "usr_x", "usr_second", start + 5_000).unwrap());
        // Long after, nothing is in flight; the user must be actionable again.
        let later = start + ACTION_MARKER_FRESH_MS;
        assert!(store.add_pending_at("group.user.ban", "usr_x", "usr_second", later).unwrap());
        assert_eq!(store.take_pending("group.user.ban", "usr_x").unwrap().as_deref(), Some("usr_second"));

        // A marker from before times were recorded counts as old.
        std::fs::write(
            dir.path().join("pending_moderation_actions.json"),
            r#"{"pendingModActions":{"group.user.unban:usr_y":"usr_old"}}"#,
        ).unwrap();
        assert!(store.add_pending("group.user.unban", "usr_y", "usr_new").unwrap());
    }

    #[test]
    fn an_abandoned_ban_dialog_stops_blocking_once_it_is_old() {
        let dir = tempfile::tempdir().unwrap();
        let store = PendingModeration::open(dir.path());
        let start = 1_000_000_000_000;
        assert!(store.add_ban_info_at("usr_x", "111", start).unwrap());
        store.set_ban_info_tags("usr_x", vec!["old-tag".into()]).unwrap();
        assert!(!store.add_ban_info_at("usr_x", "222", start + 60_000).unwrap());
        // The first moderator closed the dialog and never came back.
        assert!(store.add_ban_info_at("usr_x", "222", start + BAN_DIALOG_FRESH_MS).unwrap());
        assert!(!store.is_ban_info_owner("usr_x", "111"));
        let info = store.take_ban_info("usr_x").unwrap().unwrap();
        assert_eq!(info.owner_snowflake.as_deref(), Some("222"));
        assert!(info.tags.is_none(), "the abandoned dialog's tags do not carry over");
    }

    #[test]
    fn preserves_java_sibling_fields_and_round_trips_ban_info() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pending_moderation_actions.json"), r#"{"timedBans":{"usr_x":{"expiresAt":1}}}"#).unwrap();
        let store = PendingModeration::open(dir.path());
        assert!(store.add_ban_info("usr_target", "123").unwrap());
        assert!(!store.add_ban_info("usr_target", "456").unwrap());
        assert!(store.set_ban_info_tags("usr_target", vec!["spam".into()]).unwrap());
        assert!(store.set_ban_info_description("usr_target", "reason".into()).unwrap());
        let info = store.take_ban_info("usr_target").unwrap().unwrap();
        assert_eq!(info.owner_snowflake.as_deref(), Some("123"));
        assert_eq!(info.tags.unwrap(), vec!["spam"]);
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("pending_moderation_actions.json")).unwrap()).unwrap();
        assert!(saved["timedBans"]["usr_x"].is_object());
    }

    #[test]
    fn pending_actions_use_java_keys_and_deduplicate() {
        let dir = tempfile::tempdir().unwrap();
        let store = PendingModeration::open(dir.path());
        assert!(store.add_pending("group.user.ban", "usr_target", "usr_actor").unwrap());
        assert!(!store.add_pending("group.user.ban", "usr_target", "usr_other").unwrap());
        assert_eq!(
            store.take_pending("group.user.ban", "usr_target").unwrap().as_deref(),
            Some("usr_actor")
        );
        assert!(store.take_pending("group.user.ban", "usr_target").unwrap().is_none());

        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("pending_moderation_actions.json")).unwrap()
        ).unwrap();
        assert!(saved["pendingModActions"].as_object().unwrap().is_empty());
    }

    #[test]
    fn timed_bans_round_trip_in_java_shape() {
        let dir = tempfile::tempdir().unwrap();
        let store = PendingModeration::open(dir.path());
        store.set_timed_ban("usr_target", TimedBan {
            expires_at: 1234,
            actor_user_id: "usr_actor".into(),
            set_at: None,
        }).unwrap();
        let timed = store.timed_bans();
        assert_eq!(timed["usr_target"].expires_at, 1234);
        assert_eq!(timed["usr_target"].actor_user_id, "usr_actor");
        assert!(store.remove_timed_ban("usr_target").unwrap());
    }

    /// One of these used to make every other timed ban permanent.
    #[test]
    fn one_damaged_timer_costs_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pending_moderation_actions.json");
        std::fs::write(
            &file,
            r#"{"timedBans":{"usr_a":{"expiresAt":1,"actorUserId":"m"},"usr_b":{"expiresAt":"soon"},"usr_c":{"expiresAt":2,"actorUserId":"m"}}}"#,
        )
        .unwrap();
        let store = PendingModeration::open(dir.path());
        assert_eq!(store.timed_bans().len(), 2);
        store.set_timed_ban("usr_d", TimedBan { expires_at: 3, actor_user_id: "m".into(), set_at: None }).unwrap();
        assert!(store.remove_timed_ban("usr_a").unwrap());
        let mut left: Vec<_> = PendingModeration::open(dir.path()).timed_bans().into_keys().collect();
        left.sort();
        assert_eq!(left, ["usr_c", "usr_d"]);
        assert!(std::fs::read_to_string(&file).unwrap().contains("soon"), "kept for somebody to look at");
    }

    #[test]
    fn a_timer_never_lifts_a_ban_made_after_it() {
        let set_at = chrono::DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").unwrap().timestamp_millis();
        let timed = TimedBan { expires_at: set_at + 86_400_000, actor_user_id: "usr_actor".into(), set_at: Some(set_at) };
        // The ban made with the timer, a few seconds before it was saved.
        assert!(ban_belongs_to_timer(Some("2026-12-01T11:59:58Z"), &timed));
        // Unbanned by hand, then banned again permanently two days later.
        assert!(!ban_belongs_to_timer(Some("2026-12-03T09:00:00Z"), &timed));
        // Unknown on either side: unchanged behaviour.
        assert!(ban_belongs_to_timer(None, &timed));
        assert!(ban_belongs_to_timer(Some("2026-12-03T09:00:00Z"), &TimedBan { set_at: None, ..timed.clone() }));
    }
}
