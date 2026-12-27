//! The dialog window.
use crate::fs::{self, Entry};
use crate::i18n::{t, tf};
use crate::item::FileItem;
use crate::pathentry::PathEntry;
use crate::pathutil::{self, NameProblem, Target, Want};
use crate::places;
use crate::request::{Filter, Mode, Outcome, Request, Selection};
use crate::state::{self, SortKey, ZOOMS};
use crate::tile::Tile;
use adw::prelude::*;
use gtk::glib::{self, clone};
use gtk::{gdk, gio, pango};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const SEARCH_LIMIT: usize = 2000;
/// Characters FAT and exFAT do not accept in names.
const FAT_REFUSED: &[char] = &['<', '>', ':', '"', '\\', '|', '?', '*'];

type Done = Box<dyn FnOnce(Outcome)>;
/// Reads the current value of an app-supplied control.
type ChoiceReader = Box<dyn Fn() -> String>;

thread_local! {
    /// Keeps dialogs alive while they are on screen.
    static OPEN: RefCell<Vec<Rc<Dialog>>> = const { RefCell::new(Vec::new()) };
}

pub fn load_css() {
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

#[derive(Clone)]
enum SideRow {
    Folder(PathBuf),
    Volume(gio::Volume),
}

/// How to treat a name that is already taken.
#[derive(Clone, Copy, PartialEq)]
enum Existing {
    Ask,
    Replace,
    KeepBoth,
}

/// What the primary button does right now.
#[derive(Clone, PartialEq, Default)]
enum Primary {
    #[default]
    Disabled,
    Save,
    KeepBoth,
    /// The name field holds a path or a folder name.
    GoTo(String),
    Open,
}

/// What to do once a folder has loaded.
#[derive(Default, Clone)]
struct After {
    select: Option<PathBuf>,
    name: Option<String>,
    /// Do not add to the back history.
    replay: bool,
    fallback: bool,
    /// Leave the focus in the location entry: the user may type on.
    keep_focus: bool,
    /// Fallbacks tried so far.
    tries: u8,
}

struct Widgets {
    split: adw::OverlaySplitView,
    toasts: adw::ToastOverlay,
    back: gtk::Button,
    forward: gtk::Button,
    up: gtk::Button,
    crumbs: gtk::Box,
    crumb_scroll: gtk::ScrolledWindow,
    spinner: adw::Spinner,
    pin: gtk::ToggleButton,
    banner: adw::Banner,
    search_bar: gtk::SearchBar,
    search: gtk::SearchEntry,
    view_toggle: gtk::Button,
    pages: gtk::Stack,
    grid: gtk::GridView,
    list: gtk::ColumnView,
    empty: adw::StatusPage,
    side: gtk::ListBox,
    name: gtk::Entry,
    filter: gtk::DropDown,
    clash_tile: Tile,
    status: gtk::Label,
    detail: gtk::Label,
    fix: gtk::Button,
    replace: gtk::Button,
    primary: gtk::Button,
}

pub struct Dialog {
    req: Request,
    win: adw::Window,
    w: Widgets,
    path: Rc<PathEntry>,
    store: gio::ListStore,
    selection: gtk::SelectionModel,
    actions: gio::SimpleActionGroup,
    choices: RefCell<Vec<(String, ChoiceReader)>>,
    done: RefCell<Option<Done>>,

    folder: RefCell<PathBuf>,
    writable: Cell<bool>,
    free: Cell<Option<u64>>,
    all: RefCell<Vec<FileItem>>,
    by_name: RefCell<HashMap<String, FileItem>>,
    found: RefCell<Vec<FileItem>>,
    back: RefCell<Vec<PathBuf>>,
    forward: RefCell<Vec<PathBuf>>,
    side_rows: RefCell<Vec<(SideRow, &'static str)>>,
    side_quiet: Cell<bool>,
    loading: Cell<bool>,
    accepting: Cell<bool>,
    generation: Cell<u64>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    reload_due: Cell<bool>,
    volumes: gio::VolumeMonitor,
    volume_handlers: RefCell<Vec<glib::SignalHandlerId>>,
    search_cancel: RefCell<Arc<AtomicBool>>,
    primary: RefCell<Primary>,
    context: RefCell<Option<FileItem>>,
    /// Folder the banner offers to create, and the file name to use in it.
    missing: RefCell<Option<(PathBuf, Option<String>)>>,
    /// File shown even if hidden or filtered out, because it was asked for by path.
    forced: RefCell<Option<PathBuf>>,
    /// Name to return to after one was taken over from a selected file.
    own_name: RefCell<Option<String>>,
    /// Set while the selection changes without the user choosing a file.
    reselecting: Cell<bool>,
    /// Set while the program writes the name.
    naming: Cell<bool>,
    searching: Cell<bool>,
    fat: Cell<bool>,
    pin_quiet: Cell<bool>,
    menu: gtk::PopoverMenu,
    filter_index: Cell<usize>,
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).build()
}

fn narrower_than(width: f64) -> adw::Breakpoint {
    let kind = adw::BreakpointConditionLengthType::MaxWidth;
    adw::Breakpoint::new(adw::BreakpointCondition::new_length(kind, width, adw::LengthUnit::Sp))
}

/// Drop-down whose button shortens long labels; the open list shows them whole.
fn drop_down(labels: &[&str]) -> gtk::DropDown {
    let factory = |shorten: bool| {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, li| {
            let label = gtk::Label::builder().xalign(0.0).build();
            if shorten {
                label.set_ellipsize(pango::EllipsizeMode::End);
                label.set_width_chars(4);
                label.set_max_width_chars(22);
            }
            if let Some(li) = li.downcast_ref::<gtk::ListItem>() {
                li.set_child(Some(&label));
            }
        });
        factory.connect_bind(|_, li| {
            let Some(li) = li.downcast_ref::<gtk::ListItem>() else { return };
            if let (Some(text), Some(label)) =
                (li.item().and_downcast::<gtk::StringObject>(), li.child().and_downcast::<gtk::Label>())
            {
                label.set_label(&text.string());
            }
        });
        factory
    };
    let drop = gtk::DropDown::from_strings(labels);
    drop.set_factory(Some(&factory(true)));
    drop.set_list_factory(Some(&factory(false)));
    drop
}

fn item_at(object: Option<glib::Object>) -> Option<FileItem> {
    object.and_downcast()
}

impl Dialog {
    pub fn open(req: Request, done: impl FnOnce(Outcome) + 'static) -> Rc<Self> {
        crate::thumbs::refresh_mounts();
        let prefs = state::get();
        let save = matches!(req.mode, Mode::Save);
        let store = gio::ListStore::new::<FileItem>();
        let selection: gtk::SelectionModel = if matches!(req.mode, Mode::Open { multiple: true, .. }) {
            gtk::MultiSelection::new(Some(store.clone())).upcast()
        } else {
            let s = gtk::SingleSelection::new(Some(store.clone()));
            s.set_autoselect(false);
            s.set_can_unselect(true);
            s.set_selected(gtk::INVALID_LIST_POSITION);
            s.upcast()
        };

        let title = if req.title.is_empty() { heading(req.mode).to_owned() } else { req.title.clone() };
        let win = adw::Window::builder()
            .title(title)
            .default_width(prefs.width)
            .default_height(prefs.height)
            .width_request(500)
            .height_request(380)
            .modal(req.modal)
            .build();
        // Dialogs of different apps must not block each other.
        gtk::WindowGroup::new().add_window(&win);

        let path = PathEntry::new(!matches!(req.mode, Mode::Open { directory: true, .. } | Mode::SaveMany));
        let labels: Vec<&str> = req.filters.iter().map(|f| f.name.as_str()).collect();
        let w = Widgets {
            split: adw::OverlaySplitView::builder()
                .min_sidebar_width(190.0)
                .max_sidebar_width(240.0)
                .sidebar_width_fraction(0.22)
                .build(),
            toasts: adw::ToastOverlay::new(),
            back: icon_button("go-previous-symbolic", t("Back (Alt+Left)", "Atrás (Alt+Izquierda)")),
            forward: icon_button("go-next-symbolic", t("Forward (Alt+Right)", "Adelante (Alt+Derecha)")),
            up: icon_button("go-up-symbolic", t("Parent folder (Alt+Up)", "Carpeta superior (Alt+Arriba)")),
            crumbs: gtk::Box::builder().css_classes(["fb-crumbs"]).build(),
            crumb_scroll: gtk::ScrolledWindow::builder()
                .vscrollbar_policy(gtk::PolicyType::Never)
                .hscrollbar_policy(gtk::PolicyType::External)
                .hexpand(true)
                .build(),
            spinner: adw::Spinner::builder().visible(false).build(),
            pin: gtk::ToggleButton::builder()
                .icon_name("view-pin-symbolic")
                .tooltip_text(t("Pin this folder to the sidebar (Ctrl+D)", "Fijar esta carpeta en la barra lateral (Ctrl+D)"))
                .css_classes(["flat"])
                .build(),
            banner: adw::Banner::builder().button_label(t("Create folder", "Crear carpeta")).build(),
            search_bar: gtk::SearchBar::new(),
            search: gtk::SearchEntry::builder()
                .placeholder_text(t("Search here and in subfolders", "Buscar aquí y en subcarpetas"))
                .hexpand(true)
                .build(),
            view_toggle: gtk::Button::new(),
            pages: gtk::Stack::builder().vexpand(true).build(),
            grid: gtk::GridView::builder()
                .model(&selection)
                .max_columns(24)
                .min_columns(1)
                .css_classes(["fb-files"])
                .build(),
            list: gtk::ColumnView::builder().model(&selection).css_classes(["fb-files", "data-table"]).build(),
            empty: adw::StatusPage::new(),
            side: gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build(),
            name: gtk::Entry::builder().hexpand(true).css_classes(["name"]).activates_default(false).build(),
            filter: drop_down(&labels),
            clash_tile: Tile::new(40),
            status: gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(pango::EllipsizeMode::Middle)
                .css_classes(["status"])
                .build(),
            detail: gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::Middle)
                .css_classes(["status", "idle"])
                .visible(false)
                .build(),
            fix: gtk::Button::builder().css_classes(["flat"]).visible(false).build(),
            replace: gtk::Button::builder()
                .label(t("Replace", "Reemplazar"))
                .css_classes(["destructive-action"])
                .visible(false)
                .build(),
            primary: gtk::Button::builder().css_classes(["suggested-action"]).build(),
        };

        // Apps may send a current filter that is not in the list.
        let filter_index = req
            .current_filter
            .as_ref()
            .and_then(|c| req.filters.iter().position(|f| f == c).or_else(|| req.filters.iter().position(|f| f.name == c.name)))
            .unwrap_or(0);

