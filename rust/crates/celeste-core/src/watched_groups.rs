//! Port of `net.sybyline.scarlet.ScarletWatchedGroups`: a JSON-file-backed
//! map of VRChat group id -> watch metadata (`watched_groups.json`), used to
//! flag groups as malicious/nuisance/community/affiliated with a priority,
//! critical/silent flags, a TTS announcement message, and free-form notes
//! and tags.
//!
//! **Not ported in this pass**: `translateAdvisories`/`restoreAdvisories` (the same not-ported
//! LibreTranslate integration as `celeste_core::moderation_tags`).
//! `message_original`/`notes_original`/`translated_lang` are kept on
//! [`WatchedGroup`] purely so a shared data directory round-trips them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::unique_strings::UniqueStrings;

/// Port of `ScarletWatchedGroups.WatchedGroup.Type`. String values use the
/// exact Java `Enum.name()` spelling via explicit `serde(rename)`, matching
/// the convention in `settings::enums`, so a `watched_groups.json` shared
/// with a Java install round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WatchedGroupType {
    #[default]
    #[serde(rename = "UNKNOWN")]
    Unknown,
    #[serde(rename = "MALICIOUS")]
    Malicious,
    #[serde(rename = "NUISANCE")]
    Nuisance,
    #[serde(rename = "COMMUNITY")]
    Community,
    #[serde(rename = "AFFILIATED")]
    Affiliated,
    /// Celeste's own moderators: a group whose members hold authority here,
    /// so they are exempt from the automatic group ban and the automatic-ban
    /// list stays inert until at least one of these exists.
    ///
    /// Not a Java type. A `watched_groups.json` containing `STAFF` entries
    /// is readable by Celeste only -- the Java build treats an unknown enum
    /// name as a hard read error, so this file no longer round-trips to it.
    #[serde(rename = "STAFF")]
    Staff,
    #[serde(rename = "OTHER")]
    Other,
}

impl WatchedGroupType {
    pub const ALL: [WatchedGroupType; 7] = [
        WatchedGroupType::Unknown,
        WatchedGroupType::Malicious,
        WatchedGroupType::Nuisance,
        WatchedGroupType::Community,
        WatchedGroupType::Affiliated,
        WatchedGroupType::Staff,
        WatchedGroupType::Other,
    ];

