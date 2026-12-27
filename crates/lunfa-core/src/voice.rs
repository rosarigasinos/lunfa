//! Voice notes: the folder the window records into, and the checks on a voice
//! note before it is sent.
//!
//! The window records with Qt's `MediaRecorder`, which writes to a file, so a recording
//! touches the disk while it is made. To keep that small and in one place, the core
//! hands out each file ([`Command::VoiceNotePath`](crate::Command::VoiceNotePath)) in
//! one owner-only folder ([`voice_dir`]), deletes it once the voice note is sent, and
//! empties the folder each time it starts. Only names it made itself
//! (`voice-<32 hex>.m4a` or `.ogg`) are ever deleted there.
//!
//! On Linux the folder is in `$XDG_RUNTIME_DIR` when there is one: memory (tmpfs),
//! owner-only, emptied at logout and never in a backup, so even a recording left by a
//! crash doesn't outlive the session. Elsewhere it is `<server dir>/tmp/voice/`. On
//! Windows that folder takes the rights of the data folder (private to the user in
//! `%APPDATA%`); nothing here narrows them.

use std::path::{Path, PathBuf};

/// The longest voice note sent: an hour. Signal sets no limit; this only catches a
/// recorder that never stopped (the file size limit applies too).
pub const VOICE_NOTE_MAX_MS: u64 = 60 * 60 * 1000;

/// The extensions a recording may have: AAC in an MP4 file, as Signal's phones record,
/// and Opus in Ogg.
pub const VOICE_NOTE_EXTENSIONS: [&str; 2] = ["m4a", "ogg"];

/// Where a server data folder's recordings go: `$XDG_RUNTIME_DIR/lunfa/voice/<id>` when
/// that is set (Unix), else `<server dir>/tmp/voice`.
#[must_use]
pub fn voice_dir(server_dir: &Path) -> PathBuf {
    let runtime = if cfg!(unix) {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
    } else {
        None
    };
    voice_dir_in(server_dir, runtime.as_deref())
}

/// [`voice_dir`] with the runtime folder given. Each data folder gets its own folder in
/// it (`<id>`: from its full path), because each core empties its own at start: a test
/// data folder must never sweep the real one's recordings.
fn voice_dir_in(server_dir: &Path, runtime: Option<&Path>) -> PathBuf {
    match runtime.filter(|dir| dir.is_absolute() && dir.is_dir()) {
        Some(runtime) => {
            use sha2::Digest as _;
            let full = std::fs::canonicalize(server_dir).unwrap_or_else(|_| server_dir.into());
            let digest = sha2::Sha256::digest(full.as_os_str().as_encoded_bytes());
            let id: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
            runtime.join("lunfa").join("voice").join(id)
        }
        None => server_dir.join("tmp").join("voice"),
    }
}

/// The folder for recordings, made on first use.
#[derive(Debug)]
pub struct VoiceNotes {
    dir: PathBuf,
    /// A folder of this process only ([`VoiceNotes::temporary`]), removed on drop.
    remove_on_drop: bool,
}

