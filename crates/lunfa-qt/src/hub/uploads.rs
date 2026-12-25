//! Upload progress of the files we send (#35). The core pushes `UploadProgress` at most
//! every 250 ms while a message with files is sending, the last one with everything
//! sent, then the message's own update. The bubble draws a ring over a picture and a bar
//! under a file.

use std::collections::HashMap;

use super::*;

/// How far each uploading message is, 0..1, by account and message.
#[derive(Debug, Default)]
pub(crate) struct Uploads(HashMap<(AccountId, MessageId), f64>);

impl UiHub {
    /// `sent` of `total` bytes of `message`'s files are out. The total can grow a little
    /// as each file starts (a file counts its plain size until then), so the fraction is
    /// clamped and never goes back.
    pub(super) fn upload_progressed(
        &mut self,
        account: &AccountId,
        message: &MessageId,
        sent: u64,
        total: u64,
    ) {
        let fraction = if total == 0 {
            0.0
        } else {
            // u64 to f64 loses nothing that matters for a progress ring.
            #[allow(clippy::cast_precision_loss, clippy::as_conversions)]
            let f = sent as f64 / total as f64;
            f.clamp(0.0, 1.0)
        };
        let entry = self
            .uploads
            .0
            .entry((account.clone(), message.clone()))
            .or_insert(0.0);
        if fraction > *entry {
            *entry = fraction;
            self.sync_uploads();
        }
    }

    /// `message` is no longer uploading: sent, failed or gone.
    pub(super) fn upload_ended(&mut self, account: &AccountId, message: &MessageId) {
        if self
            .uploads
            .0
            .remove(&(account.clone(), message.clone()))
            .is_some()
        {
            self.sync_uploads();
        }
    }

    /// The shown account's uploads, as the `uploadProgress` JSON.
    pub(super) fn sync_uploads(&mut self) {
        let shown: serde_json::Map<String, serde_json::Value> = self
            .uploads
            .0
            .iter()
            .filter(|((account, _), _)| self.account.as_ref() == Some(account))
            .map(|((_, message), f)| (message.as_str().to_owned(), serde_json::json!(f)))
            .collect();
        let json = serde_json::Value::Object(shown).to_string();
        if self.upload_progress != json {
            self.upload_progress = json;
            self.uploads_changed();
        }
    }
}
