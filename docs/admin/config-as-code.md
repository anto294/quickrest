# Configuration as code

QuickRest can take its plans, storages and settings from a YAML file kept in git and
deployed with Ansible, Salt, Puppet or a plain `scp`. The web page stays the same: what the
file names is shown with a **From file** badge and can only be read there; everything else
is still made and changed from the page.

## Turning it on

1. Download what is in force as a starting point: **Settings → General → Configuration as
   code → Download as YAML**, or on the machine:

   ```sh
   sudo quickrest config export > /etc/quickrest/quickrest.yaml
   sudo chmod 600 /etc/quickrest/quickrest.yaml
   ```

2. Name the file in `/etc/quickrest/env`:

   ```sh
   CONFIG_AS_CODE=/etc/quickrest/quickrest.yaml
   ```

3. Restart once: `sudo systemctl restart quickrest`. From then on, after each change of the
   file:

   ```sh
   sudo quickrest config check /etc/quickrest/quickrest.yaml   # what it would change
   sudo quickrest config apply                                 # apply it, and say how it went
   ```

   Nothing restarts and no backup is interrupted. `sudo systemctl reload quickrest` applies it
   too, without saying how it went. In a container: `docker exec quickrest quickrest config
   apply`.

The file is read at each start and each reload. **It is reviewed whole first: if anything in
it is wrong, nothing is applied**, the page and the dashboard say why, and the log has each
problem. What it changes goes through the same checks and the same saves as the page:
schedules move, repositories are made, the storage is tested, and the audit log records
`Configuration as code applied from … (reload): N changes`.

## The file

```yaml
version: 1
# merge (default): what the file does not name is left alone.
# exclusive: plans and storages the file does not name are removed (their backups stay).
mode: merge

settings:
  instance_name: Office NAS
  notify_on: failure
  notify_url: {credential: ntfy-url}
  email_password: {file: /etc/quickrest/secrets/smtp}

# Set once, if QuickRest has none yet; a different one is refused, never replaced.
global_key: {credential: global-key}

storages:
  - name: Backup disk
    kind: local
    location: /mnt/backup
  - name: Offsite NAS
    kind: rest
    location: "https://nas.example.com:8000/"
    secrets:
      RESTIC_REST_USERNAME: office
      RESTIC_REST_PASSWORD: {file: /etc/quickrest/secrets/rest}

plans:
  - name: Documents
    storage: Backup disk
    path: documents
    paths: [/srv/documents]
    excludes: ["*.tmp"]
    schedule: "0 3 * * *"
    prune_schedule: "0 4 * * 0"
    check_schedule: "0 5 1 * *"
    retention: {keep_daily: 7, keep_weekly: 4, keep_monthly: 12}
    rpo_hours: 26
    replicas:
      - storage: Offsite NAS
        path: documents
```

- **Field names are the page's**: `quickrest config export` writes every field of every plan
  and storage, with its value; `quickrest plan PLAN --yaml`, or **More → Copy as a command or a file** on its page,
  writes one plan. A mistyped field is refused with its name, never ignored.
- **Plans and storages are found by name**, storages named by plans too; the IDs stay
  QuickRest's. A name changed in the file is a new plan or storage: to rename one, take it
  out of the file and reload, rename it in the page, then put it back under its new name.
