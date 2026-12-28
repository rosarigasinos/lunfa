//! What a message's attachments look like in the timeline (#33), and the thumbnails
//! loaded so far.
//!
//! - [`describe`] turns a message's [`AttachmentSummary`]s into the JSON its bubble draws:
//!   pictures as one album (tile positions worked out here, so they have tests), and
//!   everything else (voice notes, files, videos) as a row each, below it.
//! - Before a picture arrives its tile shows its blurhash, blurred (blurhash.rs), over the
//!   blurhash's average colour.
//! - [`ThumbnailCache`] keeps the thumbnails as `data:` URLs, in memory only (never on
//!   disk: SPEC.md, Storage and secrets), bounded in bytes.
//!
//! Only raster types the timeline can decode safely become pictures. An SVG, say, shows as
//! a file: it is a document from a stranger, not a bitmap.

use std::collections::{HashMap, VecDeque};

use lunfa_core::{AttachmentId, AttachmentState, AttachmentSummary, ChatId, MessageId};
use serde::Serialize;

/// The width an album asks for, in pixels, before the bubble's own limit.
pub(crate) const ALBUM_WIDTH_PX: u32 = 400;
/// A lone picture is never drawn narrower than this, however small it is.
const SINGLE_MIN_WIDTH_PX: u32 = 160;
/// A lone picture's height over its width is kept in this range; the rest is cropped.
const SINGLE_RATIO_MIN: f64 = 0.35;
const SINGLE_RATIO_MAX: f64 = 1.4;
/// In an album, a tile's width over its height is kept in this range.
const TILE_ASPECT_MIN: f64 = 0.5;
const TILE_ASPECT_MAX: f64 = 2.5;
/// An album is at most this many times as tall as it is wide.
const ALBUM_RATIO_MAX: f64 = 1.6;
/// How wide a sticker is drawn, in pixels: Signal Desktop's `STICKER_SIZE`
/// (`ts/components/conversation/Message.dom.tsx`).
pub(crate) const STICKER_PX: u32 = 200;
/// A sticker's height over its width is kept in this range.
const STICKER_RATIO_MIN: f64 = 0.5;
const STICKER_RATIO_MAX: f64 = 2.0;
/// The most bytes of thumbnails kept in memory.
pub(crate) const THUMBNAIL_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Picture types drawn in the timeline. Qt decodes these itself; anything else is
/// shown as a file.
const PICTURE_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
];

/// Whether `content_type` is a picture the timeline draws.
pub(crate) fn is_picture_type(content_type: &str) -> bool {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    PICTURE_TYPES.contains(&base.as_str())
}

/// Whether this attachment is drawn as a picture (album tile) rather than a row.
pub(crate) fn is_picture(attachment: &AttachmentSummary) -> bool {
    !attachment.voice_note && is_picture_type(&attachment.content_type)
}

/// Everything a bubble draws for its attachments.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Media {
    /// The pictures, or `None` when there are none.
    album: Option<Album>,
    /// Voice notes, files and videos, in the sender's order.
    files: Vec<FileRow>,
}

/// Pictures laid out together. Tile positions are fractions of the album's size.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Album {
    /// The width it asks for, in pixels; QML draws it narrower if the bubble is.
    width: u32,
    /// Its height over its width.
    ratio: f64,
    tiles: Vec<Tile>,
    /// A sticker's image: drawn on the background, with no placeholder, no size and no
    /// viewer; its emoji shows until the image arrives, or if it can't.
    sticker: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Tile {
    /// The attachment id.
    key: String,
    /// `not_downloaded`, `downloading`, `ready` or `failed`.
    state: &'static str,
    /// The colour to show before the picture arrives (`#rrggbb`), or empty.
    color: String,
    /// The blurhash drawn small, as a `data:` URL (blurhash.rs), or empty: shown over the
    /// colour, stretched and smoothed, until the picture arrives.
    blur: String,
    /// The file's size (`1.2 MB`), shown while it loads.
    size: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct FileRow {
    key: String,
    /// `voice`, `video`, `gif`, `audio` or `file`. A `gif` plays muted and looped in the
    /// bubble (hub/gif.rs).
    kind: &'static str,
    /// What to call it: the file name, or the kind.
    name: String,
    /// The size, and the type for files: `12.4 KB · TXT`.
    detail: String,
    state: &'static str,
    /// Why it isn't there, with `not_imported`; else empty.
    note: String,
    /// A GIF's height over its width, from the sender (0 when not known, and for others).
    ratio: f64,
}

fn state_name(state: AttachmentState) -> &'static str {
    match state {
        AttachmentState::NotDownloaded => "not_downloaded",
        AttachmentState::Downloading => "downloading",
        AttachmentState::Ready => "ready",
        AttachmentState::Failed => "failed",
    }
}