        let this = Rc::new(Self {
            req,
            win,
            w,
            path,
            store,
            selection,
            actions: gio::SimpleActionGroup::new(),
            choices: RefCell::default(),
            done: RefCell::new(Some(Box::new(done))),
            folder: RefCell::new("/".into()),
            writable: Cell::new(false),
            free: Cell::new(None),
            all: RefCell::default(),
            by_name: RefCell::default(),
            found: RefCell::default(),
            back: RefCell::default(),
            forward: RefCell::default(),
            side_rows: RefCell::default(),
            side_quiet: Cell::new(false),
            loading: Cell::new(true),
            accepting: Cell::new(false),
            generation: Cell::new(0),
            monitor: RefCell::default(),
            reload_due: Cell::new(false),
            volumes: gio::VolumeMonitor::get(),
            volume_handlers: RefCell::default(),
            search_cancel: RefCell::default(),
            primary: RefCell::default(),
            context: RefCell::default(),
            missing: RefCell::default(),
            forced: RefCell::default(),
            own_name: RefCell::default(),
            reselecting: Cell::new(false),
            naming: Cell::new(false),
            searching: Cell::new(false),
            fat: Cell::new(false),
            pin_quiet: Cell::new(false),
            menu: gtk::PopoverMenu::from_model(None::<&gio::Menu>),
            filter_index: Cell::new(filter_index),
        });
        this.w.filter.set_selected(filter_index as u32);
        this.build();
        this.add_actions();
        this.connect();
        this.attach_parent();
        this.fill_sidebar();
        OPEN.with_borrow_mut(|o| o.push(this.clone()));

