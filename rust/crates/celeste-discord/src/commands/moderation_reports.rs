//! Periodic/on-demand moderation summary reports.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serenity::builder::{
    CreateCommand, CreateCommandOption, CreateEmbed, CreateInteractionResponseFollowup,
    CreateMessage, CreateThread,
};
use serenity::client::Context;
use serenity::model::application::{CommandInteraction, CommandOptionType, ResolvedValue};
use serenity::model::channel::AutoArchiveDuration;

use celeste_core::data::CelesteData;
use celeste_core::settings::Settings;
use celeste_core::staff_list::StaffList;
use celeste_vrchat::client::{GroupAuditLogFilter, VrChatClient};
use serenity::http::Http;
use serenity::model::channel::Message;
use serenity::model::id::ChannelId;

use crate::data::{CelesteDataKey, SecretStaffListKey, SettingsKey, StaffListKey};

pub const SUMMARY_NAME: &str = "moderation-summary";
pub const OUTSTANDING_NAME: &str = "outstanding-moderation";

fn hours_option() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::Integer,
        "hours-back",
        "The number of hours into the past to search for events",
    )
    .min_int_value(1)
    .max_int_value(24_000)
}

pub fn register_summary() -> CreateCommand {
    CreateCommand::new(SUMMARY_NAME)
        .description("Generates a summary of moderation actions")
        .add_option(hours_option())
}

pub fn register_outstanding() -> CreateCommand {
    CreateCommand::new(OUTSTANDING_NAME)
        .description("Generates a list of outstanding moderation actions")
        .add_option(hours_option())
}

/// What both reports are made from, for a command and for the clock alike.
pub(crate) struct Sources {
    pub client: std::sync::Arc<VrChatClient>,
    pub group_id: String,
    pub data: std::sync::Arc<CelesteData>,
    pub settings: std::sync::Arc<Settings>,
    pub staff: std::sync::Arc<StaffList>,
    pub secret_staff: std::sync::Arc<StaffList>,
}

impl Sources {
    async fn of(ctx: &Context) -> Result<Self, String> {
        let context = super::vrchat_context(ctx).await?;
        let shared = ctx.data.read().await;
        let stores = (
            shared.get::<CelesteDataKey>().cloned(),
            shared.get::<SettingsKey>().cloned(),
            shared.get::<StaffListKey>().cloned(),
            shared.get::<SecretStaffListKey>().cloned(),
        );
        let (Some(data), Some(settings), Some(staff), Some(secret_staff)) = stores else {
            return Err("Celeste moderation data is unavailable.".to_string());
        };
        Ok(Sources { client: context.client, group_id: context.group_id, data, settings, staff, secret_staff })
    }
}

/// A report ready to post: its header, and the pages that follow it.
pub(crate) struct Report {
    pub header: CreateEmbed,
    pub pages: Vec<String>,
}

fn hours_back(command: &CommandInteraction) -> Option<i64> {
    command
        .data
        .options()
        .iter()
        .find(|option| option.name == "hours-back")
        .and_then(|option| match option.value {
            ResolvedValue::Integer(value) => Some(value),
            _ => None,
        })
}

pub async fn run_summary(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    super::defer(ctx, command).await?;
    let sources = match Sources::of(ctx).await {
        Ok(sources) => sources,
        Err(message) => return super::reply_ephemeral(ctx, command, &message).await,
    };
    let end = sources.client.now();
    let Report { header, pages } = match summary(&sources, end - Duration::hours(hours_back(command).unwrap_or(24)), end).await {
        Ok(report) => report,
        Err(message) => return super::reply_ephemeral(ctx, command, &message).await,
    };
    super::publish(ctx, command).await;
    command.create_followup(&ctx.http, CreateInteractionResponseFollowup::new().embed(header)).await?;
    for page in pages {
        let embed = CreateEmbed::new().description(page);
        command.create_followup(&ctx.http, CreateInteractionResponseFollowup::new().embed(embed)).await?;
    }
    Ok(())
}

