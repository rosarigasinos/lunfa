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

/// What a test's Lunfa child needs: the mock server, its own data folder, and the chats
/// it may send to. Passed in [`CHILD_ENV`] as JSON.
const CHILD_ENV: &str = "LUNFA_MOCK_CHILD";

/// Lunfa as the app runs it, in a process of its own so a test can kill it: this test
/// binary again, running [`lunfa_child`]. Its stdout carries events as JSON lines; its
/// stderr is Lunfa's own log, written as the app writes it (redacted), kept for the
/// checks in [`no_one_is_named_in`].
struct Lunfa {
    child: Child,
    stdin: Option<ChildStdin>,
    events: mpsc::Receiver<Value>,
    log: std::sync::Arc<std::sync::Mutex<String>>,
    next_id: u64,
}

impl Lunfa {
    /// Starts Lunfa on `data`, a folder that outlives it, so a second start picks up
    /// where a killed one stopped. Request ids go on from `first_id`.
    fn start(ready: &Value, data: &std::path::Path, allow: &[ChatId], first_id: u64) -> Self {
        let setup = json!({
            "url": ready["url"], "ca": ready["ca"], "trust_root": ready["trust_root"],
            "zk_public": ready["zk_public"], "data": data,
            "allow": allow.iter().map(ChatId::as_str).collect::<Vec<_>>(),
        });
        let mut child = Process::new(std::env::current_exe().unwrap())
            .args(["lunfa_child", "--exact", "--ignored", "--nocapture", "--test-threads", "1"])
            .env(CHILD_ENV, setup.to_string())
            // Lunfa's crates at every level, libraries at info and above: the most any
            // build can log (`lunfa_core::logging::may_log`).
            .env("LUNFA_LOG", "trace")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the test binary runs again");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { break };
                // libtest prints its own lines around ours.
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        let log = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let kept = std::sync::Arc::clone(&log);
        std::thread::spawn(move || {
            for line in stderr.lines() {
                let Ok(line) = line else { break };
                let mut kept = kept.lock().unwrap();
                kept.push_str(&line);
                kept.push('\n');
            }
        });
        Self {
            child,
            stdin,
            events,
            log,
            next_id: first_id,
        }
    }

    /// Submits a command written as JSON (as `lunfa-cli session` takes them); returns its
    /// request id.
    fn submit(&mut self, mut command: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        command["request_id"] = json!(id);
        let stdin = self.stdin.as_mut().expect("Lunfa is running");
        writeln!(stdin, "{command}").unwrap();
        stdin.flush().unwrap();
        id
    }

    /// The next event within [`STEP`].
    fn next(&mut self) -> Value {
        match self.events.recv_timeout(STEP) {
            Ok(event) => event,
            Err(err) => panic!("no event from Lunfa ({err}); its log:\n{}", self.log()),
        }
    }

