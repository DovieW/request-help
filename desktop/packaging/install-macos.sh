#!/bin/sh
set -eu
source=${1:?Pass the signed and notarized Request Help.app}
destination="$HOME/Applications/Request Help.app"
if [ -e "$destination" ]; then
    printf '%s\n' 'Request Help is already installed. Use its update command.' >&2
    exit 1
fi
/usr/bin/codesign --verify --deep --strict "$source"
/usr/sbin/spctl --assess --type execute "$source"
mkdir -p "$HOME/Applications" "$HOME/Library/LaunchAgents"
/usr/bin/ditto "$source" "$destination"
if [ -d "$HOME/Desktop" ] && [ ! -e "$HOME/Desktop/Request Help.app" ]; then
    ln -s "$destination" "$HOME/Desktop/Request Help.app"
fi
agent="$HOME/Library/LaunchAgents/dev.doview.request-help.watch.plist"
/usr/bin/plutil -create xml1 "$agent"
/usr/bin/plutil -insert Label -string dev.doview.request-help.watch "$agent"
/usr/bin/plutil -insert ProgramArguments -json '[]' "$agent"
/usr/bin/plutil -insert ProgramArguments.0 -string "$destination/Contents/MacOS/request-help" "$agent"
/usr/bin/plutil -insert ProgramArguments.1 -string '--watch' "$agent"
/usr/bin/plutil -insert RunAtLoad -bool true "$agent"
