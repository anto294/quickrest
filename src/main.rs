//! Start quickrest: `quickrest` runs the core (as root), `quickrest gateway` the gateway (started by the core).
//! Any other command is asked of the service that runs (cli/), or is one of the few done here.

use std::io::{IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::sync::Arc;

use quickrest::consts::{DEFAULT_CONFIG_DIR, Env, SOURCE_QUICKREST, VERSION, env_flag, env_text};
use quickrest::procs::{LEFT_BEHIND, LogBuffer, run_to_the_end};
use quickrest::{cli, core, gateway, single};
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
/// Run what was asked. The core and the gateway give up, for themselves and for all that they start, gaining a privilege
/// from a program (setuid, file capabilities): before any thread is there, since each has that of its own.
fn main() -> ExitCode {
    let asked = std::env::args_os().nth(1);
    if asked.is_none_or(|first| first == "gateway")
        && let Err(err) = nix::sys::prctl::set_no_new_privs()
    {
        eprintln!("quickrest: cannot give up new privileges: {err}");
    }
    run_to_the_end(run(), LEFT_BEHIND).unwrap_or_else(|err| {
        eprintln!("quickrest: cannot start its threads: {err}");
        ExitCode::FAILURE
    })
}

// ---------------------------
//   run
// ---------------------------
/// Run the core, or the gateway with the argument "gateway", until SIGTERM or SIGINT; or a command.
async fn run() -> ExitCode {
    // Everything written (configuration, secrets, history, the gateway's credentials) is its owner's alone.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let env = quickrest::environment::read(std::env::vars_os(), &mut |told| eprintln!("quickrest: {told}"));
    quickrest::clock::settle(env_text(&env, "TZ"));
    let arguments = match std::env::args_os().skip(1).map(std::ffi::OsString::into_string).collect() {
        Ok(arguments) => arguments,
        Err(argument) => {
            eprintln!("quickrest: {} is not text in UTF-8", argument.display());
            return ExitCode::from(cli::EXIT_USAGE);
        }
    };
    let arguments: Vec<String> = arguments;
    let stop = match stop_on_signals() {
        Ok(stop) => stop,
        Err(err) => {
            eprintln!("quickrest: cannot catch signals: {err}");
            return ExitCode::FAILURE;
        }
    };
    let terminals = [
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    ];
    let result = match arguments.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {
            let program = std::env::current_exe().unwrap_or_default();
            let has_unit = quickrest::updates::has_unit(std::path::Path::new("/"), &program);
            let help = ["help".to_string()];
            if cli::typed_alone(&env, terminals, std::path::Path::new(DEFAULT_CONFIG_DIR), has_unit) {
                return ExitCode::from(command(&env, &help, &stop).await);
            }
            // Beside one that runs it is a second service, never what somebody wants: told before anything else.
            let config_dir = core::config_dir(&env);
            if single::taken(&config_dir) {
                eprintln!("quickrest: {}.", shown(&single::refusal(&config_dir)));
                if cli::by_hand(&env, terminals, std::process::id()) {
                    eprintln!("To ask something of the one that runs, write a command after its name:\n");
                    command(&env, &help, &stop).await;
                }
                return ExitCode::from(cli::EXIT_FAILED);
            }
            run_core(&env, stop).await
        }
        ["gateway"] => {
            // Not println!, which panics once the core reading the output is gone.
            let log: gateway::Log = Arc::new(|text: &str| {
                let _ = writeln!(std::io::stdout(), "{text}");
            });
            gateway::run(&env, &log, stop).await
        }
        ["update"] => {
            // The kind of install: how quickrest is updated, if at all.
            let program = std::env::current_exe().unwrap_or_default();
            let kind = quickrest::updates::install_kind(std::path::Path::new("/"), &program);
            // Typed by a person it has not the settings of the service, and would only say so.
            if cli::by_hand(&env, terminals, std::process::id()) && !env_flag(&env, "UPDATE_FROM_UI", false) {
                eprint!("{}", quickrest::updates::how_by_hand(kind));
                return ExitCode::from(cli::EXIT_FAILED);
            }
            quickrest::updates::run_update(&env, kind, &quickrest::updates::Programs::system()).await
        }
        ["config", "check", file] => config_check(&env, file).await,
        ["config", "export"] => config_export(&env),
        ["--version" | "-V" | "-v" | "version"] => {
            println!("quickrest {}", *VERSION);
            Ok(())
        }
        _ => return ExitCode::from(command(&env, &arguments, &stop).await),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quickrest: {}", shown(&err));
            ExitCode::FAILURE
        }
    }
}

// ---------------------------
//   shown
// ---------------------------
/// Text as a terminal may show it, line by line: the name of a file, and what is in it, may hold
/// what would move it.
fn shown(text: &str) -> String {
    text.lines().map(cli::clean).collect::<Vec<_>>().join("\n")
}

// ---------------------------
//   command
// ---------------------------
/// Run a command of the command line in this terminal: its exit code.
async fn command(env: &Env, arguments: &[String], stop: &CancellationToken) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let (screen, live) = (out.is_terminal(), err.is_terminal());
    let mut console = cli::Console::new(&mut out, &mut err, live)
        .on_screen(screen)
        .reading(standard_input)
        .asking(cli::keyboard::secret, cli::keyboard::restore);
    let code = cli::run(arguments, &cli::Service::of(env), &mut console, stop).await;
    cli::keyboard::restore();
    code
}

