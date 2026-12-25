//! Port of `ScarletDiscordJDA`'s `condEmitEx` routing and the
//! `emitExtended*` embeds, as an implementation of
//! [`celeste_events::AuditEmitter`].
//!
//! This is what turns the ported event listener's group-instance events into
//! actual Discord posts. Routing, gating and embed shape all follow Java:
//!
//! - The channel comes from `discord_bot.json`'s `auditExType2channelSf`
//!   (or `auditExType2secretChannelSf`), the same maps
//!   `/set-audit-ex-channel` and `/set-audit-secret-ex-channel` write. No
//!   channel configured for an event type means nothing is posted, and
//!   `is_emitting` reports false so the listener skips the work entirely.
//! - When the instance has a live instance-monitor embed in that same
//!   channel, the post goes into its thread instead — Java's
//!   `liveInstancesMetadata_getLocationInstanceEmbedMessage` lookup, ported
//!   here against the same data.
//! - Embeds carry Java's exact titles, descriptions, field names, colours
//!   (from `GroupAuditTypeEx`) and footer, and the same Ban/Unban buttons,
//!   which are handled in `crate::interactions`.
//!
//! **Not ported, tracked rather than faked:** the "Report <content>" links
//! on the spawn embeds (Java builds VRChat-Zendesk help-desk URLs through
//! `VRChatHelpDeskURLs`, a large per-category form-field builder that isn't
//! ported), and the training-mode channel split (Celeste has no training
//! mode).

use std::collections::HashMap;
use std::sync::Arc;

use chrono::NaiveDateTime;
use celeste_core::data::CelesteData;
use celeste_core::staff_list::StaffList;
use celeste_core::watched_entities::WatchedEntities;
use serenity::builder::{CreateActionRow, CreateAttachment, CreateButton, CreateEmbed, CreateEmbedFooter, CreateMessage, EditMessage};
use serenity::model::id::{ChannelId, MessageId};
use serenity::model::Colour;

use crate::data::{DiscordConfigStore, SharedHttp};

/// `GroupAuditTypeEx`'s id/colour pairs, verbatim from the Java enum.
pub mod audit_type {
    pub const STAFF_JOIN: (&str, u32) = ("groupex.instance.staff.join", 0x00FF00);
    pub const STAFF_LEAVE: (&str, u32) = ("groupex.instance.staff.leave", 0xFFFF00);
    pub const USER_JOIN: (&str, u32) = ("groupex.instance.user.join", 0x007F00);
    pub const USER_LEAVE: (&str, u32) = ("groupex.instance.user.leave", 0x7F7F00);
    /// Celeste's own: a low-rank account in and out within seconds.
    pub const USER_BRIEF_VISIT: (&str, u32) = ("groupex.instance.user.brief", 0xFF7F00);
    pub const USER_AVATAR: (&str, u32) = ("groupex.instance.user.avatar", 0xFF00FF);
    pub const USER_VIDEO: (&str, u32) = ("groupex.instance.user.video", 0x7F00FF);
    pub const VTK_START: (&str, u32) = ("groupex.instance.vtk", 0xFF7F00);
    pub const SPAWN_PEDESTAL: (&str, u32) = ("groupex.instance.user.pedestal", 0x7F007F);
    pub const SPAWN_STICKER: (&str, u32) = ("groupex.instance.user.sticker", 0x7F007F);
    pub const SPAWN_PRINT: (&str, u32) = ("groupex.instance.user.print", 0x7F007F);
    pub const SPAWN_EMOJI: (&str, u32) = ("groupex.instance.user.emoji", 0x7F007F);
    pub const SPAWN_PROP: (&str, u32) = ("groupex.instance.user.prop", 0x7F007F);
    pub const INSTANCE_INACTIVE: (&str, u32) = ("groupex.instance.inactive", 0x7F7FFF);
    pub const INSTANCE_ENFORCE: (&str, u32) = ("groupex.instance.enforce", 0xFF0000);
    /// Celeste's own: many throwaway accounts joining together.
    pub const RAID: (&str, u32) = ("groupex.instance.raid", 0xFF0000);
    /// Something Celeste was meant to do by itself and couldn't.
    pub const ACTION_FAIL: (&str, u32) = ("groupex.action.fail", 0xFF0000);
}

/// Java's `ScarletDiscord.FOOTER_PREFIX`.
fn footer_prefix() -> String {
    format!("{} {} \u{2727} ", celeste_core::identity::APP_NAME, celeste_core::identity::VERSION)
}

#[derive(Clone)]
pub struct DiscordAuditEmitter {
    http: SharedHttp,
    config: Arc<DiscordConfigStore>,
    data: Arc<CelesteData>,
    staff_list: Arc<StaffList>,
    watched_users: Arc<WatchedEntities>,
    playerlists: Arc<tokio::sync::Mutex<HashMap<String, PlayerListState>>>,
    outbox: Arc<Outbox>,
}

/// One post on its way to Discord.
struct Outgoing {
    event: String,
    channel_id: ChannelId,
    message: CreateMessage,
    log: bool,
}

/// Posts waiting for Discord, sent in order by one background task.
///
/// The log listener handles one line at a time and used to wait for each
/// post to be accepted. Discord accepts about five messages per five seconds
/// in a channel and serenity waits out the rest, so walking into a full
/// instance left the join checks for the last players -- watched-user
/// call-outs, auto-ban -- queued behind a minute of join posts for the first.
#[derive(Default)]
struct Outbox {
    sender: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<Outgoing>>,
    waiting: std::sync::atomic::AtomicUsize,
    overflowing: std::sync::atomic::AtomicBool,
}

/// Posts allowed to wait at once. Past this Discord is so far behind that a
/// post would arrive too late to mean anything, and the queue must not grow
/// without limit while it is unreachable.
const OUTBOX_LIMIT: usize = 500;

