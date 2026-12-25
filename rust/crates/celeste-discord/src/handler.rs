//! Port of `ScarletDiscordJDA.JDAEvents` (the JDA `ListenerAdapter` wired up
//! in the constructor): connection lifecycle, slash-command dispatch, and
//! the gateway events Celeste reacts to. The per-event bodies live in
//! `crate::events`.

use serenity::async_trait;
use serenity::builder::{
    CreateAutocompleteResponse, CreateInteractionResponse, CreateInteractionResponseMessage,
};
use serenity::client::{Context, EventHandler};
use serenity::gateway::ChunkGuildFilter;
use serenity::model::application::{CommandInteraction, CommandType, Interaction, ResolvedValue};
use serenity::model::channel::{GuildChannel, Message};
use serenity::model::event::GuildMemberUpdateEvent;
use serenity::model::gateway::Ready;
use serenity::model::guild::{Guild, Member};
use serenity::model::id::{ChannelId, GuildId};

use crate::commands;

pub struct Handler;

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        tracing::info!(
            "Connected to Discord as {} ({})",
            ready.user.name,
            ready.user.id
        );
        let health = {
            ctx.data
                .read()
                .await
                .get::<crate::data::OpsHealthReporterKey>()
                .cloned()
        };
        if let Some(health) = health {
            health.discord_ready(ctx.http.clone()).await;
        }
        commands::register_global_commands(&ctx).await;
        commands::clear_stale_guild_commands(&ctx).await;
        reconnect_voice_channel(&ctx).await;
    }

    /// Port of `JDAEvents.onChannelCreate`. A new Ticket Tool channel is
    /// what triggers the age-verification auto-response.
    async fn channel_create(&self, ctx: Context, channel: GuildChannel) {
        crate::events::ticket::on_channel_create(&ctx, &channel).await;
    }

    /// Port of `JDAEvents.onMessageReceived`.
    async fn message(&self, ctx: Context, message: Message) {
        crate::events::ticket::on_message(&ctx, &message).await;
    }

    /// Asks for everybody in the server. Discord sends almost nobody by
    /// itself, and somebody being given a role only shows next to the roles
    /// they had before.
    async fn guild_create(&self, ctx: Context, guild: Guild, _is_new: Option<bool>) {
        if configured_guild(&ctx, Some(guild.id)).await {
            ctx.shard.chunk_guild(guild.id, None, false, ChunkGuildFilter::None, None);
        }
    }

    async fn guild_member_addition(&self, ctx: Context, member: Member) {
        crate::events::members::on_join(&ctx, &member).await;
    }

    async fn guild_member_update(
        &self,
        ctx: Context,
        before: Option<Member>,
        _after: Option<Member>,
        event: GuildMemberUpdateEvent,
    ) {
        crate::events::members::on_update(&ctx, before.as_ref(), &event).await;
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        match interaction {
            Interaction::Command(command) => {
                if command_permitted(&ctx, &command).await {
                    commands::dispatch(&ctx, &command).await
                } else {
                    deny_command(&ctx, &command).await;
                }
            }
            Interaction::Autocomplete(command) => {
                if command_permitted(&ctx, &command).await {
                    commands::dispatch_autocomplete(&ctx, &command).await
                } else if let Err(error) = command
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Autocomplete(CreateAutocompleteResponse::new()),
                    )
                    .await
                {
                    tracing::debug!(%error, "Could not reject unauthorized autocomplete");
                }
            }
            Interaction::Component(component) => {
                let permission_type = match &component.data.kind {
                    serenity::model::application::ComponentInteractionDataKind::Button => {
                        crate::permissions::PermissionType::ButtonPress
                    }
                    serenity::model::application::ComponentInteractionDataKind::StringSelect {
                        ..
                    } => crate::permissions::PermissionType::StringSelect,
                    _ => crate::permissions::PermissionType::EntitySelect,
                };
                let denial = if interaction_permitted(
                    &ctx,
                    component.guild_id,
                    component.member.as_ref(),
                    permission_type,
                    crate::permissions::operation(&component.data.custom_id),
                )
                .await
                {
                    let denial = owning_command_denial(
                        &ctx,
                        component.guild_id,
                        component.member.as_ref(),
                        &component.data.custom_id,
                    )
                    .await;
                    if denial.is_none() {
                        return crate::interactions::dispatch_component(&ctx, &component).await;
                    }
                    denial
                } else {
                    Some(permission_denied().to_string())
                };
                let Some(denial) = denial else { return };
                let refusal = CreateInteractionResponseMessage::new().content(denial).ephemeral(true);
                if let Err(error) = component.create_response(&ctx.http, CreateInteractionResponse::Message(refusal)).await {
                    tracing::debug!(%error, "Could not reject unauthorized component interaction");
                }
            }
            Interaction::Modal(modal) => {
                let denial = if interaction_permitted(
                    &ctx,
                    modal.guild_id,
                    modal.member.as_ref(),
                    crate::permissions::PermissionType::ModalSubmit,
                    crate::permissions::operation(&modal.data.custom_id),
                )
                .await
                {
                    let denial = owning_command_denial(
                        &ctx,
                        modal.guild_id,
                        modal.member.as_ref(),
                        &modal.data.custom_id,
                    )
                    .await;
                    if denial.is_none() {
                        return crate::interactions::dispatch_modal(&ctx, &modal).await;
                    }
                    denial
                } else {
                    Some(permission_denied().to_string())
                };
                let Some(denial) = denial else { return };
                let refusal = CreateInteractionResponseMessage::new().content(denial).ephemeral(true);
                if let Err(error) = modal.create_response(&ctx.http, CreateInteractionResponse::Message(refusal)).await {
                    tracing::debug!(%error, "Could not reject unauthorized modal interaction");
                }
            }
            _ => {}
        }
    }
}

