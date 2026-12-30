//! What a storage on OneDrive has to know beside its token: which drive, and which folder of it.
//!
//! rclone wants the ID of a drive and its type. Its own setup has the drive chosen from a list, where the personal
//! account that this was tried with had six, all of one type. Here Microsoft is asked for the one of who signed in
//! (signin.rs), and nobody has to choose.
//!
//! What a new storage asks for is the least that will do: the folder that Microsoft keeps for a program, Apps/rclone in
//! the drive. The backups go in there, and the token opens nothing else: neither the documents nor the photos, whoever
//! has it. rclone knows nothing of such a folder, but it takes the ID of the one to begin from (root_folder_id).
//!
//! A storage that is there stays where it is. Who signs in to it again has to reach the same folder: with another
//! account the backups would be out of sight, and that is told at once.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use url::Url;

use crate::notify;

/// rclone's type of it.
pub const KIND: &str = "onedrive";
/// The option with what is asked for, one word for each permission.
pub const ACCESS: &str = "access_scopes";
/// What a new storage asks for: the folder of its own, and to go on without the person.
pub const OWN_FOLDER: &str = "Files.ReadWrite.AppFolder offline_access";
/// The options that say where a storage is: the drive, and the folder of it to begin from.
pub const PLACE: [&str; 2] = [DRIVE, FOLDER];
/// The option with the ID of the drive.
const DRIVE: &str = "drive_id";
/// The option with the type of the drive.
const DRIVE_TYPE: &str = "drive_type";
/// The option with the ID of the folder to begin from: the root of the drive without it.
const FOLDER: &str = "root_folder_id";
/// The page's code for an account that does not reach the place where a storage is.
const OTHER: &str = "onedrive_other";
/// The page's code for an account that gives a program no folder of its own.
const NO_FOLDER: &str = "onedrive_no_folder";
/// The page's code for anything else.
const FAILED: &str = "sign_in_failed";
/// The largest answer read.
const ANSWER_LIMIT: usize = 256 * 1024;
/// How many times it is asked: a folder that was never there may take a moment to be made.
const TRIES: u32 = 3;
/// How long to wait in between.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 2000 });

/// The options of a storage.
type Options = BTreeMap<String, String>;
/// Why the place was not found: the page's code, and what was said.
type Why = (&'static str, String);

// ---------------------------
//   given
// ---------------------------
/// An option that has a value.
fn given<'a>(options: &'a Options, name: &str) -> Option<&'a str> {
    options.get(name).map(|value| value.trim()).filter(|value| !value.is_empty())
}

// ---------------------------
//   graph
// ---------------------------
/// The address of Microsoft Graph for a storage, as rclone has it: that of its national cloud, or of a SharePoint of its
/// own (tenant_url).
fn graph(options: &Options) -> String {
    if let Some(tenant) = given(options, "tenant_url") {
        let version = given(options, "tenant_api_version").unwrap_or("v2.0");
        return format!("{}/{}", tenant.trim_end_matches('/'), version.trim_matches('/'));
    }
    let host = match given(options, "region") {
        Some("us") => "graph.microsoft.us",
        Some("de") => "graph.microsoft.de",
        Some("cn") => "microsoftgraph.chinacloudapi.cn",
        _ => "graph.microsoft.com",
    };
    format!("https://{host}/v1.0")
}

// ---------------------------
//   in_a_folder
// ---------------------------
/// Whether what is asked for (ACCESS) is the folder of its own.
pub fn in_a_folder(asked: &str) -> bool {
    let own = OWN_FOLDER.split(' ').next().unwrap_or_default();
    asked.split_whitespace().any(|one| one.eq_ignore_ascii_case(own))
}

