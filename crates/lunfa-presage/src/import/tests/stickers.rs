// Stickers in Link & Sync history (#32).

use super::*;

/// A `StickerMessage` with its emoji and an image `FilePointer` (`Sticker.data`).
fn sticker_with_image(emoji: &str) -> Vec<u8> {
    let mut locator = Vec::new();
    field(&mut locator, 1, &[9; 32]); // key
    number(&mut locator, 3, 2048);
    let mut pointer = Vec::new();
    field(&mut pointer, 4, b"image/webp");
    number(&mut pointer, 8, 512);
    number(&mut pointer, 9, 512);
    field(&mut pointer, 13, &locator);
    let mut s = Vec::new();
    field(&mut s, 1, &[0xaa; 16]); // packId
    field(&mut s, 2, &[0xbb; 32]); // packKey
    number(&mut s, 3, 7); // stickerId
    field(&mut s, 4, emoji.as_bytes());
    field(&mut s, 5, &pointer);
    let mut m = Vec::new();
    field(&mut m, 1, &s);
    m
}

#[tokio::test]
async fn a_sticker_keeps_its_image_as_its_one_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut f = Vec::new();
    recipient(&mut f, 1, 5, &[]);
    recipient(&mut f, 2, 2, &contact(ANA, "Ana"));
    chat(&mut f, 10, 2);
    // An old archive's sticker with no image still comes in, as its emoji.
    for (sent, body) in [
        (1000, sticker_with_image("🧉")),
        (2000, sticker(Some("😂"), &[])),
    ] {
        let mut item = Item::incoming(10, 2, sent, body);
        item.kind = 13; // stickerMessage
        item.write(&mut f);
    }
    let report = import(&*archive(&f), me(), &db, None).await.unwrap();
    assert_eq!(report.messages_inserted, 2, "{report:?}");

    let ana = Chat::Direct(Aci::from_uuid_bytes(ANA).into()).id().unwrap();
    let page = db.messages(&ana, None, 10).await.unwrap();
    let [with_image, emoji_only] = page.messages.as_slice() else {
        panic!("expected two stickers, got {}", page.messages.len());
    };
    assert_eq!(with_image.extras.kind, MessageKind::Sticker);
    assert_eq!(with_image.text, "🧉");
    let [image] = with_image.attachments.as_slice() else {
        panic!("expected the sticker's image");
    };
    assert_eq!(
        (image.content_type.as_str(), image.width, image.height),
        ("image/webp", Some(512), Some(512))
    );
    assert_eq!(image.state, AttachmentState::NotDownloaded);
    assert_eq!(emoji_only.text, "😂");
    assert!(emoji_only.attachments.is_empty());
    db.close().await;
}
