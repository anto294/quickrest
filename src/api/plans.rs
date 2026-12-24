//! The plans: saving, a dry run, deleting, their operations and the restic console.

use super::{
    App, Arc, BACKUP, Bytes, COMMAND, FORGET, HEADER_REAUTH, HeaderMap, ID, IntoResponse, Json, Parts, Path, Response,
    SOURCE_AUDIT, State, StatusCode, StoreError, Value, append_only, blocking, dashboard, error, error_with, history, json,
    next_run, paths, read_json, restic_error, store_error, submit, test_and_record,
};
use crate::consts::SOURCE_SCHEDULER;

// ---------------------------
//   save_new_plan
// ---------------------------
/// Add a plan.
pub(super) async fn save_new_plan(State(app): State<App>, body: Bytes) -> Response {
    write_plan(&app, None, &body, false).await
}

// ---------------------------
//   post_plan_dry_run
// ---------------------------
/// What a backup of a plan that is still being written would hold: the document's folders
/// and filters alone are read (checked as a saved plan's are), nothing is saved and no
/// repository is touched. {files, dirs, others, bytes, folders: [{path, files, dirs,
/// others, bytes}], missing: the folders that are not there, errors, unreadable: [{item,
/// error}], truncated}. A folder that is in another one of the plan says so (inside) and is not
/// counted twice in the total.
///
/// apart ({name: [pattern, ...]}) leaves nothing out: each folder then also says how much of it
/// the patterns of each name match (apart: [{names, files, bytes}], a file in one of them only),
/// so that the page can tell what leaving some of them out would save, without counting again.
///
/// The engine counts with restic's own scanner and the filters of the backup, without
/// reading a file. One at a time (dry_run_busy), at the lowest priority, for DRY_RUN_TIME
/// at most.
pub(super) async fn post_plan_dry_run(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let sources = match crate::config::sources_from_json(&data, &parts.store.roots) {
        Ok(sources) => sources,
        Err(problems) => return error_with(400, "invalid_config", &serde_json::to_value(problems).unwrap_or_default()),
    };
    let apart = match crate::config::apart_from_json(&data) {
        Ok(apart) => apart,
        Err(problems) => return error_with(400, "invalid_config", &serde_json::to_value(problems).unwrap_or_default()),
    };
    let (wanted, roots) = (sources.paths.clone(), parts.store.roots.backup.clone());
    let present = match blocking(move || paths::check_sources(&wanted, &roots)).await {
        Ok(Ok(present)) => present,
        Ok(Err(err)) => {
            return error_with(
                409,
                "invalid_config",
                &json!([{"field": "paths", "code": err.code, "params": {"path": crate::text::clip(&err.path, 200)}}]),
            );
        }
        Err(response) => return response,
    };
    let Ok(_one) = parts.turns.dry_run.place.try_acquire() else {
        return error(409, "dry_run_busy");
    };
    let mut args = sources.filter_args();
    args.extend(
        apart
            .iter()
            .flat_map(|(name, patterns)| patterns.iter().map(move |p| format!("--apart={name}={p}"))),
    );
    args.push("--".into());
    args.extend(present.iter().cloned());
    let mut scan = match parts.restic.scan(&args, parts.turns.dry_run.most()).await {
        Ok(scan) => scan,
        Err(err) => return restic_error(&err.code, &err.text),
    };
    // A folder inside another one of the plan is in the count of that one already.
    for index in 0..scan.folders.len() {
        let here = std::path::Path::new(&scan.folders[index].path);
        let outer = scan.folders.iter().map(|other| &other.path);
        let inside = outer.filter(|other| **other != scan.folders[index].path && here.starts_with(other));
        scan.folders[index].inside = inside.min_by_key(|other| other.len()).cloned().unwrap_or_default();
    }
    let outermost = || scan.folders.iter().filter(|folder| folder.inside.is_empty());
    let total = |of: fn(&crate::restic::Counted) -> u64| outermost().map(of).sum::<u64>();
    let missing: Vec<&String> = sources.paths.iter().filter(|p| !present.contains(p)).collect();
    Json(json!({
        "files": total(|c| c.files),
        "dirs": total(|c| c.dirs),
        "others": total(|c| c.others),
        "bytes": total(|c| c.bytes),
        "folders": scan.folders,
        "missing": missing,
        "errors": scan.errors,
        "unreadable": scan.unreadable,
        "truncated": scan.truncated,
    }))
    .into_response()
}

