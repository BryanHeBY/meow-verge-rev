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

        # The colored tray states share the exact same white cat and shape.
        # macOS monochrome template assets keep their shape cues.
        cat = ET.parse(SOURCE).getroot().find("svg:g", NS)
        outline, face = cat.findall("svg:path", NS)[1::2]
        geometry = outline.attrib["d"] + " " + face.attrib["d"]
        colored = {
            "tray-icon": ("#FA7FC7", "#9083FF"),
            "tray-icon-sys": ("#FF9B2D", "#FF5A73"),
            "tray-icon-tun": ("#ADE226", "#18BB53"),
        }
        templates = {
            "tray-icon-mono": "",
            "tray-icon-sys-mono-new": '<circle cx="21" cy="20" r="2.4"/>',
            "tray-icon-tun-mono-new": '<rect x="19" y="18" width="4" height="4" rx="1"/>',
        }
        variants = {
            name: ('<defs><linearGradient id="tray" x1="0.22" y1="0" x2="0.78" y2="1">'
                   f'<stop offset="0" stop-color="{light}"/>'
                   f'<stop offset="1" stop-color="{dark}"/></linearGradient></defs>'
                   '<circle cx="12" cy="12" r="12" fill="url(#tray)"/>'
                   f'<path d="{geometry}" transform="translate(3.36 3.36) scale(.72)" '
                   'fill="#FFF" fill-rule="evenodd"/>')
            for name, (light, dark) in colored.items()
        }
        if not tray_only:
            variants.update(
                (name, f'<path d="{geometry}" transform="translate(1 1) scale(.86)" '
                       f'fill="#000000" fill-rule="evenodd"/>{badge}')
                for name, badge in templates.items()
            )
        for name, shape in variants.items():
            svg = work / f"{name}.svg"
            png = svg.with_suffix(".png")
            canvas = 256 if name in colored else 128
            svg.write_text(
                f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="{canvas}" height="{canvas}">'
                f'{shape}</svg>',
                encoding="utf-8",
            )
            run(resvg, str(svg), str(png))
            sizes = (16, 24, 32, 48, 64, 256) if name in colored else (16, 24, 32)
            frames = scaled(png, sizes, name)
            run("magick", *(str(p) for p in frames), str(ICONS / f"{name}.ico"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resvg", default="resvg", help="path to resvg CLI")
    parser.add_argument("--tray-only", action="store_true", help="regenerate only the colored tray ICOs")
    args = parser.parse_args()
    generate(args.resvg, tray_only=args.tray_only)
