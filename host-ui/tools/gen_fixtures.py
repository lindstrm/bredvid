#!/usr/bin/env python3
"""Writes frontend/fixtures/*.json: Status snapshots (see plan/host-ui.md) for
each state the window has to draw. Stdlib only. The Rust test
status::tests::fixtures_match_the_snapshot_exactly checks them against the types.

Real (from the 2026-12-05 runs): RTX 4070 SUPER, "NVIDIA H.264 Encoder MFT", two LG
2560x1440 monitors, the VDD display as DISPLAY11, the Tab S6 at 2560x1600/60 Hz, the
Pixel 10 Pro at 2410x1080. Guessed: the PC name, its IP, the LG monitors' EDID name,
DISPLAY1/DISPLAY2, device IDs and times, and (two-devices) the second VDD display's
name DISPLAY12, its place right of the first, and the Pixel's Wi-Fi address.

Usage: python3 tools/gen_fixtures.py [out_dir]   (default: frontend/fixtures)
"""
import copy
import json
import sys
from pathlib import Path

NOW = 1796522400  # 2026-12-06 ~09:20 UTC
TAB_ID = "3f2b9c1e-7d4a-4e8b-9a6f-0c1d2e3f4a5b"
# The VDD displays' monitor IDs (guessed instance numbers).
VDD_ID = "MONITOR\\MTT1337\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0004"
VDD2_ID = "MONITOR\\MTT1337\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0005"
PIXEL_ID = "9b6e2d47-1c3a-4f0e-8d5b-7a2c9e1f6b30"


def display(index, name, device, x, w, h, primary=False, virtual=False):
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
    }


LG1 = display(1, "LG ULTRAGEAR", "\\\\.\\DISPLAY1", 0, 2560, 1440, primary=True)
LG2 = display(2, "LG ULTRAGEAR", "\\\\.\\DISPLAY2", 2560, 2560, 1440)
VDD = display(3, "", "\\\\.\\DISPLAY11", 5120, 2560, 1600, virtual=True)
# The second virtual display the host asks the driver for when the Pixel joins.
VDD2 = display(4, "", "\\\\.\\DISPLAY12", 7680, 2410, 1080, virtual=True)

BASE = {
    "host": {"name": "JOCKE-PC", "addresses": ["10.0.1.176"], "port": 7373, "version": "0.1.0"},
    "server_error": None,
    "driver": {"found": True, "device_name": "\\\\.\\DISPLAY11", "width": 2560, "height": 1600},
    "displays": [LG1, LG2, VDD],
    "sessions": [],
    "last_end": None,
    "devices": [
        {"device_id": TAB_ID, "name": "Galaxy Tab S6", "paired_at": 1796515741,
         "last_seen": NOW - 600, "connected": False},
        {"device_id": PIXEL_ID, "name": "Pixel 10 Pro", "paired_at": 1796516900,
         "last_seen": 1796517200, "connected": False},
    ],
    "pending_code": None,
    "settings": {"bitrate_kbps": 20000, "fps": 0, "connect_on_usb": True, "start_with_windows": False,
                 "match_resolution": True},
    "log_path": "C:\\Users\\jocke\\AppData\\Roaming\\Bredvid\\bredvid.log",
}

SESSION = {
    "device": "Galaxy Tab S6",
    "device_id": TAB_ID,
    "transport": "usb",
    "peer": "127.0.0.1:52144",
    "client_width": 2560,
    "client_height": 1600,
    "client_fps": 60,
    "display": "\\\\.\\DISPLAY11",
    "display_id": VDD_ID,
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
    "peer": "10.0.1.212:40122",
    "client_width": 2410,
    "client_height": 1080,
    "client_fps": 60,
    "display": "\\\\.\\DISPLAY12",
    "display_id": VDD2_ID,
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
    s["sessions"] = [copy.deepcopy(SESSION)]
    s["devices"][0]["last_seen"] = SESSION["since"]
    s["devices"][0]["connected"] = True
    return s


def build():
    out = {}
    out["streaming"] = streaming(BASE)

    # Matching is on but didn't work (say, Windows refused the mode).
    # The Pixel joined: the driver added a second virtual display for it.
    two = streaming(BASE)
    two["displays"].append(copy.deepcopy(VDD2))
    two["sessions"].append(copy.deepcopy(PIXEL_SESSION))
    two["devices"][1]["last_seen"] = PIXEL_SESSION["since"]
    two["devices"][1]["connected"] = True
    two["devices"].sort(key=lambda d: -d["last_seen"])
    out["two-devices"] = two

    mismatch = streaming(BASE)
    mismatch["displays"][2]["height"] = 1440
    mismatch["driver"]["height"] = 1440
    mismatch["sessions"][0]["height"] = 1440
    out["mismatch"] = mismatch

    waiting = copy.deepcopy(BASE)
    waiting["last_end"] = {
        "device": "Galaxy Tab S6", "device_id": TAB_ID, "reason": "left",
        "error": None, "started": True, "at": NOW - 600,
    }
    out["waiting"] = waiting

    nodriver = copy.deepcopy(BASE)
    nodriver["displays"] = [LG1, LG2]
    nodriver["driver"] = {"found": False, "device_name": "", "width": 0, "height": 0}
    nodriver["last_end"] = {
        "device": "Galaxy Tab S6", "device_id": TAB_ID, "reason": "failed",
        "error": "no virtual display on this PC; run Bredvid Setup again to install it",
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
