//! Videos inside Lunfa (#237): the viewer gets the core's loopback URL, and closing it
//! lets the core forget the video.

use std::io::{Read, Write};

use super::*;

/// The head and body of a GET of `url`.
fn fetch(url: &str) -> (String, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (addr, path) = rest.split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
    let mut all = Vec::new();
    stream.read_to_end(&mut all).unwrap();
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (
        String::from_utf8_lossy(&all[..split]).into_owned(),
        all[split + 4..].to_vec(),
    )
}

fn opened(rig: &mut Rig) -> String {
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    rig.hub
        .open_video(String::from("chat-sofia-0006"), String::from("sofia-video"));
    assert!(rig.hub.video_open, "the viewer opens at once");
    assert_eq!(rig.hub.video_source, "", "a spinner until the core answers");
    assert!(
        rig.pump_until(Duration::from_secs(5), |hub| !hub.video_source.is_empty()
            || !hub.video_problem.is_empty())
    );
    assert_eq!(rig.hub.video_problem, "");
    rig.hub.video_source.clone()
}

#[test]
fn a_video_plays_from_the_core_until_the_viewer_closes() {
    let mut rig = Rig::demo();
    let url = opened(&mut rig);
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let (head, body) = fetch(&url);
    assert!(head.contains("Content-Type: video/mp4"), "{head}");
    assert_eq!(&body[4..8], b"ftyp", "an MP4");

    rig.hub.close_video();
    assert!(!rig.hub.video_open);
    assert_eq!(rig.hub.video_source, "");
    rig.settle();
    assert!(
        fetch(&url).0.starts_with("HTTP/1.1 404"),
        "the core forgot it"
    );
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_video_that_arrives_after_the_viewer_closed_is_let_go() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    rig.hub
        .open_video(String::from("chat-sofia-0006"), String::from("sofia-video"));
    rig.hub.close_video();
    rig.settle();
    assert!(!rig.hub.video_open);
    assert_eq!(rig.hub.video_source, "");
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_picture_is_not_a_video_and_the_viewer_says_so() {
    let mut rig = Rig::demo();
    rig.hub.open_chat(String::from("chat-sofia"));
    rig.settle();
    let picture = rig
        .models
        .messages
        .borrow()
        .clone()
        .into_iter()
        .find_map(|r| {
            let media: serde_json::Value = serde_json::from_str(&r.attachments).ok()?;
            let key = media["album"]["tiles"][0]["key"].as_str()?.to_owned();
            Some((r.key, key))
        })
        .expect("a picture in Sofía's chat");
    rig.hub.open_video(picture.0, picture.1);
    assert!(rig.pump_until(Duration::from_secs(5), |hub| !hub.video_problem.is_empty()));
    assert!(rig.hub.video_open);
    assert_eq!(rig.hub.video_source, "");
    assert_eq!(
        rig.hub.last_error, "",
        "said in the viewer, not the error bar"
    );
    rig.finish();
}

#[test]
fn a_streaming_video_fills_the_seek_bar_as_it_arrives() {
    let mut rig = Rig::demo();
    let url = opened(&mut rig);
    // The demo's clip arrives over about 1.5 s.
    let first = rig.hub.video_arrived;
    assert!(
        first < 1.0,
        "it starts before the whole clip is in: {first}"
    );
    // Another video's progress, or a step back, changes nothing.
    rig.hub.apply(Event::VideoProgress {
        url: String::from("http://127.0.0.1:1/other"),
        have_bytes: 10,
        size_bytes: 10,
    });
    assert!((rig.hub.video_arrived - first).abs() < f64::EPSILON);
    rig.hub.apply(Event::VideoProgress {
        url: url.clone(),
        have_bytes: 0,
        size_bytes: 10,
    });
    assert!(
        (rig.hub.video_arrived - first).abs() < f64::EPSILON,
        "never back"
    );
    assert!(
        rig.pump_until(Duration::from_secs(5), |hub| hub.video_arrived >= 1.0),
        "all in: {}",
        rig.hub.video_arrived
    );
    rig.hub.close_video();
    rig.settle();
    rig.finish();
}
