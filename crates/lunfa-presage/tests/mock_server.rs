//! Lunfa against Signal's mock server, end to end: the core and the presage backend as
//! the app runs them, talking to `@signalapp/mock-server` (the server Signal Desktop's
//! own integration tests use) instead of Signal's servers. The mock server plays the
//! phones: it links Lunfa, decrypts what Lunfa sends with libsignal, and answers.
//!
//! Needs Node and the harness's packages: `npm ci --prefix
//! crates/lunfa-presage/tests/mock-server`. Ignored by default; run with
//! `cargo xtask mock` (or `cargo nextest run -p lunfa-presage --test mock_server
//! --run-ignored all`).
//!
//! The connection goes to the mock server through libsignal-service's test-only
//! `test-servers` feature, a dev-dependency: release builds can't have it, and only
//! [`Server::Staging`] is redirected. TLS is still verified, against the mock server's
//! own CA.

#![cfg(test)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use lunfa_core::api::{Command, Event};
use lunfa_core::engine::Core;
use lunfa_core::guard::SendAllowList;
use lunfa_core::secrets::MemorySecretStore;
use lunfa_core::startup::StartupPlan;
use lunfa_core::{ChatId, Server};
use lunfa_presage::PresageBackend;
use presage::libsignal_service::configuration::{ServiceConfiguration, use_test_servers};
use serde_json::{Value, json};

/// How long any one step may take before the test gives up.
const STEP: Duration = Duration::from_secs(60);

/// The mock server, run by `tests/mock-server/harness.js`: JSON-line commands in, one
/// JSON-line answer out per command.
struct Mock {
    child: Child,
    stdin: ChildStdin,
    answers: mpsc::Receiver<Value>,
    next_id: u64,
    /// Answers that came while waiting for another.
    early: HashMap<u64, Value>,
}

impl Mock {
    fn start() -> (Self, Value) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mock-server");
        assert!(
            dir.join("node_modules").exists(),
            "run `npm ci --prefix {}` first",
            dir.display()
        );
        let mut child = Process::new("node")
            .arg(dir.join("harness.js"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("node runs");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, answers) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let ready = answers.recv_timeout(STEP).expect("the mock server starts");
        assert_eq!(ready["event"], "ready", "{ready}");
        let mock = Self {
            child,
            stdin,
            answers,
            next_id: 1,
            early: HashMap::new(),
        };
        (mock, ready)
    }

    /// Sends `op` and returns its id; [`Mock::wait`] gets the answer.
    fn ask(&mut self, op: &str, mut args: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        args["id"] = json!(id);
        args["op"] = json!(op);
        writeln!(self.stdin, "{args}").unwrap();
        self.stdin.flush().unwrap();
        id
    }

