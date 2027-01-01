//! The host and the page's views of it: disk space, the system, updates, schedules in
//! words, removable disks, the declared configuration, the report, the dashboard, the
//! calendar and the folders that may be backed up.

use super::{
    App, Arc, Bytes, HashMap, History, IntoResponse, Json, MAX_STAMP, Query, Response, SOURCE_QUICKREST, State, StatusCode,
    VERSION, Value, alive, blocking, browse, checks_now, cron, dashboard, error, error_with, header, heard_all, history, json,
    query, read_json,
};

// ---------------------------
//   disk_space
// ---------------------------
/// The space of the filesystems holding folders, each (use, path): one entry per device,
/// {folders: [{use, path}], total, free}, in the order first met.
pub(super) fn disk_space(folders: &[(&'static str, String)]) -> Vec<Value> {
    let mut found: Vec<(u64, Vec<Value>, u64, u64)> = Vec::new();
    for (purpose, path) in folders {
        let Ok(stat) = nix::sys::statvfs::statvfs(path.as_str()) else {
            continue;
        };
        // The device of the folder tells mounts apart; f_fsid does not on every filesystem
        // (0 on some FUSE, NFS and overlay mounts), which would merge distinct disks.
        let Ok(meta) = std::fs::metadata(path.as_str()) else {
            continue;
        };
        let id = std::os::unix::fs::MetadataExt::dev(&meta);
        let size = stat.fragment_size();
        let total = stat.blocks().saturating_mul(size);
        let free = stat.blocks_available().saturating_mul(size);
        let folder = json!({"use": purpose, "path": path});
        match found.iter_mut().find(|(fs, ..)| *fs == id) {
            Some(entry) => entry.1.push(folder),
            None => found.push((id, vec![folder], total, free)),
        }
    }
    found
        .into_iter()
        .map(|(_, folders, total, free)| json!({"folders": folders, "total": total, "free": free}))
        .collect()
}

// ---------------------------
//   get_system
// ---------------------------
/// The health of the install: the programs' versions, how long the core runs, the proxy it goes
/// through, the space of its folders' filesystems, the size of the history and the checks made at
/// the start.
pub(super) async fn get_system(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    let (restic, rclone) = tokio::join!(parts.restic.version(), parts.rclone.version());
    let config_dir = parts.config_dir.to_string_lossy().into_owned();
    let roots = &parts.store.roots;
    // Each folder once, under its first use: QuickRest's data, its working folders, local
    // repositories, restores.
    let mut folders = vec![("config", config_dir.clone())];
    if let Some(staging) = parts.engine.staging() {
        folders.push(("staging", staging.to_string_lossy().into_owned()));
    }
    if let Some(archives) = parts.engine.archives() {
        folders.push(("downloads", archives.folder().to_string_lossy().into_owned()));
    }
    let uses = roots
        .repo
        .iter()
        .map(|p| ("repo", p))
        .chain(roots.restore.iter().map(|p| ("restore", p)));
    for (purpose, path) in uses {
        if !folders.iter().any(|(_, known)| known == path) {
            folders.push((purpose, path.clone()));
        }
    }
    let history_file = parts.config_dir.join(crate::consts::HISTORY_DB);
    // Those on a share whose server is off are named, and are not looked into.
    let all: Vec<String> = folders.iter().map(|(_, path)| path.clone()).collect();
    let silent = alive::silent_still(&all, alive::GLANCE).await;
    let (folders, silent): (Vec<_>, Vec<_>) = folders.into_iter().partition(|(_, path)| !silent.contains(path));
    let (mut disks, history_size, zone) = blocking(move || {
        let size = std::fs::metadata(history_file).map(|m| m.len()).ok();
        (disk_space(&folders), size, cron::zone())
    })
    .await
    .unwrap_or_default();
    disks.extend(silent.iter().map(|(purpose, path)| {
        let folder = json!({"use": purpose, "path": path});
        json!({"folders": [folder], "total": null, "free": null, "silent": true})
    }));
    Json(json!({
        "version": *VERSION,
        "restic": restic.ok(),
        "rclone": rclone.ok(),
        "root": nix::unistd::geteuid().is_root(),
        "host": parts.host,
        "zone": zone,
        "started": parts.started,
        "config_dir": config_dir,
        "proxy": crate::proxy::now().told(),
        "history_size": history_size,
        "disks": disks,
        "checks": checks_now(&parts),
        "broken": parts.store.broken().is_some(),
    }))
    .into_response()
}

// ---------------------------
//   post_update_check
// ---------------------------
/// Ask for the latest release now: the update state, or 502 update_check_failed.
pub(super) async fn post_update_check(State(app): State<App>) -> Response {
    match app.parts.updates.check_now().await {
        Ok(()) => Json(app.parts.updates.status()).into_response(),
        Err(text) if text == crate::updates::CHECK_OFF => error(409, "update_check_off"),
        Err(_) => error(502, "update_check_failed"),
    }
}

// ---------------------------
//   post_update_install
// ---------------------------
/// Start installing the latest release (UPDATE_FROM_UI, installs from the package repository only);
/// the service restarts when it is in. Not while a restore is under way: unlike a backup it does not go on
/// after a restart, and its files would be left half as they were.
pub(super) async fn post_update_install(State(app): State<App>) -> Response {
    if app.parts.engine.is_restoring() {
        return error(409, "update_restore");
    }
    match app.parts.updates.install().await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err((code, said)) => {
            if !said.is_empty() {
                app.parts
                    .logs
                    .add(SOURCE_QUICKREST, &format!("ERROR: the update cannot start: {said}"));
            }
            error(409, code)
        }
    }
}

// ---------------------------
//   get_cron
// ---------------------------
/// The next runs of a cron expression (server time), for the preview under each schedule field.
pub(super) async fn get_cron(Query(query): Query<HashMap<String, String>>) -> Response {
    let cron = match cron::parse(self::query(&query, "expr")) {
        Ok(cron) => cron,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": err.code, "number": crate::errors::code(err.code), "params": err.params})),
            )
                .into_response();
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    let mut at = history::now() as i64;
    let mut runs = Vec::new();
    for _ in 0..5 {
        let Some(found) = cron.next(at) else { break };
        runs.push(found);
        at = found;
    }
    Json(json!({"runs": runs})).into_response()
}

// ---------------------------
//   storage_space
// ---------------------------
/// The room of a storage, {total, free, at}: a local folder's filesystem now, an rclone
/// storage as it last told (rclone about, when the backend gives both), a disk plugged in
/// when needed as it was when last mounted (never read otherwise: that would mount it, and
/// keep it mounted); null when unknown.
pub(super) fn storage_space(
    storage: &crate::config::Storage,
    history: &History,
    disks: &crate::disks::Watch,
) -> rusqlite::Result<Value> {
    let on_disk = !storage.disk_uuid.is_empty();
    if storage.kind == "local" && (!on_disk || disks.mounted(&storage.location)) {
        let Ok(stat) = nix::sys::statvfs::statvfs(storage.location.as_str()) else {
            return Ok(Value::Null);
        };
        let size = stat.fragment_size();
        let found = json!({
            "total": stat.blocks().saturating_mul(size),
            "free": stat.blocks_available().saturating_mul(size),
            "at": history::now(),
        });
        if on_disk {
            history.set_meta(&format!("space:{}", storage.id), &found.to_string())?;
        }
        return Ok(found);
    }
    let told = history
        .get_meta(&format!("space:{}", storage.id))?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    Ok(if told.get("total").is_some() && told.get("free").is_some() {
        told
    } else {
        Value::Null
    })
}

// ---------------------------
//   get_disks
// ---------------------------
/// The disks that could hold a storage plugged in when needed, USB first, each with the
/// storage on it if one is: {disks (null without udev's database, in a container), roots
/// (REPO_ROOTS, under which its folder goes)}.
pub(super) async fn get_disks(State(app): State<App>) -> Response {
    let disks = Arc::clone(&app.parts.disks);
    let Ok(found) = tokio::task::spawn_blocking(move || disks.disks()).await else {
        return error(500, "internal_error");
    };
    let config = app.parts.store.config();
    let found = found.map(|list| {
        list.into_iter()
            .map(|disk| {
                let used = config
                    .storages
                    .iter()
                    .find(|s| s.disk_uuid.eq_ignore_ascii_case(&disk.uuid))
                    .map(|s| s.id.clone());
                let mut value = serde_json::to_value(&disk).unwrap_or_default();
                value["storage"] = json!(used);
                value
            })
            .collect::<Vec<_>>()
    });
    Json(json!({"disks": found, "roots": app.parts.store.roots.repo})).into_response()
}

// ---------------------------
//   get_containers
// ---------------------------
/// The containers of this machine that Docker and Podman tell, with the folders each keeps its
/// data in, the plans that back them up, and what the plans made for some of them leave out
/// (containers::document).
pub(super) async fn get_containers(State(app): State<App>) -> Response {
    let told = app.parts.containers.look().await;
    Json(crate::containers::document(&told, &app.parts.store.config())).into_response()
}

// ---------------------------
//   get_declared_export
// ---------------------------
/// The configuration in force as the YAML of a file of configuration as code (no secret).
pub(super) async fn get_declared_export(State(app): State<App>) -> Response {
    let config = app.parts.store.config();
    let text = crate::declared::export(&config, &config.settings.instance_name);
    ([(header::CONTENT_TYPE, "application/yaml; charset=utf-8")], text).into_response()
}

// ---------------------------
//   post_declared_apply
// ---------------------------
/// Apply the configuration as code now, for the command line alone (command_router): the file
/// CONFIG_AS_CODE names, read again; or, where it names none, once the document of another
/// ({file, document, open}: Declared::once). The status of the reading (Declared::status).
///
/// declared_elsewhere: a document was given, and the configuration comes from another file.
/// declared_unset: none was, and CONFIG_AS_CODE names no file.
pub(super) async fn post_declared_apply(State(app): State<App>, body: Bytes) -> Response {
    let given = match read_json(&body) {
        Ok(given) => given,
        Err(response) => return response,
    };
    let parts = &app.parts;
    let status = match (&parts.declared.path, given.get("document")) {
        (Some(_), None) => parts.declared.run(parts, "command").await,
        (None, Some(document)) => {
            let (file, open) = declared_file(&given);
            parts.declared.once(parts, &file, document, open).await
        }
        (Some(path), Some(_)) => {
            let problem = json!([{"field": "", "code": "declared_elsewhere", "params": {"file": path}}]);
            return error_with(409, "declared_elsewhere", &problem);
        }
        (None, None) => return error(409, "declared_unset"),
    };
    Json(status).into_response()
}

// ---------------------------
//   post_declared_check
// ---------------------------
/// What the document of a file of configuration as code would change ({file, document, open}:
/// Declared::check), for the command line alone.
pub(super) async fn post_declared_check(State(app): State<App>, body: Bytes) -> Response {
    let given = match read_json(&body) {
        Ok(given) => given,
        Err(response) => return response,
    };
    let (file, open) = declared_file(&given);
    Json(app.parts.declared.check(&app.parts, &file, &given["document"], open)).into_response()
}

/// Of the file a command read: where it is, and what is wrong when others may read it.
fn declared_file(given: &Value) -> (String, Option<String>) {
    let text = |key: &str| given[key].as_str().map(str::to_string);
    (text("file").unwrap_or_default(), text("open"))
}

// ---------------------------
//   get_report
// ---------------------------
/// The compliance report of the last days (days, 1 to rpo::MAX_DAYS, 30 by default): each
/// plan's recovery point objective and how it was kept, its backups, restore tests, checks,
/// copies and retention.
pub(super) async fn get_report(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let days = match self::query(&query, "days") {
        "" => 30,
        text => match text.parse::<i64>() {
            Ok(days) if (1..=crate::rpo::MAX_DAYS).contains(&days) => days,
            _ => return error(400, "days_invalid"),
        },
    };
    let config = app.parts.store.config();
    let history = Arc::clone(&app.parts.history);
    let disks = Arc::clone(&app.parts.disks);
    let look = move || crate::rpo::report(&config, &history, &|storage| disks.offsite(storage), history::now(), days);
    match blocking(look).await {
        Ok(Ok(report)) => Json(report).into_response(),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   get_dashboard
// ---------------------------
/// The dashboard over the last days (1 to dashboard::MAX_DAYS, 30 by default).
pub(super) async fn get_dashboard(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let days = match self::query(&query, "days") {
        "" => 30,
        text => match text.parse::<i64>() {
            Ok(days) if (1..=dashboard::MAX_DAYS).contains(&days) => days,
            _ => return error(400, "days_invalid"),
        },
    };
    let config = app.parts.store.config();
    let history = Arc::clone(&app.parts.history);
    let disks = Arc::clone(&app.parts.disks);
    let now = history::now();
    // Not of a disk that is not mounted: that would mount it (storage_space).
    let here = |storage: &&crate::config::Storage| {
        storage.kind == "local" && (storage.disk_uuid.is_empty() || disks.mounted(&storage.location))
    };
    let places: Vec<String> = config.storages.iter().filter(here).map(|one| one.location.clone()).collect();
    let silent = alive::silent_still(&places, alive::GLANCE).await;
    let found = blocking(move || {
        let mut summary = dashboard::collect(&config, &history, now, days)?;
        // The last size measured of each plan's repository, older than the range too, and
        // what it would take without compression.
        for entry in summary["plans"].as_array_mut().into_iter().flatten() {
            let id = entry["id"].as_str().unwrap_or_default().to_string();
            let stats = history
                .get_meta(&format!("stats:{id}"))?
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or(Value::Null);
            entry["size"] = stats.get("total_size").cloned().unwrap_or(Value::Null);
            entry["uncompressed"] = stats.get("total_uncompressed_size").cloned().unwrap_or(Value::Null);
        }
        // The room of each storage that can tell, for the forecast of when it is full.
        let mut space = serde_json::Map::new();
        for storage in config.storages.iter().filter(|one| !silent.contains(&one.location)) {
            let found = storage_space(storage, &history, &disks)?;
            if !found.is_null() {
                space.insert(storage.id.clone(), found);
            }
        }
        summary["space"] = Value::Object(space);
        Ok::<_, rusqlite::Error>(summary)
    })
    .await;
    match found {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(_)) => error(500, "internal_error"),
        Err(response) => response,
    }
}

// ---------------------------
//   range
// ---------------------------
/// The two times of a request about the calendar, from and to; None when they are not a range.
fn range(query: &HashMap<String, String>) -> Option<(i64, i64)> {
    let stamp = |name: &str| {
        self::query(query, name)
            .parse::<i64>()
            .ok()
            .filter(|t| (0..=MAX_STAMP).contains(t))
    };
    let (from, to) = (stamp("from")?, stamp("to")?);
    (from <= to).then_some((from, to))
}

// ---------------------------
//   get_calendar_past
// ---------------------------
/// The runs made from from to to (timestamps; at most dashboard::CALENDAR_SPAN apart).
pub(super) async fn get_calendar_past(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some((from, to)) = range(&query) else {
        return error(400, "range_invalid");
    };
    let history = Arc::clone(&app.parts.history);
    match blocking(move || dashboard::past(&history, from, to)).await {
        Ok(Ok(found)) => Json(found).into_response(),
        Ok(Err(_)) => error(500, "internal_error"),
        Err(response) => response,
    }
}

// ---------------------------
//   get_calendar
// ---------------------------
/// The scheduled runs from from to to (timestamps; at most dashboard::CALENDAR_SPAN apart).
pub(super) async fn get_calendar(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some((from, to)) = range(&query) else {
        return error(400, "range_invalid");
    };
    let config = app.parts.store.config();
    match blocking(move || dashboard::calendar(&config, from, to)).await {
        Ok(found) => Json(found).into_response(),
        Err(response) => response,
    }
}

// ---------------------------
//   get_browse
// ---------------------------
/// The subfolders of a folder inside BACKUP_ROOTS, for the path picker.
pub(super) async fn get_browse(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let (roots, disks) = (app.parts.store.roots.backup.clone(), Arc::clone(&app.parts.disks));
    let path = self::query(&query, "path").to_string();
    if let Err(silent) = heard_all(std::slice::from_ref(&path), &roots).await {
        return silent;
    }
    match blocking(move || browse(&path, &roots, |root| disks.told_by_path(root))).await {
        Ok(Ok(found)) => Json(found).into_response(),
        Ok(Err(err)) => error(400, err.code),
        Err(response) => response,
    }
}
