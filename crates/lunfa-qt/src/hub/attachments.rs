//! Attachments (#33): thumbnails in the timeline, the picture viewer, and Save as….

use super::*;
use lunfa_core::AttachmentSummary;

/// What a picture's tile or the viewer says when its bytes could not be loaded.
pub(super) fn attachment_problem_text(code: ErrorCode) -> String {
    match code {
        ErrorCode::TooLarge => "Too large to show here",
        ErrorCode::Unsupported => "Can't show this here yet",
        ErrorCode::NotFound => NOT_FOUND,
        _ => "Couldn't load",
    }
    .to_owned()
}

/// What `not_found` says: the CDN no longer has it, or it never came.
const NOT_FOUND: &str = "No longer available";

/// What a picture of ours that is still on its way says instead of "No longer
/// available": the core has no bytes to show until it is sent, and none at all once a
/// send that held it failed (the file has to be picked again). Worked out from the
/// message as it is when the tile asks, never kept: the answer can come while its chat
/// isn't open, and the send moves on after it.
const WAITING_TO_SEND: &str = "Waiting to send";
const ATTACH_AGAIN: &str = "Not sent. Attach it again.";

fn send_problem(message: &Message) -> Option<&'static str> {
    if !message.from_me {
        return None;
    }
    match message.status {
        Some(MessageStatus::Sending) => Some(WAITING_TO_SEND),
        Some(MessageStatus::Failed) => Some(ATTACH_AGAIN),
        _ => None,
    }
}

pub(super) fn attachment_thumbnail(hub: &mut UiHub, message: String, attachment: String) -> String {
    let Some(key) = hub.picture_key(&message, &attachment) else {
        return String::new();
    };
    if let Some(url) = hub.thumbnails.get(&key) {
        return url.to_owned();
    }
    if !hub.attachment_problems.contains_key(&key) {
        hub.request_attachment(key, AttachmentVariant::Thumbnail);
    }
    String::new()
}

pub(super) fn attachment_problem(hub: &mut UiHub, message: String, attachment: String) -> String {
    hub.picture_key(&message, &attachment)
        .and_then(|key| {
            let kept = hub.attachment_problems.get(&key)?;
            Some(hub.shown_problem(&key, kept))
        })
        .unwrap_or_default()
}

pub(super) fn retry_attachment(hub: &mut UiHub, message: String, attachment: String) {
    if let Some(key) = hub.picture_key(&message, &attachment) {
        hub.attachment_problems.remove(&key);
        hub.request_attachment(key, AttachmentVariant::Thumbnail);
    }
}

pub(super) fn open_picture(hub: &mut UiHub, message: String, attachment: String) {
    let Some(key) = hub.picture_key(&message, &attachment) else {
        return;
    };
    let summary = hub
        .timeline
        .find(&key.1)
        .and_then(|m| m.attachments.iter().find(|a| a.id == key.2).cloned());
    let (width, height, color) = summary.map_or((0, 0, String::new()), |a| {
        let size = |v: Option<u32>| v.and_then(|v| i32::try_from(v).ok()).unwrap_or(0);
        (
            size(a.width),
            size(a.height),
            a.blurhash
                .as_deref()
                .and_then(crate::attachments::blurhash_color)
                .unwrap_or_default(),
        )
    });
    hub.viewer_open = true;
    hub.viewer_source = String::new();
    hub.viewer_preview = hub
        .thumbnails
        .get(&key)
        .map(str::to_owned)
        .unwrap_or_default();
    hub.viewer_problem = String::new();
    hub.viewer_width = width;
    hub.viewer_height = height;
    hub.viewer_color = color;
    hub.viewer = Some(key.clone());
    hub.viewer_changed();
    hub.request_attachment(key, AttachmentVariant::Full);
}

pub(super) fn close_viewer(hub: &mut UiHub) {
    if hub.viewer.is_none() && !hub.viewer_open {
        return;
    }
    hub.viewer = None;
    hub.viewer_open = false;
    hub.viewer_source = String::new();
    hub.viewer_preview = String::new();
    hub.viewer_problem = String::new();
    hub.viewer_width = 0;
    hub.viewer_height = 0;
    hub.viewer_color = String::new();
    hub.viewer_once = false;
    hub.viewer_changed();
}

pub(super) fn attachment_save_name(hub: &mut UiHub, message: String, attachment: String) -> String {
    hub.attachment_summary(&message, &attachment)
        .map(|(_, a)| crate::save::save_name(&a))
        .unwrap_or_default()
}

pub(super) fn viewer_keys(hub: &mut UiHub) -> Vec<String> {
    hub.viewer
        .as_ref()
        .map(|(_, m, a)| vec![m.as_str().to_owned(), a.as_str().to_owned()])
        .unwrap_or_default()
}

pub(super) fn save_attachment(
    hub: &mut UiHub,
    message: String,
    attachment: String,
    file_url: String,
) {
    let Some((chat, summary)) = hub.attachment_summary(&message, &attachment) else {
        return;
    };
    let name = crate::save::save_name(&summary);
    if !crate::save::fits(&summary) {
        hub.report_error(
            None,
            format!(
                "Can't save {name} yet: it is {}, and Lunfa saves files of up to 16 MB for now.",
                crate::attachments::size_text(summary.size_bytes)
            ),
        );
        return;
    }
    let Some(path) = crate::save::path_from_file_url(&file_url) else {
        hub.report_error(None, format!("Can't save {name} there: not a local file."));
        return;
    };
    let (Some(account), Ok(message)) = (hub.account.clone(), MessageId::try_from(message)) else {
        return;
    };
    let name = path
        .file_name()
        .map_or(name, |n| n.to_string_lossy().into_owned());
    let request_id = hub.request_id();
    hub.pending.insert(request_id, Pending::Save { path, name });
    hub.submit(Command::LoadAttachment {
        request_id,
        account,
        chat,
        message,
        attachment: summary.id,
        variant: AttachmentVariant::Full,
    });
}

