//! Read-ahead for videos on network shares. A file on SMB, NFS or SFTP is
//! read by a background thread into memory well ahead of playback, so the
//! decoder never waits on the network for each small read, and the player
//! can see how much is buffered: when the network can't keep up, it pauses to
//! buffer rather than stuttering on every late frame.

use crate::lock;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Bytes buffered past the read position: about 30 s of a 100 Mbit/s video.
const AHEAD: u64 = 384 << 20;
/// Bytes kept before the read position, for demuxers' short steps back.
const BEHIND: u64 = 8 << 20;
/// A read this close past the buffered end waits for the buffer to reach it
/// instead of starting over there.
const NEAR: u64 = 8 << 20;
const CHUNK: usize = 1 << 20;
/// How long a read waits before handing control back to FFmpeg, which
/// checks whether the player has closed and then reads again.
const POLL: Duration = Duration::from_millis(100);

/// Filesystem types whose files come over the network.
const REMOTE: &[&str] = &[
    "cifs",
    "smb3",
    "smbfs",
    "nfs",
    "nfs4",
    "9p",
    "afs",
    "ceph",
    "glusterfs",
    "lustre",
    "davfs",
    "fuse.gvfsd-fuse",
    "fuse.sshfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.curlftpfs",
];

/// Whether `path` is on a network share, judged by the type of the mount
/// holding it (GVFS mounts Files' SMB and SFTP locations through FUSE).
pub fn is_remote(path: &Path) -> bool {
    // Lets a test play a network file the old way, to compare.
    #[cfg(test)]
    if std::env::var_os("OMMATA_TEST_NO_READAHEAD").is_some() {
        return false;
    }
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    mount_type(&mounts, path).is_some_and(|kind| REMOTE.contains(&kind))
}

/// Network filesystems mounted through FUSE that have no trash: moving a file
/// to the trash there fails, so it can only be deleted for good.
const NO_TRASH: &[&str] = &[
    "fuse.gvfsd-fuse",
    "fuse.sshfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.curlftpfs",
    "davfs",
];

/// Whether a file at `path` can be moved to the trash. Files' SMB and SFTP
/// locations (GVFS) can't, nor can other FUSE network mounts.
pub fn has_trash(path: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return true;
    };
    mount_type(&mounts, path).is_none_or(|kind| !NO_TRASH.contains(&kind))
}

/// The filesystem type of the deepest mount holding `path`, from the text
/// of /proc/self/mountinfo.
fn mount_type<'a>(mounts: &'a str, path: &Path) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for line in mounts.lines() {
        // ID parent major:minor root MOUNT options... - TYPE source options
        let Some((fields, rest)) = line.split_once(" - ") else {
            continue;
        };
        let Some(mount) = fields.split(' ').nth(4) else {
            continue;
        };
        let Some(kind) = rest.split(' ').next() else {
            continue;
        };
        // Spaces and other awkward bytes are written as octal escapes.
        let mount = unescape(mount);
        let depth = mount.components().count();
        if path.starts_with(&mount) && best.is_none_or(|(deepest, _)| depth >= deepest) {
            best = Some((depth, kind));
        }
    }
    best.map(|(_, kind)| kind)
}

/// Undo mountinfo's `\ooo` escapes.
fn unescape(field: &str) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let octal = bytes.get(index + 1..index + 4).and_then(|digits| {
            let text = std::str::from_utf8(digits).ok()?;
            u8::from_str_radix(text, 8).ok()
        });
        match (bytes[index], octal) {
            (b'\\', Some(byte)) => {
                out.push(byte);
                index += 4;
            }
            (byte, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }
    std::ffi::OsString::from_vec(out).into()
}

/// The buffered part of the file: bytes `start..start + data.len()`.
struct Window {
    start: u64,
    data: VecDeque<u8>,
    /// Where the reader is: the buffer fills up to `AHEAD` past it.
    pos: u64,
    /// Bumped when the buffer starts over elsewhere, so a chunk read for the
    /// old place is dropped.
    generation: u64,
    eof: bool,
    error: Option<(io::ErrorKind, String)>,
    closed: bool,
}

impl Window {
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }

    /// Start buffering again at `pos`.
    fn restart(&mut self, pos: u64) {
        self.generation += 1;
        self.start = pos;
        self.data.clear();
        self.eof = false;
        self.error = None;
    }
}

/// The buffer, shared by the reading thread, the decoder and the player.
pub struct Fill {
    window: Mutex<Window>,
    changed: Condvar,
}

impl Fill {
    /// Bytes buffered past the read position, and whether the buffer can't
    /// take more: it holds everything there is to read (the end of the
    /// file, or an error), or is full.
    pub fn ahead(&self) -> (u64, bool) {
        let window = lock(&self.window);
        let ahead = window.end().saturating_sub(window.pos);
        let full = ahead + CHUNK as u64 > AHEAD;
        (ahead, full || window.eof || window.error.is_some())
    }
}

