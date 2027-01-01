//! What the page asks the password again for, from the terminal: deleting snapshots, restoring over
//! files, the keys, the recovery kit, the state of QuickRest, an update. Each request is the
//! page's own; the service refuses it without a password, and person.rs brings one.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::people::secret_of;
use super::show::{self, clean};
use super::table::{
    ADDRESS, Asked, BACKUP_FIRST, CONFIG_RECOVER, COPY, EXISTING, FROM, GLOBAL, HISTORY, JSON, KEY, NEW, NO_PRUNE,
    NO_RETENTION, PASSPHRASE, PAUSED, PREVIEW, SAVED, WITHOUT_DISK, YES,
};
use super::{
    Console, EXIT_OK, EXIT_WARNING, Halt, Names, Service, Step, names, operate, person, place, preview, restored_from,
};
use crate::consts::{RECOVERY_PATH, STATE_MAX_BODY};
use crate::keys::CHANGE_PHRASE;

/// What a restore does with a file that is there, as the page's choices.
const EXISTING_KINDS: [&str; 4] = ["keep", "newer", "replace", "rollback"];

// ---------------------------
//   why
// ---------------------------
/// What a command does that needs a password, said before it is asked.
pub(super) fn why(asked: &Asked) -> &'static str {
    match asked.command.name {
        "delete-snapshots" => "This deletes snapshots: what only they hold is lost.",
        "unpin" => "Once unpinned, the retention may remove the snapshot, here and in the copies.",
        "restore" => "This writes over the files that are there now.",
        "maintain" => "This deletes the snapshots that the retention does not keep, with the login given.",
        "restic" => "This command changes the repository.",
        "key" => "This shows the key that opens the backups.",
        "change-key" => "This changes the key that opens the backups.",
        "recovery-kit" => "The recovery kit holds every key: who has it can read every backup.",
        "config seal" => "The file holds the whole configuration, with every key, sealed with the passphrase.",
        "config import" | "config restore" => {
            "This replaces every plan, storage, setting and key. A copy of the present ones is made first."
        }
        CONFIG_RECOVER => "This brings back every plan, storage and key of an install that was lost.",
        "config delete-copy" => "This deletes a copy of the configuration.",
        "install-update" => "This installs an update, and the service restarts.",
        "adopt" => "The retention of the plan will count these snapshots as its own, and may remove them.",
        "add-person" => "This lets a person in.",
        "change-person" => "This changes what a person may do, or how they log in.",
        "delete-person" => "They can no longer log in.",
        "add-token" => "Who has the token can do what its roles allow.",
        "delete-token" => "What uses the token no longer logs in.",
        "approve" => "Who asked can then do it, once, within an hour.",
        "deny" => "Who asked cannot do it.",
        "change-plan" => "This lets the retention remove snapshots that the plan keeps now.",
        "change-settings" => "With a shorter delete_delay, snapshots are deleted with less time to keep them.",
        _ => "This needs the password of an admin.",
    }
}

/// Write a file that its owner alone reads, never over one that is there.
pub(super) fn write_new(path: &str, text: &str) -> Step<()> {
    let written = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()).and_then(|()| file.sync_all()));
    written.map_err(|err| Halt::Failed(format!("cannot write {path}: {err}")))
}

/// Whether a file can be made at a path: asked before a password is.
fn can_be_made(path: &str) -> Step<()> {
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(Halt::Usage(format!("{path} is there already: a new file is written")));
    }
    Ok(())
}

// ---------------------------
//   restore_in_place
// ---------------------------
/// Put files back where they were.
pub(super) async fn restore_in_place(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
    names: &Names,
    (plan, repo): (&str, &str),
) -> Step<u8> {
    let existing = asked.choice(&EXISTING).unwrap_or("keep");
    if !EXISTING_KINDS.contains(&existing) {
        return Err(Halt::Usage(format!("--existing is one of: {}", EXISTING_KINDS.join(", "))));
    }
    if asked.has(&super::TO) {
        return Err(Halt::Usage(
            "--to is for a new folder, --in-place for where the files were".into(),
        ));
    }
    let body = json!({
        "snapshot": restored_from(asked, service, (plan, repo)).await?,
        "paths": asked.words[1..],
        "into": "in_place",
        "existing": existing,
        "backup_first": asked.has(&BACKUP_FIRST),
        "without_disk": asked.has(&WITHOUT_DISK),
    });
    let path = format!("/api/v1/repos/{repo}/restore");
    if asked.has(&PREVIEW) {
        return preview(asked, service, console, &path, &body).await;
    }
    operate(asked, service, console, stop, names, &path, Some(&body)).await
}

