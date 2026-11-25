//! The daemon's HTTP server on 127.0.0.1: `/mcp` (Streamable HTTP MCP) and `/api/*` (REST for the
//! CLI and hooks). Every route checks the `Host` header and the bearer key.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{
    config::sanitize_client,
    hub::{Hub, HubError},
    mcp::HyperwaveMcp,
    redact::redact,
};

#[derive(Clone)]
struct AppState {
    hub: Hub,
    api_key: Arc<String>,
    allowed_hosts: Arc<[String; 2]>,
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": redact(&self.1) }))).into_response()
    }
}

impl From<HubError> for ApiError {
    fn from(e: HubError) -> Self {
        ApiError(
            StatusCode::from_u16(e.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            e.to_string(),
        )
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !state
        .allowed_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(host))
    {
        return ApiError(StatusCode::FORBIDDEN, "forbidden host".into()).into_response();
    }
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(token.trim().as_bytes(), state.api_key.as_bytes()) {
        return ApiError(
            StatusCode::UNAUTHORIZED,
            "missing or wrong bearer key (see the api-key file in the hyperwave data folder)"
                .into(),
        )
        .into_response();
    }
    next.run(req).await
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiQuery {
    client: Option<String>,
    limit: Option<usize>,
    timeout: Option<u64>,
    max_chars: Option<usize>,
    consume: Option<bool>,
    before_id: Option<i64>,
    provider: Option<String>,
}

impl ApiQuery {
    fn client(&self, headers: &HeaderMap) -> String {
        let name = self
            .client
            .clone()
            .or_else(|| {
                headers
                    .get(crate::mcp::CLIENT_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "cli".to_string());
        sanitize_client(&name)
    }
}

#[derive(Debug, Deserialize)]
struct SendBody {
    text: String,
    #[serde(default)]
    provider: Option<String>,
}

async fn api_peek(State(s): State<AppState>, h: HeaderMap, Query(q): Query<ApiQuery>) -> ApiResult {
    Ok(Json(json!(s.hub.peek(&q.client(&h))?)))
}

async fn api_read(State(s): State<AppState>, h: HeaderMap, Query(q): Query<ApiQuery>) -> ApiResult {
    let messages = s.hub.read(&q.client(&h), q.limit, q.max_chars)?;
    Ok(Json(json!({ "messages": messages })))
}

async fn api_wait(State(s): State<AppState>, h: HeaderMap, Query(q): Query<ApiQuery>) -> ApiResult {
    let consume = q.consume.unwrap_or(true);
    let messages = s
        .hub
        .wait(&q.client(&h), q.timeout, q.limit, consume)
        .await?;
    Ok(Json(json!({ "messages": messages })))
}

async fn api_history(State(s): State<AppState>, Query(q): Query<ApiQuery>) -> ApiResult {
    let messages = s.hub.history(q.limit, q.before_id)?;
    Ok(Json(json!({ "messages": messages })))
}

async fn api_send(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<ApiQuery>,
    Json(body): Json<SendBody>,
) -> ApiResult {
    let provider = body.provider.or(q.provider.clone());
    let r = s
        .hub
        .send(&q.client(&h), &body.text, provider.as_deref())
        .await?;
    Ok(Json(json!(r)))
}

async fn api_status(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<ApiQuery>,
) -> ApiResult {
    Ok(Json(json!(s.hub.status(&q.client(&h))?)))
}

async fn api_link_reset(State(s): State<AppState>, Query(q): Query<ApiQuery>) -> ApiResult {
    let provider = q
        .provider
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "provider is required".into()))?;
    s.hub.reset_link(&provider).await?;
    Ok(Json(json!({ "reset": true, "provider": provider })))
}

async fn api_shutdown(State(s): State<AppState>) -> ApiResult {
    tracing::info!("shutdown requested over the API");
    s.hub.shutdown.cancel();
    Ok(Json(json!({ "stopping": true })))
}

/// Builds the full router: `/mcp` and `/api/*`, all behind the Host and bearer checks.
pub fn router(hub: Hub, api_key: String, port: u16) -> axum::Router {
    let allowed_hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let mut config =
        StreamableHttpServerConfig::default().with_allowed_hosts(allowed_hosts.iter().cloned());
    config.cancellation_token = hub.shutdown.child_token();
    let mcp_hub = hub.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(HyperwaveMcp::new(mcp_hub.clone(), None)),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let state = AppState {
        hub,
        api_key: Arc::new(api_key),
        allowed_hosts: Arc::new(allowed_hosts),
    };
    axum::Router::new()
        .nest_service("/mcp", mcp)
        .route("/api/peek", get(api_peek))
        .route("/api/read", get(api_read))
        .route("/api/wait", get(api_wait))
        .route("/api/history", get(api_history))
        .route("/api/send", post(api_send))
        .route("/api/status", get(api_status))
        .route("/api/link/reset", post(api_link_reset))
        .route("/api/shutdown", post(api_shutdown))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Binds 127.0.0.1:`port` (never 0.0.0.0).
pub async fn bind(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port)).await
}

/// Serves until the hub's shutdown token is cancelled.
pub async fn serve(listener: TcpListener, hub: Hub, api_key: String) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let shutdown = hub.shutdown.clone();
    let app = router(hub, api_key, port);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
}
