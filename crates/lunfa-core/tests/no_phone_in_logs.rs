//! No log call in Lunfa's own crates names a phone number (QA, #305). The redacting
//! writer ([`lunfa_core::logging::redact`]) catches numbers with a `+`; one without it
//! can't be told from a timestamp, so Lunfa must never log one in the first place.

#![cfg(test)]

use std::path::{Path, PathBuf};

const MACROS: [&str; 5] = ["trace!(", "debug!(", "info!(", "warn!(", "error!("];
/// Words that, outside a string literal, mean a phone number is being logged.
const PHONE_WORDS: [&str; 3] = ["phone", "e164", "msisdn"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// `code` without its string literals (escapes kept simple: `\"` stays inside).
fn without_strings(code: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for c in code.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// Where the macro call `call` starts ends: at the `)` that closes its first `(`,
/// string literals skipped.
fn call_end(call: &str) -> usize {
    let mut depth = 0_u32;
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in call.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    call.len()
}

/// Each log macro call in `text`, from its name to its closing `)`.
fn log_calls(text: &str) -> Vec<String> {
    let mut calls = Vec::new();
    for (at, _) in text.match_indices('!') {
        let head = text.get(..at).unwrap_or_default();
        let start = head
            .rfind(|c: char| !c.is_alphanumeric() && c != '_')
            .map_or(0, |i| i + 1);
        let call = text.get(start..).unwrap_or_default();
        if !MACROS.iter().any(|name| call.starts_with(name)) {
            continue;
        }
        calls.push(call.get(..call_end(call)).unwrap_or(call).to_owned());
    }
    calls
}

#[test]
fn no_log_call_names_a_phone_number() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for name in ["lunfa-core", "lunfa-presage", "lunfa-cli", "lunfa-qt"] {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    assert!(files.len() > 20, "found the sources");
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for call in log_calls(&text) {
            let code = without_strings(&call).to_lowercase();
            if PHONE_WORDS.iter().any(|word| code.contains(word)) {
                found.push(format!("{}: {}", file.display(), call.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "log calls that name a phone number:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_check_finds_a_logged_number() {
    let calls = log_calls(r#"tracing::info!(phone = %contact.phone_number, "saved");"#);
    assert_eq!(calls.len(), 1);
    assert!(without_strings(&calls[0]).contains("phone"));
    let calls = log_calls(r#"tracing::info!("the phone linked");"#);
    assert!(!without_strings(&calls[0]).contains("phone"));
}
