#!/usr/bin/env python3
"""Translate the shaders for WebGL 2 (tools/web-build):

    web/shaders.py OUT/page/shaders.js

The same files as the native program's, compiled with WEB=1, by way of SPIR-V.
Needs glslc, spirv-tools and spirv-cross (SPIRV_CROSS says where).
"""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

SHADERS = Path(__file__).resolve().parent.parent / "shaders"
# Name in page/gl.js, file, specialisation constants (src/vulkan.rs gives the
# native pipelines the same ones).
WANTED = [
    ("earth_vert", "earth.vert", ""),
    ("stars_textured_frag", "stars_textured.frag", ""),
    ("stars_points_vert", "stars_points.vert", ""),
    ("stars_points_frag", "stars_points.frag", ""),
    ("earth_frag", "earth.frag", ""),
    ("meter_frag", "earth.frag", "0:1"),
    ("aurora_layer_frag", "aurora_layer.frag", ""),
    ("bloom_frag", "bloom.frag", ""),
    ("between_frag", "between.frag", ""),
    ("post_earth_frag", "post.frag", "2:1"),
    ("post_world_frag", "post.frag", "2:0"),
    ("earth_textured_frag", "earth_textured.frag", "0:0 1:1 2:1"),
]
# Functions stay functions: inlined, every early return becomes a loop that
# runs once, and Microsoft's shader compiler crashes on those.
CLEAN = """--eliminate-dead-branches --eliminate-dead-functions --eliminate-local-single-block --eliminate-local-single-store
--eliminate-dead-code-aggressive --ccp --cfg-cleanup --eliminate-dead-branches --eliminate-dead-code-aggressive --simplify-instructions
--redundancy-elimination --cfg-cleanup --eliminate-dead-functions --eliminate-dead-code-aggressive --eliminate-dead-variables""".split()


def run(*command, **options):
    return subprocess.run([str(part) for part in command], check=True, **options)


def translate(name, source, constants, folder):
    first, second = folder / f"{name}.a.spv", folder / f"{name}.b.spv"
    run("glslc", "-DWEB=1", f"-fshader-stage={source.split('.')[-1]}", "--target-env=vulkan1.1", "-O0", "-I", SHADERS, SHADERS / source, "-o", first)
    fixed = [f"--set-spec-const-default-value={constants}"] if constants else []
    run("spirv-opt", *fixed, "--freeze-spec-const", "--fold-spec-const-op-composite", "--unify-const", *CLEAN, first, "-o", first)
    for _ in range(3):
        text = run("spirv-dis", first, capture_output=True, text=True).stdout
        # `c && false` is left as `c ? false : c`.
        text, folded = re.subn(r"= OpSelect %bool (%\w+) %false \1\b", "= OpCopyObject %bool %false", text)
        run("spirv-as", "--target-env", "spv1.3", "--preserve-numeric-ids", "-", "-o", second, input=text, text=True)
        run("spirv-opt", *CLEAN, second, "-o", first)
        if not folded:
            break
    cross = os.environ.get("SPIRV_CROSS", "spirv-cross")
    text = run(cross, first, "--version", "300", "--es", "--no-420pack-extension", "--glsl-emit-push-constant-as-ubo",
               capture_output=True, text=True).stdout
    # The triangle covers the screen at w = 1: nothing to correct for perspective.
    text = re.sub(r"#extension GL_NV_shader_noperspective.*\n", "", text).replace("noperspective ", "")
    if source.endswith(".vert"):
        # WebGL joins the stages by name.
        for match in re.findall(r"^(?:flat )?out (?:\w+ )?\w+ (out_\w+);", text, re.M):
            text = re.sub(rf"\b{match}\b", "in_" + match[4:], text)
    if "index = 1" in text:
        text = text.replace("#version 300 es\n", "#version 300 es\n#extension GL_EXT_blend_func_extended : require\n")
    return name, text


def main():
    target = Path(sys.argv[1])
    with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor(8) as pool:
        texts = dict(pool.map(lambda wanted: translate(*wanted, Path(folder)), WANTED))
    target.write_text("// Made by web/shaders.py from shaders/.\n'use strict';\nconst SHADERS = " + json.dumps(texts, indent=0) + ";\n")
    print(f"{target}: {len(texts)} shaders, {target.stat().st_size // 1000} kB")


if __name__ == "__main__":
    main()
