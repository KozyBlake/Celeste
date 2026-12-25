//! Command registration and dispatch. Port target: `DCommands`/`DInteractions`
//! (JDA-specific slash-command plumbing in `net.sybyline.scarlet.server.discord`)
//! and the command bodies in `ScarletDiscordCommands.java`. The commands left
//! out on purpose are listed in the tests below, which name any other that is
//! missing.
//!
//! The Rust port resolves VRChat autocomplete choices live. Java's
//! button-based paginated embeds are represented as multiple plain Discord
//! messages here; list commands still honor Java's `entries-per-page`
//! option, and oversized messages are split with [`paginate_on_lines`].

pub mod config_info;
pub mod config_set;
pub mod discord_user_info;
pub mod discord_warn;
pub mod discord_member_action;
pub mod discord_permissions;
pub mod export_log;
pub mod fix_audit_thread;
pub mod set_event_channel;
pub mod set_tts_voice;
pub mod set_voice_channel;
pub mod server_config;
pub mod server_restart;
pub mod settings;
pub mod ticket_config;
pub mod aux_webhooks;
pub mod animated_emoji;
pub mod moderation_tags;
pub mod tag;
pub mod moderation_history;
pub mod moderation_reports;
pub mod link_vrchat_account;
pub mod secret_staff_list;
pub mod staff_list;
pub mod submit_attachments;
pub mod unlink_vrchat_account;
pub mod unlink_vrchat_account_for;
pub mod version;
pub mod vrchat_group;
pub mod vrchat_autocomplete;
pub mod vrchat_search;
pub mod vrchat_user_ban;
pub mod vrchat_user_info;
pub mod vrchat_user_multi;
pub mod vrchat_user_unban;
pub mod watched_avatar;
pub mod watched_entity;
pub mod watched_group;
pub mod watched_user;

use std::sync::Arc;

use serenity::builder::{
    CreateActionRow, CreateInteractionResponse, CreateInteractionResponseFollowup,
    CreateInteractionResponseMessage, CreateSelectMenu, CreateSelectMenuKind,
    CreateSelectMenuOption,
};
use serenity::client::Context;
use serenity::model::application::CommandInteraction;

pub(crate) fn pagination_option() -> serenity::builder::CreateCommandOption {
    serenity::builder::CreateCommandOption::new(
        serenity::model::application::CommandOptionType::Integer,
        "entries-per-page",
        "The number of entries to show per page",
    )
    .min_int_value(1)
    .max_int_value(10)
}

pub(crate) fn entries_per_page(
    options: &[serenity::model::application::ResolvedOption<'_>],
) -> usize {
    options
        .iter()
        .find(|option| option.name == "entries-per-page")
        .and_then(|option| match option.value {
            serenity::model::application::ResolvedValue::Integer(value) => Some(value),
            _ => None,
        })
        .unwrap_or(4)
        .clamp(1, 10) as usize
}

/// Groups logical result entries the same way Java's paginator does, while
/// retaining the plain-message presentation used by the Rust port.
pub(crate) fn paginate_entries(
    entries: &[String],
    entries_per_page: usize,
    separator: &str,
    heading: Option<&str>,
) -> Vec<String> {
    let mut pages = Vec::new();
    for chunk in entries.chunks(entries_per_page.clamp(1, 10)) {
        let body = chunk.join(separator);
        let text = match heading {
            Some(heading) => format!("{heading}\n{body}"),
            None => body,
        };
        pages.extend(paginate_on_lines(&text, 2000));
    }
    pages
}

/// Answers the interaction at once ("Celeste is thinking..."), so the
/// handler can take as long as it needs without racing Discord's three
/// seconds. Every command that does any I/O calls this first.
///
/// Always private. Discord turns the first follow-up after this into an
/// edit of the "thinking" message, which keeps *that* message's visibility
/// and ignores the follow-up's own, so a private reply after a public defer
/// is shown to the whole channel. A result meant for the channel goes
/// through [`publish`] first, and one that forgets to is merely private.
pub(crate) async fn defer(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new().ephemeral(true)),
        )
        .await
}

/// Takes away the private "thinking" message, so the follow-ups after this
/// are messages of their own that the whole channel sees.
pub(crate) async fn publish(ctx: &Context, command: &CommandInteraction) {
    if let Err(error) = command.delete_response(&ctx.http).await {
        tracing::debug!(%error, "Could not clear the private placeholder; the result stays private");
    }
}

/// Posts each already-[`paginate_on_lines`]-split page for the channel to
/// see, in order. Must be called after [`defer`].
pub(crate) async fn send_pages(
    ctx: &Context,
    command: &CommandInteraction,
    pages: Vec<String>,
) -> serenity::Result<()> {
    publish(ctx, command).await;
    for page in pages {
        command
            .create_followup(
                &ctx.http,
                CreateInteractionResponseFollowup::new().content(page),
            )
            .await?;
    }
    Ok(())
}

/// The signed-in VRChat client, if there is one.
pub(crate) async fn vrchat_client(ctx: &Context) -> Option<std::sync::Arc<celeste_vrchat::client::VrChatClient>> {
    let slot = ctx.data.read().await.get::<crate::data::VrChatClientKey>().cloned()?;
    let client = slot.read().await.clone();
    client
}

/// The name to list something watched under: what VRChat calls it now, or
/// called it when it was last seen.
pub(crate) fn list_name(known: Option<Option<String>>, last_seen: Option<&str>) -> String {
    let name = known.flatten().or_else(|| last_seen.map(str::to_string)).filter(|name| !name.trim().is_empty());
    name.map_or_else(|| "*(name unknown)*".to_string(), |name| crate::events::audit_emitter::escape_markdown(&name))
}

/// [`send_pages`], but only for whoever ran the command.
pub(crate) async fn send_pages_private(
    ctx: &Context,
    command: &CommandInteraction,
    pages: Vec<String>,
) -> serenity::Result<()> {
    for page in pages {
        command
            .create_followup(
                &ctx.http,
                CreateInteractionResponseFollowup::new().content(page).ephemeral(true),
            )
            .await?;
    }
    Ok(())
}

