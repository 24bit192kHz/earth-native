"""Unit tests for pipeline/unreal_pack.py."""
from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image

import bcn
import unreal_pack


def _write_bc4(path: Path, arr: np.ndarray) -> None:
    payload, mips = bcn.encode_mipped(arr, "bc4", srgb_channels=[])
    path.write_bytes(payload)
    Path(f"{path}.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "asset": "earth_native_preview_texture",
                "width": arr.shape[1],
                "height": arr.shape[0],
                "row_stride_bytes": arr.shape[1] * 2,
                "payload_bytes": len(payload),
                "pixel_format": "bc4",
                "color_space": "linear",
                "origin": "top_left",
                "source_object_path": "test/bc4",
                "source_width": arr.shape[1],
                "source_height": arr.shape[0],
                "source_blocks": 1,
                "filter": "area",
                "layout": "equirectangular",
                "mips": mips,
            }
        ),
        encoding="utf-8",
    )


def _write_bc3(path: Path, rgba: np.ndarray) -> None:
    payload, mips = bcn.encode_mipped(rgba, "bc3", srgb_channels=[0, 1, 2])
    path.write_bytes(payload)
    Path(f"{path}.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "asset": "earth_native_preview_texture",
                "width": rgba.shape[1],
                "height": rgba.shape[0],
                "row_stride_bytes": rgba.shape[1] * 4,
                "payload_bytes": len(payload),
                "pixel_format": "bc3",
                "color_space": "srgb",
                "origin": "top_left",
                "source_object_path": "test/bc3",
                "source_width": rgba.shape[1],
                "source_height": rgba.shape[0],
                "source_blocks": 1,
                "filter": "area",
                "layout": "equirectangular",
                "mips": mips,
            }
        ),
        encoding="utf-8",
    )


class UnrealPackTests(unittest.TestCase):
    def test_from_data_builds_valid_clouds_and_aux_sidecars(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tex = root / "textures"
            tex.mkdir()
            (root / "active.json").write_text('{"textures": "textures"}', encoding="utf-8")

            clouds = np.full((32, 64), 180, dtype=np.uint8)
            _write_bc4(tex / "clouds.bc4", clouds)
            night = np.zeros((32, 64), dtype=np.uint8)
            night[12:18, 24:36] = 240
            _write_bc4(tex / "night.bc4", night)

            # West half = land (water alpha 0), east half = ocean (water alpha 255)
            west = np.zeros((32, 32, 4), dtype=np.uint8)
            east = np.zeros((32, 32, 4), dtype=np.uint8)
            east[..., 3] = 255
            _write_bc3(tex / "day-west.bc3", west)
            _write_bc3(tex / "day-east.bc3", east)

            out = root / "unreal"
            c_path, a_path = unreal_pack.build_pack(out_dir=out, from_data=root)

            c_meta = json.loads(Path(f"{c_path}.json").read_text(encoding="utf-8"))
            self.assertEqual(c_meta["pixel_format"], "bc4")
            self.assertEqual(c_meta["width"], 64)
            self.assertEqual(c_meta["height"], 32)
            self.assertEqual(c_meta["payload_bytes"], c_path.stat().st_size)

            a_meta = json.loads(Path(f"{a_path}.json").read_text(encoding="utf-8"))
            self.assertEqual(a_meta["pixel_format"], "bgra8")
            self.assertEqual(a_meta["width"], unreal_pack.AUX_WIDTH)
            self.assertEqual(a_meta["height"], unreal_pack.AUX_HEIGHT)
            self.assertEqual(a_meta["payload_bytes"], a_path.stat().st_size)

            bgra = np.fromfile(a_path, dtype=np.uint8).reshape(
                unreal_pack.AUX_HEIGHT, unreal_pack.AUX_WIDTH, 4
            )
            bot = bgra[unreal_pack.AUX_HALF_HEIGHT :]
            # BGRA index 1 = G (land mask): west should be ~255, east ~0.
            tenth = unreal_pack.AUX_WIDTH // 10
            self.assertGreater(int(bot[:, tenth, 1].mean()), 240)
            self.assertLess(int(bot[:, -tenth, 1].mean()), 15)
            # BGRA index 0 = B (city glow) should be non-zero over the lit region.
            self.assertGreater(int(bot[:, :, 0].max()), 80)

    def test_custom_clouds_image_encodes_bc4_mip_chain(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            img_path = root / "clouds.png"
            grad = np.tile(np.linspace(0, 255, 64, dtype=np.uint8), (32, 1))
            Image.fromarray(grad, mode="L").save(img_path)

            out = root / "unreal"
            c_path, a_path = unreal_pack.build_pack(out_dir=out, clouds_image=img_path)

            c_meta = json.loads(Path(f"{c_path}.json").read_text(encoding="utf-8"))
            self.assertEqual(c_meta["width"], 64)
            self.assertEqual(c_meta["height"], 32)
            self.assertEqual(c_meta["mips"][0]["byte_offset"], 0)
            self.assertEqual(c_meta["payload_bytes"], c_path.stat().st_size)
            self.assertTrue(a_path.is_file())
            self.assertTrue(Path(f"{a_path}.json").is_file())


if __name__ == "__main__":
    unittest.main()
