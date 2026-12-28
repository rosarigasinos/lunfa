//! GIFs in their bubbles (hub/gif.rs): a tile gets a loopback URL while it exists, a
//! few play at once, and covering the window lets them go until it's uncovered.

use super::*;

/// Sofía's chat, open, with its GIF's `(message, attachment)`.
fn sofia(rig: &mut Rig) -> (String, String) {
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    rig.models
        .messages
        .borrow()
        .clone()
        .into_iter()
        .find_map(|r| {
            let media: serde_json::Value = serde_json::from_str(&r.attachments).ok()?;
            let file = media["files"]
                .as_array()?
                .iter()
                .find(|f| f["kind"] == "gif")?
                .clone();
            Some((r.key, file["key"].as_str()?.to_owned()))
        })
        .expect("a GIF in Sofía's chat")
}

fn urls(hub: &UiHub) -> serde_json::Map<String, serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(&hub.gif_urls)
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

fn url_of(hub: &UiHub, (message, attachment): &(String, String)) -> Option<String> {
    urls(hub)
        .get(&format!("{message}\n{attachment}"))
        .and_then(|u| u.as_str().map(str::to_owned))
}

fn served(url: &str) -> bool {
    let rest = url.strip_prefix("http://").unwrap();
    let (addr, path) = rest.split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    std::io::Write::write_all(
        &mut stream,
        format!("HEAD /{path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    )
    .unwrap();
    let mut head = String::new();
    std::io::Read::read_to_string(&mut stream, &mut head).unwrap();
    head.starts_with("HTTP/1.1 200")
}

#[test]
fn a_gif_is_a_gif_row_with_its_shape() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    let row = rig
        .models
        .messages
        .borrow()
        .iter()
        .find(|r| r.key == gif.0)
        .map(|r| r.attachments.clone())
        .unwrap();
    let media: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(media["files"][0]["name"], "GIF");
    assert!(media["files"][0]["ratio"].as_f64().unwrap() >= 0.0);
    rig.finish();
}

#[test]
fn a_gif_plays_while_its_tile_is_there() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    rig.hub.show_gif(gif.0.clone(), gif.1.clone());
    assert!(rig.pump_until(Duration::from_secs(5), |hub| url_of(hub, &gif).is_some()));
    let url = url_of(&rig.hub, &gif).unwrap();
    assert!(served(&url));
    assert!(!rig.hub.video_open, "not the viewer");

    rig.hub.hide_gif(gif.0.clone(), gif.1.clone());
    assert_eq!(rig.hub.gif_urls, "{}");
    rig.settle();
    assert!(!served(&url), "the core forgot it");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_tile_that_went_before_its_answer_lets_the_url_go() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    rig.hub.show_gif(gif.0.clone(), gif.1.clone());
    rig.hub.hide_gif(gif.0.clone(), gif.1.clone());
    rig.settle();
    assert_eq!(rig.hub.gif_urls, "{}");
    assert!(
        !rig.hub.video_open,
        "the late answer doesn't open the viewer"
    );
    assert_eq!(rig.hub.video_source, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_few_play_at_once_and_a_failed_one_makes_room() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    // The hub plays whatever a tile asks for: the demo has one GIF, so Sofía's video
    // stands in for a second, and a picture for one that fails.
    let video = (String::from("chat-sofia-0006"), String::from("sofia-video"));
    let picture = rig
        .models
        .messages
        .borrow()
        .iter()
        .find_map(|r| {
            let media: serde_json::Value = serde_json::from_str(&r.attachments).ok()?;
            Some((
                r.key.clone(),
                media["album"]["tiles"][0]["key"].as_str()?.to_owned(),
            ))
        })
        .unwrap();
    rig.hub.show_gif(gif.0.clone(), gif.1.clone());
    rig.hub.show_gif(video.0.clone(), video.1.clone());
    assert!(rig.pump_until(Duration::from_secs(5), |hub| urls(hub).len() == 2));
    let first = url_of(&rig.hub, &gif).unwrap();

    // A third: the oldest stops, and waits.
    rig.hub.show_gif(picture.0.clone(), picture.1.clone());
    assert!(url_of(&rig.hub, &gif).is_none());
    assert_eq!(urls(&rig.hub).len(), 1);
    // The third can't play (a picture): the one that waited plays again.
    assert!(rig.pump_until(Duration::from_secs(5), |hub| urls(hub).len() == 2));
    let again = url_of(&rig.hub, &gif).unwrap();
    assert_ne!(again, first, "a new URL");
    rig.settle();
    assert!(!served(&first));
    assert_eq!(rig.hub.last_error, "", "a GIF that can't play says nothing");

    // It isn't asked for again while the chat stays open.
    rig.hub.show_gif(picture.0.clone(), picture.1.clone());
    assert_eq!(urls(&rig.hub).len(), 2);
    rig.finish();
}

#[test]
fn covering_the_window_stops_them_until_it_is_uncovered() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    rig.hub.show_gif(gif.0.clone(), gif.1.clone());
    assert!(rig.pump_until(Duration::from_secs(5), |hub| url_of(hub, &gif).is_some()));
    let url = url_of(&rig.hub, &gif).unwrap();

    super::gif::pause_gifs(&mut rig.hub);
    assert_eq!(rig.hub.gif_urls, "{}");
    rig.settle();
    assert!(!served(&url));

    super::gif::reopen_gifs(&mut rig.hub);
    assert!(rig.pump_until(Duration::from_secs(5), |hub| url_of(hub, &gif).is_some()));
    rig.finish();
}

#[test]
fn another_chat_lets_them_go() {
    let mut rig = Rig::demo();
    let gif = sofia(&mut rig);
    rig.hub.show_gif(gif.0.clone(), gif.1.clone());
    assert!(rig.pump_until(Duration::from_secs(5), |hub| url_of(hub, &gif).is_some()));
    let url = url_of(&rig.hub, &gif).unwrap();
    rig.hub.open_chat(String::from("chat-ana"));
    assert_eq!(rig.hub.gif_urls, "{}");
    rig.settle();
    assert!(!served(&url));
    // The old tile going afterwards changes nothing.
    rig.hub.hide_gif(gif.0, gif.1);
    assert_eq!(rig.hub.gif_urls, "{}");
    rig.finish();
}