// ---------------------------
//   save_plan
// ---------------------------
/// Change a plan.
/// A change that may remove snapshots the plan kept needs the password again: the gateway
/// checks one sent with any request and says so in HEADER_REAUTH.
pub(super) async fn save_plan(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    if !ID.is_match(&id) {
        return error(404, "not_found");
    }
    let reauthenticated = headers.get(HEADER_REAUTH).is_some_and(|v| v == "1");
    write_plan(&app, Some(&id), &body, reauthenticated).await
}

// ---------------------------
//   write_plan
// ---------------------------
/// Add or change a plan, then test its repositories: a new one (or one at a new address) is created when there is none.
pub(super) async fn write_plan(app: &App, id: Option<&str>, body: &Bytes, reauthenticated: bool) -> Response {
    let parts = &app.parts;
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let named = |name: &str| parts.declared.names("plans", name);
    let before = parts.store.config();
    let current = id.and_then(|id| before.plan(id)).map(|p| p.name.as_str());
    if current.is_some_and(named) || data.get("name").and_then(Value::as_str).is_some_and(named) {
        return error(409, "managed_by_file");
    }
    let plan = match parts.store.save_plan_as(id, &data, reauthenticated).await {
        Ok(plan) => plan,
        Err(err) => return store_error(parts, err),
    };
    let tested = plan_saved(parts, &plan, &before).await;
    let status = if id.is_none() { StatusCode::CREATED } else { StatusCode::OK };
    (status, Json(json!({"plan": plan, "tested": tested}))).into_response()
}

// ---------------------------
//   plan_saved
// ---------------------------
/// After a plan is saved (from the page or the file): a change of its schedule kept, its local
/// copy dropped when it no longer needs one, its snapshots read again, and its repositories
/// tested, a new one (or one at a new address, not in before) created when there is none.
/// before is the configuration it was saved over. The tests' results.
pub async fn plan_saved(parts: &Arc<Parts>, plan: &crate::config::Plan, before: &crate::config::Config) -> Value {
    let old = before.plan(&plan.id);
    if old.map(|p| &p.schedule) != Some(&plan.schedule) {
        let (history, id, old) = (Arc::clone(&parts.history), plan.id.clone(), old.cloned());
        // A wall clock in seconds fits an i64.
        #[allow(clippy::cast_possible_truncation)]
        let now = history::now() as i64;
        let kept = blocking(move || dashboard::schedule_changed(&history, &id, old.as_ref(), now)).await;
        if !matches!(kept, Ok(Ok(()))) {
            // The plan may then be told as late until its next run.
            parts.logs.add(SOURCE_SCHEDULER, "Cannot record a changed schedule");
        }
    }
    // A plan back to folders of this machine needs its local copy no more.
    parts.engine.tidy_copies(None).await;
    let repos: Vec<(String, String)> = parts
        .store
        .config()
        .repos
        .iter()
        .filter(|r| r.plan == plan.id)
        .map(|r| (r.id.clone(), r.url.clone()))
        .collect();
    // A repository may now be somewhere else: its snapshots are read again.
    parts
        .engine
        .drop_snapshot_lists(repos.iter().map(|(id, _)| id.clone()).collect())
        .await;
    // All at the same time: servers that do not answer are waited for once, not one by one.
    let tests = repos.into_iter().map(|(repo_id, url)| async move {
        let init = before.repo(&repo_id).map(|r| &r.url) != Some(&url);
        let tested = test_and_record(parts, &repo_id, init).await;
        (repo_id, tested)
    });
    Value::Object(futures_util::future::join_all(tests).await.into_iter().collect())
}

// ---------------------------
//   delete_plan
// ---------------------------
/// Remove a plan; its snapshots stay.
pub(super) async fn delete_plan(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Some(plan) = app.parts.store.config().plan(&id)
        && app.parts.declared.names("plans", &plan.name)
    {
        return error(409, "managed_by_file");
    }
    match plan_deleted(&app.parts, &id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(err) => store_error(&app.parts, err),
    }
}

// ---------------------------
//   plan_deleted
// ---------------------------
/// Remove a plan (from the page or the file), and what it kept here: its snapshot lists, its
/// local copy. Its snapshots stay.
pub async fn plan_deleted(parts: &Arc<Parts>, id: &str) -> Result<(), StoreError> {
    let repos: Vec<String> = parts
        .store
        .config()
        .repos
        .iter()
        .filter(|r| r.plan == id)
        .map(|r| r.id.clone())
        .collect();
    parts.store.delete_plan(id).await?;
    parts.engine.drop_snapshot_lists(repos).await;
    parts.engine.tidy_copies(Some(id)).await;
    Ok(())
}

