# FileBrowse

**English** · [Español](README.es.md)

A better **Save as / Open** dialog for Linux, written in Rust (GTK 4 + libadwaita).
It installs as an `xdg-desktop-portal` backend, so browsers and any app that asks for files
through the portal use it. It does not depend on Nautilus or any other file manager.

![Save as dialog with thumbnails and a name conflict](docs/save-en.png)

## Features

- **The path is always editable text at the top.** Type or paste `/path`, `~/path`, `$VAR/path`,
  `file://…`, quoted or with escaped spaces. Pasting a folder goes straight to it; pasting a
  file path goes to its folder and fills in the name. `Tab` completes. If the folder does not
  exist, it offers to create it.
- **Thumbnails** for images, video, PDF, SVG and documents, with its own engine and the standard
  shared cache (`~/.cache/thumbnails`). Five sizes (`Ctrl` + wheel), plus a list view.
- **Never overwrites by accident.** If the name is taken, it shows the existing file and offers
  *Keep both* (the default) or *Replace*, with no extra windows.
- **Sidebar** with personal folders, pinned folders, recent folders and drives.
- **Search** here and in subfolders, ignoring accents: just start typing.
- Create, rename and move to trash; drop a folder on the dialog to go there; free disk space;
  filters and extra options requested by the app.
- English or Spanish interface, following the system (`FILEBROWSE_LANG=es` or `en` to force it).

![Completion while typing a path](docs/path-en.png)

## Install

```sh
./install.sh              # for your user, no root needed
./install.sh --firefox    # also turns the portal on in Firefox
systemctl --user restart filebrowse-portal.service xdg-desktop-portal.service   # or log out and in
```

Requires Rust, GTK ≥ 4.14 and libadwaita ≥ 1.7. Optional: `bubblewrap` (sandboxes the
thumbnailers) and thumbnailers such as `ffmpegthumbnailer`. Chromium-based browsers and Flatpak
apps use the portal by default; Firefox needs `widget.use-xdg-desktop-portal.file-picker = 1`.

`./uninstall.sh` removes it and restores the previous portal configuration.

So far it has been tested on GNOME (Wayland) with Chromium.

## Shortcuts

| Key | Action |
|---|---|
| `Ctrl+L`, `/`, `~` | Type a path |
| `Ctrl+V` over the files | Go to the copied path |
| `Ctrl+F` or typing over the files | Search |
| `Alt+↑` / `Alt+←` / `Alt+→` | Up / back / forward |
| `Ctrl+1` / `Ctrl+2` | Thumbnails / list |
| `Ctrl++` / `Ctrl+-` | Thumbnail size |
| `Ctrl+Shift+N` / `F2` / `Delete` | New folder / rename / trash |
| `Ctrl+D` / `Ctrl+H` | Pin folder / show hidden files |

## From the terminal

```sh
path=$(filebrowse --save report.pdf --folder ~/Documents)
filebrowse --open --multiple --filter '*.png'
```

## License

[MIT](LICENSE)
