//! Four-eyes approval: the requests waiting, approving or refusing one, and turning it on or
//! off.

use super::people::checked_request;
use super::{
    Arc, Body, CLIENT_MAX_SIZE, Gateway, IntoResponse, Request, Response, State, Value, approvals, client_of, error, json,
    oidc, read_body, roles, who_of,
};

// ---------------------------
//   admins
// ---------------------------
/// How many admins can log in, and so approve, with these single sign-on settings (None:
/// without single sign-on). Those with a password, the main account and the people with the
/// admin role but leaving (removed, or no longer admin), count only while passwords log in:
/// with the provider alone they cannot come in. The provider's people count by the rules
/// that give admin: one for each username or email, two for a group (Rule::people).
pub(super) fn admins(gateway: &Gateway, leaving: Option<&str>, sso: Option<&oidc::Settings>) -> usize {
    let local = if gateway.sso.local_login_with(sso) {
        1 + gateway
            .auth
            .users()
            .iter()
            .filter(|u| u["name"].as_str() != leaving)
            .filter(|u| u["roles"].as_array().is_some_and(|r| r.iter().any(|x| x == roles::ADMIN)))
            .count()
    } else {
        0
    };
    let provider: usize = sso.map_or(0, |s| {
        s.rules
            .iter()
            .filter(|r| r.roles.iter().any(|x| x == roles::ADMIN))
            .map(oidc::Rule::people)
            .sum()
    });
    local + provider
}

/// How many admins can log in now (admins, with the settings in force).
pub(super) fn admins_now(gateway: &Gateway) -> usize {
    admins(gateway, None, gateway.sso.settings().as_ref())
}

/// With four eyes on, the refusal of a change that would leave a single admin (nobody could approve).
pub(super) fn last_admin(gateway: &Gateway, leaving: Option<&str>, sso: Option<&oidc::Settings>) -> Option<Response> {
    (gateway.approvals.enabled() && admins(gateway, leaving, sso) < 2).then(|| error(409, "four_eyes_last_admin"))
}

/// Whether name is a person with the admin role.
pub(super) fn is_admin_user(gateway: &Gateway, name: &str) -> bool {
    gateway
        .auth
        .users()
        .iter()
        .any(|u| u["name"] == name && u["roles"].as_array().is_some_and(|r| r.iter().any(|x| x == roles::ADMIN)))
}

// ---------------------------
//   get_approvals
// ---------------------------
/// The requests for approval one may see (an admin all, anyone else their own), whether
/// four eyes are on, and how many admins can approve.
pub(super) async fn get_approvals(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    axum::Json(json!({
        "enabled": gateway.approvals.enabled(),
        "forced": gateway.approvals.forced(),
        "admins": admins_now(&gateway),
        "approvals": gateway.approvals.list(&who),
    }))
    .into_response()
}

// ---------------------------
//   get_approval
// ---------------------------
/// One request for approval (the page of who asked waits on it).
pub(super) async fn get_approval(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    gateway
        .approvals
        .get(&id, &who)
        .map_or_else(|| error(404, "not_found"), |found| axum::Json(found).into_response())
}

/// The note of an approval's decision: {note} or an empty body.
pub(super) async fn note_of(body: Body) -> Result<String, Response> {
    let bytes = read_body(body, CLIENT_MAX_SIZE).await?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(String::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(data)) => Ok(data.get("note").and_then(Value::as_str).unwrap_or_default().to_string()),
        _ => Err(error(400, "invalid_json")),
    }
}

/// The answer of an approval that cannot be decided.
pub(super) fn decision_failed(code: &'static str) -> Response {
    error(if code == "not_found" { 404 } else { 409 }, code)
}

// ---------------------------
//   post_approve
// ---------------------------
/// Approve a request (an admin who is not who asked, with their password or a sign-in
/// again): who asked may then send it, once, within an hour.
pub(super) async fn post_approve(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, request) = match checked_request(&gateway, request, false).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let note = match note_of(request.into_body()).await {
        Ok(note) => note,
        Err(response) => return response,
    };
    match gateway.approvals.approve(&id, &who, &note) {
        Ok(done) => {
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!(
                    "Approval {id} approved: {} {}, asked by {:?}",
                    done.method, done.path, done.asked_by
                ),
            );
            axum::Json(done.public()).into_response()
        }
        Err(code) => decision_failed(code),
    }
}

// ---------------------------
//   post_deny
// ---------------------------
/// Deny a request (an admin), or withdraw one's own.
pub(super) async fn post_deny(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    let address = client_of(&request).addr.to_string();
    let note = match note_of(request.into_body()).await {
        Ok(note) => note,
        Err(response) => return response,
    };
    match gateway.approvals.deny(&id, &who, &note) {
        Ok(done) => {
            let what = if done.status == approvals::Status::Cancelled {
                "withdrawn"
            } else {
                "denied"
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!(
                    "Approval {id} {what}: {} {}, asked by {:?}",
                    done.method, done.path, done.asked_by
                ),
            );
            axum::Json(done.public()).into_response()
        }
        Err(code) => decision_failed(code),
    }
}

// ---------------------------
//   put_four_eyes
// ---------------------------
/// Turn four eyes on (with the password again, and two admins at least) or off (which
/// itself needs another admin's approval).
pub(super) async fn put_four_eyes(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let bytes = match read_body(body, CLIENT_MAX_SIZE).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let Some(on) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["enabled"].as_bool())
    else {
        return error(400, "invalid_document");
    };
    let request = Request::from_parts(head, Body::from(bytes));
    let (who, address, _) = match checked_request(&gateway, request, !on).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if on && admins_now(&gateway) < 2 {
        return error(409, "four_eyes_one_admin");
    }
    match gateway.approvals.set_enabled(on) {
        Ok(()) => {
            let state = if on { "on" } else { "off" };
            gateway.audit(&who.audit_name(), &address, &format!("Four-eyes approval turned {state}"));
            axum::Json(json!({"enabled": gateway.approvals.enabled()})).into_response()
        }
        Err(approvals::ApprovalError::Code(code)) => error(409, code),
        Err(approvals::ApprovalError::Io(err)) => {
            (gateway.log)(&format!("ERROR: cannot save {}: {err}", approvals::SETTINGS_FILE));
            error(500, "save_failed")
        }
    }
}
