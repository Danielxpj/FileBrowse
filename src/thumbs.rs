//! Thumbnail engine, independent of any file manager.
//!
//! Uses the shared freedesktop.org cache (`~/.cache/thumbnails`), decodes
//! common images itself and hands other formats to the thumbnailers installed
//! on the system, inside a bubblewrap sandbox when that is available.
use crate::item::FileItem;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use image::{ImageDecoder, ImageReader, RgbaImage};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const BUCKETS: [(&str, u32); 4] = [("normal", 128), ("large", 256), ("x-large", 512), ("xx-large", 1024)];
const FAIL_DIR: &str = "fail/filebrowse-0.1";
const MAX_IMAGE_BYTES: u64 = 256 << 20;
/// Memory one picture may take while decoding; about 95 megapixels in RGBA.
const MAX_PIXEL_BYTES: u64 = 384 << 20;
const MAX_REMOTE_BYTES: u64 = 5 << 20;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Off-screen thumbnails kept before the oldest are dropped.
const KEEP: usize = 600;

struct Job {
    id: u64,
    path: PathBuf,
    mime: String,
    mtime: i64,
    size: u64,
    px: u32,
    remote_mounts: Arc<[PathBuf]>,
}

/// Why there is no thumbnail.
enum Fail {
    /// The file itself is no good; worth remembering.
    Rejected,
    /// Unreadable right now, timed out, or a tool could not start.
    Temporary,
}

struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

static QUEUE: LazyLock<Queue> = LazyLock::new(|| Queue {
    jobs: Mutex::new(VecDeque::new()),
    ready: Condvar::new(),
});

thread_local! {
    static LOADER: Loader = Loader::start();
}

struct Loader {
    next: Cell<u64>,
    waiting: RefCell<HashMap<u64, glib::WeakRef<FileItem>>>,
    /// Loaded items, oldest first.
    loaded: RefCell<VecDeque<glib::WeakRef<FileItem>>>,
    remote: RefCell<Arc<[PathBuf]>>,
}

impl Loader {
    fn start() -> Self {
        let (tx, rx) = async_channel::unbounded::<(u64, u32, Option<gdk::Texture>)>();
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 6);
        for i in 0..workers {
            let tx = tx.clone();
            let spawned = std::thread::Builder::new().name(format!("thumbs-{i}")).spawn(move || {
                loop {
                    let job = {
                        let mut jobs = QUEUE.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            // Newest first: that is what is on screen now.
                            match jobs.pop_back() {
                                Some(job) => break job,
                                None => jobs = QUEUE.ready.wait(jobs).unwrap_or_else(|e| e.into_inner()),
                            }
                        }
                    };
                    // A decoder bug on one odd file must not end the worker.
                    let image = std::panic::catch_unwind(|| make(&job)).unwrap_or_default();
                    if tx.send_blocking((job.id, job.px, image.map(texture))).is_err() {
                        return;
                    }
                }
            });
            if let Err(e) = spawned {
                eprintln!("filebrowse: cannot start thumbnail worker: {e}");
            }
        }
        glib::spawn_future_local(async move {
            while let Ok((id, px, texture)) = rx.recv().await {
                LOADER.with(|l| l.finish(id, px, texture));
            }
        });
        Self {
            next: Cell::new(1),
            waiting: RefCell::default(),
            loaded: RefCell::default(),
            remote: RefCell::new(crate::fs::remote_mounts().into()),
        }
    }

    fn finish(&self, id: u64, px: u32, texture: Option<gdk::Texture>) {
        let Some(item) = self.waiting.borrow_mut().remove(&id).and_then(|w| w.upgrade()) else {
            return;
        };
        let imp = item.imp();
        imp.pending.set(0);
        match texture {
            Some(texture) => {
                imp.loaded_px.set(px as i32);
                item.set_thumbnail(Some(texture));
                self.remember(&item);
                // A larger size was asked for in the meantime, e.g. by zooming.
                if imp.users.get() > 0 && imp.wanted_px.get() > px as i32 {
                    request(&item, imp.wanted_px.get());
                }
            }
            None => imp.failed.set(true),
        }
    }

    /// Notes a loaded item and drops old ones that are not on screen.
    fn remember(&self, item: &FileItem) {
        let mut evicted = Vec::new();
        let mut loaded = self.loaded.borrow_mut();
        loaded.retain(|w| w.upgrade().is_some_and(|i| i != *item));
        loaded.push_back(item.downgrade());
        for _ in 0..loaded.len() {
            if loaded.len() <= KEEP {
                break;
            }
            match loaded.pop_front().and_then(|w| w.upgrade()) {
                Some(old) if old.imp().users.get() > 0 => loaded.push_back(old.downgrade()),
                Some(old) => evicted.push(old),
                None => {}
            }
        }
        drop(loaded);
        for old in evicted {
            old.imp().loaded_px.set(0);
            old.set_thumbnail(None::<gdk::Texture>);
        }
    }
}

