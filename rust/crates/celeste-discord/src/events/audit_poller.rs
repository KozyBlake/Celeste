//! VRChat group-audit polling and Discord delivery.
//!
//! This ports the durable core of `Scarlet.queryEmit` and the moderation
//! branch of `ScarletDiscord.process`: a five-minute overlap, bounded
//! catch-up windows, audit-id deduplication, Java-compatible metadata files,
//! configured normal/secret routing, event-specific Java-style embeds,
//! instance-monitor threads, and moderation threads with tag and description
//! controls. Every known event is persisted even when no Discord route is
//! configured, matching Java's overlap/deduplication behavior.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use celeste_core::data::{AuditEntryMetadata, CelesteData};
use celeste_core::moderation_tags::ModerationTags;
use celeste_core::settings::Settings;
use celeste_core::staff_list::StaffList;
use celeste_core::watched_entities::WatchedEntities;
use celeste_vrchat::client::GroupAuditLogFilter;
use celeste_vrchat::models::GroupAuditLogEntry;
use serenity::builder::{
    CreateActionRow, CreateAllowedMentions, CreateButton, CreateEmbed, CreateEmbedAuthor,
    CreateEmbedFooter, CreateMessage, CreateThread, EditMessage,
};
use serenity::model::channel::AutoArchiveDuration;
use serenity::model::id::{ChannelId, MessageId};
use serenity::model::Colour;

use crate::data::{DiscordConfigStore, SharedHttp, SharedVrChatClient};

static POLL_SOON: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn poll_soon() {
    POLL_SOON.notify_one();
}

const OVERLAP_MINUTES: i64 = 5;
const MAX_QUERY_HOURS: i64 = 24;

pub struct AuditPoller {
    vrchat: SharedVrChatClient,
    http: SharedHttp,
    config: Arc<DiscordConfigStore>,
    data: Arc<CelesteData>,
    settings: Arc<Settings>,
    secret_staff: Arc<StaffList>,
    moderation_tags: Arc<ModerationTags>,
    watched_users: Arc<WatchedEntities>,
    /// Reports a sustained polling outage to the configured ops channel.
    /// Without this a broken poll is a line in a log file nobody reads,
    /// and the window carries on looking healthy while no moderation
    /// reaches Discord — which is indistinguishable from a quiet night.
    health: Arc<crate::health::OpsHealthReporter>,
    /// The entry currently being held back because Discord refused it, and
    /// when that started. See [`AuditPoller::keep_holding`].
    held: std::sync::Mutex<Option<(String, std::time::Instant)>>,
    emitter: std::sync::Arc<dyn celeste_events::AuditEmitter>,
    ui: std::sync::Arc<dyn celeste_core::ui::CelesteUi>,
    /// Whose timed ban couldn't be lifted and has been reported.
    unban_failures: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// What became of one audit entry.
enum Delivery {
    /// Recorded, and posted wherever it was routed.
    Done,
    /// Discord could not take it. Nothing was recorded, so the next poll
    /// meets it again; the reason is for the log.
    Held(String),
}

/// How long one entry may be refused with a "try again later" answer before
/// Celeste records it undelivered and moves on. Only an entry Discord keeps
/// rejecting reaches this; a Discord that is simply down holds without limit.
const GIVE_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Whether an entry that has been refused for `held_for` is still worth
/// holding the queue for.
fn worth_holding(held_for: std::time::Duration) -> bool {
    held_for < GIVE_UP_AFTER
}

/// Discord's own "not now" answers: a server-side failure, or a rate limit
/// serenity did not absorb. Every other status is a verdict on the request.
fn status_is_transient(status: u16) -> bool {
    status >= 500 || status == 429
}

/// Whether a failed Discord request is the kind that succeeds later: Discord
/// answering with a server error or a rate limit, or not being reachable.
/// Anything else -- no permission in the channel, a deleted channel, a
/// message Discord rejects -- fails the same way every time.
pub(crate) fn is_transient(error: &serenity::Error) -> bool {
    match error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            status_is_transient(response.status_code.as_u16())
        }
        serenity::Error::Http(serenity::http::HttpError::Request(_)) => true,
        _ => false,
    }
}

impl AuditPoller {
    /// Every dependency the poller has is one the rest of the process
    /// already shares, so it takes the bundle rather than eight clones
    /// whose order a caller has to get right.
    pub fn new(
        shared: &crate::data::SharedState,
        emitter: std::sync::Arc<dyn celeste_events::AuditEmitter>,
        ui: std::sync::Arc<dyn celeste_core::ui::CelesteUi>,
    ) -> Self {
        Self {
            emitter,
            ui,
            unban_failures: Default::default(),
            vrchat: shared.vrchat_client.clone(),
            http: shared.http.clone(),
            config: shared.discord_config.clone(),
            data: shared.celeste_data.clone(),
            settings: shared.settings.clone(),
            secret_staff: shared.secret_staff_list.clone(),
            moderation_tags: shared.moderation_tags.clone(),
            watched_users: shared.watched_users.clone(),
            health: shared.health_reporter.clone(),
            held: std::sync::Mutex::new(None),
        }
    }

    /// Whether to go on holding `entry_id` after Discord refused it again.
    /// The clock starts at the first refusal and belongs to that entry.
    fn keep_holding(&self, entry_id: &str) -> bool {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match held.as_ref() {
            Some((id, since)) if id == entry_id => worth_holding(since.elapsed()),
            _ => {
                *held = Some((entry_id.to_string(), std::time::Instant::now()));
                true
            }
        }
    }

    /// Whether this install is meant to be connected to Discord at all. An
    /// install with no bot token records entries without posting them, as
    /// Java's staff mode does, and must never wait for a connection.
    fn discord_token_stored(&self) -> bool {
        celeste_core::settings::registry::registry_string_encrypted(
            self.settings.encrypted.clone(),
            "discord.token",
        )
        .get_or_null()
        .is_some_and(|token| !token.trim().is_empty())
    }

    /// Returns to the pending file what a held entry took out of it, so the
    /// retry finds the moderator and the ban's tags where the first attempt
    /// did.
    fn put_back(
        &self,
        entry: &GroupAuditLogEntry,
        actor_id: Option<String>,
        ban_info: Option<crate::pending_moderation::PendingBanInfo>,
    ) {
        let Some(target_id) = entry.target_id.as_deref() else { return };
        let pending = crate::pending_moderation::PendingModeration::open(self.config.data_dir());
        if let Some(actor_id) = actor_id {
            if let Err(error) = pending.add_pending(&entry.event_type, target_id, &actor_id) {
                tracing::warn!(%error, target_id, "Could not put a held entry's moderator back");
            }
        }
        if let Some(info) = ban_info {
            if let Err(error) = pending.restore_ban_info(target_id, info) {
                tracing::warn!(%error, target_id, "Could not put a held ban's tags and description back");
            }
        }
    }

    fn group_id(&self) -> Option<String> {
        self.settings
            .store
            .get_string(celeste_vrchat::client::GROUP_ID_KEY)
            .filter(|id| !id.trim().is_empty())
    }

    async fn poll_once(&self) -> anyhow::Result<()> {
        let Some(client) = self.vrchat.read().await.clone() else { return Ok(()) };
        let Some(group_id) = self.group_id() else { return Ok(()) };
        let now = client.now();
        let stored = self.settings.last_audit_query.get_or_supply().unwrap_or(now);
        let max_days = i64::from(self.settings.audit_catchup_max_days.get().clamp(1, 90));
        let cursor = usable_cursor(stored, now, max_days);
        if cursor != stored {
            tracing::warn!("The audit log was last read at {stored}, which is ahead of this PC's clock or past the catch-up limit; reading from {cursor}");
            self.settings.last_audit_query.set(Some(cursor));
        }
        let (from, to, mut next_cursor) = query_window(cursor, now);
        let started = std::time::Instant::now();
        let entries = client
            .query_group_audit_logs(&group_id, &GroupAuditLogFilter::between(from, to))
            .await?;
        let fetched = entries.len();
        let mut handled = 0usize;
        let mut held = None;
        let bundle = self.settings.bundle_kick_with_ban.get();
        let entries = if bundle { bans_before_their_kicks(entries) } else { entries };
        for (index, entry) in entries.into_iter().enumerate() {
            let created_at = entry.created_at;
            if self.data.audit_entry_metadata_exists(&entry.id) {
                next_cursor = next_cursor.max(created_at);
                continue;
            }
            match self.process_entry(entry).await {
                Ok(Delivery::Done) => handled += 1,
                Ok(Delivery::Held(reason)) => {
                    // Entries are oldest first, so everything before this
                    // one is recorded. Leave the cursor on it: the next
                    // window then starts before it and meets it again, and
                    // nothing after it is posted out of order.
                    next_cursor = created_at;
                    held = Some((fetched - index, reason));
                    break;
                }
                Err(err) => {
                    handled += 1;
                    tracing::error!("Failed to process VRChat audit entry: {err}");
                }
            }
            next_cursor = next_cursor.max(created_at);
        }
        if let Some((waiting, reason)) = &held {
            tracing::warn!(
                "Holding {waiting} audit {} back: {reason}. Nothing is lost; they are tried again at the next check",
                if *waiting == 1 { "entry" } else { "entries" }
            );
        }
        // A quiet group leaves the cursor where it was, and rewriting the
        // same value every poll only churns the file and its backups.
        if next_cursor != cursor {
            self.settings.last_audit_query.set(Some(next_cursor));
        }
        // Every poll says what it found and whether the cursor moved. A
        // cursor that stops moving is the signature of moderation silently
        // not reaching Discord, and this is where somebody reading the log
        // after the fact can see when it stopped.
        let moved = if next_cursor > cursor {
            format!("caught up to {}", clock(next_cursor))
        } else {
            format!("still at {}", clock(cursor))
        };
        let found = match (fetched, handled) {
            (0, _) => "nothing new".to_string(),
            (total, 0) => format!("{total} entries, all of them already handled"),
            (total, new) if total == new => format!("{new} new entries"),
            (total, new) => format!("{new} new entries out of {total}"),
        };
        tracing::debug!(
            "Checked the group audit log for {}: {found} — took {}ms, {moved}",
            window_label(from, to),
            started.elapsed().as_millis()
        );
        Ok(())
    }

