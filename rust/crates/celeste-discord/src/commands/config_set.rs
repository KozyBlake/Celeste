//! Port of the non-report-template `/config-set` command groups.

use serenity::builder::{
    CreateAutocompleteResponse, CreateCommand, CreateCommandOption, CreateInteractionResponse,
};
use serenity::client::Context;
use serenity::model::application::{
    CommandInteraction, CommandOptionType, ResolvedOption, ResolvedValue,
};

use crate::data::SettingsKey;
use crate::events::schedule::Daily;

pub const NAME: &str = "config-set";

fn integer_leaf(
    name: &str,
    description: &str,
    option_name: &str,
    option_description: &str,
) -> CreateCommandOption {
    CreateCommandOption::new(CommandOptionType::SubCommand, name, description).add_sub_option(
        CreateCommandOption::new(CommandOptionType::Integer, option_name, option_description)
            .required(true)
            .min_int_value(1)
            .max_int_value(1000),
    )
}

fn time_leaf() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::SubCommand,
        "time-of-day",
        "Set what time of day to generate the report",
    )
    .add_sub_option(
        CreateCommandOption::new(CommandOptionType::String, "time-zone-id", "The time zone")
            .required(true)
            .set_autocomplete(true),
    )
    .add_sub_option(
        CreateCommandOption::new(CommandOptionType::String, "time-of-day", "The time of day")
            .required(true)
            .set_autocomplete(true),
    )
}

pub async fn autocomplete(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    let focused = command.data.autocomplete();
    let mut response = CreateAutocompleteResponse::new();
    if let Some(focused) = focused {
        match focused.name {
            "time-zone-id" => {
                for value in time_zone_suggestions(focused.value) {
                    response = response.add_string_choice(value.clone(), value);
                }
            }
            "time-of-day" => {
                for value in time_suggestions(focused.value) {
                    response = response.add_string_choice(value.clone(), value);
                }
            }
            _ => {}
        }
    }
    command
        .create_response(&ctx.http, CreateInteractionResponse::Autocomplete(response))
        .await
}

fn time_zone_suggestions(typing: &str) -> Vec<String> {
    let typing = typing.trim();
    let mut zones: Vec<String> = chrono_tz::TZ_VARIANTS
        .iter()
        .map(|zone| zone.name().to_string())
        .collect();
    if typing.is_empty() {
        zones.sort();
        zones.truncate(25);
        return zones;
    }
    let needle = typing.to_lowercase();
    zones.sort_by_key(|zone| levenshtein(&needle, &zone.to_lowercase()));
    zones.insert(0, typing.to_string());
    zones.truncate(25);
    zones
}

fn time_suggestions(typing: &str) -> Vec<String> {
    let typing = typing.trim();
    if typing.is_empty() {
        return (0..24).map(|hour| format!("{hour:02}:00")).collect();
    }
    let bytes = typing.as_bytes();
    let valid = bytes.len() >= 2
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && (bytes.len() == 2
            || (bytes.len() <= 5 && bytes[2] == b':' && bytes[3..].iter().all(u8::is_ascii_digit)));
    if !valid {
        return Vec::new();
    }
    let hour = &typing[..2];
    let mut values: Vec<String> = (0..12)
        .map(|step| format!("{hour}:{:02}", step * 5))
        .collect();
    if !values.iter().any(|value| value == typing) {
        values.insert(0, typing.to_string());
    }
    values
}

fn levenshtein(left: &str, right: &str) -> usize {
    let mut previous: Vec<usize> = (0..=right.chars().count()).collect();
    let mut current = vec![0; previous.len()];
    for (row, left_char) in left.chars().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.chars().enumerate() {
            current[column + 1] = (previous[column + 1] + 1)
                .min(current[column] + 1)
                .min(previous[column] + usize::from(left_char != right_char));
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.chars().count()]
}

pub fn register() -> CreateCommand {
    CreateCommand::new(NAME)
        .description("Configures miscellaneous settings")
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::SubCommandGroup,
                "moderation-summary",
                "Moderation summary settings",
            )
            .add_sub_option(time_leaf()),
        )
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::SubCommandGroup,
                "suggested-moderation",
                "Suggested moderation settings",
            )
            .add_sub_option(integer_leaf(
                "kick-count",
                "The kick count",
                "kick-count",
                "The number of instance kicks to trigger suggested moderation",
            ))
            .add_sub_option(integer_leaf(
                "period-days",
                "The period",
                "period-days",
                "The number of days of history for which to consider instance kicks",
            )),
        )
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::SubCommandGroup,
                "outstanding-moderation",
                "Outstanding moderation settings",
            )
            .add_sub_option(integer_leaf(
                "period-days",
                "The period",
                "period-days",
                "The number of days of history for which to consider moderation events",
            ))
            .add_sub_option(time_leaf()),
        )
}

