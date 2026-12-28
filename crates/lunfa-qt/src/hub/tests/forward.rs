//! Forwarding a message (hub/forward.rs).

use super::*;

fn targets(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.forward_targets).unwrap()
}

/// Chat Ana open, the forward dialog open on its newest message that can go.
fn forwarding() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    let keys: Vec<String> = rig
        .models
        .messages
        .borrow()
        .iter()
        .map(|m| m.key.clone())
        .collect();
    let key = keys
        .into_iter()
        .find(|k| {
            rig.hub
                .message_actions(k.clone())
                .contains("\"forward\":true")
        })
        .expect("a message that can be forwarded");
    assert!(rig.hub.open_forward(key));
    rig
}

#[test]
fn forward_offers_the_chats_you_can_write_in() {
    let mut rig = forwarding();
    assert_eq!(rig.hub.forward_state, "picking");
    assert_ne!(rig.hub.forward_preview, "");
    let rows = targets(&rig);
    assert!(rows.len() >= 2, "{rows:?}");
    for row in &rows {
        let id = ChatId::try_from(row["chat"].as_str().unwrap().to_owned()).unwrap();
        let chat = rig.hub.chats.get(&id).unwrap();
        assert!(!chat.request && !chat.blocked && !chat.local_only && chat.send_blocked.is_none());
    }
    rig.hub.close_forward();
    assert_eq!(rig.hub.forward_state, "");
    assert_eq!(rig.hub.forward_targets, "[]");
    rig.finish();
}

#[test]
fn picking_counts_and_stays_in_place() {
    let mut rig = forwarding();
    let first = targets(&rig)[1]["chat"].as_str().unwrap().to_owned();
    assert!(rig.hub.toggle_forward_target(first.clone()));
    assert_eq!(rig.hub.forward_picked, 1);
    let rows = targets(&rig);
    assert_eq!(rows[1]["chat"], first.as_str(), "the row doesn't move");
    assert_eq!(rows[1]["picked"], true);
    assert!(rig.hub.toggle_forward_target(first));
    assert_eq!(rig.hub.forward_picked, 0);
    rig.finish();
}

#[test]
fn five_chats_at_most() {
    let mut rig = forwarding();
    rig.hub.forward.picked = (0..5)
        .map(|n| ChatId::try_from(format!("chat-x{n}")).unwrap())
        .collect();
    let next = targets(&rig)[0]["chat"].as_str().unwrap().to_owned();
    assert!(!rig.hub.toggle_forward_target(next), "Signal's cap is five");
    rig.finish();
}

#[test]
fn the_filter_narrows_by_name() {
    let mut rig = forwarding();
    let all = targets(&rig).len();
    let name = targets(&rig)[0]["title"].as_str().unwrap().to_owned();
    let word: String = name.chars().take(3).collect();
    rig.hub.filter_forward(word.to_lowercase());
    let some = targets(&rig);
    assert!(!some.is_empty() && some.len() <= all);
    assert!(some.iter().all(|r| {
        crate::chats::fold(r["title"].as_str().unwrap()).contains(&crate::chats::fold(&word))
    }));
    rig.hub.filter_forward(String::from("zzzz nobody"));
    assert_eq!(targets(&rig).len(), 0);
    rig.finish();
}

#[test]
fn a_message_that_cannot_go_opens_nothing() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    assert!(!rig.hub.open_forward(String::from("no-such-message")));
    assert_eq!(rig.hub.forward_state, "");
    rig.finish();
}

#[test]
fn send_forwards_to_each_chat_picked_with_the_comment() {
    let mut rig = forwarding();
    let preview = rig.hub.forward_preview.clone();
    let to = targets(&rig)
        .iter()
        .map(|r| r["chat"].as_str().unwrap().to_owned())
        .find(|c| c != "chat-ana")
        .unwrap();
    assert!(rig.hub.toggle_forward_target(to.clone()));
    rig.hub.send_forward(String::from("  mirá esto "));
    assert_eq!(rig.hub.forward_state, "sending");
    rig.settle();
    assert_eq!(rig.hub.forward_state, "", "all went: closed");
    assert_eq!(rig.hub.last_error, "");
    rig.hub.open_chat(to);
    rig.settle();
    let texts: Vec<String> = rig
        .models
        .messages
        .borrow()
        .iter()
        .take(2)
        .map(|m| m.text.clone())
        .collect();
    assert_eq!(texts[0], "mirá esto", "the comment goes after");
    assert!(
        texts[1].contains(preview.as_str()) || preview.is_empty(),
        "{texts:?}"
    );
    rig.finish();
}