    async fn process_entry(&self, mut entry: GroupAuditLogEntry) -> anyhow::Result<Delivery> {
        let client = self.vrchat.read().await.clone();
        // An entry read late, after Celeste was closed for a while, is about
        // something that is probably over.
        let now = client.as_ref().map_or_else(Utc::now, |client| client.now());
        let recent = now - entry.created_at < Duration::minutes(10);
        let secret = entry.actor_id.as_deref().is_some_and(|id| self.secret_staff.is_id(id));
        let map = if secret { "auditType2secretChannelSf" } else { "auditType2channelSf" };
        let channel = self
            .config
            .map_value(map, &entry.event_type)
            .and_then(crate::data::snowflake)
            .map(ChannelId::new);

        // Decide whether Discord can take this before doing anything that
        // cannot be done twice. Recording an entry while Discord is between
        // connections used to mark it handled without ever posting it.
        let monitored = entry.event_type == "group.instance.create"
            && self
                .config
                .map_value("auditExType2channelSf", "groupex.instance.monitor")
                .is_some_and(|value| !value.trim().is_empty());
        // One copy of the Discord handle for the whole entry, taken here
        // with the lock released at once. Re-reading it later had two
        // failure modes: a disconnect during the lookups below left the
        // later read empty, so the entry was recorded as handled without
        // ever being posted; and holding the read guard across the send let
        // a reconnect's queued write and the error reporter's second read
        // deadlock each other, stopping the poller for good. With this copy,
        // a disconnect simply makes the send fail and the entry is held.
        let http = self.http.read().await.clone();
        if (channel.is_some() || monitored)
            && http.is_none()
            && self.discord_token_stored()
        {
            return Ok(Delivery::Held("Celeste is not connected to Discord right now".to_string()));
        }
        if entry.actor_display_name.is_none() {
            if let (Some(client), Some(actor_id)) = (client.as_ref(), entry.actor_id.as_deref()) {
                if let Ok(actor) = client.get_user(actor_id).await {
                    entry.actor_display_name = actor.display_name;
                }
            }
        }

        let mut metadata = AuditEntryMetadata {
            entry: Some(serde_json::to_value(&entry)?),
            ..AuditEntryMetadata::default()
        };
        if is_moderation(&entry.event_type) {
            if let (Some(client), Some(target_id)) = (client.as_ref(), entry.target_id.as_deref()) {
                let (user, groups, represented) = tokio::join!(
                    client.get_user_snapshot(target_id),
                    client.get_user_groups_snapshot(target_id),
                    client.get_user_represented_group_snapshot(target_id),
                );
                match user {
                    Ok(value) => metadata.snapshot_target_user = Some(value),
                    Err(error) => tracing::warn!(%error, target_id, "Could not snapshot moderation target user"),
                }
                match groups {
                    Ok(value) => metadata.snapshot_target_user_groups = Some(value),
                    Err(error) => tracing::warn!(%error, target_id, "Could not snapshot moderation target groups"),
                }
                match represented {
                    Ok(value) => metadata.snapshot_target_user_represented_group = Some(value),
                    Err(error) => tracing::warn!(%error, target_id, "Could not snapshot moderation target represented group"),
                }
            }
        }
        // What this attempt takes out of the pending file, kept so a held
        // entry can put it back.
        let mut taken_actor = None;
        let mut taken_ban = None;
        if let Some(target_id) = entry.target_id.as_deref() {
            match crate::pending_moderation::PendingModeration::take_pending_from_dir(
                self.config.data_dir(),
                &entry.event_type,
                target_id,
            ) {
                Ok(Some(actor_id)) => {
                    taken_actor = Some(actor_id.clone());
                    metadata.aux_actor_display_name = match client.as_ref() {
                        Some(client) => client.get_user(&actor_id).await.ok()
                            .and_then(|user| user.display_name)
                            .or_else(|| Some(actor_id.clone())),
                        None => Some(actor_id.clone()),
                    };
                    metadata.aux_actor_id = Some(actor_id);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, target_id, "Could not consume pending moderation action"),
            }
        }
        // An unban, by anyone, ends the ban a timer was waiting to lift. Left
        // in place, the timer would later lift whatever ban came next. Only
        // an unban made after the timer was set counts: an older entry seen
        // late must not cancel a timer set since.
        if entry.event_type == "group.user.unban" {
            if let Some(target_id) = entry.target_id.as_deref() {
                let pending = crate::pending_moderation::PendingModeration::open(self.config.data_dir());
                if let Some(timed) = pending.timed_bans().get(target_id) {
                    if timed.set_at.is_none_or(|set_at| entry.created_at.timestamp_millis() > set_at) {
                        let _ = pending.remove_timed_ban(target_id);
                    }
                }
            }
        }
        let mut pending_claimed = false;
        if entry.event_type == "group.user.ban" {
            if let Some(target_id) = entry.target_id.as_deref() {
                match crate::pending_moderation::PendingModeration::take_from_dir(
                    self.config.data_dir(),
                    target_id,
                ) {
                    Ok(Some(info)) => {
                        // Java clears `contentExtra` here, before looking at
                        // the record's contents, so a Celeste-issued ban is
                        // never labelled "Unclaimed".
                        pending_claimed = true;
                        taken_ban = Some(info.clone());
                        if let Some(tags) = info.tags {
                            metadata.entry_tags.add_all(tags);
                        }
                        metadata.entry_description = info.description
                            .map(|description| description.trim().to_string())
                            .filter(|description| !description.is_empty());
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(%error, target_id, "Could not consume pending ban metadata"),
                }
            }
        }
        if entry.event_type == "group.instance.create" {
            // The monitor records this entry against the location as its
            // first step, so finding it there means an earlier attempt at
            // this same entry already opened the monitor and launched the
            // client, and was then held.
            let already_opened = entry
                .target_id
                .as_deref()
                .and_then(|location| self.data.live_instances_get_location_audit(location, false))
                .is_some_and(|audit_id| audit_id == entry.id);
            if !already_opened {
                self.create_instance_monitor(&entry, client.as_deref()).await;
                if let (true, Some(client), Some(location)) = (recent, client.as_ref(), entry.target_id.as_deref()) {
                    // In its own task: it can take a minute, and the events
                    // behind this one were waiting for it.
                    let (client, settings, location) = (client.clone(), self.settings.clone(), location.to_string());
                    tokio::spawn(async move {
                        super::instance_lifecycle::launch_client_into_instance_if_enabled(&client, &settings, &location).await;
                    });
                }
            }
        } else if entry.event_type == "group.instance.close" {
            if let Some(location) = entry.target_id.as_deref() {
                self.data.live_instances_set_location_closed_at(location, entry.created_at);
                self.finalise_playerlist(location).await;
            }
        }
        let previous_instance = if entry.event_type == "group.instance.close" {
            entry
                .target_id
                .as_deref()
                .and_then(|location| self.data.live_instances_get_location_audit(location, false))
                .map(|audit_id| self.data.audit_entry_metadata(&audit_id))
                .filter(AuditEntryMetadata::has_message)
        } else {
            None
        };

        // Only a user has a profile to fetch. An instance, role or post id
        // here cost a request VRChat could only answer with a 404, and left
        // the id in the user cache's known-404 list for good.
        let target = match (client.as_ref(), entry.target_id.as_deref()) {
            (Some(client), Some(target_id)) if target_id.starts_with("usr_") => {
                client.get_user(target_id).await.ok()
            }
            _ => None,
        };

        let ban = channel.and_then(|_| self.ban_behind_kick(&entry));
        let channel = ban.as_ref().map(|(_, thread)| *thread).or(channel);
        metadata.parent_event_id = ban.map(|(id, _)| id);

        if let (Some(http), Some(channel)) = (http, channel) {
            let mut embed = entry_embed(&entry, target.as_ref());
            if let Some(url) = previous_instance.as_ref().and_then(AuditEntryMetadata::message_url) {
                embed = embed.title("Instance Close").url(url);
            }
            let mut message = CreateMessage::new().embed(embed);
            if let Some(previous) = previous_instance.as_ref().filter(|previous| {
                previous
                    .channel_snowflake
                    .as_deref()
                    .and_then(crate::data::snowflake)
                    .is_some_and(|id| id == channel.get())
            }) {
                if let Some(message_id) = previous
                    .message_snowflake
                    .as_deref()
                    .and_then(crate::data::snowflake)
                {
                    message = message
                        .reference_message((channel, MessageId::new(message_id)))
                        .allowed_mentions(CreateAllowedMentions::new().replied_user(false));
                }
            }
            if entry.event_type == "group.request.create" {
                if let Some(target_id) = entry.target_id.as_deref() {
                    message = message.components(group_request_controls(target_id));
                }
            }
            match channel.send_message(&http, message).await {
                Ok(message) => {
                    *self.held.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    self.health
                        .recovered("Audit delivery", "Audit events are reaching their Discord channel again.")
                        .await;
                    metadata.guild_snowflake =
                        crate::data::configured_guild_id(&self.settings, &self.config)
                            .map(|id| id.to_string());
                    metadata.channel_snowflake = Some(channel.get().to_string());
                    metadata.message_snowflake = Some(message.id.get().to_string());
                    // One inside a ban's thread is part of that ban.
                    if is_moderation(&entry.event_type) && !metadata.has_parent_event() {
                        let thread_name = thread_name(&entry);
                        match channel
                            .create_thread_from_message(
                                &http,
                                message.id,
                                CreateThread::new(thread_name)
                                    .auto_archive_duration(AutoArchiveDuration::OneHour),
                            )
                            .await
                        {
                            Ok(thread) => {
                                metadata.thread_snowflake = Some(thread.id.get().to_string());
                                let aux = CreateMessage::new()
                                    .content(moderation_aux_message(
                                        &metadata,
                                        &self.moderation_tags,
                                        pending_claimed,
                                        Some(&self.settings),
                                        &self.data,
                                    ))
                                    .components(moderation_controls(
                                        &entry,
                                        self.settings.timed_bans_enabled.get(),
                                    ));
                                if let Ok(aux_message) = thread.id.send_message(&http, aux).await {
                                    metadata.aux_message_snowflake = Some(aux_message.id.get().to_string());
                                }
                            }
                            Err(err) => tracing::warn!("Could not create moderation thread for {}: {err}", entry.id),
                        }
                    }
                }
                Err(err) => {
                    if is_transient(&err) && self.keep_holding(&entry.id) {
                        self.put_back(&entry, taken_actor, taken_ban);
                        return Ok(Delivery::Held(format!("Discord did not accept one ({err})")));
                    }
                    tracing::error!(
                        "Could not post audit entry {} to Discord channel {channel}, and it will not be tried again: {err}",
                        entry.id
                    );
                    self.health
                        .incident(
                            "Audit delivery",
                            format!(
                                "Celeste could not post a \"{}\" event to <#{channel}>, so it is recorded but \
                                 missing from Discord. Check that the bot can still see and send messages in that \
                                 channel. Error: {err}",
                                event_title(&entry.event_type)
                            ),
                        )
                        .await;
                }
            }
        }

        // Java records known entries even when no route is configured, so
        // overlap polling cannot repeatedly process the same event.
        self.data.set_audit_entry_metadata(&entry.id, metadata);
        if recent {
            self.notify(&entry, target.as_ref());
        }
        // The user's own record lists the moderation entries about them;
        // `/moderation-log` and `/vrchat-user-info` read nothing else.
        if is_moderation(&entry.event_type) {
            if let Some(target_id) = entry.target_id.as_deref().filter(|id| id.starts_with("usr_")) {
                self.data.user_metadata_add_audit_entry(target_id, &entry.id);
            }
        }
        if matches!(entry.event_type.as_str(), "group.instance.kick" | "group.instance.warn") {
            if let Some(target) = target.as_ref() {
                if entry.event_type == "group.instance.kick" {
                    self.emit_suggested_moderation(target).await;
                }
                self.emit_watched_moderation(target).await;
            }
        }
        Ok(Delivery::Done)
    }

    /// A desktop notification about something a moderator just did.
    fn notify(&self, entry: &GroupAuditLogEntry, target: Option<&celeste_vrchat::models::User>) {
        let settings = &self.settings;
        if !is_moderation(&entry.event_type)
            || !settings.notify_desktop_enabled.get()
            || !settings.toast_notify_moderation.get()
        {
            return;
        }
        let who = target.and_then(|target| target.display_name.as_deref()).or(entry.target_id.as_deref());
        let by = entry.actor_display_name.as_deref().unwrap_or("somebody unknown");
        self.ui.desktop_notification(&event_title(&entry.event_type), &format!("{}, by {by}", who.unwrap_or("Unknown")));
    }

    /// The ban this kick came with, and its thread: the same moderator
    /// banning the same person within a minute of it.
    fn ban_behind_kick(&self, kick: &GroupAuditLogEntry) -> Option<(String, ChannelId)> {
        if !self.settings.bundle_kick_with_ban.get() || kick.event_type != "group.instance.kick" {
            return None;
        }
        let ids = self.data.user_metadata(kick.target_id.as_deref()?).audit_entry_ids;
        ids.iter().rev().take(10).find_map(|id| {
            let metadata = self.data.audit_entry_metadata(id);
            let ban: GroupAuditLogEntry = serde_json::from_value(metadata.entry?).ok()?;
            let thread = metadata.thread_snowflake.and_then(crate::data::snowflake)?;
            is_ban_behind_kick(&ban, kick).then(|| (id.clone(), ChannelId::new(thread)))
        })
    }

    async fn emit_suggested_moderation(&self, target: &celeste_vrchat::models::User) {
        // The answer is only ever posted to this channel. With none set the
        // audit-log query below was still made on every kick, for a result
        // nothing could show.
        if self
            .config
            .map_value("auditExType2channelSf", "groupex.heuristic.mod")
            .and_then(crate::data::snowflake)
            .is_none()
        {
            return;
        }
        let Some(client) = self.vrchat.read().await.clone() else { return };
        let Some(group_id) = self.group_id() else { return };
        let period_days = self.settings.heuristic_period_days.get();
        let threshold = self.settings.heuristic_kick_count.get();
        let now = client.now();
        let entries = match client
            .query_group_audit_logs(
                &group_id,
                &GroupAuditLogFilter::between(now - Duration::days(i64::from(period_days)), now)
                    .of_types("group.instance.kick")
                    .about_targets(&target.id),
            )
            .await
        {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, target_id = target.id, "Could not query suggested-moderation history");
                return;
            }
        };
        let kicks = entries
            .iter()
            .filter(|entry| !self.data.audit_entry_metadata(&entry.id).entry_redacted)
            .count();
        if kicks < threshold as usize {
            return;
        }
        let display_name = target.display_name.as_deref().unwrap_or(&target.id);
        let embed = extended_embed(&format!("Suggested Moderation: {display_name}"), 0xFF007F)
            .url(format!("https://vrchat.com/home/user/{}", target.id))
            // Java says "the last (threshold x 24) hours" here, which is not
            // the period it looked at.
            .description(format!(
                "{} has been kicked from group instances {kicks} time{} in the last {period_days} day{}",
                crate::events::audit_emitter::escape_markdown(display_name),
                if kicks == 1 { "" } else { "s" },
                if period_days == 1 { "" } else { "s" },
            ))
            .field("User ID", format!("`{}`", target.id), false);
        self.emit_extended("groupex.heuristic.mod", embed, &target.id).await;
    }

    async fn emit_watched_moderation(&self, target: &celeste_vrchat::models::User) {
        let Some(watched) = self.watched_users.get_watched_entity(&target.id) else { return };
        let display_name = target.display_name.as_deref().unwrap_or(&target.id);
        let tags = watched
            .tags
            .iter()
            .map(|tag| self.moderation_tags.get_tag_label(tag))
            .collect::<Vec<_>>()
            .join(", ");
        let message = watched.message.as_deref().unwrap_or_default();
        // Discord refuses a whole post when one field is empty, and a watched
        // entry with no tags or no message is common, so those read
        // "(none)" rather than costing the post.
        use crate::events::audit_emitter::field_value;
        let none = || "*(none)*".to_string();
        let mut embed = extended_embed(&format!("Watched Moderation: {display_name}"), 0xFF7F7F)
            .url(format!("https://vrchat.com/home/user/{}", target.id));
        if !message.trim().is_empty() {
            embed = embed.description(message);
        }
        let embed = embed
            .field("User ID", format!("`{}`", target.id), false)
            .field("Type", format!("`{}`", watched.r#type.as_str()), false)
            .field("Tags", field_value(tags).unwrap_or_else(none), false)
            .field("Message", field_value(message.to_string()).unwrap_or_else(none), false)
            .field("Critical", format!("`{}`", watched.critical), true)
            .field("Priority", format!("`{}`", watched.priority), true)
            .field("Silent", format!("`{}`", watched.silent), true);
        self.emit_extended("groupex.watched.mod", embed, &target.id).await;
    }

    async fn emit_extended(&self, event_type: &str, embed: CreateEmbed, target_id: &str) {
        let Some(http) = self.http.read().await.clone() else { return };
        let Some(channel) = self
            .config
            .map_value("auditExType2channelSf", event_type)
            .and_then(crate::data::snowflake)
            .map(ChannelId::new)
        else { return };
        let controls = CreateActionRow::Buttons(vec![
            CreateButton::new(format!("vrchat-user-ban:{target_id}"))
                .style(serenity::model::application::ButtonStyle::Danger)
                .label("Ban user"),
            CreateButton::new(format!("vrchat-user-unban:{target_id}"))
                .style(serenity::model::application::ButtonStyle::Success)
                .label("Unban user"),
        ]);
        if let Err(error) = channel
            .send_message(&http, CreateMessage::new().embed(embed).components(vec![controls]))
            .await
        {
            tracing::warn!(%error, event_type, "Could not emit extended moderation event");
        }
    }

    async fn create_instance_monitor(
        &self,
        entry: &GroupAuditLogEntry,
        client: Option<&celeste_vrchat::client::VrChatClient>,
    ) {
        let Some(location) = entry.target_id.as_deref() else { return };
        self.data.live_instances_set_location_audit(location, &entry.id);

        let Some(http) = self.http.read().await.clone() else { return };
        let Some(channel) = self
            .config
            .map_value("auditExType2channelSf", "groupex.instance.monitor")
            .and_then(crate::data::snowflake)
            .map(ChannelId::new)
        else { return };

        let world_id = location.split(':').next().unwrap_or(location);
        let instance_name = location
            .split_once(':')
            .map(|(_, instance)| instance.split('~').next().unwrap_or(instance))
            .unwrap_or("instance");
        let world = match client {
            Some(client) => client
                .get_world_cached(world_id, Utc::now().timestamp_millis() - 86_400_000)
                .await
                .ok(),
            None => None,
        };
        let world_name = world.as_ref().map(|world| world.name.as_str()).unwrap_or(world_id);
        let title = format!("{world_name} ({instance_name})");
        let mut embed = CreateEmbed::new()
            .title(title.clone())
            .url(launch_link(location))
            .colour(Colour::new(0x7f7f7f))
            .footer(CreateEmbedFooter::new(format!(
                "{} {} \u{2727} Extended event",
                celeste_core::identity::APP_NAME,
                celeste_core::identity::VERSION,
            )))
            .timestamp(serenity::model::Timestamp::now());
        if let Some(image) = world.as_ref().and_then(|world| world.image_url.as_deref()) {
            embed = embed.image(image);
        }

        let message = match channel.send_message(&http, CreateMessage::new().embed(embed)).await {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(%error, location, "Could not create instance monitor message");
                return;
            }
        };
        let thread = match channel
            .create_thread_from_message(
                &http,
                message.id,
                CreateThread::new(truncate(&title, 100)).auto_archive_duration(AutoArchiveDuration::OneHour),
            )
            .await
        {
            Ok(thread) => thread,
            Err(error) => {
                tracing::warn!(%error, location, "Could not create instance monitor thread");
                return;
            }
        };
        let aux_message = thread.id.send_message(&http, CreateMessage::new().content("### Instance log")).await.ok();
        self.data.live_instances_set_location_instance_embed_message(
            location,
            crate::data::configured_guild_id(&self.settings, &self.config)
                .map(|id| id.to_string()),
            Some(channel.get().to_string()),
            Some(message.id.get().to_string()),
            Some(thread.id.get().to_string()),
            aux_message.map(|message| message.id.get().to_string()),
            entry.created_at,
        );
        let playerlist_enabled = self
            .config
            .map_value("auditExType2channelSf", "groupex.instance.playerlist")
            .is_some_and(|value| !value.trim().is_empty());
        if playerlist_enabled {
            let playerlist = CreateEmbed::new()
                .title("Live Player List")
                .description("*No players yet*")
                .colour(Colour::new(0x007f7f))
                .timestamp(serenity::model::Timestamp::now());
            let join_button = CreateActionRow::Buttons(vec![
                CreateButton::new_link(launch_link(location)).label("Join Instance"),
            ]);
            match thread
                .id
                .send_message(
                    &http,
                    CreateMessage::new().embed(playerlist).components(vec![join_button]),
                )
                .await
            {
                Ok(message) => self
                    .data
                    .live_instances_set_playerlist_message(location, message.id.get().to_string()),
                Err(error) => tracing::warn!(%error, location, "Could not create live player-list message"),
            }
        }
    }

    async fn finalise_playerlist(&self, location: &str) {
        let Some(instance) = self.data.live_instances_get_location_instance_embed_message(location, false) else { return };
        let (Some(thread_id), Some(message_id)) = (
            instance.thread_snowflake.as_deref().and_then(crate::data::snowflake),
            instance.playerlist_message_snowflake.as_deref().and_then(crate::data::snowflake),
        ) else { return };
        let Some(http) = self.http.read().await.clone() else { return };
        let channel = ChannelId::new(thread_id);
        let message_id = MessageId::new(message_id);
        let message = match channel.message(&http, message_id).await {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(%error, location, "Could not retrieve live player list for finalisation");
                return;
            }
        };
        let Some(existing) = message.embeds.into_iter().next() else { return };
        let embed = CreateEmbed::from(existing)
            .footer(CreateEmbedFooter::new("Session ended"))
            .timestamp(serenity::model::Timestamp::now());
        if let Err(error) = channel
            .edit_message(
                &http,
                message_id,
                EditMessage::new().embed(embed).components(Vec::new()),
            )
            .await
        {
            tracing::warn!(%error, location, "Could not finalise live player list");
        }
    }

    async fn report_timed_ban(&self, client: &celeste_vrchat::client::VrChatClient, target_id: &str, why: &str) {
        let name = match client.get_user_cached(target_id, celeste_vrchat::entity_cache::ALWAYS_PREFER_CACHED).await {
            Ok(user) => user.display_name.unwrap_or_else(|| target_id.to_string()),
            Err(_) => target_id.to_string(),
        };
        self.emitter.emit_action_failure("Lift a timed ban", Some((target_id, &name)), why).await;
    }

    /// Lifts the bans whose time is up. With timed bans turned off too: that
    /// stops new ones, and the ones already given were promised an end.
    async fn process_timed_bans(&self) {
        let Some(client) = self.vrchat.read().await.clone() else { return };
        let Some(group_id) = self.group_id() else { return };
        let pending = crate::pending_moderation::PendingModeration::open(self.config.data_dir());
        for (target_id, timed) in pending.timed_bans() {
            if timed.expires_at > client.now().timestamp_millis() { continue; }
            let banned = match client.get_group_member(&group_id, &target_id).await {
                Ok(Some(member)) => {
                    let banned = crate::commands::vrchat_user_ban::is_banned_member(&member);
                    if banned && !crate::pending_moderation::ban_belongs_to_timer(member.banned_at.as_deref(), &timed) {
                        // They were unbanned and banned again since this timer
                        // was set; the current ban is not this timer's to lift.
                        tracing::info!(target_id, "Timed ban expired, but a newer ban is in place; leaving it and dropping the timer");
                        let _ = pending.remove_timed_ban(&target_id);
                        let why = "Their timed ban is over, but they were banned again after it was given, so they stay banned. Unban them if that isn't right.";
                        self.report_timed_ban(&client, &target_id, why).await;
                        continue;
                    }
                    banned
                }
                Ok(None) => false,
                Err(error) => {
                    tracing::warn!(%error, target_id, "Timed-ban membership lookup failed; will retry");
                    continue;
                }
            };
            if !banned {
                let _ = pending.remove_timed_ban(&target_id);
                continue;
            }
            // The loop works from a snapshot taken before the membership
            // lookup; a moderator may have changed or removed this timer in
            // the meantime. `timed_bans` rereads the file, so act only on the
            // timer as it stands now.
            let current = pending.timed_bans().remove(&target_id);
            match current {
                Some(current) if current.expires_at <= client.now().timestamp_millis() => {}
                _ => continue,
            }
            // `false` means an unban of this person is already marked as
            // on its way. Skipping here made that permanent whenever the
            // marker outlived the attempt that wrote it -- Celeste closing
            // between writing it and unbanning -- and the ban never lifted.
            // They are still banned, so go ahead; the marker is only left
            // for whoever wrote it to clear.
            let marked_here = match pending.add_pending("group.user.unban", &target_id, &timed.actor_user_id) {
                Ok(added) => added,
                Err(error) => {
                    tracing::warn!(%error, target_id, "Could not queue expired timed ban");
                    continue;
                }
            };
            match client.unban_from_group(&group_id, &target_id).await {
                Ok(_) => {
                    let _ = pending.remove_timed_ban(&target_id);
                    self.unban_failures.lock().unwrap_or_else(|e| e.into_inner()).remove(&target_id);
                }
                Err(error) => {
                    if marked_here {
                        let _ = pending.take_pending("group.user.unban", &target_id);
                    }
                    tracing::warn!(%error, target_id, "Timed unban failed; will retry");
                    // It is tried again at every check. One post is enough.
                    let first = self.unban_failures.lock().unwrap_or_else(|e| e.into_inner()).insert(target_id.clone());
                    if first {
                        let why = format!("Their timed ban is over, but the unban failed: {error}. Celeste keeps trying.");
                        self.report_timed_ban(&client, &target_id, &why).await;
                    }
                }
            }
        }
    }

}