async fn deliver(
    mut posts: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    http: SharedHttp,
    outbox: Arc<Outbox>,
) {
    use std::sync::atomic::Ordering;
    while let Some(post) = posts.recv().await {
        outbox.waiting.fetch_sub(1, Ordering::Relaxed);
        let readable = DiscordAuditEmitter::readable_event(&post.event);
        let Some(http) = http.read().await.clone() else {
            tracing::debug!(
                "Nothing sent to Discord for \"{readable}\" — the connection to Discord dropped before its turn came"
            );
            continue;
        };
        match post.channel_id.send_message(&http, post.message).await {
            Ok(sent) => {
                if post.log {
                    tracing::info!("{} ({}/{})", post.event.replace('.', " "), post.channel_id, sent.id);
                }
            }
            Err(err) => tracing::warn!(
                "Could not post \"{readable}\" to Discord channel {}: {err}",
                post.channel_id
            ),
        }
    }
}

#[derive(Clone)]
struct PlayerListEntry {
    user_id: String,
    display_name: String,
    joined_at: chrono::DateTime<chrono::Utc>,
    avatar_name: Option<String>,
    left: bool,
}

#[derive(Clone, Default)]
struct PlayerListState {
    players: Vec<PlayerListEntry>,
    revision: u64,
}

/// How many players who have left a live player list keeps. They are shown
/// struck through below the people still there; an instance open for days
/// used to keep every visitor it ever had, in memory and in the list.
const PLAYERLIST_LEFT_KEPT: usize = 200;

impl PlayerListState {
    /// Drops the players who left longest ago once there are too many.
    fn forget_oldest_departures(&mut self) {
        let left = self.players.iter().filter(|player| player.left).count();
        if left <= PLAYERLIST_LEFT_KEPT {
            return;
        }
        let mut excess = left - PLAYERLIST_LEFT_KEPT;
        let mut by_join: Vec<(usize, chrono::DateTime<chrono::Utc>)> = self
            .players
            .iter()
            .enumerate()
            .filter(|(_, player)| player.left)
            .map(|(index, player)| (index, player.joined_at))
            .collect();
        by_join.sort_by_key(|(_, joined)| *joined);
        let mut drop = std::collections::HashSet::new();
        for (index, _) in by_join {
            if excess == 0 {
                break;
            }
            drop.insert(index);
            excess -= 1;
        }
        let mut index = 0;
        self.players.retain(|_| {
            let keep = !drop.contains(&index);
            index += 1;
            keep
        });
    }
}

impl DiscordAuditEmitter {
    pub fn new(
        http: SharedHttp,
        config: Arc<DiscordConfigStore>,
        data: Arc<CelesteData>,
        staff_list: Arc<StaffList>,
        watched_users: Arc<WatchedEntities>,
    ) -> Self {
        DiscordAuditEmitter {
            http,
            config,
            data,
            staff_list,
            watched_users,
            playerlists: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            outbox: Arc::new(Outbox::default()),
        }
    }

    /// Port of `isEmitting(GroupAuditTypeEx)`: connected, and a channel is
    /// configured for this event type.
    fn configured_channel(&self, audit_ex_id: &str, secret: bool) -> Option<ChannelId> {
        let map = if secret { "auditExType2secretChannelSf" } else { "auditExType2channelSf" };
        let raw = self.config.map_value(map, audit_ex_id)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        crate::data::snowflake(trimmed).map(ChannelId::new)
    }