    /// The next event if one comes within `wait`.
    fn next_within(&mut self, wait: Duration) -> Option<Value> {
        self.events.recv_timeout(wait).ok()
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

    /// Kills Lunfa at once, as a crash or `kill -9` would: no shutdown, nothing flushed.
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Waits for Lunfa to end, when something else killed it.
    fn wait_exit(&mut self) {
        let deadline = Instant::now() + STEP;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "Lunfa didn't end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    /// Closes stdin, so Lunfa shuts down as the CLI's session does, and waits for it.
    fn stop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + STEP;
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Lunfa {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A keyring that outlives Lunfa: each secret is a file in one folder, so a Lunfa started
/// again after a kill opens the same databases. Tests only.
#[derive(Debug)]
struct FileKeyring(PathBuf);

impl FileKeyring {
    fn path(&self, name: &lunfa_core::secrets::SecretName) -> PathBuf {
        let file: String = name
            .as_str()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.0.join(file)
    }
}

impl lunfa_core::secrets::SecretStore for FileKeyring {
    fn prompts_on_access(&self) -> bool {
        false
    }

    async fn unlock(&self) -> Result<(), lunfa_core::secrets::StoreError> {
        Ok(())
    }

    async fn get(
        &self,
        name: &lunfa_core::secrets::SecretName,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, lunfa_core::secrets::StoreError> {
        Ok(std::fs::read(self.path(name))
            .ok()
            .map(zeroize::Zeroizing::new))
    }

    async fn set(
        &self,
        name: &lunfa_core::secrets::SecretName,
        secret: &[u8],
    ) -> Result<(), lunfa_core::secrets::StoreError> {
        std::fs::create_dir_all(&self.0).unwrap();
        std::fs::write(self.path(name), secret).unwrap();
        Ok(())
    }

    async fn delete(
        &self,
        name: &lunfa_core::secrets::SecretName,
    ) -> Result<(), lunfa_core::secrets::StoreError> {
        let _ = std::fs::remove_file(self.path(name));
        Ok(())
    }
}

/// Not a test: the Lunfa a test starts in a process of its own ([`Lunfa::start`]). Does
/// nothing unless [`CHILD_ENV`] is set. Runs the core on the presage backend against the
/// mock server, takes commands as JSON lines on stdin, prints each event as a JSON line,
/// and stops when stdin closes.
#[test]
#[ignore = "started by the mock server tests, as their Lunfa"]
fn lunfa_child() {
    let Ok(setup) = std::env::var(CHILD_ENV) else {
        return;
    };
    let setup: Value = serde_json::from_str(&setup).unwrap();
    init_logging_as_the_app_does();
    use_test_servers(Some(
        ServiceConfiguration::test_servers(
            setup["url"].as_str().unwrap().parse().unwrap(),
            setup["ca"].as_str().unwrap().to_owned(),
            &BASE64_STANDARD
                .decode(setup["trust_root"].as_str().unwrap())
                .unwrap(),
            &BASE64_STANDARD
                .decode(setup["zk_public"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap(),
    ));
    let data = PathBuf::from(setup["data"].as_str().unwrap());
    let allow: Vec<ChatId> = setup["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| ChatId::try_from(chat.as_str().unwrap()).unwrap())
        .collect();
    let server_dir = lunfa_core::storage::open_server_dir(&data, Server::Staging).unwrap();
    let plan = StartupPlan {
        server: Server::Staging,
        server_dir: server_dir.clone(),
        store: FileKeyring(data.join("keyring")),
    };
    let (core, mut events) =
        Core::spawn_with_startup(SendAllowList::new(allow), Some(plan), move || {
            PresageBackend::new(Server::Staging, server_dir)
        })
        .unwrap();
    let commands = core.sender();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            let command: Command = serde_json::from_str(&line).unwrap();
            if commands.submit_blocking(command).is_err() {
                break;
            }
        }
        // stdin closed: the test is done with this Lunfa.
        std::process::exit(0);
    });
    let mut out = std::io::stdout();
    while let Some(event) = events.blocking_recv() {
        let event: Event = event;
        writeln!(out, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        out.flush().unwrap();
    }
    let _ = core.shutdown();
}

/// Lunfa's logging as `lunfa-cli` sets it up (crates/lunfa-cli/src/main.rs,
/// `init_logging`): the same filter and the same redacting writer, so the checks read
/// what a user's terminal or journal would get.
fn init_logging_as_the_app_does() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    lunfa_core::logging::redact_panics();
    let filter = tracing_subscriber::EnvFilter::try_from_env("LUNFA_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::filter_fn(
            lunfa_core::logging::may_log,
        ))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(lunfa_core::logging::redacting_stderr)
                .with_ansi(false)
                .with_filter(filter),
        )
        .with(lunfa_core::logging::memory_layer())
        .init();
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
    mock: Mock,
    ready: Value,
    lunfa: Lunfa,
    account: Value,
    to_bob: ChatId,
    /// Lunfa's data folder, which outlives each Lunfa process. A test must keep it to its
    /// end (`data: _data`, never left in `..`): dropped, the folder goes while Lunfa still
    /// runs in it, and Lunfa then reads chats from presage's store, not its own database.
    data: tempfile::TempDir,
    /// What names Alice and Bob: their numbers, ids and profile names. None may show
    /// in Lunfa's logs.
    secrets: Vec<String>,
}

fn alice_and_bob() -> Pair {
    let (mut mock, ready) = Mock::start();
    // Profile names nothing else in a log could contain.
    let bob = mock.call(
        "phone",
        json!({"name": "bob", "profile_name": "Perfil Bobqx"}),
    );
    let alice = mock.call(
        "phone",
        json!({"name": "alice", "profile_name": "Perfil Aliceqx", "contacts": ["bob"]}),
    );
    let mut secrets = vec!["Perfil Bobqx".to_owned(), "Perfil Aliceqx".to_owned()];
    for who in [&alice, &bob] {
        for key in ["aci", "pni"] {
            if let Some(id) = who[key].as_str() {
                secrets.push(id.to_owned());
                secrets.push(id.replace('-', ""));
            }
        }
        if let Some(number) = who["number"].as_str() {
            secrets.push(number.to_owned());
            secrets.push(number.trim_start_matches('+').to_owned());
        }
    }
    let to_bob = ChatId::try_from(format!("aci:{}", bob["aci"].as_str().unwrap())).unwrap();

    let data = tempfile::tempdir().unwrap();
    let mut lunfa = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), 1);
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
        mock,
        ready,
        lunfa,
        account,
        to_bob,
        data,
        secrets,
    }
}

/// Fails unless each of `sent` is in `got` exactly once.
#[track_caller]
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

/// What Bob's phone got until nothing more came for 3 s, as Bob's phone shows it: one
/// message per timestamp, as Signal's apps keep a message sent again at its own time
/// once. Fails if the phone couldn't read anything.
fn bobs_texts(mock: &mut Mock) -> Vec<String> {
    let mut seen: HashMap<(u64, String), ()> = HashMap::new();
    let mut unreadable: Vec<String> = Vec::new();
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_secs(3) {
        let got = mock.call("received", json!({"phone": "bob"}));
        let new_texts = got["texts"].as_array().unwrap();
        let new_errors = got["unreadable"].as_array().unwrap();
        if !new_texts.is_empty() || !new_errors.is_empty() {
            quiet_since = Instant::now();
        }
        for text in new_texts {
            seen.insert(
                (
                    text["timestamp"].as_u64().unwrap(),
                    text["body"].as_str().unwrap().to_owned(),
                ),
                (),
            );
        }
        unreadable.extend(new_errors.iter().map(|e| e.as_str().unwrap().to_owned()));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        unreadable.is_empty(),
        "Bob's phone couldn't read {} messages: {unreadable:?}",
        unreadable.len()
    );
    seen.into_keys().map(|(_, body)| body).collect()
}

/// Fails if Lunfa's log names Alice or Bob: a number, an account id (with or without
/// dashes) or a profile name (#305; CLAUDE.md's rule on numbers). Checks the log as the
/// app writes it, at the most it can log, and the in-memory log `get_log` hands out.
fn no_one_is_named_in(lunfa: &mut Lunfa, secrets: &[String]) {
    lunfa.submit(json!({"type": "get_log", "limit": 1000}));
    let memory = lunfa.until(|e| e["type"] == "log").to_string();
    let log = lunfa.log();
    assert!(
        log.lines().count() > 10,
        "Lunfa logged almost nothing:\n{log}"
    );
    for (name, text) in [("stderr", &log), ("get_log", &memory)] {
        let named: Vec<&String> = secrets
            .iter()
            .filter(|s| text.contains(s.as_str()))
            .collect();
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| secrets.iter().any(|s| line.contains(s.as_str())))
            .take(5)
            .collect();
        assert!(
            named.is_empty(),
            "Lunfa's {name} log names Alice or Bob ({} of {} checked strings), e.g.:\n{}",
            named.len(),
            secrets.len(),
            lines.join("\n")
        );
    }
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
        mut mock,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data: _data,
        ..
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
    exactly_once(&sent, &bobs_texts(&mut mock));
    no_one_is_named_in(&mut lunfa, &secrets);
}

