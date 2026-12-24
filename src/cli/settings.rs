//! The settings from the terminal, and what the page has beside them: a test notification, and
//! the copies of QuickRest's own state on this machine.

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::fields::{self, Kind};
use super::show;
use super::table::{Asked, JSON};
use super::{Console, EXIT_OK, Halt, Service, Step, items, names};

/// Where the settings are saved.
const SETTINGS_PATH: &str = "/api/v1/settings";
/// Where the copies of the state are listed and made.
const COPIES_PATH: &str = "/api/v1/state/copies";
/// What the API adds to the settings it gives: how they are, not what they are.
const STATE: [&str; 4] = ["notify_set", "email_password_set", "sealed_with", "global_key_set"];

// ---------------------------
//   show_all
// ---------------------------
/// The settings, as change-settings takes them.
pub(super) async fn show_all(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let settings = &names.config["settings"];
    if asked.has(&JSON) {
        console.say_json(settings);
    } else {
        console.say(&show::one(Kind::Settings, settings, &names, true));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   change
// ---------------------------
/// Change the settings written, and nothing else of them.
pub(super) async fn change(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    let kind = Kind::Settings;
    let given = items::given(kind, &asked.words, console).await?;
    let mut again = false;
    loop {
        let names = names(service).await?;
        let before = names.config["settings"].clone();
        let mut document = before.clone();
        if let Some(fields) = document.as_object_mut() {
            fields.retain(|name, _| !STATE.contains(&name.as_str()));
        }
        let secrets = fields::apply(kind, &mut document, &given, &names).map_err(Halt::Failed)?;
        let nothing = secrets.is_empty() && fields::changes(kind, &before, &document, &names).is_empty();
        let (status, answer) = if nothing {
            (200, before.clone())
        } else {
            items::save(asked, service, "PUT", SETTINGS_PATH, &document, "Saving...", console, stop).await?
        };
        if status == 200 {
            if asked.has(&JSON) {
                console.say_json(&answer);
            } else {
                let mut changes = fields::changes(kind, &before, &answer, &names);
                changes.extend(secrets);
                console.say(&show::settings_saved(&changes, fields::any(&given, &["notify_", "email_"])));
            }
            return Ok(EXIT_OK);
        }
        // Changed by somebody else between the two requests: what was written holds for them too.
        if answer["error"] != "changed_elsewhere" || std::mem::replace(&mut again, true) {
            return Err(Halt::Failed(show::settings_not_saved(&answer)));
        }
    }
}

// ---------------------------
//   test_notification
// ---------------------------
/// Send a test notification where the settings say.
pub(super) async fn test_notification(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    console.progress("Sending...");
    let answer = service.ask("POST", "/api/v1/notify/test", None).await?;
    if asked.has(&JSON) {
        console.say_json(&answer);
    } else {
        console.say(&format!("{}\n", show::text("message.notify_sent", &[])));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   copies
// ---------------------------
/// The copies of the state on this machine.
pub(super) async fn copies(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let copies = service.ask("GET", COPIES_PATH, None).await?;
    if asked.has(&JSON) {
        console.say_json(&copies);
    } else {
        console.say(&show::state_copies(&copies));
    }
    Ok(EXIT_OK)
}

/// Make a copy of the state now.
pub(super) async fn copy(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    console.progress("Copying...");
    let made = service.ask("POST", COPIES_PATH, None).await?;
    if asked.has(&JSON) {
        console.say_json(&made);
        return Ok(EXIT_OK);
    }
    // It is made, whatever becomes of the question of where.
    let copies = service.ask("GET", COPIES_PATH, None).await.unwrap_or(Value::Null);
    console.say(&show::state_copied(&made, &copies));
    Ok(EXIT_OK)
}

// ---------------------------
//   check_update
// ---------------------------
/// Ask for the latest release now.
pub(super) async fn check_update(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    console.progress("Asking...");
    let found = service.ask("POST", "/api/v1/update/check", None).await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::update(&found));
    }
    Ok(EXIT_OK)
}
