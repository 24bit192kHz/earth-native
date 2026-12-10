#!/usr/bin/env python3
"""Build offline max-realism cloud and mask textures (`unreal/`).

Writes the two textures read by `earth-native clouds unreal`:
  - `<out>/unreal-clouds.bc4` (+ `.json`): linear BC4 equirectangular cloud map
    with full mip chain (8K-32K; 32768x16384 automatically uses 2D BC4 tile
    streaming at runtime).
  - `<out>/unreal-aux.bgra` (+ `.json`): 2048x2048 linear BGRA atlas whose top
    half holds 4 cloud-formation masks and whose bottom half holds
    R=desert weight, G=land mask, B=diffused city glow, A=city cores.

Two workflows are supported:
  1. Free NASA / release pack (works on any earth-native install):
       python3 pipeline/unreal_pack.py --from-data ~/.local/share/earth-native
  2. Custom / third-party high-res maps (e.g. IncredibleEarth80K exports):
       python3 pipeline/unreal_pack.py --clouds clouds_32k.png \\
           --from-data ~/.local/share/earth-native
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bcn  # noqa: E402

Image.MAX_IMAGE_PIXELS = None

AUX_WIDTH = 2048
AUX_HALF_HEIGHT = 1024
AUX_HEIGHT = AUX_HALF_HEIGHT * 2


def _atomic_write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_bytes(data)
    os.replace(tmp, path)


def _atomic_write_json(path: Path, meta: dict) -> None:
    _atomic_write_bytes(path, (json.dumps(meta, indent=2) + "\n").encode("utf-8"))


def _resolve_texture_dir(data_dir: Path) -> Path:
    active = data_dir / "active.json"
    if active.is_file():
        name = json.loads(active.read_text(encoding="utf-8")).get("textures")
        if isinstance(name, str) and (data_dir / name).is_dir():
            return data_dir / name
    if (data_dir / "textures").is_dir():
        return data_dir / "textures"
    return data_dir


def _bc4_mip(path: Path, target_width: int) -> np.ndarray:
    meta = json.loads(Path(f"{path}.json").read_text(encoding="utf-8"))
    if meta.get("pixel_format") != "bc4":
        raise ValueError(f"{path} is not BC4")
    mips = meta["mips"]
    chosen = mips[0]
    for level in mips:
        if level["width"] >= target_width:
            chosen = level
    w, h = chosen["width"], chosen["height"]
    count = (w // 4) * (h // 4)
    raw = np.fromfile(path, dtype=np.uint8, count=count * 8, offset=chosen["byte_offset"])
    if raw.size != count * 8:
        raise ValueError(f"{path} is truncated")
    return bcn.decode_bc4(raw.tobytes(), w, h)


def _resize_gray(arr: np.ndarray, width: int, height: int) -> np.ndarray:
    if arr.shape == (height, width):
        return arr
    return np.asarray(
        Image.fromarray(arr, mode="L").resize((width, height), Image.Resampling.BILINEAR),
        dtype=np.uint8,
    )


def _load_land_mask(tex_dir: Path, width: int, height: int) -> np.ndarray:
    west = tex_dir / "day-west.bc3"
    east = tex_dir / "day-east.bc3"
    if not (west.is_file() and east.is_file()):
        return np.full((height, width), 96, dtype=np.uint8)
    meta = json.loads(Path(f"{west}.json").read_text(encoding="utf-8"))
    half_w = width // 2
    mip_idx = 0
    for i, level in enumerate(meta["mips"]):
        if level["width"] >= half_w:
            mip_idx = i
    water_w = bcn.bc3_alpha_mip(west, mip_idx)
    water_e = bcn.bc3_alpha_mip(east, mip_idx)
    water = np.concatenate([water_w, water_e], axis=1)
    land = (255 - water).astype(np.uint8)
    return _resize_gray(land, width, height)


def _load_city_masks(tex_dir: Path, width: int, height: int) -> tuple[np.ndarray, np.ndarray]:
    for name in ("night-tail.bc4", "night.bc4"):
        candidate = tex_dir / name
        if candidate.is_file() and Path(f"{candidate}.json").is_file():
            lights = _resize_gray(_bc4_mip(candidate, width), width, height)
            glow_img = Image.fromarray(lights, mode="L").filter(ImageFilter.GaussianBlur(radius=3.5))
            glow = np.asarray(glow_img, dtype=np.float32) * 0.65
            glow = np.clip(glow, 0, 255).astype(np.uint8)
            core = np.clip((lights.astype(np.float32) - 120.0) * 1.4, 0, 255).astype(np.uint8)
            return glow, core
    zeros = np.zeros((height, width), dtype=np.uint8)
    return zeros, zeros


def _smooth_formation_masks(width: int, height: int) -> np.ndarray:
    """Deterministic multi-band cloud-formation weights matching M_Clouds layout."""
    y = np.linspace(0.0, 2.0 * np.pi, height, endpoint=False, dtype=np.float32)[:, None]
    x = np.linspace(0.0, 2.0 * np.pi, width, endpoint=False, dtype=np.float32)[None, :]
    wave1 = 0.5 + 0.5 * np.sin(2.0 * x + 0.7 * np.sin(3.0 * y)) * np.cos(2.0 * y - 0.5)
    wave2 = 0.5 + 0.5 * np.cos(3.0 * x - 0.8 * np.cos(2.0 * y)) * np.sin(3.0 * y + 0.9)
    r = np.clip(0.55 + 0.35 * wave1, 0.0, 1.0)
    g = np.clip(0.50 + 0.35 * wave2, 0.0, 1.0)
    b = np.clip(0.28 + 0.25 * (wave1 * wave2), 0.0, 1.0)
    a = np.clip(0.08 + 0.14 * (1.0 - wave1) * wave2, 0.0, 1.0)
    rgba = np.stack([r, g, b, a], axis=-1)
    return np.round(rgba * 255.0).astype(np.uint8)


def _load_rgba_image(path: Path, width: int, height: int) -> np.ndarray:
    with Image.open(path) as im:
        rgba = im.convert("RGBA")
        if rgba.size != (width, height):
            rgba = rgba.resize((width, height), Image.Resampling.LANCZOS)
        return np.asarray(rgba, dtype=np.uint8)


def _bake_clouds_from_image(image_path: Path, out_dir: Path) -> Path:
    with Image.open(image_path) as im:
        gray = im.convert("L")
        w, h = gray.size
        if w < 16 or h < 8 or (w % 4) != 0 or (h % 4) != 0:
            raise ValueError(f"cloud map dimensions {w}x{h} must be multiples of 4 (>= 16x8)")
        arr = np.asarray(gray, dtype=np.uint8)
    payload, mips = bcn.encode_mipped(arr, "bc4", srgb_channels=[])
    dst = out_dir / "unreal-clouds.bc4"
    _atomic_write_bytes(dst, payload)
    _atomic_write_json(
        Path(f"{dst}.json"),
        {
            "schema_version": 1,
            "asset": "earth_native_preview_texture",
            "width": w,
            "height": h,
            "row_stride_bytes": w * 2,
            "payload_bytes": len(payload),
            "pixel_format": "bc4",
            "color_space": "linear",
            "origin": "top_left",
            "source_object_path": f"custom/{image_path.name}",
            "source_width": w,
            "source_height": h,
            "source_blocks": 1,
            "filter": "area",
            "layout": "equirectangular",
            "mips": mips,
        },
    )
    return dst


def _copy_clouds_from_data(tex_dir: Path, out_dir: Path) -> Path:
    for name in ("clouds.bc4", "clouds-tail.bc4"):
        src = tex_dir / name
        src_json = Path(f"{src}.json")
        if src.is_file() and src_json.is_file():
            dst = out_dir / "unreal-clouds.bc4"
            out_dir.mkdir(parents=True, exist_ok=True)
            tmp = dst.with_suffix(".bc4.tmp")
            shutil.copy2(src, tmp)
            os.replace(tmp, dst)
            meta = json.loads(src_json.read_text(encoding="utf-8"))
            meta["color_space"] = "linear"
            meta["layout"] = "equirectangular"
            _atomic_write_json(Path(f"{dst}.json"), meta)
            return dst
    raise FileNotFoundError(
        f"no clouds.bc4 or clouds-tail.bc4 found under {tex_dir}; pass --clouds <image> instead"
    )


def build_pack(
    out_dir: Path,
    from_data: Path | None = None,
    clouds_image: Path | None = None,
    masks_image: Path | None = None,
    aux_image: Path | None = None,
) -> tuple[Path, Path]:
    if from_data is None and clouds_image is None:
        raise ValueError("specify --from-data <data_dir> and/or --clouds <image>")
    out_dir.mkdir(parents=True, exist_ok=True)
    tex_dir = _resolve_texture_dir(from_data) if from_data is not None else None

    if clouds_image is not None:
        clouds_dst = _bake_clouds_from_image(clouds_image, out_dir)
    else:
        assert tex_dir is not None
        clouds_dst = _copy_clouds_from_data(tex_dir, out_dir)

    if masks_image is not None:
        top_rgba = _load_rgba_image(masks_image, AUX_WIDTH, AUX_HALF_HEIGHT)
    else:
        top_rgba = _smooth_formation_masks(AUX_WIDTH, AUX_HALF_HEIGHT)

    if aux_image is not None:
        bot_rgba = _load_rgba_image(aux_image, AUX_WIDTH, AUX_HALF_HEIGHT)
    else:
        desert = np.full((AUX_HALF_HEIGHT, AUX_WIDTH), 255, dtype=np.uint8)
        if tex_dir is not None:
            land = _load_land_mask(tex_dir, AUX_WIDTH, AUX_HALF_HEIGHT)
            city_glow, city_core = _load_city_masks(tex_dir, AUX_WIDTH, AUX_HALF_HEIGHT)
        else:
            land = np.full((AUX_HALF_HEIGHT, AUX_WIDTH), 96, dtype=np.uint8)
            city_glow = np.zeros((AUX_HALF_HEIGHT, AUX_WIDTH), dtype=np.uint8)
            city_core = np.zeros((AUX_HALF_HEIGHT, AUX_WIDTH), dtype=np.uint8)
        bot_rgba = np.stack([desert, land, city_glow, city_core], axis=-1)

    stacked_rgba = np.concatenate([top_rgba, bot_rgba], axis=0)
    bgra = stacked_rgba[..., [2, 1, 0, 3]].copy()
    aux_dst = out_dir / "unreal-aux.bgra"
    payload = bgra.tobytes()
    _atomic_write_bytes(aux_dst, payload)
    _atomic_write_json(
        Path(f"{aux_dst}.json"),
        {
            "schema_version": 1,
            "asset": "earth_native_preview_texture",
            "width": AUX_WIDTH,
            "height": AUX_HEIGHT,
            "row_stride_bytes": AUX_WIDTH * 4,
            "payload_bytes": len(payload),
            "pixel_format": "bgra8",
            "color_space": "linear",
            "origin": "top_left",
            "source_object_path": "earth-native/unreal_pack",
            "source_width": AUX_WIDTH,
            "source_height": AUX_HEIGHT,
            "source_blocks": 1,
            "filter": "area",
            "layout": "equirectangular",
        },
    )
    return clouds_dst, aux_dst


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build offline max-realism cloud textures (`unreal/`).")
    parser.add_argument(
        "--from-data",
        type=Path,
        default=None,
        help="Existing earth-native data directory (e.g. ~/.local/share/earth-native).",
    )
    parser.add_argument(
        "--clouds",
        type=Path,
        default=None,
        help="Optional equirectangular grayscale cloud image (PNG/TIFF) to BC4-encode.",
    )
    parser.add_argument("--masks", type=Path, default=None, help="Optional 4-channel formation masks image.")
    parser.add_argument("--aux", type=Path, default=None, help="Optional RGBA aux image (desert/land/glow/core).")
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Output directory (default: <from-data>/unreal or ~/.local/share/earth-native/unreal).",
    )
    args = parser.parse_args(argv)
    if args.from_data is None and args.clouds is None:
        default_data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or (Path.home() / ".local/share/earth-native"))
        args.from_data = default_data
    out_dir = args.out or (
        (args.from_data / "unreal")
        if args.from_data is not None
        else Path.home() / ".local/share/earth-native/unreal"
    )
    clouds, aux = build_pack(
        out_dir=out_dir,
        from_data=args.from_data,
        clouds_image=args.clouds,
        masks_image=args.masks,
        aux_image=args.aux,
    )
    print(f"wrote {clouds} and {aux}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