/// Bob writes 30 texts while Lunfa's connection keeps dropping, sometimes before Lunfa
/// acknowledged what it got, so the server delivers those again on the next connection
/// (as Signal's server does). Lunfa shows each once and keeps each once.
#[test]
#[ignore = "needs Node and `npm ci` in tests/mock-server: `cargo xtask mock`"]
fn every_text_received_over_a_dropping_connection_is_kept_exactly_once() {
    let Pair {
        mut mock,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data: _data,
        ..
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
        let Some(event) = lunfa.next_within(Duration::from_millis(200)) else {
            continue;
        };
        if event["type"] == "message_added" && event["message"]["chat"] == to_bob.as_str() {
            shown.push(event["message"]["text"].as_str().unwrap().to_owned());
            quiet_since = Instant::now();
        }
    }
    shown.retain(|text| text != "hola");
    exactly_once(&sent, &shown);

    let mut kept = texts_in(&mut lunfa, &account, &to_bob)
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>();
    kept.retain(|text| text != "hola");
    exactly_once(&sent, &kept);
    no_one_is_named_in(&mut lunfa, &secrets);
}

/// Each text in Lunfa's history of `chat`, with its status (null for theirs).
fn texts_in(lunfa: &mut Lunfa, account: &Value, chat: &ChatId) -> Vec<(String, Value)> {
    let id = lunfa.submit(json!({
        "type": "load_messages", "account": account, "chat": chat, "limit": 200,
    }));
    let page = lunfa.until(|e| e["type"] == "messages" && e["request_id"] == id);
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["text"].as_str().unwrap().to_owned(), m["status"].clone()))
        .collect()
}

/// A text Lunfa said was sent stays sent after a kill, with Bob's receipts at their
/// message's own millisecond, where presage's store keeps one row per chat (QA on #339,
/// 28/12: a receipt saved after the text replaces it, and the next start would show it
/// "Not sent" though Bob had it). A guard: the race it guards (a kill between the send
/// returning and the mirror marking it) is too narrow to hit from here, so this passed
/// before `outbox::went_out` too.
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_text_said_sent_before_a_kill_is_never_shown_failed() {
    let Pair {
        mut mock,
        ready,
        mut lunfa,
        account,
        to_bob,
        data,
        secrets,
    } = alice_and_bob();
    mock.call("auto_receipts", json!({"phone": "bob", "same_time": true}));

    let mut said_sent = Vec::new();
    for n in 0..5 {
        let text = format!("dicho enviado {n}");
        lunfa.submit(json!({
            "type": "send_text", "account": account, "chat": to_bob, "text": text,
        }));
        let sent = lunfa.until(|e| e["type"] == "message_sent");
        said_sent.push(sent["message"]["text"].as_str().unwrap().to_owned());
    }
    no_one_is_named_in(&mut lunfa, &secrets);
    // At once: whatever Lunfa does after saying "sent" is cut off.
    lunfa.kill();
    let next_id = lunfa.next_id;
    drop(lunfa);
    // Bob has them all, and his receipts have taken their places in presage's store.
    exactly_once(&said_sent, &bobs_texts(&mut mock));

    let mut again = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), next_id);
    let deadline = Instant::now() + STEP;
    let mine = loop {
        let mine: Vec<(String, Value)> = texts_in(&mut again, &account, &to_bob)
            .into_iter()
            .filter(|(text, _)| text != "hola")
            .collect();
        if mine.iter().all(|(_, status)| status != "sending") {
            break mine;
        }
        assert!(
            Instant::now() < deadline,
            "still sending after a restart: {mine:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let kept: Vec<String> = mine.iter().map(|(text, _)| text.clone()).collect();
    exactly_once(&said_sent, &kept);
    let shown_failed: Vec<&(String, Value)> = mine
        .iter()
        .filter(|(_, status)| status == "failed")
        .collect();
    assert!(
        shown_failed.is_empty(),
        "said sent, Bob has them, shown Not sent after the restart: {shown_failed:?}"
    );
    let restarted = again.log();
    assert!(
        !secrets.iter().any(|s| restarted.contains(s.as_str())),
        "the restarted Lunfa's log names Alice or Bob"
    );
    again.stop();
}
/// Lunfa is killed (as `kill -9` would) while it sends 10 texts, with Bob's receipts
/// coming back. Started again on the same folder, Lunfa still has all 10 in Alice's
/// history: each sent, or failed with a Retry, none left "sending" (#331, #333). Retrying
/// the failed ones gets every text to Bob's phone exactly once, and nothing unreadable.
#[test]
#[ignore = "needs Node and `npm ci` in tests/mock-server: `cargo xtask mock`"]
fn a_kill_while_sending_loses_no_text_and_retry_sends_each_once() {
    let Pair {
        mut mock,
        ready,
        mut lunfa,
        account,
        to_bob,
        data,
        secrets,
    } = alice_and_bob();
    mock.call("auto_receipts", json!({"phone": "bob"}));
    mock.call("faults", json!({"delay_min_ms": 0, "delay_max_ms": 30}));

    let sent: Vec<String> = (0..10).map(|n| format!("antes del corte {n}")).collect();
    for text in &sent {
        lunfa.submit(json!({
            "type": "send_text", "account": account, "chat": to_bob, "text": text,
        }));
    }
    // Kill it as soon as the first is out: the others are queued, being encrypted or on
    // the wire.
    lunfa.until(|e| e["type"] == "message_sent");
    lunfa.kill();
    let before_kill = lunfa.log();
    let next_id = lunfa.next_id;
    drop(lunfa);

    let mut again = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), next_id);
    // Lunfa settles what was still sending once the account is open again.
    let deadline = Instant::now() + STEP;
    let mine = loop {
        let mine: Vec<(String, Value)> = texts_in(&mut again, &account, &to_bob)
            .into_iter()
            .filter(|(text, _)| text != "hola")
            .collect();
        if mine.iter().all(|(_, status)| status != "sending") {
            break mine;
        }
        assert!(
            Instant::now() < deadline,
            "still sending after a restart: {mine:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let kept: Vec<String> = mine.iter().map(|(text, _)| text.clone()).collect();
    exactly_once(&sent, &kept);
    assert!(
        mine.iter().any(|(_, status)| status == "failed"),
        "the kill came after every send ended, so nothing was tested: {mine:?}"
    );

    // Retry each failed text, as the person would.
    let id = again.submit(json!({
        "type": "load_messages", "account": account, "chat": to_bob, "limit": 200,
    }));
    let page = again.until(|e| e["type"] == "messages" && e["request_id"] == id);
    let failed: Vec<Value> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["status"] == "failed")
        .map(|m| m["id"].clone())
        .collect();
    for message in &failed {
        let id = again.submit(json!({
            "type": "retry_send", "account": account, "chat": to_bob, "message": message,
        }));
        again.until(|e| e["type"] == "send_retried" && e["request_id"] == id);
    }
    exactly_once(&sent, &bobs_texts(&mut mock));
    assert!(
        !secrets.iter().any(|s| before_kill.contains(s.as_str())),
        "the killed Lunfa's log names Alice or Bob"
    );
    no_one_is_named_in(&mut again, &secrets);
    again.stop();
}

