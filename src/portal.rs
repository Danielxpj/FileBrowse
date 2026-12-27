//! `org.freedesktop.impl.portal.FileChooser` service.
use crate::dialog::Dialog;
use crate::pathutil::{path_from_bytes, sanitize_name};
use crate::request::{Choice, Filter, Mode, Outcome, RawFilter, Request};
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, Variant, VariantDict};
use std::rc::Rc;

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.filebrowse";
const PATH: &str = "/org/freedesktop/portal/desktop";

const XML: &str = r#"<node>
  <interface name="org.freedesktop.impl.portal.FileChooser">
    <method name="OpenFile">
      <arg type="o" name="handle" direction="in"/><arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/><arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/><arg type="a{sv}" name="results" direction="out"/>
    </method>
    <method name="SaveFile">
      <arg type="o" name="handle" direction="in"/><arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/><arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/><arg type="a{sv}" name="results" direction="out"/>
    </method>
    <method name="SaveFiles">
      <arg type="o" name="handle" direction="in"/><arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/><arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/><arg type="a{sv}" name="results" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.impl.portal.Request">
    <method name="Close"/>
  </interface>
</node>"#;

/// Runs the service until the bus name is lost.
pub fn serve() -> glib::ExitCode {
    let main_loop = glib::MainLoop::new(None, false);
    let node = gio::DBusNodeInfo::for_xml(XML).expect("built-in interface description is valid");
    let failed = Rc::new(std::cell::Cell::new(false));
    let _owner = gio::bus_own_name(
        gio::BusType::Session,
        BUS_NAME,
        gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE,
        move |conn, _| {
            let node = node.clone();
            let iface = node.lookup_interface("org.freedesktop.impl.portal.FileChooser").expect("declared above");
            let result = conn
                .register_object(PATH, &iface)
                .method_call(move |conn, _, _, _, method, params, invocation| {
                    call(&conn, &node, method, &params, invocation);
                })
                .build();
            if let Err(e) = result {
                eprintln!("filebrowse: cannot export the portal: {e}");
            }
        },
        |_, _| {},
        glib::clone!(
            #[strong]
            main_loop,
            #[strong]
            failed,
            move |_, name| {
                eprintln!("filebrowse: lost or could not own {name}");
                failed.set(true);
                main_loop.quit();
            }
        ),
    );
    main_loop.run();
    if failed.get() { glib::ExitCode::FAILURE } else { glib::ExitCode::SUCCESS }
}

fn call(conn: &gio::DBusConnection, node: &gio::DBusNodeInfo, method: &str, params: &Variant, invocation: gio::DBusMethodInvocation) {
    type Args = (glib::variant::ObjectPath, String, String, String, Variant);
    let Some((handle, app_id, parent, title, options)) = parse_args(params) as Option<Args> else {
        invocation.return_dbus_error("org.freedesktop.DBus.Error.InvalidArgs", "Unexpected arguments");
        return;
    };
    let mut request = parse_options(method, &VariantDict::new(Some(&options)));
    request.app_id = app_id;
    request.parent = parent;
    request.title = title;
    let opening = matches!(request.mode, Mode::Open { .. });

    // The frontend closes the request through this object when the app goes away.
    let registration = Rc::new(std::cell::RefCell::new(None));
    let dialog = Dialog::open(
        request,
        glib::clone!(
            #[strong]
            conn,
            #[strong]
            registration,
            move |outcome| {
                if let Some(id) = registration.take() {
                    let _ = conn.unregister_object(id);
                }
                let (code, results) = reply(outcome, opening);
                invocation.return_value(Some(&Variant::tuple_from_iter([code.to_variant(), results])));
            }
        ),
    );
    let iface = node.lookup_interface("org.freedesktop.impl.portal.Request").expect("declared above");
    let weak = Rc::downgrade(&dialog);
    let result = conn
        .register_object(handle.as_str(), &iface)
        .method_call(move |_, _, _, _, _, _, invocation| {
            invocation.return_value(None);
            if let Some(dialog) = weak.upgrade() {
                dialog.finish(None);
            }
        })
        .build();
    match result {
        Ok(id) => {
            registration.replace(Some(id));
        }
        Err(e) => eprintln!("filebrowse: cannot export request: {e}"),
    }
}

fn parse_args(params: &Variant) -> Option<(glib::variant::ObjectPath, String, String, String, Variant)> {
    if params.n_children() != 5 {
        return None;
    }
    Some((
        params.child_value(0).get()?,
        params.child_value(1).get()?,
        params.child_value(2).get()?,
        params.child_value(3).get()?,
        params.child_value(4),
    ))
}

