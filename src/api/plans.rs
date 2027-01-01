//! The plans: saving, a dry run, deleting, their operations and the restic console.

use super::{
    App, Arc, BACKUP, Bytes, COMMAND, CancellationToken, FORGET, HEADER_REAUTH, HashMap, HeaderMap, ID, IntoResponse, Json,
    Parts, Path, RECOVERY, Response, SOURCE_AUDIT, State, StatusCode, StoreError, Value, alive, append_only, blocking,
    dashboard, error, error_with, history, json, next_run, paths, read_json, read_repo, repo_target, restic_error,
    store_error, submit, test_and_record,
};
use crate::config::{clean_path, within};
use crate::consts::SOURCE_SCHEDULER;
use crate::ground::{self, Ground, Shared};
use crate::held::Files;
use crate::restoring;

/// The folders of a plan whose disks are looked for, at most: those a plan may have.
const GROUND_FOLDERS: usize = 100;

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
/// others, bytes}], missing: the folders that are not there, links: [{path, to}], those that are
/// links and would be backed up as such, with where they lead (paths::links_alone), repositories:
/// [{path, plan, left_out}], those of this machine that are in the folders (held.rs), made_up: the folders
/// in them that a backup leaves out, for the system makes up what they have (ground::made_up), other_disks: the
/// folders in them of which a plan that stays on the disk of its folders has nothing, since they are on another, errors,
/// unreadable: [{item, error}], silent: the folders, and the shares in them, that do not answer (alive.rs) and are not
/// counted, truncated}. A folder that is in another one of the plan says so
/// (inside) and is not counted twice in the total.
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
    // Its own repository is left out, as by its backups; a new plan has none yet.
    let mut files = Files {
        id: data["id"].as_str().unwrap_or_default().to_string(),
        folders: sources.paths.clone(),
        excludes: sources.excludes.clone(),
        iexcludes: sources.iexcludes.clone(),
    };
    let mut all = sources.paths.clone();
    all.extend(parts.engine.shares_in(files.clone()).await);
    let silent = alive::silent(&all, alive::BRIEF).await;
    let wanted: Vec<String> = sources.paths.iter().filter(|path| !silent.contains(path)).cloned().collect();
    if wanted.is_empty() {
        let problem = json!([{"field": "paths", "code": alive::SILENT, "params": {"path": silent.join(", ")}}]);
        return error_with(409, "invalid_config", &problem);
    }
    let roots = parts.store.roots.backup.clone();
    let look = move || paths::check_sources(&wanted, &roots).map(|present| (paths::links_alone(&present), present));
    let (links, present) = match blocking(look).await {
        Ok(Ok(found)) => found,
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
    args.extend(silent.iter().map(|path| format!("--exclude={}", restoring::literal(path))));
    files.folders.clone_from(&present);
    let made_up = parts.engine.made_up_in(files.clone()).await;
    let held = parts.engine.repositories_in(files).await;
    let left_out = held.iter().filter(|held| held.left_out);
    args.extend(left_out.map(|held| format!("--exclude={}", restoring::literal(&held.path))));
    args.extend(made_up.iter().map(|place| format!("--exclude={}", place.pattern())));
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
    let gone = |path: &&String| !present.contains(path) && !silent.contains(path);
    let missing: Vec<&String> = sources.paths.iter().filter(gone).collect();
    // A share inside them is not backed up at all by a plan that stays on the disk of its folders.
    let of_it = |path: &&String| sources.paths.contains(path) || !sources.one_file_system;
    let (uncounted, on_others): (Vec<&String>, Vec<&String>) = silent.iter().partition(of_it);
    let mut others: Vec<&String> = scan.other_disks.iter().chain(on_others).collect();
    // The first ones are named: /home before /boot/grub2/x86_64-efi.
    others.sort_by_key(|path| (path.matches('/').count(), *path));
    Json(json!({
        "files": total(|c| c.files),
        "dirs": total(|c| c.dirs),
        "others": total(|c| c.others),
        "bytes": total(|c| c.bytes),
        "folders": scan.folders,
        "missing": missing,
        "links": links_told(&links),
        "repositories": held,
        "made_up": made_up.iter().map(|place| &place.path).collect::<Vec<_>>(),
        "other_disks": others,
        "errors": scan.errors,
        "unreadable": scan.unreadable,
        "silent": uncounted,
        "truncated": scan.truncated,
    }))
    .into_response()
}