impl VoiceNotes {
    /// Recordings in `dir`; nothing is touched until a file is asked for.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            remove_on_drop: false,
        }
    }

    /// Recordings in a folder of this process under the system's temporary folder, for a
    /// core with no data folder (the demo); removed with everything in it on drop.
    #[must_use]
    pub fn temporary() -> Self {
        // One folder per core: tests run several in one process.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            dir: std::env::temp_dir().join(format!("lunfa-voice-{}-{n}", std::process::id())),
            remove_on_drop: true,
        }
    }

    /// The folder.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A fresh, empty, owner-only file to record into, with a random name.
    ///
    /// # Errors
    ///
    /// An extension not in [`VOICE_NOTE_EXTENSIONS`] (`InvalidInput`), or the folder or
    /// file can't be made.
    pub fn new_path(&self, extension: &str) -> std::io::Result<PathBuf> {
        if !VOICE_NOTE_EXTENSIONS.contains(&extension) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a voice note is .m4a or .ogg",
            ));
        }
        make_private_dir(&self.dir)?;
        let mut id = [0_u8; 16];
        getrandom::fill(&mut id).map_err(|err| std::io::Error::other(err.to_string()))?;
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let path = self.dir.join(format!("voice-{hex}.{extension}"));
        create_private_file(&path)?;
        Ok(path)
    }

    /// Whether `path` names one of this folder's recordings (by its name and folder,
    /// without looking at the file).
    #[must_use]
    pub fn owns(&self, path: &Path) -> bool {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        is_recording_name(&name.to_string_lossy()) && same_dir(parent, &self.dir)
    }

    /// Deletes one of this folder's recordings. A file already gone is fine.
    ///
    /// # Errors
    ///
    /// A path that isn't one of this folder's recordings (`InvalidInput`), or the file
    /// can't be deleted.
    pub fn discard(&self, path: &Path) -> std::io::Result<()> {
        if !path.is_absolute() || !self.owns(path) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a recording Lunfa made",
            ));
        }
        match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// Deletes every recording left in the folder (a crash, a send that failed and was
    /// never discarded), and returns how many went. Other files stay.
    pub fn sweep(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut gone = 0_usize;
        for entry in entries.flatten() {
            let is_file = entry.file_type().is_ok_and(|t| t.is_file());
            if is_file
                && is_recording_name(&entry.file_name().to_string_lossy())
                && std::fs::remove_file(entry.path()).is_ok()
            {
                gone = gone.saturating_add(1);
            }
        }
        gone
    }
}

impl Drop for VoiceNotes {
    fn drop(&mut self) {
        if self.remove_on_drop {
            self.sweep();
            // Only if empty: a file someone else put there stays.
            let _ = std::fs::remove_dir(&self.dir);
        }
    }
}

/// The MIME type a voice note goes under, from its extension, if its bytes are what the
/// name says: an MP4 file (`ftyp` box) for `.m4a`, an Ogg Opus stream for `.ogg`.
/// `audio/aac` is what Signal's phones send for theirs.
#[must_use]
pub fn voice_content_type(file_name: &str, data: &[u8]) -> Option<&'static str> {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())?;
    match extension.as_str() {
        "m4a" if data.get(4..8) == Some(b"ftyp") => Some("audio/aac"),
        "ogg"
            if data.starts_with(b"OggS")
                && data
                    .get(..data.len().min(512))
                    .is_some_and(|head| head.windows(8).any(|w| w == b"OpusHead")) =>
        {
            Some("audio/ogg")
        }
        _ => None,
    }
}

/// `voice-<32 lowercase hex>.m4a` or `.ogg`: the names [`VoiceNotes::new_path`] makes.
fn is_recording_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("voice-") else {
        return false;
    };
    let Some((id, extension)) = rest.split_once('.') else {
        return false;
    };
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && VOICE_NOTE_EXTENSIONS.contains(&extension)
}

