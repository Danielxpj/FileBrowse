//! What an application asks for and what it gets back.
use gtk::gio;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Save one file: folder plus name.
    Save,
    /// Save several files with given names into one folder.
    SaveMany,
    Open { multiple: bool, directory: bool },
}

/// Same shape as the portal's `(sa(us))`: name plus rules, where rule kind 0 is
/// a glob and 1 a MIME type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    pub rules: Vec<(u32, String)>,
}

pub type RawFilter = (String, Vec<(u32, String)>);

impl From<RawFilter> for Filter {
    fn from((name, rules): RawFilter) -> Self {
        Self { name, rules }
    }
}

impl Filter {
    pub fn raw(&self) -> RawFilter {
        (self.name.clone(), self.rules.clone())
    }

    pub fn matches(&self, name: &str, content_type: &str) -> bool {
        const OPTS: glob::MatchOptions = glob::MatchOptions {
            case_sensitive: false,
            require_literal_separator: false,
            require_literal_leading_dot: false,
        };
        self.rules.iter().any(|(kind, rule)| match kind {
            0 => glob::Pattern::new(rule).is_ok_and(|p| p.matches_with(name, OPTS)),
            1 => match rule.strip_suffix("/*") {
                Some("*") => true,
                Some(major) => content_type.split('/').next() == Some(major),
                None => {
                    gio::content_type_is_a(content_type, rule)
                        || gio::content_type_from_mime_type(rule)
                            .is_some_and(|ct| gio::content_type_is_a(content_type, &ct))
                }
            },
            _ => false,
        })
    }

    /// Plain extensions (with dot) this filter names, e.g. `*.png` or `*.[pP][nN][gG]`.
    pub fn extensions(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter(|(kind, _)| *kind == 0)
            .filter_map(|(_, rule)| plain_extension(rule))
            .collect()
    }
}

fn plain_extension(rule: &str) -> Option<String> {
    let mut out = String::from(".");
    let mut chars = rule.strip_prefix("*.")?.chars();
    while let Some(c) = chars.next() {
        match c {
            // `[pP]` is how toolkits spell a case-insensitive letter.
            '[' => {
                let set: Vec<char> = chars.by_ref().take_while(|&c| c != ']').collect();
                match set[..] {
                    [a, b] if a.eq_ignore_ascii_case(&b) => out.push(a.to_ascii_lowercase()),
                    _ => return None,
                }
            }
            '*' | '?' | '{' => return None,
            c => out.push(c),
        }
    }
    (out.len() > 1).then_some(out)
}

/// Extra control requested by the app. No options means a check box.
#[derive(Debug, Clone)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub options: Vec<(String, String)>,
    pub initial: String,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub mode: Mode,
    pub app_id: String,
    pub parent: String,
    pub title: String,
    pub accept_label: Option<String>,
    pub modal: bool,
    pub filters: Vec<Filter>,
    pub current_filter: Option<Filter>,
    pub choices: Vec<Choice>,
    pub name: Option<String>,
    pub folder: Option<PathBuf>,
    pub files: Vec<String>,
}

impl Request {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            app_id: String::new(),
            parent: String::new(),
            title: String::new(),
            accept_label: None,
            modal: true,
            filters: Vec::new(),
            current_filter: None,
            choices: Vec::new(),
            name: None,
            folder: None,
            files: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Selection {
    pub paths: Vec<PathBuf>,
    pub choices: Vec<(String, String)>,
    pub filter: Option<Filter>,
}

/// `None` means the user cancelled.
pub type Outcome = Option<Selection>;

#[cfg(test)]
mod tests {
    use super::*;

    fn f(rules: &[(u32, &str)]) -> Filter {
        Filter {
            name: "f".into(),
            rules: rules.iter().map(|(k, r)| (*k, r.to_string())).collect(),
        }
    }

    #[test]
    fn matches_rules() {
        assert!(f(&[(0, "*.png")]).matches("A.PNG", "image/png"));
        assert!(f(&[(0, "*.[pP][nN][gG]")]).matches("a.PnG", ""));
        assert!(!f(&[(0, "*.png")]).matches("a.jpg", "image/jpeg"));
        assert!(f(&[(0, "*")]).matches(".x", ""));
        assert!(f(&[(1, "image/*")]).matches("x", "image/webp"));
        assert!(!f(&[(1, "image/*")]).matches("x", "text/plain"));
        assert!(f(&[(1, "text/plain")]).matches("x.py", "text/x-python"));
    }

    #[test]
    fn reads_extensions() {
        let e = f(&[(0, "*.[jJ][pP][gG]"), (0, "*.jpeg"), (0, "*"), (0, "*.ab?"), (1, "image/png")]);
        assert_eq!(e.extensions(), [".jpg", ".jpeg"]);
    }
}
