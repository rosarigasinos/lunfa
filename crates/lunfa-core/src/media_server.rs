//! A loopback HTTP server that hands decrypted media to a player that only takes a URL
//! (Qt Multimedia's `MediaPlayer`, #237), straight from memory: nothing decrypted is ever
//! written to disk.
//!
//! - It listens on `127.0.0.1` only, on a port the OS picks.
//! - Each clip gets a random 128-bit token, and the URL is `http://127.0.0.1:<port>/<token>`.
//!   Without the token there is nothing to fetch: any other path is a 404. Another
//!   process of the same user could fetch a clip only if it learned the token, which is
//!   never written anywhere (accepted in #237).
//! - `GET` and `HEAD` only, with `Range` (one range: `a-b`, `a-`, `-n`), as players seek
//!   with ranges. One request per connection, at most [`CONNECTIONS_MAX`] at once.
//! - A `Host` other than this server's address is refused, against DNS rebinding: a web
//!   page can't reach the server through a name that points at 127.0.0.1.
//! - The content type is checked to be a plain `type/subtype`, so a sender's type can't
//!   add headers. URLs carry the token, so they are never logged.
//! - [`MediaServer::forget`] takes a clip away; dropping the server stops it.
//!
//! Plain `std` threads: no async runtime, so the UI can own one without a tokio context.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The longest request head read (request line and headers).
const HEAD_MAX_BYTES: usize = 8 * 1024;
/// A client that stops sending or reading for this long is dropped.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes written per `write` call while sending a body.
const CHUNK_BYTES: usize = 64 * 1024;
/// Connections answered at once; more are closed at once. A player opens one or two.
pub const CONNECTIONS_MAX: usize = 8;

/// One clip: its bytes and their MIME type.
#[derive(Clone)]
struct Clip {
    bytes: Arc<[u8]>,
    content_type: String,
}

type Clips = Arc<Mutex<HashMap<String, Clip>>>;

/// The running server. See the module docs.
pub struct MediaServer {
    addr: SocketAddr,
    clips: Clips,
    stop: Arc<AtomicBool>,
}

impl MediaServer {
    /// Starts listening on `127.0.0.1`, on a free port.
    ///
    /// # Errors
    ///
    /// When the socket can't be bound or the accept thread can't start.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let clips: Clips = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (accept_clips, accept_stop) = (Arc::clone(&clips), Arc::clone(&stop));
        std::thread::Builder::new()
            .name(String::from("lunfa-media"))
            .spawn(move || accept(&listener, &accept_clips, &accept_stop))?;
        Ok(Self { addr, clips, stop })
    }

    /// Serves `bytes` (of MIME type `content_type`) until [`forget`](Self::forget), and
    /// returns its URL.
    ///
    /// # Errors
    ///
    /// When the OS has no randomness for the token.
    pub fn serve(&self, bytes: Arc<[u8]>, content_type: &str) -> Result<String, getrandom::Error> {
        let mut raw = [0_u8; 16];
        getrandom::fill(&mut raw)?;
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let clip = Clip {
            bytes,
            content_type: plain_type(content_type),
        };
        self.clips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token.clone(), clip);
        Ok(format!("http://{}/{token}", self.addr))
    }

    /// Stops serving the clip at `url`. Requests already sending it finish.
    pub fn forget(&self, url: &str) {
        if let Some(token) = url.rsplit('/').next() {
            self.clips
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(token);
        }
    }

    /// Stops serving every clip (the app locked). Requests already sending one finish.
    pub fn clear(&self) {
        self.clips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// How many clips are being served.
    pub fn len(&self) -> usize {
        self.clips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether no clip is being served.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl std::fmt::Debug for MediaServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the tokens: they are what keeps a clip private.
        f.debug_struct("MediaServer")
            .field("addr", &self.addr)
            .field("clips", &self.len())
            .finish_non_exhaustive()
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.clips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        // Wakes the accept loop so it sees the stop.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
    }
}

/// `content_type` if it is a plain `type/subtype` (letters, digits and `+-.`), else
/// `application/octet-stream`. It goes into a response head, so nothing else may.
fn plain_type(content_type: &str) -> String {
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    };
    match content_type.split_once('/') {
        Some((kind, sub)) if token(kind) && token(sub) => content_type.to_ascii_lowercase(),
        _ => String::from("application/octet-stream"),
    }
}

/// Counts a connection while it is answered.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept(listener: &TcpListener, clips: &Clips, stop: &AtomicBool) {
    let busy = Arc::new(AtomicUsize::new(0));
    let host = listener
        .local_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_default();
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        if busy.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS_MAX {
            busy.fetch_sub(1, Ordering::SeqCst);
            tracing::debug!("too many media connections; closing one");
            continue;
        }
        let slot = Slot(Arc::clone(&busy));
        let (clips, host) = (Arc::clone(clips), host.clone());
        let spawned = std::thread::Builder::new()
            .name(String::from("lunfa-media-conn"))
            .spawn(move || {
                let _slot = slot;
                if let Err(error) = answer(stream, &clips, &host) {
                    tracing::debug!(%error, "media request ended early");
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not answer a media request");
        }
    }
}

