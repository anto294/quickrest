use super::*;
use crate::api::tests::{Core, call, start};
use crate::tls::{self, Admission, Admit};
use std::sync::atomic::{AtomicBool, Ordering};
use tower::ServiceExt;

/// A gateway in front of a test core, its log, and the core.
async fn setup(dir: &std::path::Path, env: &[(&str, &str)]) -> (Arc<Gateway>, Router, Arc<Mutex<Vec<String>>>, Core) {
    let core = start(&dir.join("core"), None, false).await;
    let web = dir.join("web");
    std::fs::create_dir_all(&web).unwrap();
    let mut environment: Env = env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    environment.insert(CORE_SOCKET_ENV.into(), core.socket.to_string_lossy().into_owned());
    environment.insert(WEB_DIR_ENV.into(), web.to_string_lossy().into_owned());
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    let log: Log = Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string()));
    let built = build(&environment, &log).unwrap();
    let router = router(&built.gateway);
    (built.gateway, router, lines, core)
}

/// An answer: (status, headers, body).
async fn send(
    router: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
    from: &str,
) -> (u16, HeaderMap, String) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "nas.local");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::from(body.to_string())).unwrap();
    request.extensions_mut().insert(ClientInfo {
        addr: from.parse().unwrap(),
        secure: false,
    });
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (status, headers, String::from_utf8_lossy(&bytes).into_owned())
}

/// The session cookie of a Set-Cookie header.
fn session_of(headers: &HeaderMap) -> String {
    let value = headers[header::SET_COOKIE].to_str().unwrap();
    value.split(';').next().unwrap().to_string()
}

const FETCH: (&str, &str) = (CSRF_HEADER, "fetch");
const LAN: &str = "192.168.1.5";

#[test]
fn networks_and_hosts() {
    let private = parse_allow("").unwrap();
    assert_eq!(private.len(), DEFAULT_ALLOW.len());
    assert_eq!(parse_allow("private, 2a02:1::5/64").unwrap().len(), DEFAULT_ALLOW.len() + 1);
    assert_eq!(parse_allow("all").unwrap().len(), 2);
    assert_eq!(parse_allow("10.1.2.3").unwrap()[0].to_string(), "10.1.2.3/32");
    assert!(parse_allow("nope").is_err());
    assert!(allowed("192.168.1.1".parse().unwrap(), &private));
    assert!(allowed("::ffff:10.0.0.1".parse().unwrap(), &private));
    assert!(allowed("127.0.0.1".parse().unwrap(), &[]));
    assert!(!allowed("8.8.8.8".parse().unwrap(), &private));
    assert!(refused_hint("2a02:1:2:3::5".parse().unwrap()).contains("2a02:1:2:3::/64"));
    // The trusted proxies: written out one by one, never every address.
    assert!(parse_proxies("").unwrap().is_empty());
    let proxies = parse_proxies("127.0.0.1, 10.0.0.0/24 ::1").unwrap();
    assert_eq!(proxies.len(), 3);
    for bad in ["all", "private", "0.0.0.0/0", "::/0", "proxy.lan"] {
        assert!(parse_proxies(bad).is_err(), "{bad}");
    }
    // The client is the last address of X-Forwarded-For that is not a proxy's.
    let client = |lines: &[&str]| {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append("x-forwarded-for", HeaderValue::from_str(line).unwrap());
        }
        forwarded_client(&headers, &proxies).map(|addr| addr.to_string())
    };
    assert_eq!(client(&[]), None);
    assert_eq!(client(&["203.0.113.7"]).as_deref(), Some("203.0.113.7"));
    // What the client itself sent comes first, and counts for nothing.
    assert_eq!(
        client(&["127.0.0.1, 192.168.1.1, 203.0.113.7"]).as_deref(),
        Some("203.0.113.7")
    );
    assert_eq!(client(&["1.2.3.4, 203.0.113.7, 10.0.0.9"]).as_deref(), Some("203.0.113.7"));
    assert_eq!(
        client(&["1.2.3.4", "203.0.113.7", "10.0.0.9, ::1"]).as_deref(),
        Some("203.0.113.7")
    );
    assert_eq!(client(&["203.0.113.7:4711, [::1]:80"]).as_deref(), Some("203.0.113.7"));
    assert_eq!(client(&["::ffff:203.0.113.7"]).as_deref(), Some("203.0.113.7"));
    assert_eq!(client(&["10.0.0.8, 10.0.0.9"]).as_deref(), Some("10.0.0.8"));
    assert_eq!(client(&["unknown, 10.0.0.9"]).as_deref(), Some("10.0.0.9"));
    assert_eq!(client(&["unknown"]), None);
    assert_eq!(refused_hint("8.8.8.8".parse().unwrap()), "");
    assert_eq!(parse_hosts("").unwrap(), Some(vec![]));
    assert_eq!(parse_hosts("any").unwrap(), None);
    assert_eq!(
        parse_hosts("NAS.example.com., *.x.org").unwrap(),
        Some(vec!["nas.example.com".into(), "*.x.org".into()])
    );
    assert!(parse_hosts("a/b").is_err());
    assert_eq!(host_of("NAS.local:8080").as_deref(), Some("nas.local"));
    assert_eq!(host_of("[::1]:80").as_deref(), Some("::1"));
    assert_eq!(host_of("[zz]").as_deref(), None);
    assert_eq!(host_of("a b"), None);
    let names = vec!["nas.example.com".to_string(), "*.x.org".to_string()];
    assert!(host_allowed("10.0.0.1", Some(&names)));
    assert!(host_allowed("nas", Some(&names)));
    assert!(host_allowed("box.fritz.box", Some(&names)));
    assert!(host_allowed("nas.example.com", Some(&names)));
    assert!(host_allowed("a.x.org", Some(&names)));
    assert!(!host_allowed("evil.com", Some(&names)));
    assert!(host_allowed("evil.com", None));
}

#[test]
fn limits_wrong_passwords() {
    let limiter = LoginLimiter::new(3, Duration::from_secs(60), 8);
    // The checks of a client stand in one line, however its address is written; a few wait at most.
    let line = limiter.join("10.0.0.1").unwrap();
    for _ in 0..LOGIN_MAX_WAITING {
        assert!(Arc::ptr_eq(&line, &limiter.join("::ffff:10.0.0.1").unwrap()));
    }
    assert!(limiter.join("10.0.0.1").is_none(), "one more than may wait");
    assert!(limiter.join("10.0.0.2").is_some(), "another client");
    limiter.leave("10.0.0.2");
    limiter.leave("10.0.0.1");
    assert!(limiter.join("10.0.0.1").is_some(), "one left");
    for _ in 0..=LOGIN_MAX_WAITING {
        limiter.leave("10.0.0.1");
    }
    assert!(
        lock(&limiter.state).lines.is_empty(),
        "nothing is kept of a client that has no check"
    );
    for _ in 0..3 {
        limiter.failed("10.0.0.1");
    }
    assert!(limiter.blocked("10.0.0.1"));
    assert!(limiter.join("10.0.0.1").is_none());
    limiter.succeeded("10.0.0.1");
    assert!(!limiter.blocked("10.0.0.1"));
    // A /64 is slowed down, never refused.
    for i in 0..3 {
        limiter.failed(&format!("2a02::{i}"));
    }
    assert!(!limiter.blocked("2a02::9"));
    assert_eq!(limiter.delay("2a02::9"), Duration::from_secs(2));
    // Past the global limit, only clients that failed are slowed.
    assert!(!limiter.failed("10.0.0.2"));
    assert!(limiter.failed("10.0.0.3"));
    assert!(limiter.delay("10.0.0.3") > Duration::ZERO);
    assert_eq!(limiter.delay("10.0.0.9"), Duration::ZERO);
    assert_eq!(LoginLimiter::network("10.0.0.1"), None);
    assert_eq!(LoginLimiter::client("name"), "name");
}

#[test]
fn setup_codes_and_refusals() {
    let setup = SetupCode::default();
    let code = setup.code().unwrap();
    assert_eq!(code.len(), 19);
    assert!(setup.check(&code.to_uppercase().replace('-', " ")));
    assert!(!setup.check("0000"));
    setup.used();
    assert!(!setup.check(&code));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    let refusals = RefusalLog::new(Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string())));
    for i in 0..30 {
        refusals.write(&format!("r{i}"));
    }
    assert_eq!(lines.lock().unwrap().len(), REFUSED_LOG_MAX + 1);
    // What the gateway logs is one line: a text cannot start an audit line of its own.
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    let plain: Log = Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string()));
    one_line_log(&plain)(&format!("Single sign-on refused: a\n{AUDIT_PREFIX}Login by \"root\""));
    assert_eq!(
        *lines.lock().unwrap(),
        vec![format!("Single sign-on refused: a\\n{AUDIT_PREFIX}Login by \"root\"")]
    );
}

