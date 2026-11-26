//! End-to-end tests through the real binary: the stdio proxy starts the daemon, which talks to a
//! fake Telegram API.

mod common;

use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use common::{FakeTelegram, OWNER, TOKEN};
use serde_json::{Value, json};

struct Env {
    home: tempfile::TempDir,
    port: u16,
    api: String,
}

impl Env {
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hyperwave"));
        c.env("HYPERWAVE_HOME", self.home.path())
            .env("HYPERWAVE_PORT", self.port.to_string())
            .env("HYPERWAVE_NO_UPDATE_CHECK", "1")
            .env("HYPERWAVE_IGNORE_USER_ENV", "1")
            .env("HYPERWAVE_TELEGRAM_TOKEN", TOKEN)
            .env("HYPERWAVE_TELEGRAM_CHAT_ID", OWNER.to_string())
            .env("HYPERWAVE_TELEGRAM_API_BASE", &self.api)
            .env_remove("HYPERWAVE_LOG");
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.cmd().args(args).stdin(Stdio::null()).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn home(&self) -> PathBuf {
        self.home.path().to_path_buf()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.cmd().args(["service", "stop"]).output();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_to_end() {
    let fake = FakeTelegram::start().await;
    let env = std::sync::Arc::new(Env {
        home: tempfile::tempdir().unwrap(),
        port: free_port(),
        api: fake.uri(),
    });

    // Not running yet: status exits 3.
    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["status"])).await;
    assert_eq!(code, 3, "{out}");

    // The stdio proxy starts the daemon and serves MCP.
    let e = env.clone();
    let replies = blocking(move || {
        let mut child = e
            .cmd()
            .args(["stdio", "--client", "e2e"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
        send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                        "clientInfo": { "name": "e2e", "version": "1" } }
        }));
        let mut replies = Vec::new();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        replies.push(serde_json::from_str::<Value>(&line).unwrap());
        send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        send(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "send", "arguments": { "text": "hello from e2e" } }
        }));
        line.clear();
        stdout.read_line(&mut line).unwrap();
        replies.push(serde_json::from_str::<Value>(&line).unwrap());
        drop(stdin);
        child.wait().unwrap();
        replies
    })
    .await;
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "hyperwave");
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["result"]["isError"], false, "{:?}", replies[1]);
    assert_eq!(fake.sent()[0]["text"], "hello from e2e");
    assert_eq!(fake.sent()[0]["chat_id"], OWNER);

    // Register the CLI and hook cursors before the owner writes.
    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["hook"])).await;
    assert_eq!(
        (code, out.as_str()),
        (0, ""),
        "nothing unread: the hook prints nothing"
    );
    let e = env.clone();
    blocking(move || e.run(&["peek"])).await;

    fake.push(OWNER, "please run the tests");

    let e = env.clone();
    let (code, out, err) = blocking(move || e.run(&["wait", "--timeout", "10"])).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("please run the tests"), "{out}");
    let e = env.clone();
    let (_, out, _) = blocking(move || e.run(&["peek", "--json"])).await;
    let peek: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(peek["unread"], 1, "wait leaves the message unread");

    let e = env.clone();
    let (_, out, _) = blocking(move || e.run(&["read"])).await;
    assert!(out.contains("please run the tests"));
    let e = env.clone();
    let (_, out, _) = blocking(move || e.run(&["read"])).await;
    assert!(out.contains("No unread messages"));

    let e = env.clone();
    let (code, out, _) = blocking(move || {
        let mut c = e.cmd();
        c.arg("hook").stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            (),
        )
    })
    .await;
    assert_eq!(code, 0);
    let hook: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        hook["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(
        hook["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("please run the tests")
    );

    let e = env.clone();
    let (code, _, err) = blocking(move || e.run(&["wait", "--timeout", "1"])).await;
    assert_eq!(code, 2, "{err}");

    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["send", "done", "--json"])).await;
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["provider"],
        "telegram"
    );

    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["history"])).await;
    assert_eq!(code, 0);
    assert!(out.contains("hello from e2e") && out.contains("please run the tests"));

    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["status"])).await;
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("telegram:") && out.contains("linked"), "{out}");

    // Logs never contain the token.
    let log = std::fs::read_to_string(env.home().join("hyperwave.log")).unwrap_or_default();
    assert!(!log.contains(TOKEN));

    let e = env.clone();
    let (code, out, _) = blocking(move || e.run(&["service", "stop"])).await;
    assert_eq!(code, 0, "{out}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let e = env.clone();
    let (code, _, _) = blocking(move || e.run(&["status"])).await;
    assert_eq!(code, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_mode_pushes_messages_into_the_session() {
    let fake = FakeTelegram::start().await;
    let env = std::sync::Arc::new(Env {
        home: tempfile::tempdir().unwrap(),
        port: free_port(),
        api: fake.uri(),
    });

    let e = env.clone();
    let mut child = e
        .cmd()
        .env("HYPERWAVE_CHANNEL", "1")
        .args(["stdio", "--client", "chan"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let next = || rx.recv_timeout(Duration::from_secs(20)).expect("no output");
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();

    // The stateless protocol cannot carry channel events, so discovery is declined.
    send(json!({ "jsonrpc": "2.0", "id": "d", "method": "server/discover", "params": {} }));
    let reply = next();
    assert_eq!(reply["id"], "d");
    assert_eq!(reply["error"]["code"], -32601);

    send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": { "name": "claude-code", "version": "1" } }
    }));
    let init = next();
    assert_eq!(init["id"], 1);
    assert_eq!(
        init["result"]["capabilities"]["experimental"]["claude/channel"],
        json!({})
    );
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Channel mode is on")
    );
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    // Make sure the client's read position exists before the owner writes.
    let e = env.clone();
    blocking(move || e.run(&["peek", "--client", "chan"])).await;
    fake.push(OWNER, "are you there?");

    let event = next();
    assert_eq!(event["method"], "notifications/claude/channel");
    assert_eq!(event["params"]["content"], "are you there?");
    assert_eq!(event["params"]["meta"]["provider"], "telegram");
    assert!(event.get("id").is_none(), "a notification has no id");

    let e = env.clone();
    let (_, out, _) = blocking(move || e.run(&["peek", "--client", "chan", "--json"])).await;
    let peek: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(peek["unread"], 0, "pushed messages are marked read");

    drop(send);
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn hook_is_silent_when_the_daemon_is_down() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hyperwave"))
        .env("HYPERWAVE_HOME", home.path())
        .env("HYPERWAVE_PORT", free_port().to_string())
        .args(["hook"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn daemon_without_provider_explains_setup() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hyperwave"))
        .env("HYPERWAVE_HOME", home.path())
        .env("HYPERWAVE_PORT", free_port().to_string())
        .env_remove("HYPERWAVE_TELEGRAM_TOKEN")
        .env("HYPERWAVE_IGNORE_USER_ENV", "1")
        .args(["daemon"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("HYPERWAVE_TELEGRAM_TOKEN"));
}
