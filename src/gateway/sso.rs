//! Single sign-on (OIDC): the round trip to the provider, and its settings.

use super::four_eyes::last_admin;
use super::people::admin_request;
use super::{
    Arc, Gateway, HashMap, HeaderMap, HeaderValue, Instant, IntoResponse, Kind, Request, Response, Sso, State, StatusCode,
    Value, asset, client_of, cookie, error, field, found, header, is_https, json, oidc, read_object, who_of,
};

// ---------------------------
//   state_cookie
// ---------------------------
/// The cookie that binds a login at the provider to this browser (empty and ended: removed).
///
/// SameSite=Lax: the provider sends the browser back with a navigation of its own site,
/// which a Strict cookie would miss. Only the two paths of single sign-on see it.
pub(super) fn state_cookie(state: &str, secure: bool) -> HeaderValue {
    let age = if state.is_empty() {
        0
    } else {
        oidc::PENDING_LIFETIME.as_secs()
    };
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{}={state}; Max-Age={age}; Path={}; HttpOnly; SameSite=Lax{secure}",
        oidc::STATE_COOKIE,
        oidc::START_PATH
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// The state cookie of a request.
pub(super) fn state_of(headers: &HeaderMap) -> String {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == oidc::STATE_COOKIE)
        .map(|(_, value)| value.to_string())
        .unwrap_or_default()
}

/// Back to the login page with a single sign-on error code, the state cookie removed.
pub(super) fn sso_back(code: &str, secure: bool) -> Response {
    let location =
        HeaderValue::from_str(&format!("/login?sso_error={code}")).unwrap_or_else(|_| HeaderValue::from_static("/login"));
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, location),
            (header::SET_COOKIE, state_cookie("", secure)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

/// An embedded page that ends a trip to the provider, the state cookie removed.
pub(super) fn sso_page(name: &str, secure: bool) -> Response {
    let mut response = asset(name, None);
    let headers = response.headers_mut();
    headers.remove(header::ETAG);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.append(header::SET_COOKIE, state_cookie("", secure));
    response
}

// ---------------------------
//   sso_start
// ---------------------------
/// Send the browser to the provider to log in; with ?reauth=1 and a session of the
/// provider, to sign in again there (the page opens it in a window of its own).
pub(super) async fn sso_start(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let reauth = request.uri().query().is_some_and(|q| q.split('&').any(|p| p == "reauth=1"));
    if !gateway.auth.enabled() {
        return found("/login");
    }
    if !gateway.sso.enabled() {
        return sso_back("sso_off", secure);
    }
    let session = if reauth {
        let token = cookie(request.headers());
        match gateway.auth.session(token.as_deref()) {
            Some(who) if who.kind == Kind::Sso => token,
            _ => return sso_back("sso_expired", secure),
        }
    } else {
        None
    };
    match gateway.sso.start(session, &address).await {
        Ok((url, state)) => {
            let Ok(location) = HeaderValue::from_str(&url) else {
                return sso_back("sso_unavailable", secure);
            };
            (
                StatusCode::FOUND,
                [
                    (header::LOCATION, location),
                    (header::SET_COOKIE, state_cookie(&state, secure)),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
            )
                .into_response()
        }
        Err(err) => {
            (gateway.log)(&format!("ERROR: single sign-on cannot start: {err}"));
            sso_back("sso_unavailable", secure)
        }
    }
}

// ---------------------------
//   sso_callback
// ---------------------------
/// The provider sends the browser back: check that this browser started the login (the
/// state cookie), turn the code into who it is, and open a session (or, for a sign-in
/// again, let the session do protected operations for a few minutes).
pub(super) async fn sso_callback(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let query: HashMap<String, String> = url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect();
    let state = query.get("state").cloned().unwrap_or_default();
    let bound = state_of(request.headers());
    let same: bool = subtle::ConstantTimeEq::ct_eq(state.as_bytes(), bound.as_bytes()).into();
    if state.is_empty() || !same {
        // Not this browser's login: a link someone sent, or the cookie ended.
        gateway.event(
            &address,
            "Single sign-on: a return from the provider without this browser's login",
        );
        return sso_back("sso_expired", secure);
    }
    if let Some(problem) = query.get("error") {
        let reauth = gateway.sso.abandon(&state);
        let said = query
            .get("error_description")
            .map(|d| crate::text::clip(d, 200))
            .unwrap_or_default();
        gateway.event(
            &address,
            &format!(
                "Single sign-on: the provider ended the login: {:?} {said:?}",
                crate::text::clip(problem, 64)
            ),
        );
        return if reauth == Some(true) {
            sso_page("sso-done.html", secure)
        } else {
            sso_back("sso_cancelled", secure)
        };
    }
    let code = query.get("code").cloned().unwrap_or_default();
    match gateway.sso.finish(&state, &code).await {
        Err((code, text)) => {
            gateway.event(&address, &format!("Single sign-on refused: {text}"));
            sso_back(code, secure)
        }
        Ok(oidc::Finished { who, session: None }) => {
            gateway.logins.succeeded(&address);
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Login (single sign-on, {})", who.roles.join(", ")),
            );
            let mut response = sso_page("sso-in.html", secure);
            response.headers_mut().append(
                header::SET_COOKIE,
                gateway.session_cookie(who, oidc::SSO_SESSION_LIFETIME, secure),
            );
            response
        }
        Ok(oidc::Finished {
            who,
            session: Some(token),
        }) => match gateway.auth.session(Some(&token)) {
            // The same person of the same provider: not whoever is signed in at the provider now.
            Some(current) if current.subject == who.subject => {
                gateway.auth.set_fresh(&token, Instant::now() + oidc::FRESH_FOR);
                gateway.audit(&who.audit_name(), &address, "Signed in again at the provider");
                sso_page("sso-done.html", secure)
            }
            Some(current) => {
                gateway.event(
                    &address,
                    &format!(
                        "Single sign-on: {:?} signed in again as {:?}, another person",
                        current.audit_name(),
                        who.audit_name()
                    ),
                );
                sso_back("sso_other_person", secure)
            }
            None => sso_back("sso_expired", secure),
        },
    }
}

// ---------------------------
//   get_oidc
// ---------------------------
/// The settings of single sign-on (admins only), without the client secret.
pub(super) async fn get_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    axum::Json(gateway.sso.status()).into_response()
}