/// Every file of /static/ reachable without a login is one of the page's: a name with no file
/// behind it answered 404 (the icon of 512 pixels was one). And what a browser or a phone asks
/// for without the login's cookie, the manifest and every icon it or a page names, is reachable.
#[test]
fn the_files_reachable_without_a_login_are_there_with_every_icon() {
    for name in PUBLIC_PATHS.iter().filter_map(|path| path.strip_prefix("/static/")) {
        assert!(
            assets::get(name).is_some(),
            "/static/{name} is reachable without a login, but no file of web/"
        );
    }
    let mut asked = Vec::new();
    // A link's attributes, in any order.
    let link = regex::Regex::new(r"<link\s[^>]*>").unwrap();
    let rel = regex::Regex::new(r#"\srel="([^"]*)""#).unwrap();
    let href = regex::Regex::new(r#"\shref="([^"]*)""#).unwrap();
    for page in ["index.html", "login.html"] {
        let html = String::from_utf8_lossy(assets::get(page).unwrap().0).into_owned();
        let mut iphone = false;
        for tag in link.find_iter(&html).map(|found| found.as_str()) {
            let kind = rel.captures(tag).map(|found| found[1].to_string()).unwrap_or_default();
            if ["icon", "apple-touch-icon", "manifest"].contains(&kind.as_str()) {
                iphone |= kind == "apple-touch-icon";
                asked.push(href.captures(tag).unwrap_or_else(|| panic!("{page}: {tag} names no file"))[1].to_string());
            }
        }
        assert!(iphone, "{page} names no icon for the iPhone");
    }
    let manifest: Value = serde_json::from_slice(assets::get("manifest.webmanifest").unwrap().0).unwrap();
    asked.extend(
        manifest["icons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|icon| icon["src"].as_str().unwrap().to_string()),
    );
    for path in &asked {
        assert!(PUBLIC_PATHS.contains(&path.as_str()), "{path} needs a login");
    }
}

#[tokio::test]
async fn first_setup_login_and_forward() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, router, lines, core) = setup(dir.path(), &[]).await;
    let code = gateway.setup.code().unwrap();
    assert!(lines.lock().unwrap().iter().any(|l| l.contains(&code)));
    // Before the setup: only the setup.
    assert_eq!(send(&router, "GET", "/api/v1/status", &[], "", LAN).await.0, 401);
    assert_eq!(send(&router, "GET", "/", &[], "", LAN).await.0, 302);
    assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.2, "ok");
    assert_eq!(
        send(&router, "POST", "/api/v1/setup", &[], "{}", LAN).await.0,
        403,
        "no CSRF header"
    );
    let (status, _, _) = send(
        &router,
        "POST",
        "/api/v1/setup",
        &[FETCH],
        &json!({"code": "1234", "username": "ann", "password": "a-long-password"}).to_string(),
        LAN,
    )
    .await;
    assert_eq!(status, 401);
    assert_eq!(
        send(&router, "POST", "/api/v1/setup", &[FETCH], "{\"code\": 1}", LAN).await.0,
        400
    );
    // A password too short: the answer says how long one may be, for the page's text.
    let short = json!({"code": code, "username": "ann", "password": "short"}).to_string();
    let (status, _, body) = send(&router, "POST", "/api/v1/setup", &[FETCH], &short, LAN).await;
    let lengths =
        json!({"error": "password_too_short", "number": "QR-2061", "params": {"min": 8, "max": 256}, "problems": []});
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()),
        (400, lengths.clone())
    );
    let (status, headers, _) = send(
        &router,
        "POST",
        "/api/v1/setup",
        &[FETCH],
        &json!({"code": code, "username": "ann", "password": "a-long-password"}).to_string(),
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    let session = session_of(&headers);
    assert_eq!(send(&router, "POST", "/api/v1/setup", &[FETCH], "{}", LAN).await.0, 409);
    // A session reaches the core, with the user and client set by the gateway.
    let cookie = ("cookie", session.as_str());
    let (status, headers, body) = send(&router, "GET", "/api/v1/status", &[cookie, (HEADER_USER, "mallory")], "", LAN).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[HEADER_BUFFERING], "no", "no proxy puts it on its disk");
    assert_eq!(headers[header::SERVER], "quickrest");
    assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        send(
            &router,
            "PUT",
            "/api/v1/settings",
            &[cookie, FETCH],
            "{\"max_concurrent\": 2}",
            LAN
        )
        .await
        .0,
        200
    );
    let audit: Vec<String> = core.parts.logs.since(0).into_iter().map(|l| l.text).collect();
    assert!(
        audit.iter().any(|l| l.contains("by \"ann\" from \"192.168.1.5\"")),
        "{audit:?}"
    );
    // Login, logout, wrong passwords.
    let login = |password: &str| json!({"username": "ann", "password": password}).to_string();
    let (status, headers, _) = send(&router, "POST", "/api/v1/login", &[FETCH], &login("a-long-password"), LAN).await;
    assert_eq!(status, 200);
    assert!(
        headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("HttpOnly; SameSite=Strict")
    );
    assert_eq!(
        send(&router, "POST", "/api/v1/login", &[FETCH], &login("wrong"), LAN).await.0,
        401
    );
    assert_eq!(send(&router, "POST", "/api/v1/login", &[FETCH], "[]", LAN).await.0, 400);
    assert_eq!(send(&router, "POST", "/api/v1/login", &[FETCH], "{", LAN).await.0, 400);
    let (_, auth_status, body) = send(&router, "GET", "/api/v1/auth", &[], "", LAN).await;
    assert!(auth_status.contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["username"], "");
    let (_, _, body) = send(&router, "GET", "/api/v1/auth", &[cookie], "", LAN).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["username"], "ann");
    // Basic credentials, for scripts.
    let basic = format!(
        "Basic {}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "ann:a-long-password")
    );
    assert_eq!(
        send(&router, "GET", "/api/v1/status", &[("authorization", &basic)], "", LAN)
            .await
            .0,
        200
    );
    assert_eq!(
        send(&router, "GET", "/api/v1/status", &[("authorization", "Basic eDp5")], "", LAN)
            .await
            .0,
        401
    );
    // Key endpoints need the password again.
    assert_eq!(
        send(&router, "POST", "/api/v1/key/reveal", &[cookie, FETCH], "{}", LAN)
            .await
            .0,
        403
    );
    assert_eq!(
        send(
            &router,
            "POST",
            "/api/v1/key/reveal",
            &[cookie, FETCH, (REAUTH_PASSWORD, "nope")],
            "{}",
            LAN
        )
        .await
        .0,
        403
    );
    let (status, _, body) = send(
        &router,
        "POST",
        "/api/v1/key/reveal",
        &[cookie, FETCH, (REAUTH_PASSWORD, "a-long-password")],
        "{}",
        LAN,
    )
    .await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()["key"].clone()),
        (200, json!("global-key-123"))
    );
    // Any request may bring the password: it is checked then too (a plan's change that
    // removes more snapshots), and a wrong one never reaches the core.
    assert_eq!(
        send(
            &router,
            "PUT",
            "/api/v1/plans/abcd1234",
            &[cookie, FETCH, (REAUTH_PASSWORD, "nope")],
            "{}",
            LAN
        )
        .await
        .0,
        403
    );
    // So do the console's commands that change a repository, and deleting snapshots.
    assert_eq!(
        send(
            &router,
            "POST",
            "/api/v1/repos/abcd1234/snapshots/forget",
            &[cookie, FETCH],
            "{}",
            LAN
        )
        .await
        .0,
        403
    );
    assert_eq!(
        send(
            &router,
            "POST",
            "/api/v1/plans/abcd1234/command/write",
            &[cookie, FETCH],
            "{}",
            LAN
        )
        .await
        .0,
        403
    );
    // An escaped key path never gets past the check by being decoded later.
    assert_eq!(
        send(&router, "POST", "/api/v1/%6Bey/reveal", &[cookie, FETCH], "{}", LAN)
            .await
            .0,
        400
    );
    // CSRF.
    assert_eq!(send(&router, "PUT", "/api/v1/settings", &[cookie], "{}", LAN).await.0, 403);
    assert_eq!(
        send(
            &router,
            "PUT",
            "/api/v1/settings",
            &[cookie, FETCH, ("origin", "http://evil.com")],
            "{}",
            LAN
        )
        .await
        .0,
        403
    );
    assert_eq!(
        send(
            &router,
            "PUT",
            "/api/v1/settings",
            &[cookie, FETCH, ("origin", "http://nas.local")],
            "{}",
            LAN
        )
        .await
        .0,
        200
    );
    assert_eq!(
        send(
            &router,
            "GET",
            "/api/v1/status",
            &[cookie, ("sec-fetch-site", "cross-site")],
            "",
            LAN
        )
        .await
        .0,
        403
    );
    // Paths and methods.
    assert_eq!(send(&router, "GET", "/static/i18n/../x.js", &[], "", LAN).await.0, 404);
    assert_eq!(send(&router, "GET", "/static/i18n/%2e%2e/x.js", &[], "", LAN).await.0, 404);
    assert_eq!(send(&router, "GET", "/other", &[cookie], "", LAN).await.0, 404);
    assert_eq!(
        send(&router, "DELETE", "/api/v1/login", &[cookie, FETCH], "", LAN).await.0,
        405
    );
    let (status, headers, _) = send(&router, "GET", "/static/i18n/en.json", &[], "", LAN).await;
    assert_eq!(status, 200);
    let tag = headers[header::ETAG].to_str().unwrap().to_string();
    assert_eq!(
        send(&router, "GET", "/static/i18n/en.json", &[("if-none-match", &tag)], "", LAN)
            .await
            .0,
        304
    );
    assert_eq!(send(&router, "GET", "/login", &[cookie], "", LAN).await.0, 302);
    // Networks and host names.
    assert_eq!(send(&router, "GET", "/healthz", &[], "", "8.8.8.8").await.0, 403);
    let mut request = axum::http::Request::builder()
        .uri("/login")
        .header("host", "evil.com")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ClientInfo {
        addr: LAN.parse().unwrap(),
        secure: false,
    });
    assert_eq!(router.clone().oneshot(request).await.unwrap().status(), 403);
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("Refused the host name \"evil.com\""))
    );
    // Change the credentials: every session ends, the caller gets a new one.
    let change = json!({"username": "bob", "password": "another-password", "current": "wrong"}).to_string();
    assert_eq!(
        send(&router, "PUT", "/api/v1/auth", &[cookie, FETCH], &change, LAN).await.0,
        400
    );
    let change = json!({"username": "bob", "password": "short", "current": "a-long-password"}).to_string();
    let (status, _, body) = send(&router, "PUT", "/api/v1/auth", &[cookie, FETCH], &change, LAN).await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()),
        (400, lengths.clone())
    );
    let change = json!({"username": "bob", "password": "another-password", "current": "a-long-password"}).to_string();
    let (status, headers, _) = send(&router, "PUT", "/api/v1/auth", &[cookie, FETCH], &change, LAN).await;
    assert_eq!(status, 200);
    assert_eq!(send(&router, "GET", "/api/v1/status", &[cookie], "", LAN).await.0, 401);
    let session = session_of(&headers);
    let cookie = ("cookie", session.as_str());
    // The second factor.
    let (status, _, body) = send(&router, "POST", "/api/v1/auth/totp", &[cookie, FETCH], "{}", LAN).await;
    assert_eq!(status, 200);
    let shown = serde_json::from_str::<Value>(&body).unwrap();
    let secret = shown["secret"].as_str().unwrap().to_string();
    // Its QR code, read back by another reader, is the address an authenticator app takes.
    assert_eq!(
        shown["uri"].as_str().unwrap(),
        format!("otpauth://totp/QuickRest%3Abob?secret={secret}&issuer=QuickRest&algorithm=SHA1&digits=6&period=30")
    );
    assert_eq!(
        crate::qr::tests::read_data_url(shown["qr"].as_str().unwrap()).as_deref(),
        shown["uri"].as_str()
    );
    let now_code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
    let confirm = json!({"current": "another-password", "code": now_code}).to_string();
    let (status, headers, body) = send(&router, "POST", "/api/v1/auth/totp/confirm", &[cookie, FETCH], &confirm, LAN).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["recovery"]
            .as_array()
            .unwrap()
            .len(),
        totp::RECOVERY_CODES
    );
    let recovery_body = body;
    // With the second factor on, the code is asked only after a right password.
    let two = |code: &str| json!({"username": "bob", "password": "another-password", "code": code}).to_string();
    let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two(""), LAN).await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
        (401, json!("code_required"))
    );
    let wrong = json!({"username": "bob", "password": "nope", "code": ""}).to_string();
    let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &wrong, LAN).await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
        (401, json!("wrong_credentials"))
    );
    let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two("000000"), LAN).await;
    assert_eq!(
        (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
        (401, json!("wrong_code"))
    );
    let session = session_of(&headers);
    let cookie = ("cookie", session.as_str());
    let (status, _, _) = send(
        &router,
        "POST",
        "/api/v1/auth/totp/disable",
        &[cookie, FETCH],
        &json!({"current": "another-password", "code": "000000"}).to_string(),
        LAN,
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(
        send(&router, "POST", "/api/v1/auth/totp/disable", &[cookie, FETCH], "{}", LAN)
            .await
            .0,
        400
    );
    assert_eq!(send(&router, "POST", "/api/v1/auth/totp", &[FETCH], "{}", LAN).await.0, 401);
    assert_eq!(
        send(&router, "POST", "/api/v1/logout", &[cookie, FETCH], "", LAN).await.0,
        200
    );
    assert_eq!(send(&router, "GET", "/api/v1/status", &[cookie], "", LAN).await.0, 401);
    // Wrong codes after the right password count for the account, whatever the address:
    // after CODE_MAX_FAILURES (two above), its codes are refused from a new address
    // too, the audit says so once, and a recovery code still logs in.
    for last in 6..9 {
        let (status, _, body) = send(
            &router,
            "POST",
            "/api/v1/login",
            &[FETCH],
            &two("000000"),
            &format!("192.168.1.{last}"),
        )
        .await;
        assert_eq!((status, body.contains("wrong_code")), (401, true), "{body}");
    }
    let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two("000000"), "192.168.1.9").await;
    assert_eq!((status, body.contains("code_locked")), (429, true), "{body}");
    let logged = lines.lock().unwrap().join("\n");
    assert_eq!(logged.matches("AUDIT: Second factor: 5 wrong codes").count(), 1, "{logged}");
    assert!(logged.contains("refused for 15 minutes"), "{logged}");
    let recovery = serde_json::from_str::<Value>(&recovery_body).unwrap()["recovery"][0]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _, _) = send(&router, "POST", "/api/v1/login", &[FETCH], &two(&recovery), "192.168.1.10").await;
    assert_eq!(status, 200);
    core.stop.cancel();
    // The core gone: 502, and an unhealthy check.
    tokio::time::sleep(Duration::from_millis(50)).await;
    std::fs::remove_file(&core.socket).unwrap();
    assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.0, 503);
}

