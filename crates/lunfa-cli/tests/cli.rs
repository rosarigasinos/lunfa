//! Runs the real `lunfa-cli` binary, the way an agent or a script would.
//!
//! Every run gets its own empty data directory, so tests never touch the developer's real
//! data, and none of them reaches Signal's servers.

#![cfg(test)]

use std::io::Write;
use std::process::{Command, Output, Stdio};

struct Run {
    data: tempfile::TempDir,
}

impl Run {
    fn new() -> Self {
        Self {
            data: tempfile::tempdir().unwrap(),
        }
    }

    fn output(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lunfa-cli"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LUNFA_LOG", "off")
            .env("LUNFA_DATA_DIR", self.data.path())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let out = self.output(args, stdin);
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.output(args, "");
        assert!(!out.status.success(), "expected a failure");
        String::from_utf8(out.stderr).unwrap()
    }
}

fn run(args: &[&str], stdin: &str) -> String {
    Run::new().ok(args, stdin)
}

/// `out` with every `elapsed_ms` value replaced, since timings differ between runs.
fn without_timings(out: &str) -> String {
    const KEY: &str = "\"elapsed_ms\":";
    let mut rest = out;
    let mut result = String::with_capacity(out.len());
    while let Some(at) = rest.find(KEY) {
        let (head, tail) = rest.split_at(at + KEY.len());
        result.push_str(head);
        result.push_str("\"[ms]\"");
        rest = tail.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    result.push_str(rest);
    result
}

#[test]
fn info() {
    insta::assert_snapshot!(run(&["info", "--backend", "fake"], ""));
}

#[test]
fn info_on_presage_names_the_servers_and_marks_the_data_dir() {
    let r = Run::new();
    let out = r.ok(&["info", "--servers", "staging"], "");
    insta::assert_snapshot!(out);
    let marker = r.data.path().join("staging").join("lunfa-server");
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "staging\n");
    assert!(!r.data.path().join("production").exists());
}

#[test]
fn a_data_dir_for_the_other_server_is_refused() {
    let r = Run::new();
    r.ok(&["info", "--servers", "staging"], "");
    std::fs::rename(
        r.data.path().join("staging"),
        r.data.path().join("production"),
    )
    .unwrap();
    let err = r.fails(&["info", "--servers", "production"]);
    assert!(err.contains("never mixes"), "{err}");
}

#[test]
fn diagnose_reports_a_bad_data_dir_and_exits_non_zero() {
    // A data directory for the other server: the keyring checks don't run, so this never
    // touches the developer's keyring.
    let r = Run::new();
    r.ok(&["info", "--servers", "staging"], "");
    std::fs::rename(
        r.data.path().join("staging"),
        r.data.path().join("production"),
    )
    .unwrap();
    let out = r.output(&["--diagnose", "--servers", "production"], "");
    assert!(!out.status.success(), "expected a failure");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("FAIL  data directory"), "{stdout}");
    assert!(stdout.contains("never mixes"), "{stdout}");
    assert!(!stdout.contains("keyring"), "{stdout}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("1 check(s) failed"), "{stderr}");
}

#[test]
fn diagnose_is_not_a_command_s_option() {
    let err = Run::new().fails(&["--diagnose", "info"]);
    assert!(err.contains("cannot be used with"), "{err}");
}

#[test]
fn unknown_servers_are_refused() {
    let err = Run::new().fails(&["info", "--servers", "prod"]);
    assert!(err.contains("unknown server"), "{err}");
}

#[test]
fn linking_to_production_is_still_refused() {
    let r = Run::new();
    let err = r.fails(&["link", "--servers", "production", "--timeout", "5"]);
    assert!(
        err.contains("linking a real Signal account is off"),
        "{err}"
    );
}

#[test]
fn linking_with_history_needs_the_presage_backend() {
    for backend in ["fake", "demo"] {
        let err = Run::new().fails(&["link", "--history", "--backend", backend]);
        assert!(err.contains("--history needs the presage backend"), "{err}");
    }
}

#[test]
fn linking_to_production_with_history_is_still_refused() {
    let r = Run::new();
    let err = r.fails(&[
        "link",
        "--history",
        "--servers",
        "production",
        "--timeout",
        "5",
    ]);
    assert!(
        err.contains("linking a real Signal account is off"),
        "{err}"
    );
    assert!(!err.contains("history:"), "{err}");
}

#[test]
fn link_on_the_fake_prints_a_qr_code_and_the_url() {
    let out = run(&["link", "--backend", "fake"], "");
    assert!(out.contains(lunfa_core::FAKE_LINK_URL), "{out}");
    assert!(
        out.contains('█') || out.contains('▀'),
        "no QR code drawn: {out}"
    );
    assert!(out.trim_end().ends_with("linked: fake-1"), "{out}");
}

