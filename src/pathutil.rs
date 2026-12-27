//! Turning what people type or paste into paths, plus file-name helpers.
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// Longest file name most Linux file systems accept, in bytes.
pub const NAME_MAX: usize = 255;

pub fn home() -> PathBuf {
    gtk::glib::home_dir()
}

/// Parses pasted or typed text as a path. Accepts absolute and relative paths,
/// `~`, `$VAR`, `file://` URIs, surrounding quotes and shell-escaped text.
pub fn parse_input(text: &str, base: &Path) -> Option<PathBuf> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = strip_quotes(line);
    if line.is_empty() {
        return None;
    }
    // Besides file:, GVfs knows the local path of mounted network folders.
    if is_uri(line) {
        return gtk::gio::prelude::FileExt::path(&gtk::gio::File::for_uri(line)).map(|p| normalize(&p));
    }
    let resolve = |s: &str| normalize(&base.join(expand(s)));
    let path = resolve(line);
    if line.contains('\\') && !path.exists() {
        let unescaped = resolve(&unescape(line));
        if unescaped.exists() || unescaped.parent().is_some_and(Path::exists) {
            return Some(unescaped);
        }
    }
    Some(path)
}

fn is_uri(s: &str) -> bool {
    let scheme = |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) || s.split_once("://").is_some_and(|(p, _)| scheme(p))
}

/// Whether pasted text is clearly meant as a location and not as a file name.
pub fn looks_like_path(text: &str) -> bool {
    let line = strip_quotes(text.trim());
    line.starts_with('/') || line.starts_with("~/") || is_uri(line)
}

fn strip_quotes(s: &str) -> &str {
    for q in ['"', '\'', '`'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return s[1..s.len() - 1].trim();
        }
    }
    s
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

fn expand(s: &str) -> PathBuf {
    if s == "~" {
        return home();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home().join(rest.trim_start_matches('/'));
    }
    if let Some(rest) = s.strip_prefix('$') {
        let (name, tail) = if let Some(braced) = rest.strip_prefix('{') {
            braced.split_once('}').unwrap_or((braced, ""))
        } else {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            rest.split_at(end)
        };
        if !name.is_empty()
            && let Some(value) = std::env::var_os(name).filter(|v| !v.is_empty())
        {
            let mut value = value;
            value.push(tail);
            return value.into();
        }
    }
    s.into()
}

/// Resolves `.` and `..` without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    if out.as_os_str().is_empty() { "/".into() } else { out }
}

/// Text for the location entry: folders always end in a slash.
pub fn display_folder(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    if s.ends_with('/') { s } else { s + "/" }
}

/// Shortens the home folder to `~`.
pub fn tildify(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Splits a name into stem and extension (with its dot), keeping compound
/// archive extensions such as `.tar.gz` together.
pub fn split_ext(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.').filter(|&i| i > 0) else {
        return (name, "");
    };
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.chars().count() > 12 || ext.contains(char::is_whitespace) {
        return (name, "");
    }
    let stem = &name[..dot];
    if stem.len() > 4 && stem.is_char_boundary(stem.len() - 4) {
        let (head, tail) = stem.split_at(stem.len() - 4);
        if tail.eq_ignore_ascii_case(".tar") {
            return (head, &name[head.len()..]);
        }
    }
    (stem, &name[dot..])
}

