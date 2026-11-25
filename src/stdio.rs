//! stdio MCP proxy: forwards each JSON-RPC message from stdin to the daemon's `/mcp` endpoint and
//! writes the answers to stdout. Starts the daemon when it is not running, and transparently
//! re-initializes the session if the daemon restarts.

use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Mutex, mpsc},
    task::JoinSet,
};

use crate::{
    client::{DaemonClient, ensure_daemon},
    config::Paths,
    mcp::CLIENT_HEADER,
    redact::redact,
};

const ACCEPT: &str = "application/json, text/event-stream";

#[derive(Default)]
struct Session {
    id: Option<String>,
    protocol_version: Option<String>,
    /// The client's `initialize` request, replayed after a daemon restart.
    initialize: Option<Value>,
}

struct Proxy {
    paths: Paths,
    client_name: Option<String>,
    daemon: Mutex<DaemonClient>,
    session: Mutex<Session>,
    out: mpsc::UnboundedSender<String>,
}

enum PostError {
    /// The daemon forgot the session (it restarted) or is unreachable.
    Reconnect(String),
    Fatal(String),
}

impl Proxy {
    async fn post(&self, message: &Value, emit: bool) -> Result<Vec<Value>, PostError> {
        let daemon = self.daemon.lock().await.clone();
        let (session_id, protocol) = {
            let s = self.session.lock().await;
            (s.id.clone(), s.protocol_version.clone())
        };
        let mut req = daemon
            .http
            .post(format!("{}/mcp", daemon.paths.base_url()))
            .bearer_auth(&daemon.key)
            .header("accept", ACCEPT)
            .json(message);
        if let Some(name) = &self.client_name {
            req = req.header(CLIENT_HEADER, name);
        }
        if let Some(id) = session_id {
            req = req.header("mcp-session-id", id);
        }
        if let Some(v) = protocol {
            req = req.header("mcp-protocol-version", v);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_connect() {
                PostError::Reconnect("daemon unreachable".into())
            } else {
                PostError::Fatal(redact(&e.without_url().to_string()))
            }
        })?;
        let status = resp.status();
        if let Some(id) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session.lock().await.id = Some(id.to_string());
        }
        if status.as_u16() == 404 && self.session.lock().await.initialize.is_some() {
            return Err(PostError::Reconnect("session expired".into()));
        }
        if status.as_u16() == 202 {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(PostError::Fatal(redact(&format!(
                "daemon answered HTTP {status}: {}",
                body.chars().take(300).collect::<String>()
            ))));
        }
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut messages = Vec::new();
        let mut handle = |v: Value| {
            if emit {
                let _ = self.out.send(v.to_string());
            }
            messages.push(v);
        };
        if is_sse {
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut data = String::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| PostError::Fatal(e.without_url().to_string()))?;
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim_end_matches('\r').to_string();
                    buf.drain(..=pos);
                    if line.is_empty() {
                        if !data.trim().is_empty()
                            && let Ok(v) = serde_json::from_str::<Value>(&data)
                        {
                            handle(v);
                        }
                        data.clear();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        if !data.is_empty() {
                            data.push('\n');
                        }
                        data.push_str(d.strip_prefix(' ').unwrap_or(d));
                    }
                }
            }
            if !data.trim().is_empty()
                && let Ok(v) = serde_json::from_str::<Value>(&data)
            {
                handle(v);
            }
        } else {
            let body: Value = resp
                .json()
                .await
                .map_err(|e| PostError::Fatal(e.without_url().to_string()))?;
            match body {
                Value::Array(items) => items.into_iter().for_each(&mut handle),
                Value::Null => {}
                v => handle(v),
            }
        }
        Ok(messages)
    }

    /// Restarts the daemon if needed and, with `replay`, replays the handshake.
    async fn reconnect(&self, replay: bool) -> Result<(), String> {
        let daemon = ensure_daemon(&self.paths)
            .await
            .map_err(|e| redact(&e.to_string()))?;
        *self.daemon.lock().await = daemon;
        let init = {
            let mut s = self.session.lock().await;
            s.id = None;
            s.protocol_version = None;
            s.initialize.clone().filter(|_| replay)
        };
        if let Some(init) = init {
            let replies = self.post(&init, false).await.map_err(|e| match e {
                PostError::Reconnect(m) | PostError::Fatal(m) => m,
            })?;
            self.remember_protocol(&replies).await;
            let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
            let _ = self.post(&note, false).await;
        }
        Ok(())
    }

    async fn remember_protocol(&self, replies: &[Value]) {
        if let Some(v) = replies
            .iter()
            .find_map(|r| r.pointer("/result/protocolVersion"))
            .and_then(Value::as_str)
        {
            self.session.lock().await.protocol_version = Some(v.to_string());
        }
    }

    async fn forward(&self, message: Value) {
        let is_init = message.get("method").and_then(Value::as_str) == Some("initialize");
        if is_init {
            let mut s = self.session.lock().await;
            s.initialize = Some(message.clone());
            s.id = None;
            s.protocol_version = None;
        }
        let mut result = self.post(&message, true).await;
        if let Err(PostError::Reconnect(_)) = &result {
            result = match self.reconnect(!is_init).await {
                Ok(()) => self.post(&message, true).await,
                Err(e) => Err(PostError::Fatal(e)),
            };
        }
        match result {
            Ok(replies) if is_init => self.remember_protocol(&replies).await,
            Ok(_) => {}
            Err(PostError::Reconnect(m)) | Err(PostError::Fatal(m)) => {
                tracing::warn!("stdio proxy: {m}");
                if let Some(id) = message
                    .get("id")
                    .filter(|_| message.get("method").is_some())
                {
                    let err = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": format!("hyperwave: {m}") }
                    });
                    let _ = self.out.send(err.to_string());
                }
            }
        }
    }
}

/// Runs the proxy until stdin closes.
pub async fn run(paths: &Paths, client_name: Option<String>) -> Result<()> {
    crate::logging::init(&paths.home, "stdio.log", false);
    let daemon = ensure_daemon(paths).await?;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let proxy = Arc::new(Proxy {
        paths: paths.clone(),
        client_name: client_name.map(|c| crate::config::sanitize_client(&c)),
        daemon: Mutex::new(daemon),
        session: Mutex::new(Session::default()),
        out: out_tx,
    });

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err()
                || stdout.write_all(b"\n").await.is_err()
                || stdout.flush().await.is_err()
            {
                break;
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut tasks = JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            let err = json!({
                "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": "parse error" }
            });
            let _ = proxy.out.send(err.to_string());
            continue;
        };
        let is_request = message.get("id").is_some() && message.get("method").is_some();
        let is_init = message.get("method").and_then(Value::as_str) == Some("initialize");
        if is_request && !is_init {
            // Requests run concurrently so a long `wait` does not block other calls.
            let p = proxy.clone();
            tasks.spawn(async move { p.forward(message).await });
        } else {
            // The handshake and notifications keep their order.
            proxy.forward(message).await;
        }
        while tasks.try_join_next().is_some() {}
    }
    tasks.shutdown().await;
    drop(proxy);
    let _ = writer.await;
    Ok(())
}