/// What the group's moderators did between `start` and `end`, or why that
/// can't be told. Never half of it: a part that couldn't be read would be
/// zeros, which look like a quiet day.
pub(crate) async fn summary(sources: &Sources, start: DateTime<Utc>, end: DateTime<Utc>) -> Result<Report, String> {
    let Sources { client, group_id, data: celeste_data, settings, staff: staff_list, .. } = sources;
    let read = |types: &'static str| async move {
        client
            .query_group_audit_logs(group_id, &GroupAuditLogFilter::between(start, end).of_types(types))
            .await
            .map_err(|error| format!("Could not read the group's audit log: {error}"))
    };
    let entries = read("group.instance.kick,group.instance.warn,group.user.ban,group.invite.create").await?;

    let mut actions: HashMap<String, [u64; 4]> = HashMap::new();
    let mut display_names = HashMap::new();
    for entry in entries {
        let meta = celeste_data.audit_entry_metadata(&entry.id);
        let actor_id = meta
            .aux_actor_id
            .as_deref()
            .or(entry.actor_id.as_deref())
            .unwrap_or("unknown")
            .to_string();
        let display_name = meta
            .aux_actor_display_name
            .as_deref()
            .or(entry.actor_display_name.as_deref());
        if let Some(display_name) = display_name {
            display_names.insert(actor_id.clone(), display_name.to_string());
        }
        let counts = actions.entry(actor_id).or_default();
        match entry.event_type.as_str() {
            "group.instance.warn" => counts[0] += 1,
            "group.instance.kick" => counts[1] += 1,
            "group.user.ban" => counts[2] += 1,
            "group.invite.create" => counts[3] += 1,
            _ => {}
        }
    }

    let membership_entries = read("group.member.join,group.member.leave,group.member.remove,group.invite.create").await?;
    let mut membership = [0u64; 4];
    for entry in membership_entries {
        match entry.event_type.as_str() {
            "group.member.join" => membership[0] += 1,
            "group.member.leave" => membership[1] += 1,
            "group.member.remove" => membership[2] += 1,
            "group.invite.create" => membership[3] += 1,
            _ => {}
        }
    }

    let mut staff_joins: HashMap<String, u64> = HashMap::new();
    for id in celeste_data.custom_event_filter(
        Some("groupex.instance.staff.join"),
        Some(start),
        Some(end),
    ) {
        if let Some(actor_id) = celeste_data.custom_event(&id).actor_id {
            *staff_joins.entry(actor_id).or_default() += 1;
        }
    }
    let instance_joins = celeste_data
        .custom_event_filter(Some("groupex.instance.user.join"), Some(start), Some(end))
        .len();

    let mut lines = vec![format!(
        "### {}/{}/{}/{} group joins/leaves/kicks/invites",
        membership[0], membership[1], membership[2], membership[3]
    )];
    lines.push(format!("### {instance_joins} instance joins"));
    let votes_to_kick = actions
        .get("vrc_admin")
        .map(|counts| counts[1])
        .unwrap_or(0);
    if votes_to_kick > 0 {
        lines.push(format!("### Successful Votes-to-Kick: {votes_to_kick}"));
    }
    lines.push("### Staff moderation (warns/kicks/bans/invites/joins)".to_string());
    let only_activity = settings.moderation_summary_only_activity.get();
    let mut skipped = 0usize;
    let mut totals = [0u64; 5];
    for staff_id in staff_list.get_ids() {
        let action = actions.get(&staff_id).copied().unwrap_or_default();
        let joins = staff_joins.get(&staff_id).copied().unwrap_or(0);
        let counts = [action[0], action[1], action[2], action[3], joins];
        for (total, value) in totals.iter_mut().zip(counts) {
            *total += value;
        }
        if only_activity && counts.iter().all(|count| *count == 0) {
            skipped += 1;
            continue;
        }
        let display_name = match display_names.get(&staff_id) {
            Some(name) => name.clone(),
            None => client
                .get_user_cached(&staff_id, celeste_vrchat::entity_cache::within_1_day())
                .await
                .ok()
                .and_then(|user| user.display_name)
                .unwrap_or_else(|| staff_id.clone()),
        };
        lines.push(format!(
            "[{}](https://vrchat.com/home/user/{staff_id}): {} / {} / {} / {} / {}",
            crate::events::audit_emitter::escape_markdown(&display_name),
            counts[0], counts[1], counts[2], counts[3], counts[4]
        ));
    }
    if only_activity {
        lines.push(format!("(skipped {skipped} for inactivity)"));
    }
    lines.push(format!(
        "Staff totals: {} / {} / {} / {} / {}",
        totals[0], totals[1], totals[2], totals[3], totals[4]
    ));

    let header = report_header("Moderation Summary", start.timestamp(), end.timestamp(), 0x7f7fff);
    Ok(Report { header, pages: super::paginate_on_lines(&lines.join("\n"), 4096) })
}

