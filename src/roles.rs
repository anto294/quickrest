//! Roles: who may do what, for the people of the web UI and the API tokens.
//!
//! Four roles, each a set of permissions; a person or a token has one or more:
//!
//! - viewer: sees the plans, storages, operations, logs, the dashboard and the report;
//! - operator: also runs backups, checks, tests and maintenance, and cancels operations;
//! - restorer: also browses the files of the snapshots, downloads them (at once, or prepared
//!   on this machine first) and restores them:
//!   into a new folder of RESTORE_ROOTS, or over the files in place where
//!   RESTORE_INPLACE_ROOTS allows it, with the password again (restoring.rs);
//! - admin: everything, the configuration, the keys, the people and the tokens included.
//!
//! Every role sees what a viewer sees. The gateway knows who is logged in and says it in
//! HEADER_ROLES (and, for a token kept to some plans, HEADER_PLANS); the core decides with
//! need(), from the route the request matched: a route not listed there is for admins
//! only, so a new route is closed until it is placed.

use std::collections::BTreeSet;

use axum::http::Method;

/// The roles, in the order the page shows them.
pub const ROLES: &[&str] = &[VIEWER, OPERATOR, RESTORER, ADMIN];
/// Sees everything that is not a secret or a file of a snapshot.
pub const VIEWER: &str = "viewer";
/// Runs what is configured.
pub const OPERATOR: &str = "operator";
/// Browses the snapshots and restores.
pub const RESTORER: &str = "restorer";
/// Everything.
pub const ADMIN: &str = "admin";
/// The most plans a token can be kept to.
pub const MAX_PLANS: usize = 100;

// ---------------------------
//   Need
// ---------------------------
/// What a request needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Any role.
    View,
    /// operator or admin.
    Run,
    /// restorer or admin.
    Restore,
    /// operator, restorer or admin: of what a restorer may stop, the handler has the last word.
    Stop,
    /// admin.
    Admin,
}

// ---------------------------
//   parse
// ---------------------------
/// The roles of a list ("operator,restorer", or the items of a JSON array): None when one
/// is not a role, or none is given.
pub fn parse<'a>(items: impl IntoIterator<Item = &'a str>) -> Option<Vec<String>> {
    let mut roles = BTreeSet::new();
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let role = ROLES.iter().find(|r| **r == item)?;
        roles.insert(*role);
    }
    if roles.is_empty() {
        return None;
    }
    // In the order of ROLES, so the same roles are always written alike.
    Some(
        ROLES
            .iter()
            .filter(|r| roles.contains(*r))
            .map(|r| (*r).to_string())
            .collect(),
    )
}

// ---------------------------
//   allows
// ---------------------------
/// Whether roles give what need asks for.
pub fn allows(roles: &[String], need: Need) -> bool {
    let has = |role: &str| roles.iter().any(|r| r == role);
    if has(ADMIN) {
        return true;
    }
    match need {
        Need::View => ROLES.iter().any(|r| has(r)),
        Need::Run => has(OPERATOR),
        Need::Restore => has(RESTORER),
        Need::Stop => has(OPERATOR) || has(RESTORER),
        Need::Admin => false,
    }
}