    /// The exact Java `Enum.name()` string (`DEnumString::value()`/`display()`
    /// both just return `this.name()`).
    pub fn as_str(&self) -> &'static str {
        match self {
            WatchedGroupType::Unknown => "UNKNOWN",
            WatchedGroupType::Malicious => "MALICIOUS",
            WatchedGroupType::Nuisance => "NUISANCE",
            WatchedGroupType::Community => "COMMUNITY",
            WatchedGroupType::Affiliated => "AFFILIATED",
            WatchedGroupType::Staff => "STAFF",
            WatchedGroupType::Other => "OTHER",
        }
    }

    /// Port of the enum's `text_color` field: the row colour a player gets
    /// in the instance table when they're in a group of this type.
    /// `UNKNOWN` and `OTHER` carry no colour in Java either.
    pub fn text_color(&self) -> Option<(u8, u8, u8)> {
        match self {
            WatchedGroupType::Malicious => Some((235, 95, 95)),
            WatchedGroupType::Nuisance => Some((235, 165, 65)),
            WatchedGroupType::Community => Some((95, 200, 120)),
            WatchedGroupType::Affiliated => Some((95, 165, 235)),
            // Staff carry no row colour of their own: they are already
            // badged, and a moderator's row should not look like a hit.
            WatchedGroupType::Unknown
            | WatchedGroupType::Staff
            | WatchedGroupType::Other => None,
        }
    }

    pub fn parse(value: &str) -> Option<WatchedGroupType> {
        WatchedGroupType::ALL
            .into_iter()
            .find(|t| t.as_str() == value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchedGroup {
    pub id: String,
    #[serde(default)]
    pub r#type: WatchedGroupType,
    #[serde(default)]
    pub tags: UniqueStrings,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub silent: bool,
    pub message: Option<String>,
    pub notes: Option<String>,
    #[serde(rename = "messageOriginal", default)]
    pub message_original: Option<String>,
    #[serde(rename = "notesOriginal", default)]
    pub notes_original: Option<String>,
    #[serde(rename = "translatedLang", default)]
    pub translated_lang: Option<String>,
    /// The group's name the last time VRChat reported it, learned from the
    /// membership lookups that already happen when someone is flagged.
    ///
    /// A watched entry is keyed by `grp_` id and carries no name of its
    /// own, so a group that renames keeps being detected while every human
    /// reference to it silently goes stale — a moderator checks the profile
    /// for the name in their own `message`, sees a different group, and
    /// concludes the flag was wrong. Recording what VRChat currently calls
    /// it is what makes a rename visible.
    ///
    /// Additive and camelCase, so a `watched_groups.json` shared with the
    /// Java build round-trips: Gson ignores keys it does not know.
    #[serde(rename = "lastSeenName", default)]
    pub last_seen_name: Option<String>,
}

/// Marks a watched group that VRChat no longer serves.
///
/// Applied and cleared only by the automatic re-check in the desktop app:
/// it is deliberately *not* offered by any Discord command, because a hand
/// applied one would silence a live group with no way to tell it apart from
/// a genuinely dead one.
///
/// A tag rather than a [`WatchedGroupType`] so the group keeps whatever it
/// was classified as -- `MALICIOUS` with the note explaining why is the part
/// worth keeping if the group ever comes back.
pub const REMOVED_TAG: &str = "REMOVED";

impl WatchedGroup {
    /// Whether VRChat answered 404 for this group the last time Celeste
    /// asked. Case-insensitive, so a tag typed into a hand-edited file in
    /// any case still counts.
    pub fn is_removed(&self) -> bool {
        self.tags.iter().any(|tag| tag.eq_ignore_ascii_case(REMOVED_TAG))
    }

    pub fn new(id: impl Into<String>) -> Self {
        WatchedGroup {
            id: id.into(),
            r#type: WatchedGroupType::Unknown,
            tags: UniqueStrings::new(),
            priority: 0,
            critical: false,
            silent: false,
            message: None,
            notes: None,
            message_original: None,
            notes_original: None,
            translated_lang: None,
            last_seen_name: None,
        }
    }
}

/// What a marking pass did, and what the file says afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovedMarkOutcome {
    /// Entries that were not marked before and are now.
    pub newly_marked: usize,
    /// Entries carrying the mark in the file after the write, or `None`
    /// when the file could not be read back.
    pub persisted: Option<usize>,
}

/// What an import into a watched list did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportCount {
    pub added: usize,
    /// Already on the list, and left as they were.
    pub kept: usize,
    /// Left out, having no id that could be on the list.
    pub ignored: usize,
}

impl std::fmt::Display for ImportCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} added", self.added)?;
        if self.kept > 0 {
            write!(f, "; {} already on the list and left as they were", self.kept)?;
        }
        if self.ignored > 0 {
            write!(f, "; {} left out because the id isn't valid", self.ignored)?;
        }
        Ok(())
    }
}

pub struct WatchedGroups {
    file: PathBuf,
    groups: Mutex<HashMap<String, WatchedGroup>>,
    /// Entries this version can't read, written back with the rest.
    unknown: Vec<serde_json::Value>,
}

/// An id as VRChat writes them, so a stray space or capital letter in a file
/// or a spreadsheet costs nobody their entry.
pub(crate) fn tidy_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

/// Splits a list that was read into the entries whose id is valid, by id, and
/// the rest as they were written. Those can't be used, but they hold notes
/// somebody typed, and go back into the file with the others.
pub(crate) fn usable<T: serde::Serialize>(
    loaded: Vec<T>,
    unknown: &mut Vec<serde_json::Value>,
    id_of: fn(&mut T) -> &mut String,
    valid: impl Fn(&str) -> bool,
) -> HashMap<String, T> {
    let mut entries = HashMap::new();
    for mut entry in loaded {
        let id = tidy_id(id_of(&mut entry));
        if valid(&id) {
            id_of(&mut entry).clone_from(&id);
            entries.insert(id, entry);
        } else {
            tracing::warn!("Leaving out a watched entry whose id isn't valid: {id}");
            unknown.extend(serde_json::to_value(&entry));
        }
    }
    entries
}