fn permission_denied() -> &'static str {
    "You do not have permission to perform this action.\n(Have your admin use `/celeste-discord-permissions` to assign permissions)"
}

pub(crate) async fn configured_guild(ctx: &Context, guild_id: Option<GuildId>) -> bool {
    let configured = {
        let data = ctx.data.read().await;
        data.get::<crate::data::SettingsKey>().zip(data.get::<crate::data::DiscordConfigKey>())
            .and_then(|(settings, config)| crate::data::configured_guild_id(settings, config))
    };
    match (configured, guild_id) {
        (Some(configured), Some(actual)) => configured == actual.get(),
        _ => false,
    }
}

async fn interaction_permitted(
    ctx: &Context,
    guild_id: Option<GuildId>,
    member: Option<&Member>,
    kind: crate::permissions::PermissionType,
    operation: &str,
) -> bool {
    if !configured_guild(ctx, guild_id).await {
        return false;
    }
    let Some(member) = member else { return false };
    if member_is_owner_or_admin(ctx, guild_id, member).await {
        return true;
    }
    let permissions = {
        ctx.data
            .read()
            .await
            .get::<crate::data::DiscordPermissionsKey>()
            .cloned()
    };
    permissions.is_some_and(|permissions| permissions.check(kind, member, operation, false))
}

async fn command_permitted(ctx: &Context, command: &CommandInteraction) -> bool {
    if !configured_guild(ctx, command.guild_id).await {
        return false;
    }
    let Some(member) = command.member.as_ref() else {
        return false;
    };
    if member_is_owner_or_admin(ctx, command.guild_id, member).await {
        return true;
    }
    let permissions = {
        ctx.data
            .read()
            .await
            .get::<crate::data::DiscordPermissionsKey>()
            .cloned()
    };
    let Some(permissions) = permissions else { return false };
    if command.data.kind == CommandType::Message {
        return permissions.check(
            crate::permissions::PermissionType::MessageCommand,
            member,
            &command.data.name,
            false,
        );
    }
    if command.data.kind == CommandType::User {
        return permissions.check(
            crate::permissions::PermissionType::UserCommand,
            member,
            &command.data.name,
            false,
        );
    }

    let options = command.data.options();
    let (group, subcommand) = match options.first() {
        Some(option) => match &option.value {
            ResolvedValue::SubCommand(_) => (None, Some(option.name)),
            ResolvedValue::SubCommandGroup(children) => {
                (Some(option.name), children.first().map(|child| child.name))
            }
            _ => (None, None),
        },
        None => (None, None),
    };
    permissions.check_slash(member, &command.data.name, group, subcommand)
}

