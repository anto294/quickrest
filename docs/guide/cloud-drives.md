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

The file holds a secret: do not send it to anybody. Once the storage works you can delete it.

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

## Dropbox, Box, pCloud and others

These need no access of your own: press **Sign in**, approve on the page of the service, and bring back the
address as above. The program that asks there is called **rclone**: it is what QuickRest reaches the clouds with.

Box, Citrix ShareFile, Dropbox, HiDrive, Huawei Drive, Infomaniak kDrive, pCloud, premiumize.me, put.io,
Yandex Disk.

Only Google Drive was tried with a real account so far. A report of one that works, or does not, is
welcome.

**Jottacloud** signs in with a personal login token, made in its security settings: paste it in the form.

## OneDrive and Zoho WorkDrive

These want to know more after the sign-in: which drive, which region. For now it takes
[rclone](https://rclone.org/downloads/) on a computer with a browser:

1. Run `rclone config`, make a new remote of that kind, and answer its questions.
2. Run `rclone config show NAME`, with the name that you gave it.
3. Copy into QuickRest's form what it shows: `token`, and for OneDrive `drive_id` and `drive_type` too.

## From the terminal

The same is done on a machine reached by SSH, with the browser of your own computer:

```bash
sudo quickrest add-storage Drive kind=drive --access client_secret.json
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
| The Google Drive API is off | [turn it on](#3-turn-on-the-google-drive-api). Google takes some minutes to notice |
| The service takes this sign-in no more | the access was withdrawn, or it ended: **Edit** the storage, **Sign in again** |