/// The network goes dead without a word, as after a suspend or a Wi-Fi switch (the live
/// runs of 27 and 28/12: #299, #323, #326). Lunfa keeps answering while a send hangs,
/// reconnects when told the network changed instead of waiting out a keepalive (30 to
/// 60 s), gets what Bob wrote meanwhile once each, and the hung text reaches Bob once.
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_dead_connection_freezes_nothing_and_loses_nothing() {
    let Pair {
        mut mock,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data: _data,
        ..
    } = alice_and_bob();
    mock.call("auto_receipts", json!({"phone": "bob"}));
    // A connection younger than 10 s is kept when asked to reconnect (wake::KEEP_FRESH).
    std::thread::sleep(Duration::from_millis(10_500));

    mock.call("faults", json!({"stall": true}));
    lunfa.submit(json!({
        "type": "send_text", "account": account, "chat": to_bob, "text": "al volver",
    }));
    // Bob's texts a second after ours, so no two share a millisecond.
    let start = now_ms() + 1_000;
    let meanwhile: Vec<String> = (0..3).map(|n| format!("mientras tanto {n}")).collect();
    for (n, text) in (0_u64..).zip(&meanwhile) {
        mock.call(
            "send_text",
            json!({
                "from": "bob", "to": "alice", "text": text, "timestamp": start + n,
                "wait": false,
            }),
        );
    }
    // It still answers, and shows the text waiting (it's saved as it's sent, #333).
    let mut waiting = false;
    for _ in 0..10 {
        let asked = Instant::now();
        let history = texts_in(&mut lunfa, &account, &to_bob);
        let answered_in = asked.elapsed();
        assert!(
            answered_in < Duration::from_secs(1),
            "Lunfa froze for {answered_in:?} on a dead network"
        );
        waiting = history
            .iter()
            .any(|(text, status)| text == "al volver" && status == "sending");
        if waiting {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let history = texts_in(&mut lunfa, &account, &to_bob);
    assert!(
        waiting,
        "the text sent into a dead network isn't shown waiting: {history:?}"
    );

    // The network is back, and the app says so (as it does when the network changes).
    mock.call("faults", json!({"stall": false}));
    let back = Instant::now();
    lunfa.submit(json!({"type": "reconnect"}));
    let mut shown: Vec<String> = Vec::new();
    while !meanwhile.iter().all(|t| shown.contains(t)) {
        // A keepalive would take 30 s or more to notice.
        assert!(
            back.elapsed() < Duration::from_secs(20),
            "nothing came in after reconnecting: {shown:?}"
        );
        let Some(event) = lunfa.next_within(Duration::from_millis(200)) else {
            continue;
        };
        if event["type"] == "message_added" && event["message"]["chat"] == to_bob.as_str() {
            shown.push(event["message"]["text"].as_str().unwrap().to_owned());
        }
    }
    exactly_once(&meanwhile, &shown);
    // The hung text went out once the connection was back.
    exactly_once(&["al volver".to_owned()], &bobs_texts(&mut mock));
    let mut kept: Vec<String> = Vec::new();
    for (text, status) in texts_in(&mut lunfa, &account, &to_bob) {
        if text == "al volver" {
            assert!(
                status == "sent" || status == "delivered",
                "al volver is {status} though Bob has it"
            );
        }
        kept.push(text);
    }
    kept.retain(|text| text != "hola");
    let mut all = meanwhile.clone();
    all.push("al volver".to_owned());
    exactly_once(&all, &kept);
    no_one_is_named_in(&mut lunfa, &secrets);
}

/// A network that dies just after a connect, while the connection is younger than
/// `wake::KEEP_FRESH`: the app's reconnect asks come too soon, so they are held, not
/// dropped. Dropped, the dead socket went unnoticed until the keepalive (57 s, 29/12).
/// Several asks make one reconnect.
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_reconnect_asked_too_soon_comes_once_the_connection_is_ten_seconds_old() {
    let Pair {
        mut mock,
        mut lunfa,
        account: _,
        to_bob,
        secrets,
        data: _data,
        ..
    } = alice_and_bob();
    let connected = lunfa.log().matches("connected to Signal").count();
    mock.call("faults", json!({"stall": true}));
    std::thread::sleep(Duration::from_secs(2));
    mock.call("faults", json!({"stall": false}));
    let back = Instant::now();
    for _ in 0..5 {
        lunfa.submit(json!({"type": "reconnect"}));
        std::thread::sleep(Duration::from_millis(200));
    }
    let text = "después del corte".to_owned();
    mock.call(
        "send_text",
        json!({"from": "bob", "to": "alice", "text": text, "wait": false}),
    );
    let mut shown: Vec<String> = Vec::new();
    while !shown.contains(&text) {
        // Up to KEEP_FRESH from the connect, then a new connection: well under the
        // keepalive's 30 s or more.
        assert!(
            back.elapsed() < Duration::from_secs(20),
            "nothing came in after the network came back"
        );
        let Some(event) = lunfa.next_within(Duration::from_millis(200)) else {
            continue;
        };
        if event["type"] == "message_added" && event["message"]["chat"] == to_bob.as_str() {
            shown.push(event["message"]["text"].as_str().unwrap().to_owned());
        }
    }
    exactly_once(&[text], &shown);
    // Five asks, one reconnect.
    std::thread::sleep(Duration::from_secs(1));
    let log = lunfa.log();
    assert_eq!(log.matches("reconnecting now, as asked earlier").count(), 1);
    assert_eq!(log.matches("connected to Signal").count(), connected + 1);
    no_one_is_named_in(&mut lunfa, &secrets);
    lunfa.stop();
}

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A text deleted for us while the network is dead, then Lunfa is killed: presage's
/// store drops its copy only once the sync to our other devices goes out, so the next
/// start's copy into the app database brought it back (QA, 02/01/2027).
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_text_deleted_for_us_offline_stays_gone_after_a_restart() {
    let Pair {
        mut mock,
        ready,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data,
    } = alice_and_bob();
    for text in ["para borrar", "para guardar"] {
        mock.call(
            "send_text",
            json!({"from": "bob", "to": "alice", "text": text}),
        );
    }
    let gone = loop {
        let added = lunfa.until(|e| e["type"] == "message_added");
        if added["message"]["text"] == "para borrar" {
            break added["message"]["id"].clone();
        }
    };
    lunfa.until(|e| e["type"] == "message_added" && e["message"]["text"] == "para guardar");
    mock.call("faults", json!({"stall": true}));
    lunfa.submit(json!({
        "type": "delete_message", "account": account, "chat": to_bob, "message": gone,
    }));
    lunfa.until(|e| e["type"] == "message_removed");
    std::thread::sleep(Duration::from_millis(500));
    no_one_is_named_in(&mut lunfa, &secrets);
    lunfa.kill();
    let next_id = lunfa.next_id;
    drop(lunfa);
    mock.call("faults", json!({"stall": false}));

    // The next start copies what presage's store has into the app database.
    let mut again = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), next_id);
    let deadline = Instant::now() + STEP;
    loop {
        again.submit(json!({"type": "get_log", "limit": 1000}));
        let log = again.until(|e| e["type"] == "log").to_string();
        if log.contains("app database caught up") {
            break;
        }
        assert!(Instant::now() < deadline, "the startup copy never finished");
        std::thread::sleep(Duration::from_millis(200));
    }
    let shown: Vec<String> = texts_in(&mut again, &account, &to_bob)
        .into_iter()
        .map(|(text, _)| text)
        .filter(|text| text != "hola")
        .collect();
    assert_eq!(
        shown,
        ["para guardar"],
        "a text deleted for us came back after a restart"
    );
    no_one_is_named_in(&mut again, &secrets);
    again.stop();
}