#[test]
fn chats_it_missed_stay_picked_and_the_dialog_says_why() {
    let mut rig = forwarding();
    let rows = targets(&rig);
    let (a, b) = (
        rows[0]["chat"].as_str().unwrap().to_owned(),
        rows[1]["chat"].as_str().unwrap().to_owned(),
    );
    rig.hub.toggle_forward_target(a.clone());
    rig.hub.toggle_forward_target(b.clone());
    rig.hub.send_forward(String::new());
    let request = rig.hub.forward.sending.unwrap();
    rig.hub.pending.remove(&request);
    rig.hub.pending.insert(request, Pending::Forward);
    let (account, chat, message) = rig.hub.forward.source.clone().unwrap();
    rig.hub.apply_events(vec![Event::Forwarded {
        request_id: request,
        account,
        chat,
        message,
        sent: Vec::new(),
        failed: vec![lunfa_core::chat::ForwardFailed {
            chat: ChatId::try_from(b.clone()).unwrap(),
            code: ErrorCode::Backend,
            message: "no network".into(),
        }],
    }]);
    assert_eq!(rig.hub.forward_state, "failed");
    assert_eq!(rig.hub.forward_picked, 1, "only the one it missed");
    assert!(
        rig.hub.forward_problem.contains("no network"),
        "{}",
        rig.hub.forward_problem
    );
    rig.settle();
    rig.finish();
}

#[test]
fn another_account_closes_the_dialog() {
    let mut rig = forwarding();
    rig.hub.use_account(None);
    assert_eq!(
        rig.hub.forward_state, "",
        "its chats were the other account's"
    );
    assert_eq!(rig.hub.forward_preview, "");
    rig.settle();
    rig.finish();
}

#[test]
fn a_forward_into_the_open_chat_shows_once() {
    let mut rig = forwarding();
    if !targets(&rig).iter().any(|r| r["chat"] == "chat-ana") {
        rig.finish();
        return;
    }
    let before = rig.models.messages.borrow().len();
    assert!(rig.hub.toggle_forward_target(String::from("chat-ana")));
    rig.hub.send_forward(String::new());
    rig.settle();
    assert_eq!(rig.hub.forward_state, "", "all went: closed");
    let rows = rig.models.messages.borrow().clone();
    assert_eq!(rows.len(), before + 1, "one new row, not two");
    let mut keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), rows.len(), "no row twice");
    rig.finish();
}

#[test]
fn a_comment_that_did_not_go_is_said_once_the_forward_went() {
    let mut rig = forwarding();
    let to = targets(&rig)[0]["chat"].as_str().unwrap().to_owned();
    rig.hub.toggle_forward_target(to.clone());
    rig.hub.send_forward(String::from("mirá"));
    let request = rig.hub.forward.sending.unwrap();
    let (account, chat, message) = rig.hub.forward.source.clone().unwrap();
    rig.hub.apply_events(vec![Event::Forwarded {
        request_id: request,
        account,
        chat,
        message: message.clone(),
        sent: vec![lunfa_core::chat::ForwardSent {
            chat: ChatId::try_from(to).unwrap(),
            message,
            comment: None,
            comment_failed: Some(lunfa_core::chat::CommentFailed {
                code: ErrorCode::Backend,
                message: "no network".into(),
            }),
        }],
        failed: Vec::new(),
    }]);
    assert_eq!(rig.hub.forward_state, "", "the forward went: closed");
    assert!(
        rig.hub
            .last_error
            .contains("the comment didn't go: no network"),
        "{}",
        rig.hub.last_error
    );
    rig.settle();
    rig.finish();
}
