//! Port of `/aux-webhooks` and `/set-audit-aux-webhooks`.

use serenity::builder::{
    CreateActionRow, CreateAutocompleteResponse, CreateCommand, CreateCommandOption,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateSelectMenu,
    CreateSelectMenuKind, CreateSelectMenuOption,
};
use serenity::client::Context;
use serenity::model::application::{
    CommandInteraction, CommandOptionType, ResolvedOption, ResolvedValue,
};

use crate::data::DiscordConfigKey;

pub const NAME: &str = "aux-webhooks";
pub const ASSIGN_NAME: &str = "set-audit-aux-webhooks";

pub fn register() -> CreateCommand {
    CreateCommand::new(NAME)
        .description("Configures auxiliary webhooks")
        .add_option(CreateCommandOption::new(
            CommandOptionType::SubCommand,
            "list",
            "Lists all auxiliary webhooks",
        ).add_sub_option(super::pagination_option()))
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::SubCommand,
                "add",
                "Adds an auxiliary webhook",
            )
            .add_sub_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "aux-webhook-id",
                    "The internal id to give the webhook",
                )
                .required(true),
            )
            .add_sub_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "aux-webhook-url",
                    "The URL of the webhook",
                )
                .required(true),
            ),
        )
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::SubCommand,
                "remove",
                "Removes an auxiliary webhook",
            )
            .add_sub_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "aux-webhook-id",
                    "The internal id of the webhook",
                )
                .required(true)
                .set_autocomplete(true),
            ),
        )
}

pub fn register_assignment() -> CreateCommand {
    CreateCommand::new(ASSIGN_NAME)
        .description("Sets auxiliary webhooks for an audit event type")
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::String,
                "audit-event-type",
                "The VRChat group audit event type",
            )
            .required(true)
            .set_autocomplete(true),
        )
}

fn find_string<'a>(options: &'a [ResolvedOption<'a>], name: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|option| option.name == name)
        .and_then(|option| match &option.value {
            ResolvedValue::String(value) => Some(*value),
            _ => None,
        })
}

fn valid_webhook_url(value: &str) -> bool {
    regex::Regex::new(r"^https://(?:canary\.|ptb\.)?(?:discord(?:app)?\.com)/api(?:/v\d+)?/webhooks/\d+/[-A-Za-z0-9_]+$")
        .expect("static Discord webhook URL regex").is_match(value)
}

pub async fn autocomplete(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    let typing = command
        .data
        .autocomplete()
        .map(|option| option.value.trim())
        .unwrap_or_default();
    let config = { ctx.data.read().await.get::<DiscordConfigKey>().cloned() };
    let mut ids = config
        .map(|config| config.string_map("scarletAuxWh2webhookUrl").into_keys().collect::<Vec<_>>())
        .unwrap_or_default();
    let typing_lower = typing.to_ascii_lowercase();
    ids.sort_by_key(|id| {
        let id_lower = id.to_ascii_lowercase();
        if id_lower.starts_with(&typing_lower) { 0 } else if id_lower.contains(&typing_lower) { 1 } else { 2 }
    });
    let mut response = CreateAutocompleteResponse::new();
    let added_typed = !typing.is_empty() && !ids.iter().any(|id| id == typing);
    if added_typed {
        response = response.add_string_choice(typing, typing);
    }
    for id in ids.into_iter().take(25 - usize::from(added_typed)) {
        response = response.add_string_choice(id.clone(), id);
    }
    command
        .create_response(&ctx.http, CreateInteractionResponse::Autocomplete(response))
        .await
}

/// A webhook URL ends in its token, and anyone holding the token can post
/// as that webhook, so a listing shows only the webhook's numeric id. That
/// is enough to find it under Server Settings -> Integrations -> Webhooks.
fn redacted_webhook(url: &str) -> String {
    let mut parts = url.trim_end_matches('/').rsplit('/');
    let _token = parts.next();
    match parts.next() {
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            format!("webhook `{id}` (token hidden)")
        }
        _ => "webhook (address hidden)".to_string(),
    }
}

