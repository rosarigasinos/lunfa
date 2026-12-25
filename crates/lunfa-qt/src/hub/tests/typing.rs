//! Typing indicators (#37): what we tell the chat, and who types to us.

use super::*;
use crate::hub::typing::typing_line;

fn typing_requests(rig: &Rig) -> usize {
    rig.hub
        .pending
        .values()
        .filter(|p| matches!(p, Pending::Typing))
        .count()
}

#[test]
fn the_line_names_who_types_in_a_group_and_not_in_a_one_to_one_chat() {
    let p = |name: &str| (name.to_lowercase(), Some(name.to_owned()));
    assert_eq!(typing_line(Some(ChatKind::Group), &[]), "");
    assert_eq!(typing_line(Some(ChatKind::Direct), &[p("Ana")]), "typing…");
    assert_eq!(
        typing_line(Some(ChatKind::Group), &[p("Ana")]),
        "Ana is typing…"
    );
    assert_eq!(
        typing_line(Some(ChatKind::Group), &[p("Ana"), p("Lucía")]),
        "Ana and Lucía are typing…"
    );
    assert_eq!(
        typing_line(Some(ChatKind::Group), &[p("Ana"), p("Lucía"), p("Martín")]),
        "3 people are typing…"
    );
    assert_eq!(
        typing_line(Some(ChatKind::Group), &[(String::from("x"), None)]),
        "Someone is typing…"
    );
}

#[test]
fn typing_tells_the_chat_once_and_an_empty_field_says_stopped() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig.hub.set_draft(String::from("h"), 1);
    assert_eq!(typing_requests(&rig), 1, "the first key says typing");
    rig.hub.set_draft(String::from("ho"), 2);
    rig.hub.set_draft(String::from("hol"), 3);
    assert_eq!(typing_requests(&rig), 1, "not again on every key");
    rig.settle();
    assert_eq!(typing_requests(&rig), 0, "answered");
    assert!(rig.hub.typing_to.is_some());
    rig.hub.set_draft(String::new(), 0);
    assert!(rig.hub.typing_to.is_none());
    assert_eq!(typing_requests(&rig), 1, "an empty field says stopped");
    rig.settle();
    rig.finish();
}

#[test]
fn another_chat_or_a_lost_focus_says_stopped_and_a_send_needs_nothing() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-ana"));
    rig.settle();
    rig.hub.set_draft(String::from("hola"), 4);
    rig.settle();
    rig.hub.open_chat(String::from("chat-sofia"));
    assert!(rig.hub.typing_to.is_none());
    assert_eq!(typing_requests(&rig), 1, "stopped, to Ana");
    rig.settle();
    // Opening a chat with a saved draft is not typing.
    rig.hub.open_chat(String::from("chat-ana"));
    rig.hub.set_draft(String::from("hola"), 4);
    assert!(rig.hub.typing_to.is_none());
    rig.hub.set_draft(String::from("hola!"), 5);
    assert!(rig.hub.typing_to.is_some());
    rig.settle();
    rig.hub.set_viewing(false);
    assert!(rig.hub.typing_to.is_none(), "the window lost focus");
    rig.settle();
    rig.hub.set_draft(String::from("hola!!"), 6);
    rig.settle();
    assert!(rig.hub.send_text(String::from("hola!!")));
    assert!(rig.hub.typing_to.is_none());
    assert_eq!(typing_requests(&rig), 0, "the send itself ends typing");
    rig.settle();
    rig.finish();
}

#[test]
fn who_types_shows_in_the_header_and_the_chat_list_until_they_stop() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("group-asado"));
    rig.settle();
    let account = rig.hub.account.clone().expect("an account");
    let asado = ChatId::try_from("group-asado").unwrap();
    let ana = ChatId::try_from("chat-ana").unwrap();
    let typing = |rig: &mut Rig, chat: &ChatId, who: &str, on: bool| {
        rig.hub.apply_events(vec![Event::Typing {
            account: account.clone(),
            chat: chat.clone(),
            person: who.to_lowercase(),
            name: Some(who.to_owned()),
            typing: on,
        }]);
    };
    typing(&mut rig, &asado, "Lucía", true);
    assert_eq!(rig.hub.current_chat_typing, "Lucía is typing…");
    assert_eq!(rig.row("group-asado").typing, "Lucía is typing…");
    typing(&mut rig, &asado, "Ana", true);
    assert_eq!(rig.hub.current_chat_typing, "Lucía and Ana are typing…");
    typing(&mut rig, &ana, "Ana", true);
    assert_eq!(rig.row("chat-ana").typing, "typing…");
    assert_eq!(
        rig.hub.current_chat_typing, "Lucía and Ana are typing…",
        "another chat"
    );
    typing(&mut rig, &asado, "Lucía", false);
    typing(&mut rig, &asado, "Ana", false);
    assert_eq!(rig.hub.current_chat_typing, "");
    assert_eq!(rig.row("group-asado").typing, "");
    rig.hub.open_chat(String::from("chat-ana"));
    assert_eq!(rig.hub.current_chat_typing, "typing…", "shown on opening");
    rig.settle();
    rig.finish();
}

#[test]
fn the_live_demo_types_before_it_replies() {
    let mut rig = rig(FakeBackend::demo, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.open_chat(String::from("chat-martin"));
    rig.settle();
    assert!(rig.hub.send_text(String::from("¿venís?")));
    // Wait for each state rather than for fixed times: a slow runner stretches the demo's
    // timers.
    assert!(
        rig.pump_until(Duration::from_secs(20), |hub| hub.current_chat_typing
            == "typing…"),
        "Martín starts typing"
    );
    assert!(
        rig.pump_until(Duration::from_secs(20), |hub| hub
            .current_chat_typing
            .is_empty()),
        "the reply ended it"
    );
    rig.settle();
    rig.finish();
}