// ---------------------------
//   place
// ---------------------------
/// Where in OneDrive a storage is, for who signed in with this token: the options to add to its own.
pub async fn place(options: &Options, token: &str) -> Result<Options, Why> {
    let own = in_a_folder(given(options, ACCESS).unwrap_or_default());
    // The folder to ask for, where the storage is written to be or where it goes; what is not written of it; and what it
    // means when it does not open.
    let (steps, unknown, refused): (_, &[&str], _) = match (given(options, DRIVE), given(options, FOLDER)) {
        (Some(drive), Some(folder)) => (vec!["drives", drive, "items", folder], &[DRIVE_TYPE], OTHER),
        (Some(drive), None) => (vec!["drives", drive, "root"], &[DRIVE_TYPE], OTHER),
        (None, Some(folder)) => (vec!["me", "drive", "items", folder], &[DRIVE_TYPE, DRIVE], OTHER),
        (None, None) if own => {
            let steps = vec!["me", "drive", "special", "approot"];
            (steps, &[DRIVE_TYPE, DRIVE, FOLDER], NO_FOLDER)
        }
        (None, None) => (vec!["me", "drive", "root"], &[DRIVE_TYPE, DRIVE], FAILED),
    };
    let no_address = || (FAILED, "tenant_url is not an address".to_string());
    let mut address = Url::parse(&graph(options)).map_err(|_| no_address())?;
    address
        .path_segments_mut()
        .map_err(|()| no_address())?
        .pop_if_empty()
        .extend(steps);
    let token: Value = serde_json::from_str(token).unwrap_or_default();
    let folder = folder_at(&address, token["access_token"].as_str().unwrap_or_default(), refused).await?;

    let parent = &folder["parentReference"];
    let told = |name: &str| match name {
        DRIVE => &parent["driveId"],
        FOLDER => &folder["id"],
        _ => &parent["driveType"],
    };
    let found = unknown.iter().map(|name| {
        let value = told(name).as_str().filter(|value| !value.is_empty());
        let value = value.ok_or_else(|| (FAILED, format!("Microsoft did not say its {name}")))?;
        Ok(((*name).to_string(), value.to_string()))
    });
    found.collect()
}

