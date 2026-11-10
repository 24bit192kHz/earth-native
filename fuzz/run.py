#!/usr/bin/env python3
"""Build or run bounded, in-process local libFuzzer campaigns."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parent
PROJECT = ROOT.parent
RUST_TARGETS = ["earthvt", "ipc", "weather_state", "aurora_grid", "ephemeris", "pck", "places"]
TARGETS = RUST_TARGETS + ["sgp4"]


def build():
    subprocess.run(["cargo", "+nightly", "fuzz", "build", "--sanitizer", "address"],
                   cwd=PROJECT, check=True, timeout=600)
    output = ROOT / "target" / "native"
    output.mkdir(parents=True, exist_ok=True)
    sources = sorted((PROJECT / "third_party" / "libsgp4").glob("*.cpp"))
    command = [os.environ.get("CXX", "clang++"), "-std=c++17", "-g", "-O1",
               "-fno-omit-frame-pointer", "-fsanitize=fuzzer,address,undefined",
               "-fno-sanitize-recover=all", "-I" + str(PROJECT / "sgp4"),
               "-I" + str(PROJECT / "third_party" / "libsgp4"),
               str(ROOT / "native" / "sgp4.cpp"), str(PROJECT / "sgp4" / "earth_sgp4.cpp"),
               *map(str, sources), "-o", str(output / "sgp4")]
    subprocess.run(command, check=True, timeout=300)


def campaign(args):
    destination = ROOT / "runs" / args.label
    destination.mkdir(parents=True, exist_ok=False)
    results = []
    for target in args.targets:
        corpus = destination / target / "corpus"
        artifacts = destination / target / "artifacts"
        corpus.mkdir(parents=True)
        artifacts.mkdir()
        for seed in (ROOT / "seeds" / target).iterdir():
            shutil.copy2(seed, corpus / seed.name)
        binary = (ROOT / "target" / "native" / "sgp4" if target == "sgp4" else
                  ROOT / "target" / "x86_64-unknown-linux-gnu" / "release" / target)
        # Preserve exact pre-fix executables for later reproduction.
        archived = destination / target / target
        shutil.copy2(binary, archived)
        flags = [f"-max_total_time={args.seconds}", f"-runs={args.runs}", "-timeout=3",
                 "-rss_limit_mb=768", "-malloc_limit_mb=256", "-seed=424242",
                 f"-max_len={262144 if target == 'earthvt' else 16384}",
                 "-print_final_stats=1", f"-artifact_prefix={artifacts}/"]
        command = [str(archived), str(corpus), *flags]
        started = time.monotonic()
        environment = os.environ.copy()
        environment["ASAN_OPTIONS"] = "detect_leaks=1:abort_on_error=1:symbolize=1"
        environment["UBSAN_OPTIONS"] = "halt_on_error=1:print_stacktrace=1"
        log_path = destination / target / "fuzzer.log"
        with log_path.open("w") as log:
            try:
                process = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT,
                                         env=environment, timeout=args.seconds + 15)
                code = process.returncode
            except subprocess.TimeoutExpired:
                code = "outer-timeout"
        text = log_path.read_text()
        counters = re.findall(r"#(\d+)\s+(?:INITED|NEW|REDUCE|DONE).*?cov: (\d+) ft: (\d+)", text)
        stats = dict(re.findall(r"stat::(\w+):\s+(\d+)", text))
        result = {"target": target, "command": command, "exit_code": code,
                  "wall_seconds": round(time.monotonic() - started, 3),
                  "last_coverage": list(counters[-1]) if counters else None,
                  "stats": stats, "artifacts": [p.name for p in artifacts.iterdir()],
                  "seed_files": len(list((ROOT / 'seeds' / target).iterdir()))}
        results.append(result)
        (destination / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
        print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("build")
    run = sub.add_parser("run")
    run.add_argument("--label", required=True)
    run.add_argument("--seconds", type=int, choices=range(1, 301), default=30, metavar="1..300")
    run.add_argument("--runs", type=int, default=1000000)
    run.add_argument("--targets", nargs="+", choices=TARGETS, default=TARGETS)
    args = parser.parse_args()
    if args.action == "build":
        build()
    else:
        if not re.fullmatch(r"[A-Za-z0-9_-]+", args.label) or args.runs < 1:
            parser.error("label must be a simple directory name and runs must be positive")
        campaign(args)


if __name__ == "__main__":
    main()
