use std::process::ExitCode;

use dalinar::config::{Cli, USAGE};
use dalinar::{Adapters, Service, ServiceConfig};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("DALINAR_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = match ServiceConfig::from_cli(std::env::args().skip(1), |k| std::env::var(k).ok())
    {
        Ok(Cli::Run(config)) => config,
        Ok(Cli::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("dalinar: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let service = match Service::start(config.clone(), Adapters::real()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dalinar: cannot listen on {}: {e}", config.listen);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("Dalinar listening on http://{}", service.local_addr());

    // systemd stops the unit (and a reboot or package removal stops it)
    // with SIGTERM; a terminal with Ctrl-C. Either way stop every Instance
    // first: their containers live outside this process tree.
    let mut sigterm = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dalinar: cannot handle SIGTERM: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The server itself never ends (the accept loop outlives every error).
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
    tracing::info!("shutting down: stopping every Instance");
    service.shut_down().await;
    ExitCode::SUCCESS
}
