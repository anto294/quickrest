//! The snapshots of a repository: their list, their files and changes, downloads,
//! restores, deletions, pins, the delayed deletions, maintenance with a login typed for it,
//! and finding a file by its name.

use super::dump::Dump;
use super::idle::{IDLE, while_taken};
use super::{
    ADOPT, App, Arc, Body, Bytes, CONFIG_TAG, CancellationToken, DUMP, EXIT_OK, FIND_BATCH, FIND_PATTERN_MAX, FIND_TIME,
    FORGET, FORGET_MAX, HEADER_CLIENT, HEADER_REAUTH, HEADER_USER, HashMap, HeaderMap, HeaderValue, IntoResponse, Json,
    LS_LIMIT, MAINTAIN, MAX_LOGIN_VALUE, Method, NON_ALPHANUMERIC, PIN, PIN_TAG, PLAN_TAG_PREFIX, Parts, Path, Query, RESTORE,
    Response, ResticError, SNAPSHOT_LIST_MAX_AGE, SOURCE_AUDIT, SOURCE_QUICKREST, State, Value, append_only, blocking,
    clean_path, error, error_with, header, header_name, header_text, heard_all, history, json, latest_filter, paths, query,
    read_json, read_repo, repo_plan, repo_target, restic_error, run_error, snapshot_id, submit, test_and_record,
    utf8_percent_encode,
};
use crate::clock::younger;
use crate::deletions::SHORT_ID;
use crate::engine::ahead::made_at;
use crate::engine::undo::is_one;
use crate::restoring::{self, Request};

// ---------------------------
//   get_snapshots
// ---------------------------
/// The snapshots of a repository, newest first, as a list. With "?meta=1":
/// {"snapshots": [...], "at": when they were read from it, "cached": whether this is the
/// list kept in history.db, "damaged": the first letters of the IDs of those whose file is
/// damaged, when there are any}. The list is kept until an operation may change it, or
/// SNAPSHOT_LIST_MAX_AGE (for what changes it from outside); "?refresh=1" reads it from
/// the repository again.
pub(super) async fn get_snapshots(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let meta = self::query(&query, "meta") == "1";
    // The list alone, or with when it was read and whether it is the kept one.
    let answer = |mut list: Value, cached: bool| {
        if !meta {
            return Json(list["snapshots"].take()).into_response();
        }
        list["cached"] = json!(cached);
        Json(list).into_response()
    };
    // A disk that is away: the list read when it was last there, however old.
    if parts.engine.waits_for_disk(&id).is_some()
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
    {
        return answer(kept, true);
    }
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    if self::query(&query, "refresh") != "1"
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
        && kept["at"]
            .as_f64()
            .is_some_and(|at| younger(at, history::now(), SNAPSHOT_LIST_MAX_AGE.as_secs_f64()))
    {
        return answer(kept, true);
    }
    let generation = parts.engine.snapshot_list_generation();
    let at = history::now();
    let data = {
        let _shared = match read_repo(parts, &id, &mut target).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts.restic.snapshots(&target, &[], &CancellationToken::new()).await
    };
    let data = match data {
        Ok(data) => data,
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let plan = parts
        .store
        .config()
        .repo(&id)
        .map(|repo| repo.plan.clone())
        .unwrap_or_default();
    let known = parts.engine.known(&plan, None).await;
    let undo = parts.engine.undo_times(&plan).await;
    let mut snapshots: Vec<Value> = data
        .all
        .iter()
        .filter(|item| item.is_object())
        // The configuration's own snapshots (recovery.rs) are not a plan's backups.
        .filter(|item| {
            !item
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG))
        })
        .map(|item| {
            let mut view = snapshot_view(item);
            // One of the plan that another QuickRest made: what the retention waits for, and somebody looks for here.
            if view["plan"] == plan && known.as_ref().is_some_and(|known| known.is_elsewhere(item)) {
                view["elsewhere"] = json!(true);
            }
            // One that the retention leaves for a while, for a restore over the files to be undone.
            if view["plan"] == plan && is_one(item, &undo) {
                view["before_restore"] = json!(true);
            }
            view
        })
        .collect();
    snapshots.sort_by_cached_key(|s| std::cmp::Reverse(made_at(s)));
    let mut list = json!({"snapshots": snapshots, "at": at});
    if !data.damaged.is_empty() {
        list["damaged"] = json!(data.damaged);
    }
    parts.engine.keep_snapshot_list(&id, generation, list.clone()).await;
    answer(list, false)
}

// ---------------------------
//   snapshot_view
// ---------------------------
/// A snapshot as restic lists it, as the page shows it: the plan it belongs to (its tag)
/// and whether it is pinned (another tag of QuickRest's) apart from its other tags.
pub(super) fn snapshot_view(item: &Value) -> Value {
    let tags: Vec<&str> = item
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let plan = tags.iter().find_map(|t| t.strip_prefix(PLAN_TAG_PREFIX));
    json!({
        "id": item.get("id"),
        "short_id": item.get("short_id"),
        "time": item.get("time"),
        "host": item.get("hostname"),
        "paths": item.get("paths").cloned().unwrap_or_else(|| json!([])),
        "tags": tags
            .iter()
            .filter(|t| !t.starts_with(PLAN_TAG_PREFIX) && **t != PIN_TAG)
            .collect::<Vec<_>>(),
        "plan": plan,
        "pinned": tags.contains(&PIN_TAG),
        "summary": item.get("summary"),
    })
}

