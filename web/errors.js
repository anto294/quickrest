"use strict";

// The code of each error, as QR-3003, and what there is to say of it beside its words: what it means and what to do about it
// (the texts "explain.*"), and the page of the documentation that has more. A code in any text of the page opens that.

// ---------------------------
//   The codes
// ---------------------------

// Each error by its name, as the API has it. Its number is its own for good, in every version and every language: a new error
// takes the next one of its part, and that of an error that is no more goes to no other (src/errors.rs). The parts: 1
// QuickRest itself, 2 people and signing in, 3 storages, 4 repositories and keys, 5 plans and backups, 6 restores, 9 what is
// written in a field. see: a page of the documentation, and a section of it.
const ERRORS = {
  "unknown": { "number": 1001, "see": "troubleshooting#reporting-a-bug" },
  "internal_error": { "number": 1002, "see": "troubleshooting#reporting-a-bug" },
  "network": { "number": 1003, "see": "troubleshooting#the-page-does-not-open" },
  "core_unavailable": { "number": 1004, "see": "concepts#two-processes-one-binary" },
  "shutting_down": { "number": 1005, "see": "plans#runs-and-restarts" },
  "timeout": { "number": 1006 },
  "csrf": { "number": 1007, "see": "network#behind-a-reverse-proxy" },
  "https_required": { "number": 1008, "see": "network#behind-a-reverse-proxy" },
  "forbidden": { "number": 1009, "see": "cli" },
  "not_found": { "number": 1010, "see": "api#routes" },
  "method_not_allowed": { "number": 1011, "see": "api#routes" },
  "bad_request": { "number": 1012, "see": "api#conventions" },
  "invalid_json": { "number": 1013, "see": "api#conventions" },
  "invalid_document": { "number": 1014, "see": "api#conventions" },
  "invalid_query": { "number": 1015, "see": "api#routes" },
  "too_large": { "number": 1016 },
  "changed_elsewhere": { "number": 1017 },
  "operations_running": { "number": 1018 },
  "save_failed": { "number": 1019, "see": "files#in-the-configuration-folder" },
  "config_broken": { "number": 1020, "see": "troubleshooting#at-start-settings--system-says" },
  "history_unwritable": { "number": 1021, "see": "troubleshooting#backups-and-other-operations" },
  "machine_full": { "number": 1022, "see": "files#in-the-configuration-folder" },
  "managed_by_file": { "number": 1023, "see": "config-as-code#turning-it-on" },
  "declared_elsewhere": { "number": 1024, "see": "config-as-code#from-the-command-line" },
  "declared_unset": { "number": 1025, "see": "config-as-code#from-the-command-line" },
  "state_changing": { "number": 1026 },
  "state_copy_failed": { "number": 1027, "see": "keys#copies-on-this-machine" },
  "state_invalid": { "number": 1028, "see": "keys#export-to-a-file-import-from-a-file" },
  "copy_unknown": { "number": 1029 },
  "copy_sealed": { "number": 1030, "see": "keys#change-or-undo" },
  "copy_has_no_history": { "number": 1031, "see": "keys#copies-on-this-machine" },
  "copy_history_invalid": { "number": 1032, "see": "keys#copies-on-this-machine" },
  "history_restore_failed": { "number": 1033, "see": "keys#copies-on-this-machine" },
  "passphrase_wrong": { "number": 1034 },
  "config_backup_failed": { "number": 1035, "see": "keys#the-configuration-in-the-repositories" },
  "config_backup_missing": { "number": 1036, "see": "keys#the-configuration-in-the-repositories" },
  "config_backup_invalid": { "number": 1037, "see": "keys#bring-a-configuration-back" },
  "config_key_wrong": { "number": 1038, "see": "plans#import-an-existing-repository" },
  "config_not_empty": { "number": 1039, "see": "keys#bring-a-configuration-back" },
  "kit_invalid": { "number": 1040, "see": "keys#recovery-kit" },
  "kit_changed": { "number": 1041 },
  "kit_leads_nowhere": { "number": 1042, "see": "keys#bring-a-configuration-back" },
  "kit_without_config": { "number": 1043, "see": "plans#import-an-existing-repository" },
  "notify_unset": { "number": 1044, "see": "monitoring#notifications" },
  "notify_failed": { "number": 1045, "see": "troubleshooting#notifications" },
  "notify_unanswered": { "number": 1046, "see": "monitoring#notifications" },
  "notify_address_forbidden": { "number": 1047, "see": "troubleshooting#notifications" },
  "telegram_chat_missing": { "number": 1048, "see": "monitoring#notifications" },
  "update_check_off": { "number": 1049, "see": "updates#knowing-a-release-is-out" },
  "update_check_failed": { "number": 1050, "see": "updates#knowing-a-release-is-out" },
  "update_none": { "number": 1051 },
  "update_not_allowed": { "number": 1052, "see": "updates#from-the-page" },
  "update_not_here": { "number": 1053, "see": "updates#installing-it" },
  "update_running": { "number": 1054 },
  "update_restore": { "number": 1055 },
  "update_cannot_start": { "number": 1056, "see": "updates#from-the-page" },
  "ids_invalid": { "number": 1057 },
  "days_invalid": { "number": 1058 },
  "confirm_phrase": { "number": 1059 },
  "unauthorized": { "number": 2001, "see": "access#sessions-and-login-limits" },
  "wrong_credentials": { "number": 2002, "see": "access#locked-out" },
  "wrong_password": { "number": 2003 },
  "wrong_code": { "number": 2004, "see": "access#second-factor-totp" },
  "code_locked": { "number": 2005, "see": "access#locked-out" },
  "too_many_attempts": { "number": 2006, "see": "access#sessions-and-login-limits" },
  "local_login_off": { "number": 2007, "see": "access#passwords-and-single-sign-on-together" },
  "account_elsewhere": { "number": 2008, "see": "access#passwords-and-single-sign-on-together" },
  "auth_from_env": { "number": 2009, "see": "access#the-main-account" },
  "setup_required": { "number": 2010, "see": "first-steps#1-open-the-page-and-create-the-main-account" },
  "already_set_up": { "number": 2011, "see": "access#locked-out" },
  "wrong_setup_code": { "number": 2012, "see": "troubleshooting#logging-in" },
  "role_forbidden": { "number": 2013, "see": "access#roles" },
  "reauth_required": { "number": 2014 },
  "reauth_wrong": { "number": 2015 },
  "reauth_sso": { "number": 2016, "see": "access#passwords-and-single-sign-on-together" },
  "reauth_impossible": { "number": 2017, "see": "access#api-tokens" },
  "totp_off": { "number": 2018 },
  "totp_already_on": { "number": 2019 },
  "totp_expired": { "number": 2020 },
  "user_exists": { "number": 2021 },
  "too_many_users": { "number": 2022, "see": "limits#people-sessions-tokens" },
  "users_file_broken": { "number": 2023, "see": "files#in-the-configuration-folder" },
  "token_out_of_scope": { "number": 2024, "see": "access#api-tokens" },
  "too_many_tokens": { "number": 2025, "see": "limits#people-sessions-tokens" },
  "tokens_file_broken": { "number": 2026, "see": "files#in-the-configuration-folder" },
  "four_eyes_from_env": { "number": 2027, "see": "safeguards#four-eyes-approval" },
  "four_eyes_last_admin": { "number": 2028, "see": "safeguards#rules" },
  "four_eyes_one_admin": { "number": 2029, "see": "safeguards#rules" },
  "approval_pending": { "number": 2030, "see": "safeguards#how-it-goes" },
  "approval_own": { "number": 2031, "see": "safeguards#rules" },
  "approval_denied": { "number": 2032 },
  "approval_decided": { "number": 2033 },
  "approval_expired": { "number": 2034, "see": "safeguards#how-it-goes" },
  "approval_used": { "number": 2035, "see": "safeguards#how-it-goes" },
  "approval_withdrawn": { "number": 2036 },
  "approval_lost": { "number": 2037, "see": "safeguards#how-it-goes" },
  "too_many_approvals": { "number": 2038 },
  "sso_off": { "number": 2039 },
  "sso_unavailable": { "number": 2040, "see": "access#in-quickrest" },
  "sso_unavailable_only": { "number": 2041, "see": "access#passwords-and-single-sign-on-together" },
  "sso_failed": { "number": 2042, "see": "access#in-quickrest" },
  "sso_cancelled": { "number": 2043 },
  "sso_expired": { "number": 2044 },
  "sso_no_role": { "number": 2045, "see": "access#rules" },
  "sso_other_person": { "number": 2046 },
  "sso_no_admin": { "number": 2047, "see": "access#passwords-and-single-sign-on-together" },
  "sso_untested": { "number": 2048, "see": "access#passwords-and-single-sign-on-together" },
  "sso_from_env": { "number": 2049, "see": "access#from-the-environment" },
  "sso_issuer_invalid": { "number": 2050 },
  "sso_client_invalid": { "number": 2051 },
  "sso_secret_invalid": { "number": 2052 },
  "sso_redirect_invalid": { "number": 2053 },
  "sso_scopes_invalid": { "number": 2054 },
  "sso_claim_invalid": { "number": 2055 },
  "sso_rules_invalid": { "number": 2056 },
  "sso_name_invalid": { "number": 2057 },
  "sso_ca_invalid": { "number": 2058 },
  "invalid_username": { "number": 2059 },
  "password_mismatch": { "number": 2060 },
  "password_too_short": { "number": 2061 },
  "roles_invalid": { "number": 2062 },
  "token_name_invalid": { "number": 2063 },
  "token_days_invalid": { "number": 2064 },
  "token_plans_invalid": { "number": 2065 },
  "storage_host_unknown": { "number": 3001, "see": "storages#test-it-the-green-dot" },
  "storage_refused": { "number": 3002, "see": "storages#test-it-the-green-dot" },
  "storage_no_answer": { "number": 3003, "see": "storages#test-it-the-green-dot" },
  "storage_unreachable": { "number": 3004, "see": "storages#test-it-the-green-dot" },
  "storage_auth": { "number": 3005, "see": "storages#changing-a-saved-password" },
  "storage_full": { "number": 3006, "see": "restore#when-the-storage-is-full-or-read-only" },
  "storage_read_only": { "number": 3007, "see": "restore#when-the-storage-is-full-or-read-only" },
  "storage_missing": { "number": 3008, "see": "storages#add-a-storage" },
  "storage_not_shown": { "number": 3009, "see": "storages#a-key-for-one-bucket" },
  "storage_append_only": { "number": 3010, "see": "safeguards#append-only-storages" },
  "storage_in_use": { "number": 3011 },
  "test_timeout": { "number": 3012, "see": "storages#test-it-the-green-dot" },
  "bucket_missing": { "number": 3013, "see": "storages#buckets-and-shares-the-first-folder" },
  "container_missing": { "number": 3014, "see": "storages#buckets-and-shares-the-first-folder" },
  "share_missing": { "number": 3015, "see": "storages#buckets-and-shares-the-first-folder" },
  "tls_failed": { "number": 3016, "see": "storages#certificates" },
  "cert_untrusted": { "number": 3017, "see": "storages#certificates" },
  "cert_invalid": { "number": 3018, "see": "storages#certificates" },
  "cert_key": { "number": 3019 },
  "cert_needs_https": { "number": 3020 },
  "cert_not_here": { "number": 3021 },
  "cert_too_long": { "number": 3022 },
  "cert_too_many": { "number": 3023 },
  "host_key_unknown": { "number": 3024, "see": "storages#sftp-the-servers-host-key" },
  "host_key_changed": { "number": 3025, "see": "storages#sftp-the-servers-host-key" },
  "host_key_none": { "number": 3026, "see": "storages#sftp-the-servers-host-key" },
  "host_key_not_ssh": { "number": 3027, "see": "storages#sftp-the-servers-host-key" },
  "host_key_invalid": { "number": 3028 },
  "host_key_too_many": { "number": 3029 },
  "proxy_unreachable": { "number": 3030, "see": "network#getting-out-through-a-proxy" },
  "proxy_refused": { "number": 3031, "see": "network#getting-out-through-a-proxy" },
  "proxy_login": { "number": 3032, "see": "network#getting-out-through-a-proxy" },
  "append_only_refuted": { "number": 3033, "see": "storages#append-only-storages-ransomware-protection" },
  "append_only_unmarked": { "number": 3034, "see": "storages#append-only-storages-ransomware-protection" },
  "append_only_unknown": { "number": 3035, "see": "storages#append-only-storages-ransomware-protection" },
  "append_only_not_here": { "number": 3036, "see": "storages#append-only-storages-ransomware-protection" },
  "disk_absent": { "number": 3037, "see": "storages#usb-disks" },
  "disk_not_mounted": { "number": 3038, "see": "storages#usb-disks" },
  "disk_unplugged": { "number": 3039, "see": "storages#usb-disks" },
  "disk_folder_inside": { "number": 3040, "see": "storages#usb-disks" },
  "disk_uuid_invalid": { "number": 3041 },
  "browse_unsupported": { "number": 3042 },
  "browse_too_large": { "number": 3043 },
  "rclone_failed": { "number": 3044, "see": "monitoring#the-extended-log" },
  "rclone_timeout": { "number": 3045, "see": "storages#test-it-the-green-dot" },
  "rclone_missing": { "number": 3046, "see": "cli#the-engine" },
  "login_failed": { "number": 3047 },
  "login_token_invalid": { "number": 3048 },
  "sign_in_again": { "number": 3049, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_waiting": { "number": 3050 },
  "sign_in_busy": { "number": 3051, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_late": { "number": 3052 },
  "sign_in_over": { "number": 3053 },
  "sign_in_refused": { "number": 3054, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_address": { "number": 3055, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_other": { "number": 3056 },
  "sign_in_code": { "number": 3057, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_client": { "number": 3058, "see": "cloud-drives#when-it-does-not-work" },
  "sign_in_changed": { "number": 3059 },
  "sign_in_elsewhere": { "number": 3060, "see": "cloud-drives#from-the-terminal" },
  "sign_in_failed": { "number": 3061, "see": "cloud-drives#when-it-does-not-work" },
  "drive_api_off": { "number": 3062, "see": "cloud-drives#3-turn-on-the-google-drive-api" },
  "onedrive_no_folder": { "number": 3063, "see": "cloud-drives#what-to-know-of-it" },
  "onedrive_other": { "number": 3064, "see": "cloud-drives#when-it-does-not-work" },
  "secret_server_changed": { "number": 3065, "see": "storages#changing-a-saved-password" },
  "storage_unknown": { "number": 3066 },
  "storage_none": { "number": 3067 },
  "option_not_allowed": { "number": 3068 },
  "location_invalid": { "number": 3069 },
  "repo_roots_unset": { "number": 3070, "see": "cli#allow-a-folder" },
  "repo_outside_roots": { "number": 3071, "see": "cli#allow-a-folder" },
  "repo_missing": { "number": 4001, "see": "troubleshooting#a-storage-that-is-lost" },
  "repo_locked": { "number": 4002, "see": "troubleshooting#backups-and-other-operations" },
  "repo_wrong_password": { "number": 4003, "see": "keys#while-a-key-changes-and-after" },
  "repo_damaged": { "number": 4004, "see": "troubleshooting#a-damaged-repository" },
  "repo_busy": { "number": 4005, "see": "schedules#how-runs-share-the-machine" },
  "repo_not_free": { "number": 4006, "see": "schedules#how-runs-share-the-machine" },
  "repo_init_failed": { "number": 4007, "see": "storages#test-it-the-green-dot" },
  "repo_unknown": { "number": 4008 },
  "repo_is_main": { "number": 4009 },
  "repo_path_taken": { "number": 4010 },
  "repo_path_invalid": { "number": 4011 },
  "repo_in_source": { "number": 4012 },
  "restic_failed": { "number": 4013, "see": "monitoring#the-extended-log" },
  "restic_bad_output": { "number": 4014, "see": "troubleshooting#reporting-a-bug" },
  "restic_missing": { "number": 4015, "see": "cli#the-engine" },
  "check_incomplete": { "number": 4016, "see": "troubleshooting#a-damaged-repository" },
  "check_no_snapshot": { "number": 4017, "see": "troubleshooting#a-damaged-repository" },
  "prune_no_snapshot": { "number": 4018, "see": "troubleshooting#a-damaged-repository" },
  "prune_unseen": { "number": 4019, "see": "troubleshooting#a-damaged-repository" },
  "restore_test_failed": { "number": 4020, "see": "restore#restore-tests" },
  "restore_mismatch": { "number": 4021, "see": "troubleshooting#a-damaged-repository" },
  "restore_test_empty": { "number": 4022, "see": "restore#restore-tests" },
  "restore_test_untold": { "number": 4023 },
  "forget_failed": { "number": 4024, "see": "schedules#retention" },
  "retention_waits": { "number": 4025, "see": "plans#when-a-disk-is-not-mounted" },
  "retention_forever": { "number": 4026 },
  "retention_empty": { "number": 4027 },
  "clock_wrong": { "number": 4028, "see": "troubleshooting#backups-and-other-operations" },
  "not_append_only": { "number": 4029 },
  "maintenance_empty": { "number": 4030 },
  "snapshot_unknown": { "number": 4031 },
  "snapshot_pinned": { "number": 4032, "see": "restore#pin-a-snapshot" },
  "snapshots_protected": { "number": 4033, "see": "safeguards#protect_snapshots" },
  "no_snapshot": { "number": 4034 },
  "deletions_delayed": { "number": 4035, "see": "safeguards#delayed-deletions" },
  "deletions_full": { "number": 4036, "see": "safeguards#delayed-deletions" },
  "deletions_invalid": { "number": 4037 },
  "delete_delay_forced": { "number": 4038 },
  "pin_replica_failed": { "number": 4039 },
  "replica_failed": { "number": 4040, "see": "plans#copies-3-2-1" },
  "replica_env_conflict": { "number": 4041, "see": "plans#copies-3-2-1" },
  "copy_empty": { "number": 4042 },
  "copy_unplugged": { "number": 4043, "see": "storages#usb-disks" },
  "global_key_unset": { "number": 4044, "see": "keys#set-or-change-the-global-key" },
  "own_key_missing": { "number": 4045, "see": "keys#a-repositorys-key" },
  "key_changing": { "number": 4046 },
  "key_change_needed": { "number": 4047 },
  "key_old_kept": { "number": 4048, "see": "keys#while-a-key-changes-and-after" },
  "key_required": { "number": 4049 },
  "key_too_short": { "number": 4050 },
  "keys_invalid": { "number": 4051 },
  "login_invalid": { "number": 4052 },
  "command_empty": { "number": 4053 },
  "command_not_allowed": { "number": 4054, "see": "plans#restic-console" },
  "command_too_long": { "number": 4055 },
  "flag_not_allowed": { "number": 4056, "see": "plans#restic-console" },
  "argument_not_allowed": { "number": 4057, "see": "plans#restic-console" },
  "check_unseen": { "number": 4058, "see": "troubleshooting#a-damaged-repository" },
  "copy_unseen": { "number": 4059, "see": "plans#copies-3-2-1" },
  "snapshot_damaged": { "number": 4060, "see": "troubleshooting#a-damaged-snapshot" },
  "index_damaged": { "number": 4061, "see": "troubleshooting#a-damaged-index-or-key" },
  "key_damaged": { "number": 4062, "see": "troubleshooting#a-damaged-index-or-key" },
  "repo_config_damaged": { "number": 4063, "see": "troubleshooting#a-damaged-index-or-key" },
  "index_gone": { "number": 4064, "see": "troubleshooting#a-storage-whose-lists-are-late" },
  "already_queued": { "number": 5001 },
  "plan_busy": { "number": 5002 },
  "plan_unknown": { "number": 5003 },
  "plan_invalid": { "number": 5004, "see": "plans#change-a-plan" },
  "cancelled": { "number": 5005 },
  "backup_incomplete": { "number": 5006, "see": "troubleshooting#backups-and-other-operations" },
  "backup_mended": { "number": 5007, "see": "troubleshooting#a-damaged-repository" },
  "fewer_files": { "number": 5008, "see": "plans#when-a-disk-is-not-mounted" },
  "no_files": { "number": 5009, "see": "plans#when-a-disk-is-not-mounted" },
  "never_files": { "number": 5010, "see": "plans#when-a-disk-is-not-mounted" },
  "other_disk": { "number": 5011, "see": "plans#when-a-disk-is-not-mounted" },
  "part_silent": { "number": 5012, "see": "plans#when-a-share-does-not-answer" },
  "part_unmounted": { "number": 5013, "see": "plans#when-a-disk-is-not-mounted" },
  "paths_unmounted": { "number": 5014, "see": "plans#when-a-disk-is-not-mounted" },
  "paths_missing": { "number": 5015, "see": "plans#when-a-disk-is-not-mounted" },
  "paths_are_links": { "number": 5016, "see": "plans#folders-of-this-machine" },
  "folder_silent": { "number": 5017, "see": "plans#when-a-share-does-not-answer" },
  "made_elsewhere": { "number": 5018, "see": "troubleshooting#two-machines-with-the-same-plans" },
  "repo_inside": { "number": 5019, "see": "install#out-of-the-container" },
  "hook_failed": { "number": 5020, "see": "sources#hooks" },
  "hook_timeout": { "number": 5021, "see": "sources#what-a-hook-gets" },
  "hook_unsafe": { "number": 5022, "see": "sources#where-hooks-come-from" },
  "hook_unknown": { "number": 5023, "see": "sources#where-hooks-come-from" },
  "dump_failed": { "number": 5024, "see": "sources#database-dumps" },
  "dump_not_all": { "number": 5025, "see": "sources#what-the-database-user-has-to-see" },
  "dump_program_missing": { "number": 5026, "see": "sources#on-this-machine" },
  "podman_no_namespace": { "number": 5027, "see": "sources#in-a-container" },
  "containers_uncovered": { "number": 5028, "see": "plans#containers" },
  "containers_early": { "number": 5029, "see": "plans#while-their-files-are-read" },
  "containers_ran": { "number": 5030, "see": "plans#while-their-files-are-read" },
  "containers_down": { "number": 5031, "see": "troubleshooting#backups-and-other-operations" },
  "containers_stop_off": { "number": 5032, "see": "plans#while-their-files-are-read" },
  "container_invalid": { "number": 5033, "see": "plans#containers" },
  "container_not_here": { "number": 5034 },
  "snapshot_failed": { "number": 5035, "see": "sources#filesystem-snapshots-zfs-btrfs" },
  "snapshot_unsupported": { "number": 5036, "see": "sources#filesystem-snapshots-zfs-btrfs" },
  "snapshot_no_program": { "number": 5037, "see": "sources#allow-it" },
  "snapshot_no_namespace": { "number": 5038, "see": "sources#allow-it" },
  "snapshot_no_device": { "number": 5039, "see": "sources#allow-it" },
  "source_empty": { "number": 5040, "see": "plans#a-folder-of-a-storage" },
  "download_failed": { "number": 5041, "see": "plans#a-folder-of-a-storage" },
  "staging_invalid": { "number": 5042, "see": "environment#folders-and-roots" },
  "staging_not_empty": { "number": 5043, "see": "environment#folders-and-roots" },
  "source_storage_invalid": { "number": 5044 },
  "source_path_invalid": { "number": 5045 },
  "source_holds_repository": { "number": 5046 },
  "source_one": { "number": 5047 },
  "backup_roots_unset": { "number": 5048, "see": "cli#allow-a-folder" },
  "path_outside_roots": { "number": 5049, "see": "cli#allow-a-folder" },
  "path_unreadable": { "number": 5050 },
  "path_not_folder": { "number": 5051 },
  "paths_none": { "number": 5052 },
  "exclude_invalid": { "number": 5053, "see": "plans#filters" },
  "dry_run_busy": { "number": 5054 },
  "dry_run_unavailable": { "number": 5055, "see": "cli#the-engine" },
  "dry_run_folders_only": { "number": 5056 },
  "cron_fields": { "number": 5057, "see": "schedules#cron-syntax" },
  "cron_value": { "number": 5058, "see": "schedules#cron-syntax" },
  "cron_range": { "number": 5059, "see": "schedules#cron-syntax" },
  "cron_never": { "number": 5060, "see": "schedules#cron-syntax" },
  "window_empty": { "number": 5061 },
  "step_incomplete": { "number": 5062 },
  "restore_nothing": { "number": 6001, "see": "restore#find-a-lost-file" },
  "path_missing": { "number": 6002, "see": "restore#find-a-lost-file" },
  "in_the_way": { "number": 6003, "see": "restore#files-already-there" },
  "restore_full": { "number": 6004, "see": "restore#the-preview" },
  "restore_lost": { "number": 6005, "see": "restore#restore" },
  "restore_unwritten": { "number": 6006, "see": "troubleshooting#backups-and-other-operations" },
  "restore_bare": { "number": 6007, "see": "restore#restore" },
  "restore_folders": { "number": 6008, "see": "restore#files-already-there" },
  "restore_merged": { "number": 6009, "see": "restore#restore" },
  "restore_linked": { "number": 6010, "see": "restore#files-already-there" },
  "restore_unmounted": { "number": 6011, "see": "restore#when-the-disk-is-not-mounted" },
  "restore_read_only": { "number": 6012, "see": "restore#what-stays-closed" },
  "restore_inside": { "number": 6013, "see": "install#out-of-the-container" },
  "restore_backup_failed": { "number": 6014, "see": "restore#safeguards-of-a-restore-over-files" },
  "restore_no_backup_first": { "number": 6015, "see": "restore#safeguards-of-a-restore-over-files" },
  "containers_not_stopped": { "number": 6016, "see": "plans#while-their-files-are-read" },
  "restore_keep_failed": { "number": 6017 },
  "restore_over_repository": { "number": 6018, "see": "plans#when-the-repositories-are-among-the-folders" },
  "restore_rollback_filters": { "number": 6019, "see": "restore#files-already-there" },
  "restore_rollback_empty": { "number": 6020, "see": "restore#files-already-there" },
  "restore_in_place_unsupported": { "number": 6021 },
  "restore_inplace_unset": { "number": 6022, "see": "cli#allow-a-folder" },
  "restore_outside_inplace": { "number": 6023, "see": "cli#allow-a-folder" },
  "restore_outside_plan": { "number": 6024 },
  "restore_roots_unset": { "number": 6025, "see": "cli#allow-a-folder" },
  "restore_outside_roots": { "number": 6026, "see": "cli#allow-a-folder" },
  "restore_exists": { "number": 6027 },
  "restore_cannot_create": { "number": 6028 },
  "restore_folder_invalid": { "number": 6029 },
  "restore_name_invalid": { "number": 6030 },
  "restore_into_invalid": { "number": 6031 },
  "restore_existing_invalid": { "number": 6032 },
  "restore_option_invalid": { "number": 6033 },
  "restore_path_invalid": { "number": 6034 },
  "restore_paths_invalid": { "number": 6035 },
  "snapshot_invalid": { "number": 6036 },
  "snapshots_invalid": { "number": 6037 },
  "pattern_invalid": { "number": 6038 },
  "preview_busy": { "number": 6039 },
  "name_untold": { "number": 6040 },
  "range_invalid": { "number": 6041 },
  "archive_no_room": { "number": 6042, "see": "restore#download-at-once-or-prepared-first" },
  "archive_gone": { "number": 6043, "see": "restore#download-at-once-or-prepared-first" },
  "archive_invalid": { "number": 6044 },
  "downloads_invalid": { "number": 6045, "see": "environment#folders-and-roots" },
  "downloads_not_empty": { "number": 6046, "see": "environment#folders-and-roots" },
  "downloads_open": { "number": 6047, "see": "environment#folders-and-roots" },
  "required": { "number": 9001 },
  "invalid_config": { "number": 9002 },
  "not_text": { "number": 9003 },
  "not_list": { "number": 9004 },
  "not_bool": { "number": 9005 },
  "text_invalid": { "number": 9006 },
  "format_invalid": { "number": 9007 },
  "choice_invalid": { "number": 9008 },
  "number_range": { "number": 9009 },
  "too_many": { "number": 9010 },
  "id_invalid": { "number": 9011 },
  "path_invalid": { "number": 9012 },
  "host_invalid": { "number": 9013 },
  "url_invalid": { "number": 9014 },
  "email_invalid": { "number": 9015 },
  "ipv4_invalid": { "number": 9016 },
  "mac_invalid": { "number": 9017 },
  "time_invalid": { "number": 9018 },
  "tag_invalid": { "number": 9019 },
  "subset_invalid": { "number": 9020 },
  "secret_invalid": { "number": 9021 },
  "secret_multiline": { "number": 9022 },
  "passphrase_required": { "number": 9023 },
  "passphrase_too_short": { "number": 9024 }
};

// How a code begins, and a code in a text.
const CODE_HEAD = "QR-";
const CODE_IN_TEXT = /\bQR-(\d{4})\b/;

// The name of the error with a number; "" for a number of none.
function errorOf(number) {
  return Object.keys(ERRORS).find((name) => ERRORS[name].number === number) || "";
}

// Whether there is more to say of an error than its words do.
function hasMore(name) {
  return Boolean(ERRORS[name] && (ERRORS[name].see || I18N.strings[`explain.${name}`]));
}

// The words of an error with its code after them, where there is more to say of it: "The storage is full… (QR-3006)".
function withCode(words, name) {
  return hasMore(name) ? `${words} (${CODE_HEAD}${ERRORS[name].number})` : words;
}

// An error in words, with its code.
function sayError(name, params = {}) {
  return withCode(t(`error.${name}`, params), name);
}

// ---------------------------
//   What it means
// ---------------------------

// Where the documentation is read.
const DOCUMENTATION = "https://docs.drsprojects.app/quickrest/";

// The address of a page of the documentation, and of a section of it: "storages#certificates".
function documentationOf(see) {
  const [page, section] = see.split("#");
  return `${DOCUMENTATION}${page}/${section ? `#${section}` : ""}`;
}

// Say what an error means and what to do about it, over whatever is open: that stays as it is.
function explainError(number) {
  const name = errorOf(number);
  if (!name) return;
  const { see } = ERRORS[name];
  const more = I18N.strings[`explain.${name}`];
  const dialog = el("dialog", { class: "dialog explain", "aria-labelledby": "explain-title" },
    el("div", { class: "dialog-head" }, el("h2", { id: "explain-title", text: `${CODE_HEAD}${number}` }), iconButton("close", t("action.close"), () => dialog.close(), "ghost")),
    el("div", { class: "stack explain-body" },
      // Without the address, the name or the number that it has where it was said.
      el("p", {}, el("strong", { text: t(`error.${name}`).replace(/\{[a-z_]+\}/g, "…") })),
      more ? el("p", { text: more }) : null,
      el("div", { class: "explain-foot" },
        see ? el("a", { href: documentationOf(see), target: "_blank", rel: "noopener noreferrer", text: t("errors.more") }) : null,
        el("span", { class: "muted small mono", text: name }))));
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}

// ---------------------------
//   The codes in the texts
// ---------------------------

// Where a code stays text: what is pressed or typed already, and the title of what explains it.
const CODE_STAYS = "a, button, h2, option, textarea, title";

// A code as a link to what it means: shown here, and in the documentation for who opens it in another tab.
function codeLink(number) {
  return el("a", { class: "error-code", href: `${DOCUMENTATION}errors/#qr-${number}`, target: "_blank", rel: "noopener noreferrer", title: t("errors.help"), text: `${CODE_HEAD}${number}`, onclick: (event) => {
    event.stopPropagation();
    if (event.ctrlKey || event.metaKey || event.shiftKey) return;
    event.preventDefault();
    explainError(number);
  } });
}

// Make a link of each code in the texts in a node, whoever wrote them.
function openCodes(node) {
  const texts = [node];
  if (node.nodeType !== Node.TEXT_NODE) {
    const all = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    while (all.nextNode()) texts.push(all.currentNode);
  }
  for (let text of texts.filter((one) => one.nodeType === Node.TEXT_NODE)) {
    for (let found = CODE_IN_TEXT.exec(text.data); found; found = CODE_IN_TEXT.exec(text.data)) {
      const number = Number(found[1]);
      if (!errorOf(number) || !text.parentElement || text.parentElement.closest(CODE_STAYS)) break;
      const code = text.splitText(found.index);
      text = code.splitText(found[0].length);
      code.replaceWith(codeLink(number));
    }
  }
}

// Watch the page for texts with a code in them.
function watchCodes() {
  new MutationObserver((changes) => {
    for (const { addedNodes } of changes) addedNodes.forEach(openCodes);
  }).observe(document.body, { childList: true, subtree: true });
}