/// Two messages in one chat in the same millisecond, one each way: both are kept and
/// shown. presage's store keeps one message per chat and millisecond, so only Lunfa's own
/// database can show both.
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn two_messages_in_one_millisecond_are_both_kept() {
    let Pair {
        mut mock,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data: _data,
        ..
    } = alice_and_bob();
    let id = lunfa.submit(json!({
        "type": "send_text", "account": account, "chat": to_bob, "text": "a la vez mío",
    }));
    let sent = lunfa.until(|e| e["request_id"] == id);
    let at = sent["message"]["sent_at_ms"].as_u64().unwrap();
    mock.call(
        "send_text",
        json!({"from": "bob", "to": "alice", "text": "a la vez suyo", "timestamp": at}),
    );
    lunfa.until(|e| e["type"] == "message_added" && e["message"]["text"] == "a la vez suyo");
    let both = ["a la vez mío".to_owned(), "a la vez suyo".to_owned()];
    // The mirror saves Bob's a moment after it's shown.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut kept: Vec<String> = texts_in(&mut lunfa, &account, &to_bob)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        kept.retain(|text| text != "hola");
        if kept.len() >= 2 || Instant::now() > deadline {
            exactly_once(&both, &kept);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    no_one_is_named_in(&mut lunfa, &secrets);
}

/// Bob gets a new phone, so a new safety number (#311, #313, #316, live run 27/12): our
/// next text is stopped before it is encrypted to his new key, names him, and waits;
/// once accepted ("Send anyway") it reaches him exactly once. His own texts with the new
/// key come in meanwhile.
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_new_safety_number_holds_our_text_until_accepted() {
    let Pair {
        mut mock,
        mut lunfa,
        account,
        to_bob,
        secrets,
        // Kept to the end: dropped, its folder goes, and Lunfa with it.
        data: _data,
        ..
    } = alice_and_bob();
    let id = lunfa.submit(json!({
        "type": "send_text", "account": account, "chat": to_bob, "text": "antes del cambio",
    }));
    lunfa.until(|e| e["type"] == "message_sent" && e["request_id"] == id);
    exactly_once(&["antes del cambio".to_owned()], &bobs_texts(&mut mock));

    mock.call("reinstall", json!({"phone": "bob"}));
    let id = lunfa.submit(json!({
        "type": "send_text", "account": account, "chat": to_bob, "text": "después del cambio",
    }));
    let refused = loop {
        let event = lunfa.next();
        if event["request_id"] == id {
            break event;
        }
    };
    assert_eq!(
        refused["type"], "error",
        "sent to a new safety number: {refused}"
    );
    assert_eq!(refused["code"], "untrusted_identity", "{refused}");
    // Nothing went to his new key.
    let got = bobs_texts(&mut mock);
    assert!(
        got.is_empty(),
        "Bob got {got:?} before the change was accepted"
    );

    let id = lunfa.submit(json!({
        "type": "list_held_people", "account": account, "chat": to_bob,
    }));
    let held = lunfa.until(|e| e["request_id"] == id);
    assert_eq!(
        held["people"]
            .as_array()
            .map(|p| p.iter().map(|p| p["chat"].clone()).collect::<Vec<_>>()),
        Some(vec![json!(to_bob.as_str())]),
        "{held}"
    );

    let id = lunfa.submit(json!({
        "type": "accept_safety_number", "account": account, "chat": to_bob,
    }));
    lunfa.until(|e| e["type"] == "safety_number_accepted" && e["request_id"] == id);
    // Retry it, as the "Not sent · Retry" row does.
    let failed: Vec<Value> = {
        let id = lunfa.submit(json!({
            "type": "load_messages", "account": account, "chat": to_bob, "limit": 50,
        }));
        let page = lunfa.until(|e| e["type"] == "messages" && e["request_id"] == id);
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["status"] == "failed")
            .map(|m| m["id"].clone())
            .collect()
    };
    assert_eq!(failed.len(), 1, "the held text isn't shown Not sent");
    let id = lunfa.submit(json!({
        "type": "retry_send", "account": account, "chat": to_bob, "message": failed[0],
    }));
    lunfa.until(|e| e["type"] == "send_retried" && e["request_id"] == id);
    exactly_once(&["después del cambio".to_owned()], &bobs_texts(&mut mock));

    // His texts with the new key are read.
    mock.call(
        "send_text",
        json!({"from": "bob", "to": "alice", "text": "teléfono nuevo"}),
    );
    lunfa.until(|e| e["type"] == "message_added" && e["message"]["text"] == "teléfono nuevo");
    no_one_is_named_in(&mut lunfa, &secrets);
}

