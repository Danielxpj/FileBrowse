# FileBrowse

[English](README.md) · **Español**

Un diálogo **Guardar como / Abrir** mejor para Linux, escrito en Rust (GTK 4 + libadwaita).
Se instala como *backend* de `xdg-desktop-portal`, así que lo usan los navegadores y
cualquier app que pida archivos por el portal. No usa Nautilus ni ningún otro gestor de archivos.

![Diálogo Guardar como con miniaturas y aviso de nombre repetido](docs/save-es.png)

## Qué hace

- **Ruta como texto siempre arriba.** Escribe o pega: `/ruta`, `~/ruta`, `$VAR/ruta`,
  `file://…`, entre comillas o con espacios escapados. Al pegar una carpeta va directo a ella;
  al pegar una ruta con archivo, va a la carpeta y rellena el nombre. `Tab` completa.
  Si la carpeta no existe, ofrece crearla.
- **Miniaturas** de imágenes, vídeo, PDF, SVG y documentos, con motor propio y la caché
  estándar compartida (`~/.cache/thumbnails`). Cinco tamaños (`Ctrl` + rueda) y vista de lista.
- **Nunca sobrescribe por accidente.** Si el nombre existe, muestra el archivo actual y ofrece
  *Conservar ambos* (por defecto) o *Reemplazar*, sin ventanas extra.
- **Barra lateral** con carpetas personales, fijadas, recientes y unidades.
- **Búsqueda** aquí y en subcarpetas, sin distinguir tildes: basta con empezar a escribir.
- Crear, renombrar y enviar a la papelera; arrastrar una carpeta al diálogo para ir a ella;
  espacio libre en disco; filtros y opciones que pida la app.
- Interfaz en español o inglés según el sistema (`FILEBROWSE_LANG=es` para forzarlo).

![Autocompletado al escribir una ruta](docs/path-es.png)

## Instalar

```sh
./install.sh              # para tu usuario, sin root
./install.sh --firefox    # además activa el portal en Firefox
systemctl --user restart filebrowse-portal.service xdg-desktop-portal.service   # o cierra sesión y vuelve a entrar
```

Requiere Rust, GTK ≥ 4.14 y libadwaita ≥ 1.7. Opcionales: `bubblewrap` (aísla los generadores
de miniaturas) y generadores como `ffmpegthumbnailer`. Los navegadores basados en Chromium y las apps
Flatpak usan el portal por defecto; Firefox necesita `widget.use-xdg-desktop-portal.file-picker = 1`.

`./uninstall.sh` lo quita y restaura la configuración anterior del portal.

Por ahora está probado en GNOME (Wayland) con Chromium.

## Atajos

| Tecla | Acción |
|---|---|
| `Ctrl+L`, `/`, `~` | Escribir una ruta |
| `Ctrl+V` sobre los archivos | Ir a la ruta copiada |
| `Ctrl+F` o escribir sobre los archivos | Buscar |
| `Alt+↑` / `Alt+←` / `Alt+→` | Subir / atrás / adelante |
| `Ctrl+1` / `Ctrl+2` | Miniaturas / lista |
| `Ctrl++` / `Ctrl+-` | Tamaño de miniatura |
| `Ctrl+Mayús+N` / `F2` / `Supr` | Carpeta nueva / renombrar / papelera |
| `Ctrl+D` / `Ctrl+H` | Fijar carpeta / ver ocultos |

## Desde la terminal

```sh
ruta=$(filebrowse --save informe.pdf --folder ~/Documents)
filebrowse --open --multiple --filter '*.png'
```

## Licencia

[MIT](LICENSE)