// ---------------------------
//   maintain
// ---------------------------
/// The retention and a prune on a storage that refuses deletions, with a login that may delete.
pub(super) async fn maintain(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
) -> Step<u8> {
    let names = names(service).await?;
    let (_, repo) = place(&names, asked)?;
    let mut login = serde_json::Map::new();
    for word in &asked.words[1..] {
        let Some((name, value)) = word.strip_prefix("login.").and_then(|word| word.split_once('=')) else {
            return Err(Halt::Usage(format!("{word:?} is not login.NAME=VALUE")));
        };
        // Who logs in is no secret; anything else is one.
        let value = if ["user", "username", "account", "email", "client_id"].contains(&name) {
            value.to_string()
        } else {
            secret_of(&format!("login.{name}"), Some(value), console)
                .await?
                .unwrap_or_default()
        };
        login.insert(name.into(), json!(value));
    }
    let body = json!({
        "login": login,
        "address": asked.choice(&ADDRESS).unwrap_or_default(),
        "retention": !asked.has(&NO_RETENTION),
        "prune": !asked.has(&NO_PRUNE),
    });
    let path = format!("/api/v1/repos/{repo}/maintain");
    operate(asked, service, console, stop, &names, &path, Some(&body)).await
}

// ---------------------------
//   restic
// ---------------------------
/// A command of restic on a repository, as the console of the page runs it.
pub(super) async fn restic(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    let names = names(service).await?;
    let (plan, repo) = place(&names, asked)?;
    let body = json!({"args": asked.words[1..], "repo": repo});
    let path = format!("/api/v1/plans/{plan}/command");
    operate(asked, service, console, stop, &names, &path, Some(&body)).await
}

// ---------------------------
//   Keys
// ---------------------------
/// Show the key of the backups: the global one, or that of a plan or of its copy.
pub(super) async fn key(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let repo = repo_of(asked, service).await?;
    let body = repo.map_or_else(|| json!({}), |repo| json!({"repo": repo}));
    let shown = person::ask_for(asked, service, console, why(asked), "POST", "/api/v1/key/reveal", Some(&body)).await?;
    if asked.has(&JSON) {
        console.say_json(&shown);
    } else {
        console.say(&format!("{}\n", clean(shown["key"].as_str().unwrap_or_default())));
    }
    Ok(EXIT_OK)
}

/// The repository of the plan a command names, None without one.
async fn repo_of(asked: &Asked, service: &Service) -> Step<Option<String>> {
    if asked.words.is_empty() {
        if asked.has(&COPY) {
            return Err(Halt::Usage("--copy goes with a plan".into()));
        }
        return Ok(None);
    }
    Ok(Some(place(&names(service).await?, asked)?.1))
}

/// Change the global key, or give a repository a key of its own or the global one again.
pub(super) async fn change_key(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let repo = repo_of(asked, service).await?;
    let given = secret_of("new", asked.choice(&NEW), console).await?;
    if asked.has(&GLOBAL) && (repo.is_none() || given.is_some()) {
        return Err(Halt::Usage("--global goes with a plan, and without --new".into()));
    }
    let (path, body) = match &repo {
        Some(repo) => (
            format!("/api/v1/repos/{repo}/key"),
            json!({"use_global": asked.has(&GLOBAL), "new": given}),
        ),
        None => ("/api/v1/key".to_string(), json!({"new": given, "confirm": CHANGE_PHRASE})),
    };
    // The first one changes nothing that is there, nor does one that was not here.
    let first = repo.is_none() && names.config["settings"]["global_key_set"] != true;
    let missing = repo.as_deref().is_some_and(|repo| names.key_missing(repo)) && !asked.has(&GLOBAL);
    if missing && given.is_none() {
        let text = "the key of this repository is not here: give the one of the recovery kit with --new @FILE";
        return Err(Halt::Usage(text.into()));
    }
    if !first && !missing && !asked.has(&YES) {
        return Err(Halt::Usage(show::key_change(repo.as_deref(), &names, &asked.words)));
    }
    console.progress("Changing the key...");
    let why = if first {
        "This makes the key that the backups are encrypted with."
    } else if missing {
        "This enters the key that opens the backups there."
    } else {
        why(asked)
    };
    let report = person::ask_for(asked, service, console, why, "POST", &path, Some(&body)).await?;
    let failed = report["repos"]
        .as_array()
        .is_some_and(|all| all.iter().any(|one| one["ok"] != true));
    if asked.has(&JSON) {
        console.say_json(&report);
    } else {
        console.say(&show::key_changed(&report, &names, missing));
    }
    Ok(if failed { EXIT_WARNING } else { EXIT_OK })
}