    fn wait(&mut self, id: u64) -> Value {
        let deadline = Instant::now() + STEP;
        loop {
            if let Some(answer) = self.early.remove(&id) {
                return Self::ok(answer);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let answer = self
                .answers
                .recv_timeout(left)
                .expect("the mock server answers");
            let got = answer["id"].as_u64().unwrap_or_default();
            if got == id {
                return Self::ok(answer);
            }
            self.early.insert(got, answer);
        }
    }

    fn call(&mut self, op: &str, args: Value) -> Value {
        let id = self.ask(op, args);
        self.wait(id)
    }

    fn ok(answer: Value) -> Value {
        assert!(
            answer.get("error").is_none(),
            "mock server: {}",
            answer["error"]
        );
        answer["ok"].clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// [`use_test_servers`] is one setting for the whole process: tests that run side by
/// side in one process (`cargo test`, not nextest) take turns.
static ONE_MOCK_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Sends libsignal-service's staging connections to the mock server.
fn use_mock_servers(ready: &Value) {
    let servers = ServiceConfiguration::test_servers(
        ready["url"].as_str().unwrap().parse().unwrap(),
        ready["ca"].as_str().unwrap().to_owned(),
        &BASE64_STANDARD
            .decode(ready["trust_root"].as_str().unwrap())
            .unwrap(),
        &BASE64_STANDARD
            .decode(ready["zk_public"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    use_test_servers(Some(servers));
}

/// The core as the app runs it, on the presage backend, with a keyring in memory.
struct Lunfa {
    core: Option<Core>,
    events: tokio::sync::mpsc::Receiver<Event>,
    next_id: u64,
    _data: tempfile::TempDir,
}

impl Lunfa {
    fn start(allow: Vec<ChatId>) -> Self {
        let data = tempfile::tempdir().unwrap();
        let server_dir =
            lunfa_core::storage::open_server_dir(data.path(), Server::Staging).unwrap();
        let plan = StartupPlan {
            server: Server::Staging,
            server_dir: server_dir.clone(),
            store: MemorySecretStore::new(),
        };
        let (core, events) =
            Core::spawn_with_startup(SendAllowList::new(allow), Some(plan), move || {
                PresageBackend::new(Server::Staging, server_dir)
            })
            .unwrap();
        Self {
            core: Some(core),
            events,
            next_id: 1,
            _data: data,
        }
    }

    /// Submits a command written as JSON (as `lunfa-cli session` takes them); returns its
    /// request id.
    fn submit(&mut self, mut command: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        command["request_id"] = json!(id);
        let command: Command = serde_json::from_value(command).unwrap();
        self.core
            .as_ref()
            .unwrap()
            .sender()
            .submit_blocking(command)
            .unwrap();
        id
    }

    /// The next event, as JSON, within [`STEP`].
    fn next(&mut self) -> Value {
        let deadline = Instant::now() + STEP;
        loop {
            match self.events.try_recv() {
                Ok(event) => return serde_json::to_value(&event).unwrap(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "no event from Lunfa for {STEP:?}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("Lunfa stopped: {err}"),
            }
        }
    }

    /// Events until one matches `wanted`, which is returned; errors fail the test.
    fn until(&mut self, mut wanted: impl FnMut(&Value) -> bool) -> Value {
        loop {
            let event = self.next();
            assert_ne!(event["type"], "error", "Lunfa: {event}");
            if wanted(&event) {
                return event;
            }
        }
    }
}

impl Drop for Lunfa {
    fn drop(&mut self) {
        if let Some(core) = self.core.take() {
            let _ = core.shutdown();
        }
    }
}

/// Links a new Lunfa to `phone`'s account through the mock server; returns the account.
fn link(lunfa: &mut Lunfa, mock: &mut Mock, phone: &str) -> Value {
    lunfa.submit(json!({"type": "link_device", "device_name": "lunfa test", "history": false}));
    let url = lunfa.until(|e| e["type"] == "link_url")["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let linking = mock.ask("link", json!({"phone": phone, "url": url}));
    let account = lunfa.until(|e| e["type"] == "linked")["account"]["id"].clone();
    mock.wait(linking);
    account
}

/// Alice's account linked on a new Lunfa, Bob as another account with his phone, and a
/// session both ways: Bob wrote first and Alice accepted his message request.
struct Pair {
    _turn: std::sync::MutexGuard<'static, ()>,
    mock: Mock,
    lunfa: Lunfa,
    account: Value,
    to_bob: ChatId,
}

fn alice_and_bob() -> Pair {
    let turn = ONE_MOCK_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut mock, ready) = Mock::start();
    use_mock_servers(&ready);
    let bob = mock.call("phone", json!({"name": "bob"}))["aci"]
        .as_str()
        .unwrap()
        .to_owned();
    mock.call("phone", json!({"name": "alice", "contacts": ["bob"]}));
    let to_bob = ChatId::try_from(format!("aci:{bob}")).unwrap();

    let mut lunfa = Lunfa::start(vec![to_bob.clone()]);
    let account = link(&mut lunfa, &mut mock, "alice");
    mock.call(
        "send_text",
        json!({"from": "bob", "to": "alice", "text": "hola"}),
    );
    lunfa.until(|e| e["type"] == "message_added" && e["message"]["text"] == "hola");
    // Bob isn't in Alice's contacts on Lunfa's side: accept his message request.
    lunfa.submit(json!({"type": "accept_chat", "account": account, "chat": to_bob}));
    lunfa.until(|e| e["type"] == "chat_accepted");
    Pair {
        _turn: turn,
        mock,
        lunfa,
        account,
        to_bob,
    }
}

/// Fails unless each of `sent` is in `got` exactly once.
fn exactly_once(sent: &[String], got: &[String]) {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for text in got {
        *counts.entry(text.as_str()).or_default() += 1;
    }
    let lost: Vec<&String> = sent
        .iter()
        .filter(|t| !counts.contains_key(t.as_str()))
        .collect();
    let twice: Vec<(&&str, &usize)> = counts.iter().filter(|(_, n)| **n > 1).collect();
    assert!(
        lost.is_empty(),
        "{} of {} never arrived: {lost:?}",
        lost.len(),
        sent.len()
    );
    assert!(twice.is_empty(), "arrived more than once: {twice:?}");
}

/// The lost messages of 28/12/2026: Bob's phone answers every message with a delivery
/// receipt at once, as phones do, so the receipts reach Lunfa while it is still sending
/// the next ones. A decrypt beside an encrypt on one session stored the old sending
/// counter, and Bob's phone couldn't read the message after it ("old counter";
/// "decryption failed" here). Fixed by the session lock in Lunfa's libsignal-service-rs
/// and presage forks (docs/forks.md): without it, 2 to 4 of the 40 are lost every run.
#[test]
#[ignore = "needs Node and `npm ci` in tests/mock-server: `cargo xtask mock`"]
fn every_text_sent_while_receipts_come_back_arrives_exactly_once() {
    let Pair {
        _turn,
        mut mock,
        mut lunfa,
        account,
        to_bob,
    } = alice_and_bob();
    mock.call("auto_receipts", json!({"phone": "bob"}));
    mock.call("faults", json!({"delay_min_ms": 0, "delay_max_ms": 30}));

    let sent: Vec<String> = (0..40).map(|n| format!("mensaje {n}")).collect();
    let mut pending: Vec<u64> = sent
        .iter()
        .map(|text| {
            lunfa.submit(json!({
                "type": "send_text", "account": account, "chat": to_bob, "text": text,
            }))
        })
        .collect();
    while !pending.is_empty() {
        let event = lunfa.until(|e| e["type"] == "message_sent");
        pending.retain(|id| Some(*id) != event["request_id"].as_u64());
    }

    // Everything Bob's phone got, until nothing more comes for a while.
    let mut texts: Vec<String> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_secs(3) {
        let got = mock.call("received", json!({"phone": "bob"}));
        let new_texts = got["texts"].as_array().unwrap();
        let new_errors = got["unreadable"].as_array().unwrap();
        if !new_texts.is_empty() || !new_errors.is_empty() {
            quiet_since = Instant::now();
        }
        texts.extend(
            new_texts
                .iter()
                .map(|t| t["body"].as_str().unwrap().to_owned()),
        );
        unreadable.extend(new_errors.iter().map(|e| e.as_str().unwrap().to_owned()));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        unreadable.is_empty(),
        "Bob's phone couldn't read {} messages: {unreadable:?}",
        unreadable.len()
    );
    exactly_once(&sent, &texts);
}

/// Bob writes 30 texts while Lunfa's connection keeps dropping, sometimes before Lunfa
/// acknowledged what it got, so the server delivers those again on the next connection
/// (as Signal's server does). Lunfa shows each once and keeps each once.
#[test]
#[ignore = "needs Node and `npm ci` in tests/mock-server: `cargo xtask mock`"]
fn every_text_received_over_a_dropping_connection_is_kept_exactly_once() {
    let Pair {
        _turn,
        mut mock,
        mut lunfa,
        account,
        to_bob,
    } = alice_and_bob();
    mock.call(
        "faults",
        json!({"delay_min_ms": 0, "delay_max_ms": 20, "drop_every": 4}),
    );

    let sent: Vec<String> = (0..30).map(|n| format!("respuesta {n}")).collect();
    for text in &sent {
        mock.call(
            "send_text",
            json!({"from": "bob", "to": "alice", "text": text}),
        );
    }
    let mut shown: Vec<String> = Vec::new();
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_secs(5) {
        match lunfa.events.try_recv() {
            Ok(event) => {
                let event = serde_json::to_value(&event).unwrap();
                if event["type"] == "message_added" && event["message"]["chat"] == to_bob.as_str() {
                    shown.push(event["message"]["text"].as_str().unwrap().to_owned());
                    quiet_since = Instant::now();
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    shown.retain(|text| text != "hola");
    exactly_once(&sent, &shown);

    lunfa.submit(json!({
        "type": "load_messages", "account": account, "chat": to_bob, "limit": 200,
    }));
    let page = lunfa.until(|e| e["type"] == "messages");
    let mut kept: Vec<String> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap().to_owned())
        .collect();
    kept.retain(|text| text != "hola");
    exactly_once(&sent, &kept);
}
