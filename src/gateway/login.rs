//! Logging in and out, the first setup, a person's own password, the second factor (TOTP)
//! and the password asked again for a sensitive request.

use super::{
    AUTH_FAILURE_DELAY, Arc, AuthError, Code, Gateway, HeaderMap, HeaderValue, Identity, IntoResponse, Kind, REAUTH_CODE,
    REAUTH_PASSWORD, Request, Response, State, StatusCode, TooManyAttempts, Value, client_of, cookie, error, field, header,
    header_decoded, is_https, json, read_object, totp, with_session,
};
use crate::auth::password_lengths;

/// The name an authenticator app shows beside the account.
const TOTP_ISSUER: &str = "QuickRest";

// ---------------------------
//   post_login
// ---------------------------
/// Check the credentials and open a session.
pub(super) async fn post_login(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(username), Some(password), Some(code)) = (
        field(&data, "username", false),
        field(&data, "password", false),
        field(&data, "code", true),
    ) else {
        return error(400, "invalid_document");
    };
    match check_login(&gateway, &address, username, password, code).await {
        Ok(who) => {
            gateway.audit(&who.audit_name(), &address, "Login");
            with_session(&gateway, who, json!({"ok": true}), secure)
        }
        Err(refused) => refused,
    }
}

// ---------------------------
//   check_login
// ---------------------------
/// Who these credentials are, checked for a client: counted, slowed down and logged when they are
/// wrong. Else the answer to give.
pub(super) async fn check_login(
    gateway: &Gateway,
    address: &str,
    username: &str,
    password: &str,
    code: &str,
) -> Result<Identity, Response> {
    // Single sign-on only: no password is the way in, so none is checked. Nothing is told of a
    // guess, and nobody makes the server hash passwords.
    if !gateway.local_login() {
        return Err(error(403, "local_login_off"));
    }
    if gateway.logins.blocked(address) {
        return Err(error(429, "too_many_attempts"));
    }
    let (auth, user, pass, code) = (
        Arc::clone(&gateway.auth),
        username.to_string(),
        password.to_string(),
        code.to_string(),
    );
    // The code is checked (and used up) only after a right password: a wrong guess of the
    // password must not burn the owner's current code. A right password with the second
    // factor on and no code yet asks for the code: the page shows its field only then.
    let checked = gateway
        .password_work(address, move || -> std::io::Result<Login> {
            let Some(who) = auth.login(&user, &pass) else {
                return Ok(Login::Wrong);
            };
            if !auth.totp_enabled(&who.name) {
                return Ok(Login::Right(who));
            }
            if code.trim().is_empty() {
                return Ok(Login::CodeRequired);
            }
            Ok(match auth.check_code(&who.name, &code)? {
                Code::Right => Login::Right(who),
                Code::Wrong => Login::WrongCode(who),
                Code::Locked => Login::CodeLocked(who),
            })
        })
        .await;
    let (checked, _turn) = match checked {
        Ok(done) => done,
        Err(TooManyAttempts) => return Err(error(429, "too_many_attempts")),
    };
    match checked {
        Err(err) => Err(save_failed(gateway, &err)),
        Ok(Login::CodeRequired) => Err(error(401, "code_required")),
        Ok(Login::Wrong) => {
            gateway.failed_login(address);
            // A name nobody has is not written: it may be the password, typed in the wrong
            // field, and everyone who logs in reads the log.
            let whose = gateway
                .auth
                .identity(username)
                .map_or_else(|| "a username nobody has".to_string(), |who| format!("{:?}", who.name));
            gateway.event(address, &format!("Wrong login for {whose}"));
            tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            Err(error(401, "wrong_credentials"))
        }
        Ok(Login::WrongCode(who)) => {
            gateway
                .wrong_code(&who, address, "Wrong code at the login, after the right password")
                .await;
            Err(error(401, "wrong_code"))
        }
        Ok(Login::CodeLocked(who)) => {
            gateway
                .wrong_code(&who, address, "A code at the login while the codes are refused")
                .await;
            Err(error(429, "code_locked"))
        }
        Ok(Login::Right(who)) => {
            gateway.logins.succeeded(address);
            Ok(who)
        }
    }
}

