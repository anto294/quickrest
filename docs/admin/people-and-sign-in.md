# People, sign-in and API tokens

Who can log in, with which roles, and how: passwords with a second factor, your company's or
homelab's single sign-on provider, and API tokens for scripts.

## Roles

A person or a token has one or more roles. Everyone sees what a viewer sees; the others add
to it. The core checks the roles of every request; hiding buttons in the page is only a
convenience.

| May | Viewer | Operator | Restorer | Admin |
|---|:-:|:-:|:-:|:-:|
| See plans, storages, operations, the dashboard, the report, logs, `/metrics` | ✓ | ✓ | ✓ | ✓ |
| Run backups, retention, checks, prunes, restore tests, size, unlock | | ✓ | | ✓ |
| Test a storage or a repository, cancel an operation | | ✓ | | ✓ |
| Cancel a restore that they asked for | | ✓ | ✓ | ✓ |
| Pin a snapshot, keep snapshots waiting to be deleted | | ✓ | | ✓ |
| Browse the files of snapshots, find, compare, download | | | ✓ | ✓ |
| Restore into a new folder in `RESTORE_ROOTS` | | | ✓ | ✓ |
| Restore over existing files in `RESTORE_INPLACE_ROOTS` (password again; a second admin with four eyes on) | | | ✓ | ✓ |
| Create, change, delete plans and storages; settings | | | | ✓ |
| Dry run, browse the machine's folders, the restic console | | | | ✓ |
| Delete snapshots, unpin, maintenance of append-only storages | | | | ✓ |
| Keys, the recovery kit, QuickRest's state (copies, export, import) | | | | ✓ |
| People, tokens, single sign-on, four eyes, updates | | | | ✓ |

A route that the core does not list is for admins only, so anything new is closed until
someone places it. Typical sets: **operator + restorer** for a help desk, **viewer** for a
manager or a dashboard.

## The main account

The first account, made at the setup (or set by `WEBUI_USERNAME` and `WEBUI_PASSWORD`). It is
always an admin and cannot be removed. With the environment variables set, its credentials
cannot be changed from the page.

## People

**Settings → People** (admins). Each person has a name, a password and roles, and can turn on
a second factor of their own.

- **Add a person**: a name (letters, digits, dots, dashes, underscores and `@`, up to 64), a
  first password (8 to 256 characters; give it to them, they change it in My account), roles.
- **Change**: their roles, a new password (for someone who forgot theirs), or **Remove the
  second factor** (for someone who lost their phone and their recovery codes).
- **Remove**: they can no longer log in.

Adding, changing or removing a person asks for your password again, ends that person's open
sessions, and is audited. The list shows each person's kind of login, their last request, and
who is signed in now.

## Your account

**Settings → My account**: change your username (main account) or password, and your second
factor. To change the username alone, leave the new password empty: the current one stays.

### Second factor (TOTP)

1. **Turn on**, then scan the QR code with an authenticator app (any TOTP app), or type the
   secret shown under it in the app.
2. Type a code it shows, **Confirm and turn on**.
3. Keep the **recovery codes**: each replaces a one-time code once. They are shown only now:
   **Download** them as a text file or **Print** them, and keep them apart from the password.

At the login, and wherever QuickRest asks for a code, **Use a recovery code** under the field
takes one of those instead: on a phone the field then opens the keyboard with letters.

Turning it off needs your password and a code (or a recovery code).

Wrong codes are counted for the account: after 5, its six-digit codes are refused for 15
minutes, then twice as long each time up to a day (a recovery code is still accepted, so the
owner is not locked out). The audit log says so.

## Sessions and login limits

- A login gives a session cookie (HttpOnly, SameSite=Strict). A session ends after **12 hours
  without a request**, **7 days** after the login (12 hours for single sign-on), at once when
  an admin changes the person's roles or password or removes them, and at every restart of
  QuickRest (sessions live in memory).
- Wrong passwords are slowed down per address: 10 within 15 minutes refuse that address for a
  while. Behind a reverse proxy, set `WEBUI_TRUSTED_PROXIES`, or every person counts as the
  proxy's one address (see [Network and HTTPS](network-and-https.md#behind-a-reverse-proxy)).
