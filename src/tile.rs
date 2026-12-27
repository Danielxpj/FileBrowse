//! Draws a file's thumbnail, or its icon until there is one.
use crate::item::FileItem;
use gtk::glib::{self, prelude::*, subclass::prelude::*};
use gtk::{gdk, graphene, gsk, prelude::*, subclass::prelude::*};
use std::cell::{Cell, RefCell};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Tile {
        pub size: Cell<i32>,
        pub item: RefCell<Option<FileItem>>,
        pub handler: RefCell<Option<glib::SignalHandlerId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Tile {
        const NAME: &'static str = "FileBrowseTile";
        type Type = super::Tile;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("tile");
            klass.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Tile {
        fn dispose(&self) {
            self.obj().set_item(None);
        }
    }

    impl WidgetImpl for Tile {
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let s = self.size.get();
            (s, s, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(item) = self.item.borrow().clone() else { return };
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            match item.thumbnail() {
                Some(texture) => self.draw_thumbnail(snapshot, &texture, w, h, item.entry().content_type.starts_with("video/")),
                None => {
                    // Large tiles get a slightly smaller icon so names stay the anchor.
                    let side = self.size.get().min(128) as f32 * if self.size.get() > 40 { 0.8 } else { 1.0 };
                    self.draw_icon(snapshot, &item.icon(), side, w, h);
                }
            }
        }
    }

    impl Tile {
        fn draw_icon(&self, snapshot: &gtk::Snapshot, icon: &gtk::gio::Icon, side: f32, w: f32, h: f32) {
            let obj = self.obj();
            let paintable = gtk::IconTheme::for_display(&obj.display()).lookup_by_gicon(
                icon,
                side as i32,
                obj.scale_factor(),
                obj.direction(),
                gtk::IconLookupFlags::empty(),
            );
            snapshot.save();
            snapshot.translate(&graphene::Point::new(((w - side) / 2.0).round(), ((h - side) / 2.0).round()));
            paintable.snapshot(snapshot, side as f64, side as f64);
            snapshot.restore();
        }

        fn draw_thumbnail(&self, snapshot: &gtk::Snapshot, texture: &gdk::Texture, w: f32, h: f32, video: bool) {
            let obj = self.obj();
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            // Fit inside, but do not blow small pictures up.
            let scale = (w / tw).min(h / th).min(1.0);
            let (dw, dh) = ((tw * scale).max(1.0), (th * scale).max(1.0));
            let rect = graphene::Rect::new(((w - dw) / 2.0).round(), ((h - dh) / 2.0).round(), dw, dh);
            let radius = if self.size.get() > 40 { 6.0 } else { 3.0 };
            let rounded = gsk::RoundedRect::from_rect(rect, radius);
            snapshot.push_rounded_clip(&rounded);
            snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Trilinear, &rect);
            snapshot.pop();
            let mut line = obj.color();
            line.set_alpha(0.14);
            snapshot.append_border(&rounded, &[1.0; 4], &[line; 4]);
            if video && self.size.get() > 40 {
                self.draw_play(snapshot, w / 2.0, h / 2.0);
            }
        }

        fn draw_play(&self, snapshot: &gtk::Snapshot, x: f32, y: f32) {
            let r = (self.size.get() as f32 * 0.13).clamp(11.0, 22.0);
            let circle = graphene::Rect::new(x - r, y - r, r * 2.0, r * 2.0);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(circle, r));
            snapshot.append_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.6), &circle);
            snapshot.pop();
            let t = gsk::PathBuilder::new();
            t.move_to(x - r * 0.3, y - r * 0.45);
            t.line_to(x + r * 0.5, y);
            t.line_to(x - r * 0.3, y + r * 0.45);
            t.close();
            snapshot.append_fill(&t.to_path(), gsk::FillRule::Winding, &gdk::RGBA::WHITE);
        }
    }
}

glib::wrapper! {
    pub struct Tile(ObjectSubclass<imp::Tile>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Tile {
    pub fn new(size: i32) -> Self {
        let tile: Self = glib::Object::new();
        tile.imp().size.set(size);
        tile.connect_scale_factor_notify(|tile| {
            if let Some(item) = &*tile.imp().item.borrow() {
                crate::thumbs::request(item, tile.imp().size.get() * tile.scale_factor());
            }
        });
        tile.set_halign(gtk::Align::Center);
        tile.set_valign(gtk::Align::Center);
        tile
    }

    pub fn set_item(&self, item: Option<&FileItem>) {
        let imp = self.imp();
        if imp.item.borrow().as_ref() == item {
            return;
        }
        if let Some(old) = imp.item.take() {
            if let Some(id) = imp.handler.take() {
                old.disconnect(id);
            }
            let users = old.imp().users.get().saturating_sub(1);
            old.imp().users.set(users);
            // The same item may still be shown by another tile.
            if users == 0 {
                crate::thumbs::cancel(&old);
            }
        }
        if let Some(item) = item {
            let id = item.connect_thumbnail_notify(glib::clone!(
                #[weak(rename_to = tile)]
                self,
                move |_| tile.queue_draw()
            ));
            imp.handler.replace(Some(id));
            imp.item.replace(Some(item.clone()));
            item.imp().users.set(item.imp().users.get() + 1);
            crate::thumbs::request(item, imp.size.get() * self.scale_factor());
        }
        self.queue_draw();
    }
}