/// Asks for a thumbnail of at least `px` pixels; it arrives through the item's
/// `thumbnail` property.
pub fn request(item: &FileItem, px: i32) {
    let imp = item.imp();
    let entry = item.entry();
    if entry.is_dir || imp.failed.get() || !supported(&entry.content_type) {
        return;
    }
    imp.wanted_px.set(imp.wanted_px.get().max(px));
    if imp.loaded_px.get() >= px {
        return;
    }
    if imp.pending.get() != 0 {
        // Still queued: raise its size. Already being made: `finish` asks again.
        let mut jobs = QUEUE.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = jobs.iter_mut().find(|j| j.id == imp.pending.get()) {
            job.px = job.px.max(px as u32);
        }
        return;
    }
    LOADER.with(|l| {
        let id = l.next.replace(l.next.get() + 1);
        imp.pending.set(id);
        l.waiting.borrow_mut().insert(id, item.downgrade());
        let job = Job {
            id,
            path: entry.path.clone(),
            mime: entry.content_type.clone(),
            mtime: entry.mtime,
            size: entry.size,
            px: px.max(1) as u32,
            remote_mounts: l.remote.borrow().clone(),
        };
        QUEUE.jobs.lock().unwrap_or_else(|e| e.into_inner()).push_back(job);
        QUEUE.ready.notify_one();
    });
}

/// Drops a request that no worker has started, e.g. after scrolling past it.
pub fn cancel(item: &FileItem) {
    item.imp().wanted_px.set(0);
    let id = item.imp().pending.get();
    if id == 0 {
        return;
    }
    let mut jobs = QUEUE.jobs.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = jobs.iter().position(|j| j.id == id) {
        jobs.remove(i);
        drop(jobs);
        item.imp().pending.set(0);
        LOADER.with(|l| l.waiting.borrow_mut().remove(&id));
    }
}

/// Re-reads the mount table; called when a dialog opens.
pub fn refresh_mounts() {
    LOADER.with(|l| *l.remote.borrow_mut() = crate::fs::remote_mounts().into());
}

fn native(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/tiff" | "image/vnd.microsoft.icon"
    )
}

fn supported(mime: &str) -> bool {
    native(mime) || THUMBNAILERS.contains_key(mime)
}

fn texture(img: RgbaImage) -> gdk::Texture {
    let (w, h) = img.dimensions();
    let bytes = glib::Bytes::from_owned(img.into_raw());
    gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::R8g8b8a8, &bytes, w as usize * 4).upcast()
}

fn cache_root() -> PathBuf {
    glib::user_cache_dir().join("thumbnails")
}

fn make(job: &Job) -> Option<RgbaImage> {
    make_in(job, &cache_root())
}

/// Whether the file lives on a network mount, also when reached through a link.
fn is_remote(job: &Job) -> bool {
    let within = |p: &Path| job.remote_mounts.iter().any(|m| p.starts_with(m));
    !job.remote_mounts.is_empty() && (within(&job.path) || job.path.canonicalize().is_ok_and(|p| within(&p)))
}

fn make_in(job: &Job, root: &Path) -> Option<RgbaImage> {
    let remote = is_remote(job);
    let uri = gio::File::for_path(&job.path).uri().to_string();
    let hash = glib::compute_checksum_for_string(glib::ChecksumType::Md5, &uri)?;
    let file = format!("{hash}.png");
    let wanted = BUCKETS.iter().position(|(_, s)| *s >= job.px).unwrap_or(BUCKETS.len() - 1);
    // Exact size first, then larger; smaller only when making one is costly.
    let smaller = BUCKETS[..wanted].iter().rev().filter(|_| remote);
    for (dir, _) in BUCKETS[wanted..].iter().chain(smaller) {
        if let Some(img) = read_cached(&root.join(dir).join(&file), job.mtime) {
            return Some(shrink(img, job.px));
        }
    }
    // Never thumbnail the thumbnails.
    if job.path.starts_with(root) {
        return decode(&job.path, job.px).ok();
    }
    let fail = root.join(FAIL_DIR).join(&file);
    if read_cached(&fail, job.mtime).is_some() || job.size == 0 {
        return None;
    }
    if remote && (job.size > MAX_REMOTE_BYTES || !job.mime.starts_with("image/")) {
        return None;
    }
    let (dir, size) = BUCKETS[wanted];
    let mut result = Err(Fail::Rejected);
    if native(&job.mime) && job.size <= MAX_IMAGE_BYTES {
        result = decode(&job.path, size);
    }
    if result.is_err() && THUMBNAILERS.contains_key(&job.mime) {
        result = external(&job.path, &uri, &job.mime, size);
    }
    let lasting = !matches!(result, Err(Fail::Temporary));
    let image = result.ok();
    if lasting && settled(job) {
        let target = if image.is_some() { root.join(dir).join(&file) } else { fail };
        let blank = RgbaImage::new(1, 1);
        if let Err(e) = write_cached(&target, image.as_ref().unwrap_or(&blank), &uri, job.mtime) {
            eprintln!("filebrowse: cannot cache thumbnail: {e}");
        }
    }
    image.map(|i| shrink(i, job.px))
}