// ---------------------------
//   recovery_kit
// ---------------------------
/// Write the recovery kit in a new file; with --saved, note that the one of a file was put away.
pub(super) async fn recovery_kit(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let file = asked.word(0);
    if asked.has(&SAVED) {
        let kit = document_of(file, "it is not a recovery kit", console).await?;
        if !kit["fingerprint"].is_string() {
            return Err(Halt::Failed(format!("{file}: it is not a recovery kit")));
        }
        let body = json!({"fingerprint": kit["fingerprint"]});
        let answer = service.ask("POST", "/api/v1/recovery-kit/saved", Some(&body)).await?;
        if asked.has(&JSON) {
            console.say_json(&answer);
        } else {
            console.say(&format!("{}\n", show::text("kit.saved", &[])));
        }
        return Ok(EXIT_OK);
    }
    can_be_made(file)?;
    let kit = person::ask_for(asked, service, console, why(asked), "POST", "/api/v1/recovery-kit", None).await?;
    write_new(file, &format!("{kit:#}\n"))?;
    console.say(&format!(
        "The recovery kit is in {file}: who has it can read every backup.\nPut it away from this machine, printed or in a \
         password manager, then: quickrest recovery-kit --saved {}\n",
        super::fields::quoted(file)
    ));
    Ok(EXIT_OK)
}

// ---------------------------
//   The state
// ---------------------------
/// The passphrase of a sealed file: that of --passphrase, else asked (twice, for a new file).
async fn passphrase(asked: &Asked, console: &mut Console<'_>, new: bool) -> Step<String> {
    if let Some(given) = secret_of("passphrase", asked.choice(&PASSPHRASE), console).await? {
        return Ok(given);
    }
    let cannot = |no: String| {
        Halt::Failed(format!(
            "nothing was done: the file needs a passphrase, and {no}. In a script: --passphrase @FILE"
        ))
    };
    let first = console.ask("Passphrase of the file: ".into()).await.map_err(cannot)?;
    if new && console.ask("Again: ".into()).await.map_err(cannot)? != first {
        return Err(Halt::Failed(show::text("selfbackup.passphrase_differs", &[])));
    }
    Ok(first)
}

/// The state of now, or of a copy, sealed with a passphrase in a new file.
pub(super) async fn seal(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let file = asked.word(0);
    can_be_made(file)?;
    let mut body = json!({"passphrase": passphrase(asked, console, true).await?});
    if let Some(copy) = asked.choice(&FROM) {
        body["copy"] = json!(copy);
    }
    let sealed = person::ask_for(
        asked,
        service,
        console,
        why(asked),
        "POST",
        "/api/v1/state/export",
        Some(&body),
    )
    .await?;
    write_new(file, &format!("{sealed}\n"))?;
    console.say(&format!(
        "{file} is written.\n{}\n",
        show::text("selfbackup.export_keep", &[])
    ));
    Ok(EXIT_OK)
}

/// The JSON document of a file, or of the standard input for "-", as a container is given a file of its
/// host; other is what is said of one that holds none, or is too large to be sent.
async fn document_of(file: &str, other: &str, console: &Console<'_>) -> Step<Value> {
    let cannot = |why: String| Halt::Failed(format!("{file}: {why}"));
    if file == "-" {
        let text = console.read_input(STATE_MAX_BODY as u64 - 1).await.map_err(Halt::Usage)?;
        return serde_json::from_str(&text).map_err(|_| cannot(other.into()));
    }
    let size = std::fs::metadata(file).map_err(|err| cannot(err.to_string()))?.len();
    if size >= STATE_MAX_BODY as u64 {
        return Err(cannot(other.into()));
    }
    let text = std::fs::read(file).map_err(|err| cannot(err.to_string()))?;
    serde_json::from_slice(&text).map_err(|_| cannot(other.into()))
}

