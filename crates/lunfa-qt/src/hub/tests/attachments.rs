use super::*;

/// The demo's attachment chat, open, its messages loaded.
fn sofia() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_chat(DEMO_ATTACHMENT_CHAT.to_owned());
    rig.settle();
    rig
}

/// The demo answers a first load after 400 ms.
const FIRST_LOAD: Duration = Duration::from_millis(700);
fn attachment_requests(rig: &Rig) -> usize {
    rig.hub
        .pending
        .values()
        .filter(|p| matches!(p, Pending::Attachment { .. }))
        .count()
}

#[test]
fn rows_describe_their_attachments() {
    let rig = sofia();
    let rows = rig.models.messages.borrow().clone();
    let with = |key: &str| rows.iter().find(|r| r.key == key).cloned().unwrap();
    let first: serde_json::Value =
        serde_json::from_str(&with(DEMO_ATTACHMENT_MESSAGE).attachments).unwrap();
    assert_eq!(first["album"]["tiles"][0]["key"], DEMO_ATTACHMENT);
    assert!(
        rows.iter().any(|r| r.attachments.is_empty()),
        "a text message has none"
    );
    assert!(
        rows.iter()
            .any(|r| r.attachments.contains("receta-empanadas.txt"))
    );
    assert!(rows.iter().any(|r| r.attachments.contains("\"voice\"")));
    rig.finish();
}