pub async fn run_outstanding(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    super::defer(ctx, command).await?;
    let sources = match Sources::of(ctx).await {
        Ok(sources) => sources,
        Err(message) => return super::reply_ephemeral(ctx, command, &message).await,
    };
    let end = sources.client.now();
    let start = end - hours_back(command).map_or_else(|| outstanding_period(&sources.settings), Duration::hours);
    let Report { header, pages } = match outstanding(&sources, start, end).await {
        Ok(report) => report,
        Err(message) => return super::reply_ephemeral(ctx, command, &message).await,
    };
    super::publish(ctx, command).await;
    let header = command.create_followup(&ctx.http, CreateInteractionResponseFollowup::new().embed(header)).await?;
    post_outstanding_pages(&ctx.http, &header, pages, end).await
}

/// How far back outstanding events are looked for when nobody says.
pub(crate) fn outstanding_period(settings: &Settings) -> Duration {
    Duration::days(i64::from(settings.outstanding_period_days.get()))
}

/// The moderation events between `start` and `end` that still have neither
/// tags nor a description, by moderator, or why there is no report.
pub(crate) async fn outstanding(
    sources: &Sources,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Report, String> {
    let Sources { client, group_id, data: celeste_data, settings, secret_staff, .. } = sources;
    let watched = outstanding_types(settings);
    if watched.is_empty() {
        return Err("No moderation events watched".to_string());
    }
    let event_types = watched.join(",");
    let entries = client
        .query_group_audit_logs(group_id, &GroupAuditLogFilter::between(start, end).of_types(&event_types))
        .await
        .map_err(|err| format!("Could not query outstanding moderation events: {err}"))?;

    let mut grouped: HashMap<String, (String, Vec<(String, String)>)> = HashMap::new();
    for entry in entries {
        if entry
            .actor_id
            .as_deref()
            .is_some_and(|id| secret_staff.is_id(id))
        {
            continue;
        }
        if !celeste_data.audit_entry_metadata_exists(&entry.id) {
            continue;
        }
        let meta = celeste_data.audit_entry_metadata(&entry.id);
        if meta
            .aux_actor_id
            .as_deref()
            .is_some_and(|id| secret_staff.is_id(id))
            || meta.has_tags()
            || meta.has_description()
            || meta.entry_redacted
            || meta.has_parent_event()
        {
            continue;
        }
        let actor_id = meta
            .aux_actor_id
            .as_deref()
            .or(entry.actor_id.as_deref())
            .unwrap_or("unknown")
            .to_string();
        let actor_name = meta
            .aux_actor_display_name
            .as_deref()
            .or(entry.actor_display_name.as_deref())
            .unwrap_or(&actor_id)
            .to_string();
        let description = entry
            .description
            .unwrap_or_else(|| entry.event_type.clone());
        let url = meta
            .some_url()
            .or_else(|| meta.channel_url())
            .unwrap_or_else(|| format!("https://vrchat.com/home/group/{group_id}"));
        grouped
            .entry(actor_id)
            .or_insert_with(|| (actor_name, Vec::new()))
            .1
            .push((description, url));
    }

    let mut actors: Vec<_> = grouped.into_iter().collect();
    actors.sort_by(|left, right| left.1 .0.cmp(&right.1 .0));
    let mut pages = Vec::new();
    for (actor_id, (actor_name, entries)) in actors {
        let mut lines = Vec::new();
        match celeste_data.user_metadata_get_snowflake(&actor_id) {
            Some(snowflake) => lines.push(format!("<@{snowflake}>:")),
            None => lines.push(format!(
                "Unknown Discord id for [{}](<https://vrchat.com/home/user/{actor_id}>)",
                crate::events::audit_emitter::escape_markdown(&actor_name)
            )),
        }
        for (description, url) in entries {
            lines.push(format!("[Tags, Description](<{url}>): {}", crate::events::audit_emitter::escape_markdown(&description)));
        }
        pages.extend(super::paginate_on_lines(&lines.join("\n"), 2000));
    }
    let header = report_header("Outstanding Moderation", start.timestamp(), end.timestamp(), 0xff7f00);
    Ok(Report { header, pages })
}

/// Posts the pages in a thread of the header, or below it where a thread
/// can't be made.
pub(crate) async fn post_outstanding_pages(
    http: &Http,
    header: &Message,
    pages: Vec<String>,
    end: DateTime<Utc>,
) -> serenity::Result<()> {
    if pages.is_empty() {
        return Ok(());
    }
    let name = format!("Outstanding Moderation as of {}", end.format("%Y-%m-%d %H:%M UTC"));
    let thread = header
        .channel_id
        .create_thread_from_message(
            http,
            header.id,
            CreateThread::new(name).auto_archive_duration(AutoArchiveDuration::OneWeek),
        )
        .await;
    let destination = thread.map_or(header.channel_id, |thread| thread.id);
    for page in pages {
        destination.send_message(http, CreateMessage::new().content(page)).await?;
    }
    Ok(())
}

/// Posts the pages of a summary below its header, for the clock.
pub(crate) async fn post_summary_pages(http: &Http, channel: ChannelId, pages: Vec<String>) -> serenity::Result<()> {
    for page in pages {
        channel.send_message(http, CreateMessage::new().embed(CreateEmbed::new().description(page))).await?;
    }
    Ok(())
}

/// Whether no event is chosen that could be outstanding.
pub(crate) fn nothing_watched(settings: &Settings) -> bool {
    outstanding_types(settings).is_empty()
}

fn outstanding_types(settings: &Settings) -> Vec<&'static str> {
    let mut types = Vec::new();
    if settings.ping_on_outstanding_moderation_instance_warn.get() {
        types.push("group.instance.warn");
    }
    if settings.ping_on_outstanding_moderation_instance_kick.get() {
        types.push("group.instance.kick");
    }
    if settings.ping_on_outstanding_moderation_member_remove.get() {
        types.push("group.member.remove");
    }
    if settings.ping_on_outstanding_moderation_user_ban.get() {
        types.push("group.user.ban");
    }
    if settings.ping_on_outstanding_moderation_user_unban.get() {
        types.push("group.user.unban");
    }
    types
}

fn report_header(title: &str, start: i64, end: i64, color: u32) -> CreateEmbed {
    CreateEmbed::new()
        .title(title)
        .description(format!("Spanning <t:{start}:f> through <t:{end}:f>"))
        .color(color)
        .footer(serenity::builder::CreateEmbedFooter::new(
            "Celeste • Extended event",
        ))
        .timestamp(serenity::model::Timestamp::from_unix_timestamp(end).unwrap_or_default())
}