/// The JSON the bubble draws for `attachments`, or empty when there are none.
pub(crate) fn describe(attachments: &[AttachmentSummary]) -> String {
    media(attachments).map(|m| to_json(&m)).unwrap_or_default()
}

/// [`describe`] for a message imported from another app (Telegram): a file the import
/// left out (`Failed` there: too large, or missing from the export) is a file row in
/// state `not_imported`, a picture too (an empty photo-sized tile says nothing), with a
/// note that says why, and nothing offers to load or save it.
pub(crate) fn describe_imported(attachments: &[AttachmentSummary]) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let left_out = |a: &AttachmentSummary| a.state == AttachmentState::Failed;
    let (pictures, others): (Vec<_>, Vec<_>) = attachments
        .iter()
        .partition(|a| is_picture(a) && !left_out(a));
    let files = others
        .into_iter()
        .map(|a| {
            let mut row = file_row(a);
            if left_out(a) {
                if is_picture(a) && a.file_name.is_none() {
                    row.name = String::from("Photo");
                }
                row.state = "not_imported";
                row.note = left_out_note(a.size_bytes);
                if a.size_bytes == 0 {
                    // No size in the export: "0 B" would be wrong.
                    row.detail = String::new();
                }
            }
            row
        })
        .collect();
    to_json(&Media {
        album: album(&pictures),
        files,
    })
}

/// Why an import left a file out, from its size in the export (0 when it gave none).
fn left_out_note(bytes: u64) -> String {
    if bytes > lunfa_core::TELEGRAM_MEDIA_MAX_BYTES {
        format!(
            "Not imported: over {}",
            size_text(lunfa_core::TELEGRAM_MEDIA_MAX_BYTES)
        )
    } else if bytes == 0 {
        String::from("Not imported")
    } else {
        String::from("Not imported: not in the export")
    }
}

fn media(attachments: &[AttachmentSummary]) -> Option<Media> {
    if attachments.is_empty() {
        return None;
    }
    let (pictures, others): (Vec<_>, Vec<_>) = attachments.iter().partition(|a| is_picture(a));
    Some(Media {
        album: album(&pictures),
        files: others.into_iter().map(file_row).collect(),
    })
}

fn to_json(media: &Media) -> String {
    match serde_json::to_string(media) {
        Ok(json) => json,
        Err(error) => {
            tracing::error!(%error, "could not describe attachments");
            String::new()
        }
    }
}

/// The JSON a sticker draws: its image (the message's first picture, #172) as a lone,
/// fixed-size tile, or empty when it has none and only its emoji shows.
pub(crate) fn describe_sticker(attachments: &[AttachmentSummary]) -> String {
    let Some(image) = attachments.iter().find(|a| is_picture(a)) else {
        return String::new();
    };
    let media = Media {
        album: Some(Album {
            width: STICKER_PX,
            ratio: (1.0 / aspect(image)).clamp(STICKER_RATIO_MIN, STICKER_RATIO_MAX),
            tiles: vec![tile(image, 0.0, 0.0, 1.0, 1.0)],
            sticker: true,
        }),
        files: Vec::new(),
    };
    match serde_json::to_string(&media) {
        Ok(json) => json,
        Err(error) => {
            tracing::error!(%error, "could not describe a sticker");
            String::new()
        }
    }
}

/// A picture's width over its height; square when the sender gave no size.
fn aspect(attachment: &AttachmentSummary) -> f64 {
    match (attachment.width, attachment.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => f64::from(w) / f64::from(h),
        _ => 1.0,
    }
}

/// How many tiles go in each row: one big picture over two for three, rows of three
/// otherwise, never a lone tile at the end of a bigger album.
fn row_sizes(count: usize) -> Vec<usize> {
    match count {
        0 => Vec::new(),
        1 => vec![1],
        3 => vec![1, 2],
        _ => {
            let mut rows = Vec::new();
            let mut left = count;
            while left > 0 {
                let take = match left {
                    1 | 2 => left,
                    4 => 2,
                    _ => 3,
                };
                rows.push(take);
                left -= take;
            }
            rows
        }
    }
}