/// Whether the file is complete as far as one can tell. Times are compared in
/// whole seconds, so a file changed just now may change again unnoticed.
fn settled(job: &Job) -> bool {
    use std::os::unix::fs::MetadataExt;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    !(0..=2).contains(&(now - job.mtime))
        && std::fs::metadata(&job.path).is_ok_and(|m| m.mtime() == job.mtime && m.len() == job.size)
}

fn shrink(img: RgbaImage, px: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w.max(h) as f32 <= px as f32 * 1.25 {
        return img;
    }
    image::DynamicImage::ImageRgba8(img).thumbnail(px, px).into_rgba8()
}

fn decode(path: &Path, size: u32) -> Result<RgbaImage, Fail> {
    let temporary = |_| Fail::Temporary;
    let failed = |e: image::ImageError| match e {
        image::ImageError::IoError(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => Fail::Temporary,
        _ => Fail::Rejected,
    };
    let mut reader = ImageReader::open(path).map_err(temporary)?.with_guessed_format().map_err(temporary)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXEL_BYTES);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(failed)?;
    // The decoder does not count the picture itself, so a tiny file could
    // otherwise unpack to gigabytes.
    limits.reserve(decoder.total_bytes()).map_err(failed)?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(failed)?;
    if img.width().max(img.height()) > size {
        img = img.thumbnail(size, size);
    }
    img.apply_orientation(orientation);
    Ok(img.into_rgba8())
}

fn read_cached(path: &Path, mtime: i64) -> Option<RgbaImage> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let fresh = |info: &png::Info| {
        let text = info.uncompressed_latin1_text.iter().find(|t| t.keyword == "Thumb::MTime");
        // Some writers add fractions of a second.
        text.and_then(|t| t.text.split('.').next()?.parse::<i64>().ok()) == Some(mtime)
    };
    let early = fresh(reader.info());
    let (w, h) = (reader.info().width, reader.info().height);
    if w > 2048 || h > 2048 {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    // The tags may also come after the pixels.
    if !early && (reader.finish().is_err() || !fresh(reader.info())) {
        return None;
    }
    buf.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|&[v, a]| [v, v, v, a]).collect(),
        png::ColorType::Indexed => return None,
    };
    RgbaImage::from_raw(w, h, rgba)
}

fn write_cached(path: &Path, img: &RgbaImage, uri: &str, mtime: i64) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".filebrowse-{}-{n}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let mut out = BufWriter::new(file);
        let mut enc = png::Encoder::new(&mut out, img.width(), img.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.add_text_chunk("Thumb::URI".into(), uri.into())?;
        enc.add_text_chunk("Thumb::MTime".into(), mtime.to_string())?;
        enc.add_text_chunk("Software".into(), "filebrowse".into())?;
        let mut w = enc.write_header()?;
        w.write_image_data(img)?;
        w.finish()?;
        out.flush()?;
        std::fs::rename(&tmp, path)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// MIME type → command line of the thumbnailer registered for it.
static THUMBNAILERS: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    let mut seen = HashSet::new();
    let mut map = HashMap::new();
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(dir.join("thumbnailers")) else { continue };
        let mut files: Vec<_> = read.flatten().map(|e| e.path()).collect();
        files.sort();
        for file in files.iter().filter(|f| f.extension().is_some_and(|e| e == "thumbnailer")) {
            // A user's file replaces the system file of the same name.
            if seen.insert(file.file_name().map(OsString::from)) {
                load_thumbnailer(file, &mut map);
            }
        }
    }
    map
});

