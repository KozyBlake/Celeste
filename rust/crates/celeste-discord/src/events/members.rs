//! What Celeste does about people joining the Discord server and being given
//! the verified role.
//!
//! `/set-discord-account-age-alert` and `/set-verification-auto-invite` both
//! saved their settings and answered as if they worked, and nothing here
//! listened for the events they are about.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use celeste_core::gather::{first_lines, Gatherer, TOGETHER};
use celeste_core::settings::Settings;
use serenity::builder::{CreateEmbed, CreateMessage};
use serenity::client::Context;
use serenity::model::event::GuildMemberUpdateEvent;
use serenity::model::guild::Member;
use serenity::model::id::{ChannelId, RoleId};

use crate::data::{CelesteDataKey, DiscordConfigKey, SettingsKey};
use crate::events::audit_emitter::escape_markdown;

/// The channel `/set-discord-action-log-channel` chose.
pub(crate) async fn action_log_channel(ctx: &Context) -> Option<ChannelId> {
    let config = ctx.data.read().await.get::<DiscordConfigKey>().cloned()?;
    config.string("discordActionLogChannelSf").and_then(crate::data::snowflake).map(ChannelId::new)
}

/// Whether an account made at `created` is younger than `minutes` at `now`,
/// both in unix seconds. No minutes, no alert.
fn is_too_new(created: i64, now: i64, minutes: i64) -> bool {
    minutes > 0 && now - created < minutes * 60
}

/// Somebody who joined with a new account, as the alert shows them.
type Newcomer = String;

/// How many are listed by name. Discord takes 4096 characters.
const LISTED: usize = 25;

fn newcomers() -> std::sync::MutexGuard<'static, Gatherer<Newcomer>> {
    static NEWCOMERS: OnceLock<Mutex<Gatherer<Newcomer>>> = OnceLock::new();
    NEWCOMERS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Flags somebody who joins the server with a new Discord account. Whoever
/// comes soon after is told about together: a raid on the server would
/// otherwise be hundreds of messages, still arriving long after it.
pub async fn on_join(ctx: &Context, member: &Member) {
    let Some(config) = ctx.data.read().await.get::<DiscordConfigKey>().cloned() else { return };
    let minutes = config
        .json(crate::commands::server_config::ACCOUNT_AGE_FIELD)
        .and_then(|value| value.as_i64())
        .unwrap_or_default();
    let created = member.user.id.created_at().unix_timestamp();
    if !is_too_new(created, chrono::Utc::now().timestamp(), minutes) || !crate::handler::configured_guild(ctx, Some(member.guild_id)).await {
        return;
    }
    let Some(channel) = action_log_channel(ctx).await else {
        tracing::warn!(
            "{} joined Discord with a new account, but there is no channel to say so in: set one with `/{}`",
            member.user.name,
            crate::commands::server_config::ACTION_LOG_NAME
        );
        return;
    };
    let newcomer = format!(
        "{} (<@{}>, `{}`), made <t:{created}:R>",
        escape_markdown(&member.user.name),
        member.user.id,
        member.user.id
    );
    let (now, already_waiting) = {
        let mut newcomers = newcomers();
        let already_waiting = newcomers.is_waiting();
        (newcomers.add(newcomer, Instant::now()), already_waiting)
    };
    if let Some(first) = now {
        alert(&ctx.http, channel, &[first]).await;
    } else if !already_waiting {
        let http = ctx.http.clone();
        tokio::spawn(async move {
            tokio::time::sleep(TOGETHER).await;
            let together = newcomers().take_due(Instant::now());
            alert(&http, channel, &together).await;
        });
    }
}

async fn alert(http: &serenity::http::Http, channel: ChannelId, newcomers: &[Newcomer]) {
    let title = match newcomers.len() {
        0 => return,
        1 => "New Discord account joined".to_string(),
        several => format!("{several} new Discord accounts joined"),
    };
    let embed = CreateEmbed::new()
        .title(title)
        .colour(0xFF7F00)
        .timestamp(serenity::model::Timestamp::now())
        .description(first_lines(newcomers, LISTED));
    if let Err(error) = channel.send_message(http, CreateMessage::new().embed(embed)).await {
        tracing::warn!(%error, "Could not post the new-account alert to Discord");
    }
}

