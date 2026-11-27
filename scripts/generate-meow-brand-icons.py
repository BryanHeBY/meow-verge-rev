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


def generate(resvg):
    with tempfile.TemporaryDirectory(prefix="verge-icons-") as temporary:
        work = Path(temporary)
        base = work / "base.png"
        run(resvg, str(SOURCE), str(base))

        def resize(source, size, target):
            run("magick", str(source), "-filter", "Lanczos", "-resize",
                f"{size}x{size}", f"PNG32:{target}")
            return target

        def scaled(source, sizes, name):
            return [resize(source, size, work / f"{name}-{size}.png") for size in sizes]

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

        # Reuse the same Android-derived paths for the tray at 16 px. Keep the
        # three upstream state shapes distinct, including macOS template mode.
        cat = ET.parse(SOURCE).getroot().find("svg:g", NS)
        outline, face = cat.findall("svg:path", NS)[1::2]
        geometry = outline.attrib["d"] + " " + face.attrib["d"]
        variants = {
            "tray-icon": ("#229FEE", ""),
            "tray-icon-sys": ("#FFAF2C", '<circle cx="21" cy="20" r="2.4" fill="#148742"/>'),
            "tray-icon-tun": ("#FFAF2C", '<rect x="19" y="18" width="4" height="4" rx="1" fill="#006BB8"/>'),
            "tray-icon-mono": ("#000000", ""),
            "tray-icon-sys-mono-new": ("#000000", '<circle cx="21" cy="20" r="2.4"/>'),
            "tray-icon-tun-mono-new": ("#000000", '<rect x="19" y="18" width="4" height="4" rx="1"/>'),
        }
        for name, (color, badge) in variants.items():
            svg = work / f"{name}.svg"
            png = svg.with_suffix(".png")
            svg.write_text(
                f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="128" height="128">'
                f'<path d="{geometry}" transform="translate(1 1) scale(.86)" '
                f'fill="{color}" fill-rule="evenodd"/>{badge}</svg>',
                encoding="utf-8",
            )
            run(resvg, str(svg), str(png))
            frames = scaled(png, (16, 24, 32), name)
            run("magick", *(str(p) for p in frames), str(ICONS / f"{name}.ico"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resvg", default="resvg", help="path to resvg CLI")
    generate(parser.parse_args().resvg)