        let start = this.start_folder();
        if let Some(name) = &this.req.name {
            this.write_name(name);
        }
        this.go(start, After { fallback: true, replay: true, ..After::default() });
        this.refresh();
        this.win.present();
        if save {
            this.w.name.grab_focus();
            this.select_stem();
        }
        this
    }

    fn start_folder(&self) -> PathBuf {
        let last = state::get().last_by_app.get(&self.req.app_id).cloned();
        self.req.folder.clone().or(last).unwrap_or_else(places::downloads)
    }

    fn saving(&self) -> bool {
        self.req.mode == Mode::Save
    }

    fn picks_folder(&self) -> bool {
        matches!(self.req.mode, Mode::SaveMany | Mode::Open { directory: true, .. })
    }

    // ---- construction -------------------------------------------------

    fn build(self: &Rc<Self>) {
        let w = &self.w;

        let header = adw::HeaderBar::new();
        let sidebar_toggle = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text(t("Sidebar", "Barra lateral"))
            .active(true)
            .build();
        w.split.bind_property("show-sidebar", &sidebar_toggle, "active").bidirectional().sync_create().build();
        let nav = gtk::Box::builder().css_classes(["linked"]).build();
        nav.append(&w.back);
        nav.append(&w.forward);
        nav.append(&w.up);
        header.pack_start(&sidebar_toggle);
        header.pack_start(&nav);
        header.set_title_widget(Some(&self.path.entry));

        let search_toggle = gtk::ToggleButton::builder()
            .icon_name("edit-find-symbolic")
            .tooltip_text(t("Search (Ctrl+F)", "Buscar (Ctrl+F)"))
            .build();
        w.search_bar.bind_property("search-mode-enabled", &search_toggle, "active").bidirectional().sync_create().build();
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(t("View options", "Opciones de vista"))
            .menu_model(&view_menu())
            .build();
        header.pack_end(&menu);
        header.pack_end(&w.view_toggle);
        header.pack_end(&search_toggle);

        let toolbar = gtk::Box::builder().spacing(4).css_classes(["fb-toolbar"]).build();
        w.crumb_scroll.set_child(Some(&w.crumbs));
        toolbar.append(&w.crumb_scroll);
        toolbar.append(&w.spinner);
        toolbar.append(&w.pin);
        let new_folder = icon_button("folder-new-symbolic", t("New folder (Ctrl+Shift+N)", "Carpeta nueva (Ctrl+Mayús+N)"));
        new_folder.add_css_class("flat");
        new_folder.set_action_name(Some("dlg.new-folder"));
        toolbar.append(&new_folder);

        let clamp = adw::Clamp::builder().maximum_size(520).child(&w.search).build();
        w.search_bar.set_child(Some(&clamp));
        w.search_bar.connect_entry(&w.search);

        self.build_grid();
        self.build_list();
        let scroll = |child: &gtk::Widget| {
            gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(child).build()
        };
        w.pages.add_named(&scroll(w.grid.upcast_ref()), Some("grid"));
        w.pages.add_named(&scroll(w.list.upcast_ref()), Some("list"));
        w.pages.add_named(&w.empty, Some("empty"));

        let view = adw::ToolbarView::builder().bottom_bar_style(adw::ToolbarStyle::RaisedBorder).build();
        view.add_top_bar(&header);
        view.add_top_bar(&toolbar);
        view.add_top_bar(&w.search_bar);
        view.add_top_bar(&w.banner);
        view.set_content(Some(&w.pages));
        // Of the breakpoints that match, the last one added counts.
        let narrow = narrower_than(760.0);
        narrow.add_setter(&w.split, "collapsed", Some(&true.to_value()));
        self.win.add_breakpoint(narrow);
        view.add_bottom_bar(&self.build_footer());

        let side_view = adw::ToolbarView::new();
        side_view.add_top_bar(
            &adw::HeaderBar::builder()
                .show_end_title_buttons(false)
                .title_widget(&adw::WindowTitle::new(heading(self.req.mode), &self.app_name()))
                .build(),
        );
        side_view.set_content(Some(
            &gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&w.side).build(),
        ));
        w.split.set_sidebar(Some(&side_view));
        w.split.set_content(Some(&view));
        w.toasts.set_child(Some(&w.split));
        self.win.set_content(Some(&w.toasts));

        self.show_view();
    }

    fn app_name(&self) -> String {
        let id = &self.req.app_id;
        if id.is_empty() {
            return String::new();
        }
        gio_unix::DesktopAppInfo::new(&format!("{id}.desktop")).map_or_else(String::new, |a| a.name().into())
    }

    fn build_footer(self: &Rc<Self>) -> gtk::Widget {
        let w = &self.w;
        let footer = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .css_classes(["fb-footer"])
            .build();
        let has_filters = !self.req.filters.is_empty() && !self.picks_folder();
        w.filter.set_visible(has_filters);
        w.filter.set_tooltip_text(Some(t("File type", "Tipo de archivo")));

        if self.saving() {
            let row = gtk::Box::builder().spacing(10).build();
            let label = gtk::Label::builder().label(t("_Name", "_Nombre")).use_underline(true).mnemonic_widget(&w.name).build();
            row.append(&label);
            row.append(&w.name);
            row.append(&w.filter);
            footer.append(&row);
        }
        if !self.req.choices.is_empty() {
            footer.append(&self.build_choices());
        }

        let row = gtk::Box::builder().spacing(8).build();
        w.clash_tile.set_visible(false);
        let info = gtk::Box::builder().spacing(8).hexpand(true).build();
        info.append(&w.clash_tile);
        let texts = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .spacing(2)
            .hexpand(true)
            .height_request(40)
            .build();
        w.status.set_vexpand(true);
        texts.append(&w.status);
        texts.append(&w.detail);
        info.append(&texts);
        info.append(&w.fix);
        row.append(&info);
        let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).build();
        if !self.saving() {
            buttons.append(&w.filter);
        }
        let cancel = gtk::Button::with_mnemonic(t("_Cancel", "_Cancelar"));
        cancel.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.finish(None)
        ));
        buttons.append(&cancel);
        buttons.append(&w.replace);
        buttons.append(&w.primary);
        row.append(&buttons);
        for b in [&cancel, &w.replace, &w.primary] {
            b.set_valign(gtk::Align::Center);
        }
        footer.append(&row);
        // Narrow windows get the buttons below the text.
        let compact = narrower_than(640.0);
        compact.add_setter(&row, "orientation", Some(&gtk::Orientation::Vertical.to_value()));
        compact.add_setter(&w.split, "collapsed", Some(&true.to_value()));
        self.win.add_breakpoint(compact);
        footer.upcast()
    }

    fn build_choices(&self) -> gtk::Widget {
        let flow = adw::WrapBox::builder().child_spacing(16).line_spacing(8).build();
        let mut readers = self.choices.borrow_mut();
        for c in &self.req.choices {
            if c.options.is_empty() {
                let check = gtk::CheckButton::with_mnemonic(&c.label);
                check.set_active(c.initial == "true");
                flow.append(&check);
                readers.push((c.id.clone(), Box::new(move || check.is_active().to_string())));
            } else {
                let names: Vec<&str> = c.options.iter().map(|(_, l)| l.as_str()).collect();
                let drop = drop_down(&names);
                if let Some(i) = c.options.iter().position(|(id, _)| *id == c.initial) {
                    drop.set_selected(i as u32);
                }
                let label = gtk::Label::builder().label(&c.label).use_underline(true).mnemonic_widget(&drop).build();
                let pair = gtk::Box::builder().spacing(6).build();
                pair.append(&label);
                pair.append(&drop);
                flow.append(&pair);
                let ids: Vec<String> = c.options.iter().map(|(id, _)| id.clone()).collect();
                readers.push((c.id.clone(), Box::new(move || ids.get(drop.selected() as usize).cloned().unwrap_or_default())));
            }
        }
        flow.upcast()
    }

    /// Right-click menu and tooltip shared by grid cells and list rows.
    fn prepare_cell(self: &Rc<Self>, cell: &gtk::Widget, li: &gtk::ListItem) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            li,
            move |gesture, _, x, y| {
                let Some(item) = item_at(li.item()) else { return };
                gesture.set_state(gtk::EventSequenceState::Claimed);
                // When saving, selecting would take over the file's name.
                if !this.saving() && !this.selection.is_selected(li.position()) {
                    this.selection.select_item(li.position(), true);
                }
                if let Some(cell) = gesture.widget() {
                    this.popup_menu(&cell, x, y, Some(item));
                }
            }
        ));
        cell.add_controller(click);
    }

    fn popup_menu(self: &Rc<Self>, at: &gtk::Widget, x: f64, y: f64, item: Option<FileItem>) {
        let menu = gio::Menu::new();
        if let Some(item) = &item {
            let first = gio::Menu::new();
            if item.entry().is_dir {
                first.append(Some(t("Open", "Abrir")), Some("dlg.enter"));
                let pinned = places::is_bookmarked(&item.entry().path);
                let label = if pinned { t("Unpin", "Dejar de fijar") } else { t("Pin to sidebar", "Fijar en la barra lateral") };
                first.append(Some(label), Some("dlg.pin-item"));
            }
            first.append(Some(t("Copy path", "Copiar ruta")), Some("dlg.copy-path"));
            menu.append_section(None, &first);
            let second = gio::Menu::new();
            second.append(Some(t("Rename…", "Renombrar…")), Some("dlg.rename"));
            second.append(Some(t("Move to trash", "Mover a la papelera")), Some("dlg.trash"));
            menu.append_section(None, &second);
        } else {
            menu.append(Some(t("New folder…", "Carpeta nueva…")), Some("dlg.new-folder"));
            menu.append(Some(t("Copy folder path", "Copiar ruta de la carpeta")), Some("dlg.copy-path"));
            menu.append(Some(t("Reload", "Recargar")), Some("dlg.reload"));
        }
        self.context.replace(item);
        let (x, y) = at
            .compute_point(&self.w.pages, &gtk::graphene::Point::new(x as f32, y as f32))
            .map_or((x, y), |p| (p.x() as f64, p.y() as f64));
        self.menu.set_menu_model(Some(&menu));
        self.menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.menu.popup();
        // GTK measures a new model before its separators are styled.
        let menu = self.menu.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(30), move || {
            if menu.is_visible() {
                if let Some(child) = menu.child() {
                    child.queue_resize();
                }
                menu.present();
            }
        });
    }

    fn build_grid(self: &Rc<Self>) {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                let size = state::get().tile();
                let cell = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(6)
                    .css_classes(["fb-cell"])
                    .build();
                let label = gtk::Label::builder()
                    .justify(gtk::Justification::Center)
                    .wrap(true)
                    .wrap_mode(pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(pango::EllipsizeMode::Middle)
                    .max_width_chars(1)
                    .width_request(size + 28)
                    .valign(gtk::Align::Start)
                    .build();
                let place = gtk::Label::builder()
                    .ellipsize(pango::EllipsizeMode::Start)
                    .max_width_chars(1)
                    .css_classes(["where", "caption"])
                    .build();
                cell.append(&Tile::new(size));
                cell.append(&label);
                cell.append(&place);
                this.prepare_cell(cell.upcast_ref(), li);
                li.set_child(Some(&cell));
            }
        ));
        factory.connect_bind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                let (Some(item), Some(cell)) = (item_at(li.item()), li.child()) else { return };
                this.bind_cell(&cell, &item);
                li.set_accessible_label(&item.entry().name);
            }
        ));
        factory.connect_unbind(unbind_cell);
        self.w.grid.set_factory(Some(&factory));
        self.w.grid.set_enable_rubberband(matches!(self.req.mode, Mode::Open { multiple: true, .. }));
        self.w.grid.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, position| this.activate(position)
        ));
    }

    /// Fills a cell made of tile, name and optional location.
    fn bind_cell(&self, cell: &gtk::Widget, item: &FileItem) {
        let entry = item.entry();
        let tile = cell.first_child().and_downcast::<Tile>();
        let label = tile.as_ref().and_then(|t| t.next_sibling()).and_downcast::<gtk::Label>();
        let place = label.as_ref().and_then(|l| l.next_sibling()).and_downcast::<gtk::Label>();
        if let Some(tile) = tile {
            tile.set_item(Some(item));
        }
        if let Some(label) = label {
            label.set_label(&entry.name);
        }
        if let Some(place) = place {
            let folder = self.folder.borrow();
            let parent = entry.path.parent().unwrap_or(Path::new("/"));
            place.set_visible(parent != *folder);
            place.set_label(&parent.strip_prefix(&*folder).unwrap_or(parent).to_string_lossy());
        }
        let details = if entry.is_dir {
            entry.name.clone()
        } else {
            format!("{}\n{} · {}", entry.name, glib::format_size(entry.size), when(entry.mtime))
        };
        cell.set_tooltip_text(Some(&details));
    }

    fn build_list(self: &Rc<Self>) {
        let list = &self.w.list;
        let name = gtk::SignalListItemFactory::new();
        name.connect_setup(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                let row = gtk::Box::builder().spacing(10).css_classes(["fb-row"]).build();
                row.append(&Tile::new(32));
                row.append(&gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::Middle).build());
                row.append(
                    &gtk::Label::builder()
                        .xalign(0.0)
                        .ellipsize(pango::EllipsizeMode::Start)
                        .css_classes(["where", "caption"])
                        .build(),
                );
                this.prepare_cell(row.upcast_ref(), li);
                li.set_child(Some(&row));
            }
        ));
        name.connect_bind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                if let (Some(item), Some(cell)) = (item_at(li.item()), li.child()) {
                    this.bind_cell(&cell, &item);
                }
            }
        ));
        name.connect_unbind(unbind_cell);

        type Text = fn(&Entry) -> String;
        let texts: [(SortKey, &str, Text, i32); 3] = [
            (SortKey::Size, t("Size", "Tamaño"), |e| if e.is_dir { "—".into() } else { glib::format_size(e.size).into() }, 100),
            (SortKey::Type, t("Type", "Tipo"), |e| gio::content_type_get_description(&e.content_type).into(), 180),
            (SortKey::Modified, t("Modified", "Modificado"), |e| when(e.mtime), 150),
        ];
        let column = gtk::ColumnViewColumn::new(Some(t("Name", "Nombre")), Some(name));
        column.set_expand(true);
        column.set_id(Some("name"));
        list.append_column(&column);
        for (key, title, text, width) in texts {
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(|_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                let label = gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::End)
                    .css_classes(["dim", "numeric"])
                    .build();
                li.set_child(Some(&label));
            });
            factory.connect_bind(move |_, li| {
                let li = li.downcast_ref::<gtk::ListItem>().expect("list item");
                if let (Some(item), Some(label)) = (item_at(li.item()), li.child().and_downcast::<gtk::Label>()) {
                    label.set_label(&text(item.entry()));
                }
            });
            let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
            column.set_id(Some(sort_id(key)));
            column.set_fixed_width(width);
            list.append_column(&column);
        }

        // The headers only report what to sort by; `refill` does the sorting.
        let columns = list.columns();
        for column in columns.iter::<gtk::ColumnViewColumn>().flatten() {
            column.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
        }
        let prefs = state::get();
        for column in columns.iter::<gtk::ColumnViewColumn>().flatten() {
            if column.id().as_deref() == Some(sort_id(prefs.sort)) {
                let order = if prefs.descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
                list.sort_by_column(Some(&column), order);
            }
        }
        if let Some(sorter) = list.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            sorter.connect_changed(clone!(
                #[weak(rename_to = this)]
                self,
                move |sorter, _| {
                    let Some(key) = sorter.primary_sort_column().and_then(|c| c.id()).and_then(|id| sort_key(&id)) else {
                        return;
                    };
                    this.set_sort(key, sorter.primary_sort_order() == gtk::SortType::Descending);
                }
            ));
        }
        list.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, position| this.activate(position)
        ));
    }

    fn connect(self: &Rc<Self>) {
        let w = &self.w;
        // Cells are recycled, so the menu hangs on their container.
        self.menu.set_has_arrow(false);
        self.menu.set_halign(gtk::Align::Start);
        self.menu.set_parent(&w.pages);
        self.path.connect_go(clone!(
            #[weak(rename_to = this)]
            self,
            move |text, confirmed| this.open_location(text, confirmed)
        ));
        for (button, action) in [(&w.back, "dlg.back"), (&w.forward, "dlg.forward"), (&w.up, "dlg.up")] {
            button.set_action_name(Some(action));
        }
        w.view_toggle.set_action_name(Some("dlg.toggle-view"));
        w.pin.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if !this.pin_quiet.get() {
                    let folder = this.folder.borrow().clone();
                    this.toggle_pin(&folder);
                }
            }
        ));
        w.banner.connect_button_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if let Some((path, name)) = this.missing.take() {
                    this.create_folder(path, name);
                }
            }
        ));
        self.selection.connect_selection_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| this.selection_changed()
        ));
        w.name.connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if !this.naming.get() {
                    // Typed by hand: this is the user's name now.
                    this.own_name.take();
                }
                this.refresh();
            }
        ));
        // A path pasted over the name is a place to go to.
        if let Some(text) = w.name.delegate().and_downcast::<gtk::Text>() {
            text.connect_paste_clipboard(clone!(
                #[weak(rename_to = this)]
                self,
                move |text| {
                    text.stop_signal_emission_by_name("paste-clipboard");
                    let text = text.clone();
                    glib::spawn_future_local(async move {
                        let Ok(Some(pasted)) = text.clipboard().read_text_future().await else { return };
                        if pathutil::looks_like_path(&pasted) {
                            this.open_location(&pasted, true);
                        } else {
                            text.delete_selection();
                            let mut at = text.position();
                            text.insert_text(pasted.trim_end_matches(['\n', '\r']), &mut at);
                            text.set_position(at);
                        }
                    });
                }
            ));
        }
        w.name.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                // With a clash, Enter only moves to the harmless button.
                if *this.primary.borrow() == Primary::KeepBoth {
                    this.w.primary.grab_focus();
                } else {
                    this.press_primary();
                }
            }
        ));
        w.primary.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.press_primary()
        ));
        w.replace.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.save(Existing::Replace)
        ));
        w.fix.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let name = this.w.name.text();
                if this.fat.get() && name.contains(FAT_REFUSED) {
                    this.set_name(&name.replace(FAT_REFUSED, "_"));
                } else {
                    this.set_name(&format!("{}{}", name.trim_end_matches('.'), this.suggested_ext()));
                }
            }
        ));
        w.filter.connect_selected_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |drop| this.filter_changed(drop.selected() as usize)
        ));
        w.search.connect_search_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.search_changed()
        ));
        w.search_bar.connect_search_mode_enabled_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |bar| {
                if !bar.is_search_mode() {
                    this.w.search.set_text("");
                    this.search_changed();
                }
            }
        ));
        w.search.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if this.store.n_items() > 0 {
                    this.selection.select_item(0, true);
                    this.focus_files(0);
                }
            }
        ));
        w.side.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                let target = this.side_rows.borrow().get(row.index() as usize).map(|r| r.0.clone());
                match target {
                    Some(SideRow::Folder(path)) if !this.side_quiet.get() => {
                        if this.w.split.is_collapsed() {
                            this.w.split.set_show_sidebar(false);
                        }
                        this.go(path, After::default());
                    }
                    Some(SideRow::Volume(volume)) => this.mount(&volume),
                    _ => {}
                }
            }
        ));

        let mut ids = self.volume_handlers.borrow_mut();
        let changed = clone!(
            #[weak(rename_to = this)]
            self,
            move || this.fill_sidebar()
        );
        for signal in ["mount-added", "mount-removed", "volume-added", "volume-removed"] {
            let changed = changed.clone();
            ids.push(self.volumes.connect_local(signal, false, move |_| {
                changed();
                None
            }));
        }
        drop(ids);

        self.win.connect_close_request(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                this.finish(None);
                glib::Propagation::Stop
            }
        ));

        self.connect_keys();
        self.connect_pointer();
    }

    fn connect_keys(self: &Rc<Self>) {
        // Capture phase: decide before the file views use the key.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, state| this.key(key, state)
        ));
        self.win.add_controller(keys);

        let shortcuts = gtk::ShortcutController::new();
        shortcuts.set_scope(gtk::ShortcutScope::Global);
        for (keys, action) in [
            ("<Alt>Left", "back"),
            ("<Alt>Right", "forward"),
            ("<Alt>Up", "up"),
            ("<Alt>Home", "home"),
            ("<Control>l", "location"),
            ("<Control>f", "search"),
            ("<Control>h", "hidden"),
            ("<Control>d", "pin"),
            ("<Control>r|F5", "reload"),
            ("<Control><Shift>n", "new-folder"),
            ("<Control>1", "view-grid"),
            ("<Control>2", "view-list"),
            ("<Control>plus|<Control>equal|<Control>KP_Add", "zoom-in"),
            ("<Control>minus|<Control>KP_Subtract", "zoom-out"),
        ] {
            shortcuts.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(keys),
                Some(gtk::NamedAction::new(&format!("dlg.{action}"))),
            ));
        }
        self.win.add_controller(shortcuts);
    }

    fn typing(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|f| f.is::<gtk::Text>())
    }

    fn key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = state.contains(gdk::ModifierType::ALT_MASK);
        let typing = self.typing();
        if key == gdk::Key::Escape {
            if self.w.search_bar.is_search_mode() && !self.path.entry.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN) {
                self.w.search_bar.set_search_mode(false);
                return Stop;
            }
            // Popovers have their own surface and see the key first; the
            // completion list belongs to the entry.
            if typing && self.path.entry.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN) {
                if self.path.suggesting() {
                    return Proceed;
                }
                self.leave_location();
                return Stop;
            }
            self.finish(None);
            return Stop;
        }
        // So is one typed from the start of the name.
        if self.typing_in(&self.w.name) && !ctrl && !alt && self.w.name.selection_bounds().map_or(self.w.name.position(), |b| b.0) == 0 {
            match key {
                gdk::Key::slash => self.path.focus(Some("/")),
                gdk::Key::asciitilde => self.path.focus(Some("~/")),
                _ => return Proceed,
            }
            return Stop;
        }
        if typing || alt {
            return Proceed;
        }
        if ctrl {
            return match key {
                gdk::Key::v | gdk::Key::V => {
                    self.paste_location();
                    Stop
                }
                gdk::Key::c | gdk::Key::C => {
                    self.context.replace(self.selected().into_iter().next());
                    self.act("copy-path");
                    Stop
                }
                _ => Proceed,
            };
        }
        let in_files = gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|f| f.is_ancestor(&self.w.pages));
        match key {
            gdk::Key::slash => self.path.focus(Some("/")),
            gdk::Key::asciitilde => self.path.focus(Some("~/")),
            gdk::Key::BackSpace => self.act("up"),
            gdk::Key::F2 if in_files => {
                self.context.replace(self.selected().into_iter().next());
                self.act("rename");
            }
            gdk::Key::Delete if in_files => {
                self.context.replace(self.selected().into_iter().next());
                self.act("trash");
            }
            _ => {
                let Some(c) = key.to_unicode().filter(|c| !c.is_control() && *c != ' ') else { return Proceed };
                // Typing over the files searches.
                if !in_files {
                    return Proceed;
                }
                self.w.search_bar.set_search_mode(true);
                self.w.search.grab_focus();
                self.w.search.set_text(&c.to_string());
                self.w.search.set_position(-1);
            }
        }
        Stop
    }

    fn act(&self, name: &str) {
        ActionGroupExt::activate_action(&self.actions, name, None);
    }

    /// Leaves the location entry without going anywhere.
    fn leave_location(&self) {
        if self.saving() {
            self.w.name.grab_focus();
        } else {
            self.focus_files(0);
        }
    }

    fn paste_location(self: &Rc<Self>) {
        let clipboard = self.win.clipboard();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                if let Ok(Some(text)) = clipboard.read_text_future().await {
                    this.open_location(&text, true);
                }
            }
        ));
    }

    fn connect_pointer(self: &Rc<Self>) {
        let w = &self.w;
        // Right click on empty space.
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, x, y| {
                let pages = this.w.pages.clone();
                this.popup_menu(pages.upcast_ref(), x, y, None);
            }
        ));
        w.pages.add_controller(click);

        // Mouse back and forward buttons.
        for (button, action) in [(8, "back"), (9, "forward")] {
            let click = gtk::GestureClick::builder().button(button).propagation_phase(gtk::PropagationPhase::Capture).build();
            click.connect_pressed(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _, _, _| this.act(action)
            ));
            self.win.add_controller(click);
        }

        let wheel = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        wheel.connect_scroll(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |c, _, dy| {
                if !c.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) {
                    return glib::Propagation::Proceed;
                }
                this.act(if dy < 0.0 { "zoom-in" } else { "zoom-out" });
                glib::Propagation::Stop
            }
        ));
        w.pages.add_controller(wheel);

        // Dropping a file or folder goes to it.
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.set_types(&[gdk::FileList::static_type(), glib::Type::STRING]);
        drop.connect_enter(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |_, _, _| {
                this.w.pages.add_css_class("fb-drop");
                gdk::DragAction::COPY
            }
        ));
        drop.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.w.pages.remove_css_class("fb-drop")
        ));
        drop.connect_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                this.w.pages.remove_css_class("fb-drop");
                let text = match value.get::<gdk::FileList>() {
                    Ok(files) => files.files().first().map(|f| {
                        // As a URI, which keeps names that are not valid text.
                        let local = f.path().and_then(|p| glib::filename_to_uri(p, None).ok());
                        local.map_or_else(|| f.uri().to_string(), Into::into)
                    }),
                    Err(_) => value.get::<String>().ok(),
                };
                text.map(|t| this.open_location(&t, true)).is_some()
            }
        ));
        self.win.add_controller(drop);
    }

    fn add_actions(self: &Rc<Self>) {
        let prefs = state::get();
        let add = |name: &str, f: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| f(&this)
            ));
            self.actions.add_action(&action);
        };
        add("back", |d| d.step(false));
        add("forward", |d| d.step(true));
        add("up", |d| {
            let here = d.folder.borrow().clone();
            if let Some(parent) = here.parent() {
                d.go(parent.to_path_buf(), After { select: Some(here.clone()), ..After::default() });
            }
        });
        add("home", |d| d.go(pathutil::home(), After::default()));
        add("location", |d| d.path.focus(None));
        add("search", |d| {
            let on = !d.w.search_bar.is_search_mode() || !d.w.search.has_focus() && !d.typing_in(&d.w.search);
            d.w.search_bar.set_search_mode(on);
            if on {
                d.w.search.grab_focus();
            }
        });
        add("reload", |d| d.reload());
        add("pin", |d| {
            let folder = d.folder.borrow().clone();
            d.toggle_pin(&folder);
        });
        add("pin-item", |d| {
            if let Some(item) = d.context.borrow().clone() {
                d.toggle_pin(&item.entry().path);
            }
        });
        add("enter", |d| {
            if let Some(item) = d.context.take() {
                d.go(item.entry().path.clone(), After::default());
            }
        });
        add("copy-path", |d| {
            let path = d.context.take().map_or_else(|| d.folder.borrow().clone(), |i| i.entry().path.clone());
            d.win.clipboard().set_text(&path.to_string_lossy());
            d.toast(t("Path copied", "Ruta copiada"));
        });
        add("new-folder", |d| d.ask_new_folder());
        add("rename", |d| d.ask_rename());
        add("trash", |d| d.ask_trash());
        add("toggle-view", |d| {
            state::update(|s| s.grid = !s.grid);
            d.show_view();
        });
        add("view-grid", |d| {
            state::update(|s| s.grid = true);
            d.show_view();
        });
        add("view-list", |d| {
            state::update(|s| s.grid = false);
            d.show_view();
        });
        add("zoom-in", |d| d.zoom(1));
        add("zoom-out", |d| d.zoom(-1));

        let hidden = gio::SimpleAction::new_stateful("hidden", None, &prefs.show_hidden.to_variant());
        hidden.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |action, _| {
                let on = !state::get().show_hidden;
                state::update(|s| s.show_hidden = on);
                action.set_state(&on.to_variant());
                this.search_changed();
            }
        ));
        self.actions.add_action(&hidden);

        let sort = gio::SimpleAction::new_stateful("sort", Some(glib::VariantTy::STRING), &sort_id(prefs.sort).to_variant());
        sort.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, target| {
                if let Some(key) = target.and_then(|v| v.str()).and_then(sort_key) {
                    // Newest and largest first is what one looks for.
                    this.sort_from_menu(key, matches!(key, SortKey::Modified | SortKey::Size));
                }
            }
        ));
        self.actions.add_action(&sort);
        let descending = gio::SimpleAction::new_stateful("descending", None, &prefs.descending.to_variant());
        descending.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| {
                let s = state::get();
                this.sort_from_menu(s.sort, !s.descending);
            }
        ));
        self.actions.add_action(&descending);
        self.win.insert_action_group("dlg", Some(&self.actions));
    }

    fn typing_in(&self, widget: &impl IsA<gtk::Widget>) -> bool {
        widget.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
    }

    fn enable(&self, action: &str, on: bool) {
        if let Some(a) = self.actions.lookup_action(action).and_downcast::<gio::SimpleAction>() {
            a.set_enabled(on);
        }
    }

    fn attach_parent(&self) {
        let Some(handle) = self.req.parent.strip_prefix("wayland:").filter(|h| !h.is_empty()).map(str::to_owned) else {
            return;
        };
        self.win.connect_realize(move |win| {
            if let Some(top) = win.surface().and_downcast::<gdk4_wayland::WaylandToplevel>()
                && !top.set_transient_for_exported(&handle)
            {
                eprintln!("filebrowse: could not attach to the application window");
            }
        });
    }

    // ---- navigation -----------------------------------------------------

    fn step(self: &Rc<Self>, forward: bool) {
        let (from, to) = if forward { (&self.forward, &self.back) } else { (&self.back, &self.forward) };
        let Some(target) = from.borrow_mut().pop() else { return };
        let here = self.folder.borrow().clone();
        to.borrow_mut().push(here.clone());
        self.go(target, After { select: Some(here), replay: true, ..After::default() });
    }

    /// Loads `path`; the dialog stays where it is if that fails.
    fn go(self: &Rc<Self>, path: PathBuf, after: After) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.loading.set(true);
        self.refresh();
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(150),
            clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    if this.loading.get() && this.generation.get() == generation {
                        this.w.spinner.set_visible(true);
                    }
                }
            ),
        );
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let dir = path.clone();
                let result = gio::spawn_blocking(move || fs::list(&dir)).await;
                if this.generation.get() != generation {
                    return;
                }
                this.loading.set(false);
                this.w.spinner.set_visible(false);
                match result {
                    Ok(Ok(listing)) => this.arrived(path, listing, after),
                    Ok(Err(e)) if after.fallback => {
                        eprintln!("filebrowse: {}: {e}", path.display());
                        // Try the nearest folder that exists. The root helps
                        // nobody, so prefer the downloads folder to it.
                        let up = path.parent().filter(|p| *p != Path::new("/")).map(Path::to_path_buf);
                        let last = [places::downloads(), pathutil::home(), "/".into()];
                        let next = up.or_else(|| match last.iter().position(|p| *p == path) {
                            Some(i) => last.get(i + 1).cloned(),
                            None => Some(last[0].clone()),
                        });
                        match next.filter(|_| after.tries < 40) {
                            Some(next) => this.go(next, After { tries: after.tries + 1, ..after }),
                            None => this.refresh(),
                        }
                    }
                    Ok(Err(e)) => {
                        this.toast(&tf("Cannot open “{}”: {}", "No se puede abrir «{}»: {}", &[&pathutil::tildify(&path), &explain(&e)]));
                        let here = this.folder.borrow().clone();
                        this.path.set_folder(&here, after.keep_focus);
                        this.mark_place();
                        this.refresh();
                    }
                    Err(_) => this.refresh(),
                }
            }
        ));
    }

    fn arrived(self: &Rc<Self>, path: PathBuf, listing: fs::Listing, after: After) {
        let old = self.folder.replace(path.clone());
        if !after.replay && old != path {
            self.back.borrow_mut().push(old.clone());
            self.forward.borrow_mut().clear();
        }
        self.missing.take();
        self.w.banner.set_revealed(false);
        // A name taken over from a file in the old folder means nothing here.
        let own_name = self.own_name.take();
        self.forced.replace(after.select.clone());
        self.enable("back", !self.back.borrow().is_empty());
        self.enable("forward", !self.forward.borrow().is_empty());
        self.enable("up", path.parent().is_some());
        self.enable("new-folder", listing.writable);
        self.path.set_folder(&path, after.keep_focus);
        self.fill_crumbs();
        self.mark_place();
        self.watch(&path);
        self.take_listing(listing);
        // A new folder starts without the previous search.
        self.found.borrow_mut().clear();
        self.w.search_bar.set_search_mode(false);
        self.cancel_search();
        self.refill();

        let index = after.select.as_ref().and_then(|p| self.position_of(p));
        match index {
            Some(i) => {
                self.reselecting.set(true);
                self.selection.select_item(i, true);
                self.reselecting.set(false);
                self.scroll_to(i);
            }
            None if self.store.n_items() > 0 => self.scroll_to(0),
            None => {}
        }
        if own_name.is_some() && after.select.is_none() {
            // Its name is given up, so the file must not stay highlighted.
            self.reselecting.set(true);
            self.selection.unselect_all();
            self.reselecting.set(false);
        }
        if let Some(name) = after.name.or(own_name) {
            self.set_name(&name);
        }
        self.refresh();
        let in_path = self.typing_in(&self.path.entry);
        if in_path && after.keep_focus {
            return;
        }
        if self.saving() {
            if in_path {
                self.w.name.grab_focus();
                self.select_stem();
            }
        } else if in_path && (index.is_some() || self.picks_folder()) {
            // What was typed is ready to be opened.
            self.w.primary.grab_focus();
        } else if in_path || !self.typing() {
            self.focus_files(index.unwrap_or(0));
        }
    }

    fn take_listing(&self, listing: fs::Listing) {
        self.writable.set(listing.writable);
        self.free.set(listing.free);
        self.fat.set(listing.fat);
        // Unchanged files keep their object, and so their thumbnail.
        let mut old: HashMap<PathBuf, FileItem> =
            self.all.take().into_iter().map(|i| (i.entry().path.clone(), i)).collect();
        let items: Vec<FileItem> = listing
            .entries
            .into_iter()
            .map(|e| match old.remove(&e.path) {
                Some(item) if *item.entry() == e => item,
                _ => FileItem::new(e),
            })
            .collect();
        self.by_name.replace(items.iter().map(|i| (i.entry().name.clone(), i.clone())).collect());
        self.all.replace(items);
    }

    fn watch(self: &Rc<Self>, path: &Path) {
        if let Some(old) = self.monitor.take() {
            old.cancel();
        }
        let file = gio::File::for_path(path);
        let Ok(monitor) = file.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) else {
            return;
        };
        monitor.connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, _| {
                if !this.reload_due.replace(true) {
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(400),
                        clone!(
                            #[weak]
                            this,
                            move || {
                                this.reload_due.set(false);
                                this.reload();
                            }
                        ),
                    );
                }
            }
        ));
        self.monitor.replace(Some(monitor));
    }

    /// Re-reads the current folder in place.
    fn reload(self: &Rc<Self>) {
        self.reload_then(None);
    }

    fn reload_then(self: &Rc<Self>, select: Option<PathBuf>) {
        if self.loading.get() {
            return;
        }
        let generation = self.generation.get();
        let dir = self.folder.borrow().clone();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let result = gio::spawn_blocking(move || fs::list(&dir)).await;
                if this.generation.get() != generation {
                    return;
                }
                match result {
                    Ok(Ok(listing)) => {
                        this.take_listing(listing);
                        this.refill();
                        if let Some(i) = select.and_then(|p| this.position_of(&p)) {
                            this.reselecting.set(true);
                            this.selection.select_item(i, true);
                            this.reselecting.set(false);
                            this.scroll_to(i);
                        }
                        this.refresh();
                    }
                    // The folder was deleted or its drive removed.
                    Ok(Err(_)) => {
                        let here = this.folder.borrow().clone();
                        let parent = here.parent().map_or_else(pathutil::home, Path::to_path_buf);
                        this.go(parent, After { fallback: true, replay: true, ..After::default() });
                    }
                    Err(_) => {}
                }
            }
        ));
    }

    /// Handles any text given as a location: typed, pasted or dropped.
    /// `confirmed` is false when the user only pasted and may type on.
    fn open_location(self: &Rc<Self>, text: &str, confirmed: bool) {
        let text = text.to_owned();
        let base = self.folder.borrow().clone();
        let saving = self.saving();
        let want = match self.req.mode {
            Mode::Save => Want::NewFile,
            _ if self.picks_folder() => Want::Folder,
            _ => Want::ExistingFile,
        };
        let has_ext = !self.suggested_ext().is_empty();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let target = gio::spawn_blocking(move || pathutil::classify(&text, &base, want, has_ext)).await;
                this.missing.take();
                this.w.banner.set_revealed(false);
                let split = |p: PathBuf| {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    (p.parent().unwrap_or(Path::new("/")).to_path_buf(), name)
                };
                match target.ok().flatten() {
                    Some(Target::Folder(path)) => {
                        let name = this.name_after_path();
                        this.go(path, After { name, keep_focus: !confirmed, ..After::default() });
                    }
                    Some(Target::File(path)) => {
                        let (parent, name) = split(path.clone());
                        let name = name.filter(|_| saving);
                        this.go(parent, After { select: Some(path), name, ..After::default() });
                    }
                    Some(Target::NewFile(path)) => {
                        let (parent, name) = split(path);
                        this.go(parent, After { name, ..After::default() });
                    }
                    Some(Target::MissingFolder(path)) => this.offer_folder(path, None),
                    Some(Target::MissingParent { folder, name }) => this.offer_folder(folder, Some(name)),
                    Some(Target::MissingFile(path)) => this.reject_location(&tf(
                        "“{}” does not exist",
                        "«{}» no existe",
                        &[&pathutil::tildify(&path)],
                    )),
                    Some(Target::NotLocal) => {
                        this.reject_location(t("That is not a folder on this computer", "Eso no es una carpeta de este equipo"));
                    }
                    None => {}
                }
            }
        ));
    }

    /// The name to go back to when the name field held a path or a folder name.
    fn name_after_path(&self) -> Option<String> {
        let name = self.w.name.text();
        (self.saving() && (name.contains('/') || name == "~" || self.names_folder(&name)))
            .then(|| self.req.name.clone().unwrap_or_default())
    }

    fn reject_location(&self, message: &str) {
        self.path.entry.add_css_class("error");
        self.w.banner.set_button_label(None);
        self.w.banner.set_title(&glib::markup_escape_text(message));
        self.w.banner.set_revealed(true);
    }

    fn offer_folder(&self, folder: PathBuf, name: Option<String>) {
        self.reject_location(&tf("“{}” does not exist", "«{}» no existe", &[&pathutil::tildify(&folder)]));
        self.w.banner.set_button_label(Some(t("Create folder", "Crear carpeta")));
        self.missing.replace(Some((folder, name)));
    }

    fn fill_crumbs(self: &Rc<Self>) {
        let bar = &self.w.crumbs;
        while let Some(child) = bar.first_child() {
            bar.remove(&child);
        }
        let folder = self.folder.borrow().clone();
        let home = pathutil::home();
        let root = if folder.starts_with(&home) { home } else { PathBuf::from("/") };
        let mut steps: Vec<PathBuf> =
            folder.ancestors().take_while(|p| **p != root).map(Path::to_path_buf).collect();
        steps.push(root);
        steps.reverse();
        let last = steps.len() - 1;
        for (i, path) in steps.into_iter().enumerate() {
            if i > 0 {
                bar.append(&gtk::Label::builder().label("›").css_classes(["sep"]).build());
            }
            let button = gtk::Button::builder().css_classes(["flat"]).build();
            if i == 0 {
                let icon = if path == Path::new("/") { "drive-harddisk-symbolic" } else { "user-home-symbolic" };
                button.set_icon_name(icon);
                button.set_tooltip_text(Some(&path.to_string_lossy()));
            } else {
                let label = gtk::Label::builder()
                    .label(places::label_for(&path))
                    .ellipsize(pango::EllipsizeMode::Middle)
                    .max_width_chars(28)
                    .build();
                button.set_child(Some(&label));
            }
            if i == last {
                button.add_css_class("current");
            }
            let child = folder.ancestors().find(|a| a.parent() == Some(&path)).map(Path::to_path_buf);
            button.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.go(path.clone(), After { select: child.clone(), ..After::default() })
            ));
            bar.append(&button);
        }
        // Keep the current folder in view once the bar has its new size.
        let adjustment = self.w.crumb_scroll.hadjustment();
        glib::idle_add_local_once(move || adjustment.set_value(adjustment.upper()));
        self.pin_quiet.set(true);
        self.w.pin.set_active(places::is_bookmarked(&folder));
        self.pin_quiet.set(false);
    }

    // ---- sidebar --------------------------------------------------------

    fn fill_sidebar(self: &Rc<Self>) {
        let side = &self.w.side;
        let mut rows: Vec<(SideRow, &'static str)> = Vec::new();
        side.remove_all();
        let mut add = |target: SideRow, label: &str, icon: &gio::Icon, section: &'static str| {
            let row = gtk::Box::builder().spacing(10).build();
            row.append(&gtk::Image::from_gicon(icon));
            row.append(&gtk::Label::builder().label(label).xalign(0.0).ellipsize(pango::EllipsizeMode::End).build());
            if let SideRow::Folder(path) = &target {
                row.set_tooltip_text(Some(&pathutil::tildify(path)));
            }
            side.append(&row);
            rows.push((target, section));
        };

        let personal = places::personal();
        for p in &personal {
            add(SideRow::Folder(p.path.clone()), &p.label, &places::symbolic_icon(&p.path), "");
        }
        let known = |path: &Path| personal.iter().any(|p| p.path == path);
        let pinned: Vec<_> = places::bookmarks().into_iter().filter(|b| !known(&b.path)).collect();
        for p in &pinned {
            add(SideRow::Folder(p.path.clone()), &p.label, &places::symbolic_icon(&p.path), t("Pinned", "Fijadas"));
        }
        let recent = gio::ThemedIcon::new("document-open-recent-symbolic").upcast();
        for path in state::get().recent.iter().filter(|p| !known(p) && !pinned.iter().any(|b| b.path == **p)).take(5) {
            add(SideRow::Folder(path.clone()), &places::label_for(path), &recent, t("Recent", "Recientes"));
        }
        let drives = t("Drives", "Unidades");
        let disk = gio::ThemedIcon::new("drive-harddisk-symbolic").upcast();
        add(SideRow::Folder("/".into()), t("Computer", "Equipo"), &disk, drives);
        for mount in self.volumes.mounts().iter().filter(|m| !m.is_shadowed()) {
            if let Some(path) = mount.default_location().path() {
                add(SideRow::Folder(path), &mount.name(), &mount.symbolic_icon(), drives);
            }
        }
        for volume in self.volumes.volumes().iter().filter(|v| v.get_mount().is_none() && v.can_mount()) {
            add(SideRow::Volume(volume.clone()), &volume.name(), &volume.symbolic_icon(), drives);
        }
        self.side_rows.replace(rows);
        side.set_header_func(clone!(
            #[weak(rename_to = this)]
            self,
            move |row, before| {
                let rows = this.side_rows.borrow();
                let section = |r: &gtk::ListBoxRow| rows.get(r.index() as usize).map_or("", |r| r.1);
                let title = section(row);
                if title.is_empty() || before.is_some_and(|b| section(b) == title) {
                    row.set_header(None::<&gtk::Widget>);
                } else {
                    row.set_header(Some(&gtk::Label::builder().label(title).xalign(0.0).css_classes(["fb-side-title", "caption-heading"]).build()));
                }
            }
        ));
        self.mark_place();
    }

    /// Highlights the current folder in the sidebar.
    fn mark_place(&self) {
        let folder = self.folder.borrow();
        let index = self.side_rows.borrow().iter().position(|(r, _)| matches!(r, SideRow::Folder(p) if *p == *folder));
        self.side_quiet.set(true);
        match index.and_then(|i| self.w.side.row_at_index(i as i32)) {
            Some(row) => self.w.side.select_row(Some(&row)),
            None => self.w.side.unselect_all(),
        }
        self.side_quiet.set(false);
    }

    fn mount(self: &Rc<Self>, volume: &gio::Volume) {
        let volume = volume.clone();
        let operation = gtk::MountOperation::new(Some(&self.win));
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                match volume.mount_future(gio::MountMountFlags::NONE, Some(&operation)).await {
                    Ok(()) => {
                        if let Some(path) = volume.get_mount().and_then(|m| m.default_location().path()) {
                            this.go(path, After::default());
                        }
                    }
                    Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => {}
                    Err(e) => this.toast(e.message()),
                }
            }
        ));
    }

    fn toggle_pin(self: &Rc<Self>, path: &Path) {
        if let Err(e) = places::toggle_bookmark(path) {
            self.toast(&tf("Could not change the pinned folders: {}", "No se pudieron cambiar las carpetas fijadas: {}", &[&explain(&e)]));
        }
        self.fill_sidebar();
        self.pin_quiet.set(true);
        self.w.pin.set_active(places::is_bookmarked(&self.folder.borrow()));
        self.pin_quiet.set(false);
    }

    // ---- file list ------------------------------------------------------

    fn show_view(&self) {
        let grid = state::get().grid;
        let (icon, tip) = if grid {
            ("view-list-symbolic", t("List view (Ctrl+2)", "Vista de lista (Ctrl+2)"))
        } else {
            ("view-grid-symbolic", t("Thumbnail view (Ctrl+1)", "Vista de miniaturas (Ctrl+1)"))
        };
        self.w.view_toggle.set_icon_name(icon);
        self.w.view_toggle.set_tooltip_text(Some(tip));
        self.show_page();
        self.enable_zoom();
    }

    fn enable_zoom(&self) {
        let s = state::get();
        self.enable("zoom-in", !s.grid || s.zoom + 1 < ZOOMS.len());
        self.enable("zoom-out", !s.grid || s.zoom > 0);
    }

    fn show_page(&self) {
        if self.store.n_items() > 0 || self.loading.get() {
            self.w.pages.set_visible_child_name(if state::get().grid { "grid" } else { "list" });
            return;
        }
        let e = &self.w.empty;
        if !self.w.search.text().trim().is_empty() {
            e.set_icon_name(Some("edit-find-symbolic"));
            e.set_title(if self.searching.get() {
                t("Searching subfolders…", "Buscando en subcarpetas…")
            } else {
                t("No matches", "Sin resultados")
            });
            e.set_description(None);
        } else if self.all.borrow().iter().any(|i| !i.entry().hidden) && !self.picks_folder() {
            e.set_icon_name(Some("folder-symbolic"));
            e.set_title(t("No files of this type", "No hay archivos de este tipo"));
            e.set_description(Some(t("Other files here are hidden by the type filter.", "El filtro de tipo oculta los demás archivos.")));
        } else {
            e.set_icon_name(Some("folder-symbolic"));
            e.set_title(if self.picks_folder() { t("No folders here", "No hay carpetas aquí") } else { t("Empty folder", "Carpeta vacía") });
            e.set_description(None);
        }
        self.w.pages.set_visible_child_name("empty");
    }

    fn zoom(self: &Rc<Self>, step: i32) {
        if !state::get().grid {
            state::update(|s| s.grid = true);
            self.show_view();
            return;
        }
        state::update(|s| s.zoom = (s.zoom as i32 + step).clamp(0, ZOOMS.len() as i32 - 1) as usize);
        self.enable_zoom();
        // New cells are built at the new size.
        let factory = self.w.grid.factory();
        self.w.grid.set_factory(None::<&gtk::ListItemFactory>);
        self.w.grid.set_factory(factory.as_ref());
    }

    fn sort_from_menu(self: &Rc<Self>, key: SortKey, descending: bool) {
        let order = if descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        // Going through the column keeps its arrow right; it calls `set_sort`.
        let column = self.w.list.columns().iter::<gtk::ColumnViewColumn>().flatten().find(|c| c.id().as_deref() == Some(sort_id(key)));
        self.w.list.sort_by_column(column.as_ref(), order);
        self.set_sort(key, descending);
    }

    fn set_sort(&self, key: SortKey, descending: bool) {
        let s = state::get();
        if (s.sort, s.descending) == (key, descending) {
            return;
        }
        state::update(|s| {
            s.sort = key;
            s.descending = descending;
        });
        for (name, value) in [("sort", sort_id(key).to_variant()), ("descending", descending.to_variant())] {
            if let Some(a) = self.actions.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                a.set_state(&value);
            }
        }
        self.refill();
    }

    fn filter(&self) -> Option<&Filter> {
        self.req.filters.get(self.filter_index.get())
    }

    /// Rebuilds the visible list from the folder, search, filter and sort order.
    fn refill(&self) {
        let prefs = state::get();
        let needle = pathutil::fold(self.w.search.text().trim());
        let folders_only = self.picks_folder();
        let filter = self.filter().filter(|_| !folders_only);
        let forced = self.forced.borrow();
        let visible = |i: &&FileItem| {
            let e = i.entry();
            if needle.is_empty() && !folders_only && forced.as_ref() == Some(&e.path) {
                return true;
            }
            (prefs.show_hidden || !e.hidden)
                && (needle.is_empty() || i.folded().contains(&needle))
                && (e.is_dir || !folders_only && filter.is_none_or(|f| f.matches(&e.name, &e.content_type)))
        };
        let all = self.all.borrow();
        let found = self.found.borrow();
        let mut items: Vec<FileItem> = all.iter().chain(found.iter()).filter(visible).cloned().collect();
        items.sort_by(|a, b| compare(a, b, prefs.sort, prefs.descending));

        let selected: Vec<PathBuf> = self.selected().iter().map(|i| i.entry().path.clone()).collect();
        // Replace only the part that differs, so the view keeps its place.
        let old: Vec<FileItem> = self.store.iter::<FileItem>().flatten().collect();
        let head = old.iter().zip(&items).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(items[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        let removed = old.len() - head - tail;
        let added = &items[head..items.len() - tail];
        if removed > 0 || !added.is_empty() {
            self.reselecting.set(true);
            self.store.splice(head as u32, removed as u32, added);
            for path in selected {
                if let Some(i) = self.position_of(&path)
                    && !self.selection.is_selected(i)
                {
                    self.selection.select_item(i, false);
                }
            }
            self.reselecting.set(false);
        }
        self.show_page();
    }

    fn position_of(&self, path: &Path) -> Option<u32> {
        self.store.iter::<FileItem>().flatten().position(|i| i.entry().path == path).map(|i| i as u32)
    }

    fn scroll_to(&self, index: u32) {
        if index < self.store.n_items() {
            self.w.grid.scroll_to(index, gtk::ListScrollFlags::NONE, None);
            self.w.list.scroll_to(index, None, gtk::ListScrollFlags::NONE, None);
        }
    }

    fn focus_files(&self, index: u32) {
        if index >= self.store.n_items() {
            self.w.primary.grab_focus();
        } else if state::get().grid {
            self.w.grid.scroll_to(index, gtk::ListScrollFlags::FOCUS, None);
            self.w.grid.grab_focus();
        } else {
            self.w.list.scroll_to(index, None, gtk::ListScrollFlags::FOCUS, None);
            self.w.list.grab_focus();
        }
    }

    fn selected(&self) -> Vec<FileItem> {
        let set = self.selection.selection();
        (0..set.size()).filter_map(|n| item_at(self.store.item(set.nth(n as u32)))).collect()
    }

    fn selection_changed(&self) {
        if self.saving() && !self.reselecting.get() {
            let selected = self.selected();
            // Search results elsewhere would not be what gets replaced.
            let here = |i: &&FileItem| !i.entry().is_dir && i.entry().path.parent() == Some(&*self.folder.borrow());
            match selected.first().filter(here) {
                Some(item) => {
                    let current = self.w.name.text().to_string();
                    self.own_name.borrow_mut().get_or_insert(current);
                    self.write_name(&item.entry().name);
                }
                // Moving on brings the original name back.
                None => {
                    let own = self.own_name.take();
                    if let Some(name) = own {
                        self.write_name(&name);
                    }
                }
            }
        }
        self.refresh();
    }

    /// Double click or Enter on a file or folder.
    fn activate(self: &Rc<Self>, position: u32) {
        let Some(item) = item_at(self.store.item(position)) else { return };
        let entry = item.entry();
        if entry.is_dir {
            self.go(entry.path.clone(), After::default());
        } else if self.saving() {
            let parent = entry.path.parent().unwrap_or(Path::new("/")).to_path_buf();
            if parent == *self.folder.borrow() {
                // Never overwrite by double click: show the choice instead.
                self.write_name(&entry.name);
                self.w.primary.grab_focus();
            } else {
                self.go(parent, After { select: Some(entry.path.clone()), name: Some(entry.name.clone()), ..After::default() });
            }
        } else {
            // Ctrl+arrows move the focus without selecting.
            if !self.selection.is_selected(position) {
                self.selection.select_item(position, true);
            }
            self.press_primary();
        }
    }

    fn cancel_search(&self) {
        self.search_cancel.borrow().store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn search_changed(self: &Rc<Self>) {
        self.cancel_search();
        self.found.borrow_mut().clear();
        let needle = pathutil::fold(self.w.search.text().trim());
        self.searching.set(!needle.is_empty());
        self.refill();
        self.refresh();
        if needle.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel.replace(cancel.clone());
        let (tx, rx) = async_channel::bounded(8);
        let root = self.folder.borrow().clone();
        let hidden = state::get().show_hidden;
        let stop = cancel.clone();
        // A plain thread: a slow disk must not hold up the shared pool.
        let started = std::thread::Builder::new()
            .name("search".into())
            .spawn(move || fs::search(&root, &needle, hidden, SEARCH_LIMIT, &stop, &tx));
        if let Err(e) = started {
            eprintln!("filebrowse: cannot search: {e}");
            self.searching.set(false);
            self.show_page();
            return;
        }
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                while let Ok(batch) = rx.recv().await {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    this.found.borrow_mut().extend(batch.into_iter().map(FileItem::new));
                    this.refill();
                }
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                this.searching.set(false);
                this.show_page();
                if this.found.borrow().len() >= SEARCH_LIMIT {
                    this.toast(t("Only the first results are shown", "Solo se muestran los primeros resultados"));
                }
            }
        ));
    }

    fn filter_changed(&self, index: usize) {
        let before = self.filter().map(Filter::extensions).unwrap_or_default();
        self.filter_index.set(index);
        // Choosing another type in "save as" also changes the extension.
        if self.saving() {
            let after = self.filter().map(Filter::extensions).unwrap_or_default();
            let converted = |name: &str| {
                let (stem, ext) = pathutil::split_ext(name);
                let has = |list: &[String]| list.iter().any(|e| e.eq_ignore_ascii_case(ext));
                let new = after.first().filter(|_| has(&before) && !has(&after))?;
                Some(format!("{stem}{new}"))
            };
            let own = self.own_name.borrow().as_deref().and_then(converted);
            if own.is_some() {
                self.own_name.replace(own);
            }
            if let Some(name) = converted(&self.w.name.text()) {
                self.write_name(&name);
            }
        }
        self.refill();
        self.refresh();
    }

    // ---- footer ---------------------------------------------------------

    fn suggested_ext(&self) -> String {
        self.req.name.as_deref().map_or_else(String::new, |n| pathutil::split_ext(n).1.to_owned())
    }

    /// Changes the name without counting as typed by the user.
    fn write_name(&self, name: &str) {
        self.naming.set(true);
        self.w.name.set_text(name);
        self.naming.set(false);
    }

    fn set_name(&self, name: &str) {
        self.write_name(name);
        self.select_stem();
    }

    /// Selects the name without its extension, ready to be typed over.
    fn select_stem(&self) {
        let name = self.w.name.text();
        let stem = pathutil::split_ext(&name).0.chars().count();
        self.w.name.select_region(0, stem as i32);
    }

    fn names_folder(&self, name: &str) -> bool {
        self.by_name.borrow().get(name).is_some_and(|i| i.entry().is_dir)
    }

    fn free_text(&self) -> String {
        self.free.get().map_or_else(String::new, |f| tf(" · {} free", " · {} libres", &[&glib::format_size(f)]))
    }

    /// Updates status text and buttons to match the current input.
    fn refresh(&self) {
        let w = &self.w;
        let mut class = "idle";
        let mut clash = None;
        let mut fix = None;
        let mut detail = String::new();
        let folder = self.folder.borrow().clone();
        let accept = self.req.accept_label.clone();
        let save_label = accept.clone().unwrap_or_else(|| t("_Save", "_Guardar").into());
        let mut label = save_label.clone();

        let (status, primary) = if self.loading.get() {
            (t("Loading…", "Cargando…").to_owned(), Primary::Disabled)
        } else {
            match self.req.mode {
                Mode::Save => {
                    let name = w.name.text().to_string();
                    if name.contains('/') || name.starts_with('~') && name.len() == 1 {
                        label = t("Go", "Ir").into();
                        (t("This is a path: go there first.", "Esto es una ruta: primero se irá allí.").into(), Primary::GoTo(name))
                    } else if let Err(problem) = pathutil::check_name(&name) {
                        class = if problem == NameProblem::Empty { "idle" } else { "bad" };
                        (problem_text(problem).into(), Primary::Disabled)
                    } else if self.names_folder(&name) {
                        label = t("Open folder", "Abrir carpeta").into();
                        (tf("“{}” is a folder.", "«{}» es una carpeta.", &[&name]), Primary::GoTo(format!("./{name}")))
                    } else if !self.writable.get() {
                        class = "bad";
                        (t("You cannot write to this folder.", "No tienes permiso para escribir en esta carpeta.").into(), Primary::Disabled)
                    } else if self.fat.get() && name.contains(FAT_REFUSED) {
                        class = "bad";
                        fix = Some(t("Replace with “_”", "Cambiar por «_»").to_owned());
                        (t("This drive does not accept < > : \" \\ | ? *", "Esta unidad no admite < > : \" \\ | ? *").into(), Primary::Disabled)
                    } else if let Some(item) = self.by_name.borrow().get(&name) {
                        class = "warn";
                        label = t("_Keep both", "_Conservar ambos").into();
                        let other = pathutil::unique_name(&name, |n| self.by_name.borrow().contains_key(n));
                        let e = item.entry();
                        clash = Some(item.clone());
                        detail = tf("Keep both saves it as “{}”", "Conservar ambos lo guarda como «{}»", &[&other]);
                        let text = tf(
                            "Already exists · {} · {}",
                            "Ya existe · {} · {}",
                            &[&glib::format_size(e.size), &when(e.mtime)],
                        );
                        (text, Primary::KeepBoth)
                    } else {
                        let ext = self.suggested_ext();
                        if !ext.is_empty() && pathutil::split_ext(&name).1.is_empty() {
                            fix = Some(tf("Add {}", "Añadir {}", &[&ext]));
                        }
                        let target = pathutil::tildify(&folder.join(&name));
                        (format!("{target}{}", self.free_text()), Primary::Save)
                    }
                }
                Mode::SaveMany => {
                    let n = self.req.files.len().to_string();
                    let text = tf("{} files into {}", "{} archivos en {}", &[&n, &pathutil::tildify(&folder)]);
                    if self.writable.get() {
                        (text + &self.free_text(), Primary::Save)
                    } else {
                        class = "bad";
                        (t("You cannot write to this folder.", "No tienes permiso para escribir en esta carpeta.").into(), Primary::Disabled)
                    }
                }
                Mode::Open { directory, .. } => {
                    label = accept.unwrap_or_else(|| if directory { t("_Select", "_Elegir") } else { t("_Open", "_Abrir") }.into());
                    let selected = self.selected();
                    match &selected[..] {
                        [] if directory => (pathutil::tildify(&folder), Primary::Open),
                        [] => (t("Nothing selected", "Nada seleccionado").into(), Primary::Disabled),
                        [one] => (pathutil::tildify(&one.entry().path), Primary::Open),
                        many => {
                            let size: u64 = many.iter().filter(|i| !i.entry().is_dir).map(|i| i.entry().size).sum();
                            let text = tf("{} selected · {}", "{} seleccionados · {}", &[&many.len().to_string(), &glib::format_size(size)]);
                            (text, Primary::Open)
                        }
                    }
                }
            }
        };

        w.status.set_label(&status);
        w.status.set_tooltip_text(Some(&status));
        w.detail.set_visible(!detail.is_empty());
        w.detail.set_tooltip_text(Some(&detail));
        w.detail.set_label(&detail);
        for c in ["idle", "warn", "bad"] {
            w.status.remove_css_class(c);
        }
        w.status.add_css_class(class);
        w.clash_tile.set_visible(clash.is_some());
        w.clash_tile.set_item(clash.as_ref());
        w.replace.set_visible(clash.is_some());
        w.fix.set_visible(fix.is_some());
        w.fix.set_label(&fix.unwrap_or_default());
        w.primary.set_label(&label);
        w.primary.set_use_underline(true);
        let busy = self.accepting.get();
        w.primary.set_sensitive(primary != Primary::Disabled && !busy);
        w.replace.set_sensitive(!busy);
        self.primary.replace(primary);
    }

    fn press_primary(self: &Rc<Self>) {
        let primary = self.primary.borrow().clone();
        match primary {
            Primary::Disabled => {}
            Primary::GoTo(text) => self.open_location(&text, true),
            Primary::KeepBoth => self.save(Existing::KeepBoth),
            Primary::Save if self.req.mode == Mode::SaveMany => self.save_many(),
            Primary::Save => self.save(Existing::Ask),
            Primary::Open => {
                let mut paths: Vec<PathBuf> = self.selected().iter().map(|i| i.entry().path.clone()).collect();
                if !self.picks_folder() {
                    // Folders among files cannot be returned; a single one is entered.
                    let folders: Vec<PathBuf> =
                        self.selected().iter().filter(|i| i.entry().is_dir).map(|i| i.entry().path.clone()).collect();
                    paths.retain(|p| !folders.contains(p));
                    if paths.is_empty() {
                        if let Some(folder) = folders.into_iter().next() {
                            self.go(folder, After::default());
                        }
                        return;
                    }
                } else if paths.is_empty() {
                    paths.push(self.folder.borrow().clone());
                }
                self.accept(paths);
            }
        }
    }

    /// Checks the disk once more and finishes, or shows the clash that turned up.
    fn save(self: &Rc<Self>, existing: Existing) {
        if self.accepting.replace(true) {
            return;
        }
        self.refresh();
        let folder = self.folder.borrow().clone();
        let name = self.w.name.text().to_string();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let result = gio::spawn_blocking(move || {
                    let path = folder.join(&name);
                    if !fs::writable(&folder) {
                        return Err(None);
                    }
                    match existing {
                        _ if path.is_dir() => Err(Some(name)),
                        Existing::Replace => Ok(path),
                        Existing::Ask if fs::occupied(&path) => Err(Some(name)),
                        Existing::Ask => Ok(path),
                        Existing::KeepBoth => {
                            Ok(folder.join(pathutil::unique_name(&name, |n| fs::occupied(&folder.join(n)))))
                        }
                    }
                })
                .await;
                this.accepting.set(false);
                match result {
                    Ok(Ok(path)) => this.accept(vec![path]),
                    Ok(Err(Some(taken))) => {
                        // On FAT the file may be listed with other capitals.
                        // Using its exact name brings up the usual choice.
                        let same = |n: &&String| **n != taken && n.to_lowercase() == taken.to_lowercase();
                        let listed = this.by_name.borrow().keys().find(same).cloned();
                        if let Some(listed) = listed.filter(|_| !this.by_name.borrow().contains_key(&taken)) {
                            this.write_name(&listed);
                        }
                        this.refresh();
                        this.reload();
                    }
                    _ => {
                        this.refresh();
                        this.reload();
                    }
                }
            }
        ));
    }

    fn save_many(self: &Rc<Self>) {
        if self.accepting.replace(true) {
            return;
        }
        self.refresh();
        let folder = self.folder.borrow().clone();
        let files = self.req.files.clone();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let result = gio::spawn_blocking(move || {
                    fs::writable(&folder).then(|| {
                        pathutil::unique_names(&files, |n| fs::occupied(&folder.join(n)))
                            .into_iter()
                            .map(|n| folder.join(n))
                            .collect::<Vec<_>>()
                    })
                })
                .await;
                this.accepting.set(false);
                match result {
                    Ok(Some(paths)) => this.accept(paths),
                    _ => {
                        this.refresh();
                        this.reload();
                    }
                }
            }
        ));
    }

    fn accept(&self, paths: Vec<PathBuf>) {
        let used = match self.req.mode {
            Mode::Open { directory: true, .. } => paths.first().cloned(),
            _ => paths.first().and_then(|p| p.parent()).map(Path::to_path_buf),
        };
        if let Some(folder) = used {
            state::update(|s| s.used(&self.req.app_id, &folder));
        }
        let choices = self.choices.borrow().iter().map(|(id, read)| (id.clone(), read())).collect();
        self.finish(Some(Selection { paths, choices, filter: self.filter().cloned() }));
    }

    /// Reports the result once and closes. `None` cancels.
    pub fn finish(&self, outcome: Outcome) {
        let Some(done) = self.done.take() else { return };
        if !self.win.is_maximized() && self.win.width() > 0 {
            state::update(|s| (s.width, s.height) = (self.win.width(), self.win.height()));
        }
        self.cancel_search();
        self.generation.set(self.generation.get() + 1);
        if let Some(m) = self.monitor.take() {
            m.cancel();
        }
        for id in self.volume_handlers.take() {
            self.volumes.disconnect(id);
        }
        self.path.dispose();
        self.menu.unparent();
        self.w.clash_tile.set_item(None);
        done(outcome);
        self.win.destroy();
        self.store.remove_all();
        let me: *const Self = self;
        // The caller still uses `self`; let go of it once back in the main loop.
        glib::idle_add_local_once(move || {
            let gone: Vec<Rc<Self>> = OPEN.with_borrow_mut(|o| o.extract_if(.., |d| std::ptr::eq(Rc::as_ptr(d), me)).collect());
            drop(gone);
            // Give the memory of the thumbnails back: this process stays around.
            #[cfg(target_env = "gnu")]
            // SAFETY: malloc_trim has no preconditions.
            unsafe {
                libc::malloc_trim(0);
            }
        });
    }

    // ---- file operations --------------------------------------------------

    fn toast(&self, text: &str) {
        let toast = adw::Toast::new(&glib::markup_escape_text(text));
        toast.set_timeout(4);
        self.w.toasts.add_toast(toast);
    }

    /// Asks for a name; `f` gets it when confirmed.
    fn ask_name(self: &Rc<Self>, title: &str, initial: &str, action: &str, f: impl Fn(&Rc<Self>, &str) + 'static) {
        let entry = gtk::Entry::builder().text(initial).activates_default(true).build();
        let dialog = adw::AlertDialog::new(Some(title), None);
        dialog.set_extra_child(Some(&entry));
        dialog.add_response("cancel", t("_Cancel", "_Cancelar"));
        dialog.add_response("ok", action);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("cancel");
        let original = initial.to_owned();
        let check = clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            dialog,
            move |entry: &gtk::Entry| {
                let name = entry.text();
                let taken = name != original && this.by_name.borrow().contains_key(name.as_str());
                let body = match pathutil::check_name(&name) {
                    _ if taken => t("That name is already used here.", "Ese nombre ya existe aquí."),
                    Err(p) if p != NameProblem::Empty => problem_text(p),
                    _ => "",
                };
                dialog.set_body(body);
                dialog.set_response_enabled("ok", !taken && pathutil::check_name(&name).is_ok());
            }
        );
        check(&entry);
        entry.connect_changed(check);
        dialog.connect_response(
            Some("ok"),
            clone!(
                #[weak(rename_to = this)]
                self,
                #[weak]
                entry,
                move |_, _| f(&this, &entry.text())
            ),
        );
        dialog.set_focus(Some(&entry));
        // The dialog focuses the entry once shown, which selects all of it.
        let stem = pathutil::split_ext(initial).0.chars().count() as i32;
        entry.connect_map(move |entry| {
            let entry = entry.clone();
            glib::idle_add_local_once(move || entry.select_region(0, stem));
        });
        dialog.present(Some(&self.win));
    }

    fn ask_new_folder(self: &Rc<Self>) {
        let title = t("New folder", "Carpeta nueva");
        let initial = pathutil::unique_name(title, |n| self.by_name.borrow().contains_key(n));
        self.ask_name(title, &initial, t("C_reate", "C_rear"), |d, name| {
            let path = d.folder.borrow().join(name);
            d.create_folder(path, None);
        });
    }

    /// Creates a folder with any missing parents and enters it, optionally
    /// setting the file name.
    fn create_folder(self: &Rc<Self>, path: PathBuf, name: Option<String>) {
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let new = path.clone();
                match gio::spawn_blocking(move || std::fs::create_dir_all(&new)).await {
                    Ok(Ok(())) => {
                        let name = name.or_else(|| this.name_after_path());
                        this.go(path, After { name, ..After::default() });
                    }
                    Ok(Err(e)) => this.toast(&tf("Could not create the folder: {}", "No se pudo crear la carpeta: {}", &[&explain(&e)])),
                    Err(_) => {}
                }
            }
        ));
    }

    /// Drops search results at or below a path that was moved away.
    fn forget(self: &Rc<Self>, path: &Path) {
        self.found.borrow_mut().retain(|i| !i.entry().path.starts_with(path));
        if !self.w.search.text().trim().is_empty() {
            self.search_changed();
        }
    }

    fn ask_rename(self: &Rc<Self>) {
        let Some(item) = self.context.take() else { return };
        let from = item.entry().path.clone();
        self.ask_name(t("Rename", "Renombrar"), &item.entry().name, t("_Rename", "_Renombrar"), move |d, name| {
            let (from, to) = (from.clone(), from.with_file_name(name));
            glib::spawn_future_local(clone!(
                #[weak(rename_to = this)]
                d,
                async move {
                    if from == to {
                        return;
                    }
                    let (old, target) = (from.clone(), to.clone());
                    let result = gio::spawn_blocking(move || {
                        // A plain rename would silently replace the other file.
                        if fs::occupied(&target) && !fs::only_case_differs(&from, &target) {
                            return Err(std::io::ErrorKind::AlreadyExists.into());
                        }
                        std::fs::rename(&from, &target)
                    })
                    .await;
                    match result {
                        Ok(Ok(())) => {
                            this.forget(&old);
                            this.reload_then(Some(to));
                        }
                        Ok(Err(e)) => this.toast(&explain(&e)),
                        Err(_) => {}
                    }
                }
            ));
        });
    }

    fn ask_trash(self: &Rc<Self>) {
        let Some(item) = self.context.take() else { return };
        let path = item.entry().path.clone();
        let title = tf("Move “{}” to the trash?", "¿Mover «{}» a la papelera?", &[&item.entry().name]);
        let dialog = adw::AlertDialog::new(Some(&title), None);
        dialog.add_response("cancel", t("_Cancel", "_Cancelar"));
        dialog.add_response("ok", t("_Move to trash", "_Mover a la papelera"));
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.connect_response(
            Some("ok"),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    let path = path.clone();
                    let file = gio::File::for_path(&path);
                    glib::spawn_future_local(async move {
                        match file.trash_future(glib::Priority::DEFAULT).await {
                            Ok(()) => {
                                this.forget(&path);
                                this.reload();
                            }
                            Err(e) => this.toast(e.message()),
                        }
                    });
                }
            ),
        );
        dialog.present(Some(&self.win));
    }
}