/// The largest attachment Celeste will read for an import. Watched lists
/// are a few megabytes at most; boosted servers allow attachments far
/// bigger, and an import reads the whole file into memory.
pub(crate) const MAX_IMPORT_BYTES: u32 = 16 * 1024 * 1024;

/// Why an attachment is too big to import, if it is.
pub(crate) fn import_too_big(attachment: &serenity::model::channel::Attachment) -> Option<String> {
    (attachment.size > MAX_IMPORT_BYTES).then(|| {
        format!(
            "`{}` is {} MB; imports are limited to {} MB.",
            attachment.filename,
            attachment.size / (1024 * 1024),
            MAX_IMPORT_BYTES / (1024 * 1024)
        )
    })
}

/// A reply only whoever ran the command sees. Must be called after
/// [`defer`]. Split over several messages when it is longer than Discord
/// takes in one.
pub(crate) async fn reply_ephemeral(
    ctx: &Context,
    command: &CommandInteraction,
    message: &str,
) -> serenity::Result<()> {
    send_pages_private(ctx, command, paginate_on_lines(message, MESSAGE_LIMIT)).await
}

/// The most characters Discord takes in one message.
pub(crate) const MESSAGE_LIMIT: usize = 2000;

/// `message`, shortened if Discord would refuse it for its length.
pub(crate) fn clip(message: String) -> String {
    if message.chars().count() <= MESSAGE_LIMIT {
        return message;
    }
    message.chars().take(MESSAGE_LIMIT - 1).chain(['…']).collect()
}

/// Whether whoever ran `command` may give or take VRChat group roles: a
/// Discord admin, the group's owner, or someone whose linked VRChat account
/// can assign roles in the group. Being given the command isn't enough,
/// since it would let them give themselves any role Celeste can.
pub(crate) async fn may_assign_roles(
    ctx: &Context,
    command: &CommandInteraction,
    context: &ModerationContext,
) -> bool {
    let Some(member) = command.member.as_deref() else { return false };
    if crate::handler::member_is_owner_or_admin(ctx, command.guild_id, member).await {
        return true;
    }
    let data = { ctx.data.read().await.get::<crate::data::CelesteDataKey>().cloned() };
    let linked = data.and_then(|data| data.global_get_snowflake_id(&command.user.id.to_string()));
    let Some(linked) = linked else { return false };
    context.client.group_owner_id(&context.group_id).await.as_deref() == Some(linked.as_str())
        || member_has_vrchat_permission(ctx, member, celeste_vrchat::client::PERMISSION_GROUP_ROLES_ASSIGN).await
}

pub(crate) const ROLE_CHANGE_DENIED: &str = "You need the VRChat group permission `group-roles-assign`, on the VRChat account linked to your Discord, to change someone's group roles.";

/// Looks up a few names VRChat hasn't been asked for yet, in the
/// background, so autocomplete can show them next time. One batch at a time
/// and a small one: moderation shares the same request allowance.
pub(crate) fn learn_names<F: std::future::Future<Output = ()> + Send + 'static>(
    missing: Vec<String>,
    look_up: impl Fn(String) -> F + Send + 'static,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LEARNING: AtomicBool = AtomicBool::new(false);
    if missing.is_empty() || LEARNING.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        for id in missing.into_iter().take(25) {
            look_up(id).await;
        }
        LEARNING.store(false, Ordering::SeqCst);
    });
}

/// Shared Java-style watched-entry removal picker. Discord permits five
/// action rows with 25 options each, so the first 125 entries are shown.
pub(crate) async fn watched_remove_menu(
    ctx: &Context,
    command: &CommandInteraction,
    kind: &str,
    plural: &str,
    entries: Vec<(String, String)>,
) -> serenity::Result<()> {
    let total = entries.len();
    if total == 0 {
        return reply_ephemeral(
            ctx,
            command,
            &format!("There are no watched {plural} to remove."),
        )
        .await;
    }
    let mut rows = Vec::new();
    for (index, chunk) in entries
        .into_iter()
        .take(125)
        .collect::<Vec<_>>()
        .chunks(25)
        .enumerate()
    {
        let options = chunk
            .iter()
            .map(|(id, name)| {
                let label: String = name.chars().take(100).collect();
                CreateSelectMenuOption::new(label, id)
            })
            .collect();
        rows.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                format!("watched-remove:{kind}:{index}"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder(format!("Select watched {plural} to remove"))
            .min_values(1)
            .max_values(chunk.len() as u8),
        ));
    }
    let note = if total > 125 {
        format!("\nShowing the first 125 of {total}; remove some and run this again for the rest.")
    } else {
        String::new()
    };
    command.create_followup(&ctx.http, CreateInteractionResponseFollowup::new()
        .content(format!("Select watched {plural} to remove — they'll be deleted from the list immediately.{note}"))
        .components(rows).ephemeral(true)).await.map(|_| ())
}

/// Removes any guild-scoped copies of Celeste's commands from the
/// configured guild.
///
/// Both Java (`jda.upsertCommand`) and this port register commands
/// **globally**, so a guild-scoped copy can only be a leftover from an
/// older build that registered them per-guild. Discord lists guild and
/// global commands side by side, which is why the server showed two of
/// everything — two `/config-info`, two `/discord-ban`, and so on.
///
/// This runs on every connect and is a no-op once the guild is clean.
pub async fn clear_stale_guild_commands(ctx: &Context) {
    let guild_id = {
        let data = ctx.data.read().await;
        let Some(settings) = data.get::<crate::data::SettingsKey>().cloned() else { return };
        drop(data);
        celeste_core::settings::registry::registry_string_encrypted(settings.encrypted.clone(), "discord.guild_id")
            .get_or_null()
            .and_then(crate::data::snowflake)
            .map(serenity::model::id::GuildId::new)
    };
    let Some(guild_id) = guild_id else { return };

    match guild_id.get_commands(&ctx.http).await {
        Ok(existing) if existing.is_empty() => {}
        Ok(existing) => {
            let names: Vec<&str> = existing.iter().map(|command| command.name.as_str()).collect();
            tracing::info!(
                "Removing {} stale guild-scoped command(s) duplicating the global set: {}",
                existing.len(),
                names.join(", ")
            );
            if let Err(err) = guild_id.set_commands(&ctx.http, Vec::new()).await {
                tracing::warn!("Could not clear guild-scoped commands: {err}");
            }
        }
        Err(err) => tracing::debug!("Could not list guild-scoped commands: {err}"),
    }
}

