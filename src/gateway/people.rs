//! The admin's requests: the gate of four eyes in front of them, the people and their roles,
//! and the API tokens.

use super::four_eyes::{is_admin_user, last_admin};
use super::login::{reauthenticate, refused, save_failed};
use super::{
    APPROVAL_REASON, Arc, AuthError, Body, CLIENT_MAX_SIZE, Gate, Gateway, HeaderMap, Identity, IntoResponse, Kind, Method,
    Proved, Request, Response, State, StatusCode, TokenError, Value, address_of, error, field, header_text, json, read_body,
    read_object, roles, who_of,
};

// ---------------------------
//   admin_request
// ---------------------------
/// For the gateway's own endpoints of the people (and tokens, and single sign-on): the admin
/// who sent the request, checked again as a protected operation, and the client; or the answer to give.
pub(super) async fn admin_request(gateway: &Gateway, request: Request) -> Result<(Identity, String, Request), Response> {
    checked_request(gateway, request, true).await
}

/// admin_request, where approval says whether a change needs another admin's approval
/// when four eyes are on (not the approvals themselves, nor turning four eyes on).
pub(super) async fn checked_request(
    gateway: &Gateway,
    request: Request,
    approval: bool,
) -> Result<(Identity, String, Request), Response> {
    let Some(who) = who_of(&request) else {
        return Err(error(401, "unauthorized"));
    };
    if !who.is_admin() {
        return Err(error(403, "role_forbidden"));
    }
    let address = address_of(&request);
    if request.method() == Method::GET {
        return Ok((who, address, request));
    }
    if request.extensions().get::<Proved>().is_none()
        && let Some(refused) = reauthenticate(gateway, &who, request.headers(), &address).await
    {
        return Err(refused);
    }
    if !approval || !gateway.approvals.enabled() {
        return Ok((who, address, request));
    }
    let (head, body) = request.into_parts();
    let body = read_body(body, CLIENT_MAX_SIZE).await?;
    let target = head.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    approval_gate(gateway, &who, &address, head.method.as_str(), &target, &body, &head.headers)?;
    Ok((who, address, Request::from_parts(head, Body::from(body))))
}

// ---------------------------
//   approval_gate
// ---------------------------
/// A protected request with four eyes on: who approved it (the approval now used, and
/// audited), or the answer that it waits for an approval (asked now: audited, and the
/// admins notified).
pub(super) fn approval_gate(
    gateway: &Gateway,
    who: &Identity,
    address: &str,
    method: &str,
    target: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Result<String, Response> {
    // The page encodes the reason (a header carries ASCII only).
    let reason = percent_encoding::percent_decode_str(header_text(headers, APPROVAL_REASON)).decode_utf8_lossy();
    match gateway.approvals.gate(who, method, target, body, &reason) {
        Gate::Pass(id, approver) => {
            gateway.audit(
                &who.audit_name(),
                address,
                &format!("Approval {id} used: {method} {target}, approved by {approver:?}"),
            );
            Ok(approver)
        }
        Gate::Asked(approval, new) => {
            if new {
                let id = approval["id"].as_str().unwrap_or_default();
                gateway.audit(&who.audit_name(), address, &format!("Approval {id} asked: {method} {target}"));
                gateway.notice(
                    &who.audit_name(),
                    &format!("{method} {target}"),
                    approval["reason"].as_str().unwrap_or_default(),
                );
            }
            Err((
                StatusCode::FORBIDDEN,
                axum::Json(json!({"error": "approval_pending", "number": crate::errors::code("approval_pending"), "problems": [], "approval": approval})),
            )
                .into_response())
        }
        Gate::Refused(code) => Err(error(429, code)),
    }
}

// ---------------------------
//   get_users
// ---------------------------
/// The people (admins only): the main account, those of users.json, and the open sessions.
pub(super) async fn get_users(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    let auth = &gateway.auth;
    axum::Json(json!({
        "owner": {"name": auth.username(), "source": auth.source(), "totp": auth.totp_enabled(&auth.username())},
        "users": auth.users(),
        "broken": auth.users_broken(),
        "sessions": auth.sessions(),
        "local_login": gateway.local_login(),
    }))
    .into_response()
}

/// The roles of a request's document: a list of texts.
pub(super) fn roles_field(data: &serde_json::Map<String, Value>) -> Option<Vec<String>> {
    data.get("roles")?
        .as_array()?
        .iter()
        .map(|r| r.as_str().map(str::to_string))
        .collect()
}

/// The answer of a change of the people that could not be made.
pub(super) fn change_failed(gateway: &Gateway, err: AuthError) -> Response {
    match err {
        AuthError::Code(code @ "not_found") => error(404, code),
        AuthError::Code(code @ ("user_exists" | "users_file_broken")) => error(409, code),
        AuthError::Code(code) => refused(code),
        AuthError::Io(err) => save_failed(gateway, &err),
    }
}

// ---------------------------
//   post_user
// ---------------------------
/// Add a person: {name, password, roles}.
pub(super) async fn post_user(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(name), Some(password), Some(roles)) = (
        field(&data, "name", false),
        field(&data, "password", false),
        roles_field(&data),
    ) else {
        return error(400, "invalid_document");
    };
    let (auth, name, password, by) = (
        Arc::clone(&gateway.auth),
        name.trim().to_string(),
        password.to_string(),
        who.audit_name(),
    );
    let added = name.clone();
    let shown = roles.join(", ");
    match tokio::task::spawn_blocking(move || auth.add_user(&name, &password, &roles, &by)).await {
        Ok(Ok(())) => {
            gateway.audit(&who.audit_name(), &address, &format!("Person {added:?} added ({shown})"));
            axum::Json(json!({"ok": true})).into_response()
        }
        Ok(Err(err)) => change_failed(&gateway, err),
        Err(_) => error(500, "internal_error"),
    }
}

