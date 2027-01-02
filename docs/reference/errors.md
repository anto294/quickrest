# Error codes

Every error of QuickRest has a code, as QR-3003. It stays the same from one version to the next and in every
language, so you can search for it, and tell it to who helps you. It is there wherever an error is said: in the page,
in the terminal, in the notifications and in the logs.

- **In the page** press the code: it says what the error means and what to do, over whatever is open. The search
  (Ctrl+K) finds it too, by its number.
- **In a terminal** `quickrest explain QR-3003` says the same. It needs neither root nor the service.
- **In a program**: the HTTP API has the name of the error, as `storage_no_answer`, and its code
  ([how](api.md#conventions)). The names are here beside the codes.

Where the words of an error say all there is to say, as *Required*, the code is not shown.

The first digit is what it is about:

| Codes | About |
|---|---|
| QR-1… | [QuickRest itself](#quickrest-itself) |
| QR-2… | [People and signing in](#people-and-signing-in) |
| QR-3… | [Storages, and the way to them](#storages-and-the-way-to-them) |
| QR-4… | [Repositories, keys and maintenance](#repositories-keys-and-maintenance) |
| QR-5… | [Plans and backups](#plans-and-backups) |
| QR-6… | [Restores and downloads](#restores-and-downloads) |
| QR-9… | [What is written in a field](#what-is-written-in-a-field) |

<!-- the list, written by a test of src/errors.rs -->

## QuickRest itself

#### QR-1001

**Something went wrong.**

QuickRest has no words of its own for what went wrong. The log of the operation has what was said; where there is no operation, the service's log has it (Activity, Log, or quickrest log). If it does not come from your storage or your network, report it as a bug.

[Troubleshooting, Reporting a bug](../admin/troubleshooting.md#reporting-a-bug) · `unknown`

#### QR-1002

**Internal error.**

A fault of QuickRest's own, not of your storage. The service's log has a line about it: report it as a bug with that line, without passwords, keys and addresses.

[Troubleshooting, Reporting a bug](../admin/troubleshooting.md#reporting-a-bug) · `internal_error`

#### QR-1003

**The server cannot be reached.**

This browser gets no answer from QuickRest: the service is starting again, or the network on the way to it is down. The backups do not need the page, and the page goes on by itself once there is an answer.

[Troubleshooting, The page does not open](../admin/troubleshooting.md#the-page-does-not-open) · `network`

#### QR-1004

**The core does not answer.**

The page comes from one part of QuickRest, the gateway. The other one, the core, makes the backups, and does not answer now. It may be starting again: wait a minute. If it stays so, systemctl status quickrest and the service's log say why.

[Concepts, Two processes, one binary](../getting-started/concepts.md#two-processes-one-binary) · `core_unavailable`

#### QR-1005

**QuickRest is stopping.**

The service is being stopped, or started again as for an update. Try again in a moment. A backup that was under way is taken up again, when its plan says so.

[Plans, Runs and restarts](../guide/plans.md#runs-and-restarts) · `shutting_down`

#### QR-1006

**Took too long.**

The request, or its answer, took longer than QuickRest waits. Try again. If it happens each time the network is slow, or the machine has too much to do.

`timeout`

#### QR-1007

**Refused: the request did not come from this page.**

A change is taken only from QuickRest's own page. Open the page again. Behind a proxy, that one has to pass the Host header as it came. A program needs the header X-Requested-With, or an API token.

[Network and HTTPS, Behind a reverse proxy](../admin/network-and-https.md#behind-a-reverse-proxy) · `csrf`

#### QR-1008

**HTTPS is required.**

No password goes over a connection that is not encrypted, on this install (FORCE_HTTPS). Open the address with https:// before it. Behind a proxy, that one has to say that the browser came over HTTPS: X-Forwarded-Proto: https.

[Network and HTTPS, Behind a reverse proxy](../admin/network-and-https.md#behind-a-reverse-proxy) · `https_required`

#### QR-1009

**Forbidden.**

Only root may ask the service in this way. In a terminal: sudo quickrest, and then the command.

[Command line](cli.md) · `forbidden`

#### QR-1010

**Not found.**

What was asked for is not there any more: somebody removed it meanwhile, or it was in another page. Open the page again. For a program: no address of the API is this one.

[HTTP API, Routes](api.md#routes) · `not_found`

#### QR-1011

**Not allowed.**

A program asked this address for something that it does not do. The documentation says what each of them takes.

[HTTP API, Routes](api.md#routes) · `method_not_allowed`

#### QR-1012

**Bad request.**

The request is not one that QuickRest can read. In the page: open it again, for it may be older than the service. For a program: the documentation says how a request is made.

[HTTP API, Conventions](api.md#conventions) · `bad_request`

#### QR-1013

**The request is not valid JSON.**

The request should have had JSON in it, and has not. In the page: open it again, for it may be older than the service. For a program: the documentation says how a request is made.

[HTTP API, Conventions](api.md#conventions) · `invalid_json`

#### QR-1014

**The request is not valid.**

Something in the request is missing, or is not what is expected there. In the page: open it again, for it may be older than the service. For a program: the documentation says what each address takes.

[HTTP API, Conventions](api.md#conventions) · `invalid_document`

#### QR-1015

**The request is not valid.**

Something after the ? of the address is not what is expected there. In the page: open it again, for it may be older than the service. For a program: the documentation says what each address takes.

[HTTP API, Routes](api.md#routes) · `invalid_query`

#### QR-1016

**Too large.**

What was sent is larger than QuickRest takes at once. If a file was chosen, it may be the wrong one.

`too_large`

#### QR-1019

**The change could not be saved.**

Nothing was changed: QuickRest could not write its own files. The disk that holds its configuration (/var/lib/quickrest, or /config in a container) is full or read-only, as a rule. The service's log has what the system answered.

[Files and paths, In the configuration folder](files.md#in-the-configuration-folder) · `save_failed`

#### QR-1020

**The configuration cannot be read.**

config.json cannot be read, and nothing can be changed until it can. The service's log says what is wrong in it. Go back to a copy of the state, under Settings, Configuration, or mend the file by hand.

[Troubleshooting, At start: Settings → System says](../admin/troubleshooting.md#at-start-settings--system-says) · `config_broken`

#### QR-1021

**QuickRest cannot write its history, and starts nothing without it. Look at the free space of the disk its configuration is on.**

No operation starts where it cannot be written down that it ran. Free some room on the disk of /var/lib/quickrest, or make it writable again. The scheduled backups that were missed meanwhile then start by themselves, unless a plan says not to.

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `history_unwritable`

#### QR-1022

**A disk of this machine is full: the one where QuickRest keeps its working files. Free some room there: the log says which folder.**

It is not the storage that is full, but a disk of this machine on which QuickRest works: that of /var/lib/quickrest, of the local copy of a storage (STAGING_DIR) or of a file prepared for download (DOWNLOADS_DIR). The log says which.

[Files and paths, In the configuration folder](files.md#in-the-configuration-folder) · `machine_full`

#### QR-1023

**The file of configuration as code sets this: change it there, then reload QuickRest.**

The file that CONFIG_AS_CODE names decides this, and would undo a change made in the page. Change it in the file, then: sudo quickrest config apply

[Configuration as code, Turning it on](../admin/config-as-code.md#turning-it-on) · `managed_by_file`

#### QR-1024

**The configuration comes from … (CONFIG_AS_CODE): change that file, then quickrest config apply without a name.**

[Configuration as code, From the command line](../admin/config-as-code.md#from-the-command-line) · `declared_elsewhere`

#### QR-1025

**CONFIG_AS_CODE names no file to apply. To apply one once: quickrest config apply FILE**

[Configuration as code, From the command line](../admin/config-as-code.md#from-the-command-line) · `declared_unset`

#### QR-1027

**The copy of the state could not be made: nothing was changed.**

Before it replaces its state QuickRest copies the one of now, for you to be able to go back. Without that copy it changes nothing. Free some room on the disk of its configuration, and try again.

[Keys and recovery, Copies on this machine](../admin/keys-and-recovery.md#copies-on-this-machine) · `state_copy_failed`

#### QR-1028

**This is not a QuickRest state, or it is damaged.**

The file that was chosen is no export of QuickRest's state, or was cut short as it was copied. Choose another one.

[Keys and recovery, Export to a file, import from a file](../admin/keys-and-recovery.md#export-to-a-file-import-from-a-file) · `state_invalid`

#### QR-1030

**This copy is sealed with a key this start does not have.**

The copies are sealed with the key that SECRETS_KEY gave when they were made. Start QuickRest with that one to go back to this copy. An exported file has a passphrase of its own, and needs no such key.

[Keys and recovery, Change or undo](../admin/keys-and-recovery.md#change-or-undo) · `copy_sealed`

#### QR-1031

**This copy has no history.**

[Keys and recovery, Copies on this machine](../admin/keys-and-recovery.md#copies-on-this-machine) · `copy_has_no_history`

#### QR-1032

**The history of this copy cannot be read: nothing was changed. Restore the copy without its history.**

[Keys and recovery, Copies on this machine](../admin/keys-and-recovery.md#copies-on-this-machine) · `copy_history_invalid`

#### QR-1033

**The state of the copy is back, but its history could not be: see the log.**

The plans, the storages and the keys are those of the copy. What could not be brought back is the list of what ran, which no backup needs.

[Keys and recovery, Copies on this machine](../admin/keys-and-recovery.md#copies-on-this-machine) · `history_restore_failed`

#### QR-1035

**The configuration could not be saved in the repository.**

QuickRest keeps its configuration in the repositories too, for the day on which the machine is lost. That could not be written now. The log of the operation has what the storage answered; the next backup tries again.

[Keys and recovery, The configuration in the repositories](../admin/keys-and-recovery.md#the-configuration-in-the-repositories) · `config_backup_failed`

#### QR-1036

**There is no QuickRest configuration in this repository.**

The configuration is saved only in the repositories that the global key opens, and only since QuickRest wrote there. Try another repository, or a file that was exported.

[Keys and recovery, The configuration in the repositories](../admin/keys-and-recovery.md#the-configuration-in-the-repositories) · `config_backup_missing`

#### QR-1037

**The configuration in this repository cannot be read.**

What is saved in this repository is damaged, or a newer version of QuickRest made it. Another repository may have one too: try that one, or a file that was exported.

[Keys and recovery, Bring a configuration back](../admin/keys-and-recovery.md#bring-a-configuration-back) · `config_backup_invalid`

#### QR-1038

**This key does not open the configuration saved there, which only the global key opens. With the recovery key, or the own key of a repository, import that repository instead: Plans, Import a repository.**

[Plans, Import an existing repository](../guide/plans.md#import-an-existing-repository) · `config_key_wrong`

#### QR-1039

**This install already has plans.**

A configuration is brought back only where there is no plan yet, for it replaces all there is. On an install that has some, a file that was exported can be imported, under Settings, Configuration.

[Keys and recovery, Bring a configuration back](../admin/keys-and-recovery.md#bring-a-configuration-back) · `config_not_empty`

#### QR-1040

**This is not the file of a recovery kit, or a newer version of QuickRest made it.**

It is the .json file that was saved as the recovery kit, whose name begins with quickrest-recovery-kit. The printed sheet is no such file, nor is an exported state.

[Keys and recovery, Recovery kit](../admin/keys-and-recovery.md#recovery-kit) · `kit_invalid`

#### QR-1042

**No configuration could be read with this kit. If a login or a certificate changed after the kit was saved, add that storage as it is now, and try again. What was looked into:**

For each storage and each repository of the kit it is said why it could not be read. A wrong key in every one of them means that the global key was changed after the kit was saved: look for a newer kit.

[Keys and recovery, Bring a configuration back](../admin/keys-and-recovery.md#bring-a-configuration-back) · `kit_leads_nowhere`

#### QR-1043

**Every repository of this kit has a key of its own, and the configuration is saved only in those that the global key opens. Import each repository with its key instead: Plans, Import a repository.**

[Plans, Import an existing repository](../guide/plans.md#import-an-existing-repository) · `kit_without_config`

#### QR-1044

**No notification address is set.**

[Monitoring and notifications, Notifications](../guide/monitoring.md#notifications) · `notify_unset`

#### QR-1045

**The notification could not be sent.**

The log (Activity, Log, source Notifications) has what the service answered. A notification of an operation that could not be sent is tried again for a day.

[Troubleshooting, Notifications](../admin/troubleshooting.md#notifications) · `notify_failed`

#### QR-1046

**The service was given the message and did not say in time what came of it. It may have arrived all the same.**

[Monitoring and notifications, Notifications](../guide/monitoring.md#notifications) · `notify_unanswered`

#### QR-1047

**Notifications do not go to this machine itself (localhost, 127.0.0.1): write its address on the network, or its name.**

Nothing is sent to what listens only on the machine itself, for somebody could otherwise reach it through a notification. The address of the machine on the network, or its name, does.

[Troubleshooting, Notifications](../admin/troubleshooting.md#notifications) · `notify_address_forbidden`

#### QR-1048

**Telegram needs both the bot's token and the chat.**

[Monitoring and notifications, Notifications](../guide/monitoring.md#notifications) · `telegram_chat_missing`

#### QR-1049

**Checking for updates is off (UPDATE_CHECK=false).**

[Updates, Knowing a release is out](../admin/updates.md#knowing-a-release-is-out) · `update_check_off`

#### QR-1050

**Cannot reach the release server.**

QuickRest asks GitHub for the newest release, and got no answer: this machine has no way to the Internet, it needs a proxy to get out, or GitHub is down. The backups do not need it.

[Updates, Knowing a release is out](../admin/updates.md#knowing-a-release-is-out) · `update_check_failed`

#### QR-1052

**Updating from the page is off: set UPDATE_FROM_UI=true in /etc/quickrest/env.**

[Updates, From the page](../admin/updates.md#from-the-page) · `update_not_allowed`

#### QR-1053

**This install cannot be updated from the page: only one from the package repository can, with apt, dnf or pacman.**

An install made by the script, with Docker or from a downloaded package is updated in the way it was made. The documentation has the command for each.

[Updates, Installing it](../admin/updates.md#installing-it) · `update_not_here`

#### QR-1056

**Cannot start the update: see the log (the package's quickrest-update.path must be enabled).**

The page only asks for an update: a unit of systemd makes it. Turn that one on, and try again: sudo systemctl enable --now quickrest-update.path

[Updates, From the page](../admin/updates.md#from-the-page) · `update_cannot_start`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-1017 | Changed elsewhere since this page read it: nothing was saved, so that the other change is not lost. Open it again to see it as it is now. | `changed_elsewhere` |
| QR-1018 | Wait until no operation is queued or running, or stop it in Activity. | `operations_running` |
| QR-1026 | The state of QuickRest is being replaced: try again in a moment. | `state_changing` |
| QR-1029 | This copy no longer exists. | `copy_unknown` |
| QR-1034 | This passphrase does not open the file. | `passphrase_wrong` |
| QR-1041 | The recovery kit changed since it was shown: show it again. | `kit_changed` |
| QR-1051 | There is no newer release. | `update_none` |
| QR-1054 | An update is already running. | `update_running` |
| QR-1055 | A restore is under way, and the update would stop it halfway: update once it has ended. | `update_restore` |
| QR-1057 | Choose between 1 and 500 operations. | `ids_invalid` |
| QR-1058 | The number of days is not valid. | `days_invalid` |
| QR-1059 | Type the confirmation phrase exactly. | `confirm_phrase` |

## People and signing in

#### QR-2001

**Log in again.**

[People, sign-in, tokens, Sessions and login limits](../admin/people-and-sign-in.md#sessions-and-login-limits) · `unauthorized`

#### QR-2002

**Wrong username or password.**

[People, sign-in, tokens, Locked out?](../admin/people-and-sign-in.md#locked-out) · `wrong_credentials`

#### QR-2004

**Wrong code.**

A one-time code is good for half a minute, and only while the clock of the phone and that of the server agree: look at both (timedatectl on the server). A recovery code works without a clock.

[People, sign-in, tokens, Second factor (TOTP)](../admin/people-and-sign-in.md#second-factor-totp) · `wrong_code`

#### QR-2005

**Too many wrong codes for this account: its one-time codes are refused for a while. A recovery code still works.**

After 5 wrong codes in a row those of this account are refused for a while, so that nobody can guess one. If you did not type them, somebody knows the password: change it.

[People, sign-in, tokens, Locked out?](../admin/people-and-sign-in.md#locked-out) · `code_locked`

#### QR-2006

**Too many attempts: wait a few minutes.**

There were 10 wrong passwords from this address within 15 minutes, or very many logins at once. Wait, or log in from another address. Behind a proxy that is not named in WEBUI_TRUSTED_PROXIES everybody has the same one. A program does better with an API token.

[People, sign-in, tokens, Sessions and login limits](../admin/people-and-sign-in.md#sessions-and-login-limits) · `too_many_attempts`

#### QR-2007

**Passwords do not log in here: use single sign-on.**

Only the provider of single sign-on logs people in, here. If that one fails, who runs the machine can let passwords in again: WEBUI_LOCAL_LOGIN=true in the environment of the service.

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `local_login_off`

#### QR-2008

**This account is not kept here: change it where it comes from.**

You came in by single sign-on: the password and the second factor of this account are the provider's, and are changed there.

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `account_elsewhere`

#### QR-2009

**Set by the environment.**

The environment of the service sets it (WEBUI_USERNAME, WEBUI_PASSWORD): who runs the machine changes it there, and starts the service again.

[People, sign-in, tokens, The main account](../admin/people-and-sign-in.md#the-main-account) · `auth_from_env`

#### QR-2010

**The setup is not done.**

[First steps, 1. Open the page and create the main account](../getting-started/first-steps.md#1-open-the-page-and-create-the-main-account) · `setup_required`

#### QR-2011

**The setup is already done.**

[People, sign-in, tokens, Locked out?](../admin/people-and-sign-in.md#locked-out) · `already_set_up`

#### QR-2012

**Wrong setup code.**

The code is in the service's log, on the line that begins with FIRST SETUP, and there is a new one at each start. To see it: sudo journalctl -u quickrest, or docker logs quickrest

[Troubleshooting, Logging in](../admin/troubleshooting.md#logging-in) · `wrong_setup_code`

#### QR-2013

**Your roles do not allow this.**

What a person or a token may do is decided by its roles, which an admin gives. An operator runs backups and checks, a restorer restores, an admin changes the configuration too.

[People, sign-in, tokens, Roles](../admin/people-and-sign-in.md#roles) · `role_forbidden`

#### QR-2016

**Sign in again to confirm it is you.**

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `reauth_sso`

#### QR-2017

**This needs a person: an API token cannot do it.**

[People, sign-in, tokens, API tokens](../admin/people-and-sign-in.md#api-tokens) · `reauth_impossible`

#### QR-2022

**Too many people: remove some first.**

[Limits and defaults, People, sessions, tokens](limits.md#people-sessions-tokens) · `too_many_users`

#### QR-2023

**users.json cannot be read: fix or remove it by hand.**

web/users.json, in the folder of the configuration, has the people beside the main account. Put back a copy of it, or take it away and make them again; either holds once QuickRest was started again. The main account logs in meanwhile.

[Files and paths, In the configuration folder](files.md#in-the-configuration-folder) · `users_file_broken`

#### QR-2024

**This token is kept to other plans.**

Who made this token kept it to some plans, and this is not one of them, or is about more than one plan. Make another token for it.

[People, sign-in, tokens, API tokens](../admin/people-and-sign-in.md#api-tokens) · `token_out_of_scope`

#### QR-2025

**Too many tokens: revoke some first.**

[Limits and defaults, People, sessions, tokens](limits.md#people-sessions-tokens) · `too_many_tokens`

#### QR-2026

**tokens.json cannot be read: fix or remove it by hand.**

web/tokens.json, in the folder of the configuration, has the API tokens: none works while it cannot be read. Put back a copy of it, or take it away and make them again; either holds once QuickRest was started again.

[Files and paths, In the configuration folder](files.md#in-the-configuration-folder) · `tokens_file_broken`

#### QR-2027

**Set by FOUR_EYES in the environment: change it there.**

[Safeguards, Four-eyes approval](../admin/safeguards.md#four-eyes-approval) · `four_eyes_from_env`

#### QR-2028

**Four-eyes approval needs two admins: this would leave one.**

[Safeguards, Rules](../admin/safeguards.md#rules) · `four_eyes_last_admin`

#### QR-2029

**Four-eyes approval needs two admins at least.**

[Safeguards, Rules](../admin/safeguards.md#rules) · `four_eyes_one_admin`

#### QR-2030

**Waiting for another admin's approval.**

With four-eyes approval on, what may take backups away needs a second admin. They find it in Approvals, and are told of it. Once one of them has approved, who asked can do it, once and within an hour.

[Safeguards, How it goes](../admin/safeguards.md#how-it-goes) · `approval_pending`

#### QR-2031

**Another admin must approve it, not who asked.**

[Safeguards, Rules](../admin/safeguards.md#rules) · `approval_own`

#### QR-2034

**The request ended: not approved within 24 hours, or not run within an hour of its approval.**

[Safeguards, How it goes](../admin/safeguards.md#how-it-goes) · `approval_expired`

#### QR-2035

**The approval was already used.**

[Safeguards, How it goes](../admin/safeguards.md#how-it-goes) · `approval_used`

#### QR-2037

**The request is gone (QuickRest restarted): do it again.**

[Safeguards, How it goes](../admin/safeguards.md#how-it-goes) · `approval_lost`

#### QR-2040

**The provider cannot be reached: try again, or log in with the password.**

QuickRest asks the provider for its keys and its addresses, and got no answer. Is it on, and does this machine find it by the name in the settings? A certificate of your own authority has to be given there too. The service's log has the rest.

[People, sign-in, tokens, In QuickRest](../admin/people-and-sign-in.md#in-quickrest) · `sso_unavailable`

#### QR-2041

**The provider cannot be reached: try again in a moment. If it stays so, whoever runs this machine can let passwords log in again, with WEBUI_LOCAL_LOGIN=true.**

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `sso_unavailable_only`

#### QR-2042

**The provider's answer could not be checked: the log says why.**

What came back from the provider did not pass the checks. The issuer may not be written as the provider writes it, the client secret may have been changed there, or one of the two clocks is wrong.

[People, sign-in, tokens, In QuickRest](../admin/people-and-sign-in.md#in-quickrest) · `sso_failed`

#### QR-2045

**You signed in, but no rule gives you a role here: ask an admin.**

An admin adds a rule for your group, your name or your email, under Settings, Sign-in and tokens. Then log in again.

[People, sign-in, tokens, Rules](../admin/people-and-sign-in.md#rules) · `sso_no_role`

#### QR-2047

**With these rules you would not be an admin any more when you log in through the provider. With passwords off there would be no other way in.**

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `sso_no_admin`

#### QR-2048

**Nobody has logged in through the provider with these settings yet. Let passwords log in too, log in through the provider, then turn passwords off.**

[People, sign-in, tokens, Passwords and single sign-on together](../admin/people-and-sign-in.md#passwords-and-single-sign-on-together) · `sso_untested`

#### QR-2049

**Single sign-on is set by the environment: change it there.**

[People, sign-in, tokens, From the environment](../admin/people-and-sign-in.md#from-the-environment) · `sso_from_env`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-2003 | Wrong password. | `wrong_password` |
| QR-2014 | Enter the password. | `reauth_required` |
| QR-2015 | Wrong password or code. | `reauth_wrong` |
| QR-2018 | The second factor is off. | `totp_off` |
| QR-2019 | Already on. | `totp_already_on` |
| QR-2020 | Start again. | `totp_expired` |
| QR-2021 | That name is taken. | `user_exists` |
| QR-2032 | Denied by …: … | `approval_denied` |
| QR-2033 | This request was already decided. | `approval_decided` |
| QR-2036 | The request was withdrawn. | `approval_withdrawn` |
| QR-2038 | Too many requests wait for an approval: withdraw some first. | `too_many_approvals` |
| QR-2039 | Single sign-on is off. | `sso_off` |
| QR-2043 | The sign-in was cancelled at the provider. | `sso_cancelled` |
| QR-2044 | The sign-in took too long, or was started elsewhere: try again. | `sso_expired` |
| QR-2046 | You signed in again as another person: sign in as yourself. | `sso_other_person` |
| QR-2050 | The issuer must be an https address. | `sso_issuer_invalid` |
| QR-2051 | Write the client ID. | `sso_client_invalid` |
| QR-2052 | The client secret is not valid. | `sso_secret_invalid` |
| QR-2053 | The redirect URL must end with /login/oidc/callback. | `sso_redirect_invalid` |
| QR-2054 | The scopes must include openid. | `sso_scopes_invalid` |
| QR-2055 | A claim name may hold letters, digits and _ : . / - only. | `sso_claim_invalid` |
| QR-2056 | Every rule needs a group or a person, and roles; at least one rule. | `sso_rules_invalid` |
| QR-2057 | Write a name for the button (up to 64 characters). | `sso_name_invalid` |
| QR-2058 | The certificate is not a PEM certificate. | `sso_ca_invalid` |
| QR-2059 | Not a valid username. | `invalid_username` |
| QR-2060 | The passwords differ. | `password_mismatch` |
| QR-2061 | A password has between … and … characters. | `password_too_short` |
| QR-2062 | Choose at least one role. | `roles_invalid` |
| QR-2063 | Say what the token is for, in up to 64 characters. | `token_name_invalid` |
| QR-2064 | A token lives 1 to 3650 days, or never ends. | `token_days_invalid` |
| QR-2065 | Choose at least one plan. | `token_plans_invalid` |

## Storages, and the way to them

#### QR-3001

**The name … is not known: check how it is written, and the DNS.**

No address was found for this name. Is it written as the server has it, and does the DNS of this machine know it? The IP address of the server works without a DNS.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `storage_host_unknown`

#### QR-3002

**The server refuses the connection at …: nothing listens on that port, or a firewall refuses it.**

The machine is there, but not what should answer on that port. Is the service started there, and is it the right port? A firewall may refuse it too.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `storage_refused`

#### QR-3003

**The server does not answer at …: it may be off, or something on the way drops the connection.**

Nothing came back in 20 seconds. Is the server on, and can this machine reach it? A firewall on the way, which drops what it does not let through, looks the same. A machine that sleeps can be woken before each backup: Wake-on-LAN, in the storage.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `storage_no_answer`

#### QR-3004

**The server does not answer.**

Is the server on, and can this machine reach it? Test the storage: the test says more of what is wrong.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `storage_unreachable`

#### QR-3005

**The server refused the login.**

The user, the password or the key that the storage has is not right, or was changed on the server. Edit the storage, write the new one and test it. A backup that waits for its next try is then made at once.

[Storages, Changing a saved password](../guide/storages.md#changing-a-saved-password) · `storage_auth`

#### QR-3006

**The storage is full: nothing more can be written there.**

What is in it can be restored. To back up there again, free some room in it, or keep fewer snapshots and prune. With not a byte left, free a little from outside first: a prune has to write its lock there.

[Snapshots and restore, When the storage is full, or read-only](../guide/restore.md#when-the-storage-is-full-or-read-only) · `storage_full`

#### QR-3007

**The storage is read-only: nothing can be written there.**

What is in it can be restored. A disk or a share may be mounted so; and the system makes a disk read-only when it finds errors on it (dmesg says it): restore what you need first, then look at the disk.

[Snapshots and restore, When the storage is full, or read-only](../guide/restore.md#when-the-storage-is-full-or-read-only) · `storage_read_only`

#### QR-3008

**The folder does not exist.**

Is its disk, or its share, mounted? A folder of this machine has to be there, or the one that it is to be in. In a container, it has to be mounted into the container.

[Storages, Add a storage](../guide/storages.md#add-a-storage) · `storage_missing`

#### QR-3009

**The storage does not show this login what is at its top. So it is with a key made for one bucket, or a login kept to one folder, and either works all the same: make the plan there, with that bucket or folder written first (my-bucket/documents), and its test says whether the login is good.**

[Storages, A key for one bucket](../guide/storages.md#a-key-for-one-bucket) · `storage_not_shown`

#### QR-3010

**The storage is append-only: nothing is deleted from here.**

It is meant to be so: who takes this machine cannot delete the backups. Old ones go with Maintenance with a login, on the page of the plan, or with a prune made on the server.

[Safeguards, Append-only storages](../admin/safeguards.md#append-only-storages) · `storage_append_only`

#### QR-3012

**The test took too long.**

The server is there, and what was asked of it goes wrong again and again. What it said last is between brackets, or in the service's log.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `test_timeout`

#### QR-3013

**There is no bucket named …, and none could be made. On this storage the first folder is the bucket, which has to be there already: write it first, as in my-bucket/documents.**

[Storages, Buckets and shares: the first folder](../guide/storages.md#buckets-and-shares-the-first-folder) · `bucket_missing`

#### QR-3014

**There is no container named …, and none could be made. On this storage the first folder is the container, which has to be there already: write it first, as in my-container/documents.**

[Storages, Buckets and shares: the first folder](../guide/storages.md#buckets-and-shares-the-first-folder) · `container_missing`

#### QR-3015

**The server has no share named …. On this storage the first folder is one of the shares of the server: write it first, as in backup/documents.**

[Storages, Buckets and shares: the first folder](../guide/storages.md#buckets-and-shares-the-first-folder) · `share_missing`

#### QR-3016

**The secure connection to the server failed.**

The server answered, but no encrypted connection came of it. Is that the port for HTTPS, and not the one for plain HTTP? A very old server may know only encryption that is not safe any more.

[Storages, Certificates](../guide/storages.md#certificates) · `tls_failed`

#### QR-3017

**The server's certificate is not trusted, or not for this name: add it under Certificate.**

The server shows a certificate that it signed itself, or your own authority did, or that is for another name, or is out of date. For the first two, open the storage and take it from the server, under Certificate. Compare its fingerprint with the one on the server.

[Storages, Certificates](../guide/storages.md#certificates) · `cert_untrusted`

#### QR-3018

**This is not a certificate (PEM or DER).**

[Storages, Certificates](../guide/storages.md#certificates) · `cert_invalid`

#### QR-3024

**The server's host key is not trusted yet. Open the storage and, under Server's host key, get it from the server.**

An SFTP storage keeps the key of its server, for no other machine to take its place. When you get it, compare its fingerprint with the one that the server itself shows.

[Storages, SFTP: the server's host key](../guide/storages.md#sftp-the-servers-host-key) · `host_key_unknown`

#### QR-3025

**The server shows another host key than the one kept. If the server was reinstalled or its keys were changed, open the storage, remove the key and get it from the server again, comparing the fingerprint. If not, someone may be standing in its place.**

[Storages, SFTP: the server's host key](../guide/storages.md#sftp-the-servers-host-key) · `host_key_changed`

#### QR-3026

**The server showed no key QuickRest can keep (ed25519, ECDSA or RSA, over curve25519). Paste its key instead.**

[Storages, SFTP: the server's host key](../guide/storages.md#sftp-the-servers-host-key) · `host_key_none`

#### QR-3027

**What answers there is not an SSH server: check the address and the port.**

[Storages, SFTP: the server's host key](../guide/storages.md#sftp-the-servers-host-key) · `host_key_not_ssh`

#### QR-3030

**The proxy does not answer at …, and nothing is reached through it. HTTPS_PROXY, HTTP_PROXY and NO_PROXY in the environment of the service say which proxy is used, and for what.**

It is the proxy that failed, not the storage. A server of your own network has to be in NO_PROXY: the proxy is asked for it otherwise.

[Network and HTTPS, Getting out through a proxy](../admin/network-and-https.md#getting-out-through-a-proxy) · `proxy_unreachable`

#### QR-3031

**The proxy at … does not connect to this server. Whoever runs the proxy may allow it, or NO_PROXY in the environment of the service may name the server, to reach it straight.**

It is the proxy that failed, not the storage. A server of your own network has to be in NO_PROXY: the proxy is asked for it otherwise.

[Network and HTTPS, Getting out through a proxy](../admin/network-and-https.md#getting-out-through-a-proxy) · `proxy_refused`

#### QR-3032

**The proxy at … asks for a login, or refuses the one it was given: it goes in the proxy's address, http://user:password@proxy:3128, in the environment of the service.**

It is the proxy that failed, not the storage. Start the service again after its environment was changed.

[Network and HTTPS, Getting out through a proxy](../admin/network-and-https.md#getting-out-through-a-proxy) · `proxy_login`

#### QR-3033

**The server deletes files: start it with --append-only, or turn Append-only off.**

[Storages, Append-only storages (ransomware protection)](../guide/storages.md#append-only-storages-ransomware-protection) · `append_only_refuted`

#### QR-3034

**The server refuses deletions: turn on Append-only, so no retention fails.**

[Storages, Append-only storages (ransomware protection)](../guide/storages.md#append-only-storages-ransomware-protection) · `append_only_unmarked`

#### QR-3035

**The server did not say whether it deletes files.**

QuickRest asks a REST server whether it would delete a file that is not there. This one answered neither yes nor no: something in front of it, as a proxy, may have answered in its place.

[Storages, Append-only storages (ransomware protection)](../guide/storages.md#append-only-storages-ransomware-protection) · `append_only_unknown`

#### QR-3036

**Only a server can refuse deletions: not a folder of this machine.**

[Storages, Append-only storages (ransomware protection)](../guide/storages.md#append-only-storages-ransomware-protection) · `append_only_not_here`

#### QR-3037

**Its disk is not plugged in.**

Plug it in. With Back up when it is plugged in the plan runs then by itself. If it is plugged in, it may have been formatted since: it is known by its UUID, which is another one then.

[Storages, USB disks](../guide/storages.md#usb-disks) · `disk_absent`

#### QR-3038

**Its disk is plugged in but not mounted at the storage's folder: nothing is written there. Add the line of /etc/fstab shown on the storage, then plug the disk in again.**

[Storages, USB disks](../guide/storages.md#usb-disks) · `disk_not_mounted`

#### QR-3039

**Its disk was unplugged in the middle, and did not come back in time: plug it in, and run it again.**

What was written until then is not lost: the next backup goes on from there. Wait for the page to say that the disk can be unplugged.

[Storages, USB disks](../guide/storages.md#usb-disks) · `disk_unplugged`

#### QR-3040

**This disk is mounted at …, and a storage's folder is where its disk is mounted, not a folder inside it. Use … here; each plan then has its own path on the storage.**

[Storages, USB disks](../guide/storages.md#usb-disks) · `disk_folder_inside`

#### QR-3044

**Rclone failed.**

rclone carries what goes to this storage, and ended with an error that QuickRest has no other words for. The log of the operation has what it said, and the extended log what came before. It is the answer of the storage itself, as a rule.

[Monitoring and notifications, The extended log](../guide/monitoring.md#the-extended-log) · `rclone_failed`

#### QR-3045

**Rclone took too long.**

rclone did not answer in time: the storage is slow, or does not answer. Test the storage.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `rclone_timeout`

#### QR-3046

**Rclone is not installed.**

restic and rclone are both in QuickRest's engine, quickrest-engine, which is not where it should be, or may not be run. Install QuickRest again over what is there: the configuration stays.

[Command line, The engine](cli.md#the-engine) · `rclone_missing`

#### QR-3049

**The service takes this sign-in no more: it was withdrawn, or it ended. Change the storage, and sign in again.**

A password that was changed, an access that was taken away in the account, or a long time without use end a sign-in. In the storage, under Edit: Sign in again.

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_again`

#### QR-3051

**Another sign-in is under way on this machine: try again in a minute.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_busy`

#### QR-3054

**The access was not approved on the page of the service.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_refused`

#### QR-3055

**This is not the address to bring back: it begins with …, and has "code=" in it. Copy it from the top of the browser once you approved.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_address`

#### QR-3057

**The address was too old, or used already: sign in again.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_code`

#### QR-3058

**The service does not know this access: check its ID and its secret, or choose its file again.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_client`

#### QR-3060

**This service does not sign in from the page.**

[Google Drive and other cloud drives, From the terminal](../guide/cloud-drives.md#from-the-terminal) · `sign_in_elsewhere`

#### QR-3061

**The sign-in did not work.**

The service's log has what the cloud answered. Begin again: an address is good once, and for a few minutes.

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `sign_in_failed`

#### QR-3062

**The Google Drive API is off in the project of your access: turn it on, and test again in a few minutes.**

[Google Drive and other cloud drives, 3. Turn on the Google Drive API](../guide/cloud-drives.md#3-turn-on-the-google-drive-api) · `drive_api_off`

#### QR-3063

**This account gives a program no folder of its own. Let it see the whole OneDrive, and sign in again.**

[Google Drive and other cloud drives, What to know of it](../guide/cloud-drives.md#what-to-know-of-it) · `onedrive_no_folder`

#### QR-3064

**This account does not open the folder where the backups of this storage are. Sign in with the account of before.**

[Google Drive and other cloud drives, When it does not work](../guide/cloud-drives.md#when-it-does-not-work) · `onedrive_other`

#### QR-3065

**The server changed: type this again, or remove it. What was saved for the other server is not sent to this one.**

[Storages, Changing a saved password](../guide/storages.md#changing-a-saved-password) · `secret_server_changed`

#### QR-3070

**REPO_ROOTS is not set.**

Who runs the machine says in which folders of it repositories may be: REPO_ROOTS, in the environment of the service. To add one: sudo quickrest allow --restart --storage FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `repo_roots_unset`

#### QR-3071

**Outside REPO_ROOTS.**

Who runs the machine says in which folders of it repositories may be: REPO_ROOTS, in the environment of the service. To add this one: sudo quickrest allow --restart --storage FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `repo_outside_roots`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-3011 | Plans use this storage. | `storage_in_use` |
| QR-3019 | This is a private key: only the certificate goes here, the key stays on the server. | `cert_key` |
| QR-3020 | A certificate is for an https address. | `cert_needs_https` |
| QR-3021 | A local folder has no certificate. | `cert_not_here` |
| QR-3022 | Too long for certificates. | `cert_too_long` |
| QR-3023 | At most 10 certificates. | `cert_too_many` |
| QR-3028 | This is not a host key: a line holds the type (ssh-ed25519, ecdsa-sha2-nistp256, ssh-rsa) and the key in base64. Certificates and @cert-authority lines are not taken. | `host_key_invalid` |
| QR-3029 | Too many host keys: 16 at most. | `host_key_too_many` |
| QR-3041 | A UUID of a filesystem, for a local folder only. | `disk_uuid_invalid` |
| QR-3042 | A REST server's folders cannot be listed. | `browse_unsupported` |
| QR-3043 | This folder holds too many entries to list. | `browse_too_large` |
| QR-3047 | The service refused the login token: make a new one and try again. | `login_failed` |
| QR-3048 | This is not a login token: copy it whole, as the service shows it. | `login_token_invalid` |
| QR-3050 | Finish the sign-in first. | `sign_in_waiting` |
| QR-3052 | Nobody finished the sign-in in time: begin again. | `sign_in_late` |
| QR-3053 | This sign-in is over: begin again. | `sign_in_over` |
| QR-3056 | This address is of another sign-in: open the page of the service from here, and approve again. | `sign_in_other` |
| QR-3059 | The access was changed after the sign-in: sign in again. | `sign_in_changed` |
| QR-3066 | Choose a storage. | `storage_unknown` |
| QR-3067 | Add a storage first (Storages). | `storage_none` |
| QR-3068 | Not an option of this type. | `option_not_allowed` |
| QR-3069 | This address is not valid. | `location_invalid` |

## Repositories, keys and maintenance

#### QR-4001

**There is no repository at this address.**

Is its disk, or its share, mounted? Mount it, and test the plan again. Where the storage is lost, a copy can take the place of the repository. To create it again makes an empty one: its old snapshots do not come back.

[Troubleshooting, A storage that is lost](../admin/troubleshooting.md#a-storage-that-is-lost) · `repo_missing`

#### QR-4002

**The repository is locked by another run, or by one that did not end. Once nothing else runs on it, Unlock on the plan's page (Repositories) removes the lock.**

After a power cut, or a restic that was killed, its lock stays. The next operation takes it away by itself once it is 30 minutes old. To go on sooner, and only when nothing else runs on the repository, on this machine or on another: Unlock, or sudo quickrest unlock PLAN

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `repo_locked`

#### QR-4003

**Wrong encryption key.**

The key was changed outside of QuickRest, or another repository is in this place now. On the page of the plan, under Repositories, Change the key opens it with its recovery key, when it has one, and gives it a new key.

[Keys and recovery, While a key changes, and after](../admin/keys-and-recovery.md#while-a-key-changes-and-after) · `repo_wrong_password`

#### QR-4004

**The check found errors in the repository: some of the backups may not be restorable.**

Check it again first: a disk with a loose cable, or a server that was starting again, may look the same. If the errors stay, look at the disk before anything else is written there, then mend it step by step, as the documentation says.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `repo_damaged`

#### QR-4005

**The repository is busy with an operation that needs it alone (a prune, a deletion, a console command): try again when it ends, in Activity.**

[Schedules and retention, How runs share the machine](../guide/schedules-and-retention.md#how-runs-share-the-machine) · `repo_busy`

#### QR-4006

**Another operation is using the repository, and this one needs it alone. Try again when it ends: Activity shows it.**

[Schedules and retention, How runs share the machine](../guide/schedules-and-retention.md#how-runs-share-the-machine) · `repo_not_free`

#### QR-4007

**The repository could not be created.**

The log has what the storage answered: a folder in which the login may not write, or a bucket that is not there, as a rule. Test the storage.

[Storages, Test it: the green dot](../guide/storages.md#test-it-the-green-dot) · `repo_init_failed`

#### QR-4013

**Restic failed.**

restic ended with an error that QuickRest has no other words for. The log of the operation has what it said, and the extended log what came before.

[Monitoring and notifications, The extended log](../guide/monitoring.md#the-extended-log) · `restic_failed`

#### QR-4014

**Restic gave an answer that cannot be read.**

What restic said was cut short, or is not in the form that QuickRest knows. Try again. If it happens each time, report it as a bug, with the log of the operation.

[Troubleshooting, Reporting a bug](../admin/troubleshooting.md#reporting-a-bug) · `restic_bad_output`

#### QR-4015

**Restic is not installed.**

restic and rclone are both in QuickRest's engine, quickrest-engine, which is not where it should be, or may not be run. Install QuickRest again over what is there: the configuration stays.

[Command line, The engine](cli.md#the-engine) · `restic_missing`

#### QR-4016

**The storage did not let the check look at all of the repository. That says nothing against the backups: nothing wrong was found in what could be read. See why it did not answer, then check again, and do not repair the repository for this.**

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `check_incomplete`

#### QR-4017

**The check found no error, and no snapshot: backups were made in this repository, and the storage shows none of them. Nothing can be restored from it now. Look at the storage, and at who may read the folder "snapshots" of the repository.**

The folder of the snapshots was moved, or the login may not read it any more: many storages say then that there is nothing. Put that right in the storage, and check again. The backups are there as they were.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `check_no_snapshot`

#### QR-4018

**The storage shows no snapshot in this repository, and a prune would delete all that is in it: nothing was deleted. If there should be some, look at the storage, and at who may read its folder "snapshots". If there are none any more, delete the repository's folder there to free its room.**

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `prune_no_snapshot`

#### QR-4019

**Stopped before it deleted anything: the storage does not show it every snapshot that there is, and the data of the others would have gone. Look at the storage, then prune again.**

Some storages show a new file only after a while, as a cloud drive, or a server that looks into each file for viruses first. Wait for some minutes, and prune again. If it is so each time, give the prune an hour well after that of the backup. If the snapshot was deleted with restic itself, or the storage was brought back to an earlier day, make a backup first: the prune goes by that one then.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `prune_unseen`

#### QR-4020

**The restore test failed.**

The test reads some files of the newest snapshot back, and one of them could not be read. The log says which, and why. Test it again; if that fails too, check the repository.

[Snapshots and restore, Restore tests](../guide/restore.md#restore-tests) · `restore_test_failed`

#### QR-4021

**A file read back differs from its unchanged source.**

The test compares what comes back with the file on this machine, when that one has not changed since. They are not the same: the storage, or a disk or the memory of this machine, gives back something else than what was written. Check the repository, and look at the health of both.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `restore_mismatch`

#### QR-4022

**Nothing was tested: the newest snapshot has no file to read back.**

[Snapshots and restore, Restore tests](../guide/restore.md#restore-tests) · `restore_test_empty`

#### QR-4024

**The retention failed.**

The backup itself is there, and no old snapshot was removed. The log says why. The next backup applies the retention again.

[Schedules and retention, Retention](../guide/schedules-and-retention.md#retention) · `forget_failed`

#### QR-4025

**The last backup lacks something that older ones may have, so nothing is removed: its reason says what. Put it right, or take it out of the plan, and back up again.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `retention_waits`

#### QR-4028

**The newest snapshot is dated later than now, so none was removed: the retention would keep that one, and remove each new backup. Is the clock of this machine right? If it is, it was not when that snapshot was made: delete that one.**

Look at the clock with timedatectl. Once it is right, delete the snapshots that are dated later than now: until then each new backup would be older than they are, and the first to go.

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `clock_wrong`

#### QR-4032

**A pinned snapshot is not deleted: unpin it first.**

[Snapshots and restore, Pin a snapshot](../guide/restore.md#pin-a-snapshot) · `snapshot_pinned`

#### QR-4033

**Snapshots are protected (PROTECT_SNAPSHOTS).**

No snapshot is ever deleted while PROTECT_SNAPSHOTS is on. Only who runs the machine can turn it off, in the environment of the service.

[Safeguards, PROTECT_SNAPSHOTS](../admin/safeguards.md#protect_snapshots) · `snapshots_protected`

#### QR-4035

**Deletions wait: delete the snapshots from their list, not the console.**

[Safeguards, Delayed deletions](../admin/safeguards.md#delayed-deletions) · `deletions_delayed`

#### QR-4036

**Too many deletions wait already.**

[Safeguards, Delayed deletions](../admin/safeguards.md#delayed-deletions) · `deletions_full`

#### QR-4040

**A copy to a replica failed.**

The backup itself is in the repository. The log says what went wrong with the copy; the next backup copies there what it lacks.

[Plans, Copies (3-2-1)](../guide/plans.md#copies-3-2-1) · `replica_failed`

#### QR-4041

**The replica needs different backend variables.**

The repository and its copy are on two REST servers with different logins, and the one restic that carries the copy can be told one login only. Give both servers the same user and password, or reach one of them in another way, as by SFTP.

[Plans, Copies (3-2-1)](../guide/plans.md#copies-3-2-1) · `replica_env_conflict`

#### QR-4043

**The disk of a copy was unplugged in the middle: the copy is made the next time that it is plugged in.**

[Storages, USB disks](../guide/storages.md#usb-disks) · `copy_unplugged`

#### QR-4044

**No global encryption key is set.**

Each plan without a key of its own uses the global key. Set it under Settings, Keys and recovery, then save the recovery kit: without the key nobody can read the backups, not even you.

[Keys and recovery, Set or change the global key](../admin/keys-and-recovery.md#set-or-change-the-global-key) · `global_key_unset`

#### QR-4045

**The key of this repository is not here: enter it, from the recovery kit.**

[Keys and recovery, A repository's key](../admin/keys-and-recovery.md#a-repositorys-key) · `own_key_missing`

#### QR-4048

**The key was changed, but the old one could not be removed: it still opens the repository.**

So it is on an append-only storage, which refuses every deletion. If others may know the old key, take it away with restic and a login that may delete.

[Keys and recovery, While a key changes, and after](../admin/keys-and-recovery.md#while-a-key-changes-and-after) · `key_old_kept`

#### QR-4054

**This restic command does not run in the console: those that read the repository do, and unlock, tag, forget, prune and repair.**

[Plans, Restic console](../guide/plans.md#restic-console) · `command_not_allowed`

#### QR-4056

**An option of this command is not allowed in the console, or misses its value.**

[Plans, Restic console](../guide/plans.md#restic-console) · `flag_not_allowed`

#### QR-4057

**This argument is not allowed here.**

[Plans, Restic console](../guide/plans.md#restic-console) · `argument_not_allowed`

#### QR-4058

**The check found no error in what there is, but the last snapshot that was put in this repository is not there. Look at the storage.**

QuickRest put it there and did not delete it, and for five minutes the storage did not show it: that backup cannot be restored from here now. Somebody deleted it there, or with restic itself, the storage was brought back to an earlier day, or it lost the file. Make a backup now: it has all the files. Then look at who may delete in that storage.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `check_unseen`

#### QR-4059

**The storage of the plan does not show the new snapshot yet: this copy is without it, and gets it with the next backup.**

The backup itself was a success. Some storages show a new file only after a while, and it was waited for it for five minutes. To have it in the copy sooner, back up again.

[Plans, Copies (3-2-1)](../guide/plans.md#copies-3-2-1) · `copy_unseen`

#### QR-4060

**The file of one snapshot of this repository is damaged. The backups go on, and the other snapshots can be restored; but the retention and the prune wait until that one is taken away.**

A disk that fails, or a power cut while the storage wrote that file, leaves it so, and restic then works with no snapshot unless it is named. Which one it is stands in what restic said: of "failed to load snapshot 1a2b3c4d" it is 1a2b3c4d. What only that one had is as good as lost. Type in the restic console, with your own in the place of 1a2b3c4d: repair snapshots --forget 1a2b3c4d. That takes it away and leaves the others. Then press Check now, for other files may be damaged too.

[Troubleshooting, A damaged snapshot](../admin/troubleshooting.md#a-damaged-snapshot) · `snapshot_damaged`

#### QR-4061

**A file of the index of this repository is damaged. Until the index is made again, nothing can be backed up there nor restored from it. The backups themselves are there.**

The index says where the data are, and restic makes it again from the data: nothing is lost by that. A disk that fails, or a power cut while the storage wrote that file, leaves it so. Type in the restic console: repair index. Then press Check now, for other files may be damaged too.

[Troubleshooting, A damaged index or key](../admin/troubleshooting.md#a-damaged-index-or-key) · `index_damaged`

#### QR-4062

**The file of one of the keys of this repository is damaged, and restic opens it with none of the others then.**

Each repository has more than one key, your own and that of the recovery kit, each in a file of its folder "keys". Of LoadRaw(&lt;key/1a2b3c4d5e>) the damaged one is the file whose name begins with 1a2b3c4d5e. If there are others beside it, move that one out of the repository in the storage itself, and try again. When it is the only one, nothing opens the repository any more: a copy of the plan has the same snapshots.

[Troubleshooting, A damaged index or key](../admin/troubleshooting.md#a-damaged-index-or-key) · `key_damaged`

#### QR-4063

**The file "config" of this repository is damaged, and nothing opens the repository without it.**

It was written once, when the repository was made, and has not changed since: bring that one file back from any backup or snapshot of the storage itself. Without one the repository cannot be opened any more: a copy of the plan has the same snapshots, and can take its place.

[Troubleshooting, A damaged index or key](../admin/troubleshooting.md#a-damaged-index-or-key) · `repo_config_damaged`

#### QR-4064

**The storage lists a file of the index of this repository that is not there: it was deleted a moment ago, or the storage has lost it. Try again in some minutes.**

Some storages list a file for a while after it was deleted, as a prune deletes the index that it has written anew. A backup, a check and a prune wait five minutes for that by themselves. If it is still so an hour later, the storage has lost that file. Nothing else is lost by it: type in the restic console repair index, which makes the index again from the data.

[Troubleshooting, A storage whose lists are late](../admin/troubleshooting.md#a-storage-whose-lists-are-late) · `index_gone`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-4008 | Unknown repository. | `repo_unknown` |
| QR-4009 | This is the main repository of the plan already. | `repo_is_main` |
| QR-4010 | Another repository is already in this folder, or around it. | `repo_path_taken` |
| QR-4011 | This folder name cannot be used: letters, digits, spaces and _ . - @ + only, no part starting with a dot or a dash, at most 16 folders deep. | `repo_path_invalid` |
| QR-4012 | Another plan backs up this folder of the storage: a repository here would be copied into its own backups. Choose a folder outside it. | `repo_in_source` |
| QR-4023 | Nothing was tested: the names of the files in the newest snapshot are not written in UTF-8, and they cannot be read back one by one. A restore finds them. | `restore_test_untold` |
| QR-4026 | This plan keeps every snapshot forever: there is no retention to apply. | `retention_forever` |
| QR-4027 | The retention keeps nothing: set at least one value. | `retention_empty` |
| QR-4029 | The storage is not append-only: its maintenance runs on its own. | `not_append_only` |
| QR-4030 | Choose the retention, the prune or both. | `maintenance_empty` |
| QR-4031 | This snapshot is no longer in the repository. | `snapshot_unknown` |
| QR-4034 | There is no snapshot of this plan in the repository yet. | `no_snapshot` |
| QR-4037 | Choose the snapshots to keep. | `deletions_invalid` |
| QR-4038 | The delay is set by DELETE_DELAY_HOURS. | `delete_delay_forced` |
| QR-4039 | Done here, but not in every copy of the plan: do it there too once the copy can be reached. | `pin_replica_failed` |
| QR-4042 | This copy has no snapshot of the plan yet: back the plan up first. | `copy_empty` |
| QR-4046 | Encryption keys are being changed: try again when it ends, in Activity. | `key_changing` |
| QR-4047 | Change the key on the plan's page, Repositories tab. | `key_change_needed` |
| QR-4049 | Enter the key. | `key_required` |
| QR-4050 | At least 12 characters. | `key_too_short` |
| QR-4051 | The keys of their own are not valid. | `keys_invalid` |
| QR-4052 | The login is not valid text. | `login_invalid` |
| QR-4053 | Type a command. | `command_empty` |
| QR-4055 | The command is too long, or has an empty word. | `command_too_long` |

## Plans and backups

#### QR-5004

**The plan is no longer valid.**

Something that the plan needs is not as it was when it was saved: a folder that is not allowed any more, or a storage that is gone. The reason names the field. Open the plan, put it right and save it.

[Plans, Change a plan](../guide/plans.md#change-a-plan) · `plan_invalid`

#### QR-5006

**The backup is not complete: a folder was not there, or some files could not be read.**

Some files went away while they were read, or could not be read, or a folder of the plan is not there. The reason names the first ones, the log the others. All the rest is backed up.

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `backup_incomplete`

#### QR-5007

**The repository had lost parts of some files, and they were stored again: check the repository.**

What a repair took away, or a lost index, is there again: this backup is whole. A check says whether older snapshots lack something else.

[Troubleshooting, A damaged repository](../admin/troubleshooting.md#a-damaged-repository) · `backup_mended`

#### QR-5008

**Backed up, but with far fewer files than the last backup in the repository: are they all on this machine? None of the older backups was removed. If it is meant to be so, open the plan and save it.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `fewer_files`

#### QR-5009

**Backed up, but there is no file in it, where there were some before. None of the older backups was removed. If it is meant to be so, open the plan and save it.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `no_files`

#### QR-5010

**Backed up, but there is no file in it, and there never was one. Is it the right folder, and is what should be there mounted? If it is meant to be so, open the plan and save it.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `never_files`

#### QR-5011

**Backed up, but one of its folders is not on the disk it was on before, and what is there may not be what you want to keep: is the disk mounted? None of the older backups was removed. If it is meant to be so, open the plan and save it.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `other_disk`

#### QR-5012

**Backed up without some of its folders: they do not answer, for the server of the share that they are on is off, perhaps. None of the older backups was removed. Once it is back, the next backup has them again. The log says which they are.**

[Plans, When a share does not answer](../guide/plans.md#when-a-share-does-not-answer) · `part_silent`

#### QR-5013

**Backed up without some of its folders: the disk or the share they are on is not mounted, and they are empty. None of the older backups was removed. Mount it. When it is away for good, restore what you need of it first, then leave the folder out: from then on its older backups go in time. The log says which they are.**

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `part_unmounted`

#### QR-5014

**The disk or the share its folders are on is not mounted, and they are empty: no backup was made, so the retention keeps the good ones. The log says which they are.**

Mount it, and back up again. The older backups are all there.

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `paths_unmounted`

#### QR-5015

**None of the folders exists.**

Were they moved, or is a disk away? Open the plan to see which they are. The older backups are all there.

[Plans, When a disk is not mounted](../guide/plans.md#when-a-disk-is-not-mounted) · `paths_missing`

#### QR-5016

**Backed up, but what the plan names is a link: the backup has the link alone, and nothing of the folder it leads to. Write that folder in the plan: the log says which it is.**

[Plans, Folders of this machine](../guide/plans.md#folders-of-this-machine) · `paths_are_links`

#### QR-5017

**The folder does not answer: the server of the share that it is on is off, perhaps, or cannot be reached. Once it is back, try again.**

[Plans, When a share does not answer](../guide/plans.md#when-a-share-does-not-answer) · `folder_silent`

#### QR-5018

**Backed up, but another QuickRest backs up this plan too, in the same place: a copy of this machine that still runs, or the old one after a move. The retention would count its backups with these, so nothing was removed. Stop the other one, and delete the snapshots that say "Not made here"; or, to keep them, open the plan and save it. The log says when they were made, and by which machine.**

[Troubleshooting, Two machines with the same plans](../admin/troubleshooting.md#two-machines-with-the-same-plans) · `made_elsewhere`

#### QR-5019

**Backed up, but inside the container: the next update of the image takes these backups away with it. Mount a folder of the machine where they are, and make the container again. The log says which folder it is.**

[Install, Out of the container](../getting-started/install.md#out-of-the-container) · `repo_inside`

#### QR-5020

**The hook failed.**

The program ended with another exit code than 0. What it said is in the log of the operation, source Hooks. One that runs before the backup, or before a restore, stops it.

[Databases, snapshots, hooks, Hooks](../guide/databases-snapshots-hooks.md#hooks) · `hook_failed`

#### QR-5021

**The hook took too long.**

A hook may run for 15 minutes, and for one minute after a cancel. Start what is to go on for longer in the background, with its output sent elsewhere.

[Databases, snapshots, hooks, What a hook gets](../guide/databases-snapshots-hooks.md#what-a-hook-gets) · `hook_timeout`

#### QR-5022

**The hook must be root's and not writable by others.**

A hook runs as root, so nobody else may be able to change it: chown root:root and chmod 755, for the hook and for the folder that it is in.

[Databases, snapshots, hooks, Where hooks come from](../guide/databases-snapshots-hooks.md#where-hooks-come-from) · `hook_unsafe`

#### QR-5023

**There is no … in the hooks folder of this machine, or others than root may write to it.**

[Databases, snapshots, hooks, Where hooks come from](../guide/databases-snapshots-hooks.md#where-hooks-come-from) · `hook_unknown`

#### QR-5024

**The dump of the database failed: nothing was backed up.**

The reason has what the dump's own program said: a login that was refused, a database that is not there, a server that does not answer. The older backups are all there.

[Databases, snapshots, hooks, Database dumps](../guide/databases-snapshots-hooks.md#database-dumps) · `dump_failed`

#### QR-5025

**The dump has only the databases that its user may see: none of the others, nor the users of the server. Let that user read all of them, or write which database the plan is for.**

[Databases, snapshots, hooks, What the database user has to see](../guide/databases-snapshots-hooks.md#what-the-database-user-has-to-see) · `dump_not_all`

#### QR-5026

**The dump's program (or docker, podman) is not on this machine.**

Install the client of the database on this machine (postgresql-client, mariadb-client), or have the dump made inside the container in which the database runs.

[Databases, snapshots, hooks, On this machine](../guide/databases-snapshots-hooks.md#on-this-machine) · `dump_program_missing`

#### QR-5027

**This install cannot run a dump inside a Podman container: Podman does not listen, and the service may not enter the container by itself (its sandbox does not allow it). Open Podman's socket, root's alone: systemctl enable --now podman.socket.**

[Databases, snapshots, hooks, In a container](../guide/databases-snapshots-hooks.md#in-a-container) · `podman_no_namespace`

#### QR-5028

**Backed up, but its containers keep something that no plan backs up, or are gone: the log says what.**

[Plans, Containers](../guide/plans.md#containers) · `containers_uncovered`

#### QR-5029

**Backed up, but its containers went on before all of their files were read, for their time was over. What they wrote in the middle may not be whole. The next backup has less to read.**

If it happens again, give them more minutes in the plan (advanced mode), or read from a snapshot of the filesystem: they stand still only for a moment then.

[Plans, While their files are read](../guide/plans.md#while-their-files-are-read) · `containers_early`

#### QR-5030

**Backed up, but some of its containers ran while their files were read. What they wrote in the middle may not be whole. The log says which ones, and why.**

[Plans, While their files are read](../guide/plans.md#while-their-files-are-read) · `containers_ran`

#### QR-5031

**A container that was stopped for its files does not run again. QuickRest goes on trying: the log says which one, and why.**

The log has what Docker answered: a port that something else took meanwhile, or a network that is gone. Put it right, then start it: docker start NAME, or podman start NAME

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `containers_down`

#### QR-5032

**Root lets no plan stop a container of this machine (STOP_CONTAINERS).**

[Plans, While their files are read](../guide/plans.md#while-their-files-are-read) · `containers_stop_off`

#### QR-5033

**… does not name a container: write docker:NAME or podman:NAME, or docker:PROJECT/\* for all those of a project.**

[Plans, Containers](../guide/plans.md#containers) · `container_invalid`

#### QR-5035

**The snapshot of the filesystem could not be taken or used.**

The log has what ZFS or btrfs answered. No backup was made, for its files could have changed while they were read.

[Databases, snapshots, hooks, Filesystem snapshots (ZFS, btrfs)](../guide/databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs) · `snapshot_failed`

#### QR-5036

**Not on ZFS or btrfs: no snapshot can be taken of it.**

[Databases, snapshots, hooks, Filesystem snapshots (ZFS, btrfs)](../guide/databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs) · `snapshot_unsupported`

#### QR-5037

**This install cannot back up from a snapshot: the zfs or btrfs program was not found (a container has neither).**

[Databases, snapshots, hooks, Allow it](../guide/databases-snapshots-hooks.md#allow-it) · `snapshot_no_program`

#### QR-5038

**This install cannot back up from a snapshot: the service may not make a mount namespace (its sandbox, or the container, does not allow it). The documentation says how to allow it (Databases, filesystem snapshots and hooks).**

[Databases, snapshots, hooks, Allow it](../guide/databases-snapshots-hooks.md#allow-it) · `snapshot_no_namespace`

#### QR-5039

**This install cannot back up from a ZFS snapshot: /dev/zfs is not there for the service (its sandbox hides the devices). The documentation says how to allow it (Databases, filesystem snapshots and hooks).**

[Databases, snapshots, hooks, Allow it](../guide/databases-snapshots-hooks.md#allow-it) · `snapshot_no_device`

#### QR-5040

**The folder of the storage is empty: no backup was made, so the retention keeps the good ones.**

Was the folder moved there, or may the login not read it any more? Many storages say then that there is nothing. Browse the storage to see what it shows.

[Plans, A folder of a storage](../guide/plans.md#a-folder-of-a-storage) · `source_empty`

#### QR-5041

**The folder of the storage could not be downloaded.**

The reason has what the storage answered. Test the storage. The older backups are all there.

[Plans, A folder of a storage](../guide/plans.md#a-folder-of-a-storage) · `download_failed`

#### QR-5042

**The folder for the local copies (STAGING_DIR) cannot be used.**

[Environment variables, Folders and roots](environment.md#folders-and-roots) · `staging_invalid`

#### QR-5043

**STAGING_DIR holds other files: give QuickRest an empty folder of its own.**

[Environment variables, Folders and roots](environment.md#folders-and-roots) · `staging_not_empty`

#### QR-5048

**BACKUP_ROOTS is not set.**

Who runs the machine says which of its folders may be backed up: BACKUP_ROOTS, in the environment of the service. To add one: sudo quickrest allow --restart FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `backup_roots_unset`

#### QR-5049

**Outside the allowed folders.**

Who runs the machine says which of its folders may be backed up: BACKUP_ROOTS, in the environment of the service. To add this one: sudo quickrest allow --restart FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `path_outside_roots`

#### QR-5053

**"…" cannot be used. A [ needs its ], with something between them, and a \ something after it: for the character itself, write \[ or \\. A pattern has 1024 characters at most.**

[Plans, Filters](../guide/plans.md#filters) · `exclude_invalid`

#### QR-5055

**This install's restic cannot count without a backup: the dry run needs QuickRest's own engine.**

[Command line, The engine](cli.md#the-engine) · `dry_run_unavailable`

#### QR-5057

**Five fields are needed.**

[Schedules and retention, Cron syntax](../guide/schedules-and-retention.md#cron-syntax) · `cron_fields`

#### QR-5058

**A value is not valid.**

[Schedules and retention, Cron syntax](../guide/schedules-and-retention.md#cron-syntax) · `cron_value`

#### QR-5059

**A value is out of range.**

[Schedules and retention, Cron syntax](../guide/schedules-and-retention.md#cron-syntax) · `cron_range`

#### QR-5060

**This schedule never runs.**

[Schedules and retention, Cron syntax](../guide/schedules-and-retention.md#cron-syntax) · `cron_never`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-5001 | Already queued or running. | `already_queued` |
| QR-5002 | An operation of this plan is queued or running: try again when it ends, or stop it in Activity. | `plan_busy` |
| QR-5003 | Unknown plan. | `plan_unknown` |
| QR-5005 | Cancelled. | `cancelled` |
| QR-5034 | Only for a database in a container. | `container_not_here` |
| QR-5044 | Choose a cloud or server storage to back up from. | `source_storage_invalid` |
| QR-5045 | This folder name cannot be used. | `source_path_invalid` |
| QR-5046 | This folder holds a repository: backing it up would copy the backups into themselves. | `source_holds_repository` |
| QR-5047 | Either folders or a database, not both. | `source_one` |
| QR-5050 | The folder cannot be read. | `path_unreadable` |
| QR-5051 | This is a file, not a folder. | `path_not_folder` |
| QR-5052 | Tick at least one folder or file. | `paths_none` |
| QR-5054 | Another dry run is counting: try again when it ends. | `dry_run_busy` |
| QR-5056 | A dry run counts folders of this machine only. | `dry_run_folders_only` |
| QR-5061 | The start and the end must differ. | `window_empty` |
| QR-5062 | Fill in what is marked before going on. | `step_incomplete` |

## Restores and downloads

#### QR-6001

**Nothing was restored: what was chosen is not in this snapshot.**

It may be in another snapshot, or left out of the backups by a filter of the plan. Find a file looks in all of them.

[Snapshots and restore, Find a lost file](../guide/restore.md#find-a-lost-file) · `restore_nothing`

#### QR-6002

**This path is not in the backup.**

[Snapshots and restore, Find a lost file](../guide/restore.md#find-a-lost-file) · `path_missing`

#### QR-6003

**Something of another kind stands in the way: a file or a link where a folder goes, or a folder where a file goes. The reason says where. Move it away, and ask again.**

[Snapshots and restore, Files already there](../guide/restore.md#files-already-there) · `in_the_way`

#### QR-6004

**The disk where the files go is full: not all of them were written.**

Some of the files are there, and some are not. Choose a folder on a disk with more room: the preview says how much is needed, and how much is free.

[Snapshots and restore, The preview](../guide/restore.md#the-preview) · `restore_full`

#### QR-6005

**The disk where the files go did not keep all that was written to it: some of them are not whole. Look at the disk, or at the server of the share, then restore them again.**

[Snapshots and restore, Restore](../guide/restore.md#restore) · `restore_lost`

#### QR-6006

**Some files could not be written. All the others are in their place: the log says which are missing.**

The reason names the first: one that was made immutable (lsattr shows it), or a folder closed to root, as on a share of NFS. Put it right, then restore those files again.

[Troubleshooting, Backups and other operations](../admin/troubleshooting.md#backups-and-other-operations) · `restore_unwritten`

#### QR-6007

**The files are there, but not all that goes with them: owners, permissions, attributes or links. A disk with FAT or exFAT, and many shares, cannot keep them. The log says what is missing.**

[Snapshots and restore, Restore](../guide/restore.md#restore) · `restore_bare`

#### QR-6008

**The files are in their place. But some folders that were there did not get back the owner and the permissions that they had before the restore, and may have those of the backup. The log says which.**

[Snapshots and restore, Files already there](../guide/restore.md#files-already-there) · `restore_folders`

#### QR-6009

**Some files are not there. This disk does not tell capital letters from small ones: of two files whose names differ by that alone it keeps one. The log says which are missing: restore them into a folder on another disk.**

[Snapshots and restore, Restore](../guide/restore.md#restore) · `restore_merged`

#### QR-6010

**Too many files of this backup are other names (hard links) of files that are here with another content, which this choice keeps. Choose "Replace the changed", or restore into a new folder. The reason names the first.**

[Snapshots and restore, Files already there](../guide/restore.md#files-already-there) · `restore_linked`

#### QR-6011

**The disk or the share where the files go is not mounted: they would be written on the disk under it, fill it perhaps, and be out of sight once it is mounted. Mount it first.**

[Snapshots and restore, When the disk is not mounted](../guide/restore.md#when-the-disk-is-not-mounted) · `restore_unmounted`

#### QR-6012

**The service cannot write there (a read-only disk, or its own protection, which keeps /etc and /usr closed): restore into a folder instead.**

[Snapshots and restore, What stays closed](../guide/restore.md#what-stays-closed) · `restore_read_only`

#### QR-6013

**The files would be inside the container, out of sight from the machine, and go away with it at the next update. Mount a folder of the machine there first.**

[Install, Out of the container](../getting-started/install.md#out-of-the-container) · `restore_inside`

#### QR-6014

**The backup before the restore failed, so nothing was restored. If there is nothing to keep of the files that are there now, restore without backing them up first.**

[Snapshots and restore, Safeguards of a restore over files](../guide/restore.md#safeguards-of-a-restore-over-files) · `restore_backup_failed`

#### QR-6015

**The plan's own repository cannot be used now, so nothing can be backed up first. If there is nothing to keep of the files that are there now, restore without backing them up first.**

[Snapshots and restore, Safeguards of a restore over files](../guide/restore.md#safeguards-of-a-restore-over-files) · `restore_no_backup_first`

#### QR-6016

**Nothing was restored: a container that uses these files could not be stopped, or is paused. Stop it by hand, and restore again.**

The log says which one, and why. docker stop NAME stops it, after docker unpause NAME when it is paused; with Podman, podman does the same.

[Plans, While their files are read](../guide/plans.md#while-their-files-are-read) · `containers_not_stopped`

#### QR-6018

**This is a repository that QuickRest uses, or a file of its own state, or holds one: a restore there would go over the backups. Choose another place, or what is beside it.**

[Plans, When the repositories are among the folders](../guide/plans.md#when-the-repositories-are-among-the-folders) · `restore_over_repository`

#### QR-6019

**A rollback cannot tell here what this plan leaves out of its backups, so it could delete files no backup holds: the folder itself is left out, or a pattern starts with "!", or too much would have to be kept aside. Choose "Replace the changed", or roll back another folder.**

[Snapshots and restore, Files already there](../guide/restore.md#files-already-there) · `restore_rollback_filters`

#### QR-6020

**This folder had nothing in it when this backup was made, or only what the plan leaves out now, and a rollback deletes nothing then. Delete by hand what is in it now, or roll back the folder above it.**

[Snapshots and restore, Files already there](../guide/restore.md#files-already-there) · `restore_rollback_empty`

#### QR-6022

**Restoring over existing files is closed on this server: RESTORE_INPLACE_ROOTS is not set.**

Who runs the machine says where a restore may write over files: RESTORE_INPLACE_ROOTS, in the environment of the service. To add a folder: sudo quickrest allow --restart --in-place FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `restore_inplace_unset`

#### QR-6023

**Outside RESTORE_INPLACE_ROOTS.**

Who runs the machine says where a restore may write over files: RESTORE_INPLACE_ROOTS, in the environment of the service. To add this folder: sudo quickrest allow --restart --in-place FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `restore_outside_inplace`

#### QR-6025

**RESTORE_ROOTS is not set.**

Who runs the machine says where restores may make new folders: RESTORE_ROOTS, in the environment of the service. To add one: sudo quickrest allow --restart --restore FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `restore_roots_unset`

#### QR-6026

**Outside RESTORE_ROOTS.**

Who runs the machine says where restores may make new folders: RESTORE_ROOTS, in the environment of the service. To add this one: sudo quickrest allow --restart --restore FOLDER

[Command line, Allow a folder](cli.md#allow-a-folder) · `restore_outside_roots`

#### QR-6042

**There is not enough room on the disk of QuickRest's machine to prepare it. Download it at once instead, or free some room.**

[Snapshots and restore, Download: at once, or prepared first](../guide/restore.md#download-at-once-or-prepared-first) · `archive_no_room`

#### QR-6043

**This file is not there any more: its time was over, or somebody deleted it.**

[Snapshots and restore, Download: at once, or prepared first](../guide/restore.md#download-at-once-or-prepared-first) · `archive_gone`

#### QR-6045

**The folder of the files prepared for download (DOWNLOADS_DIR) cannot be used.**

[Environment variables, Folders and roots](environment.md#folders-and-roots) · `downloads_invalid`

#### QR-6046

**The folder of the files prepared for download (DOWNLOADS_DIR) holds other things: give it one of its own.**

[Environment variables, Folders and roots](environment.md#folders-and-roots) · `downloads_not_empty`

#### QR-6047

**The folder of the files prepared for download (DOWNLOADS_DIR) is on a disk that keeps no permissions, and other users of this machine could read what is in it. Mount that disk for root alone (umask=077), or choose another folder.**

[Environment variables, Folders and roots](environment.md#folders-and-roots) · `downloads_open`

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-6017 | The file in place could not be set aside: nothing was restored. | `restore_keep_failed` |
| QR-6021 | Only a plan that backs up folders of this machine can be restored where the files were. | `restore_in_place_unsupported` |
| QR-6024 | Not inside the folders this plan backs up now. | `restore_outside_plan` |
| QR-6027 | The folder exists already. | `restore_exists` |
| QR-6028 | The folder cannot be made. | `restore_cannot_create` |
| QR-6029 | Not a valid folder: give its whole path. | `restore_folder_invalid` |
| QR-6030 | Not a valid folder name. | `restore_name_invalid` |
| QR-6031 | Not a valid destination. | `restore_into_invalid` |
| QR-6032 | Not a valid choice for the files already there. | `restore_existing_invalid` |
| QR-6033 | These choices do not go together. | `restore_option_invalid` |
| QR-6034 | Not a valid path. | `restore_path_invalid` |
| QR-6035 | Choose from 1 to 100 paths. | `restore_paths_invalid` |
| QR-6036 | Not a valid snapshot. | `snapshot_invalid` |
| QR-6037 | Choose from 1 to 200 snapshots. | `snapshots_invalid` |
| QR-6038 | Type a part of the name (at most 200 characters, not starting with -). | `pattern_invalid` |
| QR-6039 | Another preview is running: try again in a moment. | `preview_busy` |
| QR-6040 | Its name, or that of a folder above it, is not written in UTF-8, and it cannot be asked for alone: restore it, or download the folder that holds it. | `name_untold` |
| QR-6041 | This part of the file is not there. | `range_invalid` |
| QR-6044 | Unknown archive format. | `archive_invalid` |

## What is written in a field

The words of these say all there is to say:

| Code | Words | Name |
|---|---|---|
| QR-9001 | Required. | `required` |
| QR-9002 | Some fields need a fix: each one says what. | `invalid_config` |
| QR-9003 | Text expected. | `not_text` |
| QR-9004 | A list expected. | `not_list` |
| QR-9005 | Yes or no expected. | `not_bool` |
| QR-9006 | Not valid text. | `text_invalid` |
| QR-9007 | Not valid. | `format_invalid` |
| QR-9008 | Not one of the choices. | `choice_invalid` |
| QR-9009 | Between … and …. | `number_range` |
| QR-9010 | Too many. | `too_many` |
| QR-9011 | Not valid. | `id_invalid` |
| QR-9012 | Not a valid path. | `path_invalid` |
| QR-9013 | Not a valid host name. | `host_invalid` |
| QR-9014 | Not a valid address. | `url_invalid` |
| QR-9015 | Not a valid email address. | `email_invalid` |
| QR-9016 | An IPv4 address, as 192.168.1.255. | `ipv4_invalid` |
| QR-9017 | A MAC address, as aa:bb:cc:dd:ee:ff. | `mac_invalid` |
| QR-9018 | A time of day, as 08:00. | `time_invalid` |
| QR-9019 | Not a valid tag. | `tag_invalid` |
| QR-9020 | A percentage above 0 and at most 100, or a slice n/m with n at most m. | `subset_invalid` |
| QR-9021 | Not a valid secret (at most … characters). | `secret_invalid` |
| QR-9022 | Put it on one line: a secret cannot hold a line break. | `secret_multiline` |
| QR-9023 | Enter the passphrase of the file. | `passphrase_required` |
| QR-9024 | The passphrase needs at least 12 characters. | `passphrase_too_short` |

<!-- the end of the list -->

When nothing here helps, the [extended log](../guide/monitoring.md#the-extended-log) of the operation has each step of
it. How to report a bug is in [Troubleshooting](../admin/troubleshooting.md#reporting-a-bug).