impl WatchedGroups {
    /// Port of the constructor + `load()`: only entries whose `id` starts
    /// with `grp_` are used, matching Java's filter (defends against a
    /// hand-edited or legacy-imported file carrying a stray/malformed id).
    pub fn open(dir: &Path, file_name: &str) -> Self {
        let file = dir.join(file_name);
        let (loaded, mut unknown) = crate::file_backups::read_list::<WatchedGroup>(&file);
        let groups = usable(loaded, &mut unknown, |group| &mut group.id, |id| id.starts_with("grp_"));
        let list = WatchedGroups {
            file,
            groups: Mutex::new(groups),
            unknown,
        };
        if !list.file.is_file() {
            list.save();
        }
        list
    }

    fn save(&self) {
        let guard = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        let groups: Vec<&WatchedGroup> = guard.values().collect();
        match crate::file_backups::list_json(&groups, &self.unknown) {
            Ok(json) => {
                if let Err(err) = crate::file_backups::write(&self.file, &json) {
                    tracing::error!(
                        "Exception saving watched groups {}: {}",
                        self.file.display(),
                        err
                    );
                }
            }
            Err(err) => tracing::error!(
                "Exception serializing watched groups {}: {}",
                self.file.display(),
                err
            ),
        }
    }

    pub fn get_watched_group(&self, group_id: &str) -> Option<WatchedGroup> {
        self.groups.lock().unwrap_or_else(|e| e.into_inner()).get(group_id).cloned()
    }

    /// Whether any entry is typed `STAFF`.
    ///
    /// This is what the automatic-ban gate asks: Celeste refuses to ban
    /// anyone until it has been told where moderators come from, so that a
    /// half-configured install cannot produce false positives.
    pub fn has_staff_group(&self) -> bool {
        self.groups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|group| group.r#type == WatchedGroupType::Staff)
    }

    pub fn get_all(&self) -> Vec<WatchedGroup> {
        self.groups.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// Serializes the current list in the same pretty-printed JSON array
    /// format as the Java `exportJson` implementation.
    pub fn export_json(&self) -> Result<Vec<u8>> {
        let groups: Vec<WatchedGroup> = self.groups.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        serde_json::to_vec_pretty(&groups).context("serializing watched groups")
    }

    /// Imports Java-compatible watched-group JSON. Invalid ids and `null`
    /// array entries are ignored, just as they are when loading the file.
    pub fn import_json(&self, input: &[u8]) -> Result<ImportCount> {
        let groups: Vec<Option<WatchedGroup>> =
            serde_json::from_slice(without_mark(input)).context("parsing watched groups JSON")?;
        Ok(self.import_groups(groups.into_iter().flatten()))
    }

    /// Imports the six-column legacy Excel CSV used by Celeste Java:
    /// id, legacy type, unused, critical, message, tags.
    pub fn import_legacy_csv(&self, input: &[u8]) -> Result<ImportCount> {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(input);
        let mut groups = Vec::new();
        for (index, record) in reader.records().enumerate() {
            let record = record.with_context(|| format!("parsing CSV row {}", index + 1))?;
            if record.len() < 6 {
                anyhow::bail!(
                    "CSV row {} has {} columns; expected at least 6",
                    index + 1,
                    record.len()
                );
            }
            let mut group = WatchedGroup::new(&record[0]);
            group.r#type = imported_type(&record[1]);
            group.critical = record[3].eq_ignore_ascii_case("true");
            group.message = Some(record[4].to_string());
            for tag in record[5]
                .split([',', ';', '/', '|'])
                .filter(|tag| !tag.is_empty())
            {
                group.tags.add(tag.to_lowercase());
            }
            groups.push(group);
        }
        Ok(self.import_groups(groups))
    }

    /// Adds the groups that aren't on the list yet. One that is keeps its
    /// notes, tags and message: an import used to replace them.
    fn import_groups(&self, groups: impl IntoIterator<Item = WatchedGroup>) -> ImportCount {
        let mut count = ImportCount::default();
        {
            let mut current = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            for mut group in groups {
                group.id = tidy_id(&group.id);
                if !group.id.starts_with("grp_") {
                    count.ignored += 1;
                    continue;
                }
                match current.entry(group.id.clone()) {
                    std::collections::hash_map::Entry::Occupied(_) => count.kept += 1,
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(group);
                        count.added += 1;
                    }
                }
            }
        }
        if count.added > 0 {
            self.save();
        }
        count
    }

