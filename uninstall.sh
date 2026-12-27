#!/usr/bin/env bash
# Removes FileBrowse and puts the previous portal configuration back.
set -euo pipefail
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
CONF=${XDG_CONFIG_HOME:-$HOME/.config}
KEY=org.freedesktop.impl.portal.FileChooser
NAME=org.freedesktop.impl.portal.desktop.filebrowse

for file in "$CONF"/xdg-desktop-portal/*portals.conf; do
  [[ -f $file ]] || continue
  before=$file.before-filebrowse
  S='[[:space:]]*'
  if [[ -e $file.filebrowse-new ]] && cmp -s "$file" "$file.filebrowse-new"; then
    rm -f "$file"
  elif grep -qE "^$S$KEY$S=${S}filebrowse(;|$)" "$file"; then
    # Undo only our own edit; other changes made since are kept.
    if [[ -e $before ]] && ! grep -q "^$S$KEY$S=" "$before"; then
      sed -i --follow-symlinks "/^$S$KEY$S=/d" "$file"
    else
      sed -i -E --follow-symlinks -e "s/^($S$KEY$S=$S)filebrowse;?/\1/" -e "/^$S$KEY$S=$S\$/d" "$file"
    fi
  fi
  rm -f "$before" "$file.filebrowse-new"
done
systemctl --user stop filebrowse-portal.service 2>/dev/null || true
rm -f "$HOME/.local/bin/filebrowse" \
  "$DATA/xdg-desktop-portal/portals/filebrowse.portal" \
  "$DATA/dbus-1/services/$NAME.service" \
  "$CONF/systemd/user/filebrowse-portal.service" \
  "$DATA/applications/io.github.filebrowse.FileBrowse.desktop"
systemctl --user daemon-reload 2>/dev/null || true
echo "Removed. Restart the portal to finish: systemctl --user restart xdg-desktop-portal.service"
