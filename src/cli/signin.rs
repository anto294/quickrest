//! Signing in from the terminal to the service of a storage, as the page does (crate::signin): the service has a page of
//! its own, which is opened in a browser on any computer, and the address that the browser ends on is pasted here. With
//! a browser on this very machine there is nothing to paste.

use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::show::{self, Names, clean};
use super::table::{ACCESS, Asked, SIGN_IN};
use super::{Console, Halt, Service, Step, items};
use crate::{onedrive, providers};

/// Where one begins; each has its own under it, by its ID.
const PATH: &str = "/api/v1/storages/sign-in";
/// How often it is looked whether a browser of this machine ended it by itself.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2000 });
/// Google Drive, for rclone.
const DRIVE: &str = "drive";
/// What an access to it sees: the files that it made, or all of them.
const OWN_FILES: &str = "drive.file";
const WHOLE: &str = "drive";
/// How many addresses are taken: a terminal that is gone answers for ever, with nothing.
const TRIES: usize = 10;

// ---------------------------
//   with_access
// ---------------------------
/// Write in a Google Drive storage the access of one's own that --access names, which is the ID and the secret of the
/// file that Google gives. before is the storage as it is, if it is there; scoped, whether the command says what the
/// access sees. Whether there was one.
pub(super) fn with_access(document: &mut Value, before: Option<&Value>, scoped: bool, asked: &Asked) -> Step<bool> {
    let Some(file) = asked.choice(&ACCESS) else {
        return Ok(false);
    };
    if document["rclone_type"] != DRIVE {
        return Err(Halt::Usage("--access is for a storage of Google Drive (kind=drive)".into()));
    }
    let text = items::read_file(file).map_err(Halt::Usage)?;
    let access: Value = serde_json::from_str(&text).unwrap_or_default();
    let part = |name: &str| access["installed"][name].as_str().filter(|part| !part.is_empty());
    let (Some(id), Some(secret)) = (part("client_id"), part("client_secret")) else {
        return Err(Halt::Failed(format!("{file}: {}", show::text("drive.file_wrong", &[]))));
    };
    // Of a new storage it sees the files that it makes and no others; those that another access made it would not see.
    let sees = match before {
        None => Some(OWN_FILES),
        Some(before) if before["options"]["client_id"] != id => Some(WHOLE),
        Some(_) => None,
    };
    if let Some(sees) = sees.filter(|_| !scoped) {
        document["options"]["scope"] = json!(sees);
    }
    document["options"]["client_id"] = json!(id);
    document["secrets"]["client_secret"] = json!(secret);
    Ok(true)
}

// ---------------------------
//   signed_in
// ---------------------------
/// Sign in, with --sign-in or an access of one's own, to the service of a storage about to be saved (id: the one that it
/// changes), and write in it that it is to be saved with that.
pub(super) async fn signed_in(
    id: Option<&str>,
    document: &mut Value,
    asked: &Asked,
    names: &Names,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
) -> Step<()> {
    if !asked.has(&SIGN_IN) && !asked.has(&ACCESS) {
        return Ok(());
    }
    let kind = document["rclone_type"].as_str().unwrap_or_default().to_string();
    if !providers::find(&kind).is_some_and(|provider| provider.sign_in) {
        return Err(Halt::Usage(
            "this storage is not signed in to with a browser: what it asks for is written in its fields".into(),
        ));
    }
    let shared = document["options"]["client_id"].as_str().unwrap_or_default().is_empty();
    if kind == DRIVE && shared {
        console.note(&format!(
            "{}: {}",
            show::text("drive.shared", &[]),
            show::text("drive.shared_help", &[])
        ));
    }
    if kind == onedrive::KIND {
        console.note(&show::text(what_it_sees(document, id.is_none()), &[]));
    }
    let mut body = document.clone();
    if let Some(id) = id {
        body["storage"] = json!(id);
    }
    console.progress("Asking for the page of the service...");
    let begun = match service.send("POST", PATH, Some(&body)).await? {
        (200, begun) => begun,
        (_, data) => return Err(Halt::Failed(show::not_saved(&data, names))),
    };
    let text = |key: &str| begun[key].as_str().unwrap_or_default().to_string();
    let path = format!("{PATH}/{}", text("id"));
    let who = if shared {
        format!("{}\n\n", show::text("sign_in.as_rclone", &[]))
    } else {
        String::new()
    };
    console.note(&format!(
        "Open this address in a browser, on any computer. Sign in there, and approve:\n\n{}\n\n{who}{}\n",
        text("address"),
        show::text("sign_in.bring_back", &[("back", text("back"))]),
    ));
    console.begun = Some(path.clone());
    let came = tokio::select! {
        biased;
        came = brought_back(&path, service, console) => came,
        came = by_itself(&path, service) => came,
        () = stop.cancelled() => Err(Halt::Left),
    };
    // The question may be there still: nobody answers it any more.
    (console.leave)();
    came?;
    console.begun = None;
    console.note(&format!("{}.", show::text("sign_in.saved", &[])));
    document["sign_in"] = begun["id"].clone();
    Ok(())
}

