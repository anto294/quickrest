#!/usr/bin/env python3
# ---------------------------
#   providers.py
# ---------------------------
"""Write web/providers.json: the rclone backends a storage may use, and their options.

Run it after every update of the engine (engine/build.sh first):

    engine/providers.py target/engine/quickrest-engine > web/providers.json

It reads rclone's own description of its backends ("rclone config providers") and keeps
only what is safe for a storage set from a web page, since rclone runs as root:

- no backend that wraps another remote, reads the local disk, or cannot hold a repository;
- no option that runs a program, reads or writes a local file, or turns a security check
  off (each is listed in DENIED_OPTIONS or matched by DENIED_PATTERNS);
- options rclone hides from its own configurator (often set by its interactive steps,
  which a page cannot run) are kept as advanced ones.

The result is checked into the repository, so an engine update shows every new backend and
option in the diff before it can be used. The CI rebuilds it and fails on any difference.
"""

import json
import re
import subprocess
import sys

# Backends left out, and why.
DENIED_BACKENDS = {
    "alias": "wraps another remote",
    "archive": "read only",
    "cache": "wraps another remote",
    "chunker": "wraps another remote",
    "cloudinary": "media library, not a file store",
    "combine": "wraps other remotes",
    "compress": "wraps another remote",
    "crypt": "wraps another remote (restic encrypts already)",
    "doi": "read only",
    "google photos": "photos only",
    "hasher": "wraps another remote",
    "http": "read only",
    "imagekit": "media library, not a file store",
    "internetarchive": "public archive",
    "local": "the local disk is the local storage kind",
    "memory": "lost at exit",
    "union": "wraps other remotes",
}

# Options left out: they run programs, read or write local files, or weaken security.
DENIED_OPTIONS = {
    "ssh",  # sftp: runs an external ssh program
    "path_override",  # sftp: paths for remote commands
    "tmp_upload_path",  # local folder
    "client_certificate_path",  # local file
    "profile",  # reads a local credentials file
    "config_profile",  # reads a local configuration file
    "no_check_certificate",  # turns TLS checks off
    "skip_tls_verify",  # turns TLS checks off
    "insecure_skip_verify",  # turns TLS checks off
    "disable_tls13",  # weakens TLS
    "use_insecure_cipher",  # sftp: weak ciphers
    "known_hosts_file",  # quickrest sets it
    "pin_host_key",  # sftp: trusts whatever key a server shows first
    "db_path",  # local file
    "description",  # nothing to set from the page
    "configVersion",  # rclone's own state
    "test_mode",  # rclone's own tests
    "memory_pool_use_mmap",  # memory of the core
    "allow_insecure_tls_ciphers",  # weakens TLS
    "kerberos_ccache",  # local file
    "unix_socket",  # local socket
    "debug",  # logs may hold secrets
    "sdk_log_mode",  # logs may hold secrets
    "key_use_agent",  # sftp: the core's ssh agent
}

# Patterns of option names left out.
DENIED_PATTERNS = [re.compile(p) for p in (r"_command$", r"_file$", r"(^|_)dir$", r"^env_auth$")]

# Options holding a secret, besides rclone's passwords: kept in the vault, never shown again.
SECRET_PATTERN = re.compile(
    r"pass|secret|key|token|credential|sas_url|cookie|private|pem|api|^authorization$|^headers$|^2fa$|"
    r"connection_string|access_grant"
)

# Options that hold a secret though the pattern does not tell: rclone's own notes, which its
# interactive setup writes and a page can only be given as they are.
SECRET_NAMES = {
    "2fa_code",  # internxt: a one-time code
    "_auth_session",  # iclouddrive: a sign-in under way
    "auth_code",  # jottacloud: a one-time code
    "mnemonic",  # internxt: the key everything in the account is encrypted with
    "session_id",  # mega: an open session
}

# Options that look secret by the pattern but are not.
NOT_SECRET = {
    "api_url",
    "application_credential_id",
    "application_credential_name",
    "auth_url",
    "client_id",
    "host_key_algorithms",
    "host_keys",
    "key_exchange",
    "pubkey",
    "public_key",
    "role_session_name",
    "sse_customer_key_md5",
    "sse_customer_key_sha256",
    "sse_kms_key_id",
    "tenant_api_version",
    "token_expiry",
    "token_url",
}

# Options that rclone marks as sensitive (its Sensitive flag: not to be posted in a forum) and
# that are shown all the same: they say who or where, and open nothing. One that is neither
# here nor a secret stops the script (unread): an update of the engine never shows one that
# nobody read.
IDENTIFIERS = {
    "account",
    "account_id",
    "api_url",
    "app_id",
    "apple_id",
    "application_credential_id",
    "application_credential_name",
    "base_folder_uuid",
    "bucket",
    "client_id",
    "client_uid",
    "compartment",
    "deleted_id",
    "device_id",
    "domain",
    "drive_id",
    "email",
    "host",
    "impersonate",
    "impersonate_admin",
    "msi_client_id",
    "msi_mi_res_id",
    "msi_object_id",
    "namenode",
    "namespace",
    "project_number",
    "public_key",
    "root_folder_id",
    "root_folder_slug",
    "root_id",
    "service_principal_name",
    "spn",
    "sse_customer_key_md5",
    "sse_customer_key_sha256",
    "sse_kms_key_id",
    "team_drive",
    "tenant",
    "tenant_domain",
    "tenant_id",
    "url",
    "user",
    "user_id",
    "user_project",
    "username",
    "workspace_id",
    "workstation",
}