// ---------------------------
//   need
// ---------------------------
/// What a request of the core needs: by its method and the route it matched (template, as
/// "/api/v1/plans/{plan}/{op}"), and for the routes of several operations by the path.
///
/// Admin unless listed: the routes that change the configuration, the secrets, quickrest's
/// own state, the people or the machine's folders (the file browser of a plan lists any
/// folder in BACKUP_ROOTS) are not listed.
pub fn need(method: &Method, template: &str, path: &str) -> Need {
    let last = path.rsplit('/').next().unwrap_or_default();
    match (method.as_str(), template) {
        (
            "GET" | "HEAD",
            "/healthz"
            | "/metrics"
            | "/api/v1/status"
            | "/api/v1/config"
            | "/api/v1/dashboard"
            | "/api/v1/report"
            | "/api/v1/operations"
            | "/api/v1/operations/{op}"
            | "/api/v1/operations/{op}/steps"
            | "/api/v1/logs"
            | "/api/v1/cron"
            | "/api/v1/calendar"
            | "/api/v1/calendar/past"
            | "/api/v1/disks"
            | "/api/v1/system"
            | "/api/v1/deletions"
            | "/api/v1/repos/{repo}/snapshots",
        ) => Need::View,
        (
            "GET" | "HEAD",
            "/api/v1/repos/{repo}/ls"
            | "/api/v1/repos/{repo}/diff"
            | "/api/v1/repos/{repo}/find"
            | "/api/v1/repos/{repo}/download"
            | "/api/v1/archives"
            | "/api/v1/repos/{repo}/archives"
            | "/api/v1/repos/{repo}/archives/{archive}"
            | "/api/v1/restore/folders",
        )
        // Who may take files out of a snapshot may have them prepared, and delete what is ready.
        | ("DELETE", "/api/v1/repos/{repo}/archives/{archive}")
        // A preview writes nothing; it names the files in place it would change.
        | (
            "POST",
            "/api/v1/repos/{repo}/restore" | "/api/v1/repos/{repo}/restore/preview" | "/api/v1/repos/{repo}/archives",
        ) => Need::Restore,
        // Keeping a snapshot that waits to be deleted deletes nothing, nor does pinning one
        // (unpinning lets the retention remove it: admin, and the password again).
        (
            "POST",
            "/api/v1/storages/{storage}/test"
            | "/api/v1/repos/{repo}/test"
            | "/api/v1/deletions/keep"
            | "/api/v1/repos/{repo}/snapshots/pin",
        ) => Need::Run,
        ("POST", "/api/v1/operations/{op}/cancel") => Need::Stop,
        // A backup now and the plan's retention; the console is for admins (it reads files).
        ("POST", "/api/v1/plans/{plan}/{op}") if matches!(last, "run" | "forget") => Need::Run,
        // A new recovery key changes the keys of the repository.
        ("POST", "/api/v1/repos/{repo}/{op}") if matches!(last, "prune" | "check" | "unlock" | "stats" | "verify") => {
            Need::Run
        }
        _ => Need::Admin,
    }
}

