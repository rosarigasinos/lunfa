//! Disappearing messages (#38): the open chat's timer, its menu, and changing it.

use lunfa_core::CHAT_TIMER_MAX_S;

use super::*;
use crate::format::{TIMER_CHOICES, timer_words};

pub(super) fn set_chat_timer(hub: &mut UiHub, seconds: i32) {
    let (Some(account), Some(chat)) = (hub.account.clone(), hub.timeline.chat().cloned()) else {
        return;
    };
    let seconds = u32::try_from(seconds)
        .ok()
        .filter(|s| (1..=CHAT_TIMER_MAX_S).contains(s));
    if seconds
        == u32::try_from(hub.current_chat_timer)
            .ok()
            .filter(|s| *s > 0)
    {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::ChatTimer);
    hub.submit(Command::SetChatTimer {
        request_id,
        account,
        chat,
        seconds,
    });
}

pub(super) fn timer_choices() -> String {
    let mut choices = vec![serde_json::json!({"seconds": 0, "label": "Off"})];
    choices.extend(
        TIMER_CHOICES
            .iter()
            .map(|s| serde_json::json!({"seconds": s, "label": timer_words(*s)})),
    );
    serde_json::Value::Array(choices).to_string()
}

/// Why the timer didn't change, for the error bar.
pub(super) fn timer_failure_text(code: ErrorCode, message: &str) -> String {
    match code {
        ErrorCode::Unsupported => {
            String::from("Lunfa can't change disappearing messages in this chat yet.")
        }
        // Only a group's admins may change its timer (#255).
        ErrorCode::NotAllowed if message.contains("admins") => {
            String::from("Only the group's admins can change disappearing messages.")
        }
        ErrorCode::NotAllowed => {
            String::from("Accept the message request before changing disappearing messages.")
        }
        _ => format!("Couldn't change disappearing messages: {message}"),
    }
}
