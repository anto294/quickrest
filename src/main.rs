//! Start quickrest: `quickrest` runs the core (as root), `quickrest gateway` the gateway (started by the core).

use std::process::ExitCode;
use std::sync::Arc;

use quickrest::consts::{Env, VERSION, env_text};
use quickrest::procs::LogBuffer;
use quickrest::{core, gateway};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

// ---------------------------
//   stop_on_signals
// ---------------------------
/// A token cancelled by SIGTERM or SIGINT.
fn stop_on_signals() -> std::io::Result<CancellationToken> {
    let stop = CancellationToken::new();
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    let token = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        token.cancel();
    });
    Ok(stop)
}

// ---------------------------
//   main
// ---------------------------
/// Run the core, or the gateway with the argument "gateway", until SIGTERM or SIGINT.
#[tokio::main]
async fn main() -> ExitCode {
    // Everything written (configuration, secrets, history, the gateway's credentials) is its owner's alone.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let env: Env = std::env::vars().collect();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let stop = match stop_on_signals() {
        Ok(stop) => stop,
        Err(err) => {
            eprintln!("quickrest: cannot catch signals: {err}");
            return ExitCode::FAILURE;
        }
    };
    let result = match arguments.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => run_core(&env, stop).await,
        ["gateway"] => {
            let log: gateway::Log = Arc::new(|text: &str| println!("{text}"));
            gateway::run(&env, &log, stop).await
        }
        ["update"] => quickrest::updates::run_update(&env, "apt-get").await,
        ["--version"] => {
            println!("quickrest {}", *VERSION);
            Ok(())
        }
        _ => Err("usage: quickrest [gateway | update | --version]".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quickrest: {err}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------
//   log_file
// ---------------------------
/// The file the log is also written to (LOG_FILE), if set: an absolute path.
fn log_file(env: &Env) -> Result<Option<std::path::PathBuf>, String> {
    match env_text(env, "LOG_FILE") {
        "" => Ok(None),
        path if path.starts_with('/') && !path.ends_with('/') => Ok(Some(path.into())),
        path => Err(format!("LOG_FILE must be the absolute path of a file, not {path}")),
    }
}

// ---------------------------
//   audit_syslog
// ---------------------------
/// The syslog server the audit also goes to (AUDIT_SYSLOG), if set.
fn audit_syslog(env: &Env) -> Result<Option<quickrest::syslog::Destination>, String> {
    match env_text(env, "AUDIT_SYSLOG") {
        "" => Ok(None),
        text => quickrest::syslog::Destination::parse(text).map(Some),
    }
}

// ---------------------------
//   run_core
// ---------------------------
/// Build the core and serve it until stop.
async fn run_core(env: &Env, stop: CancellationToken) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|err| format!("cannot find this program: {err}"))?;
    let logs = LogBuffer::standard(log_file(env)?);
    if let Some(destination) = audit_syslog(env)? {
        logs.forward_audit(quickrest::syslog::start(destination));
    }
    let core = core::build(env, &logs, &program).await?;
    core::serve(core, stop).await
}
