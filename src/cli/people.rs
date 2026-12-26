//! Who comes into QuickRest, from the terminal: the people, their roles and passwords, the API
//! tokens, the requests that wait for a second admin, and the main account let back in by root.

use serde_json::{Value, json};

use super::show::{self, clean};
use super::table::{Asked, JSON, NEW_PASSWORD, NOTE, PASSWORD};
use super::{Console, EXIT_OK, Halt, Service, Step, escaped, items, names, person, plan, protected};
use crate::declared::MAX_SECRET_FILE;
use crate::gateway::RECOVER_PATH;
use crate::random;
use crate::roles::ROLES;

/// The letters of a password made here: none that looks like another.
const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
/// How long a token lives, in days, when it is not written.
const TOKEN_DAYS: i64 = 90;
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
        Some("-") => console.read_input(MAX_SECRET_FILE).await,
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

// ---------------------------
//   The fields
// ---------------------------
/// The values of FIELD=VALUE words, by the fields a command takes: a list may be written with
/// commas, or once for each.
struct Written(Vec<(String, String)>);

// ---------------------------
//   Written impl
// ---------------------------
impl Written {
    /// Read the words after the first; one that is none of the fields is told with them.
    fn read(asked: &Asked, fields: &[&str]) -> Step<Self> {
        let of = |word: &String| {
            word.split_once('=')
                .filter(|(field, _)| fields.contains(field))
                .map(|(field, value)| (field.to_string(), value.to_string()))
                .ok_or_else(|| Halt::Usage(format!("{word:?} is not one of: {}", fields.join("=..., ") + "=...")))
        };
        asked.words[1..].iter().map(of).collect::<Step<Vec<_>>>().map(Self)
    }

    /// The last value of a field.
    fn one(&self, field: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(name, _)| name == field)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of a list, None when it is not written.
    fn list(&self, field: &str) -> Option<Vec<String>> {
        let all = self.0.iter().filter(|(name, _)| name == field);
        let values: Vec<String> = all.map(|(_, value)| value.clone()).collect();
        (!values.is_empty()).then_some(values)
    }

    /// The roles, each a role there is.
    fn roles(&self) -> Step<Option<Vec<String>>> {
        let Some(written) = self.list("roles") else {
            return Ok(None);
        };
        let roles: Vec<String> = written
            .iter()
            .flat_map(|one| one.split(','))
            .map(|one| one.trim().to_string())
            .collect();
        match roles.iter().find(|role| !ROLES.contains(&role.as_str())) {
            None => Ok(Some(roles)),
            Some(other) => Err(Halt::Usage(format!("{other:?} is no role: {}", ROLES.join(", ")))),
        }
    }
}

// ---------------------------
//   People
// ---------------------------
/// Look at a list of the gateway's: root needs no password for it.
async fn look(service: &Service, path: &str) -> Step<Value> {
    match service.send_to_gateway(None, "GET", path, None).await? {
        (200, found) => Ok(found),
        (_, data) => Err(Halt::Failed(show::error_text(&data))),
    }
}

/// Change something of the gateway's, for the person who gives their password.
async fn change(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Step<Value> {
    let who = person::ask(asked, service, console, protected::why(asked)).await?;
    match person::send_for(&who, service, method, path, body).await? {
        (200..=299, data) => Ok(data),
        (_, data) => Err(Halt::Failed(show::error_text(&data))),
    }
}

/// The people, with their roles.
pub(super) async fn people(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let found = look(service, "/api/v1/users").await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::people(&found));
    }
    Ok(EXIT_OK)
}

/// Add a person, with a first password: theirs from a file, else one made here and shown.
pub(super) async fn add_person(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let written = Written::read(asked, &["roles", "password"])?;
    let name = asked.word(0);
    let Some(roles) = written.roles()? else {
        return Err(Halt::Usage(format!(
            "what may {name} do? roles=ROLE,... of: {}",
            ROLES.join(", ")
        )));
    };
    let given = secret_of("password", written.one("password"), console).await?;
    let made = made_for(given.is_none(), service).await?;
    let password = given.or_else(|| made.clone()).unwrap_or_default();
    let body = json!({"name": name, "roles": roles, "password": password});
    let answer = change(asked, service, console, "POST", "/api/v1/users", Some(&body)).await?;
    told_with_password(
        asked,
        console,
        answer,
        made,
        &show::text("people.added", &[("name", clean(name))]),
    );
    Ok(EXIT_OK)
}

/// A password made here for a person, when one is wanted. Not with four eyes on: what is approved is
/// what is done after, and it would be another password each time the command is given.
async fn made_for(wanted: bool, service: &Service) -> Step<Option<String>> {
    if wanted && look(service, "/api/v1/approvals").await?["enabled"] == true {
        return Err(Halt::Failed(
            "with four eyes on, what another admin approves must be what is done after: give the password from a file, \
             password=@FILE"
                .into(),
        ));
    }
    Ok(wanted.then(new_password))
}

/// Say what was done, and a password made here: this once.
fn told_with_password(asked: &Asked, console: &mut Console<'_>, mut answer: Value, made: Option<String>, done: &str) {
    if asked.has(&JSON) {
        if let Some(made) = made {
            answer["password"] = json!(made);
        }
        console.say_json(&answer);
        return;
    }
    let shown = made.map_or_else(String::new, |made| {
        format!("Their password: {made}\nIt is shown this once: give it to them, they can change it in My account.\n")
    });
    console.say(&format!("{done}\n{shown}"));
}

