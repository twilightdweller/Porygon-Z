use crate::whitelist::Access;
use porygon_z::{Command, parse_command};
use serenity::{
    all::{
        ChannelType, Command as DiscordCommand, CommandDataOption, CommandDataOptionValue,
        CommandInteraction, CommandOptionType, CommandType, CreateCommand, CreateCommandOption,
        GuildId, Http, InstallationContext, InteractionContext, Permissions,
    },
    http::{LightMethod, Request, Route},
};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const COMMANDS: &[(&str, &str)] = &[
    ("help", "Show Porygon-Z commands and examples"),
    ("ping", "Check whether Porygon-Z is responding"),
    (
        "play",
        "Play or queue a YouTube video in your voice channel",
    ),
    (
        "playnext",
        "Play now if idle, or add a YouTube request ahead of other upcoming tracks",
    ),
    ("remove", "Remove an upcoming track by its queue number"),
    ("shuffle", "Shuffle upcoming tracks"),
    (
        "loop",
        "Repeat a track, repeat the queue or turn off looping",
    ),
    (
        "previous",
        "Replay the previous track in this voice session",
    ),
    ("volume", "Set playback volume for this voice session"),
    ("local", "List shared audio files or queue one by filename"),
    ("test", "Play a short test tone in your voice channel"),
    ("queue", "Show the current track and upcoming tracks"),
    ("now", "Show the current track and playback status"),
    ("pause", "Pause the current track"),
    ("resume", "Resume playback or retry a rate-limited track"),
    ("skip", "Skip the current track or cancel a pending lookup"),
    ("stop", "Clear the queue and leave voice"),
    ("image", "Search for an image preview and its source"),
    ("card", "Find an English Pokémon card by name or TCGdex ID"),
];

fn definition(name: &str, description: &str) -> CreateCommand {
    let command = CreateCommand::new(name)
        .kind(CommandType::ChatInput)
        .description(description)
        .integration_types(vec![InstallationContext::Guild])
        .contexts(vec![InteractionContext::Guild]);
    let text = |key: &str, hint: &str, limit| {
        CreateCommandOption::new(CommandOptionType::String, key, hint)
            .min_length(1)
            .max_length(limit)
    };
    match name {
        "volume" => command.add_option(
            CreateCommandOption::new(
                CommandOptionType::Integer,
                "percent",
                "Playback volume from 0 to 100",
            )
            .min_int_value(0)
            .max_int_value(100)
            .required(true),
        ),
        "remove" => command.add_option(
            CreateCommandOption::new(
                CommandOptionType::Integer,
                "position",
                "Upcoming track number, starting at 1",
            )
            .min_int_value(1)
            .max_int_value(49)
            .required(true),
        ),
        "loop" => command.add_option(
            CreateCommandOption::new(CommandOptionType::String, "mode", "What to repeat")
                .add_string_choice("Off", "off")
                .add_string_choice("Track", "track")
                .add_string_choice("Queue", "queue")
                .required(true),
        ),
        "play" | "playnext" => {
            command.add_option(text("query", "YouTube link or search terms", 500).required(true))
        }
        "local" => command.add_option(text(
            "file",
            "Exact filename, or leave blank to list files",
            500,
        )),
        "card" => command
            .add_option(
                text(
                    "query",
                    "Card name or TCGdex ID, e.g. Porygon-Z or base1-4",
                    80,
                )
                .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "result",
                    "Printing from 1 to 100 (default 1)",
                )
                .min_int_value(1)
                .max_int_value(100),
            ),
        "image" => command
            .add_option(text("query", "What to search for", 120).required(true))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "result",
                    "Result number from 1 to 10 (default 1)",
                )
                .min_int_value(1)
                .max_int_value(10),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "delete_after",
                    "Delete this result after 10 to 600 seconds (optional)",
                )
                .min_int_value(10)
                .max_int_value(600),
            ),
        _ => command,
    }
}

const INVALID: &str = "Choose the command again and check its options.";

// Keep Discord's typed option boundaries. A search like "#2 pencils" is literal text.
fn parse(name: &str, options: &[CommandDataOption]) -> Result<Command, &'static str> {
    if !COMMANDS.iter().any(|(n, _)| *n == name) {
        return Err(INVALID);
    }
    let mut text = None;
    let mut result = None;
    let mut expiry = None;
    for option in options {
        match (name, option.name.as_str(), &option.value) {
            (
                "play" | "playnext" | "image" | "card",
                "query",
                CommandDataOptionValue::String(value),
            )
            | ("loop", "mode", CommandDataOptionValue::String(value))
            | ("local", "file", CommandDataOptionValue::String(value))
                if text.is_none()
                    && !value.trim().is_empty()
                    && !value.chars().any(char::is_control) =>
            {
                text = Some(value.trim());
            }
            ("image", "delete_after", CommandDataOptionValue::Integer(n))
                if expiry.is_none() && (10..=600).contains(n) =>
            {
                expiry = Some(*n)
            }
            ("remove", "position", CommandDataOptionValue::Integer(n))
            | ("volume", "percent", CommandDataOptionValue::Integer(n))
                if result.is_none() =>
            {
                result = Some(*n)
            }
            ("image" | "card", "result", CommandDataOptionValue::Integer(n))
                if result.is_none() && (1..=if name == "card" { 100 } else { 10 }).contains(n) =>
            {
                result = Some(*n);
            }
            _ => return Err(INVALID),
        }
    }
    let args = match name {
        "card" => format!("#{} {}", result.unwrap_or(1), text.ok_or(INVALID)?),
        "image" => format!(
            "{}#{} {}",
            expiry.map_or_else(String::new, |secs| format!("--delete {secs} ")),
            result.unwrap_or(1),
            text.ok_or(INVALID)?
        ),
        "remove" | "volume" => result.ok_or(INVALID)?.to_string(),
        "play" | "playnext" | "loop" => text.ok_or(INVALID)?.to_owned(),
        _ => text.unwrap_or_default().to_owned(),
    };
    parse_command(name, &args)?.ok_or(INVALID)
}

