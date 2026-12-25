//! Videos inside Lunfa (#237): the viewer gets a loopback URL, and closing forgets it.

use std::io::{Read, Write};

use super::*;

/// The body of a GET of `url`.
fn fetch(url: &str) -> (String, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (addr, path) = rest.split_once('/').unwrap();
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\n\r\n").unwrap();
    let mut all = Vec::new();
    stream.read_to_end(&mut all).unwrap();
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (
        String::from_utf8_lossy(&all[..split]).into_owned(),
        all[split + 4..].to_vec(),
    )
}

#[test]
fn the_demo_clip_is_served_from_memory_until_the_viewer_closes() {
    let mut rig = Rig::demo();
    assert!(rig.hub.backend.starts_with("demo"), "{}", rig.hub.backend);
    rig.hub.open_demo_video();
    assert!(rig.hub.video_open);
    assert_eq!(rig.hub.video_problem, "");
    let url = rig.hub.video_source.clone();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let (head, body) = fetch(&url);
    assert!(head.contains("Content-Type: video/mp4"), "{head}");
    assert_eq!(&body[4..8], b"ftyp", "an MP4");
    assert_eq!(rig.hub.videos_served(), 1);

    // Opening another replaces it: one served at a time.
    rig.hub.open_demo_video();
    assert_eq!(rig.hub.videos_served(), 1);
    assert_ne!(rig.hub.video_source, url);
    assert!(
        fetch(&url).0.starts_with("HTTP/1.1 404"),
        "the old URL is gone"
    );

    rig.hub.close_video();
    assert!(!rig.hub.video_open);
    assert_eq!(rig.hub.video_source, "");
    assert_eq!(rig.hub.videos_served(), 0);
    rig.finish();
}