    /// Port of `condEmitEx`: resolve the destination (including the live
    /// instance embed's thread, when the instance has one in the same
    /// channel) and send.
    async fn cond_emit_ex(
        &self,
        audit_ex: (&str, u32),
        log: bool,
        secret: bool,
        location: Option<&str>,
        message: CreateMessage,
    ) {
        let Some(channel_id) = self.destination(audit_ex, secret, location).await else { return };

        // Hand the post over rather than waiting for Discord to accept it;
        // see `Outbox`.
        use std::sync::atomic::Ordering;
        if self.outbox.waiting.load(Ordering::Relaxed) >= OUTBOX_LIMIT {
            if !self.outbox.overflowing.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "Discord is {OUTBOX_LIMIT} posts behind, so instance events are being left out until it catches up"
                );
            }
            return;
        }
        self.outbox.overflowing.store(false, Ordering::Relaxed);
        let sender = self.outbox.sender.get_or_init(|| {
            let (sender, posts) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(deliver(posts, self.http.clone(), self.outbox.clone()));
            sender
        });
        self.outbox.waiting.fetch_add(1, Ordering::Relaxed);
        let post = Outgoing { event: audit_ex.0.to_string(), channel_id, message, log };
        if sender.send(post).is_err() {
            self.outbox.waiting.fetch_sub(1, Ordering::Relaxed);
            tracing::warn!(
                "Could not queue \"{}\" for Discord: the task that sends posts has stopped",
                Self::readable_event(audit_ex.0)
            );
        }
    }

    /// Straight to Discord, not behind the join posts in the outbox: for
    /// what somebody has to act on while it is happening. Returns whether it
    /// was posted.
    async fn send_now(&self, audit_ex: (&str, u32), location: &str, message: CreateMessage) -> bool {
        let event = Self::readable_event(audit_ex.0);
        for attempt in 1..=3 {
            let Some(channel) = self.destination(audit_ex, false, Some(location)).await else { return false };
            let Some(http) = self.http.read().await.clone() else { return false };
            let limit = std::time::Duration::from_secs(20);
            match tokio::time::timeout(limit, channel.send_message(&http, message.clone())).await {
                Ok(Ok(_)) => return true,
                Ok(Err(error)) => tracing::warn!(%error, attempt, "Could not post \"{event}\" to Discord"),
                Err(_) => tracing::warn!(attempt, "Discord took too long to accept \"{event}\""),
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        false
    }

    /// Where a post about `location` goes, or `None` when there is nowhere.
    async fn destination(&self, audit_ex: (&str, u32), secret: bool, location: Option<&str>) -> Option<ChannelId> {
        if self.http.read().await.is_none() {
            // Not connected to Discord; Java's `jda == null` guard.
            //
            // An event that goes nowhere is the hardest kind of problem to
            // report, because nothing appears anywhere. Each dead end says
            // which one it was.
            tracing::debug!(
                "Nothing sent to Discord for \"{}\" — Celeste is not connected to Discord right now",
                Self::readable_event(audit_ex.0)
            );
            return None;
        }
        let Some(mut channel_id) = self.configured_channel(audit_ex.0, secret) else {
            tracing::debug!(
                "Nothing sent to Discord for \"{}\" — no channel is set for it",
                Self::readable_event(audit_ex.0)
            );
            return None;
        };

        if let Some(location) = location {
            if let Some(embed_message) = self.data.live_instances_get_location_instance_embed_message(location, false) {
                let same_channel = embed_message
                    .channel_snowflake
                    .as_deref()
                    .and_then(crate::data::snowflake)
                    .is_some_and(|configured| configured == channel_id.get());
                if same_channel {
                    if let Some(thread) = embed_message.thread_snowflake.as_deref().and_then(crate::data::snowflake)
                    {
                        channel_id = ChannelId::new(thread);
                    }
                }
            }
        }

        Some(channel_id)
    }

    /// An event type as a person would say it: `groupex.instance.user.video`
    /// is the name Celeste routes on, not a thing to put in a sentence.
    fn readable_event(event_type: &str) -> String {
        event_type
            .strip_prefix("groupex.")
            .or_else(|| event_type.strip_prefix("group."))
            .unwrap_or(event_type)
            .replace('.', " ")
    }

    fn base_embed(&self, audit_ex: (&str, u32)) -> CreateEmbed {
        CreateEmbed::new()
            .colour(Colour::new(audit_ex.1))
            .footer(CreateEmbedFooter::new(format!("{}Extended event", footer_prefix())))
            .timestamp(serenity::model::Timestamp::now())
    }

    /// The Ban/Unban row Java attaches to every user-targeted instance
    /// embed. Handled in `crate::interactions`.
    fn moderation_buttons(user_id: &str) -> CreateActionRow {
        CreateActionRow::Buttons(vec![
            CreateButton::new(format!("vrchat-user-ban:{user_id}"))
                .style(serenity::model::application::ButtonStyle::Danger)
                .label("Ban user"),
            CreateButton::new(format!("vrchat-user-unban:{user_id}"))
                .style(serenity::model::application::ButtonStyle::Success)
                .label("Unban user"),
        ])
    }

    async fn player_joined(
        &self,
        timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
    ) {
        if self.configured_channel("groupex.instance.playerlist", false).is_none() { return; }
        let mut states = self.playerlists.lock().await;
        let state = states.entry(location.to_string()).or_default();
        let timestamp = celeste_core::misc_utils::log_time_to_utc(timestamp);
        if let Some(player) = state.players.iter_mut().find(|player| player.user_id == user_id) {
            player.display_name = display_name.to_string();
            player.joined_at = timestamp;
            player.left = false;
        } else {
            state.players.push(PlayerListEntry {
                user_id: user_id.to_string(),
                display_name: display_name.to_string(),
                joined_at: timestamp,
                avatar_name: None,
                left: false,
            });
        }
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        drop(states);
        self.schedule_playerlist_edit(location.to_string(), revision);
    }

    async fn player_left(&self, location: &str, user_id: &str) {
        if self.configured_channel("groupex.instance.playerlist", false).is_none() { return; }
        let mut states = self.playerlists.lock().await;
        let Some(state) = states.get_mut(location) else { return };
        if let Some(player) = state.players.iter_mut().find(|player| player.user_id == user_id) {
            player.left = true;
        }
        state.forget_oldest_departures();
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        drop(states);
        self.schedule_playerlist_edit(location.to_string(), revision);
    }

    async fn player_avatar(&self, location: &str, user_id: &str, avatar_name: &str) {
        if self.configured_channel("groupex.instance.playerlist", false).is_none() { return; }
        let mut states = self.playerlists.lock().await;
        let Some(state) = states.get_mut(location) else { return };
        if let Some(player) = state.players.iter_mut().find(|player| player.user_id == user_id) {
            player.avatar_name = Some(avatar_name.to_string());
        }
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        drop(states);
        self.schedule_playerlist_edit(location.to_string(), revision);
    }

    fn schedule_playerlist_edit(&self, location: String, revision: u64) {
        let emitter = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let players = {
                let states = emitter.playerlists.lock().await;
                let Some(state) = states.get(&location) else { return };
                if state.revision != revision { return; }
                state.players.clone()
            };
            emitter.flush_playerlist(&location, &players).await;
        });
    }

    async fn flush_playerlist(&self, location: &str, players: &[PlayerListEntry]) {
        let Some(instance) = self.data.live_instances_get_location_instance_embed_message(location, false) else { return };
        let (Some(thread_id), Some(message_id)) = (
            instance.thread_snowflake.as_deref().and_then(crate::data::snowflake),
            instance.playerlist_message_snowflake.as_deref().and_then(crate::data::snowflake),
        ) else { return };
        let Some(http) = self.http.read().await.clone() else { return };
        let embed = self.playerlist_embed(players);
        if let Err(error) = ChannelId::new(thread_id)
            .edit_message(&http, MessageId::new(message_id), EditMessage::new().embed(embed))
            .await
        {
            tracing::warn!(%error, location, "Could not update live player list");
        }
    }

    fn playerlist_embed(&self, players: &[PlayerListEntry]) -> CreateEmbed {
        let lines = |left: bool| -> Vec<PlayerLine> {
            players
                .iter()
                .filter(|player| player.left == left)
                .map(|player| PlayerLine {
                    full: self.player_line(player, false),
                    compact: self.player_line(player, true),
                })
                .collect()
        };
        let description = layout_playerlist(&lines(false), &lines(true));
        CreateEmbed::new()
            .title("Live Player List")
            .description(description)
            .colour(Colour::new(0x007f7f))
            .timestamp(serenity::model::Timestamp::now())
    }

    /// One player's line. The compact form keeps who they are and when they
    /// joined, and drops the profile link, avatar and watch note -- the
    /// link alone is about seventy characters of every full line.
    fn player_line(&self, player: &PlayerListEntry, compact: bool) -> String {
        let mut text = String::new();
        if player.left { text.push_str("~~"); }
        if self.staff_list.is_id(&player.user_id) { text.push_str("⭐ "); }
        let watched = self.watched_users.get_watched_entity(&player.user_id);
        if watched.is_some() { text.push_str("⚠️ "); }
        let name = escape_markdown(&player.display_name);
        let joined = player.joined_at.timestamp();
        if compact {
            text.push_str(&format!("{name} · <t:{joined}:R>"));
        } else {
            text.push_str(&format!("[{name}]({}) · <t:{joined}:R>", user_link(&player.user_id)));
            if let Some(avatar) = player.avatar_name.as_deref().filter(|name| !name.is_empty()) {
                text.push_str(&format!(" · *{}*", escape_markdown(avatar)));
            }
            if let Some(message) = watched.and_then(|watched| watched.message).filter(|message| !message.is_empty()) {
                text.push_str(&format!(" — {}", escape_markdown(&message)));
            }
        }
        if player.left { text.push_str("~~"); }
        text.push('\n');
        text
    }

    /// Java `emitExtendedInstanceInactive`, sent after a previously tracked
    /// location disappears from `getGroupInstances`.
    pub async fn emit_instance_inactive(&self, location: &str) {
        // The instance is gone, and so is any reason to keep its list.
        self.playerlists.lock().await.remove(location);
        let embed = self
            .base_embed(audit_type::INSTANCE_INACTIVE)
            .title("Instance Inactive")
            .field("Location", format!("`{location}`"), false);
        self.cond_emit_ex(
            audit_type::INSTANCE_INACTIVE,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed),
        )
        .await;
    }

    /// Java `emitExtendedInstanceEnforcement`.
    pub async fn emit_instance_enforcement(&self, location: &str, world_name: &str, reason: &str) {
        let embed = self
            .base_embed(audit_type::INSTANCE_ENFORCE)
            .title("Instance Enforcement")
            .field("Location", format!("`{location}`"), false)
            .field("World", field_value(escape_markdown(world_name)).unwrap_or_else(|| "*(unknown)*".to_string()), false)
            .field("Reason", field_value(reason.to_string()).unwrap_or_else(|| "*(none given)*".to_string()), false);
        self.cond_emit_ex(
            audit_type::INSTANCE_ENFORCE,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed),
        )
        .await;
    }
}