pub async fn run(ctx: &Context, command: &CommandInteraction) -> serenity::Result<()> {
    super::defer(ctx, command).await?;
    let settings = { ctx.data.read().await.get::<SettingsKey>().cloned() };
    let Some(settings) = settings else {
        return super::reply_ephemeral(ctx, command, "Settings are unavailable.").await;
    };
    let options = command.data.options();
    let Some(group) = options.first() else {
        return super::reply_ephemeral(ctx, command, "A configuration group is required.").await;
    };
    let ResolvedValue::SubCommandGroup(group_options) = &group.value else {
        return super::reply_ephemeral(ctx, command, "Expected a configuration group.").await;
    };
    let Some(leaf) = group_options.first() else {
        return super::reply_ephemeral(ctx, command, "A configuration action is required.").await;
    };
    let ResolvedValue::SubCommand(leaf_options) = &leaf.value else {
        return super::reply_ephemeral(ctx, command, "Expected a configuration action.").await;
    };

    let message = match (group.name, leaf.name) {
        ("suggested-moderation", "kick-count") => {
            let Some(value) = integer_option(leaf_options, "kick-count") else {
                return super::reply_ephemeral(ctx, command, "A `kick-count` option is required.")
                    .await;
            };
            settings
                .heuristic_kick_count
                .set(Some(value as i32), "discord");
            format!("Set suggested moderation kick count: {value}")
        }
        ("suggested-moderation", "period-days") => {
            let Some(value) = integer_option(leaf_options, "period-days") else {
                return super::reply_ephemeral(ctx, command, "A `period-days` option is required.")
                    .await;
            };
            settings
                .heuristic_period_days
                .set(Some(value as i32), "discord");
            format!(
                "Set suggested moderation period: {value} day{}",
                if value == 1 { "" } else { "s" }
            )
        }
        ("outstanding-moderation", "period-days") => {
            let Some(value) = integer_option(leaf_options, "period-days") else {
                return super::reply_ephemeral(ctx, command, "A `period-days` option is required.")
                    .await;
            };
            settings
                .outstanding_period_days
                .set(Some(value as i32), "discord");
            format!(
                "Set outstanding moderation period: {value} day{}",
                if value == 1 { "" } else { "s" }
            )
        }
        ("moderation-summary", "time-of-day") => {
            daily_report(ctx, &settings, leaf_options, Daily::Summary).await
        }
        ("outstanding-moderation", "time-of-day") => {
            daily_report(ctx, &settings, leaf_options, Daily::Outstanding).await
        }
        _ => return super::reply_ephemeral(ctx, command, "Unknown configuration action.").await,
    };
    super::reply_ephemeral(ctx, command, &message).await
}

fn integer_option(options: &[ResolvedOption<'_>], name: &str) -> Option<i64> {
    options
        .iter()
        .find(|option| option.name == name)
        .and_then(|option| match option.value {
            ResolvedValue::Integer(value) => Some(value),
            _ => None,
        })
}

/// Sets when a daily report is posted, and says so, and where.
async fn daily_report(
    ctx: &Context,
    settings: &celeste_core::settings::Settings,
    options: &[ResolvedOption<'_>],
    daily: Daily,
) -> String {
    let (Some(time), Some(zone)) = (string_option(options, "time-of-day"), string_option(options, "time-zone-id")) else {
        return "Both `time-zone-id` and `time-of-day` are required.".to_string();
    };
    let next = match daily.set(settings, time, zone) {
        Ok(next) => next.timestamp(),
        Err(message) => return message,
    };
    let config = { ctx.data.read().await.get::<crate::data::DiscordConfigKey>().cloned() };
    match config.and_then(|config| daily.channel(&config)) {
        Some(channel) => format!("It will be posted every day to <#{channel}>, next at <t:{next}:f>."),
        None => format!(
            "The time is set, next at <t:{next}:f>, but nothing will be posted until it has a channel. Give \"{}\" one with `/{}`.",
            super::set_event_channel::title(daily.event_type()),
            super::set_event_channel::EXTENDED_NAME,
        ),
    }
}

fn string_option<'a>(options: &'a [ResolvedOption<'a>], name: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|option| option.name == name)
        .and_then(|option| match option.value {
            ResolvedValue::String(value) => Some(value),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_autocomplete_matches_javas_hour_and_five_minute_choices() {
        assert_eq!(time_suggestions("").len(), 24);
        assert_eq!(time_suggestions("")[0], "00:00");
        assert_eq!(time_suggestions("")[23], "23:00");
        assert_eq!(
            time_suggestions("09"),
            vec![
                "09", "09:00", "09:05", "09:10", "09:15", "09:20", "09:25", "09:30", "09:35",
                "09:40", "09:45", "09:50", "09:55"
            ]
        );
        assert!(time_suggestions("tomorrow").is_empty());
    }

    #[test]
    fn time_zone_autocomplete_includes_typed_offsets_like_java() {
        let suggestions = time_zone_suggestions("+05:30");
        assert_eq!(suggestions.first().map(String::as_str), Some("+05:30"));
        assert!(suggestions.len() <= 25);
    }
}