// ---------------------------
//   snapshot_and_path
// ---------------------------
/// The snapshot ID and path of the query, checked.
pub(super) fn snapshot_and_path(query: &HashMap<String, String>) -> Result<(String, String), Response> {
    let snapshot = snapshot_id(query.get("snapshot").map(String::as_str)).ok_or_else(|| error(400, "snapshot_invalid"))?;
    let path = clean_path(query.get("path").map_or("/", String::as_str)).ok_or_else(|| error(400, "path_invalid"))?;
    Ok((snapshot, path))
}

// ---------------------------
//   get_ls
// ---------------------------
/// The entries of one folder of a snapshot (not deeper), at most LS_LIMIT. A path the snapshot
/// does not hold is `path_missing`, and one that is not a folder `path_not_folder`: restic
/// prints nothing for the first and the entry alone for the second, and an empty list would say
/// of both "a folder with nothing in it".
///
/// One with a name that is not UTF-8 (restoring::untold) cannot be asked for: it is looked for in all
/// that the folder above it holds, by the name that was shown.
pub(super) async fn get_ls(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    // The kind of the path itself, which restic prints before what it holds: none when the
    // snapshot does not hold the path.
    let mut own: Option<String> = None;
    let mut on_json = |data: &Value| {
        if data.get("struct_type").and_then(Value::as_str) != Some("node") && data.get("type").is_none() {
            return;
        }
        let Some(node_path) = data.get("path").and_then(Value::as_str) else {
            return;
        };
        if node_path == path {
            own = Some(data.get("type").and_then(Value::as_str).unwrap_or_default().to_string());
            return;
        }
        if node_path
            .rsplit_once('/')
            .is_some_and(|(folder, _)| folder != path.trim_end_matches('/'))
        {
            return;
        }
        if entries.len() >= LS_LIMIT {
            truncated = true;
            return;
        }
        entries.push(json!({
            "name": data.get("name"),
            "path": node_path,
            "type": data.get("type"),
            "size": data.get("size"),
            "mtime": data.get("mtime"),
        }));
    };
    let mut args = vec!["ls".to_string(), "--json".into()];
    let from = restoring::told_above(&path);
    args.extend((from != path).then(|| "--recursive".to_string()));
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".into(), snapshot, from.to_string()]);
    let result = {
        let _shared = match read_repo(parts, &id, &mut target).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return run_error(&outcome),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    // The root has no entry of its own: every snapshot has one.
    if path != "/" {
        match own.as_deref() {
            None => return error(404, "path_missing"),
            Some("dir") => {}
            Some(_) => return error(400, "path_not_folder"),
        }
    }
    entries.sort_by_key(|e| (e["type"] != "dir", e["name"].as_str().unwrap_or_default().to_lowercase()));
    Json(json!({"path": path, "entries": entries, "truncated": truncated})).into_response()
}

// ---------------------------
//   get_diff
// ---------------------------
/// What changed from one snapshot to another (restic diff): each path added, removed or
/// modified, at most LS_LIMIT, and the counts and bytes added and removed.
pub(super) async fn get_diff(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (Some(from), Some(to)) = (
        snapshot_id(query.get("from").map(String::as_str)).filter(|s| s != "latest"),
        snapshot_id(query.get("to").map(String::as_str)).filter(|s| s != "latest"),
    ) else {
        return error(400, "snapshot_invalid");
    };
    let mut changes: Vec<Value> = Vec::new();
    let mut stats = Value::Null;
    let mut truncated = false;
    let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
        Some("change") => {
            if changes.len() >= LS_LIMIT {
                truncated = true;
                return;
            }
            changes.push(json!({"path": data.get("path"), "modifier": data.get("modifier")}));
        }
        Some("statistics") => {
            stats = json!({
                "changed_files": data.get("changed_files"),
                "added": data.get("added"),
                "removed": data.get("removed"),
            });
        }
        _ => {}
    };
    let args = ["diff".to_string(), "--json".into(), "--".into(), from, to];
    let result = {
        let _shared = match read_repo(parts, &id, &mut target).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return run_error(&outcome),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    Json(json!({"changes": changes, "truncated": truncated, "stats": stats})).into_response()
}

/// The characters of a file's name kept in the one of a download, at most.
const MAX_FILE_NAME: usize = 255;

// ---------------------------
//   download_name
// ---------------------------
/// The file name of a download, the last part of path: in plain ASCII, for what reads no other,
/// and as it is but for what no name of a file may hold on some system. Whole, as long as a
/// name may be on Linux: its end says what the file is.
pub(super) fn download_name(path: &str, archive: &str) -> (String, String) {
    let last = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("snapshot");
    let of = |keep: &dyn Fn(char) -> bool| {
        let base: String = last
            .chars()
            .map(|c| if keep(c) { c } else { '_' })
            .take(MAX_FILE_NAME)
            .collect();
        if archive.is_empty() {
            base
        } else {
            format!("{base}.{archive}")
        }
    };
    let ascii = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    // What a file system or a shell of some system reads as more than a name is not kept.
    let own = |c: char| crate::text::printable(c.encode_utf8(&mut [0; 4])) && !"\\/:*?\"<>|".contains(c);
    (of(&ascii), of(&own))
}

// ---------------------------
//   download_line
// ---------------------------
/// The audit's line for a path of a snapshot taken out of a repository, as a file or in an
/// archive, by who asks in headers. The path comes last: however long it is, who took it and
/// from where are before it.
fn download_line(repo: &str, snapshot: &str, path: &str, archive: &str, headers: &HeaderMap) -> String {
    let snapshot = match snapshot {
        "latest" => "the newest snapshot".to_string(),
        id => format!("snapshot {}", crate::text::clip(id, SHORT_ID)),
    };
    let archive = if archive.is_empty() {
        String::new()
    } else {
        format!(" as {archive}")
    };
    format!(
        "Download from {snapshot} of {repo} by {:?} from {:?}: {path:?}{archive}",
        header_name(headers, HEADER_USER),
        header_text(headers, HEADER_CLIENT)
    )
}

// ---------------------------
//   get_download
// ---------------------------
/// Stream a file of a snapshot, or a folder as a zip or tar archive (restic dump).
///
/// It goes in the audit log with its first bytes, so one stopped halfway is there too. A dump
/// that fails once started ends the answer with an error: the browser sees a broken download,
/// never a complete-looking one, and the log says why. A client that goes away stops restic.
///
/// "size" is that of a file, as the list of its folder has it: whoever takes it then sees how much is
/// left, and one that is cut off is seen as such in HTTP/1.0 too, where with no size it ends when the
/// connection does. It is believed only as far as it is true (Dump).
pub(super) async fn get_download(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    method: Method,
    asked_by: HeaderMap,
) -> Response {
    let parts = &app.parts;
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let archive = self::query(&query, "archive").to_string();
    if !["", "zip", "tar"].contains(&archive.as_str()) {
        return error(400, "archive_invalid");
    }
    let mut args = DUMP.map(String::from).to_vec();
    if !archive.is_empty() {
        args.push(format!("--archive={archive}"));
    }
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".to_string(), snapshot.clone(), path.clone()]);
    let shared = match read_repo(parts, &id, &mut target).await {
        Ok(shared) => shared.of_a_download(),
        Err(busy) => return busy,
    };
    let Ok(started) = parts.restic.read(&target, &args, &CancellationToken::new()).await else {
        return error(502, "restic_missing");
    };
    let mut dump = Dump::new(started, shared);
    let repo = parts.store.config().repo(&id).map(|r| r.name.clone()).unwrap_or_default();
    let (logs, asked) = (Arc::clone(&parts.logs), format!("{path:?} from {repo}"));
    let size = match dump.begins().await {
        // It is all here: a small file, a small archive.
        Ok(Some(size)) => Some(size),
        Ok(None) => {
            let told = self::query(&query, "size").parse().ok().filter(|_| archive.is_empty());
            told.and_then(|size| dump.expect(size))
        }
        Err((code, text)) => {
            // For who has only the browser's word that it failed.
            let said = format!("WARNING: the download of {asked} did not begin (exit {code}): {text}");
            logs.add(SOURCE_QUICKREST, &said);
            let err = ResticError::exited(&text, code, "restic_failed");
            // It is there, and a restore takes it.
            if restoring::untold(&path) && err.text.contains(crate::restic::NOT_IN_SNAPSHOT) {
                return error(404, "name_untold");
            }
            return restic_error(&err.code, &err.text);
        }
    };
    // HEAD only asks whether it is there: nothing is taken.
    if method == Method::GET {
        app.audit.write(&download_line(&repo, &snapshot, &path, &archive, &asked_by));
    }
    let (plain, name) = download_name(&path, &archive);
    let disposition = format!(
        "attachment; filename=\"{plain}\"; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Some(size) = size {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    }
    if size == Some(0) {
        return (headers, Body::empty()).into_response();
    }
    let stood_still = {
        let (logs, asked) = (Arc::clone(&logs), asked.clone());
        move || {
            logs.add(
                SOURCE_QUICKREST,
                &format!("The download of {asked} stood still for an hour, as one that is paused does: it is over"),
            );
        }
    };
    // The answer has begun when it fails: only the log can still say why.
    let broke_off = move |why: &str| {
        logs.add(SOURCE_QUICKREST, &format!("WARNING: the download of {asked} broke off{why}"));
    };
    let stream = futures_util::stream::unfold(Some((dump, broke_off)), |state| async move {
        let (mut dump, broke_off) = state?;
        match dump.next().await {
            Ok(piece) => piece.map(|piece| (Ok(piece), Some((dump, broke_off)))),
            // Never a complete-looking file: the connection breaks.
            Err(why) => {
                broke_off(&why);
                Some((Err(std::io::Error::other("it broke off")), None))
            }
        }
    });
    (headers, Body::from_stream(while_taken(stream, IDLE, stood_still))).into_response()
}

// ---------------------------
//   restore_asked
// ---------------------------
/// The restore a request asks of a repository, checked against the roots and the plan as
/// they are now (nothing made); else the answer to give.
async fn restore_asked(parts: &Parts, id: &str, body: &Bytes) -> Result<Request, Response> {
    let config = parts.store.config();
    let Some(repo) = config.repo(id) else {
        return Err(error(404, "not_found"));
    };
    let request = Request::parse(&read_json(body)?).map_err(|code| error(400, code))?;
    let (asked, plan, roots) = (request.clone(), config.plan(&repo.plan).cloned(), parts.store.roots.clone());
    let writes = [roots.restore.clone(), roots.inplace.clone()].concat();
    heard_all(&parts.engine.written_by(&request, plan.as_ref()).await, &writes).await?;
    let held = parts.engine.in_use().await.map_err(|err| error(500, err.code()))?;
    let looked = blocking(move || restoring::runs(&asked, plan.as_ref(), &roots, &held, false)).await?;
    looked.map_err(|err| error(400, err.code))?;
    // The plan's own command may mount what is away: then the restore itself looks, after it.
    let plan = config.plan(&repo.plan);
    let hooked = request.in_place() && plan.is_some_and(|plan| !plan.hooks.restore_before.is_empty());
    if !hooked
        && !request.without_disk
        && let Some((code, words)) = parts.engine.restore_away(&request, plan).await
    {
        let problem = json!([{"field": "", "code": code, "params": {"text": words}}]);
        return Err(error_with(409, code, &problem));
    }
    Ok(request)
}

// ---------------------------
//   no_backup_first
// ---------------------------
/// Why the backup asked before a restore from a copy cannot be made: the repository of the plan cannot be
/// used now, as when its storage is lost, which is what one restores from a copy for. Asked of it here, in a
/// moment: that backup would go on trying for minutes, with somebody who waits.
async fn no_backup_first(parts: &Arc<Parts>, id: &str) -> Option<Response> {
    let config = parts.store.config();
    let copy = config.repo(id).filter(|repo| repo.id != repo.plan)?;
    let (plan, main) = (config.plan(&copy.plan)?, config.repo(&copy.plan)?);
    if parts.engine.nothing_there(plan).await {
        return None;
    }
    let tested = test_and_record(parts, &main.id, false).await;
    let code = match tested["waiting"].as_str() {
        Some(waiting) => waiting,
        None if tested["state"] == "ok" => return None,
        None => tested["code"].as_str().unwrap_or("restic_failed"),
    };
    let problem = json!([{"field": main.name, "code": code, "params": tested["params"]}]);
    Some(error_with(409, "restore_no_backup_first", &problem))
}

// ---------------------------
//   post_restore
// ---------------------------
/// Queue a restore of paths of a snapshot (restoring.rs): into a new folder, into a
/// folder chosen, or back where the files were.
///
/// One that may write over files needs the password again: the gateway checks one sent
/// with any request and says so in HEADER_REAUTH (and, with four eyes on, has another
/// admin approve the very request first).
pub(super) async fn post_restore(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let parts = &app.parts;
    // Refused here and now; the engine checks it all again when it runs.
    let request = match restore_asked(parts, &id, &body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.writes_over() {
        if headers.get(HEADER_REAUTH).is_none_or(|v| v != "1") {
            return error(403, "reauth_required");
        }
        if request.backup_first
            && let Some(refused) = no_backup_first(parts, &id).await
        {
            return refused;
        }
        let name = parts.store.config().repo(&id).map(|r| r.name.clone()).unwrap_or_default();
        parts.logs.add(
            SOURCE_AUDIT,
            &format!(
                "Restore of snapshot {} of {name} over existing files ({}, existing files: {}{}) asked by {:?}: {}",
                request.snapshot,
                if request.in_place() {
                    "where they were"
                } else {
                    "into a folder"
                },
                request.existing.name(),
                if request.without_disk {
                    ", though the disk is not mounted"
                } else {
                    ""
                },
                header_name(&headers, HEADER_USER),
                crate::text::one_line(&request.shown()),
            ),
        );
    }
    // Kept with it: who may only restore may stop this one.
    let mut asked = request.document();
    asked["by"] = json!(header_name(&headers, HEADER_USER));
    submit(parts, RESTORE, &id, None, asked).await
}

// ---------------------------
//   post_restore_preview
// ---------------------------
/// What a restore would do, with nothing written (restic's dry run): how many files it
/// would add, replace, delete and leave, the bytes it would write and the bytes free where
/// it writes, and the first LS_LIMIT changes as {action, path}.
///
/// One at a time, within PREVIEW_TIME: a preview stopped there says so (partial), with
/// what it had counted. "spared" names what a rollback leaves though the snapshot does not
/// hold it: folders with files the plan's backups leave out.
pub(super) async fn post_restore_preview(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let request = match restore_asked(parts, &id, &body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Ok(_one) = parts.turns.preview.place.try_acquire() else {
        return error(409, "preview_busy");
    };
    let config = parts.store.config();
    let plan_id = repo_plan(parts, &id);
    let (asked, plan, roots) = (request.clone(), config.plan(&plan_id).cloned(), parts.store.roots.clone());
    let Ok(held) = parts.engine.in_use().await else {
        return error(500, "internal_error");
    };
    let runs = match blocking(move || restoring::runs(&asked, plan.as_ref(), &roots, &held, false)).await {
        Ok(Ok(runs)) => runs,
        Ok(Err(err)) => return error(400, err.code),
        Err(response) => return response,
    };
    let _shared = match read_repo(parts, &id, &mut target).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let deadline = tokio::time::Instant::now() + parts.turns.preview.most();
    let mut seen = Preview::default();
    let mut partial = false;
    let mut spared_all: Vec<String> = Vec::new();
    let cancel = CancellationToken::new();
    let keeps = parts.engine.keeps_what_is_there(&target, &plan_id, &request, &runs, &cancel);
    match tokio::time::timeout_at(deadline, keeps).await {
        // What the restore makes first is counted below all the same.
        Ok(Ok(_)) => {}
        Ok(Err(err)) => return restic_error(err.code(), err.text()),
        // What takes longer than that is told by the restore.
        Err(_) => cancel.cancel(),
    }
    'runs: for run in &runs {
        // A run that deletes is first asked what it would delete, as the restore itself
        // does (Engine::sparing): what the backups leave out is kept, and shown as kept.
        let mut run = run.clone();
        let (of, cancel) = ((request.snapshot.as_str(), plan_id.as_str()), CancellationToken::new());
        let names = match tokio::time::timeout_at(deadline, parts.engine.names_to_keep(&target, of, &run, &cancel)).await {
            Ok(Ok(names)) => names,
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                partial = true;
                break;
            }
        };
        if let Some(mut spared) = restoring::Spared::of(&run, names) {
            let told = run.excludes.len();
            for pass in 0.. {
                if pass == restoring::SPARE_PASSES {
                    return error(400, "restore_rollback_filters");
                }
                spared.pass();
                run.excludes.truncate(told);
                run.excludes.extend(spared.excludes());
                let args = run.deletions_args(&request.snapshot, &plan_id);
                let cancel = CancellationToken::new();
                let mut on_json = |data: &Value| spared.line(data);
                let work = parts
                    .restic
                    .run(&target, &args, Some(&mut on_json), None, None, false, &cancel);
                match tokio::time::timeout_at(deadline, work).await {
                    Ok(Ok(outcome)) if outcome.exit_code == EXIT_OK => {}
                    Ok(Ok(outcome)) => return run_error(&outcome),
                    Ok(Err(err)) => return restic_error(&err.code, &err.text),
                    Err(_) => {
                        cancel.cancel();
                        partial = true;
                        break 'runs;
                    }
                }
                if !spared.grew() {
                    break;
                }
            }
            let kept = spared.paths();
            if kept.len() > restoring::SPARED_MAX {
                return error(400, "restore_rollback_filters");
            }
            spared_all.extend(kept.into_iter().filter(|path| !spared.is_named(path)));
        }
        let args = run.args(&request.snapshot, &plan_id, true);
        let cancel = CancellationToken::new();
        let mut on_json = |data: &Value| seen.line(data, &run.target);
        let work = parts
            .restic
            .run(&target, &args, Some(&mut on_json), None, None, false, &cancel);
        match tokio::time::timeout_at(deadline, work).await {
            Ok(Ok(outcome)) if outcome.exit_code == EXIT_OK => {}
            Ok(Ok(outcome)) => return run_error(&outcome),
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                partial = true;
                break;
            }
        }
        let (folder, passed) = (run.target.clone(), seen.passed);
        if blocking(move || restoring::was_empty(&run, passed)).await.unwrap_or(false) {
            return restic_error(restoring::ROLLBACK_EMPTY, &folder);
        }
    }
    let folder = std::path::PathBuf::from(runs.first().map(|r| r.target.clone()).unwrap_or_default());
    let free = blocking(move || paths::free_space(&folder)).await.ok().flatten();
    Json(json!({
        "add": seen.add,
        "replace": seen.replace,
        "delete": seen.delete,
        "same": seen.same,
        "bytes": seen.bytes,
        "free": free,
        "changes": seen.changes,
        "truncated": seen.truncated,
        "partial": partial,
        "spared": spared_all,
        "untouched": runs.iter().flat_map(|run| &run.apart).collect::<Vec<_>>(),
    }))
    .into_response()
}

// ---------------------------
//   Preview
// ---------------------------
/// What the dry runs of a restore said so far.
#[derive(Default)]
struct Preview {
    /// Files and folders that would be made.
    add: u64,
    /// Files whose content or metadata would be written again.
    replace: u64,
    /// Files and folders that would be deleted.
    delete: u64,
    /// Files left as they are.
    same: u64,
    /// The bytes that would be written.
    bytes: u64,
    /// The files and folders that the last one went through.
    passed: u64,
    /// The first changes, each {action, path}.
    changes: Vec<Value>,
    /// Whether there were more changes than LS_LIMIT.
    truncated: bool,
}

// ---------------------------
//   Preview impl
// ---------------------------
impl Preview {
    /// Take one line of a dry run that writes into target.
    ///
    /// restic names what it would restore from the folder it starts from, and what it would
    /// delete by its whole path. It says "restored" of every folder on the way, there or
    /// not, since it writes their owner and times again: a folder that is there is not a
    /// change worth showing, and is left out.
    fn line(&mut self, data: &Value, target: &str) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
        match text("message_type") {
            "summary" => {
                self.bytes += data.get("bytes_restored").and_then(Value::as_u64).unwrap_or(0);
                self.passed = restoring::passed(data);
            }
            "verbose_status" => {
                let item = text("item");
                let path = if text("action") == "deleted" {
                    item.to_string()
                } else {
                    format!("{}/{}", target.trim_end_matches('/'), item.trim_start_matches('/'))
                };
                let action = match text("action") {
                    "restored" if paths::real_folder(&path) => return,
                    "restored" => {
                        self.add += 1;
                        "add"
                    }
                    "updated" => {
                        self.replace += 1;
                        "replace"
                    }
                    "deleted" => {
                        self.delete += 1;
                        "delete"
                    }
                    _ => {
                        self.same += 1;
                        return;
                    }
                };
                if self.changes.len() < LS_LIMIT {
                    self.changes.push(json!({"action": action, "path": path}));
                } else {
                    self.truncated = true;
                }
            }
            _ => {}
        }
    }
}

