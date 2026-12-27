//! Preferences and history remembered between dialogs.
use gtk::glib;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ZOOMS: [i32; 5] = [64, 96, 128, 176, 256];
const MAX_RECENT: usize = 8;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    Name,
    Modified,
    Size,
    Type,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct State {
    pub grid: bool,
    pub zoom: usize,
    pub sort: SortKey,
    pub descending: bool,
    pub show_hidden: bool,
    pub width: i32,
    pub height: i32,
    pub recent: Vec<PathBuf>,
    pub last_by_app: BTreeMap<String, PathBuf>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            grid: true,
            zoom: 2,
            sort: SortKey::Name,
            descending: false,
            show_hidden: false,
            width: 1080,
            height: 720,
            recent: Vec::new(),
            last_by_app: BTreeMap::new(),
        }
    }
}

impl State {
    pub fn tile(&self) -> i32 {
        ZOOMS[self.zoom.min(ZOOMS.len() - 1)]
    }

    /// Remembers a folder something was saved to or opened from.
    pub fn used(&mut self, app: &str, folder: &Path) {
        self.recent.retain(|p| p != folder);
        self.recent.insert(0, folder.to_path_buf());
        self.recent.truncate(MAX_RECENT);
        self.last_by_app.insert(app.to_owned(), folder.to_path_buf());
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(load());
}

fn file() -> PathBuf {
    glib::user_state_dir().join("filebrowse/state.json")
}

fn load() -> State {
    std::fs::read(file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn get() -> State {
    STATE.with_borrow(State::clone)
}

/// Changes the state and saves it. Losing a preference is not worth
/// interrupting a save dialog, so write errors are only logged.
pub fn update(f: impl FnOnce(&mut State)) {
    STATE.with_borrow_mut(|s| {
        f(s);
        let path = file();
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let result = serde_json::to_vec_pretty(s).map_err(std::io::Error::other).and_then(|json| {
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
            std::fs::write(&tmp, json)?;
            std::fs::rename(&tmp, &path)
        });
        if let Err(e) = result {
            eprintln!("filebrowse: could not save state: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_is_unique_and_bounded() {
        let mut s = State::default();
        for i in 0..12 {
            s.used("app", Path::new(&format!("/{i}")));
        }
        s.used("app", Path::new("/8"));
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], Path::new("/8"));
        assert_eq!(s.recent.iter().filter(|p| *p == Path::new("/8")).count(), 1);
        assert_eq!(s.last_by_app["app"], Path::new("/8"));
    }

    #[test]
    fn tolerates_partial_files() {
        let s: State = serde_json::from_str(r#"{"grid":false,"zoom":99,"unknown":1}"#).unwrap();
        assert!(!s.grid);
        assert_eq!(s.tile(), 256);
    }
}
