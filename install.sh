#!/usr/bin/env bash
# Installs FileBrowse for the current user (no root) and makes it the
# file dialog used by apps that go through xdg-desktop-portal.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

DATA=${XDG_DATA_HOME:-$HOME/.local/share}
CONF=${XDG_CONFIG_HOME:-$HOME/.config}
BIN=$HOME/.local/bin/filebrowse
KEY=org.freedesktop.impl.portal.FileChooser
NAME=org.freedesktop.impl.portal.desktop.filebrowse

cargo build --release --locked
install -Dm755 "${CARGO_TARGET_DIR:-target}/release/filebrowse" "$BIN"

fill() { mkdir -p "$(dirname "$2")"; sed "s|@BIN@|$BIN|g" "$1" >"$2"; }
install -Dm644 data/filebrowse.portal "$DATA/xdg-desktop-portal/portals/filebrowse.portal"
fill data/$NAME.service.in "$DATA/dbus-1/services/$NAME.service"
fill data/filebrowse-portal.service.in "$CONF/systemd/user/filebrowse-portal.service"
fill data/io.github.filebrowse.FileBrowse.desktop.in "$DATA/applications/io.github.filebrowse.FileBrowse.desktop"

# Only one configuration file is read, the first of this list. Edit it, or
# start from a copy, so that the other portals keep their backends.
desktops=$(tr ':A-Z' ' a-z' <<<"${XDG_CURRENT_DESKTOP:-}")
target='' source='' created=''
for dir in "$CONF" /etc/xdg /etc "$DATA" /usr/local/share /usr/share; do
  for name in $(printf '%s-portals.conf ' $desktops) portals.conf; do
    [[ -f $dir/xdg-desktop-portal/$name ]] || continue
    source=$dir/xdg-desktop-portal/$name
    target=$CONF/xdg-desktop-portal/$name
    break 2
  done
done
target=${target:-$CONF/xdg-desktop-portal/portals.conf}
mkdir -p "$(dirname "$target")"
if [[ -z $source ]]; then
  printf '[preferred]\n' >"$target"
  created=1
  cp "$target" "$target.before-filebrowse"
elif [[ $source != "$target" ]]; then
  cp "$source" "$target"
  created=1
  cp "$target" "$target.before-filebrowse"
elif [[ ! -e $target.before-filebrowse && ! -e $target.filebrowse-new ]]; then
  cp "$target" "$target.before-filebrowse"
fi
S='[[:space:]]*'
value_of() { sed -n "s/^$S$1$S=$S//p" "$target" | tail -n1; }
current=$(value_of "$KEY")
if [[ $current != filebrowse* ]]; then
  # What was used before stays as fallback.
  fallback=${current:-$(value_of default)}
  value="filebrowse;${fallback:-gtk;}"
  if [[ -n $current ]]; then
    sed -i --follow-symlinks "s|^$S$KEY$S=.*|$KEY=$value|" "$target"
  elif grep -q "^$S\[preferred\]" "$target"; then
    sed -i --follow-symlinks "0,/^$S\[preferred\].*/s||[preferred]\n$KEY=$value|" "$target"
  else
    printf '\n[preferred]\n%s=%s\n' "$KEY" "$value" >>"$target"
  fi
fi
[[ $(value_of "$KEY") == filebrowse* ]] || { echo "Could not edit $target" >&2; exit 1; }
# Lets uninstall.sh tell whether this file was changed since.
[[ -z $created ]] || cp "$target" "$target.filebrowse-new"

# Firefox outside Flatpak uses the portal only when told to.
if [[ ${1:-} == --firefox ]]; then
  for base in "$HOME/.mozilla/firefox" "$CONF/mozilla/firefox"; do
    for prefs in "$base"/*/prefs.js; do
      [[ -f $prefs ]] || continue
      js=$(dirname "$prefs")/user.js
      grep -qs use-xdg-desktop-portal.file-picker "$js" ||
        echo 'user_pref("widget.use-xdg-desktop-portal.file-picker", 1);' >>"$js"
      echo "Firefox: $js"
    done
  done
fi

systemctl --user daemon-reload 2>/dev/null || true
gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
  --method org.freedesktop.DBus.ReloadConfig >/dev/null 2>&1 || true

echo "Installed: $BIN"
echo "Portal configuration: $target"
echo "To start using it now (or log out and in):"
echo "  systemctl --user restart filebrowse-portal.service xdg-desktop-portal.service"