// ---------------------------
//   get_restore_folders
// ---------------------------
/// The folders in a folder of RESTORE_INPLACE_ROOTS (the roots themselves without
/// "?path="), for the page's choice of where to restore: names only.
pub(super) async fn get_restore_folders(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let (roots, disks) = (app.parts.store.roots.inplace.clone(), Arc::clone(&app.parts.disks));
    let path = self::query(&query, "path").to_string();
    if let Err(silent) = heard_all(std::slice::from_ref(&path), &roots).await {
        return silent;
    }
    match blocking(move || paths::folders_in(&path, &roots, |root| disks.told_by_path(root))).await {
        Ok(Ok(found)) => Json(found).into_response(),
        Ok(Err(err)) => error(400, err.code),
        Err(response) => response,
    }
}

// ---------------------------
//   post_forget_snapshots
// ---------------------------
/// Queue the removal of snapshots chosen in the page (refused with PROTECT_SNAPSHOTS); with a
/// delay of deletions, write it down instead, due then, and say so ({delayed, due}).
pub(super) async fn post_forget_snapshots(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parts = &app.parts;
    if parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids = data.get("snapshots").and_then(Value::as_array).cloned().unwrap_or_default();
    if ids.is_empty() || ids.len() > FORGET_MAX {
        return error(400, "snapshots_invalid");
    }
    let checked: Option<Vec<String>> = ids
        .iter()
        .map(|i| snapshot_id(i.as_str()).filter(|s| s != "latest"))
        .collect();
    let Some(checked) = checked else {
        return error(400, "snapshot_invalid");
    };
    let delay = parts.engine.delete_delay();
    if delay == 0 {
        return submit(parts, FORGET, &id, None, json!({"snapshots": checked})).await;
    }
    let who = header_name(&headers, HEADER_USER);
    match parts
        .engine
        .deletions
        .ask(&id, &checked, &who, crate::deletions::now(), delay)
        .await
    {
        Ok((added, due)) => {
            let repo = parts.store.config().repo(&id).cloned();
            if let Some(repo) = repo.filter(|_| added > 0) {
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "Deletion of {added} snapshots of {} by {who:?} waits until {}",
                        repo.name,
                        crate::deletions::local_time(due)
                    ),
                );
                parts.engine.delayed(&repo, added, due, false);
            }
            Json(json!({"delayed": added, "due": due})).into_response()
        }
        Err(failure) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: deletions not written down: {}", failure.text),
            );
            error(if failure.code == "deletions_full" { 409 } else { 500 }, failure.code)
        }
    }
}