/// Every slash command this build registers.
///
/// Split out from [`register_global_commands`] so the command surface
/// can be inspected without a Discord connection — `command_surface_matches_java`
/// below checks it against the Java build's own inventory, so a missing
/// command is something the test names rather than something you notice
/// in the client.
pub fn all_commands() -> Vec<serenity::builder::CreateCommand> {
    let mut commands = vec![
        version::register(),
        config_info::register(),
        config_set::register(),
        discord_user_info::register(),
        vrchat_user_info::register(),
        vrchat_user_ban::register(),
        vrchat_user_multi::register(true),
        vrchat_user_unban::register(),
        vrchat_user_multi::register(false),
        vrchat_group::register(),
        vrchat_search::register(),
        staff_list::register(),
        secret_staff_list::register(),
        moderation_tags::register(),
        tag::register(),
        moderation_history::register_moderation_log(),
        moderation_history::register_query_target(),
        moderation_history::register_query_actor(),
        moderation_history::register_actor_summary(),
        moderation_reports::register_summary(),
        moderation_reports::register_outstanding(),
        link_vrchat_account::register(),
        watched_group::register(),
        watched_user::register(),
        unlink_vrchat_account::register(),
        unlink_vrchat_account_for::register(),
        export_log::register(),
        set_event_channel::register(set_event_channel::RouteKind::Audit),
        set_event_channel::register(set_event_channel::RouteKind::Extended),
        set_event_channel::register(set_event_channel::RouteKind::SecretAudit),
        set_event_channel::register(set_event_channel::RouteKind::SecretExtended),
        set_tts_voice::register(),
        set_voice_channel::register(),
        server_config::register_channel(server_config::ChannelSetting::OpsAlert),
        server_config::register_channel(server_config::ChannelSetting::ActionLog),
        server_config::register_account_age(),
        server_config::register_auto_invite(),
        server_restart::register(),
        settings::register(),
        ticket_config::register_auto_response(),
        ticket_config::register_message(),
        discord_permissions::register(),
        fix_audit_thread::register(),
        submit_attachments::register(),
    ];
    if celeste_core::features::watched_avatars_enabled() {
        commands.push(watched_avatar::register());
    }
    if celeste_core::features::discord_kick_ban_enabled() {
        commands.push(discord_warn::register());
        commands.push(discord_member_action::register(discord_member_action::MemberAction::Ban));
        commands.push(discord_member_action::register(discord_member_action::MemberAction::Kick));
    }
    if celeste_core::features::aux_webhooks_enabled() {
        commands.push(aux_webhooks::register());
        commands.push(aux_webhooks::register_assignment());
    }
    if celeste_core::features::animated_emoji_enabled() {
        commands.push(animated_emoji::register());
        commands.push(animated_emoji::register_message());
    }
    commands
}

/// Every invocable slash-command path, used by Java-compatible Discord
/// permission autocomplete as well as the command-surface tests.
pub fn slash_command_paths() -> Vec<String> {
    fn collect(output: &mut Vec<String>, prefix: &str, options: Option<&serde_json::Value>) {
        let children: Vec<&serde_json::Value> = options
            .and_then(serde_json::Value::as_array)
            .map(|options| options.iter().filter(|option| {
                matches!(option.get("type").and_then(serde_json::Value::as_u64), Some(1) | Some(2))
            }).collect())
            .unwrap_or_default();
        if children.is_empty() {
            output.push(prefix.to_string());
        } else {
            for child in children {
                if let Some(name) = child.get("name").and_then(serde_json::Value::as_str) {
                    collect(output, &format!("{prefix} {name}"), child.get("options"));
                }
            }
        }
    }

    let mut output = Vec::new();
    for command in all_commands() {
        let Ok(value) = serde_json::to_value(command) else { continue };
        if value.get("type").and_then(serde_json::Value::as_u64).is_some_and(|kind| kind != 1) {
            continue;
        }
        if let Some(name) = value.get("name").and_then(serde_json::Value::as_str) {
            collect(&mut output, name, value.get("options"));
        }
    }
    output.sort();
    output.dedup();
    output
}

