#!/usr/bin/env bash
# Build and install Maprisma Screenshot for the current user (no root needed):
#   ~/.local/bin/maprisma-screenshot(-tray)            the applet / window / MCP server and KDE+Hyprland tray
#   ~/.local/share/applications/…desktop               the COSMIC applet and the standalone window entry
#   ~/.config/autostart/….Tray.desktop                 the tray icon on KDE and Hyprland
#   ~/.local/share/icons/hicolor/scalable/apps/…svg    symbolic and full-color screenshot icons
# On COSMIC add it in Settings › Desktop › Panel › Applets.
set -euo pipefail
cd "$(dirname "$0")"
id=io.github.ubruckhaus.CosmicMaprismaScreenshot
data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="$HOME/.local/bin"

cargo build --release
install -Dm755 target/release/maprisma-screenshot "$bin/maprisma-screenshot"
install -Dm755 target/release/maprisma-screenshot-tray "$bin/maprisma-screenshot-tray"

install -Dm644 "data/icons/$id-symbolic.svg" "$data/icons/hicolor/scalable/apps/$id-symbolic.svg"
install -Dm644 "data/icons/maprisma-screenshot.svg" "$data/icons/hicolor/scalable/apps/maprisma-screenshot.svg"

install -d "$data/applications"
desktop_arg() {
    local v=$1
    v=${v//\\/\\\\}
    v=${v//\"/\\\"}
    v=${v//\`/\\\`}
    v=${v//\$/\\\$}
    v="\"$v\""
    v=${v//\\/\\\\}
    v=${v//\%/%%}
    printf '%s' "$v"
}
app_exec=$(desktop_arg "$bin/maprisma-screenshot")
tray_exec=$(desktop_arg "$bin/maprisma-screenshot-tray")

# COSMIC panel applet desktop entry
while IFS= read -r line; do
    if [[ $line == Exec=* ]]; then
        printf 'Exec=%s --applet\n' "$app_exec"
    else
        printf '%s\n' "$line"
    fi
done < "data/$id.desktop" > "$data/applications/$id.desktop"

# Standalone window desktop entry
cat > "$data/applications/$id.Window.desktop" <<EOF
[Desktop Entry]
Type=Application
$(sed -n '/^Name/p; /^Comment/p' "data/$id.desktop")
Exec=$app_exec --window
Icon=maprisma-screenshot
Terminal=false
NoDisplay=false
Categories=Utility;Graphics;
StartupWMClass=$id.Window
EOF

# Autostart tray on KDE & Hyprland
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
install -d "$autostart"
# A tray the user hid (Maprisma Settings › Bar adds Hidden=true) stays hidden.
hidden=0; grep -qsx Hidden=true "$autostart/$id.Tray.desktop" && hidden=1
cat > "$autostart/$id.Tray.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Maprisma Screenshot Tray
Name[de]=Maprisma Screenshot – Tray
Name[fr]=Maprisma Screenshot – Zone de notification
Name[es]=Maprisma Screenshot – Bandeja
Name[it]=Maprisma Screenshot – Area di notifica
Name[pt]=Maprisma Screenshot – Bandeja
Name[nl]=Maprisma Screenshot – Systeemvak
Name[pl]=Maprisma Screenshot – Zasobnik
Exec=$tray_exec
Icon=$id-symbolic
Terminal=false
OnlyShowIn=KDE;Hyprland;
EOF
if (( hidden )); then echo Hidden=true >> "$autostart/$id.Tray.desktop"; fi

gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
echo "Installed Maprisma Screenshot. On COSMIC add “Maprisma Screenshot” in Settings › Desktop › Panel › Applets."
