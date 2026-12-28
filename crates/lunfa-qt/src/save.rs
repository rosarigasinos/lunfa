//! Saving an attachment to a file the person picked (#33 follow-up): "Save as…" on a
//! file, voice note or video row, and in the picture viewer.
//!
//! The bytes come from the core's `load_attachment` (the whole file, in memory, up to
//! [`ATTACHMENT_DATA_MAX_BYTES`]) and go only where the save dialog points. Nothing is
//! written anywhere else: a saved copy is the person's own export, as in Signal Desktop.
//!
//! - [`save_name`] is the name the dialog suggests: the sender's file name, cleaned, or
//!   a plain one with the extension its type implies.
//! - [`path_from_file_url`] turns QML's `file:` URL into a path.
//! - [`decode_base64`] undoes the core's encoding (`lunfa_core`'s `base64.rs`).

use std::path::{Path, PathBuf};

use lunfa_core::{ATTACHMENT_DATA_MAX_BYTES, AttachmentSummary};

/// Writes base64 `data` (the core's encoding) to `path`. The error is what to add after
/// "Couldn't save NAME": ": reason", or "." when the data was bad.
pub(crate) fn write_file(path: &Path, data: &str) -> Result<(), String> {
    let Some(bytes) = decode_base64(data) else {
        tracing::warn!("an attachment to save came in bad base64");
        return Err(String::from("."));
    };
    std::fs::write(path, bytes).map_err(|e| {
        tracing::warn!(kind = ?e.kind(), "saving an attachment failed");
        format!(": {e}")
    })
}

/// Whether an attachment can be saved yet: the core hands over at most
/// [`ATTACHMENT_DATA_MAX_BYTES`] at a time (large files get their own design later).
pub(crate) fn fits(attachment: &AttachmentSummary) -> bool {
    attachment.size_bytes <= ATTACHMENT_DATA_MAX_BYTES
}

/// The file name the save dialog suggests. The sender chooses `file_name`, so only its
/// last path part is kept, without characters that can't be in a file name on Windows,
/// macOS or Linux.
pub(crate) fn save_name(attachment: &AttachmentSummary) -> String {
    let given = attachment
        .file_name
        .as_deref()
        .and_then(|n| n.rsplit(['/', '\\']).next())
        .map(clean)
        .filter(|n| !n.is_empty());
    if let Some(name) = given {
        return name;
    }
    let content_type = attachment.content_type.to_ascii_lowercase();
    let stem = if attachment.voice_note {
        "Voice message"
    } else if content_type.starts_with("image/") {
        "Picture"
    } else if content_type.starts_with("video/") {
        "Video"
    } else if content_type.starts_with("audio/") {
        "Audio"
    } else {
        "File"
    };
    match extension_for(&content_type) {
        Some(ext) => format!("{stem}.{ext}"),
        None => stem.to_owned(),
    }
}

/// Drops control characters and `<>:"/\|?*`, and trims dots and spaces at the ends
/// (Windows refuses names ending in either).
fn clean(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    kept.trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned()
}

/// The usual extension for the types Signal sends most.
fn extension_for(content_type: &str) -> Option<&'static str> {
    let base = content_type.split(';').next().unwrap_or_default().trim();
    Some(match base {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "audio/aac" => "aac",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => return None,
    })
}

/// The path of a `file:` URL, as QML's FileDialog gives it (`file:///home/a/b%20c.pdf`,
/// `file:///C:/Users/a/b.pdf`). `None` for any other URL.
pub(crate) fn path_from_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // `file://host/path` names another machine; only the local form is accepted.
    if !rest.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(rest)?;
    // Windows: `/C:/Users` is `C:/Users`.
    let bytes = decoded.as_bytes();
    let drive = bytes.len() >= 3
        && bytes.first() == Some(&b'/')
        && bytes.get(1).is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(2) == Some(&b':');
    let path = if drive && cfg!(windows) {
        decoded.get(1..)?.to_owned()
    } else {
        decoded
    };
    Some(PathBuf::from(path))
}

/// `%XX` escapes to bytes; the result must be UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let high = hex(bytes.next()?)?;
            let low = hex(bytes.next()?)?;
            out.push(high << 4 | low);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

