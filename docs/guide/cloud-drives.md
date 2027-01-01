# Google Drive and other cloud drives

How to put backups on Google Drive, from nothing to the green dot, and on the other services that you
sign in to with a browser. For every kind of storage see [Storages](storages.md).

You need nothing on your computer but a browser: no program to install, no command to type.

## Google Drive

Google wants to know which program asks for your Drive. So the first time you make an **access of your
own**, on one page of Google's. It takes a few minutes, it is free, and it is done once.

In QuickRest open **Storages → Add a storage → Google Drive**. The page has the steps, each with the
button that opens the right place:

![The form of a Google Drive storage, with its steps](../../img/screenshots/google-drive.png)

### 1. Make the access

Press **Open Google's page**. Use the Google account where the backups will go: only that account will be
able to use the access.

![Google's page, with Desktop app chosen as the application type](../../img/screenshots/google-access.png)

1. The first time, Google Cloud asks for your country and to accept its terms. It also offers a free
   trial: you do not need it, nor a card.
2. **Application type**: choose **Desktop app**. Leave the rest as it is, and "AI-powered agent" unticked.
3. Agree to the User Data Policy, and press **Continue**.
4. In the window that opens press **Download JSON**. Google shows the secret this once.

### 2. Choose the file

Back in QuickRest, press **Choose the file** and pick the one just downloaded. QuickRest reads the ID and
the secret from it.

The file holds a secret: do not send it to anybody. Once the storage works you can delete it: the
[recovery kit](../admin/keys-and-recovery.md#recovery-kit) has what is in it.

### 3. Turn on the Google Drive API

Press **Open the Google Drive API**, then **Enable** on Google's page. The button leads to the project that
Google made for your access.

### 4. Sign in

1. Press **Sign in to Google Drive**, then **Open Google Drive**.
2. Choose the same Google account. Google says what is asked: to see, edit, create and delete **only the
   files that you use with this app**. Press **Continue**.
3. **The page that comes after does not open**, and the browser says that it cannot reach it. That is as it
   should be: the address is what counts. Click on it at the top of the browser, copy it whole (it begins
   with `http://127.0.0.1:53682/`), and paste it in QuickRest.
4. Press **Finish**, then **Save and test**.

"Connected" means that it works. Now [make a plan](plans.md) on it.

A browser on the very machine where QuickRest runs needs no pasting: the page moves on by itself.

### Good to know

- **What QuickRest sees.** Only the files that it makes: your documents and photos in Drive stay out of its
  reach. It also means that it finds its files again only with the same access.
- **Where the files go.** In **My Drive**, in the folder that the plan says, such as
  `QuickRest/documents`. Do not move, rename or delete anything in it.
- **Room.** The 15 GB of a free account are shared with Gmail and Google Photos. What a
  [prune](schedules-and-retention.md) deletes leaves the room at once: it does not go through Drive's trash,
  where it would count for 30 days more (**use trash**, off).
- **Limits.** Google takes 750 GB a day from each account, and slows down many small files. A first backup
  that is large goes on over some days.
- **Two folders with one name.** Google allows them in the same place, and one may come to be twice when an answer of
  Google's is lost on the way. Then what is in one of the two cannot be found. QuickRest looks for them in its
  repositories before it uses them, and puts them together; the log of the operation says which they were. Leave them
  to it, and do not repair a repository for files that a restore does not find: update QuickRest, up to 0.3.17 it did
  not do it.
- **To withdraw the access**, remove it in your Google account, among the apps with access. The backups
  then stop, with "The service takes this sign-in no more". To give it back: **Edit** the storage, **Sign in
  again**, or `sudo quickrest change-storage Drive --sign-in`.

### The access that rclone shares

QuickRest reaches the clouds with [rclone](https://rclone.org), whose makers share an access of theirs with
everybody. With **The access that rclone shares** there is nothing to prepare: only the sign-in.

They are withdrawing it, and said that it would end during 2026. When it does the backups to Drive stop:
then make an access of your own, in **Edit**, and sign in again. The backups that are there stay, and go on. For this it asks for
the whole of your Drive, where an access of your own asks only for its files.

### Back up what is in your Drive

A plan can also [take its files from a storage](plans.md#a-folder-of-a-storage), and so back up your own files
in Drive somewhere else. For that it has to see them: turn on **Let it see the whole Drive** before you sign
in. Keep it off for a storage that only holds backups.

The whole of it is what you find in **My Drive**. What others share with you is not in it, unless you put a shortcut
to it there; nor is a shared drive, as companies have them. Each of those takes a storage of its own, with **shared with
me** on, or with the ID of the drive in **team drive**, among the advanced options.

## OneDrive

Nothing to prepare: a Microsoft account, and a browser.

1. Open **Storages → Add a storage → Microsoft OneDrive**. Press **Sign in to Microsoft OneDrive**, then
   **Open Microsoft OneDrive**.
2. Sign in, and approve. The program that asks is called **rclone**: it is what QuickRest reaches the clouds
   with. It asks for a folder of its own, and for nothing else of your OneDrive.
3. **The page that comes after does not open**, as it should be. Copy its whole address from the top of the
   browser (it begins with `http://localhost:53682/`), paste it in QuickRest, and press **Finish**.
4. Press **Save and test**. "Connected" means that it works. Now [make a plan](plans.md) on it.

Which drive it is, and which folder, QuickRest asks Microsoft by itself.

### What to know of it

- **What QuickRest sees.** Only a folder of its own, **Apps → rclone** (the first name follows the language of
  the account). Your documents and photos stay out of its reach, and out of that of whoever took its access.
- **Where the files go.** In that folder, under what the plan says: `Apps/rclone/QuickRest/documents`. Do not
  move, rename or delete anything in it.
- **Room.** What a [prune](schedules-and-retention.md) deletes leaves the room at once, without going through the
  recycle bin (**hard delete**, on).
- **It takes its time.** OneDrive needs some seconds for each step, so that even a small backup lasts about a minute,
  and Microsoft slows down who sends much at once. A first backup that is large may go on over some days.
- **To withdraw the access**, remove it in your Microsoft account, among the apps with access. The backups then
  stop, with "The service takes this sign-in no more"; so they do when it was not used for some months. To give it
  back: **Edit** the storage, **Sign in again**, with the same account. With another one, that does not open the
  folder of the backups, nothing is changed.

### Back up what is in your OneDrive

A plan can also [take its files from a storage](plans.md#a-folder-of-a-storage), and so back up your own files in
OneDrive somewhere else. For that it has to see them: turn on **Let it see the whole OneDrive** before you sign in.
It is chosen when the storage is made, and stays so, for the two begin from different folders. Leave it off for a
storage that only holds backups.

The whole of it is what you find in **My files**. What others share with you is in it only when you added a shortcut to
it there. rclone cannot read the **Personal Vault**, nor the notebooks of OneNote: each backup names them among what it
lacks, until their names, among the [patterns](plans.md#filters) of the plan, leave them out.

### An account of work or school

- When Microsoft says that an administrator has to approve, the company lets in only the programs that it knows. Ask
  them, or use an access that they make for you: its **client id**, **client secret** and **tenant** are among the
  advanced options.
- When QuickRest says that the account gives a program no folder of its own, turn on **Let it see the whole
  OneDrive**, and sign in again.
- **For the library of a SharePoint**, write its **drive id** among the advanced options before you sign in. `rclone
  config`, on any computer, shows it: choose the site and the library there. QuickRest asks then for every file that
  the account sees, as rclone does.

Only a personal account was tried so far. A report of one of work or school, that works or does not, is welcome.

## Dropbox, Box, pCloud and others

These need no access of your own: press **Sign in**, approve on the page of the service, and bring back the
address as above. The program that asks there is called **rclone**: it is what QuickRest reaches the clouds with.

Box, Citrix ShareFile, Dropbox, HiDrive, Huawei Drive, Infomaniak kDrive, pCloud, premiumize.me, put.io,
Yandex Disk.

None of these was tried with a real account so far. A report of one that works, or does not, is welcome.

**Jottacloud** signs in with a personal login token, made in its security settings: paste it in the form. What QuickRest
sees of it is its **Archive**. To back up what is in another part, as **Sync**, add one more storage, with `Jotta` as its
**device** and `Sync` as its **mountpoint**, among the advanced options.

## Zoho WorkDrive

It wants to know its region after the sign-in. For now it takes [rclone](https://rclone.org/downloads/) on a
computer with a browser:

1. Run `rclone config`, make a new remote of that kind, and answer its questions.
2. Run `rclone config show NAME`, with the name that you gave it.
3. Copy into QuickRest's form the `token` and the `region` that it shows.

## From the terminal

The same is done on a machine reached by SSH, with the browser of your own computer:

```bash
sudo quickrest add-storage Drive kind=drive --access client_secret.json
sudo quickrest add-storage OneDrive kind=onedrive --sign-in
sudo quickrest add-storage Dropbox kind=dropbox --sign-in
```

Each prints the address to open, and asks for the one that the browser ends on. See
[Sign in to a cloud drive](../reference/cli.md#sign-in-to-a-cloud-drive).

## When it does not work

| What it says | What to do |
|---|---|
| This is not the file of an access for a Desktop app | on Google's page the application type was another: make the access again, with **Desktop app** |
| The service does not know this access | the ID or the secret is not right: choose the file again |
| Google says `client_user_mismatch` | you signed in with another Google account: use the one that made the access |
| This is not the address to bring back | copy the address after you approved, when the page does not open. It has `code=` in it |
| The address was too old, or used already | an address works once, and for a few minutes: sign in again |
| Another sign-in is under way on this machine | another program, or another person, is signing in: try again in a minute |
| This account gives a program no folder of its own | turn on **Let it see the whole OneDrive**, and sign in again |
| This account does not open the folder where the backups of this storage are | sign in with the account that the storage was made with |
| Microsoft says that an administrator has to approve | see [An account of work or school](#an-account-of-work-or-school) |
| The Google Drive API is off | [turn it on](#3-turn-on-the-google-drive-api). Google takes some minutes to notice |
| The service takes this sign-in no more | the access was withdrawn, or it ended: **Edit** the storage, **Sign in again** |
