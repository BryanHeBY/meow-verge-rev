#!/usr/bin/env python3
"""Regenerate bundled PNG, ICO and ICNS from the Meow Verge vector mark."""

import argparse
from pathlib import Path
import struct
import subprocess
import tempfile
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "src/assets/image/meow-verge-mark.svg"
ICONS = ROOT / "src-tauri/icons"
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
                f"{size}x{size}", f"PNG32:{target}")
            return target

        def scaled(source, sizes, name):
            return [resize(source, size, work / f"{name}-{size}.png") for size in sizes]

        if not tray_only:
            base = work / "base.png"
            run(resvg, str(SOURCE), str(base))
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
            sizes = (16, 24, 32, 48, 64, 128, 256)
            run("magick", *(str(p) for p in scaled(base, sizes, "app")), str(ICONS / "icon.ico"))

        paths = ET.parse(SOURCE).getroot().find("svg:g", NS).findall("svg:path", NS)
        outline, face = (paths[i].attrib["d"] for i in (1, 3))
        geometry = f"{outline} {face}"
        ear = ("M2.2 10.3 C2.03 8.23 2.48 5.29 3.45 3.65 C4.10 2.60 5.30 3.10 "
               "6.45 4.15 L8.75 6.23 C6.34 7.20 4.03 8.64 2.2 10.3 Z")
        stripes = (
            'M8.50 5.15 L10.50 5.12 C10.58 6.49 11.02 9.76 10.52 10.15 C10.05 10.45 9.01 7.35 8.50 5.15 Z'
            'M11.09 5.0 L12.91 5.0 C12.77 6.87 12.52 10.38 12.02 10.64 C11.49 10.87 11.24 6.89 11.09 5.0 Z'
            'M13.50 5.12 L15.50 5.15 C14.99 7.35 13.95 10.45 13.48 10.15 C12.98 9.76 13.42 6.49 13.50 5.12 Z'
        )
        cat_colors = {
            "tray-icon": ("#9BDEFF", "#419FE9", "#2669C7", "#0E3772", "#14518E", "#D1F3FF", "#5AB2F4"),
            "tray-icon-sys": ("#FFF3A6", "#FFD143", "#E3A21B", "#795015", "#9A5A05", "#FFFAC7", "#FFC842"),
            "tray-icon-tun": ("#E3F9A4", "#9BE345", "#40C85A", "#246038", "#347229", "#F1FFD1", "#9AE44A"),
        }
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
        cat_icons = {
            name: ('<defs><radialGradient id="coat" cx=".31" cy=".14" r=".94">'
                   f'<stop stop-color="{high}"/><stop offset=".54" stop-color="{mid}"/>'
                   f'<stop offset="1" stop-color="{dark}"/></radialGradient>'
                   f'<clipPath id="head"><path d="{outline}"/></clipPath>'
                   '<linearGradient id="rim" x1="0" y1="0" x2=".62" y2="1">'
                   f'<stop stop-color="{rim_hi}"/><stop offset=".48" stop-color="{rim_mid}"/>'
                   f'<stop offset="1" stop-color="{rim_mid}" stop-opacity=".16"/></linearGradient>'
                   '<linearGradient id="inset" x2="0" y2="1">'
                   f'<stop stop-color="{shadow}" stop-opacity=".86"/>'
                   f'<stop offset="1" stop-color="{shadow}" stop-opacity=".66"/></linearGradient>'
                   '<linearGradient id="tabby" x2="0" y2="1">'
                   f'<stop stop-color="{mark}" stop-opacity=".50"/>'
                   f'<stop offset="1" stop-color="{mark}" stop-opacity=".28"/></linearGradient></defs>'
                   '<g transform="translate(-.60 -.8) scale(1.05)">'
                   f'<path d="{outline}" fill="url(#coat)" stroke="{dark}" '
                   'stroke-width=".22" stroke-linejoin="round"/>'
                    '<g clip-path="url(#head)"><g id="inner-ear">'
                   f'<path d="{ear}" transform="translate(.24 .32) scale(.96)" fill="url(#rim)"/>'
                   f'<path d="{ear}" transform="translate(1.83 2.11) scale(.62)" fill="url(#inset)"/>'
                   '</g><use href="#inner-ear" transform="translate(24 0) scale(-1 1)"/>'
                   f'<path d="{stripes}" fill="url(#tabby)"/></g>'
                   f'<path d="{face}" fill="#000000"/></g>')
            for name, (high, mid, dark, shadow, mark, rim_hi, rim_mid) in cat_colors.items()
        }
        variants = cat_icons | round_icons
        if not tray_only:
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