fn hex(b: u8) -> Option<u8> {
    char::from(b)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

/// Standard base64 with padding (RFC 4648, section 4) to bytes; `None` if it isn't.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    let (quads, rest) = text.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(quads.len() * 3);
    let last = quads.len().checked_sub(1);
    for (i, quad) in quads.iter().enumerate() {
        let pad = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && Some(i) != last) {
            return None;
        }
        let mut n: u32 = 0;
        for (j, &c) in quad.iter().enumerate() {
            let v = if j >= 4 - pad { 0 } else { sextet(c)? };
            n = n << 6 | u32::from(v);
        }
        let [_, a, b, c] = n.to_be_bytes();
        out.push(a);
        if pad < 2 {
            out.push(b);
        }
        if pad < 1 {
            out.push(c);
        }
    }
    Some(out)
}

fn sextet(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use lunfa_core::{AttachmentId, AttachmentState};

    use super::*;

    fn attachment(
        content_type: &str,
        file_name: Option<&str>,
        voice_note: bool,
    ) -> AttachmentSummary {
        AttachmentSummary {
            id: AttachmentId::try_from("a1").unwrap(),
            content_type: content_type.to_owned(),
            size_bytes: 1000,
            width: None,
            height: None,
            blurhash: None,
            file_name: file_name.map(str::to_owned),
            voice_note,
            gif: false,
            state: AttachmentState::Ready,
        }
    }

    #[test]
    fn the_suggested_name_is_the_senders_cleaned_or_a_plain_one() {
        assert_eq!(
            save_name(&attachment("application/pdf", Some("Plan v2.pdf"), false)),
            "Plan v2.pdf"
        );
        assert_eq!(
            save_name(&attachment(
                "application/pdf",
                Some("../../etc/passwd"),
                false
            )),
            "passwd",
            "never a path"
        );
        assert_eq!(
            save_name(&attachment("text/plain", Some(r"C:\x\a<b>?.txt"), false)),
            "ab.txt"
        );
        assert_eq!(
            save_name(&attachment("text/plain", Some(" .. "), false)),
            "File.txt"
        );
        assert_eq!(
            save_name(&attachment("audio/aac", None, true)),
            "Voice message.aac"
        );
        assert_eq!(
            save_name(&attachment("image/jpeg", None, false)),
            "Picture.jpg"
        );
        assert_eq!(
            save_name(&attachment("video/mp4; codecs=avc1", None, false)),
            "Video.mp4"
        );
        assert_eq!(
            save_name(&attachment("application/x-unknown", None, false)),
            "File"
        );
    }

    #[test]
    fn only_what_the_core_can_hand_over_fits() {
        let mut a = attachment("video/mp4", None, false);
        a.size_bytes = ATTACHMENT_DATA_MAX_BYTES;
        assert!(fits(&a));
        a.size_bytes += 1;
        assert!(!fits(&a));
    }

    #[test]
    fn file_urls_become_paths() {
        assert_eq!(
            path_from_file_url("file:///home/ana/Plan%20v2.pdf"),
            Some(PathBuf::from("/home/ana/Plan v2.pdf"))
        );
        assert_eq!(
            path_from_file_url("file:///tmp/%C3%B1and%C3%BA.txt"),
            Some(PathBuf::from("/tmp/ñandú.txt"))
        );
        let windows = path_from_file_url("file:///C:/Users/ana/a.pdf").unwrap();
        if cfg!(windows) {
            assert_eq!(windows, PathBuf::from("C:/Users/ana/a.pdf"));
        } else {
            assert_eq!(windows, PathBuf::from("/C:/Users/ana/a.pdf"));
        }
        assert_eq!(path_from_file_url("https://example.com/a"), None);
        assert_eq!(
            path_from_file_url("file://server/share/a"),
            None,
            "another machine"
        );
        assert_eq!(path_from_file_url("file:///a%2"), None, "a broken escape");
        assert_eq!(path_from_file_url("file:///a%ff"), None, "not UTF-8");
    }

    #[test]
    fn base64_round_trips_what_the_core_encodes() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("Zg==").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_base64("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode_base64("/+8A").unwrap(), [0xff, 0xef, 0x00]);
        assert_eq!(decode_base64("Zm9"), None, "not a multiple of four");
        assert_eq!(decode_base64("Zg==Zm9v"), None, "padding only at the end");
        assert_eq!(decode_base64("Z==="), None);
        assert_eq!(decode_base64("Zm9v!A=="), None);
    }
}
