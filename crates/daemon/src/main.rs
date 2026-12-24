//! `tvlinkd`, the background service that owns the TV connection.

#[cfg(windows)]
mod install;

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use tvlink_core::{config, engine::Engine, ipc};
use tvlink_power::{Handler, PowerEvent};

const USAGE: &str = "\
tvlinkd - keeps an LG TV in step with this PC

  tvlinkd run         run in this terminal; on Windows, without sleep or shutdown hooks
  tvlinkd install     install and start the Windows service (needs administrator rights)
  tvlinkd uninstall   remove the Windows service, keeping the pairing";

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        #[cfg(windows)]
        Some("service") => {
            let _log = log_to_file();
            let result = tvlink_power::windows::run_service(|| Ok(Box::new(start()?) as _));
            if let Err(error) = &result {
                tracing::error!("{error:#}");
            }
            result
        }
        Some("run") => {
            log_to_terminal();
            foreground()
        }
        #[cfg(windows)]
        Some("install") => install::install(),
        #[cfg(windows)]
        Some("uninstall") => install::uninstall(),
        // Used by the app.
        #[cfg(windows)]
        Some("update") => match std::env::args_os().nth(2) {
            Some(folder) => install::update(folder.as_ref()),
            None => bail!("no folder given"),
        },
        Some("--version") => {
            println!("tvlinkd {}", tvlink_core::update::VERSION);
            Ok(())
        }
        None | Some("help" | "--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown command {other:?}\n\n{USAGE}"),
    }
}

/// Starts the engine and the socket on their own threads and returns the
/// function that feeds power events in.
fn start() -> Result<impl Handler> {
    let runtime = tokio::runtime::Runtime::new()?;
    let engine = Engine::new(config::dir().join("config.toml"))?;
    runtime.spawn({
        let engine = engine.clone();
        async move { engine.keep_connected().await }
    });
    runtime.spawn({
        let engine = engine.clone();
        async move {
            if let Err(error) = ipc::serve(engine).await {
                // Useless without clients; exiting lets the service manager retry.
                tracing::error!("cannot listen for clients: {error:#}");
                std::process::exit(1);
            }
        }
    });
    let engine: Arc<Engine> = engine;
    Ok(move |event: PowerEvent, limit: Duration| runtime.block_on(engine.on_power(event, limit)))
}

#[cfg(windows)]
fn foreground() -> Result<()> {
    let _handler = start()?;
    tracing::info!("running without power hooks; press Ctrl+C to stop");
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
fn foreground() -> Result<()> {
    let handler = Arc::new(start()?);
    #[cfg(target_os = "macos")]
    shutdown_on_sigterm(handler.clone())?;
    tvlink_power::watch(move |event, limit| handler(event, limit))
}

/// launchd ends daemons with SIGTERM, at shutdown and when unloaded by hand
/// alike, and does not say which. Treating both as a shutdown is the useful guess.
#[cfg(target_os = "macos")]
fn shutdown_on_sigterm(handler: Arc<impl Handler>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut term = {
        let _guard = runtime.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
    };
    std::thread::spawn(move || {
        runtime.block_on(term.recv());
        handler(PowerEvent::Shutdown, Duration::from_secs(4));
        std::process::exit(0);
    });
    Ok(())
}

fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_env("TVLINK_LOG").unwrap_or_else(|_| "info".into())
}

fn log_to_terminal() {
    tracing_subscriber::fmt().with_env_filter(filter()).with_writer(std::io::stderr).init();
}

#[cfg(windows)]
fn log_to_file() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let files = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("tvlinkd")
        .filename_suffix("log")
        .max_log_files(7)
        .build(config::dir().join("logs"))
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(files);
    tracing_subscriber::fmt().with_env_filter(filter()).with_writer(writer).with_ansi(false).init();
    Some(guard)
}
