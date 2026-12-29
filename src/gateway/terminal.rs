//! The command line's way to the gateway: a socket of its own in the gateway's folder, for what
//! the page asks the password again for.
//!
//! The commands' socket of the core (cli/) lets nothing of that through, whatever a command says of
//! itself. Here a request brings the name, the password and the one-time code of a person, checked
//! as at the login: the same limits of wrong passwords and codes, the same roles, the same approval
//! of another admin with four eyes on, the same lines in the audit. So a command can do no more
//! than who it is run for could do in the page, and a script without a password can do nothing.
//!
//! Three things need no password, since root on this machine can do them in the files anyway: looking
//! at who the people and the tokens are (LOOK), coming back in when locked out (post_recover), which
//! ends the main account's sessions and is in the audit, and bringing the configuration back on an
//! install that has no account yet, after its machine was lost: there is no password to ask for.

use super::four_eyes::{get_approvals, post_approve, post_deny};
use super::login::{check_login, refused, save_failed};
use super::people::{delete_token, delete_user, get_tokens, get_users, post_token, post_user, put_user};
use super::{
    APPROVALS_PREFIX, Arc, AuthError, Gateway, HEADER_USER, Identity, IntoResponse, Kind, Method, Next, REAUTH_CODE,
    REAUTH_PASSWORD, Request, Response, Router, State, any, error, field, finished, forward, get, header_decoded, header_text,
    json, middleware, post, read_object, roles,
};
use crate::api::Peer;
use crate::consts::{COMMAND_CLIENT, RECOVERY_PATH};

/// The header with the name of the person a command is run for, percent-encoded.
pub const PERSON: &str = "x-person";
/// Where the main account is let back in: on this socket only.
pub const RECOVER_PATH: &str = "/api/v1/recover";
/// Where it says that it answers, and the core behind it: to anybody who may use this socket.
const HEALTH_PATH: &str = "/healthz";
/// What root may look at without a password.
const LOOK: [&str; 3] = ["/api/v1/users", "/api/v1/tokens", APPROVALS_PREFIX];

// ---------------------------
//   Terminal
// ---------------------------
/// The mark of a request that came on this socket: its client is COMMAND_CLIENT (address_of).
#[derive(Debug, Clone, Copy)]
pub(super) struct Terminal;

// ---------------------------
//   Proved
// ---------------------------
/// The mark of a request whose password and code were checked as it came in: a protected
/// operation does not ask for them again (a one-time code works once).
#[derive(Debug, Clone, Copy)]
pub(super) struct Proved;

// ---------------------------
//   terminal_router
// ---------------------------
/// What this socket answers: the gateway's own people, tokens and approvals, the way back in, and
/// the core's API, all behind person. users are those that may connect.
pub fn terminal_router(gateway: &Arc<Gateway>, users: Vec<u32>) -> Router {
    let users = Arc::new(users);
    Router::new()
        .route("/api/v1/users", get(get_users).post(post_user))
        .route("/api/v1/users/{name}", axum::routing::put(put_user).delete(delete_user))
        .route("/api/v1/tokens", get(get_tokens).post(post_token))
        .route("/api/v1/tokens/{id}", axum::routing::delete(delete_token))
        .route(APPROVALS_PREFIX, get(get_approvals))
        .route("/api/v1/approvals/{id}/approve", post(post_approve))
        .route("/api/v1/approvals/{id}/deny", post(post_deny))
        .route(RECOVER_PATH, post(post_recover))
        .route(HEALTH_PATH, get(super::healthz))
        .route_layer(middleware::from_fn(finished))
        .fallback(any(forward))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), person))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let users = Arc::clone(&users);
            async move {
                let peer = request.extensions().get::<axum::extract::ConnectInfo<Peer>>();
                match peer.and_then(|axum::extract::ConnectInfo(Peer(uid))| *uid) {
                    Some(uid) if users.contains(&uid) => next.run(request).await,
                    _ => error(403, "forbidden"),
                }
            }
        }))
        .with_state(Arc::clone(gateway))
}

// ---------------------------
//   person
// ---------------------------
/// Who a request is run for: the person whose name, password and code it brings.
async fn person(State(gateway): State<Arc<Gateway>>, mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(Terminal);
    let path = request.uri().path().to_string();
    if path == RECOVER_PATH || path == HEALTH_PATH {
        return next.run(request).await;
    }
    let headers = request.headers();
    let [name, password, code] = [PERSON, REAUTH_PASSWORD, REAUTH_CODE].map(|header| header_decoded(headers, header));
    if name.is_empty() {
        let root = |kind: Kind| Identity {
            name: "root".into(),
            kind,
            roles: vec![roles::ADMIN.into()],
            plans: None,
            subject: String::new(),
        };
        if request.method() == Method::POST && path == RECOVERY_PATH && !gateway.auth.enabled() {
            // Where another admin must approve, there is none yet.
            if gateway.approvals.enabled() {
                return error(409, "setup_required");
            }
            request.extensions_mut().insert(root(Kind::Local));
            request.extensions_mut().insert(Proved);
            return next.run(request).await;
        }
        if request.method() != Method::GET || !LOOK.contains(&path.as_str()) {
            return error(403, "reauth_required");
        }
        // Of no kind that could change anything: reauthenticate refuses a token.
        request.extensions_mut().insert(root(Kind::Token));
        return next.run(request).await;
    }
    match check_login(&gateway, COMMAND_CLIENT, &name, &password, &code).await {
        Ok(who) => {
            request.extensions_mut().insert(who);
            request.extensions_mut().insert(Proved);
            next.run(request).await
        }
        Err(refused) => refused,
    }
}

// ---------------------------
//   post_recover
// ---------------------------
/// Let the main account back in: {password} gives it another password, {second_factor: true}
/// takes its second factor away. Its sessions end, and the count of wrong passwords starts again:
/// who forgot theirs has just used it up. The answer says who it is, and whether passwords log in.
async fn post_recover(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let by = crate::text::name_of_header(header_text(request.headers(), HEADER_USER));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(password) = field(&data, "password", true).map(str::to_string) else {
        return error(400, "invalid_document");
    };
    let second_factor = data.get("second_factor") == Some(&json!(true));
    let auth = &gateway.auth;
    if !auth.enabled() {
        return error(409, "setup_required");
    }
    let mut removed = false;
    let done = if second_factor {
        match auth.remove_totp(&auth.username()) {
            Ok(had) => removed = had,
            Err(err) => return save_failed(&gateway, &err),
        }
        "Second factor of the main account removed"
    } else {
        let store = Arc::clone(auth);
        match tokio::task::spawn_blocking(move || store.recover_password(&password)).await {
            Ok(Ok(())) => "New password of the main account set",
            Ok(Err(AuthError::Code(code))) => return refused(code),
            Ok(Err(AuthError::Io(err))) => return save_failed(&gateway, &err),
            Err(_) => return error(500, "internal_error"),
        }
    };
    let username = auth.username();
    if removed || !second_factor {
        auth.end_sessions_of(Kind::Owner, &username, None);
        gateway.logins.forget();
        gateway.audit(&by, COMMAND_CLIENT, &format!("{done} ({username:?}); its sessions ended"));
    }
    axum::Json(json!({
        "username": username,
        "second_factor": auth.totp_enabled(&username),
        "removed": removed,
        "local_login": gateway.local_login(),
    }))
    .into_response()
}