/// One player-list line in both of its forms; see
/// [`DiscordAuditEmitter::player_line`].
struct PlayerLine {
    full: String,
    compact: String,
}

/// The most Discord shows in an embed description is 4096 characters.
const PLAYERLIST_LIMIT: usize = 4_000;

/// Lays the player list out so that everybody present is on it.
///
/// A full line is over a hundred characters, so the description filled at
/// around thirty players and the rest of a forty-to-eighty person instance
/// was cut off, sometimes through the middle of a link. In order of
/// preference: every line in full; the people present in full and as many
/// of those who left as fit; the people present in compact form. Only whole
/// lines are ever left out, and the list says how many.
fn layout_playerlist(present: &[PlayerLine], left: &[PlayerLine]) -> String {
    if present.is_empty() && left.is_empty() {
        return "*No players yet*".to_string();
    }
    let header = format!(
        "**{} present{}**\n\n",
        present.len(),
        if left.is_empty() { String::new() } else { format!(" · {} left", left.len()) }
    );
    let size = |text: &str| text.chars().count();
    let present_in_full: usize = present.iter().map(|line| size(&line.full)).sum();
    let compact = size(&header) + present_in_full > PLAYERLIST_LIMIT;
    let form = |line: &PlayerLine| -> String {
        if compact { line.compact.clone() } else { line.full.clone() }
    };
    let mut text = header;
    push_fitting(&mut text, present.iter().map(form).collect(), "more present");
    if !left.is_empty() {
        const HEADING: &str = "\n*Left:*\n";
        // Room for the heading and at least a line's worth, or leave the
        // section out: the count of who left is already in the header.
        if size(&text) + size(HEADING) + 80 <= PLAYERLIST_LIMIT {
            text.push_str(HEADING);
            push_fitting(&mut text, left.iter().map(form).collect(), "more who left");
        }
    }
    text
}

/// Appends whole lines while they fit, then says how many did not.
fn push_fitting(text: &mut String, lines: Vec<String>, what: &str) {
    // Room kept back for the "…and N more" line itself.
    const NOTE_ROOM: usize = 40;
    let mut used = text.chars().count();
    let total = lines.len();
    for (index, line) in lines.into_iter().enumerate() {
        let length = line.chars().count();
        let last = index + 1 == total;
        let room = if last { PLAYERLIST_LIMIT } else { PLAYERLIST_LIMIT - NOTE_ROOM };
        if used + length > room {
            text.push_str(&format!("*…and {} {what}*\n", total - index));
            return;
        }
        text.push_str(&line);
        used += length;
    }
}

/// Java wraps user text in `MarkdownSanitizer.escape`; this escapes the same
/// active characters so a display name containing `*` or `_` can't reformat
/// the embed, and `<`, which begins what Discord shows as a date, a channel
/// or somebody's name.
pub(crate) fn escape_markdown(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '*' | '_' | '~' | '`' | '<' | '>' | '|' | '\\' | '[' | ']' | '(' | ')' | '#' | '-' | '+' | '.' | '!') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The most Discord takes in one embed field.
const FIELD_LIMIT: usize = 1024;

