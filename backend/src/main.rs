use clap::Parser;
use legatus::cli::{Cli, run_cli_sync, why};
use std::process::ExitCode;
use tracing_subscriber::{EnvFilter, fmt};

fn main() -> ExitCode {
    let cli = Cli::parse();
    keep_log(&cli);
    match run_cli_sync(cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("legatus: {}", why(&error));
            ExitCode::FAILURE
        }
    }
}

/// Messages for whoever looks into a problem. They go to the file in `LEGATUS_LOG`, or
/// else to standard error, unless the interface is using the whole screen. Commands already
/// say what went wrong, so they write none unless there is a file or `RUST_LOG`.
fn keep_log(cli: &Cli) {
    let file = std::env::var_os("LEGATUS_LOG").filter(|path| !path.is_empty());
    let has_rust_log = std::env::var_os("RUST_LOG").is_some_and(|v| !v.is_empty());
    if file.is_none() && !has_rust_log {
        return;
    }
    let usual = if file.is_some() { "warn,legatus=info" } else { "off" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(usual));
    if let Some(path) = file {
        match std::fs::File::options().create(true).append(true).open(&path) {
            Ok(file) => fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init(),
            Err(error) => eprintln!(
                "legatus: cannot write the log to {}: {error}",
                path.to_string_lossy()
            ),
        }
    } else if !cli.is_interface() {
        fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    }
}
