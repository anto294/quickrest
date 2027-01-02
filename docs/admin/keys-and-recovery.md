# Keys and recovery

The keys that open the backups, the recovery kit, QuickRest's own state (copies, export,
import), what to do after losing the machine, and sealing the secrets kept on disk.

> [!IMPORTANT]
> Without the keys, nobody can read the backups: not you, not QuickRest, not the project.
> Save the recovery kit outside this machine as soon as the first plan exists.

## Keys

| Key | Opens | Where it is kept |
|---|---|---|
| **Global key** | every repository that does not have its own | the vault (`secrets.json`), the recovery kit |
| **Key of its own** | one repository (a plan's, or a copy's) | the vault, the recovery kit |
| **Recovery key** | one repository: a second restic key, made for each | the vault, the recovery kit (the only place that shows it) |

Every key opens its repository with plain restic too: the backups never depend on QuickRest.

### Set or change the global key

**Settings → Keys and recovery → Global encryption key.** Leave the field empty to generate
32 random characters (shown once), or type your own (at least 12 characters).

Changing it **re-keys every repository that uses it**, one after the other: the new key is
added inside the repository, saved by QuickRest, and only then the old one is removed from it.
A repository that cannot be changed now (a storage unreachable, a disk away, a backup at work
in it) keeps the old key as a key of its own, and the page names it; it still opens, and can be
moved to the global key later. Changing the key asks for the password, a typed phrase to
confirm, and a few seconds' wait; save the new key at once, and the recovery kit again.

What a plan that was deleted or moved [left in a storage](../guide/plans.md#the-plans-page) is no plan's any more, and
keeps the key of then: keep the old key too, or the old kit, for as long as you want those backups.

### A repository's key

On the plan's page, **Repositories → Change the key**: a new key of its own (empty generates
one), or **Use the global key**. The steps are those above, for this repository alone.

**Show the key** (admins, password again) shows a repository's key or the global key, for
restic by hand.

### While a key changes, and after

- **A repository in use keeps its key.** The change waits up to 20 seconds for a backup, a
  check or a restore at work in it, then says so and changes nothing: try again once that is
  over. Operations that start after the change use the new key.
- **A long change goes on by itself.** With many repositories, or a slow storage, it may take
  longer than the page can wait (100 seconds), and closing the page does not stop it. Activity
  lists a **Key change** for each repository; when they are over, **Show the key** has the new
  key.
