//! Directory listing and other disk access. Everything here may block, so it
//! runs on worker threads.
use crate::pathutil::fold;
use gtk::gio;
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    /// Display name; lossy when the real name is not UTF-8.
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    /// Seconds since the epoch.
    pub mtime: i64,
    pub content_type: String,
}

fn read_entry(path: PathBuf, hidden_list: &HashSet<Vec<u8>>) -> Option<Entry> {
    let file_name = path.file_name()?;
    // Follow links; show broken ones as plain files.
    let meta = std::fs::metadata(&path).or_else(|_| std::fs::symlink_metadata(&path)).ok()?;
    let name = file_name.to_string_lossy().into_owned();
    let is_dir = meta.is_dir();
    let regular = meta.is_file();
    Some(Entry {
        hidden: name.starts_with('.') || hidden_list.contains(file_name.as_bytes()),
        content_type: if is_dir {
            "inode/directory".into()
        } else if !regular {
            // Pipes and devices must never be opened for a preview.
            "application/octet-stream".into()
        } else {
            gio::content_type_guess(Some(&name), None::<&[u8]>).0.into()
        },
        is_dir,
        size: meta.len(),
        mtime: meta.mtime(),
        name,
        path,
    })
}

fn hidden_list(dir: &Path) -> HashSet<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut buf = Vec::new();
    // It could be a pipe or an endless device in an unpacked archive.
    let file = std::fs::File::options().read(true).custom_flags(libc::O_NONBLOCK).open(dir.join(".hidden"));
    if let Ok(file) = file
        && file.metadata().is_ok_and(|m| m.is_file())
    {
        let _ = file.take(1 << 20).read_to_end(&mut buf);
    }
    buf.split(|&c| c == b'\n').filter(|l| !l.is_empty()).map(<[u8]>::to_vec).collect()
}

pub struct Listing {
    pub entries: Vec<Entry>,
    pub writable: bool,
    /// Bytes available to the user, when known.
    pub free: Option<u64>,
    /// FAT and exFAT refuse some characters in names.
    pub fat: bool,
}

pub fn list(dir: &Path) -> io::Result<Listing> {
    let read = std::fs::read_dir(dir)?;
    let hidden = hidden_list(dir);
    Ok(Listing {
        entries: read.flatten().filter_map(|e| read_entry(e.path(), &hidden)).collect(),
        writable: writable(dir),
        free: free_space(dir),
        fat: is_fat(dir),
    })
}

fn cpath(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

pub fn writable(dir: &Path) -> bool {
    // SAFETY: `c` is a valid NUL-terminated string for the duration of the call.
    cpath(dir).is_some_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0)
}

fn free_space(dir: &Path) -> Option<u64> {
    let c = cpath(dir)?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is NUL-terminated and `st` is valid for writes; it is read only on success.
    let st = unsafe {
        if libc::statvfs(c.as_ptr(), st.as_mut_ptr()) != 0 {
            return None;
        }
        st.assume_init()
    };
    // Some FUSE mounts report no sizes at all.
    #[allow(clippy::unnecessary_cast)]
    (st.f_blocks > 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

fn is_fat(dir: &Path) -> bool {
    const MSDOS: i64 = 0x4d44;
    const EXFAT: i64 = 0x2011_bab0;
    let Some(c) = cpath(dir) else { return false };
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: as in `free_space`.
    #[allow(clippy::unnecessary_cast)]
    unsafe {
        libc::statfs(c.as_ptr(), st.as_mut_ptr()) == 0 && matches!(st.assume_init().f_type as i64, MSDOS | EXFAT)
    }
}

/// Whether both paths name one file that differs only in case, as on FAT.
pub fn only_case_differs(a: &Path, b: &Path) -> bool {
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    lower(a) == lower(b) && match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// Whether anything, even a broken link, sits at `path`.
pub fn occupied(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Walks below `root` breadth-first, sending batches of entries whose name
/// contains `needle` (already folded). Direct children are skipped: the caller
/// already has them. Stops when `cancel` is set, the receiver is gone or
/// `limit` matches were sent.
pub fn search(
    root: &Path,
    needle: &str,
    show_hidden: bool,
    limit: usize,
    cancel: &AtomicBool,
    out: &async_channel::Sender<Vec<Entry>>,
) {
    let none = HashSet::new();
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0u32)]);
    let mut sent = 0;
    let mut batch = Vec::new();
    let mut last = std::time::Instant::now();
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let name = entry.file_name();
            if !show_hidden && name.as_bytes().starts_with(b".") {
                continue;
            }
            // Real directories only: following links could loop.
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if is_dir && depth < 24 && !skip_dir(&name) {
                queue.push_back((entry.path(), depth + 1));
            }
            if depth > 0 && fold(&name.to_string_lossy()).contains(needle) {
                batch.extend(read_entry(entry.path(), &none));
                sent += 1;
            }
            let due = !batch.is_empty() && last.elapsed().as_millis() > 120;
            if due || sent >= limit {
                if out.send_blocking(std::mem::take(&mut batch)).is_err() || sent >= limit {
                    return;
                }
                last = std::time::Instant::now();
            }
        }
    }
    if !batch.is_empty() {
        let _ = out.send_blocking(batch);
    }
}

