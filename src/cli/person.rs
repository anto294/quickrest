//! What a person has to prove: a request that the service refuses without a password is sent again
//! through the gateway, with the name, the password and the code of who does it (gateway/terminal.rs).

use std::sync::LazyLock;

use serde_json::Value;

use super::people::secret_of;
use super::show;
use super::table::{AS, Asked, CODE, CONFIG_RECOVER, PASSWORD, REASON};
use super::{Console, Halt, Service, Step, escaped};
use crate::consts::REAUTH_PATTERN;
use crate::gateway;

/// The paths that always need a password.
static ALWAYS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(REAUTH_PATTERN).expect("valid"));

// ---------------------------
//   Person
// ---------------------------
/// Who a request to the gateway is made for, with what proves it.
#[derive(Default)]
pub(super) struct Person {
    /// The name; "" on an install that has no account yet.
    name: String,
    /// The password.
    password: String,
    /// The one-time code, or a recovery one; "" for who has no second factor.
    code: String,
    /// Why, for the admin who approves it with four eyes on; "" when it is not said.
    reason: String,
}

// ---------------------------
//   Person impl
// ---------------------------
impl Person {
    /// The headers that carry them, percent-encoded: a header holds visible ASCII only.
    pub(super) fn headers(&self) -> Vec<(&'static str, String)> {
        vec![
            (gateway::PERSON, escaped(&self.name)),
            (gateway::REAUTH_PASSWORD, escaped(&self.password)),
            (gateway::REAUTH_CODE, escaped(&self.code)),
            (gateway::APPROVAL_REASON, escaped(&self.reason)),
        ]
    }
}

// ---------------------------
//   send
// ---------------------------
/// Send a request; one that needs the password again is sent for the person who gives it, when the
/// command may ask. why says what makes it needed, before the question.
pub(super) async fn send(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    why: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Step<(u16, Value)> {
    // One that always needs it is not tried without.
    if !ALWAYS.is_match(path) {
        let (status, data) = service.send(method, path, body).await?;
        if data["error"] != "reauth_required" || !asked.takes(&PASSWORD) {
            return Ok((status, data));
        }
    }
    let person = ask(asked, service, console, why).await?;
    // The console has another address for what changes the repository: the one with a password.
    let writes = path.ends_with("/command").then(|| format!("{path}/write"));
    send_for(&person, service, method, writes.as_deref().unwrap_or(path), body).await
}

/// Send a request for a person: one that is not let through ends the command, with why.
pub(super) async fn send_for(
    person: &Person,
    service: &Service,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Step<(u16, Value)> {
    let (status, data) = service.send_to_gateway(Some(person), method, path, body).await?;
    if matches!(status, 401 | 403 | 429) {
        return Err(Halt::Failed(show::not_let_through(&data)));
    }
    Ok((status, data))
}

/// send, for an answer that went well; else why not.
pub(super) async fn ask_for(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    why: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Step<Value> {
    match send(asked, service, console, why, method, path, body).await? {
        (200..=299, data) => Ok(data),
        (_, data) => Err(Halt::Failed(show::error_text(&data))),
    }
}

// ---------------------------
//   ask
// ---------------------------
/// Who does it: the main account, or the person of --as. The password and the code come from the
/// options, else from the terminal.
pub(super) async fn ask(asked: &Asked, service: &Service, console: &mut Console<'_>, why: &str) -> Step<Person> {
    let people = match service.send_to_gateway(None, "GET", "/api/v1/users", None).await? {
        (200, people) => people,
        (_, data) => return Err(Halt::Failed(show::error_text(&data))),
    };
    let owner = people["owner"]["name"].as_str().unwrap_or_default();
    if owner.is_empty() {
        // The gateway lets root do this one alone.
        return if asked.command.name == CONFIG_RECOVER {
            Ok(Person::default())
        } else {
            Err(Halt::Failed(show::NO_ACCOUNT.into()))
        };
    }
    if people["local_login"] == false {
        return Err(Halt::Failed(show::text("error.local_login_off", &[])));
    }
    let name = asked.choice(&AS).unwrap_or(owner).to_string();
    let others = people["users"].as_array().into_iter().flatten();
    let Some(person) = std::iter::once(&people["owner"])
        .chain(others)
        .find(|person| person["name"] == name.as_str())
    else {
        return Err(Halt::Failed(format!(
            "there is nobody named {name:?}: quickrest people lists them"
        )));
    };
    let mut told = false;
    let mut answer = async |console: &mut Console<'_>, question: String| -> Step<String> {
        if !std::mem::replace(&mut told, true) {
            console.note(why);
        }
        console.ask(question).await.map_err(|no| {
            Halt::Failed(format!(
                "nothing was done: it needs the password of an admin, and {no}. In a script: --password @FILE"
            ))
        })
    };
    let password = match secret_of("password", asked.choice(&PASSWORD), console).await? {
        Some(password) => password,
        None => answer(console, format!("Password of {}: ", show::clean(&name))).await?,
    };
    let code = match asked.choice(&CODE) {
        _ if person["totp"] != true => String::new(),
        Some(code) => code.to_string(),
        None => answer(console, "One-time code, or a recovery code: ".into()).await?,
    };
    let reason = asked.choice(&REASON).unwrap_or_default().to_string();
    Ok(Person {
        name,
        password,
        code,
        reason,
    })
}