/// Everyone who logs in reads the log: a wrong login names there an account that exists, never a
/// name nobody has, which may be a password typed in the wrong field.
#[tokio::test]
async fn a_password_typed_as_the_username_is_not_logged() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, router, lines, core) =
        setup(dir.path(), &[("WEBUI_USERNAME", "me"), ("WEBUI_PASSWORD", "a-long-password")]).await;
    gateway
        .auth
        .add_user("anna", "the-first-password", &["viewer".to_string()], "me")
        .unwrap();
    let wrong = |username: &str| json!({"username": username, "password": "nope"}).to_string();
    for username in ["me", "anna", "a-long-password", "me "] {
        let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &wrong(username), LAN).await;
        assert_eq!((status, body.contains("wrong_credentials")), (401, true), "{username}");
    }
    let logged = lines.lock().unwrap().join("\n");
    let told: Vec<&str> = logged.lines().filter(|line| line.contains("Wrong login")).collect();
    assert_eq!(
        told,
        [
            format!("Wrong login for \"me\" (from {LAN})"),
            format!("Wrong login for \"anna\" (from {LAN})"),
            format!("Wrong login for a username nobody has (from {LAN})"),
            format!("Wrong login for a username nobody has (from {LAN})"),
        ]
    );
    core.stop.cancel();
}

/// Behind a trusted reverse proxy the client is the one its X-Forwarded-For names: for
/// WEBUI_ALLOW, for the wrong logins and in the log. From anyone else the header is nothing.
#[tokio::test]
async fn behind_a_trusted_proxy() {
    use crate::tls::Admission;
    let dir = tempfile::tempdir().unwrap();
    let (gateway, router, lines, core) = setup(
        dir.path(),
        &[
            ("WEBUI_USERNAME", "me"),
            ("WEBUI_PASSWORD", "a-long-password"),
            ("WEBUI_ALLOW", "192.168.1.0/24"),
            ("WEBUI_TRUSTED_PROXIES", "10.9.9.9"),
        ],
    )
    .await;
    let proxy = "10.9.9.9";
    assert!(lines.lock().unwrap().join("\n").contains("Trusted proxies: 10.9.9.9/32"));
    // The proxy connects though WEBUI_ALLOW does not hold it; a stranger does not.
    assert_eq!(gateway.admit_connection(proxy.parse().unwrap()), Admission::Proxy);
    assert_eq!(gateway.admit_connection(LAN.parse().unwrap()), Admission::Client);
    assert_eq!(gateway.admit_connection("8.8.8.8".parse().unwrap()), Admission::Refused);
    // Through the proxy, WEBUI_ALLOW is about the person, not the proxy.
    let from = |client: &'static str| [("x-forwarded-for", client)];
    assert_eq!(send(&router, "GET", "/login", &from("192.168.1.50"), "", proxy).await.0, 200);
    assert_eq!(send(&router, "GET", "/login", &from("8.8.8.8"), "", proxy).await.0, 403);
    assert_eq!(
        send(&router, "GET", "/login", &from("192.168.1.50, 8.8.8.8"), "", proxy)
            .await
            .0,
        403
    );
    // Without the header the proxy speaks for itself, and it is not in WEBUI_ALLOW.
    assert_eq!(send(&router, "GET", "/login", &[], "", proxy).await.0, 403);
    // Someone who is not the proxy cannot name another address.
    assert_eq!(send(&router, "GET", "/login", &from("8.8.8.8"), "", LAN).await.0, 200);
    // A wrong login through the proxy is the person's, and the log says from where.
    let wrong = json!({"username": "me", "password": "nope", "code": ""}).to_string();
    let (status, _, _) = send(
        &router,
        "POST",
        "/api/v1/login",
        &[FETCH, ("x-forwarded-for", "192.168.1.50")],
        &wrong,
        proxy,
    )
    .await;
    assert_eq!(status, 401);
    let logged = lines.lock().unwrap().join("\n");
    assert!(logged.contains("Wrong login for \"me\" (from 192.168.1.50)"), "{logged}");
    assert!(!gateway.logins.blocked("192.168.1.50") && !gateway.logins.blocked(proxy));
    // A setting that is not a list of addresses trusts nobody.
    let second = tempfile::tempdir().unwrap();
    let (gateway, _, lines, other) = setup(second.path(), &[("WEBUI_TRUSTED_PROXIES", "all")]).await;
    assert!(gateway.proxies.is_empty());
    assert!(
        lines
            .lock()
            .unwrap()
            .join("\n")
            .contains("WEBUI_TRUSTED_PROXIES is not valid")
    );
    other.stop.cancel();
    core.stop.cancel();
}

#[tokio::test]
async fn https_only_and_bad_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, router, lines, core) = setup(
        dir.path(),
        &[
            ("FORCE_HTTPS", "1"),
            ("WEBUI_ALLOW", "nope"),
            ("WEBUI_HOSTS", "a/b"),
            ("METRICS_TOKEN", "short"),
            ("WEBUI_RESET_2FA", "1"),
        ],
    )
    .await;
    assert!(gateway.force_https);
    let logged = lines.lock().unwrap().join("\n");
    assert!(logged.contains("WEBUI_ALLOW is not valid"));
    assert!(logged.contains("WEBUI_HOSTS is not valid"));
    assert!(logged.contains("METRICS_TOKEN is shorter"));
    assert_eq!(
        send(&router, "GET", "/api/v1/status", &[], "", LAN).await.2,
        "{\"error\":\"https_required\",\"number\":\"QR-1008\",\"problems\":[]}"
    );
    let (status, headers, _) = send(&router, "GET", "/login", &[], "", LAN).await;
    assert_eq!((status, headers[header::CACHE_CONTROL].to_str().unwrap()), (200, "no-store"));
    let (status, _, _) = send(&router, "GET", "/login", &[("x-forwarded-proto", "https")], "", LAN).await;
    assert_eq!(status, 200);
    assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.0, 200);
    core.stop.cancel();
    // Missing environment, bad port, a half TLS pair.
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    let log: Log = Arc::new(move |text: &str| kept.lock().unwrap().push(text.to_string()));
    assert!(build(&Env::new(), &log).is_err());
    let mut env: Env = [
        (CORE_SOCKET_ENV, "/s"),
        (WEB_DIR_ENV, dir.path().to_str().unwrap()),
        ("WEBUI_PORT", "x"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
    .collect();
    assert!(build(&env, &log).is_err());
    env.insert("WEBUI_PORT".into(), "8080".into());
    env.insert("TLS_CERT".into(), "/c".into());
    env.insert("ENABLE_TLS".into(), "1".into());
    let built = build(&env, &log).unwrap();
    assert!(built.tls.is_none());
    assert_eq!((built.host.as_str(), built.port), ("0.0.0.0", 8080));
    // run listens until stopped; a port in use is an error.
    env.insert("WEBUI_HOST".into(), "127.0.0.1".into());
    env.insert("WEBUI_PORT".into(), "0".into());
    let stop = tokio_util::sync::CancellationToken::new();
    stop.cancel();
    run(&env, &log, stop.clone()).await.unwrap();
    // It says on which address, when it is one alone; that of IPv6 may be written as in a URL.
    let said = |words: &str| lines.lock().unwrap().iter().any(|line| line.contains(words));
    assert!(said("listening on port 0 of 127.0.0.1 (HTTP) as uid "));
    for (written, host) in [("[::]", "::"), ("::1", "::1"), ("localhost", "127.0.0.1")] {
        env.insert("WEBUI_HOST".into(), written.into());
        assert_eq!(build(&env, &log).unwrap().host, host);
    }
    env.insert("WEBUI_HOST".into(), "0.0.0.0".into());
    run(&env, &log, stop).await.unwrap();
    assert!(said("listening on port 0 (HTTP) as uid "));
    env.insert("WEBUI_HOST".into(), "127.0.0.1".into());
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    env.insert("WEBUI_PORT".into(), taken.local_addr().unwrap().port().to_string());
    assert!(run(&env, &log, tokio_util::sync::CancellationToken::new()).await.is_err());
}

/// The gateway stops itself once the core that started it is gone, and keeps running while it is there.
#[tokio::test]
async fn gateway_stops_without_its_core() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&lines);
    let log: Log = Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string()));
    let stop = tokio_util::sync::CancellationToken::new();
    let parent = std::os::unix::process::parent_id();
    let alive = tokio::spawn(follow_parent(parent, Arc::clone(&log), stop.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!stop.is_cancelled());
    stop.cancel();
    alive.await.unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    follow_parent(parent.wrapping_add(1), log, stop.clone()).await;
    assert!(stop.is_cancelled());
    assert!(lines.lock().unwrap().iter().any(|line| line.contains("is gone")));
}