fn skip_dir(name: &OsStr) -> bool {
    matches!(name.as_bytes(), b"node_modules" | b"__pycache__" | b".git" | b"proc" | b"sys")
}

/// Mount points of network-like file systems, where reading whole files just
/// for a preview would mean downloading them.
pub fn remote_mounts() -> Vec<PathBuf> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|s| parse_remote_mounts(&s))
        .unwrap_or_default()
}

fn parse_remote_mounts(info: &str) -> Vec<PathBuf> {
    const REMOTE: &[&str] = &[
        "nfs", "nfs4", "cifs", "smb3", "smbfs", "afs", "ceph", "9p", "davfs", "fuse.sshfs", "fuse.rclone",
        "fuse.davfs2", "fuse.gvfsd-fuse", "fuse.s3fs", "fuse.onedriver", "fuse.google-drive-ocamlfuse",
    ];
    info.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let kind = right.split(' ').next()?;
            REMOTE
                .contains(&kind)
                .then(|| unescape_mount(left.split(' ').nth(4).unwrap_or_default()))
        })
        .collect()
}

/// mountinfo writes blanks and backslashes as octal escapes.
fn unescape_mount(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let code = (b[i] == b'\\')
            .then(|| b.get(i + 1..i + 4))
            .flatten()
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(c) => {
                out.push(c);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(OsStr::from_bytes(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), "abc").unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("secret"), "").unwrap();
        std::fs::write(d.path().join(".hidden"), "secret\n").unwrap();
        std::os::unix::fs::symlink("/no/such", d.path().join("broken")).unwrap();
        std::os::unix::fs::symlink(d.path().join("sub"), d.path().join("link")).unwrap();
        let l = list(d.path()).unwrap();
        let get = |n: &str| l.entries.iter().find(|e| e.name == n).unwrap();
        assert_eq!(get("a.png").content_type, "image/png");
        assert_eq!(get("a.png").size, 3);
        assert!(get("sub").is_dir && get("link").is_dir && !get("broken").is_dir);
        assert!(get("secret").hidden && get(".hidden").hidden && !get("a.png").hidden);
        assert!(!l.fat);
        assert!(l.writable && l.free.is_some());
        assert!(list(Path::new("/no/such")).is_err());
        assert!(occupied(&d.path().join("broken")));
    }

    #[test]
    fn searches_below() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("x/y")).unwrap();
        std::fs::write(d.path().join("Canción.mp3"), "").unwrap();
        std::fs::write(d.path().join("x/y/canción 2.mp3"), "").unwrap();
        let (tx, rx) = async_channel::unbounded();
        search(d.path(), "cancion", false, 100, &AtomicBool::new(false), &tx);
        drop(tx);
        let mut all = Vec::new();
        while let Ok(b) = rx.try_recv() {
            all.extend(b);
        }
        assert_eq!(all.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["canción 2.mp3"]);
    }

    #[test]
    fn finds_remote_mounts() {
        let info = "36 35 98:0 / /mnt/One\\040Drive rw - fuse.rclone remote: rw\n\
                    37 35 98:0 / /home rw,noatime shared:1 - ext4 /dev/sda rw\n";
        assert_eq!(parse_remote_mounts(info), [PathBuf::from("/mnt/One Drive")]);
    }
}