/// A parsed request.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    head_only: bool,
    token: String,
    range: Option<String>,
    host: Option<String>,
}

/// Reads one request and answers it. `host` is this server's `127.0.0.1:port`.
fn answer(stream: TcpStream, clips: &Clips, host: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    let request = match read_request(&mut reader)? {
        Ok(request) => request,
        Err(status) => return respond_empty(&mut out, status),
    };
    // HTTP/1.1 clients always send Host; one naming anything else came by another name.
    if request.host.as_deref().is_some_and(|h| h != host) {
        return respond_empty(&mut out, "421 Misdirected Request");
    }
    let clip = clips
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&request.token)
        .cloned();
    let Some(clip) = clip else {
        return respond_empty(&mut out, "404 Not Found");
    };
    let total = clip.bytes.len();
    let (status, start, end) = match request.range.as_deref().map(|r| parse_range(r, total)) {
        None => ("200 OK", 0, total),
        Some(Some((start, end))) => ("206 Partial Content", start, end),
        Some(None) => {
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            return out.write_all(head.as_bytes());
        }
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Accept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
        clip.content_type,
        end - start
    );
    if status.starts_with("206") {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{}/{total}\r\n",
            end.saturating_sub(1)
        ));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    if !request.head_only {
        for chunk in clip
            .bytes
            .get(start..end)
            .unwrap_or_default()
            .chunks(CHUNK_BYTES)
        {
            out.write_all(chunk)?;
        }
    }
    out.flush()
}

fn respond_empty(out: &mut TcpStream, status: &str) -> io::Result<()> {
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    out.write_all(head.as_bytes())
}

/// The request at the start of `reader`, or the status to refuse it with.
fn read_request(reader: &mut impl BufRead) -> io::Result<Result<Request, &'static str>> {
    let mut head = Vec::new();
    let mut limited = reader.take(u64::try_from(HEAD_MAX_BYTES).unwrap_or(u64::MAX));
    loop {
        let before = head.len();
        limited.read_until(b'\n', &mut head)?;
        if head.len() == before {
            return Ok(Err("400 Bad Request"));
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
        if head.len() >= HEAD_MAX_BYTES {
            return Ok(Err("431 Request Header Fields Too Large"));
        }
    }
    let Ok(text) = std::str::from_utf8(&head) else {
        return Ok(Err("400 Bad Request"));
    };
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (
        first.next().unwrap_or_default(),
        first.next().unwrap_or_default(),
    );
    let head_only = match method {
        "GET" => false,
        "HEAD" => true,
        _ => return Ok(Err("405 Method Not Allowed")),
    };
    let Some(token) = path.strip_prefix('/') else {
        return Ok(Err("400 Bad Request"));
    };
    let (mut range, mut host) = (None, None);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("range") {
            range = Some(value.trim().to_owned());
        } else if name.eq_ignore_ascii_case("host") {
            host = Some(value.trim().to_owned());
        }
    }
    Ok(Ok(Request {
        head_only,
        token: token.to_owned(),
        range,
        host,
    }))
}