/// Invites a linked member to the VRChat group when they are given the
/// verified role, if that is turned on.
pub async fn on_update(ctx: &Context, before: Option<&Member>, event: &GuildMemberUpdateEvent) {
    let (Some(settings), Some(data)) = ({
        let shared = ctx.data.read().await;
        (shared.get::<SettingsKey>().cloned(), shared.get::<CelesteDataKey>().cloned())
    }) else {
        return;
    };
    let Some(role) = configured_role(&settings.verified_role_sf.get()) else { return };
    // With nothing known about them from before, this can't be told from a
    // change of nickname, and must not invite everybody who has one.
    let given = before.is_some_and(|before| !before.roles.contains(&role)) && event.roles.contains(&role);
    if !given || !settings.auto_invite_on_verify.get() || !crate::handler::configured_guild(ctx, Some(event.guild_id)).await {
        return;
    }
    let Some(vrc_id) = data.global_get_snowflake_id(&event.user.id.to_string()) else {
        tracing::info!("{} was given the verified role, but has no linked VRChat account to invite", event.user.name);
        return;
    };
    match invite(ctx, &settings, &vrc_id).await {
        Some(Ok(())) => announce(ctx, &settings, event.user.id.get(), &vrc_id, true).await,
        Some(Err(error)) => tracing::warn!(%error, vrc_id, "Could not invite a newly verified member to the VRChat group"),
        None => {}
    }
}

pub(crate) fn configured_role(value: &str) -> Option<RoleId> {
    if value == "1234567890" {
        return None;
    }
    crate::data::snowflake(value).map(RoleId::new)
}

/// Who has been invited lately. Linking an account and being given the role
/// for it are two events, and one invitation is enough.
#[derive(Default)]
struct Invited(HashMap<String, Instant>);

impl Invited {
    /// Notes an invitation, unless there has just been one.
    fn claim(&mut self, vrc_id: &str, now: Instant) -> bool {
        const LATELY: Duration = Duration::from_secs(60 * 60);
        self.0.retain(|_, at| now.saturating_duration_since(*at) < LATELY);
        if self.0.contains_key(vrc_id) {
            return false;
        }
        self.0.insert(vrc_id.to_string(), now);
        true
    }
}

fn invited() -> std::sync::MutexGuard<'static, Invited> {
    static INVITED: OnceLock<Mutex<Invited>> = OnceLock::new();
    INVITED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Invites a VRChat account to the group that is set for it, or to
/// Celeste's own. `None` when they have just been invited.
pub(crate) async fn invite(ctx: &Context, settings: &Settings, vrc_id: &str) -> Option<Result<(), String>> {
    if !invited().claim(vrc_id, Instant::now()) {
        return None;
    }
    let sent = send_invite(ctx, settings, vrc_id).await;
    if sent.is_err() {
        // So that it can be tried again.
        invited().0.remove(vrc_id);
    }
    Some(sent)
}

async fn send_invite(ctx: &Context, settings: &Settings, vrc_id: &str) -> Result<(), String> {
    let context = crate::commands::vrchat_context(ctx).await?;
    let configured = settings.auto_invite_group_id.get();
    let group_id = match configured.as_str() {
        "" | "grp_abc12345-6789-0abc-def0-123456789abc" => context.group_id.as_str(),
        configured => configured,
    };
    context.client.create_group_invite(group_id, vrc_id, false).await.map_err(|error| error.to_string())
}

/// Says in the action-log channel that somebody linked their account or was
/// invited, if that is wanted.
pub(crate) async fn announce(ctx: &Context, settings: &Settings, discord_id: u64, vrc_id: &str, invited: bool) {
    if !settings.announce_verify_complete.get() {
        return;
    }
    let Some(channel) = action_log_channel(ctx).await else { return };
    let embed = CreateEmbed::new()
        .title(if invited { "Verified member invited to the VRChat group" } else { "VRChat account linked" })
        .colour(0x00FF00)
        .timestamp(serenity::model::Timestamp::now())
        .description(format!("<@{discord_id}> is [`{vrc_id}`](https://vrchat.com/home/user/{vrc_id})."));
    if let Err(error) = channel.send_message(&ctx.http, CreateMessage::new().embed(embed)).await {
        tracing::warn!(%error, "Could not announce a linked account in Discord");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accounts_under_the_threshold_are_flagged() {
        let hour = 3600;
        assert!(is_too_new(0, hour - 1, 60));
        assert!(!is_too_new(0, hour, 60));
        assert!(!is_too_new(0, 1, 0), "turned off");
    }

    #[test]
    fn a_full_list_of_newcomers_fits_in_one_message() {
        let longest = format!("{} (<@{}>, `{}`), made <t:1798262025:R>", "\\_".repeat(32), u64::MAX, u64::MAX);
        assert!(first_lines(&vec![longest; 500], LISTED).chars().count() <= 4096);
    }

    #[test]
    fn one_invitation_is_enough() {
        let (now, mut invited) = (Instant::now(), Invited::default());
        assert!(invited.claim("usr_once", now));
        assert!(!invited.claim("usr_once", now + Duration::from_secs(60)));
        assert!(invited.claim("usr_other", now + Duration::from_secs(60)));
        assert!(invited.claim("usr_once", now + Duration::from_secs(4000)));
    }

    #[test]
    fn a_role_that_was_never_set_is_none() {
        for unset in ["", "0", "1234567890", "x"] {
            assert_eq!(configured_role(unset), None, "{unset}");
        }
        assert_eq!(configured_role("42"), Some(RoleId::new(42)));
    }
}