/// People added by an admin: their roles reach the core, a viewer cannot add anyone, the
/// changes are audited and need the admin's password again, and a change of a person ends
/// their sessions.
#[tokio::test]
async fn people_and_roles() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let json_type = ("content-type", "application/json");
    let login = |user: &str, pass: &str| json!({"username": user, "password": pass}).to_string();
    let (status, headers, _) = send(
        &app,
        "POST",
        "/api/v1/login",
        &[FETCH, json_type],
        &login("admin", "admin-pass"),
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    let admin = session_of(&headers);
    let as_admin = [FETCH, json_type, ("cookie", admin.as_str())];
    let anna = json!({"name": "anna", "password": "anna-pass", "roles": ["viewer"]}).to_string();

    // Adding someone needs the password again.
    let (status, _, body) = send(&app, "POST", "/api/v1/users", &as_admin, &anna, LAN).await;
    assert_eq!((status, body.contains("reauth_required")), (403, true));
    let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
    let (status, _, body) = send(&app, "POST", "/api/v1/users", &reauth, &anna, LAN).await;
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = send(&app, "POST", "/api/v1/users", &reauth, &anna, LAN).await;
    assert_eq!((status, body.contains("user_exists")), (409, true));
    let (status, _, body) = send(&app, "GET", "/api/v1/users", &as_admin, "", LAN).await;
    assert_eq!(status, 200);
    let listed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(listed["users"][0]["roles"], json!(["viewer"]));
    assert_eq!(listed["owner"]["name"], "admin");

    // anna logs in: a viewer reads, and the core refuses her changes.
    let (status, headers, _) = send(
        &app,
        "POST",
        "/api/v1/login",
        &[FETCH, json_type],
        &login("anna", "anna-pass"),
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    let anna_session = session_of(&headers);
    let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
    let (status, _, body) = send(&app, "GET", "/api/v1/auth", &as_anna, "", LAN).await;
    assert_eq!(status, 200);
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (me["username"].clone(), me["kind"].clone(), me["roles"].clone()),
        (json!("anna"), json!("local"), json!(["viewer"]))
    );
    assert_eq!(send(&app, "GET", "/api/v1/status", &as_anna, "", LAN).await.0, 200);
    let (status, _, body) = send(&app, "PUT", "/api/v1/settings", &as_anna, "{}", LAN).await;
    assert_eq!((status, body.contains("role_forbidden")), (403, true));
    assert_eq!(send(&app, "GET", "/api/v1/users", &as_anna, "", LAN).await.0, 403);
    let (status, _, body) = send(&app, "POST", "/api/v1/users", &as_anna, &anna, LAN).await;
    assert_eq!((status, body.contains("role_forbidden")), (403, true));
    // Her own password, and her own second factor.
    let change = json!({"username": "ignored", "password": "anna-new-pass", "current": "anna-pass"}).to_string();
    let (status, headers, _) = send(&app, "PUT", "/api/v1/auth", &as_anna, &change, LAN).await;
    assert_eq!(status, 200);
    let anna_session = session_of(&headers);
    let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
    // A password with accents confirms a protected operation: the header carries it
    // percent-encoded (the core then refuses a viewer, the gateway let her through).
    let change = json!({"username": "ignored", "password": "pàss wörd 100% €", "current": "anna-new-pass"}).to_string();
    let (status, headers, _) = send(&app, "PUT", "/api/v1/auth", &as_anna, &change, LAN).await;
    assert_eq!(status, 200);
    let anna_session = session_of(&headers);
    let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
    for (sent, answer) in [
        ("p%C3%A0ss%20w%C3%B6rd%20100%25%20%E2%82%AC", "role_forbidden"),
        ("p%C3%A0ss%20w%C3%B6rd%20100%25", "reauth_wrong"),
        ("p%E0ss", "reauth_required"),
    ] {
        let with_password = [as_anna[0], as_anna[1], as_anna[2], (REAUTH_PASSWORD, sent)];
        let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &with_password, "{}", LAN).await;
        assert_eq!((status, body.contains(answer)), (403, true), "{sent}: {body}");
    }
    let (status, _, body) = send(&app, "POST", "/api/v1/auth/totp", &as_anna, "{}", LAN).await;
    assert_eq!(status, 200);
    assert!(body.contains("anna"));

    // An admin makes her an operator: her session ends.
    let change = json!({"roles": ["operator"], "totp_off": true}).to_string();
    let (status, _, body) = send(&app, "PUT", "/api/v1/users/anna", &reauth, &change, LAN).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(send(&app, "GET", "/api/v1/status", &as_anna, "", LAN).await.0, 401);
    // What is not sent stays as it is: the password, and her roles below.
    assert_eq!(send(&app, "PUT", "/api/v1/users/anna", &reauth, "{}", LAN).await.0, 200);
    let (status, headers, _) = send(
        &app,
        "POST",
        "/api/v1/login",
        &[FETCH, json_type],
        &login("anna", "pàss wörd 100% €"),
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    let anna_session = session_of(&headers);
    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/auth",
        &[FETCH, ("cookie", anna_session.as_str())],
        "",
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("\"operator\""));
    assert_eq!(send(&app, "PUT", "/api/v1/users/nobody", &reauth, &change, LAN).await.0, 404);
    let (status, _, body) = send(&app, "PUT", "/api/v1/users/anna", &reauth, r#"{"roles": ["root"]}"#, LAN).await;
    assert_eq!((status, body.contains("roles_invalid")), (400, true));

    // Removed: gone, with her session.
    assert_eq!(send(&app, "DELETE", "/api/v1/users/anna", &reauth, "", LAN).await.0, 200);
    assert_eq!(
        send(
            &app,
            "GET",
            "/api/v1/status",
            &[FETCH, ("cookie", anna_session.as_str())],
            "",
            LAN
        )
        .await
        .0,
        401
    );
    assert_eq!(send(&app, "DELETE", "/api/v1/users/anna", &reauth, "", LAN).await.0, 404);

    let lines = lines.lock().unwrap().clone();
    for wanted in [
        "AUDIT: Person \"anna\" added (viewer) by \"admin\"",
        "AUDIT: Login by \"anna\"",
        "AUDIT: Person \"anna\" changed: roles now operator; their sessions ended by \"admin\"",
        "AUDIT: Person \"anna\"; their sessions ended by \"admin\"",
        "AUDIT: Person \"anna\" removed; their sessions ended by \"admin\"",
    ] {
        assert!(lines.iter().any(|l| l.starts_with(wanted)), "{wanted} in {lines:?}");
    }
    drop((gateway, core));
}

/// The browser of an admin goes away the moment a person's password and roles are changed: the
/// rest of the change is made too. The sessions of the person end, and the audit tells it.
#[tokio::test]
async fn a_change_does_not_need_who_asked() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("WEBUI_USERNAME", "admin"), ("WEBUI_PASSWORD", "a-long-password")];
    let (gateway, router, lines, core) = setup(dir.path(), &env).await;
    let login = |user: &str, password: &str| json!({"username": user, "password": password}).to_string();
    let (status, headers, _) = send(
        &router,
        "POST",
        "/api/v1/login",
        &[FETCH],
        &login("admin", "a-long-password"),
        LAN,
    )
    .await;
    assert_eq!(status, 200);
    let admin = session_of(&headers);
    let again = [FETCH, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "a-long-password")];
    let anna = json!({"name": "anna", "password": "her-long-password", "roles": ["operator"]}).to_string();
    assert_eq!(send(&router, "POST", "/api/v1/users", &again, &anna, LAN).await.0, 200);
    let hers = "192.168.1.6";
    let answer = send(
        &router,
        "POST",
        "/api/v1/login",
        &[FETCH],
        &login("anna", "her-long-password"),
        hers,
    )
    .await;
    let session = session_of(&answer.1);
    let token = session.split_once('=').unwrap().1.to_string();
    assert!(gateway.auth.session(Some(&token)).is_some());
    let body = json!({"password": "another-long-password", "roles": ["viewer"]}).to_string();
    let change = send(&router, "PUT", "/api/v1/users/anna", &again, &body, LAN);
    // Looked at each time the request moves, before it goes on: it is dropped with the change
    // made and the rest to do, as when the browser closes the connection.
    let changed = std::future::poll_fn(|_| {
        let done = gateway.auth.users().iter().any(|u| u["roles"] == json!(["viewer"]));
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    });
    tokio::select! {
        biased;
        () = changed => {}
        _ = change => {}
    }
    let told = || {
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("Person \"anna\" changed: roles now viewer, password set; their sessions ended"))
    };
    for _ in 0..500 {
        if told() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(told(), "{:?}", lines.lock().unwrap());
    assert!(gateway.auth.session(Some(&token)).is_none());
    core.stop.cancel();
}