// ---------------------------
//   folder_at
// ---------------------------
/// Ask for a folder with somebody's access, some times if need be: what Microsoft says of it, or refused and why.
async fn folder_at(address: &Url, access: &str, refused: &'static str) -> Result<Value, Why> {
    let mut why = (FAILED, String::new());
    for one in 0..TRIES {
        if one > 0 {
            tokio::time::sleep(PAUSE).await;
        }
        let asked = notify::get_json_as(address.as_str(), access, ANSWER_LIMIT).await;
        let (status, told) = asked.map_err(|err| (FAILED, err.text))?;
        if status < 300 {
            return Ok(told);
        }
        let words = told["error"]["message"].as_str().unwrap_or_default();
        let said = format!("{}: HTTP {status} {words}", address.host_str().unwrap_or_default());
        // Any other is not of the place: an access that is not taken, too many questions, a service that is down.
        let code = if matches!(status, 400 | 403 | 404) { refused } else { FAILED };
        why = (code, crate::text::clip(said.trim_end(), 300));
    }
    Err(why)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use http_body_util::Full;
    use hyper::body::Bytes;
    use hyper_util::rt::TokioIo;
    use serde_json::json;

    use super::*;

    /// What was asked: the path, and the access that it was asked with.
    pub(crate) type Asked = Arc<Mutex<Vec<(String, String)>>>;

    /// A folder as Microsoft tells it.
    pub(crate) fn folder(id: &str, drive: &str, kind: &str) -> Value {
        json!({"id": id, "name": "rclone", "parentReference": {"driveId": drive, "driveType": kind, "path": "/drive/root:/Apps"}})
    }

    /// A Microsoft Graph made up here, that gives these answers one after the other, the last one for ever: its address,
    /// and what it was asked.
    pub(crate) async fn made_up_graph(answers: Vec<(u16, Value)>) -> (String, Asked) {
        let listens = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let place = format!("http://{}", listens.local_addr().unwrap());
        let (asked, answers) = (Asked::default(), Arc::new(Mutex::new(VecDeque::from(answers))));
        let seen = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listens.accept().await {
                let (seen, answers) = (Arc::clone(&seen), Arc::clone(&answers));
                let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                    let access = request.headers().get("authorization");
                    let access = access.and_then(|access| access.to_str().ok()).unwrap_or_default();
                    seen.lock().unwrap().push((request.uri().to_string(), access.to_string()));
                    let mut left = answers.lock().unwrap();
                    let (status, body) = left.front().cloned().unwrap();
                    if left.len() > 1 {
                        left.pop_front();
                    }
                    let answer = hyper::Response::builder()
                        .status(status)
                        .body(Full::new(Bytes::from(body.to_string())));
                    async move { answer }
                });
                tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service));
            }
        });
        (place, asked)
    }

    /// Some options.
    fn options(of: &[(&str, &str)]) -> Options {
        of.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect()
    }

    /// The token of who signed in.
    const TOKEN: &str = r#"{"access_token": "at-1", "refresh_token": "rt-1"}"#;

    /// Each national cloud has its Graph, and so may a SharePoint: those of rclone.
    #[test]
    fn where_graph_is() {
        for (given, address) in [
            (options(&[]), "https://graph.microsoft.com/v1.0"),
            (options(&[("region", "global")]), "https://graph.microsoft.com/v1.0"),
            (options(&[("region", "us")]), "https://graph.microsoft.us/v1.0"),
            (options(&[("region", "de")]), "https://graph.microsoft.de/v1.0"),
            (options(&[("region", "cn")]), "https://microsoftgraph.chinacloudapi.cn/v1.0"),
            (options(&[("tenant_url", " ")]), "https://graph.microsoft.com/v1.0"),
            (
                options(&[("tenant_url", "https://a.sharepoint.com/_api/")]),
                "https://a.sharepoint.com/_api/v2.0",
            ),
            (
                options(&[
                    ("tenant_url", "https://a.sharepoint.com/_api"),
                    ("tenant_api_version", "/v2.1/"),
                    ("region", "us"),
                ]),
                "https://a.sharepoint.com/_api/v2.1",
            ),
        ] {
            assert_eq!(graph(&given), address, "{given:?}");
        }
    }

    /// A new storage is in the folder of its own, in the drive of who signed in, or in the whole of it; one that is
    /// there stays where it is, and what was written by hand is only completed.
    #[tokio::test]
    async fn finds_where_a_storage_is() {
        let own = (ACCESS, OWN_FOLDER);
        let whole = (ACCESS, "Files.ReadWrite offline_access");
        for (given, asks, found) in [
            (
                vec![own],
                "/v2.0/me/drive/special/approot",
                vec![("drive_id", "D1"), ("drive_type", "personal"), ("root_folder_id", "F!1")],
            ),
            (
                vec![(ACCESS, "offline_access  files.readwrite.appfolder")],
                "/v2.0/me/drive/special/approot",
                vec![("drive_id", "D1"), ("drive_type", "personal"), ("root_folder_id", "F!1")],
            ),
            (
                vec![whole],
                "/v2.0/me/drive/root",
                vec![("drive_id", "D1"), ("drive_type", "personal")],
            ),
            (
                vec![],
                "/v2.0/me/drive/root",
                vec![("drive_id", "D1"), ("drive_type", "personal")],
            ),
            (
                vec![
                    own,
                    ("drive_id", " D1 "),
                    ("root_folder_id", "F!1"),
                    ("drive_type", "personal"),
                ],
                "/v2.0/drives/D1/items/F!1",
                vec![("drive_type", "personal")],
            ),
            // The library of a SharePoint, by its ID; whatever is written there, it is an ID and no more of the address.
            (
                vec![("drive_id", "approot")],
                "/v2.0/drives/approot/root",
                vec![("drive_type", "personal")],
            ),
            (
                vec![("drive_id", "b!x/../y?z")],
                "/v2.0/drives/b!x%2F..%2Fy%3Fz/root",
                vec![("drive_type", "personal")],
            ),
            (
                vec![whole, ("root_folder_id", "F!1")],
                "/v2.0/me/drive/items/F!1",
                vec![("drive_id", "D1"), ("drive_type", "personal")],
            ),
        ] {
            let (place_, asked) = made_up_graph(vec![(200, folder("F!1", "D1", "personal"))]).await;
            let mut mine = options(&given);
            mine.insert("tenant_url".into(), place_);
            assert_eq!(place(&mine, TOKEN).await, Ok(options(&found)), "{given:?}");
            assert_eq!(
                *asked.lock().unwrap(),
                [(asks.to_string(), "Bearer at-1".to_string())],
                "{given:?}"
            );
        }
    }

    /// Why it was not found: what it means to who signs in, and what Microsoft said; never the token.
    #[tokio::test]
    async fn says_why_it_was_not_found() {
        let denied = json!({"error": {"code": "accessDenied", "message": "Access denied"}});
        let busy = json!({"error": {"code": "activityLimitReached", "message": "Slow down"}});
        let there = ("drive_id", "D1");
        let own = (ACCESS, OWN_FOLDER);
        for (given, answers, code, words, times) in [
            (
                vec![own],
                vec![(403, denied.clone())],
                NO_FOLDER,
                "127.0.0.1: HTTP 403 Access denied",
                3,
            ),
            (
                vec![],
                vec![(403, denied.clone())],
                FAILED,
                "127.0.0.1: HTTP 403 Access denied",
                3,
            ),
            (
                vec![own, there],
                vec![(404, denied.clone())],
                OTHER,
                "127.0.0.1: HTTP 404 Access denied",
                3,
            ),
            (
                vec![there],
                vec![(400, json!("no JSON of theirs"))],
                OTHER,
                "127.0.0.1: HTTP 400",
                3,
            ),
            // An access that is not taken, or what is of the moment, says nothing of the account.
            (
                vec![own],
                vec![(401, denied.clone())],
                FAILED,
                "127.0.0.1: HTTP 401 Access denied",
                3,
            ),
            (
                vec![there],
                vec![(401, denied.clone())],
                FAILED,
                "127.0.0.1: HTTP 401 Access denied",
                3,
            ),
            (
                vec![own, there],
                vec![(429, busy.clone())],
                FAILED,
                "127.0.0.1: HTTP 429 Slow down",
                3,
            ),
            (vec![own], vec![(503, json!({}))], FAILED, "127.0.0.1: HTTP 503", 3),
            // An answer that does not have it.
            (
                vec![own],
                vec![(200, json!({"id": "F!1"}))],
                FAILED,
                "Microsoft did not say its drive_type",
                1,
            ),
            (
                vec![],
                vec![(200, folder("F!1", "", "personal"))],
                FAILED,
                "Microsoft did not say its drive_id",
                1,
            ),
            (
                vec![own],
                vec![(200, folder("", "D1", "personal"))],
                FAILED,
                "Microsoft did not say its root_folder_id",
                1,
            ),
        ] {
            let (place_, asked) = made_up_graph(answers).await;
            let mut mine = options(&given);
            mine.insert("tenant_url".into(), place_);
            assert_eq!(place(&mine, TOKEN).await, Err((code, words.to_string())), "{given:?}");
            assert_eq!(asked.lock().unwrap().len(), times, "{words}");
        }
        // The folder is made at the first question, and may be there at the second.
        let (place_, asked) = made_up_graph(vec![(403, denied), (200, folder("F!1", "D1", "personal"))]).await;
        assert!(place(&options(&[own, ("tenant_url", &place_)]), TOKEN).await.is_ok());
        assert_eq!(asked.lock().unwrap().len(), 2);
        // Nobody answers there, or it is no place to send an access to.
        for (tenant, words) in [
            ("http://127.0.0.1:1", "127.0.0.1:1: cannot connect"),
            ("http://nas.example", "nas.example: not an https address"),
            ("ftp://nas.example", "nas.example: not an https address"),
            ("nas", "tenant_url is not an address"),
            ("mailto:somebody", "tenant_url is not an address"),
        ] {
            let (code, said) = place(&options(&[("tenant_url", tenant)]), TOKEN).await.unwrap_err();
            assert_eq!(code, FAILED);
            assert!(said.starts_with(words), "{tenant}: {said}");
        }
    }
}