- **An old key that cannot be removed still opens the backups**, and the page says so. It is so
  on an [append-only storage](safeguards.md#append-only-storages), which refuses every
  deletion. If the old key is one that others may know, remove it with restic and a login that
  may delete: `restic key list` shows the keys, `restic key remove <ID>` removes one.
- **A key that no longer opens its repository** ("Wrong encryption key"): when the repository
  has a recovery key, **Change the key** opens it with that one, and gives it a new key of its
  own, or the global key. Up to version 0.3.9 this could happen when the page was closed, or
  waited more than two minutes, while a key was changing.

## Recovery kit

**Settings → Keys and recovery → Recovery kit → Show the recovery kit** (password again): one
sheet with the global key, the own key and recovery key of each repository, and each storage
with its secret options. With it, the backups can be read without this install.

- **Download** it: its file is all that a new install needs to [bring everything
  back](#bring-a-configuration-back). Keep it away from this machine, in a password manager or on a disk
  of its own; or **Print** it, and type the keys when it is needed.
- Click **I saved it**: QuickRest keeps the kit's fingerprint, and says **Out of date** as soon
  as a key, a repository or a storage changes. Save it again then.
- Each repository gets its recovery key when it is made, and one that has none, as a repository that was
  imported, after its next backup. The key is tried: a plan moved to another storage, or a repository
  made again where it was lost, gets a new one, and the kit is then out of date.
- The kit has the keys of the repositories that the plans have now. With a plan that is deleted, or a copy that is
  taken out, a key of its own goes out of the next kit: keep the kit that has it for as long as you want what is
  left there. The page says so before.
- Anyone with the sheet can read every backup: keep it like the keys it holds.

## The configuration in the repositories

After each backup, when the configuration changed, and at once when the global key does, QuickRest
saves it as a snapshot (tag `qr-config`) in every repository opened with the global key, sealed with
a key derived from the global key. It holds the plans, the storages and their secrets, the notification and
health check addresses; **never a key** (those come from the recovery kit). This is what
[brings a configuration back](#bring-a-configuration-back) on a new install.

A repository with a key of its own does not have it. When every one has its own the configuration is nowhere, and the
kit opens the backups but does not bring the plans back: leave one of them on the global key, or
[export the state](#export-to-a-file-import-from-a-file) as well.

## QuickRest's state

**Settings → Configuration.** The state is every plan, storage, setting and secret: what a
lost or broken install needs to work again. The logins and the HTTPS certificate are never in
it: they belong to the install.

### Copies on this machine

| Setting | Default | Meaning |
|---|---|---|
| When | every night at 00:15 | a copy of the state in `backups/` of the configuration folder, root's alone; on a machine that was off then, at the next start |
| Copies kept | 14 (0 makes none, at most 365) | the newest scheduled copies |

A copy is also made **before every import or restore** (the newest 5 of those stay), and by
hand with **Make a copy now** or `quickrest config copy` (kept until removed). Manual copies and those made before a
change also hold the history. **Restore** goes back to a copy, with or without its history; a
copy of the current state is made first, so it can be undone. The sign-in to a cloud stays as it is now,
for a storage that has not changed since: it is renewed as it is used.

### Export to a file, import from a file

To move to another install, or keep the state away from this machine:

- **Export**: the whole state in one file, encrypted with a passphrase you choose (at least 12
  characters; AES-256-GCM, its key derived with scrypt). The passphrase is not saved anywhere.
- **Import**: every plan, storage, setting and key is replaced by those in the file. A copy of
  the current state is made first.

Both are protected operations: password again, and a second admin with four eyes on.

## After losing the machine

What you need: the **recovery kit** (or at least the global key), and the storage where the
backups are.

### Bring a configuration back

On a **new, empty install** (no plans yet) the file of the recovery kit is enough. In the page, after the
first setup: **Settings → Configuration → Bring a configuration back → Choose the file**. Or in the
terminal, before the first setup too:

```sh
sudo quickrest config recover quickrest-recovery-kit-server1-2026-12-20.json
# In a container, which does not see the files of its host:
docker exec -i quickrest quickrest config recover - < quickrest-recovery-kit-server1-2026-12-20.json
```

QuickRest looks into the storages of the kit for the configuration that was
[saved last](#the-configuration-in-the-repositories) in one of the repositories, and every plan, storage
and key is there again. A plan made after the kit was saved comes back too. It says from where it was
taken and of when it is, and which storages could not be looked into, where a newer one may be. In the
storages nothing is changed.

**The settings of the machine do not come back**: what is in `/etc/quickrest/env`, or in the environment of the
container, is of the machine that is lost. So are the folders that QuickRest may use. A plan or a storage whose
folder is closed on the new machine says so, and gives [the command that lets it in](../reference/cli.md#allow-a-folder).
Where you have changed that file, keep a copy of it beside the kit. So do with your [hooks](../guide/databases-snapshots-hooks.md#hooks),
which are programs in `/var/lib/quickrest/hooks`: a plan that runs one fails until it is there again. The logins and the
certificate of the page are new too.

If a login, a certificate or the host key of a server changed after the kit was saved, add that storage
first, as it is now: one that is here at the same address is used where the kit's is refused, and the
configuration that comes back goes on with its login. If the address changed too, go on by hand.

So it always is with **Jottacloud** and **Box**: their sign-in is good for one use, and QuickRest gets another one
with each, so the one of the kit was used long ago. Add the storage first, signed in to with the same account, then
give the kit. The sign-in to Google Drive, OneDrive or Dropbox that the kit has goes on working, unless it was withdrawn.

**By hand**, with a printed kit or the global key alone:

1. Add **the storage** that holds the backups, as the kit describes it.
2. **Without the file of the kit**, in the same place: choose that storage, the **folder of one of the
   repositories** (for example `documents`), and the **global key**. Add the keys of repositories that
   have their own, one per line as `<repository ID>=<key>`. In the terminal,
   `sudo quickrest config recover STORAGE FOLDER` asks for the global key.
3. Repositories with keys of their own not given are named, and nothing is backed up there, nor can be
   restored, until their keys are entered: **Enter the key** on the plan's page, or
   `sudo quickrest change-key PLAN --new @FILE`, takes the one of the kit once it opens the repository.

The schedules start again at once, and a plan whose time has passed runs: turn **Keep the
schedules paused** on (`--paused` in the terminal, `paused: true` for the API) to have every plan come
back with its schedule off instead. Do so for a trial on a second machine while the first still backs up,
or when the folders of the new machine are to be checked first; then resume the plans one by
one, or all at once from the list of plans. **Never leave both at work**: they would
[count each other's backups](troubleshooting.md#two-machines-with-the-same-plans). The history of operations starts empty (it is not
in the repositories).

**Then restore the files.** A backup that runs before they are back finds none, or a few: it ends with a
warning, the retention removes nothing, and `quickrest restore` does not take that snapshot unless it is
asked to. In the page choose the last one from before.

### Or: an exported file, another key, or restic alone

- With an **exported file** and its passphrase: Import (above), on any install.
- With **only the recovery key** of a repository, or its own key: the configuration does not open with
  it, the backups do. [Import the repository](../guide/plans.md#import-an-existing-repository) with that
  key, make its snapshots the plan's, and restore.
- **Without QuickRest**: restic with the repository's address and key from the kit reads every
  snapshot ([how](../guide/restore.md#restore-without-quickrest)).

### Practice it

Once, before you need it: install QuickRest in a VM, bring the configuration back with the kit and with
the **schedules paused** (its plans would back up to the same repositories otherwise), restore a file. Then
delete the VM. With Jottacloud or Box add the storage in the VM first, signed in to from there: one sign-in to them does
not serve two machines, and the one of the first would have to be made again.

## Secrets at rest

The keys and passwords QuickRest keeps (`secrets.json`, the copies of the state,
`rclone.conf`) are files that any copy of the disk shows. **Seal** them with a key kept
elsewhere, chosen with `SECRETS_KEY` in the service's environment (never from the page):

| `SECRETS_KEY` | The key comes from | For |
|---|---|---|
| `systemd-creds` | a systemd credential sealed by the TPM2 chip (and the machine's own key) | a machine with systemd 250 or later, ideally a TPM2 |
| `file:/path` | a file of 32 random bytes or more | Docker or Kubernetes secrets, a separate disk |
| `vault` | HashiCorp Vault's or OpenBao's transit engine | companies with Vault |
| `none` | — | unseal: back to plain files |

The files are sealed with AES-256-GCM under a data key, itself wrapped by that key;
`rclone.conf` is encrypted by rclone's own means with a password derived from it. A copy of the
disk, a backup of the machine or a stolen configuration folder then opens no backup, no storage and no
database. The page shows **Sealed** or **Not sealed**, and how.

What the logins to the page need is not sealed, for the part of QuickRest that answers the browser has no key: in `web/`
are the hashes of the passwords and of the API tokens, the secrets of the second factors, the client secret of single
sign-on when it was set in the page, and the key of QuickRest's own certificate. If such a copy got into other hands,
make those again. [Files and paths](../reference/files.md#in-the-configuration-folder) says what each file holds.

> [!WARNING]
> First keep the recovery kit and an exported state somewhere else: if the key is lost (a TPM
> replaced, a Vault gone), nothing in the configuration folder opens again, and those bring it
> back.

### With the TPM (systemd)

```bash
# 1. Check the TPM: "yes" means the key will be sealed by it.
systemd-creds has-tpm2

# 2. Make a random key and seal it.
install -d -m 0700 /etc/credstore.encrypted
head -c 32 /dev/urandom | systemd-creds encrypt --with-key=auto --name=quickrest-secrets - /etc/credstore.encrypted/quickrest-secrets

# 3. Give it to the service, and restart it.
mkdir -p /etc/systemd/system/quickrest.service.d
cat > /etc/systemd/system/quickrest.service.d/secrets.conf <<'EOF'
[Service]
LoadCredentialEncrypted=quickrest-secrets:/etc/credstore.encrypted/quickrest-secrets
Environment=SECRETS_KEY=systemd-creds
EOF
systemctl daemon-reload
systemctl restart quickrest
```

At the start, the log says "Secrets sealed with the systemd credential quickrest-secrets".
Without a TPM, the machine's own key seals it: a copy of the configuration folder stays
closed, a copy of the whole disk does not.

### With a key file (Docker)

```bash
umask 077
head -c 32 /dev/urandom > quickrest-secrets.key
```

```yaml
services:
  quickrest:
    environment:
      SECRETS_KEY: file:/run/secrets/quickrest-secrets
    secrets:
      - quickrest-secrets
secrets:
  quickrest-secrets:
    file: ./quickrest-secrets.key
```

Then `docker compose up -d`. Keep the key file out of the configuration folder and out of its
backups. `SECRETS_KEY=file:/path` works outside Docker too.

### With Vault or OpenBao

```bash
# 1. A transit key, and a policy that may wrap and unwrap with it, nothing else.
vault secrets enable transit
vault write -f transit/keys/quickrest
vault policy write quickrest - <<'EOF'
path "transit/encrypt/quickrest" { capabilities = ["update"] }
path "transit/decrypt/quickrest" { capabilities = ["update"] }
path "transit/rewrap/quickrest" { capabilities = ["update"] }
EOF

# 2. An AppRole for quickrest: note its role ID; its secret ID goes into a file of root's.
vault auth enable approle
vault write auth/approle/role/quickrest token_policies=quickrest token_ttl=5m
vault read -field=role_id auth/approle/role/quickrest/role-id
(umask 077; vault write -f -field=secret_id auth/approle/role/quickrest/secret-id > /etc/quickrest/vault-secret-id)

# 3. Point quickrest at Vault, and restart it.
cat >> /etc/quickrest/env <<'EOF'
SECRETS_KEY=vault
VAULT_ADDR=https://vault.example.com:8200
VAULT_ROLE_ID=<role_id>
VAULT_SECRET_ID_FILE=/etc/quickrest/vault-secret-id
EOF
systemctl restart quickrest
```

Vault is asked only when QuickRest starts: if it cannot be reached then, QuickRest does not
start. The AppRole's token is revoked once the key is had. `VAULT_TOKEN_FILE` can replace the
AppRole; `VAULT_CACERT` trusts an authority of your own; `VAULT_NAMESPACE`,
`VAULT_TRANSIT_MOUNT` and `VAULT_TRANSIT_KEY` change the defaults. A file named without a
leading `/` is a systemd credential, so the secret ID can itself be sealed by the TPM.

### Change or undo

To move to another method, set the new one: the files are sealed again at the next start,
with the same data key inside. To unseal, set `SECRETS_KEY=none` and restart.

The data key lives in the core's memory while it runs: root on the running machine can still
ask the same source. Sealing protects copies of the disk, not a machine taken while running;
for that, see [append-only storages](safeguards.md#append-only-storages).
