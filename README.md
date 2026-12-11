<p align="center">
  <img src="data/icons/maprisma-screenshot.svg" width="96" alt="Maprisma Screenshot icon" />
</p>

# Maprisma Screenshot

Fast, local, privacy-first **Wayland screenshot & OCR utility** in pure Rust (`libcosmic` + `zbus` StatusNotifierItem) for **COSMIC**, **KDE Plasma 6**, and **Hyprland** — with **Ask AI** and a native **MCP server**.

## Highlights

- **Region, Full Screen & Active Window capture** — native Wayland capture (`grim` + `slurp` / `hyprctl` / `spectacle` / `cosmic-screenshot` fallback), optional capture delay (`0s`, `2s`, `5s`), and automatic clipboard copy.
- **Instant local OCR to clipboard** — powered by `tesseract` with configurable language packs (e.g. `eng+deu`). Capture a region and have the extracted text straight in your clipboard in one click or shortcut.
- **Bar icon & COSMIC panel applet** — native COSMIC panel applet (`--applet`) plus a lightweight KDE Plasma / Hyprland StatusNotifierItem tray daemon (`maprisma-screenshot-tray`) with quick capture actions, *Copy Last OCR Text*, and 8-language switcher.
- **Ask AI** — send a captured screenshot or its OCR text straight to your local or configured AI helper directly from the app window.
- **Native MCP server (`--mcp`)** — expose screenshot capture, OCR extraction, and recent history over stdio JSON-RPC to MCP-compatible AI agents (Claude Desktop, Cursor, Pi, etc.).
- **Local history & privacy** — screenshots and metadata stay on your machine with `0600` permissions on settings/history; zero telemetry.
- **Desktop-native look & 8 languages** — follows your COSMIC, KDE, or Hyprland/Maprisma Theme colors, fonts, corners, and skins, with English, Deutsch, Français, Español, Italiano, Português, Nederlands, and Polski.

## Install

```bash
git clone https://github.com/maprisma/maprisma-screenshot.git
cd maprisma-screenshot
chmod +x install.sh
./install.sh
```

This installs:
- `~/.local/bin/maprisma-screenshot` (standalone window, COSMIC panel applet, CLI capture, and MCP server)
- `~/.local/bin/maprisma-screenshot-tray` (KDE / Hyprland StatusNotifierItem bar icon)
- Desktop entries in `~/.local/share/applications/` and autostart in `~/.config/autostart/`

## CLI Flags

| Flag | Action |
| --- | --- |
| `maprisma-screenshot` / `--window` | Open or toggle the standalone screenshot & history window |
| `maprisma-screenshot --applet` | Run as a COSMIC panel applet (also auto-detected inside `cosmic-panel`) |
| `maprisma-screenshot --capture region` | Capture a selected region (`--capture full` or `--capture window` also supported) |
| `maprisma-screenshot --capture region --ocr` | Capture a selected region, run local OCR, and copy text to clipboard |
| `maprisma-screenshot --delay <secs>` | Delay capture by `0`, `2`, or `5` seconds |
| `maprisma-screenshot --mcp` | Run the stdio MCP server for AI agents |

## MCP Server Configuration

Add Maprisma Screenshot to your MCP client configuration:

```json
{
  "mcpServers": {
    "maprisma-screenshot": {
      "command": "/home/YOUR_USER/.local/bin/maprisma-screenshot",
      "args": ["--mcp"]
    }
  }
}
```

## License

MIT — Copyright (c) 2026 uBruckhaus