/// Why `member` may not use a form or menu, if a command they may not run
/// put it there; see [`crate::permissions::owning_command`].
async fn owning_command_denial(
    ctx: &Context,
    guild_id: Option<GuildId>,
    member: Option<&Member>,
    custom_id: &str,
) -> Option<String> {
    let (name, subcommand) = crate::permissions::owning_command(custom_id)?;
    if may_run_slash(ctx, guild_id, member, name, subcommand).await {
        return None;
    }
    let command = subcommand.map_or_else(|| name.to_string(), |subcommand| format!("{name} {subcommand}"));
    tracing::warn!(custom_id, user = ?member.map(|member| member.user.id), "Refused a form or menu: they may not use `/{command}`");
    Some(format!("You do not have permission to use `/{command}`. Nothing was changed."))
}

/// Whether `member` may run `/name subcommand`.
async fn may_run_slash(
    ctx: &Context,
    guild_id: Option<GuildId>,
    member: Option<&Member>,
    name: &str,
    subcommand: Option<&str>,
) -> bool {
    let Some(member) = member else { return false };
    if member_is_owner_or_admin(ctx, guild_id, member).await {
        return true;
    }
    let permissions = { ctx.data.read().await.get::<crate::data::DiscordPermissionsKey>().cloned() };
    permissions.is_some_and(|permissions| permissions.check_slash(member, name, None, subcommand))
}

pub(crate) async fn member_is_owner_or_admin(
    ctx: &Context,
    guild_id: Option<GuildId>,
    member: &Member,
) -> bool {
    if member.permissions.is_some_and(|permissions| {
        permissions.contains(serenity::model::permissions::Permissions::ADMINISTRATOR)
    }) {
        return true;
    }
    let Some(guild_id) = guild_id else { return false };
    if ctx.cache.guild(guild_id).is_some_and(|guild| guild.owner_id == member.user.id) {
        return true;
    }
    // Interaction payloads normally contain computed ADMINISTRATOR
    // permissions for an owner, but do not rely on that or a warm cache.
    guild_id
        .to_partial_guild(&ctx.http)
        .await
        .is_ok_and(|guild| guild.owner_id == member.user.id)
}

async fn deny_command(ctx: &Context, command: &CommandInteraction) {
    if let Err(error) = command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .content(permission_denied())
                    .ephemeral(true),
            ),
        )
        .await
    {
        tracing::debug!(%error, "Could not reject unauthorized command");
    }
}

async fn reconnect_voice_channel(ctx: &Context) {
    let config = {
        ctx.data
            .read()
            .await
            .get::<crate::data::DiscordConfigKey>()
            .cloned()
    };
    let Some(config) = config else { return };
    let settings = { ctx.data.read().await.get::<crate::data::SettingsKey>().cloned() };
    let Some(guild_id) = settings
        .as_deref()
        .and_then(|settings| crate::data::configured_guild_id(settings, &config))
    else {
        return;
    };
    let Some(channel_id) = config
        .string("audioChannelSf")
        .and_then(crate::data::snowflake)
    else {
        return;
    };
    let Some(manager) = songbird::get(ctx).await else {
        return;
    };
    match manager
        .join(GuildId::new(guild_id), ChannelId::new(channel_id))
        .await
    {
        Ok(_) => tracing::info!(
            guild_id,
            channel_id,
            "Reconnected Discord TTS voice channel"
        ),
        Err(error) => {
            tracing::error!(%error, guild_id, channel_id, "Failed to reconnect Discord TTS voice channel")
        }
    }
}