    pub fn add_watched_group(&self, group: WatchedGroup) {
        self.groups.lock().unwrap_or_else(|e| e.into_inner()).insert(group.id.clone(), group);
        self.save();
    }

    pub fn remove_watched_group(&self, group_id: &str) -> bool {
        let removed = self.groups.lock().unwrap_or_else(|e| e.into_inner()).remove(group_id).is_some();
        if removed {
            self.save();
        }
        removed
    }

    /// Records what VRChat currently calls this group, and reports a
    /// rename.
    ///
    /// Returns `Some(previous_name)` only when a *different* name was
    /// already stored — that is a rename worth telling someone about.
    /// First sighting returns `None`: there is nothing to compare against
    /// yet, and reporting every entry as "renamed" the first time Celeste
    /// sees it would be noise that trains people to ignore the signal.
    ///
    /// Saves only when something changed, because this runs on every flag.
    pub fn record_seen_name(&self, group_id: &str, name: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let previous = {
            let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            let group = groups.get_mut(group_id)?;
            match group.last_seen_name.as_deref() {
                Some(stored) if stored == name => return None, // unchanged; no write
                Some(stored) => {
                    let stored = stored.to_string();
                    group.last_seen_name = Some(name.to_string());
                    Some(stored)
                }
                None => {
                    group.last_seen_name = Some(name.to_string());
                    None
                }
            }
        };
        self.save();
        previous
    }

    /// Marks every group VRChat answered 404 for, in one pass, and writes
    /// the file once.
    ///
    /// Marking one at a time rewrote the whole file per group: a list with
    /// 132 dead groups meant 132 serialisations of every entry, each with
    /// two fsyncs and a backup copy, inside a single UI frame. Beyond being
    /// wasteful, it gave a hundred and thirty-two chances for the last
    /// write to be the one that matters.
    ///
    /// Returns how many entries carry the mark **after** the write, read
    /// back from the file rather than counted from intent, so a caller
    /// reporting this number is describing what is on disk.
    pub fn mark_removed_all(&self, group_ids: &[String]) -> RemovedMarkOutcome {
        let mut newly_marked = 0usize;
        {
            let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            for id in group_ids {
                let Some(group) = groups.get_mut(id) else { continue };
                if group.is_removed() {
                    continue;
                }
                group.tags.add(REMOVED_TAG);
                newly_marked += 1;
            }
        }
        if newly_marked > 0 {
            self.save();
        }
        RemovedMarkOutcome {
            newly_marked,
            persisted: self.persisted_removed_count(),
        }
    }

    /// How many entries the *file* says are marked.
    ///
    /// Re-read rather than counted in memory: the point of this number is
    /// to catch the case where memory and disk disagree, which counting
    /// memory twice cannot do.
    pub fn persisted_removed_count(&self) -> Option<usize> {
        let raw = std::fs::read(&self.file).ok()?;
        let parsed: Vec<serde_json::Value> = serde_json::from_str(crate::file_backups::plain_text(&raw)?).ok()?;
        let groups = parsed.into_iter().filter_map(|entry| serde_json::from_value::<WatchedGroup>(entry).ok());
        Some(groups.filter(WatchedGroup::is_removed).count())
    }

    /// Clears the mark after a group answers again, returning whether it
    /// had been marked. A group that comes back is immediately a normal
    /// watched group again -- the tag is the only thing that changes, so
    /// its type, priority, message and notes are exactly as they were.
    pub fn clear_removed(&self, group_id: &str) -> bool {
        let cleared = {
            let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            let Some(group) = groups.get_mut(group_id) else {
                return false;
            };
            if !group.is_removed() {
                return false; // the common case: nothing to clear, no write
            }
            let removed: Vec<String> = group
                .tags
                .iter()
                .filter(|tag| tag.eq_ignore_ascii_case(REMOVED_TAG))
                .cloned()
                .collect();
            for tag in &removed {
                group.tags.remove(tag);
            }
            true
        };
        if cleared {
            self.save();
        }
        cleared
    }