/// The byte range `value` asks for in a body of `total` bytes, as `start..end`, or `None`
/// when it can't be served. Only one range; a list is refused.
fn parse_range(value: &str, total: usize) -> Option<(usize, usize)> {
    let spec = value.strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    let (start, end) = match (first.trim(), last.trim()) {
        ("", suffix) => {
            let n: usize = suffix.parse().ok()?;
            (total.saturating_sub(n), total)
        }
        (first, "") => (first.parse().ok()?, total),
        (first, last) => {
            let last: usize = last.parse().ok()?;
            (first.parse().ok()?, last.saturating_add(1).min(total))
        }
    };
    (start < end && start < total).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(url: &str, extra: &str) -> (String, Vec<u8>) {
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        fetch_raw(
            addr,
            &format!("GET /{path} HTTP/1.1\r\nHost: {addr}\r\n{extra}\r\n"),
        )
    }

    fn fetch_raw(addr: &str, request: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        stream.read_to_end(&mut all).unwrap();
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(all[..split].to_vec()).unwrap();
        (head, all[split + 4..].to_vec())
    }

    fn served() -> (MediaServer, String, Vec<u8>) {
        let server = MediaServer::start().unwrap();
        let bytes: Vec<u8> = (0..=255).cycle().take(200_000).collect();
        let url = server.serve(Arc::from(bytes.clone()), "video/mp4").unwrap();
        (server, url, bytes)
    }

    #[test]
    fn a_clip_is_served_whole_on_loopback_with_its_type() {
        let (server, url, bytes) = served();
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        let token = url.rsplit('/').next().unwrap();
        assert_eq!(token.len(), 32, "128 random bits");
        let (head, body) = fetch(&url, "");
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(head.contains("Content-Type: video/mp4"));
        assert!(head.contains("Accept-Ranges: bytes"));
        assert_eq!(body, bytes);
        drop(server);
    }

    #[test]
    fn ranges_are_served_as_players_seek() {
        let (_server, url, bytes) = served();
        let (head, body) = fetch(&url, "Range: bytes=100-199\r\n");
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert!(
            head.contains("Content-Range: bytes 100-199/200000"),
            "{head}"
        );
        assert_eq!(body, bytes[100..200]);
        let (_, tail) = fetch(&url, "Range: bytes=199990-\r\n");
        assert_eq!(tail, bytes[199_990..]);
        let (_, suffix) = fetch(&url, "range: bytes=-5\r\n");
        assert_eq!(suffix, bytes[199_995..]);
        let (head, body) = fetch(&url, "Range: bytes=300000-\r\n");
        assert!(head.starts_with("HTTP/1.1 416"), "{head}");
        assert!(body.is_empty());
    }

    #[test]
    fn without_the_token_there_is_nothing_and_forget_takes_it_away() {
        let (server, url, _) = served();
        let base = url.rsplit_once('/').unwrap().0;
        let (head, _) = fetch(&format!("{base}/00000000000000000000000000000000"), "");
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        let (head, _) = fetch(&format!("{base}/"), "");
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        let addr = base.strip_prefix("http://").unwrap();
        let (head, _) = fetch_raw(addr, "POST / HTTP/1.1\r\n\r\n");
        assert!(head.starts_with("HTTP/1.1 405"), "{head}");
        assert_eq!(server.len(), 1);
        server.forget(&url);
        assert!(server.is_empty());
        let (head, _) = fetch(&url, "");
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    }

    #[test]
    fn a_head_request_gets_no_body() {
        let (_server, url, _) = served();
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        let (head, body) = fetch_raw(addr, &format!("HEAD /{path} HTTP/1.1\r\n\r\n"));
        assert!(head.contains("Content-Length: 200000"), "{head}");
        assert!(body.is_empty());
    }

    #[test]
    fn another_host_name_is_refused() {
        let (_server, url, _) = served();
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, path) = rest.split_once('/').unwrap();
        let (head, body) = fetch_raw(
            addr,
            &format!("GET /{path} HTTP/1.1\r\nHost: evil.example:80\r\n\r\n"),
        );
        assert!(head.starts_with("HTTP/1.1 421"), "{head}");
        assert!(body.is_empty());
    }

    #[test]
    fn only_a_plain_content_type_reaches_the_head() {
        assert_eq!(plain_type("video/mp4"), "video/mp4");
        assert_eq!(plain_type("Video/MP4"), "video/mp4");
        assert_eq!(plain_type("image/svg+xml"), "image/svg+xml");
        for bad in [
            "video/mp4\r\nX-Evil: 1",
            "video",
            "/mp4",
            "video/mp4; codecs=x",
            "",
        ] {
            assert_eq!(plain_type(bad), "application/octet-stream", "{bad:?}");
        }
        let server = MediaServer::start().unwrap();
        let url = server
            .serve(Arc::from(vec![1_u8; 10]), "video/mp4\r\nX-Evil: 1")
            .unwrap();
        let (head, _) = fetch(&url, "");
        assert!(!head.contains("X-Evil"), "{head}");
    }

    #[test]
    fn connections_past_the_cap_are_closed() {
        let (_server, url, _) = served();
        let rest = url.strip_prefix("http://").unwrap();
        let (addr, _) = rest.split_once('/').unwrap();
        // Idle connections that never send a request hold their slots.
        let idle: Vec<TcpStream> = (0..CONNECTIONS_MAX)
            .map(|_| TcpStream::connect(addr).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(200));
        let mut extra = TcpStream::connect(addr).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0_u8; 1];
        assert_eq!(extra.read(&mut buf).unwrap(), 0, "closed without an answer");
        drop(idle);
        std::thread::sleep(Duration::from_millis(200));
        let (head, _) = fetch(&url, "");
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "a slot is free again: {head}"
        );
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-0", 10), Some((0, 1)));
        assert_eq!(parse_range("bytes=5-100", 10), Some((5, 10)));
        assert_eq!(parse_range("bytes=-100", 10), Some((0, 10)));
        assert_eq!(parse_range("bytes=10-", 10), None);
        assert_eq!(parse_range("bytes=3-2", 10), None);
        assert_eq!(parse_range("bytes=0-1,4-5", 10), None);
        assert_eq!(parse_range("items=0-1", 10), None);
    }
}