/// The tile of picture `a`, at (`x`, `y`) and `w` × `h`, as fractions of the album.
fn tile(a: &AttachmentSummary, x: f64, y: f64, w: f64, h: f64) -> Tile {
    Tile {
        key: a.id.as_str().to_owned(),
        state: state_name(a.state),
        color: a
            .blurhash
            .as_deref()
            .and_then(blurhash_color)
            .unwrap_or_default(),
        blur: a
            .blurhash
            .as_deref()
            .and_then(|hash| crate::blurhash::placeholder_url(hash, aspect(a)))
            .unwrap_or_default(),
        size: size_text(a.size_bytes),
        x,
        y,
        w,
        h,
    }
}

fn album(pictures: &[&AttachmentSummary]) -> Option<Album> {
    match pictures {
        [] => None,
        [one] => {
            let width = match one.width {
                Some(w) if w > 0 => w.clamp(SINGLE_MIN_WIDTH_PX, ALBUM_WIDTH_PX),
                _ => ALBUM_WIDTH_PX * 4 / 5,
            };
            let ratio = (1.0 / aspect(one)).clamp(SINGLE_RATIO_MIN, SINGLE_RATIO_MAX);
            Some(Album {
                width,
                ratio,
                tiles: vec![tile(one, 0.0, 0.0, 1.0, 1.0)],
                sticker: false,
            })
        }
        _ => {
            // Each row fills the width; its height follows from its tiles' shapes.
            let mut rows: Vec<(&[&AttachmentSummary], f64)> = Vec::new();
            let mut start = 0;
            for size in row_sizes(pictures.len()) {
                let row = pictures.get(start..start + size).unwrap_or_default();
                let sum: f64 = row
                    .iter()
                    .map(|a| aspect(a).clamp(TILE_ASPECT_MIN, TILE_ASPECT_MAX))
                    .sum();
                rows.push((row, 1.0 / sum.max(f64::EPSILON)));
                start += size;
            }
            // Too tall: squeeze every row the same, and crop.
            let total: f64 = rows.iter().map(|(_, h)| h).sum();
            let ratio = total.min(ALBUM_RATIO_MAX);
            let squeeze = ratio / total;
            let mut tiles = Vec::with_capacity(pictures.len());
            let mut y = 0.0;
            for (row, height) in rows {
                let h = height * squeeze / ratio;
                let sum: f64 = row
                    .iter()
                    .map(|a| aspect(a).clamp(TILE_ASPECT_MIN, TILE_ASPECT_MAX))
                    .sum();
                let mut x = 0.0;
                for a in row {
                    let w = aspect(a).clamp(TILE_ASPECT_MIN, TILE_ASPECT_MAX) / sum;
                    tiles.push(tile(a, x, y, w, h));
                    x += w;
                }
                y += h;
            }
            Some(Album {
                width: ALBUM_WIDTH_PX,
                ratio,
                tiles,
                sticker: false,
            })
        }
    }
}

fn file_row(attachment: &AttachmentSummary) -> FileRow {
    let content_type = attachment.content_type.to_ascii_lowercase();
    let kind = if attachment.voice_note {
        "voice"
    } else if content_type.starts_with("video/") && attachment.gif {
        "gif"
    } else if content_type.starts_with("video/") {
        "video"
    } else if content_type.starts_with("audio/") {
        "audio"
    } else {
        "file"
    };
    let size = size_text(attachment.size_bytes);
    let (name, detail) = match kind {
        "voice" => (String::from("Voice message"), size),
        "video" => (String::from("Video"), size),
        "gif" => (String::from("GIF"), size),
        "audio" => (
            attachment
                .file_name
                .clone()
                .unwrap_or_else(|| String::from("Audio")),
            size,
        ),
        _ => {
            let name = attachment
                .file_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| String::from("File"));
            let detail = match extension(&name) {
                Some(ext) => format!("{size} · {ext}"),
                None => size,
            };
            (name, detail)
        }
    };
    FileRow {
        key: attachment.id.as_str().to_owned(),
        kind,
        name,
        detail,
        state: state_name(attachment.state),
        note: String::new(),
        ratio: match (kind, attachment.width, attachment.height) {
            ("gif", Some(w), Some(h)) if w > 0 && h > 0 => f64::from(h) / f64::from(w),
            _ => 0.0,
        },
    }
}

