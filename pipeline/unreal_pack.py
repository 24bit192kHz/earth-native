#!/usr/bin/env python3
"""Build offline max-realism cloud and mask textures (`unreal/`).

Writes the two textures read by `earth-native clouds unreal`:
  - `<out>/unreal-clouds.bc4` (+ `.json`): linear BC4 equirectangular cloud map
    with full mip chain (8K-32K; 32768x16384 automatically uses 2D BC4 tile
    streaming at runtime).
  - `<out>/unreal-aux.bgra` (+ `.json`): 2048x2048 linear BGRA atlas whose top
    half holds 4 cloud-formation masks and whose bottom half holds
    R=how much cloud a place may have (from NASA MODIS's cloud climatology:
    none over the great deserts), G=land mask, B=diffused city glow, A=city
    cores.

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
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bcn  # noqa: E402
import tileable_clouds  # noqa: E402

Image.MAX_IMAGE_PIXELS = None

AUX_WIDTH = 4096
AUX_HALF_HEIGHT = 2048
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


def _formation_masks(width: int, height: int) -> np.ndarray:
    """How much of each of the three cloud layers forms where, as slow fractal
    variation: wide cells with structure down to a few texels, seamless in
    longitude and clamped at the poles, the same on every machine. The layers'
    means and spreads: 0.60 +- 0.12, 0.74 +- 0.09, 0.30 +- 0.05, 0.12 +- 0.07."""
    rng = np.random.default_rng(80)
    # Periodic over twice the height, of which the upper half is used.
    fy = np.fft.fftfreq(2 * height)[:, None] * 2 * height
    fx = np.fft.rfftfreq(width)[None, :] * width
    channels = []
    # Clouds are drawn out east to west; the last layer's cells are wider.
    for mean, spread, widest in ((0.60, 0.12, 18.0), (0.74, 0.09, 26.0), (0.30, 0.05, 12.0), (0.12, 0.07, 9.0)):
        k = np.hypot(fx, 0.6 * fy)
        amplitude = np.where(k > 0.0, (1.0 + (k / widest) ** 2) ** -0.95, 0.0)
        phase = np.exp(2j * np.pi * rng.random(k.shape))
        noise = np.fft.irfft2(amplitude * phase, s=(2 * height, width))[:height]
        channels.append(np.clip(mean + spread * (noise - noise.mean()) / noise.std(), 0.0, 1.0))
    return np.round(np.stack(channels, axis=-1) * 255.0).astype(np.uint8)


def _cloudiness(data_dir: Path, width: int, height: int) -> np.ndarray:
    """How much cloud a place may have, 0 over the great deserts: the year's
    mean cloud fraction that NASA's MODIS measured (cloud_climatology.py),
    none below 0.18, all from 0.50. Everywhere all without that file."""
    path = data_dir / "climate" / "clouds-monthly.u8"
    try:
        meta = json.loads(path.with_suffix(".json").read_text(encoding="utf-8"))
        months = np.fromfile(path, dtype=np.uint8).reshape(meta["months"], meta["height"], meta["width"])
    except (OSError, ValueError, KeyError):
        return np.full((height, width), 255, dtype=np.uint8)
    share = np.clip((months.mean(axis=0) / 255.0 - 0.18) / 0.32, 0.0, 1.0)
    weight = (255.0 * share * share * (3.0 - 2.0 * share)).astype(np.float32)
    return np.asarray(Image.fromarray(weight).resize((width, height), Image.Resampling.BICUBIC)).clip(0, 255).round().astype(np.uint8)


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


def _bc4_level(path: Path, level: dict) -> np.ndarray:
    """One mip of a BC4 texture, decoded a few rows at a time."""
    w, h = level["width"], level["height"]
    raw = np.memmap(path, dtype=np.uint8, mode="r", offset=level["byte_offset"], shape=(w * h // 2,))
    out = np.empty((h, w), dtype=np.uint8)
    for y in range(0, h, 512):
        rows = min(512, h - y)
        out[y : y + rows] = bcn.decode_bc4(raw[y * w // 2 : (y + rows) * w // 2].tobytes(), w, rows)
    return out


def _tileable_clouds_from_data(tex_dir: Path, out_dir: Path) -> Path:
    """The installed NASA cloud map, made to tile as this look needs
    (tileable_clouds.py). At 32768x16384 a minute and a half and 2 GB of memory."""
    for name in ("clouds.bc4", "clouds-tail.bc4"):
        src, src_json = tex_dir / name, tex_dir / f"{name}.json"
        if src.is_file() and src_json.is_file():
            break
    else:
        raise FileNotFoundError(
            f"no clouds.bc4 or clouds-tail.bc4 found under {tex_dir}; pass --clouds <image> instead"
        )
    meta = json.loads(src_json.read_text(encoding="utf-8"))
    level = tileable_clouds.tileable(_bc4_level(src, meta["mips"][0]))
    dst = out_dir / "unreal-clouds.bc4"
    out_dir.mkdir(parents=True, exist_ok=True)
    tmp = dst.with_suffix(".bc4.tmp")
    with tmp.open("wb") as file:
        for i, mip in enumerate(meta["mips"]):
            if i:
                h, w = level.shape
                half = np.empty((h // 2, w // 2), dtype=np.uint8)
                for y in range(0, h, 1024):
                    part = level[y : y + 1024].astype(np.uint16)
                    half[y // 2 : (y + part.shape[0]) // 2] = (
                        part[0::2, 0::2] + part[0::2, 1::2] + part[1::2, 0::2] + part[1::2, 1::2] + 2
                    ) >> 2
                level = half
            if level.shape != (mip["height"], mip["width"]) or file.tell() != mip["byte_offset"]:
                raise ValueError(f"{src_json} lists its mips in another order")
            for y in range(0, level.shape[0], 512):
                file.write(bcn.encode_bc4(level[y : y + 512]))
    os.replace(tmp, dst)
    meta["color_space"] = "linear"
    meta["layout"] = "equirectangular"
    _atomic_write_json(Path(f"{dst}.json"), meta)
    return dst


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
        clouds_dst = _tileable_clouds_from_data(tex_dir, out_dir)

    if masks_image is not None:
        top_rgba = _load_rgba_image(masks_image, AUX_WIDTH, AUX_HALF_HEIGHT)
    else:
        top_rgba = _formation_masks(AUX_WIDTH, AUX_HALF_HEIGHT)

    if aux_image is not None:
        bot_rgba = _load_rgba_image(aux_image, AUX_WIDTH, AUX_HALF_HEIGHT)
    else:
        desert = _cloudiness(from_data or Path(), AUX_WIDTH, AUX_HALF_HEIGHT)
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