# Option types that never hold a secret.
PLAIN_TYPES = {"bool", "int", "Duration", "SizeSuffix", "Tristate", "Encoding", "Bits", "float64", "Time"}

# Groups shown in the page's provider grid.
CATEGORIES = {
    "object": {
        "azureblob",
        "b2",
        "gcs",
        "netstorage",
        "oos",
        "qingstor",
        "s3",
        "sia",
        "storj",
        "swift",
    },
    "server": {"ftp", "hdfs", "sftp", "smb", "webdav", "azurefiles", "seafile", "filescom"},
}

# Values a new storage starts with, different from rclone's default, shown among the main
# options: {backend: {option: value}}. The storage saves them explicitly.
PRESETS = {
    # A bucket as Google's page makes it takes no permission on a single file, and rclone sends one with
    # each, unless this is on. One that does take them works as well with it.
    "gcs": {"bucket_policy_only": "true"},
}
# Those of every backend that has them. What is deleted goes to a trash there, and takes room for some
# weeks more, unless rclone is told otherwise: restic's prune would free nothing.
FOR_GOOD = {"hard_delete": "true", "use_trash": "false"}

# The services that a person signs in to from the page (src/signin.rs): with the token, and what
# rclone sets beside it, there is nothing else to ask. Of OneDrive the core asks the service itself which drive
# it is (src/onedrive.rs). A client of one's own is seldom needed.
SIGN_IN = {
    "box", "drive", "dropbox", "hidrive", "huaweidrive", "kdrive", "onedrive", "pcloud", "premiumizeme", "putio",
    "sharefile", "yandex",
}
SIGN_IN_ADVANCED = {"client_id", "client_secret"}
# Those whose token has to be taken with "rclone authorize" on a computer with a browser, since they
# want to know something more after it (which region).
AUTHORIZE = {"zoho"}

# Options without which nothing connects, that rclone's own setup fills in: shown among the main
# ones, or who keeps to the simple page would look for them in vain.
NEEDED = {
    ("gcs", "service_account_credentials"),
    ("zoho", "token"),
}

# Options of quickrest's own, put before rclone's: {backend: [option]}. A Jottacloud
# storage signs in with a single-use personal login token, which rclone can only take in
# its interactive setup: the core exchanges it (rclone.rs) and keeps the OAuth token.
LOGIN_TOKEN = "login_token"
EXTRA_OPTIONS = {
    "jottacloud": [
        {
            "name": LOGIN_TOKEN,
            "help": "Personal login token, made at https://www.jottacloud.com/web/secure. Used once to sign in, then forgotten; set a new one to sign in again.",
            "type": "string",
            "secret": True,
        }
    ],
}

# Options the page shows among the advanced ones, since quickrest sets them itself, or restic does.
SET_BY_QUICKREST = {("b2", "hard_delete"), ("jottacloud", "client_id"), ("jottacloud", "client_secret")}

# Options that hardly anybody has to choose, shown among the advanced ones: the national cloud of a government or of
# China, and the directory of a company, for a client of its own.
SELDOM = {("onedrive", "region"), ("onedrive", "tenant")}

# What is said of an option in the place of rclone's words, where they are not so here.
OWN_HELP = {
    ("b2", "hard_delete"): "Without effect here: restic deletes for good on Backblaze B2, and on an append-only storage its locks are hidden.",
    ("onedrive", "access_scopes"): "What the sign-in asks for. With the folder of its own a storage sees nothing else of the drive.",
    ("onedrive", "drive_id"): "The ID of the drive. Empty, the sign-in finds that of who signs in; write it for the library of a SharePoint.",
    ("onedrive", "drive_type"): "The type of the drive (personal | business | documentLibrary). The sign-in finds it.",
    ("onedrive", "root_folder_id"): "ID of the folder that the storage begins from: the root of the drive when it is empty. The sign-in sets it, with a folder of its own.",
}

# The values that quickrest proposes for an option, before those of rclone: (value, what it means).
OWN_EXAMPLES = {
    ("onedrive", "access_scopes"): [
        ("Files.ReadWrite.AppFolder offline_access", "Only a folder of its own, Apps/rclone in the drive"),
        ("Files.ReadWrite offline_access", "Every file of the drive of who signs in"),
    ],
}

# Defaults rclone takes from the machine that runs this script (the current user): left
# out, so the file is the same wherever it is built. At run time rclone runs as root.
MACHINE_DEFAULTS = {("ftp", "user"), ("sftp", "user")}

# Longest help text kept.
HELP_LIMIT = 280


