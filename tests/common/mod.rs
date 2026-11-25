//! A fake Telegram Bot API on wiremock, shared by the integration tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::path_regex};

pub const TOKEN: &str = "123456789:AAFakeTokenForTestsOnly_abcdefghijklmnop";
pub const OWNER: i64 = 4242;
pub const STRANGER: i64 = 666;

#[derive(Default)]
pub struct State {
    pub updates: Vec<Value>,
    pub sent: Vec<Value>,
    pub next_id: i64,
    /// When set, every call answers with this HTTP status and Telegram error body.
    pub fail_with: Option<u16>,
    pub get_updates_calls: usize,
}

#[derive(Clone)]
pub struct FakeTelegram {
    pub server: Arc<MockServer>,
    pub state: Arc<Mutex<State>>,
}

struct Responder {
    state: Arc<Mutex<State>>,
}

impl Respond for Responder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut s = self.state.lock().unwrap();
        if let Some(code) = s.fail_with {
            return ResponseTemplate::new(code).set_body_json(json!({
                "ok": false, "error_code": code, "description": "Unauthorized"
            }));
        }
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
        let method = req.url.path().rsplit('/').next().unwrap_or("").to_string();
        match method.as_str() {
            "getUpdates" => {
                s.get_updates_calls += 1;
                let offset = body["offset"].as_i64().unwrap_or(0);
                let result: Vec<Value> = s
                    .updates
                    .iter()
                    .filter(|u| u["update_id"].as_i64().unwrap() >= offset)
                    .cloned()
                    .collect();
                // A short delay stands in for long polling.
                let delay = if result.is_empty() { 100 } else { 0 };
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": true, "result": result }))
                    .set_delay(std::time::Duration::from_millis(delay))
            }
            "sendMessage" => {
                s.next_id += 1;
                let id = s.next_id;
                s.sent.push(body);
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "ok": true, "result": { "message_id": id } }))
            }
            _ => ResponseTemplate::new(404).set_body_json(
                json!({ "ok": false, "error_code": 404, "description": "Not Found" }),
            ),
        }
    }
}

impl FakeTelegram {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(State::default()));
        Mock::given(path_regex(format!("^/bot{TOKEN}/.*$")))
            .respond_with(Responder {
                state: state.clone(),
            })
            .mount(&server)
            .await;
        Self {
            server: Arc::new(server),
            state,
        }
    }

    pub fn uri(&self) -> String {
        self.server.uri()
    }

    /// Queues a private text message from `chat`.
    pub fn push(&self, chat: i64, text: &str) -> i64 {
        let mut s = self.state.lock().unwrap();
        let id = 1000 + s.updates.len() as i64;
        s.updates.push(json!({
            "update_id": id,
            "message": {
                "message_id": id,
                "date": 1_767_225_600,
                "chat": { "id": chat, "type": "private" },
                "text": text
            }
        }));
        id
    }

    pub fn sent(&self) -> Vec<Value> {
        self.state.lock().unwrap().sent.clone()
    }

    pub fn fail_with(&self, code: Option<u16>) {
        self.state.lock().unwrap().fail_with = code;
    }
}