/// What paths::links_alone gives, as the page and the command line are told it.
fn links_told(links: &[(String, String)]) -> Value {
    json!(
        links
            .iter()
            .map(|(path, to)| json!({"path": path, "to": to}))
            .collect::<Vec<_>>()
    )
}

// ---------------------------
//   post_plan_same_disk
// ---------------------------
/// What the files of a plan still being written, its folders (paths) or those of the storage it
/// backs up (source), have in common with each storage, and would take both away: {offsite:
/// whether all the files are off this machine, storages: {id: {same, folders, unknown}}}. same is a
/// ground::Shared, the greatest of all the files; folders are those of paths that share something,
/// unknown those of which nobody can tell. The others share nothing.
///
/// Nothing of the folders is read: the links in their paths are followed and, for files that are
/// on a server, the DNS asked. One look at a time, for GROUND_TIME at most: a link into a share
/// that does not answer holds up nobody else, and nothing is told of any storage then.
pub(super) async fn post_plan_same_disk(State(app): State<App>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let source = data.get("source").and_then(Value::as_str).unwrap_or_default().to_string();
    let given = data.get("paths").and_then(Value::as_array);
    let mut folders: Vec<String> = Vec::new();
    for path in given.into_iter().flatten().take(GROUND_FOLDERS) {
        folders.extend(path.as_str().and_then(clean_path).filter(|path| !folders.contains(path)));
    }
    let parts = Arc::clone(&app.parts);
    let most = parts.turns.ground.most();
    let looked = blocking(move || {
        let _one = parts.turns.ground.place.try_acquire().ok()?;
        Some(same_disk(&parts, &source, folders))
    });
    let told = tokio::time::timeout(most, looked).await;
    let told = told.ok().and_then(Result::ok).flatten();
    Json(told.unwrap_or_else(|| json!({"offsite": false, "storages": {}}))).into_response()
}

/// The answer of post_plan_same_disk (blocking).
fn same_disk(parts: &Parts, source: &str, folders: Vec<String>) -> Value {
    let config = parts.store.config();
    // The folders of the document with what each stands on, when it is there and may be backed
    // up; those of a storage have no name here.
    let roots = &parts.store.roots.backup;
    let there = |folder: &str| {
        within(folder, roots)
            && (parts.disks.told_by_path(folder) || paths::real_within(folder, roots) && std::path::Path::new(folder).exists())
    };
    let files: Vec<(Option<String>, Ground)> = match config.storage(source) {
        Some(storage) => vec![(None, parts.disks.ground_of(storage))],
        None => folders
            .into_iter()
            .map(|folder| {
                let ground = if there(&folder) {
                    parts.disks.ground(&folder)
                } else {
                    Ground::Unknown
                };
                (Some(folder), ground)
            })
            .collect(),
    };
    // Each name of a server is asked of the DNS once.
    let known = std::cell::RefCell::new(HashMap::new());
    let addresses = |host: &str| {
        let mut known = known.borrow_mut();
        known
            .entry(host.to_string())
            .or_insert_with(|| ground::addresses(host))
            .clone()
    };
    let mut storages = serde_json::Map::new();
    for storage in &config.storages {
        let ground = parts.disks.ground_of(storage);
        // Without files to look at, nobody can tell.
        let mut same = if files.is_empty() { Shared::Unknown } else { Shared::None };
        let (mut named, mut unknown): (Vec<&String>, Vec<&String>) = (Vec::new(), Vec::new());
        for (folder, files) in &files {
            let shared = if storage.id == source {
                Shared::Storage
            } else {
                files.shared(&ground, &addresses)
            };
            same = same.max(shared);
            match shared {
                Shared::None => {}
                Shared::Unknown => unknown.extend(folder),
                _ => named.extend(folder),
            }
        }
        storages.insert(
            storage.id.clone(),
            json!({"same": same, "folders": named, "unknown": unknown}),
        );
    }
    let offsite = !files.is_empty() && files.iter().all(|(_, ground)| ground.offsite());
    json!({"offsite": offsite, "storages": storages})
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
/// Add or change a plan, then test its repositories: a new one (or one at a new address) is
/// created when there is none. {plan, tested: by repository, links and missing: as a dry run tells them}.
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
    let (links, missing) = looked_at_now(&plan.paths).await;
    let status = if id.is_none() { StatusCode::CREATED } else { StatusCode::OK };
    let told = json!({"plan": plan, "tested": tested, "links": links_told(&links), "missing": missing});
    (status, Json(told)).into_response()
}