pub async fn run(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    // Private throughout: `add` takes a webhook URL as input, and every
    // reply concerns the server's webhook configuration.
    super::defer_private(ctx, command).await?;
    let options = command.data.options();
    let Some(subcommand) = options.first() else {
        return super::reply_ephemeral(ctx, command, "A subcommand is required.").await;
    };
    let ResolvedValue::SubCommand(sub_options) = &subcommand.value else {
        return super::reply_ephemeral(ctx, command, "Expected a subcommand.").await;
    };
    let config = { ctx.data.read().await.get::<DiscordConfigKey>().cloned() };
    let Some(config) = config else {
        return super::reply_ephemeral(ctx, command, "Discord configuration is unavailable.").await;
    };
    match subcommand.name {
        "list" => {
            let mut entries: Vec<_> = config
                .string_map("scarletAuxWh2webhookUrl")
                .into_iter()
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            if entries.is_empty() {
                return super::reply_ephemeral(
                    ctx,
                    command,
                    "No auxiliary webhooks are configured.",
                )
                .await;
            }
            let lines = entries
                .into_iter()
                .map(|(id, url)| format!("- **{id}** — {}", redacted_webhook(&url)))
                .collect::<Vec<_>>();
            super::send_pages_private(
                ctx,
                command,
                super::paginate_entries(
                    &lines,
                    super::entries_per_page(sub_options),
                    "\n",
                    Some("### Auxiliary webhooks"),
                ),
            )
            .await
        }
        "add" => {
            let (Some(id), Some(url)) = (
                find_string(sub_options, "aux-webhook-id"),
                find_string(sub_options, "aux-webhook-url"),
            ) else {
                return super::reply_ephemeral(
                    ctx,
                    command,
                    "`aux-webhook-id` and `aux-webhook-url` are required.",
                )
                .await;
            };
            if config.map_value("scarletAuxWh2webhookUrl", id).is_some() {
                return super::reply_ephemeral(
                    ctx,
                    command,
                    "There is already an auxiliary webhook with that id",
                )
                .await;
            }
            if !valid_webhook_url(url) {
                return super::reply_ephemeral(ctx, command, "Invalid webhook url").await;
            }
            match config.set_map_value("scarletAuxWh2webhookUrl", id, Some(url)) {
                Ok(()) => super::reply_ephemeral(ctx, command, "Added auxiliary webhook").await,
                Err(err) => {
                    super::reply_ephemeral(
                        ctx,
                        command,
                        &format!("Could not save auxiliary webhook: {err}"),
                    )
                    .await
                }
            }
        }
        "remove" => {
            let Some(id) = find_string(sub_options, "aux-webhook-id") else {
                return super::reply_ephemeral(ctx, command, "`aux-webhook-id` is required.").await;
            };
            if config.map_value("scarletAuxWh2webhookUrl", id).is_none() {
                return super::reply_ephemeral(
                    ctx,
                    command,
                    "There is no auxiliary webhook with that id",
                )
                .await;
            }
            match config.set_map_value("scarletAuxWh2webhookUrl", id, None) {
                Ok(()) => super::reply_ephemeral(ctx, command, "Removed auxiliary webhook").await,
                Err(err) => {
                    super::reply_ephemeral(
                        ctx,
                        command,
                        &format!("Could not save auxiliary webhook removal: {err}"),
                    )
                    .await
                }
            }
        }
        other => {
            super::reply_ephemeral(ctx, command, &format!("Unknown subcommand: {other}")).await
        }
    }
}

pub async fn run_assignment(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    let options = command.data.options();
    let Some(event_type) = find_string(&options, "audit-event-type") else {
        return command
            .create_response(
                &ctx.http,
                CreateInteractionResponse::Message(
                    CreateInteractionResponseMessage::new()
                        .content("`audit-event-type` is required.")
                        .ephemeral(true),
                ),
            )
            .await;
    };
    if !super::set_event_channel::valid_audit_type(event_type) {
        return command
            .create_response(
                &ctx.http,
                CreateInteractionResponse::Message(
                    CreateInteractionResponseMessage::new()
                        .content(format!("`{event_type}` isn't a valid audit log event type"))
                        .ephemeral(true),
                ),
            )
            .await;
    }
    let config = { ctx.data.read().await.get::<DiscordConfigKey>().cloned() };
    let Some(config) = config else {
        return command
            .create_response(
                &ctx.http,
                CreateInteractionResponse::Message(
                    CreateInteractionResponseMessage::new()
                        .content("Discord configuration is unavailable.")
                        .ephemeral(true),
                ),
            )
            .await;
    };
    let defaults = config.map_strings("auditType2scarletAuxWh", event_type);
    let mut webhooks: Vec<_> = config
        .string_map("scarletAuxWh2webhookUrl")
        .into_keys()
        .collect();
    webhooks.sort();
    webhooks.truncate(25);
    if webhooks.is_empty() {
        return command
            .create_response(
                &ctx.http,
                CreateInteractionResponse::Message(
                    CreateInteractionResponseMessage::new()
                        .content("No auxiliary webhooks are configured.")
                        .ephemeral(true),
                ),
            )
            .await;
    }
    let max_values = webhooks.len() as u8;
    let options = webhooks
        .into_iter()
        .map(|id| CreateSelectMenuOption::new(&id, &id).default_selection(defaults.contains(&id)))
        .collect();
    command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .content(format!("Select auxiliary webhooks for `{event_type}`"))
                    .components(vec![CreateActionRow::SelectMenu(
                        CreateSelectMenu::new(
                            format!("set-audit-aux-webhooks:{event_type}"),
                            CreateSelectMenuKind::String { options },
                        )
                        .min_values(0)
                        .max_values(max_values),
                    )])
                    .ephemeral(true),
            ),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn webhook_url_validation_accepts_discord_and_rejects_other_hosts() {
        assert!(valid_webhook_url(
            "https://discord.com/api/webhooks/123/abc_DEF-456"
        ));
        assert!(valid_webhook_url(
            "https://canary.discordapp.com/api/v10/webhooks/123/token"
        ));
        assert!(!valid_webhook_url(
            "https://example.com/api/webhooks/123/token"
        ));
    }

    #[test]
    fn remove_webhook_id_uses_java_autocomplete() {
        let value = serde_json::to_value(register()).unwrap();
        let remove = value["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["name"] == "remove")
            .unwrap();
        assert_eq!(remove["options"][0]["autocomplete"], true);
    }
}

#[cfg(test)]
mod redaction_tests {
    use super::redacted_webhook;

    #[test]
    fn a_listed_webhook_never_shows_its_token() {
        let url = "https://discord.com/api/webhooks/123456789012345678/AbCdEf-secret_token";
        let shown = redacted_webhook(url);
        assert_eq!(shown, "webhook `123456789012345678` (token hidden)");
        assert!(!shown.contains("secret"));
        assert_eq!(redacted_webhook("not a webhook"), "webhook (address hidden)");
        assert!(!redacted_webhook("https://example.com/hook/secret").contains("secret"));
    }
}