/// Change the roles of a person, give them another password, or take their second factor away.
pub(super) async fn change_person(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let written = Written::read(asked, &["roles", "password", "second_factor"])?;
    let mut body = serde_json::Map::new();
    if let Some(roles) = written.roles()? {
        body.insert("roles".into(), json!(roles));
    }
    let given = secret_of("password", written.one("password"), console).await?;
    if given.is_some() && asked.has(&NEW_PASSWORD) {
        return Err(Halt::Usage("either password=@FILE or --new-password".into()));
    }
    let made = made_for(asked.has(&NEW_PASSWORD), service).await?;
    if let Some(password) = given.as_ref().or(made.as_ref()) {
        body.insert("password".into(), json!(password));
    }
    match written.one("second_factor") {
        None => {}
        Some("no") => {
            body.insert("totp_off".into(), json!(true));
        }
        Some(_) => return Err(Halt::Usage("second_factor=no removes it: they turn it on themselves".into())),
    }
    if body.is_empty() {
        return Err(Halt::Usage(super::usage(asked.command)));
    }
    let name = asked.word(0);
    let path = format!("/api/v1/users/{}", escaped(name));
    let answer = change(asked, service, console, "PUT", &path, Some(&Value::Object(body))).await?;
    let done = format!("{} is changed: their open sessions end.", clean(name));
    told_with_password(asked, console, answer, made, &done);
    Ok(EXIT_OK)
}

/// Remove a person.
pub(super) async fn delete_person(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let name = asked.word(0);
    let path = format!("/api/v1/users/{}", escaped(name));
    change(asked, service, console, "DELETE", &path, None).await?;
    console.say(&format!("{}\n", show::text("people.removed", &[("name", clean(name))])));
    Ok(EXIT_OK)
}

// ---------------------------
//   Tokens
// ---------------------------
/// The API tokens, without their secrets.
pub(super) async fn tokens(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let found = look(service, "/api/v1/tokens").await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::tokens(&found, &names(service).await?));
    }
    Ok(EXIT_OK)
}

/// Make a token, shown this once.
pub(super) async fn add_token(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let written = Written::read(asked, &["roles", "plans", "days"])?;
    let Some(roles) = written.roles()? else {
        return Err(Halt::Usage(format!(
            "what may it do? roles=ROLE,... of: {}",
            ROLES.join(", ")
        )));
    };
    let days = match written.one("days") {
        None => Some(TOKEN_DAYS),
        Some("never") => None,
        Some(days) => Some(
            days.parse::<i64>()
                .map_err(|_| Halt::Usage(format!("days is a number, or never, not {days:?}")))?,
        ),
    };
    let names = names(service).await?;
    let plans = match written.list("plans") {
        None => None,
        Some(plans) => Some(plans.iter().map(|word| plan(&names, word)).collect::<Step<Vec<_>>>()?),
    };
    let body = json!({"name": asked.word(0), "roles": roles, "plans": plans, "days": days});
    let made = change(asked, service, console, "POST", "/api/v1/tokens", Some(&body)).await?;
    if asked.has(&JSON) {
        console.say_json(&made);
    } else {
        let ends = days.map_or_else(
            || "It never ends.".to_string(),
            |days| {
                let unit = if days == 1 { "day" } else { "days" };
                format!("It ends in {days} {unit}.")
            },
        );
        let text = |key: &str| clean(made[key].as_str().unwrap_or_default());
        console.say(&format!(
            "{}\nIt is shown this once. {ends} To revoke it: quickrest delete-token {}\n",
            text("token"),
            text("id")
        ));
    }
    Ok(EXIT_OK)
}

/// Revoke a token, by its ID or its name.
pub(super) async fn delete_token(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let word = asked.word(0);
    let found = look(service, "/api/v1/tokens").await?;
    let all: Vec<&Value> = found["tokens"].as_array().into_iter().flatten().collect();
    let meant: Vec<&&Value> = match all.iter().filter(|one| one["id"] == word).collect::<Vec<_>>() {
        by_id if by_id.is_empty() => all.iter().filter(|one| one["name"] == word).collect(),
        by_id => by_id,
    };
    let [token] = meant.as_slice() else {
        let why = if meant.is_empty() {
            "there is no token"
        } else {
            "more than one token is named"
        };
        return Err(Halt::Failed(format!(
            "{why} {word:?}: quickrest tokens lists them, with their IDs"
        )));
    };
    let path = format!("/api/v1/tokens/{}", token["id"].as_str().unwrap_or_default());
    change(asked, service, console, "DELETE", &path, None).await?;
    console.say(&format!(
        "{} is revoked: it no longer logs in.\n",
        clean(token["name"].as_str().unwrap_or_default())
    ));
    Ok(EXIT_OK)
}

// ---------------------------
//   Approvals
// ---------------------------
/// The requests that wait for another admin, and those just decided.
pub(super) async fn approvals(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let found = look(service, "/api/v1/approvals").await?;
    if asked.has(&JSON) {
        console.say_json(&found);
    } else {
        console.say(&show::approvals(&found));
    }
    Ok(EXIT_OK)
}

/// Approve a request of another admin, or deny one.
pub(super) async fn decide(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let (id, verb) = (asked.word(0), asked.command.name);
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(Halt::Failed(format!(
            "{id:?} is not a request: quickrest approvals lists them"
        )));
    }
    let body = json!({"note": asked.choice(&NOTE).unwrap_or_default()});
    let path = format!("/api/v1/approvals/{id}/{verb}");
    let done = change(asked, service, console, "POST", &path, Some(&body)).await?;
    if asked.has(&JSON) {
        console.say_json(&done);
    } else {
        console.say(&show::decided(&done));
    }
    Ok(EXIT_OK)
}
