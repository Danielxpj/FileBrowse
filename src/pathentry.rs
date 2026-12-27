//! Location entry: type or paste any path, with folder completion.
use crate::pathutil::{self, Suggestion};
use gtk::glib::{self, clone};
use gtk::{gdk, gio, pango, prelude::*};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Gets the text and whether the user confirmed it, as opposed to just pasting.
type OnGo = Box<dyn Fn(&str, bool)>;

pub struct PathEntry {
    pub entry: gtk::Entry,
    popover: gtk::Popover,
    list: gtk::ListBox,
    items: RefCell<Vec<Suggestion>>,
    base: RefCell<PathBuf>,
    /// Whether to also suggest files.
    files: bool,
    generation: Cell<u64>,
    /// Set while the text is changed by the program.
    quiet: Cell<bool>,
    pasted: Cell<bool>,
    pasted_text: RefCell<String>,
    /// The window lost focus while a path was being typed.
    kept: Cell<bool>,
    on_go: RefCell<Option<OnGo>>,
}

impl PathEntry {
    pub fn new(files: bool) -> Rc<Self> {
        let entry = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text(crate::i18n::t("Type or paste a path", "Escribe o pega una ruta"))
            .tooltip_text(crate::i18n::t("Location (Ctrl+L)", "Ubicación (Ctrl+L)"))
            .input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::NO_EMOJI)
            .css_classes(["fb-path"])
            .build();
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).can_focus(false).build();
        let popover = gtk::Popover::builder()
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .position(gtk::PositionType::Bottom)
            .child(&list)
            .css_classes(["fb-suggest"])
            .build();
        popover.set_parent(&entry);
        let this = Rc::new(Self {
            entry,
            popover,
            list,
            items: RefCell::default(),
            base: RefCell::new("/".into()),
            files,
            generation: Cell::new(0),
            quiet: Cell::new(false),
            pasted: Cell::new(false),
            pasted_text: RefCell::default(),
            kept: Cell::new(false),
            on_go: RefCell::default(),
        });
        this.connect();
        this
    }

    fn connect(self: &Rc<Self>) {
        self.entry.connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.entry.remove_css_class("error");
                if !this.quiet.get() {
                    this.suggest();
                }
            }
        ));
        // Replacing the whole text by an existing folder goes there at once.
        if let Some(text) = self.entry.delegate().and_downcast::<gtk::Text>() {
            text.connect_paste_clipboard(clone!(
                #[weak(rename_to = this)]
                self,
                move |text| {
                    let all = text.selection_bounds().is_some_and(|(a, b)| a == 0 && b == i32::from(text.text_length()));
                    this.pasted.set(all || text.text_length() == 0);
                }
            ));
        }

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, state| this.key(key, state)
        ));
        self.entry.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if this.kept.replace(false) {
                    return;
                }
                // After the click that focused it has placed the cursor.
                glib::idle_add_local_once(clone!(
                    #[weak]
                    this,
                    move || {
                        if this.entry.selection_bounds().is_none() && !this.popover.is_visible() {
                            this.entry.select_region(0, -1);
                        }
                    }
                ));
            }
        ));
        focus.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.close();
                // Going to another window, say to copy something, is not leaving.
                let window = this.entry.root().and_downcast::<gtk::Window>();
                let here = window.and_then(|w| gtk::prelude::GtkWindowExt::focus(&w));
                if here.is_some() && here == this.entry.delegate().and_then(|d| d.dynamic_cast::<gtk::Widget>().ok()) {
                    this.kept.set(true);
                } else {
                    this.reset();
                }
            }
        ));
        self.entry.add_controller(focus);

        self.list.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| this.accept(row.index())
        ));
    }

    pub fn connect_go(&self, f: impl Fn(&str, bool) + 'static) {
        self.on_go.replace(Some(Box::new(f)));
    }

    /// Shows `folder` and completes relative paths from it.
    /// After a paste (`typing_on`), text typed in the meantime is left alone.
    pub fn set_folder(&self, folder: &Path, typing_on: bool) {
        self.base.replace(folder.to_path_buf());
        if !typing_on || self.entry.text() == *self.pasted_text.borrow() {
            self.reset();
        }
    }

    fn reset(&self) {
        self.set_text(&pathutil::display_folder(&self.base.borrow()));
    }

    fn set_text(&self, text: &str) {
        self.quiet.set(true);
        self.entry.set_text(text);
        self.entry.set_position(-1);
        self.quiet.set(false);
    }

    /// Focuses the entry; `start` replaces its text, as when `/` was typed elsewhere.
    pub fn focus(&self, start: Option<&str>) {
        // Typing goes on after `start`, so it must not end up selected.
        self.kept.set(start.is_some() && !self.has_inner_focus());
        self.entry.grab_focus();
        match start {
            Some(s) => {
                self.entry.set_text(s);
                self.entry.set_position(-1);
            }
            None => self.entry.select_region(0, -1),
        }
    }

    pub fn suggesting(&self) -> bool {
        self.popover.is_visible()
    }

    pub fn close(&self) {
        self.generation.set(self.generation.get() + 1);
        self.popover.popdown();
    }

    pub fn dispose(&self) {
        self.close();
        self.on_go.take();
        self.popover.unparent();
    }

    fn go(&self, text: &str, confirmed: bool) {
        self.close();
        if let Some(f) = &*self.on_go.borrow() {
            f(text, confirmed);
        }
    }

    fn accept(&self, index: i32) {
        let picked = usize::try_from(index).ok().and_then(|i| self.items.borrow().get(i).cloned());
        if let Some(s) = picked {
            self.go(&s.path.to_string_lossy(), true);
        }
    }

    fn suggest(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let text = self.entry.text().to_string();
        let base = self.base.borrow().clone();
        let files = self.files;
        let pasted = self.pasted.replace(false);
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let result = gio::spawn_blocking(move || {
                    let folder = pasted && pathutil::parse_input(&text, &base).is_some_and(|p| p.is_dir());
                    let found = if folder { Vec::new() } else { pathutil::complete(&text, &base, files, 9) };
                    (folder, text, found)
                })
                .await;
                let Ok((folder, text, found)) = result else { return };
                if this.generation.get() != generation {
                    return;
                }
                if folder {
                    this.pasted_text.replace(text.clone());
                    this.go(&text, false);
                } else {
                    this.show(found);
                }
            }
        ));
    }

    fn show(&self, found: Vec<Suggestion>) {
        self.list.remove_all();
        for s in &found {
            let icon = if s.is_dir {
                crate::places::symbolic_icon(&s.path)
            } else {
                gio::ThemedIcon::new("text-x-generic-symbolic").upcast()
            };
            let name = s.path.file_name().unwrap_or_default().to_string_lossy();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&gtk::Image::from_gicon(&icon));
            row.append(
                &gtk::Label::builder()
                    .label(&*name)
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::Middle)
                    .max_width_chars(60)
                    .build(),
            );
            self.list.append(&row);
        }
        self.list.unselect_all();
        let empty = found.is_empty();
        self.items.replace(found);
        if empty || !self.entry.has_focus() && !self.has_inner_focus() {
            self.popover.popdown();
        } else {
            self.popover.set_size_request(self.entry.width().min(520), -1);
            self.popover.set_halign(gtk::Align::Start);
            self.popover.popup();
            // An open popover keeps its size until presented again.
            self.popover.present();
        }
    }

    fn has_inner_focus(&self) -> bool {
        self.entry.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
    }

    fn key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        if state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
            return Proceed;
        }
        let open = self.popover.is_visible();
        let selected = self.list.selected_row().map(|r| r.index());
        match key {
            gdk::Key::Return | gdk::Key::KP_Enter => {
                match selected.filter(|_| open) {
                    Some(i) => self.accept(i),
                    None => self.go(&self.entry.text(), true),
                }
                Stop
            }
            gdk::Key::Escape if open => {
                self.close();
                Stop
            }
            gdk::Key::Down | gdk::Key::Up if open => {
                let count = self.items.borrow().len() as i32;
                let step = if key == gdk::Key::Down { 1 } else { -1 };
                let next = match selected {
                    None if step > 0 => 0,
                    None => count - 1,
                    Some(i) => (i + step).rem_euclid(count.max(1)),
                };
                self.list.select_row(self.list.row_at_index(next).as_ref());
                Stop
            }
            gdk::Key::Tab if open => {
                self.complete(selected);
                Stop
            }
            _ => Proceed,
        }
    }

    /// Tab: take the highlighted or only suggestion, else the shared prefix.
    fn complete(self: &Rc<Self>, selected: Option<i32>) {
        let items = self.items.borrow();
        let picked = match (selected, items.len()) {
            (Some(i), _) => items.get(i as usize),
            (None, 1) => items.first(),
            _ => None,
        };
        let text = match picked {
            Some(s) if s.is_dir => pathutil::display_folder(&s.path),
            Some(s) => s.path.to_string_lossy().into_owned(),
            None => {
                let typed = self.entry.text().to_string();
                let cut = typed.rfind('/').map_or(0, |i| i + 1);
                let prefix = pathutil::common_prefix(&items);
                if prefix.chars().count() <= typed[cut..].chars().count() {
                    return;
                }
                format!("{}{prefix}", &typed[..cut])
            }
        };
        drop(items);
        self.entry.set_text(&text);
        self.entry.set_position(-1);
    }
}
