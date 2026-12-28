use serenity::{
    Error,
    all::{ApplicationFlags, CurrentApplicationInfo, GatewayError, Http},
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

fn validate(name: &str, flags: Option<ApplicationFlags>) -> Result<(), &'static str> {
    if !name.trim().eq_ignore_ascii_case("Porygon-Z") {
        return Err(WRONG_APP);
    }
    let required = ApplicationFlags::GATEWAY_MESSAGE_CONTENT
        | ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED;
    if flags.is_some_and(|enabled| !enabled.intersects(required)) {
        return Err(MISSING_INTENT);
    }
    Ok(())
}

// A read-only check for first-time setup. Never print the credential or an HTTP body.
pub async fn application(api: &Http) -> Result<CurrentApplicationInfo, &'static str> {
    let app = tokio::time::timeout(Duration::from_secs(20), api.get_current_application_info())
        .await
        .map_err(|_| CONNECTION)?
        .map_err(reason)?;
    validate(&app.name, app.flags)?;
    Ok(app)
}

pub async fn verify(token: &str) -> Result<(), &'static str> {
    application(&Http::new(token)).await?;
    println!("Discord confirmed the Porygon-Z application.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_application_before_accepting_a_credential() {
        assert_eq!(validate("other", None), Err(WRONG_APP));
        assert_eq!(
            validate("Porygon-Z", Some(ApplicationFlags::empty())),
            Err(MISSING_INTENT)
        );
        assert!(
            validate(
                "Porygon-Z",
                Some(ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED)
            )
            .is_ok()
        );
        assert!(validate("porygon-z", Some(ApplicationFlags::GATEWAY_MESSAGE_CONTENT)).is_ok());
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
