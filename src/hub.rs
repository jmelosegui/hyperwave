//! The operations behind the MCP tools and the REST API.

use std::{sync::Arc, time::Duration};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::{
    providers::{ProviderError, ProviderStatus},
    redact::redact,
    router::Router,
    store::{HistoryEntry, InboundMessage, Peek, Store, StoreError},
    version::VERSION,
};

pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 200;
pub const DEFAULT_WAIT_SECS: u64 = 50;
pub const MAX_WAIT_SECS: u64 = 300;

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotLinked(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Internal(String),
}

impl HubError {
    pub fn status_code(&self) -> u16 {
        match self {
            HubError::BadRequest(_) => 400,
            HubError::NotLinked(_) => 409,
            HubError::Unavailable(_) => 502,
            HubError::Internal(_) => 500,
        }
    }
}

impl From<StoreError> for HubError {
    fn from(e: StoreError) -> Self {
        HubError::Internal(redact(&e.to_string()))
    }
}

impl From<ProviderError> for HubError {
    fn from(e: ProviderError) -> Self {
        let msg = redact(&e.to_string());
        match e {
            ProviderError::Invalid(_) => HubError::BadRequest(msg),
            ProviderError::NotLinked(_) => HubError::NotLinked(msg),
            ProviderError::Fatal(_) | ProviderError::Transient(_) => HubError::Unavailable(msg),
            ProviderError::Store(_) => HubError::Internal(msg),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendResult {
    pub sent: bool,
    pub id: i64,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    pub version: String,
    pub daemon_uptime_seconds: u64,
    pub unread: u64,
    pub providers: Vec<ProviderStatus>,
}

#[derive(Clone)]
pub struct Hub {
    pub store: Store,
    pub router: Arc<Router>,
    pub shutdown: CancellationToken,
    started: std::time::Instant,
}

pub fn clamp_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

pub fn clamp_wait(secs: Option<u64>) -> Duration {
    Duration::from_secs(secs.unwrap_or(DEFAULT_WAIT_SECS).min(MAX_WAIT_SECS))
}

impl Hub {
    pub fn new(store: Store, router: Arc<Router>, shutdown: CancellationToken) -> Self {
        Self {
            store,
            router,
            shutdown,
            started: std::time::Instant::now(),
        }
    }

    pub async fn send(
        &self,
        client: &str,
        text: &str,
        provider: Option<&str>,
    ) -> Result<SendResult, HubError> {
        if text.trim().is_empty() {
            return Err(HubError::BadRequest("text is empty".into()));
        }
        let (id, routed) = self.router.send(client, text, provider).await?;
        Ok(SendResult {
            sent: true,
            id,
            provider: routed.provider,
        })
    }

    pub fn read(
        &self,
        client: &str,
        limit: Option<usize>,
        max_chars: Option<usize>,
    ) -> Result<Vec<InboundMessage>, HubError> {
        Ok(self.store.read(client, clamp_limit(limit), max_chars)?)
    }

    /// Blocks until the caller has unread messages or the timeout passes. With `consume`, returns
    /// them like `read`; otherwise leaves them unread.
    pub async fn wait(
        &self,
        client: &str,
        timeout_secs: Option<u64>,
        limit: Option<usize>,
        consume: bool,
    ) -> Result<Vec<InboundMessage>, HubError> {
        let timeout = clamp_wait(timeout_secs);
        let shutdown = self.shutdown.clone();
        let has = tokio::select! {
            r = self.store.wait_unread(client, timeout) => r?,
            _ = shutdown.cancelled() => false,
        };
        if !has {
            return Ok(Vec::new());
        }
        if consume {
            self.read(client, limit, None)
        } else {
            Ok(self.store.unread(client, clamp_limit(limit))?)
        }
    }

    pub fn peek(&self, client: &str) -> Result<Peek, HubError> {
        Ok(self.store.peek(client)?)
    }

    pub fn history(
        &self,
        limit: Option<usize>,
        before_id: Option<i64>,
    ) -> Result<Vec<HistoryEntry>, HubError> {
        Ok(self.store.history(clamp_limit(limit), before_id)?)
    }

    pub fn status(&self, client: &str) -> Result<StatusReport, HubError> {
        Ok(StatusReport {
            version: VERSION.to_string(),
            daemon_uptime_seconds: self.started.elapsed().as_secs(),
            unread: self.store.peek(client)?.unread,
            providers: self.router.statuses(),
        })
    }

    pub async fn reset_link(&self, provider: &str) -> Result<(), HubError> {
        Ok(self.router.reset_link(provider).await?)
    }
}