fn unbind_cell(_: &gtk::SignalListItemFactory, li: &glib::Object) {
    let cell = li.downcast_ref::<gtk::ListItem>().and_then(|li| li.child());
    if let Some(tile) = cell.and_then(|c| c.first_child()).and_downcast::<Tile>() {
        tile.set_item(None);
    }
}

fn sort_id(key: SortKey) -> &'static str {
    match key {
        SortKey::Name => "name",
        SortKey::Modified => "modified",
        SortKey::Size => "size",
        SortKey::Type => "type",
    }
}

fn sort_key(id: &str) -> Option<SortKey> {
    [SortKey::Name, SortKey::Modified, SortKey::Size, SortKey::Type].into_iter().find(|k| sort_id(*k) == id)
}

/// Folders first, then by `key`; names decide between equals.
fn compare(a: &FileItem, b: &FileItem, key: SortKey, descending: bool) -> Ordering {
    let (x, y) = (a.entry(), b.entry());
    let by_name = || a.sort_key().cmp(b.sort_key()).then_with(|| x.path.cmp(&y.path));
    let flip = |o: Ordering| if descending { o.reverse() } else { o };
    y.is_dir.cmp(&x.is_dir).then_with(|| match key {
        SortKey::Name => flip(by_name()),
        SortKey::Modified => flip(x.mtime.cmp(&y.mtime)).then_with(by_name),
        SortKey::Size if x.is_dir => by_name(),
        SortKey::Size => flip(x.size.cmp(&y.size)).then_with(by_name),
        SortKey::Type => flip(x.content_type.cmp(&y.content_type)).then_with(by_name),
    })
}

