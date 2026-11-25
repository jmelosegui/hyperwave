mod common;

use common::{FakeTelegram, OWNER, STRANGER, TOKEN};
use hyperwave::{
    config::TelegramConfig,
    providers::{InboundSink, Provider, ProviderError, telegram::TelegramProvider},
    redact::{redact, register_pattern, register_secret},
    store::Store,
};

fn provider(fake: &FakeTelegram, store: &Store, chat_id: Option<i64>) -> TelegramProvider {
    let cfg = TelegramConfig {
        token: TOKEN.to_string(),
        chat_id,
        api_base: fake.uri(),
    };
    TelegramProvider::new(&cfg, store.clone())
}

fn sink(store: &Store) -> InboundSink {
    InboundSink::new(store.clone(), "telegram")
}

#[tokio::test]
async fn start_links_the_first_private_chat_and_drops_strangers() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    store.register_client("agent").unwrap();
    let tg = provider(&fake, &store, None);

    fake.push(STRANGER, "hello before linking");
    fake.push(OWNER, "/start");
    fake.push(STRANGER, "/start");
    fake.push(OWNER, "hi agent");
    fake.push(STRANGER, "let me in");

    let stored = tg.poll_once(&sink(&store), 0).await.unwrap();
    assert_eq!(stored, 1);
    assert_eq!(tg.linked_chat(), Some(OWNER));
    let status = tg.status();
    assert!(status.linked);
    assert_eq!(status.dropped_from_strangers, 3);

    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "only the link confirmation is sent");
    assert_eq!(sent[0]["chat_id"], OWNER);

    let unread = store.read("agent", 20, None).unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].text, "hi agent");
    assert_eq!(unread[0].provider, "telegram");
}

#[tokio::test]
async fn replayed_batches_do_not_duplicate_messages() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    store.register_client("agent").unwrap();
    let tg = provider(&fake, &store, Some(OWNER));
    fake.push(OWNER, "one");
    fake.push(OWNER, "two");

    // Simulate a crash after storing but before committing the offset.
    let updates = tg.fetch_updates(0).await.unwrap();
    assert_eq!(tg.store_updates(&updates, &sink(&store)).await.unwrap(), 2);
    // Restart: the same batch comes again.
    assert_eq!(tg.poll_once(&sink(&store), 0).await.unwrap(), 0);
    assert_eq!(store.message_count().unwrap(), 2);
    // The offset is committed now, so the next poll sees nothing.
    assert_eq!(tg.poll_once(&sink(&store), 0).await.unwrap(), 0);
    assert_eq!(store.read("agent", 20, None).unwrap().len(), 2);
}

#[tokio::test]
async fn env_chat_id_pins_the_owner_and_blocks_reset() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    let tg = provider(&fake, &store, Some(OWNER));
    fake.push(STRANGER, "/start");
    tg.poll_once(&sink(&store), 0).await.unwrap();
    assert_eq!(tg.linked_chat(), Some(OWNER));
    assert!(fake.sent().is_empty());
    assert!(matches!(
        tg.reset_link().await,
        Err(ProviderError::Invalid(_))
    ));
}

#[tokio::test]
async fn reset_link_allows_linking_again() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    let tg = provider(&fake, &store, None);
    fake.push(OWNER, "/start");
    tg.poll_once(&sink(&store), 0).await.unwrap();
    tg.reset_link().await.unwrap();
    assert_eq!(tg.linked_chat(), None);
    fake.push(STRANGER, "/start");
    tg.poll_once(&sink(&store), 0).await.unwrap();
    assert_eq!(tg.linked_chat(), Some(STRANGER));
}

#[tokio::test]
async fn send_requires_a_link_and_splits_long_text() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    let tg = provider(&fake, &store, None);
    assert!(matches!(
        tg.send("hello").await,
        Err(ProviderError::NotLinked(_))
    ));

    let tg = provider(&fake, &store, Some(OWNER));
    let r = tg.send(&"x".repeat(9000)).await.unwrap();
    assert_eq!(r.external_ids.len(), 3);
    assert_eq!(fake.sent().len(), 3);
}

#[tokio::test]
async fn unauthorized_is_fatal_and_errors_never_contain_the_token() {
    let fake = FakeTelegram::start().await;
    let store = Store::open_in_memory().unwrap();
    let tg = provider(&fake, &store, Some(OWNER));
    register_secret(TOKEN);
    for p in tg.secret_patterns() {
        register_pattern(p);
    }
    fake.fail_with(Some(401));

    let shutdown = tokio_util::sync::CancellationToken::new();
    let err = tg.run(sink(&store), shutdown).await.unwrap_err();
    assert!(matches!(err, ProviderError::Fatal(_)));
    let status = tg.status();
    assert!(!status.running);
    assert!(status.error.is_some());
    assert!(!format!("{err} {status:?}").contains(TOKEN));

    // A transport error (connection refused) must not leak the token in the URL either.
    let dead = TelegramProvider::new(
        &TelegramConfig {
            token: TOKEN.into(),
            chat_id: Some(OWNER),
            api_base: "http://127.0.0.1:9".into(),
        },
        store.clone(),
    );
    let err = dead.send("hi").await.unwrap_err().to_string();
    assert!(!err.contains(TOKEN), "{err}");
    assert!(!redact(&format!("https://x/bot{TOKEN}/getMe")).contains(TOKEN));
}
