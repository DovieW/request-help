#!/bin/sh
set -eu
binary=${1:?Pass the release request-help executable}
destination="$HOME/.local/bin/request-help"
install -Dm755 "$binary" "$destination"
apps=${XDG_DATA_HOME:-"$HOME/.local/share"}/applications
autostart=${XDG_CONFIG_HOME:-"$HOME/.config"}/autostart
mkdir -p "$apps" "$autostart"
cat > "$apps/request-help.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=Request help from Dovie
Exec="$destination"
Terminal=false
Categories=Utility;
ENTRY
cat > "$autostart/request-help-watch.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=Request help notifications
Exec="$destination" --watch
Terminal=false
NoDisplay=true
ENTRY
desktop=$(xdg-user-dir DESKTOP 2>/dev/null || printf '%s/Desktop' "$HOME")
if [ -d "$desktop" ] && [ "$desktop" != "$HOME" ]; then
    install -m755 "$apps/request-help.desktop" "$desktop/request-help.desktop"
fi