/// Lunfa is killed the moment it acknowledges a text from Bob, as a crash, an OOM kill or
/// a power cut could land. The server has then deleted it, so Lunfa must already have
/// saved it: after a restart it is in Alice's history exactly once, with no "couldn't be
/// read" notice, and Bob's phone saw nothing unreadable. Before the fork patch that
/// acknowledges an envelope only once its message is saved, libsignal-service acked
/// each as it read it, and the text was lost for good (found by the soak, 29/12).
#[test]
#[ignore = "needs Node 22+ and the mock server: cargo xtask mock"]
fn a_text_acknowledged_as_lunfa_is_killed_is_kept() {
    let Pair {
        mut mock,
        ready,
        mut lunfa,
        account,
        to_bob,
        data,
        secrets,
    } = alice_and_bob();
    let mut theirs: Vec<String> = Vec::new();
    for round in 0..6 {
        let text = format!("justo antes del corte {round}");
        mock.call("kill_on_ack", json!({"pid": lunfa.child.id()}));
        mock.call(
            "send_text",
            json!({"from": "bob", "to": "alice", "text": text, "wait": false}),
        );
        theirs.push(text);
        lunfa.wait_exit();
        let log = lunfa.log();
        assert!(
            !secrets.iter().any(|s| log.contains(s.as_str())),
            "the killed Lunfa's log names Alice or Bob"
        );
        let next_id = lunfa.next_id;
        drop(lunfa);
        lunfa = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), next_id);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let kept: Vec<String> = texts_in(&mut lunfa, &account, &to_bob)
                .into_iter()
                .map(|(text, _)| text)
                .filter(|text| text != "hola")
                .collect();
            if kept.len() >= theirs.len() || Instant::now() > deadline {
                exactly_once(&theirs, &kept);
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let id = lunfa.submit(json!({
        "type": "load_messages", "account": account, "chat": to_bob, "limit": 200,
    }));
    let page = lunfa.until(|e| e["type"] == "messages" && e["request_id"] == id);
    let notices: Vec<&Value> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "delivery_issue")
        .collect();
    assert!(notices.is_empty(), "a couldn't-be-read notice: {notices:?}");
    assert!(
        bobs_texts(&mut mock).is_empty(),
        "Lunfa sent Bob something unexpected"
    );
    no_one_is_named_in(&mut lunfa, &secrets);
    lunfa.stop();
}

/// Presage's store, opened as a second writer with its key from the test keyring, so a
/// test can hold its write lock. Readers still read (the store is in WAL mode).
///
/// It may close while Lunfa runs: Lunfa keeps its lock on the file (#344), so this
/// connection closing isn't the last one and leaves the WAL alone.
fn presage_store(data: &std::path::Path) -> (tokio::runtime::Runtime, sqlx::SqliteConnection) {
    use sqlx::ConnectOptions as _;
    fn find(dir: &std::path::Path, name: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|n| n == name) {
                return Some(path);
            }
        }
        None
    }
    let store = find(data, "presage.sqlite").expect("no presage store");
    let key_file = std::fs::read_dir(data.join("keyring"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("app-db"))
        .expect("no app database key");
    let key = lunfa_core::db::DbKey::from_slice(&std::fs::read(key_file).unwrap())
        .expect("not a key")
        .presage_store_key();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(store)
        .pragma("key", String::clone(&key.sqlcipher_pragma()));
    let connection = runtime.block_on(options.connect()).unwrap();
    (runtime, connection)
}