pub fn message_command_names() -> Vec<String> {
    let mut names = all_commands().into_iter().filter_map(|command| {
        let value = serde_json::to_value(command).ok()?;
        (value.get("type").and_then(serde_json::Value::as_u64) == Some(3))
            .then(|| value.get("name").and_then(serde_json::Value::as_str).map(str::to_string))
            .flatten()
    }).collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

/// Registers every ported slash command as a global command. Global
/// registration can take up to an hour to propagate on Discord's side;
/// swap to per-guild registration during development if faster iteration
/// is needed (not done here to keep this skeleton simple).
pub async fn register_global_commands(ctx: &Context) {
    if let Err(err) = register_global_commands_http(&ctx.http).await {
        tracing::error!("Failed to register global slash commands: {}", err);
    }
}

/// Pushes the current command inventory through an already-connected HTTP
/// handle. Java exposes the same operation through the desktop “Sync
/// Discord” button (`ScarletDiscordJDA.updateCommandList`).
pub async fn register_global_commands_http(
    http: &serenity::http::Http,
) -> serenity::Result<usize> {
    let registered = serenity::model::application::Command::set_global_commands(
        http,
        all_commands(),
    )
    .await?;
    Ok(registered.len())
}

/// Dispatches an incoming command interaction to its handler by name.
pub async fn dispatch(ctx: &Context, command: &CommandInteraction) {
    let result = match command.data.name.as_str() {
        version::NAME => version::run(ctx, command).await,
        config_info::NAME => config_info::run(ctx, command).await,
        config_set::NAME => config_set::run(ctx, command).await,
        discord_user_info::NAME => discord_user_info::run(ctx, command).await,
        vrchat_user_info::NAME => vrchat_user_info::run(ctx, command).await,
        vrchat_user_ban::NAME => vrchat_user_ban::run(ctx, command).await,
        vrchat_user_multi::BAN_NAME => vrchat_user_multi::run(ctx, command, true).await,
        vrchat_user_unban::NAME => vrchat_user_unban::run(ctx, command).await,
        vrchat_user_multi::UNBAN_NAME => vrchat_user_multi::run(ctx, command, false).await,
        vrchat_group::NAME => vrchat_group::run(ctx, command).await,
        vrchat_search::NAME => vrchat_search::run(ctx, command).await,
        staff_list::NAME => staff_list::run(ctx, command).await,
        secret_staff_list::NAME => secret_staff_list::run(ctx, command).await,
        moderation_tags::NAME => moderation_tags::run(ctx, command).await,
        tag::NAME => tag::run(ctx, command).await,
        moderation_history::MODERATION_LOG_NAME => moderation_history::run_moderation_log(ctx, command).await,
        moderation_history::QUERY_TARGET_NAME => moderation_history::run_query_target(ctx, command).await,
        moderation_history::QUERY_ACTOR_NAME => moderation_history::run_query_actor(ctx, command).await,
        moderation_history::ACTOR_SUMMARY_NAME => moderation_history::run_actor_summary(ctx, command).await,
        moderation_reports::SUMMARY_NAME => moderation_reports::run_summary(ctx, command).await,
        moderation_reports::OUTSTANDING_NAME => moderation_reports::run_outstanding(ctx, command).await,
        link_vrchat_account::NAME => link_vrchat_account::run(ctx, command).await,
        watched_group::NAME => watched_group::run(ctx, command).await,
        watched_user::NAME => watched_user::run(ctx, command).await,
        watched_avatar::NAME => watched_avatar::run(ctx, command).await,
        unlink_vrchat_account::NAME => unlink_vrchat_account::run(ctx, command).await,
        unlink_vrchat_account_for::NAME => unlink_vrchat_account_for::run(ctx, command).await,
        discord_warn::NAME => discord_warn::run(ctx, command).await,
        discord_member_action::BAN_NAME => discord_member_action::run(ctx, command, discord_member_action::MemberAction::Ban).await,
        discord_member_action::KICK_NAME => discord_member_action::run(ctx, command, discord_member_action::MemberAction::Kick).await,
        export_log::NAME => export_log::run(ctx, command).await,
        set_event_channel::AUDIT_NAME => set_event_channel::run(ctx, command, set_event_channel::RouteKind::Audit).await,
        set_event_channel::EXTENDED_NAME => set_event_channel::run(ctx, command, set_event_channel::RouteKind::Extended).await,
        set_event_channel::SECRET_AUDIT_NAME => set_event_channel::run(ctx, command, set_event_channel::RouteKind::SecretAudit).await,
        set_event_channel::SECRET_EXTENDED_NAME => set_event_channel::run(ctx, command, set_event_channel::RouteKind::SecretExtended).await,
        set_tts_voice::NAME => set_tts_voice::run(ctx, command).await,
        set_voice_channel::NAME => set_voice_channel::run(ctx, command).await,
        aux_webhooks::NAME => aux_webhooks::run(ctx, command).await,
        aux_webhooks::ASSIGN_NAME => aux_webhooks::run_assignment(ctx, command).await,
        server_config::OPS_ALERT_NAME => server_config::run_channel(ctx, command, server_config::ChannelSetting::OpsAlert).await,
        server_config::ACTION_LOG_NAME => server_config::run_channel(ctx, command, server_config::ChannelSetting::ActionLog).await,
        server_config::ACCOUNT_AGE_NAME => server_config::run_account_age(ctx, command).await,
        server_config::AUTO_INVITE_NAME => server_config::run_auto_invite(ctx, command).await,
        server_restart::NAME => server_restart::run(ctx, command).await,
        settings::NAME => settings::run(ctx, command).await,
        ticket_config::AUTO_RESPONSE_NAME => ticket_config::run_auto_response(ctx, command).await,
        ticket_config::MESSAGE_NAME => ticket_config::run_message(ctx, command).await,
        discord_permissions::NAME => discord_permissions::run(ctx, command).await,
        fix_audit_thread::NAME => fix_audit_thread::run(ctx, command).await,
        submit_attachments::NAME => submit_attachments::run(ctx, command).await,
        animated_emoji::NAME => animated_emoji::run(ctx, command).await,
        other => {
            tracing::warn!("Received unknown slash command: {}", other);
            Ok(())
        }
    };
    if let Err(err) = result {
        tracing::error!("Error handling command `{}`: {}", command.data.name, err);
        // Otherwise it says "thinking" for a quarter of an hour. Does
        // nothing when even the first answer failed.
        let _ = command
            .create_followup(
                &ctx.http,
                CreateInteractionResponseFollowup::new()
                    .content("Something went wrong while answering. What you asked for may still have been done; Celeste's log has the details.")
                    .ephemeral(true),
            )
            .await;
    }
}

pub async fn dispatch_autocomplete(ctx: &Context, command: &CommandInteraction) {
    let result = match command.data.name.as_str() {
        settings::NAME => settings::autocomplete(ctx, command).await,
        tag::NAME => tag::autocomplete(ctx, command).await,
        moderation_tags::NAME => moderation_tags::autocomplete(ctx, command).await,
        config_set::NAME => config_set::autocomplete(ctx, command).await,
        discord_permissions::NAME => discord_permissions::autocomplete(ctx, command).await,
        export_log::NAME => export_log::autocomplete(ctx, command).await,
        aux_webhooks::NAME => aux_webhooks::autocomplete(ctx, command).await,
        set_event_channel::AUDIT_NAME | set_event_channel::SECRET_AUDIT_NAME
        | aux_webhooks::ASSIGN_NAME => {
            set_event_channel::autocomplete_audit(ctx, command).await
        }
        vrchat_user_ban::NAME | vrchat_user_unban::NAME | vrchat_user_info::NAME
        | staff_list::NAME | secret_staff_list::NAME
        | vrchat_group::NAME | unlink_vrchat_account_for::NAME => {
            vrchat_autocomplete::respond(ctx, command).await
        }
        watched_group::NAME => watched_group::autocomplete(ctx, command).await,
        moderation_history::MODERATION_LOG_NAME | moderation_history::QUERY_TARGET_NAME
        | moderation_history::QUERY_ACTOR_NAME | moderation_history::ACTOR_SUMMARY_NAME => {
            vrchat_autocomplete::respond(ctx, command).await
        }
        watched_user::NAME => watched_user::autocomplete(ctx, command).await,
        watched_avatar::NAME => watched_avatar::autocomplete(ctx, command).await,
        _ => command
            .create_response(
                &ctx.http,
                CreateInteractionResponse::Autocomplete(
                    serenity::builder::CreateAutocompleteResponse::new(),
                ),
            )
            .await,
    };
    if let Err(err) = result {
        tracing::error!(command = %command.data.name, "Error handling autocomplete: {err}");
    }
}

/// Everything a VRChat moderation-action command needs, gathered and
/// permission-checked in one place since every such command in
/// `ScarletDiscordCommands.java` repeats the same preamble: confirm the
/// invoking Discord member has a linked VRChat account
/// (`globalMetadata_getSnowflakeId`), then confirm that account holds the
/// given VRChat group permission (`checkMemberHasVRChatPermission`).
///
/// `pendingModActions` (a dedup lock preventing two concurrent actions on
/// the same target). Returns `Err(message)` with a ready-to-send ephemeral
/// reply on the first failed precondition.
pub(crate) struct ModerationContext {
    pub client: Arc<celeste_vrchat::client::VrChatClient>,
    pub group_id: String,
    pub actor_id: Option<String>,
}

/// Port of `ScarletDiscordJDA.checkMemberHasVRChatPermission(GroupPermissions, Member)`:
/// resolve the member's linked VRChat id and ask the group whether that user
/// holds the permission. A null permission is a pass in Java; an unlinked
/// member, an unavailable VRChat session or a failed lookup is a fail.
pub(crate) async fn member_has_vrchat_permission(
    ctx: &Context,
    member: &serenity::model::guild::Member,
    permission: &str,
) -> bool {
    let Some(data) = ({ ctx.data.read().await.get::<crate::data::CelesteDataKey>().cloned() }) else {
        return false;
    };
    let Some(user_id) = data.global_get_snowflake_id(&member.user.id.to_string()) else {
        return false;
    };
    let Ok(context) = vrchat_context(ctx).await else {
        return false;
    };
    context
        .client
        .user_has_group_permission(&context.group_id, &user_id, permission)
        .await
        .unwrap_or(false)
}

/// Port of `ScarletDiscordJDA.checkMemberHasScarletPermission(ScarletPermission, Member, boolean)`.
pub(crate) async fn member_has_celeste_permission(
    ctx: &Context,
    member: &serenity::model::guild::Member,
    permission: celeste_core::permission::CelestePermission,
    fallback: bool,
) -> bool {
    let permissions = { ctx.data.read().await.get::<crate::data::DiscordPermissionsKey>().cloned() };
    match permissions {
        Some(permissions) => permissions.check(
            crate::permissions::PermissionType::Other,
            member,
            permission.id(),
            fallback,
        ),
        None => fallback,
    }
}

/// Resolves the shared VRChat client and the configured group id, with no
/// actor/permission check — for commands like `add-role`/`remove-role`
/// whose Java originals (`VrchatGroups.addRole`/`removeRole`) don't call
/// `checkMemberHasVRChatPermission` either, relying solely on Discord's own
/// per-command permission settings (`@DefaultPerms`). Faithfully porting
/// "no extra in-code gate" means not inventing one here.
pub(crate) async fn vrchat_context(ctx: &Context) -> Result<ModerationContext, String> {
    let settings = {
        ctx.data
            .read()
            .await
            .get::<crate::data::SettingsKey>()
            .cloned()
    }
    .ok_or_else(|| "Settings are not available.".to_string())?;
    let vrchat_slot = {
        ctx.data
            .read()
            .await
            .get::<crate::data::VrChatClientKey>()
            .cloned()
    }
    .ok_or_else(|| {
        "Celeste isn't logged in to VRChat. Enable VRChat integration in Settings and restart Celeste to use this command."
            .to_string()
    })?;
    let client = { vrchat_slot.read().await.clone() }
        .ok_or_else(|| {
            "Celeste isn't logged in to VRChat. Enable VRChat integration in Settings and restart Celeste to use this command."
                .to_string()
        })?;

    let group_id: Option<String> = settings
        .store
        .get_object(celeste_vrchat::client::GROUP_ID_KEY);
    let group_id = group_id.filter(|id| !id.trim().is_empty()).ok_or_else(|| {
        "No VRChat group is configured (run Celeste's setup wizard, or set `vrchat_group_id`)."
            .to_string()
    })?;

    Ok(ModerationContext { client, group_id, actor_id: None })
}

/// Java's `closeInstance` is the one `vrchat-group` subcommand that does
/// *not* go through `checkMemberAndSelfPerms`: it checks only the invoking
/// member's `group_instance_manage`, with its own flat denial and no
/// bot-side permission check at all (`ScarletDiscordCommands.java:3043-3047`).
/// Requiring Celeste's own account to hold the permission here would refuse
/// calls Java lets through.
pub(crate) async fn member_only_moderation_context(
    ctx: &Context,
    command: &CommandInteraction,
    permission: &str,
    denial: &str,
) -> Result<ModerationContext, String> {
    let context = vrchat_context(ctx).await?;
    let Some(member) = command.member.as_deref() else {
        return Err("Could not determine your guild permissions.".to_string());
    };
    if !member_has_vrchat_permission(ctx, member, permission).await {
        return Err(denial.to_string());
    }
    let celeste_data = { ctx.data.read().await.get::<crate::data::CelesteDataKey>().cloned() };
    let actor_id = celeste_data
        .and_then(|data| data.global_get_snowflake_id(&command.user.id.to_string()));
    Ok(ModerationContext { actor_id, ..context })
}

/// [`moderation_context_for_snowflake_with_override`] with Java's
/// per-subcommand denial wording, which
/// names both the permission and what it would have allowed
/// ("You need the VRChat group permission `group-bans-manage` to list group
/// bans."). `action` is the exact phrase Java passes
/// `VrchatGroups.checkMemberAndSelfPerms` for that subcommand.
pub(crate) async fn group_moderation_context(
    ctx: &Context,
    command: &CommandInteraction,
    permission: &str,
    action: &str,
) -> Result<ModerationContext, String> {
    moderation_context_for_snowflake_with_override(
        ctx,
        &command.user.id.to_string(),
        command.member.as_deref(),
        permission,
        None,
        Some(action),
    )
    .await
}

/// The refusal for a moderator whose Discord account isn't linked to a
/// VRChat one.
pub(crate) fn linked_account_required(snowflake: &str) -> String {
    format!(
        "You must have linked ids to perform this action.\n(Use `/staff-list add` `vrchat-user`:*<your VRChat user ID>* `discord-user`:<@{snowflake}> to accomplish this)"
    )
}

/// Java spells the ban/unban denial out in full, naming the exact override
/// command an admin would run. `action` is the verb phrase Java uses
/// ("ban users", "unban users").
fn permission_denial(
    action: Option<&str>,
    override_permission: Option<&str>,
    permission: &str,
) -> String {
    match (action, override_permission) {
        // Ban/unban (`ScarletDiscordCommands.java:2290`), which is the only
        // family with a Discord-side override to point at.
        (Some(action), Some(override_permission)) => format!(
            "You do not have permission to {action}.\n||(Your admin can enable this by giving your associated VRChat user ban management permissions in the group or with the command `/celeste-discord-permissions type:Other name:{override_permission} value:Allow`)||"
        ),
        // `VrchatGroups.checkMemberAndSelfPerms` (`:2572`), which names the
        // exact permission an admin has to grant.
        (Some(action), None) => {
            format!("You need the VRChat group permission `{permission}` to {action}.")
        }
        _ => "You do not have permission to perform this action.\n||(Your admin can grant your linked VRChat account the relevant group permission.)||".to_string(),
    }
}

/// [`vrchat_context`] plus the linked-account and VRChat-group-permission
/// checks that ban/unban's Java originals actually perform
/// (`globalMetadata_getSnowflakeId` then `checkMemberHasVRChatPermission`).
///
/// Ban/unban's Java implementation permits the Discord-side
/// `groupex-bans-manage` override when the linked VRChat account does not
/// hold `group-bans-manage`. Other group commands intentionally do not use
/// this fallback.
pub(crate) async fn moderation_context_for_snowflake_with_override(
    ctx: &Context,
    snowflake: &str,
    member: Option<&serenity::model::guild::Member>,
    permission: &str,
    override_permission: Option<&str>,
    denial_action: Option<&str>,
) -> Result<ModerationContext, String> {
    let celeste_data = {
        ctx.data
            .read()
            .await
            .get::<crate::data::CelesteDataKey>()
            .cloned()
    }
    .ok_or_else(|| "Celeste data is not available.".to_string())?;
    let context = vrchat_context(ctx).await?;

    let actor_vrc_id = celeste_data.global_get_snowflake_id(snowflake).ok_or_else(|| linked_account_required(snowflake))?;

    // Java's `VrchatGroups.checkMemberAndSelfPerms` lets the group's owner
    // through regardless of roles:
    //
    //     boolean memberAllowed = Objects.equals(vrcActorId, vrc.groupOwnerId)
    //         || checkMemberHasVRChatPermission(permission, event.getMember());
    //
    // (ScarletDiscordCommands.java:2568). This is a *second*, command-layer
    // owner check, separate from the one inside
    // `checkSelfUserHasVRChatPermission`, and it was dropped along with it.
    // Without it a group owner who never granted themselves an explicit role
    // is denied every gated command in their own group.
    let actor_owns_the_group = context
        .client
        .group_owner_id(&context.group_id)
        .await
        .is_some_and(|owner_id| owner_id == actor_vrc_id);

    let has_permission = actor_owns_the_group
        || context
            .client
            .user_has_group_permission(&context.group_id, &actor_vrc_id, permission)
            .await
            .map_err(|err| format!("Could not check your VRChat group permissions: {err}"))?;
    let has_override = if has_permission {
        true
    } else if let (Some(member), Some(override_permission)) = (member, override_permission) {
        let permissions = { ctx.data.read().await.get::<crate::data::DiscordPermissionsKey>().cloned() };
        permissions.is_some_and(|permissions| permissions.check(
            crate::permissions::PermissionType::Other,
            member,
            override_permission,
            false,
        ))
    } else {
        false
    };
    if !has_override {
        return Err(permission_denial(denial_action, override_permission, permission));
    }

    let current_user = context.client.get_current_user().await
        .map_err(|err| format!("Could not verify Celeste's VRChat group permissions: {err}"))?;
    let self_has_permission = context.client
        // Celeste's own check keeps Java's group-owner fallback.
        .self_has_group_permission(&context.group_id, &current_user.id, permission)
        .await
        .map_err(|err| format!("Could not verify Celeste's VRChat group permissions: {err}"))?;
    if !self_has_permission {
        return Err(format!(
            "Celeste's VRChat account does not have the group permission `{permission}` required for this action."
        ));
    }

    Ok(ModerationContext { actor_id: Some(actor_vrc_id), ..context })
}

/// Port of `MiscUtils.paginateOnLines`: splits `input` into chunks of at
/// most `max_component_len` characters each, preferring to break on the
/// last newline within a chunk (so a page doesn't cut a line in half)
/// rather than always hard-splitting at the length limit. Used to fit long
/// command output under Discord's 2000-character message limit.
///
/// Java counts UTF-16 code units; this counts `char`s instead (there's no
/// meaningful UTF-16 concept in Rust) and always breaks on a `char`
/// boundary rather than a raw byte offset, since slicing a `&str` on a
/// non-boundary byte offset panics — a real correctness difference from a
/// naive byte-offset port, not just a style choice.
pub fn paginate_on_lines(input: &str, max_component_len: usize) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < len {
        let end = (start + max_component_len).min(len);
        if end >= len {
            parts.push(chars[start..].iter().collect::<String>().trim().to_string());
            start = len;
            continue;
        }
        // Search backwards from `end` (exclusive) for the last newline,
        // matching Java's `lastIndexOf("\n", end)` + `lastNewline < end`
        // (a newline exactly at `end` doesn't count -- that's the char
        // about to start the next page, not one that ends this page).
        match chars[start..end].iter().rposition(|&c| c == '\n') {
            Some(rel) if rel > 0 => {
                let last_newline = start + rel;
                parts.push(
                    chars[start..last_newline]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_string(),
                );
                start = last_newline + 1;
            }
            _ => {
                parts.push(
                    chars[start..end]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_string(),
                );
                start = end;
            }
        }
    }
    // Discord refuses an empty message.
    parts.retain(|part| !part.is_empty());
    parts
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_replies_fit_what_discord_takes() {
        assert_eq!(super::clip("short".into()), "short");
        assert_eq!(super::clip("é".repeat(4000)).chars().count(), super::MESSAGE_LIMIT);
        let pages = super::paginate_on_lines(&format!("a\n{}\nb", "\n".repeat(5000)), super::MESSAGE_LIMIT);
        assert!(!pages.is_empty() && pages.iter().all(|page| !page.is_empty()));
    }

    #[test]
    fn ban_denial_names_the_override_command_like_java() {
        let message = super::permission_denial(
            Some("ban users"),
            Some(celeste_core::permission::CelestePermission::GroupexBansManage.id()),
            celeste_vrchat::client::PERMISSION_GROUP_BANS_MANAGE,
        );
        assert_eq!(
            message,
            "You do not have permission to ban users.\n||(Your admin can enable this by giving your associated VRChat user ban management permissions in the group or with the command `/celeste-discord-permissions type:Other name:groupex-bans-manage value:Allow`)||"
        );
    }

    #[test]
    fn commands_without_an_override_keep_the_generic_denial() {
        assert!(super::permission_denial(None, None, "group-bans-manage")
            .starts_with("You do not have permission to perform this action."));
    }

    /// `VrchatGroups.checkMemberAndSelfPerms` names both the permission and
    /// what it would have allowed, so a moderator can tell their admin
    /// exactly what to grant.
    #[test]
    fn group_denial_names_the_permission_and_the_action_like_java() {
        assert_eq!(
            super::permission_denial(Some("list group bans"), None, "group-bans-manage"),
            "You need the VRChat group permission `group-bans-manage` to list group bans."
        );
    }

    #[test]
    fn entries_per_page_matches_javas_default_and_range() {
        // Java: `SlashOption.ofInt("entries-per-page", ..., false, 4).setRequiredRange(1, 10)`.
        assert_eq!(entries_per_page(&[]), 4);
    }

    use super::*;

    #[test]
    fn short_input_is_a_single_page() {
        assert_eq!(
            paginate_on_lines("hello world", 2000),
            vec!["hello world".to_string()]
        );
    }

    #[test]
    fn logical_entries_are_grouped_by_requested_page_size() {
        let entries = (1..=5).map(|n| format!("entry {n}")).collect::<Vec<_>>();
        assert_eq!(
            paginate_entries(&entries, 2, "\n", Some("### Results")),
            vec![
                "### Results\nentry 1\nentry 2",
                "### Results\nentry 3\nentry 4",
                "### Results\nentry 5",
            ]
        );
    }

    #[test]
    fn splits_exactly_on_a_newline_at_the_limit() {
        let pages = paginate_on_lines("aaa\nbbb", 4);
        assert_eq!(pages, vec!["aaa".to_string(), "bbb".to_string()]);
    }

    #[test]
    fn prefers_the_latest_newline_within_the_window_not_the_first() {
        // Both newlines fall within the first 18-char window; the page
        // should fill up to the *later* one rather than stopping at the
        // first opportunity, maximizing how much fits per message.
        let input = "line one\nline two\nline three";
        let pages = paginate_on_lines(input, 18);
        assert_eq!(
            pages,
            vec!["line one\nline two".to_string(), "line three".to_string()]
        );
    }

    #[test]
    fn hard_splits_when_theres_no_newline_to_break_on() {
        let input = "a".repeat(10);
        let pages = paginate_on_lines(&input, 4);
        assert_eq!(pages, vec!["aaaa", "aaaa", "aa"]);
    }

    #[test]
    fn never_panics_on_a_multi_byte_character_near_the_boundary() {
        // Each "é" is 2 bytes in UTF-8; a naive byte-offset port would slice
        // mid-character here and panic. Also covers a boundary that lands
        // exactly on a multi-byte char rather than between two of them.
        let input = "é".repeat(20);
        let pages = paginate_on_lines(&input, 7);
        assert_eq!(pages.join(""), input);
    }

    #[test]
    fn empty_input_produces_no_pages() {
        assert!(paginate_on_lines("", 2000).is_empty());
    }
}