/// What a login attempt gave.
pub(super) enum Login {
    /// Wrong username or password.
    Wrong,
    /// Right password, the second factor is on and no code came: ask for it.
    CodeRequired,
    /// Right password, wrong one-time code.
    WrongCode(Identity),
    /// Right password, a one-time code not checked: the account's codes are refused for now.
    CodeLocked(Identity),
    /// Everything right: who logged in.
    Right(Identity),
}

// ---------------------------
//   post_logout
// ---------------------------
/// Close the session.
pub(super) async fn post_logout(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    gateway.auth.end_session(cookie(request.headers()).as_deref());
    let mut response = axum::Json(json!({"ok": true})).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("qr_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict"),
    );
    response
}

// ---------------------------
//   get_auth
// ---------------------------
/// Whether credentials exist (else the setup is needed), where they come from, and the username for a session.
pub(super) async fn get_auth(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let token = cookie(request.headers());
    // Before the login, nothing about the account.
    let who = gateway.auth.session(token.as_deref());
    let mut status = gateway.auth.status(who.as_ref());
    status["local_login"] = json!(gateway.local_login());
    status["sso"] = json!({"enabled": gateway.sso.enabled(), "name": gateway.sso.name()});
    status["four_eyes"] = json!(gateway.approvals.enabled());
    if let Some(who) = &who {
        status["approvals_waiting"] = json!(gateway.approvals.waiting(who));
    }
    if who.is_some() {
        status["fresh"] = json!(gateway.auth.fresh_until(token.as_deref()).is_some());
    }
    axum::Json(status).into_response()
}

/// The answer of a change of the accounts that is refused; of a password's, with how long one
/// may be, for the page's text.
pub(super) fn refused(code: &str) -> Response {
    if code != "password_too_short" {
        return error(400, code);
    }
    let body = json!({"error": code, "number": crate::errors::code(code), "params": password_lengths(), "problems": []});
    (StatusCode::BAD_REQUEST, axum::Json(body)).into_response()
}

/// The answer of a failed write of the credentials.
pub(super) fn save_failed(gateway: &Gateway, err: &std::io::Error) -> Response {
    (gateway.log)(&format!("ERROR: cannot save the credentials: {err}"));
    error(500, "save_failed")
}

// ---------------------------
//   post_setup
// ---------------------------
/// Create the first credentials with the setup code from the log, and log in.
pub(super) async fn post_setup(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if gateway.auth.enabled() {
        return error(409, "already_set_up");
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(code), Some(username), Some(password)) = (
        field(&data, "code", false),
        field(&data, "username", false),
        field(&data, "password", false),
    ) else {
        return error(400, "invalid_document");
    };
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    if !gateway.setup.check(code) {
        gateway.failed_login(&address);
        gateway.event(&address, "Wrong setup code");
        tokio::time::sleep(AUTH_FAILURE_DELAY).await;
        return error(401, "wrong_setup_code");
    }
    let (auth, user, pass) = (Arc::clone(&gateway.auth), username.to_string(), password.to_string());
    let (made, _turn) = match gateway
        .password_work(&address, move || auth.set_credentials(&user, &pass, ""))
        .await
    {
        Ok(done) => done,
        Err(TooManyAttempts) => return error(429, "too_many_attempts"),
    };
    match made {
        Err(AuthError::Code(code)) => refused(code),
        Err(AuthError::Io(err)) => save_failed(&gateway, &err),
        Ok(_) => {
            gateway.auth.end_all_sessions();
            gateway.logins.succeeded(&address);
            gateway.setup.used();
            let Some(who) = gateway.auth.identity(&gateway.auth.username()) else {
                return error(500, "internal_error");
            };
            gateway.audit(&who.audit_name(), &address, "First setup done: credentials created");
            let status = gateway.auth.status(Some(&who));
            with_session(&gateway, who, status, secure)
        }
    }
}