    /// Mutates the watched group in place via `f`, then saves -- the shape
    /// every `set-*`/`add-tag`/`remove-tag` subcommand needs (look up,
    /// check/compare, mutate, save), matching Java's "get the reference,
    /// mutate its fields, call `.save()`" pattern without needing a lock
    /// held across the whole call.
    pub fn update(
        &self,
        group_id: &str,
        f: impl FnOnce(&mut WatchedGroup),
    ) -> Option<WatchedGroup> {
        let updated = {
            let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            let group = groups.get_mut(group_id)?;
            f(group);
            group.clone()
        };
        self.save();
        Some(updated)
    }
}

/// A type out of a spreadsheet: one of the names Celeste uses, or the one it
/// had in the old Excel list.
pub(crate) fn imported_type(value: &str) -> WatchedGroupType {
    let value = value.trim().to_ascii_uppercase();
    WatchedGroupType::ALL.into_iter().find(|kind| kind.as_str() == value).unwrap_or(match value.as_str() {
        "TOXIC" => WatchedGroupType::Malicious,
        "WATCH" => WatchedGroupType::Nuisance,
        "SPECIAL" => WatchedGroupType::Community,
        "PARTNER" => WatchedGroupType::Affiliated,
        _ => WatchedGroupType::Other,
    })
}