#[test]
fn commands_table() {
    insta::assert_snapshot!(run(&["commands"], ""));
}

#[test]
fn commands_json_examples_are_accepted_by_session() {
    let list: serde_json::Value = serde_json::from_str(&run(&["commands", "--json"], "")).unwrap();
    // cancel_link's example names a link that already ended (answered `not_found`): the
    // core's tests/linking.rs covers it. discard_voice_note's example names a recording
    // in a data folder the demo doesn't use (answered `invalid_command`): the core's
    // tests/voice_notes.rs covers it.
    let list: Vec<serde_json::Value> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["name"] != "cancel_link" && c["name"] != "discard_voice_note")
        .cloned()
        .collect();
    assert!(!list.is_empty());

    // Feed every example back through a session: each must be answered by its reply.
    // send_files reads real files: point its example at one that exists.
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("asado.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    let input: String = list
        .iter()
        .map(|c| {
            let mut example = c["example"].clone();
            if c["name"] == "send_files" {
                example["files"] = serde_json::json!([photo.display().to_string()]);
            }
            format!("{example}\n")
        })
        .collect();
    // The examples use the demo account and chats.
    let output = run(&["session", "--backend", "demo"], &input);
    let all: Vec<serde_json::Value> = output
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(all[0]["type"], "startup_state");
    // Answers carry a request id; progress (link_url) and pushed events (chat_updated,
    // message_updated, ...) do not, and may come in between.
    let events: Vec<&serde_json::Value> = std::iter::once(&all[0])
        .chain(all[1..].iter().filter(|e| !e["request_id"].is_null()))
        .collect();
    assert_eq!(
        events.len(),
        list.len() + 1,
        "startup event plus one answer each"
    );
    for (command, event) in list.iter().zip(events[1..].iter().copied()) {
        assert_eq!(
            event["type"], command["reply"],
            "{} -> {}",
            command["name"], event
        );
        assert_eq!(event["request_id"], command["example"]["request_id"]);
    }
}

#[test]
fn session_transcript() {
    let input = r#"{"type":"ping","request_id":1}
{"type":"get_info","request_id":2}

{"type":"list_accounts","request_id":3}
{"type":"fly","request_id":4}
not json
{"type":"ping","request_id":5,"extra":true}
{"type":"get_startup_state","request_id":6}
{"type":"link_device","request_id":7,"device_name":"Lunfa"}
{"type":"link_device","request_id":8,"device_name":""}
{"type":"link_device","request_id":9,"device_name":"Lunfa","timeout_secs":0}
{"type":"list_accounts","request_id":10}
{"type":"retry_startup","request_id":11}
{"type":"get_log","request_id":12,"limit":0}
"#;
    insta::assert_snapshot!(without_timings(&run(
        &["session", "--backend", "fake"],
        input
    )));
}

#[test]
fn demo_lists_chats_and_pages_messages() {
    let input = r#"{"type":"list_chats","request_id":1,"account":"demo-1"}
{"type":"load_messages","request_id":2,"account":"demo-1","chat":"chat-ana","limit":500}
{"type":"load_messages","request_id":3,"account":"demo-1","chat":"chat-x"}
{"type":"load_messages","request_id":4,"account":"demo-1","chat":"chat-ana","limit":0}
{"type":"send_text","request_id":5,"account":"demo-1","chat":"chat-ana","text":"   "}
"#;
    let out = run(&["session", "--backend", "demo"], input);
    let all: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // The demo's startup backlog may add to chat-ana before the commands run.
    let backlog = all
        .iter()
        .filter(|e| e["type"] == "message_added" && e["message"]["chat"] == "chat-ana")
        .count();
    let events: Vec<&serde_json::Value> =
        all.iter().filter(|e| !e["request_id"].is_null()).collect();
    assert_eq!(events[0]["chats"].as_array().unwrap().len(), 6);
    assert_eq!(
        events[1]["messages"].as_array().unwrap().len(),
        300 + backlog
    );
    assert_eq!(events[1]["has_more"], false);
    assert_eq!(events[2]["code"], "not_found");
    assert_eq!(events[3]["code"], "invalid_command");
    assert_eq!(events[4]["code"], "invalid_command");
}