fn load_thumbnailer(file: &Path, map: &mut HashMap<String, Vec<String>>) -> Option<()> {
    const GROUP: &str = "Thumbnailer Entry";
    let key = glib::KeyFile::new();
    key.load_from_file(file, glib::KeyFileFlags::NONE).ok()?;
    if let Ok(try_exec) = key.string(GROUP, "TryExec") {
        glib::find_program_in_path(try_exec.as_str())?;
    }
    let argv = glib::shell_parse_argv(key.string(GROUP, "Exec").ok()?.as_str()).ok()?;
    let argv: Vec<String> = argv.into_iter().filter_map(|a| a.into_string().ok()).collect();
    glib::find_program_in_path(argv.first()?)?;
    for mime in key.string_list(GROUP, "MimeType").ok()?.iter() {
        map.entry(mime.to_string()).or_insert_with(|| argv.clone());
    }
    Some(())
}

/// Temporary folder removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Option<Self> {
        let template = glib::tmp_dir().join("filebrowse-XXXXXX");
        glib::mkdtemp(template).map(Self)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn external(path: &Path, uri: &str, mime: &str, size: u32) -> Result<RgbaImage, Fail> {
    let argv = THUMBNAILERS.get(mime).ok_or(Fail::Rejected)?;
    std::fs::File::open(path).map_err(|_| Fail::Temporary)?;
    let scratch = Scratch::new().ok_or(Fail::Temporary)?;
    let output = scratch.0.join("out.png");
    let args = argv.iter().map(|a| substitute(a, path, uri, &output, size));
    let mut cmd = sandboxed(&argv[0], path, &scratch.0);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null());
    // Kept to tell a sandbox that did not start from a file that was refused.
    let log = scratch.0.join("log");
    cmd.stderr(std::fs::File::create(&log).map_err(|_| Fail::Temporary)?);
    if !run(cmd)? {
        let refused = std::fs::read(&log).is_ok_and(|l| !l.starts_with(b"bwrap: "));
        return Err(if refused { Fail::Rejected } else { Fail::Temporary });
    }
    if !std::fs::symlink_metadata(&output).is_ok_and(|m| m.is_file()) {
        return Err(Fail::Rejected);
    }
    let _ = std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o600));
    decode(&output, size)
}

fn substitute(arg: &str, path: &Path, uri: &str, output: &Path, size: u32) -> OsString {
    let mut out = OsString::new();
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c.to_string());
            continue;
        }
        match chars.next() {
            Some('i') => out.push(path),
            Some('u') => out.push(uri),
            Some('o') => out.push(output),
            Some('s') => out.push(size.to_string()),
            Some('%') => out.push("%"),
            Some(other) => out.push(format!("%{other}")),
            None => out.push("%"),
        }
    }
    out
}

/// Thumbnailers parse files that may just have come from the internet, so they
/// get no network and see only the system, the input file and the output folder.
fn sandboxed(program: &str, input: &Path, scratch: &Path) -> Command {
    // glycin brings its own sandbox, which cannot start inside another one.
    let own_sandbox = program.contains("glycin");
    let Some(bwrap) = glib::find_program_in_path("bwrap").filter(|_| !own_sandbox) else {
        return Command::new("env");
    };
    let mut c = Command::new(bwrap);
    c.args(["--unshare-all", "--die-with-parent", "--new-session", "--ro-bind", "/usr", "/usr"]);
    for dir in ["bin", "sbin", "lib", "lib64"] {
        let full = Path::new("/").join(dir);
        match std::fs::read_link(&full) {
            Ok(target) => {
                c.arg("--symlink").arg(target).arg(&full);
            }
            Err(_) => {
                c.arg("--ro-bind-try").arg(&full).arg(&full);
            }
        }
    }
    for path in ["/etc/ld.so.cache", "/etc/ld.so.conf", "/etc/ld.so.conf.d", "/etc/fonts", "/etc/alternatives", "/var/cache/fontconfig"] {
        c.args(["--ro-bind-try", path, path]);
    }
    c.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--setenv", "HOME", "/tmp"]);
    c.args(["--unsetenv", "DBUS_SESSION_BUS_ADDRESS", "--setenv", "GIO_USE_VFS", "local"]);
    // A link inside /usr is already visible, and cannot be mounted over.
    let visible = input.starts_with("/usr") && input.canonicalize().is_ok_and(|p| p.starts_with("/usr"));
    if !visible {
        c.arg("--ro-bind").arg(input).arg(input);
    }
    c.arg("--bind").arg(scratch).arg(scratch);
    c.arg("--");
    c
}