/// Who asked for a password check goes away while it is made: the check holds its turn to its
/// end. Meanwhile another of the same client waits, and so does another client's.
#[tokio::test]
async fn a_password_check_holds_its_turn_to_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, _router, _lines, core) = setup(dir.path(), &[]).await;
    let (began, begun) = tokio::sync::oneshot::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let check = gateway.password_work(LAN, move || {
        began.send(()).unwrap();
        wait.recv().unwrap();
    });
    tokio::select! {
        _ = check => panic!("it waits for go"),
        _ = begun => {}
    }
    let same = gateway.password_work(LAN, || ());
    tokio::pin!(same);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut same).await;
    assert!(early.is_err(), "two checks of the same client at the same time");
    let other = gateway.password_work("192.168.1.6", || ());
    tokio::pin!(other);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut other).await;
    assert!(early.is_err(), "two checks at the same time");
    go.send(()).unwrap();
    assert!(other.await.is_ok());
    assert!(same.await.is_ok());
    assert!(gateway.password_work(LAN, || ()).await.is_ok());
    core.stop.cancel();
}

/// Password checks of one client at the same moment: they go one after the other, a few wait
/// for their turn and no longer than LOGIN_TURN_WAIT, and none begins before a wrong password
/// of the one before it is counted.
#[tokio::test]
async fn password_checks_of_one_client_wait_for_their_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, router, _lines, core) =
        setup(dir.path(), &[("WEBUI_USERNAME", "me"), ("WEBUI_PASSWORD", "a-long-password")]).await;
    // Two people behind the same address log in at the same moment: both are in. So are two
    // programs that send the password with each request.
    let login = json!({"username": "me", "password": "a-long-password"}).to_string();
    let (one, two) = tokio::join!(
        send(&router, "POST", "/api/v1/login", &[FETCH], &login, LAN),
        send(&router, "POST", "/api/v1/login", &[FETCH], &login, LAN),
    );
    assert_eq!((one.0, two.0), (200, 200));
    let basic = format!(
        "Basic {}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "me:a-long-password")
    );
    let basic = [("authorization", basic.as_str())];
    let (one, two) = tokio::join!(
        send(&router, "GET", "/api/v1/status", &basic, "", LAN),
        send(&router, "GET", "/api/v1/status", &basic, "", LAN),
    );
    assert_eq!((one.0, two.0), (200, 200));
    // A request that is two checks, the login and the password again, does not wait for itself.
    let twice = [basic[0], FETCH, (REAUTH_PASSWORD, "a-long-password")];
    let (status, _, body) = send(&router, "POST", "/api/v1/key/reveal", &twice, "{}", LAN).await;
    assert_eq!(status, 200, "{body}");
    // As many as may wait, and one more, while one is under way: the last is refused at once.
    let (_outcome, turn) = gateway.password_work(LAN, || ()).await.unwrap();
    let started = Instant::now();
    let waiting: Vec<_> = (0..LOGIN_MAX_WAITING)
        .map(|_| {
            let gateway = Arc::clone(&gateway);
            tokio::spawn(async move { gateway.password_work(LAN, || ()).await.is_ok() })
        })
        .collect();
    let in_line = async {
        while lock(&gateway.logins.state).lines[LAN].checks <= LOGIN_MAX_WAITING {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let in_line = tokio::time::timeout(LOGIN_TURN_WAIT / 2, in_line).await;
    assert!(in_line.is_ok(), "a check that did not wait for the one under way");
    assert!(gateway.password_work(LAN, || ()).await.is_err(), "one more than may wait");
    assert!(started.elapsed() < LOGIN_TURN_WAIT);
    // Their turn does not come in time: they give up, and leave the line.
    for one in waiting {
        assert!(!one.await.unwrap());
    }
    let waited = started.elapsed();
    assert!(waited >= LOGIN_TURN_WAIT && waited < LOGIN_TURN_WAIT * 5, "{waited:?}");
    assert_eq!(lock(&gateway.logins.state).lines[LAN].checks, 1);
    // The last wrong password before the client is refused: the check that waits is not made.
    for _ in 1..LOGIN_MAX_FAILURES {
        gateway.logins.failed(LAN);
    }
    let made = Arc::new(AtomicBool::new(false));
    let mark = Arc::clone(&made);
    let next = gateway.password_work(LAN, move || mark.store(true, Ordering::Relaxed));
    tokio::pin!(next);
    let early = tokio::time::timeout(Duration::from_millis(100), &mut next).await;
    assert!(early.is_err(), "the turn is held until the outcome is counted");
    gateway.logins.failed(LAN);
    drop(turn);
    assert!(next.await.is_err());
    assert!(!made.load(Ordering::Relaxed), "a password checked past the limit");
    assert!(lock(&gateway.logins.state).lines.is_empty());
    // The same with two logins at the same moment: one try was left, and one was made.
    gateway.logins.succeeded(LAN);
    for _ in 1..LOGIN_MAX_FAILURES {
        gateway.logins.failed(LAN);
    }
    let wrong = json!({"username": "me", "password": "nope"}).to_string();
    let (one, two) = tokio::join!(
        send(&router, "POST", "/api/v1/login", &[FETCH], &wrong, LAN),
        send(&router, "POST", "/api/v1/login", &[FETCH], &wrong, LAN),
    );
    assert_eq!((one.0, two.0), (401, 429));
    core.stop.cancel();
}

/// API tokens: made by an admin with the password again and shown once; a token kept to a
/// plan runs that plan without the page's header, nothing else; it never passes a
/// protected operation; revoked, it no longer logs in.
#[tokio::test]
async fn api_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let (_gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let json_type = ("content-type", "application/json");
    let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
    let (_, headers, _) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
    let admin = session_of(&headers);
    let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
    crate::store::tests::local_storage(&core.parts.store, &dir.path().join("core"), "Here").await;
    let storage = core.parts.store.config().storages[0].id.clone();
    let data = dir.path().join("core/data");
    std::fs::create_dir_all(&data).unwrap();
    let mut plans = Vec::new();
    for name in ["One", "Two"] {
        let plan = json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
        let (status, _, body) = send(
            &app,
            "POST",
            "/api/v1/plans",
            &[FETCH, json_type, ("cookie", admin.as_str())],
            &plan,
            LAN,
        )
        .await;
        assert_eq!(status, 201, "{body}");
        plans.push(
            serde_json::from_str::<Value>(&body).unwrap()["plan"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let wanted = json!({"name": "ci", "roles": ["operator"], "plans": [plans[0]], "days": 30}).to_string();
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tokens",
        &[FETCH, json_type, ("cookie", admin.as_str())],
        &wanted,
        LAN,
    )
    .await;
    assert_eq!((status, body.contains("reauth_required")), (403, true));
    let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &reauth, &wanted, LAN).await;
    assert_eq!(status, 200, "{body}");
    let made: Value = serde_json::from_str(&body).unwrap();
    let bearer = format!("Bearer {}", made["token"].as_str().unwrap());
    let (status, _, body) = send(&app, "GET", "/api/v1/tokens", &[FETCH, ("cookie", admin.as_str())], "", LAN).await;
    assert_eq!(status, 200);
    assert!(!body.contains(made["token"].as_str().unwrap()));
    assert!(body.contains("\"ci\""));

    // The script: no page header, no cookie.
    let token = [("authorization", bearer.as_str())];
    let (status, _, body) = send(&app, "POST", &format!("/api/v1/plans/{}/run", plans[0]), &token, "", LAN).await;
    assert_eq!(status, 202, "{body}");
    let op = serde_json::from_str::<Value>(&body).unwrap()["id"].as_i64().unwrap();
    assert_eq!(
        send(&app, "GET", &format!("/api/v1/operations/{op}"), &token, "", LAN)
            .await
            .0,
        200
    );
    let (status, _, body) = send(&app, "POST", &format!("/api/v1/plans/{}/run", plans[1]), &token, "", LAN).await;
    assert_eq!((status, body.contains("token_out_of_scope")), (403, true));
    assert_eq!(send(&app, "GET", "/api/v1/status", &token, "", LAN).await.0, 403);
    let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &[token[0], json_type], "{}", LAN).await;
    assert_eq!((status, body.contains("reauth_impossible")), (403, true));
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tokens",
        &[token[0], json_type, (REAUTH_PASSWORD, "admin-pass")],
        &wanted,
        LAN,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v1/plans/x/run",
            &[("authorization", "Bearer qrt_nope_nope")],
            "",
            LAN
        )
        .await
        .0,
        401
    );

    let id = made["id"].as_str().unwrap();
    assert_eq!(
        send(&app, "DELETE", &format!("/api/v1/tokens/{id}"), &reauth, "", LAN)
            .await
            .0,
        200
    );
    assert_eq!(
        send(&app, "GET", &format!("/api/v1/operations/{op}"), &token, "", LAN)
            .await
            .0,
        401
    );
    assert_eq!(
        send(&app, "DELETE", &format!("/api/v1/tokens/{id}"), &reauth, "", LAN)
            .await
            .0,
        404
    );

    let lines = lines.lock().unwrap().clone();
    assert!(
        lines.iter().any(|l| l.starts_with(&format!(
            "AUDIT: API token \"ci\" ({id}) made: operator, plans {}, ends in 30 days by \"admin\"",
            plans[0]
        ))),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("AUDIT: API token \"ci\" ({id}) revoked"))),
        "{lines:?}"
    );
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == crate::consts::SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(audit.iter().any(|l| l.contains("/run by \"token:ci\"")), "{audit:?}");
}

/// The state and nonce of a login started at the gateway: from its redirect to the provider.
fn started(headers: &HeaderMap) -> (String, String, String) {
    let location = url::Url::parse(headers[header::LOCATION].to_str().unwrap()).unwrap();
    let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
    let cookie = headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (query["state"].clone(), query["nonce"].clone(), cookie)
}

