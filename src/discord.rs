use serenity::{
    Error,
    all::{ApplicationFlags, CurrentApplicationInfo, GatewayError, GatewayIntents, Http},
};
use std::time::Duration;

const INVALID_TOKEN: &str = "Discord rejected the credential. Use the bot token from the Bot page. Run Start.cmd -NewToken to replace a saved token.";
const MISSING_INTENT: &str = "Enable Message Content Intent on the Porygon-Z Bot page in the Discord Developer Portal, save, then start again.";
const WRONG_APP: &str = "This token belongs to a different Discord application. Use the Porygon-Z application on the Bot page.";
const CONNECTION: &str =
    "Could not reach Discord. Check the network and Discord service status, then try again.";

pub fn reason(error: Error) -> &'static str {
    match error {
        Error::Gateway(GatewayError::InvalidAuthentication | GatewayError::NoAuthentication) => {
            INVALID_TOKEN
        }
        Error::Gateway(GatewayError::DisallowedGatewayIntents) => MISSING_INTENT,
        Error::Http(err) if err.status_code().is_some_and(|code| code.as_u16() == 401) => {
            INVALID_TOKEN
        }
        _ => CONNECTION,
    }
}

const HOSTED_APP: u64 = 1168239152068837466;

fn validate(id: u64, expected: u64) -> Result<(), &'static str> {
    if id != expected {
        return Err(WRONG_APP);
    }
    Ok(())
}

fn expected_app() -> Result<u64, &'static str> {
    match std::env::var("DISCORD_APPLICATION_ID") {
        Ok(v) => v.parse().map_err(|_| "Invalid Discord application ID."),
        Err(std::env::VarError::NotPresent) => Ok(HOSTED_APP),
        Err(_) => Err("Invalid Discord application ID."),
    }
}

pub fn intents(flags: Option<ApplicationFlags>) -> GatewayIntents {
    let base = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_VOICE_STATES
        | GatewayIntents::DIRECT_MESSAGES;
    let required = ApplicationFlags::GATEWAY_MESSAGE_CONTENT
        | ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED;
    if flags.is_some_and(|enabled| enabled.intersects(required)) {
        base | GatewayIntents::GUILD_MESSAGES | GatewayIntents::MESSAGE_CONTENT
    } else {
        // Discord still delivers interactions and messages sent directly to the bot.
        base
    }
}

// A read-only check for first-time setup. Never print the credential or an HTTP body.
pub async fn application(api: &Http) -> Result<CurrentApplicationInfo, &'static str> {
    let app = tokio::time::timeout(Duration::from_secs(20), api.get_current_application_info())
        .await
        .map_err(|_| CONNECTION)?
        .map_err(reason)?;
    validate(app.id.get(), expected_app()?)?;
    Ok(app)
}

pub async fn verify(token: &str) -> Result<(), &'static str> {
    let app = application(&Http::new(token)).await?;
    println!("Discord confirmed the Porygon-Z application.");
    if !intents(app.flags).contains(GatewayIntents::MESSAGE_CONTENT) {
        println!("Message Content Intent is off. Slash commands and owner DMs remain available.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_application_before_accepting_a_credential() {
        assert_eq!(validate(1, HOSTED_APP), Err(WRONG_APP));
        assert!(validate(HOSTED_APP, HOSTED_APP).is_ok());
    }

    #[test]
    fn slash_commands_and_private_approvals_do_not_require_message_content() {
        for flags in [None, Some(ApplicationFlags::empty())] {
            let selected = intents(flags);
            assert!(selected.contains(
                GatewayIntents::DIRECT_MESSAGES
                    | GatewayIntents::GUILDS
                    | GatewayIntents::GUILD_VOICE_STATES
            ));
            assert!(
                !selected
                    .intersects(GatewayIntents::MESSAGE_CONTENT | GatewayIntents::GUILD_MESSAGES)
            );
        }
        for flag in [
            ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED,
            ApplicationFlags::GATEWAY_MESSAGE_CONTENT,
        ] {
            assert!(
                intents(Some(flag))
                    .contains(GatewayIntents::MESSAGE_CONTENT | GatewayIntents::GUILD_MESSAGES)
            );
        }
    }

    #[test]
    fn distinguishes_gateway_setup_errors() {
        assert_eq!(
            reason(Error::Gateway(GatewayError::InvalidAuthentication)),
            INVALID_TOKEN
        );
        assert_eq!(
            reason(Error::Gateway(GatewayError::DisallowedGatewayIntents)),
            MISSING_INTENT
        );
    }
}