// ---------------------------
//   put_auth
// ---------------------------
/// Change one's own password (and, for the main account, the username), with the current
/// password. The person's other sessions end; this one gets a new session.
pub(super) async fn put_auth(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = gateway.auth.session(cookie(request.headers()).as_deref()) else {
        return error(401, "unauthorized");
    };
    if !who.has_password() {
        return error(409, "account_elsewhere");
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(username), Some(password), Some(current)) = (
        field(&data, "username", true),
        field(&data, "password", true),
        field(&data, "current", true),
    ) else {
        return error(400, "invalid_document");
    };
    // The current password is a password check like a login: a stolen session must not guess it freely.
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    let (auth, user, pass, current, name, owner) = (
        Arc::clone(&gateway.auth),
        username.to_string(),
        password.to_string(),
        current.to_string(),
        who.name.clone(),
        who.kind == Kind::Owner,
    );
    let work = move || {
        if owner {
            auth.set_credentials(&user, &pass, &current).map(|_| ())
        } else {
            auth.set_password(&name, &current, &pass)
        }
    };
    let (changed, _turn) = match gateway.password_work(&address, work).await {
        Ok(done) => done,
        Err(TooManyAttempts) => return error(429, "too_many_attempts"),
    };
    match changed {
        Err(AuthError::Code(code)) => {
            if code == "wrong_password" {
                gateway.failed_login(&address);
                gateway.event(&address, "Wrong current password when changing the credentials");
                tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            }
            refused(code)
        }
        Err(AuthError::Io(err)) => save_failed(&gateway, &err),
        Ok(()) => {
            gateway.auth.end_sessions_of(who.kind, &who.name, None);
            let now = if owner { gateway.auth.username() } else { who.name.clone() };
            let Some(after) = gateway.auth.identity(&now) else {
                return error(500, "internal_error");
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Own credentials changed, now for {now:?}; the other sessions ended"),
            );
            let status = gateway.auth.status(Some(&after));
            with_session(&gateway, after, status, secure)
        }
    }
}

