//! Start quickrest: `quickrest` runs the core (as root), `quickrest gateway` the gateway (started by the core).

use std::process::ExitCode;
use std::sync::Arc;

use quickrest::consts::{Env, VERSION};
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
        ["--version"] => {
            println!("quickrest {}", *VERSION);
            Ok(())
        }
        _ => Err("usage: quickrest [gateway | --version]".to_string()),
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
//   run_core
// ---------------------------
/// Build the core and serve it until stop.
async fn run_core(env: &Env, stop: CancellationToken) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|err| format!("cannot find this program: {err}"))?;
    let logs = LogBuffer::standard();
    let core = core::build(env, &logs, &program)?;
    core::serve(core, stop).await
}
