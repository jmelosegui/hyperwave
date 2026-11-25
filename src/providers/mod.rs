//! Messaging providers. Each provider connects hyperwave to one messaging service.

pub mod telegram;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::store::Store;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The provider cannot continue (for example, the service rejected the credentials).
    #[error("{0}")]
    Fatal(String),
    /// A temporary failure; the operation may succeed later.
    #[error("{0}")]
    Transient(String),
    /// No owner channel is linked yet.
    #[error("not linked: {0}")]
    NotLinked(String),
    /// The request is invalid (for example, empty text).
    #[error("{0}")]
    Invalid(String),
    #[error("store error: {0}")]
    Store(String),
}

impl From<crate::store::StoreError> for ProviderError {
    fn from(e: crate::store::StoreError) -> Self {
        ProviderError::Store(e.to_string())
    }
}

/// Health of a provider, shown by `status`. Never contains secrets or owner ids.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatus {
    pub id: String,
    pub running: bool,
    pub linked: bool,
    pub last_receive_at: Option<String>,
    pub error: Option<String>,
    pub dropped_from_strangers: u64,
}

/// What a provider returns after sending: the provider's ids for the sent chunks.
#[derive(Debug, Clone, Default)]
pub struct SentRef {
    pub external_ids: Vec<String>,
}

/// Where a provider puts the owner's messages.
#[derive(Clone)]
pub struct InboundSink {
    store: Store,
    provider: &'static str,
}

impl InboundSink {
    pub fn new(store: Store, provider: &'static str) -> Self {
        Self { store, provider }
    }

    /// Stores a message from the owner and returns once it is committed. Returns `false` when the
    /// message was already stored (a replayed batch).
    pub fn store(
        &self,
        external_id: &str,
        text: &str,
        sent_at: DateTime<Utc>,
    ) -> Result<bool, ProviderError> {
        Ok(self
            .store
            .insert_inbound(self.provider, external_id, text, sent_at)?
            .is_some())
    }
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable short id, stored with every message: `"telegram"`.
    fn id(&self) -> &'static str;
    /// Secrets that `redact()` must remove from every log line, error and tool result.
    fn secrets(&self) -> Vec<String>;
    /// Regular expressions for values that look like this provider's secrets.
    fn secret_patterns(&self) -> Vec<&'static str> {
        Vec::new()
    }
    /// Receive loop. Stores owner messages through `sink` and returns only on shutdown or a fatal
    /// error. Handles its own linking, backoff and resume position.
    async fn run(
        &self,
        sink: InboundSink,
        shutdown: CancellationToken,
    ) -> Result<(), ProviderError>;
    /// Sends plain text to the owner channel, split to the provider's size limit.
    async fn send(&self, text: &str) -> Result<SentRef, ProviderError>;
    /// Health for `status`.
    fn status(&self) -> ProviderStatus;
    /// Unlinks the owner channel so the next link request links again.
    async fn reset_link(&self) -> Result<(), ProviderError>;
}
