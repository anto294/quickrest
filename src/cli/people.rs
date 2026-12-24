//! Who comes into QuickRest, from the terminal: the main account let back in by root.

use serde_json::{Value, json};

use super::show::{self, clean};
use super::table::{Asked, JSON, PASSWORD};
use super::{Console, EXIT_OK, Halt, Service, Step, items};
use crate::gateway::RECOVER_PATH;
use crate::random;

/// The letters of a password made here: none that looks like another.
const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
/// How many groups of letters it has, and how many letters each: about 99 bits.
const GROUPS: (usize, usize) = (4, 5);

// ---------------------------
//   secret_of
// ---------------------------
/// The secret an option names: "@FILE", or "@-" for the standard input. None when it is not there.
pub(super) async fn secret_of(name: &str, value: Option<&str>, console: &Console<'_>) -> Step<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let read = match value.strip_prefix('@') {
        Some("-") => console.read_input().await,
        Some(file) => items::read_file(file),
        None => Err(format!(
            "every user of this machine can read the line of a command: --{name} @FILE takes it from a file, \
             --{name} @- from another program"
        )),
    };
    match read {
        Ok(text) if text.is_empty() => Err(Halt::Usage(format!("--{name}: there is nothing in {value}"))),
        Ok(text) => Ok(Some(text)),
        Err(why) => Err(Halt::Usage(why)),
    }
}

/// A new password, in groups of letters: easy to read out and to type.
pub(super) fn new_password() -> String {
    let group = |_| random::choice(LETTERS, GROUPS.1);
    (0..GROUPS.0).map(group).collect::<Vec<_>>().join("-")
}

// ---------------------------
//   reset_password
// ---------------------------
/// Give the main account another password: the one of --password, else one made here and shown.
pub(super) async fn reset_password(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let given = secret_of("password", asked.choice(&PASSWORD), console).await?;
    let made = given.is_none().then(new_password);
    let password = given.or_else(|| made.clone()).unwrap_or_default();
    let done = recover(service, &json!({"password": password})).await?;
    if asked.has(&JSON) {
        let mut answer = done;
        if let Some(made) = made {
            answer["password"] = json!(made);
        }
        console.say_json(&answer);
        return Ok(EXIT_OK);
    }
    console.say(&show::password_reset(&done, made.as_deref()));
    Ok(EXIT_OK)
}

/// Take the second factor of the main account away.
pub(super) async fn reset_second_factor(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let done = recover(service, &json!({"second_factor": true})).await?;
    if asked.has(&JSON) {
        console.say_json(&done);
    } else {
        let name = clean(done["username"].as_str().unwrap_or_default());
        console.say(&if done["removed"] == true {
            format!(
                "The second factor of {name} is removed: the password alone logs in. Turn it on again in Settings, Security.\n"
            )
        } else {
            format!("{name} had no second factor: nothing changed.\n")
        });
    }
    Ok(EXIT_OK)
}

/// Ask the gateway to let the main account back in.
async fn recover(service: &Service, body: &Value) -> Step<Value> {
    match service.send_to_gateway(None, "POST", RECOVER_PATH, Some(body)).await? {
        (200, done) => Ok(done),
        (_, data) => Err(Halt::Failed(show::not_recovered(&data))),
    }
}