/// A file read through the read-ahead buffer, for FFmpeg's custom I/O.
pub struct ReadAhead {
    fill: Arc<Fill>,
    pos: u64,
    size: u64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ReadAhead {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let fill = Arc::new(Fill {
            window: Mutex::new(Window {
                start: 0,
                data: VecDeque::new(),
                pos: 0,
                generation: 0,
                eof: false,
                error: None,
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let thread_fill = fill.clone();
        let thread = std::thread::Builder::new()
            .name("read-ahead".into())
            .spawn(move || fetch(file, &thread_fill))?;
        Ok(Self {
            fill,
            pos: 0,
            size,
            thread: Some(thread),
        })
    }

    pub fn fill(&self) -> Arc<Fill> {
        self.fill.clone()
    }
}

/// The reading thread: keeps the buffer filled `AHEAD` past the read
/// position, starting over wherever the reader moves to.
fn fetch(mut file: File, fill: &Fill) {
    let mut chunk = vec![0; CHUNK];
    // Where the file handle is.
    let mut at = 0;
    loop {
        let (from, generation) = {
            let mut window = lock(&fill.window);
            loop {
                if window.closed {
                    return;
                }
                let full = window.end().saturating_sub(window.pos) >= AHEAD;
                if !window.eof && window.error.is_none() && !full {
                    break (window.end(), window.generation);
                }
                window = fill
                    .changed
                    .wait(window)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        let result = if at == from {
            file.read(&mut chunk)
        } else {
            file.seek(SeekFrom::Start(from))
                .and_then(|_| file.read(&mut chunk))
        };
        let mut window = lock(&fill.window);
        match result {
            Ok(count) => at = from + count as u64,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                at = u64::MAX;
                continue;
            }
            Err(error) => {
                at = u64::MAX;
                if window.generation == generation {
                    window.error = Some((error.kind(), error.to_string()));
                    fill.changed.notify_all();
                }
                continue;
            }
        }
        // The reader moved elsewhere meanwhile: this chunk isn't wanted.
        if window.generation != generation {
            continue;
        }
        let count = (at - from) as usize;
        if count == 0 {
            window.eof = true;
        } else {
            window.data.extend(&chunk[..count]);
        }
        let behind = window.pos.saturating_sub(window.start);
        if behind > BEHIND {
            let drop = (behind - BEHIND) as usize;
            window.data.drain(..drop);
            window.start += drop as u64;
        }
        fill.changed.notify_all();
    }
}

impl Read for ReadAhead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut window = lock(&self.fill.window);
        if window.pos != self.pos {
            window.pos = self.pos;
            // The reading thread may have stopped, full; there is room again.
            self.fill.changed.notify_all();
        }
        loop {
            let end = window.end();
            if (window.start..end).contains(&self.pos) {
                let offset = (self.pos - window.start) as usize;
                let (front, back) = window.data.as_slices();
                let count = if offset < front.len() {
                    let count = buf.len().min(front.len() - offset);
                    buf[..count].copy_from_slice(&front[offset..offset + count]);
                    count
                } else {
                    let offset = offset - front.len();
                    let count = buf.len().min(back.len() - offset);
                    buf[..count].copy_from_slice(&back[offset..offset + count]);
                    count
                };
                self.pos += count as u64;
                window.pos = self.pos;
                self.fill.changed.notify_all();
                return Ok(count);
            }
            if self.pos >= self.size || window.eof && self.pos >= end {
                return Ok(0);
            }
            if self.pos < window.start || self.pos > end + NEAR {
                // A seek away from what is buffered: start over there.
                let pos = self.pos;
                window.restart(pos);
                self.fill.changed.notify_all();
            } else if let Some((kind, message)) = &window.error {
                return Err(io::Error::new(*kind, message.clone()));
            }
            let (guard, wait) = self
                .fill
                .changed
                .wait_timeout(window, POLL)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            window = guard;
            if wait.timed_out() {
                // FFmpeg checks whether to give up, then reads again.
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
    }
}

impl Seek for ReadAhead {
    /// Only moves the read position: FFmpeg asks for the size by seeking to
    /// the end and back, which must not throw the buffer away. A read away
    /// from the buffer starts it over.
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.pos = pos;
        Ok(pos)
    }
}

impl Drop for ReadAhead {
    /// Stop the reading thread and wait until it has closed the file.
    fn drop(&mut self) {
        lock(&self.fill.window).closed = true;
        self.fill.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_mount_type() {
        let mounts = "\
22 1 0:21 / / rw,relatime - btrfs /dev/dm-0 rw
45 22 0:40 / /run/user/1000/gvfs rw,nosuid - fuse.gvfsd-fuse gvfsd-fuse rw
46 22 0:41 / /mnt/my\\040share rw - cifs //nas/share rw
";
        let kind = |path: &str| mount_type(mounts, Path::new(path));
        assert_eq!(kind("/home/me/clip.mkv"), Some("btrfs"));
        assert_eq!(
            kind("/run/user/1000/gvfs/smb-share:server=nas,share=files/clip.mkv"),
            Some("fuse.gvfsd-fuse")
        );
        assert_eq!(kind("/mnt/my share/clip.mkv"), Some("cifs"));
        // A path merely starting with the same letters is not inside.
        assert_eq!(kind("/mnt/my sharewolf/clip.mkv"), Some("btrfs"));
    }

    /// Reads, seeks back and forth and far away, and reads to the end: the
    /// bytes always match the file.
    #[test]
    fn reads_what_the_file_holds() {
        let dir = std::env::temp_dir().join(format!("ommata-readahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("data.bin");
        let bytes: Vec<u8> = (0..20_000_000u32).map(|n| (n * 7 % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut reader = ReadAhead::open(&path).unwrap();
        let read_at = |reader: &mut ReadAhead, pos: u64, len: usize| {
            reader.seek(SeekFrom::Start(pos)).unwrap();
            let mut out = vec![0; len];
            let mut got = 0;
            while got < len {
                match reader.read(&mut out[got..]) {
                    Ok(0) => break,
                    Ok(count) => got += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => panic!("{error}"),
                }
            }
            out.truncate(got);
            out
        };
        for (pos, len) in [
            (0, 100_000),
            (5_000_000, 3_000_000),
            (1_000, 10),
            (19_999_990, 100),
            (12_345_678, 1_500_000),
        ] {
            let end = (pos + len).min(bytes.len());
            assert_eq!(read_at(&mut reader, pos as u64, len), bytes[pos..end]);
        }
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), bytes.len() as u64);
        drop(reader);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