/// Which of the folders of a plan just saved are links (paths::links_alone), and which are not there: a name with a slip
/// in it would be told by its first backup, at night. One that does not answer is not looked at (alive.rs): the backup
/// tells it.
async fn looked_at_now(paths: &[String]) -> (Vec<(String, String)>, Vec<String>) {
    let silent = alive::silent_still(paths, alive::GLANCE).await;
    let paths: Vec<String> = paths.iter().filter(|path| !silent.contains(path)).cloned().collect();
    let look = move || {
        let links = paths::links_alone(&paths);
        let missing = paths.into_iter().filter(|path| paths::nothing_at(path)).collect();
        (links, missing)
    };
    blocking(look).await.unwrap_or_default()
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
    parts.engine.accept_stands(&plan.id).await;
    parts.engine.accept_elsewhere(&plan.id).await;
    if old.is_some_and(|old| old.sources() != plan.sources()) {
        parts.engine.other_files(&plan.id).await;
    }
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
    let elsewhere = |id: &str, url: &str| before.repo(id).map(|r| r.url.as_str()) != Some(url);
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
    // Nor does what a check or a restore test found in the other one say anything of it.
    let moved: Vec<String> = repos
        .iter()
        .filter(|(id, url)| before.repo(id).is_some() && elsewhere(id, url))
        .map(|(id, _)| id.clone())
        .collect();
    if !moved.is_empty() {
        let history = Arc::clone(&parts.history);
        let forget = move || {
            moved
                .iter()
                .try_for_each(|id| dashboard::repository_moved(&history, id, history::now()))
        };
        if !matches!(blocking(forget).await, Ok(Ok(()))) {
            parts
                .logs
                .add(SOURCE_SCHEDULER, "Cannot record that a repository is in another place");
        }
    }
    // All at the same time: servers that do not answer are waited for once, not one by one.
    let known = |id: &str| before.repo(id).is_some();
    let tests = repos.into_iter().map(|(repo_id, url)| async move {
        let tested = test_and_record(parts, &repo_id, elsewhere(&repo_id, &url)).await;
        // One that was there already, where the plan is now: the recovery key kept is of the other. (One
        // that was made now has asked for its own.)
        if known(&repo_id) && elsewhere(&repo_id, &url) && tested["state"] == "ok" {
            let _ = parts.engine.submit(RECOVERY, &repo_id, None, "auto", Value::Null).await;
        }
        (repo_id, tested)
    });
    let tested = Value::Object(futures_util::future::join_all(tests).await.into_iter().collect());
    parts.engine.follow_places().await;
    if plan.enabled {
        parts.engine.try_again_now(std::slice::from_ref(&plan.id)).await;
    }
    tested
}