/// Port of the `contentExtra` half of
/// `ScarletDiscordJDA.emitUserModeration_auxMessage`.
///
/// Java starts from `"\nUnclaimed"` and clears it *only* when a
/// `group.user.ban` entry consumed a pending ban record — i.e. when the ban
/// was issued through Celeste, so a moderator is already attached to it, even
/// if they supplied neither tags nor a description. `pending_claimed` carries
/// that "we consumed a pending record" signal.
///
/// Deviation: Java renders the tags/description from the *pending record*
/// only, so re-creating an aux message later (`/fix-audit-thread`) always
/// prints a bare "Unclaimed" and drops any tags the entry has since gained.
/// This reads them back off the entry metadata instead, which for a freshly
/// polled entry is the same text Java would print and for a re-created
/// message is strictly more accurate.
pub(crate) fn moderation_aux_content(
    metadata: &AuditEntryMetadata,
    moderation_tags: &ModerationTags,
    pending_claimed: bool,
) -> String {
    let claimed = pending_claimed || metadata.has_tags() || metadata.has_description();
    let mut content = if claimed { String::new() } else { "Unclaimed".to_string() };
    if metadata.has_tags() {
        content.push_str("\n### Tags:\n");
        content.push_str(&metadata.entry_tags.iter()
            .map(|tag| moderation_tags.get_tag_label(tag))
            .collect::<Vec<_>>()
            .join(", "));
    }
    if let Some(description) = metadata.entry_description.as_deref() {
        content.push_str("\n### Description:\n");
        content.push_str(description);
    }
    content.trim_start().to_string()
}

