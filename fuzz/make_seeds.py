#!/usr/bin/env python3
"""Regenerate small, deterministic local corpora; never downloads input."""
import json
from pathlib import Path
import struct

ROOT = Path(__file__).resolve().parent


def put(target, name, data):
    path = ROOT / "seeds" / target / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def earthvt(channel, pixel_format, payload_size):
    data = bytearray(192 + payload_size)
    data[:8] = b"EARTHVT\0"
    struct.pack_into("<HHIHHHHHHI", data, 8, 1, 96, 0, 256, 4, 1, 48, 48, 0, 1)
    struct.pack_into("<QQQQ", data, 32, 96, 144, 192, len(data))
    struct.pack_into("<HHHHIIIII", data, 96, 0, channel, pixel_format, 1, 1, 1, 0, 1, 0)
    struct.pack_into("<HHIIIQQI", data, 144, 0, 0, 0, 0, 0, 192, payload_size, 0)
    return data


def main():
    put("earthvt", "valid-bc4.earthvt", earthvt(4, 4, 34848))
    put("earthvt", "valid-bc7.earthvt", earthvt(1, 2, 69696))
    put("earthvt", "truncated-header", b"EARTHVT\0\x01\0")
    bad = earthvt(4, 4, 34848)
    struct.pack_into("<Q", bad, 160, (1 << 64) - 16)
    put("earthvt", "out-of-range-payload", bad)
    commands = ["status", "capture_frame", "weather reload", "stop", "control DP-1",
                "body earth", "camera live", "camera globe", "camera next", "camera reset",
                "camera aurora", "camera zoom in", "camera zoom out", "camera 90 -12.5 2",
                "camera iss 0 auto 70", "camera pov 65 20 400 0 auto 70", "celestial show",
                "celestial freeze", "celestial live", "celestial sun 90 -12.5",
                "celestial moon NaN inf", "time show", "time live", "time unix -9223372036854775808",
                "time unix 9223372036854775807", "time unix 9223372036854775808", "status extra"]
    for index, command in enumerate(commands):
        put("ipc", f"command-{index:02}", (command + "\n").encode())
    put("ipc", "invalid-utf8", b"control \xff\x00\n")
    state = {"source": "NOAA-GFS", "kind": "model-analysis", "valid_unix_utc": 1783850000,
             "texture": "unused-local-payload", "sha256": "a" * 64, "width": 1440, "height": 720,
             "clouds_texture": "unused-local-clouds", "clouds_unix_utc": 1783850000,
             "aerosol_unix_utc": 1783850000, "sea_ice_unix_utc": 1783850000}
    for name, now in [("current", 1783850000), ("stale", 1783950000),
                      ("future", 1783840000), ("minimum-clock", -(1 << 63)),
                      ("maximum-clock", (1 << 63) - 1)]:
        put("weather_state", name + ".json", json.dumps({"state": state, "now": now}).encode())
    put("aurora_grid", "valid-grid", struct.pack("<QQ", 4, 16) + bytes([64]) * 256)
    put("aurora_grid", "empty-grid", bytes(16))
    put("aurora_grid", "oversized-grid", struct.pack("<QQ", (1 << 64) - 4, 4))
    tle = (ROOT.parent / "assets" / "iss.tle").read_bytes()
    put("sgp4", "iss.tle", tle + struct.pack("<qi", 1783850000, 0))
    for name, seconds, micros in [("minimum-time", -(1 << 63), 0),
                                   ("maximum-time", (1 << 63) - 1, 0),
                                   ("invalid-micros", 1783850000, -1)]:
        put("sgp4", name, tle + struct.pack("<qi", seconds, micros))
    put("sgp4", "truncated", b"ISS\n1 \n2 \n")


if __name__ == "__main__":
    main()
