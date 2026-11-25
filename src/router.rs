//! Starts the providers and routes outgoing messages.

use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    providers::{InboundSink, Provider, ProviderError, ProviderStatus},
    redact::{redact, register_pattern, register_secret},
    store::Store,
};

pub struct Router {
    providers: Vec<Arc<dyn Provider>>,
    store: Store,
}

#[derive(Debug, Clone)]
pub struct Routed {
    pub provider: String,
}

impl Router {
    /// Registers every provider's secrets with `redact()` before anything can log them.
    pub fn new(store: Store, providers: Vec<Arc<dyn Provider>>) -> Self {
        for p in &providers {
            for s in p.secrets() {
                register_secret(&s);
            }
            for pattern in p.secret_patterns() {
                register_pattern(pattern);
            }
        }
        Self { providers, store }
    }

    pub fn provider_ids(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.id()).collect()
    }

    /// Spawns each provider's receive loop. A provider that fails fatally stops alone; the daemon
    /// and the other providers keep running.
    pub fn start(&self, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        self.providers
            .iter()
            .map(|p| {
                let p = p.clone();
                let sink = InboundSink::new(self.store.clone(), p.id());
                let shutdown = shutdown.clone();
                tokio::spawn(async move {
                    tracing::info!("{}: started", p.id());
                    match p.run(sink, shutdown).await {
                        Ok(()) => tracing::info!("{}: stopped", p.id()),
                        Err(e) => {
                            tracing::error!("{}: stopped: {}", p.id(), redact(&e.to_string()))
                        }
                    }
                })
            })
            .collect()
    }

    fn find(&self, id: &str) -> Option<&Arc<dyn Provider>> {
        self.providers.iter().find(|p| p.id() == id)
    }

    /// Picks the provider for an outgoing message: the explicit one, else the one the owner last
    /// wrote from, else the first enabled provider.
    pub fn pick(&self, explicit: Option<&str>) -> Result<&Arc<dyn Provider>, ProviderError> {
        if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return self.find(id).ok_or_else(|| {
                ProviderError::Invalid(format!(
                    "unknown provider '{id}'. Enabled providers: {}",
                    self.provider_ids().join(", ")
                ))
            });
        }
        if let Ok(Some(last)) = self.store.last_inbound_provider()
            && let Some(p) = self.find(&last)
        {
            return Ok(p);
        }
        self.providers
            .first()
            .ok_or_else(|| ProviderError::Invalid("no provider is enabled".into()))
    }

    /// Sends `text` to the owner and records it as an `out` message from `client`.
    pub async fn send(
        &self,
        client: &str,
        text: &str,
        provider: Option<&str>,
    ) -> Result<(i64, Routed), ProviderError> {
        let p = self.pick(provider)?;
        p.send(text).await?;
        let id = self.store.insert_outbound(p.id(), client, text)?;
        Ok((
            id,
            Routed {
                provider: p.id().to_string(),
            },
        ))
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        self.providers.iter().map(|p| p.status()).collect()
    }

    pub async fn reset_link(&self, id: &str) -> Result<(), ProviderError> {
        let p = self.find(id).ok_or_else(|| {
            ProviderError::Invalid(format!(
                "unknown provider '{id}'. Enabled providers: {}",
                self.provider_ids().join(", ")
            ))
        })?;
        p.reset_link().await
    }
}