/// `receta.txt` → `TXT`. Short alphanumeric extensions only.
fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    let short = !stem.is_empty() && (1..=5).contains(&ext.len());
    (short && ext.chars().all(|c| c.is_ascii_alphanumeric())).then(|| ext.to_ascii_uppercase())
}

/// `512 B`, `12.4 KB`, `3.1 MB`, `1.2 GB` (powers of 1024, as Signal shows them).
pub(crate) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // Tenths of the unit, in integers: no float rounding surprises.
    let mut tenths = bytes.saturating_mul(10) / 1024;
    let mut unit = 0;
    while tenths >= 10_240 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    let name = UNITS.get(unit).copied().unwrap_or("GB");
    if tenths >= 1000 {
        format!("{} {name}", tenths / 10)
    } else {
        format!("{}.{} {name}", tenths / 10, tenths % 10)
    }
}

const BASE83: &[u8; 83] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~";

/// A blurhash's average colour (its DC component, characters 2 to 5) as `#rrggbb`, or
/// `None` if the hash is not valid.
pub(crate) fn blurhash_color(hash: &str) -> Option<String> {
    let bytes = hash.as_bytes();
    components(bytes)?;
    let value = base83(bytes.get(2..6)?)?;
    if value > 0x00ff_ffff {
        return None;
    }
    Some(format!("#{value:06x}"))
}

/// A blurhash's component counts (x, y), from its size flag, if the hash is that long.
pub(crate) fn components(hash: &[u8]) -> Option<(u32, u32)> {
    if hash.len() < 6 {
        return None;
    }
    let size = digit(*hash.first()?)?;
    let (x, y) = (size % 9 + 1, size / 9 + 1);
    (hash.len() == 4 + 2 * usize::try_from(x * y).ok()?).then_some((x, y))
}

/// Base 83 digits to a number (blurhash's encoding).
pub(crate) fn base83(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0_u32, |value, &b| {
        value.checked_mul(83)?.checked_add(digit(b)?)
    })
}

fn digit(b: u8) -> Option<u32> {
    BASE83
        .iter()
        .position(|&c| c == b)
        .and_then(|p| u32::try_from(p).ok())
}

/// Which thumbnail: the chat, the message and the attachment.
pub(crate) type ThumbnailKey = (ChatId, MessageId, AttachmentId);

/// Thumbnails as `data:` URLs, least recently used dropped first once over the budget.
#[derive(Debug)]
pub(crate) struct ThumbnailCache {
    urls: HashMap<ThumbnailKey, String>,
    /// Oldest use first.
    order: VecDeque<ThumbnailKey>,
    bytes: usize,
    budget: usize,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::with_budget(THUMBNAIL_CACHE_BYTES)
    }
}

impl ThumbnailCache {
    pub(crate) fn with_budget(budget: usize) -> Self {
        Self {
            urls: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }

    /// The thumbnail, if loaded; counts as a use.
    pub(crate) fn get(&mut self, key: &ThumbnailKey) -> Option<&str> {
        if self.urls.contains_key(key) {
            self.touch(key);
        }
        self.urls.get(key).map(String::as_str)
    }

    /// Keeps `url` for `key`, dropping the least recently used beyond the budget. A URL
    /// bigger than the whole budget is not kept.
    pub(crate) fn insert(&mut self, key: ThumbnailKey, url: String) {
        if let Some(old) = self.urls.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.len());
            self.order.retain(|k| k != &key);
        }
        if url.len() > self.budget {
            return;
        }
        while self.bytes + url.len() > self.budget {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.urls.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.len());
            }
        }
        self.bytes += url.len();
        self.order.push_back(key.clone());
        self.urls.insert(key, url);
    }

    fn touch(&mut self, key: &ThumbnailKey) {
        if let Some(at) = self.order.iter().position(|k| k == key)
            && let Some(k) = self.order.remove(at)
        {
            self.order.push_back(k);
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.urls.len()
    }
}

