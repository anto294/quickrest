# Quick start

The least you need, if you have never used a backup program like this one: from nothing to a
backup you have got a file back from, in about a quarter of an hour. Words in bold are
those of the page. [First steps](first-steps.md) goes the same way and explains every choice.

## Four words

| Word | What it means |
|---|---|
| Storage | the place where backups go: a NAS, another server, a cloud, a disk |
| Plan | what to back up, in which storage, when, and how long to keep it |
| Snapshot | one backup: your files as they were at that moment |
| Key | the password the backups are encrypted with. Whoever loses it loses the backups |

## What you need

- A Linux machine with systemd where you can use `sudo`. (With Docker, start from
  [Install](install.md#container-docker-podman), then come back to step 2.)
- A place for the backups that is *not this machine*: a backup kept on the same disk is lost
  with the disk. Only to try, a folder of this machine will do.
- A password manager, or a printer, for the key.

> [!WARNING]
> QuickRest is a work in progress and comes with no warranty: keep another copy, made by other
> means, of what you cannot afford to lose.

## 1. Install it

```bash
curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
sudo sh get.sh
```

At the end it prints an address and a setup code: the next step needs both.

## 2. Open the page

1. Open the address in a browser on the same network. The browser warns you, because the
   machine made its certificate by itself: go on anyway.
2. Type the setup code, then choose a username and a long password.
3. Choose **Basic**: it shows the essentials, and keeps safe defaults for the rest.

## 3. Set the key

**Settings → Keys and recovery → Set the key.** Leave the field of the key empty, and QuickRest
makes a strong one; type your password again, as it is asked for whatever touches the keys. *Copy
the key into your password manager now*: it is shown once.

## 4. Say where the backups go

**Storages → Add a storage**, choose the kind, fill in the form, then **Save and test**. A
green dot means that it works; if it does not, the page says why. To Google Drive, OneDrive
and Dropbox you sign in with the browser, [step by step](../guide/cloud-drives.md).

Only to try: choose **Local folder**, with `/srv/quickrest/repositories`. To rely on it, choose a
place that does not break together with your files: another disk, a NAS, a cloud. When you make a
plan, the page says if the two are on the same disk.

## 5. Make a plan, and the first backup

**Plans → New plan → Home folders** (or, if your files are elsewhere, write their folders in
**What to back up**; one that QuickRest may not read yet comes with the command that lets it).
The page counts how much they are, and the rest starts from good defaults: **Save and back up
now** makes the first backup. From now on it runs by itself every night.

## 6. Save the recovery kit

**Settings → Keys and recovery → Show the recovery kit.** It is one sheet with everything needed
to read the backups if this machine is lost, and its file alone [brings everything
back](../admin/keys-and-recovery.md#bring-a-configuration-back) on a new one. **Download** or **Print** it,
keep it anywhere but on this machine alone, then press **I saved it**.

## 7. Get a file back

Do it now, while you do not need it. Open the plan, **Snapshots → Browse**, go down to a file
and press **Download**. If it opens, your backups work.

## That is all you need

Two more things are worth five minutes in the next days, both under **Settings**:

- **Notifications**: be told when a backup fails. One that nobody notices is worse than none.
- **My account → Second factor**: a stolen password alone then does not log in.

The rest can wait: the dashboard reminds you of what is missing.

## If something does not work

| What you see | What to do |
|---|---|
| The page does not open | From the same network as the machine? Is it running? `systemctl status quickrest` |
| The setup code is refused | Each start makes a new one: `sudo journalctl -u quickrest \| grep 'setup code'` |
| The storage has a red dot | The reason is beside it; [what each message means](../admin/troubleshooting.md) |
| A folder cannot be chosen, or is outside those allowed | Type the command that the page gives in a terminal of the machine: `sudo quickrest allow --restart` and the folder ([more](../reference/cli.md#allow-a-folder)) |
| A backup failed | **Activity**, then the line of the backup: its log says why |

## Where to go next

- [First steps](first-steps.md): the same road, with every choice explained.
- [Snapshots and restore](../guide/restore.md): putting back a folder, or finding a lost file.
- [Copies (3-2-1)](../guide/plans.md#copies-3-2-1): a second copy in another place.