// ---------------------------
//   plan_operation
// ---------------------------
/// Run a plan's backup now, its retention alone, or a command of the restic console
/// ({args: [words], repo: one of the plan's repositories, its main one when left out}); or
/// pause it, and let its schedule run again (set_enabled). A console command that changes the
/// repository is refused here: it goes to plan_write_command, behind the password.
pub(super) async fn plan_operation(State(app): State<App>, Path((id, op)): Path<(String, String)>, body: Bytes) -> Response {
    let kind = match op.as_str() {
        "run" => BACKUP,
        "forget" => FORGET,
        "command" => return console_command(&app, &id, &body, false).await,
        "pause" | "resume" => return set_enabled(&app.parts, &id, op == "resume").await,
        _ => return error(404, "not_found"),
    };
    let config = app.parts.store.config();
    let Some(plan) = config.plan(&id).cloned() else {
        return error(404, "not_found");
    };
    if kind == FORGET && append_only(&config, &plan.id) {
        return error(409, "storage_append_only");
    }
    submit(&app.parts, kind, &plan.id, Some(&plan.id), Value::Null).await
}

// ---------------------------
//   set_enabled
// ---------------------------
/// Pause a plan, or let its schedule run again, whatever else is wrong with it
/// (Store::set_enabled): {plan, changed, next: when its schedule runs it, null for never}.
async fn set_enabled(parts: &Arc<Parts>, id: &str, enabled: bool) -> Response {
    if let Some(plan) = parts.store.config().plan(id)
        && parts.declared.names("plans", &plan.name)
    {
        return error(409, "managed_by_file");
    }
    match parts.store.set_enabled(id, enabled).await {
        Ok((plan, changed)) => {
            let next = next_run(&plan, history::now());
            Json(json!({"plan": plan, "changed": changed, "next": next})).into_response()
        }
        Err(err) => store_error(parts, err),
    }
}

// ---------------------------
//   plan_write_command
// ---------------------------
/// A command of the restic console that may change the repository (tag, forget, prune,
/// repair): its path is in REAUTH_PATHS, so the password (and code) were checked just now.
pub(super) async fn plan_write_command(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    console_command(&app, &id, &body, true).await
}

// ---------------------------
//   console_command
// ---------------------------
/// Queue a command of the restic console on one of the plan's repositories, when
/// console::check_command lets it through; one that changes the repository only when
/// reauthenticated, and written to the audit log.
pub(super) async fn console_command(app: &App, id: &str, body: &[u8], reauthenticated: bool) -> Response {
    let config = app.parts.store.config();
    let Some(plan) = config.plan(id).cloned() else {
        return error(404, "not_found");
    };
    let Ok(data) = serde_json::from_slice::<Value>(body) else {
        return error(400, "invalid_json");
    };
    let repo = data.get("repo").and_then(Value::as_str).unwrap_or(&plan.id).to_string();
    if !config.repos.iter().any(|r| r.id == repo && r.plan == plan.id) {
        return error(404, "repo_unknown");
    }
    // Every word a text: one that is not is refused, never left out of the command.
    let words: Option<Vec<String>> = data.get("args").and_then(Value::as_array).map_or_else(
        || Some(Vec::new()),
        |a| a.iter().map(|w| w.as_str().map(str::to_string)).collect(),
    );
    let Some(words) = words else {
        return error(400, "argument_not_allowed");
    };
    match crate::console::check_command(&words) {
        Ok((_, true)) if app.parts.protect => error(403, "snapshots_protected"),
        Ok((_, true)) if append_only(&config, &repo) => error(409, "storage_append_only"),
        Ok((_, true)) if !reauthenticated => error(403, "reauth_required"),
        Ok((args, true)) if crate::console::deletes_snapshots(&args) && app.parts.engine.delete_delay() > 0 => {
            error(409, "deletions_delayed")
        }
        Ok((args, writes)) => {
            if writes {
                // Debug quoting: a word cannot add a line of its own to the log.
                app.parts
                    .logs
                    .add(SOURCE_AUDIT, &format!("Console on {repo}: restic {args:?}"));
            }
            submit(&app.parts, COMMAND, &repo, Some(&plan.id), json!({"args": args})).await
        }
        Err(code) => error(400, code),
    }
}