/// A text whose save fails (the store is busy) is not acknowledged and none of its key
/// updates are written; presage then takes the queue again on a new connection, so the
/// copy comes first, decrypts and is kept once.
#[test]
#[ignore = "needs Node 22+ and the mock server; run with `cargo xtask mock`"]
fn a_text_whose_save_fails_comes_again() {
    let Pair {
        mut mock,
        ready: _,
        mut lunfa,
        account,
        to_bob,
        data,
        secrets,
    } = alice_and_bob();
    let (runtime, mut store) = presage_store(data.path());
    runtime
        .block_on(sqlx::query("BEGIN IMMEDIATE").execute(&mut store))
        .unwrap();
    let sent = mock.call(
        "send_text",
        json!({"from": "bob", "to": "alice", "text": "cuando se pueda", "wait": false}),
    );
    // presage's store waits 30 s for a busy database before it gives up.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !lunfa.log().contains("error saving message to store") {
        assert!(Instant::now() < deadline, "the save never failed");
        std::thread::sleep(Duration::from_millis(200));
    }
    runtime
        .block_on(sqlx::query("ROLLBACK").execute(&mut store))
        .unwrap();
    // Closed while Lunfa runs, as another process would: the WAL must stay (#344).
    runtime.block_on(sqlx::Connection::close(store)).unwrap();
    let theirs = vec!["cuando se pueda".to_owned()];
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let kept: Vec<String> = texts_in(&mut lunfa, &account, &to_bob)
            .into_iter()
            .map(|(text, _)| text)
            .filter(|text| text != "hola")
            .collect();
        if !kept.is_empty() || Instant::now() > deadline {
            exactly_once(&theirs, &kept);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let id = lunfa.submit(json!({
        "type": "load_messages", "account": account, "chat": to_bob, "limit": 200,
    }));
    let page = lunfa.until(|e| e["type"] == "messages" && e["request_id"] == id);
    assert!(
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["kind"] != "delivery_issue"),
        "a couldn't-be-read notice"
    );
    no_one_is_named_in(&mut lunfa, &secrets);
    lunfa.stop();
    // presage's own store has it too: the redelivered copy was saved, not only shown.
    drop(runtime);
    let (runtime, mut store) = presage_store(data.path());
    let rows: i64 = runtime
        .block_on(
            sqlx::query_scalar("SELECT COUNT(*) FROM thread_messages WHERE ts = ?")
                .bind(sent["timestamp"].as_i64().unwrap())
                .fetch_one(&mut store),
        )
        .unwrap();
    assert_eq!(rows, 1, "the text isn't in presage's store");
}

/// How long the soak runs: `LUNFA_SOAK_MINUTES` (the nightly sets it), else 1 minute.
fn soak_length() -> Duration {
    let minutes = std::env::var("LUNFA_SOAK_MINUTES")
        .ok()
        .and_then(|m| m.parse::<u64>().ok())
        .unwrap_or(1);
    Duration::from_secs(minutes * 60)
}

/// Lunfa's resident memory in kB (Linux), to see it level off in the nightly's log.
fn resident_kb(lunfa: &Lunfa) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{}/status", lunfa.child.id())).ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Waits until none of Alice's texts to Bob is still sending, then retries each failed
/// one as the person would. Returns how many it retried.
fn settle_and_retry(lunfa: &mut Lunfa, account: &Value, to_bob: &ChatId) -> usize {
    let deadline = Instant::now() + STEP;
    let failed = loop {
        let messages = all_messages(lunfa, account, to_bob);
        if messages.iter().all(|m| m["status"] != "sending") {
            break messages
                .iter()
                .filter(|m| m["status"] == "failed")
                .map(|m| m["id"].clone())
                .collect::<Vec<_>>();
        }
        assert!(Instant::now() < deadline, "texts left sending for a minute");
        std::thread::sleep(Duration::from_millis(200));
    };
    for message in &failed {
        let id = lunfa.submit(json!({
            "type": "retry_send", "account": account, "chat": to_bob, "message": message,
        }));
        lunfa.until(|e| e["type"] == "send_retried" && e["request_id"] == id);
    }
    failed.len()
}

/// Whether the soak kills Lunfa while Bob's texts come in (see its kill rounds).
const KILL_WHILE_RECEIVING: bool = true;

