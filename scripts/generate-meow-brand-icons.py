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
        outline, ears, face = (paths[i].attrib["d"] for i in (1, 2, 3))
        geometry = f"{outline} {face}"
        cat_colors = {
            "tray-icon": ("#9BDEFF", "#419FE9", "#2669C7", "#0E3772"),
            "tray-icon-sys": ("#FFF3A6", "#FFD143", "#E3A21B", "#795015"),
            "tray-icon-tun": ("#E3F9A4", "#9BE345", "#40C85A", "#246038"),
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
                   f'<stop offset="1" stop-color="{dark}"/></radialGradient></defs>'
                   '<g transform="translate(-.60 -.8) scale(1.05)">'
                   f'<path d="{outline}" fill="url(#coat)" stroke="{dark}" '
                   'stroke-width=".22" stroke-linejoin="round"/>'
                   f'<path d="{ears}" fill="{shadow}" opacity=".46"/>'
                   f'<path d="{face}" fill="#000000"/></g>')
            for name, (high, mid, dark, shadow) in cat_colors.items()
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resvg", default="resvg", help="path to resvg CLI")
    parser.add_argument("--tray-only", action="store_true", help="regenerate only the colored tray ICOs")
    args = parser.parse_args()
    generate(args.resvg, tray_only=args.tray_only)