- **Each plan and storage is described whole**: a field left out takes
  [its default](../reference/limits.md#plans), not what the page's editor fills in. Without
  `schedule` a plan runs only when somebody runs it; without `prune_schedule` and
  `check_schedule` its repository is never pruned nor checked.
- **Cron schedules go in quotes** (`"0 3 * * *"`): one starting with `*` would be read as
  an alias, and refused.
- **`containers`** say whose folders the `paths` of a plan are (`containers: ["docker:cloud/*"]`), and
  each backup [looks at them](../guide/plans.md#containers): the folders are written in `paths` all
  the same. With `containers_meanwhile: stop` they are
  [stopped while their files are read](../guide/plans.md#while-their-files-are-read).
- **Settings** not named in the file are left alone; those named can no longer be changed
  from the page.
- Anchors and aliases (`&`, `*`), several documents in a file and files over 1 MiB are
  refused.

### After losing the machine

Install QuickRest again with the same file and the same secrets, the global key among them: the storages
and the plans are made again, and open the repositories that are there. The snapshots in them are of the
plans of before, whose IDs were others: they are listed, and the retention leaves them alone. To go on
with them, make them the plan's, on its page or here, then restore the files:

```sh
sudo quickrest adopt Documents
sudo quickrest restore Documents /srv/documents --in-place
```

A backup that runs before the files are back [ends with a warning](../guide/plans.md#when-a-disk-is-not-mounted),
and nothing is removed. Its snapshot is the newest then, and lacks the files: the restore says so, and asks for the ID of
another, among those that `sudo quickrest snapshots Documents` lists: `--snapshot 1a2b3c4d`.

### Secrets

A secret (a storage's `secrets`, a plan's `password`, `db_password`, `healthcheck_url`, a
replica's `password`, the settings `notify_url` and `email_password`, `global_key`) is one of:

| Written as | Read from |
|---|---|
| `{credential: name}` | a systemd credential (`LoadCredential=` or `LoadCredentialEncrypted=` in a drop-in), from `$CREDENTIALS_DIRECTORY` |
| `{file: /path}` | a file of its own: owned by root, written by nobody else (and best read by nobody else); a Docker or Kubernetes secret is one |
| `"text"` | the YAML file itself, which must then be read by nobody else (`chmod 600`) |
| `null` | nothing: QuickRest keeps the one it has, as long as the server it is for stays the same |

When the file gives a storage, a plan's database or the email another server, `null` is refused
for its secrets (`secret_server_changed`; `quickrest config check` says so too): write the new
one, or `""` for none.

`quickrest config export` writes every secret as `null`, so an export never holds one.

### The checks of the file

QuickRest refuses a file (or a secret file) that is not owned by root (or by the user the
core runs as), that the group or others may write, or, when it holds a secret written in
it, that they may read. A secret file is refused if others may write it.

## Ansible

A role that writes the file, checks it on the machine before putting it in place, and applies it
only when it changed. The play fails when the file is not all in force, or when a storage or a
repository it sets up cannot be used:

```yaml
# roles/quickrest/tasks/main.yml
- name: QuickRest reads its configuration from a file
  ansible.builtin.lineinfile:
    path: /etc/quickrest/env
    regexp: '^CONFIG_AS_CODE='
    line: CONFIG_AS_CODE=/etc/quickrest/quickrest.yaml
    create: true
    mode: "0600"
  notify: restart quickrest

- name: The folder of the secrets
  ansible.builtin.file:
    path: /etc/quickrest/secrets
    state: directory
    owner: root
    group: root
    mode: "0700"

- name: The secrets QuickRest reads
  ansible.builtin.copy:
    dest: "/etc/quickrest/secrets/{{ item.key }}"
    content: "{{ item.value }}"
    owner: root
    group: root
    mode: "0600"
  loop: "{{ quickrest_secrets | dict2items }}"
  no_log: true
  notify: apply the configuration of quickrest

- name: The configuration as code
  ansible.builtin.template:
    src: quickrest.yaml.j2
    dest: /etc/quickrest/quickrest.yaml
    owner: root
    group: root
    mode: "0600"
    validate: quickrest config check %s
  notify: apply the configuration of quickrest

# roles/quickrest/handlers/main.yml
- name: restart quickrest
  ansible.builtin.systemd_service:
    name: quickrest
    state: restarted

# Tried again when it fails: just after a restart the service may not answer yet. 3 says that
# the file is applied, and that a storage or a repository cannot be used: the output names it.
- name: apply the configuration of quickrest
  ansible.builtin.command: quickrest config apply
  register: applied
  retries: 3
  delay: 5
  until: applied.rc != 1
  changed_when: "'is applied' in applied.stdout"
```

`quickrest config check` reads the file as the core would and prints what it would change;
on any problem it exits with an error and Ansible leaves the file in force untouched. The
secrets go in Ansible Vault (`quickrest_secrets: {smtp: …, rest: …}`), and the template names
them with `{file: /etc/quickrest/secrets/smtp}`.

The variables of several machines go in `host_vars`, one file each: the same role sets up a
homelab box and a fleet of offices.

## From the command line

| Command | Does |
|---|---|
| `quickrest config apply` | has the service apply the file now, prints what changed and what cannot be used, and exits with an error unless all of it is in force |
| `quickrest config apply FILE` | applies a file once, on an install without `CONFIG_AS_CODE`: nothing in it stays the file's own |
| `quickrest config check FILE` | prints what the file would change in the configuration in force, and [what comes of it](../guide/plans.md#change-a-plan): a folder that no backup will have, where the backups made until now stay; exits with an error on any problem |
| `quickrest config export` | prints the configuration in force as such a file (no secret) |

Run them as root, or as the user the core runs as. `apply` needs the service running; `check`
asks it when it runs, as it alone can read its systemd credentials; `export` reads the
configuration from `CONFIG_DIR` (`/var/lib/quickrest` for the package). More in
[Command line](../reference/cli.md#quickrest-config-apply-file).

**Once, without `CONFIG_AS_CODE`.** To make some plans from a terminal, or bring those of another
machine, a file does not need to stay in force: `sudo quickrest config apply FILE` makes its
changes as if they came from the page, where everything can still be changed after.