/// The nightly soak: Alice and Bob write to each other for `soak_length()` while the
/// network misbehaves in turn: slow, dropping, dead for a few seconds, and Lunfa is
/// killed mid-send now and then, as the live runs of 27 and 28/12 did by hand. In the
/// end each text is in Bob's phone and in Alice's history exactly once, readable, none
/// left sending or failed (after a Retry), and no log names Alice or Bob. Not part of
/// `cargo xtask mock`: run by `cargo xtask soak`.
#[test]
#[ignore = "nightly soak, needs Node 22+ and the mock server: cargo xtask soak"]
fn soak_both_ways_through_bad_networks_and_kills() {
    let Pair {
        mut mock,
        ready,
        mut lunfa,
        account,
        to_bob,
        data,
        secrets,
    } = alice_and_bob();
    mock.call("auto_receipts", json!({"phone": "bob"}));
    let length = soak_length();
    let started = Instant::now();
    let first_kb = resident_kb(&lunfa);

    let mut ours: Vec<String> = Vec::new();
    let mut theirs: Vec<String> = Vec::new();
    let mut bob_at = now_ms();
    let mut logs: Vec<String> = Vec::new();
    let (mut kills, mut dead, mut retried) = (0, 0, 0);
    let mut round = 0_u32;
    while started.elapsed() < length {
        round += 1;
        let faults = match round % 3 {
            0 => json!({"delay_min_ms": 0, "delay_max_ms": 30, "drop_every": 0}),
            1 => json!({"delay_min_ms": 0, "delay_max_ms": 20, "drop_every": 5}),
            _ => json!({"delay_min_ms": 0, "delay_max_ms": 0, "drop_every": 0}),
        };
        mock.call("faults", faults);

        // Bob writes 5 while Alice writes 10. Not in a round that kills Lunfa until
        // envelopes are acked only once saved: today a kill can lose one Bob wrote
        // (libsignal-service acks each as it reads it).
        let killing = round.is_multiple_of(5);
        let bob_writes = if killing && !KILL_WHILE_RECEIVING {
            0
        } else {
            5
        };
        for n in 0..bob_writes {
            bob_at = (bob_at + 1).max(now_ms());
            let text = format!("de Bob {round}.{n}");
            mock.call(
                "send_text",
                json!({
                    "from": "bob", "to": "alice", "text": text, "timestamp": bob_at,
                    "wait": false,
                }),
            );
            theirs.push(text);
        }
        let mut pending: Vec<u64> = (0..10)
            .map(|n| {
                let text = format!("de Alice {round}.{n}");
                ours.push(text.clone());
                lunfa.submit(json!({
                    "type": "send_text", "account": account, "chat": to_bob, "text": text,
                }))
            })
            .collect();

        if killing {
            // Killed as soon as the first is out: the rest are queued or on the wire.
            lunfa.until(|e| e["type"] == "message_sent");
            lunfa.kill();
            kills += 1;
            logs.push(lunfa.log());
            let next_id = lunfa.next_id;
            drop(lunfa);
            lunfa = Lunfa::start(&ready, data.path(), std::slice::from_ref(&to_bob), next_id);
            retried += settle_and_retry(&mut lunfa, &account, &to_bob);
            continue;
        }
        // Each send ends: sent, or an error the person can retry.
        while !pending.is_empty() {
            let event = lunfa.next();
            if event["type"] == "message_sent" || event["type"] == "error" {
                pending.retain(|id| Some(*id) != event["request_id"].as_u64());
            }
        }
        if round.is_multiple_of(7) {
            // A dead network for 3 s, then back, and the app says so.
            mock.call(
                "faults",
                json!({"stall": true, "delay_max_ms": 0, "drop_every": 0}),
            );
            std::thread::sleep(Duration::from_secs(3));
            mock.call("faults", json!({"stall": false}));
            lunfa.submit(json!({"type": "reconnect"}));
            dead += 1;
        }
    }

    // Quiet again: everything still on its way arrives, and what failed is retried.
    mock.call(
        "faults",
        json!({"stall": false, "delay_min_ms": 0, "delay_max_ms": 0, "drop_every": 0}),
    );
    lunfa.submit(json!({"type": "reconnect"}));
    retried += settle_and_retry(&mut lunfa, &account, &to_bob);
    exactly_once(&ours, &bobs_texts(&mut mock));

    let mut all = ours.clone();
    all.extend(theirs.iter().cloned());
    let deadline = Instant::now() + STEP;
    let history = loop {
        let history = texts_in_all(&mut lunfa, &account, &to_bob);
        if theirs.iter().all(|t| history.iter().any(|(h, _)| h == t)) || Instant::now() > deadline {
            break history;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let kept: Vec<String> = history
        .iter()
        .map(|(text, _)| text.clone())
        .filter(|text| text != "hola")
        .collect();
    exactly_once(&all, &kept);
    let unsettled: Vec<&(String, Value)> = history
        .iter()
        .filter(|(_, status)| status == "sending" || status == "failed")
        .collect();
    assert!(
        unsettled.is_empty(),
        "left sending or failed after a Retry: {unsettled:?}"
    );
    for log in &logs {
        assert!(
            !secrets.iter().any(|s| log.contains(s.as_str())),
            "a killed Lunfa's log names Alice or Bob"
        );
    }
    no_one_is_named_in(&mut lunfa, &secrets);
    eprintln!(
        "soak: {round} rounds in {:?}: {} texts from Alice, {} from Bob, {kills} kills, \
         {dead} dead networks, {retried} retried; memory {first_kb:?} kB at the start, \
         {:?} kB at the end (since the last restart)",
        started.elapsed(),
        ours.len(),
        theirs.len(),
        resident_kb(&lunfa),
    );
    lunfa.stop();
}

/// Every message in Lunfa's history of `chat`, oldest first, a page at a time.
fn all_messages(lunfa: &mut Lunfa, account: &Value, chat: &ChatId) -> Vec<Value> {
    let mut all: Vec<Value> = Vec::new();
    loop {
        let mut load = json!({
            "type": "load_messages", "account": account, "chat": chat, "limit": 500,
        });
        if let Some(oldest) = all.first() {
            load["before"] = oldest["id"].clone();
        }
        let id = lunfa.submit(load);
        let page = lunfa.until(|e| e["type"] == "messages" && e["request_id"] == id);
        let mut older = page["messages"].as_array().unwrap().clone();
        if older.is_empty() {
            return all;
        }
        older.append(&mut all);
        all = older;
    }
}

/// Each text in all of Lunfa's history of `chat`, with its status.
fn texts_in_all(lunfa: &mut Lunfa, account: &Value, chat: &ChatId) -> Vec<(String, Value)> {
    all_messages(lunfa, account, chat)
        .iter()
        .map(|m| (m["text"].as_str().unwrap().to_owned(), m["status"].clone()))
        .collect()
}