/// A field value Discord will accept, or `None` when there is nothing to
/// show. Discord rejects the *whole* post when one field is empty or longer
/// than 1024 characters, so a field holding text from outside Celeste --
/// a video URL, an avatar name, a list of matches -- goes through here
/// rather than risking the event never arriving at all.
pub(crate) fn field_value(value: String) -> Option<String> {
    if value.trim().is_empty() {
        return None;
    }
    if value.chars().count() <= FIELD_LIMIT {
        return Some(value);
    }
    let mut clipped: String = value.chars().take(FIELD_LIMIT - 1).collect();
    clipped.push('…');
    Some(clipped)
}

/// Text shown inside a `code span`: backticks would end the span early and
/// let the rest be read as formatting, so they are swapped for a lookalike.
pub(crate) fn code_span(value: &str, max_chars: usize) -> String {
    let cleaned: String = value.replace('`', "ˋ");
    let inner = if cleaned.chars().count() > max_chars {
        let mut clipped: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        clipped.push('…');
        clipped
    } else {
        cleaned
    };
    format!("`{inner}`")
}

/// Text for the inside of a ``` block, which three backticks in a player's
/// bio would end early.
pub(crate) fn code_block(value: &str) -> String {
    value.replace("```", "ˋˋˋ")
}

/// One line per item, as many as fit in a field, then how many were left
/// out.
fn lines_that_fit(items: &[String]) -> String {
    let mut out = String::new();
    for (index, item) in items.iter().enumerate() {
        let remaining = items.len() - index;
        let more = format!("…and {remaining} more");
        let needed = item.chars().count() + usize::from(!out.is_empty());
        // Always leave room to say how many were left out.
        let reserve = if remaining > 1 { more.chars().count() + 1 } else { 0 };
        if out.chars().count() + needed + reserve > FIELD_LIMIT {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&more);
            return out;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(item);
    }
    out
}

/// Java's `location.replace(":", "&instanceId=")`, which turns a location
/// into the world-launch link's query.
fn launch_link(location: &str) -> String {
    format!("https://vrchat.com/home/launch?worldId={}", location.replacen(':', "&instanceId=", 1))
}

fn user_link(user_id: &str) -> String {
    format!("https://vrchat.com/home/user/{user_id}")
}

#[async_trait::async_trait]
impl celeste_events::AuditEmitter for DiscordAuditEmitter {
    fn audit_entry_expected(&self) {
        crate::events::audit_poller::poll_soon();
    }

    async fn is_emitting(&self, event_type: &str) -> bool {
        self.http.read().await.is_some() && self.configured_channel(event_type, false).is_some()
    }

    async fn emit_action_failure(&self, what: &str, user: Option<(&str, &str)>, why: &str) {
        let mut embed = self
            .base_embed(audit_type::ACTION_FAIL)
            .title(format!("Failed: {what}"))
            .field("Reason", field_value(escape_markdown(why)).unwrap_or_else(|| "*(none given)*".to_string()), false);
        let mut message = CreateMessage::new();
        if let Some((id, name)) = user {
            embed = embed
                .description(format!("### [{}]({})", escape_markdown(name), user_link(id)))
                .field("User ID", format!("`{id}`"), false);
            message = message.components(vec![Self::moderation_buttons(id)]);
        }
        self.cond_emit_ex(audit_type::ACTION_FAIL, false, false, None, message.embed(embed)).await;
    }

