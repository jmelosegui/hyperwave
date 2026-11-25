//! Telegram provider: one private bot, one owner chat, long polling with `getUpdates`.

use std::{sync::Mutex, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{InboundSink, Provider, ProviderError, ProviderStatus, SentRef};
use crate::{
    config::TelegramConfig,
    redact::redact,
    store::{Store, format_time},
};

pub const ID: &str = "telegram";
/// Telegram's limit is 4096 UTF-16 code units per message; stay below it.
pub const MAX_CHUNK: usize = 4000;
pub const POLL_TIMEOUT_SECS: u64 = 50;
pub const LINKED_REPLY: &str = "Linked. I will read and answer messages from this chat only.";
pub const TOKEN_PATTERN: &str = r"\d+:[A-Za-z0-9_-]{30,}";

const BACKOFF_SECS: [u64; 5] = [1, 2, 5, 10, 30];
const CONFLICT_RETRY_SECS: u64 = 60;

const KEY_OFFSET: &str = "telegram.offset";
const KEY_CHAT_ID: &str = "telegram.chat_id";
const KEY_DROPPED: &str = "telegram.dropped_count";

#[derive(Debug, thiserror::Error)]
pub enum TgError {
    #[error(
        "Telegram rejected the bot token (HTTP 401). Check HYPERWAVE_TELEGRAM_TOKEN, then restart the daemon."
    )]
    Unauthorized,
    #[error(
        "another getUpdates consumer or a webhook is active (HTTP 409): {0}. Retrying every 60 s."
    )]
    Conflict(String),
    #[error("rate limited by Telegram, retrying in {0} s")]
    RateLimited(u64),
    #[error("network error talking to Telegram: {0}")]
    Network(String),
    #[error("Telegram API error: {0}")]
    Api(String),
    #[error("store error: {0}")]
    Store(String),
}

impl From<ProviderError> for TgError {
    fn from(e: ProviderError) -> Self {
        TgError::Store(e.to_string())
    }
}