// ---------------------------
//   post_pin_snapshot
// ---------------------------
/// Queue the pinning of a snapshot ({snapshot}): no retention removes it and it is not
/// deleted by hand, in every repository of its plan, until it is unpinned. It keeps more,
/// never less: for whoever may run the plan's operations.
pub(super) async fn post_pin_snapshot(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_pin(&app.parts, &id, &headers, &body, true).await
}

// ---------------------------
//   post_unpin_snapshot
// ---------------------------
/// Queue the unpinning of a snapshot ({snapshot}): the retention may remove it at its next
/// run. Its path is in REAUTH_PATHS, as every change that lets snapshots go.
pub(super) async fn post_unpin_snapshot(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    set_pin(&app.parts, &id, &headers, &body, false).await
}

// ---------------------------
//   set_pin
// ---------------------------
/// Queue a snapshot's pin or unpin, noted in the audit log. Refused with PROTECT_SNAPSHOTS
/// and on a storage that refuses deletions: nothing is forgotten there, and restic writes
/// a snapshot with another tag as a new one, removing the old.
pub(super) async fn set_pin(parts: &Parts, id: &str, headers: &HeaderMap, body: &Bytes, pinned: bool) -> Response {
    let Some(repo) = parts.store.config().repo(id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(snapshot) = snapshot_id(data.get("snapshot").and_then(Value::as_str)).filter(|s| s != "latest") else {
        return error(400, "snapshot_invalid");
    };
    let who = header_name(headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "Snapshot {snapshot} of {} {} by {who:?}",
            repo.name,
            if pinned { "pinned" } else { "unpinned" }
        ),
    );
    submit(parts, PIN, id, None, json!({"snapshot": snapshot, "pinned": pinned})).await
}