pub async fn authorize(
    access: &Access,
    request: &CommandInteraction,
) -> Result<(GuildId, Command), &'static str> {
    let guild = access
        .approved_server(request.guild_id)
        .await
        .ok_or("This server hasn't been approved for Porygon-Z.")?;
    let command = parse(&request.data.name, &request.data.options)?;
    let thread = request.channel.as_ref().is_some_and(|channel| {
        matches!(
            channel.kind,
            ChannelType::NewsThread | ChannelType::PublicThread | ChannelType::PrivateThread
        )
    });
    let send = if thread {
        Permissions::SEND_MESSAGES_IN_THREADS
    } else {
        Permissions::SEND_MESSAGES
    };
    let permissions = request.app_permissions.unwrap_or_else(Permissions::empty);
    if !permissions.contains(Permissions::VIEW_CHANNEL | send) {
        return Err("I need permission to view and send messages in this channel.");
    }
    if matches!(command, Command::Image { .. } | Command::Card { .. })
        && !permissions.contains(Permissions::EMBED_LINKS)
    {
        return Err("I need the Embed Links permission to show previews here.");
    }
    Ok((guild, command))
}

// Compare just the fields we manage. Both option lists use Serenity's CommandOption serializer.
fn current(commands: &[DiscordCommand], name: &str, description: &str) -> bool {
    commands.iter().any(|cmd| {
        cmd.kind == CommandType::ChatInput
            && cmd.name == name
            && cmd.guild_id.is_none()
            && cmd.description == description
            && cmd.integration_types == [InstallationContext::Guild]
            && cmd.contexts.as_deref() == Some(&[InteractionContext::Guild][..])
            && serde_json::json!(cmd.options)
                == serde_json::json!(definition(name, description))["options"]
    })
}

async fn sync(http: &Http) -> serenity::Result<usize> {
    let mut registered = DiscordCommand::get_global_commands(http).await?;
    let mut changed = 0;
    for &(name, description) in COMMANDS {
        if !current(&registered, name, description) {
            // A single-command upsert preserves unrelated commands and context menus.
            DiscordCommand::create_global_command(http, definition(name, description)).await?;
            changed += 1;
        }
    }
    if changed != 0 {
        registered = DiscordCommand::get_global_commands(http).await?;
    }
    let count = COMMANDS
        .iter()
        .filter(|&&(name, desc)| current(&registered, name, desc))
        .count();
    println!(
        "Discord confirmed {count}/{} global slash commands. Updated: {changed}.",
        COMMANDS.len()
    );
    Ok(count)
}

// In Serenity 0.12.5 APPLICATION_COMMAND_BADGE aliases bit 19 (message content).
// Read Discord's actual bit 23 without truncating unknown flags or logging the application.
#[derive(serde::Deserialize)]
struct BadgeStatus {
    flags: u64,
}

impl BadgeStatus {
    fn active(&self) -> bool {
        self.flags & (1 << 23) != 0
    }
}

async fn check_badge(http: &Http) {
    for delay in [0, 10, 50] {
        sleep(Duration::from_secs(delay)).await;
        let request = Request::new(Route::Oauth2ApplicationCurrent, LightMethod::Get);
        if let Ok(Ok(status)) =
            timeout(Duration::from_secs(10), http.fire::<BadgeStatus>(request)).await
            && status.active()
        {
            println!("Discord confirmed the Supports Commands badge.");
            return;
        }
    }
    println!("Discord has not yet confirmed the Supports Commands badge.");
}

