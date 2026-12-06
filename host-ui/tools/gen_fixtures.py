#!/usr/bin/env python3
"""Writes frontend/fixtures/*.json: Status snapshots (see plan/host-ui.md) for
each state the window has to draw. Stdlib only. The Rust test
status::tests::fixtures_match_the_snapshot_exactly checks them against the types.

Real (from the 2026-12-05/06 runs): RTX 4070 SUPER, "NVIDIA H.264 Encoder MFT", two LG
2560x1440 monitors, the Tab S6 at 2560x1600/60 Hz on a "Bredvid" display of Bredvid's
driver, the Pixel 10 Pro at 2410x1080. Sizes in mm: 27" panels (597x336), the Tab S6's
10.5" screen (227x142) and the Pixel 10 Pro's at that resolution (146x65). Made up (the repo is public): the PC name
STUDY-PC, its address 192.168.1.10, the user folder. Guessed: the LG monitors' EDID
name, DISPLAY1/2/11/12, the monitor IDs' instance numbers, device IDs and times, and
(two-devices) the Pixel's display right of the Tab's and its Wi-Fi address.

Bredvid's driver makes a display only while its device is connected, so states
without a session have no display of Bredvid's on the desk.

Usage: python3 tools/gen_fixtures.py [out_dir]   (default: frontend/fixtures)
"""
import copy
import json
import sys
from pathlib import Path

NOW = 1796522400  # 2026-12-06 ~09:20 UTC
TAB_ID = "3f2b9c1e-7d4a-4e8b-9a6f-0c1d2e3f4a5b"
# The driver's displays' monitor IDs (EDID BVD0001; guessed instance numbers).
TAB_DISPLAY_ID = "MONITOR\\BVD0001\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0004"
PIXEL_DISPLAY_ID = "MONITOR\\BVD0001\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0005"
PIXEL_ID = "9b6e2d47-1c3a-4f0e-8d5b-7a2c9e1f6b30"


def display(index, name, device, x, w, h, mm, primary=False, virtual=False):
    return {
        "index": index,
        "name": name,
        "device_name": device,
        "x": x,
        "y": 0,
        "width": w,
        "height": h,
        "primary": primary,
        "is_virtual": virtual,
        # A monitor's from its EDID; a display of Bredvid's gets its device's.
        "width_mm": mm[0],
        "height_mm": mm[1],
    }


LG1 = display(1, "LG ULTRAGEAR", "\\\\.\\DISPLAY1", 0, 2560, 1440, (597, 336), primary=True)
LG2 = display(2, "LG ULTRAGEAR", "\\\\.\\DISPLAY2", 2560, 2560, 1440, (597, 336))
# The display the driver makes for the Tab while it's connected ("Bredvid" in its EDID).
TAB_DISPLAY = display(3, "Bredvid", "\\\\.\\DISPLAY11", 5120, 2560, 1600, (227, 142), virtual=True)
# And for the Pixel when it joins.
PIXEL_DISPLAY = display(4, "Bredvid", "\\\\.\\DISPLAY12", 7680, 2410, 1080, (146, 65), virtual=True)

BASE = {
    "host": {"name": "STUDY-PC", "addresses": ["192.168.1.10"], "port": 7373, "version": "0.2.0"},
    "server_error": None,
    "driver": {"found": True},
    "displays": [LG1, LG2],
    "sessions": [],
    "last_end": None,
    "devices": [
        {"device_id": TAB_ID, "name": "Galaxy Tab S6", "paired_at": 1796515741,
         "last_seen": NOW - 600, "connected": False},
        {"device_id": PIXEL_ID, "name": "Pixel 10 Pro", "paired_at": 1796516900,
         "last_seen": 1796517200, "connected": False},
    ],
    "pending_code": None,
    "settings": {"bitrate_kbps": 20000, "fps": 0, "connect_on_usb": True, "start_with_windows": False},
    "log_path": "C:\\Users\\study\\AppData\\Roaming\\Bredvid\\bredvid.log",
}

