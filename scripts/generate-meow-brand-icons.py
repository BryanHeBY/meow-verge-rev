#!/usr/bin/env python3
"""Regenerate bundled PNG, ICO and ICNS from the Meow Verge vector mark."""

import argparse
from pathlib import Path
import struct
import subprocess
import tempfile
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
MARK = ROOT / "src/assets/image/meow-verge-mark.svg"
APP_ICON = ROOT / "src/assets/image/meow-verge-app-icon.svg"
ICONS = ROOT / "src-tauri/icons"
YELLOW_CAT = ICONS / "sources/cat-yellow.svg"
COLORED_TRAY_SOURCES = {
    "tray-icon": ICONS / "sources/cat-gray-white.svg",
    "tray-icon-sys": YELLOW_CAT,
    "tray-icon-tun": ICONS / "sources/cat-sky-blue.svg",
}
NS = {"svg": "http://www.w3.org/2000/svg"}


def run(*command):
    subprocess.run(command, check=True)


def generate_windows_tray_icons():
    """Fit transparent cat artwork to the small Windows notification slot."""
    # Take the most detailed original ICO frame; keep the exact same colors
    # and proportions. Center the cropped silhouette instead of carrying the
    # shared menu-bar padding through Explorer's icon resampling.
    names = ("tray-icon", "tray-icon-sys", "tray-icon-tun")
    with tempfile.TemporaryDirectory(prefix="verge-windows-tray-") as temporary:
        work = Path(temporary)
        for name in names:
            source = ICONS / f"{name}.ico"
            data = source.read_bytes()
            count = struct.unpack_from("<H", data, 4)[0]
            frame = max(range(count), key=lambda i: (data[6 + i * 16] or 256))
            cropped = work / f"{name}.png"
            run("magick", f"{source}[{frame}]", "-trim", "+repage", "-strip",
                f"PNG32:{cropped}")
            frames = []
            for size in (16, 20, 24, 32, 40, 48, 64):
                target = work / f"{name}-{size}.png"
                run("magick", str(cropped), "-filter", "Lanczos", "-resize",
                    f"{size}x{size}", "-background", "none", "-gravity", "center",
                    "-extent", f"{size}x{size}", "-strip", f"PNG32:{target}")
                frames.append(target)
            run("magick", *(str(frame) for frame in frames),
                str(ICONS / f"{name}-windows.ico"))


def generate(resvg, *, tray_only=False):
    with tempfile.TemporaryDirectory(prefix="verge-icons-") as temporary:
        work = Path(temporary)
        def resize(source, size, target):
            run("magick", str(source), "-filter", "Lanczos", "-resize",
                f"{size}x{size}", "-strip", f"PNG32:{target}")
            return target

        def scaled(source, sizes, name):
            return [resize(source, size, work / f"{name}-{size}.png") for size in sizes]

        if not tray_only:
            base = work / "base.png"
            run(resvg, str(APP_ICON), str(base))
            for target, size in (("icon.png", 512), ("32x32.png", 32),
                                 ("128x128.png", 128), ("128x128@2x.png", 256),
                                 ("StoreLogo.png", 50)):
                resize(base, size, ICONS / target)
            for size in (30, 44, 71, 89, 107, 142, 150, 284, 310):
                resize(base, size, ICONS / f"Square{size}x{size}Logo.png")
            entries = dict(icp4=16, icp5=32, icp6=64, ic07=128, ic08=256, ic09=512)
            sources = scaled(base, entries.values(), "mac")
            chunks = []
            for tag, image_path in zip(entries, sources, strict=True):
                png = image_path.read_bytes()
                chunks.append(struct.pack(">4sI", tag.encode(), len(png) + 8) + png)
            body = b"".join(chunks)
            (ICONS / "icon.icns").write_bytes(struct.pack(">4sI", b"icns", len(body) + 8) + body)
            windows_icon = work / "windows-app.png"
            run(resvg, str(YELLOW_CAT), str(windows_icon))
            sizes = (16, 24, 32, 48, 64, 128, 256)
            run("magick", *(str(p) for p in scaled(windows_icon, sizes, "app")), str(ICONS / "icon.ico"))

        for name, source in COLORED_TRAY_SOURCES.items():
            png = work / f"{name}.png"
            run(resvg, str(source), str(png))
            frames = scaled(png, (16, 24, 32, 48, 64, 256), name)
            run("magick", *(str(frame) for frame in frames), str(ICONS / f"{name}.ico"))

        if tray_only:
            generate_windows_tray_icons()
            return

        paths = ET.parse(MARK).getroot().find("svg:g", NS).findall("svg:path", NS)
        outline, face = (paths[i].attrib["d"] for i in (1, 3))
        geometry = f"{outline} {face}"
        round_colors = {
            "tray-icon-round": ("#50B9FB", "#236BC9"),
            "tray-icon-sys-round": ("#FFE26B", "#E6A018"),
            "tray-icon-tun-round": ("#ADE226", "#18BB53"),
        }
        templates = {
            "tray-icon-mono": "",
            "tray-icon-sys-mono-new": '<circle cx="21" cy="20" r="2.4"/>',
            "tray-icon-tun-mono-new": '<rect x="19" y="18" width="4" height="4" rx="1"/>',
        }
        round_icons = {
            name: ('<defs><linearGradient id="tray" x1="0.22" y1="0" x2="0.78" y2="1">'
                   f'<stop offset="0" stop-color="{light}"/>'
                   f'<stop offset="1" stop-color="{dark}"/></linearGradient></defs>'
                   '<circle cx="12" cy="12" r="12" fill="url(#tray)"/>'
                   f'<path d="{geometry}" transform="translate(3.36 3.36) scale(.72)" '
                   'fill="#FFF" fill-rule="evenodd"/>')
            for name, (light, dark) in round_colors.items()
        }
        variants = round_icons
        variants.update(
            (name, f'<path d="{geometry}" transform="translate(1 1) scale(.86)" '
                   f'fill="#000000" fill-rule="evenodd"/>{badge}')
            for name, badge in templates.items()
        )
        for name, shape in variants.items():
            svg = work / f"{name}.svg"
            png = svg.with_suffix(".png")
            canvas = 256 if name not in templates else 128
            svg.write_text(
                f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="{canvas}" height="{canvas}">'
                f'{shape}</svg>',
                encoding="utf-8",
            )
            run(resvg, str(svg), str(png))
            sizes = (16, 24, 32, 48, 64, 256) if name not in templates else (16, 24, 32)
            frames = scaled(png, sizes, name)
            run("magick", *(str(p) for p in frames), str(ICONS / f"{name}.ico"))

    generate_windows_tray_icons()

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resvg", default="resvg", help="path to resvg CLI")
    parser.add_argument("--tray-only", action="store_true", help="regenerate only the colored tray ICOs")
    parser.add_argument("--windows-tray-only", action="store_true",
                        help="regenerate Windows tray ICOs from the standard colored tray ICOs")
    args = parser.parse_args()
    if args.windows_tray_only:
        generate_windows_tray_icons()
    else:
        generate(args.resvg, tray_only=args.tray_only)