/// Have a new storage on OneDrive ask for a folder of its own there, and no more, unless the command says what it is to
/// see, or which drive it is: the text that says what it sees then.
fn what_it_sees(document: &mut Value, new: bool) -> &'static str {
    let written = |document: &Value, name: &str| !document["options"][name].as_str().unwrap_or_default().is_empty();
    let said = [onedrive::ACCESS].into_iter().chain(onedrive::PLACE);
    if new && !said.into_iter().any(|name| written(document, name)) {
        document["options"][onedrive::ACCESS] = json!(onedrive::OWN_FOLDER);
    }
    let asked = document["options"][onedrive::ACCESS].as_str().unwrap_or_default();
    if onedrive::in_a_folder(asked) {
        "onedrive.own_now"
    } else {
        "onedrive.whole_now"
    }
}

/// Forget a sign-in that no storage was saved with.
pub(super) async fn given_up(id: &Value, service: &Service) {
    if let Some(id) = id.as_str() {
        let _ = service.send("DELETE", &format!("{PATH}/{id}"), None).await;
    }
}

/// Take the address that the browser came back to from who runs the command, until it is the right one.
async fn brought_back(path: &str, service: &Service, console: &mut Console<'_>) -> Step<()> {
    for _ in 0..TRIES {
        let question = format!("{} (what you paste does not show): ", show::text("sign_in.address", &[]));
        let pasted = console
            .ask(question)
            .await
            .map_err(|no| Halt::Failed(format!("nothing was saved: the address is pasted by who signs in, and {no}")))?;
        if pasted.trim().is_empty() {
            continue;
        }
        console.progress("Signing in...");
        let (status, told) = service.send("POST", path, Some(&json!({"address": pasted}))).await?;
        if status == 200 && ended(&told)? {
            return Ok(());
        }
        // Not the address of this one: why, and once more.
        if status == 400 {
            console.note(&show::error_text(&told));
        } else if status != 200 {
            return Err(Halt::Failed(show::error_text(&told)));
        }
    }
    Err(Halt::Failed("nothing was saved: begin again".into()))
}

/// Wait for a browser of this machine to end it.
async fn by_itself(path: &str, service: &Service) -> Step<()> {
    loop {
        tokio::time::sleep(LOOK).await;
        if ended(&service.ask("GET", path, None).await?)? {
            return Ok(());
        }
    }
}

/// Whether a sign-in ended well, as the service tells it; why not, when it ended without.
fn ended(told: &Value) -> Step<bool> {
    if told["state"] != "failed" {
        return Ok(told["state"] == "done");
    }
    let words = show::error_text(&json!({"error": told["code"], "params": told["params"]}));
    let said = told["params"]["text"].as_str().unwrap_or_default();
    let more = if said.is_empty() {
        String::new()
    } else {
        format!(" ({})", clean(said))
    };
    Err(Halt::Failed(format!("{words}{more}")))
}

// ---------------------------
//   how_to
// ---------------------------
/// The command that signs in again to a storage whose service does not let it in.
pub(super) fn how_to(storage: &Value, tested: &Value) -> Option<String> {
    let kind = storage["rclone_type"].as_str().unwrap_or_default();
    let shut = ["sign_in_again", "storage_auth"].iter().any(|code| tested["code"] == *code);
    let signs_in = shut && providers::find(kind).is_some_and(|provider| provider.sign_in);
    signs_in.then(|| {
        format!(
            "To sign in with a browser: quickrest change-storage {} --sign-in",
            super::fields::quoted(&show::name(storage))
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How to sign in again is told of a service that has such a page, when it does not let one in.
    #[test]
    fn how_to_sign_in_again() {
        let storage = |kind: &str| json!({"name": "My cloud", "rclone_type": kind});
        let told = |kind: &str, code: &str| how_to(&storage(kind), &json!({"state": "failed", "code": code}));
        for code in ["sign_in_again", "storage_auth"] {
            assert_eq!(
                told("drive", code).as_deref(),
                Some("To sign in with a browser: quickrest change-storage 'My cloud' --sign-in")
            );
        }
        for (kind, code) in [("drive", "rclone_failed"), ("sftp", "storage_auth"), ("", "storage_auth")] {
            assert_eq!(told(kind, code), None, "{kind} {code}");
        }
    }
}
