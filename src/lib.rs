//! quickrest: a secure web UI for restic backups.
//!
//! One binary, two processes. The core (run as root) holds the configuration, the secrets,
//! the scheduler and the operations (restic and rclone), and answers a JSON API on a Unix
//! socket only. The gateway (`quickrest gateway`, started by the core as WEBUI_USER) holds
//! everything the network reaches: the port, TLS, the login and the static files, and passes
//! the requests it let through to the core.

// Tests name related values alike (repo, repos) and check emptiness as they read best.
#![cfg_attr(test, allow(clippy::similar_names, clippy::assert_is_empty))]

pub mod alerts;
pub mod alive;
pub mod api;
pub mod appendonly;
pub mod approvals;
pub mod archives;
pub mod assets;
pub mod auth;
pub mod certs;
pub mod checked;
pub mod cli;
pub mod clock;
pub mod config;
pub mod console;
pub mod consts;
pub mod containers;
pub mod copies;
pub mod core;
pub mod counts;
pub mod cron;
pub mod dashboard;
pub mod dbdump;
pub mod declared;
pub mod deletions;
pub mod disks;
pub mod email;
pub mod engine;
pub mod environment;
pub mod errors;
pub mod fssnap;
pub mod gateway;
pub mod ground;
pub mod held;
pub mod history;
pub mod hostkeys;
pub mod keys;
pub mod notify;
pub mod oidc;
pub mod onedrive;
pub mod paths;
pub mod privsep;
pub mod procs;
pub mod providers;
pub mod proxy;
pub mod qr;
pub mod random;
pub mod rclone;
pub mod reach;
pub mod recovery;
pub mod restic;
pub mod restoring;
pub mod roles;
pub mod rpo;
pub mod samename;
pub mod scheduler;
pub mod sealing;
pub mod selfbackup;
pub mod signin;
pub mod single;
pub mod steps;
pub mod storage;
pub mod store;
pub mod syslog;
pub mod text;
pub mod tls;
pub mod tokens;
pub mod totp;
pub mod transit;
pub mod updates;
pub mod vault;
pub mod wake;