/// Our own heading: apps often send a poor title, such as a file type.
fn heading(mode: Mode) -> &'static str {
    match mode {
        Mode::Save => t("Save as", "Guardar como"),
        Mode::SaveMany => t("Save files", "Guardar archivos"),
        Mode::Open { directory: true, .. } => t("Select a folder", "Elegir una carpeta"),
        Mode::Open { multiple: true, .. } => t("Open files", "Abrir archivos"),
        Mode::Open { .. } => t("Open", "Abrir"),
    }
}

fn view_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let sort = gio::Menu::new();
    for (label, key) in [
        (t("Name", "Nombre"), SortKey::Name),
        (t("Modified", "Modificado"), SortKey::Modified),
        (t("Size", "Tamaño"), SortKey::Size),
        (t("Type", "Tipo"), SortKey::Type),
    ] {
        sort.append(Some(label), Some(&format!("dlg.sort::{}", sort_id(key))));
    }
    menu.append_section(Some(t("Sort by", "Ordenar por")), &sort);
    let order = gio::Menu::new();
    order.append(Some(t("Descending", "Descendente")), Some("dlg.descending"));
    order.append(Some(t("Show hidden files", "Mostrar archivos ocultos")), Some("dlg.hidden"));
    menu.append_section(None, &order);
    let zoom = gio::Menu::new();
    zoom.append(Some(t("Larger thumbnails", "Miniaturas más grandes")), Some("dlg.zoom-in"));
    zoom.append(Some(t("Smaller thumbnails", "Miniaturas más pequeñas")), Some("dlg.zoom-out"));
    menu.append_section(None, &zoom);
    menu
}