// ---------------------------
//   post_use_copy
// ---------------------------
/// Let a copy take the place of the repository of its plan (Store::use_copy), as when the storage of that one is
/// lost: {keep: whether the one of before stays, as a copy (true when left out)}. {plan, tested: by
/// repository}.
///
/// The copy is looked at first: it opens with its key and has snapshots of the plan, or nothing is
/// changed. It is no change of a plan like another, in which the repository of the plan is somewhere else and
/// nothing is known of it: here each repository keeps its keys, and what ran on it and was seen of it.
pub(super) async fn post_use_copy(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = if body.is_empty() {
        json!({})
    } else {
        match read_json(&body) {
            Ok(data) => data,
            Err(response) => return response,
        }
    };
    let keep = match data.get("keep") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(keep)) => *keep,
        Some(_) => return error(400, "invalid_document"),
    };
    let before = parts.store.config();
    let found = before
        .repo(&id)
        .and_then(|repo| Some((repo, before.plan(&repo.plan)?, before.repo(&repo.plan)?)));
    let Some((copy, plan, main)) = found else {
        return error(404, "not_found");
    };
    if parts.declared.names("plans", &plan.name) {
        return error(409, "managed_by_file");
    }
    if copy.id == plan.id {
        return error(409, "repo_is_main");
    }
    let tested = test_and_record(parts, &copy.id, false).await;
    if tested["waiting"] == "disk_absent" {
        return error(409, "disk_absent");
    }
    if tested["state"] != "ok" {
        let code = tested["code"]
            .as_str()
            .filter(|code| !code.is_empty())
            .unwrap_or("restic_failed");
        let answer = json!({"error": code, "number": crate::errors::code(code), "params": tested["params"], "problems": []});
        return (StatusCode::CONFLICT, Json(answer)).into_response();
    }
    match has_snapshots(parts, copy, plan).await {
        Ok(true) => {}
        Ok(false) => return error(409, "copy_empty"),
        Err(response) => return response,
    }
    // The backup that found the repository lost waits for its next try, there: it is over.
    parts
        .engine
        .stop_waiting(&plan.id, "a copy takes the place of the repository")
        .await;
    let changed = {
        let Some(_still) = parts.engine.still(&plan.id).await else {
            return error(409, "plan_busy");
        };
        let changed = match parts.store.use_copy(plan, &copy.id, keep).await {
            Ok(changed) => changed,
            Err(err) => return store_error(parts, err),
        };
        let (history, plan, copy) = (Arc::clone(&parts.history), plan.id.clone(), copy.id.clone());
        if let Err(err) = parts.engine.deletions.swap_repos(&plan, &copy).await {
            let text = format!(
                "The deletions that wait in the repositories of {} were not saved: {err}",
                changed.name
            );
            parts.logs.add(SOURCE_SCHEDULER, &text);
        }
        parts.engine.drop_snapshot_lists(vec![plan.clone(), copy.clone()]).await;
        if !matches!(
            blocking(move || dashboard::repositories_swapped(&history, &plan, &copy)).await,
            Ok(Ok(()))
        ) {
            parts
                .logs
                .add(SOURCE_SCHEDULER, "Cannot record that two repositories changed place");
        }
        changed
    };
    let left = if keep {
        "stays as its copy"
    } else {
        "is no longer of the plan"
    };
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "The repository of {} is now what was its copy, {}; the one of before, {}, {left}",
            changed.name, copy.url, main.url
        ),
    );
    let tests = changed.places().into_iter().map(|(repo, ..)| async move {
        let tested = test_and_record(parts, repo, false).await;
        (repo.to_string(), tested)
    });
    let tested = Value::Object(futures_util::future::join_all(tests).await.into_iter().collect());
    Json(json!({"plan": changed, "tested": tested})).into_response()
}

/// Whether a repository has snapshots of a plan.
async fn has_snapshots(parts: &Arc<Parts>, repo: &crate::config::Repo, plan: &crate::config::Plan) -> Result<bool, Response> {
    let mut target = repo_target(parts, &repo.id).await?;
    let _shared = read_repo(parts, &repo.id, &mut target).await?;
    let tag = format!("--tag={}", plan.tag());
    let list = parts
        .restic
        .json(&target, &["snapshots", &tag, "--latest=1"], &CancellationToken::new())
        .await;
    list.map(|list| list.as_array().is_some_and(|list| !list.is_empty()))
        .map_err(|err| restic_error(&err.code, &err.text))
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
/// local copy. What runs for it ends, but for a restore. Its snapshots stay.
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
    parts.engine.end_of_plan(id, &repos).await;
    parts.engine.drop_snapshot_lists(repos).await;
    parts.engine.tidy_copies(Some(id)).await;
    Ok(())
}

// ---------------------------
//   get_written
// ---------------------------
/// A plan to be made again somewhere else: {command: the one of the terminal, yaml: its file of configuration as code,
/// secrets: the fields of those it has, which are in neither}.
pub(super) async fn get_written(State(app): State<App>, Path(id): Path<String>) -> Response {
    let store = Arc::clone(&app.parts.store);
    let written = blocking(move || {
        let config = store.config();
        let plan = config.plan(&id)?;
        let (command, secrets) = crate::cli::plan_as_command(store.public(), &id)?;
        let yaml = crate::declared::export_plan(&config, plan);
        Some(json!({"command": command, "yaml": yaml, "secrets": secrets}))
    });
    match written.await {
        Ok(Some(written)) => Json(written).into_response(),
        Ok(None) => error(404, "not_found"),
        Err(response) => response,
    }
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
    if kind == FORGET && app.parts.engine.retention_waits(&plan.id).await {
        return error(409, "retention_waits");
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
