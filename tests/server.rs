use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use hyperwave::{
    http,
    hub::Hub,
    providers::{InboundSink, Provider, ProviderError, ProviderStatus, SentRef},
    router::Router,
    store::Store,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const KEY: &str = "test-key-0123456789abcdef";

/// A provider that records what it sends and lets the test inject owner messages.
struct FakeProvider {
    id: &'static str,
    sent: Mutex<Vec<String>>,
    fatal: Option<String>,
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> &'static str {
        self.id
    }
    fn secrets(&self) -> Vec<String> {
        Vec::new()
    }
    async fn run(
        &self,
        _sink: InboundSink,
        shutdown: CancellationToken,
    ) -> Result<(), ProviderError> {
        if let Some(e) = &self.fatal {
            return Err(ProviderError::Fatal(e.clone()));
        }
        shutdown.cancelled().await;
        Ok(())
    }
    async fn send(&self, text: &str) -> Result<SentRef, ProviderError> {
        self.sent.lock().unwrap().push(text.to_string());
        Ok(SentRef {
            external_ids: vec!["1".into()],
        })
    }
    fn status(&self) -> ProviderStatus {
        ProviderStatus {
            id: self.id.into(),
            running: self.fatal.is_none(),
            linked: true,
            error: self.fatal.clone(),
            ..Default::default()
        }
    }
    async fn reset_link(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

fn fake(id: &'static str, fatal: Option<&str>) -> Arc<FakeProvider> {
    Arc::new(FakeProvider {
        id,
        sent: Mutex::new(Vec::new()),
        fatal: fatal.map(str::to_string),
    })
}

struct Server {
    base: String,
    port: u16,
    store: Store,
    shutdown: CancellationToken,
    http: reqwest::Client,
}

impl Server {
    async fn start(providers: Vec<Arc<dyn Provider>>) -> Self {
        let store = Store::open_in_memory().unwrap();
        let router = Arc::new(Router::new(store.clone(), providers));
        let shutdown = CancellationToken::new();
        router.start(shutdown.clone());
        let hub = Hub::new(store.clone(), router, shutdown.clone());
        let listener = http::bind(0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(http::serve(listener, hub, KEY.to_string()));
        Self {
            base: format!("http://127.0.0.1:{port}"),
            port,
            store,
            shutdown,
            http: reqwest::Client::new(),
        }
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(KEY)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(KEY)
    }

    fn inbound(&self, provider: &str, ext: &str, text: &str) {
        self.store
            .insert_inbound(provider, ext, text, Utc::now())
            .unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[tokio::test]
async fn rejects_missing_key_and_foreign_hosts() {
    let s = Server::start(vec![fake("a", None)]).await;
    let r = s
        .http
        .get(format!("{}/api/status", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = s
        .get("/api/status")
        .header("host", "evil.example:80")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = s
        .get("/api/status")
        .header("host", format!("localhost:{}", s.port))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = s.http.post(format!("{}/mcp", s.base)).send().await.unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn binds_loopback_only() {
    let listener = http::bind(0).await.unwrap();
    assert!(listener.local_addr().unwrap().ip().is_loopback());
}

#[tokio::test]
async fn send_routes_to_the_provider_the_owner_last_used() {
    let a = fake("a", None);
    let b = fake("b", None);
    let s = Server::start(vec![a.clone(), b.clone()]).await;

    let r: Value = s
        .post("/api/send")
        .json(&json!({ "text": "first" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["provider"], "a");

    s.inbound("b", "1", "from b");
    let r: Value = s
        .post("/api/send")
        .json(&json!({ "text": "second" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["provider"], "b");

    let r: Value = s
        .post("/api/send?provider=a")
        .json(&json!({ "text": "third" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["provider"], "a");
    assert_eq!(*a.sent.lock().unwrap(), vec!["first", "third"]);
    assert_eq!(*b.sent.lock().unwrap(), vec!["second"]);

    let r = s
        .post("/api/send?provider=nope")
        .json(&json!({ "text": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    let h: Value = s
        .get("/api/history")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dirs: Vec<&str> = h["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["direction"].as_str().unwrap())
        .collect();
    assert_eq!(dirs, vec!["out", "in", "out", "out"]);
}

#[tokio::test]
async fn clients_have_independent_cursors_and_wait_does_not_consume() {
    let s = Server::start(vec![fake("a", None)]).await;
    // Register both clients before any message arrives.
    for c in ["one", "two"] {
        s.get(&format!("/api/peek?client={c}"))
            .send()
            .await
            .unwrap();
    }
    let waiter = {
        let req = s.get("/api/wait?client=one&timeout=10&consume=false");
        tokio::spawn(async move { req.send().await.unwrap().json::<Value>().await.unwrap() })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    s.inbound("a", "1", "hello");
    let w = waiter.await.unwrap();
    assert_eq!(w["messages"][0]["text"], "hello");

    let p: Value = s
        .get("/api/peek?client=one")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        p["unread"], 1,
        "wait with consume=false leaves messages unread"
    );
    let r: Value = s
        .get("/api/read?client=one")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["messages"].as_array().unwrap().len(), 1);
    let p: Value = s
        .get("/api/peek?client=one")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["unread"], 0);
    let p: Value = s
        .get("/api/peek?client=two")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["unread"], 1, "another client still sees it");
}

#[tokio::test]
async fn fatal_provider_errors_show_in_status() {
    let s = Server::start(vec![fake("a", Some("bad token"))]).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let st: Value = s
        .get("/api/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["providers"][0]["error"], "bad token");
    assert_eq!(st["providers"][0]["running"], false);
}

/// Parses a Streamable HTTP response (JSON or SSE) into its JSON-RPC messages.
async fn rpc(resp: reqwest::Response) -> Vec<Value> {
    let is_sse = resp
        .headers()
        .get("content-type")
        .is_some_and(|v| v.to_str().unwrap().starts_with("text/event-stream"));
    let body = resp.text().await.unwrap();
    if !is_sse {
        return vec![serde_json::from_str(&body).unwrap()];
    }
    body.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str(d.trim()).ok())
        .collect()
}

#[tokio::test]
async fn mcp_tools_work_over_streamable_http() {
    let a = fake("a", None);
    let s = Server::start(vec![a.clone()]).await;
    let init = s
        .post("/mcp")
        .header("accept", "application/json, text/event-stream")
        .header("x-client", "Claude Code")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init.status().is_success(), "{}", init.status());
    let session = init
        .headers()
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_string());
    let replies = rpc(init).await;
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "hyperwave");

    let with_session = |b: reqwest::RequestBuilder| {
        let b = b
            .header("accept", "application/json, text/event-stream")
            .header("x-client", "Claude Code")
            .header("mcp-protocol-version", "2025-06-18");
        match &session {
            Some(id) => b.header("mcp-session-id", id),
            None => b,
        }
    };
    let r = with_session(s.post("/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());

    let tools = rpc(with_session(s.post("/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .send()
        .await
        .unwrap())
    .await;
    let mut names: Vec<&str> = tools[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["history", "peek", "read", "send", "status", "wait"]
    );

    let sent = rpc(with_session(s.post("/mcp"))
        .json(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "send", "arguments": { "text": "from mcp" } }
        }))
        .send()
        .await
        .unwrap())
    .await;
    assert_eq!(sent[0]["result"]["isError"], false, "{sent:?}");
    assert_eq!(*a.sent.lock().unwrap(), vec!["from mcp"]);

    let h: Value = s
        .get("/api/history")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        h["messages"][0]["client"], "claude-code",
        "X-Client names the sender"
    );
}