impl From<crate::store::StoreError> for TgError {
    fn from(e: crate::store::StoreError) -> Self {
        TgError::Store(e.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct ApiResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
    error_code: Option<u16>,
    parameters: Option<ResponseParameters>,
}

#[derive(Debug, Deserialize)]
struct ResponseParameters {
    retry_after: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<TgMessage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgMessage {
    pub message_id: i64,
    pub date: i64,
    pub chat: Chat,
    pub text: Option<String>,
    pub caption: Option<String>,
    #[serde(flatten)]
    pub rest: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Deserialize)]
struct SentMessage {
    message_id: i64,
}

/// The kinds of non-text messages, recorded as `[kind]`.
const MEDIA_KINDS: [&str; 14] = [
    "photo",
    "voice",
    "video",
    "video_note",
    "audio",
    "document",
    "sticker",
    "animation",
    "location",
    "venue",
    "contact",
    "poll",
    "dice",
    "story",
];

impl TgMessage {
    /// The text to store: the message text, or `[photo]` (plus caption) for non-text messages.
    pub fn display_text(&self) -> String {
        if let Some(text) = &self.text {
            return text.clone();
        }
        let kind = MEDIA_KINDS
            .iter()
            .find(|k| self.rest.contains_key(**k))
            .copied()
            .unwrap_or("unsupported message");
        match &self.caption {
            Some(c) if !c.is_empty() => format!("[{kind}] {c}"),
            _ => format!("[{kind}]"),
        }
    }
}

#[derive(Default)]
struct RuntimeStatus {
    running: bool,
    last_receive_at: Option<String>,
    error: Option<String>,
}

pub struct TelegramProvider {
    http: reqwest::Client,
    api_base: String,
    token: String,
    env_chat_id: Option<i64>,
    store: Store,
    status: Mutex<RuntimeStatus>,
}

impl TelegramProvider {
    pub fn new(config: &TelegramConfig, store: Store) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("hyperwave/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client builds");
        Self {
            http,
            api_base: config.api_base.clone(),
            token: config.token.clone(),
            env_chat_id: config.chat_id,
            store,
            status: Mutex::new(RuntimeStatus::default()),
        }
    }

    fn set_status(&self, f: impl FnOnce(&mut RuntimeStatus)) {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// The linked owner chat: `HYPERWAVE_TELEGRAM_CHAT_ID`, else the chat linked with `/start`.
    pub fn linked_chat(&self) -> Option<i64> {
        self.env_chat_id.or_else(|| {
            self.store
                .get_state(KEY_CHAT_ID)
                .ok()
                .flatten()
                .and_then(|v| v.parse().ok())
        })
    }

    fn dropped(&self) -> u64 {
        self.store
            .get_state(KEY_DROPPED)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    fn count_dropped(&self) -> Result<(), TgError> {
        let n = self.dropped() + 1;
        self.store.set_state(KEY_DROPPED, &n.to_string())?;
        Ok(())
    }

    fn offset(&self) -> i64 {
        self.store
            .get_state(KEY_OFFSET)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    /// Advances the resume position. Called only after the batch is stored.
    pub fn commit_offset(&self, next: i64) -> Result<(), TgError> {
        self.store.set_state(KEY_OFFSET, &next.to_string())?;
        Ok(())
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<T, TgError> {
        let url = format!("{}/bot{}/{}", self.api_base, self.token, method);
        let resp = self
            .http
            .post(url)
            .json(body)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| TgError::Network(redact(&e.without_url().to_string())))?;
        let status = resp.status().as_u16();
        let parsed: Result<ApiResponse<T>, _> = resp.json().await;
        let error_code = parsed
            .as_ref()
            .ok()
            .and_then(|p| p.error_code)
            .unwrap_or(status);
        match parsed {
            Ok(ApiResponse {
                ok: true,
                result: Some(result),
                ..
            }) => Ok(result),
            Ok(p) => {
                let description = redact(p.description.as_deref().unwrap_or("unknown error"));
                Err(match error_code {
                    401 | 404 => TgError::Unauthorized,
                    409 => TgError::Conflict(description),
                    429 => {
                        TgError::RateLimited(p.parameters.and_then(|p| p.retry_after).unwrap_or(5))
                    }
                    _ => TgError::Api(format!("{error_code}: {description}")),
                })
            }
            Err(e) => Err(match status {
                401 | 404 => TgError::Unauthorized,
                409 => TgError::Conflict(format!("HTTP {status}")),
                _ => TgError::Network(redact(&e.without_url().to_string())),
            }),
        }
    }

    /// Fetches the next batch of updates after the committed offset.
    pub async fn fetch_updates(&self, timeout_secs: u64) -> Result<Vec<Update>, TgError> {
        let body = json!({
            "offset": self.offset(),
            "timeout": timeout_secs,
            "allowed_updates": ["message"],
        });
        self.call("getUpdates", &body, Duration::from_secs(timeout_secs + 15))
            .await
    }

    /// Stores the owner's messages from a batch, links on `/start`, and drops everything else.
    /// Returns how many new messages were stored. Does not commit the offset.
    pub async fn store_updates(
        &self,
        updates: &[Update],
        sink: &InboundSink,
    ) -> Result<usize, TgError> {
        let mut stored = 0;
        for update in updates {
            let Some(msg) = &update.message else {
                continue;
            };
            let text = msg.display_text();
            let is_start = is_start_command(&text);
            match self.linked_chat() {
                None if is_start && msg.chat.kind == "private" => {
                    self.store
                        .set_state(KEY_CHAT_ID, &msg.chat.id.to_string())?;
                    tracing::info!("telegram: linked the owner chat");
                    if let Err(e) = self.send_to(msg.chat.id, LINKED_REPLY).await {
                        tracing::warn!(
                            "telegram: could not confirm linking: {}",
                            redact(&e.to_string())
                        );
                    }
                }
                Some(owner) if owner == msg.chat.id => {
                    if is_start {
                        continue;
                    }
                    let sent_at =
                        DateTime::<Utc>::from_timestamp(msg.date, 0).unwrap_or_else(Utc::now);
                    if sink.store(&update.update_id.to_string(), &text, sent_at)? {
                        stored += 1;
                    }
                    self.set_status(|s| s.last_receive_at = Some(format_time(Utc::now())));
                }
                _ => {
                    self.count_dropped()?;
                    tracing::info!(
                        "telegram: dropped a message from a chat that is not the owner's"
                    );
                }
            }
        }
        Ok(stored)
    }

    /// One receive cycle: fetch, store, then commit the offset.
    pub async fn poll_once(&self, sink: &InboundSink, timeout_secs: u64) -> Result<usize, TgError> {
        let updates = self.fetch_updates(timeout_secs).await?;
        let stored = self.store_updates(&updates, sink).await?;
        if let Some(last) = updates.iter().map(|u| u.update_id).max() {
            self.commit_offset(last + 1)?;
        }
        Ok(stored)
    }

    async fn send_to(&self, chat_id: i64, text: &str) -> Result<Vec<String>, TgError> {
        let mut ids = Vec::new();
        for chunk in split_text(text, MAX_CHUNK) {
            let sent: SentMessage = self
                .call(
                    "sendMessage",
                    &json!({ "chat_id": chat_id, "text": chunk }),
                    Duration::from_secs(30),
                )
                .await?;
            ids.push(sent.message_id.to_string());
        }
        Ok(ids)
    }
}

pub fn is_start_command(text: &str) -> bool {
    let t = text.trim();
    t == "/start" || t.starts_with("/start ") || t.starts_with("/start@")
}

/// Splits text into chunks of at most `max` UTF-16 code units (Telegram's unit), preferring to
/// break at a newline in the last quarter of a chunk. Joining the chunks gives back the text.
pub fn split_text(text: &str, max: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut units = 0;
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            if units + c.len_utf16() > max {
                end = i;
                break;
            }
            units += c.len_utf16();
        }
        if end < rest.len()
            && let Some(nl) = rest[..end].rfind('\n')
            && nl + 1 >= end * 3 / 4
        {
            end = nl + 1;
        }
        chunks.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    chunks
}

fn map_error(e: TgError) -> ProviderError {
    match e {
        TgError::Unauthorized => ProviderError::Fatal(e.to_string()),
        TgError::Store(s) => ProviderError::Store(s),
        other => ProviderError::Transient(redact(&other.to_string())),
    }
}

async fn sleep_or_cancel(secs: u64, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => false,
        _ = tokio::time::sleep(Duration::from_secs(secs)) => true,
    }
}

#[async_trait]
impl Provider for TelegramProvider {
    fn id(&self) -> &'static str {
        ID
    }

    fn secrets(&self) -> Vec<String> {
        vec![self.token.clone()]
    }

    fn secret_patterns(&self) -> Vec<&'static str> {
        vec![TOKEN_PATTERN]
    }

