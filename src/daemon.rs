//! The daemon: the only process that talks to providers and writes the store.

use std::{fs, io::Write, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use tokio_util::sync::CancellationToken;

use crate::{
    config::{Paths, TelegramConfig, load_or_create_api_key},
    http,
    hub::Hub,
    logging,
    providers::{Provider, telegram::TelegramProvider},
    redact::redact,
    router::Router,
    store::Store,
    version::VERSION,
};

pub enum Outcome {
    Stopped,
    AlreadyRunning,
}

/// Builds the enabled providers from the environment.
pub fn providers_from_env(store: &Store) -> Result<Vec<Arc<dyn Provider>>> {
    let mut providers: Vec<Arc<dyn Provider>> = Vec::new();
    if let Some(tg) = TelegramConfig::from_env()? {
        providers.push(Arc::new(TelegramProvider::new(&tg, store.clone())));
    }
    Ok(providers)
}

/// True when the environment enables at least one provider (what the daemon would start with).
pub fn any_provider_configured() -> Result<bool> {
    Ok(TelegramConfig::from_env()?.is_some())
}

/// Why the daemon cannot start without a provider, and how to fix it.
pub fn no_provider_message() -> String {
    let mut msg = "no provider is enabled: HYPERWAVE_TELEGRAM_TOKEN is not set.".to_string();
    #[cfg(windows)]
    {
        let in_user_env = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Environment",
                "/v",
                "HYPERWAVE_TELEGRAM_TOKEN",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if in_user_env {
            msg.push_str(
                " It is saved in your user environment but this terminal started before that: \
                 open a new terminal and try again.",
            );
            return msg;
        }
        msg.push_str(
            " Set it with  setx HYPERWAVE_TELEGRAM_TOKEN \"<token from @BotFather>\"  and open a new terminal.",
        );
    }
    #[cfg(not(windows))]
    msg.push_str(
        " Export it in your shell profile and put HYPERWAVE_TELEGRAM_TOKEN=<token> in ~/.config/hyperwave/env.",
    );
    msg.push_str(" Run `hyperwave setup` for all the steps.");
    msg
}

/// Runs the daemon until Ctrl+C or `POST /api/shutdown`.
pub async fn run(paths: &Paths, log_to_stderr: bool) -> Result<Outcome> {
    fs::create_dir_all(&paths.home)
        .with_context(|| format!("creating {}", paths.home.display()))?;

    // Register provider secrets before logging starts so no line can contain them.
    let store = Store::open(&paths.db_path()).context("opening the store")?;
    let providers = providers_from_env(&store)?;
    let router = Arc::new(Router::new(store.clone(), providers));
    logging::init(&paths.home, "hyperwave.log", log_to_stderr);

    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lock_path())
        .context("opening the lock file")?;
    if lock.try_lock().is_err() {
        let pid = fs::read_to_string(paths.home.join("daemon.pid")).unwrap_or_default();
        eprintln!(
            "hyperwave: a daemon is already running for {} (pid {}).",
            paths.home.display(),
            pid.trim()
        );
        return Ok(Outcome::AlreadyRunning);
    }
    let mut pid_file = fs::File::create(paths.home.join("daemon.pid"))?;
    write!(pid_file, "{}", std::process::id())?;
    drop(pid_file);

    if router.provider_ids().is_empty() {
        bail!("{}", no_provider_message());
    }

    let api_key = load_or_create_api_key(&paths.home)?;
    let listener = http::bind(paths.port).await.with_context(|| {
        format!(
            "listening on 127.0.0.1:{} (is another program using the port? Set HYPERWAVE_PORT to change it)",
            paths.port
        )
    })?;

    tracing::info!(
        "hyperwave {VERSION} daemon listening on 127.0.0.1:{} with providers: {}",
        paths.port,
        router.provider_ids().join(", ")
    );

    let shutdown = CancellationToken::new();
    let hub = Hub::new(store, router.clone(), shutdown.clone());
    let handles = router.start(shutdown.clone());

    let ctrl_c = shutdown.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("interrupted, shutting down");
            ctrl_c.cancel();
        }
    });
    #[cfg(unix)]
    {
        let term = shutdown.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            if let Ok(mut s) = signal(SignalKind::terminate()) {
                s.recv().await;
                tracing::info!("terminated, shutting down");
                term.cancel();
            }
        });
    }

    let served = http::serve(listener, hub, api_key).await;
    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), futures::future::join_all(handles)).await;
    if let Err(e) = served {
        tracing::error!("HTTP server failed: {}", redact(&e.to_string()));
        return Err(e.into());
    }
    let _ = fs::remove_file(paths.home.join("daemon.pid"));
    tracing::info!("daemon stopped");
    drop(lock);
    Ok(Outcome::Stopped)
}