/// First free variant of `name`: `a.png`, `a (1).png`, `a (2).png`…
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let (stem, ext) = split_ext(name);
    // Continue an existing "(n)" suffix instead of stacking another one.
    let (stem, start) = match stem.rsplit_once(" (") {
        Some((head, n)) if !head.is_empty() => match n.strip_suffix(')').and_then(|n| n.parse::<u32>().ok()) {
            Some(n) if n < 10_000 => (head, n + 1),
            _ => (stem, 1),
        },
        _ => (stem, 1),
    };
    let mut n = start;
    loop {
        let suffix = format!(" ({n}){ext}");
        let candidate = format!("{}{suffix}", clip(stem, NAME_MAX.saturating_sub(suffix.len())));
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Cuts to at most `max` bytes on a character boundary.
fn clip(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Makes a suggested name usable: apps sometimes send slashes or over-long names.
pub fn sanitize_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    let clean = clean.trim();
    if clean.len() <= NAME_MAX {
        return clean.to_owned();
    }
    let (stem, ext) = split_ext(clean);
    format!("{}{ext}", clip(stem, NAME_MAX - ext.len()))
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum NameProblem {
    Empty,
    Reserved,
    TooLong,
    BadChar,
}

pub fn check_name(name: &str) -> Result<(), NameProblem> {
    if name.trim().is_empty() {
        Err(NameProblem::Empty)
    } else if name == "." || name == ".." {
        Err(NameProblem::Reserved)
    } else if name.contains(['/', '\0', '\n', '\r']) {
        Err(NameProblem::BadChar)
    } else if name.len() > NAME_MAX {
        Err(NameProblem::TooLong)
    } else {
        Ok(())
    }
}

/// Case- and accent-insensitive form used for searching.
pub fn fold(s: &str) -> String {
    gtk::glib::normalize(s, gtk::glib::NormalizeMode::All)
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Completions for a partly typed path: folders first, prefix matches before
/// matches in the middle of the name. Reads the disk.
pub fn complete(text: &str, base: &Path, files: bool, limit: usize) -> Vec<Suggestion> {
    let text = text.trim_start();
    if text.is_empty() || text.contains('\n') {
        return Vec::new();
    }
    let (dir_text, partial) = match text.rfind('/') {
        Some(i) => (&text[..=i], &text[i + 1..]),
        None if text == "~" => ("~/", ""),
        None => ("", text),
    };
    let dir = if dir_text.is_empty() {
        base.to_path_buf()
    } else {
        match parse_input(dir_text.trim_start_matches(['"', '\'']), base) {
            Some(d) => d,
            None => return Vec::new(),
        }
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let needle = fold(partial);
    let mut found: Vec<(bool, bool, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && !partial.starts_with('.') {
            continue;
        }
        let folded = fold(&name);
        let Some(pos) = folded.find(&needle) else { continue };
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_symlink() => entry.path().is_dir(),
            Ok(ft) => ft.is_dir(),
            Err(_) => false,
        };
        if is_dir || files {
            found.push((!is_dir, pos != 0, folded, entry.path()));
        }
    }
    found.sort();
    found.truncate(limit);
    found
        .into_iter()
        .map(|(not_dir, _, _, path)| Suggestion { path, is_dir: !not_dir })
        .collect()
}

/// Longest prefix shared by all suggestions' file names.
pub fn common_prefix(suggestions: &[Suggestion]) -> String {
    let mut names = suggestions
        .iter()
        .filter_map(|s| s.path.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let Some(mut prefix) = names.next() else {
        return String::new();
    };
    for name in names {
        let same: usize = prefix
            .chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        prefix.truncate(same);
    }
    prefix
}

/// What a pasted or typed location refers to.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Folder(PathBuf),
    File(PathBuf),
    /// Does not exist, but its folder does and it reads as a file name.
    NewFile(PathBuf),
    /// A folder that would have to be created.
    MissingFolder(PathBuf),
    /// A new file in a folder that would have to be created.
    MissingParent { folder: PathBuf, name: String },
    /// A file to open that does not exist.
    MissingFile(PathBuf),
    /// A web address or a network folder that is not mounted.
    NotLocal,
}

/// What kind of location is being asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    NewFile,
    ExistingFile,
    Folder,
}

/// Classifies a location. `suggested_ext` tells whether the file being saved
/// has an extension, so `~/New folder` is not mistaken for a file name.
pub fn classify(text: &str, base: &Path, want: Want, suggested_ext: bool) -> Option<Target> {
    let Some(path) = parse_input(text, base) else {
        return is_uri(strip_quotes(text.trim())).then_some(Target::NotLocal);
    };
    if path.is_dir() {
        return Some(Target::Folder(path));
    }
    if path.exists() {
        return Some(Target::File(path));
    }
    let trailing = text.trim().trim_end_matches(['"', '\'']).ends_with('/');
    let has_ext = path
        .file_name()
        .is_some_and(|n| !split_ext(&n.to_string_lossy()).1.is_empty());
    let parent_ok = path.parent().is_some_and(Path::is_dir);
    let as_file = !trailing && (has_ext || !suggested_ext && parent_ok);
    Some(match want {
        Want::ExistingFile => Target::MissingFile(path),
        Want::NewFile if as_file && parent_ok => Target::NewFile(path),
        Want::NewFile if as_file => Target::MissingParent {
            name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            folder: path.parent().unwrap_or(Path::new("/")).to_path_buf(),
        },
        _ => Target::MissingFolder(path),
    })
}

/// NUL-terminated byte array, as the portal sends paths.
pub fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    (end > 0).then(|| PathBuf::from(OsStr::from_bytes(&bytes[..end])))
}

/// Gives every name a free variant, also avoiding clashes within the list.
pub fn unique_names(names: &[String], exists: impl Fn(&str) -> bool) -> Vec<String> {
    let mut used = HashSet::new();
    names
        .iter()
        .map(|n| {
            let name = unique_name(n, |c| used.contains(c) || exists(c));
            used.insert(name.clone());
            name
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> PathBuf {
        parse_input(text, Path::new("/base/dir")).unwrap()
    }

    #[test]
    fn parses_pasted_paths() {
        assert_eq!(p("/a/b"), Path::new("/a/b"));
        assert_eq!(p("  /a/b/  \n"), Path::new("/a/b"));
        assert_eq!(p("\"/a/b c\""), Path::new("/a/b c"));
        assert_eq!(p("'/a/b c'"), Path::new("/a/b c"));
        assert_eq!(p("file:///a/b%20c"), Path::new("/a/b c"));
        assert_eq!(p("sub/x"), Path::new("/base/dir/sub/x"));
        assert_eq!(p("../x"), Path::new("/base/x"));
        assert_eq!(p("/../.."), Path::new("/"));
        assert_eq!(p("~"), home());
        assert_eq!(p("~/x"), home().join("x"));
        assert_eq!(p("$HOME/x"), PathBuf::from(std::env::var_os("HOME").unwrap()).join("x"));
        assert_eq!(p("${HOME}/x"), PathBuf::from(std::env::var_os("HOME").unwrap()).join("x"));
        assert_eq!(p("$no_such_var_here/x"), Path::new("/base/dir/$no_such_var_here/x"));
        assert_eq!(p("\n\n/a\n/b"), Path::new("/a"));
        assert!(parse_input(" \n ", Path::new("/")).is_none());
        assert!(parse_input("\"\"", Path::new("/")).is_none());
        assert!(parse_input("\"", Path::new("/")).is_some());
    }

    #[test]
    fn unescapes_only_when_needed() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a b")).unwrap();
        std::fs::create_dir(d.path().join("c\\d")).unwrap();
        assert_eq!(parse_input("a\\ b", d.path()).unwrap(), d.path().join("a b"));
        assert_eq!(parse_input("c\\d", d.path()).unwrap(), d.path().join("c\\d"));
    }

    #[test]
    fn splits_extensions() {
        assert_eq!(split_ext("a.png"), ("a", ".png"));
        assert_eq!(split_ext("a.tar.gz"), ("a", ".tar.gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("noext"), ("noext", ""));
        assert_eq!(split_ext("Mr. Smith goes"), ("Mr. Smith goes", ""));
        assert_eq!(split_ext("a."), ("a.", ""));
        assert_eq!(split_ext("ñandú.jpg"), ("ñandú", ".jpg"));
        assert_eq!(split_ext("€€.gz"), ("€€", ".gz"));
    }

    #[test]
    fn finds_free_names() {
        let taken = ["a.png", "a (1).png", "b.tar.gz", "c (3)", "2024"];
        let u = |n: &str| unique_name(n, |c| taken.contains(&c));
        assert_eq!(u("z.png"), "z.png");
        assert_eq!(u("a.png"), "a (2).png");
        assert_eq!(u("a (1).png"), "a (2).png");
        assert_eq!(u("b.tar.gz"), "b (1).tar.gz");
        assert_eq!(u("c (3)"), "c (4)");
        assert_eq!(u("2024"), "2024 (1)");
        let long = "ñ".repeat(125) + ".jpeg";
        let r = unique_name(&long, |c| c == long);
        assert!(r.len() <= NAME_MAX && r.ends_with(" (1).jpeg"));
        let same = ["x.txt".to_owned(), "x.txt".to_owned()];
        assert_eq!(unique_names(&same, |_| false), ["x.txt", "x (1).txt"]);
    }

    #[test]
    fn validates_and_sanitizes_names() {
        assert_eq!(check_name("ok.txt"), Ok(()));
        assert_eq!(check_name("  "), Err(NameProblem::Empty));
        assert_eq!(check_name(".."), Err(NameProblem::Reserved));
        assert_eq!(check_name("a/b"), Err(NameProblem::BadChar));
        assert_eq!(check_name(&"é".repeat(128)), Err(NameProblem::TooLong));
        assert_eq!(sanitize_name("a/b\n.txt"), "a_b_.txt");
        let s = sanitize_name(&("é".repeat(300) + ".pdf"));
        assert!(s.len() <= NAME_MAX && s.ends_with(".pdf"));
    }

    #[test]
    fn completes() {
        let d = tempfile::tempdir().unwrap();
        for n in ["Música", "Mustang", "xMus", ".hidden"] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        std::fs::write(d.path().join("mus.txt"), "").unwrap();
        let names = |t: &str, files| -> Vec<String> {
            complete(t, d.path(), files, 10)
                .iter()
                .map(|s| s.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names("mus", false), ["Música", "Mustang", "xMus"]);
        assert_eq!(names("mus", true), ["Música", "Mustang", "xMus", "mus.txt"]);
        assert_eq!(names(".h", false), [".hidden"]);
        assert_eq!(names(&format!("{}/must", d.path().display()), true), ["Mustang"]);
        assert_eq!(common_prefix(&complete("must", d.path(), false, 9)), "Mustang");
    }

    #[test]
    fn classifies_locations() {
        let d = tempfile::tempdir().unwrap();
        let b = d.path();
        std::fs::write(b.join("f.txt"), "").unwrap();
        let c = |t: &str| classify(t, b, Want::NewFile, true).unwrap();
        assert_eq!(c(b.to_str().unwrap()), Target::Folder(b.into()));
        assert_eq!(c("f.txt"), Target::File(b.join("f.txt")));
        assert_eq!(c("new.pdf"), Target::NewFile(b.join("new.pdf")));
        assert_eq!(c("newdir"), Target::MissingFolder(b.join("newdir")));
        assert_eq!(c("v1.2/"), Target::MissingFolder(b.join("v1.2")));
        assert_eq!(c("no/such/x.pdf"), Target::MissingParent { folder: b.join("no/such"), name: "x.pdf".into() });
        assert_eq!(c("https://example.com/a/b.pdf"), Target::NotLocal);
        assert_eq!(classify("x", b, Want::Folder, false).unwrap(), Target::MissingFolder(b.join("x")));
        assert_eq!(classify("LICENSE", b, Want::NewFile, false).unwrap(), Target::NewFile(b.join("LICENSE")));
        assert_eq!(classify("x.pdf", b, Want::ExistingFile, true).unwrap(), Target::MissingFile(b.join("x.pdf")));
    }

    #[test]
    fn tells_paths_from_names() {
        for t in ["/a", " ~/x\n", "\"/a b\"", "file:///x", "https://a/b"] {
            assert!(looks_like_path(t), "{t}");
        }
        for t in ["a.pdf", "Report 10:30", "a/b", "~x", "nota: x", ""] {
            assert!(!looks_like_path(t), "{t}");
        }
    }

    #[test]
    fn portal_bytes() {
        assert_eq!(path_from_bytes(b"/a/b\0"), Some("/a/b".into()));
        assert_eq!(path_from_bytes(b"/a"), Some("/a".into()));
        assert_eq!(path_from_bytes(b"\0"), None);
    }

    #[test]
    fn folds() {
        assert_eq!(fold("MÚSICA"), "musica");
    }
}