/// JSON somebody picked, without the mark a Windows editor may have put at
/// its start.
pub(crate) fn without_mark(input: &[u8]) -> &[u8] {
    input.strip_prefix("\u{feff}".as_bytes()).unwrap_or(input)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_entry_with_a_wrong_id_keeps_its_notes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("watched_groups.json");
        std::fs::write(&file, r#"[{"id":" GRP_A","notes":"mine"},{"id":"gpr_b","notes":"typed by hand"}]"#).unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert_eq!(groups.get_watched_group("grp_a").unwrap().notes.as_deref(), Some("mine"));
        assert_eq!(groups.get_all().len(), 1);
        groups.add_watched_group(WatchedGroup::new("grp_c"));
        assert!(std::fs::read_to_string(&file).unwrap().contains("typed by hand"));
    }

    #[test]
    fn a_spreadsheet_import_keeps_its_types_and_says_what_it_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let count = groups
            .import_legacy_csv(b"id,type,x,critical,message,tags\nGRP_a,Malicious,,true,m,\ngrp_b,WATCH,,,m,\n")
            .unwrap();
        assert_eq!(count, ImportCount { added: 2, kept: 0, ignored: 1 });
        assert_eq!(count.to_string(), "2 added; 1 left out because the id isn't valid");
        assert_eq!(groups.get_watched_group("grp_a").unwrap().r#type, WatchedGroupType::Malicious);
        assert_eq!(groups.get_watched_group("grp_b").unwrap().r#type, WatchedGroupType::Nuisance);
        assert_eq!(groups.import_json("\u{feff}[{\"id\":\"grp_d\"}]".as_bytes()).unwrap().added, 1);
    }

    /// A real watch list that has been running a while hits this with over
    /// a hundred dead groups at once. The count the pass reports has to be
    /// the count the file ends up holding -- a summary line that overstates
    /// what happened is worse than no summary at all.
    #[test]
    fn marking_a_whole_list_writes_once_and_reports_what_landed() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let ids: Vec<String> = (0..132).map(|i| format!("grp_{i:04}")).collect();
        for id in &ids {
            groups.add_watched_group(WatchedGroup::new(id.clone()));
        }

        let outcome = groups.mark_removed_all(&ids);
        assert_eq!(outcome.newly_marked, 132);
        assert_eq!(outcome.persisted, Some(132), "the file has to agree with the report");

        let reopened = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert_eq!(reopened.get_all().iter().filter(|g| g.is_removed()).count(), 132);

        // A second pass over the same ids is not news and writes nothing.
        let again = groups.mark_removed_all(&ids);
        assert_eq!(again.newly_marked, 0);
        assert_eq!(again.persisted, Some(132));
    }

    /// A group VRChat has deleted keeps everything that made the entry
    /// worth having. The whole point of marking rather than deleting is
    /// that the moderator's reason for watching it survives.
    #[test]
    fn a_removed_group_keeps_its_type_message_and_other_tags() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let mut group = WatchedGroup::new("grp_1");
        group.r#type = WatchedGroupType::Malicious;
        group.critical = true;
        group.message = Some("crasher group".to_string());
        group.tags.add("racism");
        groups.add_watched_group(group);

        let ids = vec!["grp_1".to_string()];
        assert_eq!(groups.mark_removed_all(&ids).newly_marked, 1, "marking a live entry is news");
        assert_eq!(groups.mark_removed_all(&ids).newly_marked, 0, "marking it again writes nothing");

        let stored = groups.get_watched_group("grp_1").unwrap();
        assert!(stored.is_removed());
        assert_eq!(stored.r#type, WatchedGroupType::Malicious);
        assert!(stored.critical);
        assert_eq!(stored.message.as_deref(), Some("crasher group"));
        assert!(stored.tags.contains("racism"), "the moderator's own tags are untouched");
    }

    /// The recovery path, which is the reason a 404 marks rather than
    /// deletes: VRChat 404s a group for a day, or it goes private and
    /// comes back, and the entry has to return to exactly what it was.
    #[test]
    fn a_group_that_answers_again_goes_straight_back_to_normal() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let mut group = WatchedGroup::new("grp_1");
        group.tags.add("racism");
        groups.add_watched_group(group);

        groups.mark_removed_all(&["grp_1".to_string()]);
        assert!(groups.clear_removed("grp_1"), "clearing a marked entry is news");
        assert!(!groups.clear_removed("grp_1"), "clearing an unmarked entry writes nothing");

        let stored = groups.get_watched_group("grp_1").unwrap();
        assert!(!stored.is_removed());
        assert!(stored.tags.contains("racism"));
    }

    /// The mark has to survive a restart, or every launch re-reports the
    /// same dead groups as news.
    #[test]
    fn the_mark_survives_a_reopen_and_is_read_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        {
            let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
            groups.add_watched_group(WatchedGroup::new("grp_1"));
            groups.mark_removed_all(&["grp_1".to_string()]);
        }
        let reopened = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert!(reopened.get_watched_group("grp_1").unwrap().is_removed());
        assert_eq!(
            reopened.mark_removed_all(&["grp_1".to_string()]).newly_marked,
            0,
            "a reopened mark is not news again"
        );

        let mut hand_edited = WatchedGroup::new("grp_2");
        hand_edited.tags.add("removed");
        assert!(hand_edited.is_removed(), "a hand-edited file in any case still counts");
    }

    /// The confusion this guards: "Black Squad" renamed itself, the watched
    /// entry stores only a grp_ id, and a moderator checking the profile
    /// saw a different group name and concluded the flag was wrong. The
    /// first sighting is not a rename; the second, different one is.
    #[test]
    fn records_the_current_name_and_reports_only_a_real_rename() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        groups.add_watched_group(WatchedGroup::new("grp_1"));

        assert_eq!(groups.record_seen_name("grp_1", "Black Squad"), None, "first sighting is not a rename");
        assert_eq!(groups.get_watched_group("grp_1").unwrap().last_seen_name.as_deref(), Some("Black Squad"));

        assert_eq!(groups.record_seen_name("grp_1", "Black Squad"), None, "same name twice is not a rename");

        assert_eq!(
            groups.record_seen_name("grp_1", "masmavia").as_deref(),
            Some("Black Squad"),
            "a different name is a rename, and reports what it was called before"
        );
        assert_eq!(groups.get_watched_group("grp_1").unwrap().last_seen_name.as_deref(), Some("masmavia"));
    }

    #[test]
    fn ignores_blank_names_and_unknown_groups() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        groups.add_watched_group(WatchedGroup::new("grp_1"));
        assert_eq!(groups.record_seen_name("grp_1", "   "), None);
        assert!(groups.get_watched_group("grp_1").unwrap().last_seen_name.is_none());
        assert_eq!(groups.record_seen_name("grp_missing", "Whatever"), None);
    }

    /// A watched_groups.json shared with the Java build must round-trip:
    /// the new key is additive, and an entry written without it loads.
    #[test]
    fn last_seen_name_round_trips_and_is_optional() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("watched_groups.json"),
            br#"[{"id":"grp_1","type":"MALICIOUS","message":"Kick On Site"}]"#,
        )
        .unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert!(groups.get_watched_group("grp_1").unwrap().last_seen_name.is_none());

        groups.record_seen_name("grp_1", "masmavia");
        let reopened = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert_eq!(reopened.get_watched_group("grp_1").unwrap().last_seen_name.as_deref(), Some("masmavia"));
        let raw = std::fs::read_to_string(dir.path().join("watched_groups.json")).unwrap();
        assert!(raw.contains("lastSeenName"), "camelCase key, for Java compatibility");
    }

    use super::*;

    #[test]
    fn watched_group_type_round_trips_java_names() {
        for t in WatchedGroupType::ALL {
            assert_eq!(WatchedGroupType::parse(t.as_str()), Some(t));
        }
        assert_eq!(WatchedGroupType::Malicious.as_str(), "MALICIOUS");
    }

    #[test]
    fn add_get_remove_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert!(groups.get_watched_group("grp_1").is_none());
        groups.add_watched_group(WatchedGroup::new("grp_1"));
        assert!(groups.get_watched_group("grp_1").is_some());
        assert!(groups.remove_watched_group("grp_1"));
        assert!(groups.get_watched_group("grp_1").is_none());
        assert!(!groups.remove_watched_group("grp_1"));
    }

    #[test]
    fn open_filters_out_non_group_ids() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("watched_groups.json");
        std::fs::write(&file, r#"[{"id":"grp_1"},{"id":"usr_bad"}]"#).unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert_eq!(groups.get_all().len(), 1);
        assert!(groups.get_watched_group("grp_1").is_some());
    }

    #[test]
    fn update_mutates_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        groups.add_watched_group(WatchedGroup::new("grp_1"));
        let updated = groups.update("grp_1", |g| g.critical = true).unwrap();
        assert!(updated.critical);
        assert!(groups.get_watched_group("grp_1").unwrap().critical);
    }

    #[test]
    fn update_on_missing_group_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        assert!(groups
            .update("grp_missing", |g| g.critical = true)
            .is_none());
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        {
            let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
            let mut group = WatchedGroup::new("grp_1");
            group.priority = 5;
            group.tags.add("toxic");
            groups.add_watched_group(group);
        }
        let reopened = WatchedGroups::open(dir.path(), "watched_groups.json");
        let group = reopened.get_watched_group("grp_1").unwrap();
        assert_eq!(group.priority, 5);
        assert!(group.tags.contains("toxic"));
    }

    #[test]
    fn imports_legacy_csv_and_exports_json() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let csv =
            b"grp_one,TOXIC,unused,true,Alert,TagA;TAGB\ninvalid,WATCH,unused,false,nope,tag\n";
        assert_eq!(groups.import_legacy_csv(csv).unwrap().added, 1);
        let group = groups.get_watched_group("grp_one").unwrap();
        assert_eq!(group.r#type, WatchedGroupType::Malicious);
        assert!(group.critical);
        assert!(group.tags.contains("taga"));
        let exported: Vec<WatchedGroup> =
            serde_json::from_slice(&groups.export_json().unwrap()).unwrap();
        assert_eq!(exported.len(), 1);
    }

    #[test]
    fn an_import_adds_new_groups_and_leaves_existing_ones_alone() {
        let dir = tempfile::tempdir().unwrap();
        let groups = WatchedGroups::open(dir.path(), "watched_groups.json");
        let mut original = WatchedGroup::new("grp_one");
        original.notes = Some("mine".into());
        groups.add_watched_group(original);
        let count = groups.import_json(br#"[{"id":"grp_one","priority":9},{"id":"grp_two"}]"#).unwrap();
        assert_eq!(count, ImportCount { added: 1, kept: 1, ignored: 0 });
        assert_eq!(groups.get_watched_group("grp_one").unwrap().notes.as_deref(), Some("mine"));
        assert_eq!(count.to_string(), "1 added; 1 already on the list and left as they were");
    }
}