/// Whether two folders are the same one, through links and `..` when both exist.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(unix)]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // An older folder may have looser rights: recordings are someone's voice.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn create_private_file(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes() -> (tempfile::TempDir, VoiceNotes) {
        let root = tempfile::tempdir().expect("temp dir");
        let notes = VoiceNotes::new(voice_dir(root.path()));
        (root, notes)
    }

    #[test]
    fn a_new_path_is_an_empty_private_file_in_the_folder() {
        let (_root, notes) = notes();
        let path = notes.new_path("m4a").expect("path");
        assert!(notes.owns(&path));
        assert_eq!(std::fs::metadata(&path).expect("file").len(), 0);
        let other = notes.new_path("ogg").expect("path");
        assert_ne!(path, other);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(notes.dir()), 0o700);
            assert_eq!(mode(&path), 0o600);
        }
    }

    #[test]
    fn only_m4a_and_ogg_are_handed_out() {
        let (_root, notes) = notes();
        for bad in ["mp3", "", "m4a/../x", "../ogg"] {
            let err = notes.new_path(bad).expect_err(bad);
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn discard_deletes_only_recordings_of_the_folder() {
        let (root, notes) = notes();
        let path = notes.new_path("m4a").expect("path");
        notes.discard(&path).expect("discard");
        assert!(!path.exists());
        // Gone already: fine.
        notes.discard(&path).expect("again");
        // Anything else is refused and stays.
        let mine = root.path().join("lunfa.sqlite");
        std::fs::write(&mine, b"x").expect("write");
        let other = notes.dir().join("notes.txt");
        std::fs::write(&other, b"x").expect("write");
        let sneaky = notes
            .dir()
            .join("..")
            .join("voice-0123456789abcdef0123456789abcdef.m4a");
        for path in [&mine, &other, &sneaky] {
            let err = notes.discard(path).expect_err("refused");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
        assert!(mine.exists() && other.exists());
        let relative = Path::new("voice-0123456789abcdef0123456789abcdef.m4a");
        assert!(notes.discard(relative).is_err());
    }

    #[test]
    fn sweep_empties_only_recordings() {
        let (_root, notes) = notes();
        assert_eq!(notes.sweep(), 0, "no folder yet");
        let a = notes.new_path("m4a").expect("path");
        let b = notes.new_path("ogg").expect("path");
        let keep = notes.dir().join("readme");
        std::fs::write(&keep, b"x").expect("write");
        assert_eq!(notes.sweep(), 2);
        assert!(!a.exists() && !b.exists() && keep.exists());
    }

    #[test]
    fn recordings_go_to_the_runtime_folder_one_per_data_folder() {
        let root = tempfile::tempdir().expect("temp dir");
        let runtime = tempfile::tempdir().expect("temp dir");
        let (a, b) = (root.path().join("staging"), root.path().join("other"));
        std::fs::create_dir_all(&a).expect("dir");
        let in_a = voice_dir_in(&a, Some(runtime.path()));
        assert!(in_a.starts_with(runtime.path().join("lunfa").join("voice")));
        assert_eq!(
            in_a,
            voice_dir_in(&a, Some(runtime.path())),
            "the same each start"
        );
        assert_ne!(in_a, voice_dir_in(&b, Some(runtime.path())));
        // None, relative or missing: the data folder's own.
        let own = a.join("tmp").join("voice");
        assert_eq!(voice_dir_in(&a, None), own);
        assert_eq!(voice_dir_in(&a, Some(Path::new("run/user"))), own);
        assert_eq!(voice_dir_in(&a, Some(&root.path().join("gone"))), own);
    }

    #[test]
    fn a_temporary_folder_goes_with_its_recordings() {
        let notes = VoiceNotes::temporary();
        let path = notes.new_path("ogg").expect("path");
        let dir = notes.dir().to_owned();
        drop(notes);
        assert!(!path.exists() && !dir.exists());
    }

    #[test]
    fn a_voice_note_must_be_what_its_name_says() {
        let mut m4a = vec![0, 0, 0, 0x18];
        m4a.extend_from_slice(b"ftypM4A ");
        let mut ogg = b"OggS".to_vec();
        ogg.extend_from_slice(&[0; 24]);
        ogg.extend_from_slice(b"OpusHead");
        assert_eq!(voice_content_type("a.m4a", &m4a), Some("audio/aac"));
        assert_eq!(voice_content_type("a.OGG", &ogg), Some("audio/ogg"));
        assert_eq!(voice_content_type("a.ogg", &m4a), None);
        assert_eq!(voice_content_type("a.m4a", &ogg), None);
        assert_eq!(voice_content_type("a.ogg", b"OggS vorbis"), None);
        assert_eq!(voice_content_type("a.mp3", &m4a), None);
        assert_eq!(voice_content_type("a", &m4a), None);
    }
}