#[test]
fn a_thumbnail_is_asked_for_once_and_then_comes_from_memory() {
    let mut rig = sofia();
    let (m, a) = (
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    assert_eq!(rig.hub.attachment_thumbnail(m.clone(), a.clone()), "");
    assert_eq!(rig.hub.attachment_thumbnail(m.clone(), a.clone()), "");
    assert_eq!(
        attachment_requests(&rig),
        1,
        "one request, however often QML asks"
    );
    rig.pump_for(FIRST_LOAD);
    let url = rig.hub.attachment_thumbnail(m.clone(), a.clone());
    assert!(
        url.starts_with("data:image/png;base64,iVBORw0KGgo"),
        "{}",
        url.chars().take(40).collect::<String>()
    );
    assert_eq!(attachment_requests(&rig), 0, "answered from memory");
    assert_eq!(rig.hub.attachment_problem(m, a), "");
    rig.finish();
}

#[test]
fn only_pictures_of_loaded_messages_are_asked_for() {
    let mut rig = sofia();
    let rows = rig.models.messages.borrow().clone();
    let file = rows
        .iter()
        .find(|r| r.attachments.contains("receta"))
        .unwrap()
        .key
        .clone();
    assert_eq!(
        rig.hub
            .attachment_thumbnail(file, "sofia-receta".to_owned()),
        ""
    );
    assert_eq!(
        rig.hub
            .attachment_thumbnail("not-loaded".to_owned(), DEMO_ATTACHMENT.to_owned()),
        ""
    );
    assert_eq!(
        rig.hub
            .attachment_thumbnail(DEMO_ATTACHMENT_MESSAGE.to_owned(), "nope".to_owned()),
        ""
    );
    assert_eq!(attachment_requests(&rig), 0);
    rig.finish();
}

/// The message with the demo's panorama, whose first fetch fails.
fn panorama(rig: &Rig) -> String {
    let rows = rig.models.messages.borrow().clone();
    rows.iter()
        .find(|r| r.attachments.contains("sofia-panorama"))
        .unwrap()
        .key
        .clone()
}

#[test]
fn a_failed_thumbnail_says_so_quietly_and_waits_for_a_retry() {
    let mut rig = sofia();
    // The demo's panorama fails its first fetch.
    let m = panorama(&rig);
    let a = String::from("sofia-panorama");
    assert_eq!(rig.hub.attachment_thumbnail(m.clone(), a.clone()), "");
    rig.pump_for(FIRST_LOAD);
    assert_eq!(
        rig.hub.attachment_problem(m.clone(), a.clone()),
        "Couldn't load"
    );
    assert!(
        rig.hub.last_error.is_empty(),
        "the tile says it, not the error bar"
    );
    assert_eq!(rig.hub.attachment_thumbnail(m.clone(), a.clone()), "");
    assert_eq!(attachment_requests(&rig), 0, "no retry until asked");
    rig.hub.retry_attachment(m.clone(), a.clone());
    assert_eq!(rig.hub.attachment_problem(m.clone(), a.clone()), "");
    rig.pump_for(FIRST_LOAD);
    assert!(
        rig.hub
            .attachment_thumbnail(m, a)
            .starts_with("data:image/png")
    );
    rig.finish();
}

#[test]
fn the_viewer_shows_the_thumbnail_then_the_whole_picture() {
    let mut rig = sofia();
    let (m, a) = (
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    let _ = rig.hub.attachment_thumbnail(m.clone(), a.clone());
    rig.pump_for(FIRST_LOAD);
    rig.hub.open_picture(m.clone(), a.clone());
    assert!(rig.hub.viewer_open);
    assert!(
        rig.hub.viewer_preview.starts_with("data:image/png"),
        "the thumbnail at once"
    );
    assert!(rig.hub.viewer_source.is_empty());
    assert_eq!((rig.hub.viewer_width, rig.hub.viewer_height), (480, 320));
    assert!(rig.hub.viewer_color.starts_with('#'));
    rig.pump_for(FIRST_LOAD);
    assert!(rig.hub.viewer_source.starts_with("data:image/png"));
    assert!(
        rig.hub.viewer_source.len() > rig.hub.viewer_preview.len(),
        "the whole picture is bigger than its thumbnail"
    );
    rig.hub.close_viewer();
    assert!(!rig.hub.viewer_open);
    assert!(rig.hub.viewer_source.is_empty() && rig.hub.viewer_preview.is_empty());
    rig.finish();
}

#[test]
fn a_late_picture_for_a_closed_viewer_is_dropped() {
    let mut rig = sofia();
    rig.hub.open_picture(
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    rig.hub.close_viewer();
    rig.pump_for(FIRST_LOAD);
    assert!(!rig.hub.viewer_open);
    assert!(rig.hub.viewer_source.is_empty());
    rig.finish();
}

#[test]
fn switching_chats_closes_the_viewer() {
    let mut rig = sofia();
    rig.hub.open_picture(
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    assert!(rig.hub.viewer_open);
    rig.hub.open_chat(DEMO_EXAMPLE_CHAT.to_owned());
    assert!(!rig.hub.viewer_open);
    rig.settle();
    rig.finish();
}

#[test]
fn a_failed_whole_picture_shows_in_the_viewer() {
    let mut rig = sofia();
    let m = panorama(&rig);
    rig.hub.open_picture(m, "sofia-panorama".to_owned());
    rig.pump_for(FIRST_LOAD);
    assert!(rig.hub.viewer_open);
    assert_eq!(rig.hub.viewer_problem, "Couldn't load");
    assert!(rig.hub.last_error.is_empty());
    rig.finish();
}

/// The key of the demo message that carries the recipe file.
fn recipe_message(rig: &Rig) -> String {
    rig.models
        .messages
        .borrow()
        .iter()
        .find(|r| r.attachments.contains("sofia-receta"))
        .map(|r| r.key.clone())
        .unwrap()
}

#[test]
fn save_as_writes_the_whole_file_where_the_person_chose() {
    let mut rig = sofia();
    let m = recipe_message(&rig);
    assert_eq!(
        rig.hub
            .attachment_save_name(m.clone(), "sofia-receta".to_owned()),
        "receta-empanadas.txt"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mi receta.txt");
    let url = format!(
        "file://{}",
        path.to_str()
            .unwrap()
            .replace('\\', "/")
            .replace(' ', "%20")
    );
    let url = if url.starts_with("file:///") {
        url
    } else {
        // Windows: file:///C:/...
        url.replacen("file://", "file:///", 1)
    };
    rig.hub.save_attachment(m, "sofia-receta".to_owned(), url);
    rig.pump_for(FIRST_LOAD);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.is_empty());
    assert!(rig.hub.last_error.is_empty(), "{}", rig.hub.last_error);
    rig.finish();
}

#[test]
fn save_as_refuses_what_is_not_a_local_file() {
    let mut rig = sofia();
    let m = recipe_message(&rig);
    rig.hub.save_attachment(
        m,
        "sofia-receta".to_owned(),
        "https://example.com/x.txt".to_owned(),
    );
    assert_eq!(
        rig.hub.last_error,
        "Can't save receta-empanadas.txt there: not a local file."
    );
    assert!(
        !rig.hub
            .pending
            .values()
            .any(|p| matches!(p, Pending::Save { .. }))
    );
    rig.finish();
}

#[test]
fn the_viewer_names_its_picture_for_save_as() {
    let mut rig = sofia();
    assert!(rig.hub.viewer_keys().is_empty());
    let (m, a) = (
        DEMO_ATTACHMENT_MESSAGE.to_owned(),
        DEMO_ATTACHMENT.to_owned(),
    );
    rig.hub.open_picture(m.clone(), a.clone());
    assert_eq!(rig.hub.viewer_keys(), vec![m, a]);
    rig.finish();
}

/// Decrypted attachments never touch the disk (SPEC.md, Storage and secrets): the
/// code that handles them in this crate has no file I/O at all.
#[test]
fn attachment_code_writes_no_files() {
    for (name, source) in [
        ("attachments.rs", include_str!("../../attachments.rs")),
        ("hub.rs", include_str!("../../hub.rs")),
        ("hub/accounts.rs", include_str!("../accounts.rs")),
        ("hub/attachments.rs", include_str!("../attachments.rs")),
        ("hub/chats.rs", include_str!("../chats.rs")),
        ("hub/events.rs", include_str!("../events.rs")),
        ("hub/messages.rs", include_str!("../messages.rs")),
        ("hub/notifications.rs", include_str!("../notifications.rs")),
        ("hub/shortcuts.rs", include_str!("../shortcuts.rs")),
        ("hub/startup.rs", include_str!("../startup.rs")),
    ] {
        for banned in [
            "std::fs",
            "fs::write",
            "File::create",
            "tempfile::",
            "OpenOptions",
        ] {
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            assert!(!code.contains(banned), "{name} uses {banned}");
        }
    }
}