/// Whether the "Discord: Ping on …" setting for this event type is on.
pub(crate) fn pings_on(settings: &Settings, event_type: &str) -> bool {
    match event_type {
        "group.instance.warn" => settings.ping_on_moderation_instance_warn.get(),
        "group.instance.kick" => settings.ping_on_moderation_instance_kick.get(),
        "group.member.remove" => settings.ping_on_moderation_member_remove.get(),
        "group.user.ban" => settings.ping_on_moderation_user_ban.get(),
        "group.user.unban" => settings.ping_on_moderation_user_unban.get(),
        _ => false,
    }
}

/// The first line of a moderation thread's message: who did it.
///
/// Port of the `content` half of Java's `emitUserModeration_auxMessage`.
/// The "Discord: Ping on …" settings existed in the port but nothing read
/// them, so turning one on did nothing and the moderator was never named
/// either. As in Java: a moderator with a linked Discord account is pinged
/// when the setting for that event type is on and named when it is off,
/// and one with no link gets the instruction for making one -- without a
/// link there is nobody to ping.
pub(crate) fn moderation_actor_line(
    metadata: &AuditEntryMetadata,
    ping: bool,
    snowflake: Option<&str>,
) -> String {
    let entry_field = |name: &str| {
        metadata
            .entry
            .as_ref()
            .and_then(|entry| entry.get(name))
            .and_then(serde_json::Value::as_str)
    };
    let aux = metadata.has_aux_actor();
    let actor_id = if aux { metadata.aux_actor_id.as_deref() } else { entry_field("actorId") }.unwrap_or("unknown");
    let display = if aux { metadata.aux_actor_display_name.as_deref() } else { entry_field("actorDisplayName") }
        .unwrap_or(actor_id);
    let display = crate::events::audit_emitter::escape_markdown(display);
    match snowflake {
        Some(snowflake) if ping => format!("<@{snowflake}>"),
        Some(_) => display,
        None => format!(
            "Unknown Discord id for {} {display}\n(Use `/staff-list add` `vrchat-user`:*{actor_id}* `discord-user`:*<your Discord user>* to accomplish this)",
            if aux { "aux actor" } else { "actor" },
        ),
    }
}