// Run off the gateway's event path. A registration outage must not disable existing commands.
pub async fn register(http: &Http) -> Result<(), ()> {
    for delay in [0, 5, 30] {
        sleep(Duration::from_secs(delay)).await;
        match timeout(Duration::from_secs(90), sync(http)).await {
            Ok(Ok(n)) if n == COMMANDS.len() => {
                check_badge(http).await;
                return Ok(());
            }
            Ok(Ok(_)) => (),
            Ok(Err(serenity::Error::Http(err))) => {
                eprintln!(
                    "Discord slash command registration failed. HTTP status: {:?}.",
                    err.status_code()
                );
            }
            Ok(Err(_)) => eprintln!("Could not read Discord's slash command response."),
            Err(_) => eprintln!("Discord slash command registration timed out."),
        }
    }
    eprintln!("Slash command sync incomplete. Check Discord availability and retry on reconnect.");
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::HashSet;

    fn option(key: &str, value: Value) -> CommandDataOption {
        serde_json::from_value(json!({
            "type": if value.is_string() {3} else {4}, "name": key, "value": value
        }))
        .unwrap()
    }

    #[test]
    fn definitions_round_trip_as_global_server_only_commands() {
        let mut names = HashSet::new();
        for &(name, description) in COMMANDS {
            assert!(names.insert(name));
            assert!((1..=100).contains(&description.len()));
            let mut payload = json!(definition(name, description));
            assert_eq!(payload["type"], 1);
            assert_eq!(payload["contexts"], json!([0]));
            assert_eq!(payload["integration_types"], json!([0]));
            payload["id"] = json!("12345");
            payload["version"] = json!("10");
            payload["application_id"] = json!("67890");
            let mut cmd: DiscordCommand = serde_json::from_value(payload).unwrap();
            assert!(current(std::slice::from_ref(&cmd), name, description));
            cmd.contexts = None;
            assert!(!current(&[cmd], name, description));
        }
        assert_eq!(names.len(), 19);
        assert!(!names.contains("whitelist"));
        let image = json!(definition("image", "Search"));
        assert_eq!(image["options"][0]["required"], true);
        assert_eq!(image["options"][0]["max_length"], 120);
        assert_eq!(image["options"][1]["min_value"], 1);
        assert_eq!(image["options"][1]["max_value"], 10);
    }

    #[test]
    fn every_command_matches_its_prefix_equivalent() {
        for &(name, _) in COMMANDS {
            let (args, suffix) = match name {
                "card" => (
                    vec![
                        option("query", json!("Porygon-Z")),
                        option("result", json!(2)),
                    ],
                    " #2 Porygon-Z",
                ),
                "volume" => (vec![option("percent", json!(65))], " 65"),
                "remove" => (vec![option("position", json!(1))], " 1"),
                "loop" => (vec![option("mode", json!("queue"))], " queue"),
                "play" | "playnext" => (
                    vec![option("query", json!("search words"))],
                    " search words",
                ),
                "image" => (
                    vec![
                        option("result", json!(10)),
                        option("query", json!("red panda")),
                    ],
                    " #10 red panda",
                ),
                _ => (vec![], ""),
            };
            let original = porygon_z::parse(&format!("p!{name}{suffix}"))
                .unwrap()
                .unwrap();
            assert_eq!(parse(name, &args), Ok(original), "{name}");
        }
        assert_eq!(
            parse("local", &[option("file", json!("rain sounds.wav"))]),
            Ok(Command::Add(porygon_z::Source::Local(
                "rain sounds.wav".into()
            )))
        );
        assert_eq!(
            parse("image", &[option("query", json!("#2 pencils"))]),
            Ok(Command::Image {
                query: "#2 pencils".into(),
                index: 0,
                delete_after: None
            })
        );
    }

    #[test]
    fn image_expiry_and_numbers_remain_typed() {
        let query = option("query", json!("red panda"));
        assert_eq!(
            parse(
                "image",
                &[
                    query.clone(),
                    option("delete_after", json!(30)),
                    option("result", json!(2))
                ]
            ),
            porygon_z::parse("p!image --delete 30 #2 red panda").map(Option::unwrap)
        );
        for seconds in [json!(9), json!(601), json!("60")] {
            assert!(parse("image", &[query.clone(), option("delete_after", seconds)]).is_err());
        }
        for (command, arg, n) in [
            ("volume", "percent", 101),
            ("volume", "percent", -1),
            ("remove", "position", 0),
            ("remove", "position", 50),
        ] {
            assert!(parse(command, &[option(arg, json!(n))]).is_err());
        }
    }

    #[test]
    fn rejects_invalid_options_and_private_or_unknown_commands() {
        let query = option("query", json!("fox"));
        for cmd in [
            "whitelist",
            "help me",
            "p",
            "image",
            "card",
            "play",
            "unknown",
            "",
        ] {
            assert!(parse(cmd, &[]).is_err());
        }
        for invalid in [json!(-1), json!(0), json!(11), json!("2")] {
            assert!(parse("image", &[query.clone(), option("result", invalid)]).is_err());
        }
        for invalid in [json!(" "), json!("a\nb"), json!("x".repeat(121))] {
            assert!(parse("image", &[option("query", invalid)]).is_err());
        }
        assert!(
            parse(
                "play",
                &[option("query", json!("https://example.org/song"))]
            )
            .is_err()
        );
        assert!(parse("play", &[option("query", json!("x".repeat(501)))]).is_err());
        assert!(parse("play", &[query.clone(), query.clone()]).is_err());
        assert!(parse("stop", &[query]).is_err());
    }

    #[test]
    fn badge_is_distinct_from_message_content_access() {
        assert!(!BadgeStatus { flags: 1 << 19 }.active());
        assert!(BadgeStatus { flags: 1 << 23 }.active());
    }
}