impl UiHub {
    /// An attachment of a loaded message of the open chat, with its chat.
    pub(super) fn attachment_summary(
        &self,
        message: &str,
        attachment: &str,
    ) -> Option<(ChatId, AttachmentSummary)> {
        let message = MessageId::try_from(message).ok()?;
        let attachment = AttachmentId::try_from(attachment).ok()?;
        let found = self.timeline.find(&message)?;
        let summary = found.attachments.iter().find(|a| a.id == attachment)?;
        Some((found.chat.clone(), summary.clone()))
    }

    /// Writes a saved attachment's bytes where the person chose (save.rs does the
    /// writing: no other hub code touches files).
    pub(super) fn write_saved(
        &mut self,
        request_id: RequestId,
        path: &std::path::Path,
        name: &str,
        data: &str,
    ) {
        match crate::save::write_file(path, data) {
            Ok(()) => self.notice(format!("Saved {name}")),
            Err(problem) => {
                self.report_error(Some(request_id), format!("Couldn't save {name}{problem}"))
            }
        }
    }

    /// The key of a picture in the open chat, or `None` if `message` is not loaded,
    /// has no such attachment, or it is not a picture the window draws.
    pub(super) fn picture_key(&self, message: &str, attachment: &str) -> Option<ThumbnailKey> {
        let message = MessageId::try_from(message).ok()?;
        let attachment = AttachmentId::try_from(attachment).ok()?;
        let found = self.timeline.find(&message)?;
        let summary = found.attachments.iter().find(|a| a.id == attachment)?;
        crate::attachments::is_picture(summary).then(|| (found.chat.clone(), message, attachment))
    }

    /// Asks the core for an attachment's bytes, unless that request is already out.
    pub(super) fn request_attachment(&mut self, key: ThumbnailKey, variant: AttachmentVariant) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let asked = self.pending.values().any(|p| {
            matches!(p, Pending::Attachment { key: k, variant: v } if k == &key && *v == variant)
        });
        if asked {
            return;
        }
        let request_id = self.request_id();
        let (chat, message, attachment) = key.clone();
        self.pending
            .insert(request_id, Pending::Attachment { key, variant });
        self.submit(Command::LoadAttachment {
            request_id,
            account,
            chat,
            message,
            attachment,
            variant,
        });
    }

    /// An attachment's bytes arrived: `url` is `None` if they are not a picture the
    /// window draws.
    pub(super) fn attachment_arrived(
        &mut self,
        key: ThumbnailKey,
        variant: AttachmentVariant,
        url: Option<String>,
    ) {
        let Some(url) = url else {
            self.attachment_failed(key, variant, String::from("Can't show this picture type"));
            return;
        };
        match variant {
            AttachmentVariant::Thumbnail => {
                self.attachment_problems.remove(&key);
                self.thumbnails.insert(key.clone(), url.clone());
                if self.viewer.as_ref() == Some(&key) && self.viewer_preview.is_empty() {
                    self.viewer_preview = url.clone();
                    self.viewer_changed();
                }
                let (_, message, attachment) = key;
                self.attachment_loaded(
                    message.as_str().to_owned(),
                    attachment.as_str().to_owned(),
                    url,
                    String::new(),
                );
            }
            AttachmentVariant::Full => {
                if self.viewer.as_ref() == Some(&key) {
                    self.viewer_source = url;
                    self.viewer_problem = String::new();
                    self.viewer_changed();
                }
            }
        }
    }

    /// What the tile of picture `key` says for the kept `problem`: ours still on its way,
    /// or failed, waits or must be attached again rather than being gone.
    fn shown_problem(&self, key: &ThumbnailKey, problem: &str) -> String {
        match self.timeline.find(&key.1).and_then(send_problem) {
            Some(ours) if problem == NOT_FOUND => ours.to_owned(),
            _ => problem.to_owned(),
        }
    }

    /// Our message's send moved on: its pictures that had nothing to show say so again,
    /// or load now that it went.
    pub(super) fn attachments_send_changed(&mut self, message: &Message) {
        if !message.from_me {
            return;
        }
        let went = send_problem(message).is_none();
        for attachment in &message.attachments {
            let key = (
                message.chat.clone(),
                message.id.clone(),
                attachment.id.clone(),
            );
            if self.attachment_problems.get(&key).map(String::as_str) != Some(NOT_FOUND) {
                continue;
            }
            if went {
                self.attachment_problems.remove(&key);
                self.request_attachment(key, AttachmentVariant::Thumbnail);
            } else {
                self.attachment_failed(key, AttachmentVariant::Thumbnail, NOT_FOUND.to_owned());
            }
        }
    }

    pub(super) fn attachment_failed(
        &mut self,
        key: ThumbnailKey,
        variant: AttachmentVariant,
        problem: String,
    ) {
        match variant {
            AttachmentVariant::Thumbnail => {
                let shown = self.shown_problem(&key, &problem);
                self.attachment_problems.insert(key.clone(), problem);
                let problem = shown;
                let (_, message, attachment) = key;
                self.attachment_loaded(
                    message.as_str().to_owned(),
                    attachment.as_str().to_owned(),
                    String::new(),
                    problem,
                );
            }
            AttachmentVariant::Full => {
                if self.viewer.as_ref() == Some(&key) {
                    self.viewer_problem = self.shown_problem(&key, &problem);
                    self.viewer_changed();
                }
            }
        }
    }
}