/// The whole first message of a moderation thread: who did it, then the
/// claim, tags and description.
pub(crate) fn moderation_aux_message(
    metadata: &AuditEntryMetadata,
    moderation_tags: &ModerationTags,
    pending_claimed: bool,
    settings: Option<&Settings>,
    data: &CelesteData,
) -> String {
    let event_type = metadata
        .entry
        .as_ref()
        .and_then(|entry| entry.get("eventType"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let actor_id = metadata.aux_actor_id.clone().or_else(|| {
        metadata
            .entry
            .as_ref()
            .and_then(|entry| entry.get("actorId"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let snowflake = actor_id.as_deref().and_then(|id| data.linked_snowflake_for(id));
    let ping = settings.is_some_and(|settings| pings_on(settings, event_type));
    let actor = moderation_actor_line(metadata, ping, snowflake.as_deref());
    let rest = moderation_aux_content(metadata, moderation_tags, pending_claimed);
    let message = if rest.is_empty() { actor } else { format!("{actor}\n{rest}") };
    // Discord refuses a longer one whole, and with it the buttons a new
    // event's thread needs. The rest of the room is for "REDACTED".
    if message.chars().count() <= 1950 {
        return message;
    }
    truncate(&message, 1949) + "…"
}

/// Consecutive failed polls before Celeste calls it an outage rather than a
/// hiccup. One failure is usually a transient network blip and alerting on
/// it turns the ops channel into a retry log; three in a row is, at the
/// default interval, three minutes in which no moderation reached Discord.
const FAILURES_BEFORE_ALERT: u32 = 3;

/// Whether this many consecutive failures is an outage worth telling an
/// operator about, rather than a blip to ride out.
fn is_outage(consecutive_failures: u32) -> bool {
    consecutive_failures >= FAILURES_BEFORE_ALERT
}

/// Links the moderation entries recorded before Celeste kept each user's
/// list of them, once per install. It reads every stored entry, so it runs
/// off the async threads and leaves a marker behind.
async fn link_earlier_moderation_to_users(poller: &AuditPoller) {
    let done = celeste_core::settings::registry::registry_string(
        poller.settings.registry_store.clone(),
        "auditUserIndexBuilt",
    );
    if done.get_or_null().is_some() {
        return;
    }
    let data = poller.data.clone();
    match tokio::task::spawn_blocking(move || data.rebuild_user_audit_index(is_moderation)).await {
        Ok(linked) => {
            if linked > 0 {
                tracing::info!(
                    "Linked {linked} earlier moderation entries to the users they were about, so they appear in /moderation-log"
                );
            }
            done.set(Some(celeste_core::identity::VERSION.to_string()));
        }
        Err(error) => tracing::warn!(%error, "Could not link earlier moderation entries to their users; will try again next launch"),
    }
}

pub async fn run(poller: AuditPoller) {
    link_earlier_moderation_to_users(&poller).await;
    let mut consecutive_failures: u32 = 0;
    loop {
        match poller.poll_once().await {
            Ok(()) => {
                consecutive_failures = 0;
                // Including polls that find nothing: a quiet group still
                // proves polling is alive, and the window has no other way
                // to tell quiet from stopped.
                poller.data.note_audit_poll_succeeded();
                // Deliberately silent when no incident is open, so a
                // healthy poll posts nothing.
                poller
                    .health
                    .recovered(
                        "VRChat audit polling",
                        "The group audit log is readable again; moderation events are reaching Discord.",
                    )
                    .await;
            }
            Err(err) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!("VRChat audit poll failed; the cursor was not advanced: {err}");
                if is_outage(consecutive_failures) {
                    // The reporter itself de-duplicates, so this fires once
                    // per outage however long it runs.
                    poller
                        .health
                        .incident(
                            "VRChat audit polling",
                            format!(
                                "Celeste has failed to read the group audit log {consecutive_failures} times in a row, \
                                 so moderation events are not reaching Discord. Common causes are an expired VRChat \
                                 session, the bot losing group-audit-view, or a VRChat API change. The cursor has not \
                                 advanced, so nothing is lost once this clears. Last error: {err}"
                            ),
                        )
                        .await;
                }
            }
        }
        poller.process_timed_bans().await;
        let seconds = poller.settings.audit_polling_interval.get().clamp(10, 300) as u64;
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(seconds)) => {
                tracing::trace!("The {seconds}s wait between audit checks elapsed; checking again");
            }
            _ = POLL_SOON.notified() => {
                // The doorbell: the local VRChat log saw a moderation
                // action, so the next check runs now instead of waiting out
                // the timer. This line is why a kick can reach Discord in a
                // second when the interval is a minute.
                tracing::debug!(
                    "Something happened in the instance, so the audit check is running now rather than waiting up to {seconds}s"
                );
            }
        }
    }
}

/// A timestamp as a clock time, for a log line somebody reads to work out
/// when something stopped. The date is already on every log line.
fn clock(at: DateTime<Utc>) -> String {
    at.format("%H:%M:%S UTC").to_string()
}

/// The window a poll asked VRChat about, said the way a person would.
fn window_label(from: DateTime<Utc>, to: DateTime<Utc>) -> String {
    if from.date_naive() == to.date_naive() {
        format!("{} to {}", clock(from), clock(to))
    } else {
        // A catch-up after downtime can span days, and "21:04 to 09:12"
        // would read as twelve hours rather than three days.
        format!(
            "{} to {}",
            from.format("%Y-%m-%d %H:%M:%S UTC"),
            to.format("%Y-%m-%d %H:%M:%S UTC")
        )
    }
}

/// Where to read on from: where the last read got to, but no further back
/// than the catch-up limit.
///
/// Nor in the future. A PC whose clock was wrong for a while leaves a
/// cursor there, and once the clock was put right every read asked for
/// nothing until that date came round. A day back instead: entries already
/// recorded are skipped.
fn usable_cursor(stored: DateTime<Utc>, now: DateTime<Utc>, max_days: i64) -> DateTime<Utc> {
    if stored > now + Duration::minutes(10) {
        now - Duration::days(1)
    } else {
        stored.max(now - Duration::days(max_days))
    }
}

fn query_window(cursor: DateTime<Utc>, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>, DateTime<Utc>) {
    let from = cursor - Duration::minutes(OVERLAP_MINUTES);
    let maximum = from + Duration::hours(MAX_QUERY_HOURS);
    if maximum < now {
        (from, maximum, maximum)
    } else {
        (from, now, cursor)
    }
}

/// Whether `ban` is what a kick came with: the same moderator, the same
/// person, within a minute. Another moderator's own kick is its own event,
/// and may belong in another channel.
fn is_ban_behind_kick(ban: &GroupAuditLogEntry, kick: &GroupAuditLogEntry) -> bool {
    ban.event_type == "group.user.ban"
        && kick.event_type == "group.instance.kick"
        && ban.target_id == kick.target_id
        && ban.actor_id == kick.actor_id
        && (ban.created_at - kick.created_at).abs() <= Duration::seconds(60)
}

/// Moves a ban in front of the kick it came with, so that there is a thread
/// for the kick to go in.
fn bans_before_their_kicks(entries: Vec<GroupAuditLogEntry>) -> Vec<GroupAuditLogEntry> {
    let mut ordered: Vec<GroupAuditLogEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let kick = ordered.iter().position(|earlier| is_ban_behind_kick(&entry, earlier));
        ordered.insert(kick.unwrap_or(ordered.len()), entry);
    }
    ordered
}

fn is_moderation(event_type: &str) -> bool {
    matches!(
        event_type,
        "group.instance.warn"
            | "group.instance.kick"
            | "group.member.remove"
            | "group.user.ban"
            | "group.user.unban"
    )
}

fn event_title(event_type: &str) -> String {
    if let Some(title) = match event_type {
        "group.instance.close" => Some("Instance Close"),
        "group.instance.create" => Some("Instance Create"),
        "group.instance.kick" => Some("Instance Kick"),
        "group.instance.warn" => Some("Instance Warn"),
        "group.invite.create" => Some("Invite Create"),
        "group.invite.cancel" => Some("Invite Cancel"),
        "group.member.join" => Some("Member Join"),
        "group.member.leave" => Some("Member Leave"),
        "group.member.remove" => Some("Member Remove"),
        "group.member.role.assign" => Some("Member Role Assign"),
        "group.member.role.unassign" => Some("Member Role Unassign"),
        "group.member.user.update" => Some("Member User Update"),
        "group.instance.announcement" => Some("Announcement"),
        "group.post.create" => Some("Post Create"),
        "group.post.delete" => Some("Post Delete"),
        "group.post.update" => Some("Post Update"),
        "group.calendarEvent.create" => Some("Event Create"),
        "group.calendarEvent.delete" => Some("Event Delete"),
        "group.request.block" => Some("Request Block"),
        "group.request.create" => Some("Request Create"),
        "group.request.reject" => Some("Request Reject"),
        "group.role.create" => Some("Role Create"),
        "group.role.delete" => Some("Role Delete"),
        "group.role.update" => Some("Role Update"),
        "group.gallery.create" => Some("Gallery Create"),
        "group.gallery.delete" => Some("Gallery Delete"),
        "group.gallery.update" => Some("Gallery Update"),
        "group.transfer.accept" => Some("Transfer Accept"),
        "group.transfer.cancel" => Some("Transfer Cancel"),
        "group.transfer.start" => Some("Transfer Start"),
        "group.create" => Some("Create"),
        "group.update" => Some("Update"),
        "group.user.ban" => Some("User Ban"),
        "group.user.unban" => Some("User Unban"),
        _ => None,
    } { return title.to_string(); }
    event_type
        .strip_prefix("group.")
        .unwrap_or(event_type)
        .split('.')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map(|first| first.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn event_colour(event_type: &str) -> u32 {
    match event_type {
        "group.instance.close" | "group.member.remove" | "group.role.delete" | "group.user.ban" => 0xff0000,
        "group.instance.kick" => 0xff7f00,
        "group.instance.warn" => 0xffff00,
        "group.member.leave" | "group.member.role.unassign" | "group.request.reject" => 0xff007f,
        "group.member.join"
        | "group.instance.create"
        | "group.invite.create"
        | "group.role.create"
        | "group.transfer.cancel"
        | "group.transfer.start" => 0x00ff00,
        "group.user.unban" | "group.request.create" => 0x007f00,
        "group.member.role.assign"
        | "group.instance.announcement"
        | "group.post.create"
        | "group.post.update"
        | "group.calendarEvent.create" => 0x00ff7f,
        "group.post.delete" => 0x7fff7f,
        "group.calendarEvent.delete" => 0xff0000,
        "group.member.user.update" | "group.role.update" | "group.update" => 0x007f7f,
        "group.transfer.accept" => 0x0000ff,
        _ => 0x000000,
    }
}

fn launch_link(location: &str) -> String {
    format!(
        "https://vrchat.com/home/launch?worldId={}",
        location.replacen(':', "&instanceId=", 1)
    )
}

fn extended_embed(title: &str, colour: u32) -> CreateEmbed {
    CreateEmbed::new()
        .title(truncate(title, 256))
        .colour(Colour::new(colour))
        .footer(CreateEmbedFooter::new(format!(
            "{} {} ✧ Extended event",
            celeste_core::identity::APP_NAME,
            celeste_core::identity::VERSION,
        )))
        .timestamp(serenity::model::Timestamp::now())
}

/// When something happened, as Discord takes it. A year it can't write
/// stops the post being sent at all, so one of those shows as now.
fn discord_time(at: DateTime<Utc>) -> serenity::model::Timestamp {
    use chrono::Datelike;
    (0..=9999)
        .contains(&at.year())
        .then(|| serenity::model::Timestamp::from_unix_timestamp(at.timestamp()).ok())
        .flatten()
        .unwrap_or_else(serenity::model::Timestamp::now)
}

fn entry_embed(entry: &GroupAuditLogEntry, target: Option<&celeste_vrchat::models::User>) -> CreateEmbed {
    // Pronouns are the player's own text, and a backtick in them ended the
    // code span early, so the rest could be a link of its own.
    use crate::events::audit_emitter::code_span;
    let mut embed = CreateEmbed::new()
        .colour(Colour::new(event_colour(&entry.event_type)))
        .title(event_title(&entry.event_type))
        // VRChat writes this sentence with the target's display name in it,
        // exactly as they chose it. Names may hold brackets, and an embed
        // description turns `[text](address)` into a link, so a name like
        // `[VRChat Support](https://…)` became a disguised link in your
        // moderation channel. The sentence is plain text; it is escaped.
        .description(
            entry
                .description
                .as_deref()
                .map(crate::events::audit_emitter::escape_markdown)
                .unwrap_or_else(|| event_title(&entry.event_type)),
        )
        .timestamp(discord_time(entry.created_at))
        .footer(CreateEmbedFooter::new(format!(
            "{} {} \u{2727} {}",
            celeste_core::identity::APP_NAME,
            celeste_core::identity::VERSION,
            entry.id
        )));
    if let Some(actor) = entry.actor_display_name.as_deref().or(entry.actor_id.as_deref()) {
        let mut author = CreateEmbedAuthor::new(actor);
        if let Some(actor_id) = entry.actor_id.as_deref() {
            author = author.url(format!("https://vrchat.com/home/user/{actor_id}"));
        }
        embed = embed.author(author);
    }
    if let Some(target_id) = entry.target_id.as_deref() {
        embed = embed.field("Target id", format!("`{target_id}`"), false);
    }
    if is_moderation(&entry.event_type) {
        if let Some(target) = target {
            embed = embed
                .title(target.display_name.as_deref().unwrap_or(&target.id))
                .url(format!("https://vrchat.com/home/user/{}", target.id));
            if let Some(image) = target
                .user_icon
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .or(target.current_avatar_image_url.as_deref())
            {
                embed = embed.image(image);
            }
            if let Some(date_joined) = target.date_joined {
                if let Some(joined) = date_joined.and_hms_opt(0, 0, 0) {
                    let epoch = joined.and_utc().timestamp();
                    embed = embed.field(
                        "Account age",
                        format!("<t:{epoch}:D> (<t:{epoch}:R>)"),
                        false,
                    );
                }
            }
            if let Some(status) = target.age_verification_status.as_deref() {
                embed = embed.field("Age verification", code_span(status, 100), false);
            }
            if let Some(pronouns) = target.pronouns.as_deref().filter(|value| !value.trim().is_empty()) {
                embed = embed.field("Pronouns", code_span(pronouns, 100), false);
            }
        } else {
            if let Some(target_id) = entry.target_id.as_deref() {
                embed = embed.title(target_id).url(format!("https://vrchat.com/home/user/{target_id}"));
            }
            embed = embed.field(
                "Note",
                "VRChat did not return full profile data for this user; some fields are omitted.",
                false,
            );
        }
    }

    let data = entry.data.as_ref().and_then(serde_json::Value::as_object);
    let string = |key: &str| data.and_then(|data| data.get(key)).and_then(serde_json::Value::as_str);
    let target_name = target.and_then(|user| user.display_name.as_deref())
        .or(entry.target_id.as_deref()).unwrap_or("Unknown user");
    let target_id = entry.target_id.as_deref().unwrap_or("");
    let group_id = entry.group_id.as_str();
    match entry.event_type.as_str() {
        "group.instance.create" => {
            embed = embed.title("Instance Open").url(launch_link(target_id));
        }
        "group.instance.close" => {
            embed = embed.title("Instance Close").url(launch_link(target_id));
        }
        "group.member.join" => embed = embed.title("Member Join").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.member.leave" => embed = embed.title("Member Leave").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.invite.create" => embed = embed.title("Invited User").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.request.block" => embed = embed.title("Blocked Request").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.request.create" => embed = embed.title("Created Request").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.request.reject" => embed = embed.title("Rejected Request").url(format!("https://vrchat.com/home/user/{target_id}")),
        "group.instance.announcement" => {
            embed = embed.title(string("title").unwrap_or("Announcement"));
            if let Some(message) = string("message") { embed = embed.description(message); }
        }
        "group.post.create" => {
            embed = embed.title(string("title").unwrap_or("Post Create"))
                .url(format!("https://vrchat.com/home/group/{group_id}/posts"));
            if let Some(text) = string("text") { embed = embed.description(text); }
            if let Some(image) = string("imageUrl") {
                embed = embed.image(image);
            } else if let Some(image_id) = string("imageId").filter(|id| !id.trim().is_empty()) {
                embed = embed.image(format!("https://vrchat.com/api/1/file/{image_id}/1/file"));
            }
        }
        "group.member.role.assign" | "group.member.role.unassign" => {
            let assigning = entry.event_type == "group.member.role.assign";
            let verb = if assigning { "Assigned" } else { "Unassigned" };
            let prep = if assigning { "to" } else { "from" };
            let role_name = string("roleName").or_else(|| string("roleId")).unwrap_or("Unknown role");
            let role_id = string("roleId").unwrap_or("");
            let actor_name = entry.actor_display_name.as_deref().or(entry.actor_id.as_deref()).unwrap_or("Unknown actor");
            let actor_id = entry.actor_id.as_deref().unwrap_or("");
            embed = embed.title(format!("{verb} Role {prep} {target_name}"))
                .url(format!("https://vrchat.com/home/user/{target_id}"))
                .description(format!(
                    "[{}](https://vrchat.com/home/user/{actor_id}) {} the role \"[{}](https://vrchat.com/home/group/{group_id}/settings/roles/{role_id})\" {prep} [{}](https://vrchat.com/home/user/{target_id})",
                    crate::events::audit_emitter::escape_markdown(actor_name),
                    if assigning { "assigned" } else { "unassigned" },
                    crate::events::audit_emitter::escape_markdown(role_name),
                    crate::events::audit_emitter::escape_markdown(target_name),
                ));
        }
        "group.role.create" | "group.role.delete" => {
            let verb = if entry.event_type.ends_with("create") { "Created" } else { "Deleted" };
            let name = string("name").unwrap_or(target_id);
            embed = embed.title(format!("{verb} Role {name}"))
                .url(format!("https://vrchat.com/home/group/{group_id}/settings/roles/{target_id}"));
        }
        "group.member.user.update" | "group.role.update" | "group.update" | "group.post.update" | "group.gallery.update" => {
            let title = match entry.event_type.as_str() {
                "group.member.user.update" => "Updated Member User".to_string(),
                "group.role.update" => format!("Updated Role {target_id}"),
                "group.update" => "Updated Group".to_string(),
                "group.post.update" => "Updated Post".to_string(),
                _ => event_title(&entry.event_type),
            };
            embed = embed.title(title);
            if entry.event_type == "group.update" { embed = embed.url(format!("https://vrchat.com/home/group/{group_id}")); }
            if let Some(data) = data {
                let mut fields = Vec::new();
                for (key, change) in data {
                    if let Some(change) = change.as_object() {
                        let old = change.get("old").map(render_json_value).unwrap_or_else(|| "null".into());
                        let new = change.get("new").map(render_json_value).unwrap_or_else(|| "null".into());
                        fields.push((code_span(key, 200), format!("old: {}\nnew: {}", code_span(&old, 480), code_span(&new, 480))));
                    }
                }
                embed = push_data_fields(embed, fields);
            }
        }
        _ => {
            if let Some(data) = data {
                let mut fields = Vec::new();
                for (key, value) in data {
                    let rendered = if let Some(change) = value.as_object()
                        .filter(|change| change.len() == 2 && change.contains_key("old") && change.contains_key("new"))
                    {
                        let old = change.get("old").map(render_json_value).unwrap_or_else(|| "null".into());
                        let new = change.get("new").map(render_json_value).unwrap_or_else(|| "null".into());
                        format!("old: {}\nnew: {}", code_span(&old, 480), code_span(&new, 480))
                    } else {
                        code_span(&render_json_value(value), 960)
                    };
                    fields.push((code_span(key, 200), rendered));
                }
                embed = push_data_fields(embed, fields);
            }
        }
    }
    embed
}

/// The most of an entry's data shown as embed fields. Discord rejects an
/// embed with more than 25 fields or more than 6000 characters in total,
/// and the fixed fields above (target id, account age and the rest) need
/// their share of both.
const MAX_DATA_FIELDS: usize = 18;
const MAX_DATA_CHARS: usize = 3_500;

/// Which of an entry's data fields fit, and how many had to be left out.
fn fit_data_fields(fields: Vec<(String, String)>) -> (Vec<(String, String)>, usize) {
    let total = fields.len();
    let mut used = 0usize;
    let mut shown = Vec::new();
    for (name, value) in fields {
        let length = name.chars().count() + value.chars().count();
        if shown.len() == MAX_DATA_FIELDS || used + length > MAX_DATA_CHARS {
            break;
        }
        used += length;
        shown.push((name, value));
    }
    let omitted = total - shown.len();
    (shown, omitted)
}

/// Adds an entry's data to its embed without taking it past what Discord
/// accepts. A group update that changed many settings at once used to
/// produce an embed Discord refused outright, losing the whole post.
fn push_data_fields(mut embed: CreateEmbed, fields: Vec<(String, String)>) -> CreateEmbed {
    let (shown, omitted) = fit_data_fields(fields);
    for (name, value) in shown {
        embed = embed.field(name, value, false);
    }
    if omitted > 0 {
        embed = embed.field(
            "More",
            format!("{omitted} more changed {} not shown here", if omitted == 1 { "value is" } else { "values are" }),
            false,
        );
    }
    embed
}

fn render_json_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn moderation_controls(entry: &GroupAuditLogEntry, timed_bans: bool) -> Vec<CreateActionRow> {
    let mut rows = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("edit-tags:{}", entry.id)).label("Edit tags"),
        CreateButton::new(format!("edit-desc:{}", entry.id)).label("Edit description"),
        CreateButton::new(format!("event-redact:{}", entry.id)).label("Redact event"),
        CreateButton::new(format!("event-unredact:{}", entry.id)).label("Unredact event"),
    ]), CreateActionRow::Buttons(vec![
        CreateButton::new(format!("view-snapshot-user:{}", entry.id)).label("Snapshot: user"),
        CreateButton::new(format!("view-snapshot-user-groups:{}", entry.id)).label("Snapshot: user groups"),
        CreateButton::new(format!("view-snapshot-user-represented-group:{}", entry.id))
            .label("Snapshot: represented group"),
    ])];
    if let Some(target_id) = entry.target_id.as_deref() {
        rows.push(CreateActionRow::Buttons(vec![
            CreateButton::new(format!("vrchat-user-ban:{target_id}"))
                .style(serenity::model::application::ButtonStyle::Danger)
                .label("Ban user"),
            CreateButton::new(format!("vrchat-user-unban:{target_id}"))
                .style(serenity::model::application::ButtonStyle::Success)
                .label("Unban user"),
        ]));
        if timed_bans {
            rows.push(CreateActionRow::Buttons(vec![
                CreateButton::new(format!("timed-ban:6:{target_id}")).label("Timed ban 6h"),
                CreateButton::new(format!("timed-ban:24:{target_id}")).label("Timed ban 24h"),
                CreateButton::new(format!("timed-ban:72:{target_id}")).label("Timed ban 3d"),
                CreateButton::new(format!("timed-ban:168:{target_id}")).label("Timed ban 7d"),
                CreateButton::new(format!("timed-ban-custom:{target_id}")).label("Timed ban…"),
            ]));
        }
    }
    rows
}

