//! HTTP client for the daemon's REST API, used by the CLI, the hook and the stdio proxy.

use std::{process::Stdio, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    config::{Paths, read_api_key},
    redact::redact,
};

/// How long the stdio proxy and the CLI wait for a freshly started daemon.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct DaemonClient {
    pub paths: Paths,
    pub http: reqwest::Client,
    pub key: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error(
        "the hyperwave daemon is not running. Start it with `hyperwave service start` (or `hyperwave daemon` in a terminal)."
    )]
    NotRunning,
    #[error("{0}")]
    Api(String),
    #[error("{0}")]
    Other(String),
}

impl DaemonClient {
    /// Creates a client from the data folder's API key. Fails if the daemon has never run.
    pub fn new(paths: &Paths) -> Result<Self> {
        Self::with_timeouts(paths, Duration::from_secs(2), None)
    }

    pub fn with_timeouts(
        paths: &Paths,
        connect: Duration,
        overall: Option<Duration>,
    ) -> Result<Self> {
        let key = read_api_key(&paths.home).map_err(|_| {
            anyhow!(
                "no API key in {} yet: the daemon has never run there. Start it with `hyperwave service start`.",
                paths.home.display()
            )
        })?;
        let mut builder = reqwest::Client::builder()
            .connect_timeout(connect)
            .no_proxy()
            .user_agent(concat!("hyperwave-cli/", env!("CARGO_PKG_VERSION")));
        if let Some(t) = overall {
            builder = builder.timeout(t);
        }
        Ok(Self {
            paths: paths.clone(),
            http: builder.build().context("building the HTTP client")?,
            key,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.paths.base_url(), path)
    }

    async fn finish(resp: reqwest::Response) -> Result<Value, CallError> {
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| CallError::Other(redact(&e.without_url().to_string())))?;
        if status.is_success() {
            Ok(body)
        } else {
            let msg = body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("request failed")
                .to_string();
            Err(CallError::Api(redact(&msg)))
        }
    }

    fn map_send_error(e: reqwest::Error) -> CallError {
        if e.is_connect() {
            CallError::NotRunning
        } else {
            CallError::Other(redact(&e.without_url().to_string()))
        }
    }

    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, CallError> {
        let resp = self
            .http
            .get(self.url(path))
            .bearer_auth(&self.key)
            .query(query)
            .send()
            .await
            .map_err(Self::map_send_error)?;
        Self::finish(resp).await
    }

    pub async fn post(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> Result<Value, CallError> {
        let resp = self
            .http
            .post(self.url(path))
            .bearer_auth(&self.key)
            .query(query)
            .json(body)
            .send()
            .await
            .map_err(Self::map_send_error)?;
        Self::finish(resp).await
    }

    /// True when a daemon answers on the configured port with this data folder's key.
    pub async fn is_running(&self) -> bool {
        self.get("/api/status", &[]).await.is_ok()
    }
}

/// Returns a client for a running daemon, starting one (detached) when none answers.
pub async fn ensure_daemon(paths: &Paths) -> Result<DaemonClient> {
    if let Ok(client) = DaemonClient::new(paths)
        && client.is_running().await
    {
        return Ok(client);
    }
    let child = start_daemon(paths)?;
    wait_for_start(paths, child).await
}

/// Starts a detached daemon, failing at once when it could not run anyway (no provider set up):
/// the detached process has no console to say so.
pub fn start_daemon(paths: &Paths) -> Result<std::process::Child> {
    if !crate::daemon::any_provider_configured()? {
        bail!(
            "cannot start the hyperwave daemon: {}",
            crate::daemon::no_provider_message()
        );
    }
    spawn_detached(paths)
}

/// Waits for a daemon started with [`start_daemon`]; fails early, with the reason from the log,
/// when it exits with an error.
pub async fn wait_for_start(paths: &Paths, mut child: std::process::Child) -> Result<DaemonClient> {
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(client) = DaemonClient::new(paths)
            && client.is_running().await
        {
            return Ok(client);
        }
        // Exit code 0 means another daemon won the race to start: keep waiting for it.
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            let reason = last_log_error(paths)
                .map(|e| format!(": {e}"))
                .unwrap_or_default();
            bail!(
                "the hyperwave daemon stopped right after starting{reason}\n\
                 Run `hyperwave daemon` in a terminal for details, or see {}",
                paths.home.join("hyperwave.log").display()
            );
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "the hyperwave daemon did not start within {} s. Run `hyperwave daemon` in a terminal to see why, or check {}",
                START_TIMEOUT.as_secs(),
                paths.home.join("hyperwave.log").display()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The message of the newest ERROR line in the daemon log, if any.
fn last_log_error(paths: &Paths) -> Option<String> {
    let text = std::fs::read_to_string(paths.home.join("hyperwave.log")).ok()?;
    let line = text.lines().rev().find(|l| l.contains("ERROR"))?;
    let msg = line.split_once("ERROR").map_or(line, |(_, m)| m);
    let msg = msg.trim_start_matches([' ', ':']);
    let msg = msg
        .split_once(": ")
        .filter(|(target, _)| target.contains("::"))
        .map_or(msg, |(_, m)| m);
    Some(msg.trim().to_string())
}

/// Starts `hyperwave daemon` in the background, detached from this process and its console.
pub fn spawn_detached(paths: &Paths) -> Result<std::process::Child> {
    let exe = std::env::current_exe().context("finding the hyperwave executable")?;
    let make = || {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--home")
            .arg(&paths.home)
            .arg("--port")
            .arg(paths.port.to_string())
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        // Break away from the parent's job (for example an MCP client that kills its children on
        // exit) when allowed; otherwise start inside it.
        if let Ok(child) = make()
            .creation_flags(base | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
        {
            return Ok(child);
        }
        make()
            .creation_flags(base)
            .spawn()
            .context("starting the hyperwave daemon")
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        make()
            .process_group(0)
            .spawn()
            .context("starting the hyperwave daemon")
    }
    #[cfg(not(any(windows, unix)))]
    {
        make().spawn().context("starting the hyperwave daemon")
    }
}