// ---------------------------
//   put_user
// ---------------------------
/// Change a person: {roles?, password?, totp_off?}. Their sessions end.
pub(super) async fn put_user(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let roles = match data.get("roles") {
        None | Some(Value::Null) => None,
        Some(_) => match roles_field(&data) {
            Some(roles) => Some(roles),
            None => return error(400, "invalid_document"),
        },
    };
    let password = match data.get("password") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return error(400, "invalid_document"),
    };
    let totp_off = data.get("totp_off").and_then(Value::as_bool).unwrap_or(false);
    if !gateway.auth.users().iter().any(|u| u["name"] == name.as_str()) {
        return error(404, "not_found");
    }
    if roles.as_ref().is_some_and(|r| !r.iter().any(|x| x == roles::ADMIN))
        && is_admin_user(&gateway, &name)
        && let Some(refused) = last_admin(&gateway, Some(&name), gateway.sso.settings().as_ref())
    {
        return refused;
    }
    let mut done = Vec::new();
    if roles.is_some() || password.is_some() {
        let (auth, person, roles_now, password_now) =
            (Arc::clone(&gateway.auth), name.clone(), roles.clone(), password.clone());
        let changed =
            tokio::task::spawn_blocking(move || auth.change_user(&person, roles_now.as_deref(), password_now.as_deref()))
                .await;
        match changed {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return change_failed(&gateway, err),
            Err(_) => return error(500, "internal_error"),
        }
        if let Some(roles) = &roles {
            done.push(format!("roles now {}", roles.join(", ")));
        }
        if password.is_some() {
            done.push("password set".into());
        }
    }
    if totp_off {
        match gateway.auth.remove_totp(&name) {
            Ok(true) => done.push("second factor removed".into()),
            Ok(false) => {}
            Err(err) => return save_failed(&gateway, &err),
        }
    }
    gateway.auth.end_sessions_of(Kind::Local, &name, None);
    let changed = if done.is_empty() {
        String::new()
    } else {
        format!(" changed: {}", done.join(", "))
    };
    gateway.audit(
        &who.audit_name(),
        &address,
        &format!("Person {name:?}{changed}; their sessions ended"),
    );
    axum::Json(json!({"ok": true})).into_response()
}

// ---------------------------
//   delete_user
// ---------------------------
/// Remove a person; their sessions end.
pub(super) async fn delete_user(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if is_admin_user(&gateway, &name)
        && let Some(refused) = last_admin(&gateway, Some(&name), gateway.sso.settings().as_ref())
    {
        return refused;
    }
    match gateway.auth.remove_user(&name) {
        Ok(()) => {
            gateway.auth.end_sessions_of(Kind::Local, &name, None);
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Person {name:?} removed; their sessions ended"),
            );
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(err) => change_failed(&gateway, err),
    }
}

// ---------------------------
//   get_tokens
// ---------------------------
/// The API tokens (admins only), without their secrets.
pub(super) async fn get_tokens(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    axum::Json(json!({"tokens": gateway.tokens.list(), "broken": gateway.tokens.broken()})).into_response()
}

/// The answer of a change of the tokens that could not be made.
pub(super) fn token_failed(gateway: &Gateway, err: TokenError) -> Response {
    match err {
        TokenError::Code(code @ "not_found") => error(404, code),
        TokenError::Code(code @ ("tokens_file_broken" | "too_many_tokens")) => error(409, code),
        TokenError::Code(code) => error(400, code),
        TokenError::Io(err) => save_failed(gateway, &err),
    }
}

// ---------------------------
//   post_token
// ---------------------------
/// Make a token: {name, roles, plans: [ids] or null, days: n or null}. The answer holds it
/// whole, shown this once.
pub(super) async fn post_token(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(name), Some(roles)) = (field(&data, "name", false), roles_field(&data)) else {
        return error(400, "invalid_document");
    };
    let plans = match data.get("plans") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => match items.iter().map(|p| p.as_str().map(str::to_string)).collect() {
            Some(plans) => Some(plans),
            None => return error(400, "invalid_document"),
        },
        Some(_) => return error(400, "invalid_document"),
    };
    let days = match data.get("days") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_i64() {
            Some(days) => Some(days),
            None => return error(400, "invalid_document"),
        },
    };
    let scope = plans.as_ref().map_or_else(
        || "every plan".to_string(),
        |p: &Vec<String>| format!("plans {}", p.join(", ")),
    );
    let end = days.map_or_else(|| "never ends".to_string(), |d| format!("ends in {d} days"));
    match gateway.tokens.create(name, &roles, plans, days, &who.audit_name()) {
        Ok((token, id)) => {
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("API token {name:?} ({id}) made: {}, {scope}, {end}", roles.join(", ")),
            );
            axum::Json(json!({"token": token, "id": id})).into_response()
        }
        Err(err) => token_failed(&gateway, err),
    }
}

// ---------------------------
//   delete_token
// ---------------------------
/// Revoke a token: it no longer logs in.
pub(super) async fn delete_token(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    match gateway.tokens.revoke(&id) {
        Ok(name) => {
            gateway.audit(&who.audit_name(), &address, &format!("API token {name:?} ({id}) revoked"));
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(err) => token_failed(&gateway, err),
    }
}