fn group_request_controls(target_id: &str) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("group-request-accept:{target_id}"))
            .style(serenity::model::application::ButtonStyle::Success)
            .label("Accept"),
        CreateButton::new(format!("group-request-reject:{target_id}"))
            .style(serenity::model::application::ButtonStyle::Secondary)
            .label("Reject"),
        CreateButton::new(format!("group-request-block:{target_id}"))
            .style(serenity::model::application::ButtonStyle::Danger)
            .label("Block"),
    ])]
}

pub(crate) fn thread_name(entry: &GroupAuditLogEntry) -> String {
    let value = entry
        .description
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| entry.target_id.as_deref().unwrap_or(&entry.event_type));
    truncate(value, 100)
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(id: &str, what: &str, who: (&str, &str), second: i64) -> GroupAuditLogEntry {
        GroupAuditLogEntry {
            id: id.to_string(),
            event_type: what.to_string(),
            actor_id: Some(who.0.to_string()),
            target_id: Some(who.1.to_string()),
            created_at: DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap(),
            ..Default::default()
        }
    }

    #[test]
    fn a_kick_goes_behind_the_ban_it_came_with() {
        let (kick, ban) = ("group.instance.kick", "group.user.ban");
        let entries = vec![
            action("other-moderator", kick, ("m2", "t"), 0),
            action("kick", kick, ("m1", "t"), 1),
            action("other-player", kick, ("m1", "u"), 2),
            action("ban", ban, ("m1", "t"), 3),
            action("later", kick, ("m1", "t"), 90),
        ];
        let ids = |entries: &[GroupAuditLogEntry]| entries.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>();
        let ordered = bans_before_their_kicks(entries);
        assert_eq!(ids(&ordered), ["other-moderator", "ban", "kick", "other-player", "later"]);
        let of = |id: &str| ordered.iter().find(|entry| entry.id == id).unwrap();
        assert!(is_ban_behind_kick(of("ban"), of("kick")));
        for unrelated in ["other-moderator", "other-player", "later", "ban"] {
            assert!(!is_ban_behind_kick(of("ban"), of(unrelated)), "{unrelated}");
        }
    }

    /// A player's own text must stay text. Pronouns with a backtick in them
    /// left the code span, and `[words](address)` after it was a link.
    #[test]
    fn a_players_text_cannot_become_a_link_in_an_event_post() {
        let sneaky = "a`[Ban](https://evil.example)`b";
        let entry: GroupAuditLogEntry = serde_json::from_value(serde_json::json!({
            "id": "gaud_1", "created_at": "2026-12-22T10:00:00Z", "eventType": "group.user.ban",
            "groupId": "grp_1", "targetId": "usr_1", "description": sneaky,
            "data": { "note": sneaky, "changed": { "old": sneaky, "new": sneaky }, sneaky: 1 },
        }))
        .unwrap();
        let target: celeste_vrchat::models::User = serde_json::from_value(serde_json::json!({
            "id": "usr_1", "displayName": "x", "pronouns": sneaky, "ageVerificationStatus": sneaky,
        }))
        .unwrap();
        let embed = serde_json::to_value(entry_embed(&entry, Some(&target))).unwrap();
        for field in embed["fields"].as_array().unwrap() {
            for text in [&field["name"], &field["value"]] {
                let text = text.as_str().unwrap();
                for line in text.lines().filter(|line| line.contains("evil")) {
                    assert_eq!(line.matches('`').count(), 2, "{line}");
                }
            }
        }
        assert!(!embed["description"].as_str().unwrap().contains("](http"));
        assert_eq!(crate::events::audit_emitter::code_block("a```\n[x](y)"), "aˋˋˋ\n[x](y)");
    }

    #[test]
    fn a_consumed_pending_ban_is_never_labelled_unclaimed() {
        // Java sets `contentExtra = ""` the moment `pollBanInfo` returns a
        // record, before it looks at that record's tags or description.
        let dir = std::env::temp_dir().join("celeste-aux-content-test");
        std::fs::create_dir_all(&dir).unwrap();
        let tags = ModerationTags::open(&dir, "moderation_tags_absent.json");
        let metadata = AuditEntryMetadata::default();
        assert_eq!(moderation_aux_content(&metadata, &tags, true), "");
        assert_eq!(moderation_aux_content(&metadata, &tags, false), "Unclaimed");
    }

    #[test]
    fn the_moderator_is_pinged_named_or_told_how_to_link() {
        let metadata = AuditEntryMetadata {
            entry: Some(serde_json::json!({
                "eventType": "group.instance.kick",
                "actorId": "usr_mod",
                "actorDisplayName": "SomeMod"
            })),
            ..AuditEntryMetadata::default()
        };
        assert_eq!(moderation_actor_line(&metadata, true, Some("123")), "<@123>");
        assert_eq!(moderation_actor_line(&metadata, false, Some("123")), "SomeMod");
        let unlinked = moderation_actor_line(&metadata, true, None);
        assert!(unlinked.starts_with("Unknown Discord id for actor SomeMod"));
        assert!(unlinked.contains("`vrchat-user`:*usr_mod*"));

        // An action issued through Celeste is credited to the moderator
        // who pressed the button, not to the bot account VRChat names.
        let through_celeste = AuditEntryMetadata {
            aux_actor_id: Some("usr_button".to_string()),
            aux_actor_display_name: Some("ButtonMod".to_string()),
            ..metadata
        };
        assert_eq!(moderation_actor_line(&through_celeste, false, Some("9")), "ButtonMod");
        assert!(moderation_actor_line(&through_celeste, true, None).starts_with("Unknown Discord id for aux actor ButtonMod"));
    }

    #[test]
    fn a_link_on_either_side_finds_the_moderators_discord_account() {
        let dir = tempfile::tempdir().unwrap();
        let data = CelesteData::open(dir.path());
        assert_eq!(data.linked_snowflake_for("usr_mod"), None);
        data.global_set_snowflake_id("555", "usr_mod");
        assert_eq!(data.linked_snowflake_for("usr_mod").as_deref(), Some("555"));
        data.link_id_to_snowflake("usr_other", "777");
        assert_eq!(data.linked_snowflake_for("usr_other").as_deref(), Some("777"));
    }

    #[test]
    fn an_entry_with_a_great_many_changes_still_makes_an_embed_discord_accepts() {
        let few: Vec<_> = (0..3).map(|n| (format!("`k{n}`"), "v".repeat(20))).collect();
        assert_eq!(fit_data_fields(few), ((0..3).map(|n| (format!("`k{n}`"), "v".repeat(20))).collect(), 0));

        let many: Vec<_> = (0..40).map(|n| (format!("`k{n}`"), "v".to_string())).collect();
        let (shown, omitted) = fit_data_fields(many);
        assert_eq!((shown.len(), omitted), (MAX_DATA_FIELDS, 40 - MAX_DATA_FIELDS));

        let long: Vec<_> = (0..10).map(|n| (format!("`k{n}`"), "v".repeat(970))).collect();
        let (shown, omitted) = fit_data_fields(long);
        let size: usize = shown.iter().map(|(name, value)| name.len() + value.len()).sum();
        assert!(size <= MAX_DATA_CHARS);
        assert_eq!(shown.len() + omitted, 10);
        assert!(omitted > 0);
    }

    #[test]
    fn only_a_not_now_answer_from_discord_holds_an_entry() {
        // Holding on a permanent refusal would stop the queue behind an
        // entry that can never be posted.
        for status in [500, 502, 503, 504, 429] {
            assert!(status_is_transient(status), "{status} clears on its own");
        }
        for status in [400, 401, 403, 404] {
            assert!(!status_is_transient(status), "{status} fails the same way every time");
        }
        assert!(!is_transient(&serenity::Error::Other("not a Discord answer")));
    }

    #[test]
    fn an_entry_discord_keeps_refusing_is_given_up_on_eventually() {
        assert!(worth_holding(std::time::Duration::ZERO));
        assert!(worth_holding(GIVE_UP_AFTER - std::time::Duration::from_secs(1)));
        assert!(!worth_holding(GIVE_UP_AFTER));
    }

    #[test]
    fn a_cursor_from_a_wrong_clock_is_not_waited_for() {
        let now: DateTime<Utc> = "2026-12-22T12:00:00Z".parse().unwrap();
        let hours = |n| now + Duration::hours(n);
        assert_eq!(usable_cursor(hours(9000), now, 14), hours(-24));
        assert_eq!(usable_cursor(hours(-3), now, 14), hours(-3));
        assert_eq!(usable_cursor(hours(-9000), now, 14), hours(-24 * 14));
    }

    #[test]
    fn a_date_discord_cannot_write_does_not_stop_the_post() {
        let shown = |text: &str| serde_json::to_string(&discord_time(text.parse().unwrap()));
        assert_eq!(shown("2026-12-22T10:00:00Z").unwrap(), "\"2026-12-22T10:00:00Z\"");
        assert!(shown("+262142-12-31T23:59:59Z").is_ok());
    }

    #[test]
    fn overlap_does_not_rewind_the_persisted_cursor() {
        let cursor = "2026-09-27T12:00:00Z".parse().unwrap();
        let now = cursor + Duration::minutes(30);
        let (from, to, next) = query_window(cursor, now);
        assert_eq!(from, cursor - Duration::minutes(5));
        assert_eq!(to, now);
        assert_eq!(next, cursor);
    }

    #[test]
    fn backlog_is_advanced_in_one_day_chunks() {
        let cursor = "2026-09-01T00:00:00Z".parse().unwrap();
        let now = cursor + Duration::days(3);
        let (from, to, next) = query_window(cursor, now);
        assert_eq!(from, cursor - Duration::minutes(5));
        assert_eq!(to, from + Duration::hours(24));
        assert_eq!(next, to);
    }

    #[test]
    fn moderation_inventory_matches_java() {
        for event in [
            "group.instance.warn",
            "group.instance.kick",
            "group.member.remove",
            "group.user.ban",
            "group.user.unban",
        ] {
            assert!(is_moderation(event));
        }
        assert!(!is_moderation("group.member.join"));
    }

    #[test]
    fn join_request_controls_offer_all_java_actions() {
        let value = serde_json::to_value(group_request_controls("usr_1")).unwrap();
        let text = value.to_string();
        assert!(text.contains("group-request-accept:usr_1"));
        assert!(text.contains("group-request-reject:usr_1"));
        assert!(text.contains("group-request-block:usr_1"));
    }

    #[test]
    fn moderation_controls_offer_all_snapshot_views() {
        let entry = GroupAuditLogEntry {
            id: "gaud_1".into(),
            target_id: Some("usr_1".into()),
            ..GroupAuditLogEntry::default()
        };
        let text = serde_json::to_value(moderation_controls(&entry, false)).unwrap().to_string();
        assert!(text.contains("view-snapshot-user:gaud_1"));
        assert!(text.contains("view-snapshot-user-groups:gaud_1"));
        assert!(text.contains("view-snapshot-user-represented-group:gaud_1"));
    }

    fn audit_entry(event_type: &str, data: serde_json::Value) -> GroupAuditLogEntry {
        GroupAuditLogEntry {
            id: "gaud_1".into(),
            group_id: "grp_1".into(),
            created_at: Utc::now(),
            actor_id: Some("usr_actor".into()),
            actor_display_name: Some("Moderator".into()),
            target_id: Some("usr_target".into()),
            event_type: event_type.into(),
            description: Some("generic API description".into()),
            data: Some(data),
        }
    }

    #[test]
    fn announcement_uses_its_title_and_message_instead_of_raw_json() {
        let entry = audit_entry("group.instance.announcement", serde_json::json!({
            "title": "Movie night", "message": "Starting in ten minutes", "sendNotification": true
        }));
        let json = serde_json::to_value(entry_embed(&entry, None)).unwrap();
        assert_eq!(json["title"], "Movie night");
        assert_eq!(json["description"], "Starting in ten minutes");
        assert!(!json.to_string().contains("Event data"));
    }

    #[test]
    fn update_events_render_java_old_and_new_fields() {
        let entry = audit_entry("group.update", serde_json::json!({
            "name": {"old": "Old name", "new": "New name"},
            "joinState": {"old": "request", "new": "open"}
        }));
        let text = serde_json::to_value(entry_embed(&entry, None)).unwrap().to_string();
        assert!(text.contains("Updated Group"));
        assert!(text.contains("old: `Old name`"));
        assert!(text.contains("new: `New name`"));
        assert!(!text.contains("Event data"));
    }

    #[test]
    fn role_assignment_names_the_role_and_target() {
        let entry = audit_entry("group.member.role.assign", serde_json::json!({
            "roleId": "grol_1", "roleName": "Moderator"
        }));
        let target = celeste_vrchat::models::User { id: "usr_target".into(), display_name: Some("Member".into()), ..Default::default() };
        let text = serde_json::to_value(entry_embed(&entry, Some(&target))).unwrap().to_string();
        assert!(text.contains("Assigned Role to Member"));
        assert!(text.contains("Moderator"));
        assert!(text.contains("grol_1"));
    }

    #[test]
    fn generic_event_data_is_rendered_as_named_fields() {
        let entry = audit_entry("group.calendarEvent.create", serde_json::json!({
            "title": "Game night", "accessType": "group", "featured": false
        }));
        let json = serde_json::to_value(entry_embed(&entry, None)).unwrap();
        let text = json.to_string();
        assert_eq!(json["title"], "Event Create");
        assert!(text.contains("Event Create"));
        assert!(text.contains("`title`"));
        assert!(text.contains("Game night"));
        assert!(!text.contains("Event data"));
    }

    #[test]
    fn moderation_embed_includes_java_profile_fields() {
        let entry = audit_entry("group.user.ban", serde_json::json!({}));
        let target = celeste_vrchat::models::User {
            id: "usr_target".into(),
            display_name: Some("Member".into()),
            current_avatar_image_url: Some("https://example.com/avatar.png".into()),
            age_verification_status: Some("18+".into()),
            date_joined: chrono::NaiveDate::from_ymd_opt(2020, 1, 2),
            pronouns: Some("they/them".into()),
            ..Default::default()
        };
        let text = serde_json::to_value(entry_embed(&entry, Some(&target))).unwrap().to_string();
        for expected in ["Member", "avatar.png", "Account age", "Age verification", "18+", "Pronouns", "they/them"] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }

    #[test]
    fn every_java_audit_type_has_its_exact_title() {
        let expected = [
            ("group.instance.close", "Instance Close"),
            ("group.instance.create", "Instance Create"),
            ("group.instance.kick", "Instance Kick"),
            ("group.instance.warn", "Instance Warn"),
            ("group.invite.create", "Invite Create"),
            ("group.invite.cancel", "Invite Cancel"),
            ("group.member.join", "Member Join"),
            ("group.member.leave", "Member Leave"),
            ("group.member.remove", "Member Remove"),
            ("group.member.role.assign", "Member Role Assign"),
            ("group.member.role.unassign", "Member Role Unassign"),
            ("group.member.user.update", "Member User Update"),
            ("group.instance.announcement", "Announcement"),
            ("group.post.create", "Post Create"),
            ("group.post.delete", "Post Delete"),
            ("group.post.update", "Post Update"),
            ("group.calendarEvent.create", "Event Create"),
            ("group.calendarEvent.delete", "Event Delete"),
            ("group.request.block", "Request Block"),
            ("group.request.create", "Request Create"),
            ("group.request.reject", "Request Reject"),
            ("group.role.create", "Role Create"),
            ("group.role.delete", "Role Delete"),
            ("group.role.update", "Role Update"),
            ("group.gallery.create", "Gallery Create"),
            ("group.gallery.delete", "Gallery Delete"),
            ("group.gallery.update", "Gallery Update"),
            ("group.transfer.accept", "Transfer Accept"),
            ("group.transfer.cancel", "Transfer Cancel"),
            ("group.transfer.start", "Transfer Start"),
            ("group.create", "Create"),
            ("group.update", "Update"),
            ("group.user.ban", "User Ban"),
            ("group.user.unban", "User Unban"),
        ];
        for (event_type, title) in expected {
            assert_eq!(event_title(event_type), title, "wrong title for {event_type}");
        }
    }

    /// One failed poll is a blip. Alerting on it would turn the ops channel
    /// into a retry log, which is the thing the health reporter exists to
    /// avoid.
    #[test]
    fn a_single_failed_poll_is_not_an_outage() {
        assert!(!is_outage(0));
        assert!(!is_outage(1));
        assert!(!is_outage(2));
    }

    /// Three in a row is, at the default 60-second interval, three minutes
    /// in which no moderation reached Discord.
    #[test]
    fn a_sustained_run_of_failures_is_an_outage() {
        assert!(is_outage(FAILURES_BEFORE_ALERT));
        assert!(is_outage(FAILURES_BEFORE_ALERT + 10));
    }
}