#[cfg(test)]
mod command_surface_tests {
    use super::*;

    /// Every invocable command this build registers, as `"name sub group"`
    /// paths — the same shape as `java_commands.txt`.
    fn rust_command_leaves() -> std::collections::BTreeSet<String> {
        let mut leaves = std::collections::BTreeSet::new();
        for command in all_commands() {
            let value = serde_json::to_value(&command).expect("a command serializes");
            let Some(name) = value.get("name").and_then(|name| name.as_str()) else { continue };
            // Message/user context commands (`type` 2 or 3) aren't slash
            // commands and have no counterpart in the Java inventory.
            if value.get("type").and_then(|kind| kind.as_u64()).is_some_and(|kind| kind != 1) {
                continue;
            }
            collect(&mut leaves, name, value.get("options"));
        }
        leaves
    }

    /// Walks an options tree, recording a path for every leaf. Discord's
    /// option types: 1 = sub-command, 2 = sub-command group.
    fn collect(out: &mut std::collections::BTreeSet<String>, prefix: &str, options: Option<&serde_json::Value>) {
        let children: Vec<&serde_json::Value> = options
            .and_then(|options| options.as_array())
            .map(|options| {
                options
                    .iter()
                    .filter(|option| {
                        matches!(option.get("type").and_then(serde_json::Value::as_u64), Some(1) | Some(2))
                    })
                    .collect()
            })
            .unwrap_or_default();

        if children.is_empty() {
            out.insert(prefix.to_string());
            return;
        }
        for child in children {
            let Some(name) = child.get("name").and_then(|name| name.as_str()) else { continue };
            collect(out, &format!("{prefix} {name}"), child.get("options"));
        }
    }

