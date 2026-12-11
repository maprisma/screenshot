#!/usr/bin/env python3
"""Build the Maprisma Screenshot AppImage: dist/Maprisma-Screenshot-<version>-x86_64.AppImage and its SHA-256.

Builds the release binaries with cargo, stages an AppDir with the standalone --window desktop entry,
icons, and AppRun, then packs it with the pinned appimagetool and runtime (no downloads while building):

    packaging/build-appimage.py [--tool <appimagetool>] [--runtime <runtime-x86_64>] [--skip-build]
"""
import argparse
import json
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.dont_write_bytecode = True
import appimage  # noqa: E402  (packaging/appimage.py)

APP_ID = 'io.github.ubruckhaus.CosmicMaprismaScreenshot'
DESKTOP_ID = f'{APP_ID}.Window'
ICON_STEM = 'maprisma-screenshot'
DESKTOP = f'''[Desktop Entry]
Type=Application
Name=Maprisma Screenshot
Name[de]=Maprisma Screenshot
Name[fr]=Maprisma Screenshot
Name[es]=Maprisma Screenshot
Name[it]=Maprisma Screenshot
Name[pt]=Maprisma Screenshot
Name[nl]=Maprisma Screenshot
Name[pl]=Maprisma Screenshot
Comment=Fast, local Wayland screenshot & OCR tool with bar icon, Ask AI, and MCP server
Comment[de]=Schnelles, lokales Wayland-Screenshot- & OCR-Tool mit Leistensymbol, Ask AI und MCP-Server
Comment[fr]=Outil local rapide de capture d'écran et OCR Wayland avec icône de barre, Ask AI et serveur MCP
Comment[es]=Herramienta local rápida de capturas y OCR para Wayland con icono de barra, Ask AI y servidor MCP
Comment[it]=Strumento locale veloce di screenshot e OCR per Wayland con icona nella barra, Ask AI e server MCP
Comment[pt]=Ferramenta local rápida de captura de ecrã e OCR para Wayland com ícone na barra, Ask AI e servidor MCP
Comment[nl]=Snelle lokale Wayland-schermafbeelding- en OCR-tool met balkicoon, Ask AI en MCP-server
Comment[pl]=Szybkie lokalne narzędzie zrzutów ekranu i OCR dla Wayland z ikoną paska, Ask AI i serwerem MCP
Exec=maprisma-screenshot --window
Icon={ICON_STEM}
Terminal=false
Categories=Utility;Graphics;
StartupWMClass={DESKTOP_ID}
'''

APPRUN = '''#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
export PATH="$here/usr/bin:$PATH"
if [ "$#" -eq 0 ]; then
    exec "$here/usr/bin/maprisma-screenshot" --window
fi
exec "$here/usr/bin/maprisma-screenshot" "$@"
'''


def version() -> str:
    return tomllib.loads((ROOT / 'Cargo.toml').read_text())['package']['version']


def release_dir() -> Path:
    meta = subprocess.check_output(
        ['cargo', 'metadata', '--no-deps', '--format-version', '1'],
        cwd=ROOT,
        text=True,
    )
    return Path(json.loads(meta)['target_directory']) / 'release'


def install_file(src: Path, dst: Path, mode: int) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)
    dst.chmod(mode)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--tool', type=Path, help='appimagetool (default: the pinned, checked one)')
    parser.add_argument('--runtime', type=Path, help='type2 runtime (default: the pinned, checked one)')
    parser.add_argument('--skip-build', action='store_true')
    args = parser.parse_args()

    ver = version()
    try:
        tool, runtime = appimage.tools(args.tool, args.runtime)
    except appimage.AppImageError as error:
        sys.exit(f'Error: {error}')

    if not args.skip_build:
        subprocess.run(['cargo', 'build', '--release'], cwd=ROOT, check=True)

    release = release_dir()
    dist = ROOT / 'dist'
    dist.mkdir(exist_ok=True)
    out = dist / f'Maprisma-Screenshot-{ver}-x86_64.AppImage'

    with tempfile.TemporaryDirectory(prefix='appimage-usr-', dir=dist) as temp:
        usr = Path(temp) / 'usr'
        usr_bin = usr / 'bin'
        usr_share = usr / 'share'
        icons_dir = usr_share / 'icons/hicolor/scalable/apps'
        apps_dir = usr_share / 'applications'

        for name in ('maprisma-screenshot', 'maprisma-screenshot-tray'):
            install_file(release / name, usr_bin / name, 0o755)

        for icon in sorted((ROOT / 'data/icons').glob('*.svg')):
            install_file(icon, icons_dir / icon.name, 0o644)

        apps_dir.mkdir(parents=True, exist_ok=True)
        desktop = apps_dir / f'{DESKTOP_ID}.desktop'
        desktop.write_text(DESKTOP)
        try:
            digest = appimage.build(
                out=out,
                desktop=desktop,
                icon=icons_dir / f'{ICON_STEM}.svg',
                apprun=APPRUN,
                usr=usr,
                license_file=ROOT / 'LICENSE',
                tool=tool,
                runtime=runtime,
            )
        except appimage.AppImageError as error:
            sys.exit(f'Error: {error}')

    print(f'\n{out}\nsha256 {digest}')


if __name__ == '__main__':
    main()