#[test]
fn presage_chats_and_messages_need_a_linked_account() {
    let out = Run::new().ok(
        &["session", "--servers", "staging"],
        r#"{"type":"list_chats","request_id":1,"account":"acc-1"}
{"type":"load_messages","request_id":2,"account":"acc-1","chat":"note-to-self"}"#,
    );
    let all: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // With no account there is nothing to catch up with: show_cached_ui, then ready,
    // which may come between the answers.
    let states: Vec<&str> = all
        .iter()
        .filter(|e| e["type"] == "startup_state")
        .map(|e| e["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["show_cached_ui", "ready"], "{out}");
    let answers: Vec<&serde_json::Value> =
        all.iter().filter(|e| !e["request_id"].is_null()).collect();
    assert_eq!(answers.len(), 2, "{out}");
    for answer in answers {
        assert_eq!(answer["code"], "not_found", "{answer}");
        assert!(
            answer["message"].as_str().unwrap().contains("not linked"),
            "{answer}"
        );
    }
}

#[test]
fn session_with_no_input_still_reports_startup() {
    let out = without_timings(&run(&["session", "--backend", "fake"], ""));
    assert_eq!(
        out,
        "{\"type\":\"startup_state\",\"request_id\":null,\"state\":\"show_cached_ui\",\"account\":null,\"elapsed_ms\":\"[ms]\",\"failure\":null}\n\
         {\"type\":\"startup_state\",\"request_id\":null,\"state\":\"ready\",\"account\":null,\"elapsed_ms\":\"[ms]\",\"failure\":null}\n"
    );
}

#[test]
fn presage_refuses_every_send_until_a_chat_is_allowed() {
    // No network here: the guard answers before the backend is asked, and the backend
    // only says it cannot send yet.
    let input =
        r#"{"type":"send_text","request_id":1,"account":"acc-1","chat":"note-to-self","text":"x"}"#;
    let out = run(&["session"], input);
    assert!(out.contains(r#""code":"not_allowed""#), "{out}");
    let out = run(&["--allow-send", "note-to-self", "session"], input);
    assert!(!out.contains("not_allowed"), "{out}");
    assert!(out.contains(r#""request_id":1"#), "{out}");
}

#[test]
fn a_bad_allow_list_env_var_stops_the_cli_without_echoing_it() {
    let run = Run::new();
    let out = Command::new(env!("CARGO_BIN_EXE_lunfa-cli"))
        .args(["info"])
        .env("LUNFA_LOG", "off")
        .env("LUNFA_DATA_DIR", run.data.path())
        .env("LUNFA_SEND_ALLOW_LIST", "note-to-self,+31612345678")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("LUNFA_SEND_ALLOW_LIST"), "{err}");
    assert!(
        !err.contains("+316"),
        "never echo what looks like a number: {err}"
    );
}

#[test]
fn logs_never_contain_message_text() {
    // Everything Lunfa logs, at the most verbose level, while a message is sent and its
    // ticks and reply arrive: the marker word must not appear.
    const MARKER: &str = "zorzal7f3q";
    let run = Run::new();
    let input = format!(
        r#"{{"type":"send_text","request_id":1,"account":"demo-1","chat":"chat-ana","text":"{MARKER}"}}"#
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_lunfa-cli"))
        .args(["--backend", "demo", "session"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LUNFA_LOG", "trace")
        .env("LUNFA_DATA_DIR", run.data.path())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stdout.contains(MARKER),
        "the message itself must be sent: {stdout}"
    );
    assert!(stderr.contains("command"), "logging must be on: {stderr}");
    assert!(!stderr.contains(MARKER), "the logs hold the text: {stderr}");
}

#[test]
fn send_on_demo_prints_when_the_message_was_sent() {
    let out = run(
        &["--backend", "demo", "send", "--chat", "chat-ana", "hola"],
        "",
    );
    // Only the time: the message id names the recipient.
    let time = out
        .trim_end()
        .strip_prefix("sent: ")
        .unwrap_or_else(|| panic!("{out}"));
    assert!(time.parse::<u64>().is_ok(), "{out}");
}

#[test]
fn send_with_a_file_waits_for_the_upload() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("asado.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    let photo = photo.display().to_string();
    let out = run(
        &[
            "--backend",
            "demo",
            "send",
            "--chat",
            "chat-ana",
            "--file",
            &photo,
            "",
        ],
        "",
    );
    assert!(out.starts_with("sent: "), "{out}");
}

#[test]
fn the_send_subcommand_obeys_the_allow_list() {
    // No network here: the guard answers before the backend is asked, and the backend
    // only says the account is not linked.
    let run = Run::new();
    let err = run.fails(&["send", "--account", "acc-1", "--chat", "note-to-self", "x"]);
    assert!(err.contains("not on the send allow-list"), "{err}");
    assert!(err.contains("not_allowed"), "{err}");

    let err = run.fails(&[
        "--allow-send",
        "note-to-self",
        "send",
        "--account",
        "acc-1",
        "--chat",
        "note-to-self",
        "x",
    ]);
    assert!(err.contains("acc-1 is not linked"), "{err}");
}

#[test]
fn the_allow_list_env_var_lets_a_chat_through() {
    let run = Run::new();
    let out = Command::new(env!("CARGO_BIN_EXE_lunfa-cli"))
        .args(["send", "--account", "acc-1", "--chat", "note-to-self", "x"])
        .env("LUNFA_LOG", "off")
        .env("LUNFA_DATA_DIR", run.data.path())
        .env("LUNFA_SEND_ALLOW_LIST", "aci:x, note-to-self")
        .output()
        .unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("acc-1 is not linked"), "{err}");
}

#[test]
fn receive_needs_a_linked_account() {
    let err = Run::new().fails(&["receive", "--seconds", "1"]);
    assert!(err.contains("no account is linked"), "{err}");
}

#[test]
fn receive_stops_after_the_given_seconds() {
    let started = std::time::Instant::now();
    run(&["--backend", "demo", "receive", "--seconds", "1"], "");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn import_reads_the_recovery_key_from_stdin_and_waits_for_the_end() {
    let key = "0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000\n";
    let out = run(
        &[
            "--backend",
            "demo",
            "import",
            "--backup",
            lunfa_core::backup::DEMO_BACKUP_PATH,
        ],
        key,
    );
    assert_eq!(
        out,
        "importing: signal-backup-2026-12-20-10-00-00\ncopied: 119 photos and files (1 left in the backup folder)\nimported: 0 chats, 0 messages (0 left out: disappearing, view-once and the like)\n"
    );
    let out = run(
        &[
            "--backend",
            "demo",
            "import",
            "--media-in-folder",
            "--backup",
            lunfa_core::backup::DEMO_BACKUP_PATH,
        ],
        key,
    );
    assert!(!out.contains("copied"), "{out}");
    let out = Run::new().output(
        &[
            "--backend",
            "demo",
            "import",
            "--backup",
            lunfa_core::backup::DEMO_BACKUP_PATH,
        ],
        "not-a-key\n",
    );
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("64 letters and digits"), "{err}");
    assert!(!err.contains("not-a-key"), "{err}");
}

#[test]
fn backup_waits_until_the_backup_is_made() {
    let out = run(
        &[
            "--backend",
            "demo",
            "backup",
            "--to",
            lunfa_core::backup::DEMO_BACKUP_TARGET,
        ],
        "",
    );
    assert!(
        out.starts_with("made: /demo/Backups/SignalBackups/signal-backup-2026-12-20-10-00-00\n  "),
        "{out}"
    );
    assert!(
        out.contains(" chats, ") && out.contains(" messages ("),
        "{out}"
    );
    let out = Run::new().output(&["--backend", "demo", "backup", "--to", "/elsewhere"], "");
    assert!(!out.status.success());
}

#[test]
fn video_prints_the_demo_clip_s_loopback_url() {
    let out = run(
        &[
            "--backend",
            "demo",
            "video",
            "--chat",
            "chat-sofia",
            "--message",
            "chat-sofia-0006",
            "--attachment",
            "sofia-video",
            "--seconds",
            "1",
        ],
        "",
    );
    let fields: Vec<&str> = out.trim_end().split('\t').collect();
    assert_eq!(fields.len(), 3, "{out}");
    assert!(fields[0].starts_with("http://127.0.0.1:"), "{out}");
    assert_eq!(fields[1], "video/mp4");
    assert!(fields[2].parse::<u64>().unwrap() > 0);
}

/// `session --concurrent` hands every line over at once and answers each, in any
/// order, then stops once stdin ends: the way the VM tests overlap commands.
#[test]
fn a_concurrent_session_answers_every_command() {
    let input = r#"{"type":"list_chats","request_id":1,"account":"demo-1"}
not a command
{"type":"load_messages","request_id":2,"account":"demo-1","chat":"chat-ana","limit":5}
{"type":"load_messages","request_id":3,"account":"demo-1","chat":"chat-x"}
"#;
    let out = run(&["session", "--backend", "demo", "--concurrent"], input);
    let answered: Vec<(serde_json::Value, String)> = out
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e["type"] != "startup_state")
        .filter(|e| !e["request_id"].is_null() || e["code"] == "invalid_command")
        .map(|e| {
            (
                e["request_id"].clone(),
                e["type"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let mut ids: Vec<String> = answered.iter().map(|(id, _)| id.to_string()).collect();
    ids.sort();
    assert_eq!(ids, ["1", "2", "3", "null"], "{out}");
    assert!(answered.contains(&(serde_json::json!(2), "messages".to_owned())));
}