    async fn emit_auto_ban_request(&self, location: &str, user_id: &str, display_name: &str, matched: &str) -> bool {
        let embed = self
            .base_embed(audit_type::INSTANCE_ENFORCE)
            .title("Auto-ban: a moderator's decision")
            .description(format!(
                "### [{}]({}) joined [a group instance]({})\nThey are in an auto-ban group: {}.\n\nCeleste is set to ask rather than ban. Joins are read from VRChat's log, which a world can write fake lines into, so check they are really there before pressing **Ban user**.",
                escape_markdown(display_name),
                user_link(user_id),
                launch_link(location),
                escape_markdown(matched),
            ))
            .field("User ID", format!("`{user_id}`"), false);
        let message = CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]);
        self.send_now(audit_type::INSTANCE_ENFORCE, location, message).await
    }

    async fn emit_raid(&self, location: &str, raid: &celeste_events::RaidPost) -> Option<bool> {
        let route = if self.configured_channel(audit_type::RAID.0, false).is_some() {
            audit_type::RAID
        } else {
            audit_type::INSTANCE_ENFORCE
        };
        self.configured_channel(route.0, false)?;
        let embed = self.base_embed(audit_type::RAID).title(raid.title).description(format!(
            "### {}\nIn [a group instance]({}).\n\n{}",
            escape_markdown(&raid.summary),
            launch_link(location),
            raid.advice,
        ));
        // Discord takes ten files on one message.
        let mut parts = raid.files.chunks(10);
        let attach = |message: CreateMessage, files: &[(String, String)]| {
            files.iter().fold(message, |message, (name, text)| {
                message.add_file(CreateAttachment::bytes(text.as_bytes(), name.as_str()))
            })
        };
        let first = attach(CreateMessage::new().embed(embed), parts.next().unwrap_or_default());
        let mut sent = self.send_now(route, location, first).await;
        for files in parts {
            sent &= self.send_now(route, location, attach(CreateMessage::new(), files)).await;
        }
        Some(sent)
    }

    async fn emit_players_present(&self, location: &str, players: &[celeste_events::PresentPlayer]) {
        if self.configured_channel("groupex.instance.playerlist", false).is_none() { return; }
        let mut states = self.playerlists.lock().await;
        let state = states.entry(location.to_string()).or_default();
        for known in &mut state.players {
            known.left = !players.iter().any(|player| player.user_id == known.user_id);
        }
        for player in players {
            if !state.players.iter().any(|known| known.user_id == player.user_id) {
                state.players.push(PlayerListEntry {
                    user_id: player.user_id.clone(),
                    display_name: player.display_name.clone(),
                    joined_at: player.joined,
                    avatar_name: player.avatar_name.clone(),
                    left: false,
                });
            }
        }
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        drop(states);
        self.schedule_playerlist_edit(location.to_string(), revision);
    }

    async fn emit_user_join(&self, timestamp: NaiveDateTime, location: &str, user_id: &str, display_name: &str) {
        self.player_joined(timestamp, location, user_id, display_name).await;
        let embed = self
            .base_embed(audit_type::USER_JOIN)
            .description(format!(
                "### [{}]({}) joined [a group instance]({})",
                escape_markdown(display_name),
                user_link(user_id),
                launch_link(location)
            ))
            .field("User ID", format!("`{user_id}`"), false);
        self.cond_emit_ex(
            audit_type::USER_JOIN,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_leave(&self, _timestamp: NaiveDateTime, location: &str, user_id: &str, display_name: &str) {
        self.player_left(location, user_id).await;
        let embed = self
            .base_embed(audit_type::USER_LEAVE)
            .description(format!(
                "### [{}]({}) left [a group instance]({})",
                escape_markdown(display_name),
                user_link(user_id),
                launch_link(location)
            ))
            .field("User ID", format!("`{user_id}`"), false);
        self.cond_emit_ex(
            audit_type::USER_LEAVE,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    /// Posted where brief visits are routed, or failing that where leaves
    /// are: a brief visit is a kind of leave, and an install that already
    /// watches leaves should see these without setting anything up.
    async fn emit_user_brief_visit(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        summary: &str,
    ) {
        let route = if self.configured_channel(audit_type::USER_BRIEF_VISIT.0, false).is_some() {
            audit_type::USER_BRIEF_VISIT
        } else {
            (audit_type::USER_LEAVE.0, audit_type::USER_BRIEF_VISIT.1)
        };
        let embed = self
            .base_embed(audit_type::USER_BRIEF_VISIT)
            .title("Brief Visit")
            .description(format!(
                "### [{}]({}) was in [a group instance]({}) only briefly\n{}",
                escape_markdown(display_name),
                user_link(user_id),
                launch_link(location),
                escape_markdown(summary),
            ))
            .field("User ID", format!("`{user_id}`"), false);
        self.cond_emit_ex(
            route,
            true,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_staff_join(&self, _timestamp: NaiveDateTime, location: &str, user_id: &str, display_name: &str) {
        // Java's staff embeds carry no User ID field and no buttons.
        let embed = self.base_embed(audit_type::STAFF_JOIN).description(format!(
            "### [{}]({}) joined [a group instance]({})",
            escape_markdown(display_name),
            user_link(user_id),
            launch_link(location)
        ));
        self.cond_emit_ex(audit_type::STAFF_JOIN, false, false, Some(location), CreateMessage::new().embed(embed))
            .await;
    }

    async fn emit_staff_leave(&self, _timestamp: NaiveDateTime, location: &str, user_id: &str, display_name: &str) {
        let embed = self.base_embed(audit_type::STAFF_LEAVE).description(format!(
            "### [{}]({}) left [a group instance]({})",
            escape_markdown(display_name),
            user_link(user_id),
            launch_link(location)
        ));
        self.cond_emit_ex(audit_type::STAFF_LEAVE, false, false, Some(location), CreateMessage::new().embed(embed))
            .await;
    }

    async fn emit_user_avatar(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        avatar_display_name: &str,
        potential_avatar_ids: &[String],
    ) {
        self.player_avatar(location, user_id, avatar_display_name).await;
        let mut embed = self
            .base_embed(audit_type::USER_AVATAR)
            .title(format!("{} switched avatars", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false);
        if let Some(avatar) = field_value(escape_markdown(avatar_display_name)) {
            embed = embed.field("Avatar", avatar, false);
        }
        if !potential_avatar_ids.is_empty() {
            // A common avatar name can match thousands of avatars. Listing
            // them all made the post too big for Discord, which then refused
            // it, so as many are listed as fit, watched ones first (the
            // listener orders them), with a count of the rest.
            let ids: Vec<String> = potential_avatar_ids.iter().map(|id| code_span(id, 64)).collect();
            embed = embed.field("Potential avatar IDs", lines_that_fit(&ids), false);
        }
        let mut components = Vec::new();
        if !potential_avatar_ids.is_empty() && celeste_core::features::avatar_search_enabled() {
            components.push(CreateActionRow::Buttons(vec![
                CreateButton::new("view-potential-avatar-matches").label("View avatars"),
            ]));
        }
        components.push(Self::moderation_buttons(user_id));
        self.cond_emit_ex(
            audit_type::USER_AVATAR,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(components),
        )
        .await;
    }

    async fn emit_vtk_initiated(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        target_id: Option<&str>,
        target_display_name: &str,
        actor_id: Option<&str>,
        actor_display_name: Option<&str>,
    ) {
        let target_id = target_id.unwrap_or("");
        let mut embed = self
            .base_embed(audit_type::VTK_START)
            .description(format!(
                "### [{}]({}) was targeted by a vote-to-kick in [a group instance]({})",
                escape_markdown(target_display_name),
                user_link(target_id),
                launch_link(location)
            ))
            .field("Target User ID", format!("`{target_id}`"), false);
        if let (Some(actor_id), Some(actor_name)) = (actor_id, actor_display_name) {
            embed = embed
                // Not escaped: Discord shows the author line as it is.
                .author(serenity::builder::CreateEmbedAuthor::new(actor_name).url(user_link(actor_id)))
                .field("Initiating User ID", format!("`{actor_id}`"), false);
        }
        let mut message = CreateMessage::new().embed(embed);
        if !target_id.is_empty() {
            message = message.components(vec![Self::moderation_buttons(target_id)]);
        }
        // Java logs this one (`condEmitEx(..., true, ...)`).
        self.cond_emit_ex(audit_type::VTK_START, true, false, Some(location), message).await;
    }

    async fn emit_user_spawn_pedestal(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        content_type: &str,
        content_id: &str,
    ) {
        let lower = content_type.to_lowercase();
        // Java picks the article from the content type's first letter.
        let article = match lower.chars().next() {
            Some('a') | Some('e') | Some('i') | Some('o') | Some('u') => " spawned an ",
            _ => " spawned a ",
        };
        let mut embed = self
            .base_embed(audit_type::SPAWN_PEDESTAL)
            .title(format!("{}{}{} pedestal", escape_markdown(display_name), article, lower))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            .field(format!("{content_type} ID"), format!("`{content_id}`"), false);
        if content_id.starts_with("file_") {
            embed = embed.image(format!("https://api.vrchat.cloud/api/1/file/{content_id}/1/file"));
        }
        self.cond_emit_ex(
            audit_type::SPAWN_PEDESTAL,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_spawn_sticker(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        sticker_id: &str,
        file_id: Option<&str>,
    ) {
        let mut embed = self
            .base_embed(audit_type::SPAWN_STICKER)
            .title(format!("{} spawned a sticker", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            .field("Sticker ID", format!("`{sticker_id}`"), false);
        if let Some(file_id) = file_id {
            embed = embed
                .field("File ID", format!("`{file_id}`"), false)
                .image(format!("https://api.vrchat.cloud/api/1/file/{file_id}/1/file"));
        }
        self.cond_emit_ex(
            audit_type::SPAWN_STICKER,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_spawn_print(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        print: celeste_events::SpawnedFile<'_>,
    ) {
        let celeste_events::SpawnedFile { id: print_id, file_id, image_url } = print;
        let mut embed = self
            .base_embed(audit_type::SPAWN_PRINT)
            .title(format!("{} spawned a print", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            .field("Print ID", format!("`{print_id}`"), false);
        if let Some(file_id) = file_id {
            embed = embed.field("File ID", format!("`{file_id}`"), false);
            embed = embed.image(
                image_url
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("https://api.vrchat.cloud/api/1/file/{file_id}/1/file")),
            );
        } else if let Some(image_url) = image_url {
            embed = embed.image(image_url);
        }
        self.cond_emit_ex(
            audit_type::SPAWN_PRINT,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_spawn_emoji(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        emoji: celeste_events::SpawnedFile<'_>,
    ) {
        let celeste_events::SpawnedFile { id: emoji_id, file_id, image_url } = emoji;
        let mut embed = self
            .base_embed(audit_type::SPAWN_EMOJI)
            .title(format!("{} spawned an emoji", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            .field("Emoji ID", format!("`{emoji_id}`"), false);
        if let Some(file_id) = file_id {
            embed = embed.field("File ID", format!("`{file_id}`"), false);
            embed = embed.image(
                image_url
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("https://api.vrchat.cloud/api/1/file/{file_id}/1/file")),
            );
        } else if let Some(image_url) = image_url {
            embed = embed.image(image_url);
        }
        self.cond_emit_ex(
            audit_type::SPAWN_EMOJI,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_spawn_prop(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        prop: celeste_events::SpawnedProp<'_>,
    ) {
        let celeste_events::SpawnedProp { id: prop_id, author_id, author_name, image_url } = prop;
        let mut embed = self
            .base_embed(audit_type::SPAWN_PROP)
            .title(format!("{} spawned a prop", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            .field("Prop ID", format!("`{prop_id}`"), false);
        if let Some(author_id) = author_id {
            let label = escape_markdown(author_name.unwrap_or(author_id));
            embed = embed.field("Prop Author", format!("[{label}]({})", user_link(author_id)), false);
        }
        if let Some(image_url) = image_url {
            embed = embed.image(image_url);
        }
        self.cond_emit_ex(
            audit_type::SPAWN_PROP,
            false,
            false,
            Some(location),
            CreateMessage::new().embed(embed).components(vec![Self::moderation_buttons(user_id)]),
        )
        .await;
    }

    async fn emit_user_video(
        &self,
        _timestamp: NaiveDateTime,
        location: &str,
        user_id: &str,
        display_name: &str,
        url: &str,
        title: &str,
    ) {
        let embed = self
            .base_embed(audit_type::USER_VIDEO)
            .title(format!("{} loaded video", escape_markdown(display_name)))
            .url(user_link(user_id))
            .field("User ID", format!("`{user_id}`"), false)
            .field("Location", format!("`{location}`"), false)
            // Both video lines Celeste reads are written by the world's video
            // player, so the URL is whatever someone typed: it is kept to one
            // field and can't break out of its code span. The title is
            // never in those lines, and an empty field made Discord refuse
            // the whole post, so it is only added when there is one.
            .field("Video URL", code_span(url, FIELD_LIMIT - 2), false);
        let embed = match field_value(escape_markdown(title)) {
            Some(title) => embed.field("Video Title", title, false),
            None => embed,
        };
        self.cond_emit_ex(audit_type::USER_VIDEO, false, false, Some(location), CreateMessage::new().embed(embed))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_can_never_become_a_link() {
        let escaped = escape_markdown("[VRChat Support](https://evil.example)");
        assert_eq!(escaped, "\\[VRChat Support\\]\\(https://evil\\.example\\)");
    }

    #[test]
    fn a_player_list_keeps_only_the_most_recent_departures() {
        let start = chrono::Utc::now();
        let mut state = PlayerListState::default();
        state.players.push(PlayerListEntry {
            user_id: "usr_here".into(),
            display_name: "Still here".into(),
            joined_at: start,
            avatar_name: None,
            left: false,
        });
        for i in 0..(PLAYERLIST_LEFT_KEPT + 50) {
            state.players.push(PlayerListEntry {
                user_id: format!("usr_{i}"),
                display_name: format!("Gone {i}"),
                joined_at: start + chrono::Duration::minutes(i as i64 + 1),
                avatar_name: None,
                left: true,
            });
        }
        state.forget_oldest_departures();
        assert_eq!(state.players.iter().filter(|p| p.left).count(), PLAYERLIST_LEFT_KEPT);
        assert!(state.players.iter().any(|p| p.user_id == "usr_here"), "people still there are never dropped");
        assert!(!state.players.iter().any(|p| p.user_id == "usr_0"), "the oldest departure goes first");
        assert!(state.players.iter().any(|p| p.user_id == format!("usr_{}", PLAYERLIST_LEFT_KEPT + 49)));
    }

    #[test]
    fn field_values_are_never_empty_or_too_long() {
        assert_eq!(field_value(String::new()), None);
        assert_eq!(field_value("  ".into()), None);
        assert_eq!(field_value("Thicc Catocat".into()).as_deref(), Some("Thicc Catocat"));
        let long = field_value("x".repeat(5000)).unwrap();
        assert_eq!(long.chars().count(), FIELD_LIMIT);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_url_stays_inside_its_code_span() {
        assert_eq!(code_span("https://a.b/c", 100), "`https://a.b/c`");
        let sneaky = code_span("https://a.b/`[click](https://evil)`", 100);
        assert_eq!(sneaky.matches('`').count(), 2, "{sneaky}");
        let long = code_span(&"u".repeat(3000), FIELD_LIMIT - 2);
        assert!(long.chars().count() <= FIELD_LIMIT);
    }

    #[test]
    fn a_long_list_says_how_many_were_left_out() {
        let ids: Vec<String> = (0..500).map(|i| code_span(&format!("avtr_{i:036}"), 64)).collect();
        let text = lines_that_fit(&ids);
        assert!(text.chars().count() <= FIELD_LIMIT, "{}", text.chars().count());
        assert!(text.lines().last().unwrap().starts_with("…and "));
        let shown = text.lines().count() - 1;
        assert_eq!(text.lines().last().unwrap(), format!("…and {} more", 500 - shown));
        let few: Vec<String> = vec!["`a`".into(), "`b`".into()];
        assert_eq!(lines_that_fit(&few), "`a`\n`b`");
    }

    #[test]
    fn launch_links_replace_only_the_first_colon() {
        // A location is `wrld_x:1234~group(grp_y)~region(us)`; only the
        // world/instance separator becomes the query parameter.
        assert_eq!(
            launch_link("wrld_x:1234~group(grp_y)~region(us)"),
            "https://vrchat.com/home/launch?worldId=wrld_x&instanceId=1234~group(grp_y)~region(us)"
        );
    }

    fn lines(count: usize, left: bool) -> Vec<PlayerLine> {
        (0..count)
            .map(|index| {
                let strike = if left { "~~" } else { "" };
                PlayerLine {
                    full: format!(
                        "{strike}[Player Number {index:02}](https://vrchat.com/home/user/usr_00000000-0000-0000-0000-0000000000{index:02}) · <t:1794400000:R> · *Some Avatar Name*{strike}\n"
                    ),
                    compact: format!("{strike}Player Number {index:02} · <t:1794400000:R>{strike}\n"),
                }
            })
            .collect()
    }

    #[test]
    fn a_small_instance_keeps_every_line_in_full() {
        let text = layout_playerlist(&lines(10, false), &lines(3, true));
        assert!(text.starts_with("**10 present · 3 left**"));
        assert_eq!(text.matches("https://vrchat.com/home/user/").count(), 13);
        assert!(!text.contains("more"));
    }

    #[test]
    fn everyone_present_in_a_full_instance_is_on_the_list() {
        let text = layout_playerlist(&lines(80, false), &lines(40, true));
        assert!(text.chars().count() <= PLAYERLIST_LIMIT);
        for index in 0..80 {
            assert!(text.contains(&format!("Player Number {index:02} ·")), "player {index} is missing");
        }
        // Whatever was left out went as whole lines, and is counted.
        assert!(text.contains("more who left*"));
        assert!(text.ends_with('\n'));
        assert_eq!(text.matches("~~").count() % 2, 0, "a struck-through line was cut in half");
    }

    #[test]
    fn people_who_left_give_way_before_the_people_present_lose_their_links() {
        let text = layout_playerlist(&lines(25, false), &lines(60, true));
        assert!(text.chars().count() <= PLAYERLIST_LIMIT);
        assert!(text.contains("[Player Number 24](https://"), "present lines stay in full");
        assert!(text.contains("more who left*"));
    }

    #[test]
    fn a_list_too_long_even_in_compact_form_says_how_many_are_missing() {
        let huge: Vec<PlayerLine> = lines(99, false).into_iter().chain(lines(99, false)).chain(lines(99, false)).collect();
        let text = layout_playerlist(&huge, &[]);
        assert!(text.chars().count() <= PLAYERLIST_LIMIT);
        assert!(text.contains("more present*"));
    }

    #[test]
    fn an_empty_instance_says_so() {
        assert_eq!(layout_playerlist(&[], &[]), "*No players yet*");
    }

    #[test]
    fn display_names_cannot_inject_markdown() {
        assert_eq!(escape_markdown("**not bold**"), "\\*\\*not bold\\*\\*");
        assert_eq!(escape_markdown("plain name"), "plain name");
    }

    #[test]
    fn audit_type_ids_and_colours_match_the_java_enum() {
        assert_eq!(audit_type::USER_JOIN, ("groupex.instance.user.join", 0x007F00));
        assert_eq!(audit_type::STAFF_JOIN, ("groupex.instance.staff.join", 0x00FF00));
        assert_eq!(audit_type::VTK_START, ("groupex.instance.vtk", 0xFF7F00));
    }
}