/// The answer of a change of single sign-on that could not be made.
pub(super) fn sso_failed(gateway: &Gateway, err: oidc::SsoError) -> Response {
    match err {
        oidc::SsoError::Code(code @ ("sso_from_env" | "changed_elsewhere")) => error(409, code),
        oidc::SsoError::Code(code) => error(400, code),
        oidc::SsoError::Io(err) => {
            (gateway.log)(&format!("ERROR: cannot save {}: {err}", oidc::OIDC_FILE));
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   put_oidc
// ---------------------------
/// Set single sign-on (a protected operation). A client secret sent as null keeps the one
/// saved. Passwords can be off only from a session of the provider, opened with the very login
/// saved now: proof that it works. Else a mistake in the address of a new provider would leave no
/// way in; nor would rules that make nobody an admin. The sessions of the provider end (its rules
/// may have changed), but the caller's.
pub(super) async fn put_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let token = cookie(request.headers());
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let keep_secret = data.get("client_secret").is_none_or(Value::is_null);
    let read = data.get("rev").and_then(Value::as_str).map(str::to_string);
    let mut data = Value::Object(data);
    if keep_secret {
        data["client_secret"] = json!("");
    }
    let Ok(settings) = serde_json::from_value::<oidc::Settings>(data) else {
        return error(400, "invalid_document");
    };
    let proved = || {
        who.kind == Kind::Sso
            && gateway
                .sso
                .settings()
                .is_some_and(|now| now.same_login(&settings, keep_secret))
    };
    if !settings.local_login && !proved() {
        return error(409, "sso_untested");
    }
    if !settings.local_login && !settings.makes_admins() {
        return error(409, "sso_no_admin");
    }
    if let Some(refused) = last_admin(&gateway, None, Some(&settings)) {
        return refused;
    }
    let (issuer, rules, local) = (settings.issuer.clone(), settings.rules.len(), settings.local_login);
    let worker = Arc::clone(&gateway);
    match tokio::task::spawn_blocking(move || worker.sso.save(settings, keep_secret, read.as_deref())).await {
        Ok(Ok(())) => {
            let mut ended = vec![Kind::Sso];
            if !gateway.local_login() {
                ended.extend([Kind::Owner, Kind::Local]);
            }
            gateway.auth.end_sessions_of_kinds(&ended, token.as_deref());
            let passwords = if local {
                "passwords log in too"
            } else {
                "passwords do not log in"
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Single sign-on set: {issuer}, {rules} rules, {passwords}"),
            );
            axum::Json(gateway.sso.status()).into_response()
        }
        Ok(Err(err)) => sso_failed(&gateway, err),
        Err(_) => error(500, "save_failed"),
    }
}

// ---------------------------
//   delete_oidc
// ---------------------------
/// Turn single sign-on off (a protected operation): passwords log in again, and the
/// sessions of the provider end.
pub(super) async fn delete_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if let Some(refused) = last_admin(&gateway, None, None) {
        return refused;
    }
    let worker = Arc::clone(&gateway);
    match tokio::task::spawn_blocking(move || worker.sso.remove()).await {
        Ok(Ok(())) => {
            gateway.auth.end_sessions_of_kinds(&[Kind::Sso], None);
            gateway.audit(&who.audit_name(), &address, "Single sign-on removed");
            axum::Json(gateway.sso.status()).into_response()
        }
        Ok(Err(err)) => sso_failed(&gateway, err),
        Err(_) => error(500, "save_failed"),
    }
}

// ---------------------------
//   post_oidc_test
// ---------------------------
/// Check a provider before saving it (admins only): its description, or what is wrong in words.
pub(super) async fn post_oidc_test(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    if !who.is_admin() {
        return error(403, "role_forbidden");
    }
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(issuer), Some(ca)) = (field(&data, "issuer", false), field(&data, "ca", true)) else {
        return error(400, "invalid_document");
    };
    let ca = if ca.trim().is_empty() {
        gateway.sso.settings().map(|s| s.ca).unwrap_or_default()
    } else {
        ca.to_string()
    };
    match Sso::test(issuer.trim(), &ca).await {
        Ok(found) => axum::Json(json!({"ok": true, "provider": found})).into_response(),
        Err(text) => axum::Json(json!({"ok": false, "detail": text})).into_response(),
    }
}
