//! Minimal English/Spanish interface strings, chosen once from the environment.
use std::sync::OnceLock;

static SPANISH: OnceLock<bool> = OnceLock::new();

fn detect() -> bool {
    for var in ["FILEBROWSE_LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(var)
            && !v.is_empty()
        {
            return v.starts_with("es");
        }
    }
    false
}

pub fn spanish() -> bool {
    *SPANISH.get_or_init(detect)
}

/// Picks the English or Spanish text.
pub fn t(en: &'static str, es: &'static str) -> &'static str {
    if spanish() { es } else { en }
}

/// Like [`t`], replacing each `{}` in order.
pub fn tf(en: &'static str, es: &'static str, args: &[&str]) -> String {
    let mut parts = t(en, es).split("{}");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (i, part) in parts.enumerate() {
        out.push_str(args.get(i).copied().unwrap_or_default());
        out.push_str(part);
    }
    out
}
