# First steps

From a fresh install to a first backup you have restored, in about ten minutes. Each step
links to the page that covers it in full. Only the least you need, in plain words:
[Quick start](quick-start.md).

## 1. Open the page and create the main account

1. Open `https://<machine>:28470`. The certificate is self-signed at the first start: accept
   it once, or set your own later ([Network and HTTPS](../admin/network-and-https.md)).
2. Until an account exists, QuickRest answers nothing but the **First setup** page, which asks
   for the **setup code** written in its log on the line `FIRST SETUP`:

   ```bash
   sudo journalctl -u quickrest | grep 'setup code'   # the script and the packages
   docker compose logs quickrest | grep 'setup code'  # container
   ```

   A new code is made at every start, so restart the service if the one you have is old.
3. Choose a username and a password (at least 8 characters; a long passphrase is better). This is the **main account**:
   always an admin, it cannot be removed.

> [!TIP]
> With `WEBUI_USERNAME` and `WEBUI_PASSWORD` in `/etc/quickrest/env`, the main account comes
> from the environment instead and the setup page is skipped. The page then cannot change
> those credentials.

From the browser's menu, the page can be installed as an app, or added to a phone's home
screen (on an iPhone or iPad: **Share**, then **Add to Home Screen**), with QuickRest's icon.
Chrome offers it only for a page whose certificate it trusts, not for one accepted at its
warning ([your own certificate](../admin/network-and-https.md#https)). On Android, Chrome has
the app built by a Google server (a WebAPK), and sends it the page's address and its icons.

## 2. Choose how much the page shows

At the first login QuickRest asks for a **mode**:

- **Basic**: what to back up, where, when and for how long. Safe defaults for the rest.
- **Advanced**: every option.

Pick basic if unsure: switching later (Settings → General) only shows or hides options and
never changes them.

## 3. Turn on your second factor

**Settings → My account → Second factor → Turn on**: scan the QR code with an authenticator app
(or type the secret in it), type a code it shows, then download or print the **recovery codes**
and keep them somewhere safe (each replaces a code once; they are shown only then). A stolen
password alone then does not log in.

## 4. Set the global encryption key

**Settings → Keys and recovery → Global encryption key → Set the key.** Leave the field empty
to get 32 random characters, shown once; or type your own (at least 12 characters). New
repositories are encrypted with it unless their plan has a key of its own.

> [!IMPORTANT]
> Without the key, the backups cannot be read by anyone, QuickRest included. Keep it outside
> this machine: the recovery kit (next step) holds it.

## 5. Add a storage

**Storages → Add a storage**, then pick where backups go:

- **Local folder**: a disk or a mounted share of this machine (inside `REPO_ROOTS`);
- **USB disk**: a disk plugged in when needed;
- **REST server**: a `rest-server` of yours;
- a **provider** from the grid (search 50+): SFTP, S3 and compatibles, B2, Azure, Google
  Cloud Storage, WebDAV, SMB, Google Drive, OneDrive… Google Drive, OneDrive, Dropbox and the like are
  signed in to with a browser: [step by step](../guide/cloud-drives.md).

Fill in the form, then **Save and test**. A green dot means the storage answered and is ready.
Details, grades of each kind and limits: [Storages](../guide/storages.md).

## 6. Make a plan

**Plans → New plan.** The list says what the plan does, a line for each part; the part that is
open is beside it (on a phone, one or the other). **Next** goes through them:

1. **What**: folders and files, inside `BACKUP_ROOTS` (for one that is outside, the page gives
   [the command that allows it](../reference/cli.md#allow-a-folder)), or start from a template (Home folders,
   Server settings, Services and apps, Docker volumes); or [containers](../guide/plans.md#containers),
   Docker's and Podman's, chosen by name, and [stopped while their files are
   read](../guide/plans.md#while-their-files-are-read) if you want. The page counts what a backup would take,
   and says how much of it are caches, downloaded packages and the like: a click leaves them out.
2. **Where**: the storage and the folder that will hold the plan's repository. The page
   [says](../guide/plans.md#a-backup-on-the-disk-of-its-files) when the storage is on the disk of
   the files: what breaks it takes both.
3. **When**: for example every day at 02:00. The page shows the hours in which the other plans begin.
4. **Retention**: a preset (Standard: 7 daily, 4 weekly, 12 monthly) and a timeline of what
   stays.

Only the first two are needed: the others start from good defaults. Read the list, then **Save
and back up now**.

Everything else (maintenance, retries, hooks, filters, copies to a second storage): see
[Plans](../guide/plans.md).

## 7. Save the recovery kit

**Settings → Keys and recovery → Recovery kit → Show the recovery kit.** It asks for your
password again, then shows every key, repository and storage on one sheet. Download it (its file alone
[brings everything back](../admin/keys-and-recovery.md#bring-a-configuration-back) on a new machine) or print
it, keep it offline (or in a password manager), then click **I saved it**. The page warns
when the saved kit gets out of date (a key, repository or storage changed).

## 8. Test a restore

A backup never restored is a hope. On the plan's page:

- **Test a restore now** restores a few random files of the newest snapshot aside and compares
  them with the source; the plan then shows "Restorable · tested …" with the day. It also runs weekly by
  default.
- Or restore something yourself: **Snapshots → Browse**, pick a file, **Restore** into a new
  folder under `RESTORE_ROOTS`: a name is proposed, and nothing in place is overwritten.
  Putting files back where they were is closed until root opens it (`RESTORE_INPLACE_ROOTS`):
  the page gives the command.

See [Snapshots and restore](../guide/restore.md).

## 9. Get told when something fails

**Settings → Notifications**: ntfy, Gotify, Discord, Slack, Telegram, email or a JSON webhook,
then **Send a test**. By default only failures and warnings are sent, plus a summary of the
week on Mondays. See [Monitoring and notifications](../guide/monitoring.md).

## The checklist

The dashboard keeps a checklist, **Make the backups safe**, until each item is done:

| Item | Why |
|---|---|
| Set the global key | New repositories are encrypted with it |
| Save the recovery kit | Without it, losing this machine loses the backups |
| Get told when a backup fails | A failure nobody sees lasts |
| Test a restore | Proves the backups can be read back |
| Turn on your second factor | A stolen password alone does not log in |
| Seal the secrets at rest | A copy of this disk then holds no readable key ([how](../admin/keys-and-recovery.md#secrets-at-rest)) |

## Where to go next

- A second copy off this machine: [copies (3-2-1)](../guide/plans.md#copies-3-2-1).
- More people, or your company's sign-in: [People, sign-in, tokens](../admin/people-and-sign-in.md).
- Protection against mistakes and intruders: [Safeguards](../admin/safeguards.md).
- Plans in git, deployed with Ansible: [Configuration as code](../admin/config-as-code.md).