fn parse_options(method: &str, o: &VariantDict) -> Request {
    let flag = |k: &str| o.lookup::<bool>(k).ok().flatten();
    let text = |k: &str| o.lookup::<String>(k).ok().flatten().filter(|s| !s.is_empty());
    let path = |k: &str| o.lookup::<Vec<u8>>(k).ok().flatten().and_then(|b| path_from_bytes(&b));

    let mut r = Request::new(match method {
        "SaveFile" => Mode::Save,
        "SaveFiles" => Mode::SaveMany,
        _ => Mode::Open {
            multiple: flag("multiple").unwrap_or(false),
            directory: flag("directory").unwrap_or(false),
        },
    });
    r.modal = flag("modal").unwrap_or(true);
    r.accept_label = text("accept_label");
    r.filters = o
        .lookup::<Vec<RawFilter>>("filters")
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .map(Filter::from)
        .collect();
    r.current_filter = o.lookup::<RawFilter>("current_filter").ok().flatten().map(Filter::from);
    // On its own it applies unconditionally.
    if r.filters.is_empty() {
        r.filters.extend(r.current_filter.clone());
    }
    type RawChoice = (String, String, Vec<(String, String)>, String);
    r.choices = o
        .lookup::<Vec<RawChoice>>("choices")
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .map(|(id, label, options, initial)| Choice { id, label, options, initial })
        .collect();
    r.name = text("current_name").map(|n| sanitize_name(&n));
    r.folder = path("current_folder");
    if let Some(file) = path("current_file") {
        if r.name.is_none() {
            r.name = file.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        if let Some(parent) = file.parent().filter(|p| p.is_absolute()) {
            r.folder = Some(parent.to_path_buf());
        }
    }
    r.files = o
        .lookup::<Vec<Vec<u8>>>("files")
        .ok()
        .flatten()
        .unwrap_or_default()
        .iter()
        .filter_map(|b| path_from_bytes(b))
        .map(|p| sanitize_name(&p.to_string_lossy()))
        .collect();
    r
}

fn reply(outcome: Outcome, opening: bool) -> (u32, Variant) {
    let results = VariantDict::new(None);
    let Some(s) = outcome else { return (1, results.end()) };
    // Not `File::uri`, which gives sftp:// and the like for GVfs mounts.
    let uris: Vec<String> = s.paths.iter().filter_map(|p| glib::filename_to_uri(p, None).ok()).map(Into::into).collect();
    results.insert("uris", uris);
    results.insert("choices", s.choices);
    if let Some(f) = s.filter {
        results.insert("current_filter", f.raw());
    }
    if opening {
        results.insert("writable", true);
    }
    (0, results.end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_description_is_valid() {
        let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
        assert!(node.lookup_interface("org.freedesktop.impl.portal.FileChooser").is_some());
        assert!(node.lookup_interface("org.freedesktop.impl.portal.Request").is_some());
    }

    #[test]
    fn reads_save_options() {
        let o = VariantDict::new(None);
        o.insert("current_name", "a/b.png");
        o.insert("current_folder", b"/tmp/x\0".to_vec());
        o.insert("filters", vec![("PNG".to_owned(), vec![(0u32, "*.png".to_owned())])]);
        o.insert("choices", vec![("enc".to_owned(), "Enc".to_owned(), Vec::<(String, String)>::new(), "true".to_owned())]);
        let r = parse_options("SaveFile", &VariantDict::new(Some(&o.end())));
        assert_eq!(r.mode, Mode::Save);
        assert_eq!(r.name.as_deref(), Some("a_b.png"));
        assert_eq!(r.folder.as_deref(), Some(std::path::Path::new("/tmp/x")));
        assert_eq!(r.filters[0].name, "PNG");
        assert_eq!(r.choices[0].initial, "true");
        assert!(r.modal);
    }

    #[test]
    fn current_file_sets_both() {
        let o = VariantDict::new(None);
        o.insert("current_file", b"/tmp/y/doc.txt\0".to_vec());
        let r = parse_options("SaveFile", &VariantDict::new(Some(&o.end())));
        assert_eq!(r.name.as_deref(), Some("doc.txt"));
        assert_eq!(r.folder.as_deref(), Some(std::path::Path::new("/tmp/y")));
    }

    #[test]
    fn reply_has_portal_types() {
        let s = crate::request::Selection {
            paths: vec!["/a b".into()],
            choices: vec![],
            filter: Some(Filter { name: "x".into(), rules: vec![(1, "image/png".into())] }),
        };
        let (code, v) = reply(Some(s), false);
        assert_eq!(code, 0);
        let d = VariantDict::new(Some(&v));
        assert_eq!(d.lookup::<Vec<String>>("uris").unwrap().unwrap(), ["file:///a%20b"]);
        assert_eq!(d.lookup_value("choices", None).unwrap().type_().as_str(), "a(ss)");
        assert_eq!(d.lookup_value("current_filter", None).unwrap().type_().as_str(), "(sa(us))");
        assert_eq!(reply(None, false).0, 1);
    }
}
