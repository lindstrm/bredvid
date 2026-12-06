#!/usr/bin/env python3
"""Writes the vdd_settings.xml the installer gives the driver (in
C:\\ProgramData\\Bredvid\\Display when Setup installs the driver).

Usage: make-vdd-settings.py <VDD's vdd_settings.xml> <output>

Takes the default file from the VDD release zip and adds common tablet and
phone resolutions to <resolutions>, skipping sizes already listed. Keeps the
file's line endings. Stdlib only.
"""

import re
import sys
import xml.etree.ElementTree as ET

# width, height, devices (comment only). 60 Hz; VDD adds its global refresh
# rates (<g_refresh_rate>) to every size.
MODES = [
    (2560, 1600, "Galaxy Tab S6 to S9, many 10-11 inch tablets"),
    (2410, 1080, "Pixel 8/9/10 Pro"),
    (2400, 1080, "many phones"),
    (2340, 1080, "many phones"),
    (2000, 1200, "Lenovo Tab P11, Xiaomi Pad"),
    (1920, 1200, "10 inch tablets"),
    (1280, 800, "budget tablets"),
    (2800, 1752, "Galaxy Tab S8+/S9+"),
    (2960, 1848, "Galaxy Tab S8/S9 Ultra"),
    (2556, 1179, "iPhone-sized phones"),
]


def main(src: str, dst: str) -> None:
    with open(src, "rb") as f:
        text = f.read().decode("utf-8-sig")
    nl = "\r\n" if "\r\n" in text else "\n"
    text = text.replace("\r\n", "\n")

    root = ET.fromstring(text)
    have = {
        (int(r.findtext("width", "0")), int(r.findtext("height", "0")))
        for r in root.iter("resolution")
    }
    add = [(w, h, c) for (w, h, c) in MODES if (w, h) not in have]

    if add:
        entries = "".join(
            f"        <resolution> <!-- {c} -->\n"
            f"            <width>{w}</width>\n"
            f"            <height>{h}</height>\n"
            f"            <refresh_rate>60</refresh_rate>\n"
            f"        </resolution>\n"
            for (w, h, c) in add
        )
        block = (
            "        <!-- Added by the Bredvid installer: common tablet and phone sizes.\n"
            "             Bredvid also adds a device's own size here when it connects. -->\n"
            + entries
        )
        text, n = re.subn(r"(\n)([ \t]*</resolutions>)", lambda m: m.group(1) + block + m.group(2), text, count=1)
        if n != 1:
            sys.exit(f"{src}: no </resolutions> to add modes to")

    out = ET.fromstring(text)  # still well-formed?
    sizes = [(r.findtext("width"), r.findtext("height")) for r in out.iter("resolution")]
    with open(dst, "w", encoding="utf-8", newline="") as f:
        f.write(text.replace("\n", nl))
    print(f"vdd_settings.xml: {len(sizes)} sizes ({len(add)} added): " + ", ".join(f"{w}x{h}" for w, h in sizes))


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
