mod dialog;
mod fs;
mod i18n;
mod item;
mod pathentry;
mod pathutil;
mod places;
mod portal;
mod request;
mod state;
mod thumbs;
mod tile;

use gtk::glib;
use request::{Filter, Mode, Request};

pub const APP_ID: &str = "io.github.filebrowse.FileBrowse";

const HELP: &str = "\
FileBrowse - save/open file dialog

Usage:
  filebrowse --portal                 run as xdg-desktop-portal backend
  filebrowse --save [NAME]            ask where to save; prints the path
  filebrowse --open                   pick a file; prints its path
Options:
  --folder DIR     start in DIR
  --title TEXT     window title
  --filter GLOB    only show matching files, e.g. '*.png' (repeatable)
  --multiple       with --open: allow several files
  --directory      with --open: pick a folder
Exit status is 1 when cancelled.";

fn main() -> glib::ExitCode {
    // This process serves the portal, so waiting on the portal for settings
    // could deadlock at login. Read them directly instead.
    // SAFETY: no other thread exists yet.
    unsafe {
        std::env::set_var("ADW_DISABLE_PORTAL", "1");
        let debug = std::env::var("GDK_DEBUG").map(|d| d + ",").unwrap_or_default();
        std::env::set_var("GDK_DEBUG", debug + "no-portals");
    }

    let mut args = std::env::args().skip(1).peekable();
    let mut request = Request::new(Mode::Save);
    let (mut serve, mut chosen) = (false, false);
    let (mut multiple, mut directory) = (false, false);
    while let Some(arg) = args.next() {
        let mut value = || args.next_if(|a| !a.starts_with("--"));
        match arg.as_str() {
            "--portal" => serve = true,
            "--save" => {
                request.name = value();
                chosen = true;
            }
            "--open" => {
                request.mode = Mode::Open { multiple: false, directory: false };
                chosen = true;
            }
            "--folder" => request.folder = value().and_then(|v| std::path::absolute(v).ok()),
            "--title" => request.title = value().unwrap_or_default(),
            "--filter" => request.filters.extend(value().map(|g| Filter { name: g.clone(), rules: vec![(0, g)] })),
            "--multiple" => multiple = true,
            "--directory" => directory = true,
            "--version" => {
                println!("filebrowse {}", env!("CARGO_PKG_VERSION"));
                return glib::ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return glib::ExitCode::SUCCESS;
            }
            other => {
                eprintln!("filebrowse: unknown option {other}\n\n{HELP}");
                return glib::ExitCode::from(2);
            }
        }
    }
    if !serve && !chosen {
        println!("{HELP}");
        return glib::ExitCode::from(2);
    }

    glib::set_prgname(Some(APP_ID));
    glib::set_application_name("FileBrowse");
    if let Err(e) = adw::init() {
        eprintln!("filebrowse: cannot open the display: {e}");
        return glib::ExitCode::FAILURE;
    }
    dialog::load_css();

    if serve {
        return portal::serve();
    }
    if let Mode::Open { .. } = request.mode {
        request.mode = Mode::Open { multiple, directory };
    }
    let main_loop = glib::MainLoop::new(None, false);
    let code = std::rc::Rc::new(std::cell::Cell::new(1));
    let _dialog = dialog::Dialog::open(
        request,
        glib::clone!(
            #[strong]
            main_loop,
            #[strong]
            code,
            move |outcome| {
                if let Some(selection) = outcome {
                    for path in selection.paths {
                        println!("{}", path.display());
                    }
                    code.set(0);
                }
                main_loop.quit();
            }
        ),
    );
    main_loop.run();
    glib::ExitCode::from(code.get())
}
