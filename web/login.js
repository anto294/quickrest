"use strict";

// The login page; while no credentials exist, it is the first setup instead:
// the code written in the log of the container, then a username and a password.
// With single sign-on, a button to the provider; without passwords, only that button.
// Once in, the page goes on to the page asked for before the login.

// ---------------------------
//   Page asked for
// ---------------------------

// A page of this site, as the fragment of its address (#/plans/abcd1234): nothing else is
// followed after the login, so the login never leads to another address (app.js, the same).
const ASKED_PAGE = /^#\/[A-Za-z0-9_\-/]{0,200}$/;

// Where the page asked for is kept while the provider's login goes through other addresses.
const AFTER_LOGIN_KEY = "after-login";

// The page asked for before the login: the fragment the server's redirect kept; "" if none.
function askedPage() {
  return ASKED_PAGE.test(location.hash) ? location.hash : "";
}

// ---------------------------
//   Login
// ---------------------------

// Say an error; where more is known of it than its words, its code after them, and under them what to do. "" says nothing.
function showError(name, params = {}) {
  const why = name ? I18N.strings[`explain.${name}`] || "" : "";
  const words = name ? t(`error.${name}`, params) : "";
  document.getElementById("login-error").textContent = why ? withCode(words, name) : words;
  document.getElementById("login-why").textContent = why;
}

// Whether credentials exist, and the ways to log in; {} when the server does not say.
async function authStatus() {
  try {
    const response = await fetch("/api/v1/auth", { headers: { "X-Requested-With": "fetch" } });
    return await response.json();
  } catch {
    return {};
  }
}

// The button to the provider, and the password form only when passwords log in.
function showSso(status) {
  if (!status.sso?.enabled) return;
  const link = document.getElementById("sso-link");
  link.textContent = t("login.sso_with", { name: status.sso.name || t("login.sso") });
  // The provider sends back to the dashboard: the page asked for waits in this tab.
  link.addEventListener("click", () => {
    try {
      sessionStorage.setItem(AFTER_LOGIN_KEY, askedPage());
    } catch {
      // Nothing to keep it in: the dashboard opens.
    }
  });
  document.getElementById("sso").hidden = false;
  if (status.local_login === false) {
    for (const id of ["username-field", "password-field", "login-button", "sso-or"]) {
      document.getElementById(id).hidden = true;
    }
    link.classList.remove("secondary");
    link.focus();
  }
}

// The provider's login failed: the server sends the page back with ?sso_error=<code>. Where only
// the provider logs in, the password is not told as another way.
function showSsoError(status) {
  const code = new URLSearchParams(location.search).get("sso_error");
  const alone = code === "sso_unavailable" && status.local_login === false;
  if (code && /^[a-z_]{1,40}$/.test(code)) showError(alone ? "sso_unavailable_only" : code);
}

// The first setup instead of the login: the code of the log, and the password twice.
function showSetup(form) {
  document.getElementById("setup-intro").hidden = false;
  document.getElementById("setup-code-field").hidden = false;
  document.getElementById("setup-confirm-field").hidden = false;
  form.code.required = true;
  form.confirm.required = true;
  form.password.autocomplete = "new-password";
  form.username.value = "admin";
  const button = document.getElementById("login-button");
  button.dataset.i18n = "setup.create";
  button.textContent = t("setup.create");
  form.code.focus();
}

// The password was right and the second factor is on: hide username and password (kept
// in the form for the next try) and ask for the one-time code.
function askCode(form) {
  document.getElementById("username-field").hidden = true;
  document.getElementById("password-field").hidden = true;
  document.getElementById("code-field").hidden = false;
  document.getElementById("code-swap").hidden = false;
  form.otp.required = true;
  form.otp.focus();
}

// The button under the code: a phone shows only digits for a one-time code, and a recovery
// code has letters, so it turns the field to one for that, and back.
function swapCode(form) {
  const letters = form.otp.inputMode === "numeric";
  form.otp.inputMode = letters ? "text" : "numeric";
  form.otp.autocomplete = letters ? "off" : "one-time-code";
  form.otp.value = "";
  const words = [["#code-field > span", letters ? "security.recovery_code" : "security.code"], ["#code-field > small", letters ? "login.recovery_help" : "login.code_help"], ["#code-swap", letters ? "action.use_app_code" : "action.use_recovery_code"]];
  for (const [node, key] of words) document.querySelector(node).textContent = t(key);
  form.otp.focus();
}

// Over plain HTTP the password and the session cookie cross the network in clear text.
// The link to HTTPS is built from the browser's own address, never from a header.
function warnPlainHttp() {
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
  if (location.protocol !== "http:" || loopback) return;
  const link = document.getElementById("plain-http-link");
  link.href = `https://${location.host}${location.pathname}${location.search}${askedPage()}`;
  document.getElementById("plain-http").hidden = false;
}

// What this install asks for, its texts and fields put in the form: whether it is the first
// setup, and whether a password logs in.
async function prepare(form) {
  await loadI18n();
  warnPlainHttp();
  const status = await authStatus();
  const setup = status.enabled === false;
  if (setup) showSetup(form);
  else showSso(status);
  showSsoError(status);
  return { setup, password: status.local_login !== false };
}

document.addEventListener("DOMContentLoaded", () => {
  const form = document.getElementById("login");
  // Here and not with autofocus: WebKit puts that into effect a moment after the page is ready,
  // and takes the cursor from the field it is in by then.
  form.username.focus();
  document.getElementById("code-swap").addEventListener("click", () => swapCode(form));
  let known = false;
  const prepared = prepare(form).then((asked) => {
    known = true;
    return asked;
  });
  // Listened to before anything is waited for: a form that nobody listens to is sent by the
  // browser itself, with the password in the page's address.
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    showError("");
    const button = document.getElementById("login-button");
    button.disabled = true;
    try {
      const early = !known;
      const { setup, password } = await prepared;
      // Sent before the page knew what to ask for, and it asks for something else.
      if (early && (setup || !password)) return;
      if (setup && form.password.value !== form.confirm.value) {
        showError("password_mismatch");
        return;
      }
      const body = setup
        ? { code: form.code.value, username: form.username.value, password: form.password.value }
        : { username: form.username.value, password: form.password.value, code: form.otp.value };
      const response = await fetch(setup ? "/api/v1/setup" : "/api/v1/login", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Requested-With": "fetch" },
        body: JSON.stringify(body),
      });
      if (response.ok) {
        location.href = `/${askedPage()}`;
        return;
      }
      const data = await response.json().catch(() => ({}));
      if (data.error === "code_required") {
        askCode(form);
        return;
      }
      showError(data.error || "unknown", data.params || {});
    } catch {
      showError("network");
    } finally {
      button.disabled = false;
    }
  });
});