// ---------------------------
//   in_scope
// ---------------------------
/// Whether a request of a token kept to some plans may go on: only the routes of one plan
/// (its backup, its retention), of one repository (when it is one of those plans') and of
/// one operation (the handler checks the operation's repository), but for the one that changes
/// which repository is the plan's own, a change of the configuration. repos says which plan each
/// repository belongs to.
pub fn in_scope(template: &str, path: &str, plans: &[String], plan_of_repo: impl Fn(&str) -> Option<String>) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let id = parts.get(4).copied().unwrap_or_default();
    if template.starts_with("/api/v1/plans/{plan}/") {
        return plans.iter().any(|p| p == id);
    }
    if template.starts_with("/api/v1/repos/{repo}/") {
        return template != "/api/v1/repos/{repo}/use" && plan_of_repo(id).is_some_and(|plan| plans.contains(&plan));
    }
    template.starts_with("/api/v1/operations/{op}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_needs() {
        assert_eq!(
            parse(["restorer", "operator", " ", "operator"]),
            Some(vec![OPERATOR.to_string(), RESTORER.to_string()])
        );
        assert_eq!(parse(["root"]), None);
        assert_eq!(parse([""]), None);
        let roles = |list: &[&str]| list.iter().map(|r| (*r).to_string()).collect::<Vec<_>>();
        assert!(allows(&roles(&[VIEWER]), Need::View));
        assert!(!allows(&roles(&[VIEWER]), Need::Run));
        assert!(allows(&roles(&[OPERATOR]), Need::Run));
        assert!(!allows(&roles(&[OPERATOR]), Need::Restore));
        assert!(allows(&roles(&[RESTORER]), Need::Restore));
        assert!(!allows(&roles(&[RESTORER, OPERATOR]), Need::Admin));
        for (role, may) in [(VIEWER, false), (OPERATOR, true), (RESTORER, true), (ADMIN, true)] {
            assert_eq!(allows(&roles(&[role]), Need::Stop), may, "{role}");
        }
        assert!(allows(&roles(&[ADMIN]), Need::Admin));
        assert!(!allows(&[], Need::View));
        assert!(!allows(&roles(&["nobody"]), Need::View));

        let get = Method::GET;
        let post = Method::POST;
        assert_eq!(need(&get, "/api/v1/status", "/api/v1/status"), Need::View);
        assert_eq!(need(&post, "/api/v1/status", "/api/v1/status"), Need::Admin);
        assert_eq!(need(&get, "/api/v1/browse", "/api/v1/browse"), Need::Admin);
        assert_eq!(need(&get, "/api/v1/calendar/past", "/api/v1/calendar/past"), Need::View);
        assert_eq!(
            need(&post, "/api/v1/operations/{op}/cancel", "/api/v1/operations/12/cancel"),
            Need::Stop
        );
        // A restore and its preview, and the folders it may be sent to, are a restorer's.
        for route in ["/api/v1/repos/{repo}/restore", "/api/v1/repos/{repo}/restore/preview"] {
            assert_eq!(need(&post, route, "/api/v1/repos/abcd1234/restore"), Need::Restore);
        }
        assert_eq!(
            need(&get, "/api/v1/restore/folders", "/api/v1/restore/folders"),
            Need::Restore
        );
        assert_eq!(
            need(&get, "/api/v1/repos/{repo}/ls", "/api/v1/repos/abcd1234/ls"),
            Need::Restore
        );
        assert_eq!(
            need(&post, "/api/v1/plans/{plan}/{op}", "/api/v1/plans/abcd1234/run"),
            Need::Run
        );
        assert_eq!(
            need(&post, "/api/v1/plans/{plan}/{op}", "/api/v1/plans/abcd1234/command"),
            Need::Admin
        );
        assert_eq!(
            need(&post, "/api/v1/repos/{repo}/{op}", "/api/v1/repos/abcd1234/check"),
            Need::Run
        );
        assert_eq!(
            need(&post, "/api/v1/repos/{repo}/{op}", "/api/v1/repos/abcd1234/recovery"),
            Need::Admin
        );
        // Pinning keeps more: an operator may. Unpinning lets the retention remove it.
        assert_eq!(
            need(
                &post,
                "/api/v1/repos/{repo}/snapshots/pin",
                "/api/v1/repos/abcd1234/snapshots/pin"
            ),
            Need::Run
        );
        assert_eq!(
            need(
                &post,
                "/api/v1/repos/{repo}/snapshots/unpin",
                "/api/v1/repos/abcd1234/snapshots/unpin"
            ),
            Need::Admin
        );
        assert_eq!(
            need(&Method::PUT, "/api/v1/plans/{plan}", "/api/v1/plans/abcd1234"),
            Need::Admin
        );
        // A dry run walks whole folders as root: an admin's, as writing the plan is.
        assert_eq!(need(&post, "/api/v1/plans/dry-run", "/api/v1/plans/dry-run"), Need::Admin);

        let plans = vec!["abcd1234".to_string()];
        let of = |repo: &str| (repo == "rrrr1111" || repo == "abcd1234").then(|| "abcd1234".to_string());
        assert!(in_scope(
            "/api/v1/plans/{plan}/{op}",
            "/api/v1/plans/abcd1234/run",
            &plans,
            of
        ));
        assert!(!in_scope(
            "/api/v1/plans/{plan}/{op}",
            "/api/v1/plans/zzzz9999/run",
            &plans,
            of
        ));
        assert!(in_scope(
            "/api/v1/repos/{repo}/snapshots",
            "/api/v1/repos/rrrr1111/snapshots",
            &plans,
            of
        ));
        assert!(!in_scope(
            "/api/v1/repos/{repo}/snapshots",
            "/api/v1/repos/zzzz9999/snapshots",
            &plans,
            of
        ));
        // Which repository is the plan's own is a change of the configuration.
        assert!(!in_scope(
            "/api/v1/repos/{repo}/use",
            "/api/v1/repos/rrrr1111/use",
            &plans,
            of
        ));
        assert!(in_scope("/api/v1/operations/{op}", "/api/v1/operations/12", &plans, of));
        assert!(!in_scope("/api/v1/status", "/api/v1/status", &plans, of));
        assert!(!in_scope("/api/v1/operations", "/api/v1/operations", &plans, of));
        assert!(!in_scope("/api/v1/calendar/past", "/api/v1/calendar/past", &plans, of));
    }
}