// ---------------------------
//   post_adopt_snapshots
// ---------------------------
/// Queue the adoption of the snapshots a plan did not make (an imported repository's):
/// they become the plan's, so its retention counts them, and may remove them. Its path is
/// in REAUTH_PATHS, as every change that lets snapshots go; noted in the audit log.
pub(super) async fn post_adopt_snapshots(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let parts = &app.parts;
    let Some(repo) = parts.store.config().repo(&id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let who = header_name(&headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Snapshots of {} not made by its plan made the plan's by {who:?}", repo.name),
    );
    submit(parts, ADOPT, &id, None, Value::Null).await
}

// ---------------------------
//   deletions_waiting
// ---------------------------
/// For the status: how many deletions wait, and when the first is due.
pub(super) fn deletions_waiting(parts: &Parts) -> Value {
    let (waiting, next) = parts.engine.deletions.waiting();
    json!({"waiting": waiting, "next": next})
}

// ---------------------------
//   get_deletions
// ---------------------------
/// The deletions that wait ({delay, forced, deletions: [...]}), the first due first. A
/// token kept to some plans is refused (roles::in_scope): the list is of every plan.
pub(super) async fn get_deletions(State(app): State<App>) -> Response {
    let parts = &app.parts;
    let list = parts.engine.deletions.list();
    Json(json!({
        "delay": parts.engine.delete_delay(),
        "forced": parts.engine.delete_delay_forced().is_some(),
        "deletions": list,
    }))
    .into_response()
}

// ---------------------------
//   post_keep_deletions
// ---------------------------
/// Keep the snapshots of some deletions that wait ({ids}): written to the audit log, one
/// line each, and one for each other repository of the plan where the same backup is kept with it.
/// How many of those asked for were kept; not_found when none was waiting.
pub(super) async fn post_keep_deletions(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids: Vec<String> = data
        .get("ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > crate::deletions::MAX_DELETIONS {
        return error(400, "deletions_invalid");
    }
    let who = header_name(&headers, HEADER_USER);
    match parts.engine.deletions.keep(&ids, &who).await {
        Ok(kept) if kept.is_empty() => error(404, "not_found"),
        Ok(kept) => {
            let config = parts.store.config();
            for (repo, snapshot, _) in &kept {
                let name = config.repo(repo).map_or(repo.as_str(), |r| r.name.as_str());
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!("Snapshot {snapshot} of {name} kept by {who:?}: not deleted"),
                );
            }
            Json(json!({"kept": kept.iter().filter(|(_, _, asked)| *asked).count()})).into_response()
        }
        Err(err) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: the list of deletions was not saved: {err}"),
            );
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   post_maintain
// ---------------------------
/// Queue the maintenance of a repository on an append-only storage ({login: {name: value},
/// address, retention, prune}): the login is typed now and kept in memory only. Its path is
/// in REAUTH_PATHS, and it goes to the audit log (never the login).
pub(super) async fn post_maintain(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let config = parts.store.config();
    if config.repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if !append_only(&config, &id) {
        return error(409, "not_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    // An rclone storage's login may be a private key: longer than a password, on more than one
    // line until it is put as the storage's own is kept.
    let storage = config.repo(&id).and_then(|repo| config.storage(&repo.storage));
    let rclone_type = storage.filter(|s| s.kind == "rclone").map(|s| s.rclone_type.as_str());
    let mut login = serde_json::Map::new();
    for (name, value) in data.get("login").and_then(Value::as_object).into_iter().flatten() {
        let Some(value) = value.as_str() else {
            return error(400, "login_invalid");
        };
        let named = name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        let (value, valid) = if let Some(kind) = rclone_type {
            let value = crate::config::rclone_secret_value(kind, name, value);
            let valid = crate::config::check_rclone_secret(&value);
            (value, valid)
        } else {
            let valid = value.len() <= MAX_LOGIN_VALUE && crate::text::printable(value);
            (value.to_string(), valid)
        };
        if !named || !valid {
            return error(400, "login_invalid");
        }
        login.insert(name.clone(), json!(value));
    }
    let address = data
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if !address.is_empty() && crate::config::maintenance_address_problem(&address).is_some() {
        return error(400, "location_invalid");
    }
    let flag = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(false);
    let (retention, prune) = (flag("retention"), flag("prune"));
    if !retention && !prune {
        return error(400, "maintenance_empty");
    }
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Maintenance of {id} queued (retention: {retention}, prune: {prune})"),
    );
    let params = json!({"login": login, "address": address, "retention": retention, "prune": prune});
    submit(parts, MAINTAIN, &id, None, params).await
}

// ---------------------------
//   find_patterns
// ---------------------------
/// The patterns restic find gets for what was typed: a name part becomes *part*, a glob stays; None
/// when unusable.
///
/// restic refuses a broken pattern, and a name may well hold what breaks one ("report
/// [draft"): a `[` that opens no set, and a `\` that is not before a character it makes
/// plain, are taken as themselves. So it may hold what is a set too ("photo[1].jpg", as browsers name
/// a second download): then it is looked for both ways, as a set and as it is written.
pub(super) fn find_patterns(typed: &str) -> Option<Vec<String>> {
    let typed = typed.trim();
    if typed.is_empty() || typed.chars().count() > FIND_PATTERN_MAX || typed.chars().any(char::is_control) {
        return None;
    }
    let typed: Vec<char> = typed.chars().collect();
    let read = |sets: bool| {
        let (mut pattern, mut glob, mut at) = (String::new(), false, 0);
        while at < typed.len() {
            let taken = match typed[at] {
                '[' => set_length(&typed[at..]).filter(|_| sets),
                '\\' => typed.get(at + 1).filter(|c| "*?[\\".contains(**c)).map(|_| 2),
                _ => Some(1),
            };
            if taken.is_none() {
                pattern.push('\\');
            }
            glob |= matches!(typed[at], '*' | '?' | '[') && taken.is_some();
            let next = at + taken.unwrap_or(1);
            pattern.extend(&typed[at..next]);
            at = next;
        }
        if glob { pattern } else { format!("*{pattern}*") }
    };
    let mut patterns = vec![read(true), read(false)];
    patterns.dedup();
    Some(patterns)
}

// ---------------------------
//   set_length
// ---------------------------
/// The length of the set (`[a-z]`) at the start of p; None when it is not one restic takes.
/// A `/` ends it: restic matches a pattern one name of the path at a time.
fn set_length(p: &[char]) -> Option<usize> {
    let inside = p.split(|c| *c == '/').next().unwrap_or(p);
    let mut k = if inside.get(1) == Some(&'^') { 2 } else { 1 };
    let mut first = true;
    while first || *inside.get(k)? != ']' {
        first = false;
        (_, _, k) = set_range(inside, k)?;
    }
    Some(k + 1)
}

// ---------------------------
//   set_range
// ---------------------------
/// What a set takes at k: a character, or a range (`a-z`), as its first and last, and where
/// the next starts; None where Go's pattern is broken (a bare `-` or `]`, or nothing left).
fn set_range(p: &[char], k: usize) -> Option<(char, char, usize)> {
    /// One character at k, escaped or not, and where the next starts.
    fn one(p: &[char], k: usize) -> Option<(char, usize)> {
        match *p.get(k)? {
            '\\' => p.get(k + 1).map(|c| (*c, k + 2)),
            '-' | ']' => None,
            c => Some((c, k + 1)),
        }
    }
    let (low, next) = one(p, k)?;
    if p.get(next) == Some(&'-') {
        let (high, next) = one(p, next + 1)?;
        return Some((low, high, next));
    }
    Some((low, low, next))
}

// ---------------------------
//   name_matches
// ---------------------------
/// Whether name matches a glob, in any case, as restic matches a pattern on one name (Go's
/// filepath.Match): `*`, `?`, `[set]` with ranges, `[^set]` (only `^` negates: `!` is a
/// character), and a backslash taking the next character as it is. A broken pattern
/// (an open `[`, a `\` at the end) matches nothing: restic refuses it.
///
/// One pass with a single point to go back to (the last *): time in O(pattern × name),
/// whatever the pattern, so no search can be made to spin.
pub(super) fn name_matches(pattern: &str, name: &str) -> bool {
    /// The length of the item at the start of p, and whether it takes c (one char); None
    /// when the pattern is broken there.
    fn item(p: &[char], c: char) -> Option<(usize, bool)> {
        match p[0] {
            '?' => Some((1, true)),
            '\\' => p.get(1).map(|e| (2, *e == c)),
            '[' => {
                let negated = p.get(1) == Some(&'^');
                let mut k = if negated { 2 } else { 1 };
                let mut hit = false;
                let mut first = true;
                loop {
                    if !first && *p.get(k)? == ']' {
                        return Some((k + 1, hit != negated));
                    }
                    first = false;
                    let (low, high, next) = set_range(p, k)?;
                    hit |= (low..=high).contains(&c);
                    k = next;
                }
            }
            x => Some((1, x == c)),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            pi += 1;
            back = Some((pi, ni));
            continue;
        }
        if pi < p.len() {
            let Some((len, takes)) = item(&p[pi..], n[ni]) else {
                return false;
            };
            if takes {
                pi += len;
                ni += 1;
                continue;
            }
        }
        match back {
            Some((star_p, star_n)) => {
                pi = star_p;
                ni = star_n + 1;
                back = Some((star_p, star_n + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

// ---------------------------
//   get_find
// ---------------------------
/// The files and folders whose name matches pattern (any case) in the snapshots of a
/// repository, newest first, at most LS_LIMIT; truncated when the search stopped early.
///
/// restic find is asked FIND_BATCH snapshots at a time, so a broad pattern stops once it
/// has enough (or after FIND_TIME) instead of reading every snapshot. restic also matches
/// a pattern without / against every folder of a path (all of ~/Documents for "doc"):
/// only the entries whose own name matches are kept. Each: {path, type, size, mtime,
/// snapshot}; the configuration's own snapshots are left out.
pub(super) async fn get_find(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let mut target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(patterns) = find_patterns(self::query(&query, "pattern")) else {
        return error(400, "pattern_invalid");
    };
    // The whole search keeps to FIND_TIME, the wait for the repository and its list included.
    let deadline = tokio::time::Instant::now() + FIND_TIME;
    let _shared = match read_repo(parts, &id, &mut target).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let cancel = CancellationToken::new();
    let listed = match tokio::time::timeout_at(deadline, parts.restic.snapshots(&target, &[], &cancel)).await {
        Ok(Ok(listed)) => listed,
        Ok(Err(err)) => return restic_error(&err.code, &err.text),
        Err(_) => {
            cancel.cancel();
            return Json(json!({"found": [], "snapshots": [], "truncated": true})).into_response();
        }
    };
    let mut snapshots: Vec<(Option<jiff::Timestamp>, String)> = listed
        .all
        .iter()
        .filter(|s| !s["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG)))
        .filter_map(|s| Some((made_at(s), s["id"].as_str()?.to_string())))
        .collect();
    snapshots.sort_unstable_by(|a, b| b.cmp(a));
    let own_name = !patterns[0].contains('/');
    let mut found = Vec::new();
    let mut truncated = false;
    'batches: for batch in snapshots.chunks(FIND_BATCH) {
        let mut args = vec!["find".to_string(), "--ignore-case".to_string()];
        args.extend(batch.iter().map(|(_, id)| format!("--snapshot={id}")));
        args.push("--".to_string());
        args.extend(patterns.iter().cloned());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let data = match tokio::time::timeout_at(deadline, parts.restic.json(&target, &args, &cancel)).await {
            Ok(Ok(data)) => data,
            // Too many matches in these snapshots, or no time left: what was found so far.
            Ok(Err(err)) if err.code == "restic_output_too_large" => {
                truncated = true;
                break;
            }
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                truncated = true;
                break;
            }
        };
        // restic answers per snapshot, in its own order: newest first, as the batch is.
        let mut answers: Vec<&Value> = data.as_array().into_iter().flatten().collect();
        let rank = |answer: &Value| {
            let id = answer["snapshot"].as_str().unwrap_or_default();
            batch
                .iter()
                .position(|(_, full)| full.starts_with(id) || id.starts_with(full.as_str()))
        };
        answers.sort_by_key(|answer| rank(answer));
        for snapshot in answers {
            // Its full ID, as the list gives it, whichever form restic answered with.
            let Some(full) = rank(snapshot).map(|at| batch[at].1.clone()) else {
                continue;
            };
            for item in snapshot.get("matches").and_then(Value::as_array).into_iter().flatten() {
                let path = item.get("path").and_then(Value::as_str).unwrap_or_default();
                let name = path.rsplit('/').next().unwrap_or(path);
                if own_name && !patterns.iter().any(|pattern| name_matches(pattern, name)) {
                    continue;
                }
                if found.len() >= LS_LIMIT {
                    truncated = true;
                    break 'batches;
                }
                found.push(json!({
                    "path": item.get("path"),
                    "type": item.get("type"),
                    "size": item.get("size"),
                    "mtime": item.get("mtime"),
                    "snapshot": full,
                }));
            }
        }
    }
    // The snapshots the matches are in, newest first, as the list of snapshots gives them:
    // read now, with the search, never an older kept list that would miss the newest.
    let mut seen: Vec<&str> = found.iter().filter_map(|f| f["snapshot"].as_str()).collect();
    seen.sort_unstable();
    seen.dedup();
    let mut matched: Vec<Value> = listed
        .all
        .iter()
        .filter(|s| s["id"].as_str().is_some_and(|id| seen.binary_search(&id).is_ok()))
        .map(snapshot_view)
        .collect();
    matched.sort_by_cached_key(|s| std::cmp::Reverse(made_at(s)));
    Json(json!({"found": found, "snapshots": matched, "truncated": truncated})).into_response()
}