/// A `data:` URL for `data` (base64 already), or `None` if `content_type` is not one of
/// the picture types the window draws.
pub(crate) fn picture_url(content_type: &str, data: &str) -> Option<String> {
    is_picture_type(content_type).then(|| {
        let base = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        format!("data:{base};base64,{data}")
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_file_an_import_left_out_says_why_and_offers_nothing_to_load() {
        let mut big = picture("p1", Some(800), Some(600));
        big.state = AttachmentState::Failed;
        big.size_bytes = lunfa_core::TELEGRAM_MEDIA_MAX_BYTES + 1;
        let mut gone = other("f1", "application/pdf", Some("menu.pdf"), false);
        gone.state = AttachmentState::Failed;
        let mut fine = other("f2", "text/plain", Some("a.txt"), false);
        fine.state = AttachmentState::Ready;
        let shown = picture("p2", Some(800), Some(600));
        let all = [big, gone, fine, shown];
        let json: serde_json::Value = serde_json::from_str(&describe_imported(&all)).unwrap();
        let tiles = json["album"]["tiles"].as_array().unwrap();
        assert_eq!(tiles.len(), 1, "only the picture that came in is a tile");
        assert_eq!(tiles[0]["key"], "p2");
        let files = json["files"].as_array().unwrap();
        assert_eq!(files[0]["name"], "Photo");
        assert_eq!(files[0]["state"], "not_imported");
        assert_eq!(files[0]["note"], "Not imported: over 100 MB");
        assert_eq!(files[1]["note"], "Not imported: not in the export");
        assert_eq!(files[2]["state"], "ready");
        assert_eq!(files[2]["note"], "");
        assert_eq!(left_out_note(0), "Not imported");
        let plain: serde_json::Value = serde_json::from_str(&describe(&all)).unwrap();
        assert_eq!(
            plain["album"]["tiles"][0]["state"], "failed",
            "Signal's own stay failed"
        );
    }

    pub(crate) fn picture(id: &str, w: Option<u32>, h: Option<u32>) -> AttachmentSummary {
        AttachmentSummary {
            id: AttachmentId::try_from(id).unwrap(),
            content_type: String::from("image/png"),
            size_bytes: 20_000,
            width: w,
            height: h,
            blurhash: Some(String::from("00ABCD")),
            file_name: None,
            voice_note: false,
            gif: false,
            state: AttachmentState::NotDownloaded,
        }
    }

    fn other(id: &str, content_type: &str, name: Option<&str>, voice: bool) -> AttachmentSummary {
        AttachmentSummary {
            id: AttachmentId::try_from(id).unwrap(),
            content_type: content_type.to_owned(),
            size_bytes: 12_700,
            width: None,
            height: None,
            blurhash: None,
            file_name: name.map(str::to_owned),
            voice_note: voice,
            gif: false,
            state: AttachmentState::NotDownloaded,
        }
    }

    fn parse(json: &str) -> serde_json::Value {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_sticker_is_its_first_picture_at_signals_size() {
        let mut webp = picture("s1", Some(512), Some(512));
        webp.content_type = String::from("image/webp");
        let json = parse(&describe_sticker(&[webp.clone()]));
        assert_eq!(json["album"]["width"], STICKER_PX);
        assert_eq!(json["album"]["sticker"], true);
        assert_eq!(ratio(&json), 1.0);
        assert_eq!(json["album"]["tiles"][0]["key"], "s1");
        assert_eq!(json["files"], serde_json::json!([]));

        // A very tall one is kept in range; no picture means only the emoji.
        webp.height = Some(4096);
        assert_eq!(ratio(&parse(&describe_sticker(&[webp]))), STICKER_RATIO_MAX);
        assert_eq!(describe_sticker(&[]), "");
        assert_eq!(
            describe_sticker(&[other("f", "application/pdf", None, false)]),
            ""
        );
    }

    #[test]
    fn an_ordinary_album_is_not_a_sticker() {
        let json = parse(&describe(&[picture("p1", Some(800), Some(600))]));
        assert_eq!(json["album"]["sticker"], false);
    }

    fn ratio(json: &serde_json::Value) -> f64 {
        json["album"]["ratio"].as_f64().unwrap()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn no_attachments_is_empty() {
        assert_eq!(describe(&[]), "");
    }

    #[test]
    fn a_landscape_picture_keeps_its_shape() {
        let json = parse(&describe(&[picture("p", Some(480), Some(320))]));
        assert_eq!(json["album"]["width"], 400);
        assert!(close(ratio(&json), 320.0 / 480.0));
        assert_eq!(json["album"]["tiles"][0]["key"], "p");
        assert_eq!(json["album"]["tiles"][0]["state"], "not_downloaded");
        assert_eq!(json["album"]["tiles"][0]["size"], "19.5 KB");
        assert_eq!(
            json["album"]["tiles"][0]["color"], "#586b62",
            "from \"00ABCD\""
        );
        assert_eq!(json["files"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn small_pictures_grow_to_a_minimum_and_odd_shapes_are_cropped() {
        let tiny = parse(&describe(&[picture("p", Some(40), Some(40))]));
        assert_eq!(tiny["album"]["width"], SINGLE_MIN_WIDTH_PX);
        let panorama = parse(&describe(&[picture("p", Some(640), Some(160))]));
        assert!(close(ratio(&panorama), SINGLE_RATIO_MIN), "cropped");
        let tower = parse(&describe(&[picture("p", Some(100), Some(1000))]));
        assert_eq!(tower["album"]["width"], SINGLE_MIN_WIDTH_PX);
        assert!(close(ratio(&tower), SINGLE_RATIO_MAX), "cropped");
    }

    #[test]
    fn a_picture_without_a_size_is_square() {
        let json = parse(&describe(&[picture("p", None, None)]));
        assert!(close(ratio(&json), 1.0));
    }

    #[test]
    fn two_pictures_share_one_row_by_shape() {
        let media = describe(&[
            picture("tall", Some(240), Some(400)),
            picture("square", None, None),
        ]);
        let json = parse(&media);
        let tiles = json["album"]["tiles"].as_array().unwrap();
        let w0 = tiles[0]["w"].as_f64().unwrap();
        let w1 = tiles[1]["w"].as_f64().unwrap();
        assert!(close(w0 + w1, 1.0));
        assert!(close(w0 / w1, 0.6), "widths follow the aspect ratios");
        assert!(close(tiles[1]["x"].as_f64().unwrap(), w0));
        assert!(close(tiles[0]["h"].as_f64().unwrap(), 1.0));
        assert!(close(ratio(&json), 1.0 / 1.6), "one row: 1 / (0.6 + 1)");
    }

    #[test]
    fn row_shapes() {
        assert_eq!(row_sizes(2), [2]);
        assert_eq!(row_sizes(3), [1, 2]);
        assert_eq!(row_sizes(4), [2, 2]);
        assert_eq!(row_sizes(5), [3, 2]);
        assert_eq!(row_sizes(7), [3, 2, 2]);
        assert_eq!(row_sizes(10), [3, 3, 2, 2]);
        for n in 1..40 {
            let rows = row_sizes(n);
            assert_eq!(rows.iter().sum::<usize>(), n);
            assert!(n == 1 || rows.iter().all(|&r| r >= 2) || n == 3);
        }
    }

    #[test]
    fn albums_tile_the_whole_rectangle() {
        for n in 2..=10 {
            let pictures: Vec<_> = (0..n)
                .map(|i| picture(&format!("p{i}"), Some(100 + 37 * i), Some(300 - 19 * i)))
                .collect();
            let json = parse(&describe(&pictures));
            let tiles = json["album"]["tiles"].as_array().unwrap();
            assert_eq!(tiles.len(), usize::try_from(n).unwrap());
            let area: f64 = tiles
                .iter()
                .map(|t| t["w"].as_f64().unwrap() * t["h"].as_f64().unwrap())
                .sum();
            assert!(close(area, 1.0), "{n} pictures cover the album: {area}");
            for t in tiles {
                let right = t["x"].as_f64().unwrap() + t["w"].as_f64().unwrap();
                let bottom = t["y"].as_f64().unwrap() + t["h"].as_f64().unwrap();
                assert!(right <= 1.0 + 1e-9 && bottom <= 1.0 + 1e-9);
            }
            assert!(
                ratio(&json) <= ALBUM_RATIO_MAX + 1e-9,
                "{n} pictures: at most 1.6 times as tall as wide"
            );
        }
    }

    #[test]
    fn pictures_and_files_keep_their_order_and_split() {
        let json = parse(&describe(&[
            other("v", "audio/aac", None, true),
            picture("p", Some(10), Some(10)),
            other("f", "text/plain", Some("receta-empanadas.txt"), false),
            other("m", "video/mp4", None, false),
            other("s", "image/svg+xml", Some("logo.svg"), false),
        ]));
        let files = json["files"].as_array().unwrap();
        let keys: Vec<_> = files.iter().map(|f| f["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            ["v", "f", "m", "s"],
            "an SVG is a file, not a picture"
        );
        assert_eq!(files[0]["kind"], "voice");
        assert_eq!(files[0]["name"], "Voice message");
        assert_eq!(files[0]["detail"], "12.4 KB");
        assert_eq!(files[1]["name"], "receta-empanadas.txt");
        assert_eq!(files[1]["detail"], "12.4 KB · TXT");
        assert_eq!(files[2]["kind"], "video");
        assert_eq!(files[3]["detail"], "12.4 KB · SVG");
        assert_eq!(json["album"]["tiles"][0]["key"], "p");
    }

    #[test]
    fn a_voice_note_is_never_a_picture_even_if_mislabelled() {
        let mut odd = picture("p", None, None);
        odd.voice_note = true;
        assert!(!is_picture(&odd));
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1024), "1.0 KB");
        assert_eq!(size_text(12_700), "12.4 KB");
        assert_eq!(size_text(200 * 1024), "200 KB");
        assert_eq!(size_text(3 * 1024 * 1024 + 200_000), "3.1 MB");
        assert_eq!(size_text(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert!(size_text(u64::MAX).ends_with(" GB"));
    }

    #[test]
    fn extensions() {
        assert_eq!(extension("a.txt").as_deref(), Some("TXT"));
        assert_eq!(extension("archive.tar.gz").as_deref(), Some("GZ"));
        assert_eq!(extension(".bashrc"), None);
        assert_eq!(extension("noext"), None);
        assert_eq!(extension("weird.e x"), None);
        assert_eq!(extension("long.extension"), None);
    }

    #[test]
    fn blurhash_average_colour() {
        // 0x204060 in four base-83 digits is "3v,b".
        assert_eq!(blurhash_color("003v,b").as_deref(), Some("#204060"));
        // A real 4x3 hash (blurha.sh's example).
        assert_eq!(
            blurhash_color("LEHV6nWB2yk8pyo0adR*.7kCMdnj").as_deref(),
            Some("#979695")
        );
        assert_eq!(blurhash_color(""), None);
        assert_eq!(blurhash_color("00ab"), None, "too short");
        assert_eq!(blurhash_color("0012345"), None, "wrong length for 1x1");
        assert_eq!(blurhash_color("00\"\"\"\""), None, "not base 83");
        assert_eq!(blurhash_color("00~~~~"), None, "over 24 bits");
        assert_eq!(blurhash_color("00é1"), None);
    }

    #[test]
    fn only_raster_pictures_get_a_data_url() {
        assert_eq!(
            picture_url("image/PNG", "AAAA").as_deref(),
            Some("data:image/png;base64,AAAA")
        );
        assert_eq!(
            picture_url("image/jpeg; charset=x", "AA==").as_deref(),
            Some("data:image/jpeg;base64,AA==")
        );
        assert_eq!(picture_url("image/svg+xml", "AAAA"), None);
        assert_eq!(picture_url("text/html", "AAAA"), None);
        assert_eq!(picture_url("", "AAAA"), None);
    }

    fn key(n: u32) -> ThumbnailKey {
        (
            ChatId::try_from("chat-1").unwrap(),
            MessageId::try_from(format!("m{n}")).unwrap(),
            AttachmentId::try_from("a").unwrap(),
        )
    }

    #[test]
    fn the_cache_drops_the_least_recently_used() {
        let mut cache = ThumbnailCache::with_budget(30);
        cache.insert(key(1), "x".repeat(10));
        cache.insert(key(2), "y".repeat(10));
        cache.insert(key(3), "z".repeat(10));
        assert!(cache.get(&key(1)).is_some(), "used: now the newest");
        cache.insert(key(4), "w".repeat(10));
        assert!(cache.get(&key(2)).is_none(), "the oldest unused went");
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(cache.len(), 3);
        // Replacing an entry frees its old bytes.
        cache.insert(key(1), "x".repeat(20));
        assert_eq!(cache.len(), 2);
        // Too big to keep at all.
        cache.insert(key(9), "x".repeat(31));
        assert!(cache.get(&key(9)).is_none());
    }
}
