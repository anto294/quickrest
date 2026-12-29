//! The metrics, in the Prometheus text format.

use super::{
    App, Arc, BACKUP, CHECK, DONE, IntoResponse, Response, SUCCESS, State, VERIFY, VERSION, Value, WARNING, blocking, header,
};
use crate::history::{FAILED, LOOKED};
use std::fmt::Write as _;

// ---------------------------
//   g15
// ---------------------------
/// A number as Python's "%.15g" (what Prometheus reads back exactly for the values here).
pub fn g15(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    if value == 0.0 {
        return "0".into();
    }
    let scientific = format!("{value:.14e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text.to_string()
        }
    };
    if !(-4..15).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim(mantissa), exponent.abs());
    }
    let decimals = usize::try_from(14 - exponent).unwrap_or(0);
    trim(&format!("{value:.decimals$}"))
}

// ---------------------------
//   labels
// ---------------------------
/// Prometheus labels, escaped.
pub(super) fn labels(pairs: &[(&str, &str)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let items: Vec<String> = pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{key}=\"{}\"",
                value.replace('\\', "\\\\").replace('\n', "\\n").replace('"', "\\\"")
            )
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// The samples of a metric: (labels, value).
pub(super) type Samples = Vec<(Vec<(&'static str, String)>, f64)>;

// ---------------------------
//   get_metrics
// ---------------------------
/// The state in the Prometheus text format: the last backup of each plan, the size of each repository.
pub(super) async fn get_metrics(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    let collected = blocking(move || {
        let config = parts.store.config();
        let mut text = String::new();
        let mut metric = |name: &str, help: &str, samples: &Samples| {
            let _ = writeln!(text, "# HELP quickrest_{name} {help}");
            let _ = writeln!(text, "# TYPE quickrest_{name} gauge");
            for (pairs, value) in samples {
                let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let _ = writeln!(text, "quickrest_{name}{} {}", labels(&pairs), g15(*value));
            }
        };
        metric("up", "QuickRest runs.", &vec![(vec![("version", VERSION.clone())], 1.0)]);
        #[allow(clippy::cast_precision_loss)]
        let active = parts.engine.active_count() as f64;
        metric("operations_active", "Operations queued or running.", &vec![(vec![], active)]);
        let (mut status, mut ok, mut duration, mut added) = (Samples::new(), Samples::new(), Samples::new(), Samples::new());
        let (mut copied, mut behind) = (Samples::new(), Samples::new());
        for plan in &config.plans {
            let tags = vec![("plan", plan.name.clone()), ("id", plan.id.clone())];
            for copy in crate::copies::told(&parts.history, plan, crate::history::now()).unwrap_or_default() {
                let repo = config.repos.iter().find(|repo| copy["repo"] == repo.id.as_str());
                let Some(repo) = repo else { continue };
                let tags = vec![
                    ("plan", plan.name.clone()),
                    ("repo", repo.name.clone()),
                    ("id", repo.id.clone()),
                ];
                if let Some(has) = copy["has"].as_f64() {
                    copied.push((tags.clone(), has));
                }
                behind.push((tags, if copy["behind"] == true { 1.0 } else { 0.0 }));
            }
            if let Ok(Some(last)) = parts.history.last(BACKUP, Some(&plan.id), None, DONE) {
                let value = match last.row.status.as_str() {
                    SUCCESS => 0.0,
                    WARNING => 1.0,
                    _ => 2.0,
                };
                status.push((tags.clone(), value));
            }
            if let Ok(Some(good)) = parts.history.last_good(BACKUP, &plan.id) {
                ok.push((tags.clone(), good.row.ended.unwrap_or(0.0)));
                if let (Some(started), Some(ended)) = (good.row.started, good.row.ended) {
                    // Not less than none, when the clock was set back meanwhile.
                    duration.push((tags.clone(), (ended - started).max(0.0)));
                }
                if let Some(bytes) = good
                    .row
                    .summary
                    .as_ref()
                    .and_then(|s| s.get("data_added"))
                    .and_then(Value::as_f64)
                {
                    added.push((tags, bytes));
                }
            }
        }
        metric(
            "backup_last_status",
            "The last backup of the plan: 0 success, 1 warning, 2 failed.",
            &status,
        );
        metric(
            "backup_last_success_timestamp_seconds",
            "When the last successful backup of the plan ended.",
            &ok,
        );
        metric(
            "backup_last_duration_seconds",
            "How long the last successful backup took.",
            &duration,
        );
        metric(
            "backup_last_added_bytes",
            "Bytes the last successful backup added (before compression).",
            &added,
        );
        metric(
            "copy_newest_timestamp_seconds",
            "When the newest backup that the copy has was made.",
            &copied,
        );
        metric(
            "copy_behind",
            "1 when the copy has lacked something for longer than its plan allows.",
            &behind,
        );
        let (mut size, mut tested) = (Samples::new(), Samples::new());
        let (mut checks, mut restores) = (Samples::new(), Samples::new());
        for repo in &config.repos {
            let tags = vec![("repo", repo.name.clone()), ("id", repo.id.clone())];
            for (kind, samples) in [(CHECK, &mut checks), (VERIFY, &mut restores)] {
                if let Ok(Some(last)) = parts.history.last(kind, None, Some(&repo.id), LOOKED) {
                    samples.push((tags.clone(), if last.row.status == FAILED { 2.0 } else { 0.0 }));
                }
            }
            tested.push((
                tags.clone(),
                if parts.store.tested("repo", &repo.id)["state"] == "ok" {
                    1.0
                } else {
                    0.0
                },
            ));
            let last_stats: Value = parts
                .history
                .get_meta(&format!("stats:{}", repo.id))
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            if let Some(total) = last_stats.get("total_size").and_then(Value::as_f64) {
                size.push((tags, total));
            }
        }
        metric("repo_size_bytes", "Size of the repository at its last statistics.", &size);
        metric(
            "repo_tested",
            "1 when the repository was tested with its current configuration.",
            &tested,
        );
        metric(
            "check_last_status",
            "The last check of the repository: 0 success, 2 failed.",
            &checks,
        );
        metric(
            "restore_test_last_status",
            "The last restore test of the repository: 0 success, 2 failed.",
            &restores,
        );
        text
    })
    .await;
    match collected {
        Ok(text) => ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], text).into_response(),
        Err(response) => response,
    }
}