fn problem_text(p: NameProblem) -> &'static str {
    match p {
        NameProblem::Empty => t("Type a name for the file.", "Escribe un nombre para el archivo."),
        NameProblem::Reserved => t("That name is reserved.", "Ese nombre está reservado."),
        NameProblem::TooLong => t("That name is too long.", "Ese nombre es demasiado largo."),
        NameProblem::BadChar => t("Names cannot contain “/” or line breaks.", "Los nombres no pueden tener «/» ni saltos de línea."),
    }
}

fn explain(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        PermissionDenied => t("permission denied", "permiso denegado").into(),
        NotFound => t("it does not exist", "no existe").into(),
        NotADirectory => t("it is not a folder", "no es una carpeta").into(),
        AlreadyExists => t("that name is already used", "ese nombre ya existe").into(),
        StorageFull => t("the disk is full", "el disco está lleno").into(),
        ReadOnlyFilesystem => t("the disk is read-only", "el disco es de solo lectura").into(),
        _ => e.to_string(),
    }
}

/// Short date: time for today, otherwise day and month, plus year if not this one.
fn when(mtime: i64) -> String {
    let format = || {
        let time = glib::DateTime::from_unix_local(mtime).ok()?;
        let now = glib::DateTime::now_local().ok()?;
        let day = |d: &glib::DateTime| glib::Date::from_dmy(d.day_of_month() as u8, month(d.month()), d.year() as u16).ok().map(|d| d.julian());
        let age = day(&now)? as i64 - day(&time)? as i64;
        let text = match age {
            0 => time.format(t("today %H:%M", "hoy %H:%M")),
            1 => time.format(t("yesterday %H:%M", "ayer %H:%M")),
            _ if time.year() == now.year() => time.format("%-d %b %H:%M"),
            _ => time.format("%-d %b %Y"),
        };
        text.ok().map(String::from)
    };
    format().unwrap_or_default()
}

fn month(n: i32) -> glib::DateMonth {
    use glib::DateMonth::*;
    [January, February, March, April, May, June, July, August, September, October, November, December]
        [(n - 1).clamp(0, 11) as usize]
}