    async fn run(
        &self,
        sink: InboundSink,
        shutdown: CancellationToken,
    ) -> Result<(), ProviderError> {
        self.set_status(|s| {
            s.running = true;
            s.error = None;
        });
        let mut failures = 0usize;
        let result = loop {
            let res = tokio::select! {
                _ = shutdown.cancelled() => break Ok(()),
                r = self.poll_once(&sink, POLL_TIMEOUT_SECS) => r,
            };
            let wait = match res {
                Ok(_) => {
                    failures = 0;
                    self.set_status(|s| s.error = None);
                    continue;
                }
                Err(TgError::Unauthorized) => {
                    let msg = TgError::Unauthorized.to_string();
                    tracing::error!("telegram: {msg}");
                    self.set_status(|s| s.error = Some(msg.clone()));
                    break Err(ProviderError::Fatal(msg));
                }
                Err(e @ TgError::Conflict(_)) => {
                    let msg = redact(&e.to_string());
                    tracing::warn!("telegram: {msg}");
                    self.set_status(|s| s.error = Some(msg));
                    CONFLICT_RETRY_SECS
                }
                Err(TgError::RateLimited(secs)) => secs,
                Err(e) => {
                    let msg = redact(&e.to_string());
                    let wait = BACKOFF_SECS[failures.min(BACKOFF_SECS.len() - 1)];
                    tracing::warn!("telegram: {msg}; retrying in {wait} s");
                    self.set_status(|s| s.error = Some(msg));
                    failures += 1;
                    wait
                }
            };
            if !sleep_or_cancel(wait, &shutdown).await {
                break Ok(());
            }
        };
        self.set_status(|s| s.running = false);
        result
    }

    async fn send(&self, text: &str) -> Result<SentRef, ProviderError> {
        if text.trim().is_empty() {
            return Err(ProviderError::Invalid("text is empty".into()));
        }
        let chat = self.linked_chat().ok_or_else(|| {
            ProviderError::NotLinked(
                "send /start to your bot from your Telegram account first".into(),
            )
        })?;
        let external_ids = self.send_to(chat, text).await.map_err(map_error)?;
        Ok(SentRef { external_ids })
    }

    fn status(&self) -> ProviderStatus {
        let rt = self.status.lock().unwrap_or_else(|e| e.into_inner());
        ProviderStatus {
            id: ID.to_string(),
            running: rt.running,
            linked: self.linked_chat().is_some(),
            last_receive_at: rt.last_receive_at.clone(),
            error: rt.error.clone(),
            dropped_from_strangers: self.dropped(),
        }
    }

    async fn reset_link(&self) -> Result<(), ProviderError> {
        if self.env_chat_id.is_some() {
            return Err(ProviderError::Invalid(
                "HYPERWAVE_TELEGRAM_CHAT_ID is set, so the owner chat is fixed. Unset it and restart the daemon to link with /start.".into(),
            ));
        }
        self.store.delete_state(KEY_CHAT_ID)?;
        tracing::info!("telegram: owner chat unlinked; the next /start links again");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_text() {
        let text = "a".repeat(9000);
        let chunks = split_text(&text, MAX_CHUNK);
        assert_eq!(
            chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
            vec![4000, 4000, 1000]
        );
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn splits_at_newline_and_counts_utf16() {
        let text = format!("{}\n{}", "a".repeat(3500), "b".repeat(1000));
        let chunks = split_text(&text, MAX_CHUNK);
        assert_eq!(chunks[0].len(), 3501);
        assert_eq!(chunks.concat(), text);

        let emoji = "😀".repeat(3000);
        for c in split_text(&emoji, MAX_CHUNK) {
            assert!(c.encode_utf16().count() <= MAX_CHUNK);
        }
    }

    #[test]
    fn detects_start() {
        assert!(is_start_command("/start"));
        assert!(is_start_command("/start abc"));
        assert!(is_start_command("/start@mybot"));
        assert!(!is_start_command("/started"));
        assert!(!is_start_command("hello /start"));
    }
}