/// Bring in the state of a sealed file.
pub(super) async fn import(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let sealed = document_of(asked.word(0), &show::text("error.state_invalid", &[]), console).await?;
    let body = json!({"file": sealed, "passphrase": passphrase(asked, console, false).await?});
    brought_back(asked, service, console, "/api/v1/state/import", &body).await
}

/// Go back to a copy of the state on this machine.
pub(super) async fn restore_copy(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let path = format!("/api/v1/state/copies/{}/restore", copy_name(asked)?);
    brought_back(asked, service, console, &path, &json!({"history": asked.has(&HISTORY)})).await
}

/// Bring back the configuration that a lost machine saved in its repositories: with the file of the
/// recovery kit, or from a repository of a storage that is here with the global key.
pub(super) async fn recover(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let mut body = if asked.words.len() == 1 {
        if asked.has(&KEY) {
            return Err(Halt::Usage(
                "--key goes with a storage and the folder of a repository: the kit holds the keys".into(),
            ));
        }
        json!({"kit": document_of(asked.word(0), &show::text("error.kit_invalid", &[]), console).await?})
    } else {
        let storage = super::item(&names(service).await?, "storages", asked.word(0))?;
        let key = match secret_of("key", asked.choice(&KEY), console).await? {
            Some(key) => key,
            None => console
                .ask("Global key, from the recovery kit: ".into())
                .await
                .map_err(|no| {
                    Halt::Failed(format!(
                        "nothing was done: it needs the global key, and {no}. In a script: --key @FILE"
                    ))
                })?,
        };
        json!({"storage": storage, "path": asked.word(1), "key": key})
    };
    let paused = asked.has(&PAUSED);
    body["paused"] = json!(paused);
    console.progress("Looking for the configuration...");
    let done = person::ask_for(asked, service, console, why(asked), "POST", RECOVERY_PATH, Some(&body)).await?;
    let names = names(service).await?;
    let whole = ["own_keys_missing", "problems", "unread"]
        .iter()
        .all(|left| done[*left].as_array().is_none_or(Vec::is_empty))
        && show::not_allowed(&names).is_empty()
        && show::hooks_missing(&names).is_empty();
    if asked.has(&JSON) {
        console.say_json(&done);
    } else {
        console.say(&show::recovered(&done, &names, paused));
        // Nobody can look at it in the page yet.
        let people = service.send_to_gateway(None, "GET", "/api/v1/users", None).await?.1;
        if people["owner"]["name"] == "" {
            console.say(&format!("{}\n", show::capital(show::NO_ACCOUNT)));
        }
    }
    Ok(if whole { EXIT_OK } else { EXIT_WARNING })
}

/// Replace the state, and say what came back.
async fn brought_back(asked: &Asked, service: &Service, console: &mut Console<'_>, path: &str, body: &Value) -> Step<u8> {
    let done = person::ask_for(asked, service, console, why(asked), "POST", path, Some(body)).await?;
    if asked.has(&JSON) {
        console.say_json(&done);
    } else {
        console.say(&show::brought_back(&done));
    }
    Ok(EXIT_OK)
}

/// Delete a copy of the state on this machine.
pub(super) async fn delete_copy(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let name = copy_name(asked)?;
    let path = format!("/api/v1/state/copies/{name}");
    person::ask_for(asked, service, console, why(asked), "DELETE", &path, None).await?;
    console.say(&format!("{name} is deleted.\n"));
    Ok(EXIT_OK)
}

/// The name of a copy as it was written: a word that can be in an address.
fn copy_name(asked: &Asked) -> Step<&str> {
    let name = asked.word(0);
    if name.starts_with("state-") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Ok(name);
    }
    Err(Halt::Failed(format!(
        "{name:?} is not the name of a copy: quickrest config copies lists them"
    )))
}

// ---------------------------
//   install_update
// ---------------------------
/// Have the newest release installed, as Update now of the page.
pub(super) async fn install_update(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let answer = person::ask_for(asked, service, console, why(asked), "POST", "/api/v1/update/install", None).await?;
    if asked.has(&JSON) {
        console.say_json(&answer);
    } else {
        console.say(
            "The update has begun. The service restarts when it is in: quickrest system says the version then, and \
             journalctl -u quickrest-update how it went.\n",
        );
    }
    Ok(EXIT_OK)
}