#[tokio::test]
async fn single_sign_on() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, app, lines, _core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let (issuer, next, _) = crate::oidc::tests::fake_provider(crate::oidc::tests::signer("k1")).await;
    let json_type = ("content-type", "application/json");
    let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
    let (_, headers, _) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
    let admin = session_of(&headers);
    let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
    let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH], "", LAN).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["sso"]["enabled"], false);
    let (status, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
    assert_eq!(
        (status, headers[header::LOCATION].to_str().unwrap()),
        (302, "/login?sso_error=sso_off")
    );

    // Set it up: passwords stay on until someone logs in through the provider.
    let mut settings = serde_json::to_value(crate::oidc::tests::settings(&issuer)).unwrap();
    settings["redirect_url"] = json!(format!("https://nas.local{}", oidc::CALLBACK_PATH));
    settings["local_login"] = json!(false);
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &reauth, &settings.to_string(), LAN).await;
    assert_eq!((status, body.contains("sso_untested")), (409, true));
    settings["local_login"] = json!(true);
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &reauth, &settings.to_string(), LAN).await;
    assert_eq!(status, 200, "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (
            saved["settings"]["client_secret"].clone(),
            saved["settings"]["secret_set"].clone()
        ),
        (Value::Null, json!(true))
    );
    let as_admin = [FETCH, json_type, ("cookie", admin.as_str())];
    let (_, _, body) = send(
        &app,
        "POST",
        "/api/v1/oidc/test",
        &as_admin,
        &json!({"issuer": issuer}).to_string(),
        LAN,
    )
    .await;
    assert!(body.contains(r#""ok":true"#), "{body}");
    let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH], "", LAN).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["sso"]["name"], "Keycloak");

    // A login: to the provider and back, with this browser's state only.
    let (status, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
    assert_eq!(status, 302);
    let (state, nonce, bound) = started(&headers);
    assert!(bound.starts_with("qr_oidc="));
    let back = format!("{}?code=the-code&state={state}", oidc::CALLBACK_PATH);
    let (status, headers, _) = send(&app, "GET", &back, &[], "", LAN).await;
    assert_eq!(
        (status, headers[header::LOCATION].to_str().unwrap()),
        (302, "/login?sso_error=sso_expired")
    );
    let mut claims = json!({"iss": issuer, "aud": "quickrest", "sub": "u-1", "exp": totp::now() + 300, "iat": totp::now(),
        "nonce": nonce, "preferred_username": "anna", "email": "anna@example.com", "email_verified": true, "groups": ["qr-ops"], "auth_time": totp::now()});
    *lock(&next) = claims.clone();
    let (status, headers, body) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(status, 200);
    assert!(body.contains("http-equiv=\"refresh\""));
    let anna = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .find(|c| c.starts_with("qr_session="))
        .unwrap();
    let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (me["kind"].clone(), me["roles"].clone()),
        (json!("sso"), json!(["operator", "restorer"]))
    );
    let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
    assert_eq!(status, 403);
    // The same code again: the state was used.
    let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_expired");

    // Cancelled at the provider, and someone no rule names.
    let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
    let (state, _, bound) = started(&headers);
    let cancelled = format!("{}?error=access_denied&state={state}", oidc::CALLBACK_PATH);
    let (_, headers, _) = send(&app, "GET", &cancelled, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_cancelled");
    let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
    let (state, nonce, bound) = started(&headers);
    claims["nonce"] = json!(nonce);
    claims["groups"] = json!(["guests"]);
    claims["email"] = json!("eve@example.com");
    *lock(&next) = claims.clone();
    let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
    let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_no_role");

    // An admin of the provider: a protected operation needs a sign-in again there.
    let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
    let (state, nonce, bound) = started(&headers);
    claims["nonce"] = json!(nonce);
    claims["groups"] = json!(["qr-admins"]);
    claims["sub"] = json!("u-2");
    *lock(&next) = claims.clone();
    let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
    let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    let boss = session_of(&headers);
    let boss = if boss.starts_with("qr_oidc=") {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
            .find(|c| c.starts_with("qr_session="))
            .unwrap()
    } else {
        boss
    };
    settings["local_login"] = json!(false);
    let as_boss = [FETCH, json_type, ("cookie", boss.as_str()), (REAUTH_SSO, "1")];
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
    assert_eq!((status, body.contains("reauth_sso")), (403, true));
    let again = format!("{}?reauth=1", oidc::START_PATH);
    let (_, headers, _) = send(&app, "GET", &again, &[("cookie", boss.as_str())], "", LAN).await;
    assert!(headers[header::LOCATION].to_str().unwrap().contains("prompt=login"));
    let (state, nonce, bound) = started(&headers);
    // Signed in again as another person: refused.
    claims["nonce"] = json!(nonce);
    claims["sub"] = json!("u-3");
    *lock(&next) = claims.clone();
    let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
    let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(
        headers[header::LOCATION].to_str().unwrap(),
        "/login?sso_error=sso_other_person"
    );
    let (_, headers, _) = send(&app, "GET", &again, &[("cookie", boss.as_str())], "", LAN).await;
    let (state, nonce, bound) = started(&headers);
    claims["nonce"] = json!(nonce);
    claims["sub"] = json!("u-2");
    claims["auth_time"] = json!(totp::now());
    *lock(&next) = claims.clone();
    let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
    let (status, _, body) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
    assert_eq!(status, 200);
    assert!(body.contains("sso-done.js"));
    // The login changed with passwords on, then passwords turned off: this session was opened with
    // the login of before, and nobody came in with this one.
    let mut other = settings.clone();
    other["client_id"] = json!("another");
    other["local_login"] = json!(true);
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &other.to_string(), LAN).await;
    assert_eq!(status, 200, "{body}");
    other["local_login"] = json!(false);
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &other.to_string(), LAN).await;
    assert_eq!((status, body.contains("sso_untested")), (409, true), "{body}");
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
    assert_eq!(status, 200, "{body}");

    // The provider is the only way in now: another one, or its client or secret changed, was seen
    // by nobody to let anyone in, and rules without an admin would leave nobody to change them.
    for (field, value, code) in [
        ("issuer", json!("https://id.example.com"), "sso_untested"),
        ("client_id", json!("another"), "sso_untested"),
        (
            "redirect_url",
            json!("https://other.local/login/oidc/callback"),
            "sso_untested",
        ),
        ("client_secret", json!("another-secret"), "sso_untested"),
        (
            "ca",
            json!(crate::certs::to_pem(&[crate::certs::tests::self_signed("id.local").0])),
            "sso_untested",
        ),
        ("scopes", json!("openid"), "sso_untested"),
        ("groups_claim", json!("teams"), "sso_no_admin"),
        ("rules", json!([{"group": "qr-ops", "roles": ["operator"]}]), "sso_no_admin"),
        ("rules", json!([{"group": "qr-admin", "roles": ["admin"]}]), "sso_no_admin"),
    ] {
        let mut wrong = settings.clone();
        wrong["client_secret"] = Value::Null;
        wrong[field] = value;
        let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &wrong.to_string(), LAN).await;
        assert_eq!((status, body.contains(code)), (409, true), "{field}: {body}");
    }
    settings["name"] = json!("Our people");
    settings["client_secret"] = Value::Null;
    // Settings read before others were saved do not bring back the rules of then.
    settings["rev"] = json!("0011223344556677");
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
    assert_eq!((status, body.contains("changed_elsewhere")), (409, true), "{body}");
    let (_, _, body) = send(&app, "GET", "/api/v1/oidc", &as_boss, "", LAN).await;
    settings["rev"] = serde_json::from_str::<Value>(&body).unwrap()["settings"]["rev"].clone();
    assert!(settings["rev"].is_string());
    let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
    assert_eq!((status, body.contains("Our people")), (200, true), "{body}");

    // Passwords are off: the main account's session ended, and its password no longer logs in.
    assert!(!gateway.local_login());
    let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &as_admin, "", LAN).await;
    assert_eq!(status, 401);
    let (status, _, body) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
    assert_eq!((status, body.contains("local_login_off")), (403, true));
    // A wrong one gets the same answer: nothing tells a guess from the password.
    let wrong = json!({"username": "admin", "password": "not-the-password"}).to_string();
    let (status, _, body) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &wrong, LAN).await;
    assert_eq!((status, body.contains("local_login_off")), (403, true));
    let (status, _, _) = send(
        &app,
        "GET",
        "/api/v1/status",
        &[("authorization", "Basic YWRtaW46YWRtaW4tcGFzcw==")],
        "",
        LAN,
    )
    .await;
    assert_eq!(status, 401);

    // Off again: the provider's sessions end.
    let (status, _, _) = send(&app, "DELETE", "/api/v1/oidc", &as_boss, "", LAN).await;
    assert_eq!(status, 200);
    assert!(gateway.local_login());
    let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &[FETCH, ("cookie", boss.as_str())], "", LAN).await;
    assert_eq!(status, 401);
    let log = lines.lock().unwrap().join("\n");
    for line in [
        "AUDIT: Login (single sign-on, operator, restorer) by \"sso:anna\"",
        "AUDIT: Signed in again at the provider by \"sso:anna\"",
        "Single sign-on refused: \"anna\" has no role",
        "AUDIT: Single sign-on set:",
        "AUDIT: Single sign-on removed",
        "signed in again as \"sso:anna\", another person",
    ] {
        assert!(log.contains(line), "{line} not in {log}");
    }
}