/// The JSON object of a request that needs a session of someone with a password here, who
/// it is and the client; or the answer to give.
pub(super) async fn session_object(
    gateway: &Gateway,
    request: Request,
) -> Result<(serde_json::Map<String, Value>, Identity, String, bool), Response> {
    let Some(who) = gateway.auth.session(cookie(request.headers()).as_deref()) else {
        return Err(error(401, "unauthorized"));
    };
    if !who.has_password() {
        return Err(error(409, "account_elsewhere"));
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    Ok((read_object(request.into_body()).await?, who, address, secure))
}

// ---------------------------
//   post_totp
// ---------------------------
/// Make a secret for the second factor and show it (with a session): as it is, as the address
/// an authenticator app takes, and as that address's QR code to scan (null when the name
/// makes it too long for one). It is in force only once confirmed.
pub(super) async fn post_totp(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let who = match session_object(&gateway, request).await {
        Ok((_, who, ..)) => who,
        Err(response) => return response,
    };
    match gateway.auth.begin_totp(&who.name) {
        Ok(secret) => {
            let uri = totp::uri(&secret, &who.name, TOTP_ISSUER);
            axum::Json(json!({"qr": crate::qr::data_url(&uri), "uri": uri, "secret": secret})).into_response()
        }
        Err(AuthError::Code(code)) => error(409, code),
        Err(AuthError::Io(err)) => save_failed(&gateway, &err),
    }
}

// ---------------------------
//   totp_change
// ---------------------------
/// Confirm (on) or disable the second factor with the current password and a code; every other session ends.
pub(super) async fn totp_change(gateway: Arc<Gateway>, request: Request, on: bool) -> Response {
    let (data, who, address, secure) = match session_object(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let (Some(current), Some(code)) = (field(&data, "current", false), field(&data, "code", false)) else {
        return error(400, "invalid_document");
    };
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    let (auth, current, code, name) = (
        Arc::clone(&gateway.auth),
        current.to_string(),
        code.to_string(),
        who.name.clone(),
    );
    let work = move || {
        if on {
            auth.confirm_totp(&name, &current, &code)
        } else {
            auth.disable_totp(&name, &current, &code)
        }
    };
    let (changed, _turn) = match gateway.password_work(&address, work).await {
        Ok(done) => done,
        Err(TooManyAttempts) => return error(429, "too_many_attempts"),
    };
    match changed {
        Err(AuthError::Code(code)) => {
            if code == "wrong_password" {
                gateway.failed_login(&address);
                gateway.event(&address, "Wrong password when changing the second factor");
                tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            } else if code == "wrong_code" || code == "code_locked" {
                gateway
                    .wrong_code(&who, &address, "Wrong code when changing the second factor")
                    .await;
            }
            error(if code == "code_locked" { 429 } else { 400 }, code)
        }
        Err(AuthError::Io(err)) => save_failed(&gateway, &err),
        Ok(recovery) => {
            gateway.auth.end_sessions_of(who.kind, &who.name, None);
            let done = if on {
                "Own second factor turned on"
            } else {
                "Own second factor turned off"
            };
            gateway.audit(&who.audit_name(), &address, &format!("{done}; the other sessions ended"));
            let mut body = gateway.auth.status(Some(&who));
            if on {
                body["recovery"] = json!(recovery);
            }
            with_session(&gateway, who, body, secure)
        }
    }
}

// ---------------------------
//   post_totp_confirm
// ---------------------------
/// Turn the second factor on; the answer holds the recovery codes, shown this once.
pub(super) async fn post_totp_confirm(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    totp_change(gateway, request, true).await
}

// ---------------------------
//   post_totp_disable
// ---------------------------
/// Turn the second factor off.
pub(super) async fn post_totp_disable(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    totp_change(gateway, request, false).await
}

// ---------------------------
//   reauthenticate
// ---------------------------
/// Check that who is the one at the keyboard, for a protected request; None when so, else the answer to give.
///
/// Someone with a password here sends it again (and a code): counted like a login, wrong
/// ones go to the limiter and slow down. A person of single sign-on signs in again at the
/// provider, which makes the session fresh for a few minutes. A token never passes: a
/// script cannot do what needs a person.
pub(super) async fn reauthenticate(gateway: &Gateway, who: &Identity, headers: &HeaderMap, address: &str) -> Option<Response> {
    match who.kind {
        Kind::Owner | Kind::Local => {}
        Kind::Sso => {
            return if gateway.auth.fresh_until(cookie(headers).as_deref()).is_some() {
                None
            } else {
                Some(error(403, "reauth_sso"))
            };
        }
        Kind::Token | Kind::Metrics => return Some(error(403, "reauth_impossible")),
    }
    let password = header_decoded(headers, REAUTH_PASSWORD);
    let code = header_decoded(headers, REAUTH_CODE);
    if password.is_empty() {
        return Some(error(403, "reauth_required"));
    }
    if gateway.logins.blocked(address) {
        return Some(error(429, "too_many_attempts"));
    }
    let (auth, name) = (Arc::clone(&gateway.auth), who.name.clone());
    // None: the password was wrong. Else what the code was (right without a second factor).
    let checked = gateway
        .password_work(address, move || -> std::io::Result<Option<Code>> {
            if !auth.check(&name, &password) {
                return Ok(None);
            }
            if auth.totp_enabled(&name) {
                auth.check_code(&name, &code).map(Some)
            } else {
                Ok(Some(Code::Right))
            }
        })
        .await;
    let (checked, _turn) = match checked {
        Ok(done) => done,
        Err(TooManyAttempts) => return Some(error(429, "too_many_attempts")),
    };
    match checked {
        Err(err) => Some(save_failed(gateway, &err)),
        Ok(Some(Code::Right)) => None,
        Ok(None) => {
            gateway.failed_login(address);
            gateway.event(address, "Wrong password for a protected operation");
            tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            Some(error(403, "reauth_wrong"))
        }
        Ok(Some(Code::Wrong)) => {
            gateway.wrong_code(who, address, "Wrong code for a protected operation").await;
            Some(error(403, "reauth_wrong"))
        }
        Ok(Some(Code::Locked)) => {
            gateway
                .wrong_code(who, address, "A code for a protected operation while the codes are refused")
                .await;
            Some(error(429, "code_locked"))
        }
    }
}
