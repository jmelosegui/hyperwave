//! stdio MCP proxy: forwards each JSON-RPC message from stdin to the daemon's `/mcp` endpoint and
//! writes the answers to stdout. Starts the daemon when it is not running, and transparently
//! re-initializes the session if the daemon restarts.
//!
//! In channel mode (Claude Code channels) the proxy also declares the `claude/channel` capability
//! and pushes each new owner message into the session as a `notifications/claude/channel` event,
//! so an idle session wakes up when the owner writes.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use futures::StreamExt;
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Mutex, mpsc},
    task::{JoinHandle, JoinSet},
};

use crate::{
    client::{CallError, DaemonClient, ensure_daemon},
    config::Paths,
    hub::MAX_WAIT_SECS,
    mcp::CLIENT_HEADER,
    redact::redact,
};

const ACCEPT: &str = "application/json, text/event-stream";

/// Set by `hyperwave claude` for the `hyperwave stdio` process that Claude Code starts.
pub const CHANNEL_ENV: &str = "HYPERWAVE_CHANNEL";

/// Client name used for read tracking in channel mode when `--client` is not given.
const CHANNEL_DEFAULT_CLIENT: &str = "claude-code";

const CHANNEL_INSTRUCTIONS: &str = "\n\nChannel mode is on: when the owner writes, the message \
is pushed into this session as a <channel source=\"hyperwave\" ...> event and is already marked \
read. Answer it with the `send` tool; do not call `read` or `wait` for it.";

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
    channel: bool,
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
        // In channel mode the handshake answer is rewritten before it reaches the client.
        let emit = !(is_init && self.channel);
        let mut result = self.post(&message, emit).await;
        if let Err(PostError::Reconnect(_)) = &result {
            result = match self.reconnect(!is_init).await {
                Ok(()) => self.post(&message, emit).await,
                Err(e) => Err(PostError::Fatal(e)),
            };
        }
        match result {
            Ok(replies) if is_init => {
                self.remember_protocol(&replies).await;
                if !emit {
                    for mut reply in replies {
                        declare_channel(&mut reply);
                        let _ = self.out.send(reply.to_string());
                    }
                }
            }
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

    /// Channel mode: waits for the owner's messages and pushes each one into the session. The
    /// messages are marked read for this client, so the hooks do not deliver them again.
    async fn listen(self: Arc<Self>) {
        let client = self
            .client_name
            .clone()
            .unwrap_or_else(|| CHANNEL_DEFAULT_CLIENT.to_string());
        let mut backoff = 1u64;
        loop {
            let daemon = self.daemon.lock().await.clone();
            let query = [
                ("client", client.clone()),
                ("timeout", MAX_WAIT_SECS.to_string()),
                ("limit", "20".to_string()),
                ("consume", "true".to_string()),
            ];
            match daemon.get("/api/wait", &query).await {
                Ok(v) => {
                    backoff = 1;
                    for m in v["messages"].as_array().into_iter().flatten() {
                        if self.out.send(channel_event(m).to_string()).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("channel: {}", redact(&e.to_string()));
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                    if matches!(e, CallError::NotRunning)
                        && let Ok(d) = ensure_daemon(&self.paths).await
                    {
                        *self.daemon.lock().await = d;
                    }
                }
            }
        }
    }
}

/// Adds the `claude/channel` capability and the channel note to an `initialize` answer.
fn declare_channel(reply: &mut Value) {
    let Some(result) = reply.get_mut("result").and_then(Value::as_object_mut) else {
        return;
    };
    let caps = result
        .entry("capabilities")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    if let Some(caps) = caps {
        let experimental = caps
            .entry("experimental")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(experimental) = experimental.as_object_mut() {
            experimental.insert("claude/channel".into(), json!({}));
        }
    }
    let instructions = result
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let instructions = format!("{instructions}{CHANNEL_INSTRUCTIONS}");
    result.insert("instructions".into(), Value::String(instructions));
}

/// The `notifications/claude/channel` event for one owner message.
fn channel_event(m: &Value) -> Value {
    let text = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default();
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel",
        "params": {
            "content": text("text"),
            "meta": {
                "provider": text("provider"),
                "message_id": m.get("id").map(|v| v.to_string()).unwrap_or_default(),
                "sent_at": text("at"),
            }
        }
    })
}

/// Runs the proxy until stdin closes. With `channel`, also pushes new owner messages into the
/// session (Claude Code channels).
pub async fn run(paths: &Paths, client_name: Option<String>, channel: bool) -> Result<()> {
    crate::logging::init(&paths.home, "stdio.log", false);
    let daemon = ensure_daemon(paths).await?;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let proxy = Arc::new(Proxy {
        paths: paths.clone(),
        client_name: client_name.map(|c| crate::config::sanitize_client(&c)),
        channel,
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
    let mut listener: Option<JoinHandle<()>> = None;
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
        let method = message.get("method").and_then(Value::as_str);
        let is_request = message.get("id").is_some() && method.is_some();
        let is_init = method == Some("initialize");
        if channel && is_request && method == Some("server/discover") {
            // The stateless protocol has no way to push events, so Claude Code would not deliver
            // channel messages over it. Declining makes the client use `initialize` instead.
            let err = json!({
                "jsonrpc": "2.0", "id": message["id"],
                "error": { "code": -32601, "message": "method not found: server/discover" }
            });
            let _ = proxy.out.send(err.to_string());
            continue;
        }
        let starts_channel = channel && method == Some("notifications/initialized");
        if is_request && !is_init {
            // Requests run concurrently so a long `wait` does not block other calls.
            let p = proxy.clone();
            tasks.spawn(async move { p.forward(message).await });
        } else {
            // The handshake and notifications keep their order.
            proxy.forward(message).await;
        }
        if starts_channel && listener.is_none() {
            listener = Some(tokio::spawn(proxy.clone().listen()));
        }
        while tasks.try_join_next().is_some() {}
    }
    if let Some(l) = listener {
        l.abort();
    }
    tasks.shutdown().await;
    drop(proxy);
    let _ = writer.await;
    Ok(())
}