- **Protected operations** (keys, the recovery kit, people, tokens, deleting snapshots, the
  console's writes, a retention that keeps less, updates…) ask for the password again, and the
  one-time code when the second factor is on. With [four eyes](safeguards.md#four-eyes-approval)
  on, they also wait for another admin.

## Single sign-on (OpenID Connect)

People log in with the account of your provider (Keycloak, Authentik, Authelia, Entra ID,
Okta, Google…). Their groups there give their roles here; **someone no rule names is refused**,
so a provider shared with other applications lets nobody in by default.

### At the provider

Make a client for QuickRest:

- OpenID Connect, **authorization code** flow, **confidential** (with a secret; a public client
  with PKCE alone works too);
- **redirect URL**: the address people open plus `/login/oidc/callback`, for example
  `https://backup.example.com/login/oidc/callback` (the page shows it). Behind a reverse proxy,
  use the address people open;
- a claim with the person's **groups** in the ID token or the userinfo answer (Keycloak: a
  "Group Membership" mapper with the claim name `groups`; some providers need the `groups`
  scope).

### In QuickRest

**Settings → Sign-in and tokens → Set up single sign-on**:

| Field | Example | Notes |
|---|---|---|
| Issuer | `https://sso.example.com/realms/home` | exactly as the provider writes it in its tokens; https (http only for a provider on this machine) |
| Client ID, Client secret | | the secret is kept by the gateway only, never shown again |
| Name on the login page | `Keycloak` | the button says "Sign in with Keycloak" |
| Who gets which roles | group `admins` → admin | see below |
| Scopes | `openid profile email` | `openid` is needed |
| Username claim | `preferred_username` | then the email, then the subject |
| Groups claim | `groups` | from the ID token, else from userinfo |
| Certificate of the provider | | PEM, only for a provider whose certificate is from your own CA |

**Test** asks the provider for its discovery document and checks its issuer.

### Rules

A rule names a **group** (the groups claim), a **username** (or the subject, the ID the
provider never gives to someone else), or an **email** (counted only when the provider says it
checked it, `email_verified`), and gives roles. A person gets the roles of every rule that
names them.

In the environment, the same rules are written in `OIDC_ROLES`, separated by `;`:

```
OIDC_ROLES=group:admins=admin; group:ops=operator,restorer; user:anna=viewer; email:bo@example.com=viewer
```

### Passwords and single sign-on together

- **Passwords log in too** (on by default): both ways work.
- Off: only the provider logs in. It can be turned off, and stays off with other settings, only
  for an admin who came in through the provider with that same login (proof that it works) and
  whom the rules being saved still make an admin. To change the provider's address, client,
  secret, scopes or certificate later, let passwords log in too, log in through the provider
  once, then turn them off again.
- If the provider fails: start QuickRest with `WEBUI_LOCAL_LOGIN=true` to get back in with a
  password.
- A protected operation asks a person of the provider to sign in there again (a window opens;
  allow pop-ups), and the same person must come back; it then counts for 5 minutes.

### From the environment

Set `OIDC_ISSUER`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET_FILE` (or `OIDC_CLIENT_SECRET`),
`OIDC_REDIRECT_URL` and `OIDC_ROLES` (and optionally `OIDC_NAME`, `OIDC_SCOPES`,
`OIDC_USERNAME_CLAIM`, `OIDC_GROUPS_CLAIM`, `OIDC_CA_FILE`, `OIDC_ONLY=true`): the page then
shows the settings and cannot change them. See [Environment variables](../reference/environment.md#single-sign-on).

### Example: Keycloak

```ini
# /etc/quickrest/env
OIDC_ISSUER=https://sso.example.com/realms/home
OIDC_NAME=Keycloak
OIDC_CLIENT_ID=quickrest
OIDC_CLIENT_SECRET_FILE=/etc/quickrest/oidc-secret
OIDC_REDIRECT_URL=https://backup.example.com/login/oidc/callback
OIDC_ROLES=group:backup-admins=admin; group:helpdesk=operator,restorer; group:it=viewer
```

The end-to-end tests sign in through a real Keycloak with a realm like this one:
[e2e/keycloak/realm.json](../../e2e/keycloak/realm.json).

## API tokens

For a script, a CI job or a monitoring system. **Settings → Sign-in and tokens → API tokens →
New token**:

| Field | Notes |
|---|---|
| What it is for | shown in the list and in the audit as `token:<name>` |
| Roles | its own, as a person's |
| Reaches | **Every plan**, or **Only some plans** (up to 100): then only those plans' backups, retention, snapshots and operations, nothing else |
| Ends | in 30 days, 90 days, a year, or never |

The token (`qrt_<id>_<secret>`, 256 random bits) is **shown once**: copy it then. Only its
hash is kept. Use it as a bearer token:

```bash
curl -X POST -H "Authorization: Bearer qrt_…" https://backup.example.com:28470/api/v1/plans/<plan id>/run
```

- A token **never** passes a protected operation: it cannot read or change a key, QuickRest's
  state, people or tokens, so a leaked token can never make another one or read a key.
- A wrong token counts like a wrong password.
- **Revoke** ends it at once.
- Tokens start with `qrt_` so secret scanners can spot a leaked one.

More on the API: [HTTP API](../reference/api.md).

## HTTP Basic for scripts

A script may also send a person's username and password as HTTP Basic credentials, unless
that person's second factor is on (a Basic header cannot carry a one-time code) or passwords
are turned off by single sign-on. An API token is the better choice: its roles, plans and end
are its own, and it can be revoked alone.

## Locked out?

| Problem | Way back |
|---|---|
| Lost the main account's password | `sudo quickrest reset-password`: it makes a new one and shows it once |
| Lost the main account's phone and recovery codes | `sudo quickrest reset-2fa`: its second factor is removed |
| Neither can be used, as the service does not start | set `WEBUI_USERNAME` and `WEBUI_PASSWORD` in `/etc/quickrest/env`, or `WEBUI_RESET_2FA=true`, and restart; take the second out afterwards |
| Another person lost theirs | an admin removes their second factor, or sets a new password |
| The provider of single sign-on is down | `WEBUI_LOCAL_LOGIN=true`, restart, log in with a password |
| `users.json` or `tokens.json` is broken | the page says so; nobody of that file logs in and it is never written over: fix or remove it by hand (in `web/` of the configuration folder) |

All of these need root on the machine: whoever has it can do anything anyway. The two commands end
the sessions of the main account, forget the wrong passwords counted until then, and are in the
[audit log](../guide/monitoring.md#audit-log) with the user who gave them. In a container:
`docker exec quickrest quickrest reset-password`.