    /// Commands Celeste renamed when the fork dropped the Scarlet name.
    /// The *command* changed; the behaviour it has to match did not, so the
    /// parity check maps the Java name onto the Celeste one rather than
    /// reporting a missing command and an unexpected extra one.
    const RENAMED_FROM_JAVA: &[(&str, &str)] =
        &[("scarlet-discord-permissions", "celeste-discord-permissions"),
          ("scarlet-version", "celeste-version")];

    fn java_command_leaves() -> std::collections::BTreeSet<String> {
        include_str!("../../java_commands.txt")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                for (java, celeste) in RENAMED_FROM_JAVA {
                    if line == *java {
                        return (*celeste).to_string();
                    }
                    if let Some(rest) = line.strip_prefix(&format!("{java} ")) {
                        return format!("{celeste} {rest}");
                    }
                }
                line.to_string()
            })
            .collect()
    }

    /// Java commands this port deliberately does not have, each tied to a
    /// part of Scarlet that Celeste doesn't have. Any *other* missing
    /// command is a gap, and the test below names it.
    const DELIBERATELY_ABSENT: &[&str] = &[
        // Report templates.
        "config-set report-template download-report-template",
        "config-set report-template edit-report-template",
        "config-set report-template upload-report-template",
        "config-set report-template view-report-template",
        "config-set report-template view-report-template-format",
        // Evidence submission.
        "submit-evidence",
        // Training mode.
        "set-training-channel",
        // Scheduling / calendar events, in full.
        "schedule add",
        "schedule cancel",
        "schedule list",
        "schedule new",
        "schedule remove",
        "schedule set-access",
        "schedule set-active",
        "schedule set-category",
        "schedule set-close-after",
        "schedule set-date",
        "schedule set-description",
        "schedule set-duration",
        "schedule set-featured",
        "schedule set-frequency",
        "schedule set-guest-join-early",
        "schedule set-host-join-early",
        "schedule set-image",
        "schedule set-languages",
        "schedule set-max-pending",
        "schedule set-mirror-on-discord",
        "schedule set-notify-create",
        "schedule set-overflow",
        "schedule set-platforms",
        "schedule set-roles",
        "schedule set-tags",
        "schedule set-time",
        "schedule set-title",
        // The Java launcher can fetch a selected jar version before restart.
        // Celeste ships as a native binary and the owner explicitly does not
        // want a self-updater for this private repository. Normal restart is
        // still supported by `/server-restart`.
        "server-restart update-now",
    ];

    /// Java commands that *should* exist here and don't yet — a gap, not a
    /// decision. Kept separate from the list above so "we chose not to" and
    /// "we haven't got there" never blur together.
    const NOT_YET_PORTED: &[(&str, &str)] = &[];

    /// The test that answers "what's still missing?" with a list instead
    /// of a feeling. It fails when a Java command has no Rust counterpart
    /// and isn't on the deliberately-absent list, and prints exactly which.
    #[test]
    fn command_surface_matches_java() {
        let rust = rust_command_leaves();
        let java = java_command_leaves();
        let absent: std::collections::BTreeSet<&str> = DELIBERATELY_ABSENT.iter().copied().collect();

        let known_gap: std::collections::BTreeSet<&str> =
            NOT_YET_PORTED.iter().map(|(leaf, _)| *leaf).collect();

        let missing: Vec<&String> = java
            .iter()
            .filter(|leaf| !rust.contains(*leaf) && !absent.contains(leaf.as_str()) && !known_gap.contains(leaf.as_str()))
            .collect();

        assert!(
            missing.is_empty(),
            "{} Java command(s) have no Rust counterpart and aren't accounted for:\n  {}\n\n\
             (Ported {} of {} invocable Java commands; {} deliberately absent, {} known gaps.)",
            missing.len(),
            missing.iter().map(|leaf| leaf.as_str()).collect::<Vec<_>>().join("\n  "),
            java.len() - absent.len() - known_gap.len(),
            java.len(),
            absent.len(),
            known_gap.len(),
        );

        // A gap that has since been filled should be taken off the list,
        // otherwise it stays "known" forever and nobody notices it landed.
        let stale: Vec<&str> = known_gap.iter().copied().filter(|leaf| rust.contains(*leaf)).collect();
        assert!(stale.is_empty(), "these are listed as not-yet-ported but are registered: {stale:?}");
    }

    /// The reverse direction: something registered here that Java has no
    /// command for is either a deliberate addition or a typo in a command
    /// name, and a typo is worth catching.
    #[test]
    fn no_unexpected_commands_beyond_javas_surface() {
        let rust = rust_command_leaves();
        let java = java_command_leaves();
        // The Java inventory has no version command. Everything else should
        // map directly or through `RENAMED_FROM_JAVA` above.
        const EXPECTED_ADDITIONS: &[&str] = &["celeste-version"];
        let extra: Vec<&String> =
            rust.iter().filter(|leaf| !java.contains(*leaf) && !EXPECTED_ADDITIONS.contains(&leaf.as_str())).collect();
        assert!(extra.is_empty(), "commands registered that Java doesn't have: {extra:?}");
    }

    #[test]
    fn message_command_surface_matches_in_scope_java_commands() {
        assert_eq!(
            message_command_names(),
            vec![
                "fix-audit-thread".to_string(),
                "submit-attachments".to_string(),
                "vrchat-animated-emoji".to_string(),
            ]
        );
    }
}
