//! A file or folder as a list-model object, with its thumbnail once loaded.
use crate::fs::Entry;
use crate::pathutil::fold;
use gtk::glib::{self, prelude::*, subclass::prelude::*};
use gtk::{gdk, gio};
use std::cell::{Cell, OnceCell, RefCell};

mod imp {
    use super::*;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::FileItem)]
    pub struct FileItem {
        #[property(get, set, nullable)]
        pub thumbnail: RefCell<Option<gdk::Texture>>,
        pub entry: OnceCell<Entry>,
        pub folded: OnceCell<String>,
        pub sort_key: OnceCell<glib::FilenameCollationKey>,
        /// Pixel size the current thumbnail was made for; 0 when there is none.
        pub loaded_px: Cell<i32>,
        /// Request currently in the thumbnail queue.
        pub pending: Cell<u64>,
        pub failed: Cell<bool>,
        /// Tiles showing this item right now.
        pub users: Cell<u32>,
        /// Largest thumbnail those tiles asked for.
        pub wanted_px: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileItem {
        const NAME: &'static str = "FileBrowseItem";
        type Type = super::FileItem;
    }

    #[glib::derived_properties]
    impl ObjectImpl for FileItem {}
}

glib::wrapper! {
    pub struct FileItem(ObjectSubclass<imp::FileItem>);
}

impl FileItem {
    pub fn new(entry: Entry) -> Self {
        let item: Self = glib::Object::new();
        let imp = item.imp();
        let _ = imp.folded.set(fold(&entry.name));
        let _ = imp.sort_key.set(glib::FilenameCollationKey::from(&entry.name));
        let _ = imp.entry.set(entry);
        item
    }

    pub fn entry(&self) -> &Entry {
        self.imp().entry.get().expect("FileItem is always built with an entry")
    }

    pub fn folded(&self) -> &str {
        self.imp().folded.get().map_or("", |s| s)
    }

    pub fn sort_key(&self) -> &glib::FilenameCollationKey {
        self.imp().sort_key.get().expect("FileItem is always built with a sort key")
    }

    pub fn icon(&self) -> gio::Icon {
        let e = self.entry();
        if e.is_dir {
            crate::places::folder_icon(&e.path)
        } else {
            gio::content_type_get_icon(&e.content_type)
        }
    }
}