/// Runs to completion; tells whether it succeeded.
fn run(mut cmd: Command) -> Result<bool, Fail> {
    use std::os::unix::process::CommandExt;
    let Ok(mut child) = cmd.process_group(0).spawn() else { return Err(Fail::Temporary) };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                // SAFETY: the child leads its own process group and has not been reaped yet.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return Err(Fail::Temporary);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(path: &Path, mime: &str, px: u32) -> Job {
        use std::os::unix::fs::MetadataExt;
        // Files changed just now are not cached.
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        std::fs::File::options().append(true).open(path).unwrap().set_modified(old).unwrap();
        let m = std::fs::metadata(path).unwrap();
        Job { id: 1, path: path.into(), mime: mime.into(), mtime: m.mtime(), size: m.len(), px, remote_mounts: Arc::new([]) }
    }

    #[test]
    fn makes_and_reuses_thumbnails() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        let pic = d.path().join("ñ pic.png");
        RgbaImage::from_pixel(1000, 500, image::Rgba([200, 10, 10, 255])).save(&pic).unwrap();
        let j = job(&pic, "image/png", 128);
        let img = make_in(&j, &cache).unwrap();
        assert_eq!(img.dimensions(), (128, 64));
        let files: Vec<_> = std::fs::read_dir(cache.join("normal")).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        assert!(read_cached(&files[0].path(), j.mtime).is_some());
        assert!(read_cached(&files[0].path(), j.mtime + 1).is_none());
        assert_eq!(files[0].metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(make_in(&job(&pic, "image/png", 300), &cache).unwrap().dimensions(), (300, 150));
    }

    #[test]
    fn remembers_failures() {
        let d = tempfile::tempdir().unwrap();
        let bad = d.path().join("bad.webp");
        std::fs::write(&bad, "not an image").unwrap();
        assert!(make_in(&job(&bad, "image/webp", 128), &d.path().join("c")).is_none());
        assert_eq!(std::fs::read_dir(d.path().join("c").join(FAIL_DIR)).unwrap().count(), 1);
    }

    #[test]
    fn remote_files_are_not_downloaded() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("v.mp4");
        std::fs::write(&v, "x").unwrap();
        let mut j = job(&v, "video/mp4", 128);
        // Reached through a link, as with ~/OneDrive.
        let link = d.path().join("link");
        std::fs::create_dir(d.path().join("mnt")).unwrap();
        std::fs::rename(&v, d.path().join("mnt/v.mp4")).unwrap();
        std::os::unix::fs::symlink(d.path().join("mnt"), &link).unwrap();
        j.path = link.join("v.mp4");
        j.remote_mounts = Arc::new([d.path().canonicalize().unwrap().join("mnt")]);
        assert!(make_in(&j, &d.path().join("c")).is_none());
        assert!(!d.path().join("c").exists());
    }

    #[test]
    fn refuses_decompression_bombs() {
        let d = tempfile::tempdir().unwrap();
        let bomb = d.path().join("bomb.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&bomb).unwrap(), 20_000, 20_000);
        enc.set_color(png::ColorType::Rgba);
        let mut w = enc.write_header().unwrap();
        w.write_chunk(png::chunk::IDAT, &[]).unwrap();
        drop(w);
        assert!(matches!(decode(&bomb, 128), Err(Fail::Rejected)));
    }

    #[test]
    fn fresh_files_are_not_cached() {
        let d = tempfile::tempdir().unwrap();
        let pic = d.path().join("a.png");
        RgbaImage::new(9, 9).save(&pic).unwrap();
        let mut j = job(&pic, "image/png", 128);
        std::fs::File::options().append(true).open(&pic).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
        j.mtime = std::os::unix::fs::MetadataExt::mtime(&std::fs::metadata(&pic).unwrap());
        assert!(make_in(&j, &d.path().join("c")).is_some());
        assert!(!d.path().join("c").exists());
    }

    #[test]
    fn substitutes() {
        let s = |a| substitute(a, Path::new("/i"), "file:///i", Path::new("/o"), 9);
        assert_eq!(s("%i"), "/i");
        assert_eq!(s("--x=%u:%o:%s%%"), "--x=file:///i:/o:9%");
    }

    /// Covers the sandbox with real tools; skipped where they are missing.
    #[test]
    fn external_video() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=640x360"])
            .arg(&v)
            .status()
            .is_ok_and(|s| s.success());
        if !made || !THUMBNAILERS.contains_key("video/mp4") {
            return;
        }
        let img = make_in(&job(&v, "video/mp4", 256), &d.path().join("c")).unwrap();
        assert_eq!(img.width(), 256);
    }
}