// ---------------------------
//   standard_input
// ---------------------------
/// The standard input to its end, most bytes at most, for a command that takes a secret or a file from
/// there. Not from a keyboard: what is typed would show.
fn standard_input(most: u64) -> Result<String, String> {
    use std::io::Read as _;
    let input = std::io::stdin();
    if input.is_terminal() {
        return Err(
            "the standard input is taken from another program, not from the keyboard, where it would show: \
                    systemd-ask-password | quickrest ..."
                .into(),
        );
    }
    let mut text = String::new();
    match input.lock().take(most + 1).read_to_string(&mut text) {
        Err(err) => Err(format!("cannot read the standard input: {err}")),
        Ok(_) if text.len() as u64 > most => Err("what came from the standard input is too long".into()),
        Ok(_) => Ok(text),
    }
}

// ---------------------------
//   config_in_force
// ---------------------------
/// The configuration in force, read from config.json in CONFIG_DIR (cli::config_dir): empty
/// when there is none yet.
fn config_in_force(env: &Env) -> Result<quickrest::config::Config, String> {
    let path = cli::config_dir(env).join(quickrest::consts::CONFIG_FILE);
    match quickrest::storage::read_small(&path, 64 * 1024 * 1024) {
        Ok(None) => Ok(quickrest::config::Config::default()),
        Ok(Some(raw)) => {
            let value: serde_json::Value =
                serde_json::from_slice(&raw).map_err(|err| format!("{} cannot be read: {err}", path.display()))?;
            Ok(quickrest::config::from_json(&value).0)
        }
        Err(err) => Err(format!("{} cannot be read: {err}", path.display())),
    }
}

// ---------------------------
//   config_check
// ---------------------------
/// Check a file of configuration as code, and say what it would change in the configuration
/// in force. Fails on a problem, so that Ansible's template refuses the file (validate:
/// quickrest config check %s).
///
/// The service that runs is asked, as it alone knows its secrets, its systemd credentials and
/// its folders. With none here the file is compared with config.json, and what was not checked
/// is said.
async fn config_check(env: &Env, file: &str) -> Result<(), String> {
    let path = std::path::Path::new(file);
    let document = quickrest::declared::read_file(path)?;
    let (mut told, problems) = match cli::config_check(&cli::Service::of(env), path, &document).await {
        Some(answer) => answer,
        None => config_check_alone(env, path, &document)?,
    };
    if told.is_empty() && problems.is_empty() {
        told.push(format!("{file}: no change"));
    }
    if !told.is_empty() {
        print_all(&format!("{}\n", shown(&told.join("\n"))))?;
    }
    if problems.is_empty() {
        return Ok(());
    }
    for problem in &problems {
        eprintln!("{}", shown(problem));
    }
    let many = if problems.len() == 1 { "" } else { "s" };
    Err(format!("{file}: {} problem{many}", problems.len()))
}

/// config_check without the service: the changes, with what was not checked, and the problems.
fn config_check_alone(
    env: &Env,
    path: &std::path::Path,
    document: &serde_json::Value,
) -> Result<(Vec<String>, Vec<String>), String> {
    let config = config_in_force(env)?;
    // The roots are the service's: checked here only when they are in this environment.
    let roots = (!env_text(env, "BACKUP_ROOTS").is_empty()).then(|| quickrest::config::Roots::from_env(env));
    let secrets = quickrest::declared::Secrets {
        credentials: env.get("CREDENTIALS_DIRECTORY").filter(|d| !d.is_empty()).map(Into::into),
    };
    let mut review = quickrest::declared::review(document, &secrets, &config, None, roots.as_ref());
    // As the core: a secret written in a file that others may read is a problem.
    if review.literal {
        review.problems.extend(quickrest::declared::open_to_others(path));
    }
    let mut told = review.changes;
    if told.is_empty() && review.problems.is_empty() {
        told.push(format!("{}: no change", path.display()));
    }
    if roots.is_none() {
        told.push(
            "(the folders were not checked against BACKUP_ROOTS: the service does not run here, and checks them when it \
             applies the file)"
                .into(),
        );
    }
    Ok((told, review.problems))
}

// ---------------------------
//   config_export
// ---------------------------
/// Print the configuration in force as a file of configuration as code (no secret).
fn config_export(env: &Env) -> Result<(), String> {
    let config = config_in_force(env)?;
    print_all(&quickrest::declared::export(&config, &config.settings.instance_name))
}

// ---------------------------
//   print_all
// ---------------------------
/// Write text to standard output. A reader that had enough (head) is no error; what could not be
/// written for another reason (a full disk) is, and never a panic as print! gives.
fn print_all(text: &str) -> Result<(), String> {
    let mut out = std::io::stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => Err(format!("cannot write the answer: {err}")),
        _ => Ok(()),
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
    // Before anything is asked of a server: Vault, at the start, is one.
    quickrest::proxy::settle(env)?;
    let program = std::env::current_exe().map_err(|err| format!("cannot find this program: {err}"))?;
    let logs = LogBuffer::standard(log_file(env)?);
    if let Some(destination) = audit_syslog(env)? {
        // Weak: the log holds the queue of the thread that says this.
        let log = Arc::downgrade(&logs);
        logs.forward_audit(quickrest::syslog::start(destination, move |text| {
            if let Some(logs) = log.upgrade() {
                logs.add(SOURCE_QUICKREST, text);
            }
        }));
    }
    let core = core::build(env, &logs, &program).await?;
    core::serve(core, stop).await
}