/// Who can approve is who can log in: with the provider alone, nobody with a password;
/// of the provider's people, one for a rule of a person, two for a rule of a group.
/// A download at once that breaks off halfway is never taken for whole. In HTTP/1.0, which nginx speaks up to
/// 1.29.6 unless it is told otherwise, only the size tells it; with none it is left without an end, which its proxy
/// takes for what it is.
#[tokio::test]
async fn a_download_cut_off_never_looks_whole() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let (_gateway, router, _lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let state = dir.path().join("core");
    let disk = crate::store::tests::local_storage(&core.parts.store, &state, "disk").await;
    let (data, whole) = (state.join("data"), vec![7u8; 3 << 20]);
    std::fs::write(data.join("film"), &whole).unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (_, _, body) = call(&core.socket, "POST", "/api/v1/plans", &[], &document).await;
    let plan = serde_json::from_slice::<Value>(&body).unwrap()["plan"]["id"].clone();
    let id = plan.as_str().unwrap();
    let idle = async || {
        while core.parts.engine.active_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    idle().await;
    call(&core.socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    idle().await;

    let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
    let (status, headers, _) = send(&router, "POST", "/api/v1/login", &[FETCH], &login, LAN).await;
    assert_eq!(status, 200);
    let session = session_of(&headers);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (admit, stop): (Admit, _) = (Arc::new(|_| Admission::Client), tokio_util::sync::CancellationToken::new());
    tokio::spawn(tls::serve(listener, None, admit, router, stop.clone()));
    // What comes of it in so many seconds: the head, what follows, and whether it came to an end.
    let take = async |version: &str, size: &str, seconds: u64| {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let path = format!(
            "/api/v1/repos/{id}/download?snapshot=latest&path={}/film{size}",
            data.display()
        );
        let request =
            format!("GET {path} HTTP/{version}\r\nhost: nas.local\r\ncookie: {session}\r\nconnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut got = Vec::new();
        let ended = tokio::time::timeout(Duration::from_secs(seconds), stream.read_to_end(&mut got)).await;
        let head = got.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
        let rest = got.split_off(head);
        (String::from_utf8(got).unwrap().to_lowercase(), rest, ended.is_ok())
    };
    let size = format!("&size={}", whole.len());
    let told = format!("content-length: {}\r\n", whole.len());
    for size in ["", &size] {
        let (head, got, ended) = take("1.0", size, 10).await;
        assert!(ended && got == whole, "{size}: {} bytes", got.len());
        assert_eq!(head.contains(&told), !size.is_empty(), "{head}");
    }
    let (_, got, _) = take("1.1", "", 10).await;
    assert!(got.ends_with(b"0\r\n\r\n") && got.len() > whole.len());

    std::fs::write(state.join("dump-breaks"), "").unwrap();
    let (head, got, _) = take("1.0", &size, 10).await;
    assert!(head.contains(&told) && got.len() < whole.len(), "{} bytes", got.len());
    let (head, got, ended) = take("1.0", "", 1).await;
    assert!(
        !ended && !head.contains("content-length") && got.len() < whole.len(),
        "{head}"
    );
    // Not for ever: it holds a place.
    assert!(take("1.0", "", 10).await.2);
    let (_, got, ended) = take("1.1", "", 1).await;
    assert!(ended && !got.ends_with(b"0\r\n\r\n") && got.len() < whole.len());
    stop.cancel();
}

#[tokio::test]
async fn admins_are_those_who_can_log_in() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, _app, _lines, _core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let sso = |local: bool, rules: Value| -> oidc::Settings {
        serde_json::from_value(json!({
            "name": "IdP", "issuer": "https://idp.test", "client_id": "quickrest",
            "redirect_url": "https://quickrest.test/api/v1/oidc/callback", "scopes": "openid",
            "username_claim": "preferred_username", "groups_claim": "groups",
            "rules": rules, "local_login": local,
        }))
        .unwrap()
    };
    let group = json!([{"group": "backup-admins", "roles": ["admin"]}]);
    let person = json!([{"user": "anna", "roles": ["admin"]}, {"group": "staff", "roles": ["viewer"]}]);
    let people = json!([{"user": "anna", "roles": ["admin"]}, {"email": "bo@idp.test", "roles": ["admin"]}]);
    // Passwords log in: the main account, and the provider's.
    assert_eq!(admins(&gateway, None, None), 1);
    assert_eq!(admins(&gateway, None, Some(&sso(true, person.clone()))), 2);
    assert_eq!(admins(&gateway, None, Some(&sso(true, group.clone()))), 3);
    // The provider alone: the main account cannot come in, so it cannot approve.
    assert_eq!(admins(&gateway, None, Some(&sso(false, person))), 1);
    assert_eq!(admins(&gateway, None, Some(&sso(false, people))), 2);
    assert_eq!(admins(&gateway, None, Some(&sso(false, group))), 2);
    assert_eq!(admins(&gateway, None, Some(&sso(false, json!([])))), 0);
    assert_eq!(admins_now(&gateway), 1);
}

#[tokio::test]
async fn four_eyes() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let json_type = ("content-type", "application/json");
    let login = |user: &str, pass: &str| json!({"username": user, "password": pass}).to_string();
    let (_, headers, _) = send(
        &app,
        "POST",
        "/api/v1/login",
        &[FETCH, json_type],
        &login("admin", "admin-pass"),
        LAN,
    )
    .await;
    let admin = session_of(&headers);
    let as_admin = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
    let on = json!({"enabled": true}).to_string();
    let off = json!({"enabled": false}).to_string();

    // One admin cannot turn it on: nobody could approve.
    let (status, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &on, LAN).await;
    assert_eq!((status, body.contains("four_eyes_one_admin")), (409, true));
    let anna = json!({"name": "anna", "password": "anna-pass", "roles": ["admin"]}).to_string();
    assert_eq!(send(&app, "POST", "/api/v1/users", &as_admin, &anna, LAN).await.0, 200);
    let (status, _, _) = send(
        &app,
        "PUT",
        "/api/v1/approvals/settings",
        &[FETCH, json_type, ("cookie", admin.as_str())],
        &on,
        LAN,
    )
    .await;
    assert_eq!(status, 403, "with the password again");
    assert_eq!(
        send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &on, LAN).await.0,
        200
    );
    let (_, headers, _) = send(
        &app,
        "POST",
        "/api/v1/login",
        &[FETCH, json_type],
        &login("anna", "anna-pass"),
        LAN,
    )
    .await;
    let anna = session_of(&headers);
    let as_anna = [FETCH, json_type, ("cookie", anna.as_str()), (REAUTH_PASSWORD, "anna-pass")];
    let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (me["four_eyes"].clone(), me["approvals_waiting"].clone()),
        (json!(true), json!(0))
    );

    // A token waits for anna's approval; the same request again is the same request.
    let token = json!({"name": "ci", "roles": ["operator"], "days": 30}).to_string();
    let asked = [
        FETCH,
        json_type,
        ("cookie", admin.as_str()),
        (REAUTH_PASSWORD, "admin-pass"),
        (APPROVAL_REASON, "the%20nightly%20job"),
    ];
    let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &asked, &token, LAN).await;
    assert_eq!((status, body.contains("approval_pending")), (403, true), "{body}");
    let first: Value = serde_json::from_str(&body).unwrap();
    let id = first["approval"]["id"].as_str().unwrap().to_string();
    assert_eq!(first["approval"]["reason"], "the nightly job");
    let (_, _, body) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"], id.as_str());
    let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["approvals_waiting"], 1);
    let (_, _, body) = send(&app, "GET", "/api/v1/approvals", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
    let listed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (listed["approvals"][0]["mine"].clone(), listed["admins"].clone()),
        (json!(false), json!(2))
    );
    let approve = format!("/api/v1/approvals/{id}/approve");
    let (status, _, body) = send(&app, "POST", &approve, &as_admin, "", LAN).await;
    assert_eq!((status, body.contains("approval_own")), (409, true));
    let (status, _, _) = send(
        &app,
        "POST",
        &approve,
        &[FETCH, json_type, ("cookie", anna.as_str())],
        "",
        LAN,
    )
    .await;
    assert_eq!(status, 403, "approving needs the approver's password");
    let (status, _, body) = send(&app, "POST", &approve, &as_anna, r#"{"note": "fine"}"#, LAN).await;
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
    assert_eq!(status, 403, "an approval is used once");

    // Through the core: the approver is in the core's audit line.
    let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &as_admin, "{}", LAN).await;
    assert_eq!(status, 403);
    let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
            .await
            .0,
        200
    );
    let (status, _, _) = send(&app, "POST", "/api/v1/key/reveal", &as_admin, "{}", LAN).await;
    assert_ne!(status, 403);
    for path in [APPROVAL_NOTICE_PATH, "/api/v1/approvals/notice/x"] {
        let (status, _, _) = send(&app, "POST", path, &as_admin, "{}", LAN).await;
        assert!(
            matches!(status, 404 | 405),
            "the core's notice is the gateway's alone: {path} {status}"
        );
    }

    // Denied, withdrawn; the last other admin cannot be removed.
    let (_, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/approvals/{id}/deny"),
        &[FETCH, ("cookie", anna.as_str())],
        r#"{"note": "no"}"#,
        LAN,
    )
    .await;
    assert_eq!((status, body.contains("denied")), (200, true));
    let (_, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(id, "", "denied is not approved: asked again");
    assert_eq!(
        send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
            .await
            .0,
        200
    );
    let (status, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
    assert_eq!((status, body.contains("four_eyes_last_admin")), (409, true));
    let (_, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/approvals/{id}/deny"),
        &[FETCH, ("cookie", admin.as_str())],
        "",
        LAN,
    )
    .await;
    assert_eq!((status, body.contains("cancelled")), (200, true));

    // Off, with anna's approval.
    let (_, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
            .await
            .0,
        200
    );
    assert_eq!(
        send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await.0,
        200
    );
    assert!(!gateway.approvals.enabled());

    let log = lines.lock().unwrap().join("\n");
    for line in [
        "AUDIT: Four-eyes approval turned on by \"admin\"",
        "asked: POST /api/v1/tokens by \"admin\"",
        "approved: POST /api/v1/tokens, asked by \"admin\" by \"anna\"",
        "used: POST /api/v1/tokens, approved by \"anna\" by \"admin\"",
        "denied: DELETE /api/v1/users/anna, asked by \"admin\" by \"anna\"",
        "withdrawn: PUT /api/v1/approvals/settings",
        "AUDIT: Four-eyes approval turned off by \"admin\"",
    ] {
        assert!(log.contains(line), "{line} not in {log}");
    }
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == crate::consts::SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(
        audit
            .iter()
            .any(|l| l.contains("POST /api/v1/key/reveal by \"admin\", approved by \"anna\"")),
        "{audit:?}"
    );
}

/// A request on the command line's socket from a user of this machine: its status and its JSON.
async fn command(
    router: &Router,
    uid: Option<u32>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let mut request = axum::http::Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::from(body.to_string())).unwrap();
    if let Some(uid) = uid {
        let peer = axum::extract::ConnectInfo(crate::api::Peer(Some(uid)));
        request.extensions_mut().insert(peer);
    }
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// On the command line's socket a request does what the person whose password it brings may do, and
/// no more: the roles, the second factor, the limits and the four eyes are those of the page.
#[tokio::test]
async fn the_command_line_is_a_person() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, page, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let app = terminal_router(&gateway, vec![0]);
    let root = Some(0);
    let admin = [(PERSON, "admin"), (REAUTH_PASSWORD, "admin-pass")];
    let copy = "/api/v1/state/copies/state-20261211T001500Z";

    // Root alone connects, and without a password only looks at who there is.
    for stranger in [None, Some(1000)] {
        assert_eq!(command(&app, stranger, "GET", "/api/v1/users", &admin, "").await.0, 403);
    }
    let (status, people) = command(&app, root, "GET", "/api/v1/users", &[], "").await;
    assert_eq!((status, &people["owner"]["name"]), (200, &json!("admin")));
    assert_eq!(command(&app, root, "GET", "/api/v1/tokens", &[], "").await.0, 200);
    for (method, path) in [
        ("POST", "/api/v1/users"),
        ("DELETE", "/api/v1/users/anna"),
        ("POST", "/api/v1/tokens"),
        ("DELETE", copy),
        ("GET", "/api/v1/config"),
        ("POST", "/api/v1/key/reveal"),
    ] {
        // Whatever the request says of itself.
        let said = [
            (HEADER_REAUTH, "1"),
            (HEADER_ROLES, "admin"),
            (HEADER_USER, "admin"),
            (REAUTH_PASSWORD, "admin-pass"),
        ];
        let (status, refused) = command(&app, root, method, path, &said, "{}").await;
        assert_eq!(
            (status, &refused["error"]),
            (403, &json!("reauth_required")),
            "{method} {path}"
        );
    }

    // With a person: a protected operation gets to the core, which has no such copy.
    let (status, answer) = command(&app, root, "DELETE", copy, &admin, "").await;
    assert_eq!((status, &answer["error"]), (404, &json!("copy_unknown")));
    let olga = json!({"name": "olga", "password": "olga-pass", "roles": ["operator"]}).to_string();
    assert_eq!(command(&app, root, "POST", "/api/v1/users", &admin, &olga).await.0, 200);
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.ends_with("Person \"olga\" added (operator) by \"admin\" from \"the command line\""))
    );
    // Not an admin: neither here nor in the core.
    let as_olga = [(PERSON, "olga"), (REAUTH_PASSWORD, "olga-pass")];
    for path in ["/api/v1/tokens", "/api/v1/key/reveal"] {
        let (status, refused) = command(&app, root, "POST", path, &as_olga, "{}").await;
        assert_eq!((status, &refused["error"]), (403, &json!("role_forbidden")), "{path}");
    }

    // The second factor: asked, right once, and not a second time.
    let secret = gateway.auth.begin_totp("olga").unwrap();
    let step = totp::now() / totp::STEP;
    let code = |at: i64| totp::code_at(&secret, at).unwrap();
    gateway.auth.confirm_totp("olga", "olga-pass", &code(step)).unwrap();
    let (status, refused) = command(&app, root, "GET", "/api/v1/status", &as_olga, "").await;
    assert_eq!((status, &refused["error"]), (401, &json!("code_required")));
    let next = code(step + 1);
    let with_code = [as_olga[0], as_olga[1], (REAUTH_CODE, next.as_str())];
    assert_eq!(command(&app, root, "GET", "/api/v1/status", &with_code, "").await.0, 200);
    let (status, refused) = command(&app, root, "GET", "/api/v1/status", &with_code, "").await;
    assert_eq!((status, &refused["error"]), (401, &json!("wrong_code")));

    // Four eyes: it waits for another admin, who approves from here too, but not who asked.
    let anna = json!({"name": "anna", "password": "anna-pass", "roles": ["admin"]}).to_string();
    assert_eq!(command(&app, root, "POST", "/api/v1/users", &admin, &anna).await.0, 200);
    gateway.approvals.set_enabled(true).unwrap();
    let (status, waits) = command(&app, root, "DELETE", copy, &admin, "").await;
    assert_eq!((status, &waits["error"]), (403, &json!("approval_pending")));
    let approve = format!("/api/v1/approvals/{}/approve", waits["approval"]["id"].as_str().unwrap());
    assert_eq!(
        command(&app, root, "POST", &approve, &admin, "").await.1["error"],
        "approval_own"
    );
    let as_anna = [(PERSON, "anna"), (REAUTH_PASSWORD, "anna-pass")];
    assert_eq!(command(&app, root, "POST", &approve, &as_anna, "").await.0, 200);
    assert_eq!(command(&app, root, "DELETE", copy, &admin, "").await.0, 404);

    // Wrong passwords are counted, for the command line alone: the page still lets its people in.
    for _ in 0..LOGIN_MAX_FAILURES {
        gateway.logins.failed("the command line");
    }
    let (status, refused) = command(&app, root, "DELETE", copy, &admin, "").await;
    assert_eq!((status, &refused["error"]), (429, &json!("too_many_attempts")));
    let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
    assert_eq!(send(&page, "POST", "/api/v1/login", &[FETCH], &login, LAN).await.0, 200);
    drop(core);
}

