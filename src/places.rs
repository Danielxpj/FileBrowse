//! Sidebar locations: personal folders, bookmarks and drives.
use crate::pathutil::home;
use gtk::gio::{self, prelude::*};
use gtk::glib;
use std::path::{Path, PathBuf};

const USER_DIRS: [(glib::UserDirectory, &str); 8] = [
    (glib::UserDirectory::Downloads, "folder-download"),
    (glib::UserDirectory::Desktop, "user-desktop"),
    (glib::UserDirectory::Documents, "folder-documents"),
    (glib::UserDirectory::Pictures, "folder-pictures"),
    (glib::UserDirectory::Videos, "folder-videos"),
    (glib::UserDirectory::Music, "folder-music"),
    (glib::UserDirectory::PublicShare, "folder-publicshare"),
    (glib::UserDirectory::Templates, "folder-templates"),
];

fn user_dir(dir: glib::UserDirectory) -> Option<PathBuf> {
    // Unset folders fall back to home; those are not worth listing twice.
    glib::user_special_dir(dir).filter(|p| *p != home())
}

pub fn downloads() -> PathBuf {
    user_dir(glib::UserDirectory::Downloads).filter(|p| p.is_dir()).unwrap_or_else(home)
}

fn special_icon(path: &Path) -> Option<&'static str> {
    if path == home() {
        return Some("user-home");
    }
    USER_DIRS.iter().find(|(d, _)| user_dir(*d).as_deref() == Some(path)).map(|(_, i)| *i)
}

pub fn folder_icon(path: &Path) -> gio::Icon {
    match special_icon(path) {
        Some(name) => gio::ThemedIcon::from_names(&[name, "folder"]).upcast(),
        None => gio::ThemedIcon::new("folder").upcast(),
    }
}

pub fn symbolic_icon(path: &Path) -> gio::Icon {
    let name = special_icon(path).unwrap_or("folder");
    gio::ThemedIcon::from_names(&[&format!("{name}-symbolic"), "folder-symbolic"]).upcast()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub path: PathBuf,
    pub label: String,
}

pub fn label_for(path: &Path) -> String {
    if path == home() {
        return crate::i18n::t("Home", "Carpeta personal").into();
    }
    path.file_name().map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned())
}

/// Home and the usual personal folders that exist.
pub fn personal() -> Vec<Place> {
    std::iter::once(home())
        .chain(USER_DIRS[..6].iter().filter_map(|(d, _)| user_dir(*d)).filter(|p| p.is_dir()))
        .map(|path| Place { label: label_for(&path), path })
        .collect()
}

fn bookmarks_file() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0/bookmarks")
}

fn parse_bookmarks(text: &str) -> Vec<Place> {
    text.lines()
        .filter_map(|line| {
            let (uri, label) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            let path = gio::File::for_uri(uri).path().filter(|_| uri.starts_with("file://"))?;
            let label = if label.is_empty() { label_for(&path) } else { label.to_owned() };
            Some(Place { path, label })
        })
        .collect()
}

/// Bookmarks shared with GTK apps and file managers.
pub fn bookmarks() -> Vec<Place> {
    parse_bookmarks(&std::fs::read_to_string(bookmarks_file()).unwrap_or_default())
}

pub fn is_bookmarked(path: &Path) -> bool {
    bookmarks().iter().any(|b| b.path == path)
}

/// Adds or removes a bookmark, leaving other lines untouched.
pub fn toggle_bookmark(path: &Path) -> std::io::Result<()> {
    let file = bookmarks_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    // The file may be a link into a dotfiles repository: replace its target.
    let file = file.canonicalize().unwrap_or(file);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("filebrowse-tmp");
    std::fs::write(&tmp, toggled(&text, path))?;
    std::fs::rename(&tmp, &file)
}

fn toggled(text: &str, path: &Path) -> String {
    let same = |line: &str| parse_bookmarks(line).first().is_some_and(|b| b.path == path);
    let mut lines: Vec<&str> = text.lines().filter(|l| !same(l)).collect();
    let Ok(uri) = glib::filename_to_uri(path, None) else { return text.to_owned() };
    if lines.len() == text.lines().count() {
        lines.push(&uri);
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_toggles_bookmarks() {
        let text = "file:///mnt/disk DATA\nsftp://host/x remote\nfile:///a%20b\n";
        let b = parse_bookmarks(text);
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].path.to_str(), b[0].label.as_str()), (Some("/mnt/disk"), "DATA"));
        assert_eq!((b[1].path.to_str(), b[1].label.as_str()), (Some("/a b"), "a b"));
        assert_eq!(toggled(text, Path::new("/a b")), "file:///mnt/disk DATA\nsftp://host/x remote\n");
        assert_eq!(toggled("", Path::new("/ñ")), "file:///%C3%B1\n");
    }
}