SESSION = {
    "device": "Galaxy Tab S6",
    "device_id": TAB_ID,
    "transport": "usb",
    "peer": "127.0.0.1:52144",
    "client_width": 2560,
    "client_height": 1600,
    "client_fps": 60,
    "client_width_mm": 227,
    "client_height_mm": 142,
    "display": "\\\\.\\DISPLAY11",
    "display_id": TAB_DISPLAY_ID,
    "width": 2560,
    "height": 1600,
    "fps": 60,
    "bitrate_kbps": 20000,
    "pipeline": "native",
    "encoder": "NVIDIA H.264 Encoder MFT",
    "adapter": "NVIDIA GeForce RTX 4070 SUPER",
    "since": NOW - 754,
}


PIXEL_SESSION = {
    "device": "Pixel 10 Pro",
    "device_id": PIXEL_ID,
    "transport": "wifi",
    "peer": "192.168.1.23:40122",
    "client_width": 2410,
    "client_height": 1080,
    "client_fps": 60,
    "client_width_mm": 146,
    "client_height_mm": 65,
    "display": "\\\\.\\DISPLAY12",
    "display_id": PIXEL_DISPLAY_ID,
    "width": 2410,
    "height": 1080,
    "fps": 60,
    "bitrate_kbps": 20000,
    "pipeline": "native",
    "encoder": "NVIDIA H.264 Encoder MFT",
    "adapter": "NVIDIA GeForce RTX 4070 SUPER",
    "since": NOW - 95,
}


def streaming(base):
    s = copy.deepcopy(base)
    s["displays"].append(copy.deepcopy(TAB_DISPLAY))
    s["sessions"] = [copy.deepcopy(SESSION)]
    s["devices"][0]["last_seen"] = SESSION["since"]
    s["devices"][0]["connected"] = True
    return s


def build():
    out = {}
    out["streaming"] = streaming(BASE)

    # The Pixel joined: the driver made a display for it too.
    two = streaming(BASE)
    two["displays"].append(copy.deepcopy(PIXEL_DISPLAY))
    two["sessions"].append(copy.deepcopy(PIXEL_SESSION))
    two["devices"][1]["last_seen"] = PIXEL_SESSION["since"]
    two["devices"][1]["connected"] = True
    two["devices"].sort(key=lambda d: -d["last_seen"])
    out["two-devices"] = two

    # Windows showed the Tab's display at another size than the driver offered (someone
    # picked one in display settings): the session ended after 3 s with the host's reason.
    wrong = copy.deepcopy(BASE)
    wrong["last_end"] = {
        "device": "Galaxy Tab S6", "device_id": TAB_ID, "reason": "failed",
        "error": "Windows shows the Bredvid display at 1920x1080, not 2560x1600; "
                 "set it to 2560x1600 in Windows display settings",
        "started": True, "at": NOW - 4,
    }
    wrong["devices"][0]["last_seen"] = NOW - 4
    out["wrong-size"] = wrong

    waiting = copy.deepcopy(BASE)
    waiting["last_end"] = {
        "device": "Galaxy Tab S6", "device_id": TAB_ID, "reason": "left",
        "error": None, "started": True, "at": NOW - 600,
    }
    out["waiting"] = waiting

    nodriver = copy.deepcopy(BASE)
    nodriver["driver"] = {"found": False}
    nodriver["last_end"] = {
        "device": "Galaxy Tab S6", "device_id": TAB_ID, "reason": "failed",
        "error": "Bredvid's display driver isn't installed; run Bredvid Setup again",
        "started": False, "at": NOW - 5,
    }
    out["nodriver"] = nodriver

    pairing = copy.deepcopy(BASE)
    pairing["pending_code"] = {"device": "Pixel 10 Pro", "code": "482913", "expires_in_s": 104}
    out["pairing"] = pairing

    port = copy.deepcopy(BASE)
    port["server_error"] = (
        "port 7373 is already in use; is bredvid-host still running? Close it"
    )
    port["devices"] = []  # pairing.json isn't opened when the port can't be bound
    out["port-in-use"] = port
    return out


def main():
    here = Path(__file__).resolve().parent.parent
    dest = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "frontend" / "fixtures"
    dest.mkdir(parents=True, exist_ok=True)
    for name, status in build().items():
        path = dest / f"{name}.json"
        path.write_text(json.dumps(status, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print("wrote", path)


if __name__ == "__main__":
    main()
