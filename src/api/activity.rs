//! The operations and the log: listing, removing, reading and cancelling operations,
//! the approvals' notice and the test notification.

use super::{
    AUDIT_IDS, App, Arc, Bytes, Caller, Extension, HashMap, IntoResponse, Json, OPERATIONS_REMOVE_MAX, Path, Query, Response,
    SOURCE_ALERTS, SOURCE_AUDIT, State, Value, blocking, error, error_with, json, query, read_json,
};

use crate::history::{Filter, STATES};
use crate::roles::{self, Need};
use crate::steps::{Asked, Level};

// ---------------------------
//   get_operations
// ---------------------------
/// The history of the operations, newest first, by plan, repository, kind or status, a page at a time (before: an ID). With
/// all=1 those of a plan come with all the others on its repositories. With meta=1 the page comes with how many there are in
/// all, how many are newer than the page, and the kinds the history holds.
pub(super) async fn get_operations(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let before = match query.get("before").map(|b| b.parse::<i64>()) {
        None => None,
        Some(Ok(before)) => Some(before),
        Some(Err(_)) => return error(400, "invalid_query"),
    };
    let Ok(limit) = query.get("limit").map_or("100", String::as_str).parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let history = Arc::clone(&app.parts.history);
    let given = |name: &str| Some(self::query(&query, name).to_string()).filter(|v| !v.is_empty());
    let (config, all) = (app.parts.store.config(), self::query(&query, "all") == "1");
    let mine = config
        .repos
        .iter()
        .filter(|repo| all && Some(&repo.plan) == given("plan").as_ref());
    let filter = Filter {
        with: mine.map(|repo| repo.id.clone()).collect(),
        plan: given("plan"),
        repo: given("repo"),
        kind: given("kind"),
        status: given("status"),
    };
    // A status that does not exist would look like "none of them".
    if filter.status.as_deref().is_some_and(|s| !STATES.contains(&s)) {
        return error(400, "invalid_query");
    }
    let meta = self::query(&query, "meta") == "1";
    let found = blocking(move || -> rusqlite::Result<Value> {
        let rows = history.list(&filter, before, limit)?;
        if !meta {
            return Ok(json!(rows));
        }
        let (total, newer) = history.count(&filter, before)?;
        Ok(json!({"operations": rows, "total": total, "newer": newer, "kinds": history.kinds()?}))
    });
    match found.await {
        Ok(Ok(found)) => Json(found).into_response(),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   post_remove_operations
// ---------------------------
/// Remove finished operations from the history ({"ids": [...]}, at most OPERATIONS_REMOVE_MAX):
/// the IDs removed. A queued or running one stays.
pub(super) async fn post_remove_operations(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids: Option<Vec<i64>> = data
        .get("ids")
        .and_then(Value::as_array)
        .and_then(|ids| ids.iter().map(Value::as_i64).collect());
    let Some(ids) = ids.filter(|ids| !ids.is_empty() && ids.len() <= OPERATIONS_REMOVE_MAX) else {
        return error(400, "ids_invalid");
    };
    let history = Arc::clone(&parts.history);
    let Ok(Ok(removed)) = blocking(move || history.remove(&ids)).await else {
        return error(500, "internal_error");
    };
    parts.engine.steps.forget(removed.clone());
    if !removed.is_empty() {
        let shown: Vec<String> = removed.iter().take(AUDIT_IDS).map(|id| format!("#{id}")).collect();
        let rest = removed.len().saturating_sub(AUDIT_IDS);
        let more = if rest > 0 {
            format!(" and {rest} more")
        } else {
            String::new()
        };
        parts.logs.add(
            SOURCE_AUDIT,
            &format!("Operations removed from the history: {}{more}", shown.join(", ")),
        );
    }
    Json(json!({"removed": removed})).into_response()
}

// ---------------------------
//   get_operation
// ---------------------------
/// One operation with its log; a running one with its live log and progress.
pub(super) async fn get_operation(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    Path(op): Path<String>,
) -> Response {
    let Ok(id) = op.parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let config = app.parts.store.config();
    if let Some(op) = app.parts.engine.active(id) {
        if !caller.sees_repo(&config, &op.repo) {
            return error(404, "not_found");
        }
        op.written().await;
        return Json(op.with_log()).into_response();
    }
    let history = Arc::clone(&app.parts.history);
    match blocking(move || history.get(id)).await {
        Ok(Ok(Some(record))) if !caller.sees_repo(&config, record.row.repo.as_deref().unwrap_or_default()) => {
            error(404, "not_found")
        }
        Ok(Ok(Some(record))) => Json(record).into_response(),
        Ok(Ok(None)) => error(404, "not_found"),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   get_steps
// ---------------------------
/// A page of the extended log of an operation (steps.rs), the oldest line first: the last ones, or those before or after a
/// line (before, after: its ID); of one source, of a level or worse, with some words.
pub(super) async fn get_steps(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    Path(op): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let number = |name: &str| match self::query(&query, name) {
        "" => Ok(None),
        text => text.parse::<i64>().map(Some).map_err(drop),
    };
    let level = match self::query(&query, "level") {
        "" => Some(Level::Detail),
        name => Level::named(name),
    };
    let (Ok(op), Ok(after), Ok(before), Ok(limit), Some(least)) =
        (op.parse::<i64>(), number("after"), number("before"), number("limit"), level)
    else {
        return error(400, "invalid_query");
    };
    let given = |name: &str| Some(self::query(&query, name).to_string()).filter(|text| !text.is_empty());
    let asked = Asked {
        op,
        after,
        before,
        least,
        source: given("source"),
        words: given("words"),
        limit: limit.unwrap_or(200),
    };
    let config = app.parts.store.config();
    let (engine, history) = (Arc::clone(&app.parts.engine), Arc::clone(&app.parts.history));
    let active = engine.active(op).map(|op| op.repo.clone());
    let read = blocking(move || -> rusqlite::Result<Option<Value>> {
        let of = match active {
            Some(repo) => Some(repo),
            None => history.get(op)?.map(|record| record.row.repo.unwrap_or_default()),
        };
        if of.is_none_or(|repo| !caller.sees_repo(&config, &repo)) {
            return Ok(None);
        }
        // With no file to read there is nothing in it.
        let none = || json!({"steps": [], "more": false, "levels": {}});
        Ok(Some(engine.steps.page(&asked).unwrap_or_else(|_| none())))
    });
    match read.await {
        Ok(Ok(Some(page))) => Json(page).into_response(),
        Ok(Ok(None)) => error(404, "not_found"),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   cancel_operation
// ---------------------------
/// Cancel a queued or running operation. Who may run them may cancel any; who may only restore, a restore that they
/// asked for.
pub(super) async fn cancel_operation(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    Path(op): Path<String>,
) -> Response {
    let Ok(id) = op.parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let config = app.parts.store.config();
    let Some(op) = app.parts.engine.active(id).filter(|op| caller.sees_repo(&config, &op.repo)) else {
        return error(404, "not_found");
    };
    if !roles::allows(&caller.roles, Need::Run) && !op.is_restore_of(&caller.user) {
        return error(403, "role_forbidden");
    }
    if app.parts.engine.cancel(id).await {
        Json(json!({"ok": true})).into_response()
    } else {
        error(404, "not_found")
    }
}

// ---------------------------
//   get_logs
// ---------------------------
/// The log lines newer than since.
pub(super) async fn get_logs(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Ok(since) = query.get("since").map_or("0", String::as_str).parse::<u64>() else {
        return error(400, "invalid_query");
    };
    Json(app.parts.logs.since(since)).into_response()
}

// ---------------------------
//   post_approval_notice
// ---------------------------
/// The gateway asks to tell the admins that someone waits for an approval ({who, what, reason}).
pub(super) async fn post_approval_notice(State(app): State<App>, body: Bytes) -> Response {
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return error(400, "invalid_json");
    };
    let text = |name: &str| crate::text::clip(data[name].as_str().unwrap_or_default(), 300);
    app.parts.notifier.approval(&text("who"), &text("what"), &text("reason"));
    Json(json!({"ok": true})).into_response()
}

// ---------------------------
//   post_notify_test
// ---------------------------
/// Send a test notification with the saved settings. One that fails says why, here and in the
/// log: the reason never holds a token of the address (NotifyError).
pub(super) async fn post_notify_test(State(app): State<App>) -> Response {
    let Err(err) = app.parts.notifier.test().await else {
        return Json(json!({"ok": true})).into_response();
    };
    app.parts
        .logs
        .add(SOURCE_ALERTS, &format!("Cannot send the test notification: {}", err.text));
    let params = if err.code == "notify_unset" {
        json!({})
    } else {
        json!({"text": err.text})
    };
    error_with(502, err.code, &json!([{"field": "", "code": err.code, "params": params}]))
}
