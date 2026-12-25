//! View-once media (#38): opening a photo once, in the viewer, from memory only.

use super::*;

pub(super) fn open_view_once(hub: &mut UiHub, message: String) {
    let (Some(account), Some(chat), Ok(id)) = (
        hub.account.clone(),
        hub.timeline.chat().cloned(),
        MessageId::try_from(message),
    ) else {
        return;
    };
    // Only an unopened photo from someone else: the core would consume a video it can't be
    // shown here, so the row tells those to open on the phone instead.
    let openable = hub.timeline.find(&id).is_some_and(|m| {
        m.extras.view_once
            && !m.extras.viewed
            && !m.from_me
            && m.attachments
                .first()
                .is_some_and(|a| crate::timeline::view_once_media(Some(a)) == "photo")
    });
    if !openable || hub.pending.values().any(|p| matches!(p, Pending::ViewOnce)) {
        return;
    }
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::ViewOnce);
    hub.submit(Command::OpenViewOnce {
        request_id,
        account,
        chat,
        message: id,
    });
}

/// Why it didn't open, for the error bar.
pub(super) fn failure_text(code: ErrorCode, message: &str) -> String {
    match code {
        ErrorCode::NotFound => String::from("That view-once message was already opened."),
        ErrorCode::TooLarge => {
            String::from("That view-once photo is too large to open here. It's still unopened.")
        }
        _ => format!("Couldn't open the view-once photo: {message}. It's still unopened."),
    }
}

impl UiHub {
    /// The core sent the photo, this once: show it until the viewer closes.
    pub(super) fn view_once_opened(
        &mut self,
        request_id: RequestId,
        content_type: &str,
        data: &str,
    ) {
        if !matches!(self.pending.remove(&request_id), Some(Pending::ViewOnce)) {
            return;
        }
        self.viewer = None;
        self.viewer_open = true;
        self.viewer_once = true;
        self.viewer_source = format!("data:{content_type};base64,{data}");
        self.viewer_preview = String::new();
        self.viewer_problem = String::new();
        self.viewer_width = 0;
        self.viewer_height = 0;
        self.viewer_color = String::new();
        self.viewer_changed();
    }
}