/// An install that has no account yet lets root bring a configuration back, after its machine was lost: there
/// is no password to ask for. Root alone, that alone, and only until there is an account.
#[tokio::test]
async fn a_new_install_is_brought_back_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, page, lines, core) = setup(dir.path(), &[]).await;
    let app = terminal_router(&gateway, vec![0]);
    // Larger than any other request: it is a whole kit.
    let kit = json!({"kit": {"format": "x".repeat(2 * CLIENT_MAX_SIZE)}}).to_string();
    let ask = async |uid: u32, method: &str, path: &str| {
        let (status, told) = command(&app, Some(uid), method, path, &[], &kit).await;
        (status, told["error"].as_str().unwrap_or_default().to_string())
    };
    let answer = |status: u16, code: &str| (status, code.to_string());
    // It gets to the core, which reads it: by root, in its log.
    assert_eq!(ask(0, "POST", RECOVERY_PATH).await, answer(400, "kit_invalid"));
    let audit = core.parts.logs.since(0).into_iter().map(|line| line.text).collect::<Vec<_>>();
    let by = format!("POST {RECOVERY_PATH} by \"root\" from \"the command line\"");
    assert!(audit.iter().any(|line| line.contains(&by)), "{audit:?}");
    assert_eq!(ask(1000, "POST", RECOVERY_PATH).await, answer(403, "forbidden"));
    for (method, path) in [
        ("PUT", RECOVERY_PATH),
        ("POST", "/api/v1/recovery-kit"),
        ("POST", "/api/v1/state/import"),
        ("POST", "/api/v1/key/reveal"),
    ] {
        assert_eq!(ask(0, method, path).await, answer(403, "reauth_required"), "{method} {path}");
    }
    // Not from the network, where the first setup is all there is.
    let (status, _, refused) = send(&page, "POST", RECOVERY_PATH, &[FETCH], "{}", LAN).await;
    assert_eq!(status, 401, "{refused:?}");
    // Where another admin approves what is protected, there has to be one first.
    gateway.approvals.set_enabled(true).unwrap();
    assert_eq!(ask(0, "POST", RECOVERY_PATH).await, answer(409, "setup_required"));
    gateway.approvals.set_enabled(false).unwrap();
    gateway.auth.set_credentials("boss", "the password", "").unwrap();
    assert_eq!(ask(0, "POST", RECOVERY_PATH).await, answer(403, "reauth_required"));
    let boss = [(PERSON, "boss"), (REAUTH_PASSWORD, "the password")];
    let (status, told) = command(&app, Some(0), "POST", RECOVERY_PATH, &boss, &kit).await;
    assert_eq!((status, &told["error"]), (400, &json!("kit_invalid")));
    assert!(lines.lock().unwrap().iter().all(|line| !line.contains("xxx")));
}

/// Root lets the main account back in: another password, or no second factor. Its sessions end and
/// the wrong passwords are forgotten; and only on the command line's socket.
#[tokio::test]
async fn the_main_account_comes_back_in() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, page, lines, _core) = setup(dir.path(), &[]).await;
    let app = terminal_router(&gateway, vec![0]);
    let recover = async |body: Value| {
        command(
            &app,
            Some(0),
            "POST",
            RECOVER_PATH,
            &[(HEADER_USER, "root (sudo, anna)")],
            &body.to_string(),
        )
        .await
    };
    let (status, refused) = recover(json!({"password": "a new password"})).await;
    assert_eq!((status, &refused["error"]), (409, &json!("setup_required")));

    gateway.auth.set_credentials("boss", "the old password", "").unwrap();
    let session = gateway
        .auth
        .new_session(gateway.auth.identity("boss").unwrap(), SESSION_LIFETIME);
    let cookie = format!("{SESSION_COOKIE}={session}");
    // Not from the network, whoever asks.
    let body = json!({"password": "a new password"}).to_string();
    let (status, ..) = send(&page, "POST", RECOVER_PATH, &[FETCH, ("cookie", &cookie)], &body, LAN).await;
    assert_eq!(status, 404);
    assert_eq!(command(&app, Some(1000), "POST", RECOVER_PATH, &[], &body).await.0, 403);
    assert!(gateway.auth.check("boss", "the old password") && gateway.auth.session_valid(Some(&session)));

    let secret = gateway.auth.begin_totp("boss").unwrap();
    let code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
    gateway.auth.confirm_totp("boss", "the old password", &code).unwrap();
    for _ in 0..LOGIN_MAX_FAILURES {
        gateway.logins.failed(LAN);
    }
    assert!(gateway.logins.blocked(LAN));
    let (status, refused) = recover(json!({"password": "short"})).await;
    assert_eq!((status, &refused["error"]), (400, &json!("password_too_short")));
    let (status, done) = recover(json!({"password": "a new password"})).await;
    assert_eq!(
        (status, done),
        (
            200,
            json!({"username": "boss", "second_factor": true, "removed": false, "local_login": true})
        )
    );
    assert!(gateway.auth.check("boss", "a new password") && !gateway.auth.check("boss", "the old password"));
    assert!(!gateway.auth.session_valid(Some(&session)) && !gateway.logins.blocked(LAN));
    // It is kept: a gateway that starts again has it.
    let again = AuthStore::new(&dir.path().join("web"), &Env::new());
    assert!(again.check("boss", "a new password") && again.totp_enabled("boss"));

    for removed in [true, false] {
        let (status, done) = recover(json!({"second_factor": true})).await;
        assert_eq!(
            (status, done),
            (
                200,
                json!({"username": "boss", "second_factor": false, "removed": removed, "local_login": true})
            )
        );
    }
    let told: Vec<String> = lines
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("main account"))
        .cloned()
        .collect();
    assert_eq!(
        told,
        [
            "AUDIT: New password of the main account set (\"boss\"); its sessions ended by \"root (sudo, anna)\" from \"the command line\"",
            "AUDIT: Second factor of the main account removed (\"boss\"); its sessions ended by \"root (sudo, anna)\" from \"the command line\"",
        ]
        .map(|line| line.replace("AUDIT: ", AUDIT_PREFIX))
    );

    // One set in the environment is changed there.
    let dir = tempfile::tempdir().unwrap();
    let (gateway, ..) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
    let app = terminal_router(&gateway, vec![0]);
    let (status, refused) = command(&app, Some(0), "POST", RECOVER_PATH, &[], &body).await;
    assert_eq!((status, &refused["error"]), (400, &json!("auth_from_env")));
}