# ---------------------------
#   first_paragraph
# ---------------------------
def first_paragraph(text):
    """The first paragraph of a help text, on one line, clipped."""
    first = (text or "").strip().split("\n\n")[0].replace("\n", " ").strip()
    return first if len(first) <= HELP_LIMIT else first[: HELP_LIMIT - 1].rstrip() + "…"


# ---------------------------
#   denied
# ---------------------------
def denied(option):
    """Whether an option is left out."""
    name = option["Name"]
    return name in DENIED_OPTIONS or any(p.search(name) for p in DENIED_PATTERNS)


# ---------------------------
#   secret
# ---------------------------
def secret(option):
    """Whether an option holds a secret."""
    name = option["Name"]
    if option.get("IsPassword") or name in SECRET_NAMES:
        return True
    if option.get("Type") in PLAIN_TYPES:
        return False
    return name not in NOT_SECRET and bool(SECRET_PATTERN.search(name))


# ---------------------------
#   unread
# ---------------------------
def unread(option):
    """Whether rclone calls an option sensitive, and nobody said yet what it is here."""
    return bool(option.get("Sensitive")) and not secret(option) and option["Name"] not in IDENTIFIERS


# ---------------------------
#   option_of
# ---------------------------
def option_of(option, presets, kind):
    """The page's description of an option of a backend (kind); presets are the values a new storage starts with."""
    found = {
        "name": option["Name"],
        "help": OWN_HELP.get((kind, option["Name"])) or first_paragraph(option.get("Help")),
        "type": option.get("Type") or "string",
    }
    if option.get("DefaultStr") and (kind, option["Name"]) not in MACHINE_DEFAULTS:
        found["default"] = option["DefaultStr"]
    for key, flag in (("required", "Required"), ("advanced", "Advanced"), ("exclusive", "Exclusive")):
        if option.get(flag):
            found[key] = True
    if option.get("Hide") or (kind, option["Name"]) in SET_BY_QUICKREST | SELDOM:
        found["advanced"] = True
    if option["Name"] in presets and (kind, option["Name"]) not in SET_BY_QUICKREST:
        found["preset"] = presets[option["Name"]]
        found.pop("advanced", None)
    if kind in SIGN_IN and option["Name"] in SIGN_IN_ADVANCED:
        found["advanced"] = True
    if (kind, option["Name"]) in NEEDED:
        found.pop("advanced", None)
    if secret(option):
        found["secret"] = True
    if option.get("IsPassword"):
        found["obscure"] = True
    if option.get("Provider"):
        found["provider"] = option["Provider"]
    examples = [{"value": value, "help": told} for value, told in OWN_EXAMPLES.get((kind, option["Name"]), [])] + [
        {"value": e["Value"], "help": first_paragraph(e.get("Help"))}
        for e in option.get("Examples") or []
        if isinstance(e.get("Value"), str)
    ]
    if examples:
        found["examples"] = examples
    return found


# The kinds whose first folder is none that a backup may make as it likes: it is one of the things
# that the service keeps its files in, and that is there already. The page proposes a plan's folder
# inside one, and a test that fails says when it is not there.
FIRST_FOLDER = {
    "bucket": {"b2", "gcs", "oos", "qingstor", "s3", "storj"},
    "container": {"azureblob", "swift"},
    "share": {"smb"},
}


# ---------------------------
#   main
# ---------------------------
def main():
    """Print the providers' document."""
    if len(sys.argv) != 2:
        sys.exit("usage: providers.py <engine>")
    raw = subprocess.run([sys.argv[1], "rclone", "config", "providers"], check=True, capture_output=True, text=True).stdout
    providers = []
    new = []
    for backend in json.loads(raw):
        if backend.get("Hide") or backend["Name"] in DENIED_BACKENDS:
            continue
        kind = backend["Prefix"]
        new += [f"{kind}.{o['Name']}" for o in backend["Options"] if not denied(o) and unread(o)]
        category = next((c for c, kinds in CATEGORIES.items() if kind in kinds), "cloud")
        first = next((what for what, kinds in FIRST_FOLDER.items() if kind in kinds), None)
        providers.append(
            {
                "type": kind,
                "name": backend["Description"].split(" (")[0].split(",")[0].strip(),
                "description": first_paragraph(backend["Description"]),
                "category": category,
                **({"first_folder": first} if first else {}),
                **({"sign_in": True} if kind in SIGN_IN else {}),
                **({"authorize": True} if kind in AUTHORIZE else {}),
                "options": EXTRA_OPTIONS.get(kind, [])
                + [option_of(o, FOR_GOOD | PRESETS.get(kind, {}), kind) for o in backend["Options"] if not denied(o)],
            }
        )
    if new:
        sys.exit(f"sensitive for rclone, to put in SECRET_NAMES or in IDENTIFIERS: {', '.join(new)}")
    providers.sort(key=lambda p: p["type"])
    print(json.dumps({"providers": providers}, ensure_ascii=False, separators=(",", ":"), sort_keys=True))


main()
